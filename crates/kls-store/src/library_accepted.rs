//! The text in force of every library file and the one before it
//! (migration 0285). Shared by every install on the database.

use crate::{Store, now_ms};
use anyhow::Result;
use sqlx::Row;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Accepted {
    /// Relative to the library folder, with `/` separators.
    pub path: String,
    pub kind: String,
    pub text: String,
    pub sha256: String,
    /// What it replaced, if anything.
    pub prev_text: Option<String>,
}

/// [`Accepted`] without the texts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceptedMark {
    pub path: String,
    pub kind: String,
    pub sha256: String,
    pub has_prev: bool,
}

fn row(r: &sqlx::any::AnyRow) -> Result<Accepted> {
    Ok(Accepted {
        path: r.try_get("path")?,
        kind: r.try_get("kind")?,
        text: r.try_get("text")?,
        sha256: r.try_get("sha256")?,
        prev_text: r.try_get("prev_text")?,
    })
}

impl Store {
    pub async fn accepted(&self, path: &str) -> Result<Option<Accepted>> {
        let r = sqlx::query(self.sql(
            "SELECT path, kind, text, sha256, prev_text FROM library_accepted WHERE path = ?",
        ))
        .bind(path)
        .fetch_optional(&self.pool)
        .await?;
        r.as_ref().map(row).transpose()
    }

    /// Every accepted file of a kind, in path order.
    pub async fn accepted_of_kind(&self, kind: &str) -> Result<Vec<Accepted>> {
        let rows = sqlx::query(self.sql(
            "SELECT path, kind, text, sha256, prev_text FROM library_accepted \
             WHERE kind = ? ORDER BY path",
        ))
        .bind(kind)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row).collect()
    }

    pub async fn accepted_marks(&self) -> Result<Vec<AcceptedMark>> {
        let rows = sqlx::query(self.sql(
            "SELECT path, kind, sha256, CASE WHEN prev_text IS NULL THEN 0 ELSE 1 END AS has_prev \
             FROM library_accepted ORDER BY path",
        ))
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                Ok(AcceptedMark {
                    path: r.try_get("path")?,
                    kind: r.try_get("kind")?,
                    sha256: r.try_get("sha256")?,
                    has_prev: r.try_get::<i32, _>("has_prev")? != 0,
                })
            })
            .collect()
    }

    /// Puts `text` in force at `path`; what was there becomes the previous
    /// text. False when it already was in force.
    pub async fn accept(&self, kind: &str, path: &str, text: &str, sha256: &str) -> Result<bool> {
        let n = sqlx::query(self.sql(
            "INSERT INTO library_accepted (path, kind, text, sha256, at) VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (path) DO UPDATE SET prev_text = library_accepted.text, \
             kind = excluded.kind, text = excluded.text, sha256 = excluded.sha256, \
             at = excluded.at WHERE library_accepted.sha256 <> excluded.sha256",
        ))
        .bind(path)
        .bind(kind)
        .bind(text)
        .bind(sha256)
        .bind(now_ms())
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(n > 0)
    }

    pub async fn remove_accepted(&self, path: &str) -> Result<bool> {
        let n = sqlx::query(self.sql("DELETE FROM library_accepted WHERE path = ?"))
            .bind(path)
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
    async fn the_text_before_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        previous(Store::open_sqlite(&dir.path().join("t.db")).await.unwrap()).await;
        if let Ok(url) = std::env::var("KLS_TEST_POSTGRES_URL") {
            let s = Store::open(&url).await.unwrap();
            sqlx::query("DELETE FROM library_accepted")
                .execute(&s.pool)
                .await
                .unwrap();
            previous(s).await;
        }
    }

    async fn previous(s: Store) {
        let p = "recommendations/a.yaml";
        assert!(s.accept("recommendation", p, "A", "a").await.unwrap());
        assert!(!s.accept("recommendation", p, "A", "a").await.unwrap());
        assert!(!s.accepted_marks().await.unwrap()[0].has_prev);
        assert!(s.accept("recommendation", p, "C", "c").await.unwrap());
        // Accepting it again does not make it its own previous text.
        assert!(!s.accept("recommendation", p, "C", "c").await.unwrap());
        let a = s.accepted(p).await.unwrap().unwrap();
        assert_eq!((a.text.as_str(), a.prev_text.as_deref()), ("C", Some("A")));
        assert!(s.accepted_marks().await.unwrap()[0].has_prev);
        assert_eq!(s.accepted_of_kind("recommendation").await.unwrap(), [a]);
        assert!(s.remove_accepted(p).await.unwrap());
        assert!(s.accepted(p).await.unwrap().is_none());
    }
}
