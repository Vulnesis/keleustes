//! The New session dialog: what to start and where, then how the start goes
//! (routing, waiting, queued, delivered, failed) until the session opens.
//! Fleet's Dispatch opens it too, with the host filled in ([`open_on_host`]).

use super::{HarnessCtx, ListData, Screen, StateFilter, dispatch_of_route};
use crate::kit::dialog::{Act, Dialog, Foot, Parts, go_button, plain_button};
use crate::kit::field::{self, Field, GAP, Num, help_line, weight};
use crate::model::{Model, Notice};
use crate::screens::attach::AttachBox;
use crate::screens::harness_picker::{self, AgentPicker, NodeRow, Resumable, sentence};
use crate::theme::{Palette, palette};
use crate::{icons, kit};
use egui::{Align, Layout, RichText, Ui, vec2};
use kls_core::DispatchSpec;
use kls_core::gateway::{McpBinding, Trigger};
use kls_core::harness::{HarnessInfo, HarnessRequest};
use kls_core::hosts::Origin;
use kls_core::llm::providers::SessionModel;
use kls_core::native::AdoptRequest;
use kls_core::sessions::Dispatch;
use kls_core::sessions::start::{self, EFFORTS, MAX_DIRS, StartFields};
use kls_store::vault::SecretMeta;
use kls_store::{Node, now_ms};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// The Node choice that lets the router pick the host (docs/routing.md).
const AUTO_NODE: &str = "@auto";

const SURFACE: &str = "sessions/new";

/// The longest a staying worker may wait for work.
const MAX_IDLE_MIN: i64 = (start::MAX_STAY_IDLE_S / 60) as i64;

/// The on/off harness gates (#51): key, the value sent, label.
const GATES: [(&str, &str, &str); 4] = [
    ("finish_review", "on", "Finish review"),
    ("lint_loop", "on", "Lint loop"),
    ("checkpoints", "on", "Checkpoints"),
    ("code_mode", "off", "No code mode"),
];

/// A host's Dispatch button: where to start, and who asked from where.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Preset {
    pub node_id: String,
    pub cwd: String,
    /// The repositories the host's inventory lists.
    pub dirs: Vec<String>,
    /// The host page, for the audit log.
    pub origin: Origin,
}

type Slot = Arc<Mutex<Option<Preset>>>;

fn slot(ctx: &egui::Context) -> Slot {
    ctx.data_mut(|d| {
        d.get_temp_mut_or_insert_with(egui::Id::unique("kls.sessions.preset"), Slot::default)
            .clone()
    })
}

/// Opens New session for one host. The preset does not travel in the focus
/// text: `keleustes://` links from outside end up there, and a link must not
/// fill in a form or name an audit origin.
pub fn open_on_host(model: &Model, preset: Preset) {
    *slot(&model.egui_ctx()).lock().unwrap() = Some(preset);
    model.go(crate::Screen::Sessions, None);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum RunAs {
    #[default]
    Session,
    Worker,
    Crew,
}

/// How a start went: the dispatch sent, or the route item and why it waits
/// when no host could take it.
#[derive(Clone, Debug, PartialEq)]
enum Reply {
    Sent(String),
    Routed(String, Option<String>),
}

type ReplySlot = Arc<Mutex<Option<Result<Reply, String>>>>;

/// What Start sends.
#[derive(Clone, Debug, PartialEq)]
enum Outgoing {
    /// Auto: the router picks the host, harness and model.
    Route {
        request: Box<kls_router::request::Request>,
        event: serde_json::Value,
    },
    /// A native session picked under Resume.
    Adopt(AdoptRequest),
    Harness(HarnessRequest),
    Start {
        node_id: String,
        spec: Box<DispatchSpec>,
        fields: Box<StartFields>,
        origin: Origin,
    },
}

#[derive(Default)]
pub(super) struct NewSession {
    /// Sets one opening of the dialog apart from the next.
    serial: u64,
    node_id: String,
    cwd: String,
    prompt: String,
    provider: String,
    model: String,
    run: RunAs,
    /// The agent profile of a session or worker.
    agent: String,
    crew: String,
    /// "" is the host's own default (a start from Fleet).
    mode: String,
    /// belai or a third-party harness (harnesses.md).
    picker: AgentPicker,
    /// Extra trusted directories.
    dirs: Vec<String>,
    workspace: String,
    effort: String,
    git_sync: Option<bool>,
    ask: Option<bool>,
    stay: bool,
    /// Minutes a staying worker waits for work ("" = host default).
    stay_idle_min: String,
    fill: bool,
    /// `owner/name` or `owner/name@branch` the host clones first. Under Auto
    /// the repository the router looks for.
    clone: String,
    /// Stored MCP bindings picked for this dispatch, by (server, key).
    mcp: Vec<(String, String)>,
    /// #52: scripted answers (belai `-answers` JSON).
    answers: String,
    /// #51: harness gates switched on (tighten only); commit mode "" = host.
    gate_on: Vec<String>,
    commit_mode: String,
    /// #53: files and images on a session's first prompt.
    attach: AttachBox,
    /// The host page it was opened from.
    host: Option<Preset>,
    /// The preset picked, and the name of one being saved.
    preset_id: String,
    preset_name: Option<String>,
    /// The chosen harness's launch options (`harness::options`), by key:
    /// the text of each, the switches on, and the text-or-file ones set to
    /// File. They belong to `opts_of` and go when another is picked.
    opt_text: BTreeMap<String, String>,
    opt_on: BTreeSet<String>,
    opt_file: BTreeSet<String>,
    opts_of: String,
    /// Lines applied after start, before hand-off (a control or a prompt
    /// each).
    after_start: String,
    /// belai: guardrails off after start, where the host allows it.
    guardrails_off: bool,
    /// The rail lists what the node found but cannot start.
    show_unavailable: bool,

    /// Dispatch sent; waiting for its outcome ("" until its id is known).
    sent: Option<String>,
    /// Why the last attempt could not be sent.
    error: Option<String>,
    /// An Auto start's route item ("" while it is being submitted).
    route_item: Option<String>,
    /// Why an Auto start waits: nothing could take it yet.
    route_note: Option<String>,
    /// Where the running attempt answers. Each attempt has its own, so a
    /// late answer never lands in another attempt or dialog.
    reply: ReplySlot,
}

/// What the dialog shows.
#[derive(Clone, Debug, PartialEq)]
enum Phase {
    Form,
    /// The steps done so far.
    Going(usize),
    Waiting(String),
    Failed(Box<Dispatch>),
    /// It runs, but the host named no session to open.
    Started,
}

const WITHOUT_BELAI: &str =
    "belai is not running here, so prompts are not screened and there is no belai sandbox.";

/// Under a local model whose server is on and offered to belai hosts.
const LOCAL_ON: &str = "A local model, served by Keleustes.";
/// Under a local model that is off.
const LOCAL_OFF: &str =
    "A local model that is off: starting the session starts its server and offers it to the host.";

/// What the form is drawn from.
struct Facts<'a> {
    rows: Vec<NodeRow>,
    /// The nodes that can take a session now.
    usable: Vec<&'a Node>,
    /// The chosen one.
    node: Option<&'a Node>,
    harnesses: Vec<HarnessInfo>,
    ctx: &'a HarnessCtx,
}

impl<'a> Facts<'a> {
    fn new(n: &NewSession, data: &'a ListData, ctx: &'a HarnessCtx) -> Self {
        let rows = harness_picker::node_rows(&data.nodes, &data.online, now_ms());
        let usable: Vec<&Node> = rows
            .iter()
            .filter(|r| r.usable)
            .filter_map(|r| data.nodes.iter().find(|x| x.id == r.id))
            .collect();
        let node = usable.iter().find(|x| x.id == n.node_id).copied();
        let mut harnesses = node.map(|x| x.host.harnesses.clone()).unwrap_or_default();
        kls_core::harness::apply_startup(&mut harnesses, &n.node_id, &ctx.startup);
        Self {
            rows,
            usable,
            node,
            harnesses,
            ctx,
        }
    }

    /// The chosen node is Keleustes's own: harness sessions and no more.
    fn without_belai(&self) -> bool {
        self.node.is_some_and(|n| n.host.capabilities.harness_only)
    }

    /// What the chosen node offers, or under Auto what any of them does.
    fn offered(&self, of: impl Fn(&Node) -> &Vec<String>) -> Vec<String> {
        let from: &[&Node] = self.node.as_slice();
        let from = if from.is_empty() { &self.usable } else { from };
        let mut out: Vec<String> = Vec::new();
        for v in from.iter().flat_map(|n| of(n)) {
            if !out.contains(v) {
                out.push(v.clone());
            }
        }
        out
    }

    /// What the host advertises for `provider`; for the host default (""),
    /// what it advertises for any provider.
    fn advertised(&self, provider: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let caps = self.node.map(|x| &x.host.capabilities);
        let lists = caps.iter().flat_map(|c| c.models.iter());
        for m in lists.filter(|m| provider.is_empty() || m.provider == provider) {
            for v in &m.models {
                if !out.contains(v) {
                    out.push(v.clone());
                }
            }
        }
        out
    }

    /// The models the Model field offers: the host's for `provider`, then
    /// every local model (Local models), which runs on its own provider.
    fn models(&self, provider: &str) -> Vec<String> {
        let mut out = self.advertised(provider);
        for l in &self.ctx.local_models {
            if !out.contains(&l.model) {
                out.push(l.model.clone());
            }
        }
        out
    }

