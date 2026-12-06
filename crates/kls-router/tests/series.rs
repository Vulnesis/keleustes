//! Samples against a real store: merging partial buckets, roll-ups and
//! retention.

use kls_core::Core;
use kls_router::series::{self, Pending, Retention, TIER_1H, TIER_1M, TIER_15M};

const T0: i64 = 1_800_000_000_000;

#[tokio::test]
async fn partial_buckets_merge_and_compaction_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    let store = core.store();
    // Two flushes into the same minute make one row.
    let mut p = Pending::default();
    p.record("a", "load1", 1.0, T0 + 1_000, "host");
    store.host_samples_merge(&p.drain()).await.unwrap();
    p.record("a", "load1", 3.0, T0 + 30_000, "host");
    store.host_samples_merge(&p.drain()).await.unwrap();
    let rows = store
        .host_samples("a", TIER_1M, T0, T0 + 60_000)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (
            rows[0].min_v,
            rows[0].max_v,
            rows[0].sum_v,
            rows[0].n,
            rows[0].last_v
        ),
        (1.0, 3.0, 4.0, 2, 3.0)
    );

    // An hour of minutes for two hosts.
    for m in 1..60 {
        for h in ["a", "b"] {
            p.record(h, "ram_free", m as f64, T0 + m * 60_000, "host");
        }
    }
    store.host_samples_merge(&p.drain()).await.unwrap();
    let now = T0 + 2 * 3_600_000;
    series::compact(&core, now, Retention::default())
        .await
        .unwrap();
    let quarter = store.host_samples("a", TIER_15M, T0, now).await.unwrap();
    let hour = store.host_samples("a", TIER_1H, T0, now).await.unwrap();
    series::compact(&core, now, Retention::default())
        .await
        .unwrap();
    assert_eq!(
        store.host_samples("a", TIER_15M, T0, now).await.unwrap(),
        quarter,
        "a second run changes nothing"
    );
    assert_eq!(quarter.iter().filter(|r| r.signal == "ram_free").count(), 4);
    let h = hour.iter().find(|r| r.signal == "ram_free").unwrap();
    assert_eq!((h.n, h.min_v, h.max_v, h.last_v), (59, 1.0, 59.0, 59.0));

    // Retention: minutes older than the window go, the coarser tiers stay.
    let keep = Retention {
        keep_1m: 3_600_000,
        ..Default::default()
    };
    series::compact(&core, T0 + 3 * 3_600_000, keep)
        .await
        .unwrap();
    assert!(
        store
            .host_samples("a", TIER_1M, T0, T0 + 3_600_000)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !store
            .host_samples("a", TIER_1H, T0, now)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store.host_samples("a", TIER_15M, T0, now).await.unwrap(),
        quarter,
        "roll-ups of expired minutes are kept, not recomputed from nothing"
    );
}
