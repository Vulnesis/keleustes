//! A2A in session detail: the messages to and from one session, the peer
//! directory, and a composer that sends as the owner (`keleustes:owner`).
//! The kill switch and the blackout refuse a send like any agent's; message
//! text is other models' output and is shown as plain text.
//!
//! "Announce to all" sends to every live session; each must ack. An
//! announce shows its recipients (agent, node, harness, status, age), and a
//! `plan` ack's text expands as a cleaned monospace block
//! ([`kls_core::harness::clean_block`]). Thread rows carry announce and ack
//! badges. The crew panel shows the same table for its members' announces.

use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::theme::{Palette, palette};
use crate::{icons, kit};
use egui::RichText;
use kls_core::harness::announce::{PLAN_TEXT_MAX, status};
use kls_core::harness::{A2aPeer, OWNER_AGENT, clean_block, clean_line};
use kls_store::board::{A2aMessage, A2aRecipient};

/// Announces a panel shows, newest first.
const ANNOUNCES_SHOWN: i64 = 10;

/// One announce and where its recipients stand.
#[derive(Clone, Default)]
pub struct Announce {
    pub parent: A2aMessage,
    pub recipients: Vec<A2aRecipient>,
}

#[derive(Clone, Default)]
struct Data {
    messages: Vec<A2aMessage>,
    peers: Vec<A2aPeer>,
    announces: Vec<Announce>,
    /// Acks to the announces shown (their plan text).
    acks: Vec<A2aMessage>,
}

/// The newest announces for which `keep` holds, with their recipients.
async fn load_announces(
    core: &kls_core::Core,
    keep: impl Fn(&Announce) -> bool,
) -> anyhow::Result<Vec<Announce>> {
    let mut out = Vec::new();
    for parent in core.store().recent_announces(50).await? {
        let a = Announce {
            recipients: core.a2a_ack_status(&parent.id).await?,
            parent,
        };
        if keep(&a) {
            out.push(a);
        }
        if out.len() as i64 >= ANNOUNCES_SHOWN {
            break;
        }
    }
    Ok(out)
}

/// The acks to `announces` among `all`.
pub fn acks_of(all: &[A2aMessage], announces: &[Announce]) -> Vec<A2aMessage> {
    all.iter()
        .filter(|m| m.kind == "ack" && announces.iter().any(|a| a.parent.id == m.broadcast_id))
        .cloned()
        .collect()
}

/// A recipient status's chip colour.
pub fn status_tint(p: &Palette, s: &str) -> egui::Color32 {
    match s {
        status::NOOP => p.green,
        status::PLAN => p.violet,
        status::PENDING => p.gold_text,
        status::EXPIRED => p.red,
        _ => p.muted,
    }
}

/// The badge a thread row carries: "announce", or an ack's decision.
pub fn badge(m: &A2aMessage) -> Option<String> {
    match m.kind.as_str() {
        "announce" => Some("announce".into()),
        "ack" if m.decision.is_empty() => Some("ack".into()),
        "ack" => Some(format!("ack · {}", clean_line(&m.decision, 16))),
        _ => None,
    }
}

