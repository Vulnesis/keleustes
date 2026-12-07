//! Rules against one machine's facts: a `recommend.<id>` finding per
//! repository a rule applies to and no hook covers.

use base64::Engine;
use kls_readiness::context::{GitHooks, RepoContext};
use kls_readiness::facts::{Facts, Remote, Repo};
use kls_readiness::model::{Finding, Outcome, Remedy, Scope, Severity};
use serde_json::{Value, json};

use crate::offer::State;
use crate::rules::Rule;
use crate::script;

/// Managers whose files a local install would have to change.
const SHARED_MANAGERS: &[&str] = &["pre-commit", "husky", "simple-git-hooks"];

/// Whether `r` applies to `repo`.
pub fn applies(r: &Rule, repo: &Repo) -> bool {
    let ctx = &repo.context;
    let any_of = |want: &Option<Vec<String>>, have: &[&str]| match want {
        None => true,
        Some(w) if w.is_empty() => !have.is_empty(),
        Some(w) => w.iter().any(|x| have.contains(&x.as_str())),
    };
    let langs: Vec<&str> = ctx.languages.iter().map(|l| l.name.as_str()).collect();
    let scanners: Vec<&str> = ctx.scanners.iter().map(|s| s.tool.as_str()).collect();
    any_of(&r.when.ecosystems, &ctx.ecosystems())
        && any_of(&r.when.scanners, &scanners)
        && (!r.when.signing || repo.git.commit_gpgsign)
        && (!r.when.ci || !repo.ci.is_empty())
        && (!r.when.issues
            || repo
                .forge_remote()
                .and_then(|m| m.issues.as_ref())
                .is_some_and(|i| !i.is_empty()))
        && (r.script.is_some()
            || r.offer.is_some()
            || script::applicable(r, ctx)
                .iter()
                .any(|c| !script::variants(c, ctx).is_empty()))
        && any_of(&r.when.iac, &ctx.iac_kinds())
        && any_of(&r.when.languages, &langs)
        && (!r.when.test_suites || !ctx.test_suites.is_empty())
}

/// Whether hook token `t` is program `p` ("cargo audit" matches "cargo
/// audit" and "cargo audit --deny").
fn is(t: &str, p: &str) -> bool {
    t == p || t.strip_prefix(p).is_some_and(|r| r.starts_with(' '))
}

/// Whether a hook for the rule's event already covers it: it runs the
/// Keleustes hook itself, one of `satisfied_by`, or (for `{tests}`) one of
/// the test suites.
pub fn satisfied(r: &Rule, ctx: &RepoContext) -> bool {
    let name = r.hook_name();
    let tests: Vec<String> = if r.choose.iter().any(|c| c.run.trim() == "{tests}") {
        ctx.test_suites
            .iter()
            .flat_map(|s| kls_scan::ci::commands(&s.command.join(" ")))
            .collect()
    } else {
        Vec::new()
    };
    ctx.hooks.runs(&r.event, |t| {
        t == name || r.satisfied_by.iter().any(|p| is(t, p)) || tests.iter().any(|p| is(t, p))
    })
}

/// What runs on this machine: the commands the script would run here.
pub fn runs_here(r: &Rule, ctx: &RepoContext, f: &Facts) -> Vec<String> {
    let installed = |c: &crate::rules::Choice| c.tool.as_deref().is_none_or(|t| f.has(t));
    let choices = script::applicable(r, ctx);
    let pick = |pred: &dyn Fn(&crate::rules::Choice) -> bool| -> Vec<String> {
        choices
            .iter()
            .filter(|c| pred(c) && installed(c))
            .flat_map(|c| {
                let n = if script::runs_all(c) { usize::MAX } else { 1 };
                script::variants(c, ctx).into_iter().take(n)
            })
            .map(|v| v.run)
            .collect()
    };
    if let Some(x) = pick(&|c| c.exclusive).into_iter().next() {
        return vec![x];
    }
    let normal = pick(&|c| !c.exclusive && !c.fallback);
    if !normal.is_empty() {
        return normal;
    }
    pick(&|c| c.fallback).into_iter().take(1).collect()
}

pub(crate) fn severity(s: &str) -> Severity {
    match s {
        "low" => Severity::Low,
        "medium" => Severity::Medium,
        "high" => Severity::High,
        _ => Severity::Info,
    }
}

