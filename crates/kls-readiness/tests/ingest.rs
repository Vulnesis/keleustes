//! Reports through ingest into a real store: the action lifecycle, the
//! machine snapshot over time (removed and returning repositories, partial
//! reports), stale generations, and one owner per machine.

use kls_core::Core;
use kls_readiness::lookups::Lookups;
use kls_readiness::{Reporter, ingest, ingest::IngestOpts};
use kls_scan::pb;
use kls_store::readiness::ReadinessActionQuery;

async fn core() -> (Core, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    (Core::open(dir.path(), None).await.unwrap(), dir)
}

fn repo(path: &str, ci: &[&str]) -> pb::ReadinessRepo {
    pb::ReadinessRepo {
        path: path.into(),
        branch: "main".into(),
        remotes: vec![kls_scan::git::remote(
            "origin",
            &format!("https://github.com/x/{}.git", path.trim_start_matches("~/")),
        )],
        git: Some(pb::ReadinessGitConfig {
            user_name: "Ada".into(),
            user_email: "ada@x.com".into(),
            ..Default::default()
        }),
        ci: if ci.is_empty() {
            vec![]
        } else {
            vec![pb::ReadinessCiFile {
                path: ".github/workflows/ci.yml".into(),
                system: "github-actions".into(),
                tokens: ci.iter().map(|s| s.to_string()).collect(),
            }]
        },
        ..Default::default()
    }
}

fn report(
    key: &str,
    repos: Vec<pb::ReadinessRepo>,
    tools: &[&str],
    complete: bool,
) -> pb::ReadinessReport {
    pb::ReadinessReport {
        machine: Some(pb::ReadinessMachine {
            key: key.into(),
            hostname: "box".into(),
            os: "linux".into(),
            reporter: "keleustes-main".into(),
            ..Default::default()
        }),
        scope: Some(pb::ReadinessScope {
            roots: vec!["~".into()],
            complete,
            ..Default::default()
        }),
        repos,
        tools: tools
            .iter()
            .map(|t| pb::ReadinessTool {
                name: t.to_string(),
                ..Default::default()
            })
            .collect(),
        forge_clis: vec![pb::ReadinessForgeCli {
            cli: "gh".into(),
            host: "github.com".into(),
            signed_in: true,
            ..Default::default()
        }],
        keys: vec![],
        machine_context: None,
        git_global: Some(pb::ReadinessGitConfig {
            user_name: "Ada".into(),
            user_email: "ada@x.com".into(),
            ..Default::default()
        }),
    }
}

fn main_reporter() -> Reporter {
    Reporter {
        id: "keleustes@test".into(),
        kind: "keleustes-main".into(),
        local: true,
    }
}

/// Lookups where the signed-in account may push to every test repository.
fn opts() -> IngestOpts {
    let mut l = Lookups::default();
    for r in ["a", "b", "c"] {
        l.remotes.insert(
            format!("github.com/x/{r}"),
            kls_readiness::lookups::RemoteLookup {
                can_push: Some(true),
                ..Default::default()
            },
        );
    }
    IngestOpts {
        trigger: "test".into(),
        lookups: Some(l),
        lookup_only: None,
    }
}

