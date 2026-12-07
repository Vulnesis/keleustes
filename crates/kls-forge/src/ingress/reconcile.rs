//! Keeps each repository's webhook on its forge as [`Hook`] says: add it,
//! edit it when it drifted, never add a second one.
//!
//! The forge never shows a hook's secret, so what was last written is
//! remembered (setting [`APPLIED`]: the hook's id, a hash of what was sent
//! and what the forge made of it). A hook is ours when it is the one we
//! wrote, or delivers to exactly our address. One with our path at another
//! address may be a colleague's Keleustes, or this one before a reinstall:
//! it is only taken over when asked (`adopt`).

use super::hook::{self, Hook};
use crate::forge::auth::AuthState;
use crate::forge::{Connection, Dialect};
use crate::service::Service;
use crate::{Client, GhError, Route};
use anyhow::{Context, Result, bail};
use kls_core::Core;
use kls_core::github::kinds;
use kls_store::audit::EventQuery;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Hook path to [`Applied`], as JSON.
pub const APPLIED: &str = "ingress.applied";
/// Repository key to the issue that asks an administrator ("" before one is
/// opened), as JSON: where [`apply`] was refused.
pub const REFUSED: &str = "ingress.refused";

/// A hook's settings as the forge reports them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Shape {
    url: String,
    active: bool,
    json: bool,
    verify_tls: bool,
    events: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct Remote {
    id: i64,
    shape: Shape,
    /// What the forge says about its last delivery ("" when it does not).
    last: String,
    /// Whether that says deliveries do not arrive.
    failing: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Applied {
    id: i64,
    /// SHA-256 of the request sent, secret included.
    sent: String,
    got: Shape,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "do")]
pub enum Action {
    Add,
    Update {
        id: i64,
        why: Vec<String>,
    },
    Nothing {
        id: i64,
    },
    /// A hook with this path delivers to another address.
    Elsewhere {
        id: i64,
        url: String,
    },
    Blocked {
        why: String,
        need: Need,
    },
}

/// What would unblock it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Need {
    #[default]
    Other,
    /// The sign-in lacks the scope: `gh auth refresh`.
    Scope,
    /// Someone who administers the repository.
    Admin,
}

