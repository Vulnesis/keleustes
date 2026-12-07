//! Teams and Google Chat: posts go to a webhook address, replies arrive at
//! the webhook listener (docs/webhooks.md) as `/hooks/chat/<service>`.
//!
//! Neither names the message a post created in a way a reply is sure to
//! name again, so each thread has a short code. A Teams reply starts with
//! it; a Google Chat reply is known by its thread, or by the code.

use super::{App, Config, Posted, Poster, Reply, http, plain_url, secrets, state, take};
use crate::ingress;
use crate::service::Service;
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use kls_core::vault::connectors;
use kls_core::{Core, control};
use kls_vault::SecretString;
use serde_json::{Value, json};
use sha2::Sha256;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

/// Codes are read aloud and typed: no 0/O, 1/I/L.
const LETTERS: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
const CODE: usize = 6;
/// Longest message: Teams takes 28 KB with the card around it.
const MAX: usize = 5000;
/// Teams waits 5 seconds for an answer.
const PATIENCE: Duration = Duration::from_secs(4);
/// How often Settings are read while waiting for replies.
const RECHECK: Duration = Duration::from_secs(30);

fn code() -> String {
    (0..CODE)
        .map(|_| LETTERS[rand::random_range(0..LETTERS.len())] as char)
        .collect()
}

/// The code `text` starts with, and the rest.
pub fn coded(text: &str) -> Option<(String, String)> {
    let text = text.trim();
    let word = text.split(|c: char| c.is_whitespace() || c == ':').next()?;
    let c = word.trim_matches(['[', ']']).to_ascii_uppercase();
    let ok = c.len() == CODE && c.bytes().all(|b| LETTERS.contains(&b));
    let rest = text[word.len()..].trim_start_matches(':').trim();
    ok.then(|| (c, rest.to_string()))
}

/// Posts to the address of the connector named by the channel.
pub struct Hook {
    app: App,
    core: Core,
    http: reqwest::Client,
    /// Tests only: instead of the vault's.
    url: Option<SecretString>,
}

impl Hook {
    pub fn new(app: App, core: &Core, url: Option<SecretString>) -> Result<Self> {
        Ok(Self {
            app,
            core: core.clone(),
            http: http()?,
            url,
        })
    }

    async fn send(&self, channel: &str, more: &str, body: &Value) -> Result<String> {
        let url = match &self.url {
            Some(u) => u.clone(),
            None => secrets(&self.core, self.app, Some(channel), &["url"])
                .await?
                .remove(0),
        };
        let r = self
            .http
            .post(format!("{}{more}", url.expose()))
            .header("content-type", "application/json; charset=utf-8")
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| anyhow!("{}: {}", self.app.label(), e.without_url()))?;
        if !r.status().is_success() {
            bail!("{} answered {}", self.app.label(), r.status().as_u16());
        }
        Ok(r.text().await.unwrap_or_default())
    }
}

/// An Adaptive Card of plain text runs: nothing in them is Markdown.
fn card(text: &str) -> Value {
    let blocks: Vec<Value> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let mut run = json!({ "type": "TextRun", "text": l });
            if plain_url(l) {
                run["selectAction"] = json!({ "type": "Action.OpenUrl", "url": l });
            }
            json!({ "type": "RichTextBlock", "inlines": [run] })
        })
        .collect();
    json!({ "type": "message", "attachments": [{
        "contentType": "application/vnd.microsoft.card.adaptive", "contentUrl": null,
        "content": { "$schema": "http://adaptivecards.io/schemas/adaptive-card.json",
                     "type": "AdaptiveCard", "version": "1.2", "body": blocks },
    }] })
}

#[async_trait::async_trait]
impl Poster for Hook {
    fn app(&self) -> App {
        self.app
    }

    fn how(&self) -> &'static str {
        match self.app {
            App::Teams => "To answer, mention the webhook, then the code, then your answer.",
            _ => "Mention the app in this thread to answer.",
        }
    }

    async fn post(&self, channel: &str, thread: Option<&str>, text: &str) -> Result<Posted> {
        let code = thread.map_or_else(code, str::to_string);
        let text: String = text.chars().take(MAX).collect();
        if self.app == App::Teams {
            self.send(channel, "", &card(&format!("[{code}] {text}")))
                .await?;
            return Ok(code.as_str().into());
        }
        let text = match thread {
            Some(_) => text,
            None => format!("[{code}] {text}"),
        };
        // `<users/all>` would call everyone.
        let body = json!({ "text": text.replace('<', "<\u{200b}"),
                           "thread": { "threadKey": code } });
        let more = "&messageReplyOption=REPLY_MESSAGE_FALLBACK_TO_NEW_THREAD";
        let v = self.send(channel, more, &body).await?;
        let v: Value = serde_json::from_str(&v).unwrap_or_default();
        Ok(Posted {
            thread: code,
            alias: v["thread"]["name"].as_str().unwrap_or("").into(),
        })
    }
}

