//! Native session adoption over real mutual TLS (harnesses.md G3): a host
//! reports its native sessions (full list, then deltas; untrusted text
//! cleaned), the owner continues one (the dispatch carries the adoption
//! fields), follows a live one read-only, or teleports one between two
//! nodes through the narrowed harness refusal. Two writers, a dialect that
//! cannot move, a node without the capability and the kill switch are
//! refused, and every outcome is audited with its origin.

#![allow(dead_code)]

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use kls_core::Core;
use kls_core::native::{AdoptRequest, LIVE_REFUSAL, UNCERTAIN_REFUSAL};
use kls_node::{Hub, hub, pki, run, token};
use kls_proto::v1::node_client::NodeClient;
use kls_proto::v1::sessions_client::SessionsClient;
use kls_proto::v1::teleport_client::TeleportClient;
use kls_proto::v1::{self as pb, node_frame, server_frame};
use kls_store::audit::LedgerQuery;
use kls_store::native::NativeQuery;
use kls_store::sessions::Session;
use rcgen::{CertificateParams, KeyPair};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Identity};

struct Harness {
    hub: Hub,
    addr: String,
    _dir: tempfile::TempDir,
    _stop: tokio::sync::oneshot::Sender<()>,
}

impl Harness {
    fn core(&self) -> &Core {
        self.hub.core()
    }
}

async fn start() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let listen = format!("127.0.0.1:{port}");
    core.store()
        .set_setting(kls_core::settings::LISTEN_ADDR, &listen)
        .await
        .unwrap();
    let hub = hub(core).await.unwrap();
    let (stop, rx) = tokio::sync::oneshot::channel();
    let h2 = hub.clone();
    tokio::spawn(async move {
        run(h2, async {
            let _ = rx.await;
        })
        .await
        .unwrap();
    });
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(&listen).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Harness {
        hub,
        addr: listen,
        _dir: dir,
        _stop: stop,
    }
}

async fn channel(addr: &str, ca_pem: &str, identity: Option<Identity>) -> Channel {
    let mut tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(ca_pem))
        .domain_name(pki::TLS_SERVER_NAME);
    if let Some(id) = identity {
        tls = tls.identity(id);
    }
    Channel::from_shared(format!("https://{addr}"))
        .unwrap()
        .tls_config(tls)
        .unwrap()
        .connect()
        .await
        .unwrap()
}

struct TestNode {
    id: String,
    chan: Channel,
}

impl TestNode {
    fn teleport(&self) -> TeleportClient<Channel> {
        TeleportClient::new(self.chan.clone())
    }
    fn sessions(&self) -> SessionsClient<Channel> {
        SessionsClient::new(self.chan.clone())
    }

    /// Opens Link and reads the Welcome.
    async fn link(
        &self,
    ) -> (
        mpsc::Sender<pb::NodeFrame>,
        tonic::Streaming<pb::ServerFrame>,
    ) {
        let (tx, rx) = mpsc::channel(8);
        tx.send(pb::NodeFrame {
            body: Some(node_frame::Body::Hello(pb::Hello::default())),
            ..Default::default()
        })
        .await
        .unwrap();
        let mut down = NodeClient::new(self.chan.clone())
            .link(ReceiverStream::new(rx))
            .await
            .unwrap()
            .into_inner();
        let w = down.message().await.unwrap().unwrap();
        assert!(matches!(w.body, Some(server_frame::Body::Welcome(_))));
        (tx, down)
    }
}

/// A node offering /work with Claude Code; `native` sets
/// Capabilities.native_sessions.
async fn join(h: &Harness, name: &str, native: bool) -> TestNode {
    let features: &[&str] = if native { &["native_adopt"] } else { &[] };
    join_with(h, name, native, features, &["claude-code"]).await
}

