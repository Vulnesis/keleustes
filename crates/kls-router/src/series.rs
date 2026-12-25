//! Host signals as time series, sampled equally. Reports reach Keleustes at
//! every rate (a heartbeat, a broker status, a session's plan update); kept
//! raw, storage would grow with the chattiest host and hosts would weigh
//! unequally. Instead Keleustes samples every host on its own clock: once per
//! epoch-aligned bucket (60 s), every host, every signal, so each (host,
//! signal) gets exactly one row per bucket whatever it sent. Pushed values
//! between ticks fold into the same bucket (min, max, sum, count, last).
//!
//! Buckets roll up 1 min → 15 min → 1 h and expire by tier, so storage is
//! about hosts × signals × (2880 + 2880 + 9600) rows at the defaults. A
//! missing bucket is a gap: readers call a signal stale after two, and the
//! gates treat stale as unknown, never as fine.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};

use anyhow::Result;
use kls_core::Core;
use kls_store::router::HostSample;

use crate::facts::Machine;

pub const TIER_1M: i64 = 60;
pub const TIER_15M: i64 = 900;
pub const TIER_1H: i64 = 3600;

/// Default retention per tier, in milliseconds.
pub const KEEP_1M: i64 = 48 * 3_600_000;
pub const KEEP_15M: i64 = 30 * 86_400_000;
pub const KEEP_1H: i64 = 400 * 86_400_000;

/// A signal older than this many buckets is stale.
pub const STALE_BUCKETS: i64 = 2;

/// Most GPUs sampled per host.
const MAX_GPUS: usize = 8;

