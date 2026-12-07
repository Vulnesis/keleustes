//! Workflows and the builtin agents and crews in the library folder
//! (docs/library.md), added to `kls_core::library_fs` by [`register`].
//!
//! - `workflows/<slug>.yaml`: a workflow's published version (name,
//!   description, enabled, graph). An edit on disk is saved as a draft and
//!   published, through the same checks as the editor; deleting the file
//!   archives the workflow. Drafts stay in the app. A default the factory
//!   seeded is a file once a person has changed it.
//! - `builtin/agents/<name>.md`, `builtin/crews/<name>.yaml`: read-only
//!   copies of the builtin catalogue, rewritten on every pass. Copy one to
//!   `agents/` or `crews/` to make your own.

use crate::graph::Graph;
use crate::ops;
use crate::validate::{self, Invalid, Mode};
use anyhow::{Context, Result, anyhow, bail};
use kls_core::Core;
use kls_core::engine::kinds;
use kls_core::library_fs::{self, FileKind};
use kls_store::vault::{AgentProfile, Crew, CrewMember};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

pub const KIND: &str = "workflow";

/// Adds workflows and the builtin copies to the library folder.
pub fn register() {
    library_fs::register(Arc::new(Workflows));
    library_fs::register_builtins("engine", Arc::new(builtins));
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkflowFile {
    name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    description: String,
    #[serde(default = "yes")]
    enabled: bool,
    graph: Value,
}

fn yes() -> bool {
    true
}

/// The file for a workflow and its published graph.
pub fn render(name: &str, description: &str, enabled: bool, graph_json: &str) -> String {
    let graph: Value = serde_json::from_str(graph_json).unwrap_or(Value::Null);
    let f = WorkflowFile {
        name: name.to_string(),
        description: description.to_string(),
        enabled,
        graph,
    };
    format!(
        "# A Keleustes workflow (docs/library.md). Saving publishes a new version.\n{}",
        serde_norway::to_string(&f).unwrap_or_default()
    )
}

fn parse(text: &str) -> Result<(WorkflowFile, Graph)> {
    let f: WorkflowFile =
        serde_norway::from_str(text).context("the workflow file is not valid YAML")?;
    let g = Graph::parse(&f.graph.to_string()).context("the graph is not a workflow graph")?;
    Ok((f, g))
}

/// Whether the file is a workflow of its own: a person's, or a seeded
/// default a person changed (the others follow the catalogue).
fn kept(w: &kls_store::engine::Workflow) -> bool {
    w.status != "archived" && w.published_version > 0 && (w.origin != "system" || w.customised)
}

/// The workflow a file replaces: the one it was synced with, else the one
/// its file name names.
async fn find(
    core: &Core,
    slug: &str,
    known_id: Option<&str>,
) -> Result<Option<kls_store::engine::Workflow>> {
    let s = core.store();
    if let Some(id) = known_id
        && let Some(w) = s.workflow(id).await?
    {
        return Ok(Some(w));
    }
    s.workflow(slug).await
}

struct Workflows;

#[async_trait::async_trait]
impl FileKind for Workflows {
    fn kind(&self) -> &'static str {
        KIND
    }
    fn dir(&self) -> &'static str {
        "workflows"
    }
    fn ext(&self) -> &'static str {
        "yaml"
    }

    async fn held(&self, core: &Core) -> Result<Vec<(String, String, String)>> {
        let s = core.store();
        let mut out = Vec::new();
        for w in s.workflows(false).await?.into_iter().filter(kept) {
            if let Some(v) = s.workflow_version(&w.id, w.published_version).await? {
                let text = render(&w.name, &w.description, w.enabled, &v.graph_json);
                out.push((w.id, w.slug, text));
            }
        }
        Ok(out)
    }

    async fn check(
        &self,
        core: &Core,
        name: &str,
        text: &str,
        known_id: Option<&str>,
    ) -> Result<()> {
        let (f, g) = parse(text)?;
        if f.name.trim().is_empty() {
            bail!("give the workflow a name");
        }
        match find(core, name, known_id).await? {
            Some(w) if w.status == "archived" => {
                bail!("the workflow {name} is archived; restore it in the app first")
            }
            None if name.starts_with(ops::SYSTEM_SLUG_PREFIX) => bail!(
                "\"{}\" is kept for the factory's default workflows; pick another name",
                ops::SYSTEM_SLUG_PREFIX
            ),
            _ => {}
        }
        let issues = validate::validate(&g, Mode::Publish);
        if validate::has_errors(&issues) {
            return Err(Invalid(issues).into());
        }
        Ok(())
    }

    /// Runs after [`FileKind::check`].
    async fn apply(
        &self,
        core: &Core,
        name: &str,
        text: &str,
        known_id: Option<&str>,
    ) -> Result<String> {
        let (f, g) = parse(text)?;
        let s = core.store();
        let w = match find(core, name, known_id).await? {
            Some(w) => w,
            None => {
                let w = ops::create_workflow(
                    core,
                    ops::NewWorkflow {
                        name: f.name.clone(),
                        slug: Some(name.to_string()),
                        description: f.description.clone(),
                        template_id: String::new(),
                        graph: Some(g),
                    },
                )
                .await
                .map_err(|e| anyhow!("{e:#}"))?;
                ops::publish(core, &w.id, w.draft_version.max(1), "created on disk")
                    .await
                    .map_err(|e| anyhow!("{e:#}"))?;
                if !f.enabled {
                    ops::set_workflow_enabled(core, &w.id, false).await?;
                }
                return Ok(w.id);
            }
        };
        if f.name != w.name || f.description != w.description {
            ops::rename_workflow(core, &w.id, &f.name, &f.description).await?;
        }
        let current = match w.published_version {
            0 => None,
            v => s.workflow_version(&w.id, v).await?,
        };
        let same = current
            .as_ref()
            .and_then(|v| Graph::parse(&v.graph_json).ok())
            .is_some_and(|c| c.to_json() == g.to_json());
        if !same {
            let revision = match w.draft_version {
                0 => 0,
                d => s
                    .workflow_version(&w.id, d)
                    .await?
                    .map(|v| v.revision)
                    .unwrap_or(0),
            };
            let saved = ops::save_draft(core, &w.id, revision, &g)
                .await
                .map_err(|e| anyhow!("{e:#}"))?;
            ops::publish(core, &w.id, saved.version, "edited on disk")
                .await
                .map_err(|e| anyhow!("{e:#}"))?;
        }
        if f.enabled != w.enabled {
            ops::set_workflow_enabled(core, &w.id, f.enabled).await?;
        }
        Ok(w.id)
    }

    async fn remove(&self, core: &Core, id: &str) -> Result<bool> {
        ops::archive_workflow(core, id, false).await?;
        Ok(true)
    }

    fn touches(&self, event_kind: &str) -> bool {
        matches!(
            event_kind,
            kinds::WORKFLOW_PUBLISHED | kinds::WORKFLOW_UPDATED | kinds::WORKFLOW_ARCHIVED
        )
    }
}

