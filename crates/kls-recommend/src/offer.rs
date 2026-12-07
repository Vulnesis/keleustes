//! Rules that offer something other than a git hook (`offer:`): a workflow
//! template for the repositories Keleustes manages, or agents and skills
//! for the coding harnesses on a machine.
//!
//! Each is one action per machine, not one per repository. What Keleustes
//! already has (workflows, unanswered events, the library) is read once per
//! scan by [`state`] and reaches the rules through the readiness lookups.

use anyhow::{Result, anyhow, bail};
use base64::Engine;
use kls_core::Core;
use kls_engine::{catalogue, delivery, forge, ops, templates};
use kls_readiness::facts::{Facts, Repo};
use kls_readiness::model::{Finding, Outcome, Remedy, Scope};
use kls_scan::harness::{self, Harness};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use crate::eval;
use crate::rules::Rule;

/// The fix that makes a draft workflow from a template.
pub const USE_TEMPLATE: &str = "use_template";

/// Harnesses named in one action.
const MAX_HARNESSES: usize = 6;
/// Unanswered events looked back over.
const EVENTS_MS: i64 = 30 * 86_400_000;
const MAX_EVENTS: i64 = 5_000;

/// Skills Keleustes ships.
const SKILLS: &[(&str, &str)] = &[(
    "keleustes-operator",
    include_str!("../../../docs/skills/keleustes-operator/SKILL.md"),
)];

/// What a rule offers: exactly one of these.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Offer {
    /// A workflow template id.
    pub workflow: Option<String>,
    /// Agents, each for what the machine's repositories are built with.
    pub agents: Vec<OfferedAgent>,
    /// A skill in the library, or one Keleustes ships.
    pub skill: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OfferedAgent {
    /// An agent in the library, or a builtin.
    pub name: String,
    /// Only when a repository has one of these (empty: always).
    pub ecosystems: Vec<String>,
}

impl Offer {
    pub fn check(&self) -> Result<()> {
        let given = [
            self.workflow.is_some(),
            !self.agents.is_empty(),
            self.skill.is_some(),
        ];
        if given.iter().filter(|g| **g).count() != 1 {
            bail!("offer needs one of workflow, agents and skill");
        }
        if let Some(w) = &self.workflow
            && templates::template(w).is_none()
        {
            bail!("there is no workflow template {w:?}");
        }
        for n in self.agents.iter().map(|a| &a.name).chain(&self.skill) {
            if !harness::valid_name(&file_name(n)) {
                bail!("{n:?} cannot name an agent or skill file");
            }
        }
        Ok(())
    }
}

/// The name an agent or skill has in a harness: "belai:deps-go" is
/// "deps-go".
pub fn file_name(name: &str) -> String {
    name.rsplit(':').next().unwrap_or(name).to_string()
}

// ---- what Keleustes has ---------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Flow {
    pub template: String,
    /// Published and on.
    pub live: bool,
    /// Webhook events that start it.
    pub events: Vec<String>,
    /// Empty: every repository.
    pub repos: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Agent {
    pub description: String,
    pub prompt: String,
    pub tools: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// Repositories Keleustes manages: the ones whose events it sees.
    pub managed: Vec<String>,
    pub flows: Vec<Flow>,
    /// Events no workflow answered lately, by name.
    pub unanswered: BTreeMap<String, i64>,
    pub agents: BTreeMap<String, Agent>,
    pub skills: BTreeMap<String, String>,
}

/// The agent `name`: the library's, else the builtin.
pub async fn agent(core: &Core, name: &str) -> Result<Option<Agent>> {
    if let Some(a) = core.store().agent_profile_by_name(name).await? {
        return Ok(Some(Agent {
            description: a.description,
            prompt: a.prompt,
            tools: a.tools,
        }));
    }
    Ok(catalogue::profile(name).map(|p| Agent {
        description: p.description.clone(),
        prompt: p.system_prompt.clone(),
        tools: p.tools.clone(),
    }))
}

/// The text of skill `name`: the library's, else the one Keleustes ships.
pub async fn skill(core: &Core, name: &str) -> Result<Option<String>> {
    let s = core.store();
    if let Some(i) = s.library_item_by_name("skill", name).await?
        && let Some(v) = s.library_versions(&i.id).await?.into_iter().next()
    {
        return Ok(Some(v.body));
    }
    Ok(SKILLS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, t)| (*t).to_string()))
}

