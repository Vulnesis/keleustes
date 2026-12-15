//! Runs and watches model servers. A port of belai's `localinfer.Launch`,
//! `tryLaunch`, `serverReady` and `makeStop` and of `decisionserver`'s
//! supervisor: the argv comes only from a validated
//! [`kls_llm_presets::LaunchPlan`], the child gets the scrubbed environment
//! and its own process group, readiness is `/health` (503 means still
//! loading) then the models route, a busy port is retried on a fresh one,
//! stop is TERM then KILL, and a crash restarts with backoff until too many
//! crashes in a window mark it `crashed` with the log's class.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use kls_llm_presets::profile::PlanContext;
use kls_llm_presets::{
    BwrapSpec, LaunchPlan, LaunchProfile, ModelSource, Runner, Runtime, SandboxMode,
};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{Notify, Semaphore, watch};

use crate::audit::{Chain, Fact};
use crate::logs::{LogHub, classify, level_of};

/// Crashes within [`CRASH_WINDOW`] before a server is left `crashed`.
const MAX_CRASHES: usize = 5;
const CRASH_WINDOW: Duration = Duration::from_secs(600);
/// Longest a stop waits for a server to be gone: vLLM's grace period, then
/// the container engine's own stop and remove. The service definitions
/// (`service.rs`) allow the broker a little more than this.
const STOP_WITHIN: Duration = Duration::from_secs(150);
/// Output kept for classifying a failure.
const TAIL_BYTES: usize = 64 * 1024;

/// belai's `proc.ScrubbedEnv`: the parent's environment without provider
/// keys, tokens, secrets or belai's and Keleustes's own variables.
pub fn scrubbed_env() -> Vec<(String, String)> {
    scrub(std::env::vars())
}

pub fn scrub(vars: impl Iterator<Item = (String, String)>) -> Vec<(String, String)> {
    vars.filter(|(k, _)| {
        let u = k.to_ascii_uppercase();
        let sensitive = [
            "OPENAI_",
            "ANTHROPIC_",
            "CLOUDFLARE_",
            "BELAI_",
            "KELEUSTES_",
            "KLS_",
            "HF_",
            "HUGGING_FACE_",
            "AWS_",
            "CF_",
            "GITHUB_",
            "GH_",
            "AZURE_",
            "GOOGLE_",
            "GCP_",
            "VAULT_",
            "CLAUDE_",
        ]
        .iter()
        .any(|p| u.starts_with(p))
            || [
                "_API_KEY",
                "_TOKEN",
                "_SECRET",
                "_PASSWORD",
                "_KEY",
                "_CREDENTIALS",
            ]
            .iter()
            .any(|s| u.ends_with(s));
        // Agent sockets would let the server sign or decrypt as the user.
        !sensitive
            && !matches!(
                u.as_str(),
                "LD_PRELOAD"
                    | "LD_AUDIT"
                    | "PYTHONSTARTUP"
                    | "BASH_ENV"
                    | "SSH_AUTH_SOCK"
                    | "SSH_AGENT_PID"
                    | "GPG_AGENT_INFO"
                    | "DBUS_SESSION_BUS_ADDRESS"
                    | "NETRC"
            )
    })
    .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Stopped,
    Starting,
    Loading,
    Ready,
    Degraded,
    Crashed,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Stopped => "stopped",
            State::Starting => "starting",
            State::Loading => "loading",
            State::Ready => "ready",
            State::Degraded => "degraded",
            State::Crashed => "crashed",
        }
    }
}

/// What Keleustes asks the broker to serve.
#[derive(Clone, Debug)]
pub struct ServerSpec {
    pub provider_id: String,
    pub profile: LaunchProfile,
    /// False: attach to a server already running at `attach_url`.
    pub managed: bool,
    pub attach_url: Option<String>,
    /// SHA-256 (hex) of each client key the proxy accepts for this model.
    pub key_hashes: Vec<String>,
    /// A granted Hugging Face token, held for this start only.
    pub hf_token: Option<String>,
}

/// Live request figures for one server.
#[derive(Default)]
pub struct Stats {
    pub in_flight: AtomicU32,
    pub queued: AtomicU32,
    pub requests: AtomicU64,
    pub errors: AtomicU64,
    ttft: Mutex<VecDeque<u32>>,
    tokens: Mutex<VecDeque<(Instant, u64)>>,
    /// When a request last arrived or ended, or the server started.
    last_active: Mutex<Option<Instant>>,
}

impl Stats {
    /// Notes activity now: a request arriving or ending, or a start.
    pub fn touch(&self) {
        *self.last_active.lock().unwrap() = Some(Instant::now());
    }

    /// How long nothing has been in flight or queued; 0 while something is.
    pub fn idle(&self) -> Duration {
        if self.in_flight.load(Ordering::Relaxed) + self.queued.load(Ordering::Relaxed) > 0 {
            return Duration::ZERO;
        }
        self.last_active
            .lock()
            .unwrap()
            .map(|t| t.elapsed())
            .unwrap_or_default()
    }

    pub fn record(&self, ttft_ms: Option<u32>, completion_tokens: u64, ok: bool) {
        self.requests.fetch_add(1, Ordering::Relaxed);
        if !ok {
            self.errors.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(t) = ttft_ms {
            let mut q = self.ttft.lock().unwrap();
            q.push_back(t);
            if q.len() > 128 {
                q.pop_front();
            }
        }
        if completion_tokens > 0 {
            self.tokens
                .lock()
                .unwrap()
                .push_back((Instant::now(), completion_tokens));
        }
    }

    pub fn ttft_p50(&self) -> u32 {
        let mut v: Vec<u32> = self.ttft.lock().unwrap().iter().copied().collect();
        if v.is_empty() {
            return 0;
        }
        v.sort_unstable();
        v[v.len() / 2]
    }

    /// Completion tokens per second over the last minute.
    pub fn tok_s(&self) -> f32 {
        let mut q = self.tokens.lock().unwrap();
        let cut = Instant::now() - Duration::from_secs(60);
        while q.front().is_some_and(|(t, _)| *t < cut) {
            q.pop_front();
        }
        q.iter().map(|(_, n)| *n).sum::<u64>() as f32 / 60.0
    }
}

/// One server's shared state.
pub struct Server {
    pub provider_id: String,
    pub profile_id: String,
    pub runtime: Runtime,
    pub served_model_name: String,
    pub key_hashes: Mutex<Vec<String>>,
    pub stats: Stats,
    pub permits: Arc<Semaphore>,
    pub sandboxed: bool,
    /// Set when the server is being unloaded: new requests are turned away
    /// while those in flight finish.
    pub closing: AtomicBool,
    inner: Mutex<Inner>,
    stop: watch::Sender<bool>,
    /// True once the run loop has ended: the process is reaped and its
    /// memory is free. `State::Crashed` alone does not say that.
    ended: watch::Sender<bool>,
    changed: Arc<Notify>,
}

#[derive(Clone, Default)]
struct Inner {
    state: Option<State>,
    pid: u32,
    port: u16,
    upstream: String,
    /// The key the broker gave the server (LiteLLM's master key), sent on
    /// every upstream request. Never in a snapshot, a log or a fact.
    upstream_key: String,
    max_model_len: u64,
    last_error_class: String,
    load_pct: u32,
}

/// A copy of a server's state for the status frame.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Snapshot {
    pub provider_id: String,
    pub profile_id: String,
    pub runtime: String,
    pub state: State,
    pub pid: u32,
    pub port: u16,
    pub served_model_name: String,
    pub max_model_len: u64,
    pub in_flight: u32,
    pub queued: u32,
    pub tok_s: f32,
    pub ttft_p50_ms: u32,
    pub last_error_class: String,
    pub sandboxed: bool,
    pub requests: u64,
    pub errors: u64,
    pub load_pct: u32,
    pub idle_ms: u64,
}

