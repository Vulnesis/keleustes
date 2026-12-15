//! The OpenAI-compatible front door: `/v1/chat/completions`,
//! `/v1/completions`, `/v1/embeddings`, `/v1/responses`, `/v1/models` and
//! `/v1/nonces`, routed by the body's `model` to the ready server that
//! serves it.
//!
//! - **Keys.** A bearer key is hashed (SHA-256) and must be one Keleustes
//!   pushed for that server. Keys never touch disk here.
//! - **Nonces.** With `X-Vulnetix-Nonce-Mode` the body's delimiter blocks are
//!   checked against nonces issued to that key, stripped (enforce) or
//!   rewritten (canonical), and `X-Vulnetix-Firewall-Nonce` reports counts.
//! - **Latency.** Concurrency is bounded by the server's own slot count; the
//!   stream passes through chunk by chunk; usage is counted from the stream
//!   and handed to a bounded queue with `try_send`, never awaited.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use crate::audit::{Chain, Fact};
use crate::delimiters::{self, Mode};
use crate::logs::LogHub;
use crate::nonce::Issuer;
use crate::supervisor::{Server, Supervisor};
use crate::usage::Usage;

/// Largest request body accepted.
pub const MAX_BODY: usize = 32 << 20;
/// How long a request waits for a slot before 429.
const QUEUE_WAIT: Duration = Duration::from_secs(120);

pub const NONCE_MODE: &str = "x-vulnetix-nonce-mode";
pub const NONCE_REPORT: &str = "x-vulnetix-firewall-nonce";
/// Request headers passed upstream; everything else is dropped.
const PASS_HEADERS: [&str; 5] = [
    "content-type",
    "accept",
    "traceparent",
    "x-belai-session-id",
    "x-request-id",
];

#[derive(Clone)]
pub struct Proxy {
    pub sup: Arc<Supervisor>,
    pub nonces: Arc<Issuer>,
    pub usage: mpsc::Sender<Usage>,
    pub logs: LogHub,
    pub audit: Arc<Chain>,
    pub client: reqwest::Client,
    pub node_id: String,
    last_refusal: Arc<AtomicI64>,
    last_tamper: Arc<AtomicI64>,
}

pub fn key_hash(key: &str) -> String {
    hex::encode(Sha256::digest(key.as_bytes()))
}

fn bearer(h: &HeaderMap) -> Option<&str> {
    let v = h.get(header::AUTHORIZATION)?.to_str().ok()?;
    let k = v
        .strip_prefix("Bearer ")
        .or_else(|| v.strip_prefix("bearer "))?
        .trim();
    (!k.is_empty()).then_some(k)
}

/// An OpenAI-shaped error.
pub fn oai_error(status: StatusCode, kind: &str, msg: &str) -> Response {
    (
        status,
        axum::Json(json!({"error": {"message": msg, "type": kind, "code": status.as_u16()}})),
    )
        .into_response()
}

impl Proxy {
    pub fn new(
        sup: Arc<Supervisor>,
        nonces: Arc<Issuer>,
        usage: mpsc::Sender<Usage>,
        logs: LogHub,
        audit: Arc<Chain>,
        node_id: String,
    ) -> Self {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .pool_idle_timeout(Duration::from_secs(60))
            .build()
            .expect("client");
        Proxy {
            sup,
            nonces,
            usage,
            logs,
            audit,
            client,
            node_id,
            last_refusal: Arc::default(),
            last_tamper: Arc::default(),
        }
    }

