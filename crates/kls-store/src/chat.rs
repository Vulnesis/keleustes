//! Chat threads that carry questions and runs, and the replies taken
//! (migration 0286).

use crate::{Store, now_ms};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sqlx::Row;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatThread {
    /// "slack", "discord", "teams", "google_chat".
    pub connector: String,
    pub channel: String,
    /// What the service calls the thread, or the code we gave it.
    pub thread: String,
    /// What the service calls it when `thread` is our code, or "".
    pub alias: String,
    /// The question it carries ...
    pub session_id: String,
    pub ask_id: String,
    /// ... or the workflow run.
    pub run_id: String,
    /// The issue or pull request replies go to, "" until there is one.
    pub url: String,
    pub created_at: i64,
}

const COLS: &str = "connector, channel, thread, alias, session_id, ask_id, run_id, url, created_at";

fn row(r: &sqlx::any::AnyRow) -> Result<ChatThread> {
    Ok(ChatThread {
        connector: r.try_get("connector")?,
        channel: r.try_get("channel")?,
        thread: r.try_get("thread")?,
        alias: r.try_get("alias")?,
        session_id: r.try_get("session_id")?,
        ask_id: r.try_get("ask_id")?,
        run_id: r.try_get("run_id")?,
        url: r.try_get("url")?,
        created_at: r.try_get("created_at")?,
    })
}

impl Store {
    pub async fn add_chat_thread(&self, t: &ChatThread) -> Result<()> {
        sqlx::query(self.sql(&format!(
            "INSERT INTO chat_threads ({COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
        )))
        .bind(&t.connector)
        .bind(&t.channel)
        .bind(&t.thread)
        .bind(&t.alias)
        .bind(&t.session_id)
        .bind(&t.ask_id)
        .bind(&t.run_id)
        .bind(&t.url)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn chat_thread_where(&self, cond: &str, args: &[&str]) -> Result<Option<ChatThread>> {
        let sql = format!(
            "SELECT {COLS} FROM chat_threads WHERE {cond} ORDER BY created_at DESC LIMIT 1"
        );
        let mut q = sqlx::query(self.sql(&sql));
        for a in args {
            q = q.bind(a.to_string());
        }
        let r = q.fetch_optional(&self.pool).await?;
        r.as_ref().map(row).transpose()
    }

    /// The thread a message is in. Without a channel, the service's thread
    /// ids are unique on their own, and the alias counts too.
    pub async fn chat_thread(
        &self,
        connector: &str,
        channel: Option<&str>,
        thread: &str,
    ) -> Result<Option<ChatThread>> {
        match channel {
            Some(c) => {
                self.chat_thread_where(
                    "connector = ? AND channel = ? AND thread = ?",
                    &[connector, c, thread],
                )
                .await
            }
            None => {
                self.chat_thread_where(
                    "connector = ? AND (thread = ? OR (alias <> '' AND alias = ?))",
                    &[connector, thread, thread],
                )
                .await
            }
        }
    }

    /// The thread that carries a session's question on `connector`.
    pub async fn chat_thread_of_ask(
        &self,
        connector: &str,
        session: &str,
        ask: &str,
    ) -> Result<Option<ChatThread>> {
        self.chat_thread_where(
            "connector = ? AND session_id = ? AND ask_id = ?",
            &[connector, session, ask],
        )
        .await
    }

    /// The thread that carries a run on `connector`.
    pub async fn chat_thread_of_run(
        &self,
        connector: &str,
        run: &str,
    ) -> Result<Option<ChatThread>> {
        self.chat_thread_where("connector = ? AND run_id = ?", &[connector, run])
            .await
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

    /// Claims a message (its id is unique on the service, or made so by the
    /// caller). False when it was taken before.
    pub async fn take_chat_reply(&self, connector: &str, message: &str) -> Result<bool> {
        let n = sqlx::query(self.sql(
            "INSERT INTO chat_replies (connector, message, taken_at) \
             VALUES (?, ?, ?) ON CONFLICT (connector, message) DO NOTHING",
        ))
        .bind(connector)
        .bind(message)
        .bind(now_ms())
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
    async fn threads_are_found_by_what_they_carry() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open_sqlite(&dir.path().join("t.db")).await.unwrap();
        let ask = ChatThread {
            connector: "slack".into(),
            channel: "C1".into(),
            thread: "1.1".into(),
            session_id: "s1".into(),
            ask_id: "a1".into(),
            ..Default::default()
        };
        let run = ChatThread {
            channel: "C2".into(),
            session_id: String::new(),
            ask_id: String::new(),
            run_id: "r1".into(),
            ..ask.clone()
        };
        s.add_chat_thread(&ask).await.unwrap();
        s.add_chat_thread(&run).await.unwrap();
        // Slack's thread ids are unique per channel only.
        let at = s.chat_thread("slack", Some("C2"), "1.1").await.unwrap();
        assert_eq!(at.unwrap().run_id, "r1");
        let of = s.chat_thread_of_ask("slack", "s1", "a1").await.unwrap();
        assert_eq!(of.unwrap().channel, "C1");
        assert!(
            s.chat_thread_of_run("discord", "r1")
                .await
                .unwrap()
                .is_none()
        );
        s.set_chat_thread_url(&run, "https://x/1").await.unwrap();
        let of = s.chat_thread_of_run("slack", "r1").await.unwrap();
        assert_eq!(of.unwrap().url, "https://x/1");
        let coded = ChatThread {
            connector: "google_chat".into(),
            thread: "ABC234".into(),
            alias: "spaces/1/threads/2".into(),
            ..run.clone()
        };
        s.add_chat_thread(&coded).await.unwrap();
        for (t, found) in [("ABC234", true), ("spaces/1/threads/2", true), ("", false)] {
            let at = s.chat_thread("google_chat", None, t).await.unwrap();
            assert_eq!(at.is_some(), found, "{t}");
        }
        assert!(s.take_chat_reply("slack", "C1 2").await.unwrap());
        assert!(!s.take_chat_reply("slack", "C1 2").await.unwrap());
        assert!(s.take_chat_reply("discord", "C1 2").await.unwrap());
    }
}
