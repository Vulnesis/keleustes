//! Local model brokers and the providers they serve (docs/local-llm.md).
//!
//! A broker is a node of kind `broker` (`kls-broker`). This module is the
//! Keleustes side of it:
//!
//! - [`status`]: the broker's live status frame, stored with per-minute
//!   metrics, and `broker.server.*` events when a server changes state;
//! - [`logs`]: every log line a broker ships, stored and scrubbed, with a
//!   closed table of rules that turns known lines into metric samples and
//!   audit facts (never raw text into the ledger), and usage lines into
//!   `llm_usage` and `usage_rows`;
//! - [`providers`]: the providers a person defines (a model card, a launch
//!   profile, a broker), started and stopped through host actions, and
//!   offered to belai hosts when dispatch is on;
//! - [`client`] and [`naming`]: Keleustes as a consumer, starting with a
//!   session title drawn from the first prompt.

pub mod advice;
pub mod bootstrap;
pub mod client;
pub mod idle;
pub mod local;
pub mod logs;
pub mod models;
pub mod naming;
pub mod power;
pub mod profile_files;
pub mod providers;
pub mod rollout;
pub mod search;
pub mod status;

pub mod kinds {
    pub const BROKER_STATUS: &str = "broker.status";
    pub const SERVER_READY: &str = "broker.server.ready";
    pub const SERVER_DEGRADED: &str = "broker.server.degraded";
    pub const SERVER_CRASHED: &str = "broker.server.crashed";
    pub const SERVER_STOPPED: &str = "broker.server.stopped";
    pub const SERVER_STARTING: &str = "broker.server.starting";
    pub const PROVIDER_SAVED: &str = "llm.provider.saved";
    pub const PROVIDER_DELETED: &str = "llm.provider.deleted";
    pub const PROVIDER_ENABLED: &str = "llm.provider.enabled";
    pub const PROVIDER_DISABLED: &str = "llm.provider.disabled";
    pub const PROVIDER_DISPATCH: &str = "llm.provider.dispatch";
    /// A provider's "unload when idle" limit changed.
    pub const PROVIDER_IDLE_LIMIT: &str = "llm.provider.idle_limit";
    /// A provider was turned off because its server sat idle past its limit.
    pub const PROVIDER_IDLE_UNLOADED: &str = "llm.provider.idle_unloaded";
    /// One model was unloaded to make room for another.
    pub const PROVIDER_SWAPPED: &str = "llm.provider.swapped";
    pub const CARD_SAVED: &str = "llm.card.saved";
    pub const PROFILE_SAVED: &str = "llm.profile.saved";
    /// A changed profile did not get a server ready; the last one that did is
    /// used again.
    pub const PROFILE_FAILED: &str = "llm.profile.failed";
    /// A changed profile waits for the server's next start.
    pub const PROFILE_NOT_SENT: &str = "llm.profile.not_sent";
    pub const TITLE_SUGGESTED: &str = "llm.title.suggested";
}

/// Settings keys (`llm.*`).
pub mod settings {
    pub const DEFAULT_PROVIDER: &str = "llm.default_provider";
    pub const NAMING_ENABLED: &str = "llm.naming.enabled";
    pub const NAMING_PROVIDER: &str = "llm.naming.provider";
    pub const LOG_RETENTION_DAYS: &str = "llm.log_retention_days";
    pub const METRICS_RETENTION_DAYS: &str = "llm.metrics_retention_days";
}

pub const DEFAULT_LOG_RETENTION_DAYS: i64 = 14;
pub const DEFAULT_METRICS_RETENTION_DAYS: i64 = 30;
