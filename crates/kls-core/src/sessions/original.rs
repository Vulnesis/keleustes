//! Removing the original of a teleported native session, when the owner asked
//! for it with the teleport.
//!
//! The owner approves a delete preview ([`super::purge::preview`]) before the
//! teleport is asked for. The original goes only when the target's belai says
//! that the harness there writes to the same session (its
//! `harness_continuity` entry, usually after the first prompt), the bundle
//! carried everything the session keeps, and a fresh preview has the approved
//! hash. Anything else keeps it, with the reason.
//!
//! The state is kept with the teleport ([`TeleportNative::removal`]), so a
//! restart loses nothing. A source that is offline, or a factory that is
//! stopped, is tried again when the source next reports its sessions ([`due`]).

use super::purge::{self, NoAnswer, Target};
use crate::Core;
use crate::hosts::{HostActionRowExt, Origin, Refusal, SESSION_DELETE};
use crate::native::{FEATURE_SIDECARS, SIDECARS, TeleportNative, teleport_key};
use anyhow::{Result, anyhow, bail};
use kls_store::Node;
use kls_store::native::NativeAdoption;
use kls_store::sessions::Entry;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// The target has not shown yet that it continued the session.
    #[default]
    Waiting,
    /// It has; the original goes as soon as its host can be asked.
    Verified,
    Removed,
    Kept,
}

/// What the owner approved, and how far it is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Removal {
    pub state: State,
    /// The record that goes with it ("" none).
    pub session_id: String,
    /// The hash of the approved preview.
    pub preview_sha256: String,
    /// Why it was kept, or what it waits for.
    pub why: String,
}

/// Teleports looked at per source host.
const RECENT: i64 = 200;

/// One removal at a time: two reports of the same resume delete once.
static RUN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The host that does not move everything a session keeps, in words.
pub fn partial(source: &Node, target: &Node) -> Option<String> {
    let old = [source, target]
        .into_iter()
        .find(|n| !n.host.capabilities.takes_feature(FEATURE_SIDECARS))?;
    Some(format!(
        "update Belai on {} to move everything a session keeps",
        old.name
    ))
}

/// Why the original on `source` cannot be removed after a teleport to
/// `target`; `None` when it can be asked for.
pub async fn blocked(core: &Core, source: &Node, target: &Node) -> Result<Option<String>> {
    match partial(source, target) {
        Some(why) => Ok(Some(why)),
        None => purge::blocked(core, &source.id).await,
    }
}

/// The removal of `key` on `node_id` as the owner approved it with the
/// finished dry run `action_id`.
pub async fn approved(core: &Core, node_id: &str, key: &str, action_id: &str) -> Result<Removal> {
    let a = core
        .store()
        .host_action(action_id)
        .await?
        .ok_or_else(|| anyhow!("unknown delete preview"))?;
    let params = a.params();
    if a.kind != SESSION_DELETE
        || !a.dry_run
        || a.state != "done"
        || a.preview_sha256.is_empty()
        || a.node_id != node_id
        || params.get("native_key").map(String::as_str) != Some(key)
    {
        bail!("that is not the delete preview of this session");
    }
    Ok(Removal {
        session_id: params.get("session_id").cloned().unwrap_or_default(),
        preview_sha256: a.preview_sha256,
        ..Default::default()
    })
}

/// Whether the bundle carried all the session keeps. Only Claude Code keeps
/// files beside the transcript; they travel as one archive, also when empty.
fn whole(m: &TeleportNative) -> bool {
    m.format != "jsonl-claude" || m.files.iter().any(|f| f.name == SIDECARS)
}

/// The native session id a continuity entry names, or why it was refused.
fn continuity(e: &Entry) -> Option<std::result::Result<String, String>> {
    let v: Value = serde_json::from_str(&e.meta_json).ok()?;
    if v["meta"]["own"] != "harness_continuity" {
        return None;
    }
    Some(match v["type"].as_str() {
        Some("system") => Ok(v["meta"]["nativeId"].as_str().unwrap_or("").to_string()),
        _ => Err("the target could not continue it".into()),
    })
}

