//! Draft AGENTS.md (belai-counterparts row 54), opened from Repositories:
//! a host drafts the file, a person reads (and may edit) it here, and
//! accepting it opens a pull request through the forge plane. The draft is
//! model text from a host and is only ever shown as plain text.

use super::repos::Task;
use crate::fmt;
use crate::icons;
use crate::kit;
use crate::kit::dialog::{Act, Dialog, Foot};
use crate::kit::field::{Field, HEIGHT, Limit, help_line};
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::theme::palette;
use kls_core::belai::initdraft::{self, Draft};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Who reviews in the UI.
const BY: &str = "owner";

/// The drafts dialog for one repository.
pub struct Window {
    repo: Option<String>,
    /// "pull request", or "merge request" on GitLab.
    noun: &'static str,
    /// The host for the next draft.
    node: String,
    nodes: Loader<Vec<(String, String)>>,
    drafts: Loader<Vec<Draft>>,
    /// The draft on show; a new one takes its place when it arrives.
    shown: Arc<Mutex<String>>,
    /// Edited text by draft id. A draft nobody edited is not here.
    edits: BTreeMap<String, String>,
    drafting: Task,
    deciding: Task,
}

impl Window {
    pub fn new(model: &Model) -> Self {
        Self {
            repo: None,
            noun: "pull request",
            node: String::new(),
            nodes: Loader::new(model, &["node."], |core| async move {
                let online = match core.gateway().ok() {
                    Some(g) => g.online().await,
                    None => Vec::new(),
                };
                Ok(core
                    .store()
                    .nodes()
                    .await?
                    .into_iter()
                    .filter(|n| online.contains(&n.id) && initdraft::drafts_on(n))
                    .map(|n| (n.id, n.name))
                    .collect())
            }),
            drafts: Loader::new(model, &["init_draft."], |core| async move {
                Ok(initdraft::list(&core).await)
            }),
            shown: Arc::default(),
            edits: BTreeMap::new(),
            drafting: Task::default(),
            deciding: Task::default(),
        }
    }

    /// Opens the dialog for `repo`.
    pub fn open(&mut self, repo: &str, noun: &'static str) {
        self.repo = Some(repo.to_string());
        self.noun = noun;
        self.shown.lock().unwrap().clear();
        self.edits.clear();
        self.deciding = Task::default();
    }

    pub fn ui(&mut self, ctx: &egui::Context, model: &Model) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let nodes = self.nodes.get();
        if let Some(Ok(n)) = &nodes
            && !n.iter().any(|(id, _)| *id == self.node)
        {
            self.node = n.first().map(|(id, _)| id.clone()).unwrap_or_default();
        }
        let drafts = self.drafts.get().map(|d| {
            d.map(|d| {
                d.into_iter()
                    .filter(|d| d.repo == repo)
                    .collect::<Vec<Draft>>()
            })
        });
        let list: &[Draft] = match &drafts {
            Some(Ok(d)) => d,
            _ => &[],
        };
        let pick = self.shown.lock().unwrap().clone();
        let d = on_show(list, &pick).cloned();
        let pending = d.clone().filter(|d| d.status == "pending");
        if let (true, Some(d)) = (self.deciding.take_done(), &d) {
            self.edits.remove(&d.id);
        }
        let deciding = self.deciding.busy();

