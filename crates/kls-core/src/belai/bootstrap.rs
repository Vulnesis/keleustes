//! Bootstrap: belai and the Vulnesis CLI on this machine (harnesses.md,
//! "the picker always shows real state").
//!
//! At start (and from the New session dialog's buttons) Keleustes installs
//! whichever of `belai` and `vulnesis` is missing, then makes sure a local
//! `belai rc` serves it:
//!
//! 1. **Detect.** Each binary on PATH (or where an earlier bootstrap put it)
//!    and its `--version`. A missing binary is installed. An installed one is
//!    never replaced: an old belai (below [`MIN_BELAI`], or from the retired
//!    `0.1xx` line) is reported with the update command, and a version that
//!    does not parse (a `dev` build) is left alone.
//! 2. **Choose the channel** Keleustes itself came from, first match wins: a
//!    Homebrew Cellar keleustes → brew; a Scoop keleustes, or Windows with
//!    scoop → scoop; brew on PATH → brew; otherwise the GitHub release, whose
//!    asset is checked against the release's `checksums.txt` (and its Ed25519
//!    signature when the release has one) before it is written, atomically
//!    and mode 0755, next to the keleustes binary or in `~/.local/bin`.
//! 3. **Start rc.** With a local belai profile paired to this server and no
//!    live daemon, `belai rc --detach`. With no profile at all, a single-use
//!    join token is minted and redeemed locally (`belai connect <token>`)
//!    first. A revoked one rejoins the same way, but only when the owner asks.
//!    A profile paired with another server is left alone. The options last
//!    launched from Fleet ([`keys::RC_OPTIONS`]) are passed on; only [`launch`]
//!    and a rejoin restart a live rc.
//!
//! Every command runs from an argv (no shell); its output goes to
//! `<data>/belai-bootstrap.log`. Installs and rc starts are audited
//! (`belai.install`, `belai.rc_autostart`). The settings
//! [`keys::AUTO_INSTALL`] and [`keys::RC_AUTOSTART`] (both on by default)
//! turn the start-up run off; the dialog's buttons are the owner asking and
//! run regardless. Command output is untrusted: only a scrubbed, capped last
//! line reaches the UI.
//!
//! The planning functions are pure; the machine is behind [`Sys`] so tests
//! drive every branch with a fake.

use super::launch::{self, RcOptions};
use crate::Core;
use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use kls_store::audit::LedgerDraft;
use kls_store::now_ms;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub mod keys {
    /// Install belai and the Vulnesis CLI when they are missing (default on).
    pub const AUTO_INSTALL: &str = "belai.auto_install";
    /// Start `belai rc` on this machine, joining it first when it has no
    /// profile (default on).
    pub const RC_AUTOSTART: &str = "belai.rc_autostart";
    /// The `belai rc` options last launched from Fleet (JSON
    /// [`RcOptions`](super::RcOptions)). Unset: belai's own defaults.
    pub const RC_OPTIONS: &str = "belai.rc_options";
}

/// The oldest belai Keleustes fully drives: harness adverts on every link,
/// announces with acks and native session adoption (belai v0.1.0). belai
/// restarted its versions at 0.0.1; the retired 0.1xx line ranks below it.
pub const MIN_BELAI: &str = "0.1.0";

/// Largest release asset taken (the guardrails build carries a model).
const MAX_ASSET: usize = 512 * 1024 * 1024;
/// Largest `checksums.txt` or signature taken.
const MAX_CHECKSUMS: usize = 256 * 1024;
/// Smaller than this is a failed download, not a binary.
const MIN_ASSET: usize = 1024;
/// Longest line of command output kept for the UI.
const MAX_LINE: usize = 300;
const QUICK: Duration = Duration::from_secs(60);
const INSTALL: Duration = Duration::from_secs(20 * 60);
pub(super) const SCOOP_BUCKET: &str = "https://github.com/Vulnesis/scoop-bucket";

/// The two binaries Keleustes looks after.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Belai,
    /// The Vulnesis CLI (`vulnesis`; `vulnetix` before the rename).
    Cli,
}

/// The release names of Rust's `std::env::consts` `os` and `arch`.
pub(crate) fn platform(os: &str, arch: &str) -> Option<(&'static str, &'static str)> {
    let os = match os {
        "linux" => "linux",
        "macos" => "darwin",
        "windows" => "windows",
        _ => return None,
    };
    let arch = match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        _ => return None,
    };
    Some((os, arch))
}

impl Tool {
    pub const ALL: [Tool; 2] = [Tool::Belai, Tool::Cli];

    pub fn bin(self) -> &'static str {
        match self {
            Tool::Belai => "belai",
            Tool::Cli => "vulnesis",
        }
    }

    /// Older names that count as installed.
    fn legacy(self) -> &'static [&'static str] {
        match self {
            Tool::Belai => &[],
            Tool::Cli => &["vulnetix"],
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Tool::Belai => "belai",
            Tool::Cli => "the Vulnesis CLI",
        }
    }

    pub fn formula(self) -> &'static str {
        match self {
            Tool::Belai => "vulnesis/tap/belai",
            Tool::Cli => "vulnesis/tap/vulnesis",
        }
    }

    /// The bucket-qualified Scoop manifest.
    pub fn scoop(self) -> &'static str {
        match self {
            Tool::Belai => "vulnesis/belai",
            Tool::Cli => "vulnesis/vulnesis",
        }
    }

    fn repo(self) -> &'static str {
        match self {
            Tool::Belai => "Vulnesis/belai",
            Tool::Cli => "Vulnesis/cli",
        }
    }

    /// The release asset for `os`/`arch` (Rust's `std::env::consts` names).
    pub fn asset(self, os: &str, arch: &str) -> Option<String> {
        let (os, arch) = platform(os, arch)?;
        let ext = if os == "windows" { ".exe" } else { "" };
        Some(match self {
            Tool::Belai => format!("belai-bert-guardrails-{os}-{arch}{ext}"),
            Tool::Cli => format!("vulnesis-{os}-{arch}{ext}"),
        })
    }

    /// Where the latest release's assets download from.
    pub fn release_base(self) -> String {
        format!(
            "https://github.com/{}/releases/latest/download",
            self.repo()
        )
    }

    fn file_name(self, os: &str) -> String {
        if os == "windows" {
            format!("{}.exe", self.bin())
        } else {
            self.bin().to_string()
        }
    }
}

// ---- Versions ---------------------------------------------------------------

pub use kls_update::version::{Version, version_in};

