//! Model cards: what a Hugging Face repository holds, in a shape the
//! provider wizard and the launch profiles can use.
//!
//! A card is read from `GET /api/models/<repo>?blobs=true` (file list with
//! LFS sizes and SHA-256s), the repository's `config.json` and its README.
//! The README is untrusted text: it is shown to the user and never sent to
//! a model or into the audit ledger, so it is only cleaned and capped here.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// README bytes kept on a card.
pub const README_CAP: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactFormat {
    /// A GGUF file (or split set) at one quant: llama-server, ollama, LM Studio.
    Gguf,
    /// AWQ safetensors: vLLM `--quantization awq`.
    Awq,
    /// GPTQ safetensors.
    Gptq,
    /// FP8 safetensors.
    Fp8,
    /// Full-precision BF16 or F16 safetensors: vLLM on any backend.
    Bf16,
}

impl ArtifactFormat {
    pub fn label(self) -> &'static str {
        match self {
            ArtifactFormat::Gguf => "GGUF",
            ArtifactFormat::Awq => "AWQ",
            ArtifactFormat::Gptq => "GPTQ",
            ArtifactFormat::Fp8 => "FP8",
            ArtifactFormat::Bf16 => "BF16",
        }
    }
}

/// One way the weights can be fetched.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub format: ArtifactFormat,
    pub repo: String,
    /// GGUF quant tag such as `Q4_K_M`; empty for safetensors.
    #[serde(default)]
    pub quant: String,
    /// Files in this artifact, with sizes and hashes.
    pub files: Vec<CardFile>,
    /// A vision projector GGUF in the same repository, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mmproj: Option<CardFile>,
}

