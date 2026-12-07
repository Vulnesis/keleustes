//! Which events a webhook asks for (setting `ingress.events`): all the
//! poller has something to read for, or those the live workflow triggers
//! need and the ones named beside them. Names are GitHub's on every forge.

use super::hook::events;
use crate::forge::Dialect;
use anyhow::{Result, bail};
use kls_core::Core;
use kls_core::github::{kinds as k, settings};
use serde_json::Value;
use std::collections::BTreeSet;

/// Read for whatever the triggers are: answers given on an issue, and
/// candidate pull requests that merge.
const OWN: [&str; 3] = ["pull_request", "issues", "issue_comment"];

/// The poller's event kinds and the deliveries that announce them.
const KINDS: &[(&str, &[&str])] = &[
    (k::PULL_OPENED, &["pull_request"]),
    (
        k::PULL_UPDATED,
        &["pull_request", "check_suite", "workflow_run"],
    ),
    (k::PULL_CLOSED, &["pull_request"]),
    (k::PULL_MERGED, &["pull_request"]),
    (k::ISSUE_OPENED, &["issues"]),
    (k::ISSUE_UPDATED, &["issues"]),
    (k::ISSUE_CLOSED, &["issues"]),
    (k::ISSUE_COMMENT, &["issue_comment"]),
    (k::DELIVERY_CAPTURED, &["pull_request", "issues"]),
    (k::PUSH, &["push"]),
    (k::WORKFLOW_RUN, &["workflow_run", "check_suite"]),
    (k::DEPLOY_REVIEW_REQUESTED, &["workflow_run"]),
    (k::DEPLOY_REVIEW_APPROVED, &["workflow_run"]),
    (k::DEPLOY_REVIEW_REJECTED, &["workflow_run"]),
    (k::DEPLOYMENT_STATUS, &["deployment_status"]),
    (k::RELEASE, &["release"]),
    (
        k::ALERT,
        &[
            "dependabot_alert",
            "code_scanning_alert",
            "secret_scanning_alert",
        ],
    ),
    (k::CONFLICT_DETECTED, &["push", "pull_request"]),
    (k::REVIEW_SUBMITTED, &["pull_request_review"]),
    (k::PACKAGE_PUBLISHED, &["registry_package"]),
];

/// GitHub's names for what a forge's event `e` announces.
fn means(e: &str) -> &[&str] {
    match e {
        "push_events" => &["push"],
        "merge_requests_events" => &["pull_request", "pull_request_review"],
        "issues_events" => &["issues"],
        "note_events" => &["issue_comment", "pull_request_review"],
        "pipeline_events" => &["workflow_run", "check_suite"],
        "releases_events" => &["release"],
        "deployment_events" => &["deployment_status"],
        "pull_request_sync" => &["pull_request"],
        "pull_request_comment" => &["issue_comment", "pull_request_review"],
        "package" => &["registry_package"],
        _ => &[],
    }
}

/// What one live trigger needs.
fn needs(kind: &str, config: &Value) -> Vec<&'static str> {
    let all = || events(Dialect::GitHub).to_vec();
    let event = config["event"].as_str().unwrap_or("").trim();
    match kind {
        "label" => OWN.to_vec(),
        "webhook" if event == "*" => all(),
        "webhook" => match event.split('.').next().unwrap_or("") {
            "check_suite" | "check_run" | "workflow_run" => vec!["check_suite", "workflow_run"],
            base => all().into_iter().filter(|e| *e == base).collect(),
        },
        "event" => {
            let hit = |kind: &str| match event.strip_suffix('*') {
                Some(prefix) => kind.starts_with(prefix),
                None => kind == event,
            };
            KINDS
                .iter()
                .filter(|(kind, _)| hit(kind))
                .flat_map(|(_, names)| names.iter().copied())
                .collect()
        }
        _ => vec![],
    }
}

/// The events a hook on a forge of dialect `d` asks for now.
pub async fn chosen(core: &Core, d: Dialect) -> Result<Vec<String>> {
    let set = core.store().setting(settings::INGRESS_EVENTS).await?;
    let set = set.unwrap_or_default();
    let words: Vec<&str> = set
        .split(',')
        .map(str::trim)
        .filter(|w| !w.is_empty())
        .collect();
    let known = events(Dialect::GitHub);
    if let Some(bad) = words
        .iter()
        .find(|w| !matches!(**w, "all" | "triggers") && !known.contains(w))
    {
        bail!(
            "{}: {bad:?} is not all, triggers or one of {}",
            settings::INGRESS_EVENTS,
            known.join(", ")
        );
    }
    let mut want: BTreeSet<&str> = words.iter().copied().collect();
    if words.is_empty() || want.contains("all") {
        return Ok(events(d).iter().map(|e| e.to_string()).collect());
    }
    want.extend(OWN);
    if want.contains("triggers") {
        for s in core.store().live_schedules().await? {
            let config = serde_json::from_str(&s.config_json).unwrap_or_default();
            want.extend(needs(&s.kind, &config));
        }
    }
    Ok(events(d)
        .iter()
        .filter(|e| want.contains(**e) || means(e).iter().any(|m| want.contains(m)))
        .map(|e| e.to_string())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_trigger_asks_for_what_announces_it() {
        let n = |kind: &str, event: &str| needs(kind, &json!({ "event": event }));
        assert_eq!(n("webhook", "push"), ["push"]);
        assert_eq!(
            n("webhook", "check_run.completed"),
            ["check_suite", "workflow_run"]
        );
        assert_eq!(n("webhook", "*").len(), events(Dialect::GitHub).len());
        assert_eq!(n("event", "github.release"), ["release"]);
        assert_eq!(n("event", "github.alert*").len(), 3);
        assert!(n("event", "*").contains(&"registry_package"));
        for (kind, event) in [
            ("event", "session.ended"),
            ("cron", ""),
            ("webhook", "github-risk"),
        ] {
            assert!(n(kind, event).is_empty(), "{kind} {event}");
        }
    }

    /// Every name used here is one a hook can ask for, on every forge.
    #[test]
    fn names_are_known() {
        let known = events(Dialect::GitHub);
        for n in KINDS.iter().flat_map(|(_, n)| n.iter()).chain(&OWN) {
            assert!(known.contains(n), "{n}");
        }
        for d in [Dialect::GitLab, Dialect::Gitea] {
            for e in events(d) {
                assert!(known.contains(e) || !means(e).is_empty(), "{e}");
                assert!(means(e).iter().all(|m| known.contains(m)), "{e}");
            }
        }
    }
}
