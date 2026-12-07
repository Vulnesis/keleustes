//! Changes to how the built-in rules report (docs/readiness.md, Changing a
//! rule): off, severity, wording, a guide link and thresholds. The defaults
//! are the shipped `library/readiness/` files; a person's `readiness/*.yaml`
//! go over them field by field. What a rule looks for stays in
//! [`crate::rules`]. The same files hold new rules ([`custom`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock, RwLock};

use anyhow::{Context, Result, bail};
use kls_core::Core;
use kls_core::library_fs::{self, FileKind};
use serde::Deserialize;

use crate::custom::{self, Tool, When};
use crate::model::{Outcome, Remedy, Severity};
use crate::rules::{RULES, slsa};
use kls_scan::probe::MAX_EXTRA as MAX_TOOLS;

pub const KIND: &str = "readiness";
pub const DIR: &str = "readiness";

/// Percent of recent commits that must be signed (`slsa.level`).
pub const SIGNED_PERCENT: &str = "signed_percent";

/// The thresholds a rule has: `(rule, name, lowest, highest)`.
const THRESHOLDS: &[(&str, &str, u32, u32)] = &[(slsa::LEVEL, SIGNED_PERCENT, 0, 100)];

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Override {
    pub id: String,
    pub disabled: Option<bool>,
    pub severity: Option<Severity>,
    /// `{title}` is the rule's own title, `{subject}` and `{repo}` what it
    /// is about.
    pub title: Option<String>,
    pub why: Option<String>,
    /// An https link offered beside the rule's own remedies.
    pub docs: Option<String>,
    pub thresholds: BTreeMap<String, u32>,
    /// Custom rules only: when it applies, and commands to copy.
    pub when: Option<When>,
    pub remedies: Option<Vec<custom::Command>>,
}

/// One file.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct File {
    tools: Vec<Tool>,
    rules: Vec<Override>,
}

impl Override {
    /// `tools`: the ids its file adds.
    fn check(&self, tools: &BTreeSet<&str>) -> Result<()> {
        let id = &self.id;
        let is_custom = id.starts_with(custom::PREFIX);
        if !is_custom {
            if !RULES.iter().any(|(r, _)| r == id) {
                let ids: Vec<&str> = RULES.iter().map(|(r, _)| *r).collect();
                bail!(
                    "there is no rule {id:?}; a new one starts with {}, and the others are {}",
                    custom::PREFIX,
                    ids.join(", ")
                );
            }
            if self.when.is_some() || self.remedies.is_some() {
                bail!("rule {id} is built in, so it takes no `when` or `remedies`");
            }
        }
        for (what, s, max) in [
            ("title", &self.title, 200),
            ("why", &self.why, 1000),
            ("docs", &self.docs, 500),
        ] {
            if let Some(s) = s {
                custom::line(&format!("rule {id}: {what}"), s, max)?;
            }
        }
        if let Some(t) = &self.title {
            // A custom rule has no title of its own to put in.
            let own = if is_custom { "{subject}" } else { "{title}" };
            let left = [own, "{subject}", "{repo}"]
                .iter()
                .fold(t.clone(), |t, p| t.replace(p, ""));
            if left.contains(['{', '}']) {
                let first = if is_custom { "" } else { "{title}, " };
                bail!("rule {id}: a title takes only {first}{{subject}} and {{repo}}");
            }
        }
        if let Some(d) = &self.docs
            && (!d.starts_with("https://") || d.len() < 12 || d.trim().contains(' '))
        {
            bail!("rule {id}: docs must be an https:// link");
        }
        if is_custom {
            return custom::check(self, tools);
        }
        for (name, n) in &self.thresholds {
            let Some((_, _, lo, hi)) = THRESHOLDS.iter().find(|t| t.0 == id && t.1 == name) else {
                let has: Vec<&str> = THRESHOLDS
                    .iter()
                    .filter(|t| t.0 == id)
                    .map(|t| t.1)
                    .collect();
                match has.as_slice() {
                    [] => bail!("rule {id} has no thresholds"),
                    h => bail!("rule {id} has no threshold {name:?}, only {}", h.join(", ")),
                }
            };
            if n < lo || n > hi {
                bail!("rule {id}: {name} must be between {lo} and {hi}");
            }
        }
        Ok(())
    }

    /// `o` over this: the fields it gives.
    fn take(&mut self, o: Override) {
        self.disabled = o.disabled.or(self.disabled);
        self.severity = o.severity.or(self.severity);
        self.title = o.title.or(self.title.take());
        self.why = o.why.or(self.why.take());
        self.docs = o.docs.or(self.docs.take());
        self.thresholds.extend(o.thresholds);
    }
}

