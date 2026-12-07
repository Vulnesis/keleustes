//! The coding harnesses on a machine (Claude Code, Codex, opencode, ...),
//! which agents and skills each has, and the `install_library` fix that
//! adds one where the harness looks for it.
//!
//! The folders are belai's (`internal/harness/harnesses.json`), cut down to
//! agents and skills and pinned by hash. Only names are read: an agent's
//! file name and a skill's folder name.

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use crate::pb;

static TABLE: &str = include_str!("harnesses.json");

/// Names kept per harness and kind.
const MAX_NAMES: usize = 200;
const MAX_FILE: usize = 256 * 1024;

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Dirs {
    /// Under the home folder ("~/.claude/agents"), first preferred.
    pub user: Vec<String>,
    /// Under a repository.
    pub project: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Harness {
    pub id: String,
    pub name: String,
    /// Paths whose presence means the harness is used here.
    detect: Vec<String>,
    /// One Markdown file per agent.
    #[serde(default)]
    pub agent: Option<Dirs>,
    /// One folder with a SKILL.md per skill.
    #[serde(default)]
    pub skill: Option<Dirs>,
}

impl Harness {
    pub fn dirs(&self, kind: &str) -> Option<&Dirs> {
        match kind {
            "agent" => self.agent.as_ref(),
            "skill" => self.skill.as_ref(),
            _ => None,
        }
    }
}

pub fn all() -> &'static [Harness] {
    #[derive(Deserialize)]
    struct File {
        harnesses: Vec<Harness>,
    }
    static T: OnceLock<Vec<Harness>> = OnceLock::new();
    T.get_or_init(|| {
        serde_json::from_str::<File>(TABLE)
            .expect("harnesses.json")
            .harnesses
    })
}

pub fn by_id(id: &str) -> Option<&'static Harness> {
    all().iter().find(|h| h.id == id)
}

fn under(home: &Path, p: &str) -> PathBuf {
    home.join(p.trim_start_matches("~/"))
}

/// The harnesses used by the person whose home is `home`.
pub fn read(home: &Path) -> Vec<pb::ReadinessHarness> {
    all()
        .iter()
        .filter(|h| h.detect.iter().any(|d| under(home, d).exists()))
        .map(|h| pb::ReadinessHarness {
            id: h.id.clone(),
            agents: names(home, h, "agent"),
            skills: names(home, h, "skill"),
        })
        .collect()
}

fn names(home: &Path, h: &Harness, kind: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    for d in h.dirs(kind).map(|d| d.user.as_slice()).unwrap_or(&[]) {
        let Ok(rd) = std::fs::read_dir(under(home, d)) else {
            continue;
        };
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if kind == "skill" {
                if e.path().join("SKILL.md").is_file() {
                    out.insert(n);
                }
            } else if let Some(n) = n.strip_suffix(".md") {
                out.insert(n.to_string());
            }
        }
    }
    out.into_iter().take(MAX_NAMES).collect()
}

