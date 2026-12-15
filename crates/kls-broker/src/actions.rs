//! Host actions a broker runs (`Host.Actions`). The kind list is closed and
//! every parameter is checked here, whatever Keleustes sent: a repository
//! id, a revision and a file name have a fixed shape, a launch profile is
//! validated whole, key hashes are 64 hex characters, and no parameter
//! becomes an argv word except through the presets table.
//!
//! Provision kinds (`model_pull`, `runtime_install`, `broker_upgrade`) run
//! only after a dry run whose preview hash the person confirmed: the broker
//! recomputes the preview and refuses when it differs.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use kls_llm_presets::{ArtifactFormat, LaunchProfile, Runner, Runtime};
use kls_proto::v1 as pb;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use crate::audit::Fact;
use crate::download::{self, Hub};
use crate::supervisor::ServerSpec;
use crate::{Broker, Download};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Read,
    /// The broker's own version (`update.rs`).
    Update,
    Config,
    Provision,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Read => "read",
            Class::Update => "update",
            Class::Config => "config",
            Class::Provision => "provision",
        }
    }
}

/// The closed list. Keleustes's `hosts::KINDS` carries the same entries.
pub const KINDS: [(&str, Class); 14] = [
    (crate::update::UPDATE, Class::Update),
    (crate::update::RELAUNCH, Class::Update),
    ("card_fetch", Class::Read),
    ("log_bundle", Class::Read),
    ("model_remove", Class::Config),
    ("server_start", Class::Config),
    ("server_stop", Class::Config),
    ("server_restart", Class::Config),
    ("broker_stop", Class::Config),
    ("profile_switch", Class::Config),
    ("key_rotate", Class::Config),
    ("model_pull", Class::Provision),
    ("runtime_install", Class::Provision),
    ("broker_upgrade", Class::Provision),
];

/// How long a stopped broker stays linked to report that it stopped.
const LAST_WORDS: Duration = Duration::from_secs(2);
/// Seconds an unload gives requests in flight to finish, by default.
const DRAIN_S: u64 = 30;

pub fn class_of(kind: &str) -> Option<Class> {
    KINDS.iter().find(|(k, _)| *k == kind).map(|(_, c)| *c)
}

/// Sends `HostActionUpdate`s for one action, numbering them.
pub struct Updater {
    id: String,
    seq: u32,
    tx: mpsc::Sender<pb::HostActionUpdate>,
    lines: Vec<String>,
}

impl Updater {
    pub fn new(id: &str, tx: mpsc::Sender<pb::HostActionUpdate>) -> Self {
        Updater {
            id: id.into(),
            seq: 0,
            tx,
            lines: Vec::new(),
        }
    }

    pub fn line(&mut self, s: impl Into<String>) {
        let s = crate::logs::clean(&s.into());
        if self.lines.len() < 200 {
            self.lines.push(s);
        }
    }

    pub async fn send(&mut self, mut u: pb::HostActionUpdate) {
        self.seq += 1;
        u.action_id = self.id.clone();
        u.seq = self.seq;
        u.lines.append(&mut self.lines);
        let _ = self.tx.send(u).await;
    }

    pub async fn state(&mut self, state: &str, step: &str, pct: u32) {
        self.send(pb::HostActionUpdate {
            state: state.into(),
            step: step.into(),
            pct,
            ..Default::default()
        })
        .await;
    }
}

fn param<'a>(a: &'a pb::HostAction, k: &str) -> &'a str {
    a.params.get(k).map(String::as_str).unwrap_or("")
}

fn sha_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

/// A provider id: what Keleustes names a provider (`[a-z0-9-]`, 1..64).
pub fn checked_provider(id: &str) -> Result<&str> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        bail!("provider id {id:?} is not a plain identifier");
    }
    Ok(id)
}

/// Comma-separated SHA-256 hex digests, at most 32.
pub fn checked_keys(s: &str) -> Result<Vec<String>> {
    let keys: Vec<String> = s
        .split(',')
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    if keys.len() > 32
        || keys
            .iter()
            .any(|k| k.len() != 64 || !k.chars().all(|c| c.is_ascii_hexdigit()))
    {
        bail!("key_hashes must be up to 32 SHA-256 hex digests");
    }
    Ok(keys)
}

fn checked_profile(raw: &str) -> Result<LaunchProfile> {
    if raw.len() > 64 * 1024 {
        bail!("profile too large");
    }
    let p: LaunchProfile = serde_json::from_str(raw).context("profile is not a launch profile")?;
    p.validate()?;
    Ok(p)
}

