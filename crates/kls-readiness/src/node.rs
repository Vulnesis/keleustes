//! A Fleet node's readiness: which scanned machine the node runs on, and
//! each of its repositories as the host view's Repos tab shows them
//! (upstream forge, signing key, whether signing is enforced, open actions).

use crate::facts::{GitConfig, Remote, Repo};
use crate::ingest::repo_from_row;
use anyhow::Result;
use kls_core::Core;
use kls_store::Node;
use kls_store::readiness::{ReadinessAction, ReadinessActionQuery, ReadinessHost, ReadinessRun};

/// One node's machine, as the last readiness scans left it.
#[derive(Clone, Debug, Default)]
pub struct NodeReadiness {
    pub machine_key: String,
    /// The machine is this Keleustes's own (it can scan it now).
    pub local: bool,
    pub host: ReadinessHost,
    pub repos: Vec<RepoReadiness>,
    /// Open actions for the machine itself (no repository).
    pub machine_actions: Vec<ReadinessAction>,
    pub last_run: Option<ReadinessRun>,
}

/// One scanned repository.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RepoReadiness {
    pub path: String,
    pub branch: String,
    pub dirty: bool,
    /// The upstream remote: "origin", else the first.
    pub upstream: Option<Remote>,
    /// "SSH ed25519", "GPG 1A2B3C4D", or "" when none is set.
    pub signing_key: String,
    /// commit.gpgsign and tag.gpgsign, each with where it is set.
    pub commit_signing: Enforced,
    pub tag_signing: Enforced,
    /// Open actions on this repository, most severe first.
    pub actions: Vec<ReadinessAction>,
}

/// Whether git signs by config, and in which scope.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Enforced {
    #[default]
    Off,
    /// Set in the user's global config.
    Global,
    /// Set in the repository (or a scope only it sees).
    Repo,
}

impl Enforced {
    fn of(repo: bool, global: bool) -> Self {
        match (repo, global) {
            (false, _) => Enforced::Off,
            (true, true) => Enforced::Global,
            (true, false) => Enforced::Repo,
        }
    }

    pub fn on(self) -> bool {
        self != Enforced::Off
    }

    pub fn word(self) -> &'static str {
        match self {
            Enforced::Off => "off",
            Enforced::Global => "global",
            Enforced::Repo => "repo",
        }
    }
}

/// The node's machine: the one a reporter with the node's id reports, else
/// the only scanned machine with the node's hostname.
pub fn machine_of(
    node: &Node,
    hosts: &[ReadinessHost],
    reporters: &[(String, String)],
) -> Option<String> {
    if let Some((key, _)) = reporters.iter().find(|(_, r)| *r == node.id) {
        return Some(key.clone());
    }
    let name = node.host.hostname.trim();
    if name.is_empty() {
        return None;
    }
    let mut same = hosts
        .iter()
        .filter(|h| h.hostname.eq_ignore_ascii_case(name) && h.state != "archived");
    match (same.next(), same.next()) {
        (Some(h), None) => Some(h.machine_key.clone()),
        _ => None,
    }
}

/// The node's readiness, or None when no scan covers its machine.
pub async fn of_node(core: &Core, node: &Node) -> Result<Option<NodeReadiness>> {
    let store = core.store();
    let hosts = store.readiness_hosts().await?;
    let mut reporters = Vec::new();
    for h in &hosts {
        for r in store.readiness_reporters(&h.machine_key).await? {
            reporters.push((r.machine_key, r.reporter_id));
        }
    }
    let Some(key) = machine_of(node, &hosts, &reporters) else {
        return Ok(None);
    };
    let Some(host) = hosts.into_iter().find(|h| h.machine_key == key) else {
        return Ok(None);
    };
    let global: GitConfig = serde_json::from_str(&host.git_global_json).unwrap_or_default();
    let mut actions = store
        .readiness_actions(&ReadinessActionQuery {
            states: vec!["open".into()],
            machine_key: Some(key.clone()),
            limit: 5000,
            ..Default::default()
        })
        .await?;
    actions.sort_by_key(|a| severity_rank(&a.severity));
    let repos = store
        .readiness_repos(&key, false)
        .await?
        .iter()
        .map(|row| {
            let r = repo_from_row(row);
            let mine = actions
                .iter()
                .filter(|a| a.repo_path == r.path)
                .cloned()
                .collect();
            summarise(&r, &global, mine)
        })
        .collect();
    let last_run = store
        .readiness_runs(200)
        .await?
        .into_iter()
        .find(|r| r.machine_key == key);
    Ok(Some(NodeReadiness {
        local: key == crate::machine_key().await,
        machine_key: key,
        host,
        repos,
        machine_actions: actions
            .into_iter()
            .filter(|a| a.repo_path.is_empty())
            .collect(),
        last_run,
    }))
}

fn severity_rank(s: &str) -> u8 {
    match s {
        "critical" => 0,
        "high" => 1,
        "medium" => 2,
        "low" => 3,
        _ => 4,
    }
}

