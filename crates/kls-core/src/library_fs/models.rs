//! `models.yaml` in the library folder: the model tiers.
//!
//! | Tier | For | Setting |
//! |---|---|---|
//! | `smart` | code changes, planning | `models.default` |
//! | `fast` | filtering tool output, summaries, budget downgrades | `models.fast` |
//! | `decide` | closed questions with a confidence (decision steps) | `systemone.model`, `systemone.fallback` |
//!
//! `agents` is the per-agent map (`models.agents`). The file is the source
//! of truth; the settings are its index, so everything that reads them
//! today keeps working. A step names a tier with `tier`.

use crate::audit::config::SettingsDoc;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const PATH: &str = "models.yaml";
/// The index entry's kind and id.
pub const KIND: &str = "models";

pub const TIERS: [&str; 3] = ["smart", "fast", "decide"];

/// `(tier, field, setting)`.
const MAP: [(&str, &str, &str); 4] = [
    ("smart", "model", crate::vault::settings::MODELS_DEFAULT),
    ("fast", "model", crate::vault::settings::MODELS_FAST),
    ("decide", "model", "systemone.model"),
    ("decide", "fallback", "systemone.fallback"),
];

fn default_use(tier: &str) -> &'static str {
    match tier {
        "smart" => "Code changes and planning.",
        "fast" => "Filtering tool output, summaries, and runs a budget downgrades.",
        _ => "Closed questions answered with a confidence (decision steps).",
    }
}

/// The setting that holds a tier's model.
pub fn tier_setting(tier: &str) -> Option<&'static str> {
    MAP.iter()
        .find(|(t, f, _)| *t == tier && *f == "model")
        .map(|(_, _, s)| *s)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Tier {
    #[serde(default)]
    model: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    fallback: String,
    #[serde(default, rename = "use", skip_serializing_if = "String::is_empty")]
    use_: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelsFile {
    #[serde(default)]
    tiers: BTreeMap<String, Tier>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    agents: BTreeMap<String, String>,
}

fn text_of(doc: &SettingsDoc, key: &str) -> String {
    doc.values
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn agents_of(doc: &SettingsDoc) -> BTreeMap<String, String> {
    let list: Vec<String> = match doc.values.get(crate::vault::settings::MODELS_AGENTS) {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Some(Value::String(s)) => s.split(',').map(str::to_string).collect(),
        _ => Vec::new(),
    };
    list.iter()
        .filter_map(|e| e.split_once('='))
        .map(|(a, m)| (a.trim().to_string(), m.trim().to_string()))
        .filter(|(a, m)| !a.is_empty() && !m.is_empty())
        .collect()
}

fn parse(text: &str) -> Result<ModelsFile> {
    let f: ModelsFile = serde_norway::from_str(text).context("models.yaml is not valid YAML")?;
    if let Some(bad) = f.tiers.keys().find(|t| !TIERS.contains(&t.as_str())) {
        bail!("{bad:?} is not a tier (smart, fast, decide)");
    }
    Ok(f)
}

/// The file for the current settings. Notes (`use`) already in `current`
/// are kept.
pub fn render(doc: &SettingsDoc, current: Option<&str>) -> String {
    let notes = current.and_then(|t| parse(t).ok()).unwrap_or_default();
    let mut f = ModelsFile::default();
    for tier in TIERS {
        let mut t = Tier {
            use_: notes
                .tiers
                .get(tier)
                .map(|x| x.use_.clone())
                .filter(|u| !u.trim().is_empty())
                .unwrap_or_else(|| default_use(tier).to_string()),
            ..Default::default()
        };
        for (_, field, key) in MAP.iter().filter(|(x, _, _)| *x == tier) {
            match *field {
                "model" => t.model = text_of(doc, key),
                _ => t.fallback = text_of(doc, key),
            }
        }
        f.tiers.insert(tier.to_string(), t);
    }
    f.agents = agents_of(doc);
    format!(
        "# Model tiers (docs/library.md). A step or agent names a tier; the tier\n\
         # names a provider/model. An empty model leaves the choice to each host.\n{}",
        serde_norway::to_string(&f).unwrap_or_default()
    )
}

/// The settings `text` changes, as a settings save takes them.
pub fn changes(text: &str, doc: &SettingsDoc) -> Result<BTreeMap<String, Value>> {
    let f = parse(text)?;
    let mut out = BTreeMap::new();
    for (tier, field, key) in MAP {
        let want = f
            .tiers
            .get(tier)
            .map(|t| match field {
                "model" => t.model.trim().to_string(),
                _ => t.fallback.trim().to_string(),
            })
            .unwrap_or_default();
        if want != text_of(doc, key) {
            out.insert(key.to_string(), Value::String(want));
        }
    }
    if f.agents != agents_of(doc) {
        let list: Vec<Value> = f
            .agents
            .iter()
            .map(|(a, m)| Value::String(format!("{}={}", a.trim(), m.trim())))
            .collect();
        out.insert(
            crate::vault::settings::MODELS_AGENTS.to_string(),
            Value::Array(list),
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc(pairs: &[(&str, Value)]) -> SettingsDoc {
        SettingsDoc {
            values: pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn the_file_shows_every_tier_and_keeps_its_notes() {
        let d = doc(&[
            ("models.default", json!("anthropic/claude-opus-5-5")),
            ("models.fast", json!("anthropic/claude-haiku-5-5")),
            ("systemone.model", json!("")),
            ("models.agents", json!(["belai:security=openai/gpt-x"])),
        ]);
        let text = render(&d, None);
        assert!(
            text.contains("smart:\n    model: anthropic/claude-opus-5-5"),
            "{text}"
        );
        assert!(text.contains("belai:security: openai/gpt-x"), "{text}");
        assert!(
            changes(&text, &d).unwrap().is_empty(),
            "a rendered file changes nothing"
        );
        let noted = text.replace("Code changes and planning.", "Anything that writes code.");
        assert!(render(&d, Some(&noted)).contains("Anything that writes code."));
    }

    #[test]
    fn an_edit_becomes_setting_changes() {
        let d = doc(&[
            ("models.default", json!("a/b")),
            ("models.agents", json!([])),
        ]);
        let c = changes(
            "tiers:\n  smart:\n    model: a/c\n  decide:\n    model: x/y\n    fallback: x/z\nagents:\n  ana: p/m\n",
            &d,
        )
        .unwrap();
        assert_eq!(c["models.default"], json!("a/c"));
        assert_eq!(c["systemone.model"], json!("x/y"));
        assert_eq!(c["systemone.fallback"], json!("x/z"));
        assert_eq!(c["models.agents"], json!(["ana=p/m"]));
        assert!(changes("tiers:\n  huge:\n    model: a/b\n", &d).is_err());
        assert!(changes("colours: red\n", &d).is_err());
        assert_eq!(tier_setting("fast"), Some("models.fast"));
        assert_eq!(tier_setting("huge"), None);
    }
}
