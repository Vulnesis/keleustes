//! `keleustes route …` and `keleustes credit …`: submit work to the routing
//! queue, see why it went where it did (or why it waits), and act on parked
//! items: retry, route to a host, change its kind, give up, requeue.

use anyhow::Result;
use clap::Subcommand;
use kls_core::Core;
use kls_router::queue::{self, Outcome};
use kls_router::{Pin, Request};
use kls_store::router::RouteItem;
use serde_json::{Value, json};

use crate::ax::{AxError, Code, Ctx, Done};

#[derive(Subcommand)]
pub enum RouteCmd {
    /// Submit work: the router picks the harness, model and host (or parks
    /// it and tells you why).
    Submit {
        #[arg(long)]
        prompt: String,
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        cwd: Option<String>,
        /// One of code_smart, code_fast, review, plan, chat, vision,
        /// long_context, local_only (default: rules, then the classifier).
        #[arg(long)]
        kind: Option<String>,
        #[arg(long = "label")]
        labels: Vec<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        crew: Option<String>,
        /// A harness id (claude, codex, gemini…) to run as a session.
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        /// 1 (most urgent) to 5.
        #[arg(long, default_value_t = 3)]
        priority: i64,
    },
    /// Items in the queue (queued, parked, routed by default).
    List {
        /// queued, parked, routed, dispatched, done, failed, cancelled, open, all.
        #[arg(long, default_value = "open")]
        state: String,
        #[arg(long, default_value_t = 100)]
        limit: i64,
    },
    /// One item: its source event, request and decision.
    Show { id: String },
    /// Why an item went where it did, or why it waits: the top candidates
    /// with their scores and every refusal.
    Explain { id: String },
    /// Route a parked item again now.
    Retry { id: String },
    /// Route an item exactly to a host (and optionally a harness or model).
    Pin {
        id: String,
        #[arg(long)]
        node: String,
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        /// Pass soft refusals (a nearly used window, a full host, low
        /// credit, an overloaded machine). Hard ones still refuse.
        #[arg(long)]
        force: bool,
    },
    /// Change an item's kind (and so its models) and route it again.
    Kind { id: String, kind: String },
    /// Give up on an item (a workflow step waiting on it fails).
    Cancel { id: String },
    /// A finished item again, as a new item with the same event and request.
    Requeue { id: String },
    /// Every host's slots, plan windows, hardware and credit, as the router
    /// sees them now.
    Capacity,
}

#[derive(Subcommand)]
pub enum CreditCmd {
    /// Credit left per provider (OpenRouter is read from the provider; the
    /// others from the balance you set, less tracked spend).
    Show {
        /// Read the OpenRouter balance now.
        #[arg(long)]
        refresh: bool,
    },
    /// Set a provider's balance in dollars as of now (or add a top-up).
    Set {
        provider: String,
        amount: f64,
        #[arg(long)]
        top_up: bool,
        /// Warn when what is left falls to this many dollars (default 5).
        #[arg(long)]
        low_at: Option<f64>,
    },
}

impl RouteCmd {
    pub fn mutating(&self) -> bool {
        !matches!(
            self,
            RouteCmd::List { .. }
                | RouteCmd::Show { .. }
                | RouteCmd::Explain { .. }
                | RouteCmd::Capacity
        )
    }
}

impl CreditCmd {
    pub fn mutating(&self) -> bool {
        matches!(self, CreditCmd::Set { .. })
    }
}

fn item_json(i: &RouteItem) -> Value {
    json!({
        "id": i.id,
        "source": i.source,
        "sourceRef": i.source_ref,
        "state": i.state,
        "kind": i.task_kind,
        "kindSource": i.kind_source,
        "priority": i.priority,
        "attempts": i.attempts,
        "notBefore": i.not_before,
        "parkedAt": i.parked_at,
        "why": i.park_reason,
        "event": serde_json::from_str::<Value>(&i.event_json).unwrap_or_default(),
        "request": serde_json::from_str::<Value>(&i.request_json).unwrap_or_default(),
        "decision": serde_json::from_str::<Value>(&i.decision_json).unwrap_or_default(),
        "pin": serde_json::from_str::<Value>(&i.pinned_json).unwrap_or_default(),
        "createdAt": i.created_at,
        "updatedAt": i.updated_at,
    })
}

