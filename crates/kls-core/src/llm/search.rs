//! Model search for the Local models screen (docs/local-llm.md#find-a-model).
//!
//! Keleustes asks Hugging Face's public model API (no token, no redirects,
//! a 10 s timeout) what matches a few words and a task, folds quantized
//! re-uploads onto the model they come from, and says for each result
//! whether it fits a broker's machine, which variant to download and which
//! server runs it. Everything Hugging Face returns is someone else's text:
//! it is cleaned to one capped line and only ever shown to the user, never
//! sent to a model or into the audit ledger.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::llm::status::{BrokerCaps, BrokerStatus};

const HF: &str = "https://huggingface.co";
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// What a model should do: the search screen's task chips.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Task {
    #[default]
    All,
    Chat,
    Coding,
    Reasoning,
    Vision,
    Embeddings,
    Small,
}

impl Task {
    pub const ALL: [Task; 7] = [
        Task::All,
        Task::Chat,
        Task::Coding,
        Task::Reasoning,
        Task::Vision,
        Task::Embeddings,
        Task::Small,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Task::All => "All",
            Task::Chat => "Chat",
            Task::Coding => "Coding",
            Task::Reasoning => "Reasoning",
            Task::Vision => "Vision",
            Task::Embeddings => "Embeddings",
            Task::Small => "Small and fast",
        }
    }

    /// The API filters this task narrows the request with.
    fn params(self) -> Vec<(&'static str, &'static str)> {
        match self {
            Task::Vision => vec![("pipeline_tag", "image-text-to-text")],
            Task::Embeddings => vec![("filter", "sentence-transformers")],
            Task::All | Task::Small => vec![],
            Task::Chat | Task::Coding | Task::Reasoning => vec![("filter", "conversational")],
        }
    }

    /// Whether a result matches beyond what the API filtered.
    fn keeps(self, h: &Hit) -> bool {
        let words = format!("{} {}", h.repo, h.tags.join(" ")).to_ascii_lowercase();
        match self {
            Task::Coding => ["code", "coder", "programming"]
                .iter()
                .any(|w| words.contains(w)),
            Task::Reasoning => ["reason", "think", "-r1", "qwq", "math"]
                .iter()
                .any(|w| words.contains(w)),
            Task::Small => h.params.is_some_and(|p| p <= 4_000_000_000),
            _ => true,
        }
    }
}

/// One model as the search lists it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Hit {
    /// The Hugging Face repository (`google/gemma-4-E4B-it`).
    pub repo: String,
    /// A readable name derived from the repository (`Gemma 4 E4B`).
    pub name: String,
    pub maker: String,
    /// Parameter count when Hugging Face reports one.
    pub params: Option<u64>,
    pub pipeline: String,
    pub tags: Vec<String>,
    pub license: String,
    pub gated: bool,
    pub downloads: u64,
    pub likes: u64,
    /// Trained context length, read from a GGUF build's metadata.
    pub context: Option<u64>,
    /// Weight formats this repository or a build of it holds: gguf, awq,
    /// gptq, mlx, safetensors.
    pub formats: Vec<String>,
    /// Whether this repository itself holds GGUF files (a folded-in build
    /// does not count).
    pub own_gguf: bool,
    /// Quantized re-uploads folded into this result.
    pub variants: u32,
}

impl Hit {
    pub fn has(&self, format: &str) -> bool {
        self.formats.iter().any(|f| f == format)
    }

    /// Plain words for what the model does, from its pipeline and tags.
    pub fn summary(&self) -> String {
        let mut what = match self.pipeline.as_str() {
            "image-text-to-text" => "Chat and image understanding",
            "any-to-any" => "Chat with images and audio",
            "text-generation" => "Text and chat",
            "feature-extraction" | "sentence-similarity" => "Embeddings for search and retrieval",
            "automatic-speech-recognition" => "Speech to text",
            "text-to-image" => "Image generation (not served by these runtimes)",
            "" => "Model",
            other => other,
        }
        .to_string();
        let t = self.tags.join(" ").to_ascii_lowercase();
        if t.contains("code") || self.repo.to_ascii_lowercase().contains("coder") {
            what.push_str(", tuned for code");
        }
        if t.contains("reasoning") || t.contains("thinking") {
            what.push_str(", with step-by-step reasoning");
        }
        what.push('.');
        what
    }