#[derive(Debug, thiserror::Error)]
#[error("{why}")]
struct Denied {
    why: String,
    need: Need,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub repo: String,
    pub url: String,
    /// The forge page that lists the webhooks ("" when blocked).
    pub settings_url: String,
    pub action: Action,
    /// The forge's word on its last delivery.
    pub forge_says: String,
    pub failing: bool,
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

fn parse(d: Dialect, v: &Value) -> Option<Remote> {
    let id = v["id"].as_i64()?;
    let names = |v: &Value| -> Vec<String> {
        v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let (mut shape, last, failing) = match d {
        Dialect::GitHub => {
            let c = &v["config"];
            // "0" or "1", and a number from older servers.
            let insecure = c["insecure_ssl"].as_str() == Some("1") || c["insecure_ssl"] == json!(1);
            let r = &v["last_response"];
            let (last, failing) = match (r["code"].as_i64(), text(r, "status")) {
                (None, "" | "unused" | "active" | "pending") => (String::new(), false),
                (None, status) => (status.replace('_', " "), true),
                (Some(code), _) => (
                    format!("{code} {}", text(r, "message")).trim().to_string(),
                    // 503 is this listener while the factory is stopped.
                    !(200..300).contains(&code) && code != 503,
                ),
            };
            (
                Shape {
                    url: text(c, "url").into(),
                    active: v["active"].as_bool().unwrap_or(true),
                    json: text(c, "content_type") == "json",
                    verify_tls: !insecure,
                    events: names(&v["events"]),
                },
                last,
                failing,
            )
        }
        Dialect::GitLab => (
            Shape {
                url: text(v, "url").into(),
                // A hook GitLab stopped calling ("disabled") is failing, not
                // switched off: an edit does not start it again.
                active: true,
                json: true,
                verify_tls: v["enable_ssl_verification"].as_bool().unwrap_or(true),
                events: v
                    .as_object()?
                    .iter()
                    .filter(|(k, on)| k.ends_with("_events") && **on == json!(true))
                    .map(|(k, _)| k.clone())
                    .collect(),
            },
            match text(v, "alert_status") {
                "" | "executable" => String::new(),
                s => s.replace('_', " "),
            },
            !matches!(text(v, "alert_status"), "" | "executable"),
        ),
        Dialect::Gitea => (
            Shape {
                url: text(&v["config"], "url").into(),
                active: v["active"].as_bool().unwrap_or(true),
                json: text(&v["config"], "content_type") == "json",
                verify_tls: true,
                events: names(&v["events"]),
            },
            String::new(),
            false,
        ),
    };
    shape.events.sort();
    Some(Remote {
        id,
        shape,
        last,
        failing,
    })
}

/// What to send to create or replace the hook.
fn request(d: Dialect, h: &Hook, secret: &str) -> Value {
    match d {
        Dialect::GitHub => json!({
            "name": "web", "active": true, "events": h.events,
            "config": { "url": h.url, "content_type": "json", "secret": secret,
                        "insecure_ssl": if h.verify_tls { "0" } else { "1" } },
        }),
        Dialect::GitLab => {
            let mut v = json!({ "url": h.url, "token": secret,
                                "enable_ssl_verification": h.verify_tls });
            // An edit leaves what it does not name as it was.
            for e in hook::events(d) {
                v[*e] = json!(h.events.iter().any(|x| x == e));
            }
            v
        }
        Dialect::Gitea => json!({
            "type": "gitea", "active": true, "events": h.events,
            "config": { "url": h.url, "content_type": "json", "secret": secret },
        }),
    }
}

fn collection(conn: &Connection, key: &str) -> String {
    match conn.dialect() {
        Dialect::GitLab => format!(
            "projects/{}/hooks",
            crate::http::encode_component(conn.forge_name(key))
        ),
        _ => format!("/repos/{}/hooks", conn.forge_name(key)),
    }
}

fn path_of(url: &str) -> Option<String> {
    Some(reqwest::Url::parse(url).ok()?.path().to_string())
}

fn hash(body: &Value) -> String {
    hex::encode(Sha256::digest(body.to_string()))
}

async fn records(core: &Core) -> Result<BTreeMap<String, Applied>> {
    Ok(core
        .store()
        .setting(APPLIED)
        .await?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default())
}

static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn remember(core: &Core, path: &str, a: Option<Applied>) -> Result<()> {
    let _g = ONE.lock().await;
    let mut all = records(core).await?;
    match a {
        Some(a) => all.insert(path.into(), a),
        None => all.remove(path),
    };
    core.store()
        .set_setting(APPLIED, &serde_json::to_string(&all)?)
        .await
}

/// Where [`apply`] was refused, and the issue that asks for it.
pub async fn refused(core: &Core) -> Result<BTreeMap<String, String>> {
    Ok(core
        .store()
        .setting(REFUSED)
        .await?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default())
}

/// `Some`: `key` was refused, with the issue if there is one. `None`: no
/// longer.
async fn note_refused(core: &Core, key: &str, issue: Option<&str>) -> Result<()> {
    let _g = ONE.lock().await;
    let mut all = refused(core).await?;
    let before = all.clone();
    match issue {
        Some("") => drop(all.entry(key.into()).or_default()),
        Some(url) => drop(all.insert(key.into(), url.into())),
        None => drop(all.remove(key)),
    }
    if all != before {
        let s = serde_json::to_string(&all)?;
        core.store().set_setting(REFUSED, &s).await?;
    }
    Ok(())
}

/// Decides from what the forge has.
fn decide(
    d: Dialect,
    h: &Hook,
    body: &Value,
    applied: Option<&Applied>,
    have: &[Remote],
) -> (Action, String, bool) {
    let same_path = || {
        have.iter()
            .filter(|r| path_of(&r.shape.url).as_deref() == Some(h.path.as_str()))
    };
    let ours = same_path()
        .find(|r| applied.is_some_and(|a| a.id == r.id))
        .or_else(|| same_path().find(|r| r.shape.url == h.url));
    let Some(r) = ours else {
        return match same_path().next() {
            Some(r) => (
                Action::Elsewhere {
                    id: r.id,
                    url: r.shape.url.clone(),
                },
                r.last.clone(),
                r.failing,
            ),
            None => (Action::Add, String::new(), false),
        };
    };
    let last = r.last.clone();
    let mine = applied.filter(|a| a.id == r.id);
    if mine.is_some_and(|a| a.sent == hash(body) && a.got == r.shape) {
        return (Action::Nothing { id: r.id }, last, r.failing);
    }
    let mut why = Vec::new();
    if r.shape.url != h.url {
        why.push(format!("delivers to {}", r.shape.url));
    }
    if !r.shape.active {
        why.push("is switched off".into());
    }
    if !r.shape.json {
        why.push("does not send JSON".into());
    }
    if d != Dialect::Gitea && r.shape.verify_tls != h.verify_tls {
        why.push("checks certificates differently".into());
    }
    let missing: Vec<&str> = h
        .events
        .iter()
        .filter(|e| !r.shape.events.contains(e))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        why.push(format!("lacks events: {}", missing.join(", ")));
    }
    if why.is_empty() {
        why.push(match mine {
            Some(a) if a.sent == hash(body) => "was edited on the forge".into(),
            Some(_) => "has an older secret or event list".into(),
            None => "may have another secret".into(),
        });
    }
    (Action::Update { id: r.id, why }, last, r.failing)
}

/// One repository: its hook, a client and what the forge has.
struct Look {
    hook: Hook,
    client: Client,
    body: Value,
    have: Vec<Remote>,
}

/// The command that gives gh the missing scope.
pub fn refresh(host: &str) -> String {
    format!("gh auth refresh --hostname {host} -s admin:repo_hook")
}

/// Why the forge would not list or change the hooks, for a person.
async fn explain(svc: &Service, h: &Hook, e: anyhow::Error) -> anyhow::Error {
    let status = match e.downcast_ref::<GhError>() {
        Some(GhError::Http { status, .. }) => *status,
        _ => return e,
    };
    if !matches!(status, 401 | 403 | 404) {
        return e;
    }
    // `repo` includes repository webhooks; `admin:repo_hook` is enough alone.
    if h.conn.dialect() == Dialect::GitHub
        && let AuthState::SignedIn { missing, .. } = svc.auth_state(&h.conn).await
        && ["repo", "admin:repo_hook"]
            .iter()
            .all(|s| missing.iter().any(|m| m == s))
    {
        return Denied {
            why: format!(
                "the sign-in may not manage webhooks: {}",
                refresh(&h.conn.host)
            ),
            need: Need::Scope,
        }
        .into();
    }
    Denied {
        why: format!(
            "{} lets only a repository administrator manage webhooks ({status}). Send one the \
             output of: keleustes webhooks show {} --secret",
            h.conn.host, h.repo
        ),
        need: Need::Admin,
    }
    .into()
}

async fn list(client: &Client, key: &str, caller: &str) -> Result<Vec<Remote>> {
    let d = client.conn().dialect();
    let size = if d == Dialect::Gitea {
        "limit=50"
    } else {
        "per_page=100"
    };
    let path = format!("{}?{size}", collection(client.conn(), key));
    let p = client.get_all(&path, caller).await?;
    Ok(p.items.iter().filter_map(|v| parse(d, v)).collect())
}

/// A webhook a repository has, whoever added it. Only the host of its
/// address: the rest can be a credential (chat services put one there).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Existing {
    pub host: String,
    pub events: Vec<String>,
    pub active: bool,
    /// The forge says its deliveries fail.
    pub failing: bool,
    /// It has the path Keleustes gives this repository.
    pub keleustes: bool,
}

