//! Native session adoption (docs/gaps/harnesses.md G3): the past sessions
//! third-party harnesses left on each host, as the host reports them in
//! `NodeFrame.native`, and adopting one: continue it here (`resume`), mirror
//! a live one read-only (`follow`) or move it to another node (`teleport`).
//!
//! Host text is untrusted: every row is cleaned again here (controls
//! dropped, titles at most 120 characters, refusals 200), keys and ids are
//! shape-checked, and a node keeps at most [`MAX_PER_NODE`] rows.
//!
//! Every adoption checks the kill switch first, needs the node's
//! `Capabilities.native_sessions`, refuses two writers (a live session is
//! never resumed or teleported; an uncertain one only with the owner's
//! explicit confirmation, which is audited) and writes a `native.adopt`
//! audit entry with its origin, refusals included. A teleport ships the
//! harness's own files through the teleport service; the target gets a
//! `teleport_in` dispatch once the bundle is stored (`native.teleport`).
//!
//! The teleport job the source receives (`teleport` kind) carries
//! `{"task":"teleport_upload","teleportId","nativeKey","dstCwd","toNode"}`
//! (no `sessionId`), and its upload has an empty `TeleportHeader.session_id`
//! with `TeleportHeader.native` set. The target's `teleport_in` dispatch names
//! the teleport in `Dispatch.options["teleport_id"]`; the owner's
//! confirmation of an uncertain session rides as
//! `Dispatch.options["native_confirm"] = "uncertain"`. A follow session is
//! upserted with mode "follow" and accepts nothing.

use crate::Core;
use crate::gateway::DispatchSpec;
use crate::harness::clean_line;
use anyhow::{Result, bail};
use kls_store::Node;
use kls_store::audit::LedgerDraft;
use kls_store::native::{NativeAdoption, NativeQuery, NativeSession};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub mod kinds {
    /// A node's native list changed. Data: `{full, upserted, removed, total}`.
    pub const NATIVE_UPDATED: &str = "native.updated";
    /// An adoption was sent. Data: node, key, action, harness, origin, ids.
    pub const NATIVE_ADOPT: &str = "native.adopt";
    /// An adoption was refused. Data as [`NATIVE_ADOPT`] plus `reason`.
    pub const NATIVE_REFUSED: &str = "native.refused";
    /// A native bundle was stored and the target asked to take it.
    pub const NATIVE_TELEPORT: &str = "native.teleport";
    pub const PREFIXES: [&str; 1] = ["native."];
}

/// Most native sessions kept per node.
pub const MAX_PER_NODE: usize = 5000;
pub const TITLE_MAX: usize = 120;
pub const REFUSAL_MAX: usize = 200;
/// `Dispatch.options` keys of a native adoption (allowed only with
/// `native_adopt` set): the owner confirmed an uncertain session has ended
/// ("uncertain"), and the teleport a `teleport_in` imports.
pub const OPT_CONFIRM: &str = "native_confirm";
pub const OPT_TELEPORT_ID: &str = "teleport_id";
/// The dispatch feature a host lists when it takes `Dispatch.native_adopt`.
pub const FEATURE: &str = "native_adopt";
/// The session mode belai upserts a follow mirror with.
pub const FOLLOW_MODE: &str = "follow";

/// The teleport session id of a native session: `native:<key>`.
pub const TELEPORT_PREFIX: &str = "native:";

/// The settings key a native teleport's metadata ([`TeleportNative`]) is
/// kept under; the teleport table has no column for it.
pub fn teleport_key(teleport_id: &str) -> String {
    format!("teleport.native.{teleport_id}")
}

/// What the owner asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdoptAction {
    Resume,
    Follow,
    Teleport,
}

impl AdoptAction {
    pub fn as_str(self) -> &'static str {
        match self {
            AdoptAction::Resume => "resume",
            AdoptAction::Follow => "follow",
            AdoptAction::Teleport => "teleport",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim() {
            "resume" | "continue" => AdoptAction::Resume,
            "follow" => AdoptAction::Follow,
            "teleport" => AdoptAction::Teleport,
            _ => return None,
        })
    }
}