    /// The tags worth showing: a few task, size and licence words.
    pub fn badges(&self) -> Vec<String> {
        let mut out = Vec::new();
        match self.pipeline.as_str() {
            "image-text-to-text" | "any-to-any" => {
                out.push("chat".into());
                out.push("vision".into());
            }
            "text-generation" => out.push("chat".into()),
            "feature-extraction" | "sentence-similarity" => out.push("embeddings".into()),
            _ => {}
        }
        if let Some(c) = self.context {
            out.push(format!("{}K context", c / 1024));
        }
        for f in ["gguf", "awq", "mlx"] {
            if self.has(f) {
                out.push(f.into());
            }
        }
        if !self.license.is_empty() {
            out.push(self.license.clone());
        }
        if self.gated {
            out.push("gated".into());
        }
        out
    }
}

/// How well a model fits a machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Fit {
    /// Fits in GPU memory with room to spare.
    Easy,
    /// Runs, but on the CPU or squeezed: slow.
    Tight,
    /// Needs more memory than the machine has.
    No,
    /// No linked broker has reported its hardware, or the size is unknown.
    Unknown,
}

impl Fit {
    pub fn label(self) -> &'static str {
        match self {
            Fit::Easy => "fits easily",
            Fit::Tight => "tight fit, slow",
            Fit::No => "needs a bigger machine",
            Fit::Unknown => "size unknown",
        }
    }
}

/// The hardware one broker reported, as the fit check reads it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Machine {
    pub node: String,
    pub name: String,
    pub gpu: Option<(String, String, u64, u64)>,
    pub ram_total: u64,
    pub ram_free: u64,
}

impl Machine {
    /// The best GPU (most free memory) and RAM from a broker's reports.
    pub fn from_broker(node: &str, name: &str, s: &BrokerStatus, c: &BrokerCaps) -> Machine {
        let gpus = if s.gpus.is_empty() { &c.gpus } else { &s.gpus };
        let gpu = gpus
            .iter()
            .filter(|g| g.vram_total > 0)
            .max_by_key(|g| g.vram_free)
            .map(|g| (g.name.clone(), g.backend.clone(), g.vram_free, g.vram_total));
        Machine {
            node: node.into(),
            name: name.into(),
            gpu,
            ram_total: c.ram_bytes,
            ram_free: s.ram_free,
        }
    }

    /// One line about the machine: `Radeon 780M · 31.5 GB free · 60 GB RAM`.
    pub fn line(&self) -> String {
        let mut parts = Vec::new();
        if let Some((name, _, free, _)) = &self.gpu {
            parts.push(name.clone());
            parts.push(format!("{} free", gb(*free)));
        } else {
            parts.push("no GPU found".into());
        }
        if self.ram_total > 0 {
            parts.push(format!("{} RAM", gb(self.ram_total)));
        }
        parts.join(" · ")
    }
}

/// Bytes as a short GB figure (`5.0 GB`, `17 GB`).
pub fn gb(b: u64) -> String {
    // Decimal, as Hugging Face reports file sizes.
    let g = b as f64 / 1e9;
    if g < 10.0 {
        format!("{g:.1} GB")
    } else {
        format!("{g:.0} GB")
    }
}

/// The size of a 4-bit (`Q4_K_M`) build of a model this many parameters,
/// from measured files: Gemma 4 E4B's 8.0B parameters are 4.98 GB.
pub fn q4_bytes(params: u64) -> u64 {
    (params as f64 * 0.62) as u64
}

/// Room a 32K context and the runtime take beside the weights.
const OVERHEAD: u64 = 1_610_612_736;

/// Whether a model of `params` parameters, as a 4-bit build, fits `m`.
pub fn fit(params: Option<u64>, m: Option<&Machine>) -> Fit {
    let (Some(params), Some(m)) = (params, m) else {
        return Fit::Unknown;
    };
    judge(q4_bytes(params), m)
}

/// Weights a GPU that shares system memory (an integrated GPU) still runs
/// at a usable speed: it reads them at RAM bandwidth, so a larger model
/// runs, but slowly.
const SHARED_FAST: u64 = 10_000_000_000;