/// Reads what the offers in `rules` are checked against.
pub async fn state(core: &Core, rules: &[Rule]) -> Result<State> {
    let mut out = State::default();
    let s = core.store();
    for o in rules.iter().filter_map(|r| r.offer.as_ref()) {
        for a in &o.agents {
            if let Some(x) = agent(core, &a.name).await? {
                out.agents.insert(a.name.clone(), x);
            }
        }
        if let Some(n) = &o.skill
            && let Some(t) = skill(core, n).await?
        {
            out.skills.insert(n.clone(), t);
        }
    }
    for r in s.gh_managed_repos().await? {
        out.managed.push(r.full_name.to_lowercase());
    }
    if out.managed.is_empty() {
        return Ok(out);
    }
    for w in s.workflows(false).await? {
        let v = match w.published_version {
            0 => w.draft_version,
            v => v,
        };
        let Some(g) = s
            .workflow_version(&w.id, v)
            .await?
            .and_then(|v| serde_json::from_str::<kls_engine::graph::Graph>(&v.graph_json).ok())
        else {
            continue;
        };
        out.flows.push(Flow {
            template: w.template_id,
            live: w.enabled && w.published_version > 0,
            events: g
                .triggers()
                .filter(|n| n.trigger_kind() == "webhook")
                .map(|n| n.str("event").to_string())
                .collect(),
            repos: g.scope.repos,
        });
    }
    let since = kls_store::now_ms() - EVENTS_MS;
    for u in delivery::unanswered(core, since, MAX_EVENTS).await? {
        out.unanswered.insert(u.name, u.count);
    }
    Ok(out)
}

// ---- the rules ------------------------------------------------------------------

fn scope(r: &Rule, o: &Offer) -> Scope {
    let subject = match (&o.workflow, &o.skill) {
        (Some(w), _) => format!("workflow:{w}"),
        (_, Some(s)) => format!("skill:{s}"),
        _ => "agents".into(),
    };
    Scope::machine(&format!("{}.{}", crate::FAMILY, r.id), subject)
}

/// One offer against one machine. Without `st` nothing can be said.
pub fn evaluate(r: &Rule, o: &Offer, f: &Facts, st: Option<&State>) -> Option<Outcome> {
    let Some(st) = st else {
        return Some(Outcome::Unknown(scope(r, o)));
    };
    if r.when.local && !f.local {
        return None;
    }
    let repos: Vec<&Repo> = f
        .repos
        .iter()
        .filter(|x| x.context.known && !x.worktree && eval::applies(r, x))
        .collect();
    let (title, mut details, remedies) = if let Some(w) = &o.workflow {
        workflow(r, w, f, &repos, st)?
    } else {
        install(r, o, f, &repos, st)?
    };
    details["description"] = json!(r.description.trim());
    Some(Outcome::Found(Finding {
        scope: scope(r, o),
        severity: eval::severity(&r.severity),
        title,
        details,
        remedies,
    }))
}

/// The key forge events and workflow scopes use for a clone's repository.
fn repo_key(x: &Repo) -> Option<String> {
    let m = x.forge_remote()?;
    let full = format!("{}/{}", m.owner, m.repo);
    Some(if m.host == "github.com" {
        full.to_lowercase()
    } else {
        format!("{}/{full}", m.host).to_lowercase()
    })
}

type Offered = (String, Value, Vec<Remedy>);

/// Workflows belong to Keleustes, not a machine, so only its own machine
/// raises them.
fn workflow(r: &Rule, id: &str, f: &Facts, repos: &[&Repo], st: &State) -> Option<Offered> {
    let t = templates::template(id)?;
    if !f.local {
        return None;
    }
    let takes = |w: &Flow| {
        w.template == id
            || w.live
                && r.satisfied_by
                    .iter()
                    .any(|s| match s.strip_prefix("event:") {
                        Some(e) => w.events.iter().any(|x| x == e),
                        None => *s == w.template,
                    })
    };
    let covers = |w: &Flow, key: &str| w.repos.is_empty() || ops::repo_in_scope(&w.repos, key);
    let mut keys: Vec<String> = repos
        .iter()
        .filter_map(|x| repo_key(x))
        .filter(|k| st.managed.contains(k))
        .filter(|k| !st.flows.iter().any(|w| takes(w) && covers(w, k)))
        .collect();
    keys.sort();
    keys.dedup();
    if keys.is_empty() {
        return None;
    }
    let seen: i64 = t
        .graph
        .triggers()
        .filter(|n| n.trigger_kind() == "webhook")
        .flat_map(|n| {
            st.unanswered
                .iter()
                .filter(|(name, _)| forge::webhook_matches(n.str("event"), &[(*name).clone()]))
                .map(|(_, c)| *c)
        })
        .sum();
    let n = match keys.len() {
        1 => keys[0].clone(),
        n => format!("{n} repositories"),
    };
    Some((
        format!("{}: no workflow for {n}", r.title),
        json!({
            "template": id,
            "templateName": t.name,
            "does": t.description,
            "starts": t.trigger.label,
            "repositories": keys,
            "unansweredEvents": seen,
        }),
        vec![Remedy::fix(
            format!("Draft the workflow \"{}\"", t.name),
            USE_TEMPLATE,
            json!({ "template": id, "repos": keys }),
            format!("# a draft for {n}; nothing runs until you publish it"),
        )],
    ))
}

