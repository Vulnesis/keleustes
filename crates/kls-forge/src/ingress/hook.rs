//! The webhook a repository should have on its forge.

use super::{Config, hook_path, secret};
use crate::forge::{Connection, Dialect, guard};
use crate::service::Service;
use anyhow::{Result, bail};
use kls_core::Core;
use serde::Serialize;
use serde_json::json;
use zeroize::Zeroizing;

/// The forge's names of the events the poller has something to read for.
pub fn events(d: Dialect) -> &'static [&'static str] {
    match d {
        Dialect::GitHub => &[
            "push",
            "pull_request",
            "pull_request_review",
            "issues",
            "issue_comment",
            "workflow_run",
            "check_suite",
            "release",
            "registry_package",
            "deployment_status",
            "dependabot_alert",
            "code_scanning_alert",
            "secret_scanning_alert",
        ],
        Dialect::GitLab => &[
            "push_events",
            "merge_requests_events",
            "issues_events",
            "note_events",
            "pipeline_events",
            "releases_events",
            "deployment_events",
        ],
        Dialect::Gitea => &[
            "push",
            "pull_request",
            "pull_request_sync",
            "pull_request_comment",
            "pull_request_review",
            "issues",
            "issue_comment",
            "release",
            "package",
        ],
    }
}

/// Everything but the secret.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hook {
    pub repo: String,
    /// The forge page that adds a webhook.
    pub settings_url: String,
    pub url: String,
    pub verify_tls: bool,
    pub events: Vec<String>,
    /// Whether Keleustes takes deliveries now.
    pub on: bool,
    #[serde(skip)]
    pub(super) path: String,
    #[serde(skip)]
    pub(super) conn: Connection,
    #[serde(skip)]
    generation: i64,
}

impl Hook {
    /// The hook of the managed repository `key`.
    pub async fn of(svc: &Service, key: &str) -> Result<Self> {
        let core = svc.core();
        let Some(repo) = core
            .store()
            .gh_managed_repos()
            .await?
            .into_iter()
            .find(|r| r.full_name.eq_ignore_ascii_case(key))
        else {
            bail!("{key} is not a managed repository, so its deliveries would be refused");
        };
        let key = repo.full_name;
        let conn = svc.connection_of(&key).await?;
        let cfg = Config::load(core).await?;
        let Some(public) = &cfg.public else {
            bail!(
                "no public address: keleustes config ingress.public_base http://<your ip>:<port> \
                 (docs/webhooks.md)"
            );
        };
        if conn.dialect() == Dialect::GitLab && !cfg.encrypted() {
            bail!(
                "GitLab sends its secret in a header, so ingress.public_base must be https \
                 (docs/webhooks.md)"
            );
        }
        let path = hook_path(&conn, &key);
        let page = match conn.dialect() {
            Dialect::GitHub => "settings/hooks/new",
            Dialect::GitLab => "-/hooks",
            Dialect::Gitea => "settings/hooks",
        };
        Ok(Self {
            settings_url: format!("{}/{}/{page}", conn.web_base(), conn.forge_name(&key)),
            url: public.url(&path),
            verify_tls: cfg.tls != super::Tls::Insecure,
            events: events(conn.dialect())
                .iter()
                .map(|s| s.to_string())
                .collect(),
            on: cfg.on,
            repo: key,
            path,
            conn,
            generation: cfg.generation,
        })
    }

    pub(super) async fn secret(&self, core: &Core) -> Result<Zeroizing<String>> {
        Ok(secret::derive(
            &secret::master(core).await?,
            &self.path,
            self.generation,
        ))
    }

    /// The secret, for a person to enter on the forge. Audited.
    pub async fn reveal(&self, core: &Core, caller: &str) -> Result<Zeroizing<String>> {
        let s = self.secret(core).await?;
        guard::audit(
            core,
            caller,
            "webhook.reveal_secret",
            &self.repo,
            &self.conn.id,
            "ok",
            json!({ "generation": self.generation }),
        )
        .await;
        Ok(s)
    }
}
