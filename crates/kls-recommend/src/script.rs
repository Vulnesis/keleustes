//! The hook script a rule installs. It stands alone, because teammates who
//! get it through a pull request may not have Keleustes: it filters the
//! changed files itself, runs the first tools that are installed (in the
//! rule's order), says what to install when none is, and tells a local
//! Keleustes about the run when one is on PATH.

use kls_readiness::context::RepoContext;

use crate::rules::{Choice, Files, Rule};

/// The changed files for an event, one per line.
fn changed(event: &str) -> Option<&'static str> {
    Some(match event {
        "pre-commit" => "git diff --cached --name-only --diff-filter=ACMR",
        "pre-push" => {
            "{ git diff --name-only '@{upstream}...HEAD' 2>/dev/null || git diff --name-only HEAD~1 HEAD 2>/dev/null; }"
        }
        "post-merge" => "git diff --name-only ORIG_HEAD HEAD 2>/dev/null",
        // The pre-commit manager gives the two commits in its environment.
        "post-checkout" => {
            "git diff --name-only \"${1:-$PRE_COMMIT_FROM_REF}\" \"${2:-$PRE_COMMIT_TO_REF}\" 2>/dev/null"
        }
        _ => return None,
    })
}

/// File names a regular expression can carry as plain text.
fn plain(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._@+-".contains(c))
}

fn regex_escape(s: &str) -> String {
    s.chars()
        .flat_map(|c| match c {
            '.' | '+' => vec!['\\', c],
            c => vec![c],
        })
        .collect()
}

fn base(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

/// The base-name patterns (extended regex, whole name) a rule's files
/// filter matches for `ctx`; empty when the hook always runs.
pub fn patterns(files: Files, ctx: &RepoContext) -> Vec<String> {
    let mut v: Vec<String> = match files {
        Files::Any => return Vec::new(),
        Files::Manifests => {
            let eco = ctx.ecosystems();
            ctx.manifests
                .iter()
                .filter(|m| eco.contains(&m.ecosystem.as_str()))
                .map(|m| base(&m.path))
                .filter(|n| plain(n))
                .map(regex_escape)
                .collect()
        }
        Files::Iac => {
            let mut v: Vec<String> = ctx
                .iac
                .iter()
                .map(|f| base(&f.path))
                .filter(|n| plain(n))
                .map(regex_escape)
                .collect();
            for k in ctx.iac_kinds() {
                match k {
                    "terraform" => v.extend([r".*\.tf".into(), r".*\.tfvars".into()]),
                    "dockerfile" => v.extend([
                        "Dockerfile.*".into(),
                        "Containerfile.*".into(),
                        r".*\.dockerfile".into(),
                    ]),
                    _ => {}
                }
            }
            v
        }
    };
    v.sort();
    v.dedup();
    v
}

/// Shell-quotes one word.
pub fn q(s: &str) -> String {
    kls_readiness::rules::q(s)
}

/// A command line from argv.
fn argv(a: &[String]) -> String {
    a.iter().map(|x| q(x)).collect::<Vec<_>>().join(" ")
}

/// One way to run a choice: the program checked for, and the command.
#[derive(Clone, Debug, PartialEq)]
pub struct Variant {
    pub program: String,
    pub run: String,
}

/// Whether the variants of `c` are separate jobs that all run (a suite or
/// lockfile each), rather than names for one program.
pub fn runs_all(c: &Choice) -> bool {
    matches!(c.run.trim(), "{tests}" | "{install}")
}

/// The ways to run `c` in `ctx`: one per program name the catalogue knows
/// for its tool (`vulnesis` or `vulnetix`), or one per test suite for
/// `{tests}` and per lockfile for `{install}`.
pub fn variants(c: &Choice, ctx: &RepoContext) -> Vec<Variant> {
    if c.run.trim() == "{tests}" {
        return ctx
            .test_suites
            .iter()
            .filter(|s| !s.command.is_empty())
            .map(|s| Variant {
                program: s.command[0].clone(),
                run: argv(&s.command),
            })
            .collect();
    }
    if c.run.trim() == "{install}" {
        return installs(ctx);
    }
    let first = c.run.split_whitespace().next().unwrap_or("").to_string();
    let rest = c.run.trim_start()[first.len()..].to_string();
    let bins = c
        .tool
        .as_deref()
        .and_then(kls_scan::catalog::by_id)
        .map(|s| s.bins)
        .unwrap_or(&[]);
    let mut v = vec![Variant {
        program: first.clone(),
        run: c.run.trim().to_string(),
    }];
    if bins.contains(&first.as_str()) {
        for b in bins.iter().filter(|b| **b != first) {
            v.push(Variant {
                program: b.to_string(),
                run: format!("{b}{rest}"),
            });
        }
    }
    v
}

/// How each lockfile at the top of the repository installs. Only for
/// package managers that read the repository config the scan found the
/// Package Firewall in: pip and Yarn may not, so they would go around it.
const INSTALLS: &[(&str, &str, &str)] = &[
    ("package-lock.json", "npm", "npm ci"),
    ("pnpm-lock.yaml", "npm", "pnpm install --frozen-lockfile"),
    ("Cargo.lock", "cargo", "cargo fetch --locked"),
    ("Gemfile.lock", "gem", "bundle install"),
];

fn installs(ctx: &RepoContext) -> Vec<Variant> {
    INSTALLS
        .iter()
        .filter(|(lock, eco, _)| {
            ctx.package_firewall.iter().any(|e| e == eco)
                && ctx.manifests.iter().any(|m| m.path == *lock)
        })
        .map(|(_, _, run)| Variant {
            program: run.split(' ').next().unwrap_or_default().to_string(),
            run: (*run).to_string(),
        })
        .collect()
}

/// The choices that apply to `ctx` (by ecosystem), in the rule's order.
pub fn applicable<'a>(r: &'a Rule, ctx: &RepoContext) -> Vec<&'a Choice> {
    let eco = ctx.ecosystems();
    r.choose
        .iter()
        .filter(|c| c.ecosystem.as_deref().is_none_or(|e| eco.contains(&e)))
        .collect()
}

