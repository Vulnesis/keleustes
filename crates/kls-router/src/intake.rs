//! Arbitrary inputs (CLI, HTTP, chat): submitted to the queue, and once
//! routed, dispatched to the chosen host as a session, worker, crew or
//! harness session.

use anyhow::{Result, bail};
use kls_core::Core;
use kls_store::router::RouteItem;
use serde_json::Value;

use crate::queue::{self, Submit};
use crate::request::Request;

/// Submits an input from the intake API and routes it at once.
pub async fn submit(
    core: &Core,
    request: Request,
    event: Value,
    priority: i64,
    who: &str,
) -> Result<(RouteItem, queue::Outcome)> {
    submit_from(core, "intake", request, event, priority, who).await
}

/// [submit] from a named source (`intake`, or `console` for the new-session
/// dialog's Auto host).
pub async fn submit_from(
    core: &Core,
    source: &str,
    request: Request,
    event: Value,
    priority: i64,
    who: &str,
) -> Result<(RouteItem, queue::Outcome)> {
    if request.prompt.trim().is_empty() && request.agent.is_empty() && request.crew.is_empty() {
        bail!("say what to do: a prompt, an agent or a crew");
    }
    if request.prompt.len() > 256 * 1024 {
        bail!("the prompt is over 256 KiB");
    }
    if !request.kind.is_empty() && !crate::kinds::is_kind(&request.kind) {
        bail!(
            "unknown kind {}; one of {}",
            request.kind,
            crate::kinds::KINDS.join(", ")
        );
    }
    let item = queue::submit(
        core,
        Submit {
            source: source.into(),
            source_ref: who.into(),
            event,
            request,
            priority,
            pin: None,
        },
    )
    .await?;
    let out = queue::route_one(core, &item.id, &format!("{who}:submit")).await?;
    let item = core.store().route_item(&item.id).await?.unwrap_or(item);
    Ok((item, out))
}

/// Sends a routed intake item to its host.
pub async fn dispatch_routed(core: &Core, item: &RouteItem) -> Result<String> {
    let Some(d) = queue::decision_of(item) else {
        bail!("the item has no decision");
    };
    let Some(c) = d.chosen else {
        bail!("the item was not routed");
    };
    let r = queue::request_of(item);
    let c = c.candidate;
    let harness = c.harness != "belai" && c.harness != "job";
    let kind = match r.dispatch.as_str() {
        _ if harness => "session".to_string(),
        "worker" | "crew" => r.dispatch.clone(),
        _ if !r.crew.is_empty() => "crew".into(),
        _ if !r.agent.is_empty() => "worker".into(),
        _ => "session".into(),
    };
    let mut spec = kls_core::gateway::DispatchSpec {
        kind,
        cwd: r.cwd.clone(),
        repo: r.repo.clone(),
        prompt: r.prompt.clone(),
        provider: c.provider.clone(),
        model: c.model.clone(),
        agent: r.agent.clone(),
        crew: r.crew.clone(),
        mode: r.mode.clone(),
        vault_providers: if c.provider.is_empty() || harness {
            Vec::new()
        } else {
            vec![c.provider.clone()]
        },
        origin_json:
            serde_json::json!({ "actor": "router", "routeItem": item.id, "source": item.source })
                .to_string(),
        ..Default::default()
    };
    if harness {
        // A harness runs on the host's own login (no key leaves the vault).
        spec.harness = c.harness.clone();
        spec.harness_mode = r.mode.clone();
        if !c.cwd.is_empty() {
            // It stands in for belai.
            spec.harness_mode = crate::decide::harness_mode(&r.mode).into();
            spec.cwd = c.cwd.clone();
            spec.mode = String::new();
        }
        spec.harness_keys = "own_login".into();
    }
    let origin = kls_core::hosts::Origin {
        actor: "router".into(),
        surface: format!("routing/{}", item.source),
        ..Default::default()
    };
    let id =
        kls_core::sessions::start::dispatch(core, &c.node_id, spec, &Default::default(), &origin)
            .await?;
    queue::dispatched(core, &item.id).await?;
    Ok(id)
}
