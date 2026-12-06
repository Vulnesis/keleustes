//! The Library map (docs/library.md, The Map tab): what starts each
//! workflow and what it uses, as columns from trigger to model tier.
//!
//! trigger → workflow → crew → agent → skill, and workflow → tier for a
//! step that names a tier (a decision step uses `decide`). Only what a
//! workflow reaches is drawn; a saved agent or crew is used in place of
//! the builtin of that name, as the engine does.

use crate::catalogue;
use crate::graph::Graph;
use anyhow::Result;
use kls_core::Core;
use kls_core::library_fs::{self, models};
use kls_store::engine::Workflow;
use kls_store::vault::{AgentProfile, Crew};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// The map's columns, left to right.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Col {
    Trigger,
    Workflow,
    Crew,
    Agent,
    Skill,
    Tier,
}

impl Col {
    pub const ALL: [Col; 6] = [
        Col::Trigger,
        Col::Workflow,
        Col::Crew,
        Col::Agent,
        Col::Skill,
        Col::Tier,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Col::Trigger => "Triggers",
            Col::Workflow => "Workflows",
            Col::Crew => "Crews",
            Col::Agent => "Agents",
            Col::Skill => "Skills",
            Col::Tier => "Model tiers",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MapNode {
    pub col: Col,
    /// Unique in the map (`agent:belai:builder`).
    pub key: String,
    pub label: String,
    /// The second line (a tier's model, "builtin", "off").
    pub note: String,
    /// The library file that holds it, when there is one.
    pub path: Option<String>,
    /// The workflow id, for a workflow.
    pub workflow: Option<String>,
    /// Named but not found (an agent no one has, a crew that was deleted).
    pub missing: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct LibraryMap {
    /// In column order, then by label.
    pub nodes: Vec<MapNode>,
    /// `(from, to)` indexes into `nodes`, left to right.
    pub edges: Vec<(usize, usize)>,
}

impl LibraryMap {
    /// Every node joined to `i` through a chain of edges in either
    /// direction along the columns (its upstream and downstream), with `i`.
    pub fn reach(&self, i: usize) -> BTreeSet<usize> {
        let mut out = BTreeSet::from([i]);
        for forward in [true, false] {
            let mut todo = vec![i];
            while let Some(n) = todo.pop() {
                for &(a, b) in &self.edges {
                    let (from, to) = if forward { (a, b) } else { (b, a) };
                    if from == n && out.insert(to) {
                        todo.push(to);
                    }
                }
            }
        }
        out
    }
}

/// What the map is built from.
#[derive(Default)]
pub struct Sources {
    /// Live workflows with their published graph.
    pub workflows: Vec<(Workflow, Graph)>,
    /// Saved crews and agents (the builtins come from the catalogue).
    pub crews: Vec<Crew>,
    pub agents: Vec<AgentProfile>,
    /// Skills the library holds, by name.
    pub skills: BTreeSet<String>,
    /// `(tier, model)`.
    pub tiers: Vec<(String, String)>,
}

struct Builder {
    nodes: Vec<MapNode>,
    at: BTreeMap<String, usize>,
    edges: BTreeSet<(usize, usize)>,
}

impl Builder {
    fn node(&mut self, n: MapNode) -> usize {
        if let Some(&i) = self.at.get(&n.key) {
            return i;
        }
        self.at.insert(n.key.clone(), self.nodes.len());
        self.nodes.push(n);
        self.nodes.len() - 1
    }

    fn edge(&mut self, a: usize, b: usize) {
        self.edges.insert((a, b));
    }
}

fn plain(col: Col, key: String, label: &str, note: &str, path: Option<String>) -> MapNode {
    MapNode {
        col,
        key,
        label: label.to_string(),
        note: note.to_string(),
        path,
        workflow: None,
        missing: false,
    }
}

fn skills_of(meta_json: &str) -> Vec<String> {
    serde_json::from_str::<Value>(meta_json)
        .ok()
        .and_then(|m| m.get("skills").cloned())
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

/// Builds the map from its sources.
pub fn build(src: &Sources) -> LibraryMap {
    let mut b = Builder {
        nodes: Vec::new(),
        at: BTreeMap::new(),
        edges: BTreeSet::new(),
    };
    let tier_model: BTreeMap<&str, &str> = src
        .tiers
        .iter()
        .map(|(t, m)| (t.as_str(), m.as_str()))
        .collect();
    let tier = |b: &mut Builder, t: &str| {
        let model = tier_model.get(t).copied().unwrap_or("");
        b.node(plain(
            Col::Tier,
            format!("tier:{t}"),
            t,
            if model.is_empty() {
                "each host's choice"
            } else {
                model
            },
            Some(models::PATH.into()),
        ))
    };

    let agent = |b: &mut Builder, name: &str| -> usize {
        let key = format!("agent:{name}");
        if let Some(&i) = b.at.get(&key) {
            return i;
        }
        let saved = src.agents.iter().find(|a| a.name == name);
        let builtin = catalogue::profile(name);
        let (note, path, skills, missing) = match (saved, builtin) {
            (Some(a), _) => (
                a.display_name.clone(),
                Some(library_fs::path_for(kls_core::vault::AGENT_KIND, name)),
                skills_of(&a.meta_json),
                false,
            ),
            (None, Some(p)) => (
                "builtin".to_string(),
                Some(format!(
                    "{}/{}",
                    library_fs::BUILTIN_DIR,
                    library_fs::path_for(kls_core::vault::AGENT_KIND, name)
                )),
                p.skills.clone(),
                false,
            ),
            (None, None) => ("not found".to_string(), None, Vec::new(), true),
        };
        let i = b.node(MapNode {
            missing,
            ..plain(Col::Agent, key, name, &note, path)
        });
        for s in skills {
            let have = src.skills.contains(&s);
            let j = b.node(MapNode {
                missing: !have,
                ..plain(
                    Col::Skill,
                    format!("skill:{s}"),
                    &s,
                    if have { "" } else { "not in the library" },
                    have.then(|| library_fs::path_for("skill", &s)),
                )
            });
            b.edge(i, j);
        }
        i
    };

    let crew = |b: &mut Builder, name: &str| -> usize {
        let key = format!("crew:{name}");
        if let Some(&i) = b.at.get(&key) {
            return i;
        }
        let saved = src.crews.iter().find(|c| c.name == name);
        let builtin = catalogue::crews().iter().find(|c| c.name == name);
        let (note, path, members, missing): (String, Option<String>, Vec<String>, bool) =
            match (saved, builtin) {
                (Some(c), _) => (
                    c.process.clone(),
                    Some(library_fs::path_for(kls_core::vault::CREW_KIND, name)),
                    c.members.iter().map(|m| m.agent.clone()).collect(),
                    false,
                ),
                (None, Some(c)) => (
                    "builtin".into(),
                    Some(format!(
                        "{}/{}",
                        library_fs::BUILTIN_DIR,
                        library_fs::path_for(kls_core::vault::CREW_KIND, name)
                    )),
                    c.members.iter().map(|m| m.profile.clone()).collect(),
                    false,
                ),
                (None, None) => ("not found".into(), None, Vec::new(), true),
            };
        let i = b.node(MapNode {
            missing,
            ..plain(Col::Crew, key, name, &note, path)
        });
        for m in members.iter().filter(|m| !m.is_empty()) {
            let j = agent(b, m);
            b.edge(i, j);
        }
        i
    };

    for (w, g) in &src.workflows {
        let kept = w.origin != "system" || w.customised;
        let wi = b.node(MapNode {
            workflow: Some(w.id.clone()),
            ..plain(
                Col::Workflow,
                format!("workflow:{}", w.id),
                &w.name,
                if w.enabled { "" } else { "off" },
                kept.then(|| library_fs::path_for(crate::library_files::KIND, &w.slug)),
            )
        });
        for n in &g.nodes {
            match n.kind.as_str() {
                "trigger" => {
                    let s = n.summary();
                    let ti = b.node(plain(
                        Col::Trigger,
                        format!("trigger:{s}"),
                        &s,
                        n.trigger_kind(),
                        None,
                    ));
                    b.edge(ti, wi);
                }
                "crew" => {
                    let c = n.str("crew");
                    let a = n.str("agent");
                    if !c.is_empty() {
                        let ci = crew(&mut b, c);
                        b.edge(wi, ci);
                    } else if !a.is_empty() {
                        let ai = agent(&mut b, a);
                        b.edge(wi, ai);
                    }
                }
                "decision" => {
                    let t = tier(&mut b, "decide");
                    b.edge(wi, t);
                }
                _ => {}
            }
            let t = n.str("tier");
            if models::TIERS.contains(&t) {
                let ti = tier(&mut b, t);
                b.edge(wi, ti);
            }
        }
    }

    // Column order, then label; edges follow the new places.
    let mut order: Vec<usize> = (0..b.nodes.len()).collect();
    order.sort_by(|&x, &y| {
        let (a, c) = (&b.nodes[x], &b.nodes[y]);
        (a.col, a.label.to_lowercase()).cmp(&(c.col, c.label.to_lowercase()))
    });
    let mut place = vec![0; order.len()];
    for (new, &old) in order.iter().enumerate() {
        place[old] = new;
    }
    LibraryMap {
        nodes: order.iter().map(|&i| b.nodes[i].clone()).collect(),
        edges: b.edges.iter().map(|&(x, y)| (place[x], place[y])).collect(),
    }
}

/// The map for the library as it stands.
pub async fn map(core: &Core) -> Result<LibraryMap> {
    let s = core.store();
    let mut src = Sources::default();
    for w in s.workflows(false).await? {
        if w.status == "archived" || w.published_version == 0 {
            continue;
        }
        if let Some(v) = s.workflow_version(&w.id, w.published_version).await?
            && let Ok(g) = Graph::parse(&v.graph_json)
        {
            src.workflows.push((w, g));
        }
    }
    src.crews = s.crews().await?;
    src.agents = s.agent_profiles().await?;
    src.skills = s
        .library_items("skill")
        .await?
        .into_iter()
        .map(|i| i.name)
        .collect();
    let doc = core.settings_doc().await?;
    src.tiers = models::TIERS
        .iter()
        .filter_map(|t| {
            let key = models::tier_setting(t)?;
            let m = doc.values.get(key).and_then(Value::as_str).unwrap_or("");
            Some((t.to_string(), m.to_string()))
        })
        .collect();
    Ok(build(&src))
}

#[cfg(test)]
mod tests;
