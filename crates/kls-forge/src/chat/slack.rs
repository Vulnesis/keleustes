//! Slack: the Web API to post, Socket Mode to hear replies. Both are
//! connections this machine opens, so no public address is needed.

use super::{Config, Reply, SLACK, on_event, state, take};
use crate::service::Service;
use anyhow::{Context, Result, anyhow, bail};
use futures::{SinkExt, StreamExt};
use kls_core::vault::connectors;
use kls_core::{Core, control};
use kls_vault::SecretString;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio_tungstenite::tungstenite::Message;

/// First wait before connecting again; doubled while it keeps failing.
pub const RETRY: Duration = Duration::from_secs(5);
pub const MAX_RETRY: Duration = Duration::from_secs(300);
/// A connection that lasted this long was a good one.
pub const STEADY: Duration = Duration::from_secs(60);
/// How often Settings are read while connected.
const RECHECK: Duration = Duration::from_secs(30);
/// Slack pings more often than this; a quieter connection is dead.
const SILENCE: Duration = Duration::from_secs(120);

pub struct Slack {
    base: String,
    bot: SecretString,
    app: SecretString,
    http: reqwest::Client,
}

/// Slack's three reserved characters. Escaped, text holds no mention or link.
pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// The Slack connector in the vault that has an app token.
pub async fn open(core: &Core) -> Result<Slack> {
    let provider = connectors::provider_of(SLACK);
    for m in core.store().vault_secrets().await? {
        if m.provider != provider {
            continue;
        }
        let v = connectors::open(core, &m.id, "chat", SLACK).await?;
        if let (Some(bot), Some(app)) = (
            connectors::field(&v, "botToken"),
            connectors::field(&v, "appToken"),
        ) {
            return Slack::new("https://slack.com/api", bot, app);
        }
    }
    bail!("no Slack connector with an app token in the vault (docs/chat.md)")
}

impl Slack {
    pub fn new(base: &str, bot: SecretString, app: SecretString) -> Result<Self> {
        Ok(Self {
            base: base.into(),
            bot,
            app,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none())
                .user_agent(concat!("keleustes/", env!("CARGO_PKG_VERSION")))
                .build()?,
        })
    }

    async fn call(&self, method: &str, token: &SecretString, body: &Value) -> Result<Value> {
        let r = self
            .http
            .post(format!("{}/{method}", self.base))
            .bearer_auth(token.expose())
            .header("content-type", "application/json; charset=utf-8")
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| anyhow!("{method}: {}", e.without_url()))?;
        let status = r.status();
        if !status.is_success() {
            bail!("{method}: Slack answered {}", status.as_u16());
        }
        let v: Value = serde_json::from_str(&r.text().await?)
            .with_context(|| format!("{method}: not a Slack answer"))?;
        if v["ok"] != true {
            bail!("{method}: {}", v["error"].as_str().unwrap_or("refused"));
        }
        Ok(v)
    }

    /// Posts mrkdwn `text` (already escaped). Returns the message's id.
    pub async fn post(&self, channel: &str, thread: Option<&str>, text: &str) -> Result<String> {
        let mut b = json!({ "channel": channel, "text": text, "unfurl_links": false });
        if let Some(t) = thread {
            b["thread_ts"] = json!(t);
        }
        let v = self.call("chat.postMessage", &self.bot, &b).await?;
        let ts = v["ts"]
            .as_str()
            .context("chat.postMessage: no message id")?;
        Ok(ts.into())
    }
}

/// The reply in a Socket Mode envelope: a person's plain message in a thread.
pub fn reply(envelope: &Value) -> Option<Reply> {
    let e = &envelope["payload"]["event"];
    let s = |k: &str| e[k].as_str().unwrap_or("").to_string();
    // Edits, joins and files have a subtype; bots have a bot id.
    if envelope["type"] != "events_api"
        || e["type"] != "message"
        || !e["subtype"].is_null()
        || !e["bot_id"].is_null()
    {
        return None;
    }
    let r = Reply {
        channel: s("channel"),
        thread: s("thread_ts"),
        message: s("ts"),
        user: s("user"),
        text: unescape(&s("text")),
    };
    (!r.thread.is_empty() && r.thread != r.message && !r.user.is_empty()).then_some(r)
}

fn tls() -> Result<tokio_tungstenite::Connector> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(tokio_tungstenite::Connector::Rustls(Arc::new(cfg)))
}

async fn heard(svc: &Service, cfg: &Config, api: &Slack, r: Reply) {
    match take(svc, cfg, &r).await {
        Ok(Some(say)) => {
            if let Err(e) = api.post(&r.channel, Some(&r.thread), &say).await {
                tracing::warn!("chat: {e:#}");
            }
        }
        Ok(None) => {}
        // The kill switch audits its own refusals.
        Err(e) if control::is_blocked(&e) => {}
        Err(e) => tracing::warn!("chat reply: {e:#}"),
    }
}

/// One connection: posts questions and takes replies until Slack closes it
/// or Settings change (`Ok`), or it fails.
pub async fn run(svc: &Service, cfg: &Config, api: &Slack, last: &mut String) -> Result<()> {
    let core = svc.core();
    let mut bus = core.subscribe();
    let v = api
        .call("apps.connections.open", &api.app, &json!({}))
        .await?;
    let url = v["url"].as_str().context("no Socket Mode address")?;
    // The address carries a ticket: it never reaches an error text.
    let dial = tokio_tungstenite::connect_async_tls_with_config(url, None, false, Some(tls()?));
    let (mut ws, _) = tokio::time::timeout(Duration::from_secs(20), dial)
        .await
        .map_err(|_| anyhow!("Slack did not answer in 20 s"))?
        .map_err(|_| anyhow!("the Socket Mode connection was refused"))?;
    let mut recheck = tokio::time::interval(RECHECK);
    let mut heard_at = tokio::time::Instant::now();
    loop {
        tokio::select! {
            m = ws.next() => {
                heard_at = tokio::time::Instant::now();
                let text = match m {
                    None | Some(Ok(Message::Close(_))) => return Ok(()),
                    Some(Err(_)) => bail!("the Socket Mode connection dropped"),
                    Some(Ok(Message::Text(t))) => t,
                    // Pings are answered by the library on the next write.
                    Some(Ok(_)) => { ws.flush().await.ok(); continue }
                };
                let Ok(v) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                // Slack sends an envelope again unless acknowledged in 3 s.
                if let Some(id) = v["envelope_id"].as_str() {
                    let ack = json!({ "envelope_id": id }).to_string();
                    ws.send(Message::Text(ack.into())).await
                        .map_err(|_| anyhow!("the Socket Mode connection dropped"))?;
                }
                match v["type"].as_str() {
                    Some("hello") => state(core, last, "connected").await,
                    Some("disconnect") => return Ok(()),
                    _ => if let Some(r) = reply(&v) { heard(svc, cfg, api, r).await },
                }
            }
            ev = bus.recv() => match ev {
                Ok(ev) => if let Err(e) = on_event(core, cfg, api, &ev).await
                    && !control::is_blocked(&e)
                {
                    tracing::warn!("chat: {e:#}");
                },
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return Ok(()),
            },
            _ = recheck.tick() => {
                if Config::wanted(core).await?.as_ref() != Some(cfg) {
                    return Ok(());
                }
                if heard_at.elapsed() > SILENCE {
                    bail!("Slack went quiet");
                }
            }
        }
    }
}
