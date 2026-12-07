//! Workforce screen. Owner: M5 vault and workforce workstream.
//!
//! Agents and crews tabs (card grids), the agent builder (new or edit; a
//! draft comes from a node, every field stays editable) as a dialog, the crew
//! drawer as a highlighted side panel, and a live workers table per node.
//!
//! `focus` ids: `new` (builder), `edit=<name>` or an agent name/id,
//! `crew=<name>` (drawer), `agents`, `crews`, `workers`.

use crate::loader::Loader;
use crate::model::{Model, Notice};

use crate::kit::dialog::{self, Act, Dialog, Foot};
use crate::kit::field::{Field, GAP, Num, Sep, disclosure, help_line, note_edit, row, weight};
use crate::theme::{self, palette};
use crate::{icons, kit};
use egui::{Color32, RichText, Stroke, Vec2};
use egui_extras::{Column, TableBuilder};
use kls_core::vault::{
    self as v, AgentDraft, AgentProfile, Crew, CrewMember, NodeWorkers, Provider,
};
use std::sync::{Arc, Mutex};

mod controls;
mod files;
mod markdown;
mod offers;
mod spec;

pub const READY: bool = true;

/// Draft jobs wait this long for a node.
const DRAFT_TIMEOUT_MS: i64 = 120_000;

#[derive(Clone, Default)]
pub struct Data {
    agents: Vec<AgentProfile>,
    crews: Vec<Crew>,
    workers: Vec<NodeWorkers>,
    providers: Vec<Provider>,
    /// Imported agent profiles' origins (library search).
    origins: Vec<kls_store::libsearch::Provenance>,
    /// What waits on a person (cards held, blocked, lapsed claims, questions).
    needs: Vec<kls_core::needs::Checkpoint>,
    /// The autosaved builder, if any.
    draft: Option<String>,
    /// Agent profiles in the library, with their install state.
    library: Vec<v::LibraryAgent>,
    /// Each node's latest status (workers, crew runs).
    status: Vec<(String, i64, kls_core::belai::status::NodeStatus)>,
    nodes: Vec<kls_store::Node>,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Agents,
    Crews,
    Workers,
}

type DraftSlot = Arc<Mutex<Option<Result<AgentDraft, String>>>>;

/// What happens to the kept draft when the builder closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Leftover {
    Nothing,
    Clear,
    Keep,
}

struct Builder {
    profile: AgentProfile,
    tools: String,
    section: spec::Section,
    brief: String,
    draft_provider: String,
    /// The builtin picked to start from.
    builtin: String,
    drafting: bool,
    slot: DraftSlot,
    spec: spec::SpecForm,
    offers: offers::Offers,
    /// The content it opened with.
    opened: String,
    /// It opened from the kept draft.
    from_draft: bool,
    /// Autosave: the last JSON kept and when.
    saved_json: String,
    saved_at: i64,
    /// Nodes to install on when saved; empty: the nodes that hold it.
    targets: Vec<String>,
    /// The avatar job's answer.
    avatar: Arc<Mutex<Option<Result<String, String>>>>,
    avatar_busy: bool,
    /// Markdown pasted to import.
    import: Option<String>,
    /// The files the agent carries (agent B).
    files: files::FilesBox,
}

impl Builder {
    fn new(profile: AgentProfile) -> Self {
        let mut b = Self {
            tools: profile.tools.join(", "),
            spec: spec::SpecForm::from_meta(&profile.meta_json),
            profile,
            section: Default::default(),
            brief: String::new(),
            draft_provider: String::new(),
            builtin: String::new(),
            drafting: false,
            slot: Arc::default(),
            offers: offers::Offers::default(),
            opened: String::new(),
            from_draft: false,
            saved_json: String::new(),
            saved_at: 0,
            targets: Vec::new(),
            avatar: Arc::default(),
            avatar_busy: false,
            import: None,
            files: Default::default(),
        };
        b.opened = b.content();
        b.saved_json = b.opened.clone();
        b
    }

    /// A builder restored from autosave.
    fn restore(s: offers::Saved) -> Self {
        let mut b = Builder::new(s.profile);
        b.tools = s.tools;
        b.spec = spec::SpecForm::from_meta(&s.meta_json);
        b.opened = b.content();
        b.saved_json = b.opened.clone();
        b.from_draft = true;
        b
    }

    /// The form as autosave keeps it.
    fn content(&self) -> String {
        offers::Saved {
            profile: self.profile.clone(),
            tools: self.tools.clone(),
            meta_json: self.spec.meta_json(),
            at: 0,
        }
        .to_json()
    }

    fn has_content(&self) -> bool {
        !self.profile.name.is_empty() || !self.profile.prompt.is_empty()
    }

    /// Closing without saving keeps edits as the draft: Esc is easy to
    /// press. Closing a draft nobody edited since it was opened drops it.
    fn leftover(&self, content: &str) -> Leftover {
        if content != self.opened && self.has_content() {
            Leftover::Keep
        } else if self.from_draft || self.saved_json != self.opened {
            Leftover::Clear
        } else {
            Leftover::Nothing
        }
    }

    fn tool_list(&self) -> Vec<String> {
        self.tools
            .split([',', '\n'])
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect()
    }

    /// The profile Save sends.
    fn to_save(&self) -> AgentProfile {
        AgentProfile {
            meta_json: self.spec.meta_json(),
            tools: self.tool_list(),
            ..self.profile.clone()
        }
    }

    /// The whole agent as a belai profile.
    fn belai_profile(&self) -> kls_engine::catalogue::ProfileSpec {
        kls_engine::catalogue::ProfileSpec {
            name: self.profile.name.clone(),
            display_name: self.profile.display_name.clone(),
            description: self.profile.description.clone(),
            system_prompt: self.profile.prompt.clone(),
            provider: self.profile.provider.clone(),
            model: self.profile.model.clone(),
            tools: self.tool_list(),
            ..self.spec.spec.clone()
        }
    }

    /// Takes in an agent read from Markdown, keeping which agent this is.
    fn imported(&mut self, (prof, tools, meta): (AgentProfile, String, String)) {
        self.profile = AgentProfile {
            id: self.profile.id.clone(),
            version: self.profile.version,
            avatar_svg: self.profile.avatar_svg.clone(),
            ..prof
        };
        self.tools = tools;
        if !meta.is_empty() {
            self.spec = spec::SpecForm::from_meta(&meta);
        }
        self.import = None;
    }

    /// Takes a finished draft (as offers; the person edits from there) and a
    /// finished avatar.
    fn take_answers(&mut self, model: &Model) {
        let done = self.slot.lock().unwrap().take();
        if let Some(res) = done {
            self.drafting = false;
            match res {
                Ok(d) => {
                    if self.profile.avatar_svg.is_empty() && !d.avatar_svg.is_empty() {
                        self.profile.avatar_svg = d.avatar_svg.clone();
                    }
                    self.offers = offers::Offers {
                        draft: Some(d),
                        ..Default::default()
                    };
                }
                Err(e) => model.notify(Notice::Error(e)),
            }
        }
        let drawn = self.avatar.lock().unwrap().take();
        if let Some(r) = drawn {
            self.avatar_busy = false;
            match r {
                Ok(svg) => self.profile.avatar_svg = svg,
                Err(e) => model.notify(Notice::Error(e)),
            }
        }
    }

