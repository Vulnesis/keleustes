//! "Propose to Keleustes" in the Files tab (docs/library.md, Proposing a file
//! to Keleustes): say what and why, review everything that would be sent,
//! then open the pull request.

use crate::icons;
use crate::kit;
use crate::model::Model;
use crate::theme;
use egui::{Margin, RichText, Ui};
use kls_core::contribute::{self, Draft};
use kls_core::library_fs::{self as lf, FileState, FileStatus};
use std::collections::BTreeSet;
use std::future::Future;
use std::sync::{Arc, Mutex};

type Slot<T> = Arc<Mutex<Option<Result<T, String>>>>;

/// Whether a file can be picked; the review checks its content.
pub fn offered(f: &FileState) -> bool {
    f.status == FileStatus::Synced
        && lf::writable(&f.path).is_ok()
        && lf::kind_of_path(&f.path).is_some_and(|(k, _)| contribute::KINDS.contains(&k.as_str()))
}

enum Step {
    Write,
    Checking(Slot<Draft>),
    Review(Box<Draft>),
    Opening(Slot<String>),
    Opened(String),
}

pub struct Propose {
    paths: BTreeSet<String>,
    summary: String,
    why: String,
    step: Step,
    error: Option<String>,
}

fn start<T: Send + 'static>(
    model: &Model,
    work: impl Future<Output = anyhow::Result<T>> + Send + 'static,
) -> Slot<T> {
    let slot: Slot<T> = Arc::default();
    let (s2, ctx) = (slot.clone(), model.egui_ctx());
    model.rt.spawn(async move {
        let r = work.await.map_err(|e| format!("{e:#}"));
        *s2.lock().unwrap() = Some(r);
        ctx.request_repaint();
    });
    slot
}

impl Propose {
    pub fn new(path: &str) -> Self {
        Self {
            paths: BTreeSet::from([path.to_string()]),
            summary: String::new(),
            why: String::new(),
            step: Step::Write,
            error: None,
        }
    }

    fn poll(&mut self) {
        let next = match &self.step {
            Step::Checking(s) => s
                .lock()
                .unwrap()
                .take()
                .map(|r| r.map(|d| Step::Review(Box::new(d)))),
            Step::Opening(s) => s.lock().unwrap().take().map(|r| r.map(Step::Opened)),
            _ => None,
        };
        match next {
            Some(Ok(step)) => self.step = step,
            Some(Err(e)) => {
                self.error = Some(e);
                self.step = Step::Write;
            }
            None => {}
        }
    }

    /// Shows the panel; false once it is closed.
    pub fn ui(&mut self, ui: &mut Ui, model: &Model, files: &[FileState]) -> bool {
        self.poll();
        let pal = theme::palette(ui.ctx());
        let mut keep = true;
        let mut next = None;
        kit::glow(ui).inner_margin(Margin::same(16)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let title = icons::label(icons::GIT_PULL_REQUEST, "Propose to Keleustes");
            ui.label(RichText::new(title).strong());
            if let Some(e) = &self.error {
                ui.colored_label(pal.red, icons::label(icons::WARNING_CIRCLE, e));
            }
            ui.add_space(8.0);
            match &self.step {
                Step::Write => {
                    let note = format!(
                        "Opens a public pull request on {} from your GitHub account, or an issue \
                         that links to your fork if you cannot push there. Once it is merged and \
                         released, everyone gets the files.",
                        contribute::REPO
                    );
                    ui.label(RichText::new(note).color(pal.muted));
                    ui.add_space(8.0);
                    egui::ScrollArea::vertical()
                        .id_salt("library_propose_files")
                        .max_height(160.0)
                        .show(ui, |ui| {
                            for f in files.iter().filter(|f| offered(f)) {
                                let mut on = self.paths.contains(&f.path);
                                if ui.checkbox(&mut on, &f.path).changed() {
                                    if on {
                                        self.paths.insert(f.path.clone());
                                    } else {
                                        self.paths.remove(&f.path);
                                    }
                                }
                            }
                        });
                    ui.add_space(8.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.summary)
                            .hint_text("What it does, in a few words")
                            .desired_width(f32::INFINITY),
                    );
                    ui.add(
                        egui::TextEdit::multiline(&mut self.why)
                            .hint_text("Why others would want it")
                            .desired_rows(3)
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let ready = !self.paths.is_empty()
                            && !self.summary.trim().is_empty()
                            && !self.why.trim().is_empty();
                        if ui
                            .add_enabled(ready, egui::Button::new("Review"))
                            .on_hover_text("Checks the files; nothing is sent to the repository")
                            .clicked()
                        {
                            let core = model.core().clone();
                            let paths: Vec<String> = self.paths.iter().cloned().collect();
                            let (summary, why) = (self.summary.clone(), self.why.clone());
                            next = Some(Step::Checking(start(model, async move {
                                contribute::draft(&core, &paths, &summary, &why).await
                            })));
                        }
                        keep = !kit::ghost_button(ui, "Cancel").clicked();
                    });
                }
                Step::Checking(_) => {
                    ui.spinner();
                }
                Step::Review(d) => {
                    for w in &d.warnings {
                        ui.colored_label(pal.amber, icons::label(icons::WARNING_CIRCLE, w));
                    }
                    egui::ScrollArea::vertical()
                        .id_salt("library_propose_review")
                        .max_height(420.0)
                        .show(ui, |ui| {
                            ui.label(kit::mono(&d.preview(), 12.0, pal.muted));
                        });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let open = if d.pr.fork {
                            "Push to your fork and open public issue"
                        } else {
                            "Open public pull request"
                        };
                        if theme::primary_button(ui, open).clicked() {
                            let (core, d) = (model.core().clone(), d.clone());
                            next = Some(Step::Opening(start(model, async move {
                                d.open(&core, "owner").await
                            })));
                        }
                        if kit::ghost_button(ui, "Back").clicked() {
                            next = Some(Step::Write);
                        }
                    });
                }
                Step::Opening(_) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Opening; a new fork can take a minute");
                    });
                }
                Step::Opened(url) => {
                    ui.colored_label(pal.green, icons::label(icons::CHECK_CIRCLE, "Opened"));
                    ui.hyperlink(url);
                    keep = !kit::ghost_button(ui, "Close").clicked();
                }
            }
        });
        if let Some(step) = next {
            self.error = None;
            self.step = step;
        }
        keep
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_in_use_of_a_shipped_kind_are_offered() {
        let f = |path: &str, status| FileState {
            path: path.into(),
            kind: String::new(),
            status,
            restorable: false,
        };
        assert!(offered(&f("prompt/a.md", FileStatus::Synced)));
        assert!(!offered(&f("prompt/a.md", FileStatus::Waiting)));
        assert!(!offered(&f("models.yaml", FileStatus::Synced)));
        assert!(!offered(&f("builtin/agents/a.md", FileStatus::ReadOnly)));
    }
}
