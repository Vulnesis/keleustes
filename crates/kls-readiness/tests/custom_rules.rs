//! A rule and a tool a library file adds, over reports from another machine:
//! one scan is asked for, nothing is missing before the machine has looked,
//! and a rule whose file is gone closes its actions. The files in use are
//! process-wide, so this is one test in its own binary.

use kls_core::{Core, library_fs};
use kls_readiness::remote::receive;
use kls_scan::pb;

const PATH: &str = "readiness/mine.yaml";
const PROBE: &str = "kls-nope|kls-nope-bin";

fn report(key: &str, generation: u64, looked_for: &[&str]) -> pb::ReadinessReport {
    let mut r = pb::ReadinessReport {
        machine: Some(pb::ReadinessMachine {
            key: key.into(),
            os: "linux".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    r.scope = Some(pb::ReadinessScope {
        roots: vec!["~".into()],
        complete: true,
        generation,
        digest: kls_scan::digest(&r),
        looked_for: looked_for.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    });
    r
}

fn beat(r: &pb::ReadinessReport) -> pb::ReadinessReport {
    let mut b = r.clone();
    b.scope.as_mut().unwrap().digest_only = true;
    b
}

/// The state of the custom rule's action on a machine.
async fn action(core: &Core, key: &str) -> Option<String> {
    let all = core.store().readiness_actions_for(key).await.unwrap();
    all.iter()
        .find(|a| a.rule_id == "custom.nope")
        .map(|a| a.state.clone())
}

#[tokio::test]
async fn a_custom_tool_is_asked_for_looked_for_and_retired() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    kls_readiness::overrides::register();
    library_fs::load(&core).await.unwrap();

    let machines = [("m-broker", "broker"), ("m-belai", "node")];
    for (key, kind) in machines {
        let r = report(key, 10, &[]);
        receive(&core, r.clone(), key, kind).await.unwrap();
        let ack = receive(&core, beat(&r), key, kind).await.unwrap();
        assert_eq!(ack.want, "digest", "{key}");
    }

    let text = "tools:\n  - {id: kls-nope, program: kls-nope-bin}\nrules:\n  - id: custom.nope\n    title: Install it\n    when: {tool_missing: kls-nope}\n";
    library_fs::apply_text(&core, PATH, text, None)
        .await
        .unwrap();

    for (key, kind) in machines {
        // Scanned before it was told: not known to be missing.
        let r = report(key, 11, &[]);
        let ack = receive(&core, r.clone(), key, kind).await.unwrap();
        assert!(ack.config.unwrap().tools.iter().any(|t| t == PROBE));
        assert_eq!(action(&core, key).await, None, "{key}");
        // One scan is asked for, and only one.
        let ack = receive(&core, beat(&r), key, kind).await.unwrap();
        assert_eq!(ack.want, "full", "{key}");
        let ack = receive(&core, beat(&r), key, kind).await.unwrap();
        assert_eq!(ack.want, "digest", "{key}");
    }

    // A broker says what it looked for; belai looks for what it was sent.
    for ((key, kind), said) in machines.into_iter().zip([&[PROBE][..], &[]]) {
        receive(&core, report(key, 12, said), key, kind)
            .await
            .unwrap();
        assert_eq!(action(&core, key).await.as_deref(), Some("open"), "{key}");
    }

    // A broker that did not look this time leaves the action as it is.
    receive(&core, report("m-broker", 13, &[]), "m-broker", "broker")
        .await
        .unwrap();
    assert_eq!(action(&core, "m-broker").await.as_deref(), Some("open"));

    // A broken edit leaves the rule in use; deleting the file retires it.
    assert!(
        library_fs::apply_text(&core, PATH, "rules:\n  - id: custom.nope\n", None)
            .await
            .is_err()
    );
    assert_eq!(kls_readiness::overrides::in_use().custom().count(), 1);
    library_fs::delete(&core, PATH, None).await.unwrap();
    for (key, kind) in machines {
        receive(&core, report(key, 14, &[]), key, kind)
            .await
            .unwrap();
        let all = core.store().readiness_actions_for(key).await.unwrap();
        let a = all.iter().find(|a| a.rule_id == "custom.nope").unwrap();
        assert_eq!(a.state, "done", "{key}");
        assert!(format!("{a:?}").contains("rule_off"), "{a:?}");
    }
}