async fn save(core: &Core, teleport_id: &str, m: &TeleportNative) -> Result<()> {
    core.store()
        .set_setting(&teleport_key(teleport_id), &serde_json::to_string(m)?)
        .await
}

/// Moves the removal on, audited with the owner who asked for it.
async fn set(
    core: &Core,
    a: &NativeAdoption,
    m: &mut TeleportNative,
    state: State,
    why: &str,
) -> Result<()> {
    let Some(r) = m.removal.as_mut() else {
        return Ok(());
    };
    if r.state == state && r.why == why {
        return Ok(());
    }
    r.state = state;
    r.why = why.chars().take(300).collect();
    save(core, &a.teleport_id, m).await?;
    let word = match state {
        State::Waiting => "waits",
        State::Verified => "can go",
        State::Removed => "removed",
        State::Kept => "kept",
    };
    let mut msg = format!("original of a teleported {} session {word}", m.harness);
    if !why.is_empty() {
        msg.push_str(&format!(": {why}"));
    }
    core.native_audit(
        crate::native::kinds::NATIVE_ORIGINAL,
        msg,
        json!({"node": a.node_id, "key": m.key, "harness": m.harness, "toNode": a.target_node,
               "teleportId": a.teleport_id, "adoptionId": a.id, "outcome": state,
               "reason": why, "origin": {"actor": m.actor}}),
        &a.node_id,
        "",
        &m.actor,
    )
    .await
}

/// `node_id` appended `entries` to `session_id`. When they show that a
/// teleported session was continued there, its original can go: returns the
/// teleport to [`run`].
pub async fn resumed(
    core: &Core,
    node_id: &str,
    session_id: &str,
    entries: &[Entry],
) -> Result<Option<String>> {
    let Some(shown) = entries.iter().find_map(continuity) else {
        return Ok(None);
    };
    let Some(s) = core.store().session(session_id).await? else {
        return Ok(None);
    };
    if s.node_id != node_id || s.dispatch_id.is_empty() {
        return Ok(None);
    }
    let Some(a) = core
        .store()
        .native_adoption_by_dispatch(&s.dispatch_id)
        .await?
    else {
        return Ok(None);
    };
    // Only the node it was sent to speaks for it.
    if a.target_node != node_id || a.teleport_id.is_empty() {
        return Ok(None);
    }
    // Not under RUN: the host waits for this answer. `run` starts only from
    // Verified, so the two never move the same state.
    let Some(mut m) = core.teleport_native(&a.teleport_id).await? else {
        return Ok(None);
    };
    if m.removal.as_ref().map(|r| r.state) != Some(State::Waiting) {
        return Ok(None);
    }
    let why = match shown {
        Err(why) => why,
        Ok(id) if id != m.native_id => "the target continued another session".into(),
        Ok(_) if !whole(&m) => "some of its files were too large to move".into(),
        Ok(_) => {
            set(core, &a, &mut m, State::Verified, "").await?;
            return Ok(Some(a.teleport_id));
        }
    };
    set(core, &a, &mut m, State::Kept, &why).await?;
    Ok(None)
}

/// The teleports from `node_id` whose original can go now: it was not
/// reachable when they were continued. [`run`] takes each.
pub async fn due(core: &Core, node_id: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for a in core.store().native_adoptions(node_id, RECENT).await? {
        if a.teleport_id.is_empty() {
            continue;
        }
        let m = core.teleport_native(&a.teleport_id).await?;
        if m.and_then(|m| m.removal)
            .is_some_and(|r| r.state == State::Verified)
        {
            out.push(a.teleport_id);
        }
    }
    Ok(out)
}

