//! Rules a library file adds (docs/readiness.md, Your own rules): an id under
//! `custom.`, conditions that must all hold, and remedies to copy. They read
//! only facts every reporter already sends. A tool a file adds is looked for
//! on PATH and never run.

use std::collections::BTreeSet;

use anyhow::{Result, bail};
use kls_scan::catalog;
use serde::Deserialize;
use serde_json::json;

use crate::facts::{Facts, GitConfig, Repo};
use crate::model::{Out, Remedy, Scope, Severity};
use crate::overrides::{Override, Overrides};

/// Every custom rule's id starts with this.
pub const PREFIX: &str = "custom.";

/// Git config keys reporters send.
const GIT_KEYS: &[&str] = &[
    "user.name",
    "user.email",
    "commit.gpgsign",
    "tag.gpgsign",
    "gpg.format",
    "gpg.ssh.allowedSignersFile",
];

/// Repository paths listed on one action.
const LISTED: usize = 200;

/// A program to look for.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    pub id: String,
    /// A bare program name.
    pub program: String,
    #[serde(default)]
    pub label: String,
}

impl Tool {
    /// As reporters are asked for it, and say they looked for it.
    pub fn probe(&self) -> String {
        format!("{}|{}", self.id, self.program)
    }

    pub fn check(&self) -> Result<()> {
        let id = &self.id;
        if !slug(id) {
            bail!("tool id {id:?} must be 1-40 of a-z, 0-9 and -");
        }
        if catalog::by_id(id).is_some() {
            bail!("Keleustes already looks for {id}; use it without listing it under tools");
        }
        if !kls_scan::probe::bare_program(&self.program) {
            bail!("tool {id}: program must be a name on PATH, without a folder or arguments");
        }
        if !self.label.is_empty() {
            line(&format!("tool {id}: label"), &self.label, 80)?;
        }
        Ok(())
    }
}

/// When a rule applies. Every condition given must hold.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct When {
    /// A catalogue tool, or one under `tools` in the same file.
    pub tool_missing: Option<String>,
    /// The repository's git config.
    pub git_config: Option<GitValue>,
    /// The repository uses one of these.
    pub languages: Vec<String>,
    pub ecosystems: Vec<String>,
    /// The scan listed one of these: a path, or a file name in any folder,
    /// with `*` at either end.
    pub files: Vec<String>,
}

/// One git config key, compared one way. An unset key is empty.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GitValue {
    pub key: String,
    pub is: Option<String>,
    pub is_not: Option<String>,
    pub ends_with: Option<String>,
    pub not_ends_with: Option<String>,
}

/// A command to copy. Keleustes never runs it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub label: String,
    pub command: String,
}

