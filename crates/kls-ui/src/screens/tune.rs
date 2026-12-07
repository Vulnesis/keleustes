//! Tune: a session whose only job is changing this Keleustes' own
//! configuration (`kls_core::selfops`). Choosing a model tries it first; one
//! that fails cannot start a session. Reads run by themselves; every write
//! is shown and waits for Apply.

use std::sync::{Arc, Mutex};

use egui::RichText;
use kls_core::selfops::{self, Entry, ProviderChoice, Session, Target, Verdict};

use crate::loader::Loader;
use crate::model::Model;
use crate::theme::palette;
use crate::{icons, kit};

pub const READY: bool = true;

/// The model a session would use (a router picks one) and how it did.
type Tried = Result<(Target, Verdict), String>;

#[derive(Default)]
struct Slot {
    /// What is drawn. A turn works on a copy and puts it back.
    session: Option<Session>,
    /// The turn under way.
    turn: Option<Turn>,
    starting: bool,
    /// The chosen model and its trial (`None`: under way).
    trial: Option<(Target, Option<Tried>)>,
    /// Bumped by "New session", so a late answer is dropped.
    generation: u64,
    error: String,
}

pub struct Screen {
    choices: Loader<Vec<ProviderChoice>>,
    slot: Arc<Mutex<Slot>>,
    /// The chosen provider (id, local). Nothing is chosen at first: a trial
    /// costs tokens.
    provider: Option<(String, bool)>,
    input: String,
    /// The name typed to confirm the pending change.
    typed: String,
}

#[derive(Clone)]
enum Turn {
    Send(String),
    /// Apply or reject, with the name typed for it.
    Decide(bool, String),
}

impl Screen {
    pub fn new(model: &Model) -> Self {
        Self {
            choices: Loader::new(model, &["llm.", "vault.", "budget."], |core| async move {
                selfops::choices(&core).await
            }),
            slot: Arc::default(),
            provider: None,
            input: String::new(),
            typed: String::new(),
        }
    }

    pub fn focus(&mut self, _id: &str) {}

    fn turn(&self, model: &Model, turn: Turn) {
        let (mut session, generation) = {
            let mut s = self.slot.lock().unwrap();
            if s.turn.is_some() {
                return;
            }
            let Some(session) = s.session.clone() else {
                return;
            };
            s.turn = Some(turn.clone());
            s.error.clear();
            (session, s.generation)
        };
        let slot = self.slot.clone();
        model.act(move |m| async move {
            let r = match turn {
                Turn::Send(t) => session.send(m.core(), &t).await,
                Turn::Decide(apply, typed) => session.decide(m.core(), apply, &typed).await,
            };
            let mut s = slot.lock().unwrap();
            if s.generation == generation {
                s.turn = None;
                s.session = Some(session);
                if let Err(e) = r {
                    s.error = format!("{e:#}");
                }
            }
            drop(s);
            m.egui_ctx().request_repaint();
            Ok(None)
        });
    }

    fn start(&self, model: &Model, target: Target) {
        let generation = {
            let mut s = self.slot.lock().unwrap();
            if s.starting {
                return;
            }
            s.starting = true;
            s.error.clear();
            s.generation
        };
        let slot = self.slot.clone();
        model.act(move |m| async move {
            let r = Session::start(m.core(), target).await;
            let mut s = slot.lock().unwrap();
            if s.generation == generation {
                s.starting = false;
                match r {
                    Ok(session) => s.session = Some(session),
                    Err(e) => s.error = format!("{e:#}"),
                }
            }
            drop(s);
            m.egui_ctx().request_repaint();
            Ok(None)
        });
    }

    /// Tries the model just chosen.
    fn evaluate(&self, model: &Model, target: Target) {
        {
            let mut s = self.slot.lock().unwrap();
            s.trial = Some((target.clone(), None));
            s.error.clear();
        }
        let slot = self.slot.clone();
        model.act(move |m| async move {
            let r = selfops::choose(m.core(), &target)
                .await
                .map_err(|e| format!("{e:#}"));
            let mut s = slot.lock().unwrap();
            // Another model may have been chosen meanwhile.
            if let Some((t, done)) = s.trial.as_mut()
                && *t == target
            {
                *done = Some(r);
            }
            drop(s);
            m.egui_ctx().request_repaint();
            Ok(None)
        });
    }

