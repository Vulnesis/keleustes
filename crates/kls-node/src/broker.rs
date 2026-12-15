//! Local model brokers (docs/local-llm.md): the `Broker` service a
//! `kls-broker` calls (log shipping, the reverse relay), the `Llm` service a
//! belai host calls to reach a provider over that relay, and the status
//! frame on `Node.Link`.
//!
//! Only a broker certificate may call `Broker.*`; only a belai node may call
//! `Llm.Complete`, and only for a provider that is on with dispatch on.
//! Relayed traffic is not stored: ids and counts become an event.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use kls_core::llm::status as st;
use kls_proto::v1::{self as pb, broker_server::Broker, llm_server::Llm};
use tokio::sync::{broadcast, mpsc};
use tokio_stream::Stream;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status, Streaming};

use crate::server::{Hub, authenticate, authenticate_kinds, internal};

/// Largest relayed request body.
const MAX_BODY: usize = 32 << 20;
/// How long a relayed request may wait for its first frame.
const FIRST_FRAME: Duration = Duration::from_secs(300);

struct RelayConn {
    conn: u64,
    down: mpsc::Sender<Result<pb::RelayDown, Status>>,
    pending: Mutex<HashMap<String, mpsc::Sender<pb::RelayUp>>>,
}

static RELAYS: LazyLock<Mutex<HashMap<String, Arc<RelayConn>>>> = LazyLock::new(Mutex::default);
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Live log lines per broker, for the UI's follow view.
static FOLLOW: LazyLock<Mutex<HashMap<String, broadcast::Sender<pb::LogLine>>>> =
    LazyLock::new(Mutex::default);

/// Subscribes to a broker's log lines as they arrive.
pub fn follow(node_id: &str) -> broadcast::Receiver<pb::LogLine> {
    FOLLOW
        .lock()
        .unwrap()
        .entry(node_id.to_string())
        .or_insert_with(|| broadcast::channel(1024).0)
        .subscribe()
}

/// Whether a broker holds a relay stream now.
pub fn relay_online(node_id: &str) -> bool {
    RELAYS.lock().unwrap().contains_key(node_id)
}

fn gpu(g: pb::Gpu) -> st::Gpu {
    st::Gpu {
        backend: g.backend,
        name: g.name,
        vram_total: g.vram_total,
        vram_free: g.vram_free,
        util_pct: g.util_pct,
        driver: g.driver,
    }
}

/// The wire status as the core's type.
pub fn status_of(s: pb::BrokerStatus) -> st::BrokerStatus {
    st::BrokerStatus {
        at_ms: s.at_ms,
        version: s.version,
        gpus: s.gpus.into_iter().map(gpu).collect(),
        ram_free: s.ram_free,
        disk_free: s.disk_free,
        servers: s
            .servers
            .into_iter()
            .map(|v| st::ModelServer {
                provider_id: v.provider_id,
                profile_id: v.profile_id,
                runtime: v.runtime,
                state: v.state,
                pid: v.pid,
                port: v.port,
                served_model_name: v.served_model_name,
                max_model_len: v.max_model_len,
                in_flight: v.in_flight,
                queued: v.queued,
                tok_s: v.tok_s,
                ttft_p50_ms: v.ttft_p50_ms,
                last_error_class: v.last_error_class,
                sandboxed: v.sandboxed,
                requests: v.requests,
                errors: v.errors,
                base_url: v.base_url,
                load_pct: v.load_pct,
                mem_bytes: v.mem_bytes,
                vram_bytes: v.vram_bytes,
                idle_ms: v.idle_ms,
            })
            .collect(),
        downloads: s
            .downloads
            .into_iter()
            .map(|d| st::ModelDownload {
                repo: d.repo,
                file: d.file,
                bytes: d.bytes,
                total: d.total,
                state: d.state,
                error: d.error,
            })
            .collect(),
        models: s
            .models
            .into_iter()
            .map(|m| st::LocalModel {
                key: m.key,
                bytes: m.bytes,
                path: m.path,
            })
            .collect(),
    }
}

pub fn caps_of(c: pb::BrokerCaps) -> st::BrokerCaps {
    st::BrokerCaps {
        version: c.version,
        runtimes: c
            .runtimes
            .into_iter()
            .take(32)
            .map(|r| st::BrokerRuntime {
                id: r.id,
                installed: r.installed,
                version: r.version,
                path: r.path,
                runner: r.runner,
            })
            .collect(),
        sandbox: c.sandbox,
        features: c.features.into_iter().take(32).collect(),
        gpus: c.gpus.into_iter().take(16).map(gpu).collect(),
        ram_bytes: c.ram_bytes,
        proxy_url: c.proxy_url.chars().take(200).collect(),
    }
}

/// `NodeFrame.broker_status`: only a broker's frame is applied.
pub async fn apply_status(hub: &Hub, node_id: &str, s: pb::BrokerStatus) -> Result<()> {
    let core = hub.core();
    match core.store().node(node_id).await? {
        Some(n) if n.kind == "broker" => core.broker_status_apply(node_id, status_of(s)).await,
        _ => Ok(()),
    }
}