/// The builtin agents and crews as library files.
pub fn builtins() -> Vec<(String, String)> {
    let mut out = vec![(
        "README.md".to_string(),
        "# Builtin agents, crews and recommendation rules\n\nRead-only copies of what Keleustes ships, rewritten on every sync. Copy an\nagent or crew into `agents/` or `crews/` at the top of the library to make\nit your own: yours is used in place of the builtin with that name. Rules\nin `recommendations/` replace a built-in rule with the same id.\n".to_string(),
    )];
    for p in crate::catalogue::profiles() {
        let mut meta = p.clone();
        meta.name.clear();
        meta.description.clear();
        meta.display_name.clear();
        meta.system_prompt.clear();
        meta.tools.clear();
        meta.provider.clear();
        meta.model.clear();
        let a = AgentProfile {
            name: p.name.clone(),
            display_name: p.display_name.clone(),
            description: p.description.clone(),
            prompt: p.system_prompt.clone(),
            provider: p.provider.clone(),
            model: p.model.clone(),
            tools: p.tools.clone(),
            meta_json: meta.to_json(),
            ..Default::default()
        };
        let path = library_fs::path_for(kls_core::vault::AGENT_KIND, &a.name);
        out.push((path, library_fs::render_agent(&a)));
    }
    for c in crate::catalogue::crews() {
        let crew = Crew {
            name: c.name.clone(),
            description: c.description.clone(),
            process: "parallel".into(),
            members: c
                .members
                .iter()
                .map(|m| CrewMember {
                    agent: m.profile.clone(),
                    role: String::new(),
                    count: m.replicas.max(1),
                    model: String::new(),
                })
                .collect(),
            ..Default::default()
        };
        let path = library_fs::path_for(kls_core::vault::CREW_KIND, &crew.name);
        out.push((path, library_fs::render_crew(&crew)));
    }
    out
}

#[cfg(test)]
mod tests;
