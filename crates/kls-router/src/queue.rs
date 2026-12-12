//! The queue: submitting work, routing an item, parking what nothing can
//! take, and what a person does with a parked item (retry, route it to a
//! host, change its kind, give up, requeue from history).

use anyhow::{Result, bail};
use kls_core::Core;
use kls_store::now_ms;
use kls_store::router::{RouteItem, RouteItemUpdate, RouteReservation};
use serde_json::{Value, json};

use crate::decide::{self, Decision};
use crate::events as ev;
use crate::request::{Pin, Request};
use crate::settings::{self, Settings};

/// How long a claim on an item holds while it is routed.
const CLAIM_MS: i64 = 30_000;
/// How long capacity stays reserved for a routed item.
pub const RESERVE_MS: i64 = 10 * 60_000;
/// Largest source event kept, bytes.
const MAX_EVENT: usize = 64 * 1024;
/// Priority gained per this long waited (aging), so nothing starves.
const AGE_STEP_MS: i64 = 15 * 60_000;

/// Sources an item may come from.
pub const SOURCES: &[&str] = &["workflow", "console", "intake", "a2a", "job"];

/// New work.
#[derive(Clone, Debug, Default)]
pub struct Submit {
    pub source: String,
    pub source_ref: String,
    /// The trigger event or input as it arrived.
    pub event: Value,
    pub request: Request,
    /// 1 (most urgent) to 5; 3 by default.
    pub priority: i64,
    pub pin: Option<Pin>,
}

/// What routing an item did.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// A candidate was chosen and capacity reserved.
    Routed(Decision),
    /// Nothing could take it; it waits (`not_before`).
    Parked(Decision),
    /// Another router holds it, or it is no longer open.
    Skipped,
}

/// The event JSON kept on an item: scrubbed strings, capped.
pub fn keep_event(v: &Value) -> String {
    fn scrub(v: &Value) -> Value {
        match v {
            Value::String(s) => Value::String(crate::scrub(s)),
            Value::Array(a) => Value::Array(a.iter().map(scrub).collect()),
            Value::Object(o) => {
                Value::Object(o.iter().map(|(k, v)| (k.clone(), scrub(v))).collect())
            }
            x => x.clone(),
        }
    }
    let s = scrub(v).to_string();
    if s.len() <= MAX_EVENT {
        s
    } else {
        json!({ "truncated": true, "head": s.chars().take(MAX_EVENT / 2).collect::<String>() })
            .to_string()
    }
}

/// An item's priority now: its own, raised one step per 15 minutes waited
/// (1 is the most urgent, never below 1).
pub fn effective_priority(i: &RouteItem, now: i64) -> i64 {
    (i.priority - (now - i.created_at).max(0) / AGE_STEP_MS).max(1)
}

pub async fn submit(core: &Core, s: Submit) -> Result<RouteItem> {
    if !SOURCES.contains(&s.source.as_str()) {
        bail!("unknown source {}", s.source);
    }
    let now = now_ms();
    let mut request = s.request;
    request.prompt = crate::scrub(&request.prompt);
    let item = RouteItem {
        id: uuid::Uuid::now_v7().to_string(),
        source: s.source,
        source_ref: s.source_ref,
        event_json: keep_event(&s.event),
        request_json: serde_json::to_string(&request)?,
        priority: if s.priority == 0 {
            3
        } else {
            s.priority.clamp(1, 5)
        },
        state: "queued".into(),
        decision_json: "{}".into(),
        pinned_json: s
            .pin
            .map(|p| serde_json::to_string(&p))
            .transpose()?
            .unwrap_or_else(|| "{}".into()),
        created_at: now,
        updated_at: now,
        ..Default::default()
    };
    core.store().route_insert(&item).await?;
    core.emit(
        ev::QUEUED,
        &item.id,
        &json!({ "id": item.id, "source": item.source, "sourceRef": item.source_ref }),
    )
    .await?;
    Ok(item)
}

pub fn request_of(i: &RouteItem) -> Request {
    serde_json::from_str(&i.request_json).unwrap_or_default()
}