/// The webhooks `key` has. Needs an administrator's sign-in.
pub async fn existing(client: &Client, key: &str, caller: &str) -> Result<Vec<Existing>> {
    let ours = super::address::hook_path(client.conn(), key);
    Ok(list(client, key, caller)
        .await?
        .into_iter()
        .map(|r| Existing {
            host: reqwest::Url::parse(&r.shape.url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_string))
                .unwrap_or_default(),
            keleustes: path_of(&r.shape.url).as_deref() == Some(ours.as_str()),
            events: r.shape.events,
            active: r.shape.active,
            failing: r.failing,
        })
        .collect())
}

async fn look(svc: &Service, key: &str, caller: &str) -> Result<Look> {
    let hook = Hook::of(svc, key).await?;
    let d = hook.conn.dialect();
    if d == Dialect::Gitea && !hook.verify_tls {
        bail!(
            "Gitea and Forgejo always check certificates; use ingress.tls cert, or http behind a proxy"
        );
    }
    let client = svc.client_conn(&hook.conn).await?;
    let have = match list(&client, &hook.repo, caller).await {
        Ok(have) => have,
        Err(e) => return Err(explain(svc, &hook, e).await),
    };
    let secret = hook.secret(svc.core()).await?;
    Ok(Look {
        body: request(d, &hook, &secret),
        hook,
        client,
        have,
    })
}