/// One announce's recipient table, each plan ack expandable beneath it.
fn announce_table(
    ui: &mut egui::Ui,
    p: &Palette,
    a: &Announce,
    acks: &[A2aMessage],
    name: &dyn Fn(&str) -> String,
) {
    let now = kls_store::now_ms();
    let counts = |s: &str| a.recipients.iter().filter(|r| r.status == s).count();
    let head = format!(
        "{} · {} recipients · {} acked · {} pending",
        name(&a.parent.from),
        a.recipients.len(),
        counts(status::NOOP) + counts(status::PLAN),
        counts(status::PENDING),
    );
    egui::CollapsingHeader::new(RichText::new(head).small().color(p.violet))
        .id_salt(("a2a_announce", &a.parent.id))
        .default_open(counts(status::PENDING) > 0)
        .show(ui, |ui| {
            ui.label(RichText::new(clean_line(&a.parent.text, 300)).color(p.text));
            if a.recipients.is_empty() {
                ui.label(
                    RichText::new("No live sessions to tell")
                        .small()
                        .color(p.muted),
                );
                return;
            }
            egui::Grid::new(("a2a_recipients", &a.parent.id))
                .num_columns(5)
                .spacing([12.0, 4.0])
                .show(ui, |ui| {
                    for h in ["Agent", "Node", "Harness", "Status", "Age"] {
                        kit::th(ui, h);
                    }
                    ui.end_row();
                    for r in &a.recipients {
                        ui.label(RichText::new(name(&r.agent_id)).small().color(p.text));
                        ui.label(
                            RichText::new(clean_line(&r.node_name, 40))
                                .small()
                                .color(p.muted),
                        );
                        ui.label(
                            RichText::new(clean_line(&r.harness, 40))
                                .small()
                                .color(p.muted),
                        );
                        kit::chip(ui, &r.status, status_tint(p, &r.status));
                        ui.label(
                            RichText::new(crate::fmt::ago(now, r.at))
                                .small()
                                .color(p.muted),
                        );
                        ui.end_row();
                    }
                });
            for r in a.recipients.iter().filter(|r| r.status == status::PLAN) {
                let Some(k) = acks.iter().find(|k| k.id == r.ack_id) else {
                    continue;
                };
                egui::CollapsingHeader::new(
                    RichText::new(format!("Plan · {}", name(&r.agent_id)))
                        .small()
                        .color(p.violet),
                )
                .id_salt(("a2a_plan", &k.id))
                .show(ui, |ui| {
                    ui.label(kit::mono(
                        &clean_block(&k.text, PLAN_TEXT_MAX),
                        12.0,
                        p.text,
                    ));
                });
            }
        });
}

/// The A2A tab of one session.
pub struct A2aPanel {
    agent_id: String,
    data: Loader<Data>,
    draft: String,
}

/// Messages from or to `agent` (or a broadcast), oldest first. An announce
/// shows once: its parent row to the sender, its addressed copy to each
/// recipient.
pub fn messages_for(all: Vec<A2aMessage>, agent: &str) -> Vec<A2aMessage> {
    let node = agent.split(':').next().unwrap_or_default();
    all.into_iter()
        .filter(|m| {
            if m.is_announce_parent() {
                return m.from == agent;
            }
            if m.is_announce_delivery() {
                return m.to == agent;
            }
            m.from == agent
                || m.to == agent
                || m.to.is_empty()
                || (m.to == format!("{node}:*"))
                || m.to == node
        })
        .collect()
}

impl A2aPanel {
    /// `agent_id` is `<nodeId>:<sessionId>`.
    pub fn new(model: &Model, agent_id: &str) -> Self {
        let id = agent_id.to_string();
        let data = Loader::new(model, &["a2a.", "session."], move |core| {
            let id = id.clone();
            async move {
                let all = core.store().a2a_after(0, 2000).await?;
                // Announces this session sent or was sent, and the owner's.
                let announces = load_announces(&core, |a| {
                    a.parent.from == id
                        || a.parent.from == OWNER_AGENT
                        || a.recipients.iter().any(|r| r.agent_id == id)
                })
                .await?;
                Ok(Data {
                    acks: acks_of(&all, &announces),
                    messages: messages_for(all, &id),
                    peers: core.a2a_peers("", 200).await?,
                    announces,
                })
            }
        });
        Self {
            agent_id: agent_id.into(),
            data,
            draft: String::new(),
        }
    }