/// Parses and checks one file.
pub fn parse(text: &str) -> Result<File> {
    let f: File = serde_norway::from_str::<Option<File>>(text)?.unwrap_or_default();
    if f.rules.is_empty() && f.tools.is_empty() {
        bail!("expected `rules:` or `tools:`");
    }
    let mut tools = BTreeSet::new();
    for t in &f.tools {
        t.check()?;
        if !tools.insert(t.id.as_str()) {
            bail!("tool {} is listed twice", t.id);
        }
    }
    if tools.len() > MAX_TOOLS {
        bail!("at most {MAX_TOOLS} tools");
    }
    for (i, r) in f.rules.iter().enumerate() {
        r.check(&tools)?;
        if f.rules[..i].iter().any(|x| x.id == r.id) {
            bail!("rule {} is listed twice", r.id);
        }
    }
    Ok(f)
}

/// The overrides of every built-in rule and the custom rules, by id, and
/// the tools they add.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Overrides {
    rules: BTreeMap<String, Override>,
    tools: BTreeMap<String, Tool>,
}

impl Overrides {
    fn add(&mut self, f: File) {
        for t in f.tools {
            self.tools.insert(t.id.clone(), t);
        }
        for r in f.rules {
            // A whole custom rule replaces an earlier one with its id.
            if r.when.is_some() {
                self.rules.insert(r.id.clone(), r);
                continue;
            }
            let e = self.rules.entry(r.id.clone()).or_insert_with(|| Override {
                id: r.id.clone(),
                ..Default::default()
            });
            e.take(r);
        }
    }

    /// The custom rules that are on.
    pub fn custom(&self) -> impl Iterator<Item = &Override> {
        self.rules
            .values()
            .filter(|r| r.when.is_some() && !self.off(&r.id))
    }

    /// A tool a file adds.
    pub fn tool(&self, id: &str) -> Option<&Tool> {
        self.tools.get(id)
    }

    /// What reporters are asked to look for besides the catalogue:
    /// "id|program".
    pub fn probes(&self) -> Vec<String> {
        self.tools
            .values()
            .take(MAX_TOOLS)
            .map(Tool::probe)
            .collect()
    }

    /// Of these rules with open actions, the custom ones no file has any
    /// more, as turned off.
    pub fn retired<'a>(&self, rules: impl Iterator<Item = &'a str>) -> Vec<Outcome> {
        rules
            .filter(|r| r.starts_with(custom::PREFIX) && !self.rules.contains_key(*r))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|r| Outcome::Off(r.into()))
            .collect()
    }

    pub fn off(&self, rule: &str) -> bool {
        self.rules
            .get(rule)
            .and_then(|o| o.disabled)
            .unwrap_or(false)
    }

    /// A threshold; the shipped files give every one.
    pub fn threshold(&self, rule: &str, name: &str) -> Option<u32> {
        self.rules.get(rule)?.thresholds.get(name).copied()
    }

    /// What the built-in rules reported, as these overrides have it. A rule
    /// that is off reports only that.
    pub fn apply(&self, outcomes: Vec<Outcome>) -> Vec<Outcome> {
        let mut out: Vec<Outcome> = self
            .rules
            .keys()
            .filter(|r| self.off(r))
            .map(|r| Outcome::Off(r.clone()))
            .collect();
        for o in outcomes {
            match o {
                Outcome::Found(f) if self.off(&f.scope.rule) => {}
                Outcome::Unknown(s) if self.off(&s.rule) => {}
                Outcome::Found(mut f) => {
                    if let Some(o) = self.rules.get(&f.scope.rule) {
                        if let Some(s) = o.severity {
                            f.severity = s;
                        }
                        if let Some(t) = &o.title {
                            f.title = fill(t, &f.title, &f.scope.subject, &f.scope.repo);
                        }
                        if let Some(w) = &o.why
                            && let Some(d) = f.details.as_object_mut()
                        {
                            d.insert("why".into(), w.trim().into());
                        }
                        if let Some(d) = &o.docs {
                            f.remedies.push(Remedy::link("Read the guide", d.trim()));
                        }
                    }
                    out.push(Outcome::Found(f));
                }
                o => out.push(o),
            }
        }
        out
    }
}

/// Fills a title in one pass, so a `{repo}` inside a subject stays as it is.
pub(crate) fn fill(template: &str, title: &str, subject: &str, repo: &str) -> String {
    let mut out = String::new();
    let mut rest = template.trim();
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let (key, value) = [("{title}", title), ("{subject}", subject), ("{repo}", repo)]
            .into_iter()
            .find(|(k, _)| rest.starts_with(k))
            .unwrap_or(("{", "{"));
        out.push_str(value);
        rest = &rest[key.len()..];
    }
    out + rest
}

/// What Keleustes ships.
static SHIPPED: LazyLock<Overrides> = LazyLock::new(|| {
    let mut all = Overrides::default();
    for (path, text) in kls_builtin::dir(DIR) {
        all.add(parse(text).unwrap_or_else(|e| panic!("{path}: {e:#}")));
    }
    all
});

/// The shipped overrides with `files` (`(name, text)`) over them in order,
/// and the files left out because they no longer pass.
pub fn merge(files: &[(String, String)]) -> (Overrides, Vec<String>) {
    let mut all = SHIPPED.clone();
    let mut problems = Vec::new();
    for (name, text) in files {
        match parse(text).with_context(|| name.clone()) {
            Ok(rules) => all.add(rules),
            Err(e) => problems.push(format!("{e:#}")),
        }
    }
    (all, problems)
}

