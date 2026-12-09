//! Relaunching belai or the broker on this machine when the running one is too
//! old to do it itself (`component_relaunch`). Only with nothing running, and
//! only when the same command can be started again; otherwise the person is
//! told what to run.

use super::{Item, hosts, view};
use crate::belai::bootstrap;
use crate::hosts::COMPONENT_RELAUNCH;
use crate::{Core, control};
use anyhow::{Context, Result, bail};
use kls_store::audit::LedgerDraft;
use kls_update::Component;
use serde_json::json;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The owner clicked Relaunch for `c` on this machine.
pub async fn relaunch(core: &Core, c: Component) -> Result<()> {
    let v = view(core).await;
    let i = v
        .item(c)
        .filter(|i| !i.node_id.is_empty())
        .with_context(|| format!("no {} from this machine is joined and online", c.label()))?;
    let inv = crate::hosts::inventory(core, &i.node_id).await?;
    if inv.is_some_and(|(_, inv)| inv.offers(COMPONENT_RELAUNCH)) {
        hosts::relaunch(core, &i.node_id, c).await?;
        return Ok(());
    }
    let r = old(core, i).await;
    let outcome = match &r {
        Ok(()) => "ok",
        Err(e) if control::is_blocked(e) => "refused",
        Err(_) => "failed",
    };
    core.audit_record(LedgerDraft {
        kind: "update.relaunch".into(),
        actor: "owner".into(),
        actor_kind: "user".into(),
        msg: format!(
            "update.relaunch {} {} to {}: {outcome}",
            c.id(),
            i.running,
            i.found.installed
        ),
        subject: json!({ "component": c.id() }),
        payload: json!({
            "from": i.running, "to": i.found.installed, "node": i.node_id, "outcome": outcome,
            "error": r.as_ref().err().map(super::clean),
        }),
        origin: "factory".into(),
        node_id: i.node_id.clone(),
        ..Default::default()
    })
    .await?;
    super::changed(core).await;
    r
}

async fn old(core: &Core, i: &Item) -> Result<()> {
    control::check(
        core,
        "provision",
        i.found.component.id(),
        "owner@fleet/updates",
    )
    .await?;
    let _machine = bootstrap::MACHINE.lock().await;
    let exe = i.found.path.clone();
    match i.found.component {
        Component::Broker => {
            if let Some((_, s, _)) = core.broker_status_of(&i.node_id).await?
                && s.servers.iter().any(|s| s.in_flight > 0)
            {
                bail!("the broker is answering requests; try again when they are done");
            }
            tokio::task::spawn_blocking(move || crate::llm::local::restart(&exe)).await?
        }
        Component::Belai => tokio::task::spawn_blocking(move || belai(&exe)).await?,
        c => bail!("{} is not relaunched here", c.label()),
    }
}

/// How the running `belai rc` was started.
#[derive(Debug, PartialEq)]
struct Started {
    /// After the program name.
    args: Vec<OsString>,
    cwd: Option<PathBuf>,
    /// Its environment, when it can be read.
    env: Option<Vec<(OsString, OsString)>>,
}

/// The pid and the number of sessions `belai rc --status` reports.
fn status(text: &str) -> Option<(u32, usize)> {
    let pid = text.split_once("(pid ")?.1.split([',', ')']).next()?;
    let n = text.split_once("\nsessions: ")?.1.split(' ').next()?;
    Some((pid.parse().ok()?, n.parse().ok()?))
}

/// Linux: from /proc, and only a daemon `--detach` started. One in a terminal
/// or under a service manager is the owner's to restart.
#[cfg(target_os = "linux")]
fn started(pid: u32) -> Option<Started> {
    use std::os::unix::ffi::OsStringExt;
    let dir = PathBuf::from(format!("/proc/{pid}"));
    let list = |f: &str| -> Option<Vec<OsString>> {
        let b = std::fs::read(dir.join(f)).ok()?;
        let b = b.strip_suffix(b"\0").unwrap_or(&b);
        Some(
            b.split(|c| *c == 0)
                .map(|s| OsString::from_vec(s.to_vec()))
                .collect(),
        )
    };
    let env: Vec<(OsString, OsString)> = list("environ")?
        .into_iter()
        .filter_map(|e| {
            let b = e.into_vec();
            let at = b.iter().position(|c| *c == b'=')?;
            let v = OsString::from_vec(b[at + 1..].to_vec());
            Some((OsString::from_vec(b[..at].to_vec()), v))
        })
        .collect();
    if !env.iter().any(|(k, v)| k == DETACHED && v == "1") {
        return None;
    }
    let args: Vec<OsString> = list("cmdline")?.into_iter().skip(1).collect();
    (args.first()? == "rc").then(|| Started {
        args,
        cwd: std::fs::read_link(dir.join("cwd")).ok(),
        env: Some(env),
    })
}

