//! The environment a harness starts in: what it needs to find itself, its
//! own settings and the network, and nothing else of ours. Keys and tokens
//! stay out (a harness signs in with its own login), and so do the marks
//! another agent leaves, which would make it think it runs inside one.

use std::ffi::OsString;

const KEEP: &[&str] = &[
    "HOME",
    "PATH",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LANGUAGE",
    "TZ",
    "TMPDIR",
    "SSH_AUTH_SOCK",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    // Where the login is kept on a Linux desktop.
    "DBUS_SESSION_BUS_ADDRESS",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    // Where each harness keeps its settings and sign-in.
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "PI_CODING_AGENT_DIR",
];
const KEEP_PREFIX: &[&str] = &["LC_", "XDG_"];

pub fn kept(name: &str) -> bool {
    KEEP.contains(&name) || KEEP_PREFIX.iter().any(|p| name.starts_with(p))
}

fn with(own: [(&str, &str); 2]) -> Vec<(OsString, OsString)> {
    std::env::vars_os()
        .filter(|(k, _)| k.to_str().is_some_and(kept))
        .chain(own.map(|(k, v)| (k.into(), v.into())))
        .collect()
}

/// For a run whose output is read by a program.
pub fn clean() -> Vec<(OsString, OsString)> {
    with([("TERM", "dumb"), ("NO_COLOR", "1")])
}

/// For a run in a terminal.
pub fn terminal() -> Vec<(OsString, OsString)> {
    with([("TERM", "xterm-256color"), ("COLORTERM", "truecolor")])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_agent_marks_stay_out() {
        for k in [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "GITHUB_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "CLAUDECODE",
            "CLAUDE_CODE_ENTRYPOINT",
            "KLS_DATABASE_URL",
            "LD_PRELOAD",
        ] {
            assert!(!kept(k), "{k}");
        }
        for k in ["PATH", "HOME", "LC_ALL", "XDG_RUNTIME_DIR", "CODEX_HOME"] {
            assert!(kept(k), "{k}");
        }
    }
}
