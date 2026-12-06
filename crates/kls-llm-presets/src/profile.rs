//! Launch profiles: a saved way to serve one model on one runtime.
//!
//! A provider points at a model card and an active profile. Switching the
//! active profile stops one server and starts another, and the served model
//! name stays the same, so clients (belai profiles, grants) never change.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::preset::{FieldKind, FieldTarget, Runtime, check_value};
use crate::sandbox::BwrapSpec;

/// Where the weights come from, as the runtime is told.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ModelSource {
    /// A file or snapshot directory already on the broker's disk (what a
    /// `model_pull` leaves behind). The broker prefers this: the server then
    /// runs offline.
    Local { path: String },
    /// A Hugging Face repository the runtime fetches itself
    /// (`llama-server -hf repo:quant`, `vllm serve repo`).
    Hf {
        repo: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<String>,
        /// GGUF quant tag (`Q4_K_M`) or file name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quant: Option<String>,
    },
    /// An ollama tag (`gemma4:e4b`) or an LM Studio / LiteLLM model id.
    Named { id: String },
}

/// How the runtime process is started.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Runner {
    /// The runtime binary from PATH (or a broker-managed venv).
    #[default]
    Native,
    /// A container engine running a vLLM image.
    Container { engine: String, image: String },
}

/// The optional bubblewrap sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SandboxMode {
    #[default]
    Off,
    Bwrap,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LaunchProfile {
    pub id: String,
    pub name: String,
    /// The model card this profile serves (`repo@revision`), if any.
    #[serde(default)]
    pub card: Option<String>,
    pub runtime: Runtime,
    #[serde(default)]
    pub runner: Runner,
    pub model: ModelSource,
    /// Field values keyed by [`crate::FieldSpec::key`].
    #[serde(default)]
    pub values: BTreeMap<String, String>,
    /// Extra flags, each checked against the preset's `extra_flags`.
    #[serde(default)]
    pub extra_args: Vec<String>,
    /// Extra environment for the server.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub sandbox: SandboxMode,
    /// The profile Keleustes picks for this card when nothing else says.
    #[serde(default)]
    pub preferred: bool,
    /// The name clients ask for; the same across every profile of a card.
    pub served_model_name: String,
    /// Short notes shown as tags, such as "experimental on this GPU".
    #[serde(default)]
    pub labels: Vec<String>,
}

/// Where the broker will run the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanContext {
    pub host: String,
    pub port: u16,
    /// Present when the profile asks for the sandbox: what to bind.
    pub sandbox: Option<BwrapSpec>,
    /// The broker's Hugging Face cache (its `HF_HOME`). A container that
    /// downloads a model itself mounts it, so the snapshot outlives `--rm`.
    pub hf_cache: Option<String>,
}

impl PlanContext {
    pub fn loopback(port: u16) -> Self {
        PlanContext {
            host: "127.0.0.1".into(),
            port,
            sandbox: None,
            hf_cache: None,
        }
    }
}

/// Where a container keeps the mounted Hugging Face cache.
pub const CONTAINER_HF_HOME: &str = "/root/.cache/huggingface";

/// The validated command the broker runs, and what to probe.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchPlan {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// A command run (and awaited) before the server, such as `lms load`.
    pub preload: Option<Vec<String>>,
    pub host: String,
    pub port: u16,
    pub health_path: String,
    pub models_path: String,
    pub served_model_name: String,
    /// Concurrent requests the server accepts, when the profile says.
    pub concurrency: Option<u32>,
    pub sandboxed: bool,
}

impl LaunchPlan {
    /// The command as one shell-quoted line, for the UI preview.
    pub fn display(&self) -> String {
        let mut parts: Vec<String> = self
            .env
            .iter()
            .map(|(k, v)| format!("{k}={}", quote(v)))
            .collect();
        parts.push(quote(&self.program));
        parts.extend(self.args.iter().map(|a| quote(a)));
        parts.join(" ")
    }

    pub fn base_url(&self) -> String {
        format!("http://{}:{}/v1", self.host, self.port)
    }
}

