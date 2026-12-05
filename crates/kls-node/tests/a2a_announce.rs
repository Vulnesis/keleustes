//! A2A announce and mandatory acks over real TLS on loopback (harnesses.md,
//! Phase 2): fan-out to every live session, noop and plan acks back to the
//! sender, unreachable and expired recipients, the caps, the kill switch,
//! the blackout and the rate limit, crew threads kept, and the audit rows.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use kls_core::Core;
use kls_core::harness::OWNER_AGENT;
use kls_core::harness::announce::{self, status};
use kls_node::{Hub, hub, pki, run, token};
use kls_proto::v1::board_client::BoardClient;
use kls_proto::v1::node_client::NodeClient;
use kls_proto::v1::sessions_client::SessionsClient;
use kls_proto::v1::{self as pb, node_frame, server_frame};
use rcgen::{CertificateParams, KeyPair};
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

/// A joined node: its id and an mTLS channel.
struct TestNode {
    id: String,
    chan: Channel,
}

impl TestNode {
    fn sessions(&self) -> SessionsClient<Channel> {
        SessionsClient::new(self.chan.clone())
    }
    fn board(&self) -> BoardClient<Channel> {
        BoardClient::new(self.chan.clone())
    }
    fn agent(&self, s: &str) -> String {
        format!("{}:{s}", self.id)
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

async fn join(h: &Harness, caps: pb::Capabilities) -> TestNode {
    let ca = h.hub.pki_ca_pem();
    let minted = h.hub.mint_token("", token::DEFAULT_TTL_MS).await.unwrap();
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
                hostname: "worker".into(),
                capabilities: Some(caps),
                trusted_dirs: vec!["/work".into()],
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

async fn next<T>(s: &mut tonic::Streaming<T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), s.message())
        .await
        .expect("stream timed out")
        .unwrap()
        .expect("stream ended")
}

fn upsert(id: &str) -> pb::SessionUpsert {
    pb::SessionUpsert {
        session_id: id.into(),
        title: "fix the build".into(),
        cwd: "/work/api".into(),
        kind: "rc".into(),
        state: "live".into(),
        started_at_ms: 1,
        updated_at_ms: 1,
        ..Default::default()
    }
}

fn caps(announce: bool) -> pb::Capabilities {
    pb::Capabilities {
        a2a_announce: announce,
        ..Default::default()
    }
}

/// A linked node (online) with live sessions.
async fn node(
    h: &Harness,
    announce: bool,
    sessions: &[&str],
) -> (TestNode, mpsc::Sender<pb::NodeFrame>) {
    let n = join(h, caps(announce)).await;
    let (tx, _down) = n.link().await;
    for s in sessions {
        n.sessions().upsert(upsert(s)).await.unwrap();
    }
    (n, tx)
}

fn announce_env(from: &str, text: &str) -> pb::A2aEnvelope {
    pb::A2aEnvelope {
        from: from.into(),
        kind: "announce".into(),
        text: text.into(),
        ..Default::default()
    }
}

fn ack(from: &str, reply_to: &str, decision: &str, text: &str) -> pb::A2aEnvelope {
    pb::A2aEnvelope {
        from: from.into(),
        kind: "ack".into(),
        reply_to: reply_to.into(),
        decision: decision.into(),
        text: text.into(),
        ..Default::default()
    }
}

fn statuses(list: &[pb::A2aRecipient]) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = list
        .iter()
        .map(|r| (r.agent_id.clone(), r.status.clone()))
        .collect();
    v.sort();
    v
}

async fn ledger_msgs(core: &Core) -> Vec<String> {
    core.audit_entries(&Default::default())
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.msg)
        .collect()
}

async fn inbox(n: &TestNode, agent: &str) -> tonic::Streaming<pb::A2aEnvelope> {
    n.board()
        .a2a_receive(pb::A2aReceiveRequest {
            to: vec![agent.into()],
            after: 0,
        })
        .await
        .unwrap()
        .into_inner()
}

