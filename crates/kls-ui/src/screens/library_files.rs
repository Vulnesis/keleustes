//! The Files tab of the Library screen: the library folder
//! (docs/library.md) as a tree, and an editor for one file. Saving checks
//! the text first: a refusal shows next to the file and changes nothing.
//! `builtin/` is read-only; "Make my own" opens a copy at the top of the
//! folder.

use crate::icons;
use crate::kit;
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::screens::library_propose::{Propose, offered};
use crate::theme;
use egui::{Align, Color32, Layout, Margin, RichText, Ui, vec2};
use kls_core::library_fs::{self as lf, FileState, FileStatus, Report};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Width of the tree column.
const TREE_W: f32 = 300.0;
const GAP: f32 = 16.0;

type Slot<T> = Arc<Mutex<Option<Result<T, String>>>>;

/// The file open in the editor.
struct Open {
    path: String,
    text: String,
    /// The text on disk when it was loaded or last saved.
    saved: String,
    read_only: bool,
    /// Not on disk yet (a new file or a copy of a builtin).
    new: bool,
}

enum Change {
    Save(String),
    /// Back to the last working version, or the one before it.
    Restore,
    Delete,
}

pub struct Files {
    list: Loader<(String, Vec<FileState>)>,
    open: Option<Open>,
    /// The file being read into the editor.
    loading: Option<(String, Slot<String>)>,
    /// A save or delete in flight, then its outcome until the next one.
    saving: Option<Slot<(Report, Option<String>)>>,
    last: Option<Result<Report, String>>,
    filter: String,
    new_path: String,
    confirm_delete: bool,
    propose: Option<Propose>,
    /// The list as last seen, to reload an unchanged open file when the
    /// folder changes under it.
    seen: Vec<FileState>,
}

impl Files {
    pub fn new(model: &Model) -> Self {
        Self {
            list: Loader::new(model, &["library."], |core| async move {
                let (root, files) = lf::files(&core).await?;
                Ok((root.display().to_string(), files))
            }),
            open: None,
            loading: None,
            saving: None,
            last: None,
            filter: String::new(),
            new_path: String::new(),
            confirm_delete: false,
            propose: None,
            seen: Vec::new(),
        }
    }

    fn load(&mut self, model: &Model, path: &str) {
        let slot: Slot<String> = Arc::default();
        let (s2, p, core, ctx) = (
            slot.clone(),
            path.to_string(),
            model.core().clone(),
            model.egui_ctx(),
        );
        model.rt.spawn(async move {
            let r = lf::read(&core, &p).await.map_err(|e| format!("{e:#}"));
            *s2.lock().unwrap() = Some(r);
            ctx.request_repaint();
        });
        self.loading = Some((path.to_string(), slot));
        self.confirm_delete = false;
    }

    /// Opens a file from elsewhere (the Map tab).
    pub fn open_path(&mut self, model: &Model, path: &str) {
        self.last = None;
        self.load(model, path);
    }

    fn select(&mut self, model: &Model, f: &FileState) {
        if self.open.as_ref().is_some_and(|o| o.path == f.path) {
            return;
        }
        self.last = None;
        self.load(model, &f.path);
    }

    /// Runs a change to the file whose text was `expected` (a hash, empty
    /// for a new file), then reads it back: a pass may rewrite it in its
    /// usual form.
    fn write(&mut self, model: &Model, path: String, expected: String, change: Change) {
        let slot: Slot<(Report, Option<String>)> = Arc::default();
        let (s2, core, ctx) = (slot.clone(), model.core().clone(), model.egui_ctx());
        model.rt.spawn(async move {
            let r = async {
                let want = Some(expected.as_str());
                let rep = match &change {
                    Change::Save(t) => lf::apply_text(&core, &path, t, want).await?,
                    Change::Restore => lf::restore(&core, &path, want).await?,
                    Change::Delete => lf::delete(&core, &path, want).await?,
                };
                let back = match change {
                    Change::Delete => None,
                    _ => lf::read(&core, &path).await.ok(),
                };
                anyhow::Ok((rep, back))
            }
            .await
            .map_err(|e| format!("{e:#}"));
            *s2.lock().unwrap() = Some(r);
            ctx.request_repaint();
        });
        self.saving = Some(slot);
        self.last = None;
        self.confirm_delete = false;
    }