    /// The local model `model` names, when the host does not offer it under
    /// `provider` itself.
    fn local(&self, provider: &str, model: &str) -> Option<&SessionModel> {
        if model.is_empty() || self.advertised(provider).iter().any(|m| m == model) {
            return None;
        }
        self.ctx.local_models.iter().find(|l| l.model == model)
    }
}

impl NewSession {
    pub(super) fn open() -> Self {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        Self {
            serial: SERIAL.fetch_add(1, Ordering::Relaxed),
            mode: "agent".into(),
            ..Default::default()
        }
    }

    /// Opened by a host's Dispatch, which has always left the mode to the
    /// host.
    fn on_host(p: Preset) -> Self {
        Self {
            node_id: p.node_id.clone(),
            cwd: p.cwd.clone(),
            mode: String::new(),
            host: Some(p),
            ..Self::open()
        }
    }

    /// A node without belai runs a harness session: picks one it can start.
    fn fit(&mut self, data: &ListData) {
        let node = data.nodes.iter().find(|n| n.id == self.node_id);
        let Some(n) = node.filter(|n| n.host.capabilities.harness_only) else {
            return;
        };
        self.run = RunAs::Session;
        if self.picker.harness.is_none() {
            let first = n.host.harnesses.iter().find(|h| h.launchable());
            self.picker.harness = first.map(|h| h.id.clone());
        }
    }

    /// The router picks the host.
    fn auto(&self) -> bool {
        self.node_id == AUTO_NODE
    }

    /// A harness is chosen, and counts: under Auto the router picks it.
    fn harness(&self) -> Option<&str> {
        self.picker.harness.as_deref().filter(|_| !self.auto())
    }

