//! Joining Keleustes and the node identity afterwards. The broker is a node
//! of kind `broker`: it redeems a `kls1.` join token exactly as a belai
//! host does (belai `internal/factorylink`), pinning the server key's
//! SPKI SHA-256 from the token before it knows the CA, then keeps the
//! issued certificate, its key and the CA under the data directory (0600)
//! and dials mTLS from then on.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use kls_proto::v1 as pb;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity};

pub const PREFIX: &str = "kls1.";
pub const TLS_SERVER_NAME: &str = "keleustes.node";

/// The join token payload (a copy of `kls-node::token::Payload`; the
/// broker does not link the server crate).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Payload {
    pub v: u32,
    pub sid: String,
    pub sn: String,
    pub a: Vec<String>,
    pub pin: String,
    pub t: String,
    pub s: String,
    pub e: i64,
}

impl Payload {
    pub fn decode(token: &str) -> Result<Self> {
        let Some(body) = token.trim().strip_prefix(PREFIX) else {
            bail!("not a Keleustes join token");
        };
        let p: Payload = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(body)?)?;
        if p.v != 1 {
            bail!("unsupported join token version {}", p.v);
        }
        if p.a.is_empty() {
            bail!("the join token names no address");
        }
        Ok(p)
    }
}

/// What the broker keeps after joining (`node.json`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Node {
    pub node_id: String,
    pub server_id: String,
    pub server_name: String,
    pub addrs: Vec<String>,
    pub tls_server_name: String,
}

pub struct Files {
    pub node: PathBuf,
    pub cert: PathBuf,
    pub key: PathBuf,
    pub ca: PathBuf,
}

impl Files {
    pub fn new(dir: &Path) -> Self {
        Files {
            node: dir.join("node.json"),
            cert: dir.join("node.crt"),
            key: dir.join("node.key"),
            ca: dir.join("ca.crt"),
        }
    }

    pub fn joined(&self) -> bool {
        self.node.exists() && self.cert.exists() && self.key.exists() && self.ca.exists()
    }
}

/// Writes a file 0600, replacing it atomically.
pub fn write_private(p: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700));
    }
    let tmp = p.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    std::fs::rename(&tmp, p)?;
    Ok(())
}

fn pem(tag: &str, der: &[u8]) -> String {
    ::pem::encode(&::pem::Pem::new(tag, der.to_vec()))
}

/// Accepts exactly the server certificate whose SPKI hashes to the pin.
#[derive(Debug)]
struct PinVerifier {
    pin: [u8; 32],
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let (_, cert) = x509_parser::parse_x509_certificate(end_entity.as_ref()).map_err(|_| {
            rustls::Error::InvalidCertificate(rustls::CertificateError::BadEncoding)
        })?;
        let got: [u8; 32] = Sha256::digest(cert.tbs_certificate.subject_pki.raw).into();
        if got
            .iter()
            .zip(self.pin.iter())
            .fold(0u8, |a, (x, y)| a | (x ^ y))
            == 0
        {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// A channel to `addr` that trusts only the pinned server key.
pub async fn pinned_channel(addr: &str, pin: [u8; 32]) -> Result<Channel> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinVerifier { pin, provider }))
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"h2".to_vec()];
    let tls = tokio_rustls::TlsConnector::from(Arc::new(cfg));
    let target = addr.to_string();
    let connector = tower::service_fn(move |_: http::Uri| {
        let tls = tls.clone();
        let target = target.clone();
        async move {
            let tcp = tokio::net::TcpStream::connect(&target).await?;
            let name = ServerName::try_from(TLS_SERVER_NAME).map_err(std::io::Error::other)?;
            let s = tls.connect(name, tcp).await?;
            Ok::<_, std::io::Error>(hyper_util::rt::TokioIo::new(s))
        }
    });
    // The scheme is http: TLS happens inside the connector.
    let ep =
        Endpoint::from_shared(format!("http://{addr}"))?.connect_timeout(Duration::from_secs(10));
    Ok(ep.connect_with_connector(connector).await?)
}

