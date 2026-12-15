//! Sessions screen: live and recent belai sessions, a session's transcript
//! with its prompt composer, answer box and controls, and starting a new
//! session on an rc-capable node. Owner: M1 sessions workstream.

mod filters;
mod reply;
mod start;

pub use start::{Preset, open_on_host};

use crate::fmt;
use crate::kit::dialog::plain_button;
use crate::kit::field::{self, Field};
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::screens::native_sessions::{self, Age, NativeActions};
use crate::screens::session_delete;
use crate::screens::workflows::text_fit;
use crate::theme::palette;
use crate::{icons, kit, theme};
use egui::{Align2, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use kls_core::DispatchSpec;
use kls_core::belai::{Accepts, SessionExtras};
use kls_core::gateway::McpBinding;
use kls_core::sessions::catalog::{self, Row};
use kls_core::sessions::{Dispatch, Entry, InboxBody, InboxItem, Session, SessionQuery};
use kls_core::sessions::{original, purge};
use kls_store::native::NativeSession;
use kls_store::{Node, now_ms};
use start::NewSession;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

pub const READY: bool = true;
/// The focus id that opens the New session dialog (`keleustes://sessions/new`).
pub const NEW_FOCUS: &str = "new";

/// A session the host has not reported for this long reads as quiet.
const LIVE_WINDOW_MS: i64 = 45_000;
/// Body lines shown for one entry before "… more".
const MAX_BODY_LINES: usize = 400;
/// Width of the transcript's role column.
const ROLE_W: f32 = 104.0;

#[derive(Clone, Default)]
struct ListData {
    /// Recorded and native sessions of every host.
    rows: Arc<Vec<Row>>,
    /// A host has more than were read.
    more: bool,
    nodes: Arc<Vec<Node>>,
    online: Arc<Vec<String>>,
    /// Session id to the crew its worker belongs to (node status).
    crews: Arc<Vec<(String, String)>>,
    /// Node id to why its sessions cannot be deleted there now.
    no_delete: Arc<HashMap<String, String>>,
    /// Native key to what becomes of it after a teleport that removes it.
    originals: Arc<HashMap<String, String>>,
}

/// Keleustes runs the session itself: it takes no files or A2A.
fn without_belai(data: &ListData, s: &Session) -> bool {
    let n = data.nodes.iter().find(|n| n.id == s.node_id);
    n.is_some_and(|n| n.host.capabilities.harness_only)
}

/// It runs in the harness's JSON mode, so there is no screen to show or keys
/// to press.
fn no_terminal(d: &Detail) -> bool {
    let h = d.extras.as_ref().and_then(|x| x.harness.as_ref());
    h.is_some_and(|h| h.transcript_source == "json")
}

#[derive(Clone, Default)]
struct Detail {
    id: String,
    session: Option<Session>,
    entries: Arc<Vec<Entry>>,
    inbox: Arc<Vec<InboxItem>>,
    /// Structured ask, accepts, git and usage (WP-A).
    extras: Option<SessionExtras>,
    /// Who asked for it, when another node did (WP-I provenance).
    origin: String,
    /// Delivered / agent / verified, kept apart (O-061; OP-1 hook).
    axes: String,
    /// The `--label` a console dispatch carried (O-008; OP-1 hook).
    label: String,
    /// Run step, budgets, PR checks, cards, todo (WP5).
    context: kls_core::sessions::context::SessionContext,
    /// How it ended (outcome taxonomy); empty while open.
    outcome: String,
    /// The agent profile's effort, when known.
    effort: String,
    /// What it ran on and touched (the session fact index).
    facts: Vec<kls_core::audit::facts::Fact>,
    /// A read-only mirror of a live native session (native adoption
    /// `follow`): no composer, keys, controls or Screen.
    read_only: bool,
    /// "Migrated from codex"; empty for a session that was not.
    migrated: String,
    /// What Keleustes applies after start; the person's input waits for it.
    handoff: Option<kls_core::sessions::handoff::View>,
}

/// Entries already loaded for the selected session, so a new entry costs
/// one small query instead of a full reload.
#[derive(Default)]
struct EntryCache {
    id: String,
    entries: Arc<Vec<Entry>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StateFilter {
    Open,
    Waiting,
    Ended,
    All,
}

impl StateFilter {
    fn label(self) -> String {
        let (icon, word) = match self {
            StateFilter::Open => (icons::PLAY, "Live"),
            StateFilter::Waiting => (icons::CLOCK, "Waiting"),
            StateFilter::Ended => (icons::STOP, "Ended"),
            StateFilter::All => (icons::LIST, "All"),
        };
        icons::label(icon, word)
    }

    fn admits(self, r: &Row) -> bool {
        match self {
            StateFilter::Open => r.open(),
            StateFilter::Waiting => r
                .session
                .as_ref()
                .is_some_and(|s| s.is_open() && !s.pending_question_id.is_empty()),
            StateFilter::Ended => !r.open(),
            StateFilter::All => true,
        }
    }
}

/// Where a session came from (the list's source tabs).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Source {
    All,
    /// Asked for from this console.
    Console,
    /// A workflow run.
    Run,
    /// A worker claiming cards.
    Worker,
    /// Started on the host itself (or by a peer node).
    Host,
}

impl Source {
    /// A native session nobody ran from here was started on its host.
    fn of_row(r: &Row) -> Source {
        r.session.as_ref().map_or(Source::Host, Source::of)
    }

    fn of(s: &Session) -> Source {
        if !s.run_id.is_empty() {
            Source::Run
        } else if s.kind == "worker" {
            Source::Worker
        } else if !s.dispatch_id.is_empty() {
            Source::Console
        } else {
            Source::Host
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LineKind {
    Header,
    Body(usize),
    More(usize),
}

#[derive(Clone, Copy)]
struct Line {
    entry: usize,
    kind: LineKind,
}

/// What the New session dialog needs for a harness: the key policy, the
/// vault keys (metadata only) and ended harness sessions it may resume:
/// (node, harness, cwd, native session id, title).
#[derive(Clone, Default)]
struct HarnessCtx {
    policy: kls_core::harness::KeyPolicy,
    keys: Vec<kls_store::vault::SecretMeta>,
    resumable: Vec<(String, String, String, String, String)>,
    /// The native sessions among `resumable`: (node, harness, native id,
    /// key). Starting one goes through `adopt_native` (live refusal, kill
    /// switch, audit), not a plain harness resume.
    native_keys: Vec<(String, String, String, String)>,
    /// Measured startup per (node, harness) from stored end facts.
    startup: kls_core::harness::StartupTable,
    /// Stored MCP bindings (names only) the dialog may attach.
    mcp: Vec<McpBinding>,
    /// Local models (Local models screen) a belai session may run on.
    local_models: Vec<kls_core::llm::providers::SessionModel>,
    /// Per node: (`--web-controls`, `--web-allow-guardrails-off`), from its
    /// inventory.
    gates: HashMap<String, (bool, bool)>,
    /// Saved New session settings.
    presets: Vec<kls_store::presets::SessionPreset>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DetailTab {
    Transcript,
    Screen,
    A2a,
}

pub struct Screen {
    list: Loader<ListData>,
    detail: Loader<Detail>,
    dispatches: Loader<Arc<Vec<Dispatch>>>,
    selected: Arc<Mutex<Option<String>>>,
    filter: String,
    state_filter: StateFilter,
    node_filter: String,
    /// The Agent filter: "" all, "belai", or a harness id (K2).
    agent_filter: String,
    composer: String,
    /// Files and images on the next prompt (#53).
    composer_attach: super::attach::AttachBox,
    answer: String,
    /// Clarify choices for the open ask: (ask id, chosen per group).
    clarify: (String, Vec<Vec<bool>>),
    /// The control picked from the menu and its arguments.
    control: Option<String>,
    control_args: String,
    /// The console session action picked (#45) and its text.
    action: Option<String>,
    action_text: String,
    /// The relay note being edited: (ask id, text).
    relay_edit: (String, String),
    /// The first prompt of a resume or fork (#46).
    resume_prompt: String,
    expanded: HashSet<i64>,
    /// Rebuilt when (session, entry count, expansion) changes.
    lines: Vec<Line>,
    lines_key: (String, usize, u64),
    /// Entries a rewind took off the conversation (#45), with `lines`.
    rewound: HashSet<i64>,
    expand_gen: u64,
    picked: Option<i64>,
    confirm_stop: bool,
    new: Option<NewSession>,
    /// Key policy, vault keys and resumable harness sessions for the dialog.
    harness_ctx: Loader<HarnessCtx>,
    tab: DetailTab,
    /// The attached harness screen: (session, view, live feed).
    screen_view: Option<(
        String,
        super::harness_screen::ScreenView,
        kls_node::screen::Attached,
    )>,
    a2a: Option<super::harness_a2a::A2aPanel>,
    source: Source,
    /// Group the list by crew.
    by_crew: bool,
    /// Git strip: the branch to switch to, the node to teleport to.
    git_branch: String,
    teleport_to: String,
    /// The factory context panel is open.
    show_context: bool,
    /// The facts panel (ran on, touched) is open.
    show_facts: bool,
    age: Age,
    /// Sessions read per host ("Show more" raises it).
    per_host: Arc<AtomicI64>,
    /// Continue, Follow and Teleport of native sessions.
    native: NativeActions,
    delete: Option<session_delete::Dialog>,
    /// The session whose hand-off was last seen still applying.
    handoff_wait: String,
}

async fn load_list(core: kls_core::Core, per_host: i64) -> anyhow::Result<ListData> {
    let online = match core.gateway() {
        Ok(g) => g.online().await,
        Err(_) => Vec::new(),
    };
    let crews = core
        .node_statuses()
        .await
        .unwrap_or_default()
        .into_iter()
        .flat_map(|(_, _, st)| st.workers)
        .filter(|w| !w.crew.is_empty() && !w.session_id.is_empty())
        .map(|w| (w.session_id, w.crew))
        .collect();
    let mut nodes = core.store().nodes().await?;
    // Brokers serve models; they never run sessions.
    nodes.retain(|n| n.kind == "node");
    let mut no_delete = HashMap::new();
    let mut originals = HashMap::new();
    for n in &nodes {
        originals.extend(original::notes(&core, &n.id).await?);
        if let Some(why) = purge::blocked(&core, &n.id).await? {
            no_delete.insert(n.id.clone(), why);
        }
    }
    let c = catalog::catalog(&core, "", per_host).await?;
    Ok(ListData {
        rows: Arc::new(c.rows),
        more: c.more,
        nodes: Arc::new(nodes),
        online: Arc::new(online),
        crews: Arc::new(crews),
        no_delete: Arc::new(no_delete),
        originals: Arc::new(originals),
    })
}

impl Screen {
    pub fn new(model: &Model) -> Self {
        let per_host = Arc::new(AtomicI64::new(catalog::PAGE));
        let limit = per_host.clone();
        let on = &["session.", "native.", "node.", "host.inventory"];
        let list = Loader::new(model, on, move |core| {
            let limit = limit.load(Ordering::Relaxed);
            async move { load_list(core, limit).await }
        });
        let selected: Arc<Mutex<Option<String>>> = Arc::default();
        let cache: Arc<Mutex<EntryCache>> = Arc::default();
        let sel = selected.clone();
        let detail = Loader::new(model, &["session.", "handoff."], move |core| {
            let sel = sel.clone();
            let cache = cache.clone();
            async move {
                let Some(id) = sel.lock().unwrap().clone() else {
                    return Ok(Detail::default());
                };
                let store = core.store();
                let session = store.session(&id).await?;
                let (have, from) = {
                    let c = cache.lock().unwrap();
                    if c.id == id {
                        (c.entries.clone(), c.entries.last().map(|e| e.idx + 1))
                    } else {
                        (Arc::default(), None)
                    }
                };
                let expect = session.as_ref().map(|s| s.entry_count as usize);
                let mut entries = match from {
                    Some(from) => {
                        let more = store.entries(&id, from, 0).await?;
                        if more.is_empty() {
                            have
                        } else {
                            let mut v = (*have).clone();
                            v.extend(more);
                            Arc::new(v)
                        }
                    }
                    None => Arc::new(store.entries(&id, 0, 0).await?),
                };
                // A host that filled a gap below the cached tail: reload all.
                if expect.is_some_and(|n| n != entries.len()) {
                    entries = Arc::new(store.entries(&id, 0, 0).await?);
                }
                *cache.lock().unwrap() = EntryCache {
                    id: id.clone(),
                    entries: entries.clone(),
                };
                let inbox = store.inbox_items(&id, 50).await?;
                let extras = store.session_extras(&id).await?;
                let mut origin = String::new();
                if let Some(s) = session.as_ref().filter(|s| !s.dispatch_id.is_empty())
                    && let Some(d) = store.dispatch(&s.dispatch_id).await?
                    && let Ok(spec) = serde_json::from_str::<DispatchSpec>(&d.spec_json)
                    && let Some(t) = spec.trigger.filter(|t| t.source == "node")
                {
                    origin = if t.origin_name.is_empty() {
                        t.origin_node
                    } else {
                        t.origin_name
                    };
                }
                let mut label = String::new();
                if let Some(s) = session.as_ref().filter(|s| !s.dispatch_id.is_empty())
                    && let Some(d) = store.dispatch(&s.dispatch_id).await?
                    && let Ok(spec) = serde_json::from_str::<DispatchSpec>(&d.spec_json)
                    && let Some(t) = spec.trigger.filter(|t| t.source == "console")
                {
                    label = t.subject;
                }
                let axes = core
                    .session_axes(&id)
                    .await
                    .map(|a| a.label())
                    .unwrap_or_default();
                let context = core.session_context(&id).await.unwrap_or_default();
                let outcome = match session.as_ref() {
                    Some(s) if !s.is_open() => core
                        .session_outcome(&id)
                        .await
                        .map(|o| o.outcome.to_string())
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                let mut effort = String::new();
                if let Some(s) = session.as_ref().filter(|s| !s.agent.is_empty())
                    && let Some(a) = store.agent_profile_by_name(&s.agent).await?
                {
                    effort = serde_json::from_str::<serde_json::Value>(&a.meta_json)
                        .ok()
                        .and_then(|v| v.get("effort").and_then(|e| e.as_str()).map(String::from))
                        .unwrap_or_default();
                }
                let facts = kls_core::audit::facts::session_facts(&core, &id)
                    .await
                    .unwrap_or_default();
                let read_only = core.native_read_only(&id).await.unwrap_or(false);
                let migrated = match &session {
                    Some(s) => core.migrated_from(&s.dispatch_id).await?,
                    None => None,
                };
                let handoff = kls_core::sessions::handoff::of_session(&core, &id)
                    .await
                    .unwrap_or_default();
                Ok(Detail {
                    handoff,
                    read_only,
                    migrated: migrated
                        .map(|h| format!("Migrated from {h}"))
                        .unwrap_or_default(),
                    facts,
                    context,
                    outcome,
                    effort,
                    id,
                    session,
                    entries,
                    inbox: Arc::new(inbox),
                    extras,
                    origin,
                    axes,
                    label,
                })
            }
        });
        let harness_ctx = Loader::new(
            model,
            &[
                "harness.",
                "vault.",
                "session.ended",
                "llm.provider.",
                "host.inventory",
            ],
            |core| async move {
                let ended = core
                    .store()
                    .sessions(&SessionQuery {
                        limit: 200,
                        ..Default::default()
                    })
                    .await?
                    .into_iter()
                    .filter(|s| !s.is_open())
                    .collect::<Vec<_>>();
                let mut resumable = Vec::new();
                for s in ended {
                    if let Some(h) = core
                        .store()
                        .session_extras(&s.id)
                        .await?
                        .and_then(|x| x.harness)
                        && !h.session_id.is_empty()
                    {
                        resumable.push((
                            s.node_id.clone(),
                            h.harness,
                            s.cwd.clone(),
                            h.session_id,
                            title_of(&s),
                        ));
                    }
                }
                // Native sessions the nodes report (native adoption): ended,
                // resumable ones in an offered directory.
                let mut native_keys = Vec::new();
                for r in core
                    .native_sessions(&kls_store::native::NativeQuery {
                        limit: 500,
                        ..Default::default()
                    })
                    .await
                    .unwrap_or_default()
                {
                    if native_resumable(&r)
                        && !resumable
                            .iter()
                            .any(|x| x.0 == r.node_id && x.1 == r.harness && x.3 == r.native_id)
                    {
                        resumable.push((
                            r.node_id.clone(),
                            r.harness.clone(),
                            r.cwd.clone(),
                            r.native_id.clone(),
                            format!("native · {}", super::native_sessions::title_text(&r)),
                        ));
                        native_keys.push((
                            r.node_id.clone(),
                            r.harness.clone(),
                            r.native_id.clone(),
                            r.key.clone(),
                        ));
                    }
                }
                let mut gates = HashMap::new();
                for n in core.store().nodes().await? {
                    if let Some((_, inv)) = kls_core::hosts::inventory(&core, &n.id).await? {
                        let g = &inv.gates;
                        gates.insert(n.id, (g.web_controls, g.allow_guardrails_off));
                    }
                }
                Ok(HarnessCtx {
                    policy: core.harness_key_policy().await?,
                    gates,
                    presets: kls_core::sessions::presets::list(&core)
                        .await
                        .unwrap_or_default(),
                    keys: kls_core::vault::list_secrets(&core)
                        .await
                        .unwrap_or_default(),
                    resumable,
                    native_keys,
                    startup: core.harness_startup().await?,
                    mcp: kls_core::sessions::start::mcp_bindings(&core)
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .map(|b| b.binding)
                        .collect(),
                    local_models: kls_core::llm::providers::session_models(&core)
                        .await
                        .unwrap_or_default(),
                })
            },
        );
        let dispatches = Loader::new(model, &["dispatch."], |core| async move {
            Ok(Arc::new(core.store().dispatches(None, 50).await?))
        });
        Self {
            list,
            detail,
            dispatches,
            selected,
            filter: String::new(),
            state_filter: StateFilter::Open,
            node_filter: String::new(),
            agent_filter: String::new(),
            composer: String::new(),
            composer_attach: Default::default(),
            answer: String::new(),
            clarify: Default::default(),
            control: None,
            control_args: String::new(),
            action: None,
            action_text: String::new(),
            relay_edit: (String::new(), String::new()),
            resume_prompt: String::new(),
            expanded: HashSet::new(),
            lines: Vec::new(),
            lines_key: Default::default(),
            rewound: HashSet::new(),
            expand_gen: 0,
            picked: None,
            confirm_stop: false,
            new: None,
            harness_ctx,
            tab: DetailTab::Transcript,
            screen_view: None,
            a2a: None,
            source: Source::All,
            by_crew: false,
            git_branch: String::new(),
            teleport_to: String::new(),
            show_context: true,
            show_facts: false,
            age: Age::Any,
            per_host,
            native: NativeActions::default(),
            delete: None,
            handoff_wait: String::new(),
        }
    }

    /// Opens a session by id; `new` opens the New session dialog (tray).
    pub fn focus(&mut self, id: &str) {
        if id == NEW_FOCUS {
            self.new = Some(NewSession::open());
            return;
        }
        self.select(Some(id.to_string()));
    }

    fn select(&mut self, id: Option<String>) {
        let mut s = self.selected.lock().unwrap();
        if *s != id {
            *s = id;
            drop(s);
            self.composer.clear();
            self.composer_attach.clear();
            self.answer.clear();
            self.expanded.clear();
            self.picked = None;
            self.confirm_stop = false;
            self.detail.reload();
        }
    }

    fn selected_id(&self) -> Option<String> {
        self.selected.lock().unwrap().clone()
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        let data = match self.list.get() {
            Some(Ok(d)) => d,
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
                return;
            }
            None => {
                ui.spinner();
                return;
            }
        };
        self.take_preset(ui.ctx());
        self.follow_dispatch(&data);

        let new = &mut self.new;
        let node = &self.node_filter;
        kit::page_header(ui, icons::TERMINAL_WINDOW, "Sessions", |ui| {
            if theme::primary_button(ui, &icons::label(icons::PLUS, "New session")).clicked() {
                *new = Some(NewSession::open());
            }
            let label = icons::label(icons::ARROWS_CLOCKWISE, "Scan now");
            if kit::ghost_button(ui, &label)
                .on_hover_text(
                    "Look for the sessions of every agent on the hosts shown \
                     (they also scan every two minutes)",
                )
                .clicked()
            {
                scan(model, node.clone());
            }
        });

        // The list would take every pixel it can; leave the transcript at
        // least half when a session is open.
        let max_list = if self.selected_id().is_some() {
            (ui.available_width() * 0.5).max(320.0)
        } else {
            ui.available_width()
        };
        egui::Panel::left("sessions_list")
            .frame(kit::card(ui).outer_margin(egui::Margin {
                left: 0,
                right: 16,
                top: 0,
                bottom: 0,
            }))
            .show_separator_line(false)
            .resizable(true)
            .default_size(420.0_f32.min(max_list))
            .min_size(320.0)
            .max_size(max_list)
            .show(ui, |ui| self.list_ui(ui, &data));

        egui::CentralPanel::default()
            .frame(kit::card(ui))
            .show(ui, |ui| match self.selected_id() {
                Some(id) if id.starts_with(NATIVE) => self.native_ui(ui, model, &data, &id),
                Some(id) => self.detail_ui(ui, model, &data, &id),
                None => {
                    ui.add_space(24.0);
                    ui.vertical_centered(|ui| {
                        kit::empty(ui, icons::TERMINAL_WINDOW, "No session selected");
                    });
                }
            });

        self.new_dialog(ui.ctx(), model, &data);
        self.native
            .dialogs_ui(ui.ctx(), model, &data.rows, &data.nodes, &data.no_delete);
        if let Some(mut d) = self.delete.take() {
            match d.ui(ui.ctx(), model) {
                None => self.delete = Some(d),
                Some(true) if self.selected_id().is_some_and(|id| d.is_for(&id)) => {
                    self.select(None);
                }
                Some(_) => {}
            }
        }
        // "Updated" ages and the live window lapses without an event.
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs(5));
    }

    // ---- list ----------------------------------------------------------------

    fn list_ui(&mut self, ui: &mut egui::Ui, data: &ListData) {
        let now = now_ms();
        let p = palette(ui.ctx());
        let live = data.rows.iter().filter(|r| is_live(r, now)).count();
        let waiting = data
            .rows
            .iter()
            .filter(|r| StateFilter::Waiting.admits(r))
            .count();
        egui::Frame::new()
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    for f in [
                        StateFilter::Open,
                        StateFilter::Waiting,
                        StateFilter::Ended,
                        StateFilter::All,
                    ] {
                        if kit::pill(ui, &f.label(), self.state_filter == f).clicked() {
                            self.state_filter = f;
                        }
                    }
                });
                ui.add_space(4.0);
                self.filters_ui(ui, data);
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    kit::dot(ui, if live > 0 { p.green } else { p.muted });
                    ui.label(
                        RichText::new(format!("{live} live"))
                            .size(12.0)
                            .color(p.muted),
                    );
                    ui.add_space(6.0);
                    kit::dot(ui, if waiting > 0 { p.gold_text } else { p.muted });
                    ui.label(
                        RichText::new(format!("{waiting} waiting"))
                            .size(12.0)
                            .color(p.muted),
                    );
                    ui.add_space(6.0);
                    let on = self.filters_line();
                    ui.label(RichText::new(on).size(12.0).color(p.muted));
                });
            });
        let r = ui.min_rect();
        ui.painter()
            .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));

        let needle = self.filter.trim().to_lowercase();
        let since = self.age.since(now);
        let rows: Vec<&Row> = data
            .rows
            .iter()
            .filter(|r| self.state_filter.admits(r))
            .filter(|r| self.node_filter.is_empty() || r.node_id() == self.node_filter)
            .filter(|r| self.source == Source::All || Source::of_row(r) == self.source)
            .filter(|r| self.agent_filter.is_empty() || agent_of_row(r) == self.agent_filter)
            .filter(|r| r.at() >= since && mentions(r, &needle))
            .collect();
        if rows.is_empty() {
            ui.add_space(16.0);
            ui.vertical_centered(|ui| {
                if data.rows.is_empty() {
                    kit::empty(ui, icons::TERMINAL_WINDOW, "No sessions");
                    if theme::primary_button(ui, &icons::label(icons::PLUS, "New session"))
                        .clicked()
                    {
                        self.new = Some(NewSession::open());
                    }
                } else {
                    kit::empty(ui, icons::FUNNEL, "No matches");
                    // Sessions found by a scan are mostly idle, so Live hides them.
                    if self.state_filter != StateFilter::All
                        && ui
                            .button(icons::label(icons::LIST, "Show every state"))
                            .clicked()
                    {
                        self.state_filter = StateFilter::All;
                    }
                    if data.more {
                        self.more_ui(ui);
                    }
                }
            });
            return;
        }
        if data.more {
            egui::Panel::bottom("sessions_more")
                .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(12, 6)))
                .resizable(false)
                .show(ui, |ui| self.more_ui(ui));
        }
        let selected = self.selected_id();
        let mut clicked = None;
        let row_h = 58.0;
        ui.spacing_mut().item_spacing.y = 0.0;
        if self.by_crew {
            let groups = group_by_crew(&rows, &data.crews);
            egui::ScrollArea::vertical()
                .id_salt("sessions_list_crews")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (crew, list) in &groups {
                        ui.add_space(6.0);
                        let head = if crew.is_empty() {
                            icons::label(icons::MINUS, "No crew")
                        } else {
                            icons::label(icons::USERS_THREE, crew)
                        };
                        ui.label(kit::caps(&format!("{head} · {}", list.len()), p.muted));
                        ui.add_space(4.0);
                        for r in list {
                            let id = row_id(r);
                            let on = selected.as_deref() == Some(id.as_str());
                            if list_row(ui, data, r, now, on, row_h).clicked() {
                                clicked = Some(id);
                            }
                        }
                    }
                });
            if let Some(id) = clicked {
                self.select(Some(id));
            }
            return;
        }
        egui::ScrollArea::vertical()
            .id_salt("sessions_list_scroll")
            .auto_shrink([false, false])
            .show_rows(ui, row_h, rows.len(), |ui, range| {
                for r in &rows[range] {
                    let id = row_id(r);
                    let on = selected.as_deref() == Some(id.as_str());
                    if list_row(ui, data, r, now, on, row_h).clicked() {
                        clicked = Some(id);
                    }
                }
            });
        if let Some(id) = clicked {
            self.select(Some(id));
        }
    }

    /// Reads further back on every host.
    fn more_ui(&mut self, ui: &mut egui::Ui) {
        if kit::ghost_button(ui, "Show more")
            .on_hover_text("Older sessions were not read yet")
            .clicked()
        {
            self.per_host.fetch_add(catalog::PAGE, Ordering::Relaxed);
            self.list.reload();
        }
    }

    /// Asks before deleting the row's session from its host.
    fn delete_button(&mut self, ui: &mut egui::Ui, model: &Model, data: &ListData, r: &Row) {
        let running = match (&r.session, &r.native) {
            (Some(s), _) if s.is_open() => true,
            (_, Some(n)) => n.live == "live",
            _ => false,
        };
        let blocked = data.no_delete.get(r.node_id()).cloned();
        // Without a record here there is nothing left to remove.
        let why = if running {
            Some("It is still running; stop it first".to_string())
        } else {
            blocked.clone().filter(|_| r.session.is_none())
        };
        let b = ui.add_enabled(
            why.is_none(),
            egui::Button::new(icons::label(icons::TRASH, "Delete…")),
        );
        if let Some(why) = &why {
            b.clone().on_disabled_hover_text(why);
        }
        if b.clicked() {
            let ask = session_delete::Ask {
                row: row_id(r),
                node_id: r.node_id().into(),
                node_name: node_name(data, r.node_id()),
                title: row_title(r),
                session_id: r.session.as_ref().map(|s| s.id.clone()).unwrap_or_default(),
                native_key: r.native.as_ref().map(|n| n.key.clone()).unwrap_or_default(),
                uncertain: r.native.as_ref().is_some_and(|n| n.live == "uncertain"),
                blocked,
            };
            self.delete = Some(session_delete::Dialog::open(model, ask));
        }
    }

    /// A native session nobody ran from here: what its host says of it and
    /// what can be done with it.
    fn native_ui(&mut self, ui: &mut egui::Ui, model: &Model, data: &ListData, id: &str) {
        let row = data.rows.iter().find(|r| {
            let n = r.native.as_ref();
            n.is_some_and(|n| native_row_id(n) == id)
        });
        let Some((row, n)) = row.and_then(|r| Some((r, r.native.as_ref()?))) else {
            // It was deleted, or its host no longer lists it.
            self.select(None);
            return;
        };
        if let Some(s) = &row.session {
            // It was continued from here: the record has the transcript.
            self.select(Some(s.id.clone()));
            return;
        }
        let p = palette(ui.ctx());
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(16, 12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (word, color) = native_sessions::live_label(&p, n);
                    kit::chip(ui, word, color);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(icons::X).on_hover_text("Close").clicked() {
                            self.select(None);
                        }
                        self.delete_button(ui, model, data, row);
                    });
                });
                ui.add_space(6.0);
                native_sessions::facts_ui(ui, n, &node_name(data, &n.node_id));
                let node = data.nodes.iter().find(|x| x.id == n.node_id);
                let revoked = node.is_some_and(|x| x.revoked_at.is_some());
                if !data.online.contains(&n.node_id) {
                    let at = fmt::ago(now_ms(), n.seen_at);
                    let what = if revoked { "was revoked" } else { "is offline" };
                    ui.label(RichText::new(format!("The host {what} · as of {at}")).color(p.muted));
                }
                if !n.refusal.is_empty() && !revoked {
                    ui.label(RichText::new(&n.refusal).color(p.muted));
                }
                if let Some(note) = data.originals.get(&n.key) {
                    ui.label(icons::label(icons::ROCKET, note));
                }
                ui.add_space(10.0);
                if let Some(node) = node.filter(|_| !revoked) {
                    ui.horizontal(|ui| self.native.actions_ui(ui, model, n, node));
                }
                if let Some(node) = node.filter(|x| crate::fleet::can_rejoin(x, &data.nodes)) {
                    let text = icons::label(icons::ARROW_CLOCKWISE, "Rejoin host");
                    if theme::primary_button(ui, &text)
                        .on_hover_text("Its sessions can be followed and continued once it joins")
                        .clicked()
                    {
                        model.notify(crate::model::Notice::Rejoin(node.id.clone()));
                    }
                }
            });
    }

    // ---- detail --------------------------------------------------------------

    fn detail_ui(&mut self, ui: &mut egui::Ui, model: &Model, data: &ListData, id: &str) {
        let detail = match self.detail.get() {
            Some(Ok(d)) if d.id == id => d,
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
                return;
            }
            _ => {
                ui.spinner();
                return;
            }
        };
        let Some(s) = detail.session.clone() else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(icons::label(icons::CLOCK, short(id)))
                    .on_hover_text("Waiting for the node to report");
            });
            if ui.button(icons::label(icons::X, "Close")).clicked() {
                self.select(None);
            }
            return;
        };
        let now = now_ms();
        let open = s.is_open();
        // With its native session, unless it is too old to be in the list.
        let row = Row {
            native: data
                .rows
                .iter()
                .find(|r| r.session.as_ref().is_some_and(|x| x.id == s.id))
                .and_then(|r| r.native.clone()),
            session: Some(s.clone()),
        };

        let p = palette(ui.ctx());
        egui::Panel::top("session_header")
            .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(16, 12)))
            .show(ui, |ui| {
                let (txt, color) = state_label(ui, &s, now);
                // The buttons need the whole line in a narrow panel.
                let tight = ui.available_width() < 400.0;
                if tight {
                    kit::chip(ui, &txt, color);
                }
                ui.horizontal(|ui| {
                    if !tight {
                        kit::chip(ui, &txt, color);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(icons::X).on_hover_text("Close").clicked() {
                            self.select(None);
                        }
                        if ui.button(icons::COPY).on_hover_text("Copy id").clicked() {
                            ui.ctx().copy_text(s.id.clone());
                        }
                        if !open {
                            self.delete_button(ui, model, data, &row);
                        }
                        if open {
                            if self.confirm_stop {
                                if kit::danger_button(ui, &icons::label(icons::STOP, "Confirm"))
                                    .on_hover_text("Really stop the session")
                                    .clicked()
                                {
                                    self.command(model, &s.id, "stop");
                                    self.confirm_stop = false;
                                }
                                if kit::ghost_button(ui, &icons::label(icons::X, "Cancel"))
                                    .clicked()
                                {
                                    self.confirm_stop = false;
                                }
                            } else if kit::danger_button(ui, &icons::label(icons::STOP, "Stop"))
                                .on_hover_text("Ask the session to end")
                                .clicked()
                            {
                                self.confirm_stop = true;
                            }
                            if kit::ghost_button(ui, &icons::label(icons::HAND_PALM, "Interrupt"))
                                .on_hover_text("Interrupt the current turn")
                                .clicked()
                            {
                                self.command(model, &s.id, "interrupt");
                            }
                        }
                    });
                });
                ui.add_space(6.0);
                let title = title_of(&s);
                ui.add(egui::Label::new(RichText::new(&title).size(18.0).strong()).truncate())
                    .on_hover_text(&title);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let node = node_name(data, &s.node_id);
                    let usage = usage(&s);
                    let entries = s.entry_count.to_string();
                    let git = detail
                        .extras
                        .as_ref()
                        .and_then(|x| x.git.as_ref())
                        .map(|g| {
                            let mut t: String = g.commit.chars().take(8).collect();
                            if g.dirty {
                                t.push_str(" *");
                            }
                            if g.ahead > 0 || g.behind > 0 {
                                t.push_str(&format!(" +{} -{}", g.ahead, g.behind));
                            }
                            t
                        })
                        .unwrap_or_default();
                    for (icon, hover, v) in [
                        (icons::HARD_DRIVES, "Node", &node),
                        (icons::FOLDER, "Directory", &s.cwd),
                        (icons::GIT_BRANCH, "Repository", &s.repo),
                        (icons::GIT_COMMIT, "Branch", &s.branch),
                        (icons::PLUGS_CONNECTED, "Provider", &s.provider),
                        (icons::CPU, "Model", &s.model),
                        (icons::SLIDERS, "Mode", &s.mode),
                        (icons::GAUGE, "Effort", &detail.effort),
                        (icons::FLAG, "Outcome", &detail.outcome),
                        (icons::ROBOT, "Agent", &s.agent),
                        (icons::TAG, "Kind", &s.kind),
                        (icons::GIT_COMMIT, "Commit", &git),
                        (
                            icons::GIT_FORK,
                            "The original is still in its harness unless you deleted it",
                            &detail.migrated,
                        ),
                        (icons::TREE_STRUCTURE, "Asked by node", &detail.origin),
                        (icons::TAG, "Label", &detail.label),
                        (
                            icons::SEAL_CHECK,
                            "Delivery · agent · verified",
                            &detail.axes,
                        ),
                        (icons::COINS, "Usage", &usage),
                        (icons::LIST, "Entries", &entries),
                    ] {
                        if !v.is_empty() {
                            ui.label(
                                RichText::new(icons::label(icon, v))
                                    .monospace()
                                    .size(12.0)
                                    .color(p.muted),
                            )
                            .on_hover_text(hover);
                        }
                    }
                    if let Some(e) = s.ended_at {
                        let r = ui.label(
                            RichText::new(icons::label(icons::STOP, &fmt::when(e)))
                                .monospace()
                                .size(12.0)
                                .color(p.muted),
                        );
                        if s.end_reason.is_empty() {
                            r.on_hover_text("Ended");
                        } else {
                            r.on_hover_text(format!("Ended: {}", s.end_reason));
                        }
                        // A harness session's end facts (OP-2).
                        if let Some(end) = detail
                            .extras
                            .as_ref()
                            .and_then(|x| x.harness.as_ref())
                            .and_then(|h| h.end.as_ref())
                        {
                            let (icon, text, hover) = if end.termination_verified {
                                (icons::SEAL_CHECK, "Stopped", "Termination verified")
                            } else {
                                (icons::SEAL_WARNING, "Unverified", "Termination unverified")
                            };
                            let mut chips = vec![(icon, text.to_string(), hover, p.muted)];
                            if end.empty_result {
                                chips.push((
                                    icons::WARNING,
                                    "Empty".into(),
                                    "No reply and no change in the work tree",
                                    p.amber,
                                ));
                            }
                            if end.adapter_error {
                                chips.push((
                                    icons::WARNING_CIRCLE,
                                    "Adapter".into(),
                                    "No final assistant turn after the last prompt",
                                    p.red,
                                ));
                            }
                            if end.wall_ms > 0 {
                                chips.push((
                                    icons::TIMER,
                                    format!("{}s", end.wall_ms / 1000),
                                    "Startup, wall time",
                                    p.muted,
                                ));
                            }
                            for (icon, text, hover, color) in chips {
                                let hover = if icon == icons::TIMER {
                                    format!(
                                        "Startup {} ms · wall {} ms",
                                        end.startup_ms, end.wall_ms
                                    )
                                } else {
                                    hover.to_string()
                                };
                                ui.label(
                                    RichText::new(icons::label(icon, &text))
                                        .monospace()
                                        .size(12.0)
                                        .color(color),
                                )
                                .on_hover_text(hover);
                            }
                        }
                    }
                });
                if !s.card_id.is_empty() || !s.run_id.is_empty() {
                    ui.horizontal(|ui| {
                        if !s.card_id.is_empty()
                            && ui
                                .link(icons::label(icons::KANBAN, short(&s.card_id)))
                                .on_hover_text("Card")
                                .clicked()
                        {
                            model.go(crate::Screen::Board, Some(s.card_id.clone()));
                        }
                        if !s.run_id.is_empty()
                            && ui
                                .link(icons::label(icons::PLAY_CIRCLE, short(&s.run_id)))
                                .on_hover_text("Run")
                                .clicked()
                        {
                            model.go(crate::Screen::Runs, Some(s.run_id.clone()));
                        }
                    });
                }
                if open {
                    self.git_strip_ui(ui, model, data, &s, detail.extras.as_ref());
                }
                let note = row.native.as_ref().and_then(|n| data.originals.get(&n.key));
                if let Some(note) = note {
                    ui.label(icons::label(icons::ROCKET, note));
                }
                if !detail.context.is_empty() {
                    let label = icons::label(icons::TREE_STRUCTURE, "Factory");
                    if kit::toggle_chip(ui, &label, self.show_context).clicked() {
                        self.show_context = !self.show_context;
                    }
                    if self.show_context {
                        context_ui(ui, model, &detail.context);
                    }
                }
                if !detail.facts.is_empty() {
                    let label = icons::label(icons::FINGERPRINT, "Facts");
                    if kit::toggle_chip(ui, &label, self.show_facts).clicked() {
                        self.show_facts = !self.show_facts;
                    }
                    if self.show_facts {
                        facts_ui(ui, model, data, &fact_view(&detail.facts));
                    }
                }
                ui.add_space(4.0);
            });

        // A tall question or a small window still leaves some transcript.
        let room = (ui.available_height() - 110.0).max(120.0);
        egui::Panel::bottom("session_composer")
            .frame(egui::Frame::new().inner_margin(egui::Margin {
                left: 16,
                right: 4,
                top: 12,
                bottom: 12,
            }))
            .resizable(false)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("session_foot")
                    .max_height(room)
                    .min_scrolled_height(room)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        // The scrollbar keeps clear of the fields.
                        ui.set_max_width(ui.available_width() - 12.0);
                        self.inbox_ui(ui, &detail.inbox);
                        let accepts = detail.extras.as_ref().and_then(|x| x.accepts.clone());
                        match detail.extras.as_ref().and_then(|x| x.pending_ask.clone()) {
                            Some(ask) if open && !ask.kind.is_empty() => {
                                self.ask_ui(ui, model, &s, &ask, accepts.as_ref());
                                ui.add_space(10.0);
                            }
                            _ if open && !s.pending_question_id.is_empty() => {
                                self.answer_ui(ui, model, &s);
                                ui.add_space(10.0);
                            }
                            _ => {}
                        }
                        let is_harness = kls_core::harness::session_harness(&s).is_some();
                        let locked =
                            open && self.handoff_ui(ui, model, &s, detail.handoff.as_ref());
                        if detail.read_only {
                            ui.label(
                                RichText::new(icons::label(
                                    icons::EYE,
                                    "Following a native session · read-only",
                                ))
                                .color(p.muted),
                            )
                            .on_hover_text(
                                "It runs in its own harness on the host; this view only mirrors it",
                            );
                        } else if open
                            && !locked
                            && is_harness
                            && accepts.as_ref().is_some_and(|a| a.controls)
                        {
                            let allow = match no_terminal(&detail) {
                                true => Vec::new(),
                                false => super::harness_screen::allowed_keys(&data.nodes, &s),
                            };
                            super::harness_screen::keys_ui(ui, model, &s.id, &allow);
                            ui.add_space(6.0);
                        } else if open && !locked && accepts.as_ref().is_some_and(|a| a.controls) {
                            self.controls_ui(ui, model, &s.id, accepts.as_ref().unwrap());
                            let cps = detail
                                .extras
                                .as_ref()
                                .map(|x| x.checkpoints.clone())
                                .unwrap_or_default();
                            self.actions_ui(
                                ui,
                                model,
                                &s.id,
                                accepts.as_ref().unwrap(),
                                &cps,
                                &detail.entries,
                            );
                            ui.add_space(6.0);
                        }
                        if open {
                            if !detail.read_only && !locked {
                                let node = node_name(data, &s.node_id);
                                let files = !without_belai(data, &s);
                                self.composer_ui(ui, model, &s.id, &node, accepts.as_ref(), files);
                            }
                        } else {
                            field::bar(ui, |ui| {
                                ui.label(
                                    RichText::new(icons::label(icons::STOP, "Ended"))
                                        .color(p.muted),
                                );
                                let node = data.nodes.iter().find(|n| n.id == s.node_id);
                                if let (Some(n), Some(node)) = (&row.native, node) {
                                    self.native.actions_ui(ui, model, n, node);
                                } else {
                                    super::harness_screen::resume_ui(
                                        ui,
                                        model,
                                        &data.nodes,
                                        &s,
                                        detail.extras.as_ref().and_then(|x| x.harness.as_ref()),
                                    );
                                }
                                self.resume_ui(ui, model, &detail, &s);
                            });
                        }
                    });
            });

        if let Some(idx) = self.picked {
            match detail.entries.iter().find(|e| e.idx == idx) {
                Some(e) => {
                    let e = e.clone();
                    egui::Panel::bottom("session_entry")
                        .frame(
                            egui::Frame::new()
                                .fill(p.bg)
                                .inner_margin(egui::Margin::symmetric(16, 10)),
                        )
                        .resizable(true)
                        .default_size(180.0)
                        .show(ui, |ui| self.entry_ui(ui, &e));
                }
                None => self.picked = None,
            }
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(16, 8)))
            .show(ui, |ui| {
                let harness = kls_core::harness::session_harness(&s).map(str::to_string);
                // A followed native session has no screen of its own here.
                let bare = without_belai(data, &s);
                let screen = harness.is_some() && !detail.read_only && !no_terminal(&detail);
                ui.horizontal(|ui| {
                    for (tab, icon, word) in [
                        (DetailTab::Transcript, icons::LIST, "Transcript"),
                        (DetailTab::Screen, icons::TERMINAL_WINDOW, "Screen"),
                        (DetailTab::A2a, icons::CHAT_CIRCLE_DOTS, "A2A"),
                    ] {
                        if (tab == DetailTab::Screen && !screen) || (tab == DetailTab::A2a && bare)
                        {
                            continue;
                        }
                        if kit::pill(ui, &icons::label(icon, word), self.tab == tab).clicked() {
                            self.tab = tab;
                        }
                    }
                    if let Some(h) = &harness {
                        ui.add_space(8.0);
                        harness_rules_chip(ui, h);
                    }
                });
                ui.add_space(4.0);
                match self.tab {
                    DetailTab::Screen if screen => {
                        let locked = detail.handoff.as_ref().is_some_and(|h| h.locked());
                        self.screen_tab(ui, model, data, &s, locked)
                    }
                    DetailTab::A2a if !bare => {
                        let agent = format!("{}:{}", s.node_id, s.id);
                        if self.a2a.as_ref().is_none_or(|p| p.agent_id() != agent) {
                            self.a2a = Some(super::harness_a2a::A2aPanel::new(model, &agent));
                        }
                        if let Some(p) = self.a2a.as_mut() {
                            p.ui(ui, model);
                        }
                    }
                    _ => self.transcript_ui(ui, &detail),
                }
            });
    }

    /// A harness session's live terminal (output only) and its allowed keys.
    fn screen_tab(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        data: &ListData,
        s: &Session,
        locked: bool,
    ) {
        if self
            .screen_view
            .as_ref()
            .is_none_or(|(id, _, _)| id != &s.id)
        {
            self.screen_view = model.hub.screen(&model.rt, &s.id).map(|a| {
                let (cols, rows) = a.size.unwrap_or((120, 40));
                let mut v = super::harness_screen::ScreenView::default();
                v.open(rows as u16, cols as u16, &a.replay, a.offset);
                (s.id.clone(), v, a)
            });
        }
        let Some((_, view, att)) = self.screen_view.as_mut() else {
            ui.weak(icons::label(icons::TERMINAL_WINDOW, "No screen"));
            return;
        };
        while let Ok(b) = att.rx.try_recv() {
            let at = view.offset;
            view.feed(&b, at);
        }
        view.ui(ui);
        let allow = data
            .nodes
            .iter()
            .find(|n| n.id == s.node_id)
            .and_then(|n| {
                let h = kls_core::harness::session_harness(s)?;
                n.host
                    .harnesses
                    .iter()
                    .find(|x| x.id == h)
                    .map(|x| x.allow_keys.clone())
            })
            .unwrap_or_default();
        if s.is_open() && !locked {
            super::harness_screen::keys_ui(ui, model, &s.id, &allow);
        }
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
    }

    /// The hand-off banner: what Keleustes is applying before the session
    /// is the person's, and what became of it. True while their input
    /// waits. A hand-off seen applying that turns ready says so once.
    fn handoff_ui(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        s: &Session,
        h: Option<&kls_core::sessions::handoff::View>,
    ) -> bool {
        let Some(h) = h else {
            return false;
        };
        let p = palette(ui.ctx());
        let locked = h.locked();
        if locked {
            self.handoff_wait = s.id.clone();
        } else if self.handoff_wait == s.id {
            self.handoff_wait.clear();
            model.notify(Notice::Info(format!("Ready for you: {}", s.title)));
        }
        let missed: Vec<_> = h.notes.iter().filter(|n| n.outcome != "applied").collect();
        if !locked && missed.is_empty() {
            return false;
        }
        let edge = if locked { p.cyan } else { p.amber };
        kit::card(ui)
            .stroke(egui::Stroke::new(1.0, edge))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let head = match h.state.as_str() {
                    kls_core::sessions::handoff::STARTING => {
                        "Starting · your input waits until set-up is done".to_string()
                    }
                    kls_core::sessions::handoff::APPLYING => format!(
                        "Applying step {} of {} · {}",
                        (h.done + 1).min(h.total),
                        h.total,
                        h.current
                    ),
                    _ => format!(
                        "Ready for you · {} of {} steps not applied",
                        missed.len(),
                        h.total
                    ),
                };
                let icon = if locked {
                    icons::HOURGLASS
                } else {
                    icons::CHECK_CIRCLE
                };
                ui.label(
                    RichText::new(icons::label(icon, &head))
                        .color(edge)
                        .strong(),
                );
                if locked {
                    kit::meter(ui, h.done as f32 / h.total.max(1) as f32, edge);
                }
                for n in &missed {
                    ui.label(
                        RichText::new(format!("{} · {}: {}", n.label, n.outcome, n.detail))
                            .color(p.muted)
                            .small(),
                    );
                }
            });
        ui.add_space(8.0);
        if locked {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(500));
        }
        locked
    }

    fn command(&self, model: &Model, session_id: &str, name: &'static str) {
        let id = session_id.to_string();
        model.act(move |m| async move {
            m.core().queue_command(&id, name, &[]).await?;
            Ok(Some(Notice::Info(format!("Sent {name} to the session"))))
        });
    }

    fn inbox_ui(&self, ui: &mut egui::Ui, inbox: &[InboxItem]) {
        let open: Vec<&InboxItem> = inbox
            .iter()
            .filter(|i| i.status != "done")
            .rev()
            .take(5)
            .collect();
        for i in open.into_iter().rev() {
            let what = match InboxBody::of(i) {
                Ok(InboxBody::Prompt { text, attachments }) if !attachments.is_empty() => {
                    icons::label(
                        icons::PAPER_PLANE_TILT,
                        &format!("{} · {} attached", one_line(&text, 70), attachments.len()),
                    )
                }
                Ok(InboxBody::Prompt { text, .. }) => {
                    icons::label(icons::PAPER_PLANE_TILT, &one_line(&text, 80))
                }
                Ok(InboxBody::Answer { text, .. }) => {
                    icons::label(icons::CHAT_CIRCLE_DOTS, &one_line(&text, 80))
                }
                Ok(InboxBody::Command { name, args }) => {
                    format!("/{name} {}", args.join(" ")).trim().to_string()
                }
                Err(_) => i.kind.clone(),
            };
            let p = palette(ui.ctx());
            let (icon, status) = match i.status.as_str() {
                "pending" => (icons::CLOCK, "queued"),
                "delivered" => (icons::CHECK, "delivered"),
                "refused" | "failed" => (icons::X, i.status.as_str()),
                s => (icons::CIRCLE, s),
            };
            let color = match status {
                "delivered" => p.green,
                s => kit::status_color(&p, s),
            };
            ui.horizontal(|ui| {
                kit::chip(ui, &icons::label(icon, status), color);
                let r = ui.label(RichText::new(what).size(13.0));
                if !i.detail.is_empty() {
                    r.on_hover_text(&i.detail);
                }
            });
        }
    }

    /// Session controls the host listed (`--web-controls`), with arguments.
    fn controls_ui(&mut self, ui: &mut egui::Ui, model: &Model, session_id: &str, a: &Accepts) {
        let names: Vec<&String> = a
            .controls_allowed
            .iter()
            .filter(|c| !matches!(c.as_str(), "stop" | "interrupt"))
            .filter(|c| a.shell || c.as_str() != "shell")
            .filter(|c| !kls_core::sessions::actions::is_action(c))
            .collect();
        if names.is_empty() {
            return;
        }
        let all: Vec<(Option<String>, &str)> = names
            .iter()
            .map(|n| (Some(n.to_string()), n.as_str()))
            .collect();
        field::bar(ui, |ui| {
            let gone = self.control.clone().unwrap_or_default();
            field::in_bar(ui, 170.0, |ui| {
                Field::bare("Session control")
                    .fallback(gone)
                    .select(ui, &mut self.control, &all)
            });
            if self.control.is_some() {
                let w = (ui.available_width() - 100.0).max(120.0);
                field::in_bar(ui, w, |ui| {
                    Field::bare("Arguments").text(ui, &mut self.control_args)
                });
                let send = icons::label(icons::PAPER_PLANE_TILT, "Send");
                if plain_button(ui, &send, true).clicked() {
                    let name = self.control.take().unwrap_or_default();
                    let args: Vec<String> = self
                        .control_args
                        .split_whitespace()
                        .map(String::from)
                        .collect();
                    self.control_args.clear();
                    let sid = session_id.to_string();
                    model.act(move |m| async move {
                        m.core().queue_command(&sid, &name, &args).await?;
                        Ok(Some(Notice::Info(format!("Sent {name}"))))
                    });
                }
            }
        });
    }

    /// The console session actions the session lists (#45): one button
    /// each; text actions open a field, rewind a checkpoint picker. Core
    /// checks the kill switch, the list and the arguments, and audits.
    fn actions_ui(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        session_id: &str,
        a: &Accepts,
        checkpoints: &[kls_core::belai::Checkpoint],
        entries: &[Entry],
    ) {
        let listed: Vec<&str> = action_buttons()
            .iter()
            .map(|(n, _, _)| *n)
            .filter(|n| {
                a.controls_allowed
                    .iter()
                    .any(|c| c.trim_start_matches('/') == *n)
            })
            .collect();
        if listed.is_empty() {
            return;
        }
        let send = |name: String, args: Vec<String>| {
            let sid = session_id.to_string();
            model.act(move |m| async move {
                m.core().queue_action(&sid, &name, &args, "owner").await?;
                Ok(Some(Notice::Info(format!("Sent /{name}"))))
            });
        };
        ui.horizontal_wrapped(|ui| {
            for (name, icon, word) in action_buttons() {
                if !listed.contains(&name) {
                    continue;
                }
                match name {
                    "undo" => {
                        if kit::ghost_button(ui, &icons::label(icon, word)).clicked() {
                            send(name.into(), Vec::new());
                        }
                    }
                    "rewind" => {
                        ui.add_enabled_ui(!checkpoints.is_empty(), |ui| {
                            ui.menu_button(icons::label(icon, word), |ui| {
                                for c in checkpoints {
                                    let label = format!(
                                        "{} · {} · {} files",
                                        time_of(c.at_ms),
                                        one_line(&c.label, 60),
                                        c.files
                                    );
                                    if ui.button(label).clicked() {
                                        send(name.into(), vec![c.id.clone()]);
                                        // The rewound prompt goes back for
                                        // editing, as in belai's TUI.
                                        if self.composer.trim().is_empty()
                                            && let Some(p) =
                                                kls_core::sessions::actions::rewind_prompt(
                                                    entries, c,
                                                )
                                        {
                                            self.composer = p;
                                        }
                                        ui.close();
                                    }
                                }
                            })
                            .response
                            .on_disabled_hover_text("No checkpoints");
                        });
                    }
                    _ => {
                        let on = self.action.as_deref() == Some(name);
                        if kit::pill(ui, &icons::label(icon, word), on).clicked() {
                            self.action = if on { None } else { Some(name.into()) };
                            self.action_text.clear();
                        }
                    }
                }
            }
        });
        let Some(name) = self.action.clone() else {
            return;
        };
        field::bar(ui, |ui| {
            let hint = match name.as_str() {
                "compact" => "Focus (optional)",
                "relay" => "Direction (optional)",
                "commit" => "Message (optional)",
                "btw" => "Question",
                _ => "Title",
            };
            let w = (ui.available_width() - 100.0).max(120.0);
            field::in_bar(ui, w, |ui| {
                Field::bare(hint).text(ui, &mut self.action_text)
            });
            let needs_text = matches!(name.as_str(), "btw" | "rename");
            let ready = !needs_text || !self.action_text.trim().is_empty();
            let label = icons::label(icons::PAPER_PLANE_TILT, "Send");
            if plain_button(ui, &label, ready).clicked() {
                let text = self.action_text.trim().to_string();
                let args = if text.is_empty() {
                    Vec::new()
                } else {
                    vec![text]
                };
                send(name.clone(), args);
                self.action = None;
                self.action_text.clear();
            }
        });
    }

    /// Resume or fork an ended belai session, and run its approved plan
    /// (#46, #52). Fork continues from the entry picked in the transcript.
    fn resume_ui(&mut self, ui: &mut egui::Ui, model: &Model, d: &Detail, s: &Session) {
        if kls_core::harness::session_harness(s).is_some() {
            return;
        }
        let fork_entry = self
            .picked
            .and_then(|idx| d.entries.iter().find(|e| e.idx == idx))
            .and_then(entry_belai_id);
        field::in_bar(ui, 220.0, |ui| {
            Field::bare(kls_core::sessions::resume::DEFAULT_PROMPT)
                .text(ui, &mut self.resume_prompt)
        });
        let go = |fork: String, prompt: String| {
            let sid = s.id.clone();
            model.act(move |m| async move {
                let id = kls_core::sessions::resume::resume(
                    m.core(),
                    kls_core::sessions::resume::Resume {
                        session_id: sid,
                        fork_entry: fork,
                        prompt,
                        ..Default::default()
                    },
                    &resume_origin(),
                )
                .await?;
                Ok(Some(Notice::Info(format!("Sent dispatch {}", short(&id)))))
            });
        };
        if theme::primary_button(ui, &icons::label(icons::PLAY, "Resume")).clicked() {
            go(String::new(), self.resume_prompt.trim().into());
            self.resume_prompt.clear();
        }
        let fork = ui
            .add_enabled(
                fork_entry.is_some(),
                egui::Button::new(icons::label(icons::GIT_FORK, "Fork")),
            )
            .on_disabled_hover_text("Pick an entry");
        if fork.clicked()
            && let Some(e) = fork_entry
        {
            go(e, self.resume_prompt.trim().into());
            self.resume_prompt.clear();
        }
        let plan = d
            .extras
            .as_ref()
            .map(|x| x.plan_sha256.clone())
            .unwrap_or_default();
        if !plan.is_empty() {
            if let Some(e) = d.entries.iter().rev().find(|e| is_plan_file(e))
                && kit::ghost_button(ui, &icons::label(icons::FILE_TEXT, "Plan")).clicked()
            {
                self.picked = Some(e.idx);
            }
            if theme::primary_button(ui, &icons::label(icons::ROCKET, "Execute plan"))
                .on_hover_text(format!("plan {}", short(&plan)))
                .clicked()
            {
                let sid = s.id.clone();
                model.act(move |m| async move {
                    let id =
                        kls_core::sessions::resume::execute_plan(m.core(), &sid, &resume_origin())
                            .await?;
                    Ok(Some(Notice::Info(format!("Sent dispatch {}", short(&id)))))
                });
            }
        }
    }

    /// Branch switch, sync toggle and teleport, when the session lists them
    /// (teleport: any other online node). Core checks the kill switch and
    /// audits each.
    fn git_strip_ui(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        data: &ListData,
        s: &Session,
        extras: Option<&SessionExtras>,
    ) {
        use kls_core::sessions::GitAction;
        let listed = |name: &str| {
            extras.and_then(|x| x.accepts.as_ref()).is_some_and(|a| {
                a.controls_allowed
                    .iter()
                    .chain(&a.commands)
                    .any(|c| c.trim_start_matches('/') == name)
            })
        };
        let peers: Vec<&Node> = data
            .nodes
            .iter()
            .filter(|n| n.id != s.node_id && data.online.contains(&n.id) && n.revoked_at.is_none())
            .collect();
        let (branch, sync) = (listed("branch"), listed("sync"));
        if !branch && !sync && peers.is_empty() {
            return;
        }
        let act = |a: GitAction| {
            let sid = s.id.clone();
            model.act(move |m| async move {
                m.core().session_git(&sid, a, "owner").await?;
                Ok(Some(Notice::Info("Sent".into())))
            });
        };
        field::bar(ui, |ui| {
            if branch {
                field::in_bar(ui, 170.0, |ui| {
                    Field::bare("Branch")
                        .mono()
                        .icon(icons::GIT_BRANCH)
                        .text(ui, &mut self.git_branch)
                });
                if kit::ghost_button(ui, &icons::label(icons::ARROWS_CLOCKWISE, "Switch")).clicked()
                    && !self.git_branch.trim().is_empty()
                {
                    act(GitAction::Branch(std::mem::take(&mut self.git_branch)));
                }
            }
            if sync {
                if kit::ghost_button(ui, &icons::label(icons::UPLOAD_SIMPLE, "Sync on")).clicked() {
                    act(GitAction::Sync(true));
                }
                if kit::ghost_button(ui, &icons::label(icons::PAUSE, "Sync off")).clicked() {
                    act(GitAction::Sync(false));
                }
            }
            if !peers.is_empty() {
                let all: Vec<(String, &str)> = peers
                    .iter()
                    .map(|n| (n.id.clone(), n.name.as_str()))
                    .collect();
                field::in_bar(ui, 170.0, |ui| {
                    Field::bare("Another node").select(ui, &mut self.teleport_to, &all)
                });
                if ui
                    .add_enabled(
                        peers.iter().any(|n| n.id == self.teleport_to),
                        egui::Button::new(icons::label(icons::ROCKET, "Teleport")),
                    )
                    .clicked()
                {
                    act(GitAction::Teleport(self.teleport_to.clone()));
                }
            }
        });
    }

    fn entry_ui(&mut self, ui: &mut egui::Ui, e: &Entry) {
        let p = palette(ui.ctx());
        ui.horizontal(|ui| {
            ui.label(kit::caps(
                &format!("#{} {}", e.idx, role_title(e)),
                role_color(ui, &e.role),
            ));
            if e.at > 0 {
                ui.label(
                    RichText::new(fmt::when(e.at))
                        .monospace()
                        .size(11.0)
                        .color(p.muted),
                );
            }
            if let Some(chip) = origin_chip(e) {
                let r = kit::chip(ui, &chip, p.gold);
                if let Some(h) = source_hover(e) {
                    r.on_hover_text(h);
                }
            } else if let Some(h) = source_hover(e) {
                ui.label(kit::mono(icons::INFO, 12.0, p.muted))
                    .on_hover_text(h);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(icons::X).on_hover_text("Close").clicked() {
                    self.picked = None;
                }
                if ui.button(icons::COPY).on_hover_text("Copy").clicked() {
                    ui.ctx().copy_text(e.text.clone());
                }
            });
        });
        egui::ScrollArea::vertical()
            .id_salt("session_entry_scroll")
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.add(egui::Label::new(egui::RichText::new(&e.text).monospace()).wrap());
                if !e.meta_json.is_empty() {
                    ui.separator();
                    ui.weak(&e.meta_json);
                }
            });
    }

    fn transcript_ui(&mut self, ui: &mut egui::Ui, d: &Detail) {
        if d.entries.is_empty() {
            ui.weak(icons::label(icons::CHAT_TEXT, "No transcript"));
            return;
        }
        let key = (d.id.clone(), d.entries.len(), self.expand_gen);
        if key != self.lines_key {
            self.lines = build_lines(&d.entries, &self.expanded);
            self.rewound = kls_core::sessions::actions::rewound(&d.entries);
            self.lines_key = key;
        }
        // Fixed-height rows: the role in a mono column on the left, the text
        // beside it, a dashed rule between entries.
        let row_h = 22.0;
        let p = palette(ui.ctx());
        let mut toggle = None;
        let mut pick = None;
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical()
            .id_salt(("session_transcript", d.id.as_str()))
            .auto_shrink(false)
            .stick_to_bottom(true)
            .show_rows(ui, row_h, self.lines.len(), |ui, range| {
                let first = range.start;
                for (k, line) in self.lines[range].iter().enumerate() {
                    let e = &d.entries[line.entry];
                    // A rewound entry stays in the transcript, muted and
                    // chipped, as belai keeps it in the file.
                    let gone = self.rewound.contains(&e.idx);
                    let color = if gone {
                        p.muted
                    } else {
                        role_color(ui, &e.role)
                    };
                    let (rect, resp) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), row_h),
                        Sense::click(),
                    );
                    let painter = ui.painter_at(rect);
                    if resp.hovered() {
                        painter.rect_filled(rect, 0.0, p.panel2.gamma_multiply(0.5));
                    }
                    let text_x = rect.left() + ROLE_W;
                    let text_w = (rect.right() - text_x - 4.0).max(10.0);
                    let mid = rect.center().y;
                    match line.kind {
                        LineKind::Header => {
                            if first + k > 0 {
                                painter.add(egui::Shape::dashed_line(
                                    &[rect.left_top(), rect.right_top()],
                                    Stroke::new(1.0, p.line),
                                    4.0,
                                    3.0,
                                ));
                            }
                            let collapsible = is_tool(&e.role);
                            let open = self.expanded.contains(&e.idx);
                            text_fit(
                                &painter,
                                Pos2::new(rect.left(), mid),
                                Align2::LEFT_CENTER,
                                &role_label(e).to_uppercase(),
                                FontId::monospace(11.0),
                                color,
                                ROLE_W - 8.0,
                            );
                            let time_w = if e.at > 0 {
                                text_fit(
                                    &painter,
                                    Pos2::new(rect.right() - 4.0, mid),
                                    Align2::RIGHT_CENTER,
                                    &time_of(e.at),
                                    FontId::monospace(11.0),
                                    p.muted,
                                    120.0,
                                )
                                .width()
                                    + 12.0
                            } else {
                                0.0
                            };
                            let chip = if gone {
                                Some(icons::label(icons::ARROW_COUNTER_CLOCKWISE, "rewound"))
                            } else {
                                origin_chip(e)
                            };
                            let time_w = match chip {
                                Some(chip) => {
                                    text_fit(
                                        &painter,
                                        Pos2::new(rect.right() - 4.0 - time_w, mid),
                                        Align2::RIGHT_CENTER,
                                        &chip,
                                        FontId::monospace(11.0),
                                        p.gold,
                                        140.0,
                                    )
                                    .width()
                                        + time_w
                                        + 12.0
                                }
                                None => time_w,
                            };
                            if collapsible {
                                let mut text = String::from(if open {
                                    icons::CARET_DOWN
                                } else {
                                    icons::CARET_RIGHT
                                });
                                if !open {
                                    text.push(' ');
                                    text.push_str(&one_line(&e.text, 160));
                                }
                                text_fit(
                                    &painter,
                                    Pos2::new(text_x, mid),
                                    Align2::LEFT_CENTER,
                                    &text,
                                    FontId::monospace(12.5),
                                    if gone { p.muted } else { p.text },
                                    text_w - time_w,
                                );
                            }
                            let resp = match source_hover(e) {
                                Some(h) => resp.on_hover_text(h),
                                None => resp,
                            };
                            if resp.clicked() {
                                if collapsible {
                                    toggle = Some(e.idx);
                                }
                                pick = Some(e.idx);
                            }
                        }
                        LineKind::Body(n) => {
                            let text = e.text.lines().nth(n).unwrap_or("");
                            let (font, c) = match e.role.as_str() {
                                "tool" => (FontId::monospace(12.5), p.text),
                                "tool_result" => (FontId::monospace(12.5), p.muted),
                                _ => (FontId::proportional(14.0), p.text),
                            };
                            let c = if gone { p.muted } else { c };
                            text_fit(
                                &painter,
                                Pos2::new(text_x, mid),
                                Align2::LEFT_CENTER,
                                text,
                                font,
                                c,
                                text_w,
                            );
                            if resp.clicked() {
                                pick = Some(e.idx);
                            }
                        }
                        LineKind::More(n) => {
                            text_fit(
                                &painter,
                                Pos2::new(text_x, mid),
                                Align2::LEFT_CENTER,
                                &format!("{}  {n} more", icons::DOTS_THREE),
                                FontId::proportional(13.0),
                                p.muted,
                                text_w,
                            );
                            if resp.clicked() {
                                pick = Some(e.idx);
                            }
                        }
                    }
                }
            });
        if let Some(idx) = toggle {
            if !self.expanded.remove(&idx) {
                self.expanded.insert(idx);
            }
            self.expand_gen += 1;
        }
        if pick.is_some() {
            self.picked = pick;
        }
    }
}