/// Whether a local install can put the hook in place without touching
/// tracked files (the `install_hook` fix's own conditions).
pub fn local_install_ok(event: &str, h: &GitHooks) -> bool {
    if h.managers.iter().any(|m| m == "lefthook") {
        return true;
    }
    let owned = h
        .for_event(event)
        .any(|x| SHARED_MANAGERS.contains(&x.source.as_str()));
    let p = h.hooks_path.trim();
    let local_path = p.is_empty() || p == ".git/hooks" || p.starts_with(".git/");
    !owned && local_path
}

/// The files a pull request adds for the hook, when the repository's hook
/// setup takes one without editing an existing config.
pub fn pr_files(r: &Rule, h: &GitHooks, script_text: &str) -> Option<Vec<(String, String)>> {
    let path = format!(".keleustes/hooks/{}.sh", r.hook_name());
    let mut files = vec![(path.clone(), script_text.to_string())];
    if h.managers.is_empty() {
        files.insert(
            0,
            (
                "lefthook.yml".into(),
                format!(
                    "# Git hooks, run by lefthook (https://lefthook.dev): `lefthook install` once per clone.\n{}:\n  commands:\n    {}:\n      run: sh {path}{}\n",
                    r.event,
                    r.hook_name(),
                    kls_scan::hookfix::lefthook_args(&r.event)
                ),
            ),
        );
        return Some(files);
    }
    if h.managers == ["husky"] && h.for_event(&r.event).next().is_none() {
        files.push((format!(".husky/{}", r.event), format!("sh {path} \"$@\"\n")));
        return Some(files);
    }
    None
}

/// How to wire the committed script into the manager the repository uses,
/// when a pull request cannot do it alone.
pub fn snippet(r: &Rule, h: &GitHooks) -> String {
    let path = format!(".keleustes/hooks/{}.sh", r.hook_name());
    if h.managers.iter().any(|m| m == "pre-commit") {
        let stage = match r.event.as_str() {
            "pre-push" => "pre-push",
            "commit-msg" => "commit-msg",
            "post-merge" => "post-merge",
            "post-checkout" => "post-checkout",
            _ => "pre-commit",
        };
        return format!(
            "- repo: local\n  hooks:\n    - id: {name}\n      name: {title}\n      entry: sh {path}\n      language: system\n      pass_filenames: false\n      always_run: true\n      stages: [{stage}]\n",
            name = r.hook_name(),
            title = r.title,
        );
    }
    if h.managers.iter().any(|m| m == "lefthook") {
        return format!(
            "{}:\n  commands:\n    {}:\n      run: sh {path}{}\n",
            r.event,
            r.hook_name(),
            kls_scan::hookfix::lefthook_args(&r.event)
        );
    }
    format!("sh {path} \"$@\"\n")
}

fn pr_title(r: &Rule) -> String {
    format!("Add a {} git hook: {}", r.event, r.title.to_lowercase())
}

fn propose(r: &Rule, remote: &Remote, files: &[(String, String)]) -> Remedy {
    let args = json!({
        "forge": remote.forge,
        "remote": remote.slug(),
        "branch": format!("keleustes/hook-{}", r.id),
        "title": pr_title(r),
        "body": format!(
            "{}\n\nThis adds a `{}` git hook that runs on its own (it needs only the tools it names, and skips with a note when none is installed). Recommended by Keleustes from what this repository is built with.\n\n<!-- keleustes:recommend {} -->",
            r.description.trim(),
            r.event,
            r.id
        ),
        "message": format!("chore(hooks): add the {} {} hook", r.hook_name(), r.event),
        "files": files.iter().map(|(p, c)| json!({ "path": p, "content": c })).collect::<Vec<_>>(),
    });
    let paths: Vec<&str> = files.iter().map(|(p, _)| p.as_str()).collect();
    Remedy::fix(
        format!("Propose it to {} in a pull request", remote.slug()),
        "propose_pr",
        args,
        format!("# opens a pull request adding {}", paths.join(", ")),
    )
}

