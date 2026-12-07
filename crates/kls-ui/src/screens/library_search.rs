//! Library › Discover: search public sources without credentials, preview
//! the conversion, review the flags and import with provenance
//! (`docs/gaps/library-search.md` §5). Owner: library search workstream.
//!
//! Nothing fetched is executed or installed from here: import stores the
//! item (hooks and MCP stdio servers are stored only).

use crate::fmt;
use crate::icons;
use crate::kit;
use crate::kit::dialog::{self, Act, Dialog, Foot};
use crate::kit::field::{self, Field, Sep, weight};
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::theme;
use egui::{Align, Color32, Layout, Margin, RichText, Stroke, Ui, vec2};
use egui_extras::{Column, TableBuilder};
use kls_core::libsearch::kls_libsearch::catalogue::Tap;
use kls_core::libsearch::kls_libsearch::{
    Class, Converted, Ecosystem, Flag, GhApi, Hit, ItemType, LicenceClass, LicencePolicy, Locator,
    Mode, NoteKind, Query, Trust, fetch,
};
use kls_core::libsearch::{self as ls, Ack, Preview, SearchResult, Status};
use kls_core::vault;
use kls_store::libsearch::{BundleEntry, Provenance, UpdateState};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const READY: bool = true;

const DEBOUNCE: Duration = Duration::from_millis(300);
const FILTER_W: f32 = 220.0;
const PREVIEW_W: f32 = 340.0;
/// The least width of the results table, with its column gaps.
const RESULTS_W: f32 = 562.0;
const GAP: f32 = 16.0;

pub fn type_icon(t: ItemType) -> &'static str {
    match t {
        ItemType::Agent => icons::ROBOT,
        ItemType::Skill => icons::SPARKLE,
        ItemType::Command => icons::TERMINAL,
        ItemType::Hook => icons::LIGHTNING,
        ItemType::Mcp => icons::PLUG,
        ItemType::Prompt => icons::SCROLL,
    }
}

fn kind_icon(kind: &str) -> &'static str {
    ItemType::parse(kind).map(type_icon).unwrap_or(icons::BOOKS)
}

fn flag_icon(f: &Flag) -> &'static str {
    match f {
        Flag::RunsCode => icons::LIGHTNING,
        Flag::ShellExpansion | Flag::PipeToShell => icons::TERMINAL,
        Flag::FileInclude => icons::FILE_TEXT,
        Flag::RemoteUrl(_) => icons::GLOBE,
        Flag::HiddenText => icons::EYE_SLASH,
        Flag::SecretLike => icons::KEY,
        Flag::PromptInjection => icons::WARNING_OCTAGON,
        Flag::LongBase64 => icons::CODE,
        Flag::Upstream(_) => icons::SEAL_WARNING,
        Flag::ProtocolMismatch => icons::PLUGS_CONNECTED,
        Flag::FilesNotCarried(_) => icons::FOLDER,
        Flag::NeedsProgram(_) => icons::CPU,
        Flag::LicenceUnknown | Flag::LicenceRestricted(_) => icons::LOCK_SIMPLE,
        Flag::Refused(_) => icons::PROHIBIT,
    }
}

/// A scan flag in plain words.
fn flag_text(f: &Flag) -> String {
    match f {
        Flag::RunsCode => "It runs commands on the node".into(),
        Flag::ShellExpansion => "Using it runs shell commands written in its text".into(),
        Flag::FileInclude => "It puts files from the node into its prompt".into(),
        Flag::PipeToShell => "It pipes a download into a shell".into(),
        Flag::RemoteUrl(host) => format!("It contacts {host}"),
        Flag::HiddenText => "It had hidden characters, which were removed".into(),
        Flag::SecretLike => "It contains text that looks like a key or password".into(),
        Flag::PromptInjection => {
            "It has text that may try to override an agent's instructions".into()
        }
        Flag::LongBase64 => "It contains a long block of encoded data".into(),
        Flag::Upstream(why) => format!("Its source warns about it: {why}"),
        Flag::ProtocolMismatch => {
            "It was written for another tool and converted, so it may behave differently".into()
        }
        Flag::FilesNotCarried(1) => "1 file is not carried over".into(),
        Flag::FilesNotCarried(n) => format!("{n} files are not carried over"),
        Flag::NeedsProgram(p) => format!("It needs {p} on the node"),
        Flag::LicenceUnknown => "Its licence is unknown".into(),
        Flag::LicenceRestricted(l) => format!("Its licence is {l}, which sets terms on its use"),
        Flag::Refused(why) => format!("Refused: {why}"),
    }
}

fn licence_flag(f: &Flag) -> bool {
    matches!(f, Flag::LicenceUnknown | Flag::LicenceRestricted(_))
}

/// What the converter left out, at most eight names.
fn dropped_text(c: &Converted) -> Option<String> {
    let all: Vec<&str> = c
        .notes
        .iter()
        .filter(|n| n.kind == NoteKind::Dropped)
        .map(|n| n.field.as_str())
        .collect();
    let shown = all.iter().take(8).copied().collect::<Vec<_>>().join(", ");
    match all.len() {
        0 => None,
        n if n > 8 => Some(format!("Not carried over: {shown} and {} more", n - 8)),
        _ => Some(format!("Not carried over: {shown}")),
    }
}

fn trust_label(t: Trust) -> &'static str {
    match t {
        Trust::Official => "Official",
        Trust::Trusted => "Trusted",
        Trust::Community => "Community",
    }
}

fn compact(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.1}k", n as f64 / 1e3).replace(".0k", "k"),
        _ => format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M"),
    }
}

fn short_sha(s: &str) -> String {
    s.chars().take(7).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Source,
    Converted,
    Diff,
    Notes,
    Files,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Results,
    Imported,
}

/// The review dialog's state.
#[derive(Default)]
struct Review {
    ticks: BTreeSet<String>,
    /// One tick for the licence: its scan flag and `Ack::licence`.
    licence: bool,
    rename: String,
}

impl Review {
    fn needs_licence(c: &Converted) -> bool {
        c.licence.needs_ack() || c.flags.iter().any(licence_flag)
    }

    /// How many boxes are still empty.
    fn left(&self, c: &Converted) -> usize {
        let flags = c
            .review_flags()
            .into_iter()
            .filter(|f| !licence_flag(f) && !self.ticks.contains(&f.key()))
            .count();
        flags + usize::from(Self::needs_licence(c) && !self.licence)
    }

    /// What holds the import back, or that nothing does, and whether it can go.
    fn say(&self, c: &Converted, update: bool, stopped: bool) -> (String, bool) {
        let name = self.rename.trim();
        if stopped {
            ("The factory is stopped".into(), false)
        } else if name.is_empty() {
            ("Give it a name".into(), false)
        } else if !vault::valid_name(name) {
            ("Change the name to continue".into(), false)
        } else {
            match self.left(c) {
                0 if update => ("Ready to update".into(), true),
                0 => ("Ready to import".into(), true),
                n => (format!("{n} left to check"), false),
            }
        }
    }

    fn ack(&self, c: &Converted) -> Ack {
        Ack {
            flags: c.review_flags().into_iter().cloned().collect(),
            licence: c.licence.needs_ack() && self.licence,
            rename: Some(self.rename.trim().to_string()).filter(|n| *n != c.name),
        }
    }
}

/// The document with another name in it. The library refuses an item whose
/// document is named differently. `None` when the text holds no name.
fn renamed_doc(c: &Converted, name: &str) -> Option<String> {
    let text = c.doc_text();
    if matches!(c.target.kind(), "hook" | "mcp") {
        let mut v: serde_json::Value = serde_json::from_str(&text).ok()?;
        v.as_object_mut()?.insert("name".into(), name.into());
        return Some(v.to_string());
    }
    let head = text.strip_prefix("---\n")?;
    let end = head.find("\n---")?;
    let at = if head.starts_with("name:") {
        0
    } else {
        head[..end].find("\nname:")? + 1
    };
    let stop = at + head[at..].find('\n')?;
    Some(format!("---\n{}name: {name}{}", &head[..at], &head[stop..]))
}

/// Where the import lands. Another name is looked up only when it is saved.
fn saved_as(existing: Option<i64>, renamed: bool) -> String {
    match existing {
        _ if renamed => "A new version if that name exists, or a new item".into(),
        Some(v) => format!("Existing item, version {}", v + 1),
        None => "New item, version 1".into(),
    }
}

type BundleLoader = ((String, i64), Loader<Vec<BundleEntry>>);

type Slot<T> = Arc<Mutex<Option<Result<T, String>>>>;

/// A signed-in local `gh`, budgeted by kls-forge (WP8 boost).
struct GhBoost {
    svc: Arc<kls_forge::service::Service>,
    quota: Mutex<Option<(i64, i64)>>,
}

#[async_trait::async_trait]
impl GhApi for GhBoost {
    async fn get_json(&self, path: &str, class: Class) -> anyhow::Result<serde_json::Value> {
        let caller = match class {
            Class::User => kls_forge::service::USER,
            Class::Background => "poller",
        };
        let v = self.svc.client().await?.get_json(path, caller).await?;
        if let Ok(q) = self.svc.quota().await
            && let Some(c) = q.core
        {
            *self.quota.lock().unwrap() = Some((c.remaining, c.limit));
        }
        Ok(v)
    }

    fn quota(&self) -> Option<(i64, i64)> {
        *self.quota.lock().unwrap()
    }
}

pub struct Discover {
    query: Arc<Mutex<Query>>,
    text: String,
    types: BTreeSet<ItemType>,
    ecos: BTreeSet<Ecosystem>,
    off_sources: BTreeSet<String>,
    trust: BTreeSet<Trust>,
    licence: LicencePolicy,
    hide_flagged: bool,
    dirty_at: Option<Instant>,
    results: Loader<SearchResult>,
    status: Loader<Status>,
    origins: Loader<Vec<(Provenance, Option<UpdateState>)>>,
    selected: Option<Hit>,
    preview: Slot<Preview>,
    preview_key: Option<String>,
    tab: Tab,
    edit: String,
    edit_dirty: bool,
    edit_error: Option<String>,
    review: Option<Review>,
    view: View,
    show_sources: bool,
    /// Add a website index instead of a repository.
    add_site: bool,
    tap_spec: String,
    tap_globs: String,
    tap_type: Option<ItemType>,
    tap_eco: Option<Ecosystem>,
    well_known: String,
    opened: bool,
    bundle: Option<BundleLoader>,
}