/// One binary as detected.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    pub path: Option<PathBuf>,
    /// The `--version` word as printed (scrubbed, capped), for display.
    pub raw: String,
    pub version: Option<Version>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Missing,
    Current,
    /// Older than Keleustes needs: reported, not replaced.
    Stale,
    /// A version that does not parse (a dev build): left alone.
    Unknown,
}

pub fn verdict(tool: Tool, f: &Found) -> Verdict {
    match (&f.path, &f.version) {
        (None, _) => Verdict::Missing,
        (Some(_), None) => Verdict::Unknown,
        (Some(_), Some(v)) => match tool {
            Tool::Belai if *v < Version::parse(MIN_BELAI).expect("MIN_BELAI parses") => {
                Verdict::Stale
            }
            _ => Verdict::Current,
        },
    }
}

// ---- Channel and plan ---------------------------------------------------------

/// What the planner knows about the machine.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Env {
    /// `std::env::consts::OS` / `ARCH`.
    pub os: String,
    pub arch: String,
    /// This keleustes binary, symlinks resolved.
    pub exe: Option<PathBuf>,
    pub exe_dir_writable: bool,
    pub home: Option<PathBuf>,
    /// Windows `%LOCALAPPDATA%`.
    pub local_app_data: Option<PathBuf>,
    /// `brew` / `scoop` on PATH.
    pub brew: Option<PathBuf>,
    pub scoop: Option<PathBuf>,
    /// `scoop bucket list` names the vulnesis bucket.
    pub scoop_bucket: bool,
    /// belai's home: `$BELAI_HOME`, else [`belai_dir`].
    pub belai_home: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Channel {
    /// The `brew` to run.
    Brew(PathBuf),
    /// The `scoop` to run.
    Scoop(PathBuf),
    /// GitHub release assets into `dir` (None: no place to put them).
    Release { dir: Option<PathBuf> },
}

impl Channel {
    pub fn name(&self) -> &'static str {
        match self {
            Channel::Brew(_) => "brew",
            Channel::Scoop(_) => "scoop",
            Channel::Release { .. } => "release",
        }
    }
}

fn components(p: &Path) -> Vec<String> {
    p.components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect()
}

/// The Homebrew prefix when `exe` is under `<prefix>/Cellar/keleustes`.
pub fn cellar_prefix(exe: &Path) -> Option<PathBuf> {
    let parts = components(exe);
    let at = parts
        .windows(2)
        .position(|w| w[0] == "cellar" && w[1] == "keleustes")?;
    Some(exe.components().take(at).collect())
}

/// The Scoop root when `exe` is under `<root>/apps/keleustes` (root named
/// `scoop`).
pub fn scoop_root(exe: &Path) -> Option<PathBuf> {
    let parts = components(exe);
    let at = parts
        .windows(3)
        .position(|w| w[0] == "scoop" && w[1] == "apps" && w[2] == "keleustes")?;
    Some(exe.components().take(at + 1).collect())
}

/// Where release binaries go: beside keleustes when that is writable, else
/// `~/.local/bin` (Windows: `%LOCALAPPDATA%\Programs\Vulnesis`).
pub fn install_dir(env: &Env) -> Option<PathBuf> {
    if env.exe_dir_writable
        && let Some(d) = env.exe.as_deref().and_then(Path::parent)
    {
        return Some(d.to_path_buf());
    }
    if env.os == "windows" {
        env.local_app_data
            .as_ref()
            .map(|d| d.join("Programs").join("Vulnesis"))
    } else {
        env.home.as_ref().map(|h| h.join(".local").join("bin"))
    }
}

