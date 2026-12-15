//! The New session dialog's Agent row (belai or a detected harness on the
//! chosen node), the harness options (mode, model, keys, resume), and the
//! key-mode setting (global, per harness, per vault key).

use crate::kit::dialog::{Act, Foot, Parts, go_button};
use crate::kit::field::{self, Field, help_line, note_edit, weight};
use crate::model::{Model, Notice};
use crate::theme::palette;
use crate::{icons, kit};
use egui::{RichText, pos2, vec2};
use kls_core::belai::bootstrap::{self, Phase};
use kls_core::harness::{HarnessInfo, HarnessRequest, KeyMode, KeyPolicy};
use kls_store::Node;
use kls_store::vault::SecretMeta;

/// The Agent row's choice: belai (None) or a harness id.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentPicker {
    pub harness: Option<String>,
    pub mode: String,
    pub model: String,
    /// The vault key picked for this session (hand-off); None is own login.
    pub key_id: Option<String>,
    pub resume: String,
    /// "json" or "terminal" where Keleustes runs it itself; "" as it is set.
    pub run: String,
}

/// What the dialog shows when no node offers a harness.
pub const NO_HARNESSES: &str =
    "No other agent was found on this node. belai rc looks for them when it starts.";

const NO_NODE: &str = "A node needs to be online and running belai rc. Without belai, Claude Code, Codex, pi or another harness on this machine can run a session once it is signed in.";

fn state_note(h: &HarnessInfo) -> String {
    match h.state.as_str() {
        "gui" => "open only".into(),
        "broken" => "broken".into(),
        "configured" => "config only".into(),
        "unverified" => "unverified".into(),
        s => s.into(),
    }
}

/// Keys the dialog may offer for `h`: vault keys under a variable the
/// harness reads, whose resolved mode is not own login.
pub fn offered_keys<'a>(
    h: &HarnessInfo,
    policy: &KeyPolicy,
    keys: &'a [SecretMeta],
) -> Vec<&'a SecretMeta> {
    keys.iter()
        .filter(|k| h.grant_env.contains(&k.env))
        .filter(|k| policy.resolve(&h.id, Some(&k.id)) != KeyMode::OwnLogin)
        .collect()
}

impl AgentPicker {
    /// The request for the chosen harness.
    pub fn request(&self, node_id: &str, cwd: &str, prompt: &str) -> Option<HarnessRequest> {
        let harness = self.harness.clone()?;
        Some(HarnessRequest {
            node_id: node_id.into(),
            harness,
            cwd: cwd.trim().into(),
            prompt: prompt.trim().into(),
            mode: self.mode.clone(),
            run: self.run.clone(),
            model: self.model.trim().into(),
            resume: self.resume.trim().into(),
            key_id: self.key_id.clone(),
            actor: "owner".into(),
            ..Default::default()
        })
    }

