//! Chat threads that carry questions, and the replies taken (migration 0286).

use crate::{Store, now_ms};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sqlx::Row;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatThread {
    /// "slack".
    pub connector: String,
    pub channel: String,
    /// The id of the thread's first message.
    pub thread: String,
    pub session_id: String,
    pub ask_id: String,
    /// The issue or pull request shown in the thread, "" until there is one.
    pub url: String,
    pub created_at: i64,
}

const COLS: &str = "connector, channel, thread, session_id, ask_id, url, created_at";

fn row(r: &sqlx::any::AnyRow) -> Result<ChatThread> {
    Ok(ChatThread {
        connector: r.try_get("connector")?,
        channel: r.try_get("channel")?,
        thread: r.try_get("thread")?,
        session_id: r.try_get("session_id")?,
        ask_id: r.try_get("ask_id")?,
        url: r.try_get("url")?,
        created_at: r.try_get("created_at")?,
    })
}

impl Store {
    pub async fn add_chat_thread(&self, t: &ChatThread) -> Result<()> {
        sqlx::query(self.sql(&format!(
            "INSERT INTO chat_threads ({COLS}) VALUES (?, ?, ?, ?, ?, ?, ?)"
        )))
        .bind(&t.connector)
        .bind(&t.channel)
        .bind(&t.thread)
        .bind(&t.session_id)
        .bind(&t.ask_id)
        .bind(&t.url)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn chat_thread(
        &self,
        connector: &str,
        channel: &str,
        thread: &str,
    ) -> Result<Option<ChatThread>> {
        let r = sqlx::query(self.sql(&format!(
            "SELECT {COLS} FROM chat_threads WHERE connector = ? AND channel = ? AND thread = ?"
        )))
        .bind(connector)
        .bind(channel)
        .bind(thread)
        .fetch_optional(&self.pool)
        .await?;
        r.as_ref().map(row).transpose()
    }

    /// The thread that carries a session's question.
    pub async fn chat_thread_of(&self, session: &str, ask: &str) -> Result<Option<ChatThread>> {
        let r = sqlx::query(self.sql(&format!(
            "SELECT {COLS} FROM chat_threads WHERE session_id = ? AND ask_id = ? \
             ORDER BY created_at DESC LIMIT 1"
        )))
        .bind(session)
        .bind(ask)
        .fetch_optional(&self.pool)
        .await?;
        r.as_ref().map(row).transpose()
    }

    pub async fn set_chat_thread_url(&self, t: &ChatThread, url: &str) -> Result<()> {
        sqlx::query(self.sql(
            "UPDATE chat_threads SET url = ? WHERE connector = ? AND channel = ? AND thread = ?",
        ))
        .bind(url)
        .bind(&t.connector)
        .bind(&t.channel)
        .bind(&t.thread)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Claims a message. False when it was taken before.
    pub async fn take_chat_reply(
        &self,
        connector: &str,
        channel: &str,
        message: &str,
    ) -> Result<bool> {
        let n = sqlx::query(self.sql(
            "INSERT INTO chat_replies (connector, channel, message, taken_at) \
             VALUES (?, ?, ?, ?) ON CONFLICT (connector, channel, message) DO NOTHING",
        ))
        .bind(connector)
        .bind(channel)
        .bind(message)
        .bind(now_ms())
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(n > 0)
    }
}
