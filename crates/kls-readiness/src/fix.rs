//! One-click fixes for readiness actions.
//!
//! The fixes themselves (a closed set, fixed argv, checked arguments) live
//! in [`kls_scan::fix`] so every reporter runs the same code. Here a person
//! asks for one: it runs only for an open action, only while the factory is
//! running (kill switch), and is audited. On this machine it runs in
//! process; for another machine it is queued for that machine's reporter
//! (kls-broker, a satellite, a headless Keleustes on the shared database),
//! which runs it, rescans and answers. Either way the action is then
//! checked as if marked done.

use anyhow::{Result, anyhow, bail};
use kls_core::Core;
use serde::Serialize;
use serde_json::json;
use std::time::Duration;

use crate::model::Remedy;
use crate::{Checked, check_target, complete, machine_key, queue_request, settle, wait_request};

/// How long a fix on another machine may take, its rescan included.
pub const REMOTE_WAIT: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Fixed {
    /// What the fix printed (trimmed).
    pub output: String,
    /// The machine it ran on.
    pub machine_key: String,
    pub checked: Checked,
}

/// Runs one fix on this machine.
pub async fn apply(r: &Remedy) -> Result<String> {
    kls_scan::fix::apply(&r.fix, &r.args).await
}

/// Fixes Keleustes main runs itself, whatever machine the action is on:
/// they act on the forge, not on a clone.
pub const MAIN_FIXES: &[&str] = &["propose_pr", "webhook_apply", "webhook_ask"];

/// A fix on main that another crate runs (the recommender's
/// `use_template`). The action is checked again right after it.
pub type ExtraFix = std::sync::Arc<
    dyn Fn(Core, serde_json::Value) -> futures::future::BoxFuture<'static, Result<String>>
        + Send
        + Sync,
>;

