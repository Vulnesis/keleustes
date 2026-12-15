//! What Keleustes applies to a session after it starts, before it hands the
//! session to the person: settings the harness cannot take at launch, and
//! lines the person asked to send first.
//!
//! A hand-off is armed with the dispatch and goes **starting** (the session
//! does not exist or is not idle yet) → **applying** (step n of m) →
//! **ready**. Each step waits for the session to be idle and for the one
//! before to be answered. A step the host cannot take is skipped, and one
//! that fails or goes unanswered for [`STEP_TIMEOUT_MS`] is noted; neither
//! stops the hand-off. A session that ends or never starts makes it ready at
//! once, with a note. Every change emits [`kinds::HANDOFF_UPDATED`].

use crate::Core;
use anyhow::Result;
use kls_store::handoffs::Handoff;
use serde::{Deserialize, Serialize};

pub mod kinds {
    /// Subject: the session id once there is one, else the dispatch id.
    /// Data: the [`super::View`].
    pub const HANDOFF_UPDATED: &str = "handoff.updated";
}

/// A step unanswered for this long is noted as failed and passed over.
pub const STEP_TIMEOUT_MS: i64 = 10 * 60 * 1000;
/// At most this many steps in one hand-off.
pub const MAX_STEPS: usize = 20;
/// At most this many bytes in one step.
pub const MAX_STEP: usize = 8 << 10;

/// The origin the hand-off's prompts and commands are queued for.
pub const ORIGIN: &str = "owner";

/// One thing to apply.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Step {
    /// Sent as a prompt; the next step waits for its answer.
    Prompt { text: String },
    /// A session control (`/mode plan`), where the host takes it.
    Command { name: String, args: Vec<String> },
}

impl Step {
    /// The step one typed line asks for: `/name args` is a control, anything
    /// else a prompt. None for a blank line.
    pub fn line(l: &str) -> Option<Step> {
        let l = l.trim();
        if l.is_empty() {
            return None;
        }
        if let Some(rest) = l.strip_prefix('/') {
            let mut w = rest.split_whitespace();
            let name = w.next().unwrap_or_default().to_string();
            return Some(Step::Command {
                name,
                args: w.map(String::from).collect(),
            });
        }
        Some(Step::Prompt { text: l.into() })
    }

    /// How it reads in the plan and the banner.
    pub fn label(&self) -> String {
        match self {
            Step::Prompt { text } => {
                let first = text.lines().next().unwrap_or_default();
                let short: String = first.chars().take(60).collect();
                if short.len() < text.len() {
                    format!("Send “{short}…”")
                } else {
                    format!("Send “{short}”")
                }
            }
            Step::Command { name, args } if args.is_empty() => format!("/{name}"),
            Step::Command { name, args } => format!("/{name} {}", args.join(" ")),
        }
    }
}

/// The steps of typed lines, or why they cannot be applied.
pub fn steps_of(lines: &str) -> std::result::Result<Vec<Step>, String> {
    let steps: Vec<Step> = lines.lines().filter_map(Step::line).collect();
    check(&steps)?;
    Ok(steps)
}

fn check(steps: &[Step]) -> std::result::Result<(), String> {
    if steps.len() > MAX_STEPS {
        return Err(format!("at most {MAX_STEPS} steps before hand-off"));
    }
    let name_ok = |n: &str| {
        !n.is_empty()
            && n.len() <= 64
            && n.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    for s in steps {
        let size = match s {
            Step::Prompt { text } => text.len(),
            Step::Command { name, args } => {
                if !name_ok(name) {
                    return Err(format!("/{name} is not a command"));
                }
                name.len() + args.iter().map(String::len).sum::<usize>()
            }
        };
        if size > MAX_STEP {
            return Err("a step is too long".into());
        }
    }
    Ok(())
}

/// What became of one step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub step: usize,
    pub label: String,
    /// "applied", "skipped", "failed".
    pub outcome: String,
    pub detail: String,
}

/// A hand-off as the Screen tab shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub dispatch_id: String,
    pub session_id: String,
    /// "starting", "applying", "ready".
    pub state: String,
    pub done: usize,
    pub total: usize,
    /// The label of the step in flight or next.
    pub current: String,
    pub notes: Vec<Note>,
}

impl View {
    /// The person's input waits until it is ready.
    pub fn locked(&self) -> bool {
        self.state != READY
    }
}

pub const STARTING: &str = "starting";
pub const APPLYING: &str = "applying";
pub const READY: &str = "ready";

