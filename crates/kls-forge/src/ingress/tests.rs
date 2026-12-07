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
