//! Fleet: connected belai nodes, adding one here or elsewhere (the launch
//! window), renaming and revoking.

mod launch;
pub(crate) use launch::broker_state;

use crate::fmt;
use crate::icons;
use crate::kit;
use crate::kit::dialog::{self, Act, Dialog, Foot};
use crate::kit::field::{self, Field, Num};
use crate::model::{Model, Notice, Snapshot};
use crate::theme::{palette, primary_button};
use egui::RichText;
use egui_extras::{Column, TableBuilder};
use kls_core::belai::{self, schedules::cron_shape};
use kls_store::Node;
use kls_store::belai::HostSchedule;

#[derive(Default)]
pub struct Fleet {
    /// The open Add node window. Closing it drops the tokens it shows.
    add: Option<launch::Launch>,
    confirm_revoke: Option<(String, String)>,
    rename: Option<(String, String)>,
    /// Node policy and requests waiting for approval (WP-I); built on first draw.
    cross: Option<crate::loader::Loader<CrossHost>>,
    updates: Option<crate::fleet_updates::Updates>,
    new_schedule: Option<ScheduleForm>,
    /// The library install being prepared: (node, item id), and a pending
    /// confirm for a hook or MCP server.
    lib_install: (String, String),
    lib_confirm: bool,
    /// A hook install waiting on its files' confirmation (P5 item 1).
    lib_files: Option<crate::screens::library::FilesConfirm>,
    /// Which nodes the table lists; Active unless the owner picks another.
    filter: NodeFilter,
    /// Revokes started here, by node id, so the row can show them happen.
    revoking: Revoking,
    /// The open Rejoin window.
    rejoin_picker: Option<RejoinPicker>,
}

/// The table's node filter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum NodeFilter {
    #[default]
    Active,
    Revoked,
    All,
}

/// Where a revoke started in Fleet has got to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// Sent; the hub has not answered.
    Revoking,
    /// Revoked at this time (ms); the row stays in Active a moment.
    Revoked(i64),
}

/// How long a just-revoked node stays in the Active list.
pub(crate) const REVOKED_LINGER_MS: i64 = 3_000;

type Revoking = std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, Phase>>>;

/// What a row shows for `n`: a revoke in flight or just done overrides the
/// stored state.
pub(crate) fn phase_of(
    n: &Node,
    phases: &std::collections::HashMap<String, Phase>,
) -> Option<Phase> {
    phases.get(&n.id).copied()
}

/// Whether the table lists `n` under `filter` at `now`.
pub(crate) fn listed(n: &Node, filter: NodeFilter, phase: Option<Phase>, now: i64) -> bool {
    let lingering = match phase {
        Some(Phase::Revoking) => true,
        Some(Phase::Revoked(at)) => now - at < REVOKED_LINGER_MS,
        None => false,
    };
    match filter {
        NodeFilter::All => true,
        NodeFilter::Revoked => n.revoked_at.is_some() && !matches!(phase, Some(Phase::Revoking)),
        NodeFilter::Active => n.revoked_at.is_none() || lingering,
    }
}

/// The node kind as the owner knows it.
pub(crate) fn kind_label(kind: &str) -> &str {
    match kind {
        "node" | "" => "belai",
        "broker" => "Model broker",
        "keleustes" => "Keleustes",
        k => k,
    }
}

/// The first block of a node id, enough to tell rows apart.
pub(crate) fn short_id(id: &str) -> String {
    let head: String = id.chars().take(8).collect();
    if id.chars().count() > 8 {
        format!("{head}…")
    } else {
        head
    }
}

#[derive(Clone, Default)]
struct CrossHost {
    policy: kls_core::belai::fleet::Policy,
    waiting: Vec<kls_store::belai::NodeRequest>,
    recent: Vec<kls_store::belai::NodeRequest>,
    /// Each node's latest live status (WP-B).
    status: Vec<(String, i64, kls_core::belai::status::NodeStatus)>,
    /// Open host requests (WP-J).
    attention: Vec<kls_store::belai::Attention>,
    /// Host schedules (WP-G).
    schedules: Vec<kls_store::belai::HostSchedule>,
    /// Library items that can go to a node (WP-E).
    library: Vec<kls_store::vault::LibraryItem>,
    /// The automatic library sync queues backups and installs (#20).
    auto_sync: bool,
    /// Each node's latest library scan (WP-K).
    scans: Vec<(String, Vec<kls_store::belai::ScanItem>)>,
    /// Each node's provider plan windows (row 48).
    plan: Vec<(String, Vec<kls_core::belai::plan::PlanLimit>)>,
}

/// How long a join token may last.
fn ttl_num() -> Num<'static> {
    Num::whole(5, 1440).unit("minutes").step(5.0)
}

/// A join token's lifetime in milliseconds, when the box holds one.
fn ttl_ms(minutes: &str) -> Option<i64> {
    let m = ttl_num().read(minutes).ok()??;
    Some(m as i64 * 60_000)
}

/// "Rename node", shared with the host view.
pub(crate) fn rename_dialog(ctx: &egui::Context, now: &str, name: &mut String) -> Act {
    Dialog::new("rename_node", icons::PENCIL_SIMPLE, "Rename node")
        .width(480.0)
        .show(ctx, |d| {
            let first = d.opened;
            d.body(|ui| {
                Field::new("Name")
                    .max_chars(kls_core::hosts::NODE_NAME_MAX)
                    .focus(first)
                    .text(ui, name);
            });
            let (say, ready) = rename_say(now, name);
            d.foot(
                Foot::new("Save name")
                    .icon(icons::FLOPPY_DISK)
                    .say(say)
                    .ready(ready),
            )
        })
}

fn rename_say(now: &str, name: &str) -> (String, bool) {
    let n = name.trim();
    if n.is_empty() {
        ("Enter a name".into(), false)
    } else if n == now {
        (format!("Named {now} now"), false)
    } else {
        (format!("{now} becomes {n}"), true)
    }
}

/// "Revoke this node?", shared with the host view.
pub(crate) fn revoke_dialog(ctx: &egui::Context, name: &str) -> Act {
    let title = format!("Revoke {name}?");
    dialog::confirm(
        ctx,
        "revoke_node",
        icons::PROHIBIT,
        &title,
        "Revoke node",
        |ui| {
            ui.label(
                "Its certificate stops working at once. Rejoin in Fleet makes it a node again.",
            );
        },
    )
}

/// Whether `n` was revoked and can join again under its own id
/// (`kls_core::rejoin`).
pub(crate) fn can_rejoin(n: &Node, nodes: &[Node]) -> bool {
    kls_core::rejoin::can_rejoin(n, nodes)
}

type CanRejoin<'a> = Vec<(&'a Node, kls_core::rejoin::Eligible)>;
type CannotRejoin<'a> = Vec<(&'a Node, kls_core::rejoin::Ineligible)>;

/// The revoked nodes as the Rejoin window lists them: those that can
/// rejoin, newest revoke first, and those that cannot, with why.
pub(crate) fn rejoin_lists(nodes: &[Node]) -> (CanRejoin<'_>, CannotRejoin<'_>) {
    let (mut yes, mut no) = (Vec::new(), Vec::new());
    for n in nodes {
        match kls_core::rejoin::eligibility(n, nodes) {
            Some(Ok(e)) => yes.push((n, e)),
            Some(Err(why)) => no.push((n, why)),
            None => {}
        }
    }
    yes.sort_by_key(|(n, _)| std::cmp::Reverse(n.revoked_at));
    no.sort_by_key(|(n, _)| std::cmp::Reverse(n.revoked_at));
    (yes, no)
}