async fn remove(core: &Core, a: &NativeAdoption, m: &TeleportNative, wait: Duration) -> Result<()> {
    let Some(r) = &m.removal else { return Ok(()) };
    // A delete whose answer came after the last try stopped waiting.
    if core
        .store()
        .native_session(&a.node_id, &m.key)
        .await?
        .is_none()
    {
        return Ok(());
    }
    let screen = if m.actor == "owner:cli" {
        "sessions.cli"
    } else {
        "sessions"
    };
    let origin = Origin {
        reason: format!("teleported to another host ({})", a.teleport_id),
        ..Origin::fleet(screen)
    };
    let t = Target {
        node_id: a.node_id.clone(),
        native_key: m.key.clone(),
        session_id: r.session_id.clone(),
        unlisted: None,
    };
    let p = purge::preview(core, &t, m.confirm_uncertain, origin.clone(), wait).await?;
    let now = core.store().host_action(&p.action_id).await?;
    if now.map(|n| n.preview_sha256).as_deref() != Some(&r.preview_sha256) {
        bail!("it changed after you approved its removal");
    }
    purge::purge(core, &p.action_id, origin, wait).await
}

/// Removes the original of `teleport_id` if it was shown to be continued.
pub async fn run(core: &Core, teleport_id: &str, wait: Duration) -> Result<()> {
    let _one = RUN.lock().await;
    let (Some(a), Some(mut m)) = (
        core.store()
            .native_adoption_by_teleport(teleport_id)
            .await?,
        core.teleport_native(teleport_id).await?,
    ) else {
        return Ok(());
    };
    if m.removal.as_ref().map(|r| r.state) != Some(State::Verified) {
        return Ok(());
    }
    let (state, why) = match remove(core, &a, &m, wait).await {
        Ok(()) => (State::Removed, String::new()),
        Err(e) => {
            let later = e.is::<NoAnswer>()
                || matches!(
                    e.downcast_ref::<Refusal>(),
                    Some(Refusal::Offline | Refusal::KillSwitch(_))
                );
            let state = if later { State::Verified } else { State::Kept };
            (state, format!("{e:#}"))
        }
    };
    set(core, &a, &mut m, state, &why).await
}

/// What to say of the originals on `node_id`, by native key: the latest
/// teleport of each that was to remove it.
pub async fn notes(core: &Core, node_id: &str) -> Result<HashMap<String, String>> {
    let mut out = HashMap::new();
    for a in core.store().native_adoptions(node_id, RECENT).await? {
        if a.teleport_id.is_empty() || out.contains_key(&a.key) {
            continue;
        }
        let m = core.teleport_native(&a.teleport_id).await?;
        let Some(r) = m.and_then(|m| m.removal) else {
            continue;
        };
        let text = match r.state {
            State::Removed => continue,
            State::Kept => format!("Original kept: {}", r.why),
            State::Verified if r.why.is_empty() => "Removing the original".into(),
            State::Verified => format!("Original kept for now: {}", r.why),
            State::Waiting => match stuck(core, &a).await? {
                Some(why) => format!("Original kept: {why}"),
                None => "Original kept, waiting for the first turn on the other host".into(),
            },
        };
        out.insert(a.key, text);
    }
    Ok(out)
}

/// Why a waiting removal will not happen any more.
async fn stuck(core: &Core, a: &NativeAdoption) -> Result<Option<String>> {
    let store = core.store();
    if a.dispatch_id.is_empty() {
        let t = store.teleport(&a.teleport_id).await?;
        let over = t.is_none_or(|t| matches!(t.status.as_str(), "failed" | "expired"));
        return Ok((over || a.outcome.starts_with("failed")).then(|| "the teleport failed".into()));
    }
    if a.session_id.is_empty() {
        let d = store.dispatch(&a.dispatch_id).await?;
        let over = d.is_some_and(|d| d.status == "failed");
        return Ok(over.then(|| "the other host did not start it".into()));
    }
    let s = store.session(&a.session_id).await?;
    let over = s.is_none_or(|s| !s.is_open());
    Ok(over.then(|| "it ended on the other host before its first turn".into()))
}

#[cfg(test)]
mod tests;
