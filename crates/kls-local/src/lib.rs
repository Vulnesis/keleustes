//! Harness sessions on this machine without belai.
//!
//! Keleustes serves one node of its own, in this process, while belai is not
//! here. Claude Code, Codex and pi run in their JSON modes; they and others
//! also run in a terminal of their own. Each is an ordinary session. It takes harness sessions and no other work
//! (`Capabilities.harness_only`), steps aside when belai is back, and stops
//! for the kill switch and a revoked node like any host.
//!
//! What belai adds and this has not: the screening of prompts, a sandbox,
//! vault keys and A2A. See docs/harness-sessions.md.

mod book;
#[cfg_attr(not(unix), allow(dead_code))]
mod env;
// What only the terminal uses has no user on Windows.
#[cfg_attr(not(unix), allow(dead_code))]
mod launch;
mod output;
mod process;
mod profile;
#[cfg(unix)]
mod pty;
mod session;
#[cfg(unix)]
mod tail;
#[cfg(unix)]
mod terminal;
#[cfg(all(test, unix))]
mod tests;

use anyhow::{Context, Result};
use book::{End, How, Start};
use kls_core::Core;
use kls_core::belai::bootstrap::{self, setting_on};
use kls_core::belai::launch::WORKSPACE;
use kls_core::harness::{OPT_HARNESS_RUN, options};
use kls_core::sessions::{Completion, SessionQuery};
use kls_node::{Hub, LocalLink};
use kls_proto::v1::{self as pb, node_frame, server_frame};
use kls_store::{Capabilities, HostInfo, Node, now_ms};
use profile::{Found, JSON, TERMINAL};
use session::Live;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinSet;

pub mod keys {
    /// Run harness sessions here when belai is not (default on).
    pub const ON: &str = "harness.local";
    /// The folders such a session may work in, comma separated. Unset: those
    /// belai here offered.
    pub const DIRS: &str = "harness.local_dirs";
    /// "json" (default) or "terminal": how a harness that can do both runs
    /// when a session does not say.
    pub const MODE: &str = "harness.local_mode";
}

const MAX_SESSIONS: usize = 3;
const BEAT: Duration = Duration::from_secs(5);
/// How often the harnesses here are looked for again.
const LOOK_MS: i64 = 10 * 60_000;
/// A dispatch that waited longer than this is not started: nobody expects it.
const STALE_MS: i64 = 10 * 60_000;
/// How long belai may take to link before this host starts in its place.
const BELAI_GRACE_MS: i64 = 45_000;

/// Registers the settings with the settings document. Idempotent.
pub fn register() {
    use kls_core::audit::config::{Field, Kind, register_extra};
    register_extra(
        "harness_local",
        "Harnesses without belai",
        "Claude Code, Codex, pi and other harnesses run on this machine when belai does not, each with its own sign-in. Prompts are not screened and there is no belai sandbox.",
        vec![
            Field::new(keys::ON, "Run harness sessions without belai", Kind::Bool, "true")
                .help("Off: they need belai rc, here or on another host."),
            Field::new(keys::MODE, "How they run", Kind::Enum, JSON)
                .opts(&[(JSON, "JSON mode"), (TERMINAL, "Terminal")])
                .help("json: the harness's JSON (print) mode, which its vendor may bill differently from its window. terminal: its own window, shown on the Screen tab. A new session can choose the other; a harness that has only one uses that."),
            Field::new(keys::DIRS, "Folders they may work in", Kind::StrList, "")
                .hint("~/src, ~/work")
                .help("Comma separated; folders inside them count. Empty: the folders belai here offered, or ~/keleustes-work."),
        ],
    );
}

/// The running host. [`Local::stop`] ends its sessions.
pub struct Local {
    end: watch::Sender<End>,
    task: tokio::task::JoinHandle<()>,
}

impl Local {
    /// Stops every harness it runs and waits for them, for a few seconds.
    pub async fn stop(self) {
        let _ = self.end.send(End::Closing);
        let _ = tokio::time::timeout(Duration::from_secs(10), self.task).await;
    }
}

