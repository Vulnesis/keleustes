//! Taking in one report: who owns the machine, merging the report into the
//! machine's snapshot, asking the forges, running the rules, reconciling
//! actions, and writing it all in one transaction, audited and announced.

use anyhow::{Result, bail};
use kls_core::Core;
use kls_scan::pb;
use kls_store::now_ms;
use kls_store::readiness::*;
use serde_json::json;
use std::collections::{HashMap, HashSet};

use crate::context::Product;
use crate::facts::{self, Facts, Repo};
use crate::lookups::{self, Lookups};
use crate::reconcile::{self, Counts};
use crate::rules::{self, RuleOpts};

pub mod kinds {
    /// A report was taken in: `{runId, machineKey, hostname, new, reopened,
    /// resolved, gone, open, trigger}`.
    pub const RUN_FINISHED: &str = "readiness.run.finished";
    /// An action changed by hand (done, dismissed, reopened, check failed).
    pub const ACTION: &str = "readiness.action";
    /// Asks the reporter of a machine to scan (`{machineKey, repos}`).
    pub const RESCAN: &str = "readiness.rescan";
}

/// Who sent a report.
#[derive(Clone, Debug)]
pub struct Reporter {
    /// "local", "db:<server id>", or a node id.
    pub id: String,
    /// "keleustes-main", "keleustes-satellite", "broker", "belai", ...
    pub kind: String,
    /// The report is about the machine this process runs on.
    pub local: bool,
}

/// Higher wins the machine.
pub fn priority(kind: &str) -> i64 {
    match kind {
        "keleustes-main" => 100,
        "keleustes-satellite" | "keleustes-headless-db" => 80,
        "broker" => 50,
        "belai" => 20,
        _ => 10,
    }
}

#[derive(Clone, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Ingested {
    pub run_id: String,
    pub machine_key: String,
    pub counts: Counts,
    /// This reporter owns the machine (its report was used).
    pub owner: bool,
    /// The report was older than one already taken.
    pub stale: bool,
    pub generation: u64,
    pub repos: usize,
}

fn js<T: serde::Serialize + ?Sized>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

/// A repository row as rule facts.
pub fn repo_from_row(r: &ReadinessRepoRow) -> Repo {
    Repo {
        path: r.path.clone(),
        worktree: r.worktree,
        head: r.head.clone(),
        branch: r.branch.clone(),
        detached: r.detached,
        dirty: r.dirty,
        branches: serde_json::from_str(&r.branches_json).unwrap_or_default(),
        remotes: serde_json::from_str(&r.remotes_json).unwrap_or_default(),
        git: serde_json::from_str(&r.git_json).unwrap_or_default(),
        commits: serde_json::from_str(&r.commits_json).unwrap_or_default(),
        ci: serde_json::from_str(&r.ci_json).unwrap_or_default(),
        context: serde_json::from_str(&r.context_json).unwrap_or_default(),
    }
}

fn row_from_repo(
    machine_key: &str,
    r: &Repo,
    prev: Option<&ReadinessRepoRow>,
    seen: Option<(i64, u64)>,
) -> ReadinessRepoRow {
    let (last_seen_at, generation) = match (seen, prev) {
        (Some((at, g)), _) => (at, g as i64),
        (None, Some(p)) => (p.last_seen_at, p.last_seen_generation),
        (None, None) => (now_ms(), 0),
    };
    ReadinessRepoRow {
        machine_key: machine_key.into(),
        path: r.path.clone(),
        worktree: r.worktree,
        head: r.head.clone(),
        branch: r.branch.clone(),
        detached: r.detached,
        dirty: r.dirty,
        branches_json: js(&r.branches),
        remotes_json: js(&r.remotes),
        git_json: js(&r.git),
        commits_json: js(&r.commits),
        ci_json: js(&r.ci),
        context_json: js(&r.context),
        first_seen_at: prev.map_or(last_seen_at, |p| p.first_seen_at),
        last_seen_at,
        last_seen_generation: generation,
        removed_at: 0,
    }
}

/// Whether a home-relative or absolute `path` is under one of `roots`.
pub fn under_roots(path: &str, roots: &[String]) -> bool {
    roots.iter().any(|r| {
        let r = r.trim_end_matches('/');
        path == r || path.starts_with(&format!("{r}/"))
    })
}

