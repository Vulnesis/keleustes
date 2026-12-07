//! Settings screen: the settings document by section, a save bar with the
//! unsaved count, discard, YAML export and import, and the factory controls
//! (kill switch, A2A blackout). Owner: M6 finish workstream.

use crate::fmt;
use crate::icons;
use crate::kit;
use crate::kit::dialog::{self, Act, Dialog, Foot};
use crate::kit::field::{self, Num, Sep};
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::theme;
use egui::{Align, Color32, Frame, Layout, Margin, RichText, Stroke, Ui, vec2};
use kls_core::audit::config::{self, Field, Kind, Saved, Section, SettingsDoc, SettingsError};
use kls_core::board::model::FactoryControl;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

pub const READY: bool = true;

/// Nav entries after the document's sections.
const CONTROL: &str = "__control";
/// The focus id that opens the Stop confirm on behalf of the tray
/// (`keleustes://settings/control:stop`); the stop is audited as `owner:tray`.
pub const STOP_FROM_TRAY: &str = "control:stop";
const YAML: &str = "__yaml";
const PROJECTS: &str = "__projects";
const HARNESS: &str = "__harness";

/// The node work runs on: `any`, or `node:<id>`.
const RUN_ON: &str = "hosts.run_on";
/// Text settings that are words, not paths, ids or code.
const PROSE: &[&str] = &[kls_core::settings::SERVER_NAME];

/// Space between panels.
const GAP: f32 = 16.0;
/// Narrowest field column.
const FIELD_MIN: f32 = 240.0;

#[derive(Clone, Default)]
struct Data {
    doc: Arc<SettingsDoc>,
    control: FactoryControl,
    mode: kls_core::control::Mode,
}

/// One change an import would make: key, current, imported.
type PlanRow = (String, Value, Value);
type Plan = Result<Vec<PlanRow>, String>;

enum Outcome {
    Saved(Saved),
    Conflict(i64),
    Failed(String),
}

pub struct Screen {
    data: Loader<Data>,
    section: String,
    /// The search over every setting.
    find: String,
    /// Models the providers list, and (id, name) of the joined nodes.
    pickers: Loader<Pickers>,
    /// Edited values (canonical), by key.
    draft: BTreeMap<String, Value>,
    /// Text being typed for text-like fields, by key.
    text: BTreeMap<String, String>,
    /// Per-key validation errors of the text being typed.
    errors: BTreeMap<String, String>,
    base_rev: Option<i64>,
    /// The document the draft was last rebased on.
    base_doc: Option<Arc<SettingsDoc>>,
    rebased: bool,
    saving: bool,
    outcome: Arc<Mutex<Option<Outcome>>>,
    /// The theme picked in Appearance, saved at once; shown until the
    /// stored value catches up.
    theme_pending: Option<String>,
    theme_outcome: Arc<Mutex<Option<Outcome>>>,
    message: Option<(bool, String)>,
    control_reason: String,
    /// Harness key modes and the vault keys (metadata) they name.
    projects: super::project_overrides::Projects,
    harness_keys: Loader<(
        kls_core::harness::KeyPolicy,
        Vec<kls_store::vault::SecretMeta>,
    )>,
    key_editor: super::harness_picker::KeyPolicyEditor,
    /// A kill-switch change waiting for its confirm.
    kill_confirm: Option<kls_core::control::Mode>,
    /// Who asked for it: `owner`, or `owner:tray` when the tray opened it.
    kill_by: &'static str,
    /// The A2A blackout waiting for its confirm.
    a2a_confirm: bool,
    yaml: String,
    yaml_path: String,
    plan: Arc<Mutex<Option<Plan>>>,
    /// The webhook address being typed (sealed on save, never shown back).
    chat_url: String,
    /// The host of the sealed webhook, if one is set.
    chat_host: Loader<Option<String>>,
    /// The kanban binding's token being typed (sealed on save, never shown).
    kanban_token: String,
    /// The binding's last pass and open conflicts.
    kanban: Loader<KanbanView>,
}

type Pickers = (Vec<String>, Vec<(String, String)>);

type KanbanView = (
    kls_core::board::kanban::Status,
    Vec<kls_core::board::kanban::ConflictRow>,
);

impl Screen {
    pub fn new(model: &Model) -> Self {
        let data = Loader::new(model, &["settings.", "factory."], |core| async move {
            Ok(Data {
                doc: Arc::new(core.settings_doc().await?),
                control: core.factory_control().await?,
                mode: kls_core::control::state(&core).await?.mode,
            })
        });
        Self {
            data,
            section: config::sections()[0].id.to_string(),
            find: String::new(),
            pickers: Loader::new(model, &["budget.provider", "node."], |core| async move {
                let mut models = Vec::new();
                for p in core.store().providers().await? {
                    for m in &p.models {
                        models.push(format!("{}/{m}", p.id));
                    }
                }
                let nodes = core.store().nodes().await?;
                Ok((
                    models,
                    nodes
                        .into_iter()
                        .filter(|n| n.revoked_at.is_none())
                        .map(|n| (n.id, n.name))
                        .collect(),
                ))
            }),
            draft: BTreeMap::new(),
            text: BTreeMap::new(),
            errors: BTreeMap::new(),
            base_rev: None,
            base_doc: None,
            rebased: false,
            saving: false,
            outcome: Arc::default(),
            theme_pending: None,
            theme_outcome: Arc::default(),
            message: None,
            control_reason: String::new(),
            kill_confirm: None,
            kill_by: "owner",
            projects: super::project_overrides::Projects::new(model),
            harness_keys: Loader::new(model, &["harness.", "vault."], |core| async move {
                Ok((
                    core.harness_key_policy().await?,
                    kls_core::vault::list_secrets(&core)
                        .await
                        .unwrap_or_default(),
                ))
            }),
            key_editor: Default::default(),
            a2a_confirm: false,
            yaml: String::new(),
            yaml_path: String::new(),
            plan: Arc::default(),
            chat_url: String::new(),
            chat_host: Loader::new(model, &["notify.", "settings."], |core| async move {
                kls_core::audit::notify::webhook_host(&core).await
            }),
            kanban_token: String::new(),
            kanban: Loader::new(
                model,
                &["kanban.", "settings.", "factory.", "card."],
                |core| async move {
                    use kls_core::board::kanban;
                    Ok((
                        kanban::status(&core).await?,
                        kanban::conflicts(&core).await?,
                    ))
                },
            ),
        }
    }

    /// Opens a section (`appearance`, `node`, … `control`, `yaml`) or the
    /// section holding a key.
    pub fn focus(&mut self, id: &str) {
        if config::sections().iter().any(|s| s.id == id) {
            self.section = id.into();
        } else if let Some(s) = config::section_of(id) {
            self.section = s.id.into();
        } else if id == "control" {
            self.section = CONTROL.into();
        } else if id == STOP_FROM_TRAY {
            // The tray's Stop never acts on its own: it asks here first.
            self.section = CONTROL.into();
            self.kill_confirm = Some(kls_core::control::Mode::Stop);
            self.kill_by = "owner:tray";
        } else if id == "projects" {
            self.section = PROJECTS.into();
        } else if id == "yaml" {
            self.section = YAML.into();
        } else if id == "harness" {
            self.section = HARNESS.into();
        } else {
            return;
        }
        self.find.clear();
    }

    fn discard(&mut self) {
        self.draft.clear();
        self.text.clear();
        self.errors.clear();
        self.rebased = false;
    }

