//! The library as files (docs/library.md): agents, crews, skills and the
//! other library items live in a git repository on disk, and the database
//! is an index of it.
//!
//! Layout under the library folder (`<data>/library` unless [`DIR`] names
//! another):
//! - `agents/<name>.md`: front matter (`name`, `description`, `display_name`,
//!   `tools`, `model`, `skills`, `meta`), the system prompt as the body.
//! - `crews/<name>.yaml`: name, description, process, members.
//! - `skills/<name>/SKILL.md`: the skill as written.
//! - `<kind>/<name>.md` for every other kind (`prompt`, `hook`, `mcp`...):
//!   front matter `kind`, `name`, `description`, then the body.
//!
//! A `:` in a name is `+` in its file name (`belai:security` is
//! `agents/belai+security.md`); the name in the file is the one that counts.
//!
//! [`reconcile`] keeps the two in step. An edit on disk is saved through the
//! same validators as an edit in the app (a file they refuse is left as it
//! is and not retried until it changes); deleting a file deletes the item.
//! A save in the app writes the file. Each pass that changed anything is one
//! git commit. The first pass, with an empty folder, writes out the whole
//! library.

use crate::Core;
use crate::vault::{self, AGENT_KIND, CREW_KIND, LIBRARY_KINDS};
use anyhow::{Context, Result, anyhow, bail};
use kls_store::library_fs::LibraryFsEntry;
use kls_store::vault::{AgentProfile, Crew, CrewMember};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Setting: `false` turns the library files off (the database alone).
pub const FILES: &str = "library.files";
/// Setting: the library folder (empty: `<data>/library`).
pub const DIR: &str = "library.dir";
/// Event after a pass that changed files or items.
pub const SYNCED: &str = "library.files_synced";

const AGENT_DIR: &str = "agents";
const CREW_DIR: &str = "crews";
const SKILL_DIR: &str = "skills";
const SKILL_FILE: &str = "SKILL.md";

/// Whether the library is kept as files.
pub async fn enabled(core: &Core) -> bool {
    !matches!(
        core.store().setting(FILES).await.ok().flatten().as_deref(),
        Some("false" | "off" | "0")
    )
}

/// The library folder.
pub async fn root(core: &Core) -> PathBuf {
    match core.store().setting(DIR).await.ok().flatten() {
        Some(d) if !d.trim().is_empty() => PathBuf::from(d.trim()),
        _ => core.data_dir().join("library"),
    }
}

/// Names this install in the index keys; kept in the data folder.
const ID_FILE: &str = "library.id";

/// This install's id, made on first use. Two processes starting together
/// agree on one: the file appears whole, and only once.
fn install_id(data: &Path) -> Result<String> {
    let path = data.join(ID_FILE);
    if !path.exists() {
        let id = uuid::Uuid::new_v4().to_string();
        let tmp = data.join(format!("{ID_FILE}.{id}"));
        std::fs::write(&tmp, &id).with_context(|| format!("writing {}", tmp.display()))?;
        let linked = std::fs::hard_link(&tmp, &path);
        if linked.is_err() && !path.exists() {
            // A filesystem without hard links.
            std::fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))?;
        }
        let _ = std::fs::remove_file(&tmp);
    }
    let id =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let id = id.trim();
    if id.is_empty() {
        bail!("{} is empty; delete it to make a new one", path.display());
    }
    Ok(id.to_string())
}

/// The index key of a folder: this install and where the folder is. The
/// same path on two machines that share a database is two folders.
fn folder_key(core: &Core, root: &Path) -> Result<String> {
    let at = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    Ok(format!("{}:{}", install_id(core.data_dir())?, at.display()))
}

/// The folder's index, and whether this is its first pass: nothing missing
/// from it is a deletion then.
///
/// Rows from before indexes were per folder go to the first folder that
/// holds a file as they describe it. Rows for files it does not hold may be
/// another machine's, so they are dropped, not read as deletions.
async fn index_of(
    core: &Core,
    folder: &str,
    root: &Path,
    disk: &BTreeMap<String, String>,
) -> Result<(HashMap<String, LibraryFsEntry>, bool)> {
    let s = core.store();
    let mut rows = s.library_fs_entries(folder).await?;
    let first = rows.is_empty();
    if first {
        let old = s.library_fs_entries("").await?;
        if old
            .iter()
            .any(|e| disk.get(&e.path).is_some_and(|t| sha(t) == e.sha256))
        {
            for e in old.iter().filter(|e| !root.join(&e.path).exists()) {
                s.delete_library_fs("", &e.path).await?;
            }
            s.claim_library_fs(folder).await?;
            rows = s.library_fs_entries(folder).await?;
        }
    }
    let index = rows.into_iter().map(|e| (e.path.clone(), e)).collect();
    Ok((index, first))
}

// ---- kinds other crates add ---------------------------------------------------

/// A kind of file another crate keeps in the library (the engine's
/// workflows): one file per item at `<dir>/<name>.<ext>`.
#[async_trait::async_trait]
pub trait FileKind: Send + Sync {
    /// The index kind (`workflow`).
    fn kind(&self) -> &'static str;
    /// The folder (`workflows`).
    fn dir(&self) -> &'static str;
    /// The file extension without the dot (`yaml`).
    fn ext(&self) -> &'static str;
    /// Whether the file can be put in force; changes nothing. `known_id` is
    /// the item it replaces.
    async fn check(
        &self,
        core: &Core,
        name: &str,
        text: &str,
        known_id: Option<&str>,
    ) -> Result<()>;

