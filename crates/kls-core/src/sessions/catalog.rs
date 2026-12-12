//! Every session of every host in one list: the ones recorded here and the
//! native ones the hosts report. A native session and the record of the
//! session that ran it are one row. When it was resumed more than once, its
//! files belong to the latest record ([`owner`]); the earlier records are
//! rows of their own, without it.
//!
//! The list is read host by host with the same limit for each, so a busy
//! host cannot push the others out. What an offline host last reported stays,
//! unless it was revoked and joined again: its new node reports the same files.

use crate::Core;
use anyhow::Result;
use kls_store::belai::HarnessLink;
use kls_store::native::{NativeQuery, NativeSession};
use kls_store::sessions::{Session, SessionQuery};
use std::collections::HashSet;

/// Rows of each kind read per host, until more are asked for.
pub const PAGE: i64 = 300;

/// One session: recorded here, native on its host, or both.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub session: Option<Session>,
    pub native: Option<NativeSession>,
}

impl Row {
    pub fn node_id(&self) -> &str {
        match (&self.session, &self.native) {
            (Some(s), _) => &s.node_id,
            (_, Some(n)) => &n.node_id,
            _ => "",
        }
    }

    /// When it last did something.
    pub fn at(&self) -> i64 {
        let s = self.session.as_ref().map_or(0, |s| s.seen_at);
        s.max(self.native.as_ref().map_or(0, |n| n.modified_at))
    }

