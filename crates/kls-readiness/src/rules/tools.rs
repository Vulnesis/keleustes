//! Programs the CI definitions use: ready when installed, ready through a
//! CI runner (act, gitlab-ci-local) with a container engine, otherwise a
//! finding listing every way to make it ready.

use kls_scan::catalog::{self, Need, ToolSpec};
use serde_json::json;
use std::collections::BTreeMap;

use crate::facts::Facts;
use crate::model::{Out, Remedy, Scope, Severity};

pub const MISSING: &str = "tools.missing";
pub const RUNNER: &str = "tools.runner";

/// The local runner for a CI system.
pub fn runner_for(system: &str) -> Option<&'static str> {
    match system {
        "github-actions" => Some("act"),
        "gitlab-ci" => Some("gitlab-ci-local"),
        _ => None,
    }
}

/// How a machine can run what a repository's CI needs.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolReadiness {
    /// Tool id → "native", "runner:<runner>", or "missing".
    pub tools: BTreeMap<String, String>,
    /// CI steps with no local program: "runner:<runner>" or "missing".
    pub unknown_steps: BTreeMap<String, String>,
}

pub fn engine(f: &Facts) -> Option<&'static str> {
    if f.has("docker") {
        Some("docker")
    } else if f.has("podman") {
        Some("podman")
    } else {
        None
    }
}

/// What `f` can run for each CI system's needs.
pub fn readiness(f: &Facts) -> ToolReadiness {
    let mut r = ToolReadiness::default();
    let engine = engine(f);
    for repo in &f.repos {
        for file in &repo.ci {
            let runner = runner_for(&file.system).filter(|x| f.has(x) && engine.is_some());
            let via = |missing: &str| match runner {
                Some(x) => format!("runner:{x}"),
                None => missing.to_string(),
            };
            for t in &file.tokens {
                match catalog::classify(t) {
                    Need::Tool(spec) => {
                        let state = if f.has(spec.id) {
                            "native".to_string()
                        } else {
                            via("missing")
                        };
                        let e = r.tools.entry(spec.id.to_string()).or_insert(state.clone());
                        // Native anywhere wins; missing loses to a runner.
                        if state == "native" || e == "missing" {
                            *e = state;
                        }
                    }
                    Need::Unknown => {
                        r.unknown_steps.insert(file.system.clone(), via("missing"));
                    }
                    Need::Nothing | Need::Provenance => {}
                }
            }
        }
    }
    r
}

fn remedies(spec: &ToolSpec, runners: &[&str], engine: Option<&str>) -> Vec<Remedy> {
    let mut out: Vec<Remedy> = spec
        .install
        .iter()
        .map(|(how, cmd)| Remedy::command(format!("Install {} with {how}", spec.label), *cmd))
        .collect();
    if !spec.docs.is_empty() {
        out.push(Remedy::link(
            format!("{} install guide", spec.label),
            spec.docs,
        ));
    }
    for r in runners {
        if let Some(rs) = catalog::by_id(r) {
            for (how, cmd) in rs.install.iter().take(2) {
                out.push(Remedy::command(
                    format!(
                        "Or run the CI step locally: install {} with {how}",
                        rs.label
                    ),
                    *cmd,
                ));
            }
        }
    }
    if !runners.is_empty() && engine.is_none() {
        out.extend(engine_remedies());
    }
    out
}

fn engine_remedies() -> Vec<Remedy> {
    ["docker", "podman"]
        .iter()
        .filter_map(|id| catalog::by_id(id))
        .flat_map(|s| {
            s.install.iter().take(2).map(move |(how, cmd)| {
                Remedy::command(
                    format!("A runner needs a container engine: {} with {how}", s.label),
                    *cmd,
                )
            })
        })
        .collect()
}

