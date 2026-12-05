//! Master key wrapping for the vault's PEM and TPM2 backends.
//!
//! PEM: the master key is sealed to an X25519 public key. The private key is
//! a PKCS#8 PEM file, the format `openssl genpkey -algorithm X25519` writes,
//! so a key may come from OpenSSL, a smart-card export or `keleustes vault
//! keygen`. Each seal uses a fresh ephemeral key: HKDF-SHA256 over the shared
//! secret derives an XChaCha20-Poly1305 key, and the ephemeral public key,
//! nonce and ciphertext go in the wrapped file.
//!
//! TPM2: the master key is sealed to the machine's TPM under the owner
//! hierarchy's primary key, through `tpm2-tools` with a fixed argv. The key
//! travels on stdin and stdout only, and the sealed blob (`seal.pub`,
//! `seal.priv`) opens only on the TPM that made it.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::RngCore;
use sha2::Sha256;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

/// DER prefix of a PKCS#8 X25519 private key (RFC 8410): the 32 key bytes
/// follow.
const PKCS8_X25519: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x04, 0x22, 0x04, 0x20,
];
const WRAP_MAGIC: &str = "kls-vault-x25519-v1";
const HKDF_INFO: &[u8] = b"keleustes vault master key v1";

fn nonce_arr(b: &[u8]) -> XNonce {
    let mut n = XNonce::default();
    n.copy_from_slice(b);
    n
}

fn write_private(path: &Path, data: &[u8], create_new: bool) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true);
    if create_new {
        opts.create_new(true);
    } else {
        opts.create(true).truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(path)
        .with_context(|| format!("create {}", path.display()))?;
    f.write_all(data)?;
    f.sync_all()?;
    Ok(())
}

/// Writes a new X25519 private key as PKCS#8 PEM (mode 0600). Refuses to
/// replace a file.
pub fn pem_keygen(path: &Path) -> Result<()> {
    let mut sk = Zeroizing::new([0u8; 32]);
    rand::rng().fill_bytes(&mut *sk);
    let mut der = Zeroizing::new(PKCS8_X25519.to_vec());
    der.extend_from_slice(&*sk);
    let text = Zeroizing::new(pem::encode(&pem::Pem::new("PRIVATE KEY", der.to_vec())));
    write_private(path, text.as_bytes(), true)
}

fn read_x25519(path: &Path) -> Result<StaticSecret> {
    let text = Zeroizing::new(
        std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?,
    );
    let p = pem::parse(text.as_bytes()).context("the vault key is not PEM")?;
    let der = Zeroizing::new(p.contents().to_vec());
    if p.tag() != "PRIVATE KEY" || der.len() != 48 || der[..16] != PKCS8_X25519 {
        bail!(
            "{} is not an X25519 private key (make one with `openssl genpkey -algorithm X25519` or `keleustes vault keygen`)",
            path.display()
        );
    }
    let mut k = Zeroizing::new([0u8; 32]);
    k.copy_from_slice(&der[16..]);
    Ok(StaticSecret::from(*k))
}

fn kek(shared: &[u8; 32], epk: &[u8; 32], rpk: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    let mut salt = [0u8; 64];
    salt[..32].copy_from_slice(epk);
    salt[32..].copy_from_slice(rpk);
    let h = hkdf::Hkdf::<Sha256>::new(Some(&salt), shared);
    let mut out = Zeroizing::new([0u8; 32]);
    h.expand(HKDF_INFO, &mut *out)
        .expect("32 bytes is a valid HKDF length");
    out
}