/// The granted Hugging Face token, if the action carried one.
fn hf_token(a: &pb::HostAction) -> Option<String> {
    let g = a.vault.as_ref()?;
    if g.expires_at_ms > 0 && g.expires_at_ms < crate::nonce::now_ms() {
        return None;
    }
    g.secrets
        .iter()
        .find(|s| s.env == "HF_TOKEN" && !s.value.is_empty())
        .map(|s| s.value.clone())
}

/// Runs one action to its final update.
pub async fn run(b: Arc<Broker>, a: pb::HostAction, tx: mpsc::Sender<pb::HostActionUpdate>) {
    let mut up = Updater::new(&a.id, tx);
    let Some(class) = class_of(&a.kind) else {
        up.send(pb::HostActionUpdate {
            state: "refused".into(),
            error: format!("unknown action kind {:?}", a.kind),
            ..Default::default()
        })
        .await;
        return;
    };
    if !a.class.is_empty() && a.class != class.as_str() {
        up.send(pb::HostActionUpdate {
            state: "refused".into(),
            error: format!("class mismatch: {} is {}", a.kind, class.as_str()),
            ..Default::default()
        })
        .await;
        return;
    }
    if a.deadline_ms > 0 && a.deadline_ms < crate::nonce::now_ms() {
        up.send(pb::HostActionUpdate {
            state: "refused".into(),
            error: "deadline passed".into(),
            ..Default::default()
        })
        .await;
        return;
    }
    up.state("accepted", &a.kind, 0).await;
    let token = hf_token(&a);
    if let Some(t) = &token {
        b.logs.redact(t);
    }
    // A relaunch waits for pulls and installs.
    let work = class == Class::Provision || a.kind == crate::update::UPDATE;
    if work {
        b.working.fetch_add(1, Ordering::SeqCst);
    }
    let res = dispatch(&b, &a, class, token.clone(), &mut up).await;
    if work {
        b.working.fetch_sub(1, Ordering::SeqCst);
    }
    let quit = a.kind == "broker_stop" && !a.dry_run;
    let relaunch = a.kind == crate::update::RELAUNCH && !a.dry_run && res.is_ok();
    if let Some(t) = &token {
        b.logs.unredact(t);
    }
    match res {
        Ok(Done::Result(v)) => {
            up.send(pb::HostActionUpdate {
                state: "done".into(),
                pct: 100,
                result_json: v.to_string(),
                ..Default::default()
            })
            .await;
        }
        Ok(Done::Preview(v)) => {
            let s = v.to_string();
            up.send(pb::HostActionUpdate {
                state: "done".into(),
                pct: 100,
                preview_sha256: sha_hex(&s),
                preview_json: s,
                ..Default::default()
            })
            .await;
        }
        Ok(Done::Human { command, reason }) => {
            up.send(pb::HostActionUpdate {
                state: "needs_human".into(),
                handoff_command: command,
                handoff_reason: reason.into(),
                ..Default::default()
            })
            .await;
        }
        Err(e) => {
            let msg = format!("{e:#}");
            b.logs
                .push("actions", "error", &format!("{} {}: {msg}", a.kind, a.id));
            up.send(pb::HostActionUpdate {
                state: "failed".into(),
                error: msg.chars().take(500).collect(),
                ..Default::default()
            })
            .await;
        }
    }
    if quit {
        // The link task sends the result above and the now empty status
        // frame before the process ends.
        tokio::time::sleep(LAST_WORDS).await;
        b.quit.notify_one();
    }
    if relaunch {
        tokio::time::sleep(LAST_WORDS).await;
        b.relaunch.notify_one();
    }
}

/// Stops every server and forgets them, so a later start of the broker does
/// not load their models again. Returns the providers stopped and the ones
/// still running.
pub async fn release(b: &Broker) -> (Vec<String>, Vec<String>) {
    let r = b.sup.close().await;
    b.specs.lock().unwrap().clear();
    save_specs(b);
    r
}

pub enum Done {
    Result(Value),
    Preview(Value),
    Human {
        command: String,
        reason: &'static str,
    },
}

/// A provision kind's non-dry run: the preview must match the confirmed one.
fn confirm(a: &pb::HostAction, preview: &Value) -> Result<()> {
    if a.preview_sha256.is_empty() || a.preview_sha256 != sha_hex(&preview.to_string()) {
        bail!("preview stale: preview again");
    }
    Ok(())
}

