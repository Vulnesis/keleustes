//! The reporter loop a process runs when its machine reports to a main
//! Keleustes over the node link (kls-broker, a satellite Keleustes):
//!
//! 1. a heartbeat first, to learn whether this reporter owns the machine
//!    and main's scan settings, before walking anything;
//! 2. a full scan when main wants one (its copy differs or is missing) and
//!    on main's interval, but only while this reporter owns the machine;
//! 3. a targeted scan for every rescan main asks for, answered by id;
//! 4. heartbeats in between, so main sees the reporter live and can hand
//!    it rescans within seconds.
//!
//! A reporter that does not own the machine (Keleustes itself runs there)
//! only sends heartbeats: no two reporters walk the same home folder.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use kls_proto::v1 as pb;
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::{Options, scan};

/// Who reports.
#[derive(Clone, Debug)]
pub struct ReporterOpts {
    /// "broker", "keleustes-satellite", ...
    pub reporter: String,
    pub version: String,
}

/// What survives a reconnect.
#[derive(Debug)]
pub struct State {
    pub generation: u64,
    /// Digest of the last full report sent.
    pub digest: String,
    pub owner: bool,
    want_full: bool,
    next_full: Option<Instant>,
    heartbeat: Duration,
    interval: Duration,
    config: Option<pb::ReadinessConfig>,
    rescans: Vec<pb::ReadinessRescan>,
    machine: Option<pb::ReadinessMachine>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            generation: 0,
            digest: String::new(),
            owner: false,
            want_full: false,
            next_full: None,
            heartbeat: Duration::from_secs(20),
            interval: Duration::from_secs(30 * 60),
            config: None,
            rescans: Vec::new(),
            machine: None,
        }
    }
}

pub type Shared = Arc<Mutex<State>>;

