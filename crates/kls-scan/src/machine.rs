//! Which machine and user this is, as a stable key.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// The OS name ("linux", "macos", "windows", ...).
pub fn os() -> &'static str {
    std::env::consts::OS
}

pub fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

pub fn user() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_default()
}

pub fn hostname() -> String {
    if let Ok(h) = std::env::var("HOSTNAME")
        && !h.is_empty()
    {
        return h;
    }
    for p in ["/etc/hostname", "/proc/sys/kernel/hostname"] {
        if let Ok(s) = std::fs::read_to_string(p) {
            let s = s.trim();
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

/// The OS's own machine id, when it has one.
async fn machine_id() -> Option<String> {
    for p in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
        if let Ok(s) = std::fs::read_to_string(p) {
            let s = s.trim();
            if !s.is_empty() {
                return Some(s.to_string());
            }
        }
    }
    let t = std::time::Duration::from_secs(3);
    if cfg!(target_os = "macos") {
        let out = crate::exec::run(
            Path::new("/usr/sbin/ioreg"),
            &["-rd1", "-c", "IOPlatformExpertDevice"],
            None,
            t,
        )
        .await?;
        return out.stdout.lines().find_map(|l| {
            l.contains("IOPlatformUUID")
                .then(|| l.rsplit('"').nth(1).map(str::to_string))
                .flatten()
        });
    }
    if cfg!(windows) {
        let out = crate::exec::run(
            Path::new("reg"),
            &[
                "query",
                r"HKLM\SOFTWARE\Microsoft\Cryptography",
                "/v",
                "MachineGuid",
            ],
            None,
            t,
        )
        .await?;
        return out
            .stdout
            .lines()
            .find(|l| l.contains("MachineGuid"))
            .and_then(|l| l.split_whitespace().last())
            .map(str::to_string);
    }
    None
}

/// sha256(machine id or hostname, OS user), hex.
pub async fn key() -> String {
    let id = machine_id().await.unwrap_or_else(hostname);
    key_of(&id, &user())
}

pub fn key_of(machine_id: &str, user: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"keleustes-readiness-machine\0");
    h.update(machine_id.as_bytes());
    h.update(b"\0");
    h.update(user.as_bytes());
    hex::encode(h.finalize())
}

/// `p` as "~/..." when it is under the home directory.
pub fn home_rel(p: &Path) -> String {
    if let Some(h) = home()
        && let Ok(rest) = p.strip_prefix(&h)
    {
        let rest = rest.to_string_lossy().replace('\\', "/");
        return if rest.is_empty() {
            "~".into()
        } else {
            format!("~/{rest}")
        };
    }
    p.to_string_lossy().into_owned()
}

/// The inverse of [`home_rel`].
pub fn expand(s: &str) -> PathBuf {
    if s == "~" {
        return home().unwrap_or_else(|| PathBuf::from("~"));
    }
    if let Some(rest) = s.strip_prefix("~/")
        && let Some(h) = home()
    {
        return h.join(rest);
    }
    PathBuf::from(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_depends_on_machine_and_user() {
        let a = key_of("m1", "alice");
        assert_eq!(a.len(), 64);
        assert_eq!(a, key_of("m1", "alice"));
        assert_ne!(a, key_of("m1", "bob"));
        assert_ne!(a, key_of("m2", "alice"));
        // Known answer: belai computes the same key (internal/factorylink/readiness.go).
        assert_eq!(
            a,
            "8c55b29528c6077d8766971d2e2d949aac66bb12c142da55a99a6b559c1eb55f"
        );
    }

    #[test]
    fn home_relative_round_trip() {
        if let Some(h) = home() {
            let p = h.join("src").join("x");
            assert_eq!(home_rel(&p), "~/src/x");
            assert_eq!(expand("~/src/x"), p);
            assert_eq!(home_rel(&h), "~");
        }
        assert_eq!(home_rel(Path::new("/srv/git")), "/srv/git");
    }
}