/// Whether `s` is a signal the store keeps (a fixed list, so the number of
/// series is bounded).
pub fn known_signal(s: &str) -> bool {
    const FIXED: &[&str] = &[
        "slots_used",
        "slots_max",
        "load1",
        "cpu_count",
        "ram_free",
        "ram_total",
        "disk_free",
        "in_flight",
        "queued",
        "tok_s",
        "ttft_ms",
        "errors",
    ];
    if FIXED.contains(&s) {
        return true;
    }
    let word = |w: &str| {
        !w.is_empty()
            && w.len() <= 40
            && w.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if let Some(i) = s
        .strip_prefix("gpu_util:")
        .or_else(|| s.strip_prefix("vram_free:"))
    {
        return i.parse::<usize>().is_ok_and(|i| i < MAX_GPUS);
    }
    if let Some(rest) = s.strip_prefix("plan_used:") {
        return rest
            .split_once(':')
            .is_some_and(|(p, w)| word(p) && kls_core::belai::plan::WINDOWS.contains(&w));
    }
    if let Some(p) = s.strip_prefix("credit_usd:") {
        return word(p);
    }
    false
}

/// The bucket `at` (ms) falls in, for a tier of `tier` seconds.
pub fn bucket(at: i64, tier: i64) -> i64 {
    let w = tier * 1000;
    at.div_euclid(w) * w
}

#[derive(Clone, Debug, PartialEq)]
struct Agg {
    min: f64,
    max: f64,
    sum: f64,
    last: f64,
    last_at: i64,
    n: i64,
    source: String,
}

/// Values waiting for the next flush, one aggregate per (node, signal,
/// bucket), plus what was dropped.
#[derive(Default)]
pub struct Pending {
    rows: HashMap<(String, String, i64), Agg>,
    pub dropped: u64,
}

impl Pending {
    /// Folds one value in. Unknown signals and non-finite values are dropped.
    pub fn record(&mut self, node: &str, signal: &str, v: f64, at: i64, source: &str) -> bool {
        if !known_signal(signal) || !v.is_finite() || node.is_empty() {
            self.dropped += 1;
            return false;
        }
        let key = (node.to_string(), signal.to_string(), bucket(at, TIER_1M));
        let e = self.rows.entry(key).or_insert(Agg {
            min: v,
            max: v,
            sum: 0.0,
            last: v,
            last_at: at,
            n: 0,
            source: source.into(),
        });
        e.min = e.min.min(v);
        e.max = e.max.max(v);
        e.sum += v;
        e.n += 1;
        if at >= e.last_at {
            e.last = v;
            e.last_at = at;
            e.source = source.into();
        }
        true
    }

    /// Takes everything as rows for the store.
    pub fn drain(&mut self) -> Vec<HostSample> {
        let mut out: Vec<HostSample> = self
            .rows
            .drain()
            .map(|((node_id, signal, bucket_ts), a)| HostSample {
                node_id,
                signal,
                tier: TIER_1M,
                bucket_ts,
                min_v: a.min,
                max_v: a.max,
                sum_v: a.sum,
                last_v: a.last,
                n: a.n,
                source: a.source,
            })
            .collect();
        out.sort_by(|a, b| {
            (&a.node_id, &a.signal, a.bucket_ts).cmp(&(&b.node_id, &b.signal, b.bucket_ts))
        });
        out
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

fn pending() -> &'static Mutex<Pending> {
    static P: OnceLock<Mutex<Pending>> = OnceLock::new();
    P.get_or_init(Default::default)
}

/// This process's pending buckets.
pub fn pending_lock() -> Option<std::sync::MutexGuard<'static, Pending>> {
    pending().lock().ok()
}

/// Records a pushed value (a broker status, a host report) into this
/// process's pending bucket.
pub fn record(node: &str, signal: &str, v: f64, at: i64, source: &str) {
    if let Ok(mut p) = pending().lock() {
        p.record(node, signal, v, at, source);
    }
}

/// Writes pending buckets (a partial bucket merges with what a later flush
/// adds: min/max/sum/count combine, so it is still one row).
pub async fn flush(core: &Core) -> Result<usize> {
    let rows = match pending().lock() {
        Ok(mut p) => p.drain(),
        Err(_) => return Ok(0),
    };
    if rows.is_empty() {
        return Ok(0);
    }
    core.store().host_samples_merge(&rows).await?;
    Ok(rows.len())
}

/// One sample of every host's signals at `at`, from what the snapshot
/// knows: the same instant for every host.
pub fn sample_snapshot(
    p: &mut Pending,
    s: &crate::facts::Snapshot,
    status: &HashMap<String, kls_core::belai::status::MachineStats>,
    brokers: &HashMap<String, kls_core::llm::status::BrokerStatus>,
    at: i64,
) {
    for h in &s.hosts {
        if h.revoked {
            continue;
        }
        let n = &h.node_id;
        p.record(n, "slots_used", h.slots_used as f64, at, "router");
        p.record(n, "slots_max", h.slots_max as f64, at, "router");
        for l in h.plan.iter().filter(|l| l.open_at(at)) {
            p.record(
                n,
                &format!("plan_used:{}:{}", l.provider, l.window),
                l.used_fraction,
                at,
                "plan",
            );
        }
        if let Some(m) = status.get(n) {
            if m.cpu_count > 0 {
                p.record(n, "cpu_count", m.cpu_count as f64, at, "host");
                p.record(n, "load1", m.load1, at, "host");
            }
            if m.ram_total > 0 {
                p.record(n, "ram_total", m.ram_total as f64, at, "host");
                p.record(n, "ram_free", m.ram_free as f64, at, "host");
            }
            if m.disk_free > 0 {
                p.record(n, "disk_free", m.disk_free as f64, at, "host");
            }
            for (i, g) in m.gpus.iter().take(MAX_GPUS).enumerate() {
                p.record(n, &format!("gpu_util:{i}"), g.util_pct as f64, at, "host");
                p.record(n, &format!("vram_free:{i}"), g.vram_free as f64, at, "host");
            }
        }
        if let Some(b) = brokers.get(n) {
            p.record(n, "ram_free", b.ram_free as f64, at, "broker");
            p.record(n, "disk_free", b.disk_free as f64, at, "broker");
            for (i, g) in b.gpus.iter().take(MAX_GPUS).enumerate() {
                p.record(n, &format!("gpu_util:{i}"), g.util_pct as f64, at, "broker");
                p.record(
                    n,
                    &format!("vram_free:{i}"),
                    g.vram_free as f64,
                    at,
                    "broker",
                );
            }
            let in_flight: u64 = b.servers.iter().map(|x| x.in_flight as u64).sum();
            let queued: u64 = b.servers.iter().map(|x| x.queued as u64).sum();
            let tok_s: f64 = b.servers.iter().map(|x| x.tok_s as f64).sum();
            p.record(n, "in_flight", in_flight as f64, at, "broker");
            p.record(n, "queued", queued as f64, at, "broker");
            p.record(n, "tok_s", tok_s, at, "broker");
            // The slowest server's median first token, and errors so far
            // (a counter: a rise between buckets is new errors).
            if let Some(t) = b
                .servers
                .iter()
                .map(|x| x.ttft_p50_ms)
                .filter(|t| *t > 0)
                .max()
            {
                p.record(n, "ttft_ms", t as f64, at, "broker");
            }
            p.record(
                n,
                "errors",
                b.servers.iter().map(|x| x.errors).sum::<u64>() as f64,
                at,
                "broker",
            );
        }
    }
    for (prov, c) in &s.credit {
        // Credit belongs to Keleustes, not a host: kept under node "*".
        p.record(
            "*",
            &format!("credit_usd:{prov}"),
            c.left_usd,
            at,
            c.source.as_str(),
        );
    }
}

/// The latest machine report of each belai host and each broker's status.
pub async fn reported(
    core: &Core,
) -> (
    HashMap<String, kls_core::belai::status::MachineStats>,
    HashMap<String, kls_core::llm::status::BrokerStatus>,
) {
    let store = core.store();
    let mut status = HashMap::new();
    for (node, _, json) in store.node_statuses().await.unwrap_or_default() {
        if let Ok(st) = serde_json::from_str::<kls_core::belai::status::NodeStatus>(&json)
            && let Some(m) = st.machine
        {
            status.insert(node, m);
        }
    }
    let mut brokers = HashMap::new();
    for r in store.broker_statuses().await.unwrap_or_default() {
        if let Ok(b) = serde_json::from_str::<kls_core::llm::status::BrokerStatus>(&r.status_json) {
            brokers.insert(r.node_id, b);
        }
    }
    (status, brokers)
}

/// Rolls `fine` buckets in `[from, to)` up into `tier` buckets: min of
/// mins, max of maxes, sums and counts added, last of the newest. Pure.
pub fn rollup(fine: &[HostSample], tier: i64) -> Vec<HostSample> {
    let mut out: BTreeMap<(String, String, i64), HostSample> = BTreeMap::new();
    let mut sorted: Vec<&HostSample> = fine.iter().collect();
    sorted.sort_by_key(|s| s.bucket_ts);
    for s in sorted {
        let b = bucket(s.bucket_ts, tier);
        let e = out
            .entry((s.node_id.clone(), s.signal.clone(), b))
            .or_insert_with(|| HostSample {
                node_id: s.node_id.clone(),
                signal: s.signal.clone(),
                tier,
                bucket_ts: b,
                min_v: s.min_v,
                max_v: s.max_v,
                sum_v: 0.0,
                last_v: s.last_v,
                n: 0,
                source: s.source.clone(),
            });
        e.min_v = e.min_v.min(s.min_v);
        e.max_v = e.max_v.max(s.max_v);
        e.sum_v += s.sum_v;
        e.n += s.n;
        e.last_v = s.last_v;
        e.source = s.source.clone();
    }
    out.into_values().collect()
}

/// Retention per tier from settings (ms).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Retention {
    pub keep_1m: i64,
    pub keep_15m: i64,
    pub keep_1h: i64,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            keep_1m: KEEP_1M,
            keep_15m: KEEP_15M,
            keep_1h: KEEP_1H,
        }
    }
}

