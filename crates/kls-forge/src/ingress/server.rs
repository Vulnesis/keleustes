//! The webhook listener. It faces the internet, so:
//!
//! - The signature is checked before anything is looked up. The secret comes
//!   from the path, so a caller without it gets the same 401 for a managed
//!   repository and one that does not exist.
//! - A forge's body is hashed as it arrives and never held. A chat reply
//!   (`/hooks/chat/`) is held, up to 256 KB, and read once proven.
//! - Connections are limited in number and in time, and take one request.
//! - Refused callers are counted and audited at most once a minute, so
//!   strangers cannot fill the ledger.

use super::secret::{self, Master, Verifier};
use super::{CALLER, Config, Tls, address};
use crate::chat::hooks;
use crate::forge::{Dialect, guard};
use crate::service::Service;
use anyhow::{Context, Result, bail};
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use kls_core::github::kinds;
use kls_store::now_ms;
use serde_json::json;
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

/// A chat message with its envelope.
const MAX_CHAT: usize = 256 * 1024;
/// GitHub's payload limit.
pub const MAX_BODY: usize = 25 * 1024 * 1024;
const MAX_CONNECTIONS: usize = 64;
/// A whole connection: handshake, request and answer.
const CONNECTION_TIME: Duration = Duration::from_secs(30);
const REFUSALS_EVERY_MS: i64 = 60_000;
/// Deliveries remembered to drop repeats.
const REMEMBERED: usize = 4096;
/// How often changed settings are looked for, beside the settings event.
const RECHECK: Duration = Duration::from_secs(30);

/// The last deliveries taken, oldest first.
#[derive(Default)]
struct Seen {
    order: VecDeque<String>,
    set: HashSet<String>,
}

impl Seen {
    /// False when `id` was there already.
    fn add(&mut self, id: String) -> bool {
        if !self.set.insert(id.clone()) {
            return false;
        }
        self.order.push_back(id);
        if self.order.len() > REMEMBERED
            && let Some(old) = self.order.pop_front()
        {
            self.set.remove(&old);
        }
        true
    }
}

#[derive(Default)]
struct Refusals {
    count: u64,
    told_at: i64,
}

/// What answers deliveries under one [`Config`].
pub struct Receiver {
    svc: Arc<Service>,
    cfg: Config,
    master: Master,
    seen: Mutex<Seen>,
    refusals: Mutex<Refusals>,
    google: hooks::Keys,
}

type Answer = (StatusCode, &'static str);
const UNSIGNED: Answer = (StatusCode::UNAUTHORIZED, "signature not accepted\n");

/// A header as it may be stored and shown: it is not covered by the
/// signature, so only short plain words pass.
fn word(h: &HeaderMap, names: &[&str]) -> String {
    names
        .iter()
        .find_map(|n| h.get(*n))
        .and_then(|v| v.to_str().ok())
        .filter(|v| {
            v.len() <= 64
                && v.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ' '))
        })
        .unwrap_or("")
        .to_string()
}

/// The body signature, from GitHub's header (Gitea and Forgejo send it too)
/// or Gitea's own.
fn signature(h: &HeaderMap) -> Option<Vec<u8>> {
    let get = |n: &str| h.get(n).and_then(|v| v.to_str().ok());
    let s = match get("x-hub-signature-256") {
        Some(s) => s.strip_prefix("sha256=")?,
        None => get("x-gitea-signature")?,
    };
    hex::decode(s).ok().filter(|b| b.len() == 32)
}

impl Receiver {
    pub fn new(svc: Arc<Service>, cfg: Config, master: Master) -> Arc<Self> {
        Arc::new(Self {
            svc,
            cfg,
            master,
            seen: Mutex::default(),
            refusals: Mutex::default(),
            google: Default::default(),
        })
    }

    pub fn router(self: Arc<Self>) -> Router {
        Router::new()
            .route("/hooks/chat/{app}", axum::routing::post(chat))
            .route("/hooks/{*path}", axum::routing::post(deliver))
            .with_state(self)
    }

    /// Whether the request proves it knows the path's secret, and what
    /// identifies the delivery.
    async fn proven(&self, path: &str, h: &HeaderMap, body: Body) -> Result<String, Answer> {
        let secret = secret::derive(&self.master, path, self.cfg.generation);
        if path.starts_with("/hooks/gitlab/") {
            // GitLab sends the secret itself, so it must not cross the
            // network in the clear.
            let sent = h.get("x-gitlab-token").ok_or(UNSIGNED)?;
            if !self.cfg.encrypted() || !secret::token_matches(&secret, sent.as_bytes()) {
                return Err(UNSIGNED);
            }
            let id = word(h, &["idempotency-key", "x-gitlab-event-uuid"]);
            return Ok(if id.is_empty() {
                uuid::Uuid::now_v7().to_string()
            } else {
                format!("{path} {id}")
            });
        }
        let sig = signature(h).ok_or(UNSIGNED)?;
        let mut v = Verifier::new(&secret);
        let mut size = 0;
        let mut chunks = body.into_data_stream();
        while let Some(c) = chunks.next().await {
            let c = c.map_err(|_| (StatusCode::BAD_REQUEST, "the body did not arrive\n"))?;
            size += c.len();
            if size > MAX_BODY {
                return Err((StatusCode::PAYLOAD_TOO_LARGE, "too large\n"));
            }
            v.update(&c);
        }
        // The delivery id header is not signed; the signature is the one
        // thing a repeat cannot change.
        if v.matches(&sig) {
            Ok(hex::encode(sig))
        } else {
            Err(UNSIGNED)
        }
    }

