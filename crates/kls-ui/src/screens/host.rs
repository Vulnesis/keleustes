//! Host view: one belai node opened from Fleet, with everything on it that
//! can be configured, managed or dispatched (docs/gaps/host-management.md
//! §3). Every action goes through `kls_core::hosts::request_action`, which
//! enforces the kill switch, the A2A blackout, the host gate and the
//! per-class confirmations; this file only gates buttons so a person sees
//! why one is disabled.
//!
//! Fleet calls [`show`] each frame and [`open`] on a row click; deep links
//! `keleustes://fleet/<node>[/<tab>][?item=…]` arrive through [`open_link`].

use crate::fleet::ScheduleForm;
use crate::fmt;
use crate::icons;
use crate::kit;
use crate::kit::dialog::{Act, Dialog, Foot};
use crate::kit::field::{self, Field, Num};
use crate::loader::Loader;
use crate::model::{Model, Notice, Snapshot};
use crate::theme::palette;
use egui::RichText;
use kls_core::hosts::{
    self, ActionRequest, Class, HostActionRowExt, HostView, Inventory, Level, Origin, PlanStep,
};
use kls_readiness::node::{NodeReadiness, RepoReadiness};
use kls_store::host::HostActionRow;
use kls_store::sessions::{Session, SessionQuery};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

// ---- tabs and routing ----------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Overview,
    Products,
    Repos,
    Agents,
    Schedules,
    Library,
    Config,
    Sessions,
    Provision,
    Diagnostics,
    Audit,
}

impl Tab {
    pub const ALL: [Tab; 11] = [
        Tab::Overview,
        Tab::Products,
        Tab::Repos,
        Tab::Agents,
        Tab::Schedules,
        Tab::Library,
        Tab::Config,
        Tab::Sessions,
        Tab::Provision,
        Tab::Diagnostics,
        Tab::Audit,
    ];

    pub fn slug(self) -> &'static str {
        match self {
            Tab::Overview => "overview",
            Tab::Products => "products",
            Tab::Repos => "repos",
            Tab::Agents => "agents",
            Tab::Schedules => "schedules",
            Tab::Library => "library",
            Tab::Config => "config",
            Tab::Sessions => "sessions",
            Tab::Provision => "provision",
            Tab::Diagnostics => "diagnostics",
            Tab::Audit => "audit",
        }
    }

    /// The tabs a node of this kind has: a broker runs no sessions, agents,
    /// schedules, library or repos, so it shows only what it reports.
    pub fn for_kind(kind: &str) -> &'static [Tab] {
        match kind {
            "broker" => &[Tab::Overview, Tab::Products, Tab::Diagnostics, Tab::Audit],
            _ => &Tab::ALL,
        }
    }

    /// An unknown slug opens the overview.
    pub fn parse(s: &str) -> Tab {
        Tab::ALL
            .into_iter()
            .find(|t| t.slug() == s.trim().to_ascii_lowercase())
            .unwrap_or(Tab::Overview)
    }

    fn icon(self) -> &'static str {
        match self {
            Tab::Overview => icons::GAUGE,
            Tab::Products => icons::PACKAGE,
            Tab::Repos => icons::GIT_BRANCH,
            Tab::Agents => icons::ROBOT,
            Tab::Schedules => icons::CALENDAR,
            Tab::Library => icons::BOOKS,
            Tab::Config => icons::SLIDERS,
            Tab::Sessions => icons::TERMINAL_WINDOW,
            Tab::Provision => icons::WRENCH,
            Tab::Diagnostics => icons::STETHOSCOPE,
            Tab::Audit => icons::SCROLL,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Tab::Overview => "Overview",
            Tab::Products => "Products",
            Tab::Repos => "Repos",
            Tab::Agents => "Agents",
            Tab::Schedules => "Schedules",
            Tab::Library => "Library",
            Tab::Config => "Config",
            Tab::Sessions => "Sessions",
            Tab::Provision => "Provision",
            Tab::Diagnostics => "Diagnostics",
            Tab::Audit => "Audit",
        }
    }
}

/// A parsed `fleet/<node>[/<tab>][?item=…]` focus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub node: String,
    pub tab: Tab,
    pub item: Option<String>,
}

/// Splits a Fleet focus (`n1`, `n1/products`, `n1/products?item=cli`).
pub fn parse_target(focus: &str) -> Option<Target> {
    let (path, query) = focus.split_once('?').unwrap_or((focus, ""));
    let mut parts = path.trim_matches('/').splitn(3, '/');
    let node = parts.next().filter(|n| !n.is_empty())?.to_string();
    let tab = parts.next().map(Tab::parse).unwrap_or(Tab::Overview);
    let item = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("item="))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| parts.next().filter(|s| !s.is_empty()).map(str::to_string));
    Some(Target { node, tab, item })
}

/// The deep link for a node's tab.
pub fn link(node: &str, tab: Tab) -> String {
    format!("keleustes://fleet/{node}/{}", tab.slug())
}

#[derive(Default)]
struct Slot {
    pending: Option<Target>,
    screen: Option<HostScreen>,
    close: bool,
}

type Shared = Arc<Mutex<Slot>>;

fn slot(ctx: &egui::Context) -> Shared {
    ctx.data_mut(|d| {
        d.get_temp_mut_or_insert_with(egui::Id::unique("kls.host.view"), || {
            Arc::new(Mutex::new(Slot::default()))
        })
        .clone()
    })
}

/// Opens a node's view (the Open button on its Fleet row).
pub fn open(ctx: &egui::Context, node_id: &str, tab: Option<Tab>) {
    slot(ctx).lock().unwrap().pending = Some(Target {
        node: node_id.into(),
        tab: tab.unwrap_or(Tab::Overview),
        item: None,
    });
    ctx.request_repaint();
}

/// Opens a node's view from a deep-link focus.
pub fn open_link(ctx: &egui::Context, focus: &str) {
    if let Some(t) = parse_target(focus) {
        slot(ctx).lock().unwrap().pending = Some(t);
        ctx.request_repaint();
    }
}

/// The Provision item that opens the Relaunch with new flags dialog.
const RELAUNCH_ITEM: &str = "relaunch";

/// Opens a node's view with the Relaunch with new flags dialog (Fleet row).
pub fn open_relaunch(ctx: &egui::Context, node_id: &str) {
    slot(ctx).lock().unwrap().pending = Some(Target {
        node: node_id.into(),
        tab: Tab::Provision,
        item: Some(RELAUNCH_ITEM.into()),
    });
    ctx.request_repaint();
}

/// Closes the view (back to the Fleet table). An `open` after this, in the
/// same frame, still opens: only what was pending before is dropped.
pub fn close(ctx: &egui::Context) {
    let s = slot(ctx);
    let mut s = s.lock().unwrap();
    s.close = true;
    s.pending = None;
}

/// Draws the open host view, if any. Returns whether it drew.
pub fn show(ui: &mut egui::Ui, model: &Model, snap: &Snapshot) -> bool {
    let shared = slot(ui.ctx());
    let mut screen = {
        let mut s = shared.lock().unwrap();
        if std::mem::take(&mut s.close) {
            s.screen = None;
        }
        if let Some(t) = s.pending.take() {
            match s.screen.as_mut() {
                Some(sc) if sc.node_id == t.node => sc.focus(t.tab, t.item),
                _ => s.screen = Some(HostScreen::new(model, t)),
            }
        }
        match s.screen.take() {
            Some(sc) => sc,
            None => return false,
        }
    };
    let keep = screen.ui(ui, model, snap);
    let mut s = shared.lock().unwrap();
    if keep && s.screen.is_none() && !s.close {
        s.screen = Some(screen);
    }
    true
}

// ---- gating ---------------------------------------------------------------------------

/// Why an action button is hidden or disabled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GateState {
    /// The host does not list the kind: hide it.
    Hidden,
    Disabled(String),
    Enabled,
}

/// The facts gating uses (from the host view).
#[derive(Clone, Debug, Default)]
pub struct Gates {
    pub online: bool,
    pub stopped: bool,
    pub level: Option<Level>,
    pub offered: Vec<String>,
    pub shell: bool,
    /// The host runs with --web-project-settings (per-repo prefs).
    pub project_settings: bool,
}

impl Gates {
    fn of(v: &HostView) -> Self {
        let inv = v.inventory.as_ref().map(|(_, i)| i);
        Gates {
            online: v.online,
            stopped: !v.control.mode.running(),
            level: inv.map(Inventory::level),
            offered: inv
                .map(|i| i.manage.host_actions.clone())
                .unwrap_or_default(),
            shell: inv.is_some_and(|i| i.manage.manage_shell),
            project_settings: inv.is_some_and(|i| i.gates.web_project_settings),
        }
    }

    /// Hidden when the host does not offer it; disabled offline, when the
    /// host gate is too low, or for a change while the factory is stopped.
    pub fn state(&self, kind: &str) -> GateState {
        let Some(class) = hosts::class_of(kind) else {
            return GateState::Hidden;
        };
        if !self.offered.iter().any(|k| k == kind) {
            return GateState::Hidden;
        }
        if !self.online {
            return GateState::Disabled("Offline".into());
        }
        let have = self.level.unwrap_or(Level::Off);
        let need = class.needs_level();
        if have < need {
            return GateState::Disabled(format!("Host gate: {}", have.as_str()));
        }
        if matches!(kind, "agents_set" | "project_prefs_set") && !self.project_settings {
            return GateState::Disabled("Host: --web-project-settings off".into());
        }
        if class == Class::Shell && !self.shell {
            return GateState::Disabled("Host shell off".into());
        }
        if self.stopped && class.mutating() {
            return GateState::Disabled("Factory stopped".into());
        }
        GateState::Enabled
    }
}

// ---- screen ----------------------------------------------------------------------------

/// Results the async actions hand back to the screen.
enum Msg {
    Preview { action_id: String, title: String },
    PlanPreviews(Vec<String>),
}

/// A provision action waiting for its host-side preview and the typed name.
struct Preview {
    action_id: String,
    title: String,
    typed: String,
}

/// What a form sends, in order.
type Params = Vec<(&'static str, String)>;

/// The footer of a form whose button asks the host for a dry run.
const AFTER_PREVIEW: &str = "Nothing changes until you confirm the preview";

struct ConfigEdit {
    key: String,
    old: String,
    value: String,
    /// A project preference (project_prefs_set) for this repo path; None: global.
    path: Option<String>,
    /// Opened without a key, to add one.
    add: bool,
    /// Save the OTLP endpoint on every host.
    everywhere: bool,
}

/// How a setting is entered. The host checks the value again.
#[derive(Debug, PartialEq)]
enum Shape {
    Choice(&'static [(&'static str, &'static str)]),
    Whole(i64, i64),
    Text,
}

fn shape(key: &str) -> Shape {
    match key {
        "agents.enabled"
        | "guardrails"
        | "ask_permission"
        | "read_only"
        | "sync.remote_prompts"
        | "sync.hooks"
        | "a2a.enabled"
        | "telemetry.traces"
        | "telemetry.metrics" => Shape::Choice(&[("true", "On"), ("false", "Off")]),
        "effort" => Shape::Choice(&[
            ("low", "Low"),
            ("medium", "Medium"),
            ("high", "High"),
            ("none", "None"),
        ]),
        "sandbox.mode" => {
            Shape::Choice(&[("off", "Off"), ("auto", "Auto"), ("required", "Required")])
        }
        "agents.max_workers" => Shape::Whole(1, 64),
        "session_retention_days" => Shape::Whole(1, 3650),
        _ => Shape::Text,
    }
}

impl ConfigEdit {
    fn new(key: &str, old: &str, path: Option<&str>) -> Self {
        Self {
            key: key.into(),
            old: old.into(),
            value: old.into(),
            path: path.map(str::to_string),
            add: key.is_empty() || key == TELEMETRY_HEADER,
            everywhere: false,
        }
    }

    fn header(&self) -> bool {
        self.path.is_none() && self.key.starts_with(TELEMETRY_HEADER)
    }

    fn title(&self) -> &'static str {
        match (self.path.is_some(), self.header(), self.add) {
            (true, _, true) => "Add project setting",
            (true, _, false) => "Edit project setting",
            (_, true, true) => "Add telemetry header",
            (_, true, false) => "Edit telemetry header",
            _ => "Edit host setting",
        }
    }

    fn shape(&self) -> Shape {
        if self.path.is_some() {
            // Blank clears a preference, which only text can say.
            Shape::Text
        } else {
            shape(&self.key)
        }
    }

    /// What is wrong with the header's name and with the value. A value
    /// left as it was is not questioned.
    fn errors(&self) -> (&'static str, String) {
        let v = self.value.trim();
        if self.header() {
            let name = if self.key.trim() == TELEMETRY_HEADER
                || hosts::telemetry_value(self.key.trim(), "").is_ok()
            {
                ""
            } else {
                "Use up to 64 letters, digits and -"
            };
            let value = match hosts::telemetry_value("telemetry.headers.x", v) {
                // How a new header starts: the footer asks for the rest.
                _ if v == "env:" => "",
                Ok(()) => "",
                Err(_) => "Enter env: and a variable name in capitals, such as env:OTEL_KEY",
            };
            return (name, value.into());
        }
        if self.path.is_some() || v == self.old {
            return ("", String::new());
        }
        let value = match self.shape() {
            Shape::Whole(a, b) => Num::whole(a, b).read(v).err().unwrap_or_default(),
            _ if self.key == "telemetry.otlp_endpoint"
                && hosts::telemetry_value(&self.key, v).is_err() =>
            {
                "Use an http:// or https:// address with no user name, ? or #".into()
            }
            _ => String::new(),
        };
        ("", value)
    }

    /// The footer, and whether it can be saved.
    fn say(&self, host: &str) -> (String, bool) {
        let key = self.key.trim();
        let (name, value) = self.errors();
        let blank = self.value.trim().is_empty();
        if key.is_empty() {
            ("Enter a setting".into(), false)
        } else if key == TELEMETRY_HEADER {
            ("Enter a header name".into(), false)
        } else if !name.is_empty() {
            ("Change the name to continue".into(), false)
        } else if !value.is_empty() {
            ("Change the value to continue".into(), false)
        } else if self.header() && self.value.trim() == "env:" {
            ("Enter a variable name after env:".into(), false)
        } else if self.everywhere {
            ("Changes every host that accepts settings".into(), true)
        } else if self.header() && blank {
            (format!("Removes this header on {host}"), true)
        } else if self.path.is_some() && blank {
            (format!("Clears this setting on {host}"), true)
        } else if self.value.trim() == self.old && !self.header() {
            let same = if blank {
                "Saves a blank value"
            } else {
                "Same as now"
            };
            (same.into(), true)
        } else {
            (format!("Changes {host} only"), true)
        }
    }

    fn request(&self, node: &str, sha: &str, origin: Origin) -> ActionRequest {
        let kind = if self.path.is_some() {
            "project_prefs_set"
        } else {
            "config_set"
        };
        let mut req = ActionRequest::new(node, kind, origin)
            .param("key", self.key.trim())
            .param("value", self.value.trim());
        match &self.path {
            Some(path) => req = req.param("path", path),
            None => req.if_match = sha.to_string(),
        }
        req
    }

    fn fields(&mut self, ui: &mut egui::Ui, sha: &str, host: &str) {
        let (bad_name, bad_value) = self.errors();
        // A preference or header without a value yet can be named here.
        let names = self.old.is_empty() && (self.path.is_some() || self.header());
        let old = if self.header() {
            "Hidden"
        } else if self.old.is_empty() {
            if self.path.is_some() {
                "Not set"
            } else {
                // The host's settings may not have been loaded.
                "Not set or not loaded"
            }
        } else {
            &self.old
        };
        let mut rows = Vec::new();
        if !names {
            rows.push(("Setting", self.key.as_str(), true));
        }
        if !self.add {
            rows.push(("Now", old, !self.old.is_empty()));
        }
        if let Some(path) = &self.path {
            rows.push(("Repository", path, true));
        } else if !sha.is_empty() {
            rows.push(("Settings file SHA-256", short(sha), true));
        }
        field::facts(ui, &rows);
        if names && self.header() {
            let mut name = self.key[TELEMETRY_HEADER.len()..].to_string();
            if Field::new("Header")
                .mono()
                .hint("x-api-key")
                .error(bad_name)
                .text(ui, &mut name)
                .changed()
            {
                self.key = format!("{TELEMETRY_HEADER}{name}");
            }
        } else if names {
            Field::new("Setting")
                .mono()
                .hint("vulnetix.sweep")
                .text(ui, &mut self.key);
        }
        let tightens = REMOTE_KEYS
            .iter()
            .any(|(_, k, mode)| *k == self.key && *mode == "tighten");
        let mut help = String::new();
        if self.header() {
            help.push_str("env: and the name of a variable on the host. Blank removes it. ");
        } else if self.path.is_some() {
            help.push_str("Blank clears it. ");
        } else if tightens {
            help.push_str("The host only accepts a safer value. ");
        }
        if self.path.is_none() && !sha.is_empty() && !self.everywhere {
            help.push_str(&format!(
                "Saved only if the file on {host} has not changed since it was read."
            ));
        }
        let f = Field::new("New value").help(help.trim_end());
        match self.shape() {
            Shape::Choice(all) => {
                let other = self.value.clone();
                f.fallback(other).segments(ui, &mut self.value, all);
            }
            Shape::Whole(a, b) if self.value.trim() == self.old => {
                // A stored value out of range is not questioned until edited.
                let num = Num::whole(a, b).blank();
                if num.ok(&self.value) {
                    f.number(ui, &mut self.value, num);
                } else {
                    f.mono().text(ui, &mut self.value);
                }
            }
            Shape::Whole(a, b) => {
                f.number(ui, &mut self.value, Num::whole(a, b));
            }
            Shape::Text => {
                f.mono().error(bad_value).text(ui, &mut self.value);
            }
        }
        if self.key == "telemetry.otlp_endpoint" && self.path.is_none() {
            let to = [(false, host), (true, "Every host")];
            Field::new("Save to").segments(ui, &mut self.everywhere, &to);
        }
    }
}

/// Why a session cannot be dispatched to the node now.
fn dispatch_off(host: &kls_store::HostInfo, revoked: bool, g: &Gates) -> Option<&'static str> {
    let c = &host.capabilities;
    if revoked || !(c.remote_control || c.harness_only) {
        Some("No rc on host")
    } else if !g.online {
        Some("Offline")
    } else if g.stopped {
        Some("Factory stopped")
    } else {
        None
    }
}

#[derive(Default)]
struct CloneForm {
    open: bool,
    forge_host: String,
    owner: String,
    name: String,
    depth: String,
}

impl CloneForm {
    fn depth() -> Num<'static> {
        Num::whole(1, 100_000).unit("commits").blank()
    }

    fn forge(&self) -> &str {
        match self.forge_host.trim() {
            "" => "github.com",
            f => f,
        }
    }

    fn params(&self) -> Params {
        let mut p = vec![
            ("forge_host", self.forge().to_string()),
            ("owner", self.owner.trim().to_string()),
            ("name", self.name.trim().to_string()),
        ];
        if !self.depth.trim().is_empty() {
            p.push(("depth", self.depth.trim().to_string()));
        }
        p
    }

    fn say(&self) -> (String, bool) {
        let (o, n) = (self.owner.trim(), self.name.trim());
        if o.is_empty() || n.is_empty() {
            ("Enter an owner and a name".into(), false)
        } else if !Self::depth().ok(&self.depth) {
            ("Change the depth to continue".into(), false)
        } else {
            (format!("{}/{o}/{n}", self.forge()), true)
        }
    }
}

struct InstallForm {
    product: String,
    method: String,
    version: String,
    profile: String,
}

/// The products the host can install.
const INSTALLABLE: [&str; 3] = ["cli", "sensor", "broker"];

fn absent(st: &hosts::ProductStatus) -> bool {
    st.state.is_empty() || st.state == "absent"
}

/// The release of a product to ask for: the host's latest, and for the
/// broker this server's own when the host knows none.
fn release(id: &str, st: &hosts::ProductStatus) -> String {
    if id == "broker" && st.latest.is_empty() {
        format!("v{}", env!("CARGO_PKG_VERSION"))
    } else {
        st.latest.clone()
    }
}

/// belai refuses to upgrade a directly installed broker without a version.
fn upgrade_params(id: &str, st: &hosts::ProductStatus) -> Params {
    let mut p = vec![("product", id.to_string())];
    if id == "broker" {
        p.push(("version", release(id, st)));
    }
    p
}

impl InstallForm {
    fn new(inv: &Inventory, id: &str) -> Self {
        let st = inv.product(id).cloned().unwrap_or_default();
        Self {
            product: id.into(),
            method: if st.install_method.is_empty() {
                "brew".into()
            } else {
                st.install_method.clone()
            },
            version: release(id, &st),
            profile: String::new(),
        }
    }

    /// The products to choose from: those not on the host yet.
    fn offered(&self, inv: &Inventory) -> Vec<(&'static str, &'static str)> {
        INSTALLABLE
            .into_iter()
            .filter(|id| *id == self.product || inv.product(id).is_none_or(absent))
            .map(|id| (id, product_name(id)))
            .collect()
    }

    fn params(&self) -> Params {
        let mut p = vec![("product", self.product.clone())];
        if self.product == "cli" {
            p.push(("method", self.method.clone()));
        }
        if !self.version.trim().is_empty() {
            p.push(("version", self.version.trim().to_string()));
        }
        if self.product == "sensor" && !self.profile.trim().is_empty() {
            p.push(("profile", self.profile.trim().to_string()));
        }
        p
    }

    /// Holds back only what the host always refuses.
    fn say(&self) -> (&'static str, bool) {
        if self.product == "sensor" && self.profile.trim().is_empty() {
            ("Enter the sensor profile to continue", false)
        } else if self.direct() && self.version.trim().is_empty() {
            ("Enter the version to download", false)
        } else {
            (AFTER_PREVIEW, true)
        }
    }

    fn direct(&self) -> bool {
        self.product == "cli" && self.method == "direct"
    }

    fn version_help(&self) -> &'static str {
        match self.product.as_str() {
            "cli" if self.direct() => "The release to download, such as v1.2.3.",
            "cli" => "Homebrew and Scoop always install their latest.",
            "sensor" => "Needed unless the sensor program is already on the host.",
            _ => "The release to install, such as v1.2.3.",
        }
    }
}

/// Uninstall of a sensor whose profile is locked: the host refuses without a
/// one-time code the console makes for that device.
struct UninstallForm {
    product: String,
    code: String,
}

impl UninstallForm {
    fn params(&self) -> Params {
        vec![
            ("product", self.product.clone()),
            ("code", self.code.trim().to_string()),
        ]
    }
}

