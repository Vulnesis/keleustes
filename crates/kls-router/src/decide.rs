//! The decision: every (host, harness, model) candidate for a request, the
//! first gate each one fails, and a score for the ones that pass. Pure over
//! a [`Snapshot`], so the same inputs always give the same choice, and every
//! refusal carries the words a person sees.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::facts::{HostFacts, Snapshot, harness_providers};
use crate::request::{Pin, Request};
use kls_store::HarnessInfo;

/// One way to run the work.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub node_id: String,
    pub node_name: String,
    /// "belai" (a belai worker, crew or session), a harness id, or "job".
    pub harness: String,
    /// The folder a harness stands in for belai in; else "".
    pub cwd: String,
    /// "" when the work names no model and the vault lists none.
    pub provider: String,
    pub model: String,
    /// Position of the model in the kind's tier list (0 is the best fit).
    pub tier_rank: usize,
}

/// Why a candidate cannot take the work.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Refusal {
    /// "belai", "offline", "halted", "harness", "agent", "repo", "needs",
    /// "slots", "quota", "credit", "budget", "hardware".
    pub gate: &'static str,
    pub why: String,
    /// A person may route here anyway (a window nearly used, a busy host).
    pub soft: bool,
    /// When this refusal is expected to clear (0: unknown).
    pub until: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Scored {
    pub candidate: Candidate,
    pub score: f64,
    /// Each term's weighted share of the score, for "why here".
    pub terms: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rejected {
    pub candidate: Candidate,
    pub refusal: Refusal,
}

/// The outcome of one routing pass.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Decision {
    pub kind: String,
    pub chosen: Option<Scored>,
    /// The best few that passed, best first.
    pub ranked: Vec<Scored>,
    pub rejected: Vec<Rejected>,
    /// When to try again when nothing passed.
    pub not_before: i64,
    /// One line for a person: the choice, or why nothing could take it.
    pub summary: String,
}

/// Score weights (`router.weights`).
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Weights {
    pub tier: f64,
    pub quota: f64,
    pub credit: f64,
    pub slots: f64,
    pub hardware: f64,
    pub repo: f64,
    pub startup: f64,
    pub cost: f64,
}

impl Default for Weights {
    fn default() -> Self {
        Self {
            tier: 3.0,
            quota: 2.0,
            credit: 1.0,
            slots: 2.0,
            hardware: 1.0,
            repo: 1.5,
            startup: 0.5,
            cost: 1.0,
        }
    }
}

/// Kinds that want the provider's strongest model.
fn smart(kind: &str) -> bool {
    matches!(
        kind,
        "code_smart" | "review" | "plan" | "long_context" | "vision" | ""
    )
}

/// The models to try for `kind`, best fit first: a pin, the configured tier
/// list, the vault's preferred route, then each factory provider's default
/// (or fast) model. `[("", "")]` when nothing names any model: the host is
/// chosen and the model is left to the step.
pub fn models_for(
    r: &Request,
    kind: &str,
    s: &Snapshot,
    tiers: &BTreeMap<String, Vec<String>>,
    preferred: Option<(String, String)>,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    fn push(out: &mut Vec<(String, String)>, p: &str, m: &str) {
        let pair = (p.trim().to_ascii_lowercase(), m.trim().to_string());
        if !out.contains(&pair) {
            out.push(pair);
        }
    }
    if !r.model.trim().is_empty() {
        push(&mut out, &r.provider, &r.model);
        return out;
    }
    if !r.provider.trim().is_empty() {
        if let Some(p) = s.providers.get(&r.provider.trim().to_ascii_lowercase()) {
            let m = if smart(kind) || p.fast_model.is_empty() {
                &p.default_model
            } else {
                &p.fast_model
            };
            push(&mut out, &p.id, m);
        } else {
            push(&mut out, &r.provider, "");
        }
        return out;
    }
    for entry in tiers.get(kind).into_iter().flatten() {
        match entry.split_once('/') {
            Some((p, m)) => push(&mut out, p, m),
            None => push(&mut out, entry, ""),
        }
    }
    if let Some((p, m)) = preferred {
        push(&mut out, &p, &m);
    }
    for p in s.providers.values().filter(|p| p.factory) {
        let m = if smart(kind) || p.fast_model.is_empty() {
            &p.default_model
        } else {
            &p.fast_model
        };
        if !m.is_empty() {
            push(&mut out, &p.id, m);
        }
    }
    if out.is_empty() {
        push(&mut out, "", "");
    }
    out
}

fn repo_tail(repo: &str) -> String {
    repo.rsplit('/').next().unwrap_or("").to_ascii_lowercase()
}

