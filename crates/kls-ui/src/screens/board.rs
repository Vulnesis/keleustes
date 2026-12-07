//! Board: the kanban. Columns triage to done with drag and drop, list tabs
//! (review, backlog, done, triage), filters and sort, the card drawer
//! (edit, activity, send to a session) and new cards.

use crate::events::clock;
use crate::fmt;
use crate::icons;
use crate::kit;
use crate::kit::dialog::{Act, Dialog, Foot};
use crate::kit::field::{Field, HEIGHT, weight};
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::theme::{self, palette};
use egui::RichText;
use egui_extras::{Column, TableBuilder};
use form::{Draft, Edit, Facets};
use kls_core::DispatchSpec;
use kls_core::board::{self as domain, CardPatch, OWNER, STATUSES};
use kls_store::board::{Card, CardActivity};

mod bulk;
mod claims;
mod form;
mod github;
mod tabs;

pub const READY: bool = true;

/// Board lanes: the statuses plus the Blocked list (todo cards belai marks blocked).
const LANES: [&str; 7] = [
    "triage", "backlog", "todo", "doing", "blocked", "review", "done",
];

fn lane_of(c: &Card) -> &str {
    if domain::cards::is_blocked(c) {
        "blocked"
    } else {
        c.status.as_str()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Board,
    Review,
    Backlog,
    Done,
    Triage,
    /// Blocked and held cards by cause.
    Stuck,
    /// Board vs GitHub field conflicts.
    Sync,
}

impl Tab {
    const ALL: [Tab; 7] = [
        Tab::Board,
        Tab::Review,
        Tab::Backlog,
        Tab::Done,
        Tab::Stuck,
        Tab::Triage,
        Tab::Sync,
    ];
    fn title(self) -> &'static str {
        match self {
            Tab::Board => "Board",
            Tab::Review => "Review",
            Tab::Backlog => "Backlog",
            Tab::Done => "Done",
            Tab::Triage => "Intake",
            Tab::Stuck => "Triage",
            Tab::Sync => "Sync",
        }
    }
    fn status(self) -> Option<&'static str> {
        match self {
            Tab::Board => None,
            Tab::Review => Some("review"),
            Tab::Backlog => Some("backlog"),
            Tab::Done => Some("done"),
            Tab::Triage => Some("triage"),
            Tab::Stuck => None,
            Tab::Sync => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortKey {
    Updated,
    Created,
    Priority,
    Title,
}

impl SortKey {
    const ALL: [SortKey; 4] = [
        SortKey::Updated,
        SortKey::Created,
        SortKey::Priority,
        SortKey::Title,
    ];
    fn title(self) -> &'static str {
        match self {
            SortKey::Updated => "Updated",
            SortKey::Created => "Created",
            SortKey::Priority => "Priority",
            SortKey::Title => "Title",
        }
    }
}

/// Board filters: fields are ANDed; an empty field matches everything.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filters {
    pub label: String,
    pub assignee: String,
    pub repo: String,
    pub text: String,
}

impl Filters {
    pub fn matches(&self, c: &Card) -> bool {
        (self.label.is_empty() || c.labels.iter().any(|l| l == &self.label))
            && (self.assignee.is_empty() || c.assignee == self.assignee)
            && (self.repo.is_empty() || c.repo == self.repo)
            && (self.text.trim().is_empty() || {
                let t = self.text.trim().to_lowercase();
                c.title.to_lowercase().contains(&t)
                    || c.body.to_lowercase().contains(&t)
                    || c.key.to_lowercase().contains(&t)
                    || c.labels.iter().any(|l| l.to_lowercase().contains(&t))
            })
    }
}

/// Sorts in place; `desc` flips the direction. Ties fall back to the key.
pub fn sort_cards(cards: &mut [&Card], key: SortKey, desc: bool) {
    cards.sort_by(|a, b| {
        let o = match key {
            SortKey::Updated => a.updated_at.cmp(&b.updated_at),
            SortKey::Created => a.created_at.cmp(&b.created_at),
            SortKey::Priority => a.priority.cmp(&b.priority),
            SortKey::Title => a.title.to_lowercase().cmp(&b.title.to_lowercase()),
        };
        let o = if desc { o.reverse() } else { o };
        o.then_with(|| a.key.cmp(&b.key))
    });
}

/// Drag payload.
#[derive(Clone)]
struct Dragged {
    id: String,
    version: i64,
    status: String,
}

struct Drawer {
    id: String,
    draft: Draft,
    activity: Loader<Vec<CardActivity>>,
    node: Option<String>,
    confirm_delete: bool,
    claims: claims::ClaimUi,
    estimate: Loader<kls_core::estimates::Estimate>,
    tab: tabs::DrawerTab,
    issue: Loader<github::IssueView>,
    work: Loader<tabs::Work>,
}

pub struct Screen {
    cards: Loader<Vec<Card>>,
    workflows: Loader<Vec<kls_store::engine::Workflow>>,
    sync: Loader<Vec<domain::SyncRow>>,
    /// The Review tab's keyboard cursor (J/K).
    review_cursor: Option<usize>,
    /// GitHub mirror stamp: last sync and repositories mirrored.
    stamp: Loader<(i64, usize)>,
    tab: Tab,
    filters: Filters,
    sort: SortKey,
    desc: bool,
    drawer: Option<Drawer>,
    pending_focus: Option<String>,
    new_card: Option<Edit>,
    lens: bulk::Lens,
    group: bulk::Group,
    select_mode: bool,
    selected: std::collections::HashSet<String>,
    send_wf: String,
    /// Deleting the selected cards waits for a yes.
    bulk_delete: bool,
    lane_salt: String,
}

impl Screen {
    pub fn new(model: &Model) -> Self {
        Self {
            cards: Loader::new(model, &["card."], |core| async move { core.cards().await }),
            workflows: Loader::new(model, &["workflow."], |core| async move {
                core.store().workflows(false).await
            }),
            sync: Loader::new(model, &["card.", "github.issue"], |core| async move {
                core.sync_conflicts_3way().await
            }),
            review_cursor: None,
            stamp: Loader::new(model, &["github."], |core| async move {
                let repos = core.store().gh_managed_repos().await?;
                let last = repos.iter().map(|r| r.synced_at).max().unwrap_or(0);
                Ok((
                    last,
                    repos
                        .iter()
                        .filter(|r| r.settings.kanban_mode != "off" || r.mirror_issues)
                        .count(),
                ))
            }),
            tab: Tab::Board,
            filters: Filters::default(),
            sort: SortKey::Updated,
            desc: true,
            drawer: None,
            pending_focus: None,
            new_card: None,
            lens: bulk::Lens::All,
            group: bulk::Group::None,
            select_mode: false,
            selected: Default::default(),
            send_wf: String::new(),
            bulk_delete: false,
            lane_salt: String::new(),
        }
    }

