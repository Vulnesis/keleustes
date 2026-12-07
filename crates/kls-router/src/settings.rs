//! Router settings (all optional; defaults documented in docs/routing.md).

use std::collections::BTreeMap;

use kls_core::Core;

use crate::decide::Weights;
use crate::kinds::KindRule;
use crate::series::Retention;

pub mod keys {
    /// The kind an input gets when no rule and no classifier names one.
    pub const DEFAULT_KIND: &str = "router.default_kind";
    /// JSON array of `{label, agent, stepType, jobKind, kind}`.
    pub const KIND_RULES: &str = "router.kind_rules";
    /// JSON object kind → ["provider/model", ...], best first.
    pub const TIERS: &str = "router.tiers";
    /// JSON object of score weights.
    pub const WEIGHTS: &str = "router.weights";
    /// "on" (default) or "off": ask a local model what kind an input is.
    pub const CLASSIFIER: &str = "router.classifier";
    /// Hours an item may stay parked before it fails (the engine's
    /// `autonomy.no_host_ttl_hours` when unset).
    pub const PARK_TTL_HOURS: &str = "router.park_ttl_hours";
    pub const RETENTION_1M_HOURS: &str = "router.retention_1m_hours";
    pub const RETENTION_15M_DAYS: &str = "router.retention_15m_days";
    pub const RETENTION_1H_DAYS: &str = "router.retention_1h_days";
    /// Desktop notice when an item parks ("on" by default).
    pub const NOTIFY: &str = "notify.routing";
}

/// Registers the router's settings with the settings document (Settings
/// screen, `keleustes config`, YAML import and export). Idempotent.
pub fn register() {
    use kls_core::audit::config::{Field, Kind, register_extra};
    register_extra(
        "routing",
        "Routing",
        "Every unit of agent work waits in one queue until a harness, model and host can take it: rules (then a local model) name the kind, gates refuse what cannot run (offline, full, plan window used, no credit, budget, overloaded), and a score picks among the rest. See docs/routing.md.",
        vec![
            Field::new(keys::DEFAULT_KIND, "Kind when nothing names one", Kind::Enum, "code_smart").opts(&[
                ("code_smart", "code_smart: careful code work"),
                ("code_fast", "code_fast: small, quick changes"),
                ("review", "review"),
                ("plan", "plan"),
                ("chat", "chat"),
                ("vision", "vision"),
                ("long_context", "long_context"),
                ("local_only", "local_only: never leaves your machines"),
            ]),
            Field::new(keys::CLASSIFIER, "Ask a local model for the kind", Kind::Bool, "true")
                .help("Only when no rule names a kind; answers below 60% confidence are ignored. Uses the first enabled local model provider."),
            Field::new(keys::KIND_RULES, "Kind rules (JSON)", Kind::Str, "")
                .help("A list of {label, agent, stepType, jobKind, kind}; the first that matches names the kind."),
            Field::new(keys::TIERS, "Models per kind (JSON)", Kind::Str, "")
                .help("{\"code_smart\": [\"anthropic/claude-opus\", …]} best first. Unset: each factory provider's default model (fast model for quick kinds)."),
            Field::new(keys::WEIGHTS, "Score weights (JSON)", Kind::Str, "")
                .help("{tier, quota, credit, slots, hardware, repo, startup, cost}; defaults 3, 2, 1, 2, 1, 1.5, 0.5, 1."),
            Field::new(keys::PARK_TTL_HOURS, "Parked work waits before it fails for", Kind::Num, "")
                .unit("hours")
                .range(0.0, 720.0)
                .help("Unset: the autonomy no-host timeout."),
            Field::new(keys::RETENTION_1M_HOURS, "Keep 1-minute host samples", Kind::Int, "48").unit("hours").step(12.0).range(3.0, 336.0),
            Field::new(keys::RETENTION_15M_DAYS, "Keep 15-minute host samples", Kind::Int, "30").unit("days").step(5.0).range(1.0, 366.0),
            Field::new(keys::RETENTION_1H_DAYS, "Keep hourly host samples", Kind::Int, "400").unit("days").step(30.0).range(1.0, 3650.0),
        ],
    );
    register_extra(
        "notifications",
        "",
        "",
        vec![Field::new(keys::NOTIFY, "Work nothing can take", Kind::Bool, "true")
            .help("One notice when work parks (every host, harness or model refused it), and when a provider's credit runs low or out.")],
    );
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub default_kind: String,
    pub kind_rules: Vec<KindRule>,
    pub tiers: BTreeMap<String, Vec<String>>,
    pub weights: Weights,
    pub classifier: bool,
    pub park_ttl_ms: i64,
    pub retention: Retention,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            default_kind: "code_smart".into(),
            kind_rules: Vec::new(),
            tiers: BTreeMap::new(),
            weights: Weights::default(),
            classifier: true,
            park_ttl_ms: 6 * 3_600_000,
            retention: Retention::default(),
        }
    }
}

