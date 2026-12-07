use super::*;
use kls_readiness::context::{Hook, Language, Manifest, TestSuite};
use kls_readiness::facts::{Item, Tool};

fn rules() -> Vec<Rule> {
    crate::rules::load(None).0
}

fn npm_repo() -> Repo {
    Repo {
        path: "~/src/app".into(),
        branch: "main".into(),
        remotes: vec![Remote {
            name: "origin".into(),
            host: "github.com".into(),
            owner: "acme".into(),
            repo: "app".into(),
            forge: "github".into(),
            pulls: Some(Vec::new()),
            ..Default::default()
        }],
        context: RepoContext {
            known: true,
            languages: vec![Language {
                name: "javascript".into(),
                files: 10,
            }],
            manifests: vec![Manifest {
                path: "package.json".into(),
                kind: "package.json".into(),
                ecosystem: "npm".into(),
                lock: false,
            }],
            ..Default::default()
        },
        ..Default::default()
    }
}

fn facts(tools: &[&str], repo: Repo) -> Facts {
    Facts {
        machine_key: "m1".into(),
        local: true,
        tools: tools
            .iter()
            .map(|t| Tool {
                name: t.to_string(),
                ..Default::default()
            })
            .collect(),
        repos: vec![repo],
        ..Default::default()
    }
}

fn found(f: &Facts) -> Vec<Finding> {
    let st = State::default();
    evaluate(f, &rules(), Some(&st))
        .into_iter()
        .map(|o| match o {
            Outcome::Found(x) => x,
            Outcome::Unknown(s) => panic!("unknown {s:?}"),
        })
        .collect()
}

fn one<'a>(v: &'a [Finding], rule: &str) -> Option<&'a Finding> {
    v.iter()
        .find(|x| x.scope.rule == format!("recommend.{rule}"))
}

fn fixes(x: &Finding) -> Vec<&str> {
    x.remedies
        .iter()
        .map(|r| r.fix.as_str())
        .filter(|f| !f.is_empty())
        .collect()
}

#[test]
fn vulnesis_is_chosen_alone_when_installed() {
    let v = found(&facts(&["vulnesis", "node"], npm_repo()));
    let sca = one(&v, "sca-on-manifest").expect("sca");
    assert_eq!(sca.details["mode"], "missing");
    assert_eq!(
        sca.details["runsHere"],
        json!(["vulnesis sca --path . --fail-on high,malware --quiet"])
    );
    assert_eq!(sca.scope.subject, "hook:pre-commit");
    assert_eq!(sca.severity, Severity::Low);
    // No hook manager: both a local install and a pull request with a
    // lefthook config.
    assert_eq!(fixes(sca), vec!["install_hook", "propose_pr"]);
    let pr = &sca
        .remedies
        .iter()
        .find(|r| r.fix == "propose_pr")
        .unwrap()
        .args;
    assert_eq!(pr["remote"], "github.com/acme/app");
    assert_eq!(pr["files"][0]["path"], "lefthook.yml");
    assert_eq!(
        pr["files"][1]["path"],
        ".keleustes/hooks/keleustes-sca-on-manifest.sh"
    );
    // No IaC, no test suite: those rules stay quiet.
    assert!(one(&v, "iac-on-change").is_none());
    assert!(one(&v, "tests-pre-push").is_none());
}

#[test]
fn the_ecosystem_audit_without_vulnesis_and_an_install_when_nothing_runs() {
    let v = found(&facts(&["node"], npm_repo()));
    let sca = one(&v, "sca-on-manifest").unwrap();
    assert_eq!(
        sca.details["runsHere"],
        json!(["npm audit --audit-level=high"])
    );
    assert!(
        sca.remedies
            .iter()
            .all(|r| !r.label.starts_with("Install Vulnesis"))
    );

    let v = found(&facts(&[], npm_repo()));
    let sca = one(&v, "sca-on-manifest").unwrap();
    assert_eq!(sca.details["runsHere"], json!([]));
    assert!(
        sca.remedies[0].label.starts_with("Install Vulnesis CLI"),
        "{:?}",
        sca.remedies[0]
    );
    // The hook is still offered: it skips with a note until a tool is there.
    assert!(fixes(sca).contains(&"install_hook"));
}

#[test]
fn an_existing_hook_is_enhanced_and_a_shared_manager_blocks_local_installs() {
    let mut repo = npm_repo();
    repo.context.hooks = GitHooks {
        managers: vec!["husky".into()],
        hooks: vec![Hook {
            event: "pre-commit".into(),
            source: "husky".into(),
            tokens: vec!["npx eslint".into()],
        }],
        ..Default::default()
    };
    let v = found(&facts(&["vulnesis"], repo));
    let sca = one(&v, "sca-on-manifest").unwrap();
    assert_eq!(sca.details["mode"], "enhance");
    assert!(sca.title.contains("does not do this"));
    // Husky owns pre-commit: no local install, and no pull request that
    // would have to edit .husky/pre-commit; the snippet says what to add.
    assert!(fixes(sca).is_empty(), "{:?}", fixes(sca));
    assert_eq!(
        sca.details["snippet"],
        "sh .keleustes/hooks/keleustes-sca-on-manifest.sh \"$@\"\n"
    );
    // husky has no pre-push hook: the pull request adds one.
    let mut repo = npm_repo();
    repo.context.hooks.managers = vec!["husky".into()];
    repo.context.test_suites = vec![TestSuite {
        name: "npm".into(),
        command: vec!["npm".into(), "test".into()],
        ..Default::default()
    }];
    let v = found(&facts(&[], repo));
    let t = one(&v, "tests-pre-push").unwrap();
    let pr = &t
        .remedies
        .iter()
        .find(|r| r.fix == "propose_pr")
        .unwrap()
        .args;
    assert_eq!(pr["files"][1]["path"], ".husky/pre-push");
}

