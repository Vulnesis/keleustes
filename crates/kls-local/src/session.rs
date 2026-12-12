//! One harness session: its queue of prompts, a run of the harness for each,
//! the questions it asks, and what it says, kept as the session's transcript.

use crate::output::{self, Event};
use crate::process::{Process, Said, Signal};
use crate::profile::{Profile, Turn};
use anyhow::Result;
use kls_core::Core;
use kls_core::belai::{Accepts, AskOption, ExtrasUpdate, ModelUsage, PendingAsk, SessionHarness};
use kls_core::harness::{clean_block, clean_line, kinds};
use kls_core::sessions::{InboxBody, kinds as skinds};
use kls_store::now_ms;
use kls_store::sessions::{Entry, InboxItem, Session};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::{broadcast, watch};
use tokio::time::Instant;

/// A session with nothing to do ends after this; it can be resumed.
const IDLE: Duration = Duration::from_secs(30 * 60);
/// A question nobody answers is a no.
const ASK_WAIT: Duration = Duration::from_secs(30 * 60);
/// Prompts another process queued are found by this.
const LOOK: Duration = Duration::from_secs(2);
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

pub struct Start {
    pub id: String,
    pub dispatch_id: String,
    pub profile: &'static Profile,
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

struct Ask {
    id: String,
    tool: String,
    title: String,
    input: Value,
    at: i64,
    until: Instant,
}

pub struct Live {
    core: Core,
    node: String,
    s: Start,
    native: String,
    begun: bool,
    started_at: i64,
    model: String,
    next: i64,
    inbox_seen: i64,
    /// Prompts to run, with the inbox item each came as.
    queue: VecDeque<(Option<String>, String)>,
    run: Option<Process>,
    asks: VecDeque<Ask>,
    /// How the current run went, as the harness said.
    said: Option<Result<(), String>>,
    interrupted: bool,
    /// Notes shown already: a harness repeats its warnings every run.
    notes: HashSet<String>,
    usage: Vec<ModelUsage>,
    /// Earlier use of a native session that reports running totals: None
    /// until it is known.
    before: Option<ModelUsage>,
}

impl Live {
    pub fn new(core: Core, node: String, s: Start) -> Self {
        let begun = !s.resume.is_empty();
        let native = if begun {
            s.resume.clone()
        } else if s.profile.kind == crate::profile::Kind::Codex {
            String::new()
        } else {
            uuid::Uuid::new_v4().to_string()
        };
        Self {
            core,
            node,
            native,
            begun,
            started_at: now_ms(),
            model: s.model.clone(),
            next: 0,
            inbox_seen: 0,
            queue: VecDeque::new(),
            run: None,
            asks: VecDeque::new(),
            said: None,
            interrupted: false,
            notes: HashSet::new(),
            usage: Vec::new(),
            before: (!begun).then(ModelUsage::default),
            s,
        }
    }

    /// Records the session; its dispatch counts as started from here.
    pub async fn open(&mut self) -> Result<()> {
        if !self.s.prompt.is_empty() {
            self.queue.push_back((None, self.s.prompt.clone()));
        }
        self.save().await
    }

