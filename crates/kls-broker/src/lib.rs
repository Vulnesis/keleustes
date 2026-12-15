//! `kls-broker`: a thin, headless broker for local OpenAI-compatible model
//! servers (docs/local-llm.md).
//!
//! It is a Keleustes node of kind `broker`. It joins with a `kls1.` token,
//! holds `Node.Link`, runs the host actions Keleustes sends (fetch a model
//! card, pull a model, start, stop or switch a server), supervises the model
//! server process, ships every log line with `Broker.Logs` and its audit
//! facts with `Sessions.Audit`, and serves OpenAI clients (belai, Keleustes
//! itself) on a local port, directly or relayed over `Broker.Relay`.
//!
//! It keeps no database and makes no policy decision: Keleustes decides,
//! the broker checks shapes and runs fixed argv.

#![cfg(unix)]

pub mod actions;
pub mod audit;
pub mod delimiters;
pub mod download;
pub mod identity;
pub mod link;
pub mod logs;
pub mod nonce;
pub mod probe;
pub mod proxy;
pub mod relay;
pub mod service;
pub mod supervisor;
pub mod update;
pub mod usage;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use kls_proto::v1 as pb;

/// Where the broker keeps its files.
#[derive(Clone, Debug)]
pub struct Paths {
    pub root: PathBuf,
}

impl Paths {
    pub fn new(root: PathBuf) -> Self {
        Paths { root }
    }

    /// `$KLS_BROKER_HOME`, else `$XDG_DATA_HOME/kls-broker`, else
    /// `~/.local/share/kls-broker`.
    pub fn default_root() -> PathBuf {
        if let Some(p) = std::env::var_os("KLS_BROKER_HOME").filter(|p| !p.is_empty()) {
            return PathBuf::from(p);
        }
        if let Some(p) = std::env::var_os("XDG_DATA_HOME").filter(|p| !p.is_empty()) {
            return PathBuf::from(p).join("kls-broker");
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        home.join(".local/share/kls-broker")
    }

    pub fn identity(&self) -> PathBuf {
        self.root.join("identity")
    }
    pub fn models(&self) -> PathBuf {
        self.root.join("models")
    }
    pub fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }
    pub fn scratch(&self) -> PathBuf {
        self.root.join("scratch")
    }
    pub fn cards(&self) -> PathBuf {
        self.root.join("cards")
    }
    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }
    pub fn audit(&self) -> PathBuf {
        self.root.join("audit/broker.jsonl")
    }
    pub fn state(&self) -> PathBuf {
        self.root.join("state")
    }
    pub fn secret(&self) -> PathBuf {
        self.state().join("nonce.key")
    }
    pub fn servers(&self) -> PathBuf {
        self.state().join("servers.json")
    }
}

/// A download in progress (or just finished), for the status frame.
#[derive(Clone, Debug, Default)]
pub struct Download {
    pub repo: String,
    pub file: String,
    pub bytes: u64,
    pub total: u64,
    pub state: String,
    pub error: String,
}

/// Everything the broker's tasks share.
pub struct Broker {
    pub paths: Paths,
    pub logs: logs::LogHub,
    pub audit: Arc<audit::Chain>,
    pub sup: Arc<supervisor::Supervisor>,
    pub cards: download::CardCache,
    pub machine: tokio::sync::RwLock<probe::Machine>,
    pub downloads: Mutex<HashMap<String, Download>>,
    /// The last spec per provider, for restart and key rotation.
    pub specs: Mutex<HashMap<String, supervisor::ServerSpec>>,
    pub proxy_url: Mutex<String>,
    /// Notified when Keleustes stopped this broker.
    pub quit: tokio::sync::Notify,
    /// Notified when the work has ended and the installed version may start.
    pub relaunch: tokio::sync::Notify,
    /// Notified when the inventory changed and should be reported now.
    pub report: tokio::sync::Notify,
    /// Pulls and installs running for Keleustes.
    pub working: std::sync::atomic::AtomicU32,
    pub update: tokio::sync::Mutex<update::Known>,
    pub hub_base: String,
}

impl Broker {
    /// The capabilities advertised on join and on every link.
    pub async fn caps(&self) -> pb::BrokerCaps {
        let url = self.proxy_url.lock().unwrap().clone();
        caps_for(&*self.machine.read().await, &url)
    }

