//! Library files proposed to the Keleustes repository, so a release ships
//! them to everyone (docs/library.md, Proposing a file to Keleustes). The
//! pull request is public: secrets and home folders stop a file, and names
//! from this installation are pointed out before a person opens it.

use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use kls_libsearch::convert::canonical::hidden_char;
use kls_libsearch::scan::holds_secret;
use serde_json::{Value, json};

use crate::Core;
use crate::library_fs::{self as lf, FileStatus};

/// Where the files go.
pub const REPO: &str = "Vulnesis/keleustes";
/// The folder in it that a release compiles in.
const FOLDER: &str = "library";
const MAX_FILES: usize = 10;
/// Longest title, which becomes the commit's subject.
const MAX_TITLE: usize = 72;

/// The kinds that can be proposed. Budgets, provider sets, repositories and
/// the model settings belong to one installation.
pub const KINDS: [&str; 13] = [
    "agent",
    "command",
    "crew",
    "hook",
    crate::llm::profile_files::KIND,
    "mcp",
    crate::llm::advice::KIND,
    "process",
    "prompt",
    "readiness",
    "recommendation",
    "skill",
    "workflow",
];

/// A pull request that adds or replaces files.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PullRequest {
    /// The repository key (`owner/name` on github.com).
    pub repo: String,
    /// The person cannot push to `repo`: put the branch in their fork and
    /// open an issue that links to it, not a pull request.
    pub fork: bool,
    pub branch: String,
    pub title: String,
    pub body: String,
    /// `(path in the repository, text)`.
    pub files: Vec<(String, String)>,
}

/// How a pull request to a repository would go out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Route {
    /// The signed-in account it is opened as.
    pub login: String,
    pub can_push: bool,
    pub public: bool,
}

/// The forge, as far as proposing files needs it (kls-forge).
#[async_trait::async_trait]
pub trait PullRequests: Send + Sync {
    async fn route(&self, repo: &str) -> Result<Route>;
    /// A file on the default branch; `None` when there is none.
    async fn file(&self, repo: &str, path: &str) -> Result<Option<String>>;
    /// Opens it; returns its address.
    async fn open(&self, pr: &PullRequest) -> Result<String>;
}

/// A contribution as a person reviews it.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    pub pr: PullRequest,
    pub route: Route,
    /// What may identify this installation.
    pub warnings: Vec<String>,
}

/// Prepares the pull request for the library files at `paths`. `summary` is
/// what the change does in a few words, `why` the description.
pub async fn draft(core: &Core, paths: &[String], summary: &str, why: &str) -> Result<Draft> {
    let mut paths = paths.to_vec();
    paths.sort();
    paths.dedup();
    if paths.is_empty() || paths.len() > MAX_FILES {
        bail!("name 1 to {MAX_FILES} library files");
    }
    let (summary, why) = (summary.trim().trim_end_matches('.'), why.trim());
    let title = format!("feat(library): {summary}");
    if summary.is_empty() || summary.contains('\n') || title.chars().count() > MAX_TITLE {
        let left = MAX_TITLE - "feat(library): ".len();
        bail!("summary is one line of at most {left} characters");
    }
    if why.is_empty() {
        bail!("say why others would want it");
    }
    let mut files = Vec::new();
    for path in &paths {
        let text = accepted(core, path).await?;
        files.push((format!("{FOLDER}/{path}"), text));
    }
    let names: Vec<String> = files.iter().map(|(p, _)| format!("- `{p}`")).collect();
    let body = format!(
        "{why}\n\nFiles:\n\n{}\n\nProposed from Keleustes {}.",
        names.join("\n"),
        env!("CARGO_PKG_VERSION")
    );
    let names = Names::of(core).await?;
    let mut warnings = Vec::new();
    for (what, text) in files
        .iter()
        .map(|(p, t)| (p.as_str(), format!("{p}\n{t}")))
        .chain([("the description", format!("{title}\n{body}"))])
    {
        names.check(what, &text, &mut warnings)?;
    }
    let content: String = files.iter().map(|(p, t)| format!("{p}\0{t}\0")).collect();
    let route = core.pull_requests()?.route(REPO).await?;
    Ok(Draft {
        pr: PullRequest {
            repo: REPO.into(),
            fork: !route.can_push,
            branch: format!("keleustes/library-{}", &lf::sha(&content)[..12]),
            title,
            body,
            files,
        },
        route,
        warnings,
    })
}