pub(crate) fn ago(ms: i64) -> String {
    let s = ((kls_store::now_ms() - ms) / 1000).max(0);
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        _ => format!("{}h", s / 3600),
    }
}

async fn item(core: &Core, id: &str) -> Result<RouteItem> {
    match core.store().route_item(id).await? {
        Some(i) => Ok(i),
        None => {
            let mut e = AxError::new(Code::NotFound, format!("no route item {id}"));
            e.remediation = Some("Check the id with `keleustes route list --state all`.".into());
            Err(e.into())
        }
    }
}

fn outcome_line(ctx: &Ctx, id: &str, o: &Outcome) {
    match o {
        Outcome::Routed(d) => ctx.out(format!("{id} routed: {} (kind {})", d.summary, d.kind)),
        Outcome::Parked(d) => ctx.out(format!("{id} parked: {}", d.summary)),
        Outcome::Skipped => ctx.out(format!("{id} is being routed elsewhere")),
    }
}

fn outcome_done(i: RouteItem, o: &Outcome) -> Done {
    let mut d = Done::data(item_json(&i));
    if matches!(o, Outcome::Parked(_)) {
        d.next.push(format!("keleustes route explain {}", i.id));
        d.next
            .push(format!("keleustes route pin {} --node <id>", i.id));
    }
    d
}