    pub fn agent_id(&self) -> &str {
        &self.agent_id
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        let p = palette(ui.ctx());
        let data = match self.data.get() {
            Some(Ok(d)) => d,
            Some(Err(e)) => {
                ui.colored_label(p.red, e);
                return;
            }
            None => {
                ui.spinner();
                return;
            }
        };
        let name = |id: &str| -> String {
            if id == OWNER_AGENT {
                return "you".into();
            }
            data.peers
                .iter()
                .find(|x| x.agent_id == id)
                .map(|x| format!("{} · {}", x.node_name, x.title))
                .unwrap_or_else(|| id.chars().take(24).collect())
        };
        if !data.announces.is_empty() {
            ui.label(kit::caps("Announces", p.muted));
            egui::ScrollArea::vertical()
                .id_salt(("a2a_announces", &self.agent_id))
                .max_height(220.0)
                .show(ui, |ui| {
                    for a in &data.announces {
                        announce_table(ui, &p, a, &data.acks, &name);
                    }
                });
            ui.separator();
        }
        egui::ScrollArea::vertical()
            .max_height(ui.available_height() - 64.0)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                if data.messages.is_empty() {
                    kit::empty(ui, icons::BROADCAST, "No A2A messages");
                }
                for m in &data.messages {
                    let out = m.from == self.agent_id;
                    let who = if out {
                        format!(
                            "→ {}",
                            if m.to.is_empty() {
                                "all".into()
                            } else {
                                name(&m.to)
                            }
                        )
                    } else {
                        format!("← {}", name(&m.from))
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(who).small().color(p.violet));
                        if let Some(b) = badge(m) {
                            kit::chip(ui, &b, status_tint(&p, &m.decision));
                        }
                        ui.label(
                            RichText::new(crate::fmt::ago(kls_store::now_ms(), m.at))
                                .small()
                                .color(p.muted),
                        );
                    });
                    message_body(ui, &p, m);
                    ui.add_space(4.0);
                }
            });
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.draft)
                    .hint_text("Message")
                    .desired_width(ui.available_width() - 210.0),
            );
            announce_button(ui, model, &mut self.draft);
            let can =
                !self.draft.trim().is_empty() && self.draft.len() <= kls_core::board::A2A_TEXT_MAX;
            if ui
                .add_enabled(
                    can,
                    egui::Button::new(icons::label(icons::PAPER_PLANE_TILT, "Send")),
                )
                .clicked()
            {
                let (to, text) = (self.agent_id.clone(), std::mem::take(&mut self.draft));
                model.act(move |m| async move {
                    let s = m.core().send_owner_a2a(&to, &text, "").await?;
                    Ok(Some(if s.delivered {
                        Notice::Info("A2A sent".into())
                    } else {
                        Notice::Error(format!("A2A refused: {}", s.refused))
                    }))
                });
            }
        });
    }
}

/// A thread row's text: plain, or for a plan ack a cleaned monospace
/// block that expands.
fn message_body(ui: &mut egui::Ui, p: &Palette, m: &A2aMessage) {
    if m.kind == "ack" && m.decision == status::PLAN {
        egui::CollapsingHeader::new(RichText::new("Plan").small().color(p.violet))
            .id_salt(("a2a_msg_plan", &m.id))
            .show(ui, |ui| {
                ui.label(kit::mono(
                    &clean_block(&m.text, PLAN_TEXT_MAX),
                    12.0,
                    p.text,
                ));
            });
    } else {
        ui.label(RichText::new(&m.text).color(p.text));
    }
}

/// "Announce to all": sends `draft` as the owner to every live session
/// (each must ack). The kill switch, the blackout and the rate limit refuse
/// it, audited, like any agent's.
fn announce_button(ui: &mut egui::Ui, model: &Model, draft: &mut String) {
    let can = !draft.trim().is_empty() && draft.len() <= kls_core::board::A2A_TEXT_MAX;
    if ui
        .add_enabled(
            can,
            egui::Button::new(icons::label(icons::BROADCAST, "Announce to all")),
        )
        .on_hover_text("Every live session gets it and must ack: no action, or its plan")
        .clicked()
    {
        let text = std::mem::take(draft);
        model.act(move |m| async move {
            let s = m.core().send_owner_a2a("", &text, "").await?;
            Ok(Some(if s.delivered {
                let unreachable = s
                    .recipients
                    .iter()
                    .filter(|r| r.status == status::UNREACHABLE)
                    .count();
                Notice::Info(format!(
                    "Announced to {} ({unreachable} unreachable)",
                    s.recipients.len()
                ))
            } else {
                Notice::Error(format!("Announce refused: {}", s.refused))
            }))
        });
    }
}