/// The text in use at `path`, when it may be proposed.
async fn accepted(core: &Core, path: &str) -> Result<String> {
    lf::writable(path)?;
    let (kind, name) = lf::kind_of_path(path)
        .filter(|(k, _)| KINDS.contains(&k.as_str()))
        .ok_or_else(|| anyhow!("{path} is not a kind of file Keleustes ships"))?;
    let (_, files) = lf::files(core).await?;
    match files.into_iter().find(|f| f.path == path).map(|f| f.status) {
        Some(FileStatus::Synced) => {}
        Some(_) => bail!("the latest edit of {path} is not in use: fix it first"),
        None => bail!("the library has no {path}"),
    }
    let text = lf::read(core, path).await?.replace("\r\n", "\n");
    // The launch profile check refuses the custom runtime here too.
    lf::check(core, path, &text).await?;
    if kind == "hook"
        && let Some(i) = core.store().library_item_by_name("hook", &name).await?
        && !core
            .store()
            .bundle_files(&i.id, i.latest_version)
            .await?
            .is_empty()
    {
        bail!("{path} carries scripts, which a library file cannot hold");
    }
    if kind == "mcp" {
        let (_, _, body) = lf::parse_item("mcp", &name, &text);
        let doc: Value = serde_json::from_str(&body)?;
        let own = ["env", "headers"]
            .iter()
            .filter_map(|f| doc[*f].as_object())
            .flatten()
            .find(|(_, v)| v.as_str().is_some_and(literal));
        if let Some((k, _)) = own {
            bail!("{path} holds your own value for {k}: use a reference such as env:{k}");
        }
    }
    Ok(text)
}

/// Whether an MCP server's value is written out, not a reference.
pub(crate) fn literal(v: &str) -> bool {
    v != "vulnetix:cli" && !["env:", "cred:", "vault:"].iter().any(|p| v.starts_with(p))
}

/// Names that say whose installation this is.
struct Names {
    hosts: Vec<String>,
    /// Private repositories, as `owner/name`.
    repos: Vec<String>,
}

impl Names {
    async fn of(core: &Core) -> Result<Self> {
        let hosts = core.store().nodes().await?;
        let repos = core.store().gh_repos(None).await?;
        Ok(Self {
            hosts: hosts.into_iter().map(|n| n.name).collect(),
            repos: repos
                .into_iter()
                .filter(|r| r.visibility != "public")
                .map(|r| format!("{}/{}", r.owner, r.name))
                .collect(),
        })
    }

    fn check(&self, what: &str, text: &str, warnings: &mut Vec<String>) -> Result<()> {
        if holds_secret(text) {
            bail!("{what} holds something that looks like a secret");
        }
        if text.chars().any(hidden_char) {
            bail!("{what} holds characters that do not show");
        }
        if let Some(p) = home_path(text) {
            bail!("{what} holds a path in a home folder ({p}): use ~");
        }
        for r in &self.repos {
            if has_word(text, r) {
                bail!("{what} names the private repository {r}");
            }
            let name = r.rsplit('/').next().unwrap_or(r);
            if has_word(text, name) {
                warnings.push(format!("{what} has {name:?}, a private repository's name"));
            }
        }
        for h in &self.hosts {
            if has_word(text, h) {
                warnings.push(format!("{what} has {h:?}, a host's name"));
            }
        }
        if let Some(m) = email(text) {
            warnings.push(format!("{what} has an email address, {m}"));
        }
        Ok(())
    }
}

