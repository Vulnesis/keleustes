//! Workflows screen: the list, the builder (a node-graph canvas drawn with
//! the egui painter, the palette, the inspector, live validation, dry run,
//! publish, enable and versions) and the Schedules view. Owner: M3 engine.
//!
//! egui-snarl was considered for the canvas; its newest release (0.12)
//! needs egui 0.36, so the canvas is our own.

use crate::fmt;
use crate::icons;
use crate::kit;
use crate::kit::dialog::{Act, Dialog, Foot};
use crate::kit::field::{
    Field, Limit, Num, Sep, bar, disclosure, help_line, in_bar, note_edit, row, weight,
};
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::theme::{self, palette};
use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2};
use egui_extras::{Column, TableBuilder};
use kls_engine::dryrun::DryRun;
use kls_engine::graph::{self as g, Edge, Graph, Node, Pos};
use kls_engine::ops::{self, StartRun, TriggerInfo, WorkflowDoc};
use kls_engine::validate::{self, Issue, Level, Mode};
use kls_store::engine::{Run, RunFilter, Schedule, Workflow};
use kls_store::now_ms;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub const READY: bool = true;

const NODE_W: f32 = 220.0;
const NODE_H: f32 = 84.0;
/// The node card's coloured top strip and its kind header below it.
const NODE_STRIP: f32 = 3.0;
const NODE_HEAD: f32 = 26.0;
const PORT_GAP: f32 = 18.0;
/// Canvas dot grid spacing.
const DOT_STEP: f32 = 20.0;

#[derive(Clone)]
struct Row {
    w: Workflow,
    last: Option<Run>,
    /// Why the workflow cannot start (no provider for a model step).
    blocked: Option<String>,
    /// Trigger summary, attached repositories, runs in 7 days
    /// (`ops::workflow_list_stats`).
    stats: ops::ListStats,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Workflows,
    Schedules,
}

#[derive(Clone, PartialEq)]
enum Sel {
    None,
    Node(String),
    Edge(usize),
}

struct Editor {
    wf_id: String,
    version: i64,
    revision: i64,
    graph: Graph,
    /// Hash of the graph the store holds (dirty when ours differs).
    base_sha: String,
    /// The store changed under local edits.
    stale: bool,
    sel: Sel,
    pan: Vec2,
    link: Option<(String, String)>,
    dry: Option<DryRun>,
    note: String,
    /// The repository a dry run pretends to run on.
    dry_repo: String,
    /// The publish panel (note, problems, triggers) is open.
    confirm_publish: bool,
    json_buf: Option<(String, String)>,
    show_versions: bool,
    rename: Option<(String, String)>,
    confirm_archive: bool,
    /// The code window is open, as YAML (true) or JSON.
    code_view: Option<bool>,
}

impl Editor {
    fn new(doc: &WorkflowDoc) -> Self {
        let (version, revision, mut graph) = doc.editable();
        let base_sha = graph.sha256();
        layout_missing(&mut graph);
        Self {
            wf_id: doc.workflow.id.clone(),
            version,
            revision,
            // Positions filled in for display do not make the draft dirty.
            base_sha: if graph.sha256() == base_sha {
                base_sha
            } else {
                graph.sha256()
            },
            graph,
            stale: false,
            sel: Sel::None,
            pan: Vec2::new(20.0, 20.0),
            link: None,
            dry: None,
            note: String::new(),
            dry_repo: String::new(),
            confirm_publish: false,
            json_buf: None,
            show_versions: false,
            rename: None,
            confirm_archive: false,
            code_view: None,
        }
    }

    fn dirty(&self) -> bool {
        self.graph.sha256() != self.base_sha
    }

    /// Takes in what the store now has.
    fn sync(&mut self, doc: &WorkflowDoc) {
        let (version, revision, mut graph) = doc.editable();
        layout_missing(&mut graph);
        let sha = graph.sha256();
        if sha == self.base_sha && version == self.version && revision == self.revision {
            return;
        }
        if !self.dirty() {
            self.graph = graph;
            self.json_buf = None;
            self.base_sha = sha;
            self.version = version;
            self.revision = revision;
            self.stale = false;
        } else if self.graph.sha256() == sha {
            // Our save landed.
            self.base_sha = sha;
            self.version = version;
            self.revision = revision;
            self.stale = false;
        } else {
            self.stale = true;
        }
    }

    fn reload(&mut self, doc: &WorkflowDoc) {
        let keep = (self.pan, self.show_versions);
        *self = Editor::new(doc);
        (self.pan, self.show_versions) = keep;
    }
}

/// Gives nodes without a position a place by depth in the graph.
fn layout_missing(graph: &mut Graph) {
    if graph.nodes.iter().all(|n| n.position.is_some()) {
        return;
    }
    let order = validate::topo_order(graph);
    let mut depth: HashMap<String, usize> = HashMap::new();
    for id in &order {
        let d = graph
            .edges
            .iter()
            .filter(|e| &e.to == id && !e.is_loop)
            .filter_map(|e| depth.get(&e.from))
            .map(|d| d + 1)
            .max()
            .unwrap_or(0);
        depth.insert(id.clone(), d);
    }
    let mut rows: HashMap<usize, usize> = HashMap::new();
    for n in graph.nodes.iter_mut() {
        let d = depth.get(&n.id).copied().unwrap_or(0);
        let r = rows.entry(d).or_insert(0);
        if n.position.is_none() {
            n.position = Some(Pos {
                x: 40.0 + d as f32 * 280.0,
                y: 60.0 + *r as f32 * 130.0,
            });
        }
        *r += 1;
    }
}

pub struct Screen {
    tab: Tab,
    list: Loader<Arc<Vec<Row>>>,
    selected: Arc<Mutex<Option<String>>>,
    detail: Loader<Option<Arc<WorkflowDoc>>>,
    schedules: Loader<Arc<Vec<(Schedule, String)>>>,
    /// Models, nodes, crews and the settings a blank field follows.
    pickers: Loader<(Pickers, Vec<kls_store::vault::Crew>)>,
    editor: Option<Editor>,
    new_name: Option<String>,
    filter: String,
    /// Schedules: kind filter, the row being re-timed and the new-schedule form.
    sched_kind: String,
    retime: Option<(String, String, String)>,
    new_sched: Option<(String, String, String)>,
}

impl Screen {
    pub fn new(model: &Model) -> Self {
        let list = Loader::new(
            model,
            &[
                "workflow.",
                "run.",
                "schedule.",
                "budget.provider",
                "vault.",
                "github.",
            ],
            |core| async move {
                let mut rows = Vec::new();
                let mut list_stats = ops::workflow_list_stats(&core).await?;
                let catalogue = core.store().providers().await?;
                let open: Vec<String> = catalogue
                    .iter()
                    .filter(|p| p.factory)
                    .map(|p| p.id.clone())
                    .collect();
                let known: Vec<String> = catalogue.into_iter().map(|p| p.id).collect();
                for w in core.store().workflows(false).await? {
                    let g = match core
                        .store()
                        .workflow_version(&w.id, w.published_version.max(w.draft_version))
                        .await?
                    {
                        Some(v) => Graph::parse(&v.graph_json).unwrap_or_default(),
                        None => Graph::default(),
                    };
                    // The same check start_run refuses a run by.
                    let blocked = ops::model_block(&g, &open, &known);
                    let last = core
                        .store()
                        .runs(&RunFilter {
                            workflow_id: Some(w.id.clone()),
                            limit: 1,
                            ..Default::default()
                        })
                        .await?
                        .into_iter()
                        .next();
                    let stats = list_stats.remove(&w.id).unwrap_or_default();
                    rows.push(Row {
                        w,
                        last,
                        blocked,
                        stats,
                    });
                }
                Ok(Arc::new(rows))
            },
        );
        let selected: Arc<Mutex<Option<String>>> = Arc::default();
        let sel = selected.clone();
        let detail = Loader::new(model, &["workflow.", "schedule."], move |core| {
            let id = sel.lock().unwrap().clone();
            async move {
                match id {
                    Some(id) => Ok(ops::workflow_doc(&core, &id).await?.map(Arc::new)),
                    None => Ok(None),
                }
            }
        });
        let schedules = Loader::new(model, &["schedule.", "workflow."], |core| async move {
            let names: HashMap<String, String> = core
                .store()
                .workflows(true)
                .await?
                .into_iter()
                .map(|w| (w.id, w.name))
                .collect();
            Ok(Arc::new(
                core.store()
                    .schedules()
                    .await?
                    .into_iter()
                    .map(|s| {
                        let n = names.get(&s.workflow_id).cloned().unwrap_or_default();
                        (s, n)
                    })
                    .collect(),
            ))
        });
        Self {
            tab: Tab::Workflows,
            list,
            selected,
            detail,
            schedules,
            pickers: Loader::new(
                model,
                &["budget.provider", "node.", "crew.", "settings."],
                |core| async move {
                    let mut models = Vec::new();
                    for p in core.store().providers().await? {
                        for m in &p.models {
                            models.push(format!("{}/{m}", p.id));
                        }
                    }
                    let nodes = core
                        .store()
                        .nodes()
                        .await?
                        .into_iter()
                        .filter(|n| n.revoked_at.is_none())
                        .map(|n| (n.id, n.name))
                        .collect();
                    let crews = core.store().crews().await?;
                    let set = kls_core::audit::config::Effective::load(&core).await.ok();
                    let mut pk = Pickers {
                        models,
                        nodes,
                        tz: ops::settings_tz(&core).await,
                        ..Default::default()
                    };
                    if let Some(s) = set {
                        pk.missed = s.schedules_missed;
                        pk.run_on = s.run_on;
                        pk.confidence = Some(s.min_confidence);
                    }
                    Ok((pk, crews))
                },
            ),
            editor: None,
            new_name: None,
            filter: String::new(),
            sched_kind: String::new(),
            retime: None,
            new_sched: None,
        }
    }

    /// Opens a workflow (id or slug) in the builder.
    pub fn focus(&mut self, id: &str) {
        self.tab = Tab::Workflows;
        match id {
            // The cockpit's "New workflow": the create dialog.
            "new" | "?new=1" | "new=1" => {
                self.open(None);
                self.new_name = Some(String::new());
            }
            "schedules" => self.tab = Tab::Schedules,
            _ => self.open(Some(id.to_string())),
        }
    }

    fn open(&mut self, id: Option<String>) {
        *self.selected.lock().unwrap() = id;
        self.editor = None;
        self.detail.reload();
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        if let Some(Ok((pk, c))) = self.pickers.get() {
            set_pickers(pk);
            set_defined_crews(c);
        }
        let in_builder = self.tab == Tab::Workflows && self.selected.lock().unwrap().is_some();
        // The builder carries its own header (the workflow's name).
        if !in_builder {
            let (tab, new_name) = (&mut self.tab, &mut self.new_name);
            kit::page_header(ui, icons::TREE_STRUCTURE, "Workflows", |ui| {
                if *tab == Tab::Workflows {
                    if theme::primary_button(ui, &icons::label(icons::PLUS, "New workflow"))
                        .clicked()
                    {
                        *new_name = Some(String::new());
                    }
                    if kit::ghost_button(ui, &icons::label(icons::STACK, "Template")).clicked() {
                        model.go(crate::Screen::Templates, None);
                    }
                    ui.add_space(8.0);
                }
                if kit::tab_rich(
                    ui,
                    RichText::new(icons::label(icons::CALENDAR, "Schedules")),
                    *tab == Tab::Schedules,
                    30.0,
                )
                .clicked()
                {
                    *tab = Tab::Schedules;
                }
                if kit::tab_rich(
                    ui,
                    RichText::new(icons::label(icons::LIST, "Workflows")),
                    *tab == Tab::Workflows,
                    30.0,
                )
                .clicked()
                {
                    *tab = Tab::Workflows;
                }
            });
        }
        match self.tab {
            Tab::Schedules => self.schedules_ui(ui, model),
            Tab::Workflows => {
                let sel = self.selected.lock().unwrap().clone();
                match sel {
                    None => self.list_ui(ui, model),
                    Some(_) => self.builder_ui(ui, model),
                }
            }
        }
        self.new_dialog(ui.ctx(), model);
    }

    // ---- list --------------------------------------------------------------

    fn list_ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        Field::search("Filter")
            .width(260.0)
            .text(ui, &mut self.filter);
        ui.add_space(10.0);
        let rows = match self.list.get() {
            Some(Ok(r)) => r,
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
                return;
            }
            None => {
                ui.spinner();
                return;
            }
        };
        if rows.is_empty() {
            kit::card(ui)
                .inner_margin(egui::Margin::same(16))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    kit::empty(ui, icons::TREE_STRUCTURE, "No workflows");
                    ui.horizontal(|ui| {
                        if kit::ghost_button(ui, &icons::label(icons::STACK, "Template")).clicked()
                        {
                            model.go(crate::Screen::Templates, None);
                        }
                    });
                });
            return;
        }
        let q = self.filter.to_lowercase();
        let now = now_ms();
        let mut open = None;
        let p = palette(ui.ctx());
        kit::card(ui)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                TableBuilder::new(ui)
                    .id_salt("workflows_table")
                    .striped(false)
                    .resizable(true)
                    .sense(Sense::click())
                    .column(Column::auto().at_least(240.0))
                    .column(Column::auto().at_least(100.0))
                    .column(Column::auto().at_least(160.0))
                    .column(Column::auto().at_least(60.0))
                    .column(Column::auto().at_least(60.0))
                    .column(Column::auto().at_least(120.0))
                    .column(Column::auto().at_least(140.0))
                    .column(Column::remainder().at_least(120.0))
                    .column(Column::auto())
                    .header(30.0, |mut h| {
                        for t in [
                            "Workflow", "State", "Trigger", "Repos", "Runs 7d", "Version",
                            "Last run", "Updated", "",
                        ] {
                            h.col(|ui| {
                                kit::th(ui, t);
                                kit::header_rule(ui);
                            });
                        }
                    })
                    .body(|mut body| {
                        for r in rows.iter().filter(|r| {
                            q.is_empty()
                                || r.w.name.to_lowercase().contains(&q)
                                || r.w.slug.contains(&q)
                        }) {
                            body.row(36.0, |mut row| {
                                row.col(|ui| {
                                    ui.label(
                                        RichText::new(icons::label(
                                            icons::TREE_STRUCTURE,
                                            &r.w.name,
                                        ))
                                        .strong(),
                                    )
                                    .on_hover_text(&r.w.slug);
                                    if let Some(why) = &r.blocked {
                                        kit::chip(
                                            ui,
                                            &icons::label(icons::PROHIBIT, "blocked"),
                                            p.red,
                                        )
                                        .on_hover_text(why);
                                    }
                                    if r.w.origin == "system" {
                                        kit::chip(
                                            ui,
                                            if r.w.customised {
                                                "customised"
                                            } else {
                                                "default"
                                            },
                                            p.muted,
                                        );
                                    }
                                });
                                row.col(|ui| {
                                    if r.w.status == "published" {
                                        let on = r.w.enabled;
                                        if kit::toggle_chip(
                                            ui,
                                            &icons::label(
                                                icons::POWER,
                                                if on { "on" } else { "off" },
                                            ),
                                            on,
                                        )
                                        .on_hover_text(if on { "Turn off" } else { "Turn on" })
                                        .clicked()
                                        {
                                            let id = r.w.id.clone();
                                            model.act(move |m| async move {
                                                kls_engine::ops::set_workflow_enabled(
                                                    m.core(),
                                                    &id,
                                                    !on,
                                                )
                                                .await?;
                                                Ok(None)
                                            });
                                        }
                                    } else {
                                        kit::chip(ui, "draft", p.gold_text);
                                    }
                                });
                                row.col(|ui| {
                                    let t = &r.stats.triggers;
                                    if t.is_empty() {
                                        ui.label(RichText::new("None").color(p.muted));
                                    } else {
                                        ui.label(
                                            RichText::new(icons::label(trigger_icon(t), t))
                                                .monospace(),
                                        );
                                    }
                                });
                                row.col(|ui| {
                                    ui.label(icons::label(
                                        icons::GIT_BRANCH,
                                        &r.stats.repos.to_string(),
                                    ))
                                    .on_hover_text(scope_hover(&r.stats.scope));
                                });
                                row.col(|ui| {
                                    let n = r.stats.runs_7d;
                                    ui.label(
                                        RichText::new(icons::label(icons::PLAY, &n.to_string()))
                                            .color(if n == 0 { p.muted } else { p.text }),
                                    );
                                });
                                row.col(|ui| {
                                    let mut s = String::new();
                                    if r.w.published_version > 0 {
                                        s.push_str(&format!("v{}", r.w.published_version));
                                    }
                                    if r.w.draft_version > 0 {
                                        if !s.is_empty() {
                                            s.push_str(" · ");
                                        }
                                        s.push_str(&format!("v{} draft", r.w.draft_version));
                                    }
                                    ui.label(RichText::new(s).monospace().color(p.muted));
                                });
                                row.col(|ui| match &r.last {
                                    Some(run) => {
                                        let c = status_color(ui, &run.status);
                                        ui.horizontal(|ui| {
                                            kit::dot(ui, c);
                                            ui.label(
                                                RichText::new(run.status.replace('_', " "))
                                                    .color(c),
                                            );
                                        })
                                        .response
                                        .on_hover_text(fmt::when(run.created_at));
                                    }
                                    None => {
                                        ui.label(RichText::new("None").color(p.muted));
                                    }
                                });
                                row.col(|ui| {
                                    ui.label(
                                        RichText::new(fmt::ago(now, r.w.updated_at)).color(p.muted),
                                    );
                                });
                                row.col(|ui| {
                                    if ui
                                        .button(icons::ARROW_RIGHT)
                                        .on_hover_text("Open")
                                        .clicked()
                                    {
                                        open = Some(r.w.id.clone());
                                    }
                                });
                                if row.response().clicked() {
                                    open = Some(r.w.id.clone());
                                }
                            });
                        }
                    });
            });
        if let Some(id) = open {
            self.open(Some(id));
        }
    }

    fn new_dialog(&mut self, ctx: &egui::Context, model: &Model) {
        let Some(name) = self.new_name.as_mut() else {
            return;
        };
        let act = Dialog::new("new_workflow", icons::TREE_STRUCTURE, "New workflow")
            .width(480.0)
            .show(ctx, |d| {
                let opened = d.opened;
                let enter = d.body(|ui| {
                    let r = Field::new("Name")
                        .hint("Nightly dependency check")
                        .focus(opened)
                        .text(ui, name);
                    note(ui, "Starts as a draft with one manual trigger.");
                    r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
                });
                let act = d.foot(Foot::new("Create draft").icon(icons::PLUS));
                if enter { Act::Go } else { act }
            });
        if act == Act::Go {
            let name = name.trim().to_string();
            model.act(move |m| async move {
                let w = ops::create_workflow(
                    m.core(),
                    ops::NewWorkflow {
                        name,
                        ..Default::default()
                    },
                )
                .await?;
                m.go(crate::Screen::Workflows, Some(w.id));
                Ok(None)
            });
        }
        if act != Act::None {
            self.new_name = None;
        }
    }

    // ---- builder -----------------------------------------------------------

    fn builder_ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        let doc = match self.detail.get() {
            Some(Ok(Some(d))) => d,
            Some(Ok(None)) => {
                ui.weak(icons::label(icons::WARNING, "Workflow not found"));
                if ui.button(icons::label(icons::ARROW_LEFT, "Back")).clicked() {
                    self.open(None);
                }
                return;
            }
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
                return;
            }
            None => {
                ui.spinner();
                return;
            }
        };
        // The loader may still hold the previous workflow for a frame.
        let want = self.selected.lock().unwrap().clone().unwrap_or_default();
        if doc.workflow.id != want && doc.workflow.slug != want {
            ui.spinner();
            return;
        }
        match &mut self.editor {
            Some(ed) if ed.wf_id == doc.workflow.id => ed.sync(&doc),
            _ => self.editor = Some(Editor::new(&doc)),
        }
        let mut back = false;
        {
            let ed = self.editor.as_mut().unwrap();
            let issues = validate::validate(&ed.graph, Mode::Publish);
            let p = palette(ui.ctx());
            egui::Panel::top("wf_header")
                .frame(egui::Frame::new().inner_margin(egui::Margin {
                    left: 0,
                    right: 0,
                    top: 0,
                    bottom: 12,
                }))
                .show_separator_line(false)
                .show(ui, |ui| {
                    back = header_ui(ui, model, ed, &doc, &issues);
                });
            // Narrow: the palette becomes a strip on top and the inspector
            // a panel under the canvas.
            let narrow = ui.available_width() < 900.0;
            let side_frame = kit::card(ui).inner_margin(egui::Margin::same(14));
            if narrow {
                egui::Panel::top("wf_palette_strip")
                    .frame(side_frame)
                    .show_separator_line(false)
                    .show(ui, |ui| palette_ui(ui, ed, true));
            } else {
                egui::Panel::left("wf_palette")
                    .frame(side_frame)
                    .resizable(false)
                    .show_separator_line(false)
                    .exact_size(200.0)
                    .show(ui, |ui| palette_ui(ui, ed, false));
            }
            let inspector_frame = kit::glow(ui).inner_margin(egui::Margin {
                left: 16,
                right: 4,
                top: 16,
                bottom: 16,
            });
            let inspector = |ui: &mut egui::Ui, ed: &mut Editor| {
                egui::ScrollArea::vertical()
                    .id_salt("wf_inspector_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_max_width(ui.available_width() - 12.0);
                        ui.scope(|ui| inspector_ui(ui, ed));
                        ui.add_space(10.0);
                        issues_ui(ui, ed, &issues);
                        if let Some(d) = ed.dry.clone() {
                            ui.add_space(10.0);
                            dry_run_ui(ui, &d, &ed.graph);
                        }
                        schedules_block(ui, &doc.schedules);
                    });
            };
            if narrow {
                egui::Panel::bottom("wf_inspector_bottom")
                    .frame(inspector_frame)
                    .resizable(true)
                    .show_separator_line(false)
                    .default_size(300.0)
                    .min_size(160.0)
                    .show(ui, |ui| inspector(ui, ed));
            } else {
                egui::Panel::right("wf_inspector")
                    .frame(inspector_frame)
                    .resizable(true)
                    .show_separator_line(false)
                    .default_size(340.0)
                    .min_size(280.0)
                    .max_size(460.0)
                    .show(ui, |ui| inspector(ui, ed));
            }
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::NONE
                        .fill(p.bg)
                        .stroke(Stroke::new(1.0, p.line)),
                )
                .show(ui, |ui| canvas_ui(ui, ed, &issues));
            versions_window(ui.ctx(), model, ed, &doc);
            code_window(ui.ctx(), model, ed, &doc);
            rename_window(ui.ctx(), model, ed);
        }
        if back {
            self.open(None);
        }
    }

    // ---- schedules ---------------------------------------------------------

    fn schedules_ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        let rows = match self.schedules.get() {
            Some(Ok(r)) => r,
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
                return;
            }
            None => {
                ui.spinner();
                return;
            }
        };
        if rows.is_empty() {
            kit::card(ui)
                .inner_margin(egui::Margin::same(16))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    kit::empty(ui, icons::CALENDAR, "No schedules");
                })
                .response
                .on_hover_text("Publish a workflow with a schedule, card or event trigger");
            return;
        }
        let now = now_ms();
        let mut open = None;
        let p = palette(ui.ctx());
        let workflows: Vec<(String, String)> = self
            .list
            .get()
            .and_then(|r| r.ok())
            .map(|l| {
                l.iter()
                    .filter(|r| r.w.status == "published")
                    .map(|r| (r.w.id.clone(), r.w.name.clone()))
                    .collect()
            })
            .unwrap_or_default();
        ui.horizontal_wrapped(|ui| {
            for k in ["", "cron", "kanban", "event", "webhook", "label"] {
                let n = rows
                    .iter()
                    .filter(|(s, _)| k.is_empty() || s.kind == k)
                    .count();
                let label = if k.is_empty() { "All" } else { kind_word(k) };
                if kit::toggle_chip(ui, &format!("{label} {n}"), self.sched_kind == k).clicked() {
                    self.sched_kind = k.to_string();
                }
            }
            if self.new_sched.is_none()
                && !workflows.is_empty()
                && theme::primary_button(ui, &icons::label(icons::PLUS, "New schedule")).clicked()
            {
                self.new_sched = Some((workflows[0].0.clone(), "0 9 * * 1-5".into(), zone_of("")));
            }
        });
        self.schedule_dialogs(ui.ctx(), model, &workflows);
        let kind = self.sched_kind.clone();
        let rows: Vec<&(Schedule, String)> = rows
            .iter()
            .filter(|(s, _)| kind.is_empty() || s.kind == kind)
            .collect();
        let mut retime = None;
        kit::card(ui)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                TableBuilder::new(ui)
                    .id_salt("schedules_table")
                    .striped(false)
                    .resizable(true)
                    .sense(Sense::click())
                    .column(Column::auto().at_least(40.0))
                    .column(Column::auto().at_least(200.0))
                    .column(Column::auto().at_least(90.0))
                    .column(Column::auto().at_least(260.0))
                    .column(Column::auto().at_least(160.0))
                    .column(Column::remainder().at_least(110.0))
                    .header(30.0, |mut h| {
                        for t in ["On", "Workflow", "Kind", "When", "Next", "Last"] {
                            h.col(|ui| {
                                kit::th(ui, t);
                                kit::header_rule(ui);
                            });
                        }
                    })
                    .body(|mut body| {
                        for (s, name) in rows.iter().map(|r| (&r.0, &r.1)) {
                            body.row(34.0, |mut row| {
                                row.col(|ui| {
                                    let mut on = s.enabled;
                                    if Field::bare(format!("{name}, on"))
                                        .salt(&s.id)
                                        .check(ui, &mut on)
                                        .changed()
                                    {
                                        let id = s.id.clone();
                                        model.act(move |m| async move {
                                            ops::set_schedule_enabled(m.core(), &id, on).await?;
                                            Ok(None)
                                        });
                                    }
                                });
                                row.col(|ui| {
                                    ui.label(RichText::new(name).strong());
                                });
                                row.col(|ui| {
                                    let i = match s.kind.as_str() {
                                        "cron" => icons::CLOCK,
                                        "kanban" => icons::KANBAN,
                                        _ => icons::LIGHTNING,
                                    };
                                    kit::chip(ui, &icons::label(i, kind_word(&s.kind)), p.cyan);
                                });
                                row.col(|ui| {
                                    ui.label(schedule_text(s)).on_hover_text(&s.cron);
                                    if s.kind == "cron"
                                        && ui
                                            .small_button(icons::PENCIL_SIMPLE)
                                            .on_hover_text("Change schedule")
                                            .clicked()
                                    {
                                        retime = Some((s.id.clone(), s.cron.clone(), s.tz.clone()));
                                    }
                                });
                                row.col(|ui| match s.next_run_at.filter(|_| s.enabled) {
                                    Some(t) => {
                                        ui.label(RichText::new(fmt::when(t)).monospace());
                                    }
                                    None => {
                                        ui.label(RichText::new("None").color(p.muted));
                                    }
                                });
                                row.col(|ui| {
                                    match s.last_fired_at {
                                        Some(t) => {
                                            ui.label(
                                                RichText::new(fmt::ago(now, t)).color(p.muted),
                                            );
                                        }
                                        None => {
                                            ui.label(RichText::new("None").color(p.muted));
                                        }
                                    }
                                    ui.menu_button(icons::DOTS_THREE, |ui| {
                                        if ui
                                            .button(icons::label(icons::TRASH, "Delete trigger"))
                                            .clicked()
                                        {
                                            let id = s.id.clone();
                                            model.act(move |m| async move {
                                                let p = ops::delete_schedule(m.core(), &id).await?;
                                                Ok(Some(Notice::Info(format!(
                                                    "Published v{}",
                                                    p.version
                                                ))))
                                            });
                                            ui.close();
                                        }
                                    });
                                });
                                if row.response().clicked() {
                                    open = Some(s.workflow_id.clone());
                                }
                            });
                        }
                    });
            });
        if retime.is_some() {
            self.retime = retime;
        }
        if let Some(id) = open {
            self.tab = Tab::Workflows;
            self.open(Some(id));
        }
    }
    /// New schedule, and a new time for one that exists. Both publish a new
    /// version of the workflow.
    fn schedule_dialogs(
        &mut self,
        ctx: &egui::Context,
        model: &Model,
        workflows: &[(String, String)],
    ) {
        let say = "Publishes a new version of the workflow";
        if let Some((wf, cron, tz)) = self.new_sched.as_mut() {
            let act = Dialog::new("new_schedule", icons::CALENDAR, "New schedule").show(ctx, |d| {
                d.body(|ui| {
                    Field::new("Workflow").select(ui, wf, workflows);
                    cron_fields(ui, cron, tz);
                });
                d.foot(
                    Foot::new("Add schedule")
                        .icon(icons::PLUS)
                        .say(say)
                        .ready(schedule_ok(cron, tz)),
                )
            });
            if act == Act::Go {
                let (wf, cron, tz) = (wf.clone(), cron.clone(), zone_to_store(tz));
                model.act(move |m| async move {
                    let p = ops::add_cron_schedule(m.core(), &wf, &cron, &tz).await?;
                    Ok(Some(Notice::Info(format!("Published v{}", p.version))))
                });
            }
            if act != Act::None {
                self.new_sched = None;
            }
        }
        if let Some((id, cron, tz)) = self.retime.as_mut() {
            let act =
                Dialog::new("retime_schedule", icons::CALENDAR, "Change schedule").show(ctx, |d| {
                    d.body(|ui| cron_fields(ui, cron, tz));
                    d.foot(
                        Foot::new("Change schedule")
                            .icon(icons::CHECK)
                            .say(say)
                            .ready(schedule_ok(cron, tz)),
                    )
                });
            if act == Act::Go {
                let (id, cron, tz) = (id.clone(), cron.clone(), zone_to_store(tz));
                model.act(move |m| async move {
                    let p = ops::retime_schedule(m.core(), &id, &cron, &tz).await?;
                    Ok(Some(Notice::Info(format!("Published v{}", p.version))))
                });
            }
            if act != Act::None {
                self.retime = None;
            }
        }
    }
}