async fn dispatch(
    b: &Arc<Broker>,
    a: &pb::HostAction,
    class: Class,
    token: Option<String>,
    up: &mut Updater,
) -> Result<Done> {
    match a.kind.as_str() {
        crate::update::UPDATE => crate::update::update(b, a).await,
        crate::update::RELAUNCH => crate::update::relaunch(b, a).await,
        "card_fetch" => {
            let repo = param(a, "repo");
            let rev = download::checked_revision(param(a, "revision"))?;
            let hub = Hub::new(&b.hub_base, token)?;
            let (card, cached) = b
                .cards
                .fetch(&hub, repo, &rev, param(a, "force") == "true")
                .await?;
            if !cached {
                let _ = b.audit.record(
                    Fact::new("broker.card_fetched")
                        .with("repo", &card.repo)
                        .with("revision", &card.revision),
                );
            }
            Ok(Done::Result(serde_json::to_value(&card)?))
        }
        "log_bundle" => {
            let n: usize = param(a, "lines").parse().unwrap_or(500).clamp(1, 2000);
            let lines = b.logs.tail(param(a, "source"), n);
            Ok(Done::Result(json!({"lines": lines})))
        }
        "model_pull" => model_pull(b, a, class, token, up).await,
        "model_remove" => {
            let (repo, rev) = repo_rev(a)?;
            let dir = download::model_dir(&b.paths.models(), &repo, &rev)?;
            if b.sup.all().iter().any(|s| {
                b.specs
                    .lock()
                    .unwrap()
                    .get(&s.provider_id)
                    .is_some_and(|sp| match &sp.profile.model {
                        kls_llm_presets::ModelSource::Local { path } => {
                            std::path::Path::new(path).starts_with(&dir)
                        }
                        _ => false,
                    })
            }) {
                bail!("a running server uses this model; stop it first");
            }
            if a.dry_run {
                return Ok(Done::Preview(
                    json!({"remove": crate::home_relative(&dir), "bytes": dir_size(&dir)}),
                ));
            }
            if dir.exists() {
                std::fs::remove_dir_all(&dir)?;
            }
            // The repository directory goes too once its last revision has.
            if let Some(repo_dir) = dir.parent() {
                let _ = std::fs::remove_dir(repo_dir);
            }
            let _ = b.audit.record(
                Fact::new("broker.model_removed")
                    .with("repo", &repo)
                    .with("revision", &rev),
            );
            Ok(Done::Result(json!({"removed": crate::home_relative(&dir)})))
        }
        "server_start" | "profile_switch" => {
            let provider = checked_provider(param(a, "provider_id"))?.to_string();
            let profile = checked_profile(param(a, "profile"))?;
            let prev = b.specs.lock().unwrap().get(&provider).cloned();
            let keys = match param(a, "key_hashes") {
                "" => prev
                    .as_ref()
                    .map(|p| p.key_hashes.clone())
                    .unwrap_or_default(),
                s => checked_keys(s)?,
            };
            if a.kind == "profile_switch"
                && let Some(p) = &prev
                && p.profile.served_model_name != profile.served_model_name
            {
                bail!(
                    "a profile switch keeps the served model name ({})",
                    p.profile.served_model_name
                );
            }
            let managed = param(a, "mode") != "attach";
            let attach_url = (!managed).then(|| param(a, "attach_url").to_string());
            if let Some(u) = &attach_url {
                check_attach_url(u)?;
            }
            let plan = b.sup.plan_for(&profile, 0)?;
            if a.dry_run {
                return Ok(Done::Preview(
                    json!({"command": plan.display(), "sandboxed": plan.sandboxed, "served_model_name": profile.served_model_name}),
                ));
            }
            crate::supervisor::cleanup_container(&profile).await;
            let spec = ServerSpec {
                provider_id: provider.clone(),
                profile: profile.clone(),
                managed,
                attach_url,
                key_hashes: keys,
                hf_token: token,
            };
            b.sup.start(spec.clone()).await?;
            b.specs.lock().unwrap().insert(
                provider.clone(),
                ServerSpec {
                    hf_token: None,
                    ..spec
                },
            );
            save_specs(b);
            if a.kind == "profile_switch" {
                let _ = b.audit.record(
                    Fact::new("broker.profile_switched")
                        .with("provider", &provider)
                        .with("profile", &profile.id),
                );
            }
            up.line(format!("starting {}", plan.display()));
            Ok(Done::Result(
                json!({"provider_id": provider, "state": "starting"}),
            ))
        }
        "server_stop" => {
            let provider = checked_provider(param(a, "provider_id"))?.to_string();
            // Requests in flight get a moment to finish unless the caller
            // asks for none (`drain_s` 0); never more than two minutes.
            let drain = param(a, "drain_s")
                .parse::<u64>()
                .unwrap_or(DRAIN_S)
                .min(120);
            let stopped = b.sup.unload(&provider, Duration::from_secs(drain)).await;
            b.specs.lock().unwrap().remove(&provider);
            save_specs(b);
            if stopped == Some(false) {
                bail!("the server for {provider} is still running");
            }
            Ok(Done::Result(
                json!({"provider_id": provider, "stopped": stopped.is_some()}),
            ))
        }
        // Every model out of memory, then the process ends (`run` below).
        "broker_stop" => {
            if a.dry_run {
                let ids: Vec<String> = b.sup.all().iter().map(|s| s.provider_id.clone()).collect();
                return Ok(Done::Preview(json!({ "stop": ids })));
            }
            let (stopped, left) = release(b).await;
            if !left.is_empty() {
                up.line(format!("still running: {}", left.join(", ")));
            }
            Ok(Done::Result(json!({"stopped": stopped, "left": left})))
        }
        "server_restart" => {
            let provider = checked_provider(param(a, "provider_id"))?.to_string();
            let spec = b
                .specs
                .lock()
                .unwrap()
                .get(&provider)
                .cloned()
                .ok_or_else(|| anyhow!("no server for {provider}"))?;
            b.sup
                .start(ServerSpec {
                    hf_token: token,
                    ..spec
                })
                .await?;
            Ok(Done::Result(
                json!({"provider_id": provider, "state": "starting"}),
            ))
        }
        "key_rotate" => {
            let provider = checked_provider(param(a, "provider_id"))?.to_string();
            let keys = checked_keys(param(a, "key_hashes"))?;
            let n = keys.len();
            if let Some(s) = b.specs.lock().unwrap().get_mut(&provider) {
                s.key_hashes = keys.clone();
            }
            if !b.sup.set_keys(&provider, keys) {
                bail!("no server for {provider}");
            }
            save_specs(b);
            let _ = b.audit.record(
                Fact::new("broker.key_rotated")
                    .with("provider", &provider)
                    .with("count", n),
            );
            Ok(Done::Result(json!({"provider_id": provider, "keys": n})))
        }
        "runtime_install" => runtime_install(b, a, up).await,
        "broker_upgrade" => Ok(Done::Human {
            command: if crate::probe::which("brew").is_some() {
                "brew update && brew upgrade keleustes".into()
            } else {
                "curl -fsSL https://github.com/Vulnesis/keleustes/releases/latest/download/install.sh | sh -s -- --broker".into()
            },
            reason: "needs_root",
        }),
        k => bail!("unhandled kind {k}"),
    }
}

