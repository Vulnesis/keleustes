//! The action lifecycle, as a pure function of what the rules found and
//! what is stored:
//!
//! - a new gap opens an action (counted *new*);
//! - a gap still there refreshes its action silently;
//! - a gap that comes back after being done reopens it (counted *reopened*);
//! - an open action whose gap is gone is done (`done_by = "scan"`), or
//!   `"gone"` when its repository is no longer on the machine (for a
//!   project-wide action: when none of the clones it lists is);
//! - an open action whose rule is turned off is done (`"rule_off"`), and
//!   reopens when the rule is back on and the gap is still there;
//! - an "unknown" scope leaves its action exactly as it was.
//!
//! Dismissed actions stay dismissed while their gap persists.

use kls_store::readiness::ReadinessAction;
use std::collections::{HashMap, HashSet};

use crate::model::{Finding, Outcome};

/// `done_by` of an action whose rule was turned off.
pub const RULE_OFF: &str = "rule_off";

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Counts {
    pub new: i64,
    pub reopened: i64,
    pub resolved: i64,
    pub gone: i64,
    /// Closed because their rule is turned off.
    pub rule_off: i64,
    /// Open after this run.
    pub open: i64,
}

#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub insert: Vec<ReadinessAction>,
    pub update: Vec<ReadinessAction>,
    pub counts: Counts,
    /// (fingerprint, change): "new", "reopened", "resolved", "gone",
    /// "rule_off".
    pub changes: Vec<(String, &'static str)>,
}

fn apply_finding(a: &mut ReadinessAction, f: &Finding, now: i64) {
    a.severity = f.severity.as_str().into();
    a.title = f.title.clone();
    a.details_json = f.details.to_string();
    a.remedies_json = serde_json::to_string(&f.remedies).unwrap_or_else(|_| "[]".into());
    a.last_seen_at = now;
}