    pub fn router(self) -> Router {
        Router::new()
            .route("/health", get(health))
            .route("/v1/models", get(models))
            .route("/v1/nonces", get(nonces))
            .route("/v1/chat/completions", post(forward))
            .route("/v1/completions", post(forward))
            .route("/v1/embeddings", post(forward))
            .route("/v1/responses", post(forward))
            .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY))
            .with_state(self)
    }

    /// Audits a refused key at most once a minute.
    fn refused(&self, why: &str) {
        let now = crate::nonce::now_ms();
        let last = self.last_refusal.load(Ordering::Relaxed);
        if now - last > 60_000
            && self
                .last_refusal
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            let _ = self
                .audit
                .record(Fact::new("broker.auth_refused").with("reason", why));
        }
        self.logs
            .push("proxy", "warn", &format!("refused a request: {why}"));
    }

    fn tampered(&self, n: u32) {
        let now = crate::nonce::now_ms();
        let last = self.last_tamper.load(Ordering::Relaxed);
        if now - last > 60_000
            && self
                .last_tamper
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            let _ = self
                .audit
                .record(Fact::new("broker.nonce_tampered").with("count", n));
        }
    }

    /// The key's hash when any server accepts it.
    #[allow(clippy::result_large_err)] // the error is the response itself, built once per refusal
    fn principal(&self, h: &HeaderMap) -> Result<String, Response> {
        let Some(k) = bearer(h) else {
            self.refused("missing_key");
            return Err(oai_error(
                StatusCode::UNAUTHORIZED,
                "authentication_error",
                "missing bearer key",
            ));
        };
        let kh = key_hash(k);
        if self.sup.all().iter().any(|s| s.accepts(&kh)) {
            Ok(kh)
        } else {
            self.refused("unknown_key");
            Err(oai_error(
                StatusCode::UNAUTHORIZED,
                "authentication_error",
                "key not accepted by this broker",
            ))
        }
    }
}

async fn health(State(p): State<Proxy>) -> Response {
    let servers: Vec<Value> = p
        .sup
        .snapshots()
        .into_iter()
        .map(|s| json!({"model": s.served_model_name, "state": s.state.as_str()}))
        .collect();
    axum::Json(json!({"status": "ok", "version": env!("CARGO_PKG_VERSION"), "servers": servers}))
        .into_response()
}

async fn models(State(p): State<Proxy>, h: HeaderMap) -> Response {
    let kh = match p.principal(&h) {
        Ok(k) => k,
        Err(r) => return r,
    };
    let data: Vec<Value> = p
        .sup
        .all()
        .iter()
        .filter(|s| s.accepts(&kh))
        .map(|s| {
            let snap = s.snapshot();
            json!({
                "id": s.served_model_name,
                "object": "model",
                "owned_by": "keleustes",
                "max_model_len": snap.max_model_len,
                "state": snap.state.as_str(),
            })
        })
        .collect();
    axum::Json(json!({"object": "list", "data": data})).into_response()
}

#[derive(Deserialize)]
struct CountQ {
    count: Option<usize>,
}

async fn nonces(State(p): State<Proxy>, h: HeaderMap, Query(q): Query<CountQ>) -> Response {
    match p.principal(&h) {
        Ok(kh) => axum::Json(p.nonces.issue(&kh, q.count)).into_response(),
        Err(r) => r,
    }
}

/// Holds a slot and the in-flight count until the response body ends.
struct Slot {
    _permit: tokio::sync::OwnedSemaphorePermit,
    server: Arc<Server>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.server.stats.touch();
        self.server.stats.in_flight.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The answer while a model is being unloaded.
fn unloading() -> Response {
    oai_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "server_error",
        "the model is being unloaded",
    )
}

async fn forward(
    State(p): State<Proxy>,
    method: Method,
    uri: axum::http::Uri,
    h: HeaderMap,
    body: Bytes,
) -> Response {
    handle(&p, method, uri.path(), &h, body).await
}

/// The answer while the broker waits to relaunch.
fn relaunching() -> Response {
    let mut r = oai_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "server_error",
        "the broker is relaunching; try again shortly",
    );
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("30"));
    r
}

