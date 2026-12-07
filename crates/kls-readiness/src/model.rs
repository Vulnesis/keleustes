//! What rules produce: findings with remedies, or "could not tell".

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Low,
    Medium,
    High,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Low => "low",
            Severity::Medium => "medium",
            Severity::High => "high",
        }
    }
}

/// One way to close a gap.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Remedy {
    pub label: String,
    /// "command" (copy and run), "fix" (Keleustes can run it), "link".
    pub kind: String,
    /// The shell command shown (and copied) for "command" and "fix".
    #[serde(skip_serializing_if = "String::is_empty")]
    pub command: String,
    /// The URL for "link".
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// The fix Keleustes runs for "fix" (see `fix.rs`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fix: String,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub args: Value,
}

impl Remedy {
    pub fn command(label: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            kind: "command".into(),
            command: command.into(),
            ..Default::default()
        }
    }

    pub fn link(label: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            kind: "link".into(),
            url: url.into(),
            ..Default::default()
        }
    }

    /// A fix Keleustes can run on the machine, shown with its command.
    pub fn fix(
        label: impl Into<String>,
        fix: &str,
        args: Value,
        command: impl Into<String>,
    ) -> Self {
        Self {
            label: label.into(),
            kind: "fix".into(),
            command: command.into(),
            fix: fix.into(),
            args,
            ..Default::default()
        }
    }
}

/// Where a finding applies.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Scope {
    pub rule: String,
    /// Home-relative repository path, or "" for the whole machine.
    pub repo: String,
    /// What within the rule ("tool:semgrep", "cli:gh@github.com").
    pub subject: String,
}

impl Scope {
    pub fn machine(rule: &str, subject: impl Into<String>) -> Self {
        Self {
            rule: rule.into(),
            repo: String::new(),
            subject: subject.into(),
        }
    }

    pub fn repo(rule: &str, repo: &str, subject: impl Into<String>) -> Self {
        Self {
            rule: rule.into(),
            repo: repo.into(),
            subject: subject.into(),
        }
    }

    /// rule|machine|repo|subject.
    pub fn fingerprint(&self, machine_key: &str) -> String {
        format!(
            "{}|{}|{}|{}",
            self.rule, machine_key, self.repo, self.subject
        )
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub scope: Scope,
    pub severity: Severity,
    pub title: String,
    pub details: Value,
    pub remedies: Vec<Remedy>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Found(Finding),
    /// The rule could not decide this scope (a forge lookup failed): leave
    /// any existing action as it is.
    Unknown(Scope),
    /// This rule is turned off: its open actions close, not as fixed.
    Off(String),
}

/// Collects outcomes.
#[derive(Default)]
pub struct Out(pub Vec<Outcome>);

impl Out {
    pub fn found(
        &mut self,
        scope: Scope,
        severity: Severity,
        title: impl Into<String>,
        details: Value,
        remedies: Vec<Remedy>,
    ) {
        self.0.push(Outcome::Found(Finding {
            scope,
            severity,
            title: title.into(),
            details,
            remedies,
        }));
    }

    pub fn unknown(&mut self, scope: Scope) {
        self.0.push(Outcome::Unknown(scope));
    }
}