pub async fn run(core: &Core, cmd: &RouteCmd, ctx: &Ctx) -> Result<Done> {
    match cmd {
        RouteCmd::Submit {
            prompt,
            repo,
            cwd,
            kind,
            labels,
            agent,
            crew,
            harness,
            provider,
            model,
            priority,
        } => {
            let r = Request {
                prompt: prompt.clone(),
                repo: repo.clone().unwrap_or_default(),
                cwd: cwd.clone().unwrap_or_default(),
                kind: kind.clone().unwrap_or_default(),
                labels: labels.clone(),
                agent: agent.clone().unwrap_or_default(),
                crew: crew.clone().unwrap_or_default(),
                harness: harness.clone().unwrap_or_default(),
                dispatch: if harness.is_some() {
                    "harness".into()
                } else {
                    String::new()
                },
                provider: provider.clone().unwrap_or_default(),
                model: model.clone().unwrap_or_default(),
                ..Default::default()
            };
            let event = json!({ "via": "cli", "prompt": prompt });
            let (i, o) = kls_router::intake::submit(core, r, event, *priority, "cli")
                .await
                .map_err(|e| AxError::new(Code::UsageError, format!("{e:#}")))?;
            outcome_line(ctx, &i.id, &o);
            Ok(outcome_done(i, &o))
        }
        RouteCmd::List { state, limit } => {
            let states: Vec<&str> = match state.as_str() {
                "open" => kls_store::router::ROUTE_OPEN.to_vec(),
                "all" => Vec::new(),
                s => vec![s],
            };
            let list = core.store().route_items(&states, *limit).await?;
            for i in &list {
                let r = queue::request_of(i);
                ctx.out(format!(
                    "{}  {:<10} p{} {:<12} {:>4}  {:<9} {}{}",
                    i.id,
                    i.state,
                    i.priority,
                    if i.task_kind.is_empty() {
                        "-"
                    } else {
                        &i.task_kind
                    },
                    ago(i.created_at),
                    i.source,
                    queue::title(&r),
                    if i.park_reason.is_empty() {
                        String::new()
                    } else {
                        format!("  — {}", i.park_reason)
                    }
                ));
            }
            if list.is_empty() {
                ctx.out(format!("no {state} items"));
            }
            Ok(Done::data(
                json!({ "items": list.iter().map(item_json).collect::<Vec<_>>() }),
            ))
        }
        RouteCmd::Show { id } => {
            let i = item(core, id).await?;
            ctx.out(serde_json::to_string_pretty(&item_json(&i))?);
            Ok(Done::data(item_json(&i)))
        }
        RouteCmd::Explain { id } => {
            let i = item(core, id).await?;
            let d: Value = serde_json::from_str(&i.decision_json).unwrap_or_default();
            ctx.out(format!(
                "{} ({}, kind {} from {})",
                i.id, i.state, i.task_kind, i.kind_source
            ));
            ctx.out(format!(
                "  {}",
                d["summary"].as_str().unwrap_or("not routed yet")
            ));
            for (n, c) in d["ranked"].as_array().into_iter().flatten().enumerate() {
                let k = &c["candidate"];
                ctx.out(format!(
                    "  #{} {:.2}  {} on {} {}/{}  {}",
                    n + 1,
                    c["score"].as_f64().unwrap_or(0.0),
                    k["harness"].as_str().unwrap_or(""),
                    k["nodeName"].as_str().unwrap_or(""),
                    k["provider"].as_str().unwrap_or(""),
                    k["model"].as_str().unwrap_or(""),
                    c["terms"]
                ));
            }
            for x in d["rejected"].as_array().into_iter().flatten() {
                let k = &x["candidate"];
                let r = &x["refusal"];
                ctx.out(format!(
                    "  ✗ {} on {} {}/{}: [{}{}] {}",
                    k["harness"].as_str().unwrap_or(""),
                    k["nodeName"].as_str().unwrap_or(""),
                    k["provider"].as_str().unwrap_or(""),
                    k["model"].as_str().unwrap_or(""),
                    r["gate"].as_str().unwrap_or(""),
                    if r["soft"].as_bool().unwrap_or(false) {
                        ", soft"
                    } else {
                        ""
                    },
                    r["why"].as_str().unwrap_or("")
                ));
            }
            Ok(Done::data(
                json!({ "id": i.id, "state": i.state, "decision": d }),
            ))
        }
        RouteCmd::Retry { id } => {
            let o = queue::retry(core, id, "owner")
                .await
                .map_err(|e| AxError::new(Code::InvalidState, format!("{e:#}")))?;
            outcome_line(ctx, id, &o);
            Ok(outcome_done(item(core, id).await?, &o))
        }
        RouteCmd::Pin {
            id,
            node,
            harness,
            provider,
            model,
            force,
        } => {
            let pin = Pin {
                node_id: node.clone(),
                harness: harness.clone().unwrap_or_default(),
                provider: provider.clone().unwrap_or_default(),
                model: model.clone().unwrap_or_default(),
                override_soft: *force,
                by: String::new(),
            };
            let o = queue::pin(core, id, pin, "owner")
                .await
                .map_err(|e| AxError::new(Code::InvalidState, format!("{e:#}")))?;
            outcome_line(ctx, id, &o);
            if matches!(o, Outcome::Parked(_)) && !force {
                ctx.out("refused for now; --force passes soft refusals");
            }
            Ok(outcome_done(item(core, id).await?, &o))
        }
        RouteCmd::Kind { id, kind } => {
            let o = queue::set_kind(core, id, kind, "owner")
                .await
                .map_err(|e| AxError::new(Code::UsageError, format!("{e:#}")))?;
            outcome_line(ctx, id, &o);
            Ok(outcome_done(item(core, id).await?, &o))
        }
        RouteCmd::Cancel { id } => {
            queue::cancel(core, id, "owner")
                .await
                .map_err(|e| AxError::new(Code::InvalidState, format!("{e:#}")))?;
            ctx.out(format!("{id} given up"));
            Ok(Done::data(item_json(&item(core, id).await?)))
        }
        RouteCmd::Requeue { id } => {
            let n = queue::requeue(core, id, "owner")
                .await
                .map_err(|e| AxError::new(Code::InvalidState, format!("{e:#}")))?;
            let o = queue::route_one(core, &n.id, "owner:requeue").await?;
            outcome_line(ctx, &n.id, &o);
            Ok(outcome_done(item(core, &n.id).await?, &o))
        }
        RouteCmd::Capacity => {
            let s = kls_router::facts::snapshot(core).await?;
            let mut hosts = Vec::new();
            for h in &s.hosts {
                let m = &h.machine;
                let gib = |b: Option<f64>| {
                    b.map(|b| format!("{:.1}G", b / (1u64 << 30) as f64))
                        .unwrap_or_else(|| "?".into())
                };
                let windows: Vec<String> = h
                    .plan
                    .iter()
                    .map(|l| {
                        format!(
                            "{} {} {:.0}%",
                            l.provider,
                            l.window,
                            l.used_fraction * 100.0
                        )
                    })
                    .collect();
                ctx.out(format!(
                    "{:<20} {:<7} slots {}/{}  load {}  ram {}  disk {}  {}",
                    h.name,
                    if h.revoked {
                        "revoked"
                    } else if h.online {
                        "online"
                    } else {
                        "offline"
                    },
                    h.slots_used,
                    h.slots_max,
                    m.load1
                        .map(|l| format!("{l:.1}"))
                        .unwrap_or_else(|| "?".into()),
                    gib(m.ram_free),
                    gib(m.disk_free),
                    windows.join(", ")
                ));
                hosts.push(json!({
                    "nodeId": h.node_id, "name": h.name, "online": h.online, "revoked": h.revoked,
                    "slotsUsed": h.slots_used, "slotsMax": h.slots_max,
                    "plan": h.plan, "machine": {
                        "cpuCount": m.cpu_count, "load1": m.load1, "ramFree": m.ram_free,
                        "ramTotal": m.ram_total, "diskFree": m.disk_free, "vramFree": m.vram_free, "gpuUtil": m.gpu_util,
                    },
                }));
            }
            for (p, c) in &s.credit {
                ctx.out(format!(
                    "credit {p}: ${:.2} ({}){}",
                    c.left_usd,
                    c.source,
                    if c.exhausted { " exhausted" } else { "" }
                ));
            }
            if let Some(h) = &s.halted {
                ctx.out(format!("held: {h}"));
            }
            Ok(Done::data(json!({
                "hosts": hosts,
                "credit": s.credit.iter().map(|(p, c)| json!({ "provider": p, "leftUsd": c.left_usd, "lowAt": c.low_at, "exhausted": c.exhausted, "source": c.source })).collect::<Vec<_>>(),
                "halted": s.halted,
            })))
        }
    }
}

