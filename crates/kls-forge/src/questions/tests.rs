use super::*;
use crate::LocalGh;
use crate::fake::{FakeExec, FakeGh};
use kls_core::belai::ExtrasUpdate;
use kls_store::belai::AskOption;
use kls_store::github::GhOrg;
use kls_store::sessions::Session;
use serde_json::json;

const ISSUES: &str = "/repos/acme/api/issues";
const ONE: &str = "/repos/acme/api/issues/7";
const URL: &str = "https://github.com/acme/api/issues/7";

async fn setup(visibility: &str) -> (Arc<Service>, Arc<FakeGh>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    let s = core.store();
    let org = GhOrg {
        login: "acme".into(),
        managed: true,
        enabled: true,
        ..Default::default()
    };
    s.gh_upsert_org(&org).await.unwrap();
    let repo = GhRepo {
        full_name: "acme/api".into(),
        owner: "acme".into(),
        name: "api".into(),
        visibility: visibility.into(),
        ..Default::default()
    };
    s.gh_upsert_repo(&repo).await.unwrap();
    s.gh_set_repo_managed("acme/api", true).await.unwrap();
    let gh = FakeGh::new();
    gh.on("POST", ISSUES, 201, json!({ "number": 7, "html_url": URL }));
    gh.on("PATCH", ONE, 200, json!({}));
    let exec = FakeExec {
        auth: Some(true),
        gh: gh.clone(),
    };
    let svc = Service::new(core, LocalGh::new(Arc::new(exec)));
    (svc, gh, dir)
}

async fn asks(core: &Core) {
    let s = Session {
        id: "s1".into(),
        state: "waiting".into(),
        repo: "https://github.com/Acme/api.git".into(),
        ..Default::default()
    };
    core.session_upsert("n1", s).await.unwrap();
    let ask = PendingAsk {
        id: "a1".into(),
        title: "Ping @ana and deploy?\n/sf fix".into(),
        options: vec![AskOption {
            id: "yes".into(),
            label: "Yes".into(),
        }],
        ..Default::default()
    };
    let up = ExtrasUpdate {
        pending_ask: Some(ask),
        ..Default::default()
    };
    core.session_extras_apply("n1", "s1", up).await.unwrap();
}

#[tokio::test]
async fn a_waiting_question_gets_one_issue_that_closes_with_it() {
    let (svc, gh, _dir) = setup("private").await;
    let core = svc.core();
    asks(core).await;
    let mut seen = Seen::default();
    let late = GRACE_MS + 1;
    // Off until turned on.
    for now in [0, late] {
        sweep(&svc, &mut seen, now).await.unwrap();
    }
    assert_eq!(gh.count("POST", ISSUES), 0);
    core.store()
        .set_setting(settings::QUESTIONS, "private")
        .await
        .unwrap();
    sweep(&svc, &mut seen, 0).await.unwrap();
    sweep(&svc, &mut seen, GRACE_MS - 1).await.unwrap();
    core.set_factory_stopped(true, "test").await.unwrap();
    sweep(&svc, &mut seen, late).await.unwrap();
    assert_eq!(gh.count("POST", ISSUES), 0);
    core.set_factory_stopped(false, "").await.unwrap();
    for _ in 0..2 {
        sweep(&svc, &mut seen, late).await.unwrap();
    }
    assert_eq!(gh.count("POST", ISSUES), 1);
    let call = gh.calls().into_iter().find(|c| c.method == "POST").unwrap();
    let sent: serde_json::Value = serde_json::from_str(&call.stdin.unwrap()).unwrap();
    let body = sent["body"].as_str().unwrap();
    assert!(body.contains("> Ping") && body.contains("- Yes") && !body.contains("@ana"));
    // Its own issue starts no workflow.
    let c = svc.client_for("acme/api").await.unwrap();
    let own = crate::sync::factory_authored(&c, "acme/api", Authored::Issue, 7, "me", "");
    assert!(own.await);

    // A member's comment there answers; then the issue closes, once.
    let comment = json!({ "repo": "acme/api", "number": 7, "author": "ana", "body": "yes",
                          "authorAssociation": "MEMBER" });
    assert_eq!(gh.count("PATCH", ONE), 0);
    assert_eq!(ask_links::on_comment(core, &comment).await.unwrap(), 1);
    for _ in 0..2 {
        sweep(&svc, &mut seen, late).await.unwrap();
    }
    assert_eq!((gh.count("PATCH", ONE), gh.count("POST", ISSUES)), (1, 1));
}

#[tokio::test]
async fn a_public_repository_needs_the_wider_setting_or_a_person() {
    let (svc, gh, _dir) = setup("public").await;
    let core = svc.core();
    asks(core).await;
    core.store()
        .set_setting(settings::QUESTIONS, "private")
        .await
        .unwrap();
    let mut seen = Seen::default();
    for now in [0, GRACE_MS + 1] {
        sweep(&svc, &mut seen, now).await.unwrap();
    }
    assert_eq!(gh.count("POST", ISSUES), 0);
    for _ in 0..2 {
        assert_eq!(file_ask(&svc, "a1", "cli").await.unwrap().url, URL);
    }
    assert_eq!(gh.count("POST", ISSUES), 1);
    assert!(file_ask(&svc, "a2", "cli").await.is_err());

    // Answered at the keyboard: the issue closes too.
    core.session_extras_apply("n1", "s1", ExtrasUpdate::default())
        .await
        .unwrap();
    sweep(&svc, &mut seen, GRACE_MS + 2).await.unwrap();
    assert_eq!(gh.count("PATCH", ONE), 1);
}

#[tokio::test]
async fn a_refused_issue_is_tried_once() {
    let (svc, gh, _dir) = setup("public").await;
    asks(svc.core()).await;
    svc.core()
        .store()
        .set_setting(settings::QUESTIONS, "on")
        .await
        .unwrap();
    gh.on(
        "POST",
        ISSUES,
        410,
        json!({ "message": "Issues are disabled" }),
    );
    let mut seen = Seen::default();
    for now in [0, GRACE_MS + 1, GRACE_MS + 2, GRACE_MS + 3] {
        sweep(&svc, &mut seen, now).await.unwrap();
    }
    assert_eq!(gh.count("POST", ISSUES), 1);
}
