//! Discord: the REST API to post, the Gateway to hear replies. Both are
//! connections this machine opens.

use super::{App, Config, Posted, Poster, Reply, heard, http, plain_url, secrets, state};
use crate::service::Service;
use anyhow::{Context, Result, anyhow, bail};
use futures::{SinkExt, StreamExt};
use kls_core::Core;
use kls_vault::SecretString;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

/// How often Settings are read while connected.
const RECHECK: Duration = Duration::from_secs(30);
/// GUILD_MESSAGES and MESSAGE_CONTENT.
const INTENTS: u64 = 1 << 9 | 1 << 15;
/// Longest message Discord takes, in characters.
const MAX: usize = 2000;
const SUPPRESS_EMBEDS: u64 = 1 << 2;

pub struct Discord {
    base: String,
    token: SecretString,
    http: reqwest::Client,
}

/// Where to pick a dropped connection up, so no reply is missed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    pub url: String,
    pub seq: Option<i64>,
}

/// Discord's Markdown and mentions, made literal; a plain link stays one.
pub fn escape(s: &str) -> String {
    let mut whole = String::new();
    for word in s.split_inclusive(char::is_whitespace) {
        let link = plain_url(word.trim_end());
        for c in word.chars() {
            if !link && "\\*_~`|<>[]()#-@".contains(c) {
                whole.push('\\');
            }
            whole.push(c);
        }
    }
    if whole.chars().count() <= MAX {
        return whole;
    }
    let cut: String = whole.chars().take(MAX - 1).collect();
    format!("{}…", cut.trim_end_matches('\\'))
}

pub async fn open(core: &Core) -> Result<Discord> {
    let s = secrets(core, App::Discord, None, &["botToken"]).await?;
    Discord::new("https://discord.com/api/v10", s[0].clone())
}

impl Discord {
    pub fn new(base: &str, token: SecretString) -> Result<Self> {
        Ok(Self {
            base: base.into(),
            token,
            http: http()?,
        })
    }

    async fn call(&self, path: &str, body: Option<&Value>) -> Result<Value> {
        let url = format!("{}{path}", self.base);
        let r = match body {
            Some(b) => self
                .http
                .post(url)
                .header("content-type", "application/json")
                .body(b.to_string()),
            None => self.http.get(url),
        };
        let r = r
            .header("authorization", format!("Bot {}", self.token.expose()))
            .send()
            .await
            .map_err(|e| anyhow!("Discord: {}", e.without_url()))?;
        let status = r.status();
        let v: Value = serde_json::from_str(&r.text().await?).unwrap_or_default();
        if !status.is_success() {
            let why = v["message"].as_str().unwrap_or("refused");
            bail!("Discord answered {}: {why}", status.as_u16());
        }
        Ok(v)
    }
}

#[async_trait::async_trait]
impl Poster for Discord {
    fn app(&self) -> App {
        App::Discord
    }

    /// A thread is a channel of its own, with the id of the message it was
    /// started from.
    async fn post(&self, channel: &str, thread: Option<&str>, text: &str) -> Result<Posted> {
        let body = json!({ "content": escape(text), "flags": SUPPRESS_EMBEDS,
                           "allowed_mentions": { "parse": [] } });
        let to = thread.unwrap_or(channel);
        if !to.chars().all(|c| c.is_ascii_digit()) {
            bail!("{to:?} is not a Discord channel id");
        }
        let v = self
            .call(&format!("/channels/{to}/messages"), Some(&body))
            .await?;
        if let Some(t) = thread {
            return Ok(t.into());
        }
        let id = v["id"].as_str().context("Discord: no message id")?;
        let name: String = text
            .lines()
            .next()
            .unwrap_or("Keleustes")
            .chars()
            .take(100)
            .collect();
        self.call(
            &format!("/channels/{channel}/messages/{id}/threads"),
            Some(&json!({ "name": name, "auto_archive_duration": 10080 })),
        )
        .await
        .context("start a thread")?;
        Ok(id.into())
    }
}

/// The reply in a MESSAGE_CREATE: a person's ordinary message.
pub fn reply(d: &Value) -> Option<Reply> {
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let person = d["webhook_id"].is_null() && d["author"]["bot"] != true;
    // 0 is a message, 19 a reply to one.
    if !person || !matches!(d["type"].as_i64(), Some(0 | 19)) {
        return None;
    }
    let r = Reply {
        channel: None,
        thread: s(&d["channel_id"]),
        message: s(&d["id"]),
        user: s(&d["author"]["id"]),
        text: s(&d["content"]),
    };
    (!r.thread.is_empty() && !r.user.is_empty()).then_some(r)
}

