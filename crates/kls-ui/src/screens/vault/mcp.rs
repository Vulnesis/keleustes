//! MCP secret bindings (#26): a vault env secret bound to the (server, key)
//! it feeds on the host. Only names are shown or stored; a dispatch that
//! picks a binding gets the value in its `VaultGrant.mcp` at send time.

use super::table::{self, Col};
use crate::fmt;
use crate::icons;
use crate::kit;
use crate::kit::dialog::{Act, Dialog, Foot};
use crate::kit::field::{self, Field};
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::theme;
use egui::RichText;
use kls_core::gateway::McpBinding;
use kls_core::sessions::start::{self, StoredBinding};
use kls_core::vault::{self as v, VaultView};

pub fn origin() -> kls_core::hosts::Origin {
    kls_core::hosts::Origin {
        actor: "owner".into(),
        surface: "vault/mcp".into(),
        ..Default::default()
    }
}

fn env_secrets(view: &VaultView) -> Vec<&str> {
    view.secrets
        .iter()
        .filter(|s| s.provider == v::ENV_PROVIDER)
        .map(|s| s.env.as_str())
        .collect()
}

pub struct McpTab {
    data: Loader<Vec<StoredBinding>>,
    form: Option<BindForm>,
}

impl McpTab {
    pub fn new(model: &Model) -> Self {
        Self {
            data: Loader::new(model, &["vault."], |core| async move {
                start::mcp_bindings(&core).await
            }),
            form: None,
        }
    }

    /// The table; gives a binding to remove once that is confirmed.
    pub fn ui(&mut self, ui: &mut egui::Ui, view: &VaultView) -> Option<McpBinding> {
        let p = theme::palette(ui.ctx());
        let env = env_secrets(view);
        ui.horizontal_wrapped(|ui| {
            if kit::ghost_button(ui, &icons::label(icons::LINK, "Bind a secret")).clicked() {
                self.form = Some(BindForm::default());
            }
            let note = if env.is_empty() {
                NO_ENV
            } else {
                "An env secret sent to an MCP server on the host"
            };
            ui.label(RichText::new(note).size(13.0).color(p.muted));
        });
        ui.add_space(10.0);
        let rows = match self.data.get() {
            None => {
                ui.spinner();
                return None;
            }
            Some(Err(e)) => {
                ui.colored_label(p.red, e);
                return None;
            }
            Some(Ok(rows)) => rows,
        };
        if rows.is_empty() {
            kit::empty(ui, icons::PLUG, "No bindings");
            return None;
        }
        let mut unbind = None;
        let cols = [
            Col("Server:key", 180.0, 1.0),
            Col("Secret", 220.0, 1.0),
            Col("Bound", 300.0, 1.0),
            Col("", 90.0, 0.0),
        ];
        let size = (rows.len(), table::LINE);
        table::show(ui, "vault_mcp", &cols, size, None, |ui, i, c| {
            let (s, b) = (&rows[i], &rows[i].binding);
            match c {
                0 => {
                    let at = format!("{}:{}", b.server, b.key);
                    ui.add(egui::Label::new(kit::mono(&at, 12.5, p.text)).truncate());
                }
                1 => {
                    if !env.iter().any(|e| e.eq_ignore_ascii_case(&b.secret)) {
                        let t = icons::label(icons::WARNING, "Gone");
                        table::say(ui, RichText::new(t).color(p.amber))
                            .on_hover_text("No such env secret: nothing is sent");
                    }
                    ui.add(egui::Label::new(kit::mono(&b.secret, 12.5, p.text)).truncate());
                }
                2 => {
                    let from = if s.surface.is_empty() {
                        &s.by
                    } else {
                        &s.surface
                    };
                    let text = format!("{} · {from}", fmt::when(s.at));
                    table::say(ui, RichText::new(text).color(p.muted))
                        .on_hover_text(format!("by {} from {}", s.by, s.surface));
                }
                _ => table::actions(ui, |ui| {
                    if kit::link(ui, "Unbind", p.red).clicked() {
                        unbind = Some(b.clone());
                    }
                }),
            }
        });
        unbind
    }

