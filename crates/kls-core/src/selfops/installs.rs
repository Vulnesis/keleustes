//! `hooks.*` and `mcp.*`: hooks and MCP servers, which run code on hosts. A
//! change is one library version, checked by belai's own rules, installed as
//! exactly that version on the hosts the person sees. The model never gets a
//! literal value from an MCP server's arguments, environment or headers, and
//! it never writes a hook's scripts.

use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use kls_libsearch::convert::canonical::hidden_char;
use kls_libsearch::scan::holds_secret;
use kls_store::Node;
use kls_store::libsearch::BundleEntry;
use kls_store::vault::{LibraryItem, LibraryVersion};
use serde::Deserialize;
use serde_json::{Value, json};

use super::hosts::{belai_hosts, host, origin};
use crate::belai::library::manifest_hash;
use crate::gateway::{DispatchSpec, LibraryRef};
use crate::{Core, control, hosts, vault};

/// How long Apply waits for the hosts. belai gives an install two minutes.
const INSTALL: Duration = Duration::from_secs(150);
const POLL: Duration = Duration::from_millis(200);
/// What the model sees in place of a literal, and sends back to keep it.
const KEPT: &str = "<kept>";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    #[serde(rename = "action")]
    _action: String,
    #[serde(default)]
    name: String,
    /// The library version the model read.
    version: Option<i64>,
    document: Option<Value>,
    #[serde(default)]
    hosts: Vec<String>,
}

pub(super) enum Outcome {
    Read(Value),
    Write(String, Change),
}

/// A change waiting for the person.
#[derive(Clone, Debug)]
pub(super) struct Change {
    kind: &'static str,
    name: String,
    /// The latest library version when this was proposed; 0: a new item.
    base: i64,
    /// The document to save. `None`: only the library item is deleted.
    body: Option<String>,
    /// The scripts the person was shown, by their hashes.
    manifest: Option<String>,
    hosts: Vec<Node>,
    /// Delete the item once every host has the saved version, with the hosts
    /// that cannot get it now.
    remove: Option<Vec<String>>,
}

/// An item with its versions, newest first.
struct Item {
    row: LibraryItem,
    versions: Vec<LibraryVersion>,
}

impl Item {
    fn latest(&self) -> &LibraryVersion {
        &self.versions[0]
    }
}

async fn item(core: &Core, kind: &str, name: &str) -> Result<Option<Item>> {
    let Some(row) = core.store().library_item_by_name(kind, name).await? else {
        return Ok(None);
    };
    let versions = core.store().library_versions(&row.id).await?;
    Ok((!versions.is_empty()).then_some(Item { row, versions }))
}

/// The hosts that have the item, as `(host, whether it is the latest)`: what
/// each reports, and what was installed since it last reported.
async fn holders(core: &Core, kind: &str, name: &str) -> Result<Vec<(Node, bool)>> {
    let it = item(core, kind, name).await?;
    let sha = it
        .as_ref()
        .map(|i| crate::library_fs::sha(&i.latest().body))
        .unwrap_or_default();
    let mut out = Vec::new();
    for n in belai_hosts(core).await? {
        let reported = n
            .host
            .capabilities
            .inventory
            .iter()
            .find(|r| r.kind == kind && r.name == name)
            .map(|r| r.sha256 == sha);
        let sent = core
            .store()
            .dispatches(Some(&n.id), 200)
            .await?
            .into_iter()
            .filter(|d| d.kind == "library_install" && d.status != "failed")
            .filter_map(|d| serde_json::from_str::<DispatchSpec>(&d.spec_json).ok())
            .flat_map(|s| s.library)
            .find(|r| r.kind == kind && r.name == name)
            .map(|r| it.as_ref().is_some_and(|i| i.latest().version == r.version));
        if reported.is_some() || sent.is_some() {
            out.push((n, reported == Some(true) || sent == Some(true)));
        }
    }
    Ok(out)
}

fn literal(v: &str) -> bool {
    v != "vulnetix:cli" && !["env:", "cred:", "vault:"].iter().any(|p| v.starts_with(p))
}