/// 1.0 holds the repository, 0.5 can clone or does not say, 0 neither.
fn repo_fit(h: &HostFacts, repo: &str) -> f64 {
    let tail = repo_tail(repo);
    if tail.is_empty() {
        return 1.0;
    }
    let holds = h.trusted_dirs.iter().any(|d| {
        d.trim_end_matches('/')
            .rsplit('/')
            .next()
            .is_some_and(|t| t.eq_ignore_ascii_case(&tail))
    });
    if holds {
        1.0
    } else if h.can_clone || h.trusted_dirs.is_empty() {
        0.5
    } else {
        0.0
    }
}

fn gib(b: f64) -> String {
    format!("{:.1} GiB", b / (1u64 << 30) as f64)
}

/// The windows of `providers` still open, worst first.
fn windows<'a>(
    h: &'a HostFacts,
    providers: &[String],
    now: i64,
) -> Vec<&'a kls_core::belai::plan::PlanLimit> {
    let mut w: Vec<_> = h
        .plan
        .iter()
        .filter(|l| l.open_at(now) && (providers.is_empty() || providers.contains(&l.provider)))
        .collect();
    w.sort_by(|a, b| b.used_fraction.total_cmp(&a.used_fraction));
    w
}

/// Providers whose windows apply to `c`: the harness's own for a harness
/// session, else the model's provider.
fn quota_providers(h: &HostFacts, c: &Candidate) -> Vec<String> {
    if c.harness != "belai"
        && c.harness != "job"
        && let Some(x) = h.harnesses.iter().find(|x| x.id == c.harness)
    {
        let p = harness_providers(x);
        if !p.is_empty() {
            return p;
        }
    }
    if c.provider.is_empty() {
        Vec::new()
    } else {
        vec![c.provider.clone()]
    }
}

/// Whether a belai that takes plain sessions is there.
fn belai_here(s: &Snapshot) -> bool {
    s.hosts.iter().any(|h| {
        h.online
            && !h.revoked
            && !h.harness_only
            && h.kind != "broker"
            && (h.dispatch_kinds.is_empty() || h.dispatch_kinds.iter().any(|k| k == "session"))
    })
}

/// The mode a harness runs the work in: belai's `agent` is its default.
pub fn harness_mode(mode: &str) -> &str {
    if matches!(mode, "agent" | "default") {
        ""
    } else {
        mode
    }
}