impl Discover {
    pub fn new(model: &Model) -> Self {
        let query: Arc<Mutex<Query>> = Arc::default();
        let q2 = query.clone();
        Self {
            results: Loader::new(
                model,
                &[
                    "libsearch.refreshed",
                    "library.imported_from",
                    "libsearch.source_changed",
                ],
                move |core| {
                    let q = q2.lock().unwrap().clone();
                    async move { ls::search(&core, &q).await }
                },
            ),
            status: Loader::new(
                model,
                &["libsearch.", "factory.", "library.refused"],
                |core| async move { ls::status(&core).await },
            ),
            origins: Loader::new(model, &["library."], |core| async move {
                ls::origins(&core).await
            }),
            query,
            text: String::new(),
            types: BTreeSet::new(),
            ecos: BTreeSet::new(),
            off_sources: BTreeSet::new(),
            trust: BTreeSet::new(),
            licence: LicencePolicy::Any,
            hide_flagged: false,
            dirty_at: None,
            selected: None,
            preview: Arc::default(),
            preview_key: None,
            tab: Tab::Converted,
            edit: String::new(),
            edit_dirty: false,
            edit_error: None,
            review: None,
            view: View::Results,
            show_sources: false,
            add_site: false,
            tap_spec: String::new(),
            tap_globs: String::new(),
            tap_type: None,
            tap_eco: None,
            well_known: String::new(),
            opened: false,
            bundle: None,
        }
    }

    /// First open of the Library: background refresh of stale sources and
    /// an update check (never on start-up, never under the kill switch),
    /// and the gh boost when a local `gh` is signed in.
    fn on_open(&mut self, model: &Model) {
        if self.opened {
            return;
        }
        self.opened = true;
        let core = model.core().clone();
        model.rt.spawn(async move {
            let svc = kls_forge::service(&core);
            let gh: Option<Arc<dyn GhApi>> = if svc.local_auth().await.signed_in() {
                Some(Arc::new(GhBoost {
                    svc,
                    quota: Mutex::new(None),
                }))
            } else {
                None
            };
            let _ = ls::set_gh_api(&core, gh).await;
            if !ls::stopped(&core).await {
                if let Err(e) = ls::refresh_stale(&core).await {
                    tracing::debug!("library refresh: {e:#}");
                }
                let _ = ls::check_updates_as(&core, &ls::Actor::System).await;
            }
        });
    }

    fn mark_dirty(&mut self) {
        self.dirty_at = Some(Instant::now());
    }

    fn sync_query(&mut self, ctx: &egui::Context) {
        let Some(at) = self.dirty_at else {
            return;
        };
        let left = DEBOUNCE.saturating_sub(at.elapsed());
        if !left.is_zero() {
            ctx.request_repaint_after(left);
            return;
        }
        self.dirty_at = None;
        let status = self.status.get().and_then(Result::ok);
        let mut q = Query {
            text: self.text.trim().to_string(),
            types: self.types.iter().copied().collect(),
            ecosystems: self.ecos.iter().copied().collect(),
            trust: self.trust.iter().copied().collect(),
            licence: self.licence,
            hide_flagged: self.hide_flagged,
            limit: 300,
            ..Default::default()
        };
        if !self.off_sources.is_empty()
            && let Some(st) = status
        {
            q.sources = st
                .sources
                .iter()
                .filter(|s| !self.off_sources.contains(&s.id))
                .map(|s| s.id.clone())
                .collect();
        }
        *self.query.lock().unwrap() = q;
        self.results.reload();
    }

    /// Header actions while the Discover tab is open: ↻ Refresh, ◎ Sources.
    pub fn header_actions(&mut self, ui: &mut Ui, model: &Model) {
        let st = self.status.get().and_then(Result::ok);
        let stopped = st.as_ref().is_some_and(|s| s.stopped);
        let (on, all) = st
            .as_ref()
            .map(|s| (s.sources.iter().filter(|x| x.on).count(), s.sources.len()))
            .unwrap_or((0, 0));
        if kit::ghost_button(
            ui,
            &icons::label(icons::GLOBE, &format!("Sources {on}/{all}")),
        )
        .clicked()
        {
            self.show_sources = !self.show_sources;
        }
        let r = ui.add_enabled_ui(!stopped, |ui| {
            kit::ghost_button(ui, &icons::label(icons::ARROWS_CLOCKWISE, "Refresh"))
        });
        if r.inner.clicked() {
            model.act(|m| async move {
                let r = ls::refresh(m.core(), None).await?;
                Ok(Some(Notice::Info(format!(
                    "Refreshed {} · unchanged {} · failed {}",
                    r.refreshed,
                    r.not_modified,
                    r.failed.len()
                ))))
            });
        }
        let v = self.view;
        if kit::tab(
            ui,
            &icons::label(icons::GITHUB_LOGO, "Imported"),
            v == View::Imported,
        )
        .clicked()
        {
            self.view = if v == View::Imported {
                View::Results
            } else {
                View::Imported
            };
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, model: &Model) {
        self.on_open(model);
        self.sync_query(ui.ctx());
        let pal = theme::palette(ui.ctx());
        let status = self.status.get().and_then(Result::ok).unwrap_or_default();
        if status.stopped {
            egui::Frame::new()
                .fill(pal.red.gamma_multiply(0.15))
                .stroke(Stroke::new(1.0, pal.red))
                .inner_margin(Margin::symmetric(12, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(icons::label(icons::PROHIBIT, "Factory stopped"))
                            .color(pal.red)
                            .strong(),
                    )
                    .on_hover_text("Local index only · import and refresh off");
                });
            ui.add_space(8.0);
        }
        let result = self.results.get();
        self.search_row(ui, result.as_ref().and_then(|r| r.as_ref().ok()));
        ui.add_space(10.0);
        match self.view {
            View::Imported => self.imported_ui(ui, model),
            View::Results => self.three_columns(ui, model, &status, result),
        }
        self.review_ui(ui.ctx(), model, status.stopped);
        if self.show_sources {
            self.sources_ui(ui.ctx(), model, &status);
        }
    }

    /// Picks or drops a type pill. The ecosystem filter follows: the
    /// ecosystems that publish the picked types (`catalogue::ecosystems_for`),
    /// or all again when no type is picked.
    pub(crate) fn toggle_type(&mut self, t: ItemType) {
        if !self.types.remove(&t) {
            self.types.insert(t);
        }
        self.ecos = self
            .types
            .iter()
            .flat_map(|t| kls_core::libsearch::kls_libsearch::catalogue::ecosystems_for(*t))
            .collect();
        self.mark_dirty();
    }

    fn search_row(&mut self, ui: &mut Ui, res: Option<&SearchResult>) {
        let pal = theme::palette(ui.ctx());
        ui.horizontal_wrapped(|ui| {
            let r = Field::search("Search every source")
                .width(320.0)
                .text(ui, &mut self.text);
            if r.changed() {
                self.mark_dirty();
            }
            ui.add_space(8.0);
            for t in ItemType::ALL {
                let n = res
                    .and_then(|r| r.facets.types.get(&t).copied())
                    .unwrap_or(0);
                let on = self.types.contains(&t);
                if kit::pill(ui, &format!("{}  {}  {n}", type_icon(t), t.label()), on).clicked() {
                    self.toggle_type(t);
                }
            }
            if let Some(r) = res {
                if r.stopped {
                    ui.label(RichText::new(icons::label(icons::TRAY, "cached")).color(pal.muted))
                        .on_hover_text("Factory stopped: local index only");
                } else if !r.offline.is_empty() {
                    ui.label(RichText::new(icons::label(icons::TRAY, "offline")).color(pal.amber))
                        .on_hover_text(r.offline.join(", "));
                }
            }
        });
    }