/// The dispatch the router sent for a route item (its origin names it).
fn dispatch_of_route<'a>(ds: &'a [Dispatch], item: &str) -> Option<&'a Dispatch> {
    ds.iter().find(|d| {
        serde_json::from_str::<DispatchSpec>(&d.spec_json)
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s.origin_json).ok())
            .is_some_and(|o| o["routeItem"] == item)
    })
}

/// The agent a session runs: a third-party harness id, or belai (K2).
fn agent_of(s: &Session) -> &str {
    kls_core::harness::session_harness(s).unwrap_or("belai")
}

fn agent_of_row(r: &Row) -> &str {
    match (&r.session, &r.native) {
        (Some(s), _) => agent_of(s),
        (_, Some(n)) => &n.harness,
        _ => "",
    }
}

/// Marks the selection of a native session nobody ran from here.
const NATIVE: &str = "native:";

fn native_row_id(n: &NativeSession) -> String {
    format!("{NATIVE}{}:{}", n.node_id, n.key)
}

/// What selects the row: the session's id, or the native session's host and key.
fn row_id(r: &Row) -> String {
    match (&r.session, &r.native) {
        (Some(s), _) => s.id.clone(),
        (_, Some(n)) => native_row_id(n),
        _ => String::new(),
    }
}

fn row_title(r: &Row) -> String {
    match (&r.session, &r.native) {
        // The harness's own title says more than "session 0b7e1234".
        (Some(s), Some(n)) if s.title.is_empty() && !n.title.is_empty() => n.title.clone(),
        (Some(s), _) => title_of(s),
        (_, Some(n)) => native_sessions::title_text(n),
        _ => String::new(),
    }
}

