//! Recommendation rules in the library folder (docs/library.md):
//! `recommendations/<name>.yaml`. Scans use an in-memory copy of the
//! built-in rules with the accepted files merged in, swapped whole when a
//! file that passes its checks changes. A broken file is refused with the
//! reason on the Library screen, and its last working version stays in use.
//! `builtin/recommendations/` holds read-only copies of the built-in rules
//! to copy from.

use crate::rules::{self, Rule};
use anyhow::Result;
use kls_core::Core;
use kls_core::library_fs::{self, FileKind};
use std::path::Path;
use std::sync::{Arc, LazyLock, RwLock};

pub const KIND: &str = "recommendation";
pub const DIR: &str = "recommendations";

/// The rules in use: the built-in ones until [`use_library`].
static IN_USE: LazyLock<RwLock<Arc<Vec<Rule>>>> =
    LazyLock::new(|| RwLock::new(Arc::new(rules::merge(&[]).0)));

/// The rules in use now.
pub fn in_use() -> Arc<Vec<Rule>> {
    IN_USE.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Adds the kinds this process runs from (these rules, readiness rules, model
/// advice, launch profiles) and the shipped files to the library sync, then puts the accepted
/// files in use. Called once the data directory is open, before the first
/// scan.
pub async fn use_library(core: &Core) {
    library_fs::register(Arc::new(Rules));
    kls_readiness::overrides::register();
    kls_core::llm::advice::register();
    kls_core::llm::profile_files::register();
    library_fs::register_builtins(
        "shipped",
        Arc::new(|| {
            kls_builtin::FILES
                .iter()
                .map(|(p, t)| (p.to_string(), t.to_string()))
                .collect()
        }),
    );
    if let Err(e) = kls_core::llm::providers::ensure_seed_profiles(core).await {
        tracing::warn!("built-in launch profiles: {e:#}");
    }
    if let Err(e) = library_fs::load(core).await {
        tracing::warn!("loading the library files in force: {e:#}");
    }
}

struct Rules;

#[async_trait::async_trait]
impl FileKind for Rules {
    fn kind(&self) -> &'static str {
        KIND
    }
    fn dir(&self) -> &'static str {
        DIR
    }
    fn ext(&self) -> &'static str {
        "yaml"
    }
    fn file_only(&self) -> bool {
        true
    }

    async fn check(
        &self,
        _core: &Core,
        _name: &str,
        text: &str,
        _known_id: Option<&str>,
    ) -> Result<()> {
        rules::parse(text).map(|_| ())
    }

    fn activate(&self, files: &[(String, String)]) -> Result<()> {
        let (rules, problems) = rules::merge(files);
        // Accepted by an older Keleustes, refused by this one.
        for p in problems {
            tracing::warn!("recommendation rules: {p}");
        }
        *IN_USE.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(rules);
        Ok(())
    }

    /// Scans used to read `.yml` files too; the library keeps `.yaml`.
    fn prepare(&self, dir: &Path) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let from = e.path();
            let to = from.with_extension("yaml");
            if from.extension().is_some_and(|x| x == "yml")
                && !to.exists()
                && let Err(e) = std::fs::rename(&from, &to)
            {
                tracing::warn!("renaming {} to .yaml: {e}", from.display());
            }
        }
    }
}

#[cfg(test)]
mod tests;