// ---- builder parts ----------------------------------------------------------

/// Returns true to go back to the list.
fn header_ui(
    ui: &mut egui::Ui,
    model: &Model,
    ed: &mut Editor,
    doc: &WorkflowDoc,
    issues: &[Issue],
) -> bool {
    let w = &doc.workflow;
    let p = palette(ui.ctx());
    let mut back = false;
    let errors = issues.iter().filter(|i| i.level == Level::Error).count();
    ui.horizontal_wrapped(|ui| {
        if kit::ghost_button(ui, icons::ARROW_LEFT)
            .on_hover_text("Back to workflows")
            .clicked()
        {
            back = true;
        }
        ui.label(
            RichText::new(icons::TREE_STRUCTURE)
                .size(28.0)
                .color(p.gold_text),
        );
        ui.label(RichText::new(&w.name).size(28.0).strong());
        if ui
            .small_button(icons::PENCIL_SIMPLE)
            .on_hover_text("Rename")
            .clicked()
        {
            ed.rename = Some((w.name.clone(), w.description.clone()));
        }
        if w.published_version > 0 {
            let (t, c) = if w.enabled {
                (
                    format!("v{} published · enabled", w.published_version),
                    p.green,
                )
            } else {
                (format!("v{} published · off", w.published_version), p.muted)
            };
            kit::chip(ui, &t, c);
        }
        if w.draft_version > 0 || ed.dirty() {
            let mut t = if w.draft_version > 0 {
                format!("draft v{}", w.draft_version)
            } else {
                "draft".to_string()
            };
            if errors > 0 {
                t.push_str(&format!(
                    " · {errors} issue{}",
                    if errors == 1 { "" } else { "s" }
                ));
            }
            kit::chip(ui, &t, p.gold_text);
        }
        if ed.dirty() {
            kit::chip(ui, &icons::label(icons::DOT_OUTLINE, "unsaved"), p.amber);
        }
        if ed.stale {
            kit::chip(
                ui,
                &icons::label(icons::WARNING, "changed elsewhere"),
                p.red,
            );
            if kit::ghost_button(ui, &icons::label(icons::ARROW_CLOCKWISE, "Reload")).clicked() {
                ed.reload(doc);
            }
        }
    });
    ui.add_space(6.0);
    bar(ui, |ui| {
        let id = w.id.clone();
        if ui
            .add_enabled_ui(ed.dirty(), |ui| {
                kit::ghost_button(ui, &icons::label(icons::FLOPPY_DISK, "Save"))
            })
            .inner
            .on_hover_text("Save draft")
            .clicked()
        {
            let (rev, graph) = (ed.revision, ed.graph.clone());
            model.act(move |m| async move {
                ops::save_draft(m.core(), &id, rev, &graph).await?;
                Ok(Some(Notice::Info("Draft saved".into())))
            });
        }
        let (lo, hi) = kls_engine::dryrun::estimate(&ed.graph);
        ui.label(
            RichText::new(icons::label(
                icons::CPU,
                &format!("{} to {}", short_tokens(lo), short_tokens(hi)),
            ))
            .color(theme::palette(ui.ctx()).muted),
        )
        .on_hover_text("Tokens per run (estimate)");
        if kit::ghost_button(ui, &icons::label(icons::CODE, "YAML"))
            .on_hover_text("View, copy or download the workflow as YAML or JSON")
            .clicked()
        {
            ed.code_view = match ed.code_view {
                Some(_) => None,
                None => Some(true),
            };
        }
        in_bar(ui, 230.0, |ui| {
            Field::bare("Repository for dry run")
                .icon(icons::GIT_BRANCH)
                .text(ui, &mut ed.dry_repo);
        });
        if kit::ghost_button(ui, &icons::label(icons::EYE, "Dry run"))
            .on_hover_text("Walk the graph without dispatching anything")
            .clicked()
        {
            let repo = ed.dry_repo.trim().to_lowercase();
            let sample = if repo.is_empty() {
                Value::Null
            } else {
                json!({ "run": { "repo": repo }, "event": { "data": { "repo": repo } }, "inputs": {}, "steps": {} })
            };
            ed.dry = Some(kls_engine::dry_run(&ed.graph, &sample));
        }
        let can_publish = errors == 0 && (ed.dirty() || w.draft_version > 0);
        // The engine keeps this much of it.
        let note = Field::bare("Note for this version").icon(icons::NOTE);
        if in_bar(ui, 230.0, |ui| note.text(ui, &mut ed.note).changed()) {
            ed.note = ed.note.chars().take(1000).collect();
        }
        // Confirm is the main action once it shows.
        let asking = ed.confirm_publish && can_publish;
        let publish = ui
            .add_enabled_ui(can_publish && !asking, |ui| {
                let label = icons::label(icons::ROCKET, "Publish");
                if asking {
                    kit::ghost_button(ui, &label)
                } else {
                    theme::primary_button(ui, &label)
                }
            })
            .inner
            .on_disabled_hover_text(if errors > 0 {
                format!("{errors} problems to fix first")
            } else {
                "Nothing new to publish".into()
            });
        if publish.clicked() {
            ed.confirm_publish = true;
        }
        let mut confirmed = false;
        if ed.confirm_publish && can_publish {
            let warnings = kls_engine::validate(&ed.graph, kls_engine::Mode::Publish)
                .iter()
                .filter(|i| i.level == kls_engine::Level::Warn)
                .count();
            let triggers: Vec<String> = ed
                .graph
                .triggers()
                .map(|n| format!("{} · {}", n.title, step_summary(n)))
                .collect();
            ui.label(
                RichText::new(icons::label(
                    icons::ROCKET,
                    &format!("{warnings} warnings · {} triggers", triggers.len()),
                ))
                .color(theme::palette(ui.ctx()).muted),
            )
            .on_hover_text(triggers.join("\n"));
            if theme::primary_button(ui, &icons::label(icons::CHECK, "Confirm")).clicked() {
                confirmed = true;
                ed.confirm_publish = false;
            }
            if kit::ghost_button(ui, icons::X)
                .on_hover_text("Back")
                .clicked()
            {
                ed.confirm_publish = false;
            }
        }
        if confirmed {
            let id = w.id.clone();
            let (rev, graph, dirty, note) =
                (ed.revision, ed.graph.clone(), ed.dirty(), ed.note.clone());
            let draft = w.draft_version;
            model.act(move |m| async move {
                let version = if dirty {
                    ops::save_draft(m.core(), &id, rev, &graph).await?.version
                } else {
                    draft
                };
                let p = ops::publish(m.core(), &id, version, &note).await?;
                Ok(Some(Notice::Info(format!(
                    "Published v{} with {} triggers",
                    p.version,
                    p.schedules.len()
                ))))
            });
            ed.note.clear();
        }
        if w.draft_version > 0
            && w.published_version > 0
            && kit::ghost_button(ui, &icons::label(icons::ARROW_COUNTER_CLOCKWISE, "Discard"))
                .on_hover_text("Discard draft")
                .clicked()
        {
            let id = w.id.clone();
            model.act(move |m| async move {
                ops::discard_draft(m.core(), &id).await?;
                Ok(Some(Notice::Info("Draft discarded".into())))
            });
        }
        if w.published_version > 0 {
            let mut on = w.enabled;
            if Field::new("Enabled").check(ui, &mut on).changed() {
                let id = w.id.clone();
                model.act(move |m| async move {
                    ops::set_workflow_enabled(m.core(), &id, on).await?;
                    Ok(None)
                });
            }
            if ui
                .add_enabled_ui(w.enabled, |ui| {
                    kit::ghost_button(ui, &icons::label(icons::PLAY, "Run"))
                })
                .inner
                .on_hover_text("Start a run of the published version")
                .clicked()
            {
                let id = w.id.clone();
                model.act(move |m| async move {
                    let out = ops::start_run(
                        m.core(),
                        StartRun {
                            workflow_id: id,
                            trigger: TriggerInfo {
                                kind: "manual".into(),
                                label: "started by hand".into(),
                                ..Default::default()
                            },
                            ..Default::default()
                        },
                    )
                    .await?;
                    match out.run() {
                        Some(r) => {
                            m.go(crate::Screen::Runs, Some(r.id.clone()));
                            Ok(None)
                        }
                        None => Ok(Some(Notice::Info("A run is already going".into()))),
                    }
                });
            }
        }
        if kit::ghost_button(ui, &icons::label(icons::CLOCK, "Versions")).clicked() {
            ed.show_versions = !ed.show_versions;
        }
        if !ed.confirm_archive {
            if kit::danger_button(ui, &icons::label(icons::ARCHIVE, "Archive")).clicked() {
                ed.confirm_archive = true;
            }
        } else {
            ui.colored_label(p.amber, icons::label(icons::WARNING, "Cancels its runs"));
            if kit::danger_button(ui, &icons::label(icons::ARCHIVE, "Archive")).clicked() {
                let id = w.id.clone();
                model.act(move |m| async move {
                    ops::archive_workflow(m.core(), &id, true).await?;
                    Ok(Some(Notice::Info("Workflow archived".into())))
                });
                back = true;
            }
            if kit::ghost_button(ui, &icons::label(icons::X, "Keep")).clicked() {
                ed.confirm_archive = false;
            }
        }
    });
    back
}

/// The step palette: mono group labels over items with a coloured left
/// edge. `strip` lays the items out in wrapped rows (narrow windows).
fn palette_ui(ui: &mut egui::Ui, ed: &mut Editor, strip: bool) {
    let p = palette(ui.ctx());
    let mut add = None;
    let mut items = |ui: &mut egui::Ui, group: &str, width: f32| {
        for item in g::PALETTE.iter().filter(|x| x.group == group) {
            let icon = type_icon(item.node_type);
            let mut text = icons::label(icon, item.label);
            if let Some(r) = item.requires {
                text.push_str(&format!(" ({r})"));
            }
            let color = type_color(ui, item.node_type);
            if palette_item(ui, &text, color, width)
                .on_hover_text(item.help)
                .clicked()
            {
                add = Some(item);
            }
        }
    };
    if strip {
        ui.horizontal_wrapped(|ui| {
            ui.label(kit::caps(&icons::label(icons::PLUS, "Add step"), p.muted));
            for (group, _) in g::PALETTE_GROUPS {
                items(ui, group, 0.0);
            }
        });
    } else {
        egui::ScrollArea::vertical()
            .id_salt("wf_palette_scroll")
            .show(ui, |ui| {
                ui.label(kit::caps(
                    &icons::label(icons::PLUS, "Add step"),
                    p.gold_text,
                ));
                for (group, label) in g::PALETTE_GROUPS {
                    ui.add_space(10.0);
                    ui.label(kit::caps(label, p.muted));
                    let w = ui.available_width();
                    items(ui, group, w);
                }
            });
    }
    if let Some(item) = add {
        let n_existing = ed.graph.nodes.len() as f32;
        let pos = Pos {
            x: 60.0 - ed.pan.x + (n_existing % 4.0) * 30.0,
            y: 60.0 - ed.pan.y + (n_existing % 4.0) * 30.0,
        };
        let n = g::node_from_palette(&ed.graph, item, pos);
        ed.sel = Sel::Node(n.id.clone());
        ed.graph.nodes.push(n);
    }
}

/// One palette entry: the page background, a line border and a 3px left
/// edge in the step type's colour. `width` 0 sizes it to the text.
fn palette_item(ui: &mut egui::Ui, text: &str, color: Color32, width: f32) -> egui::Response {
    let p = palette(ui.ctx());
    let font = FontId::proportional(13.0);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font.clone(), p.text);
    let w = if width > 0.0 {
        width
    } else {
        galley.size().x + 26.0
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 32.0), Sense::click());
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, if resp.hovered() { p.panel2 } else { p.bg });
    painter.rect_stroke(
        rect,
        0.0,
        Stroke::new(1.0, if resp.hovered() { p.gold_edge } else { p.line }),
        StrokeKind::Inside,
    );
    painter.rect_filled(
        Rect::from_min_size(rect.min, Vec2::new(3.0, rect.height())),
        0.0,
        color,
    );
    let clip = rect.shrink2(Vec2::new(4.0, 0.0));
    ui.painter_at(clip).galley(
        Pos2::new(rect.left() + 12.0, rect.center().y - galley.size().y / 2.0),
        galley,
        p.text,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn issues_ui(ui: &mut egui::Ui, ed: &mut Editor, issues: &[Issue]) {
    let p = palette(ui.ctx());
    let errors: Vec<&Issue> = issues.iter().filter(|i| i.level == Level::Error).collect();
    let warns: Vec<&Issue> = issues.iter().filter(|i| i.level != Level::Error).collect();
    ui.separator();
    ui.horizontal(|ui| {
        ui.label(kit::caps("Checks", p.muted));
        if errors.is_empty() {
            kit::chip(ui, &icons::label(icons::CHECK_CIRCLE, "valid"), p.green);
        } else {
            kit::chip(
                ui,
                &icons::label(
                    icons::X_CIRCLE,
                    &format!(
                        "{} {}",
                        errors.len(),
                        if errors.len() == 1 {
                            "problem"
                        } else {
                            "problems"
                        }
                    ),
                ),
                p.red,
            );
        }
    });
    for i in errors.iter().chain(warns.iter()) {
        let (color, icon) = match i.level {
            Level::Error => (p.red, icons::X_CIRCLE),
            Level::Warn => (p.amber, icons::WARNING),
            Level::Info => (p.muted, icons::INFO),
        };
        let step = i
            .node_id
            .as_deref()
            .and_then(|id| ed.graph.node(id))
            .map(|n| n.title.clone())
            .unwrap_or_default();
        let mut fix = false;
        let r = egui::Frame::new()
            .stroke(Stroke::new(1.0, color))
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(icons::label(icon, &i.message)).color(color));
                ui.label(
                    RichText::new(format!("{} · {} · {step}", i.path, i.code))
                        .monospace()
                        .size(11.0)
                        .color(p.muted),
                );
                if let Some(label) = quick_fix_label(i) {
                    fix = kit::ghost_button(ui, &icons::label(icons::WRENCH, label)).clicked();
                }
            })
            .response
            .interact(Sense::click());
        if fix {
            quick_fix(&mut ed.graph, i);
        }
        if r.clicked()
            && let Some(n) = &i.node_id
        {
            ed.sel = Sel::Node(n.clone());
        }
        ui.add_space(4.0);
    }
}

