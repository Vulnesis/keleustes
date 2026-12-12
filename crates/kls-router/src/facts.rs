//! What the router knows about every host when it decides: one snapshot
//! built from what the hosts reported (advert, inventory, status, plan
//! windows, readiness, hardware samples), the queue's reservations, the
//! kill switch, budgets and credit. Gates and scoring read only this.

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use kls_core::Core;
use kls_core::belai::plan::PlanLimit;
use kls_store::HarnessInfo;
use kls_store::now_ms;

/// A heartbeat this recent counts as online when this process holds no link.
const ONLINE_GRACE_MS: i64 = 45_000;
/// Worker slots a host offers when it names none.
pub const DEFAULT_SLOTS: i64 = 4;

/// Hardware a host reported (fresh samples only; `None` fields are unknown).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Machine {
    pub cpu_count: Option<f64>,
    /// Load average over the last minutes, smoothed (5 min of samples).
    pub load1: Option<f64>,
    pub ram_free: Option<f64>,
    pub ram_total: Option<f64>,
    pub disk_free: Option<f64>,
    /// Free VRAM of the GPU with the most.
    pub vram_free: Option<f64>,
    pub gpu_util: Option<f64>,
}

/// One host, as the gates see it.
#[derive(Clone, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostFacts {
    pub node_id: String,
    pub name: String,
    /// "node" (belai) or "broker".
    pub kind: String,
    pub online: bool,
    pub revoked: bool,
    /// Keleustes runs harnesses here itself, without belai.
    pub harness_only: bool,
    pub harnesses: Vec<HarnessInfo>,
    /// Providers the host has keys or logins for.
    pub providers: Vec<String>,
    /// Models per provider the host offers (empty: any).
    pub models: BTreeMap<String, Vec<String>>,
    pub agents: Vec<String>,
    pub crews: Vec<String>,
    pub advertises_agents: bool,
    pub trusted_dirs: Vec<String>,
    pub can_clone: bool,
    pub dispatch_kinds: Vec<String>,
    pub job_kinds: Vec<String>,
    pub slots_max: i64,
    /// Open dispatched sessions plus reservations.
    pub slots_used: i64,
    pub plan: Vec<PlanLimit>,
    /// Readiness: tools, runners and signed-in forge CLIs (None: unknown).
    pub caps: Option<kls_readiness::capabilities::HostCaps>,
    pub machine: Machine,
}

/// Credit left on a provider key, as the gate sees it.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Credit {
    /// Dollars left (balance less tracked spend since it was true).
    pub left_usd: f64,
    pub low_at: f64,
    pub exhausted: bool,
    pub source: String,
}

/// Everything one decision reads.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub now: i64,
    pub hosts: Vec<HostFacts>,
    /// The kill switch or a maintenance window, when it holds work.
    pub halted: Option<String>,
    /// Used fraction at which a window counts as nearly used.
    pub skip_at: f64,
    /// Providers with a tracked credit (absent: not tracked, never gated).
    pub credit: HashMap<String, Credit>,
    pub budgets: Vec<kls_core::vault::BudgetStatus>,
    /// Provider id → (default model, fast model, models) from the vault.
    pub providers: BTreeMap<String, kls_store::vault::Provider>,
}

/// Providers a harness spends on, from the key variables it takes and a
/// table of the well-known ones.
pub fn harness_providers(h: &HarnessInfo) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |p: &str| {
        if !out.iter().any(|x| x == p) {
            out.push(p.to_string());
        }
    };
    let known: &[(&str, &str)] = &[
        ("claude", "anthropic"),
        ("codex", "openai"),
        ("openai", "openai"),
        ("gemini", "google"),
        ("jules", "google"),
        ("mistral", "mistral"),
        ("vibe", "mistral"),
        ("openrouter", "openrouter"),
    ];
    let id = h.id.to_ascii_lowercase();
    for (word, p) in known {
        if id.contains(word) {
            add(p);
        }
    }
    for e in &h.grant_env {
        let e = e.to_ascii_uppercase();
        for (env, p) in [
            ("ANTHROPIC", "anthropic"),
            ("OPENAI", "openai"),
            ("GEMINI", "google"),
            ("GOOGLE", "google"),
            ("MISTRAL", "mistral"),
            ("OPENROUTER", "openrouter"),
        ] {
            if e.starts_with(env) {
                add(p);
            }
        }
    }
    out
}

