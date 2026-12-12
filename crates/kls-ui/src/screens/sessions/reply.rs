//! Replies to a session: the question it waits on, and the composer.

use super::{Screen, relay_text};
use crate::kit::dialog::{go_button, plain_button};
use crate::kit::field::{Field, GAP, help_line, weight};
use crate::model::Model;
use crate::theme::palette;
use crate::{icons, kit};
use egui::{Align, Layout, RichText, Ui};
use kls_core::belai::{Accepts, PendingAsk};
use kls_core::sessions::{Composed, Session, composer_completions, parse_composer};

/// An option label longer than this gets a line of its own.
const SHORT: usize = 28;

#[derive(Clone, Debug, Default, PartialEq)]
struct Choice {
    label: String,
    description: String,
}

/// One question of a clarify questionnaire.
#[derive(Clone, Debug, Default, PartialEq)]
struct Group {
    context: String,
    multi: bool,
    options: Vec<Choice>,
}

impl Group {
    /// Every option fits beside the others and needs no explanation.
    fn short(&self) -> bool {
        let fits = |o: &Choice| o.description.is_empty() && o.label.chars().count() <= SHORT;
        self.options.iter().all(fits)
    }
}

fn groups(json: &str) -> Option<Vec<Group>> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let s = |v: &serde_json::Value, k: &str| v[k].as_str().unwrap_or_default().to_string();
    let group = |g: &serde_json::Value| Group {
        context: s(g, "context"),
        multi: g["multi"].as_bool().unwrap_or(false),
        options: g["options"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|o| Choice {
                label: s(o, "label"),
                description: s(o, "description"),
            })
            .collect(),
    };
    Some(v["groups"].as_array()?.iter().map(group).collect())
}

/// The answer JSON; a question with nothing chosen is skipped.
fn payload(picked: &[Vec<bool>]) -> String {
    let answers: Vec<serde_json::Value> = picked
        .iter()
        .enumerate()
        .map(|(gi, g)| {
            let chosen: Vec<usize> = (0..g.len()).filter(|i| g[*i]).collect();
            if chosen.is_empty() {
                serde_json::json!({ "group": gi, "skipped": true })
            } else {
                serde_json::json!({ "group": gi, "chosen": chosen })
            }
        })
        .collect();
    serde_json::json!({ "answers": answers }).to_string()
}

/// What Answer will do with these picks.
fn say(picked: &[Vec<bool>]) -> &'static str {
    let open = picked.iter().filter(|g| !g.contains(&true)).count();
    match (open, picked.len()) {
        (0, _) => "The session continues when you answer.",
        (_, 1) => "Nothing chosen: the question is skipped.",
        (o, n) if o == n => "Nothing chosen: every question is skipped.",
        _ => "Questions with nothing chosen are skipped.",
    }
}

fn group_ui(ui: &mut Ui, gi: usize, g: &Group, picked: &mut [bool]) {
    let p = palette(ui.ctx());
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        // Wrapped here: a field's own label keeps to one line.
        ui.add(egui::Label::new(weight(&g.context, 500.0).size(13.5).color(p.text)).wrap());
        let name = if g.context.is_empty() {
            "Choose"
        } else {
            &g.context
        };
        if !g.short() {
            for (oi, o) in g.options.iter().enumerate() {
                let mut on = picked[oi];
                if Field::new(&o.label)
                    .salt((gi, oi))
                    .help(&o.description)
                    .check(ui, &mut on)
                    .changed()
                {
                    if !g.multi {
                        picked.fill(false);
                    }
                    picked[oi] = on;
                }
            }
        } else if g.multi {
            let keys: Vec<String> = (0..g.options.len()).map(|i| i.to_string()).collect();
            let all: Vec<(&str, &str)> = keys
                .iter()
                .zip(&g.options)
                .map(|(k, o)| (k.as_str(), o.label.as_str()))
                .collect();
            let mut on: Vec<String> = keys
                .iter()
                .zip(picked.iter())
                .filter(|(_, on)| **on)
                .map(|(k, _)| k.clone())
                .collect();
            if Field::bare(name)
                .salt(gi)
                .choices(ui, &mut on, &all)
                .changed()
            {
                for (k, v) in keys.iter().zip(picked.iter_mut()) {
                    *v = on.contains(k);
                }
            }
        } else {
            let all: Vec<(Option<usize>, &str)> = g
                .options
                .iter()
                .enumerate()
                .map(|(i, o)| (Some(i), o.label.as_str()))
                .collect();
            let mut on = picked.iter().position(|x| *x);
            if Field::bare(name)
                .salt(gi)
                .segments(ui, &mut on, &all)
                .changed()
            {
                for (i, v) in picked.iter_mut().enumerate() {
                    *v = Some(i) == on;
                }
            }
        }
    });
}