    /// Picks up finished reads and saves.
    fn poll(&mut self, model: &Model) {
        if let Some((path, slot)) = &self.loading {
            let done = slot.lock().unwrap().take();
            match done {
                Some(Ok(text)) => {
                    self.open = Some(Open {
                        read_only: lf::writable(path).is_err(),
                        path: path.clone(),
                        saved: text.clone(),
                        text,
                        new: false,
                    });
                    self.loading = None;
                }
                Some(Err(e)) => {
                    model.notify(Notice::Error(e));
                    self.loading = None;
                }
                None => {}
            }
        }
        if let Some(slot) = &self.saving {
            let done = slot.lock().unwrap().take();
            if let Some(r) = done {
                self.saving = None;
                match r {
                    Ok((rep, back)) => {
                        match (back, self.open.as_mut()) {
                            (Some(t), Some(o)) => {
                                o.saved = t.clone();
                                o.text = t;
                                o.new = false;
                            }
                            (None, _) => self.open = None,
                            _ => {}
                        }
                        self.last = Some(Ok(rep));
                    }
                    Err(e) => self.last = Some(Err(e)),
                }
            }
        }
    }

    pub fn header_actions(&mut self, ui: &mut Ui, model: &Model) {
        ui.add(
            egui::TextEdit::singleline(&mut self.new_path)
                .hint_text("agents/name.md")
                .desired_width(200.0),
        )
        .on_hover_text("A path in the library folder (docs/library.md, Layout)");
        if theme::primary_button(ui, &icons::label(icons::PLUS, "New file")).clicked() {
            let path = self.new_path.trim().to_string();
            match lf::writable(&path) {
                Err(e) => model.notify(Notice::Error(format!("{e:#}"))),
                Ok(()) => {
                    self.open = Some(Open {
                        text: starter(&path),
                        saved: String::new(),
                        path,
                        read_only: false,
                        new: true,
                    });
                    self.loading = None;
                    self.last = None;
                    self.new_path.clear();
                }
            }
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, model: &Model) {
        self.poll(model);
        let (root, files) = match self.list.get() {
            None => {
                ui.spinner();
                return;
            }
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
                return;
            }
            Some(Ok(l)) => l,
        };
        // The folder changed: reload the open file unless it has edits.
        if files != self.seen {
            if let Some(o) = &self.open
                && !o.new
                && o.text == o.saved
                && self.saving.is_none()
                && files.iter().any(|f| f.path == o.path)
            {
                let p = o.path.clone();
                self.load(model, &p);
            }
            self.seen = files.clone();
        }
        let pal = theme::palette(ui.ctx());
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(icons::label(icons::FOLDER, &root)).color(pal.muted))
                .on_hover_text("The library folder: a git repository, one commit per change");
            if kit::ghost_button(ui, "Copy path").clicked() {
                ui.ctx().copy_text(root.clone());
            }
            ui.add_space(8.0);
            ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .hint_text(icons::label(icons::FUNNEL, "Filter"))
                    .desired_width(180.0),
            );
        });
        ui.add_space(14.0);
        let w = ui.available_width();
        let h = ui.available_height();
        if w >= TREE_W + GAP + 360.0 {
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(vec2(TREE_W, h), Layout::top_down(Align::Min), |ui| {
                    ui.set_min_size(vec2(TREE_W, h));
                    egui::ScrollArea::vertical()
                        .id_salt("library_files_tree")
                        .auto_shrink([false, false])
                        .show(ui, |ui| self.tree_ui(ui, model, &files));
                });
                ui.add_space(GAP - ui.spacing().item_spacing.x);
                let ew = ui.available_width();
                ui.allocate_ui_with_layout(vec2(ew, h), Layout::top_down(Align::Min), |ui| {
                    ui.set_min_size(vec2(ew, h));
                    egui::ScrollArea::vertical()
                        .id_salt("library_files_editor")
                        .auto_shrink([false, false])
                        .show(ui, |ui| self.editor_ui(ui, model, &files));
                });
            });
        } else {
            egui::ScrollArea::vertical()
                .id_salt("library_files_stack")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    self.editor_ui(ui, model, &files);
                    ui.add_space(GAP);
                    self.tree_ui(ui, model, &files);
                });
        }
    }

    fn tree_ui(&mut self, ui: &mut Ui, model: &Model, files: &[FileState]) {
        let needle = self.filter.trim().to_lowercase();
        let mut groups: BTreeMap<String, Vec<&FileState>> = BTreeMap::new();
        for f in files
            .iter()
            .filter(|f| needle.is_empty() || f.path.to_lowercase().contains(&needle))
        {
            let top = match f.path.split_once('/') {
                Some((d, _)) => format!("{d}/"),
                None => String::new(),
            };
            groups.entry(top).or_default().push(f);
        }
        if groups.is_empty() {
            kit::empty(ui, icons::FILE_TEXT, "No files");
            return;
        }
        let open = self.open.as_ref().map(|o| o.path.clone());
        let mut pick = None;
        for (dir, list) in &groups {
            let mut rows = |ui: &mut Ui| {
                for f in list {
                    let shown = f.path.strip_prefix(dir.as_str()).unwrap_or(&f.path);
                    ui.horizontal(|ui| {
                        status_icon(ui, &f.status);
                        let r =
                            ui.selectable_label(open.as_deref() == Some(f.path.as_str()), shown);
                        if r.clicked() {
                            pick = Some((*f).clone());
                        }
                    });
                }
            };
            if dir.is_empty() {
                rows(ui);
            } else {
                egui::CollapsingHeader::new(
                    RichText::new(icons::label(icons::FOLDER_SIMPLE, dir)).strong(),
                )
                .id_salt(("library_dir", dir))
                .default_open(dir != "builtin/")
                .show(ui, |ui| rows(ui));
            }
        }
        if let Some(f) = pick {
            self.select(model, &f);
        }
    }

    fn editor_ui(&mut self, ui: &mut Ui, model: &Model, files: &[FileState]) {
        let pal = theme::palette(ui.ctx());
        let busy = self.saving.is_some();
        let mut act: Option<(String, String, Change)> = None;
        let mut copy: Option<(String, String)> = None;
        let mut close = false;
        let mut propose = None;
        if let Some(p) = self.propose.as_mut() {
            if !p.ui(ui, model, files) {
                self.propose = None;
            }
            ui.add_space(GAP);
        }
        kit::glow(ui).inner_margin(Margin::same(16)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let Some(o) = self.open.as_mut() else {
                let msg = if self.loading.is_some() {
                    "Opening..."
                } else {
                    "Pick a file, or name a new one above"
                };
                ui.label(RichText::new(icons::label(icons::FILE_TEXT, msg)).color(pal.muted));
                return;
            };
            let state = files.iter().find(|f| f.path == o.path);
            ui.horizontal(|ui| {
                ui.label(RichText::new(&o.path).strong().monospace());
                if let Some(f) = state {
                    kit::tag(ui, &f.kind);
                }
                if o.new {
                    kit::chip(ui, "not saved yet", pal.amber);
                } else if o.text != o.saved {
                    kit::chip(ui, "edited", pal.amber);
                }
            });
            if let Some(f) = state {
                status_line(ui, &f.status);
            }
            match &self.last {
                Some(Err(e)) => {
                    let msg = format!("Nothing was changed: {e}");
                    ui.colored_label(pal.red, icons::label(icons::WARNING_CIRCLE, &msg));
                }
                Some(Ok(rep)) => {
                    if let Some((_, why)) = rep.refused.iter().find(|(p, _)| *p == o.path) {
                        ui.colored_label(
                            pal.red,
                            icons::label(
                                icons::WARNING_CIRCLE,
                                &format!("Refused, left on disk as written: {why}"),
                            ),
                        );
                    } else if rep.read.contains(&o.path) {
                        ui.colored_label(
                            pal.green,
                            icons::label(icons::CHECK_CIRCLE, "Saved and read in"),
                        );
                    } else {
                        ui.colored_label(
                            pal.muted,
                            icons::label(icons::CHECK, "Saved; nothing changed"),
                        );
                    }
                }
                None => {}
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if o.read_only {
                    if let Some(dest) = o.path.strip_prefix(&format!("{}/", lf::BUILTIN_DIR))
                        && lf::writable(dest).is_ok()
                        && theme::primary_button(ui, &icons::label(icons::PLUS, "Make my own"))
                            .on_hover_text(format!(
                                "Open a copy as {dest}; yours is used in place of the builtin"
                            ))
                            .clicked()
                    {
                        copy = Some((dest.to_string(), o.text.clone()));
                    }
                    return;
                }
                let expected = if o.new {
                    String::new()
                } else {
                    lf::sha(&o.saved)
                };
                let dirty = o.new || o.text != o.saved;
                if ui
                    .add_enabled(
                        dirty && !busy,
                        egui::Button::new(icons::label(icons::FLOPPY_DISK, "Save")),
                    )
                    .on_hover_text("Check it and put it in use; a refused text changes nothing")
                    .clicked()
                {
                    act = Some((
                        o.path.clone(),
                        expected.clone(),
                        Change::Save(o.text.clone()),
                    ));
                }
                if ui
                    .add_enabled(
                        o.text != o.saved && !o.new,
                        egui::Button::new(icons::label(icons::ARROW_COUNTER_CLOCKWISE, "Revert")),
                    )
                    .clicked()
                {
                    o.text = o.saved.clone();
                }
                // Not over unsaved edits: Revert or Save them first.
                if state.is_some_and(|f| f.restorable)
                    && ui
                        .add_enabled(
                            !dirty && !busy,
                            egui::Button::new(icons::label(
                                icons::ARROW_COUNTER_CLOCKWISE,
                                "Restore previous",
                            )),
                        )
                        .on_hover_text(
                            "Back to the last working version, or the one before it when this one works",
                        )
                        .clicked()
                {
                    act = Some((o.path.clone(), expected.clone(), Change::Restore));
                }
                if self.propose.is_none()
                    && state.is_some_and(offered)
                    && ui
                        .add_enabled(
                            !dirty && !busy,
                            egui::Button::new(icons::label(
                                icons::GIT_PULL_REQUEST,
                                "Propose to Keleustes",
                            )),
                        )
                        .on_hover_text("Offer it to everyone, in public on GitHub")
                        .clicked()
                {
                    propose = Some(Propose::new(&o.path));
                }
                if o.new {
                    if kit::ghost_button(ui, "Discard").clicked() {
                        close = true;
                    }
                } else if self.confirm_delete {
                    if kit::danger_button(
                        ui,
                        &icons::label(icons::TRASH, "Delete the file and its item"),
                    )
                    .clicked()
                    {
                        act = Some((o.path.clone(), expected, Change::Delete));
                    }
                    if kit::ghost_button(ui, "Cancel").clicked() {
                        self.confirm_delete = false;
                    }
                } else if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new(icons::label(icons::TRASH, "Delete")),
                    )
                    .clicked()
                {
                    self.confirm_delete = true;
                }
                if busy {
                    ui.spinner();
                }
            });
            ui.add_space(8.0);
            egui::Frame::new()
                .fill(pal.bg)
                .corner_radius(8)
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut o.text)
                            .font(egui::TextStyle::Monospace)
                            .frame(egui::Frame::NONE)
                            .background_color(pal.bg)
                            .interactive(!o.read_only)
                            .desired_rows(24)
                            .desired_width(f32::INFINITY),
                    );
                });
        });
        if close {
            self.open = None;
        }
        if propose.is_some() {
            self.propose = propose;
        }
        if let Some((dest, text)) = copy {
            self.open = Some(Open {
                path: dest,
                text,
                saved: String::new(),
                read_only: false,
                new: true,
            });
            self.last = None;
        }
        if let Some((path, expected, change)) = act {
            self.write(model, path, expected, change);
        }
    }
}