    fn three_columns(
        &mut self,
        ui: &mut Ui,
        model: &Model,
        status: &Status,
        result: Option<Result<SearchResult, String>>,
    ) {
        let w = ui.available_width();
        let h = ui.available_height();
        let wide = w >= FILTER_W + PREVIEW_W + RESULTS_W + 2.0 * GAP;
        let res = match result {
            None => {
                ui.spinner();
                return;
            }
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
                return;
            }
            Some(Ok(r)) => r,
        };
        if wide {
            ui.horizontal_top(|ui| {
                let sx = ui.spacing().item_spacing.x;
                let mid = w - FILTER_W - PREVIEW_W - 2.0 * GAP;
                ui.allocate_ui_with_layout(vec2(FILTER_W, h), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(FILTER_W);
                    egui::ScrollArea::vertical()
                        .id_salt("ls_filters")
                        .show(ui, |ui| self.filters_ui(ui, &res, status));
                });
                ui.add_space(GAP - sx);
                ui.allocate_ui_with_layout(vec2(mid, h), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(mid);
                    self.results_ui(ui, model, &res);
                });
                ui.add_space(GAP - sx);
                ui.allocate_ui_with_layout(
                    vec2(PREVIEW_W, h),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(PREVIEW_W);
                        egui::ScrollArea::vertical()
                            .id_salt("ls_preview")
                            .show(ui, |ui| self.preview_ui(ui, model, status.stopped));
                    },
                );
            });
        } else {
            egui::ScrollArea::vertical()
                .id_salt("ls_stack")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    egui::CollapsingHeader::new(icons::label(icons::FUNNEL, "Filters"))
                        .default_open(false)
                        .show(ui, |ui| self.filters_ui(ui, &res, status));
                    self.results_ui(ui, model, &res);
                    ui.add_space(GAP);
                    self.preview_ui(ui, model, status.stopped);
                });
        }
    }

    fn filters_ui(&mut self, ui: &mut Ui, res: &SearchResult, status: &Status) {
        let pal = theme::palette(ui.ctx());
        let now = kls_store::now_ms();
        kit::card(ui).inner_margin(Margin::same(12)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(icons::label(icons::FUNNEL, "Filters")).strong());
            ui.add_space(6.0);
            ui.label(kit::caps("Ecosystem", pal.muted));
            let mut ecos: Vec<(Ecosystem, u64)> = res
                .facets
                .ecosystems
                .iter()
                .map(|(e, n)| (*e, *n))
                .collect();
            for e in &self.ecos {
                if !ecos.iter().any(|(x, _)| x == e) {
                    ecos.push((*e, 0));
                }
            }
            ecos.sort_by_key(|e| std::cmp::Reverse(e.1));
            let mut changed = false;
            for (e, n) in ecos {
                let mut on = self.ecos.is_empty() || self.ecos.contains(&e);
                ui.horizontal(|ui| {
                    let r = beside(ui, 40.0, |ui| {
                        Field::new(e.label()).salt("eco").check(ui, &mut on)
                    });
                    if r.changed() {
                        if self.ecos.is_empty() {
                            // From "all" to "all but this one".
                            self.ecos = res.facets.ecosystems.keys().copied().collect();
                        }
                        if on {
                            self.ecos.insert(e);
                        } else {
                            self.ecos.remove(&e);
                        }
                        changed = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(n.to_string()).color(pal.muted).monospace());
                    });
                });
            }
            ui.add_space(8.0);
            ui.label(kit::caps("Source", pal.muted));
            for s in status.sources.iter().filter(|s| s.on) {
                let mut on = !self.off_sources.contains(&s.id);
                ui.horizontal(|ui| {
                    // A no-break space keeps the icon on the name's first line.
                    let label = format!("{}\u{a0}{}", source_icon(s), s.label);
                    let r = beside(ui, 66.0, |ui| {
                        Field::new(&label).salt(&s.id).check(ui, &mut on)
                    });
                    if r.changed() {
                        if on {
                            self.off_sources.remove(&s.id);
                        } else {
                            self.off_sources.insert(s.id.clone());
                        }
                        changed = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        source_state_chip(ui, s, now);
                    });
                });
            }
            ui.add_space(8.0);
            let policies = [
                (LicencePolicy::Any, "Any"),
                (LicencePolicy::Permissive, "Permissive"),
                (LicencePolicy::KnownOnly, "Known"),
            ];
            changed |= Field::new("Licence")
                .select(ui, &mut self.licence, &policies)
                .changed();
            ui.add_space(8.0);
            ui.label(kit::caps("Trust", pal.muted));
            ui.vertical(|ui| {
                for t in Trust::ALL {
                    let mut on = self.trust.is_empty() || self.trust.contains(&t);
                    if Field::new(trust_label(t)).check(ui, &mut on).changed() {
                        if self.trust.is_empty() {
                            self.trust = Trust::ALL.into_iter().collect();
                        }
                        if on {
                            self.trust.insert(t);
                        } else {
                            self.trust.remove(&t);
                        }
                        if self.trust.len() == Trust::ALL.len() {
                            self.trust.clear();
                        }
                        changed = true;
                    }
                }
            });
            ui.add_space(8.0);
            changed |= Field::new("Hide flagged")
                .switch(ui, &mut self.hide_flagged)
                .changed();
            ui.add_space(8.0);
            field::help_line(ui, &budget_text(status, now), pal.muted);
            if changed {
                self.mark_dirty();
            }
        });
    }

    fn results_ui(&mut self, ui: &mut Ui, model: &Model, res: &SearchResult) {
        let pal = theme::palette(ui.ctx());
        let now = kls_store::now_ms();
        let mut picked: Option<Hit> = None;
        kit::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::Frame::new()
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.label(RichText::new(format!("Results {}", res.hits.len())).strong());
                });
            if res.hits.is_empty() {
                egui::Frame::new()
                    .inner_margin(Margin::same(16))
                    .show(ui, |ui| {
                        ui.weak(icons::label(icons::MAGNIFYING_GLASS, "No results"));
                    });
                return;
            }
            let sel = self.selected.as_ref().map(Hit::id);
            let max_h = ui.available_height().max(240.0);
            TableBuilder::new(ui)
                .id_salt("ls_results")
                .striped(false)
                .resizable(true)
                .sense(egui::Sense::click())
                .max_scroll_height(max_h)
                .column(Column::remainder().at_least(120.0).clip(true))
                .column(Column::initial(34.0))
                .column(Column::initial(80.0).clip(true))
                .column(Column::initial(90.0).clip(true))
                .column(Column::initial(66.0).clip(true))
                .column(Column::initial(40.0))
                .column(Column::initial(50.0))
                .column(Column::initial(26.0))
                .header(30.0, |mut h| {
                    for t in ["Name", "Type", "Eco", "Source", "Lic", "★", "Upd", ""] {
                        h.col(|ui| {
                            kit::rule(ui);
                            kit::th(ui, t);
                        });
                    }
                })
                .body(|body| {
                    body.rows(32.0, res.hits.len(), |mut row| {
                        let h = &res.hits[row.index()];
                        row.set_selected(sel.as_deref() == Some(h.id().as_str()));
                        row.col(|ui| {
                            kit::rule(ui);
                            let r = ui
                                .add(egui::Label::new(RichText::new(&h.name).strong()).truncate());
                            if !h.description.is_empty() {
                                r.on_hover_text(&h.description);
                            }
                        });
                        row.col(|ui| {
                            kit::rule(ui);
                            ui.label(RichText::new(type_icon(h.item_type)).color(pal.gold_text))
                                .on_hover_text(h.item_type.label());
                        });
                        row.col(|ui| {
                            kit::rule(ui);
                            ui.label(RichText::new(h.ecosystem.label()).color(pal.muted));
                        });
                        row.col(|ui| {
                            kit::rule(ui);
                            let icon = if h.source.starts_with("gh:") {
                                icons::GITHUB_LOGO
                            } else {
                                icons::GLOBE
                            };
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!(
                                        "{icon} {}",
                                        h.source.trim_start_matches("gh:")
                                    ))
                                    .color(pal.muted),
                                )
                                .truncate(),
                            )
                            .on_hover_text(h.locator.short());
                        });
                        row.col(|ui| {
                            kit::rule(ui);
                            licence_label(ui, &h.licence.spdx, h.licence.class);
                        });
                        row.col(|ui| {
                            kit::rule(ui);
                            ui.label(
                                RichText::new(h.popularity.map(compact).unwrap_or("-".into()))
                                    .color(pal.muted),
                            );
                        });
                        row.col(|ui| {
                            kit::rule(ui);
                            let t = h.updated_at.map(|u| fmt::ago(now, u)).unwrap_or("-".into());
                            ui.label(RichText::new(t).color(pal.muted));
                        });
                        row.col(|ui| {
                            kit::rule(ui);
                            if h.flags.iter().any(Flag::refused) {
                                ui.label(RichText::new(icons::PROHIBIT).color(pal.red))
                                    .on_hover_text(flags_hover(&h.flags));
                            } else if !h.flags.is_empty() {
                                ui.label(RichText::new(icons::SHIELD_WARNING).color(pal.amber))
                                    .on_hover_text(flags_hover(&h.flags));
                            }
                        });
                        if row.response().clicked() {
                            picked = Some(h.clone());
                        }
                    });
                });
        });
        if let Some(h) = picked {
            self.open_preview(model, h);
        }
    }

    fn open_preview(&mut self, model: &Model, h: Hit) {
        let key = h.id();
        if self.preview_key.as_deref() == Some(&key) {
            return;
        }
        self.preview_key = Some(key);
        self.selected = Some(h.clone());
        self.edit_dirty = false;
        self.edit_error = None;
        self.tab = Tab::Converted;
        let slot = self.preview.clone();
        *slot.lock().unwrap() = None;
        let core = model.core().clone();
        let ctx = model.egui_ctx();
        model.rt.spawn(async move {
            let r = ls::preview(&core, &h).await.map_err(|e| format!("{e:#}"));
            *slot.lock().unwrap() = Some(r);
            ctx.request_repaint();
        });
    }

    fn open_update(&mut self, model: &Model, kind: String, id: String) {
        self.view = View::Results;
        self.preview_key = Some(format!("update:{kind}:{id}"));
        self.selected = None;
        self.edit_dirty = false;
        self.tab = Tab::Diff;
        let slot = self.preview.clone();
        *slot.lock().unwrap() = None;
        let core = model.core().clone();
        let ctx = model.egui_ctx();
        model.rt.spawn(async move {
            let r = ls::update_preview(&core, &kind, &id)
                .await
                .map_err(|e| format!("{e:#}"));
            *slot.lock().unwrap() = Some(r);
            ctx.request_repaint();
        });
    }

    /// `ls::node_convert`: belai's own conversion on a library node replaces
    /// the preview (refused and audited under the kill switch or with no
    /// node); the person reviews and imports it as usual.
    fn convert_on_node(&mut self, model: &Model, p: Preview, format: &'static str) {
        let slot = self.preview.clone();
        self.edit_dirty = false;
        self.edit_error = None;
        model.act(move |m| async move {
            let np = ls::node_convert(m.core(), &p, format).await?;
            let name = np.converted.name.clone();
            *slot.lock().unwrap() = Some(Ok(np));
            Ok(Some(Notice::Info(format!("Converted {name} on a node"))))
        });
    }

    fn preview_ui(&mut self, ui: &mut Ui, model: &Model, stopped: bool) {
        let pal = theme::palette(ui.ctx());
        kit::glow(ui).inner_margin(Margin::same(14)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if self.preview_key.is_none() {
                ui.label(
                    RichText::new(icons::label(icons::BOOK_OPEN, "No item selected"))
                        .color(pal.muted),
                );
                return;
            }
            let p = self.preview.lock().unwrap().clone();
            let p = match p {
                None => {
                    ui.spinner();
                    return;
                }
                Some(Err(e)) => {
                    let offline = e.contains("offline");
                    let icon = if offline { icons::TRAY } else { icons::WARNING };
                    let text = if offline { "not cached" } else { e.as_str() };
                    ui.colored_label(pal.red, icons::label(icon, text))
                        .on_hover_text(&e);
                    return;
                }
                Some(Ok(p)) => p,
            };
            self.preview_body(ui, model, p, stopped);
        });
    }

    fn preview_body(&mut self, ui: &mut Ui, model: &Model, mut p: Preview, stopped: bool) {
        let pal = theme::palette(ui.ctx());
        let c = &p.converted;
        let t = ItemType::parse(c.target.kind()).unwrap_or(p.hit.item_type);
        ui.label(
            RichText::new(icons::label(type_icon(t), &c.name))
                .size(18.0)
                .strong(),
        );
        ui.horizontal_wrapped(|ui| {
            let (ti, tc) = match p.hit.trust {
                Trust::Official => (icons::SEAL_CHECK, pal.green),
                Trust::Trusted => (icons::SEAL_CHECK, pal.cyan),
                Trust::Community => (icons::USERS, pal.muted),
            };
            kit::chip(ui, &icons::label(ti, trust_label(p.hit.trust)), tc);
            licence_chip(ui, &c.licence.spdx, c.licence.class);
            let at = c
                .upstream
                .commit
                .as_deref()
                .map(short_sha)
                .or(c.upstream.version.clone())
                .unwrap_or_default();
            if !at.is_empty() {
                kit::chip(ui, &icons::label(icons::GITHUB_LOGO, &at), pal.muted);
            }
            kit::chip(
                ui,
                &icons::label(icons::FINGERPRINT, &short_sha(&c.sha256)),
                pal.muted,
            )
            .on_hover_text(&c.sha256);
        });
        ui.label(
            RichText::new(p.hit.locator.short())
                .color(pal.muted)
                .size(12.0),
        );
        if let Locator::GitHub { path, .. } = &p.hit.locator
            && !path.is_empty()
        {
            ui.add(
                egui::Label::new(RichText::new(path).monospace().size(11.0).color(pal.muted))
                    .truncate(),
            );
        }
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            for (tab, label) in [
                (Tab::Source, icons::label(icons::FILE_TEXT, "Source")),
                (Tab::Converted, icons::label(icons::CODE, "Converted")),
                (Tab::Diff, icons::label(icons::GIT_DIFF, "Diff")),
                (
                    Tab::Notes,
                    icons::label(icons::NOTE, &format!("Notes {}", c.notes.len())),
                ),
                (
                    Tab::Files,
                    icons::label(
                        icons::FOLDER,
                        &format!("Files {}", c.files.len().max(p.fetched.files.len())),
                    ),
                ),
            ] {
                if kit::tab(ui, &label, self.tab == tab).clicked() {
                    self.tab = tab;
                }
            }
        });
        ui.add_space(6.0);
        if !self.edit_dirty {
            self.edit = c.doc_text();
        }
        let mono_frame = |ui: &mut Ui, add: &mut dyn FnMut(&mut Ui)| {
            egui::Frame::new()
                .fill(pal.bg)
                .stroke(Stroke::new(1.0, pal.line))
                .inner_margin(Margin::same(6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .id_salt("ls_doc")
                        .max_height(320.0)
                        .show(ui, add);
                });
        };
        match self.tab {
            Tab::Source => mono_frame(ui, &mut |ui: &mut Ui| {
                for (path, text) in &p.source_files {
                    ui.label(kit::caps(path, pal.gold_text));
                    ui.label(RichText::new(text).monospace().size(11.0));
                    ui.add_space(6.0);
                }
            }),
            Tab::Converted => {
                // Another item's text must not be one undo away.
                let changed = Field::bare("Converted text")
                    .salt(&self.preview_key)
                    .mono()
                    .area(ui, &mut self.edit, 12)
                    .changed();
                if changed {
                    self.edit_dirty = true;
                    let mut q = p.clone();
                    match ls::edit_converted(&mut q, &self.edit) {
                        Ok(()) => {
                            self.edit_error = None;
                            *self.preview.lock().unwrap() = Some(Ok(q.clone()));
                            p = q;
                        }
                        Err(e) => self.edit_error = Some(format!("{e:#}")),
                    }
                }
                if let Some(e) = &self.edit_error {
                    ui.colored_label(pal.red, icons::label(icons::WARNING, e));
                }
            }
            Tab::Diff => mono_frame(ui, &mut |ui: &mut Ui| match p.diff_base() {
                None => {
                    ui.label(
                        RichText::new(icons::label(icons::PLUS_CIRCLE, "New item"))
                            .color(pal.muted),
                    );
                }
                Some(base) => diff_ui(ui, base, &self.edit),
            }),
            Tab::Notes => {
                for n in &p.converted.notes {
                    let (icon, color) = match n.kind {
                        NoteKind::Warning => (icons::WARNING, pal.amber),
                        NoteKind::Dropped => (icons::MINUS, pal.muted),
                        NoteKind::Mapped => (icons::ARROW_RIGHT, pal.text),
                        NoteKind::Metadata => (icons::TAG, pal.muted),
                    };
                    let mut s = format!("{}  {}", n.kind.as_str(), n.field);
                    if !n.text.is_empty() {
                        s.push_str(&format!(" · {}", n.text));
                    }
                    ui.label(
                        RichText::new(icons::label(icon, &s))
                            .color(color)
                            .size(12.0),
                    );
                }
            }
            Tab::Files => {
                let c = &p.converted;
                if !c.files.is_empty() {
                    ui.label(kit::caps("Bundle", pal.muted));
                    for f in &c.files {
                        ui.label(
                            RichText::new(format!(
                                "{}  {}  {} B",
                                f.path,
                                short_sha(&f.sha256),
                                f.data.len()
                            ))
                            .monospace()
                            .size(11.0),
                        );
                    }
                }
                ui.label(kit::caps("Source", pal.muted));
                for f in &c.source_files {
                    let r = ui.add(
                        egui::Label::new(
                            RichText::new(format!("{}  {}", f.path, short_sha(&f.sha256)))
                                .monospace()
                                .size(11.0),
                        )
                        .sense(egui::Sense::click()),
                    );
                    if r.on_hover_text(&f.url).clicked() && !f.url.is_empty() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(&f.url));
                    }
                }
            }
        }
        ui.add_space(8.0);
        let c = &p.converted;
        for f in c
            .flags
            .iter()
            .filter(|f| !matches!(f, Flag::FilesNotCarried(_)))
        {
            let color = if f.refused() { pal.red } else { pal.amber };
            ui.label(
                RichText::new(icons::label(flag_icon(f), &flag_text(f)))
                    .color(color)
                    .size(12.0),
            );
        }
        not_carried_ui(ui, c);
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            let can = !stopped && self.edit_error.is_none();
            let label = if p.update_of.is_some() {
                icons::label(icons::ARROWS_CLOCKWISE, "Update")
            } else {
                icons::label(icons::DOWNLOAD_SIMPLE, "Import")
            };
            if ui
                .add_enabled_ui(can, |ui| theme::primary_button(ui, &label))
                .inner
                .on_disabled_hover_text(if stopped {
                    "Factory stopped"
                } else {
                    "Fix the converted text"
                })
                .clicked()
            {
                self.review = Some(Review {
                    rename: p.converted.name.clone(),
                    ..Default::default()
                });
            }
            // Formats only belai reads: convert on a node, then review.
            if let Some(format) = ls::node_format(&p)
                && ui
                    .add_enabled(
                        !stopped,
                        egui::Button::new(icons::label(icons::HARD_DRIVES, "Convert on node")),
                    )
                    .on_hover_text(format!("{format}: belai converts it"))
                    .on_disabled_hover_text("Factory stopped")
                    .clicked()
            {
                self.convert_on_node(model, p.clone(), format);
            }
            let url = p.hit.locator.web_url();
            if kit::ghost_button(ui, &icons::label(icons::ARROW_SQUARE_OUT, "Open"))
                .on_hover_text(&url)
                .clicked()
            {
                ui.ctx().open_url(egui::OpenUrl::new_tab(url));
            }
            if let (Locator::GitHub { owner, repo, .. }, Some(sha)) =
                (&p.hit.locator, p.converted.upstream.commit.clone())
                && kit::ghost_button(ui, &icons::label(icons::FINGERPRINT, "Pin"))
                    .on_hover_text(format!("Tap {owner}/{repo}@{}", short_sha(&sha)))
                    .clicked()
            {
                let spec = format!("{owner}/{repo}@{sha}");
                let ty = Some(p.hit.item_type);
                let eco = Some(p.hit.ecosystem);
                model.act(move |m| async move {
                    let id = ls::add_tap(m.core(), &spec, &[], ty, eco).await?;
                    Ok(Some(Notice::Info(format!("Pinned {id}"))))
                });
            }
        });
    }

    fn review_ui(&mut self, ctx: &egui::Context, model: &Model, stopped: bool) {
        let Some(rv) = &mut self.review else {
            return;
        };
        let Some(Ok(p)) = self.preview.lock().unwrap().clone() else {
            self.review = None;
            return;
        };
        let pal = theme::palette(ctx);
        let c = &p.converted;
        let t = ItemType::parse(c.target.kind()).unwrap_or(p.hit.item_type);
        let update = p.update_of.is_some();
        let (verb, icon) = if update {
            ("Update", icons::ARROWS_CLOCKWISE)
        } else {
            ("Import", icons::DOWNLOAD_SIMPLE)
        };
        let title = format!("{verb} {}", type_word(t));
        let act = Dialog::new("lib_review", icon, &title)
            .width(600.0)
            .show(ctx, |d| {
                let refused = c.refused();
                d.body(|ui| {
                    review_facts(ui, &p, rv.rename.trim() != c.name, t);
                    if let Some(r) = &refused {
                        ui.label(
                            RichText::new(icons::label(
                                icons::PROHIBIT,
                                &format!("It cannot be imported: {r}"),
                            ))
                            .color(pal.red),
                        );
                        return;
                    }
                    Field::new("Name")
                        .mono()
                        .error(super::library::name_error(&rv.rename))
                        .text(ui, &mut rv.rename);
                    if t == ItemType::Hook || c.flags.contains(&Flag::RunsCode) {
                        kit::inset(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(icons::WARNING).color(pal.amber));
                                ui.label(weight("This item runs code", 600.0).color(pal.text));
                            });
                            field::help_line(
                                ui,
                                "Importing stores it. Nothing runs until you install it on a node.",
                                pal.muted,
                            );
                        });
                    }
                    review_checks(ui, rv, c);
                    not_carried_ui(ui, c);
                });
                if refused.is_some() {
                    return d.foot(Foot::new("").cancel("Close"));
                }
                let (say, ready) = rv.say(c, update, stopped);
                d.foot(Foot::new(verb).icon(icon).say(say).ready(ready))
            });
        if act == Act::Go {
            let (mut p, ack) = (p.clone(), rv.ack(c));
            model.act(move |m| async move {
                if let Some(text) = ack
                    .rename
                    .as_deref()
                    .and_then(|n| renamed_doc(&p.converted, n))
                {
                    ls::edit_converted(&mut p, &text)?;
                }
                let (_, v) = ls::import(m.core(), &p, &ack).await?;
                Ok(Some(Notice::Info(format!(
                    "Imported {} v{v}",
                    ack.rename.as_deref().unwrap_or(&p.converted.name)
                ))))
            });
        }
        if matches!(act, Act::Go | Act::Close) {
            self.review = None;
        }
    }

    /// The form under the sources table: a GitHub repository or a website.
    fn add_source_ui(&mut self, ui: &mut Ui, model: &Model) {
        let pal = theme::palette(ui.ctx());
        ui.spacing_mut().item_spacing.y = field::GAP;
        ui.label(weight("Add a source", 600.0).size(15.0).color(pal.text));
        let from = [(false, "GitHub repository"), (true, "Website index")];
        Field::new("From").segments(ui, &mut self.add_site, &from);
        let add = icons::label(icons::PLUS, "Add source");
        if self.add_site {
            let url = self.well_known.trim().to_string();
            let bad = !url.is_empty() && fetch::https_host(&url).is_err();
            Field::new("Index address")
                .icon(icons::GLOBE)
                .mono()
                .hint("https://site/.well-known/skills/index.json")
                .error(if bad {
                    "Use an address that starts with https:// and has no port or user name."
                } else {
                    ""
                })
                .text(ui, &mut self.well_known);
            if dialog::plain_button(ui, &add, !url.is_empty() && !bad).clicked() {
                model.act(move |m| async move {
                    let id = ls::add_well_known(m.core(), &url).await?;
                    Ok(Some(Notice::Info(format!("Added {id}"))))
                });
                self.well_known.clear();
            }
            return;
        }
        let (spec, globs) = tap_request(&self.tap_spec, &self.tap_globs);
        let (bad_spec, bad_globs) = tap_errors(&spec, &globs);
        field::row(ui, 240.0, 2, |ui, i| {
            if i == 0 {
                Field::new("Repository")
                    .icon(icons::GITHUB_LOGO)
                    .mono()
                    .hint("owner/repo@ref")
                    .error(bad_spec)
                    .text(ui, &mut self.tap_spec);
            } else {
                Field::new("Only these paths")
                    .hint("All paths")
                    .error(bad_globs)
                    .tags_str(ui, &mut self.tap_globs, Sep::Space);
            }
        });
        let mut types = vec![(None, "Any")];
        types.extend(ItemType::ALL.map(|t| (Some(t), t.label())));
        let mut ecos = vec![(None, "Detect")];
        ecos.extend(Ecosystem::ALL.map(|e| (Some(e), e.label())));
        field::row(ui, 240.0, 2, |ui, i| {
            if i == 0 {
                Field::new("Type").select(ui, &mut self.tap_type, &types);
            } else {
                Field::new("Made for").select(ui, &mut self.tap_eco, &ecos);
            }
        });
        let ready = !spec.is_empty() && bad_spec.is_empty() && bad_globs.is_empty();
        if dialog::plain_button(ui, &add, ready).clicked() {
            // Read again: leaving the paths box this frame may have added one.
            let (spec, globs) = tap_request(&self.tap_spec, &self.tap_globs);
            let (ty, eco) = (self.tap_type, self.tap_eco);
            model.act(move |m| async move {
                let id = ls::add_tap(m.core(), &spec, &globs, ty, eco).await?;
                Ok(Some(Notice::Info(format!("Added {id}"))))
            });
            self.tap_spec.clear();
            self.tap_globs.clear();
        }
    }

    fn sources_ui(&mut self, ctx: &egui::Context, model: &Model, status: &Status) {
        let now = kls_store::now_ms();
        let act = Dialog::new("ls_sources", icons::GLOBE, "Sources")
            .width(860.0)
            .show(ctx, |d| {
                d.body(|ui| {
                    sources_table(ui, model, &status.sources, now);
                    kit::inset(ui, |ui| self.add_source_ui(ui, model));
                    let set = |key: &'static str, on: bool| {
                        model.act(move |m| async move {
                            ls::set_setting(m.core(), key, on).await?;
                            Ok(None)
                        });
                    };
                    let mut gh = status.gh_on;
                    if Field::new("Use gh for GitHub reads")
                        .help(format!(
                            "Uses the account gh is signed in to. {}",
                            budget_text(status, now)
                        ))
                        .disabled_if(
                            !status.gh_signed_in,
                            format!("gh is not signed in here. {}", budget_text(status, now)),
                        )
                        .switch(ui, &mut gh)
                        .changed()
                    {
                        set("gh", gh);
                    }
                    let (mut node_gh, mut skills) = (status.node_gh, status.skills_sh);
                    field::disclosure(
                        ui,
                        "ls_more",
                        ("More options", "Fewer options"),
                        node_gh || skills,
                        |ui| {
                            // WP8: a node's gh when this process has no path.
                            if Field::new("Use a node's gh when offline")
                                .help("Reads GitHub through a node when this computer cannot.")
                                .switch(ui, &mut node_gh)
                                .changed()
                            {
                                set("node_gh", node_gh);
                            }
                            if Field::new("Search skills.sh")
                                .help("Its API is not documented, so it may stop working.")
                                .switch(ui, &mut skills)
                                .changed()
                            {
                                set("skills_sh", skills);
                            }
                        },
                    );
                });
                let on = status.sources.iter().filter(|s| s.on).count();
                let say = format!("{on} of {} sources on", status.sources.len());
                d.foot(Foot::new("").say(say).cancel("Close"))
            });
        if act == Act::Close {
            self.show_sources = false;
        }
    }

    /// §5.3: imported items with their source and update state.
    fn imported_ui(&mut self, ui: &mut Ui, model: &Model) {
        let pal = theme::palette(ui.ctx());
        let now = kls_store::now_ms();
        let rows = match self.origins.get() {
            None => {
                ui.spinner();
                return;
            }
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
                return;
            }
            Some(Ok(r)) => r,
        };
        let stopped = self
            .status
            .get()
            .and_then(Result::ok)
            .is_some_and(|s| s.stopped);
        ui.horizontal(|ui| {
            if ui
                .add_enabled_ui(!stopped, |ui| {
                    kit::ghost_button(ui, &icons::label(icons::ARROWS_CLOCKWISE, "Check updates"))
                })
                .inner
                .clicked()
            {
                model.act(|m| async move {
                    let n = ls::check_updates(m.core()).await?;
                    Ok(Some(Notice::Info(format!("{n} behind"))))
                });
            }
        });
        ui.add_space(8.0);
        let mut open: Option<(String, String)> = None;
        kit::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if rows.is_empty() {
                kit::empty(ui, icons::GITHUB_LOGO, "Nothing imported");
                return;
            }
            TableBuilder::new(ui)
                .id_salt("ls_imported")
                .striped(false)
                .resizable(true)
                .column(Column::remainder().at_least(140.0).clip(true))
                .column(Column::initial(50.0))
                .column(Column::initial(70.0))
                .column(Column::initial(80.0))
                .column(Column::initial(200.0).clip(true))
                .column(Column::initial(140.0))
                .header(30.0, |mut h| {
                    for t in ["Item", "Type", "Version", "Saved", "Source", "Update"] {
                        h.col(|ui| {
                            kit::rule(ui);
                            kit::th(ui, t);
                        });
                    }
                })
                .body(|body| {
                    body.rows(32.0, rows.len(), |mut row| {
                        let (p, u) = &rows[row.index()];
                        row.col(|ui| {
                            kit::rule(ui);
                            ui.label(RichText::new(short_sha(&p.item_id)).monospace())
                                .on_hover_text(&p.item_id);
                        });
                        row.col(|ui| {
                            kit::rule(ui);
                            ui.label(RichText::new(kind_icon(&p.item_kind)).color(pal.gold_text));
                        });
                        row.col(|ui| {
                            kit::rule(ui);
                            ui.label(RichText::new(format!("v{}", p.version)).monospace());
                        });
                        row.col(|ui| {
                            kit::rule(ui);
                            ui.label(RichText::new(fmt::ago(now, p.reviewed_at)).color(pal.muted));
                        });
                        row.col(|ui| {
                            kit::rule(ui);
                            let lock = if p.licence.is_empty() {
                                format!(" {}?", icons::LOCK_SIMPLE)
                            } else {
                                String::new()
                            };
                            let r = ui.add(
                                egui::Label::new(format!(
                                    "{} {}@{}{lock}",
                                    icons::GITHUB_LOGO,
                                    p.source.trim_start_matches("gh:"),
                                    p.short_ref()
                                ))
                                .truncate()
                                .sense(egui::Sense::click()),
                            );
                            let url = p.urls().first().cloned().unwrap_or_default();
                            if r.on_hover_text(&url).clicked() && !url.is_empty() {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                            }
                        });
                        row.col(|ui| {
                            kit::rule(ui);
                            match u.as_ref().map(|u| u.state.as_str()) {
                                Some("behind") => {
                                    let latest = u
                                        .as_ref()
                                        .map(|u| {
                                            if u.latest_commit.is_empty() {
                                                u.latest_version.clone()
                                            } else {
                                                short_sha(&u.latest_commit)
                                            }
                                        })
                                        .unwrap_or_default();
                                    if kit::link(
                                        ui,
                                        &icons::label(
                                            icons::ARROWS_CLOCKWISE,
                                            &format!("behind ({latest})"),
                                        ),
                                        pal.amber,
                                    )
                                    .clicked()
                                    {
                                        open = Some((p.item_kind.clone(), p.item_id.clone()));
                                    }
                                }
                                Some("current") => {
                                    ui.label(RichText::new(icons::CHECK).color(pal.green));
                                }
                                Some("gone") => {
                                    ui.label(
                                        RichText::new(icons::label(icons::X_CIRCLE, "gone"))
                                            .color(pal.red),
                                    );
                                }
                                Some("error") => {
                                    ui.label(RichText::new(icons::WARNING).color(pal.amber));
                                }
                                _ => {
                                    ui.label(RichText::new("-").color(pal.muted));
                                }
                            }
                        });
                    });
                });
        });
        if let Some((k, id)) = open {
            self.open_update(model, k, id);
        }
    }

    // ---- hooks used by the Library editor -----------------------------------------

    /// The editor header chip `⎇ owner/repo@sha7 ⌗ hash7` (opens the
    /// source URL), when the item was imported.
    pub fn origin_chip(&self, ui: &mut Ui, kind: &str, id: &str) {
        if id.is_empty() {
            return;
        }
        let Some(Ok(rows)) = self.origins.get() else {
            return;
        };
        let Some((p, _)) = rows
            .iter()
            .find(|(p, _)| p.item_id == id && p.item_kind == kind)
        else {
            return;
        };
        let pal = theme::palette(ui.ctx());
        let text = format!(
            "{} {}@{}  {} {}",
            icons::GITHUB_LOGO,
            p.source.trim_start_matches("gh:"),
            p.short_ref(),
            icons::FINGERPRINT,
            short_sha(&p.doc_sha256)
        );
        let url = p.urls().first().cloned().unwrap_or_default();
        let r = kit::chip(ui, &text, pal.muted);
        let r = ui
            .interact(r.rect, r.id.with("origin"), egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(format!("{} · {}", icons::ARROW_SQUARE_OUT, url));
        if r.clicked() && !url.is_empty() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
    }

    /// A hook's bundle files (path, size, hash) for the open version.
    pub fn bundle_ui(&mut self, ui: &mut Ui, model: &Model, id: &str, version: i64) {
        if id.is_empty() || version <= 0 {
            return;
        }
        let key = (id.to_string(), version);
        if self.bundle.as_ref().is_none_or(|(k, _)| *k != key) {
            let (item, v) = key.clone();
            let l = Loader::new(model, &["library."], move |core| {
                let item = item.clone();
                async move { core.store().bundle_files(&item, v).await }
            });
            self.bundle = Some((key, l));
        }
        let Some(Ok(files)) = self.bundle.as_ref().and_then(|(_, l)| l.get()) else {
            return;
        };
        let pal = theme::palette(ui.ctx());
        ui.add_space(6.0);
        ui.label(
            RichText::new(icons::label(
                icons::FOLDER,
                &format!("Files {}", files.len()),
            ))
            .size(12.0)
            .color(pal.muted),
        )
        .on_hover_text("Stored, not installed");
        for f in &files {
            ui.label(
                RichText::new(format!(
                    "{}  {} B  {}",
                    f.path,
                    f.size_bytes,
                    short_sha(&f.sha256)
                ))
                .monospace()
                .size(11.0),
            );
        }
    }
}