/// The channel Keleustes itself came from (first match wins).
pub fn choose_channel(env: &Env) -> Channel {
    let windows = env.os == "windows";
    if let Some(prefix) = env.exe.as_deref().and_then(cellar_prefix) {
        return Channel::Brew(
            env.brew
                .clone()
                .unwrap_or_else(|| prefix.join("bin").join("brew")),
        );
    }
    if let Some(root) = env.exe.as_deref().and_then(scoop_root) {
        let shim = if windows { "scoop.cmd" } else { "scoop" };
        return Channel::Scoop(
            env.scoop
                .clone()
                .unwrap_or_else(|| root.join("shims").join(shim)),
        );
    }
    if windows && let Some(s) = &env.scoop {
        return Channel::Scoop(s.clone());
    }
    if !windows && let Some(b) = &env.brew {
        return Channel::Brew(b.clone());
    }
    Channel::Release {
        dir: install_dir(env),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Run(Vec<String>),
    /// Download `asset` from `base`, check it, install it as `dest`.
    Fetch {
        tool: Tool,
        base: String,
        asset: String,
        dest: PathBuf,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub channel: Channel,
    /// The missing tools, in install order.
    pub install: Vec<Tool>,
    pub steps: Vec<Step>,
    /// The exact commands a person runs to do the same.
    pub manual: Vec<String>,
    /// Stale and unknown versions, with how to update.
    pub notes: Vec<String>,
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// The commands that install `tools` on `ch`, as argvs.
fn channel_steps(env: &Env, ch: &Channel, tools: &[Tool]) -> Result<Vec<Step>> {
    if tools.is_empty() {
        return Ok(Vec::new());
    }
    Ok(match ch {
        Channel::Brew(brew) => {
            let mut argv = vec![s(brew), "install".into()];
            argv.extend(tools.iter().map(|t| t.formula().to_string()));
            vec![Step::Run(argv)]
        }
        Channel::Scoop(scoop) => {
            let mut out = Vec::new();
            if !env.scoop_bucket {
                out.push(Step::Run(vec![
                    s(scoop),
                    "bucket".into(),
                    "add".into(),
                    "vulnesis".into(),
                    SCOOP_BUCKET.into(),
                ]));
            }
            let mut argv = vec![s(scoop), "install".into()];
            argv.extend(tools.iter().map(|t| t.scoop().to_string()));
            out.push(Step::Run(argv));
            out
        }
        Channel::Release { dir } => {
            let dir = dir
                .as_ref()
                .ok_or_else(|| anyhow!("no directory to install into (no home directory)"))?;
            tools
                .iter()
                .map(|t| {
                    let asset = t.asset(&env.os, &env.arch).ok_or_else(|| {
                        anyhow!("no {} release for {}/{}", t.bin(), env.os, env.arch)
                    })?;
                    Ok(Step::Fetch {
                        tool: *t,
                        base: t.release_base(),
                        asset,
                        dest: dir.join(t.file_name(&env.os)),
                    })
                })
                .collect::<Result<_>>()?
        }
    })
}

/// A step as a person would type it.
pub fn step_text(step: &Step) -> String {
    match step {
        Step::Run(argv) => argv
            .iter()
            .map(|a| {
                if a.contains(' ') {
                    format!("\"{a}\"")
                } else {
                    a.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
        Step::Fetch {
            base, asset, dest, ..
        } => format!(
            "download {base}/{asset}, check it against {base}/checksums.txt, save it as {} (mode 0755)",
            dest.display()
        ),
    }
}

fn update_text(ch: &Channel, tool: Tool, env: &Env) -> String {
    match ch {
        Channel::Brew(b) => format!("{} upgrade {}", s(b), tool.formula()),
        Channel::Scoop(sc) => format!("{} update {}", s(sc), tool.bin()),
        Channel::Release { .. } => match tool.asset(&env.os, &env.arch) {
            Some(a) => format!("download {}/{a}", tool.release_base()),
            None => format!(
                "install {} from https://github.com/{}/releases",
                tool.bin(),
                tool.repo()
            ),
        },
    }
}

/// What to install and how, from what was detected.
pub fn plan(env: &Env, belai: &Found, cli: &Found) -> Result<Plan> {
    let channel = choose_channel(env);
    let mut install = Vec::new();
    let mut notes = Vec::new();
    for (tool, f) in [(Tool::Belai, belai), (Tool::Cli, cli)] {
        match verdict(tool, f) {
            Verdict::Missing => install.push(tool),
            Verdict::Current => {}
            Verdict::Stale => notes.push(format!(
                "{} {} is older than Keleustes needs ({MIN_BELAI} or later); update: {}",
                tool.bin(),
                f.raw,
                update_text(&channel, tool, env)
            )),
            Verdict::Unknown => notes.push(format!(
                "{} reports version {:?}; Keleustes leaves a development build alone",
                tool.bin(),
                f.raw
            )),
        }
    }
    let steps = channel_steps(env, &channel, &install)?;
    let manual = steps.iter().map(step_text).collect();
    Ok(Plan {
        channel,
        install,
        steps,
        manual,
        notes,
    })
}

// ---- Release verification ---------------------------------------------------

pub use kls_update::release::{RELEASE_PUBLIC_KEY, expected_sha256, verify_signature};

/// Verifies a downloaded asset the way install.sh does: refuses when it
/// cannot check (no entry) as when it checked and found a mismatch. Returns
/// the asset's SHA-256.
pub fn verify_release(
    asset: &str,
    bytes: &[u8],
    checksums: &str,
    sig_b64: Option<&str>,
    key_b64: &str,
) -> Result<String> {
    if let Some(sig) = sig_b64 {
        verify_signature(checksums.as_bytes(), sig, key_b64)?;
    }
    if bytes.len() < MIN_ASSET {
        bail!(
            "{asset} is suspiciously small ({} bytes): the download failed",
            bytes.len()
        );
    }
    let want = expected_sha256(checksums, asset)
        .ok_or_else(|| anyhow!("{asset} has no entry in checksums.txt, refusing to install"))?;
    let got = hex::encode(Sha256::digest(bytes));
    if got != want {
        bail!("checksum mismatch for {asset}: expected {want}, got {got}; refusing to install");
    }
    Ok(got)
}

// ---- belai's profile and rc -------------------------------------------------

/// The local belai profile, as it relates to this server.
#[derive(Clone, Debug, PartialEq)]
pub enum Profile {
    None,
    /// Paired with this server.
    Ours {
        node_id: String,
    },
    /// This server revoked it.
    Revoked {
        node_id: String,
    },
    /// Paired with another Keleustes (its name, cleaned).
    Other {
        server_name: String,
    },
}

/// belai's server ids are one path element (factorylink.validID).
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Reads `<belai home>/factory/active` and that profile's `profile.json`.
pub fn profile_state(active: Option<&str>, profile_json: Option<&str>, server_id: &str) -> Profile {
    let Some(id) = active.map(str::trim).filter(|id| valid_id(id)) else {
        return Profile::None;
    };
    let Some(v) = profile_json.and_then(|j| serde_json::from_str::<Value>(j).ok()) else {
        return Profile::None;
    };
    let field = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    if field("serverId") != id || id != server_id {
        let name = crate::harness::clean_line(&field("serverName"), 80);
        return Profile::Other {
            server_name: if name.is_empty() {
                id.to_string()
            } else {
                name
            },
        };
    }
    let node_id = crate::harness::clean_line(&field("nodeId"), 64);
    if !field("revoked").is_empty() {
        return Profile::Revoked { node_id };
    }
    Profile::Ours { node_id }
}

fn read_profile(sys: &dyn Sys, env: &Env, server_id: &str) -> Profile {
    let Some(home) = &env.belai_home else {
        return Profile::None;
    };
    let factory = home.join("factory");
    let active = sys.read(&factory.join("active"));
    let json = active
        .as_deref()
        .map(str::trim)
        .filter(|id| valid_id(id))
        .and_then(|id| sys.read(&factory.join(id).join("profile.json")));
    profile_state(active.as_deref(), json.as_deref(), server_id)
}

/// [`read_profile`], and what this server knows of the node: one revoked while
/// belai was not linked has no mark in its own profile yet.
async fn profile_here(core: &Core, sys: &dyn Sys, env: &Env) -> Profile {
    let server_id = core.server_id().await.unwrap_or_default();
    let p = read_profile(sys, env, &server_id);
    if let Profile::Ours { node_id } = &p
        && let Ok(Some(n)) = core.store().node(node_id).await
        && n.revoked_at.is_some()
    {
        return Profile::Revoked {
            node_id: node_id.clone(),
        };
    }
    p
}

// ---- The machine ------------------------------------------------------------

/// A finished command: exit code (None: killed or timed out) and its
/// combined output (capped).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ran {
    pub code: Option<i32>,
    pub out: String,
}

impl Ran {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }

    /// The last non-empty output line, scrubbed and capped: what the UI shows.
    pub fn last_line(&self) -> String {
        let line = self
            .out
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("");
        crate::harness::clean_line(&crate::hosts::scrub_line(line), MAX_LINE)
    }
}

/// Everything the bootstrap does to the machine.
#[async_trait]
pub trait Sys: Send + Sync {
    /// The facts that need no command (os, arch, exe, home, ...).
    fn env(&self) -> Env;
    /// An executable named `bin` on PATH.
    fn which(&self, bin: &str) -> Option<PathBuf>;
    fn is_file(&self, p: &Path) -> bool;
    fn read(&self, p: &Path) -> Option<String>;
    /// Runs an argv (no shell) with a deadline.
    async fn run(&self, argv: &[String], timeout: Duration) -> Result<Ran>;
    /// GETs an https URL; None on 404.
    async fn fetch(&self, url: &str, max: usize) -> Result<Option<Vec<u8>>>;
    /// Writes `bytes` to `dest` atomically (temp file + rename), mode 0755.
    fn install(&self, dest: &Path, bytes: &[u8]) -> Result<()>;
    /// Makes a directory and its parents; one that is there is fine.
    fn make_dir(&self, p: &Path) -> Result<()>;
}

/// Mints a single-use join token for this server (kls-node's hub).
#[async_trait]
pub trait JoinMinter: Send + Sync {
    /// (token id, token text). The text is a secret: never log it.
    async fn mint_join(&self, label: &str) -> Result<(String, String)>;
    /// The same for a model broker on this machine.
    async fn mint_broker_join(&self, label: &str) -> Result<(String, String)>;
    /// A token that takes the revoked node `node_id` of `kind` ("node" or
    /// "broker") back under its own id. A minter that cannot do that mints
    /// a plain join, which makes a new node.
    async fn mint_rejoin(
        &self,
        label: &str,
        kind: &str,
        node_id: &str,
    ) -> Result<(String, String)> {
        let _ = node_id;
        if kind == "broker" {
            self.mint_broker_join(label).await
        } else {
            self.mint_join(label).await
        }
    }
}

fn path_of(sys: &dyn Sys, env: &Env, tool: Tool) -> Option<PathBuf> {
    let on_path = std::iter::once(tool.bin())
        .chain(tool.legacy().iter().copied())
        .find_map(|b| sys.which(b));
    on_path.or_else(|| {
        tool_dirs(env)
            .into_iter()
            .map(|d| d.join(tool.file_name(&env.os)))
            .find(|p| sys.is_file(p))
    })
}

/// Where the programs are when PATH does not name it: an app started from a
/// desktop menu may not have Homebrew's directory there.
pub fn tool_dirs(env: &Env) -> Vec<PathBuf> {
    let exe = env.exe.as_deref();
    let beside = |p: &Option<PathBuf>| p.as_deref().and_then(Path::parent).map(Path::to_path_buf);
    let mut out: Vec<PathBuf> = Vec::new();
    for d in [
        exe.and_then(cellar_prefix).map(|p| p.join("bin")),
        exe.and_then(scoop_root).map(|r| r.join("shims")),
        beside(&env.brew),
        beside(&env.scoop),
        install_dir(env),
        env.home.as_ref().map(|h| h.join(".local").join("bin")),
    ]
    .into_iter()
    .flatten()
    {
        if !out.contains(&d) {
            out.push(d);
        }
    }
    out
}

/// [`tool_dirs`] of this machine.
pub fn local_dirs() -> Vec<PathBuf> {
    tool_dirs(&RealSys::new(Path::new("")).env())
}

/// Finds `tool` ([`path_of`]) and asks it its version.
async fn find(sys: &dyn Sys, env: &Env, tool: Tool) -> Found {
    let Some(path) = path_of(sys, env, tool) else {
        return Found::default();
    };
    let ran = sys
        .run(&[s(&path), "--version".into()], QUICK)
        .await
        .unwrap_or_default();
    let version = version_in(&ran.out);
    let raw = match &version {
        Some(v) => v.to_string(),
        None => ran.last_line().chars().take(40).collect(),
    };
    Found {
        path: Some(path),
        raw,
        version,
    }
}

/// The machine as the planner sees it, and both tools.
pub async fn detect(sys: &dyn Sys) -> (Env, Found, Found) {
    let mut env = sys.env();
    if env.os != "windows" {
        env.brew = sys.which("brew");
    }
    env.scoop = sys.which("scoop");
    if let Some(scoop) = &env.scoop {
        let ran = sys
            .run(&[s(scoop), "bucket".into(), "list".into()], QUICK)
            .await
            .unwrap_or_default();
        env.scoop_bucket = ran
            .out
            .lines()
            .any(|l| l.split_whitespace().next() == Some("vulnesis"));
    }
    let belai = find(sys, &env, Tool::Belai).await;
    let cli = find(sys, &env, Tool::Cli).await;
    (env, belai, cli)
}

// ---- Status -------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    /// Not run yet.
    #[default]
    Idle,
    Checking,
    Installing,
    Connecting,
    StartingRc,
    /// belai is installed and rc runs (or rc autostart is off).
    Done,
    /// Something needs a person: `message` says what, `manual` how.
    Failed,
    /// Both settings are off; nothing ran.
    Disabled,
}

/// What the New session dialog shows about the bootstrap.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BootstrapStatus {
    pub phase: Phase,
    /// One line, cleaned.
    pub message: String,
    /// Exact commands a person can run instead.
    pub manual: Vec<String>,
    /// Stale or unknown versions.
    pub notes: Vec<String>,
    pub channel: String,
    /// "0.0.1 at /path" or empty when missing.
    pub belai: String,
    pub cli: String,
    pub rc_running: bool,
    /// This Keleustes revoked the belai here. It rejoins when the owner asks.
    pub revoked: bool,
    /// The node belai here is, or was before it was revoked. Empty: none of
    /// this Keleustes's.
    pub node_id: String,
    pub at_ms: i64,
}

const REVOKED: &str = "belai here was revoked. Start it to join it again";

impl BootstrapStatus {
    fn place(&mut self, p: &Profile) {
        (self.revoked, self.node_id) = match p {
            Profile::Ours { node_id } => (false, node_id.clone()),
            Profile::Revoked { node_id } => (true, node_id.clone()),
            Profile::None | Profile::Other { .. } => (false, String::new()),
        };
    }

    pub fn busy(&self) -> bool {
        matches!(
            self.phase,
            Phase::Checking | Phase::Installing | Phase::Connecting | Phase::StartingRc
        )
    }
}

static STATUS: OnceLock<Mutex<BootstrapStatus>> = OnceLock::new();
static RUNNING: AtomicBool = AtomicBool::new(false);

fn shared() -> &'static Mutex<BootstrapStatus> {
    STATUS.get_or_init(Mutex::default)
}

/// The latest bootstrap status of this process.
pub fn status() -> BootstrapStatus {
    shared().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set(st: &Mutex<BootstrapStatus>, f: impl FnOnce(&mut BootstrapStatus)) {
    let mut g = st.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut g);
    g.at_ms = now_ms();
}

fn found_text(f: &Found) -> String {
    match &f.path {
        Some(p) => format!("{} at {}", f.raw, p.display()),
        None => String::new(),
    }
}

// ---- The run ------------------------------------------------------------------

/// Who asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// Keleustes starting: the settings decide.
    Startup,
    /// The owner pressed Install or Start: runs whatever the settings say.
    Owner,
    /// The owner launched it with options: as `Owner`, and a live rc restarts.
    Launch,
}