    /// Opens a card by id or key.
    pub fn focus(&mut self, id: &str) {
        self.pending_focus = Some(id.to_string());
    }

    fn open(&mut self, model: &Model, c: &Card) {
        let id = c.id.clone();
        let activity = Loader::new(model, &["card."], move |core| {
            let id = id.clone();
            async move { core.card_activity(&id).await }
        });
        let eid = c.id.clone();
        let estimate = Loader::new(model, &["card.", "session.", "settings."], move |core| {
            let id = eid.clone();
            async move { kls_core::estimates::for_card(&core, &id).await }
        });
        self.drawer = Some(Drawer {
            id: c.id.clone(),
            draft: Draft::open(c),
            activity,
            node: None,
            confirm_delete: false,
            claims: claims::ClaimUi::default(),
            estimate,
            tab: tabs::DrawerTab::Card,
            issue: github::loader(model, &c.id),
            work: tabs::work_loader(model, &c.id),
        });
    }
    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        let p = palette(ui.ctx());
        let cards = match self.cards.get() {
            None => {
                kit::page_header(ui, icons::KANBAN, "Board", |_| {});
                ui.spinner();
                return;
            }
            Some(Err(e)) => {
                kit::page_header(ui, icons::KANBAN, "Board", |_| {});
                ui.colored_label(p.red, e);
                return;
            }
            Some(Ok(c)) => c,
        };
        if let Some(f) = self.pending_focus.take() {
            match cards.iter().find(|c| c.id == f || c.key == f) {
                Some(c) => {
                    let c = c.clone();
                    self.open(model, &c);
                }
                None => model.notify(Notice::Error(format!("No card {f} on the board"))),
            }
        }

        self.header(ui, model, &cards);
        let facets = Facets::of(&cards);
        self.filter_bar(ui, &facets);
        ui.add_space(10.0);
        bulk::toolbar(
            ui,
            &mut self.lens,
            &mut self.group,
            &mut self.select_mode,
            &cards,
        );
        {
            let wfs = self
                .workflows
                .get()
                .and_then(|r| r.ok())
                .unwrap_or_default();
            bulk::bulk_bar(
                ui,
                model,
                &mut self.selected,
                &wfs,
                &mut self.send_wf,
                &mut self.bulk_delete,
            );
        }
        ui.add_space(14.0);

