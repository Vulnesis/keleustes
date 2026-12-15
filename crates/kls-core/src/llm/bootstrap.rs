//! The model broker on this machine, set up like belai
//! (`crate::belai::bootstrap`): when the window opens, `kls-broker` is
//! installed if it is missing, joined to this Keleustes and started as the
//! user's service. It loads no model on its own.
//!
//! The owner's choices stand. A broker that was stopped, whose service was
//! removed, that was revoked or that belongs to another Keleustes is left as
//! it is until the owner launches it from Fleet. [`keys::AUTOSTART`] turns the
//! start-up run off.
//!
//! The binary is the one of this Keleustes release, checked against the
//! release's checksums. Homebrew is not used: the formula that has it would
//! install a second Keleustes. The join token is minted here, written to the
//! broker's stdin and kept nowhere.

use super::local::{self, BIN, Local};
use crate::Core;
use crate::belai::bootstrap::{
    self, Claim, Env, JoinMinter, RealSys, Sys, Trigger, audit_tool, setting_on,
};
use crate::belai::launch::{self, BrokerOptions};
use anyhow::{Result, anyhow, bail};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub mod keys {
    /// Set the broker up on this machine when the window opens (default on).
    pub const AUTOSTART: &str = "broker.autostart";
    /// The options last launched from Fleet (JSON `BrokerOptions`).
    pub const OPTIONS: &str = "broker.local_options";
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    /// Not looked at yet.
    #[default]
    Idle,
    Working,
    Running,
    /// Not running, by the owner's choice or a setting.
    Stopped,
    /// Something needs a person.
    Failed,
    Unsupported,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub phase: Phase,
    /// One line, cleaned.
    pub message: String,
    /// Exact commands a person can run instead.
    pub manual: Vec<String>,
    /// Its enrollment is another Keleustes's: a launch must replace it.
    pub elsewhere: bool,
    /// This Keleustes revoked the broker here; a launch rejoins it as
    /// `node_id`.
    pub revoked: bool,
    /// The node the broker here is or was. Empty: not joined.
    pub node_id: String,
}

impl Status {
    fn new(phase: Phase, message: &str) -> Self {
        Self {
            phase,
            message: crate::harness::clean_line(message, 600),
            ..Default::default()
        }
    }
}

static STATUS: OnceLock<Mutex<Status>> = OnceLock::new();
static RUNNING: AtomicBool = AtomicBool::new(false);

fn shared() -> &'static Mutex<Status> {
    STATUS.get_or_init(Mutex::default)
}