    /// The Agent rail: belai and what the node can start, one per row, and
    /// behind "Show N unavailable" what it only found, which cannot be
    /// picked. `belai` is its version there; None: the node has none.
    pub fn rail_ui(
        &mut self,
        ui: &mut egui::Ui,
        node: &str,
        belai: Option<&str>,
        list: &[HarnessInfo],
        show_unavailable: &mut bool,
    ) {
        let p = palette(ui.ctx());
        let (ready, detected) = kls_core::harness::picker(list);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            let n = usize::from(belai.is_some()) + ready.len();
            ui.horizontal(|ui| {
                ui.label(kit::caps("Agent", p.muted));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{n} ready on {node}"))
                            .size(12.0)
                            .color(p.muted),
                    );
                });
            });
            if let Some(version) = belai {
                let on = self.harness.is_none();
                let note = format!("{version} belai sandbox");
                if tile(ui, icons::ROBOT, "belai", note.trim(), Some(on)).clicked() && !on {
                    *self = Self::default();
                    note_edit(ui.ctx());
                }
            }
            for h in &ready {
                let on = self.harness.as_deref() == Some(&h.id);
                let r = tile(
                    ui,
                    icons::TERMINAL_WINDOW,
                    &h.name,
                    &ready_note(h),
                    Some(on),
                );
                if r.clicked() && !on {
                    *self = Self {
                        harness: Some(h.id.clone()),
                        ..Default::default()
                    };
                    note_edit(ui.ctx());
                }
            }
            if n == 0 {
                help_line(ui, NO_HARNESSES, p.muted);
            }
            if detected.is_empty() {
                return;
            }
            kit::hline_full(ui, p.line);
            let word = if *show_unavailable { "Hide" } else { "Show" };
            let icon = if *show_unavailable {
                icons::CARET_DOWN
            } else {
                icons::CARET_RIGHT
            };
            let label = format!("{word} {} unavailable", detected.len());
            if kit::link(ui, &icons::label(icon, &label), p.muted).clicked() {
                *show_unavailable = !*show_unavailable;
            }
            if !*show_unavailable {
                return;
            }
            help_line(
                ui,
                &format!("Found on {node} but not startable. Fix it on the node, then scan again."),
                p.muted,
            );
            for h in &detected {
                ui.horizontal(|ui| {
                    let r = ui.label(RichText::new(&h.name).size(13.0).color(p.muted));
                    if !h.detail.is_empty() {
                        r.on_hover_text(&h.detail);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(kit::mono(&state_note(h), 11.0, p.muted));
                    });
                });
            }
        });
    }

    /// Mode, model, keys and resume for the chosen harness.
    pub fn options_ui(
        &mut self,
        ui: &mut egui::Ui,
        list: &[HarnessInfo],
        policy: &KeyPolicy,
        keys: &[SecretMeta],
        resumable: &[Resumable],
    ) {
        let Some(h) = self
            .harness
            .as_ref()
            .and_then(|id| list.iter().find(|h| &h.id == id))
        else {
            return;
        };
        let p = palette(ui.ctx());
        let mut adopts = false;
        if h.resume && !resumable.is_empty() {
            let mut all = vec![("", "None, start fresh")];
            all.extend(resumable.iter().map(|r| (r.id.as_str(), r.title.as_str())));
            let gone = resumable.iter().all(|r| r.id != self.resume);
            if gone {
                // Picked in another directory; it is not sent either.
                self.resume.clear();
            }
            let native = |id: &str| {
                let r = resumable.iter().find(|r| r.id == id);
                r.is_some_and(|r| r.native_key.is_some())
            };
            let help = if native(&self.resume) {
                "It goes on as it is: no task, mode, model or key is sent with it."
            } else {
                ""
            };
            Field::new("Resume")
                .help(help)
                .select(ui, &mut self.resume, &all);
            adopts = native(&self.resume);
        }
        if !adopts {
            if h.runs.len() > 1 {
                let runs = [
                    ("", "As in Settings"),
                    ("json", "JSON mode"),
                    ("terminal", "Terminal"),
                ];
                let help = match self.run.as_str() {
                    "json" => {
                        "Each prompt is one run of its JSON (print) mode, which its vendor may bill differently from its window."
                    }
                    "terminal" => {
                        "It runs in its own window, shown on the Screen tab. What it asks there shows as a question here."
                    }
                    _ => "Settings, Harnesses without belai decides.",
                };
                Field::new("Runs in")
                    .help(help)
                    .segments(ui, &mut self.run, &runs);
            }
            if !h.modes.is_empty() {
                Field::new("Mode").segments(ui, &mut self.mode, &modes(h));
            }
            field::row(ui, 260.0, 2, |ui, i| {
                if i == 0 {
                    Field::new("Model")
                        .mono()
                        .hint("Harness default")
                        .text(ui, &mut self.model);
                } else {
                    self.key_ui(ui, h, policy, keys);
                }
            });
        }
        kit::inset(ui, |ui| {
            let rules = format!(
                "{} runs under its own permission rules, not belai's sandbox.",
                h.name
            );
            ui.horizontal_top(|ui| {
                ui.label(
                    RichText::new(icons::SHIELD_WARNING)
                        .size(16.0)
                        .color(p.amber),
                );
                ui.add(egui::Label::new(RichText::new(rules).size(13.0)).wrap());
            });
            for l in facts(h) {
                help_line(ui, &l, p.muted);
            }
        });
    }

    fn key_ui(
        &mut self,
        ui: &mut egui::Ui,
        h: &HarnessInfo,
        policy: &KeyPolicy,
        keys: &[SecretMeta],
    ) {
        let offered = offered_keys(h, policy, keys);
        let auto = policy_key(h, policy, keys);
        let own = match auto {
            Some(k) => format!("Always · {} · {}", k.provider, k.env),
            None => "Its own login".into(),
        };
        let mut all = vec![(None, own)];
        all.extend(offered.iter().map(|k| {
            let mode = mode_word(policy.resolve(&h.id, Some(&k.id)));
            let text = format!("Vault key · {} · {} · {mode}", k.provider, k.env);
            (Some(k.id.clone()), text)
        }));
        let help = if self.key_id.is_some() || auto.is_some() {
            icons::label(
                icons::WARNING,
                "The harness, its tools and this user can read the key.",
            )
        } else if h.grant_env.is_empty() {
            String::new()
        } else if offered.is_empty() {
            "No vault key is allowed for it. Settings, Harness keys decides that.".into()
        } else {
            String::new()
        };
        Field::new("Sign in with")
            .fallback("A key that is no longer allowed")
            .help(help)
            .select(ui, &mut self.key_id, &all);
    }
}

