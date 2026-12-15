//! Reports from other machines (`Host.Readiness`): kls-broker, a satellite
//! Keleustes, belai when asked. The node server authenticates the caller;
//! this turns its report or heartbeat into an ingest and answers with what
//! the reporter should do next.

use anyhow::{Result, bail};
use kls_core::Core;
use kls_scan::pb;
use kls_store::readiness::ReadinessRequest;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use crate::ingest::{self, IngestOpts, Reporter};
use crate::settings;

/// Seconds between heartbeats a reporter sends.
pub const HEARTBEAT_S: u32 = 20;
/// Largest report taken in.
pub const MAX_REPOS: usize = 5000;

/// The reporter kind for a node certificate's kind.
pub fn reporter_kind(node_kind: &str) -> &'static str {
    match node_kind {
        "broker" => "broker",
        "keleustes" => "keleustes-satellite",
        "node" => "belai",
        _ => "other",
    }
}

/// A rescan request as stored: `{repos, machineOnly}` in `repos_json`.
pub fn request_scope(r: &ReadinessRequest) -> (Vec<String>, bool) {
    let v: Value = serde_json::from_str(&r.repos_json).unwrap_or_default();
    // Older rows held a bare array.
    let repos = v
        .get("repos")
        .unwrap_or(&v)
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    (repos, v["machineOnly"].as_bool().unwrap_or(false))
}

pub fn request_json(repos: &[String], machine_only: bool) -> String {
    request_json_fix(repos, machine_only, None)
}

/// [`request_json`] with a fix to run first (`{"fix", "args"}`).
pub fn request_json_fix(repos: &[String], machine_only: bool, fix: Option<Value>) -> String {
    let mut v = json!({ "repos": repos, "machineOnly": machine_only });
    if let Some(f) = fix {
        v["fix"] = f;
    }
    v.to_string()
}

/// A request's fix: (name, args JSON).
pub fn request_fix(r: &ReadinessRequest) -> Option<(String, String)> {
    let v: Value = serde_json::from_str(&r.repos_json).ok()?;
    let f = v.get("fix")?;
    Some((f["fix"].as_str()?.to_string(), f["args"].to_string()))
}

/// Main's scan settings for a machine, as sent to its reporter.
pub async fn config_for(core: &Core, machine_key: &str) -> pb::ReadinessConfig {
    let s = settings::load(core).await;
    let mut forge_hosts: Vec<String> = core
        .store()
        .readiness_repos(machine_key, false)
        .await
        .unwrap_or_default()
        .iter()
        .flat_map(|r| ingest::repo_from_row(r).remotes)
        .filter(|m| m.on_forge())
        .map(|m| format!("{}|{}", m.forge, m.host))
        .collect();
    forge_hosts.sort();
    forge_hosts.dedup();
    pb::ReadinessConfig {
        roots: s.roots,
        excludes: s.excludes,
        max_depth: s.max_depth as u32,
        commit_window: s.commit_window as u32,
        budget_s: s.budget.as_secs() as u32,
        forge_hosts,
        tools: kls_scan::catalog::probe_names()
            .into_iter()
            .map(|(n, b)| format!("{n}|{b}"))
            .chain(crate::overrides::in_use().probes())
            .collect(),
    }
}

/// What a reporter was last told to look for besides the catalogue.
#[derive(Default)]
struct Told {
    /// In the last answer, so its next scan looks for these.
    sent: Vec<String>,
    /// The list it was last asked to scan for. Asked once: a reporter from
    /// before the list existed would be asked at every heartbeat.
    asked: Vec<String>,
}

/// By (machine, node). Forgotten at a restart: the next scan is then asked
/// for again.
static TOLD: LazyLock<Mutex<HashMap<(String, String), Told>>> = LazyLock::new(Default::default);

fn told<T>(machine: &str, node: &str, f: impl FnOnce(&mut Told) -> T) -> T {
    let mut all = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    f(all.entry((machine.into(), node.into())).or_default())
}

/// A belai remote worked out here. belai resolves SSH host aliases
/// (`git@github-work:…` with `ssh -G`) and reports the real host: that host
/// is kept for an SSH URL when it is a plain host name, else the URL's.
pub fn node_remote(m: &pb::ReadinessRemote) -> pb::ReadinessRemote {
    let mut out = kls_scan::git::remote(&m.name, &m.url);
    let host = m.host.trim().to_ascii_lowercase();
    let plain = !host.is_empty()
        && host.len() <= 253
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
        && !host.starts_with('-');
    if plain && host != out.host && kls_scan::git::is_ssh(&out.url) {
        out.forge = kls_scan::git::forge_of(&host).into();
        out.host = host;
    }
    out
}