/// Whether the program on this machine is `n`, revoked: then a launch here
/// takes it back. Any other revoked node rejoins by a command, which also
/// works when pasted on this machine.
fn rejoins_here(n: &Node) -> bool {
    match n.kind.as_str() {
        "broker" => {
            let s = kls_core::llm::bootstrap::status();
            s.revoked && s.node_id == n.id
        }
        _ => {
            let s = belai::bootstrap::status();
            s.revoked && s.node_id == n.id
        }
    }
}

/// The Rejoin window: which revoked node to take back.
#[derive(Default)]
struct RejoinPicker {
    picked: Option<String>,
}

impl RejoinPicker {
    fn show(&mut self, ctx: &egui::Context, nodes: &[Node]) -> (Act, Option<String>) {
        let (yes, no) = rejoin_lists(nodes);
        if self
            .picked
            .as_ref()
            .is_none_or(|id| !yes.iter().any(|(n, _)| &n.id == id))
        {
            self.picked = yes.first().map(|(n, _)| n.id.clone());
        }
        let now = kls_store::now_ms();
        let act = Dialog::new(
            "rejoin_node",
            icons::ARROW_CLOCKWISE,
            "Rejoin a revoked node",
        )
        .width(640.0)
        .show(ctx, |d| {
            d.body(|ui| {
                let p = palette(ui.ctx());
                ui.label(
                    RichText::new(
                        "A revoked node comes back under its own id, with its name, \
                             sessions and audit trail. Its host stops answering as any \
                             other node of its kind.",
                    )
                    .color(p.muted),
                );
                ui.label(kit::caps(&format!("Can rejoin · {}", yes.len()), p.muted));
                if yes.is_empty() {
                    kit::empty(ui, icons::CHECK, "No revoked node can rejoin");
                }
                for (n, e) in &yes {
                    let on = self.picked.as_deref() == Some(n.id.as_str());
                    let (r, _) = kit::list_row(ui, ("rejoin", &n.id), on, |ui| {
                        ui.vertical(|ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(&n.name).strong());
                                kit::tag(ui, kind_label(&n.kind));
                                ui.label(kit::mono(&short_id(&n.id), 11.0, p.muted));
                            });
                            let when = n.revoked_at.map(|t| fmt::ago(now, t)).unwrap_or_default();
                            let how = if rejoins_here(n) {
                                "rejoins from this machine"
                            } else {
                                "rejoins by a command run on its host"
                            };
                            ui.label(
                                RichText::new(format!(
                                    "{} · revoked {when} · {how}",
                                    n.host.hostname
                                ))
                                .size(12.0)
                                .color(p.muted),
                            );
                            if !e.replaces.is_empty() {
                                let names: Vec<&str> = e
                                    .replaces
                                    .iter()
                                    .filter_map(|id| nodes.iter().find(|x| &x.id == id))
                                    .map(|x| x.name.as_str())
                                    .collect();
                                ui.label(
                                    RichText::new(icons::label(
                                        icons::WARNING,
                                        &format!(
                                            "Replaces {}: it is revoked when {} is back",
                                            names.join(", "),
                                            n.name
                                        ),
                                    ))
                                    .size(12.0)
                                    .color(p.amber),
                                );
                            }
                        });
                    });
                    if r.clicked() {
                        self.picked = Some(n.id.clone());
                    }
                }
                if !no.is_empty() {
                    let more = format!("Cannot rejoin · {}", no.len());
                    field::disclosure(ui, "rejoin_no", (&more, &more), false, |ui| {
                        for (n, why) in &no {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(&n.name).strong());
                                ui.label(kit::mono(&short_id(&n.id), 11.0, p.muted));
                                ui.label(RichText::new(why.say(nodes)).color(p.muted));
                            });
                        }
                    });
                }
            });
            let picked = yes
                .iter()
                .find(|(n, _)| self.picked.as_deref() == Some(n.id.as_str()));
            let (verb, say) = match picked {
                Some((n, _)) if rejoins_here(n) => (
                    format!("Rejoin {}", n.name),
                    "Joins it on this machine".to_string(),
                ),
                Some((n, _)) => (
                    format!("Rejoin {}", n.name),
                    format!("Makes a single-use command to run on {}", n.host.hostname),
                ),
                None => ("Rejoin".into(), "Choose a node".into()),
            };
            d.foot(
                Foot::new(&verb)
                    .icon(icons::ARROW_CLOCKWISE)
                    .say(say)
                    .ready(picked.is_some()),
            )
        });
        (act, self.picked.clone())
    }
}

/// The "Runs" choices; blank is a schedule typed by hand.
const RUNS: [(&str, &str); 5] = [
    ("@hourly", "Hourly"),
    ("@daily", "Daily"),
    ("@weekly", "Weekly"),
    ("@monthly", "Monthly"),
    ("", "Custom"),
];

/// A new host schedule, from Fleet (any node) or from one host's view.
pub(crate) struct ScheduleForm {
    node: String,
    agent: String,
    dir: String,
    runs: String,
    cron: String,
}

impl ScheduleForm {
    pub(crate) fn new(node: &str) -> Self {
        Self {
            node: node.into(),
            agent: String::new(),
            dir: String::new(),
            runs: "@daily".into(),
            cron: String::new(),
        }
    }

    fn cron(&self) -> &str {
        if self.runs.is_empty() {
            self.cron.trim()
        } else {
            &self.runs
        }
    }

    pub(crate) fn schedule(&self) -> HostSchedule {
        HostSchedule {
            node_id: self.node.clone(),
            profile: self.agent.trim().into(),
            cron: self.cron().into(),
            cwd: self.dir.clone(),
            enabled: true,
            ..Default::default()
        }
    }

    /// Drops what another node does not have.
    fn fit(&mut self, host: &kls_store::HostInfo) {
        if belai::advertises_agents(host) && !belai::offers_agent(host, self.agent.trim()) {
            self.agent.clear();
        }
        if !host.trusted_dirs.contains(&self.dir) {
            self.dir.clear();
        }
    }

    /// The node has no such agent, so saving would be refused.
    fn unknown_agent(&self, node: &kls_store::Node) -> bool {
        let a = self.agent.trim();
        !a.is_empty() && belai::advertises_agents(&node.host) && !belai::offers_agent(&node.host, a)
    }

    fn say(&self, node: Option<&kls_store::Node>) -> (String, bool) {
        let no = |s: &str| (s.to_string(), false);
        let Some(node) = node else {
            return no("Choose a node");
        };
        if self.agent.trim().is_empty() || self.unknown_agent(node) {
            no("Choose an agent")
        } else if self.dir.is_empty() {
            no("Choose a directory")
        } else if self.cron().is_empty() {
            no("Enter a schedule")
        } else if !cron_shape(self.cron()) {
            no("Change the schedule to continue")
        } else {
            let runs = RUNS
                .iter()
                .find(|(v, _)| *v == self.runs && !v.is_empty())
                .map_or(self.cron().to_string(), |(_, l)| l.to_lowercase());
            (format!("{}, {runs}", self.agent.trim()), true)
        }
    }

    /// `nodes` are those it may go to; one fixes the node.
    pub(crate) fn show(&mut self, ctx: &egui::Context, nodes: &[&kls_store::Node]) -> Act {
        Dialog::new("host_schedule", icons::CALENDAR, "New host schedule")
            .width(560.0)
            .show(ctx, |d| {
                d.body(|ui| self.fields(ui, nodes));
                let (say, ready) = self.say(nodes.iter().find(|n| n.id == self.node).copied());
                d.foot(
                    Foot::new("Add schedule")
                        .icon(icons::PLUS)
                        .say(say)
                        .ready(ready),
                )
            })
    }