/// A session of the chosen harness that can go on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resumable {
    pub id: String,
    pub title: String,
    /// Set for a native session: it is adopted, not resumed.
    pub native_key: Option<String>,
}

/// `s` with a capital first letter.
pub(super) fn sentence(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// The modes a harness takes; "default" is stored as "".
fn modes(h: &HarnessInfo) -> Vec<(String, String)> {
    h.modes
        .iter()
        .map(|m| {
            let v = if m == "default" { "" } else { m };
            (v.to_string(), sentence(&m.replace('_', " ")))
        })
        .collect()
}

/// The key that goes along without being picked: the policy says always.
fn policy_key<'a>(
    h: &HarnessInfo,
    policy: &KeyPolicy,
    keys: &'a [SecretMeta],
) -> Option<&'a SecretMeta> {
    if policy.resolve(&h.id, None) != KeyMode::Always {
        return None;
    }
    keys.iter()
        .filter(|k| h.grant_env.contains(&k.env))
        .find(|k| policy.resolve(&h.id, Some(&k.id)) == KeyMode::Always)
}

/// "2.1 · signed in · A2A via MCP".
fn ready_note(h: &HarnessInfo) -> String {
    let login = if h.logged_in { "signed in" } else { "" };
    [h.version.as_str(), login, a2a_badge(h).unwrap_or_default()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// What is known of a harness on this node: startup, resume, caveats.
fn facts(h: &HarnessInfo) -> Vec<String> {
    let mut out: Vec<String> = startup_text(h).into_iter().collect();
    if h.resume && !h.continuity.is_empty() {
        out.push(format!("Resume is checked by {}", h.continuity.join(", ")));
    }
    out.extend(h.caveats.iter().map(|c| format!("{} ({})", c.note, c.code)));
    out
}

/// One choice of the Agent row; `on` is None for one that cannot be taken.
fn tile(ui: &mut egui::Ui, icon: &str, name: &str, note: &str, on: Option<bool>) -> egui::Response {
    let p = palette(ui.ctx());
    let sense = match on {
        Some(_) => egui::Sense::click(),
        None => egui::Sense::hover(),
    };
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), sense);
    let sel = on == Some(true);
    let said = format!("{name}, {note}");
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, on.is_some(), sel, &said));
    let (fill, edge) = if sel {
        (p.gold_wash, p.gold_text)
    } else if on.is_some() && r.hovered() {
        (p.bg, p.gold_edge)
    } else {
        (
            p.bg,
            if on.is_some() {
                p.line_strong()
            } else {
                p.line
            },
        )
    };
    let w = if r.has_focus() { 2.0 } else { 1.0 };
    let edge = if r.has_focus() { p.gold_text } else { edge };
    let round = egui::CornerRadius::same(10);
    let inside = egui::StrokeKind::Inside;
    ui.painter().rect_filled(rect, round, p.bg);
    ui.painter()
        .rect(rect, round, fill, egui::Stroke::new(w, edge), inside);
    let color = if on.is_some() { p.text } else { p.muted };
    ui.painter().text(
        pos2(rect.left() + 22.0, rect.center().y),
        egui::Align2::CENTER_CENTER,
        icon,
        egui::FontId::proportional(20.0),
        if sel { p.gold_text } else { color },
    );
    let room = rect.width() - 52.0 - if sel { 20.0 } else { 0.0 };
    let line = |text: RichText| {
        egui::WidgetText::from(text).into_galley(
            ui,
            Some(egui::TextWrapMode::Truncate),
            room,
            egui::TextStyle::Body,
        )
    };
    let name = line(weight(name, 600.0).size(14.0).color(color));
    let note = line(RichText::new(note).size(12.5).color(p.muted));
    let x = rect.left() + 42.0;
    let top = rect.center().y - (name.size().y + note.size().y) / 2.0;
    let below = top + name.size().y;
    ui.painter().galley(pos2(x, top), name, color);
    ui.painter().galley(pos2(x, below), note, p.muted);
    if sel {
        // The tick says it without colour.
        ui.painter().text(
            pos2(rect.right() - 16.0, rect.center().y),
            egui::Align2::CENTER_CENTER,
            icons::CHECK,
            egui::FontId::proportional(14.0),
            p.gold_text,
        );
    }
    if on.is_some() {
        r.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        r
    }
}

