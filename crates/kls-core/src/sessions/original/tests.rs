//! The original goes only after the target continued the same session, with
//! all of its files, and only as the owner approved it.

use super::*;
use crate::gateway::{DispatchSpec, JobNeeds, JobOutcome, NodeGateway};
use crate::hosts::{HostManage, Inventory, KINDS, Update, apply_update, report_inventory};
use crate::native::{AdoptRequest, FEATURE, NativeFileRef, NativeFrame};
use crate::sessions::Session;
use kls_store::native::NativeSession;
use kls_store::{Capabilities, HarnessInfo, HostInfo};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
struct Gw {
    source_off: AtomicBool,
}

#[async_trait::async_trait]
impl NodeGateway for Gw {
    async fn online(&self) -> Vec<String> {
        if self.source_off.load(Ordering::Relaxed) {
            vec!["n2".into()]
        } else {
            vec!["n1".into(), "n2".into()]
        }
    }
    async fn dispatch(&self, _: &str, _: DispatchSpec) -> Result<String> {
        Ok("d1".into())
    }
    async fn job(
        &self,
        _: Option<&str>,
        _: &str,
        _: &str,
        _: JobNeeds,
        _: i64,
    ) -> Result<JobOutcome> {
        Ok(JobOutcome {
            status: "ok".into(),
            ..Default::default()
        })
    }
}

const LONG: Duration = Duration::from_secs(10);

fn key() -> String {
    "a".repeat(64)
}