    /// Whether the accepted text is all there is of an item (its id is its
    /// name). Such a kind gives `activate` and none of `held`, `apply`,
    /// `remove` and `touches`.
    fn file_only(&self) -> bool {
        false
    }
    /// File-only: puts the accepted files (`(name, text)`, in name order) in
    /// force, all at once. An error leaves what was in force.
    fn activate(&self, _files: &[(String, String)]) -> Result<()> {
        Ok(())
    }
    /// File-only: before files from an older Keleustes are first taken in
    /// from `dir`.
    fn prepare(&self, _dir: &Path) {}

    /// Every item as `(id, name, file text)`.
    async fn held(&self, _core: &Core) -> Result<Vec<(String, String, String)>> {
        Ok(Vec::new())
    }
    /// Saves a file edited on disk; returns the item id.
    async fn apply(
        &self,
        _core: &Core,
        _name: &str,
        _text: &str,
        _known_id: Option<&str>,
    ) -> Result<String> {
        bail!("{} files are not stored items", self.kind())
    }
    /// Deletes the item whose file was deleted.
    async fn remove(&self, _core: &Core, _id: &str) -> Result<bool> {
        Ok(false)
    }
    /// Whether an event means the files may be behind.
    fn touches(&self, _event_kind: &str) -> bool {
        false
    }
    /// What saving `text` at `name` (or deleting it) does beyond the file, for
    /// the person asked about it.
    async fn effect(&self, _core: &Core, _name: &str, _text: Option<&str>) -> Result<String> {
        Ok(String::new())
    }
}

type Fixed = Arc<dyn Fn() -> Vec<(String, String)> + Send + Sync>;

static EXTRAS: std::sync::RwLock<Vec<Arc<dyn FileKind>>> = std::sync::RwLock::new(Vec::new());
static FIXED: std::sync::RwLock<Vec<(&'static str, Fixed)>> = std::sync::RwLock::new(Vec::new());

/// Adds a kind (once per kind; a second registration replaces the first).
pub fn register(k: Arc<dyn FileKind>) {
    let mut v = EXTRAS.write().unwrap_or_else(|e| e.into_inner());
    v.retain(|x| x.kind() != k.kind());
    v.push(k);
}

/// Read-only files written under `builtin/` on every pass (the builtin
/// agents and crews, the recommendation rules): `(path under builtin/,
/// text)`. Copying one into the library makes it yours. `owner` names the
/// crate that adds them (once per owner; a second registration replaces
/// the first).
pub fn register_builtins(owner: &'static str, f: Fixed) {
    let mut v = FIXED.write().unwrap_or_else(|e| e.into_inner());
    v.retain(|(o, _)| *o != owner);
    v.push((owner, f));
}

fn extras() -> Vec<Arc<dyn FileKind>> {
    EXTRAS.read().map(|v| v.clone()).unwrap_or_default()
}

fn extra(kind: &str) -> Option<Arc<dyn FileKind>> {
    extras().into_iter().find(|x| x.kind() == kind)
}

/// The builtin folder.
pub const BUILTIN_DIR: &str = "builtin";

// ---- paths ------------------------------------------------------------------

fn stem(name: &str) -> String {
    name.replace(':', "+")
}

fn unstem(stem: &str) -> String {
    stem.replace('+', ":")
}

/// Where an item of `kind` named `name` lives, relative to the folder.
pub fn path_for(kind: &str, name: &str) -> String {
    let s = stem(name);
    match kind {
        AGENT_KIND => format!("{AGENT_DIR}/{s}.md"),
        CREW_KIND => format!("{CREW_DIR}/{s}.yaml"),
        "skill" => format!("{SKILL_DIR}/{s}/{SKILL_FILE}"),
        k => match extra(k) {
            Some(x) => format!("{}/{s}.{}", x.dir(), x.ext()),
            None => format!("{k}/{s}.md"),
        },
    }
}

/// The kind and name a path holds, if it is a library file.
pub fn kind_of_path(path: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = path.split('/').collect();
    match parts.as_slice() {
        [AGENT_DIR, f] => Some((AGENT_KIND.into(), unstem(f.strip_suffix(".md")?))),
        [CREW_DIR, f] => Some((CREW_KIND.into(), unstem(f.strip_suffix(".yaml")?))),
        [SKILL_DIR, d, f] if *f == SKILL_FILE => Some(("skill".into(), unstem(d))),
        [k, f] if LIBRARY_KINDS.contains(k) && *k != "skill" => {
            Some(((*k).into(), unstem(f.strip_suffix(".md")?)))
        }
        [d, f] => {
            let x = extras().into_iter().find(|x| x.dir() == *d)?;
            let n = f.strip_suffix(x.ext())?.strip_suffix('.')?;
            Some((x.kind().into(), unstem(n)))
        }
        _ => None,
    }
    .filter(|(_, n)| !n.is_empty())
}

pub fn sha(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

// ---- front matter -------------------------------------------------------------

fn one_line(s: &str) -> String {
    s.replace(['\n', '\r'], " ").trim().to_string()
}

/// `(fields, body)` of a `---` front matter document. Values are one line
/// each; a missing front matter gives no fields and the whole text.
fn front_matter(text: &str) -> (BTreeMap<String, String>, String) {
    let t = text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .replace("\r\n", "\n");
    let Some(rest) = t.strip_prefix("---\n") else {
        return (BTreeMap::new(), t);
    };
    let Some(end) = rest.find("\n---") else {
        return (BTreeMap::new(), t.clone());
    };
    let (head, tail) = rest.split_at(end);
    let body = tail
        .strip_prefix("\n---")
        .unwrap_or(tail)
        .strip_prefix('\n')
        .unwrap_or_default()
        .to_string();
    let mut out = BTreeMap::new();
    for line in head.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let v = v.trim();
            let v = v
                .strip_prefix('"')
                .and_then(|x| x.strip_suffix('"'))
                .unwrap_or(v);
            out.insert(k.trim().to_string(), v.to_string());
        }
    }
    (out, body)
}

