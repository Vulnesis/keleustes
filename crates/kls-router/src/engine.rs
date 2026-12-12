//! Placement for workflow steps. A worker or crew step asks [`place`] where
//! to run; the step's route item records the answer. When nothing can take
//! it the step waits on its item (`deferred:route`) and the router wakes it
//! when a host frees up, a person routes it, or they give up.

use anyhow::Result;
use kls_core::Core;
use serde_json::Value;

use crate::queue::{self, Outcome, Submit};
use crate::request::{Pin, Request};

/// What a workflow step should do.
#[derive(Clone, Debug, PartialEq)]
pub enum Placement {
    /// Dispatch to this node. `provider`/`model` are the router's choice
    /// (empty: the step's own model routing applies).
    Run {
        item_id: String,
        node_id: String,
        provider: String,
        model: String,
        kind: String,
        /// The harness that stands in for belai, and the folder it works
        /// in; both "" when belai does the work.
        harness: String,
        cwd: String,
    },
    /// Wait; the item is parked (or being routed elsewhere).
    Wait {
        item_id: String,
        why: String,
        retry_at: i64,
    },
    /// Fail the step with `code`.
    Fail {
        item_id: String,
        code: String,
        why: String,
    },
}

/// A workflow step's work.
#[derive(Clone, Debug, Default)]
pub struct StepWork {
    pub step_id: String,
    pub request: Request,
    /// `runOn: node:<id>`.
    pub pin_node: String,
    /// `runOnFallback`: "wait" (default), "any" or "fail".
    pub fallback: String,
    pub event: Value,
    pub priority: i64,
    /// The item the step was waiting on (its details' `routeItem`): a failed
    /// or cancelled item fails only the step waiting on it; a retried run
    /// starts a new item.
    pub waiting_on: String,
}

/// The step fails when no host holds the repository and none can clone it.
pub const NO_HOST_FOR_REPO: &str = "no_host_for_repo";

/// Where `w` runs now, or why it waits or fails.
pub async fn place(core: &Core, w: StepWork, who: &str) -> Result<Placement> {
    let store = core.store();
    let fallback = if w.fallback.is_empty() {
        "wait".to_string()
    } else {
        w.fallback.clone()
    };
    if let Some(i) = store.route_item_for("workflow", &w.step_id).await? {
        match i.state.as_str() {
            "routed" => {
                if let Some(c) = queue::decision_of(&i).and_then(|d| d.chosen.map(|c| (c, d.kind)))
                {
                    queue::dispatched(core, &i.id).await?;
                    return Ok(run(&i.id, c.0, c.1));
                }
            }
            "queued" | "parked" => return settle(core, &i.id, &fallback, who).await,
            "cancelled" if i.id == w.waiting_on => {
                return Ok(Placement::Fail {
                    item_id: i.id,
                    code: "unrouted_cancelled".into(),
                    why: i.park_reason,
                });
            }
            "failed" if i.id == w.waiting_on => {
                return Ok(Placement::Fail {
                    item_id: i.id,
                    code: "no_host_timeout".into(),
                    why: i.park_reason,
                });
            }
            // dispatched, done, or finished before this attempt: a new item.
            _ => {}
        }
    }
    let mut request = w.request;
    request.node = w.pin_node.clone();
    let pin = (!w.pin_node.is_empty() && fallback != "any").then(|| Pin {
        node_id: w.pin_node.clone(),
        by: "workflow".into(),
        ..Default::default()
    });
    let item = queue::submit(
        core,
        Submit {
            source: "workflow".into(),
            source_ref: w.step_id,
            event: w.event,
            request,
            priority: w.priority,
            pin,
        },
    )
    .await?;
    settle(core, &item.id, &fallback, who).await
}

fn run(item_id: &str, c: crate::decide::Scored, kind: String) -> Placement {
    let stands_in = !c.candidate.cwd.is_empty();
    Placement::Run {
        harness: match stands_in {
            true => c.candidate.harness,
            false => String::new(),
        },
        cwd: c.candidate.cwd,
        item_id: item_id.to_string(),
        node_id: c.candidate.node_id,
        provider: c.candidate.provider,
        model: c.candidate.model,
        kind,
    }
}

/// Whether every host refused for want of the repository. A machine without
/// belai has no say in it.
fn no_host_holds_it(d: &crate::decide::Decision) -> bool {
    let said = d.rejected.iter().map(|x| x.refusal.gate);
    let said: Vec<&str> = said.filter(|g| *g != "belai").collect();
    !said.is_empty() && said.iter().all(|g| *g == "repo")
}

async fn settle(core: &Core, id: &str, fallback: &str, who: &str) -> Result<Placement> {
    match queue::route_one(core, id, who).await? {
        Outcome::Routed(d) => {
            queue::dispatched(core, id).await?;
            let kind = d.kind.clone();
            match d.chosen {
                Some(c) => Ok(run(id, c, kind)),
                None => Ok(Placement::Wait {
                    item_id: id.into(),
                    why: d.summary,
                    retry_at: 0,
                }),
            }
        }
        Outcome::Parked(d) => {
            let item = core.store().route_item(id).await?.unwrap_or_default();
            if item.state == "failed" {
                return Ok(Placement::Fail {
                    item_id: id.into(),
                    code: "no_host_timeout".into(),
                    why: item.park_reason,
                });
            }
            let pinned = queue::pin_of(&item).is_set();
            if fallback == "fail" && pinned {
                return Ok(Placement::Fail {
                    item_id: id.into(),
                    code: "node_offline".into(),
                    why: d.summary,
                });
            }
            if no_host_holds_it(&d) {
                queue::fail(core, id, &d.summary).await?;
                return Ok(Placement::Fail {
                    item_id: id.into(),
                    code: NO_HOST_FOR_REPO.into(),
                    why: d.summary,
                });
            }
            Ok(Placement::Wait {
                item_id: id.into(),
                why: d.summary,
                retry_at: d.not_before,
            })
        }
        Outcome::Skipped => {
            let item = core.store().route_item(id).await?.unwrap_or_default();
            Ok(Placement::Wait {
                item_id: id.into(),
                why: if item.park_reason.is_empty() {
                    "being routed".into()
                } else {
                    item.park_reason
                },
                retry_at: 0,
            })
        }
    }
}