// ---- Teams ---------------------------------------------------------------

/// Whether `auth` ("HMAC <base64>") signs `body` with one of the tokens
/// Teams gave its outgoing webhooks.
pub fn teams_signed(tokens: &[SecretString], auth: &str, body: &[u8]) -> bool {
    let Some(sig) = auth
        .strip_prefix("HMAC ")
        .and_then(|s| STANDARD.decode(s.trim()).ok())
    else {
        return false;
    };
    tokens.iter().any(|t| {
        STANDARD
            .decode(t.expose().trim())
            .ok()
            .filter(|k| !k.is_empty())
            .and_then(|k| Hmac::<Sha256>::new_from_slice(&k).ok())
            .is_some_and(|mut m| {
                m.update(body);
                m.verify_slice(&sig).is_ok()
            })
    })
}

/// `text` without mentions, tags and the entities Teams writes.
fn teams_text(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        let tag = &rest[i..];
        let end = if tag.starts_with("<at") {
            tag.find("</at>").map(|e| e + "</at>".len())
        } else {
            if tag.starts_with("<br") || tag.starts_with("</p") || tag.starts_with("</div") {
                out.push('\n');
            }
            tag.find('>').map(|e| e + 1)
        };
        rest = end.map_or("", |e| &tag[e..]);
    }
    out.push_str(rest);
    out.replace("&nbsp;", " ")
        .replace('\u{a0}', " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
        .trim()
        .to_string()
}

/// The reply in a Teams message, for a person listed under either of the
/// ids Teams may send.
pub fn teams_reply(cfg: &Config, v: &Value) -> Option<Reply> {
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let (code, text) = coded(&teams_text(v["text"].as_str()?))?;
    let (aad, id) = (s(&v["from"]["aadObjectId"]), s(&v["from"]["id"]));
    let user = if aad.is_empty() || cfg.people.contains_key(&id) {
        id
    } else {
        aad
    };
    let message = format!("{} {}", s(&v["conversation"]["id"]), s(&v["id"]));
    (v["type"] == "message" && !user.is_empty() && !s(&v["id"]).is_empty()).then_some(Reply {
        channel: None,
        thread: code,
        message,
        user,
        text,
    })
}

// ---- Google Chat -----------------------------------------------------------

const KEYS: &str = "https://www.googleapis.com/oauth2/v3/certs";
const CHAT: &str = "chat@system.gserviceaccount.com";
/// Google's keys are read again at most this often.
const KEYS_EVERY_MS: i64 = 60_000;
const KEYS_FRESH_MS: i64 = 3_600_000;