    async fn refused(&self) {
        let n = {
            let mut r = self.refusals.lock().unwrap();
            r.count += 1;
            let now = now_ms();
            if now - r.told_at < REFUSALS_EVERY_MS {
                return;
            }
            r.told_at = now;
            std::mem::take(&mut r.count)
        };
        guard::audit(
            self.svc.core(),
            CALLER,
            "webhook.deliver",
            "unproven",
            "",
            "refused",
            json!({ "reason": "signature", "count": n }),
        )
        .await;
    }

    async fn take(&self, path: &str, h: &HeaderMap, body: Body) -> Result<Answer> {
        let id = match self.proven(path, h, body).await {
            Ok(id) => id,
            Err(a) => {
                self.refused().await;
                return Ok(a);
            }
        };
        let core = self.svc.core();
        let Some((conn, key)) = address::repo_at(core, path).await? else {
            return Ok((StatusCode::NOT_FOUND, "not a managed repository\n"));
        };
        if guard::check_kill(core, CALLER, "webhook.deliver", &key, &conn.id)
            .await
            .is_err()
        {
            return Ok((StatusCode::SERVICE_UNAVAILABLE, "the factory is stopped\n"));
        }
        if !self.seen.lock().unwrap().add(id) {
            return Ok((StatusCode::OK, "already taken\n"));
        }
        let event = word(h, &["x-github-event", "x-gitea-event", "x-gitlab-event"]);
        let ping = event == "ping" && conn.dialect() == Dialect::GitHub;
        let outcome = if ping { "ping" } else { "woken" };
        // First, so a failed write below cannot lose a delivery that now
        // counts as taken.
        if !ping {
            self.svc.wake_repo(&key);
        }
        let data = json!({
            "event": event, "outcome": outcome,
            "delivery": word(h, &["x-github-delivery", "x-gitea-delivery", "x-gitlab-event-uuid"]),
        });
        guard::audit(
            core,
            CALLER,
            "webhook.deliver",
            &key,
            &conn.id,
            outcome,
            data.clone(),
        )
        .await;
        core.emit(kinds::WEBHOOK, &key, &data).await?;
        Ok((StatusCode::ACCEPTED, "taken\n"))
    }
}

async fn deliver(State(r): State<Arc<Receiver>>, req: Request) -> Answer {
    let (parts, body) = req.into_parts();
    match r.take(parts.uri.path(), &parts.headers, body).await {
        Ok(a) => a,
        Err(e) => {
            tracing::warn!("webhook: {e:#}");
            (StatusCode::INTERNAL_SERVER_ERROR, "try again\n")
        }
    }
}