/// One native frame, as the node server read it off the wire.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NativeFrame {
    pub full: bool,
    pub upsert: Vec<NativeSession>,
    pub removed: Vec<String>,
    pub scanned_at: i64,
}

/// An adoption request.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AdoptRequest {
    pub node_id: String,
    pub key: String,
    /// "resume", "follow" or "teleport".
    pub action: String,
    /// teleport: the node it moves to and one of that node's trusted dirs.
    pub target_node: String,
    pub target_cwd: String,
    /// Who asked: "owner", "owner:cli".
    pub actor: String,
    /// The owner confirmed that a session reported "uncertain" is not
    /// running (audited).
    pub confirm_uncertain: bool,
}

/// What an adoption sent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Adopted {
    pub adoption_id: String,
    /// resume/follow: the session dispatch.
    pub dispatch_id: String,
    /// teleport: the teleport (the target's dispatch follows the upload).
    pub teleport_id: String,
}

/// A native teleport's metadata, kept until the bundle is stored.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TeleportNative {
    pub adoption_id: String,
    pub key: String,
    pub harness: String,
    pub format: String,
    pub native_id: String,
    pub src_cwd: String,
    pub dst_cwd: String,
    pub actor: String,
    /// sqlite dialects: the store's schema version the source exported
    /// (from its upload header); the target refuses a mismatch.
    pub schema_version: String,
    /// The owner confirmed that an "uncertain" session has ended: the
    /// teleport job carries `nativeConfirm: "uncertain"`, so the source
    /// exports it, and the upload is taken while the row is still uncertain.
    pub confirm_uncertain: bool,
    /// What the upload header says the bundle carries (one entry per store
    /// file, or "rows" for a sqlite dialect), for the `native.teleport` audit.
    /// The target checks the bundle against the same list before importing.
    pub files: Vec<NativeFileRef>,
}

/// One part of a native bundle as its upload header names it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NativeFileRef {
    pub name: String,
    pub sha256: String,
    pub size: i64,
}

/// The most parts a native bundle's header may name.
pub const MAX_NATIVE_FILES: usize = 64;