        let act = Dialog::new("agents_md", icons::FILE_TEXT, "Review AGENTS.md")
            .width(760.0)
            .locked(deciding)
            .show(ctx, |parts| {
                parts.body(|ui| {
                    let p = palette(ui.ctx());
                    ui.label(kit::mono(&repo, 13.0, p.text));
                    self.node_row(ui, model, &repo, &nodes, pending.is_some());
                    match &drafts {
                        None => {
                            ui.spinner();
                        }
                        Some(Err(e)) => {
                            ui.colored_label(p.red, e);
                        }
                        Some(Ok(l)) if l.is_empty() => {
                            kit::empty(ui, icons::FILE_TEXT, "No drafts yet")
                        }
                        Some(Ok(l)) => self.draft(ui, l, d.as_ref(), deciding),
                    }
                });
                parts.foot(self.foot(&repo, &nodes, list.is_empty(), pending.as_ref()))
            });
        match (act, pending) {
            (Act::Close, _) => self.repo = None,
            (Act::Go, None) => self.request(model, &repo),
            (Act::Go, Some(d)) => {
                let edited = edited(&self.edits, &d);
                self.deciding.run(model, move |m| async move {
                    let svc = kls_forge::service(m.core());
                    let d = kls_forge::forge::propose::accept_init_draft(
                        &svc,
                        m.core(),
                        &d.id,
                        edited.as_deref(),
                        BY,
                    )
                    .await?;
                    Ok(Some(Notice::Info(format!("Opened {}", d.pr_url))))
                });
            }
            (Act::Also, Some(d)) => self.deciding.run(model, move |m| async move {
                initdraft::decide(m.core(), &d.id, "rejected", "", None, BY).await?;
                Ok(Some(Notice::Info("Draft rejected".into())))
            }),
            _ => {}
        }
    }

    fn request(&mut self, model: &Model, repo: &str) {
        let (node, repo, shown) = (self.node.clone(), repo.to_string(), self.shown.clone());
        self.drafting.run(model, move |m| async move {
            let d = initdraft::request(m.core(), &node, "", &repo, BY).await?;
            *shown.lock().unwrap() = d.id;
            Ok(Some(Notice::Info("Draft ready".into())))
        });
    }

    /// The host for the next draft. `again` puts the button beside it;
    /// without a draft to review, drafting is the dialog's main action.
    fn node_row(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        repo: &str,
        nodes: &Option<Result<Vec<(String, String)>, String>>,
        again: bool,
    ) {
        let p = palette(ui.ctx());
        let nodes = match nodes {
            Some(Ok(n)) => n,
            Some(Err(e)) => {
                ui.colored_label(p.red, e);
                return;
            }
            None => {
                ui.spinner();
                return;
            }
        };
        if nodes.is_empty() {
            kit::inset(ui, |ui| {
                ui.label(icons::label(icons::WARNING, "No online host drafts"));
                help_line(
                    ui,
                    "Drafting needs an online Belai host that offers the init_draft job.",
                    p.muted,
                );
            });
            return;
        }
        let busy = self.drafting.busy();
        let mut go = false;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let w = ui.available_width() - if again { 140.0 } else { 0.0 };
            Field::new("Next draft on")
                .width(w)
                .disabled_if(busy, "A host is drafting now. This can take a few minutes.")
                .error(if again {
                    self.drafting.error()
                } else {
                    String::new()
                })
                .select(ui, &mut self.node, nodes);
            if again {
                ui.vertical(|ui| {
                    // Level with the box, under the label's line.
                    ui.add_space(24.0);
                    ui.spacing_mut().interact_size.y = HEIGHT;
                    ui.add_enabled_ui(!busy, |ui| {
                        go = kit::ghost_button(ui, &icons::label(icons::ROBOT, "Draft again"))
                            .clicked();
                    });
                });
            }
        });
        if go {
            self.request(model, repo);
        }
    }

    /// The draft on show: where it came from, and its text while it waits.
    fn draft(&mut self, ui: &mut egui::Ui, list: &[Draft], d: Option<&Draft>, deciding: bool) {
        let p = palette(ui.ctx());
        let Some(d) = d else { return };
        if list.len() > 1 {
            let options: Vec<(String, String)> =
                list.iter().map(|d| (d.id.clone(), title(d))).collect();
            let mut id = d.id.clone();
            if Field::new("Show")
                .disabled_if(deciding, "Saving your decision.")
                .select(ui, &mut id, &options)
                .changed()
            {
                *self.shown.lock().unwrap() = id;
                self.deciding = Task::default();
            }
        }
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.horizontal_wrapped(|ui| {
                kit::chip(
                    ui,
                    &status_word(&d.status),
                    kit::status_color(&p, &d.status),
                );
                ui.label(icons::label(
                    icons::HARD_DRIVES,
                    &format!("Drafted on {}", d.node_name),
                ));
                ui.label(kit::mono(&d.path, 12.5, p.text));
                if !d.pr_url.is_empty() {
                    let mut text = self.noun.to_string();
                    text[..1].make_ascii_uppercase();
                    ui.hyperlink_to(icons::label(icons::GIT_PULL_REQUEST, &text), &d.pr_url);
                }
            });
            ui.horizontal_wrapped(|ui| {
                let asked = format!(
                    "Asked for by {} at {}",
                    d.requested_by,
                    fmt::when(d.requested_at)
                );
                ui.label(egui::RichText::new(asked).size(12.5).color(p.muted));
                let short = d.sha256.get(..12).unwrap_or(&d.sha256);
                ui.label(kit::mono(&format!("sha256 {short}"), 12.0, p.muted))
                    .on_hover_text(&d.sha256);
            });
        });
        if d.status != "pending" {
            return;
        }
        let mut text = self
            .edits
            .get(&d.id)
            .cloned()
            .unwrap_or_else(|| d.markdown.clone());
        let mut field = Field::new("Draft")
            // Undo must not bring back another draft's text.
            .salt(&d.id)
            .mono()
            .changed(text != d.markdown)
            .limit(Limit::Bytes(initdraft::MAX_BYTES));
        if deciding {
            field = field.disabled("Saving your decision.");
        }
        let out = field.area(ui, &mut text, 18);
        if out.undo {
            self.edits.remove(&d.id);
        } else if out.changed() {
            self.edits.insert(d.id.clone(), text);
        }
    }

    fn foot(
        &self,
        repo: &str,
        nodes: &Option<Result<Vec<(String, String)>, String>>,
        first: bool,
        pending: Option<&Draft>,
    ) -> Foot<'static> {
        if let Some(d) = pending {
            let edited = edited(&self.edits, d);
            let bad = problem(edited.as_deref().unwrap_or(&d.markdown));
            return Foot::new(if self.noun == "merge request" {
                "Open merge request"
            } else {
                "Open pull request"
            })
            .icon(icons::GIT_PULL_REQUEST)
            .say(match bad {
                Some(why) => why.to_string(),
                None => opens(self.noun, repo, edited.is_some()),
            })
            .error(self.deciding.error())
            .ready(bad.is_none())
            .busy(self.deciding.busy())
            .cancel("Close")
            .also_danger("Reject");
        }
        let online = matches!(nodes, Some(Ok(n)) if !n.is_empty());
        Foot::new(if first { "Draft" } else { "Draft again" })
            .icon(icons::ROBOT)
            .say(if online {
                "You review the draft before anything is opened"
            } else {
                "No host can draft now"
            })
            .error(self.drafting.error())
            .ready(online)
            .busy(self.drafting.busy())
            .cancel("Close")
    }
}

