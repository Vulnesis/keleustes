//! Checkpoint forge links (docs/checkpoints.md, Questions on the forge):
//! the issue or pull request that carries a session's pending question.
//!
//! - **Linking.** The session reports the URL (`PendingAsk.forge_url`, from
//!   belai's `report_forge_link` tool), or a person or another harness runs
//!   `keleustes checkpoint link <ask-id> <url>`. The URL must be an https
//!   issue or pull request in the session's own repository; anything else is
//!   refused and audited. The question's checkpoint then links to it.
//! - **Answering.** A comment on the linked issue or pull request by the
//!   repository's owner, a member or a collaborator answers the question
//!   (once): a comment whose first line is one of the ask's options picks
//!   it, any other comment is the answer's text. Comments from anyone else,
//!   from the factory itself, and `/sf` commands are ignored. Under the
//!   kill switch the answer is held like a prompt.

use crate::Core;
use crate::sessions::InboxBody;
use anyhow::{Result, bail};
use kls_store::ask_links::AskLink;
use kls_store::belai::PendingAsk;
use serde_json::{Value, json};

/// Event after a question is linked to an issue or pull request.
pub const LINKED: &str = "session.ask_linked";
/// Event after a forge comment answered a question.
pub const ANSWERED: &str = "session.ask_answered_on_forge";

/// `(host, owner/repo, number)` of an issue or pull request URL.
pub fn parse_url(url: &str) -> Result<(String, String, i64)> {
    let Some(rest) = url.trim().strip_prefix("https://") else {
        bail!("{url:?} is not an https link");
    };
    let rest = rest.split(['#', '?']).next().unwrap_or("");
    let parts: Vec<&str> = rest
        .trim_end_matches('/')
        .split('/')
        .filter(|p| *p != "-")
        .collect();
    match parts.as_slice() {
        // GitLab projects may be in subgroups; as in [`repo_key`], the last
        // two parts name the repository.
        [
            host,
            group @ ..,
            owner,
            repo,
            "issues" | "pull" | "pulls" | "merge_requests",
            n,
        ] if [host, owner, repo]
            .into_iter()
            .chain(group)
            .all(|p| !p.is_empty()) =>
        {
            let number: i64 =
                n.parse().ok().filter(|n| *n > 0).ok_or_else(|| {
                    anyhow::anyhow!("{url:?} has no issue or pull request number")
                })?;
            Ok((
                host.to_ascii_lowercase(),
                format!("{owner}/{repo}").to_ascii_lowercase(),
                number,
            ))
        }
        _ => bail!("{url:?} is not an issue or pull request link"),
    }
}

/// `owner/repo`, lower case, of a session's repository however the host
/// wrote it (`acme/api`, `github.com/acme/api`, `https://github.com/acme/api.git`).
pub fn repo_key(repo: &str) -> Option<String> {
    let r = repo.trim();
    let r = r
        .strip_prefix("https://")
        .or_else(|| r.strip_prefix("http://"))
        .unwrap_or(r);
    let r = r.strip_prefix("git@").unwrap_or(r).replace(':', "/");
    let r = r.trim_end_matches('/').trim_end_matches(".git");
    let parts: Vec<&str> = r.split('/').filter(|p| !p.is_empty()).collect();
    match parts.as_slice() {
        [.., owner, repo] => Some(format!("{owner}/{repo}").to_ascii_lowercase()),
        _ => None,
    }
}

/// The question a session waits on: the structured ask, or the id of a
/// free-text question from an older host.
pub async fn pending(core: &Core, session_id: &str) -> Result<Option<PendingAsk>> {
    let s = core.store();
    if let Some(a) = s
        .session_extras(session_id)
        .await?
        .and_then(|x| x.pending_ask)
    {
        return Ok(Some(a));
    }
    Ok(s.session(session_id).await?.and_then(|x| {
        (!x.pending_question_id.is_empty()).then(|| PendingAsk {
            id: x.pending_question_id.clone(),
            title: x.pending_question.clone(),
            ..Default::default()
        })
    }))
}

