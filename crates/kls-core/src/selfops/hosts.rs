//! belai hosts: what they report, and changes to belai, the Vulnetix CLI and
//! the two firewalls on them. Every change is an existing host action. The
//! host makes the preview (its dry run), the person applies that preview, and
//! the host refuses it when its plan has changed since. No shell action is
//! reachable from here.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use kls_store::Node;
use kls_store::host::HostActionRow;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::Core;
use crate::hosts::{self, ActionRequest, Class, HostActionRowExt, Inventory, Origin};

/// How long the host gets for a read or a preview.
const ANSWER: Duration = Duration::from_secs(45);
/// How long Apply waits before it leaves the host to it.
const WORK: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_millis(200);

/// What can be proposed, and the parameters each takes from the model.
const CHANGES: [(&str, &[&str]); 7] = [
    ("config_set", &["key", "value"]),
    ("project_prefs_set", &["path", "key", "value"]),
    ("agents_set", &["path", "profile", "state"]),
    ("product_install", &["product"]),
    ("product_upgrade", &["product"]),
    ("product_auth", &["product"]),
    ("product_configure", &["product", "on", "off"]),
];

/// A previewed host change waiting for the person.
#[derive(Clone, Debug)]
pub(super) struct Change {
    preview_id: String,
    host: String,
    typed: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Propose {
    #[serde(rename = "action")]
    _action: String,
    host: String,
    change: String,
    #[serde(default)]
    params: BTreeMap<String, Value>,
}

/// The parts of a host's plan this module reads.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Plan {
    changes: Vec<Moved>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Moved {
    key: String,
    from: String,
    to: String,
}

pub(super) fn origin() -> Origin {
    Origin::fleet("tune")
}

fn plan(row: &HostActionRow) -> Plan {
    serde_json::from_str(&row.preview_json).unwrap_or_default()
}

/// The belai host a name or id means.
pub(super) async fn host(core: &Core, want: &str) -> Result<Node> {
    let mut found: Vec<Node> = belai_hosts(core)
        .await?
        .into_iter()
        .filter(|n| n.id == want || n.name == want)
        .collect();
    if found.len() > 1 {
        bail!("several hosts are named {want:?}; use the id from hosts.list");
    }
    found
        .pop()
        .ok_or_else(|| anyhow!("no host {want:?}; hosts.list gives the names"))
}

pub(super) async fn belai_hosts(core: &Core) -> Result<Vec<Node>> {
    let mut nodes = core.store().nodes().await?;
    nodes.retain(|n| n.kind != "broker" && n.revoked_at.is_none());
    Ok(nodes)
}

async fn facts(core: &Core, node: &Node) -> Result<Inventory> {
    Ok(hosts::inventory(core, &node.id)
        .await?
        .map(|(_, i)| i)
        .unwrap_or_default())
}

pub(super) async fn list(core: &Core) -> Result<Value> {
    let mut rows = Vec::new();
    for n in belai_hosts(core).await? {
        let inv = facts(core, &n).await?;
        let products: Vec<Value> = inv
            .products
            .iter()
            .filter(|p| {
                matches!(
                    p.product.as_str(),
                    "cli" | "package_firewall" | "ai_firewall"
                )
            })
            .map(|p| {
                json!({
                    "product": p.product, "state": p.state, "version": p.version,
                    "latest": p.latest, "signedIn": p.authenticated,
                    "parts": p.parts.iter()
                        .map(|t| json!({"id": t.id, "on": t.on, "scope": t.scope}))
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        rows.push(json!({
            "id": n.id, "name": n.name,
            "online": hosts::online(core, &n.id).await,
            "belai": inv.belai.version,
            "allows": inv.level().as_str(),
            "products": products,
        }));
    }
    Ok(json!(rows))
}

/// `hosts.read`: belai's settings on the host as it holds them now, or one
/// project's preferences.
pub(super) async fn read(core: &Core, v: &Value) -> Result<Value> {
    let node = host(core, v["host"].as_str().unwrap_or("")).await?;
    let inv = facts(core, &node).await?;
    let path = v["path"].as_str().unwrap_or("");
    let mut req = ActionRequest::new(&node.id, "config_get", origin());
    if !path.is_empty() {
        req = req.param("scope", "project").param("path", path);
    }
    let row = answered(core, req).await?;
    let got: Value = serde_json::from_str(&row.result_json).unwrap_or_default();
    if path.is_empty() {
        // Only the keys that can be changed from here, not the whole file.
        let repos: Vec<&str> = inv.repos.iter().map(|r| r.path.as_str()).collect();
        return Ok(json!({
            "host": node.name, "settings": got["remote_keys"], "projects": repos,
            "builtinAgents": inv.builtin_agents,
        }));
    }
    let agents: Vec<Value> = inv
        .repos
        .iter()
        .filter(|r| r.path == path)
        .flat_map(|r| &r.agents)
        .map(|t| json!({"profile": t.id, "on": t.on}))
        .collect();
    Ok(json!({
        "host": node.name, "path": path, "prefs": got["prefs"], "agents": agents,
    }))
}

/// `hosts.propose`: has the host preview the change.
pub(super) async fn propose(core: &Core, v: &Value) -> Result<(String, Change)> {
    let p: Propose = super::actions::args(v)?;
    let Some((kind, allowed)) = CHANGES.iter().find(|(k, _)| *k == p.change) else {
        let names: Vec<&str> = CHANGES.iter().map(|(k, _)| *k).collect();
        bail!("change is one of {}", names.join(", "));
    };
    if let Some(k) = p.params.keys().find(|k| !allowed.contains(&k.as_str())) {
        bail!("{kind} takes {}, not {k}", allowed.join(", "));
    }
    let node = host(core, &p.host).await?;
    let inv = facts(core, &node).await?;
    let mut lines = Vec::new();
    let params = if *kind == "product_configure" {
        firewall(&inv, &p.params, &mut lines)?
    } else {
        let mut out = BTreeMap::new();
        for (k, v) in &p.params {
            out.insert(k.clone(), scalar(k, v)?);
        }
        if kind.starts_with("product_") && out.get("product").map(String::as_str) != Some("cli") {
            bail!("{kind} is for the product \"cli\"");
        }
        out
    };
    preview(core, &node, &inv, kind, params, lines).await
}

/// `hosts.restore`: proposes the value from before the last change Tune
/// applied to the host's settings or a project's.
pub(super) async fn restore(core: &Core, v: &Value) -> Result<(String, Change)> {
    let node = host(core, v["host"].as_str().unwrap_or("")).await?;
    let rows = core.store().host_actions(&node.id, 500).await?;
    let last = rows
        .iter()
        .find(|r| {
            !r.dry_run
                && r.state == "done"
                && r.class_enum() == Some(Class::Config)
                && r.origin().surface == origin().surface
        })
        .ok_or_else(|| anyhow!("no settings change made here to put back on {}", node.name))?;
    let was = rows
        .iter()
        .filter(|r| r.dry_run && r.kind == last.kind && r.preview_sha256 == last.preview_sha256)
        .find_map(|r| plan(r).changes.into_iter().next())
        .ok_or_else(|| anyhow!("the host did not say what the value was before"))?;
    let mut params = last.params();
    if last.kind == "agents_set" {
        let state = match was.from.as_str() {
            "true" => "on",
            "false" => "off",
            _ => "inherit",
        };
        params.insert("state".into(), state.into());
    } else {
        params.insert("value".into(), was.from.clone());
    }
    let inv = facts(core, &node).await?;
    let (text, change) = preview(core, &node, &inv, &last.kind, params, Vec::new()).await?;
    let row = core.store().host_action(&change.preview_id).await?;
    let now = row.and_then(|r| plan(&r).changes.into_iter().next());
    if now.is_some_and(|n| n.from != was.to) {
        bail!("{} was changed again since; read it first", was.key);
    }
    Ok((text, change))
}

fn scalar(k: &str, v: &Value) -> Result<String> {
    Ok(match v {
        Value::String(s) => s.trim().to_string(),
        Value::Bool(_) | Value::Number(_) => v.to_string(),
        _ => bail!("{k} is a single value"),
    })
}

/// The host takes the whole list of parts that stay on and turns the rest
/// off, so the list is worked out here from what it reported.
fn firewall(
    inv: &Inventory,
    given: &BTreeMap<String, Value>,
    lines: &mut Vec<String>,
) -> Result<BTreeMap<String, String>> {
    let product = given.get("product").and_then(Value::as_str).unwrap_or("");
    if !matches!(product, "package_firewall" | "ai_firewall") {
        bail!("product is package_firewall or ai_firewall");
    }
    let st = inv
        .product(product)
        .ok_or_else(|| anyhow!("the host has not reported its {product} yet"))?;
    let ids = |k: &str| -> Result<BTreeSet<String>> {
        match given.get(k) {
            None => Ok(BTreeSet::new()),
            Some(v) => super::actions::args(v),
        }
    };
    let (on, off) = (ids("on")?, ids("off")?);
    if let Some(id) = on.intersection(&off).next() {
        bail!("{id} is in both on and off");
    }
    // A project's own setup is not what the user-wide list changes.
    let before: BTreeSet<String> = st
        .parts
        .iter()
        .filter(|t| t.on && t.scope != "project")
        .map(|t| t.id.clone())
        .collect();
    let after: BTreeSet<String> = before
        .union(&on)
        .filter(|id| !off.contains(*id))
        .cloned()
        .collect();
    if before == after {
        bail!("nothing would change");
    }
    for id in after.difference(&before) {
        lines.push(format!("{id}: off → on"));
    }
    for id in before.difference(&after) {
        lines.push(format!("{id}: on → off"));
        lines.push(format!(
            "Warning: {id} no longer goes through the firewall."
        ));
    }
    let list: Vec<&str> = after.iter().map(String::as_str).collect();
    lines.push(format!("on after this: {}", list.join(", ")));
    Ok(BTreeMap::from([
        ("product".into(), product.into()),
        ("on".into(), list.join(",")),
    ]))
}

async fn preview(
    core: &Core,
    node: &Node,
    inv: &Inventory,
    kind: &str,
    params: BTreeMap<String, String>,
    said: Vec<String>,
) -> Result<(String, Change)> {
    let mut req = ActionRequest::new(&node.id, kind, origin()).dry();
    req.params = params.clone();
    let row = answered(core, req).await?;
    if row.preview_sha256.is_empty() {
        bail!("{} gave no preview", node.name);
    }
    let moved = plan(&row).changes;
    if !moved.is_empty() && moved.iter().all(|c| c.from == c.to) {
        bail!("nothing would change");
    }
    let mut lines = vec![format!("{kind} on {}", node.name)];
    lines.extend(said);
    for c in &moved {
        let show = |s: &str| {
            if s.is_empty() {
                "(not set)".into()
            } else {
                s.to_string()
            }
        };
        lines.push(format!("{}: {} → {}", c.key, show(&c.from), show(&c.to)));
    }
    if kind == "config_set" {
        lines.extend(one_way(inv, params.get("key").map_or("", String::as_str)));
    }
    let exact: Value = serde_json::from_str(&row.preview_json).unwrap_or_default();
    lines.push(String::new());
    lines.push("What the host will do:".into());
    lines.push(serde_json::to_string_pretty(&exact)?);
    let typed = matches!(
        hosts::class_of(kind),
        Some(Class::Provision | Class::Shell) | None
    );
    Ok((
        lines.join("\n"),
        Change {
            preview_id: row.id,
            host: node.name.clone(),
            typed,
        },
    ))
}

/// A warning for a setting that belai lets a console tighten but not loosen.
fn one_way(inv: &Inventory, key: &str) -> Option<String> {
    if key.starts_with("a2a.") {
        return Some(
            "Warning: this can only be tightened from here. Undoing it is done on the host.".into(),
        );
    }
    let safety = matches!(key, "guardrails" | "ask_permission" | "read_only")
        || key.starts_with("sandbox.")
        || key.starts_with("sync.");
    if !safety {
        return None;
    }
    Some(if inv.gates.allow_guardrails_off {
        "Warning: this is a safety setting, and this host lets it be loosened from here.".into()
    } else {
        "Warning: this host lets a safety setting be tightened from here, not loosened. \
         Undoing it is done on the host."
            .into()
    })
}

/// Waits until the action settles or needs a person; `None` when it has not
/// by then.
async fn settle(core: &Core, id: &str, within: Duration) -> Result<Option<HostActionRow>> {
    let wait = async {
        loop {
            let row = core
                .store()
                .host_action(id)
                .await?
                .ok_or_else(|| anyhow!("the host action is gone"))?;
            if row.settled() || row.state == "needs_human" {
                return Ok::<_, anyhow::Error>(row);
            }
            tokio::time::sleep(POLL).await;
        }
    };
    match tokio::time::timeout(within, wait).await {
        Ok(row) => row.map(Some),
        Err(_) => Ok(None),
    }
}

/// Sends a read or a dry run and waits for the host's answer.
async fn answered(core: &Core, req: ActionRequest) -> Result<HostActionRow> {
    let id = hosts::request_action(core, req).await?.id;
    let Some(row) = settle(core, &id, ANSWER).await? else {
        hosts::cancel(core, &id, origin()).await?;
        bail!("the host did not answer in time");
    };
    if row.state != "done" {
        bail!("the host refused: {}", row.error);
    }
    Ok(row)
}

impl Change {
    /// The name the person has to type, for a change that needs it.
    pub(super) fn confirm(&self) -> Option<&str> {
        self.typed.then_some(self.host.as_str())
    }

    pub(super) async fn apply(&self, core: &Core, typed: &str) -> Result<String> {
        let preview = core
            .store()
            .host_action(&self.preview_id)
            .await?
            .ok_or_else(|| anyhow!("the preview is gone; propose it again"))?;
        if kls_store::now_ms() - preview.requested_at > hosts::PREVIEW_TTL_MS {
            bail!("the preview is too old; propose it again");
        }
        let row = hosts::confirm(core, &self.preview_id, typed, origin()).await?;
        let at = &self.host;
        let Some(row) = settle(core, &row.id, WORK).await? else {
            return Ok(format!(
                "sent to {at}, which has not finished; Fleet shows how it ends"
            ));
        };
        match row.state.as_str() {
            "done" => {
                let mut done = format!("done on {at}");
                for c in plan(&preview).changes {
                    done.push_str(&format!("; {} was {:?}, now {:?}", c.key, c.from, c.to));
                }
                Ok(done)
            }
            "needs_human" => Ok(format!(
                "not finished: {at} needs a person for the last step, shown in Fleet under {at}"
            )),
            _ => bail!("{at}: {}", row.error),
        }
    }
}