/// A row's first part, leaving `right` for what sits at its end.
fn beside<R>(ui: &mut Ui, right: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.scope(|ui| {
        ui.set_max_width((ui.available_width() - right).max(60.0));
        add(ui)
    })
    .inner
}

fn source_icon(s: &ls::SourceView) -> &'static str {
    if s.id.starts_with("gh:") {
        icons::GITHUB_LOGO
    } else if s.types == [ItemType::Mcp] {
        icons::PLUG
    } else {
        icons::GLOBE
    }
}

fn type_word(t: ItemType) -> String {
    match t {
        ItemType::Mcp => "MCP server".into(),
        t => t.label().to_lowercase(),
    }
}

/// "12 min", for a time still to come.
fn wait_text(ms: i64) -> String {
    match (ms.max(0) + 59_999) / 60_000 {
        0 | 1 => "1 min".into(),
        m if m < 120 => format!("{m} min"),
        m => format!("{} h", m / 60),
    }
}

fn mode_word(m: Mode) -> &'static str {
    match m {
        Mode::Indexed => "Indexed",
        Mode::Remote => "Live",
        Mode::Both => "Indexed and live",
    }
}

fn types_word(types: &[ItemType]) -> String {
    if types.is_empty() || ItemType::ALL.iter().all(|t| types.contains(t)) {
        return "Any".into();
    }
    let l: Vec<&str> = types.iter().map(|t| t.label()).collect();
    l.join(", ")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Good,
    Warn,
    Idle,
}