impl Trigger {
    fn actor(self) -> (&'static str, &'static str) {
        match self {
            Trigger::Startup => ("keleustes", "system"),
            Trigger::Owner | Trigger::Launch => ("owner", "user"),
        }
    }
}

/// A boolean setting, default on.
pub async fn setting_on(core: &Core, key: &str) -> bool {
    match core.store().setting(key).await {
        Ok(Some(raw)) => crate::audit::config::field(key)
            .map(|f| crate::audit::config::decode(f, &raw))
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        _ => true,
    }
}

async fn audit(core: &Core, trigger: Trigger, kind: &str, msg: String, payload: Value) {
    audit_tool(core, trigger, "belai", kind, msg, payload).await
}

pub(crate) async fn audit_tool(
    core: &Core,
    trigger: Trigger,
    tool: &str,
    kind: &str,
    msg: String,
    payload: Value,
) {
    let (actor, actor_kind) = trigger.actor();
    let r = core
        .audit_record(LedgerDraft {
            kind: kind.into(),
            actor: actor.into(),
            actor_kind: actor_kind.into(),
            msg,
            subject: json!({ "tool": tool }),
            payload,
            origin: "factory".into(),
            ..Default::default()
        })
        .await;
    if let Err(e) = r {
        tracing::warn!("auditing {kind}: {e:#}");
    }
}