    fn take_outcome(&mut self, ctx: &egui::Context) {
        if let Some(o) = self.theme_outcome.lock().unwrap().take() {
            match o {
                Outcome::Saved(_) => {}
                Outcome::Conflict(current) => {
                    self.theme_pending = None;
                    self.message = Some((
                        false,
                        format!("Theme not saved: settings changed (revision {current})"),
                    ));
                }
                Outcome::Failed(e) => {
                    self.theme_pending = None;
                    self.message = Some((false, e));
                }
            }
        }
        let Some(o) = self.outcome.lock().unwrap().take() else {
            return;
        };
        self.saving = false;
        match o {
            Outcome::Saved(s) => {
                if let Some(Value::String(t)) = s.changed.get(config::keys::THEME) {
                    theme::apply(ctx, theme::Mode::parse(t));
                }
                let mut msg = format!(
                    "Saved {} change{} (revision {}).",
                    s.changed.len(),
                    if s.changed.len() == 1 { "" } else { "s" },
                    s.revision
                );
                if !s.restart.is_empty() {
                    msg.push_str(&format!(
                        " Restart Keleustes for {} to take effect.",
                        s.restart.join(", ")
                    ));
                }
                self.message = Some((true, msg));
                self.discard();
                self.base_rev = Some(s.revision);
            }
            Outcome::Conflict(current) => {
                self.message = Some((
                    false,
                    format!(
                        "Someone saved the settings since you opened them (now revision {current}). Your edits are kept on top of the new values; review and save again."
                    ),
                ));
                self.base_rev = Some(current);
            }
            Outcome::Failed(e) => self.message = Some((false, e)),
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        let pal = theme::palette(ui.ctx());
        self.take_outcome(ui.ctx());
        let data = match self.data.get() {
            Some(Ok(d)) => d,
            Some(Err(e)) => {
                kit::page_header(ui, icons::GEAR_SIX, "Settings", |_| {});
                ui.colored_label(pal.red, e);
                return;
            }
            None => {
                kit::page_header(ui, icons::GEAR_SIX, "Settings", |_| {});
                ui.spinner();
                return;
            }
        };
        let doc = data.doc.clone();
        // Rebase the draft over a newer copy: keep only real differences,
        // and flag it when a drafted key's stored value moved underneath.
        match self.base_rev {
            None => self.base_rev = Some(doc.revision),
            Some(r) if r != doc.revision => {
                self.draft.retain(|k, v| doc.values.get(k) != Some(v));
                let moved = match &self.base_doc {
                    Some(old) => self
                        .draft
                        .keys()
                        .any(|k| old.values.get(k) != doc.values.get(k)),
                    None => !self.draft.is_empty(),
                };
                if moved {
                    self.rebased = true;
                }
                self.base_rev = Some(doc.revision);
            }
            _ => {}
        }
        self.base_doc = Some(doc.clone());
        self.draft.retain(|k, v| doc.values.get(k) != Some(v));
        if let Some(t) = &self.theme_pending
            && doc.values.get(config::keys::THEME).and_then(|v| v.as_str()) == Some(t.as_str())
        {
            self.theme_pending = None;
        }

        kit::page_header(ui, icons::GEAR_SIX, "Settings", |ui| {
            if kit::ghost_button(ui, &icons::label(icons::EXPORT, "Export YAML"))
                .on_hover_text("Write to the data folder and copy")
                .clicked()
            {
                export_yaml(model);
            }
            if kit::ghost_button(ui, &icons::label(icons::SCROLL, "Changes"))
                .on_hover_text("Setting changes in the audit ledger")
                .clicked()
            {
                model.go(crate::Screen::Audit, Some("kind:setting".into()));
            }
            ui.label(
                RichText::new(format!("rev {}", doc.revision))
                    .monospace()
                    .size(12.0)
                    .color(pal.muted),
            )
            .on_hover_text(format!("As of {}", fmt::when(doc.as_of)));
        });

        let pages = self.pages();
        let wide = ui.available_width() >= 220.0 + GAP + 520.0;
        if wide {
            egui::Panel::left("settings_nav")
                .resizable(false)
                .show_separator_line(false)
                .exact_size(236.0)
                .frame(Frame::NONE.inner_margin(Margin {
                    left: 0,
                    right: GAP as i8,
                    top: 0,
                    bottom: 0,
                }))
                .show(ui, |ui| self.nav_ui(ui, &pages, &data.control));
        }

        egui::Panel::bottom("settings_save")
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::NONE.inner_margin(Margin {
                left: 0,
                right: 0,
                top: 12,
                bottom: 0,
            }))
            .show(ui, |ui| self.save_bar(ui, model, &doc));

        egui::CentralPanel::default()
            .frame(Frame::NONE)
            .show(ui, |ui| {
                if !wide {
                    self.nav_small(ui, &pages);
                    ui.add_space(12.0);
                }
                egui::ScrollArea::vertical()
                    // Each section starts at its top.
                    .id_salt(("settings_page", &self.section))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        kit::card(ui).inner_margin(24).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            self.page_ui(ui, model, &doc, &data);
                        });
                    });
            });
        // Over any section: the tray can ask for the stop.
        self.control_confirm(ui.ctx(), model, data.mode);
    }

    /// Every entry of the list: the document's sections, then the rest.
    fn pages(&self) -> Vec<Page> {
        let mut out: Vec<Page> = config::sections()
            .into_iter()
            .map(|s| Page {
                id: s.id,
                title: s.title,
                words: s
                    .fields
                    .iter()
                    .flat_map(|f| [f.label, f.key, f.help, f.head])
                    .chain([s.title, s.desc])
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase(),
                dirty: self.dirty_in(s.fields),
            })
            .collect();
        for (id, title, words) in [
            (
                CONTROL,
                "Control",
                "control pause stop resume kill switch a2a blackout",
            ),
            (
                PROJECTS,
                "Project overrides",
                "project overrides directory node belai",
            ),
            (
                HARNESS,
                "Harness keys",
                "harness keys vault claude codex gemini",
            ),
            (YAML, "YAML", "yaml import export file"),
        ] {
            out.push(Page {
                id,
                title,
                words: words.into(),
                dirty: 0,
            });
        }
        out
    }

    fn page_ui(&mut self, ui: &mut Ui, model: &Model, doc: &SettingsDoc, data: &Data) {
        ui.spacing_mut().item_spacing.y = field::GAP;
        let id = self.section.clone();
        match id.as_str() {
            CONTROL => {
                heading(
                    ui,
                    "Control",
                    "Applies at once, tells every node, and is recorded in the ledger.",
                );
                self.control_ui(ui, model, &data.control, data.mode);
            }
            PROJECTS => {
                heading(
                    ui,
                    "Project overrides",
                    "belai settings for one directory on one node. Sent to the node (it needs --web-project-settings) and recorded in the ledger.",
                );
                self.projects.ui(ui, model);
            }
            HARNESS => {
                heading(
                    ui,
                    "Harness keys",
                    "Which vault keys a coding agent other than belai may use.",
                );
                match self.harness_keys.get() {
                    Some(Ok(h)) => self.key_editor.ui(ui, model, &h.0, &h.1),
                    Some(Err(e)) => {
                        ui.colored_label(theme::palette(ui.ctx()).red, e);
                    }
                    None => {
                        ui.spinner();
                    }
                }
            }
            YAML => {
                heading(
                    ui,
                    "YAML",
                    "The settings as one document. An import is whole: keys it leaves out go back to their default.",
                );
                self.yaml_ui(ui, model, doc.revision);
            }
            _ => {
                let Some(s) = config::sections().into_iter().find(|s| s.id == id) else {
                    return;
                };
                heading(ui, s.title, s.desc);
                if s.id == "budgets"
                    && kit::ghost_button(ui, &icons::label(icons::ARROW_SQUARE_OUT, "Open Budgets"))
                        .clicked()
                {
                    model.go(crate::Screen::Budgets, None);
                }
                self.fields_ui(ui, model, s, doc);
                if s.id == "kanban" {
                    self.kanban_ui(ui, model);
                }
            }
        }
    }

    /// Unsaved or invalid fields in a section.
    fn dirty_in(&self, fields: &[Field]) -> usize {
        fields
            .iter()
            .filter(|f| self.draft.contains_key(f.key) || self.errors.contains_key(f.key))
            .count()
    }

    fn find_ui(&mut self, ui: &mut Ui, pages: &[Page]) {
        if kit::field::Field::search("Find a setting")
            .text(ui, &mut self.find)
            .changed()
            && !pages
                .iter()
                .any(|p| p.id == self.section && p.has(&self.find))
            && let Some(p) = pages.iter().find(|p| p.has(&self.find))
        {
            self.section = p.id.into();
        }
    }

    /// The search box and section list (wide layout).
    fn nav_ui(&mut self, ui: &mut Ui, pages: &[Page], control: &FactoryControl) {
        let pal = theme::palette(ui.ctx());
        self.find_ui(ui, pages);
        ui.add_space(8.0);
        egui::ScrollArea::vertical()
            .id_salt("settings_nav_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for p in pages {
                    let stopped = p.id == CONTROL && control.stopped;
                    let note = if stopped {
                        ("Stopped".to_string(), pal.red)
                    } else if p.dirty > 0 {
                        (p.dirty.to_string(), pal.gold_text)
                    } else {
                        (String::new(), pal.muted)
                    };
                    if nav_row(ui, p.title, &note, self.section == p.id, p.has(&self.find))
                        .clicked()
                    {
                        self.section = p.id.into();
                    }
                }
                if !pages.iter().any(|p| p.has(&self.find)) {
                    ui.add_space(8.0);
                    field::help_line(ui, "No setting matches. Try a shorter word.", pal.muted);
                }
            });
    }

    /// The search box and a section dropdown (narrow layout).
    fn nav_small(&mut self, ui: &mut Ui, pages: &[Page]) {
        field::row(ui, 220.0, 2, |ui, i| {
            if i == 0 {
                self.find_ui(ui, pages);
                return;
            }
            let shown: Vec<(&str, String)> = pages
                .iter()
                .filter(|p| p.has(&self.find) || p.id == self.section)
                .map(|p| {
                    let n = p.dirty;
                    let t = p.title;
                    (
                        p.id,
                        if n > 0 {
                            format!("{t} ({n} changed)")
                        } else {
                            t.to_string()
                        },
                    )
                })
                .collect();
            kit::field::Field::bare("Section").select(ui, &mut self.section, &shown);
        });
    }

    /// The sticky save bar: what is unsaved, Discard, Save.
    fn save_bar(&mut self, ui: &mut Ui, model: &Model, doc: &SettingsDoc) {
        let pal = theme::palette(ui.ctx());
        let (unsaved, invalid) = (self.draft.len(), self.errors.len());
        let edge = if unsaved > 0 || invalid > 0 {
            pal.gold_edge
        } else {
            pal.line
        };
        Frame::new()
            .fill(pal.panel)
            .stroke(Stroke::new(1.0, edge))
            .inner_margin(Margin::symmetric(16, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.set_height(field::HEIGHT);
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let can_save = unsaved > 0 && invalid == 0 && !self.saving;
                    if dialog::go_button(ui, &icons::label(icons::CHECK, "Save"), can_save)
                        .clicked()
                    {
                        self.save(model, doc.revision);
                    }
                    if dialog::plain_button(ui, "Discard", unsaved > 0 || invalid > 0).clicked() {
                        self.discard();
                        self.message = None;
                    }
                    if self.saving {
                        ui.spinner();
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let (text, color) = match &self.message {
                            Some((ok, m)) if unsaved == 0 || !ok => {
                                (m.clone(), if *ok { pal.green } else { pal.red })
                            }
                            _ => (
                                save_line(unsaved, invalid, self.rebased),
                                if invalid > 0 {
                                    pal.red
                                } else if unsaved > 0 {
                                    pal.text
                                } else {
                                    pal.muted
                                },
                            ),
                        };
                        ui.add(
                            egui::Label::new(RichText::new(text).size(13.0).color(color)).wrap(),
                        )
                        .on_hover_text(format!(
                            "Revision {}, as of {}",
                            doc.revision,
                            fmt::when(doc.as_of)
                        ));
                    });
                });
            });
    }

    fn save(&mut self, model: &Model, revision: i64) {
        let changes = self.draft.clone();
        let slot = self.outcome.clone();
        self.saving = true;
        self.message = None;
        self.rebased = false;
        model.act(move |m| async move {
            let o = match m.core().settings_save(revision, changes).await {
                Ok(s) => Outcome::Saved(s),
                Err(e) => match e.downcast_ref::<SettingsError>() {
                    Some(SettingsError::Conflict { current }) => Outcome::Conflict(*current),
                    _ => Outcome::Failed(format!("{e:#}")),
                },
            };
            *slot.lock().unwrap() = Some(o);
            m.egui_ctx().request_repaint();
            Ok(None)
        });
    }

    /// Saves the theme on its own, at once, so the whole app follows.
    fn save_theme(&mut self, ctx: &egui::Context, model: &Model, revision: i64, value: &str) {
        theme::apply(ctx, theme::Mode::parse(value));
        self.theme_pending = Some(value.to_string());
        let slot = self.theme_outcome.clone();
        let value = value.to_string();
        model.act(move |m| async move {
            let changes = BTreeMap::from([(config::keys::THEME.to_string(), Value::String(value))]);
            let core = m.core();
            let mut r = core.settings_save(revision, changes.clone()).await;
            // Only this key changes, so a newer revision is safe to retry on.
            if let Err(e) = &r
                && let Some(SettingsError::Conflict { current }) = e.downcast_ref::<SettingsError>()
            {
                r = core.settings_save(*current, changes).await;
            }
            let o = match r {
                Ok(s) => Outcome::Saved(s),
                Err(e) => match e.downcast_ref::<SettingsError>() {
                    Some(SettingsError::Conflict { current }) => Outcome::Conflict(*current),
                    _ => Outcome::Failed(format!("{e:#}")),
                },
            };
            *slot.lock().unwrap() = Some(o);
            m.egui_ctx().request_repaint();
            Ok(None)
        });
    }

    /// A field's value as edited, else as stored.
    fn now(&self, doc: &SettingsDoc, key: &str) -> Value {
        self.draft
            .get(key)
            .or_else(|| doc.values.get(key))
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn set(&mut self, doc: &SettingsDoc, key: &str, v: Value) {
        if doc.values.get(key) == Some(&v) {
            self.draft.remove(key);
        } else {
            self.draft.insert(key.to_string(), v);
        }
    }

    fn undo(&mut self, key: &str) {
        self.draft.remove(key);
        self.text.remove(key);
        self.errors.remove(key);
    }

    fn fields_ui(&mut self, ui: &mut Ui, model: &Model, s: &'static Section, doc: &SettingsDoc) {
        // Nothing is posted while the chat channel is off, so the choice of
        // events waits behind it. The address can be set or forgotten anyway.
        let chat_off = self.now(doc, config::keys::CHAT).as_str() == Some("off");
        let hide: &[&str] = if chat_off {
            &[config::keys::CHAT_EVENTS]
        } else {
            &[]
        };
        for b in blocks(s, hide) {
            match b {
                Block::Head(t) => {
                    ui.add_space(4.0);
                    ui.label(field::weight(t, 600.0).size(15.0));
                }
                Block::Wide(f) => {
                    self.field_ui(ui, model, f, doc);
                    if f.key == config::keys::CHAT {
                        self.chat_ui(ui, model);
                    }
                }
                Block::Grid(fields) => field::row(ui, FIELD_MIN, fields.len(), |ui, i| {
                    self.field_ui(ui, model, fields[i], doc)
                }),
                Block::Tell(fields) => self.tell_ui(ui, &fields, doc),
            }
        }
    }

    /// The notices to show, as one choice over their separate switches.
    fn tell_ui(&mut self, ui: &mut Ui, fields: &[&'static Field], doc: &SettingsDoc) {
        let was: Vec<String> = fields
            .iter()
            .filter(|f| self.now(doc, f.key).as_bool() == Some(true))
            .map(|f| f.key.to_string())
            .collect();
        let mut on = was.clone();
        let opts: Vec<(&str, &str)> = fields.iter().map(|f| (f.key, f.label)).collect();
        let help = fields
            .iter()
            .filter(|f| !f.help.is_empty())
            .map(|f| format!("{}: {}", f.label, f.help))
            .collect::<Vec<_>>()
            .join("\n");
        let dirty = fields.iter().any(|f| self.draft.contains_key(f.key));
        let out = kit::field::Field::new("Tell me about")
            .help(help)
            .changed(dirty)
            .choices(ui, &mut on, &opts);
        if out.undo {
            for f in fields {
                self.undo(f.key);
            }
        } else if out.changed() {
            for f in fields {
                let now = on.iter().any(|k| k == f.key);
                if now != was.iter().any(|k| k == f.key) {
                    self.set(doc, f.key, Value::Bool(now));
                }
            }
        }
    }

    fn field_ui(&mut self, ui: &mut Ui, model: &Model, f: &'static Field, doc: &SettingsDoc) {
        let server = doc.values.get(f.key).cloned().unwrap_or(Value::Null);
        let current = self.now(doc, f.key);
        let dirty = self.draft.contains_key(f.key) || self.errors.contains_key(f.key);
        let pending = config::PENDING.contains(&f.key);
        let mut help = f.help.to_string();
        if pending {
            // True for every key in PENDING: a core test holds the list to it.
            help.push_str(if help.is_empty() { "" } else { " " });
            help.push_str("Saved and recorded, but nothing reads it yet.");
        }
        let error = self.errors.get(f.key).map(|e| sentence(e));
        let mut w = kit::field::Field::new(f.label)
            .salt(f.key)
            .tip(f.key)
            .hint(f.hint)
            .changed(dirty)
            .mark(if pending {
                "Not used yet"
            } else if f.restart {
                "Needs a restart"
            } else {
                ""
            });
        let control = control(f);
        if control != Control::Number {
            w = w.error(error.unwrap_or_default());
        }
        let out = match control {
            Control::ReadOnly => {
                w.mono().help(help).read_only(ui, &config::encode(&current));
                return;
            }
            Control::Switch => {
                let mut b = current.as_bool().unwrap_or(false);
                let out = w.help(help).switch(ui, &mut b);
                if out.changed() {
                    self.set(doc, f.key, Value::Bool(b));
                }
                out
            }
            Control::Segments | Control::Select => {
                let theme_key = f.key == config::keys::THEME;
                let mut cur = current.as_str().unwrap_or("").to_string();
                if theme_key && let Some(t) = &self.theme_pending {
                    cur = t.clone();
                }
                let was = cur.clone();
                w = w.fallback(cur.clone());
                let out = if control == Control::Segments {
                    let why = f
                        .options
                        .iter()
                        .find(|(v, _)| *v == cur)
                        .and_then(|(_, l)| l.split_once(": "))
                        .map(|(_, why)| sentence(why));
                    let help = [why.unwrap_or_default(), help]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ");
                    let opts: Vec<(&str, &str)> =
                        f.options.iter().map(|(v, l)| (*v, short(l))).collect();
                    w.help(help).segments(ui, &mut cur, &opts)
                } else if f.key == RUN_ON {
                    let opts = self.run_on_options();
                    w.help(help).select(ui, &mut cur, &opts)
                } else {
                    w.help(help).select(ui, &mut cur, f.options)
                };
                if cur != was {
                    if theme_key {
                        self.save_theme(ui.ctx(), model, doc.revision, &cur);
                    } else {
                        self.set(doc, f.key, Value::String(cur));
                    }
                }
                out
            }
            Control::Text
            | Control::Number
            | Control::Model
            | Control::Zone
            | Control::Tags(_)
            | Control::Percents => {
                let (models, _) = self.pickers.get().and_then(Result::ok).unwrap_or_default();
                let buf = self
                    .text
                    .entry(f.key.to_string())
                    .or_insert_with(|| shown(&current));
                w = w.help(help);
                let out = match control {
                    // Alone on its row it would stretch across the page.
                    Control::Number => w.width(360.0).number(ui, buf, num(f)),
                    Control::Model => w.mono().hint("provider/model").suggest(ui, buf, &models),
                    Control::Zone => w.suggest(ui, buf, zones()),
                    Control::Tags(sep) => w.tags_str(ui, buf, sep),
                    Control::Percents => {
                        let mut items = percents(buf);
                        let out = w.tags(ui, &mut items, Sep::Comma);
                        if out.changed() {
                            *buf = from_percents(&items);
                        }
                        out
                    }
                    _ if PROSE.contains(&f.key) => w.text(ui, buf),
                    _ => w.mono().text(ui, buf),
                };
                if out.changed() {
                    match config::validate(f, &Value::String(buf.clone())) {
                        Ok(v) => {
                            self.errors.remove(f.key);
                            self.set(doc, f.key, v);
                        }
                        Err(e) => {
                            self.errors.insert(f.key.to_string(), e);
                        }
                    }
                } else if !out.has_focus() && !dirty {
                    // Follow the stored value when not being edited.
                    *buf = shown(&server);
                }
                out
            }
        };
        if out.undo {
            self.undo(f.key);
        }
    }

    fn run_on_options(&self) -> Vec<(String, String)> {
        let (_, nodes) = self.pickers.get().and_then(Result::ok).unwrap_or_default();
        std::iter::once(("any".to_string(), "Any online node".to_string()))
            .chain(
                nodes
                    .into_iter()
                    .map(|(id, name)| (format!("node:{id}"), name)),
            )
            .collect()
    }

    fn control_ui(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        c: &FactoryControl,
        mode: kls_core::control::Mode,
    ) {
        use kls_core::control::Mode;
        let pal = theme::palette(ui.ctx());
        let max = kls_core::board::REASON_MAX;
        let long = self.control_reason.chars().count() > max;
        kit::field::Field::new("Reason")
            .optional()
            .width(520.0)
            .help("Shown to nodes and recorded in the audit ledger.")
            .error(if long {
                format!("At most {max} characters.")
            } else {
                String::new()
            })
            .text(ui, &mut self.control_reason);

        ui.label(field::weight("Factory", 600.0).size(15.0));
        ui.horizontal_wrapped(|ui| {
            match mode {
                Mode::Running => kit::chip(ui, &icons::label(icons::PLAY, "Running"), pal.green),
                Mode::Pause => kit::chip(ui, &icons::label(icons::PAUSE, "Paused"), pal.amber),
                Mode::Stop => kit::chip(ui, &icons::label(icons::STOP, "Stopped"), pal.red),
            };
            if !mode.running() {
                ui.label(
                    RichText::new(since(c.stopped_since, &c.stopped_reason))
                        .size(13.0)
                        .color(pal.muted),
                );
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let mut ask = None;
            if !mode.running()
                && dialog::go_button(ui, &icons::label(icons::PLAY, "Resume"), !long).clicked()
            {
                ask = Some(Mode::Running);
            }
            if mode == Mode::Running
                && dialog::plain_button(ui, &icons::label(icons::PAUSE, "Pause"), !long)
                    .on_hover_text("Nothing new starts; running steps settle")
                    .clicked()
            {
                ask = Some(Mode::Pause);
            }
            if mode != Mode::Stop
                && dialog::danger_button(ui, &icons::label(icons::STOP, "Stop all"), !long)
                    .on_hover_text("Cancels open runs and stops dispatched sessions")
                    .clicked()
            {
                ask = Some(Mode::Stop);
            }
            if ask.is_some() {
                self.kill_confirm = ask;
                self.kill_by = "owner";
            }
        });

        ui.label(field::weight("Messages between agents", 600.0).size(15.0));
        ui.horizontal_wrapped(|ui| {
            if c.a2a_blackout {
                kit::chip(
                    ui,
                    &icons::label(icons::PROHIBIT, "A2A blackout"),
                    pal.amber,
                );
                ui.label(
                    RichText::new(since(c.a2a_since, &c.a2a_reason))
                        .size(13.0)
                        .color(pal.muted),
                );
            } else {
                kit::chip(
                    ui,
                    &icons::label(icons::BROADCAST, "A2A relayed"),
                    pal.green,
                );
            }
        });
        if c.a2a_blackout {
            if dialog::plain_button(ui, &icons::label(icons::BROADCAST, "Lift blackout"), true)
                .clicked()
            {
                model.act(|m| async move {
                    m.core().set_a2a_blackout(false, "").await?;
                    Ok(None)
                });
            }
        } else if dialog::plain_button(ui, &icons::label(icons::PROHIBIT, "Black out A2A"), !long)
            .on_hover_text("Withhold agent messages between nodes")
            .clicked()
        {
            self.a2a_confirm = true;
        }
    }

    /// The confirm dialogs for the kill switch and the A2A blackout.
    fn control_confirm(
        &mut self,
        ctx: &egui::Context,
        model: &Model,
        mode: kls_core::control::Mode,
    ) {
        use kls_core::control::Mode;
        let pal = theme::palette(ctx);
        if let Some(target) = self.kill_confirm {
            let (icon, title, verb, lines): (&str, &str, &str, &[&str]) = match target {
                Mode::Pause => (
                    icons::PAUSE,
                    "Pause the factory?",
                    "Pause",
                    &[
                        "Nothing new starts: dispatches, jobs, triggers, schedules.",
                        "Running steps settle. Schedule fires are held.",
                        "No key leaves the vault.",
                    ],
                ),
                Mode::Stop => (
                    icons::STOP,
                    "Stop the factory?",
                    "Stop all",
                    &[
                        "Every open run is cancelled and its sessions are told to stop.",
                        "Sessions dispatched for cards are told to stop.",
                        "Nothing new starts. No key leaves the vault.",
                    ],
                ),
                Mode::Running => (
                    icons::PLAY,
                    "Resume the factory?",
                    "Resume",
                    &["Held schedule fires run per their catch-up policy."],
                ),
            };
            let reason = self.control_reason.trim().to_string();
            let mut d = Dialog::new("kill_switch", icon, title).width(480.0);
            let mut foot = Foot::new(verb).ready(target != mode);
            if target == mode {
                foot = foot.say("It is already so.");
            }
            if target != Mode::Running {
                d = d.danger();
                foot = foot.danger();
            }
            let act = d.show(ctx, |d| {
                d.body(|ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    bullets(ui, lines);
                    if !reason.is_empty() {
                        ui.label(RichText::new(format!("Reason: {reason}")).color(pal.muted));
                    }
                });
                d.foot(foot)
            });
            if act == Act::Go {
                let by = self.kill_by;
                model.act(move |m| async move {
                    let r = kls_core::control::set_mode(m.core(), target, &reason, by).await?;
                    Ok(Some(Notice::Info(match target {
                        Mode::Stop => format!(
                            "Stopped: {} runs cancelled, {} sessions stopped{}",
                            r.runs_cancelled,
                            r.sessions_stopped,
                            if r.errors.is_empty() {
                                String::new()
                            } else {
                                format!(", {} errors", r.errors.len())
                            }
                        ),
                        Mode::Pause => "Paused".into(),
                        Mode::Running => "Resumed".into(),
                    })))
                });
            }
            if act != Act::None {
                self.kill_confirm = None;
            }
        }
        if self.a2a_confirm {
            let act = dialog::confirm(
                ctx,
                "a2a_blackout",
                icons::PROHIBIT,
                "Black out A2A?",
                "Black out",
                |ui| {
                    ui.label("Agents stop sending and reading messages across nodes.");
                },
            );
            if act == Act::Go {
                let reason = self.control_reason.trim().to_string();
                model.act(move |m| async move {
                    m.core().set_a2a_blackout(true, &reason).await?;
                    Ok(None)
                });
            }
            if act != Act::None {
                self.a2a_confirm = false;
            }
        }
    }

    /// The chat channel's webhook: sealed in the vault on save, shown back
    /// only by host; a test post goes through the same checks as events.
    fn chat_ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        let host = self.chat_host.get().and_then(Result::ok).flatten();
        match seal_ui(
            ui,
            "Webhook address",
            "https://hooks.slack.com/…",
            &match &host {
                Some(h) => format!("Sealed in the vault: {h}. A new address replaces it."),
                None => "Not set. Sealed in the vault at once, apart from Save below.".into(),
            },
            &mut self.chat_url,
            host.is_some(),
            true,
        ) {
            Some(Seal::Save(url)) => model.act(move |m| async move {
                let h = kls_core::audit::notify::set_webhook(m.core(), url).await?;
                Ok(Some(Notice::Info(format!(
                    "Webhook sealed ({})",
                    h.unwrap_or_default()
                ))))
            }),
            Some(Seal::Test) => model.act(|m| async move {
                let o = kls_core::audit::notify::post_test(m.core()).await?;
                Ok(Some(Notice::Info(format!("Chat: {o:?}"))))
            }),
            Some(Seal::Forget) => model.act(|m| async move {
                kls_core::audit::notify::set_webhook(
                    m.core(),
                    kls_core::vault::SecretString::new(""),
                )
                .await?;
                Ok(Some(Notice::Info("Webhook removed".into())))
            }),
            None => {}
        }
    }

    /// The kanban binding's status: last pass, links, conflicts, Sync now,
    /// and the sealed token for Linear and Jira.
    fn kanban_ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        use kls_core::board::kanban;
        let pal = theme::palette(ui.ctx());
        let Some((st, rows)) = self.kanban.get().and_then(Result::ok) else {
            return;
        };
        ui.add_space(6.0);
        let Some(b) = st.binding.clone() else {
            ui.horizontal_wrapped(|ui| {
                kit::chip(ui, &icons::label(icons::MINUS, "Not bound"), pal.muted);
            });
            return;
        };
        let now = kls_store::now_ms();
        ui.horizontal_wrapped(|ui| {
            let (chip, color) = kanban_run_chip(&st.run, now, &pal);
            let errs = st
                .run
                .as_ref()
                .and_then(|r| serde_json::from_str::<Value>(&r.report_json).ok())
                .and_then(|v| v["errors"].as_array().cloned())
                .unwrap_or_default();
            let r = kit::chip(ui, &chip, color);
            if let Some(e) = errs.first().and_then(Value::as_str) {
                r.on_hover_text(e);
            }
            kit::chip(
                ui,
                &icons::label(icons::LINK, &format!("{} linked", st.linked)),
                pal.muted,
            );
            if st.conflicts > 0 {
                kit::chip(
                    ui,
                    &icons::label(icons::WARNING, &format!("{} held", st.conflicts)),
                    pal.amber,
                );
            }
            if kit::ghost_button(ui, &icons::label(icons::ARROWS_CLOCKWISE, "Sync now")).clicked() {
                model.act(|m| async move {
                    let r = kanban::sync_now(m.core(), "owner").await?;
                    Ok(r.map(|r| {
                        Notice::Info(format!(
                            "Kanban: {} in, {} out, {} pushed, {} taken, {} held",
                            r.imported, r.created, r.pushed, r.taken, r.conflicts
                        ))
                    }))
                });
            }
        });
        if st.token_needed {
            let (hint, what) = if b.provider == "jira" {
                ("email:api-token", "Jira token")
            } else {
                ("lin_api_…", "Linear token")
            };
            let help = if st.token_set {
                "Sealed in the vault. A new token replaces it."
            } else {
                "Not set. Sealed in the vault at once, apart from Save below."
            };
            let p = b.provider.clone();
            let set = st.token_set;
            match seal_ui(ui, what, hint, help, &mut self.kanban_token, set, false) {
                Some(Seal::Save(t)) => model.act(move |m| async move {
                    kanban::set_token(m.core(), &p, t).await?;
                    Ok(Some(Notice::Info("Token sealed".into())))
                }),
                Some(Seal::Forget) => model.act(move |m| async move {
                    kanban::set_token(m.core(), &p, kls_core::vault::SecretString::new("")).await?;
                    Ok(Some(Notice::Info("Token removed".into())))
                }),
                _ => {}
            }
        }
        // Held fields: plain text only (outside text is untrusted).
        for row in rows.iter().take(20) {
            for (field, h) in &row.fields {
                ui.horizontal_wrapped(|ui| {
                    kit::chip(ui, &icons::label(icons::WARNING, &row.card_key), pal.amber);
                    ui.label(RichText::new(field).size(12.0).color(pal.muted));
                    let cut = |s: &str| s.chars().take(40).collect::<String>();
                    ui.label(RichText::new(format!("Board: {}", cut(&h.board))).size(12.0))
                        .on_hover_text(&h.board);
                    ui.label(RichText::new(format!("Outside: {}", cut(&h.remote))).size(12.0))
                        .on_hover_text(&h.remote);
                    for (keep, label) in [(true, "Keep board"), (false, "Take outside")] {
                        if kit::ghost_button(ui, &icons::label(icons::CHECK, label)).clicked() {
                            let (card, f) = (row.card_id.clone(), field.clone());
                            model.act(move |m| async move {
                                kanban::resolve_conflict(m.core(), &card, &f, keep).await?;
                                Ok(Some(Notice::Info(
                                    "Resolved; written on the next pass".into(),
                                )))
                            });
                        }
                    }
                    if !row.url.is_empty()
                        && kit::ghost_button(ui, icons::ARROW_SQUARE_OUT)
                            .on_hover_text(&row.url)
                            .clicked()
                    {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(&row.url));
                    }
                });
            }
        }
    }

    fn yaml_ui(&mut self, ui: &mut egui::Ui, model: &Model, revision: i64) {
        let pal = theme::palette(ui.ctx());
        kit::field::Field::new("File")
            .optional()
            .mono()
            .icon(icons::FOLDER)
            .hint("/path/to/settings.yaml")
            .help("Read puts the file's text in the box below. Nothing is imported yet.")
            .text(ui, &mut self.yaml_path);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let path = self.yaml_path.trim().to_string();
            if dialog::plain_button(ui, "Read", !path.is_empty()).clicked() {
                match std::fs::read_to_string(&path) {
                    Ok(t) => self.yaml = t,
                    Err(e) => self.message = Some((false, format!("Could not read {path}: {e}"))),
                }
            }
            if dialog::plain_button(ui, "Load the current settings", true).clicked() {
                let core = model.core().clone();
                if let Ok(y) = model.rt.block_on(async move { core.settings_yaml().await }) {
                    self.yaml = y;
                }
            }
        });
        kit::field::Field::new("Document")
            .mono()
            .hint("kind: FactorySettings")
            .help(if self.draft.is_empty() {
                "Preview lists what an import would change."
            } else {
                "Save or discard your changes before importing."
            })
            .area(ui, &mut self.yaml, 12);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let has = !self.yaml.trim().is_empty();
            if dialog::plain_button(ui, &icons::label(icons::EYE, "Preview"), has).clicked() {
                let yaml = self.yaml.clone();
                let slot = self.plan.clone();
                model.act(move |m| async move {
                    let r = m
                        .core()
                        .settings_import_plan(&yaml)
                        .await
                        .map(|p| p.into_iter().map(|(k, (a, b))| (k, a, b)).collect())
                        .map_err(|e| format!("{e:#}"));
                    *slot.lock().unwrap() = Some(r);
                    Ok(None)
                });
            }
            let ready = has && self.draft.is_empty() && !self.saving;
            if dialog::go_button(ui, &icons::label(icons::UPLOAD_SIMPLE, "Import"), ready).clicked()
            {
                let yaml = self.yaml.clone();
                let slot = self.outcome.clone();
                self.saving = true;
                model.act(move |m| async move {
                    let o = match m.core().settings_import_yaml(revision, &yaml).await {
                        Ok(s) => Outcome::Saved(s),
                        Err(e) => match e.downcast_ref::<SettingsError>() {
                            Some(SettingsError::Conflict { current }) => {
                                Outcome::Conflict(*current)
                            }
                            _ => Outcome::Failed(format!("{e:#}")),
                        },
                    };
                    *slot.lock().unwrap() = Some(o);
                    Ok(None)
                });
                *self.plan.lock().unwrap() = None;
            }
        });
        if let Some(p) = self.plan.lock().unwrap().as_ref() {
            ui.add_space(8.0);
            match p {
                Ok(rows) if rows.is_empty() => {
                    ui.weak(icons::label(icons::CHECK, "No changes"));
                }
                Ok(rows) => {
                    ui.label(kit::caps(&format!("{} changes", rows.len()), pal.muted));
                    egui::Grid::new("yaml_plan").striped(true).show(ui, |ui| {
                        for (k, a, b) in rows {
                            ui.label(RichText::new(k).monospace());
                            ui.label(RichText::new(config::encode(a)).color(pal.muted));
                            ui.label("→");
                            ui.label(RichText::new(config::encode(b)).color(pal.gold_text));
                            ui.end_row();
                        }
                    });
                }
                Err(e) => {
                    ui.colored_label(pal.red, e);
                }
            }
        }
    }
}