pub fn pin_of(i: &RouteItem) -> Pin {
    serde_json::from_str(&i.pinned_json).unwrap_or_default()
}

pub fn decision_of(i: &RouteItem) -> Option<Decision> {
    // Decisions are written by this crate; read back loosely.
    let v: Value = serde_json::from_str(&i.decision_json).ok()?;
    v.get("kind")?;
    Some(Decision {
        kind: v["kind"].as_str().unwrap_or("").into(),
        chosen: v.get("chosen").and_then(scored_of),
        ranked: v["ranked"]
            .as_array()
            .map(|a| a.iter().filter_map(scored_of).collect())
            .unwrap_or_default(),
        rejected: Vec::new(),
        not_before: v["notBefore"].as_i64().unwrap_or(0),
        summary: v["summary"].as_str().unwrap_or("").into(),
    })
}

fn scored_of(v: &Value) -> Option<decide::Scored> {
    let c = v.get("candidate")?;
    Some(decide::Scored {
        candidate: decide::Candidate {
            node_id: c["nodeId"].as_str()?.into(),
            node_name: c["nodeName"].as_str().unwrap_or("").into(),
            harness: c["harness"].as_str().unwrap_or("").into(),
            cwd: c["cwd"].as_str().unwrap_or("").into(),
            provider: c["provider"].as_str().unwrap_or("").into(),
            model: c["model"].as_str().unwrap_or("").into(),
            tier_rank: c["tierRank"].as_u64().unwrap_or(0) as usize,
        },
        score: v["score"].as_f64().unwrap_or(0.0),
        terms: serde_json::from_value(v["terms"].clone()).unwrap_or_default(),
    })
}

/// The task kind of `r`: rules, then the classifier, then the default.
pub async fn classify(core: &Core, r: &Request, s: &Settings) -> (String, &'static str) {
    if let Some(k) = crate::kinds::by_rules(r, &s.kind_rules) {
        return k;
    }
    if s.classifier
        && let Ok(Some((k, _))) = crate::kinds::classify(core, r).await
    {
        return (k, "classifier");
    }
    (s.default_kind.clone(), "default")
}