impl Server {
    fn set(&self, f: impl FnOnce(&mut Inner)) {
        f(&mut self.inner.lock().unwrap());
        self.changed.notify_one();
    }

    pub fn state(&self) -> State {
        self.inner.lock().unwrap().state.unwrap_or(State::Stopped)
    }

    /// The upstream root (`http://127.0.0.1:port`), once launched.
    pub fn upstream(&self) -> String {
        self.inner.lock().unwrap().upstream.clone()
    }

    /// The key to send upstream, empty when the server takes none.
    pub fn upstream_key(&self) -> String {
        self.inner.lock().unwrap().upstream_key.clone()
    }

    pub fn snapshot(&self) -> Snapshot {
        let i = self.inner.lock().unwrap().clone();
        Snapshot {
            provider_id: self.provider_id.clone(),
            profile_id: self.profile_id.clone(),
            runtime: self.runtime.id().into(),
            state: i.state.unwrap_or(State::Stopped),
            pid: i.pid,
            port: i.port,
            served_model_name: self.served_model_name.clone(),
            max_model_len: i.max_model_len,
            in_flight: self.stats.in_flight.load(Ordering::Relaxed),
            queued: self.stats.queued.load(Ordering::Relaxed),
            tok_s: self.stats.tok_s(),
            ttft_p50_ms: self.stats.ttft_p50(),
            last_error_class: i.last_error_class,
            sandboxed: self.sandboxed,
            requests: self.stats.requests.load(Ordering::Relaxed),
            errors: self.stats.errors.load(Ordering::Relaxed),
            load_pct: i.load_pct,
            idle_ms: self.stats.idle().as_millis() as u64,
        }
    }

    /// Whether `key_sha256` may use this server.
    pub fn accepts(&self, key_sha256: &str) -> bool {
        let keys = self.key_hashes.lock().unwrap();
        keys.iter()
            .any(|k| constant_eq(k.as_bytes(), key_sha256.as_bytes()))
    }
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Directories the supervisor gives a server.
#[derive(Clone, Debug)]
pub struct Dirs {
    /// Downloaded models (read-only inside the sandbox).
    pub models: PathBuf,
    /// Hugging Face and llama.cpp caches (writable).
    pub cache: PathBuf,
    /// Scratch space (writable).
    pub scratch: PathBuf,
    /// The broker's own state (hidden inside the sandbox).
    pub state: PathBuf,
}

pub struct Supervisor {
    servers: Mutex<HashMap<String, Arc<Server>>>,
    /// Set (under the `servers` lock) when the broker is going away, so a
    /// start that races the stop cannot leave a server behind.
    closed: AtomicBool,
    /// Set while the broker waits to relaunch: new requests are turned away.
    pub draining: AtomicBool,
    logs: LogHub,
    audit: Arc<Chain>,
    dirs: Dirs,
    bwrap: Option<String>,
    devices: kls_llm_presets::GpuDevices,
    pub changed: Arc<Notify>,
}

/// A free loopback port (belai's `localinfer.FreePort`).
pub fn free_port() -> Result<u16> {
    let l = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(l.local_addr()?.port())
}

impl Supervisor {
    pub fn new(
        logs: LogHub,
        audit: Arc<Chain>,
        dirs: Dirs,
        bwrap: Option<String>,
        devices: kls_llm_presets::GpuDevices,
    ) -> Arc<Self> {
        for d in [&dirs.models, &dirs.cache, &dirs.scratch] {
            let _ = std::fs::create_dir_all(d);
        }
        Arc::new(Supervisor {
            servers: Mutex::default(),
            closed: AtomicBool::new(false),
            draining: AtomicBool::new(false),
            logs,
            audit,
            dirs,
            bwrap,
            devices,
            changed: Arc::new(Notify::new()),
        })
    }

    pub fn sandbox_available(&self) -> bool {
        self.bwrap.is_some()
    }

    /// The sandbox spec for a server: models read-only, caches writable,
    /// secrets and the broker's state hidden.
    pub fn bwrap_spec(&self) -> Option<BwrapSpec> {
        let bwrap = self.bwrap.clone()?;
        let home = std::env::var("HOME").unwrap_or_default();
        let mut hidden: Vec<String> = [
            ".ssh",
            ".gnupg",
            ".aws",
            ".kube",
            ".docker",
            ".netrc",
            ".vulnesis",
            ".vulnetix",
            ".config/gh",
            ".local/share/keleustes",
            ".config/keleustes",
            ".password-store",
        ]
        .iter()
        .filter(|_| !home.is_empty())
        .map(|p| format!("{home}/{p}"))
        .collect();
        hidden.push(self.dirs.state.display().to_string());
        Some(BwrapSpec {
            bwrap,
            read_only: vec![self.dirs.models.display().to_string()],
            writable: vec![
                self.dirs.cache.display().to_string(),
                self.dirs.scratch.display().to_string(),
            ],
            hidden,
            gpu: self.devices.clone(),
            chdir: Some(self.dirs.scratch.display().to_string()),
        })
    }

    /// The plan a profile would run, for a dry run's preview.
    /// The profile as it will run: a Hugging Face model this broker has
    /// already pulled runs from that copy (`download::localize`).
    pub fn effective(&self, p: &LaunchProfile) -> LaunchProfile {
        crate::download::localize(self.models_dir(), p).unwrap_or_else(|| p.clone())
    }

    pub fn plan_for(&self, p: &LaunchProfile, port: u16) -> Result<LaunchPlan> {
        let p = &self.effective(p);
        let sandbox = if p.sandbox == SandboxMode::Bwrap {
            self.bwrap_spec().map(|s| with_local_model(s, p))
        } else {
            None
        };
        p.plan(&PlanContext {
            host: "127.0.0.1".into(),
            port,
            sandbox,
            hf_cache: Some(self.dirs.cache.join("huggingface").display().to_string()),
        })
    }

