//! Updating Keleustes itself where the package manager does not replace a
//! running program (Scoop).
//!
//! The owner clicks Relaunch. The app passes the kill switch, leaves a note in
//! the data directory ([`prepare`]), starts a copy of itself as the helper and
//! exits. The helper waits for that, updates ([`apply`]), writes how it went
//! into the note and opens the app again, updated or not. The app that opens
//! audits the outcome and clears the note ([`settle`]): the helper has no
//! database.

use super::{Found, Item, Trigger, changed, clean, load, put, record_install, save, tried};
use crate::Core;
use anyhow::{Context, Result, bail};
use kls_store::now_ms;
use kls_update::{Component, Sys, Version};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A note without an outcome after this long: the helper died. Longer than an
/// update may take.
const LOST_MS: i64 = 45 * 60_000;
const LOCK_WAIT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Note {
    pub at: i64,
    /// The program to update, and to open afterwards.
    pub path: PathBuf,
    pub channel: String,
    pub from: String,
    pub to: String,
    /// None until the helper is done; then why it failed, empty if it did not.
    #[serde(default)]
    pub error: Option<String>,
}

fn path(data: &Path) -> PathBuf {
    data.join("update-handoff.json")
}

/// Where the helper's copy of the program is.
pub fn helper_dir(data: &Path) -> PathBuf {
    data.join("update-helper")
}

fn read(data: &Path) -> Option<Note> {
    serde_json::from_slice(&std::fs::read(path(data)).ok()?).ok()
}

fn write(data: &Path, n: &Note) -> Result<()> {
    let p = path(data);
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(n)?)
        .and_then(|()| std::fs::rename(&tmp, &p))
        .with_context(|| format!("write {}", p.display()))
}

/// The update the helper has to do before the app opens again.
pub fn pending(data: &Path) -> Option<Note> {
    read(data).filter(|n| n.error.is_none())
}

/// Called before a relaunch into `i`. Leaves a note when the relaunch is what
/// installs it; a refusal by the kill switch is audited and returned.
pub async fn prepare(core: &Core, i: &Item) -> Result<()> {
    let f = &i.found;
    let _ = std::fs::remove_file(path(core.data_dir()));
    if !f.at_relaunch || f.next.is_empty() {
        return Ok(());
    }
    if let Err(e) =
        crate::control::check(core, "provision", f.component.id(), "keleustes@updates").await
    {
        record_install(core, f, &f.installed, &f.next, Trigger::Owner, Err(&e)).await;
        return Err(e);
    }
    write(
        core.data_dir(),
        &Note {
            at: now_ms(),
            path: f.path.clone(),
            channel: f.channel.clone(),
            from: f.installed.clone(),
            to: f.next.clone(),
            error: None,
        },
    )
}

/// The helper's part, once the app has exited. The outcome is in the note.
pub async fn apply(data: &Path, sys: &dyn Sys, lock: &Path) -> Result<Note> {
    let mut n = pending(data).context("no update was handed over")?;
    let r = async {
        let _lock = kls_update::lock::take(lock, LOCK_WAIT)
            .await?
            .context("another Vulnesis program is updating")?;
        let to = Version::parse(&n.to).context("not a version")?;
        let i = kls_update::inspect(sys, Component::Keleustes, &n.path).await?;
        if i.origin.name() != n.channel {
            bail!("it is no longer installed with {}", n.channel);
        }
        kls_update::install(sys, &i, &to).await
    }
    .await;
    match r {
        Ok(o) => {
            n.to = o.to.to_string();
            n.error = Some(String::new());
        }
        Err(e) => n.error = Some(clean(&e)),
    }
    write(data, &n)?;
    Ok(n)
}

/// Audits what the helper did and clears up after it.
pub(super) async fn settle(core: &Core) -> Result<()> {
    let data = core.data_dir();
    let Some(n) = read(data) else { return Ok(()) };
    let error = match n.error {
        Some(e) => e,
        None if now_ms() - n.at > LOST_MS => "the update did not finish".into(),
        None => return Ok(()),
    };
    let mut f = load(core);
    let mut found = f
        .found
        .iter()
        .find(|x| x.component == Component::Keleustes)
        .cloned()
        .unwrap_or(Found {
            component: Component::Keleustes,
            path: n.path.clone(),
            channel: n.channel.clone(),
            installed: n.from.clone(),
            next: n.to.clone(),
            at_relaunch: false,
            blocked: String::new(),
            command: String::new(),
            error: String::new(),
        });
    found.at_relaunch = false;
    let failed = (!error.is_empty()).then(|| anyhow::anyhow!(error));
    let r = failed.as_ref().map_or(Ok(""), Err);
    record_install(core, &found, &n.from, &n.to, Trigger::Owner, r).await;
    match &failed {
        None => {
            found.installed = n.to.clone();
            found.next.clear();
            found.error.clear();
            f.retry.remove(Component::Keleustes.id());
        }
        Some(e) => {
            found.error = clean(e);
            tried(&mut f, Component::Keleustes, &n.to);
        }
    }
    put(&mut f, found);
    save(core, &f)?;
    std::fs::remove_file(path(data)).context("clear the update note")?;
    // Windows keeps the helper's file until it has exited: the next start
    // clears what is left.
    let _ = std::fs::remove_dir_all(helper_dir(data));
    changed(core).await;
    Ok(())
}