    fn draw_avatar(&mut self, model: &Model) {
        self.avatar_busy = true;
        let pr = &self.profile;
        let brief = v::workforce::AvatarBrief {
            display_name: if pr.display_name.is_empty() {
                pr.name.clone()
            } else {
                pr.display_name.clone()
            },
            palette: self.spec.spec.palette.clone(),
            focus: pr.description.clone(),
            ..Default::default()
        };
        let (name, provider, slot) = (pr.name.clone(), pr.provider.clone(), self.avatar.clone());
        model.act(move |m| async move {
            let r = v::draw_avatar(
                m.core(),
                &name,
                &brief,
                Some(&provider),
                "owner",
                DRAFT_TIMEOUT_MS,
            )
            .await
            .map_err(|e| format!("{e:#}"));
            *slot.lock().unwrap() = Some(r);
            m.egui_ctx().request_repaint();
            Ok(None)
        });
    }

    /// Starts from a builtin profile: its routing and settings, and its
    /// name and prompt when the form has none yet.
    fn seed(&mut self, b: &kls_engine::catalogue::ProfileSpec) {
        let p = &mut self.profile;
        if p.name.is_empty() {
            p.name = b.name.clone();
        }
        if p.display_name.is_empty() {
            p.display_name = b.display_name.clone();
        }
        if p.description.is_empty() {
            p.description = b.description.clone();
        }
        if p.prompt.is_empty() {
            p.prompt = b.system_prompt.clone();
        }
        if self.tools.trim().is_empty() {
            self.tools = b.tools.join(", ");
        }
        if p.avatar_svg.is_empty()
            && let Some(svg) = kls_engine::catalogue::avatar_svg(b)
        {
            p.avatar_svg = svg.to_string();
        }
        self.spec = spec::SpecForm::from_spec(b.clone());
    }
}

pub struct Screen {
    data: Loader<Data>,
    tab: Tab,
    filter: String,
    /// Agent state filter: `working`, `idle`, `inactive`, `notlib`.
    state: Option<&'static str>,
    /// An agent to back up to the library (run with the model at hand).
    backup: Option<String>,
    /// Wall mode: a full-screen control wall of agents and crews.
    wall: bool,
    builder: Option<Builder>,
    drawer: Option<Crew>,
    pending_focus: Option<String>,
    confirm_delete: Option<(bool, String, String)>,
    controls: controls::ControlsState,
}

