//! Settings > Project overrides: belai's per-project preferences on each
//! node, edited here and sent as a `project_prefs` dispatch. A change shows
//! as pending until the node reports matching values.

use crate::fmt;
use crate::icons;
use crate::kit;
use crate::kit::dialog::{Act, Dialog, Foot};
use crate::kit::field::{Field, HEIGHT, help_line};
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::theme;
use kls_core::audit::overrides::{self as ov, ProjectRow};
use std::collections::BTreeMap;

/// One project being edited: (node, path) and the draft prefs.
#[derive(Default)]
struct Edit {
    node_id: String,
    node_name: String,
    path: String,
    /// Rows of (key, value); an emptied value clears the key.
    rows: Vec<(String, String)>,
    original: BTreeMap<String, String>,
    new_key: String,
    new_value: String,
}

pub struct Projects {
    data: Loader<Vec<ProjectRow>>,
    edit: Option<Edit>,
    filter: String,
}

impl Edit {
    fn of(r: &ProjectRow) -> Self {
        Self {
            node_id: r.node_id.clone(),
            node_name: r.node_name.clone(),
            path: r.path.clone(),
            rows: r
                .prefs
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            original: r.prefs.clone(),
            ..Default::default()
        }
    }

    /// What is wrong with the new key and its value, if anything.
    fn new_key_issue(&self) -> &'static str {
        let (k, v) = (self.new_key.trim(), self.new_value.trim());
        if k.is_empty() && v.is_empty() {
            ""
        } else if k.is_empty() {
            "Name the new key."
        } else if v.is_empty() {
            "Give the new key a value."
        } else if self.original.contains_key(k) {
            "That key is already in the list."
        } else {
            ""
        }
    }

    /// The footer: what will be sent, and whether it can be.
    fn summary(&self) -> (String, bool) {
        let issue = self.new_key_issue();
        if !issue.is_empty() {
            return (issue.into(), false);
        }
        let (set, unset) = diff(self);
        match set.len() + unset.len() {
            0 => ("No changes".into(), false),
            1 => ("1 change, applied when the node reports back".into(), true),
            n => (
                format!("{n} changes, applied when the node reports back"),
                true,
            ),
        }
    }
}