    fn kind(&self) -> &'static str {
        match self.run {
            RunAs::Session => "session",
            RunAs::Worker => "worker",
            RunAs::Crew => "crew",
        }
    }

    /// What it becomes: the router runs a profile as a worker.
    fn becomes(&self) -> &'static str {
        if self.auto() && self.run == RunAs::Session && !self.agent.trim().is_empty() {
            "worker"
        } else if self.harness().is_some() {
            "session"
        } else {
            self.kind()
        }
    }

    /// Files ride on the first prompt of a belai session on a chosen host.
    fn takes_files(&self) -> bool {
        !self.auto() && self.harness().is_none() && self.run == RunAs::Session
    }

    /// What an Auto start asks the router for.
    fn route_request(&self) -> kls_router::request::Request {
        let spec = self.spec();
        let clone = self.clone.trim();
        kls_router::request::Request {
            prompt: spec.prompt,
            repo: clone.split('@').next().unwrap_or_default().to_string(),
            cwd: spec.cwd,
            dispatch: spec.kind,
            agent: spec.agent,
            crew: spec.crew,
            mode: spec.mode,
            provider: spec.provider,
            model: spec.model,
            ..Default::default()
        }
    }

    /// The dispatch the dialog sends (start fields go on in core). The
    /// profile of a crew and the crew of a session are not in view, so they
    /// are not sent.
    fn spec(&self) -> DispatchSpec {
        let crew = self.run == RunAs::Crew;
        let only = |on: bool, s: &str| if on { s.trim() } else { "" }.to_string();
        DispatchSpec {
            kind: self.kind().into(),
            cwd: self.cwd.trim().to_string(),
            prompt: self.prompt.trim().to_string(),
            provider: self.provider.clone(),
            model: self.model.trim().to_string(),
            agent: only(!crew, &self.agent),
            crew: only(crew, &self.crew),
            mode: self.mode.clone(),
            // The label Fleet's dispatches carry.
            trigger: self.host.as_ref().map(|h| Trigger {
                source: "console".into(),
                subject: h.origin.surface.clone(),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    /// The start fields that fit the kind; the rest are left out.
    fn fields(&self, bindings: &[McpBinding]) -> Result<StartFields, String> {
        let kind = self.kind();
        let mut f = StartFields {
            effort: self.effort.clone(),
            ask: self.ask,
            mcp: bindings
                .iter()
                .filter(|b| self.mcp.contains(&(b.server.clone(), b.key.clone())))
                .cloned()
                .collect(),
            ..Default::default()
        };
        if self.run == RunAs::Session {
            f.dirs = self.extra_dirs();
            f.workspace = self.workspace.trim().to_string();
            f.git_sync = self.git_sync;
            f.answers_json = self.answers.trim().to_string();
            f.after_start = self.belai_after_start();
            f.attachments = self.attach.list();
            for (k, v, _) in GATES {
                if self.gate_on.iter().any(|g| g == k) {
                    f.gates.insert(k.into(), v.into());
                }
            }
            if !self.commit_mode.is_empty() {
                f.gates
                    .insert("commit_mode".into(), self.commit_mode.clone());
            }
        } else {
            f.stay = self.stay;
            if self.stay && !self.stay_idle_min.trim().is_empty() {
                let m: u32 = self
                    .stay_idle_min
                    .trim()
                    .parse()
                    .map_err(|_| "idle wait is a number of minutes".to_string())?;
                f.stay_idle_max_s = m.saturating_mul(60);
            }
            f.fill = self.run == RunAs::Crew && self.fill;
            let c = self.clone.trim();
            if !c.is_empty() {
                let mut cfg = serde_json::Map::new();
                cfg.insert("clone".into(), c.into());
                f.clone = StartFields::from_config(&cfg)?.clone;
            }
        }
        f.validate(kind)?;
        Ok(f)
    }

    /// The extra directories; the main one is not extra.
    fn extra_dirs(&self) -> Vec<String> {
        self.dirs
            .iter()
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty() && d != self.cwd.trim())
            .collect()
    }

    /// The ended sessions of the chosen harness in this directory.
    fn resumable(&self, ctx: &HarnessCtx) -> Vec<Resumable> {
        let Some(h) = self.harness() else {
            return Vec::new();
        };
        let here = |r: &&(String, String, String, String, String)| {
            r.0 == self.node_id && r.1 == h && r.2 == self.cwd.trim()
        };
        ctx.resumable
            .iter()
            .filter(here)
            .map(|r| Resumable {
                id: r.3.clone(),
                title: r.4.clone(),
                native_key: ctx
                    .native_keys
                    .iter()
                    .find(|k| k.0 == r.0 && k.1 == r.1 && k.2 == r.3)
                    .map(|k| k.3.clone()),
            })
            .collect()
    }

    /// A native session is picked under Resume. It goes on as it is: no
    /// task, mode, model or key is sent with it.
    fn adopts(&self, ctx: &HarnessCtx) -> Option<String> {
        let id = self.picker.resume.trim();
        let all = self.resumable(ctx);
        all.into_iter().find(|r| r.id == id)?.native_key
    }

    fn outgoing(&self, ctx: &HarnessCtx) -> Result<Outgoing, String> {
        if self.auto() {
            let request = self.route_request();
            let mut event = serde_json::json!({
                "source": "console", "prompt": request.prompt, "cwd": request.cwd,
                "repo": request.repo,
            });
            if let Some(h) = &self.host {
                event["surface"] = h.origin.surface.clone().into();
            }
            return Ok(Outgoing::Route {
                request: Box::new(request),
                event,
            });
        }
        if self.harness().is_some()
            && let Some(mut req) = self.picker.request(&self.node_id, &self.cwd, &self.prompt)
        {
            if let Some(key) = self.adopts(ctx) {
                return Ok(Outgoing::Adopt(AdoptRequest {
                    node_id: req.node_id,
                    key,
                    action: "resume".into(),
                    actor: "owner".into(),
                    ..Default::default()
                }));
            }
            req.options = self.harness_options();
            req.after_start = self.after_start.trim().to_string();
            // Picked in another directory, so no longer in view.
            if !self.resumable(ctx).iter().any(|r| r.id == req.resume) {
                req.resume.clear();
            }
            return Ok(Outgoing::Harness(req));
        }
        Ok(Outgoing::Start {
            node_id: self.node_id.clone(),
            spec: Box::new(self.spec()),
            fields: Box::new(self.fields(&ctx.mcp)?),
            origin: match &self.host {
                Some(h) => h.origin.clone(),
                None => new_session_origin(),
            },
        })
    }

    /// Back to the form with everything kept. The route item goes too: its
    /// failed dispatch would be found again.
    fn edit(&mut self) {
        self.sent = None;
        self.route_item = None;
        self.route_note = None;
    }

    /// Starts an attempt: what to send and where its answer goes. `None`
    /// while one is under way, or with `error` set when it cannot be sent.
    fn attempt(&mut self, ctx: &HarnessCtx) -> Option<(Outgoing, ReplySlot)> {
        if self.sent.is_some() || self.route_item.is_some() {
            return None;
        }
        match self.outgoing(ctx) {
            Err(e) => {
                self.error = Some(e);
                None
            }
            Ok(out) => {
                self.error = None;
                self.route_note = None;
                if matches!(out, Outgoing::Route { .. }) {
                    self.route_item = Some(String::new());
                } else {
                    self.sent = Some(String::new());
                }
                self.reply = Arc::default();
                Some((out, self.reply.clone()))
            }
        }
    }

    /// Sends a failed start again, as it is in the form.
    fn retry(&mut self, ctx: &HarnessCtx) -> Option<(Outgoing, ReplySlot)> {
        self.edit();
        self.attempt(ctx)
    }

    /// Takes the attempt's answer, and finds the dispatch the router sent.
    fn settle(&mut self, ds: &[Dispatch]) {
        match self.reply.lock().unwrap().take() {
            None => {}
            Some(Ok(Reply::Sent(id))) => self.sent = Some(id),
            Some(Ok(Reply::Routed(item, waits))) => {
                self.route_item = Some(item);
                self.route_note = waits;
            }
            Some(Err(e)) => {
                self.sent = None;
                self.route_item = None;
                self.error = Some(e);
            }
        }
        if self.sent.is_none()
            && self.route_note.is_none()
            && let Some(item) = self.route_item.as_deref().filter(|i| !i.is_empty())
            && let Some(d) = dispatch_of_route(ds, item)
        {
            self.sent = Some(d.id.clone());
        }
    }

    fn phase(&self, ds: &[Dispatch]) -> Phase {
        let before = usize::from(self.auto());
        let Some(id) = &self.sent else {
            return match (&self.route_note, &self.route_item) {
                (Some(why), _) => Phase::Waiting(why.clone()),
                (None, Some(_)) => Phase::Going(0),
                (None, None) => Phase::Form,
            };
        };
        let Some(d) = ds.iter().find(|d| d.id == *id) else {
            return Phase::Going(before);
        };
        match d.status.as_str() {
            "failed" => Phase::Failed(Box::new(d.clone())),
            "queued" => Phase::Going(before),
            "started" if d.session_id.is_empty() => Phase::Started,
            _ => Phase::Going(before + 2),
        }
    }

    /// What is missing before it can start.
    fn need(&self, f: &Facts<'_>) -> Option<String> {
        if self.auto() {
            let empty = self.prompt.trim().is_empty()
                && (self.run == RunAs::Crew || self.agent.trim().is_empty())
                && (self.run != RunAs::Crew || self.crew.trim().is_empty());
            if empty {
                return Some("Write a task, or choose a profile or crew.".into());
            }
        } else if f.node.is_none() {
            let row = f.rows.iter().find(|r| r.id == self.node_id);
            return Some(match row.and_then(|r| Some((r, r.reason.as_ref()?))) {
                Some((r, why)) => format!("{} cannot take a session: {why}.", r.name),
                None => "Choose a node to start.".into(),
            });
        } else if self.cwd.trim().is_empty() {
            return Some("Choose a directory to start.".into());
        }
        if let Some(h) = self.harness() {
            let known = f.harnesses.iter().any(|x| x.id == h && x.launchable());
            if !known {
                return Some(format!("This node cannot start {h}. Choose an agent."));
            }
            if self.adopts(f.ctx).is_some() {
                return None;
            }
            return self.launch(f).error.map(|e| format!("{e}."));
        }
        match self.run {
            RunAs::Worker if self.agent.trim().is_empty() => {
                return Some("Choose a profile for the worker.".into());
            }
            RunAs::Crew if self.crew.trim().is_empty() => {
                return Some("Choose a crew to start.".into());
            }
            _ => {}
        }
        if self.auto() {
            return None;
        }
        if self.takes_files() {
            if self.attach.storing() {
                return Some("Adding the file.".into());
            }
            if self.prompt.trim().is_empty() && !self.attach.list().is_empty() {
                return Some("Attached files need a task.".into());
            }
        }
        self.fields(&f.ctx.mcp)
            .err()
            .map(|e| format!("{}.", sentence(&e)))
    }

    /// "Worker reviewer on build-box".
    fn target(&self, f: &Facts<'_>) -> String {
        let who = if let Some(h) = self.harness() {
            let found = f.harnesses.iter().find(|x| x.id == h);
            found.map_or(h, |x| x.name.as_str()).to_string()
        } else {
            let (agent, crew) = (self.agent.trim(), self.crew.trim());
            match (self.becomes(), agent) {
                ("crew", _) => format!("Crew {crew}"),
                ("worker", a) => format!("Worker {a}"),
                (_, "") if self.auto() => "It".into(),
                (_, "") => "belai".into(),
                (_, a) => format!("belai as {a}"),
            }
        };
        let at = match f.rows.iter().find(|r| r.id == self.node_id) {
            Some(r) => r.name.as_str(),
            None if self.auto() => "the best host",
            None => "the host",
        };
        format!("{who} on {at}")
    }

    /// The footer of a form that is ready.
    fn summary(&self, f: &Facts<'_>) -> String {
        let target = self.target(f);
        if self.auto() && target.starts_with("It ") {
            return "The router picks the host, agent and model.".into();
        }
        if self.adopts(f.ctx).is_some() {
            return format!("{target} · continues the session");
        }
        let mode = match self.harness() {
            Some(_) => &self.picker.mode,
            None => &self.mode,
        };
        let mode = if mode.is_empty() { "default" } else { mode };
        format!("{target} · {} mode", mode.replace('_', " "))
    }

    /// The chosen harness's launch options as `HarnessRequest.options`
    /// takes them; unset ones are left out.
    fn harness_options(&self) -> BTreeMap<String, serde_json::Value> {
        use kls_core::harness::options::Kind;
        let Some(h) = self.harness() else {
            return BTreeMap::new();
        };
        let mut out = BTreeMap::new();
        for o in kls_core::harness::options::of(h) {
            let text = self.opt_text.get(&o.key).map(|t| t.trim()).unwrap_or("");
            let v = match o.kind {
                Kind::Switch if self.opt_on.contains(&o.key) => serde_json::Value::Bool(true),
                Kind::Switch => continue,
                _ if text.is_empty() => continue,
                Kind::TextOrFile if self.opt_file.contains(&o.key) => {
                    serde_json::json!({ "file": text })
                }
                Kind::TextOrFile => serde_json::json!({ "text": text }),
                _ => text.into(),
            };
            out.insert(o.key.clone(), v);
        }
        out
    }

    /// Options belong to one harness: picking another starts them afresh.
    fn sync_options(&mut self) {
        let now = self.harness().unwrap_or_default().to_string();
        if self.opts_of != now {
            self.opt_text.clear();
            self.opt_on.clear();
            self.opt_file.clear();
            self.opts_of = now;
        }
    }

    /// What a belai session applies after start: guardrails off first,
    /// where asked, then the person's lines.
    fn belai_after_start(&self) -> String {
        let mut lines = Vec::new();
        if self.guardrails_off {
            lines.push(GUARDRAILS_OFF.to_string());
        }
        let own = self.after_start.trim();
        if !own.is_empty() {
            lines.push(own.to_string());
        }
        lines.join("\n")
    }

    fn preset_fields(&self) -> PresetFields {
        PresetFields {
            run: self.run,
            agent: self.agent.clone(),
            crew: self.crew.clone(),
            mode: self.mode.clone(),
            provider: self.provider.clone(),
            model: self.model.clone(),
            harness: self.picker.harness.clone(),
            harness_mode: self.picker.mode.clone(),
            harness_model: self.picker.model.clone(),
            harness_run: self.picker.run.clone(),
            dirs: self.extra_dirs(),
            workspace: self.workspace.clone(),
            effort: self.effort.clone(),
            git_sync: self.git_sync,
            ask: self.ask,
            stay: self.stay,
            stay_idle_min: self.stay_idle_min.clone(),
            fill: self.fill,
            clone: self.clone.clone(),
            mcp: self.mcp.clone(),
            answers: self.answers.clone(),
            gate_on: self.gate_on.clone(),
            commit_mode: self.commit_mode.clone(),
            opt_text: self
                .opt_text
                .iter()
                .filter(|(_, v)| !v.trim().is_empty())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            opt_on: self.opt_on.clone(),
            opt_file: self.opt_file.clone(),
            after_start: self.after_start.clone(),
            guardrails_off: self.guardrails_off,
        }
    }

    /// Loads a preset into the form; the task, node and directory stay.
    fn apply_preset(&mut self, p: PresetFields) {
        self.run = p.run;
        self.agent = p.agent;
        self.crew = p.crew;
        self.mode = p.mode;
        self.provider = p.provider;
        self.model = p.model;
        self.picker = AgentPicker {
            harness: p.harness,
            mode: p.harness_mode,
            model: p.harness_model,
            run: p.harness_run,
            ..Default::default()
        };
        self.dirs = p.dirs;
        self.workspace = p.workspace;
        self.effort = p.effort;
        self.git_sync = p.git_sync;
        self.ask = p.ask;
        self.stay = p.stay;
        self.stay_idle_min = p.stay_idle_min;
        self.fill = p.fill;
        self.clone = p.clone;
        self.mcp = p.mcp;
        self.answers = p.answers;
        self.gate_on = p.gate_on;
        self.commit_mode = p.commit_mode;
        self.opt_text = p.opt_text;
        self.opt_on = p.opt_on;
        self.opt_file = p.opt_file;
        self.opts_of = self.picker.harness.clone().unwrap_or_default();
        self.after_start = p.after_start;
        self.guardrails_off = p.guardrails_off;
    }

    /// Presets to load, and naming one to save.
    fn presets_ui(&mut self, ui: &mut Ui, model: &Model, f: &Facts<'_>) {
        if let Some(name) = self.preset_name.as_mut() {
            let wrong = kls_core::sessions::presets::check_name(name).err();
            let mut save = false;
            let mut cancel = false;
            field::bar(ui, |ui| {
                field::in_bar(ui, 280.0, |ui| {
                    Field::new("Preset name")
                        .hint("Review on dakwara")
                        .help("The agent and its options are kept; the task and directory are not.")
                        .text(ui, name);
                });
                save = go_button(ui, "Save preset", wrong.is_none()).clicked();
                cancel = plain_button(ui, "Cancel", true).clicked();
            });
            if cancel {
                self.preset_name = None;
            } else if save {
                let name = name.clone();
                let fields = serde_json::to_value(self.preset_fields()).unwrap_or_default();
                let harness = self.harness().unwrap_or_default().to_string();
                let node = f.node.map(|n| n.id.clone());
                self.preset_name = None;
                model.act(move |m| async move {
                    let o = new_session_origin();
                    kls_core::sessions::presets::save(
                        m.core(),
                        &name,
                        &harness,
                        node.as_deref(),
                        &fields,
                        &o,
                    )
                    .await?;
                    Ok(Some(Notice::Info(format!("Saved the preset {name}"))))
                });
            }
            return;
        }
        let presets = &f.ctx.presets;
        if presets.is_empty() {
            return;
        }
        let mut all = vec![(String::new(), "None".to_string())];
        all.extend(presets.iter().map(|p| {
            let who = if p.harness.is_empty() {
                "belai"
            } else {
                &p.harness
            };
            (p.id.clone(), format!("{} · {who}", p.name))
        }));
        let mut picked = self.preset_id.clone();
        let r = Field::new("Preset")
            .help("Fills in the agent and its options.")
            .width(360.0)
            .select(ui, &mut picked, &all);
        if r.changed() {
            self.preset_id = picked.clone();
            if let Some(p) = presets.iter().find(|p| p.id == picked)
                && let Ok(fields) = serde_json::from_str::<PresetFields>(&p.fields_json)
            {
                self.apply_preset(fields);
            }
        }
        if let Some(picked) = presets.iter().find(|p| p.id == self.preset_id) {
            let p = palette(ui.ctx());
            if kit::link(ui, &icons::label(icons::TRASH, "Delete preset"), p.muted).clicked() {
                let (id, name) = (self.preset_id.clone(), picked.name.clone());
                self.preset_id.clear();
                model.act(move |m| async move {
                    kls_core::sessions::presets::delete(m.core(), &id, &new_session_origin())
                        .await?;
                    Ok(Some(Notice::Info(format!("Deleted the preset {name}"))))
                });
            }
        }
    }

    /// Back to what the host does by itself; the task, node and directory
    /// stay.
    fn reset_options(&mut self) {
        *self = Self {
            serial: self.serial,
            node_id: std::mem::take(&mut self.node_id),
            cwd: std::mem::take(&mut self.cwd),
            prompt: std::mem::take(&mut self.prompt),
            picker: AgentPicker {
                harness: self.picker.harness.take(),
                ..Default::default()
            },
            mode: if self.host.is_some() {
                String::new()
            } else {
                "agent".into()
            },
            host: self.host.take(),
            attach: std::mem::take(&mut self.attach),
            show_unavailable: self.show_unavailable,
            ..Default::default()
        };
        self.opts_of = self.harness().unwrap_or_default().to_string();
    }

    /// What Start will do, for the launch plan: the command or request,
    /// what is applied after start, and why it cannot be planned.
    fn launch(&self, f: &Facts<'_>) -> Launch {
        if let Some(h) = self
            .harness()
            .and_then(|h| f.harnesses.iter().find(|x| x.id == h))
        {
            let req = self
                .picker
                .request(&self.node_id, &self.cwd, &self.prompt)
                .map(|mut r| {
                    r.options = self.harness_options();
                    r.after_start = self.after_start.clone();
                    r
                })
                .unwrap_or_default();
            let bin = std::path::Path::new(&h.path)
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| !n.is_empty())
                .unwrap_or(&h.id)
                .to_string();
            return match kls_core::harness::launch_plan(&req, h) {
                Ok(p) => {
                    let mut lines = Vec::new();
                    if !self.picker.mode.is_empty() {
                        lines.push(format!("mode {}", self.picker.mode));
                    }
                    if !req.model.is_empty() {
                        lines.push(format!("--model {}", req.model));
                    }
                    let set = req.options.len();
                    lines.extend(shell_words(&p.args));
                    let mut cmd = bin.clone();
                    if p.json {
                        cmd.push_str("  (JSON mode)");
                    }
                    for l in &lines {
                        cmd.push_str(" \\\n  ");
                        cmd.push_str(l);
                    }
                    Launch {
                        cmd,
                        note: format!(
                            "Keleustes starts {} with these, after the node's own flags for the mode.",
                            h.name
                        ),
                        set: set
                            + usize::from(!req.model.is_empty())
                            + usize::from(!self.picker.mode.is_empty()),
                        after: p.after_start,
                        json: p.json,
                        error: None,
                    }
                }
                Err(e) => Launch {
                    cmd: bin,
                    error: Some(sentence(&e)),
                    ..Default::default()
                },
            };
        }
        let mut lines = Vec::new();
        let mut kv = |k: &str, v: &str| {
            if !v.trim().is_empty() {
                lines.push(format!("{k}={}", v.trim()));
            }
        };
        kv(
            "run_as",
            if self.run == RunAs::Session {
                ""
            } else {
                self.kind()
            },
        );
        // Agent is the dialog's own default; Fleet's leaves it to the host.
        kv("mode", if self.mode == "agent" { "" } else { &self.mode });
        kv("provider", &self.provider);
        kv("model", &self.model);
        kv(
            "profile",
            if self.run == RunAs::Crew {
                &self.crew
            } else {
                &self.agent
            },
        );
        kv("effort", &self.effort);
        let on_off = |v: Option<bool>| match v {
            Some(true) => "on",
            Some(false) => "off",
            None => "",
        };
        kv("ask", on_off(self.ask));
        if self.run == RunAs::Session {
            kv("git_sync", on_off(self.git_sync));
            kv("workspace", &self.workspace);
            kv("commit_mode", &self.commit_mode);
            for (k, v, _) in GATES {
                if self.gate_on.iter().any(|g| g == k) {
                    kv(k, v);
                }
            }
            kv("dirs", &self.extra_dirs().join(","));
        } else {
            kv("clone", &self.clone);
            kv("stay", if self.stay { "on" } else { "" });
        }
        kv(
            "mcp",
            &self
                .mcp
                .iter()
                .map(|(s, k)| format!("{s}:{k}"))
                .collect::<Vec<_>>()
                .join(","),
        );
        let after = match kls_core::sessions::handoff::steps_of(&self.belai_after_start()) {
            Ok(s) => s.iter().map(|s| s.label()).collect(),
            Err(e) => {
                return Launch {
                    error: Some(sentence(&e)),
                    ..Default::default()
                };
            }
        };
        let node = f.node.map_or("the node", |n| n.name.as_str());
        let set = lines.len();
        Launch {
            cmd: format!(
                "belai rc · {node}\nPOST /sessions\n{}",
                if lines.is_empty() {
                    "host defaults".to_string()
                } else {
                    lines.join("\n")
                }
            ),
            note: "Sent to belai rc on the node as the session request.".into(),
            set,
            after: if self.run == RunAs::Session {
                after
            } else {
                Vec::new()
            },
            json: false,
            error: None,
        }
    }

    // ---- form ----------------------------------------------------------------

    /// The three columns: agents, the form, the launch plan. Narrower, the
    /// plan goes under the form, then the agents become a list above it.
    fn panes_ui(&mut self, d: &mut Parts<'_>, model: &Model, f: &Facts<'_>) {
        let opened = d.opened;
        let w = d.ui().available_width();
        let rail = !self.auto() && w >= NARROW;
        if w >= WIDE {
            let widths = [Some(RAIL_W), None, Some(PLAN_W)];
            let widths = if rail { &widths[..] } else { &widths[1..] };
            d.panes(widths, &[widths.len() - 1], |ui, i| match (rail, i) {
                (true, 0) => self.rail_ui(ui, f),
                (true, 1) | (false, 0) => self.form_ui(ui, model, f, opened),
                _ => self.plan_ui(ui, f),
            });
        } else if rail {
            d.panes(&[Some(RAIL_W), None], &[], |ui, i| {
                if i == 0 {
                    self.rail_ui(ui, f);
                } else {
                    self.form_ui(ui, model, f, opened);
                    self.plan_ui(ui, f);
                }
            });
        } else {
            d.body(|ui| {
                if !self.auto() {
                    self.rail_ui(ui, f);
                }
                self.form_ui(ui, model, f, opened);
                self.plan_ui(ui, f);
            });
        }
    }

    fn rail_ui(&mut self, ui: &mut Ui, f: &Facts<'_>) {
        if self.auto() {
            return;
        }
        let version = f.node.map_or("", |x| x.host.belai_version.as_str());
        let belai = (!f.without_belai()).then_some(version);
        let node = f.node.map_or("this node", |n| n.name.as_str());
        let mut show = self.show_unavailable;
        self.picker
            .rail_ui(ui, node, belai, &f.harnesses, &mut show);
        self.show_unavailable = show;
    }

    fn form_ui(&mut self, ui: &mut Ui, model: &Model, f: &Facts<'_>, opened: bool) {
        self.sync_options();
        let adopts = self.adopts(f.ctx).is_some();
        if !self.auto() {
            self.presets_ui(ui, model, f);
        }
        let files = self.takes_files();
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            let Self { prompt, attach, .. } = self;
            Field::new("Task")
                .hint("What should the agent do?")
                .disabled_if(
                    adopts,
                    "Nothing is sent with a session that goes on as it is. Write to it once it opens.",
                )
                .focus(opened)
                .area_with(ui, prompt, 3, |ui, _| {
                    if files {
                        attach.bar(ui);
                    }
                });
            if files {
                attach.ui(ui, model, SURFACE);
            }
        });
        self.place_ui(ui, f);
        if self.auto() {
            self.run_ui(ui, f);
            self.model_ui(ui, f);
            Field::new("Repository")
                .optional()
                .mono()
                .hint("owner/name")
                .help("The router looks for a host that has it or can clone it. A branch is not used.")
                .text(ui, &mut self.clone);
            return;
        }
        let info = self
            .harness()
            .and_then(|h| f.harnesses.iter().find(|x| x.id == h))
            .cloned();
        match info {
            Some(h) => self.harness_form(ui, f, &h, adopts),
            None => self.belai_form(ui, f),
        }
    }

    fn harness_form(&mut self, ui: &mut Ui, f: &Facts<'_>, h: &HarnessInfo, adopts: bool) {
        let resumable = self.resumable(f.ctx);
        kit::section(
            ui,
            icons::TERMINAL_WINDOW,
            "Session",
            false,
            |_| {},
            |ui| {
                ui.spacing_mut().item_spacing.y = GAP;
                self.picker
                    .options_ui(ui, &f.harnesses, &f.ctx.policy, &f.ctx.keys, &resumable);
                if f.without_belai() {
                    help_line(ui, WITHOUT_BELAI, palette(ui.ctx()).muted);
                }
            },
        );
        if adopts {
            return;
        }
        let json = kls_core::harness::runs_json(&self.picker.run, h);
        let opts = kls_core::harness::options::of(&h.id);
        let mut sections: Vec<&str> = Vec::new();
        for o in opts {
            if !sections.contains(&o.section.as_str()) {
                sections.push(&o.section);
            }
        }
        for s in sections {
            let here: Vec<&'static kls_core::harness::options::Opt> =
                opts.iter().filter(|o| o.section == s).collect();
            kit::section(
                ui,
                icons::SLIDERS,
                s,
                false,
                |_| {},
                |ui| {
                    ui.spacing_mut().item_spacing.y = GAP;
                    self.catalog_ui(ui, &here, json);
                },
            );
        }
        if opts.is_empty() {
            help_line(
                ui,
                &format!("Keleustes knows no launch options of {} yet.", h.name),
                palette(ui.ctx()).muted,
            );
        }
        self.after_start_ui(ui, json, true);
    }

    /// The catalog's options, two to a row; long ones take the row.
    fn catalog_ui(
        &mut self,
        ui: &mut Ui,
        opts: &[&'static kls_core::harness::options::Opt],
        json: bool,
    ) {
        use kls_core::harness::options::Kind;
        let wide = |o: &kls_core::harness::options::Opt| o.kind == Kind::TextOrFile;
        let mut i = 0;
        while i < opts.len() {
            if wide(opts[i]) || i + 1 >= opts.len() || wide(opts[i + 1]) {
                self.option_ui(ui, opts[i], json);
                i += 1;
            } else {
                let pair = [opts[i], opts[i + 1]];
                field::row(ui, 240.0, 2, |ui, j| self.option_ui(ui, pair[j], json));
                i += 2;
            }
        }
    }

    fn option_ui(&mut self, ui: &mut Ui, o: &'static kls_core::harness::options::Opt, json: bool) {
        use kls_core::harness::options::Kind;
        let file = self.opt_file.contains(&o.key);
        let template = if file && !o.file_flag.is_empty() {
            &o.file_flag
        } else {
            &o.flag
        };
        let flag = template
            .iter()
            .filter(|a| !a.contains("{value}") || a.len() > "{value}".len())
            .map(|a| a.replace("{value}", "…"))
            .collect::<Vec<_>>()
            .join(" ");
        let why = if !o.blocked.is_empty() {
            Some(o.blocked.clone())
        } else if json && !o.json_ok {
            Some("JSON mode cannot pass it. Run it in a terminal to set it.".to_string())
        } else {
            None
        };
        let field = Field::new(&o.label)
            .salt(("harness_opt", &o.key))
            .tag("launch")
            .flag(&flag)
            .hint(o.placeholder.clone())
            .help(o.help.clone());
        let field = match why {
            Some(w) => field.disabled(w),
            None => field,
        };
        match o.kind {
            Kind::Switch => {
                let mut on = self.opt_on.contains(&o.key);
                if field.switch(ui, &mut on).changed() {
                    if on {
                        self.opt_on.insert(o.key.clone());
                    } else {
                        self.opt_on.remove(&o.key);
                    }
                }
            }
            Kind::Select => {
                let mut all = vec![(String::new(), "Harness default".to_string())];
                all.extend(o.values.iter().map(|v| (v.clone(), v.clone())));
                let v = self.opt_text.entry(o.key.clone()).or_default();
                field.select(ui, v, &all);
            }
            Kind::Text | Kind::List => {
                let v = self.opt_text.entry(o.key.clone()).or_default();
                field.mono().text(ui, v);
            }
            Kind::TextOrFile => {
                let mut file = file;
                let v = self.opt_text.entry(o.key.clone()).or_default();
                field.text_or_file(ui, &mut file, v, 2, "~/prompts/house-rules.md");
                if file {
                    self.opt_file.insert(o.key.clone());
                } else {
                    self.opt_file.remove(&o.key);
                }
            }
        }
    }

    /// "Send before hand-off": lines applied once the session runs.
    fn after_start_ui(&mut self, ui: &mut Ui, json: bool, harness: bool) {
        kit::section(
            ui,
            icons::HOURGLASS,
            "After start",
            false,
            |_| {},
            |ui| {
                ui.spacing_mut().item_spacing.y = GAP;
                let wrong = kls_core::sessions::handoff::steps_of(&self.after_start).err();
                let help = if json && harness {
                    "Sent as prompts once the session is ready. In JSON mode a /command is skipped."
                } else {
                    "Typed into the session once it is ready, before you get it: a /command or a message per line."
                };
                Field::new("Send before hand-off")
                    .optional()
                    .tag("after start")
                    .hint("One /command or message per line")
                    .help(help)
                    .error(
                        wrong
                            .map(|e| format!("{}.", sentence(&e)))
                            .unwrap_or_default(),
                    )
                    .area(ui, &mut self.after_start, 2);
            },
        );
    }

    fn belai_form(&mut self, ui: &mut Ui, f: &Facts<'_>) {
        let session = self.run == RunAs::Session;
        kit::section(
            ui,
            icons::ROBOT,
            "Run",
            false,
            |_| {},
            |ui| {
                ui.spacing_mut().item_spacing.y = GAP;
                self.run_ui(ui, f);
                self.model_ui(ui, f);
                let default = || (String::new(), "Host default".to_string());
                let mut all = vec![default()];
                all.extend(EFFORTS.map(|e| (e.to_string(), sentence(e))));
                Field::new("Effort")
                    .tag("launch")
                    .flag("effort")
                    .width(260.0)
                    .select(ui, &mut self.effort, &all);
            },
        );
        if session {
            kit::section(
                ui,
                icons::SHIELD_WARNING,
                "Guardrails and gates",
                false,
                |_| {},
                |ui| {
                    ui.spacing_mut().item_spacing.y = GAP;
                    self.gates_ui(ui, f);
                },
            );
            kit::section(
                ui,
                icons::FOLDER,
                "Git and workspace",
                false,
                |_| {},
                |ui| {
                    ui.spacing_mut().item_spacing.y = GAP;
                    self.workspace_ui(ui, f);
                },
            );
        } else {
            kit::section(
                ui,
                icons::USERS,
                "Worker",
                false,
                |_| {},
                |ui| {
                    ui.spacing_mut().item_spacing.y = GAP;
                    self.worker_options_ui(ui);
                    let on_off = [
                        (None, "Host default"),
                        (Some(true), "On"),
                        (Some(false), "Off"),
                    ];
                    Field::new("Ask").tag("launch").flag("ask").segments(
                        ui,
                        &mut self.ask,
                        &on_off,
                    );
                },
            );
        }
        kit::section(
            ui,
            icons::PLUG,
            "Behaviour",
            false,
            |_| {},
            |ui| {
                ui.spacing_mut().item_spacing.y = GAP;
                self.mcp_ui(ui, &f.ctx.mcp);
                if session {
                    self.answers_ui(ui);
                }
            },
        );
        if session {
            self.after_start_ui(ui, false, false);
        }
    }

    fn gates_ui(&mut self, ui: &mut Ui, f: &Facts<'_>) {
        let (controls, may) = f
            .node
            .and_then(|n| f.ctx.gates.get(&n.id).copied())
            .unwrap_or_default();
        let why = if !controls {
            "This host takes no controls (belai rc --web-controls), so guardrails stay on."
        } else if !may {
            "This host keeps guardrails on (belai rc --web-allow-guardrails-off turns that off)."
        } else {
            ""
        };
        if !why.is_empty() {
            self.guardrails_off = false;
        }
        let mut on = !self.guardrails_off;
        let p = palette(ui.ctx());
        let r = Field::new("Guardrails")
            .tag("after start")
            .flag(GUARDRAILS_OFF)
            .help(if on {
                ""
            } else {
                "Off: belai screens nothing this session runs. Turned off once it starts."
            })
            .disabled_if(!why.is_empty(), why)
            .switch(ui, &mut on);
        if r.changed() {
            self.guardrails_off = !on;
        }
        if self.guardrails_off {
            help_line(
                ui,
                &icons::label(icons::WARNING, "Guardrails will be off."),
                p.amber,
            );
        }
        let gates: Vec<(&str, &str)> = GATES.iter().map(|(k, _, l)| (*k, *l)).collect();
        field::row(ui, 200.0, 2, |ui, i| {
            for (k, label) in gates.iter().skip(i).step_by(2) {
                let mut g = self.gate_on.iter().any(|x| x == k);
                if Field::new(label)
                    .tag("launch")
                    .flag(k)
                    .switch(ui, &mut g)
                    .changed()
                {
                    if g {
                        self.gate_on.push(k.to_string());
                    } else {
                        self.gate_on.retain(|x| x != k);
                    }
                }
            }
        });
        help_line(ui, "Gates only tighten what the host does.", p.muted);
        let on_off = [
            (None, "Host default"),
            (Some(true), "On"),
            (Some(false), "Off"),
        ];
        field::row(ui, 240.0, 2, |ui, i| {
            if i == 0 {
                Field::new("Ask")
                    .tag("launch")
                    .flag("ask")
                    .segments(ui, &mut self.ask, &on_off);
            } else {
                let mut all = vec![(String::new(), "Host default".to_string())];
                all.extend(["off", "ask", "auto"].map(|m| (m.to_string(), sentence(m))));
                Field::new("Commit")
                    .tag("launch")
                    .flag("commit_mode")
                    .select(ui, &mut self.commit_mode, &all);
            }
        });
    }

    fn workspace_ui(&mut self, ui: &mut Ui, f: &Facts<'_>) {
        let on_off = [
            (None, "Host default"),
            (Some(true), "On"),
            (Some(false), "Off"),
        ];
        field::row(ui, 240.0, 2, |ui, i| {
            if i == 0 {
                Field::new("Workspace")
                    .optional()
                    .mono()
                    .tag("launch")
                    .flag("workspace")
                    .hint("owner/repo/name")
                    .text(ui, &mut self.workspace);
            } else {
                Field::new("Git sync")
                    .tag("launch")
                    .flag("git_sync")
                    .segments(ui, &mut self.git_sync, &on_off);
            }
        });
        let trusted = f.node.map(|n| n.host.trusted_dirs.clone());
        let trusted = trusted.unwrap_or_default();
        let offer: Vec<(&str, &str)> = trusted
            .iter()
            .filter(|d| d.as_str() != self.cwd.trim())
            .map(|d| (d.as_str(), d.as_str()))
            .collect();
        let mut picked = self.extra_dirs();
        let over = picked.len() > MAX_DIRS;
        let r = Field::new("Extra directories")
            .tag("launch")
            .flag("dirs")
            .help(if offer.is_empty() && picked.is_empty() {
                "The node lists no other trusted directory."
            } else {
                ""
            })
            .error(if over {
                format!("At most {MAX_DIRS}.")
            } else {
                String::new()
            })
            .choices(ui, &mut picked, &offer);
        if r.changed() {
            self.dirs = picked;
        }
    }

    fn answers_ui(&mut self, ui: &mut Ui) {
        let answers = self.answers.trim();
        let wrong = if answers.is_empty() {
            None
        } else {
            start::check_answers(answers).err()
        };
        Field::new("Scripted answers")
            .optional()
            .mono()
            .tag("launch")
            .flag("answers")
            .hint(r#"[{"choose":0,"note":"..."}]"#)
            .help("Used for the questions the session asks, in order.")
            .error(
                wrong
                    .map(|e| format!("{}.", sentence(&e)))
                    .unwrap_or_default(),
            )
            .area(ui, &mut self.answers, 2);
    }

    /// The launch plan: the command or request, what is applied after
    /// start, and the hand-off.
    fn plan_ui(&mut self, ui: &mut Ui, f: &Facts<'_>) {
        let p = palette(ui.ctx());
        if self.auto() {
            ui.label(kit::caps("Launch plan", p.muted));
            help_line(
                ui,
                "The router picks the host, agent and model, then starts it with the host's defaults.",
                p.muted,
            );
            return;
        }
        let plan = self.launch(f);
        ui.horizontal(|ui| {
            ui.label(kit::caps("Launch plan", p.muted));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if kit::link(ui, "Reset to host defaults", p.cyan).clicked() {
                    self.reset_options();
                    field::note_edit(ui.ctx());
                }
            });
        });
        plan_card(
            ui,
            1,
            "Launch",
            &format!("{} set", plan.set),
            p.cyan,
            false,
            |ui| {
                help_line(ui, &plan.note, p.muted);
                if let Some(e) = &plan.error {
                    help_line(ui, e, p.red);
                }
                kit::inset(ui, |ui| {
                    ui.add(
                        egui::Label::new(kit::mono(&plan.cmd, 12.0, p.text))
                            .wrap()
                            .selectable(true),
                    );
                });
            },
        );
        let after = plan.after.len();
        plan_card(
            ui,
            2,
            "Apply before hand-off",
            &format!("{after} set"),
            p.violet,
            false,
            |ui| {
                if after == 0 {
                    help_line(
                        ui,
                        "Nothing to apply. The session opens as launched.",
                        p.muted,
                    );
                    return;
                }
                help_line(
                    ui,
                    "Keleustes waits for the session to be ready, then applies these in order, each after the one before is answered.",
                    p.muted,
                );
                for (i, s) in plan.after.iter().enumerate() {
                    ui.label(RichText::new(format!("{}. {s}", i + 1)).size(13.0));
                }
            },
        );
        let handoff = if plan.json {
            "Each prompt you send runs once in JSON mode; replies show in the transcript."
        } else if self.harness().is_some() {
            "The session opens on its Screen tab with everything applied. You type next."
        } else {
            "The session opens with everything applied. You write next."
        };
        plan_card(ui, 3, "Hand-off to you", "", p.gold_text, true, |ui| {
            help_line(ui, handoff, p.muted);
        });
        kit::inset(ui, |ui| {
            ui.label(kit::caps("Legend", p.muted));
            help_line(
                ui,
                "launch: goes on the command or the session request.",
                p.cyan,
            );
            help_line(
                ui,
                "after start: has no launch flag, so Keleustes applies it once the session runs.",
                p.violet,
            );
        });
    }

    /// "Claude Code on dakwara · 3 at launch · 1 after start".
    fn counts(&self, f: &Facts<'_>) -> String {
        let plan = self.launch(f);
        format!(
            "{} · {} at launch · {} after start",
            self.target(f),
            plan.set,
            plan.after.len()
        )
    }

    fn place_ui(&mut self, ui: &mut Ui, f: &Facts<'_>) {
        let label = |r: &NodeRow| match &r.reason {
            Some(why) => format!("{} · {why}", r.name),
            None => r.name.clone(),
        };
        let mut nodes = vec![(AUTO_NODE.to_string(), "Auto (best host)".to_string())];
        nodes.extend(
            f.rows
                .iter()
                .filter(|r| r.usable)
                .map(|r| (r.id.clone(), label(r))),
        );
        let off: Vec<String> = f.rows.iter().filter(|r| !r.usable).map(label).collect();
        let gone = f.rows.iter().find(|r| r.id == self.node_id).map(label);
        let third = (ui.available_width() / 3.0).max(200.0);
        beside(ui, third, 280.0, |ui, i| {
            if i == 0 {
                let auto = self.auto();
                Field::new("Node")
                    .hint("Choose a node")
                    .fallback(gone.clone().unwrap_or_default())
                    .off(&off)
                    .help(if auto {
                        "The router picks the host, agent and model. If none can take it now, it waits and you get a notice."
                    } else {
                        ""
                    })
                    .select(ui, &mut self.node_id, &nodes);
                return;
            }
            let dirs = self.offered_dirs(f);
            let mut d = Field::new("Directory").mono().icon(icons::FOLDER);
            if self.auto() {
                d = d.optional().hint("Any directory");
            } else {
                d = d.hint("Trusted directory");
                if !self.cwd.trim().is_empty() && !trusted(f.node, self.cwd.trim()) {
                    d = d.help(icons::label(
                        icons::WARNING,
                        "Untrusted directory. The node may refuse the dispatch.",
                    ));
                }
            }
            d.suggest(ui, &mut self.cwd, &dirs);
        });
    }

    /// Fleet's host page also offers the repositories in its inventory.
    fn offered_dirs(&self, f: &Facts<'_>) -> Vec<String> {
        let repos = self.host.iter().filter(|h| h.node_id == self.node_id);
        let mut out: Vec<String> = Vec::new();
        for d in repos
            .flat_map(|h| h.dirs.iter())
            .chain(f.node.iter().flat_map(|n| n.host.trusted_dirs.iter()))
        {
            if !out.contains(d) {
                out.push(d.clone());
            }
        }
        out
    }

    fn run_ui(&mut self, ui: &mut Ui, f: &Facts<'_>) {
        beside(ui, 250.0, 200.0, |ui, i| {
            if i == 0 {
                let kinds = [
                    (RunAs::Session, "Session"),
                    (RunAs::Worker, "Worker"),
                    (RunAs::Crew, "Crew"),
                ];
                Field::new("Run as").segments(ui, &mut self.run, &kinds);
            } else if self.run == RunAs::Crew {
                let crews = f.offered(|n| &n.host.crews);
                let none = crews.is_empty() && self.crew.is_empty();
                let crews: Vec<(String, String)> =
                    crews.into_iter().map(|c| (c.clone(), c)).collect();
                Field::new("Crew")
                    .hint("Choose a crew")
                    .fallback(self.crew.clone())
                    .disabled_if(none, "No crew is installed there.")
                    .select(ui, &mut self.crew, &crews);
            } else {
                let worker = self.run == RunAs::Worker;
                Field::new("Profile")
                    .hint(if worker {
                        "Choose a profile"
                    } else {
                        "None, plain belai"
                    })
                    .help(if worker {
                        "The worker claims cards with it."
                    } else if self.becomes() == "worker" {
                        "The router runs a profile as a worker."
                    } else {
                        ""
                    })
                    .suggest(ui, &mut self.agent, &f.offered(|n| &n.host.agents));
            }
        });
    }

    fn model_ui(&mut self, ui: &mut Ui, f: &Facts<'_>) {
        let mut modes = vec![
            ("agent", "Agent"),
            ("plan", "Plan"),
            ("goal", "Goal"),
            ("auto", "Auto"),
        ];
        if self.host.is_some() {
            modes.insert(0, ("", "Default"));
        }
        let left = if self.host.is_some() { 345.0 } else { 270.0 };
        beside(ui, left, 320.0, |ui, i| {
            if i == 0 {
                Field::new("Mode")
                    .help(if self.mode == "plan" && self.run == RunAs::Session {
                        "Returns a plan file for you to review."
                    } else {
                        ""
                    })
                    .segments(ui, &mut self.mode, &modes);
                return;
            }
            field::row(ui, 150.0, 2, |ui, i| {
                if i == 0 {
                    let mut all = vec![(String::new(), "Host default".to_string())];
                    let listed = f.offered(|n| &n.host.capabilities.providers);
                    all.extend(listed.into_iter().map(|p| (p.clone(), p)));
                    for l in &f.ctx.local_models {
                        if !all.iter().any(|(v, _)| *v == l.provider) {
                            all.push((l.provider.clone(), format!("{} · local", l.name)));
                        }
                    }
                    let was = self.provider.clone();
                    if Field::new("Provider")
                        .fallback(was.clone())
                        .select(ui, &mut self.provider, &all)
                        .changed()
                        && f.models(&was).contains(&self.model)
                    {
                        // A model of the provider that was just left.
                        self.model.clear();
                    }
                } else {
                    let help = match f.local(&self.provider, &self.model) {
                        Some(l) if !l.ready => LOCAL_OFF,
                        Some(_) => LOCAL_ON,
                        None => "",
                    };
                    Field::new("Model").hint("Host default").help(help).suggest(
                        ui,
                        &mut self.model,
                        &f.models(&self.provider),
                    );
                    // A local model runs on its own provider.
                    if let Some(l) = f.local(&self.provider, &self.model) {
                        self.provider = l.provider.clone();
                    }
                }
            });
        });
    }

    fn worker_options_ui(&mut self, ui: &mut Ui) {
        Field::new("Clone first")
            .optional()
            .mono()
            .hint("owner/name@branch")
            .text(ui, &mut self.clone);
        Field::new("Wait for work")
            .help("It stays when there is nothing to claim.")
            .switch(ui, &mut self.stay);
        if self.stay {
            Field::new("Idle wait")
                .hint("Host default")
                .width(260.0)
                .number(
                    ui,
                    &mut self.stay_idle_min,
                    Num::whole(1, MAX_IDLE_MIN)
                        .unit("minutes")
                        .step(5.0)
                        .blank(),
                );
        }
        if self.run == RunAs::Crew {
            Field::new("Fill every member slot").switch(ui, &mut self.fill);
        }
    }

    fn mcp_ui(&mut self, ui: &mut Ui, bindings: &[McpBinding]) {
        ui.vertical(|ui| {
            let p = palette(ui.ctx());
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.label(weight("MCP bindings", 500.0).size(13.0).color(p.text));
            if bindings.is_empty() {
                help_line(
                    ui,
                    "None yet. MCP in the Vault binds a stored secret to a server key.",
                    p.muted,
                );
            }
            for b in bindings {
                let id = (b.server.clone(), b.key.clone());
                let mut on = self.mcp.contains(&id);
                let label = format!("{}:{}", b.server, b.key);
                if Field::new(&label)
                    .help(format!("Vault secret {}", b.secret))
                    .check(ui, &mut on)
                    .changed()
                {
                    if on {
                        self.mcp.push(id);
                    } else {
                        self.mcp.retain(|x| x != &id);
                    }
                }
            }
        });
    }
}

