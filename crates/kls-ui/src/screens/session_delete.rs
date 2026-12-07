//! Deleting a session: the host lists what it would remove, the owner
//! confirms that list, and the host deletes it for good. A host that cannot
//! be asked leaves one choice, removing the record here, worded so that it
//! is clear the files stay.

use crate::model::{Model, Notice};
use crate::screens::native_sessions::size_text;
use crate::theme::palette;
use crate::{icons, kit};
use egui::RichText;
use kls_core::hosts::Origin;
use kls_core::sessions::purge::{self, File, Preview, Target};
use std::sync::{Arc, Mutex};

/// Files and commands listed before "and N more".
const SHOWN: usize = 40;

/// What the owner asked to delete.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ask {
    /// The list row it was asked from.
    pub row: String,
    pub node_id: String,
    pub node_name: String,
    pub title: String,
    /// The record here; empty for a native session nobody ran from here.
    pub session_id: String,
    pub native_key: String,
    /// Its harness may still be running.
    pub uncertain: bool,
    /// Why the host cannot be asked.
    pub blocked: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
enum Step {
    /// The owner has to say that a maybe running session has ended, or the
    /// host cannot be asked.
    Ask,
    Previewing,
    Ready(Preview),
    Deleting,
    Failed(String),
    Done,
}

pub struct Dialog {
    ask: Ask,
    ended: bool,
    step: Arc<Mutex<Step>>,
}

fn origin() -> Origin {
    Origin::fleet("sessions")
}

async fn target(core: &kls_core::Core, a: &Ask) -> anyhow::Result<Target> {
    if a.session_id.is_empty() {
        purge::target_of_native(core, &a.node_id, &a.native_key).await
    } else {
        purge::target_of(core, &a.session_id).await
    }
}

/// How belai names what a session has in its harness's database.
const ROWS: &str = "database rows";

/// One line of the preview.
fn line(f: &File) -> String {
    if f.path == ROWS {
        return format!("{} {ROWS}", f.files);
    }
    let mut s = format!("{}  {}", f.path, size_text(f.size));
    if f.files > 0 {
        s.push_str(&format!(", {} files", f.files));
    }
    s
}

/// "3 files, 1.2 MiB" over the preview's lines.
fn total(p: &Preview) -> String {
    let on_disk = || p.files.iter().filter(|f| f.path != ROWS);
    let files: i64 = on_disk().map(|f| f.files.max(1)).sum();
    let size: i64 = on_disk().map(|f| f.size).sum();
    let s = if files == 1 { "" } else { "s" };
    format!("{files} file{s}, {}", size_text(size))
}

impl Dialog {
    pub fn open(model: &Model, ask: Ask) -> Self {
        let d = Self {
            ended: false,
            step: Arc::new(Mutex::new(Step::Ask)),
            ask,
        };
        if d.ask.blocked.is_none() && !d.ask.uncertain {
            d.preview(model);
        }
        d
    }

    pub fn is_for(&self, row: &str) -> bool {
        self.ask.row == row
    }

    fn set(&self, s: Step) {
        *self.step.lock().unwrap() = s;
    }

    fn preview(&self, model: &Model) {
        self.set(Step::Previewing);
        let (ask, ended, step) = (self.ask.clone(), self.ended, self.step.clone());
        model.act(move |m| async move {
            let got = async {
                let t = target(m.core(), &ask).await?;
                purge::preview(m.core(), &t, ended, origin(), purge::WAIT).await
            }
            .await;
            *step.lock().unwrap() = match got {
                Ok(p) => Step::Ready(p),
                // Listed only now, or changed since: the owner is asked after all.
                Err(e) if !ended && e.to_string().contains("may still be running") => Step::Ask,
                Err(e) => Step::Failed(format!("{e:#}")),
            };
            Ok(None)
        });
    }

    fn delete(&self, model: &Model, action_id: String) {
        self.set(Step::Deleting);
        let (ask, step) = (self.ask.clone(), self.step.clone());
        model.act(move |m| async move {
            match purge::purge(m.core(), &action_id, origin(), purge::WAIT).await {
                Ok(()) => {
                    *step.lock().unwrap() = Step::Done;
                    Ok(Some(Notice::Info(format!(
                        "Deleted “{}” from {}",
                        ask.title, ask.node_name
                    ))))
                }
                Err(e) => {
                    *step.lock().unwrap() = Step::Failed(format!("{e:#}"));
                    Ok(None)
                }
            }
        });
    }

    fn forget(&self, model: &Model) {
        self.set(Step::Deleting);
        let (ask, step) = (self.ask.clone(), self.step.clone());
        model.act(move |m| async move {
            match purge::forget(m.core(), &ask.session_id, &origin()).await {
                Ok(()) => {
                    *step.lock().unwrap() = Step::Done;
                    Ok(Some(Notice::Info(format!(
                        "Removed “{}” from Keleustes; its files are still on {}",
                        ask.title, ask.node_name
                    ))))
                }
                Err(e) => {
                    *step.lock().unwrap() = Step::Failed(format!("{e:#}"));
                    Ok(None)
                }
            }
        });
    }

