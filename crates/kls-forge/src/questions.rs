//! Questions filed as issues by Keleustes (docs/checkpoints.md), for a
//! session that cannot open one itself. Asked for by a person
//! (`keleustes checkpoint file`), or done for every question that waits
//! when Settings say so. Off by default: everyone who can read the
//! repository can read the question.
//!
//! The issue is linked like any other, so a member's comment answers, and
//! it is closed once the session no longer waits.

use crate::forge::api::IssueEdit;
use crate::service::Service;
use crate::sync::{Authored, FACTORY_MARKER, note_authored};
use anyhow::{Context, Result, bail};
use kls_core::github::settings;
use kls_core::{Core, ask_links, control};
use kls_store::ask_links::AskLink;
use kls_store::belai::PendingAsk;
use kls_store::github::GhRepo;
use kls_store::{now_ms, sessions::SessionQuery};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// Automation: refused while the factory is stopped.
const CALLER: &str = "questions";
const EVERY: Duration = Duration::from_secs(30);
/// The session's own time to link an issue, and a person's to answer.
const GRACE_MS: i64 = 2 * 60_000;
const PER_HOUR: usize = 10;
const HOUR_MS: i64 = 3_600_000;

/// [`AskLink::source`] while the issue we opened is open, and after.
const OPENED: &str = "keleustes";
const CLOSED: &str = "keleustes_closed";

/// The managed repository a session works in.
async fn repo_of(core: &Core, session_repo: &str) -> Result<GhRepo> {
    let Some(want) = ask_links::repo_key(session_repo) else {
        bail!("the session has no repository");
    };
    let mut found = core.store().gh_managed_repos().await?;
    found.retain(|r| ask_links::repo_key(&r.full_name).as_deref() == Some(want.as_str()));
    match found.len() {
        0 => bail!("{want} is not a managed repository"),
        1 => Ok(found.remove(0)),
        _ => bail!("{want} is managed on more than one forge"),
    }
}

fn line(s: &str, max: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = s.chars().take(max).collect();
    if out.len() < s.len() {
        out.push('…');
    }
    // Names in a question must not call people.
    out.replace('@', "@\u{200b}")
}

fn body(ask: &PendingAsk) -> String {
    let mut b = String::from("A session is waiting on this question:\n\n");
    for l in ask.title.lines().take(60) {
        b.push_str(&format!("> {}\n", line(l, 500)));
    }
    if !ask.options.is_empty() {
        b.push_str("\nOptions:\n\n");
        for o in ask.options.iter().take(20) {
            b.push_str(&format!("- {}\n", line(&o.label, 200)));
        }
    }
    b.push_str(
        "\nAn owner, member or collaborator answers by commenting here. An option on the first \
         line picks it. Keleustes closes this issue when the question is answered.\n\n",
    );
    b.push_str(FACTORY_MARKER);
    b.push_str("question -->");
    b
}

/// Opens an issue for the question `ask_id`, unless it is linked already.
pub async fn file(svc: &Service, session: &str, ask_id: &str, caller: &str) -> Result<AskLink> {
    let core = svc.core();
    let store = core.store();
    if let Some(l) = store.ask_link(session, ask_id).await? {
        return Ok(l);
    }
    let s = store.session(session).await?.context("no such session")?;
    let ask = ask_links::pending(core, session).await?;
    let Some(ask) = ask.filter(|a| a.id == ask_id && s.is_open()) else {
        bail!("the session is not waiting on question {ask_id}");
    };
    let repo = repo_of(core, &s.repo).await?.full_name;
    let c = svc.client_for(&repo).await?;
    let first = ask.title.lines().next().unwrap_or("");
    let title = format!("Question: {}", line(first, 100));
    let v = c
        .api()
        .create_issue(&c, &repo, &title, &body(&ask), &[], caller)
        .await?;
    let n = ["number", "iid"].iter().find_map(|k| v[*k].as_i64());
    let url = ["html_url", "web_url"].iter().find_map(|k| v[*k].as_str());
    let (n, url) = n
        .zip(url)
        .context("the forge did not say which issue it opened")?;
    note_authored(&c, &repo, Authored::Issue, n, CALLER).await;
    ask_links::link(core, session, ask_id, url, OPENED).await
}

