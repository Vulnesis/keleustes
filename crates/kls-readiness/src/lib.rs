//! `kls-readiness`: what every machine in the fleet needs before the
//! factory can work there, as persistent user actions.
//!
//! Reports ([`kls_scan::pb::ReadinessReport`]) arrive from this machine's
//! own scan, from a headless Keleustes sharing the database, and (through
//! the node link) from satellites, brokers and belai. [`ingest`] merges
//! each into the machine's snapshot, asks the forges what it needs
//! ([`lookups`]), runs the [`rules`] and reconciles the actions
//! ([`reconcile`]): new gaps open actions, closed gaps finish them, and a
//! person marking one done gets it checked first ([`complete`]).
//!
//! One run raises one `readiness.run.finished` event; the desktop shows a
//! notice only when it found something new.

pub mod capabilities;
pub mod context;
pub mod custom;
pub mod facts;
pub mod fix;
pub mod ingest;
pub mod lookups;
pub mod model;
pub mod node;
pub mod overrides;
pub mod reconcile;
pub mod remote;
pub mod repo_index;
pub mod rules;
pub mod settings;

pub use ingest::{Ingested, Reporter, ingest, kinds};

use anyhow::{Result, anyhow, bail};
use kls_core::Core;
use kls_store::now_ms;
use kls_store::readiness::{ReadinessAction, ReadinessActionQuery};
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::Mutex;

/// How long mark-done waits for another machine's rescan.
pub const CHECK_WAIT: Duration = Duration::from_secs(60);

/// How this process takes part.
#[derive(Clone, Debug, Default)]
pub struct StartOpts {
    /// No window: a server, a container, or a headless instance on a
    /// shared database.
    pub headless: bool,
    pub version: String,
}

static MACHINE: OnceLock<String> = OnceLock::new();
static OPTS: OnceLock<StartOpts> = OnceLock::new();
/// One local scan at a time; the last result for callers that waited.
static RUNNING: Mutex<Option<Ingested>> = Mutex::const_new(None);

/// This machine's key (cached).
pub async fn machine_key() -> String {
    if let Some(k) = MACHINE.get() {
        return k.clone();
    }
    let k = kls_scan::machine::key().await;
    MACHINE.get_or_init(|| k).clone()
}

/// The reporter this process scans as.
pub async fn local_reporter(core: &Core) -> Reporter {
    let opts = OPTS.get().cloned().unwrap_or_default();
    let shared = core.store().dialect() == kls_store::Dialect::Postgres;
    let key = machine_key().await;
    Reporter {
        id: format!("keleustes@{}", &key[..12.min(key.len())]),
        kind: if opts.headless && shared {
            "keleustes-headless-db".into()
        } else {
            "keleustes-main".into()
        },
        local: true,
    }
}

/// What a targeted rescan should cover.
#[derive(Clone, Debug, Default)]
pub struct Target {
    pub repos: Vec<String>,
    pub machine_only: bool,
}

