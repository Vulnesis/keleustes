//! Add or edit a provider.

use super::Slot;
use crate::icons;
use crate::kit::dialog::{Act, Dialog, Foot};
use crate::kit::field::{self, Field, Sep, help_line};
use crate::model::Model;
use crate::theme;
use kls_core::vault::{self as v, Provider, VaultView};
use std::sync::Arc;

const AUTH: [(&str, &str); 3] = [
    ("bearer", "Authorization: Bearer"),
    ("x-api-key", "x-api-key"),
    ("x-goog-api-key", "x-goog-api-key"),
];

pub struct ProviderForm {
    p: Provider,
    /// An existing provider: its id cannot change.
    edit: bool,
    saving: Option<Slot<Result<(), String>>>,
    error: String,
}

impl ProviderForm {
    pub fn add() -> Self {
        Self {
            p: Provider {
                factory: true,
                probe_auth: "bearer".into(),
                ..Default::default()
            },
            edit: false,
            saving: None,
            error: String::new(),
        }
    }

    pub fn edit(p: Provider) -> Self {
        Self {
            p,
            edit: true,
            ..Self::add()
        }
    }

    fn request(&self) -> Provider {
        let mut p = self.p.clone();
        if p.name.trim().is_empty() {
            p.name = p.id.clone();
        }
        p
    }

    /// The footer, and whether it can be saved.
    fn says(&self, view: &VaultView) -> (String, bool) {
        if self.p.id.trim().is_empty() {
            return ("Give the provider an id.".into(), false);
        }
        let same = view.providers.iter().find(|x| x.id == self.p.id);
        match same {
            Some(x) if !self.edit => (format!("Replaces the settings of {}.", x.name), true),
            _ => (String::new(), true),
        }
    }

    /// True when the dialog is done.
    pub fn show(&mut self, ctx: &egui::Context, model: &Model, view: &VaultView) -> bool {
        let done = self.saving.as_ref().and_then(|s| s.lock().unwrap().take());
        match done {
            Some(Ok(())) => return true,
            Some(Err(e)) => {
                self.error = e;
                self.saving = None;
            }
            None => {}
        }
        let saving = self.saving.is_some();
        let act = Dialog::new("vault_provider", icons::PLUGS_CONNECTED, "Provider")
            .locked(saving)
            .show(ctx, |d| {
                let opened = d.opened;
                d.body(|ui| ui.add_enabled_ui(!saving, |ui| self.body(ui, opened)));
                let (say, ready) = self.says(view);
                d.foot(
                    Foot::new("Save provider")
                        .icon(icons::FLOPPY_DISK)
                        .say(say)
                        .error(self.error.clone())
                        .ready(ready)
                        .busy(saving),
                )
            });
        match act {
            Act::Go => {
                self.error.clear();
                let slot: Slot<Result<(), String>> = Arc::default();
                let (p, s2, ctx2) = (self.request(), slot.clone(), ctx.clone());
                model.act(move |m| async move {
                    let r = v::save_provider(m.core(), &p).await;
                    *s2.lock().unwrap() = Some(r.map_err(|e| format!("{e:#}")));
                    ctx2.request_repaint();
                    Ok(None)
                });
                self.saving = Some(slot);
                false
            }
            Act::Close => !saving,
            _ => false,
        }
    }

    fn body(&mut self, ui: &mut egui::Ui, opened: bool) {
        let (p, edit) = (&mut self.p, self.edit);
        field::row(ui, 200.0, 2, |ui, i| match i {
            0 if edit => {
                Field::new("Id").mono().read_only(ui, &p.id);
            }
            0 => {
                Field::new("Id")
                    .mono()
                    .hint("slug")
                    .focus(opened)
                    .text(ui, &mut p.id);
            }
            _ => {
                Field::new("Name")
                    .optional()
                    .hint("Same as the id")
                    .text(ui, &mut p.name);
            }
        });
        Field::new("Key variable")
            .mono()
            .hint("EXAMPLE_API_KEY")
            .text(ui, &mut p.env);
        field::row(ui, 200.0, 2, |ui, i| {
            let (label, value) = match i {
                0 => ("Default model", &mut p.default_model),
                _ => ("Fast model", &mut p.fast_model),
            };
            Field::new(label).mono().text(ui, value);
        });
        Field::new("Other models").tags(ui, &mut p.models, Sep::Comma);
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            field::row(ui, 220.0, 2, |ui, i| match i {
                0 => {
                    Field::new("Test address")
                        .mono()
                        .hint("https://…/v1/models")
                        .text(ui, &mut p.probe_url);
                }
                _ => {
                    // No header stored is sent as a bearer token.
                    let other = if p.probe_auth.is_empty() {
                        AUTH[0].1.to_string()
                    } else {
                        p.probe_auth.clone()
                    };
                    Field::new("Key header")
                        .fallback(other)
                        .select(ui, &mut p.probe_auth, &AUTH);
                }
            });
            let c = theme::palette(ui.ctx()).muted;
            help_line(
                ui,
                "A free request that checks a key, such as a models list.",
                c,
            );
        });
        Field::new("Allow factory work")
            .help("Dispatches and workflows may use this provider.")
            .switch(ui, &mut p.factory);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_and_save_changes_nothing() {
        let p = Provider {
            id: "acme".into(),
            name: "Acme".into(),
            env: "ACME_KEY".into(),
            models: vec!["a".into(), "b/c".into()],
            probe_auth: "x-custom".into(),
            created_at: 5,
            ..Default::default()
        };
        let mut f = ProviderForm::edit(p.clone());
        // Drawing it changes nothing either, an unknown header included.
        let ctx = egui::Context::default();
        for _ in 0..3 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| f.body(ui, false));
            out.textures_delta.clear();
        }
        assert_eq!(f.request(), p);
    }

    #[test]
    fn a_blank_name_is_the_id_and_a_typed_one_leaves_the_id_open() {
        let mut f = ProviderForm::add();
        let view = VaultView::default();
        assert_eq!(f.says(&view), ("Give the provider an id.".into(), false));
        f.p.id = "acme".into();
        assert_eq!(f.request().name, "acme");
        assert!(f.request().factory && f.request().probe_auth == "bearer");
        f.p.name = "Acme".into();
        assert!(!f.edit, "typing a name used to lock the id");
        let view = VaultView {
            providers: vec![f.request()],
            ..view
        };
        assert_eq!(
            f.says(&view),
            ("Replaces the settings of Acme.".into(), true)
        );
    }
}