fn list(s: &str) -> Vec<String> {
    s.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(|x| x.trim().trim_matches('"').to_string())
        .filter(|x| !x.is_empty())
        .collect()
}

// ---- agents -------------------------------------------------------------------

/// An agent as a Claude-style Markdown file. `skills` comes out of the
/// profile's routing extras so it can be read and edited on its own line.
pub fn render_agent(a: &AgentProfile) -> String {
    let mut meta: Value = serde_json::from_str(&a.meta_json).unwrap_or(Value::Null);
    let skills: Vec<String> = meta
        .get("skills")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    if let Some(m) = meta.as_object_mut() {
        m.remove("skills");
    }
    let model = match (a.provider.trim(), a.model.trim()) {
        ("", m) => m.to_string(),
        (p, "") => format!("{p}/"),
        (p, m) => format!("{p}/{m}"),
    };
    let mut s = format!("---\nname: {}\n", a.name);
    let mut put = |k: &str, v: &str| {
        if !v.trim().is_empty() {
            s.push_str(&format!("{k}: {}\n", one_line(v)));
        }
    };
    put("description", &a.description);
    put("display_name", &a.display_name);
    put("tools", &a.tools.join(", "));
    put("model", &model);
    put("skills", &skills.join(", "));
    if meta.as_object().is_some_and(|m| !m.is_empty()) {
        put("meta", &meta.to_string());
    }
    s.push_str("---\n");
    s.push_str(&a.prompt);
    if !a.prompt.ends_with('\n') && !a.prompt.is_empty() {
        s.push('\n');
    }
    s
}

/// Reads [`render_agent`] output onto `base` (the saved profile, which
/// keeps its id and avatar).
pub fn parse_agent(text: &str, path_name: &str, base: &AgentProfile) -> Result<AgentProfile> {
    let (f, body) = front_matter(text);
    let mut a = base.clone();
    a.name = f
        .get("name")
        .cloned()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| path_name.to_string());
    a.description = f.get("description").cloned().unwrap_or_default();
    a.display_name = f.get("display_name").cloned().unwrap_or_default();
    a.tools = f.get("tools").map(|t| list(t)).unwrap_or_default();
    let model = f.get("model").cloned().unwrap_or_default();
    (a.provider, a.model) = match model.split_once('/') {
        Some((p, m)) => (p.trim().to_string(), m.trim().to_string()),
        None => (String::new(), model.trim().to_string()),
    };
    let mut meta = match f.get("meta").map(|m| m.trim()).filter(|m| !m.is_empty()) {
        Some(m) => serde_json::from_str::<Value>(m).context("meta is not one line of JSON")?,
        None => json!({}),
    };
    if !meta.is_object() {
        bail!("meta is not a JSON object");
    }
    let skills = f.get("skills").map(|s| list(s)).unwrap_or_default();
    if !skills.is_empty() {
        meta["skills"] = json!(skills);
    }
    a.meta_json = if meta.as_object().is_some_and(|m| m.is_empty()) {
        String::new()
    } else {
        meta.to_string()
    };
    a.prompt = body.trim_end_matches('\n').to_string();
    Ok(a)
}

// ---- crews --------------------------------------------------------------------

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct CrewFile {
    name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    process: String,
    #[serde(default)]
    members: Vec<CrewMember>,
}

pub fn render_crew(c: &Crew) -> String {
    serde_norway::to_string(&CrewFile {
        name: c.name.clone(),
        description: c.description.clone(),
        process: c.process.clone(),
        members: c.members.clone(),
    })
    .unwrap_or_default()
}

pub fn parse_crew(text: &str, path_name: &str, base: &Crew) -> Result<Crew> {
    let f: CrewFile = serde_norway::from_str(text).context("the crew file is not valid YAML")?;
    let mut c = base.clone();
    c.name = if f.name.trim().is_empty() {
        path_name.to_string()
    } else {
        f.name
    };
    c.description = f.description;
    c.process = f.process;
    c.members = f.members;
    Ok(c)
}

// ---- other items --------------------------------------------------------------

/// A library item's file: a skill is its SKILL.md as written; any other
/// kind gets a small front matter.
pub fn render_item(kind: &str, name: &str, description: &str, body: &str) -> String {
    if kind == "skill" {
        return body.to_string();
    }
    format!(
        "---\nkind: {kind}\nname: {name}\ndescription: {}\n---\n{body}",
        one_line(description)
    )
}

/// `(name, description, body)` of an item file.
pub fn parse_item(kind: &str, path_name: &str, text: &str) -> (String, String, String) {
    let (f, body) = front_matter(text);
    let desc = f.get("description").cloned().unwrap_or_default();
    if kind == "skill" {
        // The skill keeps its own front matter; its folder names it.
        return (path_name.to_string(), desc, text.to_string());
    }
    let name = f
        .get("name")
        .cloned()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| path_name.to_string());
    (name, desc, body)
}

