//! What is posted: a session's question, what happens to a run, and the
//! issue or pull request either is about.

use super::{Config, Poster, Topic, record};
use anyhow::Result;
use kls_core::audit::{config::Effective, notify};
use kls_core::engine::kinds as run;
use kls_core::{Core, ask_links, belai, control};
use kls_store::chat::ChatThread;
use serde_json::{Value, json};

/// Most characters of any one part of a message.
const PART: usize = 1500;

/// One thing to post.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Question {
        session: String,
        ask: String,
        text: String,
    },
    /// The issue of a question already posted.
    AskLink {
        session: String,
        ask: String,
        url: String,
    },
    Run {
        run: String,
        topic: Topic,
        /// Starts the thread, when there is none yet.
        head: String,
        text: String,
    },
    /// An issue or pull request a run already posted opened.
    RunLink { run: String, url: String },
}

/// Whether events of this kind can post something.
pub fn wants(kind: &str) -> bool {
    matches!(
        kind,
        belai::kinds::SESSION_EXTRAS
            | ask_links::LINKED
            | run::APPROVAL_REQUESTED
            | run::RUN_NOTIFY
            | run::RUN_FINISHED
            | run::RUN_STEP
    )
}

fn cut(s: &str) -> String {
    let mut out: String = s.trim().chars().take(PART).collect();
    if out.len() < s.trim().len() {
        out.push('…');
    }
    out
}

async fn question(core: &Core, session: &str, ask_id: &str) -> Result<Option<Message>> {
    let pending = ask_links::pending(core, session).await?;
    let Some(ask) = pending.filter(|a| a.id == ask_id) else {
        return Ok(None);
    };
    let Some(s) = core.store().session(session).await? else {
        return Ok(None);
    };
    let place = if s.repo.is_empty() { &s.title } else { &s.repo };
    let mut text = format!("Question in {}\n{}", cut(place), cut(&ask.title));
    for o in ask.options.iter().take(20) {
        let label: String = o.label.chars().take(200).collect();
        text.push_str(&format!("\n• {label}"));
    }
    Ok(Some(Message::Question {
        session: session.into(),
        ask: ask_id.into(),
        text,
    }))
}

/// The issue or pull request a step opened or worked on.
fn step_url(details: &str) -> Option<String> {
    let d: Value = serde_json::from_str(details).ok()?;
    let url = d["url"].as_str()?.split('#').next()?.to_string();
    super::take::target(&url).map(|_| url)
}

/// What `ev` should post, before anything is sent or opened.
pub async fn about(core: &Core, cfg: &Config, ev: &kls_store::Event) -> Result<Option<Message>> {
    let store = core.store();
    let app = cfg.app.id();
    let data: Value = serde_json::from_str(&ev.data_json).unwrap_or_default();
    let s = |k: &str| data[k].as_str().unwrap_or("");
    let (id, topic, text) = match ev.kind.as_str() {
        belai::kinds::SESSION_EXTRAS => {
            let ask = s("ask");
            let posted = store.chat_thread_of_ask(app, &ev.subject, ask).await?;
            if ask.is_empty() || posted.is_some() || cfg.channel_for(Topic::Question).is_none() {
                return Ok(None);
            }
            return question(core, &ev.subject, ask).await;
        }
        ask_links::LINKED => {
            let t = store
                .chat_thread_of_ask(app, &ev.subject, s("askId"))
                .await?;
            return Ok(t.filter(|t| t.url != s("url")).map(|_| Message::AskLink {
                session: ev.subject.clone(),
                ask: s("askId").into(),
                url: s("url").into(),
            }));
        }
        run::RUN_STEP => {
            if s("status") != "succeeded"
                || store.chat_thread_of_run(app, &ev.subject).await?.is_none()
            {
                return Ok(None);
            }
            let steps = store.run_steps(&ev.subject).await?;
            let step = steps.iter().find(|x| x.id == s("stepId"));
            return Ok(step
                .and_then(|x| step_url(&x.details_json))
                .map(|url| Message::RunLink {
                    run: ev.subject.clone(),
                    url,
                }));
        }
        run::APPROVAL_REQUESTED => (
            s("runId").to_string(),
            Topic::Approval,
            format!("Waiting for approval in Keleustes: {}", cut(s("title"))),
        ),
        run::RUN_NOTIFY => (ev.subject.clone(), Topic::Notify, cut(s("message"))),
        run::RUN_FINISHED if s("status") == "failed" => (
            ev.subject.clone(),
            Topic::Failed,
            format!("Failed: {}", cut(s("reason"))),
        ),
        run::RUN_FINISHED => (
            ev.subject.clone(),
            Topic::Finished,
            match s("reason") {
                "" => format!("Finished: {}", s("status")),
                why => format!("Finished: {} ({})", s("status"), cut(why)),
            },
        ),
        _ => return Ok(None),
    };
    let Some(r) = store.run(&id).await?.filter(|r| !r.dry_run) else {
        return Ok(None);
    };
    let off = cfg.routes.get(&topic) == Some(&None);
    let threaded = store.chat_thread_of_run(app, &id).await?.is_some();
    if off || (!threaded && cfg.channel_for(topic).is_none()) {
        return Ok(None);
    }
    let name = match store.workflow(&r.workflow_id).await? {
        Some(w) => w.name,
        None => r.workflow_id.clone(),
    };
    let place = match r.repo.as_str() {
        "" => String::new(),
        repo => format!(" in {repo}"),
    };
    Ok(Some(Message::Run {
        run: id,
        topic,
        head: cut(&format!("Run of {name}{place}")),
        text,
    }))
}

