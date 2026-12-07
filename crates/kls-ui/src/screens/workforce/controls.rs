//! Worker controls on the Workforce screen: pause, resume, stop, start,
//! back up a worker's profile, crew pause/resume all, a crew's A2A thread
//! and a log tail. Every control goes through
//! `kls_core::vault::workforce::worker_control` (kill switch, A2A blackout,
//! audit with the `fleet/workforce` origin).

use crate::kit::dialog::{Act, Dialog, Foot};
use crate::kit::field::{Field, Limit, Num, Sep, bar, help_line, in_bar, row};
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::screens::harness_a2a::CrewThread;
use crate::theme::{self, palette};
use crate::{icons, kit};
use egui::RichText;
use kls_core::belai::status::NodeStatus;
use kls_core::hosts::Origin;
use kls_core::sessions::Entry;
use kls_core::vault::workforce::{Control, worker_control};
use kls_store::Node;
use std::sync::{Arc, Mutex};

/// Lines a log tail shows.
const TAIL: i64 = 40;

pub struct LogTail {
    pub session: String,
    data: Loader<Vec<Entry>>,
}

impl LogTail {
    pub fn new(model: &Model, session: &str) -> Self {
        let sid = session.to_string();
        let data = Loader::new(model, &["session."], move |core| {
            let sid = sid.clone();
            async move {
                let next = core
                    .store()
                    .session(&sid)
                    .await?
                    .map(|s| s.next_index)
                    .unwrap_or(0);
                core.store().entries(&sid, (next - TAIL).max(0), TAIL).await
            }
        });
        Self {
            session: session.into(),
            data,
        }
    }
}

/// What the controls keep between frames.
#[derive(Default)]
pub struct ControlsState {
    pub log: Option<LogTail>,
    pub thread: Option<CrewThread>,
    start_node: String,
    start_profile: String,
    start_dir: String,
    /// The One-off worker form (#55), when open.
    adhoc: Option<AdhocForm>,
    /// The crew run whose scope editor is open, and its edits in progress:
    /// weight per directory, replicas per member, the directory to add.
    scope: Option<ScopeEdit>,
}

/// The scope and replicas editor of one crew run (#10). The node reports
/// scope paths and member replicas, not weights, so a weight starts at the
/// minimum until it is set here. Numbers are kept as typed.
#[derive(Default)]
struct ScopeEdit {
    run: String,
    weights: std::collections::BTreeMap<String, String>,
    replicas: std::collections::BTreeMap<String, String>,
    add_dir: String,
    add_weight: String,
}

/// (profile, replicas) from a crew run's `members_json`.
fn crew_members(json: &str) -> Vec<(String, u32)> {
    serde_json::from_str::<Vec<serde_json::Value>>(json)
        .unwrap_or_default()
        .iter()
        .filter_map(|m| {
            let p = m.get("profile")?.as_str()?.to_string();
            let r = m.get("replicas").and_then(|v| v.as_u64()).unwrap_or(1);
            Some((p, r.min(u64::from(u32::MAX)) as u32))
        })
        .collect()
}

fn origin() -> Origin {
    Origin::fleet("workforce")
}

fn send(model: &Model, node: &str, c: Control) {
    let node = node.to_string();
    model.act(move |m| async move {
        let ids = worker_control(m.core(), &node, c, origin()).await?;
        Ok(Some(Notice::Info(format!("Sent {}", ids.len()))))
    });
}

