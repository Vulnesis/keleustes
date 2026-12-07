//! Files proposed as a pull request (belai-counterparts row 54: an
//! accepted AGENTS.md draft; a recommended git hook): a new branch from
//! the default branch, commits that add or replace the files
//! (one per file, one in all on GitLab), and a pull request back. Every
//! write goes through `Client::request`, so the kill switch, the write cap
//! and the forge audit apply to each call; [`accept_init_draft`] also
//! records the person's decision on the draft (`kls_core::belai::initdraft`).

use super::api::PullIn;
use super::kind::Dialect;
use crate::client::Client;
use crate::http::{encode_component, encode_path};
use anyhow::{Result, anyhow, bail};
use base64::Engine;
use serde_json::{Value, json};

/// What to propose.
#[derive(Clone, Debug, Default)]
pub struct Proposal {
    pub path: String,
    pub content: String,
    /// The branch to create (`keleustes/...`).
    pub branch: String,
    pub title: String,
    pub body: String,
    pub message: String,
    /// More files committed on the same branch (path, content).
    pub extra: Vec<(String, String)>,
    /// For someone who cannot push: the branch goes to the signed-in
    /// account's fork, and an issue that links to it is opened instead of a
    /// pull request (GitHub; the fork is created when there is none).
    pub fork: bool,
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn b64(s: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(s.as_bytes())
}

/// Whether `branch` is a safe new branch name for a proposal.
pub fn valid_branch(b: &str) -> bool {
    b.starts_with("keleustes/")
        && b.len() <= 100
        && !b.contains("..")
        && !b.ends_with('/')
        && b.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/' | '.'))
}

/// How long a new fork gets to be ready.
const FORK_READY: std::time::Duration = std::time::Duration::from_secs(60);

/// The signed-in account's fork of `upstream` (`owner/name`), ready to write.
/// GitHub answers with the fork there is, whatever it is called now.
async fn own_fork(c: &Client, upstream: &str, base: &str, caller: &str) -> Result<String> {
    let v = c
        .request(
            "POST",
            &format!("/repos/{upstream}/forks"),
            Some(&json!({ "default_branch_only": true })),
            caller,
        )
        .await?
        .json()?;
    let fork = s(&v, "full_name").to_string();
    if fork.is_empty() || fork == upstream {
        bail!("GitHub made no fork of {upstream}");
    }
    let head = format!("/repos/{fork}/git/ref/heads/{}", encode_path(base));
    let until = tokio::time::Instant::now() + FORK_READY;
    while let Err(e) = c.get_json(&head, caller).await {
        if tokio::time::Instant::now() >= until {
            return Err(e.context(format!("the fork {fork} is not ready; try again")));
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    Ok(fork)
}

/// Opens the pull request, or the issue when it goes through a fork; returns
/// `{number, html_url}`.
pub async fn propose_file(c: &Client, key: &str, p: &Proposal, caller: &str) -> Result<Value> {
    if !valid_branch(&p.branch) {
        bail!("not a proposal branch: {}", p.branch);
    }
    let files: Vec<(&str, &str)> = std::iter::once((p.path.as_str(), p.content.as_str()))
        .chain(p.extra.iter().map(|(a, b)| (a.as_str(), b.as_str())))
        .collect();
    for (path, _) in &files {
        if path.is_empty() || path.starts_with('/') || path.contains("..") {
            bail!("not a repository path: {path}");
        }
    }
    let api = c.api();
    let (repo, _) = api.repo(c, key, caller).await?;
    let base = match s(&repo, "default_branch") {
        "" => "main".to_string(),
        b => b.to_string(),
    };
    let upstream = c.forge_name(key).to_string();
    // The repository written to, and the branch as upstream names it.
    let (r, pull_head) = if p.fork {
        if api.dialect() != Dialect::GitHub {
            bail!("you cannot push to {upstream}, and forks are used on GitHub only");
        }
        let fork = own_fork(c, &upstream, &base, caller).await?;
        let owner = fork.split('/').next().unwrap_or_default();
        let head = format!("{owner}:{}", p.branch);
        (fork, head)
    } else {
        (upstream.clone(), p.branch.clone())
    };
    // The sha of a file on `at`, when it exists (GitHub and Gitea).
    let sha_at = |path: &str, at: &str| {
        let url = format!(
            "/repos/{r}/contents/{}?ref={}",
            encode_path(path),
            encode_component(at)
        );
        async move {
            c.get_json(&url, caller)
                .await
                .ok()
                .map(|v| s(&v, "sha").to_string())
                .filter(|x| !x.is_empty())
        }
    };
    match api.dialect() {
        Dialect::GitHub => {
            let head = c
                .get_json(
                    &format!("/repos/{upstream}/git/ref/heads/{}", encode_path(&base)),
                    caller,
                )
                .await?;
            let sha = head["object"]["sha"]
                .as_str()
                .ok_or_else(|| anyhow!("the default branch has no commit"))?
                .to_string();
            let refs = format!("/repos/{r}/git/refs");
            let new = json!({ "ref": format!("refs/heads/{}", p.branch), "sha": sha });
            match c.request("POST", &refs, Some(&new), caller).await {
                Ok(_) => {}
                Err(e) if e.to_string().contains("already exists") => bail!(
                    "{r} already has the branch {}: this was proposed before",
                    p.branch
                ),
                // A fork that is behind may not have the commit yet.
                Err(_) if p.fork => {
                    c.request(
                        "POST",
                        &format!("/repos/{r}/merge-upstream"),
                        Some(&json!({ "branch": base })),
                        caller,
                    )
                    .await?;
                    c.request("POST", &refs, Some(&new), caller).await?;
                }
                Err(e) => return Err(e),
            }
            for (path, content) in &files {
                let mut body =
                    json!({ "message": p.message, "content": b64(content), "branch": p.branch });
                if let Some(x) = sha_at(path, &p.branch).await {
                    body["sha"] = json!(x);
                }
                c.request(
                    "PUT",
                    &format!("/repos/{r}/contents/{}", encode_path(path)),
                    Some(&body),
                    caller,
                )
                .await?;
            }
        }
        Dialect::GitLab => {
            let project = super::gitlab::project(c, key);
            let mut actions = Vec::new();
            for (path, content) in &files {
                let exists = c
                    .get_json(
                        &format!(
                            "{project}/repository/files/{}?ref={}",
                            encode_component(path),
                            encode_component(&base)
                        ),
                        caller,
                    )
                    .await
                    .is_ok();
                actions.push(json!({ "action": if exists { "update" } else { "create" },
                                     "file_path": path, "content": content }));
            }
            c.request(
                "POST",
                &format!("{project}/repository/commits"),
                Some(&json!({
                    "branch": p.branch, "start_branch": base, "commit_message": p.message,
                    "actions": actions,
                })),
                caller,
            )
            .await?;
        }
        Dialect::Gitea => {
            for (i, (path, content)) in files.iter().enumerate() {
                // The first write creates the branch from the default branch.
                let at = if i == 0 {
                    base.as_str()
                } else {
                    p.branch.as_str()
                };
                let mut body = json!({ "message": p.message, "content": b64(content) });
                if i == 0 {
                    body["branch"] = json!(base);
                    body["new_branch"] = json!(p.branch);
                } else {
                    body["branch"] = json!(p.branch);
                }
                let method = match sha_at(path, at).await {
                    Some(x) => {
                        body["sha"] = json!(x);
                        "PUT"
                    }
                    None => "POST",
                };
                c.request(
                    method,
                    &format!("/repos/{r}/contents/{}", encode_path(path)),
                    Some(&body),
                    caller,
                )
                .await?;
            }
        }
    }
    if p.fork {
        let link = format!("{}/compare/{base}...{pull_head}", s(&repo, "html_url"));
        let body = format!("{}\n\nThe change: {link}", p.body);
        let issue = api
            .create_issue(c, key, &p.title, &body, &[], caller)
            .await
            .map_err(|e| {
                e.context(format!(
                    "the branch is in your fork, but no issue was opened; open one that links to {link}"
                ))
            })?;
        crate::sync::note_authored(
            c,
            key,
            crate::sync::Authored::Issue,
            issue.get("number").and_then(Value::as_i64).unwrap_or(0),
            caller,
        )
        .await;
        return Ok(issue);
    }
    let pr = api
        .create_pull(
            c,
            key,
            &PullIn {
                title: p.title.clone(),
                head: pull_head,
                base,
                body: p.body.clone(),
                draft: false,
            },
            caller,
        )
        .await?;
    crate::sync::note_authored(
        c,
        key,
        crate::sync::Authored::Pull,
        pr.get("number").and_then(Value::as_i64).unwrap_or(0),
        caller,
    )
    .await;
    Ok(pr)
}

/// Adds or replaces files on an existing branch (the factory's VEX
/// document on a fix branch): one commit per file, one in all on GitLab.
/// Every write goes through `Client::request` (kill switch, cap, audit).
pub async fn commit_files(
    c: &Client,
    key: &str,
    branch: &str,
    files: &[(String, String)],
    message: &str,
    caller: &str,
) -> Result<()> {
    for (path, _) in files {
        if path.is_empty() || path.starts_with('/') || path.contains("..") {
            bail!("not a repository path: {path}");
        }
    }
    let r = c.forge_name(key).to_string();
    match c.api().dialect() {
        Dialect::GitHub | Dialect::Gitea => {
            let gitea = c.api().dialect() == Dialect::Gitea;
            for (path, content) in files {
                let url = format!("/repos/{r}/contents/{}", encode_path(path));
                let sha = c
                    .get_json(&format!("{url}?ref={}", encode_component(branch)), caller)
                    .await
                    .ok()
                    .map(|v| s(&v, "sha").to_string())
                    .filter(|x| !x.is_empty());
                let mut body =
                    json!({ "message": message, "content": b64(content), "branch": branch });
                let method = match (&sha, gitea) {
                    (Some(x), _) => {
                        body["sha"] = json!(x);
                        "PUT"
                    }
                    (None, true) => "POST",
                    (None, false) => "PUT",
                };
                c.request(method, &url, Some(&body), caller).await?;
            }
        }
        Dialect::GitLab => {
            let project = super::gitlab::project(c, key);
            let mut actions = Vec::new();
            for (path, content) in files {
                let exists = c
                    .get_json(
                        &format!(
                            "{project}/repository/files/{}?ref={}",
                            encode_component(path),
                            encode_component(branch)
                        ),
                        caller,
                    )
                    .await
                    .is_ok();
                actions.push(json!({ "action": if exists { "update" } else { "create" },
                                     "file_path": path, "content": content }));
            }
            c.request(
                "POST",
                &format!("{project}/repository/commits"),
                Some(&json!({ "branch": branch, "commit_message": message, "actions": actions })),
                caller,
            )
            .await?;
        }
    }
    Ok(())
}

/// Accepts a pending AGENTS.md draft: opens its pull request (with the
/// person's edits, when they made any) and records the decision. Refused
/// under the kill switch before any write.
pub async fn accept_init_draft(
    svc: &crate::service::Service,
    core: &kls_core::Core,
    id: &str,
    edited: Option<&str>,
    by: &str,
) -> Result<kls_core::belai::initdraft::Draft> {
    use kls_core::belai::initdraft;
    let d = initdraft::get(core, id)
        .await
        .ok_or_else(|| anyhow!("no such draft"))?;
    if d.status != "pending" {
        bail!("that draft was already {}", d.status);
    }
    if !super::valid_key(&d.repo) {
        bail!("the draft names no repository; draft it for a repository to open a pull request");
    }
    kls_core::control::check(core, "forge", &d.repo, by).await?;
    let content = initdraft::clean_markdown(edited.unwrap_or(&d.markdown));
    if content.trim().is_empty() || content.len() > initdraft::MAX_BYTES {
        bail!("the draft is empty or too large");
    }
    let c = svc.client_for(&d.repo).await?;
    let short: String =
        d.id.chars()
            .rev()
            .take(8)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
    let pr = propose_file(
        &c,
        &d.repo,
        &Proposal {
            path: d.path.clone(),
            content: content.clone(),
            branch: format!("keleustes/agents-md-{short}"),
            title: format!("Add {}", d.path),
            body: format!(
                "Drafted on {} from the repository's detected facts and reviewed in Keleustes by {by}.\n\n<!-- keleustes:init_draft {} -->",
                d.node_name, d.id
            ),
            message: format!("Add {} (drafted on {}, reviewed by {by})", d.path, d.node_name),
            ..Default::default()
        },
        by,
    )
    .await?;
    let url = s(&pr, "html_url").to_string();
    initdraft::decide(
        core,
        id,
        "accepted",
        &url,
        edited.map(|_| content.as_str()),
        by,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeGh;
    use kls_core::Core;

    #[tokio::test]
    async fn a_file_goes_out_as_a_branch_commit_and_a_pull_request() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path(), None).await.unwrap();
        let gh = FakeGh::new();
        gh.on(
            "GET",
            "/repos/acme/app",
            200,
            json!({ "full_name": "acme/app", "default_branch": "trunk" }),
        );
        gh.on(
            "GET",
            "/repos/acme/app/git/ref/heads/trunk",
            200,
            json!({ "object": { "sha": "abc123" } }),
        );
        gh.on(
            "GET",
            "/repos/acme/app/contents/AGENTS.md?ref=trunk",
            404,
            json!({}),
        );
        gh.on("POST", "/repos/acme/app/git/refs", 201, json!({}));
        gh.on("PUT", "/repos/acme/app/contents/AGENTS.md", 201, json!({}));
        gh.on(
            "POST",
            "/repos/acme/app/pulls",
            201,
            json!({ "number": 7, "html_url": "https://github.com/acme/app/pull/7" }),
        );
        let c = Client::new(gh.clone(), core.clone());
        let p = Proposal {
            path: "AGENTS.md".into(),
            content: "# Agents\n".into(),
            branch: "keleustes/agents-md-1".into(),
            title: "Add AGENTS.md".into(),
            body: "b".into(),
            message: "m".into(),
            ..Default::default()
        };
        let pr = propose_file(&c, "acme/app", &p, "user").await.unwrap();
        assert_eq!(pr["number"], 7);
        assert_eq!(gh.count("POST", "/repos/acme/app/git/refs"), 1);
        assert_eq!(gh.count("PUT", "/repos/acme/app/contents/AGENTS.md"), 1);

        // Several files: one branch, one commit per file, one pull request.
        gh.on(
            "PUT",
            "/repos/acme/app/contents/lefthook.yml",
            201,
            json!({}),
        );
        gh.on(
            "PUT",
            "/repos/acme/app/contents/.keleustes/hooks/pre-commit-sca.sh",
            201,
            json!({}),
        );
        gh.clear_calls();
        let multi = Proposal {
            path: "lefthook.yml".into(),
            content: "pre-commit: {}\n".into(),
            extra: vec![(
                ".keleustes/hooks/pre-commit-sca.sh".into(),
                "#!/bin/sh\n".into(),
            )],
            branch: "keleustes/hook-pre-commit-sca".into(),
            title: "t".into(),
            body: "b".into(),
            message: "m".into(),
            fork: false,
        };
        propose_file(&c, "acme/app", &multi, "user").await.unwrap();
        assert_eq!(gh.count("POST", "/repos/acme/app/git/refs"), 1);
        assert_eq!(gh.count("PUT", "/repos/acme/app/contents/lefthook.yml"), 1);
        assert_eq!(
            gh.count(
                "PUT",
                "/repos/acme/app/contents/.keleustes/hooks/pre-commit-sca.sh"
            ),
            1
        );
        assert_eq!(gh.count("POST", "/repos/acme/app/pulls"), 1);
        let bad = Proposal {
            extra: vec![("../escape".into(), String::new())],
            ..multi.clone()
        };
        assert!(propose_file(&c, "acme/app", &bad, "user").await.is_err());
        // Under the kill switch nothing is written.
        core.set_factory_stopped(true, "drill").await.unwrap();
        gh.clear_calls();
        assert!(propose_file(&c, "acme/app", &p, "factory:x").await.is_err());
        assert_eq!(gh.count("POST", "/repos/acme/app/git/refs"), 0);
    }

    #[tokio::test]
    async fn through_a_fork_it_is_an_issue_and_no_pull_request() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path(), None).await.unwrap();
        let gh = FakeGh::new();
        let reply = |status, body: Value| crate::fake::Reply {
            status,
            body: body.to_string(),
            headers: Vec::new(),
        };
        let main = json!({ "object": { "sha": "abc123" } });
        let (up, fork) = ("/repos/acme/app", "/repos/ana/app-1");
        let repo = |push: bool| {
            json!({ "full_name": "acme/app", "default_branch": "main",
                    "html_url": "https://github.com/acme/app",
                    "permissions": { "push": push } })
        };
        gh.on("GET", up, 200, repo(false));
        gh.on(
            "GET",
            &format!("{up}/git/ref/heads/main"),
            200,
            main.clone(),
        );
        gh.on(
            "POST",
            &format!("{up}/forks"),
            202,
            json!({ "full_name": "ana/app-1" }),
        );
        // The fork takes a moment, and is behind.
        gh.on_seq(
            "GET",
            &format!("{fork}/git/ref/heads/main"),
            vec![reply(404, json!({})), reply(200, main)],
        );
        gh.on_seq(
            "POST",
            &format!("{fork}/git/refs"),
            vec![
                reply(422, json!({ "message": "Object does not exist" })),
                reply(201, json!({})),
            ],
        );
        gh.on("POST", &format!("{fork}/merge-upstream"), 200, json!({}));
        gh.on("PUT", &format!("{fork}/contents/a.md"), 201, json!({}));
        gh.on(
            "POST",
            &format!("{up}/issues"),
            201,
            json!({ "number": 7, "html_url": "https://github.com/acme/app/issues/7" }),
        );
        let c = Client::new(gh.clone(), core.clone());
        let p = Proposal {
            path: "a.md".into(),
            content: "a\n".into(),
            branch: "keleustes/library-1".into(),
            fork: true,
            ..Default::default()
        };
        propose_file(&c, "acme/app", &p, "user").await.unwrap();
        let calls = gh.calls();
        let issue = calls.iter().find(|c| c.path.ends_with("/issues")).unwrap();
        let sent = format!("{:?} {:?}", issue.args, issue.stdin);
        assert!(
            sent.contains("acme/app/compare/main...ana:keleustes/library-1"),
            "{sent}"
        );
        assert_eq!(gh.count("POST", "/repos/acme/app/pulls"), 0);
        assert_eq!(gh.count("POST", &format!("{up}/git/refs")), 0);

        // The same files again: the branch is there.
        gh.on(
            "POST",
            &format!("{fork}/git/refs"),
            422,
            json!({ "message": "Reference already exists" }),
        );
        let e = propose_file(&c, "acme/app", &p, "user").await.unwrap_err();
        assert!(e.to_string().contains("proposed before"), "{e}");

        // Nobody's fork is made unless the caller asked for it.
        gh.clear_calls();
        let own = Proposal { fork: false, ..p };
        assert!(propose_file(&c, "acme/app", &own, "user").await.is_err());
        assert_eq!(gh.count("POST", &format!("{up}/forks")), 0);
    }

    #[test]
    fn proposal_branches_are_namespaced() {
        assert!(valid_branch("keleustes/agents-md-0a1b2c3d"));
        assert!(!valid_branch("main"));
        assert!(!valid_branch("keleustes/../main"));
        assert!(!valid_branch("keleustes/a b"));
    }
}