impl Screen {
    pub fn new(model: &Model) -> Self {
        let data = Loader::new(
            model,
            &[
                "agent.",
                "crew.",
                "session.",
                "node.",
                "budget.provider",
                "card.",
                "library.",
            ],
            |core| async move {
                Ok(Data {
                    agents: core.store().agent_profiles().await?,
                    crews: core.store().crews().await?,
                    workers: v::workers_summary(&core).await?,
                    providers: core.store().providers().await?,
                    origins: kls_core::libsearch::origins(&core)
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(p, _)| p)
                        .filter(|p| p.item_kind == "agent")
                        .collect(),
                    needs: core.needs_you().await.unwrap_or_default(),
                    library: v::library_agents(&core).await.unwrap_or_default(),
                    status: core.node_statuses().await.unwrap_or_default(),
                    nodes: core.store().nodes().await.unwrap_or_default(),
                    draft: core
                        .store()
                        .setting(offers::DRAFT_KEY)
                        .await
                        .ok()
                        .flatten()
                        .filter(|s| !s.trim().is_empty()),
                })
            },
        );
        Self {
            data,
            tab: Tab::default(),
            filter: String::new(),
            state: None,
            backup: None,
            wall: false,
            builder: None,
            drawer: None,
            pending_focus: None,
            confirm_delete: None,
            controls: controls::ControlsState::default(),
        }
    }

    pub fn focus(&mut self, id: &str) {
        match id {
            "agents" => self.tab = Tab::Agents,
            "crews" => self.tab = Tab::Crews,
            "workers" => self.tab = Tab::Workers,
            "new" | "?new" | "new=1" => {
                self.tab = Tab::Agents;
                self.builder = Some(Builder::new(AgentProfile::default()));
            }
            other => self.pending_focus = Some(other.to_string()),
        }
    }

    fn resolve_focus(&mut self, data: &Data) {
        let Some(f) = self.pending_focus.take() else {
            return;
        };
        if let Some(name) = f.strip_prefix("crew=") {
            self.tab = Tab::Crews;
            self.drawer = data
                .crews
                .iter()
                .find(|c| c.name == name || c.id == name)
                .cloned();
            return;
        }
        let key = f.strip_prefix("edit=").unwrap_or(&f);
        if let Some(a) = data.agents.iter().find(|a| a.name == key || a.id == key) {
            self.tab = Tab::Agents;
            self.builder = Some(Builder::new(a.clone()));
        } else if let Some(c) = data.crews.iter().find(|c| c.name == key || c.id == key) {
            self.tab = Tab::Crews;
            self.drawer = Some(c.clone());
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        let data = match self.data.get() {
            None => {
                kit::page_header(ui, icons::USERS_THREE, "Workforce", |_| {});
                ui.spinner();
                return;
            }
            Some(Err(e)) => {
                kit::page_header(ui, icons::USERS_THREE, "Workforce", |_| {});
                ui.colored_label(ui.visuals().error_fg_color, e);
                return;
            }
            Some(Ok(d)) => d,
        };
        self.resolve_focus(&data);

        let wall = &mut self.wall;
        let (cur, builder, drawer) = (&mut self.tab, &mut self.builder, &mut self.drawer);
        kit::page_header(ui, icons::USERS_THREE, "Workforce", |ui| {
            if kit::toggle_chip(ui, &icons::label(icons::GAUGE, "Wall"), *wall).clicked() {
                *wall = !*wall;
            }
            match *cur {
                Tab::Agents => {
                    if theme::primary_button(ui, &icons::label(icons::PLUS, "New agent")).clicked()
                    {
                        *drawer = None;
                        *builder = Some(Builder::new(AgentProfile::default()));
                    }
                    if builder.is_none()
                        && let Some(s) = data.draft.as_deref().and_then(offers::Saved::parse)
                        && kit::ghost_button(
                            ui,
                            &icons::label(icons::ARROW_U_UP_LEFT, "Continue draft"),
                        )
                        .on_hover_text(if s.profile.name.is_empty() {
                            "unnamed".to_string()
                        } else {
                            s.profile.name.clone()
                        })
                        .clicked()
                    {
                        *drawer = None;
                        *builder = Some(Builder::restore(s));
                    }
                }
                Tab::Crews => {
                    let label = icons::label(icons::PLUS, "New crew");
                    // Save is the main action while a crew is open.
                    let new = if drawer.is_some() {
                        kit::ghost_button(ui, &label)
                    } else {
                        theme::primary_button(ui, &label)
                    };
                    if new.clicked() {
                        *builder = None;
                        *drawer = Some(new_crew());
                    }
                }
                Tab::Workers => {}
            }
            ui.add_space(8.0);
            for (t, icon, name, n) in [
                (
                    Tab::Workers,
                    icons::HARD_DRIVES,
                    "Workers",
                    data.workers.len(),
                ),
                (Tab::Crews, icons::USERS, "Crews", data.crews.len()),
                (Tab::Agents, icons::ROBOT, "Agents", data.agents.len()),
            ] {
                if kit::tab_rich(
                    ui,
                    RichText::new(format!("{}  {n}", icons::label(icon, name))),
                    *cur == t,
                    30.0,
                )
                .clicked()
                {
                    *cur = t;
                }
            }
        });

        Field::search("Filter")
            .width(260.0)
            .text(ui, &mut self.filter);
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            let p = palette(ui.ctx());
            let live: usize = data.workers.iter().map(|w| w.live_workers).sum();
            let online = data.workers.iter().filter(|w| w.online).count();
            kit::chip(
                ui,
                &icons::label(icons::LIGHTNING, &format!("{live} live")),
                if live > 0 { p.green } else { p.muted },
            )
            .on_hover_text("Live workers");
            kit::chip(
                ui,
                &icons::label(
                    icons::HARD_DRIVES,
                    &format!("{online} of {} nodes online", data.workers.len()),
                ),
                if online > 0 { p.green } else { p.muted },
            );
        });
        ui.add_space(14.0);

        if self.wall {
            wall_ui(ui, model, &data);
            return;
        }
        let side_open = self.drawer.is_some();
        let side_w = (ui.available_width() * 0.4).clamp(380.0, 560.0);
        kit::split_scroll(
            ui,
            self,
            "workforce",
            side_open,
            side_w,
            520.0,
            |ui, s| match s.tab {
                Tab::Agents => s.agents_ui(ui, model, &data),
                Tab::Crews => s.crews_ui(ui, &data),
                Tab::Workers => {
                    workers_ui(ui, &data);
                    let profiles: Vec<String> =
                        data.agents.iter().map(|a| a.name.clone()).collect();
                    controls::ui(
                        ui,
                        model,
                        &mut s.controls,
                        &data.status,
                        &data.nodes,
                        &profiles,
                    );
                }
            },
            |ui, s| s.drawer_ui(ui, model, &data),
        );
        self.builder_ui(ui.ctx(), model, &data);
        self.confirm_ui(ui.ctx(), model);
    }

    fn matches(&self, s: &str) -> bool {
        self.filter.is_empty() || s.to_lowercase().contains(&self.filter.to_lowercase())
    }

    fn agents_ui(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data) {
        needs_strip(ui, model, data);
        if let Some(id) = self.backup.take() {
            model.act(move |m| async move {
                let (_, v) = v::agent_to_library(m.core(), &id, "backed up from Workforce").await?;
                Ok(Some(Notice::Info(format!("In the library (v{v})"))))
            });
        }
        let in_lib = |a: &AgentProfile| data.library.iter().any(|l| l.item.name == a.name);
        let live = |a: &AgentProfile| -> usize {
            data.workers
                .iter()
                .flat_map(|w| w.agents.iter())
                .filter(|(n, _)| n == &a.name)
                .map(|(_, c)| *c)
                .sum()
        };
        let state_of = |a: &AgentProfile| -> &'static str {
            if live(a) > 0 {
                "working"
            } else if data
                .crews
                .iter()
                .any(|c| c.members.iter().any(|m| m.agent == a.name))
            {
                "idle"
            } else {
                "inactive"
            }
        };
        ui.horizontal_wrapped(|ui| {
            if kit::toggle_chip(
                ui,
                &format!("All {}", data.agents.len()),
                self.state.is_none(),
            )
            .clicked()
            {
                self.state = None;
            }
            for (st, label) in [
                ("working", "Working"),
                ("idle", "Idle"),
                ("inactive", "Inactive"),
                ("notlib", "Not in library"),
            ] {
                let n = data
                    .agents
                    .iter()
                    .filter(|a| {
                        if st == "notlib" {
                            !in_lib(a)
                        } else {
                            state_of(a) == st
                        }
                    })
                    .count();
                if kit::toggle_chip(ui, &format!("{label} {n}"), self.state == Some(st)).clicked() {
                    self.state = Some(st);
                }
            }
        });
        let rows: Vec<&AgentProfile> = data
            .agents
            .iter()
            .filter(|a| self.matches(&format!("{} {} {}", a.name, a.display_name, a.description)))
            .filter(|a| {
                self.state.is_none_or(|s| {
                    if s == "notlib" {
                        !in_lib(a)
                    } else {
                        state_of(a) == s
                    }
                })
            })
            .collect();
        if rows.is_empty() {
            kit::empty(ui, icons::ROBOT, "No agents");
            if theme::primary_button(ui, &icons::label(icons::PLUS, "New agent")).clicked() {
                self.drawer = None;
                self.builder = Some(Builder::new(AgentProfile::default()));
            }
            return;
        }
        kit::Grid::new(250.0)
            .keep_width()
            .tight_rows()
            .show(ui, rows.len(), |ui, i, _| {
                let a = rows[i];
                self.agent_card(ui, a, data);
            });
        library_pane(ui, model, data);
    }

    /// One agent: tinted mark, name and model; live state and crews below.
    fn agent_card(&mut self, ui: &mut egui::Ui, a: &AgentProfile, data: &Data) {
        let p = palette(ui.ctx());
        let in_crews: Vec<&str> = data
            .crews
            .iter()
            .filter(|c| c.members.iter().any(|m| m.agent == a.name))
            .map(|c| c.name.as_str())
            .collect();
        let live_on: Vec<(&str, usize)> = data
            .workers
            .iter()
            .filter_map(|w| {
                let n: usize = w
                    .agents
                    .iter()
                    .filter(|(n, _)| n == &a.name)
                    .map(|(_, c)| c)
                    .sum();
                (n > 0).then_some((w.name.as_str(), n))
            })
            .collect();
        let live: usize = live_on.iter().map(|(_, n)| n).sum();
        let editing = self
            .builder
            .as_ref()
            .is_some_and(|b| !a.id.is_empty() && b.profile.id == a.id);
        let mut action = None;
        let r = kit::tile(ui, editing, |ui| {
            ui.set_min_height(92.0);
            ui.horizontal(|ui| {
                avatar_tile(ui, &a.name, 44.0);
                ui.vertical(|ui| {
                    let title = if a.display_name.is_empty() {
                        a.name.clone()
                    } else {
                        a.display_name.clone()
                    };
                    ui.add(egui::Label::new(RichText::new(title).size(15.0).strong()).truncate());
                    let model = if a.provider.is_empty() {
                        "routed".to_string()
                    } else if a.model.is_empty() {
                        a.provider.clone()
                    } else {
                        format!("{} · {}", a.provider, a.model)
                    };
                    ui.add(
                        egui::Label::new(
                            RichText::new(model).monospace().size(12.0).color(p.muted),
                        )
                        .truncate(),
                    );
                    if let Some(o) = data
                        .origins
                        .iter()
                        .find(|o| o.item_id == a.id || o.item_id == a.name)
                    {
                        kit::chip(ui, &icons::label(icons::GLOBE, &o.source), p.muted)
                            .on_hover_text(format!(
                                "{} {}",
                                o.ecosystem,
                                o.upstream_commit.chars().take(10).collect::<String>()
                            ));
                    }
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                    ui.menu_button(icons::DOTS_THREE, |ui| {
                        if ui
                            .button(icons::label(icons::PENCIL_SIMPLE, "Edit"))
                            .clicked()
                        {
                            action = Some(0);
                            ui.close();
                        }
                        if ui.button(icons::label(icons::COPY, "Duplicate")).clicked() {
                            action = Some(1);
                            ui.close();
                        }
                        if !a.id.is_empty()
                            && ui
                                .button(icons::label(icons::BOOKS, "Back up to library"))
                                .clicked()
                        {
                            action = Some(4);
                            ui.close();
                        }
                        if ui.button(icons::label(icons::TRASH, "Delete")).clicked() {
                            action = Some(2);
                            ui.close();
                        }
                    })
                    .response
                    .on_hover_text("More");
                });
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if live > 0 {
                    kit::dot(ui, p.green);
                    let nodes: Vec<&str> = live_on.iter().map(|(n, _)| *n).collect();
                    ui.label(
                        RichText::new(format!("{live} live on {}", nodes.join(", ")))
                            .size(12.0)
                            .color(p.muted),
                    );
                } else {
                    kit::dot(ui, p.muted);
                    ui.label(RichText::new("idle").size(12.0).color(p.muted));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if in_crews.is_empty() {
                        ui.label(RichText::new("No crew").size(12.0).color(p.muted));
                    } else {
                        for c in in_crews.iter().rev() {
                            if ui
                                .link(RichText::new(*c).size(12.0))
                                .on_hover_text("Open crew")
                                .clicked()
                            {
                                action = Some(3);
                                self.tab = Tab::Crews;
                                self.builder = None;
                                self.drawer = data.crews.iter().find(|x| x.name == *c).cloned();
                            }
                        }
                        ui.label(RichText::new(icons::USERS).size(12.0).color(p.muted));
                    }
                });
            });
        });
        let r = if a.description.is_empty() {
            r
        } else {
            r.on_hover_text(&a.description)
        };
        match action {
            Some(0) => self.edit(a.clone()),
            Some(1) => {
                let mut copy = a.clone();
                copy.id.clear();
                copy.name = format!("{}-copy", a.name);
                self.edit(copy);
            }
            Some(2) => self.confirm_delete = Some((true, a.id.clone(), a.name.clone())),
            Some(4) => self.backup = Some(a.id.clone()),
            Some(_) => {}
            None if r.clicked() => self.edit(a.clone()),
            None => {}
        }
    }

    fn edit(&mut self, a: AgentProfile) {
        self.drawer = None;
        self.builder = Some(Builder::new(a));
    }

    fn crews_ui(&mut self, ui: &mut egui::Ui, data: &Data) {
        let crews: Vec<&Crew> = data
            .crews
            .iter()
            .filter(|c| self.matches(&format!("{} {}", c.name, c.description)))
            .collect();
        if crews.is_empty() {
            kit::empty(ui, icons::USERS, "No crews");
            if theme::primary_button(ui, &icons::label(icons::PLUS, "New crew")).clicked() {
                self.builder = None;
                self.drawer = Some(new_crew());
            }
            return;
        }
        kit::Grid::new(250.0)
            .keep_width()
            .tight_rows()
            .show(ui, crews.len(), |ui, i, _| {
                let c = crews[i];
                let p = palette(ui.ctx());
                let live: usize = data
                    .workers
                    .iter()
                    .flat_map(|w| w.agents.iter())
                    .filter(|(n, _)| c.members.iter().any(|m| &m.agent == n))
                    .map(|(_, k)| k)
                    .sum();
                let open = self
                    .drawer
                    .as_ref()
                    .is_some_and(|d| !c.id.is_empty() && d.id == c.id);
                let r = kit::tile(ui, open, |ui| {
                    ui.set_min_height(92.0);
                    ui.horizontal(|ui| {
                        avatar_tile(ui, &c.name, 44.0);
                        ui.vertical(|ui| {
                            ui.add(
                                egui::Label::new(RichText::new(&c.name).size(15.0).strong())
                                    .truncate(),
                            );
                            let lead = c
                                .members
                                .first()
                                .map(|m| format!(" · lead: {}", m.agent))
                                .unwrap_or_default();
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!(
                                        "{} · {} members{lead}",
                                        c.process,
                                        c.members.len()
                                    ))
                                    .monospace()
                                    .size(12.0)
                                    .color(p.muted),
                                )
                                .truncate(),
                            );
                        });
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if live > 0 {
                            kit::dot(ui, p.green);
                            ui.label(
                                RichText::new(format!("{live} working"))
                                    .size(12.0)
                                    .color(p.muted),
                            );
                        } else {
                            kit::dot(ui, p.muted);
                            ui.label(RichText::new("idle").size(12.0).color(p.muted));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!("v{}", c.version))
                                    .monospace()
                                    .size(12.0)
                                    .color(p.muted),
                            );
                            for m in c.members.iter().take(6).rev() {
                                avatar(ui, &m.agent, 16.0);
                            }
                        });
                    });
                });
                let r = if c.description.is_empty() {
                    r
                } else {
                    r.on_hover_text(&c.description)
                };
                if r.clicked() {
                    self.builder = None;
                    self.drawer = Some(c.clone());
                }
            });
    }

    fn drawer_ui(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data) {
        let close = std::cell::Cell::new(false);
        let mut save = false;
        let mut delete = None;
        let Some(c) = &mut self.drawer else {
            return;
        };
        let title = if c.id.is_empty() {
            "New crew".to_string()
        } else {
            format!("Crew {}", c.name)
        };
        let version = c.version;
        kit::section(
            ui,
            icons::USERS,
            &title,
            true,
            |ui| {
                if ui.button(icons::X).on_hover_text("Close").clicked() {
                    close.set(true);
                }
                if version > 0 {
                    ui.label(
                        RichText::new(format!("v{version}"))
                            .monospace()
                            .size(12.0)
                            .color(palette(ui.ctx()).muted),
                    );
                }
            },
            |ui| {
                let p = palette(ui.ctx());
                ui.push_id(c.id.clone(), |ui| {
                    ui.spacing_mut().item_spacing.y = GAP;
                    crew_fields(ui, c, data);
                });
                if !c.id.is_empty() {
                    ui.add_space(10.0);
                    ui.label(kit::caps(&icons::label(icons::PLAY, "Working"), p.muted));
                    let mut any = false;
                    for w in &data.workers {
                        for (agent, n) in &w.agents {
                            if c.members.iter().any(|m| &m.agent == agent) {
                                any = true;
                                ui.horizontal(|ui| {
                                    kit::dot(ui, p.green);
                                    ui.label(format!(
                                        "{agent} ×{n} · {} {}",
                                        icons::HARD_DRIVES,
                                        w.name
                                    ));
                                });
                            }
                        }
                    }
                    if !any {
                        ui.label(RichText::new(icons::label(icons::MINUS, "None")).color(p.muted));
                    }
                }
                let members: Vec<(String, i64)> = c
                    .members
                    .iter()
                    .map(|m| (m.agent.clone(), m.count))
                    .collect();
                let resolve = |n: &str| {
                    data.agents
                        .iter()
                        .find(|a| a.name == n)
                        .map(|a| {
                            let mut s = kls_engine::catalogue::ProfileSpec::parse(&a.meta_json);
                            s.name = a.name.clone();
                            s
                        })
                        .filter(|s| s.kanban.is_some())
                        .or_else(|| kls_engine::catalogue::profile(n).cloned())
                };
                let problems = kls_engine::catalogue::crew_problems(&members, &resolve);
                let blocking = problems.iter().any(|x| {
                    [
                        "replicas",
                        "at least one member",
                        "claim the same cards",
                        "no member claims",
                    ]
                    .iter()
                    .any(|k| x.contains(k))
                });
                for pr in &problems {
                    ui.label(RichText::new(icons::label(icons::WARNING, pr)).color(p.amber));
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled_ui(!blocking, |ui| {
                            theme::primary_button(
                                ui,
                                &icons::label(icons::FLOPPY_DISK, "Save crew"),
                            )
                        })
                        .inner
                        .clicked()
                    {
                        save = true;
                    }
                    if kit::ghost_button(ui, "Cancel").clicked() {
                        close.set(true);
                    }
                    if !c.id.is_empty()
                        && kit::danger_button(ui, &icons::label(icons::TRASH, "Delete")).clicked()
                    {
                        delete = Some((c.id.clone(), c.name.clone()));
                    }
                });
            },
        );
        if save {
            let crew = c.clone();
            model.act(move |m| async move {
                let (c, p) = v::save_and_publish_crew(
                    m.core(),
                    &crew,
                    None,
                    kls_core::hosts::Origin::fleet("workforce"),
                )
                .await?;
                Ok(Some(publish_notice(&c.name, c.version, &p)))
            });
            close.set(true);
        }
        if let Some((id, name)) = delete {
            self.confirm_delete = Some((false, id, name));
        }
        if close.get() {
            self.drawer = None;
        }
    }

    fn builder_ui(&mut self, ctx: &egui::Context, model: &Model, data: &Data) {
        let Some(b) = &mut self.builder else {
            return;
        };
        b.take_answers(model);
        let title = if b.profile.id.is_empty() {
            "New agent"
        } else {
            "Edit agent"
        };
        let mut checks = checks(&b.profile, &b.tools, data);
        checks.extend(b.spec.problems().into_iter().map(|t| (false, t)));
        let act = Dialog::new("agent_builder", icons::ROBOT, title)
            .width(760.0)
            .show(ctx, |d| {
                d.body(|ui| {
                    b.spec.mode_ui(ui);
                    Field::new("Section").segments(ui, &mut b.section, &spec::Section::ALL);
                    if b.section == spec::Section::Profile {
                        profile_ui(ui, model, b, data);
                    } else {
                        b.spec.ui(ui, b.section);
                    }
                    if !checks.is_empty() {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            let p = palette(ui.ctx());
                            for (warn, text) in &checks {
                                let (color, glyph) = if *warn {
                                    (p.amber, icons::WARNING)
                                } else {
                                    (p.red, icons::X_CIRCLE)
                                };
                                ui.label(RichText::new(icons::label(glyph, text)).color(color));
                            }
                        });
                    }
                });
                let bad = checks.iter().filter(|(warn, _)| !warn).count();
                let say = if bad > 0 {
                    format!("{bad} to fix before saving")
                } else {
                    b.spec.summary()
                };
                d.foot(
                    Foot::new("Save agent")
                        .icon(icons::FLOPPY_DISK)
                        .say(say)
                        .ready(bad == 0),
                )
            });
        let content = b.content();
        let after = match act {
            Act::Go => {
                let prof = b.to_save();
                let targets = b.targets.clone();
                model.act(move |m| async move {
                    let t = (!targets.is_empty()).then_some(targets.as_slice());
                    let (a, p) = v::save_and_publish_agent(
                        m.core(),
                        &prof,
                        t,
                        kls_core::hosts::Origin::fleet("workforce"),
                    )
                    .await?;
                    Ok(Some(publish_notice(&a.name, a.version, &p)))
                });
                Some(Leftover::Clear)
            }
            Act::Close => Some(b.leftover(&content)),
            _ => None,
        };
        if let Some(after) = after {
            self.builder = None;
            let json = match after {
                Leftover::Nothing => return,
                Leftover::Clear => String::new(),
                Leftover::Keep => content,
            };
            model.act(move |m| async move {
                let kept = !json.is_empty();
                m.core()
                    .store()
                    .set_setting(offers::DRAFT_KEY, &json)
                    .await?;
                m.core()
                    .emit(
                        "agent.draft",
                        "builder",
                        &serde_json::json!({ "cleared": !kept }),
                    )
                    .await?;
                Ok(kept.then(|| Notice::Info("Not saved. Continue draft opens it again.".into())))
            });
            return;
        }
        // Autosave the unsaved builder (debounced).
        let now = kls_store::now_ms();
        if now - b.saved_at >= offers::AUTOSAVE_MS {
            b.saved_at = now;
            if content != b.saved_json && b.has_content() {
                b.saved_json = content.clone();
                model.act(move |m| async move {
                    m.core()
                        .store()
                        .set_setting(offers::DRAFT_KEY, &content)
                        .await?;
                    Ok(None)
                });
            }
        }
    }

    fn confirm_ui(&mut self, ctx: &egui::Context, model: &Model) {
        let Some((is_agent, id, name)) = self.confirm_delete.clone() else {
            return;
        };
        let (verb, lost) = if is_agent {
            (
                "Delete agent",
                "The agent and its files are removed here. Copies on nodes and in the library stay.",
            )
        } else {
            ("Delete crew", "The crew is removed here. Its agents stay.")
        };
        let title = format!("Delete {name}?");
        let act = dialog::confirm(ctx, "workforce_delete", icons::TRASH, &title, verb, |ui| {
            ui.label(lost);
        });
        if act == Act::Go {
            model.act(move |m| async move {
                if is_agent {
                    v::delete_agent(m.core(), &id).await?;
                } else {
                    v::delete_crew(m.core(), &id).await?;
                }
                Ok(None)
            });
            if !is_agent {
                self.drawer = None;
            }
        }
        if act != Act::None {
            self.confirm_delete = None;
        }
    }
}