async fn get(core: &Core, key: &str) -> Option<String> {
    core.store()
        .setting(key)
        .await
        .ok()
        .flatten()
        .filter(|v| !v.trim().is_empty())
}

fn num(v: Option<String>) -> Option<f64> {
    v.and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|x| x.is_finite() && *x > 0.0)
}

pub async fn load(core: &Core) -> Settings {
    let mut s = Settings::default();
    if let Some(k) = get(core, keys::DEFAULT_KIND).await
        && crate::kinds::is_kind(k.trim())
    {
        s.default_kind = k.trim().into();
    }
    if let Some(v) = get(core, keys::KIND_RULES).await {
        s.kind_rules = serde_json::from_str(&v).unwrap_or_default();
    }
    if let Some(v) = get(core, keys::TIERS).await {
        s.tiers = serde_json::from_str(&v).unwrap_or_default();
    }
    if let Some(v) = get(core, keys::WEIGHTS).await {
        s.weights = serde_json::from_str(&v).unwrap_or_default();
    }
    if let Some(v) = get(core, keys::CLASSIFIER).await {
        s.classifier = !matches!(v.trim(), "off" | "false" | "0");
    }
    let ttl_h = match num(get(core, keys::PARK_TTL_HOURS).await) {
        Some(h) => Some(h),
        None => kls_core::audit::config::Effective::load(core)
            .await
            .ok()
            .map(|e| e.no_host_ttl_ms as f64 / 3_600_000.0)
            .filter(|h| *h > 0.0),
    };
    if let Some(h) = ttl_h {
        s.park_ttl_ms = (h.min(24.0 * 30.0) * 3_600_000.0) as i64;
    }
    if let Some(h) = num(get(core, keys::RETENTION_1M_HOURS).await) {
        s.retention.keep_1m = (h.clamp(3.0, 24.0 * 14.0) * 3_600_000.0) as i64;
    }
    if let Some(d) = num(get(core, keys::RETENTION_15M_DAYS).await) {
        s.retention.keep_15m = (d.clamp(1.0, 366.0) * 86_400_000.0) as i64;
    }
    if let Some(d) = num(get(core, keys::RETENTION_1H_DAYS).await) {
        s.retention.keep_1h = (d.clamp(1.0, 3650.0) * 86_400_000.0) as i64;
    }
    s
}

pub async fn notify_on(core: &Core) -> bool {
    !matches!(
        get(core, keys::NOTIFY).await.as_deref().map(str::trim),
        Some("off" | "false" | "0")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use kls_core::audit::config;

    /// The unset park TTL reads as unset rather than recursing forever
    /// (it overflowed the stack when the window loaded the settings).
    #[test]
    fn an_unset_park_ttl_decodes() {
        register();
        let f = config::field(keys::PARK_TTL_HOURS).expect("registered");
        assert_eq!(config::decode(f, ""), serde_json::Value::Null);
        assert_eq!(config::decode(f, "12"), serde_json::json!(12.0));
        for f in config::fields() {
            let _ = config::decode(f, "not a value");
        }
    }
}
