//! `Broker.Relay`: the reverse tunnel for clients that cannot reach the
//! broker's port. Keleustes sends a `RelayDown` per request; the broker runs
//! it through the same pipeline as a direct request ([`crate::proxy::handle`]:
//! key check, nonce inspection, slots, metering) and streams the response
//! back as `RelayUp` frames ending with `end`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method};
use futures::StreamExt;
use kls_proto::v1 as pb;
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

use crate::proxy::{MAX_BODY, Proxy, handle};

/// Paths a relayed request may name.
const PATHS: [&str; 6] = [
    "/v1/chat/completions",
    "/v1/completions",
    "/v1/embeddings",
    "/v1/responses",
    "/v1/models",
    "/v1/nonces",
];
/// Request headers a relayed request may carry.
const HEADERS: [&str; 7] = [
    "authorization",
    "content-type",
    "accept",
    "traceparent",
    "x-belai-session-id",
    "x-request-id",
    crate::proxy::NONCE_MODE,
];

/// Turns one `RelayDown` into `RelayUp` frames on `tx`.
pub async fn serve_one(p: Proxy, d: pb::RelayDown, tx: mpsc::Sender<pb::RelayUp>) {
    let id = d.req_id.clone();
    let up = |status: u32, body: Vec<u8>, end: bool, error: String| pb::RelayUp {
        req_id: id.clone(),
        status,
        headers: Default::default(),
        body,
        end,
        error,
    };
    let (path, query) = d.path.split_once('?').unwrap_or((d.path.as_str(), ""));
    if !PATHS.contains(&path) || d.body.len() > MAX_BODY {
        let _ = tx
            .send(up(400, Vec::new(), true, "path or body refused".into()))
            .await;
        return;
    }
    let mut h = HeaderMap::new();
    for (k, v) in &d.headers {
        let k = k.to_ascii_lowercase();
        if HEADERS.contains(&k.as_str())
            && let (Ok(n), Ok(v)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            )
        {
            h.insert(n, v);
        }
    }
    let resp = match (d.method.as_str(), path) {
        ("GET", "/v1/models" | "/v1/nonces") => {
            // Reuse the axum routes for GETs.
            let uri = if query.is_empty() {
                path.to_string()
            } else {
                format!("{path}?{query}")
            };
            let mut req = axum::http::Request::builder().method(Method::GET).uri(uri);
            for (k, v) in h.iter() {
                req = req.header(k, v);
            }
            let Ok(req) = req.body(axum::body::Body::empty()) else {
                let _ = tx
                    .send(up(400, Vec::new(), true, "bad request".into()))
                    .await;
                return;
            };
            match tower::ServiceExt::oneshot(p.clone().router(), req).await {
                Ok(r) => r,
                Err(e) => match e {},
            }
        }
        ("POST", _) => handle(&p, Method::POST, path, &h, Bytes::from(d.body)).await,
        _ => {
            let _ = tx
                .send(up(405, Vec::new(), true, "method refused".into()))
                .await;
            return;
        }
    };
    let status = resp.status().as_u16() as u32;
    let mut first = pb::RelayUp {
        req_id: id.clone(),
        status,
        ..Default::default()
    };
    for (k, v) in resp.headers() {
        if let Ok(v) = v.to_str() {
            first.headers.insert(k.as_str().to_string(), v.to_string());
        }
    }
    if tx.send(first).await.is_err() {
        return;
    }
    let mut body = resp.into_body().into_data_stream();
    while let Some(c) = body.next().await {
        match c {
            Ok(b) => {
                if tx
                    .send(up(status, b.to_vec(), false, String::new()))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            Err(e) => {
                let _ = tx.send(up(status, Vec::new(), true, e.to_string())).await;
                return;
            }
        }
    }
    let _ = tx.send(up(status, Vec::new(), true, String::new())).await;
}

/// Holds the relay stream until it ends; returns when Keleustes closes it.
pub async fn run(
    p: Proxy,
    client: &mut pb::broker_client::BrokerClient<tonic::transport::Channel>,
) -> anyhow::Result<()> {
    let (tx, rx) = mpsc::channel::<pb::RelayUp>(256);
    // A hello frame so the server can register the stream at once.
    tx.send(pb::RelayUp::default()).await?;
    let mut down = client
        .relay(tokio_stream::wrappers::ReceiverStream::new(rx))
        .await?
        .into_inner();
    let running: Arc<Mutex<HashMap<String, AbortHandle>>> = Arc::default();
    while let Some(d) = down.message().await? {
        if d.cancel {
            if let Some(h) = running.lock().unwrap().remove(&d.req_id) {
                h.abort();
            }
            continue;
        }
        let id = d.req_id.clone();
        let task = tokio::spawn({
            let p = p.clone();
            let tx = tx.clone();
            let running = running.clone();
            let id = id.clone();
            async move {
                serve_one(p, d, tx).await;
                running.lock().unwrap().remove(&id);
            }
        });
        running.lock().unwrap().insert(id, task.abort_handle());
    }
    for (_, h) in running.lock().unwrap().drain() {
        h.abort();
    }
    Ok(())
}