async fn audit(core: &Core, msg: String, subject: Value, payload: Value) -> Result<()> {
    core.audit_record(kls_store::audit::LedgerDraft {
        kind: "session".into(),
        actor: "owner".into(),
        actor_kind: "user".into(),
        msg,
        subject,
        payload,
        ..Default::default()
    })
    .await?;
    Ok(())
}

/// Links the question `ask_id` of `session_id` to `url`. `source` is who
/// asked: `host`, `cli`, `mcp`, `owner` or `keleustes`.
pub async fn link(
    core: &Core,
    session_id: &str,
    ask_id: &str,
    url: &str,
    source: &str,
) -> Result<AskLink> {
    let checked = async {
        let s = core
            .store()
            .session(session_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("no session {session_id}"))?;
        if !s.is_open() {
            bail!("the session has ended");
        }
        if pending(core, session_id)
            .await?
            .is_none_or(|a| a.id != ask_id)
        {
            bail!("the session is not waiting on question {ask_id}");
        }
        let (_, repo, number) = parse_url(url)?;
        let Some(own) = repo_key(&s.repo) else {
            bail!("the session has no repository to check the link against");
        };
        if own != repo {
            bail!("{url} is not in the session's repository {own}");
        }
        Ok((repo, number))
    }
    .await;
    let subject = json!({ "session": session_id, "ask": ask_id });
    let (repo, number) = match checked {
        Ok(x) => x,
        Err(e) => {
            audit(
                core,
                format!("question link refused: {e:#}"),
                subject,
                json!({ "url": url, "source": source, "outcome": "refused", "reason": format!("{e:#}") }),
            )
            .await?;
            return Err(e);
        }
    };
    if let Some(l) = core.store().ask_link(session_id, ask_id).await?
        && l.url == url.trim()
    {
        return Ok(l);
    }
    let l = AskLink {
        session_id: session_id.into(),
        ask_id: ask_id.into(),
        repo,
        number,
        url: url.trim().into(),
        source: source.into(),
        ..Default::default()
    };
    core.store().put_ask_link(&l).await?;
    audit(
        core,
        format!("question linked to {}", l.url),
        subject,
        json!({ "url": l.url, "source": source, "outcome": "linked" }),
    )
    .await?;
    core.emit(LINKED, session_id, &json!(l)).await?;
    Ok(core
        .store()
        .ask_link(session_id, ask_id)
        .await?
        .unwrap_or(l))
}

/// The open session that waits on question `ask_id`.
pub async fn session_of(core: &Core, ask_id: &str) -> Result<Option<String>> {
    let q = kls_store::sessions::SessionQuery {
        open_only: true,
        limit: 500,
        ..Default::default()
    };
    for s in core.store().sessions(&q).await? {
        if pending(core, &s.id).await?.is_some_and(|a| a.id == ask_id) {
            return Ok(Some(s.id));
        }
    }
    Ok(None)
}

/// Links the question `ask_id`, whichever open session waits on it.
pub async fn link_ask(core: &Core, ask_id: &str, url: &str, source: &str) -> Result<AskLink> {
    match session_of(core, ask_id).await? {
        Some(s) => link(core, &s, ask_id, url, source).await,
        None => bail!("no open session is waiting on question {ask_id}"),
    }
}

/// The link of a session's current question, if it has one.
pub async fn current(core: &Core, session_id: &str) -> Result<Option<AskLink>> {
    match pending(core, session_id).await? {
        Some(a) => core.store().ask_link(session_id, &a.id).await,
        None => Ok(None),
    }
}

/// Whether a comment author may answer: the owner, a member or a
/// collaborator.
fn trusted(data: &Value) -> bool {
    data.get("internal").and_then(Value::as_bool) == Some(true)
        || matches!(
            data.get("authorAssociation").and_then(Value::as_str),
            Some("OWNER" | "MEMBER" | "COLLABORATOR")
        )
}

