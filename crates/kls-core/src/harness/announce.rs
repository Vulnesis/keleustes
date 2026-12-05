//! A2A announce and mandatory acks (harnesses.md, Phase 2).
//!
//! Any session, or the owner, may announce to every other live session.
//! Keleustes snapshots the recipients from the peer directory (minus the
//! sender) and stores one parent row plus one addressed delivery row per
//! reachable recipient. A recipient whose node is offline, or whose host
//! does not take announces (`Capabilities.a2a_announce`), is recorded as
//! `unreachable` and gets no delivery. Each reachable recipient must ack:
//! `noop` (acknowledged, no action; at most [`NOOP_TEXT_MAX`] chars) or
//! `plan` (the action plan, at most [`PLAN_TEXT_MAX`] bytes). The ack goes
//! back to the announce's sender. A recipient that has not acked within
//! `a2a.ack_ttl_ms` (default 30 minutes) is marked `expired` by the sweep.
//!
//! The kill switch and the blackout refuse announces and acks; an announce
//! is also capped at [`crate::board::A2A_TEXT_MAX`] bytes and limited to
//! [`ANNOUNCES_PER_MINUTE`] per sender. Every send, ack, refusal and
//! expiry is audited, with the text's size and sha256 but never the text.

use super::{OWNER_AGENT, kinds};
use crate::Core;
use crate::board::{A2A_TEXT_MAX, A2aSend};
use anyhow::{Result, bail};
use kls_store::board::{A2aMessage, A2aRecipient};
use kls_store::now_ms;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub mod keys {
    /// How long a recipient has to ack an announce, in ms (default 30 min).
    pub const ACK_TTL_MS: &str = "a2a.ack_ttl_ms";
}

pub const DEFAULT_ACK_TTL_MS: i64 = 30 * 60_000;
/// Announces one sender may make in a rolling minute.
pub const ANNOUNCES_PER_MINUTE: i64 = 3;
/// A `noop` ack's text, in chars.
pub const NOOP_TEXT_MAX: usize = 140;
/// A `plan` ack's text, in bytes.
pub const PLAN_TEXT_MAX: usize = 4096;
/// The decisions an ack to an announce may carry.
pub const ACK_DECISIONS: [&str; 2] = ["noop", "plan"];

/// Recipient states (`A2ARecipient.status`).
pub mod status {
    pub const PENDING: &str = "pending";
    pub const NOOP: &str = "noop";
    pub const PLAN: &str = "plan";
    pub const EXPIRED: &str = "expired";
    pub const UNREACHABLE: &str = "unreachable";
}

/// Checks an ack to an announce: its decision and its text's size.
pub fn check_ack(decision: &str, text: &str) -> std::result::Result<(), String> {
    match decision {
        "noop" if text.chars().count() > NOOP_TEXT_MAX => Err(format!(
            "a noop ack carries at most {NOOP_TEXT_MAX} characters"
        )),
        "noop" => Ok(()),
        "plan" if text.trim().is_empty() => Err("a plan ack carries the plan".into()),
        "plan" if text.len() > PLAN_TEXT_MAX => {
            Err(format!("a plan ack carries at most {PLAN_TEXT_MAX} bytes"))
        }
        "plan" => Ok(()),
        other => Err(format!(
            "an ack to an announce is noop or plan, not {other:?}"
        )),
    }
}

fn sha256_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

/// `<nodeId>:<sessionId>` split (the owner has neither).
fn agent_parts(agent: &str) -> (&str, &str) {
    if agent == OWNER_AGENT {
        return ("", "");
    }
    agent.split_once(':').unwrap_or((agent, ""))
}

impl Core {
    async fn a2a_audit(
        &self,
        event: &str,
        action: &str,
        agent: &str,
        payload: Value,
    ) -> Result<()> {
        let (node, session) = agent_parts(agent);
        let actor = if agent == OWNER_AGENT { "owner" } else { agent };
        self.harness_audit(event, action, payload, node, session, actor)
            .await
    }