/// Relaunch the host's `belai rc` with new flags (belai's rc_restart with
/// relaunch parameters). `was` is what the host reported when it opened.
#[derive(Clone, Debug, Default, PartialEq)]
struct RelaunchForm {
    flags: RelaunchFlags,
    was: RelaunchFlags,
    force_after_s: String,
    /// Keep these flags for the next start (rc_restart's `persist`).
    keep: bool,
    /// The host's rc saves a relaunch's flags and takes `persist`.
    keeps: bool,
    /// The flags the host's rc starts with now, by rc_restart param.
    saved: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct RelaunchFlags {
    web_controls: bool,
    guardrails_off: bool,
    project_settings: bool,
    web_shell: bool,
    no_clone: bool,
    max: String,
    max_workers: String,
    reserved: String,
    idle_s: String,
}

impl RelaunchFlags {
    fn of(inv: &Inventory) -> Self {
        let (g, l) = (&inv.gates, &inv.limits);
        let n = |v: u32| if v == 0 { String::new() } else { v.to_string() };
        RelaunchFlags {
            web_controls: g.web_controls,
            guardrails_off: g.allow_guardrails_off,
            project_settings: g.web_project_settings,
            web_shell: g.web_shell,
            no_clone: g.no_clone,
            max: n(l.max_sessions),
            max_workers: n(l.max_workers),
            reserved: l.reserved_workers.to_string(),
            idle_s: n(l.idle_s),
        }
    }
}

impl RelaunchForm {
    fn of(inv: &Inventory) -> Self {
        let f = RelaunchFlags::of(inv);
        RelaunchForm {
            flags: f.clone(),
            was: f,
            force_after_s: "300".into(),
            keep: true,
            keeps: inv.gates.keeps_flags,
            saved: inv.gates.saved_flags.clone(),
        }
    }

    /// rc_restart's parameters: the drain, the flags that changed (so the
    /// host keeps the rest of its argv as it is), and `persist=false` when
    /// they are for this relaunch only. A host whose rc does not keep flags
    /// never gets `persist`: it refuses params it does not know.
    fn params(&self) -> Vec<(&'static str, String)> {
        let mut out = vec![("force_after_s", self.force_after_s.trim().to_string())];
        out.extend(self.changes());
        if self.keeps && !self.keep {
            out.push(("persist", "false".into()));
        }
        out
    }

    /// The flags that differ from what the host reported.
    fn changes(&self) -> Vec<(&'static str, String)> {
        let (f, w) = (&self.flags, &self.was);
        let mut out = Vec::new();
        let b = |v: bool| v.to_string();
        for (k, now, was) in [
            ("web_controls", f.web_controls, w.web_controls),
            (
                "web_allow_guardrails_off",
                f.guardrails_off,
                w.guardrails_off,
            ),
            (
                "web_project_settings",
                f.project_settings,
                w.project_settings,
            ),
            ("web_shell", f.web_shell, w.web_shell),
            ("no_clone", f.no_clone, w.no_clone),
        ] {
            if now != was {
                out.push((k, b(now)));
            }
        }
        for (k, now, was) in [
            ("max", &f.max, &w.max),
            ("max_workers", &f.max_workers, &w.max_workers),
            ("factory_reserved_workers", &f.reserved, &w.reserved),
            ("idle_s", &f.idle_s, &w.idle_s),
        ] {
            if now.trim() != was.trim() && !now.trim().is_empty() {
                out.push((k, now.trim().to_string()));
            }
        }
        out
    }

    /// Why the form cannot be sent yet.
    fn problem(&self) -> Option<&'static str> {
        let f = &self.flags;
        if f.guardrails_off && !f.web_controls {
            return Some("Guardrails off needs web controls");
        }
        let num = |s: &str| s.trim().is_empty() || s.trim().parse::<u32>().is_ok();
        if ![
            &f.max,
            &f.max_workers,
            &f.reserved,
            &f.idle_s,
            &self.force_after_s,
        ]
        .iter()
        .all(|s| num(s))
        {
            return Some("Caps take whole numbers");
        }
        if self.changes().is_empty() {
            return Some("Nothing changed");
        }
        None
    }
}

struct PartsForm {
    product: String,
    /// What the firewall can cover: id and name.
    parts: Vec<(String, String)>,
    on: Vec<String>,
    purge: bool,
    scope: String,
    /// The repository of a project scope.
    path: String,
}

const FIREWALLS: [&str; 2] = ["package_firewall", "ai_firewall"];

impl PartsForm {
    fn new(inv: &Inventory, id: &str) -> Self {
        let parts = inv.product(id).map(|s| s.parts.clone()).unwrap_or_default();
        Self {
            product: id.into(),
            on: parts
                .iter()
                .filter(|t| t.on)
                .map(|t| t.id.clone())
                .collect(),
            parts: parts
                .into_iter()
                .map(|t| {
                    let name = if t.label.is_empty() {
                        t.id.clone()
                    } else {
                        t.label
                    };
                    (t.id, name)
                })
                .collect(),
            purge: false,
            scope: "user".into(),
            path: String::new(),
        }
    }

    fn ai(&self) -> bool {
        self.product == "ai_firewall"
    }

    fn params(&self) -> Params {
        // In the host's order, whatever order they were picked in.
        let on: Vec<&str> = self
            .parts
            .iter()
            .map(|(id, _)| id.as_str())
            .filter(|id| self.on.iter().any(|x| x == id))
            .collect();
        let mut p = vec![("product", self.product.clone()), ("on", on.join(","))];
        if self.ai() {
            p.push(("scope", self.scope.clone()));
            if self.scope == "project" {
                p.push(("path", self.path.clone()));
            }
        } else {
            p.push(("purge", self.purge.to_string()));
        }
        p
    }

    fn say(&self, host: &str) -> (String, bool) {
        if self.ai() && self.scope == "project" && self.path.is_empty() {
            return ("Choose a repository".into(), false);
        }
        match self.on.len() {
            // The host refuses a purge that keeps something.
            n if n > 0 && self.purge && !self.ai() => {
                ("Clear every ecosystem to purge".into(), false)
            }
            0 => (format!("Nothing will be covered on {host}"), true),
            n => (format!("{n} covered on {host}"), true),
        }
    }
}

/// The button that runs a previewed action, and whether it removes something.
fn run_verb(kind: &str) -> (&'static str, bool) {
    match kind {
        "product_install" => ("Run install", false),
        "product_upgrade" | "belai_upgrade" => ("Run upgrade", false),
        "product_uninstall" => ("Run uninstall", true),
        "product_configure" => ("Apply change", false),
        "product_auth" => ("Sign in", false),
        "rc_restart" => ("Restart", false),
        "repo_clone" => ("Clone", false),
        "shell_exec" => ("Run command", false),
        _ => ("Run", false),
    }
}

/// Whether the host name is typed before this action runs.
fn needs_name(r: &HostActionRow) -> bool {
    r.class_enum()
        .is_some_and(|c| matches!(c, Class::Provision | Class::Shell))
}

pub struct HostScreen {
    node_id: String,
    tab: Tab,
    item: Option<String>,
    view: Loader<HostView>,
    sessions: Loader<Vec<Session>>,
    lines: Option<(String, Loader<Vec<kls_core::hosts::HostActionLine>>)>,
    inbox: Arc<Mutex<Vec<Msg>>>,
    preview: Option<Preview>,
    edit: Option<ConfigEdit>,
    clone: CloneForm,
    parts: Option<PartsForm>,
    install: Option<InstallForm>,
    uninstall: Option<UninstallForm>,
    repo_filter: String,
    /// The node's machine as readiness scans saw it (Repos tab).
    readiness: Loader<Option<Arc<kls_readiness::node::NodeReadiness>>>,
    /// The repository the Repos inspector shows.
    repo_sel: Option<String>,
    agents_repo: Option<String>,
    log_lines: u32,
    plan_sel: Option<String>,
    plan_previews: Vec<String>,
    plan_typed: String,
    new_step_kind: String,
    new_step_params: String,
    reason: String,
    shell_argv: String,
    sched_form: Option<ScheduleForm>,
    /// Cron edits in progress, by schedule id.
    sched_cron: std::collections::HashMap<String, String>,
    /// A hook or MCP install armed by its first click.
    lib_armed: Option<String>,
    /// A hook install waiting on its files' confirmation (P5 item 1).
    lib_files: Option<crate::screens::library::FilesConfirm>,
    /// A dispatch just asked for, with its directory ("" = not chosen).
    dispatch: Option<String>,
    rename: Option<String>,
    revoke_armed: bool,
    trust_dir: String,
    /// Sessions tab filtered to a repo (Repos row menu).
    session_cwd: Option<String>,
    /// Config tab scope: None is global, Some(path) a project.
    config_scope: Option<String>,
    /// The plan-run step whose log is shown (HM-9).
    run_lines: Option<(String, Loader<Vec<kls_core::hosts::HostActionLine>>)>,
    /// The Relaunch with new flags dialog.
    relaunch: Option<RelaunchForm>,
    /// Open that dialog once the inventory is in (Fleet row's Relaunch).
    relaunch_wanted: bool,
}

const RELOAD: [&str; 5] = ["host.", "node.", "factory.", "a2a.", "audit.appended"];

impl HostScreen {
    fn new(model: &Model, t: Target) -> Self {
        let node = t.node.clone();
        let view = Loader::new(model, &RELOAD, move |core| {
            let n = node.clone();
            async move { hosts::view(&core, &n).await }
        });
        let node = t.node.clone();
        let readiness = Loader::new(model, &["readiness.", "node."], move |core| {
            let n = node.clone();
            async move {
                let Some(node) = core.store().node(&n).await? else {
                    return Ok(None);
                };
                Ok(kls_readiness::node::of_node(&core, &node)
                    .await?
                    .map(Arc::new))
            }
        });
        let node = t.node.clone();
        let sessions = Loader::new(model, &["session."], move |core| {
            let n = node.clone();
            async move {
                core.store()
                    .sessions(&SessionQuery {
                        node_id: Some(n),
                        limit: 200,
                        ..Default::default()
                    })
                    .await
            }
        });
        let mut s = HostScreen {
            node_id: t.node,
            tab: Tab::Overview,
            item: None,
            view,
            sessions,
            lines: None,
            inbox: Arc::default(),
            preview: None,
            edit: None,
            clone: CloneForm::default(),
            parts: None,
            install: None,
            uninstall: None,
            repo_filter: String::new(),
            readiness,
            repo_sel: None,
            agents_repo: None,
            log_lines: 200,
            plan_sel: None,
            plan_previews: Vec::new(),
            plan_typed: String::new(),
            new_step_kind: "product_probe".into(),
            new_step_params: String::new(),
            reason: String::new(),
            shell_argv: String::new(),
            sched_form: None,
            sched_cron: Default::default(),
            lib_armed: None,
            lib_files: None,
            dispatch: None,
            rename: None,
            revoke_armed: false,
            trust_dir: String::new(),
            session_cwd: None,
            config_scope: None,
            run_lines: None,
            relaunch: None,
            relaunch_wanted: false,
        };
        s.focus(t.tab, t.item);
        s
    }

    fn focus(&mut self, tab: Tab, item: Option<String>) {
        self.tab = tab;
        if tab == Tab::Agents
            && let Some(i) = &item
        {
            self.agents_repo = Some(i.clone());
        }
        if tab == Tab::Provision && item.as_deref() == Some(RELAUNCH_ITEM) {
            self.relaunch_wanted = true;
        }
        self.item = item;
    }

    fn origin(&self) -> Origin {
        let mut o = Origin::owner(self.tab.slug());
        o.reason = self.reason.trim().to_string();
        o
    }

    /// Requests an action now (read and config kinds).
    fn request(&self, model: &Model, kind: &str, params: &[(&str, &str)]) {
        let mut req = ActionRequest::new(&self.node_id, kind, self.origin());
        for (k, v) in params {
            req = req.param(k, v);
        }
        model.act(move |m| async move {
            hosts::request_action(m.core(), req).await?;
            Ok(None)
        });
    }

    /// Asks the host for a dry run, then opens the confirm dialog on it.
    fn preview(&self, model: &Model, kind: &str, params: &[(&str, &str)], title: &str) {
        let mut req = ActionRequest::new(&self.node_id, kind, self.origin()).dry();
        for (k, v) in params {
            req = req.param(k, v);
        }
        let inbox = self.inbox.clone();
        let title = title.to_string();
        model.act(move |m| async move {
            let row = hosts::request_action(m.core(), req).await?;
            inbox.lock().unwrap().push(Msg::Preview {
                action_id: row.id,
                title,
            });
            m.egui_ctx().request_repaint();
            Ok(None)
        });
    }

    fn preview_form(&self, model: &Model, kind: &str, params: Params, title: &str) {
        let params: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
        self.preview(model, kind, &params, title);
    }

    /// A gated button. Returns true when clicked.
    fn gated(&self, ui: &mut egui::Ui, g: &Gates, kind: &str, icon: &str, text: &str) -> bool {
        match g.state(kind) {
            GateState::Hidden => false,
            GateState::Disabled(why) => {
                let lock = if why.starts_with("Host gate") {
                    icons::LOCK_SIMPLE
                } else {
                    icon
                };
                ui.add_enabled(false, egui::Button::new(icons::label(lock, text)))
                    .on_disabled_hover_text(why);
                false
            }
            GateState::Enabled => kit::ghost_button(ui, &icons::label(icon, text)).clicked(),
        }
    }