/// The workflow's published triggers: when each fires and when next.
fn schedules_block(ui: &mut egui::Ui, schedules: &[Schedule]) {
    if schedules.is_empty() {
        return;
    }
    let p = palette(ui.ctx());
    ui.add_space(10.0);
    ui.separator();
    ui.label(kit::caps("Schedules", p.muted));
    let now = now_ms();
    for s in schedules {
        ui.horizontal_wrapped(|ui| {
            kit::dot(ui, if s.enabled { p.green } else { p.muted });
            ui.label(RichText::new(schedule_text(s)).size(13.0));
        });
        if let Some(t) = s.next_run_at.filter(|_| s.enabled) {
            ui.label(
                RichText::new(icons::label(icons::CLOCK, &fmt::when(t)))
                    .size(12.0)
                    .color(p.muted),
            )
            .on_hover_text("Next");
        }
        if let Some(t) = s.last_fired_at {
            ui.label(
                RichText::new(icons::label(icons::LIGHTNING, &fmt::ago(now, t)))
                    .size(12.0)
                    .color(p.muted),
            )
            .on_hover_text("Last fired");
        }
    }
}

/// A trigger row's kind as a person reads it.
fn kind_word(kind: &str) -> &str {
    match kind {
        "cron" => "Schedule",
        "kanban" => "Card moved",
        "event" => "Factory event",
        "webhook" => "GitHub event",
        "label" => "GitHub label",
        k => k,
    }
}

/// "Weekdays at 16:00 (UTC)", "card todo → doing", "on session.ended".
fn schedule_text(s: &Schedule) -> String {
    let cfg: Value = serde_json::from_str(&s.config_json).unwrap_or_default();
    match s.kind.as_str() {
        "cron" => kls_engine::cron::describe(&s.cron, &zone_of(&s.tz)),
        "kanban" => format!(
            "card {} → {}",
            cfg["fromList"]
                .as_str()
                .filter(|x| !x.is_empty())
                .unwrap_or("any"),
            cfg["toList"]
                .as_str()
                .filter(|x| !x.is_empty())
                .unwrap_or("any")
        ),
        "label" => format!("label {}", cfg["label"].as_str().unwrap_or("?")),
        _ => format!("on {}", cfg["event"].as_str().unwrap_or("?")),
    }
}

fn dry_run_ui(ui: &mut egui::Ui, d: &DryRun, graph: &Graph) {
    ui.separator();
    ui.label(kit::caps(
        &icons::label(icons::EYE, "Dry run"),
        palette(ui.ctx()).gold_text,
    ))
    .on_hover_text("Nothing was dispatched; this is what a run would do.");
    ui.label(icons::label(icons::GIT_BRANCH, &d.repositories.text));
    ui.label(icons::label(
        icons::COINS,
        &format!("{} to {} tokens", d.totals.min, d.totals.max),
    ));
    ui.label(icons::label(
        icons::GITHUB_LOGO,
        &format!("{} to {} GitHub calls", d.calls.min, d.calls.max),
    ));
    for p in &d.plan {
        let mut line = format!("{} · {}", p.title, p.would);
        if let Some(s) = &p.simulated {
            line.push_str(&format!(" → {}", s["outcome"].as_str().unwrap_or("?")));
        }
        if let Some(b) = p.brief_chars {
            line.push_str(&format!(" ({b} chars)"));
        }
        if p.calls.max > 0 {
            line.push_str(&format!(" · {} to {} calls", p.calls.min, p.calls.max));
        }
        let t = if p.default_path {
            egui::RichText::new(line)
        } else {
            egui::RichText::new(line).weak()
        };
        ui.label(t);
    }
    if d.plan.len() < graph.nodes.len() {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            icons::label(
                icons::WARNING,
                &format!("{} unreached", graph.nodes.len() - d.plan.len()),
            ),
        )
        .on_hover_text("Steps not reached from a trigger");
    }
}

/// A version's status as a person reads it.
fn version_word(status: &str) -> &str {
    match status {
        "draft" => "Draft",
        "published" => "Published",
        "superseded" => "Archived",
        s => s,
    }
}

fn versions_window(ctx: &egui::Context, model: &Model, ed: &mut Editor, doc: &WorkflowDoc) {
    if !ed.show_versions {
        return;
    }
    let now = now_ms();
    let act = Dialog::new("workflow_versions", icons::CLOCK, "Versions")
        .width(560.0)
        .show(ctx, |d| {
            d.body(|ui| {
                let p = palette(ui.ctx());
                ui.spacing_mut().item_spacing.y = 10.0;
                for (i, v) in doc.versions.iter().rev().enumerate() {
                    if i > 0 {
                        ui.separator();
                    }
                    ui.horizontal(|ui| {
                        ui.set_min_height(32.0);
                        ui.label(kit::mono(&format!("v{}", v.version), 14.0, p.text));
                        let c = match v.status.as_str() {
                            "published" => p.green,
                            "draft" => p.gold_text,
                            _ => p.muted,
                        };
                        ui.label(weight(version_word(&v.status), 500.0).color(c));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if v.status == "draft" {
                                ui.label(RichText::new("Open now").size(13.0).color(p.muted));
                            } else if kit::ghost_button(
                                ui,
                                &icons::label(icons::ARROW_U_UP_LEFT, "Copy into draft"),
                            )
                            .clicked()
                            {
                                let (id, version) = (doc.workflow.id.clone(), v.version);
                                model.act(move |m| async move {
                                    ops::restore_version(m.core(), &id, version).await?;
                                    Ok(Some(Notice::Info(format!(
                                        "v{version} copied into the draft"
                                    ))))
                                });
                            }
                            let when = v.published_at.unwrap_or(v.updated_at);
                            let mut say = fmt::ago(now, when);
                            if !v.note.is_empty() {
                                say = format!("{say}. {}", v.note);
                            }
                            ui.with_layout(
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(say).size(13.0).color(p.muted),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(fmt::when(when));
                                },
                            );
                        });
                    });
                }
            });
            d.foot(
                Foot::new("")
                    .cancel("Close")
                    .say(versions_say(doc.workflow.draft_version)),
            )
        });
    ed.show_versions = act != Act::Close;
}

fn versions_say(draft: i64) -> String {
    if draft > 0 {
        format!("Copying a version replaces the draft, v{draft}")
    } else {
        "Copying a version starts a new draft".into()
    }
}

/// The workflow as YAML or JSON, as the editor holds it now (saved or
/// not): copy, or download to ~/Downloads.
fn code_window(ctx: &egui::Context, model: &Model, ed: &mut Editor, doc: &WorkflowDoc) {
    let Some(mut yaml) = ed.code_view else {
        return;
    };
    let w = &doc.workflow;
    let v = workflow_doc(&w.name, &w.slug, ed.version, &ed.graph);
    let (text, ext) = if yaml {
        (to_yaml(&v), "yaml")
    } else {
        (serde_json::to_string_pretty(&v).unwrap_or_default(), "json")
    };
    let title = format!("{}, version {}", w.name, ed.version);
    let act = Dialog::new("workflow_code", icons::CODE, &title)
        .width(640.0)
        .show(ctx, |d| {
            d.body(|ui| {
                Field::new("Format").segments(ui, &mut yaml, &[(true, "YAML"), (false, "JSON")]);
                let p = palette(ui.ctx());
                egui::Frame::new()
                    .fill(p.bg)
                    .stroke(Stroke::new(1.0, p.line))
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        let high = (ui.ctx().content_rect().height() - 360.0).clamp(160.0, 420.0);
                        egui::ScrollArea::both()
                            .id_salt(("workflow_code", ext))
                            .auto_shrink([false, false])
                            .max_height(high)
                            .min_scrolled_height(high)
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(kit::mono(&text, 12.5, p.text))
                                        .extend()
                                        .selectable(true),
                                );
                            });
                    });
            });
            d.foot(
                Foot::new("Copy")
                    .icon(icons::COPY)
                    .also("Download")
                    .cancel("Close")
                    .say("As the editor holds it now, saved or not"),
            )
        });
    match act {
        Act::Go => {
            ctx.copy_text(text);
            model.notify(Notice::Info(format!("{} copied", ext.to_uppercase())));
        }
        Act::Also => {
            let path = download_path(&w.slug, ed.version, ext);
            let (id, version, sha) = (w.id.clone(), ed.version, ed.graph.sha256());
            model.act(move |m| async move {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                std::fs::write(&path, text)?;
                // Provenance: which version, which graph, where to.
                m.core()
                    .emit(
                        "workflow.exported",
                        &id,
                        &json!({ "version": version, "format": ext, "graphSha256": sha, "path": path.display().to_string() }),
                    )
                    .await?;
                Ok(Some(Notice::Info(format!("Saved {}", path.display()))))
            });
        }
        _ => {}
    }
    ed.code_view = (act != Act::Close).then_some(yaml);
}

fn rename_window(ctx: &egui::Context, model: &Model, ed: &mut Editor) {
    let Some((name, desc)) = ed.rename.as_mut() else {
        return;
    };
    let act =
        Dialog::new("workflow_rename", icons::PENCIL_SIMPLE, "Rename workflow").show(ctx, |d| {
            let opened = d.opened;
            d.body(|ui| {
                Field::new("Name").focus(opened).text(ui, name);
                Field::new("Description")
                    .optional()
                    .hint("What this workflow is for")
                    .area(ui, desc, 3);
            });
            let blank = name.trim().is_empty();
            let say = if blank { "Give it a name" } else { "" };
            d.foot(
                Foot::new("Save")
                    .icon(icons::FLOPPY_DISK)
                    .say(say)
                    .ready(!blank),
            )
        });
    if act == Act::Go {
        let (id, n, d) = (ed.wf_id.clone(), name.clone(), desc.clone());
        model.act(move |m| async move {
            ops::rename_workflow(m.core(), &id, &n, &d).await?;
            Ok(None)
        });
    }
    if act != Act::None {
        ed.rename = None;
    }
}

// ---- inspector -------------------------------------------------------------
//
// Every helper edits one key of a step's config. A key is written only when
// its field is edited, and a blank field removes it.

type Cfg = Map<String, Value>;
/// Stored values and what they are called.
type Opts<'a> = &'a [(&'a str, &'a str)];

const ON_HOST: Opts<'static> = &[
    ("", "Default"),
    ("wait", "Wait"),
    ("any", "Any node"),
    ("fail", "Fail"),
];

fn get(cfg: &Cfg, key: &str) -> String {
    let v = cfg.get(key).and_then(Value::as_str);
    v.unwrap_or("").to_string()
}

fn put(cfg: &mut Cfg, key: &str, s: String) {
    if s.trim().is_empty() {
        cfg.remove(key);
    } else {
        cfg.insert(key.into(), Value::String(s));
    }
}

fn is_set(cfg: &Cfg, keys: &[&str]) -> bool {
    keys.iter().any(|k| match cfg.get(*k) {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(_) => true,
    })
}

fn text(ui: &mut egui::Ui, cfg: &mut Cfg, key: &str, f: Field<'_>) {
    let mut s = get(cfg, key);
    if f.salt(key).text(ui, &mut s).changed() {
        put(cfg, key, s);
    }
}

fn area(ui: &mut egui::Ui, cfg: &mut Cfg, key: &str, f: Field<'_>, rows: usize) {
    let mut s = get(cfg, key);
    if f.salt(key).area(ui, &mut s, rows).changed() {
        put(cfg, key, s);
    }
}

/// Free text with likely values (agents, crews, events).
fn suggest<S: AsRef<str>>(ui: &mut egui::Ui, cfg: &mut Cfg, key: &str, f: Field<'_>, opts: &[S]) {
    let mut s = get(cfg, key);
    if f.salt(key).suggest(ui, &mut s, opts).changed() {
        put(cfg, key, s);
    }
}

/// Short choices in view. `unset` is the choice a missing key acts as.
fn pick_or(ui: &mut egui::Ui, cfg: &mut Cfg, key: &str, f: Field<'_>, opts: Opts<'_>, unset: &str) {
    let mut v = get(cfg, key);
    if v.is_empty() {
        v = unset.into();
    }
    if f.salt(key)
        .fallback(v.clone())
        .segments(ui, &mut v, opts)
        .changed()
    {
        put(cfg, key, v);
    }
}

fn pick(ui: &mut egui::Ui, cfg: &mut Cfg, key: &str, f: Field<'_>, opts: Opts<'_>) {
    pick_or(ui, cfg, key, f, opts, "");
}

/// [`pick_or`] as a dropdown, for longer lists.
fn choose_or(
    ui: &mut egui::Ui,
    cfg: &mut Cfg,
    key: &str,
    f: Field<'_>,
    opts: Opts<'_>,
    unset: &str,
) {
    let mut v = get(cfg, key);
    if v.is_empty() {
        v = unset.into();
    }
    if f.salt(key)
        .fallback(v.clone())
        .select(ui, &mut v, opts)
        .changed()
    {
        put(cfg, key, v);
    }
}

fn choose(ui: &mut egui::Ui, cfg: &mut Cfg, key: &str, f: Field<'_>, opts: Opts<'_>) {
    choose_or(ui, cfg, key, f, opts, "");
}

fn int(ui: &mut egui::Ui, cfg: &mut Cfg, key: &str, f: Field<'_>, num: Num<'_>) {
    let mut v = cfg.get(key).and_then(Value::as_i64);
    if f.salt(key).opt_number(ui, &mut v, num.blank()).changed() {
        match v {
            Some(n) => cfg.insert(key.into(), json!(n)),
            None => cfg.remove(key),
        };
    }
}

/// A list of strings held in `cfg[key]`.
fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

fn list_field(ui: &mut egui::Ui, cfg: &mut Cfg, key: &str, f: Field<'_>) {
    let mut v = strings(cfg.get(key));
    if f.salt(key).tags(ui, &mut v, Sep::Comma).changed() {
        if v.is_empty() {
            cfg.remove(key);
        } else {
            cfg.insert(key.into(), json!(v));
        }
    }
}

/// A list the engine reads from one comma-separated string.
fn list_text_field(ui: &mut egui::Ui, cfg: &mut Cfg, key: &str, f: Field<'_>) {
    if cfg.get(key).is_some_and(Value::is_array) {
        return list_field(ui, cfg, key, f);
    }
    let mut s = get(cfg, key);
    if f.salt(key).tags_str(ui, &mut s, Sep::Comma).changed() {
        put(cfg, key, s);
    }
}

/// A switch value as the engine reads it: a bool, or on / off in words.
fn on_off(v: Option<&Value>) -> Option<bool> {
    match v? {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.as_str() {
            "true" | "on" => Some(true),
            "false" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// A switch stored only when on.
fn flag(ui: &mut egui::Ui, cfg: &mut Cfg, key: &str, f: Field<'_>) -> bool {
    let mut on = on_off(cfg.get(key)).unwrap_or(false);
    if f.salt(key).switch(ui, &mut on).changed() {
        if on {
            cfg.insert(key.into(), json!(true));
        } else {
            cfg.remove(key);
        }
    }
    on
}

/// Default, on or off.
fn tri(ui: &mut egui::Ui, cfg: &mut Cfg, key: &str, f: Field<'_>) {
    let mut v = on_off(cfg.get(key));
    if f.salt(key).tri(ui, &mut v).changed() {
        match v {
            Some(b) => cfg.insert(key.into(), json!(b)),
            None => cfg.remove(key),
        };
    }
}

/// A heading inside a step.
fn sub(ui: &mut egui::Ui, text: &str) {
    ui.add_space(4.0);
    ui.label(weight(text, 600.0).size(14.0).color(palette(ui.ctx()).text));
}

fn note(ui: &mut egui::Ui, text: &str) {
    let c = palette(ui.ctx()).muted;
    help_line(ui, text, c);
}

/// The head of a repeated row: its name, and Remove. True when removed.
fn row_head(ui: &mut egui::Ui, name: &str) -> bool {
    ui.horizontal(|ui| {
        ui.label(weight(name, 600.0).size(13.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            kit::ghost_button(ui, &icons::label(icons::TRASH, "Remove")).clicked()
        })
        .inner
    })
    .inner
}

/// Rows over a stored list: each edits its own entry, so the others and any
/// key this form does not show stay as they are. Returns the list when it
/// changed.
fn rows_ui(
    ui: &mut egui::Ui,
    salt: &str,
    name: &str,
    list: &[Value],
    new: impl FnOnce() -> Value,
    mut add: impl FnMut(&mut egui::Ui, &mut Cfg) -> bool,
) -> Option<Vec<Value>> {
    let mut list = list.to_vec();
    let (mut changed, mut drop) = (false, None);
    for (i, v) in list.iter_mut().enumerate() {
        ui.push_id((salt, i), |ui| {
            kit::inset(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 10.0;
                if row_head(ui, &format!("{name} {}", i + 1)) {
                    drop = Some(i);
                }
                match v.as_object_mut() {
                    Some(o) => changed |= add(ui, o),
                    None => note(
                        ui,
                        "This entry cannot be shown here. Remove it to start again.",
                    ),
                }
            });
        });
    }
    if let Some(i) = drop {
        list.remove(i);
        changed = true;
    }
    let label = format!("Add {}", name.to_lowercase());
    if kit::ghost_button(ui, &icons::label(icons::PLUS, &label)).clicked() {
        list.push(new());
        changed = true;
    }
    if changed {
        note_edit(ui.ctx());
    }
    changed.then_some(list)
}

fn put_list(cfg: &mut Cfg, key: &str, list: Vec<Value>) {
    if list.is_empty() {
        cfg.remove(key);
    } else {
        cfg.insert(key.into(), Value::Array(list));
    }
}

const ONLY_WHEN_MORE: [&str; 7] = [
    "headBranches",
    "ignorePaths",
    "labelsAll",
    "authorsAllow",
    "authorsDeny",
    "origin",
    "reviewStates",
];

/// GitHub trigger conditions (`conditions`).
fn conditions_ui(ui: &mut egui::Ui, cfg: &mut Cfg) {
    let was = cfg.get("conditions").and_then(Value::as_object).cloned();
    let was = was.unwrap_or_default();
    let mut c = was.clone();
    sub(ui, "Only when");
    list_field(ui, &mut c, "actions", Field::new("Action is"));
    list_field(
        ui,
        &mut c,
        "baseBranches",
        Field::new("Base branch is").hint("release/*"),
    );
    list_field(ui, &mut c, "paths", Field::new("It changes").hint("src/**"));
    list_field(
        ui,
        &mut c,
        "labelsAny",
        Field::new("It has any label").hint("bug"),
    );
    let author: Opts = &[("any", "Anyone"), ("human", "People"), ("bot", "Bots")];
    pick_or(
        ui,
        &mut c,
        "authorType",
        Field::new("Author"),
        author,
        "any",
    );
    let senders: Opts = &[
        ("any", "Anyone"),
        ("team", "Team"),
        ("outsider", "Outsiders"),
    ];
    pick_or(ui, &mut c, "senders", Field::new("Sender"), senders, "any");
    let drafts: Opts = &[
        ("include", "Include"),
        ("exclude", "Exclude"),
        ("only", "Only"),
    ];
    pick_or(
        ui,
        &mut c,
        "drafts",
        Field::new("Drafts"),
        drafts,
        "include",
    );
    let open = is_set(&c, &ONLY_WHEN_MORE);
    let words = ("7 more conditions", "Fewer conditions");
    disclosure(ui, "conditions", words, open, |ui| {
        list_field(
            ui,
            &mut c,
            "headBranches",
            Field::new("Head branch is").hint("feature/*"),
        );
        list_field(
            ui,
            &mut c,
            "ignorePaths",
            Field::new("Ignore changes in").hint("docs/**"),
        );
        list_field(ui, &mut c, "labelsAll", Field::new("It has every label"));
        list_field(ui, &mut c, "authorsAllow", Field::new("Only these authors"));
        list_field(ui, &mut c, "authorsDeny", Field::new("Not these authors"));
        let origin: Opts = &[
            ("any", "Any"),
            ("same_repo", "Same repository"),
            ("fork", "Fork"),
        ];
        pick_or(ui, &mut c, "origin", Field::new("Origin"), origin, "any");
        list_field(
            ui,
            &mut c,
            "reviewStates",
            Field::new("Review state is").hint("APPROVED"),
        );
    });
    if c == was {
        return;
    }
    if c.is_empty() {
        cfg.remove("conditions");
    } else {
        cfg.insert("conditions".into(), Value::Object(c));
    }
}

/// Debounce and the hourly cap of an event trigger.
fn safeguards_ui(ui: &mut egui::Ui, cfg: &mut Cfg) {
    sub(ui, "Safeguards");
    row(ui, 180.0, 2, |ui, i| {
        if i == 0 {
            let num = Num::whole(0, 86_400).step(30.0).unit("seconds");
            let f = Field::new("Coalesce within").help("Blank: each event starts its own run.");
            int(ui, cfg, "debounceSeconds", f, num);
        } else {
            let num = Num::whole(1, 10_000).unit("an hour");
            let f = Field::new("At most").help("Blank: 60 an hour.");
            int(ui, cfg, "maxRunsPerHour", f, num);
        }
    });
}

fn percent(share: f64) -> f64 {
    (share * 1e6).round() / 1e4
}

/// Sets a decision's outcomes by name; one that stays keeps its other keys.
fn set_outcomes(cfg: &mut Cfg, names: &[String]) {
    let old = cfg.get("outcomes").and_then(Value::as_array).cloned();
    let old = old.unwrap_or_default();
    let named = |n: &String| {
        old.iter()
            .find(|o| o.get("value").and_then(Value::as_str) == Some(n))
            .cloned()
            .unwrap_or_else(|| json!({ "value": n }))
    };
    let list = names.iter().map(named).collect();
    cfg.insert("outcomes".into(), Value::Array(list));
}

/// A SystemOne decision node.
fn decision_ui(ui: &mut egui::Ui, cfg: &mut Cfg, pk: &Pickers) {
    let f = Field::new("Question").limit(Limit::Chars(g::MAX_BRIEF));
    area(ui, cfg, "question", f, 4);
    let mut outs: Vec<String> = cfg
        .get("outcomes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|o| o.get("value").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    if Field::new("Outcomes")
        .help("At least two.")
        .tags(ui, &mut outs, Sep::Comma)
        .changed()
    {
        set_outcomes(cfg, &outs);
    }
    let mut t = cfg.get("threshold").and_then(Value::as_f64).map(percent);
    let unset = pk
        .confidence
        .unwrap_or(kls_engine::decision::DEFAULT_THRESHOLD);
    if Field::new("Least confidence")
        .help(format!("Blank: {}%.", percent(unset)))
        .opt_number(
            ui,
            &mut t,
            Num::decimal(0.0, 100.0).step(5.0).unit("%").blank(),
        )
        .changed()
    {
        match t {
            Some(t) => cfg.insert("threshold".into(), json!((t * 1e4).round() / 1e6)),
            None => cfg.remove("threshold"),
        };
    }
    let below: Opts = &[
        ("human", "Ask a person"),
        ("route", "Own route"),
        ("safest", "Safest outcome"),
        ("end_run", "End the run"),
    ];
    pick_or(
        ui,
        cfg,
        "belowThreshold",
        Field::new("Below that"),
        below,
        "human",
    );
    if get(cfg, "belowThreshold") == "safest" {
        let opts: Vec<(&str, &str)> = outs.iter().map(|o| (o.as_str(), o.as_str())).collect();
        choose(
            ui,
            cfg,
            "safest",
            Field::new("Safest outcome").hint("Choose an outcome"),
            &opts,
        );
    }
    let abstain: Opts = &[
        ("end_run", "End the run"),
        ("human", "Ask a person"),
        ("route", "Own route"),
    ];
    pick_or(
        ui,
        cfg,
        "onAbstain",
        Field::new("If it does not answer"),
        abstain,
        "end_run",
    );
    run_on_ui(ui, cfg, pk);
}

/// Where a job or decision runs: unset and `auto` are the same here.
fn run_on_ui(ui: &mut egui::Ui, cfg: &mut Cfg, pk: &Pickers) {
    let nodes = pk.run_on_nodes();
    let mut opts = vec![("auto", "Any suitable node")];
    opts.extend(nodes.iter().map(|(v, l)| (v.as_str(), l.as_str())));
    choose_or(ui, cfg, "runOn", Field::new("Run on"), &opts, "auto");
}

fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn text_value(s: &str) -> Value {
    match serde_json::from_str::<Value>(s) {
        Ok(v) if !v.is_string() => v,
        _ => Value::String(s.to_string()),
    }
}

fn inspector_ui(ui: &mut egui::Ui, ed: &mut Editor) {
    ui.spacing_mut().item_spacing.y = 16.0;
    match ed.sel.clone() {
        Sel::None => workflow_settings_ui(ui, ed),
        Sel::Edge(i) => {
            ui.push_id(("edge", i), |ui| edge_ui(ui, ed, i));
        }
        // Half-typed text belongs to the step it was typed in.
        Sel::Node(id) => {
            ui.push_id(("step", &id), |ui| node_ui(ui, ed, &id));
        }
    }
}

/// The inspector's head: what is selected, over its name.
fn inspector_head(ui: &mut egui::Ui, kind: &str, title: &str) {
    let p = palette(ui.ctx());
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.label(RichText::new(kind).size(13.0).color(p.muted));
        ui.add(egui::Label::new(weight(title, 600.0).size(18.0).color(p.text)).wrap());
    });
}

/// What a step does, as its heading.
fn step_head(n: &Node) -> String {
    let or = |key: &str, none: &str| match n.str(key).trim() {
        "" => none.to_string(),
        s => s.to_string(),
    };
    match n.kind.as_str() {
        "trigger" => match n.trigger_kind() {
            "manual" => "When you press Run".into(),
            "cron" => "On a schedule".into(),
            "kanban" => "When a card moves".into(),
            "event" => format!("On {}", or("event", "a factory event")),
            "webhook" => format!("On {}", or("event", "a GitHub event")),
            "label" => "When a label is added".into(),
            k => k.into(),
        },
        "crew" => match n.str("dispatch") {
            "session" => "New session".into(),
            "crew" => or("crew", "Choose a crew"),
            _ if n.config.get("adhoc").is_some_and(|a| !a.is_null()) => "One-off worker".into(),
            _ => or("agent", "Choose an agent"),
        },
        _ => n.title.clone(),
    }
}

/// One integer limit: the field, its label, its `limits.<key>` path (what
/// `validate::validate` names in an issue), its range and what blank means.
type LimitRow<'a> = (
    &'a mut Option<i64>,
    &'static str,
    &'static str,
    Num<'static>,
    &'static str,
);