    async fn announce_refused(&self, from: &str, surface: &str, why: String) -> Result<A2aSend> {
        self.a2a_audit(
            kinds::A2A_ANNOUNCE_REFUSED,
            "A2A announce refused",
            from,
            json!({"from": from, "reason": why, "surface": surface, "outcome": "refused"}),
        )
        .await?;
        Ok(A2aSend::refused(why))
    }

    /// How long recipients have to ack (`a2a.ack_ttl_ms`).
    pub async fn ack_ttl_ms(&self) -> Result<i64> {
        Ok(self
            .store()
            .setting(keys::ACK_TTL_MS)
            .await?
            .and_then(|v| v.trim().parse::<i64>().ok())
            .filter(|ms| *ms > 0)
            .unwrap_or(DEFAULT_ACK_TTL_MS))
    }

    /// Announces `text` from `from` (an agent id, or [`OWNER_AGENT`]) to
    /// every other live session. `id` is the sender's envelope id ("" for a
    /// new one): a resent announce returns what was stored. A refusal by
    /// policy (kill switch, blackout, rate limit) is `delivered: false`
    /// with the reason; a malformed announce is an error. Both are audited.
    pub async fn send_announce(
        &self,
        from: &str,
        text: &str,
        meta_json: &str,
        id: &str,
        surface: &str,
    ) -> Result<A2aSend> {
        if from.trim().is_empty() {
            bail!("an announce needs a sender");
        }
        if !id.is_empty()
            && let Some(prev) = self.store().a2a_message(id).await?
        {
            if !prev.is_announce_parent() || prev.from != from {
                bail!("envelope id {id} is taken");
            }
            return Ok(A2aSend {
                recipients: self.store().recipients(&prev.id).await?,
                broadcast_id: prev.id.clone(),
                message: Some(prev),
                delivered: true,
                refused: String::new(),
            });
        }
        if let Err(e) = crate::control::check_a2a(self, from, "*", surface).await {
            return self.announce_refused(from, surface, e.to_string()).await;
        }
        if text.trim().is_empty() {
            self.announce_refused(from, surface, "empty announce".into())
                .await?;
            bail!("an announce needs text");
        }
        if text.len() > A2A_TEXT_MAX {
            let why = format!("an announce carries at most {A2A_TEXT_MAX} bytes of text");
            self.announce_refused(from, surface, why.clone()).await?;
            bail!(why);
        }
        let now = now_ms();
        if self.store().announces_since(from, now - 60_000).await? >= ANNOUNCES_PER_MINUTE {
            return self
                .announce_refused(
                    from,
                    surface,
                    format!("rate limit: {ANNOUNCES_PER_MINUTE} announces a minute"),
                )
                .await;
        }

        // The recipient snapshot: every live session but the sender.
        let peers = self.a2a_peers("", 500).await?;
        let nodes = self.store().nodes().await?;
        let mut online: BTreeMap<String, bool> = BTreeMap::new();
        let ttl = self.ack_ttl_ms().await?;
        let bid = if id.is_empty() {
            format!("a2a-{}", uuid::Uuid::now_v7().simple())
        } else {
            id.to_string()
        };
        let mut list = Vec::new();
        for p in peers
            .iter()
            .filter(|p| p.agent_id != from && p.agent_id != OWNER_AGENT)
        {
            let node_id = agent_parts(&p.agent_id).0.to_string();
            if !online.contains_key(&node_id) {
                let up = crate::hosts::online(self, &node_id).await;
                online.insert(node_id.clone(), up);
            }
            let takes = nodes
                .iter()
                .find(|n| n.id == node_id)
                .is_some_and(|n| n.revoked_at.is_none() && n.host.capabilities.a2a_announce);
            let reachable = online[&node_id] && takes;
            let r = A2aRecipient {
                broadcast_id: bid.clone(),
                agent_id: p.agent_id.clone(),
                node_id,
                node_name: p.node_name.clone(),
                harness: p.harness.clone(),
                status: if reachable {
                    status::PENDING
                } else {
                    status::UNREACHABLE
                }
                .into(),
                ack_id: String::new(),
                at: now,
                expires_at: now + ttl,
            };
            let delivery = reachable.then(|| A2aMessage {
                id: format!("a2a-{}", uuid::Uuid::now_v7().simple()),
                from: from.into(),
                to: p.agent_id.clone(),
                thread_id: bid.clone(),
                text: text.into(),
                meta_json: meta_json.into(),
                at: now,
                kind: "announce".into(),
                broadcast_id: bid.clone(),
                ..Default::default()
            });
            list.push((r, delivery));
        }
        let parent = A2aMessage {
            id: bid.clone(),
            from: from.into(),
            thread_id: bid.clone(),
            text: text.into(),
            meta_json: if meta_json.trim().is_empty() {
                json!({"surface": surface}).to_string()
            } else {
                meta_json.into()
            },
            at: now,
            kind: "announce".into(),
            ..Default::default()
        };
        let (stored, delivered, new) = self.store().insert_announce(&parent, &list).await?;
        let recipients = self.store().recipients(&stored.id).await?;
        if new {
            self.emit(
                crate::board::kinds::A2A_SENT,
                &stored.id,
                &json!({"seq": stored.seq, "from": stored.from, "to": "", "threadId": stored.thread_id,
                        "kind": "announce", "deliveries": delivered.len()}),
            )
            .await?;
            let pending = recipients
                .iter()
                .filter(|r| r.status == status::PENDING)
                .count();
            self.a2a_audit(
                kinds::A2A_ANNOUNCE_SENT,
                "A2A announce sent",
                from,
                json!({"broadcastId": stored.id, "from": from, "recipients": recipients.len(),
                       "pending": pending, "unreachable": recipients.len() - pending,
                       "agents": recipients.iter().map(|r| r.agent_id.as_str()).collect::<Vec<_>>(),
                       "bytes": text.len(), "sha256": sha256_hex(text), "ttlMs": ttl,
                       "surface": surface, "outcome": "sent"}),
            )
            .await?;
        }
        Ok(A2aSend {
            broadcast_id: stored.id.clone(),
            message: Some(stored),
            delivered: true,
            refused: String::new(),
            recipients,
        })
    }

