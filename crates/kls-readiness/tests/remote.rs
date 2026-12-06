//! Reports from other machines (`Host.Readiness`): one owner per machine
//! among broker, belai and a satellite; digest heartbeats; rescans handed
//! out through the ack and answered by id; a revoked owner archives the
//! machine.

use kls_core::Core;
use kls_readiness::remote::receive;
use kls_scan::pb;

async fn core() -> (Core, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    (Core::open(dir.path(), None).await.unwrap(), dir)
}

/// A repository without remotes: no forge lookups (no network in tests).
fn repo(path: &str) -> pb::ReadinessRepo {
    pb::ReadinessRepo {
        path: path.into(),
        branch: "main".into(),
        ..Default::default()
    }
}

fn full(key: &str, generation: u64, repos: &[&str]) -> pb::ReadinessReport {
    let mut r = pb::ReadinessReport {
        machine: Some(pb::ReadinessMachine {
            key: key.into(),
            hostname: "build-2".into(),
            os: "linux".into(),
            ..Default::default()
        }),
        repos: repos.iter().map(|p| repo(p)).collect(),
        ..Default::default()
    };
    r.scope = Some(pb::ReadinessScope {
        roots: vec!["~".into()],
        complete: true,
        generation,
        digest: kls_scan::digest(&r),
        ..Default::default()
    });
    r
}