        // The drawer first, so the central area takes what is left; when
        // narrow it sits above the lanes instead.
        if self.drawer.is_none() && ui.available_width() >= 1200.0 {
            let mut open = None;
            egui::Panel::right("board-rail")
                .resizable(false)
                .default_size(260.0)
                .frame(kit::card(ui).outer_margin(egui::Margin {
                    left: 14,
                    ..Default::default()
                }))
                .show(ui, |ui| open = right_rail(ui, &cards));
            if let Some(c) = open {
                self.open(model, &c);
            }
        }
        if self.drawer.is_some() {
            if ui.available_width() >= 820.0 {
                egui::Panel::right("board-drawer")
                    .resizable(true)
                    .default_size((ui.available_width() * 0.45).min(560.0))
                    .min_size(340.0)
                    .frame(kit::glow(ui).outer_margin(egui::Margin {
                        left: 14,
                        ..Default::default()
                    }))
                    .show(ui, |ui| self.drawer_ui(ui, model, &cards, &facets));
            } else {
                let h = (ui.available_height() * 0.5).max(280.0);
                ui.allocate_ui(egui::vec2(ui.available_width(), h), |ui| {
                    kit::glow(ui).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.drawer_ui(ui, model, &cards, &facets)
                    });
                });
                ui.add_space(14.0);
            }
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                let mut shown: Vec<&Card> = cards
                    .iter()
                    .filter(|c| self.filters.matches(c) && bulk::lens_matches(self.lens, c))
                    .collect();
                sort_cards(&mut shown, self.sort, self.desc);
                match self.tab.status() {
                    None if self.tab == Tab::Sync => {
                        let rows = self.sync.get().and_then(|r| r.ok()).unwrap_or_default();
                        tabs::sync_tab(ui, model, &rows);
                    }
                    Some("done") => {
                        let rows: Vec<&Card> =
                            shown.into_iter().filter(|c| c.status == "done").collect();
                        let mut open = None;
                        tabs::done_by_day(ui, model, &rows, &mut open);
                        if let Some(c) = open {
                            self.open(model, &c);
                        }
                    }
                    None if self.tab == Tab::Stuck => {
                        let mut open = None;
                        claims::triage_tab(ui, model, &shown, &mut open);
                        if let Some(c) = open {
                            self.open(model, &c);
                        }
                    }
                    None if self.group != bulk::Group::None => {
                        let wfs = self
                            .workflows
                            .get()
                            .and_then(|r| r.ok())
                            .unwrap_or_default();
                        let mut keys: Vec<String> = shown
                            .iter()
                            .map(|c| bulk::group_key(self.group, c, &wfs))
                            .collect();
                        keys.sort();
                        keys.dedup();
                        egui::ScrollArea::vertical()
                            .id_salt("lanes")
                            .show(ui, |ui| {
                                for k in keys {
                                    let lane: Vec<&Card> = shown
                                        .iter()
                                        .copied()
                                        .filter(|c| bulk::group_key(self.group, c, &wfs) == k)
                                        .collect();
                                    egui::CollapsingHeader::new(
                                        RichText::new(format!("{k} · {}", lane.len())).strong(),
                                    )
                                    .id_salt(("lane", &k))
                                    .default_open(true)
                                    .show(ui, |ui| {
                                        ui.set_min_height(300.0);
                                        self.lane_salt = k.clone();
                                        self.columns(ui, model, &lane);
                                    });
                                }
                            });
                        self.lane_salt.clear();
                    }
                    None => self.columns(ui, model, &shown),
                    Some(s) => {
                        let rows: Vec<&Card> =
                            shown.into_iter().filter(|c| c.status == s).collect();
                        self.list(ui, model, &rows)
                    }
                }
            });
        self.new_card_dialog(ui.ctx(), model, &facets);
    }

    fn new_card_draft(&self) -> Edit {
        Edit::new(self.tab.status().unwrap_or("triage"))
    }

    fn tab_button(&mut self, ui: &mut egui::Ui, t: Tab, cards: &[Card]) {
        let n = match (t, t.status()) {
            (Tab::Sync, _) => self
                .sync
                .get()
                .and_then(|r| r.ok())
                .map(|v| v.len())
                .unwrap_or(0),
            (Tab::Stuck, _) => cards
                .iter()
                .filter(|c| domain::cards::is_blocked(c) || domain::cards::is_held(c))
                .count(),
            (_, Some(s)) => cards.iter().filter(|c| c.status == s).count(),
            (_, None) => cards.len(),
        };
        if kit::tab_rich(
            ui,
            RichText::new(format!("{} {n}", t.title())).size(13.0),
            self.tab == t,
            0.0,
        )
        .clicked()
        {
            self.tab = t;
        }
    }

    fn header(&mut self, ui: &mut egui::Ui, _model: &Model, cards: &[Card]) {
        let narrow = ui.available_width() < 980.0;
        let mut new = false;
        let stamp = self.stamp.get();
        kit::page_header(ui, icons::KANBAN, "Board", |ui| {
            if theme::primary_button(ui, &icons::label(icons::PLUS, "New card")).clicked() {
                new = true;
            }
            if let Some(Ok((last, repos))) = stamp {
                let p = palette(ui.ctx());
                let now = kls_store::now_ms();
                let text = if last > 0 {
                    format!("{repos} repos · {}", fmt::ago(now, last))
                } else {
                    "not mirrored".to_string()
                };
                ui.label(
                    RichText::new(icons::label(icons::GITHUB_LOGO, &text))
                        .size(12.0)
                        .color(p.muted),
                )
                .on_hover_text("GitHub mirror: issues reach the board through the poller");
            }
            if !narrow {
                for t in Tab::ALL.into_iter().rev() {
                    self.tab_button(ui, t, cards);
                }
            }
        });
        if narrow {
            ui.horizontal_wrapped(|ui| {
                for t in Tab::ALL {
                    self.tab_button(ui, t, cards);
                }
            });
            ui.add_space(10.0);
        }
        if new {
            self.new_card = Some(self.new_card_draft());
        }
    }

    fn filter_bar(&mut self, ui: &mut egui::Ui, facets: &Facets) {
        let p = palette(ui.ctx());
        let tall = |ui: &mut egui::Ui, text: &str| {
            kit::field::level(ui, egui::vec2(100.0, HEIGHT), |ui| {
                ui.add(form::tall_button(&p, text))
            })
        };
        kit::field::bar(ui, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
            Field::search("Title, key or label")
                .width(240.0)
                .text(ui, &mut self.filters.text);
            for (label, any, value, options) in [
                ("Repository", "All", &mut self.filters.repo, &facets.repos),
                (
                    "Assignee",
                    "Anyone",
                    &mut self.filters.assignee,
                    &facets.assignees,
                ),
                ("Label", "Any", &mut self.filters.label, &facets.labels),
            ] {
                let options: Vec<(&str, &str)> = std::iter::once(("", any))
                    .chain(options.iter().map(|o| (o.as_str(), o.as_str())))
                    .collect();
                Field::new(label)
                    .fallback(value.clone())
                    .filter(ui, value, &"", &options);
            }
            // Sorting hides nothing, so it never shows as an active filter.
            let sort = self.sort;
            Field::new("Sort").filter(
                ui,
                &mut self.sort,
                &sort,
                &SortKey::ALL.map(|k| (k, k.title())),
            );
            let (icon, word) = if self.desc {
                (icons::ARROW_DOWN, "Descending")
            } else {
                (icons::ARROW_UP, "Ascending")
            };
            if tall(ui, &icons::label(icon, word)).clicked() {
                self.desc = !self.desc;
            }
            if self.filters != Filters::default()
                && tall(ui, &icons::label(icons::X, "Clear")).clicked()
            {
                self.filters = Filters::default();
            }
        });
    }

    fn columns(&mut self, ui: &mut egui::Ui, model: &Model, shown: &[&Card]) {
        let p = palette(ui.ctx());
        let mut open: Option<Card> = None;
        let mut toggled: Vec<String> = Vec::new();
        let mut dropped: Option<(Dragged, &'static str)> = None;
        let gap = 12.0;
        let n = LANES.len() as f32;
        let width = ((ui.available_width() - gap * (n - 1.0)) / n).max(220.0);
        egui::ScrollArea::horizontal().show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                let lane_h = ui.available_height().max(420.0);
                for status in LANES {
                    let in_col: Vec<&&Card> =
                        shown.iter().filter(|c| lane_of(c) == status).collect();
                    ui.allocate_ui_with_layout(
                        egui::vec2(width, lane_h),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_width(width);
                            ui.spacing_mut().item_spacing = egui::vec2(8.0, 0.0);
                            let (_, payload) =
                                ui.dnd_drop_zone::<Dragged, ()>(kit::card(ui), |ui| {
                                    ui.set_width(width - 2.0);
                                    ui.set_min_height(lane_h - 2.0);
                                    egui::Frame::new()
                                        .inner_margin(egui::Margin::symmetric(14, 10))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(icons::label(
                                                        status_icon(status),
                                                        &title_case(status),
                                                    ))
                                                    .size(14.0)
                                                    .strong(),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        ui.label(kit::mono(
                                                            &in_col.len().to_string(),
                                                            12.0,
                                                            p.muted,
                                                        ));
                                                    },
                                                );
                                            });
                                        });
                                    let r = ui.min_rect();
                                    ui.painter().hline(
                                        r.x_range(),
                                        r.bottom(),
                                        egui::Stroke::new(2.0, lane_color(&p, status)),
                                    );
                                    egui::Frame::new().inner_margin(10).show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        egui::ScrollArea::vertical()
                                            .id_salt(("col", status, self.lane_salt.clone()))
                                            .max_height(ui.available_height().max(300.0))
                                            .auto_shrink([false, true])
                                            .show(ui, |ui| {
                                                ui.spacing_mut().item_spacing.y = 10.0;
                                                for c in in_col {
                                                    if self.card_tile(ui, c) {
                                                        let toggle = self.select_mode
                                                            || ui.input(|i| i.modifiers.command);
                                                        if toggle {
                                                            toggled.push(c.id.clone());
                                                        } else {
                                                            open = Some((*c).clone());
                                                        }
                                                    }
                                                }
                                            });
                                    });
                                });
                            if let Some(p) = payload {
                                dropped = Some(((*p).clone(), status));
                            }
                        },
                    );
                }
            });
        });
        for id in toggled {
            if !self.selected.remove(&id) {
                self.selected.insert(id);
            }
        }
        if let Some(c) = open {
            self.open(model, &c);
        }
        if let Some((d, to)) = dropped
            && d.status != to
        {
            model.act(move |m| async move {
                let core = m.core();
                if to == "blocked" {
                    core.block_card(&d.id, d.version, "", OWNER).await?;
                } else if d.status == "blocked" {
                    // Out of Blocked: back to the backlog first (claim and attempts cleared).
                    let c = core.retry_card(&d.id, d.version, "", OWNER).await?;
                    if to != "backlog" {
                        core.move_card(&c.id, c.version, to, OWNER).await?;
                    }
                } else {
                    core.move_card(&d.id, d.version, to, OWNER).await?;
                }
                Ok(None)
            });
        }
    }

    /// One card in a column; true when it was clicked open.
    fn card_tile(&self, ui: &mut egui::Ui, c: &Card) -> bool {
        let p = palette(ui.ctx());
        let selected =
            self.drawer.as_ref().is_some_and(|d| d.id == c.id) || self.selected.contains(&c.id);
        let out = ui.scope_builder(
            egui::UiBuilder::new()
                .id_salt(("card-tile", &c.id))
                .sense(egui::Sense::click()),
            |ui| {
                let hovered = ui.response().contains_pointer();
                let edge = if selected {
                    p.gold
                } else if hovered {
                    p.gold_edge
                } else {
                    p.line
                };
                egui::Frame::new()
                    .fill(if selected { p.panel2 } else { p.bg })
                    .stroke(egui::Stroke::new(1.0, edge))
                    .inner_margin(12)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 8.0;
                        ui.horizontal(|ui| {
                            ui.dnd_drag_source(
                                ui.scope_id().with(("card-drag", &c.id)),
                                Dragged {
                                    id: c.id.clone(),
                                    version: c.version,
                                    status: lane_of(c).to_string(),
                                },
                                |ui| {
                                    ui.label(RichText::new(icons::DOTS_THREE).color(p.muted))
                                        .on_hover_text("Drag to move");
                                },
                            );
                            ui.label(kit::mono(&c.key, 11.0, p.muted));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if !c.repo.is_empty() {
                                        ui.add(
                                            egui::Label::new(kit::mono(&c.repo, 11.0, p.muted))
                                                .truncate(),
                                        );
                                    }
                                },
                            );
                        });
                        ui.add(
                            egui::Label::new(RichText::new(&c.title).size(14.0).strong()).wrap(),
                        );
                        if !c.labels.is_empty() {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                                for l in &c.labels {
                                    kit::tag(ui, l);
                                }
                            });
                        }
                        claims::tile_marks(ui, c);
                        ui.horizontal(|ui| {
                            let who = if c.assignee.is_empty() {
                                "unassigned".to_string()
                            } else {
                                format!("@{}", c.assignee)
                            };
                            ui.label(RichText::new(who).size(12.0).color(p.muted));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if c.priority != 0 {
                                        ui.label(
                                            RichText::new(format!(
                                                "{} {}",
                                                icons::FLAG,
                                                c.priority
                                            ))
                                            .size(12.0)
                                            .color(priority_color(&p, c.priority)),
                                        )
                                        .on_hover_text("Priority");
                                    }
                                },
                            );
                        });
                    });
            },
        );
        out.response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    }

    fn list(&mut self, ui: &mut egui::Ui, model: &Model, rows: &[&Card]) {
        let p = palette(ui.ctx());
        if rows.is_empty() {
            kit::card(ui)
                .inner_margin(egui::Margin::same(20))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(icons::label(icons::TRAY, "No cards")).color(p.muted),
                        );
                        if theme::primary_button(ui, &icons::label(icons::PLUS, "New card"))
                            .clicked()
                        {
                            self.new_card = Some(self.new_card_draft());
                        }
                    });
                });
            return;
        }
        let now = kls_store::now_ms();
        let mut open: Option<Card> = None;
        let review = self.tab == Tab::Review;
        let backlog = self.tab == Tab::Backlog;
        let done = self.tab == Tab::Done;
        // Review keys: J/K move the cursor, C confirms, X dismisses.
        let mut cursor = None;
        if review {
            // Not while a dialog is over the list.
            if self.new_card.is_none()
                && let Some(k) = tabs::review_key(ui.ctx())
            {
                self.review_cursor = tabs::step_cursor(self.review_cursor, rows.len(), k);
                if let Some(c) = self.review_cursor.map(|i| rows[i]) {
                    match k {
                        tabs::ReviewKey::Confirm => move_act(model, c, "backlog"),
                        tabs::ReviewKey::Dismiss => dismiss_act(model, c),
                        _ => {}
                    }
                }
            }
            cursor = self.review_cursor.map(|i| i.min(rows.len() - 1));
            ui.label(
                RichText::new(icons::label(
                    icons::INFO,
                    "J / K move · C confirm · X dismiss",
                ))
                .size(12.0)
                .color(p.muted),
            );
        }
        kit::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(12, 4))
                .show(ui, |ui| {
                    TableBuilder::new(ui)
                        .striped(false)
                        .sense(egui::Sense::click())
                        .resizable(true)
                        .column(Column::auto().at_least(80.0))
                        .column(Column::remainder().at_least(200.0).clip(true))
                        .column(Column::auto().at_least(if backlog { 124.0 } else { 40.0 }))
                        .column(Column::auto().at_least(100.0))
                        .column(Column::auto().at_least(80.0))
                        .column(Column::auto().at_least(100.0))
                        .column(Column::auto().at_least(70.0))
                        .column(Column::auto().at_least(if backlog { 112.0 } else { 0.0 }))
                        .header(30.0, |mut h| {
                            for t in [
                                "Key", "Title", "Pri", "Labels", "Assignee", "Repo", "Updated", "",
                            ] {
                                h.col(|ui| {
                                    kit::rule(ui);
                                    kit::th(ui, t);
                                });
                            }
                        })
                        .body(|mut body| {
                            for (i, c) in rows.iter().enumerate() {
                                let h = if backlog { HEIGHT + 6.0 } else { 34.0 };
                                // Level with the taller priority field.
                                let cell = |ui: &mut egui::Ui| {
                                    kit::rule(ui);
                                    ui.add_space(if backlog { 10.0 } else { 0.0 });
                                };
                                body.row(h, |mut row| {
                                    row.set_selected(cursor == Some(i));
                                    row.col(|ui| {
                                        cell(ui);
                                        ui.label(kit::mono(&c.key, 12.0, p.muted));
                                    });
                                    row.col(|ui| {
                                        cell(ui);
                                        if bits_link(ui, &c.title).clicked() {
                                            open = Some((*c).clone());
                                        }
                                    });
                                    row.col(|ui| {
                                        kit::rule(ui);
                                        if backlog {
                                            // Inline priority, saved when picked.
                                            let mut v = c.priority;
                                            let out = Field::bare("Priority")
                                                .salt(&c.id)
                                                .fallback(c.priority.to_string())
                                                .select(ui, &mut v, &form::priorities());
                                            if out.changed() {
                                                set_priority(model, c, v);
                                            }
                                        } else if c.priority != 0 {
                                            ui.label(
                                                RichText::new(c.priority.to_string())
                                                    .color(priority_color(&p, c.priority)),
                                            );
                                        }
                                    });
                                    row.col(|ui| {
                                        cell(ui);
                                        for l in &c.labels {
                                            kit::tag(ui, l);
                                        }
                                    });
                                    row.col(|ui| {
                                        cell(ui);
                                        ui.label(&c.assignee);
                                    });
                                    row.col(|ui| {
                                        cell(ui);
                                        ui.label(kit::mono(&c.repo, 12.0, p.muted));
                                    });
                                    row.col(|ui| {
                                        cell(ui);
                                        ui.label(
                                            RichText::new(fmt::ago(now, c.updated_at))
                                                .color(p.muted),
                                        );
                                    });
                                    row.col(|ui| {
                                        cell(ui);
                                        ui.horizontal(|ui| {
                                            if review {
                                                if theme::primary_button(
                                                    ui,
                                                    &icons::label(icons::CHECK, "Confirm"),
                                                )
                                                .on_hover_text("To the backlog")
                                                .clicked()
                                                {
                                                    move_act(model, c, "backlog");
                                                }
                                                if kit::ghost_button(
                                                    ui,
                                                    &icons::label(icons::X, "Dismiss"),
                                                )
                                                .on_hover_text("Done, not planned")
                                                .clicked()
                                                {
                                                    dismiss_act(model, c);
                                                }
                                            }
                                            if backlog {
                                                for (icon, d) in
                                                    [(icons::ARROW_UP, 1), (icons::ARROW_DOWN, -1)]
                                                {
                                                    let to = (c.priority + d).clamp(
                                                        domain::PRIORITY_MIN,
                                                        domain::PRIORITY_MAX,
                                                    );
                                                    if to != c.priority
                                                        && ui
                                                            .small_button(icon)
                                                            .on_hover_text("Priority")
                                                            .clicked()
                                                    {
                                                        set_priority(model, c, to);
                                                    }
                                                }
                                            }
                                            if done
                                                && kit::ghost_button(
                                                    ui,
                                                    &icons::label(icons::ARROW_U_UP_LEFT, "Reopen"),
                                                )
                                                .on_hover_text("Back to review")
                                                .clicked()
                                            {
                                                move_act(model, c, "review");
                                            }
                                            ui.menu_button(icons::ARROW_RIGHT, |ui| {
                                                for s in STATUSES {
                                                    if s != c.status
                                                        && ui
                                                            .button(icons::label(
                                                                status_icon(s),
                                                                &title_case(s),
                                                            ))
                                                            .clicked()
                                                    {
                                                        move_act(model, c, s);
                                                        ui.close();
                                                    }
                                                }
                                            })
                                            .response
                                            .on_hover_text("Move to");
                                        });
                                    });
                                    if row.response().clicked() {
                                        open = Some((*c).clone());
                                    }
                                });
                            }
                        });
                });
        });
        if let Some(c) = open {
            self.open(model, &c);
        }
    }

    fn drawer_ui(&mut self, ui: &mut egui::Ui, model: &Model, cards: &[Card], facets: &Facets) {
        let p = palette(ui.ctx());
        let workflows = self
            .workflows
            .get()
            .and_then(|r| r.ok())
            .unwrap_or_default();
        let Some(d) = self.drawer.as_mut() else {
            return;
        };
        let Some(card) = cards.iter().find(|c| c.id == d.id).cloned() else {
            egui::Frame::new()
                .inner_margin(egui::Margin::same(16))
                .show(ui, |ui| {
                    ui.label(RichText::new(icons::label(icons::TRASH, "Deleted")).color(p.muted));
                    if kit::ghost_button(ui, &icons::label(icons::X, "Close")).clicked() {
                        self.drawer = None;
                    }
                });
            return;
        };
        d.draft.follow(&card);
        let mut close = drawer_head(ui, model, &card);
        // Before the body, which scrolls in what is left.
        egui::Panel::bottom("board-drawer-foot")
            .resizable(false)
            .show_separator_line(true)
            .frame(
                egui::Frame::new()
                    .fill(p.panel2)
                    .inner_margin(egui::Margin::symmetric(18, 12)),
            )
            .show(ui, |ui| close |= drawer_foot(ui, model, d, &card));
        egui::ScrollArea::vertical()
            .id_salt("board-drawer-body")
            .show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(18, 16))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = kit::field::GAP;
                        if d.draft.stale(&card) {
                            ui.horizontal_wrapped(|ui| {
                                kit::chip(
                                    ui,
                                    &icons::label(icons::WARNING, "Changed elsewhere"),
                                    p.amber,
                                );
                                if kit::ghost_button(
                                    ui,
                                    &icons::label(icons::ARROWS_CLOCKWISE, "Reload"),
                                )
                                .clicked()
                                {
                                    d.draft.reload(&card);
                                }
                                ui.label(
                                    RichText::new("Reloading drops your edits.")
                                        .size(12.5)
                                        .color(p.muted),
                                );
                            });
                        }
                        Field::bare("Card view").segments(
                            ui,
                            &mut d.tab,
                            &tabs::DrawerTab::ALL.map(|t| (t, t.title())),
                        );
                        match d.tab {
                            tabs::DrawerTab::GitHub => github::tab(ui, model, &d.issue, &card),
                            tabs::DrawerTab::Sessions => tabs::sessions_tab(ui, model, &d.work),
                            tabs::DrawerTab::Run => tabs::run_tab(ui, model, &d.work),
                            _ => {}
                        }
                        if d.tab == tabs::DrawerTab::Card {
                            // Each card has its own cursor and half-typed label.
                            ui.push_id(&card.id, |ui| {
                                claims::held(ui, model, &mut d.claims, &card);
                                let Draft { buf, loaded, .. } = &mut d.draft;
                                buf.drawer_ui(ui, loaded, facets);
                                claims::send_to_workflow(
                                    ui,
                                    model,
                                    &mut d.claims,
                                    &card,
                                    &workflows,
                                );
                                send_ui(ui, model, d, &card);
                                claims::drawer_sections(ui, model, &mut d.claims, &card);
                                ui.horizontal_wrapped(|ui| {
                                    bulk::assign_menu(ui, model, &card, &[])
                                });
                                if let Some(Ok(e)) = d.estimate.get() {
                                    estimate_line(ui, &e);
                                }
                                classify_line(ui, model, &card);
                            });
                        }
                        if d.tab == tabs::DrawerTab::Activity {
                            match d.activity.get() {
                                None => {
                                    ui.spinner();
                                }
                                Some(Err(e)) => {
                                    ui.colored_label(p.red, e);
                                }
                                Some(Ok(rows)) => {
                                    let now = kls_store::now_ms();
                                    ui.spacing_mut().item_spacing.y = 6.0;
                                    for a in rows {
                                        ui.horizontal_wrapped(|ui| {
                                            ui.label(kit::mono(&clock(now, a.at), 12.0, p.muted))
                                                .on_hover_text(fmt::when(a.at));
                                            ui.label(RichText::new(&a.kind).size(13.0));
                                            ui.label(
                                                RichText::new(&a.actor).size(13.0).color(p.muted),
                                            );
                                            if a.detail_json != "{}" {
                                                ui.label(
                                                    RichText::new(&a.detail_json)
                                                        .size(12.0)
                                                        .color(p.muted),
                                                );
                                            }
                                        });
                                    }
                                }
                            }
                        }
                    });
            });
        if close {
            self.drawer = None;
        }
    }

    fn new_card_dialog(&mut self, ctx: &egui::Context, model: &Model, facets: &Facets) {
        let Some(e) = &mut self.new_card else {
            return;
        };
        let act = Dialog::new("new_card", icons::PLUS, "New card")
            .width(640.0)
            .show(ctx, |d| {
                let first = d.opened;
                d.body(|ui| e.new_card_ui(ui, facets, first));
                let (say, ready) = form::new_card_foot(e);
                d.foot(
                    Foot::new("Create card")
                        .icon(icons::PLUS)
                        .say(say)
                        .ready(ready),
                )
            });
        if act == Act::Go
            && let Some(draft) = e.draft()
        {
            model.act(move |m| async move {
                let c = m.core().create_card(draft, OWNER).await?;
                m.go(crate::Screen::Board, Some(c.id.clone()));
                Ok(Some(Notice::Info(format!("Created {}", c.key))))
            });
        }
        if act != Act::None {
            self.new_card = None;
        }
    }
}