/// Routes one item now. `who` names this process (claims are per router).
pub async fn route_one(core: &Core, id: &str, who: &str) -> Result<Outcome> {
    let store = core.store();
    let now = now_ms();
    if !store
        .route_claim(id, who, now + CLAIM_MS, &["queued", "parked"])
        .await?
    {
        return Ok(Outcome::Skipped);
    }
    let Some(item) = store.route_item(id).await? else {
        return Ok(Outcome::Skipped);
    };
    let s = settings::load(core).await;
    let r = request_of(&item);
    let (kind, kind_source) = if item.task_kind.is_empty() {
        classify(core, &r, &s).await
    } else {
        (item.task_kind.clone(), "kept")
    };
    let snap = crate::facts::snapshot(core).await?;
    let preferred = kls_core::vault::route_for(
        core,
        &kls_core::vault::RouteQuery {
            repo: r.repo.clone(),
            agent: r.agent.clone(),
            labels: r.labels.clone(),
            kind: kind.clone(),
        },
    )
    .await
    .ok()
    .flatten()
    .map(|x| (x.provider, x.model));
    let models = decide::models_for(&r, &kind, &snap, &s.tiers, preferred);
    let pin = pin_of(&item);
    let d = decide::decide(&r, &kind, &snap, &models, &pin, &s.weights);
    let mut u = RouteItemUpdate {
        decision_json: Some(serde_json::to_string(&d)?),
        attempts: Some(item.attempts + 1),
        release: true,
        ..Default::default()
    };
    if item.task_kind.is_empty() {
        u.task_kind = Some(kind.clone());
        u.kind_source = Some(kind_source.to_string());
    }
    let outcome = if let Some(c) = &d.chosen {
        store
            .route_reserve(&RouteReservation {
                item_id: item.id.clone(),
                node_id: c.candidate.node_id.clone(),
                provider: c.candidate.provider.clone(),
                model: c.candidate.model.clone(),
                slots: 1,
                est_tokens: r.est_tokens,
                est_usd: decide::est_usd(r.est_tokens),
                expires_at: now + RESERVE_MS,
            })
            .await?;
        u.state = Some("routed".into());
        u.park_reason = Some(String::new());
        u.not_before = Some(0);
        Outcome::Routed(d.clone())
    } else if now - item.created_at > s.park_ttl_ms && item.state == "parked" {
        u.state = Some("failed".into());
        u.park_reason = Some(format!(
            "nothing could take it for {} h: {}",
            s.park_ttl_ms / 3_600_000,
            d.summary
        ));
        Outcome::Parked(d.clone())
    } else {
        u.state = Some("parked".into());
        u.park_reason = Some(d.summary.clone());
        u.not_before = Some(d.not_before);
        if item.state != "parked" {
            u.parked_at = Some(now);
        }
        Outcome::Parked(d.clone())
    };
    store.route_update(&item.id, &u).await?;
    let state = u.state.clone().unwrap_or_default();
    match (&outcome, state.as_str()) {
        (Outcome::Routed(d), _) => {
            core.emit(
                ev::ROUTED,
                &item.id,
                &json!({ "id": item.id, "summary": d.summary, "source": item.source }),
            )
            .await?;
            after_routed(core, &item).await;
        }
        (_, "failed") => {
            core.emit(
                ev::FAILED,
                &item.id,
                &json!({ "id": item.id, "why": u.park_reason, "source": item.source }),
            )
            .await?;
            wake_source(core, &item).await;
        }
        (_, _) if item.state != "parked" => {
            core.emit(
                ev::PARKED,
                &item.id,
                &json!({ "id": item.id, "why": d.summary, "source": item.source, "notBefore": d.not_before, "title": title(&r) }),
            )
            .await?;
        }
        _ => {}
    }
    Ok(outcome)
}

/// A short title for notices: the agent, crew or first words of the prompt.
pub fn title(r: &Request) -> String {
    let base = if !r.crew.is_empty() {
        format!("crew {}", r.crew)
    } else if !r.agent.is_empty() {
        r.agent.clone()
    } else if !r.harness.is_empty() {
        r.harness.clone()
    } else {
        r.prompt
            .split_whitespace()
            .take(8)
            .collect::<Vec<_>>()
            .join(" ")
    };
    if r.repo.is_empty() {
        base
    } else {
        format!("{base} on {}", r.repo)
    }
}

/// A workflow step waits on its item: wake it so the engine reads the
/// decision (it runs the step, or fails it when the item failed or was
/// given up).
async fn wake_source(core: &Core, item: &RouteItem) {
    if item.source != "workflow" || item.source_ref.is_empty() {
        return;
    }
    let u = kls_store::engine::StepUpdate {
        wake_at: Some(Some(now_ms())),
        ..Default::default()
    };
    if let Err(e) = core
        .store()
        .update_step(&item.source_ref, &["waiting"], &u)
        .await
    {
        tracing::warn!("router: waking step {}: {e:#}", item.source_ref);
    }
}

/// After a decision: a workflow step is woken (the engine dispatches);
/// work from the intake API is dispatched here.
async fn after_routed(core: &Core, item: &RouteItem) {
    match item.source.as_str() {
        "workflow" => wake_source(core, item).await,
        "intake" | "console" | "a2a" => {
            if let Err(e) = crate::intake::dispatch_routed(core, item).await {
                tracing::warn!("router: dispatching {}: {e:#}", item.id);
                let _ = fail(core, &item.id, &format!("{e:#}")).await;
            }
        }
        _ => {}
    }
}

/// The work was handed to its host: the item is done routing.
pub async fn dispatched(core: &Core, id: &str) -> Result<()> {
    core.store()
        .route_update(
            id,
            &RouteItemUpdate {
                state: Some("dispatched".into()),
                ..Default::default()
            },
        )
        .await?;
    core.emit(ev::DISPATCHED, id, &json!({ "id": id })).await?;
    Ok(())
}