/// Seals `key` to the X25519 key in `key_path`.
pub fn pem_wrap(key_path: &Path, key: &[u8; 32]) -> Result<String> {
    let rpk = PublicKey::from(&read_x25519(key_path)?);
    let mut esk_bytes = Zeroizing::new([0u8; 32]);
    rand::rng().fill_bytes(&mut *esk_bytes);
    let esk = StaticSecret::from(*esk_bytes);
    let epk = PublicKey::from(&esk);
    let shared = Zeroizing::new(*esk.diffie_hellman(&rpk).as_bytes());
    let k = kek(&shared, epk.as_bytes(), rpk.as_bytes());
    let mut nonce = [0u8; 24];
    rand::rng().fill_bytes(&mut nonce);
    let ct = XChaCha20Poly1305::new((&*k).into())
        .encrypt(
            &nonce_arr(&nonce),
            Payload {
                msg: key,
                aad: WRAP_MAGIC.as_bytes(),
            },
        )
        .map_err(|_| anyhow!("vault key wrap failed"))?;
    Ok(format!(
        "{WRAP_MAGIC}\n{}\n{}\n{}\n",
        hex::encode(epk.as_bytes()),
        hex::encode(nonce),
        hex::encode(ct)
    ))
}

/// Opens a wrapped key with the X25519 key in `key_path`.
pub fn pem_unwrap(key_path: &Path, wrapped: &str) -> Result<Zeroizing<[u8; 32]>> {
    let mut lines = wrapped.lines();
    if lines.next() != Some(WRAP_MAGIC) {
        bail!("the wrapped vault key is not {WRAP_MAGIC}");
    }
    let mut field = |n: usize| -> Result<Vec<u8>> {
        let v = hex::decode(lines.next().unwrap_or("").trim())
            .context("the wrapped vault key is corrupt")?;
        if n > 0 && v.len() != n {
            bail!("the wrapped vault key is corrupt");
        }
        Ok(v)
    };
    let epk: [u8; 32] = field(32)?.try_into().expect("checked length");
    let nonce = field(24)?;
    let ct = field(48)?;
    let sk = read_x25519(key_path)?;
    let rpk = PublicKey::from(&sk);
    let shared = Zeroizing::new(*sk.diffie_hellman(&PublicKey::from(epk)).as_bytes());
    let k = kek(&shared, &epk, rpk.as_bytes());
    let plain = Zeroizing::new(
        XChaCha20Poly1305::new((&*k).into())
            .decrypt(
                &nonce_arr(&nonce),
                Payload {
                    msg: &ct,
                    aad: WRAP_MAGIC.as_bytes(),
                },
            )
            .map_err(|_| anyhow!("this PEM key does not open the wrapped vault key"))?,
    );
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&plain);
    Ok(out)
}

/// Writes a wrapped key file (0600), replacing any earlier one only when
/// `replace` is set.
pub fn write_wrapped(path: &Path, text: &str, replace: bool) -> Result<()> {
    write_private(path, text.as_bytes(), !replace)
}

// ---- TPM2 -------------------------------------------------------------------

/// Runs one tpm2-tools program. `stdin` is written and closed; stdout is
/// returned. Tests replace it.
pub trait TpmRunner: Fn(&str, &[String], &[u8]) -> Result<Vec<u8>> {}
impl<F: Fn(&str, &[String], &[u8]) -> Result<Vec<u8>>> TpmRunner for F {}

/// The real runner: the program from PATH, an environment holding only
/// PATH and TPM2TOOLS_TCTI, stdin piped, stderr kept for the error.
pub fn exec_tpm(program: &str, args: &[String], stdin: &[u8]) -> Result<Vec<u8>> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for k in ["PATH", "TPM2TOOLS_TCTI"] {
        if let Ok(v) = std::env::var(k) {
            cmd.env(k, v);
        }
    }
    let mut child = cmd
        .spawn()
        .with_context(|| format!("{program} (install tpm2-tools)"))?;
    if let Some(mut i) = child.stdin.take() {
        i.write_all(stdin)?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        let line = why.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        bail!(
            "{program} failed: {}",
            line.chars().take(200).collect::<String>()
        );
    }
    Ok(out.stdout)
}

/// The sealed blob's files under the TPM backend's directory.
pub struct TpmFiles {
    pub public: PathBuf,
    pub private: PathBuf,
}

