//! A session in a harness's JSON mode: its queue of prompts, a run of the
//! harness for each, the questions it asks and what it says.

use crate::book::{self, Book, End, Now, Start};
use crate::output::{self, Event};
use crate::process::{Process, Said, Signal};
use crate::profile::{Kind, Profile, Turn};
use anyhow::Result;
use kls_core::Core;
use kls_core::belai::{AskOption, ModelUsage, PendingAsk};
use kls_core::harness::clean_line;
use kls_core::sessions::{InboxBody, kinds as skinds};
use kls_store::now_ms;
use kls_store::sessions::InboxItem;
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};
use std::time::Duration;
use tokio::sync::{broadcast, watch};
use tokio::time::Instant;

/// A session with nothing to do ends after this; it can be resumed.
pub const IDLE: Duration = Duration::from_secs(30 * 60);
/// A question nobody answers is a no.
pub const ASK_WAIT: Duration = Duration::from_secs(30 * 60);
/// Prompts another process queued are found by this.
pub const LOOK: Duration = Duration::from_secs(2);

struct Ask {
    id: String,
    tool: String,
    title: String,
    input: Value,
    at: i64,
    until: Instant,
}

pub struct Live {
    book: Book,
    profile: &'static Profile,
    begun: bool,
    /// Prompts to run, with the inbox item each came as.
    queue: VecDeque<(Option<String>, String)>,
    run: Option<Process>,
    asks: VecDeque<Ask>,
    /// How the current run went, as the harness said.
    said: Option<Result<(), String>>,
    interrupted: bool,
    /// Notes shown already: a harness repeats its warnings every run.
    notes: HashSet<String>,
    /// Earlier use of a native session that reports running totals: None
    /// until it is known.
    before: Option<ModelUsage>,
}

impl Live {
    pub fn new(core: Core, node: String, s: Start, profile: &'static Profile) -> Self {
        let begun = !s.resume.is_empty();
        let native = if begun {
            s.resume.clone()
        } else if profile.kind == Kind::Codex {
            String::new()
        } else {
            uuid::Uuid::new_v4().to_string()
        };
        Self {
            book: Book::new(core, node, s, native),
            profile,
            begun,
            queue: VecDeque::new(),
            run: None,
            asks: VecDeque::new(),
            said: None,
            interrupted: false,
            notes: HashSet::new(),
            before: (!begun).then(ModelUsage::default),
        }
    }

    /// Records the session; its dispatch counts as started from here.
    pub async fn open(&mut self) -> Result<()> {
        if !self.book.s.prompt.is_empty() {
            self.queue.push_back((None, self.book.s.prompt.clone()));
        }
        self.save().await
    }