fn dir_size(p: &std::path::Path) -> u64 {
    crate::download::local_models(p.parent().and_then(|x| x.parent()).unwrap_or(p))
        .into_iter()
        .find(|(_, _, d)| d == p)
        .map(|(_, n, _)| n)
        .unwrap_or(0)
}

fn repo_rev(a: &pb::HostAction) -> Result<(String, String)> {
    let repo = param(a, "repo").to_string();
    kls_llm_presets::profile::checked_repo(&repo)?;
    Ok((repo, download::checked_revision(param(a, "revision"))?))
}

/// An attached server is loopback or a private address, http(s), no
/// credentials.
fn check_attach_url(u: &str) -> Result<()> {
    let url = reqwest::Url::parse(u).context("attach_url")?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!("attach_url must be http(s) without credentials");
    }
    let host = url.host_str().unwrap_or_default();
    let local = host == "localhost"
        || host.parse::<std::net::IpAddr>().is_ok_and(|ip| match ip {
            std::net::IpAddr::V4(v) => v.is_loopback() || v.is_private() || v.is_link_local(),
            std::net::IpAddr::V6(v) => v.is_loopback() || (v.segments()[0] & 0xfe00) == 0xfc00,
        });
    if !local {
        bail!("attach_url must be a loopback or private address");
    }
    Ok(())
}