fn view(h: &Handoff) -> View {
    let steps: Vec<Step> = serde_json::from_str(&h.steps).unwrap_or_default();
    let notes: Vec<Note> = serde_json::from_str(&h.notes).unwrap_or_default();
    let done = h.done.max(0) as usize;
    View {
        dispatch_id: h.dispatch_id.clone(),
        session_id: h.session_id.clone(),
        state: h.state.clone(),
        done,
        total: steps.len(),
        current: steps.get(done).map(Step::label).unwrap_or_default(),
        notes,
    }
}

/// Arms a hand-off for `dispatch_id`. Nothing is stored for no steps: the
/// session is the person's as soon as it starts.
pub async fn arm(core: &Core, dispatch_id: &str, steps: &[Step]) -> Result<()> {
    if steps.is_empty() {
        return Ok(());
    }
    check(steps).map_err(anyhow::Error::msg)?;
    let h = Handoff {
        dispatch_id: dispatch_id.into(),
        steps: serde_json::to_string(steps)?,
        state: STARTING.into(),
        notes: "[]".into(),
        ..Default::default()
    };
    core.store().put_handoff(&h).await?;
    publish(core, &h).await;
    advance(core, dispatch_id).await
}

/// The hand-off of a session, if it has one.
pub async fn of_session(core: &Core, session_id: &str) -> Result<Option<View>> {
    Ok(core
        .store()
        .handoff_of_session(session_id)
        .await?
        .map(|h| view(&h)))
}

/// Moves hand-offs on when what they wait for changes. Called for every
/// event by the sweeps.
pub async fn on_event(core: &Core, ev: &kls_store::Event) {
    use super::kinds::*;
    let dispatch = match ev.kind.as_str() {
        DISPATCH_UPDATED => Some(ev.subject.clone()),
        SESSION_UPSERTED | SESSION_INBOX | SESSION_ENDED => {
            match core.store().handoff_of_session(&ev.subject).await {
                Ok(Some(h)) if h.state != READY => Some(h.dispatch_id),
                Ok(_) => None,
                Err(e) => {
                    tracing::debug!(session = %ev.subject, "handoff lookup: {e:#}");
                    None
                }
            }
        }
        _ => None,
    };
    if let Some(d) = dispatch
        && let Err(e) = advance(core, &d).await
    {
        tracing::warn!(dispatch = %d, "handoff: {e:#}");
    }
}

/// Moves on every hand-off not yet ready (a step that timed out, or one
/// left by a restart). Called on the sweeps' tick.
pub async fn sweep(core: &Core) {
    let Ok(open) = core.store().open_handoffs().await else {
        return;
    };
    for h in open {
        if let Err(e) = advance(core, &h.dispatch_id).await {
            tracing::warn!(dispatch = %h.dispatch_id, "handoff: {e:#}");
        }
    }
}

async fn publish(core: &Core, h: &Handoff) {
    let subject = match h.session_id.as_str() {
        "" => &h.dispatch_id,
        s => s,
    };
    let _ = core.emit(kinds::HANDOFF_UPDATED, subject, &view(h)).await;
}

/// Applies what it can of `dispatch_id`'s hand-off now.
pub async fn advance(core: &Core, dispatch_id: &str) -> Result<()> {
    let store = core.store();
    let Some(mut h) = store.handoff(dispatch_id).await? else {
        return Ok(());
    };
    if h.state == READY {
        return Ok(());
    }
    let before = h.clone();
    let steps: Vec<Step> = serde_json::from_str(&h.steps)?;
    let mut notes: Vec<Note> = serde_json::from_str(&h.notes).unwrap_or_default();
    let note = |notes: &mut Vec<Note>, i: usize, outcome: &str, detail: &str| {
        notes.push(Note {
            step: i,
            label: steps.get(i).map(Step::label).unwrap_or_default(),
            outcome: outcome.into(),
            detail: detail.into(),
        });
    };
    // Gives up on the steps left, each noted with why.
    let give_up = |notes: &mut Vec<Note>, from: usize, why: &str| {
        for i in from..steps.len() {
            note(notes, i, "failed", why);
        }
    };
    let d = store.dispatch(dispatch_id).await?;
    let failed = d.as_ref().is_none_or(|d| d.status == "failed");
    if h.session_id.is_empty()
        && let Some(d) = &d
    {
        h.session_id = d.session_id.clone();
    }
    let session = match h.session_id.as_str() {
        "" => None,
        s => store.session(s).await?,
    };
    let now = kls_store::now_ms();
    if failed {
        give_up(&mut notes, h.done as usize, "the session did not start");
        h.done = steps.len() as i64;
        h.waiting.clear();
    } else if let Some(s) = &session {
        if !s.is_open() {
            give_up(&mut notes, h.done as usize, "the session ended");
            h.done = steps.len() as i64;
            h.waiting.clear();
        } else {
            apply(core, &mut h, s, &steps, &mut notes, now).await?;
        }
    }
    let total = steps.len() as i64;
    h.state = if h.done >= total && h.waiting.is_empty() {
        READY
    } else if h.done > 0 || !h.waiting.is_empty() {
        APPLYING
    } else {
        STARTING
    }
    .into();
    h.notes = serde_json::to_string(&notes)?;
    if h != before {
        store.put_handoff(&h).await?;
        publish(core, &h).await;
    }
    Ok(())
}