    fn fields(&mut self, ui: &mut egui::Ui, nodes: &[&kls_store::Node]) {
        field::row(ui, 220.0, 2, |ui, i| {
            let node = nodes.iter().find(|n| n.id == self.node).copied();
            if i == 0 {
                if let [only] = nodes {
                    self.node = only.id.clone();
                    Field::new("Node").read_only(ui, &only.name);
                    return;
                }
                let all: Vec<(String, &str)> = nodes
                    .iter()
                    .map(|n| (n.id.clone(), n.name.as_str()))
                    .collect();
                if Field::new("Node")
                    .hint("Choose a node")
                    .select(ui, &mut self.node, &all)
                    .changed()
                    && let Some(n) = nodes.iter().find(|n| n.id == self.node)
                {
                    self.fit(&n.host);
                }
                return;
            }
            let mut agents: Vec<&str> = Vec::new();
            if let Some(n) = node {
                let routes = n.host.capabilities.agent_routes.iter().map(|r| &r.name);
                for a in n.host.agents.iter().chain(routes) {
                    if !agents.contains(&a.as_str()) {
                        agents.push(a);
                    }
                }
            }
            let bad = node.filter(|n| self.unknown_agent(n));
            Field::new("Agent")
                .hint("Choose an agent")
                .error(
                    bad.map(|n| format!("{} has no agent with this name.", n.name))
                        .unwrap_or_default(),
                )
                .suggest(ui, &mut self.agent, &agents);
        });
        let node = nodes.iter().find(|n| n.id == self.node);
        let dirs: Vec<(String, &str)> = node
            .map(|n| n.host.trusted_dirs.iter())
            .into_iter()
            .flatten()
            .map(|d| (d.clone(), d.as_str()))
            .collect();
        Field::new("Directory")
            .mono()
            .hint("Choose a directory")
            .help("Trusted directories on this node")
            .disabled_if(
                node.is_some() && dirs.is_empty(),
                "This node has no trusted directory. Trust one on its Repos tab first.",
            )
            .select(ui, &mut self.dir, &dirs);
        Field::new("Runs").segments(ui, &mut self.runs, &RUNS);
        if self.runs.is_empty() {
            let bad = !self.cron.trim().is_empty() && !cron_shape(&self.cron);
            Field::new("Schedule")
                .mono()
                .hint("0 3 * * *")
                .help("Five cron fields: minute, hour, day, month and weekday.")
                .error(if bad {
                    "Use five cron fields made of digits and * / , -"
                } else {
                    ""
                })
                .text(ui, &mut self.cron);
        }
    }
}

/// The capability tags a node shows.
fn capability_tags(c: &kls_store::Capabilities) -> Vec<String> {
    let mut out = Vec::new();
    if c.remote_control {
        out.push("rc".to_string());
    }
    if c.harness_only {
        out.push("harness sessions only".into());
    }
    if c.gh_authenticated {
        out.push("gh".into());
    }
    if c.terminal {
        out.push("terminal".into());
    }
    out.extend(c.providers.iter().cloned());
    out
}

impl Fleet {
    pub fn new() -> Self {
        Self::default()
    }

    /// Shows the command for a belai token minted elsewhere (the tray).
    pub fn show_token(&mut self, model: &Model, token: String, expires_at: i64) {
        self.add
            .insert(launch::Launch::open(model))
            .show_token(token, expires_at);
    }

    /// Opens the window that starts belai and the broker.
    pub fn launch(&mut self, model: &Model) {
        self.add = Some(launch::Launch::open(model));
    }

    /// Opens the Rejoin window with `node_id` picked.
    pub fn rejoin(&mut self, _model: &Model, node_id: &str) {
        self.rejoin_picker = Some(RejoinPicker {
            picked: Some(node_id.into()),
        });
    }

    /// Takes the revoked node back: a launch here when the program on this
    /// machine is that node, otherwise the command for its host.
    fn start_rejoin(&mut self, model: &Model, node_id: &str) {
        let snap = model.snapshot();
        let Some(n) = snap.nodes.iter().find(|n| n.id == node_id) else {
            return;
        };
        self.add = Some(launch::Launch::rejoin(model, n, rejoins_here(n)));
    }