async fn model_pull(
    b: &Arc<Broker>,
    a: &pb::HostAction,
    _class: Class,
    token: Option<String>,
    up: &mut Updater,
) -> Result<Done> {
    let (repo, rev) = repo_rev(a)?;
    let format: ArtifactFormat = serde_json::from_value(json!(param(a, "format")))
        .map_err(|_| anyhow!("format must be gguf, awq, gptq, fp8 or bf16"))?;
    let quant = param(a, "quant").to_string();
    let hub = Hub::new(&b.hub_base, token)?;
    let (card, _) = b.cards.fetch(&hub, &repo, &rev, false).await?;
    let art = card
        .artifacts
        .iter()
        .find(|x| {
            x.repo == repo
                && x.format == format
                && (quant.is_empty() || x.quant.eq_ignore_ascii_case(&quant))
        })
        .ok_or_else(|| {
            anyhow!(
                "{repo} has no {format:?} artifact{}",
                if quant.is_empty() {
                    String::new()
                } else {
                    format!(" at {quant}")
                }
            )
        })?
        .clone();
    let files = download::files_for(&card, &art);
    let total: u64 = files.iter().map(|f| f.size).sum();
    let dest = download::model_dir(&b.paths.models(), &repo, &card.revision)?;
    let free = crate::probe::disk_free(&b.paths.root);
    let preview = json!({
        "repo": repo,
        "revision": card.revision,
        "format": format,
        "quant": art.quant,
        "bytes": total,
        "files": files.iter().map(|f| json!({"name": f.name, "size": f.size})).collect::<Vec<_>>(),
        "dest": crate::home_relative(&dest),
        "gated": card.meta.gated,
    });
    // Free disk changes between the preview and the run, so it is checked
    // here rather than hashed into the preview.
    if a.dry_run {
        return Ok(Done::Preview(preview));
    }
    confirm(a, &preview)?;
    if free > 0 && free < total {
        bail!("not enough disk: {total} bytes needed, {free} free");
    }
    let key = format!("{repo}@{}", card.revision);
    b.downloads.lock().unwrap().insert(
        key.clone(),
        Download {
            repo: repo.clone(),
            file: String::new(),
            bytes: 0,
            total,
            state: "downloading".into(),
            error: String::new(),
        },
    );
    let b2 = b.clone();
    let k2 = key.clone();
    let progress: download::Progress = Arc::new(move |done, total| {
        if let Some(d) = b2.downloads.lock().unwrap().get_mut(&k2) {
            d.bytes = done;
            d.total = total;
        }
    });
    up.line(format!(
        "pulling {} files, {} bytes into {}",
        files.len(),
        total,
        crate::home_relative(&dest)
    ));
    up.state("running", "download", 0).await;
    let cancel = Arc::new(AtomicBool::new(false));
    let pull = hub.pull(&repo, &card.revision, &files, &dest, progress, cancel);
    tokio::pin!(pull);
    let res = loop {
        tokio::select! {
            r = &mut pull => break r,
            _ = tokio::time::sleep(Duration::from_secs(5)) => {
                let pct = b.downloads.lock().unwrap().get(&key).map(|d| (d.bytes * 100).checked_div(d.total).unwrap_or(0) as u32).unwrap_or(0);
                up.state("running", "download", pct.min(99)).await;
            }
        }
    };
    match res {
        Ok(n) => {
            if let Some(d) = b.downloads.lock().unwrap().get_mut(&key) {
                d.state = "done".into();
                d.bytes = n;
            }
            let _ = b.audit.record(
                Fact::new("broker.model_pulled")
                    .with("repo", &repo)
                    .with("revision", &card.revision)
                    .with("bytes", n)
                    .with("files", files.len()),
            );
            let local = art
                .files
                .iter()
                .find(|f| f.name.ends_with(".gguf") && !f.name.contains("mmproj"))
                .map(|f| dest.join(&f.name))
                .unwrap_or(dest.clone());
            Ok(Done::Result(
                json!({"key": key, "bytes": n, "path": local.display().to_string()}),
            ))
        }
        Err(e) => {
            if let Some(d) = b.downloads.lock().unwrap().get_mut(&key) {
                d.state = "failed".into();
                d.error = format!("{e:#}").chars().take(200).collect();
            }
            Err(e)
        }
    }
}