async fn chat(State(r): State<Arc<Receiver>>, Path(app): Path<String>, req: Request) -> Response {
    // Both services only call https addresses.
    let Some(public) = r.cfg.public.as_ref().filter(|p| p.https()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (parts, body) = req.into_parts();
    let Ok(body) = axum::body::to_bytes(body, MAX_CHAT).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let auth = parts.headers.get("authorization");
    let auth = auth.and_then(|v| v.to_str().ok()).unwrap_or("");
    match hooks::deliver(&r.svc, public, &r.google, &app, auth, &body).await {
        Ok(hooks::Outcome::Answer(v)) => axum::Json(v).into_response(),
        Ok(hooks::Outcome::Unknown) => StatusCode::NOT_FOUND.into_response(),
        Ok(hooks::Outcome::Stopped) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        Ok(hooks::Outcome::Unproven) => {
            r.refused().await;
            UNSIGNED.into_response()
        }
        Err(e) => {
            tracing::warn!("chat reply: {e:#}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// The TLS side of `cfg`, or `None` for plain HTTP.
fn acceptor(cfg: &Config) -> Result<Option<TlsAcceptor>> {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    if cfg.tls == Tls::Http {
        return Ok(None);
    }
    let (chain, key) = if cfg.cert_file.is_empty() && cfg.key_file.is_empty() {
        if cfg.tls == Tls::Cert {
            bail!("a trusted certificate needs ingress.cert_file and ingress.key_file");
        }
        // The forge does not check it: a fresh one each start will do.
        let c = rcgen::generate_simple_self_signed(vec!["keleustes.invalid".to_string()])?;
        (
            vec![c.cert.der().clone()],
            PrivateKeyDer::from(PrivatePkcs8KeyDer::from(c.signing_key.serialize_der())),
        )
    } else {
        let chain = CertificateDer::pem_file_iter(&cfg.cert_file)
            .and_then(|it| it.collect::<Result<Vec<_>, _>>())
            .with_context(|| format!("certificate {}", cfg.cert_file))?;
        let key = PrivateKeyDer::from_pem_file(&cfg.key_file)
            .with_context(|| format!("private key {}", cfg.key_file))?;
        (chain, key)
    };
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(chain, key)?;
    Ok(Some(TlsAcceptor::from(Arc::new(tls))))
}

async fn answer<S>(io: S, app: Router)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let _ = hyper::server::conn::http1::Builder::new()
        .keep_alive(false)
        .serve_connection(TokioIo::new(io), TowerToHyperService::new(app))
        .await;
}

async fn connection(s: TcpStream, tls: Option<TlsAcceptor>, app: Router) {
    match tls {
        None => answer(s, app).await,
        Some(t) => {
            if let Ok(s) = t.accept(s).await {
                answer(s, app).await
            }
        }
    }
}

/// Accepts until dropped.
pub async fn serve(l: TcpListener, tls: Option<TlsAcceptor>, app: Router) {
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
    loop {
        let Ok(slot) = slots.clone().acquire_owned().await else {
            return;
        };
        match l.accept().await {
            Ok((s, _)) => {
                let (tls, app) = (tls.clone(), app.clone());
                tokio::spawn(async move {
                    let _slot = slot;
                    let _ = tokio::time::timeout(CONNECTION_TIME, connection(s, tls, app)).await;
                });
            }
            // Out of file descriptors, or a peer that left: not a busy loop.
            Err(e) => {
                tracing::debug!("webhook accept: {e}");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

async fn open(svc: &Arc<Service>, cfg: &Config) -> Result<tokio::task::JoinHandle<()>> {
    let tls = acceptor(cfg)?;
    let master = secret::master(svc.core()).await?;
    let l = TcpListener::bind(&cfg.listen)
        .await
        .with_context(|| format!("listen on {}", cfg.listen))?;
    let app = Receiver::new(svc.clone(), cfg.clone(), master).router();
    Ok(tokio::spawn(serve(l, tls, app)))
}

async fn tell(svc: &Service, state: &str, listen: &str, error: &str) {
    let data = json!({ "state": state, "listen": listen, "error": error });
    guard::audit(
        svc.core(),
        CALLER,
        "webhook.listen",
        listen,
        "",
        state,
        data.clone(),
    )
    .await;
    let _ = svc.core().emit(kinds::INGRESS, listen, &data).await;
}

/// Keeps the listener as Settings say, for the life of the process.
pub fn start(svc: &Arc<Service>) {
    let svc = svc.clone();
    tokio::spawn(async move {
        let mut events = svc.core().subscribe();
        let mut running: Option<(Config, tokio::task::JoinHandle<()>)> = None;
        let mut failed = String::new();
        loop {
            let want = Config::wanted(svc.core()).await;
            let same = matches!((&want, &running), (Ok(Some(w)), Some((c, _))) if w == c);
            if !same {
                if let Some((c, task)) = running.take() {
                    task.abort();
                    // The socket closes when the task is gone.
                    let _ = task.await;
                    tell(&svc, "stopped", &c.listen, "").await;
                }
                let opened = match want {
                    Ok(None) => {
                        failed.clear();
                        None
                    }
                    Ok(Some(c)) => Some((open(&svc, &c).await, c.listen.clone(), Some(c))),
                    Err(e) => Some((Err(e), String::new(), None)),
                };
                match opened {
                    Some((Ok(task), listen, Some(c))) => {
                        failed.clear();
                        tell(&svc, "listening", &listen, "").await;
                        running = Some((c, task));
                    }
                    Some((Err(e), listen, _)) => {
                        // Tried again every recheck; told once per reason.
                        let why = format!("{e:#}");
                        if why != failed {
                            tracing::warn!("webhook listener: {why}");
                            tell(&svc, "failed", &listen, &why).await;
                            failed = why;
                        }
                    }
                    _ => {}
                }
            }
            let recheck = tokio::time::sleep(RECHECK);
            tokio::pin!(recheck);
            loop {
                tokio::select! {
                    _ = &mut recheck => break,
                    e = events.recv() => match e {
                        Ok(e) if e.kind == kls_core::audit::kinds::SETTINGS_SAVED => break,
                        Ok(_) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => break,
                        Err(_) => return,
                    },
                }
            }
        }
    });
}