/// Posts a message, and remembers the thread it started.
pub async fn send(core: &Core, cfg: &Config, api: &dyn Poster, m: Message) -> Result<()> {
    let store = core.store();
    let app = cfg.app.id();
    match m {
        Message::Question { session, ask, text } => {
            let Some(channel) = cfg.channel_for(Topic::Question) else {
                return Ok(());
            };
            control::check(core, "chat", &session, "chat:question").await?;
            let text = format!("{text}\n\n{}", api.how());
            let at = api.post(channel, None, &text).await?;
            let t = ChatThread {
                connector: app.into(),
                channel: channel.into(),
                thread: at.thread,
                alias: at.alias,
                session_id: session,
                ask_id: ask,
                ..Default::default()
            };
            store.add_chat_thread(&t).await?;
            record(core, "keleustes", "question posted", Some(&t), json!({})).await;
            match store.ask_link(&t.session_id, &t.ask_id).await? {
                Some(l) => link(core, api, &t, &l.url).await,
                None => Ok(()),
            }
        }
        Message::AskLink { session, ask, url } => {
            control::check(core, "chat", &session, "chat:link").await?;
            match store.chat_thread_of_ask(app, &session, &ask).await? {
                Some(t) => link(core, api, &t, &url).await,
                None => Ok(()),
            }
        }
        Message::RunLink { run, url } => {
            control::check(core, "chat", &run, "chat:link").await?;
            match store.chat_thread_of_run(app, &run).await? {
                Some(t) => link(core, api, &t, &url).await,
                None => Ok(()),
            }
        }
        Message::Run {
            run,
            topic,
            head,
            text,
        } => {
            if !topic.urgent() {
                let eff = Effective::load(core).await?;
                if notify::quiet_now(&eff, kls_store::now_ms()) {
                    return Ok(());
                }
            }
            control::check(core, "chat", &run, "chat:run").await?;
            if let Some(t) = store.chat_thread_of_run(app, &run).await? {
                api.post(&t.channel, Some(&t.thread), &text).await?;
                record(core, "keleustes", "run update posted", Some(&t), json!({})).await;
                return Ok(());
            }
            let Some(channel) = cfg.channel_for(topic) else {
                return Ok(());
            };
            let at = api.post(channel, None, &format!("{head}\n{text}")).await?;
            let t = ChatThread {
                connector: app.into(),
                channel: channel.into(),
                thread: at.thread,
                alias: at.alias,
                run_id: run,
                ..Default::default()
            };
            store.add_chat_thread(&t).await?;
            record(core, "keleustes", "run posted", Some(&t), json!({})).await;
            // What it opened before anyone had to look.
            let mut urls = Vec::new();
            for s in store.run_steps(&t.run_id).await? {
                if let Some(u) = step_url(&s.details_json)
                    && !urls.contains(&u)
                {
                    urls.push(u);
                }
            }
            for u in urls.iter().take(10) {
                let t = store
                    .chat_thread_of_run(app, &t.run_id)
                    .await?
                    .unwrap_or(t.clone());
                link(core, api, &t, u).await?;
            }
            Ok(())
        }
    }
}

/// Shows `url` in the thread. Replies go to a run's issue rather than to
/// one of its pull requests.
async fn link(core: &Core, api: &dyn Poster, t: &ChatThread, url: &str) -> Result<()> {
    if t.url == url {
        return Ok(());
    }
    api.post(&t.channel, Some(&t.thread), url).await?;
    let issue = |u: &str| u.contains("/issues/");
    if t.run_id.is_empty() || t.url.is_empty() || (issue(url) && !issue(&t.url)) {
        core.store().set_chat_thread_url(t, url).await?;
    }
    Ok(())
}