// ---- what the database holds ----------------------------------------------------

/// One item as the database holds it, rendered.
#[derive(Clone, Debug)]
struct Held {
    kind: String,
    id: String,
    path: String,
    text: String,
}

async fn held(core: &Core) -> Result<Vec<Held>> {
    let s = core.store();
    let mut out = Vec::new();
    for a in s.agent_profiles().await? {
        out.push(Held {
            kind: AGENT_KIND.into(),
            path: path_for(AGENT_KIND, &a.name),
            text: render_agent(&a),
            id: a.id,
        });
    }
    for c in s.crews().await? {
        out.push(Held {
            kind: CREW_KIND.into(),
            path: path_for(CREW_KIND, &c.name),
            text: render_crew(&c),
            id: c.id,
        });
    }
    for it in s.library_items("").await? {
        // Versioned backups of profiles and crews are not files of their own.
        if !LIBRARY_KINDS.contains(&it.kind.as_str()) {
            continue;
        }
        let body = s
            .library_latest(&it.id)
            .await?
            .map(|v| v.body)
            .unwrap_or_default();
        out.push(Held {
            path: path_for(&it.kind, &it.name),
            text: render_item(&it.kind, &it.name, &it.description, &body),
            kind: it.kind,
            id: it.id,
        });
    }
    for x in extras() {
        let items = if x.file_only() {
            let files = accepted_files(core, x.kind()).await?;
            files.into_iter().map(|(n, t)| (n.clone(), n, t)).collect()
        } else {
            x.held(core).await?
        };
        for (id, name, text) in items {
            out.push(Held {
                kind: x.kind().into(),
                path: path_for(x.kind(), &name),
                text,
                id,
            });
        }
    }
    Ok(out)
}

// ---- applying a file --------------------------------------------------------------

/// The profile an agent file holds, over the saved one.
async fn agent_from(
    core: &Core,
    name: &str,
    text: &str,
    known_id: Option<&str>,
) -> Result<AgentProfile> {
    let s = core.store();
    let base = match known_id {
        Some(id) => s.agent_profile(id).await?,
        None => None,
    };
    let base = match base {
        Some(b) => b,
        None => s.agent_profile_by_name(name).await?.unwrap_or_default(),
    };
    parse_agent(text, name, &base)
}

/// The crew a crew file holds, over the saved one.
async fn crew_from(core: &Core, name: &str, text: &str, known_id: Option<&str>) -> Result<Crew> {
    let crews = core.store().crews().await?;
    let base = known_id
        .and_then(|id| crews.iter().find(|c| c.id == id))
        .or_else(|| crews.iter().find(|c| c.name == name))
        .cloned()
        .unwrap_or_default();
    parse_crew(text, name, &base)
}

/// The library item a file replaces; empty when it is gone.
async fn item_id(core: &Core, known_id: Option<&str>) -> Result<String> {
    Ok(match known_id {
        Some(id) if core.store().library_item(id).await?.is_some() => id.to_string(),
        _ => String::new(),
    })
}

/// Saves the file at `path` through the app's own save (and validators).
/// Returns the item id.
async fn apply(
    core: &Core,
    path: &str,
    text: &str,
    known: Option<&LibraryFsEntry>,
) -> Result<String> {
    let (kind, path_name) = kind_of_path(path).ok_or_else(|| anyhow!("not a library file"))?;
    let known_id = known
        .map(|e| e.item_id.as_str())
        .filter(|id| !id.is_empty());
    match kind.as_str() {
        AGENT_KIND => {
            let a = agent_from(core, &path_name, text, known_id).await?;
            Ok(vault::save_agent(core, &a).await?.id)
        }
        CREW_KIND => {
            let c = crew_from(core, &path_name, text, known_id).await?;
            Ok(vault::save_crew(core, &c).await?.id)
        }
        k if extra(k).is_some() => {
            let x = extra(k).expect("checked");
            x.check(core, &path_name, text, known_id).await?;
            if x.file_only() {
                core.store().accept(k, path, text, &sha(text)).await?;
                return Ok(path_name);
            }
            x.apply(core, &path_name, text, known_id).await
        }
        k => {
            let (name, desc, body) = parse_item(k, &path_name, text);
            let id = item_id(core, known_id).await?;
            let (id, _) =
                vault::save_library(core, &id, k, &name, &desc, &body, "edited on disk").await?;
            Ok(id)
        }
    }
}

/// Whether this process keeps files of `kind`. An index entry of a kind
/// another crate adds is left alone until that crate registers it (a
/// `keleustes library sync` before the engine has): its file is not read
/// here, so it must not look deleted.
fn known_kind(kind: &str) -> bool {
    kind != models::KIND
        && (matches!(kind, AGENT_KIND | CREW_KIND)
            || LIBRARY_KINDS.contains(&kind)
            || extra(kind).is_some())
}

async fn remove_item(core: &Core, kind: &str, id: &str) -> Result<bool> {
    match kind {
        k if accepted::file_only(k) => core.store().remove_accepted(&path_for(k, id)).await,
        k if extra(k).is_some() => extra(k).expect("checked").remove(core, id).await,
        AGENT_KIND => vault::delete_agent(core, id).await,
        CREW_KIND => vault::delete_crew(core, id).await,
        _ => vault::delete_library(core, id).await,
    }
}

// ---- the folder -----------------------------------------------------------------