    /// Still running, or it may be.
    pub fn open(&self) -> bool {
        match (&self.session, &self.native) {
            (Some(s), _) if s.is_open() => true,
            (_, Some(n)) => n.live != "idle",
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Catalog {
    /// The most recent first.
    pub rows: Vec<Row>,
    /// A host has more than the limit.
    pub more: bool,
}

/// The record a native session's files belong to: the latest that ran it.
pub fn owner<'a>(links: &'a [HarnessLink], harness: &str, native_id: &str) -> Option<&'a str> {
    links
        .iter()
        .find(|l| l.harness == harness && l.native_id == native_id)
        .map(|l| l.session_id.as_str())
}

/// The sessions of `node_id` (every belai host when empty), at most
/// `per_host` recorded and `per_host` native ones from each.
pub async fn catalog(core: &Core, node_id: &str, per_host: i64) -> Result<Catalog> {
    let store = core.store();
    let mut out = Catalog::default();
    let nodes = store.nodes().await?;
    let joined: HashSet<&str> = nodes
        .iter()
        .filter(|n| n.revoked_at.is_none() && !n.host.host_id.is_empty())
        .map(|n| n.host.host_id.as_str())
        .collect();
    for node in &nodes {
        if node.kind != "node" || (!node_id.is_empty() && node.id != node_id) {
            continue;
        }
        let sessions = store
            .sessions(&SessionQuery {
                node_id: Some(node.id.clone()),
                limit: per_host,
                ..Default::default()
            })
            .await?;
        // Only the records of a node its host replaced are still its own.
        let replaced = node.revoked_at.is_some() && joined.contains(node.host.host_id.as_str());
        let natives = if replaced {
            Vec::new()
        } else {
            store
                .native_sessions(&NativeQuery {
                    node_id: node.id.clone(),
                    limit: per_host,
                    ..Default::default()
                })
                .await?
        };
        out.more |= sessions.len() as i64 >= per_host || natives.len() as i64 >= per_host;
        let links = if replaced {
            Vec::new()
        } else {
            store.harness_links(&node.id).await?
        };
        let mut taken = HashSet::new();
        for s in sessions {
            let link = links.iter().find(|l| {
                l.session_id == s.id && owner(&links, &l.harness, &l.native_id) == Some(&s.id)
            });
            // Past the native limit, it is looked up on its own.
            let native = match link {
                None => None,
                Some(l) => match natives
                    .iter()
                    .find(|n| n.harness == l.harness && n.native_id == l.native_id)
                {
                    Some(n) => Some(n.clone()),
                    None => {
                        store
                            .native_session_by_id(&node.id, &l.harness, &l.native_id)
                            .await?
                    }
                },
            };
            if let Some(n) = &native {
                taken.insert(n.key.clone());
            }
            out.rows.push(Row {
                session: Some(s),
                native,
            });
        }
        for n in natives {
            if taken.contains(&n.key) {
                continue;
            }
            // Its record may be past the session limit. Two stores can hold
            // the same id: the record goes with one of them only.
            let session = match owner(&links, &n.harness, &n.native_id) {
                Some(id) if !out.rows.iter().any(|r| is_session(r, id)) => {
                    store.session(id).await?
                }
                _ => None,
            };
            out.rows.push(Row {
                session,
                native: Some(n),
            });
        }
    }
    out.rows.sort_by_key(|r| std::cmp::Reverse(r.at()));
    Ok(out)
}

fn is_session(r: &Row, id: &str) -> bool {
    r.session.as_ref().is_some_and(|s| s.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kls_store::belai::{SessionExtras, SessionHarness};

    async fn core() -> (Core, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path(), None).await.unwrap();
        for id in ["n1", "n2"] {
            core.store()
                .insert_node(id, id, &Default::default(), id, id)
                .await
                .unwrap();
        }
        (core, dir)
    }

    async fn ran(core: &Core, node: &str, id: &str, native_id: &str) {
        let s = Session {
            id: id.into(),
            kind: "harness".into(),
            provider: "codex".into(),
            ..Default::default()
        };
        core.session_upsert(node, s).await.unwrap();
        core.session_end(node, id, 1, "done").await.unwrap();
        let x = SessionExtras {
            session_id: id.into(),
            harness: Some(SessionHarness {
                harness: "codex".into(),
                session_id: native_id.into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        core.store().save_session_extras(&x).await.unwrap();
        // seen_at orders the records; keep them apart.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }

    fn native(node: &str, key: &str, native_id: &str, at: i64) -> NativeSession {
        NativeSession {
            node_id: node.into(),
            key: key.into(),
            harness: "codex".into(),
            native_id: native_id.into(),
            live: "idle".into(),
            modified_at: at,
            ..Default::default()
        }
    }

    async fn report(core: &Core, node: &str, rows: &[NativeSession]) {
        core.store()
            .apply_native_sessions(node, true, rows, &[], 5000)
            .await
            .unwrap();
    }

    fn of<'a>(c: &'a Catalog, id: &str) -> &'a Row {
        c.rows.iter().find(|r| is_session(r, id)).unwrap()
    }

    #[tokio::test]
    async fn a_record_and_its_native_session_are_one_row() {
        let (core, _d) = core().await;
        ran(&core, "n1", "old", "x").await;
        ran(&core, "n1", "new", "x").await;
        // The same id on another host is another session.
        report(
            &core,
            "n1",
            &[native("n1", "k1", "x", 5), native("n1", "k2", "y", 6)],
        )
        .await;
        report(&core, "n2", &[native("n2", "k3", "x", 7)]).await;

        let c = catalog(&core, "", PAGE).await.unwrap();
        assert_eq!(c.rows.len(), 4);
        assert!(!c.more);
        assert_eq!(of(&c, "new").native.as_ref().unwrap().key, "k1");
        assert!(of(&c, "old").native.is_none());
        let alone: Vec<&str> = c
            .rows
            .iter()
            .filter(|r| r.session.is_none())
            .map(|r| r.native.as_ref().unwrap().key.as_str())
            .collect();
        assert_eq!(alone, ["k3", "k2"], "most recent first");
        assert_eq!(catalog(&core, "n2", PAGE).await.unwrap().rows.len(), 1);
    }

    #[tokio::test]
    async fn a_busy_host_does_not_hide_the_others() {
        let (core, _d) = core().await;
        let busy: Vec<_> = (0..9)
            .map(|i| native("n1", &format!("b{i}"), &format!("b{i}"), 100 + i))
            .collect();
        report(&core, "n1", &busy).await;
        report(&core, "n2", &[native("n2", "k", "k", 1)]).await;
        let c = catalog(&core, "", 3).await.unwrap();
        assert!(c.more);
        assert_eq!(c.rows.len(), 4);
        assert!(c.rows.iter().any(|r| r.node_id() == "n2"));
    }

    #[tokio::test]
    async fn halves_past_the_limit_are_still_joined() {
        let (core, _d) = core().await;
        ran(&core, "n1", "first", "x").await;
        ran(&core, "n1", "second", "y").await;
        report(
            &core,
            "n1",
            &[native("n1", "kx", "x", 9), native("n1", "ky", "y", 1)],
        )
        .await;
        let c = catalog(&core, "n1", 1).await.unwrap();
        assert_eq!(c.rows.len(), 2);
        assert_eq!(of(&c, "first").native.as_ref().unwrap().key, "kx");
        assert_eq!(of(&c, "second").native.as_ref().unwrap().key, "ky");
    }

    #[tokio::test]
    async fn a_host_that_joined_again_lists_its_files_once() {
        let (core, _d) = core().await;
        let host = kls_store::HostInfo {
            host_id: "h".into(),
            ..Default::default()
        };
        core.store().update_node_host("n1", &host).await.unwrap();
        ran(&core, "n1", "record", "x").await;
        let rows = |n| [native(n, "kx", "x", 5), native(n, "ky", "y", 6)];
        report(&core, "n1", &rows("n1")).await;
        core.store().revoke_node("n1", "test").await.unwrap();
        let c = catalog(&core, "", PAGE).await.unwrap();
        assert_eq!(c.rows.len(), 2, "nothing replaced it yet");

        core.store().update_node_host("n2", &host).await.unwrap();
        report(&core, "n2", &rows("n2")).await;
        let c = catalog(&core, "", PAGE).await.unwrap();
        assert!(of(&c, "record").native.is_none(), "the record stays");
        let natives: Vec<&str> = c
            .rows
            .iter()
            .filter_map(|r| r.native.as_ref())
            .map(|n| n.node_id.as_str())
            .collect();
        assert_eq!(natives, ["n2", "n2"]);
        assert_eq!(c.rows.len(), 3);
    }
}