/// A crew's name, description, process and members.
fn crew_fields(ui: &mut egui::Ui, c: &mut Crew, data: &Data) {
    let p = palette(ui.ctx());
    Field::new("Name").text(ui, &mut c.name);
    Field::new("Description").area(ui, &mut c.description, 2);
    Field::new("Process").fallback(c.process.clone()).segments(
        ui,
        &mut c.process,
        &[
            ("sequential", "Sequential"),
            ("parallel", "Parallel"),
            ("hierarchical", "Hierarchical"),
        ],
    );
    ui.label(kit::caps(&icons::label(icons::USERS, "Members"), p.muted));
    let agents: Vec<(&str, &str)> = data
        .agents
        .iter()
        .map(|a| (a.name.as_str(), a.name.as_str()))
        .collect();
    let models: Vec<String> = data
        .providers
        .iter()
        .flat_map(|x| x.models.iter().map(|m| format!("{}/{m}", x.id)))
        .collect();
    let mut remove = None;
    for (i, m) in c.members.iter_mut().enumerate() {
        ui.push_id(i, |ui| {
            kit::inset(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 12.0;
                ui.horizontal(|ui| {
                    avatar(ui, &m.agent, 18.0);
                    ui.label(weight(format!("Member {}", i + 1), 600.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if kit::ghost_button(ui, &icons::label(icons::TRASH, "Remove")).clicked() {
                            remove = Some(i);
                        }
                    });
                });
                row(ui, 160.0, 4, |ui, f| match f {
                    0 => {
                        Field::new("Agent")
                            .hint("Choose an agent")
                            .fallback(m.agent.clone())
                            .select(ui, &mut m.agent, &agents);
                    }
                    1 => {
                        Field::new("Role").optional().text(ui, &mut m.role);
                    }
                    2 => {
                        Field::new("Model").mono().hint("Inherit").suggest(
                            ui,
                            &mut m.model,
                            &models,
                        );
                    }
                    _ => {
                        // Blank is 0, which the crew's own check refuses.
                        let mut n = (m.count != 0).then_some(m.count);
                        let num = Num::whole(1, v::workforce::MAX_REPLICAS).blank();
                        if Field::new("Copies").opt_number(ui, &mut n, num).changed() {
                            m.count = n.unwrap_or(0);
                        }
                    }
                });
            });
        });
    }
    if let Some(i) = remove {
        c.members.remove(i);
    }
    if kit::ghost_button(ui, &icons::label(icons::USER_PLUS, "Add member")).clicked() {
        c.members.push(CrewMember {
            count: 1,
            ..Default::default()
        });
    }
}

