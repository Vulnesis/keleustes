//! The routing queue: every unit of agent work is an item that waits here
//! until the best (harness, model, host) can take it. See docs/routing.md.
//!
//! Pure parts (`kinds::by_rules`, `decide`, `series::rollup`/`latest`) are
//! kept apart from the IO (`facts::snapshot`, `queue`, `credit`) so the
//! choice can be tested and explained.

pub mod credit;
pub mod decide;
pub mod engine;
pub mod facts;
pub mod intake;
pub mod kinds;
pub mod queue;
pub mod request;
pub mod series;
pub mod settings;

use std::time::Duration;

use kls_core::Core;
use kls_store::now_ms;

pub use decide::Decision;
pub use queue::{Outcome, Submit};
pub use request::{Pin, Request};

/// Events the router emits.
pub mod events {
    pub const QUEUED: &str = "route.queued";
    pub const ROUTED: &str = "route.routed";
    pub const DISPATCHED: &str = "route.dispatched";
    pub const PARKED: &str = "route.parked";
    pub const UNPARKED: &str = "route.unparked";
    pub const FAILED: &str = "route.failed";
    pub const CANCELLED: &str = "route.cancelled";
    /// A balance was set or topped up.
    pub const CREDIT: &str = "credit.changed";
    /// What is left fell to the provider's low line.
    pub const CREDIT_LOW: &str = "credit.low";
    /// A provider refused for lack of credit.
    pub const CREDIT_EXHAUSTED: &str = "credit.exhausted";
}

/// How often the queue is looked at without an event.
const TICK: Duration = Duration::from_secs(30);
/// Most items routed per pass.
const BATCH: i64 = 50;