/// The run-level limits.
fn run_limit_rows(l: &mut g::Limits) -> [LimitRow<'_>; 4] {
    let tokens = Num::whole(0, i64::MAX).step(10_000.0).unit("tokens");
    [
        (
            &mut l.run_budget_tokens,
            "Run budget",
            "runBudgetTokens",
            tokens,
            "",
        ),
        (
            &mut l.month_budget_tokens,
            "Month budget",
            "monthBudgetTokens",
            tokens,
            "",
        ),
        (
            &mut l.concurrency,
            "Runs at once",
            "concurrency",
            Num::whole(1, 50).unit("runs"),
            "Blank: 4.",
        ),
        (
            &mut l.stop_the_line_attempts,
            "Stop the line after",
            "stopTheLineAttempts",
            Num::whole(1, 10).unit("failures"),
            "Blank: 3.",
        ),
    ]
}

/// The per-card agent limits (`limits`, sent as `Dispatch.budget`).
fn limit_rows(l: &mut g::Limits) -> [LimitRow<'_>; 6] {
    [
        (
            &mut l.finalize_at_pct,
            "Finalize at",
            "finalizeAtPct",
            Num::whole(1, 100).step(5.0).unit("%"),
            "",
        ),
        (
            &mut l.max_attempts_per_card,
            "Attempts",
            "maxAttemptsPerCard",
            Num::whole(1, 20),
            "",
        ),
        (
            &mut l.max_continuations,
            "Continuations",
            "maxContinuations",
            Num::whole(0, 20),
            "",
        ),
        (
            &mut l.max_passes,
            "Passes",
            "maxPasses",
            Num::whole(1, 20),
            "",
        ),
        (
            &mut l.max_wall_minutes,
            "Wall time",
            "maxWallMinutes",
            Num::whole(1, 10_080).step(10.0).unit("minutes"),
            "",
        ),
        (
            &mut l.max_iterations,
            "Tool rounds",
            "maxIterations",
            Num::whole(1, 1000).step(10.0),
            "",
        ),
    ]
}

/// The validator's message for `limits.<key>`, if any.
fn limit_issue<'a>(issues: &'a [Issue], key: &str) -> Option<&'a str> {
    let path = format!("limits.{key}");
    issues
        .iter()
        .find(|i| i.path == path)
        .map(|i| i.message.as_str())
}

/// A limit field: blank is unset. The engine's own check shows under it.
fn limit_field<T>(
    ui: &mut egui::Ui,
    v: &mut Option<T>,
    key: &str,
    f: Field<'_>,
    num: Num<'_>,
    issues: &[Issue],
) where
    T: std::str::FromStr + ToString + PartialEq + Copy,
{
    let in_range = v.as_ref().is_none_or(|v| num.ok(&v.to_string()));
    // Out of range, the field says so itself and more briefly.
    let said = limit_issue(issues, key).filter(|_| in_range);
    f.salt(key)
        .error(said.unwrap_or_default())
        .opt_number(ui, v, num.blank());
}

/// Crews a step may start: workforce crews first, then the builtins.
fn crew_options(defined: &[kls_store::vault::Crew]) -> Vec<&str> {
    let mut out: Vec<&str> = defined.iter().map(|c| c.name.as_str()).collect();
    for c in g::crews() {
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// The agents a crew step may give a model, each with the crew's own model
/// for it: the crew's members as dispatch resolves them
/// (`kls_engine::catalogue::crew_members`: a workforce crew, else the
/// builtin), then any agent `memberModels` already names.
fn crew_member_names(
    defined: &[kls_store::vault::Crew],
    crew: &str,
    own: Option<&Cfg>,
) -> Vec<(String, String)> {
    let mut out = kls_engine::catalogue::crew_members(defined, crew);
    for k in own.into_iter().flat_map(|o| o.keys()) {
        if !out.iter().any(|(a, _)| a == k) {
            out.push((k.clone(), String::new()));
        }
    }
    out
}

/// The keys of "More options" on an agent step: it opens when one is set.
const AGENT_MORE: [&str; 18] = [
    "tier",
    "memberModels",
    "runOnFallback",
    "continue",
    "ownCard",
    "dirs",
    "workspace",
    "gitSync",
    "ask",
    "effort",
    "fill",
    "stay",
    "stayIdleMaxS",
    "clone",
    "mcp",
    "answers",
    "gates",
    "adhoc",
];

/// A step's start keys (`kls_core::sessions::start::StartFields`): the
/// fields that apply to `kind`, and the engine's own check of what is set.
fn start_fields_ui(ui: &mut egui::Ui, cfg: &mut Cfg, kind: &str) {
    let session = kind == "session";
    let workers = matches!(kind, "worker" | "crew");
    sub(ui, "Start options");
    let effort: Opts = &[
        ("", "Default"),
        ("low", "Low"),
        ("medium", "Medium"),
        ("high", "High"),
        ("none", "None"),
    ];
    pick(ui, cfg, "effort", Field::new("Effort"), effort);
    if session {
        let mut dirs = dirs_list(cfg);
        if Field::new("Extra directories")
            .mono()
            .hint("/srv/shared")
            .tags(ui, &mut dirs, Sep::Comma)
            .changed()
        {
            set_dirs(cfg, &dirs);
        }
        text(ui, cfg, "workspace", Field::new("Workspace").optional());
        tri(ui, cfg, "gitSync", Field::new("Git sync"));
        tri(ui, cfg, "ask", Field::new("Ask permission"));
    }
    if workers {
        if kind == "crew" {
            flag(ui, cfg, "fill", Field::new("Fill missing copies"));
        }
        let stayed = on_off(cfg.get("stay")) == Some(true);
        let f = Field::new("Stay for more work");
        if flag(ui, cfg, "stay", f) {
            let num = Num::whole(1, 86_400).step(60.0).unit("seconds");
            int(
                ui,
                cfg,
                "stayIdleMaxS",
                Field::new("Leave after idle for").optional(),
                num,
            );
        } else if stayed {
            cfg.remove("stayIdleMaxS");
        }
        let f = Field::new("Clone")
            .optional()
            .mono()
            .hint("owner/name@branch");
        text(ui, cfg, "clone", f);
    }
    mcp_ui(ui, cfg);
    if session {
        answers_ui(ui, cfg);
        gates_ui(ui, cfg);
    }
    if kind == "worker" {
        adhoc_ui(ui, cfg);
    }
    let red = palette(ui.ctx()).red;
    for why in start_problems(cfg, kind) {
        help_line(ui, &icons::label(icons::WARNING, &why), red);
    }
}

/// The engine validator's start-field problems for a step with `cfg`
/// (`kls_engine::validate::start_problems`): what a dry run and the
/// dispatch refuse, so the form never disagrees with them.
fn start_problems(cfg: &Cfg, kind: &str) -> Vec<String> {
    let mut n = Node::new("form", "crew", "");
    n.config = cfg.clone();
    n.config.insert("dispatch".into(), json!(kind));
    kls_engine::validate::start_problems(&n)
        .into_iter()
        .map(|(_, why)| why)
        .collect()
}

/// `answers` as a list; `None` when the stored value is not one the form
/// can show (the validator says why).
fn answer_list(cfg: &Cfg) -> Option<Vec<Value>> {
    match cfg.get("answers") {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(Value::Array(a)) => Some(a.clone()),
        Some(Value::String(s)) if s.trim().is_empty() => Some(Vec::new()),
        Some(Value::String(s)) => serde_json::from_str(s).ok(),
        Some(_) => None,
    }
}

/// What an answer does: `choose`, `note` or `skip`.
fn answer_action(a: &Cfg) -> &'static str {
    if a.get("choose").is_some_and(|c| c.as_u64().is_some()) {
        "choose"
    } else if a.contains_key("note") {
        "note"
    } else {
        "skip"
    }
}

fn set_answer_action(a: &mut Cfg, action: &str) {
    for k in ["choose", "note", "skip"] {
        a.remove(k);
    }
    match action {
        "choose" => a.insert("choose".into(), json!(1)),
        "note" => a.insert("note".into(), json!("")),
        _ => a.insert("skip".into(), json!(true)),
    };
}

fn answer_ui(ui: &mut egui::Ui, a: &mut Cfg) -> bool {
    let was = a.clone();
    let f = Field::new("When the question matches")
        .mono()
        .hint("Any question");
    text(ui, a, "match", f.help("A pattern, such as deploy|release."));
    let mut action = answer_action(a).to_string();
    let opts = [("choose", "Choose"), ("note", "Reply"), ("skip", "Skip")];
    if Field::new("Then")
        .segments(ui, &mut action, &opts)
        .changed()
    {
        set_answer_action(a, &action);
    }
    match action.as_str() {
        "choose" => {
            // Not blank: an answer without it would be a skip.
            let mut n = a.get("choose").and_then(Value::as_i64);
            if Field::new("Option number")
                .opt_number(ui, &mut n, Num::whole(0, 99))
                .changed()
                && let Some(n) = n.filter(|n| *n >= 0)
            {
                a.insert("choose".into(), json!(n));
            }
            text(ui, a, "note", Field::new("Note").optional());
        }
        "note" => {
            let mut s = get(a, "note");
            if Field::new("Reply").text(ui, &mut s).changed() {
                a.insert("note".into(), json!(s));
            }
        }
        _ => {}
    }
    *a != was
}

/// Scripted answers (#52): a session answers its questions from this list,
/// in order, instead of waiting for a person.
fn answers_ui(ui: &mut egui::Ui, cfg: &mut Cfg) {
    sub(ui, "Scripted answers");
    note(
        ui,
        "The session answers its own questions from these, in order.",
    );
    let Some(list) = answer_list(cfg) else {
        note(ui, "The stored answers are not a list.");
        if kit::ghost_button(ui, &icons::label(icons::TRASH, "Clear answers")).clicked() {
            cfg.remove("answers");
        }
        return;
    };
    let new = || json!({ "choose": 1 });
    if let Some(l) = rows_ui(ui, "answers", "Answer", &list, new, answer_ui) {
        put_list(cfg, "answers", l);
    }
}

/// A gate's label in the form.
fn gate_label(key: &str) -> &str {
    match key {
        "finish_review" => "Finish review",
        "lint_loop" => "Lint loop",
        "checkpoints" => "Checkpoints",
        "code_mode" => "Code mode",
        "commit_mode" => "Commit mode",
        k => k,
    }
}

/// A gate's stored value as text (`true` reads as on).
fn gate_value(cfg: &Cfg, key: &str) -> String {
    match cfg.get("gates").and_then(|g| g.get(key)) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(true)) => "on".into(),
        Some(Value::Bool(false)) => "off".into(),
        _ => String::new(),
    }
}

/// Sets one gate ("" removes it; no gate left removes `gates`).
fn set_gate(cfg: &mut Cfg, key: &str, value: &str) {
    let mut g = cfg
        .get("gates")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if value.is_empty() {
        g.remove(key);
    } else {
        g.insert(key.into(), json!(value));
    }
    if g.is_empty() {
        cfg.remove("gates");
    } else {
        cfg.insert("gates".into(), Value::Object(g));
    }
}

fn gate_word(v: &str) -> &str {
    match v {
        "on" => "On",
        "off" => "Off",
        "ask" => "Ask",
        "auto" => "Automatic",
        "none" => "None",
        "end" => "At the end",
        "per_task" => "Per task",
        v => v,
    }
}

/// Harness gates (#51): each only tightens what the host allows.
fn gates_ui(ui: &mut egui::Ui, cfg: &mut Cfg) {
    sub(ui, "Gates");
    note(
        ui,
        "These only tighten. The node ignores a value that loosens a gate.",
    );
    for (key, vals) in kls_core::sessions::start::GATES {
        let mut v = gate_value(cfg, key);
        let mut opts = vec![("", "Default")];
        opts.extend(vals.iter().map(|v| (*v, gate_word(v))));
        let f = Field::new(gate_label(key)).fallback(gate_word(&v).to_string());
        let r = if opts.len() > 4 {
            f.select(ui, &mut v, &opts)
        } else {
            f.segments(ui, &mut v, &opts)
        };
        if r.changed() {
            set_gate(cfg, key, &v);
        }
    }
}

/// A one-off worker (#55): a worker made from a prompt, with no stored
/// profile. Turning it on drops the agent (the two exclude each other).
fn adhoc_ui(ui: &mut egui::Ui, cfg: &mut Cfg) {
    use kls_core::sessions::start::MAX_ADHOC_PROMPT;
    let mut on = cfg.get("adhoc").is_some_and(|a| !a.is_null());
    if Field::new("One-off worker")
        .help("A worker made from a prompt, in place of a saved agent.")
        .switch(ui, &mut on)
        .changed()
    {
        if on {
            cfg.insert("adhoc".into(), json!({ "prompt": "" }));
            cfg.remove("agent");
        } else {
            cfg.remove("adhoc");
        }
    }
    let Some(a) = cfg.get_mut("adhoc").and_then(Value::as_object_mut) else {
        return;
    };
    ui.push_id("adhoc", |ui| {
        let mut prompt = get(a, "prompt");
        if Field::new("Prompt")
            .hint("What should this worker do?")
            .limit(Limit::Bytes(MAX_ADHOC_PROMPT))
            .area(ui, &mut prompt, 4)
            .changed()
        {
            a.insert("prompt".into(), json!(prompt));
        }
        let mut lists = strings(a.get("claim_lists"));
        let lists_now = kls_engine::catalogue::CLAIM_LISTS;
        if lists.len() > 1 {
            // More than it can claim from: shown whole, so it can be fixed.
            let f = Field::new("Claims cards from").help("Keep one list.");
            list_field(ui, a, "claim_lists", f);
        } else {
            let mut list = lists.pop().unwrap_or_default();
            if Field::new("Claims cards from")
                .hint("None")
                .suggest(ui, &mut list, &lists_now)
                .changed()
            {
                let l = list.trim();
                put_list(
                    a,
                    "claim_lists",
                    (!l.is_empty()).then(|| json!(l)).into_iter().collect(),
                );
            }
        }
        if is_set(a, &["claim_lists", "claim_labels", "to"]) {
            list_field(ui, a, "claim_labels", Field::new("With labels").optional());
            let f = Field::new("Then moves them to")
                .hint("Default")
                .help("Default: review, or done for a worker that only decides.");
            suggest(ui, a, "to", f, &lists_now);
        }
        let f = Field::new("Tools")
            .hint("All tools")
            .help("Leave empty for every tool.");
        list_field(ui, a, "tools", f);
        let publish: Opts = &[
            ("agent", "The agent publishes"),
            ("draft_pr", "Draft PR"),
            ("none", "Nothing"),
        ];
        pick_or(ui, a, "publish", Field::new("Publish"), publish, "agent");
        let f = Field::new("Change nothing").help("Read-only: the worker can look, not edit.");
        flag(ui, a, "read_only", f);
    });
}

