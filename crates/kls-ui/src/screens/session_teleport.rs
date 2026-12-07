//! Teleporting a session: the same harness continues it on another host. The
//! original stays unless the owner ticks its removal, which shows what would
//! be deleted and waits until the other host has continued the session.

use crate::icons;
use crate::kit::dialog::{Act, Dialog, Foot};
use crate::kit::field::{Field, help_line};
use crate::model::Model;
use crate::screens::session_delete::preview_ui;
use crate::theme::palette;
use kls_core::hosts::Origin;
use kls_core::native::{AdoptAction, AdoptRequest, refusal};
use kls_core::sessions::original;
use kls_core::sessions::purge::{self, Preview};
use kls_store::Node;
use kls_store::native::NativeSession;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The delete preview of the original.
#[derive(Clone, Debug, Default, PartialEq)]
enum Shown {
    #[default]
    No,
    Asking,
    Ready(Preview),
    Failed(String),
}

/// A teleport being set up.
pub struct Pick {
    pub node_id: String,
    pub key: String,
    target: String,
    dir: String,
    ended: bool,
    remove: bool,
    shown: Arc<Mutex<Shown>>,
}

impl Pick {
    pub fn new(r: &NativeSession) -> Self {
        Self {
            node_id: r.node_id.clone(),
            key: r.key.clone(),
            target: String::new(),
            dir: String::new(),
            ended: false,
            remove: false,
            shown: Arc::default(),
        }
    }

    fn request(&self, shown: &Shown) -> AdoptRequest {
        let remove_preview = match shown {
            Shown::Ready(p) if self.remove => p.action_id.clone(),
            _ => String::new(),
        };
        AdoptRequest {
            node_id: self.node_id.clone(),
            key: self.key.clone(),
            action: AdoptAction::Teleport.as_str().into(),
            target_node: self.target.clone(),
            target_cwd: self.dir.clone(),
            actor: "owner".into(),
            confirm_uncertain: self.ended,
            remove_preview,
            ..Default::default()
        }
    }

    fn preview(&self, model: &Model) {
        *self.shown.lock().unwrap() = Shown::Asking;
        let (node, key) = (self.node_id.clone(), self.key.clone());
        let (ended, slot) = (self.ended, self.shown.clone());
        model.act(move |m| async move {
            let got = async {
                let t = purge::target_of_native(m.core(), &node, &key).await?;
                let by = Origin::fleet("sessions");
                purge::preview(m.core(), &t, ended, by, purge::WAIT).await
            }
            .await;
            *slot.lock().unwrap() = match got {
                Ok(p) => Shown::Ready(p),
                Err(e) => Shown::Failed(format!("{e:#}")),
            };
            m.egui_ctx().request_repaint();
            Ok(None)
        });
    }

    /// Draws the dialog. `no_delete`: node id to why its sessions cannot be
    /// deleted. `Some(Some(_))`: asked for, `Some(None)`: closed.
    pub fn ui(
        &mut self,
        ctx: &egui::Context,
        model: &Model,
        title: &str,
        row: &NativeSession,
        nodes: &[Node],
        no_delete: &HashMap<String, String>,
    ) -> Option<Option<AdoptRequest>> {
        let source = nodes.iter().find(|n| n.id == self.node_id)?;
        let hosts: Vec<(String, String)> = nodes
            .iter()
            .filter(|n| n.id != source.id && n.revoked_at.is_none())
            .map(|n| (n.id.clone(), n.name.clone()))
            .collect();
        let shown = self.shown.lock().unwrap().clone();
        let act = Dialog::new("session_teleport", icons::ROCKET, "Teleport session").show(
            ctx,
            |d| {
                d.body(|ui| {
                    Field::new("Session").read_only(ui, &format!("{title} · {}", row.harness));
                    let before = self.target.clone();
                    Field::new("To")
                        .fallback("Pick a host")
                        .select(ui, &mut self.target, &hosts);
                    if self.target != before {
                        self.dir.clear();
                    }
                    let target = nodes.iter().find(|n| n.id == self.target);
                    if let Some(t) = target {
                        let dirs: Vec<(String, String)> = t
                            .host
                            .trusted_dirs
                            .iter()
                            .map(|d| (d.clone(), d.clone()))
                            .collect();
                        Field::new("Directory")
                            .fallback("Pick a trusted directory")
                            .help("Where the session continues on that host")
                            .select(ui, &mut self.dir, &dirs);
                    }
                    if row.live == "uncertain" {
                        Field::new("It may still be running: I know it has ended")
                            .check(ui, &mut self.ended);
                    }
                    let off = no_remove(row, source, target, self.ended, no_delete);
                    if off.is_some() {
                        self.remove = false;
                    }
                    let had = self.remove;
                    Field::new("Remove the original once it has resumed")
                        .help("It stays until the other host has continued the session, usually after your first message there.")
                        .disabled_if(off.is_some(), off.unwrap_or_default())
                        .check(ui, &mut self.remove);
                    if self.remove && !had {
                        self.preview(model);
                    }
                    if self.remove {
                        let p = palette(ui.ctx());
                        match &shown {
                            Shown::Ready(pre) => preview_ui(ui, pre),
                            Shown::Failed(why) => help_line(ui, why, p.red),
                            _ => help_line(ui, "Asking the host what would be deleted…", p.muted),
                        }
                    }
                });
                let why = match nodes.iter().find(|n| n.id == self.target) {
                    None => Some("Pick a host".to_string()),
                    Some(t) => refusal(
                        row,
                        AdoptAction::Teleport,
                        self.ended,
                        source,
                        Some((t, &self.dir)),
                    ),
                };
                let why = why.or_else(|| match &shown {
                    _ if !self.remove => None,
                    Shown::Ready(_) => None,
                    Shown::Failed(_) => {
                        Some("The original cannot be removed; untick it to teleport".into())
                    }
                    _ => Some("Waiting for the list of what would be deleted".into()),
                });
                let say = why.clone().unwrap_or_else(|| {
                    if self.remove {
                        "Continues there; the original is deleted once it has.".into()
                    } else {
                        "Continues there; the original stays here.".into()
                    }
                });
                d.foot(Foot::new("Teleport").say(super::settings::sentence(&say)).ready(why.is_none()))
            },
        );
        match act {
            Act::Go => Some(Some(self.request(&shown))),
            Act::Close => Some(None),
            _ => None,
        }
    }
}

/// Why the original's removal cannot be ticked.
fn no_remove(
    row: &NativeSession,
    source: &Node,
    target: Option<&Node>,
    ended: bool,
    no_delete: &HashMap<String, String>,
) -> Option<String> {
    let Some(target) = target else {
        return Some("Pick a host first".into());
    };
    if row.live == "uncertain" && !ended {
        return Some("Confirm that it has ended first".into());
    }
    original::partial(source, target).or_else(|| no_delete.get(&source.id).cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_ticked_and_shown_removal_is_asked_for() {
        let r = NativeSession {
            node_id: "n1".into(),
            key: "k".into(),
            ..Default::default()
        };
        let ready = Shown::Ready(Preview {
            action_id: "a1".into(),
            ..Default::default()
        });
        let mut p = Pick::new(&r);
        assert_eq!(p.request(&ready).remove_preview, "", "off by default");
        p.remove = true;
        assert_eq!(p.request(&ready).remove_preview, "a1");
        assert_eq!(p.request(&Shown::Asking).remove_preview, "");
    }
}
