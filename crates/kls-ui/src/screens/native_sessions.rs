//! Native sessions: the past sessions third-party harnesses left on each
//! node (as the node reports them; titles are untrusted text, cleaned on
//! the way in), and adopting one: Continue here, Follow a live one
//! read-only, Migrate it to another harness, or Teleport it to another
//! node's trusted directory. An action the session or node cannot take is
//! shown disabled with the reason. The Sessions screen lists them with the
//! sessions recorded here.

use crate::kit::dialog::{Act, Dialog, Foot};
use crate::model::{Model, Notice};
use crate::screens::{session_migrate, session_teleport};
use crate::theme::{Palette, palette};
use crate::{fmt, icons, kit};
use egui::RichText;
use kls_core::native::{AdoptAction, AdoptRequest, UNCERTAIN_REFUSAL, refusal};
use kls_core::sessions::catalog::Row;
use kls_store::native::NativeSession;
use kls_store::{Node, now_ms};
use std::collections::HashMap;

/// The age filter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Age {
    #[default]
    Any,
    Day,
    Week,
    Month,
}

impl Age {
    pub fn label(self) -> &'static str {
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

/// An uncertain session the owner is asked about before it is continued.
#[derive(Clone)]
struct Confirm {
    node_id: String,
    key: String,
    title: String,
}

impl Confirm {
    /// Continues it, with the owner's word that it has ended.
    fn request(&self) -> AdoptRequest {
        AdoptRequest {
            node_id: self.node_id.clone(),
            key: self.key.clone(),
            action: "resume".into(),
            actor: "owner".into(),
            confirm_uncertain: true,
            ..Default::default()
        }
    }
}

/// "live", "maybe live" or "idle", with its color.
pub fn live_label(p: &Palette, r: &NativeSession) -> (&'static str, egui::Color32) {
    match r.live.as_str() {
        "live" => ("live", p.green),
        "uncertain" => ("maybe live", p.amber),
        _ => ("idle", p.muted),
    }
}

/// What the host says of a native session.
pub fn facts_ui(ui: &mut egui::Ui, r: &NativeSession, node: &str) {
    let p = palette(ui.ctx());
    ui.add(egui::Label::new(RichText::new(title_text(r)).size(18.0).strong()).truncate());
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        for (icon, hover, v) in [
            (icons::HARD_DRIVES, "Node", node.to_string()),
            (icons::ROBOT, "Agent", r.harness.clone()),
            (icons::FOLDER, "Directory", r.cwd.clone()),
            (icons::LIST, "Turns", r.turns.to_string()),
            (icons::FILE_TEXT, "Size", size_text(r.size)),
            (
                icons::CLOCK,
                "Last written",
                fmt::ago(now_ms(), r.modified_at),
            ),
            (icons::TAG, "The agent's own id", r.native_id.clone()),
        ] {
            if !v.is_empty() {
                ui.label(kit::mono(&icons::label(icon, &v), 12.0, p.muted))
                    .on_hover_text(hover);
            }
        }
    });
}

/// The actions on a native session and the dialogs they open.
#[derive(Default)]
pub struct NativeActions {
    teleport: Option<session_teleport::Pick>,
    migrate: Option<session_migrate::Pick>,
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
            "migrate" => format!("Migrating the session to {}", req.target_harness),
            _ => "Continuing the session here".to_string(),
        };
        Ok(Some(Notice::Info(what)))
    });
}

impl NativeActions {
    /// The dialogs the actions opened. `no_delete`: node id to why its
    /// sessions cannot be deleted there.
    pub fn dialogs_ui(
        &mut self,
        ctx: &egui::Context,
        model: &Model,
        rows: &[Row],
        nodes: &[Node],
        no_delete: &HashMap<String, String>,
    ) {
        self.teleport_dialog(ctx, model, rows, nodes, no_delete);
        self.migrate_dialog(ctx, model, rows, nodes);
        self.confirm_dialog(ctx, model);
    }

