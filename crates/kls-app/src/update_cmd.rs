//! `keleustes update`: updates of the Vulnesis programs on this machine
//! (docs/updates.md).

use anyhow::Result;
use clap::Subcommand;
use kls_core::Core;
use kls_core::updates::{self, Item, Options, State, Trigger, View};
use kls_update::Component;
use serde_json::json;

use crate::ax::{Code, Ctx, Done, fail};

#[derive(Subcommand)]
pub enum UpdateCmd {
    /// What the last check found: versions, where each program came from,
    /// and what waits for a relaunch.
    Status,
    /// Look for new versions now. Installs nothing.
    Check,
    /// Install new versions now, each through the channel its program was
    /// installed from. Restarts nothing.
    Install {
        /// Only this program.
        #[arg(value_parser = ["keleustes", "broker", "belai", "cli"])]
        program: Option<String>,
    },
    /// Start the new version of belai or the broker, once its work has ended.
    /// Keleustes itself is relaunched from its window.
    Relaunch {
        #[arg(value_parser = ["belai", "broker"])]
        program: String,
        /// On this joined host (name or id) instead of this machine.
        #[arg(long)]
        node: Option<String>,
    },
    /// Programs on joined hosts, and what waits for a relaunch.
    Hosts,
}

impl UpdateCmd {
    pub fn kind(&self) -> &'static str {
        match self {
            UpdateCmd::Status => "update.status",
            UpdateCmd::Check => "update.check",
            UpdateCmd::Install { .. } => "update.install",
            UpdateCmd::Relaunch { .. } => "update.relaunch",
            UpdateCmd::Hosts => "update.hosts",
        }
    }

    pub fn mutating(&self) -> bool {
        matches!(self, UpdateCmd::Install { .. } | UpdateCmd::Relaunch { .. })
    }
}

fn says(i: &Item) -> String {
    let f = &i.found;
    match i.state {
        State::Current => "current".into(),
        State::Installing => format!("installing {}", f.next),
        State::Relaunch if f.at_relaunch => {
            format!("{} installs when Keleustes is relaunched", f.next)
        }
        State::Relaunch => format!("relaunch to use {} (running {})", f.installed, i.running),
        State::Relaunching => "relaunching once its work ends".into(),
        State::Available => format!("{} available", f.next),
        State::Manual if f.command.is_empty() => format!("{} available: {}", f.next, f.blocked),
        State::Manual => format!("{} available: {}. Run: {}", f.next, f.blocked, f.command),
        State::Failed => format!("failed: {}", f.error),
    }
}

fn print(ctx: &Ctx, v: &View) {
    if v.items.is_empty() {
        ctx.out("nothing checked yet; run keleustes update check");
    }
    for i in &v.items {
        let f = &i.found;
        ctx.out(format!(
            "{}\t{}\t{}\t{}",
            f.component.id(),
            f.installed,
            f.channel,
            says(i)
        ));
    }
}

pub async fn run(core: &Core, cmd: &UpdateCmd, ctx: &Ctx) -> Result<Done> {
    let (install, only) = match cmd {
        UpdateCmd::Status => {
            let v = updates::view(core).await;
            print(ctx, &v);
            return Ok(Done::data(json!(v)));
        }
        UpdateCmd::Hosts => {
            let v = updates::hosts::view(core).await?;
            for i in &v {
                ctx.out(format!(
                    "{}\t{}\t{}\t{}\t{}\t{}",
                    i.node,
                    i.component.id(),
                    i.running,
                    i.installed,
                    json!(i.state).as_str().unwrap_or(""),
                    i.detail
                ));
            }
            return Ok(Done::data(json!(v)));
        }
        UpdateCmd::Relaunch { program, node } => {
            let c = Component::parse(program).unwrap_or(Component::Belai);
            match node {
                None => updates::here::relaunch(core, c).await?,
                Some(want) => {
                    let nodes = core.store().nodes().await?;
                    let mut hit = nodes
                        .iter()
                        .filter(|n| n.revoked_at.is_none() && (n.id == *want || n.name == *want));
                    let n = hit
                        .next()
                        .ok_or_else(|| fail(Code::NotFound, format!("no node {want}")))?;
                    if hit.next().is_some() {
                        return Err(fail(
                            Code::Ambiguous,
                            format!("several nodes are named {want}; give the id"),
                        ));
                    }
                    updates::hosts::relaunch(core, &n.id, c).await?;
                }
            }
            ctx.out(format!("asked {} to relaunch", c.label()));
            return Ok(Done::data(json!({ "program": program, "node": node })));
        }
        UpdateCmd::Check => (false, None),
        UpdateCmd::Install { program } => (true, program.as_deref().and_then(Component::parse)),
    };
    let o = Options {
        trigger: Trigger::Owner,
        install,
        only,
    };
    let v = updates::check(core, o).await?;
    print(ctx, &v);
    let mine = |i: &&Item| only.is_none_or(|c| c == i.found.component);
    if let Some(c) = only.filter(|c| v.item(*c).is_none()) {
        return Err(fail(
            Code::NotFound,
            format!("no {} that can be updated on this machine", c.label()),
        ));
    }
    let failed: Vec<String> = v
        .items
        .iter()
        .filter(mine)
        .filter(|i| !i.found.error.is_empty())
        .map(|i| format!("{}: {}", i.found.component.id(), i.found.error))
        .collect();
    if !failed.is_empty() {
        return Err(fail(Code::Failed, failed.join("; ")));
    }
    Ok(Done::data(json!(v)))
}
