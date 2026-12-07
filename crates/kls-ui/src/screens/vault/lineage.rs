//! A key's versions, and rolling back to one that is still sealed.

use super::{Slot, key_head};
use crate::fmt;
use crate::icons;
use crate::kit;
use crate::kit::dialog::{Act, Dialog, Foot};
use crate::kit::field::help_line;
use crate::model::{Model, Notice};
use crate::theme;
use egui::{Align, Layout};
use kls_core::vault::{SecretMeta, SecretVersion, lineage};

type Versions = Result<Vec<SecretVersion>, String>;

pub struct History {
    key: SecretMeta,
    versions: Slot<Versions>,
}

fn in_grace(x: &SecretVersion, now: i64) -> bool {
    x.sealed && x.grace_until.is_some_and(|g| g > now)
}

/// The version a roll back restores: the newest still in grace, which is
/// not always the one before.
fn target(vs: &[SecretVersion], now: i64) -> Option<&SecretVersion> {
    lineage::can_roll_back(vs, now)
        .then(|| vs.iter().find(|x| in_grace(x, now)))
        .flatten()
}

/// The footer: what a roll back does, or why there is none.
fn says(vs: &[SecretVersion], now: i64) -> String {
    match target(vs, now) {
        Some(x) => format!(
            "Saves the value of v{} as a new version. Possible until {}.",
            x.version,
            x.grace_until.map(fmt::when).unwrap_or_default()
        ),
        None if vs.len() < 2 => "No earlier version to restore.".into(),
        None => "Earlier values were shredded and cannot be restored.".into(),
    }
}

impl History {
    pub fn new(key: SecretMeta, model: &Model) -> Self {
        let versions: Slot<Versions> = Default::default();
        let (s2, id) = (versions.clone(), key.id.clone());
        model.act(move |m| async move {
            let r = lineage::versions(m.core(), &id)
                .await
                .map_err(|e| format!("{e:#}"));
            *s2.lock().unwrap() = Some(r);
            Ok(None)
        });
        Self { key, versions }
    }

    /// True when the dialog is done.
    pub fn show(&mut self, ctx: &egui::Context, model: &Model) -> bool {
        let now = kls_store::now_ms();
        let got = self.versions.lock().unwrap().clone();
        let act = Dialog::new(
            "vault_history",
            icons::ARROW_COUNTER_CLOCKWISE,
            "Key history",
        )
        .show(ctx, |d| {
            d.body(|ui| {
                key_head(ui, &self.key);
                match &got {
                    None => {
                        ui.spinner();
                        ui.ctx()
                            .request_repaint_after(std::time::Duration::from_millis(100));
                    }
                    Some(Err(e)) => {
                        let p = theme::palette(ui.ctx());
                        ui.colored_label(p.red, e);
                    }
                    Some(Ok(vs)) if vs.is_empty() => {
                        ui.weak("No versions recorded");
                    }
                    Some(Ok(vs)) => {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for x in vs {
                            version(ui, x, now);
                        }
                    }
                }
            });
            let Some(Ok(vs)) = &got else {
                return d.foot(Foot::new("").cancel("Close"));
            };
            // Not gold: looking is what this dialog is for.
            match target(vs, now) {
                Some(x) => {
                    let verb = icons::label(
                        icons::ARROW_U_UP_LEFT,
                        &format!("Roll back to v{}", x.version),
                    );
                    d.foot(Foot::new("").also(&verb).say(says(vs, now)))
                }
                None => d.foot(
                    Foot::new("Roll back")
                        .icon(icons::ARROW_U_UP_LEFT)
                        .ready(false)
                        .say(says(vs, now))
                        .cancel("Close"),
                ),
            }
        });
        if act == Act::Also {
            let id = self.key.id.clone();
            model.act(move |m| async move {
                let r = lineage::rollback(m.core(), &id).await?;
                Ok(Some(Notice::Info(format!(
                    "Earlier value restored as v{}",
                    r.version
                ))))
            });
        }
        matches!(act, Act::Also | Act::Close)
    }
}

/// When it was made, by whom, and how it ended.
fn notes(x: &SecretVersion, now: i64) -> String {
    let mut s = format!("Added {}", fmt::when(x.created_at));
    if !x.origin.is_empty() {
        s.push_str(&format!(" · {}", x.origin));
    }
    if let Some(r) = x.retired_at {
        s.push_str(&format!("\nRetired {}", fmt::when(r)));
    }
    if in_grace(x, now) {
        let until = x.grace_until.map(fmt::when).unwrap_or_default();
        s.push_str(&format!(" · sealed until {until}"));
    }
    if !x.remote_id.is_empty() {
        s.push_str(&format!("\nProvider's id {}", x.remote_id));
    }
    s
}

fn version(ui: &mut egui::Ui, x: &SecretVersion, now: i64) {
    let p = theme::palette(ui.ctx());
    ui.add_space(12.0);
    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
        let (icon, word, c) = if x.retired_at.is_none() {
            (icons::CHECK, "Live", p.green)
        } else if in_grace(x, now) {
            (icons::HOURGLASS, "In grace", p.amber)
        } else {
            (icons::TRASH, "Shredded", p.muted)
        };
        kit::chip(ui, &icons::label(icon, word), c);
        ui.with_layout(Layout::left_to_right(Align::Min), |ui| {
            let v = kit::mono(&format!("v{}", x.version), 13.0, p.text);
            kit::fixed(ui, 32.0, egui::Label::new(v));
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.label(kit::mono(&x.fingerprint, 13.0, p.text))
                    .on_hover_text("The first 16 hex digits of the value's SHA-256");
                help_line(ui, &notes(x, now), p.muted);
            });
        });
    });
    ui.add_space(12.0);
    kit::hline_full(ui, p.line);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(version: i64, grace_until: Option<i64>) -> SecretVersion {
        SecretVersion {
            version,
            grace_until,
            sealed: grace_until.is_some(),
            retired_at: (version < 4).then_some(5),
            ..Default::default()
        }
    }

    #[test]
    fn rolls_back_to_the_newest_version_in_grace() {
        // v3 was replaced without a grace, so v2 is what can come back.
        let vs = [v(4, None), v(3, None), v(2, Some(200)), v(1, Some(150))];
        assert_eq!(target(&vs, 100).unwrap().version, 2);
        assert!(says(&vs, 100).starts_with("Saves the value of v2 as a new version"));
        assert!(target(&vs, 300).is_none(), "the grace ended");
        assert!(says(&vs, 300).contains("shredded"));
        assert_eq!(says(&vs[..1], 100), "No earlier version to restore.");
    }

    #[test]
    fn notes_keep_origin_dates_grace_and_remote_id() {
        let x = SecretVersion {
            origin: "auto-rotate".into(),
            remote_id: "hash-1".into(),
            ..v(2, Some(200))
        };
        let n = notes(&x, 100);
        for part in ["Added", "auto-rotate", "Retired", "sealed until", "hash-1"] {
            assert!(n.contains(part), "{part}: {n}");
        }
        assert!(!notes(&x, 300).contains("sealed"));
    }
}
