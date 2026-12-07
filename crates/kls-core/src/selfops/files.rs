//! `files.*`: the library as files (docs/library.md). A text is checked
//! before the person is asked about it and again when it is applied, and the
//! last working version stays in use until a new one passes.

use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use super::ACTOR;
use super::actions::{MAX_RESULT, args};
use crate::Core;
use crate::library_fs::{self as lf, FileStatus};

/// The kinds the session may touch. Hooks and MCP servers run code on hosts,
/// and the other kinds have actions or screens of their own.
const KINDS: [&str; 11] = [
    "agent",
    "command",
    "crew",
    crate::llm::profile_files::KIND,
    crate::llm::advice::KIND,
    "process",
    "prompt",
    "readiness",
    "recommendation",
    "skill",
    "workflow",
];

/// A change to one file, from a text the model has seen whole.
#[derive(Clone, Debug)]
pub(super) struct Change {
    path: String,
    /// `None`: there is no such file.
    before: Option<String>,
    /// `None`: it is deleted.
    after: Option<String>,
}

#[derive(Deserialize)]
struct Args {
    path: String,
    text: Option<String>,
    /// What [`read`] gave for the text being replaced.
    version: Option<String>,
}

fn kind_of(path: &str) -> Result<String> {
    lf::writable(path)?;
    lf::kind_of_path(path)
        .map(|k| k.0)
        .filter(|k| KINDS.contains(&k.as_str()))
        .ok_or_else(|| {
            anyhow!(
                "this session changes these kinds of file: {}",
                KINDS.join(", ")
            )
        })
}

fn builtin(path: &str) -> bool {
    path.split('/').next() == Some(lf::BUILTIN_DIR)
}

fn version(text: &str) -> String {
    lf::sha(text)[..12].to_string()
}

/// A text the model cannot be shown whole is not one it can replace: it
/// would save back the part it saw.
fn whole(path: &str, text: &str) -> Result<()> {
    // Room for the fields around it, counted as the model gets it.
    if json!(text).to_string().len() > MAX_RESULT - 2_000 {
        bail!("{path} is too long for this session; change it in Library, Files");
    }
    Ok(())
}

/// Checks a text the model wrote. Without its front matter a Markdown item
/// can pass the library's checks, its name and description read as the body.
async fn accept(core: &Core, path: &str, text: &str) -> Result<()> {
    let fenced = text
        .strip_prefix("---\n")
        .is_some_and(|rest| rest.contains("\n---"));
    if path.ends_with(".md") && !fenced {
        // Both as JSON, which is how the model writes the text.
        let start: String = text.chars().take(60).collect();
        bail!(
            "{path} has no front matter. \"text\" has to look like \
             \"---\\nname: …\\ndescription: …\\n---\\n…\", and it starts with {}",
            json!(start)
        );
    }
    lf::check(core, path, text).await
}

/// The text at `path` now, broken edits included.
async fn now(core: &Core, path: &str) -> Result<Option<String>> {
    let (_, files) = lf::files(core).await?;
    match files.iter().any(|f| f.path == path) {
        true => Ok(Some(lf::read(core, path).await?)),
        false => Ok(None),
    }
}

pub(super) async fn list(core: &Core, v: &Value) -> Result<Value> {
    let want = v["kind"].as_str().unwrap_or("");
    if !want.is_empty() && want != lf::BUILTIN_DIR && !KINDS.contains(&want) {
        bail!("kind is one of {}, {}", KINDS.join(", "), lf::BUILTIN_DIR);
    }
    lf::reconcile(core).await?;
    let (_, files) = lf::files(core).await?;
    let rows: Vec<Value> = files
        .into_iter()
        .filter(|f| match want {
            "" => KINDS.contains(&f.kind.as_str()),
            k => f.kind == k,
        })
        .map(|f| match f.status {
            FileStatus::Refused(why) => json!({ "path": f.path, "refused": why }),
            _ => json!({ "path": f.path }),
        })
        .collect();
    Ok(json!(rows))
}