    /// Runs the session to its end.
    pub async fn run(mut self, mut end: watch::Receiver<End>) {
        let reason = match self.live(&mut end).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(session = %self.s.id, "harness session: {e:#}");
                "error"
            }
        };
        if let Some(run) = self.run.take() {
            run.signal(Signal::Stop);
            drain(run).await;
        }
        for (item, _) in std::mem::take(&mut self.queue) {
            self.ack(item.as_deref(), "refused", "the session ended")
                .await;
        }
        if let Err(e) = self.close(reason).await {
            tracing::warn!(session = %self.s.id, "ending a harness session: {e:#}");
        }
    }

    async fn close(&mut self, reason: &str) -> Result<()> {
        self.asks.clear();
        let cause = match reason {
            "user_stop" => "owner",
            "host_shutdown" => "Keleustes closed",
            r => r,
        };
        self.save().await?;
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

    async fn live(&mut self, end: &mut watch::Receiver<End>) -> Result<&'static str> {
        let mut bus = self.core.subscribe();
        let mut look = tokio::time::interval(LOOK);
        let mut idle = Instant::now() + IDLE;
        loop {
            if self.run.is_none()
                && let Some((item, prompt)) = self.queue.pop_front()
            {
                self.begin(item, prompt).await?;
                idle = Instant::now() + IDLE;
            }
            let ask_until = self.asks.front().map(|a| a.until);
            let wake = match (ask_until, self.run.is_some()) {
                (Some(t), _) => Some(t),
                (None, false) => Some(idle),
                (None, true) => None,
            };
            let alarm = async {
                match wake {
                    Some(t) => tokio::time::sleep_until(t).await,
                    None => std::future::pending().await,
                }
            };
            let said = async {
                match self.run.as_mut() {
                    Some(r) => r.said.recv().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                s = said => {
                    self.heard(s.unwrap_or(Said::Gone { ok: false, stderr: String::new() })).await?;
                    idle = Instant::now() + IDLE;
                }
                _ = look.tick() => {
                    if self.inbox().await? {
                        return Ok("user_stop");
                    }
                }
                ev = bus.recv() => {
                    let mine = match ev {
                        Ok(e) => e.kind == skinds::SESSION_INBOX && e.subject == self.s.id,
                        Err(broadcast::error::RecvError::Lagged(_)) => true,
                        Err(broadcast::error::RecvError::Closed) => return Ok("host_shutdown"),
                    };
                    if mine && self.inbox().await? {
                        return Ok("user_stop");
                    }
                }
                _ = alarm => {
                    let Some(a) = self.asks.front() else {
                        return Ok("completed");
                    };
                    let id = a.id.clone();
                    self.answer(&id, false, "nobody answered").await?;
                }
                _ = end.changed() => match *end.borrow() {
                    End::No => {}
                    End::Closing => return Ok("host_shutdown"),
                    End::Halted => return Ok("user_stop"),
                },
            }
        }
    }

    async fn begin(&mut self, item: Option<String>, prompt: String) -> Result<()> {
        let from = if item.is_some() { "remote" } else { "dispatch" };
        // Again here: the switch may have been thrown since it was queued.
        let checked =
            kls_core::control::check(&self.core, "prompt", &self.s.id, "local harness").await;
        let turn = Turn {
            mode: &self.s.mode,
            model: &self.s.model,
            native: &self.native,
            resume: self.begun,
            trusted: self.s.trusted,
        };
        let run = match checked {
            Err(e) => Err(e.to_string()),
            Ok(()) => self.s.profile.args(&turn).and_then(|own| {
                let args = [self.s.pre.clone(), own].concat();
                Process::start(&self.s.bin, &args, &self.s.cwd).map_err(|e| format!("{e:#}"))
            }),
        };
        let hash = hex::encode(Sha256::digest(prompt.as_bytes()));
        let mut run = match run {
            Ok(run) => run,
            Err(why) => {
                self.ack(item.as_deref(), "refused", &why).await;
                self.say("error", &why, "").await?;
                let p = json!({"prompt": hash, "from": from, "reason": why});
                return self
                    .audit(kinds::HARNESS_PROMPT_REFUSED, "harness prompt refused", p)
                    .await;
            }
        };
        if let Some(input) = &run.input {
            let _ = input.send(output::prompt(self.s.profile.kind, &prompt));
        }
        if !self.s.profile.answers() {
            run.input = None;
        }
        self.run = Some(run);
        (self.said, self.interrupted) = (None, false);
        self.say("user", &prompt, "").await?;
        self.ack(item.as_deref(), "done", "").await;
        self.save().await?;
        let p = json!({"prompt": hash, "from": from, "verdict": "not screened"});
        self.audit(kinds::HARNESS_PROMPT_TYPED, "harness prompt sent", p)
            .await
    }

    async fn heard(&mut self, said: Said) -> Result<()> {
        let line = match said {
            Said::Line(l) => l,
            Said::Gone { ok, stderr } => return self.turn_over(ok, &stderr).await,
        };
        let mut changed = false;
        for ev in output::read(self.s.profile.kind, &line) {
            match ev {
                Event::Native(id) => {
                    changed |= self.native != id;
                    self.native = id;
                    self.begun = true;
                }
                Event::Model(m) => {
                    changed |= self.model != m;
                    self.model = m;
                }
                Event::Entry { role, text, tool } => {
                    let again = role == "system" && !self.notes.insert(text.clone());
                    if !again && !text.trim().is_empty() {
                        self.say(role, &text, &tool).await?;
                    }
                }
                Event::Ask {
                    id,
                    tool,
                    title,
                    input,
                } => {
                    self.asks.push_back(Ask {
                        id,
                        tool,
                        title,
                        input,
                        at: now_ms(),
                        until: Instant::now() + ASK_WAIT,
                    });
                    changed = true;
                }
                Event::AskGone(id) => {
                    self.asks.retain(|a| a.id != id);
                    changed = true;
                }
                Event::Used(u) => self.used(u),
                Event::Total(t) => self.total(t),
                Event::Done(r) => {
                    self.said = Some(r);
                    // Nothing more to ask: the end of its input ends it.
                    if let Some(run) = &mut self.run {
                        run.input = None;
                    }
                }
            }
        }
        if changed {
            self.save().await?;
        }
        Ok(())
    }

    async fn turn_over(&mut self, ok: bool, stderr: &str) -> Result<()> {
        self.run = None;
        self.asks.clear();
        let why = match self.said.take() {
            _ if self.interrupted => Some("Interrupted.".to_string()),
            Some(Ok(())) => None,
            Some(Err(why)) => Some(why),
            None if ok => None,
            None => {
                let lines = stderr.lines().map(str::trim).filter(|l| !l.is_empty());
                let mut last: Vec<&str> = lines.rev().take(4).collect();
                last.reverse();
                let name = self.s.profile.name;
                Some(match last.join(" ") {
                    why if why.is_empty() => format!("{name} stopped without an answer"),
                    why => format!("{name} stopped: {}", clean_line(&why, 600)),
                })
            }
        };
        if let Some(why) = why {
            let role = if self.interrupted { "system" } else { "error" };
            self.say(role, &why, "").await?;
        }
        self.save().await
    }

    fn used(&mut self, u: ModelUsage) {
        let same = |x: &&mut ModelUsage| x.provider == u.provider && x.model == u.model;
        match self.usage.iter_mut().find(same) {
            Some(x) => add(x, &u, 1),
            None => self.usage.push(u),
        }
    }

    /// A harness that counts the whole native session: what was used before
    /// this session is not this session's. Of one that is resumed, the first
    /// count is all there is to go by, so that turn is left out.
    fn total(&mut self, mut t: ModelUsage) {
        let Some(before) = &self.before else {
            self.before = Some(t);
            return;
        };
        add(&mut t, before, -1);
        t.model = if self.model.is_empty() {
            "default".into()
        } else {
            self.model.clone()
        };
        self.usage = vec![t];
    }

    /// Takes what was queued for the session. True: it was told to stop.
    async fn inbox(&mut self) -> Result<bool> {
        let store = self.core.store().clone();
        for i in store
            .inbox_unacked_after(&self.s.id, self.inbox_seen)
            .await?
        {
            self.inbox_seen = i.seq;
            self.core.inbox_delivered(&self.s.id, i.seq).await?;
            if self.take(&i).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn take(&mut self, i: &InboxItem) -> Result<bool> {
        let id = Some(i.id.as_str());
        let refused = match InboxBody::of(i) {
            Err(e) => format!("{e:#}"),
            Ok(InboxBody::Prompt { text, attachments }) => {
                if !attachments.is_empty() {
                    "files need belai".into()
                } else if self.queue.len() >= MAX_QUEUE {
                    "too many prompts wait already".into()
                } else {
                    match check_prompt(&text) {
                        Ok(p) => {
                            self.queue.push_back((Some(i.id.clone()), p));
                            return Ok(false);
                        }
                        Err(why) => why,
                    }
                }
            }
            Ok(InboxBody::Answer {
                question_id,
                decision,
                ..
            }) => {
                let known = matches!(decision.as_str(), "allow_once" | "deny");
                if !known {
                    "answer with Allow once or Deny".into()
                } else if self
                    .answer(&question_id, decision == "allow_once", "")
                    .await?
                {
                    self.ack(id, "done", "").await;
                    return Ok(false);
                } else {
                    "that question is closed".into()
                }
            }
            Ok(InboxBody::Command { name, .. }) => match name.as_str() {
                "stop" => {
                    self.ack(id, "done", "").await;
                    return Ok(true);
                }
                "interrupt" | "cancel" => {
                    if let Some(run) = &self.run {
                        self.interrupted = true;
                        run.signal(Signal::Interrupt);
                    }
                    self.ack(id, "done", "").await;
                    return Ok(false);
                }
                other => format!("{} needs belai", clean_line(other, 40)),
            },
        };
        self.ack(id, "refused", &refused).await;
        Ok(false)
    }

    /// Answers the question `id`; false when it is not open.
    async fn answer(&mut self, id: &str, allow: bool, why: &str) -> Result<bool> {
        let Some(at) = self.asks.iter().position(|a| a.id == id) else {
            return Ok(false);
        };
        let Some(a) = self.asks.remove(at) else {
            return Ok(false);
        };
        if let Some(input) = self.run.as_ref().and_then(|r| r.input.as_ref()) {
            let _ = input.send(output::answer(&a.id, &a.input, allow));
        }
        let outcome = if allow { "allowed" } else { "denied" };
        self.save().await?;
        let p = json!({"tool": a.tool, "outcome": outcome, "reason": why});
        self.audit("harness.ask.answered", "harness question answered", p)
            .await?;
        Ok(true)
    }

    async fn ack(&self, item: Option<&str>, status: &str, detail: &str) {
        if let Some(item) = item
            && let Err(e) = self
                .core
                .inbox_ack(&self.node, &self.s.id, item, status, detail)
                .await
        {
            tracing::warn!(session = %self.s.id, "inbox ack: {e:#}");
        }
    }

    async fn say(&mut self, role: &str, text: &str, tool: &str) -> Result<()> {
        let mut meta = json!({"harness": self.s.profile.id});
        if !tool.is_empty() {
            meta["tool"] = tool.into();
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

    async fn audit(&self, kind: &str, action: &str, mut payload: Value) -> Result<()> {
        payload["harness"] = self.s.profile.id.into();
        payload["node"] = self.node.as_str().into();
        payload["session"] = self.s.id.as_str().into();
        self.core
            .harness_audit(kind, action, payload, &self.node, &self.s.id, "keleustes")
            .await
    }

    async fn save(&self) -> Result<()> {
        let ask = self.asks.front();
        let state = match (ask, &self.run) {
            (Some(_), _) => "waiting",
            (None, Some(_)) => "live",
            (None, None) if !self.queue.is_empty() => "live",
            (None, None) => "idle",
        };
        let sum = |f: fn(&ModelUsage) -> i64| self.usage.iter().map(f).sum::<i64>();
        let title = match self.s.prompt.lines().next() {
            Some(l) if !l.is_empty() => clean_line(l, 80),
            _ => format!("{} session", self.s.profile.name),
        };
        self.core
            .session_upsert(
                &self.node,
                Session {
                    id: self.s.id.clone(),
                    title,
                    cwd: self.s.cwd.display().to_string(),
                    repo: self.s.repo.clone(),
                    branch: self.s.branch.clone(),
                    // As belai's harness sessions: the provider is the harness.
                    provider: self.s.profile.id.into(),
                    model: self.model.clone(),
                    kind: "harness".into(),
                    state: state.into(),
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
                },
            )
            .await?;
        let option = |id: &str, label: &str| AskOption {
            id: id.into(),
            label: label.into(),
        };
        self.core
            .session_extras_apply(
                &self.node,
                &self.s.id,
                ExtrasUpdate {
                    pending_ask: ask.map(|a| PendingAsk {
                        id: a.id.clone(),
                        kind: "permission".into(),
                        title: a.title.clone(),
                        tool: a.tool.clone(),
                        options: vec![option("allow_once", "Allow once"), option("deny", "Deny")],
                        asked_at: a.at,
                        ..Default::default()
                    }),
                    accepts: Some(Accepts {
                        prompts: true,
                        answers: self.s.profile.answers(),
                        controls: true,
                        controls_allowed: vec!["stop".into(), "interrupt".into()],
                        ..Default::default()
                    }),
                    usage: self.usage.clone(),
                    harness: Some(SessionHarness {
                        harness: self.s.profile.id.into(),
                        version: self.s.version.clone(),
                        session_id: self.native.clone(),
                        transcript_source: "json".into(),
                        end: None,
                    }),
                    ..Default::default()
                },
            )
            .await?;
        Ok(())
    }
}

/// Waits until a stopped harness has gone.
async fn drain(mut run: Process) {
    let gone = async { while let Some(Said::Line(_)) = run.said.recv().await {} };
    let _ = tokio::time::timeout(Duration::from_secs(8), gone).await;
}

/// Adds `b` to `a`, `sign` times, never below nothing.
fn add(a: &mut ModelUsage, b: &ModelUsage, sign: i64) {
    let f = |x: &mut i64, y: i64| *x = (*x + sign * y).max(0);
    f(&mut a.input_tokens, b.input_tokens);
    f(&mut a.output_tokens, b.output_tokens);
    f(&mut a.cache_read_tokens, b.cache_read_tokens);
    f(&mut a.cache_write_tokens, b.cache_write_tokens);
    a.cost_usd = (a.cost_usd + sign as f64 * b.cost_usd).max(0.0);
}
