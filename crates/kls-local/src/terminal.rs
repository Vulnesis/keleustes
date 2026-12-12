//! A session in a terminal of its own: the harness's window, what it writes
//! to its own transcript, the questions on its screen, and the prompts typed
//! into it.

use crate::book::{self, Book, End, Now, Start};
use crate::launch::{self, Dialog, Launch, Values};
use crate::output::Event;
use crate::process::Signal;
use crate::pty::Pty;
use crate::session::{ASK_WAIT, IDLE, LOOK};
use crate::tail::{self, Seen, Spec};
use anyhow::Result;
use kls_core::belai::{AskOption, ModelUsage, PendingAsk};
use kls_core::harness::{clean_block, clean_line};
use kls_core::sessions::{InboxBody, kinds as skinds};
use kls_node::Hub;
use kls_node::screen::LocalScreen;
use kls_store::now_ms;
use kls_store::sessions::InboxItem;
use serde_json::json;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::time::Instant;

const NOT_TAKEN: &str = "it did not take the prompt: look at the Screen tab";
const COLS: u16 = 120;
const ROWS: u16 = 40;
const TICK: Duration = Duration::from_millis(100);
/// How long it may take to draw its first screen.
const READY_MAX: Duration = Duration::from_secs(20);
/// How still the screen is once it waits for a prompt.
const STILL: Duration = Duration::from_millis(300);
const SETTLED: Duration = Duration::from_millis(800);
/// How long a typed prompt may take to show in the transcript.
const CONFIRM: Duration = Duration::from_secs(30);
/// How long typed text may take to show on the screen, where that is all
/// there is to go by.
const ECHO: Duration = Duration::from_secs(4);
const TRIES: u32 = 2;
/// A question that left the screen for this long was answered there.
const ASK_GONE: Duration = Duration::from_secs(1);

struct Ask {
    id: String,
    dialog: &'static Dialog,
    title: String,
    at: i64,
    until: Instant,
    gone: Option<Instant>,
}

/// Text typed and not yet sent, because the screen does not show it yet.
struct Echo {
    item: Option<String>,
    text: String,
    bytes: Vec<u8>,
    tries: u32,
    until: Instant,
}

struct Confirm {
    item: Option<String>,
    text: String,
    until: Instant,
}

enum Happened {
    Out(Vec<u8>),
    Gone(bool),
    Seen(Option<Seen>),
    Size(u16, u16),
    Tick,
    Inbox,
    End(End),
}

/// Its window and everything read from it.
struct Window {
    pty: Pty,
    screen: LocalScreen,
    grid: vt100::Parser,
    seen: Option<mpsc::Receiver<Seen>>,
    started: Instant,
    last_out: Option<Instant>,
    /// The screen as text, and whether it changed since.
    text: String,
    stale: bool,
}

impl Window {
    fn out(&mut self, bytes: &[u8]) {
        self.grid.process(bytes);
        self.screen.output(bytes);
        self.last_out = Some(Instant::now());
        self.stale = true;
    }

    fn look(&mut self) -> &str {
        if std::mem::take(&mut self.stale) {
            self.text = self.grid.screen().contents();
        }
        &self.text
    }

    fn quiet(&self) -> Duration {
        self.last_out.map_or(Duration::ZERO, |t| t.elapsed())
    }

    fn bracketed(&self) -> bool {
        self.grid.screen().bracketed_paste()
    }

    fn keys(&self, keys: &[String], gap: u64) {
        for k in keys {
            self.pty.write(launch::key(k).unwrap_or(k.as_bytes()));
            self.pty.wait(Duration::from_millis(gap));
        }
    }

    /// Waits for it to go, still reading what it draws.
    async fn left(&mut self, within: Duration) -> bool {
        let until = Instant::now() + within;
        loop {
            tokio::select! {
                _ = self.pty.gone.recv() => return true,
                Some(b) = self.pty.out.recv() => self.out(&b),
                _ = tokio::time::sleep_until(until) => return false,
            }
        }
    }
}