/// A repository's row. `global` is the user's global git config, so a
/// setting the repository only inherits reads as global.
pub fn summarise(r: &Repo, global: &GitConfig, actions: Vec<ReadinessAction>) -> RepoReadiness {
    let upstream = r
        .remotes
        .iter()
        .find(|m| m.name == "origin")
        .or(r.remotes.first())
        .cloned();
    RepoReadiness {
        path: r.path.clone(),
        branch: r.branch.clone(),
        dirty: r.dirty,
        upstream,
        signing_key: signing_key(&r.git),
        commit_signing: Enforced::of(r.git.commit_gpgsign, global.commit_gpgsign),
        tag_signing: Enforced::of(r.git.tag_gpgsign, global.tag_gpgsign),
        actions,
    }
}

/// The signing key in a few words: its format and a short id.
pub fn signing_key(g: &GitConfig) -> String {
    let k = g.signing_key.trim();
    if k.is_empty() {
        return String::new();
    }
    match g.format() {
        "ssh" => {
            // "key::ssh-ed25519 AAAA…" or a path to the key.
            let body = k.strip_prefix("key::").unwrap_or(k);
            let algo = body
                .split_whitespace()
                .next()
                .filter(|t| t.starts_with("ssh-") || t.starts_with("ecdsa-"))
                .map(|t| t.trim_start_matches("ssh-").to_string());
            match algo {
                Some(a) => format!("SSH {a}"),
                None => {
                    let file = body.rsplit(['/', '\\']).next().unwrap_or(body);
                    format!("SSH {file}")
                }
            }
        }
        "x509" => format!("X.509 {}", tail(k, 8)),
        _ => format!("GPG {}", tail(k, 8)),
    }
}

fn tail(s: &str, n: usize) -> &str {
    let start = s.len().saturating_sub(n);
    s.get(start..).unwrap_or(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, hostname: &str) -> Node {
        Node {
            id: id.into(),
            name: id.into(),
            host: kls_store::HostInfo {
                hostname: hostname.into(),
                ..Default::default()
            },
            cert_serial: String::new(),
            created_at: 0,
            last_seen_at: None,
            revoked_at: None,
            revoked_reason: None,
            node_seq: 0,
            server_acked: 0,
            kind: "node".into(),
        }
    }

    fn host(key: &str, hostname: &str) -> ReadinessHost {
        ReadinessHost {
            machine_key: key.into(),
            hostname: hostname.into(),
            state: "live".into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_node_finds_its_machine_by_reporter_then_hostname() {
        let hosts = [host("m1", "dakwara"), host("m2", "other")];
        let reporters = [("m2".to_string(), "n1".to_string())];
        assert_eq!(
            machine_of(&node("n1", "dakwara"), &hosts, &reporters).as_deref(),
            Some("m2")
        );
        assert_eq!(
            machine_of(&node("n2", "DAKWARA"), &hosts, &reporters).as_deref(),
            Some("m1")
        );
        assert_eq!(machine_of(&node("n3", "nowhere"), &hosts, &reporters), None);
        // Two machines with one name: no guess.
        let twins = [host("a", "box"), host("b", "box")];
        assert_eq!(machine_of(&node("n4", "box"), &twins, &[]), None);
    }

    #[test]
    fn a_repo_says_its_upstream_key_and_where_signing_is_set() {
        let git = GitConfig {
            commit_gpgsign: true,
            tag_gpgsign: true,
            gpg_format: "ssh".into(),
            signing_key: "key::ssh-ed25519 AAAAC3Nza me@host".into(),
            ..Default::default()
        };
        let global = GitConfig {
            commit_gpgsign: true,
            ..Default::default()
        };
        let r = Repo {
            path: "/w/api".into(),
            remotes: vec![
                Remote {
                    name: "fork".into(),
                    ..Default::default()
                },
                Remote {
                    name: "origin".into(),
                    forge: "github".into(),
                    ..Default::default()
                },
            ],
            git,
            ..Default::default()
        };
        let s = summarise(&r, &global, vec![]);
        assert_eq!(s.upstream.map(|u| u.name).as_deref(), Some("origin"));
        assert_eq!(s.signing_key, "SSH ed25519");
        assert_eq!(s.commit_signing, Enforced::Global);
        assert_eq!(s.tag_signing, Enforced::Repo);
        let path = GitConfig {
            gpg_format: "ssh".into(),
            signing_key: "/home/me/.ssh/id_ed25519.pub".into(),
            ..Default::default()
        };
        assert_eq!(signing_key(&path), "SSH id_ed25519.pub");
        let gpg = GitConfig {
            signing_key: "0123456789ABCDEF".into(),
            ..Default::default()
        };
        assert_eq!(signing_key(&gpg), "GPG 89ABCDEF");
        assert_eq!(signing_key(&GitConfig::default()), "");
    }
}
