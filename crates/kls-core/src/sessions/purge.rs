//! Deleting a session for good, and scanning hosts for native sessions now.
//!
//! The files live on the host, so a delete is a `session_delete` host action:
//! a dry run lists what the host would remove ([`preview`]), the owner
//! confirms that list, and [`purge`] sends the same request with the
//! preview's hash, which the host checks against a plan it makes again. Only
//! when the host says done is the record here removed, so a failed delete
//! never hides a session whose files are still there. The session is named
//! by its native key and its belai id, never by a path.
//!
//! The host action carries the kill switch, the host's gate, the origin and
//! the audit entries ([`crate::hosts::request_action`]). [`forget`] removes
//! the record alone, for a host that is gone.

use super::catalog;
use crate::Core;
use crate::hosts::{self, ActionRequest, HostActionRowExt, Origin, SESSION_DELETE};
use anyhow::{Result, anyhow, bail};
use kls_store::host::HostActionRow;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// How long a host may take to answer.
pub const WAIT: Duration = Duration::from_secs(90);

/// How long after a scan its list may take to arrive; it comes apart from the
/// scan's answer.
const LISTED: Duration = Duration::from_secs(5);

/// The session to delete: a harness's own session, the belai session
/// recorded here, or both when belai ran the harness.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Target {
    pub node_id: String,
    pub native_key: String,
    pub session_id: String,
    /// The harness and native id of the record's own native session when the
    /// host has not listed it: it ended since the last scan, or it is gone.
    pub unlisted: Option<(String, String)>,
}

/// One thing the host would remove.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct File {
    /// Home-relative.
    pub path: String,
    pub size: i64,
    /// A directory's file count, or a database session's rows.
    pub files: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Step {
    pub argv: Vec<String>,
}

/// What the host would remove, as the owner confirms it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preview {
    /// The finished dry run ([`purge`] takes it).
    #[serde(skip_deserializing)]
    pub action_id: String,
    /// The native session it covers; empty when it is the record alone.
    #[serde(skip_deserializing)]
    pub native_key: String,
    pub files: Vec<File>,
    pub steps: Vec<Step>,
    pub notes: Vec<String>,
}

/// The target of a native session: with the record of the session that ran
/// it last, when there is one.
pub async fn target_of_native(core: &Core, node_id: &str, key: &str) -> Result<Target> {
    let store = core.store();
    let n = store
        .native_session(node_id, key)
        .await?
        .ok_or_else(|| anyhow!("unknown native session"))?;
    let links = store.harness_links(node_id).await?;
    let mut t = Target {
        node_id: n.node_id,
        ..Default::default()
    };
    if let Some(id) = catalog::owner(&links, &n.harness, &n.native_id) {
        t = target_of(core, id).await?;
        // Two stores hold that id, and the record goes with the other one.
        if t.native_key != n.key {
            t.session_id.clear();
        }
    }
    t.native_key = n.key;
    Ok(t)
}

/// The target of a session recorded here: with its native session when the
/// host still lists it and no later session continued it.
pub async fn target_of(core: &Core, session_id: &str) -> Result<Target> {
    let s = core
        .store()
        .session(session_id)
        .await?
        .ok_or_else(|| anyhow!("unknown session"))?;
    if s.is_open() {
        bail!("the session is still running; stop it first");
    }
    let mut t = Target {
        node_id: s.node_id.clone(),
        session_id: s.id.clone(),
        ..Default::default()
    };
    let links = core.store().harness_links(&s.node_id).await?;
    if let Some(l) = links.iter().find(|l| l.session_id == s.id)
        && catalog::owner(&links, &l.harness, &l.native_id) == Some(&s.id)
    {
        match core
            .store()
            .native_session_by_id(&s.node_id, &l.harness, &l.native_id)
            .await?
        {
            Some(n) => t.native_key = n.key,
            None => t.unlisted = Some((l.harness.clone(), l.native_id.clone())),
        }
    }
    Ok(t)
}

/// Why `node_id` cannot delete a session now, in words the owner can act on;
/// `None` when it can be asked.
pub async fn blocked(core: &Core, node_id: &str) -> Result<Option<String>> {
    if !hosts::online(core, node_id).await {
        return Ok(Some("the host is offline".into()));
    }
    let Some((_, inv)) = hosts::inventory(core, node_id).await? else {
        return Ok(Some("the host has not reported what it offers yet".into()));
    };
    Ok(if !inv.offers(SESSION_DELETE) {
        Some("update Belai on the host to delete its sessions".into())
    } else if inv.level() < hosts::Level::Config {
        Some("the host does not allow it: start belai rc with --keleustes-manage=config".into())
    } else {
        None
    })
}

/// The host did not answer in time; it may still do what it was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoAnswer {
    action: String,
    state: String,
}

impl std::fmt::Display for NoAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (id, state) = (&self.action, &self.state);
        write!(f, "the host has not answered yet (action {id}, {state})")
    }
}

impl std::error::Error for NoAnswer {}