pub fn ui(
    ui: &mut egui::Ui,
    model: &Model,
    st: &mut ControlsState,
    status: &[(String, i64, NodeStatus)],
    nodes: &[Node],
    profiles: &[String],
) {
    let p = palette(ui.ctx());
    ui.add_space(12.0);
    start_ui(ui, model, st, nodes, profiles);
    for (node_id, _at, ns) in status {
        if ns.workers.is_empty() && ns.crew_runs.is_empty() {
            continue;
        }
        let Some(n) = nodes.iter().find(|n| &n.id == node_id) else {
            continue;
        };
        let caps = &n.host.capabilities;
        ui.add_space(10.0);
        ui.label(kit::caps(
            &icons::label(
                icons::HARD_DRIVES,
                &format!("{} · {} sessions", n.name, ns.running_sessions),
            ),
            p.muted,
        ));
        for w in &ns.workers {
            ui.horizontal(|ui| {
                kit::chip(ui, &w.state, kit::status_color(&p, &w.state));
                ui.label(RichText::new(&w.profile).strong())
                    .on_hover_text(&w.id);
                if !w.crew.is_empty() {
                    ui.label(kit::mono(
                        &icons::label(icons::USERS_THREE, &w.crew),
                        12.0,
                        p.muted,
                    ));
                }
                ui.label(kit::mono(&w.cwd, 12.0, p.muted));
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
                    send(
                        model,
                        node_id,
                        if paused {
                            Control::Resume { worker }
                        } else {
                            Control::Pause { worker }
                        },
                    );
                }
                if caps.takes_dispatch("library_backup")
                    && kit::ghost_button(ui, &icons::label(icons::ARCHIVE, "Back up"))
                        .on_hover_text("Keep the node's copy of this profile in the library")
                        .clicked()
                {
                    let (node, profile) = (node_id.clone(), w.profile.clone());
                    model.act(move |m| async move {
                        kls_core::hosts::library_dispatch(
                            m.core(),
                            &node,
                            "library_backup",
                            vec![kls_core::gateway::LibraryRef {
                                kind: "profile".into(),
                                name: profile,
                                ..Default::default()
                            }],
                            false,
                            origin(),
                        )
                        .await?;
                        Ok(Some(Notice::Info("Backup asked".into())))
                    });
                }
                if !w.session_id.is_empty() {
                    let on = st.log.as_ref().is_some_and(|l| l.session == w.session_id);
                    if kit::toggle_chip(ui, &icons::label(icons::TERMINAL, "Log"), on).clicked() {
                        st.log = (!on).then(|| LogTail::new(model, &w.session_id));
                    }
                    if caps.takes_dispatch("stop")
                        && kit::danger_button(ui, &icons::label(icons::STOP, "Stop")).clicked()
                    {
                        send(
                            model,
                            node_id,
                            Control::Stop {
                                session: w.session_id.clone(),
                            },
                        );
                    }
                }
            });
            if let Some(l) = &st.log
                && l.session == w.session_id
                && !w.session_id.is_empty()
            {
                log_ui(ui, l);
            }
        }
        for r in &ns.crew_runs {
            let members: Vec<String> = ns
                .workers
                .iter()
                .filter(|w| w.run == r.id || (w.run.is_empty() && w.crew == r.crew))
                .map(|w| w.id.clone())
                .collect();
            ui.horizontal(|ui| {
                kit::chip(ui, &r.state, kit::status_color(&p, &r.state));
                ui.label(RichText::new(icons::label(icons::USERS_THREE, &r.crew)).strong())
                    .on_hover_text(&r.id);
                ui.label(kit::mono(
                    &format!("{} workers", members.len()),
                    12.0,
                    p.muted,
                ));
                if caps.takes_dispatch("crew_control") && !members.is_empty() {
                    for (paused, icon, word) in [
                        (true, icons::PAUSE, "Pause all"),
                        (false, icons::PLAY, "Resume all"),
                    ] {
                        if kit::ghost_button(ui, &icons::label(icon, word)).clicked() {
                            send(
                                model,
                                node_id,
                                Control::Crew {
                                    run: r.id.clone(),
                                    crew: r.crew.clone(),
                                    workers: members.clone(),
                                    paused,
                                },
                            );
                        }
                    }
                }
                if caps.takes_dispatch("crew_control") {
                    let on = st.scope.as_ref().is_some_and(|s| s.run == r.id);
                    if kit::toggle_chip(ui, &icons::label(icons::SLIDERS, "Scope"), on).clicked() {
                        st.scope = (!on).then(|| ScopeEdit {
                            run: r.id.clone(),
                            replicas: crew_members(&r.members_json)
                                .into_iter()
                                .map(|(p, n)| (p, n.to_string()))
                                .collect(),
                            add_weight: "1".into(),
                            ..Default::default()
                        });
                    }
                }
                let on = st.thread.as_ref().is_some_and(|t| t.crew() == r.crew);
                if kit::toggle_chip(ui, &icons::label(icons::CHAT_CIRCLE_DOTS, "Thread"), on)
                    .clicked()
                {
                    st.thread = (!on).then(|| CrewThread::new(model, &r.crew));
                }
            });
            if let Some(se) = st.scope.as_mut()
                && se.run == r.id
            {
                kit::card(ui)
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| scope_ui(ui, model, node_id, n, r, se));
            }
            if let Some(t) = st.thread.as_mut()
                && t.crew() == r.crew
            {
                kit::card(ui)
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| t.ui(ui, model));
            }
        }
    }
}