/// The latest status of this process.
pub fn status() -> Status {
    shared().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn put(st: &Mutex<Status>, s: Status) {
    *st.lock().unwrap_or_else(|e| e.into_inner()) = s;
}

fn set(st: &Mutex<Status>, phase: Phase, message: &str) {
    put(st, Status::new(phase, message));
}

/// The options last launched here, or the defaults.
pub async fn saved_options(core: &Core) -> BrokerOptions {
    match core.store().setting(keys::OPTIONS).await {
        Ok(Some(raw)) => serde_json::from_str(&raw)
            .inspect_err(|e| tracing::warn!("{}: {e}", keys::OPTIONS))
            .unwrap_or_default(),
        _ => BrokerOptions::default(),
    }
}

/// The start-up run. Never fails: the outcome is in [`status`].
pub async fn start(core: &Core, minter: &dyn JoinMinter) {
    let Some(_claim) = Claim::take(&RUNNING) else {
        return;
    };
    let opts = saved_options(core).await;
    let sys = RealSys::new(core.data_dir());
    run_with(core, &sys, minter, Trigger::Startup, &opts, shared()).await;
}

/// Launches the broker on this machine with `opts`, and keeps them once it
/// runs. An error is about the request; how it went is in [`status`].
pub async fn launch(core: &Core, minter: &dyn JoinMinter, opts: &BrokerOptions) -> Result<()> {
    launch::check_listen(&opts.listen).map_err(|e| anyhow!(e))?;
    let Some(_claim) = Claim::take(&RUNNING) else {
        bail!("the model broker is already being set up on this machine");
    };
    let sys = RealSys::new(core.data_dir());
    run_with(core, &sys, minter, Trigger::Launch, opts, shared()).await;
    Ok(())
}

/// Looks at the broker on this machine and changes nothing.
pub async fn check(core: &Core) {
    let Some(_claim) = Claim::take(&RUNNING) else {
        return;
    };
    let sys = RealSys::new(core.data_dir());
    if let Err(e) = check_with(core, &sys, shared()).await {
        tracing::debug!("model broker on this machine: {e:#}");
    }
}

async fn check_with(core: &Core, sys: &dyn Sys, st: &Mutex<Status>) -> Result<()> {
    let env = sys.env();
    let now = if env.os == "windows" {
        unsupported()
    } else {
        match find(sys, &env) {
            None => Status::new(Phase::Stopped, "The model broker is not installed"),
            Some(exe) => {
                let l = blocking(move || local::status(&exe)).await?;
                at_rest(&joined(core, &l).await?, &l)
            }
        }
    };
    let mut g = st.lock().unwrap_or_else(|e| e.into_inner());
    // Why the last launch failed stays in view until it runs.
    if g.phase != Phase::Failed || now.phase == Phase::Running {
        *g = now;
    }
    Ok(())
}

fn unsupported() -> Status {
    Status::new(
        Phase::Unsupported,
        "The model broker is not available on Windows",
    )
}

/// What a broker nobody is launching shows.
fn at_rest(join: &Join, l: &Local) -> Status {
    let (phase, text) = match join {
        Join::New => (Phase::Stopped, "The model broker is not set up"),
        Join::Ours if l.active => (Phase::Running, "The model broker is running"),
        Join::Ours => (Phase::Stopped, "The model broker is stopped"),
        Join::Revoked => (
            Phase::Stopped,
            "The model broker here was revoked. Launch it to join it again",
        ),
        Join::Elsewhere => (
            Phase::Stopped,
            "The model broker here is joined to another Keleustes",
        ),
    };
    Status {
        elsewhere: *join == Join::Elsewhere,
        revoked: *join == Join::Revoked,
        node_id: l.node_id.clone(),
        ..Status::new(phase, text)
    }
}

/// Where the broker at hand stands with this Keleustes.
#[derive(Debug, PartialEq)]
enum Join {
    New,
    Ours,
    Revoked,
    Elsewhere,
}

async fn joined(core: &Core, l: &Local) -> Result<Join> {
    if l.node_id.is_empty() {
        return Ok(Join::New);
    }
    Ok(match core.store().node(&l.node_id).await? {
        Some(n) if n.revoked_at.is_some() => Join::Revoked,
        Some(_) => Join::Ours,
        None => Join::Elsewhere,
    })
}

fn find(sys: &dyn Sys, env: &Env) -> Option<PathBuf> {
    let beside = env.exe.as_deref().and_then(Path::parent);
    beside
        .map(|d| d.join(BIN))
        .filter(|p| sys.is_file(p))
        .or_else(|| sys.which(BIN))
        .or_else(|| {
            bootstrap::install_dir(env)
                .into_iter()
                .chain(env.home.as_ref().map(|h| h.join(".local/bin")))
                .map(|d| d.join(BIN))
                .find(|p| sys.is_file(p))
        })
}

/// Runs a `local` call off the async threads.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await?
}

async fn run_with(
    core: &Core,
    sys: &dyn Sys,
    minter: &dyn JoinMinter,
    trigger: Trigger,
    opts: &BrokerOptions,
    st: &Mutex<Status>,
) {
    // This machine's broker is always a service on its own data directory,
    // the one its status and power controls read.
    let opts = BrokerOptions {
        listen: opts.listen.clone(),
        replace: opts.replace,
        ..Default::default()
    };
    if let Err(e) = steps(core, sys, minter, trigger, &opts, st).await {
        let message = format!("{e:#}");
        tracing::warn!("model broker on this machine: {message}");
        let mut manual = Vec::new();
        if find(sys, &sys.env()).is_some() {
            manual.push("keleustes token new --broker".to_string());
            manual.push(format!("{BIN} {}", opts.join_args().join(" ")));
            manual.push(format!(
                "{BIN} {}",
                opts.run_args().unwrap_or_default().join(" ")
            ));
        }
        put(
            st,
            Status {
                manual,
                ..Status::new(Phase::Failed, &message)
            },
        );
    }
}