async fn setup(features: &[&str], level: &str) -> (Core, Arc<Gw>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    let host = HostInfo {
        capabilities: Capabilities {
            native_sessions: true,
            dispatch_features: features.iter().map(|f| f.to_string()).collect(),
            ..Default::default()
        },
        trusted_dirs: vec!["/work".into()],
        harnesses: vec![HarnessInfo {
            id: "claude-code".into(),
            state: "launch".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    for id in ["n1", "n2"] {
        core.store()
            .insert_node(id, id, &host, id, id)
            .await
            .unwrap();
        let inv = Inventory {
            manage: HostManage {
                host_actions: KINDS.iter().map(|(k, _)| k.to_string()).collect(),
                manage_level: level.into(),
                ..Default::default()
            },
            ..Default::default()
        };
        report_inventory(&core, id, &inv).await.unwrap();
    }
    let gw = Arc::new(Gw::default());
    core.set_gateway(gw.clone());
    let row = NativeSession {
        key: key(),
        harness: "claude-code".into(),
        native_id: "nat-1".into(),
        format: "jsonl-claude".into(),
        cwd: "/work/api".into(),
        live: "idle".into(),
        resumable: true,
        teleportable: true,
        cwd_offered: true,
        ..Default::default()
    };
    let f = NativeFrame {
        full: true,
        upsert: vec![row],
        ..Default::default()
    };
    core.native_apply("n1", f).await.unwrap();
    (core, gw, dir)
}

/// The host answers the next delete that waits for it.
async fn answer(core: &Core, dry: bool, sha: &str) {
    for _ in 0..500 {
        let rows = core.store().host_actions("n1", 50).await.unwrap();
        if let Some(r) = rows.iter().find(|r| r.dry_run == dry && !r.settled()) {
            let u = Update {
                action_id: r.id.clone(),
                seq: 1,
                state: "done".into(),
                preview_json: if dry {
                    r#"{"files":[]}"#.into()
                } else {
                    String::new()
                },
                preview_sha256: sha.into(),
                ..Default::default()
            };
            apply_update(core, "n1", u).await.unwrap();
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no delete was asked for");
}

fn teleport(preview: &str) -> AdoptRequest {
    AdoptRequest {
        node_id: "n1".into(),
        key: key(),
        action: "teleport".into(),
        target_node: "n2".into(),
        target_cwd: "/work/api".into(),
        actor: "owner".into(),
        remove_preview: preview.into(),
        ..Default::default()
    }
}

async fn approve(core: &Core) -> String {
    let t = purge::target_of_native(core, "n1", &key()).await.unwrap();
    let (p, ()) = tokio::join!(
        purge::preview(core, &t, false, Origin::fleet("sessions"), LONG),
        answer(core, true, "p1")
    );
    p.unwrap().action_id
}

/// A teleport that arrived on n2 as session s2, with `files` in its bundle.
async fn moved(core: &Core, files: &[&str]) -> String {
    let preview = approve(core).await;
    let id = core
        .adopt_native(&teleport(&preview))
        .await
        .unwrap()
        .teleport_id;
    let files = files.iter().map(|n| NativeFileRef {
        name: n.to_string(),
        sha256: "0f".repeat(32),
        size: 1,
    });
    let bad = core.teleport_native_files(&id, files.collect()).await;
    assert_eq!(bad.unwrap(), None);
    let t = core.store().teleport(&id).await.unwrap().unwrap();
    core.native_teleport_ready(&t).await.unwrap();
    let s = Session {
        id: "s2".into(),
        dispatch_id: "d1".into(),
        ..Default::default()
    };
    core.session_upsert("n2", s).await.unwrap();
    id
}

fn entry(typ: &str, own: &str, native: &str) -> Entry {
    Entry {
        meta_json: json!({"type": typ, "meta": {"own": own, "nativeId": native}}).to_string(),
        ..Default::default()
    }
}

fn verified() -> Vec<Entry> {
    vec![entry("system", "harness_continuity", "nat-1")]
}

async fn state(core: &Core, id: &str) -> (State, String) {
    let m = core.teleport_native(id).await.unwrap().unwrap();
    let r = m.removal.unwrap();
    (r.state, r.why)
}

async fn listed(core: &Core) -> bool {
    let n = core.store().native_session("n1", &key()).await.unwrap();
    n.is_some()
}

const ALL: [&str; 2] = [FEATURE, FEATURE_SIDECARS];
const WHOLE: [&str; 2] = ["nat-1.jsonl", SIDECARS];

#[tokio::test]
async fn goes_once_the_target_continued_it() {
    let (core, _gw, _d) = setup(&ALL, "config").await;
    let id = moved(&core, &WHOLE).await;
    let note = notes(&core, "n1").await.unwrap()[&key()].clone();
    assert!(note.contains("waiting for the first turn"), "{note}");
    // Other entries, and other hosts, say nothing about it.
    let other = [entry("system", "harness_started", "nat-1")];
    assert_eq!(resumed(&core, "n2", "s2", &other).await.unwrap(), None);
    assert_eq!(resumed(&core, "n1", "s2", &verified()).await.unwrap(), None);
    run(&core, &id, LONG).await.unwrap();
    assert_eq!(state(&core, &id).await.0, State::Waiting);
    assert!(listed(&core).await);

    let due = resumed(&core, "n2", "s2", &verified()).await.unwrap();
    assert_eq!(due.as_deref(), Some(id.as_str()));
    let (r, ()) = tokio::join!(run(&core, &id, LONG), async {
        answer(&core, true, "p1").await;
        answer(&core, false, "").await;
    });
    r.unwrap();
    assert_eq!(state(&core, &id).await, (State::Removed, String::new()));
    assert!(!listed(&core).await);
    assert!(notes(&core, "n1").await.unwrap().is_empty());
    // A resent entry does not start over.
    assert_eq!(resumed(&core, "n2", "s2", &verified()).await.unwrap(), None);
    let ledger = core.audit_entries(&Default::default()).await.unwrap();
    assert!(ledger.iter().any(|e| e.msg.ends_with("session removed")));
}

#[tokio::test]
async fn stays_when_it_changed_was_not_whole_or_was_not_continued() {
    let (core, _gw, _d) = setup(&ALL, "config").await;
    let id = moved(&core, &WHOLE).await;
    resumed(&core, "n2", "s2", &verified()).await.unwrap();
    let (r, ()) = tokio::join!(run(&core, &id, LONG), answer(&core, true, "p2"));
    r.unwrap();
    let (s, why) = state(&core, &id).await;
    assert_eq!(s, State::Kept);
    assert!(why.contains("changed"), "{why}");
    assert!(listed(&core).await);
    let note = notes(&core, "n1").await.unwrap()[&key()].clone();
    assert!(note.starts_with("Original kept: it changed"), "{note}");

    for (files, e, want) in [
        (&WHOLE[..1], verified(), "too large"),
        (
            &WHOLE[..],
            vec![entry("system", "harness_continuity", "nat-9")],
            "another session",
        ),
        (
            &WHOLE[..],
            vec![entry("error", "harness_continuity", "nat-1")],
            "could not continue",
        ),
    ] {
        let (core, _gw, _d) = setup(&ALL, "config").await;
        let id = moved(&core, files).await;
        assert_eq!(resumed(&core, "n2", "s2", &e).await.unwrap(), None);
        let (s, why) = state(&core, &id).await;
        assert_eq!(s, State::Kept);
        assert!(why.contains(want), "{why}");
        assert!(listed(&core).await);
    }
}

#[tokio::test]
async fn waits_for_a_source_that_is_offline_or_stopped() {
    let (core, gw, _d) = setup(&ALL, "config").await;
    let id = moved(&core, &WHOLE).await;
    gw.source_off.store(true, Ordering::Relaxed);
    resumed(&core, "n2", "s2", &verified()).await.unwrap();
    run(&core, &id, LONG).await.unwrap();
    assert_eq!(state(&core, &id).await.0, State::Verified);
    assert_eq!(due(&core, "n1").await.unwrap(), vec![id.clone()]);
    gw.source_off.store(false, Ordering::Relaxed);

    crate::control::stop(&core, "drill").await.unwrap();
    run(&core, &id, LONG).await.unwrap();
    assert_eq!(state(&core, &id).await.0, State::Verified);
    assert!(listed(&core).await);
    crate::control::resume(&core).await.unwrap();

    let (r, ()) = tokio::join!(run(&core, &id, LONG), async {
        answer(&core, true, "p1").await;
        answer(&core, false, "").await;
    });
    r.unwrap();
    assert_eq!(state(&core, &id).await.0, State::Removed);
    assert!(due(&core, "n1").await.unwrap().is_empty());
}

#[tokio::test]
async fn is_refused_without_an_approved_preview_or_the_hosts_for_it() {
    let (core, _gw, _d) = setup(&ALL, "config").await;
    let refused = |core: Core, req: AdoptRequest| async move {
        core.adopt_native(&req).await.unwrap_err().to_string()
    };
    let e = refused(core.clone(), teleport("nope")).await;
    assert!(e.contains("unknown delete preview"), "{e}");
    let preview = approve(&core).await;
    let resume = AdoptRequest {
        action: "resume".into(),
        ..teleport(&preview)
    };
    let e = refused(core.clone(), resume).await;
    assert!(e.contains("only a teleport"), "{e}");

    let (core, _gw, _d) = setup(&[FEATURE], "config").await;
    let preview = approve(&core).await;
    let e = refused(core.clone(), teleport(&preview)).await;
    assert!(e.contains("update Belai"), "{e}");
    let (core, _gw, _d) = setup(&ALL, "read").await;
    let e = refused(core.clone(), teleport("any")).await;
    assert!(e.contains("--keleustes-manage=config"), "{e}");
    // Without the box ticked nothing is removed, whatever the hosts allow.
    let id = core.adopt_native(&teleport("")).await.unwrap().teleport_id;
    let m = core.teleport_native(&id).await.unwrap().unwrap();
    assert!(m.sidecars && m.removal.is_none());
}
