//! What main asks the forges about the repositories machines report: open
//! pull requests and issues, branch protection, and the signed-in account's
//! verified emails and signing keys. Through kls-forge's client (its route,
//! budget and ETags), never with a token of Keleustes' own.
//!
//! Everything is optional: a lookup that failed leaves `None` and the rules
//! that need it answer "unknown".

use anyhow::{Result, anyhow};
use kls_core::Core;
use kls_forge::ingress::{self, reconcile::Step};
use kls_forge::{Client, Connection, Dialect, ForgeKind};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use crate::facts::{Facts, Item};

/// Items listed per remote and kind.
const MAX_ITEMS: usize = 50;
/// Budget class: background, deferred under pressure.
const CALLER: &str = "poller";

#[derive(Clone, Debug, Default)]
pub struct RemoteLookup {
    pub pulls: Option<Vec<Item>>,
    pub issues: Option<Vec<Item>>,
    /// Whether the default branch is protected.
    pub protected: Option<bool>,
    pub default_branch: Option<String>,
    /// Whether the signed-in account may push (its own or a team's repository).
    pub can_push: Option<bool>,
    /// Its webhooks; only asked for as an administrator.
    pub webhooks: Option<Vec<ingress::reconcile::Existing>>,
    pub error: String,
}

#[derive(Clone, Debug, Default)]
pub struct AccountLookup {
    pub login: String,
    /// (email, verified).
    pub emails: Option<Vec<(String, bool)>>,
    /// SHA256 fingerprints of the account's SSH signing keys.
    pub signing_keys: Option<Vec<String>>,
    pub error: String,
}

#[derive(Clone, Debug, Default)]
pub struct Lookups {
    /// By "host/owner/repo".
    pub remotes: HashMap<String, RemoteLookup>,
    /// By host.
    pub accounts: HashMap<String, AccountLookup>,
    /// Hosts main has no connection for, with why.
    pub unreachable: HashMap<String, String>,
    /// This machine's webhooks; `None` while deliveries are off.
    pub webhooks: Option<Webhooks>,
    /// What rules another crate adds asked for ([`register`]), by name.
    /// Missing when it could not be read.
    pub extra: HashMap<&'static str, Value>,
}

/// Reads something of Keleustes' own for rules another crate adds.
pub type ExtraLookup =
    Arc<dyn Fn(Core) -> futures::future::BoxFuture<'static, Result<Value>> + Send + Sync>;

