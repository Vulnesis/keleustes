//! The form fields every screen uses: one square 36px frame, the label
//! above, the unit inside, and help written under the field. Build a
//! [`Field`] and finish it with the control you need:
//!
//! ```ignore
//! Field::new("Directory").mono().icon(icons::FOLDER).text(ui, &mut dir);
//! Field::new("Lease").number(ui, &mut lease, Num::whole(1, 1440).unit("minutes"));
//! ```
//!
//! A field never rewrites a value the person did not touch: a stored value
//! that is not among the choices is shown as it is and kept.

use super::{PILL, mono as mono_text};
use crate::icons;
use crate::theme::palette;
use egui::{
    Align, Align2, Color32, CursorIcon, FontId, Frame, Id, Key, Layout, Margin, Modifiers, Popup,
    PopupCloseBehavior, Rect, Response, RichText, Role, Sense, Stroke, StrokeKind, TextEdit, Ui,
    Vec2, WidgetInfo, pos2, vec2,
};
use std::ops::Deref;

/// The height of every single-line control.
pub const HEIGHT: f32 = 36.0;
/// Space between the fields of a form.
pub const GAP: f32 = 18.0;

/// Text at weight 500 (labels) to 600 (titles). `strong()` only changes the
/// colour in egui; Geist is a variable font, so weight is an axis.
pub fn weight(text: impl Into<String>, w: f32) -> RichText {
    RichText::new(text).variation("wght", w)
}

/// What a field did this frame. Derefs to the control's `Response`, whose
/// `changed()` is true when the value was edited.
pub struct Out {
    pub response: Response,
    /// Undo was clicked beside a "Changed" mark.
    pub undo: bool,
}

impl Deref for Out {
    type Target = Response;
    fn deref(&self) -> &Response {
        &self.response
    }
}

/// How much text an `area` may hold, in the unit the code behind it counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    Chars(usize),
    Bytes(usize),
}

impl Limit {
    pub fn used(self, text: &str) -> usize {
        match self {
            Limit::Chars(_) => text.chars().count(),
            Limit::Bytes(_) => text.len(),
        }
    }
    pub fn max(self) -> usize {
        match self {
            Limit::Chars(n) | Limit::Bytes(n) => n,
        }
    }
    pub fn over(self, text: &str) -> bool {
        self.used(text) > self.max()
    }
    fn say(self, text: &str) -> String {
        let unit = match self {
            Limit::Chars(_) => "",
            Limit::Bytes(_) => " bytes",
        };
        format!(
            "{} / {}{unit}",
            thousands(self.used(text) as f64),
            thousands(self.max() as f64)
        )
    }
}

/// The rules of a number box.
#[derive(Clone, Copy, Debug)]
pub struct Num<'a> {
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub whole: bool,
    /// Empty is a value ("inherit", "no limit").
    pub blank: bool,
    pub unit: &'a str,
}

impl<'a> Num<'a> {
    pub fn whole(min: i64, max: i64) -> Self {
        Self {
            min: min as f64,
            max: max as f64,
            step: 1.0,
            whole: true,
            blank: false,
            unit: "",
        }
    }
    pub fn decimal(min: f64, max: f64) -> Self {
        Self {
            min,
            max,
            step: 1.0,
            whole: false,
            blank: false,
            unit: "",
        }
    }
    pub fn unit(mut self, unit: &'a str) -> Self {
        self.unit = unit;
        self
    }
    pub fn step(mut self, step: f64) -> Self {
        self.step = step;
        self
    }
    pub fn blank(mut self) -> Self {
        self.blank = true;
        self
    }

    /// The number typed, `None` for an allowed blank, or what to say.
    pub fn read(&self, text: &str) -> Result<Option<f64>, String> {
        let t = text.trim();
        if t.is_empty() && self.blank {
            return Ok(None);
        }
        match t.parse::<f64>() {
            Ok(n)
                if n.is_finite()
                    && n >= self.min
                    && n <= self.max
                    && (!self.whole || n.fract() == 0.0) =>
            {
                Ok(Some(n))
            }
            _ => Err(self.rule()),
        }
    }

    pub fn ok(&self, text: &str) -> bool {
        self.read(text).is_ok()
    }

    fn rule(&self) -> String {
        let kind = if self.whole { "whole number" } else { "number" };
        if self.max >= i64::MAX as f64 || self.max == f64::MAX {
            format!("Use a {kind}, {} or more.", thousands(self.min))
        } else {
            format!(
                "Use a {kind} from {} to {}.",
                thousands(self.min),
                thousands(self.max)
            )
        }
    }

    /// `text` moved by `dir` steps and held inside the range.
    fn stepped(&self, text: &str, dir: f64) -> String {
        let t = text.trim();
        let n = match t.parse::<f64>() {
            Ok(n) if n.is_finite() => n + dir * self.step,
            // From blank, the first step lands on the lowest value.
            _ => self.min,
        };
        let n = n.clamp(self.min, self.max);
        // Binary fractions would show as 0.30000000000000004.
        let n = (n * 1e4).round() / 1e4;
        if self.whole {
            format!("{}", n.round() as i64)
        } else {
            format!("{n}")
        }
    }
}

/// 1440 as "1,440".
fn thousands(n: f64) -> String {
    let s = format!("{n}");
    let (sign, rest) = match s.strip_prefix('-') {
        Some(r) => ("-", r),
        None => ("", s.as_str()),
    };
    let (int, frac) = match rest.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (rest, None),
    };
    let mut out = String::from(sign);
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if let Some(f) = frac {
        out.push('.');
        out.push_str(f);
    }
    out
}

/// What separates the entries of a list typed or stored as one string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sep {
    Comma,
    /// For entries that hold commas themselves (`Sat,Sun 02:00-06:00`).
    Semicolon,
    /// Commas or spaces, for names that hold neither.
    Space,
}

impl Sep {
    fn is(self, c: char) -> bool {
        match self {
            Sep::Comma => c == ',' || c == '\n',
            Sep::Semicolon => c == ';' || c == '\n',
            Sep::Space => c == ',' || c.is_whitespace(),
        }
    }
    pub fn split(self, text: &str) -> Vec<String> {
        text.split(|c| self.is(c))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    }
    pub fn join(self, items: &[String]) -> String {
        items.join(match self {
            Sep::Comma | Sep::Space => ", ",
            Sep::Semicolon => "; ",
        })
    }
}

/// One form field. See the module docs.
#[derive(Clone, Debug, Default)]
pub struct Field<'a> {
    label: &'a str,
    salt: Option<Id>,
    optional: bool,
    help: String,
    error: String,
    mark: &'a str,
    changed: bool,
    disabled: Option<String>,
    hint: String,
    icon: &'a str,
    mono: bool,
    tip: &'a str,
    width: Option<f32>,
    fallback: String,
    limit: Option<Limit>,
    max_chars: Option<usize>,
    focus: bool,
    masked: bool,
    off: &'a [String],
    /// When it takes effect: "launch" or "after start", beside the label.
    tag: &'a str,
    /// The flag or command it becomes, at the right of the label.
    flag: &'a str,
}

impl<'a> Field<'a> {
    pub fn new(label: &'a str) -> Self {
        Self {
            label,
            ..Self::default()
        }
    }

    /// A box with no label above it: filter bars and table cells. `hint` is
    /// its placeholder and its spoken name.
    pub fn bare(hint: impl Into<String>) -> Self {
        Self {
            hint: hint.into(),
            ..Self::default()
        }
    }

    /// A search box with the magnifier inside.
    pub fn search(hint: impl Into<String>) -> Self {
        Self::bare(hint).icon(icons::MAGNIFYING_GLASS)
    }