/// What a preset keeps of the dialog: the agent and its options, not the
/// task, node or directory.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct PresetFields {
    run: RunAs,
    agent: String,
    crew: String,
    mode: String,
    provider: String,
    model: String,
    harness: Option<String>,
    harness_mode: String,
    harness_model: String,
    harness_run: String,
    dirs: Vec<String>,
    workspace: String,
    effort: String,
    git_sync: Option<bool>,
    ask: Option<bool>,
    stay: bool,
    stay_idle_min: String,
    fill: bool,
    clone: String,
    mcp: Vec<(String, String)>,
    answers: String,
    gate_on: Vec<String>,
    commit_mode: String,
    opt_text: BTreeMap<String, String>,
    opt_on: BTreeSet<String>,
    opt_file: BTreeSet<String>,
    after_start: String,
    guardrails_off: bool,
}

/// What Start will do, for the launch plan.
#[derive(Clone, Debug, Default, PartialEq)]
struct Launch {
    /// The command, or belai's session request.
    cmd: String,
    note: String,
    /// How many settings differ from the defaults at launch.
    set: usize,
    /// What is applied after start, as each step reads.
    after: Vec<String>,
    json: bool,
    /// Why it cannot start as it is.
    error: Option<String>,
}

/// The belai control a session applies after start to turn guardrails off.
const GUARDRAILS_OFF: &str = "/guardrails off";

