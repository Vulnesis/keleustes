//! Signing keys this user has: SSH public keys in ~/.ssh, OpenPGP secret
//! keys gpg holds, and gitsign. Only fingerprints and public metadata.

use base64::Engine;
use kls_proto::v1 as pb;
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::Duration;

/// "SHA256:<base64>" of an OpenSSH public key line ("ssh-ed25519 AAAA...
/// comment"), as `ssh-keygen -lf` prints it.
pub fn ssh_fingerprint(line: &str) -> Option<String> {
    let mut f = line.split_whitespace();
    let first = f.next()?;
    // Lines may start with options (authorized_keys style); the blob is the
    // word after the algorithm.
    let blob =
        if first.starts_with("ssh-") || first.starts_with("ecdsa-") || first.starts_with("sk-") {
            f.next()?
        } else {
            first
        };
    let raw = base64::engine::general_purpose::STANDARD
        .decode(blob)
        .ok()?;
    if raw.len() < 16 {
        return None;
    }
    let d = Sha256::digest(&raw);
    Some(format!(
        "SHA256:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(d)
    ))
}

/// The SSH public keys in `ssh_dir`.
pub fn ssh_keys(ssh_dir: &Path) -> Vec<pb::ReadinessKey> {
    let Ok(rd) = std::fs::read_dir(ssh_dir) else {
        return Vec::new();
    };
    let mut paths: Vec<_> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "pub"))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .take(64)
        .filter_map(|p| {
            let m = std::fs::metadata(&p).ok()?;
            if !m.is_file() || m.len() > 16 * 1024 {
                return None;
            }
            let text = std::fs::read_to_string(&p).ok()?;
            let line = text.lines().next()?.trim();
            let mut f = line.split_whitespace();
            let algorithm = f.next()?.to_string();
            f.next()?;
            Some(pb::ReadinessKey {
                kind: "ssh".into(),
                fingerprint: ssh_fingerprint(line)?,
                path: crate::machine::home_rel(&p),
                algorithm,
                comment: f.collect::<Vec<_>>().join(" ").chars().take(120).collect(),
            })
        })
        .collect()
}

/// OpenPGP secret keys, from `gpg --list-secret-keys --with-colons`.
pub async fn gpg_keys(gpg: &Path) -> Vec<pb::ReadinessKey> {
    let Some(out) = crate::exec::run(
        gpg,
        &[
            "--batch",
            "--no-tty",
            "--list-secret-keys",
            "--with-colons",
            "--fixed-list-mode",
        ],
        None,
        Duration::from_secs(10),
    )
    .await
    .filter(|o| o.ok) else {
        return Vec::new();
    };
    parse_gpg(&out.stdout)
}

pub fn parse_gpg(s: &str) -> Vec<pb::ReadinessKey> {
    let mut out: Vec<pb::ReadinessKey> = Vec::new();
    for l in s.lines() {
        let f: Vec<&str> = l.split(':').collect();
        match f.first() {
            // sec:validity:length:algo:keyid:created:expires:...
            Some(&"sec") => {
                // 'r' revoked, 'e' expired: not usable for signing.
                if matches!(f.get(1), Some(&"r") | Some(&"e")) {
                    continue;
                }
                let algo = match f.get(3).copied().unwrap_or("") {
                    "1" => "rsa",
                    "17" => "dsa",
                    "19" => "ecdsa",
                    "22" => "eddsa",
                    _ => "openpgp",
                };
                out.push(pb::ReadinessKey {
                    kind: "openpgp".into(),
                    fingerprint: f.get(4).copied().unwrap_or("").to_string(),
                    path: String::new(),
                    algorithm: format!("{algo}{}", f.get(2).copied().unwrap_or("")),
                    comment: String::new(),
                });
            }
            // The first uid after a sec line names it.
            Some(&"uid") => {
                if let Some(k) = out.last_mut()
                    && k.comment.is_empty()
                {
                    k.comment = f.get(9).copied().unwrap_or("").chars().take(120).collect();
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_matches_ssh_keygen() {
        // ssh-keygen -lf of this key prints this fingerprint.
        let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl test@example";
        assert_eq!(
            ssh_fingerprint(key).as_deref(),
            Some("SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU")
        );
        assert_eq!(ssh_fingerprint("ssh-ed25519 not-base64!"), None);
    }

    #[test]
    fn reads_pub_files_only() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("id_ed25519.pub"),
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl me@host\n",
        )
        .unwrap();
        std::fs::write(d.path().join("id_ed25519"), "PRIVATE").unwrap();
        let k = ssh_keys(d.path());
        assert_eq!(k.len(), 1);
        assert_eq!(k[0].algorithm, "ssh-ed25519");
        assert_eq!(k[0].comment, "me@host");
    }

    #[test]
    fn parses_gpg_colons() {
        let s = "sec:u:255:22:ABCDEF0123456789:1700000000:::u:::scESC:::+:::ed25519:::0:\n\
                 fpr:::::::::0123ABCDEF0123456789:\n\
                 uid:u::::1700000000::HASH::Ada <ada@example.com>::::::::::0:\n\
                 sec:r:4096:1:1111111111111111:1600000000:::-:::sc:::+::::::0:\n";
        let k = parse_gpg(s);
        assert_eq!(k.len(), 1);
        assert_eq!(k[0].fingerprint, "ABCDEF0123456789");
        assert_eq!(k[0].algorithm, "eddsa255");
        assert_eq!(k[0].comment, "Ada <ada@example.com>");
    }
}
