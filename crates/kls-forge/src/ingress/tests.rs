use super::*;
use crate::fake::{FakeExec, FakeGh};
use crate::forge::{Connection, ForgeKind};
use crate::{LocalGh, Service};
use hmac::{Hmac, Mac};
use kls_core::github::kinds;
use kls_store::audit::LedgerQuery;
use kls_store::github::{GhOrg, GhRepo, Mirroring};
use serde_json::{Value, json};
use std::sync::Arc;

const MASTER: [u8; 32] = [7; 32];
const COMMITS: &str = "/repos/acme/api/commits?sha=main&per_page=20";

async fn core() -> (Core, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    (core, dir)
}

async fn managed(core: &Core, full: &str) {
    let (owner, name) = full.rsplit_once('/').unwrap();
    let s = core.store();
    s.gh_upsert_org(&GhOrg {
        login: owner.into(),
        managed: true,
        enabled: true,
        ..Default::default()
    })
    .await
    .unwrap();
    s.gh_upsert_repo(&GhRepo {
        full_name: full.into(),
        owner: owner.into(),
        name: name.into(),
        default_branch: "main".into(),
        ..Default::default()
    })
    .await
    .unwrap();
    s.gh_set_repo_managed(full, true).await.unwrap();
    let off = Mirroring {
        pulls: false,
        issues: false,
        labels: false,
    };
    s.gh_set_repo_mirroring(full, off).await.unwrap();
}

fn service(core: &Core, gh: &Arc<FakeGh>) -> Arc<Service> {
    Service::new(
        core.clone(),
        LocalGh::new(Arc::new(FakeExec {
            auth: Some(true),
            gh: gh.clone(),
        })),
    )
}

fn config(public: &str) -> Config {
    Config {
        on: true,
        listen: "127.0.0.1:0".into(),
        public: Some(PublicBase::parse(public).unwrap()),
        tls: Tls::Http,
        cert_file: String::new(),
        key_file: String::new(),
        generation: 1,
    }
}

/// A receiver on a real socket; returns its address.
async fn listening(svc: &Arc<Service>, cfg: Config) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}", l.local_addr().unwrap());
    let app = Receiver::new(svc.clone(), cfg, MASTER.to_vec().into()).router();
    tokio::spawn(server::serve(l, None, app));
    at
}

fn sign(path: &str, body: &str) -> String {
    let secret = secret::derive(&MASTER, path, 1);
    let mut m = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    m.update(body.as_bytes());
    format!("sha256={}", hex::encode(m.finalize().into_bytes()))
}

async fn post(at: &str, path: &str, event: &str, sig: Option<&str>, body: &str) -> (u16, String) {
    let mut r = reqwest::Client::new()
        .post(format!("{at}{path}"))
        .header("x-github-event", event)
        .header("x-github-delivery", "d-1")
        .body(body.to_string());
    if let Some(s) = sig {
        r = r.header("x-hub-signature-256", s);
    }
    let r = r.send().await.unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

/// (target, outcome) of every delivery in the ledger, oldest first.
async fn audited(core: &Core) -> Vec<(String, String)> {
    let mut v: Vec<_> = core
        .audit_entries(&LedgerQuery::default())
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.msg.contains("webhook.deliver"))
        .map(|e| (e.seq, e.msg))
        .collect();
    v.sort();
    v.into_iter()
        .map(|(_, m)| {
            let w: Vec<&str> = m.split(' ').collect();
            (w[2].to_string(), w[3].to_string())
        })
        .collect()
}

fn kinds_in(rx: &mut tokio::sync::broadcast::Receiver<kls_store::Event>) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(e) = rx.try_recv() {
        out.push(e.kind);
    }
    out
}

#[test]
fn a_path_comes_from_the_repository_alone() {
    let gh = Connection::github_com();
    assert_eq!(
        hook_path(&gh, "Acme/Api"),
        "/hooks/github/github.com/acme/api"
    );
    let gl = Connection::new(ForgeKind::Gitlab, "gitlab.acme.dev", "t").unwrap();
    assert_eq!(
        hook_path(&gl, "gitlab.acme.dev/team/sub/api"),
        "/hooks/gitlab/gitlab.acme.dev/team/sub/api"
    );
}

#[test]
fn the_public_address_is_a_host_and_port() {
    let ok = |s: &str| PublicBase::parse(s).unwrap().as_str().to_string();
    assert_eq!(ok("http://203.0.113.7:7480/"), "http://203.0.113.7:7480");
    assert_eq!(ok("https://Hooks.Example.com"), "https://hooks.example.com");
    assert_eq!(ok("http://[2001:db8::1]:7480"), "http://[2001:db8::1]:7480");
    let private = |s: &str| PublicBase::parse(s).unwrap().private();
    for far in [
        "http://203.0.113.7:7480",
        "https://hooks.example.com",
        "http://[2001:db8::1]",
        "http://100.128.0.1",
    ] {
        assert_eq!(private(far), None);
    }
    for near in [
        "http://192.168.1.4:7480",
        "http://localhost",
        "http://[fd00::1]",
    ] {
        assert!(private(near).is_some(), "{near}");
    }
    assert!(
        private("http://100.64.0.9")
            .unwrap()
            .contains("carrier-grade")
    );
    for bad in [
        "203.0.113.7",
        "ftp://a.example",
        "https://u:p@a.example",
        "https://a.example/hooks",
        "https://a.example/?x=1",
    ] {
        assert!(PublicBase::parse(bad).is_err(), "{bad}");
    }
}