async fn steps(
    core: &Core,
    sys: &dyn Sys,
    minter: &dyn JoinMinter,
    trigger: Trigger,
    opts: &BrokerOptions,
    st: &Mutex<Status>,
) -> Result<()> {
    let env = sys.env();
    if env.os == "windows" {
        put(st, unsupported());
        return Ok(());
    }
    let asked = trigger != Trigger::Startup;
    let auto = asked || setting_on(core, keys::AUTOSTART).await;
    set(st, Phase::Working, "Checking for the model broker…");
    let exe = match find(sys, &env) {
        Some(p) => p,
        None if !asked && !(auto && setting_on(core, bootstrap::keys::AUTO_INSTALL).await) => {
            set(
                st,
                Phase::Stopped,
                "The model broker is not installed, and automatic setup is off",
            );
            return Ok(());
        }
        None => {
            set(st, Phase::Working, "Installing the model broker…");
            install(core, sys, &env, trigger).await?
        }
    };
    let l = blocking({
        let exe = exe.clone();
        move || local::status(&exe)
    })
    .await?;
    let join = joined(core, &l).await?;
    let rejoin = match join {
        Join::New => asked || auto,
        Join::Revoked => asked,
        Join::Elsewhere => asked && opts.replace,
        Join::Ours => false,
    };
    let restart = join == Join::Ours
        && asked
        && (!l.active || saved_options(core).await.listen != opts.listen);
    if !rejoin && !restart {
        put(st, at_rest(&join, &l));
        return Ok(());
    }
    let mut token_id = None;
    let r = async {
        if rejoin {
            set(st, Phase::Working, "Joining the model broker…");
            // A revoked broker comes back as the node it was.
            let (id, token) = if join == Join::Revoked {
                let name = match core.store().node(&l.node_id).await? {
                    Some(n) => n.name,
                    None => "model broker on this machine".into(),
                };
                minter.mint_rejoin(&name, "broker", &l.node_id).await?
            } else {
                minter
                    .mint_broker_join("model broker on this machine")
                    .await?
            };
            token_id = Some(id);
            let (exe, opts) = (exe.clone(), opts.clone());
            blocking(move || local::join(&exe, &token, &opts)).await?;
        }
        set(st, Phase::Working, "Starting the model broker…");
        let (exe, opts) = (exe.clone(), opts.clone());
        blocking(move || {
            local::install_service(&exe, &opts)?;
            // A taken port ends it a moment after the service manager said yes.
            std::thread::sleep(SETTLE);
            if !local::status(&exe)?.active {
                bail!("its service did not stay up; is {} in use?", opts.listen);
            }
            Ok(())
        })
        .await
    }
    .await;
    let outcome = if r.is_ok() { "ok" } else { "failed" };
    audit_tool(
        core,
        trigger,
        "broker",
        "broker.autostart",
        format!("broker.autostart started the model broker on this machine: {outcome}"),
        json!({ "token_id": token_id, "listen": opts.listen, "replaced": rejoin && opts.replace,
                "outcome": outcome, "error": r.as_ref().err().map(|e| format!("{e:#}")) }),
    )
    .await;
    r?;
    if asked {
        core.store()
            .set_setting(keys::OPTIONS, &serde_json::to_string(opts)?)
            .await?;
    }
    set(st, Phase::Running, "The model broker is running");
    Ok(())
}

const SETTLE: Duration = Duration::from_millis(if cfg!(test) { 0 } else { 2000 });

/// The release this Keleustes came from.
fn release_base() -> String {
    format!(
        "https://github.com/Vulnesis/keleustes/releases/download/v{}",
        env!("CARGO_PKG_VERSION")
    )
}

async fn install(core: &Core, sys: &dyn Sys, env: &Env, trigger: Trigger) -> Result<PathBuf> {
    let (os, arch) = bootstrap::platform(&env.os, &env.arch)
        .ok_or_else(|| anyhow!("no {BIN} release for {}/{}", env.os, env.arch))?;
    let dest = bootstrap::install_dir(env)
        .ok_or_else(|| anyhow!("no directory to install into (no home directory)"))?
        .join(BIN);
    let asset = format!("{BIN}-{os}-{arch}");
    let r = bootstrap::install_asset(sys, BIN, &release_base(), &asset, &dest).await;
    let outcome = if r.is_ok() { "ok" } else { "failed" };
    audit_tool(
        core,
        trigger,
        "broker",
        "broker.install",
        format!("broker.install {asset}: {outcome}"),
        json!({ "outcome": outcome, "path": dest.to_string_lossy(),
                "version": env!("CARGO_PKG_VERSION"),
                "sha256": r.as_ref().ok(), "error": r.as_ref().err().map(|e| format!("{e:#}")) }),
    )
    .await;
    r.map(|_| dest)
}

#[cfg(all(test, unix))]
mod tests;
