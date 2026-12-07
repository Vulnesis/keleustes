//! Checkpoint forge links (migration 0283): the issue or pull request that
//! carries a session's pending question.

use crate::{Store, now_ms};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sqlx::Row;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskLink {
    pub session_id: String,
    pub ask_id: String,
    /// `owner/repo`, lower case.
    pub repo: String,
    pub number: i64,
    pub url: String,
    /// Who linked it: `host` (the session reported it), `cli`, `mcp`,
    /// `owner`, or `keleustes` (it opened the issue; `keleustes_closed` after).
    pub source: String,
    pub created_at: i64,
    /// When a comment there answered the question; 0 while open.
    pub answered_at: i64,
}

const COLS: &str = "session_id, ask_id, repo, number, url, source, created_at, answered_at";

fn row(r: &sqlx::any::AnyRow) -> Result<AskLink> {
    Ok(AskLink {
        session_id: r.try_get("session_id")?,
        ask_id: r.try_get("ask_id")?,
        repo: r.try_get("repo")?,
        number: r.try_get("number")?,
        url: r.try_get("url")?,
        source: r.try_get("source")?,
        created_at: r.try_get("created_at")?,
        answered_at: r.try_get("answered_at")?,
    })
}

impl Store {
    /// Records (or replaces) the link for `(session_id, ask_id)`.
    pub async fn put_ask_link(&self, l: &AskLink) -> Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query(self.sql("DELETE FROM ask_links WHERE session_id = ? AND ask_id = ?"))
            .bind(&l.session_id)
            .bind(&l.ask_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(self.sql(&format!(
            "INSERT INTO ask_links ({COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?)"
        )))
        .bind(&l.session_id)
        .bind(&l.ask_id)
        .bind(&l.repo)
        .bind(l.number)
        .bind(&l.url)
        .bind(&l.source)
        .bind(if l.created_at == 0 {
            now_ms()
        } else {
            l.created_at
        })
        .bind(l.answered_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn ask_link(&self, session_id: &str, ask_id: &str) -> Result<Option<AskLink>> {
        let r = sqlx::query(self.sql(&format!(
            "SELECT {COLS} FROM ask_links WHERE session_id = ? AND ask_id = ?"
        )))
        .bind(session_id)
        .bind(ask_id)
        .fetch_optional(&self.pool)
        .await?;
        r.as_ref().map(row).transpose()
    }

    /// Links made by `source`.
    pub async fn ask_links_from(&self, source: &str) -> Result<Vec<AskLink>> {
        let rows = sqlx::query(self.sql(&format!(
            "SELECT {COLS} FROM ask_links WHERE source = ? ORDER BY created_at"
        )))
        .bind(source)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row).collect()
    }

    /// Unanswered links to `repo#number`.
    pub async fn open_ask_links(&self, repo: &str, number: i64) -> Result<Vec<AskLink>> {
        let rows = sqlx::query(self.sql(&format!(
            "SELECT {COLS} FROM ask_links WHERE repo = ? AND number = ? AND answered_at = 0 \
             ORDER BY created_at"
        )))
        .bind(repo)
        .bind(number)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row).collect()
    }

    pub async fn mark_ask_answered(&self, session_id: &str, ask_id: &str) -> Result<bool> {
        let n = sqlx::query(self.sql(
            "UPDATE ask_links SET answered_at = ? WHERE session_id = ? AND ask_id = ? \
             AND answered_at = 0",
        ))
        .bind(now_ms())
        .bind(session_id)
        .bind(ask_id)
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(n > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn links_round_trip_and_close_once_answered() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open_sqlite(&dir.path().join("t.db")).await.unwrap();
        let l = AskLink {
            session_id: "s1".into(),
            ask_id: "a1".into(),
            repo: "acme/api".into(),
            number: 7,
            url: "https://github.com/acme/api/issues/7".into(),
            source: "cli".into(),
            ..Default::default()
        };
        s.put_ask_link(&l).await.unwrap();
        let got = s.ask_link("s1", "a1").await.unwrap().unwrap();
        assert!(got.created_at > 0);
        assert_eq!(s.open_ask_links("acme/api", 7).await.unwrap().len(), 1);
        assert!(s.mark_ask_answered("s1", "a1").await.unwrap());
        assert!(!s.mark_ask_answered("s1", "a1").await.unwrap());
        assert!(s.open_ask_links("acme/api", 7).await.unwrap().is_empty());
    }
}