/// `dirs` as a list (stored as one, or as a comma or line separated text).
fn dirs_list(cfg: &Cfg) -> Vec<String> {
    match cfg.get("dirs") {
        Some(Value::String(s)) => s
            .split([',', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect(),
        v => strings(v),
    }
}

fn set_dirs(cfg: &mut Cfg, dirs: &[String]) {
    put_list(cfg, "dirs", dirs.iter().map(|d| json!(d)).collect());
}

/// MCP bindings: one row per server key, its value from a vault env secret.
fn mcp_ui(ui: &mut egui::Ui, cfg: &mut Cfg) {
    sub(ui, "MCP secrets");
    let list = cfg.get("mcp").and_then(Value::as_array).cloned();
    let new = || json!({ "server": "", "key": "", "secret": "" });
    let edited = rows_ui(
        ui,
        "mcp",
        "Secret",
        &list.unwrap_or_default(),
        new,
        |ui, o| {
            let mut changed = false;
            row(ui, 120.0, 3, |ui, i| {
                let (key, label) = [
                    ("server", "Server"),
                    ("key", "Key"),
                    ("secret", "Vault secret"),
                ][i];
                let mut s = get(o, key);
                if Field::new(label).mono().text(ui, &mut s).changed() {
                    o.insert(key.into(), json!(s.trim()));
                    changed = true;
                }
            });
            changed
        },
    );
    if let Some(l) = edited {
        put_list(cfg, "mcp", l);
    }
}

/// Sets or (blank) clears one `memberModels` entry.
fn set_member_model(mm: &mut Cfg, agent: &str, model: &str) {
    let m = model.trim();
    if m.is_empty() {
        mm.remove(agent);
    } else {
        mm.insert(agent.to_string(), Value::String(m.to_string()));
    }
}

/// Per-member models of a crew step (`memberModels`: `{agent: "provider/model"}`).
/// Blank keeps the crew's own model (the hint), else Settings `models.agents`.
fn member_models_ui(ui: &mut egui::Ui, cfg: &mut Cfg, models: &[String]) {
    let was = cfg.get("memberModels").and_then(Value::as_object).cloned();
    let was = was.unwrap_or_default();
    let mut mm = was.clone();
    let names = crew_member_names(&defined_crews(), &get(cfg, "crew"), Some(&mm));
    sub(ui, "Member models");
    if names.is_empty() {
        note(ui, "Choose a crew to set a model for each member.");
    }
    for (agent, own) in &names {
        let mut s = get(&mm, agent);
        let hint = if own.is_empty() { "Inherit" } else { own };
        if Field::new(agent)
            .salt("memberModels")
            .mono()
            .hint(hint)
            .suggest(ui, &mut s, models)
            .changed()
        {
            set_member_model(&mut mm, agent, &s);
        }
    }
    if mm != was {
        if mm.is_empty() {
            cfg.remove("memberModels");
        } else {
            cfg.insert("memberModels".into(), Value::Object(mm));
        }
    }
}

fn workflow_settings_ui(ui: &mut egui::Ui, ed: &mut Editor) {
    inspector_head(ui, "Workflow", "Settings");
    // The engine's own check of `limits` (validate.rs `check_limits`),
    // shown under the field it names.
    let issues = validate::validate(&ed.graph, Mode::Publish);
    ui.push_id(ed.wf_id.clone(), |ui| {
        let l = &mut ed.graph.limits;
        let rows = run_limit_rows(l).into_iter();
        limits_ui(ui, rows, &issues);
        sub(ui, "Per card");
        note(ui, "A blank limit comes from Settings.");
        let usd = Num::decimal(0.0, 10_000.0).unit("USD");
        let cost = &mut l.max_cost_usd_per_card;
        limit_field(
            ui,
            cost,
            "maxCostUsdPerCard",
            Field::new("Cost"),
            usd,
            &issues,
        );
        let rows = limit_rows(l).into_iter();
        limits_ui(ui, rows, &issues);
        sub(ui, "Scope");
        let repos = &mut ed.graph.scope.repos;
        if Field::new("Repositories")
            .mono()
            .hint("owner/name")
            .help("Empty: the repository that started the run, or any that an online node has.")
            .tags(ui, repos, Sep::Comma)
            .changed()
        {
            for r in repos.iter_mut() {
                *r = r.to_lowercase();
            }
        }
    });
}

fn limits_ui<'a>(
    ui: &mut egui::Ui,
    rows: impl ExactSizeIterator<Item = LimitRow<'a>>,
    issues: &[Issue],
) {
    for (v, label, key, num, help) in rows {
        limit_field(ui, v, key, Field::new(label).help(help), num, issues);
    }
}

fn edge_ui(ui: &mut egui::Ui, ed: &mut Editor, i: usize) {
    let Some(e) = ed.graph.edges.get(i).cloned() else {
        ed.sel = Sel::None;
        return;
    };
    let from = ed.graph.node(&e.from).cloned().unwrap_or_default();
    let to_title = ed
        .graph
        .node(&e.to)
        .map(|n| n.title.clone())
        .unwrap_or_default();
    let title = format!("{} {} {}", from.title, icons::ARROW_RIGHT, to_title);
    inspector_head(ui, "Connection", &title);
    let edge = &mut ed.graph.edges[i];
    let outcomes = from.outcomes();
    if !outcomes.is_empty() {
        let opts: Vec<(&str, &str)> = outcomes
            .iter()
            .map(|o| (o.value.as_str(), o.value.as_str()))
            .collect();
        Field::new("Outcome")
            .hint("Choose an outcome")
            .fallback(edge.outcome.clone())
            .select(ui, &mut edge.outcome, &opts);
    }
    Field::new("Label")
        .optional()
        .help("What it carries to the next step.")
        .text(ui, &mut edge.label);
    Field::new("Loop")
        .help("Sends work back to an earlier agent step.")
        .switch(ui, &mut edge.is_loop);
    if kit::danger_button(ui, &icons::label(icons::TRASH, "Remove connection")).clicked() {
        ed.graph.edges.remove(i);
        ed.sel = Sel::None;
    }
}

const LISTS: Opts<'static> = &[
    ("triage", "Triage"),
    ("backlog", "Backlog"),
    ("todo", "To do"),
    ("doing", "Doing"),
    ("review", "Review"),
    ("done", "Done"),
];

/// Factory events a person is likely to start on (any event kind works).
const EVENTS: [&str; 6] = [
    "session.ended",
    "session.finished",
    "run.finished",
    "run.*",
    "card.moved",
    "card.created",
];
const GITHUB_EVENTS: [&str; 9] = [
    "pull_request.opened",
    "pull_request.ready_for_review",
    "pull_request_review.submitted",
    "issues.opened",
    "issue_comment.created",
    "push",
    "check_suite.completed",
    "workflow_run.completed",
    "release.published",
];

fn any_list() -> Vec<(&'static str, &'static str)> {
    std::iter::once(("", "Any list"))
        .chain(LISTS.iter().copied())
        .collect()
}

/// When a cron schedule fires: in words, then the next three times.
fn cron_preview(ui: &mut egui::Ui, cron: &str, tz: &str) {
    if cron.trim().is_empty() || kls_engine::cron::parse(cron).is_err() {
        return;
    }
    if !tz.trim().is_empty() && kls_engine::cron::zone(tz).is_none() {
        return;
    }
    let zone = zone_of(tz);
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        note(ui, &kls_engine::cron::describe(cron, &zone));
        for t in kls_engine::cron::upcoming(cron, &zone, now_ms(), 3) {
            note(ui, &icons::label(icons::CLOCK, &fmt::when(t)));
        }
    });
}

/// Why a schedule cannot be read ("" when it can, or is blank).
fn cron_problem(cron: &str) -> String {
    if cron.trim().is_empty() || kls_engine::cron::parse(cron).is_ok() {
        return String::new();
    }
    let why = kls_engine::cron::describe(cron, "UTC");
    format!("{}.", why.trim_end_matches('.'))
}

fn zone_problem(tz: &str) -> &'static str {
    if tz.trim().is_empty() || kls_engine::cron::zone(tz).is_some() {
        ""
    } else {
        "Use a time zone name, such as Australia/Melbourne."
    }
}

/// The schedule and time zone boxes, and when they fire.
fn cron_fields(ui: &mut egui::Ui, cron: &mut String, tz: &mut String) -> bool {
    let zone = zone_of("");
    let mut zones = vec![zone.as_str(), "UTC"];
    zones.dedup();
    let a = Field::new("Schedule")
        .mono()
        .icon(icons::CALENDAR)
        .hint("0 9 * * 1-5")
        .help("Minute, hour, day, month, weekday")
        .error(cron_problem(cron))
        .text(ui, cron)
        .changed();
    let b = Field::new("Time zone")
        .mono()
        .hint("Factory time zone")
        .help(format!("Blank: the factory's, {zone}."))
        .error(zone_problem(tz))
        .suggest(ui, tz, &zones)
        .changed();
    cron_preview(ui, cron, tz);
    a || b
}

fn overlap_ui(ui: &mut egui::Ui, cfg: &mut Cfg) {
    let opts: Opts = &[
        ("skip_if_running", "Skip this one"),
        ("queue", "Queue"),
        ("cancel_previous", "Cancel it"),
    ];
    let f = Field::new("If a run is still going");
    pick_or(ui, cfg, "overlap", f, opts, "skip_if_running");
}

fn trigger_ui(ui: &mut egui::Ui, cfg: &mut Cfg, pk: &Pickers) {
    let kinds: Opts = &[
        ("manual", "Run button"),
        ("cron", "Schedule"),
        ("kanban", "Card moved"),
        ("event", "Factory event"),
        ("webhook", "GitHub event"),
        ("label", "GitHub label"),
    ];
    choose_or(ui, cfg, "kind", Field::new("Starts on"), kinds, "manual");
    match get(cfg, "kind").as_str() {
        "cron" => {
            let (mut cron, mut tz) = (get(cfg, "cron"), get(cfg, "tz"));
            let was = (cron.clone(), tz.clone());
            if cron_fields(ui, &mut cron, &mut tz) {
                if cron != was.0 {
                    put(cfg, "cron", cron);
                }
                if tz != was.1 {
                    put(cfg, "tz", tz);
                }
            }
            let missed: Opts = &[
                ("", "Default"),
                ("skip", "Skip"),
                ("once", "Run once"),
                ("all", "Run all"),
            ];
            let unset = match pk.missed.as_str() {
                "skip" => "skip",
                "run_all" => "run all",
                _ => "run once",
            };
            let f = Field::new("Missed while closed")
                .help(format!("Default follows Settings: {unset}."));
            pick(ui, cfg, "catchUp", f, missed);
            overlap_ui(ui, cfg);
        }
        "kanban" => {
            row(ui, 180.0, 2, |ui, i| {
                let (key, label) = [("fromList", "From list"), ("toList", "To list")][i];
                choose(ui, cfg, key, Field::new(label), &any_list());
            });
            overlap_ui(ui, cfg);
        }
        "event" => {
            let f = Field::new("Event").mono().hint("session.ended");
            suggest(ui, cfg, "event", f, &EVENTS);
            overlap_ui(ui, cfg);
            safeguards_ui(ui, cfg);
        }
        "webhook" => {
            let f = Field::new("GitHub event")
                .mono()
                .hint("pull_request.opened");
            suggest(ui, cfg, "event", f, &GITHUB_EVENTS);
            conditions_ui(ui, cfg);
            safeguards_ui(ui, cfg);
            needs_github(ui);
        }
        "label" => {
            text(ui, cfg, "label", Field::new("Label").hint("factory"));
            conditions_ui(ui, cfg);
            safeguards_ui(ui, cfg);
            needs_github(ui);
        }
        _ => {}
    }
}

fn trigger_more_ui(ui: &mut egui::Ui, cfg: &mut Cfg) {
    let kind = get(cfg, "kind");
    if matches!(kind.as_str(), "event" | "webhook" | "label") {
        let f = Field::new("Priority").help("1 goes first. Blank: 3.");
        int(ui, cfg, "priority", f, Num::whole(1, 5));
    }
    if kind == "webhook" {
        let f = Field::new("Comments on the factory's own pull requests start it too");
        flag(ui, cfg, "onFactoryBranches", f);
    }
    also_ui(ui, cfg);
}

/// Changes what an agent step starts. A step may name an agent or a crew,
/// not both, so the one that is no longer shown goes.
fn set_dispatch(cfg: &mut Cfg, kind: &str) {
    cfg.insert("dispatch".into(), json!(kind));
    if kind != "worker" {
        cfg.remove("agent");
    }
    if kind != "crew" {
        cfg.remove("crew");
    }
}

fn agent_ui(ui: &mut egui::Ui, cfg: &mut Cfg, pk: &Pickers) {
    let mut kind = agent_kind(cfg);
    let opts = [
        ("session", "Session"),
        ("worker", "Worker"),
        ("crew", "Crew"),
    ];
    if Field::new("Start")
        .fallback(kind.clone())
        .segments(ui, &mut kind, &opts)
        .changed()
    {
        set_dispatch(cfg, &kind);
    }
    match kind.as_str() {
        "crew" => {
            let defined = defined_crews();
            suggest(ui, cfg, "crew", Field::new("Crew"), &crew_options(&defined));
        }
        "session" => {}
        _ if cfg.get("adhoc").is_some_and(|a| !a.is_null()) => {
            note(
                ui,
                "Starts a one-off worker. Its prompt is under More options.",
            );
        }
        _ => suggest(ui, cfg, "agent", Field::new("Agent"), &g::workers()),
    }
    let f = Field::new("Brief")
        .hint("What should this step do?")
        .limit(Limit::Chars(g::MAX_BRIEF));
    area(ui, cfg, "brief", f, 5);
    let modes: Opts = &[
        ("agent", "Agent"),
        ("plan", "Plan"),
        ("goal", "Goal"),
        ("auto", "Auto"),
    ];
    pick_or(ui, cfg, "mode", Field::new("Mode"), modes, "agent");
    row(ui, 180.0, 2, |ui, i| {
        if i == 0 {
            let f = Field::new("Model").mono().hint("Inherit");
            suggest(ui, cfg, "model", f, &pk.models);
        } else {
            // Unset follows Settings; `auto` does not.
            let nodes = pk.run_on_nodes();
            let unset = format!("Default ({})", pk.run_on_word());
            let mut opts = vec![("", unset.as_str()), ("auto", "Any suitable node")];
            opts.extend(nodes.iter().map(|(v, l)| (v.as_str(), l.as_str())));
            choose(ui, cfg, "runOn", Field::new("Run on"), &opts);
        }
    });
    let f = Field::new("Working directory")
        .optional()
        .mono()
        .icon(icons::FOLDER);
    text(ui, cfg, "cwd", f);
    let mut wait = get(cfg, "await") != "none";
    if Field::new("Wait for it to finish")
        .help("Off: the next step starts at once.")
        .switch(ui, &mut wait)
        .changed()
    {
        let v = if wait { "session" } else { "none" };
        cfg.insert("await".into(), json!(v));
    }
    row(ui, 180.0, 2, |ui, i| {
        if i == 0 {
            let f = Field::new("Attempts").help("Blank: 1.");
            int(ui, cfg, "maxAttempts", f, Num::whole(1, 10));
        } else {
            let f = Field::new("Time limit").help("Blank: 240 minutes.");
            let num = Num::whole(1, 10_080).step(10.0).unit("minutes");
            int(ui, cfg, "timeoutMinutes", f, num);
        }
    });
}

/// What an agent step starts (`worker` when unset).
fn agent_kind(cfg: &Cfg) -> String {
    match get(cfg, "dispatch") {
        k if k.is_empty() => "worker".into(),
        k => k,
    }
}

fn agent_more_ui(ui: &mut egui::Ui, cfg: &mut Cfg, pk: &Pickers) {
    let kind = agent_kind(cfg);
    let tiers: Opts = &[
        ("", "Default"),
        ("smart", "Smart"),
        ("fast", "Fast"),
        ("decide", "Decide"),
    ];
    let f = Field::new("Model tier").help("From models.yaml, when no model is set.");
    pick(ui, cfg, "tier", f, tiers);
    pick(
        ui,
        cfg,
        "runOnFallback",
        Field::new("If that node is offline").help("Default follows Settings."),
        ON_HOST,
    );
    let f = Field::new("Continue follow-up step")
        .optional()
        .mono()
        .help("The id of the step whose work this one continues.");
    text(ui, cfg, "continue", f);
    let f = Field::new("Own card and branch").help("Even in a run that is tied to a card.");
    flag(ui, cfg, "ownCard", f);
    if kind == "crew" {
        member_models_ui(ui, cfg, &pk.models);
    }
    start_fields_ui(ui, cfg, &kind);
}

fn job_ui(
    ui: &mut egui::Ui,
    cfg: &mut Cfg,
    pk: &Pickers,
    id: &str,
    json_buf: &mut Option<(String, String)>,
) {
    text(ui, cfg, "job", Field::new("Job kind").mono());
    run_on_ui(ui, cfg, pk);
    flag(ui, cfg, "needsGh", Field::new("Needs gh signed in"));
    row(ui, 180.0, 2, |ui, i| {
        if i == 0 {
            let f = Field::new("Attempts").help("Blank: 1.");
            int(ui, cfg, "maxAttempts", f, Num::whole(1, 10));
        } else {
            let f = Field::new("Time limit").help("Blank: 600 seconds.");
            let num = Num::whole(1, 86_400).step(60.0).unit("seconds");
            int(ui, cfg, "timeoutSeconds", f, num);
        }
    });
    if json_buf.as_ref().is_none_or(|(n, _)| n != id) {
        let cur = cfg.get("payload").cloned().unwrap_or_else(|| json!({}));
        let text = serde_json::to_string_pretty(&cur).unwrap_or_default();
        *json_buf = Some((id.to_string(), text));
    }
    let Some((_, buf)) = json_buf.as_mut() else {
        return;
    };
    let read = |s: &str| {
        serde_json::from_str::<Value>(s)
            .ok()
            .filter(Value::is_object)
    };
    let bad = if read(buf).is_some() {
        ""
    } else {
        "Not a JSON object. The last good one is kept."
    };
    if Field::new("Payload")
        .mono()
        .help("A JSON object.")
        .error(bad)
        .area(ui, buf, 4)
        .changed()
        && let Some(v) = read(buf)
    {
        cfg.insert("payload".into(), v);
    }
}

fn github_action(a: &str) -> &str {
    match a {
        "draft_pr" => "Open a pull request",
        "issue_comment" => "Comment",
        "pr_review" => "Review a pull request",
        "approve_ready" => "Approve and mark ready",
        "check_run" => "Report a check",
        "file_issues" => "File issues from findings",
        "add_label" => "Add a label",
        "conflict_cards" => "Make cards for conflicts",
        "vex" => "Write the OpenVEX document",
        "create_issue" => "Open an issue",
        "issue_candidates" => "List candidates on the issue",
        "follow_up" => "Follow up",
        a => a,
    }
}

fn github_ui(ui: &mut egui::Ui, cfg: &mut Cfg) {
    let actions: Vec<(&str, &str)> = g::GITHUB_ACTIONS
        .iter()
        .map(|a| (*a, github_action(a)))
        .collect();
    let f = Field::new("GitHub action").hint("Choose an action");
    choose(ui, cfg, "action", f, &actions);
    match get(cfg, "action").as_str() {
        "draft_pr" => {
            let state: Opts = &[("", "Default"), ("draft", "Draft"), ("ready", "Ready")];
            let f = Field::new("Opens as").help("Default follows Settings.");
            pick(ui, cfg, "prState", f, state);
            let f = Field::new("Reviewers")
                .hint("codeowners")
                .help("Logins, or codeowners.");
            list_text_field(ui, cfg, "reviewers", f);
            let base: Opts = &[
                ("default", "Default branch"),
                ("pr_head", "The pull request's branch"),
            ];
            pick_or(ui, cfg, "base", Field::new("Base"), base, "default");
            let none: Opts = &[("fail", "Fail"), ("skip", "Skip")];
            let f = Field::new("If no branch was pushed");
            pick_or(ui, cfg, "ifNoBranch", f, none, "fail");
            let f = Field::new("Branch from step").optional().mono();
            text(ui, cfg, "from", f.help("The id of an agent step."));
            let f = Field::new("Refers to the issue of step").optional().mono();
            text(
                ui,
                cfg,
                "refs",
                f.help("The id of the step that opened it."),
            );
            let f = Field::new("Strategy").optional();
            text(ui, cfg, "strategy", f.help("For candidate pull requests."));
        }
        "file_issues" => {
            text(ui, cfg, "label", Field::new("Label").hint("sf:profile"));
            let f = Field::new("Title").hint("From the scan");
            text(ui, cfg, "title", f);
            let sev: Opts = &[
                ("any", "Any"),
                ("low", "Low"),
                ("medium", "Medium"),
                ("high", "High"),
                ("critical", "Critical"),
            ];
            let f = Field::new("Least severity");
            choose_or(ui, cfg, "minSeverity", f, sev, "high");
            let group: Opts = &[("run", "Run"), ("id", "Finding")];
            pick_or(ui, cfg, "group", Field::new("One issue per"), group, "run");
            let unset = if get(cfg, "group") == "id" { 5 } else { 1 };
            let f = Field::new("Most issues").help(format!("Blank: {unset}."));
            int(ui, cfg, "maxIssues", f, Num::whole(1, 10));
        }
        "create_issue" => {
            let f = Field::new("Title").hint("From the findings");
            text(ui, cfg, "title", f);
            let f = Field::new("Body").limit(Limit::Chars(g::MAX_MESSAGE));
            area(ui, cfg, "body", f, 4);
            list_text_field(ui, cfg, "label", Field::new("Labels"));
            let mut new = cfg.get("adopt").and_then(Value::as_bool) == Some(false);
            if Field::new("Always open a new issue")
                .help("Even when an issue started the run.")
                .switch(ui, &mut new)
                .changed()
            {
                if new {
                    cfg.insert("adopt".into(), json!(false));
                } else {
                    cfg.remove("adopt");
                }
            }
        }
        "issue_candidates" => {
            let f = Field::new("Issue step").mono();
            text(
                ui,
                cfg,
                "issue",
                f.help("The id of the step that opened it."),
            );
        }
        "check_run" => {
            text(ui, cfg, "name", Field::new("Check name"));
            let when: Opts = &[("always", "Always"), ("on_findings", "Only on findings")];
            pick_or(ui, cfg, "when", Field::new("Report"), when, "always");
        }
        _ => {
            let comment = cfg["action"] == "comment";
            let f = Field::new("Text");
            let f = if comment {
                f
            } else {
                f.help("Only a comment uses it.")
            };
            area(ui, cfg, "message", f, 3);
        }
    }
    note(
        ui,
        "It acts only as far as the repository's autonomy allows.",
    );
    needs_github(ui);
}

fn card_ui(ui: &mut egui::Ui, cfg: &mut Cfg) {
    let actions: Opts = &[
        ("move", "Move"),
        ("label", "Add a label"),
        ("unlabel", "Remove a label"),
        ("assign", "Assign"),
        ("ensure", "Make sure it exists"),
    ];
    choose_or(ui, cfg, "action", Field::new("Action"), actions, "move");
    let action = get(cfg, "action");
    match action.as_str() {
        "label" | "unlabel" => text(ui, cfg, "label", Field::new("Label")),
        "assign" => text(ui, cfg, "assignee", Field::new("Assignee")),
        "ensure" => text(ui, cfg, "ref", Field::new("Card reference").mono()),
        _ => choose(
            ui,
            cfg,
            "status",
            Field::new("To list").hint("Choose a list"),
            LISTS,
        ),
    }
    if action != "ensure" {
        text(
            ui,
            cfg,
            "card",
            Field::new("Card").mono().hint("The run's card"),
        );
    }
}

