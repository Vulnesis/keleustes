//! Recommendation rules as YAML: the built-in catalogue, replaced or
//! extended by the files in `<data>/library/recommendations/`.

use crate::checks;
use crate::offer::Offer;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// The built-in catalogue.
pub const BUILTIN: &str = include_str!("builtin.yaml");

/// What a hook's changed files are filtered on before it runs anything.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Files {
    /// Always runs.
    #[default]
    Any,
    /// Only when a dependency manifest or lockfile the repository has changed.
    Manifests,
    /// Only when an infrastructure file changed.
    Iac,
}

/// When a rule applies to a repository. Every condition given must hold.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct When {
    /// The repository has one of these package ecosystems (empty: any).
    pub ecosystems: Option<Vec<String>>,
    /// The repository has one of these IaC kinds (empty: any).
    pub iac: Option<Vec<String>>,
    /// The repository uses one of these languages (empty: any).
    pub languages: Option<Vec<String>>,
    /// The repository has a detected test suite.
    pub test_suites: bool,
    /// The repository has config for one of these scanners (empty: any).
    pub scanners: Option<Vec<String>>,
    /// Commits in this clone are signed (`commit.gpgsign`).
    pub signing: bool,
    /// The repository has CI.
    pub ci: bool,
    /// The repository has open issues.
    pub issues: bool,
    /// Offers only: the machine Keleustes itself runs on.
    pub local: bool,
}

impl When {
    /// Whether nothing is asked of a repository, so an offer stands on a
    /// machine without any.
    pub fn any_repo(&self) -> bool {
        Self {
            local: false,
            ..self.clone()
        } == Self::default()
    }
}

/// One command a rule can run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Choice {
    /// A catalogue tool id that must be installed for it to run here.
    pub tool: Option<String>,
    /// Only for repositories with this package ecosystem.
    pub ecosystem: Option<String>,
    /// The command. `{tests}` stands for the repository's test suites,
    /// `{install}` for installing its lockfiles through the Package
    /// Firewall.
    pub run: String,
    /// When it can run, nothing else in the rule runs.
    pub exclusive: bool,
    /// Runs only when no other choice could.
    pub fallback: bool,
}

/// The forge event and workflow template that pair with the hook.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Webhook {
    pub event: String,
    pub workflow: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Rule {
    /// `[a-z0-9-]`; the finding's rule is `recommend.<id>` and the hook is
    /// named `keleustes-<id>`.
    pub id: String,
    pub title: String,
    pub description: String,
    /// The git hook event.
    pub event: String,
    pub files: Files,
    pub when: When,
    /// Programs that, when a hook for the event already runs one, mean the
    /// repository is covered.
    pub satisfied_by: Vec<String>,
    pub choose: Vec<Choice>,
    /// A check to run instead of choosing a command ([`crate::checks`]).
    pub script: Option<String>,
    /// The check's text, read by [`load`].
    #[serde(skip)]
    pub body: String,
    /// A catalogue tool to offer installing when no choice can run here.
    pub install: Option<String>,
    pub webhook: Option<Webhook>,
    /// Something other than a git hook ([`crate::offer`]).
    pub offer: Option<Offer>,
    /// info, low, medium or high (default info).
    pub severity: String,
    pub disabled: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    rules: Vec<Rule>,
}

impl Rule {
    /// The hook's name: `keleustes-<id>`.
    pub fn hook_name(&self) -> String {
        format!("keleustes-{}", self.id)
    }

    pub fn check(&self) -> Result<()> {
        if self.id.is_empty()
            || self.id.len() > 50
            || !self
                .id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            bail!("rule id {:?} must be 1-50 of a-z, 0-9 and -", self.id);
        }
        if !self.disabled {
            if let Some(o) = &self.offer {
                o.check().with_context(|| format!("rule {}", self.id))?;
                if !self.event.is_empty() || !self.choose.is_empty() || self.script.is_some() {
                    bail!("rule {}: an offer has no event, choose or script", self.id);
                }
            } else if !kls_scan::context::hooks::EVENTS.contains(&self.event.as_str()) {
                bail!("rule {}: {:?} is not a git hook event", self.id, self.event);
            }
            if self.title.trim().is_empty() {
                bail!("rule {}: a title is required", self.id);
            }
            if self.offer.is_some() {
                // Nothing to run.
            } else if let Some(s) = &self.script {
                if !checks::valid_name(s) {
                    bail!("rule {}: script {s:?} is not a check name", self.id);
                }
                if !self.choose.is_empty() {
                    bail!("rule {}: give script or choose, not both", self.id);
                }
            } else if self.choose.is_empty() || self.choose.iter().any(|c| c.run.trim().is_empty())
            {
                bail!(
                    "rule {}: choose needs at least one command, none empty",
                    self.id
                );
            }
            if !matches!(
                self.severity.as_str(),
                "" | "info" | "low" | "medium" | "high"
            ) {
                bail!(
                    "rule {}: severity {:?} is not info, low, medium or high",
                    self.id,
                    self.severity
                );
            }
        }
        Ok(())
    }
}