    fn rejoin_dialog(&mut self, ctx: &egui::Context, model: &Model, snap: &Snapshot) {
        let Some(picker) = &mut self.rejoin_picker else {
            return;
        };
        let (act, picked) = picker.show(ctx, &snap.nodes);
        match act {
            Act::Go => {
                self.rejoin_picker = None;
                if let Some(id) = picked {
                    self.start_rejoin(model, &id);
                }
            }
            Act::Close => self.rejoin_picker = None,
            _ => {}
        }
    }

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        snap: &Snapshot,
        relaunch: &crate::relaunch::Relaunch,
    ) {
        // An open host view replaces the list (screens/host.rs).
        if crate::screens::host::show(ui, model, snap) {
            return;
        }
        let p = palette(ui.ctx());
        let can = snap
            .nodes
            .iter()
            .filter(|n| can_rejoin(n, &snap.nodes))
            .count();
        kit::page_header(ui, icons::HARD_DRIVES, "Fleet", |ui| {
            if primary_button(ui, &icons::label(icons::PLUS, "Add node")).clicked() {
                self.add = Some(launch::Launch::open(model));
            }
            let label = icons::label(icons::ARROW_CLOCKWISE, &format!("Rejoin node · {can}"));
            if kit::ghost_button(ui, &label)
                .on_hover_text("Take a revoked node back under its own id")
                .clicked()
            {
                self.rejoin_picker = Some(RejoinPicker::default());
            }
        });

        self.updates
            .get_or_insert_with(|| crate::fleet_updates::Updates::new(model))
            .here(ui, model, relaunch);
        ui.add_space(18.0);

        self.cross_ui(ui, model, snap);

        if snap.nodes.is_empty() {
            kit::card(ui)
                .inner_margin(egui::Margin::same(20))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(icons::label(icons::HARD_DRIVES, "No nodes"))
                                .color(p.muted),
                        );
                        if primary_button(ui, &icons::label(icons::PLUS, "Add node")).clicked() {
                            self.add = Some(launch::Launch::open(model));
                        }
                    });
                    // Both start on this host by themselves: say how that goes.
                    launch::belai_state(ui, &kls_core::belai::bootstrap::status());
                    launch::broker_state(ui, &kls_core::llm::bootstrap::status());
                });
        } else {
            self.filter_bar(ui, snap);
            ui.add_space(8.0);
            egui::ScrollArea::horizontal()
                .id_salt("fleet_nodes")
                .show(ui, |ui| self.table(ui, model, snap));
        }

        // "Last seen" labels age without any event.
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs(5));

        self.revoke_dialog(ui.ctx(), model);
        self.rename_dialog(ui.ctx(), model, snap);
        self.rejoin_dialog(ui.ctx(), model, snap);
        if let Some(l) = &mut self.add
            && !l.ui(ui.ctx(), model, &snap.listen_addr)
        {
            self.add = None;
        }
    }

    /// Active, Revoked, All, with counts; and what happens to revoked rows.
    fn filter_bar(&mut self, ui: &mut egui::Ui, snap: &Snapshot) {
        let p = palette(ui.ctx());
        let now = kls_store::now_ms();
        let phases = self.revoking.lock().unwrap().clone();
        let count = |f: NodeFilter| {
            snap.nodes
                .iter()
                .filter(|n| listed(n, f, phase_of(n, &phases), now))
                .count()
        };
        let options = [
            (
                NodeFilter::Active,
                format!("Active {}", count(NodeFilter::Active)),
            ),
            (
                NodeFilter::Revoked,
                format!("Revoked {}", count(NodeFilter::Revoked)),
            ),
            (NodeFilter::All, format!("All {}", count(NodeFilter::All))),
        ];
        ui.horizontal_wrapped(|ui| {
            ui.allocate_ui(egui::vec2(320.0, 34.0), |ui| {
                Field::bare("").segments(ui, &mut self.filter, &options);
            });
            ui.add_space(8.0);
            ui.label(
                RichText::new(
                    "Revoked nodes leave this list a few seconds after revoking. \
                     Their history stays in Audit.",
                )
                .size(12.0)
                .color(p.muted),
            );
        });
    }

    fn table(&mut self, ui: &mut egui::Ui, model: &Model, snap: &Snapshot) {
        let now = kls_store::now_ms();
        let p = palette(ui.ctx());
        let phases = {
            let mut g = self.revoking.lock().unwrap();
            // A revoke that finished a while ago has nothing left to show.
            g.retain(|_, ph| match ph {
                Phase::Revoking => true,
                Phase::Revoked(at) => now - *at < REVOKED_LINGER_MS + 1_000,
            });
            if !g.is_empty() {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(250));
            }
            g.clone()
        };
        let filter = self.filter;
        let rows: Vec<&Node> = snap
            .nodes
            .iter()
            .filter(|n| listed(n, filter, phase_of(n, &phases), now))
            .collect();
        if rows.is_empty() {
            kit::empty(
                ui,
                icons::HARD_DRIVES,
                match filter {
                    NodeFilter::Revoked => "No revoked nodes",
                    _ => "No active nodes. Add one, or rejoin a revoked one.",
                },
            );
            return;
        }
        kit::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(12, 4))
                .show(ui, |ui| {
                    // Rows do not open anything: the Open button does, so a
                    // click can never land on a node other than the one named.
                    TableBuilder::new(ui)
                        .striped(false)
                        .resizable(true)
                        .column(Column::auto().at_least(100.0))
                        .column(Column::auto().at_least(140.0))
                        .column(Column::auto().at_least(90.0))
                        .column(Column::auto().at_least(160.0))
                        .column(Column::auto().at_least(60.0))
                        .column(Column::auto().at_least(150.0))
                        .column(Column::auto().at_least(70.0))
                        // Only a column that cannot be dragged follows the page width.
                        .column(
                            Column::remainder()
                                .at_least(90.0)
                                .clip(true)
                                .resizable(false),
                        )
                        .column(Column::auto().at_least(150.0))
                        .header(30.0, |mut h| {
                            for t in [
                                "Status",
                                "Name",
                                "Kind",
                                "Host",
                                "Version",
                                "Update",
                                "Last seen",
                                "Capabilities",
                                "",
                            ] {
                                h.col(|ui| {
                                    kit::rule(ui);
                                    kit::th(ui, t);
                                });
                            }
                        })
                        .body(|mut body| {
                            for n in rows.iter().copied() {
                                let is_online = snap.online.contains(&n.id);
                                let phase = phase_of(n, &phases);
                                // A revoke in flight, or just done, is the row's state.
                                let revoked = n.revoked_at.is_some()
                                    || matches!(phase, Some(Phase::Revoked(_)));
                                let busy = matches!(phase, Some(Phase::Revoking));
                                body.row(44.0, |mut row| {
                                    row.col(|ui| {
                                        kit::rule(ui);
                                        if phase.is_some() {
                                            ui.multiply_opacity(0.55);
                                        }
                                        let (txt, state) = if busy {
                                            ("Revoking…", "warning")
                                        } else if revoked {
                                            ("Revoked", "revoked")
                                        } else if is_online {
                                            ("Online", "online")
                                        } else {
                                            ("Offline", "offline")
                                        };
                                        let c = if busy {
                                            p.amber
                                        } else {
                                            kit::status_color(&p, state)
                                        };
                                        ui.horizontal(|ui| {
                                            if busy {
                                                ui.add(egui::Spinner::new().size(10.0).color(c));
                                            } else {
                                                kit::dot(ui, c);
                                            }
                                            let r = ui.label(RichText::new(txt).color(c));
                                            if let Some(why) = &n.revoked_reason {
                                                r.on_hover_text(why);
                                            }
                                        });
                                    });
                                    row.col(|ui| {
                                        kit::rule(ui);
                                        ui.vertical(|ui| {
                                            ui.spacing_mut().item_spacing.y = 0.0;
                                            ui.label(RichText::new(&n.name).strong())
                                                .on_hover_text(&n.id);
                                            ui.label(kit::mono(&short_id(&n.id), 11.0, p.muted))
                                                .on_hover_text(&n.id);
                                        });
                                    });
                                    row.col(|ui| {
                                        kit::rule(ui);
                                        ui.label(RichText::new(kind_label(&n.kind)).color(p.muted));
                                    });
                                    row.col(|ui| {
                                        kit::rule(ui);
                                        ui.label(kit::mono(
                                            &format!(
                                                "{} {}/{}",
                                                n.host.hostname, n.host.os, n.host.arch
                                            ),
                                            12.0,
                                            p.muted,
                                        ));
                                    });
                                    row.col(|ui| {
                                        kit::rule(ui);
                                        let v = &n.host.belai_version;
                                        let v = v.strip_prefix("kls-broker ").unwrap_or(v);
                                        ui.label(kit::mono(v, 12.0, p.text))
                                            .on_hover_text(&n.host.belai_version);
                                    });
                                    row.col(|ui| {
                                        kit::rule(ui);
                                        if let Some(u) = &self.updates
                                            && n.revoked_at.is_none()
                                        {
                                            ui.horizontal(|ui| u.cell(ui, model, &n.id, is_online));
                                        }
                                    });
                                    row.col(|ui| {
                                        kit::rule(ui);
                                        ui.label(
                                            RichText::new(
                                                n.last_seen_at
                                                    .map(|t| fmt::ago(now, t))
                                                    .unwrap_or("never".into()),
                                            )
                                            .color(p.muted),
                                        )
                                        .on_hover_text(
                                            n.last_seen_at.map(fmt::when).unwrap_or_default(),
                                        );
                                    });
                                    row.col(|ui| {
                                        kit::rule(ui);
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        for t in capability_tags(&n.host.capabilities) {
                                            kit::tag(ui, &t);
                                        }
                                        let launch: Vec<_> = n
                                            .host
                                            .harnesses
                                            .iter()
                                            .filter(|h| h.launchable())
                                            .collect();
                                        if !launch.is_empty() {
                                            kit::chip(
                                                ui,
                                                &icons::label(
                                                    icons::ROBOT,
                                                    &launch.len().to_string(),
                                                ),
                                                p.muted,
                                            )
                                            .on_hover_text({
                                                // C8 rule 1: path, version hash, probe time.
                                                let now = kls_store::now_ms();
                                                launch
                                                    .iter()
                                                    .map(|h| {
                                                        kls_core::belai::fleet::probe_provenance(
                                                            h, now,
                                                        )
                                                    })
                                                    .collect::<Vec<_>>()
                                                    .join("\n\n")
                                            });
                                        }
                                    });
                                    row.col(|ui| {
                                        kit::rule(ui);
                                        if !busy && !revoked {
                                            ui.horizontal(|ui| {
                                                if kit::ghost_button(
                                                    ui,
                                                    &icons::label(icons::CARET_RIGHT, "Open"),
                                                )
                                                .on_hover_text(format!("Open {}", n.name))
                                                .clicked()
                                                {
                                                    crate::screens::host::open(
                                                        ui.ctx(),
                                                        &n.id,
                                                        None,
                                                    );
                                                }
                                                if is_online
                                                    && n.kind == "node"
                                                    && kit::ghost_button(ui, icons::SLIDERS)
                                                        .on_hover_text(
                                                            "Relaunch belai rc with new flags \
                                                             (web controls, shell, caps)",
                                                        )
                                                        .clicked()
                                                {
                                                    crate::screens::host::open_relaunch(
                                                        ui.ctx(),
                                                        &n.id,
                                                    );
                                                }
                                                if kit::ghost_button(ui, icons::PENCIL_SIMPLE)
                                                    .on_hover_text("Rename")
                                                    .clicked()
                                                {
                                                    self.rename =
                                                        Some((n.id.clone(), n.name.clone()));
                                                }
                                                if kit::danger_button(ui, icons::PROHIBIT)
                                                    .on_hover_text("Revoke")
                                                    .clicked()
                                                {
                                                    self.confirm_revoke =
                                                        Some((n.id.clone(), n.name.clone()));
                                                }
                                            });
                                        } else if !busy
                                            && can_rejoin(n, &snap.nodes)
                                            && ui
                                                .button(icons::label(
                                                    icons::ARROW_CLOCKWISE,
                                                    "Rejoin",
                                                ))
                                                .on_hover_text("Join this host again")
                                                .clicked()
                                        {
                                            self.rejoin(model, &n.id);
                                        }
                                    });
                                });
                            }
                        });
                });
        });
    }

    fn revoke_dialog(&mut self, ctx: &egui::Context, model: &Model) {
        let Some((id, name)) = self.confirm_revoke.clone() else {
            return;
        };
        let act = revoke_dialog(ctx, &name);
        if act == Act::Go {
            let phases = self.revoking.clone();
            phases.lock().unwrap().insert(id.clone(), Phase::Revoking);
            let ctx = ctx.clone();
            model.act(move |m| async move {
                let done = async {
                    let changed = m.hub.revoke(&id, "revoked from Fleet").await?;
                    let o = kls_core::hosts::Origin::fleet("nodes");
                    kls_core::hosts::record_revoke(m.core(), &id, changed, o).await
                }
                .await;
                {
                    let mut g = phases.lock().unwrap();
                    match &done {
                        // The row shows Revoked a moment, then leaves Active.
                        Ok(()) => {
                            g.insert(id.clone(), Phase::Revoked(kls_store::now_ms()));
                        }
                        // It goes back as it was; the error is the toast.
                        Err(_) => {
                            g.remove(&id);
                        }
                    }
                }
                ctx.request_repaint();
                done?;
                Ok(Some(Notice::Info(format!("{name} revoked"))))
            });
        }
        if matches!(act, Act::Go | Act::Close) {
            self.confirm_revoke = None;
        }
    }

    fn rename_dialog(&mut self, ctx: &egui::Context, model: &Model, snap: &Snapshot) {
        let Some((id, mut name)) = self.rename.take() else {
            return;
        };
        let now = snap.nodes.iter().find(|n| n.id == id);
        match rename_dialog(ctx, now.map_or("", |n| n.name.as_str()), &mut name) {
            Act::Go => {
                let n = name.trim().to_string();
                model.act(move |m| async move {
                    let o = kls_core::hosts::Origin::fleet("nodes");
                    kls_core::hosts::rename_node(m.core(), &id, &n, o).await?;
                    Ok(None)
                });
            }
            Act::Close => {}
            _ => self.rename = Some((id, name)),
        }
    }
}

