//! Native sessions: the past sessions third-party harnesses left on each
//! node (as the node reports them; titles are untrusted text, cleaned on
//! the way in), and adopting one: Continue here, Follow a live one
//! read-only, or Teleport it to another node's trusted directory. An action
//! the session or node cannot take is shown disabled with the reason.
//! Opened from the Sessions screen.

use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::theme::palette;
use crate::{fmt, icons, kit, theme};
use egui::RichText;
use kls_core::native::{AdoptAction, AdoptRequest, UNCERTAIN_REFUSAL, refusal};
use kls_store::native::{NativeQuery, NativeSession};
use kls_store::{Node, now_ms};
use std::sync::Arc;

/// Rows the panel loads (the store keeps at most 5000 per node).
const LIMIT: i64 = 1000;

#[derive(Clone, Default)]
struct Data {
    rows: Arc<Vec<NativeSession>>,
    nodes: Arc<Vec<Node>>,
}

/// The age filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Age {
    Any,
    Day,
    Week,
    Month,
}

impl Age {
    fn label(self) -> &'static str {
        match self {
            Age::Any => "Any age",
            Age::Day => "24 h",
            Age::Week => "7 days",
            Age::Month => "30 days",
        }
    }
    /// The oldest modification time it admits (0: any).
    pub fn since(self, now: i64) -> i64 {
        let day = 86_400_000;
        match self {
            Age::Any => 0,
            Age::Day => now - day,
            Age::Week => now - 7 * day,
            Age::Month => now - 30 * day,
        }
    }
}

/// What the list shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter {
    pub node: String,
    pub agent: String,
    pub cwd: String,
    pub age: Age,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            node: String::new(),
            agent: String::new(),
            cwd: String::new(),
            age: Age::Any,
        }
    }
}

impl Filter {
    pub fn admits(&self, r: &NativeSession, now: i64) -> bool {
        (self.node.is_empty() || r.node_id == self.node)
            && (self.agent.is_empty() || r.harness == self.agent)
            && (self.cwd.trim().is_empty()
                || r.cwd
                    .to_lowercase()
                    .contains(&self.cwd.trim().to_lowercase()))
            && r.modified_at >= self.age.since(now)
    }
}

/// "812 B", "4.2 KiB", "1.3 MiB".
pub fn size_text(n: i64) -> String {
    let n = n.max(0) as f64;
    if n < 1024.0 {
        format!("{n} B")
    } else if n < 1024.0 * 1024.0 {
        format!("{:.1} KiB", n / 1024.0)
    } else {
        format!("{:.1} MiB", n / (1024.0 * 1024.0))
    }
}

/// The row's title, or what to show when the host sent none.
pub fn title_text(r: &NativeSession) -> String {
    if r.title.is_empty() {
        format!(
            "{} session {}",
            r.harness,
            r.native_id.chars().take(8).collect::<String>()
        )
    } else {
        r.title.clone()
    }
}

/// A teleport being set up: the session and the picked target.
#[derive(Clone, Default)]
struct TeleportPick {
    node_id: String,
    key: String,
    target: String,
    dir: String,
    confirm_uncertain: bool,
}

/// An uncertain session the owner is asked about before it is continued.
#[derive(Clone)]
struct Confirm {
    node_id: String,
    key: String,
    title: String,
}

pub struct NativePanel {
    data: Loader<Data>,
    filter: Filter,
    teleport: Option<TeleportPick>,
    confirm: Option<Confirm>,
}

fn adopt(model: &Model, req: AdoptRequest) {
    model.act(move |m| async move {
        let action = req.action.clone();
        let got = m.core().adopt_native(&req).await?;
        let what = match action.as_str() {
            "follow" => "Following the session (read-only)".to_string(),
            "teleport" => format!(
                "Teleport {} asked; the target continues it once the bundle is in",
                &got.teleport_id[..8.min(got.teleport_id.len())]
            ),
            _ => "Continuing the session here".to_string(),
        };
        Ok(Some(Notice::Info(what)))
    });
}