/// Options for one ingest.
#[derive(Clone, Debug, Default)]
pub struct IngestOpts {
    /// "startup", "owner", "interval", "node", "check", "watch".
    pub trigger: String,
    /// Forge lookups to use instead of asking the forges (tests, or a
    /// caller that already has them).
    pub lookups: Option<Lookups>,
    /// Look up only these repositories' remotes (freshness ignored); `None`
    /// looks up whatever is due. Accounts are always looked up.
    pub lookup_only: Option<Vec<String>>,
}

/// The reporter that owns a machine: the highest-priority one still live
/// (reported since `live_after`), `me` included.
fn elect(reporters: &[ReadinessReporter], me: &ReadinessReporter, live_after: i64) -> String {
    reporters
        .iter()
        .filter(|r| r.reporter_id != me.reporter_id && r.last_report_at >= live_after)
        .chain(std::iter::once(me))
        .max_by_key(|r| (r.priority, r.last_report_at))
        .map(|r| r.reporter_id.clone())
        .unwrap_or_default()
}

/// What a heartbeat found.
#[derive(Clone, Debug, Default)]
pub struct Beat {
    pub owner: bool,
    /// The generation stored for this reporter.
    pub generation: u64,
    /// Main holds this reporter's facts with the digest it sent.
    pub current: bool,
}

/// Takes in a digest-only heartbeat: refreshes the reporter's liveness and
/// says whether it owns the machine and whether main's copy is current.
pub async fn heartbeat(core: &Core, report: &pb::ReadinessReport, who: &Reporter) -> Result<Beat> {
    let Some(m) = report.machine.clone().filter(|m| !m.key.is_empty()) else {
        bail!("heartbeat without a machine key");
    };
    let scope = report.scope.clone().unwrap_or_default();
    let store = core.store();
    let settings = crate::settings::load(core).await;
    let now = now_ms();
    let reporters = store.readiness_reporters(&m.key).await?;
    let prev_gen = reporters
        .iter()
        .find(|r| r.reporter_id == who.id)
        .map_or(0, |p| p.generation.max(0) as u64);
    let me = ReadinessReporter {
        machine_key: m.key.clone(),
        reporter_id: who.id.clone(),
        kind: who.kind.clone(),
        priority: priority(&who.kind),
        generation: prev_gen as i64,
        version: m.reporter_version.clone(),
        last_report_at: now,
    };
    let live_after = now - 3 * settings.interval.as_millis() as i64;
    let owner = elect(&reporters, &me, live_after) == who.id;
    store
        .readiness_apply(&ReadinessApply {
            reporter: Some(me),
            ..Default::default()
        })
        .await?;
    let host = store.readiness_host(&m.key).await?;
    let current = host.is_some_and(|h| {
        h.owner_reporter == who.id
            && !scope.digest.is_empty()
            && h.last_digest == scope.digest
            && h.state == "live"
    }) && prev_gen > 0;
    Ok(Beat {
        owner,
        generation: prev_gen,
        current,
    })
}

