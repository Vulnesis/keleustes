//! `kls-scan`: what one machine offers the factory, as a
//! [`pb::ReadinessReport`].
//!
//! It walks the scan roots for git repositories and reads each with `git`
//! (HEAD, branches, remotes, identity and signing config, recent commit
//! signatures, CI tokens, and what it is built with: see [`context`]),
//! lists signing keys, probes the catalogue of CI tools, reads the
//! machine's firewall and cloud wiring and asks the forge CLIs whether
//! they are signed in. It decides
//! nothing: the readiness rules in Keleustes turn reports into actions.
//!
//! Every Keleustes-family process links this crate (the app, a headless or
//! satellite Keleustes, kls-broker), so it depends on nothing but the
//! protocol types.

pub mod catalog;
pub mod ci;
pub mod context;
pub mod exec;
pub mod fix;
pub mod git;
pub mod harness;
pub mod hookfix;
pub mod keys;
pub mod machine;
pub mod probe;
pub mod reporter;
pub mod walk;
pub mod which;

pub use kls_proto::v1 as pb;
pub use which::which;

use prost::Message;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::time::Duration;

/// Repositories read at once.
const PARALLEL_REPOS: usize = 8;

#[derive(Clone, Debug)]
pub struct Options {
    /// Directories to walk ("~" and "~/..." expand to the home directory).
    pub roots: Vec<String>,
    pub excludes: Vec<String>,
    pub max_depth: usize,
    /// Wall-clock budget for the walk.
    pub budget: Duration,
    /// Recent commits listed per repository.
    pub commit_window: usize,
    /// "keleustes-main", "keleustes-satellite", "broker", ...
    pub reporter: String,
    pub reporter_version: String,
    pub generation: u64,
    /// Rescan only these repositories (home-relative or absolute paths);
    /// the report is then partial.
    pub only_repos: Vec<String>,
    /// Skip the walk and read no repositories: machine facts only (tools,
    /// forge CLIs, keys, global config). The report is partial.
    pub machine_only: bool,
    /// (forge, host) pairs whose CLI sign-in to probe besides the ones the
    /// scanned repositories use (a partial scan passes the machine's known
    /// hosts, so their state stays current).
    pub forge_hosts: Vec<(String, String)>,
    /// Programs to look for besides the catalogue ("name|program"); found
    /// on PATH or not, never run.
    pub tools: Vec<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            roots: vec!["~".into()],
            excludes: Vec::new(),
            max_depth: 6,
            budget: Duration::from_secs(30),
            commit_window: 20,
            reporter: "keleustes-main".into(),
            reporter_version: String::new(),
            generation: 0,
            only_repos: Vec::new(),
            machine_only: false,
            forge_hosts: Vec::new(),
            tools: Vec::new(),
        }
    }
}

/// Scans this machine.
pub async fn scan(o: &Options) -> pb::ReadinessReport {
    let started_ms = now_ms();
    let roots: Vec<PathBuf> = o.roots.iter().map(|r| machine::expand(r)).collect();
    let mut notes = Vec::new();

    // Which directories to read.
    let (mut dirs, mut complete) = if o.machine_only {
        (Vec::new(), false)
    } else if o.only_repos.is_empty() {
        let wo = walk::WalkOpts {
            roots: roots.clone(),
            excludes: o.excludes.clone(),
            max_depth: o.max_depth,
            budget: o.budget,
        };
        let walked = tokio::task::spawn_blocking(move || walk::walk(&wo))
            .await
            .unwrap_or_default();
        notes.extend(walked.notes);
        (walked.repos, walked.complete)
    } else {
        let dirs = o
            .only_repos
            .iter()
            .map(|r| machine::expand(r))
            .filter(|p| walk::is_repo(p))
            .collect();
        (dirs, false)
    };

    let git = git::program();
    let mut repos = Vec::new();
    let mut git_global = None;
    if let Some(git) = &git {
        // Linked worktrees outside the walked trees.
        if o.only_repos.is_empty() && !o.machine_only {
            let mut extra = Vec::new();
            for d in &dirs {
                for w in git::worktrees(git, d).await {
                    if !dirs.contains(&w) && !extra.contains(&w) {
                        extra.push(w);
                    }
                }
            }
            dirs.extend(extra);
            dirs.sort();
        }
        for chunk in dirs.chunks(PARALLEL_REPOS) {
            let futs: Vec<_> = chunk
                .iter()
                .map(|d| git::read_repo(git, d, o.commit_window))
                .collect();
            repos.extend(futures::future::join_all(futs).await);
        }
        git::resolve_ssh_aliases(&mut repos).await;
        git_global = Some(git::global_config(git).await);
    } else if !dirs.is_empty() {
        notes.push("git not installed".into());
        complete = false;
    }

    // Forge hosts the repositories use.
    let mut hosts: Vec<(String, String)> = repos
        .iter()
        .flat_map(|r| r.remotes.iter())
        .filter(|r| {
            !r.forge.is_empty() && !r.host.is_empty() && !r.owner.is_empty() && !r.repo.is_empty()
        })
        .map(|r| (r.forge.clone(), r.host.clone()))
        .chain(o.forge_hosts.iter().cloned())
        .collect();
    hosts.sort();
    hosts.dedup();

    let (mut tools, forge_clis) = tokio::join!(probe::tools(), probe::forge_clis(&hosts));
    let looked_for = probe::extra(&o.tools);
    tools.extend(probe::present(&looked_for));
    tools.sort_by(|a, b| a.name.cmp(&b.name));

    let mut keys = machine::home()
        .map(|h| keys::ssh_keys(&h.join(".ssh")))
        .unwrap_or_default();
    if let Some(gpg) = which("gpg").or_else(|| which("gpg2")) {
        keys.extend(keys::gpg_keys(&gpg).await);
    }
    if which("gitsign").is_some() {
        keys.push(pb::ReadinessKey {
            kind: "gitsign".into(),
            ..Default::default()
        });
    }

    let mut report = pb::ReadinessReport {
        machine: Some(pb::ReadinessMachine {
            key: machine::key().await,
            hostname: machine::hostname(),
            os: machine::os().into(),
            arch: std::env::consts::ARCH.into(),
            reporter: o.reporter.clone(),
            reporter_version: o.reporter_version.clone(),
        }),
        scope: None,
        repos,
        tools,
        forge_clis,
        keys,
        git_global,
        machine_context: machine::home().map(|h| context::machine::read(&h)),
    };
    report.scope = Some(pb::ReadinessScope {
        roots: roots.iter().map(|r| machine::home_rel(r)).collect(),
        complete,
        started_ms,
        finished_ms: now_ms(),
        generation: o.generation,
        digest: digest(&report),
        notes,
        only_repos: o.only_repos.clone(),
        looked_for,
        ..Default::default()
    });
    report
}

/// sha256 of everything but the scope, hex: equal facts give equal
/// digests (prost encodes fields in tag order).
pub fn digest(r: &pb::ReadinessReport) -> String {
    let mut c = r.clone();
    c.scope = None;
    hex::encode(Sha256::digest(c.encode_to_vec()))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_ignores_scope() {
        let mut a = pb::ReadinessReport::default();
        a.tools.push(pb::ReadinessTool {
            name: "git".into(),
            ..Default::default()
        });
        let d1 = digest(&a);
        a.scope = Some(pb::ReadinessScope {
            generation: 9,
            ..Default::default()
        });
        assert_eq!(d1, digest(&a));
        a.tools[0].version = "2".into();
        assert_ne!(d1, digest(&a));
    }
}