/// Held while anything installs a program on this machine: this bootstrap or
/// an update ([`crate::updates`]).
pub(crate) static MACHINE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Where `tool` is on this machine: on PATH, or where a release install put it.
pub fn locate(tool: Tool) -> Option<PathBuf> {
    let sys = RealSys::new(Path::new(""));
    path_of(&sys, &sys.env(), tool)
}

/// This machine's name, as belai and the broker report it. Empty: unknown.
pub fn hostname() -> String {
    kls_scan::machine::hostname()
}

/// The node id this machine's belai has in this Keleustes, when it is joined
/// to it.
pub async fn local_node_id(core: &Core) -> Option<String> {
    let sys = RealSys::new(Path::new(""));
    let server = core.server_id().await.ok()?;
    match read_profile(&sys, &sys.env(), &server) {
        Profile::Ours { node_id } => Some(node_id).filter(|id| !id.is_empty()),
        _ => None,
    }
}

/// Runs the bootstrap on this machine once (a second call while one runs
/// returns at once). Never fails: the outcome is in [`status`].
pub async fn run(core: &Core, minter: &dyn JoinMinter, trigger: Trigger) {
    let Some(_claim) = Claim::take(&RUNNING) else {
        return;
    };
    let sys = RealSys::new(core.data_dir());
    run_with(core, &sys, minter, trigger, shared()).await;
}

