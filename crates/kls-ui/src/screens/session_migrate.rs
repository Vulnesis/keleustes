//! Migrating a session: continue it in another harness on the same host. The
//! host converts a copy; the original is only read. The dialog says what is
//! not carried over and who receives the conversation.

use crate::icons;
use crate::kit::dialog::{Act, Dialog, Foot};
use crate::kit::field::{Field, help_line};
use crate::theme::palette;
use kls_core::native::{
    AdoptAction, AdoptRequest, BELAI, MODE_HISTORY, MODE_SUMMARY, migrate_refusal, migrate_targets,
    refusal,
};
use kls_store::Node;
use kls_store::native::NativeSession;

/// A migration being set up.
#[derive(Clone, Debug, PartialEq)]
pub struct Pick {
    pub node_id: String,
    pub key: String,
    harness: String,
    mode: String,
    ended: bool,
}

impl Pick {
    pub fn new(r: &NativeSession) -> Self {
        Self {
            node_id: r.node_id.clone(),
            key: r.key.clone(),
            harness: String::new(),
            mode: MODE_HISTORY.into(),
            ended: false,
        }
    }

    fn request(&self) -> AdoptRequest {
        AdoptRequest {
            node_id: self.node_id.clone(),
            key: self.key.clone(),
            action: AdoptAction::Migrate.as_str().into(),
            target_harness: self.harness.clone(),
            mode: self.mode.clone(),
            actor: "owner".into(),
            confirm_uncertain: self.ended,
            ..Default::default()
        }
    }

    /// Draws the dialog. `Some(Some(_))`: asked for, `Some(None)`: closed.
    pub fn ui(
        &mut self,
        ctx: &egui::Context,
        title: &str,
        row: &NativeSession,
        node: &Node,
    ) -> Option<Option<AdoptRequest>> {
        let targets = migrate_targets(row, node);
        let act =
            Dialog::new("session_migrate", icons::GIT_FORK, "Migrate session").show(ctx, |d| {
                d.body(|ui| {
                    Field::new("Session").read_only(ui, &format!("{title} · {}", row.harness));
                    Field::new("Continue in")
                        .fallback("Pick a harness")
                        .help(format!("On {}, in {}", node.name, row.cwd))
                        .select(ui, &mut self.harness, &targets);
                    Field::new("Carry over").segments(
                        ui,
                        &mut self.mode,
                        &[(MODE_HISTORY, "Full history"), (MODE_SUMMARY, "Summary")],
                    );
                    let p = palette(ui.ctx());
                    help_line(ui, carried(&self.mode), p.muted);
                    help_line(ui, &receives(&self.mode, &self.harness), p.muted);
                    if row.live == "uncertain" {
                        Field::new("It may still be running: I know it has ended")
                            .check(ui, &mut self.ended);
                    }
                });
                let why = refusal(row, AdoptAction::Migrate, self.ended, node, None)
                    .or_else(|| migrate_refusal(row, node, &self.harness, &self.mode));
                let say = why
                    .clone()
                    .unwrap_or_else(|| "Starts a new session. The original stays as it is.".into());
                d.foot(
                    Foot::new("Migrate")
                        .say(super::settings::sentence(&say))
                        .ready(why.is_none()),
                )
            });
        match act {
            Act::Go => Some(Some(self.request())),
            Act::Close => Some(None),
            _ => None,
        }
    }
}

fn carried(mode: &str) -> &'static str {
    if mode == MODE_SUMMARY {
        "A new session starts from a written summary of this one. The messages themselves are not carried over."
    } else {
        "Your messages and the replies are carried over, with tool calls as text. Images, hidden reasoning and subagent conversations are not, and long tool output is cut short."
    }
}

fn receives(mode: &str, harness: &str) -> String {
    let target = if harness.is_empty() {
        "the new harness"
    } else {
        harness
    };
    if mode == MODE_SUMMARY && harness != BELAI {
        format!(
            "The model belai uses on the host reads the conversation to write the summary, and the model provider of {target} receives the summary."
        )
    } else if mode == MODE_SUMMARY {
        "The model belai uses on the host reads the conversation to write the summary.".into()
    } else {
        format!("The model provider of {target} receives the conversation.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pick_asks_for_the_history_unless_told_otherwise() {
        let r = NativeSession {
            node_id: "n1".into(),
            key: "k".into(),
            ..Default::default()
        };
        let mut p = Pick::new(&r);
        p.harness = "codex".into();
        let q = p.request();
        assert_eq!(
            (q.action.as_str(), q.mode.as_str(), q.confirm_uncertain),
            ("migrate", MODE_HISTORY, false)
        );
        assert_eq!(q.target_harness, "codex");
    }

    #[test]
    fn the_dialog_names_who_receives_the_conversation() {
        assert!(receives(MODE_HISTORY, "codex").contains("provider of codex"));
        assert!(receives(MODE_SUMMARY, "codex").contains("belai uses on the host"));
        assert!(receives(MODE_SUMMARY, "codex").contains("provider of codex"));
        assert!(carried(MODE_HISTORY).contains("Images"));
    }
}