/// The builder's first section: who the agent is and what it is told.
fn profile_ui(ui: &mut egui::Ui, model: &Model, b: &mut Builder, data: &Data) {
    let p = palette(ui.ctx());
    let new = b.profile.id.is_empty();
    disclosure(
        ui,
        "draft",
        ("Start from a brief or a builtin", "Hide brief and builtin"),
        new,
        |ui| draft_ui(ui, model, b, data),
    );
    b.offers.ui(ui, &mut b.profile, &mut b.tools);
    let pr = &mut b.profile;
    row(ui, 260.0, 2, |ui, i| {
        if i == 0 {
            let mut help = "Use a-z, 0-9, - _ : and .".to_string();
            if pr.version > 0 {
                help.push_str(&format!(" This is version {}.", pr.version));
            }
            Field::new("Name")
                .mono()
                .hint("patcher")
                .help(help)
                .text(ui, &mut pr.name);
        } else {
            Field::new("Display name")
                .optional()
                .text(ui, &mut pr.display_name);
        }
    });
    Field::new("Description")
        .optional()
        .area(ui, &mut pr.description, 2);
    let providers: Vec<(&str, &str)> = std::iter::once(("", "Routed"))
        .chain(
            data.providers
                .iter()
                .map(|x| (x.id.as_str(), x.name.as_str())),
        )
        .collect();
    row(ui, 260.0, 2, |ui, i| {
        if i == 0 {
            Field::new("Provider").fallback(pr.provider.clone()).select(
                ui,
                &mut pr.provider,
                &providers,
            );
        } else {
            let models = data
                .providers
                .iter()
                .find(|x| x.id == pr.provider)
                .map(|x| x.models.as_slice())
                .unwrap_or_default();
            Field::new("Model")
                .mono()
                .hint("Provider default")
                .suggest(ui, &mut pr.model, models);
        }
    });
    Field::new("System prompt")
        .mono()
        .area(ui, &mut pr.prompt, 8);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        Field::new("Tools").tags_str(ui, &mut b.tools, Sep::Comma);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Add").size(13.0).color(p.muted));
            for (name, group) in markdown::TOOL_GROUPS {
                if kit::ghost_button(ui, &icons::label(icons::PLUS, name))
                    .on_hover_text(group.join(", "))
                    .clicked()
                {
                    b.tools = markdown::add_group(&b.tools, group);
                    note_edit(ui.ctx());
                }
            }
        });
    });
    let installers: Vec<(&str, &str)> = data
        .nodes
        .iter()
        .filter(|n| n.revoked_at.is_none() && n.host.capabilities.takes_dispatch("library_install"))
        .map(|n| (n.id.as_str(), n.name.as_str()))
        .collect();
    if !installers.is_empty() {
        Field::new("Install on")
            .help("None chosen: the nodes that already have it. Saving also keeps a copy in the library.")
            .choices(ui, &mut b.targets, &installers);
    }
    disclosure(
        ui,
        "more",
        ("More options", "Fewer options"),
        b.import.is_some(),
        |ui| more_ui(ui, model, b),
    );
}