    pub fn get(&self, provider_id: &str) -> Option<Arc<Server>> {
        self.servers.lock().unwrap().get(provider_id).cloned()
    }

    /// The ready (or degraded) server serving `model`.
    pub fn route(&self, model: &str) -> Option<Arc<Server>> {
        self.servers
            .lock()
            .unwrap()
            .values()
            .find(|s| {
                s.served_model_name == model
                    && !*s.stop.borrow()
                    && matches!(s.state(), State::Ready | State::Degraded)
            })
            .cloned()
    }

    pub fn all(&self) -> Vec<Arc<Server>> {
        let mut v: Vec<_> = self.servers.lock().unwrap().values().cloned().collect();
        v.sort_by(|a, b| a.provider_id.cmp(&b.provider_id));
        v
    }

    pub fn snapshots(&self) -> Vec<Snapshot> {
        self.all().iter().map(|s| s.snapshot()).collect()
    }

    /// Replaces the keys a provider's server accepts.
    pub fn set_keys(&self, provider_id: &str, keys: Vec<String>) -> bool {
        match self.get(provider_id) {
            Some(s) => {
                *s.key_hashes.lock().unwrap() = keys;
                true
            }
            None => false,
        }
    }

    /// Starts (or restarts) a provider's server. Returns once the child is
    /// launched; readiness is tracked in the background.
    pub async fn start(self: &Arc<Self>, spec: ServerSpec) -> Result<Arc<Server>> {
        spec.profile.validate().context("launch profile")?;
        if spec.profile.sandbox == SandboxMode::Bwrap && self.bwrap.is_none() {
            bail!(
                "the profile asks for the bubblewrap sandbox and bwrap is not available on this host"
            );
        }
        // Two copies of a model must never be in memory at once.
        if self.stop(&spec.provider_id).await == Some(false) {
            bail!("the server already running for this provider did not stop");
        }
        let p = &spec.profile;
        let concurrency = p
            .values
            .get(p.runtime.preset().concurrency_field.unwrap_or(""))
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(32)
            .clamp(1, 4096);
        let (stop_tx, stop_rx) = watch::channel(false);
        let server = Arc::new(Server {
            provider_id: spec.provider_id.clone(),
            profile_id: p.id.clone(),
            runtime: p.runtime,
            served_model_name: p.served_model_name.clone(),
            key_hashes: Mutex::new(spec.key_hashes.clone()),
            stats: Stats::default(),
            permits: Arc::new(Semaphore::new(concurrency)),
            sandboxed: p.sandbox == SandboxMode::Bwrap,
            closing: AtomicBool::new(false),
            inner: Mutex::new(Inner {
                state: Some(State::Starting),
                ..Default::default()
            }),
            stop: stop_tx,
            ended: watch::channel(false).0,
            changed: self.changed.clone(),
        });
        server.stats.touch();
        {
            let mut servers = self.servers.lock().unwrap();
            if self.closed.load(Ordering::Relaxed) {
                bail!("the broker is stopping");
            }
            servers.insert(spec.provider_id.clone(), server.clone());
        }
        let me = self.clone();
        let s2 = server.clone();
        tokio::spawn(async move {
            me.run(s2.clone(), spec, stop_rx).await;
            s2.ended.send_replace(true);
        });
        self.changed.notify_one();
        Ok(server)
    }

