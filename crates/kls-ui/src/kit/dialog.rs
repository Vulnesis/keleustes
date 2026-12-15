//! Every dialog: centred over a dimmed app, a plain head, a body that
//! scrolls when the window is short, and a footer that says what will
//! happen (or what is missing) beside one main action.
//!
//! ```ignore
//! let act = Dialog::new("budget", icons::WALLET, "New budget").show(ctx, |d| {
//!     d.body(|ui| form.ui(ui));
//!     d.foot(Foot::new("Save budget").say(form.summary()).ready(form.ok()))
//! });
//! ```
//!
//! Esc, Cancel and the close button give [`Act::Close`]. A click outside
//! does too, but only while nothing in the dialog has been edited.

use super::field::{GAP, edits, weight};
use crate::icons;
use crate::theme::palette;
use egui::{
    Align, Color32, Context, Frame, Id, Layout, Margin, Modal, Response, RichText, Stroke, Ui, vec2,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Act {
    #[default]
    None,
    Close,
    /// The main action.
    Go,
    /// The second action (`Foot::also`).
    Also,
}

pub struct Dialog<'a> {
    id: Id,
    icon: &'a str,
    title: &'a str,
    width: f32,
    danger: bool,
    locked: bool,
}

impl<'a> Dialog<'a> {
    pub fn new(id: impl std::hash::Hash + std::fmt::Debug, icon: &'a str, title: &'a str) -> Self {
        Self {
            id: Id::unique(("kit_dialog", id)),
            icon,
            title,
            width: 560.0,
            danger: false,
            locked: false,
        }
    }
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }
    /// A red icon, for dialogs that end or remove something.
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
    /// A click outside never closes it (work is under way inside).
    pub fn locked(mut self, locked: bool) -> Self {
        self.locked = locked;
        self
    }

    pub fn show(self, ctx: &Context, add: impl FnOnce(&mut Parts<'_>) -> Act) -> Act {
        let p = palette(ctx);
        let screen = ctx.content_rect();
        let width = self.width.min(screen.width() - 32.0).max(240.0);
        let pass = ctx.cumulative_pass_nr();
        // (the pass it was last shown in, whether anything was edited)
        let (last, mut dirty) = ctx
            .data(|d| d.get_temp::<(u64, bool)>(self.id))
            .unwrap_or((0, false));
        let opened = last == 0 || pass > last + 1;
        if opened {
            dirty = false;
        }
        let before = edits(ctx);
        let shadow = ctx.global_style().visuals.window_shadow;
        let resp = Modal::new(self.id)
            .backdrop_color(Color32::from_black_alpha(if p.bg.r() < 128 {
                150
            } else {
                90
            }))
            .frame(
                Frame::new()
                    .fill(p.panel)
                    .stroke(Stroke::new(1.0, p.line_strong()))
                    .shadow(shadow),
            )
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 0.0;
                let mut close = false;
                Frame::new()
                    .inner_margin(Margin {
                        left: 22,
                        right: 14,
                        top: 18,
                        bottom: 4,
                    })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            let c = if self.danger { p.red } else { p.text };
                            ui.label(RichText::new(self.icon).size(20.0).color(c));
                            let room = (ui.available_width() - 40.0).max(40.0);
                            ui.scope(|ui| {
                                ui.set_max_width(room);
                                ui.add(
                                    egui::Label::new(
                                        weight(self.title, 600.0).size(17.0).color(p.text),
                                    )
                                    .truncate(),
                                );
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let x = egui::Button::new(
                                    RichText::new(icons::X).size(15.0).color(p.muted),
                                )
                                .frame(false)
                                .min_size(vec2(28.0, 28.0));
                                close = ui.add(x).on_hover_text("Close").clicked();
                            });
                        });
                    });
                let mut parts = Parts {
                    ui,
                    opened,
                    // Head, footer and some air around the window.
                    max_body: (screen.height() - 190.0).max(120.0),
                };
                let act = add(&mut parts);
                if close { Act::Close } else { act }
            });
        dirty |= edits(ctx) != before;
        ctx.data_mut(|d| d.insert_temp(self.id, (pass, dirty)));
        let esc = resp.is_top_modal
            && !resp.any_popup_open
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let outside =
            resp.backdrop_response.clicked() && !resp.any_popup_open && !dirty && !self.locked;
        match resp.inner {
            Act::None if esc || outside => Act::Close,
            act => act,
        }
    }
}

