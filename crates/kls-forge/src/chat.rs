//! Questions in chat, answered from chat (docs/chat.md).
//!
//! A session's question is posted to one channel, and the issue or pull
//! request that carries it follows in the thread. A reply in that thread by
//! a person listed in Settings answers the question and is copied to the
//! issue, which stays the record. Everyone else is ignored.
//!
//! - A reply acts with the owner's rights, so the list is the gate: an empty
//!   list means nobody. It is checked before anything is read or written.
//! - The copy on the issue is quoted, so chat text is never a `/sf` command.
//! - Off by default, refused under the kill switch, and every outcome is on
//!   the ledger without the message text.

pub mod slack;
#[cfg(test)]
mod tests;

use crate::service::Service;
use crate::sync::{Authored, note_authored};
use anyhow::{Result, bail};
use kls_core::github::{kinds, settings};
use kls_core::{Core, ask_links, control};
use kls_store::audit::LedgerDraft;
use kls_store::belai::PendingAsk;
use kls_store::chat::ChatThread;
use serde_json::{Value, json};
use slack::Slack;
use std::collections::BTreeMap;

const SLACK: &str = "slack";
/// Automation: refused while the factory is stopped.
const CALLER: &str = "chat";
/// Longest reply taken, in characters.
const MAX_TEXT: usize = 4000;

/// The `chat.*` settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub channel: String,
    /// Chat user id to the name shown on the forge.
    pub people: BTreeMap<String, String>,
}

/// `U012AB3CD=Ana, U045EF6GH=Bo`.
pub fn people(s: &str) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for p in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (id, name) = p.split_once('=').unwrap_or((p, ""));
        let (id, name) = (id.trim(), name.trim());
        let ok = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric());
        if !ok || name.is_empty() || name.chars().any(char::is_control) {
            bail!("{p:?}: write <user id>=<name>, separated by commas");
        }
        out.insert(id.into(), name.into());
    }
    Ok(out)
}

impl Config {
    /// `None` while chat replies are off.
    pub async fn wanted(core: &Core) -> Result<Option<Self>> {
        let get = async |k: &str| -> Result<String> {
            let v = core.store().setting(k).await?.unwrap_or_default();
            Ok(v.trim().to_string())
        };
        if get(settings::CHAT_REPLIES).await? != "on" {
            return Ok(None);
        }
        let channel = get(settings::CHAT_CHANNEL).await?;
        if channel.is_empty() {
            bail!("{} is not set", settings::CHAT_CHANNEL);
        }
        Ok(Some(Self {
            channel,
            people: people(&get(settings::CHAT_PEOPLE).await?)?,
        }))
    }
}

/// A message someone wrote in a thread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reply {
    pub channel: String,
    pub thread: String,
    pub message: String,
    pub user: String,
    pub text: String,
}

async fn record(core: &Core, who: &str, outcome: &str, t: Option<&ChatThread>, more: Value) {
    let d = LedgerDraft {
        kind: "chat".into(),
        actor: who.into(),
        actor_kind: if who == "keleustes" { "system" } else { "user" }.into(),
        msg: format!("chat {outcome}"),
        subject: json!({ "session": t.map(|t| &t.session_id), "ask": t.map(|t| &t.ask_id) }),
        payload: json!({ "outcome": outcome, "data": more }),
        origin: "factory".into(),
        ..Default::default()
    };
    if let Err(e) = core.audit_record(d).await {
        tracing::warn!("chat audit: {e:#}");
    }
}

fn question(ask: &PendingAsk, session: &kls_store::sessions::Session) -> String {
    let cut = |s: &str, n: usize| s.chars().take(n).collect::<String>();
    let mut out = format!(
        "*Question* in {}\n",
        slack::escape(&cut(&session.repo, 200))
    );
    out.push_str(&slack::escape(&cut(&ask.title, 2000)));
    for o in ask.options.iter().take(20) {
        out.push_str(&format!("\n• {}", slack::escape(&cut(&o.label, 200))));
    }
    out.push_str("\n_Reply in this thread to answer._");
    out
}

/// Posts the question `ask_id` of a session, once.
pub async fn post_question(
    core: &Core,
    cfg: &Config,
    api: &Slack,
    session_id: &str,
    ask_id: &str,
) -> Result<()> {
    let store = core.store();
    if store.chat_thread_of(session_id, ask_id).await?.is_some() {
        return Ok(());
    }
    let Some(ask) = ask_links::pending(core, session_id)
        .await?
        .filter(|a| a.id == ask_id)
    else {
        return Ok(());
    };
    let Some(s) = store.session(session_id).await? else {
        return Ok(());
    };
    control::check(core, "chat", session_id, "chat:question").await?;
    let thread = api.post(&cfg.channel, None, &question(&ask, &s)).await?;
    let t = ChatThread {
        connector: SLACK.into(),
        channel: cfg.channel.clone(),
        thread,
        session_id: session_id.into(),
        ask_id: ask_id.into(),
        ..Default::default()
    };
    store.add_chat_thread(&t).await?;
    record(core, "keleustes", "question posted", Some(&t), json!({})).await;
    if let Some(l) = store.ask_link(session_id, ask_id).await? {
        post_link(core, api, session_id, ask_id, &l.url).await?;
    }
    Ok(())
}

/// Shows the issue or pull request of a question in its thread.
pub async fn post_link(
    core: &Core,
    api: &Slack,
    session_id: &str,
    ask_id: &str,
    url: &str,
) -> Result<()> {
    let Some(t) = core.store().chat_thread_of(session_id, ask_id).await? else {
        return Ok(());
    };
    if t.url == url {
        return Ok(());
    }
    control::check(core, "chat", session_id, "chat:link").await?;
    api.post(&t.channel, Some(&t.thread), &slack::escape(url))
        .await?;
    core.store().set_chat_thread_url(&t, url).await
}