    /// Unloads a provider's server: new requests are turned away at once,
    /// those in flight or queued get up to `drain` to finish, then it stops
    /// as [`Self::stop`] does.
    pub async fn unload(&self, provider_id: &str, drain: Duration) -> Option<bool> {
        let s = self.get(provider_id)?;
        s.closing.store(true, Ordering::SeqCst);
        self.changed.notify_one();
        let until = Instant::now() + drain;
        while Instant::now() < until
            && s.stats.in_flight.load(Ordering::SeqCst) + s.stats.queued.load(Ordering::SeqCst) > 0
        {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        self.stop(provider_id).await
    }

    /// Stops a provider's server, waits until its process is gone (so the
    /// model is out of memory) and forgets it. None: there was no server.
    /// `Some(false)`: it was still there after [`STOP_WITHIN`], and stays
    /// listed so it can be seen and stopped again.
    pub async fn stop(&self, provider_id: &str) -> Option<bool> {
        let s = self.get(provider_id)?;
        s.stop.send_replace(true);
        let mut ended = s.ended.subscribe();
        let gone = tokio::time::timeout(STOP_WITHIN, ended.wait_for(|e| *e))
            .await
            .is_ok();
        if gone {
            let mut servers = self.servers.lock().unwrap();
            if servers
                .get(provider_id)
                .is_some_and(|cur| Arc::ptr_eq(cur, &s))
            {
                servers.remove(provider_id);
            }
        } else {
            self.logs
                .push(&Self::src(provider_id), "error", "did not stop in time");
        }
        self.changed.notify_one();
        Some(gone)
    }

    /// Stops every server at once and refuses new ones: the broker is going
    /// away. Returns the providers stopped and the ones still running.
    pub async fn close(&self) -> (Vec<String>, Vec<String>) {
        let ids: Vec<String> = {
            let servers = self.servers.lock().unwrap();
            self.closed.store(true, Ordering::Relaxed);
            servers.keys().cloned().collect()
        };
        let done = futures::future::join_all(ids.iter().map(|id| self.stop(id))).await;
        let (mut stopped, mut left) = (Vec::new(), Vec::new());
        for (id, r) in ids.into_iter().zip(done) {
            if r == Some(false) {
                left.push(id);
            } else {
                stopped.push(id);
            }
        }
        (stopped, left)
    }

    fn src(provider_id: &str) -> String {
        format!("server:{provider_id}")
    }

    fn record(&self, f: Fact) {
        if let Err(e) = self.audit.record(f) {
            tracing::warn!("audit: {e:#}");
        }
    }

    async fn run(
        self: Arc<Self>,
        server: Arc<Server>,
        spec: ServerSpec,
        mut stop: watch::Receiver<bool>,
    ) {
        let src = Self::src(&spec.provider_id);
        if !spec.managed {
            self.attach(&server, &spec, &mut stop).await;
            return;
        }
        let mut crashes: VecDeque<Instant> = VecDeque::new();
        let mut backoff = Duration::from_secs(2);
        let mut port_tries = 0;
        let mut port = match free_port() {
            Ok(p) => p,
            Err(e) => {
                self.logs.push(&src, "error", &format!("no free port: {e}"));
                server.set(|i| i.state = Some(State::Crashed));
                return;
            }
        };
        loop {
            if *stop.borrow() {
                break;
            }
            let outcome = self.launch_once(&server, &spec, port, &mut stop).await;
            match outcome {
                Outcome::Stopped => break,
                Outcome::Failed {
                    class,
                    ready_before,
                } => {
                    if class == "port" && port_tries < 3 {
                        port_tries += 1;
                        if let Ok(p) = free_port() {
                            port = p;
                        }
                        continue;
                    }
                    crashes.push_back(Instant::now());
                    while crashes.front().is_some_and(|t| t.elapsed() > CRASH_WINDOW) {
                        crashes.pop_front();
                    }
                    self.record(
                        Fact::new("broker.server_crashed")
                            .with("provider", &spec.provider_id)
                            .with("runtime", spec.profile.runtime.id())
                            .with("class", class),
                    );
                    server.set(|i| {
                        i.last_error_class = class.into();
                        i.state = Some(State::Crashed);
                        i.pid = 0;
                    });
                    // A config problem (unknown architecture, corrupt file, no
                    // GPU) will not fix itself: stop at once.
                    let fatal = matches!(class, "upgrade" | "corrupt") && !ready_before;
                    if fatal || crashes.len() >= MAX_CRASHES {
                        self.logs.push(
                            &src,
                            "error",
                            &format!("giving up after {} crash(es): {class}", crashes.len()),
                        );
                        cleanup_container(&spec.profile).await;
                        release_lmstudio(&spec.profile).await;
                        return;
                    }
                    if ready_before {
                        backoff = Duration::from_secs(2);
                    }
                    self.logs.push(
                        &src,
                        "warn",
                        &format!("restarting in {}s ({class})", backoff.as_secs()),
                    );
                    tokio::select! {
                        _ = tokio::time::sleep(backoff) => {}
                        _ = stop.changed() => break,
                    }
                    backoff = (backoff * 2).min(Duration::from_secs(60));
                }
            }
        }
        release_lmstudio(&spec.profile).await;
        server.set(|i| {
            i.state = Some(State::Stopped);
            i.pid = 0;
        });
        self.record(Fact::new("broker.server_stopped").with("provider", &spec.provider_id));
    }

    async fn attach(
        &self,
        server: &Arc<Server>,
        spec: &ServerSpec,
        stop: &mut watch::Receiver<bool>,
    ) {
        let url = spec.attach_url.clone().unwrap_or_default();
        let root = url
            .trim_end_matches('/')
            .trim_end_matches("/v1")
            .to_string();
        let health = spec.profile.runtime.preset().models_path;
        server.set(|i| i.upstream = root.clone());
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let mut fails = 0;
        loop {
            let ok = client
                .get(format!("{root}{health}"))
                .timeout(Duration::from_secs(5))
                .send()
                .await
                .map(|r| r.status().is_success())
                .unwrap_or(false);
            fails = if ok { 0 } else { fails + 1 };
            let st = if ok {
                State::Ready
            } else if fails < 3 {
                State::Degraded
            } else {
                State::Crashed
            };
            if server.state() != st {
                server.set(|i| i.state = Some(st));
                if st == State::Ready {
                    self.record(
                        Fact::new("broker.server_ready")
                            .with("provider", &spec.provider_id)
                            .with("mode", "attach"),
                    );
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(10)) => {}
                _ = stop.changed() => break,
            }
        }
        server.set(|i| i.state = Some(State::Stopped));
    }

    fn child_env(&self, spec: &ServerSpec, plan: &LaunchPlan) -> Vec<(String, String)> {
        let mut env: BTreeMap<String, String> = scrubbed_env().into_iter().collect();
        let hf = self.dirs.cache.join("huggingface");
        env.insert("HF_HOME".into(), hf.display().to_string());
        env.insert(
            "LLAMA_CACHE".into(),
            self.dirs.cache.join("llama.cpp").display().to_string(),
        );
        env.insert(
            "VLLM_CACHE_ROOT".into(),
            self.dirs.cache.join("vllm").display().to_string(),
        );
        env.insert(
            "XDG_CACHE_HOME".into(),
            self.dirs.cache.display().to_string(),
        );
        env.insert("TMPDIR".into(), self.dirs.scratch.display().to_string());
        env.insert("VLLM_NO_USAGE_STATS".into(), "1".into());
        env.insert("DO_NOT_TRACK".into(), "1".into());
        if matches!(
            self.effective(&spec.profile).model,
            ModelSource::Local { .. }
        ) {
            env.insert("HF_HUB_OFFLINE".into(), "1".into());
        } else if let Some(t) = &spec.hf_token {
            env.insert("HF_TOKEN".into(), t.clone());
        }
        for (k, v) in &plan.env {
            env.insert(k.clone(), v.clone());
        }
        env.into_iter().collect()
    }

    async fn launch_once(
        &self,
        server: &Arc<Server>,
        spec: &ServerSpec,
        port: u16,
        stop: &mut watch::Receiver<bool>,
    ) -> Outcome {
        let src = Self::src(&spec.provider_id);
        let plan = match self.plan_for(&spec.profile, port) {
            Ok(p) => p,
            Err(e) => {
                self.logs
                    .push(&src, "error", &format!("launch plan: {e:#}"));
                return Outcome::Failed {
                    class: "exit",
                    ready_before: false,
                };
            }
        };
        let mut env = self.child_env(spec, &plan);
        // LiteLLM refuses to start without a master key. The broker makes one
        // per launch (or keeps the profile's), sends it upstream itself and
        // conceals it in the log; clients still use their own broker keys.
        let upstream_key = if spec.profile.runtime == Runtime::Litellm {
            match env.iter().find(|(k, _)| k == "LITELLM_MASTER_KEY") {
                Some((_, v)) => v.clone(),
                None => {
                    use rand::RngCore;
                    let mut b = [0u8; 24];
                    rand::rng().fill_bytes(&mut b);
                    let k = format!("sk-kls-{}", hex::encode(b));
                    env.push(("LITELLM_MASTER_KEY".into(), k.clone()));
                    k
                }
            }
        } else {
            String::new()
        };
        self.logs.redact(&upstream_key);
        if let Some(pre) = &plan.preload {
            let mut pre = pre.clone();
            if spec.profile.runtime == Runtime::Lmstudio && pre.len() > 2 {
                // `lms ls` names a model by its key, but `lms load` matches
                // only paths, so a profile naming the key would never load.
                let mut ls = tokio::process::Command::new(&pre[0]);
                ls.args(["ls", "--json"])
                    .env_clear()
                    .envs(env.clone())
                    .kill_on_drop(true);
                if let Ok(Ok(o)) = tokio::time::timeout(Duration::from_secs(30), ls.output()).await
                    && o.status.success()
                    && let Some(path) = lmstudio_path(&o.stdout, &pre[2])
                {
                    pre[2] = path;
                }
            }
            let pre = &pre;
            self.logs.info(&src, &format!("preload: {}", pre.join(" ")));
            let mut cmd = tokio::process::Command::new(&pre[0]);
            cmd.args(&pre[1..])
                .env_clear()
                .envs(env.clone())
                .kill_on_drop(true);
            let out = tokio::select! {
                r = tokio::time::timeout(Duration::from_secs(600), cmd.output()) => r,
                // A stop does not wait for the model to finish loading.
                _ = stop.changed() => return Outcome::Stopped,
            };
            match out {
                Ok(Ok(o)) => {
                    for l in String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .chain(String::from_utf8_lossy(&o.stderr).lines())
                    {
                        self.logs.push(&src, level_of(l), l);
                    }
                    if !o.status.success() {
                        return Outcome::Failed {
                            class: "exit",
                            ready_before: false,
                        };
                    }
                }
                _ => {
                    return Outcome::Failed {
                        class: "exit",
                        ready_before: false,
                    };
                }
            }
        }
        if matches!(spec.profile.runner, Runner::Container { .. }) {
            // A container left by a crash or an unclean stop holds the name
            // and the restart would fail; the cache must exist to be mounted.
            cleanup_container(&spec.profile).await;
            let _ = std::fs::create_dir_all(self.dirs.cache.join("huggingface"));
        }
        self.logs
            .info(&src, &format!("starting: {}", redact_plan(&plan)));
        let mut cmd = tokio::process::Command::new(&plan.program);
        cmd.args(&plan.args)
            .env_clear()
            .envs(env)
            .current_dir(&self.dirs.scratch)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .process_group(0);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                self.logs
                    .push(&src, "error", &format!("spawn {}: {e}", plan.program));
                return Outcome::Failed {
                    class: "exit",
                    ready_before: false,
                };
            }
        };
        let pid = child.id().unwrap_or(0);
        let upstream = format!("http://127.0.0.1:{port}");
        server.set(|i| {
            i.pid = pid;
            i.port = port;
            i.upstream = upstream.clone();
            i.upstream_key = upstream_key.clone();
            i.state = Some(State::Loading);
            i.load_pct = 0;
        });
        self.record(
            Fact::new("broker.server_started")
                .with("provider", &spec.provider_id)
                .with("profile", &spec.profile.id)
                .with("runtime", spec.profile.runtime.id())
                .with("port", port)
                .with("sandbox", plan.sandboxed),
        );
        let tail = Arc::new(Mutex::new(String::new()));
        if let Some(o) = child.stdout.take() {
            tokio::spawn(pump(
                o,
                self.logs.clone(),
                src.clone(),
                tail.clone(),
                server.clone(),
            ));
        }
        if let Some(e) = child.stderr.take() {
            tokio::spawn(pump(
                e,
                self.logs.clone(),
                src.clone(),
                tail.clone(),
                server.clone(),
            ));
        }

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        // vLLM compiles graphs and llama-server may download the model first:
        // allow a long warm-up, but a dead child ends it at once.
        let mut deadline = Instant::now()
            + Duration::from_secs(if spec.profile.runtime.is_vllm() {
                1800
            } else {
                1200
            });
        let mut ready = false;
        let mut fails = 0;
        // ollama answers before it holds the model: it is ready only once the
        // tag is pulled, and the broker pulls a missing one itself.
        let ollama_tag = match (&spec.profile.runtime, &spec.profile.model) {
            (Runtime::Ollama, ModelSource::Named { id }) => Some(id.clone()),
            _ => None,
        };
        let mut pull: Option<tokio::task::JoinHandle<Result<()>>> = None;
        loop {
            tokio::select! {
                status = child.wait() => {
                    let class = classify(&tail.lock().unwrap());
                    let code = status.ok().and_then(|s| s.code()).unwrap_or(-1);
                    // `lms server start` and other launchers that detach exit 0
                    // once their daemon is up: keep watching the endpoint.
                    if code == 0 && spec.profile.runtime == Runtime::Lmstudio {
                        return self.watch_detached(server, spec, &upstream, &plan, stop).await;
                    }
                    // Workers that outlived it would hold the memory the
                    // restart needs.
                    kill_group(pid);
                    self.logs.push(&src, "error", &format!("exited with code {code} ({class})"));
                    return Outcome::Failed { class, ready_before: ready };
                }
                _ = stop.changed() => {
                    terminate(&mut child, pid, &self.effective(&spec.profile)).await;
                    return Outcome::Stopped;
                }
                _ = tokio::time::sleep(Duration::from_millis(if ready { 10_000 } else { 500 })) => {}
            }
            let mut ok = probe_ready(&client, &upstream, &plan, &upstream_key).await;
            if let (Some(tag), true, false) = (&ollama_tag, ok, ready)
                && !ollama_has(&client, &upstream, tag).await
            {
                ok = false;
                match pull.take() {
                    None => {
                        self.logs.info(&src, &format!("pulling {tag}"));
                        server.set(|i| i.state = Some(State::Loading));
                        let (c, u, t) = (client.clone(), upstream.clone(), tag.clone());
                        pull = Some(tokio::spawn(async move { ollama_pull(&c, &u, &t).await }));
                    }
                    Some(h) if h.is_finished() => {
                        let why = match h.await {
                            Ok(Ok(())) => None,
                            Ok(Err(e)) => Some(format!("{e:#}")),
                            Err(e) => Some(e.to_string()),
                        };
                        if let Some(why) = why {
                            self.logs
                                .push(&src, "error", &format!("could not pull {tag}: {why}"));
                            terminate(&mut child, pid, &self.effective(&spec.profile)).await;
                            return Outcome::Failed {
                                class: "model",
                                ready_before: false,
                            };
                        }
                    }
                    Some(h) => pull = Some(h),
                }
                // A pull can outlast the warm-up: wait for it, not the clock.
                deadline = Instant::now() + Duration::from_secs(1200);
            }
            if !ready {
                if ok {
                    ready = true;
                    let mml = max_model_len(&client, &upstream, &plan, &upstream_key).await;
                    server.set(|i| {
                        i.state = Some(State::Ready);
                        i.max_model_len = mml;
                        i.load_pct = 100;
                        i.last_error_class.clear();
                    });
                    self.logs
                        .info(&src, &format!("ready on {upstream} (context {mml})"));
                    self.record(
                        Fact::new("broker.server_ready")
                            .with("provider", &spec.provider_id)
                            .with("runtime", spec.profile.runtime.id())
                            .with("port", port),
                    );
                } else if Instant::now() > deadline {
                    self.logs
                        .push(&src, "error", "did not become ready in time");
                    terminate(&mut child, pid, &self.effective(&spec.profile)).await;
                    return Outcome::Failed {
                        class: "exit",
                        ready_before: false,
                    };
                }
            } else {
                fails = if ok { 0 } else { fails + 1 };
                let st = if fails == 0 {
                    State::Ready
                } else {
                    State::Degraded
                };
                if server.state() != st {
                    server.set(|i| i.state = Some(st));
                }
            }
        }
    }