    /// Checks an ack `m` to the announce row `a` (the parent or the
    /// acker's delivery row) and addresses it to the announce's sender.
    /// Returns the broadcast id. A refusal is audited and is an error.
    pub(crate) async fn check_announce_ack(
        &self,
        m: &mut A2aMessage,
        a: &A2aMessage,
    ) -> Result<String> {
        let bid = if a.is_announce_parent() {
            a.id.clone()
        } else {
            a.broadcast_id.clone()
        };
        let addressed = !bid.is_empty()
            && (a.is_announce_parent() || a.to == m.from)
            && self.store().recipient(&bid, &m.from).await?.is_some();
        let why = if !addressed {
            Some("the announce was not addressed to this agent".to_string())
        } else {
            check_ack(&m.decision, &m.text).err()
        };
        if let Some(why) = why {
            self.a2a_audit(
                kinds::A2A_ACK_REFUSED,
                "A2A ack refused",
                &m.from,
                json!({"broadcastId": bid, "from": m.from, "replyTo": m.reply_to,
                       "decision": m.decision, "reason": why, "outcome": "refused"}),
            )
            .await?;
            bail!(why);
        }
        m.to = a.from.clone();
        m.broadcast_id = bid.clone();
        Ok(bid)
    }

    /// Records a stored ack `m` against its announce and audits it.
    pub(crate) async fn ack_received(&self, m: &A2aMessage, broadcast_id: &str) -> Result<()> {
        let recorded = self
            .store()
            .record_ack(broadcast_id, &m.from, &m.decision, &m.id, now_ms())
            .await?;
        self.a2a_audit(
            kinds::A2A_ACK_RECEIVED,
            "A2A ack received",
            &m.from,
            json!({"broadcastId": broadcast_id, "from": m.from, "to": m.to, "ackId": m.id,
                   "decision": m.decision, "bytes": m.text.len(), "sha256": sha256_hex(&m.text),
                   "recorded": recorded, "outcome": if recorded { "acked" } else { "duplicate" }}),
        )
        .await
    }