/// Why Discord will not have us back, for the closes that stay closed.
fn final_close(code: u16) -> Option<&'static str> {
    Some(match code {
        4004 => "Discord refused the bot token",
        4014 => "turn on the Message Content intent for the bot in Discord's developer portal",
        4010..=4013 => "Discord refused the connection's settings",
        _ => return None,
    })
}

/// One connection: takes replies until Discord ends it or Settings change
/// (`Ok`), or it fails. `at` lets the next one resume.
pub async fn run(
    svc: &Service,
    cfg: &Config,
    api: &Discord,
    at: &mut Session,
    last: &mut String,
) -> Result<()> {
    let core = svc.core();
    let resume = !at.id.is_empty();
    let url = if resume {
        at.url.clone()
    } else {
        let v = api.call("/gateway/bot", None).await?;
        v["url"].as_str().context("no gateway address")?.to_string()
    };
    let url = format!("{}/?v=10&encoding=json", url.trim_end_matches('/'));
    let dropped = || anyhow!("the Discord connection dropped");
    let dial = tokio_tungstenite::connect_async_tls_with_config(
        url,
        None,
        false,
        Some(super::slack::tls()?),
    );
    let (mut ws, _) = match tokio::time::timeout(Duration::from_secs(20), dial).await {
        Ok(Ok(ws)) => ws,
        _ => {
            // The address to resume at may be gone: start over.
            *at = Session::default();
            bail!("Discord's gateway did not answer");
        }
    };
    let mut recheck = tokio::time::interval(RECHECK);
    let mut every = Duration::from_secs(3600);
    let mut beat = Instant::now() + every;
    let mut acked = true;
    loop {
        tokio::select! {
            m = ws.next() => {
                let text = match m {
                    None | Some(Err(_)) => return Err(dropped()),
                    Some(Ok(Message::Close(f))) => {
                        let code = f.map_or(0, |f| u16::from(f.code));
                        if let Some(why) = final_close(code) {
                            *at = Session::default();
                            bail!("{why}");
                        }
                        if matches!(code, 1000 | 1001 | 4007 | 4009) {
                            *at = Session::default();
                        }
                        return Ok(());
                    }
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(_)) => { ws.flush().await.ok(); continue }
                };
                let Ok(v) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                if let Some(s) = v["s"].as_i64() {
                    at.seq = Some(s);
                }
                let d = &v["d"];
                match (v["op"].as_i64(), v["t"].as_str()) {
                    (Some(10), _) => {
                        every = Duration::from_millis(
                            d["heartbeat_interval"].as_u64().unwrap_or(45_000).clamp(100, 600_000),
                        );
                        beat = Instant::now() + every.mul_f64(rand::random::<f64>());
                        let hello = if resume {
                            json!({ "op": 6, "d": { "token": api.token.expose(),
                                    "session_id": at.id, "seq": at.seq } })
                        } else {
                            json!({ "op": 2, "d": { "token": api.token.expose(),
                                    "intents": INTENTS, "properties": {
                                        "os": std::env::consts::OS, "browser": "keleustes",
                                        "device": "keleustes" } } })
                        };
                        ws.send(Message::Text(hello.to_string().into())).await
                            .map_err(|_| dropped())?;
                    }
                    (Some(1), _) => {
                        // It is there, whatever became of the last answer.
                        acked = true;
                        beat = Instant::now();
                    }
                    (Some(11), _) => acked = true,
                    (Some(7), _) => return Ok(()),
                    (Some(9), _) => {
                        if *d != json!(true) {
                            *at = Session::default();
                        }
                        return Ok(());
                    }
                    (Some(0), Some("READY")) => {
                        at.id = d["session_id"].as_str().unwrap_or("").into();
                        at.url = d["resume_gateway_url"].as_str().unwrap_or("").into();
                        if at.url.is_empty() {
                            at.id.clear();
                        }
                        state(core, last, "connected").await;
                    }
                    (Some(0), Some("RESUMED")) => state(core, last, "connected").await,
                    (Some(0), Some("MESSAGE_CREATE")) => if let Some(r) = reply(d) {
                        heard(svc, cfg, api, &cfg.channel, r).await
                    },
                    _ => {}
                }
            }
            _ = tokio::time::sleep_until(beat) => {
                if !acked {
                    return Err(anyhow!("Discord went quiet"));
                }
                acked = false;
                beat = Instant::now() + every;
                let b = json!({ "op": 1, "d": at.seq }).to_string();
                ws.send(Message::Text(b.into())).await.map_err(|_| dropped())?;
            }
            _ = recheck.tick() => {
                if Config::wanted(core).await?.as_ref() != Some(cfg) {
                    *at = Session::default();
                    return Ok(());
                }
            }
        }
    }
}