/// Checks a Google ID token: signed by one of `keys`, for `audience`, in
/// date, and issued to Google Chat.
pub fn google_signed(keys: &Value, token: &str, audience: &str, now_ms: i64) -> Result<()> {
    let mut parts = token.split('.');
    let (Some(h), Some(c), Some(s), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        bail!("not a token");
    };
    let part =
        |p: &str| -> Result<Value> { Ok(serde_json::from_slice(&URL_SAFE_NO_PAD.decode(p)?)?) };
    let head = part(h)?;
    if head["alg"] != "RS256" {
        bail!("not signed with RS256");
    }
    let key = keys["keys"]
        .as_array()
        .and_then(|k| {
            k.iter()
                .find(|k| k["kid"] == head["kid"] && k["kty"] == "RSA")
        })
        .context("signed with an unknown key")?;
    let n = URL_SAFE_NO_PAD.decode(key["n"].as_str().unwrap_or(""))?;
    let e = URL_SAFE_NO_PAD.decode(key["e"].as_str().unwrap_or(""))?;
    ring::signature::RsaPublicKeyComponents { n: &n, e: &e }
        .verify(
            &ring::signature::RSA_PKCS1_2048_8192_SHA256,
            format!("{h}.{c}").as_bytes(),
            &URL_SAFE_NO_PAD.decode(s)?,
        )
        .map_err(|_| anyhow!("the signature does not match"))?;
    let c = part(c)?;
    if !matches!(
        c["iss"].as_str(),
        Some("https://accounts.google.com" | "accounts.google.com")
    ) {
        bail!("issued by someone else");
    }
    if c["aud"] != audience {
        bail!("issued for another address");
    }
    let now = now_ms / 1000;
    if c["exp"].as_i64().unwrap_or(0) + 60 < now || c["iat"].as_i64().unwrap_or(i64::MAX) > now + 60
    {
        bail!("out of date");
    }
    // An app built as a Workspace add-on calls as its project's own account.
    let addon = |e: &str| {
        e.strip_prefix("service-")
            .and_then(|e| e.strip_suffix("@gcp-sa-gsuiteaddons.iam.gserviceaccount.com"))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    let email = c["email"].as_str().unwrap_or("");
    let verified = c["email_verified"] == true || c["email_verified"] == "true";
    if !verified || !(email == CHAT || addon(email)) {
        bail!("not from Google Chat");
    }
    Ok(())
}

/// Google's signing keys, kept for an hour.
#[derive(Default)]
pub struct Keys(Mutex<(i64, Value)>);

impl Keys {
    #[cfg(test)]
    pub fn holding(v: Value) -> Self {
        Self(Mutex::new((kls_store::now_ms(), v)))
    }

    /// The keys, read again when old or when `token` names a new one.
    async fn for_token(&self, token: &str) -> Result<Value> {
        let now = kls_store::now_ms();
        let kid = token
            .split('.')
            .next()
            .and_then(|h| URL_SAFE_NO_PAD.decode(h).ok())
            .and_then(|h| serde_json::from_slice::<Value>(&h).ok())
            .map(|h| h["kid"].clone())
            .context("not a token")?;
        // Held while reading, so others wait for the keys and do not ask too.
        let mut k = self.0.lock().await;
        let known = k.1["keys"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x["kid"] == kid));
        let age = now - k.0;
        if (known && age < KEYS_FRESH_MS) || age < KEYS_EVERY_MS {
            return Ok(k.1.clone());
        }
        k.0 = now;
        let read = async {
            let r = http()?.get(KEYS).send().await?.error_for_status()?;
            anyhow::Ok(serde_json::from_str::<Value>(&r.text().await?)?)
        };
        match read.await {
            Ok(v) => {
                k.1 = v.clone();
                Ok(v)
            }
            Err(_) if !k.1.is_null() => Ok(k.1.clone()),
            Err(e) => Err(e.context("read Google's signing keys")),
        }
    }
}

/// The reply in a Google Chat event, in either of its two shapes: with the
/// thread it is in, and with the code it starts with, if any.
pub fn google_reply(v: &Value) -> Option<(Reply, Option<Reply>)> {
    let (m, user) = if v["chat"].is_object() {
        let c = &v["chat"];
        (&c["messagePayload"]["message"], &c["user"])
    } else if v["type"] == "MESSAGE" {
        (&v["message"], &v["user"])
    } else {
        return None;
    };
    let s = |v: &Value| v.as_str().unwrap_or("").trim().to_string();
    let who = [&m["sender"]["name"], &user["name"]]
        .into_iter()
        .map(s)
        .find(|n| !n.is_empty())?;
    if m["sender"]["type"] == "BOT" || user["type"] == "BOT" {
        return None;
    }
    let text = match s(&m["argumentText"]) {
        t if t.is_empty() => s(&m["text"]),
        t => t,
    };
    let r = Reply {
        channel: None,
        thread: s(&m["thread"]["name"]),
        message: s(&m["name"]),
        user: who,
        text,
    };
    if r.message.is_empty() {
        return None;
    }
    let by_code = coded(&r.text).map(|(thread, text)| Reply {
        thread,
        text,
        ..r.clone()
    });
    Some((r, by_code))
}

/// What each service expects back.
pub fn answer(app: App, event: &Value, text: &str) -> Value {
    if app == App::Teams {
        return json!({ "type": "message", "text": text });
    }
    if text.is_empty() {
        return json!({});
    }
    let m = json!({ "text": text.replace('<', "<\u{200b}") });
    if event["chat"].is_object() {
        return json!({ "hostAppDataAction": { "chatDataAction": {
            "createMessageAction": { "message": m } } } });
    }
    m
}

// ---- The endpoint ----------------------------------------------------------

/// Where `app` sends replies, below the public address.
pub fn path(app: App) -> String {
    format!("/hooks/chat/{}", app.id())
}