/// At least this wide, the dialog shows agents, form and plan side by side.
const WIDE: f32 = 1100.0;
/// Narrower than this, the agents go above the form.
const NARROW: f32 = 760.0;
const RAIL_W: f32 = 280.0;
const PLAN_W: f32 = 360.0;

/// Arguments for the preview, a flag and its value to a line, quoted where
/// they hold spaces and cut where long.
fn shell_words(args: &[String]) -> Vec<String> {
    let show = |a: &str| {
        let a: String = if a.chars().count() > 48 {
            a.chars().take(48).chain(['…']).collect()
        } else {
            a.to_string()
        };
        if a.contains(char::is_whitespace) {
            format!("'{}'", a.replace('\'', "'\\''"))
        } else {
            a
        }
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match args.get(i + 1) {
            Some(v) if a.starts_with('-') && !v.starts_with('-') => {
                out.push(format!("{} {}", a, show(v)));
                i += 2;
            }
            _ => {
                out.push(show(a));
                i += 1;
            }
        }
    }
    out
}

/// One numbered step of the launch plan.
fn plan_card(
    ui: &mut Ui,
    n: usize,
    title: &str,
    count: &str,
    color: egui::Color32,
    glow: bool,
    body: impl FnOnce(&mut Ui),
) {
    let p = palette(ui.ctx());
    let frame = if glow { kit::glow(ui) } else { kit::card(ui) };
    frame.inner_margin(egui::Margin::same(14)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 8.0;
        ui.horizontal(|ui| {
            ui.label(kit::mono(&n.to_string(), 12.0, p.on_gold).background_color(p.gold));
            ui.label(weight(title, 600.0).size(15.0).color(p.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(kit::mono(count, 12.0, color));
            });
        });
        body(ui);
    });
}