    /// Draws the view. Returns false when the person went back to Fleet.
    fn ui(&mut self, ui: &mut egui::Ui, model: &Model, snap: &Snapshot) -> bool {
        for m in std::mem::take(&mut *self.inbox.lock().unwrap()) {
            match m {
                Msg::Preview { action_id, title } => {
                    self.preview = Some(Preview {
                        action_id,
                        title,
                        typed: String::new(),
                    })
                }
                Msg::PlanPreviews(ids) => self.plan_previews = ids,
            }
        }
        let p = palette(ui.ctx());
        let view = match self.view.get() {
            Some(Ok(v)) => v,
            Some(Err(e)) => {
                ui.colored_label(p.red, e);
                return self.back(ui);
            }
            None => {
                ui.spinner();
                return true;
            }
        };
        let Some(node) = view.node.clone() else {
            kit::empty(ui, icons::HARD_DRIVES, "Unknown node");
            return self.back(ui);
        };
        let g = Gates::of(&view);
        if self.relaunch_wanted
            && let Some((_, inv)) = &view.inventory
        {
            self.relaunch_wanted = false;
            self.relaunch = Some(RelaunchForm::of(inv));
        }
        let mut keep = true;
        self.header(ui, model, snap, &view, &node, &g, &mut keep);
        self.banners(ui, &view);
        let tabs = Tab::for_kind(&node.kind);
        if !tabs.contains(&self.tab) {
            self.tab = Tab::Overview;
        }
        ui.horizontal_wrapped(|ui| {
            for &t in tabs {
                if kit::tab(ui, &icons::label(t.icon(), t.title()), self.tab == t).clicked() {
                    self.tab = t;
                }
            }
        });
        ui.add_space(10.0);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| match self.tab {
                Tab::Overview => self.overview(ui, model, &view, &g),
                Tab::Products => self.products(ui, model, &view, &g),
                Tab::Repos => self.repos(ui, model, &view, &g),
                Tab::Agents => self.agents(ui, model, &view, &g),
                Tab::Schedules => self.schedules(ui, model, &view, &g),
                Tab::Library => self.library(ui, model, &view, &node, &g),
                Tab::Config => self.config(ui, model, &view, &g),
                Tab::Sessions => self.sessions_tab(ui, model, &view, &g),
                Tab::Provision => self.provision(ui, model, &view, &g, &node.name),
                Tab::Diagnostics => self.diagnostics(ui, model, &view, &g, &node),
                Tab::Audit => self.audit(ui, model, &view),
            });
        self.preview_dialog(ui.ctx(), model, &view, &node.name);
        let inv = view
            .inventory
            .as_ref()
            .map(|(_, i)| i.clone())
            .unwrap_or_default();
        self.edit_dialog(ui.ctx(), model, &inv, &node.name);
        self.relaunch_dialog(ui.ctx(), model, &g, &node.name);
        self.parts_dialog(ui.ctx(), model, &inv, &node.name);
        self.install_dialog(ui.ctx(), model, &inv, &node.name);
        self.uninstall_dialog(ui.ctx(), model, &node.name);
        self.clone_dialog(ui.ctx(), model);
        if let Some(cwd) = self.dispatch.take() {
            let preset = crate::screens::sessions::Preset {
                node_id: self.node_id.clone(),
                cwd,
                dirs: inv.repos.iter().map(|r| r.path.clone()).collect(),
                origin: self.origin(),
            };
            crate::screens::sessions::open_on_host(model, preset);
        }
        self.rename_dialog(ui.ctx(), model, &node);
        if self.revoke_dialog(ui.ctx(), model, &node) {
            keep = false;
        }
        keep
    }

    fn rename_dialog(&mut self, ctx: &egui::Context, model: &Model, node: &kls_store::Node) {
        let Some(mut name) = self.rename.take() else {
            return;
        };
        match crate::fleet::rename_dialog(ctx, &node.name, &mut name) {
            Act::Go => {
                let (id, n, o) = (self.node_id.clone(), name.trim().to_string(), self.origin());
                model.act(move |m| async move {
                    hosts::rename_node(m.core(), &id, &n, o).await?;
                    Ok(None)
                });
            }
            Act::Close => {}
            _ => self.rename = Some(name),
        }
    }

    /// Returns true when the node was revoked (the view goes back to Fleet).
    fn revoke_dialog(
        &mut self,
        ctx: &egui::Context,
        model: &Model,
        node: &kls_store::Node,
    ) -> bool {
        if !self.revoke_armed {
            return false;
        }
        let act = crate::fleet::revoke_dialog(ctx, &node.name);
        if act == Act::Go {
            let (id, o) = (self.node_id.clone(), self.origin());
            let why = if o.reason.is_empty() {
                "revoked from the host view".to_string()
            } else {
                format!("revoked from the host view: {}", o.reason)
            };
            model.act(move |m| async move {
                let changed = m.hub.revoke(&id, &why).await?;
                hosts::record_revoke(m.core(), &id, changed, o).await?;
                Ok(Some(Notice::Info("Node revoked".into())))
            });
        }
        if matches!(act, Act::Go | Act::Close) {
            self.revoke_armed = false;
        }
        act == Act::Go
    }

    fn back(&mut self, ui: &mut egui::Ui) -> bool {
        !kit::ghost_button(ui, &icons::label(icons::ARROW_LEFT, "Fleet")).clicked()
    }

    #[allow(clippy::too_many_arguments)]
    fn header(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        snap: &Snapshot,
        view: &HostView,
        node: &kls_store::Node,
        g: &Gates,
        keep: &mut bool,
    ) {
        let p = palette(ui.ctx());
        let now = kls_store::now_ms();
        let broker = node.kind == "broker";
        ui.horizontal(|ui| {
            if kit::ghost_button(ui, &icons::label(icons::ARROW_LEFT, "Fleet")).clicked() {
                *keep = false;
            }
            ui.label(
                RichText::new(format!("System / Fleet / {}", node.name))
                    .small()
                    .color(p.muted),
            );
        });
        let inv = view.inventory.as_ref().map(|(_, i)| i);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(icons::HARD_DRIVES)
                    .size(24.0)
                    .color(p.gold_text),
            );
            ui.label(RichText::new(&node.name).size(24.0).strong())
                .on_hover_text(&node.id);
            let (txt, st) = if node.revoked_at.is_some() {
                ("Revoked", "revoked")
            } else if snap.online.contains(&node.id) || view.online {
                ("Online", "online")
            } else {
                ("Offline", "offline")
            };
            let c = kit::status_color(&p, st);
            kit::dot(ui, c);
            ui.label(RichText::new(txt).color(c));
            kit::tag(ui, crate::fleet::kind_label(&node.kind));
            if !node.host.hostname.is_empty() {
                ui.label(kit::mono(&node.host.hostname, 12.0, p.text));
            }
            ui.label(kit::mono(
                &format!("{}/{}", node.host.os, node.host.arch),
                12.0,
                p.muted,
            ));
            let (program, ver) = if broker {
                let v = inv
                    .and_then(|i| i.product(hosts::BROKER_PRODUCT))
                    .map(|s| s.version.clone())
                    .unwrap_or_default();
                ("kls-broker", v)
            } else {
                let v = inv
                    .map(|i| i.belai.version.clone())
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| node.host.belai_version.clone());
                ("belai", v)
            };
            if !ver.is_empty() {
                ui.label(kit::mono(&format!("{program} {ver}"), 12.0, p.text));
            }
            if ui
                .add(
                    egui::Label::new(kit::mono(&crate::fleet::short_id(&node.id), 12.0, p.muted))
                        .sense(egui::Sense::click()),
                )
                .on_hover_text(format!("{}\nClick to copy", node.id))
                .clicked()
            {
                ui.ctx().copy_text(node.id.clone());
            }
            if let Some(i) = inv.filter(|i| i.belai.update_available) {
                kit::chip(ui, &format!("↑ {}", i.belai.latest), p.gold_text);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.spacing_mut().interact_size.y = field::HEIGHT;
            if !broker {
                let level = g.level.map(Level::as_str).unwrap_or("not reported");
                kit::chip(ui, &format!("gate: {level}"), p.cyan)
                    .on_hover_text("belai rc --keleustes-manage");
                let shell = if g.shell { "shell on" } else { "shell off" };
                kit::chip(ui, &icons::label(icons::LOCK_SIMPLE, shell), p.muted);
                let c = &node.host.capabilities;
                for (on, t) in [
                    (c.remote_control, "rc"),
                    (c.gh_authenticated, "gh"),
                    (c.terminal, "terminal"),
                ] {
                    kit::tag(ui, &format!("{t} {}", if on { "✓" } else { "✗" }));
                }
            }
            match view.report_state(now) {
                hosts::ReportState::Reported(at) => {
                    ui.label(
                        RichText::new(format!("reported {}", fmt::ago(now, at))).color(p.muted),
                    )
                    .on_hover_text(fmt::when(at));
                }
                hosts::ReportState::Waiting { .. } => {
                    ui.label(RichText::new("waiting for its first report").color(p.muted));
                }
                hosts::ReportState::NotReporting(why) => {
                    ui.label(RichText::new("not reported").color(p.amber))
                        .on_hover_text(why);
                }
            }
            if self.gated(
                ui,
                g,
                "inventory_refresh",
                icons::ARROW_CLOCKWISE,
                "Refresh",
            ) {
                self.request(model, "inventory_refresh", &[]);
            }
            let live = node.revoked_at.is_none();
            let off = dispatch_off(&node.host, !live, g);
            if ui
                .add_enabled(
                    off.is_none(),
                    egui::Button::new(icons::label(icons::PLAY, "Dispatch")),
                )
                .on_disabled_hover_text(off.unwrap_or_default())
                .clicked()
            {
                self.dispatch = Some(String::new());
            }
            if ui
                .add_enabled(
                    live && !g.stopped,
                    egui::Button::new(icons::label(icons::PENCIL_SIMPLE, "Rename")),
                )
                .on_disabled_hover_text("Factory stopped")
                .clicked()
            {
                self.rename = Some(node.name.clone());
            }
            if live && kit::danger_button(ui, &icons::label(icons::PROHIBIT, "Revoke")).clicked() {
                self.revoke_armed = true;
            }
            if crate::fleet::can_rejoin(node, &snap.nodes)
                && ui
                    .button(icons::label(icons::ARROW_CLOCKWISE, "Rejoin"))
                    .on_hover_text("Join this host again")
                    .clicked()
            {
                model.notify(Notice::Rejoin(node.id.clone()));
            }
            Field::bare("Reason for the audit log")
                .width(220.0)
                .text(ui, &mut self.reason);
        });
        if !view.online {
            ui.colored_label(
                p.amber,
                icons::label(icons::WARNING, "Offline: last inventory"),
            );
        }
        ui.add_space(6.0);
    }

    fn banners(&self, ui: &mut egui::Ui, view: &HostView) {
        let p = palette(ui.ctx());
        if !view.control.mode.running() {
            ui.colored_label(
                p.red,
                icons::label(icons::POWER, "Factory stopped: changes blocked"),
            );
        }
        if view.control.a2a_blackout {
            ui.colored_label(p.amber, icons::label(icons::BROADCAST, "A2A blackout"));
        }
    }

    // ---- overview ---------------------------------------------------------------------

    fn overview(&mut self, ui: &mut egui::Ui, model: &Model, view: &HostView, g: &Gates) {
        let p = palette(ui.ctx());
        let reported = view.inventory.is_some();
        let inv = inventory_or_card(ui, view);
        let kind = view
            .node
            .as_ref()
            .map(|n| n.kind.as_str())
            .unwrap_or("node");
        let ready = match self.readiness.get() {
            Some(Ok(r)) => r,
            _ => None,
        };
        ui.columns(3, |cols| {
            kit::section(
                &mut cols[0],
                icons::PULSE,
                "Health",
                false,
                |_| {},
                |ui| {
                    if let Some(r) = &ready {
                        let open = r.machine_actions.len()
                            + r.repos.iter().map(|x| x.actions.len()).sum::<usize>();
                        status_line(
                            ui,
                            open == 0,
                            &format!("readiness {open} open · {} repos", r.repos.len()),
                        );
                    }
                    let ok = inv.preflight.iter().filter(|c| c.status == "ok").count();
                    let rtt = hosts::link_rtt_ms(&view.actions)
                        .map(|ms| format!("  ≤{ms}ms"))
                        .unwrap_or_default();
                    status_line(ui, view.online, &format!("link{rtt}"));
                    if let Some(left) = inv.cert_left_ms(kls_store::now_ms()) {
                        status_line(ui, left > CERT_WARN_MS, &format!("cert {}", days(left)));
                    }
                    if !inv.preflight.is_empty() {
                        status_line(
                            ui,
                            ok == inv.preflight.len(),
                            &format!("preflight {ok}/{}", inv.preflight.len()),
                        );
                    }
                    if !inv.tools.is_empty() {
                        let up = inv.tools.iter().filter(|t| t.ok).count();
                        status_line(
                            ui,
                            up > 0,
                            &format!("runtimes {up}/{} installed", inv.tools.len()),
                        );
                    }
                    ui.horizontal_wrapped(|ui| {
                        for t in &inv.tools {
                            let c = if t.ok { p.green } else { p.muted };
                            ui.label(
                                RichText::new(format!(
                                    "{} {}",
                                    if t.ok { "✓" } else { "○" },
                                    t.name
                                ))
                                .color(c),
                            )
                            .on_hover_text(if t.ok {
                                "installed"
                            } else {
                                "not installed"
                            });
                        }
                    });
                },
            );
            kit::section(
                &mut cols[1],
                icons::PACKAGE,
                "Products",
                false,
                |_| {},
                |ui| {
                    for id in products_of(kind) {
                        let (state, version) = product_word(reported, inv.product(id));
                        ui.horizontal(|ui| {
                            ui.label(icons::label(product_icon(id), product_name(id)));
                            ui.label(RichText::new(state).color(state_color(&p, state)));
                            ui.label(kit::mono(version, 12.0, p.muted));
                        });
                    }
                },
            );
            kit::section(
                &mut cols[2],
                icons::CPU,
                "Load",
                false,
                |_| {},
                |ui| {
                    let l = &inv.limits;
                    let pair = |a: u32, b: u32| {
                        if b == 0 {
                            format!("{a} live")
                        } else {
                            format!("{a} / {b}")
                        }
                    };
                    // Live counts come from WP-B HostStatus when the host sends it.
                    let (sess, work) = match &view.status {
                        Some((_, s)) => (
                            s.running_sessions,
                            s.workers
                                .iter()
                                .filter(|w| !matches!(w.state.as_str(), "stopped" | "failed"))
                                .count() as u32,
                        ),
                        None => (l.sessions, l.workers),
                    };
                    if kind == "broker" {
                        ui.label(
                            RichText::new("A broker serves models: see Local models")
                                .color(p.muted),
                        );
                        return;
                    }
                    if !reported && view.status.is_none() {
                        ui.label(RichText::new("not reported").color(p.muted));
                        return;
                    }
                    ui.label(format!("sessions {}", pair(sess, l.max_sessions)));
                    ui.label(format!("workers  {}", pair(work, l.max_workers)));
                    ui.label(format!("jobs     {}", pair(l.jobs, l.max_jobs)));
                    if reported {
                        let disk = match inv.disk.sessions {
                            0 => "none".to_string(),
                            n => bytes(n),
                        };
                        ui.label(format!("disk sessions {disk}"));
                    }
                },
            );
        });
        if !view.plan_limits.is_empty() {
            // Row 48: routing skips this host while a window is nearly used.
            ui.add_space(10.0);
            kit::section(
                ui,
                icons::GAUGE,
                "Plan limits",
                false,
                |_| {},
                |ui| crate::fleet::plan_limits_ui(ui, &view.plan_limits),
            );
        }
        ui.add_space(10.0);
        let waiting: Vec<HostActionRow> = view
            .actions
            .iter()
            .filter(|a| a.state == "needs_human")
            .cloned()
            .collect();
        kit::section(
            ui,
            icons::HAND_PALM,
            "Needs you",
            !waiting.is_empty(),
            |_| {},
            |ui| {
                let open: Vec<&kls_store::readiness::ReadinessAction> = ready
                    .iter()
                    .flat_map(|r| {
                        r.machine_actions
                            .iter()
                            .chain(r.repos.iter().flat_map(|x| x.actions.iter()))
                    })
                    .collect();
                if waiting.is_empty() && !inv.belai.update_available && open.is_empty() {
                    kit::empty(ui, icons::CHECK, "Nothing");
                }
                for a in open.iter().take(5) {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(icons::label(icons::LIST_CHECKS, &a.title));
                        kit::tag(ui, &a.severity);
                        if !a.repo_path.is_empty() {
                            ui.label(kit::mono(&a.repo_path, 12.0, p.muted));
                        }
                        if kit::ghost_button(ui, &icons::label(icons::ARROW_RIGHT, "Open"))
                            .clicked()
                        {
                            if a.repo_path.is_empty() {
                                model.go(crate::Screen::Readiness, Some(a.id.clone()));
                            } else {
                                self.repo_sel = Some(a.repo_path.clone());
                                self.tab = Tab::Repos;
                            }
                        }
                    });
                }
                if open.len() > 5 {
                    ui.label(
                        RichText::new(format!("and {} more readiness actions", open.len() - 5))
                            .color(p.muted),
                    );
                }
                for a in &waiting {
                    let h = a.handoff().unwrap_or_default();
                    ui.horizontal_wrapped(|ui| {
                        ui.label(icons::label(
                            icons::HAND_PALM,
                            &format!("{} {}", a.kind.replace('_', " "), param(a, "product")),
                        ));
                        kit::tag(ui, &h.reason);
                        ui.label(kit::mono(&h.command, 12.0, p.text));
                        if kit::ghost_button(ui, &icons::label(icons::COPY, "Copy command"))
                            .clicked()
                        {
                            ui.ctx().copy_text(h.command.clone());
                        }
                        let checking = !h.check_action.is_empty();
                        if ui
                            .add_enabled(
                                !checking && g.online,
                                egui::Button::new(icons::label(icons::CHECK, "Done")),
                            )
                            .on_disabled_hover_text(if checking { "Checking" } else { "Offline" })
                            .clicked()
                        {
                            let (id, o) = (a.id.clone(), self.origin());
                            model.act(move |m| async move {
                                hosts::handoff_done(m.core(), &id, o).await?;
                                Ok(None)
                            });
                        }
                    });
                }
                if inv.belai.update_available {
                    ui.horizontal(|ui| {
                        ui.label(icons::label(
                            icons::WARNING,
                            &format!("belai {} available", inv.belai.latest),
                        ));
                        if kit::ghost_button(ui, &icons::label(icons::ARROW_RIGHT, "Provision"))
                            .clicked()
                        {
                            self.tab = Tab::Provision;
                        }
                    });
                }
            },
        );
    }

    // ---- products -------------------------------------------------------------------------

    fn products(&mut self, ui: &mut egui::Ui, model: &Model, view: &HostView, g: &Gates) {
        let p = palette(ui.ctx());
        let Some(inv) = inventory_or_state(ui, view) else {
            return;
        };
        let now = kls_store::now_ms();
        let kind = view
            .node
            .as_ref()
            .map(|n| n.kind.as_str())
            .unwrap_or("node");
        for &id in products_of(kind) {
            let reported = inv.product(id).is_some();
            let st = inv
                .product(id)
                .cloned()
                .unwrap_or_else(|| hosts::ProductStatus {
                    product: id.into(),
                    ..Default::default()
                });
            let open = self.item.as_deref() == Some(id);
            kit::section(
                ui,
                product_icon(id),
                product_name(id),
                open,
                |ui| {
                    if kit::ghost_button(ui, &icons::label(icons::ARROW_SQUARE_OUT, "Console"))
                        .on_hover_text(console_url(id))
                        .clicked()
                    {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(console_url(id)));
                    }
                },
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 14.0;
                        let (state, _) = product_word(true, reported.then_some(&st));
                        kit::dot(ui, state_color(&p, state));
                        ui.label(RichText::new(state).color(state_color(&p, state)));
                        let word = |s: &str, none: &'static str| {
                            if s.is_empty() {
                                none.to_string()
                            } else {
                                s.to_string()
                            }
                        };
                        kit::field(ui, "Version", |ui| {
                            ui.label(kit::mono(&word(&st.version, "none"), 12.0, p.text))
                        });
                        kit::field(ui, "Latest", |ui| {
                            ui.label(kit::mono(&word(&st.latest, "unknown"), 12.0, p.muted))
                        });
                        kit::field(ui, "Auth / mode", |ui| ui.label(auth_mode(&st)));
                        if !st.entitlement.is_empty() {
                            kit::field(ui, "Add-on", |ui| ui.label(&st.entitlement));
                        }
                        if !st.parts.is_empty() {
                            kit::field(ui, product_parts_label(id), |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    for t in &st.parts {
                                        kit::tag(
                                            ui,
                                            &format!("{} {}", t.id, if t.on { "✓" } else { "✗" }),
                                        );
                                    }
                                });
                            });
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        let unsupported = st.state == "unsupported";
                        if self.gated(ui, g, "product_probe", icons::ARROW_CLOCKWISE, "Probe") {
                            self.request(model, "product_probe", &[("product", id)]);
                        }
                        if unsupported {
                            return;
                        }
                        let absent = absent(&st);
                        let installable = INSTALLABLE.contains(&id);
                        if installable
                            && absent
                            && self.gated(
                                ui,
                                g,
                                "product_install",
                                icons::DOWNLOAD_SIMPLE,
                                "Install",
                            )
                        {
                            self.install = Some(InstallForm::new(&inv, id));
                        }
                        if installable
                            && !absent
                            && self.gated(ui, g, "product_upgrade", icons::ARROW_UP, "Upgrade")
                        {
                            self.preview_form(
                                model,
                                "product_upgrade",
                                upgrade_params(id, &st),
                                &format!("Upgrade {}", product_name(id)),
                            );
                        }
                        if id == "cli"
                            && !absent
                            && !st.authenticated
                            && self.gated(ui, g, "product_auth", icons::KEY, "Sign in")
                        {
                            self.preview(
                                model,
                                "product_auth",
                                &[("product", "cli")],
                                "Sign in the CLI",
                            );
                        }
                        if matches!(id, "package_firewall" | "ai_firewall") {
                            let label = if id == "ai_firewall" {
                                "Clients"
                            } else {
                                "Ecosystems"
                            };
                            if self.gated(ui, g, "product_configure", icons::SLIDERS, label) {
                                self.parts = Some(PartsForm::new(&inv, id));
                            }
                        }
                        if !absent
                            && self.gated(ui, g, "product_uninstall", icons::TRASH, "Uninstall")
                        {
                            if locked(&st) {
                                self.uninstall = Some(UninstallForm {
                                    product: id.into(),
                                    code: String::new(),
                                });
                            } else {
                                self.preview(
                                    model,
                                    "product_uninstall",
                                    &[("product", id)],
                                    &format!("Uninstall {}", product_name(id)),
                                );
                            }
                        }
                        if kit::ghost_button(ui, &icons::label(icons::COPY, "Copy diagnostics"))
                            .clicked()
                        {
                            ui.ctx()
                                .copy_text(serde_json::to_string_pretty(&st).unwrap_or_default());
                        }
                    });
                    let has_detail = !st.checks.is_empty()
                        || !st.path.is_empty()
                        || !st.units.is_empty()
                        || !st.degraded.is_empty();
                    if !has_detail {
                        ui.label(
                            RichText::new(if reported {
                                "No checks: the host's probe reported none for this product"
                            } else {
                                "No checks: the host has not reported this product"
                            })
                            .small()
                            .color(p.muted),
                        );
                        return;
                    }
                    let failing = st.checks.iter().filter(|c| c.status != "ok").count();
                    let head = match (st.checks.len(), failing) {
                        (0, _) => "Details".to_string(),
                        (n, 0) => format!("Checks · {n} ok"),
                        (n, f) => format!("Checks · {n} · {f} not ok"),
                    };
                    // Collapsed unless a link names this product; the salt
                    // drops the open state an older build left behind.
                    egui::CollapsingHeader::new(RichText::new(head).color(p.muted))
                        .id_salt(("product_checks", id))
                        .default_open(open)
                        .show(ui, |ui| {
                            for c in &st.checks {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(&c.status).color(state_color(&p, &c.status)),
                                    );
                                    ui.label(kit::mono(&c.id, 12.0, p.text));
                                    ui.label(RichText::new(&c.hint).color(p.muted));
                                });
                            }
                            if !st.path.is_empty() {
                                ui.label(kit::mono(&st.path, 12.0, p.muted));
                            }
                            for u in &st.units {
                                ui.label(kit::mono(u, 12.0, p.muted));
                            }
                            for d in &st.degraded {
                                ui.colored_label(p.amber, icons::label(icons::WARNING, d));
                            }
                            if st.probed_at_ms > 0 {
                                ui.label(
                                    RichText::new(format!(
                                        "probed {}",
                                        fmt::ago(now, st.probed_at_ms)
                                    ))
                                    .color(p.muted),
                                );
                            }
                        });
                },
            );
            ui.add_space(8.0);
        }
    }

    fn install_dialog(&mut self, ctx: &egui::Context, model: &Model, inv: &Inventory, host: &str) {
        let Some(mut f) = self.install.take() else {
            return;
        };
        let act = Dialog::new("host_install", icons::DOWNLOAD_SIMPLE, "Install a product").show(
            ctx,
            |d| {
                d.body(|ui| {
                    let offered = f.offered(inv);
                    if Field::new("Product")
                        .help(format!("On {host}"))
                        .select(ui, &mut f.product, &offered)
                        .changed()
                    {
                        f = InstallForm::new(inv, &f.product);
                    }
                    if f.product == "cli" {
                        let other = f.method.clone();
                        Field::new("Install with").fallback(other).segments(
                            ui,
                            &mut f.method,
                            &[
                                ("brew", "Homebrew"),
                                ("scoop", "Scoop"),
                                ("direct", "Direct download"),
                            ],
                        );
                    }
                    let version = Field::new("Version").mono().help(f.version_help());
                    let version = if f.direct() {
                        version.hint("v1.2.3")
                    } else {
                        version.optional().hint("Latest")
                    };
                    version.text(ui, &mut f.version);
                    if f.product == "sensor" {
                        Field::new("Profile")
                            .mono()
                            .hint("Profile id")
                            .help("The sensor profile to enrol with.")
                            .text(ui, &mut f.profile);
                    }
                });
                let (say, ready) = f.say();
                d.foot(
                    Foot::new("Preview install")
                        .icon(icons::EYE)
                        .say(say)
                        .ready(ready),
                )
            },
        );
        match act {
            Act::Go => {
                let title = format!("Install {}", product_name(&f.product));
                self.preview_form(model, "product_install", f.params(), &title);
            }
            Act::Close => {}
            _ => self.install = Some(f),
        }
    }

    fn uninstall_dialog(&mut self, ctx: &egui::Context, model: &Model, host: &str) {
        let Some(mut f) = self.uninstall.take() else {
            return;
        };
        let title = format!("Uninstall {}", product_name(&f.product));
        let act = Dialog::new("host_uninstall", icons::TRASH, &title)
            .width(480.0)
            .show(ctx, |d| {
                let first = d.opened;
                d.body(|ui| {
                    ui.label(format!(
                        "This sensor has a locked profile, so {host} asks for an uninstall code."
                    ));
                    Field::new("Uninstall code")
                        .icon(icons::LOCK_SIMPLE)
                        .mono()
                        .hint("XXXX-XXXX-XXXX")
                        .focus(first)
                        .text(ui, &mut f.code);
                });
                let ready = !f.code.trim().is_empty();
                d.foot(
                    Foot::new("Preview uninstall")
                        .icon(icons::EYE)
                        .say(if ready {
                            AFTER_PREVIEW
                        } else {
                            "Enter the code to continue"
                        })
                        .ready(ready),
                )
            });
        match act {
            Act::Go => self.preview_form(model, "product_uninstall", f.params(), &title),
            Act::Close => {}
            _ => self.uninstall = Some(f),
        }
    }

    fn parts_dialog(&mut self, ctx: &egui::Context, model: &Model, inv: &Inventory, host: &str) {
        let Some(mut f) = self.parts.take() else {
            return;
        };
        let act = Dialog::new("host_firewall", icons::SLIDERS, "Firewall coverage").show(ctx, |d| {
            d.body(|ui| {
                let offered: Vec<(&str, &str)> = FIREWALLS
                    .into_iter()
                    .filter(|id| {
                        *id == f.product || inv.product(id).is_none_or(|s| s.state != "unsupported")
                    })
                    .map(|id| (id, product_name(id)))
                    .collect();
                if Field::new("Firewall")
                    .segments(ui, &mut f.product, &offered)
                    .changed()
                {
                    f = PartsForm::new(inv, &f.product);
                }
                let label = if f.ai() {
                    "Clients covered"
                } else {
                    "Ecosystems covered"
                };
                let parts: Vec<(&str, &str)> = f
                    .parts
                    .iter()
                    .map(|(id, name)| (id.as_str(), name.as_str()))
                    .collect();
                if parts.is_empty() {
                    Field::new(label).read_only(ui, &format!("{host} has not reported any"));
                } else {
                    Field::new(label).choices(ui, &mut f.on, &parts);
                }
                if !f.ai() {
                    Field::new("Purge")
                        .help("Also removes the shared credential. Works only with nothing covered.")
                        .switch(ui, &mut f.purge);
                    return;
                }
                let scopes = [("user", "This user"), ("project", "This project")];
                Field::new("Applies to").segments(ui, &mut f.scope, &scopes);
                if f.scope == "project" {
                    let repos: Vec<(String, String)> = inv
                        .repos
                        .iter()
                        .filter(|r| r.trusted)
                        .map(|r| (r.path.clone(), repo_title(r)))
                        .collect();
                    Field::new("Repository")
                        .hint("Choose a repository")
                        .help("Trusted repositories on this host")
                        .disabled_if(
                            repos.is_empty(),
                            "This host has no trusted repository. Trust one on the Repos tab first.",
                        )
                        .select(ui, &mut f.path, &repos);
                }
            });
            let (say, ready) = f.say(host);
            d.foot(
                Foot::new("Preview change")
                    .icon(icons::EYE)
                    .say(say)
                    .ready(ready),
            )
        });
        match act {
            Act::Go => {
                let title = format!("Change {} coverage", product_name(&f.product));
                self.preview_form(model, "product_configure", f.params(), &title);
            }
            Act::Close => {}
            _ => self.parts = Some(f),
        }
    }

    /// The confirm dialog of a provision action: the host's preview, then the
    /// host name typed to confirm. Run stays disabled until the preview is in.
    fn preview_dialog(&mut self, ctx: &egui::Context, model: &Model, view: &HostView, name: &str) {
        let Some(mut pv) = self.preview.take() else {
            return;
        };
        let row = view.actions.iter().find(|a| a.id == pv.action_id);
        let title = format!("{} on {name}", pv.title);
        let (verb, danger) = run_verb(row.map_or("", |r| r.kind.as_str()));
        let mut dialog = Dialog::new("host_preview", icons::EYE, &title).width(640.0);
        if danger {
            dialog = dialog.danger();
        }
        let act = dialog.show(ctx, |d| {
            let Some(r) = row.filter(|r| r.settled()) else {
                let state = match row.map(|r| r.state.as_str()) {
                    None | Some("queued") => format!("Waiting for {name}"),
                    Some(s) => format!("{name}: {}", s.replace('_', " ")),
                };
                d.body(|ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(state);
                    });
                });
                return d.foot(Foot::new("").cancel("Close"));
            };
            if r.state != "done" {
                d.body(|ui| {
                    ui.label("The host did not make a preview, so nothing can run.");
                    let state = r.state.replace('_', " ");
                    field::facts(ui, &[("State", &state, false)]);
                });
                let why = if r.error.is_empty() {
                    "No reason was given"
                } else {
                    r.error.as_str()
                };
                return d.foot(Foot::new("").error(why).cancel("Close"));
            }
            let ask = needs_name(r);
            d.body(|ui| {
                let p = palette(ui.ctx());
                field::facts(
                    ui,
                    &[
                        ("Action", pv.title.as_str(), false),
                        ("Host", name, false),
                        ("Preview SHA-256", short(&r.preview_sha256), true),
                    ],
                );
                kit::inset(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("host_preview_json")
                        .max_height(260.0)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(
                                egui::Label::new(kit::mono(&pretty(&r.preview_json), 12.0, p.text))
                                    .wrap_mode(egui::TextWrapMode::Wrap)
                                    .selectable(true),
                            );
                        });
                });
                if ask {
                    Field::new(&format!("Type {name} to confirm"))
                        .salt("typed")
                        .text(ui, &mut pv.typed);
                }
            });
            let ok = !ask || pv.typed.trim() == name;
            let mut foot = Foot::new(verb).icon(icons::CHECK).ready(ok).say(if ok {
                "Runs exactly what the preview shows"
            } else {
                "Runs after you type the host name"
            });
            if danger {
                foot = foot.danger();
            }
            d.foot(foot)
        });
        match act {
            Act::Go => {
                let (id, typed, o) = (pv.action_id, pv.typed.trim().to_string(), self.origin());
                model.act(move |m| async move {
                    hosts::confirm(m.core(), &id, &typed, o).await?;
                    Ok(Some(Notice::Info("Queued".into())))
                });
            }
            Act::Close => {}
            _ => self.preview = Some(pv),
        }
    }

    // ---- repos ----------------------------------------------------------------------------

    fn repos(&mut self, ui: &mut egui::Ui, model: &Model, view: &HostView, g: &Gates) {
        let p = palette(ui.ctx());
        let inv = view
            .inventory
            .as_ref()
            .map(|(_, i)| i.clone())
            .unwrap_or_default();
        let ready = match self.readiness.get() {
            Some(Ok(r)) => r,
            _ => None,
        };
        if view.inventory.is_none() && ready.is_none() {
            report_card(ui, view);
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "No readiness scan covers this machine either. Scan roots are set on \
                     Readiness.",
                )
                .color(p.muted),
            );
            return;
        }
        if let Some(r) = &ready {
            self.scan_line(ui, model, r);
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().interact_size.y = field::HEIGHT;
            Field::search("Search name or path")
                .width(240.0)
                .text(ui, &mut self.repo_filter);
            if g.state("repo_trust") != GateState::Hidden {
                Field::bare("~/src/repo")
                    .icon(icons::FOLDER_SIMPLE)
                    .mono()
                    .width(220.0)
                    .text(ui, &mut self.trust_dir);
                let dir = self.trust_dir.trim().to_string();
                if self.gated(ui, g, "repo_trust", icons::FOLDER_PLUS, "Trust directory")
                    && !dir.is_empty()
                {
                    self.request(model, "repo_trust", &[("path", &dir)]);
                    self.trust_dir.clear();
                }
            }
            if self.gated(ui, g, "repo_clone", icons::CLOUD_ARROW_DOWN, "Clone repo") {
                self.clone.open = true;
            }
        });
        // belai's offered and trusted repositories, and the repositories the
        // readiness scan found on disk, one row per path.
        let mut rows: BTreeMap<&str, (Option<&hosts::HostRepo>, Option<&RepoReadiness>)> =
            BTreeMap::new();
        for r in &inv.repos {
            rows.entry(r.path.as_str()).or_default().0 = Some(r);
        }
        if let Some(rd) = &ready {
            for r in &rd.repos {
                rows.entry(r.path.as_str()).or_default().1 = Some(r);
            }
        }
        let f = self.repo_filter.to_lowercase();
        let shown: Vec<_> = rows
            .into_iter()
            .filter(|(path, (b, _))| {
                f.is_empty()
                    || path.to_lowercase().contains(&f)
                    || b.is_some_and(|b| b.name.to_lowercase().contains(&f))
            })
            .collect();
        egui::Grid::new("host-repos")
            .num_columns(9)
            .striped(true)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                for h in [
                    "Repo",
                    "Path",
                    "Upstream",
                    "Branch",
                    "Signing key",
                    "Signing enforced",
                    "Readiness",
                    "Trusted",
                    "",
                ] {
                    kit::th(ui, h);
                }
                ui.end_row();
                for (path, (b, rd)) in &shown {
                    self.repo_row(ui, model, view, g, &inv, path, *b, *rd, ready.is_some());
                    ui.end_row();
                }
            });
        if shown.is_empty() {
            kit::empty(ui, icons::GIT_BRANCH, "No repos");
        }
        let sel = self.repo_sel.clone().and_then(|s| {
            shown
                .iter()
                .find(|(p, _)| **p == s)
                .and_then(|(_, (_, r))| *r)
        });
        if let Some(r) = sel {
            ui.add_space(10.0);
            self.repo_inspector(ui, r);
        }
    }

    /// "Scanned N repositories under R roots · 3m ago · took 2.1s  Rescan".
    fn scan_line(&mut self, ui: &mut egui::Ui, model: &Model, r: &NodeReadiness) {
        let p = palette(ui.ctx());
        let now = kls_store::now_ms();
        ui.horizontal_wrapped(|ui| {
            let roots: Vec<String> = serde_json::from_str(&r.host.roots_json).unwrap_or_default();
            let mut say = format!("Scanned {} repositories", r.repos.len());
            if !roots.is_empty() {
                say.push_str(&format!(" under {}", roots.join(", ")));
            }
            if r.host.last_report_at > 0 {
                say.push_str(&format!(" · {}", fmt::ago(now, r.host.last_report_at)));
            }
            if let Some(run) = &r.last_run {
                if run.finished_at > run.started_at {
                    let s = (run.finished_at - run.started_at) as f64 / 1000.0;
                    say.push_str(&format!(" · took {s:.1}s"));
                }
                if !run.complete {
                    say.push_str(" · incomplete");
                }
            }
            ui.label(RichText::new(icons::label(icons::LIST_CHECKS, &say)).color(p.muted));
            if let Some(run) = r.last_run.as_ref().filter(|r| !r.error.is_empty()) {
                ui.label(RichText::new(icons::label(icons::WARNING, &run.error)).color(p.amber));
            }
            if kit::ghost_button(ui, &icons::label(icons::ARROW_CLOCKWISE, "Rescan"))
                .on_hover_text("Scan this machine's repositories again")
                .clicked()
            {
                let (key, local) = (r.machine_key.clone(), r.local);
                model.act(move |m| async move {
                    if local {
                        let r = kls_readiness::scan_local(m.core(), "owner", None).await?;
                        return Ok(Some(Notice::Info(format!(
                            "Scanned {} repositories: {} open",
                            r.repos, r.counts.open
                        ))));
                    }
                    kls_readiness::request_rescan(m.core(), &key, &[], false, "owner").await?;
                    Ok(Some(Notice::Info("Rescan requested".into())))
                });
            }
            if kit::ghost_button(ui, &icons::label(icons::FOLDER_SIMPLE, "Scan roots…"))
                .on_hover_text("Where readiness looks for repositories")
                .clicked()
            {
                model.go(crate::Screen::Readiness, Some("machines".into()));
            }
            let open = r.machine_actions.len();
            if open > 0 {
                kit::chip(
                    ui,
                    &icons::label(icons::WARNING, &format!("{open} machine actions")),
                    p.amber,
                );
            }
        });
        ui.add_space(6.0);
    }

    #[allow(clippy::too_many_arguments)]
    fn repo_row(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        view: &HostView,
        g: &Gates,
        inv: &Inventory,
        path: &str,
        b: Option<&hosts::HostRepo>,
        rd: Option<&RepoReadiness>,
        scanned: bool,
    ) {
        let p = palette(ui.ctx());
        // Repo: belai's forge link, else the scanned upstream, else the dir.
        let up = rd.and_then(|r| r.upstream.as_ref());
        match b.and_then(|r| r.link().map(|_| r)) {
            Some(r) => {
                if kit::link(ui, &format!("{}/{} ↗", r.owner, r.name), p.cyan)
                    .on_hover_text("Open in Repos")
                    .clicked()
                {
                    model.go(
                        crate::Screen::Repos,
                        Some(format!("{}/{}", r.owner, r.name)),
                    );
                }
            }
            None => match up.filter(|u| u.on_forge()) {
                Some(u) => {
                    ui.label(format!("{}/{}", u.owner, u.repo));
                }
                None => {
                    let dir = path.rsplit(['/', '\\']).next().unwrap_or(path);
                    ui.label(dir);
                }
            },
        }
        ui.label(kit::mono(path, 12.0, p.muted));
        match up {
            Some(u) if !u.forge.is_empty() => {
                ui.label(format!("{} · {}", u.forge, u.host))
                    .on_hover_text(format!("{} {}", u.name, u.url));
            }
            Some(u) => {
                ui.label(kit::mono(&u.url, 12.0, p.text))
                    .on_hover_text(format!("{}: no known forge", u.name));
            }
            None if rd.is_some() => {
                ui.label(RichText::new("no remote").color(p.muted));
            }
            None => {
                ui.label(RichText::new("not scanned").color(p.muted));
            }
        }
        let branch = rd
            .map(|r| r.branch.as_str())
            .or(b.map(|r| r.branch.as_str()))
            .unwrap_or("");
        let dirty =
            rd.is_some_and(|r| r.dirty) || b.and_then(|r| r.git.as_ref()).is_some_and(|g| g.dirty);
        ui.horizontal(|ui| {
            ui.label(kit::mono(
                if branch.is_empty() {
                    "detached"
                } else {
                    branch
                },
                12.0,
                p.text,
            ));
            if dirty {
                ui.label(RichText::new("!").color(p.amber))
                    .on_hover_text("Uncommitted changes");
            }
        });
        match rd {
            Some(r) if r.signing_key.is_empty() => {
                ui.label(RichText::new("none").color(p.amber));
            }
            Some(r) => {
                ui.label(kit::mono(&r.signing_key, 12.0, p.text));
            }
            None => {
                ui.label(
                    RichText::new(if scanned { "not scanned" } else { "no scan" }).color(p.muted),
                );
            }
        }
        match rd {
            Some(r) => {
                let word = |e: kls_readiness::node::Enforced| {
                    if e.on() {
                        format!("✓ {}", e.word())
                    } else {
                        "✗".into()
                    }
                };
                let c = if r.commit_signing.on() {
                    p.green
                } else {
                    p.amber
                };
                ui.label(
                    RichText::new(format!(
                        "commit {} · tag {}",
                        word(r.commit_signing),
                        word(r.tag_signing)
                    ))
                    .color(c),
                )
                .on_hover_text(
                    "commit.gpgsign and tag.gpgsign, and the config scope that sets each",
                );
            }
            None => {
                ui.label("");
            }
        }
        match rd {
            Some(r) => {
                let open = r.actions.len();
                let (txt, c) = if open == 0 {
                    ("✓ ready".to_string(), p.green)
                } else {
                    (format!("▲ {open} open"), p.amber)
                };
                let sel = self.repo_sel.as_deref() == Some(path);
                if ui
                    .selectable_label(sel, RichText::new(txt).color(c))
                    .on_hover_text("Show this repository's checks")
                    .clicked()
                {
                    self.repo_sel = if sel { None } else { Some(path.to_string()) };
                }
            }
            None => {
                ui.label("");
            }
        }
        match b {
            Some(r) => {
                ui.label(if r.trusted { "✓" } else { "✗" });
            }
            None => {
                ui.label(RichText::new("not offered").color(p.muted))
                    .on_hover_text("belai does not offer this directory");
            }
        }
        ui.horizontal(|ui| {
            let Some(r) = b else {
                if g.state("repo_trust") != GateState::Hidden
                    && self.gated(ui, g, "repo_trust", icons::SHIELD_CHECK, "Trust")
                {
                    self.request(model, "repo_trust", &[("path", path)]);
                }
                return;
            };
            if r.trusted {
                if self.gated(ui, g, "repo_untrust", icons::PROHIBIT, "Untrust") {
                    self.request(model, "repo_untrust", &[("path", &r.path)]);
                }
            } else if self.gated(ui, g, "repo_trust", icons::SHIELD_CHECK, "Trust") {
                self.request(model, "repo_trust", &[("path", &r.path)]);
            }
            let stale: Vec<String> = inv
                .worktrees
                .iter()
                .filter(|w| w.stale && worktree_of(w, r))
                .map(|w| w.path.clone())
                .collect();
            ui.menu_button(icons::DOTS_THREE, |ui| {
                let on = r.agents.iter().filter(|t| t.on).count();
                if kit::ghost_button(ui, &icons::label(icons::ROBOT, &format!("Agents ({on})")))
                    .clicked()
                {
                    self.agents_repo = Some(r.path.clone());
                    self.tab = Tab::Agents;
                    ui.close();
                }
                if !stale.is_empty()
                    && self.gated(
                        ui,
                        g,
                        "worktree_drop",
                        icons::TRASH,
                        &format!("Drop stale worktrees ({})", stale.len()),
                    )
                {
                    for w in &stale {
                        self.request(model, "worktree_drop", &[("path", w)]);
                    }
                    ui.close();
                }
                if kit::ghost_button(ui, &icons::label(icons::TERMINAL_WINDOW, "Sessions here"))
                    .clicked()
                {
                    self.session_cwd = Some(r.path.clone());
                    self.tab = Tab::Sessions;
                    ui.close();
                }
                let off = view
                    .node
                    .as_ref()
                    .and_then(|n| dispatch_off(&n.host, n.revoked_at.is_some(), g));
                let here = icons::label(icons::PLAY, "Dispatch here");
                if ui
                    .add_enabled_ui(off.is_none(), |ui| kit::ghost_button(ui, &here))
                    .inner
                    .on_disabled_hover_text(off.unwrap_or_default())
                    .clicked()
                {
                    self.dispatch = Some(r.path.clone());
                    ui.close();
                }
            });
        });
    }

    /// The selected repository's open readiness actions, with their remedies.
    fn repo_inspector(&mut self, ui: &mut egui::Ui, r: &RepoReadiness) {
        let p = palette(ui.ctx());
        kit::section(
            ui,
            icons::LIST_CHECKS,
            &format!("Readiness · {}", r.path),
            true,
            |ui| {
                if kit::ghost_button(ui, icons::X)
                    .on_hover_text("Close")
                    .clicked()
                {
                    self.repo_sel = None;
                }
            },
            |ui| {
                if r.actions.is_empty() {
                    ui.label(RichText::new("✓ No open actions for this repository").color(p.green));
                }
                if !r.tag_signing.on() {
                    ui.label(
                        RichText::new("▲ Tags are not signed by config (tag.gpgsign is off)")
                            .color(p.amber),
                    );
                }
                for a in &r.actions {
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        kit::tag(ui, &a.severity);
                        ui.label(RichText::new(&a.title).strong());
                        ui.label(kit::mono(&a.rule_id, 11.0, p.muted));
                    });
                    if !a.subject.is_empty() {
                        ui.label(RichText::new(&a.subject).color(p.muted));
                    }
                    let remedies: Vec<kls_readiness::model::Remedy> =
                        serde_json::from_str(&a.remedies_json).unwrap_or_default();
                    for m in remedies {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(icons::label(icons::ARROW_RIGHT, &m.label));
                            if !m.command.is_empty() {
                                ui.label(kit::mono(&m.command, 12.0, p.text));
                                if kit::ghost_button(ui, icons::COPY)
                                    .on_hover_text("Copy")
                                    .clicked()
                                {
                                    ui.ctx().copy_text(m.command.clone());
                                }
                            }
                            if !m.url.is_empty() && kit::link(ui, "Open ↗", p.cyan).clicked() {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(&m.url));
                            }
                        });
                    }
                }
            },
        );
    }

    fn clone_dialog(&mut self, ctx: &egui::Context, model: &Model) {
        if !self.clone.open {
            return;
        }
        let f = &mut self.clone;
        let act = Dialog::new("host_clone", icons::CLOUD_ARROW_DOWN, "Clone repository")
            .width(480.0)
            .show(ctx, |d| {
                d.body(|ui| {
                    Field::new("Forge")
                        .optional()
                        .hint("github.com")
                        .text(ui, &mut f.forge_host);
                    field::row(ui, 180.0, 2, |ui, i| {
                        if i == 0 {
                            Field::new("Owner").hint("acme").text(ui, &mut f.owner);
                        } else {
                            Field::new("Name").hint("web").text(ui, &mut f.name);
                        }
                    });
                    Field::new("Depth")
                        .optional()
                        .hint("Full history")
                        .help("How many commits to fetch. Blank fetches the full history.")
                        .number(ui, &mut f.depth, CloneForm::depth());
                });
                let (say, ready) = f.say();
                d.foot(Foot::new("Preview").icon(icons::EYE).say(say).ready(ready))
            });
        if matches!(act, Act::Go | Act::Close) {
            self.clone.open = false;
        }
        if act == Act::Go {
            let (o, n) = (self.clone.owner.trim(), self.clone.name.trim());
            let title = format!("Clone {o}/{n}");
            self.preview_form(model, "repo_clone", self.clone.params(), &title);
        }
    }

    // ---- agents and detections ---------------------------------------------------------

    fn agents(&mut self, ui: &mut egui::Ui, model: &Model, view: &HostView, g: &Gates) {
        let p = palette(ui.ctx());
        let Some(inv) = inventory_or_state(ui, view) else {
            return;
        };
        if self.agents_repo.is_none() {
            self.agents_repo = inv.repos.first().map(|r| r.path.clone());
        }
        let repo = self
            .agents_repo
            .as_ref()
            .and_then(|path| {
                inv.repos
                    .iter()
                    .find(|r| &r.path == path || format!("{}/{}", r.owner, r.name) == *path)
            })
            .cloned();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().interact_size.y = field::HEIGHT;
            let mut path = repo.as_ref().map(|r| r.path.clone()).unwrap_or_default();
            let all: Vec<(String, String)> = inv
                .repos
                .iter()
                .map(|r| (r.path.clone(), repo_title(r)))
                .collect();
            if Field::bare("Choose a repository")
                .width(280.0)
                .select(ui, &mut path, &all)
                .changed()
            {
                self.agents_repo = Some(path);
            }
            let on = inv.agents_enabled;
            let label = format!("agents.enabled {}", if on { "✓" } else { "✗" });
            if self.gated(ui, g, "config_set", icons::ROBOT, &label) {
                self.edit = Some(ConfigEdit {
                    value: (!on).to_string(),
                    ..ConfigEdit::new("agents.enabled", &on.to_string(), None)
                });
            }
            let mw = inv.limits.max_workers.to_string();
            if self.gated(
                ui,
                g,
                "config_set",
                icons::USERS_THREE,
                &format!("max workers {mw}"),
            ) {
                self.edit = Some(ConfigEdit::new("agents.max_workers", &mw, None));
            }
            if let Some(r) = &repo
                && r.link().is_some()
                && kit::link(ui, &format!("Findings {}/{} ↗", r.owner, r.name), p.cyan).clicked()
            {
                model.go(
                    crate::Screen::Repos,
                    Some(format!("{}/{}", r.owner, r.name)),
                );
            }
        });
        let Some(repo) = repo else {
            kit::empty(ui, icons::GIT_BRANCH, "No repos");
            return;
        };
        ui.add_space(8.0);
        kit::section(
            ui,
            icons::ROBOT,
            "Built-in agents",
            false,
            |_| {},
            |ui| {
                let mut names = agent_names(&inv.builtin_agents);
                for t in &repo.agents {
                    if !names.contains(&t.id) {
                        names.push(t.id.clone());
                    }
                }
                if names.is_empty() {
                    kit::empty(ui, icons::ROBOT, "None advertised");
                }
                egui::Grid::new("host-agents")
                    .num_columns(4)
                    .striped(true)
                    .spacing([14.0, 6.0])
                    .show(ui, |ui| {
                        for name in &names {
                            let t = repo.agents.iter().find(|t| &t.id == name);
                            let state = t
                                .map(|t| t.state.clone())
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| "inherit".into());
                            let on = t.map(|t| t.on).unwrap_or(inv.agents_enabled);
                            ui.label(kit::mono(name, 12.0, if on { p.text } else { p.muted }));
                            ui.label(RichText::new(&state).color(p.muted));
                            ui.horizontal(|ui| {
                                for s in ["on", "off", "inherit"] {
                                    if s != state
                                        && self.gated(ui, g, "agents_set", icons::SLIDERS, s)
                                    {
                                        self.request(
                                            model,
                                            "agents_set",
                                            &[
                                                ("path", &repo.path),
                                                ("profile", name),
                                                ("state", s),
                                            ],
                                        );
                                    }
                                }
                            });
                            let can = g.online && !g.stopped && on;
                            if ui
                                .add_enabled(
                                    can,
                                    egui::Button::new(icons::label(icons::PLAY, "Run")),
                                )
                                .on_disabled_hover_text(if !g.online {
                                    "Offline"
                                } else if g.stopped {
                                    "Factory stopped"
                                } else {
                                    "Off for this repo"
                                })
                                .clicked()
                            {
                                let (node, agent, cwd) =
                                    (self.node_id.clone(), name.clone(), repo.path.clone());
                                model.act(move |m| async move {
                                    let spec = kls_core::DispatchSpec {
                                        kind: "worker".into(),
                                        agent,
                                        cwd,
                                        trigger: Some(kls_core::gateway::Trigger {
                                            source: "console".into(),
                                            subject: "fleet.host/agents".into(),
                                            ..Default::default()
                                        }),
                                        ..Default::default()
                                    };
                                    m.core().gateway()?.dispatch(&node, spec).await?;
                                    Ok(Some(Notice::Info("Dispatched".into())))
                                });
                            }
                            ui.end_row();
                        }
                    });
            },
        );
        ui.add_space(8.0);
        kit::section(
            ui,
            icons::TARGET,
            "Detections",
            false,
            |_| {},
            |ui| {
                let d = &repo.detections;
                ui.horizontal_wrapped(|ui| {
                    for (k, v) in [
                        ("build", &d.build),
                        ("lint", &d.lint),
                        ("test", &d.test),
                        ("languages", &d.languages),
                    ] {
                        kit::field(ui, k, |ui| {
                            ui.label(kit::mono(or_dash(&v.join(", ")), 12.0, p.text))
                        });
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("Scans");
                    for s in SCANS {
                        let on = d.scans.iter().any(|x| x == s);
                        // One bool pref per scanner (belai ProjectPrefs).
                        let key = format!("vulnetix.scans.{s}");
                        let label = format!("{} {s}", if on { "✓" } else { "✗" });
                        if self.gated(ui, g, "project_prefs_set", icons::SLIDERS, &label) {
                            self.request(
                                model,
                                "project_prefs_set",
                                &[
                                    ("path", &repo.path),
                                    ("key", &key),
                                    ("value", if on { "false" } else { "true" }),
                                ],
                            );
                        }
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    for (key, on, label) in [
                        ("vulnetix.dep_watch", d.dep_watch, "dep watch"),
                        ("vulnetix.sweep", d.in_sweep, "sweep"),
                    ] {
                        let text = format!("{} {label}", if on { "✓" } else { "✗" });
                        if self.gated(ui, g, "project_prefs_set", icons::SLIDERS, &text) {
                            let v = if on { "false" } else { "true" };
                            self.request(
                                model,
                                "project_prefs_set",
                                &[("path", &repo.path), ("key", key), ("value", v)],
                            );
                        }
                    }
                });
            },
        );
    }

    // ---- schedules --------------------------------------------------------------------------

    /// HM-10: the host's schedules (WP-G) and factory schedules that target
    /// it. Edits go through `hosts::save_schedule` (kill switch, origin,
    /// audit); the host still checks the profile, the directory and the cron.
    fn schedules(&mut self, ui: &mut egui::Ui, model: &Model, view: &HostView, g: &Gates) {
        let p = palette(ui.ctx());
        let now = kls_store::now_ms();
        let node = view.node.clone().unwrap_or_else(|| kls_store::Node {
            id: self.node_id.clone(),
            kind: "node".into(),
            name: String::new(),
            host: Default::default(),
            cert_serial: String::new(),
            created_at: 0,
            last_seen_at: None,
            revoked_at: None,
            revoked_reason: None,
            node_seq: 0,
            server_acked: 0,
        });
        let can_edit = !g.stopped && node.revoked_at.is_none();
        let why = if g.stopped {
            "Factory stopped"
        } else {
            "Node revoked"
        };
        // New schedule.
        let add = icons::label(icons::PLUS, "New schedule");
        if ui
            .add_enabled_ui(can_edit, |ui| kit::ghost_button(ui, &add))
            .inner
            .on_disabled_hover_text(why)
            .clicked()
        {
            self.sched_form = Some(ScheduleForm::new(&node.id));
        }
        if let Some(mut f) = self.sched_form.take() {
            match f.show(ui.ctx(), &[&node]) {
                Act::Go => self.save_schedule(model, f.schedule()),
                Act::Close => {}
                _ => self.sched_form = Some(f),
            }
        }
        ui.add_space(6.0);
        if view.schedules.is_empty() && view.factory_schedules.is_empty() {
            kit::empty(ui, icons::CALENDAR, "No schedules");
        }
        let mut retime: Option<(kls_core::hosts::ScheduleRow, String)> = None;
        egui::ScrollArea::horizontal()
            .id_salt("host_schedules")
            .show(ui, |ui| {
                egui::Grid::new("host-schedules")
                    .num_columns(8)
                    .striped(true)
                    .spacing([14.0, 6.0])
                    .show(ui, |ui| {
                        for h in [
                            "Source",
                            "Profile / crew",
                            "Cron",
                            "TZ",
                            "Dir",
                            "Enabled",
                            "Last",
                            "",
                        ] {
                            kit::th(ui, h);
                        }
                        ui.end_row();
                        for s in &view.schedules {
                            kit::tag(ui, "host");
                            let target = if s.crew.is_empty() {
                                s.profile.clone()
                            } else {
                                format!("crew:{}", s.crew)
                            };
                            ui.label(kit::mono(&target, 12.0, p.text));
                            let mut cron = self
                                .sched_cron
                                .get(&s.id)
                                .cloned()
                                .unwrap_or_else(|| s.cron.clone());
                            let r = ui
                                .add_enabled_ui(can_edit, |ui| {
                                    // A grid offers only its column's width so far.
                                    ui.set_width(140.0);
                                    Field::bare("Schedule")
                                        .salt(&s.id)
                                        .mono()
                                        .width(140.0)
                                        .text(ui, &mut cron)
                                })
                                .inner;
                            if r.changed() {
                                self.sched_cron.insert(s.id.clone(), cron.clone());
                            }
                            if r.lost_focus() && cron.trim() != s.cron {
                                retime = Some((s.clone(), cron.trim().to_string()));
                            }
                            ui.label(or_dash(&s.tz));
                            ui.label(kit::mono(&s.cwd, 12.0, p.muted));
                            let mut on = s.enabled;
                            if ui
                                .add_enabled_ui(can_edit, |ui| {
                                    Field::bare("Enabled")
                                        .salt(&s.id)
                                        .width(36.0)
                                        .switch(ui, &mut on)
                                })
                                .inner
                                .changed()
                            {
                                let mut e = s.clone();
                                e.enabled = on;
                                self.save_schedule(model, e);
                            }
                            ui.label(if s.last_fired > 0 {
                                RichText::new(format!(
                                    "{} {}",
                                    if s.last_status == "ok" { "✓" } else { "✗" },
                                    fmt::ago(now, s.last_fired)
                                ))
                                .color(state_color(&p, &s.last_status))
                            } else {
                                RichText::new("-").color(p.muted)
                            });
                            ui.horizontal(|ui| {
                                let run_ok = g.online && !g.stopped && s.crew.is_empty();
                                if ui
                                    .add_enabled(
                                        run_ok,
                                        egui::Button::new(icons::label(icons::PLAY, "Run now")),
                                    )
                                    .on_disabled_hover_text(if !g.online {
                                        "Offline"
                                    } else if g.stopped {
                                        "Factory stopped"
                                    } else {
                                        "Crew schedules run on the host"
                                    })
                                    .clicked()
                                {
                                    let (s, o) = (s.clone(), self.origin());
                                    model.act(move |m| async move {
                                        hosts::run_schedule_now(m.core(), &s, o).await?;
                                        Ok(Some(Notice::Info("Dispatched".into())))
                                    });
                                }
                                if ui
                                    .add_enabled(can_edit, egui::Button::new(icons::TRASH))
                                    .on_hover_text("Delete")
                                    .on_disabled_hover_text(why)
                                    .clicked()
                                {
                                    let mut e = s.clone();
                                    e.deleted = true;
                                    self.save_schedule(model, e);
                                }
                            });
                            ui.end_row();
                        }
                        for s in &view.factory_schedules {
                            kit::tag(ui, "factory");
                            if kit::link(ui, "workflow ↗", p.cyan).clicked() {
                                model.go(crate::Screen::Workflows, Some(s.workflow_id.clone()));
                            }
                            ui.label(kit::mono(&s.cron, 12.0, p.text));
                            ui.label(or_dash(&s.tz));
                            ui.label(RichText::new("-").color(p.muted));
                            ui.label(if s.enabled { "✓" } else { "✗" });
                            ui.label(
                                s.last_fired_at
                                    .map(|t| fmt::ago(now, t))
                                    .unwrap_or_else(|| "-".into()),
                            );
                            ui.label("");
                            ui.end_row();
                        }
                    });
            });
        if let Some((mut s, cron)) = retime {
            self.sched_cron.remove(&s.id);
            if kls_core::belai::schedules::cron_shape(&cron) {
                s.cron = cron;
                self.save_schedule(model, s);
            } else {
                model.notify(Notice::Error(
                    "cron: five fields or @hourly, @daily, @weekly, @monthly".into(),
                ));
            }
        }
    }

    fn save_schedule(&self, model: &Model, s: kls_core::hosts::ScheduleRow) {
        let o = self.origin();
        model.act(move |m| async move {
            hosts::save_schedule(m.core(), s, o).await?;
            Ok(None)
        });
    }

    // ---- library ------------------------------------------------------------------------------

    /// HM-11: what the host holds against the library (WP-E reconcile),
    /// install or back up items, and scan + import (WP-K). The same
    /// `hosts::library_dispatch` / `library_import` the Fleet Library row uses.
    fn library(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        view: &HostView,
        node: &kls_store::Node,
        g: &Gates,
    ) {
        let p = palette(ui.ctx());
        let inv = inventory_or_card(ui, view);
        let lib = &view.library;
        let caps = &node.host.capabilities;
        let ok = |kind: &str| -> Result<(), &'static str> {
            if !caps.takes_dispatch(kind) {
                Err("Host update needed")
            } else if !g.online {
                Err("Offline")
            } else if g.stopped {
                Err("Factory stopped")
            } else {
                Ok(())
            }
        };
        let send = |model: &Model,
                    kind: &'static str,
                    items: Vec<kls_core::gateway::LibraryRef>,
                    code: bool,
                    o: Origin| {
            let node = node.id.clone();
            model.act(move |m| async move {
                hosts::library_dispatch(m.core(), &node, kind, items, code, o).await?;
                Ok(Some(Notice::Info("Sent".into())))
            });
        };
        ui.horizontal(|ui| {
            let st = ok("library_scan");
            if ui
                .add_enabled(
                    st.is_ok(),
                    egui::Button::new(icons::label(icons::MAGNIFYING_GLASS, "Scan")),
                )
                .on_hover_text("List what this host's harnesses hold")
                .on_disabled_hover_text(st.err().unwrap_or(""))
                .clicked()
            {
                send(model, "library_scan", Vec::new(), false, self.origin());
            }
        });
        ui.add_space(6.0);
        kit::section(
            ui,
            icons::BOOKS,
            "On the host",
            false,
            |_| {},
            |ui| {
                if lib.held.is_empty() {
                    kit::empty(ui, icons::BOOKS, "Nothing reported");
                }
                egui::Grid::new("host-lib-held")
                    .num_columns(5)
                    .striped(true)
                    .spacing([14.0, 6.0])
                    .show(ui, |ui| {
                        for h in ["Kind", "Name", "Host hash", "State", ""] {
                            kit::th(ui, h);
                        }
                        ui.end_row();
                        for h in &lib.held {
                            ui.label(RichText::new(&h.item.kind).color(p.muted));
                            ui.label(kit::mono(&h.item.name, 12.0, p.text));
                            ui.label(kit::mono(short(&h.item.sha256), 12.0, p.muted));
                            let (word, c) = match h.verdict.as_str() {
                                "current" => ("✓ current", p.green),
                                "push" => ("host only", p.muted),
                                _ => ("diverged", p.amber),
                            };
                            ui.label(RichText::new(word).color(c));
                            let r = || kls_core::gateway::LibraryRef {
                                kind: h.item.kind.clone(),
                                id: h.item.id.clone(),
                                name: h.item.name.clone(),
                                version: h.item.version,
                                sha256: h.item.sha256.clone(),
                            };
                            ui.horizontal(|ui| {
                                if h.verdict != "current" {
                                    let st = ok("library_backup");
                                    if ui
                                        .add_enabled(
                                            st.is_ok(),
                                            egui::Button::new(icons::label(
                                                icons::UPLOAD_SIMPLE,
                                                "Backup",
                                            )),
                                        )
                                        .on_disabled_hover_text(st.err().unwrap_or(""))
                                        .clicked()
                                    {
                                        send(
                                            model,
                                            "library_backup",
                                            vec![r()],
                                            false,
                                            self.origin(),
                                        );
                                    }
                                }
                                if h.verdict == "diverged"
                                    && !kls_core::belai::library::INSTALL_ONLY
                                        .contains(&h.item.kind.as_str())
                                {
                                    let st = ok("library_install");
                                    if ui
                                        .add_enabled(
                                            st.is_ok(),
                                            egui::Button::new(icons::label(
                                                icons::DOWNLOAD_SIMPLE,
                                                "Update",
                                            )),
                                        )
                                        .on_hover_text("Replace with the library's latest")
                                        .on_disabled_hover_text(st.err().unwrap_or(""))
                                        .clicked()
                                    {
                                        send(
                                            model,
                                            "library_install",
                                            vec![r()],
                                            false,
                                            self.origin(),
                                        );
                                    }
                                }
                            });
                            ui.end_row();
                        }
                        for pl in &inv.plugins {
                            ui.label(RichText::new("plugin").color(p.muted));
                            ui.label(kit::mono(pl, 12.0, p.text));
                            ui.label("-");
                            ui.label(RichText::new("read only").color(p.muted));
                            ui.label("");
                            ui.end_row();
                        }
                    });
            },
        );
        ui.add_space(6.0);
        let held: Vec<(String, String)> = lib
            .held
            .iter()
            .map(|h| (lib_kind(&h.item.kind), h.item.name.clone()))
            .collect();
        let offer: Vec<&kls_store::vault::LibraryItem> = lib
            .items
            .iter()
            .filter(|i| !held.contains(&(lib_kind(&i.kind), i.name.clone())))
            .collect();
        kit::section(
            ui,
            icons::DOWNLOAD_SIMPLE,
            "From the library",
            false,
            |_| {},
            |ui| {
                if offer.is_empty() {
                    kit::empty(ui, icons::CHECK, "All on the host");
                }
                for it in offer {
                    let code = matches!(it.kind.as_str(), "hook" | "mcp");
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&it.kind).color(p.muted));
                        ui.label(kit::mono(&it.name, 12.0, p.text));
                        ui.label(RichText::new(format!("v{}", it.latest_version)).color(p.muted));
                        let armed = self.lib_armed.as_deref() == Some(it.id.as_str());
                        let label = if code && !armed {
                            icons::label(icons::WARNING, "Install (runs code)")
                        } else {
                            icons::label(icons::DOWNLOAD_SIMPLE, "Install")
                        };
                        let st = ok("library_install");
                        if ui
                            .add_enabled(st.is_ok(), egui::Button::new(label))
                            .on_disabled_hover_text(st.err().unwrap_or(""))
                            .clicked()
                        {
                            if code && !armed {
                                self.lib_armed = Some(it.id.clone());
                            } else {
                                self.lib_armed = None;
                                if it.kind == "hook" {
                                    // A hook's bundle files get their own window.
                                    self.lib_files =
                                        Some(crate::screens::library::FilesConfirm::open(
                                            model,
                                            &node.id,
                                            vec![(node.id.clone(), node.name.clone())],
                                            it.clone(),
                                        ));
                                } else {
                                    crate::screens::library::send_install(
                                        model,
                                        &node.id,
                                        it,
                                        false,
                                        self.origin(),
                                    );
                                }
                            }
                        }
                    });
                }
            },
        );
        let step = self
            .lib_files
            .as_mut()
            .filter(|f| f.node == node.id)
            .map(|f| f.show(ui.ctx()));
        match step {
            Some(crate::screens::library::FilesStep::Cancel) => self.lib_files = None,
            Some(crate::screens::library::FilesStep::Send { confirm }) => {
                if let Some(fc) = self.lib_files.take() {
                    fc.send(model, confirm, self.origin());
                }
            }
            _ => {}
        }
        if !lib.scan.is_empty() {
            ui.add_space(6.0);
            kit::section(
                ui,
                icons::MAGNIFYING_GLASS,
                "Last scan",
                false,
                |_| {},
                |ui| {
                    for it in lib.scan.iter().filter(|i| i.verdict != "invalid") {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(format!("{} {}", it.kind, it.name)).strong());
                            ui.label(kit::mono(
                                &format!("{} · {}", it.harness, it.path),
                                12.0,
                                p.muted,
                            ));
                            let st = ok("library_import");
                            if ui
                                .add_enabled(
                                    st.is_ok(),
                                    egui::Button::new(icons::label(
                                        icons::DOWNLOAD_SIMPLE,
                                        "Import",
                                    )),
                                )
                                .on_disabled_hover_text(st.err().unwrap_or(""))
                                .clicked()
                            {
                                let (node, scan, idx, o) = (
                                    node.id.clone(),
                                    it.dispatch_id.clone(),
                                    it.idx,
                                    self.origin(),
                                );
                                model.act(move |m| async move {
                                    hosts::library_import(m.core(), &node, &scan, idx, o).await?;
                                    Ok(Some(Notice::Info("Import sent".into())))
                                });
                            }
                        });
                    }
                },
            );
        }
    }

    // ---- config ------------------------------------------------------------------------------

    fn config(&mut self, ui: &mut egui::Ui, model: &Model, view: &HostView, g: &Gates) {
        let Some(inv) = inventory_or_state(ui, view) else {
            return;
        };
        let mut scopes = vec![(None, "Global".to_string())];
        scopes.extend(
            inv.repos
                .iter()
                .map(|r| (Some(r.path.clone()), format!("Project {}", repo_title(r)))),
        );
        let gone = self.config_scope.clone().unwrap_or_default();
        Field::new("Scope")
            .fallback(gone)
            .filter(ui, &mut self.config_scope, &None, &scopes);
        ui.add_space(6.0);
        match self.config_scope.clone() {
            None => self.config_global(ui, model, view, g, &inv),
            Some(path) => self.config_project(ui, model, view, g, &inv, &path),
        }
    }

    /// HM-5 project scope: the repo's redacted project settings (read only)
    /// and its preferences, each editable through project_prefs_set.
    fn config_project(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        view: &HostView,
        g: &Gates,
        inv: &Inventory,
        path: &str,
    ) {
        let p = palette(ui.ctx());
        let last = latest_config(&view.actions, Some(path));
        ui.horizontal_wrapped(|ui| {
            ui.label(kit::mono(path, 12.0, p.muted));
            if self.gated(ui, g, "config_get", icons::ARROW_CLOCKWISE, "Load") {
                self.request(model, "config_get", &[("scope", "project"), ("path", path)]);
            }
            if let Some(a) = &last
                && kit::ghost_button(ui, &icons::label(icons::CODE, "Raw"))
                    .on_hover_text("Copy redacted JSON")
                    .clicked()
            {
                ui.ctx().copy_text(pretty(&a.result_json));
            }
        });
        let doc: serde_json::Value = last
            .as_ref()
            .and_then(|a| serde_json::from_str(&a.result_json).ok())
            .unwrap_or_default();
        // Prefs: the loaded ones, else what the inventory reported.
        let mut prefs: BTreeMap<String, String> = inv
            .repos
            .iter()
            .find(|r| r.path == path)
            .map(|r| r.prefs.clone().into_iter().collect())
            .unwrap_or_default();
        if let Some(m) = doc.get("prefs").and_then(|v| v.as_object()) {
            prefs = m
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                .collect();
        }
        let settings = doc.get("settings").map(flatten).unwrap_or_default();
        egui::Grid::new("host-config-project")
            .num_columns(4)
            .striped(true)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                for h in ["Section", "Key", "Value", "Remote"] {
                    kit::th(ui, h);
                }
                ui.end_row();
                for (k, v) in &prefs {
                    ui.label(RichText::new("Prefs").color(p.muted));
                    ui.label(kit::mono(k, 12.0, p.text));
                    ui.label(kit::mono(or_dash(v), 12.0, p.text));
                    if self.gated(ui, g, "project_prefs_set", icons::PENCIL_SIMPLE, "edit") {
                        self.edit = Some(ConfigEdit::new(k, v, Some(path)));
                    }
                    ui.end_row();
                }
                for (k, v) in &settings {
                    ui.label(RichText::new("Settings").color(p.muted));
                    ui.label(kit::mono(k, 12.0, p.text));
                    ui.label(kit::mono(or_dash(v), 12.0, p.text));
                    ui.label(icons::label(icons::LOCK_SIMPLE, "repo file"));
                    ui.end_row();
                }
            });
        if prefs.is_empty() && settings.is_empty() {
            kit::empty(ui, icons::SLIDERS, "No project settings");
        }
        if self.gated(ui, g, "project_prefs_set", icons::PLUS, "Pref") {
            self.edit = Some(ConfigEdit::new("", "", Some(path)));
        }
    }

    fn config_global(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        view: &HostView,
        g: &Gates,
        inv: &Inventory,
    ) {
        let p = palette(ui.ctx());
        let last = latest_config(&view.actions, None);
        ui.horizontal_wrapped(|ui| {
            ui.label(kit::mono(
                &format!("sha {}", short(&inv.settings_sha256)),
                12.0,
                p.muted,
            ));
            if self.gated(ui, g, "config_get", icons::ARROW_CLOCKWISE, "Load") {
                self.request(model, "config_get", &[("scope", "global")]);
            }
            if let Some(a) = &last
                && kit::ghost_button(ui, &icons::label(icons::CODE, "Raw"))
                    .on_hover_text("Copy redacted JSON")
                    .clicked()
            {
                ui.ctx().copy_text(pretty(&a.result_json));
            }
        });
        let values: BTreeMap<String, String> = last
            .as_ref()
            .map(|a| config_values(&a.result_json))
            .unwrap_or_default();
        egui::Grid::new("host-config")
            .num_columns(4)
            .striped(true)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                for h in ["Section", "Key", "Value", "Remote"] {
                    kit::th(ui, h);
                }
                ui.end_row();
                for (section, key, mode) in REMOTE_KEYS {
                    ui.label(RichText::new(*section).color(p.muted));
                    ui.label(kit::mono(key, 12.0, p.text));
                    let v = values.get(*key).cloned().unwrap_or_default();
                    ui.label(kit::mono(or_dash(&v), 12.0, p.text));
                    let label = if *mode == "tighten" {
                        "tighten"
                    } else {
                        "edit"
                    };
                    if self.gated(ui, g, "config_set", icons::PENCIL_SIMPLE, label) {
                        self.edit = Some(ConfigEdit::new(key, &v, None));
                    }
                    ui.end_row();
                }
                for name in telemetry_headers(&values) {
                    ui.label(RichText::new("Telemetry").color(p.muted));
                    ui.label(kit::mono(
                        &format!("{TELEMETRY_HEADER}{name}"),
                        12.0,
                        p.text,
                    ));
                    ui.label(icons::label(icons::LOCK_SIMPLE, "present"));
                    if self.gated(ui, g, "config_set", icons::PENCIL_SIMPLE, "edit") {
                        let key = format!("{TELEMETRY_HEADER}{name}");
                        self.edit = Some(ConfigEdit::new(&key, "", None));
                    }
                    ui.end_row();
                }
                for gate in [
                    "--web-controls",
                    "--web-shell",
                    "--web-project-settings",
                    "--web-allow-guardrails-off",
                    "--no-clone",
                ] {
                    ui.label(RichText::new("rc gates").color(p.muted));
                    ui.label(kit::mono(gate, 12.0, p.text));
                    let on = match gate {
                        "--web-controls" => inv.gates.web_controls,
                        "--web-shell" => inv.gates.web_shell,
                        "--web-project-settings" => inv.gates.web_project_settings,
                        "--web-allow-guardrails-off" => inv.gates.allow_guardrails_off,
                        _ => inv.gates.no_clone,
                    };
                    ui.label(if on { "on" } else { "off" });
                    if g.state("rc_restart") == GateState::Hidden {
                        ui.label(icons::label(icons::LOCK_SIMPLE, "host-only"));
                    } else if self.gated(ui, g, "rc_restart", icons::SLIDERS, "relaunch") {
                        self.relaunch = Some(RelaunchForm::of(inv));
                    }
                    ui.end_row();
                }
                for pr in &inv.providers {
                    ui.label(RichText::new("Keys").color(p.muted));
                    ui.label(kit::mono(
                        &format!("providers.{}", pr.provider),
                        12.0,
                        p.text,
                    ));
                    ui.label(if pr.key_present { "✓ present" } else { "✗" });
                    ui.label(icons::label(icons::LOCK_SIMPLE, "vault"));
                    ui.end_row();
                }
            });
        if self.gated(ui, g, "config_set", icons::PLUS, "Telemetry header") {
            self.edit = Some(ConfigEdit {
                value: "env:".into(),
                ..ConfigEdit::new(TELEMETRY_HEADER, "", None)
            });
        }
    }

    /// Relaunch with new flags: belai rc drains, then re-execs with the
    /// flags changed here. The host's dry run is the preview to confirm.
    fn relaunch_dialog(&mut self, ctx: &egui::Context, model: &Model, g: &Gates, host: &str) {
        let Some(mut f) = self.relaunch.take() else {
            return;
        };
        let title = "Relaunch with new flags";
        let act = Dialog::new("host_relaunch", icons::SLIDERS, title)
            .width(520.0)
            .show(ctx, |d| {
                d.body(|ui| {
                    let p = palette(ui.ctx());
                    ui.label(
                        "belai rc stops taking work, waits for its sessions and workers, then \
                         restarts with these flags.",
                    );
                    let now = if f.saved.is_empty() {
                        "as typed when rc was started".to_string()
                    } else {
                        f.saved
                            .iter()
                            .map(|(k, v)| format!("{k}={v}"))
                            .collect::<Vec<_>>()
                            .join(" · ")
                    };
                    ui.label(
                        RichText::new(format!("Startup flags now: {now}"))
                            .small()
                            .color(p.muted),
                    );
                    if f.keeps {
                        Field::new("Start with these flags from now on")
                            .help(format!(
                                "Saved in Keleustes and on {host}. A start by hand, at login or \
                                 by Keleustes uses them. Flags typed on rc's command line win."
                            ))
                            .check(ui, &mut f.keep);
                    } else {
                        ui.label(
                            RichText::new(format!(
                                "belai on {host} keeps these flags until it is next started. \
                                 A newer belai keeps them for every start."
                            ))
                            .small()
                            .color(p.muted),
                        );
                    }
                    let (fl, was) = (&mut f.flags, &f.was);
                    Field::new("--web-controls")
                        .help("Sessions take mode, model and switch changes from Keleustes. A workflow that tests on this host needs it.")
                        .changed(fl.web_controls != was.web_controls)
                        .switch(ui, &mut fl.web_controls);
                    if !fl.web_controls {
                        fl.guardrails_off = false;
                    }
                    Field::new("--web-allow-guardrails-off")
                        .help("With web controls, guardrails may be turned off.")
                        .changed(fl.guardrails_off != was.guardrails_off)
                        .disabled_if(!fl.web_controls, "Needs --web-controls")
                        .switch(ui, &mut fl.guardrails_off);
                    Field::new("--web-project-settings")
                        .help("Keleustes may edit each offered directory's project preferences.")
                        .changed(fl.project_settings != was.project_settings)
                        .switch(ui, &mut fl.project_settings);
                    Field::new("--web-shell")
                        .help("Sessions may run a shell line on this host.")
                        .changed(fl.web_shell != was.web_shell)
                        .switch(ui, &mut fl.web_shell);
                    Field::new("--no-clone")
                        .help("Never clone a repository a factory request names.")
                        .changed(fl.no_clone != was.no_clone)
                        .switch(ui, &mut fl.no_clone);
                    let drain = &mut f.force_after_s;
                    let mut cells: [(&str, &mut String, Num<'_>); 5] = [
                        ("--max", &mut fl.max, Num::whole(1, 256).unit("sessions").blank()),
                        ("--max-workers", &mut fl.max_workers, Num::whole(1, 256).unit("workers").blank()),
                        ("--factory-reserved-workers", &mut fl.reserved, Num::whole(0, 256).unit("workers").blank()),
                        ("--idle", &mut fl.idle_s, Num::whole(60, 604_800).unit("s").blank()),
                        ("Drain for", drain, Num::whole(0, 3600).unit("s")),
                    ];
                    field::row(ui, 200.0, cells.len(), |ui, i| {
                        let (label, v, num) = &mut cells[i];
                        Field::new(label).salt(i).number(ui, v, *num);
                    });
                });
                let blocked = match g.state("rc_restart") {
                    GateState::Enabled => None,
                    GateState::Disabled(why) => Some(why),
                    GateState::Hidden => Some("This host cannot restart itself".into()),
                };
                let why = blocked.or(f.problem().map(str::to_string));
                d.foot(
                    Foot::new("Preview relaunch")
                        .icon(icons::EYE)
                        .say(why.clone().unwrap_or_else(|| AFTER_PREVIEW.into()))
                        .ready(why.is_none()),
                )
            });
        match act {
            Act::Go => self.preview_form(model, "rc_restart", f.params(), "Relaunch rc"),
            Act::Close => {}
            _ => self.relaunch = Some(f),
        }
    }

    fn edit_dialog(&mut self, ctx: &egui::Context, model: &Model, inv: &Inventory, host: &str) {
        let Some(mut e) = self.edit.take() else {
            return;
        };
        let sha = &inv.settings_sha256;
        let act = Dialog::new("host_setting", icons::SLIDERS, e.title()).show(ctx, |d| {
            d.body(|ui| e.fields(ui, sha, host));
            let (say, ready) = e.say(host);
            d.foot(
                Foot::new("Save setting")
                    .icon(icons::FLOPPY_DISK)
                    .say(say)
                    .ready(ready),
            )
        });
        match act {
            // The factory-wide collector: the same config_set on every host.
            Act::Go if e.everywhere => {
                let value = e.value.trim().to_string();
                let origin = self.origin();
                model.act(move |m| async move {
                    let res = hosts::telemetry_everywhere(m.core(), &value, origin).await?;
                    let sent = res.iter().filter(|(_, r)| r.is_ok()).count();
                    Ok(Some(Notice::Info(format!(
                        "Telemetry sent to {sent} of {} hosts",
                        res.len()
                    ))))
                });
            }
            Act::Go => {
                let req = e.request(&self.node_id, sha, self.origin());
                model.act(move |m| async move {
                    hosts::request_action(m.core(), req).await?;
                    Ok(None)
                });
            }
            Act::Close => {}
            _ => self.edit = Some(e),
        }
    }

    // ---- sessions ------------------------------------------------------------------------------

    fn sessions_tab(&mut self, ui: &mut egui::Ui, model: &Model, view: &HostView, g: &Gates) {
        let p = palette(ui.ctx());
        let now = kls_store::now_ms();
        self.workforce(ui, model, view, g);
        ui.horizontal(|ui| {
            if self.gated(ui, g, "session_prune", icons::TRASH, "Prune ended") {
                self.request(model, "session_prune", &[]);
            }
        });
        let rows = match self.sessions.get() {
            Some(Ok(r)) => r,
            Some(Err(e)) => {
                ui.colored_label(p.red, e);
                return;
            }
            None => {
                ui.spinner();
                return;
            }
        };
        let rows: Vec<&Session> = rows
            .iter()
            .filter(|s| {
                self.session_cwd
                    .as_deref()
                    .is_none_or(|d| cwd_matches(&s.cwd, d))
            })
            .collect();
        if let Some(d) = self.session_cwd.clone() {
            ui.horizontal(|ui| {
                kit::chip(ui, &icons::label(icons::FOLDER_SIMPLE, &d), p.cyan);
                if kit::ghost_button(ui, icons::X)
                    .on_hover_text("All dirs")
                    .clicked()
                {
                    self.session_cwd = None;
                }
            });
        }
        if rows.is_empty() {
            kit::empty(ui, icons::TERMINAL_WINDOW, "No sessions");
        }
        egui::Grid::new("host-sessions")
            .num_columns(5)
            .striped(true)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                for h in ["Session", "State", "Kind", "Dir", "Seen"] {
                    kit::th(ui, h);
                }
                ui.end_row();
                for s in rows.iter().take(200) {
                    let title = if s.title.is_empty() {
                        short(&s.id).to_string()
                    } else {
                        s.title.clone()
                    };
                    if kit::link(ui, &title, p.cyan).clicked() {
                        model.go(crate::Screen::Sessions, Some(s.id.clone()));
                    }
                    ui.label(RichText::new(&s.state).color(kit::status_color(&p, &s.state)));
                    ui.label(&s.kind);
                    ui.label(kit::mono(&s.cwd, 12.0, p.muted));
                    ui.label(RichText::new(fmt::ago(now, s.updated_at)).color(p.muted));
                    ui.end_row();
                }
            });
    }

    /// Live workers and crew runs (WP-B), with pause, resume and stop
    /// through the existing dispatch kinds (WP-D), gated by what the host
    /// takes. The gateway checks the kill switch on every dispatch.
    fn workforce(&mut self, ui: &mut egui::Ui, model: &Model, view: &HostView, g: &Gates) {
        let p = palette(ui.ctx());
        let now = kls_store::now_ms();
        let Some((at, st)) = &view.status else {
            return;
        };
        let caps = view
            .node
            .as_ref()
            .map(|n| n.host.capabilities.clone())
            .unwrap_or_default();
        kit::section(
            ui,
            icons::USERS_THREE,
            "Workers",
            false,
            |ui| {
                ui.label(RichText::new(fmt::ago(now, *at)).color(p.muted));
            },
            |ui| {
                if st.workers.is_empty() {
                    kit::empty(ui, icons::USERS_THREE, "No workers");
                }
                egui::Grid::new("host-workers")
                    .num_columns(6)
                    .striped(true)
                    .spacing([14.0, 6.0])
                    .show(ui, |ui| {
                        for h in ["Profile", "State", "Card", "Dir", "Done / failed", ""] {
                            kit::th(ui, h);
                        }
                        ui.end_row();
                        for w in &st.workers {
                            ui.label(kit::mono(&w.profile, 12.0, p.text));
                            ui.label(
                                RichText::new(&w.state).color(kit::status_color(&p, &w.state)),
                            )
                            .on_hover_text(&w.reason);
                            ui.label(kit::mono(or_dash(&w.card_id), 12.0, p.muted));
                            ui.label(kit::mono(&w.cwd, 12.0, p.muted));
                            ui.label(format!("{} / {}", w.done, w.failed));
                            ui.horizontal(|ui| {
                                let live = !matches!(w.state.as_str(), "stopped" | "failed");
                                let ctl =
                                    |ui: &mut egui::Ui, kind: &str, icon: &str, text: &str| {
                                        let ok =
                                            g.online && !g.stopped && caps.takes_dispatch(kind);
                                        let why = if !g.online {
                                            "Offline"
                                        } else if g.stopped {
                                            "Factory stopped"
                                        } else {
                                            "Host update needed"
                                        };
                                        if ui
                                            .add_enabled(
                                                ok,
                                                egui::Button::new(icons::label(icon, text)),
                                            )
                                            .on_disabled_hover_text(why)
                                            .clicked()
                                        {
                                            let spec = kls_core::DispatchSpec {
                                                kind: kind.into(),
                                                worker_id: w.id.clone(),
                                                session_id: w.session_id.clone(),
                                                trigger: Some(kls_core::gateway::Trigger {
                                                    source: "console".into(),
                                                    subject: "fleet.host/sessions".into(),
                                                    ..Default::default()
                                                }),
                                                ..Default::default()
                                            };
                                            let node = self.node_id.clone();
                                            model.act(move |m| async move {
                                                m.core().gateway()?.dispatch(&node, spec).await?;
                                                Ok(None)
                                            });
                                        }
                                    };
                                if live && w.state == "paused" {
                                    ctl(ui, "resume", icons::PLAY, "Resume");
                                } else if live {
                                    ctl(ui, "pause", icons::PAUSE, "Pause");
                                }
                                if live && !w.session_id.is_empty() {
                                    ctl(ui, "stop", icons::STOP, "Stop");
                                }
                                if !w.session_id.is_empty()
                                    && kit::ghost_button(ui, icons::TERMINAL_WINDOW)
                                        .on_hover_text("Open session")
                                        .clicked()
                                {
                                    model.go(crate::Screen::Sessions, Some(w.session_id.clone()));
                                }
                            });
                            ui.end_row();
                        }
                    });
                for r in &st.crew_runs {
                    ui.horizontal(|ui| {
                        ui.label(icons::label(icons::USERS_THREE, &r.crew));
                        ui.label(RichText::new(&r.state).color(kit::status_color(&p, &r.state)));
                        ui.label(RichText::new(r.scope_dirs.join(" ")).color(p.muted));
                        ui.label(format!("max {}", r.max_workers));
                    });
                }
            },
        );
        ui.add_space(8.0);
    }

    // ---- provision ----------------------------------------------------------------------------

    fn provision(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        view: &HostView,
        g: &Gates,
        name: &str,
    ) {
        let p = palette(ui.ctx());
        if self.plan_sel.is_none() {
            self.plan_sel = view.plans.first().map(|p| p.id.clone());
        }
        let plan = view
            .plans
            .iter()
            .find(|x| Some(&x.id) == self.plan_sel.as_ref())
            .cloned();
        let inv = inventory_or_card(ui, view);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().interact_size.y = field::HEIGHT;
            let plans: Vec<(Option<String>, &str)> = view
                .plans
                .iter()
                .map(|x| (Some(x.id.clone()), x.name.as_str()))
                .collect();
            if Field::bare("Choose a plan")
                .width(260.0)
                .select(ui, &mut self.plan_sel, &plans)
                .changed()
            {
                self.plan_previews.clear();
            }
            if kit::ghost_button(ui, &icons::label(icons::PLUS, "Baseline plan")).clicked() {
                model.act(|m| async move {
                    hosts::save_plan(m.core(), "", "Baseline dev host", &hosts::baseline_steps())
                        .await?;
                    Ok(None)
                });
            }
            if let Some(pl) = &plan {
                if kit::ghost_button(ui, &icons::label(icons::COPY, "Duplicate")).clicked() {
                    let (n, s) = (format!("{} copy", pl.name), pl.steps.clone());
                    model.act(move |m| async move {
                        hosts::save_plan(m.core(), "", &n, &s).await?;
                        Ok(None)
                    });
                }
                if kit::danger_button(ui, icons::TRASH)
                    .on_hover_text("Delete plan")
                    .clicked()
                {
                    let id = pl.id.clone();
                    self.plan_sel = None;
                    model.act(move |m| async move {
                        hosts::delete_plan(m.core(), &id).await?;
                        Ok(None)
                    });
                }
            }
            if inv.belai.update_available
                && self.gated(
                    ui,
                    g,
                    "belai_upgrade",
                    icons::ARROW_UP,
                    &format!("belai {}", inv.belai.latest),
                )
            {
                self.preview(
                    model,
                    "belai_upgrade",
                    &[("version", &inv.belai.latest)],
                    "Upgrade belai",
                );
            }
            if self.gated(ui, g, "rc_restart", icons::ARROWS_CLOCKWISE, "Restart rc") {
                // After an upgrade the host checks it came back on that version
                // and rolls back to belai.prev if not.
                let expect = upgrade_target(&view.actions);
                let mut params = vec![("force_after_s", "300")];
                if let Some(v) = expect.as_deref() {
                    params.push(("expect_version", v));
                }
                self.preview(model, "rc_restart", &params, "Restart remote control");
            }
            if self.gated(
                ui,
                g,
                "rc_restart",
                icons::SLIDERS,
                "Relaunch with new flags",
            ) {
                self.relaunch = Some(RelaunchForm::of(&inv));
            }
        });
        let Some(plan) = plan else {
            kit::empty(ui, icons::WRENCH, "No plans");
            self.history(ui, model, view);
            return;
        };
        let previews: Vec<Option<HostActionRow>> = self
            .plan_previews
            .iter()
            .map(|id| view.actions.iter().find(|a| &a.id == id).cloned())
            .collect();
        let mut remove: Option<usize> = None;
        egui::Grid::new("host-plan-steps")
            .num_columns(5)
            .striped(true)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                for h in ["#", "Step", "Class", "Preview", ""] {
                    kit::th(ui, h);
                }
                ui.end_row();
                for (i, s) in plan.steps.iter().enumerate() {
                    ui.label(format!("{}", i + 1));
                    let label = if s.label.is_empty() {
                        s.kind.clone()
                    } else {
                        s.label.clone()
                    };
                    ui.label(label)
                        .on_hover_text(serde_json::to_string(&s.params).unwrap_or_default());
                    ui.label(hosts::class_of(&s.kind).map(Class::as_str).unwrap_or("?"));
                    match previews.get(i).cloned().flatten() {
                        Some(r) if r.state == "done" => {
                            ui.label(kit::mono(&summary(&r.preview_json), 12.0, p.text))
                                .on_hover_text(pretty(&r.preview_json));
                        }
                        Some(r) => {
                            ui.label(RichText::new(&r.state).color(state_color(&p, &r.state)))
                                .on_hover_text(&r.error);
                        }
                        None => {
                            ui.label(RichText::new("-").color(p.muted));
                        }
                    }
                    if kit::ghost_button(ui, icons::X)
                        .on_hover_text("Remove step")
                        .clicked()
                    {
                        remove = Some(i);
                    }
                    ui.end_row();
                }
            });
        if let Some(i) = remove {
            let mut steps = plan.steps.clone();
            steps.remove(i);
            self.save_steps(model, &plan.id, &plan.name, steps);
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().interact_size.y = field::HEIGHT;
            let kinds = hosts::KINDS.map(|(k, _)| (k, k));
            Field::bare("Choose a step").mono().width(220.0).select(
                ui,
                &mut self.new_step_kind,
                &kinds,
            );
            Field::bare("key=value, key=value")
                .mono()
                .width(280.0)
                .text(ui, &mut self.new_step_params);
            if kit::ghost_button(ui, &icons::label(icons::PLUS, "Add step")).clicked() {
                let mut steps = plan.steps.clone();
                steps.push(PlanStep {
                    kind: self.new_step_kind.clone(),
                    params: parse_params(&self.new_step_params),
                    label: String::new(),
                });
                self.new_step_params.clear();
                self.save_steps(model, &plan.id, &plan.name, steps);
            }
        });
        ui.add_space(6.0);
        let all_done = !previews.is_empty()
            && previews.len() == plan.steps.len()
            && previews
                .iter()
                .all(|r| r.as_ref().is_some_and(|r| r.state == "done"));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().interact_size.y = field::HEIGHT;
            let can = g.online && !g.stopped && !plan.steps.is_empty();
            if ui
                .add_enabled(
                    can,
                    egui::Button::new(icons::label(icons::EYE, "Preview on host")),
                )
                .on_disabled_hover_text(if g.online {
                    "Factory stopped"
                } else {
                    "Offline"
                })
                .clicked()
            {
                let (pid, node, o, inbox) = (
                    plan.id.clone(),
                    self.node_id.clone(),
                    self.origin(),
                    self.inbox.clone(),
                );
                model.act(move |m| async move {
                    let rows = hosts::preview_plan(m.core(), &pid, &node, o).await?;
                    inbox
                        .lock()
                        .unwrap()
                        .push(Msg::PlanPreviews(rows.into_iter().map(|r| r.id).collect()));
                    m.egui_ctx().request_repaint();
                    Ok(None)
                });
            }
            Field::bare(format!("Type {name} to confirm"))
                .salt("plan_typed")
                .width(260.0)
                .text(ui, &mut self.plan_typed);
            let ok = all_done && can && self.plan_typed.trim() == name;
            if ui
                .add_enabled(ok, egui::Button::new(icons::label(icons::CHECK, "Run")))
                .on_disabled_hover_text(if !all_done {
                    "Preview every step"
                } else {
                    "Type the host name"
                })
                .clicked()
            {
                let (pid, node, typed, ids, o) = (
                    plan.id.clone(),
                    self.node_id.clone(),
                    self.plan_typed.trim().to_string(),
                    self.plan_previews.clone(),
                    self.origin(),
                );
                self.plan_typed.clear();
                model.act(move |m| async move {
                    hosts::run_plan(m.core(), &pid, &node, &typed, &ids, o).await?;
                    Ok(Some(Notice::Info("Plan started".into())))
                });
            }
        });
        self.history(ui, model, view);
    }

    fn save_steps(&self, model: &Model, id: &str, name: &str, steps: Vec<PlanStep>) {
        let (id, name) = (id.to_string(), name.to_string());
        model.act(move |m| async move {
            hosts::save_plan(m.core(), &id, &name, &steps).await?;
            Ok(None)
        });
    }

    /// HM-9 / §3.11: the running plan (else the latest run), each step with
    /// its progress bar, and the scrubbed log (≤200 lines) of the step in
    /// flight or the one picked.
    fn run_progress(&mut self, ui: &mut egui::Ui, model: &Model, view: &HostView) {
        let Some(run) = view
            .plan_runs
            .iter()
            .find(|r| matches!(r.state.as_str(), "running" | "cancelling"))
            .or_else(|| view.plan_runs.first())
            .cloned()
        else {
            return;
        };
        let p = palette(ui.ctx());
        let steps = view
            .plans
            .iter()
            .find(|x| x.id == run.plan_id)
            .map(|x| x.steps.clone())
            .unwrap_or_default();
        let acts = view.run_actions(&run.id);
        let live = matches!(run.state.as_str(), "running" | "cancelling");
        // Follow the step in flight unless the person picked one.
        if live
            && let Some(cur) = acts.iter().rev().find(|a| !a.settled())
            && self.run_lines.as_ref().is_none_or(|(id, _)| {
                // Not this run's, or the step that just finished.
                acts.iter()
                    .find(|a| &a.id == id)
                    .is_none_or(|a| a.settled() && a.step + 1 == cur.step)
            })
        {
            self.pick_run_lines(model, &cur.id);
        }
        ui.add_space(8.0);
        let title = format!(
            "{} · {}",
            if live { "Running" } else { "Last run" },
            run.state
        );
        let mut pick: Option<String> = None;
        kit::section(
            ui,
            icons::WRENCH,
            &title,
            live,
            |_| {},
            |ui| {
                let total = steps.len().max(acts.len()).max(1);
                ui.add(
                    egui::ProgressBar::new(run_fraction(&acts, total))
                        .text(format!("step {}/{total}", run.step.max(0)))
                        .desired_width(320.0),
                );
                egui::Grid::new("host-run-steps")
                    .num_columns(4)
                    .spacing([14.0, 4.0])
                    .show(ui, |ui| {
                        for i in 0..total {
                            let n = i as i64 + 1;
                            let label = steps
                                .get(i)
                                .map(|s| {
                                    if s.label.is_empty() {
                                        s.kind.clone()
                                    } else {
                                        s.label.clone()
                                    }
                                })
                                .unwrap_or_else(|| format!("step {n}"));
                            ui.label(format!("{n}"));
                            ui.label(label);
                            match acts.iter().rev().find(|a| a.step == n) {
                                Some(a) => {
                                    let frac = if a.state == "done" {
                                        1.0
                                    } else {
                                        a.pct as f32 / 100.0
                                    };
                                    let text = if a.step_label.is_empty() {
                                        a.state.clone()
                                    } else {
                                        format!("{} · {}", a.state, a.step_label)
                                    };
                                    ui.add(
                                        egui::ProgressBar::new(frac)
                                            .text(text)
                                            .desired_width(220.0),
                                    )
                                    .on_hover_text(&a.error);
                                    if kit::ghost_button(ui, icons::FILE_TEXT)
                                        .on_hover_text("Log")
                                        .clicked()
                                    {
                                        pick = Some(a.id.clone());
                                    }
                                }
                                None => {
                                    ui.label(RichText::new("-").color(p.muted));
                                    ui.label("");
                                }
                            }
                            ui.end_row();
                        }
                    });
                if let Some((id, l)) = &self.run_lines
                    && acts.iter().any(|a| &a.id == id)
                {
                    ui.label(kit::mono(&format!("log {}", short(id)), 11.0, p.muted));
                    let text = match l.get() {
                        Some(Ok(rows)) => tail_lines(&rows, RUN_LOG_LINES),
                        Some(Err(e)) => e,
                        None => String::new(),
                    };
                    egui::ScrollArea::vertical()
                        .id_salt("host-run-log")
                        .max_height(220.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(kit::mono(&text, 11.0, p.text)).selectable(true),
                            );
                        });
                }
            },
        );
        if let Some(id) = pick {
            self.pick_run_lines(model, &id);
        }
    }

    fn pick_run_lines(&mut self, model: &Model, action_id: &str) {
        if self
            .run_lines
            .as_ref()
            .is_some_and(|(id, _)| id == action_id)
        {
            return;
        }
        let id2 = action_id.to_string();
        let l = Loader::new(model, &["host.action."], move |core| {
            let i = id2.clone();
            async move { hosts::lines(&core, &i).await }
        });
        self.run_lines = Some((action_id.to_string(), l));
    }

    fn history(&mut self, ui: &mut egui::Ui, model: &Model, view: &HostView) {
        self.run_progress(ui, model, view);
        let p = palette(ui.ctx());
        ui.add_space(8.0);
        kit::section(
            ui,
            icons::CLOCK,
            "History",
            false,
            |_| {},
            |ui| {
                if view.plan_runs.is_empty() {
                    kit::empty(ui, icons::CLOCK, "No runs");
                }
                for r in &view.plan_runs {
                    let o: Origin = serde_json::from_str(&r.origin_json).unwrap_or_default();
                    let name = view
                        .plans
                        .iter()
                        .find(|x| x.id == r.plan_id)
                        .map(|x| x.name.clone())
                        .unwrap_or_else(|| short(&r.plan_id).into());
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(&r.state).color(state_color(&p, &r.state)));
                        ui.label(fmt::when(r.started_at));
                        ui.label(RichText::new(&name).strong());
                        ui.label(RichText::new(format!("by {}", o.label())).color(p.muted));
                        ui.label(format!("step {}", r.step));
                        if !r.error.is_empty() {
                            ui.colored_label(p.red, &r.error);
                        }
                        if r.state == "running"
                            && kit::ghost_button(ui, &icons::label(icons::STOP, "Cancel")).clicked()
                        {
                            let id = r.id.clone();
                            model.act(move |m| async move {
                                hosts::cancel_plan_run(m.core(), &id).await?;
                                Ok(None)
                            });
                        }
                    });
                }
            },
        );
    }

    // ---- diagnostics --------------------------------------------------------------------------

    fn diagnostics(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        view: &HostView,
        g: &Gates,
        node: &kls_store::Node,
    ) {
        let p = palette(ui.ctx());
        let now = kls_store::now_ms();
        let inv = inventory_or_card(ui, view);
        kit::section(
            ui,
            icons::LIST_CHECKS,
            "Preflight",
            false,
            |_| {},
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    if self.gated(ui, g, "preflight", icons::ARROW_CLOCKWISE, "Run") {
                        self.request(model, "preflight", &[]);
                    }
                    for c in &inv.preflight {
                        let mark = match c.status.as_str() {
                            "ok" => "✓",
                            "warn" => "!",
                            "skip" => "-",
                            _ => "✗",
                        };
                        ui.label(
                            RichText::new(format!("{mark} {}", c.id))
                                .color(state_color(&p, &c.status)),
                        )
                        .on_hover_text(&c.hint);
                    }
                });
            },
        );
        ui.add_space(6.0);
        kit::section(
            ui,
            icons::PLUGS_CONNECTED,
            "Link",
            false,
            |_| {},
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    status_line(ui, view.online, "link");
                    ui.label(format!(
                        "seen {}",
                        node.last_seen_at
                            .map(|t| fmt::ago(now, t))
                            .unwrap_or_else(|| "never".into())
                    ));
                    match hosts::link_rtt_ms(&view.actions) {
                        Some(ms) => ui
                            .label(format!("rtt ≤{ms}ms"))
                            .on_hover_text("Fastest recent action round trip"),
                        None => ui.label(RichText::new("rtt unknown").color(p.muted)),
                    };
                    ui.label(format!("resume_after {}", node.server_acked));
                    match inv.cert_left_ms(now) {
                        Some(left) => {
                            let c = if left > CERT_WARN_MS { p.text } else { p.amber };
                            ui.label(
                                RichText::new(if left > 0 {
                                    format!("cert expires {}", days(left))
                                } else {
                                    "cert expired".to_string()
                                })
                                .color(c),
                            )
                            .on_hover_text(fmt::when(inv.link.cert_not_after_ms));
                        }
                        None => {
                            ui.label(RichText::new("cert unknown").color(p.muted));
                        }
                    }
                    match inv.clock_skew_ms() {
                        Some(ms) => {
                            let c = if ms.abs() > SKEW_WARN_MS {
                                p.amber
                            } else {
                                p.text
                            };
                            ui.label(RichText::new(format!("clock skew {}", skew(ms))).color(c))
                                .on_hover_text(
                                    "Host clock at report minus arrival (latency included)",
                                );
                        }
                        None => {
                            ui.label(RichText::new("clock skew unknown").color(p.muted));
                        }
                    }
                });
            },
        );
        ui.add_space(6.0);
        kit::section(
            ui,
            icons::DATABASE,
            "Disk",
            false,
            |_| {},
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("sessions {}", bytes(inv.disk.sessions)));
                    ui.label(format!("worktrees {}", bytes(inv.disk.worktrees)));
                    ui.label(format!("logs {}", bytes(inv.disk.logs)));
                    ui.label(format!("free {}", bytes(inv.disk.free)));
                    if self.gated(ui, g, "session_prune", icons::TRASH, "Prune sessions") {
                        self.request(model, "session_prune", &[]);
                    }
                    let stale: Vec<String> = inv
                        .worktrees
                        .iter()
                        .filter(|w| w.stale)
                        .map(|w| w.path.clone())
                        .collect();
                    if !stale.is_empty()
                        && self.gated(
                            ui,
                            g,
                            "worktree_drop",
                            icons::TRASH,
                            &format!("Drop worktrees ({})", stale.len()),
                        )
                    {
                        for w in &stale {
                            self.request(model, "worktree_drop", &[("path", w)]);
                        }
                    }
                });
                for w in inv.worktrees.iter().filter(|w| w.stale) {
                    ui.horizontal(|ui| {
                        ui.label(kit::mono(&w.path, 12.0, p.muted));
                        ui.label(bytes(w.bytes));
                        if self.gated(ui, g, "worktree_drop", icons::TRASH, "Drop") {
                            self.request(model, "worktree_drop", &[("path", &w.path)]);
                        }
                    });
                }
            },
        );
        ui.add_space(6.0);
        kit::section(
            ui,
            icons::WRENCH,
            "Tools",
            false,
            |_| {},
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    for t in &inv.tools {
                        let v = if t.version.is_empty() {
                            "-"
                        } else {
                            &t.version
                        };
                        ui.label(
                            RichText::new(format!(
                                "{} {v} {}",
                                t.name,
                                if t.ok { "✓" } else { "" }
                            ))
                            .color(if t.ok {
                                p.text
                            } else {
                                p.muted
                            }),
                        )
                        .on_hover_text(&t.note);
                    }
                });
            },
        );
        ui.add_space(6.0);
        kit::section(
            ui,
            icons::FILE_TEXT,
            "Log",
            false,
            |_| {},
            |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().interact_size.y = field::HEIGHT;
                    ui.label("rc.log");
                    let lines = [200u32, 500, 1000].map(|n| (n, format!("Last {n} lines")));
                    Field::bare("Lines")
                        .width(160.0)
                        .select(ui, &mut self.log_lines, &lines);
                    if self.gated(ui, g, "log_tail", icons::ARROW_CLOCKWISE, "Fetch") {
                        let n = self.log_lines.to_string();
                        self.request(model, "log_tail", &[("lines", &n)]);
                    }
                    if kit::ghost_button(ui, &icons::label(icons::COPY, "Copy bundle"))
                        .on_hover_text("Inventory and checks, no secrets")
                        .clicked()
                    {
                        ui.ctx()
                            .copy_text(serde_json::to_string_pretty(&inv).unwrap_or_default());
                    }
                });
                if let Some(a) = latest_done(&view.actions, "log_tail") {
                    let v: serde_json::Value =
                        serde_json::from_str(&a.result_json).unwrap_or_default();
                    let text = v
                        .get("lines")
                        .and_then(|l| l.as_array())
                        .map(|l| {
                            l.iter()
                                .filter_map(|x| x.as_str())
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .unwrap_or_else(|| pretty(&a.result_json));
                    egui::ScrollArea::vertical()
                        .id_salt("host-log")
                        .max_height(320.0)
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(kit::mono(&text, 11.0, p.text)).selectable(true),
                            );
                        });
                }
            },
        );
        self.shell(ui, model, g);
    }

    /// HM-15: one command, no shell, only when the host runs with
    /// --keleustes-shell and the provision gate. Preview, then the host name.
    fn shell(&mut self, ui: &mut egui::Ui, model: &Model, g: &Gates) {
        if g.state("shell_exec") == GateState::Hidden {
            return;
        }
        ui.add_space(6.0);
        kit::section(
            ui,
            icons::TERMINAL,
            "Shell",
            false,
            |_| {},
            |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().interact_size.y = field::HEIGHT;
                    Field::bare("program arg arg")
                        .icon(icons::TERMINAL)
                        .mono()
                        .width(380.0)
                        .text(ui, &mut self.shell_argv);
                    let argv: Vec<&str> = self.shell_argv.split_whitespace().collect();
                    if !argv.is_empty() && self.gated(ui, g, "shell_exec", icons::EYE, "Preview") {
                        let json = serde_json::to_string(&argv).unwrap_or_default();
                        self.preview(
                            model,
                            "shell_exec",
                            &[("argv_json", &json)],
                            "Run a command",
                        );
                    }
                });
            },
        );
    }

    // ---- audit --------------------------------------------------------------------------------

    fn audit(&mut self, ui: &mut egui::Ui, model: &Model, view: &HostView) {
        let p = palette(ui.ctx());
        if kit::ghost_button(ui, &icons::label(icons::ARROW_SQUARE_OUT, "Open in Audit")).clicked()
        {
            model.go(crate::Screen::Audit, Some(format!("node:{}", self.node_id)));
        }
        let mut pick: Option<String> = None;
        egui::Grid::new("host-actions")
            .num_columns(6)
            .striped(true)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                for h in ["When", "Action", "Class", "State", "Origin", "Error"] {
                    kit::th(ui, h);
                }
                ui.end_row();
                for a in view.actions.iter().take(200) {
                    ui.label(RichText::new(fmt::when(a.requested_at)).color(p.muted));
                    let label = format!("{}{}", a.kind, if a.dry_run { " (preview)" } else { "" });
                    if kit::link(ui, &label, p.cyan)
                        .on_hover_text("Lines")
                        .clicked()
                    {
                        pick = Some(a.id.clone());
                    }
                    ui.label(&a.class);
                    ui.label(RichText::new(&a.state).color(state_color(&p, &a.state)));
                    ui.label(RichText::new(a.origin().label()).color(p.muted));
                    ui.label(RichText::new(&a.error).color(p.red));
                    ui.end_row();
                }
            });
        if let Some(id) = pick {
            let id2 = id.clone();
            let l = Loader::new(model, &["host.action."], move |core| {
                let i = id2.clone();
                async move { hosts::lines(&core, &i).await }
            });
            self.lines = Some((id, l));
        }
        if let Some((id, l)) = &self.lines {
            ui.add_space(6.0);
            ui.label(kit::mono(&format!("lines {}", short(id)), 12.0, p.muted));
            if let Some(Ok(rows)) = l.get() {
                let text = rows
                    .iter()
                    .map(|r| r.line.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                egui::ScrollArea::vertical()
                    .id_salt("host-lines")
                    .max_height(260.0)
                    .show(ui, |ui| {
                        ui.add(egui::Label::new(kit::mono(&text, 11.0, p.text)).selectable(true));
                    });
            }
        }
    }
}

