//! Knowledge across hosts (belai-counterparts row 49), opened from Memory:
//! one search over every online host's index, each hit naming its host, and
//! a reindex per advertised index. Snippets are host text, shown as plain
//! text only.

use crate::icons;
use crate::kit;
use crate::kit::dialog::{self, Act, Dialog, Foot};
use crate::kit::field::{Field, weight};
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::theme::palette;
use egui::{Align, Layout, RichText};
use kls_core::belai::knowledge::{self, SearchReport};
use std::sync::{Arc, Mutex};

const BY: &str = "owner";
const SCOPES: [(&str, &str); 3] = [
    ("", "Everything"),
    ("profile", "Profiles"),
    ("project", "Projects"),
];

/// (node id, node name, [(scope, key, docs)]).
type NodeIndexes = (String, String, Vec<(String, String, i64)>);

pub struct Window {
    pub open: bool,
    query: String,
    scope: String,
    result: Arc<Mutex<Option<Result<SearchReport, String>>>>,
    busy: Arc<Mutex<bool>>,
    indexes: Loader<Vec<NodeIndexes>>,
}

/// Who answered the last search, for the footer.
fn answered(rep: &SearchReport) -> String {
    if let Some(why) = &rep.refused {
        return why.clone();
    }
    let all = rep.nodes.len();
    let ok = rep.nodes.iter().filter(|(_, s)| s == "ok").count();
    let who = match (ok, all) {
        (_, 0) => return "No online node could be asked".into(),
        (1, 1) => format!("{} answered", rep.nodes[0].0),
        (0, 1) => format!("{} did not answer", rep.nodes[0].0),
        (2, 2) => "Both online nodes answered".into(),
        (0, n) => format!("None of {n} online nodes answered"),
        (a, n) if a == n => format!("All {n} online nodes answered"),
        (a, n) => format!("{a} of {n} online nodes answered"),
    };
    // Every node answered, but one of them only in part.
    if rep.partial && ok == all {
        format!("{who}, not all of them in full")
    } else {
        who
    }
}

impl Window {
    pub fn new(model: &Model) -> Self {
        Self {
            open: false,
            query: String::new(),
            scope: String::new(),
            result: Arc::default(),
            busy: Arc::default(),
            indexes: Loader::new(model, &["node."], |core| async move {
                let online = match core.gateway().ok() {
                    Some(g) => g.online().await,
                    None => Vec::new(),
                };
                Ok(core
                    .store()
                    .nodes()
                    .await?
                    .into_iter()
                    .filter(|n| online.contains(&n.id))
                    .map(|n| {
                        let ix = knowledge::indexes(&n);
                        (n.id, n.name, ix)
                    })
                    .filter(|(_, _, ix)| !ix.is_empty())
                    .collect())
            }),
        }
    }

    pub fn ui(&mut self, ctx: &egui::Context, model: &Model) {
        if !self.open {
            return;
        }
        let act = Dialog::new("knowledge", icons::BOOKS, "Search knowledge")
            .width(640.0)
            .show(ctx, |d| {
                let first = d.opened;
                d.body(|ui| self.body(ui, model, first));
                let say = if *self.busy.lock().unwrap() {
                    "Asking every online node".to_string()
                } else {
                    match &*self.result.lock().unwrap() {
                        Some(Ok(rep)) => answered(rep),
                        _ => String::new(),
                    }
                };
                d.foot(Foot::new("").say(say).cancel("Close"))
            });
        if act == Act::Close {
            self.open = false;
        }
    }

