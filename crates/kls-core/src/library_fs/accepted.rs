//! The last working version of every library file. A text is in force only
//! after its checks pass, and stays in force until another one passes: a
//! broken edit changes nothing but the file it is in.
//!
//! - A kind with its own tables (agents, workflows) is in force as the
//!   database holds it; the text of each version is noted here so the one
//!   before can be restored.
//! - A file-only kind ([`FileKind::file_only`]) has nothing else: it runs
//!   from the accepted text, through an in-memory copy its crate swaps in
//!   [`FileKind::activate`]. The folder is never read for it directly.

use super::*;

/// Event after the accepted text of a file-only kind changed. Every process
/// on the database takes the new text in.
pub const ACCEPTED: &str = "library.accepted";

/// Setting: this folder's files of a kind from before accepted texts were
/// kept have been taken in.
fn adopted_key(kind: &str, folder: &str) -> String {
    format!("library.adopted:{kind}:{folder}")
}

pub(super) fn file_only(kind: &str) -> bool {
    extra(kind).is_some_and(|x| x.file_only())
}

/// `(name, text)` of every accepted file of a file-only kind, in name order.
pub async fn accepted_files(core: &Core, kind: &str) -> Result<Vec<(String, String)>> {
    let mut rows = core.store().accepted_of_kind(kind).await?;
    // A later file wins: the order must not depend on the database's
    // collation.
    rows.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(rows
        .into_iter()
        .filter_map(|a| Some((kind_of_path(&a.path)?.1, a.text)))
        .collect())
}

/// Swaps in the accepted files of every file-only kind. One that cannot be
/// put in force leaves what was.
pub async fn activate(core: &Core) -> Result<()> {
    for x in extras().into_iter().filter(|x| x.file_only()) {
        let files = accepted_files(core, x.kind()).await?;
        if let Err(e) = x.activate(&files) {
            tracing::warn!("library: {} files not put in force: {e:#}", x.kind());
        }
    }
    Ok(())
}

/// Puts the accepted files in force when a process starts, before anything
/// uses them. The first time for a folder, files that were in use before
/// accepted texts were kept are taken in, so an upgrade loses none.
pub async fn load(core: &Core) -> Result<()> {
    let _one = PASS.lock().await;
    let adopted = adopt(core).await;
    activate(core).await?;
    adopted
}

async fn adopt(core: &Core) -> Result<()> {
    let root = root(core).await;
    let folder = folder_key(core, &root)?;
    let s = core.store();
    for x in extras().into_iter().filter(|x| x.file_only()) {
        let key = adopted_key(x.kind(), &folder);
        if s.setting(&key).await?.is_some() {
            continue;
        }
        x.prepare(&root.join(x.dir()));
        for (path, text) in files_on_disk(&root) {
            let Some((kind, name)) = kind_of_path(&path) else {
                continue;
            };
            if kind == x.kind()
                && s.accepted(&path).await?.is_none()
                && x.check(core, &name, &text, None).await.is_ok()
            {
                s.accept(&kind, &path, &text, &sha(&text)).await?;
            }
        }
        s.set_setting(&key, "1").await?;
    }
    Ok(())
}

/// Tells every process that file-only kinds changed, and takes it in here.
pub(super) async fn announce(core: &Core, paths: &[String]) -> Result<()> {
    activate(core).await?;
    core.emit(ACCEPTED, "", &json!({ "paths": paths })).await?;
    Ok(())
}

/// Notes the text of each item the database holds, so the one before it can
/// be restored.
pub(super) async fn note(core: &Core, items: &[Held]) -> Result<()> {
    let s = core.store();
    let marks = s.accepted_marks().await?;
    let now: HashMap<&str, &str> = marks
        .iter()
        .map(|m| (m.path.as_str(), m.sha256.as_str()))
        .collect();
    for h in items.iter().filter(|h| !file_only(&h.kind)) {
        let want = sha(&h.text);
        if now.get(h.path.as_str()) != Some(&want.as_str()) {
            s.accept(&h.kind, &h.path, &h.text, &want).await?;
        }
    }
    let live: BTreeSet<&str> = items.iter().map(|h| h.path.as_str()).collect();
    for m in &marks {
        if known_kind(&m.kind) && !file_only(&m.kind) && !live.contains(m.path.as_str()) {
            s.remove_accepted(&m.path).await?;
        }
    }
    Ok(())
}