// ---- helpers ---------------------------------------------------------------------------------

/// Settings keys the Config tab offers, with how the host takes them
/// (belai `config.RemoteKeys`; the host is the final gate).
const REMOTE_KEYS: &[(&str, &str, &str)] = &[
    ("Model", "model", "set"),
    ("Model", "effort", "set"),
    ("Safety", "sandbox.mode", "tighten"),
    ("Safety", "guardrails", "tighten"),
    ("Safety", "ask_permission", "tighten"),
    ("Safety", "read_only", "tighten"),
    ("Workers", "agents.enabled", "set"),
    ("Workers", "agents.max_workers", "set"),
    ("Sessions", "session_retention_days", "set"),
    ("Sync", "sync.remote_prompts", "tighten"),
    ("Sync", "sync.hooks", "tighten"),
    ("A2A", "a2a.enabled", "tighten"),
    // OpenTelemetry export (row 50): facts only; headers name a host env var.
    ("Telemetry", "telemetry.otlp_endpoint", "set"),
    ("Telemetry", "telemetry.traces", "set"),
    ("Telemetry", "telemetry.metrics", "set"),
];

/// The prefix of one OTLP export header key (`telemetry.headers.<Name>`).
const TELEMETRY_HEADER: &str = "telemetry.headers.";