/// `<name> wrote in Slack:` and the text, quoted.
fn copied(name: &str, text: &str) -> String {
    let quoted: Vec<String> = text.lines().map(|l| format!("> {l}")).collect();
    format!("{name} wrote in Slack:\n\n{}", quoted.join("\n"))
}

/// Copies a reply to the issue. While the question is open the copy counts
/// as Keleustes' own, or the poller would answer it a second time.
async fn copy(svc: &Service, url: &str, name: &str, text: &str, open: bool) -> Result<String> {
    let (host, repo, number) = ask_links::parse_url(url)?;
    let want = if host == "github.com" {
        repo
    } else {
        format!("{host}/{repo}")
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
    let v = c
        .api()
        .comment(&c, &key, number, &copied(name, text), CALLER)
        .await?;
    if open {
        let id = v["id"].as_i64().unwrap_or(0);
        note_authored(&c, &key, Authored::Comment, id, CALLER).await;
    }
    Ok(v["html_url"].as_str().unwrap_or(url).to_string())
}

/// Takes one reply. Returns what to say in the thread, if anything.
pub async fn take(svc: &Service, cfg: &Config, r: &Reply) -> Result<Option<String>> {
    let core = svc.core();
    let store = core.store();
    let text = r.text.trim();
    if r.channel != cfg.channel || text.is_empty() {
        return Ok(None);
    }
    let Some(t) = store.chat_thread(SLACK, &r.channel, &r.thread).await? else {
        return Ok(None);
    };
    if !store.take_chat_reply(SLACK, &r.channel, &r.message).await? {
        return Ok(None);
    }
    let Some(name) = cfg.people.get(&r.user) else {
        let who = format!("slack:{}", r.user);
        record(core, &who, "reply ignored: not listed", Some(&t), json!({})).await;
        return Ok(None);
    };
    if text.chars().count() > MAX_TEXT {
        return Ok(Some(format!("Too long: at most {MAX_TEXT} characters.")));
    }
    let who = format!("{name} (slack:{})", r.user);
    control::check(core, "chat", &t.session_id, &who).await?;
    let url = match store.ask_link(&t.session_id, &t.ask_id).await? {
        Some(l) => l.url,
        None => t.url.clone(),
    };
    let open = ask_links::pending(core, &t.session_id)
        .await?
        .is_some_and(|a| a.id == t.ask_id);
    let answered = open
        && ask_links::answer(core, &t.session_id, &t.ask_id, name, "slack", "Slack", text).await?;
    let copy = match url.as_str() {
        "" => Ok(String::new()),
        u => copy(svc, u, name, text, answered).await,
    };
    let (outcome, say) = match (answered, &copy) {
        (true, Ok(_)) => ("reply answered the question", "Answered.".to_string()),
        (true, Err(e)) => (
            "reply answered the question, not copied",
            format!("Answered, but not copied to the issue: {e:#}"),
        ),
        (false, Ok(u)) if u.is_empty() => (
            "reply not used: no longer asked",
            "This question is no longer open.".into(),
        ),
        (false, Ok(u)) => ("reply copied", format!("Added to {u}")),
        (false, Err(e)) => ("reply not copied", format!("Not added to the issue: {e:#}")),
    };
    record(
        core,
        &who,
        outcome,
        Some(&t),
        json!({ "comment": copy.as_ref().ok() }),
    )
    .await;
    Ok(Some(slack::escape(&say)))
}

/// Handles one event of the bus.
pub async fn on_event(core: &Core, cfg: &Config, api: &Slack, ev: &kls_store::Event) -> Result<()> {
    let data: Value = serde_json::from_str(&ev.data_json).unwrap_or_default();
    match ev.kind.as_str() {
        kls_core::belai::kinds::SESSION_EXTRAS => match data["ask"].as_str() {
            Some(ask) => post_question(core, cfg, api, &ev.subject, ask).await,
            None => Ok(()),
        },
        ask_links::LINKED => {
            let s = |k: &str| data[k].as_str().unwrap_or("");
            post_link(core, api, &ev.subject, s("askId"), s("url")).await
        }
        _ => Ok(()),
    }
}

/// Emits that the chat connection changed state, for Settings and the log.
async fn state(core: &Core, last: &mut String, now: &str) {
    if last != now {
        *last = now.into();
        let _ = core
            .emit(kinds::CHAT, SLACK, &json!({ "state": now }))
            .await;
        record(core, "keleustes", now, None, json!({})).await;
    }
}

/// Follows Settings for the life of the process: connected while chat
/// replies are on, reconnected when the connection drops.
pub fn start(svc: &std::sync::Arc<Service>) {
    let svc = svc.clone();
    tokio::spawn(async move {
        let core = svc.core().clone();
        let mut last = String::from("off");
        let mut wait = slack::RETRY;
        loop {
            let began = std::time::Instant::now();
            let now = match Config::wanted(&core).await {
                Ok(None) => "off".to_string(),
                Ok(Some(cfg)) => match slack::open(&core).await {
                    Ok(api) => match slack::run(&svc, &cfg, &api, &mut last).await {
                        Ok(()) => "reconnecting".into(),
                        Err(e) => format!("disconnected: {e:#}"),
                    },
                    Err(e) => format!("not connected: {e:#}"),
                },
                Err(e) => format!("not connected: {e:#}"),
            };
            if now != "reconnecting" {
                state(&core, &mut last, &now).await;
            }
            wait = if began.elapsed() > slack::STEADY {
                slack::RETRY
            } else {
                (wait * 2).min(slack::MAX_RETRY)
            };
            tokio::time::sleep(wait).await;
        }
    });
}
