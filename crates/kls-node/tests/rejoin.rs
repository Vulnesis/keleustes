//! A revoked node rejoins under its own id, over real TLS on loopback.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use kls_core::Core;
use kls_node::{Hub, hub, pki, run_on, token};
use kls_proto::v1::node_client::NodeClient;
use kls_proto::v1::{self as pb, node_frame, server_frame};
use rcgen::{CertificateParams, KeyPair};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Identity};

struct Harness {
    hub: Hub,
    addr: String,
    _dir: tempfile::TempDir,
    _stop: tokio::sync::oneshot::Sender<()>,
}

async fn start() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let listen = listener.local_addr().unwrap().to_string();
    core.store()
        .set_setting(kls_core::settings::LISTEN_ADDR, &listen)
        .await
        .unwrap();
    let hub = hub(core).await.unwrap();
    let (stop, rx) = tokio::sync::oneshot::channel();
    let h2 = hub.clone();
    tokio::spawn(async move {
        run_on(h2, listener, async {
            let _ = rx.await;
        })
        .await
        .unwrap();
    });
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(&listen).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Harness {
        hub,
        addr: listen,
        _dir: dir,
        _stop: stop,
    }
}

async fn channel(addr: &str, ca_pem: &str, identity: Option<Identity>) -> Channel {
    let mut tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(ca_pem))
        .domain_name(pki::TLS_SERVER_NAME);
    if let Some(id) = identity {
        tls = tls.identity(id);
    }
    Channel::from_shared(format!("https://{addr}"))
        .unwrap()
        .tls_config(tls)
        .unwrap()
        .connect()
        .await
        .unwrap()
}

struct TestNode {
    id: String,
    chan: Channel,
}

/// Joins with `minted` as host "worker".
async fn join(h: &Harness, minted: &token::Minted) -> Result<TestNode, tonic::Status> {
    let ca = h.hub.pki_ca_pem();
    let p = token::Payload::decode(&minted.token).unwrap();
    let key = KeyPair::generate_for(&rcgen::PKCS_ED25519).unwrap();
    let csr = CertificateParams::default()
        .serialize_request(&key)
        .unwrap();
    let joined = NodeClient::new(channel(&h.addr, &ca, None).await)
        .join(pb::JoinRequest {
            kind: String::new(),
            token_id: p.t,
            secret: URL_SAFE_NO_PAD.decode(p.s).unwrap(),
            csr_der: csr.der().to_vec(),
            host: Some(pb::HostAdvert {
                hostname: "worker".into(),
                ..Default::default()
            }),
        })
        .await?
        .into_inner();
    let cert = ::pem::encode(&::pem::Pem::new("CERTIFICATE", joined.client_cert_der));
    let id = Identity::from_pem(cert, key.serialize_pem());
    Ok(TestNode {
        id: joined.node_id,
        chan: channel(&h.addr, &ca, Some(id)).await,
    })
}

/// Opens Link; true when the server welcomes the node.
async fn links(n: &TestNode) -> bool {
    let (tx, rx) = mpsc::channel(8);
    tx.send(pb::NodeFrame {
        body: Some(node_frame::Body::Hello(pb::Hello::default())),
        ..Default::default()
    })
    .await
    .unwrap();
    let Ok(down) = NodeClient::new(n.chan.clone())
        .link(ReceiverStream::new(rx))
        .await
    else {
        return false;
    };
    let mut down = down.into_inner();
    let first = tokio::time::timeout(Duration::from_secs(5), down.message()).await;
    matches!(
        first,
        Ok(Ok(Some(pb::ServerFrame {
            body: Some(server_frame::Body::Welcome(_)),
            ..
        })))
    )
}

async fn mint(h: &Harness, rejoin: Option<&str>) -> anyhow::Result<token::Minted> {
    h.hub
        .mint_token_full("", token::DEFAULT_TTL_MS, "test", "node", rejoin)
        .await
}

#[tokio::test]
async fn a_revoked_node_rejoins_as_itself_and_takes_its_host_back() {
    let h = start().await;
    let store = h.hub.core().store();

    let first = join(&h, &mint(&h, None).await.unwrap()).await.unwrap();
    assert!(links(&first).await);
    assert!(h.hub.revoke(&first.id, "by mistake").await.unwrap());
    store.set_node_seq(&first.id, 41).await.unwrap();

    // The host joined again as a new node meanwhile.
    let second = join(&h, &mint(&h, None).await.unwrap()).await.unwrap();
    assert_ne!(second.id, first.id);

    // A rejoin token only names a revoked node of its kind.
    assert!(mint(&h, Some(&second.id)).await.is_err());

    let back = join(&h, &mint(&h, Some(&first.id)).await.unwrap())
        .await
        .unwrap();
    assert_eq!(back.id, first.id, "same id");
    let n = store.node(&first.id).await.unwrap().unwrap();
    assert_eq!(n.revoked_at, None);
    assert_eq!(n.node_seq, 0, "frame counters start again");
    assert!(links(&back).await, "the new certificate links");
    assert!(!links(&first).await, "the old certificate is superseded");

    let replaced = store.node(&second.id).await.unwrap().unwrap();
    assert!(
        replaced.revoked_at.is_some(),
        "the host's other node is revoked"
    );
    assert!(
        replaced
            .revoked_reason
            .unwrap_or_default()
            .contains("replaced by the rejoin"),
    );
    assert_eq!(store.nodes().await.unwrap().len(), 2, "no new row");
}

#[tokio::test]
async fn a_rejoin_token_for_a_node_that_came_back_is_refused() {
    let h = start().await;
    let a = join(&h, &mint(&h, None).await.unwrap()).await.unwrap();
    h.hub.revoke(&a.id, "test").await.unwrap();
    let t1 = mint(&h, Some(&a.id)).await.unwrap();
    let t2 = mint(&h, Some(&a.id)).await.unwrap();
    join(&h, &t1).await.unwrap();
    let again = join(&h, &t2).await;
    assert!(again.is_err(), "the node is no longer revoked");
}
