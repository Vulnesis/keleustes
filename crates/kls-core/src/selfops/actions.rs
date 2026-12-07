//! The closed set of actions. Each write goes through the same function the
//! screens use, so validation, versions, events and the ledger are theirs.

use std::collections::BTreeMap;

use anyhow::{Context, Result, anyhow, bail};
use kls_store::vault::AgentProfile;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::provider::Target;
use super::{ACTOR, budgets};
use crate::Core;
use crate::audit::config;
use crate::vault;

/// Library kinds the session may touch. Hooks and MCP servers run code on
/// hosts, so they stay on the Library screen.
const LIBRARY: [&str; 4] = ["skill", "prompt", "command", "process"];

/// Longest read result handed back to the model.
const MAX_RESULT: usize = 24_000;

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
    Library {
        seen: i64,
        kind: String,
        name: String,
        description: String,
        body: String,
        note: String,
    },
    Agent {
        /// The version it was proposed against (0: new).
        seen: i64,
        agent: Box<AgentProfile>,
    },
    Budget(Box<budgets::Change>),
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

fn library_kind(kind: &str) -> Result<()> {
    if !LIBRARY.contains(&kind) {
        bail!("kind is one of {}", LIBRARY.join(", "));
    }
    Ok(())
}

#[derive(Deserialize)]
struct Item {
    kind: String,
    name: String,
}

#[derive(Deserialize)]
struct SaveItem {
    kind: String,
    name: String,
    description: Option<String>,
    body: String,
    #[serde(default)]
    note: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveAgent {
    name: String,
    display_name: Option<String>,
    description: Option<String>,
    prompt: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    tools: Option<Vec<String>>,
}

fn agent_json(a: &AgentProfile) -> Value {
    json!({
        "name": a.name, "displayName": a.display_name, "description": a.description,
        "prompt": a.prompt, "provider": a.provider, "model": a.model, "tools": a.tools,
    })
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default()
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
        "library.list" => {
            let kind = v["kind"].as_str().unwrap_or("");
            if !kind.is_empty() {
                library_kind(kind)?;
            }
            let rows: Vec<Value> = store
                .library_items(kind)
                .await?
                .into_iter()
                .filter(|i| LIBRARY.contains(&i.kind.as_str()))
                .map(|i| {
                    json!({"kind": i.kind, "name": i.name, "description": i.description,
                           "version": i.latest_version})
                })
                .collect();
            read(action, json!(rows))
        }
        "library.read" => {
            let a: Item = args(&v)?;
            library_kind(&a.kind)?;
            let item = store
                .library_item_by_name(&a.kind, &a.name)
                .await?
                .ok_or_else(|| anyhow!("no {} named {}", a.kind, a.name))?;
            let latest = store
                .library_latest(&item.id)
                .await?
                .ok_or_else(|| anyhow!("{} has no version", a.name))?;
            read(
                action,
                json!({"description": item.description, "version": latest.version,
                       "body": latest.body}),
            )
        }
        "library.save" => {
            let a: SaveItem = args(&v)?;
            library_kind(&a.kind)?;
            let name = a.name.trim().to_string();
            if !vault::valid_name(&name) {
                bail!("names are lower-case letters, digits and - _ : . (got {name:?})");
            }
            // What is shown is what is stored.
            let body = vault::validate_library_body(&a.kind, &name, &a.body, &[])?;
            let old = store.library_item_by_name(&a.kind, &name).await?;
            let seen = old.as_ref().map_or(0, |i| i.latest_version);
            let description = a
                .description
                .or_else(|| old.map(|i| i.description))
                .unwrap_or_default();
            let what = if seen == 0 {
                "new".to_string()
            } else {
                format!("version {} after {seen}", seen + 1)
            };
            propose(
                action,
                format!("{} {name} ({what})\n{description}\n\n{body}", a.kind),
                Write::Library {
                    seen,
                    kind: a.kind,
                    name,
                    description,
                    body,
                    note: a.note,
                },
            )
        }
        "agents.list" => {
            let rows: Vec<Value> = store
                .agent_profiles()
                .await?
                .into_iter()
                .map(|a| {
                    json!({"name": a.name, "description": a.description,
                           "provider": a.provider, "model": a.model})
                })
                .collect();
            read(action, json!(rows))
        }
        "agents.read" => {
            let name = v["name"].as_str().unwrap_or("");
            let a = store
                .agent_profile_by_name(name)
                .await?
                .ok_or_else(|| anyhow!("no agent named {name:?}"))?;
            read(action, agent_json(&a))
        }
        "agents.save" => {
            let s: SaveAgent = args(&v)?;
            let old = store.agent_profile_by_name(s.name.trim()).await?;
            let before = old.as_ref().map(agent_json);
            let seen = old.as_ref().map_or(0, |a| a.version);
            let mut a = old.unwrap_or_default();
            a.name = s.name.trim().to_string();
            for (field, new) in [
                (&mut a.display_name, s.display_name),
                (&mut a.description, s.description),
                (&mut a.prompt, s.prompt),
                (&mut a.provider, s.provider),
                (&mut a.model, s.model),
            ] {
                if let Some(new) = new {
                    *field = new;
                }
            }
            if let Some(t) = s.tools {
                a.tools = t;
            }
            let a = vault::checked_agent(core, &a).await?;
            let mut preview = format!("agent {}\n{}", a.name, pretty(&agent_json(&a)));
            match before {
                Some(b) => preview.push_str(&format!("\n\nnow:\n{}", pretty(&b))),
                None => preview.push_str("\n\n(new agent)"),
            }
            let agent = Box::new(a);
            propose(action, preview, Write::Agent { seen, agent })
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
                bail!("{id} is built in and cannot be changed");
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
    pub async fn apply(&self, core: &Core) -> Result<String> {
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
            Write::Library {
                seen,
                kind,
                name,
                description,
                body,
                note,
            } => {
                let now = core.store().library_item_by_name(kind, name).await?;
                if now.map_or(0, |i| i.latest_version) != *seen {
                    bail!("{name} changed since this was proposed; read it again");
                }
                let (_, version) =
                    vault::save_library(core, "", kind, name, description, body, note).await?;
                Ok(format!("{kind} {name} is at version {version}"))
            }
            Write::Agent { seen, agent } => {
                let now = core.store().agent_profile_by_name(&agent.name).await?;
                if now.map_or(0, |a| a.version) != *seen {
                    bail!(
                        "agent {} changed since this was proposed; read it again",
                        agent.name
                    );
                }
                let saved = vault::save_agent(core, agent).await?;
                Ok(format!("agent {} saved", saved.name))
            }
            Write::Budget(change) => change.apply(core).await,
            Write::Prefer { id, preferred } => {
                let mut p = crate::llm::providers::profile(core, id).await?;
                p.preferred = *preferred;
                crate::llm::providers::save_profile(core, &p).await?;
                Ok(format!("profile {id} saved"))
            }
        }
    }
}