/// A stale harness advert: older than this reads "advert 2d old".
pub const STALE_ADVERT_MS: i64 = 24 * 3_600_000;

/// One node in the New session dialog's Node list.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeRow {
    pub id: String,
    pub name: String,
    /// Online with remote control: it can take a session now.
    pub usable: bool,
    /// Why it cannot, or a warning on a usable one ("advert 2d old").
    pub reason: Option<String>,
}

/// Every node that is not revoked, usable ones first, each with why it
/// cannot take a session: offline (and since when), joined with
/// `belai connect` only (no rc), or a harness advert older than a day.
pub fn node_rows(nodes: &[Node], online: &[String], now: i64) -> Vec<NodeRow> {
    let age = |at: i64| {
        crate::fmt::ago(now, at)
            .trim_end_matches(" ago")
            .to_string()
    };
    let mut rows: Vec<NodeRow> = nodes
        .iter()
        .filter(|n| n.revoked_at.is_none())
        // Keleustes's own host is there only while it serves.
        .filter(|n| !n.host.capabilities.harness_only || online.contains(&n.id))
        .map(|n| {
            let up = online.contains(&n.id);
            let c = &n.host.capabilities;
            let rc = c.remote_control || c.harness_only;
            let at = n.host.harnesses_at;
            let reason = if !up {
                Some(match n.last_seen_at {
                    Some(t) => format!("offline · last seen {}", crate::fmt::ago(now, t)),
                    None => "offline · never seen".into(),
                })
            } else if !rc {
                Some("connect-only (no rc)".into())
            } else if at > 0 && now - at > STALE_ADVERT_MS {
                Some(format!("advert {} old", age(at)))
            } else {
                None
            };
            NodeRow {
                id: n.id.clone(),
                name: n.name.clone(),
                usable: up && rc,
                reason,
            }
        })
        .collect();
    let alone = |r: &NodeRow| {
        let n = nodes.iter().find(|n| n.id == r.id);
        n.is_some_and(|n| n.host.capabilities.harness_only)
    };
    // belai's hosts first: they do more.
    rows.sort_by_key(|r| (!r.usable, alone(r)));
    rows
}

