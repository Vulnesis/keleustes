use super::config::{people, routes};
use super::post::{about, send};
use super::*;
use crate::LocalGh;
use crate::fake::{FakeExec, FakeGh};
use crate::sync::Authored;
use futures::{SinkExt, StreamExt};
use kls_core::belai::ExtrasUpdate;
use kls_core::github::settings;
use kls_store::belai::AskOption;
use kls_store::belai::PendingAsk;
use kls_store::github::{GhOrg, GhRepo};
use kls_store::sessions::Session;
use kls_vault::SecretString;
use slack::Slack;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

mod services;

const ISSUE: &str = "https://github.com/acme/api/issues/7";
const COMMENTS: &str = "/repos/acme/api/issues/7/comments";

type Posts = Arc<Mutex<Vec<(String, Value)>>>;

/// Slack's Web API: records (token, body) of every post.
async fn web_api(socket: String) -> (Slack, Posts) {
    use axum::{Json, Router, http::HeaderMap, routing::post};
    let posts: Posts = Default::default();
    let seen = posts.clone();
    let app = Router::new()
        .route(
            "/chat.postMessage",
            post(move |h: HeaderMap, body: String| async move {
                let mut p = seen.lock().unwrap();
                let auth = h["authorization"].to_str().unwrap().to_string();
                p.push((auth, serde_json::from_str(&body).unwrap()));
                Json(json!({ "ok": true, "ts": format!("100.{}", p.len()) }))
            }),
        )
        .route(
            "/apps.connections.open",
            post(move |h: HeaderMap| async move {
                let ok = h["authorization"] == "Bearer xapp-2";
                Json(json!({ "ok": ok, "url": socket, "error": "not_allowed_token_type" }))
            }),
        );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let s = SecretString::new;
    (Slack::new(&base, s("xoxb-1"), s("xapp-2")).unwrap(), posts)
}

fn said(p: &Posts) -> Vec<String> {
    let p = p.lock().unwrap();
    p.iter()
        .map(|(_, b)| b["text"].as_str().unwrap().to_string())
        .collect()
}

fn cfg() -> Config {
    Config {
        app: App::Slack,
        channel: "C1".into(),
        routes: Default::default(),
        people: people("U1=Ana").unwrap(),
    }
}

fn says(user: &str, message: &str, text: &str) -> Reply {
    Reply {
        channel: Some("C1".into()),
        thread: "100.1".into(),
        message: message.into(),
        user: user.into(),
        text: text.into(),
    }
}

async fn setup() -> (Arc<Service>, Arc<FakeGh>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    let s = core.store();
    s.gh_upsert_org(&GhOrg {
        login: "acme".into(),
        managed: true,
        enabled: true,
        ..Default::default()
    })
    .await
    .unwrap();
    s.gh_upsert_repo(&GhRepo {
        full_name: "acme/api".into(),
        owner: "acme".into(),
        name: "api".into(),
        ..Default::default()
    })
    .await
    .unwrap();
    s.gh_set_repo_managed("acme/api", true).await.unwrap();
    let gh = FakeGh::new();
    gh.on(
        "POST",
        COMMENTS,
        201,
        json!({ "id": 55, "html_url": format!("{ISSUE}#c55") }),
    );
    let exec = FakeExec {
        auth: Some(true),
        gh: gh.clone(),
    };
    let svc = Service::new(core, LocalGh::new(Arc::new(exec)));
    (svc, gh, dir)
}

/// Session `s1` waits on question `a1`.
async fn asks(core: &Core, forge_url: &str) {
    let s = Session {
        id: "s1".into(),
        state: "waiting".into(),
        repo: "acme/api".into(),
        ..Default::default()
    };
    core.session_upsert("n1", s).await.unwrap();
    let ask = PendingAsk {
        id: "a1".into(),
        kind: "permission".into(),
        title: "Run <migrate> & deploy?".into(),
        options: vec![AskOption {
            id: "allow_once".into(),
            label: "Allow once".into(),
        }],
        forge_url: forge_url.into(),
        ..Default::default()
    };
    let up = ExtrasUpdate {
        pending_ask: Some(ask),
        ..Default::default()
    };
    core.session_extras_apply("n1", "s1", up).await.unwrap();
}

