//! Webhook secrets are derived, not stored: HKDF-SHA256 of one random master
//! key (sealed in the vault) over the hook's path and a generation number.
//! Setting a hook up again gives the same secret, and one repository's
//! secret says nothing about another's.

use anyhow::{Context, Result, bail};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use kls_core::Core;
use rand::RngCore;
use sha2::Sha256;
use zeroize::Zeroizing;

/// The vault blob holding the master key.
pub const MASTER_BLOB: &str = "ingress.master";

pub type Master = Zeroizing<Vec<u8>>;

/// The master key, made on first use.
pub async fn master(core: &Core) -> Result<Master> {
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _g = ONE.lock().await;
    let v = kls_core::vault::vault(core).await?;
    if let Some(k) = v.get_blob(MASTER_BLOB).await? {
        return checked(k);
    }
    let mut k = Zeroizing::new(vec![0u8; 32]);
    rand::rng().fill_bytes(&mut k);
    v.put_blob(MASTER_BLOB, &k).await?;
    // Read back: another Keleustes process may have written last.
    checked(
        v.get_blob(MASTER_BLOB)
            .await?
            .context("the webhook master key was not kept")?,
    )
}

fn checked(k: Master) -> Result<Master> {
    if k.len() != 32 {
        bail!("the webhook master key is corrupt");
    }
    Ok(k)
}

/// The secret of `path` (64 hex characters).
pub fn derive(master: &[u8], path: &str, generation: i64) -> Zeroizing<String> {
    let h = Hkdf::<Sha256>::new(Some(b"keleustes-webhook-v1"), master);
    let mut out = Zeroizing::new([0u8; 32]);
    h.expand(format!("{generation}\n{path}").as_bytes(), out.as_mut())
        .expect("32 bytes is a valid HKDF length");
    Zeroizing::new(hex::encode(*out))
}

/// Checks a body's signature as it streams past.
pub struct Verifier(Hmac<Sha256>);

impl Verifier {
    pub fn new(secret: &str) -> Self {
        Self(Hmac::new_from_slice(secret.as_bytes()).expect("HMAC takes any key length"))
    }

    pub fn update(&mut self, chunk: &[u8]) {
        self.0.update(chunk);
    }

    /// Constant time.
    pub fn matches(self, signature: &[u8]) -> bool {
        self.0.verify_slice(signature).is_ok()
    }
}

/// Compares a token sent as is (GitLab) without leaking where it differs.
pub fn token_matches(secret: &str, sent: &[u8]) -> bool {
    let mac = |b: &[u8]| {
        let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("any key length");
        m.update(b);
        m
    };
    let sent = mac(sent).finalize().into_bytes();
    mac(secret.as_bytes()).verify(&sent).is_ok()
}