/// The picked draft, or the newest that waits for review, or the newest.
fn on_show<'a>(list: &'a [Draft], pick: &str) -> Option<&'a Draft> {
    list.iter()
        .find(|d| d.id == pick)
        .or_else(|| list.iter().find(|d| d.status == "pending"))
        .or(list.first())
}

/// The text to send with an acceptance: only when it differs from the draft.
fn edited(edits: &BTreeMap<String, String>, d: &Draft) -> Option<String> {
    edits.get(&d.id).filter(|t| **t != d.markdown).cloned()
}

/// Why this text cannot go out (the checks `accept_init_draft` makes).
fn problem(text: &str) -> Option<&'static str> {
    let t = initdraft::clean_markdown(text);
    if t.trim().is_empty() {
        Some("The draft is empty")
    } else if t.len() > initdraft::MAX_BYTES {
        Some("The draft is too long")
    } else {
        None
    }
}

fn opens(noun: &str, repo: &str, edited: bool) -> String {
    let with = if edited { " with your edits" } else { "" };
    format!("Opens a {noun} on {repo}{with}")
}

fn status_word(status: &str) -> String {
    match status {
        "pending" => "Waiting for review".into(),
        "accepted" => "Accepted".into(),
        "rejected" => "Rejected".into(),
        other => other.to_string(),
    }
}

fn title(d: &Draft) -> String {
    format!(
        "{}, {}, {}",
        fmt::when(d.requested_at),
        d.node_name,
        status_word(&d.status).to_lowercase()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(id: &str, status: &str) -> Draft {
        Draft {
            id: id.into(),
            status: status.into(),
            markdown: "# Agents\n".into(),
            ..Default::default()
        }
    }

    #[test]
    fn the_draft_that_waits_is_shown_first_and_a_pick_wins() {
        let l = [
            draft("c", "rejected"),
            draft("b", "pending"),
            draft("a", "pending"),
        ];
        assert_eq!(on_show(&l, "").unwrap().id, "b");
        assert_eq!(on_show(&l, "c").unwrap().id, "c");
        // A draft of another repository is not in the list.
        assert_eq!(on_show(&l, "zz").unwrap().id, "b");
        assert_eq!(on_show(&l[..1], "").unwrap().id, "c");
        assert!(on_show(&[], "").is_none());
    }

    #[test]
    fn an_untouched_draft_is_accepted_as_the_host_wrote_it() {
        let d = draft("a", "pending");
        let mut edits = BTreeMap::new();
        assert_eq!(edited(&edits, &d), None);
        edits.insert("a".to_string(), d.markdown.clone());
        assert_eq!(edited(&edits, &d), None);
        edits.insert("a".to_string(), "# Mine\n".to_string());
        assert_eq!(edited(&edits, &d).as_deref(), Some("# Mine\n"));
        assert_eq!(
            opens("pull request", "acme/api", true),
            "Opens a pull request on acme/api with your edits"
        );
    }

    #[test]
    fn the_limit_counts_bytes_after_cleaning() {
        assert_eq!(problem(" \u{202e}\n"), Some("The draft is empty"));
        let max = "é".repeat(initdraft::MAX_BYTES / 2);
        assert_eq!(problem(&max), None);
        assert_eq!(problem(&format!("{max}a")), Some("The draft is too long"));
    }
}
