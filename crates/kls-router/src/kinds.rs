//! Task kinds: what sort of work an input is, which decides the model tier.
//! Rules first (a pin, the step, labels, the input's shape); a small local
//! model classifies what no rule names; the default kind covers the rest.

use anyhow::Result;
use kls_core::Core;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::request::{Request, input_text};

/// Every kind, best model tier first in the default table.
pub const KINDS: &[&str] = &[
    "code_smart",
    "code_fast",
    "review",
    "plan",
    "chat",
    "vision",
    "long_context",
    "local_only",
];

/// Input longer than this (characters) is `long_context`.
pub const LONG_INPUT: usize = 60_000;
/// Below this confidence a classifier answer is not used.
pub const MIN_CONFIDENCE: f64 = 0.6;
/// The classifier sees at most this much of the input.
const CLASSIFY_BYTES: usize = 4096;

pub fn is_kind(k: &str) -> bool {
    KINDS.contains(&k)
}

/// A rule from `router.kind_rules`: when every set field matches, the item
/// gets `kind`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct KindRule {
    pub label: String,
    pub agent: String,
    pub step_type: String,
    pub job_kind: String,
    pub kind: String,
}

/// Labels that name a kind without any configuration.
const LABEL_KINDS: &[(&str, &str)] = &[
    ("quick", "code_fast"),
    ("typo", "code_fast"),
    ("docs", "code_fast"),
    ("chore", "code_fast"),
    ("security", "code_smart"),
    ("refactor", "code_smart"),
    ("bug", "code_smart"),
    ("review", "review"),
    ("plan", "plan"),
    ("design", "plan"),
    ("question", "chat"),
    ("local", "local_only"),
    ("private", "local_only"),
];

