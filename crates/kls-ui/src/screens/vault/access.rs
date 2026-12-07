//! Expiry and nodes of one key, and the parts the Add key dialog shares.
//! The key's value is untouched.

use super::{DAY_MS, key_head};
use crate::fmt;
use crate::icons;
use crate::kit::dialog::{Act, Dialog, Foot};
use crate::kit::field::{Field, Num};
use crate::model::{Model, Notice};
use kls_core::Core;
use kls_core::vault::{self as v, SecretMeta, VaultView, lineage};

/// A node a key can be limited to.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeName {
    pub id: String,
    pub name: String,
    pub revoked: bool,
}

pub fn nodes_of(model: &Model) -> Vec<NodeName> {
    model
        .snapshot()
        .nodes
        .iter()
        .map(|n| NodeName {
            id: n.id.clone(),
            name: n.name.clone(),
            revoked: n.revoked_at.is_some(),
        })
        .collect()
}

pub fn node_name(id: &str, all: &[NodeName]) -> String {
    match all.iter().find(|n| n.id == id) {
        Some(n) if n.revoked => format!("{} (revoked)", n.name),
        Some(n) => n.name.clone(),
        None => format!("{id} (gone)"),
    }
}

/// The joined nodes, then any chosen one that is no longer joined.
fn node_options(chosen: &[String], all: &[NodeName]) -> Vec<(String, String)> {
    let joined = |id: &str| all.iter().any(|n| n.id == id && !n.revoked);
    let gone = chosen.iter().filter(|id| !joined(id));
    all.iter()
        .filter(|n| !n.revoked)
        .map(|n| &n.id)
        .chain(gone)
        .map(|id| (id.clone(), node_name(id, all)))
        .collect()
}

pub fn node_field(ui: &mut egui::Ui, chosen: &mut Vec<String>, all: &[NodeName]) {
    let options = node_options(chosen, all);
    let f = Field::new("Nodes");
    if options.is_empty() {
        f.help("No nodes have joined yet.")
            .read_only(ui, "Every node");
        return;
    }
    let options: Vec<(&str, &str)> = options
        .iter()
        .map(|(id, n)| (id.as_str(), n.as_str()))
        .collect();
    f.help("None ticked means every node.")
        .choices(ui, chosen, &options);
}

/// "Granted to every node", "Granted to 2 of 3 nodes".
pub fn granted_to(provider: &str, chosen: &[String], all: &[NodeName]) -> String {
    if v::is_management_provider(provider) {
        return "Never granted to a node".into();
    }
    if chosen.is_empty() {
        return "Granted to every node".into();
    }
    let joined = all.iter().filter(|n| !n.revoked);
    let total = joined.clone().count();
    match joined.filter(|n| chosen.contains(&n.id)).count() {
        0 => "Granted to no node that is joined".into(),
        n => format!(
            "Granted to {n} of {total} {}",
            if total == 1 { "node" } else { "nodes" }
        ),
    }
}

/// "Never", "In 6 days", "In 5 hours", "Expired".
pub fn expires(at: Option<i64>, now: i64) -> String {
    let unit = |n: i64, u: &str| format!("In {n} {u}{}", if n == 1 { "" } else { "s" });
    match at {
        None => "Never".into(),
        Some(e) if e <= now => "Expired".into(),
        Some(e) if e - now < DAY_MS => unit((e - now + 3_599_999) / 3_600_000, "hour"),
        Some(e) => unit((e - now + DAY_MS - 1) / DAY_MS, "day"),
    }
}

/// The expiry choice. The stored one is kept to the millisecond until
/// another is picked: no preset stands for "6 days left".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expiry {
    Stored,
    /// Days from now; 0 is never.
    Days(i64),
}

/// What a save writes.
#[derive(Clone, Debug, PartialEq)]
struct Plan {
    /// `None` keeps the expiry the key has.
    expiry: Option<Option<i64>>,
    nodes: Vec<String>,
    /// Days between rotations (0: off), where the provider can mint keys.
    rotate: Option<i64>,
}

impl Plan {
    async fn save(&self, core: &Core, id: &str) -> anyhow::Result<()> {
        let at = match self.expiry {
            Some(at) => at,
            None => {
                core.store()
                    .vault_secret_meta(id)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("no such key"))?
                    .expires_at
            }
        };
        v::set_secret_scope(core, id, at, &self.nodes).await?;
        if let Some(days) = self.rotate {
            lineage::set_rotation(core, id, days).await?;
        }
        Ok(())
    }
}

const ROTATE: Num<'static> = Num {
    min: 1.0,
    max: 365.0,
    step: 1.0,
    whole: true,
    blank: false,
    unit: "days",
};

pub struct AccessForm {
    key: SecretMeta,
    expiry: Expiry,
    /// A date, a date and time, 30d or 12h; overrides the choice.
    custom: String,
    nodes: Vec<String>,
    rotate: bool,
    rotate_days: String,
}