/// The fit of `weights` bytes plus a context on `m`.
fn judge(weights: u64, m: &Machine) -> Fit {
    let need = weights + OVERHEAD;
    if let Some((_, _, free, total)) = &m.gpu
        && need as f64 <= *free as f64 * 0.85
    {
        let shared = m.ram_total > 0 && total.saturating_mul(2) >= m.ram_total;
        return if shared && weights > SHARED_FAST {
            Fit::Tight
        } else {
            Fit::Easy
        };
    }
    if m.ram_total > 0 && need as f64 <= m.ram_total as f64 * 0.7 {
        return Fit::Tight;
    }
    if m.ram_total == 0 && m.gpu.is_none() {
        return Fit::Unknown;
    }
    Fit::No
}

/// What to download and which server runs it, in plain words.
pub fn recommend(h: &Hit, fit: Fit, m: Option<&Machine>) -> String {
    if matches!(
        h.pipeline.as_str(),
        "feature-extraction" | "sentence-similarity"
    ) {
        return "llama-server with embeddings on, or vLLM".into();
    }
    let size = h
        .params
        .map(|p| format!(", about {}", gb(q4_bytes(p))))
        .unwrap_or_default();
    let backend = m
        .and_then(|m| m.gpu.as_ref())
        .map(|(_, b, _, _)| b.clone())
        .filter(|b| !b.is_empty());
    match fit {
        Fit::Easy => match backend {
            Some(b) => format!(
                "Balanced (Q4_K_M) on llama-server with {}{size}",
                backend_label(&b)
            ),
            None => format!("Balanced (Q4_K_M) on llama-server{size}"),
        },
        Fit::Tight => format!("Balanced (Q4_K_M) on llama-server, part on the CPU{size}"),
        Fit::No => format!("Too large here{size} for the 4-bit build"),
        Fit::Unknown => format!("Balanced (Q4_K_M) on llama-server{size}"),
    }
}

/// A readable name from a repository id: `google/gemma-4-E4B-it` gives
/// `Gemma 4 E4B`, `Qwen/Qwen3.8-27B-AWQ` gives `Qwen3.8 27B AWQ`.
pub fn friendly_name(repo: &str) -> String {
    let leaf = repo.rsplit('/').next().unwrap_or(repo);
    let mut words: Vec<String> = leaf
        .split('-')
        .filter(|w| !w.is_empty())
        .filter(|w| {
            !matches!(
                w.to_ascii_lowercase().as_str(),
                "it" | "instruct" | "chat" | "hf" | "gguf" | "unquantized"
            )
        })
        .map(|w| {
            // Acronyms and quant tags read in capitals: QAT, Q4_0, AWQ.
            let upper = w.to_ascii_uppercase();
            if upper == "QAT"
                || kls_llm_presets::card::gguf_quant(&format!("{w}.gguf")).as_deref()
                    == Some(upper.as_str())
            {
                return upper;
            }
            let mut c = w.chars();
            match c.next() {
                Some(f) if f.is_ascii_lowercase() && w.len() > 2 => {
                    f.to_ascii_uppercase().to_string() + c.as_str()
                }
                _ => w.to_string(),
            }
        })
        .collect();
    if words.is_empty() {
        words.push(leaf.to_string());
    }
    let name = words.join(" ");
    if leaf.to_ascii_lowercase().contains("instruct") && !name.contains("Instruct") {
        return format!("{name} Instruct");
    }
    name
}

/// One line of someone else's text, without control or bidi characters,
/// at most `cap` characters.
fn clean(s: &str, cap: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control() && !matches!(*c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}'))
        .take(cap)
        .collect::<String>()
        .trim()
        .to_string()
}

