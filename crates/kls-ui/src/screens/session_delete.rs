//! Deleting a session: the host lists what it would remove, the owner
//! confirms that list, and the host deletes it for good. A host that cannot
//! be asked leaves one choice, removing the record here, worded so that it
//! is clear the files stay.

use crate::icons;
use crate::kit::dialog::{Act, Dialog as Window, Foot};
use crate::kit::field::{self, Field};
use crate::model::{Model, Notice};
use crate::screens::native_sessions::size_text;
use crate::theme::palette;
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
        let (go, also) = moves(&self.ask, &step);
        let act = Window::new("session_delete", icons::TRASH, "Delete session")
            .danger()
            .locked(step == Step::Deleting)
            .show(ctx, |d| {
                d.body(|ui| {
                    ui.spacing_mut().item_spacing.y = 12.0;
                    let what = [
                        ("Session", self.ask.title.as_str(), false),
                        ("Node", self.ask.node_name.as_str(), false),
                    ];
                    field::facts(ui, &what);
                    self.step_ui(ui, &step);
                });
                let removes = [go, also].contains(&Some(Move::Forget));
                let say = match &step {
                    _ if removes => "Removing it here leaves its files on the host.",
                    Step::Ask => "Nothing is deleted yet.",
                    Step::Ready(_) => "This cannot be undone.",
                    _ => "",
                };
                let mut foot = Foot::new(go.map_or("", Move::verb)).say(say);
                if matches!(go, Some(Move::Delete | Move::Forget)) {
                    foot = foot.icon(icons::TRASH).danger();
                }
                if go == Some(Move::Preview) && step == Step::Ask {
                    foot = foot.ready(self.ended);
                }
                if let Some(m) = also {
                    foot = foot.also_danger(m.verb());
                }
                if step == Step::Deleting {
                    foot = foot.cancel("");
                }
                d.foot(foot)
            });
        let asked = match act {
            Act::Close => return Some(false),
            Act::Go => go,
            Act::Also => also,
            Act::None => None,
        };
        match (asked, &step) {
            (Some(Move::Preview), _) => self.preview(model),
            (Some(Move::Delete), Step::Ready(pre)) => self.delete(model, pre.action_id.clone()),
            (Some(Move::Forget), _) => self.forget(model),
            _ => {}
        }
        None
    }

    fn step_ui(&mut self, ui: &mut egui::Ui, step: &Step) {
        let p = palette(ui.ctx());
        let busy = |ui: &mut egui::Ui, text: &str| {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(text);
            });
        };
        match step {
            Step::Ask => match &self.ask.blocked {
                Some(why) => {
                    let text = format!("Its files cannot be deleted now: {why}.");
                    ui.add(egui::Label::new(text).wrap());
                }
                None => {
                    Field::new("It may still be running: I know it has ended")
                        .check(ui, &mut self.ended);
                }
            },
            Step::Previewing => busy(ui, "Asking the host what would be deleted"),
            Step::Ready(pre) => {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    preview_ui(ui, pre)
                });
            }
            Step::Deleting => busy(ui, "Deleting"),
            Step::Failed(why) => {
                let text = icons::label(icons::WARNING, why);
                ui.add(egui::Label::new(RichText::new(text).color(p.red)).wrap());
                ui.label("Nothing was removed from Keleustes.");
            }
            Step::Done => {}
        }
    }
}

/// What a button of the dialog does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Move {
    Preview,
    Delete,
    /// Removes the record here; the files stay on the host.
    Forget,
}

impl Move {
    fn verb(self) -> &'static str {
        match self {
            Move::Preview => "Show what would be deleted",
            Move::Delete => "Delete for good",
            Move::Forget => "Remove from Keleustes only",
        }
    }
}

/// The main and the second action of a step.
fn moves(ask: &Ask, step: &Step) -> (Option<Move>, Option<Move>) {
    let forget = (!ask.session_id.is_empty()).then_some(Move::Forget);
    match step {
        Step::Previewing | Step::Deleting | Step::Done => (None, None),
        Step::Ready(_) => (Some(Move::Delete), None),
        Step::Ask | Step::Failed(_) if ask.blocked.is_some() => (forget, None),
        Step::Ask => (Some(Move::Preview), None),
        Step::Failed(_) => (Some(Move::Preview), forget),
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
    fn each_step_offers_what_can_be_done_then() {
        let mut a = Ask {
            session_id: "s1".into(),
            ..Default::default()
        };
        let failed = Step::Failed("offline".into());
        let ready = Step::Ready(Preview::default());
        assert_eq!(moves(&a, &Step::Ask), (Some(Move::Preview), None));
        assert_eq!(moves(&a, &ready), (Some(Move::Delete), None));
        assert_eq!(
            moves(&a, &failed),
            (Some(Move::Preview), Some(Move::Forget))
        );
        assert_eq!(moves(&a, &Step::Deleting), (None, None));
        a.blocked = Some("offline".into());
        assert_eq!(moves(&a, &Step::Ask), (Some(Move::Forget), None));
        assert_eq!(moves(&a, &failed), (Some(Move::Forget), None));
        // A native session has no record here to remove.
        a.session_id.clear();
        assert_eq!(moves(&a, &Step::Ask), (None, None));
    }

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