/// A crew run's scope: weight, pause and removal per directory, adding a
/// trusted directory, and replicas per member. Each change is one
/// `crew_control` through `worker_control` (kill switch, A2A, audit).
fn scope_ui(
    ui: &mut egui::Ui,
    model: &Model,
    node_id: &str,
    n: &Node,
    r: &kls_core::belai::status::CrewRun,
    se: &mut ScopeEdit,
) {
    use kls_core::vault::workforce::{CREW_WEIGHT, CrewEdit, MAX_REPLICAS};
    let p = palette(ui.ctx());
    let edit = |e: CrewEdit| Control::CrewEdit {
        run: r.id.clone(),
        crew: r.crew.clone(),
        edit: e,
    };
    let least = CREW_WEIGHT.start().to_string();
    let weights = Num::whole((*CREW_WEIGHT.start()).into(), (*CREW_WEIGHT.end()).into());
    ui.spacing_mut().item_spacing.y = 10.0;
    ui.label(kit::caps(&icons::label(icons::FOLDER, "Scope"), p.muted));
    help_line(
        ui,
        "The node does not report weights, so each shows the lowest until you set it.",
        p.muted,
    );
    for d in &r.scope_dirs {
        bar(ui, |ui| {
            ui.label(kit::mono(d, 13.0, p.text));
            let text = se.weights.entry(d.clone()).or_insert_with(|| least.clone());
            if let Some(weight) = set_number(ui, ("weight", d), text, weights.unit("weight")) {
                let dir = d.clone();
                send(
                    model,
                    node_id,
                    edit(CrewEdit::Weight {
                        dir,
                        weight: weight as i32,
                    }),
                );
            }
            for (paused, icon, word) in [
                (true, icons::PAUSE, "Pause"),
                (false, icons::PLAY, "Resume"),
            ] {
                if kit::ghost_button(ui, &icons::label(icon, word)).clicked() {
                    let dir = d.clone();
                    send(model, node_id, edit(CrewEdit::PauseDir { dir, paused }));
                }
            }
            if r.scope_dirs.len() > 1
                && kit::danger_button(ui, &icons::label(icons::TRASH, "Remove")).clicked()
            {
                send(model, node_id, edit(CrewEdit::RemoveDir { dir: d.clone() }));
            }
        });
    }
    let offer: Vec<(&str, &str)> = n
        .host
        .trusted_dirs
        .iter()
        .filter(|d| !r.scope_dirs.contains(d))
        .map(|d| (d.as_str(), d.as_str()))
        .collect();
    if !offer.is_empty() {
        bar(ui, |ui| {
            in_bar(ui, 280.0, |ui| {
                Field::bare("Choose a directory")
                    .icon(icons::FOLDER_PLUS)
                    .select(ui, &mut se.add_dir, &offer);
            });
            in_bar(ui, 190.0, |ui| {
                Field::bare("Weight to add it with").number(
                    ui,
                    &mut se.add_weight,
                    weights.unit("weight"),
                );
            });
            let weight = weights.read(&se.add_weight).ok().flatten();
            let can = weight.is_some() && offer.iter().any(|(d, _)| *d == se.add_dir);
            if ui
                .add_enabled_ui(can, |ui| {
                    kit::ghost_button(ui, &icons::label(icons::PLUS, "Add"))
                })
                .inner
                .clicked()
            {
                send(
                    model,
                    node_id,
                    edit(CrewEdit::AddDir {
                        dir: std::mem::take(&mut se.add_dir),
                        weight: weight.unwrap_or(1.0) as i32,
                    }),
                );
            }
        });
    }
    if se.replicas.is_empty() {
        return;
    }
    ui.label(kit::caps(
        &icons::label(icons::USERS_THREE, "Copies"),
        p.muted,
    ));
    for (profile, text) in se.replicas.iter_mut() {
        bar(ui, |ui| {
            ui.label(icons::label(icons::ROBOT, profile));
            let num = Num::whole(0, MAX_REPLICAS).unit("copies");
            if let Some(n) = set_number(ui, ("copies", &*profile), text, num) {
                send(
                    model,
                    node_id,
                    edit(CrewEdit::Replicas {
                        profile: profile.clone(),
                        replicas: n as u32,
                    }),
                );
            }
        });
    }
}