pub async fn run_credit(core: &Core, cmd: &CreditCmd, ctx: &Ctx) -> Result<Done> {
    match cmd {
        CreditCmd::Show { refresh } => {
            if *refresh && let Err(e) = kls_router::credit::refresh_api(core).await {
                ctx.out(format!("OpenRouter: {e:#}"));
            }
            let v = kls_router::credit::views(core).await?;
            let mut rows: Vec<_> = v.iter().collect();
            rows.sort_by(|a, b| a.0.cmp(b.0));
            for (p, c) in &rows {
                ctx.out(format!(
                    "{:<12} ${:>9.2}  {:<6}{}{}",
                    p,
                    c.left_usd,
                    c.source,
                    if c.left_usd <= c.low_at { "  low" } else { "" },
                    if c.exhausted { "  exhausted" } else { "" }
                ));
            }
            if rows.is_empty() {
                ctx.out("no balances; `keleustes credit set <provider> <dollars>` (OpenRouter is read on its own)");
            }
            Ok(Done::data(json!({
                "credit": rows.iter().map(|(p, c)| json!({ "provider": p, "leftUsd": c.left_usd, "lowAt": c.low_at, "exhausted": c.exhausted, "source": c.source })).collect::<Vec<_>>()
            })))
        }
        CreditCmd::Set {
            provider,
            amount,
            top_up,
            low_at,
        } => {
            let c = kls_router::credit::set(core, provider, *amount, *top_up, *low_at, "owner")
                .await
                .map_err(|e| AxError::new(Code::UsageError, format!("{e:#}")))?;
            ctx.out(format!("{}: ${:.2} as of now", c.provider, c.balance_usd));
            Ok(Done::data(
                json!({ "provider": c.provider, "balanceUsd": c.balance_usd, "lowAt": c.low_at, "asOf": c.as_of }),
            ))
        }
    }
}