/// The folder on `h` that `r` is about.
fn folder(r: &Request, h: &HostFacts) -> Result<String, String> {
    let cwd = r.cwd.trim();
    let dirs = || h.trusted_dirs.iter().map(|d| d.trim_end_matches('/'));
    if !cwd.is_empty() {
        let inside = |d: &str| {
            cwd.strip_prefix(d)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        // The host resolves ~ and links, and checks again.
        return if cwd.starts_with('~') || dirs().any(inside) {
            Ok(cwd.into())
        } else {
            Err(format!("{cwd} is not in a folder {} may work in", h.name))
        };
    }
    let tail = repo_tail(&r.repo);
    if tail.is_empty() {
        let mut all = dirs();
        return match (all.next(), all.next()) {
            (Some(d), None) => Ok(d.into()),
            _ => Err("it names no folder".into()),
        };
    }
    dirs()
        .find(|d| repo_tail(d) == tail)
        .map(str::to_string)
        .ok_or_else(|| format!("{} is not a folder of {}", r.repo, h.name))
}

/// The harnesses on `h`, which has no belai, that can stand in for belai's
/// own session, or why none can.
fn stand_ins(r: &Request, h: &HostFacts, pin: &Pin) -> Result<Vec<Candidate>, String> {
    let needs = |what: &str| Err(format!("{what} needs belai"));
    match r.dispatch.as_str() {
        "job" => return needs("a job"),
        "crew" => return needs("a crew"),
        _ if !r.crew.is_empty() => return needs("a crew"),
        _ if !r.agent.is_empty() => return needs("a worker"),
        "" | "session" => {}
        other => return needs(&format!("a {other}")),
    }
    if !matches!(r.mode.as_str(), "" | "agent" | "default" | "plan") {
        return needs(&format!("{} mode", r.mode));
    }
    if r.images {
        return needs("an image");
    }
    if !r.belai_only.is_empty() {
        return needs(&r.belai_only);
    }
    let cwd = folder(r, h)?;
    let set = |a: &str, b: &str| if a.is_empty() { b.trim() } else { a.trim() }.to_string();
    let provider = set(&pin.provider, &r.provider).to_ascii_lowercase();
    let model = set(&pin.model, &r.model);
    let usable = |x: &&HarnessInfo| {
        x.state == "launch" && x.logged_in && (pin.harness.is_empty() || pin.harness == x.id)
    };
    let usable: Vec<&HarnessInfo> = h.harnesses.iter().filter(usable).collect();
    if usable.is_empty() {
        return Err(format!("no harness on {} is signed in", h.name));
    }
    // A model the step names is kept to: only a harness of its provider.
    // With none named each uses its own.
    let named = !provider.is_empty() || !model.is_empty();
    let out: Vec<Candidate> = usable
        .into_iter()
        .filter(|x| !named || harness_providers(x).contains(&provider))
        .map(|x| Candidate {
            node_id: h.node_id.clone(),
            node_name: h.name.clone(),
            harness: x.id.clone(),
            cwd: cwd.clone(),
            provider: provider.clone(),
            model: model.clone(),
            tier_rank: 0,
        })
        .collect();
    if out.is_empty() {
        let what = [provider, model].join("/");
        let what = what.trim_matches('/');
        return Err(format!("no harness on {} is known to run {what}", h.name));
    }
    Ok(out)
}

/// Rough dollars for `tokens` when nothing better is known (a blended
/// $10 per million).
pub fn est_usd(tokens: i64) -> f64 {
    tokens.max(0) as f64 * 10.0 / 1_000_000.0
}

fn reset_note(until: i64, now: i64) -> String {
    if until <= now {
        return String::new();
    }
    let mins = (until - now) / 60_000;
    if mins < 60 {
        format!(" (resets in {mins} min)")
    } else {
        format!(" (resets in {}h{:02})", mins / 60, mins % 60)
    }
}

/// The first gate `c` fails on `h`, or `None` when it may run there.
/// `strict` treats a nearly used window as full (the first pass).
pub fn gate(
    r: &Request,
    h: &HostFacts,
    c: &Candidate,
    s: &Snapshot,
    strict: bool,
) -> Option<Refusal> {
    let hard = |gate, why: String| {
        Some(Refusal {
            gate,
            why,
            soft: false,
            until: 0,
        })
    };
    // Before anything else, so a machine without belai never hides why the
    // ones with it refuse.
    if h.harness_only && matches!(c.harness.as_str(), "belai" | "job") {
        let why = match stand_ins(r, h, &Pin::default()) {
            Err(why) => why,
            Ok(_) => format!("{} leaves it to belai", h.name),
        };
        return hard("belai", why);
    }
    if h.revoked {
        return hard("offline", format!("{} was revoked", h.name));
    }
    if !h.online {
        return hard("offline", format!("{} is offline", h.name));
    }
    if let Some(why) = &s.halted {
        return hard("halted", why.clone());
    }
    match c.harness.as_str() {
        "job" => {
            if !h.job_kinds.is_empty()
                && !r.job_kind.is_empty()
                && !h.job_kinds.contains(&r.job_kind)
            {
                return hard(
                    "harness",
                    format!("{} does not take {} jobs", h.name, r.job_kind),
                );
            }
        }
        "belai" => {
            let kind = if r.dispatch.is_empty() {
                "worker"
            } else {
                r.dispatch.as_str()
            };
            if h.kind == "broker" {
                return hard(
                    "harness",
                    format!("{} is a model broker, not a worker host", h.name),
                );
            }
            if !h.dispatch_kinds.is_empty() && !h.dispatch_kinds.iter().any(|k| k == kind) {
                return hard("harness", format!("{} does not take {kind} work", h.name));
            }
            if !r.crew.is_empty() && !h.crews.is_empty() && !h.crews.contains(&r.crew) {
                return hard(
                    "agent",
                    format!("{} does not offer crew {}", h.name, r.crew),
                );
            }
            if r.crew.is_empty()
                && !r.agent.is_empty()
                && h.advertises_agents
                && !h.agents.contains(&r.agent)
            {
                return hard("agent", format!("{} does not offer {}", h.name, r.agent));
            }
        }
        id => {
            let Some(x) = h.harnesses.iter().find(|x| x.id == id) else {
                return hard("harness", format!("{} has no {id}", h.name));
            };
            if !matches!(x.state.as_str(), "launch" | "configured") {
                return hard(
                    "harness",
                    format!(
                        "{id} on {} is {}",
                        h.name,
                        if x.state.is_empty() {
                            "not ready"
                        } else {
                            &x.state
                        }
                    ),
                );
            }
            if !x.logged_in && x.grant_env.is_empty() {
                return hard("harness", format!("{id} on {} is not signed in", h.name));
            }
            let mode = if c.cwd.is_empty() {
                r.mode.as_str()
            } else {
                harness_mode(&r.mode)
            };
            if !mode.is_empty() && !x.modes.is_empty() && !x.modes.iter().any(|m| m == mode) {
                return hard("harness", format!("{id} on {} has no {mode} mode", h.name));
            }
        }
    }
    if !c.provider.is_empty()
        && !c.model.is_empty()
        && let Some(list) = h.models.get(&c.provider)
        && !list.is_empty()
        && !list.iter().any(|m| m == &c.model)
    {
        return hard(
            "harness",
            format!("{} does not offer {}/{}", h.name, c.provider, c.model),
        );
    }
    // A stand-in has its folder already (`stand_ins`).
    if c.cwd.is_empty() && repo_fit(h, &r.repo) == 0.0 {
        return hard(
            "repo",
            format!("{} does not hold {} and cannot clone it", h.name, r.repo),
        );
    }
    if !r.needs.is_empty()
        && let Some(caps) = &h.caps
    {
        let missing = caps.missing(&r.needs);
        if !missing.is_empty() {
            return hard("needs", format!("{} lacks {}", h.name, missing.join(", ")));
        }
    }
    if h.slots_used >= h.slots_max {
        return Some(Refusal {
            gate: "slots",
            why: format!(
                "{} is full ({} of {} slots)",
                h.name, h.slots_used, h.slots_max
            ),
            soft: true,
            until: s.now + 60_000,
        });
    }
    let qp = quota_providers(h, c);
    if let Some(w) = windows(h, &qp, s.now).first() {
        let full = w.used_fraction >= 1.0;
        if full || (strict && w.used_fraction >= s.skip_at) {
            return Some(Refusal {
                gate: "quota",
                why: format!(
                    "{} {} window on {} is {}% used{}",
                    w.provider,
                    w.window,
                    h.name,
                    (w.used_fraction * 100.0).round(),
                    reset_note(w.reset_at, s.now)
                ),
                soft: true,
                until: w.reset_at.max(0),
            });
        }
    }
    if !c.provider.is_empty()
        && let Some(cr) = s.credit.get(&c.provider)
    {
        if cr.exhausted || cr.left_usd <= 0.0 {
            return hard("credit", format!("{} has no credit left", c.provider));
        }
        let need = est_usd(r.est_tokens);
        if need > cr.left_usd {
            return Some(Refusal {
                gate: "credit",
                why: format!(
                    "{} has ${:.2} left; this may need ${need:.2}",
                    c.provider, cr.left_usd
                ),
                soft: true,
                until: 0,
            });
        }
    }
    if !c.provider.is_empty() {
        let spend = kls_core::vault::Spend {
            provider: c.provider.clone(),
            model: c.model.clone(),
            agent: r.agent.clone(),
            repo: r.repo.clone(),
            tokens: r.est_tokens.max(0),
            usd: est_usd(r.est_tokens),
        };
        // Only a budget that stops work gates the route; pausing the run or
        // asking a person is the step's to apply.
        if let kls_core::vault::BudgetCheck::Block(hit) =
            kls_core::vault::check_budget(&s.budgets, &spend)
            && hit.action == "hard_stop"
        {
            return hard(
                "budget",
                format!("budget {} is at {:.0}%: {}", hit.name, hit.pct, hit.reason),
            );
        }
    }
    let m = &h.machine;
    if let (Some(load), Some(cpu)) = (m.load1, m.cpu_count)
        && cpu > 0.0
        && load / cpu > 1.5
    {
        return Some(Refusal {
            gate: "hardware",
            why: format!("{} is overloaded (load {load:.1} on {cpu:.0} CPUs)", h.name),
            soft: true,
            until: s.now + 300_000,
        });
    }
    if let Some(free) = m.ram_free
        && free < (1u64 << 30) as f64
    {
        return Some(Refusal {
            gate: "hardware",
            why: format!("{} has {} RAM free", h.name, gib(free)),
            soft: true,
            until: s.now + 300_000,
        });
    }
    if let Some(free) = m.disk_free
        && free < (2u64 << 30) as f64
    {
        return Some(Refusal {
            gate: "hardware",
            why: format!("{} has {} disk free", h.name, gib(free)),
            soft: true,
            until: s.now + 600_000,
        });
    }
    None
}

/// The score of a candidate that passed.
pub fn score(
    r: &Request,
    h: &HostFacts,
    c: &Candidate,
    s: &Snapshot,
    w: &Weights,
    tiers: usize,
) -> Scored {
    let mut terms = BTreeMap::new();
    let tier = 1.0 - c.tier_rank as f64 / tiers.max(1) as f64;
    terms.insert("tier".into(), w.tier * tier);
    let qp = quota_providers(h, c);
    let quota = windows(h, &qp, s.now)
        .first()
        .map(|l| (1.0 - l.used_fraction).clamp(0.0, 1.0))
        .unwrap_or(1.0);
    terms.insert("quota".into(), w.quota * quota);
    let credit = match s.credit.get(&c.provider) {
        Some(cr) if cr.low_at > 0.0 => (cr.left_usd / (cr.low_at * 4.0)).clamp(0.0, 1.0),
        Some(cr) => (cr.left_usd > 0.0) as u8 as f64,
        None => 1.0,
    };
    terms.insert("credit".into(), w.credit * credit);
    let slots = 1.0 - (h.slots_used as f64 / h.slots_max.max(1) as f64).clamp(0.0, 1.0);
    terms.insert("slots".into(), w.slots * slots);
    let hw = match (h.machine.load1, h.machine.cpu_count) {
        (Some(l), Some(cpu)) if cpu > 0.0 => 1.0 - (l / cpu).clamp(0.0, 1.0),
        _ => 0.5,
    };
    terms.insert("hardware".into(), w.hardware * hw);
    terms.insert("repo".into(), w.repo * repo_fit(h, &r.repo));
    let startup = h
        .harnesses
        .iter()
        .find(|x| x.id == c.harness)
        .map(|x| 1.0 - (x.startup_p50_ms as f64 / 60_000.0).clamp(0.0, 1.0))
        .unwrap_or(0.5);
    terms.insert("startup".into(), w.startup * startup);
    // A subscription the harness is signed in to costs nothing per call;
    // metered credit does.
    let subscription = h
        .harnesses
        .iter()
        .find(|x| x.id == c.harness)
        .is_some_and(|x| x.logged_in && !windows(h, &qp, s.now).is_empty());
    let cost = if subscription { 1.0 } else { 0.5 };
    terms.insert("cost".into(), w.cost * cost);
    let total = terms.values().sum::<f64>();
    Scored {
        candidate: c.clone(),
        score: (total * 1000.0).round() / 1000.0,
        terms,
    }
}

/// Every candidate for `r` on the snapshot's hosts.
pub fn candidates(
    r: &Request,
    s: &Snapshot,
    models: &[(String, String)],
    pin: &Pin,
) -> Vec<(usize, Candidate)> {
    let mut out = Vec::new();
    for (hi, h) in s.hosts.iter().enumerate() {
        if pin.is_set() && pin.node_id != h.node_id {
            continue;
        }
        let named = r.dispatch == "harness" || !r.harness.is_empty();
        if h.harness_only && !named {
            let free = pin.node_id == h.node_id || !belai_here(s);
            match stand_ins(r, h, pin) {
                Ok(c) if free => out.extend(c.into_iter().map(|c| (hi, c))),
                // Refused once, whatever the models.
                _ => out.push((
                    hi,
                    Candidate {
                        node_id: h.node_id.clone(),
                        node_name: h.name.clone(),
                        harness: "belai".into(),
                        ..Default::default()
                    },
                )),
            }
            continue;
        }
        let harness = if r.dispatch == "job" {
            "job".to_string()
        } else if named {
            if pin.harness.is_empty() {
                r.harness.clone()
            } else {
                pin.harness.clone()
            }
        } else {
            "belai".to_string()
        };
        let pairs: Vec<(String, String)> = if !pin.provider.is_empty() || !pin.model.is_empty() {
            vec![(pin.provider.to_ascii_lowercase(), pin.model.clone())]
        } else {
            models.to_vec()
        };
        for (rank, (p, m)) in pairs.iter().enumerate() {
            // A harness spends on its own providers: skip models it cannot run.
            if harness != "belai"
                && harness != "job"
                && !p.is_empty()
                && let Some(x) = h.harnesses.iter().find(|x| x.id == harness)
            {
                let hp = harness_providers(x);
                if !hp.is_empty() && !hp.contains(p) {
                    continue;
                }
            }
            out.push((
                hi,
                Candidate {
                    node_id: h.node_id.clone(),
                    node_name: h.name.clone(),
                    harness: harness.clone(),
                    cwd: String::new(),
                    provider: p.clone(),
                    model: m.clone(),
                    tier_rank: rank,
                },
            ));
        }
        // A harness none of whose providers are listed still gets one
        // candidate: the harness picks its own model.
        if harness != "belai" && harness != "job" && !out.iter().any(|(i, _)| *i == hi) {
            out.push((
                hi,
                Candidate {
                    node_id: h.node_id.clone(),
                    node_name: h.name.clone(),
                    harness,
                    tier_rank: pairs.len(),
                    ..Default::default()
                },
            ));
        }
    }
    out
}

/// Routes `r`: the best candidate, or why none. A first pass treats nearly
/// used windows as full; when that leaves nothing, a second accepts them
/// (the work waits on the provider only when every window is full).
pub fn decide(
    r: &Request,
    kind: &str,
    s: &Snapshot,
    models: &[(String, String)],
    pin: &Pin,
    w: &Weights,
) -> Decision {
    let cands = candidates(r, s, models, pin);
    let mut passed = Vec::new();
    let mut rejected = Vec::new();
    for strict in [true, false] {
        passed.clear();
        rejected.clear();
        for (hi, c) in &cands {
            let h = &s.hosts[*hi];
            match gate(r, h, c, s, strict) {
                Some(refusal) if pin.is_set() && pin.override_soft && refusal.soft => {
                    passed.push(score(r, h, c, s, w, models.len()));
                }
                Some(refusal) => rejected.push(Rejected {
                    candidate: c.clone(),
                    refusal,
                }),
                None => passed.push(score(r, h, c, s, w, models.len())),
            }
        }
        if !passed.is_empty() {
            break;
        }
    }
    passed.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.candidate.node_id.cmp(&b.candidate.node_id))
            .then_with(|| a.candidate.tier_rank.cmp(&b.candidate.tier_rank))
    });
    let chosen = passed.first().cloned();
    let not_before = if chosen.is_some() {
        0
    } else {
        rejected
            .iter()
            .filter(|x| x.refusal.until > s.now)
            .map(|x| x.refusal.until)
            .min()
            .unwrap_or(s.now + 300_000)
    };
    let summary = match &chosen {
        Some(c) => {
            let m = if c.candidate.model.is_empty() {
                String::new()
            } else {
                format!(" with {}/{}", c.candidate.provider, c.candidate.model)
            };
            format!("{} on {}{m}", c.candidate.harness, c.candidate.node_name)
        }
        None if cands.is_empty() && pin.is_set() => {
            format!("the chosen host {} is not known", pin.node_id)
        }
        None if cands.is_empty() => "no host is registered".into(),
        None => park_reason(&rejected),
    };
    passed.truncate(3);
    Decision {
        kind: kind.to_string(),
        chosen,
        ranked: passed,
        rejected,
        not_before,
        summary,
    }
}

