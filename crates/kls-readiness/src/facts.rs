//! A machine's facts as the rules read them: the report's protocol types
//! mirrored as serde structs, so the stored snapshot (JSON columns) and a
//! fresh report look the same to every rule.

use kls_scan::pb;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Branch {
    pub name: String,
    pub head: String,
    pub upstream: String,
    pub ahead: u32,
    pub behind: u32,
}

/// A remote, with what main found on the forge for it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Remote {
    pub name: String,
    pub url: String,
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub forge: String,
    /// Open pull/merge requests (capped), when looked up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pulls: Option<Vec<Item>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issues: Option<Vec<Item>>,
    /// Whether the default branch is protected, when last looked up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protected: Option<bool>,
    /// Whether the signed-in account may push, when last looked up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_push: Option<bool>,
    /// Its webhooks, when the signed-in account administers it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub webhooks: Option<Vec<kls_forge::ingress::reconcile::Existing>>,
    /// When main last asked the forge about it (Unix ms; 0 never).
    pub looked_up_at: i64,
    /// Why the forge could not be asked.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub lookup_error: String,
}

impl Remote {
    /// "host/owner/repo".
    pub fn slug(&self) -> String {
        format!("{}/{}/{}", self.host, self.owner, self.repo)
    }

    pub fn on_forge(&self) -> bool {
        !self.forge.is_empty() && !self.owner.is_empty() && !self.repo.is_empty()
    }
}

/// A pull request or issue, as listed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Item {
    pub number: i64,
    pub title: String,
    pub url: String,
    pub author: String,
    pub draft: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitConfig {
    pub user_name: String,
    pub user_email: String,
    pub commit_gpgsign: bool,
    pub tag_gpgsign: bool,
    pub gpg_format: String,
    pub signing_key: String,
    pub allowed_signers_file: String,
    pub signing_key_fingerprint: String,
}