/// Whether a session runs now, as far as its host last said.
fn is_live(r: &Row, now: i64) -> bool {
    match (&r.session, &r.native) {
        (Some(s), _) if s.is_open() => now - s.seen_at < LIVE_WINDOW_MS,
        (_, Some(n)) => n.live == "live",
        _ => false,
    }
}

/// Whether the row has the (lower case) text anywhere the filter looks.
fn mentions(r: &Row, needle: &str) -> bool {
    let s = r
        .session
        .iter()
        .flat_map(|s| [&s.title, &s.cwd, &s.repo, &s.model, &s.agent, &s.id]);
    let n = r
        .native
        .iter()
        .flat_map(|n| [&n.title, &n.cwd, &n.harness, &n.native_id]);
    needle.is_empty() || s.chain(n).any(|f| f.to_lowercase().contains(needle))
}

/// Scans `node` (every host when empty) and says what each answered.
fn scan(model: &Model, node: String) {
    model.notify(Notice::Info("Scanning for sessions…".into()));
    model.act(move |m| async move {
        let by = kls_core::hosts::Origin::fleet("sessions");
        let got = purge::scan(m.core(), &node, &by, purge::WAIT).await?;
        Ok(Some(Notice::Info(scan_text(&got))))
    });
}

/// "build-01: 12 sessions · build-02: host offline"
fn scan_text(got: &[purge::Scanned]) -> String {
    if got.is_empty() {
        return "No hosts to scan".into();
    }
    let one = |s: &purge::Scanned| match &s.outcome {
        Ok(1) => format!("{}: 1 session", s.node_name),
        Ok(n) => format!("{}: {n} sessions", s.node_name),
        Err(why) => format!("{}: {why}", s.node_name),
    };
    got.iter().map(one).collect::<Vec<_>>().join(" · ")
}