/// `repos`: the repository paths the machine has after this report.
pub fn plan(
    machine_key: &str,
    outcomes: &[Outcome],
    existing: &[ReadinessAction],
    repos: &HashSet<String>,
    now: i64,
) -> Plan {
    let mut p = Plan::default();
    let by_fp: HashMap<&str, &ReadinessAction> = existing
        .iter()
        .map(|a| (a.fingerprint.as_str(), a))
        .collect();
    let mut found: Vec<(String, &Finding)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut unknown: HashSet<String> = HashSet::new();
    let mut off: HashSet<&str> = HashSet::new();
    for o in outcomes {
        match o {
            Outcome::Found(f) => {
                let fp = f.scope.fingerprint(machine_key);
                if seen.insert(fp.clone()) {
                    found.push((fp, f));
                }
            }
            Outcome::Unknown(s) => {
                unknown.insert(s.fingerprint(machine_key));
            }
            Outcome::Off(rule) => {
                off.insert(rule);
            }
        }
    }

    for (fp, f) in &found {
        match by_fp.get(fp.as_str()) {
            Some(old) => {
                let mut a = (*old).clone();
                apply_finding(&mut a, f, now);
                match old.state.as_str() {
                    "done" | "archived" => {
                        a.state = "open".into();
                        a.reopened += 1;
                        a.done_at = 0;
                        a.done_by = String::new();
                        p.counts.reopened += 1;
                        p.changes.push((fp.clone(), "reopened"));
                    }
                    _ => {}
                }
                if a.state == "open" {
                    p.counts.open += 1;
                }
                p.update.push(a);
            }
            None => {
                let mut a = ReadinessAction {
                    id: uuid::Uuid::now_v7().to_string(),
                    fingerprint: fp.clone(),
                    rule_id: f.scope.rule.clone(),
                    machine_key: machine_key.into(),
                    repo_path: f.scope.repo.clone(),
                    subject: f.scope.subject.clone(),
                    state: "open".into(),
                    first_seen_at: now,
                    check_result_json: "{}".into(),
                    ..Default::default()
                };
                apply_finding(&mut a, f, now);
                p.counts.new += 1;
                p.counts.open += 1;
                p.changes.push((fp.clone(), "new"));
                p.insert.push(a);
            }
        }
    }

    for old in existing {
        if old.state != "open" || seen.contains(&old.fingerprint) {
            continue;
        }
        let gone = if old.repo_path.is_empty() {
            // A project-wide action lists its clones; with none left on
            // the machine, the project is gone from it.
            let listed = serde_json::from_str::<serde_json::Value>(&old.details_json)
                .ok()
                .and_then(|d| d["repos"].as_array().cloned())
                .unwrap_or_default();
            !listed.is_empty()
                && listed
                    .iter()
                    .all(|p| p.as_str().is_none_or(|p| !repos.contains(p)))
        } else {
            !repos.contains(&old.repo_path)
        };
        // A rule family this process does not run (an extra set not
        // registered here) cannot have resolved it.
        if !gone && !crate::rules::evaluated(&old.rule_id) {
            p.counts.open += 1;
            continue;
        }
        if !gone && unknown.contains(&old.fingerprint) {
            p.counts.open += 1;
            continue;
        }
        let mut a = old.clone();
        a.state = "done".into();
        a.done_at = now;
        let off = off.contains(old.rule_id.as_str());
        a.done_by = match (gone, off) {
            (true, _) => "gone",
            (_, true) => RULE_OFF,
            _ => "scan",
        }
        .into();
        if gone {
            p.counts.gone += 1;
            p.changes.push((old.fingerprint.clone(), "gone"));
        } else if off {
            p.counts.rule_off += 1;
            p.changes.push((old.fingerprint.clone(), RULE_OFF));
        } else {
            p.counts.resolved += 1;
            p.changes.push((old.fingerprint.clone(), "resolved"));
        }
        p.update.push(a);
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Scope, Severity};
    use serde_json::json;

    /// The rules these tests name, as an extra set this process runs.
    fn t_rules() {
        crate::rules::register("t", Box::new(|_, _, _| Vec::new()));
    }

    fn found(rule: &str, repo: &str) -> Outcome {
        Outcome::Found(Finding {
            scope: Scope::repo(rule, repo, "s"),
            severity: Severity::Medium,
            title: format!("{rule} {repo}"),
            details: json!({}),
            remedies: vec![],
        })
    }

    fn repos(p: &[&str]) -> HashSet<String> {
        p.iter().map(|s| s.to_string()).collect()
    }

    /// Applies a plan to a stored list, as the store would.
    fn store(existing: &mut Vec<ReadinessAction>, p: &Plan) {
        for a in &p.insert {
            existing.push(a.clone());
        }
        for a in &p.update {
            if let Some(x) = existing.iter_mut().find(|x| x.id == a.id) {
                *x = a.clone();
            }
        }
    }

    #[test]
    fn lifecycle() {
        t_rules();
        let mut db: Vec<ReadinessAction> = Vec::new();
        let r = repos(&["~/a", "~/b"]);

        // New.
        let p = plan(
            "m",
            &[
                found("t.x", "~/a"),
                found("t.x", "~/a"),
                found("t.y", "~/b"),
            ],
            &db,
            &r,
            1,
        );
        assert_eq!((p.counts.new, p.counts.open), (2, 2));
        store(&mut db, &p);

        // Still there: silent.
        let p = plan("m", &[found("t.x", "~/a"), found("t.y", "~/b")], &db, &r, 2);
        assert_eq!(
            (
                p.counts.new,
                p.counts.reopened,
                p.counts.resolved,
                p.counts.open
            ),
            (0, 0, 0, 2)
        );
        store(&mut db, &p);
        assert!(db.iter().all(|a| a.last_seen_at == 2));

        // x unknown, y gone from findings: y resolved, x untouched.
        let p = plan(
            "m",
            &[Outcome::Unknown(Scope::repo("t.x", "~/a", "s"))],
            &db,
            &r,
            3,
        );
        assert_eq!((p.counts.resolved, p.counts.open), (1, 1));
        store(&mut db, &p);
        let y = db.iter().find(|a| a.rule_id == "t.y").unwrap();
        assert_eq!((y.state.as_str(), y.done_by.as_str()), ("done", "scan"));

        // y comes back: reopened.
        let p = plan("m", &[found("t.x", "~/a"), found("t.y", "~/b")], &db, &r, 4);
        assert_eq!((p.counts.new, p.counts.reopened), (0, 1));
        store(&mut db, &p);
        let y = db.iter().find(|a| a.rule_id == "t.y").unwrap();
        assert_eq!((y.state.as_str(), y.reopened, y.done_at), ("open", 1, 0));

        // ~/b removed from the machine: gone, even if unknown.
        let p = plan(
            "m",
            &[
                found("t.x", "~/a"),
                Outcome::Unknown(Scope::repo("t.y", "~/b", "s")),
            ],
            &db,
            &repos(&["~/a"]),
            5,
        );
        assert_eq!(p.counts.gone, 1);
        store(&mut db, &p);
        let y = db.iter().find(|a| a.rule_id == "t.y").unwrap();
        assert_eq!(y.done_by, "gone");
    }

    #[test]
    fn dismissed_stays_dismissed() {
        t_rules();
        let mut db = Vec::new();
        let r = repos(&["~/a"]);
        let p = plan("m", &[found("t.x", "~/a")], &db, &r, 1);
        store(&mut db, &p);
        db[0].state = "dismissed".into();
        let p = plan("m", &[found("t.x", "~/a")], &db, &r, 2);
        assert_eq!((p.counts.new, p.counts.reopened, p.counts.open), (0, 0, 0));
        store(&mut db, &p);
        assert_eq!(db[0].state, "dismissed");
        // Gap closes: a dismissed action is left alone.
        let p = plan("m", &[], &db, &r, 3);
        assert!(p.update.is_empty());
    }

    #[test]
    fn a_rule_turned_off_closes_its_actions_but_not_as_fixed() {
        t_rules();
        let mut db = Vec::new();
        let r = repos(&["~/a"]);
        let p = plan("m", &[found("t.x", "~/a")], &db, &r, 1);
        store(&mut db, &p);
        let p = plan("m", &[Outcome::Off("t.x".into())], &db, &r, 2);
        assert_eq!(
            (p.counts.rule_off, p.counts.resolved, p.counts.open),
            (1, 0, 0)
        );
        store(&mut db, &p);
        assert_eq!(
            (db[0].state.as_str(), db[0].done_by.as_str()),
            ("done", RULE_OFF)
        );
        // Back on, gap still there.
        let p = plan("m", &[found("t.x", "~/a")], &db, &r, 3);
        assert_eq!((p.counts.new, p.counts.reopened, p.counts.open), (0, 1, 1));
    }

    #[test]
    fn a_family_this_process_does_not_run_stays_open() {
        let mut db = Vec::new();
        let r = repos(&["~/a"]);
        let p = plan("m", &[found("elsewhere.x", "~/a")], &db, &r, 1);
        store(&mut db, &p);
        let p = plan("m", &[], &db, &r, 2);
        assert_eq!((p.counts.resolved, p.counts.open), (0, 1));
        assert!(p.update.is_empty());
    }
}