/// A number with its own Set button; the number when it is pressed.
fn set_number(
    ui: &mut egui::Ui,
    salt: impl std::hash::Hash + std::fmt::Debug,
    text: &mut String,
    num: Num<'_>,
) -> Option<f64> {
    in_bar(ui, 190.0, |ui| {
        Field::bare("").salt(salt).number(ui, text, num);
    });
    let n = num.read(text).ok().flatten();
    ui.add_enabled_ui(n.is_some(), |ui| {
        kit::ghost_button(ui, &icons::label(icons::FLOPPY_DISK, "Set"))
    })
    .inner
    .clicked()
    .then_some(n)
    .flatten()
}

fn log_ui(ui: &mut egui::Ui, l: &LogTail) {
    let p = palette(ui.ctx());
    kit::card(ui)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            match l.data.get() {
                Some(Ok(rows)) if rows.is_empty() => {
                    ui.label(RichText::new(icons::label(icons::MINUS, "No lines")).color(p.muted));
                }
                Some(Ok(rows)) => {
                    egui::ScrollArea::vertical()
                        .id_salt(("log", &l.session))
                        .max_height(220.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for e in rows.iter() {
                                let line: String = e
                                    .text
                                    .lines()
                                    .next()
                                    .unwrap_or("")
                                    .chars()
                                    .take(200)
                                    .collect();
                                ui.label(kit::mono(
                                    &format!("{:>10} {line}", e.role),
                                    12.0,
                                    p.text,
                                ));
                            }
                        });
                }
                Some(Err(e)) => {
                    ui.colored_label(p.red, e);
                }
                None => {
                    ui.spinner();
                }
            }
        });
}

/// Start a worker: a profile in one of a node's trusted directories.
fn start_ui(
    ui: &mut egui::Ui,
    model: &Model,
    st: &mut ControlsState,
    nodes: &[Node],
    profiles: &[String],
) {
    let takers: Vec<&Node> = nodes
        .iter()
        .filter(|n| n.revoked_at.is_none() && n.host.capabilities.takes_dispatch("worker"))
        .collect();
    if takers.is_empty() {
        return;
    }
    let names: Vec<(&str, &str)> = takers
        .iter()
        .map(|n| (n.id.as_str(), n.name.as_str()))
        .collect();
    let agents: Vec<(&str, &str)> = profiles.iter().map(|a| (a.as_str(), a.as_str())).collect();
    let dirs = dirs_of(&takers, &st.start_node);
    row(ui, 200.0, 3, |ui, i| match i {
        0 => {
            Field::new("Node")
                .icon(icons::HARD_DRIVES)
                .hint("Choose a node")
                .select(ui, &mut st.start_node, &names);
        }
        1 => {
            Field::new("Agent")
                .icon(icons::ROBOT)
                .hint("Choose an agent")
                .select(ui, &mut st.start_profile, &agents);
        }
        _ => dir_ui(ui, &mut st.start_dir, &dirs),
    });
    ui.add_space(10.0);
    ui.horizontal_wrapped(|ui| {
        let can = !st.start_node.is_empty()
            && !st.start_profile.is_empty()
            && dirs.contains(&st.start_dir);
        if ui
            .add_enabled_ui(can, |ui| {
                theme::primary_button(ui, &icons::label(icons::PLAY, "Start"))
            })
            .inner
            .clicked()
        {
            send(
                model,
                &st.start_node,
                Control::Start {
                    profile: st.start_profile.clone(),
                    cwd: st.start_dir.clone(),
                },
            );
        }
        if takers.iter().any(|n| takes_adhoc(n))
            && kit::ghost_button(ui, &icons::label(icons::SPARKLE, "One-off worker")).clicked()
        {
            st.adhoc = Some(AdhocForm::new(&takers, &st.start_node, &st.start_dir));
        }
    });
    if let Some(f) = st.adhoc.as_mut()
        && adhoc_ui(ui.ctx(), model, f, &takers)
    {
        st.adhoc = None;
    }
}