fn walk(root: &Path, dir: &Path, out: &mut Vec<String>, depth: usize) {
    if depth > 3 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        if p.is_dir() {
            walk(root, &p, out, depth + 1);
        } else if let Ok(rel) = p.strip_prefix(root) {
            let rel = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().to_string())
                .collect::<Vec<_>>()
                .join("/");
            if kind_of_path(&rel).is_some() {
                out.push(rel);
            }
        }
    }
}

/// Every file under `dir`, relative to `root`.
fn all_files(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            all_files(root, &p, out);
        } else if let Ok(rel) = p.strip_prefix(root) {
            out.push(
                rel.components()
                    .map(|c| c.as_os_str().to_string_lossy().to_string())
                    .collect::<Vec<_>>()
                    .join("/"),
            );
        }
    }
}

/// Larger files are not read in.
const MAX_FILE: u64 = 1 << 20;

/// The library files on disk with their text (files over 1 MiB are skipped).
fn files_on_disk(root: &Path) -> BTreeMap<String, String> {
    let mut paths = Vec::new();
    walk(root, root, &mut paths, 0);
    let mut out = BTreeMap::new();
    for p in paths {
        let full = root.join(&p);
        if std::fs::metadata(&full).is_ok_and(|m| m.len() <= MAX_FILE)
            && let Ok(t) = std::fs::read_to_string(&full)
        {
            out.insert(p, t);
        }
    }
    out
}

fn write_file(root: &Path, rel: &str, text: &str) -> Result<()> {
    let p = root.join(rel);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    // Whole or not at all. A linked file is replaced where it really is.
    let p = std::fs::canonicalize(&p).unwrap_or(p);
    let tmp = p.with_file_name(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let done = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &p));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done.with_context(|| format!("writing {rel}"))
}

fn remove_file(root: &Path, rel: &str) {
    let p = root.join(rel);
    let _ = std::fs::remove_file(&p);
    // A skill's folder goes with its SKILL.md when nothing else is in it.
    if let Some(d) = p.parent()
        && d != root
    {
        let _ = std::fs::remove_dir(d);
    }
}

fn git(root: &Path, args: &[&str]) -> Option<std::process::Output> {
    let prog = std::env::var("KELEUSTES_GIT").unwrap_or_else(|_| "git".into());
    std::process::Command::new(prog)
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "user.name=Keleustes",
            "-c",
            "user.email=keleustes@localhost",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .ok()
}

/// Commits everything in the folder (a repository of its own, made here if
/// need be). Without git the files are kept all the same.
fn commit(root: &Path, message: &str) -> bool {
    if !root.join(".git").exists() {
        match git(root, &["init", "-q"]) {
            Some(o) if o.status.success() => {}
            _ => return false,
        }
    }
    let added = git(root, &["add", "-A"]).is_some_and(|o| o.status.success());
    added && git(root, &["commit", "-q", "-m", message]).is_some_and(|o| o.status.success())
}

// ---- reconcile -------------------------------------------------------------------

/// What a pass did.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Report {
    /// Files written from the database.
    pub written: Vec<String>,
    /// Files saved into the database (edited on disk).
    pub read: Vec<String>,
    /// Files refused by the validators: `(path, reason)`.
    pub refused: Vec<(String, String)>,
    /// Items deleted because their file was deleted.
    pub deleted: Vec<String>,
    /// Files removed because their item was deleted.
    pub removed: Vec<String>,
    /// Builtin copies written or removed under `builtin/`.
    pub builtins: usize,
    pub committed: bool,
}

impl Report {
    pub fn changed(&self) -> bool {
        !(self.written.is_empty()
            && self.read.is_empty()
            && self.deleted.is_empty()
            && self.removed.is_empty()
            && self.builtins == 0)
    }

    fn message(&self) -> String {
        let mut parts = Vec::new();
        let mut add = |what: &str, v: &[String]| {
            if !v.is_empty() {
                parts.push(format!("{what} {}", v.join(", ")));
            }
        };
        add("edited on disk:", &self.read);
        add("deleted on disk:", &self.deleted);
        add("saved:", &self.written);
        add("removed:", &self.removed);
        if self.builtins > 0 {
            parts.push(format!("builtin copies: {}", self.builtins));
        }
        let s = parts.join("; ");
        if s.chars().count() > 200 {
            format!("{}...", s.chars().take(200).collect::<String>())
        } else {
            s
        }
    }
}

/// One pass between the folder and the database. Files edited on disk are
/// read first, so an edit is never overwritten by the item it replaces.
pub async fn reconcile(core: &Core) -> Result<Report> {
    pass(core, true).await
}

/// One pass at a time: a save from the Library screen runs its own pass
/// while the background loop may be running one.
static PASS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// [`reconcile`]; with `db` false only the folder is read (the poll), and
/// the database side runs only when the folder changed.
async fn pass(core: &Core, db: bool) -> Result<Report> {
    let _one = PASS.lock().await;
    pass_locked(core, db).await
}