/// The version of `path` in force, if it holds anything. Not a broken edit
/// in the folder.
pub async fn working(core: &Core, path: &str) -> Result<Option<String>> {
    Ok(held(core)
        .await?
        .into_iter()
        .find(|h| h.path == path)
        .map(|h| h.text))
}

/// Whether the library would take `text` at `path`. Changes nothing.
pub async fn check(core: &Core, path: &str, text: &str) -> Result<()> {
    writable(path)?;
    let known = known_id(core, path).await?;
    check_known(core, path, text, known.as_deref()).await
}

/// What saving `text` at `path`, or deleting it, does beyond the file
/// ([`FileKind::effect`]); empty for most kinds.
pub async fn effect(core: &Core, path: &str, text: Option<&str>) -> Result<String> {
    match kind_of_path(path) {
        Some((kind, name)) => match extra(&kind) {
            Some(x) => x.effect(core, &name, text).await,
            None => Ok(String::new()),
        },
        None => Ok(String::new()),
    }
}

/// The item a path holds now.
async fn known_id(core: &Core, path: &str) -> Result<Option<String>> {
    let folder = folder_key(core, &root(core).await)?;
    let indexed = core
        .store()
        .library_fs_entries(&folder)
        .await?
        .into_iter()
        .find(|e| e.path == path && !e.item_id.is_empty())
        .map(|e| e.item_id);
    match indexed {
        Some(id) => Ok(Some(id)),
        None => Ok(held(core)
            .await?
            .into_iter()
            .find(|h| h.path == path)
            .map(|h| h.id)),
    }
}

async fn check_known(core: &Core, path: &str, text: &str, known_id: Option<&str>) -> Result<()> {
    if text.len() > MAX_FILE as usize {
        bail!("a library file is at most 1 MiB");
    }
    if path == models::PATH {
        let changes = models::changes(text, &core.settings_doc().await?)?;
        crate::audit::config::check_changes(&changes).map_err(anyhow::Error::new)?;
        return Ok(());
    }
    let (kind, name) = kind_of_path(path).ok_or_else(|| anyhow!("not a library file"))?;
    match kind.as_str() {
        AGENT_KIND => {
            let a = agent_from(core, &name, text, known_id).await?;
            vault::checked_agent(core, &a).await?;
        }
        CREW_KIND => {
            let c = crew_from(core, &name, text, known_id).await?;
            vault::checked_crew(core, &c).await?;
        }
        k => match extra(k) {
            Some(x) => x.check(core, &name, text, known_id).await?,
            None => {
                let (name, _, body) = parse_item(k, &name, text);
                let id = item_id(core, known_id).await?;
                vault::checked_library(core, &id, k, &name, &body).await?;
            }
        },
    }
    Ok(())
}

/// What a change replaces: the file as it is in the folder (a broken edit
/// too), or with `library.files` off the version in force. The folder is
/// brought up to date first, so a save made in the app a moment ago counts.
/// The caller holds [`PASS`].
async fn current(core: &Core, path: &str) -> Result<Option<String>> {
    if enabled(core).await {
        pass_locked(core, true).await?;
        return Ok(std::fs::read_to_string(root(core).await.join(path)).ok());
    }
    working(core, path).await
}

fn expect(path: &str, now: Option<&str>, expected: Option<&str>) -> Result<()> {
    if let Some(want) = expected
        && want != now.map(sha).unwrap_or_default()
    {
        if want.is_empty() {
            bail!("{path} already exists; open it to change it");
        }
        bail!("{path} changed since it was opened; open it again");
    }
    Ok(())
}

/// Puts `text` in force at `path`: checked first, so a text the library
/// refuses changes nothing, not even the file. `expected` is the hash of
/// the text it replaces (empty: there is none), when the caller saw one.
pub async fn apply_text(
    core: &Core,
    path: &str,
    text: &str,
    expected: Option<&str>,
) -> Result<Report> {
    writable(path)?;
    let _one = PASS.lock().await;
    let now = current(core, path).await?;
    expect(path, now.as_deref(), expected)?;
    put(core, path, text, now).await
}