fn quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@,+%".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// Environment names a profile may never set: they change what program
/// runs or what it loads.
const RESERVED_ENV: &[&str] = &[
    "PATH",
    "LD_PRELOAD",
    "LD_AUDIT",
    "DYLD_INSERT_LIBRARIES",
    "PYTHONSTARTUP",
    "PYTHONPATH",
    "BASH_ENV",
    "ENV",
    "HOME",
];

fn valid_env_name(k: &str) -> bool {
    let mut c = k.chars();
    matches!(c.next(), Some('A'..='Z' | '_'))
        && c.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        && k.len() <= 64
}

fn valid_served_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.:/@".contains(c))
        && !s.starts_with('-')
}

impl LaunchProfile {
    /// Every check a profile must pass before it is saved or run.
    /// Whether bwrap works is the host's fact, checked when the server
    /// starts, so a sandboxed profile is checked here as if unsandboxed.
    pub fn validate(&self) -> Result<()> {
        let mut p = self.clone();
        p.sandbox = SandboxMode::Off;
        p.plan(&PlanContext::loopback(self.runtime.preset().default_port))
            .map(|_| ())
    }

    /// Builds the launch plan. Every field value, extra flag and env name is
    /// checked here; nothing reaches the argv unchecked.
    pub fn plan(&self, ctx: &PlanContext) -> Result<LaunchPlan> {
        let preset = self.runtime.preset();
        if !valid_served_name(&self.served_model_name) {
            bail!(
                "served model name {:?} must be 1-128 of A-Z a-z 0-9 - _ . : / @",
                self.served_model_name
            );
        }
        if ctx.host.is_empty()
            || ctx.host.starts_with('-')
            || ctx.host.chars().any(|c| c.is_whitespace())
        {
            bail!("bad listen host");
        }
        if self.sandbox == SandboxMode::Bwrap
            && ctx.sandbox.is_none()
            && self.runtime != Runtime::Custom
        {
            // The broker passes a spec only when bwrap works; never run bare
            // when a sandbox was asked for.
            bail!(
                "this profile asks for the bubblewrap sandbox, which is not available on this host"
            );
        }

        let mut flags: Vec<String> = Vec::new();
        let mut env: BTreeMap<String, String> = BTreeMap::new();
        let mut concurrency = None;
        let mut internal: BTreeMap<&str, String> = BTreeMap::new();
        for (k, raw) in &self.values {
            let Some(spec) = preset.field(k) else {
                if preset.verified {
                    bail!("{} does not take a {k:?} field", preset.label);
                }
                continue;
            };
            let v = check_value(spec, raw).map_err(anyhow::Error::msg)?;
            if Some(spec.key) == preset.concurrency_field {
                concurrency = v.parse::<u32>().ok();
            }
            match spec.target {
                FieldTarget::Flag(flag) => match spec.kind {
                    FieldKind::Bool => {
                        if v == "true" {
                            flags.push(flag.to_string());
                        }
                    }
                    _ => {
                        if !v.is_empty() {
                            flags.push(flag.to_string());
                            flags.push(v);
                        }
                    }
                },
                FieldTarget::Env(name) => {
                    if !v.is_empty() {
                        let v = if matches!(spec.kind, FieldKind::Bool) {
                            if v == "true" { "1".into() } else { "0".into() }
                        } else {
                            v
                        };
                        env.insert(name.to_string(), v);
                    }
                }
                FieldTarget::Internal => {
                    internal.insert(spec.key, v);
                }
            }
        }

        let extra = self.checked_extra_args(preset.extra_flags, preset.verified)?;

        for (k, v) in &self.env {
            if !valid_env_name(k) || RESERVED_ENV.contains(&k.as_str()) {
                bail!("environment variable {k:?} cannot be set by a profile");
            }
            if v.chars().any(|c| c.is_control()) || v.len() > 4096 {
                bail!("environment variable {k} has a bad value");
            }
            env.insert(k.clone(), v.clone());
        }

        let port = ctx.port.to_string();
        let served = self.served_model_name.clone();
        let mut program: String;
        let (mut args, mut preload): (Vec<String>, Option<Vec<String>>) = (Vec::new(), None);
        let mut health = preset.health_path.to_string();

        match self.runtime {
            Runtime::LlamaServer => {
                program = preset.binary.into();
                match &self.model {
                    ModelSource::Local { path } => {
                        args.extend(["--model".into(), checked_path(path)?])
                    }
                    ModelSource::Hf { repo, quant, .. } => {
                        let r = checked_repo(repo)?;
                        args.push("--hf-repo".into());
                        args.push(match quant {
                            Some(q) => format!("{r}:{}", checked_word(q)?),
                            None => r,
                        });
                    }
                    ModelSource::Named { .. } => {
                        bail!("llama-server needs a local GGUF or a Hugging Face repo")
                    }
                }
                args.extend(["--alias".into(), served.clone()]);
                args.extend(flags);
                args.extend(extra);
                args.extend(["--host".into(), ctx.host.clone(), "--port".into(), port]);
            }
            Runtime::VllmCuda | Runtime::VllmRocm | Runtime::VllmCpu => {
                program = preset.binary.into();
                let model = match &self.model {
                    ModelSource::Local { path } => checked_path(path)?,
                    ModelSource::Hf { repo, .. } => checked_repo(repo)?,
                    ModelSource::Named { .. } => {
                        bail!("vLLM needs a local snapshot or a Hugging Face repo")
                    }
                };
                if let ModelSource::Hf {
                    revision: Some(rev),
                    ..
                } = &self.model
                    && !self.values.contains_key("revision")
                {
                    flags.extend(["--revision".into(), checked_word(rev)?]);
                }
                args.extend([
                    "serve".into(),
                    model,
                    "--served-model-name".into(),
                    served.clone(),
                ]);
                args.extend(flags);
                args.extend(extra);
                args.extend(["--host".into(), ctx.host.clone(), "--port".into(), port]);
                if self.runtime == Runtime::VllmCpu {
                    env.entry("VLLM_TARGET_DEVICE".into())
                        .or_insert_with(|| "cpu".into());
                }
            }
            Runtime::Ollama => {
                program = preset.binary.into();
                args.push("serve".into());
                env.insert("OLLAMA_HOST".into(), format!("{}:{}", ctx.host, ctx.port));
                match &self.model {
                    ModelSource::Named { id } => {
                        checked_word(id)?;
                    }
                    _ => bail!("ollama serves a model tag (Named)"),
                }
            }
            Runtime::Litellm => {
                program = preset.binary.into();
                args.extend(flags);
                args.extend(extra);
                args.extend(["--host".into(), ctx.host.clone(), "--port".into(), port]);
            }
            Runtime::Lmstudio => {
                program = preset.binary.into();
                let id = match &self.model {
                    ModelSource::Named { id } => checked_word(id)?,
                    ModelSource::Local { path } => checked_path(path)?,
                    ModelSource::Hf { repo, .. } => checked_repo(repo)?,
                };
                let mut load = vec![
                    program.clone(),
                    "load".into(),
                    id,
                    "--identifier".into(),
                    served.clone(),
                    "--yes".into(),
                ];
                if let Some(c) = internal.get("context_length") {
                    load.extend(["--context-length".into(), c.clone()]);
                }
                if let Some(g) = internal.get("gpu") {
                    load.extend(["--gpu".into(), g.clone()]);
                }
                preload = Some(load);
                args.extend(["server".into(), "start".into(), "--port".into(), port]);
            }
            Runtime::Custom => {
                let bin = internal.get("binary").cloned().unwrap_or_default();
                if bin.is_empty() || bin.starts_with('-') {
                    bail!("a custom profile needs a program");
                }
                program = bin;
                let model = match &self.model {
                    ModelSource::Local { path } => path.clone(),
                    ModelSource::Hf { repo, .. } => repo.clone(),
                    ModelSource::Named { id } => id.clone(),
                };
                let raw = internal.get("args").cloned().unwrap_or_default();
                args = split_args(&raw)
                    .into_iter()
                    .map(|a| {
                        a.replace("{host}", &ctx.host)
                            .replace("{port}", &port)
                            .replace("{model}", &model)
                    })
                    .collect();
                args.extend(self.extra_args.iter().cloned());
                if let Some(h) = internal.get("health_path").filter(|h| h.starts_with('/')) {
                    health = h.clone();
                }
            }
        }

        if let Runner::Container { engine, image } = &self.runner {
            if !self.runtime.is_vllm() {
                bail!("only vLLM profiles run in a container");
            }
            if !matches!(engine.as_str(), "podman" | "docker") {
                bail!("container engine must be podman or docker");
            }
            let image = checked_image(image)?;
            let mut c: Vec<String> = vec!["run".into(), "--rm".into(), "--init".into()];
            c.extend([
                "--name".into(),
                format!("kls-{}", served.replace(['/', ':', '@'], "-")),
            ]);
            c.extend([
                "-p".into(),
                format!("{}:{}:{}", ctx.host, ctx.port, ctx.port),
            ]);
            match self.runtime {
                Runtime::VllmRocm => c.extend(
                    [
                        "--device",
                        "/dev/kfd",
                        "--device",
                        "/dev/dri",
                        "--group-add",
                        "video",
                        "--ipc",
                        "host",
                    ]
                    .map(String::from),
                ),
                Runtime::VllmCuda => c.extend(["--gpus", "all", "--ipc", "host"].map(String::from)),
                // The CPU engine's workers share tensors through /dev/shm, and
                // an engine's default 64 MiB is too small for vLLM to start. A
                // sized shm keeps the host's IPC namespace out of the container.
                Runtime::VllmCpu => c.extend(["--shm-size", "4g"].map(String::from)),
                _ => {}
            }
            match &self.model {
                ModelSource::Local { path } => {
                    c.extend(["-v".into(), format!("{path}:{path}:ro")]);
                }
                // vLLM downloads the snapshot itself: into the broker's cache,
                // not the container's own layer that --rm throws away on every
                // restart. The token is named, not valued, so the engine copies
                // it from its own environment and it never reaches the argv.
                ModelSource::Hf { .. } => {
                    if let Some(cache) = ctx.hf_cache.as_deref().filter(|c| c.starts_with('/')) {
                        c.extend([
                            "-v".into(),
                            format!("{cache}:{CONTAINER_HF_HOME}"),
                            "-e".into(),
                            format!("HF_HOME={CONTAINER_HF_HOME}"),
                        ]);
                    }
                    c.extend(["-e".into(), "HF_TOKEN".into()]);
                }
                _ => {}
            }
            for (k, v) in &env {
                c.extend(["-e".into(), format!("{k}={v}")]);
            }
            c.extend(["--entrypoint".into(), "vllm".into(), image]);
            // Inside the container the server listens on every interface of
            // the container's own network; the -p mapping above keeps it on
            // the chosen host address.
            let mut inner = args.clone();
            if let Some(i) = inner.iter().position(|a| a == "--host") {
                inner[i + 1] = "0.0.0.0".into();
            }
            c.extend(inner);
            program = engine.clone();
            args = c;
            env.clear();
        }

        let mut sandboxed = false;
        if self.sandbox == SandboxMode::Bwrap
            && let Some(spec) = &ctx.sandbox
        {
            if matches!(self.runner, Runner::Container { .. }) {
                bail!("a container profile cannot also use the bubblewrap sandbox");
            }
            let mut wrapped = spec.args(self.runtime);
            wrapped.push(program);
            wrapped.extend(args);
            program = spec.bwrap.clone();
            args = wrapped;
            sandboxed = true;
        }

        Ok(LaunchPlan {
            program,
            args,
            env: env.into_iter().collect(),
            preload,
            host: ctx.host.clone(),
            port: ctx.port,
            health_path: health,
            models_path: preset.models_path.into(),
            served_model_name: served,
            concurrency,
            sandboxed,
        })
    }

