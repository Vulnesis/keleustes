//! Questions and workflow runs in chat, answered from chat (docs/chat.md).
//!
//! A session's question, or a run that needs someone, is posted as one
//! thread; the issue or pull request it is about follows in the thread. A
//! reply there by a person listed in Settings answers the question and is
//! copied to the issue, which stays the record. Everyone else is ignored.
//!
//! - A reply acts with the owner's rights, so the list is the gate: an empty
//!   list means nobody. It is checked before anything is answered or written.
//! - The copy on the issue is quoted, so chat text is never a `/sf` command.
//! - Off by default, refused under the kill switch, and every outcome is on
//!   the ledger without the message text.
//!
//! [`post`] decides what goes out and [`take`] what a reply does; the
//! services below only carry messages.

pub mod config;
pub mod discord;
pub mod hooks;
pub mod post;
pub mod slack;
pub mod take;
#[cfg(test)]
mod tests;

pub use config::{App, Config, Topic};
pub use take::{Reply, take};

use crate::service::Service;
use anyhow::{Context, Result, bail};
use kls_core::github::kinds;
use kls_core::vault::connectors;
use kls_core::{Core, control};
use kls_store::audit::LedgerDraft;
use kls_store::chat::ChatThread;
use kls_vault::SecretString;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// Automation: refused while the factory is stopped.
const CALLER: &str = "chat";
/// First wait before connecting again; doubled while it keeps failing.
const RETRY: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(300);
/// A connection that lasted this long was a good one.
const STEADY: Duration = Duration::from_secs(60);

/// The thread a post is in: see [`ChatThread`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Posted {
    pub thread: String,
    pub alias: String,
}

impl From<&str> for Posted {
    fn from(thread: &str) -> Self {
        Self {
            thread: thread.into(),
            alias: String::new(),
        }
    }
}

/// A service that takes messages.
#[async_trait::async_trait]
pub trait Poster: Send + Sync {
    fn app(&self) -> App;

    /// Posts plain `text` to a thread, or starts one. Returns the thread.
    async fn post(&self, channel: &str, thread: Option<&str>, text: &str) -> Result<Posted>;

    /// How to reply, shown with the first message.
    fn how(&self) -> &'static str {
        "Reply in this thread to answer."
    }
}

/// Whether `s` is a link with nothing in it a service could read as markup.
fn plain_url(s: &str) -> bool {
    s.starts_with("https://")
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/:.-_#?=&%~+".contains(c))
}

/// The client every service is called with.
fn http() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("keleustes/", env!("CARGO_PKG_VERSION")))
        .build()?)
}

/// The fields of a connector in the vault: the one called `name`, or with
/// `None` the first that has every field in `need`.
async fn secrets(
    core: &Core,
    app: App,
    name: Option<&str>,
    need: &[&str],
) -> Result<Vec<SecretString>> {
    let provider = connectors::provider_of(app.id());
    let slot = name.map(connectors::slot);
    for m in core.store().vault_secrets().await? {
        if m.provider != provider || slot.as_ref().is_some_and(|s| *s != m.env) {
            continue;
        }
        let v = connectors::open(core, &m.id, "chat", app.id()).await?;
        let got: Vec<_> = need
            .iter()
            .filter_map(|f| connectors::field(&v, f))
            .collect();
        if got.len() == need.len() {
            return Ok(got);
        }
    }
    let named = name.map(|n| format!(" called {n}")).unwrap_or_default();
    bail!(
        "no {} connector{named} with {} in the vault (docs/chat.md)",
        app.label(),
        need.join(" and ")
    )
}

async fn poster(core: &Core, app: App) -> Result<Box<dyn Poster>> {
    Ok(match app {
        App::Slack => Box::new(slack::open(core).await?),
        App::Discord => Box::new(discord::open(core).await?),
        App::Teams | App::GoogleChat => Box::new(hooks::Hook::new(app, core, None)?),
    })
}