    pub fn dialog(&mut self, ctx: &egui::Context, model: &Model, view: &VaultView) {
        let held = match self.data.get() {
            Some(Ok(rows)) => rows,
            _ => Vec::new(),
        };
        if let Some(f) = &mut self.form
            && f.show(ctx, model, view, &held)
        {
            self.form = None;
        }
    }
}

const NO_ENV: &str = "No env secrets yet. Add one with Add key, as an env var.";

#[derive(Default)]
struct BindForm {
    server: String,
    key: String,
    secret: String,
}

impl BindForm {
    fn request(&self) -> McpBinding {
        McpBinding {
            server: self.server.trim().into(),
            key: self.key.trim().into(),
            secret: self.secret.clone(),
        }
    }

    /// The footer, and whether it can be bound.
    fn says(&self, held: &[StoredBinding]) -> (String, bool) {
        let b = self.request();
        if b.server.is_empty() || b.key.is_empty() || b.secret.is_empty() {
            return ("Fill in all three".into(), false);
        }
        if let Err(why) = start::check_binding(&b) {
            return (why, false);
        }
        let old = held
            .iter()
            .map(|s| &s.binding)
            .find(|x| x.server == b.server && x.key == b.key && x.secret != b.secret);
        let mut say = format!("{} feeds {}:{}", b.secret, b.server, b.key);
        if let Some(old) = old {
            say.push_str(&format!(", in place of {}", old.secret));
        }
        (say, true)
    }

    /// True when the dialog is done.
    fn show(
        &mut self,
        ctx: &egui::Context,
        model: &Model,
        view: &VaultView,
        held: &[StoredBinding],
    ) -> bool {
        let act = Dialog::new("vault_mcp_bind", icons::LINK, "Bind an MCP secret").show(ctx, |d| {
            let opened = d.opened;
            d.body(|ui| {
                field::row(ui, 200.0, 2, |ui, i| {
                    let (label, hint, value) = match i {
                        0 => ("MCP server", "github", &mut self.server),
                        _ => ("Key it reads", "token", &mut self.key),
                    };
                    Field::new(label)
                        .mono()
                        .hint(hint)
                        .focus(opened && i == 0)
                        .text(ui, value);
                });
                let env = env_secrets(view);
                let options: Vec<(&str, &str)> = env.iter().map(|e| (*e, *e)).collect();
                Field::new("Env secret")
                    .hint("Choose a secret")
                    .fallback(self.secret.clone())
                    .help("Only env secrets from the vault are listed. The value is sent when a session that picks this binding starts.")
                    .disabled_if(env.is_empty(), NO_ENV)
                    .select(ui, &mut self.secret, &options);
            });
            let (say, ready) = self.says(held);
            d.foot(Foot::new("Bind").icon(icons::LINK).say(say).ready(ready))
        });
        if act == Act::Go {
            let b = self.request();
            model.act(move |m| async move {
                start::mcp_bind(m.core(), b, &origin()).await?;
                Ok(Some(Notice::Info("Bound".into())))
            });
        }
        matches!(act, Act::Go | Act::Close)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_is_missing_wrong_or_bound() {
        let mut f = BindForm::default();
        assert_eq!(f.says(&[]), ("Fill in all three".into(), false));
        f.server = " git hub ".into();
        (f.key, f.secret) = (" token ".into(), "GITHUB_TOKEN".into());
        let (why, ok) = f.says(&[]);
        assert!(!ok && why.contains("not an MCP server name"), "{why}");
        f.server = " github ".into();
        assert_eq!(
            f.says(&[]),
            ("GITHUB_TOKEN feeds github:token".into(), true)
        );
        let b = f.request();
        assert_eq!(
            (b.server.as_str(), b.key.as_str(), b.secret.as_str()),
            ("github", "token", "GITHUB_TOKEN")
        );
        let mut old = b;
        old.secret = "OLD".into();
        let held = [StoredBinding {
            binding: old,
            by: String::new(),
            surface: String::new(),
            at: 0,
        }];
        assert!(f.says(&held).0.ends_with("in place of OLD"));
        assert_eq!(origin().surface, "vault/mcp");
    }
}
