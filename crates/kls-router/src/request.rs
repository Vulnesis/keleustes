//! What a route item asks for, and a person's pin.

use serde::{Deserialize, Serialize};

/// One unit of agent work, as the router sees it. Every field is optional;
/// an empty one means "any".
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Request {
    /// What to do (prompt or brief). Classified when no rule names a kind.
    pub prompt: String,
    /// "owner/name".
    pub repo: String,
    pub cwd: String,
    /// "worker", "crew", "session", "harness" (a third-party harness
    /// session) or "job".
    pub dispatch: String,
    pub agent: String,
    pub crew: String,
    /// The harness id for a harness session ("claude-code", "codex").
    pub harness: String,
    pub mode: String,
    /// A job's kind ("github", "forge", "model"...).
    pub job_kind: String,
    pub labels: Vec<String>,
    /// Tool ids or cli@host the host must have ready (kls-readiness).
    pub needs: Vec<String>,
    /// Pins from the input or the workflow step.
    pub kind: String,
    pub provider: String,
    pub model: String,
    /// "node:<id>"-style pin from the step (`runOn`), as a node id.
    pub node: String,
    /// The workflow step's type ("worker", "crew", "gate"...), for rules.
    pub step_type: String,
    /// Tokens the work is expected to use (budget and credit gates).
    pub est_tokens: i64,
    /// The input carries images.
    pub images: bool,
    /// What of it only belai can do ("its branch"). Empty: a harness run
    /// without belai could do a plain session too.
    pub belai_only: String,
}

/// Where a person said to run it. Soft gates (a window nearly used, a
/// budget alert, hardware busy) are passed when `override_soft` is set;
/// hard ones (offline, no harness, kill switch) never are.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Pin {
    pub node_id: String,
    pub harness: String,
    pub provider: String,
    pub model: String,
    pub override_soft: bool,
    pub by: String,
}

impl Pin {
    pub fn is_set(&self) -> bool {
        !self.node_id.is_empty()
    }
}

/// Input text the classifier sees and the cache keys on.
pub fn input_text(r: &Request) -> String {
    let mut s = r.prompt.trim().to_string();
    if !r.labels.is_empty() {
        s.push_str("\nlabels: ");
        s.push_str(&r.labels.join(", "));
    }
    s
}