/// Agents and a skill go to a harness. One that has them all is enough:
/// the person chose where they want them.
fn install(r: &Rule, o: &Offer, f: &Facts, repos: &[&Repo], st: &State) -> Option<Offered> {
    let kind = if o.skill.is_some() { "skill" } else { "agent" };
    let names: Vec<&String> = match &o.skill {
        Some(s) => vec![s],
        None => o
            .agents
            .iter()
            .filter(|a| {
                a.ecosystems.is_empty()
                    || repos.iter().any(|x| {
                        let have = x.context.ecosystems();
                        a.ecosystems.iter().any(|e| have.contains(&e.as_str()))
                    })
            })
            .map(|a| &a.name)
            .collect(),
    };
    if names.is_empty() || (repos.is_empty() && !r.when.any_repo()) {
        return None;
    }
    let mut remedies = Vec::new();
    for h in &f.machine.harnesses {
        let Some(spec) = harness::by_id(&h.id) else {
            continue;
        };
        let have = if kind == "skill" {
            &h.skills
        } else {
            &h.agents
        };
        let missing: Vec<&&String> = names
            .iter()
            .filter(|n| !have.contains(&file_name(n)))
            .collect();
        let files: Vec<Value> = missing
            .iter()
            .filter_map(|n| {
                let text = match kind {
                    "skill" => skill_file(spec, st.skills.get(**n)?)?,
                    _ => agent_file(spec, n, st.agents.get(**n)?)?,
                };
                Some(file(kind, n, &text))
            })
            .collect();
        if missing.is_empty() {
            return None;
        }
        if files.len() < missing.len() || remedies.len() >= MAX_HARNESSES {
            continue;
        }
        let list: Vec<String> = missing.iter().map(|n| file_name(n)).collect();
        remedies.push(Remedy::fix(
            format!("Add to {}", spec.name),
            "install_library",
            json!({ "harness": h.id, "files": files }),
            format!("# adds {} to {}", list.join(", "), home_dir(spec, kind)),
        ));
    }
    if remedies.is_empty() {
        return None;
    }
    let shown: Vec<String> = names.iter().map(|n| file_name(n)).collect();
    Some((
        r.title.clone(),
        json!({ "kind": kind, "names": shown }),
        remedies,
    ))
}

// ---- files ----------------------------------------------------------------------

fn home_dir(h: &Harness, kind: &str) -> String {
    h.dirs(kind)
        .and_then(|d| d.user.first())
        .cloned()
        .unwrap_or_default()
}

/// One file of an `install_library` fix.
pub fn file(kind: &str, name: &str, text: &str) -> Value {
    json!({
        "kind": kind,
        "name": file_name(name),
        "content": base64::engine::general_purpose::STANDARD.encode(text),
    })
}

/// A skill for `h`: SKILL.md is the same everywhere.
pub fn skill_file(h: &Harness, text: &str) -> Option<String> {
    h.skill.as_ref()?;
    Some(text.to_string())
}

/// Tools of a belai agent that Claude Code has under the same name.
const CLAUDE_TOOLS: &[&str] = &[
    "Read",
    "Grep",
    "Glob",
    "Edit",
    "Write",
    "Bash",
    "WebFetch",
    "WebSearch",
];

/// An agent as `h` reads it, or `None` for a harness whose agent format is
/// not known here. The model is left to the harness: the library names one
/// by belai's provider. An agent that only reads stays that way.
pub fn agent_file(h: &Harness, name: &str, a: &Agent) -> Option<String> {
    let description = serde_json::to_string(a.description.trim()).ok()?;
    let has = |t: &str| a.tools.is_empty() || a.tools.iter().any(|x| x == t);
    let head = match h.id.as_str() {
        "claude-code" => {
            let tools: Vec<&str> = a
                .tools
                .iter()
                .map(String::as_str)
                .filter(|t| CLAUDE_TOOLS.contains(t))
                .collect();
            // No tools line means every tool.
            if !a.tools.is_empty() && tools.is_empty() {
                return None;
            }
            let mut s = format!("name: {}\ndescription: {description}\n", file_name(name));
            if !tools.is_empty() {
                s.push_str(&format!("tools: {}\n", tools.join(", ")));
            }
            s
        }
        "opencode" => {
            let mut s = format!("description: {description}\nmode: subagent\n");
            let mut deny = Vec::new();
            if !has("Edit") && !has("Write") {
                deny.push("  edit: deny\n");
            }
            if !has("Bash") {
                deny.push("  bash: deny\n");
            }
            if !deny.is_empty() {
                s.push_str("permission:\n");
                s.push_str(&deny.concat());
            }
            s
        }
        _ => return None,
    };
    Some(format!("---\n{head}---\n{}\n", a.prompt.trim_end()))
}

/// The `use_template` fix: a draft workflow limited to the repositories
/// the action lists.
pub async fn use_template(core: Core, args: Value) -> Result<String> {
    let id = args["template"].as_str().unwrap_or("");
    let repos: Vec<String> = serde_json::from_value(args["repos"].clone())
        .map_err(|e| anyhow!("use_template repos: {e}"))?;
    // An empty scope would mean every repository.
    if repos.is_empty() {
        bail!("use_template needs at least one repository");
    }
    let w = templates::use_template(&core, id, None, repos, None).await?;
    Ok(format!(
        "made the draft workflow \"{}\"; review and publish it in Workflows",
        w.name
    ))
}

#[cfg(test)]
mod tests;