    /// Sets the field apart from another with the same label in one `Ui`.
    pub fn salt(mut self, salt: impl std::hash::Hash + std::fmt::Debug) -> Self {
        self.salt = Some(Id::unique(("kit_salt", salt)));
        self
    }
    pub fn optional(mut self) -> Self {
        self.optional = true;
        self
    }
    /// The line under the field.
    pub fn help(mut self, help: impl Into<String>) -> Self {
        self.help = help.into();
        self
    }
    /// What is wrong, in words; empty when nothing is. Replaces the help.
    pub fn error(mut self, error: impl Into<String>) -> Self {
        self.error = error.into();
        self
    }
    /// A short note beside the label ("Needs a restart").
    pub fn mark(mut self, mark: &'a str) -> Self {
        self.mark = mark;
        self
    }
    /// When it takes effect, beside the label: "launch" (cyan) or "after
    /// start" (violet); the colour is never the only sign, the word is there.
    pub fn tag(mut self, tag: &'a str) -> Self {
        self.tag = tag;
        self
    }
    /// The flag or command it becomes, in mono at the right of the label.
    pub fn flag(mut self, flag: &'a str) -> Self {
        self.flag = flag;
        self
    }
    /// Shows "Changed" and Undo beside the label.
    pub fn changed(mut self, changed: bool) -> Self {
        self.changed = changed;
        self
    }
    /// Turns the control off and says why under it.
    pub fn disabled(mut self, why: impl Into<String>) -> Self {
        self.disabled = Some(why.into());
        self
    }
    pub fn disabled_if(self, off: bool, why: impl Into<String>) -> Self {
        if off { self.disabled(why) } else { self }
    }
    /// An example shown while the box is empty.
    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = hint.into();
        self
    }
    pub fn icon(mut self, icon: &'a str) -> Self {
        self.icon = icon;
        self
    }
    /// Paths, ids and globs.
    pub fn mono(mut self) -> Self {
        self.mono = true;
        self
    }
    /// Extra detail on hovering the label, for what is not needed to fill
    /// the field in (a setting's key).
    pub fn tip(mut self, tip: &'a str) -> Self {
        self.tip = tip;
        self
    }
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }
    /// What to show for a value that is not among the choices.
    pub fn fallback(mut self, text: impl Into<String>) -> Self {
        self.fallback = text.into();
        self
    }
    /// Choices of a `select` that cannot be taken now, listed greyed after
    /// the others. Each says why.
    pub fn off(mut self, off: &'a [String]) -> Self {
        self.off = off;
        self
    }
    /// Counts an `area`'s text against a real limit.
    pub fn limit(mut self, limit: Limit) -> Self {
        self.limit = Some(limit);
        self
    }
    /// Hides an `area`'s text (a multi-line secret). Put a Show link in its
    /// bar with `area_with`.
    pub fn masked(mut self, masked: bool) -> Self {
        self.masked = masked;
        self
    }
    /// Stops a one-line box taking more than this many characters.
    pub fn max_chars(mut self, max: usize) -> Self {
        self.max_chars = Some(max);
        self
    }
    /// Puts the cursor in the box this frame (a dialog's first frame).
    pub fn focus(mut self, on: bool) -> Self {
        self.focus = on;
        self
    }

    fn id(&self, ui: &Ui) -> Id {
        // Not an auto id: the "Changed" mark appearing above a box while
        // typing would give it a new one, and the box would lose focus.
        let salt = self.salt.unwrap_or(Id::NULL);
        ui.make_persistent_id(("kit_field", self.label, self.hint_key(), salt))
    }

    fn hint_key(&self) -> &str {
        if self.label.is_empty() {
            &self.hint
        } else {
            ""
        }
    }

    fn name(&self) -> String {
        if self.label.is_empty() {
            self.hint.clone()
        } else {
            self.label.to_string()
        }
    }

    /// Label, control, then help: what every kind shares.
    fn shell(self, ui: &mut Ui, control: impl FnOnce(&mut Ui, &Self, Id) -> Response) -> Out {
        let id = self.id(ui);
        let p = palette(ui.ctx());
        let width = self
            .width
            .unwrap_or(f32::INFINITY)
            .min(ui.available_width());
        // With no label the box is the whole field, and a row centres it.
        let h = if self.label.is_empty() { HEIGHT } else { 0.0 };
        ui.allocate_ui_with_layout(vec2(width, h), Layout::top_down(Align::Min), |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            let mut undo = false;
            let mut label_id = None;
            if !self.label.is_empty() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().interact_size.y = 18.0;
                    let l = ui.label(weight(self.label, 500.0).size(13.0).color(p.text));
                    label_id = Some(l.id);
                    if !self.tip.is_empty() {
                        l.on_hover_text(self.tip);
                    }
                    if self.optional {
                        ui.label(RichText::new("optional").size(13.0).color(p.muted));
                    }
                    for m in [self.mark, if self.changed { "Changed" } else { "" }] {
                        if !m.is_empty() {
                            ui.label(weight(m, 500.0).size(12.0).color(p.gold_text));
                        }
                    }
                    if !self.tag.is_empty() {
                        let c = if self.tag.starts_with("after") {
                            p.violet
                        } else {
                            p.cyan
                        };
                        ui.label(RichText::new(self.tag).monospace().size(11.0).color(c));
                    }
                    if self.changed {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            undo = super::link(ui, "Undo", p.text).clicked();
                        });
                    }
                    if !self.flag.is_empty() {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(self.flag)
                                        .monospace()
                                        .size(11.0)
                                        .color(p.muted),
                                )
                                .truncate(),
                            );
                        });
                    }
                });
            }
            let enabled = self.disabled.is_none();
            let mut response = ui
                .add_enabled_ui(enabled, |ui| control(ui, &self, id))
                .inner;
            if let Some(l) = label_id {
                response = response.labelled_by(l);
            }
            let (line, color) = if let Some(why) = &self.disabled {
                (why.as_str(), p.muted)
            } else if !self.error.is_empty() {
                (self.error.as_str(), p.red)
            } else {
                (self.help.as_str(), p.muted)
            };
            help_line(ui, line, color);
            if response.changed() || undo {
                note_edit(ui.ctx());
            }
            Out { response, undo }
        })
        .inner
    }

    /// One line of text.
    pub fn text(self, ui: &mut Ui, value: &mut String) -> Out {
        self.shell(ui, |ui, f, id| {
            let (rect, _) = open_box(ui);
            let r = line_edit(ui, f, id, rect, value, false);
            close_box(ui, rect, &r, !f.error.is_empty());
            r
        })
    }

    /// One line of text with a button inside its frame, usable while
    /// `ready`. The second value is true when the button was clicked.
    pub fn text_with(
        self,
        ui: &mut Ui,
        value: &mut String,
        button: &str,
        ready: bool,
    ) -> (Out, bool) {
        let mut clicked = false;
        let out = self.shell(ui, |ui, f, id| {
            let (rect, _) = open_box(ui);
            let (left, right) = cut_right(rect, 64.0);
            let r = line_edit(ui, f, id, left, value, false);
            ui.add_enabled_ui(ready, |ui| {
                clicked = inner_button(ui, id.with("button"), right, button, &f.name()).clicked();
            });
            close_box(ui, rect, &r, !f.error.is_empty());
            r
        });
        (out, clicked)
    }

    /// A value that is hidden until Show is clicked. egui keeps no undo
    /// history of it, and it is hidden again the next time it is opened.
    pub fn secret(mut self, ui: &mut Ui, value: &mut String) -> Out {
        self.mono = true;
        self.shell(ui, |ui, f, id| {
            let (rect, _) = open_box(ui);
            let key = id.with("shown");
            let pass = ui.ctx().cumulative_pass_nr();
            let mut shown = ui
                .data(|d| d.get_temp::<(bool, u64)>(key))
                .is_some_and(|(on, last)| on && pass <= last + 1);
            let (left, right) = cut_right(rect, 56.0);
            let r = line_edit(ui, f, id, left, value, !shown);
            if let Some(mut s) = egui::text_edit::TextEditState::load(ui.ctx(), id) {
                s.clear_undoer();
                s.store(ui.ctx(), id);
            }
            let word = if shown { "Hide" } else { "Show" };
            if inner_button(ui, id.with("show"), right, word, &f.name()).clicked() {
                shown = !shown;
            }
            ui.data_mut(|d| d.insert_temp(key, (shown, pass)));
            close_box(ui, rect, &r, !f.error.is_empty());
            r
        })
    }

    /// A number with its unit and - / + inside. The range is checked here
    /// and said in words; use [`Num::ok`] to hold a Save back.
    pub fn number(mut self, ui: &mut Ui, value: &mut String, num: Num<'_>) -> Out {
        self.mono = true;
        if self.error.is_empty()
            && let Err(e) = num.read(value)
        {
            self.error = e;
        }
        self.shell(ui, |ui, f, id| {
            let p = palette(ui.ctx());
            let (rect, _) = open_box(ui);
            let mut dir = 0.0;
            if ui.memory(|m| m.has_focus(id)) {
                ui.input_mut(|i| {
                    dir += i.count_and_consume_key(Modifiers::NONE, Key::ArrowUp) as f64;
                    dir -= i.count_and_consume_key(Modifiers::NONE, Key::ArrowDown) as f64;
                });
            }
            let (rest, more) = cut_right(rect, 34.0);
            let (mut rest, less) = cut_right(rest, 34.0);
            if !num.unit.is_empty() {
                let g = ui.painter().layout_no_wrap(
                    num.unit.to_string(),
                    FontId::proportional(13.0),
                    p.muted,
                );
                // A narrow column keeps room for the digits.
                let w = (g.size().x + 20.0).min((rest.width() - 56.0).max(0.0));
                let (a, unit) = cut_right(rest, w);
                ui.painter().with_clip_rect(unit).galley(
                    pos2(unit.left() + 10.0, unit.center().y - g.size().y / 2.0),
                    g,
                    p.muted,
                );
                rest = a;
            }
            let mut r = line_edit(ui, f, id, rest, value, false);
            let name = f.name();
            if inner_button(
                ui,
                id.with("less"),
                less,
                icons::MINUS,
                &format!("Less: {name}"),
            )
            .clicked()
            {
                dir -= 1.0;
            }
            if inner_button(
                ui,
                id.with("more"),
                more,
                icons::PLUS,
                &format!("More: {name}"),
            )
            .clicked()
            {
                dir += 1.0;
            }
            if dir != 0.0 {
                let next = num.stepped(value, dir);
                if next != *value {
                    *value = next;
                    r.mark_changed();
                }
            }
            close_box(ui, rect, &r, !f.error.is_empty());
            r
        })
    }

    /// [`Field::number`] over a stored number, where blank is `None`. What
    /// is typed is kept while it is not a number yet, and the stored value
    /// only follows an edit. A number outside the range is stored too, so a
    /// check behind the form sees what the person sees.
    pub fn opt_number<T>(self, ui: &mut Ui, value: &mut Option<T>, num: Num<'_>) -> Out
    where
        T: std::str::FromStr + ToString + PartialEq + Copy,
    {
        let key = self.id(ui).with("typed");
        // `None` while the text is not a value this can hold.
        let read = |t: &str| -> Option<Option<T>> {
            match t.trim() {
                "" => num.blank.then_some(None),
                // "nan" and "inf" are numbers to Rust only.
                t if t.parse::<f64>().is_ok_and(f64::is_finite) => t.parse().ok().map(Some),
                _ => None,
            }
        };
        let mut text = ui
            .data(|d| d.get_temp::<String>(key))
            .filter(|t| read(t).is_none_or(|v| v == *value))
            .unwrap_or_else(|| value.map(|v| v.to_string()).unwrap_or_default());
        let mut out = self.number(ui, &mut text, num);
        if out.changed() {
            match read(&text) {
                Some(v) if v != *value => *value = v,
                _ => out.response.flags.remove(egui::response::Flags::CHANGED),
            }
        }
        ui.data_mut(|d| d.insert_temp(key, text));
        out
    }

    /// One of many, or of names that change.
    pub fn select<T, V, L>(self, ui: &mut Ui, value: &mut T, options: &[(V, L)]) -> Out
    where
        T: PartialEq<V>,
        V: Clone + Into<T>,
        L: AsRef<str>,
    {
        self.shell(ui, |ui, f, id| {
            let (rect, _) = open_box(ui);
            let r = select_in(ui, f, id, rect, value, options, 12.0);
            close_box(ui, rect, &r, !f.error.is_empty());
            r
        })
    }

    /// A dropdown for a filter bar: "State: Live", gold while it filters.
    /// `all` is the value that filters nothing.
    pub fn filter<T, V, L>(self, ui: &mut Ui, value: &mut T, all: &V, options: &[(V, L)]) -> Out
    where
        T: PartialEq<V>,
        V: Clone + Into<T>,
        L: AsRef<str>,
    {
        let p = palette(ui.ctx());
        let id = self.id(ui);
        let on = *value != *all;
        let font = FontId::proportional(13.5);
        let label = ui
            .painter()
            .layout_no_wrap(self.label.to_string(), font.clone(), p.muted);
        let shown = shown_label(&self, value, options);
        let w = ui
            .painter()
            .layout_no_wrap(shown, font, p.text)
            .size()
            .x
            .min(220.0);
        let lw = label.size().x + 11.0;
        let (rect, _) = ui.allocate_exact_size(vec2(lw + w + 40.0, HEIGHT), Sense::hover());
        ui.painter()
            .rect_filled(rect, 0.0, if on { p.gold_wash } else { p.bg });
        ui.painter().galley(
            pos2(rect.left() + 11.0, rect.center().y - label.size().y / 2.0),
            label,
            p.muted,
        );
        let inner = Rect::from_min_max(pos2(rect.left() + lw, rect.top()), rect.max);
        let r = select_in(ui, &self, id, inner, value, options, 7.0);
        let edge = if r.has_focus() {
            Stroke::new(2.0, p.gold_text)
        } else if on {
            Stroke::new(1.0, p.gold_text)
        } else if r.hovered() {
            Stroke::new(1.0, p.gold_edge)
        } else {
            Stroke::new(1.0, p.line_strong())
        };
        ui.painter()
            .rect_stroke(rect, 0.0, edge, StrokeKind::Inside);
        Out {
            response: r,
            undo: false,
        }
    }

    /// Free text with a list of likely values.
    pub fn suggest<S: AsRef<str>>(self, ui: &mut Ui, value: &mut String, options: &[S]) -> Out {
        self.shell(ui, |ui, f, id| {
            let (rect, _) = open_box(ui);
            if options.is_empty() {
                let r = line_edit(ui, f, id, rect, value, false);
                close_box(ui, rect, &r, !f.error.is_empty());
                return r;
            }
            let (left, right) = cut_right(rect, 34.0);
            let mut r = line_edit(ui, f, id, left, value, false);
            let name = format!("Choices: {}", f.name());
            let b = inner_button(ui, id.with("open"), right, icons::CARET_DOWN, &name);
            let typed = value.trim().to_lowercase();
            let exact = options.iter().any(|o| o.as_ref() == value.as_str());
            let mut shown: Vec<&str> = options
                .iter()
                .map(AsRef::as_ref)
                .filter(|o| exact || o.to_lowercase().contains(&typed))
                .collect();
            if shown.is_empty() {
                shown = options.iter().map(AsRef::as_ref).collect();
            }
            menu(ui, &b, rect, id.with("menu"), |ui, _| {
                for o in shown {
                    if menu_item(ui, o, o == value.as_str(), f.mono).clicked() {
                        *value = o.to_string();
                        r.mark_changed();
                        ui.close();
                    }
                }
            });
            close_box(ui, rect, &r, !f.error.is_empty());
            r
        })
    }

    /// Up to about four short choices, all in view.
    pub fn segments<T, V, L>(self, ui: &mut Ui, value: &mut T, options: &[(V, L)]) -> Out
    where
        T: PartialEq<V>,
        V: Clone + Into<T>,
        L: AsRef<str>,
    {
        self.shell(ui, |ui, f, id| {
            let p = palette(ui.ctx());
            let known = options.iter().any(|(v, _)| *value == *v);
            // A stored value with no segment of its own keeps its place.
            let extra = (!known && !f.fallback.is_empty()).then_some(f.fallback.as_str());
            let labels: Vec<&str> = options
                .iter()
                .map(|(_, l)| l.as_ref())
                .chain(extra)
                .collect();
            let on = |i: usize| match options.get(i) {
                Some((v, _)) => *value == *v,
                None => true,
            };
            let galleys: Vec<_> = labels
                .iter()
                .enumerate()
                .map(|(i, l)| {
                    let (w, c) = if on(i) {
                        (600.0, p.gold_text)
                    } else {
                        (500.0, p.muted)
                    };
                    egui::WidgetText::from(weight(*l, w).size(13.5).color(c)).into_galley(
                        ui,
                        Some(egui::TextWrapMode::Extend),
                        f32::INFINITY,
                        egui::TextStyle::Body,
                    )
                })
                .collect();
            let widths: Vec<f32> = galleys.iter().map(|g| g.size().x + 28.0).collect();
            let (cells, size) = flow(&widths, HEIGHT, 0.0, ui.available_width());
            let (area, mut all) = ui.allocate_exact_size(size, Sense::hover());
            let mut picked = None;
            for (i, (cell, g)) in cells.iter().zip(galleys).enumerate() {
                let rect = cell.translate(area.min.to_vec2());
                let r = ui
                    .interact(rect, id.with(i), Sense::click())
                    .on_hover_cursor(CursorIcon::PointingHand);
                let sel = on(i);
                r.widget_info(|| {
                    WidgetInfo::selected(Role::RadioButton, ui.is_enabled(), sel, labels[i])
                });
                let fill = if sel {
                    p.gold_wash
                } else if r.hovered() {
                    p.panel2
                } else {
                    p.bg
                };
                ui.painter().rect_filled(rect, 0.0, p.bg);
                ui.painter().rect_filled(rect, 0.0, fill);
                if cell.left() > 0.0 {
                    ui.painter()
                        .vline(rect.left(), rect.y_range(), Stroke::new(1.0, p.line));
                }
                let at = rect.center() - g.size() / 2.0;
                ui.painter().galley(at, g, p.text);
                if r.has_focus() {
                    focus_ring(ui, rect.shrink(1.0));
                }
                if r.clicked() && i < options.len() && !sel {
                    picked = Some(i);
                }
            }
            for row in rows(&cells) {
                ui.painter().rect_stroke(
                    row.translate(area.min.to_vec2()),
                    0.0,
                    Stroke::new(1.0, p.line_strong()),
                    StrokeKind::Inside,
                );
            }
            if let Some(i) = picked {
                *value = options[i].0.clone().into();
                all.mark_changed();
            }
            all
        })
    }

    /// Default / On / Off, for a setting that can be inherited.
    pub fn tri(self, ui: &mut Ui, value: &mut Option<bool>) -> Out {
        self.segments(
            ui,
            value,
            &[(None, "Default"), (Some(true), "On"), (Some(false), "Off")],
        )
    }

    /// Any number of a short fixed set. Stored values outside the set show
    /// as chosen, so they can be dropped but are not lost.
    pub fn choices<L: AsRef<str>>(
        self,
        ui: &mut Ui,
        values: &mut Vec<String>,
        options: &[(&str, L)],
    ) -> Out {
        self.shell(ui, |ui, _, id| {
            let p = palette(ui.ctx());
            let mut all: Vec<(String, String)> = options
                .iter()
                .map(|(v, l)| (v.to_string(), l.as_ref().to_string()))
                .collect();
            for v in values.iter() {
                if !all.iter().any(|(k, _)| k == v) {
                    all.push((v.clone(), v.clone()));
                }
            }
            let galleys: Vec<_> = all
                .iter()
                .map(|(v, l)| {
                    let on = values.contains(v);
                    // The tick says it without colour.
                    let text = if on {
                        icons::label(icons::CHECK, l)
                    } else {
                        l.clone()
                    };
                    let (w, c) = if on {
                        (500.0, p.gold_text)
                    } else {
                        (400.0, p.text)
                    };
                    egui::WidgetText::from(weight(text, w).size(13.0).color(c)).into_galley(
                        ui,
                        Some(egui::TextWrapMode::Extend),
                        f32::INFINITY,
                        egui::TextStyle::Body,
                    )
                })
                .collect();
            let widths: Vec<f32> = galleys.iter().map(|g| g.size().x + 26.0).collect();
            let (cells, size) = flow(&widths, 28.0, 8.0, ui.available_width());
            let (area, mut resp) = ui.allocate_exact_size(size, Sense::hover());
            for ((cell, g), (v, l)) in cells.iter().zip(galleys).zip(&all) {
                let rect = cell.translate(area.min.to_vec2());
                let on = values.contains(v);
                let r = ui
                    .interact(rect, id.with(v), Sense::click())
                    .on_hover_cursor(CursorIcon::PointingHand);
                r.widget_info(|| WidgetInfo::selected(Role::CheckBox, ui.is_enabled(), on, l));
                let edge = if on {
                    p.gold_text
                } else if r.hovered() {
                    p.gold_edge
                } else {
                    p.line_strong()
                };
                let fill = if on {
                    p.gold_wash
                } else {
                    Color32::TRANSPARENT
                };
                ui.painter()
                    .rect(rect, PILL, fill, Stroke::new(1.0, edge), StrokeKind::Inside);
                let at = rect.center() - g.size() / 2.0;
                ui.painter().galley(at, g, p.text);
                if r.has_focus() {
                    ui.painter().rect_stroke(
                        rect,
                        PILL,
                        Stroke::new(2.0, p.gold_text),
                        StrokeKind::Outside,
                    );
                }
                if r.clicked() {
                    if on {
                        values.retain(|x| x != v);
                    } else {
                        values.push(v.clone());
                    }
                    resp.mark_changed();
                }
            }
            resp
        })
    }

    /// A list typed one entry at a time. Enter or the separator adds, a
    /// pasted list is split, and leaving the box adds what is typed.
    pub fn tags(mut self, ui: &mut Ui, values: &mut Vec<String>, sep: Sep) -> Out {
        if self.hint.is_empty() {
            self.hint = "Type and press Enter".into();
        }
        self.mono = true;
        self.shell(ui, |ui, f, id| tags_in(ui, f, id, values, sep))
    }

    /// [`Field::tags`] over a list stored as one string. The string is
    /// rewritten only when the list is edited.
    pub fn tags_str(self, ui: &mut Ui, value: &mut String, sep: Sep) -> Out {
        let mut items = sep.split(value);
        let out = self.tags(ui, &mut items, sep);
        if out.changed() {
            *value = sep.join(&items);
        }
        out
    }

    /// A setting that is on or off. The label and help sit on the left and
    /// the whole row can be clicked.
    pub fn switch(self, ui: &mut Ui, on: &mut bool) -> Out {
        let id = self.id(ui);
        let p = palette(ui.ctx());
        let width = self
            .width
            .unwrap_or(f32::INFINITY)
            .min(ui.available_width());
        let enabled = self.disabled.is_none();
        let mut undo = false;
        let row =
            ui.allocate_ui_with_layout(vec2(width, 20.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(width);
                ui.set_min_height(20.0);
                ui.spacing_mut().item_spacing = vec2(8.0, 3.0);
                ui.scope(|ui| {
                    ui.set_max_width((width - 52.0).max(40.0));
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().interact_size.y = 18.0;
                        let c = if enabled { p.text } else { p.muted };
                        ui.add(
                            egui::Label::new(weight(self.label, 500.0).size(14.0).color(c))
                                .selectable(false),
                        );
                        for m in [self.mark, if self.changed { "Changed" } else { "" }] {
                            if !m.is_empty() {
                                ui.label(weight(m, 500.0).size(12.0).color(p.gold_text));
                            }
                        }
                    });
                    let line = self
                        .disabled
                        .as_deref()
                        .unwrap_or(if self.error.is_empty() {
                            &self.help
                        } else {
                            &self.error
                        });
                    let c = if self.error.is_empty() {
                        p.muted
                    } else {
                        p.red
                    };
                    help_line(ui, line, c);
                });
            });
        let rect = row.response.rect;
        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let mut r = ui.interact(rect, id, sense);
        if enabled {
            r = r.on_hover_cursor(CursorIcon::PointingHand);
        }
        if self.changed {
            // After the row, so Undo wins the click.
            let at = Rect::from_min_size(
                pos2(rect.right() - 92.0, rect.top()),
                vec2(44.0, HEIGHT / 2.0),
            );
            undo = ui
                .scope_builder(egui::UiBuilder::new().max_rect(at), |ui| {
                    super::link(ui, "Undo", p.text).clicked()
                })
                .inner;
        }
        if r.clicked() {
            *on = !*on;
            r.mark_changed();
        }
        let name = self.name();
        r.widget_info(|| WidgetInfo::selected(Role::Switch, enabled, *on, &name));
        let track =
            Rect::from_center_size(pos2(rect.right() - 18.0, rect.center().y), vec2(36.0, 20.0));
        paint_switch(ui, track, *on, enabled, r.hovered(), r.has_focus());
        if r.changed() || undo {
            note_edit(ui.ctx());
        }
        Out { response: r, undo }
    }

    /// Confirms something, or picks a row. Settings use `switch`.
    pub fn check(self, ui: &mut Ui, on: &mut bool) -> Out {
        let id = self.id(ui);
        let p = palette(ui.ctx());
        let enabled = self.disabled.is_none();
        let wrap = (ui.available_width() - 28.0).max(40.0);
        let color = if enabled { p.text } else { p.muted };
        let g = egui::WidgetText::from(RichText::new(self.label).size(14.0).color(color))
            .into_galley(
                ui,
                Some(egui::TextWrapMode::Wrap),
                wrap,
                egui::TextStyle::Body,
            );
        let text_w = if self.label.is_empty() {
            0.0
        } else {
            g.size().x + 10.0
        };
        let sense = if enabled {
            Sense::hover()
        } else {
            Sense::empty()
        };
        let (rect, _) = ui.allocate_exact_size(vec2(18.0 + text_w, g.size().y.max(20.0)), sense);
        let mut r = ui.interact(
            rect,
            id,
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        if r.clicked() {
            *on = !*on;
            r.mark_changed();
        }
        let name = self.name();
        r.widget_info(|| WidgetInfo::selected(Role::CheckBox, enabled, *on, &name));
        let b = Rect::from_min_size(rect.min + vec2(0.0, 1.0), vec2(18.0, 18.0));
        let (fill, edge) = if *on && enabled {
            (p.gold, p.gold)
        } else if r.hovered() && enabled {
            (p.bg, p.gold_edge)
        } else {
            (p.bg, if enabled { p.line_strong() } else { p.line })
        };
        ui.painter()
            .rect(b, 0.0, fill, Stroke::new(1.0, edge), StrokeKind::Inside);
        if *on {
            ui.painter().text(
                b.center(),
                Align2::CENTER_CENTER,
                icons::CHECK,
                FontId::proportional(13.0),
                if enabled { p.on_gold } else { p.muted },
            );
        }
        if r.has_focus() {
            ui.painter()
                .rect_stroke(b, 0.0, Stroke::new(2.0, p.gold_text), StrokeKind::Outside);
        }
        ui.painter()
            .galley(pos2(b.right() + 10.0, rect.top()), g, color);
        let line = self.disabled.as_deref().unwrap_or(&self.help);
        if !line.is_empty() {
            help_line(ui, line, p.muted);
        }
        if r.changed() {
            note_edit(ui.ctx());
        }
        Out {
            response: r,
            undo: false,
        }
    }

    /// Long text, at least `rows` high.
    pub fn area(self, ui: &mut Ui, value: &mut String, rows: usize) -> Out {
        self.area_with(ui, value, rows, |_, _| {})
    }

    /// [`Field::area`] with buttons on the bar inside its frame. The bar
    /// gets the text, so a button can insert into it.
    pub fn area_with(
        mut self,
        ui: &mut Ui,
        value: &mut String,
        rows: usize,
        bar: impl FnOnce(&mut Ui, &mut String),
    ) -> Out {
        if let Some(l) = self.limit
            && self.error.is_empty()
            && l.over(value)
        {
            self.error = format!(
                "Too long by {}.",
                thousands((l.used(value) - l.max()) as f64)
            );
        }
        self.shell(ui, |ui, f, id| {
            let p = palette(ui.ctx());
            let size = if f.mono { 13.0 } else { 14.0 };
            let font = if f.mono {
                FontId::monospace(size)
            } else {
                FontId::proportional(size)
            };
            let row_h = ui.fonts_mut(|x| x.row_height(&font));
            let before = value.clone();
            let frame = Frame::new().fill(p.bg).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 0.0;
                let tall = row_h * (rows * 2).max(12) as f32;
                let r = egui::ScrollArea::vertical()
                    .id_salt(id.with("scroll"))
                    .max_height(tall)
                    // A grid cell offers no height; without this the box
                    // would shrink to egui's 64px there.
                    .min_scrolled_height(tall)
                    .show(ui, |ui| {
                        let hint = RichText::new(f.hint.as_str()).font(font.clone());
                        TextEdit::multiline(value)
                            .id(id)
                            .font(font.clone())
                            .hint_text(hint)
                            .password(f.masked)
                            .frame(Frame::new().inner_margin(Margin::symmetric(14, 12)))
                            .desired_width(f32::INFINITY)
                            .desired_rows(rows)
                            .show(ui)
                            .response
                            .response
                    })
                    .inner;
                Frame::new()
                    .inner_margin(Margin {
                        left: 14,
                        right: 14,
                        top: 4,
                        bottom: 8,
                    })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            bar(ui, value);
                            if let Some(l) = f.limit {
                                let c = if l.over(value) { p.red } else { p.muted };
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(RichText::new(l.say(value)).size(12.5).color(c));
                                });
                            }
                        });
                    });
                r
            });
            let mut r = frame.inner;
            if f.focus {
                r.request_focus();
            }
            if *value != before {
                r.mark_changed();
            }
            close_box(ui, frame.response.rect, &r, !f.error.is_empty());
            r
        })
    }

    /// Text typed here, or a file that holds it: Text / File segments under
    /// the label, then long text or a path. `file_hint` is the path's
    /// example. The label, tag, flag and help belong to the field.
    pub fn text_or_file(
        self,
        ui: &mut Ui,
        file: &mut bool,
        value: &mut String,
        rows: usize,
        file_hint: &str,
    ) -> Out {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            let label = self.label;
            let source = Field {
                help: String::new(),
                error: String::new(),
                width: Some(180.0),
                ..self.clone()
            };
            let from = source.segments(ui, file, &[(false, "Text"), (true, "File")]);
            let body = Field {
                label: "",
                tag: "",
                flag: "",
                optional: false,
                changed: false,
                mark: "",
                salt: Some(Id::unique(("kit_text_or_file", label, *file))),
                ..self
            };
            let out = if *file {
                Field {
                    hint: file_hint.to_string(),
                    mono: true,
                    ..body
                }
                .text(ui, value)
            } else {
                body.area(ui, value, rows)
            };
            Out {
                response: from.response.union(out.response),
                undo: out.undo,
            }
        })
        .inner
    }

    /// A value nobody can edit here: plain text, no frame.
    pub fn read_only(self, ui: &mut Ui, value: &str) -> Out {
        self.shell(ui, |ui, f, _| {
            let p = palette(ui.ctx());
            let text = if f.mono {
                mono_text(value, 13.0, p.text)
            } else {
                RichText::new(value).size(14.0).color(p.text)
            };
            ui.add_space(2.0);
            ui.add(egui::Label::new(text).wrap().selectable(true))
        })
    }
}

