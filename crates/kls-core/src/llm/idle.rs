//! Unloading a model nobody is using. Each provider may carry an idle limit
//! in minutes (none: it stays loaded). The broker reports how long each
//! server has been without a request in flight or queued (`idle_ms`); when a
//! status frame shows a ready server past its provider's limit, the provider
//! is turned off exactly as a person's Unload does ([`providers::disable`]),
//! so it stays off until someone loads it again.

use std::collections::BTreeMap;

use anyhow::Result;
use serde_json::json;

use super::status::{BrokerStatus, ModelServer};
use super::{kinds, providers};
use crate::Core;

/// The settings key holding every provider's limit, as a JSON map of
/// provider id to minutes.
pub const SETTING: &str = "llm.idle_unload";

/// The limit a model loaded from the Load dialog gets unless the person
/// picks another.
pub const DEFAULT_MINUTES: u32 = 30;

/// The limits offered, in minutes; 0 is never.
pub const CHOICES: [(u32, &str); 5] = [
    (15, "after 15 min"),
    (30, "after 30 min"),
    (120, "after 2 h"),
    (480, "after 8 h"),
    (0, "never"),
];

/// "after 30 min", or the minutes for a value not offered.
pub fn label(minutes: u32) -> String {
    CHOICES
        .iter()
        .find(|(m, _)| *m == minutes)
        .map(|(_, l)| l.to_string())
        .unwrap_or_else(|| format!("after {minutes} min"))
}

/// Every provider's limit; a provider not listed has none.
pub async fn limits(core: &Core) -> Result<BTreeMap<String, u32>> {
    Ok(core
        .store()
        .setting(SETTING)
        .await?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default())
}

/// One provider's limit in minutes, 0 for none.
pub async fn limit(core: &Core, provider_id: &str) -> Result<u32> {
    Ok(limits(core).await?.get(provider_id).copied().unwrap_or(0))
}

/// Sets a provider's limit; 0 removes it.
pub async fn set_limit(core: &Core, provider_id: &str, minutes: u32) -> Result<()> {
    let mut all = limits(core).await?;
    if minutes == 0 {
        all.remove(provider_id);
    } else {
        all.insert(provider_id.to_string(), minutes);
    }
    core.store()
        .set_setting(SETTING, &serde_json::to_string(&all)?)
        .await?;
    core.emit(
        kinds::PROVIDER_IDLE_LIMIT,
        provider_id,
        &json!({ "minutes": minutes }),
    )
    .await?;
    Ok(())
}

/// Whether a server has been idle past `minutes` (never when 0): it is
/// ready, nothing is in flight or queued, and it says so for long enough.
pub fn due(minutes: u32, s: &ModelServer) -> bool {
    minutes > 0
        && s.state == "ready"
        && s.in_flight == 0
        && s.queued == 0
        && s.idle_ms >= u64::from(minutes) * 60_000
}