    /// The live status frame.
    pub async fn status(&self) -> pb::BrokerStatus {
        let m = self.machine.read().await;
        let proxy = self.proxy_url.lock().unwrap().clone();
        pb::BrokerStatus {
            at_ms: nonce::now_ms(),
            version: env!("CARGO_PKG_VERSION").into(),
            gpus: m.gpus.iter().map(gpu_pb).collect(),
            ram_free: m.ram_free,
            disk_free: m.disk_free,
            servers: self
                .sup
                .snapshots()
                .into_iter()
                .map(|s| (probe::server_memory(s.pid, &m.gpu_procs), s))
                .map(|((mem_bytes, vram_bytes), s)| pb::ModelServer {
                    mem_bytes,
                    vram_bytes,
                    idle_ms: s.idle_ms,
                    provider_id: s.provider_id,
                    profile_id: s.profile_id,
                    runtime: s.runtime,
                    state: s.state.as_str().into(),
                    pid: s.pid,
                    port: s.port as u32,
                    served_model_name: s.served_model_name,
                    max_model_len: s.max_model_len,
                    in_flight: s.in_flight,
                    queued: s.queued,
                    tok_s: s.tok_s,
                    ttft_p50_ms: s.ttft_p50_ms,
                    last_error_class: s.last_error_class,
                    sandboxed: s.sandboxed,
                    requests: s.requests,
                    errors: s.errors,
                    base_url: if proxy.is_empty() {
                        String::new()
                    } else {
                        format!("{proxy}/v1")
                    },
                    load_pct: s.load_pct,
                })
                .collect(),
            downloads: self
                .downloads
                .lock()
                .unwrap()
                .values()
                .map(|d| pb::ModelDownload {
                    repo: d.repo.clone(),
                    file: d.file.clone(),
                    bytes: d.bytes,
                    total: d.total,
                    state: d.state.clone(),
                    error: d.error.clone(),
                })
                .collect(),
            models: self
                .sup
                .local_models()
                .into_iter()
                .map(|(key, bytes, p)| pb::LocalModel {
                    key,
                    bytes,
                    path: home_relative(&p),
                })
                .collect(),
        }
    }
}

/// The capabilities a machine offers, with the proxy's address once known.
pub fn caps_for(m: &probe::Machine, proxy_url: &str) -> pb::BrokerCaps {
    pb::BrokerCaps {
        version: env!("CARGO_PKG_VERSION").into(),
        runtimes: m
            .runtimes
            .iter()
            .map(|r| pb::BrokerRuntime {
                id: r.id.clone(),
                installed: r.installed,
                version: r.version.clone(),
                path: r.path.clone(),
                runner: r.runner.clone(),
            })
            .collect(),
        sandbox: m.bwrap.is_some(),
        features: features(m),
        gpus: m.gpus.iter().map(gpu_pb).collect(),
        ram_bytes: m.ram_total,
        proxy_url: proxy_url.into(),
    }
}

fn features(m: &probe::Machine) -> Vec<String> {
    let mut f = vec![
        "openai".to_string(),
        "nonce".into(),
        "relay".into(),
        "logs".into(),
        "audit".into(),
        "hf_pull".into(),
        "cards".into(),
    ];
    if m.bwrap.is_some() {
        f.push("sandbox".into());
    }
    if !m.container_engines.is_empty() {
        f.push("containers".into());
    }
    if !m.gpus.is_empty() {
        f.push("gpu".into());
    }
    f
}

fn gpu_pb(g: &probe::Gpu) -> pb::Gpu {
    pb::Gpu {
        backend: g.backend.clone(),
        name: g.name.clone(),
        vram_total: g.vram_total,
        vram_free: g.vram_free,
        util_pct: g.util_pct,
        driver: g.driver.clone(),
    }
}

pub fn home_relative(p: &Path) -> String {
    let s = p.display().to_string();
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && s.starts_with(&h) => format!("~{}", &s[h.len()..]),
        _ => s,
    }
}

/// The nonce secret: 32 random bytes kept 0600, made on first run.
pub fn nonce_secret(p: &Path) -> Result<[u8; 32]> {
    if let Ok(b) = std::fs::read(p)
        && b.len() == 32
    {
        let mut k = [0u8; 32];
        k.copy_from_slice(&b);
        return Ok(k);
    }
    use rand::RngCore;
    let mut k = [0u8; 32];
    rand::rng().fill_bytes(&mut k);
    identity::write_private(p, &k)?;
    Ok(k)
}