async fn open_rules(core: &Core, key: &str) -> Vec<String> {
    let mut v: Vec<String> = core
        .store()
        .readiness_actions(&ReadinessActionQuery {
            states: vec!["open".into()],
            machine_key: Some(key.into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .iter()
        .map(|a| format!("{}|{}|{}", a.rule_id, a.repo_path, a.subject))
        .collect();
    v.sort();
    v
}

#[tokio::test]
async fn lifecycle_over_reports() {
    let (core, _d) = core().await;
    let who = main_reporter();
    let mut bus = core.subscribe();

    // First report: semgrep missing, signing off, SLSA below target.
    let r1 = report(
        "m1",
        vec![
            repo("~/a", &["uses:returntocorp/semgrep-action"]),
            repo("~/b", &[]),
        ],
        &[],
        true,
    );
    let got = ingest(&core, &r1, &who, opts()).await.unwrap();
    assert!(got.owner);
    assert_eq!(got.generation, 1);
    let open = open_rules(&core, "m1").await;
    assert!(
        open.contains(&"tools.missing||tool:semgrep".to_string()),
        "{open:?}"
    );
    assert!(
        open.contains(&"signing.off||global".to_string()),
        "{open:?}"
    );
    assert!(
        open.contains(&"slsa.level||github.com/x/a".to_string()),
        "{open:?}"
    );
    assert_eq!(got.counts.new as usize, open.len());
    let ev = bus.recv().await.unwrap();
    assert!(
        ev.kind == kls_readiness::kinds::RUN_FINISHED || ev.kind.starts_with("audit."),
        "{}",
        ev.kind
    );

    // Same facts again: nothing new, nothing resolved.
    let got = ingest(&core, &r1, &who, opts()).await.unwrap();
    assert_eq!(
        (got.counts.new, got.counts.reopened, got.counts.resolved),
        (0, 0, 0)
    );
    assert_eq!(got.generation, 2);

    // semgrep installed: its action is done by the scan.
    let r2 = report(
        "m1",
        vec![
            repo("~/a", &["uses:returntocorp/semgrep-action"]),
            repo("~/b", &[]),
        ],
        &["semgrep"],
        true,
    );
    let got = ingest(&core, &r2, &who, opts()).await.unwrap();
    assert_eq!(got.counts.resolved, 1);
    assert!(
        !open_rules(&core, "m1")
            .await
            .contains(&"tools.missing||tool:semgrep".to_string())
    );

    // semgrep gone again: reopened, not new.
    let got = ingest(&core, &r1, &who, opts()).await.unwrap();
    assert_eq!((got.counts.new, got.counts.reopened), (0, 1));

    // ~/b deleted from disk: a complete report retires it and closes its
    // actions as gone.
    let r3 = report(
        "m1",
        vec![repo("~/a", &["uses:returntocorp/semgrep-action"])],
        &[],
        true,
    );
    let got = ingest(&core, &r3, &who, opts()).await.unwrap();
    assert!(got.counts.gone >= 1, "{:?}", got.counts);
    let repos = core.store().readiness_repos("m1", false).await.unwrap();
    assert_eq!(
        repos.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
        vec!["~/a"]
    );
    assert!(
        !open_rules(&core, "m1")
            .await
            .iter()
            .any(|a| a.contains("~/b"))
    );

    // A partial report (one repo rescanned) never retires the others.
    let r4 = report("m1", vec![repo("~/a", &[]), repo("~/c", &[])], &[], true);
    ingest(&core, &r4, &who, opts()).await.unwrap();
    let mut partial = report("m1", vec![repo("~/a", &[])], &[], false);
    partial.scope.as_mut().unwrap().only_repos = vec!["~/a".into()];
    ingest(&core, &partial, &who, opts()).await.unwrap();
    let repos = core.store().readiness_repos("m1", false).await.unwrap();
    assert_eq!(
        repos.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
        vec!["~/a", "~/c"]
    );

    // ~/b comes back: un-retired.
    let r5 = report(
        "m1",
        vec![repo("~/a", &[]), repo("~/b", &[]), repo("~/c", &[])],
        &[],
        true,
    );
    ingest(&core, &r5, &who, opts()).await.unwrap();
    assert_eq!(
        core.store()
            .readiness_repos("m1", false)
            .await
            .unwrap()
            .len(),
        3
    );

    // Every run is in the ledger.
    let runs = core.store().readiness_runs(50).await.unwrap();
    assert!(runs.len() >= 7);
}

#[tokio::test]
async fn stale_generations_are_ignored() {
    let (core, _d) = core().await;
    let node = Reporter {
        id: "node-1".into(),
        kind: "keleustes-satellite".into(),
        local: false,
    };
    let mut r = report("m2", vec![repo("~/a", &[])], &[], true);
    r.scope.as_mut().unwrap().generation = 5;
    assert!(!ingest(&core, &r, &node, opts()).await.unwrap().stale);
    r.scope.as_mut().unwrap().generation = 4;
    let got = ingest(&core, &r, &node, opts()).await.unwrap();
    assert!(got.stale);
    assert_eq!(got.generation, 5);
}

#[tokio::test]
async fn one_owner_per_machine() {
    let (core, _d) = core().await;
    let belai = Reporter {
        id: "node-belai".into(),
        kind: "belai".into(),
        local: false,
    };
    let sat = Reporter {
        id: "node-sat".into(),
        kind: "keleustes-satellite".into(),
        local: false,
    };
    // belai alone owns the machine.
    let r = report("m3", vec![repo("~/a", &[])], &[], true);
    assert!(ingest(&core, &r, &belai, opts()).await.unwrap().owner);
    // A satellite on the same machine takes over; belai stands down.
    assert!(ingest(&core, &r, &sat, opts()).await.unwrap().owner);
    let got = ingest(&core, &r, &belai, opts()).await.unwrap();
    assert!(!got.owner);
    let host = core.store().readiness_host("m3").await.unwrap().unwrap();
    assert_eq!(host.owner_reporter, "node-sat");
}

#[tokio::test]
async fn dismissed_actions_stay_dismissed() {
    let (core, _d) = core().await;
    let who = main_reporter();
    let r = report(
        "m4",
        vec![repo("~/a", &["uses:returntocorp/semgrep-action"])],
        &[],
        true,
    );
    ingest(&core, &r, &who, opts()).await.unwrap();
    let a = core
        .store()
        .readiness_actions(&ReadinessActionQuery {
            machine_key: Some("m4".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.rule_id == "tools.missing")
        .unwrap();
    kls_readiness::set_dismissed(&core, &a.id, true, "ada")
        .await
        .unwrap();
    let got = ingest(&core, &r, &who, opts()).await.unwrap();
    assert_eq!((got.counts.new, got.counts.reopened), (0, 0));
    let a = core.store().readiness_action(&a.id).await.unwrap().unwrap();
    assert_eq!(a.state, "dismissed");
    kls_readiness::set_dismissed(&core, &a.id, false, "ada")
        .await
        .unwrap();
    assert_eq!(
        core.store()
            .readiness_action(&a.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "open"
    );
}

/// Repository and machine context are stored with the snapshot, and a
/// reporter that sends none (an older belai) keeps what was stored.
#[tokio::test]
async fn context_is_stored_and_kept_from_older_reporters() {
    let (core, _d) = core().await;
    let who = main_reporter();
    let mut with = repo("~/a", &[]);
    with.context = Some(pb::ReadinessRepoContext {
        manifests: vec![pb::ReadinessManifest {
            path: "package.json".into(),
            r#type: "package.json".into(),
            ecosystem: "npm".into(),
            lock: false,
        }],
        hooks: Some(pb::ReadinessGitHooks {
            managers: vec!["lefthook".into()],
            hooks: vec![pb::ReadinessHook {
                event: "pre-commit".into(),
                source: "lefthook".into(),
                tokens: vec!["vulnesis".into()],
            }],
            ..Default::default()
        }),
        ..Default::default()
    });
    let mut r1 = report("m1", vec![with], &[], true);
    r1.machine_context = Some(pb::ReadinessMachineContext {
        package_firewall: vec!["npm".into()],
        ..Default::default()
    });
    ingest(&core, &r1, &who, opts()).await.unwrap();

    let check = |rows: Vec<kls_store::readiness::ReadinessRepoRow>| {
        let a = ingest::repo_from_row(&rows[0]);
        assert!(a.context.known);
        assert_eq!(a.context.ecosystems(), vec!["npm"]);
        assert!(a.context.hooks.runs("pre-commit", |t| t == "vulnesis"));
    };
    check(core.store().readiness_repos("m1", false).await.unwrap());

    // The same repository from a reporter without context support.
    let r2 = report("m1", vec![repo("~/a", &[])], &[], true);
    ingest(&core, &r2, &who, opts()).await.unwrap();
    check(core.store().readiness_repos("m1", false).await.unwrap());
    let host = core.store().readiness_host("m1").await.unwrap().unwrap();
    let m: kls_readiness::context::MachineContext =
        serde_json::from_str(&host.machine_json).unwrap();
    assert_eq!(m.package_firewall, vec!["npm"]);
}

/// Webhooks stay until looked up again; products come from the machine's
/// belai host, whichever reporter owns the machine.
#[tokio::test]
async fn webhooks_and_products_are_facts() {
    use kls_core::hosts::{Inventory, ProductStatus, Toggle, report_inventory};
    let (core, _d) = core().await;
    core.store()
        .insert_node("n1", "build-01", &Default::default(), "serial", "tok")
        .await
        .unwrap();
    let part = |id: &str, on| Toggle {
        id: id.into(),
        on,
        ..Default::default()
    };
    let inv = Inventory {
        products: vec![ProductStatus {
            product: "package_firewall".into(),
            state: "active".into(),
            parts: vec![part("npm", true), part("pypi", false)],
            ..Default::default()
        }],
        ..Default::default()
    };
    report_inventory(&core, "n1", &inv).await.unwrap();
    let belai = Reporter {
        id: "n1".into(),
        kind: "belai".into(),
        local: false,
    };
    let rep = report("m1", vec![repo("~/a", &[])], &[], true);
    ingest(&core, &rep, &belai, opts()).await.unwrap();

    let mut o = opts();
    let l = o.lookups.as_mut().unwrap();
    l.remotes.get_mut("github.com/x/a").unwrap().webhooks =
        Some(vec![kls_forge::ingress::reconcile::Existing {
            host: "ci.example".into(),
            ..Default::default()
        }]);
    ingest(&core, &rep, &main_reporter(), o).await.unwrap();
    ingest(&core, &rep, &main_reporter(), opts()).await.unwrap();

    let rows = core.store().readiness_repos("m1", false).await.unwrap();
    let hooks = ingest::repo_from_row(&rows[0]).remotes[0].webhooks.clone();
    assert_eq!(hooks.unwrap()[0].host, "ci.example");
    let host = core.store().readiness_host("m1").await.unwrap().unwrap();
    assert_eq!(host.owner_reporter, main_reporter().id);
    let m: kls_readiness::context::MachineContext =
        serde_json::from_str(&host.machine_json).unwrap();
    assert_eq!(m.products.len(), 1);
    assert_eq!(m.products[0].on, ["npm"]);
}