/// The fields of a step, by type.
fn step_ui(
    ui: &mut egui::Ui,
    node: &mut Node,
    pk: &Pickers,
    json_buf: &mut Option<(String, String)>,
) {
    let id = node.id.clone();
    let cfg = &mut node.config;
    match node.kind.as_str() {
        "trigger" => trigger_ui(ui, cfg, pk),
        "crew" => agent_ui(ui, cfg, pk),
        "job" => job_ui(ui, cfg, pk, &id, json_buf),
        "condition" => condition_ui(ui, cfg),
        "decision" => decision_ui(ui, cfg, pk),
        "github" => github_ui(ui, cfg),
        "card" => card_ui(ui, cfg),
        "read" => {
            let source: Opts = &[
                ("mirror", "Local mirror"),
                ("webhook", "The event"),
                ("api", "GitHub, live"),
            ];
            let f = Field::new("Reads from").help("Only a live read costs a GitHub call.");
            pick_or(ui, cfg, "source", f, source, "mirror");
            let what: Opts = &[
                ("pull", "Pull request"),
                ("repo", "Repository"),
                ("issues", "Open issues"),
            ];
            pick_or(ui, cfg, "what", Field::new("Reads"), what, "pull");
            if get(cfg, "source") == "api" {
                let low: Opts = &[("use_cached", "Use the mirror"), ("fail", "Fail")];
                let f = Field::new("If the live read fails");
                pick_or(ui, cfg, "onQuotaLow", f, low, "use_cached");
                needs_github(ui);
            }
            let f = Field::new("Pull request").hint("The run's pull request");
            text(ui, cfg, "number", f);
            note(ui, &format!("Later steps read it as steps.{id}.data."));
        }
        "provision" => {
            text(ui, cfg, "planId", Field::new("Host plan id").mono());
            let nodes: Vec<(&str, &str)> = pk
                .nodes
                .iter()
                .map(|(id, name)| (id.as_str(), name.as_str()))
                .collect();
            if nodes.is_empty() {
                text(ui, cfg, "node", Field::new("Node").mono());
            } else {
                choose(
                    ui,
                    cfg,
                    "node",
                    Field::new("Node").hint("Choose a node"),
                    &nodes,
                );
            }
            let f = Field::new("Host name").help("Type it to confirm.");
            text(ui, cfg, "confirmName", f);
            note(ui, "Previewed first, then run. The kill switch holds it.");
        }
        "human" => {
            let f = Field::new("Approvers").help("owner is you.");
            list_field(ui, cfg, "approvers", f);
            area(ui, cfg, "message", Field::new("Message").optional(), 3);
            let f = Field::new("Answer within").help("Blank: 24 hours.");
            int(ui, cfg, "slaHours", f, Num::whole(1, 720).unit("hours"));
            let late: Opts = &[
                ("park_and_renotify", "Wait and ask again"),
                ("end_run", "End the run"),
            ];
            let f = Field::new("If nobody answers");
            pick_or(ui, cfg, "onTimeout", f, late, "park_and_renotify");
        }
        "gate" => {
            let by: Opts = &[("manual", "A person"), ("forge", "GitHub checks")];
            let f = Field::new("Checked by").help("A person passes or fails it in Checkpoints.");
            pick_or(ui, cfg, "check", f, by, "manual");
            let fail: Opts = &[
                ("return_to_crew", "Send it back"),
                ("end_run", "End the run"),
                ("human_approval", "Ask a person"),
            ];
            let f = Field::new("If it fails")
                .help("To send it back, connect the fail port to an agent step as a loop.");
            pick_or(ui, cfg, "onFail", f, fail, "return_to_crew");
        }
        "wait" => {
            let num = Num::whole(0, 10_080).unit("minutes");
            int(ui, cfg, "minutes", Field::new("Wait"), num);
            let f = Field::new("Or until this event").optional().mono();
            suggest(ui, cfg, "event", f, &EVENTS);
            let f = Field::new("Give up after").help("Blank: waits for the event with no limit.");
            int(
                ui,
                cfg,
                "timeoutMinutes",
                f,
                Num::whole(1, 10_080).unit("minutes"),
            );
        }
        "notify" => {
            let f = Field::new("Message")
                .help("You can use {workflow}, {run}, {repo}, {node} and {status}.")
                .limit(Limit::Chars(g::MAX_MESSAGE));
            area(ui, cfg, "message", f, 4);
            let sev: Opts = &[
                ("info", "Info"),
                ("notice", "Notice"),
                ("warning", "Warning"),
                ("critical", "Critical"),
            ];
            pick_or(ui, cfg, "severity", Field::new("Severity"), sev, "info");
        }
        _ => {}
    }
}

/// What few people set: the type's own extras, the token budget and the
/// step as it is stored.
fn step_more_ui(ui: &mut egui::Ui, node: &mut Node, pk: &Pickers) {
    let open = node.budget.is_some()
        || match node.kind.as_str() {
            "trigger" => is_set(&node.config, &["priority", "onFactoryBranches", "also"]),
            "crew" => is_set(&node.config, &AGENT_MORE),
            _ => false,
        };
    disclosure(ui, "more", ("More options", "Fewer options"), open, |ui| {
        match node.kind.as_str() {
            "trigger" => trigger_more_ui(ui, &mut node.config),
            "crew" => agent_more_ui(ui, &mut node.config, pk),
            _ => {}
        }
        let mut tokens = node.budget.as_ref().map(|b| b.tokens);
        let num = Num::whole(0, i64::MAX)
            .step(10_000.0)
            .unit("tokens")
            .blank();
        if Field::new("Token budget")
            .optional()
            .opt_number(ui, &mut tokens, num)
            .changed()
        {
            node.budget = tokens.map(|tokens| g::Budget { tokens });
        }
        let json = serde_json::to_string_pretty(&node.config).unwrap_or_default();
        Field::new("Step as JSON").mono().read_only(ui, &json);
    });
}

fn node_ui(ui: &mut egui::Ui, ed: &mut Editor, id: &str) {
    let Some(node) = ed.graph.nodes.iter_mut().find(|n| n.id == id) else {
        ed.sel = Sel::None;
        return;
    };
    let pk = pickers();
    inspector_head(
        ui,
        &match type_label(&node.kind) {
            "Step" => "Step".to_string(),
            t => format!("{t} step"),
        },
        &step_head(node),
    );
    Field::new("Title")
        .help(format!("Other steps refer to it as {id}."))
        .text(ui, &mut node.title);
    step_ui(ui, node, &pk, &mut ed.json_buf);
    step_more_ui(ui, node, &pk);
    let human = node.kind == "human";
    ui.horizontal_wrapped(|ui| {
        if !human
            && kit::ghost_button(ui, &icons::label(icons::HAND_PALM, "Add approval after"))
                .clicked()
        {
            insert_approval_after(&mut ed.graph, id);
        }
        if kit::danger_button(ui, &icons::label(icons::TRASH, "Remove step")).clicked() {
            ed.graph.remove_node(id);
            ed.sel = Sel::None;
        }
    });
}

fn op_word(op: &str) -> &str {
    match op {
        "eq" => "is",
        "ne" => "is not",
        "contains" => "contains",
        "exists" => "is set",
        "missing" => "is missing",
        "gt" => "is more than",
        "gte" => "is at least",
        "lt" => "is less than",
        "lte" => "is at most",
        "in" => "is one of",
        o => o,
    }
}

fn outcome_ui(ui: &mut egui::Ui, o: &mut Cfg) -> bool {
    let was = o.clone();
    let mut s = get(o, "value");
    if Field::new("Name").mono().text(ui, &mut s).changed() {
        o.insert("value".into(), json!(s));
    }
    flag(ui, o, "end", Field::new("Ends the run"));
    *o != was
}

fn rule_ui(ui: &mut egui::Ui, r: &mut Cfg, names: &[String]) -> bool {
    let was = r.clone();
    let mut s = get(r, "path");
    if Field::new("If")
        .mono()
        .hint("steps.n2.output.x")
        .text(ui, &mut s)
        .changed()
    {
        r.insert("path".into(), json!(s));
    }
    let ops: Vec<(&str, &str)> = g::RULE_OPS.iter().map(|o| (*o, op_word(o))).collect();
    let bare = matches!(get(r, "op").as_str(), "exists" | "missing");
    row(ui, 120.0, if bare { 1 } else { 2 }, |ui, i| {
        if i == 0 {
            choose(ui, r, "op", Field::new("Test"), &ops);
        } else {
            let mut v = value_text(r.get("value").unwrap_or(&Value::Null));
            if Field::new("Value").text(ui, &mut v).changed() {
                r.insert("value".into(), text_value(&v));
            }
        }
    });
    let outs: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), n.as_str())).collect();
    let f = Field::new("Then take").hint("Choose an outcome");
    choose(ui, r, "outcome", f, &outs);
    *r != was
}

fn condition_ui(ui: &mut egui::Ui, cfg: &mut Cfg) {
    let list = |cfg: &Cfg, key: &str| {
        let l = cfg.get(key).and_then(Value::as_array).cloned();
        l.unwrap_or_default()
    };
    sub(ui, "Outcomes");
    let outs = list(cfg, "outcomes");
    let new = json!({ "value": format!("outcome_{}", outs.len() + 1) });
    if let Some(l) = rows_ui(ui, "outcomes", "Outcome", &outs, || new, outcome_ui) {
        cfg.insert("outcomes".into(), Value::Array(l));
    }
    let names: Vec<String> = list(cfg, "outcomes")
        .iter()
        .filter_map(|o| o.get("value").and_then(Value::as_str))
        .map(String::from)
        .collect();
    sub(ui, "Rules");
    note(
        ui,
        "The first match wins. A rule reads run, event, inputs or steps.<id>, such as steps.n2.status.",
    );
    let first = names.first().cloned().unwrap_or_default();
    let new = || json!({ "path": "event.data.", "op": "eq", "value": null, "outcome": first });
    let rules = list(cfg, "rules");
    if let Some(l) = rows_ui(ui, "rules", "Rule", &rules, new, |ui, r| {
        rule_ui(ui, r, &names)
    }) {
        cfg.insert("rules".into(), Value::Array(l));
    }
    let mut outs = vec![("", "None")];
    outs.extend(names.iter().map(|n| (n.as_str(), n.as_str())));
    choose(ui, cfg, "default", Field::new("If no rule matches"), &outs);
}

/// Amber "Needs GitHub" chip for steps that do nothing until it is connected.
fn needs_github(ui: &mut egui::Ui) {
    let p = palette(ui.ctx());
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        let label = icons::label(icons::GITHUB_LOGO, "Needs GitHub");
        kit::chip(ui, &label, p.amber);
        note(ui, "It does nothing until GitHub is connected.");
    });
}

fn type_icon(kind: &str) -> &'static str {
    match kind {
        "trigger" => icons::LIGHTNING,
        "crew" => icons::ROBOT,
        "job" => icons::TERMINAL,
        "condition" => icons::FLOW_ARROW,
        "decision" => icons::BRAIN,
        "provision" => icons::HARD_DRIVES,
        "wait" => icons::HOURGLASS,
        "human" => icons::HAND_PALM,
        "gate" => icons::SEAL_CHECK,
        "card" => icons::KANBAN,
        "notify" => icons::BELL,
        "github" => icons::GITHUB_LOGO,
        "read" => icons::CLOUD_ARROW_DOWN,
        _ => icons::CIRCLE,
    }
}

pub(crate) fn type_label(kind: &str) -> &'static str {
    match kind {
        "trigger" => "Trigger",
        "crew" => "Agent",
        "job" => "Job",
        "condition" => "Condition",
        "decision" => "Decision",
        "provision" => "Provision",
        "wait" => "Wait",
        "human" => "Approval",
        "gate" => "Gate",
        "card" => "Card",
        "notify" => "Notify",
        "github" => "GitHub",
        "read" => "GitHub read",
        _ => "Step",
    }
}

// ---- canvas ----------------------------------------------------------------

fn out_ports(n: &Node) -> Vec<String> {
    match n.kind.as_str() {
        "condition" | "gate" | "decision" => n.outcomes().into_iter().map(|o| o.value).collect(),
        _ => vec![String::new()],
    }
}

fn node_size(n: &Node) -> Vec2 {
    let ports = out_ports(n).len().max(1) as f32;
    Vec2::new(
        NODE_W,
        NODE_H.max(NODE_STRIP + NODE_HEAD + 16.0 + ports * PORT_GAP),
    )
}

fn node_rect(origin: Pos2, n: &Node) -> Rect {
    let p = n.position.unwrap_or_default();
    Rect::from_min_size(origin + Vec2::new(p.x, p.y), node_size(n))
}

/// Output ports sit on the right edge, centred on the card body (below the
/// kind header).
fn out_port_pos(r: Rect, n: &Node, outcome: &str) -> Pos2 {
    out_port_pos_scaled(r, n, outcome, 1.0)
}

fn in_port_pos(r: Rect) -> Pos2 {
    // Centred on the card body, like the output ports; the width gives the
    // preview's scale.
    let scale = r.width() / NODE_W;
    let body_top = r.top() + (NODE_STRIP + NODE_HEAD) * scale;
    Pos2::new(r.left(), (body_top + r.bottom()) / 2.0)
}

/// The colour of a step type: the node card's top strip and the palette
/// item's edge (triggers gold, agents cyan, logic blue, GitHub violet).
fn type_color(ui: &egui::Ui, kind: &str) -> Color32 {
    let p = palette(ui.ctx());
    match kind {
        "trigger" => p.gold_text,
        "crew" | "job" => p.cyan,
        "condition" | "wait" | "decision" => p.blue,
        "human" | "gate" => p.gold,
        "github" | "read" => p.violet,
        "card" => p.amber,
        _ => p.green,
    }
}

/// Colour for a run or step status: the kit's status colours, with running
/// in cyan as on the Runs artboard.
pub(crate) fn status_color(ui: &egui::Ui, status: &str) -> Color32 {
    let p = palette(ui.ctx());
    match status {
        "running" => p.cyan,
        "approved" => p.green,
        "rejected" => p.red,
        "skipped" | "canceled" => p.muted,
        s => kit::status_color(&p, s),
    }
}

/// The wire colour: the muted text colour, dimmed.
fn wire_color(ui: &egui::Ui) -> Color32 {
    palette(ui.ctx()).muted.gamma_multiply(0.6)
}

fn bezier(painter: &egui::Painter, a: Pos2, b: Pos2, stroke: Stroke) -> Pos2 {
    let dx = ((b.x - a.x).abs() * 0.5).max(40.0);
    let pts = [a, a + Vec2::new(dx, 0.0), b - Vec2::new(dx, 0.0), b];
    painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
        pts,
        false,
        Color32::TRANSPARENT,
        stroke,
    ));
    // The curve's midpoint (t = 0.5).
    let p = |i: usize| pts[i].to_vec2();
    (p(0) * 0.125 + p(1) * 0.375 + p(2) * 0.375 + p(3) * 0.125).to_pos2()
}

/// Paints one line of text anchored at `pos`, elided with "…" to `width`.
pub(crate) fn text_fit(
    painter: &egui::Painter,
    pos: Pos2,
    anchor: Align2,
    text: &str,
    font: FontId,
    color: Color32,
    width: f32,
) -> Rect {
    // One line never shows more than this; long tool output stays cheap.
    let text: String = text.chars().take(1000).collect();
    let mut job = egui::text::LayoutJob::simple_singleline(text, font, color);
    job.wrap = egui::text::TextWrapping {
        max_width: width.max(1.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    let galley = painter.layout_job(job);
    let rect = anchor.anchor_size(pos, galley.size());
    painter.galley(rect.min, galley, color);
    rect
}

/// A node card: panel fill, coloured top strip, a mono kind header over a
/// line, the title and a muted summary (or the step's status). Selected
/// cards get the gold edge and the soft gold glow.
fn draw_node(
    painter: &egui::Painter,
    ui: &egui::Ui,
    r: Rect,
    n: &Node,
    border: Stroke,
    status: Option<&str>,
    glow: bool,
) {
    let p = palette(ui.ctx());
    if glow {
        painter.add(
            egui::Shadow {
                offset: [0, 0],
                blur: 44,
                spread: 0,
                color: p.glow,
            }
            .as_shape(r, egui::CornerRadius::ZERO),
        );
    }
    painter.rect_filled(r, 0.0, p.panel);
    let color = type_color(ui, &n.kind);
    painter.rect_filled(
        Rect::from_min_size(r.min, Vec2::new(r.width(), NODE_STRIP)),
        0.0,
        color,
    );
    let head_bottom = r.top() + NODE_STRIP + NODE_HEAD;
    painter.hline(r.x_range(), head_bottom, Stroke::new(1.0, p.line));
    let inner = r.width() - 24.0;
    text_fit(
        painter,
        Pos2::new(r.left() + 12.0, r.top() + NODE_STRIP + NODE_HEAD / 2.0),
        Align2::LEFT_CENTER,
        &format!(
            "{}  {}",
            type_icon(&n.kind),
            type_label(&n.kind).to_uppercase()
        ),
        FontId::monospace(11.0),
        p.muted,
        inner,
    );
    text_fit(
        painter,
        Pos2::new(r.left() + 12.0, head_bottom + 10.0),
        Align2::LEFT_TOP,
        &n.title,
        FontId::proportional(14.0),
        p.text,
        inner,
    );
    let (sub, sub_color) = match status {
        Some(s) => (s.replace('_', " "), status_color(ui, s)),
        None => (step_summary(n), p.muted),
    };
    text_fit(
        painter,
        Pos2::new(r.left() + 12.0, head_bottom + 30.0),
        Align2::LEFT_TOP,
        &sub,
        FontId::proportional(12.0),
        sub_color,
        inner,
    );
    painter.rect_stroke(r, 0.0, border, StrokeKind::Inside);
    for o in out_ports(n) {
        let pt = out_port_pos(r, n, &o);
        painter.circle_filled(pt, 5.0, color);
        painter.circle_stroke(pt, 5.0, Stroke::new(1.5, p.panel));
        if !o.is_empty() {
            painter.text(
                pt + Vec2::new(8.0, -4.0),
                Align2::LEFT_BOTTOM,
                &o,
                FontId::monospace(10.0),
                p.muted,
            );
        }
    }
    if n.kind != "trigger" {
        let pt = in_port_pos(r);
        painter.circle_filled(pt, 5.0, p.muted);
        painter.circle_stroke(pt, 5.0, Stroke::new(1.5, p.panel));
    }
}

/// The canvas dot grid, moving with the pan.
fn dot_grid(painter: &egui::Painter, rect: Rect, pan: Vec2, color: Color32) {
    let ox = pan.x.rem_euclid(DOT_STEP);
    let oy = pan.y.rem_euclid(DOT_STEP);
    let mut y = rect.top() + oy;
    while y < rect.bottom() {
        let mut x = rect.left() + ox;
        while x < rect.right() {
            painter.rect_filled(
                Rect::from_center_size(Pos2::new(x, y), Vec2::splat(1.5)),
                0.0,
                color,
            );
            x += DOT_STEP;
        }
        y += DOT_STEP;
    }
}

fn canvas_ui(ui: &mut egui::Ui, ed: &mut Editor, issues: &[Issue]) {
    let p = palette(ui.ctx());
    let (resp, painter) = ui.allocate_painter(ui.available_size(), Sense::click_and_drag());
    dot_grid(&painter, resp.rect, ed.pan, p.line);
    let origin = resp.rect.min + ed.pan;
    if resp.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta);
        ed.pan += scroll;
    }
    if resp.dragged() && ed.link.is_none() {
        ed.pan += resp.drag_delta();
    }
    if resp.clicked() {
        ed.sel = Sel::None;
    }
    let bad: std::collections::HashSet<&str> = issues
        .iter()
        .filter(|i| i.level == Level::Error)
        .filter_map(|i| i.node_id.as_deref())
        .collect();
    let sel_node = match &ed.sel {
        Sel::Node(id) => Some(id.clone()),
        _ => None,
    };

    // Edges. Those touching the selected step are drawn in gold.
    let mut clicked_edge = None;
    for (i, e) in ed.graph.edges.iter().enumerate() {
        let (Some(a), Some(b)) = (ed.graph.node(&e.from), ed.graph.node(&e.to)) else {
            continue;
        };
        let from = out_port_pos(node_rect(origin, a), a, &e.outcome);
        let to = in_port_pos(node_rect(origin, b));
        let selected = ed.sel == Sel::Edge(i);
        let touches = sel_node
            .as_deref()
            .is_some_and(|s| s == e.from || s == e.to);
        let color = if selected || touches {
            p.gold
        } else if e.is_loop {
            p.amber
        } else {
            wire_color(ui)
        };
        let mid = bezier(
            &painter,
            from,
            to,
            Stroke::new(if selected { 3.0 } else { 2.0 }, color),
        );
        let mut label = e.label.clone();
        if e.is_loop {
            label = format!("{} {label}", icons::ARROWS_CLOCKWISE);
        }
        if !label.trim().is_empty() {
            painter.text(
                mid + Vec2::new(0.0, -10.0),
                Align2::CENTER_BOTTOM,
                label.trim(),
                FontId::monospace(10.0),
                if selected || touches {
                    p.gold_text
                } else {
                    p.muted
                },
            );
        }
        let hit = ui.interact(
            Rect::from_center_size(mid, Vec2::splat(12.0)),
            egui::Id::unique(("wf-edge", i)),
            Sense::click(),
        );
        painter.circle_filled(mid, if hit.hovered() { 5.0 } else { 3.5 }, color);
        if hit.clicked() {
            clicked_edge = Some(i);
        }
    }
    if let Some(i) = clicked_edge {
        ed.sel = Sel::Edge(i);
    }

    // Nodes.
    let mut select = None;
    let mut new_link: Option<(String, String)> = None;
    let mut drop_at: Option<Pos2> = None;
    let ids: Vec<String> = ed.graph.nodes.iter().map(|n| n.id.clone()).collect();
    for id in &ids {
        let Some(n) = ed.graph.node(id).cloned() else {
            continue;
        };
        let r = node_rect(origin, &n);
        let body = ui.interact(
            r,
            egui::Id::unique(("wf-node", id)),
            Sense::click_and_drag(),
        );
        if body.dragged()
            && let Some(nm) = ed.graph.node_mut(id)
        {
            let pos = nm.position.get_or_insert_default();
            pos.x += body.drag_delta().x;
            pos.y += body.drag_delta().y;
        }
        if body.clicked() || body.drag_started() {
            select = Some(id.clone());
        }
        let selected = ed.sel == Sel::Node(id.clone());
        let border = if bad.contains(id.as_str()) {
            Stroke::new(2.0, p.red)
        } else if selected {
            Stroke::new(1.5, p.gold)
        } else if body.hovered() {
            Stroke::new(1.0, p.gold_edge)
        } else {
            Stroke::new(1.0, p.line)
        };
        draw_node(&painter, ui, r, &n, border, None, selected);
        for o in out_ports(&n) {
            let pt = out_port_pos(r, &n, &o);
            let port = ui.interact(
                Rect::from_center_size(pt, Vec2::splat(14.0)),
                egui::Id::unique(("wf-port", id, &o)),
                Sense::drag(),
            );
            if port.drag_started() {
                new_link = Some((id.clone(), o.clone()));
            }
            if port.drag_stopped() {
                drop_at = ui.input(|i| i.pointer.interact_pos());
            }
        }
    }
    if let Some(s) = select {
        ed.sel = Sel::Node(s);
    }
    if let Some(l) = new_link {
        ed.link = Some(l);
    }
    if let Some((from, outcome)) = ed.link.clone() {
        if let (Some(a), Some(pt)) = (ed.graph.node(&from), ui.input(|i| i.pointer.interact_pos()))
        {
            let start = out_port_pos(node_rect(origin, a), a, &outcome);
            bezier(&painter, start, pt, Stroke::new(2.0, p.gold));
        }
        if let Some(pt) = drop_at {
            let target = ed
                .graph
                .nodes
                .iter()
                .find(|n| node_rect(origin, n).contains(pt))
                .map(|n| (n.id.clone(), n.kind.clone()));
            if let Some((to, kind)) = target
                && to != from
                && !ed
                    .graph
                    .edges
                    .iter()
                    .any(|e| e.from == from && e.to == to && e.outcome == outcome)
            {
                let from_kind = ed
                    .graph
                    .node(&from)
                    .map(|n| n.kind.clone())
                    .unwrap_or_default();
                ed.graph.edges.push(Edge {
                    from: from.clone(),
                    to,
                    outcome: outcome.clone(),
                    is_loop: from_kind == "gate" && outcome == g::OUTCOME_FAIL && kind == "crew",
                    ..Default::default()
                });
                ed.sel = Sel::Edge(ed.graph.edges.len() - 1);
            }
            ed.link = None;
        }
        if !ui.input(|i| i.pointer.any_down()) && drop_at.is_none() {
            ed.link = None;
        }
    }

    if ed.graph.nodes.is_empty() {
        painter.text(
            resp.rect.center(),
            Align2::CENTER_CENTER,
            icons::label(icons::LIGHTNING, "Add a trigger"),
            FontId::proportional(14.0),
            p.muted,
        );
    }
    painter.text(
        resp.rect.left_bottom() + Vec2::new(10.0, -8.0),
        Align2::LEFT_BOTTOM,
        "PORT DRAG: CONNECT · DRAG/SCROLL: PAN · DEL: REMOVE",
        FontId::monospace(10.0),
        p.muted,
    );

    // Delete the selection when no text box has focus.
    let typing = ui.ctx().memory(|m| m.focused().is_some());
    if !typing
        && ui.input(|i| i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace))
    {
        match ed.sel.clone() {
            Sel::Node(id) => ed.graph.remove_node(&id),
            Sel::Edge(i) if i < ed.graph.edges.len() => {
                ed.graph.edges.remove(i);
            }
            _ => {}
        }
        ed.sel = Sel::None;
    }
}

