//! The Repos screen's index: every forge repository Keleustes knows, every
//! clone found on a machine, and how each clone links to a forge repository.
//!
//! Clones come from the readiness scan of each machine (`readiness_repos`)
//! merged by path with the repositories belai offers in its host inventory.
//! A clone links through its forge remote: the remote's host picks the forge
//! connection, and the connection's key for `owner/name`
//! ([`Connection::repo_key`]) names the repository in `gh_repos`.
//!
//! Only a forge repository can be managed. A clone shows its forge
//! repository's switch when it is [`Link::Connected`]; any other clone has
//! none (docs/forges.md, "Clones and forges").

use crate::facts::{Remote, Repo};
use crate::ingest::repo_from_row;
use anyhow::Result;
use kls_core::Core;
use kls_core::hosts::HostRepo;
use kls_forge::Connection;
use kls_store::github::GhRepo;
use std::collections::{BTreeMap, HashMap};

/// How a clone relates to the forges Keleustes is connected to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    /// Its remote is a repository in the list; `managed` is that
    /// repository's switch.
    Connected { repo_key: String, managed: bool },
    /// The forge is connected but the repository is not one of yours (an
    /// upstream project, or one no synced org holds).
    Upstream { repo_key: String },
    /// The remote is on a forge host Keleustes has no connection for.
    ForgeNotConnected { forge: String, host: String },
    /// No remote, or none on a forge.
    NoRemote,
}

impl Link {
    /// The linked repository's key, when connected.
    pub fn repo_key(&self) -> Option<&str> {
        match self {
            Link::Connected { repo_key, .. } => Some(repo_key),
            _ => None,
        }
    }

    pub fn managed(&self) -> bool {
        matches!(self, Link::Connected { managed: true, .. })
    }
}

/// "GitHub", "GitLab", … for a scanned forge word, else the host.
pub fn forge_label<'a>(forge: &str, host: &'a str) -> std::borrow::Cow<'a, str> {
    match forge {
        "github" => "GitHub".into(),
        "gitlab" => "GitLab".into(),
        "bitbucket" => "Bitbucket".into(),
        "codeberg" => "Codeberg".into(),
        "gitea" => "Gitea".into(),
        "forgejo" => "Forgejo".into(),
        _ if host.is_empty() => "the forge".into(),
        _ => host.into(),
    }
}

/// One machine the screen lists.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Machine {
    /// The readiness machine key, or `node:<id>` for a node no scan covers.
    pub key: String,
    pub name: String,
    pub node_id: Option<String>,
    /// This Keleustes's own machine.
    pub local: bool,
    /// Whether its node is connected; `None` without a node.
    pub online: Option<bool>,
    pub os: String,
    pub belai_version: String,
    /// Last readiness report (Unix ms; 0 never).
    pub last_scan_at: i64,
    /// The folders the scan walks ("~/GitHub").
    pub roots: Vec<String>,
}

/// One clone on one machine.
#[derive(Clone, Debug, PartialEq)]
pub struct CloneRow {
    pub machine: String,
    /// Home-relative ("~/GitHub/acme/api").
    pub path: String,
    pub branch: String,
    pub dirty: bool,
    pub remote_url: String,
    pub remote_host: String,
    /// The forge's `owner/name` of the remote ("" without one).
    pub remote_name: String,
    /// The scanner's forge word ("github", "gitlab", … or "").
    pub forge: String,
    pub link: Link,
}