/// Scans this machine and takes the report in. Concurrent callers wait
/// for the running scan and get its result.
pub async fn scan_local(core: &Core, trigger: &str, target: Option<Target>) -> Result<Ingested> {
    let mut guard = match RUNNING.try_lock() {
        Ok(g) => g,
        Err(_) => {
            // Someone is scanning; a full-scan caller takes that result.
            let g = RUNNING.lock().await;
            if target.is_none()
                && let Some(last) = g.as_ref()
            {
                return Ok(last.clone());
            }
            g
        }
    };
    let s = settings::load(core).await;
    let key = machine_key().await;
    let opts = OPTS.get().cloned().unwrap_or_default();
    // Hosts the machine's known repositories use, so a partial scan still
    // probes every forge CLI.
    let forge_hosts: Vec<(String, String)> = core
        .store()
        .readiness_repos(&key, false)
        .await
        .unwrap_or_default()
        .iter()
        .flat_map(|r| ingest::repo_from_row(r).remotes)
        .filter(|m| m.on_forge())
        .map(|m| (m.forge, m.host))
        .collect();
    let is_check = target.is_some();
    let target = target.unwrap_or_default();
    let reporter = local_reporter(core).await;
    let o = kls_scan::Options {
        roots: s.roots.clone(),
        excludes: s.excludes.clone(),
        max_depth: s.max_depth,
        budget: s.budget,
        commit_window: s.commit_window,
        reporter: reporter.kind.clone(),
        reporter_version: opts.version.clone(),
        generation: 0,
        only_repos: target.repos.clone(),
        machine_only: target.machine_only,
        forge_hosts,
        tools: overrides::in_use().probes(),
    };
    let report = kls_scan::scan(&o).await;
    let r = ingest(
        core,
        &report,
        &reporter,
        ingest::IngestOpts {
            trigger: trigger.into(),
            lookups: None,
            lookup_only: is_check.then(|| target.repos.clone()),
        },
    )
    .await?;
    *guard = Some(r.clone());
    Ok(r)
}

/// Records how this process takes part, without starting the loop (a CLI
/// verb that scans once). The first call wins.
pub fn init(opts: StartOpts) {
    settings::register();
    let _ = OPTS.set(opts);
}

/// Starts this process's readiness loop: a scan at startup (unless turned
/// off), one every interval, one whenever a `readiness.rescan` event names
/// this machine (or every machine), and the stale-machine sweep.
pub fn start(core: &Core, opts: StartOpts) {
    init(opts);
    let core = core.clone();
    tokio::spawn(async move {
        let mut bus = core.subscribe();
        let key = machine_key().await;
        let s = settings::load(&core).await;
        if s.on_startup {
            run_logged(&core, "startup", None).await;
        }
        loop {
            let s = settings::load(&core).await;
            // Up to a tenth of the interval of jitter, so a fleet started
            // together does not scan in step.
            let jitter =
                Duration::from_millis((now_ms() as u64) % (s.interval.as_millis() as u64 / 10 + 1));
            let wait = tokio::time::sleep(s.interval + jitter);
            tokio::pin!(wait);
            let mut poll = tokio::time::interval(REQUEST_POLL);
            poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = &mut wait => {
                        sweep_stale(&core, &s).await;
                        run_logged(&core, "interval", None).await;
                        break;
                    }
                    _ = poll.tick() => {
                        // Requests another process stored for this machine
                        // (a headless Keleustes on the shared database, or
                        // main asking this one).
                        take_requests(&core, &key).await;
                    }
                    ev = bus.recv() => {
                        let ev = match ev {
                            Ok(ev) => ev,
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(_) => return,
                        };
                        if ev.kind == kls_core::kinds::NODE_REVOKED {
                            archive_reporter(&core, &ev.subject).await;
                            continue;
                        }
                        if ev.kind != kinds::RESCAN {
                            continue;
                        }
                        let d: Value = serde_json::from_str(&ev.data_json).unwrap_or_default();
                        let target = d["machineKey"].as_str().unwrap_or("");
                        if target != key && target != "*" {
                            continue;
                        }
                        let repos: Vec<String> = d["repos"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
                        let t = if repos.is_empty() && !d["machineOnly"].as_bool().unwrap_or(false) {
                            None
                        } else {
                            Some(Target { repos, machine_only: d["machineOnly"].as_bool().unwrap_or(false) })
                        };
                        run_logged(&core, d["trigger"].as_str().unwrap_or("owner"), t).await;
                    }
                }
            }
        }
    });
}

async fn run_logged(core: &Core, trigger: &str, t: Option<Target>) {
    match scan_local(core, trigger, t).await {
        Ok(r) => tracing::info!(
            new = r.counts.new,
            reopened = r.counts.reopened,
            resolved = r.counts.resolved,
            open = r.counts.open,
            repos = r.repos,
            "readiness {trigger} scan"
        ),
        Err(e) => tracing::warn!("readiness {trigger} scan: {e:#}"),
    }
}