impl Fleet {
    /// Cross-host dispatch: the node policy switch and the requests one
    /// node made for another that wait for the owner. Every field shown is
    /// a node's (untrusted) text.
    fn cross_ui(&mut self, ui: &mut egui::Ui, model: &Model, snap: &Snapshot) {
        use kls_core::belai::fleet::{Action, Rule};
        let loader = self.cross.get_or_insert_with(|| {
            crate::loader::Loader::new(
                model,
                &[
                    "fleet.",
                    "node.status",
                    "attention.",
                    "schedule.",
                    "library.",
                    "belai.plan_limit",
                ],
                |core| async move {
                    let recent = core.store().node_requests("", 20).await?;
                    Ok(CrossHost {
                        status: core.node_statuses().await?,
                        plan: core.plan_limits_all().await?,
                        attention: core.store().attention("open", 50).await?,
                        schedules: core.store().host_schedules(None).await?,
                        library: core.store().library_items("").await?,
                        auto_sync: core.library_auto_sync().await?,
                        scans: {
                            let mut v = Vec::new();
                            for n in core.store().nodes().await? {
                                let s = core.store().latest_scan(&n.id).await?;
                                if !s.is_empty() {
                                    v.push((n.id, s));
                                }
                            }
                            v
                        },
                        policy: core.fleet_policy().await?,
                        waiting: recent
                            .iter()
                            .filter(|r| r.state == "awaiting_approval")
                            .cloned()
                            .collect(),
                        recent,
                    })
                },
            )
        });
        let Some(Ok(c)) = loader.get() else { return };
        let p = palette(ui.ctx());
        let name = |id: &str| {
            snap.nodes
                .iter()
                .find(|n| n.id == id)
                .map(|n| n.name.clone())
                .unwrap_or_else(|| id.chars().take(8).collect())
        };
        kit::card(ui)
            .inner_margin(egui::Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(kit::caps(
                    &icons::label(icons::TREE_STRUCTURE, "Cross-host"),
                    p.muted,
                ));
                ui.add_space(6.0);
                let mut pol = c.policy.clone();
                let mut changed = false;
                let auto = pol.rules.iter().any(|r| r.action == Action::Auto);
                let mut want_auto = auto;
                field::row(ui, 200.0, 4, |ui, i| {
                    let (label, help, on) = match i {
                        0 => ("Requests", "", &mut pol.enabled),
                        1 => ("Share directories", "", &mut pol.share_dirs),
                        2 => ("Prompts", "", &mut pol.prompts),
                        _ => (
                            "Auto-approve people",
                            "Agent requests always wait",
                            &mut want_auto,
                        ),
                    };
                    changed |= Field::new(label).help(help).switch(ui, on).changed();
                });
                if want_auto != auto {
                    pol.rules = if want_auto {
                        vec![Rule {
                            action: Action::Auto,
                            ..Default::default()
                        }]
                    } else {
                        Vec::new()
                    };
                }
                if changed {
                    model.act(move |m| async move {
                        m.core().set_fleet_policy(&pol).await?;
                        Ok(None)
                    });
                }
                for a in &c.attention {
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        kit::chip(
                            ui,
                            &icons::label(icons::BELL, &a.reason.replace('_', " ")),
                            p.gold_text,
                        );
                        ui.label(
                            RichText::new(format!(
                                "{} · {} {}",
                                name(&a.node_id),
                                a.kind.replace('_', " "),
                                a.subject
                            ))
                            .strong(),
                        );
                        let (node, id) = (a.node_id.clone(), a.id.clone());
                        if primary_button(ui, &icons::label(icons::CHECK, "Approve")).clicked() {
                            let (node, id) = (node.clone(), id.clone());
                            model.act(move |m| async move {
                                m.core().attention_decide(&node, &id, true).await?;
                                Ok(None)
                            });
                        }
                        if kit::ghost_button(ui, &icons::label(icons::X, "Decline")).clicked() {
                            model.act(move |m| async move {
                                m.core().attention_decide(&node, &id, false).await?;
                                Ok(None)
                            });
                        }
                    });
                }
                for r in &c.waiting {
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        kit::chip(
                            ui,
                            &icons::label(icons::CLOCK, &r.initiated_by),
                            if r.initiated_by == "agent" {
                                p.gold_text
                            } else {
                                p.muted
                            },
                        );
                        let what = format!(
                            "{} → {} · {} {}",
                            name(&r.origin_node),
                            name(&r.target_node),
                            r.kind,
                            r.cwd
                        );
                        ui.label(RichText::new(what).strong());
                        let id = r.id.clone();
                        if primary_button(ui, &icons::label(icons::CHECK, "Approve")).clicked() {
                            let id = id.clone();
                            model.act(move |m| async move {
                                let t = m.core().fleet_decide(&id, true).await?;
                                Ok(Some(if t.state == "refused" {
                                    Notice::Error(t.reason)
                                } else {
                                    Notice::Info("Queued".into())
                                }))
                            });
                        }
                        if kit::ghost_button(ui, &icons::label(icons::X, "Decline")).clicked() {
                            model.act(move |m| async move {
                                m.core().fleet_decide(&id, false).await?;
                                Ok(None)
                            });
                        }
                    });
                }
                self.plan_ui(ui, snap, &c);
                self.workers_ui(ui, model, snap, &c);
                self.schedules_ui(ui, model, snap, &c);
                self.library_ui(ui, model, snap, &c);
                let refused = c.recent.iter().filter(|r| r.state == "refused").count();
                if refused > 0 {
                    ui.label(
                        RichText::new(icons::label(icons::PROHIBIT, &format!("{refused} refused")))
                            .color(p.muted)
                            .size(12.0),
                    )
                    .on_hover_text(
                        c.recent
                            .iter()
                            .filter(|r| r.state == "refused")
                            .map(|r| format!("{}: {}", name(&r.origin_node), r.reason))
                            .collect::<Vec<_>>()
                            .join("\n"),
                    );
                }
            });
        ui.add_space(12.0);
    }
}
/// One line per plan window: provider and window, a used meter, the reset
/// time and where the number came from (row 48). Shared by the Fleet view
/// and the Host screen.
pub(crate) fn plan_limits_ui(ui: &mut egui::Ui, limits: &[kls_core::belai::plan::PlanLimit]) {
    let p = palette(ui.ctx());
    let now = kls_store::now_ms();
    for l in limits {
        let (label, tone) = plan_row(l, kls_core::belai::plan::DEFAULT_SKIP_AT);
        let color = match tone {
            2 => p.red,
            1 => p.amber,
            _ => p.green,
        };
        ui.horizontal(|ui| {
            ui.label(kit::mono(&label, 12.0, p.text));
            if l.reset_at > 0 {
                ui.label(
                    RichText::new(icons::label(icons::TIMER, &fmt::when(l.reset_at)))
                        .color(p.muted)
                        .size(12.0),
                );
            }
            kit::tag(ui, &l.source);
        })
        .response
        .on_hover_text(format!(
            "{}seen {}",
            if l.session_id.is_empty() {
                "host status · ".to_string()
            } else {
                format!("session {} · ", l.session_id)
            },
            fmt::ago(now, l.at)
        ));
        kit::meter(ui, l.used_fraction as f32, color);
    }
}