/// Recomputes the roll-ups for the finished windows of the last two hours
/// (15 min from 1 min, 1 h from 15 min) and deletes expired buckets.
/// Idempotent: run it from any process, as often as you like.
pub async fn compact(core: &Core, now: i64, keep: Retention) -> Result<()> {
    let store = core.store();
    for (fine, coarse) in [(TIER_1M, TIER_15M), (TIER_15M, TIER_1H)] {
        let end = bucket(now, coarse);
        // Only windows whose finer buckets are all still kept: a shorter
        // retention must never replace a roll-up with nothing.
        let fine_keep = if fine == TIER_1M {
            keep.keep_1m
        } else {
            keep.keep_15m
        };
        let start = (end - 2 * TIER_1H * 1000).max(bucket(now - fine_keep, coarse) + coarse * 1000);
        if start >= end {
            continue;
        }
        let rows = store.host_samples("", fine, start, end).await?;
        let up = rollup(&rows, coarse);
        store.host_samples_replace(coarse, start, end, &up).await?;
    }
    store
        .host_samples_expire(TIER_1M, now - keep.keep_1m)
        .await?;
    store
        .host_samples_expire(TIER_15M, now - keep.keep_15m)
        .await?;
    store
        .host_samples_expire(TIER_1H, now - keep.keep_1h)
        .await?;
    Ok(())
}