/// The host started it (or refused): the reservation is no longer needed.
/// A refusal for lack of credit marks the provider exhausted and routes the
/// item again (to another provider).
pub async fn finished(core: &Core, id: &str, ok: bool, why: &str) -> Result<()> {
    let store = core.store();
    store.route_release(id).await?;
    let Some(item) = store.route_item(id).await? else {
        return Ok(());
    };
    if ok {
        store
            .route_update(
                id,
                &RouteItemUpdate {
                    state: Some("done".into()),
                    ..Default::default()
                },
            )
            .await?;
        return Ok(());
    }
    if crate::credit::is_insufficient(why)
        && let Some(c) = decision_of(&item).and_then(|d| d.chosen)
        && !c.candidate.provider.is_empty()
    {
        crate::credit::mark_exhausted(core, &c.candidate.provider, why).await?;
        store
            .route_update(
                id,
                &RouteItemUpdate {
                    state: Some("queued".into()),
                    not_before: Some(0),
                    ..Default::default()
                },
            )
            .await?;
        return Ok(());
    }
    fail(core, id, why).await
}

/// The host was full after all (its last report was stale): free the
/// reservation and route again in a minute.
pub async fn bounce(core: &Core, id: &str, why: &str) -> Result<()> {
    let store = core.store();
    store.route_release(id).await?;
    store
        .route_update(
            id,
            &RouteItemUpdate {
                state: Some("queued".into()),
                not_before: Some(now_ms() + 60_000),
                park_reason: Some(crate::scrub(why)),
                release: true,
                ..Default::default()
            },
        )
        .await
}

pub async fn fail(core: &Core, id: &str, why: &str) -> Result<()> {
    let store = core.store();
    store.route_release(id).await?;
    store
        .route_update(
            id,
            &RouteItemUpdate {
                state: Some("failed".into()),
                park_reason: Some(crate::scrub(why)),
                release: true,
                ..Default::default()
            },
        )
        .await?;
    core.emit(ev::FAILED, id, &json!({ "id": id, "why": why }))
        .await?;
    Ok(())
}

async fn open_item(core: &Core, id: &str) -> Result<RouteItem> {
    let Some(i) = core.store().route_item(id).await? else {
        bail!("no route item {id}");
    };
    if !matches!(i.state.as_str(), "queued" | "parked" | "routed") {
        bail!(
            "route item {id} is {} and can no longer be changed (requeue it instead)",
            i.state
        );
    }
    Ok(i)
}

/// "Retry now": route again at once.
pub async fn retry(core: &Core, id: &str, by: &str) -> Result<Outcome> {
    let i = open_item(core, id).await?;
    core.store()
        .route_update(
            &i.id,
            &RouteItemUpdate {
                state: Some("queued".into()),
                not_before: Some(0),
                release: true,
                ..Default::default()
            },
        )
        .await?;
    action_audit(core, &i, by, "retry", json!({})).await;
    route_one(core, id, &format!("{by}:retry")).await
}

/// "Route to…": run it exactly where the person said. Soft gates pass when
/// `pin.override_soft`; a hard gate refuses and the item stays parked.
pub async fn pin(core: &Core, id: &str, mut pin: Pin, by: &str) -> Result<Outcome> {
    let i = open_item(core, id).await?;
    if pin.node_id.trim().is_empty() {
        bail!("choose a host");
    }
    if core.store().node(&pin.node_id).await?.is_none() {
        bail!("no host {}", pin.node_id);
    }
    pin.by = by.to_string();
    core.store()
        .route_update(
            &i.id,
            &RouteItemUpdate {
                state: Some("queued".into()),
                pinned_json: Some(serde_json::to_string(&pin)?),
                not_before: Some(0),
                release: true,
                ..Default::default()
            },
        )
        .await?;
    action_audit(core, &i, by, "pin", serde_json::to_value(&pin)?).await;
    let out = route_one(core, id, &format!("{by}:pin")).await?;
    if matches!(out, Outcome::Parked(_)) {
        // The pin stays: the item runs there once the gate clears.
        tracing::info!("router: {id} pinned to {} but refused for now", pin.node_id);
    }
    Ok(out)
}

