//! The Map tab of the Library screen: what starts each workflow and what it
//! uses, in columns from trigger to model tier
//! (`kls_engine::library_map`). Picking a box lights its chain; a box with
//! a library file opens it in the Files tab.

use crate::icons;
use crate::kit;
use crate::loader::Loader;
use crate::model::Model;
use crate::theme;
use egui::{Color32, CornerRadius, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui, vec2};
use kls_engine::library_map::{self as lm, Col, LibraryMap};
use std::collections::BTreeSet;

const BOX_H: f32 = 46.0;
const ROW_GAP: f32 = 10.0;
const COL_GAP: f32 = 36.0;
const MIN_COL_W: f32 = 150.0;
const HEAD_H: f32 = 28.0;

/// What a click on the map asks the Library screen to do.
pub enum Go {
    /// Open this library file in the Files tab.
    File(String),
}

pub struct Map {
    map: Loader<LibraryMap>,
    selected: Option<String>,
}

impl Map {
    pub fn new(model: &Model) -> Self {
        Self {
            map: Loader::new(
                model,
                &["library.", "workflow.", "agent.", "crew.", "settings."],
                |core| async move { lm::map(&core).await },
            ),
            selected: None,
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, model: &Model) -> Option<Go> {
        let m = match self.map.get() {
            None => {
                ui.spinner();
                return None;
            }
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
                return None;
            }
            Some(Ok(m)) => m,
        };
        if m.nodes.is_empty() {
            kit::empty(
                ui,
                icons::TREE_STRUCTURE,
                "No published workflows yet: the map starts from a workflow",
            );
            return None;
        }
        let pal = theme::palette(ui.ctx());
        let sel = self
            .selected
            .as_ref()
            .and_then(|k| m.nodes.iter().position(|n| &n.key == k));
        if self.selected.is_some() && sel.is_none() {
            self.selected = None;
        }
        let mut go = None;
        if let Some(i) = sel {
            go = self.detail_ui(ui, model, &m, i);
            ui.add_space(10.0);
        } else {
            ui.label(
                RichText::new("Pick a box to light what it starts and what starts it.")
                    .color(pal.muted),
            );
            ui.add_space(6.0);
        }
        let lit: Option<BTreeSet<usize>> = sel.map(|i| m.reach(i));

        let cols: Vec<Col> = Col::ALL
            .into_iter()
            .filter(|c| m.nodes.iter().any(|n| n.col == *c))
            .collect();
        let n_cols = cols.len() as f32;
        let col_w = ((ui.available_width() - COL_GAP * (n_cols - 1.0)) / n_cols).max(MIN_COL_W);
        let rows = cols
            .iter()
            .map(|c| m.nodes.iter().filter(|n| n.col == *c).count())
            .max()
            .unwrap_or(0) as f32;
        let size = vec2(
            col_w * n_cols + COL_GAP * (n_cols - 1.0),
            HEAD_H + rows * (BOX_H + ROW_GAP),
        );

        let mut clicked = None;
        egui::ScrollArea::both()
            .id_salt("library_map")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                let painter = ui.painter_at(rect);
                // Each node's box.
                let mut boxes = vec![Rect::NOTHING; m.nodes.len()];
                for (ci, c) in cols.iter().enumerate() {
                    let x = rect.left() + ci as f32 * (col_w + COL_GAP);
                    painter.text(
                        Pos2::new(x, rect.top()),
                        egui::Align2::LEFT_TOP,
                        c.title().to_uppercase(),
                        egui::FontId::proportional(11.0),
                        pal.muted,
                    );
                    let mut y = rect.top() + HEAD_H;
                    for (i, _) in m.nodes.iter().enumerate().filter(|(_, n)| n.col == *c) {
                        boxes[i] = Rect::from_min_size(Pos2::new(x, y), vec2(col_w, BOX_H));
                        y += BOX_H + ROW_GAP;
                    }
                }
                let on = |i: usize| lit.as_ref().is_none_or(|l| l.contains(&i));
                // Edges under the boxes.
                for &(a, b) in &m.edges {
                    let (ra, rb) = (boxes[a], boxes[b]);
                    let p0 = Pos2::new(ra.right(), ra.center().y);
                    let p3 = Pos2::new(rb.left(), rb.center().y);
                    let dx = (p3.x - p0.x) * 0.5;
                    let both = on(a) && on(b);
                    let color = match (&lit, both) {
                        (Some(_), true) => pal.gold_text,
                        (Some(_), false) => faint(pal.line),
                        (None, _) => pal.line,
                    };
                    let width = if lit.is_some() && both { 2.0 } else { 1.0 };
                    painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
                        [
                            p0,
                            Pos2::new(p0.x + dx, p0.y),
                            Pos2::new(p3.x - dx, p3.y),
                            p3,
                        ],
                        false,
                        Color32::TRANSPARENT,
                        Stroke::new(width, color),
                    ));
                }
                for (i, n) in m.nodes.iter().enumerate() {
                    let r = boxes[i];
                    let resp =
                        ui.interact(r, ui.scope_id().with(("map_node", &n.key)), Sense::click());
                    let dim = !on(i);
                    let edge = if sel == Some(i) {
                        pal.gold
                    } else if n.missing {
                        pal.red
                    } else if resp.hovered() {
                        pal.gold_edge
                    } else {
                        pal.line
                    };
                    let fill = if sel == Some(i) {
                        pal.gold_wash
                    } else {
                        pal.panel
                    };
                    painter.rect(
                        r,
                        CornerRadius::same(8),
                        if dim { faint(fill) } else { fill },
                        Stroke::new(1.0, if dim { faint(edge) } else { edge }),
                        StrokeKind::Inside,
                    );
                    let text = if dim { faint(pal.text) } else { pal.text };
                    let muted = if dim { faint(pal.muted) } else { pal.muted };
                    let clip = r.shrink2(vec2(10.0, 0.0));
                    let p = painter.with_clip_rect(clip);
                    p.text(
                        Pos2::new(clip.left(), r.top() + 8.0),
                        egui::Align2::LEFT_TOP,
                        &n.label,
                        egui::FontId::proportional(13.0),
                        text,
                    );
                    if !n.note.is_empty() {
                        p.text(
                            Pos2::new(clip.left(), r.top() + 26.0),
                            egui::Align2::LEFT_TOP,
                            &n.note,
                            egui::FontId::proportional(11.0),
                            if n.missing { pal.red } else { muted },
                        );
                    }
                    if resp.clicked() {
                        clicked = Some(i);
                    }
                    resp.on_hover_text(&n.label);
                }
            });
        if let Some(i) = clicked {
            let k = m.nodes[i].key.clone();
            self.selected = if self.selected.as_ref() == Some(&k) {
                None
            } else {
                Some(k)
            };
        }
        go
    }

    fn detail_ui(&mut self, ui: &mut Ui, model: &Model, m: &LibraryMap, i: usize) -> Option<Go> {
        let n = &m.nodes[i];
        let pal = theme::palette(ui.ctx());
        let mut go = None;
        kit::card(ui).inner_margin(12).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                kit::tag(ui, n.col.title());
                ui.label(RichText::new(&n.label).strong());
                if !n.note.is_empty() {
                    ui.label(RichText::new(&n.note).color(if n.missing { pal.red } else { pal.muted }));
                }
                if let Some(p) = &n.path
                    && kit::ghost_button(ui, &icons::label(icons::FILE_TEXT, p))
                        .on_hover_text("Open in the Files tab")
                        .clicked()
                {
                    go = Some(Go::File(p.clone()));
                }
                if let Some(id) = &n.workflow
                    && kit::ghost_button(ui, &icons::label(icons::TREE_STRUCTURE, "Open the workflow"))
                        .clicked()
                {
                    model.go(crate::Screen::Workflows, Some(id.clone()));
                }
                if kit::ghost_button(ui, "Clear").clicked() {
                    self.selected = None;
                }
            });
            if n.missing {
                ui.colored_label(
                    pal.red,
                    match n.col {
                        Col::Skill => "No skill of this name is in the library; the agent runs without it.",
                        _ => "Named by a workflow or crew, but no saved or builtin item has this name.",
                    },
                );
            }
        });
        go
    }
}

/// A colour faded for the parts of the map outside the picked chain.
fn faint(c: Color32) -> Color32 {
    c.gamma_multiply(0.3)
}
