//! Native sessions of third-party harnesses (migration 0272, native
//! adoption): the metadata a host reports in `NodeFrame.native`, and each
//! adoption the owner asked for. Never a transcript line, never a path.

use crate::{Store, now_ms};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use sqlx::any::AnyRow;

/// One native session a host reports (`NativeSession`), cleaned by
/// `kls_core::native` before it is stored.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeSession {
    pub node_id: String,
    /// sha256(harness, native id, path) hex, the host's key for it.
    pub key: String,
    /// Registry id ("claude-code", "codex", ...).
    pub harness: String,
    pub native_id: String,
    /// "jsonl-claude", "jsonl-codex", "jsonl-pi", "sqlite-goose", ...
    pub format: String,
    pub cwd: String,
    /// Untrusted host text, sanitized, at most 120 characters.
    pub title: String,
    pub modified_at: i64,
    pub size: i64,
    pub turns: i64,
    /// "live", "uncertain" or "idle".
    pub live: String,
    pub live_pid: i64,
    pub resumable: bool,
    pub teleportable: bool,
    /// cwd is a directory the host offers.
    pub cwd_offered: bool,
    /// Why an action is not offered (untrusted, at most 200 characters).
    pub refusal: String,
    /// Server clock of the frame that last carried it.
    pub seen_at: i64,
}

/// What the native session list shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeQuery {
    /// "" every node.
    pub node_id: String,
    /// "" every harness.
    pub harness: String,
    /// Part of the directory ("" any).
    pub cwd: String,
    /// Only sessions modified at or after this (0 any).
    pub since: i64,
    /// 0: 500.
    pub limit: i64,
}

/// One adoption the owner asked for (resume, follow, teleport).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeAdoption {
    pub id: String,
    /// The node the native session is on.
    pub node_id: String,
    pub key: String,
    /// "resume", "follow" or "teleport".
    pub action: String,
    /// teleport: the node it moves to.
    pub target_node: String,
    /// The session dispatch it sent (for a teleport, the target's
    /// `teleport_in`, once the bundle is stored).
    pub dispatch_id: String,
    pub teleport_id: String,
    /// The Keleustes session it became, once the host reports one.
    pub session_id: String,
    /// Who asked (provenance).
    pub actor: String,
    pub at: i64,
    /// "queued", "requested", "dispatched", "refused: ...", "failed: ...".
    pub outcome: String,
}

const COLS: &str = "node_id, key, harness, native_id, format, cwd, title, modified_at, size, \
                    turns, live, live_pid, resumable, teleportable, cwd_offered, refusal, seen_at";

const ADOPTION_COLS: &str = "id, node_id, key, action, target_node, dispatch_id, teleport_id, \
                             session_id, actor, at, outcome";

fn row_of(r: &AnyRow) -> Result<NativeSession> {
    Ok(NativeSession {
        node_id: r.try_get("node_id")?,
        key: r.try_get("key")?,
        harness: r.try_get("harness")?,
        native_id: r.try_get("native_id")?,
        format: r.try_get("format")?,
        cwd: r.try_get("cwd")?,
        title: r.try_get("title")?,
        modified_at: r.try_get("modified_at")?,
        size: r.try_get("size")?,
        turns: r.try_get("turns")?,
        live: r.try_get("live")?,
        live_pid: r.try_get("live_pid")?,
        resumable: r.try_get::<i64, _>("resumable")? != 0,
        teleportable: r.try_get::<i64, _>("teleportable")? != 0,
        cwd_offered: r.try_get::<i64, _>("cwd_offered")? != 0,
        refusal: r.try_get("refusal")?,
        seen_at: r.try_get("seen_at")?,
    })
}

fn adoption_of(r: &AnyRow) -> Result<NativeAdoption> {
    Ok(NativeAdoption {
        id: r.try_get("id")?,
        node_id: r.try_get("node_id")?,
        key: r.try_get("key")?,
        action: r.try_get("action")?,
        target_node: r.try_get("target_node")?,
        dispatch_id: r.try_get("dispatch_id")?,
        teleport_id: r.try_get("teleport_id")?,
        session_id: r.try_get("session_id")?,
        actor: r.try_get("actor")?,
        at: r.try_get("at")?,
        outcome: r.try_get("outcome")?,
    })
}

