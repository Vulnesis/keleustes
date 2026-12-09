//! Replacing a binary, possibly one that is running.

use anyhow::{Context, Result, anyhow};
use std::path::{Path, PathBuf};

/// Where the replaced binary is kept (`belai.prev`, `belai.prev.exe`).
pub fn prev_path(dest: &Path) -> PathBuf {
    sibling(dest, "", ".prev")
}

/// A fresh name beside `dest` to download into: same file system, so the
/// rename is atomic, and the same extension, so Windows runs it.
pub fn staged_path(dest: &Path) -> PathBuf {
    sibling(
        dest,
        ".",
        &format!(".new-{}", uuid::Uuid::new_v4().simple()),
    )
}

fn sibling(dest: &Path, before: &str, after: &str) -> PathBuf {
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (stem, ext) = match name.strip_suffix(".exe") {
        Some(s) => (s.to_string(), ".exe"),
        None => (name, ""),
    };
    dest.with_file_name(format!("{before}{stem}{after}{ext}"))
}

pub fn make_executable(p: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755))
            .with_context(|| format!("make {} executable", p.display()))?;
    }
    #[cfg(not(unix))]
    let _ = p;
    Ok(())
}

/// Puts `staged` in place of `dest` and keeps the old file as
/// [`prev_path`]. On failure `dest` is as it was.
pub fn replace(staged: &Path, dest: &Path) -> Result<()> {
    let prev = prev_path(dest);
    #[cfg(not(windows))]
    {
        // `dest` never goes missing: the backup is a second link (or a copy
        // where links are refused), then one rename replaces it.
        let tmp = staged_path(&prev);
        std::fs::hard_link(dest, &tmp)
            .or_else(|_| std::fs::copy(dest, &tmp).map(|_| ()))
            .and_then(|()| std::fs::rename(&tmp, &prev))
            .inspect_err(|_| {
                let _ = std::fs::remove_file(&tmp);
            })
            .with_context(|| format!("keep {}", prev.display()))?;
        std::fs::rename(staged, dest).with_context(|| format!("replace {}", dest.display()))?;
    }
    #[cfg(windows)]
    {
        // A running exe cannot be overwritten or deleted, but it can be
        // renamed. An old backup that still runs is moved aside as well.
        if prev.exists() && std::fs::remove_file(&prev).is_err() {
            std::fs::rename(&prev, staged_path(&prev))
                .with_context(|| format!("move {} aside", prev.display()))?;
        }
        std::fs::rename(dest, &prev).with_context(|| format!("keep {}", prev.display()))?;
        if let Err(e) = std::fs::rename(staged, dest) {
            let _ = std::fs::rename(&prev, dest);
            return Err(e).with_context(|| format!("replace {}", dest.display()));
        }
    }
    Ok(())
}

/// Whether this user can add and rename files in the binary's directory.
pub fn dir_writable(exe: &Path) -> bool {
    let probe = staged_path(exe);
    match std::fs::File::options()
        .create_new(true)
        .write(true)
        .open(&probe)
    {
        Ok(_) => std::fs::remove_file(&probe).is_ok(),
        Err(_) => false,
    }
}

/// SHA-256 of a file, without reading it into memory.
pub fn sha256(p: &Path) -> Result<String> {
    use sha2::Digest;
    let mut f = std::fs::File::open(p).with_context(|| format!("open {}", p.display()))?;
    let mut h = sha2::Sha256::new();
    std::io::copy(&mut f, &mut h).map_err(|e| anyhow!("read {}: {e}", p.display()))?;
    Ok(hex::encode(h.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_and_keeps_the_old_one() {
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("belai");
        for (i, old) in ["one", "two"].iter().enumerate() {
            std::fs::write(&dest, old).unwrap();
            let staged = staged_path(&dest);
            std::fs::write(&staged, format!("new{i}")).unwrap();
            replace(&staged, &dest).unwrap();
            assert_eq!(std::fs::read_to_string(&dest).unwrap(), format!("new{i}"));
            assert_eq!(
                std::fs::read_to_string(d.path().join("belai.prev")).unwrap(),
                *old
            );
        }
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 2, "no litter");
    }

    #[test]
    fn a_failed_swap_leaves_the_binary() {
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("belai");
        std::fs::write(&dest, "old").unwrap();
        assert!(replace(&d.path().join("missing"), &dest).is_err());
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "old");
    }

    #[test]
    fn names() {
        assert_eq!(
            prev_path(Path::new("/b/belai.exe")),
            Path::new("/b/belai.prev.exe")
        );
        assert_eq!(prev_path(Path::new("/b/belai")), Path::new("/b/belai.prev"));
    }
}
