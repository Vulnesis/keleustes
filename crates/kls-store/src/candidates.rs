//! Candidate pull requests for one issue (migration 0276): the remediation
//! workflow's several attempts at a hard problem, of which a person merges
//! one.

use crate::{Store, now_ms};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sqlx::Row;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueCandidate {
    pub repo: String,
    pub issue: i64,
    pub pull: i64,
    /// The strategy the crew was given.
    pub strategy: String,
    pub run_id: String,
    pub url: String,
    /// `open`, `merged` or `closed`.
    pub state: String,
    pub created_at: i64,
    pub updated_at: i64,
}

const COLS: &str = "repo, issue, pull, strategy, run_id, url, state, created_at, updated_at";

fn row(r: &sqlx::any::AnyRow) -> Result<IssueCandidate> {
    Ok(IssueCandidate {
        repo: r.try_get("repo")?,
        issue: r.try_get("issue")?,
        pull: r.try_get("pull")?,
        strategy: r.try_get("strategy")?,
        run_id: r.try_get("run_id")?,
        url: r.try_get("url")?,
        state: r.try_get("state")?,
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
    })
}

impl Store {
    /// Records a candidate (or refreshes its issue, strategy and link). A
    /// candidate that already merged or closed keeps its state.
    pub async fn put_issue_candidate(&self, c: &IssueCandidate) -> Result<()> {
        let now = now_ms();
        let mut tx = self.begin_write().await?;
        let existing = sqlx::query(
            self.sql("SELECT state, created_at FROM issue_candidates WHERE repo = ? AND pull = ?"),
        )
        .bind(&c.repo)
        .bind(c.pull)
        .fetch_optional(&mut *tx)
        .await?;
        let (state, created) = match &existing {
            Some(r) => (
                r.try_get::<String, _>("state")?,
                r.try_get::<i64, _>("created_at")?,
            ),
            None => (
                if c.state.is_empty() {
                    "open".into()
                } else {
                    c.state.clone()
                },
                now,
            ),
        };
        sqlx::query(self.sql("DELETE FROM issue_candidates WHERE repo = ? AND pull = ?"))
            .bind(&c.repo)
            .bind(c.pull)
            .execute(&mut *tx)
            .await?;
        sqlx::query(self.sql(&format!(
            "INSERT INTO issue_candidates ({COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
        )))
        .bind(&c.repo)
        .bind(c.issue)
        .bind(c.pull)
        .bind(&c.strategy)
        .bind(&c.run_id)
        .bind(&c.url)
        .bind(&state)
        .bind(created)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The candidate a pull request is, if any.
    pub async fn issue_candidate(&self, repo: &str, pull: i64) -> Result<Option<IssueCandidate>> {
        let r = sqlx::query(self.sql(&format!(
            "SELECT {COLS} FROM issue_candidates WHERE repo = ? AND pull = ?"
        )))
        .bind(repo)
        .bind(pull)
        .fetch_optional(&self.pool)
        .await?;
        r.as_ref().map(row).transpose()
    }

    /// Every candidate for an issue, oldest first.
    pub async fn issue_candidates(&self, repo: &str, issue: i64) -> Result<Vec<IssueCandidate>> {
        let rows = sqlx::query(self.sql(&format!(
            "SELECT {COLS} FROM issue_candidates WHERE repo = ? AND issue = ? ORDER BY created_at, pull"
        )))
        .bind(repo)
        .bind(issue)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row).collect()
    }

    /// Moves a candidate to `state` (`merged` or `closed`).
    pub async fn set_issue_candidate_state(
        &self,
        repo: &str,
        pull: i64,
        state: &str,
    ) -> Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query(self.sql(
            "UPDATE issue_candidates SET state = ?, updated_at = ? WHERE repo = ? AND pull = ?",
        ))
        .bind(state)
        .bind(now_ms())
        .bind(repo)
        .bind(pull)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn candidates_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open_sqlite(&d.path().join("k.db")).await.unwrap();
        for (pull, strategy) in [(11, "upgrade"), (12, "replace")] {
            s.put_issue_candidate(&IssueCandidate {
                repo: "acme/app".into(),
                issue: 7,
                pull,
                strategy: strategy.into(),
                run_id: "r1".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        }
        let all = s.issue_candidates("acme/app", 7).await.unwrap();
        assert_eq!(all.iter().map(|c| c.pull).collect::<Vec<_>>(), vec![11, 12]);
        assert!(all.iter().all(|c| c.state == "open"));
        s.set_issue_candidate_state("acme/app", 11, "merged")
            .await
            .unwrap();
        // Recording it again keeps the state.
        s.put_issue_candidate(&IssueCandidate {
            repo: "acme/app".into(),
            issue: 7,
            pull: 11,
            strategy: "upgrade".into(),
            ..Default::default()
        })
        .await
        .unwrap();
        let c = s.issue_candidate("acme/app", 11).await.unwrap().unwrap();
        assert_eq!(c.state, "merged");
        assert!(s.issue_candidate("acme/app", 99).await.unwrap().is_none());
    }
}
