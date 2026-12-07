//! Agent files in the builder (sf-parity "Builder extras: files"; the
//! website's "Agent files"): text files the agent carries, attached from a
//! local path under the path the profile lists them by, shipped with the
//! profile when it is published. Checks, storage and audit are in
//! `kls_core::attachments`. Agent B.

use crate::kit::field::{Field, help_line, row, weight};
use crate::model::Model;
use crate::theme::palette;
use crate::{icons, kit};
use egui::RichText;
use kls_core::attachments::{AGENT_FILE_MAX_BYTES, AGENT_FILES_MAX, AGENT_FILES_TOTAL_MAX};
use kls_core::hosts::Origin;
use kls_core::kls_store::attach::AgentFile;
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct FilesBox {
    /// The agent the list was loaded for.
    loaded_for: String,
    list: Arc<Mutex<Vec<AgentFile>>>,
    path: String,
    keep_as: String,
}

fn origin() -> Origin {
    Origin {
        actor: "owner".into(),
        surface: "workforce/builder/files".into(),
        ..Default::default()
    }
}

impl FilesBox {
    fn reload(&mut self, model: &Model, agent_id: &str) {
        self.loaded_for = agent_id.to_string();
        let (id, list) = (agent_id.to_string(), self.list.clone());
        model.act(move |m| async move {
            let got = kls_core::attachments::agent_files(m.core(), &id).await?;
            *list.lock().unwrap() = got;
            m.egui_ctx().request_repaint();
            Ok(None)
        });
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model, agent_id: &str) {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            self.files_ui(ui, model, agent_id);
        });
    }

    fn files_ui(&mut self, ui: &mut egui::Ui, model: &Model, agent_id: &str) {
        let p = palette(ui.ctx());
        ui.label(weight("Agent files", 500.0).size(13.0).color(p.text));
        if agent_id.is_empty() {
            help_line(ui, "Save the agent first, then attach files.", p.muted);
            return;
        }
        if self.loaded_for != agent_id {
            self.list.lock().unwrap().clear();
            self.reload(model, agent_id);
        }
        let files = self.list.lock().unwrap().clone();
        let total: i64 = files.iter().map(|f| f.size_bytes).sum();
        row(ui, 220.0, 2, |ui, i| {
            if i == 0 {
                Field::new("Local file")
                    .mono()
                    .icon(icons::FILE_TEXT)
                    .text(ui, &mut self.path);
            } else {
                Field::new("Keep as")
                    .optional()
                    .mono()
                    .hint("docs/guide.md")
                    .text(ui, &mut self.keep_as);
            }
        });
        ui.horizontal(|ui| {
            let full = files.len() >= AGENT_FILES_MAX;
            let attach = ui
                .add_enabled_ui(!full && !self.path.trim().is_empty(), |ui| {
                    kit::ghost_button(ui, &icons::label(icons::UPLOAD_SIMPLE, "Attach"))
                })
                .inner;
            let say = format!(
                "Text files, up to {} KiB each, {} files and {} MiB in all.",
                AGENT_FILE_MAX_BYTES >> 10,
                AGENT_FILES_MAX,
                AGENT_FILES_TOTAL_MAX >> 20
            );
            help_line(ui, &say, p.muted);
            if attach.clicked() {
                let (id, file, keep) = (
                    agent_id.to_string(),
                    std::path::PathBuf::from(self.path.trim()),
                    self.keep_as.trim().to_string(),
                );
                let list = self.list.clone();
                model.act(move |m| async move {
                    kls_core::attachments::add_agent_file_from(
                        m.core(),
                        &id,
                        &file,
                        &keep,
                        &origin(),
                    )
                    .await?;
                    *list.lock().unwrap() =
                        kls_core::attachments::agent_files(m.core(), &id).await?;
                    Ok(None)
                });
                self.path.clear();
                self.keep_as.clear();
            }
        });
        if files.is_empty() {
            return;
        }
        let mut gone = None;
        for f in &files {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&f.path).monospace());
                ui.label(
                    RichText::new(format!("{} B · {}", f.size_bytes, &f.sha256[..12]))
                        .size(11.0)
                        .color(p.muted),
                )
                .on_hover_text(format!("Added by {}", f.added_by));
                if kit::ghost_button(ui, &icons::label(icons::TRASH, "Remove")).clicked() {
                    gone = Some(f.path.clone());
                }
            });
        }
        ui.label(
            RichText::new(format!(
                "{} of {AGENT_FILES_MAX} files, {} KiB. Sent with the agent when it is saved.",
                files.len(),
                total >> 10
            ))
            .size(11.0)
            .color(p.muted),
        );
        if let Some(path) = gone {
            let (id, list) = (agent_id.to_string(), self.list.clone());
            model.act(move |m| async move {
                kls_core::attachments::remove_agent_file(m.core(), &id, &path, &origin()).await?;
                *list.lock().unwrap() = kls_core::attachments::agent_files(m.core(), &id).await?;
                Ok(None)
            });
        }
    }
}