impl Artifact {
    pub fn size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum::<u64>() + self.mmproj.as_ref().map_or(0, |m| m.size)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardFile {
    pub name: String,
    pub size: u64,
    /// LFS SHA-256 (hex), empty for small non-LFS files.
    #[serde(default)]
    pub sha256: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardMeta {
    pub context_length: Option<u64>,
    pub architecture: Option<String>,
    pub model_type: Option<String>,
    pub multimodal: bool,
    pub license: Option<String>,
    /// Gated repositories need an accepted licence and an HF token.
    pub gated: bool,
    pub chat_template: bool,
    pub parameters: Option<u64>,
    pub pipeline_tag: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCard {
    pub repo: String,
    pub revision: String,
    pub meta: CardMeta,
    pub artifacts: Vec<Artifact>,
    #[serde(default)]
    pub readme: String,
    #[serde(default)]
    pub etag: String,
    #[serde(default)]
    pub fetched_at_ms: i64,
}

impl ModelCard {
    /// `repo@revision`, the key profiles refer to.
    pub fn key(&self) -> String {
        format!("{}@{}", self.repo, self.revision)
    }

    /// Builds a card from the Hub's model API response, plus `config.json`
    /// and the README when they were fetched.
    pub fn from_hf(
        api: &Value,
        config: Option<&Value>,
        readme: Option<&str>,
    ) -> anyhow::Result<ModelCard> {
        let repo = api["id"]
            .as_str()
            .or_else(|| api["modelId"].as_str())
            .unwrap_or_default()
            .to_string();
        crate::profile::checked_repo(&repo)?;
        let revision = api["sha"].as_str().unwrap_or("main").to_string();
        let mut meta = CardMeta {
            license: api["cardData"]["license"].as_str().map(String::from),
            gated: match &api["gated"] {
                Value::Bool(b) => *b,
                Value::String(s) => !s.is_empty() && s != "false",
                _ => false,
            },
            pipeline_tag: api["pipeline_tag"].as_str().map(String::from),
            ..Default::default()
        };
        if let Some(g) = api.get("gguf") {
            meta.context_length = g["context_length"].as_u64();
            meta.architecture = g["architecture"].as_str().map(String::from);
            meta.parameters = g["total"].as_u64();
            meta.chat_template = g["chat_template"].as_str().is_some_and(|s| !s.is_empty());
        }
        if let Some(st) = api.get("safetensors") {
            meta.parameters = meta.parameters.or(st["total"].as_u64());
        }
        let api_cfg = &api["config"];
        meta.model_type = api_cfg["model_type"].as_str().map(String::from);
        meta.architecture = meta
            .architecture
            .or_else(|| api_cfg["architectures"][0].as_str().map(String::from));
        if let Some(c) = config {
            let text = c.get("text_config").unwrap_or(c);
            meta.context_length = meta
                .context_length
                .or(text["max_position_embeddings"].as_u64())
                .or(c["max_position_embeddings"].as_u64());
            meta.model_type = meta
                .model_type
                .or_else(|| c["model_type"].as_str().map(String::from));
            meta.architecture = meta
                .architecture
                .or_else(|| c["architectures"][0].as_str().map(String::from));
            meta.multimodal |= c.get("vision_config").is_some() || c.get("audio_config").is_some();
        }
        let files: Vec<CardFile> = api["siblings"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|s| {
                        let name = s["rfilename"].as_str()?.to_string();
                        let size = s["lfs"]["size"]
                            .as_u64()
                            .or(s["size"].as_u64())
                            .unwrap_or(0);
                        let sha256 = s["lfs"]["sha256"].as_str().unwrap_or("").to_string();
                        Some(CardFile { name, size, sha256 })
                    })
                    .collect()
            })
            .unwrap_or_default();
        meta.chat_template |= files
            .iter()
            .any(|f| f.name == "chat_template.jinja" || f.name == "chat_template.json");
        let tags: Vec<&str> = api["tags"]
            .as_array()
            .map(|a| a.iter().filter_map(|t| t.as_str()).collect())
            .unwrap_or_default();
        meta.multimodal |= tags
            .iter()
            .any(|t| matches!(*t, "image-text-to-text" | "multimodal" | "vision"))
            || files.iter().any(|f| is_mmproj(&f.name));
        let quant_cfg = api_cfg["quantization_config"]["quant_method"]
            .as_str()
            .or_else(|| config.and_then(|c| c["quantization_config"]["quant_method"].as_str()));

        let artifacts = artifacts_from(&repo, &files, quant_cfg, &tags);
        Ok(ModelCard {
            repo,
            revision,
            meta,
            artifacts,
            readme: clean_readme(readme.unwrap_or("")),
            etag: String::new(),
            fetched_at_ms: 0,
        })
    }

    pub fn artifact(&self, format: ArtifactFormat, quant: &str) -> Option<&Artifact> {
        self.artifacts.iter().find(|a| {
            a.format == format && (quant.is_empty() || a.quant.eq_ignore_ascii_case(quant))
        })
    }

    /// Merges another repository's card into this one's artifact list (a
    /// model's GGUF and AWQ builds usually live in separate repositories).
    pub fn absorb(&mut self, other: &ModelCard) {
        for a in &other.artifacts {
            if !self
                .artifacts
                .iter()
                .any(|b| b.repo == a.repo && b.format == a.format && b.quant == a.quant)
            {
                self.artifacts.push(a.clone());
            }
        }
        if self.meta.context_length.is_none() {
            self.meta.context_length = other.meta.context_length;
        }
        self.meta.multimodal |= other.meta.multimodal;
    }
}

/// Speculative-decoding heads (MTP, draft models) ship beside the weights
/// and are not a quant of the model.
fn is_aux(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.split('/')
        .any(|s| s == "mtp" || s.starts_with("mtp-") || s.contains("draft"))
}

fn is_mmproj(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with(".gguf") && n.contains("mmproj")
}

/// Pulls the quant tag out of a GGUF file name: `gemma-4-E4B-it-Q4_K_M.gguf`
/// gives `Q4_K_M`, `x-00001-of-00002.gguf` split sets share their tag.
pub fn gguf_quant(name: &str) -> Option<String> {
    let mut base = name
        .rsplit('/')
        .next()?
        .strip_suffix(".gguf")?
        .to_ascii_uppercase();
    // Split sets end in -00001-OF-00003.
    if let Some(i) = base.rfind("-OF-")
        && let Some(j) = base[..i].rfind('-')
        && base[j + 1..i].bytes().all(|b| b.is_ascii_digit())
        && base[i + 4..].bytes().all(|b| b.is_ascii_digit())
    {
        base.truncate(j);
    }
    if is_quant_tag(&base) {
        return Some(base);
    }
    base.char_indices()
        .rev()
        .filter(|(_, c)| *c == '-' || *c == '.')
        .map(|(i, _)| &base[i + 1..])
        .find(|t| is_quant_tag(t))
        .map(String::from)
}

fn is_quant_tag(t: &str) -> bool {
    const PLAIN: &[&str] = &[
        "F32", "F16", "BF16", "Q8_0", "Q6_K", "Q4_0", "Q4_1", "Q5_0", "Q5_1", "MXFP4",
    ];
    if PLAIN.contains(&t) {
        return true;
    }
    let b = t.as_bytes();
    let starts = (b.first() == Some(&b'Q') && b.get(1).is_some_and(|c| c.is_ascii_digit()))
        || (t.starts_with("IQ") && b.get(2).is_some_and(|c| c.is_ascii_digit()))
        || (t.starts_with("UD-") && is_quant_tag(&t[3..]));
    starts
        && t.len() <= 12
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn artifacts_from(
    repo: &str,
    files: &[CardFile],
    quant_method: Option<&str>,
    tags: &[&str],
) -> Vec<Artifact> {
    let mut out: Vec<Artifact> = Vec::new();
    let mmproj = files
        .iter()
        .filter(|f| is_mmproj(&f.name))
        .min_by_key(|f| (!f.name.to_ascii_lowercase().contains("f16"), f.size))
        .cloned();
    for f in files
        .iter()
        .filter(|f| f.name.ends_with(".gguf") && !is_mmproj(&f.name) && !is_aux(&f.name))
    {
        let Some(q) = gguf_quant(&f.name) else {
            continue;
        };
        match out
            .iter_mut()
            .find(|a| a.format == ArtifactFormat::Gguf && a.quant == q)
        {
            Some(a) => a.files.push(f.clone()),
            None => out.push(Artifact {
                format: ArtifactFormat::Gguf,
                repo: repo.into(),
                quant: q,
                files: vec![f.clone()],
                mmproj: mmproj.clone(),
            }),
        }
    }
    for a in &mut out {
        a.files.sort_by(|x, y| x.name.cmp(&y.name));
    }
    let weights: Vec<CardFile> = files
        .iter()
        .filter(|f| f.name.ends_with(".safetensors"))
        .cloned()
        .collect();
    if !weights.is_empty() {
        let lower = repo.to_ascii_lowercase();
        let format = match quant_method.map(|m| m.to_ascii_lowercase()) {
            Some(m) if m.contains("awq") => ArtifactFormat::Awq,
            Some(m) if m.contains("gptq") => ArtifactFormat::Gptq,
            Some(m) if m.contains("fp8") => ArtifactFormat::Fp8,
            _ if lower.contains("awq") || tags.contains(&"awq") => ArtifactFormat::Awq,
            _ if lower.contains("gptq") => ArtifactFormat::Gptq,
            _ if lower.contains("fp8") => ArtifactFormat::Fp8,
            _ => ArtifactFormat::Bf16,
        };
        // vLLM needs the whole snapshot: weights plus config, tokenizer and
        // template files.
        let all: Vec<CardFile> = files
            .iter()
            .filter(|f| {
                f.name.ends_with(".safetensors")
                    || f.name.ends_with(".json")
                    || f.name.ends_with(".jinja")
                    || f.name.ends_with(".model")
                    || f.name.ends_with(".txt")
            })
            .cloned()
            .collect();
        out.push(Artifact {
            format,
            repo: repo.into(),
            quant: String::new(),
            files: all,
            mmproj: None,
        });
    }
    out
}

/// Keeps newlines and tabs, drops every other control and bidi character,
/// and caps the length on a character boundary.
pub fn clean_readme(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(README_CAP));
    for c in s.chars() {
        let bidi = matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}');
        if (c.is_control() && c != '\n' && c != '\t') || bidi {
            continue;
        }
        if out.len() + c.len_utf8() > README_CAP {
            break;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn quant_tags_come_out_of_gguf_names() {
        assert_eq!(
            gguf_quant("gemma-4-E4B-it-Q4_K_M.gguf").as_deref(),
            Some("Q4_K_M")
        );
        assert_eq!(
            gguf_quant("gemma-4-E4B-it-BF16.gguf").as_deref(),
            Some("BF16")
        );
        assert_eq!(gguf_quant("model.Q8_0.gguf").as_deref(), Some("Q8_0"));
        assert_eq!(gguf_quant("sub/x-IQ4_XS.gguf").as_deref(), Some("IQ4_XS"));
        assert_eq!(
            gguf_quant("big-Q4_K_M-00001-of-00002.gguf").as_deref(),
            Some("Q4_K_M")
        );
        assert_eq!(gguf_quant("mmproj.gguf"), None);
        assert_eq!(gguf_quant("readme.md"), None);
    }

    fn gguf_api() -> Value {
        json!({
            "id": "example/gemma-4-E4B-it-GGUF",
            "sha": "abc123",
            "gated": false,
            "tags": ["gguf", "image-text-to-text"],
            "cardData": {"license": "gemma"},
            "gguf": {"context_length": 131072, "architecture": "gemma4", "total": 4_000_000_000u64, "chat_template": "{{x}}"},
            "siblings": [
                {"rfilename": "README.md"},
                {"rfilename": "gemma-4-E4B-it-Q4_K_M.gguf", "lfs": {"size": 2_600_000_000u64, "sha256": "aa"}},
                {"rfilename": "gemma-4-E4B-it-Q8_0.gguf", "lfs": {"size": 4_100_000_000u64, "sha256": "bb"}},
                {"rfilename": "mmproj-F16.gguf", "lfs": {"size": 900_000_000u64, "sha256": "cc"}},
                {"rfilename": "MTP/mtp-gemma-4-E4B-it-F16.gguf", "lfs": {"size": 170_000_000u64, "sha256": "dd"}},
                {"rfilename": "draft/gemma-4-E4B-it-Q8_0.gguf", "lfs": {"size": 1u64, "sha256": "ee"}}
            ]
        })
    }

    #[test]
    fn a_gguf_repo_becomes_one_artifact_per_quant_with_the_projector() {
        let c = ModelCard::from_hf(&gguf_api(), None, Some("# Gemma\u{202E}\x07 card")).unwrap();
        assert_eq!(c.key(), "example/gemma-4-E4B-it-GGUF@abc123");
        assert_eq!(c.meta.context_length, Some(131072));
        assert!(c.meta.multimodal && c.meta.chat_template && !c.meta.gated);
        assert_eq!(c.meta.license.as_deref(), Some("gemma"));
        let q4 = c.artifact(ArtifactFormat::Gguf, "q4_k_m").unwrap();
        assert_eq!(q4.files[0].sha256, "aa");
        assert_eq!(q4.mmproj.as_ref().unwrap().name, "mmproj-F16.gguf");
        assert_eq!(q4.size(), 3_500_000_000);
        assert_eq!(c.artifacts.len(), 2);
        assert_eq!(c.readme, "# Gemma card");
    }

    #[test]
    fn safetensors_repos_are_classed_by_quant_method() {
        let api = json!({
            "id": "example/gemma-4-E4B-it-AWQ",
            "sha": "def",
            "gated": "manual",
            "config": {"model_type": "gemma4", "quantization_config": {"quant_method": "awq"}},
            "siblings": [
                {"rfilename": "config.json", "size": 2000},
                {"rfilename": "model-00001-of-00002.safetensors", "lfs": {"size": 5, "sha256": "11"}},
                {"rfilename": "model-00002-of-00002.safetensors", "lfs": {"size": 6, "sha256": "22"}},
                {"rfilename": "tokenizer.json", "size": 10},
                {"rfilename": "chat_template.jinja", "size": 1}
            ]
        });
        let cfg = json!({"text_config": {"max_position_embeddings": 131072}, "vision_config": {}});
        let c = ModelCard::from_hf(&api, Some(&cfg), None).unwrap();
        assert!(c.meta.gated && c.meta.multimodal && c.meta.chat_template);
        assert_eq!(c.meta.context_length, Some(131072));
        let a = c.artifact(ArtifactFormat::Awq, "").unwrap();
        assert_eq!(a.files.len(), 5);

        let mut bf16 = api.clone();
        bf16["id"] = json!("example/gemma-4-E4B-it");
        bf16["config"]["quantization_config"] = json!(null);
        let b = ModelCard::from_hf(&bf16, None, None).unwrap();
        assert!(b.artifact(ArtifactFormat::Bf16, "").is_some());

        let mut merged = ModelCard::from_hf(&gguf_api(), None, None).unwrap();
        merged.absorb(&c);
        merged.absorb(&c);
        assert_eq!(merged.artifacts.len(), 3);
    }

    #[test]
    fn a_bad_repo_id_is_refused() {
        assert!(ModelCard::from_hf(&json!({"id": "../x"}), None, None).is_err());
    }

    #[test]
    fn readme_is_capped_on_a_char_boundary() {
        let s = "é".repeat(README_CAP);
        let c = clean_readme(&s);
        assert!(c.len() <= README_CAP && c.is_char_boundary(c.len()));
    }
}