/// The open dialog, for adding its body and footer.
pub struct Parts<'u> {
    ui: &'u mut Ui,
    /// True in the first frame: put the cursor in the first field.
    pub opened: bool,
    max_body: f32,
}

impl Parts<'_> {
    pub fn ui(&mut self) -> &mut Ui {
        self.ui
    }

    /// What stays in view above the body while that scrolls.
    pub fn pinned<R>(&mut self, add: impl FnOnce(&mut Ui) -> R) -> R {
        let r = Frame::new()
            .inner_margin(Margin {
                left: 22,
                right: 22,
                top: 14,
                bottom: 4,
            })
            .show(self.ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = GAP;
                add(ui)
            });
        self.max_body = (self.max_body - r.response.rect.height()).max(120.0);
        r.inner
    }

    pub fn body<R>(&mut self, add: impl FnOnce(&mut Ui) -> R) -> R {
        egui::ScrollArea::vertical()
            .max_height(self.max_body)
            // Its full height at once. egui otherwise grows it 64px a frame,
            // and the footer slides away from the pointer.
            .min_scrolled_height(self.max_body)
            .auto_shrink([false, true])
            .show(self.ui, |ui| {
                Frame::new()
                    .inner_margin(Margin {
                        left: 22,
                        right: 22,
                        top: 14,
                        bottom: 22,
                    })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = GAP;
                        add(ui)
                    })
                    .inner
            })
            .inner
    }

    /// Columns side by side in place of [`Parts::body`], each scrolling on
    /// its own over the body's full height, with a rule between them.
    /// `widths`: a fixed width each, or None for the one that takes the
    /// rest. `shade` marks the columns drawn on the darker ground.
    pub fn panes(
        &mut self,
        widths: &[Option<f32>],
        shade: &[usize],
        mut add: impl FnMut(&mut Ui, usize),
    ) {
        let p = palette(self.ui.ctx());
        let h = self.max_body;
        let full = self.ui.available_width();
        let fixed: f32 = widths.iter().flatten().sum();
        let flex = (full - fixed).max(160.0);
        self.ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            for (i, w) in widths.iter().enumerate() {
                let w = w.unwrap_or(flex);
                let r =
                    ui.allocate_ui_with_layout(vec2(w, h), Layout::top_down(Align::Min), |ui| {
                        ui.set_width(w);
                        ui.set_height(h);
                        if shade.contains(&i) {
                            ui.painter().rect_filled(ui.max_rect(), 0.0, p.bg);
                        }
                        egui::ScrollArea::vertical()
                            .id_salt(("kit_pane", i))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                Frame::new().inner_margin(Margin::symmetric(20, 16)).show(
                                    ui,
                                    |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.spacing_mut().item_spacing.y = GAP;
                                        add(ui, i);
                                    },
                                );
                            });
                    });
                if i + 1 < widths.len() {
                    let rect = r.response.rect;
                    ui.painter()
                        .vline(rect.right(), rect.y_range(), Stroke::new(1.0, p.line));
                }
            }
        });
    }

    pub fn foot(&mut self, foot: Foot<'_>) -> Act {
        foot.ui(self.ui)
    }
}

/// The bottom of a dialog.
#[derive(Clone, Debug)]
pub struct Foot<'a> {
    go: &'a str,
    icon: &'a str,
    say: String,
    bad: bool,
    ready: bool,
    busy: bool,
    danger: bool,
    cancel: &'a str,
    also: &'a str,
    also_danger: bool,
}