/// [`pass`], by a caller holding [`PASS`].
async fn pass_locked(core: &Core, db: bool) -> Result<Report> {
    let mut rep = Report::default();
    if !enabled(core).await {
        return Ok(rep);
    }
    let root = root(core).await;
    std::fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
    let s = core.store();
    let folder = folder_key(core, &root)?;
    let disk = files_on_disk(&root);
    // The first pass has nothing to compare with: nothing on disk is a
    // deletion, and a file already there is read in.
    let (mut index, first) = index_of(core, &folder, &root, &disk).await?;

    // 1. Disk to database.
    for (path, text) in &disk {
        let h = sha(text);
        let known = index.get(path);
        if known.is_some_and(|e| e.sha256 == h || e.refused_sha256 == h) {
            continue;
        }
        let kind = kind_of_path(path).map(|k| k.0).unwrap_or_default();
        match apply(core, path, text, known).await {
            Ok(id) => {
                rep.read.push(path.clone());
                let e = LibraryFsEntry {
                    path: path.clone(),
                    kind,
                    item_id: id,
                    sha256: h,
                    ..Default::default()
                };
                s.put_library_fs(&folder, &e).await?;
                index.insert(path.clone(), e);
            }
            Err(err) => {
                let reason = refuse(core, &mut rep, path, &err).await?;
                let mut e = known.cloned().unwrap_or(LibraryFsEntry {
                    path: path.clone(),
                    kind,
                    ..Default::default()
                });
                e.refused_sha256 = h;
                e.refused_reason = reason;
                s.put_library_fs(&folder, &e).await?;
                index.insert(path.clone(), e);
            }
        }
    }
    // models.yaml: the model tiers, kept in the settings.
    let models_text = std::fs::read_to_string(root.join(models::PATH)).ok();
    if let Some(t) = &models_text {
        let h = sha(t);
        let known = index.get(models::PATH).cloned();
        if known
            .as_ref()
            .is_none_or(|e| e.sha256 != h && e.refused_sha256 != h)
        {
            match apply_models(core, t).await {
                Ok(()) => {
                    rep.read.push(models::PATH.into());
                    let e = models_entry(h);
                    s.put_library_fs(&folder, &e).await?;
                    index.insert(e.path.clone(), e);
                }
                Err(err) => {
                    let mut e = known.unwrap_or_else(|| models_entry(String::new()));
                    e.refused_sha256 = h;
                    e.refused_reason = refuse(core, &mut rep, models::PATH, &err).await?;
                    s.put_library_fs(&folder, &e).await?;
                    index.insert(e.path.clone(), e);
                }
            }
        }
    }
    if !first {
        let gone: Vec<LibraryFsEntry> = index
            .values()
            .filter(|e| known_kind(&e.kind) && !disk.contains_key(&e.path))
            .cloned()
            .collect();
        for e in gone {
            if !e.item_id.is_empty() {
                match remove_item(core, &e.kind, &e.item_id).await {
                    Ok(true) => rep.deleted.push(e.path.clone()),
                    Ok(false) => {}
                    // Not deletable now (a workflow with active runs): the
                    // file is written again from the item below.
                    Err(err) => {
                        refuse(core, &mut rep, &e.path, &err).await?;
                        continue;
                    }
                }
            }
            s.delete_library_fs(&folder, &e.path).await?;
            index.remove(&e.path);
        }
    }

    let in_force: Vec<String> = rep
        .read
        .iter()
        .chain(&rep.deleted)
        .filter(|p| accepted::only_files(p))
        .cloned()
        .collect();
    if !in_force.is_empty() {
        accepted::announce(core, &in_force).await?;
    }

    // 2. Database to disk.
    if !(db || first || !rep.read.is_empty() || !rep.deleted.is_empty() || !rep.refused.is_empty())
    {
        return Ok(rep);
    }
    let items = held(core).await?;
    accepted::note(core, &items).await?;
    let live: BTreeSet<(String, String)> = items
        .iter()
        .map(|h| (h.kind.clone(), h.id.clone()))
        .collect();
    for h in &items {
        // The file this item was last synced to, if it moved (a rename).
        let old = index
            .values()
            .find(|e| e.kind == h.kind && e.item_id == h.id && e.path != h.path)
            .cloned();
        if let Some(o) = old {
            remove_file(&root, &o.path);
            s.delete_library_fs(&folder, &o.path).await?;
            index.remove(&o.path);
            rep.removed.push(o.path);
        }
        let want = sha(&h.text);
        let known = index.get(&h.path);
        // A refused edit stays on disk until the person fixes it.
        if known.is_some_and(|e| {
            !e.refused_sha256.is_empty()
                && disk.get(&h.path).map(|t| sha(t)) == Some(e.refused_sha256.clone())
        }) {
            continue;
        }
        let on_disk = std::fs::read_to_string(root.join(&h.path)).ok();
        if on_disk.as_deref() != Some(h.text.as_str()) {
            write_file(&root, &h.path, &h.text)?;
            // A file just read in and normalised is not news.
            if !rep.read.contains(&h.path) {
                rep.written.push(h.path.clone());
            }
        }
        if known.is_none_or(|e| e.sha256 != want || e.item_id != h.id) {
            let e = LibraryFsEntry {
                path: h.path.clone(),
                kind: h.kind.clone(),
                item_id: h.id.clone(),
                sha256: want,
                ..Default::default()
            };
            s.put_library_fs(&folder, &e).await?;
            index.insert(h.path.clone(), e);
        }
    }
    // Items deleted in the app take their files with them.
    let orphans: Vec<LibraryFsEntry> = index
        .values()
        .filter(|e| {
            known_kind(&e.kind)
                && !e.item_id.is_empty()
                && !live.contains(&(e.kind.clone(), e.item_id.clone()))
        })
        .cloned()
        .collect();
    for mut e in orphans {
        // A broken edit of a file with no version in force is all there is
        // of it: left for the person to fix.
        if accepted::file_only(&e.kind)
            && disk
                .get(&e.path)
                .is_some_and(|t| sha(t) == e.refused_sha256)
        {
            e.item_id.clear();
            s.put_library_fs(&folder, &e).await?;
            continue;
        }
        remove_file(&root, &e.path);
        s.delete_library_fs(&folder, &e.path).await?;
        rep.removed.push(e.path);
    }
    // builtin/: read-only copies of what Keleustes ships (agents, crews,
    // recommendation rules).
    let fixed: Vec<Fixed> = FIXED
        .read()
        .map(|v| v.iter().map(|(_, f)| f.clone()).collect())
        .unwrap_or_default();
    if !fixed.is_empty() {
        let want: BTreeMap<String, String> = fixed
            .iter()
            .flat_map(|f| f())
            .map(|(p, t)| (format!("{BUILTIN_DIR}/{p}"), t))
            .collect();
        for (p, t) in &want {
            if std::fs::read_to_string(root.join(p)).ok().as_deref() != Some(t.as_str()) {
                write_file(&root, p, t)?;
                rep.builtins += 1;
            }
        }
        let mut have = Vec::new();
        all_files(&root, &root.join(BUILTIN_DIR), &mut have);
        for p in have.into_iter().filter(|p| !want.contains_key(p)) {
            remove_file(&root, &p);
            rep.builtins += 1;
        }
    }
    // models.yaml from the settings, unless an edit there was refused.
    let doc = core.settings_doc().await?;
    let want = models::render(&doc, models_text.as_deref());
    let pending = index.get(models::PATH).is_some_and(|e| {
        !e.refused_sha256.is_empty()
            && models_text.as_deref().map(sha) == Some(e.refused_sha256.clone())
    });
    if !pending {
        if models_text.as_deref() != Some(want.as_str()) {
            write_file(&root, models::PATH, &want)?;
            if !rep.read.iter().any(|p| p == models::PATH) {
                rep.written.push(models::PATH.into());
            }
        }
        // Noted when it changed here: its notes for people differ between
        // the folders on one database.
        if rep
            .read
            .iter()
            .chain(&rep.written)
            .any(|p| p == models::PATH)
            || s.accepted(models::PATH).await?.is_none()
        {
            s.accept(models::KIND, models::PATH, &want, &sha(&want))
                .await?;
        }
        if index
            .get(models::PATH)
            .is_none_or(|e| e.sha256 != sha(&want))
        {
            s.put_library_fs(&folder, &models_entry(sha(&want))).await?;
        }
    }

    if rep.changed() {
        let msg = if first && rep.read.is_empty() {
            "Write the library out of the database".to_string()
        } else {
            rep.message()
        };
        rep.committed = commit(&root, &msg);
        if !rep.read.is_empty() || !rep.deleted.is_empty() {
            core.audit_record(kls_store::audit::LedgerDraft {
                kind: "library".into(),
                actor: "owner".into(),
                actor_kind: "user".into(),
                msg: format!("library files changed on disk: {}", rep.message()),
                subject: json!({ "folder": root.display().to_string() }),
                payload: json!({ "read": rep.read, "deleted": rep.deleted }),
                ..Default::default()
            })
            .await?;
        }
    }
    if rep.changed() || !rep.refused.is_empty() {
        core.emit(SYNCED, &root.display().to_string(), &json!(rep))
            .await?;
    }
    Ok(rep)
}