/// The drawer's top line; true when Close was clicked.
fn drawer_head(ui: &mut egui::Ui, model: &Model, card: &Card) -> bool {
    let p = palette(ui.ctx());
    let mut close = false;
    egui::Frame::new()
        .inner_margin(egui::Margin {
            left: 18,
            right: 12,
            top: 12,
            bottom: 0,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.set_min_height(28.0);
                ui.spacing_mut().item_spacing.x = 12.0;
                ui.label(kit::mono(&card.key, 13.0, p.gold_text));
                ui.label(
                    RichText::new(format!("Version {}", card.version))
                        .size(13.0)
                        .color(p.muted),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let x = egui::Button::new(RichText::new(icons::X).size(15.0).color(p.muted))
                        .frame(false)
                        .min_size(egui::vec2(28.0, 28.0));
                    close = ui.add(x).on_hover_text("Close").clicked();
                    if kit::link(ui, "Copy link", p.text).clicked() {
                        ui.ctx()
                            .copy_text(format!("keleustes://board/{}", card.key));
                    }
                    if kit::link(ui, "Events", p.text).clicked() {
                        model.go(crate::Screen::Events, Some(format!("card:{}", card.id)));
                    }
                    if !card.pr_url.is_empty()
                        && kit::link(ui, "Pull request", p.text)
                            .on_hover_text(&card.pr_url)
                            .clicked()
                    {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(&card.pr_url));
                    }
                });
            });
        });
    close
}

