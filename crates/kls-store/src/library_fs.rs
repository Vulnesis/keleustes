//! The library on disk (migrations 0281, 0282, 0284): which file holds which
//! library item, agent or crew, and the content hash last synced between them.
//! Each library folder has its own index, so processes that share a database
//! do not read each other's missing files as deletions.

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
    /// The index of one library folder. An empty `folder` holds the rows
    /// from before migration 0284, until a folder claims them.
    pub async fn library_fs_entries(&self, folder: &str) -> Result<Vec<LibraryFsEntry>> {
        let rows = sqlx::query(self.sql(&format!(
            "SELECT {COLS} FROM library_fs WHERE folder = ? ORDER BY path"
        )))
        .bind(folder)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row).collect()
    }

    /// Gives `folder` the rows from before migration 0284; how many. The
    /// folder must have no rows of its own.
    pub async fn claim_library_fs(&self, folder: &str) -> Result<u64> {
        Ok(
            sqlx::query(self.sql("UPDATE library_fs SET folder = ? WHERE folder = ''"))
                .bind(folder)
                .execute(&self.pool)
                .await?
                .rows_affected(),
        )
    }

    /// Records (or replaces) the folder's entry for `e.path`.
    pub async fn put_library_fs(&self, folder: &str, e: &LibraryFsEntry) -> Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query(self.sql("DELETE FROM library_fs WHERE folder = ? AND path = ?"))
            .bind(folder)
            .bind(&e.path)
            .execute(&mut *tx)
            .await?;
        sqlx::query(self.sql(&format!(
            "INSERT INTO library_fs (folder, {COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?)"
        )))
        .bind(folder)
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

    pub async fn delete_library_fs(&self, folder: &str, path: &str) -> Result<bool> {
        let n = sqlx::query(self.sql("DELETE FROM library_fs WHERE folder = ? AND path = ?"))
            .bind(folder)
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
        round_trip(Store::open_sqlite(&dir.path().join("t.db")).await.unwrap()).await;
        if let Ok(url) = std::env::var("KLS_TEST_POSTGRES_URL") {
            let s = Store::open(&url).await.unwrap();
            sqlx::query("DELETE FROM library_fs")
                .execute(&s.pool)
                .await
                .unwrap();
            round_trip(s).await;
        }
    }

    async fn round_trip(s: Store) {
        let e = LibraryFsEntry {
            path: "agents/ana.md".into(),
            kind: "agent".into(),
            item_id: "a1".into(),
            sha256: "x".into(),
            ..Default::default()
        };
        s.put_library_fs("one", &e).await.unwrap();
        let y = LibraryFsEntry {
            sha256: "y".into(),
            ..e.clone()
        };
        s.put_library_fs("one", &y).await.unwrap();
        // The same path in another folder is another row.
        s.put_library_fs("two", &e).await.unwrap();
        let all = s.library_fs_entries("one").await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].sha256, "y");
        assert!(all[0].synced_at > 0);
        assert!(s.delete_library_fs("one", "agents/ana.md").await.unwrap());
        assert!(s.library_fs_entries("one").await.unwrap().is_empty());
        assert_eq!(s.library_fs_entries("two").await.unwrap()[0].sha256, "x");

        // Rows from before folders go to the first that claims them.
        s.put_library_fs("", &y).await.unwrap();
        assert_eq!(s.claim_library_fs("one").await.unwrap(), 1);
        assert_eq!(s.claim_library_fs("three").await.unwrap(), 0);
        assert_eq!(s.library_fs_entries("one").await.unwrap()[0].sha256, "y");
        assert!(s.library_fs_entries("").await.unwrap().is_empty());
    }
}
