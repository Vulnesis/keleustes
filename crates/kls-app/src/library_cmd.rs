//! `keleustes library`: the library as files (docs/library.md). `dir`
//! prints the folder; `sync` runs one pass between it and the database,
//! which the running app also does on its own every few seconds.

use anyhow::{Context, Result, anyhow, bail};
use clap::Subcommand;
use kls_core::Core;
use kls_core::library_fs;
use kls_recommend::offer;
use kls_scan::harness;
use serde_json::json;

use crate::ax::{Code, Ctx, Done, fail};

#[derive(Subcommand)]
pub enum LibraryCmd {
    /// Print the library folder.
    Dir,
    /// Read edits on disk into the library and write the library's saves
    /// out (one git commit when anything changed).
    Sync,
    /// Add an agent or skill to a coding harness on this machine, in the
    /// form that harness reads. A file that is there already is not
    /// replaced.
    Install {
        #[arg(value_parser = ["agent", "skill"])]
        kind: String,
        /// Its name in the library, or a builtin ("belai:deps-go").
        name: String,
        /// The harness ("claude-code", "opencode", ...); the only one here
        /// that takes it when left out.
        #[arg(long)]
        harness: Option<String>,
        /// Add it to this repository instead of your whole account.
        #[arg(long)]
        repo: Option<String>,
    },
}

impl LibraryCmd {
    pub fn kind(&self) -> &'static str {
        match self {
            LibraryCmd::Dir => "library.dir",
            LibraryCmd::Sync => "library.sync",
            LibraryCmd::Install { .. } => "library.install",
        }
    }

    pub fn mutating(&self) -> bool {
        matches!(self, LibraryCmd::Sync | LibraryCmd::Install { .. })
    }
}

pub async fn run(core: &Core, cmd: &LibraryCmd, ctx: &Ctx) -> Result<Done> {
    match cmd {
        LibraryCmd::Dir => {
            let dir = library_fs::root(core).await;
            let on = library_fs::enabled(core).await;
            ctx.out(dir.display().to_string());
            Ok(Done::data(
                json!({ "dir": dir.display().to_string(), "enabled": on }),
            ))
        }
        LibraryCmd::Sync => {
            let r = library_fs::reconcile(core).await?;
            for p in &r.read {
                ctx.out(format!("read     {p}"));
            }
            for p in &r.written {
                ctx.out(format!("written  {p}"));
            }
            for p in &r.deleted {
                ctx.out(format!("deleted  {p}"));
            }
            for p in &r.removed {
                ctx.out(format!("removed  {p}"));
            }
            for (p, why) in &r.refused {
                ctx.out(format!("refused  {p}: {why}"));
            }
            if !r.changed() && r.refused.is_empty() {
                ctx.out("in step".to_string());
            }
            Ok(Done::data(json!(r)))
        }
        LibraryCmd::Install {
            kind,
            name,
            harness,
            repo,
        } => {
            let home = kls_scan::machine::home().context("no home folder")?;
            let (id, text) = pick(core, kind, name, harness.as_deref(), &home).await?;
            let repo = match repo {
                Some(r) => std::fs::canonicalize(r)
                    .with_context(|| format!("opening {r}"))?
                    .to_string_lossy()
                    .into_owned(),
                None => String::new(),
            };
            let args = json!({ "harness": id, "repo": repo,
                               "files": [offer::file(kind, name, &text)] });
            kls_core::control::check(core, "library_install", name, "cli").await?;
            let said = kls_scan::harness::install(&args)?;
            ctx.out(said.clone());
            Ok(Done::data(json!({ "harness": id, "output": said })))
        }
    }
}

/// The harness to install into and the file's text as it reads it.
async fn pick(
    core: &Core,
    kind: &str,
    name: &str,
    want: Option<&str>,
    home: &std::path::Path,
) -> Result<(String, String)> {
    let nothing = || {
        fail(
            Code::NotFound,
            format!("the library has no {kind} named {name}"),
        )
    };
    let (agent, skill) = match kind {
        "skill" => (
            None,
            Some(offer::skill(core, name).await?.ok_or_else(nothing)?),
        ),
        _ => (
            Some(offer::agent(core, name).await?.ok_or_else(nothing)?),
            None,
        ),
    };
    let text = |h: &harness::Harness| match (&agent, &skill) {
        (Some(a), _) => offer::agent_file(h, name, a),
        (_, Some(s)) => offer::skill_file(h, s),
        _ => None,
    };
    if let Some(id) = want {
        let h =
            harness::by_id(id).ok_or_else(|| fail(Code::NotFound, format!("no harness {id}")))?;
        let t = text(h)
            .ok_or_else(|| anyhow!("Keleustes cannot write the {kind} {name} for {}", h.name))?;
        return Ok((id.to_string(), t));
    }
    let mut found: Vec<(String, String)> = harness::read(home)
        .iter()
        .filter_map(|r| {
            let h = harness::by_id(&r.id)?;
            Some((h.id.clone(), text(h)?))
        })
        .collect();
    match found.len() {
        0 => bail!("no harness here takes the {kind} {name}; name one with --harness"),
        1 => Ok(found.remove(0)),
        _ => {
            let ids: Vec<&str> = found.iter().map(|(i, _)| i.as_str()).collect();
            Err(fail(
                Code::UsageError,
                format!("pick one with --harness: {}", ids.join(", ")),
            ))
        }
    }
}
