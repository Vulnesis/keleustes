//! Relaunching the app on the version an update installed (docs/updates.md).
//!
//! The new process must not overlap the old one: it would hand itself off to
//! the old window's socket and exit, find the node port taken, or start a
//! second engine that runs the same workflow steps again. So everything the
//! old process holds is let go first, and starting the new one is the last
//! thing it does.

use anyhow::{Context, Result};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long the node server may take to close. Node links are streams that
/// never end by themselves, so it is cut off after this; nodes redial.
const SERVER: Duration = Duration::from_secs(3);
/// How long running tasks may take to reach a point where they can stop.
const TASKS: Duration = Duration::from_secs(10);

/// The binary to start once the window has closed, if a relaunch was asked
/// for.
pub type Request = Arc<Mutex<Option<PathBuf>>>;

/// The arguments this process was started with, without a link it was asked
/// to open (`open <url>`): the link was followed once.
pub fn args(given: impl IntoIterator<Item = OsString>, opened: Option<&str>) -> Vec<OsString> {
    let mut out: Vec<OsString> = given.into_iter().collect();
    let Some(url) = opened else { return out };
    if let Some(at) = out.iter().position(|a| a == "open") {
        out.remove(at);
        if !url.is_empty()
            && let Some(i) = out.iter().skip(at).position(|a| a == url)
        {
            out.remove(at + i);
        }
    }
    out
}

/// Stops the node server and then every task, the engine's included. When it
/// returns the port is free and nothing of this process touches the database.
pub fn stop(
    rt: tokio::runtime::Runtime,
    stop: tokio::sync::oneshot::Sender<()>,
    mut server: tokio::task::JoinHandle<Result<()>>,
) {
    let _ = stop.send(());
    rt.block_on(async {
        if tokio::time::timeout(SERVER, &mut server).await.is_err() {
            server.abort();
            let _ = server.await;
        }
    });
    rt.shutdown_timeout(TASKS);
}

/// Starts `exe` on its own, so it outlives this process and its terminal.
pub fn start(exe: &Path, args: &[OsString]) -> Result<()> {
    let mut c = std::process::Command::new(exe);
    c.args(args).stdin(std::process::Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut c, 0);
    c.spawn()
        .map(|_| ())
        .with_context(|| format!("start {}", exe.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> Vec<OsString> {
        s.split_whitespace().map(Into::into).collect()
    }

    #[test]
    fn a_followed_link_is_not_followed_again() {
        for (given, opened, want) in [
            ("--data /d", None, "--data /d"),
            ("", None, ""),
            ("open", Some(""), ""),
            (
                "--data /d open keleustes://runs/1",
                Some("keleustes://runs/1"),
                "--data /d",
            ),
            (
                "open --data /d keleustes://runs/1",
                Some("keleustes://runs/1"),
                "--data /d",
            ),
        ] {
            assert_eq!(args(a(given), opened), a(want), "{given}");
        }
    }

    /// A connection that never closes (a node's link) does not keep the port,
    /// and no task runs on after `stop`.
    #[test]
    fn stop_frees_the_port_and_ends_every_task() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        l.set_nonblocking(true).unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let server = rt.spawn(async move {
            let l = tokio::net::TcpListener::from_std(l)?;
            let (_open, _) = l.accept().await?;
            let _ = rx.await;
            // A graceful stop that waits for a link that stays open.
            std::future::pending::<()>().await;
            Ok(())
        });
        let ticks = Arc::new(AtomicU64::new(0));
        let t = ticks.clone();
        rt.spawn(async move {
            loop {
                t.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        let _link = std::net::TcpStream::connect(addr).unwrap();
        stop(rt, tx, server);
        let n = ticks.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(ticks.load(Ordering::SeqCst), n, "a task still runs");
        let refused = std::net::TcpStream::connect(addr);
        assert!(refused.is_err(), "the port is still served");
    }
}