/// The New session dialog while no node can take a session: each node and
/// why, where the belai setup stands, and the button that runs it. `Go` is
/// [`set_up`], `Also` queues the work for the first free host.
pub fn no_node_ui(d: &mut Parts<'_>, rows: &[NodeRow]) -> Act {
    no_node(d, rows, &bootstrap::status())
}

fn no_node(d: &mut Parts<'_>, rows: &[NodeRow], st: &bootstrap::BootstrapStatus) -> Act {
    d.body(|ui| {
        let p = palette(ui.ctx());
        ui.spacing_mut().item_spacing.y = 12.0;
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let title = "No node can take a session";
            ui.label(weight(title, 600.0).size(15.0).color(p.text));
            ui.label(RichText::new(NO_NODE).color(p.muted));
        });
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for r in rows {
                kit::hline_full(ui, p.line);
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(icons::HARD_DRIVES).size(16.0).color(p.muted));
                    ui.label(&r.name);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let why = r.reason.as_deref().unwrap_or("ready");
                        ui.label(RichText::new(why).size(12.5).color(p.muted));
                    });
                });
                ui.add_space(10.0);
            }
            if !rows.is_empty() {
                kit::hline_full(ui, p.line);
            }
        });
        setup_ui(ui, st);
    });
    let verb = match st.phase {
        Phase::Idle | Phase::Disabled => "Set up belai",
        _ if st.belai.is_empty() => "Install belai",
        _ => "Start belai rc",
    };
    // Not `busy`: the work can still be queued while the setup runs.
    d.foot(
        Foot::new(verb)
            .icon(icons::PLAY)
            .ready(!st.busy())
            .also("Queue it for the first free host"),
    )
}

fn setup_ui(ui: &mut egui::Ui, st: &bootstrap::BootstrapStatus) {
    let p = palette(ui.ctx());
    if st.busy() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(&st.message);
        });
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(500));
    } else if st.phase == Phase::Failed {
        let text = icons::label(icons::WARNING, &st.message);
        ui.add(egui::Label::new(RichText::new(text).color(p.red)).wrap());
    } else {
        help_line(ui, &st.message, p.muted);
    }
    if !st.manual.is_empty() {
        kit::inset(ui, |ui| {
            ui.label(kit::caps("Or run it yourself", p.muted));
            for c in &st.manual {
                let text = kit::mono(c, 12.5, p.text);
                ui.add(egui::Label::new(text).wrap().selectable(true));
            }
        });
    }
    for n in &st.notes {
        help_line(ui, &icons::label(icons::INFO, n), p.amber);
    }
    help_line(
        ui,
        "Setting up belai installs what is missing, joins this machine and starts belai rc. The run is audited. Queued work waits in Routing and starts when a host can take it.",
        p.muted,
    );
}

/// Runs the belai setup on this machine.
pub fn set_up(model: &Model) {
    model.act(|m| async move {
        bootstrap::run(m.core(), &m.hub, bootstrap::Trigger::Owner).await;
        // Said as a notice too: the dialog may be scrolled, or closed by now.
        let st = bootstrap::status();
        anyhow::ensure!(st.phase != Phase::Failed, "belai setup: {}", st.message);
        Ok(None)
    });
}

/// The key-mode setting: global, per harness, per vault key. Saving is
/// audited with who set it (`Core::set_harness_key_policy`).
#[derive(Default)]
pub struct KeyPolicyEditor {
    draft: Option<KeyPolicy>,
    /// What the draft started from.
    base: KeyPolicy,
    new_harness: String,
}

fn mode_word(m: KeyMode) -> &'static str {
    match m {
        KeyMode::OwnLogin => "Own login",
        KeyMode::Handoff => "Hand-off",
        KeyMode::Always => "Always",
    }
}