/// The drawer's bottom line: what is unsaved, Delete and Save. True when
/// the card was deleted.
fn drawer_foot(ui: &mut egui::Ui, model: &Model, d: &mut Drawer, card: &Card) -> bool {
    let p = palette(ui.ctx());
    let dirty = d.draft.dirty();
    if dirty && !d.draft.error.is_empty() {
        ui.add(egui::Label::new(RichText::new(&d.draft.error).size(13.0).color(p.red)).wrap());
        ui.add_space(8.0);
    }
    let (say, ready) = d.draft.foot(card);
    let mut gone = false;
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.set_height(HEIGHT);
        ui.spacing_mut().item_spacing.x = 12.0;
        if d.confirm_delete {
            let b = form::tall_button(&p, "Keep");
            if ui.add(b).clicked() {
                d.confirm_delete = false;
            }
            let b = egui::Button::new(weight("Delete card", 600.0).color(p.red))
                .fill(egui::Color32::TRANSPARENT)
                .stroke(egui::Stroke::new(1.0, p.red))
                .min_size(egui::vec2(0.0, HEIGHT));
            if ui.add(b).clicked() {
                let (id, v) = (card.id.clone(), card.version);
                model.act(move |m| async move {
                    m.core().delete_card(&id, v, OWNER).await?;
                    Ok(Some(Notice::Info("Card deleted".into())))
                });
                gone = true;
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(egui::Label::new("Delete this card?").truncate());
            });
            return;
        }
        let (fill, fg) = if ready {
            (p.gold, p.on_gold)
        } else {
            (p.panel, p.muted)
        };
        let b = egui::Button::new(weight("Save", 600.0).color(fg))
            .fill(fill)
            .stroke(egui::Stroke::new(1.0, if ready { p.gold } else { p.line }))
            .min_size(egui::vec2(76.0, HEIGHT));
        if ui.add_enabled(ready, b).clicked()
            && let Some((base, patch, slot)) = d.draft.begin()
        {
            let id = card.id.clone();
            model.act(move |m| async move {
                let r = m.core().update_card(&id, base, patch, OWNER).await;
                let kept = r.as_ref().map(Clone::clone).map_err(|e| format!("{e:#}"));
                *slot.lock().unwrap() = Some(kept);
                r?;
                Ok(Some(Notice::Info("Card saved".into())))
            });
        }
        if kit::link(ui, "Delete card", p.red).clicked() {
            d.confirm_delete = true;
        }
        if dirty && !d.draft.busy() && kit::link(ui, "Undo all", p.text).clicked() {
            d.draft.undo_all();
        }
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.add(egui::Label::new(RichText::new(say).size(13.0).color(p.muted)).wrap());
        });
    });
    gone
}