/// Builds the snapshot. `reserved` holds reservations already counted per
/// node (the store's, read once here).
pub async fn snapshot(core: &Core) -> Result<Snapshot> {
    let store = core.store();
    let now = now_ms();
    let linked: Vec<String> = match core.gateway() {
        Ok(g) => g.online().await,
        Err(_) => Vec::new(),
    };
    let nodes = store.nodes().await?;
    let open = store
        .sessions(&kls_store::sessions::SessionQuery {
            open_only: true,
            limit: 5000,
            ..Default::default()
        })
        .await
        .unwrap_or_default();
    let mut busy: HashMap<String, i64> = HashMap::new();
    for s in open.iter().filter(|s| !s.dispatch_id.is_empty()) {
        *busy.entry(s.node_id.clone()).or_default() += 1;
    }
    for r in store.route_reservations(now).await? {
        *busy.entry(r.node_id.clone()).or_default() += r.slots;
    }
    let ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
    let caps = kls_readiness::capabilities::for_nodes(core, &ids)
        .await
        .unwrap_or_default();
    let machines = crate::series::machines(core, now).await.unwrap_or_default();
    let mut hosts = Vec::new();
    for n in &nodes {
        let inv = kls_core::hosts::inventory(core, &n.id)
            .await
            .ok()
            .flatten()
            .map(|(_, i)| i);
        let caps_max = n.host.capabilities.max_sessions as i64;
        let slots_max = match inv
            .as_ref()
            .map(|i| i.limits.max_sessions as i64)
            .filter(|m| *m > 0)
        {
            Some(m) => m,
            None if caps_max > 0 => caps_max,
            None => DEFAULT_SLOTS,
        };
        let online = linked.contains(&n.id)
            || (n.revoked_at.is_none()
                && n.last_seen_at.is_some_and(|t| now - t < ONLINE_GRACE_MS));
        let c = &n.host.capabilities;
        hosts.push(HostFacts {
            node_id: n.id.clone(),
            name: n.name.clone(),
            kind: n.kind.clone(),
            online,
            revoked: n.revoked_at.is_some(),
            harness_only: c.harness_only,
            harnesses: n.host.harnesses.clone(),
            providers: c.providers.iter().map(|p| p.to_ascii_lowercase()).collect(),
            models: c
                .models
                .iter()
                .map(|m| (m.provider.to_ascii_lowercase(), m.models.clone()))
                .collect(),
            agents: n
                .host
                .agents
                .iter()
                .cloned()
                .chain(c.agent_routes.iter().map(|r| r.name.clone()))
                .collect(),
            crews: n.host.crews.clone(),
            advertises_agents: kls_core::belai::advertises_agents(&n.host),
            trusted_dirs: n.host.trusted_dirs.clone(),
            can_clone: c.can_clone,
            // Nothing of belai's fits a host without belai.
            dispatch_kinds: if c.harness_only {
                vec!["harness".into()]
            } else {
                c.dispatch_kinds.clone()
            },
            job_kinds: c.job_kinds.clone(),
            slots_max,
            slots_used: busy.get(&n.id).copied().unwrap_or(0),
            plan: core.node_plan_limits(&n.id).await.unwrap_or_default(),
            caps: caps.get(&n.id).cloned(),
            machine: machines.get(&n.id).cloned().unwrap_or_default(),
        });
    }
    // A linked node with no stored record yet (it has not said what it
    // offers): a candidate that knows nothing, so no gate refuses it.
    for id in linked.iter().filter(|id| !ids.contains(id)) {
        hosts.push(HostFacts {
            node_id: id.clone(),
            name: id.clone(),
            kind: "node".into(),
            online: true,
            slots_max: DEFAULT_SLOTS,
            slots_used: busy.get(id).copied().unwrap_or(0),
            machine: machines.get(id).cloned().unwrap_or_default(),
            ..Default::default()
        });
    }
    let halted = match kls_core::control::state(core).await {
        Ok(s) if s.mode.running() => kls_core::control::window_hold(core, "dispatch", now)
            .await
            .unwrap_or(None),
        Ok(s) => Some(format!("the factory is {}", s.mode.as_str())),
        Err(e) => Some(format!("the factory state cannot be read: {e:#}")),
    };
    Ok(Snapshot {
        now,
        hosts,
        halted,
        skip_at: kls_core::belai::plan::skip_at(core).await,
        credit: crate::credit::views(core).await.unwrap_or_default(),
        budgets: kls_core::vault::budget_statuses(core)
            .await
            .unwrap_or_default(),
        providers: store
            .providers()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|p| (p.id.clone(), p))
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harness_providers_from_id_and_keys() {
        let h = HarnessInfo {
            id: "claude-code".into(),
            ..Default::default()
        };
        assert_eq!(harness_providers(&h), vec!["anthropic"]);
        let h = HarnessInfo {
            id: "aider".into(),
            grant_env: vec!["OPENAI_API_KEY".into(), "ANTHROPIC_API_KEY".into()],
            ..Default::default()
        };
        assert_eq!(harness_providers(&h), vec!["openai", "anthropic"]);
        let h = HarnessInfo {
            id: "goose".into(),
            ..Default::default()
        };
        assert!(harness_providers(&h).is_empty());
    }
}