/// The same modes, whoever set them and when.
fn same(a: &KeyPolicy, b: &KeyPolicy) -> bool {
    a.global == b.global && a.harnesses == b.harnesses && a.keys == b.keys
}

const MODES: [KeyMode; 3] = [KeyMode::OwnLogin, KeyMode::Handoff, KeyMode::Always];

impl KeyPolicyEditor {
    /// A draft without edits, or one that was saved, follows what is stored.
    fn sync(&mut self, saved: &KeyPolicy) {
        let follow = |d: &KeyPolicy| same(d, &self.base) || same(d, saved);
        if self.draft.as_ref().is_none_or(follow) {
            self.base = saved.clone();
            self.draft = Some(saved.clone());
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model, saved: &KeyPolicy, keys: &[SecretMeta]) {
        let p = palette(ui.ctx());
        self.sync(saved);
        let Self {
            draft: Some(draft),
            base,
            new_harness,
        } = self
        else {
            return;
        };
        ui.spacing_mut().item_spacing.y = field::GAP;
        let modes = MODES.map(|m| (m, mode_word(m)));
        Field::new("All harnesses")
            .help("Own login hands over no key. Hand-off lets you pick one when a session starts. Always gives every session the key.")
            .segments(ui, &mut draft.global, &modes);
        let mut drop_h = None;
        for (id, m) in draft.harnesses.iter_mut() {
            field::bar(ui, |ui| {
                field::in_bar(ui, 160.0, |ui| {
                    field::level(ui, vec2(160.0, 18.0), |ui| {
                        ui.add(egui::Label::new(kit::mono(id, 13.0, p.text)).truncate())
                    });
                });
                field::in_bar(ui, 290.0, |ui| {
                    Field::bare(format!("Keys of {id}")).segments(ui, m, &modes)
                });
                if kit::ghost_button(ui, "Remove").clicked() {
                    drop_h = Some(id.clone());
                }
            });
        }
        if let Some(id) = drop_h {
            draft.harnesses.remove(&id);
        }
        let ready = !new_harness.trim().is_empty();
        let (r, add) = Field::new("Set one harness apart")
            .optional()
            .mono()
            .hint("claude-code")
            .width(460.0)
            .text_with(ui, new_harness, "Add", ready);
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if ready && (add || enter) {
            let id = std::mem::take(new_harness).trim().to_string();
            draft.harnesses.entry(id).or_insert(draft.global);
        }
        let mut own = vec![(None, "Inherit")];
        own.extend(MODES.map(|m| (Some(m), mode_word(m))));
        for k in keys {
            let label = format!("{} · {}", k.provider, k.env);
            let mut m = draft.keys.get(&k.id).copied();
            let r = Field::new(&label).salt(&k.id).segments(ui, &mut m, &own);
            if r.changed() {
                match m {
                    Some(v) => draft.keys.insert(k.id.clone(), v),
                    None => draft.keys.remove(&k.id),
                };
            }
        }
        if !saved.updated_by.is_empty() {
            help_line(ui, &format!("Set by {}", saved.updated_by), p.muted);
        }
        let save = icons::label(icons::FLOPPY_DISK, "Save key modes");
        if go_button(ui, &save, !same(draft, base)).clicked() {
            let d = draft.clone();
            model.act(move |m| async move {
                m.core().set_harness_key_policy(d, "owner").await?;
                Ok(Some(Notice::Info("Harness key modes saved".into())))
            });
        }
    }
}

/// How the harness takes part in A2A: the bridge route when the host names
/// one, a warning when it has none, nothing for an older host that only says
/// it bridges.
pub fn a2a_badge(h: &HarnessInfo) -> Option<&'static str> {
    match h.a2a_via.as_str() {
        "mcp" => Some("A2A via MCP"),
        "cli" => Some("A2A via CLI"),
        _ if !h.a2a => Some("No A2A"),
        _ => None,
    }
}