/// Fixed install routes. A container runtime pulls the image the profile
/// names (from a fixed registry list); vLLM native goes into a venv the
/// broker owns with `uv`; everything else is a command for a person.
async fn runtime_install(b: &Arc<Broker>, a: &pb::HostAction, up: &mut Updater) -> Result<Done> {
    let rt = Runtime::parse(param(a, "runtime")).ok_or_else(|| anyhow!("unknown runtime"))?;
    let runner = param(a, "runner");
    let (program, args): (String, Vec<String>) = if runner == "container" {
        let engine = param(a, "engine");
        if !matches!(engine, "podman" | "docker") {
            bail!("engine must be podman or docker");
        }
        let image = match rt {
            Runtime::VllmRocm => "docker.io/rocm/vllm:latest",
            Runtime::VllmCpu => "public.ecr.aws/q9t5s3a7/vllm-cpu-release-repo:latest",
            Runtime::VllmCuda => "docker.io/vllm/vllm-openai:latest",
            Runtime::Ollama => "docker.io/ollama/ollama:latest",
            Runtime::LlamaServer => "ghcr.io/ggml-org/llama.cpp:server-vulkan",
            _ => bail!("no container image for {}", rt.id()),
        };
        let e = crate::probe::which(engine).ok_or_else(|| anyhow!("{engine} is not installed"))?;
        (e.display().to_string(), vec!["pull".into(), image.into()])
    } else if rt.is_vllm() {
        let Some(uv) = crate::probe::which("uv") else {
            return Ok(Done::Human {
                command: "curl -LsSf https://astral.sh/uv/install.sh | sh".into(),
                reason: "needs_root",
            });
        };
        let venv = b.paths.root.join("runtimes").join(rt.id());
        let index = match rt {
            Runtime::VllmCpu => vec![
                "--extra-index-url".to_string(),
                "https://download.pytorch.org/whl/cpu".into(),
                "--index-strategy".into(),
                "unsafe-best-match".into(),
            ],
            Runtime::VllmRocm => vec![
                "--extra-index-url".to_string(),
                "https://download.pytorch.org/whl/rocm6.4".into(),
                "--index-strategy".into(),
                "unsafe-best-match".into(),
            ],
            _ => vec![],
        };
        let mut args = vec![
            "pip".to_string(),
            "install".into(),
            "--python".into(),
            venv.join("bin/python").display().to_string(),
        ];
        args.extend(index);
        args.push("vllm".into());
        if a.dry_run {
            return Ok(Done::Preview(
                json!({"steps": [format!("{} venv --python 3.12 {}", uv.display(), venv.display()), format!("{} {}", uv.display(), args.join(" "))], "runtime": rt.id()}),
            ));
        }
        let preview = json!({"steps": [format!("{} venv --python 3.12 {}", uv.display(), venv.display()), format!("{} {}", uv.display(), args.join(" "))], "runtime": rt.id()});
        confirm(a, &preview)?;
        run_logged(
            b,
            up,
            &uv.display().to_string(),
            &[
                "venv".into(),
                "--python".into(),
                "3.12".into(),
                venv.display().to_string(),
            ],
        )
        .await?;
        run_logged(b, up, &uv.display().to_string(), &args).await?;
        return Ok(Done::Result(
            json!({"runtime": rt.id(), "path": crate::home_relative(&venv.join("bin/vllm"))}),
        ));
    } else {
        let cmd = match rt {
            Runtime::LlamaServer => "brew install llama.cpp",
            Runtime::Ollama => "curl -fsSL https://ollama.com/install.sh | sh",
            Runtime::Lmstudio => "see https://lmstudio.ai/download",
            Runtime::Litellm => "uv tool install 'litellm[proxy]'",
            _ => bail!("{} has no install route", rt.id()),
        };
        return Ok(Done::Human {
            command: cmd.into(),
            reason: "needs_root",
        });
    };
    let preview = json!({"steps": [format!("{program} {}", args.join(" "))], "runtime": rt.id()});
    if a.dry_run {
        return Ok(Done::Preview(preview));
    }
    confirm(a, &preview)?;
    run_logged(b, up, &program, &args).await?;
    Ok(Done::Result(
        json!({"runtime": rt.id(), "runner": "container"}),
    ))
}