/// The whole pipeline, shared with the relay so both paths are identical.
pub async fn handle(
    p: &Proxy,
    _method: Method,
    path: &str,
    h: &HeaderMap,
    body: Bytes,
) -> Response {
    let started = Instant::now();
    let Some(key) = bearer(h) else {
        p.refused("missing_key");
        return oai_error(
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "missing bearer key",
        );
    };
    let kh = key_hash(key);
    let mut v: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return oai_error(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "body is not JSON",
            );
        }
    };
    let model = v["model"].as_str().unwrap_or("").to_string();
    let Some(server) = p.sup.route(&model) else {
        let known = p.sup.all().iter().any(|s| s.served_model_name == model);
        return if known {
            oai_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "server_error",
                "the model's server is not ready",
            )
        } else {
            oai_error(
                StatusCode::NOT_FOUND,
                "invalid_request_error",
                "no such model on this broker",
            )
        };
    };
    if !server.accepts(&kh) {
        p.refused("key_not_for_model");
        return oai_error(
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "key not accepted for this model",
        );
    }

    if p.sup.draining.load(Ordering::SeqCst) {
        return relaunching();
    }
    if server.closing.load(Ordering::SeqCst) {
        return unloading();
    }

    let mode_hdr = h.get(NONCE_MODE).and_then(|v| v.to_str().ok());
    let report = if mode_hdr.is_some() {
        let mode = Mode::from_header(mode_hdr);
        let issuer = p.nonces.clone();
        let kh2 = kh.clone();
        let counts = delimiters::inspect_body(&mut v, mode, &move |n| issuer.valid(&kh2, n));
        if counts.tampered > 0 {
            p.tampered(counts.tampered);
        }
        Some(counts.header(mode))
    } else {
        None
    };

    let stream = v["stream"].as_bool().unwrap_or(false);
    if stream && path.ends_with("/completions") {
        // Usage in the last chunk, so the broker can count tokens.
        if !v["stream_options"].is_object() {
            v["stream_options"] = json!({});
        }
        v["stream_options"]["include_usage"] = json!(true);
    }
    let out = match serde_json::to_vec(&v) {
        Ok(b) => b,
        Err(_) => {
            return oai_error(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "body could not be re-encoded",
            );
        }
    };

    server.stats.touch();
    server.stats.queued.fetch_add(1, Ordering::Relaxed);
    let permit = tokio::time::timeout(QUEUE_WAIT, server.permits.clone().acquire_owned()).await;
    server.stats.queued.fetch_sub(1, Ordering::Relaxed);
    let permit = match permit {
        Ok(Ok(p)) => p,
        _ => {
            return oai_error(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_error",
                "the model is busy",
            );
        }
    };
    server.stats.in_flight.fetch_add(1, Ordering::SeqCst);
    let slot = Slot {
        _permit: permit,
        server: server.clone(),
    };
    // After counting itself: a relaunch either sees this request or has
    // already closed the door on it.
    if p.sup.draining.load(Ordering::SeqCst) {
        return relaunching();
    }
    if server.closing.load(Ordering::SeqCst) {
        return unloading();
    }

    let mut rb = p
        .client
        .post(format!("{}{}", server.upstream(), path))
        .body(out);
    for name in PASS_HEADERS {
        if let Some(val) = h.get(name) {
            rb = rb.header(name, val);
        }
    }
    // The server's own key (LiteLLM's master key), never the client's.
    let key = server.upstream_key();
    if !key.is_empty() {
        rb = rb.bearer_auth(key);
    }
    let up = match rb.send().await {
        Ok(r) => r,
        Err(e) => {
            server.stats.record(None, 0, false);
            p.logs.push(
                &format!("server:{}", server.provider_id),
                "error",
                &format!("upstream: {}", e.without_url()),
            );
            return oai_error(
                StatusCode::BAD_GATEWAY,
                "server_error",
                "the model server did not answer",
            );
        }
    };
    let status = StatusCode::from_u16(up.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut resp_headers = HeaderMap::new();
    for name in [header::CONTENT_TYPE, header::CACHE_CONTROL] {
        if let Some(val) = up
            .headers()
            .get(name.as_str())
            .and_then(|v| HeaderValue::from_bytes(v.as_bytes()).ok())
        {
            resp_headers.insert(name, val);
        }
    }
    if let Some(r) = report.and_then(|r| HeaderValue::from_str(&r).ok()) {
        resp_headers.insert(HeaderName::from_static(NONCE_REPORT), r);
    }

    let meta = Meter {
        proxy: p.clone(),
        server: server.clone(),
        key_hash: kh,
        model,
        path: path.to_string(),
        session: h
            .get("x-belai-session-id")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .chars()
            .take(64)
            .collect(),
        status: status.as_u16(),
        started,
        ttft: None,
        tail: Vec::new(),
        bytes_out: 0,
        streamed: stream,
        done: false,
        _slot: slot,
    };
    let body = up.bytes_stream();
    let metered = futures::stream::unfold((body, meta), |(mut body, mut meta)| async move {
        match body.next().await {
            Some(Ok(chunk)) => {
                meta.observe(&chunk);
                Some((Ok::<Bytes, std::io::Error>(chunk), (body, meta)))
            }
            Some(Err(e)) => {
                meta.status = 599;
                meta.finish();
                Some((
                    Err(std::io::Error::other(e.without_url().to_string())),
                    (body, meta),
                ))
            }
            None => {
                meta.finish();
                None
            }
        }
    });
    let mut resp = Response::new(Body::from_stream(metered));
    *resp.status_mut() = status;
    *resp.headers_mut() = resp_headers;
    resp
}