/// A broker's advert carries its capabilities.
pub async fn apply_caps(hub: &Hub, node_id: &str, caps: pb::BrokerCaps) -> Result<()> {
    let core = hub.core();
    match core.store().node(node_id).await? {
        Some(n) if n.kind == "broker" => core.broker_caps_apply(node_id, &caps_of(caps)).await,
        _ => Ok(()),
    }
}

/// Sends one request over a broker's relay; frames arrive on the receiver.
pub async fn relay_request(
    node_id: &str,
    mut d: pb::RelayDown,
) -> Result<mpsc::Receiver<pb::RelayUp>> {
    let conn = RELAYS
        .lock()
        .unwrap()
        .get(node_id)
        .cloned()
        .ok_or_else(|| anyhow!("the broker holds no relay"))?;
    if d.req_id.is_empty() {
        d.req_id = uuid::Uuid::now_v7().to_string();
    }
    let (tx, rx) = mpsc::channel(256);
    conn.pending.lock().unwrap().insert(d.req_id.clone(), tx);
    if conn.down.send(Ok(d.clone())).await.is_err() {
        conn.pending.lock().unwrap().remove(&d.req_id);
        bail!("the broker's relay closed");
    }
    Ok(rx)
}

/// Cancels a relayed request (the client went away).
pub async fn relay_cancel(node_id: &str, req_id: &str) {
    let conn = RELAYS.lock().unwrap().get(node_id).cloned();
    if let Some(c) = conn {
        c.pending.lock().unwrap().remove(req_id);
        let _ = c
            .down
            .send(Ok(pb::RelayDown {
                req_id: req_id.into(),
                cancel: true,
                ..Default::default()
            }))
            .await;
    }
}

/// [`relay_request`] collected whole (Keleustes's own calls).
pub async fn relay_collect(
    node_id: &str,
    r: kls_core::gateway::RelayRequest,
) -> Result<kls_core::gateway::RelayResponse> {
    let mut rx = relay_request(
        node_id,
        pb::RelayDown {
            req_id: String::new(),
            provider_id: r.provider_id,
            method: r.method,
            path: r.path,
            headers: r.headers.into_iter().collect(),
            body: r.body,
            cancel: false,
        },
    )
    .await?;
    let mut out = kls_core::gateway::RelayResponse::default();
    let mut first = true;
    loop {
        let wait = if first {
            FIRST_FRAME
        } else {
            Duration::from_secs(120)
        };
        let Ok(Some(u)) = tokio::time::timeout(wait, rx.recv()).await else {
            bail!("the broker stopped answering");
        };
        if first {
            out.status = u.status as u16;
            out.headers = u.headers.into_iter().collect();
            first = false;
        }
        out.body.extend_from_slice(&u.body);
        if out.body.len() > MAX_BODY {
            bail!("relayed answer too large");
        }
        if u.end {
            if !u.error.is_empty() && out.status == 0 {
                bail!("relay: {}", u.error);
            }
            return Ok(out);
        }
    }
}

pub struct Svc {
    pub hub: Hub,
}

type DownStream = Pin<Box<dyn Stream<Item = Result<pb::RelayDown, Status>> + Send + 'static>>;

#[tonic::async_trait]
impl Broker for Svc {
    async fn logs(
        &self,
        req: Request<Streaming<pb::LogBatch>>,
    ) -> Result<Response<pb::LogAck>, Status> {
        let (node_id, _) = authenticate_kinds(&self.hub, &req, &["broker"]).await?;
        let mut stream = req.into_inner();
        let mut stored = std::collections::HashMap::new();
        while let Some(batch) = stream.message().await? {
            if batch.lines.len() > kls_core::llm::logs::MAX_BATCH {
                return Err(Status::invalid_argument("too many lines in one batch"));
            }
            if let Some(tx) = FOLLOW.lock().unwrap().get(&node_id) {
                for l in &batch.lines {
                    let _ = tx.send(pb::LogLine {
                        text: kls_core::llm::logs::scrub(&l.text),
                        ..l.clone()
                    });
                }
            }
            let lines = batch
                .lines
                .into_iter()
                .map(|l| kls_core::llm::logs::LineIn {
                    source: l.source,
                    seq: l.seq,
                    at_ms: l.at_ms,
                    level: l.level,
                    text: l.text,
                })
                .collect();
            let heads = self
                .hub
                .core()
                .broker_logs_ingest(&node_id, lines)
                .await
                .map_err(internal)?;
            for (k, v) in heads {
                stored.insert(k, v.max(0) as u64);
            }
        }
        Ok(Response::new(pb::LogAck { stored }))
    }

    type RelayStream = DownStream;

