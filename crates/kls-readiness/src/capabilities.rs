//! What each machine can run, for the engine: a workflow step that names
//! the tools it needs (`needs: [semgrep, gh]`) goes to a node whose machine
//! has them ready — installed, or (for tools a CI runner can run) through
//! `act`/`gitlab-ci-local` with a container engine — and waits, naming what
//! is missing, when no online node has them. This works for every harness:
//! the facts come from the reporters, not from the harness.
//!
//! A node maps to its machine through the readiness reporters: kls-broker,
//! a satellite and belai each report (or heartbeat) under their node id.

use std::collections::{BTreeSet, HashMap};

use anyhow::Result;
use kls_core::Core;
use serde::Serialize;

/// What one machine has.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostCaps {
    pub machine_key: String,
    pub hostname: String,
    /// Catalogue tool ids installed ("semgrep", "gh", "docker", ...).
    pub tools: BTreeSet<String>,
    /// CI runners that can run here (installed with a container engine):
    /// "act", "gitlab-ci-local".
    pub runners: BTreeSet<String>,
    /// Forge hosts whose CLI is signed in ("gh@github.com").
    pub signed_in: BTreeSet<String>,
    /// "live", "stale" or "archived".
    pub state: String,
}

impl HostCaps {
    /// Whether `need` (a tool id, or "cli@host" for a signed-in forge CLI)
    /// is ready here; the way it is ready ("native", "runner:act").
    pub fn ready(&self, need: &str) -> Option<String> {
        if need.contains('@') {
            return self
                .signed_in
                .contains(need)
                .then(|| "signed in".to_string());
        }
        if self.tools.contains(need) {
            return Some("native".into());
        }
        // A tool CI runs in a container: ready through a runner.
        let containerised = kls_scan::catalog::by_id(need)
            .is_some_and(|t| !t.images.is_empty() || !t.uses.is_empty());
        if containerised && let Some(r) = self.runners.iter().next() {
            return Some(format!("runner:{r}"));
        }
        None
    }

    /// The needs not ready here.
    pub fn missing<'a>(&self, needs: &'a [String]) -> Vec<&'a str> {
        needs
            .iter()
            .map(String::as_str)
            .filter(|n| self.ready(n).is_none())
            .collect()
    }
}

/// Whether a `needs` entry names something readiness knows: a catalogue
/// tool id, or "gh|glab|tea@host".
pub fn known_need(need: &str) -> bool {
    match need.split_once('@') {
        Some((cli, host)) => {
            matches!(cli, "gh" | "glab" | "tea") && kls_scan::fix::valid_host(host)
        }
        None => kls_scan::catalog::by_id(need).is_some(),
    }
}

/// Each machine's capabilities, from its stored facts.
pub async fn of_machine(core: &Core, machine_key: &str) -> Result<Option<HostCaps>> {
    let store = core.store();
    let Some(h) = store.readiness_host(machine_key).await? else {
        return Ok(None);
    };
    let tools: BTreeSet<String> = store
        .readiness_tools(machine_key)
        .await?
        .iter()
        .map(|t| kls_scan::probe::tool_id(&t.name).to_string())
        .collect();
    let engine = tools.contains("docker") || tools.contains("podman");
    let runners = ["act", "gitlab-ci-local"]
        .into_iter()
        .filter(|r| engine && tools.contains(*r))
        .map(str::to_string)
        .collect();
    let clis: Vec<crate::facts::ForgeCli> =
        serde_json::from_str(&h.forge_clis_json).unwrap_or_default();
    let signed_in = clis
        .iter()
        .filter(|c| c.signed_in)
        .map(|c| format!("{}@{}", c.cli, c.host))
        .collect();
    Ok(Some(HostCaps {
        machine_key: machine_key.to_string(),
        hostname: h.hostname,
        tools,
        runners,
        signed_in,
        state: h.state,
    }))
}

/// The capabilities of each node's machine (nodes with no readiness facts
/// are left out: unknown, not unable).
pub async fn for_nodes(core: &Core, node_ids: &[String]) -> Result<HashMap<String, HostCaps>> {
    let store = core.store();
    let mut by_machine: HashMap<String, Option<HostCaps>> = HashMap::new();
    let mut out = HashMap::new();
    for h in store.readiness_hosts().await? {
        for r in store.readiness_reporters(&h.machine_key).await? {
            if !node_ids.contains(&r.reporter_id) {
                continue;
            }
            if !by_machine.contains_key(&h.machine_key) {
                by_machine.insert(
                    h.machine_key.clone(),
                    of_machine(core, &h.machine_key).await?,
                );
            }
            if let Some(Some(c)) = by_machine.get(&h.machine_key) {
                out.insert(r.reporter_id.clone(), c.clone());
            }
        }
    }
    Ok(out)
}

/// Narrows `online` to the nodes that can run a step needing `needs`:
/// those known to have everything ready, else those not known either way.
/// `Err` names what is missing when every known node lacks something and
/// none is unknown.
pub async fn route(
    core: &Core,
    online: Vec<String>,
    needs: &[String],
) -> Result<Vec<String>, String> {
    if needs.is_empty() || online.is_empty() {
        return Ok(online);
    }
    let caps = for_nodes(core, &online)
        .await
        .map_err(|e| format!("readiness: {e:#}"))?;
    let ready: Vec<String> = online
        .iter()
        .filter(|n| {
            caps.get(*n)
                .is_some_and(|c| c.state == "live" && c.missing(needs).is_empty())
        })
        .cloned()
        .collect();
    if !ready.is_empty() {
        return Ok(ready);
    }
    let unknown: Vec<String> = online
        .iter()
        .filter(|n| !caps.contains_key(*n))
        .cloned()
        .collect();
    if !unknown.is_empty() {
        return Ok(unknown);
    }
    let mut missing: BTreeSet<&str> = BTreeSet::new();
    for c in caps.values() {
        missing.extend(c.missing(needs));
    }
    Err(format!(
        "no online node has {} ready (see keleustes readiness list)",
        missing.into_iter().collect::<Vec<_>>().join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ready_natively_through_a_runner_or_signed_in() {
        let mut c = HostCaps {
            tools: ["semgrep".to_string()].into(),
            ..Default::default()
        };
        assert_eq!(c.ready("semgrep").as_deref(), Some("native"));
        assert_eq!(c.ready("trivy"), None);
        c.runners.insert("act".into());
        // trivy runs from its image under act.
        assert_eq!(c.ready("trivy").as_deref(), Some("runner:act"));
        // A forge CLI has no image: a runner does not make it ready.
        assert_eq!(c.ready("gh"), None);
        c.signed_in.insert("gh@github.com".into());
        assert_eq!(c.ready("gh@github.com").as_deref(), Some("signed in"));
        let needs = vec!["semgrep".to_string(), "gh".to_string()];
        assert_eq!(c.missing(&needs), vec!["gh"]);
    }
}