/// A `config_get` result as key → value: the host's `remote_keys` rows
/// first (the effective values), then its redacted settings flattened.
pub fn config_values(result_json: &str) -> BTreeMap<String, String> {
    let v: serde_json::Value = serde_json::from_str(result_json).unwrap_or_default();
    let mut out = flatten(v.get("settings").unwrap_or(&serde_json::Value::Null));
    for k in v
        .get("remote_keys")
        .and_then(|k| k.as_array())
        .into_iter()
        .flatten()
    {
        if let (Some(key), Some(val)) = (k["key"].as_str(), k["value"].as_str()) {
            out.insert(key.to_string(), val.to_string());
        }
    }
    out
}

/// The OTLP header names a `config_get` result lists (values stay redacted).
pub fn telemetry_headers(values: &BTreeMap<String, String>) -> Vec<String> {
    let mut out: Vec<String> = values
        .keys()
        .filter_map(|k| k.strip_prefix(TELEMETRY_HEADER))
        .map(|rest| rest.split('.').next().unwrap_or(rest).to_string())
        .filter(|n| !n.is_empty())
        .collect();
    out.dedup();
    out
}

/// The built-in agents a repo can switch: what the host advertises, then
/// the bundled catalogue (builtin-agents P1) for a host that lists none.
pub fn agent_names(advertised: &[String]) -> Vec<String> {
    let mut out: Vec<String> = advertised.to_vec();
    if out.is_empty() {
        out = kls_engine::catalogue::profiles()
            .iter()
            .filter(|p| p.is_worker() || p.is_background())
            .map(|p| p.name.clone())
            .collect();
    }
    out.sort();
    out.dedup();
    out
}