/// The facts a broker advertises when it joins and on every link.
pub fn advert(caps: pb::BrokerCaps) -> pb::HostAdvert {
    pb::HostAdvert {
        hostname: hostname(),
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        belai_version: format!("kls-broker {}", env!("CARGO_PKG_VERSION")),
        capabilities: Some(pb::Capabilities {
            broker: Some(caps),
            ..Default::default()
        }),
        ..Default::default()
    }
}

pub fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "broker".into())
}

/// Redeems `token`: a fresh key, a CSR, `Node.Join` over the pinned
/// channel, then the identity written under `dir`.
/// Refuses to join over an identity another Keleustes issued: two installs
/// sharing one data directory would otherwise take each other's place, and
/// the first enrollment would stop working without a word. Rejoining the same
/// Keleustes (a reinstall) needs no flag.
pub fn check_rejoin(dir: &Path, p: &Payload, replace: bool) -> Result<()> {
    let f = Files::new(dir);
    if replace || !f.joined() {
        return Ok(());
    }
    let old: Node = serde_json::from_slice(&std::fs::read(&f.node)?)?;
    if old.server_id == p.sid {
        return Ok(());
    }
    bail!(
        "this broker is already joined to {} as {}; joining {} would end that enrollment. \
         Use another --data directory, or pass --replace to move it",
        old.server_name,
        old.node_id,
        p.sn
    )
}

pub async fn join(dir: &Path, token: &str, caps: pb::BrokerCaps, replace: bool) -> Result<Node> {
    join_kind(dir, token, "broker", advert(caps), replace).await
}

/// Joins as a node of `kind` (the token must be minted for it): "broker", or
/// "keleustes" for a satellite Keleustes. Writes the identity under `dir`.
pub async fn join_kind(
    dir: &Path,
    token: &str,
    kind: &str,
    host: pb::HostAdvert,
    replace: bool,
) -> Result<Node> {
    let p = Payload::decode(token)?;
    check_rejoin(dir, &p, replace)?;
    if p.e > 0 && p.e < crate::nonce::now_ms() {
        bail!("the join token has expired; mint a new one in Keleustes");
    }
    let pin: [u8; 32] = URL_SAFE_NO_PAD
        .decode(&p.pin)
        .context("token pin")?
        .try_into()
        .map_err(|_| anyhow!("token pin is not a SHA-256"))?;
    let secret = URL_SAFE_NO_PAD.decode(&p.s).context("token secret")?;
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519)?;
    let csr = rcgen::CertificateParams::default().serialize_request(&key)?;
    let mut last = anyhow!("no address answered");
    for addr in &p.a {
        let ch = match pinned_channel(addr, pin).await {
            Ok(c) => c,
            Err(e) => {
                last = anyhow!("{addr}: {e:#}");
                continue;
            }
        };
        let mut client = pb::node_client::NodeClient::new(ch);
        let req = pb::JoinRequest {
            token_id: p.t.clone(),
            secret: secret.clone(),
            csr_der: csr.der().to_vec(),
            host: Some(host.clone()),
            kind: kind.into(),
        };
        match client.join(req).await {
            Ok(r) => {
                let r = r.into_inner();
                let files = Files::new(dir);
                let node = Node {
                    node_id: r.node_id,
                    server_id: r.server_id,
                    server_name: r.server_name,
                    addrs: p.a.clone(),
                    tls_server_name: if r.tls_server_name.is_empty() {
                        TLS_SERVER_NAME.into()
                    } else {
                        r.tls_server_name
                    },
                };
                write_private(&files.key, key.serialize_pem().as_bytes())?;
                write_private(
                    &files.cert,
                    pem("CERTIFICATE", &r.client_cert_der).as_bytes(),
                )?;
                write_private(&files.ca, pem("CERTIFICATE", &r.ca_cert_der).as_bytes())?;
                write_private(&files.node, &serde_json::to_vec_pretty(&node)?)?;
                return Ok(node);
            }
            Err(s) => last = anyhow!("{addr}: {}", s.message()),
        }
    }
    Err(last)
}