fn status_parts(s: &FileStatus) -> (&'static str, &'static str) {
    match s {
        FileStatus::Synced => (icons::CHECK_CIRCLE, "In step with the library"),
        FileStatus::Waiting => (icons::CLOCK, "Edited; read in on the next pass"),
        FileStatus::Refused(_) => (icons::WARNING_CIRCLE, "Refused"),
        FileStatus::ReadOnly => (icons::LOCK_SIMPLE, "Builtin copy, read-only"),
    }
}

fn status_color(ui: &Ui, s: &FileStatus) -> Color32 {
    let p = theme::palette(ui.ctx());
    match s {
        FileStatus::Synced => p.green,
        FileStatus::Waiting => p.amber,
        FileStatus::Refused(_) => p.red,
        FileStatus::ReadOnly => p.muted,
    }
}

fn status_icon(ui: &mut Ui, s: &FileStatus) {
    let (icon, text) = status_parts(s);
    let hover = match s {
        FileStatus::Refused(why) => format!("Refused: {why}"),
        _ => text.to_string(),
    };
    ui.label(RichText::new(icon).color(status_color(ui, s)))
        .on_hover_text(hover);
}

fn status_line(ui: &mut Ui, s: &FileStatus) {
    let (icon, text) = status_parts(s);
    let text = match s {
        FileStatus::Refused(why) => format!(
            "Refused: {why}. Any earlier working version stays in use. Fix the file and save again."
        ),
        _ => text.to_string(),
    };
    ui.label(RichText::new(icons::label(icon, &text)).color(status_color(ui, s)));
}