/// One name for a library kind on both sides (a host's "profile" is the
/// library's agent kind).
fn lib_kind(kind: &str) -> String {
    if kind == "profile" {
        kls_core::vault::AGENT_KIND.to_string()
    } else {
        kind.to_string()
    }
}

/// Vulnetix scanner subcommands a repo may run.
const SCANS: [&str; 5] = ["sca", "sast", "secrets", "iac", "containers"];

/// A sensor whose profile is locked reports a "protection" check (belai
/// `internal/products/sensor.go`): its uninstall needs a code.
fn locked(st: &hosts::ProductStatus) -> bool {
    st.product == "sensor" && st.checks.iter().any(|c| c.id == "protection")
}

fn product_name(id: &str) -> &'static str {
    match id {
        "cli" => "CLI",
        "package_firewall" => "Package firewall",
        "ai_firewall" => "AI firewall",
        "sensor" => "Sensor",
        "broker" => "Model broker",
        _ => "Product",
    }
}

/// The products a node of this kind can have: a broker is its own product.
fn products_of(kind: &str) -> &'static [&'static str] {
    if kind == "broker" {
        &[hosts::BROKER_PRODUCT]
    } else {
        &hosts::PRODUCTS
    }
}

/// A product's state and version in words: never a bare dash.
fn product_word(reported: bool, st: Option<&hosts::ProductStatus>) -> (&str, &str) {
    match st {
        None if reported => ("not reported", ""),
        None => ("no report yet", ""),
        Some(s) if s.state.is_empty() => ("not reported", s.version.as_str()),
        Some(s) if s.state == "absent" => ("not installed", ""),
        Some(s) => (s.state.as_str(), s.version.as_str()),
    }
}

