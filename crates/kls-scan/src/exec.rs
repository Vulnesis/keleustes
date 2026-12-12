//! Running a fixed argv with a deadline, no shell, no prompts.

use std::path::Path;
use std::time::Duration;

/// What a command printed.
#[derive(Clone, Debug, Default)]
pub struct Out {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Runs `program args...` in `dir` (when given). None when it could not
/// start or ran past `timeout`. Prompts are disabled: git and the forge
/// CLIs must never wait on a terminal.
pub async fn run(
    program: &Path,
    args: &[&str],
    dir: Option<&Path>,
    timeout: Duration,
) -> Option<Out> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GLAB_NO_PROMPT", "1")
        .env("NO_COLOR", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    let out = tokio::time::timeout(timeout, cmd.output())
        .await
        .ok()?
        .ok()?;
    Some(Out {
        ok: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

/// The first version-looking word ("2.47.1", "v1.61.0") in `s`.
pub fn version_in(s: &str) -> String {
    for w in s.split(|c: char| {
        c.is_whitespace() || c == ',' || c == '_' || c == '(' || c == ')' || c == '"'
    }) {
        let w = w.trim_start_matches(['v', 'V']).trim_start_matches("go");
        let mut parts = w.split('.');
        let numeric = |p: Option<&str>| {
            p.is_some_and(|p| !p.is_empty() && p.chars().next().is_some_and(|c| c.is_ascii_digit()))
        };
        if numeric(parts.next()) && numeric(parts.next()) {
            return w.trim_end_matches('.').chars().take(40).collect();
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(version_in("git version 2.47.1"), "2.47.1");
        assert_eq!(version_in("GitHub Copilot CLI 1.0.124."), "1.0.124");
        assert_eq!(version_in("gh version 2.62.0 (2024-11-14)"), "2.62.0");
        assert_eq!(version_in("go version go1.23.4 linux/amd64"), "1.23.4");
        assert_eq!(version_in("OpenSSH_9.9p1, OpenSSL 3.4.0"), "9.9p1");
        assert_eq!(version_in("semgrep 1.99.0"), "1.99.0");
        assert_eq!(version_in("v1.61.0"), "1.61.0");
    }
}