/// A read-only picture of a graph (template preview, run trace). `status`
/// colours steps by their latest status.
pub(crate) fn preview(
    ui: &mut egui::Ui,
    graph: &Graph,
    status: &HashMap<String, String>,
    height: f32,
) -> Option<String> {
    let p = palette(ui.ctx());
    let mut graph = graph.clone();
    layout_missing(&mut graph);
    let (min, max) = graph.nodes.iter().fold(
        (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN)),
        |(lo, hi), n| {
            let pos = n.position.unwrap_or_default();
            let v = Vec2::new(pos.x, pos.y);
            (lo.min(v), hi.max(v + node_size(n)))
        },
    );
    if graph.nodes.is_empty() {
        return None;
    }
    let size = Vec2::new(ui.available_width(), height);
    let (resp, painter) = ui.allocate_painter(size, Sense::hover());
    painter.rect_filled(resp.rect, 0.0, p.bg);
    dot_grid(&painter, resp.rect, Vec2::ZERO, p.line);
    painter.rect_stroke(resp.rect, 0.0, Stroke::new(1.0, p.line), StrokeKind::Inside);
    let span = (max - min).max(Vec2::splat(1.0));
    let scale = ((size.x - 20.0) / span.x)
        .min((size.y - 20.0) / span.y)
        .min(1.0);
    let to_screen =
        |pos: Pos| resp.rect.min + Vec2::new(10.0, 10.0) + (Vec2::new(pos.x, pos.y) - min) * scale;
    let rect_of = |n: &Node| {
        Rect::from_min_size(
            to_screen(n.position.unwrap_or_default()),
            node_size(n) * scale,
        )
    };
    for e in &graph.edges {
        let (Some(a), Some(b)) = (graph.node(&e.from), graph.node(&e.to)) else {
            continue;
        };
        let ra = rect_of(a);
        let rb = rect_of(b);
        let color = if e.is_loop { p.amber } else { wire_color(ui) };
        bezier(
            &painter,
            out_port_pos_scaled(ra, a, &e.outcome, scale),
            in_port_pos(rb),
            Stroke::new(1.5, color),
        );
    }
    let mut hovered = None;
    for n in &graph.nodes {
        let r = rect_of(n);
        let st = status.get(&n.id).map(String::as_str);
        let border = match st {
            Some(s) => Stroke::new(2.0, status_color(ui, s)),
            None => Stroke::new(1.0, p.line),
        };
        if scale > 0.9 {
            draw_node(&painter, ui, r, n, border, st, false);
        } else {
            painter.rect_filled(r, 0.0, p.panel);
            painter.rect_filled(
                Rect::from_min_size(r.min, Vec2::new(r.width(), (NODE_STRIP * scale).max(2.0))),
                0.0,
                type_color(ui, &n.kind),
            );
            painter.rect_stroke(r, 0.0, border, StrokeKind::Inside);
            text_fit(
                &painter,
                r.left_center() + Vec2::new(6.0, 0.0),
                Align2::LEFT_CENTER,
                &n.title,
                FontId::proportional((12.0 * scale).clamp(9.0, 12.0)),
                p.text,
                r.width() - 10.0,
            );
        }
        if resp.hovered()
            && ui
                .input(|i| i.pointer.hover_pos())
                .is_some_and(|pt| r.contains(pt))
        {
            hovered = Some(n.id.clone());
        }
    }
    hovered
}

fn out_port_pos_scaled(r: Rect, n: &Node, outcome: &str, scale: f32) -> Pos2 {
    let ports = out_ports(n);
    let i = ports.iter().position(|o| o == outcome).unwrap_or(0) as f32;
    let k = ports.len().max(1) as f32;
    let body_top = r.top() + (NODE_STRIP + NODE_HEAD) * scale;
    let centre = (body_top + r.bottom()) / 2.0;
    let top = centre - (k - 1.0) * PORT_GAP * scale / 2.0;
    Pos2::new(r.right(), top + i * PORT_GAP * scale)
}

/// What the inspector offers and the settings a blank field follows,
/// refreshed by the screen.
#[derive(Clone, Debug, Default, PartialEq)]
struct Pickers {
    /// `provider/model`.
    models: Vec<String>,
    /// (id, name).
    nodes: Vec<(String, String)>,
    /// `schedules.tz`, `schedules.missed`, `hosts.run_on`.
    tz: String,
    missed: String,
    run_on: String,
    /// `systemone.min_confidence`.
    confidence: Option<f64>,
}

impl Pickers {
    /// Nodes as `runOn` stores them.
    fn run_on_nodes(&self) -> Vec<(String, String)> {
        self.nodes
            .iter()
            .map(|(id, name)| (format!("node:{id}"), name.clone()))
            .collect()
    }

    /// Where Settings sends a step that names no node.
    fn run_on_word(&self) -> &str {
        match self.run_on.strip_prefix("node:") {
            Some(id) => self
                .nodes
                .iter()
                .find(|(n, _)| n == id)
                .map_or(id, |(_, name)| name),
            None => "any node",
        }
    }
}

static PICKERS: std::sync::Mutex<Pickers> = std::sync::Mutex::new(Pickers {
    models: Vec::new(),
    nodes: Vec::new(),
    tz: String::new(),
    missed: String::new(),
    run_on: String::new(),
    confidence: None,
});

fn pickers() -> Pickers {
    PICKERS.lock().map(|p| p.clone()).unwrap_or_default()
}

fn set_pickers(new: Pickers) {
    if let Ok(mut p) = PICKERS.lock() {
        *p = new;
    }
}

/// The zone a schedule runs in: its own, else the factory's.
fn zone_of(own: &str) -> String {
    let set = PICKERS.lock().map(|p| p.tz.clone()).unwrap_or_default();
    ops::schedule_zone(own, &set)
}

/// Whether a schedule can be sent.
fn schedule_ok(cron: &str, tz: &str) -> bool {
    !cron.trim().is_empty() && cron_problem(cron).is_empty() && zone_problem(tz).is_empty()
}

/// The zone to store for a schedule set on the Schedules tab, where the
/// engine takes a blank for UTC. What was typed goes as it is.
fn zone_to_store(typed: &str) -> String {
    match typed.trim() {
        "" => zone_of(""),
        t => t.to_string(),
    }
}

/// A step in a few words. A schedule with no zone of its own runs in the
/// factory's, not in UTC.
fn step_summary(n: &Node) -> String {
    if n.kind == "trigger" && n.trigger_kind() == "cron" {
        kls_engine::cron::describe(n.str("cron"), &zone_of(n.str("tz")))
    } else {
        n.summary()
    }
}

/// Workforce crews (Vault), for the crew picker and the member models.
static DEFINED_CREWS: std::sync::Mutex<Vec<kls_store::vault::Crew>> =
    std::sync::Mutex::new(Vec::new());

fn defined_crews() -> Vec<kls_store::vault::Crew> {
    DEFINED_CREWS.lock().map(|c| c.clone()).unwrap_or_default()
}

fn set_defined_crews(crews: Vec<kls_store::vault::Crew>) {
    if let Ok(mut c) = DEFINED_CREWS.lock() {
        *c = crews;
    }
}

/// The icon of a list trigger summary (`cron 0 3 * * *`, `webhook push +1`).
fn trigger_icon(summary: &str) -> &'static str {
    match summary.split(' ').next().unwrap_or("") {
        "cron" => icons::CLOCK,
        "kanban" => icons::KANBAN,
        "manual" => icons::HAND,
        "webhook" => icons::GITHUB_LOGO,
        "label" => icons::TAG,
        _ => icons::LIGHTNING,
    }
}

/// The repo count's hover: the scope as written, `*` when it names none.
fn scope_hover(scope: &[String]) -> String {
    if scope.is_empty() {
        "*".into()
    } else {
        scope.join(", ")
    }
}

/// `12k`, `1.2M`.
fn short_tokens(n: i64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1_000 {
        format!("{}k", n / 1_000)
    } else {
        n.to_string()
    }
}

/// Puts a human approval between `id` and every step after it.
fn insert_approval_after(g: &mut Graph, id: &str) {
    let hid = g.next_id();
    let pos = g
        .node(id)
        .and_then(|n| n.position)
        .map(|p| kls_engine::graph::Pos {
            x: p.x + 40.0,
            y: p.y + 110.0,
        });
    let mut h = kls_engine::graph::Node::new(&hid, "human", "Approve");
    h.config.insert("approvers".into(), json!(["owner"]));
    h.config.insert("slaHours".into(), json!(24));
    h.config
        .insert("onTimeout".into(), json!("park_and_renotify"));
    h.position = pos;
    // Outcome edges (conditions, decisions, gates) keep their routes.
    for e in g
        .edges
        .iter_mut()
        .filter(|e| e.from == id && e.outcome.is_empty() && !e.is_loop)
    {
        e.from = hid.clone();
    }
    g.nodes.push(h);
    g.edges.push(kls_engine::graph::Edge {
        from: id.to_string(),
        to: hid,
        ..Default::default()
    });
}

// ---- extra triggers, quick fixes, YAML ------------------------------------

/// The kind of an extra trigger (`manual` when unset).
fn also_kind(o: &Cfg) -> String {
    match get(o, "kind") {
        k if k.is_empty() => "manual".into(),
        k => k,
    }
}

fn also_row_ui(ui: &mut egui::Ui, o: &mut Cfg) -> bool {
    let was = o.clone();
    let mut kind = also_kind(o);
    let kinds = [
        ("manual", "Run button"),
        ("kanban", "Card moved"),
        ("event", "Factory event"),
        ("webhook", "GitHub event"),
        ("label", "GitHub label"),
    ];
    if Field::new("Starts on")
        .fallback(kind.clone())
        .select(ui, &mut kind, &kinds)
        .changed()
    {
        // What the old kind held means nothing to the new one.
        o.clear();
        o.insert("kind".into(), json!(kind));
    }
    let key = g::also_detail_key(&kind);
    match kind.as_str() {
        "event" => suggest(ui, o, key, Field::new("Event").mono(), &EVENTS),
        "webhook" => {
            let f = Field::new("GitHub event").mono();
            suggest(ui, o, key, f, &GITHUB_EVENTS);
        }
        "kanban" => {
            // Unlike the main trigger, an extra one must name its list.
            let f = Field::new("To list").hint("Choose a list");
            choose(ui, o, key, f, LISTS);
        }
        "label" => text(ui, o, key, Field::new("Label").hint("factory")),
        _ => {}
    }
    *o != was
}

/// "Also start on": more triggers that start the same steps.
fn also_ui(ui: &mut egui::Ui, cfg: &mut Cfg) {
    sub(ui, "Also start on");
    let list = cfg.get("also").and_then(Value::as_array).cloned();
    let new = || json!({ "kind": "event" });
    if let Some(l) = rows_ui(
        ui,
        "also",
        "Trigger",
        &list.unwrap_or_default(),
        new,
        also_row_ui,
    ) {
        put_list(cfg, "also", l);
    }
}

/// The one-click fix an issue offers, when there is one: an outcome with
/// no next step ends the run instead.
fn quick_fix_label(issue: &Issue) -> Option<&'static str> {
    (issue.code == "outcome_without_route").then_some("End the run here")
}

/// Applies [`quick_fix_label`]'s fix. True when the graph changed.
fn quick_fix(graph: &mut Graph, issue: &Issue) -> bool {
    if issue.code != "outcome_without_route" {
        return false;
    }
    let Some(n) = issue.node_id.as_deref().and_then(|id| graph.node_mut(id)) else {
        return false;
    };
    if issue.path.ends_with(".config.onFail") {
        n.config.insert("onFail".into(), json!("end_run"));
        return true;
    }
    // `nodes[i].config.outcomes[j]`: j indexes the node's outcomes (the
    // validator skips a decision's routed below-threshold and unknown).
    let Some(j) = issue
        .path
        .rsplit_once("outcomes[")
        .and_then(|(_, t)| t.trim_end_matches(']').parse::<usize>().ok())
    else {
        return false;
    };
    let Some(value) = n.outcomes().get(j).map(|o| o.value.clone()) else {
        return false;
    };
    let Some(o) = n
        .config
        .get_mut("outcomes")
        .and_then(Value::as_array_mut)
        .and_then(|list| {
            list.iter_mut()
                .find(|o| o.get("value").and_then(Value::as_str) == Some(value.as_str()))
        })
    else {
        return false;
    };
    o["end"] = json!(true);
    true
}

fn yaml_scalar(v: &Value) -> String {
    match v {
        Value::String(s) => {
            let bare = !s.is_empty()
                && s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_./@$-".contains(c))
                && !matches!(
                    s.to_ascii_lowercase().as_str(),
                    "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "~"
                );
            if bare {
                s.clone()
            } else {
                Value::String(s.clone()).to_string()
            }
        }
        other => other.to_string(),
    }
}

fn yaml_lines(v: &Value, indent: usize, out: &mut Vec<String>) {
    let pad = "  ".repeat(indent);
    let empty = |v: &Value| match v {
        Value::Array(a) => a.is_empty().then_some("[]"),
        Value::Object(o) => o.is_empty().then_some("{}"),
        _ => None,
    };
    match v {
        Value::Array(a) if a.is_empty() => out.push(format!("{pad}[]")),
        Value::Object(o) if o.is_empty() => out.push(format!("{pad}{{}}")),
        Value::Array(a) => {
            for item in a {
                if let Some(e) = empty(item) {
                    out.push(format!("{pad}- {e}"));
                } else if item.is_array() || item.is_object() {
                    let mut inner = Vec::new();
                    yaml_lines(item, indent + 1, &mut inner);
                    // The child's first line shares the dash.
                    out.push(format!("{pad}- {}", inner[0].trim_start()));
                    out.extend(inner.into_iter().skip(1));
                } else {
                    out.push(format!("{pad}- {}", yaml_scalar(item)));
                }
            }
        }
        Value::Object(o) => {
            for (k, child) in o {
                if let Some(e) = empty(child) {
                    out.push(format!("{pad}{k}: {e}"));
                } else if child.is_array() || child.is_object() {
                    out.push(format!("{pad}{k}:"));
                    yaml_lines(child, indent + 1, out);
                } else {
                    out.push(format!("{pad}{k}: {}", yaml_scalar(child)));
                }
            }
        }
        other => out.push(format!("{pad}{}", yaml_scalar(other))),
    }
}

/// Plain block YAML of a JSON value (the web's "View as YAML"): strings
/// double-quoted where a bare one would be ambiguous.
fn to_yaml(v: &Value) -> String {
    let mut out = Vec::new();
    yaml_lines(v, 0, &mut out);
    out.join("\n") + "\n"
}

/// The workflow document the YAML and JSON views show: name, slug,
/// version, then the graph as the editor holds it now.
fn workflow_doc(name: &str, slug: &str, version: i64, graph: &Graph) -> Value {
    let mut v = json!({ "name": name, "slug": slug });
    if version > 0 {
        v["version"] = json!(version);
    }
    v["graph"] = serde_json::to_value(graph).unwrap_or(Value::Null);
    v
}

/// Where a download is written: `~/Downloads/<slug>-v<n>.<ext>`.
fn download_path(slug: &str, version: i64, ext: &str) -> std::path::PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    let slug: String = slug
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || "-_".contains(*c))
        .collect();
    let slug = if slug.is_empty() { "workflow" } else { &slug };
    std::path::PathBuf::from(format!("{home}/Downloads/{slug}-v{version}.{ext}"))
}

#[cfg(test)]
mod parity_ui_tests {
    use super::*;