fn eq(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// The kind the rules give, and which rule: `("code_fast", "rule")`, or a
/// pin `("review", "pinned")`. `None` when no rule names one.
pub fn by_rules(r: &Request, rules: &[KindRule]) -> Option<(String, &'static str)> {
    if is_kind(r.kind.trim()) {
        return Some((r.kind.trim().to_string(), "pinned"));
    }
    for rule in rules.iter().filter(|x| is_kind(&x.kind)) {
        let any = !rule.label.is_empty()
            || !rule.agent.is_empty()
            || !rule.step_type.is_empty()
            || !rule.job_kind.is_empty();
        let ok = any
            && (rule.label.is_empty() || r.labels.iter().any(|l| eq(l, &rule.label)))
            && (rule.agent.is_empty() || eq(&r.agent, &rule.agent))
            && (rule.step_type.is_empty() || eq(&r.step_type, &rule.step_type))
            && (rule.job_kind.is_empty() || eq(&r.job_kind, &rule.job_kind));
        if ok {
            return Some((rule.kind.clone(), "rule"));
        }
    }
    if r.images {
        return Some(("vision".into(), "rule"));
    }
    if r.prompt.chars().count() > LONG_INPUT {
        return Some(("long_context".into(), "rule"));
    }
    for l in &r.labels {
        if let Some((_, k)) = LABEL_KINDS.iter().find(|(x, _)| eq(x, l)) {
            return Some(((*k).into(), "rule"));
        }
    }
    let agent = r.agent.to_ascii_lowercase();
    if r.step_type == "gate" || agent.contains("review") || r.job_kind == "review" {
        return Some(("review".into(), "rule"));
    }
    if agent.contains("plan") || agent.contains("architect") {
        return Some(("plan".into(), "rule"));
    }
    if r.dispatch == "crew" || !r.crew.is_empty() {
        return Some(("code_smart".into(), "rule"));
    }
    None
}

pub fn input_hash(r: &Request) -> String {
    hex::encode(Sha256::digest(input_text(r).as_bytes()))
}

const SYSTEM: &str = "You sort software tasks for routing. Reply with JSON only: \
{\"kind\": K, \"confidence\": C}. K is one of: code_smart (hard coding: features, bugs, \
security, refactors), code_fast (small edits: typos, docs, config, renames), review (read and \
judge code or a change), plan (design, break down, decide), chat (a question, no code change), \
vision (needs images). C is 0 to 1.";

/// Parses `{"kind": ..., "confidence": ...}` from a reply (tolerating text
/// around the object).
pub fn parse_reply(s: &str) -> Option<(String, f64)> {
    let start = s.find('{')?;
    let end = s.rfind('}')?;
    let v: Value = serde_json::from_str(s.get(start..=end)?).ok()?;
    let k = v["kind"].as_str()?.trim().to_ascii_lowercase();
    let c = v["confidence"].as_f64().unwrap_or(0.0).clamp(0.0, 1.0);
    is_kind(&k).then_some((k, c))
}

/// Asks the first enabled local model (a broker's) what kind `r` is; the
/// answer is cached by input. `None` when no local model is up, the call
/// fails or the answer is unsure.
pub async fn classify(core: &Core, r: &Request) -> Result<Option<(String, f64)>> {
    let text = input_text(r);
    if text.trim().is_empty() {
        return Ok(None);
    }
    let hash = input_hash(r);
    let store = core.store();
    if let Some((k, c)) = store.route_kind_cached(&hash).await? {
        return Ok((c >= MIN_CONFIDENCE).then_some((k, c)));
    }
    let Some(p) = store.llm_providers().await?.into_iter().find(|p| p.enabled) else {
        return Ok(None);
    };
    let mut cut = crate::scrub(&text);
    if cut.len() > CLASSIFY_BYTES {
        let mut i = CLASSIFY_BYTES;
        while !cut.is_char_boundary(i) {
            i -= 1;
        }
        cut.truncate(i);
    }
    let chat = kls_core::llm::client::Chat {
        system: SYSTEM.into(),
        user: cut,
        max_tokens: 60,
        temperature: 0.0,
        timeout: std::time::Duration::from_secs(20),
        purpose: "routing",
    };
    let reply = match kls_core::llm::client::chat(core, &p.id, &chat).await {
        Ok(r) => r,
        Err(e) => {
            tracing::debug!("router: classifier: {e:#}");
            return Ok(None);
        }
    };
    let Some((k, c)) = parse_reply(&reply) else {
        return Ok(None);
    };
    store
        .route_kind_cache_put(&hash, &k, c, &p.served_model_name)
        .await?;
    Ok((c >= MIN_CONFIDENCE).then_some((k, c)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req() -> Request {
        Request {
            prompt: "fix it".into(),
            ..Default::default()
        }
    }

    #[test]
    fn pins_rules_labels_and_shape() {
        let mut r = req();
        assert_eq!(by_rules(&r, &[]), None);
        r.labels = vec!["Typo".into()];
        assert_eq!(by_rules(&r, &[]), Some(("code_fast".into(), "rule")));
        let rules = vec![KindRule {
            label: "typo".into(),
            kind: "review".into(),
            ..Default::default()
        }];
        assert_eq!(
            by_rules(&r, &rules),
            Some(("review".into(), "rule")),
            "configured rules first"
        );
        r.kind = "plan".into();
        assert_eq!(by_rules(&r, &rules), Some(("plan".into(), "pinned")));
        let mut r = req();
        r.images = true;
        assert_eq!(by_rules(&r, &[]).unwrap().0, "vision");
        let mut r = req();
        r.prompt = "x".repeat(LONG_INPUT + 1);
        assert_eq!(by_rules(&r, &[]).unwrap().0, "long_context");
        let mut r = req();
        r.step_type = "gate".into();
        assert_eq!(by_rules(&r, &[]).unwrap().0, "review");
        let mut r = req();
        r.dispatch = "crew".into();
        assert_eq!(by_rules(&r, &[]).unwrap().0, "code_smart");
        // A rule with nothing to match never fires.
        let empty = vec![KindRule {
            kind: "chat".into(),
            ..Default::default()
        }];
        assert_eq!(by_rules(&req(), &empty), None);
    }

    #[test]
    fn replies_parse_or_are_refused() {
        assert_eq!(
            parse_reply(r#"Sure: {"kind":"code_fast","confidence":0.9}"#),
            Some(("code_fast".into(), 0.9))
        );
        assert_eq!(parse_reply(r#"{"kind":"poetry","confidence":1}"#), None);
        assert_eq!(parse_reply("no json"), None);
        assert_eq!(
            parse_reply(r#"{"kind":"review","confidence":7}"#),
            Some(("review".into(), 1.0))
        );
    }
}
