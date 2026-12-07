//! A card's fields, shared by the New card dialog and the card drawer: the
//! values being edited, what they save and what the footers say.

use super::title_case;
use crate::icons;
use crate::kit;
use crate::kit::field::{self, Field, HEIGHT, Limit, Num, Sep, weight};
use crate::theme::{Palette, palette};
use egui::{Color32, RichText, Stroke, Ui, vec2};
use kls_core::board::rules::{self, TICKET_SECTIONS, TicketIssue};
use kls_core::board::{
    BODY_MAX, CardDraft, CardPatch, LABELS_MAX, PRIORITY_MAX, PRIORITY_MIN, STATUSES, TITLE_MAX,
};
use kls_store::board::Card;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Edit {
    pub title: String,
    pub body: String,
    pub status: String,
    pub priority: String,
    /// A list, not one string: a label from GitHub can hold a comma.
    pub labels: Vec<String>,
    pub assignee: String,
    pub repo: String,
    pub branch: String,
}

/// Values other cards use, offered while typing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facets {
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    pub repos: Vec<String>,
}

impl Facets {
    pub fn of(cards: &[Card]) -> Self {
        let tidy = |it: &mut dyn Iterator<Item = &String>| {
            let mut v: Vec<String> = it.filter(|s| !s.is_empty()).cloned().collect();
            v.sort();
            v.dedup();
            v
        };
        Self {
            labels: tidy(&mut cards.iter().flat_map(|c| &c.labels)),
            assignees: tidy(&mut cards.iter().map(|c| &c.assignee)),
            repos: tidy(&mut cards.iter().map(|c| &c.repo)),
        }
    }
}

fn priority_rule() -> Num<'static> {
    Num::whole(PRIORITY_MIN.into(), PRIORITY_MAX.into())
}

pub fn lists() -> Vec<(&'static str, String)> {
    STATUSES.iter().map(|s| (*s, title_case(s))).collect()
}

/// Every priority, most urgent first.
pub fn priorities() -> Vec<(i32, String)> {
    (PRIORITY_MIN..=PRIORITY_MAX)
        .rev()
        .map(|p| {
            let word = match p {
                PRIORITY_MAX => ", highest",
                0 => ", normal",
                PRIORITY_MIN => ", lowest",
                _ => "",
            };
            (p, format!("{p}{word}"))
        })
        .collect()
}

impl Edit {
    pub fn new(status: &str) -> Self {
        Self {
            status: status.into(),
            priority: "0".into(),
            ..Default::default()
        }
    }

    pub fn of(c: &Card) -> Self {
        Self {
            title: c.title.clone(),
            body: c.body.clone(),
            status: c.status.clone(),
            priority: c.priority.to_string(),
            labels: c.labels.clone(),
            assignee: c.assignee.clone(),
            repo: c.repo.clone(),
            branch: c.branch.clone(),
        }
    }

    fn priority(&self) -> Option<i32> {
        let n = priority_rule().read(&self.priority).ok()??;
        Some(n as i32)
    }

    /// What core would refuse, besides an empty title.
    fn issue(&self) -> Option<String> {
        if self.title.trim().chars().count() > TITLE_MAX {
            Some(format!("Shorten the title to {TITLE_MAX} characters."))
        } else if self.body.len() > BODY_MAX {
            Some(format!("Shorten the text to {BODY_MAX} bytes."))
        } else if self.labels.len() > LABELS_MAX {
            Some(format!("Use at most {LABELS_MAX} labels."))
        } else if self.priority().is_none() {
            Some("Fix the priority.".into())
        } else {
            None
        }
    }

    /// How many fields differ from `was`.
    fn changes(&self, was: &Self) -> usize {
        [
            self.title != was.title,
            self.body != was.body,
            self.status != was.status,
            self.priority != was.priority,
            self.labels != was.labels,
            self.assignee != was.assignee,
            self.repo != was.repo,
            self.branch != was.branch,
        ]
        .into_iter()
        .filter(|c| *c)
        .count()
    }

    pub fn draft(&self) -> Option<CardDraft> {
        Some(CardDraft {
            title: self.title.clone(),
            body: self.body.clone(),
            status: self.status.clone(),
            priority: self.priority()?,
            labels: self.labels.clone(),
            assignee: self.assignee.clone(),
            repo: self.repo.clone(),
            ..Default::default()
        })
    }

    fn patch(&self) -> Option<CardPatch> {
        Some(CardPatch {
            title: Some(self.title.clone()),
            body: Some(self.body.clone()),
            status: Some(self.status.clone()),
            priority: Some(self.priority()?),
            labels: Some(self.labels.clone()),
            assignee: Some(self.assignee.clone()),
            repo: Some(self.repo.clone()),
            branch: Some(self.branch.clone()),
            ..Default::default()
        })
    }