/// A row of fields that share the width and stack when it is narrow.
pub fn row(ui: &mut Ui, min_w: f32, n: usize, mut cell: impl FnMut(&mut Ui, usize)) {
    ui.scope(|ui| {
        // Grid adds the item spacing to its gap between rows.
        ui.spacing_mut().item_spacing.y = GAP - 16.0;
        super::Grid::new(min_w)
            .gap(16.0)
            .show(ui, n, |ui, i, _| cell(ui, i));
    });
}

/// Something `size` large in a [`bar`], level with the fields beside it.
pub fn level<R>(ui: &mut Ui, size: Vec2, add: impl FnOnce(&mut Ui) -> R) -> R {
    let cell = vec2(size.x, HEIGHT);
    ui.allocate_ui_with_layout(cell, Layout::top_down(Align::Min), |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.add_space((HEIGHT - size.y) / 2.0);
        add(ui)
    })
    .inner
}

/// A line of buttons and chips with fields among them, all on one centre
/// line. A field with a label above it goes in [`in_bar`].
pub fn bar<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    // A row keeps the height it starts with, so it starts as high as a field.
    let high = std::mem::replace(&mut ui.spacing_mut().interact_size.y, HEIGHT);
    let r = ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().interact_size.y = high;
        add(ui)
    });
    ui.spacing_mut().interact_size.y = high;
    r.inner
}

