//! `keleustes webhooks`: what a forge needs to tell Keleustes about a
//! repository's changes (docs/webhooks.md).

use anyhow::{Result, bail};
use clap::Subcommand;
use kls_core::Core;
use kls_forge::ingress::Hook;
use serde_json::json;

use crate::ax::{Ctx, Done};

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
}

impl WebhooksCmd {
    pub fn kind(&self) -> &'static str {
        match self {
            WebhooksCmd::Show { .. } => "webhooks.show",
        }
    }

    pub fn mutating(&self) -> bool {
        false
    }
}

pub async fn run(core: &Core, cmd: &WebhooksCmd, ctx: &Ctx) -> Result<Done> {
    match cmd {
        WebhooksCmd::Show { repo, secret } => {
            if !kls_forge::valid_key(repo) {
                bail!("{repo:?} is not a repository (owner/name, or host/owner/name)");
            }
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
    }
}