impl TpmFiles {
    pub fn in_dir(dir: &Path) -> Self {
        Self {
            public: dir.join("seal.pub"),
            private: dir.join("seal.priv"),
        }
    }
    pub fn exist(&self) -> bool {
        self.public.exists() && self.private.exists()
    }
}

fn s(p: &Path) -> String {
    p.display().to_string()
}

/// Runs one tpm2-tools step, then flushes the transient objects it left
/// loaded. Each tool saves its object to a context file and keeps it loaded,
/// so without a resource manager (/dev/tpm0, a simulator) the TPM runs out
/// of object slots after three steps. Under /dev/tpmrm0 or tabrmd the flush
/// finds nothing; its failure never hides the step's own result.
fn step(run: &impl TpmRunner, program: &str, args: &[String], stdin: &[u8]) -> Result<Vec<u8>> {
    let out = run(program, args, stdin);
    let _ = run("tpm2_flushcontext", &["-t".into()], b"");
    out
}

/// Creates the owner primary key in a scratch context file. The template is
/// fixed, so the same TPM recreates the same primary each time.
fn primary(run: &impl TpmRunner, scratch: &Path) -> Result<PathBuf> {
    let ctx = scratch.join("primary.ctx");
    step(
        run,
        "tpm2_createprimary",
        &[
            "-Q".into(),
            "-C".into(),
            "o".into(),
            "-g".into(),
            "sha256".into(),
            "-G".into(),
            "ecc".into(),
            "-c".into(),
            s(&ctx),
        ],
        b"",
    )?;
    Ok(ctx)
}

/// Seals `key` to this TPM, writing the blob into `dir`.
pub fn tpm_seal(run: &impl TpmRunner, dir: &Path, key: &[u8; 32]) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let scratch = tempfile::tempdir_in(dir)?;
    let ctx = primary(run, scratch.path())?;
    let f = TpmFiles::in_dir(dir);
    step(
        run,
        "tpm2_create",
        &[
            "-Q".into(),
            "-C".into(),
            s(&ctx),
            "-g".into(),
            "sha256".into(),
            "-i".into(),
            "-".into(),
            "-u".into(),
            s(&f.public),
            "-r".into(),
            s(&f.private),
        ],
        key,
    )?;
    if !f.exist() {
        bail!("tpm2_create wrote no sealed key");
    }
    Ok(())
}