/// One run at a time: held while it lasts.
pub(crate) struct Claim(&'static AtomicBool);

impl Claim {
    pub(crate) fn take(flag: &'static AtomicBool) -> Option<Self> {
        (!flag.swap(true, AtomicOrdering::SeqCst)).then_some(Self(flag))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.0.store(false, AtomicOrdering::SeqCst);
    }
}

/// The options last launched here, None before the first launch.
pub async fn saved_options(core: &Core) -> Option<RcOptions> {
    let raw = core.store().setting(keys::RC_OPTIONS).await.ok()??;
    serde_json::from_str(&raw)
        .inspect_err(|e| tracing::warn!("{}: {e}", keys::RC_OPTIONS))
        .ok()
}

/// A relaunch of the belai on this machine (`node_id`) finished: unless it
/// asked to last only this run (`persist=false`), its flags are kept for
/// the next start of Keleustes or of this machine. Nothing for any other
/// node: belai there keeps its own (`rc-flags.json`).
pub async fn keep_relaunch(
    core: &Core,
    node_id: &str,
    params: &std::collections::BTreeMap<String, String>,
) -> Result<bool> {
    if params.get("persist").map(String::as_str) == Some("false") {
        return Ok(false);
    }
    let here = status().node_id;
    if here.is_empty() || here != node_id {
        return Ok(false);
    }
    let mut opts = saved_options(core)
        .await
        .unwrap_or_else(RcOptions::this_host);
    if !opts.apply_relaunch(params) {
        return Ok(false);
    }
    core.store()
        .set_setting(keys::RC_OPTIONS, &serde_json::to_string(&opts)?)
        .await?;
    tracing::info!(%node_id, "relaunch flags kept for the next start of belai here");
    Ok(true)
}

/// Asks whether belai rc runs on this machine and changes nothing.
pub async fn check(core: &Core) {
    let Some(_claim) = Claim::take(&RUNNING) else {
        return;
    };
    check_with(core, &RealSys::new(core.data_dir()), shared()).await;
}

async fn check_with(core: &Core, sys: &dyn Sys, st: &Mutex<BootstrapStatus>) {
    let env = sys.env();
    let belai = find(sys, &env, Tool::Belai).await;
    let live = match &belai.path {
        Some(p) => sys
            .run(&[s(p), "rc".into(), "--status".into()], QUICK)
            .await
            .is_ok_and(|r| r.ok()),
        None => false,
    };
    let here = profile_here(core, sys, &env).await;
    set(st, |s| {
        s.belai = found_text(&belai);
        s.rc_running = live;
        s.place(&here);
        if live && !s.revoked {
            s.phase = Phase::Done;
            s.message = "belai rc is running".into();
            s.manual.clear();
        } else if s.phase != Phase::Failed {
            // Why the last launch failed stays in view.
            s.phase = Phase::Idle;
            s.message = match belai.path {
                Some(_) if s.revoked => REVOKED,
                Some(_) => "belai rc is not running",
                None => "belai is not installed",
            }
            .into();
        }
    });
}

/// Launches belai on this machine with `opts`, restarting a live rc, and
/// keeps them for later starts once it runs. An error is about the request;
/// how the launch went is in [`status`].
pub async fn launch(core: &Core, minter: &dyn JoinMinter, opts: &RcOptions) -> Result<()> {
    let Some(_claim) = Claim::take(&RUNNING) else {
        bail!("belai is already being set up on this machine");
    };
    let sys = RealSys::new(core.data_dir());
    launch_with(core, &sys, minter, opts, shared()).await
}

async fn launch_with(
    core: &Core,
    sys: &dyn Sys,
    minter: &dyn JoinMinter,
    opts: &RcOptions,
    st: &Mutex<BootstrapStatus>,
) -> Result<()> {
    let opts = opts
        .resolved(sys.env().home.as_deref())
        .map_err(|e| anyhow!(e))?;
    run_opts(core, sys, minter, Trigger::Launch, &opts, st).await;
    let done = st.lock().unwrap_or_else(|e| e.into_inner()).phase == Phase::Done;
    if done {
        core.store()
            .set_setting(keys::RC_OPTIONS, &serde_json::to_string(&opts)?)
            .await?;
    }
    Ok(())
}

/// [`run`] on an injected machine and status.
pub async fn run_with(
    core: &Core,
    sys: &dyn Sys,
    minter: &dyn JoinMinter,
    trigger: Trigger,
    st: &Mutex<BootstrapStatus>,
) {
    let mut opts = saved_options(core).await.unwrap_or_default();
    // belai refuses to start at all over one directory that is gone.
    let mut gone = Vec::new();
    opts.dirs.retain(|d| {
        let there = Path::new(d).is_dir();
        if !there {
            gone.push(format!("{d} is gone, so belai does not offer it"));
        }
        there
    });
    run_opts(core, sys, minter, trigger, &opts, st).await;
    if !gone.is_empty() {
        set(st, |s| s.notes.extend(gone));
    }
}

async fn run_opts(
    core: &Core,
    sys: &dyn Sys,
    minter: &dyn JoinMinter,
    trigger: Trigger,
    opts: &RcOptions,
    st: &Mutex<BootstrapStatus>,
) {
    let (auto_install, rc_autostart) = match trigger {
        Trigger::Owner | Trigger::Launch => (true, true),
        Trigger::Startup => (
            setting_on(core, keys::AUTO_INSTALL).await,
            setting_on(core, keys::RC_AUTOSTART).await,
        ),
    };
    if !auto_install && !rc_autostart {
        set(st, |s| {
            *s = BootstrapStatus {
                phase: Phase::Disabled,
                message: "belai auto install and rc autostart are off".into(),
                ..Default::default()
            }
        });
        return;
    }
    set(st, |s| {
        s.phase = Phase::Checking;
        s.message = "Checking for belai…".into();
        s.manual.clear();
    });
    let (env, mut belai, mut cli) = detect(sys).await;
    let plan = match plan(&env, &belai, &cli) {
        Ok(p) => p,
        Err(e) => {
            fail(
                st,
                format!("cannot plan the belai install: {e:#}"),
                Vec::new(),
            );
            return;
        }
    };
    set(st, |s| {
        s.channel = plan.channel.name().into();
        s.notes = plan.notes.clone();
        s.belai = found_text(&belai);
        s.cli = found_text(&cli);
    });
    if !plan.install.is_empty() {
        if !auto_install {
            let what = names(&plan.install);
            if plan.install.contains(&Tool::Belai) {
                fail(
                    st,
                    format!("{what} missing; automatic install is off"),
                    plan.manual.clone(),
                );
                return;
            }
            set(st, |s| {
                s.notes.push(format!(
                    "{what} missing; automatic install is off: {}",
                    plan.manual.join(" && ")
                ))
            });
        } else {
            set(st, |s| {
                s.phase = Phase::Installing;
                s.message = format!("Installing {}…", names(&plan.install));
            });
            let r = {
                let _machine = MACHINE.lock().await;
                apply(sys, &plan).await
            };
            let (b2, c2) = (
                find(sys, &env, Tool::Belai).await,
                find(sys, &env, Tool::Cli).await,
            );
            (belai, cli) = (b2, c2);
            let ok = r.is_ok();
            audit(
                core,
                trigger,
                "belai.install",
                format!(
                    "belai.install {} via {}: {}",
                    names(&plan.install),
                    plan.channel.name(),
                    if ok { "ok" } else { "failed" }
                ),
                json!({
                    "channel": plan.channel.name(),
                    "tools": plan.install.iter().map(|t| t.bin()).collect::<Vec<_>>(),
                    "outcome": if ok { "ok" } else { "failed" },
                    "belai": belai.raw, "cli": cli.raw,
                    "sha256": r.as_ref().map(|v| v.clone()).unwrap_or_default(),
                    "error": r.as_ref().err().map(|e| format!("{e:#}")),
                }),
            )
            .await;
            set(st, |s| {
                s.belai = found_text(&belai);
                s.cli = found_text(&cli);
            });
            if let Err(e) = r {
                fail(st, format!("{e:#}"), plan.manual.clone());
                return;
            }
        }
    }
    let Some(belai_path) = belai.path.clone() else {
        // The install said it went well.
        let dirs: Vec<String> = tool_dirs(&env).iter().map(|d| s(d)).collect();
        let message = format!(
            "{} installed belai, but it is not on PATH or in {}",
            plan.channel.name(),
            dirs.join(", ")
        );
        fail(st, message, plan.manual.clone());
        return;
    };
    if !rc_autostart {
        set(st, |s| {
            s.phase = Phase::Done;
            s.message = "belai rc autostart is off".into();
            s.manual = vec![format!("{} rc --detach", s_path(&belai_path))];
        });
        return;
    }
    start_rc(core, sys, &env, minter, trigger, &belai_path, opts, st).await;
}

fn s_path(p: &Path) -> String {
    step_text(&Step::Run(vec![s(p)]))
}

fn names(tools: &[Tool]) -> String {
    tools
        .iter()
        .map(|t| t.label())
        .collect::<Vec<_>>()
        .join(" and ")
}

fn fail(st: &Mutex<BootstrapStatus>, message: String, manual: Vec<String>) {
    set(st, |s| {
        s.phase = Phase::Failed;
        s.message = crate::harness::clean_line(&message, MAX_LINE * 2);
        s.manual = manual;
    });
}

/// Downloads `asset` from the release at `base`, checks it and writes it to
/// `dest`. Returns its `sha256  asset` line.
pub(crate) async fn install_asset(
    sys: &dyn Sys,
    what: &str,
    base: &str,
    asset: &str,
    dest: &Path,
) -> Result<String> {
    let bin = sys
        .fetch(&format!("{base}/{asset}"), MAX_ASSET)
        .await?
        .ok_or_else(|| anyhow!("{what} has no {asset} release asset"))?;
    let sums = sys
        .fetch(&format!("{base}/checksums.txt"), MAX_CHECKSUMS)
        .await?
        .ok_or_else(|| anyhow!("could not fetch checksums.txt, refusing to install"))?;
    let sums = String::from_utf8(sums).context("checksums.txt is not text")?;
    let sig = sys
        .fetch(&format!("{base}/checksums.txt.sig"), MAX_CHECKSUMS)
        .await?
        .map(|b| String::from_utf8_lossy(&b).into_owned());
    let sha = verify_release(asset, &bin, &sums, sig.as_deref(), RELEASE_PUBLIC_KEY)?;
    sys.install(dest, &bin)?;
    Ok(format!("{sha}  {asset}"))
}

/// Runs the plan's steps in order; returns `asset sha256` lines for the
/// release channel.
async fn apply(sys: &dyn Sys, plan: &Plan) -> Result<Vec<String>> {
    let mut hashes = Vec::new();
    for step in &plan.steps {
        match step {
            Step::Run(argv) => {
                let ran = sys.run(argv, INSTALL).await?;
                if !ran.ok() {
                    bail!("{} failed: {}", step_text(step), ran.last_line());
                }
            }
            Step::Fetch {
                tool,
                base,
                asset,
                dest,
            } => {
                hashes.push(install_asset(sys, tool.bin(), base, asset, dest).await?);
            }
        }
    }
    Ok(hashes)
}

/// belai's preflight when it trusts no project and got no `--dir`.
const NO_DIRS: &str = "no directory to offer";

#[allow(clippy::too_many_arguments)]
async fn start_rc(
    core: &Core,
    sys: &dyn Sys,
    env: &Env,
    minter: &dyn JoinMinter,
    trigger: Trigger,
    belai: &Path,
    opts: &RcOptions,
    st: &Mutex<BootstrapStatus>,
) {
    let b = s(belai);
    let mut args = opts.args();
    let rc_cmd = |args: &[String]| {
        std::iter::once(format!("{} rc --detach", s_path(belai)))
            .chain(args.iter().map(|a| launch::sh_quote(a)))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let here = profile_here(core, sys, env).await;
    let rejoin = matches!(here, Profile::Revoked { .. });
    set(st, |s| s.place(&here));
    let mut label = "belai on this machine (bootstrap)".to_string();
    if let Profile::Revoked { node_id } = &here
        && let Ok(Some(n)) = core.store().node(node_id).await
    {
        label = n.name;
    }
    let mut connected = None;
    match here {
        Profile::Ours { .. } => {}
        // Revoking it was the owner's decision, and so is taking it back.
        Profile::Revoked { .. } if trigger == Trigger::Startup => {
            set(st, |s| {
                s.phase = Phase::Idle;
                s.message = REVOKED.into();
            });
            return;
        }
        Profile::Other { server_name } => {
            fail(
                st,
                format!(
                    "belai on this machine is joined to another Keleustes ({server_name}); Keleustes leaves it alone"
                ),
                vec![format!("{} connect leave", s_path(belai))],
            );
            return;
        }
        Profile::None | Profile::Revoked { .. } => {
            set(st, |s| {
                s.phase = Phase::Connecting;
                s.message = "Joining belai on this machine…".into();
            });
            // A revoked belai comes back as the node it was, if that node
            // is still on record.
            let minted = match &here {
                Profile::Revoked { node_id }
                    if core.store().node(node_id).await.ok().flatten().is_some() =>
                {
                    minter.mint_rejoin(&label, "node", node_id).await
                }
                _ => minter.mint_join(&label).await,
            };
            let (token_id, token) = match minted {
                Ok(t) => t,
                Err(e) => {
                    fail(
                        st,
                        format!("cannot mint a join token: {e:#}"),
                        vec![
                            "keleustes token new".into(),
                            format!("{} connect <token>", s_path(belai)),
                        ],
                    );
                    return;
                }
            };
            let ran = sys
                .run(&[b.clone(), "connect".into(), token], QUICK)
                .await
                .unwrap_or_default();
            let now = profile_here(core, sys, env).await;
            let joined = ran.ok() && matches!(now, Profile::Ours { .. });
            audit(
                core,
                trigger,
                "belai.rc_autostart",
                format!(
                    "belai.rc_autostart joined this machine: {}",
                    if joined { "ok" } else { "failed" }
                ),
                json!({ "step": "connect", "token_id": token_id, "rejoin": rejoin,
                        "outcome": if joined { "ok" } else { "failed" },
                        "error": (!joined).then(|| ran.last_line()) }),
            )
            .await;
            if !joined {
                fail(
                    st,
                    format!("belai connect failed: {}", ran.last_line()),
                    vec![
                        "keleustes token new".into(),
                        format!("{} connect <token>", s_path(belai)),
                    ],
                );
                return;
            }
            set(st, |s| s.place(&now));
            connected = Some(token_id);
        }
    }
    let status = sys
        .run(&[b.clone(), "rc".into(), "--status".into()], QUICK)
        .await
        .unwrap_or_default();
    // A live rc gave its link up for good when the node was revoked.
    if status.ok() && trigger != Trigger::Launch && !rejoin {
        set(st, |s| {
            s.phase = Phase::Done;
            s.message = "belai rc is running".into();
            s.manual.clear();
            s.rc_running = true;
        });
        return;
    }
    set(st, |s| {
        s.phase = Phase::StartingRc;
        s.message = "Starting belai rc…".into();
        s.rc_running = status.ok();
    });
    if status.ok() {
        let ran = sys
            .run(&[b.clone(), "rc".into(), "--stop".into()], QUICK)
            .await
            .unwrap_or_default();
        if !ran.ok() {
            fail(
                st,
                format!("belai rc did not stop: {}", ran.last_line()),
                vec![format!("{} rc --stop", s_path(belai)), rc_cmd(&args)],
            );
            return;
        }
        set(st, |s| s.rc_running = false);
    }
    let detach = async |args: &[String]| {
        let mut argv = vec![b.clone(), "rc".into(), "--detach".into()];
        argv.extend(args.iter().cloned());
        sys.run(&argv, QUICK).await.unwrap_or_else(|e| Ran {
            code: None,
            out: format!("{e:#}"),
        })
    };
    let mut ran = detach(&args).await;
    // A host where belai trusts no project yet: give it an empty folder of its
    // own. belai trusts it from then on, so this happens once.
    let mut made = None;
    if !ran.ok()
        && opts.dirs.is_empty()
        && ran.out.contains(NO_DIRS)
        && let Some(home) = &env.home
    {
        let dir = home.join(launch::WORKSPACE.trim_start_matches("~/"));
        match sys.make_dir(&dir) {
            Ok(()) => {
                args.extend(["--dir".into(), s(&dir)]);
                ran = detach(&args).await;
                made = Some(dir);
            }
            Err(e) => ran.out = format!("cannot make {}: {e:#}", dir.display()),
        }
    }
    let ok = ran.ok();
    audit(
        core,
        trigger,
        "belai.rc_autostart",
        format!(
            "belai.rc_autostart started belai rc: {}",
            if ok { "ok" } else { "failed" }
        ),
        json!({ "step": "rc", "args": args, "restarted": status.ok(), "outcome": if ok { "ok" } else { "failed" },
                "joined": connected, "error": (!ok).then(|| ran.last_line()) }),
    )
    .await;
    if ok {
        set(st, |s| {
            s.phase = Phase::Done;
            s.message = "belai rc started".into();
            s.manual.clear();
            s.rc_running = true;
            s.notes.extend(made.map(|d| {
                format!(
                    "belai had no project to offer here, so it has {}",
                    d.display()
                )
            }));
        });
    } else {
        fail(
            st,
            format!("belai rc did not start: {}", ran.last_line()),
            vec![rc_cmd(&args)],
        );
    }
}

// ---- The real machine ---------------------------------------------------------

/// [`Sys`] on this machine. Command output is appended to
/// `<data>/belai-bootstrap.log`.
pub struct RealSys {
    log: PathBuf,
}

impl RealSys {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            log: data_dir.join("belai-bootstrap.log"),
        }
    }
}

