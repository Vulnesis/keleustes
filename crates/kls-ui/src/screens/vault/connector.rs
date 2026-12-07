//! Add a connector secret, or replace its value. The fields come from
//! `connectors::KINDS` and are checked by the same `encode` a save runs.

use super::{SaveResult, Slot};
use crate::icons;
use crate::kit::dialog::{Act, Dialog, Foot};
use crate::kit::field::{self, Field};
use crate::model::{Model, Notice};
use crate::theme;
use kls_core::Core;
use kls_core::vault::SecretString;
use kls_core::vault::connectors::{self, Connector, ConnectorKind};
use std::sync::Arc;

type Fields = Vec<(String, SecretString)>;

/// Typed values move into zeroizing buffers on Save; a failed save asks for
/// them again.
pub struct ConnectorForm {
    /// The connector whose value is replaced.
    replace: Option<Connector>,
    kind: String,
    name: String,
    label: String,
    /// One (field, typed value) per field of the kind.
    fields: Vec<(String, String)>,
    saving: Option<Slot<SaveResult>>,
    error: String,
    /// The boxes that held values, to clear their undo history.
    boxes: Vec<egui::Id>,
}

/// What a save does, beside the values.
#[derive(Clone, Debug, PartialEq)]
enum Save {
    Replace {
        id: String,
    },
    Put {
        kind: String,
        name: String,
        label: String,
    },
}

impl Save {
    async fn run(self, core: &Core, fields: &Fields) -> anyhow::Result<()> {
        match self {
            Save::Replace { id } => connectors::replace(core, &id, fields).await?,
            Save::Put { kind, name, label } => {
                connectors::put(core, &kind, &name, &label, fields, "vault").await?
            }
        };
        Ok(())
    }
}

/// A field's name in words.
fn word(name: &str) -> String {
    match name {
        "url" => "Address".into(),
        "apiToken" => "API token".into(),
        // signingSecret: "Signing secret"
        _ => {
            let mut s = String::new();
            for (i, c) in name.chars().enumerate() {
                match c {
                    c if i == 0 => s.extend(c.to_uppercase()),
                    c if c.is_uppercase() => {
                        s.push(' ');
                        s.extend(c.to_lowercase());
                    }
                    c => s.push(c),
                }
            }
            s
        }
    }
}

fn plain(name: &str) -> bool {
    matches!(name, "email" | "username")
}

fn empty_fields(k: Option<&ConnectorKind>) -> Vec<(String, String)> {
    k.map(|k| {
        k.fields
            .iter()
            .chain(k.optional)
            .map(|f| (f.to_string(), String::new()))
            .collect()
    })
    .unwrap_or_default()
}

impl ConnectorForm {
    pub fn add(kind: &str) -> Self {
        Self {
            replace: None,
            kind: kind.into(),
            name: String::new(),
            label: String::new(),
            fields: empty_fields(connectors::kind(kind)),
            saving: None,
            error: String::new(),
            boxes: Vec::new(),
        }
    }

    pub fn replace(c: Connector) -> Self {
        Self {
            replace: Some(c.clone()),
            ..Self::add(&c.kind)
        }
    }

    /// The core check of what is typed, or `None` when it would save.
    fn rule(&self) -> Option<String> {
        let fields: Fields = self
            .fields
            .iter()
            .map(|(k, v)| (k.clone(), SecretString::new(v.as_str())))
            .collect();
        connectors::encode(&self.kind, &fields).err()
    }

    /// What is wrong with one field that has been filled in.
    fn field_error(&self, i: usize) -> String {
        let (name, value) = &self.fields[i];
        if value.trim().is_empty() {
            return String::new();
        }
        // Alone, so the rest of the form being empty is not its fault.
        let one = [(name.clone(), SecretString::new(value.as_str()))];
        let why = connectors::encode(&self.kind, &one)
            .err()
            .unwrap_or_default();
        match name.as_str() {
            _ if why.starts_with("fill in") => String::new(),
            "url" if why.contains("https") => "Use a full https:// address with no spaces.".into(),
            "email" if why.contains("address") => "Use an email address.".into(),
            _ => why.replace(name.as_str(), &word(name)),
        }
    }