/// Watches a response body go by: first-chunk time, bytes, and the usage
/// object in the final chunk (or the whole body when not streamed).
struct Meter {
    proxy: Proxy,
    server: Arc<Server>,
    key_hash: String,
    model: String,
    path: String,
    session: String,
    status: u16,
    started: Instant,
    ttft: Option<u32>,
    /// The last 64 KiB of the body: where the usage object is.
    tail: Vec<u8>,
    bytes_out: u64,
    streamed: bool,
    done: bool,
    _slot: Slot,
}

const TAIL: usize = 64 * 1024;

impl Meter {
    fn observe(&mut self, chunk: &[u8]) {
        if self.ttft.is_none() && !chunk.is_empty() {
            self.ttft = Some(self.started.elapsed().as_millis().min(u32::MAX as u128) as u32);
        }
        self.bytes_out += chunk.len() as u64;
        self.tail.extend_from_slice(chunk);
        if self.tail.len() > TAIL * 2 {
            let cut = self.tail.len() - TAIL;
            self.tail.drain(..cut);
        }
    }

    fn finish(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        let (prompt, completion) = usage_from_tail(&self.tail, self.streamed);
        let ok = (200..300).contains(&self.status);
        let ttft = if self.streamed { self.ttft } else { None };
        self.server.stats.record(ttft, completion, ok);
        let u = Usage {
            req_id: uuid::Uuid::new_v4().to_string(),
            provider_id: self.server.provider_id.clone(),
            model: self.model.clone(),
            key_sha256: self.key_hash.clone(),
            session_id: self.session.clone(),
            path: self.path.clone(),
            status: self.status,
            prompt_tokens: prompt,
            completion_tokens: completion,
            ttft_ms: ttft.unwrap_or(0),
            total_ms: self.started.elapsed().as_millis().min(u32::MAX as u128) as u32,
            bytes_out: self.bytes_out,
            at_ms: crate::nonce::now_ms(),
        };
        if self.proxy.usage.try_send(u).is_err() {
            self.proxy
                .logs
                .push("usage", "warn", "usage queue full; one request not counted");
        }
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        // A client that hung up mid-stream still counts.
        if !self.done {
            self.status = if self.status == 200 { 499 } else { self.status };
            self.finish();
        }
    }
}

/// `(prompt_tokens, completion_tokens)` from a body's tail: the last
/// `data:` line carrying `usage` in a stream, or the JSON body's `usage`.
pub fn usage_from_tail(tail: &[u8], streamed: bool) -> (u64, u64) {
    let text = String::from_utf8_lossy(tail);
    let read = |v: &Value| {
        let u = &v["usage"];
        let p = u["prompt_tokens"]
            .as_u64()
            .or(u["input_tokens"].as_u64())
            .unwrap_or(0);
        let c = u["completion_tokens"]
            .as_u64()
            .or(u["output_tokens"].as_u64())
            .unwrap_or(0);
        (p, c)
    };
    if streamed {
        for line in text.lines().rev() {
            let Some(d) = line.trim().strip_prefix("data:") else {
                continue;
            };
            let d = d.trim();
            if d == "[DONE]" || !d.contains("\"usage\"") {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(d) {
                if v["usage"].is_object() {
                    return read(&v);
                }
                if v["response"]["usage"].is_object() {
                    return read(&v["response"]);
                }
            }
        }
        (0, 0)
    } else {
        serde_json::from_str::<Value>(&text)
            .map(|v| read(&v))
            .unwrap_or((0, 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_is_read_from_streams_and_bodies() {
        let sse = b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n";
        assert_eq!(usage_from_tail(sse, true), (12, 3));
        let body = br#"{"choices":[],"usage":{"prompt_tokens":5,"completion_tokens":7}}"#;
        assert_eq!(usage_from_tail(body, false), (5, 7));
        assert_eq!(usage_from_tail(b"junk", true), (0, 0));
    }

    #[test]
    fn bearer_and_hash() {
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, "Bearer sk-local-1".parse().unwrap());
        assert_eq!(bearer(&h), Some("sk-local-1"));
        assert_eq!(
            key_hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
