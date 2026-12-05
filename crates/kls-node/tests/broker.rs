//! Local model brokers end to end over real TLS on loopback
//! (docs/local-llm.md): a broker joins with a broker token, is refused on
//! node RPCs, reports status and logs, and answers a belai host's
//! `Llm.Complete` over its reverse relay with the key Keleustes adds.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use kls_core::Core;
use kls_node::{Hub, hub, pki, run, token};
use kls_proto::v1::broker_client::BrokerClient;
use kls_proto::v1::llm_client::LlmClient;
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

/// Joins with a token of `token_kind`, asking to be `kind`.
async fn join(
    h: &Harness,
    token_kind: &str,
    kind: &str,
) -> Result<(String, Channel), tonic::Status> {
    let ca = h.hub.pki_ca_pem();
    let minted = h
        .hub
        .mint_token_kind("", token::DEFAULT_TTL_MS, "owner", token_kind)
        .await
        .unwrap();
    let p = token::Payload::decode(&minted.token).unwrap();
    let key = KeyPair::generate_for(&rcgen::PKCS_ED25519).unwrap();
    let csr = CertificateParams::default()
        .serialize_request(&key)
        .unwrap();
    let joined = NodeClient::new(channel(&h.addr, &ca, None).await)
        .join(pb::JoinRequest {
            kind: kind.into(),
            token_id: p.t,
            secret: URL_SAFE_NO_PAD.decode(p.s).unwrap(),
            csr_der: csr.der().to_vec(),
            host: Some(pb::HostAdvert {
                hostname: format!("{kind}-host"),
                ..Default::default()
            }),
        })
        .await?
        .into_inner();
    let cert = ::pem::encode(&::pem::Pem::new("CERTIFICATE", joined.client_cert_der));
    let id = Identity::from_pem(cert, key.serialize_pem());
    Ok((joined.node_id, channel(&h.addr, &ca, Some(id)).await))
}

async fn link(
    chan: &Channel,
    kind: &str,
) -> (
    mpsc::Sender<pb::NodeFrame>,
    tonic::Streaming<pb::ServerFrame>,
) {
    let (tx, rx) = mpsc::channel(8);
    tx.send(pb::NodeFrame {
        body: Some(node_frame::Body::Hello(pb::Hello {
            kind: kind.into(),
            ..Default::default()
        })),
        ..Default::default()
    })
    .await
    .unwrap();
    let mut down = NodeClient::new(chan.clone())
        .link(ReceiverStream::new(rx))
        .await
        .unwrap()
        .into_inner();
    let w = down.message().await.unwrap().unwrap();
    assert!(matches!(w.body, Some(server_frame::Body::Welcome(_))));
    (tx, down)
}