fn product_icon(id: &str) -> &'static str {
    match id {
        "cli" => icons::TERMINAL,
        "package_firewall" => icons::PACKAGE,
        "ai_firewall" => icons::SHIELD_CHECK,
        "sensor" => icons::RADAR,
        "broker" => icons::CPU,
        _ => icons::CIRCLE,
    }
}

fn product_parts_label(id: &str) -> &'static str {
    if id == "ai_firewall" {
        "Clients"
    } else {
        "Ecosystems"
    }
}

/// The Vulnesis console page for a product (org policy lives there).
fn console_url(id: &str) -> &'static str {
    match id {
        "package_firewall" => "https://www.vulnes.is/resolve/package-firewall",
        "ai_firewall" => "https://www.vulnes.is/resolve/ai-firewall",
        "sensor" => "https://www.vulnes.is/resolve/sensor",
        "broker" => "https://github.com/Vulnesis/keleustes/blob/main/docs/local-llm.md",
        _ => "https://www.vulnes.is/",
    }
}

fn auth_mode(s: &hosts::ProductStatus) -> String {
    match s.product.as_str() {
        "cli" if s.authenticated => format!("org {} {}", short(&s.org_id), s.auth_source),
        "cli" => "signed out".into(),
        "sensor" if !s.mode.is_empty() => format!(
            "{} {}",
            s.mode,
            if s.running { "running" } else { "stopped" }
        ),
        "sensor" => "mode not reported".into(),
        _ => "no sign-in".into(),
    }
}

fn state_color(p: &crate::theme::Palette, state: &str) -> egui::Color32 {
    match state {
        "active" | "configured" | "installed" | "ok" | "done" | "accepted" => p.green,
        "degraded" | "warn" | "needs_human" | "running" | "queued" => p.amber,
        "error" | "failed" | "refused" => p.red,
        "absent" | "unsupported" | "skip" | "cancelled" | "-" | "" | "not reported"
        | "not installed" | "no report yet" => p.muted,
        s => kit::status_color(p, s),
    }
}

/// The host's inventory, or (drawn in its place) why there is none: waiting
/// for the first report, or not reporting and why (board 7).
fn inventory_or_state(ui: &mut egui::Ui, view: &HostView) -> Option<Inventory> {
    if let Some((_, i)) = &view.inventory {
        return Some(i.clone());
    }
    report_card(ui, view);
    None
}

/// The inventory for a tab that also shows other facts: a missing report
/// gets its card above them, and the tab reads an empty inventory.
fn inventory_or_card(ui: &mut egui::Ui, view: &HostView) -> Inventory {
    let inv = inventory_or_state(ui, view);
    if inv.is_none() {
        ui.add_space(10.0);
    }
    inv.unwrap_or_default()
}

fn report_card(ui: &mut egui::Ui, view: &HostView) {
    let p = palette(ui.ctx());
    let now = kls_store::now_ms();
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        match view.report_state(now) {
            hosts::ReportState::Reported(_) => {}
            hosts::ReportState::Waiting { since } => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Waiting for the first report").strong());
                });
                ui.label(
                    RichText::new(format!(
                        "Joined {}. A host reports within a minute of linking.",
                        fmt::ago(now, since)
                    ))
                    .color(p.muted),
                );
            }
            hosts::ReportState::NotReporting(why) => {
                ui.label(
                    RichText::new(icons::label(icons::WARNING, "Not reported"))
                        .strong()
                        .color(p.amber),
                );
                ui.label(RichText::new(why).color(p.muted));
            }
        }
    });
}

fn status_line(ui: &mut egui::Ui, ok: bool, text: &str) {
    let p = palette(ui.ctx());
    let (m, c) = if ok { ("✓", p.green) } else { ("!", p.amber) };
    ui.label(RichText::new(format!("{m} {text}")).color(c));
}

fn or_dash(s: &str) -> &str {
    if s.is_empty() { "-" } else { s }
}

fn short(s: &str) -> &str {
    s.get(..8).unwrap_or(s)
}

fn param(a: &HostActionRow, k: &str) -> String {
    a.params().get(k).cloned().unwrap_or_default()
}

fn repo_title(r: &hosts::HostRepo) -> String {
    if r.owner.is_empty() {
        r.path.clone()
    } else {
        format!("{}/{}", r.owner, r.name)
    }
}

fn bytes(n: i64) -> String {
    let f = n as f64;
    if n <= 0 {
        "-".into()
    } else if f >= 1e9 {
        format!("{:.1}G", f / 1e9)
    } else if f >= 1e6 {
        format!("{:.0}M", f / 1e6)
    } else {
        format!("{:.0}K", f / 1e3)
    }
}

fn pretty(json: &str) -> String {
    serde_json::from_str::<serde_json::Value>(json)
        .ok()
        .and_then(|v| serde_json::to_string_pretty(&v).ok())
        .unwrap_or_else(|| json.to_string())
}