/// Opens an issue for `ask_id`, whichever open session waits on it.
pub async fn file_ask(svc: &Service, ask_id: &str, caller: &str) -> Result<AskLink> {
    match ask_links::session_of(svc.core(), ask_id).await? {
        Some(s) => file(svc, &s, ask_id, caller).await,
        None => bail!("no open session is waiting on question {ask_id}"),
    }
}

/// What the sweep remembers between rounds.
#[derive(Default)]
pub struct Seen {
    /// (session, ask) to when it was first seen; `None` once tried.
    asks: HashMap<(String, String), Option<i64>>,
    filed: Vec<i64>,
}

/// Files the questions that have waited long enough.
async fn file_due(svc: &Service, seen: &mut Seen, now: i64) -> Result<()> {
    let core = svc.core();
    let store = core.store();
    let mode = store.setting(settings::QUESTIONS).await?;
    let private_only = match mode.as_deref().map(str::trim) {
        Some("on") => false,
        Some("private") => true,
        _ => {
            seen.asks.clear();
            return Ok(());
        }
    };
    let q = SessionQuery {
        open_only: true,
        limit: 500,
        ..Default::default()
    };
    let mut waiting = HashMap::new();
    for s in store.sessions(&q).await? {
        if let Some(a) = ask_links::pending(core, &s.id).await? {
            let key = (s.id.clone(), a.id);
            let at = seen.asks.get(&key).copied().unwrap_or(Some(now));
            waiting.insert(key, (at, s.repo));
        }
    }
    seen.asks = waiting.iter().map(|(k, v)| (k.clone(), v.0)).collect();
    seen.filed.retain(|at| now - at < HOUR_MS);
    for (key, (at, repo)) in waiting {
        if at.is_none_or(|at| now - at < GRACE_MS) || seen.filed.len() >= PER_HOUR {
            continue;
        }
        if store.ask_link(&key.0, &key.1).await?.is_some() {
            continue;
        }
        // Not a managed repository, or one whose visibility rules it out.
        let allowed = repo_of(core, &repo).await;
        if !allowed.is_ok_and(|r| !private_only || r.visibility == "private") {
            continue;
        }
        if !control::state(core).await?.mode.running() {
            return Ok(());
        }
        seen.asks.insert(key.clone(), None);
        seen.filed.push(now);
        if let Err(e) = file(svc, &key.0, &key.1, CALLER).await {
            tracing::warn!("question {} not filed: {e:#}", key.1);
        }
    }
    Ok(())
}

/// Closes the issues we opened whose session no longer waits.
async fn close_done(svc: &Service) -> Result<()> {
    let core = svc.core();
    for l in core.store().ask_links_from(OPENED).await? {
        let open = match core.store().session(&l.session_id).await? {
            Some(s) => s.is_open(),
            None => false,
        };
        let ask = ask_links::pending(core, &l.session_id).await?;
        if open && l.answered_at == 0 && ask.is_some_and(|a| a.id == l.ask_id) {
            continue;
        }
        if !control::state(core).await?.mode.running() {
            return Ok(());
        }
        let closed = async {
            let repo = repo_of(core, &l.repo).await?.full_name;
            let c = svc.client_for(&repo).await?;
            let e = IssueEdit {
                state: Some("closed".into()),
                ..Default::default()
            };
            c.api().update_issue(&c, &repo, l.number, &e, CALLER).await
        };
        if let Err(e) = closed.await {
            tracing::warn!("{} not closed: {e:#}", l.url);
        }
        // Tried once: an issue someone deleted must not be tried for ever.
        let done = AskLink {
            source: CLOSED.into(),
            ..l
        };
        core.store().put_ask_link(&done).await?;
    }
    Ok(())
}

pub async fn sweep(svc: &Service, seen: &mut Seen, now: i64) -> Result<()> {
    close_done(svc).await?;
    file_due(svc, seen, now).await
}

pub fn start(svc: &Arc<Service>) {
    let svc = svc.clone();
    tokio::spawn(async move {
        let mut seen = Seen::default();
        loop {
            tokio::time::sleep(EVERY).await;
            if let Err(e) = sweep(&svc, &mut seen, now_ms()).await {
                tracing::warn!("questions on the forge: {e:#}");
            }
        }
    });
}

#[cfg(test)]
mod tests;