/// The text of a plan window and its tone: 0 room, 1 past 70%, 2 at the
/// routing threshold (routing skips the node).
pub(crate) fn plan_row(l: &kls_core::belai::plan::PlanLimit, skip_at: f64) -> (String, u8) {
    let pct = (l.used_fraction * 100.0).round();
    let tone = if l.used_fraction >= skip_at {
        2
    } else if l.used_fraction >= 0.7 {
        1
    } else {
        0
    };
    (format!("{} {} {pct:.0}%", l.provider, l.window), tone)
}

impl Fleet {
    /// Provider plan windows per node (row 48).
    fn plan_ui(&mut self, ui: &mut egui::Ui, snap: &Snapshot, c: &CrossHost) {
        if c.plan.is_empty() {
            return;
        }
        let p = palette(ui.ctx());
        ui.add_space(8.0);
        ui.label(kit::caps(
            &icons::label(icons::GAUGE, "Plan limits"),
            p.muted,
        ));
        for (node_id, limits) in &c.plan {
            let name = snap
                .nodes
                .iter()
                .find(|n| &n.id == node_id)
                .map(|n| n.name.as_str())
                .unwrap_or(node_id.as_str());
            ui.label(RichText::new(icons::label(icons::HARD_DRIVES, name)).strong());
            plan_limits_ui(ui, limits);
        }
    }
}

impl Fleet {
    /// Live workers and crew runs per node, with the lifecycle controls the
    /// node takes (Capabilities.dispatch_kinds).
    fn workers_ui(&mut self, ui: &mut egui::Ui, model: &Model, snap: &Snapshot, c: &CrossHost) {
        let p = palette(ui.ctx());
        for (node_id, _at, st) in &c.status {
            if st.workers.is_empty() && st.crew_runs.is_empty() {
                continue;
            }
            let Some(n) = snap.nodes.iter().find(|n| &n.id == node_id) else {
                continue;
            };
            let caps = &n.host.capabilities;
            ui.add_space(8.0);
            ui.label(kit::caps(
                &icons::label(
                    icons::ROBOT,
                    &format!("{} · {} sessions", n.name, st.running_sessions),
                ),
                p.muted,
            ));
            // Through core: kill switch, A2A blackout for crews, audit with
            // the `fleet/workers` origin.
            let send = |c: kls_core::vault::workforce::Control| {
                let node = node_id.clone();
                model.act(move |m| async move {
                    kls_core::vault::workforce::worker_control(
                        m.core(),
                        &node,
                        c,
                        kls_core::hosts::Origin::fleet("workers"),
                    )
                    .await?;
                    Ok(Some(Notice::Info("Sent".into())))
                });
            };
            use kls_core::vault::workforce::Control;
            for w in &st.workers {
                ui.horizontal(|ui| {
                    kit::chip(ui, &w.state, kit::status_color(&p, &w.state));
                    ui.label(RichText::new(&w.profile).strong())
                        .on_hover_text(&w.id);
                    ui.label(kit::mono(&w.cwd, 12.0, p.muted));
                    if w.cost_micro_usd > 0 {
                        ui.label(kit::mono(
                            &format!("${:.2}", w.cost_micro_usd as f64 / 1e6),
                            12.0,
                            p.muted,
                        ));
                    }
                    let paused = w.state == "paused";
                    let kind = if paused { "resume" } else { "pause" };
                    if caps.takes_dispatch(kind)
                        && kit::ghost_button(
                            ui,
                            &icons::label(
                                if paused { icons::PLAY } else { icons::PAUSE },
                                if paused { "Resume" } else { "Pause" },
                            ),
                        )
                        .clicked()
                    {
                        let worker = w.id.clone();
                        send(if paused {
                            Control::Resume { worker }
                        } else {
                            Control::Pause { worker }
                        });
                    }
                    if !w.session_id.is_empty()
                        && caps.takes_dispatch("stop")
                        && kit::danger_button(ui, &icons::label(icons::STOP, "Stop")).clicked()
                    {
                        send(Control::Stop {
                            session: w.session_id.clone(),
                        });
                    }
                });
            }
            for r in &st.crew_runs {
                ui.horizontal(|ui| {
                    kit::chip(ui, &r.state, kit::status_color(&p, &r.state));
                    ui.label(RichText::new(icons::label(icons::USERS_THREE, &r.crew)).strong())
                        .on_hover_text(&r.id);
                    ui.label(kit::mono(&r.scope_dirs.join(", "), 12.0, p.muted));
                    if caps.takes_dispatch("crew_control")
                        && r.state != "stopped"
                        && kit::danger_button(ui, &icons::label(icons::STOP, "Stop run")).clicked()
                    {
                        send(Control::CrewStop {
                            run: r.id.clone(),
                            crew: r.crew.clone(),
                        });
                    }
                });
            }
        }
    }
}