async fn step_of(svc: &Service, l: &Look) -> Result<Step> {
    let all = records(svc.core()).await?;
    let (action, forge_says, failing) = decide(
        l.hook.conn.dialect(),
        &l.hook,
        &l.body,
        all.get(&l.hook.path),
        &l.have,
    );
    Ok(Step {
        repo: l.hook.repo.clone(),
        url: l.hook.url.clone(),
        settings_url: l.hook.settings_url.trim_end_matches("/new").into(),
        action,
        forge_says,
        failing,
    })
}

fn blocked(key: &str, e: anyhow::Error) -> Step {
    Step {
        repo: key.into(),
        url: String::new(),
        settings_url: String::new(),
        action: Action::Blocked {
            why: format!("{e:#}"),
            need: e
                .downcast_ref::<Denied>()
                .map(|d| d.need)
                .unwrap_or_default(),
        },
        forge_says: String::new(),
        failing: false,
    }
}

/// The managed repositories whose webhook [`apply`] wrote.
pub async fn applied(core: &Core) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for path in records(core).await?.into_keys() {
        if let Some((_, key)) = super::repo_at(core, &path).await? {
            out.push(key);
        }
    }
    Ok(out)
}

/// The managed repositories whose webhook, as last written, announces
/// everything the poller reads.
pub async fn covered(core: &Core) -> Result<Vec<String>> {
    let Some(super::Config {
        public: Some(public),
        ..
    }) = super::Config::wanted(core).await?
    else {
        return Ok(vec![]);
    };
    let mut out = Vec::new();
    for (path, a) in records(core).await? {
        if let Some((conn, key)) = super::repo_at(core, &path).await?
            && a.got.active
            && a.got.url == public.url(&path)
            && hook::events(conn.dialect())
                .iter()
                .all(|e| a.got.events.iter().any(|g| g == e))
        {
            out.push(key);
        }
    }
    Ok(out)
}

/// What [`apply`] would do for `key`. Changes nothing.
pub async fn plan(svc: &Service, key: &str, caller: &str) -> Step {
    let r = async { step_of(svc, &look(svc, key, caller).await?).await };
    r.await.unwrap_or_else(|e| blocked(key, e))
}

/// A secret must not be written into a node's job record.
fn local_only(c: &Client) -> Result<()> {
    if *c.route() != Route::Local {
        bail!(
            "webhook secrets are only sent from this machine: sign {} in here",
            c.cli_kind().name()
        );
    }
    Ok(())
}

async fn delete(svc: &Service, l: &Look, id: i64, caller: &str) -> Result<()> {
    let path = format!("{}/{id}", collection(&l.hook.conn, &l.hook.repo));
    if let Err(e) = l.client.request("DELETE", &path, None, caller).await {
        return Err(explain(svc, &l.hook, e).await);
    }
    remember(svc.core(), &l.hook.path, None).await
}