/// A node that lists no trusted directories takes any.
fn trusted(node: Option<&Node>, cwd: &str) -> bool {
    node.is_some_and(|x| {
        x.host.trusted_dirs.is_empty() || x.host.trusted_dirs.iter().any(|d| d == cwd)
    })
}

/// Two columns, the first `left` wide; stacked when the second would get
/// less than `right`.
fn beside(ui: &mut Ui, left: f32, right: f32, mut cell: impl FnMut(&mut Ui, usize)) {
    const SPACE: f32 = 16.0;
    let full = ui.available_width();
    if full < left + SPACE + right {
        cell(ui, 0);
        cell(ui, 1);
        return;
    }
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = SPACE;
        for (i, w) in [left, full - left - SPACE].into_iter().enumerate() {
            ui.allocate_ui_with_layout(vec2(w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(w);
                ui.spacing_mut().item_spacing.y = GAP;
                cell(ui, i);
            });
        }
    });
}

fn heading(ui: &mut Ui, text: &str) {
    let p = palette(ui.ctx());
    ui.add(egui::Label::new(weight(text, 600.0).size(15.0).color(p.text)).wrap());
}

/// The steps of a start; `done` of them are over.
fn steps_ui(ui: &mut Ui, auto: bool, done: usize) {
    let p = palette(ui.ctx());
    let all = ["Routing", "Queued", "Delivered", "Starting"];
    let all = if auto { &all[..] } else { &all[1..] };
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for (i, label) in all.iter().enumerate() {
            let (icon, color, note) = step(&p, i, done);
            ui.add_space(9.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(icon).size(16.0).color(color));
                ui.label(RichText::new(*label).size(14.0).color(p.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(note).size(12.5).color(p.muted));
                });
            });
            ui.add_space(9.0);
            kit::hline_full(ui, p.line);
        }
    });
}