/// The Agent filter's choices: belai first, then each harness seen.
fn agent_choices(rows: &[Row]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for r in rows {
        let a = agent_of_row(r);
        if !out.iter().any(|x| x == a) {
            out.push(a.to_string());
        }
    }
    out.sort_by_key(|a| (a != "belai", a.clone()));
    out
}

/// The sandboxing disclosure tag of a third-party harness session (C6.5, R6).
const HARNESS_RULES: &str = "harness rules";

fn harness_rules_hover(h: &str) -> String {
    format!("{h} runs under its own permission rules, not belai's sandbox")
}

fn harness_rules_chip(ui: &mut egui::Ui, h: &str) {
    let p = palette(ui.ctx());
    kit::chip(
        ui,
        &icons::label(icons::SHIELD_WARNING, HARNESS_RULES),
        p.amber,
    )
    .on_hover_text(harness_rules_hover(h));
}

/// The origin chip of a typed harness entry (C7.2): who put the line in.
fn origin_chip(e: &Entry) -> Option<String> {
    let h = kls_core::harness::entry_harness(e)?;
    let (icon, word) = match h.origin.as_str() {
        "" => return None,
        "dispatch" => (icons::FLOW_ARROW, "dispatch".to_string()),
        "web" => (icons::TERMINAL_WINDOW, "console".to_string()),
        "owner-answer" => (icons::HAND, "answer".to_string()),
        "harness:a2a-notice" => (icons::CHAT_CIRCLE_DOTS, "A2A".to_string()),
        o => (icons::TAG, kls_core::harness::clean_line(o, 24)),
    };
    Some(icons::label(icon, &word))
}