/// Unloads every server in a broker's frame that is past its provider's
/// limit. Returns the providers turned off.
pub async fn check(core: &Core, node_id: &str, s: &BrokerStatus) -> Result<Vec<String>> {
    let all = limits(core).await?;
    if all.is_empty() {
        return Ok(Vec::new());
    }
    let mut off = Vec::new();
    for v in &s.servers {
        let minutes = all.get(&v.provider_id).copied().unwrap_or(0);
        if !due(minutes, v) {
            continue;
        }
        let Some(p) = core.store().llm_provider(&v.provider_id).await? else {
            continue;
        };
        if !p.enabled || p.node_id != node_id {
            continue;
        }
        providers::disable(core, &p.id).await?;
        core.emit(
            kinds::PROVIDER_IDLE_UNLOADED,
            &p.id,
            &json!({ "node": node_id, "minutes": minutes, "idle_ms": v.idle_ms }),
        )
        .await?;
        off.push(p.id);
    }
    Ok(off)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(state: &str, idle_min: u64, in_flight: u32) -> ModelServer {
        ModelServer {
            provider_id: "p".into(),
            state: state.into(),
            idle_ms: idle_min * 60_000,
            in_flight,
            ..Default::default()
        }
    }

    #[test]
    fn only_a_ready_idle_server_past_its_limit_is_due() {
        assert!(due(30, &server("ready", 31, 0)));
        assert!(due(30, &server("ready", 30, 0)));
        assert!(!due(30, &server("ready", 29, 0)));
        assert!(!due(30, &server("ready", 60, 1)));
        assert!(!due(30, &server("loading", 60, 0)));
        assert!(!due(0, &server("ready", 600, 0)));
    }

    struct Online;

    #[async_trait::async_trait]
    impl crate::gateway::NodeGateway for Online {
        async fn online(&self) -> Vec<String> {
            vec!["b1".into()]
        }
        async fn dispatch(&self, _: &str, _: crate::gateway::DispatchSpec) -> Result<String> {
            anyhow::bail!("no dispatches")
        }
        async fn job(
            &self,
            _: Option<&str>,
            _: &str,
            _: &str,
            _: crate::gateway::JobNeeds,
            _: i64,
        ) -> Result<crate::gateway::JobOutcome> {
            anyhow::bail!("no jobs")
        }
    }

    /// A broker `b1` serving provider `p`, which is on.
    async fn serving() -> (Core, tempfile::TempDir) {
        use crate::hosts::{self, HostManage, Inventory};
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path(), None).await.unwrap();
        let store = core.store();
        store
            .insert_join_token_kind("t1", "h", "", i64::MAX, "broker")
            .await
            .unwrap();
        store
            .insert_node_kind("b1", "gpu box", &Default::default(), "s1", "t1", "broker")
            .await
            .unwrap();
        core.set_gateway(std::sync::Arc::new(Online));
        let inv = Inventory {
            at_ms: kls_store::now_ms(),
            manage: HostManage {
                host_actions: hosts::KINDS.iter().map(|(k, _)| k.to_string()).collect(),
                manage_level: "config".into(),
                manage_shell: false,
            },
            ..Default::default()
        };
        hosts::report_inventory(&core, "b1", &inv).await.unwrap();
        super::super::profile_files::register();
        providers::ensure_seed_profiles(&core).await.unwrap();
        providers::save(
            &core,
            providers::ProviderInput {
                id: "p".into(),
                node_id: "b1".into(),
                profile_id: "gemma-4-e2b-llama-vulkan-q4km".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        providers::enable(&core, "p").await.unwrap();
        (core, dir)
    }

    fn frame(idle_min: u64) -> BrokerStatus {
        BrokerStatus {
            servers: vec![server("ready", idle_min, 0)],
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn an_idle_model_past_its_limit_is_unloaded_once() {
        let (core, _dir) = serving().await;
        // No limit: it stays loaded however long it idles.
        assert!(check(&core, "b1", &frame(600)).await.unwrap().is_empty());
        set_limit(&core, "p", 30).await.unwrap();
        assert_eq!(limit(&core, "p").await.unwrap(), 30);
        assert!(check(&core, "b1", &frame(10)).await.unwrap().is_empty());
        assert_eq!(check(&core, "b1", &frame(31)).await.unwrap(), ["p"]);
        let p = core.store().llm_provider("p").await.unwrap().unwrap();
        assert!(!p.enabled, "an idle unload turns the provider off");
        let stops = core
            .store()
            .host_actions("b1", 50)
            .await
            .unwrap()
            .into_iter()
            .filter(|a| a.kind == "server_stop")
            .count();
        assert_eq!(stops, 1);
        // The next frame, still idle, asks for nothing more.
        assert!(check(&core, "b1", &frame(32)).await.unwrap().is_empty());
        // Never removes the limit.
        set_limit(&core, "p", 0).await.unwrap();
        assert!(limits(&core).await.unwrap().is_empty());
    }

    #[test]
    fn labels_name_the_choices() {
        assert_eq!(label(30), "after 30 min");
        assert_eq!(label(0), "never");
        assert_eq!(label(45), "after 45 min");
    }
}