    async fn watch_detached(
        &self,
        server: &Arc<Server>,
        spec: &ServerSpec,
        upstream: &str,
        plan: &LaunchPlan,
        stop: &mut watch::Receiver<bool>,
    ) -> Outcome {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let mut ready = false;
        loop {
            let ok = probe_ready(&client, upstream, plan, &server.upstream_key()).await;
            if ok && !ready {
                ready = true;
                server.set(|i| i.state = Some(State::Ready));
                self.record(
                    Fact::new("broker.server_ready")
                        .with("provider", &spec.provider_id)
                        .with("runtime", spec.profile.runtime.id()),
                );
            } else if !ok && ready {
                return Outcome::Failed {
                    class: "exit",
                    ready_before: true,
                };
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                // `run` unloads the model and stops LM Studio's server.
                _ = stop.changed() => return Outcome::Stopped,
            }
        }
    }

    /// Downloaded models under the models directory: `(key, bytes, path)`.
    pub fn local_models(&self) -> Vec<(String, u64, PathBuf)> {
        crate::download::local_models(&self.dirs.models)
    }

    pub fn models_dir(&self) -> &Path {
        &self.dirs.models
    }
}

enum Outcome {
    Stopped,
    Failed {
        class: &'static str,
        ready_before: bool,
    },
}