async fn apply(
    core: &Core,
    h: &mut Handoff,
    s: &kls_store::sessions::Session,
    steps: &[Step],
    notes: &mut Vec<Note>,
    now: i64,
) -> Result<()> {
    let store = core.store();
    let mut note = |i: usize, outcome: &str, detail: &str| {
        notes.push(Note {
            step: i,
            label: steps.get(i).map(Step::label).unwrap_or_default(),
            outcome: outcome.into(),
            detail: detail.into(),
        });
    };
    if !h.waiting.is_empty() {
        let item = store.inbox_item(&h.waiting).await?;
        let i = h.done as usize;
        match item.as_ref().map(|i| i.status.as_str()) {
            Some("done") => note(i, "applied", ""),
            Some("failed" | "refused") => {
                let why = item.map(|i| i.detail).unwrap_or_default();
                note(
                    i,
                    "failed",
                    if why.is_empty() {
                        "the host refused it"
                    } else {
                        &why
                    },
                );
            }
            None => note(i, "failed", "the step was lost"),
            Some(_) if now - h.updated_at >= STEP_TIMEOUT_MS => {
                note(i, "failed", "no answer in 10 minutes")
            }
            Some(_) => return Ok(()),
        }
        h.waiting.clear();
        h.done += 1;
    }
    // Each step starts on an idle session, so a prompt is not queued behind
    // the first one or the person's own.
    if s.state != "idle" {
        return Ok(());
    }
    let accepts = store
        .session_extras(&s.id)
        .await?
        .and_then(|x| x.accepts)
        .unwrap_or_default();
    while (h.done as usize) < steps.len() {
        let i = h.done as usize;
        let queued = match &steps[i] {
            Step::Command { name, args } => {
                let takes = accepts
                    .controls_allowed
                    .iter()
                    .chain(&accepts.commands)
                    .any(|c| c.trim_start_matches('/') == name);
                if !accepts.controls || !takes {
                    note(i, "skipped", &format!("the host takes no /{name} here"));
                    h.done += 1;
                    continue;
                }
                core.queue_command_from(&s.id, name, args, ORIGIN).await
            }
            Step::Prompt { text } => core.queue_prompt_from(&s.id, text, ORIGIN).await,
        };
        match queued {
            Ok(item) => {
                h.waiting = item.id;
                return Ok(());
            }
            Err(e) => {
                note(i, "failed", &format!("{e:#}"));
                h.done += 1;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_become_steps() {
        let s = steps_of("/mode plan\n\n  Read AGENTS.md first.\n/fast").unwrap();
        assert_eq!(
            s,
            [
                Step::Command {
                    name: "mode".into(),
                    args: vec!["plan".into()]
                },
                Step::Prompt {
                    text: "Read AGENTS.md first.".into()
                },
                Step::Command {
                    name: "fast".into(),
                    args: vec![]
                },
            ]
        );
        assert_eq!(s[0].label(), "/mode plan");
        assert_eq!(s[1].label(), "Send “Read AGENTS.md first.”");
        assert!(steps_of("/").unwrap_err().contains("not a command"));
        assert!(steps_of("/a;b").unwrap_err().contains("not a command"));
        assert!(
            steps_of(&"x\n".repeat(MAX_STEPS + 1))
                .unwrap_err()
                .contains("at most")
        );
        assert!(
            steps_of(&"x".repeat(MAX_STEP + 1))
                .unwrap_err()
                .contains("too long")
        );
    }
}