/// "3 hosts: anthropic 5h window full (resets in 40 min); 1 host: offline".
pub fn park_reason(rejected: &[Rejected]) -> String {
    let mut by: BTreeMap<String, (std::collections::BTreeSet<String>, String)> = BTreeMap::new();
    for x in rejected {
        let e = by.entry(x.refusal.gate.to_string()).or_default();
        e.0.insert(x.candidate.node_id.clone());
        if e.1.is_empty() {
            e.1 = x.refusal.why.clone();
        }
    }
    let mut parts: Vec<(usize, String)> = by
        .into_values()
        .map(|(hosts, why)| (hosts.len(), why))
        .collect();
    parts.sort_by_key(|p| std::cmp::Reverse(p.0));
    parts
        .into_iter()
        .map(|(n, why)| {
            if n == 1 {
                why
            } else {
                format!("{n} hosts, e.g. {why}")
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use kls_core::belai::plan::PlanLimit;

    fn host(id: &str) -> HostFacts {
        HostFacts {
            node_id: id.into(),
            name: id.into(),
            kind: "node".into(),
            online: true,
            slots_max: 4,
            ..Default::default()
        }
    }

    fn snap(hosts: Vec<HostFacts>) -> Snapshot {
        Snapshot {
            now: 1_000_000,
            hosts,
            skip_at: 0.9,
            ..Default::default()
        }
    }

    fn window(provider: &str, used: f64, reset_at: i64) -> PlanLimit {
        PlanLimit {
            provider: provider.into(),
            window: "5h".into(),
            used_fraction: used,
            reset_at,
            ..Default::default()
        }
    }

    fn one(p: &str, m: &str) -> Vec<(String, String)> {
        vec![(p.into(), m.into())]
    }

    #[test]
    fn picks_the_host_with_headroom() {
        let mut a = host("a");
        a.plan = vec![window("anthropic", 0.95, 2_000_000)];
        let b = host("b");
        let s = snap(vec![a, b]);
        let d = decide(
            &Request::default(),
            "code_smart",
            &s,
            &one("anthropic", "opus"),
            &Pin::default(),
            &Weights::default(),
        );
        assert_eq!(d.chosen.unwrap().candidate.node_id, "b");
        assert_eq!(d.rejected[0].refusal.gate, "quota");
    }

    #[test]
    fn nearly_used_everywhere_still_routes_full_everywhere_parks() {
        let mut a = host("a");
        a.plan = vec![window("anthropic", 0.95, 2_000_000)];
        let s = snap(vec![a.clone()]);
        let d = decide(
            &Request::default(),
            "code_smart",
            &s,
            &one("anthropic", "opus"),
            &Pin::default(),
            &Weights::default(),
        );
        assert!(
            d.chosen.is_some(),
            "nearly used is fine when it is all there is"
        );
        a.plan = vec![window("anthropic", 1.0, 4_600_000)];
        let s = snap(vec![a]);
        let d = decide(
            &Request::default(),
            "code_smart",
            &s,
            &one("anthropic", "opus"),
            &Pin::default(),
            &Weights::default(),
        );
        assert!(d.chosen.is_none());
        assert_eq!(d.not_before, 4_600_000, "retry when the window resets");
        assert!(
            d.summary.contains("5h window") && d.summary.contains("resets in 1h00"),
            "{}",
            d.summary
        );
    }

    #[test]
    fn hard_gates_and_their_words() {
        let mut off = host("off");
        off.online = false;
        let mut full = host("full");
        full.slots_used = 4;
        let mut far = host("far");
        far.trusted_dirs = vec!["/src/other".into()];
        let s = snap(vec![off, full, far]);
        let r = Request {
            repo: "acme/app".into(),
            ..Default::default()
        };
        let d = decide(
            &r,
            "code_smart",
            &s,
            &one("", ""),
            &Pin::default(),
            &Weights::default(),
        );
        assert!(d.chosen.is_none());
        let why: Vec<_> = d
            .rejected
            .iter()
            .map(|x| (x.refusal.gate, x.refusal.soft))
            .collect();
        assert!(
            why.contains(&("offline", false))
                && why.contains(&("slots", true))
                && why.contains(&("repo", false)),
            "{why:?}"
        );
        assert!(
            d.summary.contains("is offline") && d.summary.contains("cannot clone"),
            "{}",
            d.summary
        );
    }

    #[test]
    fn a_pin_routes_exactly_and_overrides_only_soft_gates() {
        let mut a = host("a");
        a.slots_used = 4;
        let b = host("b");
        let s = snap(vec![a, b]);
        let pin = Pin {
            node_id: "a".into(),
            ..Default::default()
        };
        let d = decide(
            &Request::default(),
            "",
            &s,
            &one("", ""),
            &pin,
            &Weights::default(),
        );
        assert!(d.chosen.is_none(), "pinned to a full host without override");
        let pin = Pin {
            node_id: "a".into(),
            override_soft: true,
            ..Default::default()
        };
        let d = decide(
            &Request::default(),
            "",
            &s,
            &one("", ""),
            &pin,
            &Weights::default(),
        );
        assert_eq!(d.chosen.unwrap().candidate.node_id, "a");
        let mut s2 = s.clone();
        s2.hosts[0].online = false;
        let d = decide(
            &Request::default(),
            "",
            &s2,
            &one("", ""),
            &pin,
            &Weights::default(),
        );
        assert!(d.chosen.is_none(), "offline is never overridden");
    }

    #[test]
    fn harness_sessions_need_the_harness_signed_in() {
        let mut a = host("a");
        a.harnesses = vec![kls_store::HarnessInfo {
            id: "codex".into(),
            state: "launch".into(),
            logged_in: false,
            ..Default::default()
        }];
        let mut b = host("b");
        b.harnesses = vec![kls_store::HarnessInfo {
            id: "codex".into(),
            state: "launch".into(),
            logged_in: true,
            ..Default::default()
        }];
        let s = snap(vec![a, b]);
        let r = Request {
            dispatch: "harness".into(),
            harness: "codex".into(),
            ..Default::default()
        };
        let models = vec![
            ("anthropic".to_string(), "opus".to_string()),
            ("openai".to_string(), "gpt".to_string()),
        ];
        let d = decide(
            &r,
            "code_smart",
            &s,
            &models,
            &Pin::default(),
            &Weights::default(),
        );
        let c = d.chosen.unwrap().candidate;
        assert_eq!(
            (c.node_id.as_str(), c.provider.as_str()),
            ("b", "openai"),
            "codex runs openai models only"
        );
        assert!(
            d.rejected
                .iter()
                .any(|x| x.refusal.why.contains("not signed in"))
        );
    }

    #[test]
    fn credit_and_budget_gate_the_provider() {
        let s0 = snap(vec![host("a")]);
        let mut s = s0.clone();
        s.credit.insert(
            "openrouter".into(),
            crate::facts::Credit {
                left_usd: 0.0,
                exhausted: true,
                ..Default::default()
            },
        );
        let models = vec![
            ("openrouter".to_string(), "x".to_string()),
            ("anthropic".to_string(), "y".to_string()),
        ];
        let d = decide(
            &Request::default(),
            "code_smart",
            &s,
            &models,
            &Pin::default(),
            &Weights::default(),
        );
        assert_eq!(
            d.chosen.unwrap().candidate.provider,
            "anthropic",
            "no credit: next model"
        );
    }

    #[test]
    fn ties_break_by_node_and_score_is_deterministic() {
        let s = snap(vec![host("b"), host("a")]);
        let d1 = decide(
            &Request::default(),
            "",
            &s,
            &one("", ""),
            &Pin::default(),
            &Weights::default(),
        );
        let d2 = decide(
            &Request::default(),
            "",
            &s,
            &one("", ""),
            &Pin::default(),
            &Weights::default(),
        );
        assert_eq!(d1, d2);
        assert_eq!(d1.chosen.unwrap().candidate.node_id, "a");
    }

    #[test]
    fn models_follow_kind_tiers_and_pins() {
        let mut s = snap(vec![]);
        s.providers.insert(
            "anthropic".into(),
            kls_store::vault::Provider {
                id: "anthropic".into(),
                default_model: "opus".into(),
                fast_model: "haiku".into(),
                factory: true,
                ..Default::default()
            },
        );
        let r = Request::default();
        let none = BTreeMap::new();
        assert_eq!(
            models_for(&r, "code_smart", &s, &none, None),
            one("anthropic", "opus")
        );
        assert_eq!(
            models_for(&r, "code_fast", &s, &none, None),
            one("anthropic", "haiku")
        );
        let mut tiers = BTreeMap::new();
        tiers.insert("code_fast".to_string(), vec!["openai/mini".to_string()]);
        assert_eq!(
            models_for(&r, "code_fast", &s, &tiers, None)[0],
            ("openai".into(), "mini".into())
        );
        let pinned = Request {
            provider: "anthropic".into(),
            model: "sonnet".into(),
            ..Default::default()
        };
        assert_eq!(
            models_for(&pinned, "code_fast", &s, &tiers, None),
            one("anthropic", "sonnet")
        );
        assert_eq!(
            models_for(&r, "code_fast", &snap(vec![]), &none, None),
            one("", "")
        );
    }

    /// This machine without belai: one harness signed in, one not.
    fn local() -> HostFacts {
        let h = |id: &str, logged_in| HarnessInfo {
            id: id.into(),
            state: "launch".into(),
            modes: vec!["default".into(), "plan".into()],
            logged_in,
            ..Default::default()
        };
        HostFacts {
            harness_only: true,
            dispatch_kinds: vec!["harness".into()],
            job_kinds: vec!["none".into()],
            trusted_dirs: vec!["/w/api".into(), "/w/web".into()],
            harnesses: vec![h("codex", false), h("claude-code", true)],
            ..host("local")
        }
    }

    fn plain() -> Request {
        Request {
            dispatch: "session".into(),
            mode: "agent".into(),
            repo: "acme/web".into(),
            prompt: "go".into(),
            ..Default::default()
        }
    }

    fn routed(r: &Request, hosts: Vec<HostFacts>, pin: &Pin) -> Decision {
        let models =
            crate::decide::models_for(r, "code_smart", &snap(vec![]), &Default::default(), None);
        decide(
            r,
            "code_smart",
            &snap(hosts),
            &models,
            pin,
            &Weights::default(),
        )
    }

    #[test]
    fn a_harness_stands_in_for_a_session_without_belai() {
        let d = routed(&plain(), vec![local()], &Pin::default());
        let c = d.chosen.unwrap().candidate;
        assert_eq!(
            (c.harness.as_str(), c.cwd.as_str()),
            ("claude-code", "/w/web")
        );
        assert_eq!((c.provider.as_str(), c.model.as_str()), ("", ""), "its own");
        // belai that is there does it, also when it is full.
        let mut full = host("belai");
        full.slots_used = 4;
        let d = routed(&plain(), vec![full, local()], &Pin::default());
        assert!(d.chosen.is_none(), "{}", d.summary);
        // One that is offline does not.
        let mut off = host("belai");
        off.online = false;
        let d = routed(&plain(), vec![off.clone(), local()], &Pin::default());
        assert_eq!(d.chosen.unwrap().candidate.node_id, "local");
        // Unless the step asks for it; and for this machine the other way.
        let on = |id: &str| Pin {
            node_id: id.into(),
            ..Default::default()
        };
        assert!(
            routed(&plain(), vec![off, local()], &on("belai"))
                .chosen
                .is_none()
        );
        let d = routed(&plain(), vec![host("belai"), local()], &on("local"));
        assert_eq!(d.chosen.unwrap().candidate.harness, "claude-code");
    }

    #[test]
    fn what_only_belai_does_waits_and_says_why() {
        let why = |f: &dyn Fn(&mut Request)| {
            let mut r = plain();
            f(&mut r);
            let d = routed(&r, vec![local()], &Pin::default());
            assert!(d.chosen.is_none(), "{r:?}");
            assert_eq!(d.rejected.len(), 1);
            assert_eq!(d.rejected[0].refusal.gate, "belai");
            d.summary
        };
        assert_eq!(
            why(&|r| r.dispatch = "worker".into()),
            "a worker needs belai"
        );
        assert_eq!(why(&|r| r.dispatch = "crew".into()), "a crew needs belai");
        assert_eq!(why(&|r| r.dispatch = "job".into()), "a job needs belai");
        assert_eq!(why(&|r| r.mode = "goal".into()), "goal mode needs belai");
        assert_eq!(
            why(&|r| r.belai_only = "its branch".into()),
            "its branch needs belai"
        );
        assert!(why(&|r| r.repo = "acme/other".into()).contains("not a folder of"));
        assert!(why(&|r| r.repo.clear()).contains("names no folder"));
        assert!(why(&|r| r.cwd = "/w/website".into()).contains("not in a folder"));
        // A model of another provider is not swapped for the harness's own.
        let other = |r: &mut Request| (r.provider, r.model) = ("openai".into(), "gpt".into());
        assert!(why(&other).contains("known to run openai/gpt"));
        let mut r = plain();
        (r.provider, r.model, r.cwd) = ("anthropic".into(), "opus".into(), "/w/api/src".into());
        let c = routed(&r, vec![local()], &Pin::default())
            .chosen
            .unwrap()
            .candidate;
        assert_eq!((c.model.as_str(), c.cwd.as_str()), ("opus", "/w/api/src"));
        // A folder the step names does, whatever the repository's name.
        r.repo = "acme/other".into();
        assert!(routed(&r, vec![local()], &Pin::default()).chosen.is_some());
    }
}