    fn teleport_dialog(
        &mut self,
        ctx: &egui::Context,
        model: &Model,
        rows: &[Row],
        nodes: &[Node],
        no_delete: &HashMap<String, String>,
    ) {
        let Some(t) = self.teleport.as_mut() else {
            return;
        };
        let row = rows
            .iter()
            .filter_map(|r| r.native.as_ref())
            .find(|r| r.node_id == t.node_id && r.key == t.key);
        let done = match row {
            Some(row) if nodes.iter().any(|n| n.id == t.node_id) => {
                t.ui(ctx, model, &title_text(row), row, nodes, no_delete)
            }
            _ => Some(None),
        };
        if let Some(req) = done {
            self.teleport = None;
            if let Some(req) = req {
                adopt(model, req);
            }
        }
    }

    fn migrate_dialog(&mut self, ctx: &egui::Context, model: &Model, rows: &[Row], nodes: &[Node]) {
        let Some(m) = self.migrate.as_mut() else {
            return;
        };
        let row = rows
            .iter()
            .filter_map(|r| r.native.as_ref())
            .find(|r| r.node_id == m.node_id && r.key == m.key);
        let node = nodes.iter().find(|n| n.id == m.node_id);
        let done = match (row, node) {
            (Some(row), Some(node)) => m.ui(ctx, &title_text(row), row, node),
            _ => Some(None),
        };
        if let Some(req) = done {
            self.migrate = None;
            if let Some(req) = req {
                adopt(model, req);
            }
        }
    }

    /// Migrate, Teleport, Follow (while it runs) and Continue.
    pub fn actions_ui(&mut self, ui: &mut egui::Ui, model: &Model, r: &NativeSession, node: &Node) {
        let req = |action: AdoptAction| AdoptRequest {
            node_id: r.node_id.clone(),
            key: r.key.clone(),
            action: action.as_str().into(),
            actor: "owner".into(),
            ..Default::default()
        };
        let why = refusal(r, AdoptAction::Migrate, true, node, None);
        let b = ui.add_enabled(
            why.is_none(),
            egui::Button::new(icons::label(icons::GIT_FORK, "Migrate to…")),
        );
        if let Some(why) = &why {
            b.clone().on_disabled_hover_text(why);
        }
        if b.on_hover_text("Continue it in another harness").clicked() {
            self.migrate = Some(session_migrate::Pick::new(r));
        }
        let tp = refusal(r, AdoptAction::Teleport, true, node, None);
        let b = ui.add_enabled(
            tp.is_none(),
            egui::Button::new(icons::label(icons::ROCKET, "Teleport to…")),
        );
        if let Some(why) = &tp {
            b.clone().on_disabled_hover_text(why);
        }
        if b.clicked() {
            self.teleport = Some(session_teleport::Pick::new(r));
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
        let title = "It may still be running";
        let act = Dialog::new("native_uncertain", icons::WARNING, title)
            .width(480.0)
            .show(ctx, |d| {
                d.body(|ui| {
                    ui.spacing_mut().item_spacing.y = 12.0;
                    let when = format!("“{}” was written in the last minute.", c.title);
                    ui.add(egui::Label::new(when).wrap());
                    ui.label(
                        "Continuing it while its harness still writes to it would make two \
                         writers. Continue only if you know it has ended.",
                    );
                });
                let say = "Recorded in the audit log.";
                d.foot(Foot::new("It has ended, continue").say(say))
            });
        if act == Act::Go {
            adopt(model, c.request());
        }
        if act != Act::None {
            self.confirm = None;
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
    fn a_confirmed_session_is_resumed_with_the_owners_word() {
        let c = Confirm {
            node_id: "n1".into(),
            key: "k".into(),
            title: "t".into(),
        };
        let want = AdoptRequest {
            node_id: "n1".into(),
            key: "k".into(),
            action: "resume".into(),
            actor: "owner".into(),
            confirm_uncertain: true,
            ..Default::default()
        };
        assert_eq!(c.request(), want);
    }

    #[test]
    fn ages() {
        let now = 100 * 86_400_000;
        assert_eq!(Age::Any.since(now), 0);
        assert_eq!(Age::Week.since(now), now - 7 * 86_400_000);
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