pub struct Terminal {
    hub: Hub,
    home: PathBuf,
    book: Book,
    l: &'static Launch,
    win: Option<Window>,
    queue: VecDeque<(Option<String>, String)>,
    /// The person broke off the last turn.
    interrupted: bool,
    echo: Option<Echo>,
    confirm: Option<Confirm>,
    ask: Option<Ask>,
    asked: u32,
    /// The question answered last, until the screen no longer shows it.
    held: Option<&'static Dialog>,
    answered: Option<Instant>,
    busy: bool,
    typed: Option<Instant>,
    active: Instant,
    /// The answer whose use was counted last: a harness writes one answer in
    /// several lines, each with the use so far.
    counted: (String, ModelUsage),
}

/// Without spaces and case: a window breaks lines where it likes.
fn squash(t: &str) -> String {
    let t = t.chars().filter(|c| !c.is_whitespace());
    t.flat_map(char::to_lowercase).collect()
}

fn shows(d: &Dialog, squashed: &str) -> bool {
    d.on.iter().all(|m| squashed.contains(&squash(m)))
}

/// The question itself, as the harness put it.
fn question(d: &Dialog, screen: &str) -> String {
    let want = d.on.first().map(|m| squash(m)).unwrap_or_default();
    let line = screen.lines().rev().find(|l| squash(l).contains(&want));
    let line = line.map(|l| {
        clean_line(
            l.trim_matches(|c: char| !c.is_alphanumeric() && c != '?'),
            200,
        )
    });
    match line {
        Some(l) if !l.is_empty() => format!("{}: {l}", d.title),
        _ => d.title.clone(),
    }
}

impl Terminal {
    pub fn new(hub: Hub, home: PathBuf, node: String, s: Start, l: &'static Launch) -> Self {
        let native = match s.resume.as_str() {
            "" if l.presets_id() => uuid::Uuid::new_v4().to_string(),
            id => id.to_string(),
        };
        Self {
            book: Book::new(hub.core().clone(), node, s, native),
            hub,
            home,
            l,
            win: None,
            queue: VecDeque::new(),
            interrupted: false,
            echo: None,
            confirm: None,
            ask: None,
            asked: 0,
            held: None,
            answered: None,
            busy: false,
            typed: None,
            active: Instant::now(),
            counted: Default::default(),
        }
    }

