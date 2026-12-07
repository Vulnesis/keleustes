//! `keleustes readiness …`: scan this machine, list and check the actions
//! readiness raised, run their fixes, and show what each machine has.

use anyhow::Result;
use clap::Subcommand;
use kls_core::Core;
use kls_readiness::{Checked, facts::Repo};
use kls_store::readiness::ReadinessActionQuery;
use serde_json::{Value, json};

use crate::ax::{AxError, Code, Ctx, Done};

#[derive(Subcommand)]
pub enum ReadinessCmd {
    /// Scan this machine now: repositories, CI tools, forge sign-in,
    /// identity and signing. With --all, every reporting machine is asked
    /// to scan too.
    Scan {
        #[arg(long)]
        all: bool,
    },
    /// Actions, open first (most severe first).
    List {
        /// open, done, dismissed, archived, or all.
        #[arg(long, default_value = "open")]
        state: String,
        /// A machine key (default: every machine).
        #[arg(long)]
        machine: Option<String>,
        /// A home-relative repository path ("~/src/app").
        #[arg(long)]
        repo: Option<String>,
    },
    /// One action with its details and remedies.
    Show { id: String },
    /// Mark an action done. It is checked first: if the gap is still there
    /// the action stays open, its details are refreshed, and this exits
    /// non-zero with the problems.
    Done { id: String },
    /// Dismiss an action (it stays dismissed while the gap persists).
    Dismiss {
        id: String,
        /// Bring a dismissed action back.
        #[arg(long)]
        undo: bool,
    },
    /// Run remedy N (from `show`) of an action on this machine, then check it.
    Fix { id: String, remedy: usize },
    /// Repositories a machine has: branch, HEAD, remotes, open pull
    /// requests and issues.
    Repos {
        #[arg(long)]
        machine: Option<String>,
    },
    /// Every machine that reports, with its owner and open actions.
    Hosts,
}

impl ReadinessCmd {
    pub fn mutating(&self) -> bool {
        matches!(
            self,
            ReadinessCmd::Scan { .. }
                | ReadinessCmd::Done { .. }
                | ReadinessCmd::Dismiss { .. }
                | ReadinessCmd::Fix { .. }
        )
    }
}

/// One line of what a repository is built with, for `readiness repos`.
fn context_line(c: &kls_readiness::context::RepoContext) -> String {
    let list = |v: Vec<&str>| {
        if v.is_empty() {
            "-".to_string()
        } else {
            v.join(",")
        }
    };
    let langs: Vec<&str> = c
        .languages
        .iter()
        .take(3)
        .map(|l| l.name.as_str())
        .collect();
    let tests: Vec<&str> = c.test_suites.iter().map(|s| s.name.as_str()).collect();
    let scanners: Vec<&str> = {
        let mut v: Vec<&str> = c.scanners.iter().map(|s| s.tool.as_str()).collect();
        v.dedup();
        v
    };
    let mut hooks: Vec<String> = c
        .hooks
        .hooks
        .iter()
        .map(|h| format!("{}({})", h.event, h.source))
        .collect();
    hooks.dedup();
    format!(
        "langs {}  deps {}  iac {}  tests {}  scanners {}  hooks {}  clouds {}",
        list(langs),
        list(c.ecosystems()),
        list(c.iac_kinds()),
        list(tests),
        list(scanners),
        if hooks.is_empty() {
            "-".into()
        } else {
            hooks.join(",")
        },
        list(c.clouds.iter().map(String::as_str).collect()),
    )
}

fn short(s: &str) -> &str {
    &s[..s.len().min(10)]
}

fn action_json(a: &kls_store::readiness::ReadinessAction) -> Value {
    json!({
        "id": a.id,
        "rule": a.rule_id,
        "machineKey": a.machine_key,
        "repo": a.repo_path,
        "subject": a.subject,
        "severity": a.severity,
        "title": a.title,
        "state": a.state,
        "details": serde_json::from_str::<Value>(&a.details_json).unwrap_or_default(),
        "remedies": serde_json::from_str::<Value>(&a.remedies_json).unwrap_or_default(),
        "firstSeenAt": a.first_seen_at,
        "lastSeenAt": a.last_seen_at,
        "lastCheckedAt": a.last_checked_at,
        "checkResult": serde_json::from_str::<Value>(&a.check_result_json).unwrap_or_default(),
        "doneAt": a.done_at,
        "doneBy": a.done_by,
        "reopened": a.reopened,
    })
}