    pub fn gaps(&self) -> Vec<TicketIssue> {
        rules::ticket_issues(&self.title, &self.body)
    }

    fn title_error(&self) -> String {
        if self.title.trim().chars().count() > TITLE_MAX {
            format!("Use at most {TITLE_MAX} characters.")
        } else {
            String::new()
        }
    }

    fn labels_error(&self) -> String {
        if self.labels.len() > LABELS_MAX {
            format!("Use at most {LABELS_MAX}.")
        } else {
            String::new()
        }
    }

    /// The New card dialog's fields.
    pub fn new_card_ui(&mut self, ui: &mut Ui, f: &Facets, first: bool) {
        let wrong = self.title_error();
        Field::new("Title")
            .hint("Name the thing")
            .error(wrong)
            .focus(first)
            .text(ui, &mut self.title);
        let gaps = self.gaps();
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            Field::new("Body").limit(Limit::Bytes(BODY_MAX)).area_with(
                ui,
                &mut self.body,
                8,
                |ui, _| section_marks(ui, &gaps),
            );
            super::tabs::ticket_gaps(ui, &gaps);
        });
        field::row(ui, 160.0, 3, |ui, i| match i {
            0 => {
                Field::new("Status").select(ui, &mut self.status, &lists());
            }
            1 => {
                let options: Vec<(String, String)> = priorities()
                    .into_iter()
                    .map(|(p, l)| (p.to_string(), l))
                    .collect();
                Field::new("Priority").select(ui, &mut self.priority, &options);
            }
            _ => {
                Field::new("Assignee")
                    .hint("No one")
                    .suggest(ui, &mut self.assignee, &f.assignees);
            }
        });
        field::row(ui, 240.0, 2, |ui, i| {
            if i == 0 {
                Field::new("Repository").mono().hint("owner/name").suggest(
                    ui,
                    &mut self.repo,
                    &f.repos,
                );
            } else {
                let wrong = self.labels_error();
                Field::new("Labels")
                    .error(wrong)
                    .tags(ui, &mut self.labels, Sep::Comma);
            }
        });
    }

    /// The drawer's fields, each marked when it differs from `was`.
    pub fn drawer_ui(&mut self, ui: &mut Ui, was: &Self, f: &Facets) {
        let wrong = self.title_error();
        if Field::new("Title")
            .error(wrong)
            .changed(self.title != was.title)
            .text(ui, &mut self.title)
            .undo
        {
            self.title.clone_from(&was.title);
        }
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            if Field::new("Description")
                .limit(Limit::Bytes(BODY_MAX))
                .changed(self.body != was.body)
                .area(ui, &mut self.body, 6)
                .undo
            {
                self.body.clone_from(&was.body);
            }
            super::tabs::ticket_gaps(ui, &self.gaps());
        });
        field::row(ui, 200.0, 2, |ui, i| {
            if i == 0 {
                let out = Field::new("List")
                    .fallback(title_case(&was.status))
                    .changed(self.status != was.status)
                    .select(ui, &mut self.status, &lists());
                if out.undo {
                    self.status.clone_from(&was.status);
                }
            } else {
                let out = Field::new("Priority")
                    .changed(self.priority != was.priority)
                    .number(ui, &mut self.priority, priority_rule());
                if out.undo {
                    self.priority.clone_from(&was.priority);
                }
            }
        });
        let wrong = self.labels_error();
        if Field::new("Labels")
            .error(wrong)
            .changed(self.labels != was.labels)
            .tags(ui, &mut self.labels, Sep::Comma)
            .undo
        {
            self.labels.clone_from(&was.labels);
        }
        field::row(ui, 200.0, 2, |ui, i| {
            let (label, hint, value, old, options) = if i == 0 {
                (
                    "Assignee",
                    "Nobody",
                    &mut self.assignee,
                    &was.assignee,
                    &f.assignees,
                )
            } else {
                (
                    "Repository",
                    "owner/name",
                    &mut self.repo,
                    &was.repo,
                    &f.repos,
                )
            };
            let out = Field::new(label)
                .mono()
                .hint(hint)
                .changed(value != old)
                .suggest(ui, value, options);
            if out.undo {
                value.clone_from(old);
            }
        });
        if Field::new("Branch")
            .optional()
            .mono()
            .icon(icons::GIT_BRANCH)
            .changed(self.branch != was.branch)
            .text(ui, &mut self.branch)
            .undo
        {
            self.branch.clone_from(&was.branch);
        }
    }
}

