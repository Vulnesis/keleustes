//! `GET /v1/nonces` for belai (docs/nonce-endpoint-spec.md).
//!
//! Nonces are signed, not stored: 16 random bytes and an expiry, with an
//! HMAC-SHA256 keyed by the broker's secret and bound to the caller's key
//! hash, so a nonce issued to one client key never verifies for another and
//! nothing is written per nonce. Expiry is 24 hours after issue.

use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::Serialize;
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

pub const TTL_MS: i64 = 24 * 60 * 60 * 1000;
pub const MAX_COUNT: usize = 64;
pub const DEFAULT_COUNT: usize = 16;
/// Every mode this broker accepts in `X-Vulnetix-Nonce-Mode`.
pub const MODES: [&str; 3] = ["observe", "enforce", "canonical"];

const RAND: usize = 16;
const MAC: usize = 16;

#[derive(Clone)]
pub struct Issuer {
    secret: [u8; 32],
}

impl std::fmt::Debug for Issuer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Issuer { .. }")
    }
}

#[derive(Debug, Serialize, PartialEq)]
pub struct NonceResponse {
    pub nonces: Vec<String>,
    pub count: usize,
    pub expires_at: String,
    pub modes: Vec<&'static str>,
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl Issuer {
    pub fn new(secret: [u8; 32]) -> Self {
        Issuer { secret }
    }

    fn mac(&self, principal: &str, body: &[u8]) -> [u8; MAC] {
        let mut m = HmacSha256::new_from_slice(&self.secret).expect("any key length");
        m.update(b"kls-broker-nonce-v1\0");
        m.update(principal.as_bytes());
        m.update(b"\0");
        m.update(body);
        let full = m.finalize().into_bytes();
        let mut out = [0u8; MAC];
        out.copy_from_slice(&full[..MAC]);
        out
    }

    /// One nonce for `principal` (the caller's key hash) expiring at `exp`.
    pub fn mint_at(&self, principal: &str, exp: i64) -> String {
        let mut body = [0u8; RAND + 8];
        rand::rng().fill_bytes(&mut body[..RAND]);
        body[RAND..].copy_from_slice(&exp.to_be_bytes());
        let mac = self.mac(principal, &body);
        let mut all = body.to_vec();
        all.extend_from_slice(&mac);
        hex::encode(all)
    }

    /// The response to `GET /v1/nonces?count=n`.
    pub fn issue(&self, principal: &str, count: Option<usize>) -> NonceResponse {
        let n = count.unwrap_or(DEFAULT_COUNT).clamp(1, MAX_COUNT);
        let exp = now_ms() + TTL_MS;
        let nonces: Vec<String> = (0..n).map(|_| self.mint_at(principal, exp)).collect();
        NonceResponse {
            count: nonces.len(),
            nonces,
            expires_at: rfc3339(exp),
            modes: MODES.to_vec(),
        }
    }

    /// Whether `nonce` was issued to `principal` and is unexpired at `now`.
    pub fn valid_at(&self, principal: &str, nonce: &str, now: i64) -> bool {
        let Ok(raw) = hex::decode(nonce) else {
            return false;
        };
        if raw.len() != RAND + 8 + MAC {
            return false;
        }
        let (body, mac) = raw.split_at(RAND + 8);
        let want = self.mac(principal, body);
        // Constant time: the comparison does not stop at the first mismatch.
        if want.iter().zip(mac).fold(0u8, |acc, (a, b)| acc | (a ^ b)) != 0 {
            return false;
        }
        let exp = i64::from_be_bytes(body[RAND..].try_into().unwrap());
        exp > now
    }

    pub fn valid(&self, principal: &str, nonce: &str) -> bool {
        self.valid_at(principal, nonce, now_ms())
    }
}

/// RFC 3339 UTC from Unix ms, without a time crate.
pub fn rfc3339(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, m, s) = (rem / 3600, rem % 3600 / 60, rem % 60);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonces_verify_only_for_their_principal_and_until_expiry() {
        let i = Issuer::new([7; 32]);
        let r = i.issue("key-a", Some(3));
        assert_eq!(r.count, 3);
        assert_eq!(r.modes, ["observe", "enforce", "canonical"]);
        for n in &r.nonces {
            assert_eq!(n.len(), 80);
            assert!(i.valid("key-a", n));
            assert!(!i.valid("key-b", n));
            assert!(!Issuer::new([8; 32]).valid("key-a", n));
        }
        let old = i.mint_at("key-a", 1000);
        assert!(i.valid_at("key-a", &old, 999));
        assert!(!i.valid_at("key-a", &old, 1000));
        let mut bad = r.nonces[0].clone().into_bytes();
        bad[0] = if bad[0] == b'0' { b'1' } else { b'0' };
        assert!(!i.valid("key-a", std::str::from_utf8(&bad).unwrap()));
        assert!(!i.valid("key-a", "zz"));
    }

    #[test]
    fn count_is_clamped() {
        let i = Issuer::new([1; 32]);
        assert_eq!(i.issue("p", Some(500)).count, MAX_COUNT);
        assert_eq!(i.issue("p", Some(0)).count, 1);
        assert_eq!(i.issue("p", None).count, DEFAULT_COUNT);
    }

    #[test]
    fn rfc3339_formats_known_instants() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_790_000_000_000), "2026-09-21T14:13:20Z");
        assert_eq!(rfc3339(951_782_400_000), "2000-02-29T00:00:00Z");
    }
}
