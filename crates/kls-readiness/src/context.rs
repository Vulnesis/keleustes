//! What a repository is built with, and the machine's firewall and cloud
//! wiring, as rule facts (mirrors of `ReadinessRepoContext` and
//! `ReadinessMachineContext`). The recommender reads these to choose
//! contextual hooks, workflows, agents and skills.

use kls_core::repo_profile::{self, RepoProfile};
use kls_scan::pb;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Language {
    pub name: String,
    pub files: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Manifest {
    pub path: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub ecosystem: String,
    pub lock: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IacFile {
    pub kind: String,
    pub path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TestSuite {
    pub name: String,
    pub ecosystem: String,
    pub framework: String,
    pub command: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Linter {
    pub name: String,
    pub tool: String,
    pub ecosystem: String,
    pub marker: String,
    pub command: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScannerConfig {
    pub tool: String,
    pub path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Hook {
    pub event: String,
    pub source: String,
    pub tokens: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitHooks {
    pub hooks_path: String,
    pub managers: Vec<String>,
    pub hooks: Vec<Hook>,
}

impl GitHooks {
    /// The hooks configured for `event`, from any source.
    pub fn for_event<'a>(&'a self, event: &'a str) -> impl Iterator<Item = &'a Hook> + 'a {
        self.hooks.iter().filter(move |h| h.event == event)
    }

    /// Whether any hook for `event` runs a program matching `pred`.
    pub fn runs(&self, event: &str, pred: impl Fn(&str) -> bool) -> bool {
        self.for_event(event)
            .any(|h| h.tokens.iter().any(|t| pred(t)))
    }
}

/// What a repository is built with.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RepoContext {
    pub languages: Vec<Language>,
    pub manifests: Vec<Manifest>,
    pub iac: Vec<IacFile>,
    pub test_suites: Vec<TestSuite>,
    pub linters: Vec<Linter>,
    pub scanners: Vec<ScannerConfig>,
    pub hooks: GitHooks,
    pub clouds: Vec<String>,
    pub package_firewall: Vec<String>,
    pub vulnesis_config: bool,
    pub files: u32,
    pub truncated: bool,
    /// Whether the reporter sent a context at all (older reporters do not).
    pub known: bool,
}

impl RepoContext {
    /// Package ecosystems with a dependency manifest (not CI, shell or
    /// container files), sorted.
    pub fn ecosystems(&self) -> Vec<&str> {
        let mut v: Vec<&str> = self
            .manifests
            .iter()
            .map(|m| m.ecosystem.as_str())
            .filter(|e| !NON_PACKAGE.contains(e))
            .collect();
        v.sort();
        v.dedup();
        v
    }

    pub fn iac_kinds(&self) -> Vec<&str> {
        let mut v: Vec<&str> = self.iac.iter().map(|f| f.kind.as_str()).collect();
        v.sort();
        v.dedup();
        v
    }

    pub fn has_scanner(&self, tool: &str) -> bool {
        self.scanners.iter().any(|s| s.tool == tool)
    }

    /// The repository profile the engine's trigger conditions match
    /// (`ProfileMatch`), derived from a local scan.
    pub fn profile(&self, ci: &[crate::facts::CiFile]) -> RepoProfile {
        let mut paths: Vec<String> = self
            .manifests
            .iter()
            .map(|m| m.path.clone())
            .chain(self.iac.iter().map(|f| f.path.clone()))
            .chain(self.scanners.iter().map(|s| s.path.clone()))
            .chain(ci.iter().map(|c| c.path.clone()))
            .collect();
        if self.vulnesis_config {
            paths.push(".vulnesis/config.yaml".into());
        }
        paths.sort();
        paths.dedup();
        let top = self.languages.first().map_or("", |l| l.name.as_str());
        let mut p = repo_profile::from_files(&paths, top);
        for l in &self.languages {
            if !p.languages.contains(&l.name) {
                p.languages.push(l.name.clone());
            }
        }
        for s in &self.test_suites {
            let r = if s.framework.is_empty() {
                &s.name
            } else {
                &s.framework
            };
            if !p.test_runners.contains(r) {
                p.test_runners.push(r.clone());
            }
        }
        p.files = self.files as usize;
        p.truncated = self.truncated;
        p
    }
}

/// Manifest ecosystems that are not package registries.
const NON_PACKAGE: &[&str] = &[
    "ci",
    "shell",
    "docker",
    "helm",
    "kubernetes",
    "terraform",
    "github-actions",
];

/// The machine's firewall and cloud wiring.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MachineContext {
    pub package_firewall: Vec<String>,
    pub ai_firewall: Vec<String>,
    pub clouds: Vec<String>,
    /// Coding harnesses, with the names of the agents and skills in each.
    pub harnesses: Vec<Harness>,
    /// The Vulnesis products a belai host on the machine reports.
    pub products: Vec<Product>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Product {
    /// "cli", "package_firewall", "ai_firewall", ...
    pub id: String,
    /// "absent", "installed", "configured", "active", ...
    pub state: String,
    pub version: String,
    /// The ecosystems or clients it is on for.
    pub on: Vec<String>,
}

impl From<&kls_core::hosts::ProductStatus> for Product {
    fn from(p: &kls_core::hosts::ProductStatus) -> Self {
        let on = p.parts.iter().filter(|t| t.on);
        Self {
            id: p.product.clone(),
            state: p.state.clone(),
            version: p.version.clone(),
            on: on.map(|t| t.id.clone()).collect(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Harness {
    pub id: String,
    pub agents: Vec<String>,
    pub skills: Vec<String>,
}

impl From<&pb::ReadinessMachineContext> for MachineContext {
    fn from(m: &pb::ReadinessMachineContext) -> Self {
        Self {
            package_firewall: m.package_firewall.clone(),
            ai_firewall: m.ai_firewall.clone(),
            clouds: m.clouds.clone(),
            harnesses: m
                .harnesses
                .iter()
                .map(|h| Harness {
                    id: h.id.clone(),
                    agents: h.agents.clone(),
                    skills: h.skills.clone(),
                })
                .collect(),
            products: Vec::new(),
        }
    }
}

impl From<&pb::ReadinessRepoContext> for RepoContext {
    fn from(c: &pb::ReadinessRepoContext) -> Self {
        let h = c.hooks.clone().unwrap_or_default();
        Self {
            languages: c
                .languages
                .iter()
                .map(|l| Language {
                    name: l.name.clone(),
                    files: l.files,
                })
                .collect(),
            manifests: c
                .manifests
                .iter()
                .map(|m| Manifest {
                    path: m.path.clone(),
                    kind: m.r#type.clone(),
                    ecosystem: m.ecosystem.clone(),
                    lock: m.lock,
                })
                .collect(),
            iac: c
                .iac
                .iter()
                .map(|f| IacFile {
                    kind: f.kind.clone(),
                    path: f.path.clone(),
                })
                .collect(),
            test_suites: c
                .test_suites
                .iter()
                .map(|s| TestSuite {
                    name: s.name.clone(),
                    ecosystem: s.ecosystem.clone(),
                    framework: s.framework.clone(),
                    command: s.command.clone(),
                })
                .collect(),
            linters: c
                .linters
                .iter()
                .map(|l| Linter {
                    name: l.name.clone(),
                    tool: l.tool.clone(),
                    ecosystem: l.ecosystem.clone(),
                    marker: l.marker.clone(),
                    command: l.command.clone(),
                })
                .collect(),
            scanners: c
                .scanners
                .iter()
                .map(|s| ScannerConfig {
                    tool: s.tool.clone(),
                    path: s.path.clone(),
                })
                .collect(),
            hooks: GitHooks {
                hooks_path: h.hooks_path,
                managers: h.managers,
                hooks: h
                    .hooks
                    .into_iter()
                    .map(|x| Hook {
                        event: x.event,
                        source: x.source,
                        tokens: x.tokens,
                    })
                    .collect(),
            },
            clouds: c.clouds.clone(),
            package_firewall: c.package_firewall.clone(),
            vulnesis_config: c.vulnesis_config,
            files: c.files,
            truncated: c.truncated,
            known: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_profile_matches_what_the_forge_refresh_would_find() {
        let c = RepoContext {
            languages: vec![Language {
                name: "typescript".into(),
                files: 9,
            }],
            manifests: vec![
                Manifest {
                    path: "package.json".into(),
                    kind: "package.json".into(),
                    ecosystem: "npm".into(),
                    lock: false,
                },
                Manifest {
                    path: "pnpm-lock.yaml".into(),
                    kind: "pnpm-lock.yaml".into(),
                    ecosystem: "npm".into(),
                    lock: true,
                },
                Manifest {
                    path: "Dockerfile".into(),
                    kind: "Dockerfile".into(),
                    ecosystem: "docker".into(),
                    lock: false,
                },
            ],
            iac: vec![IacFile {
                kind: "terraform".into(),
                path: "infra/main.tf".into(),
            }],
            test_suites: vec![TestSuite {
                name: "node".into(),
                framework: "vitest".into(),
                ..Default::default()
            }],
            vulnesis_config: true,
            known: true,
            ..Default::default()
        };
        assert_eq!(c.ecosystems(), vec!["npm"]);
        let p = c.profile(&[crate::facts::CiFile {
            path: ".github/workflows/ci.yml".into(),
            ..Default::default()
        }]);
        for s in [
            "dockerfile",
            "terraform",
            "github-workflows",
            "vulnetix-config",
        ] {
            assert!(p.signals.iter().any(|x| x == s), "{s} in {:?}", p.signals);
        }
        assert!(
            p.package_managers.iter().any(|x| x == "pnpm"),
            "{:?}",
            p.package_managers
        );
        assert!(p.languages.iter().any(|x| x == "typescript"));
        assert!(p.test_runners.iter().any(|x| x == "vitest"));
    }
}
