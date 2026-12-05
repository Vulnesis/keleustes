//! The New session dialog's Agent row (belai or a detected harness on the
//! chosen node), the harness options (mode, model, keys, resume), and the
//! key-mode setting (global, per harness, per vault key).

use crate::model::{Model, Notice};
use crate::theme::palette;
use crate::{icons, kit};
use egui::RichText;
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
}

/// What the dialog shows when no node offers a harness.
pub const NO_HARNESSES: &str = "No harnesses · run belai rc here";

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
    pub fn is_harness(&self) -> bool {
        self.harness.is_some()
    }

    /// The request for the chosen harness.
    pub fn request(&self, node_id: &str, cwd: &str, prompt: &str) -> Option<HarnessRequest> {
        let harness = self.harness.clone()?;
        Some(HarnessRequest {
            node_id: node_id.into(),
            harness,
            cwd: cwd.trim().into(),
            prompt: prompt.trim().into(),
            mode: self.mode.clone(),
            model: self.model.trim().into(),
            resume: self.resume.trim().into(),
            key_id: self.key_id.clone(),
            actor: "owner".into(),
            ..Default::default()
        })
    }

    /// The Agent row. `belai_version` labels the belai entry.
    pub fn agent_ui(&mut self, ui: &mut egui::Ui, belai_version: &str, list: &[HarnessInfo]) {
        let p = palette(ui.ctx());
        let (ready, detected) = kls_core::harness::picker(list);
        let current = match &self.harness {
            None => format!("belai {belai_version}"),
            Some(id) => list
                .iter()
                .find(|h| &h.id == id)
                .map(|h| h.name.clone())
                .unwrap_or_else(|| id.clone()),
        };
        egui::ComboBox::from_id_salt("harness-agent")
            .selected_text(icons::label(icons::ROBOT, &current))
            .width(320.0)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(self.harness.is_none(), format!("belai  {belai_version}"))
                    .clicked()
                {
                    *self = Self::default();
                }
                for h in &ready {
                    let mut text = format!("{}  {}", h.name, h.version);
                    if h.logged_in {
                        text.push_str("  ✓ login");
                    }
                    if let Some(b) = a2a_badge(h) {
                        text.push_str("  ");
                        text.push_str(b);
                    }
                    if let Some(s) = startup_text(h) {
                        text.push_str("  ");
                        text.push_str(&s);
                    }
                    if ui
                        .selectable_label(self.harness.as_deref() == Some(&h.id), text)
                        .on_hover_text(caveats_text(h))
                        .clicked()
                    {
                        *self = Self {
                            harness: Some(h.id.clone()),
                            ..Default::default()
                        };
                    }
                }
                if !detected.is_empty() {
                    ui.separator();
                    ui.label(RichText::new("detected").small().color(p.muted));
                    for h in &detected {
                        ui.add_enabled(
                            false,
                            egui::Button::new(format!("{}  {}", h.name, state_note(h))),
                        )
                        .on_disabled_hover_text(h.detail.clone());
                    }
                }
                if ready.is_empty() && detected.is_empty() {
                    ui.label(RichText::new(NO_HARNESSES).small().color(p.muted));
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
        resumable: &[(String, String)],
    ) {
        let Some(h) = self
            .harness
            .as_ref()
            .and_then(|id| list.iter().find(|h| &h.id == id))
        else {
            return;
        };
        let p = palette(ui.ctx());
        if !h.modes.is_empty() {
            ui.horizontal(|ui| {
                kit::field_label(ui, &icons::label(icons::SLIDERS, "Mode"));
                for m in &h.modes {
                    let on = self.mode == *m || (self.mode.is_empty() && m == "default");
                    if kit::pill(ui, &m.replace('_', " "), on).clicked() {
                        self.mode = if m == "default" {
                            String::new()
                        } else {
                            m.clone()
                        };
                    }
                }
            });
        }
        ui.horizontal(|ui| {
            kit::field_label(ui, &icons::label(icons::BRAIN, "Model"));
            ui.add(egui::TextEdit::singleline(&mut self.model).hint_text("harness default"));
        });
        let offered = offered_keys(h, policy, keys);
        ui.horizontal(|ui| {
            kit::field_label(ui, &icons::label(icons::KEY, "Keys"));
            if kit::pill(ui, "Own login", self.key_id.is_none()).clicked() {
                self.key_id = None;
            }
            if offered.is_empty() {
                ui.label(RichText::new("no vault key allowed").small().color(p.muted));
            } else {
                let sel = self
                    .key_id
                    .as_ref()
                    .and_then(|id| offered.iter().find(|k| &k.id == id))
                    .map(|k| format!("{} · {}", k.provider, k.env))
                    .unwrap_or_else(|| "Vault key".into());
                egui::ComboBox::from_id_salt("harness-key")
                    .selected_text(sel)
                    .show_ui(ui, |ui| {
                        for k in &offered {
                            let mode = policy.resolve(&h.id, Some(&k.id));
                            let text = format!("{} · {} · {}", k.provider, k.env, mode.as_str());
                            if ui
                                .selectable_label(self.key_id.as_ref() == Some(&k.id), text)
                                .clicked()
                            {
                                self.key_id = Some(k.id.clone());
                            }
                        }
                    });
            }
        });
        if self.key_id.is_some() {
            ui.label(
                RichText::new(icons::label(
                    icons::WARNING,
                    "The harness, its tools and this user can read the key",
                ))
                .small()
                .color(p.amber),
            );
        }
        if h.resume && !resumable.is_empty() {
            ui.horizontal(|ui| {
                kit::field_label(ui, &icons::label(icons::ARROW_COUNTER_CLOCKWISE, "Resume"));
                let sel = resumable
                    .iter()
                    .find(|(id, _)| *id == self.resume)
                    .map(|(_, t)| t.clone())
                    .unwrap_or_else(|| "none".into());
                egui::ComboBox::from_id_salt("harness-resume")
                    .selected_text(sel)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(self.resume.is_empty(), "none")
                            .clicked()
                        {
                            self.resume.clear();
                        }
                        for (id, title) in resumable {
                            if ui.selectable_label(self.resume == *id, title).clicked() {
                                self.resume = id.clone();
                            }
                        }
                    });
            });
        }
        ui.label(
            RichText::new(icons::label(
                icons::SHIELD_CHECK,
                &format!("{} rules", h.name),
            ))
            .small()
            .color(p.muted),
        );
        for c in &h.caveats {
            ui.label(
                RichText::new(icons::label(icons::INFO, &c.note))
                    .small()
                    .color(p.muted),
            )
            .on_hover_text(c.code.clone());
        }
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
        .map(|n| {
            let up = online.contains(&n.id);
            let rc = n.host.capabilities.remote_control;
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
    rows.sort_by_key(|r| !r.usable);
    rows
}

/// The New session dialog's empty state: each node and why it is unusable,
/// then where the belai bootstrap stands, with the button that runs it.
pub fn no_node_ui(ui: &mut egui::Ui, model: &Model, rows: &[NodeRow]) {
    use kls_core::belai::bootstrap::{self, Phase};
    let p = palette(ui.ctx());
    ui.weak(icons::label(icons::HARD_DRIVES, "No rc nodes online"))
        .on_hover_text("Run `belai rc` on a joined host");
    for r in rows {
        ui.label(
            RichText::new(format!(
                "{}  {}",
                r.name,
                r.reason.as_deref().unwrap_or("ready")
            ))
            .small()
            .color(p.muted),
        );
    }
    let st = bootstrap::status();
    ui.separator();
    match st.phase {
        _ if st.busy() => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(&st.message);
            });
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(500));
        }
        Phase::Failed => {
            ui.colored_label(
                ui.visuals().error_fg_color,
                icons::label(icons::WARNING, &st.message),
            );
        }
        _ if !st.message.is_empty() => {
            ui.label(RichText::new(&st.message).small().color(p.muted));
        }
        _ => {}
    }
    for c in &st.manual {
        ui.label(RichText::new(c).monospace().small());
    }
    for n in &st.notes {
        ui.label(
            RichText::new(icons::label(icons::INFO, n))
                .small()
                .color(p.amber),
        );
    }
    if st.busy() {
        return;
    }
    let (icon, text) = match st.phase {
        Phase::Idle | Phase::Disabled => (icons::PLAY, "Set up belai"),
        _ if st.belai.is_empty() => (icons::DOWNLOAD_SIMPLE, "Install belai"),
        _ => (icons::PLAY, "Start belai rc"),
    };
    if ui
        .button(icons::label(icon, text))
        .on_hover_text("Install what is missing, join this machine and start belai rc; audited")
        .clicked()
    {
        model.act(|m| async move {
            bootstrap::run(m.core(), &m.hub, bootstrap::Trigger::Owner).await;
            Ok(None)
        });
    }
}