/// The newest value of each signal per node, when it is fresh: from the
/// stored 1-minute buckets of the last few minutes and what is pending.
/// `load1` is the mean over the window (one spike does not ban a host).
pub fn latest(rows: &[HostSample], now: i64) -> HashMap<String, Machine> {
    let fresh_after = bucket(now, TIER_1M) - STALE_BUCKETS * TIER_1M * 1000;
    let mut by: HashMap<String, BTreeMap<String, Vec<&HostSample>>> = HashMap::new();
    for r in rows
        .iter()
        .filter(|r| r.tier == TIER_1M && r.bucket_ts >= fresh_after - 3 * TIER_1M * 1000)
    {
        by.entry(r.node_id.clone())
            .or_default()
            .entry(r.signal.clone())
            .or_default()
            .push(r);
    }
    let mut out = HashMap::new();
    for (node, sigs) in by {
        let mut m = Machine::default();
        let last = |name: &str| -> Option<f64> {
            let v = sigs.get(name)?;
            let newest = v.iter().max_by_key(|r| r.bucket_ts)?;
            (newest.bucket_ts >= fresh_after).then_some(newest.last_v)
        };
        m.cpu_count = last("cpu_count");
        m.ram_free = last("ram_free");
        m.ram_total = last("ram_total");
        m.disk_free = last("disk_free");
        if let Some(v) = sigs.get("load1")
            && v.iter().any(|r| r.bucket_ts >= fresh_after)
        {
            let (s, n) = v
                .iter()
                .fold((0.0, 0i64), |(s, n), r| (s + r.sum_v, n + r.n));
            m.load1 = (n > 0).then_some(s / n as f64);
        }
        let gpus: Vec<(f64, Option<f64>)> = (0..MAX_GPUS)
            .filter_map(|i| {
                last(&format!("vram_free:{i}")).map(|v| (v, last(&format!("gpu_util:{i}"))))
            })
            .collect();
        if let Some((v, u)) = gpus.iter().copied().max_by(|a, b| a.0.total_cmp(&b.0)) {
            m.vram_free = Some(v);
            m.gpu_util = u;
        }
        out.insert(node, m);
    }
    out
}

/// [`latest`] over the store and this process's pending buckets.
pub async fn machines(core: &Core, now: i64) -> Result<HashMap<String, Machine>> {
    let from = bucket(now, TIER_1M) - 6 * TIER_1M * 1000;
    let mut rows = core
        .store()
        .host_samples("", TIER_1M, from, now + TIER_1M * 1000)
        .await?;
    if let Ok(p) = pending().lock() {
        rows.extend(
            p.rows
                .iter()
                .map(|((node_id, signal, bucket_ts), a)| HostSample {
                    node_id: node_id.clone(),
                    signal: signal.clone(),
                    tier: TIER_1M,
                    bucket_ts: *bucket_ts,
                    min_v: a.min,
                    max_v: a.max,
                    sum_v: a.sum,
                    last_v: a.last,
                    n: a.n,
                    source: a.source.clone(),
                }),
        );
    }
    Ok(latest(&rows, now))
}