    /// Two frames of the inspector, with nothing pressed.
    fn show(mut add: impl FnMut(&mut egui::Ui)) {
        let ctx = egui::Context::default();
        for _ in 0..2 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                egui::CentralPanel::default().show(ui, |ui| add(ui));
            });
            out.textures_delta.clear();
        }
    }

    /// Every field of a step, the ones under "More options" too.
    fn show_step(n: &mut Node) {
        let pk = Pickers {
            models: vec!["a/b".into()],
            nodes: vec![("n1".into(), "box".into())],
            ..Default::default()
        };
        show(|ui| {
            let mut buf = None;
            step_ui(ui, n, &pk, &mut buf);
            match n.kind.as_str() {
                "trigger" => trigger_more_ui(ui, &mut n.config),
                "crew" => agent_more_ui(ui, &mut n.config, &pk),
                _ => {}
            }
            step_more_ui(ui, n, &pk);
        });
    }

    fn cfg(v: Value) -> Cfg {
        v.as_object().cloned().unwrap()
    }

    #[test]
    fn opening_a_step_changes_nothing() {
        let mut nodes: Vec<Node> = Vec::new();
        for item in g::PALETTE {
            nodes.push(g::node_from_palette(
                &Graph::default(),
                item,
                Pos::default(),
            ));
        }
        for t in kls_engine::templates::templates() {
            nodes.extend(t.graph.nodes.clone());
        }
        for d in kls_engine::defaults::entries() {
            let g = kls_engine::defaults::graph(d.key, "acme/api");
            nodes.extend(g.into_iter().flat_map(|g| g.nodes));
        }
        assert!(nodes.len() > 50, "{}", nodes.len());
        for n in nodes {
            let mut shown = n.clone();
            show_step(&mut shown);
            assert_eq!(shown, n);
        }
    }

    #[test]
    fn opening_a_step_keeps_odd_values() {
        // Empty values, values from a newer version, numbers out of range
        // and keys the form does not show.
        for (kind, c) in [
            ("trigger", json!({})),
            (
                "trigger",
                json!({"kind":"webhook","event":"x","conditions":{},"priority":9,"maxRunsPerHour":0}),
            ),
            (
                "trigger",
                json!({"kind":"label","label":" a ","conditions":{"profile":"p","drafts":"later","origin":"","paths":[]},"debounceSeconds":99999999}),
            ),
            (
                "trigger",
                json!({"kind":"cron","cron":"nope","tz":"Mars/Base","overlap":"later","catchUp":"","also":[
                    {"kind":"webhook","event":"push","conditions":{"paths":["a"]},"overlap":"queue"},{"event":"x"},7]}),
            ),
            ("trigger", json!({"kind":"later","fromList":"blocked"})),
            (
                "crew",
                json!({"dispatch":"later","mode":"x","runOn":"node:gone","await":"later","tier":"huge","memberModels":{},"stayIdleMaxS":5,"gates":{}}),
            ),
            (
                "crew",
                json!({"dispatch":"worker","crew":"belai:feature","stay":"on","stayIdleMaxS":600,"maxAttempts":99,"adhoc":{"prompt":"x","claim_lists":["a","b"],"publish":"","more":1}}),
            ),
            (
                "crew",
                json!({"dispatch":"session","dirs":"/a, /b","gitSync":"off","ask":"true","gates":{"lint_loop":true,"code_mode":"new"},
                       "answers":"[{\"choose\":1}]","mcp":[{"server":" s ","key":"k","secret":"v","scope":"x"}]}),
            ),
            (
                "crew",
                json!({"dispatch":"session","answers":[{"match":"a","choose":0,"note":"b"},{"skip":true},{"choose":"x"}]}),
            ),
            (
                "decision",
                json!({"question":"","outcomes":[{"value":"a","end":true,"why":1}],"threshold":0.333,"belowThreshold":"later","safest":"gone"}),
            ),
            (
                "condition",
                json!({"outcomes":[{"value":"a","why":1}],"rules":[{"path":"p","op":"later","value":[1,2],"outcome":"gone"}],"default":"gone"}),
            ),
            ("job", json!({"runOn":"","needsGh":false,"payload":null})),
            (
                "github",
                json!({"action":"file_issues","group":"finding","maxIssues":50,"minSeverity":"any"}),
            ),
            (
                "github",
                json!({"action":"draft_pr","reviewers":["@a"],"base":"later"}),
            ),
            (
                "github",
                json!({"action":"create_issue","label":"a ,b","adopt":true}),
            ),
            ("card", json!({"status":"blocked"})),
            ("provision", json!({"node":"gone"})),
            ("human", json!({"approvers":[]})),
        ] {
            let mut n = Node::new("n1", kind, "T");
            n.config = cfg(c);
            n.budget = Some(g::Budget { tokens: 0 });
            let was = n.clone();
            show_step(&mut n);
            assert_eq!(n, was);
        }
    }

    #[test]
    fn opening_settings_changes_nothing() {
        let mut l = kls_engine::graph::Limits {
            max_passes: Some(99),
            max_cost_usd_per_card: Some(2.5),
            ..Default::default()
        };
        let before = l.clone();
        let mut g = Graph::starter();
        g.limits = l.clone();
        let issues = validate::validate(&g, Mode::Publish);
        assert!(limit_issue(&issues, "maxPasses").is_some());
        show(|ui| {
            limits_ui(ui, run_limit_rows(&mut l).into_iter(), &issues);
            limits_ui(ui, limit_rows(&mut l).into_iter(), &issues);
            let cost = &mut l.max_cost_usd_per_card;
            let num = Num::decimal(0.0, 10_000.0);
            limit_field(ui, cost, "c", Field::new("Cost"), num, &issues);
        });
        assert_eq!(l, before);
    }

    #[test]
    fn a_blank_zone_is_the_factorys() {
        // The only test that sets the pickers.
        set_pickers(Pickers {
            tz: "Australia/Melbourne".into(),
            ..Default::default()
        });
        let mut n = Node::new("n1", "trigger", "T");
        n.config = cfg(json!({"kind":"cron","cron":"0 9 * * *"}));
        assert!(step_summary(&n).ends_with("(Australia/Melbourne)"));
        // A schedule saved with the box blank keeps running in that zone.
        assert_eq!(zone_to_store(" "), "Australia/Melbourne");
        assert_eq!(zone_to_store(" UTC "), "UTC");
        // A typing mistake is sent, so the engine can refuse it.
        assert_eq!(zone_to_store("Mars/Base"), "Mars/Base");
        n.config.insert("tz".into(), json!("UTC"));
        assert!(step_summary(&n).ends_with("(UTC)"));
        assert!(schedule_ok("0 9 * * *", "") && !schedule_ok("0 9", "UTC"));
        assert!(!schedule_ok("", "") && !schedule_ok("0 9 * * *", "Mars/Base"));
    }

    #[test]
    fn one_row_edited_leaves_the_others() {
        use egui::{Event, Modifiers, PointerButton};
        // Remove the first of two: the second keeps the keys no field shows.
        let list = [
            json!({"kind":"event","event":"a"}),
            json!({"kind":"webhook","event":"push","conditions":{"paths":["src/**"]},"overlap":"queue"}),
        ];
        let ctx = egui::Context::default();
        let frame = |events: Vec<Event>| {
            let mut got = None;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 900.0))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let r = rows_ui(ui, "also", "Trigger", &list, || json!({}), also_row_ui);
                got = got.take().or(r);
            });
            out.textures_delta.clear();
            got
        };
        assert_eq!(frame(vec![]), None);
        // Remove is at the right of the first row's head.
        let pos = Pos2::new(360.0, 26.0);
        let b = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(vec![Event::PointerMoved(pos)]);
        frame(vec![b(true)]);
        assert_eq!(frame(vec![b(false)]), Some(list[1..].to_vec()));
    }

    #[test]
    fn outcomes_that_stay_keep_their_end() {
        let mut c = cfg(json!({"outcomes":[{"value":"a","end":true},{"value":"b"}]}));
        set_outcomes(&mut c, &["a".into(), "c".into()]);
        assert_eq!(
            c["outcomes"],
            json!([{"value":"a","end":true},{"value":"c"}])
        );
    }

    #[test]
    fn switching_what_a_step_starts_drops_the_other_name() {
        let mut n = Node::new("n1", "crew", "T");
        n.config = cfg(json!({"dispatch":"worker","agent":"belai:builder"}));
        set_dispatch(&mut n.config, "crew");
        n.config.insert("crew".into(), json!("belai:feature"));
        let mut g = Graph::starter();
        n.id = "n2".into();
        g.nodes.push(n.clone());
        let both = |i: &Issue| i.message.contains("both a crew and an agent");
        assert!(!validate::validate(&g, Mode::Publish).iter().any(both));
        set_dispatch(&mut n.config, "worker");
        assert!(!n.config.contains_key("crew"));
    }

    #[test]
    fn headings_say_what_a_step_does() {
        let head = |kind: &str, c: Value| {
            let mut n = Node::new("n1", kind, "Mine");
            n.config = cfg(c);
            step_head(&n)
        };
        assert_eq!(head("trigger", json!({})), "When you press Run");
        assert_eq!(head("trigger", json!({"kind":"cron"})), "On a schedule");
        assert_eq!(
            head("trigger", json!({"kind":"webhook","event":"push"})),
            "On push"
        );
        assert_eq!(head("crew", json!({})), "Choose an agent");
        assert_eq!(head("crew", json!({"dispatch":"session"})), "New session");
        assert_eq!(head("crew", json!({"dispatch":"crew","crew":"x"})), "x");
        assert_eq!(head("notify", json!({})), "Mine");
    }

    #[test]
    fn every_stored_choice_has_a_name() {
        for a in g::GITHUB_ACTIONS {
            assert_ne!(github_action(a), a);
        }
        for o in g::RULE_OPS.iter().filter(|o| **o != "contains") {
            assert_ne!(op_word(o), *o);
        }
        let lists: Vec<&str> = LISTS.iter().map(|l| l.0).collect();
        assert_eq!(lists, g::CARD_STATUSES);
        assert_eq!(version_word("superseded"), "Archived");
        assert!(versions_say(4).ends_with("the draft, v4"));
    }

    #[test]
    fn start_field_editors_write_what_the_engine_reads() {
        use kls_core::sessions::start::StartFields;
        let mut c = cfg(json!({"dirs":"/srv/a\n /srv/b ,"}));
        assert_eq!(dirs_list(&c), ["/srv/a", "/srv/b"]);
        let dirs = dirs_list(&c);
        set_dirs(&mut c, &dirs);
        assert_eq!(c["dirs"], json!(["/srv/a", "/srv/b"]));
        c.insert("effort".into(), json!("high"));
        c.insert("gitSync".into(), json!(false));
        let f = StartFields::from_config(&c).unwrap();
        assert_eq!(f.dirs, vec!["/srv/a", "/srv/b"]);
        assert!(f.validate("session").is_ok());
        // Session-only keys are refused on a worker; the form shows why.
        assert!(f.validate("worker").is_err());
        let mut w = cfg(json!({"stay":true,"stayIdleMaxS":600,"clone":"acme/api@main"}));
        let mcp = json!({"server":"gh","key":"GITHUB_TOKEN","secret":"GH_PAT"});
        put_list(&mut w, "mcp", vec![mcp]);
        let f = StartFields::from_config(&w).unwrap();
        assert_eq!(f.mcp.len(), 1);
        assert_eq!(f.clone.as_ref().unwrap().branch, "main");
        assert!(f.validate("worker").is_ok());
        set_dirs(&mut w, &[]);
        put_list(&mut w, "mcp", vec![]);
        assert!(!w.contains_key("dirs") && !w.contains_key("mcp"));
        // Switches read the words the engine takes.
        assert_eq!(on_off(Some(&json!("off"))), Some(false));
        assert_eq!(on_off(Some(&json!("later"))), None);
    }

    #[test]
    fn answers_gates_and_adhoc_forms_write_what_the_engine_reads() {
        use kls_core::sessions::start::StartFields;
        let mut a = cfg(json!({"match":"Go?","choose":2,"note":"b"}));
        assert_eq!(answer_action(&a), "choose");
        set_answer_action(&mut a, "note");
        assert_eq!(Value::Object(a.clone()), json!({"match":"Go?","note":""}));
        assert_eq!(answer_action(&a), "note");
        set_answer_action(&mut a, "skip");
        assert_eq!(Value::Object(a), json!({"match":"Go?","skip":true}));
        // A stored JSON string reads too; a non-list does not.
        let mut cfg = cfg(json!({"answers":"[{\"choose\":1}]"}));
        assert_eq!(answer_list(&cfg).unwrap(), [json!({"choose":1})]);
        cfg.insert("answers".into(), json!(7));
        assert!(answer_list(&cfg).is_none());
        cfg.insert(
            "answers".into(),
            json!([{"match":"Proceed?","choose":2},{"note":"use main"},{"skip":true}]),
        );
        // Gates: set, read back (a stored bool reads as on), clear.
        set_gate(&mut cfg, "commit_mode", "ask");
        set_gate(&mut cfg, "finish_review", "on");
        assert_eq!(gate_value(&cfg, "commit_mode"), "ask");
        let f = StartFields::from_config(&cfg).unwrap();
        assert_eq!(f.gates.len(), 2);
        assert_eq!(f.answers_json, cfg["answers"].to_string());
        assert!(f.validate("session").is_ok());
        assert!(start_problems(&cfg, "session").is_empty());
        // The form shows what the engine validator refuses.
        let why = start_problems(&cfg, "worker");
        assert!(
            why.iter().any(|w| w == "answers apply to a session"),
            "{why:?}"
        );
        assert!(
            why.iter().any(|w| w == "gates apply to a session"),
            "{why:?}"
        );
        set_gate(&mut cfg, "code_mode", "on");
        assert!(
            start_problems(&cfg, "session")
                .iter()
                .any(|w| w.contains("code_mode"))
        );
        set_gate(&mut cfg, "code_mode", "");
        set_gate(&mut cfg, "commit_mode", "");
        set_gate(&mut cfg, "finish_review", "");
        assert!(!cfg.contains_key("gates"));
        // Ad hoc worker: list fields as the protocol names them.
        let mut w = Map::new();
        w.insert(
            "adhoc".into(),
            json!({"prompt":"triage","tools": ["read", "grep"],
                   "claim_lists": ["triage"], "publish":"none","read_only":true}),
        );
        let f = StartFields::from_config(&w).unwrap();
        let a = f.adhoc.clone().unwrap();
        assert_eq!(a.tools, ["read", "grep"]);
        assert_eq!(a.claim_lists, ["triage"]);
        assert!(a.read_only);
        assert!(start_problems(&w, "worker").is_empty());
        w.insert("agent".into(), json!("belai:builder"));
        assert!(
            start_problems(&w, "worker")
                .iter()
                .any(|x| x.contains("names no agent"))
        );
        w.remove("agent");
        w["adhoc"]["prompt"] = json!("");
        assert!(
            start_problems(&w, "worker")
                .iter()
                .any(|x| x.contains("needs a prompt"))
        );
    }

    #[test]
    fn crew_member_models_list_the_crew_then_named_agents() {
        let own: Map<String, Value> =
            serde_json::from_value(json!({"belai:builder": "a/b", "extra": "c/d"})).unwrap();
        let names = |d: &[kls_store::vault::Crew], c: &str, o| -> Vec<String> {
            crew_member_names(d, c, o)
                .into_iter()
                .map(|x| x.0)
                .collect()
        };
        assert_eq!(
            names(&[], "belai:feature", Some(&own)),
            ["belai:planner", "belai:builder", "belai:reviewer", "extra"]
        );
        assert_eq!(names(&[], "feature", None).len(), 3, "bare name");
        assert!(names(&[], "nope", None).is_empty());
        // A workforce crew wins, and carries each member's own model.
        let defined = vec![kls_store::vault::Crew {
            id: "c1".into(),
            name: "nope".into(),
            members: vec![kls_store::vault::CrewMember {
                agent: "mine".into(),
                role: String::new(),
                count: 1,
                model: "p/m".into(),
            }],
            ..Default::default()
        }];
        assert_eq!(
            crew_member_names(&defined, "nope", None),
            [("mine".to_string(), "p/m".to_string())]
        );
        assert_eq!(crew_options(&defined)[0], "nope");
        assert!(crew_options(&defined).contains(&"belai:feature"));
    }

    #[test]
    fn member_model_blank_clears_the_override() {
        let mut mm = Map::new();
        set_member_model(&mut mm, "a", " p/m ");
        assert_eq!(mm["a"], "p/m");
        set_member_model(&mut mm, "a", "  ");
        assert!(mm.is_empty());
    }

    #[test]
    fn list_helpers_pick_icons_and_scope_text() {
        assert_eq!(trigger_icon("cron 0 3 * * *"), icons::CLOCK);
        assert_eq!(trigger_icon("webhook pull_request +1"), icons::GITHUB_LOGO);
        assert_eq!(trigger_icon("manual"), icons::HAND);
        assert_eq!(trigger_icon("event run.*"), icons::LIGHTNING);
        assert_eq!(scope_hover(&[]), "*");
        assert_eq!(
            scope_hover(&["acme/api".into(), "acme/*".into()]),
            "acme/api, acme/*"
        );
    }

    #[test]
    fn limit_rows_cover_every_limit_and_name_the_validator_paths() {
        let mut g = Graph::starter();
        for (v, ..) in run_limit_rows(&mut g.limits) {
            *v = Some(-1);
        }
        for (v, ..) in limit_rows(&mut g.limits) {
            *v = Some(-1);
        }
        g.limits.max_cost_usd_per_card = Some(-1.0);
        assert_eq!(
            (
                g.limits.finalize_at_pct,
                g.limits.max_attempts_per_card,
                g.limits.max_continuations,
                g.limits.max_passes,
                g.limits.max_wall_minutes,
                g.limits.max_iterations
            ),
            (Some(-1), Some(-1), Some(-1), Some(-1), Some(-1), Some(-1))
        );
        let issues = validate::validate(&g, Mode::Publish);
        let mut keys: Vec<&str> = run_limit_rows(&mut g.limits).iter().map(|r| r.2).collect();
        keys.extend(limit_rows(&mut g.limits).iter().map(|r| r.2));
        keys.push("maxCostUsdPerCard");
        for k in &keys {
            assert!(limit_issue(&issues, k).is_some(), "{k} has no inline error");
        }
        // In range: no inline errors.
        let mut ok = Graph::starter();
        ok.limits.finalize_at_pct = Some(80);
        ok.limits.max_cost_usd_per_card = Some(5.0);
        let issues = validate::validate(&ok, Mode::Publish);
        for k in &keys {
            assert!(limit_issue(&issues, k).is_none(), "{k}");
        }
        let labels: Vec<&str> = limit_rows(&mut g.limits).into_iter().map(|r| r.1).collect();
        assert!(labels.contains(&"Tool rounds"));
    }

    #[test]
    fn approval_goes_between_a_step_and_the_next() {
        let mut g = Graph::starter();
        let mut n = kls_engine::graph::Node::new("n2", "notify", "Say");
        n.config.insert("message".into(), json!("hi"));
        g.nodes.push(n);
        g.edges.push(kls_engine::graph::Edge {
            from: "n1".into(),
            to: "n2".into(),
            ..Default::default()
        });
        insert_approval_after(&mut g, "n1");
        let h = g
            .nodes
            .iter()
            .find(|n| n.kind == "human")
            .unwrap()
            .id
            .clone();
        assert!(g.edges.iter().any(|e| e.from == "n1" && e.to == h));
        assert!(g.edges.iter().any(|e| e.from == h && e.to == "n2"));
        assert_eq!(short_tokens(12_500), "12k");
    }

    #[test]
    fn blocked_without_a_factory_provider() {
        let mut g = Graph::starter();
        let mut n = kls_engine::graph::Node::new("n2", "crew", "Build");
        n.config.insert("model".into(), json!("acme/m1"));
        g.nodes.push(n);
        assert!(
            ops::model_block(
                &g,
                &["anthropic".into()],
                &["anthropic".into(), "acme".into()]
            )
            .unwrap()
            .contains("acme")
        );
        assert!(ops::model_block(&g, &["acme".into()], &["acme".into()]).is_none());
        assert!(
            ops::model_block(&Graph::starter(), &[], &["acme".into()]).is_none(),
            "no model step, nothing blocks"
        );
    }
}

#[cfg(test)]
mod sf_p2_ui_tests {
    use super::*;

    #[test]
    fn extra_triggers_validate() {
        // What the editor writes is what the validator accepts.
        let mut g = Graph::starter();
        g.nodes[0].config.insert(
            "also".into(),
            json!([{"kind":"event","event":"session.ended"},{"kind":"label","label":"sf:fix"},{"kind":"manual"},{"kind":"kanban","toList":"todo"}]),
        );
        let mut n = Node::new("n2", "notify", "Say");
        n.config.insert("message".into(), json!("hi"));
        g.nodes.push(n);
        g.edges.push(Edge {
            from: "n1".into(),
            to: "n2".into(),
            ..Default::default()
        });
        assert!(!validate::has_errors(&validate::validate(
            &g,
            Mode::Publish
        )));
        assert_eq!(also_kind(&Map::new()), "manual");
    }

    fn unrouted(cfg: Value, kind: &str) -> Graph {
        let mut g = Graph::starter();
        let mut n = Node::new("n2", kind, "Pick");
        if let Value::Object(m) = cfg {
            n.config = m;
        }
        g.nodes.push(n);
        g.edges.push(Edge {
            from: "n1".into(),
            to: "n2".into(),
            ..Default::default()
        });
        g
    }

    /// Fixes one issue at a time, checking again after each (as the
    /// panel does every frame).
    fn fix_all(g: &mut Graph) -> usize {
        let mut n = 0;
        while let Some(i) = validate::validate(g, Mode::Publish)
            .into_iter()
            .find(|i| i.code == "outcome_without_route")
        {
            assert_eq!(quick_fix_label(&i), Some("End the run here"));
            assert!(quick_fix(g, &i), "{}", i.path);
            n += 1;
            assert!(n < 10, "the fix does not settle");
        }
        n
    }

    #[test]
    fn quick_fix_ends_an_unrouted_outcome() {
        let mut g = unrouted(
            json!({"outcomes":[{"value":"yes"},{"value":"no"}],"default":"no","rules":[]}),
            "condition",
        );
        assert_eq!(fix_all(&mut g), 2);
        assert_eq!(fix_all(&mut g), 0, "fixed for good");
        let mut g = unrouted(
            json!({"question":"Q?","outcomes":[{"value":"a"},{"value":"b"}],"threshold":0.7,"belowThreshold":"route","onAbstain":"route"}),
            "decision",
        );
        assert_eq!(fix_all(&mut g), 2);
        assert_eq!(fix_all(&mut g), 0);
        let mut g = unrouted(json!({"check":"manual","onFail":"return_to_crew"}), "gate");
        assert_eq!(fix_all(&mut g), 1);
        assert_eq!(g.node("n2").unwrap().str("onFail"), "end_run");
        let other = Issue {
            code: "required".into(),
            level: Level::Error,
            message: String::new(),
            path: String::new(),
            node_id: None,
        };
        assert!(quick_fix_label(&other).is_none() && !quick_fix(&mut g, &other));
    }

    #[test]
    fn yaml_view_and_download_path() {
        let v = json!({"name":"Fix CI","slug":"fix-ci","list":[],"graph":{"nodes":[{"id":"n1","config":{"kind":"manual","on":"yes"}}],"edges":[]}});
        let y = to_yaml(&v);
        assert!(y.contains("name: \"Fix CI\"\n"), "{y}");
        assert!(y.contains("slug: fix-ci\n"));
        assert!(y.contains("list: []\n"));
        assert!(y.contains("  nodes:\n    - config:\n"), "{y}");
        assert!(y.contains("on: \"yes\""), "a reserved word is quoted");
        assert!(y.contains("edges: []"));
        assert_eq!(to_yaml(&json!(3)), "3\n");
        let d = workflow_doc("Fix CI", "fix-ci", 2, &Graph::starter());
        assert_eq!(d["version"], 2);
        assert!(d["graph"]["nodes"].is_array());
        assert!(
            workflow_doc("x", "x", 0, &Graph::starter())
                .get("version")
                .is_none()
        );
        let p = download_path("fix/../ci", 3, "yaml");
        assert!(
            p.to_string_lossy().ends_with("/Downloads/fixci-v3.yaml"),
            "{p:?}"
        );
        assert!(
            download_path("", 1, "json")
                .to_string_lossy()
                .ends_with("workflow-v1.json")
        );
    }

    #[test]
    fn read_nodes_have_an_icon_and_label() {
        assert_eq!(type_label("read"), "GitHub read");
        assert_eq!(type_icon("read"), icons::CLOUD_ARROW_DOWN);
    }
}
