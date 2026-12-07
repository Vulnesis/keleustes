//! The attach control (belai-counterparts #53): a local file, typed as a
//! path or dropped on the window, stored content-addressed by
//! `kls_core::attachments::store_file` and shown as a chip until the prompt
//! or the start that carries it is sent. Shared by the session composer and
//! the New session dialog.

use crate::icons;
use crate::kit::{self, field::Field};
use crate::model::Model;
use crate::theme::palette;
use egui::RichText;
use kls_core::attachments::{AttachmentRef, MAX_ATTACHMENTS};
use kls_core::hosts::Origin;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Held {
    items: Vec<AttachmentRef>,
    /// Files still being read and stored.
    storing: usize,
    error: String,
}

impl Held {
    fn settle(&mut self, got: Result<AttachmentRef, String>) {
        self.storing = self.storing.saturating_sub(1);
        match got {
            Ok(a) if self.items.iter().any(|x| x.sha256 == a.sha256) => {}
            Ok(_) if self.items.len() >= MAX_ATTACHMENTS => {
                self.error = format!("At most {MAX_ATTACHMENTS} files.");
            }
            Ok(a) => self.items.push(a),
            Err(e) => self.error = e,
        }
    }
}

#[derive(Default)]
pub struct AttachBox {
    open: bool,
    path: String,
    held: Arc<Mutex<Held>>,
}

impl AttachBox {
    /// The attachments so far.
    pub fn list(&self) -> Vec<AttachmentRef> {
        self.held.lock().unwrap().items.clone()
    }

    /// A file is still being stored; sending now would leave it behind.
    pub fn storing(&self) -> bool {
        self.held.lock().unwrap().storing > 0
    }

    /// Empties the box (after a send). A file still being stored does not
    /// turn up in the next message.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The Attach link, for the bar inside the text's frame.
    pub fn bar(&mut self, ui: &mut egui::Ui) {
        let p = palette(ui.ctx());
        let label = icons::label(icons::UPLOAD_SIMPLE, "Attach");
        if kit::link(ui, &label, p.text).clicked() {
            self.open = !self.open;
        }
        let note = format!("PNG, JPEG or text · up to {MAX_ATTACHMENTS}");
        ui.label(RichText::new(note).size(12.5).color(p.muted));
    }

    /// The path box while Attach is open, one chip per attachment, and files
    /// dropped on the window. `surface` names where it was attached
    /// (provenance).
    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model, surface: &str) {
        let p = palette(ui.ctx());
        let dropped: Vec<PathBuf> = ui.ctx().input(|i| {
            let files = i.raw.dropped_files.iter();
            files.map(|f| f.path().to_path_buf()).collect()
        });
        // A dialog over the composer takes the files instead.
        let covered = ui
            .memory(|m| m.top_modal_layer())
            .is_some_and(|top| top != ui.layer_id());
        for f in dropped {
            if !covered && !f.as_os_str().is_empty() {
                self.store(model, f, surface);
            }
        }
        let (items, storing, error) = {
            let h = self.held.lock().unwrap();
            (h.items.clone(), h.storing, h.error.clone())
        };
        if self.open {
            let full = items.len() + storing >= MAX_ATTACHMENTS;
            let ready = !full && !self.path.trim().is_empty();
            let (r, go) = Field::bare("Path of a file on this computer, or drop files here")
                .mono()
                .icon(icons::FILE_TEXT)
                .text_with(ui, &mut self.path, "Add", ready);
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ready && (go || enter) {
                let path = std::mem::take(&mut self.path);
                self.store(model, PathBuf::from(path.trim()), surface);
            }
        }
        let mut drop = None;
        if !items.is_empty() || storing > 0 {
            ui.horizontal_wrapped(|ui| {
                for (i, a) in items.iter().enumerate() {
                    let text = format!("{} · {}  {}", a.name, size(a.size), icons::X);
                    let r = kit::pill(ui, &icons::label(icons::FILE_TEXT, &text), false);
                    let short = a.sha256.get(..12).unwrap_or(&a.sha256);
                    let tip = format!("Remove it ({}, sha256 {short})", a.mime);
                    if r.on_hover_text(tip).clicked() {
                        drop = Some(i);
                    }
                }
                if storing > 0 {
                    ui.spinner();
                }
            });
        }
        kit::field::help_line(ui, &error, p.red);
        if let Some(i) = drop {
            let mut h = self.held.lock().unwrap();
            h.items.remove(i);
            h.error.clear();
        }
    }

    fn store(&self, model: &Model, path: PathBuf, surface: &str) {
        let held = self.held.clone();
        {
            let mut h = held.lock().unwrap();
            h.storing += 1;
            h.error.clear();
        }
        kit::field::note_edit(&model.egui_ctx());
        let origin = Origin {
            actor: "owner".into(),
            surface: surface.into(),
            ..Default::default()
        };
        model.act(move |m| async move {
            let got = kls_core::attachments::store_file(m.core(), &path, &origin).await;
            let got = got.map_err(|e| format!("{e:#}"));
            held.lock().unwrap().settle(got);
            Ok(None)
        });
    }
}

fn size(n: u64) -> String {
    if n >= 1 << 20 {
        format!("{:.1} MiB", n as f64 / (1 << 20) as f64)
    } else if n >= 1 << 10 {
        format!("{} KiB", n >> 10)
    } else {
        format!("{n} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(sha: usize) -> Result<AttachmentRef, String> {
        Ok(AttachmentRef {
            name: format!("f{sha}"),
            sha256: sha.to_string(),
            ..Default::default()
        })
    }

    #[test]
    fn a_dropped_pile_stops_at_the_limit_and_skips_repeats() {
        let mut h = Held {
            storing: MAX_ATTACHMENTS + 3,
            ..Default::default()
        };
        h.settle(file(0));
        h.settle(file(0));
        assert_eq!((h.items.len(), h.error.as_str()), (1, ""));
        for i in 1..=MAX_ATTACHMENTS {
            h.settle(file(i));
        }
        assert_eq!(h.items.len(), MAX_ATTACHMENTS);
        assert!(h.error.starts_with("At most"));
        h.settle(Err("no such file".into()));
        assert_eq!((h.storing, h.error.as_str()), (0, "no such file"));
    }

    #[test]
    fn a_late_file_does_not_join_the_next_message() {
        let mut a = AttachBox::default();
        let late = a.held.clone();
        late.lock().unwrap().storing = 1;
        assert!(a.storing());
        a.clear();
        late.lock().unwrap().settle(file(1));
        assert!(a.list().is_empty() && !a.storing());
    }
}