/// The agent ids (`<nodeId>:<sessionId>`) of a crew's live workers.
pub fn crew_agents(
    statuses: &[(String, i64, kls_core::belai::status::NodeStatus)],
    crew: &str,
) -> Vec<String> {
    let mut out: Vec<String> = statuses
        .iter()
        .flat_map(|(node, _, st)| {
            st.workers
                .iter()
                .filter(|w| w.crew == crew && !w.session_id.is_empty())
                .map(move |w| format!("{node}:{}", w.session_id))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Messages between a crew's members (or from the owner to one), oldest
/// first. An announce's addressed copies are left out: it shows once, as
/// its member sender's row and in the announce table.
pub fn crew_messages(all: Vec<A2aMessage>, agents: &[String]) -> Vec<A2aMessage> {
    all.into_iter()
        .filter(|m| !m.is_announce_delivery())
        .filter(|m| agents.contains(&m.from) || agents.contains(&m.to))
        .collect()
}

#[derive(Clone, Default)]
struct CrewData {
    agents: Vec<String>,
    messages: Vec<A2aMessage>,
    /// Announces a member sent or was sent.
    announces: Vec<Announce>,
    acks: Vec<A2aMessage>,
    /// The A2A blackout: no messages are read or sent.
    blackout: bool,
}

/// One crew's A2A thread: its members' messages and a composer that sends
/// to every member as the owner. Under the A2A blackout nothing is read or
/// sent (core refuses a send, audited, like any agent's).
pub struct CrewThread {
    crew: String,
    data: Loader<CrewData>,
    draft: String,
}

impl CrewThread {
    pub fn new(model: &Model, crew: &str) -> Self {
        let name = crew.to_string();
        let data = Loader::new(model, &["a2a.", "node.status", "factory."], move |core| {
            let name = name.clone();
            async move {
                if core.factory_control().await?.a2a_blackout {
                    return Ok(CrewData {
                        blackout: true,
                        ..Default::default()
                    });
                }
                let agents = crew_agents(&core.node_statuses().await?, &name);
                let all = core.store().a2a_after(0, 2000).await?;
                let announces = load_announces(&core, |a| {
                    agents.contains(&a.parent.from)
                        || a.recipients.iter().any(|r| agents.contains(&r.agent_id))
                })
                .await?;
                Ok(CrewData {
                    acks: acks_of(&all, &announces),
                    messages: crew_messages(all, &agents),
                    announces,
                    agents,
                    blackout: false,
                })
            }
        });
        Self {
            crew: crew.into(),
            data,
            draft: String::new(),
        }
    }

    pub fn crew(&self) -> &str {
        &self.crew
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        let p = palette(ui.ctx());
        let data = match self.data.get() {
            Some(Ok(d)) => d,
            Some(Err(e)) => {
                ui.colored_label(p.red, e);
                return;
            }
            None => {
                ui.spinner();
                return;
            }
        };
        if data.blackout {
            ui.label(RichText::new(icons::label(icons::PROHIBIT, "A2A blackout")).color(p.amber));
            return;
        }
        ui.label(
            RichText::new(icons::label(
                icons::USERS_THREE,
                &format!("{} members live", data.agents.len()),
            ))
            .small()
            .color(p.muted),
        );
        if !data.announces.is_empty() {
            let name = |id: &str| -> String {
                if id == OWNER_AGENT {
                    "you".into()
                } else {
                    id.chars().take(24).collect()
                }
            };
            egui::ScrollArea::vertical()
                .id_salt(("crew_announces", &self.crew))
                .max_height(200.0)
                .show(ui, |ui| {
                    for a in &data.announces {
                        announce_table(ui, &p, a, &data.acks, &name);
                    }
                });
        }
        egui::ScrollArea::vertical()
            .id_salt(("crew_thread", &self.crew))
            .max_height(260.0)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                if data.messages.is_empty() {
                    kit::empty(ui, icons::BROADCAST, "No A2A messages");
                }
                for m in &data.messages {
                    ui.horizontal_wrapped(|ui| {
                        let from = if m.from == OWNER_AGENT {
                            "you"
                        } else {
                            &m.from
                        };
                        let to = if m.to.is_empty() { "all" } else { &m.to };
                        ui.label(
                            RichText::new(format!("{from} → {to}"))
                                .small()
                                .color(p.violet),
                        );
                        if let Some(b) = badge(m) {
                            kit::chip(ui, &b, status_tint(&p, &m.decision));
                        }
                        ui.label(
                            RichText::new(crate::fmt::ago(kls_store::now_ms(), m.at))
                                .small()
                                .color(p.muted),
                        );
                    });
                    message_body(ui, &p, m);
                    ui.add_space(4.0);
                }
            });
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.draft)
                    .hint_text("Message the crew")
                    .desired_width(ui.available_width() - 210.0),
            );
            announce_button(ui, model, &mut self.draft);
            let can = !data.agents.is_empty()
                && !self.draft.trim().is_empty()
                && self.draft.len() <= kls_core::board::A2A_TEXT_MAX;
            if ui
                .add_enabled(
                    can,
                    egui::Button::new(icons::label(icons::PAPER_PLANE_TILT, "Send")),
                )
                .clicked()
            {
                let (to, text) = (data.agents.clone(), std::mem::take(&mut self.draft));
                let thread = format!("crew:{}", self.crew);
                model.act(move |m| async move {
                    let mut refused = 0;
                    for a in &to {
                        match m.core().send_owner_a2a(a, &text, &thread).await {
                            Ok(s) if s.delivered => {}
                            _ => refused += 1,
                        }
                    }
                    Ok(Some(if refused == 0 {
                        Notice::Info(format!("A2A sent to {}", to.len()))
                    } else {
                        Notice::Error(format!("A2A refused for {refused} of {}", to.len()))
                    }))
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(from: &str, to: &str) -> A2aMessage {
        A2aMessage {
            from: from.into(),
            to: to.into(),
            ..Default::default()
        }
    }

    #[test]
    fn thread_for_one_session() {
        let all = vec![
            m("n1:s1", "n2:s2"),
            m("n2:s2", "n1:s1"),
            m(OWNER_AGENT, "n1:s1"),
            m("n3:s3", "n3:s4"),
            m("n3:s3", ""),
            m("n3:s3", "n1:*"),
        ];
        assert_eq!(messages_for(all, "n1:s1").len(), 5);
    }

    fn kind(mut x: A2aMessage, kind: &str, bid: &str) -> A2aMessage {
        x.kind = kind.into();
        x.broadcast_id = bid.into();
        x
    }

    #[test]
    fn an_announce_shows_once_per_session() {
        let all = vec![
            kind(m("n1:s1", ""), "announce", ""),
            kind(m("n1:s1", "n2:s2"), "announce", "b1"),
            kind(m("n1:s1", "n3:s3"), "announce", "b1"),
            kind(m("n2:s2", "n1:s1"), "ack", "b1"),
        ];
        let sender = messages_for(all.clone(), "n1:s1");
        assert_eq!(sender.len(), 2, "the parent and the ack");
        assert!(sender[0].is_announce_parent());
        let r = messages_for(all.clone(), "n2:s2");
        assert_eq!(r.len(), 2, "its own copy and its ack");
        assert_eq!(r[0].to, "n2:s2");
        assert_eq!(messages_for(all.clone(), "n3:s3").len(), 1);
        let crew = crew_messages(all, &["n1:s1".into(), "n2:s2".into()]);
        assert_eq!(crew.len(), 2, "no addressed copies");
    }

    #[test]
    fn badges_and_acks_of() {
        let mut ack = kind(m("n2:s2", "n1:s1"), "ack", "b1");
        ack.decision = "plan".into();
        assert_eq!(badge(&ack).unwrap(), "ack · plan");
        assert_eq!(
            badge(&kind(m("a", ""), "announce", "")).unwrap(),
            "announce"
        );
        assert!(badge(&m("a", "b")).is_none());
        let a = Announce {
            parent: A2aMessage {
                id: "b1".into(),
                ..Default::default()
            },
            recipients: vec![],
        };
        let other = kind(m("n2:s2", "n1:s1"), "ack", "b9");
        assert_eq!(acks_of(&[ack.clone(), other], &[a]), vec![ack]);
    }

    #[test]
    fn crew_thread_is_its_members() {
        use kls_core::belai::status::{NodeStatus, Worker};
        let w = |crew: &str, s: &str| Worker {
            crew: crew.into(),
            session_id: s.into(),
            ..Default::default()
        };
        let st = vec![(
            "n1".to_string(),
            0,
            NodeStatus {
                workers: vec![w("fixers", "s1"), w("fixers", "s2"), w("other", "s3")],
                ..Default::default()
            },
        )];
        let agents = crew_agents(&st, "fixers");
        assert_eq!(agents, ["n1:s1", "n1:s2"]);
        let all = vec![
            m("n1:s1", "n1:s2"),
            m("n1:s3", "n9:s9"),
            m(OWNER_AGENT, "n1:s2"),
        ];
        assert_eq!(crew_messages(all, &agents).len(), 2);
    }
}
