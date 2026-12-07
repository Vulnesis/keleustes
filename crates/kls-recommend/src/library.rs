//! Recommendation rules and the checks they run in the library folder
//! (docs/library.md): `recommendations/<name>.yaml` and
//! `git-hooks/<name>.sh`. Scans use an in-memory copy of the built-in rules
//! with the accepted files merged in, swapped whole when a file that passes
//! its checks changes. A broken file is refused with the reason on the
//! Library screen, and its last working version stays in use.
//! `builtin/recommendations/` and `builtin/git-hooks/` hold read-only copies
//! of the built-ins to copy from.

use crate::checks;
use crate::rules::{self, Rule};
use anyhow::{Result, bail};
use kls_core::Core;
use kls_core::library_fs::{self, FileKind};
use std::path::Path;
use std::sync::{Arc, LazyLock, RwLock};

pub const KIND: &str = "recommendation";
pub const DIR: &str = "recommendations";

/// The accepted files (`(name, text)`) and the rules they make.
struct InUse {
    rules: Vec<(String, String)>,
    checks: Vec<(String, String)>,
    merged: Arc<Vec<Rule>>,
}

impl InUse {
    fn new(rules: Vec<(String, String)>, checks: Vec<(String, String)>) -> Self {
        let (merged, problems) = rules::merge(&rules, &checks);
        // Accepted by an older Keleustes and refused by this one, or a rule
        // whose check was deleted.
        for p in problems {
            tracing::warn!("recommendation rules: {p}");
        }
        Self {
            rules,
            checks,
            merged: Arc::new(merged),
        }
    }
}

/// The rules in use: the built-in ones until [`use_library`].
static IN_USE: LazyLock<RwLock<InUse>> =
    LazyLock::new(|| RwLock::new(InUse::new(Vec::new(), Vec::new())));

/// The rules in use now.
pub fn in_use() -> Arc<Vec<Rule>> {
    let now = IN_USE.read().unwrap_or_else(|e| e.into_inner());
    now.merged.clone()
}

/// Adds the kinds this process runs from (these rules and their checks,
/// readiness rules, model advice, launch profiles) and the shipped files to
/// the library sync, then puts the accepted files in use. Called once the
/// data directory is open, before the first scan.
pub async fn use_library(core: &Core) {
    // Checks first: a rule is refused when its check does not exist.
    library_fs::register(Arc::new(Checks));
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
        core: &Core,
        _name: &str,
        text: &str,
        _known_id: Option<&str>,
    ) -> Result<()> {
        let own = library_fs::accepted_files(core, checks::KIND).await?;
        for mut r in rules::parse(text)? {
            r.read_check(&own)?;
        }
        Ok(())
    }

    fn activate(&self, files: &[(String, String)]) -> Result<()> {
        let mut now = IN_USE.write().unwrap_or_else(|e| e.into_inner());
        *now = InUse::new(files.to_vec(), std::mem::take(&mut now.checks));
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

struct Checks;

#[async_trait::async_trait]
impl FileKind for Checks {
    fn kind(&self) -> &'static str {
        checks::KIND
    }
    fn dir(&self) -> &'static str {
        checks::DIR
    }
    fn ext(&self) -> &'static str {
        "sh"
    }
    fn file_only(&self) -> bool {
        true
    }

    async fn check(
        &self,
        _core: &Core,
        name: &str,
        text: &str,
        _known_id: Option<&str>,
    ) -> Result<()> {
        checks::check(name, text)?;
        if let Some(e) = syntax_error(text) {
            bail!("check {name}: {e}");
        }
        Ok(())
    }

    fn activate(&self, files: &[(String, String)]) -> Result<()> {
        let mut now = IN_USE.write().unwrap_or_else(|e| e.into_inner());
        *now = InUse::new(std::mem::take(&mut now.rules), files.to_vec());
        Ok(())
    }
}

/// What `sh -n` says about a check, which reads it without running it.
/// `None` when it parses or there is no `sh` here.
fn syntax_error(text: &str) -> Option<String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut c = Command::new("sh")
        .args(["-n", "-s"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    // A shell that stops reading at the error closes the pipe early.
    let _ = c.stdin.take()?.write_all(text.as_bytes());
    let out = c.wait_with_output().ok()?;
    if out.status.success() {
        return None;
    }
    let e = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Some(if e.is_empty() {
        "sh cannot parse it".into()
    } else {
        e
    })
}

#[cfg(test)]
mod tests;