/// Where a harness entry came from, for its hover (C7.2): the native
/// record (type, id, byte offset) or belai's own line kind.
fn source_hover(e: &Entry) -> Option<String> {
    let h = kls_core::harness::entry_harness(e)?;
    let v: serde_json::Value = serde_json::from_str(&e.meta_json).ok()?;
    let m = v.get("meta").unwrap_or(&v);
    let clean = |s: &str| kls_core::harness::clean_line(s, 80);
    let mut out = vec![format!("{} harness", clean(&h.harness))];
    if let Some(n) = m.get("native") {
        let s = |k: &str| {
            n.get(k)
                .and_then(|x| x.as_str())
                .map(clean)
                .unwrap_or_default()
        };
        out.push(format!("native {}", s("type")));
        if !s("id").is_empty() {
            out.push(format!("id {}", s("id")));
        }
        if let Some(off) = n.get("off").and_then(|x| x.as_i64()) {
            out.push(format!("offset {off}"));
        }
    } else if !h.own.is_empty() {
        out.push(format!("belai {}", clean(&h.own)));
    }
    if let Some(id) = m.get("promptId").and_then(|x| x.as_str()) {
        out.push(format!("prompt {}", clean(id)));
    }
    if !h.origin.is_empty() {
        out.push(format!("from {}", clean(&h.origin)));
    }
    Some(out.join("\n"))
}

