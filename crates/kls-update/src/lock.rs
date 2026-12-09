//! One update at a time per user, across Keleustes, kls-broker and belai (Go
//! takes the same `flock`). Keleustes and its broker share a Homebrew formula,
//! so two of them upgrading at once would collide.

use anyhow::{Context, Result};
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Held while an update runs; the system releases it if the process dies.
#[derive(Debug)]
pub struct Lock(#[allow(dead_code)] File);

/// `~/.cache/vulnesis/update.lock` (Windows: `%LOCALAPPDATA%\Vulnesis`). Not
/// from `XDG_*`: a service and a desktop session must agree on it.
pub fn path() -> Option<PathBuf> {
    let var = |k: &str| {
        std::env::var_os(k)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let dir = if cfg!(windows) {
        var("LOCALAPPDATA")?.join("Vulnesis")
    } else {
        var("HOME")?.join(".cache").join("vulnesis")
    };
    Some(dir.join("update.lock"))
}

/// Takes the lock at `path`, waiting up to `wait`. `None`: someone else still
/// holds it.
pub async fn take(path: &Path, wait: Duration) -> Result<Option<Lock>> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).with_context(|| format!("create {}", d.display()))?;
    }
    let f = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .with_context(|| format!("open {}", path.display()))?;
    let deadline = Instant::now() + wait;
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(Some(Lock(f))),
            Err(TryLockError::WouldBlock) if Instant::now() >= deadline => return Ok(None),
            Err(TryLockError::WouldBlock) => tokio::time::sleep(Duration::from_millis(200)).await,
            Err(TryLockError::Error(e)) => {
                return Err(e).with_context(|| format!("lock {}", path.display()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn one_holder_at_a_time() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a/update.lock");
        let held = take(&p, Duration::ZERO).await.unwrap();
        assert!(held.is_some());
        assert!(take(&p, Duration::ZERO).await.unwrap().is_none());
        drop(held);
        assert!(take(&p, Duration::ZERO).await.unwrap().is_some());
    }
}