/// A field without a label or help, `width` wide, inside a [`bar`].
pub fn in_bar<R>(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.allocate_ui_with_layout(vec2(width, HEIGHT), Layout::top_down(Align::Min), add)
        .inner
}

/// Options most people leave alone, behind a line that opens them. `open` is
/// how it starts: open it when something inside is already set.
pub fn disclosure(
    ui: &mut Ui,
    salt: impl std::hash::Hash + std::fmt::Debug,
    (more, fewer): (&str, &str),
    open: bool,
    add: impl FnOnce(&mut Ui),
) {
    let p = palette(ui.ctx());
    let id = ui.make_persistent_id(("kit_disclosure", salt));
    // Kept from the first frame, so clearing the last value inside does not
    // close it under the cursor.
    let mut on = ui.data_mut(|d| *d.get_temp_mut_or_insert_with(id, || open));
    let (icon, word) = if on {
        (icons::CARET_DOWN, fewer)
    } else {
        (icons::CARET_RIGHT, more)
    };
    if super::link(ui, &icons::label(icon, word), p.text).clicked() {
        on = !on;
        ui.data_mut(|d| d.insert_temp(id, on));
    }
    if on {
        add(ui);
    }
}

/// Facts above a form: the name on the left, the value on the right and a
/// line under each. `true` marks a mono value.
pub fn facts(ui: &mut Ui, rows: &[(&str, &str, bool)]) {
    let p = palette(ui.ctx());
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for (name, value, mono) in rows {
            let value = if *mono {
                mono_text(value, 13.0, p.text)
            } else {
                RichText::new(*value).size(13.5).color(p.text)
            };
            ui.add_space(8.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                ui.label(RichText::new(*name).size(13.5).color(p.muted));
                ui.with_layout(Layout::top_down(Align::Max), |ui| {
                    ui.add(egui::Label::new(value).wrap().selectable(true));
                });
            });
            ui.add_space(8.0);
            super::hline_full(ui, p.line);
        }
    });
}