/// The console session actions (#45): name, icon, label, in menu order.
fn action_buttons() -> [(&'static str, &'static str, &'static str); 7] {
    [
        ("compact", icons::ARCHIVE, "Compact"),
        ("relay", icons::EXPORT, "Relay"),
        ("undo", icons::ARROW_U_UP_LEFT, "Undo"),
        ("rewind", icons::ARROW_COUNTER_CLOCKWISE, "Rewind"),
        ("commit", icons::GIT_COMMIT, "Commit"),
        ("btw", icons::CHAT_TEXT, "Btw"),
        ("rename", icons::PENCIL_SIMPLE, "Rename"),
    ]
}

/// The belai entry id of a transcript entry (`meta_json` "id").
fn entry_belai_id(e: &Entry) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(&e.meta_json)
        .ok()?
        .get("id")?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(String::from)
}

/// Whether an entry is the plan file a plan-mode session wrote (#52).
fn is_plan_file(e: &Entry) -> bool {
    serde_json::from_str::<serde_json::Value>(&e.meta_json)
        .ok()
        .is_some_and(|v| {
            v.get("type").and_then(|t| t.as_str()) == Some("plan_file")
                || v.pointer("/meta/kind").and_then(|t| t.as_str()) == Some("plan_file")
        })
}

/// The handoff text of a relay review's `relay_json`.
fn relay_text(json: &str) -> String {
    serde_json::from_str::<serde_json::Value>(json)
        .ok()
        .and_then(|v| v.get("text").and_then(|t| t.as_str()).map(String::from))
        .unwrap_or_default()
}