/// Puts what the bus would carry through the posting path.
async fn tell(
    core: &Core,
    cfg: &Config,
    api: &dyn Poster,
    kind: &str,
    subject: &str,
    data: Value,
) -> Result<()> {
    let ev = kls_store::Event {
        id: 0,
        at: 0,
        kind: kind.into(),
        subject: subject.into(),
        data_json: data.to_string(),
    };
    assert!(post::wants(kind));
    match about(core, cfg, &ev).await? {
        Some(m) => send(core, cfg, api, m).await,
        None => Ok(()),
    }
}

async fn post_question(core: &Core, cfg: &Config, api: &dyn Poster) -> Result<()> {
    let kind = kls_core::belai::kinds::SESSION_EXTRAS;
    tell(core, cfg, api, kind, "s1", json!({ "ask": "a1" })).await
}

async fn answers(core: &Core) -> Vec<Value> {
    let items = core.store().inbox_items("s1", 50).await.unwrap();
    items
        .into_iter()
        .filter(|i| i.kind == "answer")
        .map(|i| serde_json::from_str(&i.payload_json).unwrap())
        .collect()
}

#[test]
fn people_are_ids_with_names() {
    let p = people(" U1=Ana Diaz, U2=Bo ,").unwrap();
    assert_eq!((p.len(), p["U1"].as_str()), (2, "Ana Diaz"));
    assert!(people("").unwrap().is_empty());
    for bad in ["U1", "U1=", "=Ana", "@ana=Ana"] {
        assert!(people(bad).is_err(), "{bad}");
    }
    let c = Config {
        routes: routes("failed=C2, notify=off").unwrap(),
        ..cfg()
    };
    let to = |t| c.channel_for(t);
    assert_eq!(to(Topic::Question), Some("C1"));
    assert_eq!(to(Topic::Failed), Some("C2"));
    assert_eq!((to(Topic::Notify), to(Topic::Finished)), (None, None));
    assert!(routes("broken=C1").is_err());
}

#[test]
fn only_a_persons_thread_reply_is_heard() {
    let env = |more: Value| {
        let mut e = json!({ "type": "message", "channel": "C1", "user": "U1", "ts": "2",
                            "thread_ts": "1", "text": "a &lt; b" });
        for (k, v) in more.as_object().unwrap() {
            e[k] = v.clone();
        }
        json!({ "type": "events_api", "envelope_id": "e", "payload": { "event": e } })
    };
    assert_eq!(slack::reply(&env(json!({}))).unwrap().text, "a < b");
    for no in [
        json!({ "bot_id": "B1" }),
        json!({ "subtype": "message_changed" }),
        json!({ "thread_ts": null }),
        json!({ "thread_ts": "2" }),
        json!({ "type": "reaction_added" }),
    ] {
        assert_eq!(slack::reply(&env(no.clone())), None, "{no}");
    }
}

