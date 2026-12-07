//! Recommendation rules as YAML: the built-in catalogue (the repository's
//! `library/recommendations/`), replaced or extended by the person's
//! `recommendations/` files.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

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
}

/// One command a rule can run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Choice {
    /// A catalogue tool id that must be installed for it to run here.
    pub tool: Option<String>,
    /// Only for repositories with this package ecosystem.
    pub ecosystem: Option<String>,
    /// The command. `{tests}` stands for the repository's test suites.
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
    /// A catalogue tool to offer installing when no choice can run here.
    pub install: Option<String>,
    pub webhook: Option<Webhook>,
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
            if !kls_scan::context::hooks::EVENTS.contains(&self.event.as_str()) {
                bail!("rule {}: {:?} is not a git hook event", self.id, self.event);
            }
            if self.title.trim().is_empty() {
                bail!("rule {}: a title is required", self.id);
            }
            if self.choose.is_empty() || self.choose.iter().any(|c| c.run.trim().is_empty()) {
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

/// The built-in rules with `files` (`(name, text)`) applied in order: a rule
/// with a built-in's id replaces it, `disabled: true` removes it, a new id
/// adds one. A file that does not parse is skipped and named in the
/// returned problems.
pub fn merge(files: &[(String, String)]) -> (Vec<Rule>, Vec<String>) {
    let mut rules: Vec<Rule> = Vec::new();
    let mut add = |new: Vec<Rule>| {
        for r in new {
            rules.retain(|b| b.id != r.id);
            rules.push(r);
        }
    };
    for (path, text) in kls_builtin::dir(crate::library::DIR) {
        add(parse(text).unwrap_or_else(|e| panic!("{path}: {e:#}")));
    }
    let mut problems = Vec::new();
    for (name, text) in files {
        match parse(text).with_context(|| name.clone()) {
            Ok(user) => add(user),
            Err(e) => problems.push(format!("{e:#}")),
        }
    }
    rules.retain(|r| !r.disabled);
    (rules, problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_parse_and_user_files_override() {
        let (b, p) = merge(&[]);
        assert!(p.is_empty());
        assert!(b.iter().any(|r| r.id == "sca-on-manifest"));
        let file = |n: &str, t: &str| (n.to_string(), t.to_string());
        let (r, p) = merge(&[
            file(
                "10-mine",
                "rules:\n  - id: secrets-pre-commit\n    disabled: true\n  - id: lint\n    title: Lint\n    event: pre-commit\n    choose:\n      - run: make lint\n",
            ),
            file("20-bad", "rules:\n  - id: Bad Id\n"),
        ]);
        assert!(!r.iter().any(|r| r.id == "secrets-pre-commit"));
        assert!(r.iter().any(|r| r.id == "lint"));
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(p[0].contains("20-bad"));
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
