//! What every harness session keeps, however it runs: its transcript, its
//! state in the store, its inbox and its place in the audit log.

use crate::launch::Launch;
use crate::profile::Profile;
use anyhow::Result;
use kls_core::Core;
use kls_core::attachments::AttachmentRef;
use kls_core::belai::{Accepts, ExtrasUpdate, ModelUsage, PendingAsk, SessionHarness};
use kls_core::harness::{clean_block, clean_line, kinds};
use kls_store::now_ms;
use kls_store::sessions::{Entry, InboxItem, Session};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

const MAX_PROMPT: usize = 100 * 1024;
const MAX_QUEUE: usize = 16;

/// Why a session must end now.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum End {
    #[default]
    No,
    /// Keleustes closes.
    Closing,
    /// The factory was stopped, or the machine's node revoked.
    Halted,
}

/// How a session runs its harness.
#[derive(Clone, Copy)]
pub enum How {
    /// A process per prompt, its JSON output read.
    Json(&'static Profile),
    /// Its own window in a terminal, for the life of the session.
    Terminal(&'static Launch),
}

pub struct Start {
    pub id: String,
    pub dispatch_id: String,
    pub harness: String,
    pub name: String,
    pub how: How,
    /// The flags of the chosen mode, in a terminal, and then its options.
    pub flags: Vec<String>,
    /// The arguments its chosen options add, checked against the catalog.
    pub extra: Vec<String>,
    pub bin: PathBuf,
    pub pre: Vec<String>,
    pub version: String,
    pub cwd: PathBuf,
    pub prompt: String,
    pub mode: String,
    pub model: String,
    /// A native session to go on with.
    pub resume: String,
    pub trusted: bool,
    pub card_id: String,
    pub run_id: String,
    pub repo: String,
    pub branch: String,
}

/// A prompt fit to hand over, or why not. One that a harness would read as a
/// command of its own is refused, as belai does.
pub fn check_prompt(text: &str) -> Result<String, String> {
    if text.len() > MAX_PROMPT {
        return Err("the prompt is too long".into());
    }
    let text = clean_block(text, MAX_PROMPT).trim().to_string();
    if text.is_empty() {
        return Err("the prompt is empty".into());
    }
    if text.starts_with(['/', '!', '#']) {
        return Err("a prompt cannot start with /, ! or #".into());
    }
    Ok(text)
}

/// A prompt from the inbox, when `waiting` others are queued already.
pub fn queued(text: &str, files: &[AttachmentRef], waiting: usize) -> Result<String, String> {
    if !files.is_empty() {
        return Err("files need belai".into());
    }
    if waiting >= MAX_QUEUE {
        return Err("too many prompts wait already".into());
    }
    check_prompt(text)
}

pub fn hash(prompt: &str) -> String {
    hex::encode(Sha256::digest(prompt.as_bytes()))
}

/// Adds `b` to `a`, `sign` times, never below nothing.
pub fn add(a: &mut ModelUsage, b: &ModelUsage, sign: i64) {
    let f = |x: &mut i64, y: i64| *x = (*x + sign * y).max(0);
    f(&mut a.input_tokens, b.input_tokens);
    f(&mut a.output_tokens, b.output_tokens);
    f(&mut a.cache_read_tokens, b.cache_read_tokens);
    f(&mut a.cache_write_tokens, b.cache_write_tokens);
    a.cost_usd = (a.cost_usd + sign as f64 * b.cost_usd).max(0.0);
}

/// What `Book::save` says of the moment.
pub struct Now {
    pub state: &'static str,
    pub ask: Option<PendingAsk>,
    /// It takes answers to what it asks.
    pub answers: bool,
    /// "json", "native" or "screen" (`SessionHarness::transcript_source`).
    pub source: &'static str,
}

pub struct Book {
    pub core: Core,
    pub node: String,
    pub s: Start,
    /// The harness's own id for the session.
    pub native: String,
    pub model: String,
    pub usage: Vec<ModelUsage>,
    /// The last prompt ended in an error, or was refused.
    failed: bool,
    started_at: i64,
    next: i64,
    inbox_seen: i64,
}

impl Book {
    /// A workflow's session is over once there is nothing left to do: its
    /// step waits for the end. Why it ends; None for a person's session,
    /// which waits for more.
    pub fn over(&self) -> Option<&'static str> {
        let why = if self.failed { "error" } else { "completed" };
        (!self.s.run_id.is_empty()).then_some(why)
    }

    pub fn new(core: Core, node: String, s: Start, native: String) -> Self {
        Self {
            core,
            node,
            native,
            model: s.model.clone(),
            usage: Vec::new(),
            failed: false,
            started_at: now_ms(),
            next: 0,
            inbox_seen: 0,
            s,
        }
    }

    pub async fn end(&self, reason: &str) -> Result<()> {
        let cause = match reason {
            "user_stop" => "owner",
            "host_shutdown" => "Keleustes closed",
            r => r,
        };
        self.core
            .session_end(&self.node, &self.s.id, now_ms(), reason)
            .await?;
        self.audit(
            kinds::HARNESS_STOPPED,
            "harness session ended",
            json!({"reason": cause}),
        )
        .await
    }

    /// What was queued for the session since the last look.
    pub async fn news(&mut self) -> Result<Vec<InboxItem>> {
        let store = self.core.store().clone();
        let new = store.inbox_unacked_after(&self.s.id, self.inbox_seen);
        let new = new.await?;
        for i in &new {
            self.inbox_seen = i.seq;
            self.core.inbox_delivered(&self.s.id, i.seq).await?;
        }
        Ok(new)
    }

    pub async fn refuse(&mut self, item: Option<&str>, prompt: &str, why: &str) -> Result<()> {
        self.ack(item, "refused", why).await;
        self.say("error", why, "").await?;
        let from = if item.is_some() { "remote" } else { "dispatch" };
        let p = json!({"prompt": hash(prompt), "from": from, "reason": why});
        self.audit(kinds::HARNESS_PROMPT_REFUSED, "harness prompt refused", p)
            .await
    }

    pub async fn sent(&self, remote: bool, prompt: &str) -> Result<()> {
        let from = if remote { "remote" } else { "dispatch" };
        let p = json!({"prompt": hash(prompt), "from": from, "verdict": "not screened"});
        self.audit(kinds::HARNESS_PROMPT_TYPED, "harness prompt sent", p)
            .await
    }

    pub fn used(&mut self, u: &ModelUsage, sign: i64) {
        let same = |x: &&mut ModelUsage| x.provider == u.provider && x.model == u.model;
        match self.usage.iter_mut().find(same) {
            Some(x) => add(x, u, sign),
            None if sign > 0 => self.usage.push(u.clone()),
            None => {}
        }
    }

    pub async fn ack(&self, item: Option<&str>, status: &str, detail: &str) {
        if let Some(item) = item
            && let Err(e) = self
                .core
                .inbox_ack(&self.node, &self.s.id, item, status, detail)
                .await
        {
            tracing::warn!(session = %self.s.id, "inbox ack: {e:#}");
        }
    }

    pub async fn say(&mut self, role: &str, text: &str, tool: &str) -> Result<()> {
        let mut meta = json!({"harness": self.s.harness.as_str()});
        if !tool.is_empty() {
            meta["tool"] = tool.into();
        }
        if matches!(role, "user" | "error") {
            self.failed = role == "error";
        }
        if role == "user" {
            meta["origin"] = "keleustes".into();
        }
        let e = Entry {
            idx: self.next,
            role: role.into(),
            text: text.into(),
            at: now_ms(),
            meta_json: json!({"type": role, "name": tool, "meta": meta}).to_string(),
        };
        self.core
            .session_append(&self.node, &self.s.id, &[e])
            .await?;
        self.next += 1;
        Ok(())
    }

    pub async fn audit(&self, kind: &str, action: &str, mut payload: Value) -> Result<()> {
        payload["harness"] = self.s.harness.as_str().into();
        payload["node"] = self.node.as_str().into();
        payload["session"] = self.s.id.as_str().into();
        self.core
            .harness_audit(kind, action, payload, &self.node, &self.s.id, "keleustes")
            .await
    }

    pub async fn save(&self, now: Now) -> Result<()> {
        let ask = now.ask.as_ref();
        let sum = |f: fn(&ModelUsage) -> i64| self.usage.iter().map(f).sum::<i64>();
        let title = match self.s.prompt.lines().next() {
            Some(l) if !l.is_empty() => clean_line(l, 80),
            _ => format!("{} session", self.s.name),
        };
        let row = Session {
            id: self.s.id.clone(),
            title,
            cwd: self.s.cwd.display().to_string(),
            repo: self.s.repo.clone(),
            branch: self.s.branch.clone(),
            // As belai's harness sessions: the provider is the harness.
            provider: self.s.harness.clone(),
            model: self.model.clone(),
            kind: "harness".into(),
            state: now.state.into(),
            mode: self.s.mode.clone(),
            dispatch_id: self.s.dispatch_id.clone(),
            card_id: self.s.card_id.clone(),
            run_id: self.s.run_id.clone(),
            started_at: self.started_at,
            updated_at: now_ms(),
            input_tokens: sum(|u| u.input_tokens),
            output_tokens: sum(|u| u.output_tokens),
            cost_usd: self.usage.iter().map(|u| u.cost_usd).sum(),
            pending_question_id: ask.map(|a| a.id.clone()).unwrap_or_default(),
            pending_question: ask.map(|a| a.title.clone()).unwrap_or_default(),
            ..Default::default()
        };
        let asks = now.ask.is_some();
        let more = ExtrasUpdate {
            pending_ask: now.ask,
            accepts: Some(Accepts {
                prompts: true,
                answers: now.answers,
                controls: true,
                controls_allowed: vec!["stop".into(), "interrupt".into()],
                ..Default::default()
            }),
            usage: self.usage.clone(),
            harness: Some(SessionHarness {
                harness: self.s.harness.clone(),
                version: self.s.version.clone(),
                session_id: self.native.clone(),
                transcript_source: now.source.into(),
                end: None,
            }),
            ..Default::default()
        };
        // A question is there before the session says it waits for one, so
        // whoever sees that can answer.
        let (core, node, id) = (&self.core, &self.node, &self.s.id);
        if asks {
            core.session_extras_apply(node, id, more).await?;
            core.session_upsert(node, row).await?;
        } else {
            core.session_upsert(node, row).await?;
            core.session_extras_apply(node, id, more).await?;
        }
        Ok(())
    }
}
