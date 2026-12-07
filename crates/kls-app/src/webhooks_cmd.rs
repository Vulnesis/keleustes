//! `keleustes webhooks`: what a forge needs to tell Keleustes about a
//! repository's changes (docs/webhooks.md).

use anyhow::{Result, bail};
use clap::Args;
use clap::Subcommand;
use kls_core::Core;
use kls_forge::ingress::Hook;
use kls_forge::ingress::reconcile::{self, Action, Step};
use serde_json::json;

use crate::ax::{Ctx, Done};

#[derive(Args)]
#[group(required = true, multiple = false)]
pub struct Which {
    /// owner/name, or host/owner/name off github.com. Repeatable.
    #[arg(long)]
    repo: Vec<String>,
    /// Every managed repository.
    #[arg(long)]
    all: bool,
}

#[derive(Subcommand)]
pub enum WebhooksCmd {
    /// A repository's webhook settings, to enter on the forge by hand.
    Show {
        /// owner/name, or host/owner/name off github.com.
        repo: String,
        /// Print the secret too (recorded in the audit ledger).
        #[arg(long)]
        secret: bool,
    },
    /// What apply would change on the forge. Changes nothing.
    Plan {
        #[command(flatten)]
        which: Which,
    },
    /// Add each repository's webhook, or correct the one it has.
    Apply {
        #[command(flatten)]
        which: Which,
        /// Take over a webhook with the same path at another address. It may
        /// belong to someone else's Keleustes, which then gets no deliveries.
        #[arg(long)]
        adopt: bool,
    },
    /// Each webhook's state, and when its last delivery arrived.
    Status {
        #[command(flatten)]
        which: Which,
    },
    /// Open an issue that asks an administrator to add the webhook. It holds
    /// neither the secret nor your address.
    Ask {
        /// owner/name, or host/owner/name off github.com.
        repo: String,
    },
    /// Delete the webhook Keleustes added. Others are left alone.
    Remove {
        #[command(flatten)]
        which: Which,
    },
}

impl WebhooksCmd {
    pub fn kind(&self) -> &'static str {
        match self {
            WebhooksCmd::Show { .. } => "webhooks.show",
            WebhooksCmd::Plan { .. } => "webhooks.plan",
            WebhooksCmd::Apply { .. } => "webhooks.apply",
            WebhooksCmd::Status { .. } => "webhooks.status",
            WebhooksCmd::Ask { .. } => "webhooks.ask",
            WebhooksCmd::Remove { .. } => "webhooks.remove",
        }
    }

    pub fn mutating(&self) -> bool {
        use WebhooksCmd::*;
        matches!(self, Apply { .. } | Ask { .. } | Remove { .. })
    }
}

fn check(repo: &str) -> Result<()> {
    if !kls_forge::valid_key(repo) {
        bail!("{repo:?} is not a repository (owner/name, or host/owner/name)");
    }
    Ok(())
}

async fn repos(core: &Core, w: &Which) -> Result<Vec<String>> {
    if !w.all {
        w.repo.iter().try_for_each(|r| check(r))?;
        return Ok(w.repo.clone());
    }
    let all = core.store().gh_managed_repos().await?;
    if all.is_empty() {
        bail!("no managed repositories");
    }
    Ok(all.into_iter().map(|r| r.full_name).collect())
}

/// One line for a step; `done` when it was carried out.
fn line(s: &Step, done: bool) -> String {
    let what = match &s.action {
        Action::Add if done => "added".into(),
        Action::Add => "add".into(),
        Action::Update { why, .. } => {
            let verb = if done { "updated" } else { "update" };
            format!("{verb}: it {}", why.join(", "))
        }
        Action::Nothing { .. } => "in step".into(),
        Action::Elsewhere { url, .. } => {
            format!("left alone: a webhook delivers to {url} (apply --adopt takes it over)")
        }
        Action::Blocked { why, .. } => format!("not possible: {why}"),
    };
    format!("{}  {what}", s.repo)
}

/// The steps as the result; an error when none was possible.
fn finish(steps: Vec<Step>) -> Result<Done> {
    if let [s] = steps.as_slice()
        && let Action::Blocked { why, .. } = &s.action
    {
        bail!("{why}");
    }
    let blocked: Vec<String> = steps
        .iter()
        .filter_map(|s| match &s.action {
            Action::Blocked { why, .. } => Some(format!("{}: {why}", s.repo)),
            _ => None,
        })
        .collect();
    if blocked.len() == steps.len() {
        bail!("{}", blocked.join("\n"));
    }
    let mut done = Done::data(json!({ "repos": steps }));
    done.warnings = blocked;
    Ok(done)
}