    fn checked_extra_args(&self, allowed: &[&str], verified: bool) -> Result<Vec<String>> {
        if !verified {
            return Ok(Vec::new()); // custom profiles splice extra_args themselves
        }
        let mut out = Vec::new();
        let mut it = self.extra_args.iter().peekable();
        while let Some(a) = it.next() {
            let (flag, inline) = match a.split_once('=') {
                Some((f, v)) => (f, Some(v)),
                None => (a.as_str(), None),
            };
            if !allowed.contains(&flag) {
                bail!("extra flag {flag:?} is not allowed for this runtime");
            }
            out.push(flag.to_string());
            let value = match inline {
                Some(v) => Some(v.to_string()),
                None => match it.peek() {
                    Some(n) if !n.starts_with("--") => it.next().cloned(),
                    _ => None,
                },
            };
            if let Some(v) = value {
                if v.chars().any(|c| c.is_control()) || v.len() > 1024 {
                    bail!("extra flag {flag} has a bad value");
                }
                out.push(v);
            }
        }
        Ok(out)
    }
}

fn checked_path(p: &str) -> Result<String> {
    if p.is_empty() || p.starts_with('-') || p.chars().any(|c| c.is_control()) || p.len() > 1024 {
        bail!("bad model path");
    }
    Ok(p.to_string())
}

