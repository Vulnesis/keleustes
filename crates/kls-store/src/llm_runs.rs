//! What each local provider's server was started with, and the last launch
//! profile that got it ready (migration 0286).

use crate::Store;
use anyhow::Result;
use sqlx::Row;

/// [`ProviderRun::trial`]: nothing is being tried.
pub const SETTLED: i64 = 0;
/// The profile changed and is still to be sent.
pub const WANTED: i64 = 1;
/// Sent, and not ready yet.
pub const TRYING: i64 = 2;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderRun {
    pub provider_id: String,
    /// The profile last sent to the broker, as JSON; empty: none.
    pub sent_json: String,
    pub sent_at: i64,
    /// The host action that sent it.
    pub action_id: String,
    /// The last profile that got the server ready.
    pub ready_json: String,
    pub trial: i64,
    /// The last profile that did not, and why.
    pub failed_json: String,
    pub failed_why: String,
    pub failed_at: i64,
}

const COLS: &str = "provider_id, sent_json, sent_at, action_id, ready_json, trial, \
                    failed_json, failed_why, failed_at";

fn row(r: &sqlx::any::AnyRow) -> Result<ProviderRun> {
    Ok(ProviderRun {
        provider_id: r.try_get("provider_id")?,
        sent_json: r.try_get("sent_json")?,
        sent_at: r.try_get("sent_at")?,
        action_id: r.try_get("action_id")?,
        ready_json: r.try_get("ready_json")?,
        trial: r.try_get("trial")?,
        failed_json: r.try_get("failed_json")?,
        failed_why: r.try_get("failed_why")?,
        failed_at: r.try_get("failed_at")?,
    })
}

impl Store {
    /// A provider's run; an empty one when its server was never started.
    pub async fn provider_run(&self, id: &str) -> Result<ProviderRun> {
        let q = format!("SELECT {COLS} FROM llm_provider_runs WHERE provider_id = ?");
        let r = sqlx::query(self.sql(&q))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(match r {
            Some(r) => row(&r)?,
            None => ProviderRun {
                provider_id: id.into(),
                ..Default::default()
            },
        })
    }

    pub async fn provider_runs(&self) -> Result<Vec<ProviderRun>> {
        let q = format!("SELECT {COLS} FROM llm_provider_runs ORDER BY provider_id");
        let rows = sqlx::query(self.sql(&q)).fetch_all(&self.pool).await?;
        rows.iter().map(row).collect()
    }

    pub async fn put_provider_run(&self, r: &ProviderRun) -> Result<()> {
        let q = format!(
            "INSERT INTO llm_provider_runs ({COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (provider_id) DO UPDATE SET sent_json = excluded.sent_json, \
             sent_at = excluded.sent_at, action_id = excluded.action_id, \
             ready_json = excluded.ready_json, trial = excluded.trial, \
             failed_json = excluded.failed_json, failed_why = excluded.failed_why, \
             failed_at = excluded.failed_at"
        );
        sqlx::query(self.sql(&q))
            .bind(&r.provider_id)
            .bind(&r.sent_json)
            .bind(r.sent_at)
            .bind(&r.action_id)
            .bind(&r.ready_json)
            .bind(r.trial)
            .bind(&r.failed_json)
            .bind(&r.failed_why)
            .bind(r.failed_at)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Notes that a provider's profile changed and is still to be sent.
    pub async fn want_provider_run(&self, id: &str) -> Result<()> {
        sqlx::query(self.sql(
            "INSERT INTO llm_provider_runs (provider_id, trial) VALUES (?, ?) \
             ON CONFLICT (provider_id) DO UPDATE SET trial = excluded.trial",
        ))
        .bind(id)
        .bind(WANTED)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Records how what was sent turned out, unless something was sent or
    /// changed since `was` was read. Returns whether it did.
    pub async fn settle_provider_run(&self, was: &ProviderRun, now: &ProviderRun) -> Result<bool> {
        let n = sqlx::query(self.sql(
            "UPDATE llm_provider_runs SET ready_json = ?, trial = ?, failed_json = ?, \
             failed_why = ?, failed_at = ? \
             WHERE provider_id = ? AND trial = ? AND sent_at = ? AND action_id = ?",
        ))
        .bind(&now.ready_json)
        .bind(now.trial)
        .bind(&now.failed_json)
        .bind(&now.failed_why)
        .bind(now.failed_at)
        .bind(&was.provider_id)
        .bind(was.trial)
        .bind(was.sent_at)
        .bind(&was.action_id)
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(n == 1)
    }

    pub async fn delete_provider_run(&self, id: &str) -> Result<()> {
        sqlx::query(self.sql("DELETE FROM llm_provider_runs WHERE provider_id = ?"))
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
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
            sqlx::query("DELETE FROM llm_provider_runs")
                .execute(&s.pool)
                .await
                .unwrap();
            out.push((s, None));
        }
        out
    }

    #[tokio::test]
    async fn a_verdict_on_an_older_start_is_dropped() {
        for (s, _d) in stores().await {
            assert_eq!(s.provider_run("a").await.unwrap().trial, SETTLED);
            let was = ProviderRun {
                provider_id: "a".into(),
                sent_json: "{1}".into(),
                sent_at: 5,
                action_id: "x".into(),
                trial: TRYING,
                ..Default::default()
            };
            s.put_provider_run(&was).await.unwrap();
            let now = ProviderRun {
                ready_json: "{1}".into(),
                trial: SETTLED,
                ..was.clone()
            };
            // The profile changed while the verdict was made.
            s.want_provider_run("a").await.unwrap();
            assert!(!s.settle_provider_run(&was, &now).await.unwrap());
            let held = s.provider_run("a").await.unwrap();
            assert_eq!((held.trial, held.ready_json.as_str()), (WANTED, ""));

            s.put_provider_run(&was).await.unwrap();
            assert!(s.settle_provider_run(&was, &now).await.unwrap());
            assert_eq!(s.provider_runs().await.unwrap(), vec![now]);
            s.delete_provider_run("a").await.unwrap();
            assert!(s.provider_runs().await.unwrap().is_empty());
        }
    }
}