static IN_USE: LazyLock<RwLock<Arc<Overrides>>> =
    LazyLock::new(|| RwLock::new(Arc::new(SHIPPED.clone())));

/// The overrides in use now.
pub fn in_use() -> Arc<Overrides> {
    IN_USE.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Adds the overrides to the library sync. Call before
/// [`library_fs::load`], which puts the accepted files in use.
pub fn register() {
    library_fs::register(Arc::new(Files));
}

struct Files;

#[async_trait::async_trait]
impl FileKind for Files {
    fn kind(&self) -> &'static str {
        KIND
    }
    fn dir(&self) -> &'static str {
        DIR
    }
    fn ext(&self) -> &'static str {
        "yaml"
    }
    fn file_only(&self) -> bool {
        true
    }

    async fn check(
        &self,
        _core: &Core,
        _name: &str,
        text: &str,
        _known_id: Option<&str>,
    ) -> Result<()> {
        parse(text).map(|_| ())
    }

    fn activate(&self, files: &[(String, String)]) -> Result<()> {
        let (all, problems) = merge(files);
        for p in problems {
            tracing::warn!("readiness rules: {p}");
        }
        *IN_USE.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(all);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Finding, Scope};
    use crate::rules::{history, signing};
    use serde_json::json;

    fn file(text: &str) -> (String, String) {
        ("mine".into(), text.into())
    }

    fn found(rule: &str) -> Outcome {
        Outcome::Found(Finding {
            scope: Scope::repo(rule, "~/a", "{repo}"),
            severity: Severity::High,
            title: "Own title".into(),
            details: json!({ "why": "own", "repo": "~/a" }),
            remedies: vec![],
        })
    }

    #[test]
    fn the_shipped_file_lists_every_rule_and_changes_none() {
        for (id, _) in RULES {
            assert!(SHIPPED.rules.contains_key(*id), "{id} is not in library/");
        }
        let before = vec![found(signing::OFF), found("recommend.x")];
        assert_eq!(SHIPPED.apply(before.clone()), before);
        for (rule, name, _, _) in THRESHOLDS {
            assert!(SHIPPED.threshold(rule, name).is_some(), "{rule} {name}");
        }
    }

    #[test]
    fn fields_go_over_earlier_files() {
        let (o, p) = merge(&[
            file("rules:\n  - id: signing.off\n    severity: low\n    why: Ours\n"),
            file(
                "rules:\n  - id: signing.off\n    title: \"{title}: {subject} in {repo}\"\n    docs: https://example.com/sign\n",
            ),
        ]);
        assert!(p.is_empty(), "{p:?}");
        let out = o.apply(vec![found(signing::OFF)]);
        let [Outcome::Found(f)] = out.as_slice() else {
            panic!("{out:?}")
        };
        assert_eq!(f.severity, Severity::Low);
        assert_eq!(f.title, "Own title: {repo} in ~/a");
        assert_eq!(f.details, json!({ "why": "Ours", "repo": "~/a" }));
        assert_eq!(f.remedies[0].url, "https://example.com/sign");
    }

    #[test]
    fn a_rule_turned_off_reports_only_that_and_can_come_back() {
        let off = file("rules:\n  - id: history.signatures\n    disabled: true\n");
        let (o, _) = merge(std::slice::from_ref(&off));
        let seen = vec![
            found(history::SIGNATURES),
            Outcome::Unknown(Scope::repo(history::SIGNATURES, "~/b", "s")),
            found(signing::OFF),
        ];
        assert_eq!(
            o.apply(seen),
            vec![
                Outcome::Off(history::SIGNATURES.into()),
                found(signing::OFF)
            ]
        );
        let on = file("rules:\n  - id: history.signatures\n    disabled: false\n");
        assert!(!merge(&[off, on]).0.off(history::SIGNATURES));
    }

    #[test]
    fn bad_files_are_refused() {
        for (text, why) in [
            ("rules:\n  - id: signing.of\n", "signing.off"),
            ("rules:\n  - id: recommend.x\n", "no rule"),
            (
                "rules:\n  - id: signing.off\n    severity: urgent\n",
                "urgent",
            ),
            ("rules:\n  - id: signing.off\n    nope: 1\n", "nope"),
            (
                "rules:\n  - id: signing.off\n    title: \"{x}\"\n",
                "{subject}",
            ),
            (
                "rules:\n  - id: signing.off\n    docs: http://a.example\n",
                "https",
            ),
            (
                "rules:\n  - id: signing.off\n    thresholds: {signed_percent: 5}\n",
                "no thresholds",
            ),
            (
                "rules:\n  - id: slsa.level\n    thresholds: {signed_percent: 101}\n",
                "between",
            ),
            (
                "rules:\n  - id: signing.off\n  - id: signing.off\n",
                "twice",
            ),
            ("", "rules"),
        ] {
            let e = parse(text).expect_err(text);
            assert!(format!("{e:#}").contains(why), "{text}: {e:#}");
        }
    }
}