/// How often a local loop looks for rescans stored for its machine.
const REQUEST_POLL: Duration = Duration::from_secs(10);

/// Runs the rescans stored for this machine, then marks them done.
async fn take_requests(core: &Core, key: &str) {
    let reporter = local_reporter(core).await;
    let Ok(reqs) = core
        .store()
        .readiness_take_requests(key, &reporter.id)
        .await
    else {
        return;
    };
    for r in reqs {
        let (repos, machine_only) = remote::request_scope(&r);
        let t = (!repos.is_empty() || machine_only).then_some(Target {
            repos,
            machine_only,
        });
        // A fix asked for from another process runs here, on its machine.
        let fixed = match remote::request_fix(&r) {
            Some((fix, args)) => Some(
                kls_scan::fix::apply(&fix, &serde_json::from_str(&args).unwrap_or_default()).await,
            ),
            None => None,
        };
        run_logged(core, "request", t).await;
        let (state, result) = match fixed {
            Some(Ok(out)) => ("done", out),
            Some(Err(e)) => ("failed", format!("{e:#}")),
            None => ("done", String::new()),
        };
        let _ = core
            .store()
            .readiness_finish_request(&r.id, state, &result)
            .await;
    }
}

/// A revoked node no longer reports: machines it owned, with no other live
/// reporter, are archived with their open actions (they come back if the
/// machine reports again).
async fn archive_reporter(core: &Core, node_id: &str) {
    let store = core.store();
    let Ok(hosts) = store.readiness_hosts().await else {
        return;
    };
    let s = settings::load(core).await;
    let live_after = now_ms() - 3 * s.interval.as_millis() as i64;
    for h in hosts.into_iter().filter(|h| h.owner_reporter == node_id) {
        let others = store
            .readiness_reporters(&h.machine_key)
            .await
            .unwrap_or_default()
            .into_iter()
            .any(|r| r.reporter_id != node_id && r.last_report_at >= live_after);
        if others {
            continue;
        }
        let _ = store
            .readiness_set_host_state(&h.machine_key, "archived")
            .await;
        let _ = store
            .readiness_move_actions(&h.machine_key, "open", "archived")
            .await;
        let _ = core
            .emit(
                kinds::RUN_FINISHED,
                &h.machine_key,
                &json!({ "machineKey": h.machine_key, "hostname": h.hostname, "archived": true }),
            )
            .await;
    }
}

/// Marks machines that stopped reporting as stale.
async fn sweep_stale(core: &Core, s: &settings::Settings) {
    let cutoff = now_ms() - s.stale_after.as_millis() as i64;
    let Ok(hosts) = core.store().readiness_hosts().await else {
        return;
    };
    for h in hosts {
        if h.state == "live" && h.last_report_at < cutoff {
            let _ = core
                .store()
                .readiness_set_host_state(&h.machine_key, "stale")
                .await;
        }
    }
}

/// Stores a request for another machine's reporter: a rescan of `target`,
/// after running `fix` (`{"fix", "args"}`) when given. Returns its id.
pub async fn queue_request(
    core: &Core,
    machine_key: &str,
    target: &Target,
    fix: Option<Value>,
    action_id: &str,
) -> Result<String> {
    let id = uuid::Uuid::now_v7().to_string();
    core.store()
        .readiness_request(&kls_store::readiness::ReadinessRequest {
            id: id.clone(),
            machine_key: machine_key.to_string(),
            repos_json: remote::request_json_fix(&target.repos, target.machine_only, fix),
            action_id: action_id.to_string(),
            state: "pending".into(),
            requested_at: now_ms(),
            ..Default::default()
        })
        .await?;
    Ok(id)
}