/// [`apply_text`] over `now`, by a caller holding [`PASS`].
async fn put(core: &Core, path: &str, text: &str, now: Option<String>) -> Result<Report> {
    let root = root(core).await;
    let known = known_id(core, path).await?;
    check_known(core, path, text, known.as_deref()).await?;
    if !enabled(core).await {
        return apply_off(core, path, text, known).await;
    }
    // A text refused before can be fine now (its agent exists): try it.
    let folder = folder_key(core, &root)?;
    let s = core.store();
    for mut e in s.library_fs_entries(&folder).await? {
        if e.path == path && !e.refused_sha256.is_empty() {
            e.refused_sha256.clear();
            e.refused_reason.clear();
            s.put_library_fs(&folder, &e).await?;
        }
    }
    write_file(&root, path, text)?;
    let rep = pass_locked(core, true).await?;
    // Refused after all (something changed since the check): as it was.
    if let Some((_, why)) = rep.refused.iter().find(|(p, _)| p == path) {
        match &now {
            Some(t) => write_file(&root, path, t)?,
            None => remove_file(&root, path),
        }
        bail!("{why}");
    }
    Ok(rep)
}

/// [`apply_text`] with `library.files` off: the database alone.
async fn apply_off(core: &Core, path: &str, text: &str, known: Option<String>) -> Result<Report> {
    if path == models::PATH {
        bail!("library.files is off: change the model tiers in Settings");
    }
    note(core, &held(core).await?).await?;
    let known = known.map(|item_id| LibraryFsEntry {
        item_id,
        ..Default::default()
    });
    apply(core, path, text, known.as_ref()).await?;
    note(core, &held(core).await?).await?;
    let rep = Report {
        read: vec![path.to_string()],
        ..Default::default()
    };
    if only_files(path) {
        announce(core, &rep.read).await?;
    }
    Ok(rep)
}

pub(super) fn only_files(path: &str) -> bool {
    kind_of_path(path).is_some_and(|(k, _)| file_only(&k))
}

/// Deletes a file and the item it held, as when the file is deleted in a
/// file manager. `expected` as in [`apply_text`].
pub async fn delete(core: &Core, path: &str, expected: Option<&str>) -> Result<Report> {
    writable(path)?;
    let _one = PASS.lock().await;
    expect(path, current(core, path).await?.as_deref(), expected)?;
    if enabled(core).await {
        remove_file(&root(core).await, path);
        let rep = pass_locked(core, true).await?;
        // Not deletable now (a workflow with active runs): it is back.
        if let Some((_, why)) = rep.refused.iter().find(|(p, _)| p == path) {
            bail!("{why}");
        }
        return Ok(rep);
    }
    let mut rep = Report::default();
    if let Some(h) = held(core).await?.into_iter().find(|h| h.path == path)
        && remove_item(core, &h.kind, &h.id).await?
    {
        note(core, &held(core).await?).await?;
        rep.deleted.push(path.to_string());
        if only_files(path) {
            announce(core, &rep.deleted).await?;
        }
    }
    Ok(rep)
}

/// The text [`restore`] puts back at `path`, which holds `now`: from an edit
/// that is not in force to the version that is, otherwise the version
/// before it.
pub async fn previous(core: &Core, path: &str, now: Option<&str>) -> Result<String> {
    let none = || anyhow!("{path} has no earlier version");
    let a = core.store().accepted(path).await?.ok_or_else(none)?;
    if now.is_some_and(|t| sha(t) != a.sha256) {
        return Ok(a.text);
    }
    a.prev_text.ok_or_else(none)
}

/// Goes back one version ([`previous`]). `expected` as in [`apply_text`].
pub async fn restore(core: &Core, path: &str, expected: Option<&str>) -> Result<Report> {
    writable(path)?;
    let _one = PASS.lock().await;
    let now = current(core, path).await?;
    expect(path, now.as_deref(), expected)?;
    let text = previous(core, path, now.as_deref()).await?;
    put(core, path, &text, now).await
}