fn takes_adhoc(n: &Node) -> bool {
    n.host.capabilities.takes_feature("adhoc")
}

fn dirs_of(nodes: &[&Node], id: &str) -> Vec<String> {
    nodes
        .iter()
        .find(|n| n.id == id)
        .map(|n| n.host.trusted_dirs.clone())
        .unwrap_or_default()
}

fn dir_ui(ui: &mut egui::Ui, dir: &mut String, dirs: &[String]) {
    let opts: Vec<(&str, &str)> = dirs.iter().map(|d| (d.as_str(), d.as_str())).collect();
    Field::new("Directory")
        .icon(icons::FOLDER)
        .hint("Choose a directory")
        .help("Trusted directories on this node")
        .select(ui, dir, &opts);
}

/// The claim choice that opens a box for another list's name.
const OTHER: &str = "other:";

/// A one-off worker: a prompt in place of a stored profile (#55).
#[derive(Default)]
struct AdhocForm {
    prompt: String,
    node: String,
    cwd: String,
    /// A list, blank for none, or [`OTHER`].
    claim: String,
    other: String,
    labels: Vec<String>,
    to: String,
    tools: Vec<String>,
    publish: String,
    read_only: bool,
    busy: bool,
    error: String,
    sent: Arc<Mutex<Option<Result<String, String>>>>,
}

impl AdhocForm {
    /// Starts from the node and directory picked on the screen, when they
    /// take a one-off worker.
    fn new(nodes: &[&Node], node: &str, cwd: &str) -> Self {
        let able = || nodes.iter().filter(|n| takes_adhoc(n));
        let node = able()
            .find(|n| n.id == node)
            .or_else(|| able().next())
            .map(|n| n.id.clone())
            .unwrap_or_default();
        let mut f = Self {
            node,
            cwd: cwd.into(),
            ..Default::default()
        };
        f.fit_dir(&dirs_of(nodes, &f.node));
        f
    }

    /// Keeps the directory only if the node trusts it.
    fn fit_dir(&mut self, dirs: &[String]) {
        if !dirs.contains(&self.cwd) {
            self.cwd = match dirs {
                [only] => only.clone(),
                _ => String::new(),
            };
        }
    }

    fn list(&self) -> &str {
        match self.claim.as_str() {
            OTHER => self.other.trim(),
            l => l,
        }
    }

    fn spec(&self) -> kls_core::gateway::AdhocWorker {
        let list = self.list();
        let claims = !list.is_empty();
        kls_core::gateway::AdhocWorker {
            prompt: self.prompt.trim().into(),
            tools: self.tools.clone(),
            claim_lists: claims.then(|| list.to_string()).into_iter().collect(),
            claim_labels: if claims {
                self.labels.clone()
            } else {
                Vec::new()
            },
            to: if claims {
                self.to.trim().into()
            } else {
                String::new()
            },
            publish: self.publish.clone(),
            read_only: self.read_only,
        }
    }

    /// The footer: what is missing, or what starting does.
    fn say(&self, node: &str) -> (String, bool) {
        let missing = if self.prompt.trim().is_empty() {
            "Write a prompt to start"
        } else if self.node.is_empty() {
            "Choose a node to start"
        } else if self.cwd.is_empty() {
            "Choose a directory to start"
        } else if self.claim == OTHER && self.list().is_empty() {
            "Name the list it claims from"
        } else {
            let more = if self.read_only { ", read-only" } else { "" };
            return (format!("Runs on {node}{more}"), true);
        };
        (missing.into(), false)
    }

    /// The whole dispatch: node, start and fields.
    fn request(
        &self,
    ) -> (
        String,
        kls_core::DispatchSpec,
        kls_core::sessions::start::StartFields,
    ) {
        (
            self.node.clone(),
            kls_core::DispatchSpec {
                kind: "worker".into(),
                cwd: self.cwd.clone(),
                ..Default::default()
            },
            kls_core::sessions::start::StartFields {
                adhoc: Some(self.spec()),
                ..Default::default()
            },
        )
    }
}