pub fn eval(f: &Facts, out: &mut Out) {
    let engine = engine(f);
    // tool id → (repos, CI systems)
    let mut need: BTreeMap<&'static str, (Vec<String>, Vec<String>)> = BTreeMap::new();
    // system → repos with steps only a runner can run
    let mut runner_only: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for repo in &f.repos {
        for file in &repo.ci {
            for t in &file.tokens {
                match catalog::classify(t) {
                    Need::Tool(spec) => {
                        let e = need.entry(spec.id).or_default();
                        if !e.0.contains(&repo.path) {
                            e.0.push(repo.path.clone());
                        }
                        if !e.1.contains(&file.system) {
                            e.1.push(file.system.clone());
                        }
                    }
                    Need::Unknown => {
                        let e = runner_only.entry(file.system.clone()).or_default();
                        if !e.contains(&repo.path) {
                            e.push(repo.path.clone());
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    for (id, (repos, systems)) in need {
        let Some(spec) = catalog::by_id(id) else {
            continue;
        };
        if f.has(id) {
            continue;
        }
        let runners: Vec<&str> = systems.iter().filter_map(|s| runner_for(s)).collect();
        // Every system that needs it has a working runner here.
        if !runners.is_empty()
            && engine.is_some()
            && runners.len() == systems.len()
            && runners.iter().all(|r| f.has(r))
        {
            continue;
        }
        out.found(
            Scope::machine(MISSING, format!("tool:{id}")),
            if spec.kind == catalog::ToolKind::Scanner {
                Severity::Medium
            } else {
                Severity::Low
            },
            format!(
                "{} is not ready: CI in {} {} uses it",
                spec.label,
                repos.len(),
                if repos.len() == 1 {
                    "repository"
                } else {
                    "repositories"
                }
            ),
            json!({
                "tool": id,
                "label": spec.label,
                "repos": repos,
                "ciSystems": systems,
                "runners": runners,
                "runnersInstalled": runners.iter().filter(|r| f.has(r)).collect::<Vec<_>>(),
                "containerEngine": engine,
            }),
            remedies(spec, &runners, engine),
        );
    }
    for (system, repos) in runner_only {
        let Some(runner) = runner_for(&system) else {
            continue;
        };
        if f.has(runner) && engine.is_some() {
            continue;
        }
        let spec = catalog::by_id(runner).expect("runner in catalogue");
        let mut rem: Vec<Remedy> = spec
            .install
            .iter()
            .map(|(how, cmd)| Remedy::command(format!("Install {} with {how}", spec.label), *cmd))
            .collect();
        rem.push(Remedy::link(format!("{} guide", spec.label), spec.docs));
        if engine.is_none() {
            rem.extend(engine_remedies());
        }
        out.found(
            Scope::machine(RUNNER, format!("runner:{system}")),
            Severity::Low,
            if f.has(runner) {
                format!("{} needs Docker or Podman to run {system} steps", spec.label)
            } else {
                format!("Steps in {} {} only run under a {system} runner", repos.len(), if repos.len() == 1 { "repository" } else { "repositories" })
            },
            json!({ "system": system, "runner": runner, "runnerInstalled": f.has(runner), "containerEngine": engine, "repos": repos }),
            rem,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::CiFile;
    use crate::rules::test_util::*;

    fn with_ci(path: &str, system: &str, tokens: &[&str]) -> crate::facts::Repo {
        let mut r = repo(path, "https://github.com/x/y.git");
        r.ci.push(CiFile {
            path: "ci.yml".into(),
            system: system.into(),
            tokens: tokens.iter().map(|s| s.to_string()).collect(),
        });
        r
    }

    #[test]
    fn missing_tool_is_found_with_every_option() {
        let f = facts(vec![
            with_ci(
                "~/a",
                "github-actions",
                &["uses:returntocorp/semgrep-action", "uses:actions/checkout"],
            ),
            with_ci("~/b", "gitlab-ci", &["run:semgrep"]),
        ]);
        let mut out = Out::default();
        eval(&f, &mut out);
        assert_eq!(
            found(&out.0),
            vec![(MISSING.into(), "".into(), "tool:semgrep".into())]
        );
        let crate::model::Outcome::Found(fd) = &out.0[0] else {
            panic!()
        };
        assert_eq!(fd.details["repos"], json!(["~/a", "~/b"]));
        let labels: Vec<&str> = fd.remedies.iter().map(|r| r.label.as_str()).collect();
        assert!(labels.iter().any(|l| l.contains("pipx")), "{labels:?}");
        assert!(labels.iter().any(|l| l.contains("act")), "{labels:?}");
        assert!(
            labels.iter().any(|l| l.contains("gitlab-ci-local")),
            "{labels:?}"
        );
        assert!(
            labels.iter().any(|l| l.contains("container engine")),
            "{labels:?}"
        );
    }

    #[test]
    fn installed_tool_or_runner_makes_it_ready() {
        let mut f = facts(vec![with_ci(
            "~/a",
            "github-actions",
            &["uses:returntocorp/semgrep-action"],
        )]);
        f.tools = vec![tool("semgrep")];
        let mut out = Out::default();
        eval(&f, &mut out);
        assert!(out.0.is_empty());

        f.tools = vec![tool("act"), tool("podman")];
        let mut out = Out::default();
        eval(&f, &mut out);
        assert!(out.0.is_empty());
        assert_eq!(readiness(&f).tools["semgrep"], "runner:act");

        // act without an engine is not enough.
        f.tools = vec![tool("act")];
        let mut out = Out::default();
        eval(&f, &mut out);
        assert_eq!(found(&out.0).len(), 1);
    }

    #[test]
    fn unknown_actions_need_a_runner() {
        let f = facts(vec![with_ci(
            "~/a",
            "github-actions",
            &["uses:someone/custom-action"],
        )]);
        let mut out = Out::default();
        eval(&f, &mut out);
        assert_eq!(
            found(&out.0),
            vec![(RUNNER.into(), "".into(), "runner:github-actions".into())]
        );
        assert_eq!(readiness(&f).unknown_steps["github-actions"], "missing");
    }
}