fn install_tool(id: &str) -> Vec<Remedy> {
    let Some(t) = kls_scan::catalog::by_id(id) else {
        return Vec::new();
    };
    let mut v: Vec<Remedy> = t
        .install
        .iter()
        .map(|(how, cmd)| Remedy::command(format!("Install {} with {how}", t.label), *cmd))
        .collect();
    if !t.docs.is_empty() {
        v.push(Remedy::link(format!("{} install guide", t.label), t.docs));
    }
    v
}

/// One repository against one rule.
pub fn repo_finding(r: &Rule, repo: &Repo, f: &Facts) -> Option<Finding> {
    let ctx = &repo.context;
    if !applies(r, repo) || satisfied(r, ctx) {
        return None;
    }
    let h = &ctx.hooks;
    let existing: Vec<Value> = h
        .for_event(&r.event)
        .map(|x| json!({ "source": x.source, "tokens": x.tokens }))
        .collect();
    let mode = if existing.is_empty() {
        "missing"
    } else {
        "enhance"
    };
    let here = runs_here(r, ctx, f);
    let text = script::generate(r, ctx);
    let name = r.hook_name();

    let mut remedies = Vec::new();
    if here.is_empty()
        && let Some(t) = &r.install
    {
        remedies.extend(install_tool(t));
    }
    if local_install_ok(&r.event, h) {
        remedies.push(Remedy::fix(
            format!("Install the {} hook in this clone", r.event),
            "install_hook",
            json!({
                "repo": repo.path,
                "event": r.event,
                "name": name,
                "script": base64::engine::general_purpose::STANDARD.encode(&text),
            }),
            if here.is_empty() {
                format!("# a {} hook named {name}", r.event)
            } else {
                here.join(" && ")
            },
        ));
    }
    let remote = repo.forge_remote();
    let open_pr = remote.and_then(|m| {
        m.pulls
            .as_ref()?
            .iter()
            .find(|p| p.title == pr_title(r))
            .cloned()
    });
    let wire_with = pr_files(r, h, &text);
    match (&open_pr, remote, &wire_with) {
        (Some(p), _, _) => remedies.push(Remedy::link(
            format!("Review the open pull request #{}", p.number),
            p.url.clone(),
        )),
        (None, Some(m), Some(files)) if m.can_push != Some(false) => {
            remedies.push(propose(r, m, files));
        }
        _ => {}
    }
    let mut title = match mode {
        "missing" => format!("{}: no {} hook yet", r.title, r.event),
        _ => format!("{}: the {} hook does not do this", r.title, r.event),
    };
    if open_pr.is_some() {
        title.push_str(" (pull request open)");
    }
    let mut details = json!({
        "mode": mode,
        "event": r.event,
        "hook": name,
        "description": r.description.trim(),
        "runsHere": here,
        "existing": existing,
        "managers": h.managers,
        "files": script::patterns(r.files, ctx),
        "script": text,
    });
    if let Some(s) = &r.script {
        details["check"] = json!(s);
    }
    if let Some(w) = &r.webhook {
        details["webhook"] = json!({ "event": w.event, "workflow": w.workflow });
    }
    if let Some(p) = &open_pr {
        details["proposed"] = json!(p.url);
    }
    if wire_with.is_none() {
        details["snippet"] = json!(snippet(r, h));
    }
    Some(Finding {
        scope: Scope::repo(
            &format!("{}.{}", crate::FAMILY, r.id),
            &repo.path,
            format!("hook:{}", r.event),
        ),
        severity: severity(&r.severity),
        title,
        details,
        remedies,
    })
}

/// Every rule against every repository with a known context. Linked
/// worktrees share their main clone's hooks and are skipped. `st` is what
/// offers are checked against.
pub fn evaluate(f: &Facts, rules: &[Rule], st: Option<&State>) -> Vec<Outcome> {
    let (offers, rules): (Vec<&Rule>, Vec<&Rule>) = rules.iter().partition(|r| r.offer.is_some());
    let mut out: Vec<Outcome> = offers
        .iter()
        .filter_map(|r| crate::offer::evaluate(r, r.offer.as_ref()?, f, st))
        .collect();
    for repo in f.repos.iter().filter(|r| r.context.known && !r.worktree) {
        for r in &rules {
            if let Some(x) = repo_finding(r, repo, f) {
                out.push(Outcome::Found(x));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests;