/// The one-off worker dialog. True when it is done.
fn adhoc_ui(ctx: &egui::Context, model: &Model, f: &mut AdhocForm, nodes: &[&Node]) -> bool {
    let sent = f.sent.lock().unwrap().take();
    match sent {
        Some(Ok(id)) => {
            model.notify(Notice::Info(format!("Sent one-off worker {id}")));
            return true;
        }
        // Kept open, so the prompt is not lost.
        Some(Err(e)) => {
            f.busy = false;
            f.error = e;
        }
        None => {}
    }
    let able: Vec<(&str, &str)> = nodes
        .iter()
        .filter(|n| takes_adhoc(n))
        .map(|n| (n.id.as_str(), n.name.as_str()))
        .collect();
    let act = Dialog::new("one_off_worker", icons::SPARKLE, "Start a one-off worker")
        .width(640.0)
        .locked(f.busy)
        .show(ctx, |d| {
            let opened = d.opened;
            d.body(|ui| adhoc_fields(ui, f, nodes, &able, opened));
            let name = able.iter().find(|(id, _)| *id == f.node);
            let (say, ready) = f.say(name.map_or("", |(_, n)| n));
            let mut error = f.error.clone();
            if ready
                && error.is_empty()
                && let Err(why) = kls_core::sessions::start::check_adhoc(&f.spec())
            {
                error = super::spec::sentence(&why);
            }
            // A refusal from the last try does not stop the next one.
            let ready = ready && (error.is_empty() || !f.error.is_empty());
            d.foot(
                Foot::new("Start worker")
                    .icon(icons::PLAY)
                    .say(say)
                    .error(error)
                    .ready(ready)
                    .busy(f.busy),
            )
        });
    if act == Act::Go {
        f.busy = true;
        f.error.clear();
        let ((node, spec, fields), slot) = (f.request(), f.sent.clone());
        model.act(move |m| async move {
            let r = kls_core::sessions::start::dispatch(
                m.core(),
                &node,
                spec,
                &fields,
                &Origin {
                    actor: "owner".into(),
                    surface: "fleet/workforce".into(),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| format!("{e:#}"));
            *slot.lock().unwrap() = Some(r);
            m.egui_ctx().request_repaint();
            Ok(None)
        });
    }
    act == Act::Close
}

fn adhoc_fields(
    ui: &mut egui::Ui,
    f: &mut AdhocForm,
    nodes: &[&Node],
    able: &[(&str, &str)],
    opened: bool,
) {
    let before = (f.spec(), f.node.clone(), f.cwd.clone());
    Field::new("Prompt")
        .hint("What should this worker do?")
        .limit(Limit::Bytes(kls_core::sessions::start::MAX_ADHOC_PROMPT))
        .focus(opened)
        .area(ui, &mut f.prompt, 4);
    row(ui, 240.0, 2, |ui, i| {
        if i == 0 {
            if Field::new("Node")
                .icon(icons::HARD_DRIVES)
                .select(ui, &mut f.node, able)
                .changed()
            {
                f.fit_dir(&dirs_of(nodes, &f.node));
            }
        } else {
            dir_ui(ui, &mut f.cwd, &dirs_of(nodes, &f.node));
        }
    });
    Field::new("Claims cards from").segments(
        ui,
        &mut f.claim,
        &[
            ("", "None"),
            ("backlog", "Backlog"),
            ("in_progress", "In progress"),
            ("review", "Review"),
            ("done", "Done"),
            (OTHER, "Other"),
        ],
    );
    if f.claim == OTHER {
        Field::new("List name").text(ui, &mut f.other);
    }
    if !f.claim.is_empty() {
        row(ui, 240.0, 2, |ui, i| {
            if i == 0 {
                Field::new("With labels")
                    .optional()
                    .tags(ui, &mut f.labels, Sep::Comma);
            } else {
                Field::new("Then moves them to")
                    .hint("Default")
                    .help("Default: review, or done for a worker that only decides.")
                    .suggest(ui, &mut f.to, &kls_engine::catalogue::CLAIM_LISTS);
            }
        });
    }
    Field::new("Tools")
        .hint("All tools")
        .help("Leave empty for every tool.")
        .tags(ui, &mut f.tools, Sep::Comma);
    Field::new("Publish").segments(
        ui,
        &mut f.publish,
        &[
            ("", "The agent publishes"),
            ("draft_pr", "Draft PR"),
            ("none", "Nothing"),
        ],
    );
    Field::new("Change nothing")
        .help("Read-only: the worker can look, not edit.")
        .switch(ui, &mut f.read_only);
    if before != (f.spec(), f.node.clone(), f.cwd.clone()) {
        f.error.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> AdhocForm {
        AdhocForm {
            prompt: "  Tidy the docs \n".into(),
            node: "n1".into(),
            cwd: "/src/app".into(),
            ..Default::default()
        }
    }

    fn node(id: &str, adhoc: bool, dirs: &[&str]) -> Node {
        let mut host = kls_store::HostInfo {
            trusted_dirs: dirs.iter().map(|d| d.to_string()).collect(),
            ..Default::default()
        };
        if adhoc {
            host.capabilities.dispatch_features.push("adhoc".into());
        }
        Node {
            id: id.into(),
            name: id.to_uppercase(),
            host,
            cert_serial: String::new(),
            created_at: 0,
            last_seen_at: None,
            revoked_at: None,
            revoked_reason: None,
            node_seq: 0,
            server_acked: 0,
            kind: "node".into(),
        }
    }

    #[test]
    fn a_plain_one_off_sends_only_the_prompt() {
        let (node, spec, fields) = form().request();
        assert_eq!(node, "n1");
        assert_eq!(
            (spec.kind.as_str(), spec.cwd.as_str()),
            ("worker", "/src/app")
        );
        assert_eq!(
            fields.adhoc.unwrap(),
            kls_core::gateway::AdhocWorker {
                prompt: "Tidy the docs".into(),
                ..Default::default()
            }
        );
    }

    #[test]
    fn claims_are_sent_as_a_list_and_labels() {
        let mut f = form();
        f.claim = "backlog".into();
        f.labels = vec!["docs".into(), "good first".into()];
        f.to = " review ".into();
        f.tools = vec!["Read".into()];
        f.publish = "draft_pr".into();
        f.read_only = true;
        let s = f.spec();
        assert_eq!(s.claim_lists, ["backlog"]);
        assert_eq!(s.claim_labels, ["docs", "good first"]);
        assert_eq!((s.to.as_str(), s.publish.as_str()), ("review", "draft_pr"));
        assert!(s.read_only && kls_core::sessions::start::check_adhoc(&s).is_ok());

        f.claim = OTHER.into();
        assert_eq!(f.say("N1"), ("Name the list it claims from".into(), false));
        f.other = " spikes ".into();
        assert_eq!(f.spec().claim_lists, ["spikes"]);

        // Fields that are out of sight are not sent.
        f.claim.clear();
        let s = f.spec();
        assert!(s.claim_lists.is_empty() && s.claim_labels.is_empty() && s.to.is_empty());
    }

    #[test]
    fn it_opens_on_a_node_that_takes_one() {
        let (a, b, c) = (
            node("a", false, &["/x"]),
            node("b", true, &["/y"]),
            node("c", true, &["/x", "/z"]),
        );
        let all = [&a, &b, &c];
        let f = AdhocForm::new(&all, "a", "/x");
        assert_eq!((f.node.as_str(), f.cwd.as_str()), ("b", "/y"));
        let f = AdhocForm::new(&all, "c", "/z");
        assert_eq!((f.node.as_str(), f.cwd.as_str()), ("c", "/z"));
        let f = AdhocForm::new(&all, "c", "/gone");
        assert_eq!(f.cwd, "", "two to choose from: the person chooses");
    }

    #[test]
    fn the_footer_says_what_is_missing() {
        assert_eq!(AdhocForm::default().say("").0, "Write a prompt to start");
        let mut f = form();
        f.read_only = true;
        assert_eq!(f.say("N1"), ("Runs on N1, read-only".into(), true));
        f.cwd.clear();
        assert!(!f.say("N1").1);
    }
}