impl Projects {
    pub fn new(model: &Model) -> Self {
        Self {
            data: Loader::new(
                model,
                &[
                    "host.inventory",
                    "settings.project_prefs",
                    "node.",
                    "factory.",
                ],
                |core| async move { ov::project_overrides(&core).await },
            ),
            edit: None,
            filter: String::new(),
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        let p = theme::palette(ui.ctx());
        let rows = match self.data.get() {
            None => {
                ui.spinner();
                return;
            }
            Some(Err(e)) => {
                ui.colored_label(p.red, e);
                return;
            }
            Some(Ok(r)) => r,
        };
        if rows.is_empty() {
            kit::empty(ui, icons::FOLDER, "No projects reported by any node");
            return;
        }
        Field::search("Filter by node, path or repository")
            .width(320.0)
            .text(ui, &mut self.filter);
        ui.add_space(6.0);
        let f = self.filter.to_lowercase();
        for r in rows.iter().filter(|r| {
            f.is_empty()
                || r.path.to_lowercase().contains(&f)
                || r.repo.to_lowercase().contains(&f)
                || r.node_name.to_lowercase().contains(&f)
        }) {
            kit::hline_full(ui, p.line);
            ui.horizontal_wrapped(|ui| {
                kit::dot(ui, if r.online { p.green } else { p.muted });
                ui.label(egui::RichText::new(&r.node_name).strong());
                ui.label(kit::mono(&r.path, 12.0, p.muted));
                if !r.repo.is_empty() {
                    kit::tag(ui, &r.repo);
                }
                ui.label(
                    egui::RichText::new(format!("{} keys", r.prefs.len()))
                        .size(12.0)
                        .color(p.muted),
                )
                .on_hover_text(
                    r.prefs
                        .iter()
                        .map(|(k, v)| format!("{k} = {v}"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
                if let Some(c) = &r.last_change {
                    let (icon, text, color) = match c.state.as_str() {
                        "sent" => (icons::HOURGLASS, "Waiting for the node", p.gold_text),
                        "applied" => (icons::CHECK_CIRCLE, "Applied", p.green),
                        "not_applied" => (icons::WARNING, "Not applied", p.amber),
                        _ => (icons::PROHIBIT, "Refused", p.red),
                    };
                    kit::chip(ui, &icons::label(icon, text), color).on_hover_text(format!(
                        "{}{}",
                        fmt::when(c.at),
                        if c.reason.is_empty() {
                            String::new()
                        } else {
                            format!(" · {}", c.reason)
                        }
                    ));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_enabled_ui(r.editable && r.online, |ui| {
                        if kit::ghost_button(ui, &icons::label(icons::PENCIL_SIMPLE, "Edit"))
                            .on_disabled_hover_text(if r.editable {
                                "The node is offline"
                            } else {
                                "The host runs without --web-project-settings"
                            })
                            .clicked()
                        {
                            self.edit = Some(Edit::of(r));
                        }
                    });
                });
            });
        }
        self.edit_dialog(ui.ctx(), model);
    }

    fn edit_dialog(&mut self, ctx: &egui::Context, model: &Model) {
        let Some(e) = &mut self.edit else {
            return;
        };
        let dialog = Dialog::new("project_overrides", icons::SLIDERS, "Project overrides");
        let act = dialog.show(ctx, |d| {
            let first = d.opened;
            d.body(|ui| fields(ui, e, first));
            let (say, ready) = e.summary();
            d.foot(
                Foot::new("Send to node")
                    .icon(icons::PAPER_PLANE_TILT)
                    .say(say)
                    .ready(ready),
            )
        });
        if act == Act::Go {
            let (set, unset) = diff(e);
            let (node, path) = (e.node_id.clone(), e.path.clone());
            model.act(move |m| async move {
                ov::set_project_prefs(m.core(), &node, &path, &set, &unset, "owner").await?;
                Ok(Some(Notice::Info("Sent; waiting for the node".into())))
            });
        }
        if act != Act::None {
            self.edit = None;
        }
    }
}

/// Each key beside its value, then a row for a new one.
fn fields(ui: &mut egui::Ui, e: &mut Edit, first: bool) {
    let p = theme::palette(ui.ctx());
    ui.spacing_mut().item_spacing.y = 10.0;
    let place = format!("{} · {}", e.node_name, e.path);
    ui.add(egui::Label::new(kit::mono(&place, 12.0, p.muted)).wrap());
    let half = ((ui.available_width() - 12.0) / 2.0).floor();
    let pair = |ui: &mut egui::Ui, add: &mut dyn FnMut(&mut egui::Ui, usize)| {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            for side in 0..2 {
                let layout = egui::Layout::top_down(egui::Align::Min);
                ui.allocate_ui_with_layout(egui::vec2(half, HEIGHT), layout, |ui| {
                    ui.set_width(half);
                    add(ui, side)
                });
            }
        });
    };
    for (i, (k, v)) in e.rows.iter_mut().enumerate() {
        let mut name = None;
        pair(ui, &mut |ui, side| {
            if side == 0 {
                ui.add_space(9.0);
                let l = ui.add(egui::Label::new(kit::mono(k, 13.0, p.text)).wrap());
                name = Some(l.id);
                return;
            }
            let out = Field::bare("Cleared")
                .salt(&*k)
                .mono()
                .focus(first && i == 0)
                .text(ui, v);
            if let Some(id) = name {
                out.response.labelled_by(id);
            }
        });
    }
    pair(ui, &mut |ui, side| {
        if side == 0 {
            Field::bare("new.key").mono().text(ui, &mut e.new_key);
        } else {
            Field::bare("Value").mono().text(ui, &mut e.new_value);
        }
    });
    help_line(ui, "An empty value clears the key.", p.muted);
}

/// What the draft changes: keys to set and keys to clear.
fn diff(e: &Edit) -> (BTreeMap<String, String>, Vec<String>) {
    let mut set = BTreeMap::new();
    let mut unset = Vec::new();
    for (k, v) in &e.rows {
        // Compared before trimming: a stored blank or padded value nobody
        // touched is not a change.
        let was = e.original.get(k).map(String::as_str);
        if was == Some(v.as_str()) {
            continue;
        }
        let v = v.trim();
        if v.is_empty() {
            unset.push(k.clone());
        } else if was != Some(v) {
            set.insert(k.clone(), v.to_string());
        }
    }
    let nk = e.new_key.trim();
    if !nk.is_empty() && !e.new_value.trim().is_empty() {
        set.insert(nk.to_string(), e.new_value.trim().to_string());
    }
    (set, unset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_sets_changed_and_clears_emptied() {
        let mut e = Edit::of(&row(&[("a", "1"), ("b", "2")]));
        e.rows[1].1.clear();
        e.new_key = "c".into();
        e.new_value = " 3 ".into();
        let (set, unset) = diff(&e);
        assert_eq!(set, BTreeMap::from([("c".to_string(), "3".to_string())]));
        assert_eq!(unset, vec!["b".to_string()]);
        let (say, ready) = e.summary();
        assert_eq!(say, "2 changes, applied when the node reports back");
        assert!(ready);
    }

    fn row(prefs: &[(&str, &str)]) -> ProjectRow {
        ProjectRow {
            node_id: "n".into(),
            node_name: "build-box".into(),
            path: "/srv/app".into(),
            prefs: prefs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            online: true,
            editable: true,
            repo: String::new(),
            reported_at: 0,
            last_change: None,
        }
    }

    #[test]
    fn opening_and_sending_changes_nothing() {
        let e = Edit::of(&row(&[("a", "1"), ("blank", ""), ("padded", " x ")]));
        assert_eq!(diff(&e), (BTreeMap::new(), vec![]));
        assert_eq!(e.summary(), ("No changes".into(), false));
        assert_eq!((e.node_id.as_str(), e.path.as_str()), ("n", "/srv/app"));
        assert_eq!(e.node_name, "build-box");
    }

    #[test]
    fn half_a_new_key_is_said_not_dropped() {
        let mut e = Edit::of(&row(&[("a", "1")]));
        e.new_key = "b".into();
        assert_eq!(e.summary(), ("Give the new key a value.".into(), false));
        e.new_value = "2".into();
        assert!(e.summary().1);
        e.new_key = "a".into();
        assert_eq!(e.new_key_issue(), "That key is already in the list.");
        e.new_key.clear();
        assert_eq!(e.summary(), ("Name the new key.".into(), false));
    }
}
