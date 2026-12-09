//! Versions on the Fleet screen (docs/updates.md): this machine's programs,
//! and the Update column of the node table.

use crate::kit;
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::relaunch::Relaunch;
use crate::theme::{Palette, palette};
use crate::{fmt, icons};
use egui::{RichText, Ui};
use kls_core::updates::hosts::HostItem;
use kls_core::updates::{self, Item, Options, State, Trigger};
use kls_update::Component;

pub struct Updates {
    hosts: Loader<Vec<HostItem>>,
}

/// What a click asks for.
#[derive(Clone, Copy, PartialEq)]
enum Click {
    Update,
    Relaunch,
}

/// One program's state in words.
struct Line<'a> {
    state: &'a State,
    /// The version a relaunch or an update leads to.
    to: &'a str,
    detail: &'a str,
    command: &'a str,
}

impl Line<'_> {
    fn text(&self) -> String {
        match self.state {
            State::Current => "Up to date".into(),
            State::Installing => format!("Installing {}…", self.to),
            State::Relaunching => "Relaunching…".into(),
            // The button says the rest.
            State::Relaunch if self.detail.is_empty() => String::new(),
            State::Relaunch => "Busy".into(),
            State::Available => String::new(),
            State::Manual => format!("{} by hand", self.to),
            State::Failed => "Failed".into(),
        }
    }

    fn color(&self, p: &Palette) -> egui::Color32 {
        match self.state {
            State::Current => p.muted,
            State::Installing | State::Relaunching | State::Available => p.text,
            State::Relaunch | State::Manual => p.gold_text,
            State::Failed => p.red,
        }
    }

    fn hover(&self) -> String {
        let mut s = self.detail.to_string();
        if !self.command.is_empty() {
            if !s.is_empty() {
                s.push_str("\n\n");
            }
            s.push_str("Run: ");
            s.push_str(self.command);
        }
        s
    }

    /// The button, when a person can do something from here, and the state.
    fn show(&self, ui: &mut Ui, busy_note: &str) -> Option<Click> {
        let p = palette(ui.ctx());
        let mut click = None;
        ui.spacing_mut().item_spacing.x = 8.0;
        let button = match self.state {
            State::Relaunch => Some((format!("Relaunch to {}", self.to), Click::Relaunch)),
            State::Available => Some((format!("Update to {}", self.to), Click::Update)),
            State::Failed => Some(("Try again".to_string(), Click::Update)),
            _ => None,
        };
        if let Some((label, c)) = button {
            let r = kit::ghost_button(ui, &icons::label(icons::ARROWS_CLOCKWISE, &label));
            let r = if c == Click::Relaunch && !busy_note.is_empty() {
                r.on_hover_text(busy_note)
            } else {
                r
            };
            if r.clicked() {
                click = Some(c);
            }
        }
        let text = self.text();
        if !text.is_empty() {
            let r = ui.label(RichText::new(text).color(self.color(&p)));
            let hover = self.hover();
            if !hover.is_empty() {
                r.on_hover_text(hover);
            }
        }
        if self.state == &State::Manual
            && !self.command.is_empty()
            && kit::ghost_button(ui, icons::COPY)
                .on_hover_text("Copy the command")
                .clicked()
        {
            ui.ctx().copy_text(self.command.to_string());
        }
        click
    }
}

/// What a relaunch does, before the click.
fn relaunch_note(c: Component) -> &'static str {
    match c {
        Component::Broker => {
            "Waits for requests to finish, then starts the new version and loads its models again."
        }
        Component::Belai => "Waits for sessions to end, then starts the new version.",
        _ => "",
    }
}

fn line_of(i: &Item) -> Line<'_> {
    let f = &i.found;
    let (to, detail) = match i.state {
        State::Relaunch | State::Relaunching => (i.target(), ""),
        State::Manual => (f.next.as_str(), f.blocked.as_str()),
        _ => (f.next.as_str(), f.error.as_str()),
    };
    Line {
        state: &i.state,
        to,
        detail,
        command: &f.command,
    }
}

fn line_of_host(i: &HostItem) -> Line<'_> {
    Line {
        state: &i.state,
        to: match i.state {
            State::Relaunch | State::Relaunching => &i.installed,
            _ => &i.latest,
        },
        detail: &i.detail,
        command: &i.command,
    }
}

/// The program a node's cell is about: the one that most needs a person.
fn pressing<'a>(items: &'a [HostItem], node: &str) -> Option<&'a HostItem> {
    let rank = |i: &&HostItem| match i.state {
        State::Relaunch => 0,
        State::Relaunching => 1,
        State::Installing => 2,
        State::Failed => 3,
        State::Manual => 4,
        State::Available => 5,
        State::Current => 6,
    };
    items.iter().filter(|i| i.node_id == node).min_by_key(rank)
}

impl Updates {
    pub fn new(model: &Model) -> Self {
        Self {
            hosts: Loader::new(model, &["update.", "host.", "node."], |core| async move {
                updates::hosts::view(&core).await
            }),
        }
    }