static EXTRA: std::sync::RwLock<Vec<(&'static str, ExtraLookup)>> =
    std::sync::RwLock::new(Vec::new());

/// Adds (or, under the same name, replaces) a lookup for extra rules.
pub fn register(name: &'static str, f: ExtraLookup) {
    let mut v = EXTRA.write().unwrap_or_else(|e| e.into_inner());
    v.retain(|(n, _)| *n != name);
    v.push((name, f));
}

#[derive(Clone, Debug, Default)]
pub struct Webhooks {
    pub address: String,
    /// Why a forge on the internet cannot deliver to `address`.
    pub private_address: Option<String>,
    /// One per repository whose webhook Keleustes wrote, or was refused.
    pub steps: Vec<Step>,
    /// Refused before: the repository and the issue that asks ("" without).
    pub refused: BTreeMap<String, String>,
}

impl Lookups {
    pub fn remote(&self, slug: &str) -> Option<&RemoteLookup> {
        self.remotes.get(slug)
    }

    pub fn account(&self, host: &str) -> Option<&AccountLookup> {
        self.accounts.get(host)
    }
}

/// The connection for a forge host, if main has one.
pub async fn connection(core: &Core, forge: &str, host: &str) -> Result<Connection> {
    if host == "github.com" {
        return Ok(kls_forge::service(core)
            .connection(kls_store::github::GITHUB_COM)
            .await
            .unwrap_or_else(|_| Connection::github_com()));
    }
    let kinds: &[ForgeKind] = match forge {
        "github" => &[ForgeKind::Ghes],
        "gitlab" => &[ForgeKind::Gitlab],
        "gitea" => &[ForgeKind::Gitea, ForgeKind::Forgejo],
        "forgejo" | "codeberg" => &[ForgeKind::Forgejo, ForgeKind::Gitea],
        _ => &[],
    };
    for k in kinds {
        if let Some(row) = core.store().forge_connection_at(k.id(), host).await?
            && let Some(c) = Connection::from_row(&row)
        {
            return Ok(c);
        }
    }
    Err(anyhow!("no forge connection for {host}"))
}

/// Remotes looked up per run, so a machine with hundreds of clones does
/// not spend the forge's hourly quota at once; the rest follow in later
/// runs, least recently looked up first.
pub const MAX_REMOTES: usize = 25;
/// A remote looked up more recently than this is not asked again.
pub const FRESH_MS: i64 = 15 * 60 * 1000;
/// Remotes looked up at once.
const PARALLEL: usize = 4;

/// Looks up the forge remotes in `facts` that are due (at most
/// [`MAX_REMOTES`]), or with `only`, those repositories' remotes whatever
/// their age (a check); and the signed-in account on every forge host.
pub async fn gather(core: &Core, facts: &[&Facts], only: Option<&[String]>) -> Lookups {
    let mut out = Lookups::default();
    let svc = kls_forge::service(core);
    let now = kls_store::now_ms();
    // (looked up at, forge, host, owner, repo)
    let mut remotes: Vec<(i64, String, String, String, String)> = Vec::new();
    let mut hosts: Vec<(String, String)> = Vec::new();
    for f in facts {
        for (r, m) in f.forge_repos() {
            if m.forge == "bitbucket" {
                continue;
            }
            if !hosts.iter().any(|(_, h)| *h == m.host) {
                hosts.push((m.forge.clone(), m.host.clone()));
            }
            if only.is_some_and(|o| !o.contains(&r.path)) {
                continue;
            }
            if !remotes
                .iter()
                .any(|r| r.2 == m.host && r.3 == m.owner && r.4 == m.repo)
            {
                remotes.push((
                    m.looked_up_at,
                    m.forge.clone(),
                    m.host.clone(),
                    m.owner.clone(),
                    m.repo.clone(),
                ));
            }
        }
    }
    let mut clients: HashMap<String, Client> = HashMap::new();
    for (forge, host) in hosts {
        let c = match connection(core, &forge, &host).await {
            Ok(conn) => svc.client_conn(&conn).await,
            Err(e) => Err(e),
        };
        match c {
            Ok(c) => {
                out.accounts.insert(host.clone(), account(&c).await);
                clients.insert(host, c);
            }
            Err(e) => {
                out.unreachable.insert(host, format!("{e:#}"));
            }
        }
    }
    remotes.retain(|r| (only.is_some() || r.0 < now - FRESH_MS) && clients.contains_key(&r.2));
    remotes.sort_by_key(|r| r.0);
    remotes.truncate(MAX_REMOTES);
    for chunk in remotes.chunks(PARALLEL) {
        let futs: Vec<_> = chunk
            .iter()
            .map(|(_, _, host, owner, repo)| remote(&clients[host], format!("{owner}/{repo}")))
            .collect();
        let got = futures::future::join_all(futs).await;
        for ((_, _, host, owner, repo), r) in chunk.iter().zip(got) {
            out.remotes.insert(format!("{host}/{owner}/{repo}"), r);
        }
    }
    if facts.iter().any(|f| f.local) {
        out.webhooks = webhooks(core).await;
    }
    let extra = EXTRA.read().unwrap_or_else(|e| e.into_inner()).clone();
    for (name, f) in extra {
        match f(core.clone()).await {
            Ok(v) => {
                out.extra.insert(name, v);
            }
            Err(e) => tracing::warn!("readiness lookup {name}: {e:#}"),
        }
    }
    out
}

/// Forges on the internet, which a private address never hears from.
const PUBLIC_FORGES: &[&str] = &["gitlab.com", "codeberg.org", "gitea.com"];

async fn webhooks(core: &Core) -> Option<Webhooks> {
    // Settings that do not parse are reported where the listener starts.
    let cfg = ingress::Config::wanted(core).await.ok()??;
    let public = cfg.public?;
    let mut out = Webhooks {
        address: public.as_str().into(),
        ..Default::default()
    };
    let managed = core.store().gh_managed_repos().await.unwrap_or_default();
    // github.com keys carry no host.
    if managed.iter().any(|r| {
        let mut parts = r.full_name.split('/');
        let first = parts.next().unwrap_or("");
        parts.count() == 1 || PUBLIC_FORGES.contains(&first)
    }) {
        out.private_address = public.private();
    }
    let svc = kls_forge::service(core);
    let mut keys = ingress::reconcile::applied(core).await.unwrap_or_default();
    for (key, issue) in ingress::reconcile::refused(core).await.unwrap_or_default() {
        let gone = !managed.iter().any(|r| r.full_name == key);
        // An administrator added it: deliveries arrive.
        let heard = ingress::reconcile::last_taken(core, &key).await;
        if gone || keys.contains(&key) || matches!(heard, Ok(Some(_))) {
            continue;
        }
        keys.push(key.clone());
        out.refused.insert(key, issue);
    }
    for chunk in keys.chunks(PARALLEL) {
        let futs = chunk
            .iter()
            .map(|k| ingress::reconcile::plan(&svc, k, CALLER));
        out.steps.extend(futures::future::join_all(futs).await);
    }
    Some(out)
}

/// The key kls-forge uses for `owner/repo` on this client's connection.
fn key(c: &Client, full: &str) -> String {
    c.conn().repo_key(full)
}

async fn remote(c: &Client, full: String) -> RemoteLookup {
    let mut r = RemoteLookup::default();
    let k = key(c, &full);
    let api = c.api();
    let mut admin = false;
    match api.repo(c, &k, CALLER).await {
        Ok((v, _)) => {
            r.default_branch = v
                .get("default_branch")
                .and_then(Value::as_str)
                .map(str::to_string);
            let p = &v["permissions"];
            if p.is_object() {
                admin = p["admin"].as_bool().unwrap_or(false);
                r.can_push = Some(
                    p["push"].as_bool().unwrap_or(false)
                        || p["admin"].as_bool().unwrap_or(false)
                        || p["maintain"].as_bool().unwrap_or(false),
                );
            }
        }
        Err(e) => {
            r.error = format!("{e:#}");
            return r;
        }
    }
    match api.open_pulls(c, &k, CALLER).await {
        Ok(p) => r.pulls = Some(p.items.iter().take(MAX_ITEMS).map(item).collect()),
        Err(e) => r.error = format!("pulls: {e:#}"),
    }
    match open_issues(c, &k).await {
        Ok(items) => r.issues = Some(items),
        Err(e) => {
            if r.error.is_empty() {
                r.error = format!("issues: {e:#}");
            }
        }
    }
    if let Some(b) = &r.default_branch {
        r.protected = api.branch_protected(c, &k, b, CALLER).await.ok().flatten();
    }
    // Anyone else is refused, and a sign-in without the scope is not a fault.
    if admin {
        r.webhooks = ingress::reconcile::existing(c, &k, CALLER).await.ok();
    }
    r
}

/// One page of open issues (pull requests excluded).
async fn open_issues(c: &Client, k: &str) -> Result<Vec<Item>> {
    let name = c.forge_name(k);
    let path = match c.conn().dialect() {
        Dialect::GitHub => format!("/repos/{name}/issues?state=open&per_page={MAX_ITEMS}"),
        Dialect::GitLab => format!(
            "{}/issues?state=opened&per_page={MAX_ITEMS}",
            kls_forge::forge::gitlab::project(c, k)
        ),
        Dialect::Gitea => format!("/repos/{name}/issues?state=open&type=issues&limit={MAX_ITEMS}"),
    };
    let v = c.get_json(&path, CALLER).await?;
    Ok(v.as_array()
        .map(|a| {
            a.iter()
                .filter(|i| i.get("pull_request").is_none_or(Value::is_null))
                .take(MAX_ITEMS)
                .map(item)
                .collect()
        })
        .unwrap_or_default())
}

/// A pull request or issue in any forge's shape.
pub fn item(v: &Value) -> Item {
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    Item {
        number: v
            .get("number")
            .or_else(|| v.get("iid"))
            .and_then(Value::as_i64)
            .unwrap_or(0),
        title: s("title").chars().take(200).collect(),
        url: {
            let u = s("html_url");
            if u.is_empty() { s("web_url") } else { u }
        },
        author: v
            .get("user")
            .and_then(|u| u.get("login"))
            .or_else(|| v.get("author").and_then(|a| a.get("username")))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        draft: v
            .get("draft")
            .or_else(|| v.get("work_in_progress"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

async fn account(c: &Client) -> AccountLookup {
    let mut a = AccountLookup::default();
    let api = c.api();
    match api.viewer(c, CALLER).await {
        Ok(v) => {
            a.login = v
                .get("login")
                .or_else(|| v.get("username"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
        }
        Err(e) => {
            a.error = format!("{e:#}");
            return a;
        }
    }
    let (emails_path, keys_path) = match c.conn().dialect() {
        Dialect::GitHub => ("/user/emails", "/user/ssh_signing_keys"),
        Dialect::GitLab => ("user/emails", "user/keys"),
        Dialect::Gitea => ("/user/emails", "/user/keys"),
    };
    match c.get_json(emails_path, CALLER).await {
        Ok(v) => a.emails = Some(emails(&v, c.conn().dialect())),
        Err(e) => a.error = format!("emails: {e:#}"),
    }
    match c.get_json(keys_path, CALLER).await {
        Ok(v) => a.signing_keys = Some(signing_keys(&v, c.conn().dialect())),
        Err(e) => {
            if a.error.is_empty() {
                a.error = format!("keys: {e:#}");
            }
        }
    }
    a
}

/// (email, verified) from a forge's email list. GitLab lists only
/// confirmed secondary emails here (`confirmed_at`), and the primary
/// separately; it is counted verified.
pub fn emails(v: &Value, d: Dialect) -> Vec<(String, bool)> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|e| {
                    let email = e.get("email").and_then(Value::as_str)?.to_ascii_lowercase();
                    let verified = match d {
                        Dialect::GitLab => e.get("confirmed_at").is_some_and(|c| !c.is_null()),
                        _ => e.get("verified").and_then(Value::as_bool).unwrap_or(false),
                    };
                    Some((email, verified))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// SSH signing key fingerprints. GitHub lists signing keys on their own
/// endpoint; GitLab marks `usage_type` "signing" or "auth_and_signing";
/// Gitea verifies commits with any of the account's keys.
pub fn signing_keys(v: &Value, d: Dialect) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter(|k| match d {
                    Dialect::GitLab => matches!(
                        k.get("usage_type").and_then(Value::as_str),
                        Some("signing") | Some("auth_and_signing") | None
                    ),
                    _ => true,
                })
                .filter_map(|k| k.get("key").and_then(Value::as_str))
                .filter_map(kls_scan::keys::ssh_fingerprint)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn items_from_each_forge() {
        let gh = item(
            &json!({"number": 7, "title": "Fix", "html_url": "https://github.com/a/b/pull/7", "user": {"login": "ada"}, "draft": true}),
        );
        assert_eq!((gh.number, gh.author.as_str(), gh.draft), (7, "ada", true));
        let gl = item(
            &json!({"iid": 3, "title": "MR", "web_url": "https://gitlab.com/a/b/-/merge_requests/3", "author": {"username": "bob"}}),
        );
        assert_eq!(
            (gl.number, gl.author.as_str(), gl.url.as_str()),
            (3, "bob", "https://gitlab.com/a/b/-/merge_requests/3")
        );
    }

    #[test]
    fn emails_and_keys() {
        let e = emails(
            &json!([{"email": "A@x.com", "verified": true}, {"email": "b@x.com", "verified": false}]),
            Dialect::GitHub,
        );
        assert_eq!(e, vec![("a@x.com".into(), true), ("b@x.com".into(), false)]);
        let e = emails(
            &json!([{"email": "c@x.com", "confirmed_at": "2024-01-01"}, {"email": "d@x.com", "confirmed_at": null}]),
            Dialect::GitLab,
        );
        assert_eq!(e, vec![("c@x.com".into(), true), ("d@x.com".into(), false)]);
        let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl test@example";
        let k = signing_keys(
            &json!([{"key": key, "usage_type": "auth"}, {"key": key, "usage_type": "signing"}]),
            Dialect::GitLab,
        );
        assert_eq!(
            k,
            vec!["SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU".to_string()]
        );
    }
}
