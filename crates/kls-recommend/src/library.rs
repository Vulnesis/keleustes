//! Recommendation rules and the checks they run in the library folder
//! (docs/library.md): `recommendations/<name>.yaml` and
//! `git-hooks/<name>.sh`, read as they are at every scan. The
//! library sync checks each file when it changes (a file that does not
//! parse is refused, with the reason on the Library screen), commits it
//! with the rest of the folder, and keeps `builtin/recommendations.yaml`
//! and `builtin/git-hooks/`, read-only copies of the built-ins to copy
//! from.

use crate::{checks, rules};
use anyhow::{Result, bail};
use kls_core::Core;
use kls_core::library_fs::{self, FileKind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

pub const KIND: &str = "recommendation";
pub const DIR: &str = "recommendations";

/// The folder the rules are read from: `<data>/library/recommendations`
/// until [`use_library`] names the library folder in use.
static RULES_DIR: RwLock<Option<PathBuf>> = RwLock::new(None);

pub(crate) fn set_dir(dir: PathBuf) {
    *RULES_DIR.write().unwrap_or_else(|e| e.into_inner()) = Some(dir);
}

pub(crate) fn dir() -> Option<PathBuf> {
    RULES_DIR.read().ok().and_then(|d| d.clone())
}

/// Reads rules from the library folder in use (`library.dir`) and adds
/// them to the library sync. Called once the data directory is open.
pub async fn use_library(core: &Core) {
    set_dir(library_fs::root(core).await.join(DIR));
    library_fs::register(Arc::new(Rules));
    library_fs::register(Arc::new(Checks));
    library_fs::register_builtins(
        "recommend",
        Arc::new(|| {
            let mut v = vec![(
                "recommendations.yaml".to_string(),
                rules::BUILTIN.to_string(),
            )];
            for (n, t) in checks::BUILTIN {
                v.push((format!("{}/{n}.sh", checks::DIR), (*t).to_string()));
            }
            v
        }),
    );
}

/// The `.<ext>` files on disk: `(name, text)`.
fn on_disk(dir: &Path, ext: &str) -> Vec<(String, String)> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(String, String)> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let name = p
                .file_name()?
                .to_str()?
                .strip_suffix(ext)?
                .strip_suffix('.')?
                .to_string();
            if name.is_empty() || name.starts_with('.') {
                return None;
            }
            Some((name.replace('+', ":"), std::fs::read_to_string(&p).ok()?))
        })
        .collect();
    out.sort();
    out
}

/// The folder is the store: an item is a file, its id its name.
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

    async fn held(&self, core: &Core) -> Result<Vec<(String, String, String)>> {
        let dir = library_fs::root(core).await.join(DIR);
        Ok(on_disk(&dir, self.ext())
            .into_iter()
            .map(|(n, t)| (n.clone(), n, t))
            .collect())
    }

    async fn apply(
        &self,
        _core: &Core,
        name: &str,
        text: &str,
        _known_id: Option<&str>,
    ) -> Result<String> {
        rules::parse(text)?;
        Ok(name.to_string())
    }

    async fn remove(&self, _core: &Core, _id: &str) -> Result<bool> {
        Ok(true)
    }

    fn touches(&self, _event_kind: &str) -> bool {
        false
    }
}

/// Checks, the same way.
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

    async fn held(&self, core: &Core) -> Result<Vec<(String, String, String)>> {
        let dir = library_fs::root(core).await.join(checks::DIR);
        Ok(on_disk(&dir, self.ext())
            .into_iter()
            .map(|(n, t)| (n.clone(), n, t))
            .collect())
    }

    async fn apply(
        &self,
        _core: &Core,
        name: &str,
        text: &str,
        _known_id: Option<&str>,
    ) -> Result<String> {
        checks::check(name, text)?;
        if let Some(e) = syntax_error(text) {
            bail!("check {name}: {e}");
        }
        Ok(name.to_string())
    }

    async fn remove(&self, _core: &Core, _id: &str) -> Result<bool> {
        Ok(true)
    }

    fn touches(&self, _event_kind: &str) -> bool {
        false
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