/// One line for a preview: its argv when it has one.
fn summary(preview_json: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(preview_json).unwrap_or_default();
    let argv = v.get("argv").and_then(|a| a.as_array()).map(|a| {
        a.iter()
            .filter_map(|x| x.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    });
    let s = argv.unwrap_or_else(|| preview_json.to_string());
    s.chars().take(80).collect()
}

/// The version a finished belai upgrade installed, when no restart has run
/// since: what the next rc_restart should come back on.
pub fn upgrade_target(actions: &[HostActionRow]) -> Option<String> {
    let up = latest_done(actions, "belai_upgrade")?;
    if latest_done(actions, "rc_restart").is_some_and(|r| r.requested_at > up.requested_at) {
        return None;
    }
    up.params()
        .get("version")
        .cloned()
        .filter(|v| !v.is_empty())
}

/// The newest finished action of `kind`.
fn latest_done(actions: &[HostActionRow], kind: &str) -> Option<HostActionRow> {
    actions
        .iter()
        .filter(|a| a.kind == kind && a.state == "done" && !a.dry_run)
        .max_by_key(|a| a.requested_at)
        .cloned()
}

/// The latest `config_get` for a scope: global (`None`) or a project path.
pub fn latest_config(actions: &[HostActionRow], project: Option<&str>) -> Option<HostActionRow> {
    actions
        .iter()
        .filter(|a| a.kind == "config_get" && a.state == "done" && !a.dry_run)
        .filter(|a| {
            let ps = a.params();
            let scope = ps.get("scope").map(String::as_str).unwrap_or("global");
            match project {
                None => scope != "project",
                Some(p) => scope == "project" && ps.get("path").is_some_and(|x| x == p),
            }
        })
        .max_by_key(|a| a.requested_at)
        .cloned()
}

/// A certificate with less than this left shows amber.
const CERT_WARN_MS: i64 = 30 * 86_400_000;
/// A clock further off than this shows amber.
const SKEW_WARN_MS: i64 = 5_000;
/// The provision log keeps the last lines only (§3.11).
const RUN_LOG_LINES: usize = 200;

/// "21d", "5h", "12m".
fn days(ms: i64) -> String {
    let ms = ms.max(0);
    if ms >= 86_400_000 {
        format!("{}d", ms / 86_400_000)
    } else if ms >= 3_600_000 {
        format!("{}h", ms / 3_600_000)
    } else {
        format!("{}m", ms / 60_000)
    }
}

/// "+0.2s", "-3.0s".
fn skew(ms: i64) -> String {
    format!(
        "{}{:.1}s",
        if ms >= 0 { "+" } else { "-" },
        ms.abs() as f64 / 1000.0
    )
}

/// How far a plan run is: done steps plus the running one's percentage.
pub fn run_fraction(acts: &[HostActionRow], total: usize) -> f32 {
    let mut by_step: BTreeMap<i64, f32> = BTreeMap::new();
    for a in acts {
        let f = if a.state == "done" {
            1.0
        } else {
            a.pct.clamp(0, 100) as f32 / 100.0
        };
        by_step.insert(a.step, f);
    }
    (by_step.values().sum::<f32>() / total.max(1) as f32).clamp(0.0, 1.0)
}

/// The last `n` lines, joined.
pub fn tail_lines(rows: &[kls_core::hosts::HostActionLine], n: usize) -> String {
    let skip = rows.len().saturating_sub(n);
    rows[skip..]
        .iter()
        .map(|r| r.line.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether a worktree belongs to a repo row (by path, owner/name or name).
pub fn worktree_of(w: &hosts::WorktreeFact, r: &hosts::HostRepo) -> bool {
    !w.repo.is_empty()
        && (w.repo == r.path
            || (!r.owner.is_empty() && w.repo == format!("{}/{}", r.owner, r.name))
            || (!r.name.is_empty() && w.repo == r.name))
}

/// Whether a session's cwd is in a repo path the inventory reports
/// (home-relative `~/src/api` against an absolute cwd).
pub fn cwd_matches(cwd: &str, path: &str) -> bool {
    let cwd = cwd.trim_end_matches('/');
    let path = path.trim_end_matches('/');
    if path.is_empty() {
        return false;
    }
    let under = |base: &str| cwd == base || cwd.starts_with(&format!("{base}/"));
    match path.strip_prefix('~') {
        Some(rest) if !rest.is_empty() => {
            under(path) || {
                // Absolute cwd: some home directory, then the rest.
                cwd.find(rest).is_some_and(|i| {
                    let after = &cwd[i + rest.len()..];
                    (after.is_empty() || after.starts_with('/'))
                        && cwd[..i].matches('/').count() >= 1
                })
            }
        }
        _ => under(path),
    }
}

/// Dotted keys for a JSON object (`{"a":{"b":1}}` → `a.b = 1`).
pub fn flatten(v: &serde_json::Value) -> BTreeMap<String, String> {
    fn walk(prefix: &str, v: &serde_json::Value, out: &mut BTreeMap<String, String>) {
        match v {
            serde_json::Value::Object(m) => {
                for (k, x) in m {
                    let key = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{prefix}.{k}")
                    };
                    walk(&key, x, out);
                }
            }
            serde_json::Value::String(s) => {
                out.insert(prefix.into(), s.clone());
            }
            other => {
                out.insert(prefix.into(), other.to_string());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk("", v, &mut out);
    out
}

/// `key=value, key=value` into step params.
pub fn parse_params(s: &str) -> BTreeMap<String, String> {
    s.split(',')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .filter(|(k, _)| !k.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relaunch_sends_only_the_flags_that_changed() {
        let mut inv = Inventory::default();
        inv.gates.web_shell = true;
        inv.limits.max_sessions = 3;
        inv.limits.max_workers = 4;
        inv.limits.idle_s = 1800;
        let mut f = RelaunchForm::of(&inv);
        assert_eq!(f.problem(), Some("Nothing changed"));
        f.flags.web_controls = true;
        f.flags.web_shell = false;
        f.flags.max_workers = "6".into();
        assert_eq!(f.problem(), None);
        let got: Vec<(&str, String)> = f.params();
        assert_eq!(
            got,
            vec![
                ("force_after_s", "300".to_string()),
                ("web_controls", "true".to_string()),
                ("web_shell", "false".to_string()),
                ("max_workers", "6".to_string()),
            ]
        );
        // An rc that keeps no flags is never sent `persist`.
        f.keep = false;
        assert_eq!(f.params().len(), 4);
        f.keeps = true;
        assert_eq!(f.params().last(), Some(&("persist", "false".to_string())));
        f.keep = true;
        assert_eq!(f.params().len(), 4);
        f.flags.web_controls = false;
        f.flags.guardrails_off = true;
        assert_eq!(f.problem(), Some("Guardrails off needs web controls"));
        f.flags.guardrails_off = false;
        f.flags.max = "lots".into();
        assert_eq!(f.problem(), Some("Caps take whole numbers"));
    }

    #[test]
    fn a_broker_gets_only_the_tabs_it_reports() {
        assert_eq!(Tab::for_kind("node"), &Tab::ALL);
        let b = Tab::for_kind("broker");
        assert_eq!(b.first(), Some(&Tab::Overview));
        assert!(b.contains(&Tab::Products) && b.contains(&Tab::Audit));
        assert!(!b.contains(&Tab::Repos) && !b.contains(&Tab::Sessions));
        assert_eq!(products_of("broker"), &[hosts::BROKER_PRODUCT]);
        assert_eq!(product_word(true, None).0, "not reported");
        let absent = hosts::ProductStatus {
            state: "absent".into(),
            ..Default::default()
        };
        assert_eq!(product_word(true, Some(&absent)).0, "not installed");
    }

    #[test]
    fn targets_split_node_tab_and_item() {
        assert_eq!(
            parse_target("n1/products?item=cli"),
            Some(Target {
                node: "n1".into(),
                tab: Tab::Products,
                item: Some("cli".into())
            })
        );
        assert_eq!(parse_target("n1").unwrap().tab, Tab::Overview);
        assert_eq!(parse_target("n1/bogus").unwrap().tab, Tab::Overview);
        assert_eq!(
            parse_target("n1/agents/acme/api").unwrap().item.as_deref(),
            Some("acme/api")
        );
        assert_eq!(parse_target(""), None);
        for t in Tab::ALL {
            assert_eq!(Tab::parse(t.slug()), t);
        }
        assert_eq!(link("n1", Tab::Repos), "keleustes://fleet/n1/repos");
    }

    fn gates(level: Level) -> Gates {
        Gates {
            online: true,
            stopped: false,
            level: Some(level),
            offered: hosts::KINDS.iter().map(|(k, _)| k.to_string()).collect(),
            shell: false,
            project_settings: true,
        }
    }

    #[test]
    fn gating_hides_unoffered_and_disables_by_gate() {
        let mut g = gates(Level::Read);
        assert_eq!(g.state("preflight"), GateState::Enabled);
        assert_eq!(
            g.state("config_set"),
            GateState::Disabled("Host gate: read".into())
        );
        assert_eq!(
            g.state("product_install"),
            GateState::Disabled("Host gate: read".into())
        );
        g.offered.retain(|k| k != "log_tail");
        assert_eq!(g.state("log_tail"), GateState::Hidden);
        assert_eq!(g.state("not_a_kind"), GateState::Hidden);

        let mut g = gates(Level::Provision);
        assert_eq!(g.state("product_install"), GateState::Enabled);
        assert_eq!(
            g.state("shell_exec"),
            GateState::Disabled("Host shell off".into())
        );
        g.stopped = true;
        assert_eq!(
            g.state("config_set"),
            GateState::Disabled("Factory stopped".into())
        );
        assert_eq!(g.state("preflight"), GateState::Enabled, "a click may read");
        g.online = false;
        assert_eq!(g.state("preflight"), GateState::Disabled("Offline".into()));
        // An older belai lists nothing: every action hidden.
        let old = Gates::default();
        for (k, _) in hosts::KINDS {
            assert_eq!(old.state(k), GateState::Hidden);
        }
    }

    #[test]
    fn repo_rows_link_to_repos() {
        let r = hosts::HostRepo {
            owner: "acme".into(),
            name: "api".into(),
            ..Default::default()
        };
        assert_eq!(r.link().as_deref(), Some("keleustes://repos/acme/api"));
        assert_eq!(hosts::HostRepo::default().link(), None);
    }

    #[test]
    fn restart_expects_the_upgraded_version_until_it_ran() {
        let row = |kind: &str, at: i64, params: &str| HostActionRow {
            kind: kind.into(),
            state: "done".into(),
            requested_at: at,
            params_json: params.into(),
            ..Default::default()
        };
        let up = row("belai_upgrade", 10, r#"{"version":"v0.44.0"}"#);
        assert_eq!(
            upgrade_target(std::slice::from_ref(&up)).as_deref(),
            Some("v0.44.0")
        );
        let old_restart = row("rc_restart", 5, "{}");
        assert_eq!(
            upgrade_target(&[up.clone(), old_restart]).as_deref(),
            Some("v0.44.0")
        );
        let after = row("rc_restart", 20, "{}");
        assert_eq!(upgrade_target(&[up, after]), None);
        assert_eq!(upgrade_target(&[]), None);
    }

    #[test]
    fn flatten_and_params() {
        let v = serde_json::json!({"agents": {"max_workers": 4, "enabled": true}, "model": "m"});
        let f = flatten(&v);
        assert_eq!(f["agents.max_workers"], "4");
        assert_eq!(f["model"], "m");
        let p = parse_params("product=cli, on = npm");
        assert_eq!(p["product"], "cli");
        assert_eq!(p["on"], "npm");
    }

    #[test]
    fn config_values_read_remote_keys_and_list_telemetry_headers() {
        let r = serde_json::json!({
            "scope": "global",
            "settings": {"model": "m", "telemetry": {"headers": {"x-api-key": {"present": true}}}},
            "remote_keys": [
                {"key": "telemetry.otlp_endpoint", "value": "http://localhost:4318"},
                {"key": "model", "value": "m2"}
            ]
        });
        let v = config_values(&r.to_string());
        assert_eq!(v["telemetry.otlp_endpoint"], "http://localhost:4318");
        assert_eq!(v["model"], "m2");
        assert_eq!(telemetry_headers(&v), ["x-api-key"]);
        assert!(
            REMOTE_KEYS
                .iter()
                .any(|(s, k, _)| *s == "Telemetry" && *k == "telemetry.otlp_endpoint")
        );
    }

    #[test]
    fn session_cwd_matches_home_relative_repo_paths() {
        assert!(cwd_matches("/home/u/src/api", "~/src/api"));
        assert!(cwd_matches("/home/u/src/api/sub", "~/src/api"));
        assert!(cwd_matches("~/src/api", "~/src/api/"));
        assert!(!cwd_matches("/home/u/src/api2", "~/src/api"));
        assert!(!cwd_matches("/srv/api", "~/src/api"));
        assert!(cwd_matches("/srv/api", "/srv/api"));
        assert!(!cwd_matches("/srv/api", ""));
    }

    #[test]
    fn worktrees_belong_to_their_repo_row() {
        let r = hosts::HostRepo {
            path: "~/src/api".into(),
            owner: "acme".into(),
            name: "api".into(),
            ..Default::default()
        };
        let w = |repo: &str| hosts::WorktreeFact {
            repo: repo.into(),
            ..Default::default()
        };
        assert!(worktree_of(&w("~/src/api"), &r));
        assert!(worktree_of(&w("acme/api"), &r));
        assert!(worktree_of(&w("api"), &r));
        assert!(!worktree_of(&w("acme/web"), &r));
        assert!(!worktree_of(&w(""), &r));
    }

    #[test]
    fn config_scope_picks_its_own_load() {
        let get = |id: &str, at: i64, params: &str| HostActionRow {
            id: id.into(),
            kind: "config_get".into(),
            state: "done".into(),
            requested_at: at,
            params_json: params.into(),
            ..Default::default()
        };
        let acts = [
            get("g", 1, r#"{"scope":"global"}"#),
            get("p1", 2, r#"{"scope":"project","path":"~/a"}"#),
            get("p2", 3, r#"{"scope":"project","path":"~/b"}"#),
        ];
        assert_eq!(latest_config(&acts, None).unwrap().id, "g");
        assert_eq!(latest_config(&acts, Some("~/a")).unwrap().id, "p1");
        assert!(latest_config(&acts, Some("~/c")).is_none());
    }

    #[test]
    fn run_progress_counts_done_and_running_steps() {
        let a = |step: i64, state: &str, pct: i64| HostActionRow {
            step,
            state: state.into(),
            pct,
            ..Default::default()
        };
        assert_eq!(run_fraction(&[], 4), 0.0);
        let f = run_fraction(&[a(1, "done", 0), a(2, "running", 50)], 4);
        assert!((f - 0.375).abs() < 1e-6, "{f}");
        let rows: Vec<kls_core::hosts::HostActionLine> = (0..250)
            .map(|i| kls_core::hosts::HostActionLine {
                line: format!("l{i}"),
                ..Default::default()
            })
            .collect();
        let t = tail_lines(&rows, RUN_LOG_LINES);
        assert_eq!(t.lines().count(), 200);
        assert!(t.starts_with("l50\n") && t.ends_with("l249"));
    }

    #[test]
    fn link_fact_labels() {
        assert_eq!(days(21 * 86_400_000 + 5), "21d");
        assert_eq!(days(5 * 3_600_000), "5h");
        assert_eq!(days(-1), "0m");
        assert_eq!(skew(200), "+0.2s");
        assert_eq!(skew(-3_000), "-3.0s");
    }

    #[test]
    fn trust_dir_and_worktree_drop_are_gated_like_any_change() {
        let mut g = gates(Level::Config);
        assert_eq!(g.state("repo_trust"), GateState::Enabled);
        assert_eq!(g.state("worktree_drop"), GateState::Enabled);
        g.stopped = true;
        assert!(matches!(g.state("repo_trust"), GateState::Disabled(_)));
        g.offered.retain(|k| k != "repo_trust");
        assert_eq!(g.state("repo_trust"), GateState::Hidden);
    }

    #[test]
    fn only_a_locked_sensor_asks_for_a_code() {
        let mut st = hosts::ProductStatus {
            product: "sensor".into(),
            ..Default::default()
        };
        assert!(!locked(&st));
        st.checks.push(hosts::Check {
            id: "protection".into(),
            status: "info".into(),
            hint: "locked".into(),
        });
        assert!(locked(&st));
        st.product = "cli".into();
        assert!(!locked(&st));
    }

    fn part(id: &str, label: &str, on: bool) -> hosts::Toggle {
        hosts::Toggle {
            id: id.into(),
            label: label.into(),
            on,
            ..Default::default()
        }
    }

    fn product(id: &str, state: &str) -> hosts::ProductStatus {
        hosts::ProductStatus {
            product: id.into(),
            state: state.into(),
            ..Default::default()
        }
    }

    fn inventory(products: Vec<hosts::ProductStatus>) -> Inventory {
        Inventory {
            products,
            ..Default::default()
        }
    }

    fn sent(p: &Params) -> Vec<(&str, &str)> {
        p.iter().map(|(k, v)| (*k, v.as_str())).collect()
    }

    #[test]
    fn an_install_sends_what_it_did_before() {
        let mut cli = product("cli", "absent");
        cli.latest = "v1.2.3".into();
        let inv = inventory(vec![cli, product("sensor", "active")]);
        let mut f = InstallForm::new(&inv, "cli");
        assert_eq!(
            sent(&f.params()),
            [
                ("product", "cli"),
                ("method", "brew"),
                ("version", "v1.2.3")
            ]
        );
        // Installed products are not offered; one not reported yet is.
        assert_eq!(
            f.offered(&inv),
            [("cli", "CLI"), ("broker", "Model broker")]
        );
        f.version = " ".into();
        assert!(f.say().1);
        assert_eq!(sent(&f.params()), [("product", "cli"), ("method", "brew")]);
        f.method = "direct".into();
        assert!(!f.say().1, "a direct download is pinned to a version");

        let own = format!("v{}", env!("CARGO_PKG_VERSION"));
        let f = InstallForm::new(&inv, "broker");
        assert_eq!(
            sent(&f.params()),
            [("product", "broker"), ("version", own.as_str())]
        );

        let mut f = InstallForm::new(&inv, "sensor");
        assert!(!f.say().1, "the host always refuses one without a profile");
        f.profile = " p-1 ".into();
        assert!(f.say().1);
        assert_eq!(
            sent(&f.params()),
            [("product", "sensor"), ("profile", "p-1")]
        );
    }

    #[test]
    fn only_a_broker_upgrade_names_its_version() {
        let mut b = product("broker", "active");
        b.latest = "v9.0.0".into();
        assert_eq!(
            sent(&upgrade_params("broker", &b)),
            [("product", "broker"), ("version", "v9.0.0")]
        );
        b.latest.clear();
        assert_eq!(
            upgrade_params("broker", &b)[1].1,
            format!("v{}", env!("CARGO_PKG_VERSION"))
        );
        let c = product("cli", "active");
        assert_eq!(sent(&upgrade_params("cli", &c)), [("product", "cli")]);
    }

    #[test]
    fn an_uninstall_sends_the_trimmed_code() {
        let f = UninstallForm {
            product: "sensor".into(),
            code: " ABCD-EFGH-JKLM ".into(),
        };
        assert_eq!(
            sent(&f.params()),
            [("product", "sensor"), ("code", "ABCD-EFGH-JKLM")]
        );
    }

    #[test]
    fn firewall_coverage_left_alone_sends_what_is_covered_now() {
        let mut pkg = product("package_firewall", "active");
        pkg.parts = vec![
            part("npm", "npm", true),
            part("pypi", "", false),
            part("go", "Go", true),
        ];
        let mut ai = product("ai_firewall", "active");
        ai.parts = vec![part("codex", "Codex", true)];
        let inv = inventory(vec![pkg, ai]);

        let mut f = PartsForm::new(&inv, "package_firewall");
        assert_eq!(
            sent(&f.params()),
            [
                ("product", "package_firewall"),
                ("on", "npm,go"),
                ("purge", "false")
            ]
        );
        assert_eq!(f.say("box"), ("2 covered on box".into(), true));
        assert_eq!(f.parts[1].1, "pypi", "a part without a name shows its id");
        // Picked last, sent in the host's order.
        f.on.push("pypi".into());
        assert_eq!(f.params()[1].1, "npm,pypi,go");
        f.purge = true;
        assert!(!f.say("box").1, "the host refuses a purge that keeps some");
        f.on.clear();
        assert_eq!(
            f.say("box"),
            ("Nothing will be covered on box".into(), true)
        );
        assert_eq!(f.params()[2].1, "true");

        let mut f = PartsForm::new(&inv, "ai_firewall");
        assert_eq!(
            sent(&f.params()),
            [
                ("product", "ai_firewall"),
                ("on", "codex"),
                ("scope", "user")
            ]
        );
        // A project scope was always refused: it named no repository.
        f.scope = "project".into();
        assert!(!f.say("box").1);
        f.path = "~/src/api".into();
        assert!(f.say("box").1);
        assert_eq!(f.params()[3], ("path", "~/src/api".to_string()));
    }

    #[test]
    fn a_clone_defaults_to_github_and_full_history() {
        let mut f = CloneForm::default();
        assert_eq!(f.say(), ("Enter an owner and a name".into(), false));
        (f.owner, f.name) = (" acme ".into(), "web".into());
        assert_eq!(f.say(), ("github.com/acme/web".into(), true));
        assert_eq!(
            sent(&f.params()),
            [
                ("forge_host", "github.com"),
                ("owner", "acme"),
                ("name", "web")
            ]
        );
        f.depth = "0".into();
        assert!(!f.say().1);
        (f.depth, f.forge_host) = ("5".into(), "git.example.com".into());
        assert_eq!(f.params()[0].1, "git.example.com");
        assert_eq!(f.params()[3], ("depth", "5".to_string()));
    }

    #[test]
    fn a_setting_opened_and_saved_is_sent_as_it_was() {
        for (_, key, _) in REMOTE_KEYS {
            for old in ["", "true", "7", "0", "odd value"] {
                let e = ConfigEdit::new(key, old, None);
                let (say, ready) = e.say("box");
                assert!(ready, "{key} {old}: {say}");
                let r = e.request("n1", "abc", Origin::owner("config"));
                assert_eq!(r.kind, "config_set");
                assert_eq!(r.if_match, "abc");
                assert_eq!(r.params["key"], *key);
                assert_eq!(r.params["value"], old);
                assert_eq!(r.params.len(), 2);
            }
        }
        let e = ConfigEdit::new("vulnetix.sweep", "true", Some("~/src/api"));
        let r = e.request("n1", "abc", Origin::owner("config"));
        assert_eq!(r.kind, "project_prefs_set");
        assert_eq!(r.if_match, "");
        assert_eq!(r.params["path"], "~/src/api");
        assert_eq!(r.params["value"], "true");
    }

    #[test]
    fn a_setting_says_what_saving_does() {
        let mut e = ConfigEdit::new("agents.max_workers", "4", None);
        assert_eq!(e.say("box").0, "Same as now");
        e.value = "8".into();
        assert_eq!(e.say("box"), ("Changes box only".into(), true));
        e.value = "65".into();
        assert!(!e.say("box").1);

        let mut e = ConfigEdit::new("telemetry.otlp_endpoint", "", None);
        e.value = "ftp://x".into();
        assert!(!e.say("box").1);
        e.value = "http://localhost:4318".into();
        e.everywhere = true;
        assert!(e.say("box").0.contains("every host"));

        let mut e = ConfigEdit::new("vulnetix.sweep", "true", Some("~/a"));
        e.value.clear();
        assert_eq!(e.say("box"), ("Clears this setting on box".into(), true));
        assert!(!ConfigEdit::new("", "", Some("~/a")).say("box").1);

        let mut e = ConfigEdit::new(TELEMETRY_HEADER, "", None);
        assert_eq!(e.title(), "Add telemetry header");
        assert!(!e.say("box").1);
        e.key.push_str("x-api-key");
        e.value = "env:".into();
        assert!(!e.say("box").1);
        e.value = "env:OTEL_KEY".into();
        assert_eq!(e.say("box"), ("Changes box only".into(), true));
        assert_eq!(e.title(), "Add telemetry header", "typing keeps the title");
        e.value = "secret".into();
        assert!(!e.say("box").1);
    }

    #[test]
    fn dispatch_says_why_it_is_off() {
        let mut h = kls_store::HostInfo::default();
        let mut g = Gates {
            online: true,
            ..Default::default()
        };
        assert_eq!(dispatch_off(&h, false, &g), Some("No rc on host"));
        h.capabilities.remote_control = true;
        assert_eq!(dispatch_off(&h, false, &g), None);
        g.stopped = true;
        assert_eq!(dispatch_off(&h, false, &g), Some("Factory stopped"));
        g.online = false;
        assert_eq!(dispatch_off(&h, false, &g), Some("Offline"));
        assert_eq!(dispatch_off(&h, true, &g), Some("No rc on host"));
    }

    #[test]
    fn the_host_name_is_typed_for_provision_and_shell_only() {
        let row = |kind: &str| HostActionRow {
            kind: kind.into(),
            ..Default::default()
        };
        assert!(needs_name(&row("product_install")));
        assert!(needs_name(&row("shell_exec")));
        assert!(!needs_name(&row("config_set")));
        assert!(!needs_name(&row("preflight")));
        assert_eq!(run_verb("product_uninstall"), ("Run uninstall", true));
        assert_eq!(run_verb("repo_clone"), ("Clone", false));
    }
}