pub fn shared() -> Shared {
    Arc::default()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Scan options from main's config.
pub fn options_from(c: Option<&pb::ReadinessConfig>, o: &ReporterOpts) -> Options {
    let mut opts = Options {
        reporter: o.reporter.clone(),
        reporter_version: o.version.clone(),
        ..Default::default()
    };
    if let Some(c) = c {
        if !c.roots.is_empty() {
            opts.roots = c.roots.clone();
        }
        opts.excludes = c.excludes.clone();
        if c.max_depth > 0 {
            opts.max_depth = c.max_depth as usize;
        }
        opts.commit_window = c.commit_window as usize;
        if c.budget_s > 0 {
            opts.budget = Duration::from_secs(c.budget_s as u64);
        }
        opts.forge_hosts = c
            .forge_hosts
            .iter()
            .filter_map(|h| h.split_once('|'))
            .map(|(f, h)| (f.to_string(), h.to_string()))
            .collect();
        opts.tools = c.tools.clone();
    }
    opts
}

async fn machine(st: &Shared, o: &ReporterOpts) -> pb::ReadinessMachine {
    if let Some(m) = st.lock().await.machine.clone() {
        return m;
    }
    let m = pb::ReadinessMachine {
        key: crate::machine::key().await,
        hostname: crate::machine::hostname(),
        os: crate::machine::os().into(),
        arch: std::env::consts::ARCH.into(),
        reporter: o.reporter.clone(),
        reporter_version: o.version.clone(),
    };
    st.lock().await.machine = Some(m.clone());
    m
}

fn apply(st: &mut State, ack: pb::ReadinessAck) {
    st.owner = ack.owner;
    if ack.accepted_generation > st.generation {
        st.generation = ack.accepted_generation;
    }
    if ack.heartbeat_s > 0 {
        st.heartbeat = Duration::from_secs(ack.heartbeat_s.clamp(5, 600) as u64);
    }
    if ack.interval_s > 0 {
        st.interval = Duration::from_secs(ack.interval_s.max(60) as u64);
    }
    if ack.config.is_some() {
        st.config = ack.config;
    }
    st.want_full = ack.owner && ack.want == "full";
    for r in ack.rescans {
        if !st.rescans.iter().any(|x| x.id == r.id) {
            st.rescans.push(r);
        }
    }
    if !ack.owner {
        st.rescans.clear();
        st.next_full = None;
    }
}

/// One step: a heartbeat, a full report, or the next rescan. Returns how
/// long to wait before the next step.
pub async fn step<F, Fut>(send: &mut F, st: &Shared, o: &ReporterOpts) -> Result<Duration>
where
    F: FnMut(pb::ReadinessReport) -> Fut,
    Fut: Future<Output = Result<pb::ReadinessAck>>,
{
    let m = machine(st, o).await;
    let (rescan, full, cfg) = {
        let s = st.lock().await;
        let due = s.owner && s.next_full.is_some_and(|t| Instant::now() >= t);
        (
            if s.owner {
                s.rescans.first().cloned()
            } else {
                None
            },
            s.want_full || due,
            s.config.clone(),
        )
    };
    let report = if let Some(r) = &rescan {
        // A fix first, when main asked for one (and this machine allows it).
        let fixed = if r.fix.is_empty() {
            None
        } else if !crate::fix::remote_fixes_allowed() {
            Some(pb::ReadinessFixResult {
                id: r.id.clone(),
                ok: false,
                output: "fixes are turned off on this machine (KELEUSTES_READINESS_FIXES)".into(),
            })
        } else {
            let args: serde_json::Value =
                serde_json::from_str(&r.fix_args_json).unwrap_or_default();
            let res = crate::fix::apply(&r.fix, &args).await;
            Some(pb::ReadinessFixResult {
                id: r.id.clone(),
                ok: res.is_ok(),
                output: match res {
                    Ok(out) => out,
                    Err(e) => format!("{e:#}"),
                },
            })
        };
        let mut opts = options_from(cfg.as_ref(), o);
        opts.only_repos = r.repos.clone();
        opts.machine_only = r.machine_only;
        opts.generation = { st.lock().await.generation + 1 }.max(now_ms());
        let mut rep = scan(&opts).await;
        if let Some(sc) = rep.scope.as_mut() {
            sc.answers = vec![r.id.clone()];
            sc.fix_results = fixed.into_iter().collect();
        }
        rep
    } else if full {
        let mut opts = options_from(cfg.as_ref(), o);
        opts.generation = { st.lock().await.generation + 1 }.max(now_ms());
        scan(&opts).await
    } else {
        let s = st.lock().await;
        pb::ReadinessReport {
            machine: Some(m),
            scope: Some(pb::ReadinessScope {
                generation: s.generation,
                digest: s.digest.clone(),
                digest_only: true,
                ..Default::default()
            }),
            ..Default::default()
        }
    };
    let sent_digest = report
        .scope
        .as_ref()
        .map(|s| s.digest.clone())
        .unwrap_or_default();
    let sent_gen = report.scope.as_ref().map_or(0, |s| s.generation);
    let ack = send(report).await?;
    let mut s = st.lock().await;
    if rescan.is_some() || full {
        s.digest = sent_digest;
        s.generation = s.generation.max(sent_gen);
        if let Some(r) = &rescan {
            s.rescans.retain(|x| x.id != r.id);
        }
        if full {
            s.next_full = Some(Instant::now() + s.interval);
        }
    }
    apply(&mut s, ack);
    if s.owner && s.next_full.is_none() {
        s.next_full = Some(Instant::now() + s.interval);
    }
    Ok(if s.want_full || !s.rescans.is_empty() {
        Duration::ZERO
    } else {
        s.heartbeat
    })
}

/// Runs steps until `send` fails (the link dropped); the caller redials
/// and calls again with the same state.
pub async fn run<F, Fut>(mut send: F, st: Shared, o: ReporterOpts) -> Result<()>
where
    F: FnMut(pb::ReadinessReport) -> Fut,
    Fut: Future<Output = Result<pb::ReadinessAck>>,
{
    loop {
        let wait = step(&mut send, &st, &o).await?;
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }
}

/// [`run`] over a node-link channel.
pub async fn run_over(ch: tonic::transport::Channel, st: Shared, o: ReporterOpts) -> Result<()> {
    let client = pb::host_client::HostClient::new(ch).max_encoding_message_size(32 << 20);
    run(
        move |r| {
            let mut c = client.clone();
            async move { Ok(c.readiness(r).await?.into_inner()) }
        },
        st,
        o,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    fn opts() -> ReporterOpts {
        ReporterOpts {
            reporter: "broker".into(),
            version: "t".into(),
        }
    }

    fn ack(owner: bool, want: &str, rescans: Vec<pb::ReadinessRescan>) -> pb::ReadinessAck {
        pb::ReadinessAck {
            owner,
            want: want.into(),
            heartbeat_s: 20,
            interval_s: 1800,
            // A root with nothing in it keeps the test scan small.
            config: Some(pb::ReadinessConfig {
                roots: vec!["/nonexistent-kls-test".into()],
                ..Default::default()
            }),
            rescans,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn heartbeat_first_then_full_only_when_owner_and_wanted() {
        let sent: Arc<StdMutex<Vec<pb::ReadinessReport>>> = Arc::default();
        let acks: Arc<StdMutex<Vec<pb::ReadinessAck>>> = Arc::new(StdMutex::new(vec![
            ack(true, "full", vec![]),
            ack(
                true,
                "digest",
                vec![pb::ReadinessRescan {
                    id: "r1".into(),
                    repos: vec!["~/a".into()],
                    machine_only: false,
                    ..Default::default()
                }],
            ),
            ack(true, "digest", vec![]),
            ack(false, "none", vec![]),
            ack(false, "none", vec![]),
        ]));
        let (s2, a2) = (sent.clone(), acks.clone());
        let mut send = move |r: pb::ReadinessReport| {
            s2.lock().unwrap().push(r);
            let a = a2.lock().unwrap().remove(0);
            async move { Ok(a) }
        };
        let st = shared();
        let o = opts();
        // 1: heartbeat (no facts yet); main wants a full report.
        assert_eq!(step(&mut send, &st, &o).await.unwrap(), Duration::ZERO);
        // 2: full report; main hands back a rescan.
        assert_eq!(step(&mut send, &st, &o).await.unwrap(), Duration::ZERO);
        // 3: the rescan, answered by id.
        assert_eq!(
            step(&mut send, &st, &o).await.unwrap(),
            Duration::from_secs(20)
        );
        // 4: heartbeat; main says another reporter owns the machine now.
        step(&mut send, &st, &o).await.unwrap();
        // 5: still only heartbeats.
        step(&mut send, &st, &o).await.unwrap();
        assert!(!st.lock().await.owner);
        let sent = sent.lock().unwrap();
        let sc = |i: usize| sent[i].scope.clone().unwrap();
        assert!(sc(0).digest_only);
        assert!(!sc(1).digest_only && sc(1).only_repos.is_empty());
        assert_eq!(sc(2).answers, vec!["r1".to_string()]);
        assert_eq!(sc(2).only_repos, vec!["~/a".to_string()]);
        assert!(sc(3).digest_only && sc(4).digest_only);
        // The heartbeat carries the last full report's digest.
        assert_eq!(sc(3).digest, sc(2).digest);
        assert!(sc(1).generation > 0 && sc(2).generation > sc(1).generation);
    }
}