/// The six sections of the ticket standard and whether each has no gap.
fn sections(gaps: &[TicketIssue]) -> [(&'static str, bool); 6] {
    TICKET_SECTIONS.map(|s| (s, !gaps.iter().any(|g| g.section == s)))
}

fn section_marks(ui: &mut Ui, gaps: &[TicketIssue]) {
    let p = palette(ui.ctx());
    // Leaves room for the counter on the right.
    let w = (ui.available_width() - 130.0).max(120.0);
    ui.allocate_ui_with_layout(
        vec2(w, 0.0),
        egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true),
        |ui| {
            ui.set_max_width(w);
            ui.spacing_mut().item_spacing = vec2(14.0, 4.0);
            ui.spacing_mut().interact_size.y = 16.0;
            for (name, ok) in sections(gaps) {
                let (icon, tone, text, word) = if ok {
                    (icons::CHECK_CIRCLE, p.green, p.text, "ready")
                } else {
                    (icons::MINUS, p.muted, p.muted, "not ready")
                };
                let mut job = egui::text::LayoutJob::default();
                for (t, c) in [(icon, tone), ("  ", text), (name, text)] {
                    let f = egui::TextFormat::simple(egui::FontId::proportional(12.0), c);
                    job.append(t, 0.0, f);
                }
                let r = ui.add(egui::Label::new(job).extend());
                let said = format!("{name}: {word}");
                r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &said));
            }
        },
    );
}

/// The New card footer, and whether the card can be created.
pub fn new_card_foot(e: &Edit) -> (String, bool) {
    if e.title.trim().is_empty() {
        return ("Give the card a title.".into(), false);
    }
    if let Some(i) = e.issue() {
        return (i, false);
    }
    let gaps = e.gaps();
    let n = sections(&gaps).iter().filter(|s| s.1).count();
    let say = if gaps.is_empty() {
        "Every section is ready.".into()
    } else if n == TICKET_SECTIONS.len() {
        format!("{} You can create it now.", gaps[0].message)
    } else {
        format!("{n} of 6 sections ready. You can create it now.")
    };
    (say, true)
}

type Slot = Arc<Mutex<Option<Result<Card, String>>>>;

/// The open card's edits against the version they started from.
pub struct Draft {
    base: i64,
    pub loaded: Edit,
    pub buf: Edit,
    /// What a running save sent.
    sent: Option<Edit>,
    result: Slot,
    pub error: String,
}

impl Draft {
    pub fn open(c: &Card) -> Self {
        Self {
            base: c.version,
            loaded: Edit::of(c),
            buf: Edit::of(c),
            sent: None,
            result: Slot::default(),
            error: String::new(),
        }
    }

    pub fn dirty(&self) -> bool {
        self.buf != self.loaded
    }

    pub fn busy(&self) -> bool {
        self.sent.is_some()
    }

    pub fn reload(&mut self, c: &Card) {
        *self = Self::open(c);
    }

    pub fn undo_all(&mut self) {
        self.buf = self.loaded.clone();
        self.error.clear();
    }

    /// Someone changed these fields since the edits began, so core would
    /// refuse a save.
    pub fn stale(&self, c: &Card) -> bool {
        !self.busy() && c.version > self.base
    }

    /// Takes in a finished save and the board's latest copy of the card.
    pub fn follow(&mut self, c: &Card) {
        let done = self.result.lock().unwrap().take();
        if let Some(r) = done
            && let Some(sent) = self.sent.take()
        {
            match r {
                Ok(saved) => {
                    let now = Edit::of(&saved);
                    if self.buf == sent {
                        self.buf = now.clone();
                    }
                    self.loaded = now;
                    self.base = saved.version;
                }
                // The edits stay, so they can be fixed or sent again.
                Err(e) => self.error = e,
            }
        }
        if !self.stale(c) {
            return;
        }
        if !self.dirty() {
            self.reload(c);
        } else if Edit::of(c) == self.loaded {
            // A note or a claim moved the version, not these fields.
            self.base = c.version;
        }
    }

    /// Starts a save: the version and patch to send, and where to leave the
    /// result.
    pub fn begin(&mut self) -> Option<(i64, CardPatch, Slot)> {
        let patch = self.buf.patch()?;
        self.error.clear();
        self.sent = Some(self.buf.clone());
        Some((self.base, patch, self.result.clone()))
    }