    /// Opens its window and records the session; its dispatch counts as
    /// started from here.
    pub async fn open(&mut self) -> Result<()> {
        let s = &self.book.s;
        let args = self.l.args(&Values {
            native: &self.book.native,
            sid: &s.id,
            resume: !s.resume.is_empty(),
            model: &s.model,
            mode: &s.flags,
        });
        let args = [s.pre.clone(), args.map_err(anyhow::Error::msg)?].concat();
        let reads = self.l.transcript.as_ref().filter(|t| tail::reads(t));
        let spec = reads.map(|t| Spec {
            transcript: t.clone(),
            home: self.home.clone(),
            cwd: s.cwd.clone(),
            native: self.book.native.clone(),
            resume: !s.resume.is_empty(),
        });
        if let Some(spec) = spec.as_ref().filter(|s| s.resume) {
            anyhow::ensure!(spec.exists(), "that session is not here any more");
        }
        let seen = spec.map(Spec::follow);
        self.win = Some(Window {
            pty: Pty::start(&s.bin, &args, &s.cwd, COLS, ROWS)?,
            screen: self.hub.local_screen(&self.book.node, &s.id, COLS, ROWS),
            grid: vt100::Parser::new(ROWS, COLS, 0),
            seen,
            started: Instant::now(),
            last_out: None,
            text: String::new(),
            stale: false,
        });
        if !s.prompt.is_empty() {
            self.queue.push_back((None, s.prompt.clone()));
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
        self.leave(reason == "completed").await;
        let typed = self.echo.take().and_then(|e| e.item);
        let waiting = self.confirm.take().and_then(|c| c.item);
        let waiting = waiting.into_iter().chain(typed);
        let queued = std::mem::take(&mut self.queue).into_iter();
        for item in waiting.chain(queued.filter_map(|(i, _)| i)) {
            self.book
                .ack(Some(&item), "refused", "the session ended")
                .await;
        }
        (self.ask, self.busy) = (None, false);
        let ended = match self.save().await {
            Ok(()) => self.book.end(reason).await,
            e => e,
        };
        if let Err(e) = ended {
            tracing::warn!(session = %self.book.s.id, "ending a harness session: {e:#}");
        }
    }

    /// Closes its window: as a person would when it only waits, else by a
    /// signal. Never with a question up, which its Enter could say yes to.
    async fn leave(&mut self, politely: bool) {
        let Some(mut w) = self.win.take() else {
            return;
        };
        let squashed = squash(w.look());
        let asks = self.l.dialogs.iter().any(|d| shows(d, &squashed));
        if politely && !self.busy && self.ask.is_none() && !asks {
            w.keys(&self.l.keys.exit, 100);
            if w.left(Duration::from_secs(3)).await {
                return;
            }
        }
        w.pty.signal(Signal::Stop, false);
        if !w.left(Duration::from_secs(3)).await {
            w.pty.signal(Signal::Stop, true);
            w.left(Duration::from_secs(2)).await;
        }
    }

    async fn live(&mut self, end: &mut watch::Receiver<End>) -> Result<&'static str> {
        let mut bus = self.book.core.subscribe();
        let mut look = tokio::time::interval(LOOK);
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let Some(w) = &mut self.win else {
                return Ok("error");
            };
            let seen = async {
                match &mut w.seen {
                    Some(s) => s.recv().await,
                    None => std::future::pending().await,
                }
            };
            let happened = tokio::select! {
                biased;
                _ = end.changed() => Happened::End(*end.borrow()),
                Some(b) = w.pty.out.recv() => Happened::Out(b),
                ok = w.pty.gone.recv() => Happened::Gone(ok == Some(true)),
                s = seen => Happened::Seen(s),
                (c, r) = w.screen.resized() => Happened::Size(c, r),
                _ = tick.tick() => Happened::Tick,
                _ = look.tick() => Happened::Inbox,
                ev = bus.recv() => match ev {
                    Ok(e) if e.kind == skinds::SESSION_INBOX && e.subject == self.book.s.id => {
                        Happened::Inbox
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => Happened::Inbox,
                    Err(broadcast::error::RecvError::Closed) => return Ok("host_shutdown"),
                    Ok(_) => continue,
                },
            };
            match happened {
                Happened::Out(b) => w.out(&b),
                Happened::Size(c, r) => {
                    let (c, r) = (c.clamp(20, 300), r.clamp(5, 120));
                    w.grid.screen_mut().set_size(r, c);
                    w.pty.resize(c, r);
                }
                Happened::Gone(ok) => return self.gone(ok).await,
                Happened::Seen(Some(s)) => self.seen(s).await?,
                Happened::Seen(None) => w.seen = None,
                Happened::Tick => {
                    if let Some(why) = self.tick().await? {
                        return Ok(why);
                    }
                }
                Happened::Inbox => {
                    for i in self.book.news().await? {
                        if self.take(&i).await? {
                            return Ok("user_stop");
                        }
                    }
                }
                Happened::End(End::No) => {}
                Happened::End(End::Closing) => return Ok("host_shutdown"),
                Happened::End(End::Halted) => return Ok("user_stop"),
            }
        }
    }

