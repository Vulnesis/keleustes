//! GitHub releases: which is the latest, and whether a download is it.

use crate::component::Component;
use crate::sys::Sys;
use crate::version::Version;
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// The release signing key (install.sh's `RELEASE_PUBLIC_KEY`): the base64 of
/// the raw Ed25519 public key that signs `checksums.txt` into
/// `checksums.txt.sig`.
pub const RELEASE_PUBLIC_KEY: &str = "Xo9QjUnzvYeW1ifTmxORoEjP+koOJc3NSd0gXGGk0W4=";

/// Largest `checksums.txt` or signature taken.
const MAX_CHECKSUMS: usize = 256 * 1024;

/// The SHA-256 `checksums.txt` lists for `asset` (`<hex>  [*]<asset>`).
pub fn expected_sha256(checksums: &str, asset: &str) -> Option<String> {
    entries(checksums)
        .find(|(_, name)| *name == asset)
        .map(|(hash, _)| hash)
}

/// The `(sha256, asset)` lines of a `checksums.txt`.
pub fn entries(checksums: &str) -> impl Iterator<Item = (String, &str)> {
    checksums.lines().filter_map(|l| {
        let mut it = l.split_whitespace();
        let (hash, name) = (it.next()?, it.next()?);
        (it.next().is_none() && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| (hash.to_ascii_lowercase(), name.trim_start_matches('*')))
    })
}

/// Checks `checksums.txt` against its signature.
pub fn verify_signature(checksums: &[u8], sig_b64: &str, key_b64: &str) -> Result<()> {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    let key: [u8; 32] = STANDARD
        .decode(key_b64.trim())?
        .try_into()
        .map_err(|_| anyhow!("the release key is not 32 bytes"))?;
    let sig: [u8; 64] = STANDARD
        .decode(sig_b64.trim())
        .context("checksums.txt.sig is not base64")?
        .try_into()
        .map_err(|_| anyhow!("checksums.txt.sig is not a 64-byte signature"))?;
    VerifyingKey::from_bytes(&key)?
        .verify(checksums, &Signature::from_bytes(&sig))
        .map_err(|_| anyhow!("checksums.txt does not match its signature"))
}

/// The assets of one tag. Never `latest/download`: a release published
/// between two requests would mix two versions.
pub fn base(sys: &dyn Sys, c: Component, v: &Version) -> String {
    format!(
        "{}/{}/releases/download/{}",
        sys.github(),
        c.repo(),
        v.tag()
    )
}

/// The latest stable release, from where `releases/latest` redirects (no API
/// call, so no rate limit).
pub async fn latest(sys: &dyn Sys, c: Component) -> Result<Version> {
    let url = format!("{}/{}/releases/latest", sys.github(), c.repo());
    let to = sys
        .redirect(&url)
        .await?
        .ok_or_else(|| anyhow!("{} has no stable release", c.repo()))?;
    let tag = to
        .split_once("/releases/tag/")
        .map(|(_, t)| t)
        .ok_or_else(|| anyhow!("{} has no stable release", c.repo()))?;
    Version::parse(tag)
        .filter(Version::stable)
        .ok_or_else(|| anyhow!("the latest release of {} is not a version", c.repo()))
}

/// The `checksums.txt` of `v` as published, for recognising an installed
/// binary. `None` when there is no such release.
pub async fn checksums(sys: &dyn Sys, c: Component, v: &Version) -> Result<Option<String>> {
    let url = format!("{}/checksums.txt", base(sys, c, v));
    sys.fetch(&url, MAX_CHECKSUMS)
        .await?
        .map(|b| String::from_utf8(b).context("checksums.txt is not text"))
        .transpose()
}

/// The `checksums.txt` of `v`, refused unless the pinned key signed it.
pub async fn signed_checksums(sys: &dyn Sys, c: Component, v: &Version) -> Result<String> {
    let sums = checksums(sys, c, v)
        .await?
        .ok_or_else(|| anyhow!("{} {v} has no checksums.txt", c.label()))?;
    let url = format!("{}/checksums.txt.sig", base(sys, c, v));
    let Some(sig) = sys.fetch(&url, MAX_CHECKSUMS).await? else {
        bail!(
            "{} {v} is not signed, so it is not installed automatically",
            c.label()
        );
    };
    verify_signature(
        sums.as_bytes(),
        &String::from_utf8_lossy(&sig),
        sys.release_key(),
    )?;
    Ok(sums)
}