/// Why replies cannot arrive, if they cannot.
fn reachable(app: App, i: Option<&ingress::Config>) -> Result<()> {
    let Some(i) = i else {
        bail!(
            "{} needs webhook deliveries turned on (docs/webhooks.md)",
            app.label()
        );
    };
    if !i.encrypted() {
        bail!(
            "{} needs an https public address (docs/webhooks.md)",
            app.label()
        );
    }
    Ok(())
}

/// The listener takes the replies; this says whether it can.
pub async fn watch(core: &Core, cfg: &Config, last: &mut String) -> Result<()> {
    if cfg.app == App::Teams {
        secrets(core, App::Teams, None, &["securityToken"]).await?;
    }
    loop {
        reachable(cfg.app, ingress::Config::wanted(core).await?.as_ref())?;
        state(core, last, "waiting for replies").await;
        tokio::time::sleep(RECHECK).await;
        if Config::wanted(core).await?.as_ref() != Some(cfg) {
            return Ok(());
        }
    }
}

/// What became of a request.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// Not the service in Settings.
    Unknown,
    Unproven,
    Stopped,
    Answer(Value),
}

async fn teams_tokens(core: &Core) -> Result<Vec<SecretString>> {
    let provider = connectors::provider_of(App::Teams.id());
    let mut out = Vec::new();
    for m in core.store().vault_secrets().await? {
        if m.provider == provider {
            let v = connectors::open(core, &m.id, "chat", App::Teams.id()).await?;
            out.extend(connectors::field(&v, "securityToken"));
        }
    }
    Ok(out)
}

/// Takes one request. Nothing in `body` is read before `auth` is proven.
pub async fn deliver(
    svc: &Arc<Service>,
    public: &ingress::PublicBase,
    keys: &Keys,
    app: &str,
    auth: &str,
    body: &[u8],
) -> Result<Outcome> {
    let core = svc.core();
    let cfg = match Config::wanted(core).await {
        Ok(Some(c)) if c.app.id() == app => c,
        _ => return Ok(Outcome::Unknown),
    };
    // Not `check`: strangers must not fill the ledger.
    if !control::state(core).await?.mode.running() {
        return Ok(Outcome::Stopped);
    }
    let proven = match cfg.app {
        App::Teams => teams_signed(&teams_tokens(core).await?, auth, body),
        App::GoogleChat => match auth.strip_prefix("Bearer ") {
            None => false,
            Some(t) => {
                let aud = public.url(&path(cfg.app));
                let checked = match keys.for_token(t).await {
                    Ok(k) => google_signed(&k, t, &aud, kls_store::now_ms()),
                    Err(e) => Err(e),
                };
                if let Err(e) = &checked {
                    tracing::debug!("Google Chat request refused: {e:#}");
                }
                checked.is_ok()
            }
        },
        App::Slack | App::Discord => return Ok(Outcome::Unknown),
    };
    if !proven {
        return Ok(Outcome::Unproven);
    }
    let v: Value = serde_json::from_slice(body).unwrap_or_default();
    let found = async |r: &Reply| core.store().chat_thread(app, None, &r.thread).await;
    let reply = if cfg.app == App::Teams {
        teams_reply(&cfg, &v)
    } else {
        match google_reply(&v) {
            // The code wins: the same reply without it.
            Some((_, Some(c))) if found(&c).await?.is_some() => Some(c),
            Some((r, _)) => Some(r),
            None => None,
        }
    };
    let Some(reply) = reply else {
        let say = match cfg.app {
            App::Teams => "Start with the code of the message you are answering.",
            _ => "",
        };
        return Ok(Outcome::Answer(answer(cfg.app, &v, say)));
    };
    // Goes on when the service stops waiting.
    let task = {
        let (svc, cfg) = (svc.clone(), cfg.clone());
        tokio::spawn(async move { take(&svc, &cfg, &reply).await })
    };
    let say = match tokio::time::timeout(PATIENCE, task).await {
        Err(_) => "Taken.".to_string(),
        Ok(Ok(Ok(Some(say)))) => say,
        Ok(Ok(Ok(None))) if cfg.app == App::Teams => "Not used.".into(),
        Ok(Ok(Ok(None))) => String::new(),
        Ok(Ok(Err(e))) if control::is_blocked(&e) => return Ok(Outcome::Stopped),
        Ok(Ok(Err(e))) => return Err(e),
        Ok(Err(e)) => return Err(e.into()),
    };
    Ok(Outcome::Answer(answer(cfg.app, &v, &say)))
}
