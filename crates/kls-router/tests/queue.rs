//! The queue against a real store: hosts with full windows, parking,
//! pins, requeue, double-booking and two routers on one database.

use kls_core::Core;
use kls_core::belai::plan::PlanLimit;
use kls_core::belai::status::NodeStatus;
use kls_router::queue::{self, Outcome, Submit};
use kls_router::{Pin, Request};
use kls_store::HostInfo;
use kls_store::now_ms;
use serde_json::json;

struct T {
    core: Core,
    _dir: tempfile::TempDir,
}

async fn setup(hosts: &[&str]) -> T {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    for h in hosts {
        core.store()
            .insert_node(h, h, &HostInfo::default(), "", "")
            .await
            .unwrap();
        core.store().touch_node(h).await.unwrap();
    }
    T { core, _dir: dir }
}

async fn window(core: &Core, node: &str, used: f64, reset_at: i64) {
    core.node_status_apply(
        node,
        NodeStatus {
            plan_limits: vec![PlanLimit {
                provider: "anthropic".into(),
                window: "5h".into(),
                used_fraction: used,
                reset_at,
                source: "exact".into(),
                ..Default::default()
            }],
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

fn work(prompt: &str) -> Submit {
    Submit {
        source: "job".into(),
        source_ref: format!("t-{prompt}"),
        event: json!({ "trigger": "test", "prompt": prompt }),
        request: Request {
            prompt: prompt.into(),
            provider: "anthropic".into(),
            model: "opus".into(),
            ..Default::default()
        },
        priority: 3,
        pin: None,
    }
}

fn chosen(o: &Outcome) -> String {
    match o {
        Outcome::Routed(d) => d.chosen.as_ref().unwrap().candidate.node_id.clone(),
        other => panic!("not routed: {other:?}"),
    }
}

#[tokio::test]
async fn a_full_window_sends_work_to_the_other_host() {
    let t = setup(&["a", "b"]).await;
    window(&t.core, "a", 1.0, now_ms() + 3_600_000).await;
    let i = queue::submit(&t.core, work("fix it")).await.unwrap();
    let o = queue::route_one(&t.core, &i.id, "test").await.unwrap();
    assert_eq!(chosen(&o), "b");
    let i = t.core.store().route_item(&i.id).await.unwrap().unwrap();
    assert_eq!(i.state, "routed");
    assert_eq!(
        i.task_kind, "code_smart",
        "a model pin keeps the default kind"
    );
    let res = t.core.store().route_reservations(now_ms()).await.unwrap();
    assert_eq!((res.len(), res[0].node_id.as_str()), (1, "b"));
}

#[tokio::test]
async fn everything_full_parks_until_the_earliest_reset_then_a_retry_routes() {
    let t = setup(&["a", "b"]).await;
    let soon = now_ms() + 1_800_000;
    window(&t.core, "a", 1.0, now_ms() + 3_600_000).await;
    window(&t.core, "b", 1.0, soon).await;
    let i = queue::submit(&t.core, work("fix it")).await.unwrap();
    let o = queue::route_one(&t.core, &i.id, "test").await.unwrap();
    let Outcome::Parked(d) = o else {
        panic!("{o:?}")
    };
    assert_eq!(d.not_before, soon, "back when the first window resets");
    let i = t.core.store().route_item(&i.id).await.unwrap().unwrap();
    assert_eq!(i.state, "parked");
    assert!(i.park_reason.contains("5h window"), "{}", i.park_reason);
    assert!(i.parked_at > 0);
    // Not due before the reset.
    assert!(
        t.core
            .store()
            .route_due(now_ms(), 10)
            .await
            .unwrap()
            .is_empty()
    );
    // b's window resets; a person retries.
    window(&t.core, "b", 0.1, soon).await;
    let o = queue::retry(&t.core, &i.id, "owner").await.unwrap();
    assert_eq!(chosen(&o), "b");
}

#[tokio::test]
async fn a_pin_routes_exactly_there_and_overrides_only_soft_refusals() {
    let t = setup(&["a", "b"]).await;
    window(&t.core, "a", 1.0, now_ms() + 3_600_000).await;
    let i = queue::submit(&t.core, work("fix it")).await.unwrap();
    queue::route_one(&t.core, &i.id, "test").await.unwrap();
    // Pinned to the full host without an override: refused, kept parked.
    let pin = Pin {
        node_id: "a".into(),
        ..Default::default()
    };
    let o = queue::pin(&t.core, &i.id, pin, "owner")
        .await
        .unwrap_or_else(|e| panic!("{e:#}"));
    assert!(matches!(o, Outcome::Parked(_)), "{o:?}");
    // With the override the soft gate passes.
    let pin = Pin {
        node_id: "a".into(),
        override_soft: true,
        ..Default::default()
    };
    let o = queue::pin(&t.core, &i.id, pin, "owner").await.unwrap();
    assert_eq!(chosen(&o), "a");
    // A hard gate (the host is revoked) refuses even with the override.
    t.core.store().revoke_node("b", "test").await.unwrap();
    let j = queue::submit(&t.core, work("other")).await.unwrap();
    let pin = Pin {
        node_id: "b".into(),
        override_soft: true,
        ..Default::default()
    };
    let o = queue::pin(&t.core, &j.id, pin, "owner").await.unwrap();
    let Outcome::Parked(d) = o else {
        panic!("{o:?}")
    };
    assert!(d.summary.contains("revoked"), "{}", d.summary);
    // An unknown host is refused outright.
    assert!(
        queue::pin(
            &t.core,
            &j.id,
            Pin {
                node_id: "nope".into(),
                ..Default::default()
            },
            "owner"
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn the_source_event_survives_and_requeue_reproduces_the_request() {
    let t = setup(&[]).await;
    let i = queue::submit(&t.core, work("rebuild the index"))
        .await
        .unwrap();
    queue::route_one(&t.core, &i.id, "test").await.unwrap();
    queue::cancel(&t.core, &i.id, "owner").await.unwrap();
    let gone = t.core.store().route_item(&i.id).await.unwrap().unwrap();
    assert_eq!(gone.state, "cancelled");
    assert!(
        queue::retry(&t.core, &i.id, "owner").await.is_err(),
        "a cancelled item is not retried"
    );
    let n = queue::requeue(&t.core, &i.id, "owner").await.unwrap();
    assert_ne!(n.id, i.id);
    assert_eq!(n.state, "queued");
    assert_eq!(n.event_json, gone.event_json);
    assert_eq!(queue::request_of(&n).prompt, "rebuild the index");
    assert_eq!(queue::request_of(&n).model, "opus");
}

#[tokio::test]
async fn reservations_stop_a_double_booking() {
    let t = setup(&["a"]).await;
    let mut routed = 0;
    let mut parked = 0;
    for k in 0..(kls_router::facts::DEFAULT_SLOTS + 1) {
        let i = queue::submit(&t.core, work(&format!("job {k}")))
            .await
            .unwrap();
        match queue::route_one(&t.core, &i.id, "test").await.unwrap() {
            Outcome::Routed(_) => routed += 1,
            Outcome::Parked(d) => {
                parked += 1;
                assert!(d.summary.contains("full"), "{}", d.summary);
            }
            Outcome::Skipped => panic!("skipped"),
        }
    }
    assert_eq!((routed, parked), (kls_router::facts::DEFAULT_SLOTS, 1));
}

#[tokio::test]
async fn two_routers_one_item_one_decision() {
    let t = setup(&["a"]).await;
    let i = queue::submit(&t.core, work("once")).await.unwrap();
    let (x, y) = tokio::join!(
        queue::route_one(&t.core, &i.id, "router-1"),
        queue::route_one(&t.core, &i.id, "router-2"),
    );
    let outs = [x.unwrap(), y.unwrap()];
    let routed = outs
        .iter()
        .filter(|o| matches!(o, Outcome::Routed(_)))
        .count();
    let skipped = outs
        .iter()
        .filter(|o| matches!(o, Outcome::Skipped))
        .count();
    assert_eq!((routed, skipped), (1, 1));
    assert_eq!(
        t.core
            .store()
            .route_reservations(now_ms())
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn out_of_credit_marks_the_provider_and_routes_again() {
    let t = setup(&["a"]).await;
    kls_router::credit::set(&t.core, "anthropic", 50.0, false, None, "owner")
        .await
        .unwrap();
    let i = queue::submit(&t.core, work("spend")).await.unwrap();
    queue::route_one(&t.core, &i.id, "test").await.unwrap();
    queue::dispatched(&t.core, &i.id).await.unwrap();
    queue::finished(
        &t.core,
        &i.id,
        false,
        "HTTP 402: Your credit balance is too low",
    )
    .await
    .unwrap();
    let c = kls_router::credit::views(&t.core).await.unwrap();
    assert!(c["anthropic"].exhausted);
    let i = t.core.store().route_item(&i.id).await.unwrap().unwrap();
    assert_eq!(i.state, "queued", "back in the queue for another provider");
    let o = queue::route_one(&t.core, &i.id, "test").await.unwrap();
    let Outcome::Parked(d) = o else {
        panic!("{o:?}")
    };
    assert!(d.summary.contains("no credit"), "{}", d.summary);
    // A top-up clears it.
    kls_router::credit::set(&t.core, "anthropic", 20.0, true, None, "owner")
        .await
        .unwrap();
    assert_eq!(
        chosen(&queue::retry(&t.core, &i.id, "owner").await.unwrap()),
        "a"
    );
}