    /// The drawer's footer, and whether Save can be used.
    pub fn foot(&self, c: &Card) -> (String, bool) {
        if self.busy() {
            return ("Saving".into(), false);
        }
        let n = self.buf.changes(&self.loaded);
        if n == 0 {
            return ("Saved".into(), false);
        }
        if self.stale(c) {
            return ("Changed elsewhere. Reload first.".into(), false);
        }
        if self.buf.title.trim().is_empty() {
            return ("A card needs a title".into(), false);
        }
        if let Some(i) = self.buf.issue() {
            return (i, false);
        }
        let s = if n == 1 { "" } else { "s" };
        (format!("{n} unsaved change{s}"), true)
    }
}

/// A heading inside the drawer.
pub fn heading(ui: &mut Ui, text: &str) {
    let p = palette(ui.ctx());
    ui.label(weight(text, 600.0).size(14.0).color(p.text));
}

/// A button as tall as the fields beside it.
pub fn tall_button(p: &Palette, text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text).color(p.text))
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::new(1.0, p.line_strong()))
        .min_size(vec2(0.0, HEIGHT))
        .wrap_mode(egui::TextWrapMode::Extend)
}

/// A labelled field with a button level with its box. `field` gets its
/// width and says whether the button can be used. True when clicked.
pub fn with_button(
    ui: &mut Ui,
    button: &str,
    button_w: f32,
    field: impl FnOnce(&mut Ui, f32) -> bool,
) -> bool {
    let p = palette(ui.ctx());
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let w = (ui.available_width() - button_w - 8.0).max(100.0);
        let on = field(ui, w);
        ui.vertical(|ui| {
            // The label's line and the gap under it.
            ui.add_space(26.0);
            let b = tall_button(&p, button).min_size(vec2(button_w, HEIGHT));
            ui.add_enabled(on, b).clicked()
        })
        .inner
    })
    .inner
}