    async fn relay(
        &self,
        req: Request<Streaming<pb::RelayUp>>,
    ) -> Result<Response<Self::RelayStream>, Status> {
        let (node_id, _) = authenticate_kinds(&self.hub, &req, &["broker"]).await?;
        let (down_tx, down_rx) = mpsc::channel(64);
        let conn = Arc::new(RelayConn {
            conn: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            down: down_tx,
            pending: Mutex::default(),
        });
        RELAYS.lock().unwrap().insert(node_id.clone(), conn.clone());
        let mut up = req.into_inner();
        tokio::spawn(async move {
            while let Ok(Some(u)) = up.message().await {
                if u.req_id.is_empty() {
                    continue;
                }
                let tx = conn.pending.lock().unwrap().get(&u.req_id).cloned();
                if let Some(tx) = tx {
                    let end = u.end;
                    if tx.send(u.clone()).await.is_err() || end {
                        conn.pending.lock().unwrap().remove(&u.req_id);
                    }
                }
            }
            // The stream ended: fail what is still in flight.
            let mut relays = RELAYS.lock().unwrap();
            if relays.get(&node_id).map(|c| c.conn) == Some(conn.conn) {
                relays.remove(&node_id);
            }
            conn.pending.lock().unwrap().clear();
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(down_rx))))
    }
}

pub struct LlmSvc {
    pub hub: Hub,
}

type ChunkStream = Pin<Box<dyn Stream<Item = Result<pb::LlmChunk, Status>> + Send + 'static>>;

/// Request headers a belai host may pass through. Never `authorization`:
/// the node certificate is the host's credential, and Keleustes adds the
/// provider's key from the vault.
const PASS: [&str; 5] = [
    "content-type",
    "accept",
    "traceparent",
    "x-belai-session-id",
    "x-vulnetix-nonce-mode",
];
const PATHS: [&str; 6] = [
    "/v1/chat/completions",
    "/v1/completions",
    "/v1/embeddings",
    "/v1/responses",
    "/v1/models",
    "/v1/nonces",
];

#[tonic::async_trait]
impl Llm for LlmSvc {
    type CompleteStream = ChunkStream;

    async fn complete(
        &self,
        req: Request<pb::LlmRequest>,
    ) -> Result<Response<Self::CompleteStream>, Status> {
        let node = authenticate(&self.hub, &req).await?;
        let r = req.into_inner();
        let core = self.hub.core().clone();
        let path = r.path.split('?').next().unwrap_or("");
        if !PATHS.contains(&path)
            || r.body.len() > MAX_BODY
            || !matches!(r.method.as_str(), "GET" | "POST")
        {
            return Err(Status::invalid_argument("path, method or body refused"));
        }
        let p = core
            .store()
            .llm_provider(&r.provider_id)
            .await
            .map_err(internal)?
            .filter(|p| p.enabled && p.dispatch_enabled)
            .ok_or_else(|| Status::not_found("no such provider offered to hosts"))?;
        if let Err(e) = kls_core::control::check(&core, "llm", &p.id, &format!("node:{node}")).await
        {
            return Err(Status::failed_precondition(e.to_string()));
        }
        let key = kls_core::llm::providers::client_key(&core, &p.id, "llm_relay")
            .await
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        let mut headers: std::collections::HashMap<String, String> = r
            .headers
            .into_iter()
            .filter(|(k, _)| PASS.contains(&k.to_ascii_lowercase().as_str()))
            .map(|(k, v)| (k.to_ascii_lowercase(), v))
            .collect();
        headers.insert("authorization".into(), format!("Bearer {key}"));
        let req_id = uuid::Uuid::now_v7().to_string();
        let mut rx = relay_request(
            &p.node_id,
            pb::RelayDown {
                req_id: req_id.clone(),
                provider_id: p.id.clone(),
                method: r.method.clone(),
                path: r.path.clone(),
                headers,
                body: r.body,
                cancel: false,
            },
        )
        .await
        .map_err(|e| Status::unavailable(e.to_string()))?;
        let (tx, out) = mpsc::channel(64);
        let broker = p.node_id.clone();
        let provider = p.id.clone();
        tokio::spawn(async move {
            let started = kls_store::now_ms();
            let mut bytes = 0usize;
            let mut status = 0u32;
            loop {
                let Ok(Some(u)) = tokio::time::timeout(FIRST_FRAME, rx.recv()).await else {
                    let _ = tx
                        .send(Ok(pb::LlmChunk {
                            error: "the broker stopped answering".into(),
                            ..Default::default()
                        }))
                        .await;
                    break;
                };
                if status == 0 {
                    status = u.status;
                }
                bytes += u.body.len();
                let end = u.end;
                let chunk = pb::LlmChunk {
                    status: u.status,
                    headers: u.headers,
                    body: u.body,
                    error: u.error,
                };
                if tx.send(Ok(chunk)).await.is_err() {
                    // The host went away: tell the broker.
                    if !end {
                        relay_cancel(&broker, &req_id).await;
                    }
                    break;
                }
                if end {
                    break;
                }
            }
            let _ = core
                .emit(
                    "llm.relayed",
                    &provider,
                    &serde_json::json!({ "node": node, "broker": broker, "status": status, "bytes": bytes, "ms": kls_store::now_ms() - started }),
                )
                .await;
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(out))))
    }
}