static EXTRA: std::sync::RwLock<Vec<(&'static str, ExtraFix)>> = std::sync::RwLock::new(Vec::new());

/// Adds (or, under the same name, replaces) a fix main runs.
pub fn register(name: &'static str, f: ExtraFix) {
    let mut v = EXTRA.write().unwrap_or_else(|e| e.into_inner());
    v.retain(|(n, _)| *n != name);
    v.push((name, f));
}

fn extra(name: &str) -> Option<ExtraFix> {
    let v = EXTRA.read().unwrap_or_else(|e| e.into_inner());
    v.iter().find(|(n, _)| *n == name).map(|(_, f)| f.clone())
}

/// One file of a `propose_pr` fix.
#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
pub struct ProposedFile {
    pub path: String,
    pub content: String,
}

/// Opens a pull request that adds or replaces files on a forge remote.
/// Arguments: `forge`, `remote` ("host/owner/repo"), `branch`
/// (`keleustes/...`), `title`, `body`, `message`, `files`.
pub async fn propose_pr(core: &Core, args: &serde_json::Value, who: &str) -> Result<String> {
    let s = |k: &str| args[k].as_str().unwrap_or("").to_string();
    let files: Vec<ProposedFile> = serde_json::from_value(args["files"].clone())
        .map_err(|e| anyhow!("propose_pr files: {e}"))?;
    let Some((first, rest)) = files.split_first() else {
        bail!("propose_pr needs at least one file");
    };
    let remote = s("remote");
    let mut parts = remote.splitn(3, '/');
    let (Some(host), Some(owner), Some(repo)) = (parts.next(), parts.next(), parts.next()) else {
        bail!("propose_pr remote {remote:?} is not host/owner/repo");
    };
    let conn = crate::lookups::connection(core, &s("forge"), host).await?;
    let c = kls_forge::service(core).client_conn(&conn).await?;
    let key = c.conn().repo_key(&format!("{owner}/{repo}"));
    let p = kls_forge::forge::propose::Proposal {
        path: first.path.clone(),
        content: first.content.clone(),
        extra: rest
            .iter()
            .map(|f| (f.path.clone(), f.content.clone()))
            .collect(),
        branch: s("branch"),
        title: s("title"),
        body: s("body"),
        message: s("message"),
        fork: false,
    };
    let pr = kls_forge::forge::propose::propose_file(&c, &key, &p, &format!("user:{who}")).await?;
    Ok(format!(
        "opened {}",
        pr["html_url"]
            .as_str()
            .or(pr["web_url"].as_str())
            .unwrap_or("the pull request")
    ))
}

/// Adds or corrects the webhook of `args.repo`.
async fn webhook_apply(core: &Core, args: &serde_json::Value) -> Result<String> {
    use kls_forge::ingress::reconcile::{self, Action};
    let repo = args["repo"].as_str().unwrap_or("");
    let svc = kls_forge::service(core);
    match reconcile::apply(&svc, repo, false, "user").await.action {
        Action::Add => Ok(format!("added the webhook of {repo}")),
        Action::Update { .. } => Ok(format!("corrected the webhook of {repo}")),
        Action::Nothing { .. } => Ok(format!("the webhook of {repo} is in step")),
        Action::Elsewhere { url, .. } => bail!("the webhook of {repo} delivers to {url}"),
        Action::Blocked { why, .. } => bail!("{why}"),
    }
}

/// Asks an administrator of `args.repo` for its webhook, in an issue.
async fn webhook_ask(core: &Core, args: &serde_json::Value) -> Result<String> {
    let repo = args["repo"].as_str().unwrap_or("");
    let svc = kls_forge::service(core);
    let url = kls_forge::ingress::reconcile::ask(&svc, repo, "user").await?;
    Ok(format!("asked in {url}"))
}

async fn audit(
    core: &Core,
    who: &str,
    a: &kls_store::readiness::ReadinessAction,
    r: &Remedy,
    outcome: &str,
    error: Option<String>,
) {
    let draft = kls_store::audit::LedgerDraft {
        kind: "readiness.fix".into(),
        actor: who.into(),
        actor_kind: "user".into(),
        msg: format!("readiness fix {}: {outcome}", r.fix),
        subject: json!({ "id": a.id, "fingerprint": a.fingerprint, "machineKey": a.machine_key }),
        payload: json!({ "fix": r.fix, "args": r.args, "outcome": outcome, "error": error }),
        origin: "factory".into(),
        ..Default::default()
    };
    if let Err(e) = core.audit_record(draft).await {
        tracing::warn!("readiness audit: {e:#}");
    }
}

/// Runs remedy `index` of action `id` on the machine it is for, then checks
/// the action.
pub async fn run_fix(core: &Core, id: &str, index: usize, who: &str) -> Result<Fixed> {
    let store = core.store();
    let a = store
        .readiness_action(id)
        .await?
        .ok_or_else(|| anyhow!("no readiness action {id}"))?;
    if a.state != "open" {
        bail!("action {id} is {}", a.state);
    }
    let remedies: Vec<Remedy> = serde_json::from_str(&a.remedies_json)?;
    let r = remedies
        .get(index)
        .ok_or_else(|| anyhow!("action {id} has no remedy {index}"))?;
    let extra = extra(&r.fix);
    let main_fix = extra.is_some() || MAIN_FIXES.contains(&r.fix.as_str());
    if r.kind != "fix" || !(main_fix || kls_scan::fix::FIXES.contains(&r.fix.as_str())) {
        bail!("remedy {index} is not something Keleustes runs; run the command yourself");
    }
    kls_core::control::check(core, "readiness_fix", id, who).await?;

    if main_fix {
        let result = match (&extra, r.fix.as_str()) {
            (Some(f), _) => f(core.clone(), r.args.clone()).await,
            (None, "webhook_apply") => webhook_apply(core, &r.args).await,
            (None, "webhook_ask") => webhook_ask(core, &r.args).await,
            _ => propose_pr(core, &r.args, who).await,
        };
        audit(
            core,
            who,
            &a,
            r,
            if result.is_ok() { "ok" } else { "failed" },
            result.as_ref().err().map(|e| format!("{e:#}")),
        )
        .await;
        let output = result?;
        if extra.is_some() || r.fix == "webhook_apply" {
            let checked = complete(core, id, who).await?;
            return Ok(Fixed {
                output,
                machine_key: a.machine_key,
                checked,
            });
        }
        // The gap stays until someone acts; the next scan sees the pull
        // request or issue and says so on the action.
        let waiting = match r.fix.as_str() {
            "webhook_ask" => "waiting for an administrator to add the webhook",
            _ => "waiting for the pull request to merge",
        };
        return Ok(Fixed {
            output,
            machine_key: a.machine_key.clone(),
            checked: Checked::Blocked {
                action: a.clone(),
                problems: vec![waiting.into()],
            },
        });
    }

    if a.machine_key == machine_key().await {
        let result = apply(r).await;
        audit(
            core,
            who,
            &a,
            r,
            if result.is_ok() { "ok" } else { "failed" },
            result.as_ref().err().map(|e| format!("{e:#}")),
        )
        .await;
        let output = result?;
        let checked = complete(core, id, who).await?;
        return Ok(Fixed {
            output,
            machine_key: a.machine_key,
            checked,
        });
    }

    // Another machine: its reporter runs it.
    let host = store.readiness_host(&a.machine_key).await?;
    let name = host
        .as_ref()
        .map(|h| h.hostname.clone())
        .unwrap_or_else(|| a.machine_key.clone());
    if host.as_ref().is_none_or(|h| h.state != "live") {
        bail!("{name} is not reporting; run the command there");
    }
    let req = queue_request(
        core,
        &a.machine_key,
        &check_target(&a),
        Some(json!({ "fix": r.fix, "args": r.args })),
        id,
    )
    .await?;
    audit(core, who, &a, r, "queued", None).await;
    let Some(done) = wait_request(core, &req, REMOTE_WAIT).await? else {
        bail!(
            "{name} did not run the fix within {}s (offline, or its reporter does not own the machine)",
            REMOTE_WAIT.as_secs()
        );
    };
    if done.state == "failed" {
        audit(core, who, &a, r, "failed", Some(done.result.clone())).await;
        bail!("the fix failed on {name}: {}", done.result);
    }
    audit(core, who, &a, r, "ok", None).await;
    let checked = settle(core, id, who).await?;
    Ok(Fixed {
        output: done.result,
        machine_key: a.machine_key,
        checked,
    })
}