/// Checks an upload header's file list: at most [`MAX_NATIVE_FILES`], each a
/// plain name (no directories, at most 120 bytes), a lowercase hex SHA-256
/// and a size that is not negative. Returns the reason when it does not fit.
pub fn check_native_files(files: &[NativeFileRef]) -> Option<String> {
    if files.len() > MAX_NATIVE_FILES {
        return Some(format!(
            "the bundle names {} files (at most {MAX_NATIVE_FILES})",
            files.len()
        ));
    }
    for f in files {
        let name_ok = !f.name.is_empty()
            && f.name.len() <= 120
            && f.name != "."
            && f.name != ".."
            && f.name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if !name_ok {
            return Some("the bundle names a file that is not a plain name".into());
        }
        if !(f.sha256.len() == 64
            && f.sha256
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        {
            return Some(format!("the bundle's {} has no SHA-256", f.name));
        }
        if f.size < 0 {
            return Some(format!("the bundle's {} has a negative size", f.name));
        }
    }
    None
}

/// A native session that is (or may be) running: two writers would
/// corrupt it.
pub const LIVE_REFUSAL: &str = "the session is live in its harness: continuing or moving it now would make two writers; Follow it instead";
pub const CWD_REFUSAL: &str =
    "its directory is not one the host offers (start belai rc with --dir for it)";
pub const UNCERTAIN_REFUSAL: &str = "the session may still be running (written in the last minute): confirm it has ended to continue";

fn hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn harness_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

/// One host row made safe to store, or None when its key or harness id is
/// malformed. `node_id` and `seen_at` are filled by the store.
pub fn clean_row(raw: &NativeSession) -> Option<NativeSession> {
    let key = raw.key.trim().to_ascii_lowercase();
    if !hex64(&key) || !harness_id(raw.harness.trim()) {
        return None;
    }
    let plain = |s: &str, max: usize| -> String {
        s.chars()
            .filter(|c| !c.is_control())
            .take(max)
            .collect::<String>()
    };
    let live = match raw.live.trim() {
        l @ ("live" | "uncertain" | "idle") => l.to_string(),
        // Unknown means it could be running: the safe reading.
        _ => "uncertain".to_string(),
    };
    Some(NativeSession {
        node_id: String::new(),
        key,
        harness: raw.harness.trim().to_string(),
        native_id: plain(raw.native_id.trim(), 200),
        format: plain(raw.format.trim(), 40),
        cwd: plain(&raw.cwd, 4096),
        title: clean_line(&raw.title, TITLE_MAX),
        modified_at: raw.modified_at.max(0),
        size: raw.size.max(0),
        turns: raw.turns.clamp(0, i64::from(u32::MAX)),
        live,
        live_pid: raw.live_pid.max(0),
        resumable: raw.resumable,
        teleportable: raw.teleportable,
        cwd_offered: raw.cwd_offered,
        refusal: clean_line(&raw.refusal, REFUSAL_MAX),
        seen_at: 0,
    })
}

/// Whether `dir` is one of the node's trusted directories (or below one).
pub fn offered_dir(node: &Node, dir: &str) -> bool {
    let dir = dir.trim().trim_end_matches('/');
    !dir.is_empty()
        && !dir.split('/').any(|p| p == "..")
        && node.host.trusted_dirs.iter().any(|t| {
            let t = t.trim_end_matches('/');
            !t.is_empty() && (dir == t || dir.starts_with(&format!("{t}/")))
        })
}

/// The node reports native sessions and takes `Dispatch.native_adopt`.
pub fn adopts(node: &Node) -> bool {
    let c = &node.host.capabilities;
    c.native_sessions && c.takes_feature(FEATURE)
}

fn launchable(node: &Node, harness: &str) -> bool {
    node.host
        .harnesses
        .iter()
        .any(|h| h.id == harness && h.launchable())
}

/// Why `action` is refused for `row` on `source` (and, for a teleport,
/// `target` with its directory; None checks the source side only, as the
/// list does before a target is picked). Pure: no I/O.
pub fn refusal(
    row: &NativeSession,
    action: AdoptAction,
    confirm_uncertain: bool,
    source: &Node,
    target: Option<(&Node, &str)>,
) -> Option<String> {
    let why = |fallback: &str| -> Option<String> {
        Some(if row.refusal.is_empty() {
            fallback.to_string()
        } else {
            row.refusal.clone()
        })
    };
    if source.revoked_at.is_some() {
        return Some(format!("node {} is revoked", source.name));
    }
    if !adopts(source) {
        return Some(format!(
            "node {} does not adopt native sessions (update belai on the host)",
            source.name
        ));
    }
    if !row.cwd_offered {
        // Not why(): the host's own refusal names its first reason, which
        // for a live session is "still running", not the directory.
        return Some(CWD_REFUSAL.into());
    }
    match action {
        AdoptAction::Follow => {
            if row.live == "idle" {
                return Some("only a live session can be followed".into());
            }
        }
        AdoptAction::Resume | AdoptAction::Teleport => {
            if row.live == "live" {
                return Some(LIVE_REFUSAL.into());
            }
            if row.live != "idle" && !confirm_uncertain {
                return Some(UNCERTAIN_REFUSAL.into());
            }
        }
    }
    match action {
        AdoptAction::Resume => {
            if !row.resumable {
                return why("this harness cannot resume it");
            }
            if !launchable(source, &row.harness) {
                return Some(format!("node {} cannot start {}", source.name, row.harness));
            }
        }
        AdoptAction::Teleport => {
            if !row.teleportable {
                return why("this harness's sessions cannot be teleported");
            }
            if let Some((t, dir)) = target {
                if t.id == source.id {
                    return Some("a teleport moves a session to another node".into());
                }
                if t.revoked_at.is_some() {
                    return Some(format!("node {} is revoked", t.name));
                }
                if !adopts(t) {
                    return Some(format!(
                        "node {} does not adopt native sessions (update belai on the host)",
                        t.name
                    ));
                }
                if !launchable(t, &row.harness) {
                    return Some(format!("node {} cannot start {}", t.name, row.harness));
                }
                if !offered_dir(t, dir) {
                    return Some(format!("pick one of node {}'s trusted directories", t.name));
                }
            }
        }
        AdoptAction::Follow => {}
    }
    None
}

/// Whether a teleport's session id names a native session.
pub fn native_teleport_key(session_id: &str) -> Option<&str> {
    session_id.strip_prefix(TELEPORT_PREFIX)
}

impl Core {
    async fn native_audit(
        &self,
        event: &str,
        msg: String,
        payload: Value,
        node: &str,
        session: &str,
        actor: &str,
    ) -> Result<()> {
        let subject = payload
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or(node)
            .to_string();
        self.emit(event, &subject, &payload).await?;
        let actor = if actor.is_empty() { "owner" } else { actor };
        self.audit_record(LedgerDraft {
            kind: "native".into(),
            actor: actor.into(),
            actor_kind: if actor.starts_with("node:") {
                "host"
            } else {
                "user"
            }
            .into(),
            msg,
            subject: json!({"node": node, "key": subject, "session": session}),
            payload,
            node_id: node.into(),
            session_id: session.into(),
            ..Default::default()
        })
        .await?;
        Ok(())
    }

    /// Stores a node's native frame (rows cleaned, malformed ones dropped,
    /// at most [`MAX_PER_NODE`]). Returns how many rows the node has now.
    pub async fn native_apply(&self, node_id: &str, f: NativeFrame) -> Result<i64> {
        let upsert: Vec<NativeSession> = f
            .upsert
            .iter()
            .take(MAX_PER_NODE)
            .filter_map(clean_row)
            .collect();
        let removed: Vec<String> = f
            .removed
            .iter()
            .take(MAX_PER_NODE)
            .map(|k| k.trim().to_ascii_lowercase())
            .filter(|k| hex64(k))
            .collect();
        let total = self
            .store()
            .apply_native_sessions(node_id, f.full, &upsert, &removed, MAX_PER_NODE)
            .await?;
        self.emit(
            kinds::NATIVE_UPDATED,
            node_id,
            &json!({"full": f.full, "upserted": upsert.len(), "removed": removed.len(),
                    "total": total, "scannedAt": f.scanned_at}),
        )
        .await?;
        Ok(total)
    }

    /// Native sessions, most recently modified first.
    pub async fn native_sessions(&self, q: &NativeQuery) -> Result<Vec<NativeSession>> {
        self.store().native_sessions(q).await
    }

    async fn native_refuse(&self, req: &AdoptRequest, harness: &str, why: String) -> anyhow::Error {
        let payload = json!({"node": req.node_id, "key": req.key, "action": req.action,
            "harness": harness, "targetNode": req.target_node, "targetCwd": req.target_cwd,
            "confirmedUncertain": req.confirm_uncertain, "origin": {"actor": req.actor},
            "reason": why, "outcome": "refused"});
        let _ = self
            .native_audit(
                kinds::NATIVE_REFUSED,
                format!("native.adopt {} refused: {why}", req.action),
                payload,
                &req.node_id,
                "",
                &req.actor,
            )
            .await;
        let _ = self
            .store()
            .insert_native_adoption(&NativeAdoption {
                id: uuid::Uuid::now_v7().to_string(),
                node_id: req.node_id.clone(),
                key: req.key.clone(),
                action: req.action.clone(),
                target_node: req.target_node.clone(),
                actor: req.actor.clone(),
                outcome: format!("refused: {why}").chars().take(300).collect(),
                ..Default::default()
            })
            .await;
        anyhow::anyhow!(why)
    }

    /// Adopts a native session (see the module docs). Every refusal is
    /// emitted, audited and recorded with the request's origin.
    pub async fn adopt_native(&self, req: &AdoptRequest) -> Result<Adopted> {
        let mut req = req.clone();
        if req.actor.is_empty() {
            req.actor = "owner".into();
        }
        req.key = req.key.trim().to_ascii_lowercase();
        let Some(action) = AdoptAction::parse(&req.action) else {
            let why = format!(
                "unknown action {:?} (resume, follow or teleport)",
                req.action
            );
            return Err(self.native_refuse(&req, "", why).await);
        };
        req.action = action.as_str().into();
        // New work on a node (two for a teleport): the kill switch first.
        if let Err(e) = crate::control::check(self, "dispatch", &req.node_id, &req.actor).await {
            let _ = self.native_refuse(&req, "", e.to_string()).await;
            return Err(e);
        }
        let Some(source) = self.store().node(&req.node_id).await? else {
            return Err(self.native_refuse(&req, "", "unknown node".into()).await);
        };
        let row = match self.store().native_session(&req.node_id, &req.key).await? {
            Some(r) => r,
            None => {
                let why = "the node does not report that native session".to_string();
                return Err(self.native_refuse(&req, "", why).await);
            }
        };
        let target = if action == AdoptAction::Teleport {
            if req.target_node.is_empty() || req.target_cwd.trim().is_empty() {
                let why = "a teleport names the target node and one of its directories".into();
                return Err(self.native_refuse(&req, &row.harness, why).await);
            }
            match self.store().node(&req.target_node).await? {
                Some(t) => Some(t),
                None => {
                    let why = "unknown target node".to_string();
                    return Err(self.native_refuse(&req, &row.harness, why).await);
                }
            }
        } else {
            None
        };
        let dir = req.target_cwd.trim().trim_end_matches('/').to_string();
        if let Some(why) = refusal(
            &row,
            action,
            req.confirm_uncertain,
            &source,
            target.as_ref().map(|t| (t, dir.as_str())),
        ) {
            return Err(self.native_refuse(&req, &row.harness, why).await);
        }
        let uncertain = row.live == "uncertain";
        let adoption_id = uuid::Uuid::now_v7().to_string();
        let origin = json!({"actor": req.actor, "adoptionId": adoption_id});
        let mut out = Adopted {
            adoption_id: adoption_id.clone(),
            ..Default::default()
        };
        let mut adoption = NativeAdoption {
            id: adoption_id.clone(),
            node_id: req.node_id.clone(),
            key: req.key.clone(),
            action: req.action.clone(),
            target_node: req.target_node.clone(),
            actor: req.actor.clone(),
            ..Default::default()
        };
        match action {
            AdoptAction::Resume | AdoptAction::Follow => {
                let mut spec = DispatchSpec {
                    kind: "session".into(),
                    cwd: row.cwd.clone(),
                    harness: row.harness.clone(),
                    harness_keys: "own_login".into(),
                    origin_json: origin.to_string(),
                    native_adopt: req.action.clone(),
                    native_key: req.key.clone(),
                    ..Default::default()
                };
                if uncertain && req.confirm_uncertain && action == AdoptAction::Resume {
                    spec.options.insert(OPT_CONFIRM.into(), "uncertain".into());
                }
                let id = match self.gateway() {
                    Ok(g) => g.dispatch(&req.node_id, spec).await,
                    Err(e) => Err(e),
                };
                let id = match id {
                    Ok(id) => id,
                    Err(e) => {
                        return Err(self
                            .native_refuse(&req, &row.harness, format!("{e:#}"))
                            .await);
                    }
                };
                adoption.dispatch_id = id.clone();
                adoption.outcome = "dispatched".into();
                out.dispatch_id = id;
            }
            AdoptAction::Teleport => {
                let meta = TeleportNative {
                    adoption_id: adoption_id.clone(),
                    key: req.key.clone(),
                    harness: row.harness.clone(),
                    format: row.format.clone(),
                    native_id: row.native_id.clone(),
                    src_cwd: row.cwd.clone(),
                    dst_cwd: dir.clone(),
                    actor: req.actor.clone(),
                    schema_version: String::new(),
                    confirm_uncertain: uncertain && req.confirm_uncertain,
                    files: Vec::new(),
                };
                let t = match self
                    .teleport_request_native(&req.node_id, &req.target_node, &row, &meta)
                    .await
                {
                    Ok(t) => t,
                    Err(e) => {
                        return Err(self
                            .native_refuse(&req, &row.harness, format!("{e:#}"))
                            .await);
                    }
                };
                adoption.teleport_id = t.id.clone();
                adoption.outcome = "requested".into();
                out.teleport_id = t.id;
            }
        }
        self.store().insert_native_adoption(&adoption).await?;
        self.native_audit(
            kinds::NATIVE_ADOPT,
            format!("native.adopt {} of a {} session", req.action, row.harness),
            json!({"node": req.node_id, "key": req.key, "action": req.action,
                   "harness": row.harness, "format": row.format, "nativeId": row.native_id,
                   "live": row.live, "confirmedUncertain": uncertain && req.confirm_uncertain,
                   "targetNode": req.target_node, "targetCwd": dir,
                   "dispatchId": out.dispatch_id, "teleportId": out.teleport_id,
                   "adoptionId": adoption_id, "origin": origin, "outcome": adoption.outcome}),
            &req.node_id,
            "",
            &req.actor,
        )
        .await?;
        Ok(out)
    }

    /// A session upserted naming `dispatch_id`: names the session its
    /// adoption became. Returns whether it is a read-only `follow` mirror.
    pub async fn native_link_session(
        &self,
        node_id: &str,
        session_id: &str,
        dispatch_id: &str,
    ) -> Result<bool> {
        let Some(a) = self
            .store()
            .native_adoption_by_dispatch(dispatch_id)
            .await?
        else {
            return Ok(false);
        };
        // Only the node the dispatch went to speaks for it.
        let Some(d) = self.store().dispatch(dispatch_id).await? else {
            return Ok(false);
        };
        if d.node_id != node_id {
            return Ok(false);
        }
        self.store()
            .link_native_adoption(dispatch_id, session_id)
            .await?;
        Ok(a.action == "follow")
    }

    /// Whether a session only mirrors a live native session: no prompt,
    /// answer, command, key or screen reaches it.
    /// Either the adoption says so, or the host upserted the session as a
    /// follow mirror (mode "follow").
    pub async fn native_read_only(&self, session_id: &str) -> Result<bool> {
        if self.store().native_follow_session(session_id).await? {
            return Ok(true);
        }
        Ok(self
            .store()
            .session(session_id)
            .await?
            .is_some_and(|s| s.kind == "harness" && s.mode == FOLLOW_MODE))
    }

    /// The metadata of a native teleport, if `teleport_id` is one.
    pub async fn teleport_native(&self, teleport_id: &str) -> Result<Option<TeleportNative>> {
        Ok(self
            .store()
            .setting(&teleport_key(teleport_id))
            .await?
            .and_then(|s| serde_json::from_str(&s).ok()))
    }

    /// Keeps the schema version a native upload's header named, for the
    /// target's download header.
    pub async fn teleport_native_schema(&self, teleport_id: &str, version: &str) -> Result<()> {
        let v: String = version
            .chars()
            .filter(|c| !c.is_control())
            .take(40)
            .collect();
        if let Some(mut m) = self.teleport_native(teleport_id).await? {
            m.schema_version = v;
            self.store()
                .set_setting(&teleport_key(teleport_id), &serde_json::to_string(&m)?)
                .await?;
        }
        Ok(())
    }

    /// Records the file list of a native upload's header (checked with
    /// [`check_native_files`]; a list that does not fit refuses the upload).
    pub async fn teleport_native_files(
        &self,
        teleport_id: &str,
        files: Vec<NativeFileRef>,
    ) -> Result<Option<String>> {
        if let Some(why) = check_native_files(&files) {
            return Ok(Some(why));
        }
        if let Some(mut m) = self.teleport_native(teleport_id).await? {
            m.files = files;
            self.store()
                .set_setting(&teleport_key(teleport_id), &serde_json::to_string(&m)?)
                .await?;
        }
        Ok(None)
    }

    /// The native bundle of teleport `t` is stored: audits
    /// `native.teleport` and sends the target its `teleport_in` dispatch.
    /// Returns the dispatch id.
    pub async fn native_teleport_ready(&self, t: &kls_store::audit::Teleport) -> Result<String> {
        let Some(meta) = self.teleport_native(&t.id).await? else {
            bail!("teleport {} is not a native teleport", t.id);
        };
        let spec = DispatchSpec {
            kind: "session".into(),
            cwd: meta.dst_cwd.clone(),
            harness: meta.harness.clone(),
            harness_keys: "own_login".into(),
            origin_json: json!({"actor": meta.actor, "adoptionId": meta.adoption_id,
                                "teleportId": t.id})
            .to_string(),
            native_adopt: "teleport_in".into(),
            native_key: meta.key.clone(),
            options: [(OPT_TELEPORT_ID.to_string(), t.id.clone())].into(),
            ..Default::default()
        };
        let sent = match self.gateway() {
            Ok(g) => g.dispatch(&t.to_node, spec).await,
            Err(e) => Err(e),
        };
        let (dispatch_id, outcome) = match &sent {
            Ok(id) => (id.clone(), "dispatched".to_string()),
            Err(e) => (String::new(), format!("failed: {e:#}")),
        };
        let outcome: String = outcome.chars().take(300).collect();
        let _ = self
            .store()
            .update_native_adoption(&meta.adoption_id, &dispatch_id, &outcome)
            .await;
        self.native_audit(
            kinds::NATIVE_TELEPORT,
            format!("native.teleport of a {} session: {outcome}", meta.harness),
            json!({"node": t.from_node, "key": meta.key, "harness": meta.harness,
                   "format": meta.format, "teleportId": t.id, "toNode": t.to_node,
                   "dstCwd": meta.dst_cwd, "size": t.size, "sha256": t.sha256,
                   "files": meta.files, "confirmedUncertain": meta.confirm_uncertain,
                   "dispatchId": dispatch_id, "adoptionId": meta.adoption_id,
                   "origin": {"actor": meta.actor}, "outcome": outcome}),
            &t.from_node,
            "",
            &meta.actor,
        )
        .await?;
        sent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kls_store::{Capabilities, HarnessInfo, HostInfo};

    fn node(id: &str, native: bool) -> Node {
        Node {
            id: id.into(),
            name: id.into(),
            host: HostInfo {
                capabilities: Capabilities {
                    native_sessions: native,
                    dispatch_features: vec![FEATURE.into()],
                    ..Default::default()
                },
                trusted_dirs: vec!["/work".into()],
                harnesses: vec![HarnessInfo {
                    id: "claude-code".into(),
                    state: "launch".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            cert_serial: String::new(),
            created_at: 0,
            last_seen_at: None,
            revoked_at: None,
            revoked_reason: None,
            node_seq: 0,
            server_acked: 0,
            kind: "node".into(),
        }
    }

    fn row(live: &str) -> NativeSession {
        NativeSession {
            key: "a".repeat(64),
            harness: "claude-code".into(),
            format: "jsonl-claude".into(),
            cwd: "/work/api".into(),
            live: live.into(),
            resumable: true,
            teleportable: true,
            cwd_offered: true,
            ..Default::default()
        }
    }

    #[test]
    fn rows_are_cleaned() {
        let mut r = row("weird");
        r.key = "A".repeat(64);
        r.title = format!("hi\u{1b}[31m\nthere{}", "x".repeat(300));
        r.refusal = "no\u{202e}pe".into();
        r.size = -5;
        let c = clean_row(&r).unwrap();
        assert_eq!(c.key, "a".repeat(64));
        assert_eq!(
            c.live, "uncertain",
            "unknown liveness reads as maybe running"
        );
        assert!(c.title.chars().count() <= TITLE_MAX);
        assert!(!c.title.chars().any(char::is_control));
        assert_eq!(c.refusal, "nope");
        assert_eq!(c.size, 0);
        let mut bad = row("idle");
        bad.key = "../etc".into();
        assert!(clean_row(&bad).is_none());
        let mut bad = row("idle");
        bad.harness = "rm -rf".into();
        assert!(clean_row(&bad).is_none());
    }

    #[test]
    fn refusals_by_action() {
        let src = node("a", true);
        let dst = node("b", true);
        use AdoptAction::*;
        assert_eq!(refusal(&row("idle"), Resume, false, &src, None), None);
        assert_eq!(
            refusal(&row("live"), Resume, true, &src, None).as_deref(),
            Some(LIVE_REFUSAL)
        );
        assert_eq!(refusal(&row("live"), Follow, false, &src, None), None);
        assert!(refusal(&row("idle"), Follow, false, &src, None).is_some());
        assert_eq!(
            refusal(&row("uncertain"), Resume, false, &src, None).as_deref(),
            Some(UNCERTAIN_REFUSAL)
        );
        assert_eq!(refusal(&row("uncertain"), Resume, true, &src, None), None);
        let mut r = row("idle");
        r.teleportable = false;
        r.refusal = "VS Code sessions are not teleportable".into();
        assert_eq!(
            refusal(&r, Teleport, false, &src, Some((&dst, "/work"))).as_deref(),
            Some("VS Code sessions are not teleportable")
        );
        assert_eq!(
            refusal(&row("idle"), Teleport, false, &src, Some((&dst, "/work/x"))),
            None
        );
        assert!(refusal(&row("idle"), Teleport, false, &src, Some((&dst, "/etc"))).is_some());
        assert!(
            refusal(
                &row("idle"),
                Teleport,
                false,
                &src,
                Some((&dst, "/work/../etc"))
            )
            .is_some()
        );
        assert!(refusal(&row("idle"), Teleport, false, &src, Some((&src, "/work"))).is_some());
        assert!(refusal(&row("idle"), Resume, false, &node("old", false), None).is_some());
        let mut r = row("idle");
        r.cwd_offered = false;
        assert!(refusal(&r, Follow, false, &src, None).is_some());
        // A live session in a directory the host does not offer names the
        // directory, not the host's first refusal ("still running").
        let mut r = row("live");
        r.cwd_offered = false;
        r.refusal = "the session is still running; follow it read-only instead".into();
        assert_eq!(
            refusal(&r, Follow, false, &src, None).as_deref(),
            Some(CWD_REFUSAL)
        );
    }
    #[test]
    fn native_file_lists_are_plain_names_with_sums() {
        let ok = |name: &str| NativeFileRef {
            name: name.into(),
            sha256: "0f".repeat(32),
            size: 3,
        };
        assert_eq!(check_native_files(&[ok("abc.jsonl"), ok("rows")]), None);
        for bad in ["", "..", "a/b", "../x", "a b", &"n".repeat(121)] {
            assert!(check_native_files(&[ok(bad)]).is_some(), "{bad:?}");
        }
        let mut upper = ok("a");
        upper.sha256 = "0F".repeat(32);
        assert!(check_native_files(&[upper]).is_some());
        let mut neg = ok("a");
        neg.size = -1;
        assert!(check_native_files(&[neg]).is_some());
        let many: Vec<_> = (0..=MAX_NATIVE_FILES)
            .map(|i| ok(&format!("f{i}")))
            .collect();
        assert!(check_native_files(&many).unwrap().contains("at most 64"));
    }
}