fn resume_origin() -> kls_core::hosts::Origin {
    kls_core::hosts::Origin {
        actor: "owner".into(),
        surface: "sessions/resume".into(),
        ..Default::default()
    }
}

fn build_lines(entries: &[Entry], expanded: &HashSet<i64>) -> Vec<Line> {
    let mut out = Vec::with_capacity(entries.len() * 2);
    for (i, e) in entries.iter().enumerate() {
        if is_noise(e) {
            continue;
        }
        out.push(Line {
            entry: i,
            kind: LineKind::Header,
        });
        if is_tool(&e.role) && !expanded.contains(&e.idx) {
            continue;
        }
        let n = e.text.lines().count();
        for l in 0..n.min(MAX_BODY_LINES) {
            out.push(Line {
                entry: i,
                kind: LineKind::Body(l),
            });
        }
        if n > MAX_BODY_LINES {
            out.push(Line {
                entry: i,
                kind: LineKind::More(n - MAX_BODY_LINES),
            });
        }
    }
    out
}

/// System lines with nothing to read: blank ones, bare internal tags such as
/// `mode_forced`, and the JSON header a session file starts with. They keep
/// their index on the server; the transcript just does not draw them.
/// The factory context: run step, budgets, PR checks, cards, todo.
fn context_ui(ui: &mut egui::Ui, model: &Model, c: &kls_core::sessions::context::SessionContext) {
    let p = palette(ui.ctx());
    let fact = |ui: &mut egui::Ui, icon: &str, text: &str, color: egui::Color32| {
        ui.label(
            RichText::new(icons::label(icon, text))
                .monospace()
                .size(12.0)
                .color(color),
        );
    };
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        if let Some(st) = &c.step {
            let text = if st.title.is_empty() {
                st.run_status.clone()
            } else {
                format!("{} · {}", st.title, st.status)
            };
            if ui
                .link(RichText::new(icons::label(icons::FLOW_ARROW, &text)).size(12.0))
                .on_hover_text(format!("Run {} {}", short(&st.run_id), st.run_status))
                .clicked()
            {
                model.go(crate::Screen::Runs, Some(st.run_id.clone()));
            }
        }
        for b in &c.budgets {
            let color = if b.pct >= 100.0 {
                p.red
            } else if b.pct >= 80.0 {
                p.amber
            } else {
                p.muted
            };
            fact(
                ui,
                icons::WALLET,
                &format!("{} {:.0}%", b.name, b.pct),
                color,
            );
        }
        for pr in &c.pulls {
            let color = kit::status_color(&p, &pr.checks_state);
            let r = ui
                .link(
                    RichText::new(icons::label(
                        icons::GIT_PULL_REQUEST,
                        &format!("#{} {}", pr.number, pr.checks_state),
                    ))
                    .size(12.0)
                    .color(color),
                )
                .on_hover_text(if pr.failing.is_empty() {
                    pr.title.clone()
                } else {
                    format!("{}\nFailing: {}", pr.title, pr.failing.join(", "))
                });
            if r.clicked() && !pr.url.is_empty() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(&pr.url));
            }
        }
        for card in &c.cards {
            if ui
                .link(
                    RichText::new(icons::label(
                        icons::KANBAN,
                        &format!("{} {}", card.key, card.status),
                    ))
                    .size(12.0),
                )
                .on_hover_text(&card.title)
                .clicked()
            {
                model.go(crate::Screen::Board, Some(card.id.clone()));
            }
        }
    });
    if !c.todo.is_empty() {
        let done = c.todo.iter().filter(|t| t.status == "completed").count();
        ui.collapsing(
            icons::label(icons::LIST_CHECKS, &format!("Todo {done}/{}", c.todo.len())),
            |ui| {
                for t in &c.todo {
                    let (icon, color) = match t.status.as_str() {
                        "completed" => (icons::CHECK_CIRCLE, p.green),
                        "in_progress" => (icons::CIRCLE_NOTCH, p.gold_text),
                        _ => (icons::CIRCLE, p.muted),
                    };
                    ui.label(
                        RichText::new(icons::label(icon, &t.text))
                            .size(12.0)
                            .color(color),
                    );
                }
            },
        );
    }
}

/// How many values a Touched kind lists before "+N".
const TOUCHED_PER_KIND: usize = 5;

/// One "ran on" kind: its values oldest first, (value, first, last).
type Timeline = (&'static str, Vec<(String, i64, i64)>);
/// One "touched" kind: its top values and how many more there are.
type Touched = (&'static str, Vec<String>, usize);

/// A session's facts shaped for the panel: a timeline per "ran on" kind
/// and the top values per "touched" kind (most hits, then latest).
#[derive(Debug, Default, PartialEq)]
struct FactView {
    timelines: Vec<Timeline>,
    touched: Vec<Touched>,
}

fn fact_view(facts: &[kls_core::audit::facts::Fact]) -> FactView {
    use kls_core::audit::facts::{TIMELINE_KINDS, TOUCHED_KINDS};
    let mut v = FactView::default();
    for k in TIMELINE_KINDS {
        let mut vals: Vec<(String, i64, i64)> = facts
            .iter()
            .filter(|f| f.kind == k)
            .map(|f| (f.value.clone(), f.first_at, f.last_at))
            .collect();
        vals.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
        if !vals.is_empty() {
            v.timelines.push((k, vals));
        }
    }
    for k in TOUCHED_KINDS {
        let mut vals: Vec<&kls_core::audit::facts::Fact> =
            facts.iter().filter(|f| f.kind == k).collect();
        if vals.is_empty() {
            continue;
        }
        vals.sort_by(|a, b| b.hits.cmp(&a.hits).then(b.last_at.cmp(&a.last_at)));
        let more = vals.len().saturating_sub(TOUCHED_PER_KIND);
        let top = vals
            .iter()
            .take(TOUCHED_PER_KIND)
            .map(|f| f.value.clone())
            .collect();
        v.touched.push((k, top, more));
    }
    v
}

fn fact_icon(kind: &str) -> &'static str {
    match kind {
        "model" => icons::CPU,
        "provider" => icons::PLUGS_CONNECTED,
        "mode" => icons::SLIDERS,
        "effort" => icons::GAUGE,
        "agent" => icons::ROBOT,
        "belai" => icons::PACKAGE,
        "node" => icons::HARD_DRIVES,
        "repo" => icons::GIT_BRANCH,
        "pr" => icons::GIT_PULL_REQUEST,
        "vuln" => icons::SHIELD_WARNING,
        "card" => icons::KANBAN,
        "domain" => icons::GLOBE,
        "file" => icons::FILE_TEXT,
        "command" => icons::TERMINAL,
        "mcp" => icons::PLUG,
        "skill" => icons::SPARKLE,
        "subagent" => icons::USERS_THREE,
        _ => icons::TAG,
    }
}

/// The facts panel: what the session ran on (a change reads `a → b`) and
/// what it touched; a touched value opens the sessions that share it.
fn facts_ui(ui: &mut egui::Ui, model: &Model, data: &ListData, v: &FactView) {
    let p = palette(ui.ctx());
    let now = now_ms();
    egui::Grid::new("session_facts")
        .num_columns(2)
        .spacing([10.0, 4.0])
        .show(ui, |ui| {
            for (kind, vals) in &v.timelines {
                ui.label(
                    RichText::new(icons::label(fact_icon(kind), kind))
                        .size(12.0)
                        .color(p.muted),
                );
                ui.horizontal_wrapped(|ui| {
                    for (i, (val, first, last)) in vals.iter().enumerate() {
                        if i > 0 {
                            ui.label(RichText::new(icons::ARROW_RIGHT).color(p.amber));
                        }
                        let text = if *kind == "node" {
                            node_name(data, val)
                        } else {
                            val.clone()
                        };
                        ui.label(kit::mono(&text, 12.0, p.text))
                            .on_hover_text(format!(
                                "first {} · last {}",
                                fmt::ago(now, *first),
                                fmt::ago(now, *last)
                            ));
                    }
                });
                ui.end_row();
            }
            for (kind, vals, more) in &v.touched {
                ui.label(
                    RichText::new(icons::label(fact_icon(kind), kind))
                        .size(12.0)
                        .color(p.muted),
                );
                ui.horizontal_wrapped(|ui| {
                    for val in vals {
                        let short: String = val.chars().take(60).collect();
                        let r = kit::pick_chip(ui, &short, false, p.muted).on_hover_text(val);
                        // Filter words split on spaces: a command is not a filter.
                        if r.clicked() && !val.contains(char::is_whitespace) {
                            model.go(crate::Screen::Audit, Some(format!("fact:{kind}:{val}")));
                        }
                    }
                    if *more > 0 {
                        ui.label(kit::mono(&format!("+{more}"), 12.0, p.muted));
                    }
                });
                ui.end_row();
            }
        });
}

/// Sessions grouped by their worker's crew (crews by name, "" last), each
/// group in list order.
fn group_by_crew<'a>(rows: &[&'a Row], crews: &[(String, String)]) -> Vec<(String, Vec<&'a Row>)> {
    let crew_of = |id: &str| {
        crews
            .iter()
            .find(|(s, _)| s == id)
            .map(|(_, c)| c.clone())
            .unwrap_or_default()
    };
    let mut out: Vec<(String, Vec<&Row>)> = Vec::new();
    for r in rows {
        let c = crew_of(&row_id(r));
        match out.iter_mut().find(|(k, _)| *k == c) {
            Some((_, v)) => v.push(r),
            None => out.push((c, vec![r])),
        }
    }
    out.sort_by(|a, b| (a.0.is_empty(), &a.0).cmp(&(b.0.is_empty(), &b.0)));
    out
}

fn is_noise(e: &Entry) -> bool {
    if e.role != "system" {
        return false;
    }
    let t = e.text.trim();
    t.is_empty()
        || (t.starts_with('{') && t.ends_with('}'))
        || t.chars().all(|c| c.is_ascii_lowercase() || c == '_')
}

fn is_tool(role: &str) -> bool {
    matches!(role, "tool" | "tool_result")
}

/// "tool Bash", "assistant", ... (a tool's name from its meta when present).
fn role_title(e: &Entry) -> String {
    if let Some(t) = kls_core::harness::harness_role_title(e) {
        return t;
    }
    if is_tool(&e.role)
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&e.meta_json)
        && let Some(name) = ["name", "tool", "toolName"]
            .iter()
            .find_map(|k| v.get(*k).and_then(|x| x.as_str()))
    {
        return format!("{} {name}", e.role);
    }
    e.role.clone()
}

/// The role column's word: "you" for the person, else [`role_title`].
fn role_label(e: &Entry) -> String {
    if e.role == "user" {
        "you".into()
    } else {
        role_title(e)
    }
}

fn role_color(ui: &egui::Ui, role: &str) -> egui::Color32 {
    let p = palette(ui.ctx());
    match role {
        "user" => p.gold_text,
        "assistant" => p.text,
        "tool" => p.cyan,
        "tool_result" => p.muted,
        "error" => p.red,
        "a2a" => p.violet,
        "shell" => p.amber,
        _ => p.muted,
    }
}

/// One session in the list: title and state on top, "node · model ·
/// updated · usage" in mono below; the open one gets the panel tint and a
/// gold left edge.
fn list_row(
    ui: &mut egui::Ui,
    data: &ListData,
    r: &Row,
    now: i64,
    on: bool,
    h: f32,
) -> egui::Response {
    let p = palette(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), Sense::click());
    let painter = ui.painter_at(rect);
    if on {
        painter.rect_filled(rect, 0.0, p.panel2);
        painter.rect_filled(
            Rect::from_min_size(rect.min, Vec2::new(3.0, rect.height())),
            0.0,
            p.gold,
        );
    } else if resp.hovered() {
        painter.rect_filled(rect, 0.0, p.panel2.gamma_multiply(0.6));
    }
    painter.hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, p.line),
    );
    let (state, color, meta, hover) = match (&r.session, &r.native) {
        (Some(s), _) => {
            let (state, color) = state_label(ui, s, now);
            let (meta, hover) = session_meta(data, s, now);
            (state, color, meta, hover)
        }
        (_, Some(n)) => {
            let (word, color) = native_sessions::live_label(&p, n);
            let (meta, hover) = native_meta(data, n, now);
            (word.to_string(), color, meta, hover)
        }
        _ => return resp,
    };
    let right = rect.right() - 14.0;
    let state_rect = text_fit(
        &painter,
        Pos2::new(right, rect.top() + 12.0),
        Align2::RIGHT_TOP,
        &state,
        FontId::proportional(12.0),
        color,
        120.0,
    );
    let left = rect.left() + 14.0;
    text_fit(
        &painter,
        Pos2::new(left, rect.top() + 10.0),
        Align2::LEFT_TOP,
        &row_title(r),
        FontId::proportional(14.0),
        p.text,
        state_rect.left() - left - 8.0,
    );
    text_fit(
        &painter,
        Pos2::new(left, rect.top() + 33.0),
        Align2::LEFT_TOP,
        &meta.join(" · "),
        FontId::monospace(12.0),
        p.muted,
        right - left,
    );
    resp.on_hover_text(hover)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The second line of a native session and its hover; what an offline host