async fn until<F: std::future::Future<Output = bool>>(mut f: impl FnMut() -> F) {
    for _ in 0..250 {
        if f().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("condition not met in 5 s");
}

#[tokio::test]
async fn a_broker_joins_reports_and_answers_over_the_relay() {
    let h = start().await;

    // A broker token makes a broker; asking for another kind is refused.
    assert!(join(&h, "broker", "node").await.is_err());
    let (broker_id, broker) = join(&h, "broker", "broker").await.unwrap();
    assert_eq!(
        h.core()
            .store()
            .node(&broker_id)
            .await
            .unwrap()
            .unwrap()
            .kind,
        "broker"
    );

    // A broker certificate is not a belai host's.
    let refused = SessionsClient::new(broker.clone())
        .upsert(pb::SessionUpsert {
            session_id: "s1".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(refused.code(), tonic::Code::PermissionDenied, "{refused:?}");

    // Link: the advert's broker caps and a status frame are stored.
    let (tx, _down) = link(&broker, "broker").await;
    tx.send(pb::NodeFrame {
        body: Some(node_frame::Body::Host(pb::HostAdvert {
            hostname: "gpu-box".into(),
            capabilities: Some(pb::Capabilities {
                broker: Some(pb::BrokerCaps {
                    version: "0.1.0".into(),
                    sandbox: true,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        })),
        ..Default::default()
    })
    .await
    .unwrap();
    tx.send(pb::NodeFrame {
        body: Some(node_frame::Body::BrokerStatus(pb::BrokerStatus {
            version: "0.1.0".into(),
            servers: vec![pb::ModelServer {
                provider_id: "gemma".into(),
                state: "ready".into(),
                served_model_name: "gemma-4-e2b".into(),
                max_model_len: 131072,
                ..Default::default()
            }],
            ..Default::default()
        })),
        ..Default::default()
    })
    .await
    .unwrap();
    let core = h.core().clone();
    let id = broker_id.clone();
    until(|| {
        let (core, id) = (core.clone(), id.clone());
        async move {
            core.broker_status_of(&id)
                .await
                .unwrap()
                .is_some_and(|(_, s, c)| s.servers.len() == 1 && c.sandbox)
        }
    })
    .await;
    let caps = h
        .core()
        .store()
        .node(&broker_id)
        .await
        .unwrap()
        .unwrap()
        .host
        .capabilities;
    assert!(caps.broker && !caps.takes_dispatch("session"));

    // Logs: stored once, with the ack per source.
    let batch = pb::LogBatch {
        lines: vec![
            pb::LogLine {
                source: "server:gemma".into(),
                seq: 7,
                at_ms: 1,
                level: "info".into(),
                text: "main: server is listening on http://127.0.0.1:1".into(),
            },
            pb::LogLine {
                source: "broker".into(),
                seq: 3,
                at_ms: 1,
                level: "info".into(),
                text: "token hf_abcdefghijklmnopqrstuvwxyz".into(),
            },
        ],
    };
    let ack = BrokerClient::new(broker.clone())
        .logs(tokio_stream::iter(vec![batch]))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ack.stored.get("server:gemma"), Some(&7));
    let tail = h
        .core()
        .store()
        .broker_log_tail(&broker_id, "broker", "", 10)
        .await
        .unwrap();
    assert!(!tail[0].text.contains("abcdefghij"), "{}", tail[0].text);

    // A provider on the broker, on and offered to hosts.
    kls_core::llm::providers::ensure_seed_profiles(h.core())
        .await
        .unwrap();
    let (mut p, key) = kls_core::llm::providers::save(
        h.core(),
        kls_core::llm::providers::ProviderInput {
            id: "gemma".into(),
            node_id: broker_id.clone(),
            profile_id: "gemma-4-e2b-llama-vulkan-q4km".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let key = key.unwrap();
    p.enabled = true;
    p.dispatch_enabled = true;
    h.core().store().upsert_llm_provider(&p).await.unwrap();

    // The broker holds the relay; it answers what comes down.
    let (up_tx, up_rx) = mpsc::channel(8);
    let mut down = BrokerClient::new(broker.clone())
        .relay(ReceiverStream::new(up_rx))
        .await
        .unwrap()
        .into_inner();
    until(|| async { kls_node::broker::relay_online(&broker_id) }).await;
    let want = format!("Bearer {key}");
    let answer = tokio::spawn(async move {
        let d = down.message().await.unwrap().unwrap();
        assert_eq!(d.provider_id, "gemma");
        assert_eq!(d.path, "/v1/chat/completions");
        // Keleustes put the vault key in; the host's own header is gone.
        assert_eq!(d.headers.get("authorization"), Some(&want));
        up_tx
            .send(pb::RelayUp {
                req_id: d.req_id.clone(),
                status: 200,
                body: b"{\"ok\":".to_vec(),
                ..Default::default()
            })
            .await
            .unwrap();
        up_tx
            .send(pb::RelayUp {
                req_id: d.req_id,
                body: b"true}".to_vec(),
                end: true,
                ..Default::default()
            })
            .await
            .unwrap();
        up_tx
    });

    // A belai host asks through Llm.Complete.
    let (_node_id, node) = join(&h, "node", "").await.unwrap();
    let mut headers = std::collections::HashMap::new();
    headers.insert(
        "authorization".to_string(),
        "Bearer placeholder".to_string(),
    );
    headers.insert("content-type".to_string(), "application/json".to_string());
    let mut s = LlmClient::new(node.clone())
        .complete(pb::LlmRequest {
            provider_id: "gemma".into(),
            method: "POST".into(),
            path: "/v1/chat/completions".into(),
            headers,
            body: b"{}".to_vec(),
        })
        .await
        .unwrap()
        .into_inner();
    let mut body = Vec::new();
    let mut status = 0;
    while let Some(c) = tokio::time::timeout(Duration::from_secs(5), s.message())
        .await
        .unwrap()
        .unwrap()
    {
        if status == 0 {
            status = c.status;
        }
        body.extend(c.body);
    }
    assert_eq!(status, 200);
    assert_eq!(body, b"{\"ok\":true}");
    let _keep = answer.await.unwrap();

    // A node may not call Broker.*; a provider that is not offered is unknown.
    assert!(
        BrokerClient::new(node.clone())
            .logs(tokio_stream::iter(Vec::<pb::LogBatch>::new()))
            .await
            .is_err()
    );
    p.dispatch_enabled = false;
    h.core().store().upsert_llm_provider(&p).await.unwrap();
    let e = LlmClient::new(node)
        .complete(pb::LlmRequest {
            provider_id: "gemma".into(),
            method: "GET".into(),
            path: "/v1/models".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(e.code(), tonic::Code::NotFound);
}
