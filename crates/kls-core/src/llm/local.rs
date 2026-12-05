//! A broker on the machine Keleustes runs on ("This machine" in Add broker):
//! the `kls-broker` installed beside `keleustes` (Homebrew and Nix install
//! both) or on PATH joins with a broker token written to its stdin, never
//! argv, then installs itself as the user's service.

use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The broker binary's name.
pub const BIN: &str = "kls-broker";

/// The `kls-broker` beside this executable, else on PATH. None on Windows,
/// where the broker does not run.
pub fn find() -> Option<PathBuf> {
    if cfg!(windows) {
        return None;
    }
    let beside = std::env::current_exe()
        .ok()
        .and_then(|e| e.canonicalize().ok())
        .and_then(|e| e.parent().map(|d| d.join(BIN)));
    if let Some(p) = beside.filter(|p| p.is_file()) {
        return Some(p);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(BIN))
        .find(|p| p.is_file())
}

/// Joins the broker at `exe` with `token` and starts it as a service.
/// Returns what the broker printed, for the person who asked.
pub fn enroll(exe: &Path, token: &str) -> Result<String> {
    if !token.starts_with("kls1.") || token.chars().any(|c| c.is_whitespace()) {
        bail!("not a join token");
    }
    let mut child = Command::new(exe)
        .arg("join")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("start {}", exe.display()))?;
    child
        .stdin
        .take()
        .context("kls-broker stdin")?
        .write_all(token.as_bytes())?;
    let join = child.wait_with_output()?;
    if !join.status.success() {
        bail!("kls-broker join: {}", first_line(&join.stderr));
    }
    let svc = Command::new(exe)
        .args(["service", "install"])
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("start {}", exe.display()))?;
    if !svc.status.success() {
        bail!("kls-broker service install: {}", first_line(&svc.stderr));
    }
    Ok(format!(
        "{}\n{}",
        String::from_utf8_lossy(&join.stdout).trim(),
        String::from_utf8_lossy(&svc.stdout).trim()
    ))
}

fn first_line(b: &[u8]) -> String {
    String::from_utf8_lossy(b)
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("failed")
        .chars()
        .take(300)
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A stand-in broker records its argv and stdin; the token reaches stdin
    /// only.
    #[test]
    fn enroll_writes_the_token_to_stdin_then_installs_the_service() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("log");
        let exe = d.path().join("kls-broker");
        std::fs::write(
            &exe,
            format!(
                "#!/bin/sh\necho \"argv: $*\" >> {log}\nif [ \"$1\" = join ]; then cat >> {log}; echo >> {log}; echo joined; else echo installed; fi\n",
                log = log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = enroll(&exe, "kls1.abc").unwrap();
        assert_eq!(out, "joined\ninstalled");
        let log = std::fs::read_to_string(&log).unwrap();
        assert_eq!(log, "argv: join\nkls1.abc\nargv: service install\n");
        assert!(enroll(&exe, "kls1.a b").is_err());
        assert!(enroll(&exe, "nope").is_err());
    }
}