fn step(p: &Palette, i: usize, done: usize) -> (&'static str, egui::Color32, &'static str) {
    match i.cmp(&done) {
        std::cmp::Ordering::Less => (icons::CHECK, p.green, "done"),
        std::cmp::Ordering::Equal => (icons::CLOCK, p.gold_text, "now"),
        std::cmp::Ordering::Greater => (icons::CIRCLE, p.muted, ""),
    }
}

/// "build-box refused the session", or could not start it.
fn failed_title(node: &str, d: &Dispatch) -> String {
    let what = if d.kind.is_empty() {
        "session"
    } else {
        &d.kind
    };
    if d.error.starts_with("refused") {
        format!("{node} refused the {what}")
    } else {
        format!("{node} could not start the {what}")
    }
}

fn failed_ui(ui: &mut Ui, node: &str, d: &Dispatch) {
    let p = palette(ui.ctx());
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        ui.label(RichText::new(icons::X_CIRCLE).size(22.0).color(p.red));
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            heading(ui, &failed_title(node, d));
            ui.label(RichText::new("Your task and settings are kept.").color(p.muted));
        });
    });
    kit::inset(ui, |ui| {
        ui.label(kit::caps("Node error", p.muted));
        let e = if d.error.is_empty() {
            "The node gave no reason."
        } else {
            &d.error
        };
        ui.add(
            egui::Label::new(kit::mono(e, 13.0, p.text))
                .wrap()
                .selectable(true),
        );
    });
}