/// Takes in a report.
pub async fn ingest(
    core: &Core,
    report: &pb::ReadinessReport,
    who: &Reporter,
    o: IngestOpts,
) -> Result<Ingested> {
    let Some(m) = report.machine.clone().filter(|m| !m.key.is_empty()) else {
        bail!("report without a machine key");
    };
    let key = m.key.clone();
    let scope = report.scope.clone().unwrap_or_default();
    let store = core.store();
    let settings = crate::settings::load(core).await;
    let now = now_ms();
    let mut out = Ingested {
        machine_key: key.clone(),
        ..Default::default()
    };

    // ---- generation and ownership ------------------------------------------
    let reporters = store.readiness_reporters(&key).await?;
    let prev = reporters.iter().find(|r| r.reporter_id == who.id);
    let prev_gen = prev.map_or(0, |p| p.generation.max(0) as u64);
    let generation = if scope.generation == 0 {
        prev_gen + 1
    } else if scope.generation <= prev_gen {
        out.stale = true;
        out.generation = prev_gen;
        return Ok(out);
    } else {
        scope.generation
    };
    out.generation = generation;
    let me = ReadinessReporter {
        machine_key: key.clone(),
        reporter_id: who.id.clone(),
        kind: who.kind.clone(),
        priority: priority(&who.kind),
        generation: generation as i64,
        version: m.reporter_version.clone(),
        last_report_at: now,
    };
    let live_after = now - 3 * settings.interval.as_millis() as i64;
    let owner = elect(&reporters, &me, live_after);
    out.owner = owner == who.id;
    if !out.owner {
        store
            .readiness_apply(&ReadinessApply {
                reporter: Some(me),
                ..Default::default()
            })
            .await?;
        return Ok(out);
    }

    // ---- merge the report into the snapshot --------------------------------
    let host_prev = store.readiness_host(&key).await?;
    let stored = store.readiness_repos(&key, true).await?;
    let stored_by: HashMap<&str, &ReadinessRepoRow> =
        stored.iter().map(|r| (r.path.as_str(), r)).collect();
    let mut f: Facts = facts::from_report(report, who.local);
    // An older reporter sends no machine context: keep the last one.
    if report.machine_context.is_none()
        && let Some(h) = &host_prev
    {
        f.machine = serde_json::from_str(&h.machine_json).unwrap_or_default();
    }
    let live: Vec<&str> = reporters
        .iter()
        .filter(|r| r.last_report_at >= live_after)
        .map(|r| r.reporter_id.as_str())
        .chain([who.id.as_str()])
        .collect();
    f.machine.products = products(core, &live).await;
    let reported: HashSet<String> = f.repos.iter().map(|r| r.path.clone()).collect();
    // Keep the forge items last found for each remote until looked up again.
    for r in &mut f.repos {
        if let Some(old) = stored_by.get(r.path.as_str()) {
            let old = repo_from_row(old);
            if !r.context.known {
                r.context = old.context.clone();
            }
            for m in &mut r.remotes {
                if let Some(om) = old
                    .remotes
                    .iter()
                    .find(|x| x.name == m.name && x.url == m.url)
                {
                    m.pulls = om.pulls.clone();
                    m.issues = om.issues.clone();
                    m.protected = om.protected;
                    m.can_push = om.can_push;
                    m.webhooks = om.webhooks.clone();
                    m.looked_up_at = om.looked_up_at;
                }
            }
        }
    }
    let full_walk = scope.complete && scope.only_repos.is_empty();
    let mut removed = Vec::new();
    for row in stored.iter().filter(|r| r.removed_at == 0) {
        if reported.contains(&row.path) {
            continue;
        }
        if full_walk && under_roots(&row.path, &scope.roots) {
            removed.push((key.clone(), row.path.clone()));
        } else {
            f.repos.push(repo_from_row(row));
        }
    }
    f.repos.sort_by(|a, b| a.path.cmp(&b.path));

    // ---- forge lookups and rules -------------------------------------------
    let l = match o.lookups {
        Some(l) => l,
        None => lookups::gather(core, &[&f], o.lookup_only.as_deref()).await,
    };
    for r in &mut f.repos {
        for m in &mut r.remotes {
            if let Some(x) = l.remote(&m.slug()) {
                if x.pulls.is_some() {
                    m.pulls = x.pulls.clone();
                }
                if x.issues.is_some() {
                    m.issues = x.issues.clone();
                }
                if x.protected.is_some() {
                    m.protected = x.protected;
                }
                if x.can_push.is_some() {
                    m.can_push = x.can_push;
                }
                if x.webhooks.is_some() {
                    m.webhooks = x.webhooks.clone();
                }
                m.lookup_error = x.error.clone();
                m.looked_up_at = now;
            }
        }
    }
    let rule_opts = RuleOpts {
        slsa_target: settings.slsa_target,
        overrides: crate::overrides::in_use(),
    };
    let mut outcomes = rules::evaluate(&f, &l, &rule_opts);
    let existing = store.readiness_actions_for(&key).await?;
    outcomes.extend(
        rule_opts
            .overrides
            .retired(existing.iter().map(|a| a.rule_id.as_str())),
    );
    let paths: HashSet<String> = f.repos.iter().map(|r| r.path.clone()).collect();
    let plan = reconcile::plan(&key, &outcomes, &existing, &paths, now);

    // ---- write -------------------------------------------------------------
    let run_id = uuid::Uuid::now_v7().to_string();
    let apply = ReadinessApply {
        host: Some(ReadinessHost {
            machine_key: key.clone(),
            hostname: m.hostname.clone(),
            os: m.os.clone(),
            arch: m.arch.clone(),
            owner_reporter: who.id.clone(),
            state: "live".into(),
            last_report_at: now,
            last_digest: scope.digest.clone(),
            roots_json: js(&scope.roots),
            git_global_json: js(&f.git_global),
            keys_json: js(&f.keys),
            forge_clis_json: js(&f.forge_clis),
            machine_json: js(&f.machine),
            notes_json: js(&scope.notes),
            first_seen_at: host_prev.as_ref().map_or(now, |h| h.first_seen_at),
            updated_at: now,
        }),
        reporter: Some(me),
        repos: f
            .repos
            .iter()
            .map(|r| {
                let seen = reported.contains(&r.path).then_some((now, generation));
                row_from_repo(&key, r, stored_by.get(r.path.as_str()).copied(), seen)
            })
            .collect(),
        removed,
        tools: Some((
            key.clone(),
            f.tools
                .iter()
                .map(|t| ReadinessToolRow {
                    machine_key: key.clone(),
                    name: t.name.clone(),
                    path: t.path.clone(),
                    version: t.version.clone(),
                    last_seen_at: now,
                })
                .collect(),
        )),
        insert: plan.insert.clone(),
        update: plan.update.clone(),
        run: Some(ReadinessRun {
            id: run_id.clone(),
            machine_key: key.clone(),
            reporter_id: who.id.clone(),
            trigger_kind: o.trigger.clone(),
            complete: scope.complete,
            started_at: if scope.started_ms > 0 {
                scope.started_ms
            } else {
                now
            },
            finished_at: now_ms(),
            repos: f.repos.len() as i64,
            new_actions: plan.counts.new,
            reopened: plan.counts.reopened,
            resolved: plan.counts.resolved + plan.counts.gone,
            error: String::new(),
        }),
    };
    store.readiness_apply(&apply).await?;

    out.run_id = run_id.clone();
    out.counts = plan.counts.clone();
    out.repos = f.repos.len();
    if !plan.changes.is_empty() {
        audit(core, who, &key, &m.hostname, &run_id, &plan).await;
    }
    core.emit(
        kinds::RUN_FINISHED,
        &key,
        &json!({
            "runId": run_id,
            "machineKey": key,
            "hostname": m.hostname,
            "reporter": who.id,
            "trigger": o.trigger,
            "new": plan.counts.new,
            "reopened": plan.counts.reopened,
            "resolved": plan.counts.resolved,
            "gone": plan.counts.gone,
            "ruleOff": plan.counts.rule_off,
            "open": plan.counts.open,
            "repos": out.repos,
        }),
    )
    .await?;
    Ok(out)
}

