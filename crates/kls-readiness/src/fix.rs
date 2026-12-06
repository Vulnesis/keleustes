//! One-click fixes for readiness actions.
//!
//! The fixes themselves (a closed set, fixed argv, checked arguments) live
//! in [`kls_scan::fix`] so every reporter runs the same code. Here a person
//! asks for one: it runs only for an open action, only while the factory is
//! running (kill switch), and is audited. On this machine it runs in
//! process; for another machine it is queued for that machine's reporter
//! (kls-broker, a satellite, a headless Keleustes on the shared database),
//! which runs it, rescans and answers. Either way the action is then
//! checked as if marked done.

use anyhow::{Result, anyhow, bail};
use kls_core::Core;
use serde::Serialize;
use serde_json::json;
use std::time::Duration;

use crate::model::Remedy;
use crate::{Checked, check_target, complete, machine_key, queue_request, settle, wait_request};

/// How long a fix on another machine may take, its rescan included.
pub const REMOTE_WAIT: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Fixed {
    /// What the fix printed (trimmed).
    pub output: String,
    /// The machine it ran on.
    pub machine_key: String,
    pub checked: Checked,
}

/// Runs one fix on this machine.
pub async fn apply(r: &Remedy) -> Result<String> {
    kls_scan::fix::apply(&r.fix, &r.args).await
}

async fn audit(
    core: &Core,
    who: &str,
    a: &kls_store::readiness::ReadinessAction,
    r: &Remedy,
    outcome: &str,
    error: Option<String>,
) {
    let draft = kls_store::audit::LedgerDraft {
        kind: "readiness.fix".into(),
        actor: who.into(),
        actor_kind: "user".into(),
        msg: format!("readiness fix {}: {outcome}", r.fix),
        subject: json!({ "id": a.id, "fingerprint": a.fingerprint, "machineKey": a.machine_key }),
        payload: json!({ "fix": r.fix, "args": r.args, "outcome": outcome, "error": error }),
        origin: "factory".into(),
        ..Default::default()
    };
    if let Err(e) = core.audit_record(draft).await {
        tracing::warn!("readiness audit: {e:#}");
    }
}

/// Runs remedy `index` of action `id` on the machine it is for, then checks
/// the action.
pub async fn run_fix(core: &Core, id: &str, index: usize, who: &str) -> Result<Fixed> {
    let store = core.store();
    let a = store
        .readiness_action(id)
        .await?
        .ok_or_else(|| anyhow!("no readiness action {id}"))?;
    if a.state != "open" {
        bail!("action {id} is {}", a.state);
    }
    let remedies: Vec<Remedy> = serde_json::from_str(&a.remedies_json)?;
    let r = remedies
        .get(index)
        .ok_or_else(|| anyhow!("action {id} has no remedy {index}"))?;
    if r.kind != "fix" || !kls_scan::fix::FIXES.contains(&r.fix.as_str()) {
        bail!("remedy {index} is not something Keleustes runs; run the command yourself");
    }
    kls_core::control::check(core, "readiness_fix", id, who).await?;

    if a.machine_key == machine_key().await {
        let result = apply(r).await;
        audit(
            core,
            who,
            &a,
            r,
            if result.is_ok() { "ok" } else { "failed" },
            result.as_ref().err().map(|e| format!("{e:#}")),
        )
        .await;
        let output = result?;
        let checked = complete(core, id, who).await?;
        return Ok(Fixed {
            output,
            machine_key: a.machine_key,
            checked,
        });
    }

    // Another machine: its reporter runs it.
    let host = store.readiness_host(&a.machine_key).await?;
    let name = host
        .as_ref()
        .map(|h| h.hostname.clone())
        .unwrap_or_else(|| a.machine_key.clone());
    if host.as_ref().is_none_or(|h| h.state != "live") {
        bail!("{name} is not reporting; run the command there");
    }
    let req = queue_request(
        core,
        &a.machine_key,
        &check_target(&a),
        Some(json!({ "fix": r.fix, "args": r.args })),
        id,
    )
    .await?;
    audit(core, who, &a, r, "queued", None).await;
    let Some(done) = wait_request(core, &req, REMOTE_WAIT).await? else {
        bail!(
            "{name} did not run the fix within {}s (offline, or its reporter does not own the machine)",
            REMOTE_WAIT.as_secs()
        );
    };
    if done.state == "failed" {
        audit(core, who, &a, r, "failed", Some(done.result.clone())).await;
        bail!("the fix failed on {name}: {}", done.result);
    }
    audit(core, who, &a, r, "ok", None).await;
    let checked = settle(core, id, who).await?;
    Ok(Fixed {
        output: done.result,
        machine_key: a.machine_key,
        checked,
    })
}