#[tokio::test]
async fn announce_fans_out_and_acks_return_to_the_sender() {
    let h = start().await;
    let (a, _ta) = node(&h, true, &["s1", "s2"]).await;
    let (b, _tb) = node(&h, true, &["s3"]).await;
    // An older host: its session is unreachable.
    let (c, _tc) = node(&h, false, &["s4"]).await;
    let (a1, a2, b1, c1) = (a.agent("s1"), a.agent("s2"), b.agent("s3"), c.agent("s4"));

    let sent = a
        .board()
        .a2a_send(announce_env(&a1, "I am renaming src/a.go to src/b.go"))
        .await
        .unwrap()
        .into_inner();
    assert!(sent.delivered, "{}", sent.refused);
    let bid = sent.broadcast_id.clone();
    assert_eq!(sent.id, bid);
    let mut want = vec![
        (a2.clone(), status::PENDING.to_string()),
        (b1.clone(), status::PENDING.to_string()),
        (c1.clone(), status::UNREACHABLE.to_string()),
    ];
    want.sort();
    assert_eq!(
        statuses(&sent.recipients),
        want,
        "the sender is not a recipient"
    );

    // Each reachable recipient gets its own addressed copy.
    let mut b_in = inbox(&b, &b1).await;
    let got = next(&mut b_in).await;
    assert_eq!(
        (
            got.kind.as_str(),
            got.to.as_str(),
            got.broadcast_id.as_str()
        ),
        ("announce", b1.as_str(), bid.as_str())
    );
    assert_eq!(got.thread_id, bid);
    // The old host gets nothing.
    let mut c_in = inbox(&c, &c1).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(300), c_in.message())
            .await
            .is_err()
    );

    // A noop ack to the delivery row, a plan ack to the parent.
    let k1 = b
        .board()
        .a2a_send(ack(&b1, &got.id, "noop", "not touching it"))
        .await
        .unwrap()
        .into_inner();
    assert!(k1.delivered);
    let plan = "1. rebase on main\n2. update imports of src/a.go";
    // As belai sends it: reply_to and broadcast_id both name the parent.
    let k2 = a
        .board()
        .a2a_send(pb::A2aEnvelope {
            broadcast_id: bid.clone(),
            ..ack(&a2, &bid, "plan", plan)
        })
        .await
        .unwrap()
        .into_inner();
    assert!(k2.delivered);

    // Both acks reach the sender, in the announce's thread; the parent row
    // itself is never delivered.
    let mut a_in = inbox(&a, &a1).await;
    let mut acks = [next(&mut a_in).await, next(&mut a_in).await];
    acks.sort_by_key(|m| m.seq);
    assert!(
        acks.iter()
            .all(|m| m.kind == "ack" && m.to == a1 && m.thread_id == bid)
    );
    assert_eq!(acks[0].decision, "noop");
    assert_eq!(
        (acks[1].decision.as_str(), acks[1].text.as_str()),
        ("plan", plan)
    );

    let st = a
        .board()
        .a2a_ack_status(pb::A2aAckStatusRequest {
            broadcast_id: bid.clone(),
        })
        .await
        .unwrap()
        .into_inner();
    let mut want = vec![
        (a2.clone(), status::PLAN.to_string()),
        (b1.clone(), status::NOOP.to_string()),
        (c1.clone(), status::UNREACHABLE.to_string()),
    ];
    want.sort();
    assert_eq!(statuses(&st.recipients), want);
    let b_row = st.recipients.iter().find(|r| r.agent_id == b1).unwrap();
    assert_eq!(b_row.ack_id, k1.id);
    // Only the sender's node reads the acks.
    let err = b
        .board()
        .a2a_ack_status(pb::A2aAckStatusRequest {
            broadcast_id: bid.clone(),
        })
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::PermissionDenied);

    // A second ack does not change the first.
    b.board()
        .a2a_send(ack(&b1, &got.id, "plan", "changed my mind"))
        .await
        .unwrap();
    let r = h.core().a2a_ack_status(&bid).await.unwrap();
    assert_eq!(r.iter().find(|r| r.agent_id == b1).unwrap().status, "noop");

    // Refused acks: not a recipient, too long, not an ack decision, no announce.
    for (env, what) in [
        (ack(&a1, &bid, "noop", ""), "the sender"),
        (ack(&a2, &got.id, "noop", ""), "another agent's delivery"),
        (
            ack(
                &b1,
                &got.id,
                "noop",
                &"x".repeat(announce::NOOP_TEXT_MAX + 1),
            ),
            "a long noop",
        ),
        (
            ack(
                &b1,
                &got.id,
                "plan",
                &"x".repeat(announce::PLAN_TEXT_MAX + 1),
            ),
            "a 4097-byte plan",
        ),
        (ack(&b1, &got.id, "adjust", "x"), "a legacy decision"),
        (ack(&b1, "a2a-nope", "noop", ""), "no announce"),
    ] {
        let node = if env.from.starts_with(&a.id) { &a } else { &b };
        let err = node.board().a2a_send(env).await.unwrap_err();
        assert_eq!(err.code(), tonic::Code::InvalidArgument, "{what}");
    }
    // A 4097-byte announce is refused.
    let err = a
        .board()
        .a2a_send(announce_env(&a1, &"x".repeat(4097)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::InvalidArgument);

    let msgs = ledger_msgs(h.core()).await;
    for m in [
        "A2A announce sent",
        "A2A ack received",
        "A2A ack refused",
        "A2A announce refused",
    ] {
        assert!(msgs.iter().any(|x| x == m), "{m} audited: {msgs:?}");
    }
    // The audit carries the plan's hash, never its text.
    let ev = h.core().store().recent_events(500).await.unwrap();
    for e in ev.iter().filter(|e| e.kind.starts_with("a2a.")) {
        assert!(!e.data_json.contains("rebase on main"), "{}", e.data_json);
        assert!(!e.data_json.contains("renaming"), "{}", e.data_json);
    }
}