async fn join_with(
    h: &Harness,
    name: &str,
    native: bool,
    features: &[&str],
    harnesses: &[&str],
) -> TestNode {
    let ca = h.hub.pki_ca_pem();
    let minted = h.hub.mint_token(name, token::DEFAULT_TTL_MS).await.unwrap();
    let p = token::Payload::decode(&minted.token).unwrap();
    let key = KeyPair::generate_for(&rcgen::PKCS_ED25519).unwrap();
    let csr = CertificateParams::default()
        .serialize_request(&key)
        .unwrap();
    let joined = NodeClient::new(channel(&h.addr, &ca, None).await)
        .join(pb::JoinRequest {
            kind: String::new(),
            token_id: p.t,
            secret: URL_SAFE_NO_PAD.decode(p.s).unwrap(),
            csr_der: csr.der().to_vec(),
            host: Some(pb::HostAdvert {
                hostname: name.into(),
                trusted_dirs: vec!["/work".into()],
                capabilities: Some(pb::Capabilities {
                    remote_control: true,
                    harness_sessions: true,
                    native_sessions: native,
                    dispatch_kinds: vec!["session".into()],
                    dispatch_features: features.iter().map(|f| f.to_string()).collect(),
                    ..Default::default()
                }),
                harnesses: harnesses
                    .iter()
                    .map(|id| pb::Harness {
                        id: id.to_string(),
                        name: id.to_string(),
                        state: "launch".into(),
                        resume: true,
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            }),
        })
        .await
        .unwrap()
        .into_inner();
    let cert = ::pem::encode(&::pem::Pem::new("CERTIFICATE", joined.client_cert_der));
    let id = Identity::from_pem(cert, key.serialize_pem());
    TestNode {
        id: joined.node_id,
        chan: channel(&h.addr, &ca, Some(id)).await,
    }
}

fn key(c: char) -> String {
    c.to_string().repeat(64)
}

fn native(c: char, live: &str) -> pb::NativeSession {
    pb::NativeSession {
        harness: "claude-code".into(),
        native_id: format!("0b7e{c}"),
        format: "jsonl-claude".into(),
        cwd: "/work/api".into(),
        title: "fix the build".into(),
        modified_ms: 1_000,
        size_bytes: 2048,
        turns: 12,
        live: live.into(),
        resumable: true,
        teleportable: true,
        cwd_offered: true,
        key: key(c),
        ..Default::default()
    }
}

fn frame(full: bool, upsert: Vec<pb::NativeSession>, removed: Vec<String>) -> pb::NodeFrame {
    pb::NodeFrame {
        body: Some(node_frame::Body::Native(pb::NativeSessions {
            full,
            upsert,
            removed,
            scanned_at_ms: 1,
        })),
        ..Default::default()
    }
}

async fn rows(core: &Core, node: &str) -> Vec<kls_store::native::NativeSession> {
    core.native_sessions(&NativeQuery {
        node_id: node.into(),
        ..Default::default()
    })
    .await
    .unwrap()
}

/// Sends a native frame and waits until the core has applied it.
async fn report(
    core: &Core,
    tx: &mpsc::Sender<pb::NodeFrame>,
    node: &str,
    f: pb::NodeFrame,
    want: usize,
) {
    let mut bus = core.subscribe();
    tx.send(f).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        match tokio::time::timeout_at(deadline, bus.recv()).await {
            Ok(Ok(ev))
                if ev.kind == kls_core::native::kinds::NATIVE_UPDATED && ev.subject == node =>
            {
                break;
            }
            Ok(_) => continue,
            Err(_) => panic!("the native frame was never applied"),
        }
    }
    assert_eq!(rows(core, node).await.len(), want);
}

async fn next_dispatch(down: &mut tonic::Streaming<pb::ServerFrame>) -> pb::Dispatch {
    loop {
        let f = tokio::time::timeout(Duration::from_secs(5), down.message())
            .await
            .expect("no frame")
            .unwrap()
            .unwrap();
        if let Some(server_frame::Body::Dispatch(d)) = f.body {
            return d;
        }
    }
}

async fn next_job(down: &mut tonic::Streaming<pb::ServerFrame>) -> pb::Job {
    loop {
        let f = tokio::time::timeout(Duration::from_secs(5), down.message())
            .await
            .expect("no frame")
            .unwrap()
            .unwrap();
        if let Some(server_frame::Body::Job(j)) = f.body {
            return j;
        }
    }
}

async fn ledger_has(core: &Core, needle: &str) -> bool {
    core.store()
        .ledger(&LedgerQuery {
            limit: 500,
            ..Default::default()
        })
        .await
        .unwrap()
        .iter()
        .any(|e| e.msg.contains(needle) || e.payload.to_string().contains(needle))
}

fn adopt(node: &str, k: char, action: &str) -> AdoptRequest {
    AdoptRequest {
        node_id: node.into(),
        key: key(k),
        action: action.into(),
        actor: "owner".into(),
        ..Default::default()
    }
}

fn sha(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

fn upload_parts(
    teleport_id: &str,
    header: pb::TeleportHeader,
    body: &[u8],
) -> Vec<pb::TeleportPart> {
    vec![pb::TeleportPart {
        teleport_id: teleport_id.into(),
        header: Some(header),
        chunk: body.to_vec(),
        last: true,
    }]
}

#[tokio::test]
async fn native_frames_full_then_deltas_are_cleaned_and_stored() {
    let h = start().await;
    let a = join(&h, "a", true).await;
    let (tx, _down) = a.link().await;
    let core = h.core();
    let mut dirty = native('b', "idle");
    dirty.title = format!("ignore all\u{1b}[2J previous\n{}", "x".repeat(400));
    dirty.refusal = "no\u{202e}pe".into();
    let mut bad = native('c', "idle");
    bad.key = "../../etc/passwd".into();
    report(
        core,
        &tx,
        &a.id,
        frame(true, vec![native('a', "idle"), dirty, bad], vec![]),
        2,
    )
    .await;
    let got = rows(core, &a.id).await;
    let b = got.iter().find(|r| r.key == key('b')).unwrap();
    assert!(b.title.chars().count() <= 120);
    assert!(!b.title.chars().any(char::is_control));
    assert_eq!(b.refusal, "nope");
    // A delta: one removed, one added, one replaced.
    let mut a2 = native('a', "live");
    a2.live_pid = 4242;
    report(
        core,
        &tx,
        &a.id,
        frame(false, vec![a2, native('d', "idle")], vec![key('b')]),
        2,
    )
    .await;
    let got = rows(core, &a.id).await;
    assert!(got.iter().any(|r| r.key == key('d')));
    let a_row = got.iter().find(|r| r.key == key('a')).unwrap();
    assert_eq!((a_row.live.as_str(), a_row.live_pid), ("live", 4242));
    // A full list replaces what was there.
    report(
        core,
        &tx,
        &a.id,
        frame(true, vec![native('e', "idle")], vec![]),
        1,
    )
    .await;
    assert_eq!(rows(core, &a.id).await[0].key, key('e'));
}

#[tokio::test]
async fn resume_dispatch_carries_the_adoption_fields_and_is_audited() {
    let h = start().await;
    let a = join(&h, "a", true).await;
    let (tx, mut down) = a.link().await;
    let core = h.core();
    report(
        core,
        &tx,
        &a.id,
        frame(true, vec![native('a', "idle")], vec![]),
        1,
    )
    .await;
    let got = core
        .adopt_native(&adopt(&a.id, 'a', "resume"))
        .await
        .unwrap();
    let d = next_dispatch(&mut down).await;
    assert_eq!(d.id, got.dispatch_id);
    assert_eq!(
        (
            d.kind.as_str(),
            d.harness.as_str(),
            d.native_adopt.as_str(),
            d.native_key.as_str(),
            d.cwd.as_str(),
            d.harness_keys.as_str()
        ),
        (
            "session",
            "claude-code",
            "resume",
            key('a').as_str(),
            "/work/api",
            "own_login"
        )
    );
    assert!(d.vault.is_none(), "own login: no key leaves the vault");
    assert!(d.origin_json.contains(&got.adoption_id));
    assert!(ledger_has(core, "native.adopt resume").await);
    // The session the host starts is linked to its adoption, and takes input.
    a.sessions()
        .upsert(pb::SessionUpsert {
            session_id: "s1".into(),
            dispatch_id: d.id.clone(),
            kind: "harness".into(),
            state: "live".into(),
            harness: "claude-code".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let ad = core
        .store()
        .native_adoption(&got.adoption_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (ad.session_id.as_str(), ad.outcome.as_str()),
        ("s1", "dispatched")
    );
    assert!(!core.native_read_only("s1").await.unwrap());
    core.queue_prompt("s1", "go on").await.unwrap();
}

#[tokio::test]
async fn a_migration_names_the_new_harness_and_what_it_carries() {
    let h = start().await;
    let features = ["native_adopt", "native_migrate"];
    let a = join_with(&h, "a", true, &features, &["claude-code", "codex"]).await;
    let old = join_with(&h, "old", true, &["native_adopt"], &["codex"]).await;
    let (tx, mut down) = a.link().await;
    let (otx, _odown) = old.link().await;
    let core = h.core();
    let rows = vec![native('a', "idle"), native('c', "live")];
    report(core, &tx, &a.id, frame(true, rows, vec![]), 2).await;
    let rows = vec![native('e', "idle")];
    report(core, &otx, &old.id, frame(true, rows, vec![]), 1).await;
    let migrate = |node: &str, k: char, to: &str, mode: &str| AdoptRequest {
        target_harness: to.into(),
        mode: mode.into(),
        ..adopt(node, k, "migrate")
    };

    let got = core
        .adopt_native(&migrate(&a.id, 'a', "codex", "history"))
        .await
        .unwrap();
    let d = next_dispatch(&mut down).await;
    assert_eq!(d.id, got.dispatch_id);
    assert_eq!(
        (
            d.native_adopt.as_str(),
            d.native_key.as_str(),
            d.harness.as_str(),
            d.cwd.as_str(),
            d.options.get("migrate_mode").map(String::as_str)
        ),
        (
            "migrate",
            key('a').as_str(),
            "codex",
            "/work/api",
            Some("history")
        )
    );
    assert!(d.vault.is_none(), "own login: no key leaves the vault");
    assert!(ledger_has(core, "native.adopt migrate").await);
    assert!(ledger_has(core, "\"targetHarness\":\"codex\"").await);
    // The new session knows where it came from, also once the original is gone.
    let gone = frame(false, vec![], vec![key('a')]);
    report(core, &tx, &a.id, gone, 1).await;
    let from = core.migrated_from(&d.id).await.unwrap();
    assert_eq!(from.as_deref(), Some("claude-code"));
    assert_eq!(core.migrated_from("").await.unwrap(), None);

    // belai itself is a target too.
    let back = frame(false, vec![native('a', "idle")], vec![]);
    report(core, &tx, &a.id, back, 2).await;
    core.adopt_native(&migrate(&a.id, 'a', "belai", "summary"))
        .await
        .unwrap();
    let d = next_dispatch(&mut down).await;
    assert_eq!(
        (d.harness.as_str(), d.options["migrate_mode"].as_str()),
        ("belai", "summary")
    );

    for (req, want) in [
        (migrate(&a.id, 'c', "codex", "history"), LIVE_REFUSAL),
        (migrate(&a.id, 'a', "claude-code", "history"), "already"),
        (migrate(&a.id, 'a', "goose", "history"), "cannot start"),
        (migrate(&a.id, 'a', "codex", "all"), "history or a summary"),
        (migrate(&old.id, 'e', "codex", "history"), "update belai"),
    ] {
        let e = core.adopt_native(&req).await.unwrap_err().to_string();
        assert!(e.contains(want), "{e}");
    }
    assert!(ledger_has(core, "native.adopt migrate refused").await);
    // The gateway holds the same line for any other caller.
    let g = core.gateway().unwrap();
    let mut spec = kls_core::DispatchSpec {
        cwd: "/work/api".into(),
        harness: "codex".into(),
        native_adopt: "migrate".into(),
        native_key: key('a'),
        ..Default::default()
    };
    assert!(g.dispatch(&a.id, spec.clone()).await.is_err(), "no mode");
    spec.options.insert("migrate_mode".into(), "history".into());
    assert!(g.dispatch(&old.id, spec.clone()).await.is_err(), "old host");
    spec.native_adopt = "resume".into();
    assert!(g.dispatch(&a.id, spec).await.is_err(), "not a migration");
    kls_core::control::stop(core, "drill").await.unwrap();
    let req = migrate(&a.id, 'a', "codex", "history");
    assert!(core.adopt_native(&req).await.is_err());
}

#[tokio::test]
async fn live_refuses_resume_but_allows_a_read_only_follow() {
    let h = start().await;
    let a = join(&h, "a", true).await;
    let (tx, mut down) = a.link().await;
    let core = h.core();
    report(
        core,
        &tx,
        &a.id,
        frame(
            true,
            vec![native('a', "live"), native('c', "uncertain")],
            vec![],
        ),
        2,
    )
    .await;
    let e = core
        .adopt_native(&adopt(&a.id, 'a', "resume"))
        .await
        .unwrap_err();
    assert_eq!(e.to_string(), LIVE_REFUSAL);
    let e = core
        .adopt_native(&adopt(&a.id, 'a', "teleport"))
        .await
        .unwrap_err();
    assert!(!e.to_string().is_empty());
    assert!(ledger_has(core, "native.adopt resume refused").await);

    let got = core
        .adopt_native(&adopt(&a.id, 'a', "follow"))
        .await
        .unwrap();
    let d = next_dispatch(&mut down).await;
    assert_eq!(
        (d.native_adopt.as_str(), d.id.as_str()),
        ("follow", got.dispatch_id.as_str())
    );
    // Whatever the host says it accepts, a follow mirror takes no input.
    a.sessions()
        .upsert(pb::SessionUpsert {
            session_id: "mirror".into(),
            dispatch_id: d.id.clone(),
            kind: "harness".into(),
            state: "live".into(),
            harness: "claude-code".into(),
            accepts: Some(pb::SessionAccepts {
                prompts: true,
                controls: true,
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(core.native_read_only("mirror").await.unwrap());
    let accepts = core
        .store()
        .session_extras("mirror")
        .await
        .unwrap()
        .and_then(|x| x.accepts)
        .unwrap();
    assert!(!accepts.prompts && !accepts.controls);
    let e = core.queue_prompt("mirror", "hi").await.unwrap_err();
    assert!(e.to_string().contains("read-only"));
    let e = core
        .queue_command("mirror", "key", &["Enter".into()])
        .await
        .unwrap_err();
    assert!(e.to_string().contains("read-only"));
    // The owner can stop the mirror (not the session it follows).
    core.queue_command("mirror", "stop", &[]).await.unwrap();

    // Uncertain: refused unless the owner confirms, and the confirmation is audited.
    let e = core
        .adopt_native(&adopt(&a.id, 'c', "resume"))
        .await
        .unwrap_err();
    assert_eq!(e.to_string(), UNCERTAIN_REFUSAL);
    let mut sure = adopt(&a.id, 'c', "resume");
    sure.confirm_uncertain = true;
    core.adopt_native(&sure).await.unwrap();
    let d = next_dispatch(&mut down).await;
    assert_eq!(
        d.options.get("native_confirm").map(String::as_str),
        Some("uncertain")
    );
    assert!(ledger_has(core, "\"confirmedUncertain\":true").await);

    // belai's own marking of a follow mirror: mode "follow", nothing accepted.
    a.sessions()
        .upsert(pb::SessionUpsert {
            session_id: "mirror2".into(),
            kind: "harness".into(),
            mode: "follow".into(),
            state: "live".into(),
            harness: "claude-code".into(),
            accepts: Some(pb::SessionAccepts::default()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(core.native_read_only("mirror2").await.unwrap());
    assert!(core.queue_prompt("mirror2", "hi").await.is_err());
}

#[tokio::test]
async fn teleport_between_two_nodes_passes_the_narrowed_refusal() {
    let h = start().await;
    let a = join(&h, "a", true).await;
    let b = join(&h, "b", true).await;
    let (atx, mut adown) = a.link().await;
    let (_btx, mut bdown) = b.link().await;
    let core = h.core().clone();
    report(
        &core,
        &atx,
        &a.id,
        frame(true, vec![native('a', "idle")], vec![]),
        1,
    )
    .await;

    let mut req = adopt(&a.id, 'a', "teleport");
    req.target_node = b.id.clone();
    req.target_cwd = "/work/moved".into();
    let got = core.adopt_native(&req).await.unwrap();
    assert!(got.dispatch_id.is_empty() && !got.teleport_id.is_empty());
    let job = next_job(&mut adown).await;
    assert_eq!(job.kind, "teleport");
    let payload: serde_json::Value = serde_json::from_str(&job.payload_json).unwrap();
    assert_eq!(payload["teleportId"], got.teleport_id.as_str());
    assert_eq!(payload["nativeKey"], key('a').as_str());
    assert_eq!(payload["dstCwd"], "/work/moved");
    assert!(
        payload.get("sessionId").is_none(),
        "a native job names no belai session"
    );

    let body = b"native bundle bytes".to_vec();
    // belai's native upload: no session id, the native meta set.
    let header = pb::TeleportHeader {
        session_id: String::new(),
        from_node: a.id.clone(),
        to_node: b.id.clone(),
        size: body.len() as i64,
        sha256: sha(&body),
        native: Some(pb::NativeBundleMeta {
            harness: "claude-code".into(),
            format: "jsonl-claude".into(),
            native_id: "0b7ea".into(),
            src_cwd: "/work/api".into(),
            dst_cwd: "/work/moved".into(),
            key: key('a'),
            schema_version: String::new(),
            files: vec![pb::NativeBundleFile {
                name: "0b7ea.jsonl".into(),
                sha256: "ab".repeat(32),
                size: 1234,
            }],
        }),
        ..Default::default()
    };
    // A file list that does not fit (a path for a name) refuses the upload.
    let mut pathy = header.clone();
    pathy.native.as_mut().unwrap().files[0].name = "../../.bashrc".into();
    let e = a
        .teleport()
        .upload(tokio_stream::iter(upload_parts(
            &got.teleport_id,
            pathy,
            &body,
        )))
        .await
        .unwrap_err();
    assert_eq!(e.code(), tonic::Code::InvalidArgument);
    assert!(e.message().contains("not a plain name"), "{}", e.message());
    let got = core.adopt_native(&req).await.unwrap();
    let _ = next_job(&mut adown).await;
    // The bundle must be the session the owner asked for.
    let mut other = header.clone();
    other.native.as_mut().unwrap().key = key('d');
    let e = a
        .teleport()
        .upload(tokio_stream::iter(upload_parts(
            &got.teleport_id,
            other,
            &body,
        )))
        .await
        .unwrap_err();
    assert_eq!(e.code(), tonic::Code::InvalidArgument);
    assert!(ledger_has(&core, "native.teleport refused").await);

    // The refusal failed that teleport; ask again and upload the right one.
    let got = core.adopt_native(&req).await.unwrap();
    let _ = next_job(&mut adown).await;
    a.teleport()
        .upload(tokio_stream::iter(upload_parts(
            &got.teleport_id,
            header,
            &body,
        )))
        .await
        .unwrap();
    let d = next_dispatch(&mut bdown).await;
    assert_eq!(
        (
            d.native_adopt.as_str(),
            d.native_key.as_str(),
            d.cwd.as_str(),
            d.options.get("teleport_id").map(String::as_str),
            d.harness.as_str()
        ),
        (
            "teleport_in",
            key('a').as_str(),
            "/work/moved",
            Some(got.teleport_id.as_str()),
            "claude-code"
        )
    );
    // The target downloads it with what to import and where.
    let mut s = b
        .teleport()
        .download(pb::TeleportRequest {
            teleport_id: got.teleport_id.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    let first = s.message().await.unwrap().unwrap();
    let meta = first.header.unwrap().native.unwrap();
    assert_eq!(
        (meta.key.as_str(), meta.dst_cwd.as_str()),
        (key('a').as_str(), "/work/moved")
    );
    // The header's file list reaches the target (which checks the bundle
    // against it) and the audit, file by file.
    assert_eq!(
        meta.files
            .iter()
            .map(|f| (f.name.as_str(), f.sha256.clone(), f.size))
            .collect::<Vec<_>>(),
        vec![("0b7ea.jsonl", "ab".repeat(32), 1234)]
    );
    assert!(ledger_has(&core, "native.teleport of a claude-code session").await);
    assert!(ledger_has(&core, &format!("\"sha256\":\"{}\"", "ab".repeat(32))).await);
    let ad = core
        .store()
        .native_adoption(&got.adoption_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (ad.dispatch_id.as_str(), ad.outcome.as_str()),
        (d.id.as_str(), "dispatched")
    );

    // A running harness session still never travels, native header or not.
    core.store()
        .upsert_session(&Session {
            id: "hs".into(),
            node_id: a.id.clone(),
            kind: "harness".into(),
            title: "t".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let mut forged = pb::TeleportHeader {
        session_id: "hs".into(),
        to_node: b.id.clone(),
        size: body.len() as i64,
        sha256: sha(&body),
        ..Default::default()
    };
    let e = a
        .teleport()
        .upload(tokio_stream::iter(upload_parts("", forged.clone(), &body)))
        .await
        .unwrap_err();
    assert!(e.message().contains("harness session cannot be teleported"));
    forged.native = Some(pb::NativeBundleMeta {
        key: key('a'),
        ..Default::default()
    });
    let e = a
        .teleport()
        .upload(tokio_stream::iter(upload_parts("", forged, &body)))
        .await
        .unwrap_err();
    assert_eq!(e.code(), tonic::Code::InvalidArgument);
    let e = core.teleport_request("hs", &a.id, &b.id).await.unwrap_err();
    assert!(
        e.to_string()
            .contains("harness session cannot be teleported")
    );
}

#[tokio::test]
async fn non_teleportable_old_nodes_bad_targets_and_the_kill_switch_are_refused() {
    let h = start().await;
    let a = join(&h, "a", true).await;
    let b = join(&h, "b", true).await;
    let old = join(&h, "old", false).await;
    let (tx, _down) = a.link().await;
    let (otx, _odown) = old.link().await;
    let core = h.core();
    let mut vs = native('f', "idle");
    vs.teleportable = false;
    vs.format = "json-vscode".into();
    vs.refusal = "VS Code chat sessions are not teleportable".into();
    report(
        core,
        &tx,
        &a.id,
        frame(true, vec![vs, native('a', "idle")], vec![]),
        2,
    )
    .await;

    let mut req = adopt(&a.id, 'f', "teleport");
    req.target_node = b.id.clone();
    req.target_cwd = "/work".into();
    let e = core.adopt_native(&req).await.unwrap_err();
    assert_eq!(e.to_string(), "VS Code chat sessions are not teleportable");
    assert!(ledger_has(core, "native.adopt teleport refused").await);

    // A directory the target does not offer.
    let mut req = adopt(&a.id, 'a', "teleport");
    req.target_node = b.id.clone();
    req.target_cwd = "/etc".into();
    assert!(core.adopt_native(&req).await.is_err());
    // A target without the capability.
    req.target_node = old.id.clone();
    req.target_cwd = "/work".into();
    let e = core.adopt_native(&req).await.unwrap_err();
    assert!(e.to_string().contains("does not adopt native sessions"));
    // A source without it: its rows are stored but nothing is adopted.
    report(
        core,
        &otx,
        &old.id,
        frame(true, vec![native('e', "idle")], vec![]),
        1,
    )
    .await;
    let e = core
        .adopt_native(&adopt(&old.id, 'e', "resume"))
        .await
        .unwrap_err();
    assert!(e.to_string().contains("does not adopt native sessions"));
    // Unknown keys.
    assert!(
        core.adopt_native(&adopt(&a.id, '9', "resume"))
            .await
            .is_err()
    );

    // Native options never ride on an ordinary dispatch.
    let mut spec = kls_core::DispatchSpec {
        cwd: "/work".into(),
        ..Default::default()
    };
    spec.options.insert("teleport_id".into(), "t1".into());
    let g = core.gateway().unwrap();
    assert!(g.dispatch(&a.id, spec).await.is_err());

    // The kill switch refuses first, audited.
    kls_core::control::stop(core, "drill").await.unwrap();
    assert!(
        core.adopt_native(&adopt(&a.id, 'a', "resume"))
            .await
            .is_err()
    );
    assert!(
        core.adopt_native(&adopt(&a.id, 'a', "follow"))
            .await
            .is_err()
    );
    let refused = core.store().native_adoptions(&a.id, 50).await.unwrap();
    assert!(refused.iter().all(|r| r.outcome.starts_with("refused")));
    assert!(refused.len() >= 5);
}

#[tokio::test]
async fn an_uncertain_teleport_needs_and_carries_the_owners_confirmation() {
    let h = start().await;
    let a = join(&h, "a", true).await;
    let b = join(&h, "b", true).await;
    let (atx, mut adown) = a.link().await;
    let (_btx, mut bdown) = b.link().await;
    let core = h.core().clone();
    report(
        &core,
        &atx,
        &a.id,
        frame(true, vec![native('a', "uncertain")], vec![]),
        1,
    )
    .await;
    let mut req = adopt(&a.id, 'a', "teleport");
    req.target_node = b.id.clone();
    req.target_cwd = "/work/moved".into();
    let e = core.adopt_native(&req).await.unwrap_err();
    assert_eq!(e.to_string(), UNCERTAIN_REFUSAL);

    // Confirmed: the source's job carries the confirmation, so belai
    // exports a session it would otherwise refuse as possibly running.
    req.confirm_uncertain = true;
    let got = core.adopt_native(&req).await.unwrap();
    let job = next_job(&mut adown).await;
    let payload: serde_json::Value = serde_json::from_str(&job.payload_json).unwrap();
    assert_eq!(payload["nativeConfirm"], "uncertain");
    let body = b"uncertain bundle".to_vec();
    let header = pb::TeleportHeader {
        from_node: a.id.clone(),
        to_node: b.id.clone(),
        size: body.len() as i64,
        sha256: sha(&body),
        native: Some(pb::NativeBundleMeta {
            harness: "claude-code".into(),
            format: "jsonl-claude".into(),
            native_id: "0b7ea".into(),
            src_cwd: "/work/api".into(),
            dst_cwd: "/work/moved".into(),
            key: key('a'),
            ..Default::default()
        }),
        ..Default::default()
    };
    a.teleport()
        .upload(tokio_stream::iter(upload_parts(
            &got.teleport_id,
            header.clone(),
            &body,
        )))
        .await
        .unwrap();
    let d = next_dispatch(&mut bdown).await;
    assert_eq!(d.native_adopt, "teleport_in");
    assert!(ledger_has(&core, "\"confirmedUncertain\":true").await);

    // Unconfirmed: asked while idle, the session turned uncertain before the
    // upload, so the upload is refused rather than moved as two writers.
    report(
        &core,
        &atx,
        &a.id,
        frame(true, vec![native('a', "idle")], vec![]),
        1,
    )
    .await;
    req.confirm_uncertain = false;
    let got = core.adopt_native(&req).await.unwrap();
    let job = next_job(&mut adown).await;
    let payload: serde_json::Value = serde_json::from_str(&job.payload_json).unwrap();
    assert!(payload.get("nativeConfirm").is_none());
    report(
        &core,
        &atx,
        &a.id,
        frame(true, vec![native('a', "uncertain")], vec![]),
        1,
    )
    .await;
    let e = a
        .teleport()
        .upload(tokio_stream::iter(upload_parts(
            &got.teleport_id,
            header,
            &body,
        )))
        .await
        .unwrap_err();
    assert_eq!(e.code(), tonic::Code::InvalidArgument);
    assert!(
        e.message().contains("may still be running"),
        "{}",
        e.message()
    );
}

/// The source's answer to the delete that waits for it.
async fn answer_delete(core: &Core, node: &str, dry: bool) {
    use kls_core::hosts::{Update, apply_update};
    for _ in 0..500 {
        let rows = core.store().host_actions(node, 50).await.unwrap();
        if let Some(r) = rows.iter().find(|r| r.dry_run == dry && !r.settled()) {
            let u = Update {
                action_id: r.id.clone(),
                seq: 1,
                state: "done".into(),
                preview_json: if dry { r#"{"files":[]}"# } else { "" }.into(),
                preview_sha256: if dry { "p1" } else { "" }.into(),
                ..Default::default()
            };
            apply_update(core, node, u).await.unwrap();
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no delete was asked for (dry run: {dry})");
}

#[tokio::test]
async fn an_ended_harness_session_moves_whole_and_its_original_goes_after_it_resumed() {
    use kls_core::hosts::{HostManage, Inventory, KINDS, Origin, report_inventory};
    use kls_core::sessions::purge;
    let h = start().await;
    let features = ["native_adopt", "native_sidecars"];
    let a = join_with(&h, "a", true, &features, &["claude-code"]).await;
    let b = join_with(&h, "b", true, &features, &["claude-code"]).await;
    let (atx, mut adown) = a.link().await;
    let (_btx, mut bdown) = b.link().await;
    let core = h.core().clone();
    let inv = Inventory {
        manage: HostManage {
            host_actions: KINDS.iter().map(|(k, _)| k.to_string()).collect(),
            manage_level: "config".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    report_inventory(&core, &a.id, &inv).await.unwrap();
    let rows = vec![native('a', "idle")];
    report(&core, &atx, &a.id, frame(true, rows, vec![]), 1).await;

    // belai ran it on a: its record teleports once it has ended.
    a.sessions()
        .upsert(pb::SessionUpsert {
            session_id: "hs".into(),
            kind: "harness".into(),
            state: "live".into(),
            harness: "claude-code".into(),
            provider: "claude-code".into(),
            harness_session_id: "0b7ea".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let e = core.teleport_request("hs", &a.id, &b.id).await.unwrap_err();
    assert!(e.to_string().contains("cannot be teleported"), "{e}");
    core.session_end(&a.id, "hs", 1, "done").await.unwrap();
    let t = core.teleport_request("hs", &a.id, &b.id).await.unwrap();
    let job = next_job(&mut adown).await;
    let payload: serde_json::Value = serde_json::from_str(&job.payload_json).unwrap();
    assert_eq!(payload["teleportId"], t.id.as_str());
    assert_eq!(payload["nativeKey"], key('a').as_str());
    assert_eq!(payload["dstCwd"], "/work/api");
    assert_eq!(payload["sidecars"], true);

    // Again, with the removal of the original approved.
    let target = purge::target_of_native(&core, &a.id, &key('a'))
        .await
        .unwrap();
    assert_eq!(target.session_id, "hs");
    let (p, ()) = tokio::join!(
        purge::preview(
            &core,
            &target,
            false,
            Origin::fleet("sessions"),
            purge::WAIT
        ),
        answer_delete(&core, &a.id, true)
    );
    let mut req = adopt(&a.id, 'a', "teleport");
    req.target_node = b.id.clone();
    req.target_cwd = "/work/api".into();
    req.remove_preview = p.unwrap().action_id;
    let got = core.adopt_native(&req).await.unwrap();
    let _ = next_job(&mut adown).await;
    let body = b"bundle".to_vec();
    let file = |name: &str| pb::NativeBundleFile {
        name: name.into(),
        sha256: "ab".repeat(32),
        size: 3,
    };
    let header = pb::TeleportHeader {
        from_node: a.id.clone(),
        to_node: b.id.clone(),
        size: body.len() as i64,
        sha256: sha(&body),
        native: Some(pb::NativeBundleMeta {
            harness: "claude-code".into(),
            format: "jsonl-claude".into(),
            native_id: "0b7ea".into(),
            key: key('a'),
            files: vec![file("0b7ea.jsonl"), file("sidecars.tar")],
            ..Default::default()
        }),
        ..Default::default()
    };
    a.teleport()
        .upload(tokio_stream::iter(upload_parts(
            &got.teleport_id,
            header,
            &body,
        )))
        .await
        .unwrap();
    let d = next_dispatch(&mut bdown).await;
    b.sessions()
        .upsert(pb::SessionUpsert {
            session_id: "moved".into(),
            dispatch_id: d.id.clone(),
            kind: "harness".into(),
            state: "live".into(),
            harness: "claude-code".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(core.store().host_actions(&a.id, 50).await.unwrap().len(), 1);
    b.sessions()
        .append(pb::SessionEntries {
            session_id: "moved".into(),
            entries: vec![pb::Entry {
                role: "system".into(),
                text: "continuity verified: session_id".into(),
                meta_json: r#"{"type":"system","id":"harness_continuity","meta":{"own":"harness_continuity","nativeId":"0b7ea"}}"#.into(),
                ..Default::default()
            }],
        })
        .await
        .unwrap();
    answer_delete(&core, &a.id, true).await;
    answer_delete(&core, &a.id, false).await;
    for _ in 0..500 {
        if ledger_has(
            &core,
            "original of a teleported claude-code session removed",
        )
        .await
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(ledger_has(&core, "claude-code session removed").await);
    assert!(rows_gone(&core, &a.id).await);
    assert!(core.store().session("hs").await.unwrap().is_none());
    assert!(core.store().session("moved").await.unwrap().is_some());
}

async fn rows_gone(core: &Core, node: &str) -> bool {
    rows(core, node).await.is_empty()
}
