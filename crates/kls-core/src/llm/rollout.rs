//! Starting a provider's server with a changed launch profile, and going
//! back when it does not get ready.
//!
//! [`send`] is the only way a profile reaches a broker. It notes what was
//! sent; the broker's status frames then say how it went ([`observe`]):
//!
//! - ready: this is now the profile to go back to;
//! - crashed, refused, or not ready in [`READY_WITHIN_MS`]: the last profile
//!   that got ready is sent again, and the new one is marked failed. It is
//!   not tried again until it changes or a person picks it.
//!
//! A profile file that changes ([`super::profile_files`]) only marks the
//! running servers that use it ([`changed`]); the process their broker is
//! linked to sends it on the next frame.

use anyhow::Result;
use kls_llm_presets::LaunchProfile;
use kls_store::host::HostActionRow;
use kls_store::llm::LlmProvider;
use kls_store::llm_runs::{ProviderRun, SETTLED, TRYING, WANTED};
use serde_json::json;

use super::status::BrokerStatus;
use super::{kinds, providers};
use crate::Core;
use crate::hosts::{ActionRequest, Origin, request_action};

/// Long enough for a runtime that downloads its own model.
pub const READY_WITHIN_MS: i64 = 30 * 60_000;

/// Brokers send a frame every 5 s, so one this long after the start is
/// about the new server, not the one it replaced.
const SETTLE_MS: i64 = 6_000;

/// The profile in `text`, if `p` can run it.
fn usable(text: &str, p: &LlmProvider) -> Option<LaunchProfile> {
    serde_json::from_str::<LaunchProfile>(text)
        .ok()
        .filter(|x| x.served_model_name == p.served_model_name && x.validate().is_ok())
}

/// Whether the profile in `text` starts the same server as `p`: they differ
/// at most in what is only shown.
pub fn starts_same(text: &str, p: &LaunchProfile) -> bool {
    serde_json::from_str::<LaunchProfile>(text).is_ok_and(|x| {
        LaunchProfile {
            id: p.id.clone(),
            name: p.name.clone(),
            card: p.card.clone(),
            preferred: p.preferred,
            labels: p.labels.clone(),
            ..x
        } == *p
    })
}

/// The profile to start a provider's server with: its own, or the last one
/// that got ready when its own has failed.
pub async fn profile_for(core: &Core, p: &LlmProvider) -> Result<LaunchProfile> {
    let own = providers::profile(core, &p.profile_id).await?;
    let run = core.store().provider_run(&p.id).await?;
    if starts_same(&run.failed_json, &own)
        && let Some(last) = usable(&run.ready_json, p)
    {
        return Ok(last);
    }
    Ok(own)
}

/// Asks the broker to run `prof`, and notes it. `kind` is `server_start` or
/// `profile_switch`.
pub async fn send(
    core: &Core,
    p: &LlmProvider,
    prof: &LaunchProfile,
    kind: &str,
) -> Result<HostActionRow> {
    let text = serde_json::to_string(prof)?;
    let mut req = ActionRequest::new(&p.node_id, kind, Origin::owner("llm"))
        .param("provider_id", &p.id)
        .param("profile", &text);
    if kind == "server_start" {
        req = req.param("key_hashes", &p.key_sha256);
    }
    let row = request_action(core, req).await?;
    let run = core.store().provider_run(&p.id).await?;
    core.store()
        .put_provider_run(&ProviderRun {
            trial: if starts_same(&run.ready_json, prof) {
                SETTLED
            } else {
                TRYING
            },
            sent_json: text,
            sent_at: kls_store::now_ms(),
            action_id: row.id.clone(),
            ..run
        })
        .await?;
    Ok(row)
}

/// Lets a profile that failed on this provider be tried again.
pub async fn forgive(core: &Core, id: &str) -> Result<()> {
    let run = core.store().provider_run(id).await?;
    if run.failed_json.is_empty() {
        return Ok(());
    }
    core.store()
        .put_provider_run(&ProviderRun {
            failed_json: String::new(),
            failed_why: String::new(),
            failed_at: 0,
            ..run
        })
        .await
}

/// Tries a provider's own profile again after it failed.
pub async fn retry(core: &Core, id: &str) -> Result<()> {
    forgive(core, id).await?;
    let p = core.store().llm_provider(id).await?;
    if p.is_some_and(|p| p.enabled) {
        core.store().want_provider_run(id).await?;
    }
    Ok(())
}

/// Stops judging a server that is being turned off.
pub async fn stopped(core: &Core, id: &str) -> Result<()> {
    let run = core.store().provider_run(id).await?;
    if run.trial == SETTLED {
        return Ok(());
    }
    let now = ProviderRun {
        trial: SETTLED,
        ..run.clone()
    };
    core.store().settle_provider_run(&run, &now).await?;
    Ok(())
}

/// The providers that are on and use a profile.
pub async fn running(core: &Core, profile_id: &str) -> Result<Vec<LlmProvider>> {
    let mut all = core.store().llm_providers().await?;
    all.retain(|p| p.enabled && p.profile_id == profile_id);
    Ok(all)
}

/// A profile file changed: the servers that run it take it.
pub async fn changed(core: &Core, profile_id: &str) -> Result<()> {
    for p in running(core, profile_id).await? {
        core.store().want_provider_run(&p.id).await?;
    }
    Ok(())
}

/// Takes in a broker's frame: sends what changed, and settles what was sent.
pub async fn observe(core: &Core, node_id: &str, s: &BrokerStatus) -> Result<()> {
    observe_at(core, node_id, s, kls_store::now_ms()).await
}