impl<'a> Foot<'a> {
    /// `go` is the verb on the main button; empty for a dialog that only
    /// shows something.
    pub fn new(go: &'a str) -> Self {
        Self {
            go,
            icon: "",
            say: String::new(),
            bad: false,
            ready: true,
            busy: false,
            danger: false,
            cancel: "Cancel",
            also: "",
            also_danger: false,
        }
    }
    pub fn icon(mut self, icon: &'a str) -> Self {
        self.icon = icon;
        self
    }
    /// What will happen, or what is missing.
    pub fn say(mut self, say: impl Into<String>) -> Self {
        self.say = say.into();
        self
    }
    /// An error from the last try; replaces the sentence while it is set.
    pub fn error(mut self, error: impl Into<String>) -> Self {
        let e = error.into();
        if !e.is_empty() {
            self.say = e;
            self.bad = true;
        }
        self
    }
    /// Whether the main button can be used. Say why not in `say`.
    pub fn ready(mut self, ready: bool) -> Self {
        self.ready = ready;
        self
    }
    /// The action is running.
    pub fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
    pub fn cancel(mut self, text: &'a str) -> Self {
        self.cancel = text;
        self
    }
    pub fn also(mut self, text: &'a str) -> Self {
        self.also = text;
        self
    }
    /// A second action that rejects or ends something: red, and kept apart
    /// from the main one.
    pub fn also_danger(mut self, text: &'a str) -> Self {
        self.also = text;
        self.also_danger = true;
        self
    }

    fn ui(self, ui: &mut Ui) -> Act {
        let p = palette(ui.ctx());
        let mut act = Act::None;
        let top = ui.cursor().top();
        ui.painter()
            .hline(ui.max_rect().x_range(), top, Stroke::new(1.0, p.line));
        Frame::new()
            .inner_margin(Margin::symmetric(22, 14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let label = |t: &str| {
                    if self.icon.is_empty() {
                        t.to_string()
                    } else {
                        icons::label(self.icon, t)
                    }
                };
                let buttons = |ui: &mut Ui, act: &mut Act| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    if !self.go.is_empty() {
                        let ready = self.ready && !self.busy;
                        let b = big_button(&p, &label(self.go), Kind::of(self.danger, ready));
                        if ui.add_enabled(ready, b).clicked() {
                            *act = Act::Go;
                        }
                        if self.busy {
                            ui.add(egui::Spinner::new().size(16.0));
                        }
                    }
                    let also = |ui: &mut Ui, act: &mut Act, kind: Kind| {
                        if !self.also.is_empty()
                            && ui
                                .add_enabled(!self.busy, big_button(&p, self.also, kind))
                                .clicked()
                        {
                            *act = Act::Also;
                        }
                    };
                    if !self.also_danger {
                        also(ui, act, Kind::Ghost);
                    }
                    if !self.cancel.is_empty()
                        && ui.add(big_button(&p, self.cancel, Kind::Ghost)).clicked()
                    {
                        *act = Act::Close;
                    }
                    if self.also_danger {
                        also(ui, act, Kind::Danger);
                    }
                };
                let color = if self.bad { p.red } else { p.muted };
                let say = |ui: &mut Ui| -> Response {
                    ui.add(
                        egui::Label::new(RichText::new(&self.say).size(13.0).color(color)).wrap(),
                    )
                };
                // Too narrow for both, or an error worth its own lines.
                let stack = !self.say.is_empty() && (ui.available_width() < 440.0 || self.bad);
                if stack {
                    say(ui);
                    ui.add_space(12.0);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.set_height(36.0);
                    buttons(ui, &mut act);
                    if !stack && !self.say.is_empty() {
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| say(ui));
                    }
                });
            });
        act
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Primary,
    Danger,
    Ghost,
    Off,
}