impl NativePanel {
    pub fn new(model: &Model) -> Self {
        let data = Loader::new(model, &["native.", "node."], |core| async move {
            Ok(Data {
                rows: Arc::new(
                    core.native_sessions(&NativeQuery {
                        limit: LIMIT,
                        ..Default::default()
                    })
                    .await?,
                ),
                nodes: Arc::new(core.store().nodes().await?),
            })
        });
        Self {
            data,
            filter: Filter::default(),
            teleport: None,
            confirm: None,
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        let data = match self.data.get() {
            Some(Ok(d)) => d,
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
                return;
            }
            None => {
                ui.spinner();
                return;
            }
        };
        let p = palette(ui.ctx());
        let now = now_ms();
        self.filters_ui(ui, &data);
        ui.add_space(6.0);
        let rows: Vec<&NativeSession> = data
            .rows
            .iter()
            .filter(|r| self.filter.admits(r, now))
            .collect();
        if rows.is_empty() {
            ui.add_space(16.0);
            ui.vertical_centered(|ui| {
                kit::empty(
                    ui,
                    icons::CLOCK,
                    "No native sessions · nodes report them once belai rc runs there",
                );
            });
        }
        egui::ScrollArea::vertical()
            .id_salt("native_sessions")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for r in rows {
                    let node = data.nodes.iter().find(|n| n.id == r.node_id);
                    ui.horizontal(|ui| {
                        let (color, word) = match r.live.as_str() {
                            "live" => (p.green, "live"),
                            "uncertain" => (p.amber, "maybe live"),
                            _ => (p.muted, "idle"),
                        };
                        kit::dot(ui, color);
                        ui.label(RichText::new(word).small().color(p.muted));
                        ui.label(RichText::new(title_text(r)).strong())
                            .on_hover_text(format!(
                                "{} · {}\n{}\n{}",
                                r.harness, r.format, r.native_id, r.cwd
                            ));
                        ui.label(
                            RichText::new(format!(
                                "{} · {} · {} turns · {} · {}",
                                r.harness,
                                node.map(|n| n.name.as_str()).unwrap_or("?"),
                                r.turns,
                                size_text(r.size),
                                fmt::ago(now, r.modified_at)
                            ))
                            .small()
                            .color(p.muted),
                        );
                        let Some(node) = node else { return };
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            self.actions_ui(ui, model, r, node);
                        });
                    });
                    ui.label(RichText::new(&r.cwd).small().monospace().color(p.muted));
                    kit::rule(ui);
                }
            });
        self.teleport_dialog(ui.ctx(), model, &data);
        self.confirm_dialog(ui.ctx(), model);
    }

    fn filters_ui(&mut self, ui: &mut egui::Ui, data: &Data) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let label = data
                .nodes
                .iter()
                .find(|n| n.id == self.filter.node)
                .map(|n| n.name.clone())
                .unwrap_or_else(|| "All nodes".into());
            egui::ComboBox::from_id_salt("native_node")
                .selected_text(icons::label(icons::HARD_DRIVES, &label))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.filter.node, String::new(), "All nodes");
                    for n in data.nodes.iter().filter(|n| n.revoked_at.is_none()) {
                        ui.selectable_value(&mut self.filter.node, n.id.clone(), &n.name);
                    }
                });
            let mut agents: Vec<&str> = data.rows.iter().map(|r| r.harness.as_str()).collect();
            agents.sort_unstable();
            agents.dedup();
            let label = if self.filter.agent.is_empty() {
                "All agents".to_string()
            } else {
                self.filter.agent.clone()
            };
            egui::ComboBox::from_id_salt("native_agent")
                .selected_text(icons::label(icons::ROBOT, &label))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.filter.agent, String::new(), "All agents");
                    for a in agents {
                        ui.selectable_value(&mut self.filter.agent, a.to_string(), a);
                    }
                });
            ui.add(
                egui::TextEdit::singleline(&mut self.filter.cwd)
                    .hint_text(icons::label(icons::FOLDER, "directory"))
                    .desired_width(180.0),
            );
            for a in [Age::Any, Age::Day, Age::Week, Age::Month] {
                if kit::pill(ui, a.label(), self.filter.age == a).clicked() {
                    self.filter.age = a;
                }
            }
        });
    }

    fn actions_ui(&mut self, ui: &mut egui::Ui, model: &Model, r: &NativeSession, node: &Node) {
        let req = |action: AdoptAction| AdoptRequest {
            node_id: r.node_id.clone(),
            key: r.key.clone(),
            action: action.as_str().into(),
            actor: "owner".into(),
            ..Default::default()
        };
        // Right to left: Teleport, Follow, Continue.
        let tp = refusal(r, AdoptAction::Teleport, true, node, None);
        let b = ui.add_enabled(
            tp.is_none(),
            egui::Button::new(icons::label(icons::ROCKET, "Teleport to…")),
        );
        if let Some(why) = &tp {
            b.clone().on_disabled_hover_text(why);
        }
        if b.clicked() {
            self.teleport = Some(TeleportPick {
                node_id: r.node_id.clone(),
                key: r.key.clone(),
                confirm_uncertain: false,
                ..Default::default()
            });
        }
        if r.live != "idle" {
            let why = refusal(r, AdoptAction::Follow, false, node, None);
            let b = ui.add_enabled(
                why.is_none(),
                egui::Button::new(icons::label(icons::EYE, "Follow")),
            );
            if let Some(why) = &why {
                b.clone().on_disabled_hover_text(why);
            }
            if b.on_hover_text("Mirror it read-only while it runs")
                .clicked()
            {
                adopt(model, req(AdoptAction::Follow));
            }
        }
        let why = refusal(r, AdoptAction::Resume, false, node, None);
        let uncertain = why.as_deref() == Some(UNCERTAIN_REFUSAL);
        let b = ui.add_enabled(
            why.is_none() || uncertain,
            egui::Button::new(icons::label(icons::PLAY, "Continue here")),
        );
        if let Some(why) = why.as_ref().filter(|_| !uncertain) {
            b.clone().on_disabled_hover_text(why);
        }
        if b.clicked() {
            if uncertain {
                self.confirm = Some(Confirm {
                    node_id: r.node_id.clone(),
                    key: r.key.clone(),
                    title: title_text(r),
                });
            } else {
                adopt(model, req(AdoptAction::Resume));
            }
        }
    }

    fn confirm_dialog(&mut self, ctx: &egui::Context, model: &Model) {
        let Some(c) = self.confirm.clone() else {
            return;
        };
        let mut open = true;
        let mut done = false;
        egui::Window::new("It may still be running")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(format!("“{}” was written in the last minute.", c.title));
                ui.label(
                    "Continuing it while its harness still writes to it would make two writers. \
                     Continue only if you know it has ended (recorded in the audit log).",
                );
                ui.horizontal(|ui| {
                    if theme::primary_button(ui, "It has ended · continue").clicked() {
                        adopt(
                            model,
                            AdoptRequest {
                                node_id: c.node_id.clone(),
                                key: c.key.clone(),
                                action: "resume".into(),
                                actor: "owner".into(),
                                confirm_uncertain: true,
                                ..Default::default()
                            },
                        );
                        done = true;
                    }
                    if kit::ghost_button(ui, "Cancel").clicked() {
                        done = true;
                    }
                });
            });
        if !open || done {
            self.confirm = None;
        }
    }

    fn teleport_dialog(&mut self, ctx: &egui::Context, model: &Model, data: &Data) {
        let Some(t) = self.teleport.as_mut() else {
            return;
        };
        let (Some(row), Some(src)) = (
            data.rows
                .iter()
                .find(|r| r.node_id == t.node_id && r.key == t.key),
            data.nodes.iter().find(|n| n.id == t.node_id),
        ) else {
            self.teleport = None;
            return;
        };
        let mut open = true;
        let mut done = false;
        egui::Window::new("Teleport a native session")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(RichText::new(title_text(row)).strong());
                ui.label(RichText::new(format!("{} · {}", row.harness, row.cwd)).small());
                ui.add_space(6.0);
                let targets: Vec<&Node> = data
                    .nodes
                    .iter()
                    .filter(|n| n.id != src.id && n.revoked_at.is_none())
                    .collect();
                let label = targets
                    .iter()
                    .find(|n| n.id == t.target)
                    .map(|n| n.name.clone())
                    .unwrap_or_else(|| "pick a node".into());
                ui.horizontal(|ui| {
                    kit::field_label(ui, &icons::label(icons::HARD_DRIVES, "To"));
                    egui::ComboBox::from_id_salt("native_tp_node")
                        .selected_text(label)
                        .show_ui(ui, |ui| {
                            for n in &targets {
                                if ui.selectable_label(t.target == n.id, &n.name).clicked() {
                                    t.target = n.id.clone();
                                    t.dir.clear();
                                }
                            }
                        });
                });
                let target = targets.iter().find(|n| n.id == t.target).copied();
                if let Some(tn) = target {
                    ui.horizontal(|ui| {
                        kit::field_label(ui, &icons::label(icons::FOLDER, "Directory"));
                        let sel = if t.dir.is_empty() {
                            "pick a trusted directory".to_string()
                        } else {
                            t.dir.clone()
                        };
                        egui::ComboBox::from_id_salt("native_tp_dir")
                            .selected_text(sel)
                            .show_ui(ui, |ui| {
                                for d in &tn.host.trusted_dirs {
                                    ui.selectable_value(&mut t.dir, d.clone(), d);
                                }
                            });
                    });
                }
                if row.live == "uncertain" {
                    ui.checkbox(
                        &mut t.confirm_uncertain,
                        "It may still be running: I know it has ended",
                    );
                }
                let why = match target {
                    None => Some("pick a node".to_string()),
                    Some(tn) => refusal(
                        row,
                        AdoptAction::Teleport,
                        t.confirm_uncertain,
                        src,
                        Some((tn, &t.dir)),
                    ),
                };
                ui.horizontal(|ui| {
                    let b = ui.add_enabled(
                        why.is_none(),
                        egui::Button::new(icons::label(icons::ROCKET, "Teleport")),
                    );
                    if let Some(why) = &why {
                        b.clone().on_disabled_hover_text(why);
                    }
                    if b.clicked() {
                        adopt(
                            model,
                            AdoptRequest {
                                node_id: t.node_id.clone(),
                                key: t.key.clone(),
                                action: "teleport".into(),
                                target_node: t.target.clone(),
                                target_cwd: t.dir.clone(),
                                actor: "owner".into(),
                                confirm_uncertain: t.confirm_uncertain,
                            },
                        );
                        done = true;
                    }
                    if kit::ghost_button(ui, "Cancel").clicked() {
                        done = true;
                    }
                });
            });
        if !open || done {
            self.teleport = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(node: &str, harness: &str, cwd: &str, modified: i64) -> NativeSession {
        NativeSession {
            node_id: node.into(),
            harness: harness.into(),
            cwd: cwd.into(),
            modified_at: modified,
            native_id: "0b7e1234abcd".into(),
            ..Default::default()
        }
    }

    #[test]
    fn filters_by_node_agent_cwd_and_age() {
        let now = 100 * 86_400_000;
        let r = row("n1", "codex", "/work/API", now - 2 * 86_400_000);
        assert!(Filter::default().admits(&r, now));
        let f = Filter {
            node: "n2".into(),
            ..Default::default()
        };
        assert!(!f.admits(&r, now));
        let f = Filter {
            agent: "codex".into(),
            cwd: "api".into(),
            ..Default::default()
        };
        assert!(f.admits(&r, now));
        let f = Filter {
            age: Age::Day,
            ..Default::default()
        };
        assert!(!f.admits(&r, now));
        let f = Filter {
            age: Age::Week,
            ..Default::default()
        };
        assert!(f.admits(&r, now));
    }

    #[test]
    fn sizes_and_titles() {
        assert_eq!(size_text(812), "812 B");
        assert_eq!(size_text(4300), "4.2 KiB");
        assert_eq!(size_text(1_363_149), "1.3 MiB");
        let r = row("n1", "codex", "/w", 0);
        assert_eq!(title_text(&r), "codex session 0b7e1234");
    }
}