// ---- the Library screen's file view -----------------------------------------------

/// Where a file in the folder stands against the database.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "reason", rename_all = "snake_case")]
pub enum FileStatus {
    /// The database holds what the file says.
    Synced,
    /// Edited and not read in yet (the next pass reads it).
    Waiting,
    /// The validators refused this text; the reason.
    Refused(String),
    /// A builtin copy under `builtin/`: rewritten every pass.
    ReadOnly,
}

/// A file in the library folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FileState {
    /// Relative to the folder, with `/` separators.
    pub path: String,
    /// The kind it holds (`agent`, `crew`, `workflow`, `models`, ...), or
    /// `builtin`.
    pub kind: String,
    pub status: FileStatus,
    /// Whether [`restore`] has a version to go back to.
    pub restorable: bool,
}

/// The folder and every file in it the library reads, in path order.
pub async fn files(core: &Core) -> Result<(PathBuf, Vec<FileState>)> {
    let root = root(core).await;
    let index: HashMap<String, LibraryFsEntry> = core
        .store()
        .library_fs_entries(&folder_key(core, &root)?)
        .await?
        .into_iter()
        .map(|e| (e.path.clone(), e))
        .collect();
    let marks: HashMap<String, (String, bool)> = core
        .store()
        .accepted_marks()
        .await?
        .into_iter()
        .map(|m| (m.path, (m.sha256, m.has_prev)))
        .collect();
    if !enabled(core).await {
        // The database alone: every item is as it is in force.
        let mut out: Vec<FileState> = held(core)
            .await?
            .into_iter()
            .map(|h| FileState {
                restorable: marks
                    .get(&h.path)
                    .is_some_and(|(now, prev)| *prev || *now != sha(&h.text)),
                path: h.path,
                kind: h.kind,
                status: FileStatus::Synced,
            })
            .collect();
        out.sort_by(|a, b| a.path.cmp(&b.path));
        return Ok((root, out));
    }
    let mut disk = files_on_disk(&root);
    if let Ok(t) = std::fs::read_to_string(root.join(models::PATH)) {
        disk.insert(models::PATH.into(), t);
    }
    let mut out: Vec<FileState> = disk
        .iter()
        .map(|(path, text)| {
            let h = sha(text);
            let status = match index.get(path) {
                Some(e) if e.sha256 == h => FileStatus::Synced,
                Some(e) if e.refused_sha256 == h => FileStatus::Refused(e.refused_reason.clone()),
                _ => FileStatus::Waiting,
            };
            let kind = if path == models::PATH {
                models::KIND.to_string()
            } else {
                kind_of_path(path).map(|k| k.0).unwrap_or_default()
            };
            FileState {
                path: path.clone(),
                kind,
                status,
                restorable: marks
                    .get(path)
                    .is_some_and(|(now, prev)| *prev || *now != h),
            }
        })
        .collect();
    let mut fixed = Vec::new();
    all_files(&root, &root.join(BUILTIN_DIR), &mut fixed);
    out.extend(fixed.into_iter().map(|path| FileState {
        path,
        kind: BUILTIN_DIR.into(),
        status: FileStatus::ReadOnly,
        restorable: false,
    }));
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((root, out))
}