async fn run_logged(
    b: &Arc<Broker>,
    up: &mut Updater,
    program: &str,
    args: &[String],
) -> Result<()> {
    use tokio::io::AsyncBufReadExt;
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .env_clear()
        .envs(crate::supervisor::scrubbed_env())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().with_context(|| format!("spawn {program}"))?;
    let mut out = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let mut err = tokio::io::BufReader::new(child.stderr.take().unwrap()).lines();
    let (mut o_done, mut e_done) = (false, false);
    while !(o_done && e_done) {
        tokio::select! {
            l = out.next_line(), if !o_done => match l { Ok(Some(l)) => { b.logs.info("install", &l); up.line(l); } _ => o_done = true },
            l = err.next_line(), if !e_done => match l { Ok(Some(l)) => { b.logs.info("install", &l); up.line(l); } _ => e_done = true },
        }
    }
    let st = child.wait().await?;
    if !st.success() {
        bail!("{program} exited with {}", st.code().unwrap_or(-1));
    }
    Ok(())
}

/// The specs survive a broker restart (keys are hashes, never values, and
/// no token is kept), so a restarted broker brings its servers back.
pub fn save_specs(b: &Broker) {
    let specs = b.specs.lock().unwrap();
    let v: Vec<Value> = specs
        .values()
        .map(|s| json!({"provider_id": s.provider_id, "profile": s.profile, "managed": s.managed, "attach_url": s.attach_url, "key_hashes": s.key_hashes}))
        .collect();
    if let Ok(data) = serde_json::to_vec_pretty(&v) {
        let _ = crate::identity::write_private(&b.paths.servers(), &data);
    }
}

pub fn load_specs(b: &Broker) -> Vec<ServerSpec> {
    let Ok(data) = std::fs::read(b.paths.servers()) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_slice::<Vec<Value>>(&data) else {
        return Vec::new();
    };
    v.into_iter()
        .filter_map(|e| {
            let profile: LaunchProfile = serde_json::from_value(e["profile"].clone()).ok()?;
            profile.validate().ok()?;
            let provider_id = checked_provider(e["provider_id"].as_str()?)
                .ok()?
                .to_string();
            let keys: Vec<String> = e["key_hashes"]
                .as_array()?
                .iter()
                .filter_map(|k| k.as_str().map(String::from))
                .collect();
            Some(ServerSpec {
                provider_id,
                profile,
                managed: e["managed"].as_bool().unwrap_or(true),
                attach_url: e["attach_url"].as_str().map(String::from),
                key_hashes: checked_keys(&keys.join(",")).ok()?,
                hf_token: None,
            })
        })
        .collect()
}

/// Unused runner guard: a container profile names an image from the fixed
/// registry list only.
pub fn container_allowed(r: &Runner) -> bool {
    match r {
        Runner::Native => true,
        Runner::Container { engine, image } => {
            matches!(engine.as_str(), "podman" | "docker")
                && [
                    "docker.io/rocm/",
                    "docker.io/vllm/",
                    "docker.io/ollama/",
                    "ghcr.io/ggml-org/",
                    "public.ecr.aws/q9t5s3a7/",
                ]
                .iter()
                .any(|p| image.starts_with(p))
        }
    }
}

pub type Specs = HashMap<String, ServerSpec>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_are_checked() {
        assert!(checked_provider("gemma-4-e4b").is_ok());
        assert!(checked_provider("../x").is_err());
        assert!(checked_keys(&"a".repeat(64)).is_ok());
        assert!(checked_keys("abc").is_err());
        assert_eq!(checked_keys("").unwrap().len(), 0);
        assert!(check_attach_url("http://127.0.0.1:8000/v1").is_ok());
        assert!(check_attach_url("http://192.168.1.4:8000").is_ok());
        assert!(check_attach_url("http://example.com").is_err());
        assert!(check_attach_url("http://u:p@127.0.0.1").is_err());
        assert!(check_attach_url("file:///etc").is_err());
        assert_eq!(class_of("model_pull"), Some(Class::Provision));
        assert_eq!(class_of("shell_exec"), None);
        assert!(container_allowed(&Runner::Container {
            engine: "podman".into(),
            image: "docker.io/rocm/vllm:latest".into()
        }));
        assert!(!container_allowed(&Runner::Container {
            engine: "podman".into(),
            image: "evil.io/x".into()
        }));
    }

    #[test]
    fn preview_hash_must_match() {
        let p = json!({"a": 1});
        let mut a = pb::HostAction {
            preview_sha256: sha_hex(&p.to_string()),
            ..Default::default()
        };
        assert!(confirm(&a, &p).is_ok());
        a.preview_sha256 = "00".into();
        assert!(confirm(&a, &p).is_err());
    }
}