/// Changes the item's kind (and so its models) and routes again.
pub async fn set_kind(core: &Core, id: &str, kind: &str, by: &str) -> Result<Outcome> {
    if !crate::kinds::is_kind(kind) {
        bail!(
            "unknown kind {kind}; one of {}",
            crate::kinds::KINDS.join(", ")
        );
    }
    let i = open_item(core, id).await?;
    core.store()
        .route_update(
            &i.id,
            &RouteItemUpdate {
                state: Some("queued".into()),
                task_kind: Some(kind.into()),
                kind_source: Some("pinned".into()),
                not_before: Some(0),
                release: true,
                ..Default::default()
            },
        )
        .await?;
    action_audit(core, &i, by, "kind", json!({ "kind": kind })).await;
    route_one(core, id, &format!("{by}:kind")).await
}

/// "Give up": the item is cancelled and a workflow step waiting on it fails.
pub async fn cancel(core: &Core, id: &str, by: &str) -> Result<()> {
    let i = open_item(core, id).await?;
    let store = core.store();
    store.route_release(id).await?;
    store
        .route_update(
            id,
            &RouteItemUpdate {
                state: Some("cancelled".into()),
                park_reason: Some(format!("given up by {by}")),
                release: true,
                ..Default::default()
            },
        )
        .await?;
    action_audit(core, &i, by, "cancel", json!({})).await;
    core.emit(ev::CANCELLED, id, &json!({ "id": id, "by": by }))
        .await?;
    wake_source(core, &i).await;
    Ok(())
}

/// Requeues a finished item (failed, cancelled, done) as a new one with the
/// same source event and request.
pub async fn requeue(core: &Core, id: &str, by: &str) -> Result<RouteItem> {
    let Some(i) = core.store().route_item(id).await? else {
        bail!("no route item {id}");
    };
    if i.source == "workflow" {
        bail!("a workflow step's item is requeued by retrying the run (keleustes run retry)");
    }
    let event: Value = serde_json::from_str(&i.event_json).unwrap_or_default();
    let n = submit(
        core,
        Submit {
            source: i.source.clone(),
            source_ref: i.source_ref.clone(),
            event,
            request: request_of(&i),
            priority: i.priority,
            pin: None,
        },
    )
    .await?;
    action_audit(core, &i, by, "requeue", json!({ "newId": n.id })).await;
    Ok(n)
}

async fn action_audit(core: &Core, i: &RouteItem, by: &str, change: &str, payload: Value) {
    let draft = kls_store::audit::LedgerDraft {
        kind: "routing.item".into(),
        actor: by.into(),
        actor_kind: "user".into(),
        msg: format!("route item {change}: {}", title(&request_of(i))),
        subject: json!({ "id": i.id, "source": i.source, "sourceRef": i.source_ref }),
        payload: json!({ "change": change, "detail": payload }),
        origin: "factory".into(),
        ..Default::default()
    };
    if let Err(e) = core.audit_record(draft).await {
        tracing::warn!("router audit: {e:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aging_raises_priority_but_not_past_one() {
        let i = RouteItem {
            priority: 5,
            created_at: 0,
            ..Default::default()
        };
        assert_eq!(effective_priority(&i, 0), 5);
        assert_eq!(effective_priority(&i, 31 * 60_000), 3);
        assert_eq!(effective_priority(&i, 10 * 3_600_000), 1);
    }

    #[test]
    fn events_are_scrubbed_and_capped() {
        let v = json!({ "body": "token sk-abcdefghijklmnopqrstuv here", "n": 3 });
        let kept = keep_event(&v);
        assert!(!kept.contains("abcdefghijklmnop"), "{kept}");
        assert!(kept.contains("\"n\":3"));
        let big = json!({ "x": "y".repeat(200_000) });
        assert!(keep_event(&big).len() < 70_000);
    }
}