    /// This machine's programs.
    pub fn here(&self, ui: &mut Ui, model: &Model, relaunch: &Relaunch) {
        let Some(v) = relaunch.view() else { return };
        let p = palette(ui.ctx());
        kit::card(ui)
            .inner_margin(egui::Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(kit::caps(
                        &icons::label(icons::ARROWS_CLOCKWISE, "This machine"),
                        p.muted,
                    ));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if v.checking {
                            ui.label(RichText::new("Checking…").color(p.muted));
                        } else {
                            if kit::ghost_button(ui, "Check for updates").clicked() {
                                model.act(|m| async move {
                                    updates::check_now(m.core()).await?;
                                    Ok(None)
                                });
                            }
                            if v.checked_at > 0 {
                                let ago = fmt::ago(kls_store::now_ms(), v.checked_at);
                                ui.label(RichText::new(format!("Checked {ago}")).color(p.muted));
                            }
                        }
                    });
                });
                if v.items.is_empty() {
                    ui.label(RichText::new("Not checked yet").color(p.muted));
                    return;
                }
                ui.add_space(6.0);
                egui::Grid::new("updates_here")
                    .num_columns(4)
                    .spacing([24.0, 8.0])
                    .show(ui, |ui| {
                        for i in &v.items {
                            let c = i.found.component;
                            ui.label(RichText::new(c.label()).strong())
                                .on_hover_text(i.found.path.display().to_string());
                            let now = if i.running.is_empty() {
                                &i.found.installed
                            } else {
                                &i.running
                            };
                            ui.label(kit::mono(now, 12.0, p.text));
                            ui.label(RichText::new(channel(&i.found.channel)).color(p.muted));
                            let click = ui
                                .horizontal(|ui| line_of(i).show(ui, relaunch_note(c)))
                                .inner;
                            match click {
                                Some(Click::Relaunch) if c == Component::Keleustes => {
                                    relaunch.click(model, i.clone())
                                }
                                Some(Click::Relaunch) => model.act(move |m| async move {
                                    updates::here::relaunch(m.core(), c).await?;
                                    Ok(Some(Notice::Info(format!("relaunching {}", c.label()))))
                                }),
                                Some(Click::Update) => install(model, c),
                                None => {}
                            }
                            ui.end_row();
                        }
                    });
            });
    }

    /// The Update cell of one node.
    pub fn cell(&self, ui: &mut Ui, model: &Model, node: &str, online: bool) {
        let Some(Ok(items)) = self.hosts.get() else {
            return;
        };
        let Some(i) = pressing(&items, node) else {
            return;
        };
        let p = palette(ui.ctx());
        if !online {
            // Nothing can be asked of it now.
            let line = line_of_host(i);
            if matches!(i.state, State::Relaunch | State::Available | State::Manual) {
                ui.label(RichText::new(format!("{} when online", line.to)).color(p.muted));
            }
            return;
        }
        let (id, c) = (i.node_id.clone(), i.component);
        if c == Component::Cli {
            ui.label(RichText::new("CLI").color(p.muted));
        }
        match line_of_host(i).show(ui, relaunch_note(c)) {
            Some(Click::Relaunch) => model.act(move |m| async move {
                updates::hosts::relaunch(m.core(), &id, c).await?;
                Ok(None)
            }),
            Some(Click::Update) => model.act(move |m| async move {
                updates::hosts::update(m.core(), &id, c).await?;
                Ok(None)
            }),
            None => {}
        }
    }
}

fn channel(c: &str) -> &'static str {
    match c {
        "brew" => "Homebrew",
        "scoop" => "Scoop",
        "nix" => "Nix",
        "release" => "GitHub release",
        _ => "Installed another way",
    }
}

fn install(model: &Model, c: Component) {
    model.act(move |m| async move {
        let o = Options {
            trigger: Trigger::Owner,
            install: true,
            only: Some(c),
        };
        updates::check(m.core(), o).await?;
        Ok(None)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(c: Component, state: State) -> HostItem {
        HostItem {
            node_id: "n1".into(),
            node: "b".into(),
            component: c,
            running: "0.5.1".into(),
            installed: "0.5.2".into(),
            latest: "0.6.0".into(),
            channel: "brew".into(),
            state,
            detail: String::new(),
            command: String::new(),
            blocked: false,
        }
    }

    #[test]
    fn a_cell_shows_what_needs_a_person_first() {
        let items = [
            item(Component::Cli, State::Current),
            item(Component::Belai, State::Relaunch),
        ];
        let i = pressing(&items, "n1").unwrap();
        assert_eq!(i.component, Component::Belai);
        assert_eq!(line_of_host(i).to, "0.5.2", "what is installed");
        assert!(pressing(&items, "n2").is_none());
        let a = item(Component::Cli, State::Available);
        assert_eq!(line_of_host(&a).to, "0.6.0");
    }
}
