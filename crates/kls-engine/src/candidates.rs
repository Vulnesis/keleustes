//! Candidate pull requests after a person chooses (the remediation
//! workflow, `issue_candidates`): when one candidate merges, the others for
//! the same issue are closed with a comment saying why, their branches
//! kept, and the issue says which one won. A candidate closed without
//! merging just leaves the set.
//!
//! This listens to the forge mirror's pull events, not to workflow
//! triggers: triggers ignore events on the factory's own branches.

use anyhow::Result;
use kls_core::Core;
use kls_core::github::kinds;
use serde_json::Value;

const CALLER: &str = "factory:candidates";

/// What to do when `pull` closed: the siblings to close, if it merged.
pub fn plan(all: &[kls_store::candidates::IssueCandidate], pull: i64, merged: bool) -> Vec<i64> {
    if !merged {
        return Vec::new();
    }
    all.iter()
        .filter(|c| c.pull != pull && c.state == "open")
        .map(|c| c.pull)
        .collect()
}

/// Handles `github.pull.merged` and `github.pull.closed`.
pub async fn on_event(core: &Core, kind: &str, data: &Value) -> Result<()> {
    let merged = match kind {
        kinds::PULL_MERGED => true,
        kinds::PULL_CLOSED => false,
        _ => return Ok(()),
    };
    let repo = data.get("repo").and_then(Value::as_str).unwrap_or("");
    let Some(number) = data.get("number").and_then(Value::as_i64) else {
        return Ok(());
    };
    let store = core.store();
    let Some(me) = store.issue_candidate(repo, number).await? else {
        return Ok(());
    };
    if me.state != "open" {
        return Ok(());
    }
    store
        .set_issue_candidate_state(repo, number, if merged { "merged" } else { "closed" })
        .await?;
    let all = store.issue_candidates(repo, me.issue).await?;
    let close = plan(&all, number, merged);
    if close.is_empty() {
        return Ok(());
    }
    let c = kls_forge::service(core).client_for(repo).await?;
    close_siblings(core, &c, &me, number, &close).await
}

/// Closes the candidates in `close` now that `number` merged, with a
/// comment on each and one on the issue. Every write goes through the
/// client: the kill switch, the write cap and the forge audit apply.
pub async fn close_siblings(
    core: &Core,
    c: &kls_forge::Client,
    me: &kls_store::candidates::IssueCandidate,
    number: i64,
    close: &[i64],
) -> Result<()> {
    let store = core.store();
    let repo = me.repo.as_str();
    let api = c.api();
    let mut closed = Vec::new();
    for &n in close {
        let why = format!(
            "Closed by Keleustes: #{number} was merged for #{} instead. This branch is kept.",
            me.issue
        );
        if let Err(e) = api.comment(c, repo, n, &why, CALLER).await {
            tracing::warn!(repo, pull = n, "candidate comment: {e:#}");
        }
        match api.close_pull(c, repo, n, CALLER).await {
            Ok(()) => {
                store.set_issue_candidate_state(repo, n, "closed").await?;
                closed.push(format!("#{n}"));
            }
            Err(e) => tracing::warn!(repo, pull = n, "closing candidate: {e:#}"),
        }
    }
    if !closed.is_empty() {
        let note = format!(
            "#{number} was merged. Closed the other candidates ({}); their branches are kept.",
            closed.join(", ")
        );
        if let Err(e) = api.comment(c, repo, me.issue, &note, CALLER).await {
            tracing::warn!(repo, issue = me.issue, "candidate summary: {e:#}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kls_store::candidates::IssueCandidate;

    fn c(pull: i64, state: &str) -> IssueCandidate {
        IssueCandidate {
            repo: "acme/app".into(),
            issue: 7,
            pull,
            state: state.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_merge_closes_the_open_siblings_only() {
        let all = [
            c(11, "merged"),
            c(12, "open"),
            c(13, "closed"),
            c(14, "open"),
        ];
        assert_eq!(plan(&all, 11, true), vec![12, 14]);
        assert!(plan(&all, 12, false).is_empty());
    }
}
