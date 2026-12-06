//! A satellite Keleustes: a headless instance on another machine, joined to
//! a main Keleustes with a `keleustes` token. It reports this machine's
//! readiness (repositories, CI tools, forge sign-in, identity, signing) to
//! main over the node link, takes main's scan settings and rescans, and
//! keeps nothing authoritative itself: main's database holds the facts and
//! the actions.
//!
//! The enrollment (key, certificate, CA, node record) lives in
//! `<data>/satellite/`, written like kls-broker's.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use kls_core::Core;
use kls_scan::pb;
use serde_json::json;

use crate::ax::{Ctx, Done};

/// Where the enrollment lives.
pub fn dir(data: &Path) -> PathBuf {
    data.join("satellite")
}

fn advert() -> pb::HostAdvert {
    pb::HostAdvert {
        hostname: kls_scan::machine::hostname(),
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        belai_version: format!("keleustes {}", env!("CARGO_PKG_VERSION")),
        ..Default::default()
    }
}

/// `keleustes join [TOKEN] [--replace]`.
pub async fn join(core: &Core, token: Option<String>, replace: bool, ctx: &Ctx) -> Result<Done> {
    let token = match token {
        Some(t) => t,
        None => {
            let mut s = String::new();
            std::io::stdin()
                .read_line(&mut s)
                .context("reading the token from standard input")?;
            s
        }
    };
    let token = token.trim();
    if token.is_empty() {
        bail!("no token: mint one on the main Keleustes with `keleustes token new --satellite`");
    }
    let d = dir(core.data_dir());
    std::fs::create_dir_all(&d)?;
    let node = kls_broker::identity::join_kind(&d, token, "keleustes", advert(), replace).await?;
    ctx.out(format!(
        "joined {} as satellite {}",
        node.server_name, node.node_id
    ));
    let mut done =
        Done::data(json!({ "nodeId": node.node_id, "server": node.server_name, "dir": d }));
    done.next = vec!["keleustes --headless --satellite".into()];
    Ok(done)
}

/// Reports this machine to main for the life of the process: redials with
/// backoff, keeps the reporter's state (generation, digest, pending
/// rescans) across reconnects.
pub fn start(data: &Path) -> Result<()> {
    let joined = kls_broker::identity::Joined::load(&dir(data))
        .context("this Keleustes has not joined a main one: run `keleustes join` first")?;
    tracing::info!(server = %joined.node.server_name, node = %joined.node.node_id, "satellite: reporting readiness to main");
    tokio::spawn(async move {
        let st = kls_scan::reporter::shared();
        let o = kls_scan::reporter::ReporterOpts {
            reporter: "keleustes-satellite".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        };
        let mut backoff = Duration::from_secs(1);
        loop {
            let started = std::time::Instant::now();
            match joined.channel().await {
                Ok(ch) => {
                    if let Err(e) = kls_scan::reporter::run_over(ch, st.clone(), o.clone()).await {
                        let m = format!("{e:#}");
                        if m.contains("revoked") {
                            tracing::error!("satellite: main revoked this Keleustes: {m}");
                            return;
                        }
                        tracing::warn!("satellite: {m}");
                    }
                }
                Err(e) => tracing::warn!("satellite: dial: {e:#}"),
            }
            if started.elapsed() > Duration::from_secs(60) {
                backoff = Duration::from_secs(1);
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(60));
        }
    });
    Ok(())
}
