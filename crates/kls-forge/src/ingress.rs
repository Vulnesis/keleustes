//! Webhook ingress (docs/webhooks.md): a forge tells Keleustes a repository
//! changed, and the poller reads that repository at once.
//!
//! A delivery is a signed wake-up and nothing more. Its body is hashed for
//! the signature and dropped, never parsed: what changed is read back from
//! the forge by the same pass the timer runs ([`crate::poller`]). One set of
//! cursors decides what is new, so an event is emitted once whichever route
//! noticed it, and a captured delivery sent again can only cause a read.
//!
//! - [`address`]: the path a repository's hook delivers to, from its key.
//! - [`secret`]: the secret of a path, derived from one sealed master key.
//! - [`choice`]: the events it asks for.
//! - [`hook`]: the webhook a repository should have on its forge.
//! - [`reconcile`]: adds it there, or edits it when it drifted.
//! - [`server`]: the listener.

pub mod address;
pub mod choice;
pub mod hook;
pub mod reconcile;
pub mod secret;
pub mod server;
#[cfg(test)]
mod tests;

pub use address::{PublicBase, hook_path, repo_at};
pub use hook::Hook;
pub use server::{Receiver, start};

use anyhow::{Context, Result, bail};
use kls_core::Core;
use kls_core::github::settings;
use std::time::Duration;

/// Caller tag of a delivery (automation: refused while the factory is
/// stopped).
pub const CALLER: &str = "webhook";

/// How long the poller waits after a delivery before it reads.
pub const SETTLE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tls {
    Http,
    /// HTTPS the forge is told not to verify.
    Insecure,
    Cert,
}

/// The `ingress.*` settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub on: bool,
    pub listen: String,
    pub public: Option<PublicBase>,
    pub tls: Tls,
    pub cert_file: String,
    pub key_file: String,
    pub generation: i64,
}

impl Config {
    pub async fn load(core: &Core) -> Result<Self> {
        let get = async |k: &str| -> Result<String> {
            Ok(core
                .store()
                .setting(k)
                .await?
                .unwrap_or_default()
                .trim()
                .to_string())
        };
        let listen = get(settings::INGRESS_LISTEN).await?;
        let public = get(settings::INGRESS_PUBLIC).await?;
        Ok(Self {
            on: get(settings::INGRESS).await? == "on",
            listen: if listen.is_empty() {
                kls_core::github::DEFAULT_INGRESS_LISTEN.into()
            } else {
                listen
            },
            public: if public.is_empty() {
                None
            } else {
                Some(PublicBase::parse(&public).context(settings::INGRESS_PUBLIC)?)
            },
            tls: match get(settings::INGRESS_TLS).await?.as_str() {
                "" | "http" => Tls::Http,
                "insecure_ssl" => Tls::Insecure,
                "cert" => Tls::Cert,
                other => bail!("{}: unknown mode {other:?}", settings::INGRESS_TLS),
            },
            cert_file: get(settings::INGRESS_CERT).await?,
            key_file: get(settings::INGRESS_KEY).await?,
            generation: get(settings::INGRESS_GENERATION)
                .await?
                .parse()
                .unwrap_or(1)
                .max(1),
        })
    }

    /// The settings when deliveries are on, `None` when they are off (the
    /// rest may then be unfinished).
    pub async fn wanted(core: &Core) -> Result<Option<Self>> {
        let on = core.store().setting(settings::INGRESS).await?;
        if on.is_none_or(|v| v.trim() != "on") {
            return Ok(None);
        }
        Self::load(core).await.map(Some)
    }

    /// Whether a forge reaches this listener over HTTPS.
    pub fn encrypted(&self) -> bool {
        self.public.as_ref().is_some_and(PublicBase::https)
    }
}