impl Fleet {
    /// Host schedules (WP-G): each node's scheduled workers, editable here;
    /// the host checks and fires them.
    fn schedules_ui(&mut self, ui: &mut egui::Ui, model: &Model, snap: &Snapshot, c: &CrossHost) {
        let p = palette(ui.ctx());
        ui.add_space(8.0);
        let rc: Vec<&kls_store::Node> = snap
            .nodes
            .iter()
            .filter(|n| n.revoked_at.is_none() && n.host.capabilities.remote_control)
            .collect();
        ui.horizontal(|ui| {
            ui.label(kit::caps(
                &icons::label(icons::CALENDAR, "Schedules"),
                p.muted,
            ));
            if !rc.is_empty()
                && kit::ghost_button(ui, &icons::label(icons::PLUS, "New schedule")).clicked()
            {
                let only = if let [n] = rc[..] { n.id.as_str() } else { "" };
                self.new_schedule = Some(ScheduleForm::new(only));
            }
        });
        let save = |s: HostSchedule, said: Option<&'static str>| {
            model.act(move |m| async move {
                let origin = kls_core::hosts::Origin::fleet("schedules");
                kls_core::hosts::save_schedule(m.core(), s, origin).await?;
                Ok(said.map(|t| Notice::Info(t.into())))
            });
        };
        let name = |id: &str| {
            snap.nodes
                .iter()
                .find(|n| n.id == id)
                .map(|n| n.name.clone())
                .unwrap_or_else(|| id.chars().take(8).collect())
        };
        for s in &c.schedules {
            ui.horizontal(|ui| {
                let mut on = s.enabled;
                if Field::bare("Enabled")
                    .salt((&s.node_id, &s.id))
                    .width(36.0)
                    .switch(ui, &mut on)
                    .changed()
                {
                    let mut e = s.clone();
                    e.enabled = on;
                    save(e, None);
                }
                ui.label(RichText::new(&s.profile).strong());
                ui.label(kit::mono(
                    &format!("{} · {} · {}", s.cron, name(&s.node_id), s.cwd),
                    12.0,
                    p.muted,
                ));
                if !s.last_status.is_empty() {
                    kit::chip(ui, &s.last_status, kit::status_color(&p, &s.last_status));
                }
                if kit::ghost_button(ui, icons::TRASH)
                    .on_hover_text("Delete")
                    .clicked()
                {
                    let mut e = s.clone();
                    e.deleted = true;
                    save(e, None);
                }
            });
        }
        if let Some(f) = &mut self.new_schedule {
            let act = f.show(ui.ctx(), &rc);
            if act == Act::Go {
                save(f.schedule(), Some("Schedule saved"));
            }
            if matches!(act, Act::Go | Act::Close) {
                self.new_schedule = None;
            }
        }
    }
}