impl Store {
    async fn put_native_rows(
        &self,
        tx: &mut sqlx::Transaction<'static, sqlx::Any>,
        node_id: &str,
        rows: &[NativeSession],
        seen_at: i64,
    ) -> Result<()> {
        let ins = format!(
            "INSERT INTO native_sessions ({COLS}) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
        );
        for r in rows {
            sqlx::query(self.sql("DELETE FROM native_sessions WHERE node_id = ? AND key = ?"))
                .bind(node_id)
                .bind(&r.key)
                .execute(&mut **tx)
                .await?;
            sqlx::query(self.sql(&ins))
                .bind(node_id)
                .bind(&r.key)
                .bind(&r.harness)
                .bind(&r.native_id)
                .bind(&r.format)
                .bind(&r.cwd)
                .bind(&r.title)
                .bind(r.modified_at)
                .bind(r.size)
                .bind(r.turns)
                .bind(&r.live)
                .bind(r.live_pid)
                .bind(r.resumable as i64)
                .bind(r.teleportable as i64)
                .bind(r.cwd_offered as i64)
                .bind(&r.refusal)
                .bind(seen_at)
                .execute(&mut **tx)
                .await?;
        }
        Ok(())
    }

    /// Applies one native frame for a node in one transaction: `full`
    /// replaces every row the node had, else `upsert` adds or replaces rows
    /// by key and `removed` drops keys. Then keeps at most `cap` rows, the
    /// most recently modified. Returns the node's row count after.
    pub async fn apply_native_sessions(
        &self,
        node_id: &str,
        full: bool,
        upsert: &[NativeSession],
        removed: &[String],
        cap: usize,
    ) -> Result<i64> {
        let now = now_ms();
        let mut tx = self.begin_write().await?;
        if full {
            sqlx::query(self.sql("DELETE FROM native_sessions WHERE node_id = ?"))
                .bind(node_id)
                .execute(&mut *tx)
                .await?;
        } else {
            for k in removed {
                sqlx::query(self.sql("DELETE FROM native_sessions WHERE node_id = ? AND key = ?"))
                    .bind(node_id)
                    .bind(k)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        self.put_native_rows(&mut tx, node_id, upsert, now).await?;
        // Over the cap: the least recently modified go.
        let over = sqlx::query(self.sql(
            "SELECT key FROM native_sessions WHERE node_id = ? \
             ORDER BY modified_at DESC, key LIMIT ? OFFSET ?",
        ))
        .bind(node_id)
        .bind(i64::MAX)
        .bind(cap as i64)
        .fetch_all(&mut *tx)
        .await?;
        for r in &over {
            let k: String = r.try_get("key")?;
            sqlx::query(self.sql("DELETE FROM native_sessions WHERE node_id = ? AND key = ?"))
                .bind(node_id)
                .bind(&k)
                .execute(&mut *tx)
                .await?;
        }
        let n: i64 =
            sqlx::query(self.sql("SELECT COUNT(*) AS n FROM native_sessions WHERE node_id = ?"))
                .bind(node_id)
                .fetch_one(&mut *tx)
                .await?
                .try_get("n")?;
        tx.commit().await?;
        Ok(n)
    }

    /// The native session a harness session on `node_id` wrote, by the
    /// harness's own id; the most recent when two stores hold that id.
    pub async fn native_session_by_id(
        &self,
        node_id: &str,
        harness: &str,
        native_id: &str,
    ) -> Result<Option<NativeSession>> {
        let r = sqlx::query(self.sql(&format!(
            "SELECT {COLS} FROM native_sessions WHERE node_id = ? AND harness = ? \
             AND native_id = ? ORDER BY modified_at DESC, key LIMIT 1"
        )))
        .bind(node_id)
        .bind(harness)
        .bind(native_id)
        .fetch_optional(&self.pool)
        .await?;
        r.as_ref().map(row_of).transpose()
    }

    /// One native session of a node.
    pub async fn native_session(&self, node_id: &str, key: &str) -> Result<Option<NativeSession>> {
        let r = sqlx::query(self.sql(&format!(
            "SELECT {COLS} FROM native_sessions WHERE node_id = ? AND key = ?"
        )))
        .bind(node_id)
        .bind(key)
        .fetch_optional(&self.pool)
        .await?;
        r.as_ref().map(row_of).transpose()
    }

    /// Native sessions, most recently modified first.
    pub async fn native_sessions(&self, q: &NativeQuery) -> Result<Vec<NativeSession>> {
        let limit = if q.limit <= 0 { 500 } else { q.limit };
        let rows = sqlx::query(self.sql(&format!(
            "SELECT {COLS} FROM native_sessions \
             WHERE (? = '' OR node_id = ?) AND (? = '' OR harness = ?) \
             AND (? = '' OR cwd LIKE ?) AND modified_at >= ? \
             ORDER BY modified_at DESC, key LIMIT ?"
        )))
        .bind(&q.node_id)
        .bind(&q.node_id)
        .bind(&q.harness)
        .bind(&q.harness)
        .bind(&q.cwd)
        .bind(format!("%{}%", q.cwd.replace(['%', '_'], "")))
        .bind(q.since.max(0))
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row_of).collect()
    }

    /// Records an adoption.
    pub async fn insert_native_adoption(&self, a: &NativeAdoption) -> Result<()> {
        sqlx::query(self.sql(&format!(
            "INSERT INTO native_adoptions ({ADOPTION_COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
        )))
        .bind(&a.id)
        .bind(&a.node_id)
        .bind(&a.key)
        .bind(&a.action)
        .bind(&a.target_node)
        .bind(&a.dispatch_id)
        .bind(&a.teleport_id)
        .bind(&a.session_id)
        .bind(&a.actor)
        .bind(if a.at > 0 { a.at } else { now_ms() })
        .bind(&a.outcome)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Sets an adoption's dispatch (when not empty) and outcome.
    pub async fn update_native_adoption(
        &self,
        id: &str,
        dispatch_id: &str,
        outcome: &str,
    ) -> Result<bool> {
        let res = sqlx::query(self.sql(
            "UPDATE native_adoptions SET dispatch_id = CASE WHEN ? = '' THEN dispatch_id ELSE ? END, \
             outcome = ? WHERE id = ?",
        ))
        .bind(dispatch_id)
        .bind(dispatch_id)
        .bind(outcome)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn native_adoption(&self, id: &str) -> Result<Option<NativeAdoption>> {
        let r = sqlx::query(self.sql(&format!(
            "SELECT {ADOPTION_COLS} FROM native_adoptions WHERE id = ?"
        )))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        r.as_ref().map(adoption_of).transpose()
    }

    /// The adoption a dispatch was sent for.
    pub async fn native_adoption_by_dispatch(
        &self,
        dispatch_id: &str,
    ) -> Result<Option<NativeAdoption>> {
        if dispatch_id.is_empty() {
            return Ok(None);
        }
        let r = sqlx::query(self.sql(&format!(
            "SELECT {ADOPTION_COLS} FROM native_adoptions WHERE dispatch_id = ?"
        )))
        .bind(dispatch_id)
        .fetch_optional(&self.pool)
        .await?;
        r.as_ref().map(adoption_of).transpose()
    }

    /// The adoption a teleport moves.
    pub async fn native_adoption_by_teleport(
        &self,
        teleport_id: &str,
    ) -> Result<Option<NativeAdoption>> {
        if teleport_id.is_empty() {
            return Ok(None);
        }
        let r = sqlx::query(self.sql(&format!(
            "SELECT {ADOPTION_COLS} FROM native_adoptions WHERE teleport_id = ?"
        )))
        .bind(teleport_id)
        .fetch_optional(&self.pool)
        .await?;
        r.as_ref().map(adoption_of).transpose()
    }

    /// Adoptions, newest first (`node_id` "" for every node).
    pub async fn native_adoptions(&self, node_id: &str, limit: i64) -> Result<Vec<NativeAdoption>> {
        let rows = sqlx::query(self.sql(&format!(
            "SELECT {ADOPTION_COLS} FROM native_adoptions WHERE (? = '' OR node_id = ?) \
             ORDER BY at DESC, id DESC LIMIT ?"
        )))
        .bind(node_id)
        .bind(node_id)
        .bind(limit.max(1))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(adoption_of).collect()
    }

    /// Names the session an adoption's dispatch became (once).
    pub async fn link_native_adoption(&self, dispatch_id: &str, session_id: &str) -> Result<bool> {
        let res = sqlx::query(self.sql(
            "UPDATE native_adoptions SET session_id = ? WHERE dispatch_id = ? AND session_id = ''",
        ))
        .bind(session_id)
        .bind(dispatch_id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Whether a session is a read-only mirror of a live native session
    /// (an adoption with action "follow").
    pub async fn native_follow_session(&self, session_id: &str) -> Result<bool> {
        if session_id.is_empty() {
            return Ok(false);
        }
        let row = sqlx::query(self.sql(
            "SELECT COUNT(*) AS n FROM native_adoptions WHERE session_id = ? AND action = 'follow'",
        ))
        .bind(session_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.try_get::<i64, _>("n")? > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn stores() -> Vec<(Store, Option<tempfile::TempDir>)> {
        let dir = tempfile::tempdir().unwrap();
        let mut out = vec![(
            Store::open_sqlite(&dir.path().join("t.db")).await.unwrap(),
            Some(dir),
        )];
        if let Ok(url) = std::env::var("KLS_TEST_POSTGRES_URL") {
            let s = Store::open(&url).await.unwrap();
            sqlx::query("DELETE FROM native_sessions")
                .execute(&s.pool)
                .await
                .unwrap();
            sqlx::query("DELETE FROM native_adoptions")
                .execute(&s.pool)
                .await
                .unwrap();
            out.push((s, None));
        }
        out
    }

    fn row(key: &str, modified: i64) -> NativeSession {
        NativeSession {
            key: key.into(),
            harness: "claude-code".into(),
            native_id: format!("id-{key}"),
            format: "jsonl-claude".into(),
            cwd: "/work/api".into(),
            title: "fix the build".into(),
            modified_at: modified,
            live: "idle".into(),
            resumable: true,
            cwd_offered: true,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn native_frames_replace_upsert_remove_and_cap() {
        for (s, _dir) in stores().await {
            let n = s
                .apply_native_sessions("n1", true, &[row("a", 1), row("b", 2)], &[], 10)
                .await
                .unwrap();
            assert_eq!(n, 2);
            s.apply_native_sessions("n2", true, &[row("a", 5)], &[], 10)
                .await
                .unwrap();
            // A delta: one replaced, one removed, one added.
            let mut b = row("b", 9);
            b.live = "live".into();
            let n = s
                .apply_native_sessions("n1", false, &[b, row("c", 3)], &["a".into()], 10)
                .await
                .unwrap();
            assert_eq!(n, 2);
            let got = s
                .native_sessions(&NativeQuery {
                    node_id: "n1".into(),
                    ..Default::default()
                })
                .await
                .unwrap();
            assert_eq!(
                got.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
                ["b", "c"]
            );
            assert_eq!(got[0].live, "live");
            assert!(got[0].seen_at > 0);
            // Full replaces only that node's rows.
            s.apply_native_sessions("n1", true, &[row("d", 4)], &[], 10)
                .await
                .unwrap();
            assert!(s.native_session("n1", "b").await.unwrap().is_none());
            assert!(s.native_session("n2", "a").await.unwrap().is_some());
            // The cap keeps the most recently modified.
            let many: Vec<_> = (0..5).map(|i| row(&format!("k{i}"), i)).collect();
            let n = s
                .apply_native_sessions("n3", true, &many, &[], 3)
                .await
                .unwrap();
            assert_eq!(n, 3);
            assert!(s.native_session("n3", "k0").await.unwrap().is_none());
            assert!(s.native_session("n3", "k4").await.unwrap().is_some());
            // Filters.
            let q = NativeQuery {
                cwd: "api".into(),
                since: 4,
                ..Default::default()
            };
            let got = s.native_sessions(&q).await.unwrap();
            assert!(got.iter().all(|r| r.modified_at >= 4));
            let q = NativeQuery {
                harness: "codex".into(),
                ..Default::default()
            };
            assert!(s.native_sessions(&q).await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn adoptions_link_their_session_and_mark_follow() {
        for (s, _dir) in stores().await {
            let a = NativeAdoption {
                id: "ad1".into(),
                node_id: "n1".into(),
                key: "k".into(),
                action: "follow".into(),
                actor: "owner".into(),
                outcome: "queued".into(),
                ..Default::default()
            };
            s.insert_native_adoption(&a).await.unwrap();
            assert!(
                s.update_native_adoption("ad1", "d1", "dispatched")
                    .await
                    .unwrap()
            );
            let got = s.native_adoption_by_dispatch("d1").await.unwrap().unwrap();
            assert_eq!((got.outcome.as_str(), got.at > 0), ("dispatched", true));
            assert!(!s.native_follow_session("s1").await.unwrap());
            assert!(s.link_native_adoption("d1", "s1").await.unwrap());
            assert!(!s.link_native_adoption("d1", "s2").await.unwrap(), "once");
            assert!(s.native_follow_session("s1").await.unwrap());
            s.insert_native_adoption(&NativeAdoption {
                id: "ad2".into(),
                node_id: "n1".into(),
                key: "k".into(),
                action: "teleport".into(),
                teleport_id: "t1".into(),
                ..Default::default()
            })
            .await
            .unwrap();
            assert_eq!(
                s.native_adoption_by_teleport("t1")
                    .await
                    .unwrap()
                    .unwrap()
                    .id,
                "ad2"
            );
            // An empty dispatch keeps the one recorded.
            s.update_native_adoption("ad1", "", "ended").await.unwrap();
            assert_eq!(
                s.native_adoption("ad1").await.unwrap().unwrap().dispatch_id,
                "d1"
            );
            assert_eq!(s.native_adoptions("n1", 10).await.unwrap().len(), 2);
        }
    }
}