/// Who starts a dispatch from the New session dialog (rule 1).
fn new_session_origin() -> Origin {
    Origin {
        actor: "owner".into(),
        surface: SURFACE.into(),
        ..Default::default()
    }
}

/// Sends one attempt through core: kill switch, checks, provenance, audit.
async fn deliver(
    m: &Model,
    out: Outgoing,
    advertised: &[HarnessInfo],
    keys: &[SecretMeta],
) -> anyhow::Result<Reply> {
    let core = m.core();
    Ok(match out {
        Outgoing::Route { request, event } => {
            let (item, outcome) =
                kls_router::intake::submit_from(core, "console", *request, event, 3, "owner")
                    .await?;
            if item.state == "failed" {
                anyhow::bail!("{}", item.park_reason);
            }
            let waits = match outcome {
                kls_router::queue::Outcome::Parked(d) => Some(d.summary.clone()),
                _ => None,
            };
            Reply::Routed(item.id, waits)
        }
        Outgoing::Adopt(req) => Reply::Sent(core.adopt_native(&req).await?.dispatch_id),
        Outgoing::Harness(req) => Reply::Sent(
            core.dispatch_harness(&req, advertised, keys, &m.hub)
                .await?,
        ),
        Outgoing::Start {
            node_id,
            spec,
            fields,
            origin,
        } => {
            core.gateway()?;
            // A local model that is off: start its server and offer it to
            // the host before the session asks for it.
            kls_core::llm::providers::ready_for_session(core, &spec.provider).await?;
            Reply::Sent(start::dispatch(core, &node_id, *spec, &fields, &origin).await?)
        }
    })
}

impl Screen {
    /// Opens the dialog a host's Dispatch asked for.
    pub(super) fn take_preset(&mut self, ctx: &egui::Context) {
        if let Some(p) = slot(ctx).lock().unwrap().take() {
            self.new = Some(NewSession::on_host(p));
        }
    }

    /// Navigates to the session once the awaited dispatch reports it.
    pub(super) fn follow_dispatch(&mut self, data: &ListData) {
        let Some(n) = self.new.as_mut() else {
            return;
        };
        let ds = self.dispatches.get().and_then(Result::ok);
        let ds = ds.as_deref().map(Vec::as_slice).unwrap_or_default();
        n.settle(ds);
        let Some(sent) = n.sent.as_deref().filter(|s| !s.is_empty()) else {
            return;
        };
        let Some(d) = ds.iter().find(|d| d.id == sent && d.status == "started") else {
            return;
        };
        let id = if d.session_id.is_empty() {
            // The host only said that it started; its session names the
            // dispatch when it is reported.
            let mut all = data.rows.iter().filter_map(|r| r.session.as_ref());
            all.find(|s| s.dispatch_id == sent).map(|s| s.id.clone())
        } else {
            Some(d.session_id.clone())
        };
        if let Some(id) = id {
            self.new = None;
            self.state_filter = StateFilter::Open;
            self.select(Some(id));
        }
    }

    pub(super) fn new_dialog(&mut self, ctx: &egui::Context, model: &Model, data: &ListData) {
        let Some(mut n) = self.new.take() else {
            return;
        };
        let hctx = self.harness_ctx.get().and_then(Result::ok);
        let hctx = hctx.unwrap_or_default();
        let ds = self.dispatches.get().and_then(Result::ok);
        let ds = ds.as_deref().map(Vec::as_slice).unwrap_or_default();
        if n.ui(ctx, model, data, &hctx, ds) {
            self.new = Some(n);
        }
    }
}

impl NewSession {
    /// Draws the dialog; false when it was closed.
    fn ui(
        &mut self,
        ctx: &egui::Context,
        model: &Model,
        data: &ListData,
        hctx: &HarnessCtx,
        ds: &[Dispatch],
    ) -> bool {
        let phase = self.phase(ds);
        if phase == Phase::Form && self.node_id.is_empty() {
            let rows = harness_picker::node_rows(&data.nodes, &data.online, now_ms());
            if let Some(first) = rows.iter().find(|r| r.usable) {
                self.node_id = first.id.clone();
            }
        }
        self.fit(data);
        let f = Facts::new(self, data, hctx);
        let no_node = phase == Phase::Form && f.usable.is_empty() && !self.auto();
        let act = Dialog::new("new_session", icons::TERMINAL_WINDOW, "New session")
            .width(1280.0)
            .show(ctx, |d| match &phase {
                _ if no_node => harness_picker::no_node_ui(d, &f.rows),
                Phase::Form => self.form(d, model, &f),
                Phase::Going(done) => {
                    d.body(|ui| {
                        ui.spacing_mut().item_spacing.y = 12.0;
                        heading(ui, &self.target(&f));
                        steps_ui(ui, self.auto(), *done);
                        let p = palette(ui.ctx());
                        let say = if self.becomes() == "session" {
                            "The session opens when the node reports it."
                        } else {
                            "Its first session opens when the node reports it."
                        };
                        help_line(ui, say, p.muted);
                    });
                    d.foot(Foot::new("").cancel("Close"))
                }
                Phase::Started => {
                    d.body(|ui| {
                        ui.spacing_mut().item_spacing.y = 12.0;
                        heading(ui, &self.target(&f));
                        steps_ui(ui, self.auto(), 4);
                        let p = palette(ui.ctx());
                        let say = "It started. Its sessions show in the list as the node reports them.";
                        help_line(ui, say, p.muted);
                    });
                    d.foot(Foot::new("").cancel("Close"))
                }
                Phase::Waiting(why) => {
                    d.body(|ui| {
                        ui.spacing_mut().item_spacing.y = 12.0;
                        let p = palette(ui.ctx());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(icons::TRAY).size(20.0).color(p.amber));
                            heading(ui, "Waiting for a host");
                        });
                        ui.add(egui::Label::new(why).wrap());
                        help_line(ui, "It starts on its own when a host can take it, and you get a notice. Retry it, route it to a host or give up from Routing.", p.muted);
                    });
                    d.foot(
                        Foot::new("Open Routing")
                            .icon(icons::TRAY)
                            .cancel("Close"),
                    )
                }
                Phase::Failed(x) => {
                    let node = data.nodes.iter().find(|n| n.id == x.node_id);
                    let node = node.map_or("The node", |n| n.name.as_str());
                    d.body(|ui| failed_ui(ui, node, x));
                    d.foot(
                        Foot::new("Retry")
                            .icon(icons::ARROW_CLOCKWISE)
                            .also("Edit")
                            .cancel(""),
                    )
                }
            });
        let send = match (act, &phase) {
            (Act::Close, _) => return false,
            (Act::Go, _) if no_node => {
                harness_picker::set_up(model);
                None
            }
            (Act::Also, _) if no_node => {
                self.node_id = AUTO_NODE.into();
                None
            }
            (Act::Go, Phase::Form) => self.attempt(hctx),
            (Act::Also, Phase::Form) => {
                self.preset_name.get_or_insert_with(String::new);
                None
            }
            (Act::Go, Phase::Failed(_)) => self.retry(hctx),
            (Act::Also, Phase::Failed(_)) => {
                self.edit();
                None
            }
            (Act::Go, Phase::Waiting(_)) => {
                model.go(crate::Screen::Routing, self.route_item.clone());
                return false;
            }
            _ => None,
        };
        if let Some((out, reply)) = send {
            // As the node advertised them, without the measured startups.
            let advertised = f.node.map(|x| x.host.harnesses.clone());
            let keys = hctx.keys.clone();
            model.act(move |m| async move {
                let r = deliver(&m, out, &advertised.unwrap_or_default(), &keys).await;
                *reply.lock().unwrap() = Some(match &r {
                    Ok(r) => Ok(r.clone()),
                    Err(e) => Err(format!("{e:#}")),
                });
                m.egui_ctx().request_repaint();
                r.map(|_| None)
            });
        }
        true
    }

    fn form(&mut self, d: &mut Parts<'_>, model: &Model, f: &Facts<'_>) -> Act {
        self.panes_ui(d, model, f);
        let need = self.need(f);
        let verb = match self.becomes() {
            "crew" => "Start crew",
            "worker" => "Start worker",
            _ => "Start session",
        };
        let mut foot = Foot::new(verb).icon(icons::PLAY).ready(need.is_none());
        if !self.auto() && self.preset_name.is_none() {
            foot = foot.also("Save as preset");
        }
        d.foot(match need {
            Some(need) => foot.say(need),
            None => foot
                .say(if self.auto() || self.adopts(f.ctx).is_some() {
                    self.summary(f)
                } else {
                    self.counts(f)
                })
                .error(self.error.as_deref().map(sentence).unwrap_or_default()),
        })
    }
}

#[cfg(test)]
#[path = "start_tests.rs"]
mod tests;