/// The small muted line under a field.
pub fn help_line(ui: &mut Ui, text: &str, color: Color32) {
    if !text.is_empty() {
        ui.add(egui::Label::new(RichText::new(text).size(12.5).color(color)).wrap());
    }
}

// ---- edits, for dialogs ------------------------------------------------------

fn edits_id() -> Id {
    Id::unique("kit_field_edits")
}

/// Drops what egui keeps about the box `id` (its `Response` has it): the
/// undo history, which holds earlier text, and whether a secret is shown.
/// Call it when a secret is saved or its dialog closes.
pub fn forget(ctx: &egui::Context, id: Id) {
    ctx.data_mut(|d| {
        d.remove::<egui::text_edit::TextEditState>(id);
        d.remove::<bool>(id.with("shown"));
        d.remove::<(bool, u64)>(id.with("shown"));
    });
}

/// Counts an edit, so a dialog knows a click outside would lose something.
pub fn note_edit(ctx: &egui::Context) {
    ctx.data_mut(|d| *d.get_temp_mut_or_default::<u64>(edits_id()) += 1);
}

pub(super) fn edits(ctx: &egui::Context) -> u64 {
    ctx.data(|d| d.get_temp(edits_id())).unwrap_or(0)
}

// ---- parts -------------------------------------------------------------------