/// "~1.6 s start (p95 4.0 s, 12 runs)" from the node's measured startups.
pub fn startup_text(h: &HarnessInfo) -> Option<String> {
    if h.startup_samples <= 0 || h.startup_p50_ms <= 0 {
        return None;
    }
    let s = |ms: i64| format!("{:.1} s", ms as f64 / 1000.0);
    Some(format!(
        "~{} start (p95 {}, {} runs)",
        s(h.startup_p50_ms),
        s(h.startup_p95_ms),
        h.startup_samples
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h() -> HarnessInfo {
        HarnessInfo {
            id: "claude-code".into(),
            name: "Claude Code".into(),
            state: "launch".into(),
            grant_env: vec!["ANTHROPIC_API_KEY".into()],
            ..Default::default()
        }
    }

    /// The texts inside the window one frame paints.
    fn shown(shape: &egui::Shape, clip: egui::Rect, out: &mut String) {
        match shape {
            egui::Shape::Text(t) if clip.intersects(t.visual_bounding_rect()) => {
                out.push_str(t.galley.text());
                out.push('\n');
            }
            egui::Shape::Vec(v) => v.iter().for_each(|s| shown(s, clip, out)),
            _ => {}
        }
    }

    #[test]
    fn a_failed_setup_is_in_view() {
        let st = bootstrap::BootstrapStatus {
            phase: Phase::Failed,
            message: "brew installed belai, but it is not on PATH".into(),
            manual: vec!["brew install vulnesis/tap/belai".into()],
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let mut text = String::new();
        for _ in 0..8 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 700.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                crate::kit::dialog::Dialog::new("t", icons::PLAY, "New session")
                    .show(ui.ctx(), |d| no_node(d, &[], &st));
            });
            out.textures_delta.clear();
            text.clear();
            for s in &out.shapes {
                shown(&s.shape, s.clip_rect, &mut text);
            }
        }
        assert!(text.contains("not on PATH"), "{text}");
        assert!(text.contains("brew install vulnesis/tap/belai"), "{text}");
        assert!(text.contains("Install belai"), "{text}");
    }

    #[test]
    fn startup_and_caveats_text() {
        let mut x = h();
        assert!(startup_text(&x).is_none());
        x.startup_p50_ms = 1600;
        x.startup_p95_ms = 4000;
        x.startup_samples = 12;
        assert_eq!(
            startup_text(&x).unwrap(),
            "~1.6 s start (p95 4.0 s, 12 runs)"
        );
        x.caveats.push(kls_store::HarnessCaveat {
            code: "posix_only".into(),
            note: "POSIX only".into(),
        });
        assert!(facts(&x).contains(&"POSIX only (posix_only)".to_string()));
    }

    #[test]
    fn node_rows_list_every_node_with_why() {
        let now = 10 * 86_400_000;
        let node = |id: &str, rc: bool, seen: Option<i64>, at: i64| Node {
            id: id.into(),
            kind: "node".into(),
            name: id.into(),
            host: kls_store::HostInfo {
                capabilities: kls_store::Capabilities {
                    remote_control: rc,
                    ..Default::default()
                },
                harnesses_at: at,
                ..Default::default()
            },
            cert_serial: String::new(),
            created_at: 0,
            last_seen_at: seen,
            revoked_at: None,
            revoked_reason: None,
            node_seq: 0,
            server_acked: 0,
        };
        let mut revoked = node("gone", true, None, 0);
        revoked.revoked_at = Some(1);
        let nodes = vec![
            node("dakwara", false, Some(now - 3 * 3_600_000), 0),
            node("conn", false, Some(now), now),
            revoked,
            node("stale", true, Some(now), now - 2 * 86_400_000),
            node("ok", true, Some(now), now - 60_000),
            node("ghost", true, None, 0),
        ];
        let online: Vec<String> = ["conn", "stale", "ok", "gone"].map(String::from).to_vec();
        let rows = node_rows(&nodes, &online, now);
        let got: Vec<(&str, bool, Option<&str>)> = rows
            .iter()
            .map(|r| (r.id.as_str(), r.usable, r.reason.as_deref()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("stale", true, Some("advert 2d old")),
                ("ok", true, None),
                ("dakwara", false, Some("offline · last seen 3h ago")),
                ("conn", false, Some("connect-only (no rc)")),
                ("ghost", false, Some("offline · never seen")),
            ],
            "revoked nodes are left out; usable ones come first"
        );
    }

    #[test]
    fn a2a_badge_names_the_route() {
        let mut x = h();
        assert_eq!(a2a_badge(&x), Some("No A2A"));
        x.a2a_via = "cli".into();
        assert_eq!(
            a2a_badge(&x),
            Some("A2A via CLI"),
            "the route wins over a2a"
        );
        x.a2a_via = "mcp".into();
        assert_eq!(a2a_badge(&x), Some("A2A via MCP"));
        x.a2a_via.clear();
        x.a2a = true;
        assert_eq!(a2a_badge(&x), None);
    }

    #[test]
    fn new_session_spec_picks_harness() {
        let mut a = AgentPicker {
            run: "terminal".into(),
            ..Default::default()
        };
        assert!(a.request("n1", "/w", "hi").is_none(), "belai by default");
        a.harness = Some("claude-code".into());
        a.mode = "plan".into();
        let r = a.request("n1", " /w ", " hi ").unwrap();
        assert_eq!(
            (
                r.harness.as_str(),
                r.cwd.as_str(),
                r.prompt.as_str(),
                r.mode.as_str()
            ),
            ("claude-code", "/w", "hi", "plan")
        );
        assert!(r.key_id.is_none(), "own login by default");
        assert_eq!(r.run, "terminal");
    }

    #[test]
    fn the_key_modes_open_unchanged_and_follow_a_save() {
        let mut saved = KeyPolicy {
            global: KeyMode::Handoff,
            updated_by: "owner".into(),
            ..Default::default()
        };
        // Set apart, with the same mode as all the others.
        saved.harnesses.insert("codex".into(), KeyMode::Handoff);
        let mut e = KeyPolicyEditor::default();
        e.sync(&saved);
        assert_eq!(e.draft.as_ref(), Some(&saved), "nothing is converted");
        assert!(same(e.draft.as_ref().unwrap(), &e.base));

        e.draft.as_mut().unwrap().global = KeyMode::Always;
        e.sync(&saved);
        let d = e.draft.clone().unwrap();
        assert_eq!(d.global, KeyMode::Always, "an edit is kept");
        assert!(!same(&d, &e.base));

        // Saving stamps it; the editor then shows no change.
        let stored = KeyPolicy { updated_at: 5, ..d };
        e.sync(&stored);
        assert!(same(e.draft.as_ref().unwrap(), &e.base));
        assert_eq!(e.draft, Some(stored));
    }

    #[test]
    fn the_default_mode_is_stored_blank() {
        let mut x = h();
        x.modes = vec!["default".into(), "accept_edits".into()];
        let s = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(
            modes(&x),
            [s("", "Default"), s("accept_edits", "Accept edits")]
        );
    }

    #[test]
    fn keys_offered_only_when_the_policy_allows() {
        let keys = vec![
            SecretMeta {
                id: "k1".into(),
                provider: "anthropic".into(),
                env: "ANTHROPIC_API_KEY".into(),
                ..Default::default()
            },
            SecretMeta {
                id: "k2".into(),
                provider: "openai".into(),
                env: "OPENAI_API_KEY".into(),
                ..Default::default()
            },
        ];
        assert!(offered_keys(&h(), &KeyPolicy::default(), &keys).is_empty());
        let pol = KeyPolicy {
            global: KeyMode::Handoff,
            ..Default::default()
        };
        let got = offered_keys(&h(), &pol, &keys);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, "k1");
    }
}
