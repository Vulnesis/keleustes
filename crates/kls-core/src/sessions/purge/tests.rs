//! Delete: the host goes first, the record follows its "done", and a refusal
//! or a failure keeps the record.

use super::*;
use crate::control;
use crate::gateway::{DispatchSpec, JobNeeds, JobOutcome, NodeGateway};
use crate::hosts::{HostManage, Inventory, KINDS, Update, apply_update, report_inventory};
use crate::sessions::Session;
use std::sync::Arc;

struct Gw;

#[async_trait::async_trait]
impl NodeGateway for Gw {
    async fn online(&self) -> Vec<String> {
        vec!["n1".into()]
    }
    async fn dispatch(&self, _: &str, _: DispatchSpec) -> Result<String> {
        bail!("no dispatches")
    }
    async fn job(
        &self,
        _: Option<&str>,
        _: &str,
        _: &str,
        _: JobNeeds,
        _: i64,
    ) -> Result<JobOutcome> {
        bail!("no jobs")
    }
}

const SHORT: Duration = Duration::from_millis(50);
const LONG: Duration = Duration::from_secs(10);

async fn setup(level: &str) -> (Core, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    for (id, name) in [("n1", "build-01"), ("n2", "build-02")] {
        core.store()
            .insert_node(id, name, &Default::default(), id, id)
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
    core.set_gateway(Arc::new(Gw));
    core.session_upsert(
        "n1",
        Session {
            id: "s1".into(),
            title: "fix the build".into(),
            state: "idle".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    (core, dir)
}

async fn ended(level: &str) -> (Core, tempfile::TempDir) {
    let (core, dir) = setup(level).await;
    core.session_end("n1", "s1", 1, "done").await.unwrap();
    (core, dir)
}

fn origin() -> Origin {
    Origin {
        reason: "cleanup".into(),
        ..Origin::fleet("sessions")
    }
}

/// The host answers the newest action of `kind` that waits for it.
async fn answer(core: &Core, kind: &str, dry: bool, mut u: Update) {
    for _ in 0..500 {
        let rows = core.store().host_actions("n1", 50).await.unwrap();
        if let Some(r) = rows
            .iter()
            .find(|r| r.kind == kind && r.dry_run == dry && !r.settled())
        {
            u.action_id = r.id.clone();
            u.seq = 1;
            apply_update(core, "n1", u).await.unwrap();
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no {kind} action was queued");
}

fn done() -> Update {
    Update {
        state: "done".into(),
        ..Default::default()
    }
}

async fn previewed(core: &Core) -> Preview {
    let t = target_of(core, "s1").await.unwrap();
    let u = Update {
        preview_json: r#"{"kind":"session_delete","files":[{"path":"~/a.jsonl","sha256":"x","size":7}],"notes":["n"]}"#.into(),
        preview_sha256: "p1".into(),
        ..done()
    };
    let (p, ()) = tokio::join!(
        preview(core, &t, false, origin(), LONG),
        answer(core, SESSION_DELETE, true, u)
    );
    p.unwrap()
}

#[tokio::test]
async fn deletes_on_the_host_then_here() {
    let (core, _d) = ended("config").await;
    let p = previewed(&core).await;
    assert_eq!(
        (p.files[0].path.as_str(), p.files[0].size),
        ("~/a.jsonl", 7)
    );
    assert!(core.store().session("s1").await.unwrap().is_some());

    let (r, ()) = tokio::join!(
        purge(&core, &p.action_id, origin(), LONG),
        answer(&core, SESSION_DELETE, false, done())
    );
    r.unwrap();
    assert!(core.store().session("s1").await.unwrap().is_none());
    assert!(core.store().session_purged("s1", "n1").await.unwrap());
    assert!(!core.store().session_purged("s1", "n2").await.unwrap());
    let tombs: Vec<_> = core
        .audit_entries(&Default::default())
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "session_deleted")
        .collect();
    assert_eq!(tombs.len(), 1);
    assert_eq!(tombs[0].actor, "owner@fleet/sessions");
    assert!(tombs[0].msg.contains("cleanup"));
}

/// The answer comes after the caller gave up: the record still goes.
#[tokio::test]
async fn a_late_answer_still_removes_the_record() {
    let (core, _d) = ended("config").await;
    let p = previewed(&core).await;
    assert!(purge(&core, &p.action_id, origin(), SHORT).await.is_err());
    assert!(core.store().session("s1").await.unwrap().is_some());
    answer(&core, SESSION_DELETE, false, done()).await;
    assert!(core.store().session("s1").await.unwrap().is_none());
}

#[tokio::test]
async fn a_failed_delete_keeps_the_record() {
    let (core, _d) = ended("config").await;
    let p = previewed(&core).await;
    let u = Update {
        state: "failed".into(),
        error: "the session changed".into(),
        ..Default::default()
    };
    let (r, ()) = tokio::join!(
        purge(&core, &p.action_id, origin(), LONG),
        answer(&core, SESSION_DELETE, false, u)
    );
    assert!(r.unwrap_err().to_string().contains("the session changed"));
    assert!(core.store().session("s1").await.unwrap().is_some());
    assert!(!core.store().session_purged("s1", "n1").await.unwrap());
}

#[tokio::test]
async fn refused_when_running_stopped_gated_or_not_previewed() {
    let (core, _d) = setup("config").await;
    assert!(target_of(&core, "s1").await.is_err(), "running");
    assert!(forget(&core, "s1", &origin()).await.is_err(), "running");

    let (core, _d) = ended("read").await;
    let t = target_of(&core, "s1").await.unwrap();
    let e = preview(&core, &t, false, origin(), SHORT)
        .await
        .unwrap_err();
    assert!(e.to_string().contains("host gate"), "{e}");

    let (core, _d) = ended("config").await;
    let req = ActionRequest::new("n1", SESSION_DELETE, origin()).param("session_id", "s1");
    let e = hosts::request_action(&core, req).await.unwrap_err();
    assert!(e.to_string().contains("preview stale"), "{e}");

    let p = previewed(&core).await;
    control::stop(&core, "incident").await.unwrap();
    assert!(purge(&core, &p.action_id, origin(), SHORT).await.is_err());
    assert!(core.store().session("s1").await.unwrap().is_some());
}

#[tokio::test]
async fn forget_removes_the_record_only() {
    let (core, _d) = ended("read").await;
    forget(&core, "s1", &origin()).await.unwrap();
    assert!(core.store().session("s1").await.unwrap().is_none());
    assert!(core.store().session_purged("s1", "n1").await.unwrap());
    assert!(core.store().host_actions("n1", 9).await.unwrap().is_empty());
}

#[tokio::test]
async fn scan_reports_each_host() {
    let (core, _d) = setup("read").await;
    let u = Update {
        result_json: r#"{"sessions":3}"#.into(),
        ..done()
    };
    let by = origin();
    let (r, ()) = tokio::join!(
        scan(&core, "", &by, LONG),
        answer(&core, "native_rescan", false, u)
    );
    let r = r.unwrap();
    assert_eq!(r.len(), 2);
    let of = |id: &str| r.iter().find(|s| s.node_id == id).unwrap().outcome.clone();
    assert_eq!(of("n1"), Ok(3));
    assert!(of("n2").unwrap_err().contains("offline"));
}

/// A conversation resumed twice: its files go with the latest record only.
#[tokio::test]
async fn an_earlier_record_does_not_take_the_files_with_it() {
    use kls_store::belai::{SessionExtras, SessionHarness};
    let (core, _d) = setup("config").await;
    let store = core.store();
    for id in ["h1", "h2"] {
        let s = Session {
            id: id.into(),
            kind: "harness".into(),
            provider: "codex".into(),
            ..Default::default()
        };
        core.session_upsert("n1", s).await.unwrap();
        core.session_end("n1", id, 1, "done").await.unwrap();
        let x = SessionExtras {
            session_id: id.into(),
            harness: Some(SessionHarness {
                session_id: "x".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        store.save_session_extras(&x).await.unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let n = kls_store::native::NativeSession {
        node_id: "n1".into(),
        key: "k".into(),
        harness: "codex".into(),
        native_id: "x".into(),
        live: "idle".into(),
        ..Default::default()
    };
    store
        .apply_native_sessions("n1", true, &[n], &[], 10)
        .await
        .unwrap();
    assert_eq!(target_of(&core, "h1").await.unwrap().native_key, "");
    let t = target_of(&core, "h2").await.unwrap();
    assert_eq!(t.native_key, "k");
    assert_eq!(target_of_native(&core, "n1", "k").await.unwrap(), t);
}

/// A session deleted right after it ended: the host has not listed its native
/// session yet, so it scans before it is asked what to delete.
#[tokio::test]
async fn a_session_not_listed_yet_is_scanned_for_first() {
    use kls_store::belai::{SessionExtras, SessionHarness};
    for found in [true, false] {
        let (core, _d) = setup("config").await;
        let s = Session {
            id: "h1".into(),
            kind: "harness".into(),
            provider: "codex".into(),
            ..Default::default()
        };
        core.session_upsert("n1", s).await.unwrap();
        core.session_end("n1", "h1", 1, "done").await.unwrap();
        let x = SessionExtras {
            session_id: "h1".into(),
            harness: Some(SessionHarness {
                session_id: "x".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        core.store().save_session_extras(&x).await.unwrap();
        let t = target_of(&core, "h1").await.unwrap();
        assert_eq!(t.native_key, "");
        assert_eq!(t.unlisted, Some(("codex".into(), "x".into())));

        let host = async {
            let scanned = Update {
                result_json: r#"{"sessions":1}"#.into(),
                ..done()
            };
            answer(&core, "native_rescan", false, scanned).await;
            // The list comes after the answer.
            tokio::time::sleep(Duration::from_millis(400)).await;
            let n = kls_store::native::NativeSession {
                node_id: "n1".into(),
                key: "k".into(),
                harness: "codex".into(),
                native_id: if found { "x" } else { "other" }.into(),
                live: "idle".into(),
                ..Default::default()
            };
            core.store()
                .apply_native_sessions("n1", true, &[n], &[], 10)
                .await
                .unwrap();
            if !found {
                tokio::time::sleep(LISTED).await;
            }
            let u = Update {
                preview_json: r#"{"kind":"session_delete"}"#.into(),
                preview_sha256: "p1".into(),
                ..done()
            };
            answer(&core, SESSION_DELETE, true, u).await;
        };
        let (p, ()) = tokio::join!(preview(&core, &t, false, origin(), LONG), host);
        let p = p.unwrap();
        let row = core.store().host_action(&p.action_id).await.unwrap();
        let params = row.unwrap().params();
        assert_eq!(params.get("session_id").map(String::as_str), Some("h1"));
        if found {
            assert_eq!(params.get("native_key").map(String::as_str), Some("k"));
            assert_eq!(p.native_key, "k");
            assert!(p.notes.is_empty());
        } else {
            assert_eq!(params.get("native_key"), None);
            assert_eq!(p.notes, ["the host does not list codex session x"]);
        }
    }
}