/// `owner/name`, the shape Hugging Face repository ids take.
pub fn checked_repo(r: &str) -> Result<String> {
    let ok = |s: &str| {
        !s.is_empty()
            && s.len() <= 96
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
            && !s.starts_with(['-', '.'])
    };
    match r.split_once('/') {
        Some((o, n)) if ok(o) && ok(n) => Ok(r.to_string()),
        _ => bail!("{r:?} is not a Hugging Face repository id (owner/name)"),
    }
}

fn checked_word(w: &str) -> Result<String> {
    if w.is_empty()
        || w.len() > 128
        || w.starts_with('-')
        || !w
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.:/@".contains(c))
    {
        bail!("{w:?} is not a valid model id");
    }
    Ok(w.to_string())
}

fn checked_image(i: &str) -> Result<String> {
    if i.is_empty()
        || i.len() > 256
        || i.starts_with('-')
        || !i
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.:/@".contains(c))
    {
        bail!("{i:?} is not a container image reference");
    }
    Ok(i.to_string())
}

/// Splits an argument string on whitespace, honouring single and double
/// quotes. No other shell syntax is interpreted.
pub fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut any = false;
    for c in s.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                any = true;
            }
            None if c.is_whitespace() => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            None => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sandboxed_profile_validates_but_never_plans_bare() {
        let mut p = crate::seeds::all().into_iter().next().unwrap();
        p.sandbox = SandboxMode::Bwrap;
        p.validate().unwrap();
        assert!(p.plan(&PlanContext::loopback(8080)).is_err());
    }

    fn vals(kv: &[(&str, &str)]) -> BTreeMap<String, String> {
        kv.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn qwen_vllm() -> LaunchProfile {
        LaunchProfile {
            id: "qwen".into(),
            name: "Qwen AWQ on vLLM".into(),
            card: None,
            runtime: Runtime::VllmCuda,
            runner: Runner::Native,
            model: ModelSource::Hf {
                repo: "Qwen/Qwen3.8-27B-AWQ".into(),
                revision: None,
                quant: None,
            },
            values: vals(&[
                ("quantization", "awq_marlin"),
                ("dtype", "float16"),
                ("gpu_memory_utilization", "0.92"),
                ("max_model_len", "4096"),
                ("max_num_seqs", "16"),
                ("enable_prefix_caching", "true"),
            ]),
            extra_args: vec![],
            env: BTreeMap::new(),
            sandbox: SandboxMode::Off,
            preferred: true,
            served_model_name: "Qwen/Qwen3.8-27B-AWQ".into(),
            labels: vec![],
        }
    }

    #[test]
    fn the_users_vllm_command_is_reproduced() {
        let plan = qwen_vllm()
            .plan(&PlanContext {
                host: "0.0.0.0".into(),
                port: 8000,
                sandbox: None,
                hf_cache: None,
            })
            .unwrap();
        assert_eq!(
            plan.display(),
            "vllm serve Qwen/Qwen3.8-27B-AWQ --served-model-name Qwen/Qwen3.8-27B-AWQ --dtype float16 --enable-prefix-caching \
             --gpu-memory-utilization 0.92 --max-model-len 4096 --max-num-seqs 16 --quantization awq_marlin --host 0.0.0.0 --port 8000"
        );
        assert_eq!(plan.concurrency, Some(16));
        assert_eq!(plan.base_url(), "http://0.0.0.0:8000/v1");
    }

    #[test]
    fn unknown_fields_flags_and_env_are_refused() {
        let mut p = qwen_vllm();
        p.values.insert("ctx_size".into(), "4096".into());
        assert!(p.validate().is_err());

        let mut p = qwen_vllm();
        p.extra_args = vec!["--api-key".into(), "x".into()];
        assert!(p.validate().is_err());
        p.extra_args = vec![
            "--seed=7".into(),
            "--block-size".into(),
            "16".into(),
            "--enable-chunked-prefill".into(),
        ];
        let plan = p.plan(&PlanContext::loopback(8000)).unwrap();
        assert!(plan.args.windows(2).any(|w| w == ["--seed", "7"]));
        assert!(plan.args.windows(2).any(|w| w == ["--block-size", "16"]));

        let mut p = qwen_vllm();
        p.env.insert("LD_PRELOAD".into(), "/tmp/x.so".into());
        assert!(p.validate().is_err());
        let mut p = qwen_vllm();
        p.env.insert("lower".into(), "x".into());
        assert!(p.validate().is_err());

        let mut p = qwen_vllm();
        p.served_model_name = "--evil".into();
        assert!(p.validate().is_err());
    }

    #[test]
    fn vllm_cpu_sets_the_target_device_and_rocm_its_override() {
        let mut p = qwen_vllm();
        p.runtime = Runtime::VllmCpu;
        p.values = vals(&[("dtype", "bfloat16"), ("cpu_kvcache_space", "16")]);
        let plan = p.plan(&PlanContext::loopback(8000)).unwrap();
        assert!(
            plan.env
                .contains(&("VLLM_TARGET_DEVICE".into(), "cpu".into()))
        );
        assert!(
            plan.env
                .contains(&("VLLM_CPU_KVCACHE_SPACE".into(), "16".into()))
        );

        p.runtime = Runtime::VllmRocm;
        p.values = vals(&[
            ("quantization", "awq"),
            ("hsa_override_gfx_version", "11.0.0"),
        ]);
        let plan = p.plan(&PlanContext::loopback(8000)).unwrap();
        assert!(
            plan.env
                .contains(&("HSA_OVERRIDE_GFX_VERSION".into(), "11.0.0".into()))
        );
        assert!(!plan.env.iter().any(|(k, _)| k == "VLLM_TARGET_DEVICE"));
    }

    #[test]
    fn container_runner_maps_devices_and_keeps_the_port_on_the_host_address() {
        let mut p = qwen_vllm();
        p.runtime = Runtime::VllmRocm;
        p.runner = Runner::Container {
            engine: "podman".into(),
            image: "docker.io/rocm/vllm:latest".into(),
        };
        let plan = p.plan(&PlanContext::loopback(8001)).unwrap();
        assert_eq!(plan.program, "podman");
        let line = plan.display();
        assert!(line.contains("-p 127.0.0.1:8001:8001"), "{line}");
        assert!(
            line.contains("--device /dev/kfd --device /dev/dri"),
            "{line}"
        );
        assert!(
            line.contains(
                "--entrypoint vllm docker.io/rocm/vllm:latest serve Qwen/Qwen3.8-27B-AWQ"
            ),
            "{line}"
        );
        assert!(line.contains("--host 0.0.0.0 --port 8001"), "{line}");
        assert!(plan.env.is_empty());

        // CPU gets a sized /dev/shm (vLLM refuses to start in 64 MiB), no devices.
        p.runtime = Runtime::VllmCpu;
        p.runner = Runner::Container {
            engine: "podman".into(),
            image: "vllm-cpu".into(),
        };
        let line = p.plan(&PlanContext::loopback(8001)).unwrap().display();
        assert!(line.contains("--shm-size 4g"), "{line}");
        assert!(
            !line.contains("/dev/kfd") && !line.contains("--ipc"),
            "{line}"
        );

        // A model the container downloads lands in the broker's cache, which
        // outlives --rm; the token is passed by name, never by value.
        let mut ctx = PlanContext::loopback(8001);
        ctx.hf_cache = Some("/srv/broker/cache/huggingface".into());
        let line = p.plan(&ctx).unwrap().display();
        assert!(
            line.contains("-v /srv/broker/cache/huggingface:/root/.cache/huggingface -e HF_HOME=/root/.cache/huggingface -e HF_TOKEN "),
            "{line}"
        );
        assert!(!line.contains("HF_TOKEN="), "{line}");
        let mut local = p.clone();
        local.model = ModelSource::Local {
            path: "/srv/models/qwen".into(),
        };
        let line = local.plan(&ctx).unwrap().display();
        assert!(
            line.contains("-v /srv/models/qwen:/srv/models/qwen:ro"),
            "{line}"
        );
        assert!(
            !line.contains("HF_HOME") && !line.contains("HF_TOKEN"),
            "{line}"
        );

        p.runner = Runner::Container {
            engine: "sh".into(),
            image: "x".into(),
        };
        assert!(p.validate().is_err());
    }

    #[test]
    fn ollama_and_lmstudio_plans() {
        let p = LaunchProfile {
            id: "o".into(),
            name: "o".into(),
            card: None,
            runtime: Runtime::Ollama,
            runner: Runner::Native,
            model: ModelSource::Named {
                id: "gemma4:e4b".into(),
            },
            values: vals(&[("num_parallel", "4"), ("flash_attention", "true")]),
            extra_args: vec![],
            env: BTreeMap::new(),
            sandbox: SandboxMode::Off,
            preferred: false,
            served_model_name: "gemma4:e4b".into(),
            labels: vec![],
        };
        let plan = p.plan(&PlanContext::loopback(11434)).unwrap();
        assert_eq!(plan.args, ["serve"]);
        assert!(
            plan.env
                .contains(&("OLLAMA_HOST".into(), "127.0.0.1:11434".into()))
        );
        assert!(
            plan.env
                .contains(&("OLLAMA_FLASH_ATTENTION".into(), "1".into()))
        );
        assert_eq!(plan.concurrency, Some(4));

        let mut l = p.clone();
        l.runtime = Runtime::Lmstudio;
        l.values = vals(&[("context_length", "32768"), ("gpu", "max")]);
        let plan = l.plan(&PlanContext::loopback(1234)).unwrap();
        assert_eq!(plan.args, ["server", "start", "--port", "1234"]);
        assert_eq!(
            plan.preload.unwrap(),
            [
                "lms",
                "load",
                "gemma4:e4b",
                "--identifier",
                "gemma4:e4b",
                "--yes",
                "--context-length",
                "32768",
                "--gpu",
                "max"
            ]
        );
    }

    #[test]
    fn custom_profiles_take_any_argument_and_fill_placeholders() {
        let p = LaunchProfile {
            id: "c".into(),
            name: "c".into(),
            card: None,
            runtime: Runtime::Custom,
            runner: Runner::Native,
            model: ModelSource::Local {
                path: "/m/x.gguf".into(),
            },
            values: vals(&[
                ("binary", "my-server"),
                (
                    "args",
                    "--listen {host}:{port} --weights '{model}' --anything",
                ),
                ("anything_else", "ok"),
            ]),
            extra_args: vec!["--more".into()],
            env: BTreeMap::new(),
            sandbox: SandboxMode::Off,
            preferred: false,
            served_model_name: "x".into(),
            labels: vec![],
        };
        let plan = p.plan(&PlanContext::loopback(9000)).unwrap();
        assert_eq!(plan.program, "my-server");
        assert_eq!(
            plan.args,
            [
                "--listen",
                "127.0.0.1:9000",
                "--weights",
                "/m/x.gguf",
                "--anything",
                "--more"
            ]
        );
    }

    #[test]
    fn split_args_honours_quotes() {
        assert_eq!(
            split_args(r#"a "b c" 'd e' '' f"#),
            ["a", "b c", "d e", "", "f"]
        );
    }

    #[test]
    fn repo_ids_are_checked() {
        assert!(checked_repo("google/gemma-4-E4B-it").is_ok());
        assert!(checked_repo("../etc").is_err());
        assert!(checked_repo("a/b/c").is_err());
        assert!(checked_repo("-a/b").is_err());
    }
}