/// Replaces literal arguments, environment values and header values.
fn mask(doc: &mut Value) {
    for field in ["env", "headers"] {
        for (_, v) in doc[field].as_object_mut().into_iter().flatten() {
            if v.as_str().is_some_and(literal) {
                *v = json!(KEPT);
            }
        }
    }
    for (i, v) in doc["args"].as_array_mut().into_iter().flatten().enumerate() {
        *v = json!(format!("<kept {i}>"));
    }
    // Indexing adds the fields it did not find.
    if let Some(m) = doc.as_object_mut() {
        m.retain(|_, v| !v.is_null());
    }
}

/// Puts the values back: an environment or header value under the same name,
/// an argument by its number.
fn unmask(doc: &mut Value, old: &Value) -> Result<()> {
    let Some(m) = doc.as_object_mut() else {
        bail!("document is a JSON object");
    };
    for field in ["env", "headers"] {
        for (k, v) in m
            .get_mut(field)
            .and_then(Value::as_object_mut)
            .into_iter()
            .flatten()
        {
            if v == KEPT {
                *v = old
                    .get(field)
                    .and_then(|f| f.get(k))
                    .cloned()
                    .ok_or_else(|| anyhow!("{field}.{k} has no value to keep"))?;
            }
        }
    }
    for v in m
        .get_mut("args")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        let n = v
            .as_str()
            .and_then(|s| s.strip_prefix("<kept "))
            .and_then(|s| s.strip_suffix('>'));
        if let Some(n) = n {
            *v = n
                .parse::<usize>()
                .ok()
                .and_then(|i| old.get("args")?.get(i))
                .cloned()
                .ok_or_else(|| anyhow!("there is no argument {n} to keep"))?;
        }
    }
    if doc.to_string().contains("<kept") {
        bail!("{KEPT} stands only for a value that was there, in the same place");
    }
    Ok(())
}

fn parse(body: &str) -> Result<Value> {
    Ok(serde_json::from_str(body)?)
}

pub(super) async fn run(core: &Core, action: &str, v: &Value) -> Result<Outcome> {
    let (kind, verb) = match action.split_once('.') {
        Some(("hooks", verb)) => ("hook", verb),
        Some(("mcp", verb)) => ("mcp", verb),
        _ => bail!("{action:?} is not an action of this session"),
    };
    let mut a: Args = super::actions::args(v)?;
    if verb == "list" {
        return Ok(Outcome::Read(list(core, kind).await?));
    }
    if verb == "save" {
        let named = a.document.as_ref().and_then(|d| d["name"].as_str());
        a.name = named
            .ok_or_else(|| anyhow!("document needs a name"))?
            .to_string();
    }
    let found = item(core, kind, &a.name).await?;
    if verb == "read" {
        let it = found.ok_or_else(|| anyhow!("no {kind} {:?} in the library", a.name))?;
        return Ok(Outcome::Read(read(core, kind, &it).await?));
    }
    match (&found, a.version) {
        (Some(_), None) => bail!("{} exists: read it and send its version", a.name),
        (Some(i), Some(n)) if n != i.latest().version => {
            bail!("{} is not at version {n}; read it again", a.name)
        }
        (None, Some(_)) => bail!("there is no {kind} {:?} any more", a.name),
        (None, None) if verb != "save" => bail!("no {kind} {:?} in the library", a.name),
        _ => {}
    }
    let (text, change) = match (kind, verb, found) {
        (_, "save", found) => {
            let mut doc = a.document.take().unwrap_or_default();
            if holds_secret(&doc.to_string()) {
                bail!("that holds something that looks like a secret: use a reference");
            }
            if kind == "mcp" {
                let old = match &found {
                    Some(i) => parse(&i.latest().body)?,
                    None => json!({}),
                };
                unmask(&mut doc, &old)?;
            }
            install(core, kind, &a, found, doc.to_string()).await?
        }
        (_, "install", Some(i)) => {
            if a.hosts.is_empty() {
                bail!("hosts names at least one host");
            }
            let body = i.latest().body.clone();
            install(core, kind, &a, Some(i), body).await?
        }
        (_, "restore", Some(i)) => {
            let Some(was) = i.versions.get(1) else {
                bail!("{} has no earlier version", a.name);
            };
            let files = |v| core.store().bundle_files(&i.row.id, v);
            let (now, then) = (files(i.latest().version).await?, files(was.version).await?);
            if manifest_hash(&now) != manifest_hash(&then) {
                bail!("its scripts changed too; go back to that version in Library");
            }
            let body = was.body.clone();
            install(core, kind, &a, Some(i), body).await?
        }
        ("hook", "delete", Some(i)) => forget(core, &i).await?,
        ("mcp", "remove", Some(i)) => remove(core, &i).await?,
        _ => bail!("{action:?} is not an action of this session"),
    };
    Ok(Outcome::Write(text, change))
}