    /// It left by itself.
    async fn gone(&mut self, ok: bool) -> Result<&'static str> {
        let Some(mut w) = self.win.take() else {
            return Ok("error");
        };
        // Its last words, often why it left, may still be on their way. What
        // it started can hold the window open, so not for ever.
        let until = Instant::now() + Duration::from_secs(1);
        while let Ok(Some(b)) = tokio::time::timeout_at(until, w.pty.out.recv()).await {
            w.out(&b);
        }
        // The last it wrote to its transcript.
        tokio::time::sleep(Duration::from_millis(700)).await;
        while let Some(Ok(s)) = w.seen.as_mut().map(mpsc::Receiver::try_recv) {
            self.seen(s).await?;
        }
        if ok {
            return Ok("completed");
        }
        let lines = w.look().lines().map(str::trim).filter(|l| !l.is_empty());
        let mut last: Vec<&str> = lines.rev().take(4).collect();
        last.reverse();
        let why = clean_line(&last.join(" "), 600);
        let why = format!("{} stopped: {why}", self.book.s.name);
        self.book.say("error", &why, "").await?;
        Ok("error")
    }

    async fn seen(&mut self, s: Seen) -> Result<()> {
        match s {
            Seen::Found(id) => {
                if self.book.native != id {
                    self.book.native = id;
                    self.save().await?;
                }
            }
            Seen::User(t) => {
                if let Some(c) = self.confirm.take_if(|c| tail::same_prompt(&c.text, &t)) {
                    self.book.ack(c.item.as_deref(), "done", "").await;
                }
                self.book
                    .say("user", &clean_block(&t, 64 * 1024), "")
                    .await?;
            }
            Seen::Event(Event::Model(m)) => {
                if !m.is_empty() && self.book.model != m {
                    self.book.model = m;
                    self.save().await?;
                }
            }
            Seen::Event(Event::Entry { role, text, tool }) => {
                if !text.trim().is_empty() {
                    self.book.say(role, &text, &tool).await?;
                }
            }
            Seen::Event(_) => {}
            Seen::Used(id, mut u) => {
                if u.model.is_empty() {
                    u.model = match self.book.model.as_str() {
                        "" => "default".into(),
                        m => m.into(),
                    };
                }
                if !id.is_empty() && self.counted.0 == id {
                    self.book.used(&self.counted.1, -1);
                }
                self.book.used(&u, 1);
                self.counted = (id, u);
            }
            Seen::Over => self.over().await?,
        }
        self.active = Instant::now();
        Ok(())
    }

    /// The turn is over.
    async fn over(&mut self) -> Result<()> {
        let was = std::mem::take(&mut self.busy);
        let source = self.source();
        if was
            && source == "screen"
            && let Some(w) = &mut self.win
        {
            let lines: Vec<&str> = w.look().lines().map(str::trim_end).collect();
            let text = clean_block(lines.join("\n").trim_matches('\n'), 64 * 1024);
            self.book.say("system", &text, "").await?;
        }
        self.active = Instant::now();
        self.save().await
    }

    /// What its screen says now, and the next prompt if it can take one.
    /// Some: the session is over, and why.
    async fn tick(&mut self) -> Result<Option<&'static str>> {
        self.questions().await?;
        let Some(w) = &mut self.win else {
            return Ok(Some("error"));
        };
        let now = Instant::now();
        if w.last_out.is_none() {
            if w.started.elapsed() < READY_MAX {
                return Ok(None);
            }
            let why = format!("{} drew nothing", self.book.s.name);
            self.book.say("error", &why, "").await?;
            return Ok(Some("error"));
        }
        if self.echo.is_some() {
            self.echoed().await?;
            return Ok(None);
        }
        if let Some(c) = self.confirm.take_if(|c| c.until <= now) {
            let why = NOT_TAKEN;
            self.busy = false;
            self.book.refuse(c.item.as_deref(), &c.text, why).await?;
            self.save().await?;
            return Ok(None);
        }
        if let Some(a) = self.ask.as_ref().filter(|a| a.until <= now) {
            let no = |o: &&launch::Choice| matches!(o.id.as_str(), "deny" | "dont_trust");
            let no = a.dialog.options.iter().find(no).map(|o| o.id.clone());
            let id = a.id.clone();
            self.answer(&id, &no.unwrap_or_default(), "nobody answered")
                .await?;
            return Ok(None);
        }
        let since = self.typed.map_or(Duration::ZERO, |t| t.elapsed());
        let still = Duration::from_millis(self.l.quiet_ms() as u64);
        if self.busy
            && self.confirm.is_none()
            && self.ask.is_none()
            && since > Duration::from_secs(2)
            && w.quiet() >= still
        {
            self.over().await?;
        } else if self.ready() {
            if let Some((item, text)) = self.queue.pop_front() {
                self.type_in(item, text).await?;
            } else if let Some(why) = self.book.over() {
                return Ok(Some(if self.interrupted { "user_stop" } else { why }));
            } else if self.active.elapsed() > IDLE {
                return Ok(Some("completed"));
            }
        }
        Ok(None)
    }

    fn ready(&mut self) -> bool {
        let Some(w) = &mut self.win else {
            return false;
        };
        let waits = self.ask.is_some() || self.held.is_some() || self.confirm.is_some();
        if self.busy || waits {
            return false;
        }
        let quiet = w.quiet();
        let drawn = w.bracketed() || quiet >= SETTLED || w.started.elapsed() > READY_MAX;
        let settling = |t: Instant| t.elapsed() < Duration::from_secs(2) || quiet < SETTLED;
        if !drawn || quiet < STILL || self.answered.is_some_and(settling) {
            return false;
        }
        if self.typed.is_some() || w.started.elapsed() > READY_MAX {
            return true;
        }
        // It draws its input early and loses what is typed before it loaded.
        let loading = |l: &str| self.l.starting.iter().any(|s| squash(s) == squash(l));
        !w.look().lines().any(loading)
    }

    async fn type_in(&mut self, item: Option<String>, text: String) -> Result<()> {
        // Again here: the switch may have been thrown since it was queued.
        let checked =
            kls_core::control::check(&self.book.core, "prompt", &self.book.s.id, "local harness");
        let checked = checked.await.map_err(|e| e.to_string());
        let Some(w) = &self.win else {
            return Ok(());
        };
        let bytes = match checked.and_then(|()| self.l.typed(&text, w.bracketed())) {
            Ok(b) => b,
            Err(why) => return self.book.refuse(item.as_deref(), &text, &why).await,
        };
        w.pty.write(&bytes);
        let now = Instant::now();
        (self.busy, self.typed, self.active) = (true, Some(now), now);
        self.interrupted = false;
        if self.source() == "screen" {
            self.echo = Some(Echo {
                item,
                text,
                bytes,
                tries: 1,
                until: now + ECHO,
            });
        } else {
            self.send();
            self.book.sent(item.is_some(), &text).await?;
            self.confirm = Some(Confirm {
                item,
                text,
                until: now + CONFIRM,
            });
        }
        self.save().await
    }

    /// Presses the key that sends what was typed.
    fn send(&self) {
        if let Some(w) = &self.win {
            let gap = self.l.input.submit_delay_ms.max(20);
            w.pty.wait(Duration::from_millis(gap));
            w.pty
                .write(launch::key(&self.l.input.submit).unwrap_or(b"\r"));
        }
    }

    /// Sends the typed text once the screen shows it. A harness that drew its
    /// input before it listened has lost it: it is typed once more.
    async fn echoed(&mut self) -> Result<()> {
        let Some(w) = &mut self.win else {
            return Ok(());
        };
        let squashed = squash(w.look());
        let shows = |e: &mut Echo| {
            let start: String = squash(&e.text).chars().take(40).collect();
            let many = e.text.contains('\n') || e.text.len() > 200;
            squashed.contains(&start) || (many && squashed.contains("pasted"))
        };
        if let Some(e) = self.echo.take_if(shows) {
            self.send();
            self.typed = Some(Instant::now());
            self.book.sent(e.item.is_some(), &e.text).await?;
            self.book.say("user", &e.text, "").await?;
            self.book.ack(e.item.as_deref(), "done", "").await;
            return Ok(());
        }
        let Some(e) = self.echo.as_mut().filter(|e| e.until <= Instant::now()) else {
            return Ok(());
        };
        if e.tries < TRIES {
            e.tries += 1;
            e.until = Instant::now() + ECHO;
            w.pty.write(&e.bytes);
            return Ok(());
        }
        if let Some(e) = self.echo.take() {
            self.busy = false;
            self.book
                .refuse(e.item.as_deref(), &e.text, NOT_TAKEN)
                .await?;
        }
        self.save().await
    }

    /// Finds a question on the screen, or that the one open is gone.
    async fn questions(&mut self) -> Result<()> {
        let Some(w) = &mut self.win else {
            return Ok(());
        };
        if self.l.dialogs.is_empty() || (!w.stale && self.ask.is_none()) {
            return Ok(());
        }
        let screen = w.look().to_string();
        let squashed = squash(&screen);
        if let Some(a) = &mut self.ask {
            if shows(a.dialog, &squashed) {
                a.gone = None;
            } else if a.gone.get_or_insert_with(Instant::now).elapsed() > ASK_GONE {
                self.ask = None;
                self.save().await?;
            }
            return Ok(());
        }
        if self.held.is_some_and(|d| shows(d, &squashed)) {
            return Ok(());
        }
        self.held = None;
        let Some(dialog) = self.l.dialogs.iter().find(|d| shows(d, &squashed)) else {
            return Ok(());
        };
        self.asked += 1;
        self.ask = Some(Ask {
            id: format!("dlg-{}-{}", self.asked, dialog.id),
            title: question(dialog, &screen),
            dialog,
            at: now_ms(),
            until: Instant::now() + ASK_WAIT,
            gone: None,
        });
        self.save().await
    }

    /// Answers the open question with its fixed keys, or says why not.
    async fn answer(&mut self, id: &str, decision: &str, why: &str) -> Result<Option<String>> {
        let Some(a) = self.ask.take_if(|a| a.id == id) else {
            return Ok(Some("that question is closed".into()));
        };
        let options = &a.dialog.options;
        let Some(o) = options.iter().find(|o| o.id == decision) else {
            let all: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
            let say = format!("answer with {}", all.join(", "));
            self.ask = Some(a);
            return Ok(Some(say));
        };
        if let Some(w) = &self.win {
            w.keys(&o.keys, 150);
        }
        self.held = Some(a.dialog);
        self.answered = Some(Instant::now());
        self.active = Instant::now();
        self.save().await?;
        let p = json!({"tool": a.dialog.id, "outcome": o.id, "reason": why});
        let kind = "harness.ask.answered";
        self.book
            .audit(kind, "harness question answered", p)
            .await?;
        Ok(None)
    }

    /// Takes one item of the inbox. True: it was told to stop.
    async fn take(&mut self, i: &InboxItem) -> Result<bool> {
        let refused = match InboxBody::of(i) {
            Err(e) => Some(format!("{e:#}")),
            Ok(InboxBody::Prompt { text, attachments }) => {
                match book::queued(&text, &attachments, self.queue.len()) {
                    Ok(p) => {
                        // It is answered once it is typed.
                        self.queue.push_back((Some(i.id.clone()), p));
                        return Ok(false);
                    }
                    Err(why) => Some(why),
                }
            }
            Ok(InboxBody::Answer {
                question_id,
                decision,
                ..
            }) => {
                // Again here: the switch may have been thrown since.
                let node = &self.book.s.id;
                match kls_core::control::check(&self.book.core, "answer", node, "local harness")
                    .await
                {
                    Ok(()) => self.answer(&question_id, &decision, "").await?,
                    Err(e) => Some(e.to_string()),
                }
            }
            Ok(InboxBody::Command { name, args }) => match name.as_str() {
                "stop" => {
                    self.book.ack(Some(&i.id), "done", "").await;
                    return Ok(true);
                }
                "interrupt" | "cancel" => {
                    self.interrupted = self.busy;
                    self.press(&self.l.keys.interrupt);
                    None
                }
                "key" => self.key(args.first().map_or("", String::as_str)).await,
                other => Some(format!("{} needs belai", clean_line(other, 40))),
            },
        };
        let status = if refused.is_some() { "refused" } else { "done" };
        let why = refused.unwrap_or_default();
        self.book.ack(Some(&i.id), status, &why).await;
        Ok(false)
    }

    fn press(&self, key: &str) {
        if let (Some(w), Some(b)) = (&self.win, launch::key(key).or(launch::key("esc"))) {
            w.pty.write(b);
        }
    }

    async fn key(&mut self, name: &str) -> Option<String> {
        if !self.l.keys.allow.iter().any(|k| k == name) {
            return Some("that is not a key it takes".into());
        }
        let checked = kls_core::control::check(
            &self.book.core,
            "harness_key",
            &self.book.s.id,
            "local harness",
        );
        if let Err(e) = checked.await {
            return Some(e.to_string());
        }
        self.press(name);
        self.active = Instant::now();
        None
    }

    fn source(&self) -> &'static str {
        match self.l.transcript.as_ref().is_some_and(tail::reads) {
            true => "native",
            false => "screen",
        }
    }

    async fn save(&self) -> Result<()> {
        let state = match (&self.ask, self.busy || !self.queue.is_empty()) {
            (Some(_), _) => "waiting",
            (None, true) => "live",
            (None, false) => "idle",
        };
        let option = |o: &launch::Choice| AskOption {
            id: o.id.clone(),
            label: o.label.clone(),
        };
        let ask = self.ask.as_ref().map(|a| PendingAsk {
            id: a.id.clone(),
            kind: "permission".into(),
            title: a.title.clone(),
            options: a.dialog.options.iter().map(option).collect(),
            asked_at: a.at,
            ..Default::default()
        });
        self.book
            .save(Now {
                state,
                ask,
                answers: true,
                source: self.source(),
            })
            .await
    }
}