impl GitConfig {
    /// "openpgp", "ssh" or "x509".
    pub fn format(&self) -> &str {
        if self.gpg_format.is_empty() {
            "openpgp"
        } else {
            &self.gpg_format
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Commit {
    pub sha: String,
    pub author_email: String,
    pub committer_email: String,
    pub signature: String,
    pub signer_key: String,
    pub at_ms: i64,
}

impl Commit {
    /// Any signature at all (good, untrusted, expired, or unverifiable here).
    pub fn signed(&self) -> bool {
        !matches!(self.signature.as_str(), "" | "N")
    }

    /// A signature that is known bad or revoked.
    pub fn bad(&self) -> bool {
        matches!(self.signature.as_str(), "B" | "R")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CiFile {
    pub path: String,
    pub system: String,
    pub tokens: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Repo {
    pub path: String,
    pub worktree: bool,
    pub head: String,
    pub branch: String,
    pub detached: bool,
    pub dirty: bool,
    pub branches: Vec<Branch>,
    pub remotes: Vec<Remote>,
    pub git: GitConfig,
    pub commits: Vec<Commit>,
    pub ci: Vec<CiFile>,
    /// What the repository is built with.
    pub context: crate::context::RepoContext,
}

impl Repo {
    /// The remote main talks to: "origin" when it is on a forge, else the
    /// first remote on a forge.
    pub fn forge_remote(&self) -> Option<&Remote> {
        self.remotes
            .iter()
            .find(|r| r.name == "origin" && r.on_forge())
            .or_else(|| self.remotes.iter().find(|r| r.on_forge()))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Tool {
    pub name: String,
    pub path: String,
    pub version: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ForgeCli {
    pub cli: String,
    pub version: String,
    pub host: String,
    pub signed_in: bool,
    pub account: String,
    pub note: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Key {
    pub kind: String,
    pub fingerprint: String,
    pub path: String,
    pub algorithm: String,
    pub comment: String,
}

/// Everything the rules know about one machine.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Facts {
    pub machine_key: String,
    pub hostname: String,
    pub os: String,
    /// The machine Keleustes itself runs on: fixes can run here.
    pub local: bool,
    pub repos: Vec<Repo>,
    pub tools: Vec<Tool>,
    /// Programs looked for besides the catalogue ("id|program"), found or
    /// not.
    pub looked_for: std::collections::BTreeSet<String>,
    pub forge_clis: Vec<ForgeCli>,
    pub keys: Vec<Key>,
    pub git_global: GitConfig,
    /// Firewall and cloud wiring outside any repository.
    pub machine: crate::context::MachineContext,
}

impl Facts {
    /// Whether a catalogue tool is installed ("gpg" matches "gpg:gpg2").
    pub fn has(&self, id: &str) -> bool {
        self.tools
            .iter()
            .any(|t| kls_scan::probe::tool_id(&t.name) == id)
    }

    /// Repositories with a remote on a forge.
    pub fn forge_repos(&self) -> impl Iterator<Item = (&Repo, &Remote)> {
        self.repos
            .iter()
            .filter_map(|r| r.forge_remote().map(|m| (r, m)))
    }
}

// ---- from the protocol -----------------------------------------------------

impl From<&pb::ReadinessGitConfig> for GitConfig {
    fn from(c: &pb::ReadinessGitConfig) -> Self {
        Self {
            user_name: c.user_name.clone(),
            user_email: c.user_email.clone(),
            commit_gpgsign: c.commit_gpgsign,
            tag_gpgsign: c.tag_gpgsign,
            gpg_format: c.gpg_format.clone(),
            signing_key: c.signing_key.clone(),
            allowed_signers_file: c.allowed_signers_file.clone(),
            signing_key_fingerprint: c.signing_key_fingerprint.clone(),
        }
    }
}

impl From<&pb::ReadinessRepo> for Repo {
    fn from(r: &pb::ReadinessRepo) -> Self {
        Self {
            path: r.path.clone(),
            worktree: r.worktree,
            head: r.head.clone(),
            branch: r.branch.clone(),
            detached: r.detached,
            dirty: r.dirty,
            branches: r
                .branches
                .iter()
                .map(|b| Branch {
                    name: b.name.clone(),
                    head: b.head.clone(),
                    upstream: b.upstream.clone(),
                    ahead: b.ahead,
                    behind: b.behind,
                })
                .collect(),
            remotes: r
                .remotes
                .iter()
                .map(|m| Remote {
                    name: m.name.clone(),
                    url: m.url.clone(),
                    host: m.host.clone(),
                    owner: m.owner.clone(),
                    repo: m.repo.clone(),
                    forge: m.forge.clone(),
                    ..Default::default()
                })
                .collect(),
            git: r.git.as_ref().map(GitConfig::from).unwrap_or_default(),
            commits: r
                .commits
                .iter()
                .map(|c| Commit {
                    sha: c.sha.clone(),
                    author_email: c.author_email.clone(),
                    committer_email: c.committer_email.clone(),
                    signature: c.signature.clone(),
                    signer_key: c.signer_key.clone(),
                    at_ms: c.at_ms,
                })
                .collect(),
            ci: r
                .ci
                .iter()
                .map(|f| CiFile {
                    path: f.path.clone(),
                    system: f.system.clone(),
                    tokens: f.tokens.clone(),
                })
                .collect(),
            context: r
                .context
                .as_ref()
                .map(crate::context::RepoContext::from)
                .unwrap_or_default(),
        }
    }
}

/// The machine-wide part of a report (tools, CLIs, keys, global config)
/// plus its repositories.
pub fn from_report(r: &pb::ReadinessReport, local: bool) -> Facts {
    let m = r.machine.clone().unwrap_or_default();
    Facts {
        machine_key: m.key,
        hostname: m.hostname,
        os: m.os,
        local,
        repos: r.repos.iter().map(Repo::from).collect(),
        tools: r
            .tools
            .iter()
            .map(|t| Tool {
                name: t.name.clone(),
                path: t.path.clone(),
                version: t.version.clone(),
            })
            .collect(),
        looked_for: r
            .scope
            .iter()
            .flat_map(|s| s.looked_for.iter().cloned())
            .collect(),
        forge_clis: r
            .forge_clis
            .iter()
            .map(|c| ForgeCli {
                cli: c.cli.clone(),
                version: c.version.clone(),
                host: c.host.clone(),
                signed_in: c.signed_in,
                account: c.account.clone(),
                note: c.note.clone(),
            })
            .collect(),
        keys: r
            .keys
            .iter()
            .map(|k| Key {
                kind: k.kind.clone(),
                fingerprint: k.fingerprint.clone(),
                path: k.path.clone(),
                algorithm: k.algorithm.clone(),
                comment: k.comment.clone(),
            })
            .collect(),
        git_global: r
            .git_global
            .as_ref()
            .map(GitConfig::from)
            .unwrap_or_default(),
        machine: r
            .machine_context
            .as_ref()
            .map(crate::context::MachineContext::from)
            .unwrap_or_default(),
    }
}