fn slug(s: &str) -> bool {
    (1..=40).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// One line of 1 to `max` characters.
pub fn line(what: &str, s: &str, max: usize) -> Result<()> {
    if s.trim().is_empty() || s.chars().count() > max || s.trim_end().chars().any(char::is_control)
    {
        bail!("{what} must be one line of 1-{max} characters");
    }
    Ok(())
}

/// Checks a custom rule; `tools` are the ids its file may name besides the
/// catalogue's.
pub fn check(o: &Override, tools: &BTreeSet<&str>) -> Result<()> {
    let id = &o.id;
    if !o.id.strip_prefix(PREFIX).is_some_and(slug) {
        bail!("rule {id:?}: after {PREFIX} the id must be 1-40 of a-z, 0-9 and -");
    }
    if !o.thresholds.is_empty() {
        bail!("rule {id} has no thresholds");
    }
    let Some(w) = &o.when else {
        if o.disabled == Some(true) {
            return Ok(());
        }
        bail!("rule {id} needs `when`");
    };
    if o.title.is_none() {
        bail!("rule {id} needs a title");
    }
    if let Some(t) = &w.tool_missing
        && catalog::by_id(t).is_none()
        && !tools.contains(t.as_str())
    {
        bail!("rule {id}: Keleustes does not look for {t:?}; add it under tools in this file");
    }
    if let Some(g) = &w.git_config {
        if !GIT_KEYS.iter().any(|k| k.eq_ignore_ascii_case(&g.key)) {
            bail!(
                "rule {id}: git_config.key is one of {}",
                GIT_KEYS.join(", ")
            );
        }
        let tests = [&g.is, &g.is_not, &g.ends_with, &g.not_ends_with];
        if tests.iter().filter(|t| t.is_some()).count() != 1 {
            bail!("rule {id}: git_config takes one of is, is_not, ends_with and not_ends_with");
        }
        if [&g.ends_with, &g.not_ends_with]
            .iter()
            .any(|t| t.as_deref() == Some(""))
        {
            bail!("rule {id}: every value ends with \"\"");
        }
    }
    let words = w.languages.iter().chain(&w.ecosystems).chain(&w.files);
    for x in words.clone() {
        line(&format!("rule {id}: a condition"), x, 200)?;
    }
    for f in &w.files {
        if f.trim_matches('*').is_empty() || f.trim_matches('*').contains('*') {
            bail!("rule {id}: file {f:?} takes `*` only at its ends, around a name");
        }
    }
    if w.tool_missing.is_none() && w.git_config.is_none() && words.count() == 0 {
        bail!("rule {id}: `when` needs at least one condition");
    }
    let commands = o.remedies.as_deref().unwrap_or_default();
    if commands.len() > 10 {
        bail!("rule {id}: at most 10 remedies");
    }
    for c in commands {
        line(&format!("rule {id}: a remedy's label"), &c.label, 120)?;
        line(&format!("rule {id}: a remedy's command"), &c.command, 500)?;
    }
    Ok(())
}

/// `true`, `false` or could not tell.
type Known = Option<bool>;

/// False if any is false, else unknown if any is.
fn all(conditions: &[Known]) -> Known {
    if conditions.contains(&Some(false)) {
        Some(false)
    } else if conditions.contains(&None) {
        None
    } else {
        Some(true)
    }
}

fn value(g: &GitConfig, key: &str) -> String {
    let flag = |b: bool| if b { "true" } else { "false" }.to_string();
    match key.to_ascii_lowercase().as_str() {
        "user.name" => g.user_name.clone(),
        "user.email" => g.user_email.clone(),
        "commit.gpgsign" => flag(g.commit_gpgsign),
        "tag.gpgsign" => flag(g.tag_gpgsign),
        "gpg.format" => g.format().to_string(),
        _ => g.allowed_signers_file.clone(),
    }
}

fn git(c: &GitValue, g: &GitConfig) -> bool {
    let v = value(g, &c.key).to_lowercase();
    let is = |t: &Option<String>, f: fn(&str, &str) -> bool| {
        t.as_ref().is_none_or(|t| f(&v, &t.to_lowercase()))
    };
    is(&c.is, |v, t| v == t)
        && is(&c.is_not, |v, t| v != t)
        && is(&c.ends_with, |v, t| v.ends_with(t))
        && is(&c.not_ends_with, |v, t| !v.ends_with(t))
}

/// Whether `pattern` names `path`: with a `/` the whole path, else the file
/// name.
fn names(pattern: &str, path: &str) -> bool {
    let s = match pattern.contains('/') {
        true => path,
        false => path.rsplit('/').next().unwrap_or(path),
    };
    let lit = pattern.trim_matches('*');
    match (pattern.starts_with('*'), pattern.ends_with('*')) {
        (false, false) => s == lit,
        (false, true) => s.starts_with(lit),
        (true, false) => s.ends_with(lit),
        (true, true) => s.contains(lit),
    }
}

/// The conditions about a repository.
fn repo_matches(w: &When, r: &Repo) -> Known {
    let c = &r.context;
    // Nothing found in a context that is missing or cut short says nothing.
    let seen = |any: bool| match any {
        true => Some(true),
        false => (c.known && !c.truncated).then_some(false),
    };
    let one_of = |want: &[String], have: Vec<&str>| {
        seen(
            have.iter()
                .any(|h| want.iter().any(|w| w.trim().eq_ignore_ascii_case(h))),
        )
    };
    all(&[
        w.git_config
            .as_ref()
            .map_or(Some(true), |g| Some(git(g, &r.git))),
        if w.languages.is_empty() {
            Some(true)
        } else {
            one_of(
                &w.languages,
                c.languages.iter().map(|l| l.name.as_str()).collect(),
            )
        },
        if w.ecosystems.is_empty() {
            Some(true)
        } else {
            one_of(
                &w.ecosystems,
                c.manifests.iter().map(|m| m.ecosystem.as_str()).collect(),
            )
        },
        if w.files.is_empty() {
            Some(true)
        } else {
            let mut paths = (c.manifests.iter().map(|m| &m.path))
                .chain(c.iac.iter().map(|f| &f.path))
                .chain(c.scanners.iter().map(|s| &s.path))
                .chain(c.linters.iter().map(|l| &l.marker))
                .chain(r.ci.iter().map(|f| &f.path));
            seen(paths.any(|p| w.files.iter().any(|f| names(f.trim(), p))))
        },
    ])
}

impl When {
    /// Whether it is about repositories, and not only the machine.
    fn about_repos(&self) -> bool {
        self.git_config.is_some()
            || !(self.languages.is_empty() && self.ecosystems.is_empty() && self.files.is_empty())
    }
}

/// Whether the machine lacks a tool; unknown until it has looked for it.
fn missing(id: &str, f: &Facts, o: &Overrides) -> Known {
    let looked = match o.tool(id) {
        Some(t) => f.looked_for.contains(&t.probe()),
        None => catalog::by_id(id).is_some(),
    };
    looked.then(|| !f.has(id))
}

/// Runs the custom rules. A rule about a missing tool gives one action for
/// the machine, listing the repositories; any other gives one for each
/// repository.
pub fn eval(f: &Facts, o: &Overrides, out: &mut Out) {
    for r in o.custom() {
        let (Some(w), Some(title)) = (&r.when, &r.title) else {
            continue;
        };
        let found = |out: &mut Out, scope: Scope, repos: Vec<&str>| {
            let label = |id: &str| match o.tool(id) {
                Some(t) if !t.label.is_empty() => t.label.clone(),
                _ => catalog::by_id(id).map_or(id, |t| t.label).to_string(),
            };
            let mut details = json!({});
            if let Some(why) = &r.why {
                details["why"] = why.trim().into();
            }
            if !repos.is_empty() {
                details["repos"] = json!(repos);
            }
            if let Some(t) = &w.tool_missing {
                details["tool"] = json!(t);
                details["label"] = json!(label(t));
            }
            let mut remedies: Vec<Remedy> = r
                .remedies
                .iter()
                .flatten()
                .map(|c| Remedy::command(c.label.trim(), c.command.trim()))
                .collect();
            if let Some(d) = &r.docs {
                remedies.push(Remedy::link("Read the guide", d.trim()));
            }
            let title = crate::overrides::fill(title, "", &scope.subject, &scope.repo);
            let severity = r.severity.unwrap_or(Severity::Info);
            out.found(scope, severity, title, details, remedies);
        };
        // Linked worktrees share their main clone's answer.
        let mut seen: Vec<(&Repo, Known)> = Vec::new();
        if w.about_repos() {
            seen = f
                .repos
                .iter()
                .filter(|x| !x.worktree)
                .map(|x| (x, repo_matches(w, x)))
                .collect();
        }
        let Some(tool) = &w.tool_missing else {
            for (repo, known) in seen {
                let scope = Scope::repo(&r.id, &repo.path, "repository");
                match known {
                    Some(true) => found(out, scope, vec![]),
                    Some(false) => {}
                    None => out.unknown(scope),
                }
            }
            continue;
        };
        let scope = Scope::machine(&r.id, format!("tool:{tool}"));
        let hit = |want: Known| seen.iter().filter(move |(_, k)| *k == want);
        let repos = if !w.about_repos() || hit(Some(true)).next().is_some() {
            Some(true)
        } else if hit(None).next().is_some() {
            None
        } else {
            Some(false)
        };
        match all(&[missing(tool, f, o), repos]) {
            Some(true) => {
                let paths = hit(Some(true))
                    .map(|(x, _)| x.path.as_str())
                    .take(LISTED)
                    .collect();
                found(out, scope, paths)
            }
            Some(false) => {}
            None => out.unknown(scope),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{Language, Manifest};
    use crate::model::Outcome;
    use crate::overrides::{merge, parse};
    use crate::rules::test_util::*;

    fn rules(text: &str) -> Overrides {
        let (o, p) = merge(&[("mine".into(), text.into())]);
        assert!(p.is_empty(), "{p:?}");
        o
    }

    fn run(f: &Facts, o: &Overrides) -> Vec<Outcome> {
        let mut out = Out::default();
        eval(f, o, &mut out);
        out.0
    }

    fn go(path: &str) -> Repo {
        let mut r = repo(path, "https://github.com/x/a.git");
        r.context.known = true;
        r.context.languages = vec![Language {
            name: "go".into(),
            files: 3,
        }];
        r.context.manifests = vec![Manifest {
            path: "svc/go.mod".into(),
            ecosystem: "golang".into(),
            ..Default::default()
        }];
        r
    }

    const BUF: &str = "tools:\n  - {id: buf-cli, program: buf, label: Buf}\nrules:\n  - id: custom.buf\n    title: \"Install Buf ({subject})\"\n    severity: low\n    why: We lint protobuf with it.\n    docs: https://buf.build/docs\n    when:\n      tool_missing: buf-cli\n      languages: [go]\n    remedies:\n      - {label: Install with brew, command: brew install buf}\n";

    #[test]
    fn a_tool_is_missing_only_once_the_machine_has_looked() {
        let o = rules(BUF);
        let mut py = go("~/py");
        py.context.languages[0].name = "python".into();
        let mut f = facts(vec![go("~/a"), py]);
        assert_eq!(
            unknown(&run(&f, &o)),
            [("custom.buf".into(), "".into(), "tool:buf-cli".into())]
        );

        f.looked_for.insert("buf-cli|buf".into());
        let out = run(&f, &o);
        let [Outcome::Found(x)] = out.as_slice() else {
            panic!("{out:?}")
        };
        assert_eq!(x.title, "Install Buf (tool:buf-cli)");
        assert_eq!(x.severity, Severity::Low);
        assert_eq!(x.details["repos"], json!(["~/a"]));
        assert_eq!(x.details["label"], "Buf");
        assert!(x.remedies.iter().all(|r| r.kind != "fix"));
        assert_eq!(x.remedies[0].command, "brew install buf");

        f.tools = vec![tool("buf-cli")];
        assert!(run(&f, &o).is_empty());

        // The file now names another program: what was looked for is stale.
        let o = rules(&BUF.replace("program: buf,", "program: buf2,"));
        assert_eq!(unknown(&run(&f, &o)).len(), 1);

        // No repository it applies to.
        assert!(run(&facts(vec![]), &o).is_empty());
    }

    #[test]
    fn git_values_are_compared_for_each_repository() {
        let o = rules(
            "rules:\n  - id: custom.work-email\n    title: \"{repo} commits with a private address\"\n    when:\n      git_config: {key: user.email, not_ends_with: \"@corp.example\"}\n      files: [go.mod]\n",
        );
        let (mut a, mut b, mut c) = (go("~/a"), go("~/b"), go("~/c"));
        a.git.user_email = "me@home.example".into();
        b.git.user_email = "Me@Corp.Example".into();
        c.worktree = true;
        let mut old = go("~/old");
        old.context = Default::default();
        let out = run(&facts(vec![a, b, c, old]), &o);
        assert_eq!(
            found(&out),
            [(
                "custom.work-email".into(),
                "~/a".into(),
                "repository".into()
            )]
        );
        // Its reporter sends no context: no telling whether it has a go.mod.
        assert_eq!(unknown(&out)[0].1, "~/old");
    }

    #[test]
    fn files_match_by_name_or_path() {
        assert!(names("go.mod", "svc/go.mod"));
        assert!(names("*.tf", "infra/main.tf"));
        assert!(names("infra/*", "infra/main.tf"));
        assert!(!names("svc/go.mod", "x/svc/go.mod"));
        assert!(!names("go", "svc/go.mod"));
    }

    #[test]
    fn bad_rules_are_refused() {
        let rule = |x: &str| format!("rules:\n  - id: custom.x\n    title: X\n{x}");
        for (text, why) in [
            (rule(""), "needs `when`"),
            (rule("    when: {}\n"), "at least one"),
            (rule("    when: {tool_missing: nope}\n"), "under tools"),
            (rule("    when: {tool_mising: go}\n"), "tool_mising"),
            (
                rule("    when:\n      git_config: {key: core.pager, is: x}\n"),
                "user.email",
            ),
            (
                rule("    when:\n      git_config: {key: user.email}\n"),
                "one of is",
            ),
            (rule("    when: {files: [\"a*b\"]}\n"), "ends"),
            (
                rule(
                    "    when: {languages: [go]}\n    remedies: [{label: a, command: \"a\\nb\"}]\n",
                ),
                "one line",
            ),
            (
                "rules:\n  - id: custom.x\n    when: {languages: [go]}\n".into(),
                "title",
            ),
            (
                "rules:\n  - id: custom.X\n    title: X\n    when: {languages: [go]}\n".into(),
                "a-z",
            ),
            (
                "rules:\n  - id: signing.off\n    when: {languages: [go]}\n".into(),
                "built in",
            ),
            ("tools:\n  - {id: gh, program: gh}\n".into(), "already"),
            ("tools:\n  - {id: x, program: /bin/sh}\n".into(), "PATH"),
            ("tools:\n  - {id: x, program: \"a b\"}\n".into(), "PATH"),
            ("tools:\n  - {id: x, program: \"-x\"}\n".into(), "PATH"),
            ("tools:\n  - {id: x, program: \"a|b\"}\n".into(), "PATH"),
        ] {
            let e = parse(&text).expect_err(&text);
            assert!(format!("{e:#}").contains(why), "{text}: {e:#}");
        }
    }
}