/// The key-mode setting: global, per harness, per vault key. Saving is
/// audited with who set it (`Core::set_harness_key_policy`).
#[derive(Default)]
pub struct KeyPolicyEditor {
    pub draft: Option<KeyPolicy>,
    pub new_harness: String,
}

fn mode_pills(ui: &mut egui::Ui, m: &mut KeyMode) {
    for k in [KeyMode::OwnLogin, KeyMode::Handoff, KeyMode::Always] {
        let word = match k {
            KeyMode::OwnLogin => "Own login",
            KeyMode::Handoff => "Hand-off",
            KeyMode::Always => "Always",
        };
        if kit::pill(ui, word, *m == k).clicked() {
            *m = k;
        }
    }
}

impl KeyPolicyEditor {
    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model, saved: &KeyPolicy, keys: &[SecretMeta]) {
        let p = palette(ui.ctx());
        let draft = self.draft.get_or_insert_with(|| saved.clone());
        ui.label(kit::caps("Harness keys", p.muted));
        ui.horizontal(|ui| {
            kit::field_label(ui, "All harnesses");
            mode_pills(ui, &mut draft.global);
        });
        let mut drop_h = None;
        for (id, m) in draft.harnesses.iter_mut() {
            ui.horizontal(|ui| {
                kit::field_label(ui, &icons::label(icons::ROBOT, id));
                mode_pills(ui, m);
                if kit::ghost_button(ui, icons::X).clicked() {
                    drop_h = Some(id.clone());
                }
            });
        }
        if let Some(id) = drop_h {
            draft.harnesses.remove(&id);
        }
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.new_harness).hint_text("harness id"));
            if kit::ghost_button(ui, &icons::label(icons::PLUS, "Harness")).clicked() {
                let id = self.new_harness.trim().to_string();
                if !id.is_empty() {
                    draft.harnesses.entry(id).or_insert(draft.global);
                }
                self.new_harness.clear();
            }
        });
        for k in keys {
            ui.horizontal(|ui| {
                kit::field_label(
                    ui,
                    &icons::label(icons::KEY, &format!("{} · {}", k.provider, k.env)),
                );
                let mut m = draft.keys.get(&k.id).copied();
                if kit::pill(ui, "Inherit", m.is_none()).clicked() {
                    m = None;
                }
                let mut cur = m.unwrap_or(draft.global);
                let before = cur;
                mode_pills(ui, &mut cur);
                if cur != before || m.is_some() {
                    m = Some(cur);
                }
                match m {
                    Some(v) => {
                        draft.keys.insert(k.id.clone(), v);
                    }
                    None => {
                        draft.keys.remove(&k.id);
                    }
                }
            });
        }
        if !saved.updated_by.is_empty() {
            ui.label(
                RichText::new(format!("set by {}", saved.updated_by))
                    .small()
                    .color(p.muted),
            );
        }
        let changed = *draft != *saved;
        if ui
            .add_enabled(
                changed,
                egui::Button::new(icons::label(icons::FLOPPY_DISK, "Save")),
            )
            .clicked()
        {
            let d = draft.clone();
            self.draft = None;
            model.act(move |m| async move {
                m.core().set_harness_key_policy(d, "owner").await?;
                Ok(Some(Notice::Info("harness key modes saved".into())))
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
        _ if !h.a2a => Some("⚠ no A2A"),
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

/// The caveat codes and notes, one per line, for a hover.
pub fn caveats_text(h: &HarnessInfo) -> String {
    let mut out: Vec<String> = h
        .caveats
        .iter()
        .map(|c| format!("{}: {}", c.code, c.note))
        .collect();
    if h.resume {
        out.push(format!("resume: verified by {}", h.continuity.join(", ")));
    }
    if out.is_empty() {
        out.push("no known caveats".into());
    }
    out.join("\n")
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
        assert!(caveats_text(&x).contains("posix_only: POSIX only"));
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
        assert_eq!(a2a_badge(&x), Some("⚠ no A2A"));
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
        let mut a = AgentPicker::default();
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