/// Writes the settings YAML to the data folder and copies it.
fn export_yaml(model: &Model) {
    model.act(|m| async move {
        let yaml = m.core().settings_yaml().await?;
        let dir = m.core().data_dir().join("exports");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("settings-{}.yaml", kls_store::now_ms()));
        tokio::fs::write(&path, &yaml).await?;
        m.egui_ctx().copy_text(yaml);
        Ok(Some(Notice::Info(format!(
            "Exported to {} (also copied)",
            path.display()
        ))))
    });
}

/// The kanban binding's last pass as a chip: icon + label, and its colour.
fn kanban_run_chip(
    run: &Option<kls_store::board::kanban::KanbanRun>,
    now: i64,
    pal: &theme::Palette,
) -> (String, Color32) {
    let Some(r) = run else {
        return (icons::label(icons::CLOCK, "Not synced yet"), pal.muted);
    };
    let ago = fmt::ago(now, r.at);
    match r.outcome.as_str() {
        "ok" => (
            icons::label(icons::CHECK_CIRCLE, &format!("Synced {ago}")),
            pal.green,
        ),
        "partial" => (
            icons::label(icons::WARNING, &format!("Partly synced {ago}")),
            pal.amber,
        ),
        "refused" => (
            icons::label(icons::PAUSE, &format!("Held by the kill switch {ago}")),
            pal.muted,
        ),
        "unavailable" => (
            icons::label(icons::PROHIBIT, &format!("Unavailable {ago}")),
            pal.red,
        ),
        _ => (
            icons::label(icons::X_CIRCLE, &format!("Failed {ago}")),
            pal.red,
        ),
    }
}