/// A session on a node that works on the card as it is saved.
fn session_spec(card: &Card) -> DispatchSpec {
    DispatchSpec {
        kind: "session".into(),
        repo: card.repo.clone(),
        branch: card.branch.clone(),
        prompt: domain::card_prompt(card),
        card_id: card.id.clone(),
        mode: "agent".into(),
        ..Default::default()
    }
}

fn send_ui(ui: &mut egui::Ui, model: &Model, d: &mut Drawer, card: &Card) {
    let snap = model.snapshot();
    let rc: Vec<(String, String)> = snap
        .nodes
        .iter()
        .filter(|n| {
            n.revoked_at.is_none()
                && snap.online.contains(&n.id)
                && n.host.capabilities.remote_control
        })
        .map(|n| {
            let c = &n.host.capabilities;
            let mut about = vec![n.name.clone(), n.host.os.clone()];
            if c.gh_authenticated {
                about.push("GitHub CLI signed in".into());
            }
            (n.id.clone(), about.join(" · "))
        })
        .collect();
    let none = rc.is_empty();
    if d.node
        .as_ref()
        .is_none_or(|n| !rc.iter().any(|(id, _)| id == n))
    {
        d.node = rc.first().map(|(id, _)| id.clone());
    }
    let mut node = d.node.clone().unwrap_or_default();
    let sent = form::block(ui, "Send to a node", |ui| {
        let label = icons::label(icons::TERMINAL_WINDOW, "Start session");
        form::with_button(ui, &label, 136.0, |ui, w| {
            Field::new("Node")
                .width(w)
                .hint("No node")
                .disabled_if(
                    none,
                    "No online node takes remote sessions. Start belai rc on a joined host.",
                )
                .select(ui, &mut node, &rc);
            !none
        })
    });
    d.node = Some(node.clone()).filter(|n| !n.is_empty());
    if sent {
        let card = card.clone();
        model.act(move |m| async move {
            let core = m.core();
            let dispatch = core.gateway()?.dispatch(&node, session_spec(&card)).await?;
            core.note_card_dispatch(&card, &node, &dispatch).await?;
            if matches!(card.status.as_str(), "triage" | "backlog" | "todo") {
                // Best effort: a concurrent edit just leaves the column as it is.
                let _ = core.move_card(&card.id, card.version, "doing", OWNER).await;
            }
            Ok(Some(Notice::Info(format!(
                "Sent {} to a session",
                card.key
            ))))
        });
    }
}