fn beat(key: &str, digest: &str) -> pb::ReadinessReport {
    pb::ReadinessReport {
        machine: Some(pb::ReadinessMachine {
            key: key.into(),
            ..Default::default()
        }),
        scope: Some(pb::ReadinessScope {
            digest: digest.into(),
            digest_only: true,
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[tokio::test]
async fn one_owner_heartbeats_and_rescans() {
    let (core, _d) = core().await;
    let key = "m-remote";

    // The broker's first heartbeat: no facts yet, so main wants a full one.
    let ack = receive(&core, beat(key, ""), "broker-1", "broker")
        .await
        .unwrap();
    assert!(ack.owner);
    assert_eq!(ack.want, "full");
    assert!(ack.config.is_some() && ack.heartbeat_s > 0);

    // Its full report is taken in; heartbeats with that digest are current.
    let r = full(key, 10, &["~/a", "~/b"]);
    let digest = r.scope.as_ref().unwrap().digest.clone();
    let ack = receive(&core, r, "broker-1", "broker").await.unwrap();
    assert!(ack.owner);
    assert_eq!(ack.accepted_generation, 10);
    assert_eq!(
        core.store()
            .readiness_repos(key, false)
            .await
            .unwrap()
            .len(),
        2
    );
    let ack = receive(&core, beat(key, &digest), "broker-1", "broker")
        .await
        .unwrap();
    assert_eq!(ack.want, "digest");
    // A different digest: main asks for a full report.
    let ack = receive(&core, beat(key, "stale"), "broker-1", "broker")
        .await
        .unwrap();
    assert_eq!(ack.want, "full");

    // belai on the same machine: lower priority, told to stay idle.
    let ack = receive(&core, beat(key, ""), "node-1", "node")
        .await
        .unwrap();
    assert!(!ack.owner);
    assert_eq!(ack.want, "none");
    let ack = receive(&core, full(key, 5, &["~/x"]), "node-1", "node")
        .await
        .unwrap();
    assert!(!ack.owner);
    assert_eq!(
        core.store()
            .readiness_repos(key, false)
            .await
            .unwrap()
            .len(),
        2,
        "belai's report is not used"
    );

    // A rescan asked for on main reaches the owner with its next heartbeat.
    kls_readiness::request_rescan(&core, key, &["~/a".into()], false, "check")
        .await
        .unwrap();
    let ack = receive(&core, beat(key, "x"), "node-1", "node")
        .await
        .unwrap();
    assert!(ack.rescans.is_empty(), "only the owner gets rescans");
    let ack = receive(&core, beat(key, &digest), "broker-1", "broker")
        .await
        .unwrap();
    assert_eq!(ack.rescans.len(), 1);
    assert_eq!(ack.rescans[0].repos, vec!["~/a".to_string()]);
    let id = ack.rescans[0].id.clone();
    // Handed out once.
    let again = receive(&core, beat(key, &digest), "broker-1", "broker")
        .await
        .unwrap();
    assert!(again.rescans.is_empty());
    // The answer closes it.
    let mut answer = full(key, 11, &["~/a"]);
    let sc = answer.scope.as_mut().unwrap();
    sc.only_repos = vec!["~/a".into()];
    sc.complete = false;
    sc.answers = vec![id.clone()];
    receive(&core, answer, "broker-1", "broker").await.unwrap();
    assert_eq!(
        core.store()
            .readiness_request_by_id(&id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "done"
    );
    // A partial answer retires nothing.
    assert_eq!(
        core.store()
            .readiness_repos(key, false)
            .await
            .unwrap()
            .len(),
        2
    );

    // A fix for this machine goes out with the next heartbeat, arguments
    // and all, and its result comes back on the request.
    let t = kls_readiness::Target {
        repos: vec![],
        machine_only: true,
    };
    let fix = serde_json::json!({ "fix": "git_config", "args": { "scope": "global", "key": "commit.gpgsign", "value": "true" } });
    let req = kls_readiness::queue_request(&core, key, &t, Some(fix), "a1")
        .await
        .unwrap();
    let ack = receive(&core, beat(key, &digest), "broker-1", "broker")
        .await
        .unwrap();
    assert_eq!(ack.rescans.len(), 1);
    assert_eq!(ack.rescans[0].fix, "git_config");
    assert!(ack.rescans[0].machine_only);
    let args: serde_json::Value = serde_json::from_str(&ack.rescans[0].fix_args_json).unwrap();
    assert_eq!(args["key"], "commit.gpgsign");
    let mut answer = full(key, 12, &[]);
    let sc = answer.scope.as_mut().unwrap();
    sc.complete = false;
    sc.answers = vec![req.clone()];
    sc.fix_results = vec![pb::ReadinessFixResult {
        id: req.clone(),
        ok: false,
        output: "git is not installed".into(),
    }];
    receive(&core, answer, "broker-1", "broker").await.unwrap();
    let r = kls_readiness::wait_request(&core, &req, std::time::Duration::from_secs(1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (r.state.as_str(), r.result.as_str()),
        ("failed", "git is not installed")
    );

    // A satellite Keleustes outranks the broker.
    let ack = receive(&core, full(key, 1, &["~/a"]), "sat-1", "keleustes")
        .await
        .unwrap();
    assert!(ack.owner);
    let ack = receive(&core, beat(key, &digest), "broker-1", "broker")
        .await
        .unwrap();
    assert!(!ack.owner);
    assert_eq!(ack.want, "none");
    let host = core.store().readiness_host(key).await.unwrap().unwrap();
    assert_eq!(host.owner_reporter, "sat-1");

    // Bad input is refused.
    assert!(
        receive(&core, pb::ReadinessReport::default(), "broker-1", "broker")
            .await
            .is_err()
    );
}

/// Steps that name `needs` go to a node whose machine has them ready, fall
/// back to nodes nothing is known about, and wait naming what is missing.
#[tokio::test]
async fn routes_steps_by_what_each_machine_has() {
    use kls_readiness::capabilities::route;
    let (core, _d) = core().await;
    let mut a = full("m-a", 10, &[]);
    a.tools = vec![pb::ReadinessTool {
        name: "semgrep".into(),
        path: "/usr/bin/semgrep".into(),
        ..Default::default()
    }];
    a.scope.as_mut().unwrap().digest = kls_scan::digest(&a);
    receive(&core, a, "broker-a", "broker").await.unwrap();
    receive(&core, full("m-b", 10, &[]), "broker-b", "broker")
        .await
        .unwrap();
    let needs = vec!["semgrep".to_string()];
    let online = vec![
        "broker-a".to_string(),
        "broker-b".to_string(),
        "other".to_string(),
    ];
    assert_eq!(
        route(&core, online.clone(), &needs).await.unwrap(),
        vec!["broker-a".to_string()]
    );
    assert_eq!(
        route(&core, online.clone(), &[]).await.unwrap(),
        online,
        "no needs: unchanged"
    );
    // Only b (lacks it) and an unknown node: the unknown one may have it.
    let ob = vec!["broker-b".to_string(), "other".to_string()];
    assert_eq!(
        route(&core, ob, &needs).await.unwrap(),
        vec!["other".to_string()]
    );
    let err = route(&core, vec!["broker-b".to_string()], &needs)
        .await
        .unwrap_err();
    assert!(err.contains("semgrep"), "{err}");
}