#[tokio::test]
async fn a_listed_person_answers_once_and_the_issue_keeps_the_record() {
    let (svc, gh, _dir) = setup().await;
    let core = svc.core();
    let (api, posts) = web_api(String::new()).await;
    asks(core, ISSUE).await;
    for _ in 0..2 {
        post_question(core, &cfg(), &api).await.unwrap();
    }
    let p = said(&posts);
    assert_eq!(p.len(), 2, "{p:?}");
    assert!(p[0].contains("Run &lt;migrate&gt; &amp; deploy?") && p[0].contains("Allow once"));
    assert_eq!(p[1], ISSUE);
    assert_eq!(posts.lock().unwrap()[1].1["thread_ts"], "100.1");

    // Someone not listed, another channel, another thread: nothing happens.
    let mut elsewhere = says("U1", "3", "Allow once");
    elsewhere.channel = Some("C2".into());
    let mut other = says("U1", "3", "Allow once");
    other.thread = "9.9".into();
    for r in [says("U9", "2", "Allow once"), elsewhere, other] {
        assert_eq!(take(&svc, &cfg(), &r).await.unwrap(), None);
    }
    let nobody = Config {
        people: Default::default(),
        ..cfg()
    };
    let r = says("U1", "2b", "Allow once");
    assert_eq!(take(&svc, &nobody, &r).await.unwrap(), None);
    assert!(answers(core).await.is_empty() && gh.count("POST", COMMENTS) == 0);

    // Slack may send a message twice.
    let r = says("U1", "4", "allow once\n/sf fix");
    let said = take(&svc, &cfg(), &r).await.unwrap();
    assert_eq!(said.as_deref(), Some("Answered."));
    assert_eq!(take(&svc, &cfg(), &r).await.unwrap(), None);
    let a = answers(core).await;
    assert_eq!(a.len(), 1);
    assert!(a[0].to_string().contains("allow_once"), "{a:?}");
    assert_eq!(gh.count("POST", COMMENTS), 1);
    let sent = gh.calls().into_iter().find(|c| c.method == "POST").unwrap();
    let sent: Value = serde_json::from_str(&sent.stdin.unwrap()).unwrap();
    let body = sent["body"].as_str().unwrap();
    assert_eq!(body, "Ana wrote in Slack:\n\n> allow once\n> /sf fix");
    assert_eq!(crate::events::sf_command(body), None);
    // The poller knows the copy as Keleustes' own.
    let c = svc.client_for("acme/api").await.unwrap();
    let own = crate::sync::factory_authored(&c, "acme/api", Authored::Comment, 55, "ana", body);
    assert!(own.await);

    let ledger = core.audit_entries(&Default::default()).await.unwrap();
    let chat: Vec<_> = ledger.iter().filter(|e| e.kind == "chat").collect();
    assert!(chat.iter().any(|e| e.msg.contains("not listed")));
    assert!(chat.iter().any(|e| e.actor == "Ana (slack:U1)"));
    assert!(chat.iter().all(|e| !format!("{e:?}").contains("/sf fix")));
}

#[tokio::test]
async fn later_replies_are_comments_and_a_stopped_factory_takes_none() {
    let (svc, gh, _dir) = setup().await;
    let core = svc.core();
    let (api, posts) = web_api(String::new()).await;
    core.set_factory_stopped(true, "test").await.unwrap();
    asks(core, ISSUE).await;
    let e = post_question(core, &cfg(), &api).await;
    assert!(control::is_blocked(&e.unwrap_err()) && said(&posts).is_empty());
    core.set_factory_stopped(false, "").await.unwrap();
    post_question(core, &cfg(), &api).await.unwrap();

    core.set_factory_stopped(true, "test").await.unwrap();
    let e = take(&svc, &cfg(), &says("U1", "1", "yes")).await;
    assert!(control::is_blocked(&e.unwrap_err()));
    assert!(answers(core).await.is_empty() && gh.count("POST", COMMENTS) == 0);
    core.set_factory_stopped(false, "").await.unwrap();

    // Answered at the keyboard meanwhile: the reply is an ordinary comment,
    // which the comment triggers act on.
    let up = ExtrasUpdate::default();
    core.session_extras_apply("n1", "s1", up).await.unwrap();
    let said = take(&svc, &cfg(), &says("U1", "2", "also the docs")).await;
    assert_eq!(said.unwrap().unwrap(), format!("Added to {ISSUE}#c55"));
    assert!(answers(core).await.is_empty());
    let c = svc.client_for("acme/api").await.unwrap();
    let own = crate::sync::factory_authored(&c, "acme/api", Authored::Comment, 55, "ana", "");
    assert!(!own.await);
}