/// A source's state in words.
fn source_status(s: &ls::SourceView, now: i64) -> (Tone, String) {
    let Some(st) = s.state.as_ref().filter(|_| s.mode.indexed()) else {
        return if s.mode.indexed() {
            (Tone::Idle, "Never refreshed".into())
        } else if s.offline_at.is_some() {
            (Tone::Warn, "Offline".into())
        } else if !s.on {
            (Tone::Idle, "Off".into())
        } else {
            (Tone::Good, "Asked on each search".into())
        };
    };
    if let Some(p) = st.parked_until.filter(|p| *p > now) {
        let text = format!("Rate limited, retries in {}", wait_text(p - now));
        return (Tone::Warn, text);
    }
    if let Some(e) = &st.error {
        let kept = match st.ok_at.filter(|_| st.items > 0) {
            Some(at) => format!("Using a copy from {}. ", fmt::ago(now, at)),
            None => String::new(),
        };
        return (Tone::Warn, format!("{kept}Last refresh failed: {e}"));
    }
    let Some(at) = st.refreshed_at else {
        return (Tone::Idle, "Never refreshed".into());
    };
    let commit = st
        .commit
        .as_deref()
        .map(|c| format!(" at {}", short_sha(c)))
        .unwrap_or_default();
    (
        Tone::Good,
        format!("Refreshed {}{commit}", fmt::ago(now, at)),
    )
}