fn open_box(ui: &mut Ui) -> (Rect, Response) {
    let p = palette(ui.ctx());
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, p.bg);
    (rect, r)
}

/// The outline goes on last, over the parts inside.
fn close_box(ui: &Ui, rect: Rect, r: &Response, bad: bool) {
    let p = palette(ui.ctx());
    let hover = ui.is_enabled() && ui.rect_contains_pointer(rect);
    let edge = if r.has_focus() {
        Stroke::new(2.0, if bad { p.red } else { p.gold_text })
    } else if bad {
        Stroke::new(1.0, p.red)
    } else if !ui.is_enabled() {
        Stroke::new(1.0, p.line)
    } else if hover {
        Stroke::new(1.0, p.gold_edge)
    } else {
        Stroke::new(1.0, p.line_strong())
    };
    ui.painter()
        .rect_stroke(rect, 0.0, edge, StrokeKind::Inside);
}

fn focus_ring(ui: &Ui, rect: Rect) {
    let p = palette(ui.ctx());
    ui.painter()
        .rect_stroke(rect, 0.0, Stroke::new(2.0, p.gold_text), StrokeKind::Inside);
}

fn cut_right(rect: Rect, w: f32) -> (Rect, Rect) {
    let x = (rect.right() - w).max(rect.left());
    (
        Rect::from_min_max(rect.min, pos2(x, rect.bottom())),
        Rect::from_min_max(pos2(x, rect.top()), rect.max),
    )
}

fn line_edit(
    ui: &mut Ui,
    f: &Field<'_>,
    id: Id,
    mut rect: Rect,
    value: &mut String,
    hide: bool,
) -> Response {
    let p = palette(ui.ctx());
    if !f.icon.is_empty() {
        ui.painter().text(
            pos2(rect.left() + 11.0, rect.center().y),
            Align2::LEFT_CENTER,
            f.icon,
            FontId::proportional(16.0),
            p.muted,
        );
        rect.min.x += 24.0;
    }
    let font = if f.mono {
        FontId::monospace(13.0)
    } else {
        FontId::proportional(14.0)
    };
    let hint = RichText::new(f.hint.as_str()).font(font.clone());
    let r = ui.put(
        rect,
        TextEdit::singleline(value)
            .id(id)
            .font(font)
            .hint_text(hint)
            .password(hide)
            .char_limit(f.max_chars.unwrap_or(usize::MAX))
            .frame(Frame::new().inner_margin(Margin::symmetric(12, 0)))
            .align(Align2::LEFT_CENTER)
            .min_size(rect.size())
            .desired_width(rect.width()),
    );
    if f.focus {
        r.request_focus();
    }
    r
}

/// A borderless button inside a field's frame.
fn inner_button(ui: &Ui, id: Id, rect: Rect, text: &str, name: &str) -> Response {
    let p = palette(ui.ctx());
    let r = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    let name = if text.chars().next().is_some_and(|c| c.is_ascii()) {
        format!("{text}: {name}")
    } else {
        name.to_string()
    };
    r.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), &name));
    let c = if r.hovered() && ui.is_enabled() {
        ui.painter().rect_filled(rect, 0.0, p.panel2);
        p.text
    } else {
        p.muted
    };
    ui.painter()
        .vline(rect.left(), rect.y_range(), Stroke::new(1.0, p.line));
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(13.0),
        c,
    );
    if r.has_focus() {
        focus_ring(ui, rect.shrink(1.0));
    }
    r
}

fn shown_label<T, V, L>(f: &Field<'_>, value: &T, options: &[(V, L)]) -> String
where
    T: PartialEq<V>,
    L: AsRef<str>,
{
    options
        .iter()
        .find(|(v, _)| *value == *v)
        .map(|(_, l)| l.as_ref().to_string())
        .unwrap_or_else(|| f.fallback.clone())
}

fn select_in<T, V, L>(
    ui: &mut Ui,
    f: &Field<'_>,
    id: Id,
    rect: Rect,
    value: &mut T,
    options: &[(V, L)],
    pad: f32,
) -> Response
where
    T: PartialEq<V>,
    V: Clone + Into<T>,
    L: AsRef<str>,
{
    let p = palette(ui.ctx());
    let mut r = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    let shown = shown_label(f, value, options);
    let (name, said) = (f.name(), shown.clone());
    r.widget_info(|| {
        let mut i = WidgetInfo::labeled(Role::ComboBox, ui.is_enabled(), &name);
        i.current_text_value = Some(said.clone());
        i
    });
    let empty = shown.is_empty();
    let text = if empty { f.hint.clone() } else { shown };
    let c = if empty || !ui.is_enabled() {
        p.muted
    } else {
        p.text
    };
    let size = if pad < 12.0 { 13.5 } else { 14.0 };
    let font = if f.mono {
        FontId::monospace(13.0)
    } else {
        FontId::proportional(size)
    };
    let g = egui::WidgetText::from(RichText::new(text).font(font).color(c)).into_galley(
        ui,
        Some(egui::TextWrapMode::Truncate),
        (rect.width() - pad - 30.0).max(8.0),
        egui::TextStyle::Body,
    );
    ui.painter().galley(
        pos2(rect.left() + pad, rect.center().y - g.size().y / 2.0),
        g,
        c,
    );
    ui.painter().text(
        pos2(rect.right() - 16.0, rect.center().y),
        Align2::CENTER_CENTER,
        icons::CARET_DOWN,
        FontId::proportional(12.0),
        p.muted,
    );
    let mut picked = None;
    menu(ui, &r, rect, id.with("menu"), |ui, opened| {
        for (i, (v, l)) in options.iter().enumerate() {
            let on = *value == *v;
            let item = menu_item(ui, l.as_ref(), on, f.mono);
            if opened && on {
                item.request_focus();
                item.scroll_to_me(Some(Align::Center));
            }
            if item.clicked() {
                picked = Some(i);
                ui.close();
            }
        }
        for o in f.off {
            let font = FontId::proportional(13.5);
            let g = ui.painter().layout_no_wrap(o.clone(), font, p.muted);
            let w = ui.available_width().max(g.size().x + 20.0);
            let (rect, r) = ui.allocate_exact_size(vec2(w, 32.0), Sense::hover());
            r.widget_info(|| WidgetInfo::selected(Role::ListBoxOption, false, false, o));
            let at = pos2(rect.left() + 10.0, rect.center().y - g.size().y / 2.0);
            ui.painter().galley(at, g, p.muted);
        }
        if options.is_empty() && f.off.is_empty() {
            ui.label(RichText::new("Nothing to choose").size(13.0).color(p.muted));
        }
    });
    if let Some(i) = picked {
        r.request_focus();
        if *value != options[i].0 {
            *value = options[i].0.clone().into();
            r.mark_changed();
            // `filter` has no shell to do it.
            note_edit(ui.ctx());
        }
    }
    r
}

/// The list under a select or suggest box. `add` learns whether it opened
/// this frame.
fn menu(ui: &Ui, button: &Response, under: Rect, id: Id, add: impl FnOnce(&mut Ui, bool)) {
    let p = palette(ui.ctx());
    let opened = button.clicked() && !Popup::is_id_open(ui.ctx(), id);
    Popup::from_toggle_button_response(button)
        .id(id)
        .anchor(under)
        .gap(4.0)
        .width(under.width().max(160.0))
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .frame(
            Frame::popup(ui.style())
                .fill(p.panel)
                .stroke(Stroke::new(1.0, p.line_strong()))
                .inner_margin(4),
        )
        .show(|ui| {
            ui.set_min_width(under.width().max(160.0) - 10.0);
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical()
                .max_height(300.0)
                .show(ui, |ui| add(ui, opened));
        });
}

fn menu_item(ui: &mut Ui, text: &str, on: bool, mono: bool) -> Response {
    let p = palette(ui.ctx());
    let font = if mono {
        FontId::monospace(13.0)
    } else {
        FontId::proportional(13.5)
    };
    let g = ui.painter().layout_no_wrap(text.to_string(), font, p.text);
    let w = ui.available_width().max(g.size().x + 44.0);
    let (rect, r) = ui.allocate_exact_size(vec2(w, 32.0), Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::ListBoxOption, true, on, text));
    if r.hovered() || r.has_focus() {
        ui.painter().rect_filled(rect, 0.0, p.gold_wash);
    }
    ui.painter().galley(
        pos2(rect.left() + 10.0, rect.center().y - g.size().y / 2.0),
        g,
        p.text,
    );
    if on {
        ui.painter().text(
            pos2(rect.right() - 10.0, rect.center().y),
            Align2::RIGHT_CENTER,
            icons::CHECK,
            FontId::proportional(14.0),
            p.gold_text,
        );
    }
    r.on_hover_cursor(CursorIcon::PointingHand)
}