/// A draft written by a node from a brief, or a builtin to start from.
fn draft_ui(ui: &mut egui::Ui, model: &Model, b: &mut Builder, data: &Data) {
    let p = palette(ui.ctx());
    let again = !(b.profile.name.is_empty() && b.profile.prompt.is_empty());
    let mut draft = false;
    let (drafting, ready) = (b.drafting, !b.drafting && !b.brief.trim().is_empty());
    Field::new("Brief")
        .hint("Patch vulnerable npm deps")
        .help("A node drafts the profile from this. Nothing is saved until you save.")
        .area_with(ui, &mut b.brief, 3, |ui, _| {
            let label = if again { "Redraft" } else { "Draft" };
            draft = ui
                .add_enabled_ui(ready, |ui| {
                    kit::ghost_button(ui, &icons::label(icons::SPARKLE, label))
                })
                .inner
                .clicked();
            if drafting {
                ui.spinner();
                ui.label(RichText::new("Waiting for a node").color(p.muted));
            }
        });
    let providers: Vec<(&str, &str)> = std::iter::once(("", "Routed provider"))
        .chain(
            data.providers
                .iter()
                .filter(|x| x.factory)
                .map(|x| (x.id.as_str(), x.name.as_str())),
        )
        .collect();
    let builtins: Vec<(&str, String)> = kls_engine::catalogue::profiles()
        .iter()
        .filter(|p| p.is_worker())
        .map(|p| {
            let label = if p.display_name.is_empty() {
                p.name.clone()
            } else {
                format!("{} · {}", p.name, p.display_name)
            };
            (p.name.as_str(), label)
        })
        .collect();
    let mut seed = false;
    row(ui, 260.0, 2, |ui, i| {
        if i == 0 {
            Field::new("Draft with").select(ui, &mut b.draft_provider, &providers);
        } else {
            seed = Field::new("Start from a builtin")
                .hint("Choose an agent")
                .help("Takes its settings, and fills only the texts that are empty.")
                .select(ui, &mut b.builtin, &builtins)
                .changed();
        }
    });
    if seed && let Some(s) = kls_engine::catalogue::profile(&b.builtin) {
        b.seed(s);
    }
    if draft {
        b.drafting = true;
        let (brief, prov, slot) = (b.brief.clone(), b.draft_provider.clone(), b.slot.clone());
        model.act(move |m| async move {
            let pr = (!prov.is_empty()).then_some(prov.as_str());
            let r = v::draft_agent(m.core(), &brief, pr, DRAFT_TIMEOUT_MS)
                .await
                .map_err(|e| format!("{e:#}"));
            *slot.lock().unwrap() = Some(r);
            m.egui_ctx().request_repaint();
            Ok(None)
        });
    }
}

/// Palette, avatar, files, and the agent as text.
fn more_ui(ui: &mut egui::Ui, model: &Model, b: &mut Builder) {
    let p = palette(ui.ctx());
    let head = |ui: &mut egui::Ui, text: &str| {
        ui.label(weight(text, 500.0).size(13.0).color(p.text));
    };
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        head(ui, "Palette");
        ui.horizontal(|ui| palette_ui(ui, &mut b.spec.spec.palette));
    });
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        head(ui, "Avatar");
        ui.horizontal(|ui| {
            let pr = &b.profile;
            avatar_tile(ui, &pr.name, 32.0);
            let state = if pr.avatar_svg.is_empty() {
                "Initials"
            } else {
                "SVG set"
            };
            ui.label(RichText::new(state).color(p.muted));
            if b.avatar_busy {
                ui.spinner();
            } else if ui
                .add_enabled_ui(v::valid_name(&pr.name), |ui| {
                    kit::ghost_button(ui, &icons::label(icons::SPARKLE, "Draw"))
                })
                .inner
                .clicked()
            {
                b.draw_avatar(model);
            }
            help_line(ui, "A node draws it, up to 5 an hour.", p.muted);
        });
    });
    disclosure(ui, "svg", ("Show SVG", "Hide SVG"), false, |ui| {
        Field::new("Avatar SVG")
            .mono()
            .area(ui, &mut b.profile.avatar_svg, 4);
    });
    b.files.ui(ui, model, &b.profile.id);
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        head(ui, "As text");
        ui.horizontal_wrapped(|ui| {
            if kit::ghost_button(ui, &icons::label(icons::FILE_TEXT, "Copy as Markdown")).clicked()
            {
                ui.ctx().copy_text(markdown::to_markdown(
                    &b.profile,
                    &b.tools,
                    &b.spec.meta_json(),
                ));
            }
            if kit::ghost_button(ui, &icons::label(icons::CODE, "Copy as belai JSON")).clicked() {
                let json = serde_json::to_string_pretty(&b.belai_profile());
                ui.ctx().copy_text(json.unwrap_or_default());
            }
            if b.import.is_none()
                && kit::ghost_button(ui, &icons::label(icons::UPLOAD_SIMPLE, "Import Markdown"))
                    .clicked()
            {
                b.import = Some(String::new());
            }
        });
    });
    let Some(text) = b.import.as_mut() else {
        return;
    };
    Field::new("Markdown")
        .mono()
        .help("Replaces what is in the form. It needs front matter with a name.")
        .area(ui, text, 6);
    let text = text.clone();
    ui.horizontal(|ui| {
        if kit::ghost_button(ui, &icons::label(icons::CHECK, "Import")).clicked() {
            match markdown::from_markdown(&text) {
                Some(got) => b.imported(got),
                None => model.notify(Notice::Error(
                    "Not an agent: front matter with a name".into(),
                )),
            }
        } else if kit::ghost_button(ui, "Cancel import").clicked() {
            b.import = None;
        }
    });
}

