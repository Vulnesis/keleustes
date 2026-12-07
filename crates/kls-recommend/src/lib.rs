//! `kls-recommend`: contextual git hooks (and the webhook workflows that
//! pair with them) for each repository, from what it is built with.
//!
//! Rules are YAML ([`rules`]): the built-in catalogue plus the files in
//! `<data>/library/recommendations/`. Each applies to a repository by its
//! context (package ecosystems, IaC, languages, test suites), checks the
//! hooks the repository already runs for the rule's event, and when none
//! covers it raises a readiness finding `recommend.<id>`:
//!
//! - *missing* when nothing runs on that event, *enhance* when a hook runs
//!   but not this check;
//! - the command is chosen from what is installed: Vulnesis first (and
//!   alone), else the ecosystem's own audit, else a fallback scanner, else
//!   a remedy to install Vulnesis;
//! - remedies: install the hook in this clone (`install_hook`), propose it
//!   to the repository in a pull request (`propose_pr`), or the tool's
//!   install commands.
//!
//! A rule can offer a workflow, agents or a skill instead ([`offer`]).
//!
//! Findings go through the readiness reconcile, so they open, refresh,
//! close when the hook appears and stay dismissed when dismissed.

pub mod checks;
pub mod eval;
pub mod library;
pub mod offer;
pub mod rules;
pub mod script;

use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Rule family prefix: findings are `recommend.<id>`.
pub const FAMILY: &str = "recommend";

/// Where user rules live under a data directory, unless `library.dir`
/// names another library folder ([`library::use_library`]).
pub fn rules_dir(data: &Path) -> PathBuf {
    data.join("library").join("recommendations")
}

/// Registers the recommender with the readiness rules. Rules are read
/// again on every evaluation, so an edited file applies at the next scan.
/// Every process that ingests reports calls this before its first ingest.
pub fn register(data: &Path) {
    let fallback = rules_dir(data);
    let load = move || rules::load(Some(&library::dir().unwrap_or_else(|| fallback.clone())));
    let offers = load.clone();
    kls_readiness::lookups::register(
        FAMILY,
        Arc::new(move |core| {
            let (rules, _) = offers();
            Box::pin(async move { Ok(serde_json::to_value(offer::state(&core, &rules).await?)?) })
        }),
    );
    kls_readiness::fix::register(
        offer::USE_TEMPLATE,
        Arc::new(|core, args| Box::pin(offer::use_template(core, args))),
    );
    kls_readiness::rules::register(
        FAMILY,
        Box::new(move |f, l, _o| {
            let (rules, problems) = load();
            for p in problems {
                tracing::warn!("recommendation rules: {p}");
            }
            let st = l
                .extra
                .get(FAMILY)
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            eval::evaluate(f, &rules, st.as_ref())
        }),
    );
}