// ---- the section list and layout ----------------------------------------------

struct Page {
    id: &'static str,
    title: &'static str,
    /// What the search looks in, in lower case.
    words: String,
    dirty: usize,
}

impl Page {
    /// Whether every word of the search starts a word of this section, or is
    /// in its title. ("lease" is not "release".)
    fn has(&self, find: &str) -> bool {
        let title = self.title.to_lowercase();
        find.to_lowercase().split_whitespace().all(|w| {
            title.contains(w)
                || self.words.match_indices(w).any(|(i, _)| {
                    !self.words[..i]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_alphanumeric)
                })
        })
    }
}

/// A value as its box shows it: 5, not 5.0.
fn shown(v: &Value) -> String {
    match v.as_f64() {
        Some(n) => n.to_string(),
        None => config::encode(v),
    }
}

/// One step down a section's page.
#[derive(Debug)]
enum Block {
    Head(&'static str),
    /// Short fields side by side.
    Grid(Vec<&'static Field>),
    /// A field that needs the whole width.
    Wide(&'static Field),
    /// The notice switches, as one choice.
    Tell(Vec<&'static Field>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Control {
    ReadOnly,
    Switch,
    Segments,
    Select,
    Text,
    Number,
    Model,
    Zone,
    Tags(Sep),
    Percents,
}

/// The control a setting gets, from its kind.
fn control(f: &Field) -> Control {
    use kls_core::github::settings as gh;
    match f.kind {
        Kind::ReadOnly => Control::ReadOnly,
        Kind::Bool => Control::Switch,
        Kind::Enum if fits_segments(f) => Control::Segments,
        Kind::Enum => Control::Select,
        Kind::Int | Kind::Pct | Kind::Num => Control::Number,
        Kind::Model => Control::Model,
        Kind::Tz => Control::Zone,
        Kind::IntList => Control::Percents,
        Kind::StrList | Kind::GlobList | Kind::AddrList => Control::Tags(Sep::Comma),
        Kind::Str if f.key == RUN_ON => Control::Select,
        // Windows hold commas themselves: Sat,Sun 02:00-06:00.
        Kind::Str if config::WINDOW_KEYS.contains(&f.key) => Control::Tags(Sep::Semicolon),
        Kind::Str if [gh::INGRESS_EVENTS, gh::CHAT_ROUTES, gh::CHAT_PEOPLE].contains(&f.key) => {
            Control::Tags(Sep::Comma)
        }
        Kind::Str | Kind::Listen => Control::Text,
    }
}

/// A choice's name without its explanation ("Suggest: comments and …").
fn short(label: &'static str) -> &'static str {
    label.split_once(": ").map_or(label, |(s, _)| s)
}

fn choice_chars(f: &Field) -> usize {
    f.options
        .iter()
        .map(|(_, l)| short(l).chars().count())
        .sum()
}

/// Few and short enough to show side by side.
fn fits_segments(f: &Field) -> bool {
    f.options.len() <= 4 && choice_chars(f) <= 48
}

fn wide(f: &Field) -> bool {
    match control(f) {
        Control::Switch | Control::Tags(_) | Control::Percents | Control::ReadOnly => true,
        Control::Segments => choice_chars(f) > 18,
        _ => false,
    }
}

/// A section's fields as laid out. Every field is in it once, but for the
/// ones in `hide`.
fn blocks(s: &'static Section, hide: &[&str]) -> Vec<Block> {
    let tells = |f: &Field| {
        s.id == "notifications"
            && f.kind == Kind::Bool
            && ![config::keys::NOTIFY_DESKTOP, config::keys::NOTIFY_MUTED].contains(&f.key)
    };
    let mut out: Vec<Block> = Vec::new();
    let mut told = false;
    for f in s.fields.iter().filter(|f| !hide.contains(&f.key)) {
        if !f.head.is_empty() {
            out.push(Block::Head(f.head));
        }
        if tells(f) {
            if !told {
                told = true;
                out.push(Block::Tell(s.fields.iter().filter(|f| tells(f)).collect()));
            }
        } else if wide(f) {
            out.push(Block::Wide(f));
        } else if let Some(Block::Grid(row)) = out.last_mut() {
            row.push(f);
        } else {
            out.push(Block::Grid(vec![f]));
        }
    }
    out
}

fn num(f: &Field) -> Num<'static> {
    let (min, max) = if f.max > f.min {
        (f.min, f.max)
    } else {
        (f64::MIN, f64::MAX)
    };
    Num {
        min,
        max,
        step: f.step,
        whole: f.kind != Kind::Num,
        blank: config::default_value(f).is_null(),
        unit: f.unit,
    }
}

/// "50, 80" as "50%", "80%".
fn percents(stored: &str) -> Vec<String> {
    Sep::Comma
        .split(stored)
        .into_iter()
        .map(|n| format!("{n}%"))
        .collect()
}

/// Back to "50, 80", in order and without doubles. What is not a number
/// stays, for the check to name.
fn from_percents(items: &[String]) -> String {
    let mut l: Vec<String> = items
        .iter()
        .map(|i| i.trim().trim_end_matches('%').trim().to_string())
        .collect();
    if l.iter().all(|n| n.parse::<i64>().is_ok()) {
        l.sort_by_key(|n| n.parse::<i64>().unwrap_or(0));
        l.dedup();
    }
    l.join(", ")
}

/// Every zone name this machine knows.
fn zones() -> &'static [String] {
    static ZONES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    ZONES.get_or_init(|| jiff::tz::db().available().map(|n| n.to_string()).collect())
}

/// "must be a number" as "Must be a number."
pub(super) fn sentence(text: &str) -> String {
    let mut c = text.trim().chars();
    let Some(first) = c.next() else {
        return String::new();
    };
    let mut s: String = first.to_uppercase().chain(c).collect();
    if !s.ends_with(['.', '?', '!']) {
        s.push('.');
    }
    s
}

fn save_line(unsaved: usize, invalid: usize, rebased: bool) -> String {
    let s = |n: usize| if n == 1 { "" } else { "s" };
    if invalid > 0 {
        return format!("Fix {invalid} setting{} to save.", s(invalid));
    }
    if unsaved == 0 {
        return "No unsaved changes.".into();
    }
    let mut t = format!("{unsaved} unsaved change{}.", s(unsaved));
    if rebased {
        t.push_str(" The settings were saved elsewhere; your edits sit on the new values.");
    }
    t
}

fn since(at: Option<i64>, reason: &str) -> String {
    let mut t = at
        .map(|at| format!("Since {}", fmt::when(at)))
        .unwrap_or_default();
    if !reason.is_empty() {
        if !t.is_empty() {
            t.push_str(". ");
        }
        t.push_str(reason);
    }
    t
}

fn heading(ui: &mut Ui, title: &str, desc: &str) {
    let p = theme::palette(ui.ctx());
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.label(field::weight(title, 600.0).size(20.0));
        ui.add(egui::Label::new(RichText::new(desc).size(14.0).color(p.muted)).wrap());
    });
}

fn bullets(ui: &mut Ui, lines: &[&str]) {
    for l in lines {
        ui.horizontal_top(|ui| {
            ui.label("•");
            ui.add(egui::Label::new(*l).wrap());
        });
    }
}

enum Seal {
    Save(kls_core::vault::SecretString),
    Test,
    Forget,
}

/// A secret kept in the vault instead of the settings: it is sealed by its
/// own button and never read back.
fn seal_ui(
    ui: &mut Ui,
    label: &str,
    hint: &str,
    help: &str,
    typed: &mut String,
    set: bool,
    test: bool,
) -> Option<Seal> {
    let mut did = None;
    kit::field::Field::new(label)
        .hint(hint)
        .help(help)
        .secret(ui, typed);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let ready = !typed.trim().is_empty();
        if dialog::plain_button(ui, &icons::label(icons::LOCK_SIMPLE, "Seal"), ready).clicked() {
            did = Some(Seal::Save(kls_core::vault::SecretString::new(
                std::mem::take(typed),
            )));
        }
        if set && test && dialog::plain_button(ui, "Send a test", true).clicked() {
            did = Some(Seal::Test);
        }
        if set && dialog::danger_button(ui, "Forget it", true).clicked() {
            did = Some(Seal::Forget);
        }
    });
    did
}

