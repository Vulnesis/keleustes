//! What Keleustes applies to a session after it starts, before it hands the
//! session to the person (migration 0290; kls-core `sessions::handoff`).

use crate::{Store, now_ms};
use anyhow::Result;
use sqlx::Row;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Handoff {
    pub dispatch_id: String,
    /// '' until the session exists.
    pub session_id: String,
    /// JSON array of steps.
    pub steps: String,
    /// "starting", "applying", "ready".
    pub state: String,
    /// How many steps have been dealt with.
    pub done: i64,
    /// The inbox item of the step in flight; '' when none.
    pub waiting: String,
    /// JSON array of what became of each step.
    pub notes: String,
    pub created_at: i64,
    pub updated_at: i64,
}

const COLS: &str =
    "dispatch_id, session_id, steps, state, done, waiting, notes, created_at, updated_at";

fn row(r: &sqlx::any::AnyRow) -> Result<Handoff> {
    Ok(Handoff {
        dispatch_id: r.try_get("dispatch_id")?,
        session_id: r.try_get("session_id")?,
        steps: r.try_get("steps")?,
        state: r.try_get("state")?,
        done: r.try_get("done")?,
        waiting: r.try_get("waiting")?,
        notes: r.try_get("notes")?,
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
    })
}

impl Store {
    /// Stores `h` as it is now; `updated_at` is set here.
    pub async fn put_handoff(&self, h: &Handoff) -> Result<()> {
        let now = now_ms();
        sqlx::query(self.sql(
            "INSERT INTO session_handoffs (dispatch_id, session_id, steps, state, done, waiting, \
             notes, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (dispatch_id) DO UPDATE SET session_id = excluded.session_id, \
             steps = excluded.steps, state = excluded.state, done = excluded.done, \
             waiting = excluded.waiting, notes = excluded.notes, updated_at = excluded.updated_at",
        ))
        .bind(&h.dispatch_id)
        .bind(&h.session_id)
        .bind(&h.steps)
        .bind(&h.state)
        .bind(h.done)
        .bind(&h.waiting)
        .bind(&h.notes)
        .bind(if h.created_at == 0 { now } else { h.created_at })
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn handoff(&self, dispatch_id: &str) -> Result<Option<Handoff>> {
        let q = format!("SELECT {COLS} FROM session_handoffs WHERE dispatch_id = ?");
        let r = sqlx::query(self.sql(&q))
            .bind(dispatch_id)
            .fetch_optional(&self.pool)
            .await?;
        r.as_ref().map(row).transpose()
    }

    /// The newest hand-off of a session, if it had one.
    pub async fn handoff_of_session(&self, session_id: &str) -> Result<Option<Handoff>> {
        let q = format!(
            "SELECT {COLS} FROM session_handoffs WHERE session_id = ? \
             ORDER BY created_at DESC LIMIT 1"
        );
        let r = sqlx::query(self.sql(&q))
            .bind(session_id)
            .fetch_optional(&self.pool)
            .await?;
        r.as_ref().map(row).transpose()
    }

    /// Hand-offs not yet ready, oldest first.
    pub async fn open_handoffs(&self) -> Result<Vec<Handoff>> {
        let q = format!(
            "SELECT {COLS} FROM session_handoffs WHERE state <> 'ready' ORDER BY created_at LIMIT 200"
        );
        let rows = sqlx::query(self.sql(&q)).fetch_all(&self.pool).await?;
        rows.iter().map(row).collect()
    }
}