/// belai's `proc.LineTee`: each line of a child's output goes to the log
/// hub and a bounded tail kept for classifying a failure.
async fn pump<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    r: R,
    logs: LogHub,
    src: String,
    tail: Arc<Mutex<String>>,
    server: Arc<Server>,
) {
    let mut lines = BufReader::new(r).lines();
    while let Ok(Some(l)) = lines.next_line().await {
        if let Some(p) = load_pct(&l) {
            server.set(|i| i.load_pct = p);
        }
        logs.push(&src, level_of(&l), &l);
        let mut t = tail.lock().unwrap();
        t.push_str(&l);
        t.push('\n');
        if t.len() > TAIL_BYTES {
            let cut = t.len() - TAIL_BYTES;
            let cut = (cut..t.len())
                .find(|i| t.is_char_boundary(*i))
                .unwrap_or(t.len());
            t.drain(..cut);
        }
    }
}

/// The plan as a log line, with any token-shaped value hidden.
fn redact_plan(p: &LaunchPlan) -> String {
    p.display()
        .split(' ')
        .map(|w| {
            let up = w.to_ascii_uppercase();
            if up.starts_with("HF_TOKEN=") || up.contains("_KEY=") || up.contains("TOKEN=") {
                format!("{}=[redacted]", w.split('=').next().unwrap_or(""))
            } else {
                w.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A loading percentage in a line: vLLM's shard progress, llama.cpp's
/// download bar.
pub fn load_pct(line: &str) -> Option<u32> {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)(?:loading|shards|download|completed)[^%]{0,80}?(\d{1,3})%|(\d{1,3})% ?completed",
        )
        .unwrap()
    });
    let c = RE.captures(line)?;
    let n: u32 = c.get(1).or(c.get(2))?.as_str().parse().ok()?;
    (n <= 100).then_some(n)
}

/// belai's `serverReady`: `/health` 200 is ready, 503 is loading; then the
/// models route must answer.
/// A GET to the server, with its key when it takes one.
fn get(client: &reqwest::Client, url: String, key: &str) -> reqwest::RequestBuilder {
    let rb = client.get(url).timeout(Duration::from_secs(5));
    if key.is_empty() {
        rb
    } else {
        rb.bearer_auth(key)
    }
}

async fn probe_ready(client: &reqwest::Client, root: &str, plan: &LaunchPlan, key: &str) -> bool {
    let health = get(client, format!("{root}{}", plan.health_path), key)
        .send()
        .await;
    match health {
        Ok(r) if r.status().is_success() => {}
        _ => return false,
    }
    if plan.health_path == plan.models_path {
        return true;
    }
    get(client, format!("{root}{}", plan.models_path), key)
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}

/// ollama names an untagged model `name:latest`.
fn ollama_name(tag: &str) -> String {
    if tag.contains(':') {
        tag.to_string()
    } else {
        format!("{tag}:latest")
    }
}

/// Whether ollama at `root` holds `tag` (`/api/tags`).
async fn ollama_has(client: &reqwest::Client, root: &str, tag: &str) -> bool {
    let want = ollama_name(tag);
    let Ok(r) = client
        .get(format!("{root}/api/tags"))
        .timeout(Duration::from_secs(5))
        .send()
        .await
    else {
        return false;
    };
    let Ok(v) = r.json::<serde_json::Value>().await else {
        return false;
    };
    v["models"].as_array().is_some_and(|m| {
        m.iter()
            .any(|e| e["name"].as_str().or(e["model"].as_str()) == Some(want.as_str()))
    })
}

/// Pulls `tag` into ollama at `root` (`/api/pull`, one blocking request).
async fn ollama_pull(client: &reqwest::Client, root: &str, tag: &str) -> Result<()> {
    let r = client
        .post(format!("{root}/api/pull"))
        .json(&serde_json::json!({ "model": tag, "stream": false }))
        .send()
        .await
        .context("ollama pull")?;
    let status = r.status();
    let v: serde_json::Value = r.json().await.unwrap_or_default();
    if !status.is_success() || v["status"].as_str() != Some("success") {
        let why = v["error"].as_str().unwrap_or("no success status");
        bail!(
            "ollama answered {}: {}",
            status.as_u16(),
            why.chars().take(200).collect::<String>()
        );
    }
    Ok(())
}

/// The served context length: vLLM's `/v1/models` `max_model_len`, or
/// llama-server's `/props` `n_ctx`.
async fn max_model_len(client: &reqwest::Client, root: &str, plan: &LaunchPlan, key: &str) -> u64 {
    if let Ok(r) = get(client, format!("{root}{}", plan.models_path), key)
        .send()
        .await
        && let Ok(v) = r.json::<serde_json::Value>().await
        && let Some(n) = v["data"]
            .as_array()
            .and_then(|a| a.iter().find_map(|m| m["max_model_len"].as_u64()))
    {
        return n;
    }
    if let Ok(r) = get(client, format!("{root}/props"), key).send().await
        && let Ok(v) = r.json::<serde_json::Value>().await
    {
        if let Some(n) = v["default_generation_settings"]["n_ctx"].as_u64() {
            return n;
        }
        if let Some(n) = v["n_ctx"].as_u64() {
            return n;
        }
    }
    0
}

/// belai's `makeStop`: TERM the process group, wait, then KILL. A container
/// outlives a killed engine client, so it is removed by name as well.
async fn terminate(child: &mut tokio::process::Child, pid: u32, profile: &LaunchProfile) {
    terminate_process(child, pid, profile.runtime).await;
    cleanup_container(profile).await;
}