#[test]
fn covered_events_raise_nothing() {
    let mut repo = npm_repo();
    repo.context.hooks.hooks = vec![
        Hook {
            event: "pre-commit".into(),
            source: "pre-commit".into(),
            tokens: vec!["gitleaks".into()],
        },
        Hook {
            event: "pre-commit".into(),
            source: "git".into(),
            tokens: vec!["keleustes-sca-on-manifest".into()],
        },
    ];
    repo.context.hooks.managers = vec!["pre-commit".into()];
    let v = found(&facts(&["vulnesis"], repo));
    assert!(one(&v, "secrets-pre-commit").is_none());
    assert!(one(&v, "sca-on-manifest").is_none());
    // The pre-commit framework gets a snippet for the post-merge check.
    let pm = one(&v, "sca-post-merge").unwrap();
    assert!(
        pm.details["snippet"]
            .as_str()
            .unwrap()
            .contains("stages: [post-merge]")
    );
    assert!(fixes(pm).contains(&"install_hook"));
}

#[test]
fn an_open_pull_request_is_linked_not_proposed_again() {
    let mut repo = npm_repo();
    repo.remotes[0].pulls = Some(vec![Item {
        number: 12,
        title: "Add a pre-commit git hook: check dependencies when a manifest changes".into(),
        url: "https://github.com/acme/app/pull/12".into(),
        ..Default::default()
    }]);
    let v = found(&facts(&["vulnesis"], repo));
    let sca = one(&v, "sca-on-manifest").unwrap();
    assert!(sca.title.ends_with("(pull request open)"));
    assert_eq!(
        sca.details["proposed"],
        "https://github.com/acme/app/pull/12"
    );
    assert!(!fixes(sca).contains(&"propose_pr"));
    assert!(sca.remedies.iter().any(|r| r.url.ends_with("/pull/12")));
}

#[test]
fn worktrees_and_unknown_contexts_are_skipped() {
    let mut repo = npm_repo();
    repo.worktree = true;
    assert!(found(&facts(&["vulnesis"], repo)).is_empty());
    let mut repo = npm_repo();
    repo.context.known = false;
    assert!(found(&facts(&["vulnesis"], repo)).is_empty());
}

#[test]
fn a_tracked_hooks_path_rules_out_a_local_install() {
    let mut h = GitHooks {
        hooks_path: ".githooks".into(),
        ..Default::default()
    };
    assert!(!local_install_ok("pre-commit", &h));
    h.hooks_path = ".git/hooks".into();
    assert!(local_install_ok("pre-commit", &h));
    h.managers = vec!["lefthook".into()];
    h.hooks_path = ".githooks".into();
    assert!(local_install_ok("pre-commit", &h));
}

#[test]
fn registered_rules_run_with_the_readiness_rules() {
    let d = tempfile::tempdir().unwrap();
    crate::register(d.path());
    assert!(kls_readiness::rules::evaluated("recommend.sca-on-manifest"));
    assert!(!kls_readiness::rules::evaluated("recommendx.sca"));
    let f = facts(&["vulnesis"], npm_repo());
    let all = kls_readiness::rules::evaluate(
        &f,
        &kls_readiness::lookups::Lookups::default(),
        &Default::default(),
    );
    assert!(all.iter().any(|o| matches!(o,
        Outcome::Found(x) if x.scope.rule == "recommend.sca-on-manifest")));
}

#[test]
fn signing_and_vex_rules_wait_for_their_conditions() {
    let mut repo = npm_repo();
    let v = found(&facts(&["vulnesis"], repo.clone()));
    for id in [
        "signed-commit-msg",
        "signed-pre-push",
        "vex-pre-push",
        "update-post-merge",
    ] {
        assert!(one(&v, id).is_none(), "{id}");
    }
    assert!(one(&v, "sca-post-checkout").is_some());

    repo.git.commit_gpgsign = true;
    repo.context.package_firewall = vec!["npm".into()];
    repo.context.manifests.push(Manifest {
        path: "package-lock.json".into(),
        kind: "package-lock.json".into(),
        ecosystem: "npm".into(),
        lock: true,
    });
    repo.context.scanners = vec![kls_readiness::context::ScannerConfig {
        tool: "vulnesis".into(),
        path: ".vulnesis".into(),
    }];
    let v = found(&facts(&["vulnesis"], repo.clone()));
    let msg = one(&v, "signed-commit-msg").expect("signing is on");
    assert_eq!(fixes(msg), ["install_hook", "propose_pr"]);
    assert_eq!(msg.details["check"], "signed-message");
    // lefthook hands a command the message file only when it is asked to.
    let files = msg.remedies.iter().find(|r| r.fix == "propose_pr").unwrap();
    assert!(
        files.args["files"][0]["content"]
            .as_str()
            .unwrap()
            .contains("run: sh .keleustes/hooks/keleustes-signed-commit-msg.sh {1}\n")
    );
    assert!(one(&v, "signed-pre-push").is_some());
    assert!(one(&v, "vex-pre-push").is_some());
    assert_eq!(
        one(&v, "update-post-merge").unwrap().details["runsHere"],
        json!(["npm ci"])
    );

    // The installed hook closes it.
    repo.context.hooks.hooks = vec![Hook {
        event: "pre-push".into(),
        source: "git".into(),
        tokens: vec!["keleustes-vex-pre-push".into()],
    }];
    assert!(one(&found(&facts(&[], repo)), "vex-pre-push").is_none());
}