pub async fn run(core: &Core, cmd: &WebhooksCmd, ctx: &Ctx) -> Result<Done> {
    match cmd {
        WebhooksCmd::Show { repo, secret } => {
            check(repo)?;
            let h = Hook::of(&kls_forge::service(core), repo).await?;
            let value = match secret {
                true => Some(h.reveal(core, "cli").await?),
                false => None,
            };
            ctx.out(format!("Add at       {}", h.settings_url));
            ctx.out(format!("Payload URL  {}", h.url));
            ctx.out("Content type application/json".to_string());
            ctx.out(match &value {
                Some(v) => format!("Secret       {}", v.as_str()),
                None => "Secret       (add --secret to print it)".to_string(),
            });
            if h.url.starts_with("https:") {
                let check = if h.verify_tls { "on" } else { "off" };
                ctx.out(format!("SSL check    {check}"));
            }
            ctx.out(format!("Events       {}", h.events.join(", ")));
            if !h.on {
                ctx.out("Deliveries are off: keleustes config ingress.webhooks on".to_string());
            }
            let mut data = json!(h);
            if let Some(v) = value {
                data["secret"] = json!(v.as_str());
            }
            Ok(Done::data(data))
        }
        WebhooksCmd::Plan { which } => {
            let svc = kls_forge::service(core);
            let mut steps = Vec::new();
            for r in repos(core, which).await? {
                let s = reconcile::plan(&svc, &r, "cli").await;
                ctx.out(line(&s, false));
                steps.push(s);
            }
            finish(steps)
        }
        WebhooksCmd::Apply { which, adopt } => {
            let svc = kls_forge::service(core);
            let mut steps = Vec::new();
            for r in repos(core, which).await? {
                let s = reconcile::apply(&svc, &r, *adopt, "cli").await;
                ctx.out(line(&s, true));
                steps.push(s);
            }
            finish(steps)
        }
        WebhooksCmd::Status { which } => {
            let svc = kls_forge::service(core);
            let mut out = Vec::new();
            for r in repos(core, which).await? {
                let s = reconcile::plan(&svc, &r, "cli").await;
                let at = reconcile::last_taken(core, &r).await?;
                let state = match &s.action {
                    Action::Add => format!("{}  no webhook", s.repo),
                    Action::Update { why, .. } => {
                        format!("{}  out of step: it {}", s.repo, why.join(", "))
                    }
                    _ => line(&s, false),
                };
                ctx.out(state);
                ctx.out(match at {
                    Some(ms) => format!("  last delivery {}", crate::route_cmd::ago(ms)),
                    None => "  no delivery on record".to_string(),
                });
                if !s.forge_says.is_empty() {
                    ctx.out(format!("  the forge says: {}", s.forge_says));
                }
                let mut v = json!(s);
                v["lastDeliveryAt"] = json!(at);
                out.push(v);
            }
            Ok(Done::data(json!({ "repos": out })))
        }
        WebhooksCmd::Ask { repo } => {
            check(repo)?;
            let url = reconcile::ask(&kls_forge::service(core), repo, "cli").await?;
            ctx.out(format!("Asked in {url}"));
            ctx.out(format!(
                "Send the administrator privately: keleustes webhooks show {repo} --secret"
            ));
            Ok(Done::data(json!({ "repo": repo, "issue": url })))
        }
        WebhooksCmd::Remove { which } => {
            let svc = kls_forge::service(core);
            let (mut out, mut failed) = (Vec::new(), Vec::new());
            for r in repos(core, which).await? {
                match reconcile::remove(&svc, &r, "cli").await {
                    Ok(removed) => {
                        let what = if removed {
                            "removed"
                        } else {
                            "had none of ours"
                        };
                        ctx.out(format!("{r}  {what}"));
                        out.push(json!({ "repo": r, "removed": removed }));
                    }
                    Err(e) => {
                        ctx.out(format!("{r}  not removed: {e:#}"));
                        failed.push(format!("{r}: {e:#}"));
                    }
                }
            }
            if out.is_empty() {
                bail!("{}", failed.join("\n"));
            }
            let mut done = Done::data(json!({ "repos": out }));
            done.warnings = failed;
            Ok(done)
        }
    }
}