/// Elsewhere the arguments cannot be told apart reliably: only a detached
/// `belai rc` with none.
#[cfg(not(target_os = "linux"))]
fn started(pid: u32) -> Option<Started> {
    if cfg!(windows) {
        return None;
    }
    let o = Command::new("ps")
        .args(["-o", "ppid=,command=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    plain(&String::from_utf8_lossy(&o.stdout))
}

#[cfg(any(test, not(target_os = "linux")))]
fn plain(ps: &str) -> Option<Started> {
    let (ppid, command) = ps.trim().split_once(' ')?;
    let exe = command.trim().strip_suffix(" rc")?;
    (ppid == "1" && exe.ends_with("belai") && !exe.contains(' ')).then(|| Started {
        args: vec!["rc".into()],
        cwd: None,
        env: None,
    })
}

const DETACHED: &str = "BELAI_RC_DETACHED";

fn rc(exe: &Path, args: &[&str]) -> Result<String> {
    let o = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("start {}", exe.display()))?;
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    if !o.status.success() {
        let err = String::from_utf8_lossy(&o.stderr);
        bail!("belai {}: {}", args.join(" "), err.trim());
    }
    Ok(out)
}

fn belai(exe: &Path) -> Result<()> {
    let by_hand = format!(
        "run {0} rc --stop, then start it again the way you started it",
        exe.display()
    );
    let look = || -> Result<u32> {
        let (pid, sessions) = status(&rc(exe, &["rc", "--status"])?)
            .with_context(|| format!("cannot read its state: {by_hand}"))?;
        if sessions > 0 {
            bail!("belai has {sessions} running; try again when they have ended");
        }
        Ok(pid)
    };
    let pid = look()?;
    let how =
        started(pid).with_context(|| format!("it was not started in the background: {by_hand}"))?;
    // A session may have begun meanwhile.
    look()?;
    rc(exe, &["rc", "--stop"])?;
    let mut c = Command::new(exe);
    c.args(&how.args).arg("--detach").stdin(Stdio::null());
    if let Some(d) = how.cwd.filter(|d| d.is_dir()) {
        c.current_dir(d);
    }
    if let Some(env) = how.env {
        c.env_clear()
            .envs(env.into_iter().filter(|(k, _)| k != DETACHED));
    }
    // Its daemon inherits these: waiting for their end would never return.
    let st = c
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("start {}", exe.display()))?;
    if !st.success() {
        bail!(
            "belai stopped but did not start again: run {} rc --detach",
            exe.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_status() {
        let t = "belai rc is running (pid 4711, since 02 Jan 26 10:00 UTC) · connected\nsessions: 2 of 8\n  abc\n";
        assert_eq!(status(t), Some((4711, 2)));
        assert_eq!(status("belai rc is not running."), None);
    }

    #[test]
    fn only_a_plain_detached_command_is_repeated() {
        assert!(plain("    1 /opt/homebrew/bin/belai rc\n").is_some());
        for no in [
            "  812 /opt/homebrew/bin/belai rc",
            "1 /opt/homebrew/bin/belai rc --dir /src",
            "1 /opt/homebrew/bin/belai rc --name my rc",
            "",
        ] {
            assert_eq!(plain(no), None, "{no}");
        }
    }

    /// A stand-in belai: `rc --status` reports a process of ours as the
    /// daemon, and what `--detach` is started with is written down.
    #[cfg(target_os = "linux")]
    #[test]
    fn starts_again_with_the_same_arguments_folder_and_environment() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().canonicalize().unwrap();
        let exe = dir.join("belai");
        let put = |sessions: usize, pid: u32| {
            let text = format!(
                "#!/bin/sh\ncase \"$*\" in\n\
                 'rc --status') echo 'belai rc is running (pid {pid}, since x)'; echo 'sessions: {sessions} of 8';;\n\
                 'rc --stop') echo stop >> {0}/log;;\n\
                 *) echo \"$* in $(pwd) KEY=$KEY D=$BELAI_RC_DETACHED\" >> {0}/log;;\nesac\n",
                dir.display()
            );
            std::fs::write(&exe, text).unwrap();
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let work = dir.join("work");
        std::fs::create_dir(&work).unwrap();
        let daemon = |detached: &str| {
            // argv: sh rc --max 3. `sh` reads its script from a file named rc.
            std::fs::write(work.join("rc"), "sleep 30; :\n").unwrap();
            Command::new("sh")
                .args(["rc", "--max", "3"])
                .current_dir(&work)
                .env("KEY", "a b")
                .env(DETACHED, detached)
                .spawn()
                .unwrap()
        };
        let log = || std::fs::read_to_string(dir.join("log")).unwrap_or_default();

        let mut p = daemon("1");
        std::thread::sleep(std::time::Duration::from_millis(200));
        put(1, p.id());
        assert!(belai(&exe).unwrap_err().to_string().contains("1 running"));
        assert_eq!(log(), "", "a busy belai is left alone");
        put(0, p.id());
        belai(&exe).unwrap();
        assert_eq!(
            log(),
            format!(
                "stop\nrc --max 3 --detach in {} KEY=a b D=\n",
                work.display()
            )
        );
        let _ = (p.kill(), p.wait());

        std::fs::remove_file(dir.join("log")).unwrap();
        let mut p = daemon("");
        std::thread::sleep(std::time::Duration::from_millis(200));
        put(0, p.id());
        let e = format!("{:#}", belai(&exe).unwrap_err());
        assert!(e.contains("not started in the background"), "{e}");
        assert_eq!(log(), "", "one in a terminal is left alone");
        let _ = (p.kill(), p.wait());
    }
}