/// said is dated.
fn native_meta(data: &ListData, n: &NativeSession, now: i64) -> (Vec<String>, String) {
    let mut meta = vec![
        icons::label(icons::ROBOT, &n.harness),
        node_name(data, &n.node_id),
        fmt::ago(now, n.modified_at),
        format!("{} turns", n.turns),
        native_sessions::size_text(n.size),
    ];
    if !data.online.contains(&n.node_id) {
        meta.insert(2, format!("offline, as of {}", fmt::ago(now, n.seen_at)));
    }
    (meta, format!("{}\n{}", n.cwd, n.native_id))
}

/// The second line of a recorded session and its hover.
fn session_meta(data: &ListData, s: &Session, now: i64) -> (Vec<String>, String) {
    let mut meta = vec![node_name(data, &s.node_id)];
    let harness = kls_core::harness::session_harness(s);
    if let Some(h) = harness {
        meta.insert(0, icons::label(icons::ROBOT, h));
        meta.insert(1, icons::label(icons::SHIELD_WARNING, HARNESS_RULES));
    }
    if !s.model.is_empty() {
        meta.push(s.model.clone());
    }
    meta.push(fmt::ago(now, s.seen_at.max(s.updated_at)));
    meta.push(usage(s));
    let mut hover = if s.cwd.is_empty() {
        s.id.clone()
    } else {
        format!("{}\n{}", s.cwd, s.id)
    };
    if let Some(h) = harness {
        hover.push('\n');
        hover.push_str(&harness_rules_hover(h));
    }
    (meta, hover)
}

fn state_label(ui: &egui::Ui, s: &Session, now: i64) -> (String, egui::Color32) {
    let p = palette(ui.ctx());
    if !s.is_open() {
        return (
            icons::label(icons::STOP, "ended"),
            kit::status_color(&p, "ended"),
        );
    }
    if !s.pending_question_id.is_empty() {
        return (
            icons::label(icons::CLOCK, "waiting"),
            kit::status_color(&p, "waiting"),
        );
    }
    if now - s.seen_at > LIVE_WINDOW_MS {
        return (
            icons::label(icons::PAUSE, "quiet"),
            kit::status_color(&p, "idle"),
        );
    }
    let state = if s.state.is_empty() { "live" } else { &s.state };
    (
        icons::label(icons::PLAY, state),
        kit::status_color(&p, "live"),
    )
}

/// A native session the New session dialog may offer to resume: ended,
/// resumable, in an offered directory, with an id the resume field takes.
fn native_resumable(r: &kls_store::native::NativeSession) -> bool {
    r.live == "idle"
        && r.resumable
        && r.cwd_offered
        && !r.native_id.is_empty()
        && r.native_id.len() <= 64
        && r.native_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn title_of(s: &Session) -> String {
    if !s.title.is_empty() {
        s.title.clone()
    } else if !s.agent.is_empty() {
        s.agent.clone()
    } else {
        format!("session {}", short(&s.id))
    }
}

fn node_name(data: &ListData, id: &str) -> String {
    data.nodes
        .iter()
        .find(|n| n.id == id)
        .map(|n| n.name.clone())
        .unwrap_or_else(|| short(id).to_string())
}

fn usage(s: &Session) -> String {
    let tokens = s.input_tokens + s.output_tokens;
    let t = if tokens >= 1_000_000 {
        format!("{:.1}M tok", tokens as f64 / 1e6)
    } else if tokens >= 1000 {
        format!("{:.1}k tok", tokens as f64 / 1e3)
    } else {
        format!("{tokens} tok")
    };
    if s.cost_usd > 0.0 {
        format!("{t} · ${:.2}", s.cost_usd)
    } else {
        t
    }
}

fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

fn time_of(ms: i64) -> String {
    fmt::when(ms).get(11..).unwrap_or_default().to_string()
}

fn one_line(text: &str, max: usize) -> String {
    let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let mut s: String = first.chars().take(max).collect();
    if first.chars().count() > max || text.lines().filter(|l| !l.trim().is_empty()).count() > 1 {
        s.push('…');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facts_split_into_a_timeline_and_touched() {
        let f = |kind: &str, value: &str, first: i64, hits: i64| kls_core::audit::facts::Fact {
            kind: kind.into(),
            value: value.into(),
            first_at: first,
            last_at: first + 1,
            hits,
            ..Default::default()
        };
        let mut facts = vec![
            f("model", "anthropic/opus", 20, 1),
            f("model", "anthropic/sonnet", 10, 1),
            f("belai", "1.4.0", 5, 1),
            f("run", "r1", 1, 1),
        ];
        for i in 0..7 {
            facts.push(f("file", &format!("src/{i}.rs"), i, i));
        }
        let v = fact_view(&facts);
        assert_eq!(v.timelines[0].0, "model");
        let models: Vec<&str> = v.timelines[0].1.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(
            models,
            ["anthropic/sonnet", "anthropic/opus"],
            "oldest first"
        );
        assert!(v.timelines.iter().any(|(k, _)| *k == "belai"));
        assert!(
            v.timelines.iter().all(|(k, _)| *k != "run"),
            "run is neither"
        );
        let (kind, top, more) = &v.touched[0];
        assert_eq!((*kind, top.len(), *more), ("file", TOUCHED_PER_KIND, 2));
        assert_eq!(top[0], "src/6.rs", "most hits first");
        assert_eq!(fact_icon("mcp"), icons::PLUG);
        assert_eq!(fact_view(&[]), FactView::default());
    }

    #[test]
    fn noise_system_lines_are_hidden_but_text_is_kept() {
        let e = |role: &str, text: &str| Entry {
            role: role.into(),
            text: text.into(),
            ..Default::default()
        };
        assert!(is_noise(&e("system", "")));
        assert!(is_noise(&e("system", "  ")));
        assert!(is_noise(&e("system", "mode_forced")));
        assert!(is_noise(&e("system", r#"{"schema":2}"#)));
        assert!(!is_noise(&e(
            "system",
            "Checked what your message returned  14 clean"
        )));
        assert!(!is_noise(&e("assistant", "")));
        assert!(!is_noise(&e("user", "mode_forced")));
        let lines = build_lines(&[e("system", ""), e("user", "hi")], &HashSet::new());
        assert!(lines.iter().all(|l| l.entry == 1));
    }

    #[test]
    fn entry_ids_plan_files_and_relay_text() {
        let e = Entry {
            idx: 4,
            role: "system".into(),
            meta_json: r#"{"type":"plan_file","id":"e4","meta":{"kind":"plan_file"}}"#.into(),
            ..Default::default()
        };
        assert_eq!(entry_belai_id(&e).as_deref(), Some("e4"));
        assert!(is_plan_file(&e));
        assert_eq!(relay_text(r#"{"text":"note","direction":""}"#), "note");
        assert_eq!(relay_text("bad"), "");
        let names: Vec<&str> = action_buttons().iter().map(|a| a.0).collect();
        assert_eq!(names, kls_core::sessions::actions::ACTIONS);
    }

    #[test]
    fn native_rows_are_filtered_like_recorded_ones() {
        let n = |live: &str| Row {
            session: None,
            native: Some(NativeSession {
                node_id: "n1".into(),
                key: "k".into(),
                harness: "codex".into(),
                cwd: "/work/API".into(),
                live: live.into(),
                ..Default::default()
            }),
        };
        let idle = n("idle");
        assert!(StateFilter::Ended.admits(&idle) && !StateFilter::Open.admits(&idle));
        assert!(StateFilter::Open.admits(&n("uncertain")));
        assert!(!StateFilter::Waiting.admits(&n("live")));
        assert!(is_live(&n("live"), 0) && !is_live(&n("uncertain"), 0));
        assert_eq!(Source::of_row(&idle), Source::Host);
        assert_eq!(agent_of_row(&idle), "codex");
        assert!(mentions(&idle, "") && mentions(&idle, "work/api"));
        assert!(!mentions(&idle, "website"));
        assert_eq!(row_id(&idle), "native:n1:k");

        // Once it ran from here it is the recorded session.
        let both = Row {
            session: Some(Session {
                id: "s1".into(),
                state: "ended".into(),
                ..Default::default()
            }),
            ..idle
        };
        assert_eq!(row_id(&both), "s1");
        assert!(mentions(&both, "work/api"));
    }

    #[test]
    fn a_scan_says_what_each_host_answered() {
        let s = |name: &str, outcome| purge::Scanned {
            node_id: name.into(),
            node_name: name.into(),
            outcome,
        };
        let got = [
            s("a", Ok(1)),
            s("b", Ok(12)),
            s("c", Err("host offline".into())),
        ];
        assert_eq!(
            scan_text(&got),
            "a: 1 session · b: 12 sessions · c: host offline"
        );
        assert_eq!(scan_text(&[]), "No hosts to scan");
    }

    #[test]
    fn harness_rows_tag_origin_and_agent() {
        let s = |kind: &str, provider: &str| Session {
            kind: kind.into(),
            provider: provider.into(),
            ..Default::default()
        };
        let list = vec![
            s("harness", "codex"),
            s("session", "openai"),
            s("harness", "claude"),
        ];
        assert_eq!(agent_of(&list[0]), "codex");
        assert_eq!(agent_of(&list[1]), "belai");
        let rows: Vec<Row> = list
            .into_iter()
            .map(|s| Row {
                session: Some(s),
                native: None,
            })
            .collect();
        assert_eq!(agent_choices(&rows), ["belai", "claude", "codex"]);
        let mut typed = e(3, "user", "go");
        typed.meta_json =
            r#"{"meta":{"harness":"codex","own":"harness_prompt","origin":"dispatch","promptId":"p1"}}"#
                .into();
        assert!(origin_chip(&typed).unwrap().contains("dispatch"));
        let h = source_hover(&typed).unwrap();
        assert!(
            h.contains("belai harness_prompt") && h.contains("prompt p1"),
            "{h}"
        );
        let mut native = e(4, "assistant", "ok");
        native.meta_json =
            r#"{"meta":{"harness":"codex","native":{"type":"response_item","id":"r9","off":120}}}"#
                .into();
        assert!(origin_chip(&native).is_none());
        let h = source_hover(&native).unwrap();
        assert!(
            h.contains("native response_item") && h.contains("offset 120"),
            "{h}"
        );
        assert!(source_hover(&e(5, "user", "plain")).is_none());
        assert!(harness_rules_hover("codex").contains("not belai"));
    }

    fn e(idx: i64, role: &str, text: &str) -> Entry {
        Entry {
            idx,
            role: role.into(),
            text: text.into(),
            ..Default::default()
        }
    }

    #[test]
    fn tool_rows_collapse() {
        let entries = vec![
            e(0, "user", "fix it\nplease"),
            e(1, "tool", "a\nb\nc"),
            e(2, "assistant", "done"),
        ];
        let lines = build_lines(&entries, &HashSet::new());
        // user: header + 2, tool: header only, assistant: header + 1
        assert_eq!(lines.len(), 6);
        let mut open = HashSet::new();
        open.insert(1);
        assert_eq!(build_lines(&entries, &open).len(), 9);
    }

    #[test]
    fn long_bodies_are_capped() {
        let text = vec!["x"; MAX_BODY_LINES + 5].join("\n");
        let lines = build_lines(&[e(0, "assistant", &text)], &HashSet::new());
        assert_eq!(lines.len(), MAX_BODY_LINES + 2);
        assert!(matches!(lines.last().unwrap().kind, LineKind::More(5)));
    }

    #[test]
    fn tool_titles_and_summaries() {
        let mut t = e(0, "tool", "ls -la\nmore");
        t.meta_json = r#"{"name":"Bash"}"#.into();
        assert_eq!(role_title(&t), "tool Bash");
        assert_eq!(one_line(&t.text, 80), "ls -la…");
        assert_eq!(one_line("short", 80), "short");
        let s = Session {
            input_tokens: 1500,
            output_tokens: 500,
            cost_usd: 0.123,
            ..Default::default()
        };
        assert_eq!(usage(&s), "2.0k tok · $0.12");
    }
}