/// Waits (through the database, so any process can) until request `id` is
/// answered; returns it, or `None` after `wait`.
pub async fn wait_request(
    core: &Core,
    id: &str,
    wait: Duration,
) -> Result<Option<kls_store::readiness::ReadinessRequest>> {
    let until = tokio::time::Instant::now() + wait;
    loop {
        if let Some(r) = core.store().readiness_request_by_id(id).await?
            && matches!(r.state.as_str(), "done" | "failed")
        {
            return Ok(Some(r));
        }
        if tokio::time::Instant::now() >= until {
            return Ok(None);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Asks the reporter of `machine_key` ("*" for every machine) to scan.
/// This machine hears it as an event; every other machine gets a stored
/// request, which its reporter picks up with its next heartbeat (node
/// reporters) or poll (a headless Keleustes on the shared database).
pub async fn request_rescan(
    core: &Core,
    machine_key: &str,
    repos: &[String],
    machine_only: bool,
    trigger: &str,
) -> Result<()> {
    let me = self::machine_key().await;
    let targets: Vec<String> = if machine_key == "*" {
        core.store()
            .readiness_hosts()
            .await?
            .into_iter()
            .filter(|h| h.state == "live")
            .map(|h| h.machine_key)
            .collect()
    } else {
        vec![machine_key.to_string()]
    };
    let target = Target {
        repos: repos.to_vec(),
        machine_only,
    };
    for key in targets.iter().filter(|k| **k != me) {
        queue_request(core, key, &target, None, "").await?;
    }
    core.emit(
        kinds::RESCAN,
        machine_key,
        &json!({ "machineKey": machine_key, "repos": repos, "machineOnly": machine_only, "trigger": trigger }),
    )
    .await?;
    Ok(())
}

pub async fn actions(core: &Core, q: &ReadinessActionQuery) -> Result<Vec<ReadinessAction>> {
    core.store().readiness_actions(q).await
}

/// What marking an action done found.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase", tag = "result")]
pub enum Checked {
    /// The check passed: the action is done.
    Done { action: ReadinessAction },
    /// The gap is still there: the action stays open with fresh details.
    Blocked {
        action: ReadinessAction,
        problems: Vec<String>,
    },
}

/// Marks an action done after checking it: rescans what it covers and
/// closes it only if the gap is gone. Otherwise the action stays open, its
/// details refreshed and the problems returned.
pub async fn complete(core: &Core, id: &str, who: &str) -> Result<Checked> {
    let store = core.store();
    let a = store
        .readiness_action(id)
        .await?
        .ok_or_else(|| anyhow!("no readiness action {id}"))?;
    if a.state != "open" {
        bail!("action {id} is {}", a.state);
    }
    let target = check_target(&a);
    if a.machine_key == machine_key().await {
        scan_local(core, "check", Some(target)).await?;
    } else {
        let host = store.readiness_host(&a.machine_key).await?;
        let name = host
            .as_ref()
            .map(|h| h.hostname.clone())
            .unwrap_or_else(|| a.machine_key.clone());
        if host.as_ref().is_some_and(|h| h.state != "live") {
            bail!("cannot verify: {name} is not reporting");
        }
        let req = queue_request(core, &a.machine_key, &target, None, id).await?;
        if wait_request(core, &req, CHECK_WAIT).await?.is_none() {
            bail!(
                "cannot verify: {name} did not rescan within {}s (offline?)",
                CHECK_WAIT.as_secs()
            );
        }
    }
    settle(core, id, who).await
}

/// After a rescan covering it: closes the action if the scan found the gap
/// gone, or records the failed check and its problems.
pub(crate) async fn settle(core: &Core, id: &str, who: &str) -> Result<Checked> {
    let store = core.store();
    let mut now = store
        .readiness_action(id)
        .await?
        .ok_or_else(|| anyhow!("readiness action {id} vanished"))?;
    let at = now_ms();
    now.last_checked_at = at;
    let result = if now.state == "done" {
        // Closed because its rule was turned off: nobody fixed it.
        if now.done_by != reconcile::RULE_OFF {
            now.done_by = format!("owner:{who}");
        }
        now.check_result_json = json!({ "ok": true, "at": at }).to_string();
        store.readiness_update_action(&now).await?;
        Checked::Done {
            action: now.clone(),
        }
    } else {
        let problems = problems_of(&now);
        now.check_result_json = json!({ "ok": false, "at": at, "problems": problems }).to_string();
        store.readiness_update_action(&now).await?;
        Checked::Blocked {
            action: now.clone(),
            problems,
        }
    };
    let ok = matches!(result, Checked::Done { .. });
    action_audit(core, &now, who, if ok { "done" } else { "check_failed" }).await;
    core.emit(
        kinds::ACTION,
        &now.id,
        &json!({ "id": now.id, "change": if ok { "done" } else { "check_failed" }, "by": who }),
    )
    .await?;
    Ok(result)
}

/// What is still wrong, from an action's title and details.
fn problems_of(a: &ReadinessAction) -> Vec<String> {
    let d: Value = serde_json::from_str(&a.details_json).unwrap_or_default();
    let mut p = vec![a.title.clone()];
    if let Some(why) = d["why"].as_str() {
        p.push(why.to_string());
    }
    if let Some(gaps) = d["gaps"].as_array() {
        p.extend(gaps.iter().filter_map(|g| g.as_str().map(str::to_string)));
    }
    p
}

/// Dismisses an action (it stays dismissed while the gap persists), or
/// brings a dismissed one back.
pub async fn set_dismissed(
    core: &Core,
    id: &str,
    dismissed: bool,
    who: &str,
) -> Result<ReadinessAction> {
    let store = core.store();
    let mut a = store
        .readiness_action(id)
        .await?
        .ok_or_else(|| anyhow!("no readiness action {id}"))?;
    let (from, to, change) = if dismissed {
        ("open", "dismissed", "dismissed")
    } else {
        ("dismissed", "open", "undismissed")
    };
    if a.state != from {
        bail!("action {id} is {}", a.state);
    }
    a.state = to.into();
    a.done_by = if dismissed {
        format!("owner:{who}")
    } else {
        String::new()
    };
    a.done_at = if dismissed { now_ms() } else { 0 };
    store.readiness_update_action(&a).await?;
    action_audit(core, &a, who, change).await;
    core.emit(
        kinds::ACTION,
        &a.id,
        &json!({ "id": a.id, "change": change, "by": who }),
    )
    .await?;
    Ok(a)
}

async fn action_audit(core: &Core, a: &ReadinessAction, who: &str, change: &str) {
    let draft = kls_store::audit::LedgerDraft {
        kind: "readiness.action".into(),
        actor: who.into(),
        actor_kind: "user".into(),
        msg: format!("readiness action {change}: {}", a.title),
        subject: json!({ "id": a.id, "fingerprint": a.fingerprint, "machineKey": a.machine_key }),
        payload: json!({ "change": change, "state": a.state, "checkResult": serde_json::from_str::<Value>(&a.check_result_json).unwrap_or_default() }),
        origin: "factory".into(),
        ..Default::default()
    };
    if let Err(e) = core.audit_record(draft).await {
        tracing::warn!("readiness audit: {e:#}");
    }
}

/// What a check of `a` rescans: its repository, a project-wide action's
/// clones, or the machine-wide facts.
pub(crate) fn check_target(a: &ReadinessAction) -> Target {
    let listed: Vec<String> = serde_json::from_str::<Value>(&a.details_json)
        .ok()
        .and_then(|d| d["repos"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|p| p.as_str().map(str::to_string))
        .collect();
    if !a.repo_path.is_empty() {
        Target {
            repos: vec![a.repo_path.clone()],
            machine_only: false,
        }
    } else if a.rule_id.starts_with("slsa.") && !listed.is_empty() {
        Target {
            repos: listed,
            machine_only: false,
        }
    } else {
        Target {
            repos: vec![],
            machine_only: true,
        }
    }
}