async fn settled(core: &Core, id: &str, wait: Duration) -> Result<HostActionRow> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let r = core
            .store()
            .host_action(id)
            .await?
            .ok_or_else(|| anyhow!("action {id} vanished"))?;
        if r.settled() {
            if r.state == "done" {
                return Ok(r);
            }
            bail!("{}", if r.error.is_empty() { r.state } else { r.error });
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(NoAnswer {
                action: id.into(),
                state: r.state,
            }
            .into());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Has the host list its sessions now and looks for one of them: its key, or
/// `None` when the host does not have it.
async fn find_unlisted(
    core: &Core,
    node_id: &str,
    (harness, native_id): &(String, String),
    origin: Origin,
    wait: Duration,
) -> Result<Option<String>> {
    scan_one(core, node_id, origin, wait).await?;
    let deadline = tokio::time::Instant::now() + LISTED;
    loop {
        let n = core
            .store()
            .native_session_by_id(node_id, harness, native_id)
            .await?;
        if n.is_some() || tokio::time::Instant::now() >= deadline {
            return Ok(n.map(|n| n.key));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Asks the host what deleting `t` would remove. `confirm_uncertain`: the
/// owner says a session that may still be running has ended.
///
/// A session that ended since the host's last scan is not listed yet. The host
/// scans first then, or the harness's own files would be left behind.
pub async fn preview(
    core: &Core,
    t: &Target,
    confirm_uncertain: bool,
    origin: Origin,
    wait: Duration,
) -> Result<Preview> {
    let mut native_key = t.native_key.clone();
    let mut note = None;
    if let (true, Some(u)) = (native_key.is_empty(), &t.unlisted) {
        match find_unlisted(core, &t.node_id, u, origin.clone(), wait).await? {
            Some(k) => native_key = k,
            None => {
                let (harness, id) = u;
                note = Some(format!("the host does not list {harness} session {id}"));
            }
        }
    }
    let mut req = ActionRequest::new(&t.node_id, SESSION_DELETE, origin);
    for (k, v) in [("native_key", &native_key), ("session_id", &t.session_id)] {
        if !v.is_empty() {
            req = req.param(k, v);
        }
    }
    if confirm_uncertain {
        req = req.param("confirm", "uncertain");
    }
    let row = hosts::request_action(core, req.dry()).await?;
    let row = settled(core, &row.id, wait).await?;
    let mut p: Preview = serde_json::from_str(&row.preview_json)?;
    p.action_id = row.id;
    p.native_key = native_key;
    p.notes.extend(note);
    Ok(p)
}

/// Deletes what the preview `action_id` listed, on the host and then here.
pub async fn purge(core: &Core, action_id: &str, origin: Origin, wait: Duration) -> Result<()> {
    let p = core
        .store()
        .host_action(action_id)
        .await?
        .ok_or_else(|| anyhow!("unknown preview"))?;
    if p.kind != SESSION_DELETE {
        bail!("that is not the preview of a session delete");
    }
    let row = hosts::confirm(core, action_id, "", origin).await?;
    let row = settled(core, &row.id, wait).await?;
    // The host's update did this already, or is doing it now.
    removed(core, &row).await
}

/// The host finished deleting (`hosts::apply_update`): drops what is kept
/// here, also when nobody waits for the answer any more. Safe to repeat.
pub(crate) async fn removed(core: &Core, row: &HostActionRow) -> Result<()> {
    if row.kind != SESSION_DELETE || row.dry_run || row.state != "done" {
        return Ok(());
    }
    let origin = row.origin();
    let params = row.params();
    if let Some(key) = params.get("native_key") {
        // The host's next frame says so too; the list need not wait for it.
        core.native_apply(
            &row.node_id,
            crate::native::NativeFrame {
                removed: vec![key.clone()],
                ..Default::default()
            },
        )
        .await?;
    }
    if let Some(id) = params.get("session_id") {
        core.store().mark_session_purged(id, &row.node_id).await?;
        // A host may only drop its own session, whatever the request named.
        if let Some(s) = core.store().session(id).await?
            && s.node_id == row.node_id
            && let Err(e) = core
                .delete_session_by(id, &origin.reason, &origin.label(), "user")
                .await
            && core.store().session(id).await?.is_some()
        {
            return Err(e);
        }
    }
    Ok(())
}

/// Removes the record here only; the host's files stay. For a host that is
/// offline or gone.
pub async fn forget(core: &Core, session_id: &str, origin: &Origin) -> Result<()> {
    let t = target_of(core, session_id).await?;
    let reason = format!("record only, files left on the host. {}", origin.reason);
    core.store()
        .mark_session_purged(&t.session_id, &t.node_id)
        .await?;
    core.delete_session_by(session_id, &reason, &origin.label(), "user")
        .await?;
    Ok(())
}

/// One host's answer to a scan.
#[derive(Clone, Debug, PartialEq)]
pub struct Scanned {
    pub node_id: String,
    pub node_name: String,
    /// How many native sessions it found, or why it did not scan.
    pub outcome: std::result::Result<i64, String>,
}

async fn scan_one(core: &Core, node_id: &str, origin: Origin, wait: Duration) -> Result<i64> {
    let req = ActionRequest::new(node_id, "native_rescan", origin);
    let row = hosts::request_action(core, req).await?;
    let row = settled(core, &row.id, wait).await?;
    let v: serde_json::Value = serde_json::from_str(&row.result_json)?;
    Ok(v["sessions"].as_i64().unwrap_or(0))
}

/// Scans `node_id` (every belai host when empty) for native sessions now.
/// Each host answers for itself: an offline one is in the result, with why.
pub async fn scan(
    core: &Core,
    node_id: &str,
    origin: &Origin,
    wait: Duration,
) -> Result<Vec<Scanned>> {
    let nodes = core.store().nodes().await?;
    let asked = nodes.into_iter().filter(|n| {
        n.kind == "node" && n.revoked_at.is_none() && (node_id.is_empty() || n.id == node_id)
    });
    let runs = asked.map(|n| async move {
        let outcome = scan_one(core, &n.id, origin.clone(), wait)
            .await
            .map_err(|e| format!("{e:#}"));
        Scanned {
            node_id: n.id,
            node_name: n.name,
            outcome,
        }
    });
    Ok(futures::future::join_all(runs).await)
}

#[cfg(test)]
mod tests;
