//! Named New session settings (migration 0291; kls-core
//! `sessions::presets`).

use crate::{Store, now_ms};
use anyhow::Result;
use sqlx::Row;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionPreset {
    pub id: String,
    pub name: String,
    /// '' for belai, else the harness id.
    pub harness: String,
    /// The node it was made on; None for any.
    pub node_id: Option<String>,
    pub fields_json: String,
    pub created_at: i64,
    pub updated_at: i64,
}

const COLS: &str = "id, name, harness, node_id, fields_json, created_at, updated_at";

fn row(r: &sqlx::any::AnyRow) -> Result<SessionPreset> {
    Ok(SessionPreset {
        id: r.try_get("id")?,
        name: r.try_get("name")?,
        harness: r.try_get("harness")?,
        node_id: r.try_get("node_id")?,
        fields_json: r.try_get("fields_json")?,
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
    })
}

impl Store {
    /// Stores `p` under its name: one of the same name is replaced, keeping
    /// its id and when it was made.
    pub async fn put_session_preset(&self, p: &SessionPreset) -> Result<SessionPreset> {
        let now = now_ms();
        sqlx::query(self.sql(
            "INSERT INTO session_presets (id, name, harness, node_id, fields_json, created_at, \
             updated_at) VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (name) DO UPDATE SET harness = excluded.harness, \
             node_id = excluded.node_id, fields_json = excluded.fields_json, \
             updated_at = excluded.updated_at",
        ))
        .bind(&p.id)
        .bind(&p.name)
        .bind(&p.harness)
        .bind(&p.node_id)
        .bind(&p.fields_json)
        .bind(now)
        .bind(now)
        .execute(&self.pool)
        .await?;
        let q = format!("SELECT {COLS} FROM session_presets WHERE name = ?");
        let r = sqlx::query(self.sql(&q))
            .bind(&p.name)
            .fetch_one(&self.pool)
            .await?;
        row(&r)
    }

    /// Every preset, by name.
    pub async fn session_presets(&self) -> Result<Vec<SessionPreset>> {
        let q = format!("SELECT {COLS} FROM session_presets ORDER BY name LIMIT 500");
        let rows = sqlx::query(self.sql(&q)).fetch_all(&self.pool).await?;
        rows.iter().map(row).collect()
    }

    /// Removes a preset; false when there was none.
    pub async fn delete_session_preset(&self, id: &str) -> Result<bool> {
        let r = sqlx::query(self.sql("DELETE FROM session_presets WHERE id = ?"))
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(r.rows_affected() > 0)
    }
}