/// Rows the store holds at most for `hosts` hosts with `signals` signals
/// each, at the given retention: the bound the sampling keeps.
pub fn row_bound(hosts: i64, signals: i64, keep: Retention) -> i64 {
    let per = |keep_ms: i64, tier: i64| keep_ms / (tier * 1000) + 1;
    hosts
        * signals
        * (per(keep.keep_1m, TIER_1M) + per(keep.keep_15m, TIER_15M) + per(keep.keep_1h, TIER_1H))
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_800_000_000_000; // a minute boundary

    #[test]
    fn chatty_and_sparse_hosts_get_one_row_per_bucket() {
        let mut p = Pending::default();
        // "a" reports ten times in the minute, "b" once.
        for i in 0..10 {
            p.record("a", "load1", i as f64, T0 + i * 5_000, "host");
        }
        p.record("b", "load1", 3.0, T0 + 59_000, "host");
        let rows = p.drain();
        assert_eq!(rows.len(), 2);
        let a = &rows[0];
        assert_eq!(
            (a.min_v, a.max_v, a.sum_v, a.last_v, a.n),
            (0.0, 9.0, 45.0, 9.0, 10)
        );
        assert_eq!(a.bucket_ts, rows[1].bucket_ts, "buckets align across hosts");
        assert_eq!(a.bucket_ts % 60_000, 0);
    }

    #[test]
    fn unknown_signals_and_bad_values_are_dropped() {
        let mut p = Pending::default();
        assert!(!p.record("a", "my_custom_metric", 1.0, T0, "x"));
        assert!(!p.record("a", "load1", f64::NAN, T0, "x"));
        assert!(!p.record("a", "gpu_util:9", 1.0, T0, "x"));
        assert!(!p.record("a", "plan_used:anthropic:1y", 1.0, T0, "x"));
        assert!(p.record("a", "plan_used:anthropic:5h", 0.5, T0, "x"));
        assert!(p.record("*", "credit_usd:openrouter", 3.0, T0, "api"));
        assert_eq!(p.dropped, 4);
        assert_eq!(p.len(), 2);
    }

    #[test]
    fn rollups_match_a_recompute_and_are_idempotent() {
        let mut p = Pending::default();
        for m in 0..30 {
            p.record("a", "ram_free", 100.0 - m as f64, T0 + m * 60_000, "host");
        }
        let fine = p.drain();
        let up = rollup(&fine, TIER_15M);
        assert_eq!(up.len(), 2);
        assert_eq!(
            (up[0].min_v, up[0].max_v, up[0].n, up[0].last_v),
            (86.0, 100.0, 15, 86.0)
        );
        assert_eq!(up[1].last_v, 71.0);
        assert_eq!(rollup(&fine, TIER_15M), up, "same input, same buckets");
        let hour = rollup(&up, TIER_1H);
        assert_eq!((hour[0].n, hour[0].min_v, hour[0].max_v), (30, 71.0, 100.0));
    }

    #[test]
    fn gaps_read_as_stale_never_carried_forward() {
        let mut p = Pending::default();
        p.record("a", "ram_free", 5.0, T0, "host");
        p.record("a", "load1", 2.0, T0, "host");
        p.record("a", "cpu_count", 4.0, T0, "host");
        let rows = p.drain();
        let fresh = latest(&rows, T0 + 30_000);
        assert_eq!(fresh["a"].ram_free, Some(5.0));
        assert_eq!(fresh["a"].load1, Some(2.0));
        let later = latest(&rows, T0 + 5 * 60_000);
        assert!(
            later
                .get("a")
                .is_none_or(|m| m.ram_free.is_none() && m.load1.is_none()),
            "five minutes without a report is unknown"
        );
    }

    #[test]
    fn storage_stays_within_the_bound() {
        // 5 hosts × 12 signals sampled every minute for a simulated week,
        // rolled up and expired as the compactor would.
        let keep = Retention::default();
        let hosts = 5;
        let signals = 12;
        let mut fine: Vec<HostSample> = Vec::new();
        let mut coarse: Vec<HostSample> = Vec::new();
        let week = 7 * 24 * 60;
        for m in 0..week {
            let mut p = Pending::default();
            let at = T0 + m * 60_000;
            for h in 0..hosts {
                for s in [
                    "slots_used",
                    "slots_max",
                    "load1",
                    "cpu_count",
                    "ram_free",
                    "ram_total",
                    "disk_free",
                    "in_flight",
                    "queued",
                    "tok_s",
                    "gpu_util:0",
                    "vram_free:0",
                ] {
                    p.record(&format!("h{h}"), s, 1.0, at, "t");
                }
            }
            fine.extend(p.drain());
        }
        let end = T0 + week * 60_000;
        fine.retain(|r| r.bucket_ts >= end - keep.keep_1m);
        coarse.extend(rollup(&fine, TIER_15M));
        coarse.extend(rollup(&rollup(&fine, TIER_15M), TIER_1H));
        let total = (fine.len() + coarse.len()) as i64;
        assert!(
            total <= row_bound(hosts, signals, keep),
            "{total} rows over the bound"
        );
        assert_eq!(
            fine.len() as i64,
            hosts * signals * (keep.keep_1m / 60_000),
            "one row per host, signal and minute"
        );
    }

    #[test]
    fn one_sample_reads_hosts_brokers_plans_and_credit() {
        use crate::facts::{Credit, HostFacts, Snapshot};
        use kls_core::belai::status::{MachineGpu, MachineStats};
        use kls_core::llm::status::{BrokerStatus, ModelServer};
        let mut gone = HostFacts {
            node_id: "gone".into(),
            revoked: true,
            ..Default::default()
        };
        gone.slots_max = 4;
        let a = HostFacts {
            node_id: "a".into(),
            slots_used: 1,
            slots_max: 4,
            plan: vec![kls_core::belai::plan::PlanLimit {
                provider: "anthropic".into(),
                window: "1d".into(),
                used_fraction: 0.4,
                reset_at: T0 + 3_600_000,
                ..Default::default()
            }],
            ..Default::default()
        };
        let br = HostFacts {
            node_id: "br".into(),
            kind: "broker".into(),
            slots_max: 4,
            ..Default::default()
        };
        let mut credit = std::collections::HashMap::new();
        credit.insert(
            "openrouter".to_string(),
            Credit {
                left_usd: 7.5,
                source: "api".into(),
                ..Default::default()
            },
        );
        let snap = Snapshot {
            now: T0,
            hosts: vec![gone, a, br],
            credit,
            ..Default::default()
        };
        let mut status = HashMap::new();
        status.insert(
            "a".to_string(),
            MachineStats {
                cpu_count: 8,
                load1: 2.0,
                ram_total: 16 << 30,
                ram_free: 4 << 30,
                disk_free: 50 << 30,
                gpus: vec![MachineGpu {
                    util_pct: 30,
                    vram_free: 1 << 30,
                    ..Default::default()
                }],
            },
        );
        let mut brokers = HashMap::new();
        brokers.insert(
            "br".to_string(),
            BrokerStatus {
                ram_free: 8 << 30,
                servers: vec![
                    ModelServer {
                        in_flight: 2,
                        queued: 1,
                        tok_s: 10.0,
                        ttft_p50_ms: 300,
                        errors: 4,
                        ..Default::default()
                    },
                    ModelServer {
                        in_flight: 1,
                        tok_s: 5.0,
                        ttft_p50_ms: 900,
                        errors: 1,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        );
        let mut p = Pending::default();
        sample_snapshot(&mut p, &snap, &status, &brokers, T0 + 1_000);
        let rows = p.drain();
        let get = |n: &str, s: &str| {
            rows.iter()
                .find(|r| r.node_id == n && r.signal == s)
                .map(|r| r.last_v)
        };
        assert!(
            rows.iter().all(|r| r.node_id != "gone"),
            "revoked hosts are not sampled"
        );
        assert_eq!(get("a", "load1"), Some(2.0));
        assert_eq!(get("a", "gpu_util:0"), Some(30.0));
        assert_eq!(get("a", "plan_used:anthropic:1d"), Some(0.4));
        assert_eq!(get("br", "in_flight"), Some(3.0));
        assert_eq!(get("br", "tok_s"), Some(15.0));
        assert_eq!(get("br", "ttft_ms"), Some(900.0));
        assert_eq!(get("br", "errors"), Some(5.0));
        assert_eq!(get("*", "credit_usd:openrouter"), Some(7.5));
        assert_eq!(p.dropped, 0);
        let m = latest(&rows, T0 + 2_000);
        assert_eq!(m["a"].cpu_count, Some(8.0));
        assert_eq!(m["a"].vram_free, Some((1u64 << 30) as f64));
    }
}
