//! Automatic updates of the Vulnesis programs on this machine
//! (docs/updates.md): Keleustes itself, the model broker, belai and the
//! Vulnesis CLI, each through the channel it was installed from
//! (`kls_update`).
//!
//! A check runs soon after start and then every [`keys::CHECK_HOURS`]. A newer
//! release is installed in the background; nothing is restarted. The running
//! process keeps its version until a person clicks Relaunch, which the window
//! offers while the version on disk is newer than the one running.
//!
//! What was found is kept in `<data>/updates.json`, not in the database: it is
//! about this machine, and several may share a Postgres. The file holds facts
//! only. Whether a relaunch is due is worked out on each read ([`view`]), so
//! it clears by itself however the program was restarted.
//!
//! Installs pass the kill switch and maintenance windows, and each one is
//! audited (`update.install`) with who asked, the channel, both versions and
//! the verified hash.

use crate::Core;
use crate::belai::bootstrap;
use anyhow::{Context, Result};
use kls_store::audit::LedgerDraft;
use kls_store::now_ms;
use kls_update::{Available, Component, Installed, Origin, Sys, Version};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

pub mod handoff;
pub mod here;
pub mod hosts;

pub mod keys {
    /// Install updates on this machine in the background (default on).
    pub const AUTO_INSTALL: &str = "updates.auto_install";
    /// Hours between checks.
    pub const CHECK_HOURS: &str = "updates.check_hours";
    /// Update belai, the CLI and brokers on joined hosts (default on).
    pub const HOSTS: &str = "updates.hosts";
    /// Install on this machine when it runs headless too (default off).
    pub const HEADLESS: &str = "updates.headless_install";
    /// Environment: any value but empty or "0" turns checks and installs off.
    pub const ENV_OFF: &str = "KELEUSTES_NO_UPDATE";
}

pub mod kinds {
    /// The state of updates on this machine changed.
    pub const CHANGED: &str = "update.changed";
    /// A new version of a program that needs a relaunch is installed. Once
    /// per program and version.
    pub const READY: &str = "update.ready";
}

/// The first check waits until the app has settled.
const FIRST: Duration = Duration::from_secs(90);
const HOUR_MS: i64 = 3_600_000;
/// Longest wait before a version that failed to install is tried again.
const MAX_RETRY_MS: i64 = 7 * 24 * HOUR_MS;
/// How long to wait for another Vulnesis program's update to finish.
const LOCK_WAIT: Duration = Duration::from_secs(60);

/// What the last look at one program found.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Found {
    pub component: Component,
    /// What to start to run the installed version.
    pub path: PathBuf,
    pub channel: String,
    pub installed: String,
    /// The next version, when there is one that is not installed.
    #[serde(default)]
    pub next: String,
    /// `next` is installed by the relaunch itself: Scoop does not replace a
    /// program while it runs.
    #[serde(default)]
    pub at_relaunch: bool,
    /// Why `next` is not installed automatically, and what to run instead.
    #[serde(default)]
    pub blocked: String,
    #[serde(default)]
    pub command: String,
    /// Why the last check or install failed.
    #[serde(default)]
    pub error: String,
}

/// A version that would not install.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Retry {
    version: String,
    failures: u32,
    after_ms: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct File {
    checked_at: i64,
    /// The timer's last check. A person's own does not put the next one off.
    timer_at: i64,
    found: Vec<Found>,
    retry: BTreeMap<String, Retry>,
    /// The version each program's [`kinds::READY`] was sent for.
    announced: BTreeMap<String, String>,
    /// The latest release of each program that runs on hosts.
    latest: BTreeMap<String, String>,
}

fn file_path(core: &Core) -> PathBuf {
    core.data_dir().join("updates.json")
}

fn load(core: &Core) -> File {
    std::fs::read(file_path(core))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save(core: &Core, f: &File) -> Result<()> {
    let path = file_path(core);
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(f)?)
        .and_then(|()| std::fs::rename(&tmp, &path))
        .with_context(|| format!("write {}", path.display()))
}

// ---- what the screens show -----------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum State {
    Current,
    /// Being installed now.
    Installing,
    /// Installed; the running process is older.
    Relaunch,
    /// Finishing its work, then starting the new version.
    Relaunching,
    /// There is a newer version and it will be installed at the next check,
    /// or on request when automatic installs are off.
    Available,
    /// There is a newer version a person has to install.
    Manual,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    #[serde(flatten)]
    pub found: Found,
    /// The running version; empty when it does not run or has no daemon.
    pub running: String,
    /// Its node in this Keleustes, when it is joined and online.
    pub node_id: String,
    pub state: State,
}