/// A repository id that is safe to put in a URL path: `owner/name` of
/// `[A-Za-z0-9._-]`.
pub fn valid_repo(s: &str) -> bool {
    let mut parts = s.split('/');
    let ok = |p: Option<&str>| {
        p.is_some_and(|p| {
            !p.is_empty()
                && p.len() <= 96
                && !p.starts_with('.')
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
    };
    ok(parts.next()) && ok(parts.next()) && parts.next().is_none()
}

/// One result from the API's JSON, or None when it has no usable id.
pub fn parse_hit(v: &Value) -> Option<Hit> {
    let repo = v.get("id").and_then(Value::as_str)?;
    if !valid_repo(repo) {
        return None;
    }
    let tags: Vec<String> = v
        .get("tags")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|t| clean(t, 64))
                .filter(|t| !t.is_empty())
                .take(48)
                .collect()
        })
        .unwrap_or_default();
    let has_tag = |t: &str| tags.iter().any(|x| x.eq_ignore_ascii_case(t));
    let mut formats = Vec::new();
    if has_tag("gguf") || v.get("gguf").is_some_and(|g| !g.is_null()) {
        formats.push("gguf".to_string());
    }
    if has_tag("awq") || has_tag("autoawq") || repo.to_ascii_lowercase().contains("awq") {
        formats.push("awq".into());
    }
    if has_tag("gptq") {
        formats.push("gptq".into());
    }
    if has_tag("mlx") {
        formats.push("mlx".into());
    }
    if has_tag("safetensors") {
        formats.push("safetensors".into());
    }
    let own_gguf = formats.iter().any(|f| f == "gguf");
    let gguf = v.get("gguf").filter(|g| !g.is_null());
    let params = v
        .pointer("/safetensors/total")
        .and_then(Value::as_u64)
        .or_else(|| gguf.and_then(|g| g.get("total")).and_then(Value::as_u64));
    let license = v
        .pointer("/cardData/license")
        .and_then(Value::as_str)
        .map(|s| clean(s, 32))
        .or_else(|| {
            tags.iter()
                .find_map(|t| t.strip_prefix("license:").map(String::from))
        })
        .unwrap_or_default();
    let gated = match v.get("gated") {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty() && s != "false",
        _ => false,
    };
    Some(Hit {
        repo: repo.to_string(),
        name: friendly_name(repo),
        maker: repo.split('/').next().unwrap_or("").to_string(),
        params,
        pipeline: v
            .get("pipeline_tag")
            .and_then(Value::as_str)
            .map(|s| clean(s, 40))
            .unwrap_or_default(),
        tags,
        license,
        gated,
        downloads: v.get("downloads").and_then(Value::as_u64).unwrap_or(0),
        likes: v.get("likes").and_then(Value::as_u64).unwrap_or(0),
        context: gguf
            .and_then(|g| g.get("context_length"))
            .and_then(Value::as_u64),
        formats,
        own_gguf,
        variants: 0,
    })
}

/// Whether the runtimes here (llama-server, vLLM, ollama) can serve what
/// this model does: chat, vision chat and embeddings. Speech, image
/// generation and the rest are left out of the results.
fn servable(h: &Hit) -> bool {
    matches!(
        h.pipeline.as_str(),
        "" | "text-generation"
            | "image-text-to-text"
            | "any-to-any"
            | "feature-extraction"
            | "sentence-similarity"
            | "text2text-generation"
    )
}

/// A compute backend as people write it: `vulkan` gives `Vulkan`.
pub fn backend_label(b: &str) -> String {
    match b.to_ascii_lowercase().as_str() {
        "vulkan" => "Vulkan".into(),
        "cuda" => "CUDA".into(),
        "rocm" | "hip" => "ROCm".into(),
        "metal" => "Metal".into(),
        "cpu" => "the CPU".into(),
        "sycl" => "SYCL".into(),
        _ => b.to_string(),
    }
}

/// The model a quantized re-upload was made from (`base_model:quantized:X`).
fn quantized_from(h: &Hit) -> Option<String> {
    h.tags
        .iter()
        .find_map(|t| t.strip_prefix("base_model:quantized:"))
        .filter(|b| valid_repo(b))
        .map(String::from)
}

/// Folds quantized re-uploads onto their base model, keeping the base's
/// own facts where it is listed and taking a re-upload's otherwise, then
/// orders by downloads.
pub fn collapse(hits: Vec<Hit>) -> Vec<Hit> {
    let mut by_repo: BTreeMap<String, Hit> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut folded: Vec<(String, Hit)> = Vec::new();
    for h in hits {
        match quantized_from(&h) {
            Some(base) => folded.push((base, h)),
            None => {
                if !by_repo.contains_key(&h.repo) {
                    order.push(h.repo.clone());
                    by_repo.insert(h.repo.clone(), h);
                }
            }
        }
    }
    for (base, q) in folded {
        let entry = by_repo.entry(base.clone()).or_insert_with(|| {
            order.push(base.clone());
            Hit {
                repo: base.clone(),
                name: friendly_name(&base),
                maker: base.split('/').next().unwrap_or("").to_string(),
                params: None,
                pipeline: q.pipeline.clone(),
                license: q.license.clone(),
                ..Default::default()
            }
        });
        entry.variants += 1;
        entry.downloads = entry.downloads.max(q.downloads);
        if entry.context.is_none() {
            entry.context = q.context;
        }
        // A GGUF's parameter count is the real one; a packed format's is not.
        if entry.params.is_none() && q.has("gguf") {
            entry.params = q.params;
        }
        for f in q.formats {
            if f != "safetensors" && !entry.formats.contains(&f) {
                entry.formats.push(f);
            }
        }
    }
    let mut out: Vec<Hit> = order
        .into_iter()
        .filter_map(|r| by_repo.remove(&r))
        .collect();
    out.sort_by_key(|h| std::cmp::Reverse(h.downloads));
    out
}