    /// Where each recipient of an announce stands (`Board.A2AAckStatus`).
    pub async fn a2a_ack_status(&self, broadcast_id: &str) -> Result<Vec<A2aRecipient>> {
        self.store().recipients(broadcast_id).await
    }

    /// Marks the pending recipients due by `now` expired, one audited
    /// entry per announce. Returns how many expired.
    pub async fn expire_acks(&self, now: i64) -> Result<usize> {
        let gone = self.store().expire_recipients(now).await?;
        let mut by: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for r in &gone {
            by.entry(r.broadcast_id.as_str())
                .or_default()
                .push(r.agent_id.as_str());
        }
        for (bid, agents) in by {
            let from = self
                .store()
                .a2a_message(bid)
                .await?
                .map(|m| m.from)
                .unwrap_or_default();
            self.harness_audit(
                kinds::A2A_ACK_EXPIRED,
                "A2A acks expired",
                json!({"broadcastId": bid, "from": from, "agents": agents, "outcome": "expired"}),
                "",
                bid,
                "sweep",
            )
            .await?;
        }
        Ok(gone.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kls_store::sessions::Session;

    async fn core() -> (Core, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (Core::open(dir.path(), None).await.unwrap(), dir)
    }

    #[test]
    fn ack_rules() {
        assert!(check_ack("noop", "").is_ok());
        assert!(check_ack("noop", &"é".repeat(NOOP_TEXT_MAX)).is_ok());
        assert!(check_ack("noop", &"x".repeat(NOOP_TEXT_MAX + 1)).is_err());
        assert!(check_ack("plan", "").is_err());
        assert!(check_ack("plan", &"x".repeat(PLAN_TEXT_MAX)).is_ok());
        assert!(check_ack("plan", &"x".repeat(PLAN_TEXT_MAX + 1)).is_err());
        assert!(check_ack("adjust", "x").is_err());
    }

    /// A live session on node `n1`, which the store does not know: offline.
    async fn live(c: &Core, id: &str) {
        c.store()
            .upsert_session(&Session {
                id: id.into(),
                node_id: "n1".into(),
                title: "work".into(),
                state: "live".into(),
                started_at: 1,
                updated_at: 1,
                ..Default::default()
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn offline_node_is_unreachable_and_owner_announce_audited() {
        let (c, _d) = core().await;
        live(&c, "s1").await;
        let sent = c.send_owner_a2a("", "freeze main", "").await.unwrap();
        assert!(sent.delivered);
        assert_eq!(sent.recipients.len(), 1);
        assert_eq!(sent.recipients[0].status, status::UNREACHABLE);
        let all = c.store().a2a_after(0, 10).await.unwrap();
        assert_eq!(all.len(), 1, "no delivery to an unreachable recipient");
        assert!(all[0].is_announce_parent());
        let ev = c.store().recent_events(50).await.unwrap();
        let e = ev
            .iter()
            .find(|e| e.kind == kinds::A2A_ANNOUNCE_SENT)
            .unwrap();
        assert!(!e.data_json.contains("freeze main"), "{}", e.data_json);
        // Nothing pending: nothing expires.
        assert_eq!(
            c.expire_acks(now_ms() + DEFAULT_ACK_TTL_MS).await.unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn ttl_setting() {
        let (c, _d) = core().await;
        assert_eq!(c.ack_ttl_ms().await.unwrap(), DEFAULT_ACK_TTL_MS);
        c.store()
            .set_setting(keys::ACK_TTL_MS, "1000")
            .await
            .unwrap();
        assert_eq!(c.ack_ttl_ms().await.unwrap(), 1000);
        c.store().set_setting(keys::ACK_TTL_MS, "-5").await.unwrap();
        assert_eq!(c.ack_ttl_ms().await.unwrap(), DEFAULT_ACK_TTL_MS);
    }
}