fn sources_table(ui: &mut Ui, model: &Model, sources: &[ls::SourceView], now: i64) {
    let pal = theme::palette(ui.ctx());
    let cell = |ui: &mut Ui, text: RichText| {
        kit::rule(ui);
        ui.add(egui::Label::new(text).truncate());
    };
    kit::table_frame(ui)
        .inner_margin(Margin::symmetric(12, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            TableBuilder::new(ui)
                .id_salt("ls_sources")
                .striped(false)
                .max_scroll_height(280.0)
                .column(Column::initial(190.0).clip(true))
                .column(Column::initial(110.0).clip(true))
                .column(Column::initial(130.0).clip(true))
                .column(Column::initial(50.0).clip(true))
                .column(Column::remainder().at_least(120.0).clip(true))
                .column(Column::exact(44.0))
                .column(Column::exact(36.0))
                .header(30.0, |mut h| {
                    for t in ["Source", "Types", "Mode", "Items", "Status", "On", ""] {
                        h.col(|ui| {
                            kit::rule(ui);
                            kit::th(ui, t);
                        });
                    }
                })
                .body(|body| {
                    body.rows(40.0, sources.len(), |mut row| {
                        let s = &sources[row.index()];
                        row.col(|ui| {
                            let gh = if s.needs_gh { " (needs gh)" } else { "" };
                            let t = format!("{} {}{gh}", source_icon(s), s.label);
                            cell(ui, RichText::new(t).color(pal.text));
                        });
                        row.col(|ui| cell(ui, RichText::new(types_word(&s.types))));
                        row.col(|ui| cell(ui, RichText::new(mode_word(s.mode))));
                        row.col(|ui| {
                            let n = s.state.as_ref().map(|st| compact(st.items.max(0) as u64));
                            cell(ui, RichText::new(n.unwrap_or_default()).monospace());
                        });
                        row.col(|ui| {
                            let (tone, text) = source_status(s, now);
                            let (icon, c) = match tone {
                                Tone::Good => (icons::CHECK_CIRCLE, pal.green),
                                Tone::Warn => (icons::WARNING, pal.amber),
                                Tone::Idle => (icons::MINUS, pal.muted),
                            };
                            cell(ui, RichText::new(format!("{icon} {text}")).color(c));
                        });
                        row.col(|ui| {
                            kit::rule(ui);
                            let mut on = s.on;
                            if Field::bare(format!("Use {}", s.label))
                                .salt(&s.id)
                                .width(36.0)
                                .switch(ui, &mut on)
                                .changed()
                            {
                                let id = s.id.clone();
                                model.act(move |m| async move {
                                    ls::set_source(m.core(), &id, on).await?;
                                    Ok(None)
                                });
                            }
                        });
                        row.col(|ui| {
                            kit::rule(ui);
                            if matches!(s.kind.as_str(), "tap" | "well_known")
                                && kit::ghost_button(ui, icons::TRASH)
                                    .on_hover_text("Remove")
                                    .clicked()
                            {
                                let id = s.id.clone();
                                model.act(move |m| async move {
                                    ls::remove_source(m.core(), &id).await?;
                                    Ok(None)
                                });
                            }
                        });
                    });
                });
        });
}

/// What `ls::add_tap` is given: the repository and its path globs.
fn tap_request(spec: &str, globs: &str) -> (String, Vec<String>) {
    (spec.trim().to_string(), Sep::Space.split(globs))
}

/// What is wrong with the repository and with the paths, each empty when
/// nothing is. `Tap::parse` decides, as it does when the source is saved.
fn tap_errors(spec: &str, globs: &[String]) -> (&'static str, &'static str) {
    let bad_spec = !spec.is_empty() && Tap::parse(spec, &[]).is_err();
    let bad_globs = Tap::parse("owner/repo", globs).is_err();
    (
        if bad_spec {
            "Use owner/repo, owner/repo@ref or a https://github.com address."
        } else {
            ""
        },
        if bad_globs {
            "A path cannot start with / or contain .. and must be a valid pattern."
        } else {
            ""
        },
    )
}

/// The converter's leftovers, under a preview and in the review.
fn not_carried_ui(ui: &mut Ui, c: &Converted) {
    let pal = theme::palette(ui.ctx());
    let files = c
        .flags
        .iter()
        .find(|f| matches!(f, Flag::FilesNotCarried(_)))
        .map(flag_text);
    for t in dropped_text(c).into_iter().chain(files) {
        field::help_line(ui, &t, pal.muted);
    }
}

