//! `keleustes hook`: what the git hooks Keleustes generates call, so a hook
//! run becomes a factory event (`githook.<event>`) that workflows can
//! trigger on, keyed by the repository's forge slug like forge events.

use anyhow::Result;
use clap::Subcommand;
use kls_core::Core;
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;

use crate::ax::{Code, Ctx, Done, fail};

#[derive(Subcommand)]
pub enum HookCmd {
    /// Record that a git hook ran: emits `githook.<event>` with the
    /// repository's forge slug as `repo`. Generated hook scripts call this
    /// when keleustes is on PATH.
    Emit {
        /// The git hook event (pre-commit, pre-push, ...).
        event: String,
        /// The repository (any directory in its working tree).
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// The recommendation rule the hook came from.
        #[arg(long)]
        rule: Option<String>,
        /// The hook's exit status (0 passed).
        #[arg(long, default_value_t = 0)]
        status: i32,
    },
}

impl HookCmd {
    pub fn kind(&self) -> &'static str {
        match self {
            HookCmd::Emit { .. } => "hook.emit",
        }
    }
}

/// The repository key forge events use: `owner/repo` on github.com,
/// `host/owner/repo` elsewhere; "" when no remote is on a forge.
pub fn repo_key(host: &str, owner: &str, repo: &str) -> String {
    if owner.is_empty() || repo.is_empty() {
        String::new()
    } else if host == "github.com" {
        format!("{owner}/{repo}")
    } else {
        format!("{host}/{owner}/{repo}")
    }
}

async fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let Some(g) = kls_scan::git::program() else {
        return String::new();
    };
    kls_scan::exec::run(&g, args, Some(dir), Duration::from_secs(5))
        .await
        .filter(|o| o.ok)
        .map(|o| o.stdout.trim().to_string())
        .unwrap_or_default()
}

pub async fn run(core: &Core, cmd: &HookCmd, ctx: &Ctx) -> Result<Done> {
    let HookCmd::Emit {
        event,
        repo,
        rule,
        status,
    } = cmd;
    if !kls_scan::context::hooks::EVENTS.contains(&event.as_str()) {
        return Err(fail(
            Code::UsageError,
            format!("{event:?} is not a git hook event"),
        ));
    }
    let top = git(repo, &["rev-parse", "--show-toplevel"]).await;
    if top.is_empty() {
        return Err(fail(
            Code::NotFound,
            format!("{} is not in a git repository", repo.display()),
        ));
    }
    let top = PathBuf::from(top);
    let url = git(&top, &["remote", "get-url", "origin"]).await;
    let r = kls_scan::git::remote("origin", &url);
    let key = repo_key(&r.host, &r.owner, &r.repo);
    let data = json!({
        "repo": key,
        "path": kls_scan::machine::home_rel(&top),
        "event": event,
        "rule": rule,
        "status": status,
        "passed": *status == 0,
        "branch": git(&top, &["branch", "--show-current"]).await,
        "head": git(&top, &["rev-parse", "HEAD"]).await,
    });
    let kind = format!("githook.{event}");
    let subject = if key.is_empty() {
        kls_scan::machine::home_rel(&top)
    } else {
        key.clone()
    };
    core.emit(&kind, &subject, &data).await?;
    ctx.out(format!("{kind} {subject}"));
    Ok(Done::data(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_match_forge_events() {
        assert_eq!(repo_key("github.com", "acme", "app"), "acme/app");
        assert_eq!(repo_key("gitlab.com", "acme", "app"), "gitlab.com/acme/app");
        assert_eq!(repo_key("", "", ""), "");
    }
}