/// A file or folder name this fix writes.
pub fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 64
        && !n.starts_with('-')
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Adds agents and skills to a harness: `harness`, `files` (`kind`, `name`
/// and base64 `content` each), and `repo` to add them to one repository
/// instead of the whole account. A file that is there with other text is
/// somebody's own, so it is refused, before anything is written.
pub fn install(a: &Value) -> Result<String> {
    let home = crate::machine::home().ok_or_else(|| anyhow!("no home folder"))?;
    install_in(&home, a)
}

fn install_in(home: &Path, a: &Value) -> Result<String> {
    let id = a["harness"].as_str().unwrap_or("");
    let h = by_id(id).ok_or_else(|| anyhow!("{id:?} is not a harness Keleustes knows"))?;
    let repo = match a["repo"].as_str().filter(|r| !r.is_empty()) {
        Some(r) => {
            let p = crate::machine::expand(r);
            if !crate::walk::is_repo(&p) {
                bail!("{r} is not a git repository");
            }
            Some(p)
        }
        None => None,
    };
    let files = a["files"].as_array().filter(|f| !f.is_empty());
    let files = files.ok_or_else(|| anyhow!("install_library needs at least one file"))?;
    let mut todo = Vec::new();
    let mut notes = Vec::new();
    for f in files {
        let kind = f["kind"].as_str().unwrap_or("");
        let name = f["name"].as_str().unwrap_or("");
        if !valid_name(name) {
            bail!("{name:?} is not a name for an agent or skill file");
        }
        let d = h
            .dirs(kind)
            .ok_or_else(|| anyhow!("{} has no folder for {kind:?} files", h.name))?;
        let text = base64::engine::general_purpose::STANDARD
            .decode(f["content"].as_str().unwrap_or(""))
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .filter(|t| !t.trim().is_empty() && t.len() <= MAX_FILE)
            .ok_or_else(|| anyhow!("the text of {name} is missing, too long or not UTF-8"))?;
        let (root, dirs): (&Path, Vec<PathBuf>) = match &repo {
            Some(r) => (r, d.project.iter().map(|p| r.join(p)).collect()),
            None => (home, d.user.iter().map(|p| under(home, p)).collect()),
        };
        // The folder already in use, else the harness's first choice.
        let dir = dirs
            .iter()
            .find(|p| p.is_dir())
            .or(dirs.first())
            .ok_or_else(|| anyhow!("{} has no such folder for {kind} files", h.name))?;
        if repo.is_some() {
            stays_inside(root, dir)?;
        }
        let path = match kind {
            "skill" => dir.join(name).join("SKILL.md"),
            _ => dir.join(format!("{name}.md")),
        };
        match std::fs::read_to_string(&path) {
            Ok(t) if t == text => notes.push(format!("{} is already there", path.display())),
            Ok(_) => bail!(
                "{} is already there with other text; move it first to install this one",
                path.display()
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => todo.push((path, text)),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }
    for (path, text) in todo {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).with_context(|| format!("creating {}", d.display()))?;
        }
        std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
        notes.push(format!("installed {}", path.display()));
    }
    Ok(notes.join("\n"))
}

/// Refuses a folder a repository leads out of with a link: a clone's
/// content is not the person's own.
fn stays_inside(root: &Path, dir: &Path) -> Result<()> {
    let mut p = root.to_path_buf();
    for c in dir.strip_prefix(root)?.components() {
        let Component::Normal(c) = c else {
            bail!("{} is not inside the repository", dir.display());
        };
        p.push(c);
        if p.is_symlink() {
            bail!("{} is a link; install there by hand", p.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sha2::{Digest, Sha256};

    /// The table is belai's: when that changes, cut it down again and
    /// update both hashes.
    #[test]
    fn the_table_is_pinned() {
        assert_eq!(
            hex::encode(Sha256::digest(TABLE.as_bytes())),
            include_str!("harnesses.sha256").trim()
        );
        for h in all() {
            for d in [&h.agent, &h.skill].into_iter().flatten() {
                assert!(d.user.iter().all(|p| p.starts_with("~/")), "{}", h.id);
                assert!(
                    d.project
                        .iter()
                        .all(|p| !p.starts_with(['/', '~']) && !p.contains("..")),
                    "{}",
                    h.id
                );
            }
        }
        assert!(by_id("claude-code").is_some_and(|h| h.agent.is_some()));
    }

    fn args(kind: &str, name: &str, text: &str) -> Value {
        let b = base64::engine::general_purpose::STANDARD.encode(text);
        json!({ "harness": "claude-code",
                "files": [{ "kind": kind, "name": name, "content": b }] })
    }

    #[test]
    fn installs_read_back_and_never_overwrite() {
        let d = tempfile::tempdir().unwrap();
        let h = d.path();
        assert!(read(h).is_empty());
        std::fs::create_dir(h.join(".claude")).unwrap();
        install_in(h, &args("agent", "deps-go", "one\n")).unwrap();
        install_in(h, &args("skill", "operator", "two\n")).unwrap();
        assert_eq!(
            std::fs::read_to_string(h.join(".claude/agents/deps-go.md")).unwrap(),
            "one\n"
        );
        let r = read(h);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].id, "claude-code");
        assert_eq!(r[0].agents, ["deps-go"]);
        assert_eq!(r[0].skills, ["operator"]);

        let again = install_in(h, &args("agent", "deps-go", "one\n")).unwrap();
        assert!(again.contains("already there"));
        assert!(install_in(h, &args("agent", "deps-go", "mine\n")).is_err());
        for (kind, name) in [("agent", "../x"), ("agent", "A"), ("hook", "x")] {
            assert!(
                install_in(h, &args(kind, name, "t")).is_err(),
                "{kind} {name}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_repository_cannot_lead_the_write_elsewhere() {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        let out = d.path().join("out");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir(&out).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let mut a = args("agent", "x", "t\n");
        a["repo"] = json!(repo.to_string_lossy());
        std::os::unix::fs::symlink(&out, repo.join(".claude")).unwrap();
        assert!(install_in(d.path(), &a).is_err());
        assert!(!out.join("agents").exists());
        std::fs::remove_file(repo.join(".claude")).unwrap();
        install_in(d.path(), &a).unwrap();
        assert!(repo.join(".claude/agents/x.md").is_file());
    }
}