async fn list(core: &Core, kind: &str) -> Result<Value> {
    let items = core.store().library_items(kind).await?;
    let mut names: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
    for n in belai_hosts(core).await? {
        for r in n.host.capabilities.inventory {
            if r.kind == kind && !names.contains(&r.name) {
                names.push(r.name);
            }
        }
    }
    let mut rows = Vec::new();
    for name in names {
        let it = items.iter().find(|i| i.name == name);
        let on: Vec<Value> = holders(core, kind, &name)
            .await?
            .into_iter()
            .map(|(n, latest)| json!({ "host": n.name, "latest": latest }))
            .collect();
        rows.push(json!({
            "name": name, "inLibrary": it.is_some(), "version": it.map(|i| i.latest_version),
            "description": it.map(|i| &i.description), "hosts": on,
        }));
    }
    Ok(json!(rows))
}

async fn read(core: &Core, kind: &str, it: &Item) -> Result<Value> {
    let now = it.latest();
    let mut doc = parse(&now.body)?;
    if kind == "mcp" {
        mask(&mut doc);
    }
    if holds_secret(&doc.to_string()) {
        bail!(
            "{} holds something that looks like a secret; change it in Library",
            it.row.name
        );
    }
    let files = core.store().bundle_files(&it.row.id, now.version).await?;
    let files: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    Ok(json!({ "version": now.version, "document": doc, "scripts": files }))
}

/// The hosts named, each able to take an install now.
async fn targets(core: &Core, kind: &str, names: &[String]) -> Result<Vec<Node>> {
    let mut out: Vec<Node> = Vec::new();
    for name in names {
        let n = host(core, name).await?;
        if out.iter().any(|o| o.id == n.id) {
            continue;
        }
        if !hosts::online(core, &n.id).await {
            bail!("{} is offline", n.name);
        }
        if !n.host.capabilities.takes_dispatch("library_install") {
            bail!("{} does not take library installs", n.name);
        }
        out.push(n);
    }
    if !out.is_empty() {
        allowed(core, kind).await?;
    }
    Ok(out)
}

/// The switches that would refuse an install, asked before anything is saved.
async fn allowed(core: &Core, kind: &str) -> Result<()> {
    let st = control::state(core).await?;
    if !st.mode.running() {
        bail!("the factory is not running: nothing is installed on a host");
    }
    if kind == "mcp" && st.a2a_blackout {
        bail!("the A2A blackout holds MCP server installs");
    }
    Ok(())
}

async fn install(
    core: &Core,
    kind: &'static str,
    a: &Args,
    found: Option<Item>,
    body: String,
) -> Result<(String, Change)> {
    let id = found.as_ref().map_or("", |i| i.row.id.as_str());
    let body = vault::checked_library(core, id, kind, &a.name, &body).await?;
    if body.chars().any(hidden_char) {
        bail!("the document holds characters that do not show");
    }
    let targets = targets(core, kind, &a.hosts).await?;
    let old = found.as_ref().map(|i| i.latest().body.as_str());
    let base = found.as_ref().map_or(0, |i| i.latest().version);
    if old == Some(body.as_str()) && targets.is_empty() {
        bail!("nothing would change");
    }
    let files = match base {
        0 => Vec::new(),
        n => core.store().bundle_files(id, n).await?,
    };
    let names: Vec<&str> = targets.iter().map(|n| n.name.as_str()).collect();
    let mut lines = vec![match names.as_slice() {
        [] => format!("{kind} {}: saved in the library, on no host", a.name),
        some => format!("{kind} {}: installed on {}", a.name, some.join(", ")),
    }];
    if !names.is_empty() {
        lines.push(
            "This runs code on those hosts. It replaces their copy, for new sessions only.".into(),
        );
    }
    let new = parse(&body)?;
    if kind == "mcp" {
        lines.push(
            "The document is checked; the server is not started until a session uses it.".into(),
        );
        if let Some(old) = old {
            let old = parse(old)?;
            let values = ["env", "headers", "args"]
                .iter()
                .any(|f| new.get(*f).is_some());
            if values
                && ["command", "url"]
                    .iter()
                    .any(|f| new.get(*f) != old.get(*f))
            {
                lines.push(
                    "Warning: its values and keys now go to another program or address.".into(),
                );
            }
        }
    }
    script_lines(&files, &mut lines);
    if let Some(old) = old.filter(|o| *o != body) {
        let (was, is) = (
            serde_json::to_string_pretty(&parse(old)?)?,
            serde_json::to_string_pretty(&new)?,
        );
        let diff = similar::TextDiff::from_lines(&was, &is);
        lines.push(format!("\nChanges:\n{}", diff.unified_diff()));
    }
    lines.push(format!("\n{}", serde_json::to_string_pretty(&new)?));
    Ok((
        lines.join("\n"),
        Change {
            kind,
            name: a.name.clone(),
            base,
            body: Some(body),
            manifest: (!files.is_empty()).then(|| manifest_hash(&files)),
            hosts: targets,
            remove: None,
        },
    ))
}