/// Ranks results for a machine: by fit, then by downloads.
pub fn rank(hits: &mut [Hit], m: Option<&Machine>) {
    hits.sort_by(|a, b| {
        fit(a.params, m)
            .cmp(&fit(b.params, m))
            .then(b.downloads.cmp(&a.downloads))
    });
}

const EXPAND: [&str; 10] = [
    "downloads",
    "likes",
    "pipeline_tag",
    "tags",
    "gated",
    "safetensors",
    "gguf",
    "cardData",
    "library_name",
    "lastModified",
];

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .user_agent("keleustes")
        .build()?)
}

async fn get_json(url: &str, query: &[(&str, String)]) -> Result<Value> {
    let resp = client()?
        .get(url)
        .query(query)
        .send()
        .await
        .context("Hugging Face did not answer")?;
    let status = resp.status();
    if !status.is_success() {
        bail!("Hugging Face answered {}", status.as_u16());
    }
    let bytes = resp.bytes().await?;
    if bytes.len() > 8 << 20 {
        bail!("Hugging Face's answer was too large");
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn expand() -> Vec<(&'static str, String)> {
    EXPAND.iter().map(|e| ("expand[]", e.to_string())).collect()
}

/// Searches Hugging Face for `text` (words or a repository id) and a task.
/// An empty search lists the most downloaded models for the task.
pub async fn search(text: &str, task: Task) -> Result<Vec<Hit>> {
    let text = clean(text, 96);
    let mut query: Vec<(&str, String)> = vec![
        ("sort", "downloads".into()),
        ("direction", "-1".into()),
        ("limit", "60".into()),
    ];
    if !text.is_empty() {
        query.push(("search", text.clone()));
    }
    for (k, v) in task.params() {
        query.push((k, v.into()));
    }
    if text.is_empty() && task == Task::All {
        query.push(("filter", "conversational".into()));
    }
    query.extend(expand());
    let v = get_json(&format!("{HF}/api/models"), &query).await?;
    let mut hits: Vec<Hit> = v
        .as_array()
        .map(|a| a.iter().filter_map(parse_hit).collect())
        .unwrap_or_default();
    // A pasted repository id comes first, even when the search misses it.
    if valid_repo(&text)
        && !hits.iter().any(|h| h.repo.eq_ignore_ascii_case(&text))
        && let Ok(h) = model(&text).await
    {
        hits.insert(0, h);
    }
    let mut hits: Vec<Hit> = collapse(hits)
        .into_iter()
        .filter(servable)
        .filter(|h| task.keeps(h))
        .take(30)
        .collect();
    disambiguate(&mut hits);
    Ok(hits)
}

/// Tells results with the same readable name apart: a base model (no
/// instruction-tuned suffix) says so, and an upload by someone else names
/// its maker.
pub fn disambiguate(hits: &mut [Hit]) {
    let names: Vec<String> = hits.iter().map(|h| h.name.clone()).collect();
    for (i, h) in hits.iter_mut().enumerate() {
        let first = names.iter().position(|n| *n == names[i]).unwrap_or(i);
        if names.iter().filter(|n| **n == names[i]).count() < 2 {
            continue;
        }
        let leaf = h.repo.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
        let tuned = ["-it", "instruct", "-chat"]
            .iter()
            .any(|s| leaf.contains(s));
        if !tuned {
            h.name.push_str(" base");
        } else if first != i {
            h.name = format!("{} ({})", h.name, h.maker);
        }
    }
}

/// One repository's facts.
pub async fn model(repo: &str) -> Result<Hit> {
    if !valid_repo(repo) {
        bail!("not a Hugging Face repository id: {repo}");
    }
    let v = get_json(&format!("{HF}/api/models/{repo}"), &expand()).await?;
    parse_hit(&v).context("Hugging Face returned no model")
}

/// The GGUF and AWQ re-uploads of a model, most downloaded first.
pub async fn builds(base: &str) -> Result<Vec<Hit>> {
    if !valid_repo(base) {
        bail!("not a Hugging Face repository id: {base}");
    }
    let mut out = Vec::new();
    for fmt in ["gguf", "awq"] {
        let mut q: Vec<(&str, String)> = vec![
            ("filter", format!("base_model:quantized:{base}")),
            ("filter", fmt.into()),
            ("sort", "downloads".into()),
            ("direction", "-1".into()),
            ("limit", "6".into()),
        ];
        q.extend(expand());
        let v = get_json(&format!("{HF}/api/models"), &q).await?;
        if let Some(a) = v.as_array() {
            out.extend(a.iter().filter_map(parse_hit));
        }
    }
    Ok(out)
}

/// One downloadable size of a GGUF build.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Quant {
    pub repo: String,
    /// `Q4_K_M`
    pub tag: String,
    pub bytes: u64,
    /// The file names (several for a split set).
    pub files: Vec<String>,
}

impl Quant {
    /// What a person picks by: `Balanced`, `Small`, `Original`.
    pub fn quality(&self) -> (&'static str, &'static str) {
        let t = self.tag.to_ascii_uppercase();
        if t.starts_with("BF16") || t.starts_with("F16") || t.starts_with("F32") {
            ("Original", "full quality, largest")
        } else if t.starts_with("Q8") {
            ("Near original", "hard to tell apart from full")
        } else if t.starts_with("Q6") {
            ("Very good", "a little smaller than Q8")
        } else if t.starts_with("Q5") {
            ("Good", "slightly better than balanced")
        } else if t == "Q4_K_M" {
            ("Balanced", "the usual choice")
        } else if t.starts_with("Q4") || t.starts_with("IQ4") {
            ("Balanced", "a close cousin of Q4_K_M")
        } else if t.starts_with("Q3") || t.starts_with("IQ3") || t.contains("Q3_K") {
            ("Small", "noticeably weaker answers")
        } else {
            ("Smallest", "only when nothing else fits")
        }
    }
}

/// The quants in a GGUF repository's file list, smallest first. Projector
/// (`mmproj`) files and files in subfolders are left out.
pub fn quants_from(repo: &str, v: &Value) -> Vec<Quant> {
    let mut by: BTreeMap<String, Quant> = BTreeMap::new();
    for s in v
        .get("siblings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(name) = s.get("rfilename").and_then(Value::as_str) else {
            continue;
        };
        if name.contains('/') || !name.ends_with(".gguf") || name.contains("mmproj") {
            continue;
        }
        let Some(tag) = kls_llm_presets::card::gguf_quant(name) else {
            continue;
        };
        let size = s.get("size").and_then(Value::as_u64).unwrap_or(0);
        let q = by.entry(tag.clone()).or_insert_with(|| Quant {
            repo: repo.to_string(),
            tag,
            bytes: 0,
            files: Vec::new(),
        });
        q.bytes += size;
        q.files.push(clean(name, 160));
    }
    let mut out: Vec<Quant> = by.into_values().collect();
    out.sort_by_key(|q| q.bytes);
    out
}

