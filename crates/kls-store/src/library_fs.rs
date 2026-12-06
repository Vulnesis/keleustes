//! The library on disk (migrations 0281, 0282): which file holds which library
//! item, agent or crew, and the content hash last synced between them.

use crate::{Store, now_ms};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sqlx::Row;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryFsEntry {
    /// Relative to the library directory, with `/` separators.
    pub path: String,
    /// A library kind, or `agent` / `crew`.
    pub kind: String,
    pub item_id: String,
    pub sha256: String,
    /// A file hash the validators refused; not retried until it changes.
    pub refused_sha256: String,
    /// Why it was refused.
    pub refused_reason: String,
    pub synced_at: i64,
}

const COLS: &str = "path, kind, item_id, sha256, refused_sha256, refused_reason, synced_at";

fn row(r: &sqlx::any::AnyRow) -> Result<LibraryFsEntry> {
    Ok(LibraryFsEntry {
        path: r.try_get("path")?,
        kind: r.try_get("kind")?,
        item_id: r.try_get("item_id")?,
        sha256: r.try_get("sha256")?,
        refused_sha256: r.try_get("refused_sha256")?,
        refused_reason: r.try_get("refused_reason")?,
        synced_at: r.try_get("synced_at")?,
    })
}

impl Store {
    pub async fn library_fs_entries(&self) -> Result<Vec<LibraryFsEntry>> {
        let rows = sqlx::query(self.sql(&format!("SELECT {COLS} FROM library_fs ORDER BY path")))
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(row).collect()
    }

    /// The file that holds an item, if any.
    pub async fn library_fs_of(&self, kind: &str, item_id: &str) -> Result<Option<LibraryFsEntry>> {
        let r = sqlx::query(self.sql(&format!(
            "SELECT {COLS} FROM library_fs WHERE kind = ? AND item_id = ?"
        )))
        .bind(kind)
        .bind(item_id)
        .fetch_optional(&self.pool)
        .await?;
        r.as_ref().map(row).transpose()
    }

    /// Records (or replaces) the entry for `e.path`.
    pub async fn put_library_fs(&self, e: &LibraryFsEntry) -> Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query(self.sql("DELETE FROM library_fs WHERE path = ?"))
            .bind(&e.path)
            .execute(&mut *tx)
            .await?;
        sqlx::query(self.sql(&format!(
            "INSERT INTO library_fs ({COLS}) VALUES (?, ?, ?, ?, ?, ?, ?)"
        )))
        .bind(&e.path)
        .bind(&e.kind)
        .bind(&e.item_id)
        .bind(&e.sha256)
        .bind(&e.refused_sha256)
        .bind(&e.refused_reason)
        .bind(if e.synced_at == 0 {
            now_ms()
        } else {
            e.synced_at
        })
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn delete_library_fs(&self, path: &str) -> Result<bool> {
        let n = sqlx::query(self.sql("DELETE FROM library_fs WHERE path = ?"))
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
    async fn entries_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open_sqlite(&dir.path().join("t.db")).await.unwrap();
        let e = LibraryFsEntry {
            path: "agents/ana.md".into(),
            kind: "agent".into(),
            item_id: "a1".into(),
            sha256: "x".into(),
            ..Default::default()
        };
        s.put_library_fs(&e).await.unwrap();
        s.put_library_fs(&LibraryFsEntry {
            sha256: "y".into(),
            ..e.clone()
        })
        .await
        .unwrap();
        let all = s.library_fs_entries().await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].sha256, "y");
        assert!(all[0].synced_at > 0);
        assert_eq!(
            s.library_fs_of("agent", "a1").await.unwrap().unwrap().path,
            "agents/ana.md"
        );
        assert!(s.delete_library_fs("agents/ana.md").await.unwrap());
        assert!(s.library_fs_entries().await.unwrap().is_empty());
    }
}