/// A lane's accent (the line under its header).
fn lane_color(p: &theme::Palette, status: &str) -> egui::Color32 {
    match status {
        "todo" => p.blue,
        "doing" => p.cyan,
        "review" => p.violet,
        "done" => p.green,
        "blocked" => p.red,
        _ => p.muted,
    }
}

/// Priority colour: higher is more urgent.
fn priority_color(p: &theme::Palette, prio: i32) -> egui::Color32 {
    match prio {
        2.. => p.red,
        1 => p.amber,
        _ => p.muted,
    }
}

/// A title link in the text colour.
fn bits_link(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let p = palette(ui.ctx());
    ui.add(
        egui::Label::new(RichText::new(text).size(13.0).color(p.text))
            .truncate()
            .sense(egui::Sense::click()),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn move_act(model: &Model, c: &Card, to: &'static str) {
    let (id, v) = (c.id.clone(), c.version);
    model.act(move |m| async move {
        m.core().move_card(&id, v, to, OWNER).await?;
        Ok(None)
    });
}

fn set_priority(model: &Model, c: &Card, to: i32) {
    let (id, v) = (c.id.clone(), c.version);
    model.act(move |m| async move {
        let p = CardPatch {
            priority: Some(to),
            ..Default::default()
        };
        m.core().update_card(&id, v, p, OWNER).await?;
        Ok(None)
    });
}

fn dismiss_act(model: &Model, c: &Card) {
    let (id, v) = (c.id.clone(), c.version);
    model.act(move |m| async move {
        m.core().dismiss_card(&id, v, "", OWNER).await?;
        Ok(None)
    });
}

/// The right rail when no card is open: what waits on you on the board.
fn right_rail(ui: &mut egui::Ui, cards: &[Card]) -> Option<Card> {
    let p = palette(ui.ctx());
    let now = kls_store::now_ms();
    let mut open = None;
    egui::Frame::new().inner_margin(12).show(ui, |ui| {
        ui.label(kit::caps(
            &icons::label(icons::BELL, "Waiting on you"),
            p.gold_text,
        ));
        let groups: [(&str, &str, Vec<&Card>); 3] = [
            (
                icons::HAND_PALM,
                "Held",
                cards.iter().filter(|c| domain::cards::is_held(c)).collect(),
            ),
            (
                icons::LOCK_SIMPLE,
                "Claims lapsed",
                cards
                    .iter()
                    .filter(|c| domain::cards::claim(c).lapsed(now))
                    .collect(),
            ),
            (
                icons::EYE,
                "In review",
                cards.iter().filter(|c| c.status == "review").collect(),
            ),
        ];
        let mut any = false;
        for (icon, label, rows) in groups {
            if rows.is_empty() {
                continue;
            }
            any = true;
            ui.add_space(6.0);
            ui.label(
                RichText::new(icons::label(icon, &format!("{label} {}", rows.len()))).strong(),
            );
            for c in rows.into_iter().take(8) {
                if bits_link(ui, &format!("{} {}", c.key, c.title)).clicked() {
                    open = Some(c.clone());
                }
            }
        }
        if !any {
            ui.label(RichText::new(icons::label(icons::CHECK_CIRCLE, "Nothing")).color(p.muted));
        }
    });
    open
}

/// A done card's class (done-card classification), or Classify.
fn classify_line(ui: &mut egui::Ui, model: &Model, card: &Card) {
    use kls_core::classify;
    let p = palette(ui.ctx());
    if card.status != "done" || card.pr_url.trim().is_empty() {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(kit::caps(&icons::label(icons::SPARKLE, "Class"), p.muted));
        match classify::class_of(card) {
            Some(c) => {
                kit::chip(ui, &c.tag, p.violet).on_hover_text(format!(
                    "{:.0}% · {} {} · node {} · {}",
                    c.confidence * 100.0,
                    c.provider,
                    c.model,
                    c.node_id,
                    c.origin
                ));
            }
            None if classify::eligible(card) => {
                if kit::ghost_button(ui, &icons::label(icons::SPARKLE, "Classify"))
                    .on_hover_text("Ask a node's model which kind of change this is")
                    .clicked()
                {
                    let id = card.id.clone();
                    model.act(move |m| async move {
                        let out = m.core().classify_card(&id, OWNER).await?;
                        Ok(Some(Notice::Info(match out {
                            classify::Outcome::Classified(c) => format!("Classified {}", c.tag),
                            classify::Outcome::Undecided { .. } => "Unsure; left as is".into(),
                            _ => "Nothing to do".into(),
                        })))
                    });
                }
            }
            None => {
                ui.label(RichText::new("labelled").color(p.muted));
            }
        }
    });
}

/// By-hand estimate of a card (governance `kls_core::estimates`).
pub(crate) fn estimate_line(ui: &mut egui::Ui, e: &kls_core::estimates::Estimate) {
    let p = palette(ui.ctx());
    if e.by_hand_hours <= 0.0 && e.model_cost.is_none() {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(kit::caps(&icons::label(icons::COINS, "Estimate"), p.muted));
        ui.label(format!("{:.0} h by hand", e.by_hand_hours));
        if e.by_hand_value > 0.0 {
            ui.label(RichText::new(format!("${:.0}", e.by_hand_value)).color(p.muted));
        }
        if let Some(c) = e.model_cost {
            ui.label(RichText::new(format!("model ${c:.2}")).color(p.muted));
        }
        if let Some(r) = e.return_on_total {
            ui.label(RichText::new(format!("return {r:.1}×")).color(p.green));
        }
    })
    .response
    .on_hover_text(e.inputs.sources.join(", "));
}