/// Four swatches, or as many as are stored.
fn palette_ui(ui: &mut egui::Ui, colors: &mut Vec<String>) {
    let mut set = None;
    for i in 0..colors.len().max(4) {
        let now = colors.get(i).and_then(|c| hex_color(c));
        let mut rgb = now.map_or([128; 3], |x| [x.r(), x.g(), x.b()]);
        if ui.color_edit_button_srgb(&mut rgb).changed() {
            set = Some((i, format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])));
        }
    }
    if let Some((i, c)) = set {
        match colors.get_mut(i) {
            Some(old) => *old = c,
            None => colors.push(c),
        }
        note_edit(ui.ctx());
    }
    if !colors.is_empty() && kit::ghost_button(ui, "Clear").clicked() {
        colors.clear();
        note_edit(ui.ctx());
    }
}

/// "Saved x (v3) · 2 nodes · 1 refused".
fn publish_notice(name: &str, version: i64, p: &v::Published) -> Notice {
    let mut t = format!("Saved {name} (v{version})");
    if !p.sent.is_empty() {
        t.push_str(&format!(" · {} nodes", p.sent.len()));
    }
    let refused: Vec<String> = p
        .sent
        .iter()
        .filter(|s| !s.refused.is_empty())
        .map(|s| format!("{}: {}", s.node, s.refused))
        .collect();
    if refused.is_empty() {
        Notice::Info(t)
    } else {
        Notice::Error(format!("{t} · refused {}", refused.join(", ")))
    }
}

fn new_crew() -> Crew {
    Crew {
        process: "sequential".into(),
        ..Default::default()
    }
}

/// Builder side checks: `(is_warning, text)`; an error blocks saving.
fn checks(p: &AgentProfile, _tools: &str, data: &Data) -> Vec<(bool, String)> {
    let mut out = Vec::new();
    let name = p.name.trim();
    if name.is_empty() {
        out.push((false, "Name required".into()));
    } else if !v::valid_name(name) {
        out.push((false, "Name: a-z 0-9 - _ : .".into()));
    } else if data.agents.iter().any(|a| a.name == name && a.id != p.id) {
        out.push((false, format!("{name} already exists")));
    }
    if p.prompt.trim().is_empty() {
        out.push((true, "No prompt: host defaults".into()));
    }
    if !p.meta_json.trim().is_empty()
        && serde_json::from_str::<serde_json::Value>(&p.meta_json).is_err()
    {
        out.push((false, "Routing: invalid JSON".into()));
    }
    if !p.avatar_svg.trim().is_empty() && v::sanitize_svg(&p.avatar_svg).is_empty() {
        out.push((false, "Avatar: not plain SVG".into()));
    }
    if let Some(pr) = data.providers.iter().find(|x| x.id == p.provider)
        && !pr.factory
    {
        out.push((true, format!("{}: factory off", pr.name)));
    }
    out
}

/// Agent profiles in the library: Install, or Update when a newer version
/// is there than the one installed.
fn library_pane(ui: &mut egui::Ui, model: &Model, data: &Data) {
    if data.library.is_empty() {
        return;
    }
    let p = palette(ui.ctx());
    ui.add_space(12.0);
    ui.label(kit::caps(
        &icons::label(icons::BOOKS, "In the library"),
        p.muted,
    ));
    for l in &data.library {
        ui.horizontal(|ui| {
            ui.label(RichText::new(&l.item.name).strong());
            ui.label(
                RichText::new(format!("v{}", l.item.latest_version))
                    .monospace()
                    .color(p.muted),
            );
            let action = match (l.installed, l.installed_version) {
                (false, _) => Some("Install"),
                (true, Some(v)) if v < l.item.latest_version => Some("Update"),
                (true, None) => Some("Update"),
                _ => None,
            };
            match action {
                Some(label) => {
                    if kit::ghost_button(ui, &icons::label(icons::DOWNLOAD_SIMPLE, label)).clicked()
                    {
                        let id = l.item.id.clone();
                        model.act(move |m| async move {
                            let a = v::install_agent_from_library(m.core(), &id, None).await?;
                            Ok(Some(Notice::Info(format!("Installed {}", a.name))))
                        });
                    }
                }
                None => {
                    ui.label(RichText::new(icons::label(icons::CHECK, "installed")).color(p.green));
                }
            }
        });
    }
}

/// Wall mode: one large tile per agent and crew with its live workers and
/// what waits on a person, for a screen on the wall.
fn wall_ui(ui: &mut egui::Ui, model: &Model, data: &Data) {
    let p = palette(ui.ctx());
    needs_strip(ui, model, data);
    let live = |name: &str| -> usize {
        data.workers
            .iter()
            .flat_map(|w| w.agents.iter())
            .filter(|(n, _)| n == name)
            .map(|(_, c)| *c)
            .sum()
    };
    let mut names: Vec<(String, bool)> =
        data.crews.iter().map(|c| (c.name.clone(), true)).collect();
    names.extend(data.agents.iter().map(|a| (a.name.clone(), false)));
    kit::Grid::new(220.0).show(ui, names.len(), |ui, i, w| {
        let (name, is_crew) = &names[i];
        let n = if *is_crew {
            data.crews
                .iter()
                .find(|c| &c.name == name)
                .map(|c| c.members.iter().map(|m| live(&m.agent)).sum())
                .unwrap_or(0)
        } else {
            live(name)
        };
        kit::status_tile(ui, if n > 0 { p.green } else { p.line }, |ui| {
            ui.set_width(w - 24.0);
            ui.horizontal(|ui| {
                avatar_tile(ui, name, 56.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new(name).size(18.0).strong());
                    ui.label(
                        RichText::new(icons::label(
                            if *is_crew {
                                icons::USERS_THREE
                            } else {
                                icons::ROBOT
                            },
                            &format!("{n} live"),
                        ))
                        .size(15.0)
                        .color(if n > 0 { p.green } else { p.muted }),
                    );
                });
            });
        });
    });
}

/// What waits on a person across the workforce: held cards, lapsed claims,
/// blocked cards and questions, each opening Checkpoints.
fn needs_strip(ui: &mut egui::Ui, model: &Model, data: &Data) {
    use kls_core::needs::CheckpointKind as K;
    let p = palette(ui.ctx());
    let kinds = [
        (K::CardHeld, icons::HAND_PALM, "Held"),
        (K::ClaimLapsed, icons::LOCK_SIMPLE, "Claims lapsed"),
        (K::CardBlocked, icons::PROHIBIT, "Blocked"),
        (K::Question, icons::CHAT_CIRCLE_DOTS, "Questions"),
    ];
    let counts: Vec<(K, &str, &str, usize)> = kinds
        .iter()
        .map(|(k, i, l)| {
            (
                *k,
                *i,
                *l,
                data.needs.iter().filter(|c| c.kind == *k).count(),
            )
        })
        .filter(|(_, _, _, n)| *n > 0)
        .collect();
    if counts.is_empty() {
        return;
    }
    kit::card(ui).inner_margin(8).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(icons::label(icons::BELL, "Needs you"))
                    .strong()
                    .color(p.gold_text),
            );
            for (k, icon, label, n) in counts {
                if kit::ghost_button(ui, &icons::label(icon, &format!("{label} {n}"))).clicked() {
                    let key = data
                        .needs
                        .iter()
                        .find(|c| c.kind == k)
                        .map(|c| c.key.clone());
                    model.go(crate::Screen::Checkpoints, key);
                }
            }
        });
    });
    ui.add_space(8.0);
}