/// The inbox answer a comment makes: an option when the first line names
/// one (by id or label), else the comment as text.
pub fn answer_of(ask: &PendingAsk, author: &str, url: &str, body: &str) -> InboxBody {
    let first = body.lines().next().unwrap_or("").trim().to_lowercase();
    let picked = ask.options.iter().find(|o| {
        !first.is_empty() && (o.id.to_lowercase() == first || o.label.to_lowercase() == first)
    });
    let note = format!("{author} answered on {url}:\n\n{}", body.trim());
    InboxBody::Answer {
        question_id: ask.id.clone(),
        text: note,
        decision: picked.map(|o| o.id.clone()).unwrap_or_default(),
        payload_json: String::new(),
    }
}

/// Answers the questions linked to the issue or pull request a
/// `github.issue.comment` event is on. Returns how many it answered.
pub async fn on_comment(core: &Core, data: &Value) -> Result<usize> {
    let s = |k: &str| data.get(k).and_then(Value::as_str).unwrap_or("");
    let number = data.get("number").and_then(Value::as_i64).unwrap_or(0);
    let body = s("body");
    if number <= 0
        || body.trim().is_empty()
        || !s("command").is_empty()
        || data.get("fromFactory").and_then(Value::as_bool) == Some(true)
    {
        return Ok(0);
    }
    let Some(repo) = repo_key(s("repo")) else {
        return Ok(0);
    };
    let links = core.store().open_ask_links(&repo, number).await?;
    if links.is_empty() {
        return Ok(0);
    }
    let author = s("author");
    if !trusted(data) {
        audit(
            core,
            format!("comment by {author} on {repo}#{number} not taken as an answer: not a member"),
            json!({ "repo": repo, "number": number }),
            json!({ "author": author, "association": s("authorAssociation"), "outcome": "ignored" }),
        )
        .await?;
        return Ok(0);
    }
    let mut n = 0;
    for l in links {
        let at = match s("url") {
            "" => l.url.as_str(),
            u => u,
        };
        match answer(core, &l.session_id, &l.ask_id, author, "github", at, body).await {
            Ok(answered) => n += usize::from(answered),
            Err(e) if crate::control::is_blocked(&e) => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// Answers the question `ask_id` with what `author`, already trusted by the
/// caller, wrote at `at` (a comment's URL, or "Slack"). False when the
/// session no longer waits on it.
pub async fn answer(
    core: &Core,
    session_id: &str,
    ask_id: &str,
    author: &str,
    via: &str,
    at: &str,
    body: &str,
) -> Result<bool> {
    let Some(ask) = pending(core, session_id).await?.filter(|a| a.id == ask_id) else {
        // Answered elsewhere: its link is done.
        core.store().mark_ask_answered(session_id, ask_id).await?;
        return Ok(false);
    };
    let origin = format!("{via}:{author}");
    crate::control::check(core, "prompt", session_id, &origin).await?;
    core.queue_inbox(session_id, answer_of(&ask, author, at, body))
        .await?;
    core.store().mark_ask_answered(session_id, ask_id).await?;
    audit(
        core,
        format!("{author} answered a question on {at}"),
        json!({ "session": session_id, "ask": ask_id }),
        json!({ "author": author, "comment": at, "outcome": "answered" }),
    )
    .await?;
    core.emit(
        ANSWERED,
        session_id,
        &json!({ "ask": ask_id, "url": at, "author": author }),
    )
    .await?;
    Ok(true)
}

/// Answers questions from forge comments for the life of the process.
pub fn start(core: &Core) -> tokio::task::JoinHandle<()> {
    let core = core.clone();
    tokio::spawn(async move {
        let mut bus = core.subscribe();
        loop {
            match bus.recv().await {
                Ok(ev) if ev.kind == crate::github::kinds::ISSUE_COMMENT => {
                    let data: Value = serde_json::from_str(&ev.data_json).unwrap_or_default();
                    if let Err(e) = on_comment(&core, &data).await {
                        tracing::warn!("forge answer: {e:#}");
                    }
                }
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => return,
            }
        }
    })
}

#[cfg(test)]
mod tests;