    /// Runs the session to its end.
    pub async fn run(mut self, mut end: watch::Receiver<End>) {
        let reason = match self.live(&mut end).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(session = %self.book.s.id, "harness session: {e:#}");
                "error"
            }
        };
        if let Some(run) = self.run.take() {
            run.signal(Signal::Stop);
            drain(run).await;
        }
        for (item, _) in std::mem::take(&mut self.queue) {
            self.book
                .ack(item.as_deref(), "refused", "the session ended")
                .await;
        }
        if let Err(e) = self.close(reason).await {
            tracing::warn!(session = %self.book.s.id, "ending a harness session: {e:#}");
        }
    }

    async fn close(&mut self, reason: &str) -> Result<()> {
        self.asks.clear();
        self.save().await?;
        self.book.end(reason).await
    }

    async fn live(&mut self, end: &mut watch::Receiver<End>) -> Result<&'static str> {
        let mut bus = self.book.core.subscribe();
        let mut look = tokio::time::interval(LOOK);
        let mut idle = Instant::now() + IDLE;
        loop {
            if self.run.is_none()
                && let Some((item, prompt)) = self.queue.pop_front()
            {
                self.begin(item, prompt).await?;
                idle = Instant::now() + IDLE;
            }
            if self.run.is_none()
                && self.queue.is_empty()
                && let Some(why) = self.book.over()
            {
                return Ok(if self.interrupted { "user_stop" } else { why });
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
                        Ok(e) => e.kind == skinds::SESSION_INBOX && e.subject == self.book.s.id,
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
        // Again here: the switch may have been thrown since it was queued.
        let checked =
            kls_core::control::check(&self.book.core, "prompt", &self.book.s.id, "local harness")
                .await;
        let turn = Turn {
            mode: &self.book.s.mode,
            model: &self.book.s.model,
            native: &self.book.native,
            resume: self.begun,
            trusted: self.book.s.trusted,
            extra: &self.book.s.extra,
        };
        let run = match checked {
            Err(e) => Err(e.to_string()),
            Ok(()) => self.profile.args(&turn).and_then(|own| {
                let args = [self.book.s.pre.clone(), own].concat();
                Process::start(&self.book.s.bin, &args, &self.book.s.cwd)
                    .map_err(|e| format!("{e:#}"))
            }),
        };
        let mut run = match run {
            Ok(run) => run,
            Err(why) => return self.book.refuse(item.as_deref(), &prompt, &why).await,
        };
        if let Some(input) = &run.input {
            let _ = input.send(output::prompt(self.profile.kind, &prompt));
        }
        if !self.profile.answers() {
            run.input = None;
        }
        self.run = Some(run);
        (self.said, self.interrupted) = (None, false);
        self.book.say("user", &prompt, "").await?;
        self.book.ack(item.as_deref(), "done", "").await;
        self.save().await?;
        self.book.sent(item.is_some(), &prompt).await
    }

    async fn heard(&mut self, said: Said) -> Result<()> {
        let line = match said {
            Said::Line(l) => l,
            Said::Gone { ok, stderr } => return self.turn_over(ok, &stderr).await,
        };
        let mut changed = false;
        for ev in output::read(self.profile.kind, &line) {
            match ev {
                Event::Native(id) => {
                    changed |= self.book.native != id;
                    self.book.native = id;
                    self.begun = true;
                }
                Event::Model(m) => {
                    changed |= self.book.model != m;
                    self.book.model = m;
                }
                Event::Entry { role, text, tool } => {
                    let again = role == "system" && !self.notes.insert(text.clone());
                    if !again && !text.trim().is_empty() {
                        self.book.say(role, &text, &tool).await?;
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
                Event::Used(u) => self.book.used(&u, 1),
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
                let name = self.profile.name;
                Some(match last.join(" ") {
                    why if why.is_empty() => format!("{name} stopped without an answer"),
                    why => format!("{name} stopped: {}", clean_line(&why, 600)),
                })
            }
        };
        if let Some(why) = why {
            let role = if self.interrupted { "system" } else { "error" };
            self.book.say(role, &why, "").await?;
        }
        self.save().await
    }

    /// A harness that counts the whole native session: what was used before
    /// this session is not this session's. Of one that is resumed, the first
    /// count is all there is to go by, so that turn is left out.
    fn total(&mut self, mut t: ModelUsage) {
        let Some(before) = &self.before else {
            self.before = Some(t);
            return;
        };
        book::add(&mut t, before, -1);
        t.model = if self.book.model.is_empty() {
            "default".into()
        } else {
            self.book.model.clone()
        };
        self.book.usage = vec![t];
    }

    /// Takes what was queued for the session. True: it was told to stop.
    async fn inbox(&mut self) -> Result<bool> {
        for i in self.book.news().await? {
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
                match book::queued(&text, &attachments, self.queue.len()) {
                    Ok(p) => {
                        self.queue.push_back((Some(i.id.clone()), p));
                        return Ok(false);
                    }
                    Err(why) => why,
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
                    self.book.ack(id, "done", "").await;
                    return Ok(false);
                } else {
                    "that question is closed".into()
                }
            }
            Ok(InboxBody::Command { name, .. }) => match name.as_str() {
                "stop" => {
                    self.book.ack(id, "done", "").await;
                    return Ok(true);
                }
                "interrupt" | "cancel" => {
                    if let Some(run) = &self.run {
                        self.interrupted = true;
                        run.signal(Signal::Interrupt);
                    }
                    self.book.ack(id, "done", "").await;
                    return Ok(false);
                }
                other => format!("{} needs belai", clean_line(other, 40)),
            },
        };
        self.book.ack(id, "refused", &refused).await;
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
        self.book
            .audit("harness.ask.answered", "harness question answered", p)
            .await?;
        Ok(true)
    }

    async fn save(&self) -> Result<()> {
        let ask = self.asks.front();
        let state = match (ask, &self.run) {
            (Some(_), _) => "waiting",
            (None, Some(_)) => "live",
            (None, None) if !self.queue.is_empty() => "live",
            (None, None) => "idle",
        };
        let option = |id: &str, label: &str| AskOption {
            id: id.into(),
            label: label.into(),
        };
        let ask = ask.map(|a| PendingAsk {
            id: a.id.clone(),
            kind: "permission".into(),
            title: a.title.clone(),
            tool: a.tool.clone(),
            options: vec![option("allow_once", "Allow once"), option("deny", "Deny")],
            asked_at: a.at,
            ..Default::default()
        });
        self.book
            .save(Now {
                state,
                ask,
                answers: self.profile.answers(),
                source: "json",
            })
            .await
    }
}

/// Waits until a stopped harness has gone.
async fn drain(mut run: Process) {
    let gone = async { while let Some(Said::Line(_)) = run.said.recv().await {} };
    let _ = tokio::time::timeout(Duration::from_secs(8), gone).await;
}