fn block(out: &mut String, vs: &[Variant], set_ran: bool) {
    for (i, v) in vs.iter().enumerate() {
        let kw = if i == 0 { "if" } else { "elif" };
        out.push_str(&format!(
            "  {kw} have {}; then\n    {} || status=$?\n{}",
            q(&v.program),
            v.run,
            if set_ran { "    ran=1\n" } else { "" }
        ));
    }
    if !vs.is_empty() {
        out.push_str("  fi\n");
    }
}

/// The script for `r` in a repository with `ctx`.
pub fn generate(r: &Rule, ctx: &RepoContext) -> String {
    let name = r.hook_name();
    let mut s = format!(
        "#!/bin/sh\n# keleustes: {name} ({event}): {title}\n\
         # Generated by Keleustes from recommendation rule {id}. Edit freely; it\n\
         # runs on its own and needs nothing but the tools it names.\n\
         status=0\nran=0\nhave() {{ command -v \"$1\" >/dev/null 2>&1; }}\n",
        event = r.event,
        title = r.title.replace('\n', " "),
        id = r.id,
    );
    let pats = patterns(r.files, ctx);
    if let (false, Some(list)) = (r.files == Files::Any, changed(&r.event)) {
        if pats.is_empty() {
            // Nothing in this repository can match.
            s.push_str("exit 0\n");
            return s;
        }
        s.push_str(&format!(
            "# Only when one of these changed: {}\n\
             {list} | sed 's#.*/##' | grep -qxE '({})' || exit 0\n",
            pats.join(" "),
            pats.join("|")
        ));
    }
    if r.script.is_some() {
        s.push_str(&format!(
            "(\n{}\n) || status=$?\n{}",
            r.body.trim_end(),
            emit(r)
        ));
        return s;
    }
    let choices = applicable(r, ctx);
    let group = |pred: &dyn Fn(&Choice) -> bool| -> Vec<Vec<Variant>> {
        choices
            .iter()
            .filter(|c| pred(c))
            .flat_map(|c| {
                let v = variants(c, ctx);
                if runs_all(c) {
                    v.into_iter().map(|x| vec![x]).collect()
                } else {
                    vec![v]
                }
            })
            .filter(|v| !v.is_empty())
            .collect()
    };
    let exclusive = group(&|c| c.exclusive);
    let normal = group(&|c| !c.exclusive && !c.fallback);
    let fallback = group(&|c| c.fallback && !c.exclusive);
    if !exclusive.is_empty() {
        s.push_str("if [ \"$ran\" = 0 ]; then\n");
        let all: Vec<Variant> = exclusive.into_iter().flatten().collect();
        block(&mut s, &all, true);
        s.push_str("fi\n");
    }
    if !normal.is_empty() {
        s.push_str("if [ \"$ran\" = 0 ]; then\n");
        for vs in &normal {
            block(&mut s, vs, true);
        }
        s.push_str("fi\n");
    }
    if !fallback.is_empty() {
        s.push_str("if [ \"$ran\" = 0 ]; then\n");
        let all: Vec<Variant> = fallback.into_iter().flatten().collect();
        block(&mut s, &all, true);
        s.push_str("fi\n");
    }
    let hint = r
        .install
        .as_deref()
        .and_then(kls_scan::catalog::by_id)
        .map(|t| format!("; install {} ({})", t.label, t.docs))
        .unwrap_or_default();
    s.push_str(&format!(
        "[ \"$ran\" = 1 ] || echo {} >&2\n",
        q(&format!(
            "keleustes: {name} skipped, nothing installed to run it{hint}"
        ))
    ));
    s.push_str(&emit(r));
    s
}