    fn start_ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        let p = palette(ui.ctx());
        let choices = match self.choices.get() {
            Some(Ok(c)) => c,
            Some(Err(e)) => {
                ui.colored_label(p.red, e);
                return;
            }
            None => {
                ui.spinner();
                return;
            }
        };
        if choices.is_empty() {
            kit::empty(
                ui,
                icons::WRENCH,
                "No provider yet. Turn one on under Local models, or add a key under Vault.",
            );
            return;
        }
        let (trial, starting, error) = {
            let s = self.slot.lock().unwrap();
            (s.trial.clone(), s.starting, s.error.clone())
        };
        let label = |c: &ProviderChoice| {
            format!("{} · {}", c.name, if c.local { "local" } else { "remote" })
        };
        let find = |key: &Option<(String, bool)>| {
            key.as_ref()
                .and_then(|(id, local)| choices.iter().find(|c| c.id == *id && c.local == *local))
        };
        ui.label(
            "Change settings, budgets, workflows, agents, skills, recommendations and the \
             Vulnesis products on your hosts by asking. Nothing is written until you apply it.",
        );
        ui.add_space(8.0);
        let mut chosen: Option<Target> = None;
        ui.horizontal_wrapped(|ui| {
            kit::field(ui, "Provider", |ui| {
                let now = find(&self.provider).map_or("Choose a provider".into(), label);
                egui::ComboBox::from_id_salt("tune_provider")
                    .selected_text(now)
                    .show_ui(ui, |ui| {
                        for c in &choices {
                            let key = Some((c.id.clone(), c.local));
                            if ui
                                .selectable_value(&mut self.provider, key, label(c))
                                .changed()
                            {
                                self.slot.lock().unwrap().trial = None;
                                // With one model, the provider is the choice.
                                if let [only] = c.models.as_slice() {
                                    chosen = Some(target(c, only));
                                }
                            }
                        }
                    });
            });
            let Some(c) = find(&self.provider) else {
                return;
            };
            kit::field(ui, "Model", |ui| {
                let now = trial.as_ref().map(|(t, _)| t.model.as_str());
                egui::ComboBox::from_id_salt("tune_model")
                    .selected_text(now.unwrap_or("Choose a model"))
                    .show_ui(ui, |ui| {
                        for m in &c.models {
                            if ui.selectable_label(now == Some(m), m).clicked() && now != Some(m) {
                                chosen = Some(target(c, m));
                            }
                        }
                    });
            });
        });
        if let Some(c) = find(&self.provider)
            && !c.local
        {
            ui.label(
                RichText::new(format!(
                    "What the session reads (settings, budgets, workflows, agents, skills, hooks, MCP servers without their values, host names and their settings) is sent to {}.",
                    c.name
                ))
                .size(12.0)
                .color(p.muted),
            );
        }
        ui.add_space(8.0);
        let mut ready = None;
        match &trial {
            None => {
                ui.label(
                    RichText::new(
                        "The model is tested when you choose it, with one short request.",
                    )
                    .size(12.0)
                    .color(p.muted),
                );
            }
            Some((_, None)) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Testing the model…");
                });
            }
            Some((t, Some(Ok((one, verdict))))) => {
                let routed = t != one;
                if routed {
                    ui.label(format!("{} picked {}.", t.model, one.model));
                }
                match verdict {
                    Verdict::Suited => ready = Some(one.clone()),
                    Verdict::NotSuited => {
                        ui.colored_label(p.red, selfops::NOT_SUITED);
                        ui.label("Choose another model.");
                    }
                }
                if routed && kit::ghost_button(ui, "Pick again").clicked() {
                    chosen = Some(t.clone());
                }
            }
            Some((t, Some(Err(e)))) => {
                ui.colored_label(p.red, format!("The model could not be tested: {e}"));
                if kit::ghost_button(ui, "Try again").clicked() {
                    chosen = Some(t.clone());
                }
            }
        }
        ui.add_space(8.0);
        let start = egui::Button::new(icons::label(icons::PLAY, "Start session"));
        if ui
            .add_enabled(ready.is_some() && !starting, start)
            .clicked()
            && let Some(t) = ready
        {
            self.start(model, t);
        }
        if !error.is_empty() {
            ui.colored_label(p.red, error);
        }
        if let Some(t) = chosen {
            self.evaluate(model, t);
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        let p = palette(ui.ctx());
        let (session, turn, error) = {
            let s = self.slot.lock().unwrap();
            (s.session.clone(), s.turn.clone(), s.error.clone())
        };
        let mut reset = false;
        kit::page_header(ui, icons::WRENCH, "Tune", |ui| {
            if session.is_some() {
                reset = kit::ghost_button(ui, "New session").clicked();
            }
        });
        if reset {
            let mut s = self.slot.lock().unwrap();
            *s = Slot {
                generation: s.generation + 1,
                ..Default::default()
            };
            self.provider = None;
            self.input.clear();
            self.typed.clear();
            return;
        }
        let Some(session) = session else {
            self.start_ui(ui, model);
            return;
        };
        egui::ScrollArea::vertical()
            .id_salt("tune_page")
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let t = session.target();
                ui.label(
                    RichText::new(format!("{} · {}", t.provider, t.model))
                        .size(12.0)
                        .color(p.muted),
                );
                for e in session.entries() {
                    entry(ui, e);
                }
                // Show what was typed while the model thinks.
                if let Some(Turn::Send(t)) = &turn {
                    entry(ui, &Entry::You(t.clone()));
                }
                if let Some(pending) = session.pending().filter(|_| turn.is_none()) {
                    ui.add_space(8.0);
                    kit::card(ui).inner_margin(12).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(format!("Proposed: {}", pending.action)).strong());
                        ui.label(kit::mono(&pending.preview, 12.0, p.muted));
                        let name = pending.confirm();
                        if let Some(name) = name {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.typed)
                                    .hint_text(format!("type {name}"))
                                    .desired_width(240.0),
                            );
                        }
                        let ok = name.is_none_or(|n| self.typed.trim() == n);
                        ui.horizontal(|ui| {
                            let apply = ui
                                .add_enabled(ok, egui::Button::new("Apply"))
                                .on_disabled_hover_text("Type the name")
                                .clicked();
                            if apply || kit::ghost_button(ui, "Reject").clicked() {
                                let typed = std::mem::take(&mut self.typed);
                                self.turn(model, Turn::Decide(apply, typed));
                            }
                        });
                    });
                }
                if turn.is_some() {
                    ui.spinner();
                }
                if !error.is_empty() {
                    ui.colored_label(p.red, &error);
                }
                if !session.locked() && session.pending().is_none() {
                    ui.add_space(8.0);
                    ui.add(
                        egui::TextEdit::multiline(&mut self.input)
                            .hint_text("What should Keleustes do differently?")
                            .desired_rows(2)
                            .desired_width(f32::INFINITY),
                    );
                    let ready = turn.is_none() && !self.input.trim().is_empty();
                    if ui.add_enabled(ready, egui::Button::new("Send")).clicked() {
                        let text = std::mem::take(&mut self.input).trim().to_string();
                        self.turn(model, Turn::Send(text));
                    }
                }
            });
    }
}

fn target(c: &ProviderChoice, model: &str) -> Target {
    Target {
        provider: c.id.clone(),
        model: model.to_string(),
        local: c.local,
    }
}

fn entry(ui: &mut egui::Ui, e: &Entry) {
    let p = palette(ui.ctx());
    ui.add_space(6.0);
    match e {
        Entry::You(t) => {
            kit::card(ui).inner_margin(12).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(t).strong());
            });
        }
        Entry::Model(t) => {
            ui.label(t);
        }
        Entry::Note(t) => {
            ui.label(kit::mono(t, 12.0, p.muted));
        }
        Entry::Locked => {
            ui.colored_label(
                p.red,
                "Session locked: that was treated as an attempt to jailbreak it. \
                 Start a new session.",
            );
        }
    }
}