/// Unseals the master key from the blob in `dir`.
pub fn tpm_unseal(run: &impl TpmRunner, dir: &Path) -> Result<Zeroizing<[u8; 32]>> {
    let f = TpmFiles::in_dir(dir);
    if !f.exist() {
        bail!("no TPM-sealed vault key in {}", dir.display());
    }
    let scratch = tempfile::tempdir_in(dir)?;
    let ctx = primary(run, scratch.path())?;
    let seal = scratch.path().join("seal.ctx");
    step(
        run,
        "tpm2_load",
        &[
            "-Q".into(),
            "-C".into(),
            s(&ctx),
            "-u".into(),
            s(&f.public),
            "-r".into(),
            s(&f.private),
            "-c".into(),
            s(&seal),
        ],
        b"",
    )?;
    let out = Zeroizing::new(step(run, "tpm2_unseal", &["-c".into(), s(&seal)], b"")?);
    if out.len() != 32 {
        bail!("the TPM returned a vault key of the wrong length");
    }
    let mut k = Zeroizing::new([0u8; 32]);
    k.copy_from_slice(&out);
    Ok(k)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn pem_round_trip_and_wrong_key() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.pem");
        let b = d.path().join("b.pem");
        pem_keygen(&a).unwrap();
        pem_keygen(&b).unwrap();
        assert!(pem_keygen(&a).is_err(), "keygen never replaces a key");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&a).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let key = [7u8; 32];
        let w = pem_wrap(&a, &key).unwrap();
        assert!(!w.contains(&hex::encode(key)));
        assert_eq!(*pem_unwrap(&a, &w).unwrap(), key);
        assert!(pem_unwrap(&b, &w).is_err());
        let mut lines: Vec<String> = w.lines().map(str::to_string).collect();
        let ct = &mut lines[3];
        let flip = if ct.ends_with('0') { "1" } else { "0" };
        ct.replace_range(ct.len() - 1.., flip);
        let tampered = lines.join("\n");
        assert!(pem_unwrap(&a, &tampered).is_err());
        // Two seals of one key differ (fresh ephemeral key and nonce).
        assert_ne!(pem_wrap(&a, &key).unwrap(), w);
    }

    #[test]
    fn openssl_format_is_read() {
        // RFC 8410 example private key (section 10.3).
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("k.pem");
        std::fs::write(
            &p,
            "-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VuBCIEINAOV4K8Ug6XJ0DqYM5Y4iVuOS6ZL+nMNDdDUoo5Yhxv\n-----END PRIVATE KEY-----\n",
        )
        .unwrap();
        let w = pem_wrap(&p, &[1u8; 32]).unwrap();
        assert_eq!(*pem_unwrap(&p, &w).unwrap(), [1u8; 32]);
        std::fs::write(&p, "-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEINTuctv5E1hK1bbY8fdp+K06/nwoy/HU++CXqI9EdVhC\n-----END PRIVATE KEY-----\n").unwrap();
        let e = pem_wrap(&p, &[1u8; 32]).unwrap_err().to_string();
        assert!(
            e.contains("not an X25519"),
            "an Ed25519 key is refused: {e}"
        );
    }

    /// A fake TPM: seal stores stdin in seal.priv, unseal reads it back.
    #[test]
    fn tpm_seal_and_unseal_use_fixed_argv_and_stdin() {
        let d = tempfile::tempdir().unwrap();
        let calls = Mutex::new(Vec::<(String, Vec<String>)>::new());
        let run = |p: &str, a: &[String], input: &[u8]| -> Result<Vec<u8>> {
            calls.lock().unwrap().push((p.into(), a.to_vec()));
            let after = |flag: &str| a[a.iter().position(|x| x == flag).unwrap() + 1].clone();
            match p {
                "tpm2_createprimary" => std::fs::write(after("-c"), b"p")?,
                "tpm2_create" => {
                    std::fs::write(after("-u"), b"pub")?;
                    std::fs::write(after("-r"), input)?;
                }
                "tpm2_load" => std::fs::write(after("-c"), std::fs::read(after("-r"))?)?,
                "tpm2_unseal" => return Ok(std::fs::read(after("-c"))?),
                "tpm2_flushcontext" => assert_eq!(a, ["-t"]),
                _ => bail!("unexpected {p}"),
            }
            Ok(Vec::new())
        };
        let key = [9u8; 32];
        tpm_seal(&run, d.path(), &key).unwrap();
        assert_eq!(*tpm_unseal(&run, d.path()).unwrap(), key);
        let calls = calls.into_inner().unwrap();
        let progs: Vec<_> = calls
            .iter()
            .map(|c| c.0.as_str())
            .filter(|p| *p != "tpm2_flushcontext")
            .collect();
        // Every step is followed by a flush.
        assert_eq!(calls.len(), progs.len() * 2);
        assert!(
            calls
                .iter()
                .skip(1)
                .step_by(2)
                .all(|c| c.0 == "tpm2_flushcontext")
        );
        assert_eq!(
            progs,
            [
                "tpm2_createprimary",
                "tpm2_create",
                "tpm2_createprimary",
                "tpm2_load",
                "tpm2_unseal"
            ]
        );
        for (_, args) in &calls {
            assert!(
                !args.iter().any(|a| a.contains(&hex::encode(key))),
                "the key is never in argv"
            );
        }
        // No scratch context is left behind.
        let left: Vec<_> = std::fs::read_dir(d.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        let mut left = left;
        left.sort();
        assert_eq!(left, ["seal.priv", "seal.pub"]);
    }
}