pub(super) async fn read(core: &Core, v: &Value) -> Result<Value> {
    let a: Args = args(v)?;
    if !builtin(&a.path) {
        kind_of(&a.path)?;
    }
    lf::reconcile(core).await?;
    let text = now(core, &a.path)
        .await?
        .ok_or_else(|| anyhow!("there is no {}", a.path))?;
    whole(&a.path, &text)?;
    if builtin(&a.path) {
        return Ok(json!({ "readOnly": true, "text": text }));
    }
    let (_, files) = lf::files(core).await?;
    let mut out = json!({ "version": version(&text), "text": text });
    if let Some(FileStatus::Refused(why)) = files
        .into_iter()
        .find(|f| f.path == a.path)
        .map(|f| f.status)
    {
        out["refused"] = json!(why);
    }
    Ok(out)
}

pub(super) async fn check(core: &Core, v: &Value) -> Result<Value> {
    let a: Args = args(v)?;
    kind_of(&a.path)?;
    let text = a.text.ok_or_else(|| anyhow!("text is required"))?;
    Ok(match accept(core, &a.path, &text).await {
        Ok(()) => json!({ "ok": true }),
        Err(e) => json!({ "ok": false, "why": format!("{e:#}") }),
    })
}

/// Prepares a save, delete or restore with what the person is shown.
pub(super) async fn change(core: &Core, action: &str, v: &Value) -> Result<(String, Change)> {
    let a: Args = args(v)?;
    let path = a.path;
    let kind = kind_of(&path)?;
    lf::reconcile(core).await?;
    let before = now(core, &path).await?;
    match (&before, &a.version) {
        (Some(_), None) => bail!("{path} exists: read it and send its version"),
        (Some(t), Some(v)) if *v != version(t) => {
            bail!("{path} is not at version {v}; read it again")
        }
        (None, Some(_)) => bail!("there is no {path} any more"),
        (None, None) if action != "files.save" => bail!("there is no {path}"),
        _ => {}
    }
    if let Some(t) = &before {
        whole(&path, t)?;
    }
    let after = match action {
        "files.delete" => None,
        "files.restore" => Some(lf::previous(core, &path, before.as_deref()).await?),
        _ => Some(a.text.ok_or_else(|| anyhow!("text is required"))?),
    };
    if before == after {
        bail!("{path} already says that");
    }
    match &after {
        Some(t) if action == "files.save" => accept(core, &path, t).await?,
        Some(t) => lf::check(core, &path, t).await?,
        None => {}
    }
    let effect = lf::effect(core, &path, after.as_deref()).await?;
    let mut preview = match (&before, &after) {
        (Some(_), None) if kind == "workflow" => {
            format!("{path}: deleted. The workflow is archived and its triggers stop.")
        }
        (_, None) => format!("{path}: deleted, with the {kind} it holds."),
        (None, Some(t)) => format!("{path} (new)\n\n{t}"),
        (Some(old), Some(new)) => {
            let diff = similar::TextDiff::from_lines(old, new);
            format!("{path}\n\n{}", diff.unified_diff().context_radius(4))
        }
    };
    if !effect.is_empty() {
        preview = format!("{effect}\n\n{preview}");
    }
    let change = Change {
        path,
        before,
        after,
    };
    Ok((preview, change))
}

impl Change {
    pub(super) async fn apply(&self, core: &Core) -> Result<String> {
        let path = &self.path;
        let expected = self.before.as_deref().map(lf::sha).unwrap_or_default();
        let done = match &self.after {
            Some(t) => {
                lf::apply_text(core, path, t, Some(&expected)).await?;
                format!("{path} saved")
            }
            None => {
                lf::delete(core, path, Some(&expected)).await?;
                format!("{path} deleted")
            }
        };
        core.audit_record(kls_store::audit::LedgerDraft {
            kind: "library".into(),
            actor: ACTOR.into(),
            actor_kind: "user".into(),
            msg: done.clone(),
            subject: json!({ "path": path }),
            payload: json!({
                "before": self.before.as_deref().map(lf::sha),
                "after": self.after.as_deref().map(lf::sha),
            }),
            ..Default::default()
        })
        .await?;
        Ok(done)
    }
}