impl Item {
    /// The version a relaunch leads to.
    pub fn target(&self) -> &str {
        if self.found.at_relaunch && !self.found.next.is_empty() {
            &self.found.next
        } else {
            &self.found.installed
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub checked_at: i64,
    pub checking: bool,
    pub items: Vec<Item>,
}

impl View {
    pub fn item(&self, c: Component) -> Option<&Item> {
        self.items.iter().find(|i| i.found.component == c)
    }

    /// Keleustes, when a relaunch would move it to a newer version.
    pub fn relaunch(&self) -> Option<&Item> {
        self.item(Component::Keleustes)
            .filter(|i| i.state == State::Relaunch)
    }
}

/// What this process is doing now: checking, and installing which program.
static NOW: Mutex<(bool, Option<Component>)> = Mutex::new((false, None));

fn now() -> (bool, Option<Component>) {
    *NOW.lock().unwrap_or_else(|e| e.into_inner())
}

fn older(a: &str, b: &str) -> bool {
    matches!((Version::parse(a), Version::parse(b)), (Some(a), Some(b)) if a < b)
}

fn state_of(f: &Found, running: &str, installing: bool) -> State {
    if installing {
        State::Installing
    } else if older(running, &f.installed) || (f.at_relaunch && !f.next.is_empty()) {
        State::Relaunch
    } else if !f.error.is_empty() {
        State::Failed
    } else if f.next.is_empty() {
        State::Current
    } else if !f.blocked.is_empty() {
        State::Manual
    } else {
        State::Available
    }
}

/// The node this machine's `c` is joined as, and the version it runs.
async fn local_node(core: &Core, c: Component, path: &Path) -> Option<(String, String)> {
    let id = match c {
        Component::Belai => bootstrap::local_node_id(core).await?,
        Component::Broker => {
            let path = path.to_path_buf();
            tokio::task::spawn_blocking(move || crate::llm::local::status(&path))
                .await
                .ok()?
                .ok()
                .filter(|l| l.active && !l.node_id.is_empty())?
                .node_id
        }
        _ => return None,
    };
    let online = crate::hosts::online(core, &id).await;
    let node = core.store().node(&id).await.ok()??;
    let v = kls_update::version::version_in(&node.host.belai_version)?;
    (online && node.revoked_at.is_none()).then(|| (id, v.to_string()))
}

/// Updates on this machine as of the last check.
pub async fn view(core: &Core) -> View {
    let f = load(core);
    let (checking, installing) = now();
    let mut items = Vec::new();
    for found in f.found {
        let c = found.component;
        let (node_id, running) = match c {
            Component::Keleustes => (String::new(), env!("CARGO_PKG_VERSION").to_string()),
            _ => local_node(core, c, &found.path).await.unwrap_or_default(),
        };
        let mut state = state_of(&found, &running, installing == Some(c));
        if state == State::Relaunch
            && !node_id.is_empty()
            && let Ok(rows) = core.store().host_actions(&node_id, 50).await
            && hosts::relaunching(&rows, c, now_ms())
        {
            state = State::Relaunching;
        }
        items.push(Item {
            found,
            running,
            node_id,
            state,
        });
    }
    View {
        checked_at: f.checked_at,
        checking,
        items,
    }
}

/// How many workflow steps a relaunch of Keleustes would start again: the
/// engine returns steps that were running to pending when it starts.
pub async fn steps_to_repeat(core: &Core) -> Result<usize> {
    Ok(core.store().steps_in(&["running"]).await?.len())
}

// ---- checking ------------------------------------------------------------------

/// Who asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// The timer. Installs only when [`Options::install`] says so, and leaves
    /// a version that failed alone for a while.
    Auto,
    /// A person, from the window or the command line.
    Owner,
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub trigger: Trigger,
    pub install: bool,
    /// Only this program.
    pub only: Option<Component>,
}

/// Whether the environment turned updates off.
pub fn off() -> bool {
    std::env::var(keys::ENV_OFF).is_ok_and(|v| !v.is_empty() && v != "0")
}

async fn setting(core: &Core, key: &str) -> Option<serde_json::Value> {
    let raw = core.store().setting(key).await.ok().flatten()?;
    let f = crate::audit::config::field(key)?;
    Some(crate::audit::config::decode(f, &raw))
}

async fn on(core: &Core, key: &str, default: bool) -> bool {
    setting(core, key)
        .await
        .and_then(|v| v.as_bool())
        .unwrap_or(default)
}

async fn every(core: &Core) -> Duration {
    let hours = setting(core, keys::CHECK_HOURS)
        .await
        .and_then(|v| v.as_f64())
        .unwrap_or(6.0);
    Duration::from_secs((hours.clamp(1.0, 168.0) * 3600.0) as u64)
}

/// Where each program is on this machine.
fn locate() -> Vec<(Component, PathBuf)> {
    let tool = |t| bootstrap::locate(t);
    [
        (Component::Keleustes, kls_update::own_exe()),
        (Component::Broker, crate::llm::local::find()),
        (Component::Belai, tool(bootstrap::Tool::Belai)),
        (Component::Cli, tool(bootstrap::Tool::Cli)),
    ]
    .into_iter()
    .filter_map(|(c, p)| Some((c, p?)))
    .collect()
}

/// Looks at every program on this machine, and installs what is newer if
/// asked to. One check at a time: a second call waits for the first.
pub async fn check(core: &Core, o: Options) -> Result<View> {
    let sys = kls_update::RealSys::new(&core.data_dir().join("updates.log"));
    let lock = kls_update::lock::path().context("no home directory to keep the update lock in")?;
    check_with(core, &sys, &lock, &locate(), o).await
}

/// A person asked to look now: installs too, unless that is turned off.
pub async fn check_now(core: &Core) -> Result<View> {
    let o = Options {
        trigger: Trigger::Owner,
        install: on(core, keys::AUTO_INSTALL, true).await,
        only: None,
    };
    let v = check(core, o).await?;
    hosts::update_all(core).await?;
    Ok(v)
}

async fn check_with(
    core: &Core,
    sys: &dyn Sys,
    lock: &Path,
    programs: &[(Component, PathBuf)],
    o: Options,
) -> Result<View> {
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = ONE.lock().await;
    struct Checking;
    impl Drop for Checking {
        fn drop(&mut self) {
            *NOW.lock().unwrap_or_else(|e| e.into_inner()) = (false, None);
        }
    }
    let _checking = Checking;
    let busy = |c| *NOW.lock().unwrap_or_else(|e| e.into_inner()) = (true, c);
    busy(None);
    changed(core).await;

    let mut f = load(core);
    let mut fresh = HashSet::new();
    for (c, path) in programs {
        if o.only.is_some_and(|only| only != *c) {
            continue;
        }
        let i = match kls_update::inspect(sys, *c, path).await {
            Ok(i) => i,
            Err(e) => {
                // A development build, or a file that does not run: not ours
                // to update.
                tracing::debug!("updates: {}: {e:#}", c.id());
                f.found.retain(|x| x.component != *c);
                continue;
            }
        };
        let mut found = look(sys, &i, &mut fresh).await;
        if o.install && !found.next.is_empty() && found.blocked.is_empty() {
            let due = f.retry.get(c.id()).is_none_or(|r| {
                o.trigger == Trigger::Owner || r.version != found.next || now_ms() >= r.after_ms
            });
            // Ours is the one program certain to be running.
            let running = *c == Component::Keleustes && matches!(i.origin, Origin::Scoop { .. });
            if due && running {
                found.at_relaunch = true;
                kls_update::prefetch(sys, &i).await;
            } else if due {
                busy(Some(*c));
                put(&mut f, found.clone());
                save(core, &f)?;
                changed(core).await;
                install(core, sys, lock, &i, &mut found, &mut f, o.trigger).await;
                busy(None);
            } else if let Some(old) = f.found.iter().find(|x| x.component == *c) {
                found.error = old.error.clone();
            }
        }
        put(&mut f, found);
        save(core, &f)?;
    }
    if o.only.is_none() {
        f.found
            .retain(|x| programs.iter().any(|(c, _)| *c == x.component));
        f.checked_at = now_ms();
        if o.trigger == Trigger::Auto {
            f.timer_at = f.checked_at;
        }
        for c in [Component::Broker, Component::Belai, Component::Cli] {
            match kls_update::release::latest(sys, c).await {
                Ok(v) => {
                    f.latest.insert(c.id().into(), v.to_string());
                }
                Err(e) => tracing::debug!("latest {}: {e:#}", c.id()),
            }
        }
    }
    save(core, &f)?;
    drop(_checking);
    announce(core, &mut f).await?;
    changed(core).await;
    Ok(view(core).await)
}

fn put(f: &mut File, found: Found) {
    f.found.retain(|x| x.component != found.component);
    f.found.push(found);
    f.found.sort_by_key(|x| x.component);
}

async fn changed(core: &Core) {
    if let Err(e) = core.emit(kinds::CHANGED, "", &json!({})).await {
        tracing::debug!("updates: {e:#}");
    }
}

/// The next version of one program, in the form the screens show.
async fn look(sys: &dyn Sys, i: &Installed, fresh: &mut HashSet<PathBuf>) -> Found {
    let mut f = Found {
        component: i.component,
        path: i.path.clone(),
        channel: i.origin.name().into(),
        installed: i.version.to_string(),
        next: String::new(),
        at_relaunch: false,
        blocked: String::new(),
        command: String::new(),
        error: String::new(),
    };
    let refreshed = match i.origin.catalogue() {
        Some(p) if !fresh.contains(p) => match kls_update::refresh(sys, i).await {
            Ok(()) => {
                fresh.insert(p.to_path_buf());
                Ok(())
            }
            Err(e) => Err(e),
        },
        _ => Ok(()),
    };
    let next = match refreshed {
        Ok(()) => kls_update::available(sys, i).await,
        Err(e) => Err(e),
    };
    match next {
        Ok(Available::Current) => {}
        Ok(Available::Update(v)) => f.next = v.to_string(),
        Ok(Available::Manual {
            version,
            why,
            command,
        }) => {
            f.next = version.to_string();
            f.blocked = why;
            f.command = command;
        }
        Err(e) => f.error = clean(&e),
    }
    f
}

fn clean(e: &anyhow::Error) -> String {
    crate::harness::clean_line(&crate::hosts::scrub_line(&format!("{e:#}")), 400)
}

async fn install(
    core: &Core,
    sys: &dyn Sys,
    lock: &Path,
    i: &Installed,
    found: &mut Found,
    f: &mut File,
    trigger: Trigger,
) {
    let c = i.component;
    let next = found.next.clone();
    let r = async {
        crate::control::check(core, "provision", c.id(), "keleustes@updates").await?;
        // belai's first install and an update never run together.
        let _machine = bootstrap::MACHINE.lock().await;
        let _lock = kls_update::lock::take(lock, LOCK_WAIT)
            .await?
            .context("another Vulnesis program is updating; trying again later")?;
        let to = Version::parse(&next).context("not a version")?;
        kls_update::install(sys, i, &to).await
    }
    .await;
    let held = r.as_ref().err().is_some_and(crate::control::is_blocked);
    let said = r.as_ref().map(|o| o.sha256.as_str());
    record_install(core, found, &i.version.to_string(), &next, trigger, said).await;
    match r {
        Ok(o) => {
            found.installed = o.to.to_string();
            found.next.clear();
            f.retry.remove(c.id());
        }
        // Held by the kill switch: not the version's fault, so the next check
        // tries again.
        Err(e) if held => found.error = clean(&e),
        Err(e) => {
            tracing::warn!("updating {}: {e:#}", c.id());
            found.error = clean(&e);
            tried(f, c, &next);
        }
    }
}

/// Notes that `version` would not install, so it is left alone for a while.
fn tried(f: &mut File, c: Component, version: &str) {
    let r = f.retry.entry(c.id().into()).or_default();
    let failures = if r.version == version {
        r.failures + 1
    } else {
        1
    };
    *r = Retry {
        version: version.into(),
        failures,
        after_ms: now_ms() + retry_ms(failures),
    };
}

/// Audits one install: the verified hash (empty for a package manager's), or
/// why it did not happen.
async fn record_install(
    core: &Core,
    f: &Found,
    from: &str,
    to: &str,
    trigger: Trigger,
    r: std::result::Result<&str, &anyhow::Error>,
) {
    let (actor, actor_kind) = match trigger {
        Trigger::Auto => ("keleustes", "system"),
        Trigger::Owner => ("owner", "user"),
    };
    let outcome = match r {
        Ok(_) => "ok",
        Err(e) if crate::control::is_blocked(e) => "refused",
        Err(_) => "failed",
    };
    let (id, channel) = (f.component.id(), &f.channel);
    let d = LedgerDraft {
        kind: "update.install".into(),
        actor: actor.into(),
        actor_kind: actor_kind.into(),
        msg: format!("update.install {id} {from} to {to} via {channel}: {outcome}"),
        subject: json!({ "component": id }),
        payload: json!({
            "from": from, "to": to, "channel": channel, "path": f.path,
            "outcome": outcome, "sha256": r.unwrap_or_default(),
            "error": r.err().map(clean),
        }),
        origin: "factory".into(),
        ..Default::default()
    };
    if let Err(e) = core.audit_record(d).await {
        tracing::warn!("auditing update.install: {e:#}");
    }
}

/// 6 h after the first failure, then twice as long each time, up to a week.
fn retry_ms(failures: u32) -> i64 {
    (6 * HOUR_MS * (1 << failures.saturating_sub(1).min(10))).min(MAX_RETRY_MS)
}

/// Sends [`kinds::READY`] once for each program and version.
async fn announce(core: &Core, f: &mut File) -> Result<()> {
    let mut sent = false;
    for i in view(core).await.items {
        let (id, v) = (i.found.component.id(), i.target());
        if i.state == State::Relaunch && f.announced.get(id).map(String::as_str) != Some(v) {
            core.emit(
                kinds::READY,
                id,
                &json!({ "component": id, "label": i.found.component.label(), "version": v }),
            )
            .await?;
            f.announced.insert(id.into(), v.into());
            sent = true;
        }
    }
    if sent { save(core, f) } else { Ok(()) }
}

/// The nodes this machine's own belai and broker are joined as. They are
/// updated directly, under the settings for this machine.
async fn nodes_here(core: &Core) -> Vec<String> {
    let mut ids = Vec::new();
    ids.extend(bootstrap::local_node_id(core).await);
    if let Some(exe) = crate::llm::local::find() {
        let st = tokio::task::spawn_blocking(move || crate::llm::local::status(&exe)).await;
        if let Ok(Ok(l)) = st {
            ids.extend(Some(l.node_id).filter(|id| !id.is_empty()));
        }
    }
    ids
}

/// Audits that the owner relaunched Keleustes into the version installed.
pub async fn record_relaunch(core: &Core, to: &str, steps: usize) -> Result<()> {
    let from = env!("CARGO_PKG_VERSION");
    core.audit_record(LedgerDraft {
        kind: "update.relaunch".into(),
        actor: "owner".into(),
        actor_kind: "user".into(),
        msg: format!("update.relaunch keleustes {from} to {to}"),
        subject: json!({ "component": "keleustes" }),
        payload: json!({ "from": from, "to": to, "stepsToRepeat": steps }),
        origin: "factory".into(),
        ..Default::default()
    })
    .await?;
    Ok(())
}

/// Starts the updater for the life of the process. Not in a debug build: a
/// developer's `cargo run` should not upgrade their installed tools.
pub fn start(core: &Core, headless: bool) {
    let idle = off() || (cfg!(debug_assertions) && std::env::var_os("KLS_TEST_RELEASES").is_none());
    let core = core.clone();
    tokio::spawn(async move {
        let settle = || async {
            if let Err(e) = handoff::settle(&core).await {
                tracing::warn!("the update made at relaunch: {e:#}");
            }
        };
        settle().await;
        if idle {
            return;
        }
        tokio::time::sleep(if cfg!(debug_assertions) {
            Duration::from_secs(2)
        } else {
            FIRST
        })
        .await;
        loop {
            settle().await;
            let every = every(&core).await;
            let last = load(&core).timer_at;
            let age = Duration::from_millis((now_ms() - last).max(0) as u64);
            // A clock set back would otherwise hold checks for as long.
            let due = age >= every || last > now_ms();
            if due {
                let install = on(&core, keys::AUTO_INSTALL, true).await
                    && (!headless || on(&core, keys::HEADLESS, false).await);
                let o = Options {
                    trigger: Trigger::Auto,
                    install,
                    only: None,
                };
                if let Err(e) = check(&core, o).await {
                    tracing::warn!("checking for updates: {e:#}");
                }
            }
            if let Err(e) = hosts::update_all(&core).await {
                tracing::warn!("updating hosts: {e:#}");
            }
            // Looks at the clock again every few minutes, so a changed
            // setting or a laptop that slept is noticed. The odd seconds keep
            // a fleet started together from asking in step.
            let spread = u64::from(std::process::id() % 120);
            let wait = if cfg!(debug_assertions) {
                10
            } else {
                240 + spread
            };
            tokio::time::sleep(Duration::from_secs(wait)).await;
        }
    });
}

#[cfg(test)]
mod tests;