/// What one machine contributes.
#[derive(Clone, Debug, Default)]
pub struct MachineInput {
    pub machine: Machine,
    /// The readiness scan's repositories.
    pub scanned: Vec<Repo>,
    /// belai's inventory repositories.
    pub belai: Vec<HostRepo>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RepoIndex {
    pub machines: Vec<Machine>,
    pub clones: Vec<CloneRow>,
}

/// Hosts that are another name for a forge's own.
fn canonical_host(host: &str) -> String {
    let h = host.trim().to_ascii_lowercase();
    match h.as_str() {
        "ssh.github.com" => "github.com".into(),
        "altssh.gitlab.com" => "gitlab.com".into(),
        _ => h,
    }
}

/// The connection for a remote on `host`. `forge` (the scanner's word)
/// only breaks a tie between two connections on one host.
pub fn connection_for<'a>(
    conns: &'a [Connection],
    forge: &str,
    host: &str,
) -> Option<&'a Connection> {
    use kls_forge::ForgeKind as K;
    let host = canonical_host(host);
    if host.is_empty() {
        return None;
    }
    let on_host: Vec<&Connection> = conns.iter().filter(|c| c.host == host).collect();
    let fits = |c: &&&Connection| match forge {
        "github" => matches!(c.kind, K::Github | K::Ghes),
        "gitlab" => c.kind == K::Gitlab,
        "gitea" | "forgejo" | "codeberg" => matches!(c.kind, K::Gitea | K::Forgejo),
        _ => true,
    };
    on_host.iter().find(fits).or(on_host.first()).copied()
}

/// The connection a repository or org key belongs to: `host/…` keys off
/// github.com, plain `owner/name` (or `acme`) keys on it.
pub fn connection_of_key<'a>(conns: &'a [Connection], key: &str) -> Option<&'a Connection> {
    let first = key.split('/').next().unwrap_or("");
    if key.contains('/') && (first.contains('.') || first.contains(':')) {
        let host = first.to_ascii_lowercase();
        conns.iter().find(|c| !c.is_github_com() && c.host == host)
    } else {
        conns.iter().find(|c| c.is_github_com())
    }
}

/// The remote a clone links through: the forge remote, else "origin", else
/// the first.
fn link_remote(r: &Repo) -> Option<&Remote> {
    r.forge_remote()
        .or_else(|| r.remotes.iter().find(|m| m.name == "origin"))
        .or(r.remotes.first())
}

/// How a remote links. `repos` is keyed by lower-case repository key.
fn link_of(
    conns: &[Connection],
    repos: &HashMap<String, &GhRepo>,
    forge: &str,
    host: &str,
    name: &str,
) -> Link {
    let (Some((owner, repo)), false) = (name.rsplit_once('/'), host.is_empty()) else {
        return Link::NoRemote;
    };
    if owner.is_empty() || repo.is_empty() {
        return Link::NoRemote;
    }
    let Some(c) = connection_for(conns, forge, host) else {
        return Link::ForgeNotConnected {
            forge: forge.to_string(),
            host: canonical_host(host),
        };
    };
    let key = c.repo_key(name);
    match repos.get(&key.to_ascii_lowercase()) {
        Some(r) => Link::Connected {
            repo_key: r.full_name.clone(),
            managed: r.managed,
        },
        None => Link::Upstream { repo_key: key },
    }
}

impl RepoIndex {
    /// Links every machine's clones to `repos` through `conns`.
    pub fn build(conns: &[Connection], repos: &[GhRepo], inputs: Vec<MachineInput>) -> Self {
        let by_key: HashMap<String, &GhRepo> = repos
            .iter()
            .map(|r| (r.full_name.to_ascii_lowercase(), r))
            .collect();
        let mut out = RepoIndex::default();
        for m in inputs {
            // belai's offered repositories and the scanned ones, by path.
            let mut paths: BTreeMap<&str, (Option<&Repo>, Option<&HostRepo>)> = BTreeMap::new();
            for r in &m.scanned {
                paths.entry(r.path.as_str()).or_default().0 = Some(r);
            }
            for b in &m.belai {
                paths.entry(b.path.as_str()).or_default().1 = Some(b);
            }
            for (path, (s, b)) in paths {
                let remote = s.and_then(link_remote);
                let (url, host, name, forge) = match (remote, b) {
                    (Some(m), _) => (
                        m.url.clone(),
                        m.host.clone(),
                        if m.owner.is_empty() || m.repo.is_empty() {
                            String::new()
                        } else {
                            format!("{}/{}", m.owner, m.repo)
                        },
                        m.forge.clone(),
                    ),
                    (None, Some(b)) if !b.remote.is_empty() => (
                        b.remote.clone(),
                        b.forge_host.clone(),
                        if b.owner.is_empty() || b.name.is_empty() {
                            String::new()
                        } else {
                            format!("{}/{}", b.owner, b.name)
                        },
                        kls_scan::git::forge_of(&b.forge_host.to_ascii_lowercase()).to_string(),
                    ),
                    _ => Default::default(),
                };
                let link = if url.is_empty() {
                    Link::NoRemote
                } else {
                    link_of(conns, &by_key, &forge, &host, &name)
                };
                out.clones.push(CloneRow {
                    machine: m.machine.key.clone(),
                    path: path.to_string(),
                    branch: s
                        .map(|s| s.branch.clone())
                        .filter(|b| !b.is_empty())
                        .or_else(|| b.map(|b| b.branch.clone()))
                        .unwrap_or_default(),
                    dirty: s.is_some_and(|s| s.dirty)
                        || b.and_then(|b| b.git.as_ref()).is_some_and(|g| g.dirty),
                    remote_url: url,
                    remote_host: canonical_host(&host),
                    remote_name: name,
                    forge,
                    link,
                });
            }
            out.machines.push(m.machine);
        }
        out
    }