/// A block of related controls in the drawer.
pub fn block<R>(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    kit::inset(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 12.0;
        heading(ui, title);
        add(ui)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kls_core::board::OWNER;

    fn card() -> Card {
        Card {
            id: "c1".into(),
            key: "K-42".into(),
            title: "Retry".into(),
            body: "Why.\n".into(),
            status: "doing".into(),
            priority: -1,
            labels: vec!["good, first".into(), "build".into()],
            assignee: "ana".into(),
            repo: "acme/api".into(),
            branch: "fix/retry".into(),
            version: 7,
            ..Default::default()
        }
    }

    fn assert_same(p: &CardPatch, c: &Card) {
        assert_eq!(p.title.as_ref(), Some(&c.title));
        assert_eq!(p.body.as_ref(), Some(&c.body));
        assert_eq!(p.status.as_ref(), Some(&c.status));
        assert_eq!(p.priority, Some(c.priority));
        assert_eq!(p.labels.as_ref(), Some(&c.labels));
        assert_eq!(p.assignee.as_ref(), Some(&c.assignee));
        assert_eq!(p.repo.as_ref(), Some(&c.repo));
        assert_eq!(p.branch.as_ref(), Some(&c.branch));
        assert!(p.pr_url.is_none() && p.meta_json.is_none());
    }

    #[test]
    fn opening_a_card_changes_nothing() {
        let c = Card {
            status: "icebox".into(),
            ..card()
        };
        let mut d = Draft::open(&c);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(500.0, 1200.0),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            d.buf.drawer_ui(ui, &d.loaded, &Facets::default())
        });
        out.textures_delta.clear();
        assert!(!d.dirty());
        assert_eq!(d.foot(&c), ("Saved".into(), false));
        assert_same(&d.buf.patch().unwrap(), &c);
    }

    #[test]
    fn a_new_card_sends_what_was_typed() {
        let mut e = Edit::new("backlog");
        assert_eq!(new_card_foot(&e), ("Give the card a title.".into(), false));
        e.title = "Fix it".into();
        e.priority = "3".into();
        e.labels = vec!["a".into()];
        e.repo = "acme/api".into();
        let d = e.draft().unwrap();
        assert_eq!((d.title.as_str(), d.status.as_str()), ("Fix it", "backlog"));
        assert_eq!((d.priority, d.labels), (3, vec!["a".to_string()]));
        assert_eq!((d.repo.as_str(), d.assignee.as_str()), ("acme/api", ""));
        assert!(d.branch.is_empty() && d.pr_url.is_empty() && d.meta_json.is_empty());
        assert_eq!(
            new_card_foot(&e),
            ("0 of 6 sections ready. You can create it now.".into(), true)
        );
    }

    #[test]
    fn section_marks_follow_the_ticket_standard() {
        let mut e = Edit::new("triage");
        e.title = "Retry".into();
        e.body = "## User story\nAs a dev, I want x, so that y.\n## Context\nc\n\
                  ## Success criteria\n- one\n## Definition of done\nd\n\
                  ## Todo\n- [ ] a\n- [ ] b\n- [ ] c\n## Out of scope\no\n"
            .into();
        // One criterion is filled in, but the standard asks for two.
        let off: Vec<&str> = sections(&e.gaps())
            .iter()
            .filter(|s| !s.1)
            .map(|s| s.0)
            .collect();
        assert_eq!(off, ["Success criteria"]);
        e.body = e.body.replace("- one\n", "- one\n- two\n");
        assert_eq!(new_card_foot(&e), ("Every section is ready.".into(), true));
        e.body.push_str("Ask ana@acme.io\n");
        let (say, ok) = new_card_foot(&e);
        assert!(ok && say.starts_with("Remove the email address"), "{say}");
    }

    #[test]
    fn limits_hold_the_save() {
        let c = card();
        let mut d = Draft::open(&c);
        d.buf.title = "é".repeat(TITLE_MAX);
        assert_eq!(d.foot(&c), ("1 unsaved change".into(), true));
        d.buf.title.push('x');
        assert!(!d.foot(&c).1);
        d.buf = d.loaded.clone();
        d.buf.body = "é".repeat(BODY_MAX / 2 + 1);
        assert!(!d.foot(&c).1);
        d.buf = d.loaded.clone();
        d.buf.priority = "4".into();
        assert_eq!(d.foot(&c), ("Fix the priority.".into(), false));
        d.buf = d.loaded.clone();
        d.buf.labels = (0..=LABELS_MAX).map(|i| i.to_string()).collect();
        assert_eq!(d.foot(&c), ("Use at most 32 labels.".into(), false));
        d.buf.title = " ".into();
        assert_eq!(d.foot(&c), ("A card needs a title".into(), false));
    }

    #[test]
    fn a_refused_save_keeps_the_edits() {
        let mut c = card();
        let mut d = Draft::open(&c);
        d.buf.title = "Mine".into();
        let (base, patch, slot) = d.begin().unwrap();
        assert_eq!((base, patch.title.as_deref()), (7, Some("Mine")));
        assert_eq!(d.foot(&c), ("Saving".into(), false));
        *slot.lock().unwrap() = Some(Err("card changed".into()));
        c.version = 8;
        c.title = "Theirs".into();
        d.follow(&c);
        assert_eq!(d.buf.title, "Mine");
        assert_eq!(d.error, "card changed");
        assert!(d.dirty() && d.stale(&c));
        d.reload(&c);
        assert_eq!(d.buf.title, "Theirs");
        assert!(!d.stale(&c) && d.error.is_empty());
    }

    #[test]
    fn a_save_is_not_undone_by_an_older_copy() {
        let old = card();
        let mut d = Draft::open(&old);
        d.buf.title = " Mine ".into();
        let (_, _, slot) = d.begin().unwrap();
        let saved = Card {
            title: "Mine".into(),
            version: 8,
            ..old.clone()
        };
        *slot.lock().unwrap() = Some(Ok(saved));
        // The board still holds version 7.
        d.follow(&old);
        assert_eq!(d.buf.title, "Mine");
        assert!(!d.dirty() && !d.stale(&old));
    }

    #[test]
    fn a_note_does_not_block_unsaved_edits() {
        let mut c = card();
        let mut d = Draft::open(&c);
        d.buf.title = "Mine".into();
        c.version = 8;
        c.meta_json = r#"{"belai":{"history":[]}}"#.into();
        d.follow(&c);
        assert!(!d.stale(&c));
        assert_eq!(d.begin().unwrap().0, 8);
    }

    #[tokio::test]
    async fn an_edited_title_leaves_a_label_with_a_comma_whole() {
        let dir = tempfile::tempdir().unwrap();
        let core = kls_core::Core::open(dir.path(), None).await.unwrap();
        let mut e = Edit::of(&card());
        e.status = "todo".into();
        let c = core.create_card(e.draft().unwrap(), OWNER).await.unwrap();
        let mut d = Draft::open(&c);
        d.buf.title = "Retry again".into();
        let (base, patch, _) = d.begin().unwrap();
        let c = core.update_card(&c.id, base, patch, OWNER).await.unwrap();
        assert_eq!(c.title, "Retry again");
        assert_eq!(c.labels, ["good, first", "build"]);
    }

    #[test]
    fn facets_are_sorted_and_whole() {
        let mut b = card();
        b.assignee = String::new();
        b.repo = "acme/a".into();
        let f = Facets::of(&[card(), b]);
        assert_eq!(f.assignees, ["ana"]);
        assert_eq!(f.repos, ["acme/a", "acme/api"]);
        assert_eq!(f.labels, ["build", "good, first"]);
    }
}