/// A sentence on the left, buttons on the right.
fn foot(ui: &mut Ui, say: &str, buttons: impl FnOnce(&mut Ui)) {
    let p = palette(ui.ctx());
    let size = egui::vec2(ui.available_width(), 36.0);
    ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        buttons(ui);
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let text = RichText::new(say).size(12.5).color(p.muted);
            ui.add(egui::Label::new(text).truncate());
        });
    });
}

fn title(ui: &mut Ui, text: &str) {
    let p = palette(ui.ctx());
    scroll(ui, "ask_title", 120.0, |ui| {
        ui.add(egui::Label::new(weight(text, 600.0).size(17.0).color(p.text)).wrap());
    });
}

/// `add` in at most `high` (never less than 120), scrolled when it is taller.
fn scroll(ui: &mut Ui, id: &str, high: f32, add: impl FnOnce(&mut Ui)) {
    egui::ScrollArea::vertical()
        .id_salt(id)
        .max_height(high.max(120.0))
        .min_scrolled_height(high.max(120.0))
        .auto_shrink([false, true])
        .show(ui, add);
}

/// The gold panel of an open question.
fn panel(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    kit::glow(ui)
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 12.0;
            add(ui)
        });
}

/// What the composer says about the text in it.
#[derive(Clone, Debug, PartialEq)]
struct Composing {
    label: &'static str,
    help: String,
    /// Why it cannot be sent.
    error: &'static str,
    ready: bool,
    /// A command name is being typed.
    completes: bool,
}

fn composing(text: &str, accepts: Option<&Accepts>, node: &str) -> Composing {
    let typed = text.trim_start();
    let queued = "Queued until the agent is idle. Ctrl+Enter sends.";
    let mut c = Composing {
        label: "Message",
        help: queued.into(),
        error: "",
        ready: !text.trim().is_empty(),
        // `//` starts a prompt, not a command.
        completes: typed.starts_with('/')
            && !typed.starts_with("//")
            && !typed.contains(char::is_whitespace),
    };
    match parse_composer(text) {
        Composed::Prompt => {}
        Composed::Command(..) => {
            c.label = "Command";
            c.help = "Start with // to send a message that begins with a slash.".into();
        }
        Composed::Shell(cmd) => {
            c.label = "Shell command";
            c.help = format!("Runs on {node}, in the session directory. Ctrl+Enter sends.");
            if !accepts.is_some_and(|a| a.shell) {
                c.error = "No shell: this session takes no shell commands.";
                c.ready = false;
            }
            c.ready &= !cmd.is_empty();
        }
    }
    c
}

impl Screen {
    /// A question sent as plain text.
    pub(super) fn answer_ui(&mut self, ui: &mut Ui, model: &Model, s: &Session) {
        let p = palette(ui.ctx());
        panel(ui, |ui| {
            help_line(ui, "The agent is waiting for you", p.muted);
            title(ui, &s.pending_question);
            let r = Field::bare("Answer").text(ui, &mut self.answer);
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let ready = !self.answer.trim().is_empty();
            let mut go = enter && ready;
            foot(ui, "The session continues when you answer.", |ui| {
                let label = icons::label(icons::CHAT_CIRCLE_DOTS, "Answer");
                go |= go_button(ui, &label, ready).clicked();
            });
            if go {
                let (sid, qid) = (s.id.clone(), s.pending_question_id.clone());
                let text = std::mem::take(&mut self.answer).trim().to_string();
                model.act(move |m| async move {
                    m.core().queue_answer(&sid, &qid, &text).await?;
                    Ok(None)
                });
            }
        });
    }