/// An argv for the log: a join token is a secret.
fn redact(argv: &[String]) -> String {
    argv.iter()
        .map(|a| {
            if a.starts_with("kls1.") {
                "kls1.…".to_string()
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn run_blocking(argv: &[String], timeout: Duration, log: &Path) -> Result<Ran> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let (prog, args) = argv.split_first().ok_or_else(|| anyhow!("empty command"))?;
    let out_path = log.with_file_name(format!(".belai-bootstrap-{}.out", uuid::Uuid::now_v7()));
    if let Some(d) = log.parent() {
        std::fs::create_dir_all(d)?;
    }
    let out = std::fs::OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&out_path)?;
    let mut child = std::process::Command::new(prog)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out.try_clone()?)
        .spawn()
        .with_context(|| format!("run {prog}"));
    let deadline = std::time::Instant::now() + timeout;
    let code = match child.as_mut() {
        Err(_) => None,
        Ok(c) => loop {
            if let Some(st) = c.try_wait()? {
                break st.code();
            }
            if std::time::Instant::now() >= deadline {
                let _ = c.kill();
                let _ = c.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(100));
        },
    };
    let mut text = String::new();
    let mut f = out;
    f.seek(SeekFrom::Start(0))?;
    f.take(64 * 1024).read_to_string(&mut text).ok();
    let _ = std::fs::remove_file(&out_path);
    if let Ok(mut l) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
    {
        let _ = writeln!(
            l,
            "[{}] $ {}\n{}[exit {}]",
            now_ms(),
            redact(argv),
            text,
            code.map(|c| c.to_string()).unwrap_or_else(|| "none".into())
        );
    }
    child?;
    Ok(Ran { code, out: text })
}

fn executable(p: &Path) -> bool {
    kls_scan::which::executable(p)
}

fn dir_writable(d: &Path) -> bool {
    let probe = d.join(format!(".kls-write-{}", uuid::Uuid::now_v7()));
    match std::fs::File::create(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// `~/.vulnesis/belai`, or `~/.vulnetix/belai` where a belai from before the
/// rename (v0.3.0) has not moved it.
fn belai_dir(home: &Path) -> PathBuf {
    let old = home.join(".vulnetix").join("belai");
    let new = home.join(".vulnesis").join("belai");
    if old.is_dir() && !new.is_dir() {
        old
    } else {
        new
    }
}

#[async_trait]
impl Sys for RealSys {
    fn make_dir(&self, p: &Path) -> Result<()> {
        Ok(std::fs::create_dir_all(p)?)
    }
    fn env(&self) -> Env {
        let exe = kls_update::own_exe();
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty());
        let belai_home = std::env::var_os("BELAI_HOME")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .or_else(|| home.as_deref().map(belai_dir));
        Env {
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            exe_dir_writable: exe
                .as_deref()
                .and_then(Path::parent)
                .is_some_and(dir_writable),
            exe,
            local_app_data: std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
            home,
            belai_home,
            ..Default::default()
        }
    }

    fn which(&self, bin: &str) -> Option<PathBuf> {
        kls_scan::which(bin)
    }

    fn is_file(&self, p: &Path) -> bool {
        executable(p)
    }

    fn read(&self, p: &Path) -> Option<String> {
        let m = std::fs::metadata(p).ok()?;
        if !m.is_file() || m.len() > 1024 * 1024 {
            return None;
        }
        std::fs::read_to_string(p).ok()
    }

    async fn run(&self, argv: &[String], timeout: Duration) -> Result<Ran> {
        let (argv, log) = (argv.to_vec(), self.log.clone());
        tokio::task::spawn_blocking(move || run_blocking(&argv, timeout, &log)).await?
    }

    async fn fetch(&self, url: &str, max: usize) -> Result<Option<Vec<u8>>> {
        let client = reqwest::Client::builder()
            .https_only(true)
            .connect_timeout(Duration::from_secs(30))
            .timeout(INSTALL)
            .user_agent(concat!("keleustes/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| anyhow!("http client: {e}"))?;
        let mut resp = client
            .get(url)
            .send()
            .await
            .with_context(|| format!("GET {url}"))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            bail!("GET {url}: {}", resp.status());
        }
        if resp.content_length().is_some_and(|n| n as usize > max) {
            bail!("GET {url}: larger than {max} bytes");
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.with_context(|| format!("GET {url}"))? {
            if body.len() + chunk.len() > max {
                bail!("GET {url}: larger than {max} bytes");
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Some(body))
    }

    fn install(&self, dest: &Path, bytes: &[u8]) -> Result<()> {
        use std::io::Write;
        let dir = dest
            .parent()
            .ok_or_else(|| anyhow!("{} has no directory", dest.display()))?;
        std::fs::create_dir_all(dir)?;
        let name = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let tmp = dir.join(format!(".{name}.tmp-{}", uuid::Uuid::now_v7()));
        let write = || -> Result<()> {
            let mut f = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                f.set_permissions(std::fs::Permissions::from_mode(0o755))?;
            }
            drop(f);
            std::fs::rename(&tmp, dest)?;
            Ok(())
        };
        let r = write();
        if r.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        r.with_context(|| format!("install {}", dest.display()))
    }
}

#[cfg(test)]
mod tests;
