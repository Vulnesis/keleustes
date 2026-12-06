//! Recommendation rules in the library folder (docs/library.md):
//! `recommendations/<name>.yaml`, read as they are at every scan. The
//! library sync checks each file when it changes (a file that does not
//! parse is refused, with the reason on the Library screen), commits it
//! with the rest of the folder, and keeps `builtin/recommendations.yaml`,
//! a read-only copy of the built-in rules to copy from.

use crate::rules;
use anyhow::Result;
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
    library_fs::register_builtins(
        "recommend",
        Arc::new(|| {
            vec![(
                "recommendations.yaml".to_string(),
                rules::BUILTIN.to_string(),
            )]
        }),
    );
}

/// The rule files on disk: `(name, text)`.
fn on_disk(dir: &Path) -> Vec<(String, String)> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(String, String)> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let name = p.file_name()?.to_str()?.strip_suffix(".yaml")?.to_string();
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
        Ok(on_disk(&dir)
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

#[cfg(test)]
mod tests;