fn tags_in(ui: &mut Ui, f: &Field<'_>, id: Id, values: &mut Vec<String>, sep: Sep) -> Response {
    let p = palette(ui.ctx());
    let key = id.with("draft");
    let mut draft: String = ui.data(|d| d.get_temp(key)).unwrap_or_default();
    let mut changed = false;
    let focused = ui.memory(|m| m.has_focus(id));
    if focused
        && draft.is_empty()
        && !values.is_empty()
        && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Backspace))
    {
        values.pop();
        changed = true;
    }

    let full = ui.available_width();
    let inner = full - 10.0;
    let galleys: Vec<_> = values
        .iter()
        .map(|v| {
            egui::WidgetText::from(mono_text(v, 12.5, p.text)).into_galley(
                ui,
                Some(egui::TextWrapMode::Truncate),
                (inner - 40.0).max(20.0),
                egui::TextStyle::Body,
            )
        })
        .collect();
    let mut widths: Vec<f32> = galleys.iter().map(|g| g.size().x + 35.0).collect();
    // The box to type in takes what is left of the last row.
    let typing = if values.is_empty() { inner } else { 150.0 };
    widths.push(typing.min(inner));
    let (mut cells, size) = flow(&widths, 26.0, 5.0, inner);
    if let Some(last) = cells.last_mut() {
        last.max.x = inner;
    }
    let (rect, _) = ui.allocate_exact_size(vec2(full, (size.y + 10.0).max(HEIGHT)), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, p.bg);
    let origin = rect.min.to_vec2() + vec2(5.0, 5.0);
    let mut drop = None;
    for (i, g) in galleys.into_iter().enumerate() {
        let c = cells[i].translate(origin);
        ui.painter().rect(
            c,
            0.0,
            p.panel2,
            Stroke::new(1.0, p.line),
            StrokeKind::Inside,
        );
        let cut = g.elided;
        ui.painter().galley(
            pos2(c.left() + 9.0, c.center().y - g.size().y / 2.0),
            g,
            p.text,
        );
        let (body, x) = cut_right(c, 26.0);
        if cut {
            ui.interact(body, id.with(("tag", i)), Sense::hover())
                .on_hover_text(&values[i]);
        }
        let r = ui
            .interact(x, id.with(("drop", i)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let say = format!("Remove {}", values[i]);
        r.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), &say));
        ui.painter().text(
            x.center(),
            Align2::CENTER_CENTER,
            icons::X,
            FontId::proportional(12.0),
            if r.hovered() { p.text } else { p.muted },
        );
        if r.has_focus() {
            focus_ring(ui, x);
        }
        if r.clicked() {
            drop = Some(i);
        }
    }
    let at = cells.last().copied().unwrap_or(rect).translate(origin);
    let hint = RichText::new(f.hint.as_str()).monospace().size(13.0);
    let mut r = ui.put(
        at,
        TextEdit::singleline(&mut draft)
            .id(id)
            .font(FontId::monospace(13.0))
            .hint_text(hint)
            .frame(Frame::new().inner_margin(Margin::symmetric(6, 0)))
            .align(Align2::LEFT_CENTER)
            .min_size(at.size())
            .desired_width(at.width()),
    );
    if f.focus {
        r.request_focus();
    }
    let typed = r.changed();
    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
    let ends = draft.chars().any(|c| sep.is(c));
    if r.lost_focus() || ends {
        for t in sep.split(&draft) {
            if !values.contains(&t) {
                values.push(t);
                changed = true;
            }
        }
        draft.clear();
        if enter {
            r.request_focus();
        }
    }
    if let Some(i) = drop {
        values.remove(i);
        changed = true;
    }
    ui.data_mut(|d| d.insert_temp(key, draft));
    if typed {
        // Half-typed text counts as an edit for the dialog around it, but
        // the list itself has not changed yet.
        note_edit(ui.ctx());
    }
    // Only the list counts for the caller; the draft is ours.
    r.flags.remove(egui::response::Flags::CHANGED);
    if changed {
        r.mark_changed();
    }
    close_box(ui, rect, &r, !f.error.is_empty());
    r
}

fn paint_switch(ui: &Ui, track: Rect, on: bool, enabled: bool, hover: bool, focus: bool) {
    let p = palette(ui.ctx());
    let (fill, edge, knob) = match (on, enabled) {
        (true, true) => (p.gold, p.gold, p.on_gold),
        (true, false) => (p.panel2, p.line_strong(), p.muted),
        (false, true) if hover => (p.bg, p.gold_edge, p.muted),
        (false, _) => (p.bg, p.line_strong(), p.muted),
    };
    ui.painter().rect(
        track,
        PILL,
        fill,
        Stroke::new(1.0, edge),
        StrokeKind::Inside,
    );
    let x = if on {
        track.right() - 10.0
    } else {
        track.left() + 10.0
    };
    ui.painter()
        .circle_filled(pos2(x, track.center().y), 6.0, knob);
    if focus {
        ui.painter().rect_stroke(
            track.expand(2.0),
            PILL,
            Stroke::new(2.0, p.gold_text),
            StrokeKind::Outside,
        );
    }
}

/// Places items of these widths left to right, wrapping at `max`. Returns
/// each item's rectangle from (0, 0) and the size they take.
fn flow(widths: &[f32], h: f32, gap: f32, max: f32) -> (Vec<Rect>, egui::Vec2) {
    let (mut x, mut y, mut right) = (0.0f32, 0.0f32, 0.0f32);
    let mut out = Vec::with_capacity(widths.len());
    for &w in widths {
        let w = w.min(max);
        if x > 0.0 && x + w > max + 0.5 {
            x = 0.0;
            y += h + gap;
        }
        out.push(Rect::from_min_size(pos2(x, y), vec2(w, h)));
        right = right.max(x + w);
        x += w + gap;
    }
    let h = if widths.is_empty() { 0.0 } else { y + h };
    (out, vec2(right, h))
}