fn script_lines(files: &[BundleEntry], lines: &mut Vec<String>) {
    if files.is_empty() {
        return;
    }
    lines.push("\nScripts that go with it, unchanged (read them in Library):".into());
    for f in files {
        lines.push(format!("  {}  {} B  {}", f.path, f.size_bytes, f.sha256));
    }
}

/// `hooks.delete`: belai has no way to take a hook off a host from here.
async fn forget(core: &Core, it: &Item) -> Result<(String, Change)> {
    let on = holders(core, "hook", &it.row.name).await?;
    let on: Vec<String> = on.into_iter().map(|(n, _)| n.name).collect();
    let mut text = format!("hook {}: deleted from the library", it.row.name);
    if !on.is_empty() {
        text.push_str(&format!(
            "\nWarning: it stays and keeps running on {}. Remove it on the host.",
            on.join(", ")
        ));
    }
    Ok((text, Change::on(it, "hook")))
}

/// `mcp.remove`: a disabled version goes to every host that has the server,
/// and the item is deleted once none is left with the old one.
async fn remove(core: &Core, it: &Item) -> Result<(String, Change)> {
    let name = &it.row.name;
    let mut doc = parse(&it.latest().body)?;
    let off = doc["disabled"] == true;
    doc["disabled"] = json!(true);
    let body = vault::checked_library(core, &it.row.id, "mcp", name, &doc.to_string()).await?;
    let (mut now, mut later) = (Vec::new(), Vec::new());
    for (n, latest) in holders(core, "mcp", name).await? {
        let able = n.host.capabilities.takes_dispatch("library_install")
            && hosts::online(core, &n.id).await;
        if able {
            now.push(n);
        } else if !(off && latest) {
            later.push(n.name);
        }
    }
    if !now.is_empty() {
        allowed(core, "mcp").await?;
    }
    let mut lines = vec![format!("mcp {name}: removed")];
    if !now.is_empty() {
        let names: Vec<&str> = now.iter().map(|n| n.name.as_str()).collect();
        lines.push(format!(
            "Turned off for new sessions on {}. A disabled entry stays there.",
            names.join(", ")
        ));
    }
    if later.is_empty() {
        lines.push("Then deleted from the library, if every host did it.".into());
    } else {
        lines.push(format!(
            "Warning: {} cannot be reached now and keeps it. It stays in the library until \
             you remove it again with them online.",
            later.join(", ")
        ));
    }
    let mut change = Change::on(it, "mcp");
    if !now.is_empty() || !later.is_empty() {
        change.body = Some(body);
    }
    change.hosts = now;
    change.remove = Some(later);
    Ok((lines.join("\n"), change))
}

impl Change {
    /// Deleting the item, and nothing else.
    fn on(it: &Item, kind: &'static str) -> Self {
        Self {
            kind,
            name: it.row.name.clone(),
            base: it.latest().version,
            body: None,
            manifest: None,
            hosts: Vec::new(),
            remove: Some(Vec::new()),
        }
    }

    /// A hook that carries scripts to a host is confirmed by its name.
    pub(super) fn confirm(&self) -> Option<&str> {
        (self.manifest.is_some() && !self.hosts.is_empty()).then_some(self.name.as_str())
    }

