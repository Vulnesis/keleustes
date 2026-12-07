//! What a reply does.

use super::{App, CALLER, Config, record};
use crate::service::Service;
use crate::sync::{Authored, note_authored};
use anyhow::{Context, Result, bail};
use kls_core::{ask_links, control};
use serde_json::json;

/// Longest reply taken, in characters.
const MAX_TEXT: usize = 4000;

/// A message someone wrote in a thread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reply {
    /// `None` when the service's thread ids are unique on their own.
    pub channel: Option<String>,
    pub thread: String,
    /// Unique on the service.
    pub message: String,
    pub user: String,
    pub text: String,
}

/// `(host, repository path, number)` of an issue, pull or merge request.
pub fn target(url: &str) -> Option<(String, String, i64)> {
    let rest = url.trim().strip_prefix("https://")?;
    let rest = rest.split(['#', '?']).next()?.trim_end_matches('/');
    let (host, path) = rest.split_once('/')?;
    let mut parts: Vec<&str> = path.split('/').collect();
    let n = parts.pop()?.parse().ok().filter(|n: &i64| *n > 0)?;
    if !matches!(parts.pop()?, "issues" | "pull" | "pulls" | "merge_requests") {
        return None;
    }
    if parts.last() == Some(&"-") {
        parts.pop();
    }
    let named = parts.len() >= 2 && parts.iter().all(|p| !p.is_empty());
    named.then(|| (host.to_ascii_lowercase(), parts.join("/"), n))
}

/// `<name> wrote in Slack:` and the text, quoted.
fn copied(app: App, name: &str, text: &str) -> String {
    let quoted: Vec<String> = text.lines().map(|l| format!("> {l}")).collect();
    format!("{name} wrote in {}:\n\n{}", app.label(), quoted.join("\n"))
}

/// Comments on the issue. A copy of an answer counts as Keleustes' own, or
/// the poller would act on it a second time.
async fn copy(svc: &Service, url: &str, body: &str, own: bool) -> Result<String> {
    let (host, path, number) = target(url).context("not an issue or pull request")?;
    let want = match host.as_str() {
        "github.com" => path,
        _ => format!("{host}/{path}"),
    };
    let managed = svc.core().store().gh_managed_repos().await?;
    let Some(key) = managed
        .into_iter()
        .map(|r| r.full_name)
        .find(|k| k.eq_ignore_ascii_case(&want))
    else {
        bail!("{want} is not a managed repository");
    };
    let c = svc.client_for(&key).await?;
    let v = c.api().comment(&c, &key, number, body, CALLER).await?;
    if own {
        let id = v["id"].as_i64().unwrap_or(0);
        note_authored(&c, &key, Authored::Comment, id, CALLER).await;
    }
    Ok(match v["html_url"].as_str() {
        Some(u) if !u.is_empty() => u.into(),
        _ => url.into(),
    })
}

/// Takes one reply. Returns what to say in the thread, if anything.
pub async fn take(svc: &Service, cfg: &Config, r: &Reply) -> Result<Option<String>> {
    let core = svc.core();
    let store = core.store();
    let app = cfg.app;
    let text = r.text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let Some(t) = store
        .chat_thread(app.id(), r.channel.as_deref(), &r.thread)
        .await?
    else {
        return Ok(None);
    };
    if !store.take_chat_reply(app.id(), &r.message).await? {
        return Ok(None);
    }
    let Some(name) = cfg.people.get(&r.user) else {
        let who = format!("{}:{}", app.id(), r.user);
        record(core, &who, "reply ignored: not listed", Some(&t), json!({})).await;
        return Ok(None);
    };
    if text.chars().count() > MAX_TEXT {
        return Ok(Some(format!("Too long: at most {MAX_TEXT} characters.")));
    }
    let who = format!("{name} ({}:{})", app.id(), r.user);
    let subject = match t.run_id.as_str() {
        "" => &t.session_id,
        run => run,
    };
    control::check(core, "chat", subject, &who).await?;
    let (mut url, mut answered) = (t.url.clone(), false);
    if t.run_id.is_empty() {
        if let Some(l) = store.ask_link(&t.session_id, &t.ask_id).await? {
            url = l.url;
        }
        answered = ask_links::answer(
            core,
            &t.session_id,
            &t.ask_id,
            name,
            app.id(),
            app.label(),
            text,
        )
        .await?;
    }
    let copy = match url.as_str() {
        "" => Ok(String::new()),
        u => copy(svc, u, &copied(app, name, text), answered).await,
    };
    let (outcome, say) = match (answered, &copy) {
        (true, Ok(_)) => ("reply answered the question", "Answered.".to_string()),
        (true, Err(e)) => (
            "reply answered the question, not copied",
            format!("Answered, but not copied to the issue: {e:#}"),
        ),
        (false, Ok(u)) if u.is_empty() && t.run_id.is_empty() => (
            "reply not used: no longer asked",
            "This question is no longer open.".into(),
        ),
        (false, Ok(u)) if u.is_empty() => (
            "reply not used: no issue",
            "Not used: this run has no issue or pull request yet.".into(),
        ),
        (false, Ok(u)) => ("reply copied", format!("Added to {u}")),
        (false, Err(e)) => ("reply not copied", format!("Not added to the issue: {e:#}")),
    };
    let more = json!({ "comment": copy.as_ref().ok() });
    record(core, &who, outcome, Some(&t), more).await;
    Ok(Some(say))
}
