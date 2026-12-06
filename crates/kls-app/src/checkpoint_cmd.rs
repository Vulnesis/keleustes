//! `keleustes checkpoint`: questions sessions wait on (docs/checkpoints.md).
//! `link` ties a question to the issue or pull request that carries it, so
//! its checkpoint links there and a member's comment there answers it.

use anyhow::Result;
use clap::Subcommand;
use kls_core::Core;
use kls_core::ask_links;
use serde_json::json;

use crate::ax::{Ctx, Done};

#[derive(Subcommand)]
pub enum CheckpointCmd {
    /// Link a pending question to an issue or pull request in the
    /// session's repository.
    Link {
        /// The question's id (the ask id a session reports).
        ask_id: String,
        /// https://<forge>/<owner>/<repo>/issues/<n> or .../pull/<n>
        url: String,
    },
}

impl CheckpointCmd {
    pub fn kind(&self) -> &'static str {
        match self {
            CheckpointCmd::Link { .. } => "checkpoint.link",
        }
    }

    pub fn mutating(&self) -> bool {
        true
    }
}

pub async fn run(core: &Core, cmd: &CheckpointCmd, ctx: &Ctx) -> Result<Done> {
    match cmd {
        CheckpointCmd::Link { ask_id, url } => {
            let l = ask_links::link_ask(core, ask_id, url, "cli").await?;
            ctx.out(format!(
                "linked question {} of session {} to {}",
                l.ask_id, l.session_id, l.url
            ));
            Ok(Done::data(json!(l)))
        }
    }
}