/// The icon for a board status column.
pub fn status_icon(s: &str) -> &'static str {
    match s {
        "triage" => icons::FUNNEL,
        "backlog" => icons::TRAY,
        "todo" => icons::LIST_CHECKS,
        "blocked" => icons::PROHIBIT,
        "doing" => icons::PLAY,
        "review" => icons::EYE,
        "done" => icons::CHECK_CIRCLE,
        _ => icons::CIRCLE,
    }
}

pub fn title_case(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(key: &str, title: &str, prio: i32, updated: i64) -> Card {
        Card {
            key: key.into(),
            title: title.into(),
            priority: prio,
            updated_at: updated,
            labels: vec!["bug".into()],
            assignee: "ana".into(),
            repo: "acme/api".into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_session_works_on_the_saved_card() {
        let mut c = card("K-1", "Alpha", 1, 30);
        c.id = "c1".into();
        c.branch = "fix/a".into();
        let s = session_spec(&c);
        assert_eq!((s.kind.as_str(), s.mode.as_str()), ("session", "agent"));
        assert_eq!((s.repo.as_str(), s.branch.as_str()), ("acme/api", "fix/a"));
        assert_eq!(s.card_id, "c1");
        assert_eq!(
            s.prompt,
            "Work on board card K-1: Alpha\n\nLabels: bug".to_string()
        );
        assert!(s.cwd.is_empty() && s.model.is_empty());
    }

    #[test]
    fn filters_and_sort() {
        let a = card("K-1", "Alpha", 1, 30);
        let mut b = card("K-2", "beta login", 3, 10);
        b.labels = vec!["ui".into()];
        b.assignee = String::new();
        let c = card("K-3", "Gamma", -1, 20);
        let all = [&a, &b, &c];

        let f = Filters {
            label: "bug".into(),
            ..Default::default()
        };
        assert_eq!(all.iter().filter(|x| f.matches(x)).count(), 2);
        let f = Filters {
            text: "LOGIN".into(),
            ..Default::default()
        };
        assert!(f.matches(&b) && !f.matches(&a));
        let f = Filters {
            assignee: "ana".into(),
            repo: "acme/api".into(),
            ..Default::default()
        };
        assert_eq!(all.iter().filter(|x| f.matches(x)).count(), 2);

        let mut v = all.to_vec();
        sort_cards(&mut v, SortKey::Priority, true);
        assert_eq!(
            v.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(),
            ["K-2", "K-1", "K-3"]
        );
        sort_cards(&mut v, SortKey::Updated, false);
        assert_eq!(
            v.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(),
            ["K-2", "K-3", "K-1"]
        );
        sort_cards(&mut v, SortKey::Title, false);
        assert_eq!(v[0].title, "Alpha");
        assert_eq!(title_case("review"), "Review");
    }
}