impl AccessForm {
    pub fn new(key: SecretMeta) -> Self {
        Self {
            expiry: match key.expires_at {
                Some(_) => Expiry::Stored,
                None => Expiry::Days(0),
            },
            custom: String::new(),
            nodes: key.nodes.clone(),
            rotate: key.rotate_every_days > 0,
            rotate_days: match key.rotate_every_days {
                n if n > 0 => n.to_string(),
                _ => "30".into(),
            },
            key,
        }
    }

    fn mintable(&self) -> bool {
        lineage::MINTABLE.contains(&self.key.provider.as_str())
    }

    fn date_error(&self, now: i64) -> String {
        match lineage::parse_expiry(&self.custom, now) {
            Ok(_) => String::new(),
            Err(e) => format!("{e:#}"),
        }
    }

    /// What to save, or what is wrong.
    fn plan(&self, now: i64) -> Result<Plan, &'static str> {
        let expiry = if !self.custom.trim().is_empty() {
            let at = lineage::parse_expiry(&self.custom, now).map_err(|_| "Check the date.")?;
            Some(at)
        } else {
            match self.expiry {
                Expiry::Stored => None,
                Expiry::Days(0) if self.key.expires_at.is_none() => None,
                Expiry::Days(0) => Some(None),
                Expiry::Days(d) => Some(Some(now + d * DAY_MS)),
            }
        };
        let rotate = match (self.mintable(), self.rotate) {
            (false, _) => None,
            (true, false) => Some(0),
            (true, true) => match ROTATE.read(&self.rotate_days) {
                Ok(Some(n)) => Some(n as i64),
                _ => return Err("Check the days between rotations."),
            },
        };
        Ok(Plan {
            expiry,
            nodes: self.nodes.clone(),
            rotate,
        })
    }

    /// True when the dialog is done.
    pub fn show(&mut self, ctx: &egui::Context, model: &Model, view: &VaultView) -> bool {
        let now = kls_store::now_ms();
        let all = nodes_of(model);
        let plan = self.plan(now);
        let act =
            Dialog::new("vault_access", icons::HARD_DRIVES, "Expiry and nodes").show(ctx, |d| {
                d.body(|ui| self.body(ui, view, &all, now));
                let say = match &plan {
                    Ok(_) => format!(
                        "{}. The key itself is unchanged.",
                        granted_to(&self.key.provider, &self.nodes, &all)
                    ),
                    Err(why) => why.to_string(),
                };
                d.foot(
                    Foot::new("Save")
                        .icon(icons::FLOPPY_DISK)
                        .say(say)
                        .ready(plan.is_ok()),
                )
            });
        match (act, plan) {
            (Act::Go, Ok(plan)) => {
                let id = self.key.id.clone();
                model.act(move |m| async move {
                    plan.save(m.core(), &id).await?;
                    Ok(Some(Notice::Info("Access saved".into())))
                });
                true
            }
            (Act::Close, _) => true,
            _ => false,
        }
    }

    fn body(&mut self, ui: &mut egui::Ui, view: &VaultView, all: &[NodeName], now: i64) {
        key_head(ui, &self.key);
        let stored = self.key.expires_at;
        let dated = !self.custom.trim().is_empty();
        let edited = stored.is_some() && self.expiry != Expiry::Stored;
        let help = match stored {
            Some(e) => format!(
                "It expires {}. That stays unless you pick another.",
                fmt::when(e)
            ),
            None => String::new(),
        };
        let out = Field::new("Expires in")
            .fallback(expires(stored, now))
            .changed(edited)
            .help(help)
            .disabled_if(dated, "The date below is used instead.")
            .segments(
                ui,
                &mut self.expiry,
                &[
                    (Expiry::Days(0), "Never"),
                    (Expiry::Days(1), "1 d"),
                    (Expiry::Days(7), "7 d"),
                    (Expiry::Days(30), "30 d"),
                    (Expiry::Days(90), "90 d"),
                    (Expiry::Days(365), "1 y"),
                ],
            );
        if out.undo {
            self.expiry = Expiry::Stored;
        }
        Field::new("Or on a date")
            .optional()
            .mono()
            .hint("2027-01-31")
            .help("Overrides the choice above. A date lasts to the end of that day, UTC. You can also write 2027-01-31 18:00, 30d or 12h.")
            .error(self.date_error(now))
            .text(ui, &mut self.custom);
        if self.mintable() {
            let slug = lineage::management_slug(&self.key.provider);
            let help = if view.secrets.iter().any(|s| s.provider == slug) {
                format!("Mints a new key with the management key filed under {slug}.")
            } else {
                format!("Needs a management key filed under {slug}. There is none yet.")
            };
            Field::new("Rotate automatically")
                .help(help)
                .switch(ui, &mut self.rotate);
            if self.rotate {
                Field::new("Days between rotations").width(220.0).number(
                    ui,
                    &mut self.rotate_days,
                    ROTATE,
                );
            }
        }
        node_field(ui, &mut self.nodes, all);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;

    fn key(provider: &str, expires_at: Option<i64>, rotate: i64) -> SecretMeta {
        SecretMeta {
            id: "k".into(),
            provider: provider.into(),
            expires_at,
            nodes: vec!["n1".into(), "old".into()],
            rotate_every_days: rotate,
            ..Default::default()
        }
    }

    fn nodes() -> Vec<NodeName> {
        [("n1", false), ("n2", false), ("old", true)]
            .map(|(id, revoked)| NodeName {
                id: id.into(),
                name: format!("{id}-box"),
                revoked,
            })
            .to_vec()
    }

    #[test]
    fn open_and_save_keeps_everything() {
        for (at, provider, rot, sent) in [
            (Some(NOW + 6 * DAY_MS - 5), "openrouter", 45, Some(45)),
            (Some(NOW - 5), "openrouter", 0, Some(0)),
            (None, "anthropic", 0, None),
        ] {
            let p = AccessForm::new(key(provider, at, rot)).plan(NOW).unwrap();
            assert_eq!(p.expiry, None);
            assert_eq!(p.nodes, ["n1", "old"], "a revoked node is kept");
            assert_eq!(p.rotate, sent);
        }
    }

    #[test]
    fn a_node_change_does_not_move_the_expiry() {
        let mut f = AccessForm::new(key("anthropic", Some(NOW + 6 * DAY_MS), 0));
        f.nodes = vec!["n2".into()];
        let p = f.plan(NOW).unwrap();
        assert_eq!((p.expiry, p.nodes), (None, vec!["n2".to_string()]));
    }

    #[test]
    fn an_edited_expiry_is_written() {
        let mut f = AccessForm::new(key("anthropic", Some(NOW + 6 * DAY_MS), 0));
        f.expiry = Expiry::Days(1);
        assert_eq!(f.plan(NOW).unwrap().expiry, Some(Some(NOW + DAY_MS)));
        f.expiry = Expiry::Days(0);
        assert_eq!(f.plan(NOW).unwrap().expiry, Some(None));
        f.custom = "12h".into();
        assert_eq!(f.plan(NOW).unwrap().expiry, Some(Some(NOW + DAY_MS / 2)));
        f.custom = "soon".into();
        assert!(f.plan(NOW).is_err() && !f.date_error(NOW).is_empty());
    }

    #[test]
    fn rotation_is_off_or_1_to_365() {
        let mut f = AccessForm::new(key("openrouter", None, 30));
        f.rotate = false;
        assert_eq!(f.plan(NOW).unwrap().rotate, Some(0));
        f.rotate = true;
        for bad in ["0", "366", "", "1.5"] {
            f.rotate_days = bad.into();
            assert!(f.plan(NOW).is_err(), "{bad}");
        }
        f.rotate_days = "365".into();
        assert_eq!(f.plan(NOW).unwrap().rotate, Some(365));
    }

    #[test]
    fn words() {
        assert_eq!(expires(None, NOW), "Never");
        assert_eq!(expires(Some(NOW), NOW), "Expired");
        assert_eq!(expires(Some(NOW + 3_600_000), NOW), "In 1 hour");
        assert_eq!(expires(Some(NOW + 6 * DAY_MS - 5), NOW), "In 6 days");
        let (all, pick) = (nodes(), |ids: &[&str]| -> Vec<String> {
            ids.iter().map(|s| s.to_string()).collect()
        });
        assert_eq!(granted_to("a", &[], &all), "Granted to every node");
        assert_eq!(
            granted_to("a", &pick(&["n1", "old"]), &all),
            "Granted to 1 of 2 nodes"
        );
        assert_eq!(
            granted_to("a", &pick(&["old"]), &all),
            "Granted to no node that is joined"
        );
        assert_eq!(
            granted_to("openrouter-management", &[], &all),
            "Never granted to a node"
        );
        let o = node_options(&pick(&["old", "x"]), &all);
        let names: Vec<&str> = o.iter().map(|(_, n)| n.as_str()).collect();
        assert_eq!(names, ["n1-box", "n2-box", "old-box (revoked)", "x (gone)"]);
    }

    #[test]
    fn a_save_keeps_the_stored_expiry_to_the_millisecond() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let dir = tempfile::tempdir().unwrap();
        rt.block_on(async {
            let core = super::super::tests::core(dir.path()).await;
            let k = v::put_secret(
                &core,
                "anthropic",
                "ANTHROPIC_API_KEY",
                "a",
                v::SecretString::new("sk-test-0123456789"),
            )
            .await
            .unwrap();
            let at = kls_store::now_ms() + 6 * DAY_MS + 123;
            let k = v::set_secret_scope(&core, &k.id, Some(at), &["n1".into()])
                .await
                .unwrap();
            let mut f = AccessForm::new(k.clone());
            f.nodes.push("n2".into());
            let plan = f.plan(kls_store::now_ms()).unwrap();
            plan.save(&core, &k.id).await.unwrap();
            let m = core
                .store()
                .vault_secret_meta(&k.id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(m.expires_at, Some(at));
            assert_eq!(m.nodes, ["n1", "n2"]);
        });
    }
}