fn print_remedies(ctx: &Ctx, remedies: &Value) {
    for (i, r) in remedies.as_array().into_iter().flatten().enumerate() {
        let label = r["label"].as_str().unwrap_or("");
        match r["kind"].as_str().unwrap_or("") {
            "link" => ctx.out(format!(
                "  [{i}] {label}\n      {}",
                r["url"].as_str().unwrap_or("")
            )),
            "fix" => ctx.out(format!(
                "  [{i}] {label}  (keleustes readiness fix <id> {i})\n      $ {}",
                r["command"].as_str().unwrap_or("")
            )),
            _ => ctx.out(format!(
                "  [{i}] {label}\n      $ {}",
                r["command"].as_str().unwrap_or("")
            )),
        }
    }
}

pub async fn run(core: &Core, cmd: &ReadinessCmd, ctx: &Ctx) -> Result<Done> {
    kls_readiness::init(kls_readiness::StartOpts {
        headless: true,
        version: env!("CARGO_PKG_VERSION").into(),
    });
    match cmd {
        ReadinessCmd::Scan { all } => {
            if *all {
                kls_readiness::request_rescan(core, "*", &[], false, "owner").await?;
            }
            let r = kls_readiness::scan_local(core, "owner", None).await?;
            ctx.out(format!(
                "{} repositories; {} new, {} reopened, {} resolved, {} gone, {} with their rule off; {} open",
                r.repos,
                r.counts.new,
                r.counts.reopened,
                r.counts.resolved,
                r.counts.gone,
                r.counts.rule_off,
                r.counts.open
            ));
            if !r.owner {
                ctx.out("another reporter owns this machine; its report is used");
            }
            let mut d = Done::data(serde_json::to_value(&r)?);
            if r.counts.open > 0 {
                d.next.push("keleustes readiness list".into());
            }
            Ok(d)
        }
        ReadinessCmd::List {
            state,
            machine,
            repo,
        } => {
            let states = match state.as_str() {
                "all" => vec![
                    "open".into(),
                    "done".into(),
                    "dismissed".into(),
                    "archived".into(),
                ],
                s => vec![s.to_string()],
            };
            let list = kls_readiness::actions(
                core,
                &ReadinessActionQuery {
                    states,
                    machine_key: machine.clone(),
                    repo_path: repo.clone(),
                    limit: 1000,
                },
            )
            .await?;
            let hosts: std::collections::HashMap<String, String> = core
                .store()
                .readiness_hosts()
                .await?
                .into_iter()
                .map(|h| (h.machine_key, h.hostname))
                .collect();
            for a in &list {
                let host = hosts.get(&a.machine_key).map(String::as_str).unwrap_or("?");
                let at = if a.repo_path.is_empty() {
                    host.to_string()
                } else {
                    format!("{host}:{}", a.repo_path)
                };
                ctx.out(format!(
                    "{}  {:<6} {:<9} {:<24} {}  [{at}]",
                    a.id, a.severity, a.state, a.rule_id, a.title
                ));
            }
            if list.is_empty() {
                ctx.out(format!("no {state} actions"));
            }
            Ok(Done::data(
                json!({ "actions": list.iter().map(action_json).collect::<Vec<_>>() }),
            ))
        }
        ReadinessCmd::Show { id } => {
            let a = core.store().readiness_action(id).await?.ok_or_else(|| {
                let mut e = AxError::new(Code::NotFound, format!("no readiness action {id}"));
                e.remediation =
                    Some("Check the id with `keleustes readiness list --state all`.".into());
                anyhow::Error::from(e)
            })?;
            let j = action_json(&a);
            ctx.out(format!(
                "{}  [{} · {} · {}]",
                a.title, a.severity, a.state, a.rule_id
            ));
            if !a.repo_path.is_empty() {
                ctx.out(format!("repository: {}", a.repo_path));
            }
            ctx.out(format!(
                "details: {}",
                serde_json::to_string_pretty(&j["details"])?
            ));
            ctx.out("remedies:");
            print_remedies(ctx, &j["remedies"]);
            Ok(Done::data(j))
        }
        ReadinessCmd::Done { id } => match kls_readiness::complete(core, id, "cli").await? {
            Checked::Done { action } => {
                ctx.out(format!("done: {}", action.title));
                Ok(Done::data(action_json(&action)))
            }
            Checked::Blocked { action, problems } => {
                ctx.out(format!("still open: {}", action.title));
                for p in &problems {
                    ctx.out(format!("  - {p}"));
                }
                print_remedies(ctx, &action_json(&action)["remedies"]);
                let mut e = AxError::new(
                    Code::InvalidState,
                    format!("check failed: {}", problems.join("; ")),
                )
                .next(vec![format!("keleustes readiness show {id}")]);
                e.remediation = Some(format!(
                    "The gap is still there, so the action stays open. Apply a remedy from `keleustes readiness show {id}` (or `keleustes readiness fix {id} <n>`), then mark it done again."
                ));
                Err(e.into())
            }
        },
        ReadinessCmd::Dismiss { id, undo } => {
            let a = kls_readiness::set_dismissed(core, id, !undo, "cli").await?;
            ctx.out(format!("{}: {}", a.state, a.title));
            Ok(Done::data(action_json(&a)))
        }
        ReadinessCmd::Fix { id, remedy } => {
            let f = kls_readiness::fix::run_fix(core, id, *remedy, "cli").await?;
            if !f.output.is_empty() {
                ctx.out(&f.output);
            }
            match &f.checked {
                Checked::Done { action } => ctx.out(format!("fixed and done: {}", action.title)),
                Checked::Blocked { action, problems } => {
                    ctx.out(format!("ran the fix; still open: {}", action.title));
                    for p in problems {
                        ctx.out(format!("  - {p}"));
                    }
                }
            }
            Ok(Done::data(serde_json::to_value(&f)?))
        }
        ReadinessCmd::Repos { machine } => {
            let key = match machine {
                Some(m) => m.clone(),
                None => kls_readiness::machine_key().await,
            };
            let rows = core.store().readiness_repos(&key, false).await?;
            let mut out = Vec::new();
            for row in &rows {
                let r: Repo = kls_readiness::ingest::repo_from_row(row);
                let head = if r.detached {
                    format!("(detached {})", short(&r.head))
                } else {
                    format!("{} {}", r.branch, short(&r.head))
                };
                ctx.out(format!(
                    "{}  {}{}",
                    r.path,
                    head,
                    if r.dirty { " *" } else { "" }
                ));
                for m in &r.remotes {
                    let n = |v: &Option<Vec<kls_readiness::facts::Item>>| {
                        v.as_ref().map_or("?".to_string(), |v| v.len().to_string())
                    };
                    ctx.out(format!(
                        "    {} {}  PRs {}  issues {}",
                        m.name,
                        m.url,
                        n(&m.pulls),
                        n(&m.issues)
                    ));
                }
                if r.context.known {
                    ctx.out(format!("    {}", context_line(&r.context)));
                }
                out.push(serde_json::to_value(&r)?);
            }
            if rows.is_empty() {
                ctx.out(
                    "no repositories recorded for this machine; run `keleustes readiness scan`",
                );
            }
            Ok(Done::data(json!({ "machineKey": key, "repos": out })))
        }
        ReadinessCmd::Hosts => {
            let hosts = core.store().readiness_hosts().await?;
            let open = kls_readiness::actions(
                core,
                &ReadinessActionQuery {
                    states: vec!["open".into()],
                    limit: 100_000,
                    ..Default::default()
                },
            )
            .await?;
            let me = kls_readiness::machine_key().await;
            let mut out = Vec::new();
            for h in &hosts {
                let n = open
                    .iter()
                    .filter(|a| a.machine_key == h.machine_key)
                    .count();
                ctx.out(format!(
                    "{}  {:<20} {:<8} {:<6} owner {:<28} open {n}{}",
                    short(&h.machine_key),
                    h.hostname,
                    h.os,
                    h.state,
                    h.owner_reporter,
                    if h.machine_key == me {
                        "  (this machine)"
                    } else {
                        ""
                    }
                ));
                out.push(json!({ "host": h, "open": n, "thisMachine": h.machine_key == me }));
            }
            Ok(Done::data(json!({ "hosts": out })))
        }
    }
}