/// Serves this machine's harnesses for the life of the process. Stopping a
/// harness needs process groups, so not on Windows yet.
pub fn start(hub: Hub) -> Option<Local> {
    if !cfg!(unix) {
        return None;
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let (end, stop) = watch::channel(End::No);
    let host = Host {
        hub,
        home,
        fixed: None,
    };
    let task = tokio::spawn(host.keep(stop));
    Some(Local { end, task })
}

struct Host {
    hub: Hub,
    home: PathBuf,
    /// Tests name the harnesses; else they are looked for.
    fixed: Option<Vec<Found>>,
}

impl Host {
    fn core(&self) -> &Core {
        self.hub.core()
    }

    async fn keep(self, mut stop: watch::Receiver<End>) {
        // One process per data directory serves it.
        let path = self.core().data_dir().join("local-node.lock");
        let lock = match std::fs::File::create(&path) {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!("{}: {e}", path.display());
                return;
            }
        };
        let began = now_ms();
        loop {
            let next = if lock.try_lock().is_ok() {
                self.round(began, &mut stop).await
            } else {
                BEAT * 6
            };
            if *stop.borrow() != End::No {
                return;
            }
            tokio::select! {
                _ = tokio::time::sleep(next) => {}
                _ = stop.changed() => {}
            }
        }
    }

    /// Serves if it should; returns how long to wait before asking again.
    async fn round(&self, began: i64, stop: &mut watch::Receiver<End>) -> Duration {
        if !setting_on(self.core(), keys::ON).await {
            // Off and on again is how a revoked one comes back.
            self.forget_revoked().await;
            return BEAT;
        }
        let st = bootstrap::status();
        let settling = st.busy() || st.at_ms == 0 || st.rc_running;
        if self.belai_here().await || (settling && now_ms() - began < BELAI_GRACE_MS) {
            return BEAT;
        }
        match self.serve(stop).await {
            Ok(true) => BEAT,
            Ok(false) => BEAT * 12,
            Err(e) => {
                tracing::warn!("harnesses without belai: {e:#}");
                BEAT * 12
            }
        }
    }

    /// Whether belai on this machine is linked: it runs the harnesses then.
    async fn belai_here(&self) -> bool {
        let (here, name) = (bootstrap::status().node_id, bootstrap::hostname());
        let online = self.hub.online().await;
        let nodes = self.core().store().nodes().await.unwrap_or_default();
        nodes.iter().any(|n| {
            n.host.capabilities.remote_control
                && online.contains(&n.id)
                && (n.id == here || (!name.is_empty() && n.host.hostname == name))
        })
    }

    fn id_file(&self) -> PathBuf {
        self.core().data_dir().join("local-node")
    }

    async fn row(&self) -> Result<Option<Node>> {
        match std::fs::read_to_string(self.id_file()) {
            Ok(id) => self.core().store().node(id.trim()).await,
            Err(_) => Ok(None),
        }
    }

    async fn forget_revoked(&self) {
        if matches!(self.row().await, Ok(Some(n)) if n.revoked_at.is_some()) {
            let _ = std::fs::remove_file(self.id_file());
        }
    }

    async fn find(&self) -> Vec<Found> {
        match &self.fixed {
            Some(f) => f.clone(),
            None => profile::find(&self.home).await,
        }
    }

    /// Writes what this host offers now, making its row first if need be.
    /// None: it was revoked.
    async fn advertise(&self, found: &[Found], dirs: &[PathBuf]) -> Result<Option<Node>> {
        let host = HostInfo {
            hostname: bootstrap::hostname(),
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            capabilities: Capabilities {
                harness_only: true,
                harness_sessions: true,
                max_sessions: MAX_SESSIONS as u32,
                dispatch_kinds: vec!["session".into()],
                // None listed would read as an old belai that runs them all.
                job_kinds: vec!["none".into()],
                ..Default::default()
            },
            trusted_dirs: dirs.iter().map(|d| d.display().to_string()).collect(),
            harnesses: found.iter().map(|f| f.info.clone()).collect(),
            harnesses_at: now_ms(),
            ..Default::default()
        };
        let store = self.core().store();
        let id = match self.row().await? {
            Some(n) if n.revoked_at.is_some() => return Ok(None),
            Some(n) => {
                store.update_node_host(&n.id, &host).await?;
                n.id
            }
            None => {
                let id = uuid::Uuid::now_v7().to_string();
                let name = match host.hostname.as_str() {
                    "" => "This computer".to_string(),
                    h => format!("{h} (without belai)"),
                };
                store
                    .insert_node_kind(&id, &name, &host, "local", "", "node")
                    .await?;
                std::fs::write(self.id_file(), &id).context("keeping the node id")?;
                id
            }
        };
        let seen = serde_json::json!({ "hostname": host.hostname });
        self.core()
            .emit(kls_core::kinds::NODE_UPDATED, &id, &seen)
            .await?;
        store.node(&id).await
    }

    /// Links and runs sessions until belai is back, this is turned off or
    /// Keleustes closes. False: there is nothing to serve.
    async fn serve(&self, stop: &mut watch::Receiver<End>) -> Result<bool> {
        let mut found = self.find().await;
        if !found.iter().any(|f| f.info.launchable()) {
            return Ok(false);
        }
        let mut dirs = self.dirs().await?;
        let Some(node) = self.advertise(&found, &dirs).await? else {
            return Ok(false);
        };
        let id = node.id.clone();
        // Sessions of a run that did not end well: their harnesses are gone.
        for s in self.open_sessions(&id).await? {
            self.core()
                .session_end(&id, &s, now_ms(), "host_shutdown")
                .await?;
        }
        let LocalLink { tx, mut rx } = self.hub.attach_local(&id).await?;
        let send = |ack: u64, body| {
            let tx = tx.clone();
            async move {
                tx.send(Ok(pb::NodeFrame { seq: 0, ack, body }))
                    .await
                    .is_ok()
            }
        };
        let hello = pb::Hello {
            resume_after: node.server_acked.max(0) as u64,
            kind: "node".into(),
            ..Default::default()
        };
        send(0, Some(node_frame::Body::Hello(hello))).await;
        let (end, ends) = watch::channel(End::No);
        let mut live: JoinSet<()> = JoinSet::new();
        let mut beat = tokio::time::interval(BEAT);
        let mut looked = now_ms();
        let mut leaving = false;
        loop {
            tokio::select! {
                f = rx.recv() => {
                    let Some(Ok(f)) = f else { break };
                    match f.body {
                        Some(server_frame::Body::Dispatch(d)) => {
                            self.dispatch(&id, *Box::new(d), &found, &dirs, leaving, &mut live, &ends)
                                .await;
                        }
                        Some(server_frame::Body::Control(_)) => {
                            self.heed_stop(&end, &mut live).await;
                        }
                        Some(server_frame::Body::Revoked(_)) => break,
                        _ => {}
                    }
                    if f.seq > 0 && !send(f.seq, None).await {
                        break;
                    }
                }
                Some(_) = live.join_next() => {}
                _ = beat.tick() => {
                    if !send(0, Some(node_frame::Body::Heartbeat(Default::default()))).await {
                        break;
                    }
                    self.heed_stop(&end, &mut live).await;
                    let away = self.belai_here().await || !setting_on(self.core(), keys::ON).await;
                    if away && live.is_empty() {
                        return Ok(true);
                    }
                    let offered = self.dirs().await?;
                    if away != leaving || offered != dirs || now_ms() - looked > LOOK_MS {
                        (leaving, dirs, looked) = (away, offered, now_ms());
                        found = self.find().await;
                        // What runs goes on; nothing new starts here.
                        let offer: &[Found] = if leaving { &[] } else { &found };
                        self.advertise(offer, &dirs).await?;
                    }
                }
                _ = stop.changed() => {
                    let _ = end.send(*stop.borrow());
                    while live.join_next().await.is_some() {}
                    return Ok(true);
                }
            }
        }
        // The link is gone: the node was revoked, or replaced.
        let _ = end.send(End::Halted);
        while live.join_next().await.is_some() {}
        Ok(false)
    }

    /// Ends every session when the factory is stopped. The switch itself is
    /// read: a control frame says "stopped" for a pause too, which only
    /// keeps new work from starting.
    async fn heed_stop(&self, end: &watch::Sender<End>, live: &mut JoinSet<()>) {
        if live.is_empty() {
            return;
        }
        let st = kls_core::control::state(self.core()).await;
        if st.is_ok_and(|s| s.mode != kls_core::control::Mode::Stop) {
            return;
        }
        let _ = end.send(End::Halted);
        while live.join_next().await.is_some() {}
        let _ = end.send(End::No);
    }

    async fn open_sessions(&self, node: &str) -> Result<Vec<String>> {
        let q = SessionQuery {
            node_id: Some(node.into()),
            open_only: true,
            limit: 1000,
            ..Default::default()
        };
        let open = self.core().store().sessions(&q).await?;
        Ok(open.into_iter().map(|s| s.id).collect())
    }

    #[allow(clippy::too_many_arguments)]
    async fn dispatch(
        &self,
        node: &str,
        d: pb::Dispatch,
        found: &[Found],
        dirs: &[PathBuf],
        leaving: bool,
        live: &mut JoinSet<()>,
        ends: &watch::Receiver<End>,
    ) {
        let id = d.id.clone();
        let started = async {
            if leaving {
                anyhow::bail!("belai runs on this machine again: start it there");
            }
            if live.len() >= MAX_SESSIONS {
                anyhow::bail!("{MAX_SESSIONS} sessions run here already");
            }
            let Some(start) = self.admit(&d, found, dirs).await? else {
                return Ok(false);
            };
            match start.how {
                How::Json(p) => {
                    let mut s = Live::new(self.core().clone(), node.into(), start, p);
                    s.open().await?;
                    live.spawn(s.run(ends.clone()));
                }
                #[cfg(unix)]
                How::Terminal(l) => {
                    let home = self.home.clone();
                    let mut s =
                        terminal::Terminal::new(self.hub.clone(), home, node.into(), start, l);
                    s.open().await?;
                    live.spawn(s.run(ends.clone()));
                }
                #[cfg(not(unix))]
                How::Terminal(_) => anyhow::bail!("there is no terminal for it here"),
            }
            anyhow::Ok(true)
        };
        match started.await {
            Ok(_) => {}
            Err(e) => {
                let c = Completion {
                    job_id: id,
                    status: "refused".into(),
                    error: format!("{e:#}"),
                    ..Default::default()
                };
                if let Err(e) = self.core().complete(node, &c).await {
                    tracing::warn!("refusing a dispatch: {e:#}");
                }
            }
        }
    }

    /// The session a dispatch asks for, or why it may not run. None: it was
    /// dealt with before (a replay).
    async fn admit(
        &self,
        d: &pb::Dispatch,
        found: &[Found],
        dirs: &[PathBuf],
    ) -> Result<Option<Start>> {
        let core = self.core();
        let row = core.store().dispatch(&d.id).await?;
        let row = row.context("the dispatch is gone")?;
        if row.resolved_at.is_some() || !row.session_id.is_empty() {
            return Ok(None);
        }
        let now = now_ms();
        if now - row.created_at > STALE_MS || (d.deadline_ms > 0 && now > d.deadline_ms) {
            anyhow::bail!("it waited too long: start it again");
        }
        if d.kind != "session" || d.harness.is_empty() || !d.native_adopt.is_empty() {
            anyhow::bail!("this needs belai");
        }
        if !matches!(d.harness_keys.as_str(), "" | "own_login") {
            anyhow::bail!("a harness gets a vault key through belai only");
        }
        let f = found.iter().find(|f| f.info.id == d.harness);
        let f = f.with_context(|| format!("{} is not installed here", d.harness))?;
        if !f.info.launchable() {
            anyhow::bail!("{} cannot be started: {}", f.info.name, f.info.detail);
        }
        let how = self.how(f, d.options.get(OPT_HARNESS_RUN)).await?;
        let cwd = inside(&expand(&self.home, &d.cwd), dirs)?;
        let prompt = match d.prompt.trim() {
            "" if !d.harness_resume.is_empty() => String::new(),
            _ => book::check_prompt(&d.prompt).map_err(anyhow::Error::msg)?,
        };
        let extra = options::carried(
            &f.info.id,
            d.options.get(options::OPT_HARNESS_ARGS),
            matches!(how, How::Json(_)),
        )
        .map_err(anyhow::Error::msg)?;
        let mut flags = f.flags(&d.harness_mode).map_err(anyhow::Error::msg)?;
        if matches!(how, How::Terminal(_)) {
            // Checked against its never flags with the rest, in `args`.
            flags.extend(extra.iter().cloned());
        }
        let start = Start {
            id: uuid::Uuid::now_v7().to_string(),
            dispatch_id: d.id.clone(),
            trusted: f.profile.is_some_and(|p| p.trusts(&self.home, &cwd)),
            harness: f.info.id.clone(),
            name: f.info.name.clone(),
            flags,
            extra,
            how,
            branch: branch(&cwd).await,
            repo: d.repo.clone(),
            bin: f.path.clone(),
            pre: f.pre.clone(),
            version: f.info.version.clone(),
            cwd,
            prompt,
            mode: d.harness_mode.clone(),
            model: d.model.clone(),
            resume: d.harness_resume.clone(),
            card_id: d.card_id.clone(),
            run_id: d.run_id.clone(),
        };
        // Its arguments must hold before a session exists to fail in.
        let args = match how {
            How::Json(p) => p.args(&profile::Turn {
                mode: &start.mode,
                model: &start.model,
                native: &start.resume,
                extra: &start.extra,
                ..Default::default()
            }),
            How::Terminal(l) => l.args(&launch::Values {
                // One that is to come has the same shape.
                native: match start.resume.as_str() {
                    "" => &start.id,
                    id => id,
                },
                sid: &start.id,
                resume: !start.resume.is_empty(),
                model: &start.model,
                mode: &start.flags,
            }),
        };
        args.map_err(anyhow::Error::msg)?;
        Ok(Some(start))
    }

    /// How `f` runs this time: as the session asks, else as the setting
    /// says if it can, else the one way it has.
    async fn how(&self, f: &Found, asked: Option<&String>) -> Result<How> {
        let json = f.profile.map(How::Json);
        let terminal = f.launch.map(How::Terminal);
        let name = &f.info.name;
        if let Some(asked) = asked.filter(|a| !a.is_empty()) {
            let how = match asked.as_str() {
                JSON => json,
                TERMINAL => terminal,
                _ => None,
            };
            return how.with_context(|| format!("{name} does not run that way here"));
        }
        let set = self.core().store().setting(keys::MODE).await?;
        let how = if set.as_deref() == Some(TERMINAL) {
            terminal.or(json)
        } else {
            json.or(terminal)
        };
        how.with_context(|| format!("{name} cannot be run here"))
    }

    /// The folders a session may work in, as they really are.
    async fn dirs(&self) -> Result<Vec<PathBuf>> {
        let store = self.core().store();
        let set = store.setting(keys::DIRS).await?.unwrap_or_default();
        let mut raw: Vec<String> = set.split(',').map(|d| d.trim().to_string()).collect();
        raw.retain(|d| !d.is_empty());
        if raw.is_empty() {
            if let Some(o) = bootstrap::saved_options(self.core()).await {
                raw.extend(o.dirs);
            }
            let name = bootstrap::hostname();
            let nodes = store.nodes().await?;
            let here = nodes.iter().filter(|n| {
                n.host.capabilities.remote_control && !name.is_empty() && n.host.hostname == name
            });
            raw.extend(here.flat_map(|n| n.host.trusted_dirs.iter().cloned()));
        }
        let mut out = real(&self.home, &raw);
        if out.is_empty() {
            let own = expand(&self.home, WORKSPACE);
            std::fs::create_dir_all(&own).with_context(|| format!("making {}", own.display()))?;
            out = real(&self.home, &[WORKSPACE.into()]);
        }
        Ok(out)
    }
}