    pub fn machine(&self, key: &str) -> Option<&Machine> {
        self.machines.iter().find(|m| m.key == key)
    }

    /// The clones on one machine.
    pub fn on<'a>(&'a self, machine: &'a str) -> impl Iterator<Item = &'a CloneRow> + 'a {
        self.clones.iter().filter(move |c| c.machine == machine)
    }

    /// The clones linked to one forge repository.
    pub fn clones_of<'a>(&'a self, repo_key: &'a str) -> impl Iterator<Item = &'a CloneRow> + 'a {
        self.clones.iter().filter(move |c| {
            c.link
                .repo_key()
                .is_some_and(|k| k.eq_ignore_ascii_case(repo_key))
        })
    }

    /// Machine names holding a clone of `repo_key`, each once.
    pub fn machines_of<'a>(&'a self, repo_key: &'a str) -> Vec<&'a str> {
        let mut out: Vec<&str> = Vec::new();
        for c in self.clones_of(repo_key) {
            let name = self
                .machine(&c.machine)
                .map_or(c.machine.as_str(), |m| m.name.as_str());
            if !out.contains(&name) {
                out.push(name);
            }
        }
        out
    }
}

/// Reads every scanned machine and fleet node and builds the index against
/// `conns` and `repos` (the caller has them loaded already).
pub async fn load(core: &Core, conns: &[Connection], repos: &[GhRepo]) -> Result<RepoIndex> {
    let store = core.store();
    let hosts: Vec<_> = store
        .readiness_hosts()
        .await?
        .into_iter()
        .filter(|h| h.state != "archived")
        .collect();
    let mut reporters = Vec::new();
    for h in &hosts {
        for r in store.readiness_reporters(&h.machine_key).await? {
            reporters.push((r.machine_key, r.reporter_id));
        }
    }
    let nodes: Vec<_> = store
        .nodes()
        .await?
        .into_iter()
        .filter(|n| n.revoked_at.is_none())
        .collect();
    let online = match core.gateway() {
        Ok(g) => g.online().await,
        Err(_) => Vec::new(),
    };
    let local = crate::machine_key().await;
    let belai = async |id: &str| -> Vec<HostRepo> {
        kls_core::hosts::inventory(core, id)
            .await
            .ok()
            .flatten()
            .map(|(_, i)| i.repos)
            .unwrap_or_default()
    };
    let mut inputs = Vec::new();
    let mut placed: Vec<&str> = Vec::new();
    for h in &hosts {
        let node = nodes.iter().find(|n| {
            !placed.contains(&n.id.as_str())
                && crate::node::machine_of(n, &hosts, &reporters).as_deref()
                    == Some(h.machine_key.as_str())
        });
        if let Some(n) = node {
            placed.push(&n.id);
        }
        let scanned = store
            .readiness_repos(&h.machine_key, false)
            .await?
            .iter()
            .map(repo_from_row)
            .collect();
        inputs.push(MachineInput {
            machine: Machine {
                key: h.machine_key.clone(),
                name: node.map_or_else(|| h.hostname.clone(), |n| n.name.clone()),
                node_id: node.map(|n| n.id.clone()),
                local: h.machine_key == local,
                online: node.map(|n| online.contains(&n.id)),
                os: h.os.clone(),
                belai_version: node
                    .map(|n| n.host.belai_version.clone())
                    .unwrap_or_default(),
                last_scan_at: h.last_report_at,
                roots: serde_json::from_str(&h.roots_json).unwrap_or_default(),
            },
            scanned,
            belai: match node {
                Some(n) => belai(&n.id).await,
                None => Vec::new(),
            },
        });
    }
    // Nodes no scan covers still list the repositories belai offers.
    for n in nodes.iter().filter(|n| !placed.contains(&n.id.as_str())) {
        let repos = belai(&n.id).await;
        if repos.is_empty() {
            continue;
        }
        inputs.push(MachineInput {
            machine: Machine {
                key: format!("node:{}", n.id),
                name: n.name.clone(),
                node_id: Some(n.id.clone()),
                online: Some(online.contains(&n.id)),
                os: n.host.os.clone(),
                belai_version: n.host.belai_version.clone(),
                ..Default::default()
            },
            scanned: Vec::new(),
            belai: repos,
        });
    }
    // This machine first, then by name.
    inputs.sort_by(|a, b| {
        b.machine
            .local
            .cmp(&a.machine.local)
            .then_with(|| a.machine.name.cmp(&b.machine.name))
    });
    Ok(RepoIndex::build(conns, repos, inputs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kls_forge::ForgeKind;

    fn remote(name: &str, url: &str) -> Remote {
        let r = kls_scan::git::remote(name, url);
        Remote {
            name: r.name,
            url: r.url,
            host: r.host,
            owner: r.owner,
            repo: r.repo,
            forge: r.forge,
            ..Default::default()
        }
    }

    fn repo(path: &str, remotes: Vec<Remote>) -> Repo {
        Repo {
            path: path.into(),
            branch: "main".into(),
            remotes,
            ..Default::default()
        }
    }

    fn gh(key: &str, managed: bool) -> GhRepo {
        GhRepo {
            full_name: key.into(),
            managed,
            ..Default::default()
        }
    }

    fn index() -> RepoIndex {
        let gitlab = Connection::new(ForgeKind::Gitlab, "gitlab.com", "test").unwrap();
        let conns = vec![Connection::github_com(), gitlab];
        let repos = vec![
            gh("Acme/api", true),
            gh("acme/web", false),
            gh("gitlab.com/labs/evals", true),
        ];
        let dak = MachineInput {
            machine: Machine {
                key: "m1".into(),
                name: "dakwara".into(),
                local: true,
                ..Default::default()
            },
            scanned: vec![
                repo(
                    "~/GitHub/acme/api",
                    vec![
                        remote("upstream", "https://github.com/other/api.git"),
                        remote("origin", "git@github.com:acme/api.git"),
                    ],
                ),
                repo(
                    "~/src/evals",
                    vec![remote("origin", "https://gitlab.com/labs/evals.git")],
                ),
                repo(
                    "~/src/llama.cpp",
                    vec![remote("origin", "https://github.com/ggml-org/llama.cpp")],
                ),
                repo(
                    "~/work/legacy",
                    vec![remote("origin", "git@bitbucket.org:acme/legacy.git")],
                ),
                repo("~/scratch/play", vec![]),
            ],
            belai: vec![],
        };
        let kes = MachineInput {
            machine: Machine {
                key: "node:n2".into(),
                name: "kestrel".into(),
                node_id: Some("n2".into()),
                online: Some(true),
                ..Default::default()
            },
            scanned: vec![],
            belai: vec![HostRepo {
                path: "~/work/web".into(),
                remote: "https://github.com/acme/web.git".into(),
                forge_host: "github.com".into(),
                owner: "acme".into(),
                name: "web".into(),
                branch: "feat/x".into(),
                ..Default::default()
            }],
        };
        RepoIndex::build(&conns, &repos, vec![dak, kes])
    }

    fn link(ix: &RepoIndex, path: &str) -> Link {
        ix.clones
            .iter()
            .find(|c| c.path == path)
            .unwrap()
            .link
            .clone()
    }

    #[test]
    fn clones_link_through_the_connection_for_their_host() {
        let ix = index();
        // github.com keys carry no host; the case of the stored key is kept.
        assert_eq!(
            link(&ix, "~/GitHub/acme/api"),
            Link::Connected {
                repo_key: "Acme/api".into(),
                managed: true
            }
        );
        // GitLab keys are host/owner/name.
        assert_eq!(
            link(&ix, "~/src/evals"),
            Link::Connected {
                repo_key: "gitlab.com/labs/evals".into(),
                managed: true
            }
        );
        // Connected forge, not one of yours.
        assert_eq!(
            link(&ix, "~/src/llama.cpp"),
            Link::Upstream {
                repo_key: "ggml-org/llama.cpp".into()
            }
        );
        assert_eq!(
            link(&ix, "~/work/legacy"),
            Link::ForgeNotConnected {
                forge: "bitbucket".into(),
                host: "bitbucket.org".into()
            }
        );
        assert_eq!(link(&ix, "~/scratch/play"), Link::NoRemote);
        // belai's inventory alone links too.
        let web = ix.clones.iter().find(|c| c.path == "~/work/web").unwrap();
        assert_eq!(
            (web.link.repo_key(), web.branch.as_str(), web.link.managed()),
            (Some("acme/web"), "feat/x", false)
        );
        assert_eq!(ix.machines_of("acme/API"), vec!["dakwara"]);
        assert_eq!(ix.machines_of("acme/web"), vec!["kestrel"]);
        assert_eq!(ix.on("m1").count(), 5);
    }

    #[test]
    fn scanned_and_belai_rows_merge_by_path() {
        let conns = vec![Connection::github_com()];
        let repos = vec![gh("acme/api", false)];
        let m = MachineInput {
            machine: Machine {
                key: "m".into(),
                ..Default::default()
            },
            scanned: vec![repo(
                "~/api",
                vec![remote("origin", "https://github.com/acme/api")],
            )],
            belai: vec![
                HostRepo {
                    path: "~/api".into(),
                    remote: "https://github.com/acme/api".into(),
                    owner: "acme".into(),
                    name: "api".into(),
                    ..Default::default()
                },
                HostRepo {
                    path: "~/notes".into(),
                    ..Default::default()
                },
            ],
        };
        let ix = RepoIndex::build(&conns, &repos, vec![m]);
        assert_eq!(ix.clones.len(), 2);
        assert_eq!(ix.clones_of("acme/api").count(), 1);
        assert_eq!(link(&ix, "~/notes"), Link::NoRemote);
    }

    #[test]
    fn keys_and_hosts_pick_their_connection() {
        let gl = Connection::new(ForgeKind::Gitlab, "gitlab.com", "t").unwrap();
        let tea = Connection::new(ForgeKind::Forgejo, "git.acme.dev", "t").unwrap();
        let conns = vec![Connection::github_com(), gl, tea];
        let id = |c: Option<&Connection>| c.map(|c| c.host.clone()).unwrap_or_default();
        assert_eq!(id(connection_of_key(&conns, "acme/api")), "github.com");
        assert_eq!(id(connection_of_key(&conns, "acme")), "github.com");
        assert_eq!(
            id(connection_of_key(&conns, "gitlab.com/acme")),
            "gitlab.com"
        );
        assert_eq!(
            id(connection_of_key(&conns, "gitlab.com/a/b/c")),
            "gitlab.com"
        );
        assert_eq!(id(connection_of_key(&conns, "bitbucket.org/a/b")), "");
        assert_eq!(
            id(connection_for(&conns, "github", "SSH.github.com")),
            "github.com"
        );
        // A self-hosted forge the scanner cannot name still matches its host.
        assert_eq!(
            id(connection_for(&conns, "", "git.acme.dev")),
            "git.acme.dev"
        );
        assert_eq!(id(connection_for(&conns, "", "")), "");
        assert_eq!(forge_label("bitbucket", "bitbucket.org"), "Bitbucket");
        assert_eq!(forge_label("", "git.x.dev"), "git.x.dev");
    }
}
