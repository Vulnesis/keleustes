//! Freeing what brokers hold: one model server, every server on a broker, or
//! the broker process with its servers. Each is a host action the broker runs,
//! and a click may send it while the kill switch is on
//! ([`crate::hosts::RELEASE_KINDS`]). A broker on this machine that is not
//! linked (revoked, or joined elsewhere) is stopped through its own service.
//!
//! What was stopped stays off: the providers are turned off here and the
//! broker forgets the servers, so neither a restart of the broker nor a login
//! loads a model again.

use anyhow::{Result, bail};
use kls_store::llm::LlmProvider;
use serde_json::json;

use super::{kinds, local, providers, rollout};
use crate::Core;
use crate::hosts::{self, ActionRequest, Origin, request_action};

fn origin() -> Origin {
    Origin::owner("llm")
}

/// Records that a provider's server was stopped.
pub(super) async fn mark_off(core: &Core, mut p: LlmProvider, action: &str) -> Result<()> {
    p.enabled = false;
    p.updated_at = kls_store::now_ms();
    core.store().upsert_llm_provider(&p).await?;
    rollout::stopped(core, &p.id).await?;
    core.emit(
        kinds::PROVIDER_DISABLED,
        &p.id,
        &json!({ "action": action }),
    )
    .await?;
    Ok(())
}

async fn mark_all_off(core: &Core, node_id: &str, action: &str) -> Result<()> {
    for p in core.store().llm_providers().await? {
        if p.node_id == node_id && p.enabled {
            mark_off(core, p, action).await?;
        }
    }
    Ok(())
}

/// Stops one server on a broker, also one whose provider is gone or has
/// moved to another broker.
pub async fn stop_server(core: &Core, node_id: &str, provider_id: &str) -> Result<()> {
    if let Some(p) = core.store().llm_provider(provider_id).await?
        && p.node_id == node_id
    {
        providers::disable(core, provider_id).await?;
        return Ok(());
    }
    request_action(
        core,
        ActionRequest::new(node_id, "server_stop", origin()).param("provider_id", provider_id),
    )
    .await?;
    Ok(())
}

/// Stops every server on a broker, which stays linked. Asks for all of them
/// before it reports a failure. Returns how many were asked to stop.
pub async fn free(core: &Core, node_id: &str) -> Result<usize> {
    let mut ids: Vec<String> = core
        .store()
        .llm_providers()
        .await?
        .into_iter()
        .filter(|p| p.node_id == node_id && p.enabled)
        .map(|p| p.id)
        .collect();
    if let Some((_, s, _)) = core.broker_status_of(node_id).await? {
        ids.extend(s.servers.into_iter().map(|v| v.provider_id));
    }
    ids.sort();
    ids.dedup();
    let mut failed = Vec::new();
    for id in &ids {
        if let Err(e) = stop_server(core, node_id, id).await {
            failed.push(format!("{id}: {e:#}"));
        }
    }
    if !failed.is_empty() {
        bail!("{}", failed.join("; "));
    }
    Ok(ids.len())
}

/// Stops a broker: its servers first, then its process. `here` is the broker
/// on this machine, used when it is this one and cannot take the action.
pub async fn stop_broker(core: &Core, node_id: &str, here: Option<local::Local>) -> Result<()> {
    let r = request_action(core, ActionRequest::new(node_id, "broker_stop", origin())).await;
    let action = match (r, here) {
        (Ok(row), _) => row.id,
        (Err(e), Some(l))
            if l.node_id == node_id
                && matches!(
                    hosts::refusal_of(&e),
                    Some(hosts::Refusal::Offline | hosts::Refusal::NotOffered)
                ) =>
        {
            stop_local(l).await?;
            String::new()
        }
        (Err(e), _) => return Err(e),
    };
    mark_all_off(core, node_id, &action).await
}

/// Stops the broker service on this machine and its servers.
pub async fn stop_local(l: local::Local) -> Result<()> {
    tokio::task::spawn_blocking(move || local::stop(&l.exe)).await?
}

/// Starts the broker service on this machine. One stopped from here loads no
/// model; one stopped by its service manager loads what it ran before.
pub async fn start_local(l: local::Local) -> Result<()> {
    tokio::task::spawn_blocking(move || local::start(&l.exe)).await?
}