/// `word` on its own in `text`, in any case.
fn has_word(text: &str, word: &str) -> bool {
    let (text, word) = (text.to_lowercase(), word.trim().to_lowercase());
    let part = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    !word.is_empty()
        && text
            .match_indices(&word)
            .any(|(i, m)| !text[..i].ends_with(part) && !text[i + m.len()..].starts_with(part))
}

fn home_path(text: &str) -> Option<String> {
    let text = text.replace("\\\\", "\\");
    ["/home/", "/Users/", ":\\Users\\"].iter().find_map(|root| {
        text.match_indices(root).find_map(|(i, _)| {
            let name: String = text[i + root.len()..]
                .chars()
                .take_while(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-'))
                .collect();
            (!name.is_empty()).then(|| format!("{root}{name}"))
        })
    })
}

fn email(text: &str) -> Option<&str> {
    text.split(|c: char| c.is_whitespace() || "<>()\"'`,;:".contains(c))
        .map(|w| w.trim_end_matches('.'))
        .find(|w| {
            w.split_once('@').is_some_and(|(a, b)| {
                !a.is_empty()
                    && !a.contains('/')
                    && b.split_once('.').is_some_and(|(_, tld)| {
                        tld.chars().last().is_some_and(|c| c.is_ascii_alphabetic())
                    })
            })
        })
}

impl PullRequest {
    /// What is opened on the repository.
    fn what(&self) -> &'static str {
        if self.fork { "issue" } else { "pull request" }
    }

    /// Everything that is sent, for the person who opens it.
    pub fn text(&self) -> String {
        let mut out = format!("Title: {}\n\n{}\n", self.title, self.body);
        for (path, text) in &self.files {
            out.push_str(&format!("\n--- {path}\n{text}"));
        }
        out
    }

    /// Opens it and records who did.
    pub(crate) async fn open(&self, core: &Core, actor: &str) -> Result<String> {
        let url = core.pull_requests()?.open(self).await?;
        core.audit_record(kls_store::audit::LedgerDraft {
            kind: "library".into(),
            actor: actor.into(),
            actor_kind: "user".into(),
            msg: format!("{} opened on {}: {}", self.what(), self.repo, self.title),
            subject: json!({ "repo": self.repo, "url": url }),
            payload: json!({
                "branch": self.branch,
                "files": self.files.iter()
                    .map(|(p, t)| json!({ "path": p, "sha256": lf::sha(t) }))
                    .collect::<Vec<_>>(),
            }),
            ..Default::default()
        })
        .await?;
        Ok(url)
    }
}

impl Draft {
    /// Where it goes and as whom, then everything that is sent.
    pub fn preview(&self) -> String {
        let mut out = format!(
            "PUBLIC: anyone can read this, also after it is closed.\n\
             Repository: {}\nOpens: {} as {}\nBranch: {}{}\n\
             The commit shows that account's email address, unless its GitHub settings keep it \
             private.\n",
            self.pr.repo,
            self.pr.what(),
            self.route.login,
            self.pr.branch,
            if self.pr.fork {
                ", in your fork (created if you have none); the issue links to it"
            } else {
                ""
            },
        );
        for w in &self.warnings {
            out.push_str(&format!("Warning: {w}\n"));
        }
        format!("{out}\n{}", self.pr.text())
    }

    /// Opens the pull request, if the files still say what was reviewed.
    pub async fn open(&self, core: &Core, actor: &str) -> Result<String> {
        for (path, text) in &self.pr.files {
            let own = path.strip_prefix("library/").unwrap_or(path);
            if accepted(core, own).await? != *text {
                bail!("{own} changed since; review it again");
            }
        }
        self.pr.open(core, actor).await
    }
}

impl Core {
    /// Installs the forge side (done once by kls-forge at startup).
    pub fn set_pull_requests(&self, p: Arc<dyn PullRequests>) {
        let _ = self.inner.pulls.set(p);
    }

    pub(crate) fn pull_requests(&self) -> Result<Arc<dyn PullRequests>> {
        self.inner
            .pulls
            .get()
            .cloned()
            .ok_or_else(|| anyhow!("no forge in this process"))
    }
}

#[cfg(test)]
mod tests;
