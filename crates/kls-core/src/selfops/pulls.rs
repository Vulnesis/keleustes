//! Pull requests: library files to the Keleustes repository
//! (`contribute.propose`), and the Vulnetix policy files of a repository
//! Keleustes manages (`policy.*`). Applying opens the pull request; merging
//! it is done on the forge.

use anyhow::{Result, anyhow, bail};
use kls_libsearch::convert::canonical::hidden_char;
use kls_libsearch::scan::holds_secret;
use serde::Deserialize;
use serde_json::{Value, json};

use super::ACTOR;
use super::actions::{MAX_RESULT, args};
use crate::Core;
use crate::contribute::{self, Draft, PullRequest};
use crate::library_fs::sha;

/// The policy files, by the name the model uses: where one is made, and the
/// older folder a repository may still have it in (the CLI and belai move
/// that folder to the new name).
const POLICIES: [(&str, [&str; 2]); 2] = [
    ("cli", [".vulnesis/config.yaml", ".vulnetix/config.yaml"]),
    (
        "ai-firewall",
        [".vulnesis/ai-firewall.yaml", ".vulnetix/ai-firewall.yaml"],
    ),
];
/// Longest commit subject.
const MAX_TITLE: usize = 72;

/// A pull request waiting for the person.
#[derive(Clone, Debug)]
pub(super) enum Change {
    Library(Draft),
    Policy {
        pr: PullRequest,
        before: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Contribute {
    #[serde(rename = "action")]
    _action: String,
    paths: Vec<String>,
    summary: String,
    why: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    #[serde(rename = "action")]
    _action: String,
    repo: String,
    file: String,
    #[serde(default)]
    text: String,
    version: Option<String>,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    why: String,
}

pub(super) async fn contribute(core: &Core, v: &Value) -> Result<(String, Change)> {
    let a: Contribute = args(v)?;
    let d = contribute::draft(core, &a.paths, &a.summary, &a.why).await?;
    Ok((d.preview(), Change::Library(d)))
}

fn version(text: &str) -> String {
    sha(text)[..12].to_string()
}

/// The policy file's path and its text on the default branch.
async fn current(core: &Core, p: &Policy) -> Result<(&'static str, Option<String>)> {
    let [mut path, older] = POLICIES
        .iter()
        .find(|(n, _)| *n == p.file)
        .map(|(_, paths)| *paths)
        .ok_or_else(|| anyhow!("file is cli or ai-firewall"))?;
    let managed = core.store().gh_repo(&p.repo).await?;
    if !managed.is_some_and(|r| r.managed && !r.archived) {
        bail!("{:?} is not a repository Keleustes manages", p.repo);
    }
    let forge = core.pull_requests()?;
    let mut text = forge.file(&p.repo, path).await?;
    if text.is_none() {
        text = forge.file(&p.repo, older).await?;
        if text.is_some() {
            path = older;
        }
    }
    if let Some(t) = &text {
        if holds_secret(t) {
            bail!("{path} holds something that looks like a secret; change it in the repository");
        }
        if json!(t).to_string().len() > MAX_RESULT - 2_000 {
            bail!("{path} is too long for this session; change it in the repository");
        }
    }
    Ok((path, text))
}

pub(super) async fn read_policy(core: &Core, v: &Value) -> Result<Value> {
    let p: Policy = args(v)?;
    let (path, text) = current(core, &p).await?;
    Ok(match text {
        Some(t) => json!({ "path": path, "version": version(&t), "text": t }),
        None => json!({ "path": path, "text": null }),
    })
}

pub(super) async fn propose_policy(core: &Core, v: &Value) -> Result<(String, Change)> {
    let p: Policy = args(v)?;
    let (path, before) = current(core, &p).await?;
    match (&before, &p.version) {
        (Some(_), None) => bail!("{path} exists: read it and send its version"),
        (Some(t), Some(v)) if *v != version(t) => bail!("{path} changed; read it again"),
        (None, Some(_)) => bail!("{path} is gone; read it again"),
        _ => {}
    }
    let doc: serde_norway::Value =
        serde_norway::from_str(&p.text).map_err(|e| anyhow!("{path} is not YAML: {e}"))?;
    if !doc.is_mapping() {
        bail!("{path} holds settings by name");
    }
    let (summary, why) = (p.summary.trim().trim_end_matches('.'), p.why.trim());
    let title = format!("chore(vulnetix): {summary}");
    if summary.is_empty() || summary.contains('\n') || title.chars().count() > MAX_TITLE {
        bail!("summary is one short line");
    }
    if why.is_empty() {
        bail!("why says what the change is for");
    }
    let all = format!("{title}\n{why}\n{}", p.text);
    if holds_secret(&all) || all.chars().any(hidden_char) {
        bail!("that holds something that looks like a secret, or characters that do not show");
    }
    let mut text = p.text.replace("\r\n", "\n");
    if !text.ends_with('\n') {
        text.push('\n');
    }
    if before.as_ref() == Some(&text) {
        bail!("{path} already says that");
    }
    let route = core.pull_requests()?.route(&p.repo).await?;
    if !route.can_push {
        bail!("{} cannot push to {}", route.login, p.repo);
    }
    let pr = PullRequest {
        branch: format!("keleustes/policy-{}", version(&format!("{path}\0{text}"))),
        repo: p.repo,
        fork: false,
        title,
        body: why.to_string(),
        files: vec![(path.to_string(), text.clone())],
    };
    let mut lines = vec![
        format!("Pull request to {} as {}", pr.repo, route.login),
        format!("Branch: {}", pr.branch),
        "Nothing changes until it is merged.".to_string(),
    ];
    if route.public {
        lines.push("PUBLIC: anyone can read this repository and its pull requests.".into());
    }
    if let Some(old) = &before {
        let diff = similar::TextDiff::from_lines(old, &text);
        lines.push(format!("\nChanges:\n{}", diff.unified_diff()));
    }
    lines.push(format!("\n{}", pr.text()));
    Ok((lines.join("\n"), Change::Policy { pr, before }))
}

impl Change {
    pub(super) async fn apply(&self, core: &Core) -> Result<String> {
        let url = match self {
            Change::Library(d) => d.open(core, ACTOR).await?,
            Change::Policy { pr, before } => {
                let path = &pr.files[0].0;
                if core.pull_requests()?.file(&pr.repo, path).await? != *before {
                    bail!("{path} changed since; read it again");
                }
                pr.open(core, ACTOR).await?
            }
        };
        Ok(format!("opened {url}; it takes effect once it is merged"))
    }
}