    fn name_error(&self) -> &'static str {
        if !self.name.trim().is_empty() && connectors::slot(&self.name).is_empty() {
            "Use letters and digits."
        } else {
            ""
        }
    }

    /// The connector a save would replace: the same kind and name.
    fn taken<'a>(&self, held: &'a [Connector]) -> Option<&'a Connector> {
        let name = match self.name.trim() {
            "" => &self.kind,
            n => n,
        };
        let slot = connectors::slot(name);
        held.iter()
            .find(|c| self.replace.is_none() && c.kind == self.kind && c.name == slot)
    }

    /// The footer, and whether it can be saved.
    fn says(&self, held: &[Connector]) -> (String, bool) {
        let Some(k) = connectors::kind(&self.kind) else {
            return ("Choose what it connects to.".into(), false);
        };
        let blank = |f: &str| {
            self.fields
                .iter()
                .any(|(n, v)| n == f && v.trim().is_empty())
        };
        let left = k.fields.iter().filter(|f| blank(f)).count();
        if left > 0 {
            let s = if left == 1 { "" } else { "s" };
            return (format!("{left} field{s} left"), false);
        }
        if k.fields.is_empty() && k.optional.iter().all(|f| blank(f)) {
            let names: Vec<String> = k.optional.iter().map(|f| word(f).to_lowercase()).collect();
            return (format!("Fill in the {}.", names.join(" or the ")), false);
        }
        let bad = (0..self.fields.len()).find(|i| !self.field_error(*i).is_empty());
        if let Some(i) = bad {
            let name = word(&self.fields[i].0).to_lowercase();
            return (format!("Check the {name}."), false);
        }
        if let Some(why) = self.rule() {
            return (why, false);
        }
        if !self.name_error().is_empty() {
            return ("Check the name.".into(), false);
        }
        let say = match self.taken(held) {
            Some(c) => format!(
                "Replaces {} {}, which is in the vault",
                c.kind_label, c.name
            ),
            None => "Sealed when saved, and never granted to a node".into(),
        };
        (say, true)
    }

    fn request(&self) -> Save {
        match &self.replace {
            Some(c) => Save::Replace {
                id: c.meta.id.clone(),
            },
            None => Save::Put {
                kind: self.kind.clone(),
                name: self.name.clone(),
                label: self.label.clone(),
            },
        }
    }

    fn forget(&mut self, ctx: &egui::Context) {
        for id in self.boxes.drain(..) {
            field::forget(ctx, id);
        }
    }

    /// True when the dialog is done.
    pub fn show(&mut self, ctx: &egui::Context, model: &Model, held: &[Connector]) -> bool {
        let done = self.saving.as_ref().and_then(|s| s.lock().unwrap().take());
        match done {
            Some(Ok(())) => {
                self.forget(ctx);
                return true;
            }
            Some(Err((e, _))) => {
                self.error = format!("{e}. Enter the values again.");
                self.saving = None;
            }
            None => {}
        }
        let saving = self.saving.is_some();
        let (icon, title, verb) = match self.replace {
            Some(_) => (icons::ARROWS_CLOCKWISE, "Replace value", "Replace value"),
            None => (icons::PLUGS_CONNECTED, "Add connector", "Save connector"),
        };
        let act = Dialog::new("vault_connector", icon, title)
            .locked(saving)
            .show(ctx, |d| {
                d.body(|ui| ui.add_enabled_ui(!saving, |ui| self.body(ui)));
                let (say, ready) = self.says(held);
                d.foot(
                    Foot::new(verb)
                        .icon(icons::FLOPPY_DISK)
                        .say(say)
                        .error(self.error.clone())
                        .ready(ready)
                        .busy(saving),
                )
            });
        match act {
            Act::Go => {
                self.start_save(ctx, model);
                false
            }
            Act::Close if !saving => {
                self.forget(ctx);
                true
            }
            _ => false,
        }
    }

    fn start_save(&mut self, ctx: &egui::Context, model: &Model) {
        self.error.clear();
        let save = self.request();
        // The typed values move into zeroizing buffers now.
        let fields: Fields = self
            .fields
            .iter_mut()
            .map(|(k, v)| (k.clone(), SecretString::new(std::mem::take(v))))
            .collect();
        self.forget(ctx);
        let slot: Slot<SaveResult> = Arc::default();
        let (s2, ctx2, m) = (slot.clone(), ctx.clone(), model.clone());
        model.rt.spawn(async move {
            let out = match save.run(m.core(), &fields).await {
                Ok(()) => {
                    m.notify(Notice::Info("Saved".into()));
                    Ok(())
                }
                Err(e) => Err((format!("{e:#}"), None)),
            };
            *s2.lock().unwrap() = Some(out);
            ctx2.request_repaint();
        });
        self.saving = Some(slot);
    }

    fn body(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui.ctx());
        if let Some(c) = &self.replace {
            super::name_head(
                ui,
                super::connector_title(c),
                &format!("{} · {}", c.kind_label, c.name),
            );
            field::help_line(
                ui,
                "The new value replaces the whole secret, so fill in every field you still need.",
                p.muted,
            );
        } else {
            let kinds = connectors::KINDS.map(|k| (k.id, k.label));
            let out = Field::new("Connects to").select(ui, &mut self.kind, &kinds);
            if out.changed() {
                self.fields = empty_fields(connectors::kind(&self.kind));
                self.error.clear();
                self.forget(ui.ctx());
            }
            let hint = connectors::slot(&self.kind);
            let error = self.name_error();
            field::row(ui, 200.0, 2, |ui, i| match i {
                0 => {
                    Field::new("Name")
                        .hint("ops")
                        .help(format!("Blank files it as {hint}."))
                        .error(error)
                        .text(ui, &mut self.name);
                }
                _ => {
                    Field::new("Label").optional().text(ui, &mut self.label);
                }
            });
        }
        let required = connectors::kind(&self.kind).map_or(&[][..], |k| k.fields);
        for i in 0..self.fields.len() {
            let error = self.field_error(i);
            let (name, value) = &mut self.fields[i];
            let label = word(name);
            let mut f = Field::new(&label).error(error);
            // Of a kind with nothing required, at least one is needed.
            if !required.is_empty() && !required.contains(&name.as_str()) {
                f = f.optional();
            }
            match name.as_str() {
                "url" => f = f.hint("https://"),
                "appToken" => f = f.help("For Socket Mode, to take replies."),
                "securityToken" => {
                    f = f.help("Of the outgoing webhook that sends replies.");
                }
                "botToken" if required.is_empty() => {
                    f = f.help("Takes replies. Use the address, a bot token or both.");
                }
                _ => {}
            }
            if plain(name) {
                f.text(ui, value);
            } else {
                let id = f.secret(ui, value).id;
                if !self.boxes.contains(&id) {
                    self.boxes.push(id);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(f: &mut ConnectorForm, name: &str, value: &str) {
        f.fields.iter_mut().find(|(n, _)| n == name).unwrap().1 = value.into();
    }

    #[test]
    fn every_field_of_every_kind_is_offered() {
        for k in &connectors::KINDS {
            let f = ConnectorForm::add(k.id);
            let names: Vec<&str> = f.fields.iter().map(|(n, _)| n.as_str()).collect();
            let all: Vec<&str> = k.fields.iter().chain(k.optional).copied().collect();
            assert_eq!(names, all, "{}", k.id);
            assert!(!f.says(&[]).1, "{} empty", k.id);
        }
        assert!(!ConnectorForm::add("nope").says(&[]).1);
    }

    #[test]
    fn checks_like_the_save_and_says_what_is_left() {
        let mut f = ConnectorForm::add("webhook");
        assert_eq!(f.says(&[]).0, "2 fields left");
        set(&mut f, "url", "http://hooks.example.com/abc");
        assert!(f.field_error(0).contains("https://"));
        set(&mut f, "signingSecret", "whsec-0123456789");
        assert_eq!(f.says(&[]), ("Check the address.".into(), false));
        set(&mut f, "url", "https://hooks.example.com/abc");
        assert!(f.rule().is_none(), "the optional field may stay empty");
        let (say, ok) = f.says(&[]);
        assert!(ok && say.starts_with("Sealed"), "{say}");

        let mut f = ConnectorForm::add("jira");
        set(&mut f, "email", "nobody");
        assert_eq!(f.field_error(0), "Use an email address.");
    }

    #[test]
    fn discord_needs_an_address_or_a_bot_token() {
        let mut f = ConnectorForm::add("discord");
        assert_eq!(
            f.says(&[]),
            ("Fill in the address or the bot token.".into(), false)
        );
        set(&mut f, "botToken", "bot-0123456789");
        assert!(f.says(&[]).1);
        let mut f = ConnectorForm::add("discord");
        set(&mut f, "url", "https://discord.com/api/webhooks/1/a");
        assert!(f.says(&[]).1);
    }

    #[test]
    fn a_save_sends_the_same_request_as_before() {
        let mut f = ConnectorForm::add("slack");
        (f.name, f.label) = ("ops room".into(), "Ops".into());
        assert_eq!(
            f.request(),
            Save::Put {
                kind: "slack".into(),
                name: "ops room".into(),
                label: "Ops".into()
            }
        );
        let held = Connector {
            kind: "slack".into(),
            kind_label: "Slack".into(),
            name: "OPS_ROOM".into(),
            meta: kls_core::vault::SecretMeta {
                id: "c1".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        set(&mut f, "botToken", "xoxb-0123456789");
        assert!(
            f.says(std::slice::from_ref(&held))
                .0
                .starts_with("Replaces")
        );
        let f = ConnectorForm::replace(held);
        assert_eq!(f.request(), Save::Replace { id: "c1".into() });
    }

    #[test]
    fn field_names_in_words() {
        assert_eq!(word("url"), "Address");
        assert_eq!(word("apiToken"), "API token");
        assert_eq!(word("secretAccessKey"), "Secret access key");
        assert_eq!(word("username"), "Username");
    }
}