/// The bounding box of each row `flow` made.
fn rows(cells: &[Rect]) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::new();
    for c in cells {
        match out.last_mut() {
            Some(r) if r.top() == c.top() => *r = r.union(*c),
            _ => out.push(*c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, Pos2, RawInput};

    /// Runs one frame with `events` and returns what `add` gives back.
    fn frame<R>(ctx: &egui::Context, events: Vec<Event>, mut add: impl FnMut(&mut Ui) -> R) -> R {
        let mut out = None;
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 600.0))),
            events,
            ..Default::default()
        };
        let mut full = ctx.run_ui(input, |ui| out = Some(add(ui)));
        full.textures_delta.clear();
        out.unwrap()
    }

    fn press(at: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    fn click<R>(ctx: &egui::Context, at: Pos2, mut add: impl FnMut(&mut Ui) -> R) -> R {
        frame(ctx, vec![Event::PointerMoved(at)], &mut add);
        frame(ctx, vec![press(at, true)], &mut add);
        frame(ctx, vec![press(at, false)], &mut add)
    }

    fn key(key: Key) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn a_disclosure_starts_open_only_when_told_and_stays() {
        let ctx = egui::Context::default();
        let seen = |open: bool, salt: &str| {
            let mut shown = false;
            frame(&ctx, vec![], |ui| {
                disclosure(ui, salt, ("More", "Fewer"), open, |_| shown = true);
            });
            shown
        };
        assert!(!seen(false, "a"));
        assert!(seen(true, "b"));
        assert!(
            seen(false, "b"),
            "clearing a value inside does not close it"
        );
    }

    #[test]
    fn numbers_are_checked_and_said_in_words() {
        let n = Num::whole(1, 1440);
        assert_eq!(n.read("30"), Ok(Some(30.0)));
        assert_eq!(
            n.read("2000").unwrap_err(),
            "Use a whole number from 1 to 1,440."
        );
        for bad in ["", "1.5", "nan", "inf", "x", "0"] {
            assert!(!n.ok(bad), "{bad:?}");
        }
        assert_eq!(n.blank().read("  "), Ok(None));
        assert_eq!(Num::decimal(0.0, 1.0).read("0.85"), Ok(Some(0.85)));
    }

    #[test]
    fn steps_stay_in_range_and_start_at_the_lowest() {
        let n = Num::whole(1, 100).step(5.0);
        assert_eq!(n.stepped("98", 1.0), "100");
        assert_eq!(n.stepped("3", -1.0), "1");
        assert_eq!(n.stepped("", 1.0), "1");
        let d = Num::decimal(0.0, 1.0).step(0.1);
        assert_eq!(d.stepped("0.2", 1.0), "0.3");
    }

    #[test]
    fn lists_split_on_their_own_separator() {
        assert_eq!(Sep::Comma.split(" a, b ,,c\n"), ["a", "b", "c"]);
        assert_eq!(
            Sep::Semicolon.split("Sat,Sun 02:00-06:00; daily 22:00-07:00"),
            ["Sat,Sun 02:00-06:00", "daily 22:00-07:00"]
        );
        assert_eq!(Sep::Space.split("a b,c"), ["a", "b", "c"]);
    }

    #[test]
    fn limits_count_what_the_code_behind_them_counts() {
        assert!(!Limit::Chars(2).over("éé"));
        assert!(Limit::Bytes(2).over("éé"));
        assert_eq!(Limit::Bytes(16384).say("abc"), "3 / 16,384 bytes");
    }

    #[test]
    fn wrapped_rows_keep_inside_the_width() {
        let (cells, size) = flow(&[60.0, 60.0, 60.0], 10.0, 5.0, 130.0);
        assert_eq!(cells[2].min, pos2(0.0, 15.0));
        assert_eq!(size, vec2(125.0, 25.0));
        assert_eq!(rows(&cells).len(), 2);
        assert_eq!(flow(&[500.0], 10.0, 0.0, 100.0).1.x, 100.0);
    }

    #[test]
    fn showing_a_field_never_changes_its_value() {
        let ctx = egui::Context::default();
        let mut choice = "from-a-newer-version".to_string();
        let mut windows = "Sat,Sun 02:00-06:00;daily 22:00-07:00".to_string();
        let mut lists = vec!["custom".to_string()];
        let mut num = "90s".to_string();
        let (c, w, l, n) = (choice.clone(), windows.clone(), lists.clone(), num.clone());
        for _ in 0..3 {
            let changed = frame(&ctx, vec![], |ui| {
                let opts = [("a", "A"), ("b", "B")];
                Field::new("1").select(ui, &mut choice, &opts).changed()
                    | Field::new("2")
                        .fallback("newer")
                        .segments(ui, &mut choice, &opts)
                        .changed()
                    | Field::new("3")
                        .tags_str(ui, &mut windows, Sep::Semicolon)
                        .changed()
                    | Field::new("4").choices(ui, &mut lists, &opts).changed()
                    | Field::new("5")
                        .number(ui, &mut num, Num::whole(1, 9))
                        .changed()
            });
            assert!(!changed);
        }
        assert_eq!((choice, windows, lists, num), (c, w, l, n));
    }

    #[test]
    fn typing_and_arrow_keys_edit_a_number() {
        let ctx = egui::Context::default();
        let mut v = String::new();
        let mut show = |ctx: &egui::Context, ev: Vec<Event>, focus: bool| {
            frame(ctx, ev, |ui| {
                Field::new("Lease")
                    .focus(focus)
                    .number(ui, &mut v, Num::whole(1, 60));
            });
            v.clone()
        };
        show(&ctx, vec![], true);
        assert_eq!(show(&ctx, vec![Event::Text("7".into())], false), "7");
        assert_eq!(show(&ctx, vec![key(Key::ArrowUp)], false), "8");
        assert_eq!(show(&ctx, vec![key(Key::ArrowDown)], false), "7");
    }

    #[test]
    fn a_secret_leaves_no_undo_history() {
        let ctx = egui::Context::default();
        let mut v = String::new();
        let mut id = Id::NULL;
        for (i, text) in ["", "ghp_one", "two"].iter().enumerate() {
            let ev = (!text.is_empty()).then(|| Event::Paste(text.to_string()));
            frame(&ctx, ev.into_iter().collect(), |ui| {
                id = Field::new("Token").focus(i == 0).secret(ui, &mut v).id;
            });
        }
        assert_eq!(v, "ghp_onetwo");
        let state = egui::text_edit::TextEditState::load(&ctx, id).unwrap();
        let now = (Default::default(), v);
        assert!(!state.undoer().has_undo(&now));
    }

    #[test]
    fn the_button_inside_a_text_box_works_only_when_ready() {
        for ready in [true, false] {
            let ctx = egui::Context::default();
            let mut v = "git.example.com".to_string();
            let mut show = |ui: &mut Ui| {
                let (o, hit) = Field::new("Host").text_with(ui, &mut v, "Check", ready);
                (o.rect, hit)
            };
            let (r, _) = frame(&ctx, vec![], &mut show);
            let at = r.right_center() + vec2(30.0, 0.0);
            assert_eq!(click(&ctx, at, &mut show).1, ready);
        }
    }

    #[test]
    fn tags_add_on_enter_split_a_paste_and_drop_on_backspace() {
        let ctx = egui::Context::default();
        let mut v: Vec<String> = vec![];
        let mut show = |ev: Vec<Event>, focus: bool| {
            frame(&ctx, ev, |ui| {
                Field::new("Paths")
                    .focus(focus)
                    .tags(ui, &mut v, Sep::Comma);
            });
            v.clone()
        };
        show(vec![], true);
        assert!(show(vec![Event::Text("src".into())], false).is_empty());
        assert_eq!(show(vec![key(Key::Enter)], false), ["src"]);
        // Focus stays, so the next one can be typed at once.
        show(vec![], false);
        show(vec![Event::Paste("a, b, src,".into())], false);
        // The draft of an empty box is read one frame later.
        assert_eq!(show(vec![], false), ["src", "a", "b"]);
        assert_eq!(show(vec![key(Key::Backspace)], false), ["src", "a"]);
    }

    #[test]
    fn a_click_picks_a_segment_and_turns_a_switch() {
        let ctx = egui::Context::default();
        let (mut v, mut on) = ("a".to_string(), false);
        let mut rects = (Rect::NOTHING, Rect::NOTHING);
        let mut show = |ui: &mut Ui| {
            let s = Field::new("Pick").segments(ui, &mut v, &[("a", "Aaaa"), ("b", "Bbbb")]);
            let w = Field::new("Commit").switch(ui, &mut on);
            rects = (s.rect, w.rect);
            (v.clone(), on, rects)
        };
        let (_, _, (s, w)) = frame(&ctx, vec![], &mut show);
        let at = s.right_center() - vec2(8.0, 0.0);
        assert_eq!(click(&ctx, at, &mut show).0, "b");
        assert!(click(&ctx, w.center(), &mut show).1);
    }

    #[test]
    fn a_stored_number_follows_edits_only() {
        let ctx = egui::Context::default();
        let mut v = Some(500i64);
        let mut show = |ev: Vec<Event>, focus: bool| {
            frame(&ctx, ev, |ui| {
                let num = Num::whole(1, 60).blank();
                let f = Field::new("Limit").focus(focus);
                let changed = f.opt_number(ui, &mut v, num).changed();
                (v, changed)
            })
        };
        // Out of range already: shown, kept.
        assert_eq!(show(vec![], true), (Some(500), false));
        let back = || key(Key::Backspace);
        assert_eq!(show(vec![back()], false), (Some(50), true));
        show(vec![back()], false);
        assert_eq!(show(vec![back()], false), (None, true));
        // Text that is not a number changes nothing and is not lost.
        assert_eq!(show(vec![Event::Text("-".into())], false), (None, false));
        assert_eq!(show(vec![Event::Text("2".into())], false), (Some(-2), true));
    }
}