/// One chained ledger entry per run listing every action state change.
async fn audit(
    core: &Core,
    who: &Reporter,
    key: &str,
    hostname: &str,
    run_id: &str,
    plan: &reconcile::Plan,
) {
    let c = &plan.counts;
    let origin = if who.local || who.id.starts_with("db:") {
        "factory".to_string()
    } else {
        format!("host:{}", who.id)
    };
    let draft = kls_store::audit::LedgerDraft {
        kind: "readiness.run".into(),
        actor: format!("readiness:{}", who.id),
        actor_kind: "rule".into(),
        msg: format!(
            "readiness {hostname}: {} new, {} reopened, {} resolved, {} gone, {} with their rule off",
            c.new, c.reopened, c.resolved, c.gone, c.rule_off
        ),
        subject: json!({ "machineKey": key, "hostname": hostname, "runId": run_id }),
        payload: json!({
            "reporter": { "id": who.id, "kind": who.kind },
            "changes": plan.changes.iter().map(|(fp, ch)| json!({ "fingerprint": fp, "change": ch })).collect::<Vec<_>>(),
        }),
        origin,
        node_id: if who.local {
            String::new()
        } else {
            who.id.clone()
        },
        ref_key: Some(format!("readiness.run:{run_id}")),
        ..Default::default()
    };
    if let Err(e) = core.audit_record(draft).await {
        tracing::warn!("readiness audit: {e:#}");
    }
}

/// The Vulnesis products on the machine, from the newest inventory a belai
/// host among its reporters sent. Empty without one.
async fn products(core: &Core, reporters: &[&str]) -> Vec<Product> {
    let mut newest: Option<(i64, kls_core::hosts::Inventory)> = None;
    for id in reporters {
        if let Ok(Some((at, inv))) = kls_core::hosts::inventory(core, id).await
            && newest.as_ref().is_none_or(|(n, _)| at > *n)
        {
            newest = Some((at, inv));
        }
    }
    newest
        .map(|(_, inv)| inv.products.iter().map(Product::from).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roots() {
        let roots = vec!["~".to_string(), "/srv/git/".to_string()];
        assert!(under_roots("~/src/a", &roots));
        assert!(under_roots("/srv/git/x", &roots));
        assert!(!under_roots("/srv/gitx/y", &roots));
        assert!(!under_roots("/opt/a", &["~".into()]));
    }

    #[test]
    fn priorities() {
        assert!(priority("keleustes-main") > priority("keleustes-satellite"));
        assert!(priority("keleustes-satellite") > priority("broker"));
        assert!(priority("broker") > priority("belai"));
        assert!(priority("belai") > priority("codex"));
    }
}