    fn search_row(&mut self, ui: &mut egui::Ui, model: &Model, first: bool) {
        let busy = *self.busy.lock().unwrap();
        let mut go = false;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
            let w = (ui.available_width() - 290.0).max(200.0);
            let r = Field::search("Search every index")
                .width(w)
                .focus(first)
                .text(ui, &mut self.query);
            go |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            Field::new("In").filter(ui, &mut self.scope, &"", &SCOPES);
            let ready = !busy && !self.query.trim().is_empty();
            go |= dialog::go_button(ui, "Search", ready).clicked();
            go &= ready;
            if busy {
                ui.spinner();
            }
        });
        if !go {
            return;
        }
        let (q, scope) = (self.query.clone(), self.scope.clone());
        let (slot, flag) = (self.result.clone(), self.busy.clone());
        *flag.lock().unwrap() = true;
        model.act(move |m| async move {
            let r = knowledge::search(m.core(), &q, &scope, "", 20, BY).await;
            *flag.lock().unwrap() = false;
            let refused = r.as_ref().ok().and_then(|r| r.refused.clone());
            *slot.lock().unwrap() = Some(r.map_err(|e| format!("{e:#}")));
            Ok(refused.map(Notice::Error))
        });
    }

    fn body(&mut self, ui: &mut egui::Ui, model: &Model, first: bool) {
        let p = palette(ui.ctx());
        self.search_row(ui, model, first);
        match self.result.lock().unwrap().clone() {
            None => {}
            Some(Err(e)) => {
                ui.colored_label(p.red, e);
            }
            Some(Ok(rep)) => hits_ui(ui, &rep),
        }
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.label(weight("Indexes", 600.0).size(15.0).color(p.text));
            self.indexes_ui(ui, model);
        });
    }

    fn indexes_ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        let p = palette(ui.ctx());
        let nodes = match self.indexes.get() {
            Some(Ok(n)) => n,
            Some(Err(e)) => {
                ui.colored_label(p.red, e);
                return;
            }
            None => {
                ui.spinner();
                return;
            }
        };
        if nodes.is_empty() {
            kit::empty(ui, icons::BOOKS, "No host lists an index");
            return;
        }
        kit::field::help_line(
            ui,
            "Reindex makes the host read and classify its files again.",
            p.muted,
        );
        for (id, name, ixs) in nodes {
            for (scope, key, docs) in ixs {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let text = icons::label(icons::ARROWS_CLOCKWISE, "Reindex");
                        if dialog::plain_button(ui, &text, true).clicked() {
                            let (id, scope, key) = (id.clone(), scope.clone(), key.clone());
                            model.act(move |m| async move {
                                knowledge::reindex(m.core(), &id, &scope, &key, BY).await?;
                                Ok(Some(Notice::Info("Reindex sent".into())))
                            });
                        }
                        ui.with_layout(Layout::top_down(Align::Min), |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(weight(&name, 500.0).color(p.text));
                            let s = if docs == 1 { "" } else { "s" };
                            let line = format!("{scope}:{key}, {docs} document{s}");
                            ui.add(egui::Label::new(kit::mono(&line, 12.0, p.muted)).truncate());
                        });
                    });
                });
                kit::hline_full(ui, p.line);
            }
        }
    }
}

fn hits_ui(ui: &mut egui::Ui, rep: &SearchReport) {
    let p = palette(ui.ctx());
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        ui.horizontal_wrapped(|ui| {
            for (n, s) in &rep.nodes {
                let (icon, c) = if s == "ok" {
                    (icons::CHECK_CIRCLE, p.green)
                } else {
                    (icons::X_CIRCLE, p.red)
                };
                kit::chip(ui, &icons::label(icon, n), c).on_hover_text(s);
            }
            if rep.partial {
                ui.label(icons::label(icons::WARNING, "Partial"));
            }
        });
        // The reason a node gave nothing, in view.
        for (n, s) in rep.nodes.iter().filter(|(_, s)| s != "ok") {
            kit::field::help_line(ui, &format!("{n}: {s}"), p.red);
        }
        if rep.hits.is_empty() {
            kit::empty(ui, icons::MAGNIFYING_GLASS, "No hits");
        }
        egui::ScrollArea::vertical()
            .id_salt("knowledge_hits")
            .max_height(320.0)
            .show(ui, |ui| {
                for h in &rep.hits {
                    kit::inset(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(weight(&h.node_name, 500.0).color(p.text));
                            ui.label(kit::mono(&h.index, 12.0, p.muted));
                            let score = format!("score {:.2}", h.score);
                            ui.label(kit::mono(&score, 12.0, p.muted));
                        });
                        ui.label(kit::mono(&h.address, 12.0, p.muted));
                        // Host text: plain label, never markup.
                        ui.label(RichText::new(&h.snippet));
                    });
                }
            });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rep(nodes: &[(&str, &str)], partial: bool) -> SearchReport {
        SearchReport {
            partial,
            nodes: nodes
                .iter()
                .map(|(n, s)| (n.to_string(), s.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn the_footer_says_who_answered() {
        let ok = |n| (n, "ok");
        assert_eq!(answered(&rep(&[], false)), "No online node could be asked");
        assert_eq!(answered(&rep(&[ok("a")], false)), "a answered");
        let late = ("b", "timeout: ");
        assert_eq!(answered(&rep(&[late], true)), "b did not answer");
        let two = [ok("a"), ok("b")];
        assert_eq!(answered(&rep(&two, false)), "Both online nodes answered");
        assert_eq!(
            answered(&rep(&two, true)),
            "Both online nodes answered, not all of them in full"
        );
        assert_eq!(
            answered(&rep(&[ok("a"), late], true)),
            "1 of 2 online nodes answered"
        );
        let mut r = rep(&[], false);
        r.refused = Some("factory stopped".into());
        assert_eq!(answered(&r), "factory stopped");
    }
}