fn expand(home: &Path, dir: &str) -> PathBuf {
    let dir = dir.trim();
    match dir.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if dir == "~" => home.to_path_buf(),
        None => PathBuf::from(dir),
    }
}

/// The folders of `raw` that exist, without links, each once.
fn real(home: &Path, raw: &[String]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = raw
        .iter()
        .filter_map(|d| std::fs::canonicalize(expand(home, d)).ok())
        .filter(|d| d.is_dir())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// `cwd` with its links followed, if it is in one of `dirs`.
fn inside(cwd: &Path, dirs: &[PathBuf]) -> Result<PathBuf> {
    let at = cwd.display();
    let real = std::fs::canonicalize(cwd).with_context(|| format!("no folder {at}"))?;
    anyhow::ensure!(real.is_dir(), "{at} is not a folder");
    anyhow::ensure!(
        dirs.iter().any(|d| real.starts_with(d)),
        "{at} is not in a folder Settings, Harnesses without belai allows"
    );
    Ok(real)
}

async fn branch(dir: &Path) -> String {
    let Some(git) = kls_scan::git::program() else {
        return String::new();
    };
    let args = ["symbolic-ref", "-q", "--short", "HEAD"];
    let out = kls_scan::exec::run(&git, &args, Some(dir), Duration::from_secs(3)).await;
    out.filter(|o| o.ok)
        .map(|o| o.stdout.trim().to_string())
        .unwrap_or_default()
}