/// A relative path inside the folder: no `..`, no root, no hidden part.
fn inside(path: &str) -> Result<()> {
    let bad = path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path
            .split('/')
            .any(|p| p.is_empty() || p == ".." || p.starts_with('.'));
    if bad {
        bail!("{path:?} is not a path inside the library folder");
    }
    Ok(())
}

/// Whether the screen may write `path`: a library file or models.yaml,
/// and not a builtin copy.
pub fn writable(path: &str) -> Result<()> {
    inside(path)?;
    if path.split('/').next() == Some(BUILTIN_DIR) {
        bail!(
            "builtin/ is read-only: copy the file to the same path without builtin/ to change it"
        );
    }
    if path != models::PATH && kind_of_path(path).is_none() {
        bail!("{path} is not a library file (see the layout in docs/library.md)");
    }
    Ok(())
}

/// The text of a file in the folder; with `library.files` off, of the item
/// it would hold.
pub async fn read(core: &Core, path: &str) -> Result<String> {
    inside(path)?;
    if !enabled(core).await {
        return working(core, path)
            .await?
            .ok_or_else(|| anyhow!("the library has no {path}"));
    }
    let p = root(core).await.join(path);
    std::fs::read_to_string(&p).with_context(|| format!("reading {path}"))
}

fn models_entry(sha256: String) -> LibraryFsEntry {
    LibraryFsEntry {
        path: models::PATH.into(),
        kind: models::KIND.into(),
        item_id: models::KIND.into(),
        sha256,
        ..Default::default()
    }
}

/// Saves models.yaml into the settings (validated and audited there).
async fn apply_models(core: &Core, text: &str) -> Result<()> {
    let doc = core.settings_doc().await?;
    let changes = models::changes(text, &doc)?;
    if !changes.is_empty() {
        core.settings_save_as(doc.revision, changes, "owner:library-file")
            .await?;
    }
    Ok(())
}

/// Records a refused file: in the report and the audit ledger.
async fn refuse(core: &Core, rep: &mut Report, path: &str, err: &anyhow::Error) -> Result<String> {
    let reason = format!("{err:#}");
    rep.refused.push((path.to_string(), reason.clone()));
    core.audit_record(kls_store::audit::LedgerDraft {
        kind: "library".into(),
        actor: "owner".into(),
        actor_kind: "user".into(),
        msg: format!("library file {path} refused: {reason}"),
        subject: json!({ "path": path }),
        payload: json!({ "path": path, "reason": reason, "outcome": "refused" }),
        ..Default::default()
    })
    .await?;
    Ok(reason)
}

/// Events after which the database holds something the files do not.
fn touches_library(kind: &str) -> bool {
    matches!(
        kind,
        vault::kinds::LIBRARY_SAVED
            | vault::kinds::LIBRARY_DELETED
            | vault::kinds::AGENT_SAVED
            | vault::kinds::AGENT_DELETED
            | vault::kinds::CREW_SAVED
            | vault::kinds::CREW_DELETED
            | crate::audit::kinds::SETTINGS_SAVED
            | ACCEPTED
    ) || extras().iter().any(|x| x.touches(kind))
}

/// How often the folder is read for edits.
pub const POLL: Duration = Duration::from_secs(3);

/// Keeps the folder and the database in step for the life of the process:
/// a pass at start, after every library save, and every [`POLL`].
pub fn start(core: &Core) -> tokio::task::JoinHandle<()> {
    let core = core.clone();
    tokio::spawn(async move {
        let mut bus = core.subscribe();
        let mut tick = tokio::time::interval(POLL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut full = true;
        loop {
            // Another process may have changed what is in force; with
            // library.files off the pass does nothing.
            if full && let Err(e) = activate(&core).await {
                tracing::warn!("library files: {e:#}");
            }
            if let Err(e) = pass(&core, full).await {
                tracing::warn!("library files: {e:#}");
            }
            full = loop {
                tokio::select! {
                    _ = tick.tick() => break false,
                    ev = bus.recv() => match ev {
                        Ok(ev) if touches_library(&ev.kind) => break true,
                        Ok(_) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => break true,
                        Err(_) => return,
                    },
                }
            };
        }
    })
}

mod accepted;
pub mod models;

pub use accepted::{
    ACCEPTED, accepted_files, activate, apply_text, check, delete, effect, load, previous, restore,
    working,
};

#[cfg(test)]
mod tests;