/// One section-list row: a 2px gold left edge and the text colour when
/// selected, muted otherwise; a note on the right. A section the search
/// leaves out is dimmed and cannot be picked.
fn nav_row(
    ui: &mut Ui,
    title: &str,
    note: &(String, Color32),
    selected: bool,
    found: bool,
) -> egui::Response {
    let p = theme::palette(ui.ctx());
    let sense = if found {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), sense);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, found, selected, title));
    let painter = ui.painter_at(rect);
    if selected {
        painter.rect_filled(rect, 0.0, p.panel2);
        painter.rect_filled(
            egui::Rect::from_min_size(rect.min, vec2(2.0, rect.height())),
            0.0,
            p.gold,
        );
    }
    let mut fg = if selected || (resp.hovered() && found) {
        p.text
    } else {
        p.muted
    };
    if !found {
        fg = fg.gamma_multiply(0.45);
    }
    painter.text(
        egui::pos2(rect.left() + 14.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        title,
        egui::FontId::proportional(13.5),
        fg,
    );
    painter.text(
        egui::pos2(rect.right() - 12.0, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        &note.0,
        egui::FontId::proportional(12.0),
        note.1,
    );
    if resp.has_focus() {
        painter.rect_stroke(
            rect,
            0.0,
            Stroke::new(2.0, p.gold_text),
            egui::StrokeKind::Inside,
        );
    }
    if found {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_setting_is_on_its_page_once() {
        kls_engine::defaults::register_settings();
        for s in config::sections() {
            let mut seen: Vec<&str> = Vec::new();
            for b in blocks(s, &[]) {
                match b {
                    Block::Head(t) => assert!(!t.is_empty()),
                    Block::Wide(f) => seen.push(f.key),
                    Block::Grid(l) | Block::Tell(l) => seen.extend(l.iter().map(|f| f.key)),
                }
            }
            let mut want: Vec<&str> = s.fields.iter().map(|f| f.key).collect();
            want.sort();
            seen.sort();
            assert_eq!(seen, want, "{}", s.id);
        }
    }

    #[test]
    fn every_default_survives_its_control_unedited() {
        for f in config::fields() {
            let v = config::default_value(f);
            let buf = shown(&v);
            match control(f) {
                Control::Number => assert!(num(f).ok(&buf), "{}: {buf:?}", f.key),
                Control::Percents => {
                    assert_eq!(from_percents(&percents(&buf)), buf, "{}", f.key)
                }
                Control::Tags(sep) => {
                    let again = sep.join(&sep.split(&buf));
                    assert_eq!(
                        config::validate(f, &Value::String(again)),
                        config::validate(f, &Value::String(buf)),
                        "{}",
                        f.key
                    );
                }
                _ => {}
            }
        }
    }

    #[test]
    fn choices_follow_the_design() {
        let of = |k| control(config::field(k).unwrap());
        for k in ["autonomy.max", "belai.tests.on_fail"] {
            assert_eq!(of(k), Control::Segments, "{k}");
        }
        // By label: a core test lets nothing outside it name this key yet.
        let mode = config::fields().find(|f| f.label == "Default agent mode");
        assert_eq!(control(mode.unwrap()), Control::Segments);
        for k in [
            "notify.events",
            "budget.on_exceed",
            "systemone.below_threshold",
            "signing.email",
            RUN_ON,
        ] {
            assert_eq!(of(k), Control::Select, "{k}");
        }
        assert_eq!(
            of(kls_core::control::keys::MAINTENANCE),
            Control::Tags(Sep::Semicolon)
        );
    }

    #[test]
    fn percents_are_sorted_and_a_wrong_one_is_kept_for_the_check() {
        let l = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            from_percents(&l(&["100%", "50", " 80 %", "50%"])),
            "50, 80, 100"
        );
        assert_eq!(from_percents(&l(&["50%", "half"])), "50, half");
    }

    #[test]
    fn a_window_with_a_comma_stays_one_window() {
        let f = config::field(kls_core::control::keys::MAINTENANCE).unwrap();
        let Control::Tags(sep) = control(f) else {
            panic!("not tags");
        };
        let stored = "Sat,Sun 02:00-06:00; Mon-Fri 23:00-01:00";
        let items = sep.split(stored);
        assert_eq!(items.len(), 2);
        assert_eq!(sep.join(&items), stored);
        assert!(config::validate(f, &Value::String(stored.into())).is_ok());
    }

    #[test]
    fn search_needs_every_word() {
        let p = Page {
            id: "x",
            title: "X",
            words: "join token lifetime".into(),
            dirty: 0,
        };
        assert!(p.has("") && p.has("Token join"));
        assert!(!p.has("token price"));
        assert!(p.has("life") && !p.has("time"));
        assert_eq!(shown(&serde_json::json!(5.0)), "5");
        assert_eq!(shown(&serde_json::json!(0.8)), "0.8");
    }

    #[test]
    fn the_save_line_says_what_is_next() {
        assert_eq!(save_line(0, 0, false), "No unsaved changes.");
        assert_eq!(save_line(1, 0, false), "1 unsaved change.");
        assert_eq!(save_line(3, 2, false), "Fix 2 settings to save.");
        assert_eq!(sentence("must be a number"), "Must be a number.");
    }
}