/// A GGUF repository's quants with their sizes.
pub async fn quants(repo: &str) -> Result<Vec<Quant>> {
    if !valid_repo(repo) {
        bail!("not a Hugging Face repository id: {repo}");
    }
    let v = get_json(
        &format!("{HF}/api/models/{repo}"),
        &[("blobs", "true".into())],
    )
    .await?;
    Ok(quants_from(repo, &v))
}

/// Whether `bytes` of weights plus a context fit a machine.
pub fn fit_bytes(bytes: u64, m: Option<&Machine>) -> Fit {
    let Some(m) = m else {
        return Fit::Unknown;
    };
    judge(bytes, m)
}

/// Memory a llama.cpp KV cache needs for `ctx` tokens, estimated from the
/// parameter count (measured: Gemma 4 E4B at 128K is 4.5 GiB).
pub fn kv_bytes(params: u64, ctx: u64) -> u64 {
    let per_token = (params as f64 / 8.0e9) * (4.5 * GIB / 131_072.0);
    (per_token * ctx as f64) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn m780() -> Machine {
        Machine {
            node: "n".into(),
            name: "dakwara".into(),
            gpu: Some((
                "AMD Radeon 780M".into(),
                "Vulkan".into(),
                31_476 << 20,
                34_045 << 20,
            )),
            ram_total: 60 << 30,
            ram_free: 40 << 30,
        }
    }

    #[test]
    fn friendly_names_drop_suffixes() {
        assert_eq!(friendly_name("google/gemma-4-E4B-it"), "Gemma 4 E4B");
        assert_eq!(friendly_name("Qwen/Qwen3.8-27B-AWQ"), "Qwen3.8 27B AWQ");
        assert_eq!(
            friendly_name("HuggingFaceTB/SmolLM2-135M-Instruct"),
            "SmolLM2 135M Instruct"
        );
        assert_eq!(friendly_name("unsloth/gemma-4-E4B-it-GGUF"), "Gemma 4 E4B");
        assert_eq!(
            friendly_name("google/gemma-4-E4B-it-qat-q4_0-unquantized"),
            "Gemma 4 E4B QAT Q4_0"
        );
    }

    #[test]
    fn repo_ids_are_checked_before_a_url() {
        assert!(valid_repo("google/gemma-4-E4B-it"));
        assert!(!valid_repo("google/../x"));
        assert!(!valid_repo("google"));
        assert!(!valid_repo("a/b/c"));
        assert!(!valid_repo("a/b?x=1"));
        assert!(!valid_repo("a/.hidden"));
    }

    #[test]
    fn parses_a_result_and_cleans_text() {
        let v = json!({"id": "google/gemma-4-E4B-it", "downloads": 3776598, "pipeline_tag": "any-to-any",
            "gated": false, "safetensors": {"total": 7996156490u64}, "cardData": {"license": "apache\u{202e}-2.0"},
            "tags": ["transformers", "safetensors", "gemma4"]});
        let h = parse_hit(&v).unwrap();
        assert_eq!(h.name, "Gemma 4 E4B");
        assert_eq!(h.params, Some(7_996_156_490));
        assert_eq!(h.license, "apache-2.0");
        assert_eq!(h.formats, vec!["safetensors".to_string()]);
        assert!(h.summary().starts_with("Chat with images"));
        assert!(parse_hit(&json!({"id": "../../etc"})).is_none());
    }

    #[test]
    fn quantized_uploads_fold_onto_their_base() {
        let base = parse_hit(&json!({"id": "google/gemma-4-E4B-it", "downloads": 10,
            "safetensors": {"total": 8_000_000_000u64}, "tags": ["safetensors"]}))
        .unwrap();
        let gguf = parse_hit(
            &json!({"id": "unsloth/gemma-4-E4B-it-GGUF", "downloads": 50,
            "gguf": {"total": 7_518_069_290u64, "context_length": 131072},
            "tags": ["gguf", "base_model:quantized:google/gemma-4-E4B-it"]}),
        )
        .unwrap();
        let orphan = parse_hit(&json!({"id": "x/qwen-AWQ", "downloads": 5,
            "tags": ["awq", "base_model:quantized:Qwen/Qwen3.8-27B"]}))
        .unwrap();
        let out = collapse(vec![gguf, base, orphan]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].repo, "google/gemma-4-E4B-it");
        assert_eq!(out[0].params, Some(8_000_000_000));
        assert_eq!(out[0].context, Some(131_072));
        assert!(out[0].has("gguf"));
        assert_eq!(out[0].variants, 1);
        assert_eq!(out[1].repo, "Qwen/Qwen3.8-27B");
        assert!(out[1].has("awq"));
    }

    #[test]
    fn fit_reads_the_gpu_then_ram() {
        let m = m780();
        assert_eq!(fit(Some(8_000_000_000), Some(&m)), Fit::Easy);
        assert_eq!(fit(Some(50_000_000_000), Some(&m)), Fit::Tight);
        assert_eq!(fit(Some(120_000_000_000), Some(&m)), Fit::No);
        assert_eq!(fit(Some(8_000_000_000), None), Fit::Unknown);
        assert_eq!(fit(None, Some(&m)), Fit::Unknown);
        // A 27B model fits the iGPU's shared memory but runs slowly there.
        assert_eq!(fit(Some(27_000_000_000), Some(&m)), Fit::Tight);
        let discrete = Machine {
            ram_total: 128 << 30,
            ..m.clone()
        };
        assert_eq!(fit(Some(27_000_000_000), Some(&discrete)), Fit::Easy);
        let cpu = Machine { gpu: None, ..m };
        assert_eq!(fit(Some(8_000_000_000), Some(&cpu)), Fit::Tight);
    }

    #[test]
    fn ranks_by_fit_then_downloads() {
        let m = m780();
        let mut hits = vec![
            Hit {
                repo: "a/big".into(),
                params: Some(120_000_000_000),
                downloads: 900,
                ..Default::default()
            },
            Hit {
                repo: "a/small".into(),
                params: Some(4_000_000_000),
                downloads: 10,
                ..Default::default()
            },
            Hit {
                repo: "a/mid".into(),
                params: Some(8_000_000_000),
                downloads: 20,
                ..Default::default()
            },
        ];
        rank(&mut hits, Some(&m));
        let order: Vec<&str> = hits.iter().map(|h| h.repo.as_str()).collect();
        assert_eq!(order, ["a/mid", "a/small", "a/big"]);
    }

    #[test]
    fn quants_skip_projectors_and_subfolders_and_join_splits() {
        let v = json!({"siblings": [
            {"rfilename": "m-Q4_K_M.gguf", "size": 4_977_171_584u64},
            {"rfilename": "m-BF16-00001-of-00002.gguf", "size": 8u64 << 30},
            {"rfilename": "m-BF16-00002-of-00002.gguf", "size": 6u64 << 30},
            {"rfilename": "mmproj-F16.gguf", "size": 1u64},
            {"rfilename": "MTP/mtp-Q8_0.gguf", "size": 1u64},
            {"rfilename": "README.md", "size": 1u64}
        ]});
        let q = quants_from("u/m-GGUF", &v);
        assert_eq!(q.len(), 2);
        assert_eq!(q[0].tag, "Q4_K_M");
        assert_eq!(q[0].quality().0, "Balanced");
        assert_eq!(q[1].tag, "BF16");
        assert_eq!(q[1].bytes, 14u64 << 30);
        assert_eq!(q[1].files.len(), 2);
    }

    #[test]
    fn task_filters_narrow_results() {
        let coder = Hit {
            repo: "q/Qwen-Coder".into(),
            ..Default::default()
        };
        let plain = Hit {
            repo: "g/gemma".into(),
            params: Some(2_000_000_000),
            ..Default::default()
        };
        assert!(Task::Coding.keeps(&coder));
        assert!(!Task::Coding.keeps(&plain));
        assert!(Task::Small.keeps(&plain));
        assert!(!Task::Small.keeps(&coder));
    }

    #[test]
    fn kv_estimate_matches_the_measured_gemma() {
        let kv = kv_bytes(8_000_000_000, 131_072) as f64 / GIB;
        assert!((kv - 4.5).abs() < 0.01, "{kv}");
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// `cargo test -p kls-core --lib llm::search::live -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "talks to huggingface.co"]
    async fn searches_hugging_face() {
        let hits = search("gemma 4", Task::Chat).await.unwrap();
        for h in hits.iter().take(6) {
            println!(
                "{} | {} | {:?} | {} | {:?}",
                h.repo, h.name, h.params, h.downloads, h.formats
            );
        }
        assert!(hits.iter().any(|h| h.repo.starts_with("google/gemma-4")));
        let b = builds("google/gemma-4-E4B-it").await.unwrap();
        let g = b.iter().find(|h| h.has("gguf")).unwrap();
        let q = quants(&g.repo).await.unwrap();
        println!(
            "{}: {:?}",
            g.repo,
            q.iter().map(|q| (&q.tag, gb(q.bytes))).collect::<Vec<_>>()
        );
        assert!(q.iter().any(|q| q.tag == "Q4_K_M"));
    }
}

#[cfg(test)]
mod names {
    use super::*;

    #[test]
    fn repeated_names_are_told_apart() {
        let mut hits: Vec<Hit> = [
            "google/gemma-4-E4B-it",
            "google/gemma-4-E4B",
            "unsloth/gemma-4-E4B-it",
            "Qwen/Qwen3-8B",
        ]
        .iter()
        .map(|r| Hit {
            repo: r.to_string(),
            name: friendly_name(r),
            maker: r.split('/').next().unwrap().into(),
            ..Default::default()
        })
        .collect();
        disambiguate(&mut hits);
        let n: Vec<&str> = hits.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(
            n,
            [
                "Gemma 4 E4B",
                "Gemma 4 E4B base",
                "Gemma 4 E4B (unsloth)",
                "Qwen3 8B"
            ]
        );
    }
}