/// The script's end: tells a local Keleustes, then exits with the result.
fn emit(r: &Rule) -> String {
    format!(
        "if have keleustes; then\n  keleustes hook emit {event} --repo . --rule {id} --status \"$status\" >/dev/null 2>&1 || true\nfi\nexit $status\n",
        event = r.event,
        id = r.id,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use kls_readiness::context::{Manifest, TestSuite};

    fn ctx() -> RepoContext {
        RepoContext {
            known: true,
            manifests: vec![
                Manifest {
                    path: "web/package.json".into(),
                    kind: "package.json".into(),
                    ecosystem: "npm".into(),
                    lock: false,
                },
                Manifest {
                    path: "web/package-lock.json".into(),
                    kind: "package-lock.json".into(),
                    ecosystem: "npm".into(),
                    lock: true,
                },
                Manifest {
                    path: ".github/workflows/ci.yml".into(),
                    kind: "workflow".into(),
                    ecosystem: "github-actions".into(),
                    lock: false,
                },
                Manifest {
                    path: "bad name;rm.txt".into(),
                    kind: "x".into(),
                    ecosystem: "npm".into(),
                    lock: false,
                },
            ],
            test_suites: vec![TestSuite {
                name: "npm".into(),
                command: vec!["npm".into(), "test".into()],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn rule(id: &str) -> Rule {
        crate::rules::merge(&[], &[])
            .0
            .into_iter()
            .find(|r| r.id == id)
            .unwrap()
    }

    #[test]
    fn manifest_patterns_are_the_repositorys_own_names() {
        let p = patterns(Files::Manifests, &ctx());
        assert_eq!(p, vec![r"package-lock\.json", r"package\.json"]);
        assert!(patterns(Files::Any, &ctx()).is_empty());
    }

    #[test]
    fn the_script_is_standalone_and_ordered() {
        let s = generate(&rule("sca-on-manifest"), &ctx());
        assert!(kls_scan::hookfix::valid_script(&s), "{s}");
        assert!(s.contains("grep -qxE '(package-lock\\.json|package\\.json)'"));
        // Vulnesis under either name first, then the npm audit; no pip-audit
        // for a repository without Python.
        let v = s.find("have vulnesis").unwrap();
        let x = s.find("have vulnetix").unwrap();
        let n = s.find("have npm").unwrap();
        assert!(v < x && x < n);
        assert!(!s.contains("pip-audit"));
        assert!(s.contains("osv-scanner"));
        assert!(s.contains("keleustes hook emit pre-commit --repo . --rule sca-on-manifest"));
        assert_eq!(
            kls_scan::context::hooks::marks(&s),
            vec!["keleustes-sca-on-manifest"]
        );
        let t = generate(&rule("tests-pre-push"), &ctx());
        assert!(t.contains("have npm; then\n    npm test || status=$?"));
    }

    #[test]
    fn every_suite_and_lockfile_runs() {
        let mut c = ctx();
        c.test_suites.push(TestSuite {
            name: "cargo".into(),
            command: vec!["cargo".into(), "test".into()],
            ..Default::default()
        });
        let t = generate(&rule("tests-pre-push"), &c);
        assert!(t.contains("  if have npm; then"), "{t}");
        assert!(t.contains("  if have cargo; then"), "{t}");

        // A lockfile below the top, or an ecosystem the firewall does not
        // serve, is not installed.
        for (path, eco) in [("package-lock.json", "npm"), ("Cargo.lock", "cargo")] {
            c.manifests.push(Manifest {
                path: path.into(),
                kind: path.into(),
                ecosystem: eco.into(),
                lock: true,
            });
        }
        let r = rule("update-post-merge");
        assert!(variants(&r.choose[0], &c).is_empty());
        c.package_firewall = vec!["npm".into()];
        let t = generate(&r, &c);
        assert!(t.contains("npm ci || status=$?"), "{t}");
        assert!(!t.contains("cargo fetch"), "{t}");
    }

    #[test]
    fn container_files_match_under_any_suffix() {
        let c = RepoContext {
            iac: vec![kls_readiness::context::IacFile {
                kind: "dockerfile".into(),
                path: "Dockerfile".into(),
            }],
            ..Default::default()
        };
        assert!(patterns(Files::Iac, &c).contains(&"Dockerfile.*".to_string()));
    }

    #[cfg(unix)]
    #[test]
    fn the_script_runs_and_skips_cleanly() {
        let d = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(d.path())
                .output()
                .unwrap()
        };
        run(&["init", "-q"]);
        std::fs::write(d.path().join("README"), "x").unwrap();
        run(&["add", "README"]);
        let script = d.path().join("hook.sh");
        std::fs::write(&script, generate(&rule("sca-on-manifest"), &ctx())).unwrap();
        // No manifest staged: exits 0 before running anything.
        let out = std::process::Command::new("sh")
            .arg(&script)
            .current_dir(d.path())
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        assert!(out.status.success());
        assert!(
            out.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