#[tokio::test]
async fn blackout_kill_switch_and_rate_limit_refuse() {
    let h = start().await;
    let (a, _ta) = node(&h, true, &["s1"]).await;
    let (b, _tb) = node(&h, true, &["s2"]).await;
    let (a1, b1) = (a.agent("s1"), b.agent("s2"));
    let first = a
        .board()
        .a2a_send(announce_env(&a1, "heads up"))
        .await
        .unwrap()
        .into_inner();
    assert!(first.delivered);

    h.core().set_a2a_blackout(true, "drill").await.unwrap();
    let r = a
        .board()
        .a2a_send(announce_env(&a1, "during the blackout"))
        .await
        .unwrap()
        .into_inner();
    assert!(
        !r.delivered && r.refused.contains("a2a_blackout"),
        "{}",
        r.refused
    );
    let r = b
        .board()
        .a2a_send(ack(&b1, &first.id, "noop", ""))
        .await
        .unwrap()
        .into_inner();
    assert!(!r.delivered, "acks are withheld too");
    h.core().set_a2a_blackout(false, "").await.unwrap();

    kls_core::control::pause(h.core(), "incident")
        .await
        .unwrap();
    let r = a
        .board()
        .a2a_send(announce_env(&a1, "while paused"))
        .await
        .unwrap()
        .into_inner();
    assert!(
        !r.delivered && r.refused.contains("kill_switch"),
        "{}",
        r.refused
    );
    let r = b
        .board()
        .a2a_send(ack(&b1, &first.id, "noop", ""))
        .await
        .unwrap()
        .into_inner();
    assert!(
        !r.delivered && r.refused.contains("kill_switch"),
        "{}",
        r.refused
    );
    kls_core::control::resume(h.core()).await.unwrap();
    let st = h.core().a2a_ack_status(&first.id).await.unwrap();
    assert_eq!(st[0].status, status::PENDING, "no refused ack was recorded");

    // Three a minute per sender: the first counts.
    for i in 0..2 {
        let r = a
            .board()
            .a2a_send(announce_env(&a1, &format!("note {i}")))
            .await
            .unwrap()
            .into_inner();
        assert!(r.delivered, "{}", r.refused);
    }
    let r = a
        .board()
        .a2a_send(announce_env(&a1, "one too many"))
        .await
        .unwrap()
        .into_inner();
    assert!(
        !r.delivered && r.refused.contains("rate limit"),
        "{}",
        r.refused
    );
    // Another sender has its own budget.
    let r = b
        .board()
        .a2a_send(announce_env(&b1, "mine"))
        .await
        .unwrap()
        .into_inner();
    assert!(r.delivered, "{}", r.refused);
    // A resent announce (same id) returns what was stored, uncounted.
    let again = a
        .board()
        .a2a_send(pb::A2aEnvelope {
            id: first.id.clone(),
            ..announce_env(&a1, "heads up")
        })
        .await
        .unwrap()
        .into_inner();
    assert!(again.delivered);
    assert_eq!(again.broadcast_id, first.id);
    assert_eq!(again.recipients.len(), 1);

    let msgs = ledger_msgs(h.core()).await;
    assert!(
        msgs.iter().filter(|m| *m == "A2A announce refused").count() >= 3,
        "{msgs:?}"
    );
}