/// Parses one rules file.
pub fn parse(text: &str) -> Result<Vec<Rule>> {
    let f: File = serde_norway::from_str(text)?;
    for r in &f.rules {
        r.check()?;
    }
    Ok(f.rules)
}

/// The built-in rules with `dir`'s files applied in name order: a rule
/// with a built-in's id replaces it, `disabled: true` removes it, a new id
/// adds one. A file that does not parse is skipped and named in the
/// returned problems, and so is a rule whose check cannot be read. Checks
/// come from the `git-hooks` folder beside `dir`.
pub fn load(dir: Option<&Path>) -> (Vec<Rule>, Vec<String>) {
    let mut rules = parse(BUILTIN).expect("the built-in recommendations parse");
    let mut problems = Vec::new();
    let Some(dir) = dir else {
        read_checks(&mut rules, None, &mut problems);
        return (rules, problems);
    };
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| matches!(p.extension().and_then(|e| e.to_str()), Some("yaml" | "yml")))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    for p in files {
        let got = std::fs::read_to_string(&p)
            .with_context(|| format!("reading {}", p.display()))
            .and_then(|t| parse(&t).with_context(|| format!("{}", p.display())));
        match got {
            Ok(user) => {
                for r in user {
                    rules.retain(|b| b.id != r.id);
                    rules.push(r);
                }
            }
            Err(e) => problems.push(format!("{e:#}")),
        }
    }
    rules.retain(|r| !r.disabled);
    let own = dir.parent().map(|p| p.join(checks::DIR));
    read_checks(&mut rules, own.as_deref(), &mut problems);
    (rules, problems)
}

fn read_checks(rules: &mut Vec<Rule>, dir: Option<&Path>, problems: &mut Vec<String>) {
    rules.retain_mut(|r| {
        let Some(name) = &r.script else { return true };
        match checks::text(name, dir) {
            Ok(t) => {
                r.body = t;
                true
            }
            Err(e) => {
                problems.push(format!("rule {}: {e:#}", r.id));
                false
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_parse_and_user_files_override() {
        let (b, p) = load(None);
        assert!(p.is_empty());
        assert!(b.iter().any(|r| r.id == "sca-on-manifest"));
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("10-mine.yaml"),
            "rules:\n  - id: secrets-pre-commit\n    disabled: true\n  - id: lint\n    title: Lint\n    event: pre-commit\n    choose:\n      - run: make lint\n",
        )
        .unwrap();
        std::fs::write(d.path().join("20-bad.yaml"), "rules:\n  - id: Bad Id\n").unwrap();
        std::fs::write(d.path().join("notes.txt"), "ignored").unwrap();
        let (r, p) = load(Some(d.path()));
        assert!(!r.iter().any(|r| r.id == "secrets-pre-commit"));
        assert!(r.iter().any(|r| r.id == "lint"));
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(p[0].contains("20-bad.yaml"));
    }

    #[test]
    fn a_rules_check_comes_from_the_folder_or_the_builtins() {
        let lib = tempfile::tempdir().unwrap();
        let dir = lib.path().join("recommendations");
        let own = lib.path().join(checks::DIR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&own).unwrap();
        let rule = |id: &str, script: &str| {
            format!("  - id: {id}\n    title: T\n    event: pre-push\n    script: {script}\n")
        };
        std::fs::write(
            dir.join("a.yaml"),
            format!(
                "rules:\n{}{}",
                rule("mine", "mine"),
                rule("lost", "nowhere")
            ),
        )
        .unwrap();
        std::fs::write(own.join("mine.sh"), "exit 3\n").unwrap();
        std::fs::write(own.join("vex-with-fix.sh"), "exit 4\n").unwrap();
        let (r, p) = load(Some(&dir));
        let body = |id: &str| r.iter().find(|r| r.id == id).map(|r| r.body.as_str());
        assert_eq!(body("mine"), Some("exit 3\n"));
        assert_eq!(
            body("vex-pre-push"),
            Some("exit 4\n"),
            "a file replaces the built-in"
        );
        assert!(body("signed-pre-push").unwrap().contains("gpgsig"));
        assert_eq!(body("lost"), None);
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(p[0].contains("git-hooks/nowhere.sh"), "{p:?}");
        assert!(parse(&format!("rules:\n{}", rule("x", "../x"))).is_err());
        assert!(
            parse(&format!(
                "rules:\n{}    choose: [{{run: a}}]\n",
                rule("x", "y")
            ))
            .is_err(),
            "a check and a choice"
        );
    }

    #[test]
    fn rules_are_checked() {
        assert!(
            parse(
                "rules:\n  - id: x\n    title: X\n    event: pre-kommit\n    choose: [{run: a}]\n"
            )
            .is_err()
        );
        assert!(
            parse("rules:\n  - id: x\n    title: X\n    event: pre-commit\n    choose: []\n")
                .is_err()
        );
        assert!(parse("rules:\n  - id: x\n    title: X\n    event: pre-commit\n    nope: 1\n    choose: [{run: a}]\n").is_err());
    }
}