/// Secrets out of free text, line by line (prompts and events are kept).
pub fn scrub(text: &str) -> String {
    text.lines()
        .map(kls_core::llm::logs::scrub)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Events after which parked work may fit somewhere.
fn wakes(kind: &str) -> bool {
    matches!(
        kind,
        "node.online"
            | "node.status"
            | "node.updated"
            | "broker.status"
            | "session.ended"
            | "session.finished"
            | "session.lost"
    ) || kind == events::QUEUED
        || kind == events::CREDIT
        || kind == events::CREDIT_EXHAUSTED
        || kind.starts_with("control.")
        || kind.starts_with("plan.")
        || kind.starts_with("readiness.")
}

/// Routes every due item once, most urgent (after aging) first.
pub async fn pass(core: &Core, who: &str) -> usize {
    let now = now_ms();
    let mut due = match core.store().route_due(now, BATCH * 4).await {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!("router: reading the queue: {e:#}");
            return 0;
        }
    };
    due.sort_by_key(|i| (queue::effective_priority(i, now), i.created_at));
    let mut routed = 0;
    for i in due.into_iter().take(BATCH as usize) {
        let was_parked = i.state == "parked";
        match queue::route_one(core, &i.id, who).await {
            Ok(Outcome::Routed(_)) => {
                routed += 1;
                if was_parked {
                    let _ = core
                        .emit(events::UNPARKED, &i.id, &serde_json::json!({ "id": i.id }))
                        .await;
                }
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("router: routing {}: {e:#}", i.id),
        }
    }
    routed
}

/// One sample of every host, at the same instant, into the pending bucket.
pub async fn sample(core: &Core) {
    let Ok(snap) = facts::snapshot(core).await else {
        return;
    };
    let (status, brokers) = series::reported(core).await;
    let now = now_ms();
    if let Some(mut p) = series::pending_lock() {
        series::sample_snapshot(&mut p, &snap, &status, &brokers, now);
    }
}

/// Ranks hosts for work that does not wait in the queue (jobs, a peer's
/// request): the same gates and score, over the given candidates.
struct Placer;

#[async_trait::async_trait]
impl kls_core::gateway::Placer for Placer {
    async fn rank(
        &self,
        core: &Core,
        ask: &kls_core::gateway::PlaceAsk,
        candidates: Vec<String>,
    ) -> Vec<String> {
        let Ok(snap) = facts::snapshot(core).await else {
            return candidates;
        };
        let r = Request {
            prompt: ask.prompt.clone(),
            repo: ask.repo.clone(),
            dispatch: if ask.dispatch == "job" {
                String::new()
            } else {
                ask.dispatch.clone()
            },
            agent: ask.agent.clone(),
            crew: ask.crew.clone(),
            job_kind: ask.job_kind.clone(),
            provider: ask.provider.clone(),
            model: ask.model.clone(),
            harness: if ask.dispatch == "job" {
                "job".into()
            } else {
                String::new()
            },
            ..Default::default()
        };
        let s = settings::load(core).await;
        let models = decide::models_for(&r, &s.default_kind, &snap, &s.tiers, None);
        Self::order(&r, &snap, &models, &s.weights, candidates)
    }
}

impl Placer {
    /// Candidates ordered: passing ones by score (stable, so equal scores
    /// keep the caller's order), then refused ones in the caller's order.
    fn order(
        r: &Request,
        snap: &facts::Snapshot,
        models: &[(String, String)],
        w: &decide::Weights,
        candidates: Vec<String>,
    ) -> Vec<String> {
        let mut scored: Vec<(String, Option<f64>)> = candidates
            .into_iter()
            .map(|id| {
                let mut one = snap.clone();
                one.hosts.retain(|h| h.node_id == id);
                let d = decide::decide(r, &snap_kind(r), &one, models, &Pin::default(), w);
                let score = d.chosen.map(|c| c.score);
                (id, score)
            })
            .collect();
        scored.sort_by(|a, b| match (a.1, b.1) {
            (Some(x), Some(y)) => y.total_cmp(&x),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        });
        scored.into_iter().map(|(id, _)| id).collect()
    }
}

fn snap_kind(r: &Request) -> String {
    if r.kind.is_empty() {
        "code_smart".into()
    } else {
        r.kind.clone()
    }
}

/// Starts the router loop: routes on events and every 30 s, samples every
/// host once per bucket, compacts the series hourly, reads the OpenRouter
/// balance every 15 minutes. Also ranks hosts for jobs and peer requests.
pub fn start(core: &Core) {
    settings::register();
    core.set_placer(std::sync::Arc::new(Placer));
    let core = core.clone();
    let who = format!("router:{}", uuid::Uuid::now_v7());
    tokio::spawn(async move {
        let mut bus = core.subscribe();
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut next_sample = series::bucket(now_ms(), series::TIER_1M) + series::TIER_1M * 1000;
        let mut next_compact = 0i64;
        let mut next_credit = 0i64;
        loop {
            let until_sample = Duration::from_millis((next_sample - now_ms()).max(0) as u64);
            tokio::select! {
                _ = tick.tick() => { pass(&core, &who).await; }
                _ = tokio::time::sleep(until_sample) => {
                    // The bucket just closed: sample once, then write it.
                    let at = now_ms();
                    sample(&core).await;
                    credit::check_low(&core).await;
                    if let Err(e) = series::flush(&core).await {
                        tracing::warn!("router: writing samples: {e:#}");
                    }
                    next_sample = series::bucket(at, series::TIER_1M) + series::TIER_1M * 1000;
                    if at >= next_compact {
                        let keep = settings::load(&core).await.retention;
                        if let Err(e) = series::compact(&core, at, keep).await {
                            tracing::warn!("router: compacting samples: {e:#}");
                        }
                        next_compact = at + 3_600_000;
                    }
                    if at >= next_credit {
                        if let Err(e) = credit::refresh_api(&core).await {
                            tracing::info!("router: OpenRouter balance: {e:#}");
                        }
                        next_credit = at + credit::API_EVERY.as_millis() as i64;
                    }
                }
                ev = bus.recv() => {
                    let ev = match ev {
                        Ok(ev) => ev,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => return,
                    };
                    if wakes(&ev.kind) {
                        pass(&core, &who).await;
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use facts::{HostFacts, Snapshot};
    use kls_core::belai::plan::PlanLimit;

    fn host(id: &str) -> HostFacts {
        HostFacts {
            node_id: id.into(),
            name: id.into(),
            kind: "node".into(),
            online: true,
            slots_max: 4,
            ..Default::default()
        }
    }

    #[test]
    fn ranking_puts_refused_hosts_last_and_keeps_ties_in_order() {
        let mut a = host("a");
        a.plan = vec![PlanLimit {
            provider: "anthropic".into(),
            window: "5h".into(),
            used_fraction: 1.0,
            reset_at: 9_000_000,
            ..Default::default()
        }];
        let mut c = host("c");
        c.online = false;
        let snap = Snapshot {
            now: 1_000_000,
            hosts: vec![a, host("b"), c, host("d")],
            skip_at: 0.9,
            ..Default::default()
        };
        let r = Request {
            provider: "anthropic".into(),
            model: "opus".into(),
            ..Default::default()
        };
        let models = vec![("anthropic".to_string(), "opus".to_string())];
        let ids = ["a", "b", "c", "d"].map(String::from).to_vec();
        let out = Placer::order(&r, &snap, &models, &decide::Weights::default(), ids);
        assert_eq!(out, ["b", "d", "a", "c"]);
    }

    #[test]
    fn wake_events() {
        assert!(wakes("node.online"));
        assert!(wakes(events::QUEUED));
        assert!(wakes("plan.updated"));
        assert!(!wakes(events::PARKED), "parking must not loop the router");
    }
}