fn review_facts(ui: &mut Ui, p: &Preview, renamed: bool, t: ItemType) {
    let c = &p.converted;
    let at = c
        .upstream
        .commit
        .as_deref()
        .map(short_sha)
        .or(c.upstream.version.clone())
        .unwrap_or_default();
    let from = if at.is_empty() {
        p.hit.locator.short()
    } else {
        format!("{} @ {at}", p.hit.locator.short())
    };
    let licence = if c.licence.spdx.is_empty() {
        "Unknown"
    } else {
        &c.licence.spdx
    };
    let saved = saved_as(p.existing.as_ref().map(|(_, v, _)| *v), renamed);
    let argv = (t == ItemType::Mcp).then(|| mcp_argv(&c.doc)).flatten();
    let mut rows = vec![
        ("From", from.as_str(), true),
        ("Licence", licence, false),
        ("Content SHA-256", c.sha256.as_str(), true),
    ];
    if let Some(a) = &argv {
        rows.push(("Command", a, true));
    }
    if c.refused().is_none() {
        rows.push(("Saved as", &saved, false));
    }
    field::facts(ui, &rows);
}

/// One box for each flag to check; the licence has one for both its values.
fn review_checks(ui: &mut Ui, rv: &mut Review, c: &Converted) {
    let flags: Vec<&Flag> = c
        .review_flags()
        .into_iter()
        .filter(|f| !licence_flag(f))
        .collect();
    let licence = Review::needs_licence(c);
    if flags.is_empty() && !licence {
        return;
    }
    let pal = theme::palette(ui.ctx());
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 10.0;
        ui.label(
            weight("Check before importing", 500.0)
                .size(13.0)
                .color(pal.text),
        );
        for f in flags {
            let key = f.key();
            let mut on = rv.ticks.contains(&key);
            let text = flag_text(f);
            if Field::new(&text).salt(&key).check(ui, &mut on).changed() {
                if on {
                    rv.ticks.insert(key);
                } else {
                    rv.ticks.remove(&key);
                }
            }
        }
        if licence {
            let text = c
                .flags
                .iter()
                .find(|f| licence_flag(f))
                .map(flag_text)
                .unwrap_or_else(|| {
                    flag_text(&if c.licence.spdx.is_empty() {
                        Flag::LicenceUnknown
                    } else {
                        Flag::LicenceRestricted(c.licence.spdx.clone())
                    })
                });
            Field::new(&text).salt("licence").check(ui, &mut rv.licence);
        }
    });
}

fn source_state_chip(ui: &mut Ui, s: &ls::SourceView, now: i64) {
    let pal = theme::palette(ui.ctx());
    let (color, text, hover): (Color32, String, String) = match (&s.state, s.mode.indexed()) {
        _ if s.offline_at.is_some() && !s.mode.indexed() => (
            pal.amber,
            format!("{} offline", icons::TRAY),
            "Not reachable".into(),
        ),
        (_, false) => (pal.green, "live".into(), "Queried live".into()),
        (None, true) => (pal.muted, String::new(), "Never refreshed".into()),
        (Some(st), true) => {
            if let Some(p) = st.parked_until.filter(|p| *p > now) {
                (
                    pal.amber,
                    format!("{} {}", icons::CLOCK, wait_text(p - now)),
                    "Rate limited".into(),
                )
            } else if let Some(e) = &st.error {
                let age = st.ok_at.map(|o| fmt::ago(now, o)).unwrap_or_default();
                let t = if st.items > 0 {
                    format!("{} cached {age}", icons::TRAY)
                } else {
                    String::new()
                };
                (pal.amber, t, e.clone())
            } else {
                (
                    pal.green,
                    st.refreshed_at
                        .map(|r| fmt::ago(now, r))
                        .unwrap_or_default(),
                    "OK".into(),
                )
            }
        }
    };
    ui.horizontal(|ui| {
        if s.state.is_none() && s.mode.indexed() {
            ui.label(RichText::new(icons::CIRCLE).color(color).size(10.0))
                .on_hover_text(&hover);
        } else if color == pal.amber {
            ui.label(RichText::new(icons::WARNING).color(color).size(11.0))
                .on_hover_text(&hover);
        } else {
            kit::dot(ui, color);
        }
        if !text.is_empty() {
            ui.label(RichText::new(text).size(11.0).color(pal.muted))
                .on_hover_text(&hover);
        }
    });
}

/// How many GitHub reads are left, with gh or without an account.
fn budget_text(st: &Status, now: i64) -> String {
    if st.gh_on && st.gh_signed_in {
        return match st.gh_quota {
            Some((left, all)) => format!("{left} of {all} GitHub reads left with gh."),
            None => "GitHub is read with gh.".into(),
        };
    }
    let b = st.budgets.iter().find(|b| b.key == "api.github.com");
    let (rem, cap, reset) = b
        .map(|b| (b.remaining, b.capacity, b.reset_at))
        .unwrap_or((55, 55, now));
    let mut s = format!("{rem} of {cap} GitHub reads left without an account");
    if rem < cap && reset > now {
        s.push_str(&format!(", resets in {}", wait_text(reset - now)));
    }
    s.push('.');
    s
}

fn licence_color(class: LicenceClass, ui: &Ui) -> Color32 {
    let pal = theme::palette(ui.ctx());
    match class {
        LicenceClass::Permissive => pal.green,
        LicenceClass::Copyleft => pal.amber,
        LicenceClass::Restricted | LicenceClass::Unknown => pal.red,
    }
}

fn licence_label(ui: &mut Ui, spdx: &str, class: LicenceClass) {
    let c = licence_color(class, ui);
    let t = if spdx.is_empty() { "?" } else { spdx };
    ui.add(egui::Label::new(RichText::new(t).color(c)).truncate());
}

fn licence_chip(ui: &mut Ui, spdx: &str, class: LicenceClass) {
    let c = licence_color(class, ui);
    let t = if spdx.is_empty() { "?" } else { spdx };
    let icon = if class == LicenceClass::Permissive {
        icons::CHECK
    } else {
        icons::LOCK_SIMPLE
    };
    kit::chip(ui, &icons::label(icon, t), c);
}

fn flags_hover(flags: &[Flag]) -> String {
    flags.iter().map(flag_text).collect::<Vec<_>>().join("\n")
}