    /// Draws the dialog. `Some(true)`: deleted, `Some(false)`: closed.
    pub fn ui(&mut self, ctx: &egui::Context, model: &Model) -> Option<bool> {
        let step = self.step.lock().unwrap().clone();
        if step == Step::Done {
            return Some(true);
        }
        let mut open = true;
        let mut close = false;
        egui::Window::new("Delete session")
            .collapsible(false)
            .resizable(false)
            .default_width(520.0)
            .open(&mut open)
            .show(ctx, |ui| {
                let p = palette(ui.ctx());
                ui.label(RichText::new(&self.ask.title).strong());
                ui.label(
                    RichText::new(icons::label(icons::HARD_DRIVES, &self.ask.node_name))
                        .small()
                        .color(p.muted),
                );
                ui.add_space(8.0);
                match &step {
                    Step::Ask => {
                        if let Some(why) = &self.ask.blocked {
                            ui.label(format!("Its files cannot be deleted now: {why}."));
                        } else {
                            ui.checkbox(
                                &mut self.ended,
                                "It may still be running: I know it has ended",
                            );
                        }
                    }
                    Step::Previewing => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Asking the host what would be deleted…");
                        });
                    }
                    Step::Ready(pre) => preview_ui(ui, pre),
                    Step::Deleting => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Deleting…");
                        });
                    }
                    Step::Failed(why) => {
                        ui.colored_label(ui.visuals().error_fg_color, why);
                        ui.label("Nothing was removed from Keleustes.");
                    }
                    Step::Done => {}
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    match &step {
                        Step::Ask if self.ask.blocked.is_none() => {
                            let b = egui::Button::new("Show what would be deleted");
                            if ui.add_enabled(self.ended, b).clicked() {
                                self.preview(model);
                            }
                        }
                        Step::Ready(pre) => {
                            let label = icons::label(icons::TRASH, "Delete for good");
                            if kit::danger_button(ui, &label).clicked() {
                                self.delete(model, pre.action_id.clone());
                            }
                        }
                        Step::Failed(_)
                            if self.ask.blocked.is_none() && ui.button("Try again").clicked() =>
                        {
                            self.preview(model);
                        }
                        _ => {}
                    }
                    let stuck = matches!(step, Step::Failed(_)) || self.ask.blocked.is_some();
                    if stuck
                        && step != Step::Deleting
                        && !self.ask.session_id.is_empty()
                        && kit::danger_button(ui, "Remove from Keleustes only")
                            .on_hover_text("The session's files stay on the host")
                            .clicked()
                    {
                        self.forget(model);
                    }
                    if step != Step::Deleting && kit::ghost_button(ui, "Cancel").clicked() {
                        close = true;
                    }
                });
            });
        (!open || close).then_some(false)
    }
}

pub(super) fn preview_ui(ui: &mut egui::Ui, pre: &Preview) {
    let p = palette(ui.ctx());
    ui.label("This is deleted from the host and cannot be undone:");
    ui.add_space(4.0);
    egui::ScrollArea::vertical()
        .id_salt("session_delete_files")
        .max_height(260.0)
        .show(ui, |ui| {
            for f in pre.files.iter().take(SHOWN) {
                ui.label(RichText::new(line(f)).monospace().size(12.0));
            }
            if pre.files.len() > SHOWN {
                ui.label(format!("and {} more", pre.files.len() - SHOWN));
            }
            for s in pre.steps.iter().filter(|s| !s.argv.is_empty()) {
                let line = format!("runs  {}", s.argv.join(" "));
                ui.label(RichText::new(line).monospace().size(12.0));
            }
        });
    if pre.files.iter().any(|f| f.path != ROWS) {
        ui.label(RichText::new(total(pre)).small().color(p.muted));
    }
    for n in &pre.notes {
        ui.label(RichText::new(n).small().color(p.muted));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals_count_files_in_directories() {
        let f = |files, size| File {
            files,
            size,
            ..Default::default()
        };
        let p = |files| Preview {
            files,
            ..Default::default()
        };
        assert_eq!(total(&p(vec![f(0, 812)])), "1 file, 812 B");
        assert_eq!(total(&p(vec![f(0, 1024), f(4, 1024)])), "5 files, 2.0 KiB");
        let rows = File {
            path: ROWS.into(),
            files: 12,
            ..Default::default()
        };
        assert_eq!(line(&rows), "12 database rows");
        assert_eq!(total(&p(vec![f(0, 812), rows])), "1 file, 812 B");
    }
}