fn workers_ui(ui: &mut egui::Ui, data: &Data) {
    if data.workers.is_empty() {
        kit::empty(ui, icons::HARD_DRIVES, "No nodes");
        return;
    }
    let p = palette(ui.ctx());
    kit::card(ui)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            TableBuilder::new(ui)
                .id_salt("workers")
                .striped(false)
                .sense(egui::Sense::click())
                .column(Column::auto().at_least(100.0))
                .column(Column::auto().at_least(160.0))
                .column(Column::auto().at_least(80.0))
                .column(Column::remainder().at_least(200.0))
                .column(Column::auto().at_least(160.0))
                .header(30.0, |mut h| {
                    for t in ["Status", "Node", "Workers", "Agents", "Providers"] {
                        h.col(|ui| {
                            kit::th(ui, t);
                            kit::header_rule(ui);
                        });
                    }
                })
                .body(|mut body| {
                    for w in &data.workers {
                        body.row(34.0, |mut row| {
                            row.col(|ui| {
                                let state = if w.online { "online" } else { "offline" };
                                kit::chip(ui, state, kit::status_color(&p, state));
                            });
                            row.col(|ui| {
                                ui.label(RichText::new(&w.name).strong())
                                    .on_hover_text(&w.node_id);
                            });
                            row.col(|ui| {
                                ui.label(RichText::new(w.live_workers.to_string()).monospace());
                            });
                            row.col(|ui| {
                                ui.label(
                                    w.agents
                                        .iter()
                                        .map(|(a, n)| format!("{a} ×{n}"))
                                        .collect::<Vec<_>>()
                                        .join(", "),
                                );
                            });
                            row.col(|ui| {
                                ui.label(
                                    RichText::new(w.providers.join(", "))
                                        .monospace()
                                        .color(p.muted),
                                );
                            });
                        });
                    }
                });
        });
}

fn name_hash(name: &str) -> u32 {
    name.bytes()
        .fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32)
}

/// The tint for a name, from the palette's accents.
fn tint(p: &theme::Palette, name: &str) -> Color32 {
    // An agent's own palette (builtin profiles) themes it everywhere.
    if let Some(c) = kls_engine::catalogue::profile(name)
        .and_then(|s| s.palette.first().cloned())
        .and_then(|h| hex_color(&h))
    {
        return c;
    }
    let tints = [p.gold, p.cyan, p.violet, p.green, p.blue, p.amber];
    tints[(name_hash(name) % tints.len() as u32) as usize]
}

/// `#rrggbb` as a colour.
fn hex_color(h: &str) -> Option<Color32> {
    let h = h.trim().strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some(Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

/// A colour that reads on `bg`: the dark on-gold ink on bright tints, the
/// panel (or text) colour on dark ones.
fn ink(p: &theme::Palette, dark: bool, bg: Color32) -> Color32 {
    let lum = 0.299 * bg.r() as f32 + 0.587 * bg.g() as f32 + 0.114 * bg.b() as f32;
    if lum > 140.0 {
        p.on_gold
    } else if dark {
        p.text
    } else {
        p.panel
    }
}

/// The square agent mark: a tinted tile with the Keleustes triangle.
fn avatar_tile(ui: &mut egui::Ui, name: &str, size: f32) {
    let p = palette(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    let bg = tint(&p, name);
    ui.painter().rect_filled(rect, 0.0, bg);
    let k = size / 44.0;
    let pt = |x: f32, y: f32| rect.min + Vec2::new(x * k, y * k);
    ui.painter().add(egui::Shape::closed_line(
        vec![pt(8.0, 32.0), pt(22.0, 10.0), pt(36.0, 32.0)],
        Stroke::new(2.5 * k.max(0.6), ink(&p, ui.visuals().dark_mode, bg)),
    ));
    if !name.is_empty() {
        resp.on_hover_text(name);
    }
}

/// A round initials avatar tinted from the name (SVG avatars are stored
/// and handed to nodes; the desktop draws initials).
fn avatar(ui: &mut egui::Ui, name: &str, size: f32) {
    let p = palette(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    let bg = tint(&p, name);
    ui.painter().circle_filled(rect.center(), size / 2.0, bg);
    let initials: String = name
        .split(['-', '_', ':', ' ', '.'])
        .filter_map(|p| p.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase();
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        if initials.is_empty() {
            "?".into()
        } else {
            initials
        },
        egui::FontId::proportional(size * 0.42),
        ink(&p, ui.visuals().dark_mode, bg),
    );
    if !name.is_empty() {
        resp.on_hover_text(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{DARK, LIGHT};

    #[test]
    fn builtin_palette_themes_the_avatar() {
        assert_eq!(
            hex_color("#d9732a"),
            Some(Color32::from_rgb(0xd9, 0x73, 0x2a))
        );
        assert!(hex_color("nope").is_none());
        let p = LIGHT;
        assert_eq!(
            tint(&p, "belai:builder"),
            Color32::from_rgb(0xd9, 0x73, 0x2a)
        );
    }

    #[test]
    fn avatar_ink_reads_on_every_tint() {
        for (p, dark) in [(DARK, true), (LIGHT, false)] {
            for name in ["a", "bb", "test-fixer", "reviewer", "dep-triage", "x:y"] {
                let bg = tint(&p, name);
                assert_ne!(ink(&p, dark, bg), bg);
            }
        }
    }

    fn show(mut add: impl FnMut(&mut egui::Ui)) {
        let ctx = egui::Context::default();
        for _ in 0..2 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                egui::CentralPanel::default().show(ui, |ui| add(ui));
            });
            out.textures_delta.clear();
        }
    }

    fn agent() -> AgentProfile {
        AgentProfile {
            id: "a1".into(),
            name: "patcher".into(),
            prompt: "Patch.\n".into(),
            provider: "gone".into(),
            tools: vec!["Read".into(), "Bash".into()],
            meta_json: r##"{"mode":"worker","kanban":{"lists":["backlog"],"labels":["x"],"lease":"90s"},"budget":{"max_wall_per_item":"2h"},"palette":["#111111","#222222","#333333","#444444","#555555"]}"##.into(),
            version: 3,
            ..Default::default()
        }
    }

    #[test]
    fn opening_and_saving_an_agent_changes_nothing() {
        let was = agent();
        let mut b = Builder::new(was.clone());
        show(|ui| {
            b.spec.mode_ui(ui);
            for (s, _) in spec::Section::ALL {
                ui.push_id(s as u8, |ui| b.spec.ui(ui, s));
            }
            // Five colours stay five.
            palette_ui(ui, &mut b.spec.spec.palette);
        });
        let saved = b.to_save();
        let json = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
        let stored = kls_engine::catalogue::ProfileSpec::parse(&was.meta_json).to_json();
        assert_eq!(json(&saved.meta_json), json(&stored));
        assert_eq!(
            AgentProfile {
                meta_json: was.meta_json.clone(),
                ..saved
            },
            was
        );
        assert_eq!(b.leftover(&b.content()), Leftover::Nothing);
    }

    #[test]
    fn closing_keeps_edits_as_the_draft() {
        let mut b = Builder::new(agent());
        b.profile.prompt.push_str("More.");
        assert_eq!(b.leftover(&b.content()), Leftover::Keep);
        // Autosaved, then undone by hand: nothing is left to continue.
        b.saved_json = b.content();
        b.profile.prompt = agent().prompt;
        assert_eq!(b.leftover(&b.content()), Leftover::Clear);

        let saved = offers::Saved::parse(&Builder::new(agent()).content()).unwrap();
        let b = Builder::restore(saved);
        assert_eq!(b.leftover(&b.content()), Leftover::Clear);
        let b = Builder::new(AgentProfile::default());
        assert_eq!(b.leftover(&b.content()), Leftover::Nothing);
    }

    #[test]
    fn opening_a_crew_changes_nothing() {
        let was = Crew {
            name: "night".into(),
            process: "relay".into(),
            members: vec![
                CrewMember {
                    agent: "gone".into(),
                    role: "lead".into(),
                    model: "x/y".into(),
                    count: 12,
                },
                CrewMember::default(),
            ],
            ..Default::default()
        };
        let mut c = was.clone();
        show(|ui| crew_fields(ui, &mut c, &Data::default()));
        assert_eq!(c, was);
    }
}