impl Kind {
    fn of(danger: bool, ready: bool) -> Self {
        match (danger, ready) {
            (_, false) => Kind::Off,
            (true, true) => Kind::Danger,
            (false, true) => Kind::Primary,
        }
    }
}

fn big_button(p: &crate::theme::Palette, text: &str, kind: Kind) -> egui::Button<'static> {
    let (fill, fg, edge, w) = match kind {
        Kind::Primary => (p.gold, p.on_gold, p.gold, 600.0),
        Kind::Danger => (Color32::TRANSPARENT, p.red, p.red, 600.0),
        Kind::Ghost => (Color32::TRANSPARENT, p.text, p.line_strong(), 500.0),
        Kind::Off => (p.panel2, p.muted, p.line, 500.0),
    };
    let pad = "\u{2002}";
    egui::Button::new(weight(format!("{pad}{text}{pad}"), w).size(14.0).color(fg))
        .fill(fill)
        .stroke(Stroke::new(1.0, edge))
        .min_size(vec2(0.0, 36.0))
        .wrap_mode(egui::TextWrapMode::Extend)
}

/// The 36px buttons of a dialog's footer, for pages with a form on them.
pub fn go_button(ui: &mut Ui, text: &str, ready: bool) -> Response {
    let p = palette(ui.ctx());
    ui.add_enabled(ready, big_button(&p, text, Kind::of(false, ready)))
}

pub fn danger_button(ui: &mut Ui, text: &str, ready: bool) -> Response {
    let p = palette(ui.ctx());
    ui.add_enabled(ready, big_button(&p, text, Kind::of(true, ready)))
}

pub fn plain_button(ui: &mut Ui, text: &str, ready: bool) -> Response {
    let p = palette(ui.ctx());
    ui.add_enabled(ready, big_button(&p, text, Kind::Ghost))
}

/// "Delete this?" with a red action. `body` says what is lost and may add a
/// reason field.
pub fn confirm(
    ctx: &Context,
    id: impl std::hash::Hash + std::fmt::Debug,
    icon: &str,
    title: &str,
    verb: &str,
    body: impl FnOnce(&mut Ui),
) -> Act {
    Dialog::new(id, icon, title)
        .width(480.0)
        .danger()
        .show(ctx, |d| {
            d.body(|ui| {
                ui.spacing_mut().item_spacing.y = 12.0;
                body(ui)
            });
            d.foot(Foot::new(verb).danger())
        })
}

#[cfg(test)]
mod tests {
    use super::super::field::note_edit;
    use super::*;
    use egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect};

    fn frame(ctx: &Context, events: Vec<Event>, edit: bool) -> Act {
        let mut act = Act::None;
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 800.0))),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            act = Dialog::new("t", icons::PLUS, "Title").show(ui.ctx(), |d| {
                d.body(|ui| {
                    ui.label("body");
                    if edit {
                        note_edit(ui.ctx());
                    }
                });
                d.foot(Foot::new("Save").say("Saves it."))
            });
        });
        out.textures_delta.clear();
        act
    }

    fn click_outside(ctx: &Context) -> Act {
        let pos = Pos2::new(5.0, 5.0);
        let b = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(ctx, vec![Event::PointerMoved(pos)], false);
        frame(ctx, vec![b(true)], false);
        frame(ctx, vec![b(false)], false)
    }

    #[test]
    fn esc_closes() {
        let ctx = Context::default();
        assert_eq!(frame(&ctx, vec![], false), Act::None);
        let esc = Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        assert_eq!(frame(&ctx, vec![esc], false), Act::Close);
    }

    #[test]
    fn a_click_outside_closes_only_an_unedited_dialog() {
        let ctx = Context::default();
        frame(&ctx, vec![], false);
        assert_eq!(click_outside(&ctx), Act::Close);

        let ctx = Context::default();
        frame(&ctx, vec![], false);
        frame(&ctx, vec![], true);
        assert_eq!(click_outside(&ctx), Act::None);
    }
}
