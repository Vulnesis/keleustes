//! The closed set of actions. Each write goes through the same function the
//! screens use, so validation, versions, events and the ledger are theirs.

use std::collections::BTreeMap;

use anyhow::{Context, Result, anyhow, bail};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::provider::Target;
use super::{ACTOR, budgets, files, hosts, installs, pulls};
use crate::Core;
use crate::audit::config;

/// Longest read result handed back to the model.
pub(super) const MAX_RESULT: usize = 24_000;

/// A write waiting for the person, with exactly what it will do.
#[derive(Clone, Debug)]
pub struct Pending {
    pub action: String,
    pub preview: String,
    write: Write,
}

#[derive(Clone, Debug)]
enum Write {
    Settings {
        revision: i64,
        changes: BTreeMap<String, Value>,
    },
    File(Box<files::Change>),
    Budget(Box<budgets::Change>),
    Host(Box<hosts::Change>),
    Install(Box<installs::Change>),
    Pull(Box<pulls::Change>),
    Prefer {
        id: String,
        preferred: bool,
    },
}

pub enum Outcome {
    Read { action: String, result: String },
    Write(Pending),
}

pub(super) fn args<T: DeserializeOwned>(v: &Value) -> Result<T> {
    serde_json::from_value(v.clone()).context("bad arguments")
}

fn read(action: &str, result: Value) -> Result<Outcome> {
    let mut result = result.to_string();
    if result.len() > MAX_RESULT {
        let mut cut = MAX_RESULT;
        while !result.is_char_boundary(cut) {
            cut -= 1;
        }
        result.truncate(cut);
        result.push_str("… (cut; ask for less)");
    }
    Ok(Outcome::Read {
        action: action.into(),
        result,
    })
}

fn propose(action: &str, preview: String, write: Write) -> Result<Outcome> {
    Ok(Outcome::Write(Pending {
        action: action.into(),
        preview,
        write,
    }))
}

