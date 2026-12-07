//! The vault's tables: framed rows that can be picked, scrolling sideways
//! when the columns do not fit.

use crate::kit;
use crate::theme::palette;
use egui::{
    Align, CursorIcon, Layout, Rect, Response, RichText, Role, Sense, Stroke, StrokeKind, Ui,
    UiBuilder, WidgetInfo, pos2, vec2,
};

/// A row with one line of text.
pub const LINE: f32 = 42.0;
/// A row with two.
pub const TWO: f32 = 56.0;
const PAD: f32 = 14.0;

/// A column: its title, its least width and its share of what is left.
pub struct Col(pub &'static str, pub f32, pub f32);

fn widths(cols: &[Col], w: f32) -> Vec<f32> {
    let least: f32 = cols.iter().map(|c| c.1).sum();
    let shares: f32 = cols.iter().map(|c| c.2).sum();
    let spare = (w - least).max(0.0);
    cols.iter()
        .map(|c| c.1 + spare * c.2 / shares.max(f32::EPSILON))
        .collect()
}

/// Which row is chosen, and whether to bring it into view.
pub struct Pick {
    pub row: Option<usize>,
    pub scroll: bool,
    /// What each row is called, for a screen reader.
    pub names: Vec<String>,
}

/// `n` rows of height `h`. `cell` fills one cell (row, column). With `pick`
/// the rows can be chosen: gives the one clicked.
pub fn show(
    ui: &mut Ui,
    id: &str,
    cols: &[Col],
    (n, h): (usize, f32),
    pick: Option<&Pick>,
    mut cell: impl FnMut(&mut Ui, usize, usize),
) -> Option<usize> {
    let p = palette(ui.ctx());
    let mut clicked = None;
    kit::table_frame(ui).show(ui, |ui| {
        egui::ScrollArea::horizontal()
            .id_salt(id)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let least: f32 = cols.iter().map(|c| c.1).sum();
                let w = ui.available_width().max(least);
                let ws = widths(cols, w);
                let mut cells = |ui: &mut Ui, rect: Rect, row: Option<usize>| {
                    let mut x = rect.left();
                    for (c, cw) in ws.iter().enumerate() {
                        let r = Rect::from_min_max(
                            pos2(x, rect.top() + 1.0),
                            pos2(x + cw, rect.bottom()),
                        );
                        x += cw;
                        let mut inner = ui.new_child(
                            UiBuilder::new()
                                .id_salt((id, row, c))
                                .max_rect(r.shrink2(vec2(PAD, 0.0)))
                                .layout(Layout::left_to_right(Align::Center)),
                        );
                        inner.shrink_clip_rect(r);
                        match row {
                            Some(i) => cell(&mut inner, i, c),
                            None => kit::th(&mut inner, cols[c].0),
                        }
                    }
                };
                let (head, _) = ui.allocate_exact_size(vec2(w, 38.0), Sense::hover());
                cells(ui, head, None);
                for i in 0..n {
                    let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
                    let on = pick.is_some_and(|k| k.row == Some(i));
                    if on && pick.is_some_and(|k| k.scroll) {
                        ui.scroll_to_rect(rect, Some(Align::Center));
                    }
                    if !ui.is_rect_visible(rect) {
                        continue;
                    }
                    // Sensed before the cells, so a link in one wins.
                    if let Some(k) = pick
                        && pickable(ui, rect, (id, i), on, &k.names[i]).clicked()
                    {
                        clicked = Some(i);
                    }
                    ui.painter()
                        .hline(rect.x_range(), rect.top(), Stroke::new(1.0, p.line));
                    cells(ui, rect, Some(i));
                }
            });
    });
    clicked
}

fn pickable(
    ui: &Ui,
    rect: Rect,
    id: impl std::hash::Hash + std::fmt::Debug,
    on: bool,
    name: &str,
) -> Response {
    let p = palette(ui.ctx());
    let r = ui
        .interact(rect, ui.scope_id().with(id), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    r.widget_info(|| WidgetInfo::selected(Role::Button, true, on, name));
    if on {
        kit::selected_row(ui, rect);
        // The edge says it without relying on the tint.
        let bar = Rect::from_min_size(rect.min, vec2(3.0, rect.height()));
        ui.painter().rect_filled(bar, 0.0, p.gold);
    } else if r.hovered() {
        ui.painter().rect_filled(rect, 0.0, p.panel2);
    }
    if r.has_focus() {
        ui.painter()
            .rect_stroke(rect, 0.0, Stroke::new(2.0, p.gold_text), StrokeKind::Inside);
    }
    r
}

/// One line of cell text, cut to the cell.
pub fn say(ui: &mut Ui, text: RichText) -> Response {
    ui.add(
        egui::Label::new(text.size(13.5))
            .truncate()
            .selectable(false),
    )
}

/// A name over a smaller line, centred in the row.
pub fn two(ui: &mut Ui, top: RichText, below: RichText) {
    let h = ui.max_rect().height();
    ui.with_layout(Layout::top_down(Align::Min), |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.add_space(((h - 37.0) / 2.0).max(0.0));
        for t in [top, below] {
            ui.add(egui::Label::new(t).truncate().selectable(false));
        }
    });
}

/// Links at the right of a row, the last one first.
pub fn actions(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 16.0;
        add(ui)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_share_what_is_left() {
        let c = [Col("a", 100.0, 1.0), Col("b", 50.0, 0.0)];
        assert_eq!(widths(&c, 200.0), [150.0, 50.0]);
        assert_eq!(widths(&c, 80.0), [100.0, 50.0], "never below the least");
    }
}