/// Takes in a report or heartbeat from `node_id` (a node of `node_kind`).
pub async fn receive(
    core: &Core,
    report: pb::ReadinessReport,
    node_id: &str,
    node_kind: &str,
) -> Result<pb::ReadinessAck> {
    let Some(machine) = report.machine.clone().filter(|m| !m.key.is_empty()) else {
        bail!("report without a machine key");
    };
    if machine.key.len() > 128 {
        bail!("machine key too long");
    }
    if report.repos.len() > MAX_REPOS {
        bail!("too many repositories in one report");
    }
    let key = machine.key.clone();
    let store = core.store();
    // A reporter without kls-scan (belai): work remotes out here, so every
    // reporter's remotes read the same (credentials stripped, forge known).
    let mut report = report;
    if node_kind == "node" {
        for r in &mut report.repos {
            for m in &mut r.remotes {
                *m = node_remote(m);
            }
        }
        // It looks for what the last answer listed, without saying so.
        if let Some(s) = &mut report.scope {
            s.looked_for = told(&key, node_id, |t| t.sent.clone());
        }
    }
    let config = config_for(core, &key).await;
    let extra = kls_scan::probe::extra(&config.tools);
    let scope = report.scope.clone().unwrap_or_default();
    let who = Reporter {
        id: node_id.to_string(),
        kind: reporter_kind(node_kind).to_string(),
        local: false,
    };
    let s = settings::load(core).await;
    let (owner, generation, want) = if scope.digest_only {
        let b = ingest::heartbeat(core, &report, &who).await?;
        let want = if !b.owner {
            "none"
        } else if b.current && told(&key, node_id, |t| t.asked == extra) {
            "digest"
        } else {
            told(&key, node_id, |t| t.asked = extra.clone());
            "full"
        };
        (b.owner, b.generation, want)
    } else {
        let got = ingest::ingest(
            core,
            &report,
            &who,
            IngestOpts {
                trigger: if scope.only_repos.is_empty() {
                    "node".into()
                } else {
                    "check".into()
                },
                lookups: None,
                lookup_only: (!scope.only_repos.is_empty()).then(|| scope.only_repos.clone()),
            },
        )
        .await?;
        (
            got.owner,
            got.generation,
            if got.owner { "digest" } else { "none" },
        )
    };
    // Requests this report answers (only this machine's), closed once its
    // facts are in so a waiter sees the actions as rescanned.
    for id in &scope.answers {
        let Some(r) = store.readiness_request_by_id(id).await? else {
            continue;
        };
        if r.machine_key != key || matches!(r.state.as_str(), "done" | "failed") {
            continue;
        }
        let (state, result) = match scope.fix_results.iter().find(|f| f.id == *id) {
            Some(f) => (
                if f.ok { "done" } else { "failed" },
                f.output.chars().take(4000).collect::<String>(),
            ),
            None => ("done", String::new()),
        };
        store.readiness_finish_request(id, state, &result).await?;
    }
    // Rescans asked for go to the owner only.
    let rescans = if owner {
        store
            .readiness_take_requests(&key, node_id)
            .await?
            .iter()
            .map(|r| {
                let (repos, machine_only) = request_scope(r);
                let (fix, fix_args_json) = request_fix(r).unwrap_or_default();
                pb::ReadinessRescan {
                    id: r.id.clone(),
                    repos,
                    machine_only,
                    fix,
                    fix_args_json,
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    told(&key, node_id, |t| t.sent = extra);
    Ok(pb::ReadinessAck {
        accepted_generation: generation,
        owner,
        want: want.into(),
        interval_s: s.interval.as_secs() as u32,
        heartbeat_s: HEARTBEAT_S,
        config: Some(config),
        rescans,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rm(url: &str, host: &str) -> pb::ReadinessRemote {
        pb::ReadinessRemote {
            name: "origin".into(),
            url: url.into(),
            host: host.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_resolved_ssh_alias_keeps_its_real_host() {
        let m = node_remote(&rm("git@github-work:acme/api.git", "GitHub.com"));
        assert_eq!(
            (
                m.host.as_str(),
                m.forge.as_str(),
                m.owner.as_str(),
                m.repo.as_str()
            ),
            ("github.com", "github", "acme", "api")
        );
        // Without belai's answer the alias stays unknown.
        let m = node_remote(&rm("git@github-work:acme/api.git", ""));
        assert_eq!((m.host.as_str(), m.forge.as_str()), ("github-work", ""));
        // An https URL names its host itself, and junk is ignored.
        let m = node_remote(&rm("https://gitlab.com/acme/ops.git", "github.com"));
        assert_eq!(m.host, "gitlab.com");
        let m = node_remote(&rm("git@github-work:acme/api.git", "-oProxy x"));
        assert_eq!(m.host, "github-work");
    }
}