async fn run(core: &Core, id: &str, dry_run: bool) {
    // The first call adds it, later ones change nothing.
    let w = kls_store::engine::Workflow {
        id: "w1".into(),
        slug: "nightly".into(),
        name: "nightly".into(),
        status: "published".into(),
        origin: "user".into(),
        ..Default::default()
    };
    let v = kls_store::engine::WorkflowVersion {
        workflow_id: "w1".into(),
        version: 1,
        ..Default::default()
    };
    core.store().insert_workflow(&w, &v).await.unwrap();
    let r = kls_store::engine::Run {
        id: id.into(),
        workflow_id: "w1".into(),
        trigger_kind: "manual".into(),
        repo: "acme/api".into(),
        status: "running".into(),
        dry_run,
        ..Default::default()
    };
    core.store().insert_run(&r).await.unwrap();
}

async fn step(core: &Core, run: &str, id: &str, url: &str) {
    let st = kls_store::engine::RunStep {
        id: id.into(),
        run_id: run.into(),
        node_id: id.into(),
        node_type: "github".into(),
        status: "succeeded".into(),
        details_json: json!({ "url": url }).to_string(),
        attempt: 1,
        ..Default::default()
    };
    core.store().insert_step(&st).await.unwrap();
}

#[tokio::test]
async fn a_run_keeps_one_thread_and_replies_go_to_its_issue() {
    use kls_core::engine::kinds as k;
    let (svc, gh, _dir) = setup().await;
    let core = svc.core();
    let (api, posts) = web_api(String::new()).await;
    let cfg = Config {
        routes: routes("approval=C2").unwrap(),
        ..cfg()
    };
    run(core, "r1", false).await;
    run(core, "dry", true).await;
    step(core, "r1", "st1", "https://github.com/acme/api/pull/8").await;
    let done = json!({ "status": "succeeded", "reason": "" });
    // Nobody has to look yet, or ever: no thread.
    let on = async |kind, id, data| tell(core, &cfg, &api, kind, id, data).await.unwrap();
    on(
        k::RUN_STEP,
        "r1",
        json!({ "stepId": "st1", "status": "succeeded" }),
    )
    .await;
    on(k::RUN_FINISHED, "r1", done.clone()).await;
    on(k::RUN_NOTIFY, "dry", json!({ "message": "hi" })).await;
    assert!(said(&posts).is_empty());

    let wait = json!({ "runId": "r1", "title": "Deploy" });
    on(k::APPROVAL_REQUESTED, "ap1", wait).await;
    step(core, "r1", "st2", ISSUE).await;
    on(
        k::RUN_STEP,
        "r1",
        json!({ "stepId": "st2", "status": "succeeded" }),
    )
    .await;
    on(k::RUN_FINISHED, "r1", done).await;
    let p = said(&posts);
    assert_eq!(
        p[0],
        "Run of nightly in acme/api\nWaiting for approval in Keleustes: Deploy"
    );
    assert_eq!(
        p[1..],
        [
            "https://github.com/acme/api/pull/8",
            ISSUE,
            "Finished: succeeded"
        ]
    );
    for (i, (_, b)) in posts.lock().unwrap().iter().enumerate() {
        assert_eq!(b["channel"], "C2");
        assert_eq!(b["thread_ts"].is_null(), i == 0);
    }

    // The issue, not the pull request; and its triggers may act on it.
    let mut r = says("U1", "1", "use the old schema");
    r.channel = Some("C2".into());
    let say = take(&svc, &cfg, &r).await.unwrap().unwrap();
    assert_eq!(
        (say, gh.count("POST", COMMENTS)),
        (format!("Added to {ISSUE}#c55"), 1)
    );

    // A failure in quiet hours waits in Keleustes; an approval does not.
    run(core, "r2", false).await;
    let muted = kls_core::audit::config::keys::NOTIFY_MUTED;
    core.store().set_setting(muted, "true").await.unwrap();
    let n = said(&posts).len();
    on(
        k::RUN_FINISHED,
        "r2",
        json!({ "status": "failed", "reason": "x" }),
    )
    .await;
    assert_eq!(said(&posts).len(), n);
    on(
        k::APPROVAL_REQUESTED,
        "ap2",
        json!({ "runId": "r2", "title": "Go" }),
    )
    .await;
    assert_eq!(said(&posts).len(), n + 1);
    let mut r = says("U1", "2", "why?");
    r.channel = Some("C2".into());
    r.thread = format!("100.{}", n + 1);
    let say = take(&svc, &cfg, &r).await.unwrap().unwrap();
    assert!(say.contains("no issue or pull request yet"), "{say}");
}