/// Runs a read, or prepares a write. An invalid write is refused here, before
/// a person is asked about it. `target` is the model asking.
pub async fn run(core: &Core, target: &Target, block: &str) -> Result<Outcome> {
    let v: Value = serde_json::from_str(block).context("the action block is not JSON")?;
    let action = v["action"]
        .as_str()
        .ok_or_else(|| anyhow!("the block names no action"))?;
    let store = core.store();
    match action {
        "settings.list" => {
            let doc = core.settings_doc().await?;
            let want = v["section"].as_str().unwrap_or("");
            let rows: Vec<Value> = config::sections()
                .iter()
                .filter(|s| want.is_empty() || s.id == want)
                .flat_map(|s| s.fields.iter())
                .map(|f| {
                    let mut row = json!({
                        "key": f.key, "label": f.label, "type": f.kind,
                        "value": doc.values.get(f.key),
                    });
                    // One section has room for the detail.
                    if !want.is_empty() {
                        row["default"] = config::default_value(f);
                        row["help"] = json!(f.help);
                        row["options"] = json!(f.options.iter().map(|o| o.0).collect::<Vec<_>>());
                        row["restart"] = json!(f.restart);
                        row["unused"] = json!(config::PENDING.contains(&f.key));
                    }
                    row
                })
                .collect();
            if rows.is_empty() {
                bail!("no settings section {want:?}");
            }
            read(action, json!(rows))
        }
        "settings.set" => {
            let changes: BTreeMap<String, Value> = args(&v["changes"])?;
            if changes.is_empty() {
                bail!("no changes");
            }
            let changes = config::check_changes(&changes).map_err(anyhow::Error::new)?;
            let doc = core.settings_doc().await?;
            let preview: Vec<String> = changes
                .iter()
                .map(|(k, new)| {
                    let old = doc.values.get(k).cloned().unwrap_or(Value::Null);
                    let restart = if config::field(k).is_some_and(|f| f.restart) {
                        " (after a restart)"
                    } else {
                        ""
                    };
                    format!("{k}: {old} → {new}{restart}")
                })
                .collect();
            propose(
                action,
                preview.join("\n"),
                Write::Settings {
                    revision: doc.revision,
                    changes,
                },
            )
        }
        "files.list" => read(action, files::list(core, &v).await?),
        "files.read" => read(action, files::read(core, &v).await?),
        "files.check" => read(action, files::check(core, &v).await?),
        "files.save" | "files.delete" | "files.restore" => {
            let (preview, change) = files::change(core, action, &v).await?;
            propose(action, preview, Write::File(Box::new(change)))
        }
        "budgets.list" => read(action, budgets::list(core).await?),
        "budgets.save" => {
            let (preview, change) = budgets::save(core, target, &v).await?;
            propose(action, preview, Write::Budget(Box::new(change)))
        }
        "budgets.delete" => {
            let (preview, change) = budgets::delete(core, &v).await?;
            propose(action, preview, Write::Budget(Box::new(change)))
        }
        "hosts.list" => read(action, hosts::list(core).await?),
        "hosts.read" => read(action, hosts::read(core, &v).await?),
        "hosts.propose" => {
            let (preview, change) = hosts::propose(core, &v).await?;
            propose(action, preview, Write::Host(Box::new(change)))
        }
        "hosts.restore" => {
            let (preview, change) = hosts::restore(core, &v).await?;
            propose(action, preview, Write::Host(Box::new(change)))
        }
        a if a.starts_with("hooks.") || a.starts_with("mcp.") => {
            match installs::run(core, action, &v).await? {
                installs::Outcome::Read(result) => read(action, result),
                installs::Outcome::Write(preview, change) => {
                    propose(action, preview, Write::Install(Box::new(change)))
                }
            }
        }
        "contribute.propose" => {
            let (preview, change) = pulls::contribute(core, &v).await?;
            propose(action, preview, Write::Pull(Box::new(change)))
        }
        "policy.read" => read(action, pulls::read_policy(core, &v).await?),
        "policy.propose" => {
            let (preview, change) = pulls::propose_policy(core, &v).await?;
            propose(action, preview, Write::Pull(Box::new(change)))
        }
        "profiles.list" => {
            crate::llm::providers::ensure_seed_profiles(core).await?;
            let rows: Vec<Value> = store
                .launch_profiles("")
                .await?
                .into_iter()
                .map(|p| {
                    json!({"id": p.id, "name": p.name, "runtime": p.runtime,
                           "preferred": p.preferred, "builtin": p.builtin})
                })
                .collect();
            read(action, json!(rows))
        }
        "profiles.prefer" => {
            let id = v["id"].as_str().unwrap_or("").to_string();
            let preferred = v["preferred"]
                .as_bool()
                .ok_or_else(|| anyhow!("preferred is true or false"))?;
            let row = store
                .launch_profile(&id)
                .await?
                .ok_or_else(|| anyhow!("no launch profile {id:?}"))?;
            if row.builtin {
                bail!(
                    "{id} is built in: save a changed copy of builtin/launch-profiles/{id}.yaml as launch-profiles/{id}.yaml"
                );
            }
            propose(
                action,
                format!(
                    "launch profile {id}: preferred {} → {preferred}",
                    row.preferred
                ),
                Write::Prefer { id, preferred },
            )
        }
        "providers.list" => {
            let local: Vec<Value> = store
                .llm_providers()
                .await?
                .into_iter()
                .map(|p| {
                    json!({"id": p.id, "name": p.name, "model": p.served_model_name,
                           "on": p.enabled})
                })
                .collect();
            let remote: Vec<Value> = store
                .providers()
                .await?
                .into_iter()
                .map(|p| {
                    json!({"id": p.id, "defaultModel": p.default_model,
                           "fastModel": p.fast_model, "models": p.models})
                })
                .collect();
            read(action, json!({"local": local, "remote": remote}))
        }
        other => bail!("{other:?} is not an action of this session"),
    }
}

impl Pending {
    /// What a person has to type before this can be applied: the name of the
    /// host, or of the hook whose scripts go with it. The
    /// model has no way to give it.
    pub fn confirm(&self) -> Option<&str> {
        match &self.write {
            Write::Host(change) => change.confirm(),
            Write::Install(change) => change.confirm(),
            _ => None,
        }
    }

    pub(super) async fn apply(&self, core: &Core, typed: &str) -> Result<String> {
        match &self.write {
            Write::Settings { revision, changes } => {
                let saved = core
                    .settings_save_as(*revision, changes.clone(), ACTOR)
                    .await?;
                let mut done = format!("{} setting(s) changed", saved.changed.len());
                if !saved.restart.is_empty() {
                    done.push_str(&format!(
                        "; restart Keleustes for {}",
                        saved.restart.join(", ")
                    ));
                }
                Ok(done)
            }
            Write::File(change) => change.apply(core).await,
            Write::Budget(change) => change.apply(core).await,
            Write::Host(change) => change.apply(core, typed).await,
            Write::Install(change) => change.apply(core).await,
            Write::Pull(change) => change.apply(core).await,
            Write::Prefer { id, preferred } => {
                let mut p = crate::llm::providers::profile(core, id).await?;
                p.preferred = *preferred;
                crate::llm::providers::save_profile(core, &p).await?;
                Ok(format!("profile {id} saved"))
            }
        }
    }
}