    /// A structured ask: one button per option the host listed, or a form
    /// built from a clarify questionnaire. Every string is the host's or a
    /// model's text and is shown as plain text only.
    pub(super) fn ask_ui(
        &mut self,
        ui: &mut Ui,
        model: &Model,
        s: &Session,
        ask: &PendingAsk,
        accepts: Option<&Accepts>,
    ) {
        let p = palette(ui.ctx());
        let takes = accepts.is_none_or(|a| a.answers);
        panel(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let what = ask.kind.replace('_', " ");
                let text = format!("The agent is waiting for you · {what}");
                ui.label(RichText::new(text).size(12.5).color(p.muted));
                if !ask.tool.is_empty() {
                    kit::chip(ui, &icons::label(icons::WRENCH, &ask.tool), p.muted);
                }
                if !takes {
                    kit::chip(ui, &icons::label(icons::LOCK_SIMPLE, "Host only"), p.muted);
                }
            });
            title(ui, &ask.title);
            if !takes {
                help_line(
                    ui,
                    "The host does not take answers from here. Answer it there.",
                    p.muted,
                );
                return;
            }
            let send = |decision: &str, payload: String, note: String| {
                let (sid, aid, decision) = (s.id.clone(), ask.id.clone(), decision.to_string());
                model.act(move |m| async move {
                    m.core()
                        .queue_ask_answer(&sid, &aid, &decision, &payload, &note)
                        .await?;
                    Ok(None)
                });
            };
            match ask.kind.as_str() {
                "clarify" | "mode_choice" => self.clarify_ui(ui, ask, send),
                "relay_review" => self.relay_ui(ui, ask, send),
                _ => self.options_ui(ui, ask, send),
            }
        });
    }

    /// A permission, a plan to review or a question with fixed answers.
    fn options_ui(&mut self, ui: &mut Ui, ask: &PendingAsk, send: impl Fn(&str, String, String)) {
        match ask.kind.as_str() {
            "question" => {
                Field::new("Answer").text(ui, &mut self.answer);
            }
            "plan_review" => {
                Field::new("Note")
                    .optional()
                    .hint("Anything the agent should know")
                    .text(ui, &mut self.answer);
            }
            _ => {}
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(10.0, 8.0);
            let mut main = true;
            for o in &ask.options {
                let deny = o.id == "deny" || o.id == "stay";
                let icon = if deny { icons::X } else { icons::CHECK };
                let label = icons::label(icon, &o.label);
                // One gold action: the first that lets the session go on.
                let r = if !deny && std::mem::take(&mut main) {
                    go_button(ui, &label, true)
                } else {
                    plain_button(ui, &label, true)
                };
                if r.clicked() {
                    send(&o.id, String::new(), self.answer.trim().into());
                    self.answer.clear();
                }
            }
        });
    }

    fn clarify_ui(&mut self, ui: &mut Ui, ask: &PendingAsk, send: impl Fn(&str, String, String)) {
        let Some(gs) = groups(&ask.questions_json) else {
            ui.label(icons::label(icons::WARNING, "Unreadable questionnaire"));
            return;
        };
        let fits = self.clarify.1.len() == gs.len()
            && self
                .clarify
                .1
                .iter()
                .zip(&gs)
                .all(|(p, g)| p.len() == g.options.len());
        if self.clarify.0 != ask.id || !fits {
            let none = gs.iter().map(|g| vec![false; g.options.len()]).collect();
            self.clarify = (ask.id.clone(), none);
        }
        // Only the questions scroll: the buttons stay in view.
        scroll(
            ui,
            "ask_groups",
            ui.ctx().content_rect().height() - 740.0,
            |ui| {
                ui.spacing_mut().item_spacing.y = GAP;
                for (gi, g) in gs.iter().enumerate() {
                    group_ui(ui, gi, g, &mut self.clarify.1[gi]);
                }
            },
        );
        foot(ui, say(&self.clarify.1), |ui| {
            let label = icons::label(icons::CHAT_CIRCLE_DOTS, "Answer");
            if go_button(ui, &label, true).clicked() {
                send("", payload(&self.clarify.1), String::new());
            }
            if plain_button(ui, "Decline", true).clicked() {
                let no = serde_json::json!({ "decline": true }).to_string();
                send("", no, String::new());
            }
        });
    }

    /// A relay review (#45): the drafted handoff, approved, edited or
    /// dropped. The draft is a model's text, shown as plain text.
    fn relay_ui(&mut self, ui: &mut Ui, ask: &PendingAsk, send: impl Fn(&str, String, String)) {
        let draft = relay_text(&ask.relay_json);
        if self.relay_edit.0 != ask.id {
            self.relay_edit = (ask.id.clone(), draft.clone());
        }
        Field::new("Handoff").area(ui, &mut self.relay_edit.1, 6);
        let edited = self.relay_edit.1.trim() != draft.trim();
        let has = |id: &str| ask.options.iter().any(|o| o.id == id);
        let say = if edited {
            "Your edited handoff is sent."
        } else {
            "Edit the handoff, or approve it as it is."
        };
        foot(ui, say, |ui| {
            if has("approve")
                && !edited
                && go_button(ui, &icons::label(icons::CHECK, "Approve"), true).clicked()
            {
                send("approve", String::new(), String::new());
            }
            let some = !self.relay_edit.1.trim().is_empty();
            if has("edit")
                && edited
                && go_button(ui, &icons::label(icons::PENCIL_SIMPLE, "Send edit"), some).clicked()
            {
                send("edit", String::new(), self.relay_edit.1.clone());
            }
            if has("drop") && plain_button(ui, "Drop", true).clicked() {
                send("drop", String::new(), String::new());
            }
        });
    }

    /// The prompt box: `/name args` sends a session command (completed from
    /// what the session lists), `!cmd` a shell line when the session takes
    /// shell, anything else a prompt. Core refuses all three under the kill
    /// switch.
    pub(super) fn composer_ui(
        &mut self,
        ui: &mut Ui,
        model: &Model,
        session_id: &str,
        node: &str,
        accepts: Option<&Accepts>,
        files: bool,
    ) {
        let c = composing(&self.composer, accepts, node);
        let prompt = matches!(parse_composer(&self.composer), Composed::Prompt);
        let storing = prompt && self.composer_attach.storing();
        let ready = c.ready && !storing;
        ui.spacing_mut().item_spacing.y = 8.0;
        let Self {
            composer,
            composer_attach: attach,
            ..
        } = self;
        let mut go = false;
        // One id whatever the label says, so typing `/` keeps the cursor.
        let p = palette(ui.ctx());
        ui.label(weight(c.label, 500.0).size(13.0).color(p.text));
        let r = Field::bare("Message the agent. Type / for a command or ! for a shell command.")
            .help(c.help)
            .error(c.error)
            .area_with(ui, composer, 2, |ui, _| {
                ui.set_min_height(36.0);
                if prompt && files {
                    attach.bar(ui);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = icons::label(icons::PAPER_PLANE_TILT, "Send");
                    go = go_button(ui, &label, ready).clicked();
                });
            });
        let key =
            r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter) && i.modifiers.command);
        if prompt && files {
            attach.ui(ui, model, &format!("sessions/composer/{session_id}"));
        }
        if c.completes {
            let all = composer_completions(accepts, composer.trim_start());
            if !all.is_empty() {
                help_line(ui, "Commands this session takes", p.muted);
            }
            ui.horizontal_wrapped(|ui| {
                for o in all.iter().take(12) {
                    if kit::pill(ui, &format!("/{o}"), false).clicked() {
                        *composer = format!("/{o} ");
                    }
                }
            });
        }
        if (go || key) && ready {
            let (sid, text) = (session_id.to_string(), self.composer.trim().to_string());
            // #53: a prompt with attachments takes the checked path (caps,
            // host feature, kill switch, audit with the hashes).
            let atts = if prompt {
                self.composer_attach.list()
            } else {
                Vec::new()
            };
            model.act(move |m| async move {
                if atts.is_empty() {
                    m.core().queue_composer(&sid, &text, "owner").await?;
                } else {
                    kls_core::attachments::queue_prompt(m.core(), &sid, &text, atts, "owner")
                        .await?;
                }
                Ok(None)
            });
            self.composer.clear();
            if prompt {
                self.composer_attach.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_questionnaire_is_read_with_nothing_chosen() {
        let q = r#"{"groups":[
            {"context":"Delay","options":[{"label":"Fixed"},{"label":"Growing","description":"Doubles"}]},
            {"context":"Where","multi":true,"options":[{"label":"Email"}]}]}"#;
        let g = groups(q).unwrap();
        assert_eq!((g.len(), g[0].options.len()), (2, 2));
        assert!(!g[0].multi && g[1].multi);
        assert!(!g[0].short(), "a description needs its own line");
        assert!(g[1].short());
        assert!(groups("{}").is_none() && groups("no").is_none());
    }

    #[test]
    fn answers_keep_their_format_and_skip_what_is_open() {
        let picked = [vec![false, true], vec![false, false], vec![true, true]];
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&payload(&picked)).unwrap(),
            serde_json::json!({ "answers": [
                { "group": 0, "chosen": [1] },
                { "group": 1, "skipped": true },
                { "group": 2, "chosen": [0, 1] },
            ]})
        );
        assert_eq!(say(&picked), "Questions with nothing chosen are skipped.");
        assert!(say(&picked[..1]).contains("continues"));
        assert!(say(&picked[1..2]).contains("the question is skipped"));
    }

    #[test]
    fn the_composer_names_what_it_sends() {
        let shell = Accepts {
            shell: true,
            ..Default::default()
        };
        let c = |t: &str| composing(t, Some(&shell), "box");
        assert_eq!((c("hi").label, c("hi").ready), ("Message", true));
        assert!(!c("  ").ready);
        assert_eq!(c("/compact now").label, "Command");
        assert!(c("/comp").completes && c("/").completes);
        assert!(!c("/compact now").completes);
        let double = c("//usr/bin is full");
        assert_eq!((double.label, double.ready), ("Message", true));
        assert!(!c("//usr").completes, "`//` starts a prompt");
        assert!(c("!ls").ready && c("!ls").help.contains("Runs on box"));
        assert!(!c("!").ready);
        let no = composing("!ls", None, "box");
        assert!(!no.ready && no.error.starts_with("No shell"));
    }
}