async fn terminate_process(child: &mut tokio::process::Child, pid: u32, runtime: Runtime) {
    if pid > 0 {
        // SAFETY: signalling a process group we created.
        unsafe { libc::kill(-(pid as i32), libc::SIGTERM) };
    }
    let grace = if runtime.is_vllm() { 15 } else { 5 };
    let ended = tokio::time::timeout(Duration::from_secs(grace), child.wait()).await;
    // Also when the server itself ended in time: a worker that did not would
    // keep its model in memory.
    kill_group(pid);
    if ended.is_err() {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
}

/// Kills what is left of the process group a server was started in.
fn kill_group(pid: u32) {
    if pid > 0 {
        // SAFETY: signalling a process group we created.
        unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
    }
}

/// LM Studio's daemon is not the broker's child and holds the model itself:
/// `lms server stop` only closes its port, so the model is unloaded first.
async fn release_lmstudio(p: &LaunchProfile) {
    if p.runtime != Runtime::Lmstudio {
        return;
    }
    if let Some(lms) = crate::probe::which("lms") {
        for args in [["unload", p.served_model_name.as_str()], ["server", "stop"]] {
            let _ = crate::probe::run(&lms, &args, Duration::from_secs(20)).await;
        }
    }
}

/// Containers are named after the served model; a container left behind
/// by a crash is removed before a new start.
pub async fn cleanup_container(p: &LaunchProfile) {
    if let Runner::Container { engine, .. } = &p.runner
        && let Some(e) = crate::probe::which(engine)
    {
        let name = format!("kls-{}", p.served_model_name.replace(['/', ':', '@'], "-"));
        // The server already had its grace period, so the engine may kill
        // quickly: `rm -f` alone waits podman's 10 s stop timeout, and a vLLM
        // worker freeing a dozen GiB under memory pressure overran that.
        let _ = crate::probe::run(&e, &["stop", "-t", "2", &name], Duration::from_secs(60)).await;
        let _ = crate::probe::run(&e, &["rm", "-f", &name], Duration::from_secs(60)).await;
    }
}

/// A profile whose model is a file or snapshot outside the broker's own
/// models directory still has to see it: the sandbox mounts a fresh `/tmp`
/// and binds only the broker's directories back. The model's directory (a
/// file's parent) is bound read-only. Hidden paths are mounted after the
/// binds, so this cannot re-expose a credential directory.
fn with_local_model(mut s: BwrapSpec, p: &LaunchProfile) -> BwrapSpec {
    if let ModelSource::Local { path } = &p.model {
        let path = Path::new(path);
        let dir = if path.is_dir() {
            Some(path)
        } else {
            path.parent()
        };
        if let Some(d) = dir.filter(|d| d.is_absolute() && d.parent().is_some()) {
            s.read_only.push(d.display().to_string());
        }
    }
    s
}

/// The path `lms load` accepts for a model `lms ls --json` lists under the key
/// `id`. None when no listed model has that key, so a path is used as given.
fn lmstudio_path(listing: &[u8], id: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(listing).ok()?;
    v.as_array()?
        .iter()
        .find(|m| m.get("modelKey").and_then(|k| k.as_str()) == Some(id))
        .and_then(|m| m.get("path").and_then(|p| p.as_str()))
        .filter(|p| !p.is_empty() && !p.starts_with('-'))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    #[test]
    fn lmstudio_key_resolves_to_its_path() {
        let ls = br#"[{"modelKey":"text-embedding-nomic-embed-text-v1.5","path":"nomic-ai/nomic-embed-text-v1.5-GGUF/nomic-embed-text-v1.5.Q4_K_M.gguf","type":"embedding"},{"modelKey":"bad","path":"--gpu"}]"#;
        assert_eq!(
            super::lmstudio_path(ls, "text-embedding-nomic-embed-text-v1.5").as_deref(),
            Some("nomic-ai/nomic-embed-text-v1.5-GGUF/nomic-embed-text-v1.5.Q4_K_M.gguf")
        );
        assert_eq!(super::lmstudio_path(ls, "nomic-ai/x"), None);
        assert_eq!(super::lmstudio_path(ls, "bad"), None);
        assert_eq!(super::lmstudio_path(b"not json", "x"), None);
    }

    use super::*;

    /// A fake ollama: `/api/tags` lists what `/api/pull` has pulled, and
    /// `bad` is refused.
    async fn fake_ollama() -> String {
        use axum::{Json, Router, extract::State as St, routing};
        let held = Arc::new(Mutex::new(Vec::<String>::new()));
        let app = Router::new()
            .route(
                "/api/tags",
                routing::get(|St(h): St<Arc<Mutex<Vec<String>>>>| async move {
                    let m: Vec<_> = h
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|n| serde_json::json!({ "name": n }))
                        .collect();
                    Json(serde_json::json!({ "models": m }))
                }),
            )
            .route(
                "/api/pull",
                routing::post(
                    |St(h): St<Arc<Mutex<Vec<String>>>>, Json(b): Json<serde_json::Value>| async move {
                        let tag = b["model"].as_str().unwrap_or("").to_string();
                        if tag == "bad" || b["stream"] != false {
                            return (
                                axum::http::StatusCode::NOT_FOUND,
                                Json(serde_json::json!({ "error": "pull model manifest: file does not exist" })),
                            );
                        }
                        h.lock().unwrap().push(ollama_name(&tag));
                        (
                            axum::http::StatusCode::OK,
                            Json(serde_json::json!({ "status": "success" })),
                        )
                    },
                ),
            )
            .with_state(held);
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await });
        root
    }

    #[test]
    fn probes_send_the_server_key_only_when_there_is_one() {
        let c = reqwest::Client::new();
        let with = get(&c, "http://127.0.0.1:1/v1/models".into(), "sk-kls-abc")
            .build()
            .unwrap();
        assert_eq!(
            with.headers()[reqwest::header::AUTHORIZATION],
            "Bearer sk-kls-abc"
        );
        let without = get(&c, "http://127.0.0.1:1/health".into(), "")
            .build()
            .unwrap();
        assert!(
            !without
                .headers()
                .contains_key(reqwest::header::AUTHORIZATION)
        );
    }

    #[tokio::test]
    async fn a_missing_ollama_model_is_pulled_before_it_counts() {
        let root = fake_ollama().await;
        let c = reqwest::Client::new();
        assert!(!ollama_has(&c, &root, "gemma3:270m").await);
        ollama_pull(&c, &root, "gemma3:270m").await.unwrap();
        assert!(ollama_has(&c, &root, "gemma3:270m").await);
        // An untagged name is ollama's `:latest`.
        ollama_pull(&c, &root, "qwen3").await.unwrap();
        assert!(ollama_has(&c, &root, "qwen3").await);
        let e = ollama_pull(&c, &root, "bad").await.unwrap_err();
        assert!(format!("{e:#}").contains("404"), "{e:#}");
        assert!(!ollama_has(&c, "http://127.0.0.1:1", "x").await);
    }

    #[test]
    fn scrub_drops_secrets_and_loader_variables() {
        let vars = [
            ("PATH", "/usr/bin"),
            ("HOME", "/home/u"),
            ("OPENAI_API_KEY", "x"),
            ("HF_TOKEN", "x"),
            ("GITHUB_TOKEN", "x"),
            ("KELEUSTES_VAULT_BACKEND", "x"),
            ("LD_PRELOAD", "x"),
            ("MY_SECRET", "x"),
            ("SSH_AUTH_SOCK", "/run/agent"),
            ("CF_ACCOUNT_ID", "x"),
            ("LANG", "C"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        let kept: Vec<String> = scrub(vars.into_iter())
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(kept, ["PATH", "HOME", "LANG"]);
    }

    #[test]
    fn load_percentages_are_read() {
        assert_eq!(
            load_pct("Loading safetensors checkpoint shards:  50% Completed | 1/2"),
            Some(50)
        );
        assert_eq!(
            load_pct("common_download_file_single: download 37% of gemma.gguf"),
            Some(37)
        );
        assert_eq!(load_pct("GPU KV cache usage: 3.0%"), None);
        assert_eq!(load_pct("nothing"), None);
    }

    #[test]
    fn stats_report_percentiles_and_rate() {
        let s = Stats::default();
        for t in [100, 300, 200] {
            s.record(Some(t), 60, true);
        }
        s.record(None, 0, false);
        assert_eq!(s.ttft_p50(), 200);
        assert_eq!(s.tok_s(), 3.0);
        assert_eq!(s.requests.load(Ordering::Relaxed), 4);
        assert_eq!(s.errors.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_sandboxed_local_model_outside_the_store_is_bound_read_only() {
        let d = tempfile::tempdir().unwrap();
        let model = d.path().join("m.gguf");
        std::fs::write(&model, b"x").unwrap();
        let spec = BwrapSpec {
            bwrap: "/usr/bin/bwrap".into(),
            read_only: vec!["/data/models".into()],
            writable: vec![],
            hidden: vec![],
            gpu: Default::default(),
            chdir: None,
        };
        let mut p: LaunchProfile = serde_json::from_value(serde_json::json!({
            "id": "x", "name": "x", "runtime": "llama-server",
            "model": {"type": "local", "path": model.display().to_string()},
            "served_model_name": "m", "sandbox": "bwrap"
        }))
        .unwrap();
        let s = with_local_model(spec.clone(), &p);
        assert_eq!(
            s.read_only,
            vec!["/data/models".to_string(), d.path().display().to_string()]
        );
        // A snapshot directory is bound itself; the filesystem root never is.
        p.model = ModelSource::Local {
            path: d.path().display().to_string(),
        };
        assert_eq!(
            with_local_model(spec.clone(), &p).read_only[1],
            d.path().display().to_string()
        );
        p.model = ModelSource::Local {
            path: "/m.gguf".into(),
        };
        assert_eq!(with_local_model(spec.clone(), &p).read_only.len(), 1);
        p.model = ModelSource::Named { id: "m".into() };
        assert_eq!(with_local_model(spec, &p).read_only.len(), 1);
    }

    fn supervisor(d: &Path) -> Arc<Supervisor> {
        let (logs, _) = LogHub::new(&d.join("logs"));
        Supervisor::new(
            logs,
            Arc::new(Chain::open(&d.join("audit.jsonl"), "h").unwrap()),
            Dirs {
                models: d.join("models"),
                cache: d.join("cache"),
                scratch: d.join("scratch"),
                state: d.join("state"),
            },
            None,
            Default::default(),
        )
    }

    /// A "model server" that is a shell with a worker, like vLLM's.
    fn spec(id: &str, script: &str) -> ServerSpec {
        ServerSpec {
            provider_id: id.into(),
            profile: serde_json::from_value(serde_json::json!({
                "id": id, "name": id, "runtime": "custom",
                "model": {"type": "named", "id": "m"},
                "served_model_name": id,
                "values": {"binary": "/bin/sh", "args": format!("-c '{script}'")},
            }))
            .unwrap(),
            managed: true,
            attach_url: None,
            key_hashes: vec![],
            hf_token: None,
        }
    }

    /// Whether any process still runs in the group the broker made for `pid`.
    /// A killed worker is a zombie until PID 1 reaps it, and in a container
    /// PID 1 may never do so. It holds no memory, so it does not count.
    fn group_lives(pid: u32) -> bool {
        // SAFETY: signal 0 only checks for existence.
        let exists = unsafe { libc::kill(-(pid as i32), 0) == 0 };
        if !exists || !cfg!(target_os = "linux") {
            return exists;
        }
        std::fs::read_dir("/proc").unwrap().flatten().any(|e| {
            let stat = std::fs::read_to_string(e.path().join("stat")).unwrap_or_default();
            // "pid (name) state ppid pgrp …"; the name may hold spaces.
            let Some((_, rest)) = stat.rsplit_once(") ") else {
                return false;
            };
            let mut f = rest.split(' ');
            let state = f.next().unwrap_or_default();
            f.nth(1) == Some(pid.to_string().as_str()) && !matches!(state, "Z" | "X")
        })
    }

    /// Waits a moment for killed processes to be gone.
    async fn group_ends(pid: u32) -> bool {
        for _ in 0..40 {
            if !group_lives(pid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    async fn pid_of(s: &Server) -> u32 {
        for _ in 0..100 {
            match s.snapshot().pid {
                0 => tokio::time::sleep(Duration::from_millis(50)).await,
                p => return p,
            }
        }
        panic!("the server did not launch");
    }

    #[tokio::test]
    async fn closing_ends_every_server_and_its_workers_and_refuses_new_ones() {
        let d = tempfile::tempdir().unwrap();
        let sup = supervisor(d.path());
        let mut pids = Vec::new();
        for (id, script) in [
            ("polite", "sleep 300 & wait"),
            // The parent leaves on TERM, its worker does not.
            ("orphaning", "(trap \"\" TERM; sleep 300; sleep 300) & wait"),
            // Ignores TERM: only the KILL after the grace period ends it.
            ("stubborn", "trap \"\" TERM; sleep 300 & wait; sleep 300"),
        ] {
            let s = sup.start(spec(id, script)).await.unwrap();
            pids.push(pid_of(&s).await);
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(pids.iter().all(|p| group_lives(*p)));
        let (mut stopped, left) = sup.close().await;
        stopped.sort();
        assert_eq!(stopped, ["orphaning", "polite", "stubborn"]);
        assert!(left.is_empty());
        for p in pids {
            assert!(group_ends(p).await, "no process is left");
        }
        assert!(sup.all().is_empty());
        assert!(sup.start(spec("late", "sleep 300")).await.is_err());
    }

    #[tokio::test]
    async fn stopping_tells_gone_from_never_there() {
        let d = tempfile::tempdir().unwrap();
        let sup = supervisor(d.path());
        assert_eq!(sup.stop("x").await, None);
        let s = sup.start(spec("x", "sleep 300 & wait")).await.unwrap();
        let pid = pid_of(&s).await;
        assert_eq!(sup.stop("x").await, Some(true));
        assert!(group_ends(pid).await);
        assert_eq!(sup.stop("x").await, None);
    }
}