impl Fleet {
    /// Library distribution (WP-E): put a library item on a node. A hook or
    /// an MCP server runs code on the host, so it needs a second click.
    fn library_ui(&mut self, ui: &mut egui::Ui, model: &Model, snap: &Snapshot, c: &CrossHost) {
        let p = palette(ui.ctx());
        let rc: Vec<&kls_store::Node> = snap
            .nodes
            .iter()
            .filter(|n| {
                n.revoked_at.is_none() && n.host.capabilities.takes_dispatch("library_install")
            })
            .collect();
        if rc.is_empty() || c.library.is_empty() {
            return;
        }
        ui.add_space(8.0);
        ui.label(kit::caps(&icons::label(icons::BOOKS, "Library"), p.muted));
        ui.add_space(6.0);
        let mut on = c.auto_sync;
        if Field::new("Auto sync")
            .help("Backs up and installs items by itself, never hooks or MCP servers.")
            .width(420.0)
            .switch(ui, &mut on)
            .changed()
        {
            model.act(move |m| async move {
                m.core()
                    .set_library_auto_sync(on, "owner", "fleet/library")
                    .await?;
                Ok(None)
            });
        }
        ui.add_space(6.0);
        let (node, item) = &mut self.lib_install;
        let nodes: Vec<(String, String)> =
            rc.iter().map(|n| (n.id.clone(), n.name.clone())).collect();
        let chosen_id = node.clone();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().interact_size.y = field::HEIGHT;
            let items: Vec<(String, String)> = c
                .library
                .iter()
                .map(|i| (i.id.clone(), format!("{} {}", i.kind, i.name)))
                .collect();
            let moved = Field::bare("Choose a node")
                .width(200.0)
                .select(ui, node, &nodes)
                .changed()
                | Field::bare("Choose an item")
                    .width(260.0)
                    .select(ui, item, &items)
                    .changed();
            if moved {
                // The first click was for another item or node.
                self.lib_confirm = false;
            }
            let chosen = rc.iter().find(|n| &n.id == node).copied();
            let it = c.library.iter().find(|i| &i.id == item);
            if let Some(n) = chosen {
                let held = n.host.capabilities.inventory.len();
                kit::chip(ui, &icons::label(icons::BOOKS, &held.to_string()), p.muted)
                    .on_hover_text("Items on the node");
            }
            if let Some(n) = chosen
                && n.host.capabilities.takes_dispatch("library_scan")
                && kit::ghost_button(ui, &icons::label(icons::MAGNIFYING_GLASS, "Scan"))
                    .on_hover_text("List what this host's harnesses hold")
                    .clicked()
            {
                let node = n.id.clone();
                model.act(move |m| async move {
                    kls_core::hosts::library_dispatch(
                        m.core(),
                        &node,
                        "library_scan",
                        Vec::new(),
                        false,
                        kls_core::hosts::Origin::fleet("library"),
                    )
                    .await?;
                    Ok(Some(Notice::Info("Scan sent".into())))
                });
            }
            let risky = it.is_some_and(|i| matches!(i.kind.as_str(), "hook" | "mcp"));
            let ready = chosen.is_some() && it.is_some();
            let label = if risky && !self.lib_confirm {
                icons::label(icons::WARNING, "Install (runs code)")
            } else {
                icons::label(icons::DOWNLOAD_SIMPLE, "Install")
            };
            if dialog::plain_button(ui, &label, ready).clicked() {
                if risky && !self.lib_confirm {
                    self.lib_confirm = true;
                    return;
                }
                self.lib_confirm = false;
                let it = it.cloned().unwrap();
                if it.kind == "hook" {
                    // A hook's bundle files get their own window.
                    self.lib_files = Some(crate::screens::library::FilesConfirm::open(
                        model,
                        node,
                        nodes.clone(),
                        it,
                    ));
                } else {
                    // The second click above is the MCP confirmation.
                    crate::screens::library::send_install(
                        model,
                        node,
                        &it,
                        false,
                        kls_core::hosts::Origin::fleet("library"),
                    );
                }
            }
        });
        let step = self.lib_files.as_mut().map(|f| f.show(ui.ctx()));
        match step {
            Some(crate::screens::library::FilesStep::Cancel) => self.lib_files = None,
            Some(crate::screens::library::FilesStep::Send { confirm }) => {
                if let Some(fc) = self.lib_files.take() {
                    fc.send(model, confirm, kls_core::hosts::Origin::fleet("library"));
                }
            }
            _ => {}
        }
        // The chosen node's latest scan: import an item into the library.
        if let Some((_, items)) = c.scans.iter().find(|(n, _)| *n == chosen_id) {
            for it in items.iter().filter(|i| i.verdict != "invalid") {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{} {}", it.kind, it.name)).strong());
                    ui.label(kit::mono(
                        &format!("{} · {}", it.harness, it.path),
                        12.0,
                        p.muted,
                    ));
                    if kit::ghost_button(ui, &icons::label(icons::DOWNLOAD_SIMPLE, "Import"))
                        .clicked()
                    {
                        let (scan, idx, node) =
                            (it.dispatch_id.clone(), it.idx, it.node_id.clone());
                        model.act(move |m| async move {
                            kls_core::hosts::library_import(
                                m.core(),
                                &node,
                                &scan,
                                idx,
                                kls_core::hosts::Origin::fleet("library"),
                            )
                            .await?;
                            Ok(Some(Notice::Info("Import sent".into())))
                        });
                    }
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_rows_show_provider_window_and_tone() {
        let l = |f: f64| kls_core::belai::plan::PlanLimit {
            provider: "anthropic".into(),
            window: "5h".into(),
            used_fraction: f,
            ..Default::default()
        };
        assert_eq!(plan_row(&l(0.42), 0.9), ("anthropic 5h 42%".to_string(), 0));
        assert_eq!(plan_row(&l(0.75), 0.9).1, 1);
        assert_eq!(plan_row(&l(0.95), 0.9).1, 2, "routing skips the node");
    }

    fn node(id: &str, agents: &[&str], routes: &[&str], dirs: &[&str]) -> kls_store::Node {
        let strings = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
        let mut host = kls_store::HostInfo {
            agents: strings(agents),
            trusted_dirs: strings(dirs),
            ..Default::default()
        };
        host.capabilities.agent_routes = routes
            .iter()
            .map(|r| kls_store::AgentRoute {
                name: r.to_string(),
                ..Default::default()
            })
            .collect();
        kls_store::Node {
            id: id.into(),
            kind: "node".into(),
            name: id.into(),
            host,
            cert_serial: String::new(),
            created_at: 0,
            last_seen_at: None,
            revoked_at: None,
            revoked_reason: None,
            node_seq: 0,
            server_acked: 0,
        }
    }

    #[test]
    fn a_new_schedule_saves_what_the_inline_form_did() {
        let n = node("n1", &["belai:scout"], &["belai:fixer"], &["/w"]);
        let mut f = ScheduleForm::new("n1");
        assert_eq!(f.say(None), ("Choose a node".into(), false));
        assert_eq!(f.say(Some(&n)), ("Choose an agent".into(), false));
        f.agent = "belai:scout".into();
        assert_eq!(f.say(Some(&n)), ("Choose a directory".into(), false));
        f.dir = "/w".into();
        assert_eq!(f.say(Some(&n)), ("belai:scout, daily".into(), true));
        let s = f.schedule();
        assert_eq!(
            (s.node_id.as_str(), s.profile.as_str(), s.cwd.as_str()),
            ("n1", "belai:scout", "/w")
        );
        assert_eq!(
            (s.cron.as_str(), s.enabled, s.deleted),
            ("@daily", true, false)
        );
        assert!(s.id.is_empty() && s.crew.is_empty() && s.tz.is_empty());
        // A worker profile is offered through its route only.
        f.agent = "belai:fixer".into();
        assert!(f.say(Some(&n)).1);
        f.agent = "nobody".into();
        assert!(!f.say(Some(&n)).1);
    }

    #[test]
    fn a_typed_schedule_is_checked_like_the_host_does() {
        let n = node("n1", &[], &[], &["/w"]);
        let mut f = ScheduleForm::new("n1");
        // A node that lists no agents takes any name.
        (f.agent, f.dir, f.runs) = ("mine".into(), "/w".into(), String::new());
        assert_eq!(f.say(Some(&n)), ("Enter a schedule".into(), false));
        f.cron = "0 3 * *".into();
        assert!(!f.say(Some(&n)).1);
        f.cron = " 0 3 * * 1-5 ".into();
        assert_eq!(f.say(Some(&n)), ("mine, 0 3 * * 1-5".into(), true));
        assert_eq!(f.schedule().cron, "0 3 * * 1-5");
        for (v, _) in RUNS.iter().filter(|(v, _)| !v.is_empty()) {
            assert!(cron_shape(v), "{v}");
        }
    }

    #[test]
    fn another_node_drops_what_it_does_not_have() {
        let mut f = ScheduleForm::new("n1");
        (f.agent, f.dir) = ("a".into(), "/w".into());
        f.fit(&node("n2", &["a"], &[], &["/x"]).host);
        assert_eq!((f.agent.as_str(), f.dir.as_str()), ("a", ""));
        f.fit(&node("n3", &["b"], &[], &[]).host);
        assert_eq!(f.agent, "");
    }

    #[test]
    fn a_token_keeps_the_sliders_range_and_default() {
        assert_eq!(ttl_ms("15"), Some(kls_node::token::DEFAULT_TTL_MS));
        assert_eq!(ttl_ms("5"), Some(300_000));
        assert_eq!(ttl_ms("1440"), Some(86_400_000));
        for bad in ["", "4", "1441", "x"] {
            assert_eq!(ttl_ms(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_revoked_node_rejoins_even_when_its_host_joined_again() {
        let on = |id: &str, kind: &str, host: &str, revoked: bool| {
            let mut n = node(id, &[], &[], &[]);
            n.kind = kind.into();
            n.host.hostname = host.into();
            n.revoked_at = revoked.then_some(1);
            n.last_seen_at = Some(1);
            n
        };
        let mut all = vec![
            on("a", "node", "box", true),
            on("b", "broker", "box", true),
            on("c", "node", "far", true),
            on("d", "keleustes", "box", true),
        ];
        let can = |all: &[Node]| -> Vec<String> {
            let ids = all.iter().filter(|n| can_rejoin(n, all));
            ids.map(|n| n.id.clone()).collect()
        };
        assert_eq!(can(&all), ["a", "b", "c"]);
        // The rejoin takes the host back from the node that joined since.
        all.push(on("e", "node", "box", false));
        assert_eq!(can(&all), ["a", "b", "c"], "belai on box joined again");
    }

    #[test]
    fn a_rename_needs_another_name() {
        assert!(!rename_say("box", " ").1);
        assert!(!rename_say("box", "box ").1);
        assert_eq!(rename_say("box", " gpu "), ("box becomes gpu".into(), true));
    }

    #[test]
    fn capability_tags_list_flags_then_providers() {
        let c = kls_store::Capabilities {
            gh_authenticated: true,
            terminal: false,
            remote_control: true,
            providers: vec!["anthropic".into()],
            ..Default::default()
        };
        assert_eq!(capability_tags(&c), ["rc", "gh", "anthropic"]);
    }
}