#[tokio::test]
async fn secrets_are_derived_per_path_and_generation() {
    let a = secret::derive(&MASTER, "/hooks/github/github.com/acme/api", 1);
    assert_eq!(a.len(), 64);
    assert_eq!(
        a,
        secret::derive(&MASTER, "/hooks/github/github.com/acme/api", 1)
    );
    assert_ne!(
        a,
        secret::derive(&MASTER, "/hooks/github/github.com/acme/web", 1)
    );
    assert_ne!(
        a,
        secret::derive(&MASTER, "/hooks/github/github.com/acme/api", 2)
    );
    assert_ne!(
        a,
        secret::derive(&[8; 32], "/hooks/github/github.com/acme/api", 1)
    );

    // The master key is made once and stored sealed.
    let (core, dir) = core().await;
    kls_core::vault::install_vault(
        &core,
        kls_vault::KeyBackend::File(dir.path().join("vault.key")),
    )
    .await
    .unwrap();
    let k = secret::master(&core).await.unwrap();
    assert_eq!(*k, *secret::master(&core).await.unwrap());
    let stored = core
        .store()
        .setting("vault.blob.ingress.master")
        .await
        .unwrap()
        .unwrap();
    assert!(!stored.contains(&hex::encode(&*k)));
}

#[tokio::test]
async fn a_caller_without_the_secret_learns_nothing() {
    let (core, _d) = core().await;
    managed(&core, "acme/api").await;
    let svc = service(&core, &FakeGh::new());
    let at = listening(&svc, config("http://203.0.113.7:7480")).await;
    let real = "/hooks/github/github.com/acme/api";
    let other = "/hooks/github/github.com/acme/none";
    let wrong = format!("sha256={}", "0".repeat(64));
    let first = post(&at, real, "push", None, "{}").await;
    assert_eq!(first.0, 401);
    assert_eq!(post(&at, other, "push", None, "{}").await, first);
    assert_eq!(post(&at, real, "push", Some(&wrong), "{}").await, first);
    // Signed for another repository, or another body.
    assert_eq!(
        post(&at, real, "push", Some(&sign(other, "{}")), "{}").await,
        first
    );
    assert_eq!(
        post(&at, real, "push", Some(&sign(real, "{}")), "{ }").await,
        first
    );
    assert!(svc.poll_woken().await.unwrap().is_none());
    // Five refusals, one ledger entry.
    assert_eq!(
        audited(&core).await,
        [("unproven".into(), "refused".into())]
    );
    // Proven, but not managed.
    let (status, _) = post(&at, other, "push", Some(&sign(other, "{}")), "{}").await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn a_delivery_reads_its_repository_and_emits_once() {
    let (core, _d) = core().await;
    managed(&core, "acme/api").await;
    managed(&core, "acme/web").await;
    let gh = FakeGh::new();
    gh.on(
        "GET",
        COMMITS,
        200,
        json!([{"sha": "c1", "commit": {"message": "one"}}]),
    );
    let svc = service(&core, &gh);
    svc.poll_once().await.unwrap();
    gh.on(
        "GET",
        COMMITS,
        200,
        json!([{"sha": "c2", "commit": {"message": "two"}}, {"sha": "c1", "commit": {"message": "one"}}]),
    );
    gh.on(
        "GET",
        "/repos/acme/api/compare/c1...c2",
        200,
        json!({"files": []}),
    );
    let at = listening(&svc, config("http://203.0.113.7:7480")).await;
    let path = "/hooks/github/github.com/acme/api";
    // What the payload claims is never read.
    let body = r#"{"repository":{"full_name":"acme/web"},"after":"evil"}"#;
    let mut rx = core.subscribe();
    gh.clear_calls();
    assert_eq!(
        post(&at, path, "push", Some(&sign(path, body)), body)
            .await
            .0,
        202
    );
    let seen: Vec<kls_store::Event> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
    let ev = seen.iter().find(|e| e.kind == kinds::WEBHOOK).unwrap();
    let d: Value = serde_json::from_str(&ev.data_json).unwrap();
    assert_eq!(ev.subject, "acme/api");
    assert_eq!(
        (&d["event"], &d["delivery"]),
        (&json!("push"), &json!("d-1"))
    );

    let rep = svc.poll_woken().await.unwrap().unwrap();
    assert_eq!((rep.repos, rep.events), (1, 1), "{rep:?}");
    assert!(gh.calls().iter().all(|c| !c.path.contains("acme/web")));
    assert!(kinds_in(&mut rx).contains(&kinds::PUSH.to_string()));
    // The timer's pass finds nothing left to say.
    assert_eq!(svc.poll_once().await.unwrap().events, 0);
    assert!(!kinds_in(&mut rx).contains(&kinds::PUSH.to_string()));

    // The same delivery again, whatever its unsigned id says: no read.
    assert_eq!(
        post(&at, path, "push", Some(&sign(path, body)), body)
            .await
            .0,
        200
    );
    assert!(svc.poll_woken().await.unwrap().is_none());
    // A ping proves the address and reads nothing.
    assert_eq!(
        post(&at, path, "ping", Some(&sign(path, "{}")), "{}")
            .await
            .0,
        202
    );
    assert!(svc.poll_woken().await.unwrap().is_none());
    let api = |o: &str| ("acme/api".to_string(), o.to_string());
    assert_eq!(audited(&core).await, [api("woken"), api("ping")]);
}

#[tokio::test]
async fn a_stopped_factory_refuses_deliveries() {
    let (core, _d) = core().await;
    managed(&core, "acme/api").await;
    let svc = service(&core, &FakeGh::new());
    let at = listening(&svc, config("http://203.0.113.7:7480")).await;
    let path = "/hooks/github/github.com/acme/api";
    let sig = sign(path, "{}");
    core.set_factory_stopped(true, "test").await.unwrap();
    assert_eq!(post(&at, path, "push", Some(&sig), "{}").await.0, 503);
    assert!(svc.poll_woken().await.unwrap().is_none());
    assert_eq!(
        audited(&core).await,
        [("acme/api".into(), "refused".into())]
    );
    // Sent again once it runs: taken, not mistaken for a repeat.
    core.set_factory_stopped(false, "").await.unwrap();
    assert_eq!(post(&at, path, "push", Some(&sig), "{}").await.0, 202);
    // Stopped between the delivery and the read: kept for later.
    core.set_factory_stopped(true, "test").await.unwrap();
    assert!(svc.poll_woken().await.unwrap().unwrap().refused.is_some());
    core.set_factory_stopped(false, "").await.unwrap();
    assert_eq!(svc.poll_woken().await.unwrap().unwrap().repos, 1);
}

#[tokio::test]
async fn gitlab_tokens_need_an_https_address() {
    let (core, _d) = core().await;
    let svc = service(&core, &FakeGh::new());
    let conn = svc
        .add_connection(ForgeKind::Gitlab, "gitlab.acme.dev", "", "cli")
        .await
        .unwrap();
    managed(&core, "gitlab.acme.dev/team/api").await;
    let path = hook_path(&conn, "gitlab.acme.dev/team/api");
    let token = secret::derive(&MASTER, &path, 1);
    let send = async |at: &str, token: &str| {
        reqwest::Client::new()
            .post(format!("{at}{path}"))
            .header("x-gitlab-token", token)
            .header("x-gitlab-event", "Push Hook")
            .body("{}")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    };
    let plain = listening(&svc, config("http://203.0.113.7:7480")).await;
    assert_eq!(send(&plain, &token).await, 401);
    let proxied = listening(&svc, config("https://hooks.example.com")).await;
    assert_eq!(send(&proxied, "wrong").await, 401);
    assert_eq!(send(&proxied, &token).await, 202);
}

#[tokio::test]
async fn an_oversized_body_is_cut_off() {
    let (core, _d) = core().await;
    let svc = service(&core, &FakeGh::new());
    let r = Receiver::new(
        svc,
        config("http://203.0.113.7:7480"),
        MASTER.to_vec().into(),
    );
    let chunk = axum::body::Bytes::from(vec![b'x'; 1024 * 1024]);
    let body = futures::stream::iter((0..40).map(move |_| Ok::<_, std::io::Error>(chunk.clone())));
    let req = axum::http::Request::post("/hooks/github/github.com/acme/api")
        .header("x-hub-signature-256", format!("sha256={}", "0".repeat(64)))
        .body(axum::body::Body::from_stream(body))
        .unwrap();
    let res = tower::ServiceExt::oneshot(r.router(), req).await.unwrap();
    assert_eq!(res.status().as_u16(), 413);
}

#[tokio::test]
async fn the_listener_follows_the_settings() {
    let (core, dir) = core().await;
    kls_core::vault::install_vault(
        &core,
        kls_vault::KeyBackend::File(dir.path().join("vault.key")),
    )
    .await
    .unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let set = async |k: &str, v: &str| {
        core.store().set_setting(k, v).await.unwrap();
    };
    let saved = async || {
        core.emit(kls_core::audit::kinds::SETTINGS_SAVED, "t", &json!({}))
            .await
            .unwrap();
    };
    let mut rx = core.subscribe();
    let mut state = async || loop {
        let e = tokio::time::timeout(std::time::Duration::from_secs(20), rx.recv())
            .await
            .expect("a listener event")
            .unwrap();
        if e.kind == kinds::INGRESS {
            let d: Value = serde_json::from_str(&e.data_json).unwrap();
            return d["state"].as_str().unwrap().to_string();
        }
    };
    set(settings::INGRESS, "on").await;
    set(settings::INGRESS_LISTEN, &format!("127.0.0.1:{port}")).await;
    set(settings::INGRESS_TLS, "cert").await;
    start(&service(&core, &FakeGh::new()));
    assert_eq!(state().await, "failed", "no certificate given");
    set(settings::INGRESS_TLS, "insecure_ssl").await;
    saved().await;
    assert_eq!(state().await, "listening");
    let https = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let url = format!("https://127.0.0.1:{port}/hooks/github/github.com/acme/api");
    let res = https.post(&url).body("{}").send().await.unwrap();
    assert_eq!(res.status().as_u16(), 401);
    set(settings::INGRESS, "off").await;
    saved().await;
    assert_eq!(state().await, "stopped");
    assert!(https.post(&url).send().await.is_err());
}

#[tokio::test]
async fn the_hook_to_add_by_hand_matches_what_is_accepted() {
    let (core, dir) = core().await;
    kls_core::vault::install_vault(
        &core,
        kls_vault::KeyBackend::File(dir.path().join("vault.key")),
    )
    .await
    .unwrap();
    managed(&core, "Acme/api").await;
    let svc = service(&core, &FakeGh::new());
    let why = |e: anyhow::Error| format!("{e:#}");
    assert!(why(Hook::of(&svc, "acme/web").await.unwrap_err()).contains("not a managed"));
    assert!(why(Hook::of(&svc, "acme/api").await.unwrap_err()).contains("public address"));
    let set = async |k: &str, v: &str| core.store().set_setting(k, v).await.unwrap();
    set(settings::INGRESS_PUBLIC, "http://203.0.113.7:7480").await;
    let h = Hook::of(&svc, "acme/api").await.unwrap();
    assert_eq!(
        h.url,
        "http://203.0.113.7:7480/hooks/github/github.com/acme/api"
    );
    assert_eq!(
        h.settings_url,
        "https://github.com/Acme/api/settings/hooks/new"
    );
    assert!(h.verify_tls && !h.on);
    let s = h.reveal(&core, "cli").await.unwrap();
    let k = secret::master(&core).await.unwrap();
    assert_eq!(
        s,
        secret::derive(&k, "/hooks/github/github.com/acme/api", 1)
    );
    let ledger = core.audit_entries(&LedgerQuery::default()).await.unwrap();
    assert!(
        ledger
            .iter()
            .any(|e| e.msg.contains("webhook.reveal_secret"))
    );
    assert!(
        ledger
            .iter()
            .all(|e| !format!("{e:?}").contains(s.as_str()))
    );

    let conn = svc
        .add_connection(ForgeKind::Gitlab, "gitlab.acme.dev", "", "cli")
        .await
        .unwrap();
    managed(&core, "gitlab.acme.dev/team/api").await;
    let of = kls_store::github::RepoForge {
        connection: conn.id,
        forge_full_name: "team/api".into(),
        ..Default::default()
    };
    core.store()
        .gh_set_repo_forge("gitlab.acme.dev/team/api", &of)
        .await
        .unwrap();
    let gl = Hook::of(&svc, "gitlab.acme.dev/team/api").await;
    assert!(why(gl.unwrap_err()).contains("https"));
}

mod reconciling {
    use super::*;
    use crate::fake::FakeGateway;
    use crate::ingress::reconcile::{Action, Need, apply, ask, last_taken, plan, refused, remove};
    use crate::{CliKind, Route};

    const HOOKS: &str = "/repos/acme/api/hooks";
    const LIST: &str = "/repos/acme/api/hooks?per_page=100";
    const URL: &str = "http://203.0.113.7:7480/hooks/github/github.com/acme/api";

    async fn set(core: &Core, k: &str, v: &str) {
        core.store().set_setting(k, v).await.unwrap();
    }

    async fn ready() -> (Core, tempfile::TempDir) {
        let (core, dir) = core().await;
        kls_core::vault::install_vault(
            &core,
            kls_vault::KeyBackend::File(dir.path().join("vault.key")),
        )
        .await
        .unwrap();
        managed(&core, "acme/api").await;
        set(&core, settings::INGRESS_PUBLIC, "http://203.0.113.7:7480").await;
        set(&core, settings::INGRESS, "on").await;
        (core, dir)
    }

    /// The hook GitHub reports: no secret, events in its own order.
    fn github(id: i64, url: &str) -> Value {
        let mut events = hook::events(crate::forge::Dialect::GitHub).to_vec();
        events.reverse();
        json!({ "id": id, "name": "web", "active": true, "events": events,
                "config": { "url": url, "content_type": "json", "insecure_ssl": "0",
                            "secret": "********" },
                "last_response": { "code": 202, "status": "active", "message": "OK" } })
    }

    fn writes(gh: &FakeGh) -> Vec<(String, String)> {
        gh.calls()
            .into_iter()
            .filter(|c| !matches!(c.method.as_str(), "" | "GET"))
            .map(|c| (c.method, c.path))
            .collect()
    }

    #[tokio::test]
    async fn existing_webhooks_keep_only_the_host_of_their_address() {
        let (core, _dir) = ready().await;
        let gh = FakeGh::new();
        let svc = service(&core, &gh);
        let chat = github(1, "https://chat.example/services/T0/s3cret");
        gh.on("GET", LIST, 200, json!([chat, github(9, URL)]));
        let c = svc.client_conn(&Connection::github_com()).await.unwrap();
        let got = reconcile::existing(&c, "acme/api", "cli").await.unwrap();
        let brief: Vec<_> = got.iter().map(|w| (w.host.as_str(), w.keleustes)).collect();
        assert_eq!(brief, [("chat.example", false), ("203.0.113.7", true)]);
        assert!(got[0].active && got[0].events.iter().any(|e| e == "push"));
        assert!(!serde_json::to_string(&got).unwrap().contains("s3cret"));
    }

    #[tokio::test]
    async fn a_hook_is_added_once_and_then_edited() {
        let (core, _dir) = ready().await;
        let gh = FakeGh::new();
        let svc = service(&core, &gh);
        let foreign = github(1, "https://ci.example/hooks");
        gh.on("GET", LIST, 200, json!([foreign]));
        gh.on("POST", HOOKS, 201, github(9, URL));

        assert_eq!(plan(&svc, "acme/api", "cli").await.action, Action::Add);
        assert!(writes(&gh).is_empty());
        assert_eq!(
            apply(&svc, "acme/api", false, "cli").await.action,
            Action::Add
        );
        assert_eq!(writes(&gh), [("POST".into(), HOOKS.into())]);
        let call = gh.calls().into_iter().find(|c| c.method == "POST").unwrap();
        let sent: Value = serde_json::from_str(call.stdin.as_deref().unwrap()).unwrap();
        let k = secret::master(&core).await.unwrap();
        let s = secret::derive(&k, "/hooks/github/github.com/acme/api", 1);
        assert_eq!(sent["config"]["secret"], s.as_str());
        assert_eq!(sent["config"]["url"], URL);
        // The secret is on stdin only: not in argv, the ledger or the settings.
        assert!(call.args.iter().all(|a| !a.contains(s.as_str())));
        let ledger = core.audit_entries(&LedgerQuery::default()).await.unwrap();
        assert!(ledger.iter().any(|e| e.msg.contains(HOOKS)));
        assert!(!format!("{ledger:?}").contains(s.as_str()));
        let kept = core.store().setting(reconcile::APPLIED).await.unwrap();
        assert!(!kept.unwrap().contains(s.as_str()));

        // Applied again, nothing is sent.
        gh.on("GET", LIST, 200, json!([foreign, github(9, URL)]));
        gh.clear_calls();
        let again = apply(&svc, "acme/api", false, "cli").await;
        assert_eq!(again.action, Action::Nothing { id: 9 });
        assert!(again.forge_says == "202 OK" && !again.failing);
        for (last, failing) in [
            (
                json!({ "code": null, "status": "unused", "message": null }),
                false,
            ),
            (
                json!({ "code": null, "status": "timeout", "message": null }),
                true,
            ),
            (
                json!({ "code": 502, "status": "x", "message": "Bad Gateway" }),
                true,
            ),
            (
                json!({ "code": 503, "status": "x", "message": "stopped" }),
                false,
            ),
        ] {
            let mut h = github(9, URL);
            h["last_response"] = last;
            gh.on("GET", LIST, 200, json!([foreign, h]));
            let s = plan(&svc, "acme/api", "cli").await;
            assert_eq!((s.action, s.failing), (Action::Nothing { id: 9 }, failing));
        }
        assert!(writes(&gh).is_empty());

        // A new address and a new secret edit the same hook.
        let one = format!("{HOOKS}/9");
        for (k, v, why) in [
            (
                settings::INGRESS_PUBLIC,
                "http://198.51.100.1:7480",
                "delivers to http://203.0.113.7:7480",
            ),
            (settings::INGRESS_GENERATION, "2", "older secret"),
        ] {
            set(&core, k, v).await;
            let now = "http://198.51.100.1:7480/hooks/github/github.com/acme/api";
            gh.on("PATCH", &one, 200, github(9, now));
            gh.clear_calls();
            let Action::Update { id: 9, why: got } =
                apply(&svc, "acme/api", false, "cli").await.action
            else {
                panic!("{k}");
            };
            assert!(got[0].contains(why), "{got:?}");
            let ping = ("POST".to_string(), format!("{one}/pings"));
            assert_eq!(writes(&gh), [("PATCH".into(), one.clone()), ping]);
            gh.on("GET", LIST, 200, json!([foreign, github(9, now)]));
        }

        // So does an edit someone made on the forge.
        let now = "http://198.51.100.1:7480/hooks/github/github.com/acme/api";
        let mut off = github(9, now);
        off["active"] = json!(false);
        gh.on("GET", LIST, 200, json!([foreign, off]));
        let Action::Update { why, .. } = plan(&svc, "acme/api", "cli").await.action else {
            panic!()
        };
        assert_eq!(why, ["is switched off"]);

        gh.on("DELETE", &one, 204, Value::Null);
        gh.clear_calls();
        assert!(remove(&svc, "acme/api", "cli").await.unwrap());
        assert_eq!(writes(&gh), [("DELETE".into(), one)]);
        gh.on("GET", LIST, 200, json!([foreign]));
        assert!(!remove(&svc, "acme/api", "cli").await.unwrap());
    }

    #[tokio::test]
    async fn a_hook_we_did_not_write_is_taken_over_only_when_asked() {
        let (core, _dir) = ready().await;
        let gh = FakeGh::new();
        let svc = service(&core, &gh);
        // Entered by hand from `webhooks show`: ours, its secret unknown.
        gh.on("GET", LIST, 200, json!([github(4, URL)]));
        let Action::Update { id: 4, why } = plan(&svc, "acme/api", "cli").await.action else {
            panic!()
        };
        assert_eq!(why, ["may have another secret"]);

        let theirs = "http://192.0.2.9:7480/hooks/github/github.com/acme/api";
        gh.on("GET", LIST, 200, json!([github(5, theirs)]));
        gh.on("PATCH", &format!("{HOOKS}/5"), 200, github(5, URL));
        let s = apply(&svc, "acme/api", false, "cli").await;
        assert!(matches!(s.action, Action::Elsewhere { id: 5, .. }));
        assert!(!remove(&svc, "acme/api", "cli").await.unwrap());
        assert!(writes(&gh).is_empty());
        let s = apply(&svc, "acme/api", true, "cli").await;
        assert!(matches!(s.action, Action::Update { id: 5, .. }));
        assert_eq!(gh.count("PATCH", &format!("{HOOKS}/5")), 1);
    }

    #[tokio::test]
    async fn what_stops_a_change_is_said() {
        let (core, _dir) = ready().await;
        let gh = FakeGh::new();
        let svc = service(&core, &gh);
        let why = async |caller: &str| match apply(&svc, "acme/api", false, caller).await.action {
            Action::Blocked { why, .. } => why,
            a => panic!("{a:?}"),
        };
        // GitHub answers 404 to someone who is not an administrator.
        assert!(why("cli").await.contains("administrator"));
        gh.on("GET", LIST, 200, json!([]));
        gh.on("POST", HOOKS, 403, json!({ "message": "Forbidden" }));
        assert!(why("cli").await.contains("webhooks show acme/api"));

        // A stopped factory lets a person through, not automation.
        core.set_factory_stopped(true, "test").await.unwrap();
        gh.clear_calls();
        why("engine").await;
        assert!(writes(&gh).is_empty());

        set(&core, settings::INGRESS, "off").await;
        assert!(why("cli").await.contains("deliveries are off"));
        assert!(writes(&gh).is_empty());
        assert_eq!(last_taken(&core, "acme/api").await.unwrap(), None);
        core.emit(kinds::WEBHOOK, "acme/api", &json!({}))
            .await
            .unwrap();
        assert!(last_taken(&core, "Acme/api").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn a_refusal_is_kept_and_asked_about_once() {
        let (core, _dir) = ready().await;
        let gh = FakeGh::new();
        let svc = service(&core, &gh);
        let need = async |svc: &Service| match apply(svc, "acme/api", false, "cli").await.action {
            Action::Blocked { need, .. } => need,
            a => panic!("{a:?}"),
        };
        assert_eq!(need(&svc).await, Need::Admin);
        let at = async || refused(&core).await.unwrap().get("acme/api").cloned();
        assert_eq!(at().await.as_deref(), Some(""));
        let issue = "https://github.com/acme/api/issues/3";
        let issues = "/repos/acme/api/issues";
        gh.on(
            "POST",
            issues,
            201,
            json!({ "number": 3, "html_url": issue }),
        );
        for _ in 0..2 {
            assert_eq!(ask(&svc, "acme/api", "cli").await.unwrap(), issue);
        }
        assert_eq!(gh.count("POST", issues), 1);
        let call = gh.calls().into_iter().find(|c| c.path == issues).unwrap();
        let sent = format!("{call:?}");
        let k = secret::master(&core).await.unwrap();
        let s = secret::derive(&k, "/hooks/github/github.com/acme/api", 1);
        assert!(sent.contains("settings/hooks/new"), "{sent}");
        assert!(!sent.contains(s.as_str()) && !sent.contains("203.0.113.7"));
        // Refused again, the issue is still known.
        need(&svc).await;
        assert_eq!(at().await.as_deref(), Some(issue));

        gh.on("GET", LIST, 200, json!([]));
        gh.on("POST", HOOKS, 201, github(9, URL));
        apply(&svc, "acme/api", false, "cli").await;
        assert_eq!(at().await, None);
    }

    /// A gh whose token has only these scopes.
    struct Scoped(FakeExec);

    #[async_trait::async_trait]
    impl crate::exec::Exec for Scoped {
        async fn exec(
            &self,
            program: &str,
            args: &[String],
            stdin: Option<&str>,
        ) -> anyhow::Result<crate::GhOutput> {
            if args.starts_with(&["auth".to_string(), "status".to_string()]) {
                return Ok(crate::GhOutput {
                    stdout: "github.com\n  ✓ Logged in to github.com account ana (keyring)\n  \
                             - Active account: true\n  - Token scopes: 'public_repo'\n"
                        .into(),
                    ..Default::default()
                });
            }
            self.0.exec(program, args, stdin).await
        }
    }

    #[tokio::test]
    async fn a_missing_scope_names_the_command() {
        let (core, _dir) = ready().await;
        let gh = FakeGh::new();
        let exec = Scoped(FakeExec {
            auth: Some(true),
            gh,
        });
        let svc = Service::new(core.clone(), LocalGh::new(Arc::new(exec)));
        let Action::Blocked { why, need } = plan(&svc, "acme/api", "cli").await.action else {
            panic!()
        };
        assert_eq!(need, Need::Scope, "{why}");
        assert!(why.ends_with("gh auth refresh --hostname github.com -s admin:repo_hook"));
        // Looking is not asking: only apply keeps a refusal.
        assert!(refused(&core).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn hooks_ask_for_the_chosen_events() {
        let (core, _dir) = ready().await;
        let svc = service(&core, &FakeGh::new());
        let events = async || Hook::of(&svc, "acme/api").await.map(|h| h.events);
        assert_eq!(events().await.unwrap().len(), 13);
        set(&core, settings::INGRESS_EVENTS, "triggers, release").await;
        let own = ["pull_request", "issues", "issue_comment", "release"];
        assert_eq!(events().await.unwrap(), own);
        let w = kls_store::engine::Workflow {
            id: "w1".into(),
            slug: "w1".into(),
            name: "w1".into(),
            origin: "user".into(),
            draft_version: 1,
            ..Default::default()
        };
        let v = kls_store::engine::WorkflowVersion {
            workflow_id: "w1".into(),
            version: 1,
            status: "draft".into(),
            ..Default::default()
        };
        core.store().insert_workflow(&w, &v).await.unwrap();
        let t = kls_store::engine::ScheduleSpec {
            id: "t1".into(),
            node_id: "a".into(),
            kind: "webhook".into(),
            config_json: json!({ "event": "push" }).to_string(),
            ..Default::default()
        };
        assert!(
            core.store()
                .publish_version("w1", 1, "", &[t])
                .await
                .unwrap()
        );
        assert_eq!(events().await.unwrap()[0], "push");
        set(&core, settings::INGRESS_EVENTS, "triggers, pushes").await;
        let e = events().await.unwrap_err().to_string();
        assert!(e.contains("\"pushes\""), "{e}");
    }

    #[tokio::test]
    async fn a_repository_with_a_working_webhook_is_polled_less() {
        let (core, _dir) = ready().await;
        managed(&core, "acme/web").await;
        let gh = FakeGh::new();
        let svc = service(&core, &gh);
        gh.on("GET", LIST, 200, json!([]));
        gh.on("POST", HOOKS, 201, github(9, URL));
        apply(&svc, "acme/api", false, "cli").await;
        for r in ["api", "web"] {
            gh.on("GET", &COMMITS.replace("api", r), 200, json!([]));
        }
        let hour = 3_600_000;
        let polled = async |interval: i64| {
            let rep = svc.poll_due(interval).await.unwrap();
            assert!(rep.errors.is_empty(), "{rep:?}");
            rep.repos
        };
        // Added, but nothing has arrived yet.
        assert_eq!((polled(hour).await, polled(hour).await), (2, 2));
        svc.wake_repo("acme/api");
        assert_eq!(polled(hour).await, 1);
        // Its turn comes, and a person's refresh reads everything.
        assert_eq!(polled(0).await, 2);
        assert_eq!(svc.poll_once().await.unwrap().repos, 2);
        // Fewer events than the poller reads, another address, or off.
        for (k, v, back) in [
            (
                settings::INGRESS_PUBLIC,
                "http://198.51.100.1",
                "http://203.0.113.7:7480",
            ),
            (settings::INGRESS, "off", "on"),
        ] {
            set(&core, k, v).await;
            assert_eq!(polled(hour).await, 2, "{k}");
            set(&core, k, back).await;
        }
        assert_eq!(polled(hour).await, 1);
        // Board cards are written by the timer's pass.
        let i = kls_store::github::GhIssue {
            repo: "acme/api".into(),
            number: 7,
            state: "open".into(),
            ..Default::default()
        };
        core.store().gh_upsert_issue(&i).await.unwrap();
        core.store()
            .gh_link_issue_card("acme/api", 7, "c1")
            .await
            .unwrap();
        assert_eq!(polled(hour).await, 2);
    }

    async fn on_forge(svc: &Service, kind: ForgeKind, key: &str) {
        let (host, name) = key.split_once('/').unwrap();
        let conn = svc.add_connection(kind, host, "", "cli").await.unwrap();
        managed(svc.core(), key).await;
        let of = kls_store::github::RepoForge {
            connection: conn.id,
            forge_full_name: name.into(),
            ..Default::default()
        };
        svc.core()
            .store()
            .gh_set_repo_forge(key, &of)
            .await
            .unwrap();
    }

    /// Gitea and Forgejo ignore the secret in an edit.
    #[tokio::test]
    async fn gitea_hooks_are_replaced_not_edited() {
        let (core, _dir) = ready().await;
        let tea = FakeGh::with_cli(Route::Local, CliKind::Tea);
        tea.set_tea_hosts(&["codeberg.org"]);
        let svc = service(&core, &tea);
        let key = "codeberg.org/ana/app";
        on_forge(&svc, ForgeKind::Forgejo, key).await;
        let hooks = "/repos/ana/app/hooks";
        let list = format!("{hooks}?limit=50");
        let of = |id: i64| {
            json!({ "id": id, "type": "gitea", "active": true, "events": ["push"],
                    "config": { "content_type": "json",
                        "url": "http://203.0.113.7:7480/hooks/forgejo/codeberg.org/ana/app" } })
        };
        tea.on("GET", &list, 200, json!([]));
        tea.on("POST", hooks, 201, of(3));
        assert_eq!(apply(&svc, key, false, "cli").await.action, Action::Add);
        // The forge kept fewer events than asked: that is its answer, not drift.
        tea.on("GET", &list, 200, json!([of(3)]));
        let s = plan(&svc, key, "cli").await;
        assert_eq!(s.action, Action::Nothing { id: 3 });

        set(&core, settings::INGRESS_GENERATION, "2").await;
        let old = format!("{hooks}/3");
        tea.clear_calls();
        let s = apply(&svc, key, false, "cli").await;
        assert!(matches!(s.action, Action::Blocked { .. }));
        assert_eq!(writes(&tea), [("DELETE".to_string(), old.clone())]);
        tea.on("DELETE", &old, 204, Value::Null);
        tea.on("POST", hooks, 201, of(4));
        tea.clear_calls();
        apply(&svc, key, false, "cli").await;
        assert_eq!(
            writes(&tea),
            [("DELETE".into(), old), ("POST".into(), hooks.to_string())]
        );
        tea.on("GET", &list, 200, json!([of(4)]));
        let s = plan(&svc, key, "cli").await;
        assert_eq!(s.action, Action::Nothing { id: 4 });

        set(&core, settings::INGRESS_PUBLIC, "https://203.0.113.7:7480").await;
        set(&core, settings::INGRESS_TLS, "insecure_ssl").await;
        let Action::Blocked { why, .. } = plan(&svc, key, "cli").await.action else {
            panic!()
        };
        assert!(why.contains("always check certificates"), "{why}");
    }

    #[tokio::test]
    async fn gitlab_hooks_carry_a_token_and_event_switches() {
        let (core, _dir) = ready().await;
        let glab = FakeGh::with_cli(Route::Local, CliKind::Glab);
        let svc = service(&core, &glab);
        let key = "gitlab.acme.dev/team/api";
        on_forge(&svc, ForgeKind::Gitlab, key).await;
        set(&core, settings::INGRESS_PUBLIC, "https://hooks.acme.dev").await;
        let hooks = "projects/team%2Fapi/hooks";
        let of = |alert: &str| {
            let mut v = json!({ "id": 6, "enable_ssl_verification": true, "alert_status": alert,
                "tag_push_events": false,
                "url": "https://hooks.acme.dev/hooks/gitlab/gitlab.acme.dev/team/api" });
            for e in hook::events(crate::forge::Dialect::GitLab) {
                v[*e] = json!(true);
            }
            v
        };
        let list = format!("{hooks}?per_page=100");
        glab.on("GET", &list, 200, json!([]));
        glab.on("POST", hooks, 201, of("executable"));
        assert_eq!(apply(&svc, key, false, "cli").await.action, Action::Add);
        let call = glab.calls().into_iter().find(|c| c.method == "POST");
        let sent: Value = serde_json::from_str(&call.unwrap().stdin.unwrap()).unwrap();
        assert_eq!(sent["token"].as_str().unwrap().len(), 64);
        assert_eq!(sent["merge_requests_events"], true);

        glab.on("GET", &list, 200, json!([of("executable")]));
        let s = plan(&svc, key, "cli").await;
        assert_eq!(s.action, Action::Nothing { id: 6 });
        glab.on("GET", &list, 200, json!([of("disabled")]));
        // An edit does not start a hook GitLab stopped, so none is sent.
        let s = apply(&svc, key, false, "cli").await;
        assert_eq!(s.action, Action::Nothing { id: 6 });
        assert!(s.failing && s.forge_says == "disabled");
        assert_eq!(reconcile::applied(&core).await.unwrap(), [key]);
    }

    /// A node keeps a record of its jobs, so a secret is never sent through one.
    #[tokio::test]
    async fn a_secret_never_goes_through_a_node() {
        let (core, _dir) = ready().await;
        let host = kls_store::HostInfo {
            hostname: "h".into(),
            capabilities: kls_store::Capabilities {
                gh_authenticated: true,
                ..Default::default()
            },
            ..Default::default()
        };
        core.store()
            .insert_node("n1", "builder", &host, "s1", "t")
            .await
            .unwrap();
        let remote = FakeGh::new();
        remote.on("GET", LIST, 200, json!([]));
        remote.on("POST", HOOKS, 201, github(9, URL));
        core.set_gateway(FakeGateway::new(&["n1"], remote.clone()));
        let svc = Service::new(
            core.clone(),
            LocalGh::new(Arc::new(FakeExec {
                auth: Some(false),
                gh: FakeGh::new(),
            })),
        );
        assert_eq!(plan(&svc, "acme/api", "cli").await.action, Action::Add);
        let Action::Blocked { why, .. } = apply(&svc, "acme/api", false, "cli").await.action else {
            panic!()
        };
        assert!(why.contains("only sent from this machine"), "{why}");
        assert!(writes(&remote).is_empty());
    }
}