async fn record(core: &Core, who: &str, outcome: &str, t: Option<&ChatThread>, more: Value) {
    let d = LedgerDraft {
        kind: "chat".into(),
        actor: who.into(),
        actor_kind: if who == "keleustes" { "system" } else { "user" }.into(),
        msg: format!("chat {outcome}"),
        subject: match t {
            Some(t) => json!({ "connector": t.connector, "session": t.session_id,
                               "ask": t.ask_id, "run": t.run_id }),
            None => json!({}),
        },
        payload: json!({ "outcome": outcome, "data": more }),
        origin: "factory".into(),
        ..Default::default()
    };
    if let Err(e) = core.audit_record(d).await {
        tracing::warn!("chat audit: {e:#}");
    }
}

/// Emits that the chat connection changed state, for Settings and the log.
async fn state(core: &Core, last: &mut String, now: &str) {
    if last != now {
        *last = now.into();
        let _ = core
            .emit(kinds::CHAT, "chat", &json!({ "state": now }))
            .await;
        record(core, "keleustes", now, None, json!({})).await;
    }
}

/// Takes a reply from a connection and says in the thread what it did.
async fn heard(svc: &Service, cfg: &Config, api: &dyn Poster, channel: &str, r: Reply) {
    match take(svc, cfg, &r).await {
        Ok(Some(say)) => {
            if let Err(e) = api.post(channel, Some(&r.thread), &say).await {
                tracing::warn!("chat: {e:#}");
            }
        }
        Ok(None) => {}
        // The kill switch audits its own refusals.
        Err(e) if control::is_blocked(&e) => {}
        Err(e) => tracing::warn!("chat reply: {e:#}"),
    }
}

/// Posts what the event bus carries, for the life of the process.
async fn outbound(core: Core) {
    use tokio::sync::broadcast::error::RecvError;
    let mut bus = core.subscribe();
    loop {
        let ev = match bus.recv().await {
            Ok(ev) if post::wants(&ev.kind) => ev,
            Ok(_) | Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return,
        };
        let posted = async {
            let Some(cfg) = Config::wanted(&core).await? else {
                return Ok(());
            };
            let Some(m) = post::about(&core, &cfg, &ev).await? else {
                return Ok(());
            };
            let api = poster(&core, cfg.app).await?;
            post::send(&core, &cfg, api.as_ref(), m).await
        };
        if let Err(e) = posted.await
            && !control::is_blocked(&e)
        {
            tracing::warn!("chat: {e:#}");
            let why = json!({ "event": ev.kind, "why": format!("{e:#}") });
            record(&core, "keleustes", "not posted", None, why).await;
        }
    }
}

/// One connection, until the service ends it or Settings change (`Ok`).
async fn listen(
    svc: &Service,
    cfg: &Config,
    at: &mut discord::Session,
    last: &mut String,
) -> Result<()> {
    let core = svc.core();
    match cfg.app {
        App::Slack => slack::run(svc, cfg, &slack::open(core).await?, last).await,
        App::Discord => discord::run(svc, cfg, &discord::open(core).await?, at, last).await,
        App::Teams | App::GoogleChat => hooks::watch(core, cfg, last).await,
    }
}

/// Follows Settings for the life of the process: connected while chat
/// replies are on, reconnected when the connection drops.
async fn inbound(svc: Arc<Service>) {
    let core = svc.core().clone();
    let mut last = String::from("off");
    let mut wait = RETRY;
    let mut at = discord::Session::default();
    loop {
        let began = std::time::Instant::now();
        let now = match Config::wanted(&core).await.context("not connected") {
            Ok(None) => "off".to_string(),
            Ok(Some(cfg)) => match listen(&svc, &cfg, &mut at, &mut last).await {
                Ok(()) => String::new(),
                Err(e) => format!("not connected: {e:#}"),
            },
            Err(e) => format!("{e:#}"),
        };
        wait = match now.as_str() {
            "" | "off" => RETRY,
            _ if began.elapsed() > STEADY => RETRY,
            _ => (wait * 2).min(MAX_RETRY),
        };
        if !now.is_empty() {
            state(&core, &mut last, &now).await;
        }
        tokio::time::sleep(wait).await;
    }
}

pub fn start(svc: &Arc<Service>) {
    tokio::spawn(outbound(svc.core().clone()));
    tokio::spawn(inbound(svc.clone()));
}