/// The joined identity and an mTLS channel factory.
#[derive(Clone)]
pub struct Joined {
    pub node: Node,
    ca_pem: String,
    identity: Identity,
}

impl Joined {
    pub fn load(dir: &Path) -> Result<Self> {
        let f = Files::new(dir);
        if !f.joined() {
            bail!(
                "not joined: run `kls-broker join` (or `keleustes join` for a satellite) with a token from Keleustes"
            );
        }
        let node: Node = serde_json::from_slice(&std::fs::read(&f.node)?)?;
        let identity = Identity::from_pem(std::fs::read(&f.cert)?, std::fs::read(&f.key)?);
        Ok(Joined {
            node,
            ca_pem: std::fs::read_to_string(&f.ca)?,
            identity,
        })
    }

    /// An mTLS channel to the first address that answers.
    pub async fn channel(&self) -> Result<Channel> {
        let mut last = anyhow!("no address");
        for addr in &self.node.addrs {
            let tls = ClientTlsConfig::new()
                .ca_certificate(Certificate::from_pem(&self.ca_pem))
                .domain_name(&self.node.tls_server_name)
                .identity(self.identity.clone());
            let ep = Endpoint::from_shared(format!("https://{addr}"))?
                .tls_config(tls)?
                .connect_timeout(Duration::from_secs(10))
                .http2_keep_alive_interval(Duration::from_secs(30))
                .keep_alive_while_idle(true);
            match ep.connect().await {
                Ok(c) => return Ok(c),
                Err(e) => last = anyhow!("{addr}: {e}"),
            }
        }
        Err(last)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_decode_and_refuse_junk() {
        let p = Payload {
            v: 1,
            sid: "s".into(),
            sn: "n".into(),
            a: vec!["127.0.0.1:1".into()],
            pin: "x".into(),
            t: "t".into(),
            s: "c2VjcmV0".into(),
            e: 0,
        };
        let tok = format!(
            "{PREFIX}{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&p).unwrap())
        );
        assert_eq!(Payload::decode(&tok).unwrap(), p);
        assert!(Payload::decode("kls2.abc").is_err());
        let mut p2 = p.clone();
        p2.a.clear();
        let tok2 = format!(
            "{PREFIX}{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&p2).unwrap())
        );
        assert!(Payload::decode(&tok2).is_err());
    }

    #[test]
    fn private_files_are_0600() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("id/node.key");
        write_private(&p, b"k").unwrap();
        write_private(&p, b"k2").unwrap();
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(std::fs::read(&p).unwrap(), b"k2");
    }

    /// A second install sharing a data directory must not silently take the
    /// first one's place; the same Keleustes rejoining (a reinstall) may.
    #[test]
    fn a_join_over_another_servers_identity_is_refused_without_replace() {
        let d = tempfile::tempdir().unwrap();
        let tok = |sid: &str| Payload {
            v: 1,
            sid: sid.into(),
            sn: format!("{sid}-name"),
            a: vec!["127.0.0.1:1".into()],
            pin: String::new(),
            t: "t".into(),
            s: String::new(),
            e: 0,
        };
        assert!(check_rejoin(d.path(), &tok("a"), false).is_ok());
        let f = Files::new(d.path());
        let node = Node {
            node_id: "n1".into(),
            server_id: "a".into(),
            server_name: "desk".into(),
            addrs: vec![],
            tls_server_name: "keleustes.node".into(),
        };
        write_private(&f.node, &serde_json::to_vec(&node).unwrap()).unwrap();
        for p in [&f.cert, &f.key, &f.ca] {
            write_private(p, b"x").unwrap();
        }
        assert!(check_rejoin(d.path(), &tok("a"), false).is_ok());
        let e = check_rejoin(d.path(), &tok("b"), false)
            .unwrap_err()
            .to_string();
        assert!(e.contains("already joined to desk as n1"), "{e}");
        assert!(e.contains("--replace"), "{e}");
        assert!(check_rejoin(d.path(), &tok("b"), true).is_ok());
    }
}