#[tokio::test]
async fn owner_announce_expires_and_crew_thread_is_kept() {
    let h = start().await;
    let (a, _ta) = node(&h, true, &["s1", "s2"]).await;
    let (a1, a2) = (a.agent("s1"), a.agent("s2"));

    // The owner announces: every live session is a recipient.
    let sent = h
        .core()
        .send_owner_a2a("", "main is frozen until 5pm", "")
        .await
        .unwrap();
    assert!(sent.delivered);
    assert_eq!(sent.recipients.len(), 2);
    let bid = sent.broadcast_id.clone();
    let mut a_in = inbox(&a, &a1).await;
    let got = next(&mut a_in).await;
    assert_eq!(
        (got.from.as_str(), got.kind.as_str()),
        (OWNER_AGENT, "announce")
    );
    a.board()
        .a2a_send(ack(&a1, &got.id, "noop", "ok"))
        .await
        .unwrap();
    // The ack goes to the owner.
    let rows = h.core().a2a_thread(&bid).await.unwrap();
    let k = rows.iter().find(|m| m.kind == "ack").unwrap();
    assert_eq!(k.to, OWNER_AGENT);

    // Nobody else acks: past the TTL the rest expire, audited.
    let later = kls_store::now_ms() + announce::DEFAULT_ACK_TTL_MS + 1;
    assert_eq!(h.core().expire_acks(later).await.unwrap(), 1);
    let st = h.core().a2a_ack_status(&bid).await.unwrap();
    let mut got_st: Vec<(String, String)> = st
        .iter()
        .map(|r| (r.agent_id.clone(), r.status.clone()))
        .collect();
    got_st.sort();
    let mut want = vec![
        (a1.clone(), "noop".to_string()),
        (a2.clone(), "expired".to_string()),
    ];
    want.sort();
    assert_eq!(got_st, want);
    assert!(
        ledger_msgs(h.core())
            .await
            .iter()
            .any(|m| m == "A2A acks expired")
    );

    // A crew message and its reply stay in the crew thread, whatever thread
    // id the host sends back.
    let m = h
        .core()
        .send_owner_a2a(&a2, "status?", "crew:fixers")
        .await
        .unwrap()
        .message
        .unwrap();
    assert_eq!(m.thread_id, "crew:fixers");
    let reply = a
        .board()
        .a2a_send(pb::A2aEnvelope {
            from: a2.clone(),
            to: OWNER_AGENT.into(),
            kind: "reply".into(),
            reply_to: m.id.clone(),
            thread_id: "01JDERIVEDTHREAD0000000000".into(),
            text: "green".into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    let stored = h
        .core()
        .store()
        .a2a_message(&reply.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.thread_id, "crew:fixers");
    assert_eq!(stored.reply_to, m.id);
}
