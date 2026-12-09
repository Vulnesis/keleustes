//! A broker on the machine Keleustes runs on (set up by [`super::bootstrap`]):
//! the `kls-broker` installed beside `keleustes` (Homebrew and Nix install
//! both) or on PATH joins with a broker token written to its stdin, never
//! argv, then installs itself as the user's service.

use crate::belai::launch::BrokerOptions;
use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The broker binary's name.
pub const BIN: &str = "kls-broker";

/// The `kls-broker` beside this executable, else on PATH, else in
/// `~/.local/bin` where an install may put it. None on Windows,
/// where the broker does not run.
pub fn find() -> Option<PathBuf> {
    if cfg!(windows) {
        return None;
    }
    let beside = kls_update::own_exe().and_then(|e| e.parent().map(|d| d.join(BIN)));
    if let Some(p) = beside.filter(|p| p.is_file()) {
        return Some(p);
    }
    kls_scan::which(BIN).or_else(|| {
        let home = PathBuf::from(std::env::var_os("HOME")?);
        Some(home.join(".local/bin").join(BIN)).filter(|p| kls_scan::which::executable(p))
    })
}

/// Joins the broker at `exe` with `token`, written to its stdin.
pub fn join(exe: &Path, token: &str, opts: &BrokerOptions) -> Result<()> {
    if !token.starts_with("kls1.") || token.chars().any(|c| c.is_whitespace()) {
        bail!("not a join token");
    }
    let mut child = Command::new(exe)
        .args(opts.join_args())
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
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!("kls-broker join: {}", first_line(&out.stderr));
    }
    Ok(())
}

/// Writes its service and starts it, replacing one that runs.
pub fn install_service(exe: &Path, opts: &BrokerOptions) -> Result<()> {
    let args = opts.run_args().unwrap_or_default();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    run(exe, &args).map(|_| ())
}

/// The broker installed on this machine, as `kls-broker status` tells it.
#[derive(Clone, Debug, PartialEq)]
pub struct Local {
    pub exe: PathBuf,
    /// Empty when it has not joined.
    pub node_id: String,
    /// Its service is running.
    pub active: bool,
    /// A service is installed, running or not.
    pub installed: bool,
}

/// Asks the broker at `exe` for its join and its service.
pub fn status(exe: &Path) -> Result<Local> {
    let out = run(exe, &["status", "--json"])?;
    // `launchctl print` writes to the same output first.
    let last = out.lines().rev().find(|l| !l.trim().is_empty());
    let v: serde_json::Value =
        serde_json::from_str(last.unwrap_or("")).context("kls-broker status")?;
    let service = v["service"].as_str().unwrap_or("");
    Ok(Local {
        exe: exe.into(),
        node_id: v["node_id"].as_str().unwrap_or("").into(),
        active: service == "active",
        installed: matches!(service, "active" | "inactive"),
    })
}

/// Stops its service and model servers, and has it forget those servers so
/// the next start loads nothing.
pub fn stop(exe: &Path) -> Result<()> {
    run(exe, &["service", "stop", "--forget"]).map(|_| ())
}

/// Stops and starts its service on the binary installed now. Its models load
/// again.
pub fn restart(exe: &Path) -> Result<()> {
    run(exe, &["service", "stop"])?;
    start(exe)
}

pub fn start(exe: &Path) -> Result<()> {
    run(exe, &["service", "start"]).map(|_| ())
}

fn run(exe: &Path, args: &[&str]) -> Result<String> {
    let o = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("start {}", exe.display()))?;
    if !o.status.success() {
        bail!("kls-broker {}: {}", args.join(" "), first_line(&o.stderr));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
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

    /// A stand-in broker records its argv and stdin; the token reaches stdin
    /// only.
    #[test]
    fn join_writes_the_token_to_stdin_then_the_service_is_installed() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("log");
        let exe = d.path().join("kls-broker");
        crate::testing::script(
            &exe,
            &format!(
                "#!/bin/sh\necho \"argv: $*\" >> {log}\nif [ \"$1\" = join ]; then cat >> {log}; echo >> {log}; echo joined; else echo installed; fi\n",
                log = log.display()
            ),
        );
        let opts = BrokerOptions {
            listen: "127.0.0.1:9000".into(),
            replace: true,
            ..Default::default()
        };
        join(&exe, "kls1.abc", &opts).unwrap();
        install_service(&exe, &opts).unwrap();
        let log = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            log,
            "argv: join --replace\nkls1.abc\nargv: service install --listen 127.0.0.1:9000\n"
        );
        assert!(join(&exe, "kls1.a b", &opts).is_err());
        assert!(join(&exe, "nope", &opts).is_err());
    }

    #[test]
    fn status_reads_the_last_line_and_stop_forgets_the_servers() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("log");
        let exe = d.path().join("kls-broker");
        crate::testing::script(
            &exe,
            &format!(
                "#!/bin/sh\necho \"$*\" >> {}\nif [ \"$1\" = status ]; then echo 'gui/501 = {{'; echo '{{\"node_id\":\"b1\",\"service\":\"active\"}}'; fi\nif [ \"$2\" = start ]; then echo 'no service' >&2; exit 1; fi\n",
                log.display()
            ),
        );
        let l = status(&exe).unwrap();
        assert_eq!(
            (l.node_id.as_str(), l.active, l.installed),
            ("b1", true, true)
        );
        stop(&exe).unwrap();
        let e = start(&exe).unwrap_err().to_string();
        assert_eq!(e, "kls-broker service start: no service");
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "status --json\nservice stop --forget\nservice start\n"
        );
    }
}