/// `npx -y @x/y@1.2.3` from a canonical MCP doc (stdio only).
fn mcp_argv(doc: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(doc).ok()?;
    let cmd = v.get("command")?.as_str()?;
    let args: Vec<&str> = v
        .get("args")
        .and_then(|a| a.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
        .unwrap_or_default();
    Some(
        std::iter::once(cmd)
            .chain(args)
            .collect::<Vec<_>>()
            .join(" "),
    )
}

fn diff_ui(ui: &mut Ui, old: &str, new: &str) {
    let pal = theme::palette(ui.ctx());
    let d = similar::TextDiff::from_lines(old, new);
    for ch in d.iter_all_changes() {
        let (sign, color) = match ch.tag() {
            similar::ChangeTag::Delete => ("-", pal.red),
            similar::ChangeTag::Insert => ("+", pal.green),
            similar::ChangeTag::Equal => (" ", pal.muted),
        };
        ui.label(
            RichText::new(format!("{sign} {}", ch.value().trim_end_matches('\n')))
                .monospace()
                .size(11.0)
                .color(color),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kls_core::libsearch::kls_libsearch::{Licence, Target};

    #[test]
    fn labels_and_helpers() {
        assert_eq!(compact(41_400), "41.4k");
        assert_eq!(compact(1_000), "1k");
        assert_eq!(compact(52), "52");
        assert_eq!(type_icon(ItemType::Hook), icons::LIGHTNING);
        assert_eq!(kind_icon("mcp"), icons::PLUG);
        assert_eq!(
            mcp_argv(
                br#"{"name":"x","transport":"stdio","command":"npx","args":["-y","@x/y@1.2.3"]}"#
            )
            .as_deref(),
            Some("npx -y @x/y@1.2.3")
        );
        assert!(mcp_argv(br#"{"name":"x","transport":"http","url":"https://x"}"#).is_none());
        assert_eq!(
            flag_text(&Flag::RemoteUrl("example.com".into())),
            "It contacts example.com"
        );
        assert_eq!(flag_icon(&Flag::Refused("x".into())), icons::PROHIBIT);
    }

    fn converted(flags: Vec<Flag>, licence: &str) -> Converted {
        Converted {
            target: Target::Library { kind: "hook" },
            name: "format-on-save".into(),
            description: String::new(),
            doc: Vec::new(),
            sha256: "ab".into(),
            files: Vec::new(),
            profile: None,
            extra_skills: Vec::new(),
            notes: Vec::new(),
            flags,
            licence: if licence.is_empty() {
                Licence::unknown()
            } else {
                Licence::from_id(licence, "index")
            },
            upstream: Default::default(),
            source_files: Vec::new(),
        }
    }

    #[test]
    fn an_import_acknowledges_every_flag_once_all_are_ticked() {
        let c = converted(
            vec![
                Flag::RunsCode,
                Flag::RemoteUrl("example.com".into()),
                Flag::LicenceUnknown,
                Flag::FilesNotCarried(2),
            ],
            "",
        );
        let mut rv = Review {
            rename: c.name.clone(),
            ..Default::default()
        };
        // Three boxes: the licence flag and the licence share one.
        assert_eq!(rv.say(&c, false, false), ("3 left to check".into(), false));
        rv.ticks.insert(Flag::RunsCode.key());
        rv.ticks.insert(Flag::RemoteUrl("example.com".into()).key());
        assert_eq!(rv.say(&c, false, false), ("1 left to check".into(), false));
        rv.licence = true;
        assert_eq!(rv.say(&c, false, false), ("Ready to import".into(), true));
        assert_eq!(rv.say(&c, true, false).0, "Ready to update");
        assert!(!rv.say(&c, false, true).1, "the factory is stopped");
        let ack = rv.ack(&c);
        assert_eq!(ack.flags.len(), 3);
        assert!(ack.licence);
        assert_eq!(ack.rename, None, "the same name is not a rename");
        rv.rename = " other ".into();
        assert_eq!(rv.ack(&c).rename.as_deref(), Some("other"));
        rv.rename = "Bad Name".into();
        assert!(!rv.say(&c, false, false).1);
        rv.rename.clear();
        assert_eq!(rv.say(&c, false, false).0, "Give it a name");
        // Nothing to check, nothing to tick.
        let ok = converted(Vec::new(), "MIT");
        rv.rename = ok.name.clone();
        assert!(rv.say(&ok, false, false).1);
        assert!(!rv.ack(&ok).licence);
    }

    #[test]
    fn a_rename_reaches_the_document() {
        use kls_core::libsearch::kls_libsearch::convert::from_edited;
        let mut c = converted(vec![], "MIT");
        c.target = Target::Library { kind: "skill" };
        c.doc = b"---\nname: pdf\ndescription: Reads a name: here.\n---\n\nname: body\n".to_vec();
        let t = renamed_doc(&c, "pdf-2").unwrap();
        let d = from_edited(&c, &t).unwrap();
        assert_eq!(d.name, "pdf-2");
        assert!(d.doc_text().contains("name: body"));
        assert_eq!(d.description, "Reads a name: here.");

        c.target = Target::Library { kind: "mcp" };
        c.doc = br#"{"name":"x","transport":"stdio","command":"npx"}"#.to_vec();
        let d = from_edited(&c, &renamed_doc(&c, "y").unwrap()).unwrap();
        assert_eq!(d.name, "y");
        assert!(d.doc_text().contains("npx"));

        c.target = Target::Library { kind: "prompt" };
        c.doc = b"Plain text".to_vec();
        assert_eq!(renamed_doc(&c, "y"), None);
    }

    #[test]
    fn every_flag_is_a_plain_sentence() {
        for f in [
            Flag::RunsCode,
            Flag::ShellExpansion,
            Flag::FileInclude,
            Flag::PipeToShell,
            Flag::RemoteUrl("h".into()),
            Flag::HiddenText,
            Flag::SecretLike,
            Flag::PromptInjection,
            Flag::LongBase64,
            Flag::Upstream("w".into()),
            Flag::ProtocolMismatch,
            Flag::FilesNotCarried(1),
            Flag::NeedsProgram("jq".into()),
            Flag::LicenceUnknown,
            Flag::LicenceRestricted("GPL-3.0".into()),
            Flag::Refused("too big".into()),
        ] {
            let t = flag_text(&f);
            assert!(
                t.contains(' ') && !t.contains(f.name()) || f.refused(),
                "{t}"
            );
        }
    }

    #[test]
    fn saved_as_names_the_next_version() {
        assert_eq!(saved_as(None, false), "New item, version 1");
        assert_eq!(saved_as(Some(3), false), "Existing item, version 4");
        assert!(saved_as(Some(3), true).contains("if that name exists"));
    }

    #[test]
    fn a_tap_is_sent_trimmed_and_checked_by_the_parser() {
        let (spec, globs) = tap_request(" acme/skills@main ", "skills/** agents/*");
        assert_eq!(spec, "acme/skills@main");
        assert_eq!(globs, ["skills/**", "agents/*"]);
        assert_eq!(tap_errors(&spec, &globs), ("", ""));
        assert_eq!(tap_errors("", &[]), ("", ""), "blank is not an error yet");
        assert!(!tap_errors("acme", &[]).0.is_empty());
        assert!(!tap_errors("acme/x", &["../x".into()]).1.is_empty());
    }

    #[test]
    fn a_source_says_its_state_in_words() {
        let now = 10_000_000_000;
        let mut s = ls::SourceView {
            id: "gh:a/b".into(),
            label: "a/b".into(),
            types: vec![ItemType::Skill],
            mode: Mode::Remote,
            on: true,
            needs_gh: false,
            kind: "tap".into(),
            state: None,
            offline_at: None,
        };
        assert_eq!(source_status(&s, now).1, "Asked on each search");
        s.on = false;
        assert_eq!(source_status(&s, now), (Tone::Idle, "Off".into()));
        s.on = true;
        s.offline_at = Some(now);
        assert_eq!(source_status(&s, now), (Tone::Warn, "Offline".into()));
        s.mode = Mode::Indexed;
        assert_eq!(source_status(&s, now).1, "Never refreshed");
        let mut st = kls_core::libsearch::kls_libsearch::SourceState {
            refreshed_at: Some(now - 7_200_000),
            ok_at: Some(now - 7_200_000),
            items: 4,
            ..Default::default()
        };
        s.state = Some(st.clone());
        assert_eq!(
            source_status(&s, now),
            (Tone::Good, "Refreshed 2h ago".into())
        );
        st.error = Some("404".into());
        s.state = Some(st.clone());
        let t = source_status(&s, now).1;
        assert!(t.contains("copy from 2h ago") && t.contains("404"), "{t}");
        // A time still to come was shown as "12m ago".
        st.parked_until = Some(now + 12 * 60_000);
        s.state = Some(st);
        assert_eq!(source_status(&s, now).1, "Rate limited, retries in 12 min");
    }

    #[test]
    fn the_budget_says_when_it_resets() {
        let now = 1_000;
        let mut st = Status::default();
        assert_eq!(
            budget_text(&st, now),
            "55 of 55 GitHub reads left without an account."
        );
        st.budgets = vec![fetch::BudgetView {
            key: "api.github.com".into(),
            remaining: 41,
            capacity: 60,
            reset_at: now + 38 * 60_000,
            parked_until: 0,
        }];
        assert_eq!(
            budget_text(&st, now),
            "41 of 60 GitHub reads left without an account, resets in 38 min."
        );
        (st.gh_on, st.gh_signed_in, st.gh_quota) = (true, true, Some((4980, 5000)));
        assert_eq!(
            budget_text(&st, now),
            "4980 of 5000 GitHub reads left with gh."
        );
    }
}

/// §7: the Discover pane's state against a FakeSource (no network): typing
/// searches it, a type pill narrows the ecosystems and the results, and
/// the pane renders the hits.
#[cfg(test)]
mod discover_tests {
    use super::*;
    use kls_core::libsearch::kls_libsearch::{
        self as kl, Ctx, FakeFetcher, Fetched, Licence, Locator, Mode, Refresh, Source, Upstream,
    };

    struct FakeSource;

    fn hit(name: &str, t: ItemType, e: Ecosystem) -> Hit {
        Hit {
            source: "fake".into(),
            locator: Locator::GitHub {
                owner: "o".into(),
                repo: "r".into(),
                git_ref: None,
                path: name.into(),
            },
            item_type: t,
            ecosystem: e,
            name: name.into(),
            title: name.into(),
            description: format!("{name} for tests"),
            tags: vec![],
            licence: Licence::from_id("MIT", "index"),
            trust: Trust::Trusted,
            popularity: Some(5),
            updated_at: None,
            flags: vec![],
        }
    }

    #[async_trait::async_trait]
    impl Source for FakeSource {
        fn id(&self) -> &str {
            "fake"
        }
        fn label(&self) -> &str {
            "Fake"
        }
        fn types(&self) -> &[ItemType] {
            &ItemType::ALL
        }
        fn ecosystems(&self) -> &[Ecosystem] {
            &[Ecosystem::ClaudeCode, Ecosystem::McpRegistry]
        }
        fn mode(&self) -> Mode {
            Mode::Remote
        }
        async fn refresh(&self, _cx: &Ctx, _cursor: Option<&str>) -> anyhow::Result<Refresh> {
            Ok(Refresh::default())
        }
        async fn search(&self, _cx: &Ctx, q: &Query) -> anyhow::Result<Vec<Hit>> {
            Ok([
                hit("pdf-tools", ItemType::Skill, Ecosystem::ClaudeCode),
                hit("pdf-server", ItemType::Mcp, Ecosystem::McpRegistry),
            ]
            .into_iter()
            .filter(|h| h.name.contains(q.text.trim()))
            .collect())
        }
        async fn fetch(&self, _cx: &Ctx, _hit: &Hit) -> anyhow::Result<Fetched> {
            anyhow::bail!("not fetched in this test")
        }
        async fn latest(&self, _cx: &Ctx, _loc: &Locator) -> anyhow::Result<Option<Upstream>> {
            Ok(None)
        }
    }

    fn wait<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(v) = f() {
                return v;
            }
            assert!(Instant::now() < until, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn names(d: &Discover) -> Option<Vec<String>> {
        let r = d.results.get()?.ok()?;
        Some(r.hits.iter().map(|h| h.name.clone()).collect())
    }

    #[test]
    fn discover_searches_narrows_by_type_and_renders() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let model = rt.block_on(async {
            let core = kls_core::Core::open(dir.path(), None).await.unwrap();
            ls::install(&core, FakeFetcher::new()).await.unwrap();
            ls::add_source(&core, Arc::new(FakeSource)).await.unwrap();
            let hub = kls_node::hub(core).await.unwrap();
            Model::new(hub, rt.handle().clone(), egui::Context::default())
        });
        let mut d = Discover::new(&model);
        // No first-open refresh or gh lookup in a test.
        d.opened = true;
        let ctx = egui::Context::default();
        d.text = "pdf".into();
        d.dirty_at = Some(Instant::now() - DEBOUNCE * 2);
        d.sync_query(&ctx);
        let got = wait("both hits", || names(&d).filter(|n| n.len() == 2));
        assert!(got.contains(&"pdf-tools".to_string()) && got.contains(&"pdf-server".to_string()));

        // The MCP pill narrows the ecosystems to those that publish MCP
        // servers, and the results to the MCP hit.
        d.toggle_type(ItemType::Mcp);
        let mcp: BTreeSet<Ecosystem> = kl::catalogue::ecosystems_for(ItemType::Mcp)
            .into_iter()
            .collect();
        assert_eq!(d.ecos, mcp);
        d.dirty_at = Some(Instant::now() - DEBOUNCE * 2);
        d.sync_query(&ctx);
        assert_eq!(d.query.lock().unwrap().types, vec![ItemType::Mcp]);
        let got = wait("the MCP hit only", || names(&d).filter(|n| n.len() == 1));
        assert_eq!(got, vec!["pdf-server".to_string()]);
        // Dropping the pill lifts the ecosystem filter.
        d.toggle_type(ItemType::Mcp);
        assert!(d.ecos.is_empty());

        // The pane renders the hits.
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| d.ui(ui, &model));
        });
        out.textures_delta.clear();
    }
}
