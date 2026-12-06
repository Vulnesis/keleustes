//! `keleustes library`: the library as files (docs/library.md). `dir`
//! prints the folder; `sync` runs one pass between it and the database,
//! which the running app also does on its own every few seconds.

use anyhow::Result;
use clap::Subcommand;
use kls_core::Core;
use kls_core::library_fs;
use serde_json::json;

use crate::ax::{Ctx, Done};

#[derive(Subcommand)]
pub enum LibraryCmd {
    /// Print the library folder.
    Dir,
    /// Read edits on disk into the library and write the library's saves
    /// out (one git commit when anything changed).
    Sync,
}

impl LibraryCmd {
    pub fn kind(&self) -> &'static str {
        match self {
            LibraryCmd::Dir => "library.dir",
            LibraryCmd::Sync => "library.sync",
        }
    }

    pub fn mutating(&self) -> bool {
        matches!(self, LibraryCmd::Sync)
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
    }
}