    pub(super) async fn apply(&self, core: &Core) -> Result<String> {
        let (kind, name) = (self.kind, &self.name);
        let found = item(core, kind, name).await?;
        if found.as_ref().map_or(0, |i| i.latest().version) != self.base {
            bail!("{name} changed in the library since; read it again");
        }
        if !self.hosts.is_empty() {
            allowed(core, kind).await?;
        }
        let id = found.as_ref().map_or("", |i| i.row.id.as_str());
        let Some(body) = &self.body else {
            vault::delete_library(core, id).await?;
            self.record(core, "deleted").await?;
            return Ok(format!("{kind} {name} deleted from the library"));
        };
        let doc = parse(body)?;
        let about = match doc["description"].as_str() {
            Some(d) => d.to_string(),
            None => found
                .as_ref()
                .map_or(String::new(), |i| i.row.description.clone()),
        };
        let (id, version) = vault::save_library(core, id, kind, name, &about, body, "Tune").await?;
        self.record(core, &format!("saved as version {version}"))
            .await?;
        if let Some(seen) = &self.manifest {
            let files = core.store().bundle_files(&id, version).await?;
            if manifest_hash(&files) != *seen {
                bail!("the scripts are not the ones shown; nothing was installed");
            }
        }
        let mut sent = Vec::new();
        for n in &self.hosts {
            sent.push((n, self.send(core, n, &id, version).await));
        }
        let until = tokio::time::Instant::now() + INSTALL;
        let (mut said, mut all) = (Vec::new(), true);
        for (n, dispatch) in sent {
            let end = match dispatch {
                Ok(d) => answer(core, &d, until).await,
                Err(e) => Err(e),
            };
            match end {
                Ok(()) => said.push(format!("{}: installed", n.name)),
                Err(e) => {
                    all = false;
                    said.push(format!("{}: NOT installed, {e:#}", n.name));
                }
            }
        }
        let mut out = format!("{kind} {name} is version {version} in the library");
        for s in said {
            out.push_str(&format!("; {s}"));
        }
        if let Some(later) = &self.remove {
            if all && later.is_empty() {
                vault::delete_library(core, &id).await?;
                self.record(core, "deleted").await?;
                return Ok(format!(
                    "mcp {name} is off on every host and deleted from the library"
                ));
            }
            out.push_str("; kept in the library, disabled, because not every host turned it off");
            if !later.is_empty() {
                out.push_str(&format!(" (not reached: {})", later.join(", ")));
            }
        }
        Ok(out)
    }

    async fn send(&self, core: &Core, n: &Node, id: &str, version: i64) -> Result<String> {
        if self.manifest.is_some() {
            core.confirm_bundle_files(&n.id, id, version, &origin().label())
                .await?;
        }
        let item = LibraryRef {
            kind: self.kind.into(),
            id: id.into(),
            name: self.name.clone(),
            version,
            ..Default::default()
        };
        // Applying the proposal is the person's confirmation of the code.
        hosts::library_dispatch_with(
            core,
            &n.id,
            "library_install",
            vec![item],
            true,
            true,
            origin(),
        )
        .await
    }

    async fn record(&self, core: &Core, what: &str) -> Result<()> {
        core.audit_record(kls_store::audit::LedgerDraft {
            kind: "library".into(),
            actor: super::ACTOR.into(),
            actor_kind: "user".into(),
            msg: format!("{} {} {what}", self.kind, self.name),
            subject: json!({ "kind": self.kind, "name": self.name }),
            payload: json!({
                "before": self.base,
                "sha256": self.body.as_deref().map(crate::library_fs::sha),
                "hosts": self.hosts.iter().map(|n| &n.id).collect::<Vec<_>>(),
            }),
            ..Default::default()
        })
        .await?;
        Ok(())
    }
}

/// Waits for a host's answer to an install.
async fn answer(core: &Core, dispatch: &str, until: tokio::time::Instant) -> Result<()> {
    loop {
        let d = core
            .store()
            .dispatch(dispatch)
            .await?
            .ok_or_else(|| anyhow!("the install is gone"))?;
        match d.status.as_str() {
            "started" => return Ok(()),
            "failed" => bail!("{}", d.error),
            _ if tokio::time::Instant::now() >= until => {
                bail!("no answer yet; it may still install it, see Fleet")
            }
            _ => tokio::time::sleep(POLL).await,
        }
    }
}