/// Adds or edits the hook of `key`, and returns what was done.
pub async fn apply(svc: &Service, key: &str, adopt: bool, caller: &str) -> Step {
    let r = async {
        if !super::Config::load(svc.core()).await?.on {
            bail!("deliveries are off: keleustes config ingress.webhooks on");
        }
        let l = look(svc, key, caller).await?;
        let mut step = step_of(svc, &l).await?;
        if let Action::Elsewhere { id, url } = &step.action
            && adopt
        {
            step.action = Action::Update {
                id: *id,
                why: vec![format!("delivers to {url}")],
            };
        }
        let d = l.hook.conn.dialect();
        let base = collection(&l.hook.conn, &l.hook.repo);
        let old = match &step.action {
            Action::Add => None,
            Action::Update { id, .. } => Some(*id),
            _ => return Ok(step),
        };
        local_only(&l.client)?;
        let (method, path) = match (old, d) {
            (None, _) => ("POST", base),
            (Some(id), Dialect::GitHub) => ("PATCH", format!("{base}/{id}")),
            (Some(id), Dialect::GitLab) => ("PUT", format!("{base}/{id}")),
            // Gitea and Forgejo ignore the secret in an edit. The old hook
            // goes first, so a failure leaves none rather than two.
            (Some(id), Dialect::Gitea) => {
                delete(svc, &l, id, caller).await?;
                ("POST", base)
            }
        };
        let sent = l.client.request(method, &path, Some(&l.body), caller).await;
        let resp = match sent {
            Ok(r) => r.json()?,
            Err(e) => return Err(explain(svc, &l.hook, e).await),
        };
        let got = parse(d, &resp).context("the forge's answer names no webhook")?;
        let record = Applied {
            id: got.id,
            sent: hash(&l.body),
            got: got.shape,
        };
        remember(svc.core(), &l.hook.path, Some(record)).await?;
        // GitHub pings a new hook itself; ask for one after an edit.
        if d == Dialect::GitHub && method == "PATCH" {
            let ping = format!("{path}/pings");
            let _ = l.client.request("POST", &ping, None, caller).await;
        }
        Ok(step)
    };
    let step = r.await.unwrap_or_else(|e| blocked(key, e));
    let noted = match step.action {
        Action::Blocked {
            need: Need::Scope | Need::Admin,
            ..
        } => note_refused(svc.core(), &step.repo, Some("")).await,
        Action::Blocked { .. } => Ok(()),
        _ => note_refused(svc.core(), &step.repo, None).await,
    };
    if let Err(e) = noted {
        tracing::warn!("webhook of {key}: {e:#}");
    }
    step
}

/// Opens an issue on `key` that asks an administrator to add the webhook,
/// once. It holds neither the secret nor this machine's address: whoever
/// reads the repository can read it.
pub async fn ask(svc: &Service, key: &str, caller: &str) -> Result<String> {
    let h = Hook::of(svc, key).await?;
    let core = svc.core();
    if let Some(url) = refused(core).await?.get(&h.repo)
        && !url.is_empty()
    {
        return Ok(url.clone());
    }
    let c = svc.client_conn(&h.conn).await?;
    let body = format!(
        "I run Keleustes, which follows this repository. A webhook would tell it about changes at \
         once instead of by polling. Only a repository administrator can add one.\n\n\
         - Where: {}\n- Content type: `application/json`\n- Events: {}\n\n\
         I will send the payload URL and the secret privately. Please do not post them here.",
        h.settings_url,
        h.events
            .iter()
            .map(|e| format!("`{e}`"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let v = c
        .api()
        .create_issue(
            &c,
            &h.repo,
            "Add a webhook for Keleustes",
            &body,
            &[],
            caller,
        )
        .await?;
    let url = ["html_url", "web_url"]
        .iter()
        .find_map(|k| v[*k].as_str())
        .context("the forge's answer names no issue")?;
    note_refused(core, &h.repo, Some(url)).await?;
    Ok(url.into())
}

/// When the last delivery for `key` was taken (ms), as far as events are kept.
pub async fn last_taken(core: &Core, key: &str) -> Result<Option<i64>> {
    let q = EventQuery {
        prefixes: vec![kinds::WEBHOOK.into()],
        text: Some(key.into()),
        limit: 50,
        ..Default::default()
    };
    let found = core.store().events_query(&q).await?;
    Ok(found
        .iter()
        .find(|e| e.subject.eq_ignore_ascii_case(key))
        .map(|e| e.at))
}

/// Deletes the hook of `key` that is ours. False when there is none.
pub async fn remove(svc: &Service, key: &str, caller: &str) -> Result<bool> {
    let l = look(svc, key, caller).await?;
    let id = match step_of(svc, &l).await?.action {
        Action::Update { id, .. } | Action::Nothing { id } => id,
        _ => return Ok(false),
    };
    delete(svc, &l, id, caller).await?;
    Ok(true)
}