/// The text a new file starts from.
pub fn starter(path: &str) -> String {
    if path == lf::models::PATH {
        return "tiers:\n  smart:\n    model: \n  fast:\n    model: \n  decide:\n    model: \n"
            .into();
    }
    let Some((kind, name)) = lf::kind_of_path(path) else {
        return String::new();
    };
    match kind.as_str() {
        "agent" => format!("---\nname: {name}\ndescription: \ntools: Read, Edit, Bash\n---\n"),
        "crew" => format!(
            "name: {name}\ndescription: \nprocess: parallel\nmembers:\n- agent: \n  role: \n  count: 1\n"
        ),
        "skill" => format!("---\nname: {name}\ndescription: \n---\n"),
        "workflow" => format!(
            "name: {name}\ndescription: \nenabled: true\ngraph:\n  nodes: []\n  edges: []\n"
        ),
        // docs/recommendations.md, Your own rules.
        "recommendation" => {
            "rules:\n  - id: \n    title: \n    event: pre-commit\n    files: any\n".into()
        }
        "git_hook" => "# Runs as a git hook; a non-zero exit stops it.\nexit 0\n".into(),
        // docs/readiness.md, Changing a rule.
        "readiness" => "rules:\n  - id: signing.off\n    severity: medium\n".into(),
        // docs/local-llm.md, Your own advice.
        "model-advice" => "fit:\n  gpu_share: 0.85\n".into(),
        // docs/local-llm.md, Profiles as files.
        "launch-profile" => "name: \nruntime: llama-server\nmodel: {type: hf, repo: , quant: Q4_K_M}\nserved_model_name: \nvalues:\n  ctx_size: 32768\n".into(),
        k => lf::render_item(k, &name, "", ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_file_starts_from_its_kinds_shape() {
        assert!(starter("agents/ana.md").starts_with("---\nname: ana\n"));
        assert!(starter("crews/fix.yaml").contains("members:\n- agent: "));
        assert!(starter("skills/triage/SKILL.md").contains("name: triage"));
        assert!(starter("models.yaml").starts_with("tiers:"));
        assert!(starter("prompt/review.md").contains("name: review"));
        assert_eq!(starter("notes.txt"), "");
    }
}