async fn observe_at(core: &Core, node_id: &str, s: &BrokerStatus, now: i64) -> Result<()> {
    for p in core.store().llm_providers().await? {
        if p.node_id == node_id
            && p.enabled
            && p.managed
            && let Err(e) = observe_one(core, p, s, now).await
        {
            tracing::warn!("launch profile of a provider on {node_id}: {e:#}");
        }
    }
    Ok(())
}

async fn observe_one(core: &Core, p: LlmProvider, s: &BrokerStatus, at: i64) -> Result<()> {
    let run = core.store().provider_run(&p.id).await?;
    if run.trial == WANTED {
        return take(core, &p, run).await;
    }
    if run.sent_json.is_empty() || (run.trial == SETTLED && run.ready_json == run.sent_json) {
        return Ok(());
    }
    let state = s
        .servers
        .iter()
        .find(|v| v.provider_id == p.id)
        .map(|v| (v.state.as_str(), v.last_error_class.as_str()));
    // A server started before runs were kept has no action.
    let mut since = run.sent_at;
    if !run.action_id.is_empty() {
        let Some(a) = core.store().host_action(&run.action_id).await? else {
            return Ok(());
        };
        if !a.settled() {
            return Ok(());
        }
        if a.state != "done" {
            if run.trial == TRYING {
                // Refused before anything stopped: the old server still runs.
                let runs = matches!(state, Some(("ready" | "degraded", _)));
                let why = match a.error.as_str() {
                    "" => format!("the broker did not take it ({})", a.state),
                    e => format!("the broker did not take it: {e}"),
                };
                return go_back(core, p, run, &why, !runs).await;
            }
            return Ok(());
        }
        since = a.finished_at.unwrap_or(run.sent_at);
    }
    let age = at - since;
    if age < SETTLE_MS {
        return Ok(());
    }
    match state {
        Some(("ready", _)) => {
            let mut now = ProviderRun {
                ready_json: run.sent_json.clone(),
                trial: SETTLED,
                ..run.clone()
            };
            // It got there after all.
            if now.failed_json == now.ready_json {
                now.failed_json.clear();
                now.failed_why.clear();
            }
            core.store().settle_provider_run(&run, &now).await?;
        }
        _ if run.trial != TRYING => {}
        Some(("crashed", class)) => {
            let why = match class {
                "" => "the server crashed".to_string(),
                c => format!("the server crashed ({c})"),
            };
            go_back(core, p, run, &why, true).await?;
        }
        _ if age > READY_WITHIN_MS => {
            let why = format!("not ready after {} minutes", READY_WITHIN_MS / 60_000);
            go_back(core, p, run, &why, true).await?;
        }
        _ => {}
    }
    Ok(())
}

/// Sends a changed profile to the server that runs it.
async fn take(core: &Core, p: &LlmProvider, run: ProviderRun) -> Result<()> {
    let settled = ProviderRun {
        trial: SETTLED,
        ..run.clone()
    };
    if !core.store().settle_provider_run(&run, &settled).await? {
        return Ok(());
    }
    let prof = profile_for(core, p).await?;
    if starts_same(&run.sent_json, &prof) {
        return Ok(());
    }
    switch(core, p, &prof).await
}

/// Sends `prof` to a running server. One that cannot be sent (the kill
/// switch) is not tried again: the server's next start takes it.
async fn switch(core: &Core, p: &LlmProvider, prof: &LaunchProfile) -> Result<()> {
    if let Err(e) = send(core, p, prof, "profile_switch").await {
        tracing::warn!("{} not sent to {}: {e:#}", prof.id, p.id);
        core.emit(
            kinds::PROFILE_NOT_SENT,
            &p.id,
            &json!({ "profile": prof.id, "why": format!("{e:#}") }),
        )
        .await?;
    }
    Ok(())
}

/// Marks what was sent failed and, with `start`, starts the server with the
/// last profile that got it ready.
async fn go_back(
    core: &Core,
    mut p: LlmProvider,
    run: ProviderRun,
    why: &str,
    start: bool,
) -> Result<()> {
    let failed = ProviderRun {
        trial: SETTLED,
        failed_json: run.sent_json.clone(),
        failed_why: why.chars().take(300).collect(),
        failed_at: kls_store::now_ms(),
        ..run.clone()
    };
    // Settled first, so one verdict sends one start.
    if !core.store().settle_provider_run(&run, &failed).await? {
        return Ok(());
    }
    let last = usable(&run.ready_json, &p);
    let id_of = |t: &str| {
        serde_json::from_str::<LaunchProfile>(t)
            .map(|x| x.id)
            .unwrap_or_default()
    };
    core.emit(
        kinds::PROFILE_FAILED,
        &p.id,
        &json!({
            "profile": id_of(&run.sent_json),
            "why": why,
            "backTo": last.as_ref().map(|l| l.id.clone()),
        }),
    )
    .await?;
    let Some(last) = last else { return Ok(()) };
    if p.profile_id != last.id && core.store().launch_profile(&last.id).await?.is_some() {
        p.profile_id = last.id.clone();
        p.updated_at = kls_store::now_ms();
        core.store().upsert_llm_provider(&p).await?;
    }
    if start {
        switch(core, &p, &last).await?;
    } else {
        // It still runs the last one.
        core.store()
            .put_provider_run(&ProviderRun {
                sent_json: run.ready_json.clone(),
                action_id: String::new(),
                ..failed
            })
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