#[test]
fn issue_links_of_every_forge() {
    let t = |u: &str| take::target(u).map(|(h, p, n)| format!("{h} {p} {n}"));
    for (url, want) in [
        (ISSUE, "github.com acme/api 7"),
        ("https://codeberg.org/a/b/pulls/3#c", "codeberg.org a/b 3"),
        (
            "https://GitLab.com/g/sub/p/-/merge_requests/4",
            "gitlab.com g/sub/p 4",
        ),
    ] {
        assert_eq!(t(url).as_deref(), Some(want));
    }
    for no in [
        "http://github.com/a/b/issues/1",
        "https://github.com/a/issues/1",
        "https://x/a/b/c/1",
    ] {
        assert_eq!(t(no), None, "{no}");
    }
}

/// The whole round trip over a real socket.
#[tokio::test]
async fn a_question_goes_out_and_its_reply_comes_back() {
    let (svc, _gh, _dir) = setup().await;
    let core = svc.core().clone();
    for (k, v) in [
        (settings::CHAT_REPLIES, "on"),
        (settings::CHAT_CHANNEL, "C1"),
        (settings::CHAT_PEOPLE, "U1=Ana"),
    ] {
        core.store().set_setting(k, v).await.unwrap();
    }
    let cfg = Config::wanted(&core).await.unwrap().unwrap();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let socket = format!("ws://{}/link?ticket=t", l.local_addr().unwrap());
    let (api, posts) = web_api(socket).await;
    let api = Arc::new(api);
    let client = {
        let (svc, cfg, api) = (svc.clone(), cfg.clone(), api.clone());
        tokio::spawn(async move {
            let mut last = String::new();
            let r = slack::run(&svc, &cfg, &api, &mut last).await;
            (r.map_err(|e| format!("{e:#}")), last)
        })
    };
    let (io, _) = l.accept().await.unwrap();
    let mut ws = tokio_tungstenite::accept_async(io).await.unwrap();
    let text = |v: Value| Message::Text(v.to_string().into());
    ws.send(text(json!({ "type": "hello" }))).await.unwrap();

    let until = async |n: usize| {
        for _ in 0..200 {
            if posts.lock().unwrap().len() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("{n} posts expected, got {:?}", said(&posts));
    };
    asks(&core, "").await;
    post_question(&core, &cfg, api.as_ref()).await.unwrap();
    assert_eq!(posts.lock().unwrap()[0].0, "Bearer xoxb-1");
    let event = json!({ "type": "message", "channel": "C1", "user": "U1", "ts": "5",
                        "thread_ts": "100.1", "text": "Allow once" });
    let env = json!({ "type": "events_api", "envelope_id": "e1", "payload": { "event": event } });
    ws.send(text(env)).await.unwrap();
    let ack = ws.next().await.unwrap().unwrap();
    assert_eq!(ack.to_text().unwrap(), r#"{"envelope_id":"e1"}"#);
    until(2).await;
    assert_eq!(said(&posts)[1], "Answered.");
    assert_eq!(answers(&core).await.len(), 1);

    ws.send(text(json!({ "type": "disconnect" })))
        .await
        .unwrap();
    let (r, last) = client.await.unwrap();
    assert_eq!((r, last.as_str()), (Ok(()), "connected"));
}
