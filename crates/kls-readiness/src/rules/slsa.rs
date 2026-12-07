//! SLSA recommendations per repository: where its build track stands
//! (provenance, hosted builder, isolated generator), how its source is
//! protected (branch protection, signed commits), and the next steps to the
//! target level (`security.slsa_min`).
//!
//! The levels are an estimate from what the repository and forge show, not
//! a verification of attestations.

use kls_scan::catalog::{self, Need};
use serde::Serialize;
use serde_json::json;

use crate::facts::{Facts, Remote, Repo};
use crate::lookups::Lookups;
use crate::model::{Out, Remedy, Scope, Severity};
use crate::rules::RuleOpts;

pub const LEVEL: &str = "slsa.level";

/// What a repository shows towards SLSA.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Assessment {
    pub build_level: u8,
    pub ci: bool,
    /// The CI runs on the forge's own runners.
    pub hosted: bool,
    /// Provenance steps found ("uses:actions/attest-build-provenance").
    pub provenance: Vec<String>,
    /// slsa-github-generator: provenance made outside the build job.
    pub isolated_generator: bool,
    pub recent_signed: usize,
    pub recent_total: usize,
    /// None when the forge was not asked or would not say.
    pub protected: Option<bool>,
}

/// The CI system that runs on `forge` itself.
fn native_ci(forge: &str, file_path: &str, system: &str) -> bool {
    match (forge, system) {
        ("github", "github-actions") => file_path.starts_with(".github/"),
        ("gitlab", "gitlab-ci") => true,
        ("gitea", "github-actions") => {
            file_path.starts_with(".gitea/") || file_path.starts_with(".github/")
        }
        ("forgejo" | "codeberg", "github-actions") => {
            file_path.starts_with(".forgejo/") || file_path.starts_with(".github/")
        }
        _ => false,
    }
}

pub fn assess(r: &Repo, m: &Remote, l: &Lookups) -> Assessment {
    let mut a = Assessment::default();
    for file in &r.ci {
        a.ci = true;
        if native_ci(&m.forge, &file.path, &file.system) {
            a.hosted = true;
        }
        for t in &file.tokens {
            if catalog::classify(t) == Need::Provenance && !a.provenance.contains(t) {
                if t.starts_with("uses:slsa-framework/slsa-github-generator") {
                    a.isolated_generator = true;
                }
                a.provenance.push(t.clone());
            }
        }
        // GitLab runners attest artifacts when asked by variable.
        if file.system == "gitlab-ci"
            && file
                .tokens
                .iter()
                .any(|t| t == "var:RUNNER_GENERATE_ARTIFACTS_METADATA")
        {
            a.provenance.push("gitlab:artifact-metadata".into());
        }
    }
    let recent: Vec<_> = r.commits.iter().take(20).collect();
    a.recent_total = recent.len();
    a.recent_signed = recent.iter().filter(|c| c.signed()).count();
    a.protected = l
        .remote(&m.slug())
        .and_then(|x| x.protected)
        .or(m.protected);
    a.build_level = if a.provenance.is_empty() {
        0
    } else if !a.hosted {
        1
    } else if a.isolated_generator {
        3
    } else {
        2
    };
    a
}

fn build_steps(m: &Remote, a: &Assessment, target: u8) -> Vec<Remedy> {
    let mut out = Vec::new();
    if !a.ci {
        out.push(Remedy::link(
            format!(
                "Build in {}'s CI so the forge, not a laptop, produces releases",
                m.host
            ),
            match m.forge.as_str() {
                "github" => "https://docs.github.com/actions/writing-workflows/quickstart",
                "gitlab" => "https://docs.gitlab.com/ci/quick_start/",
                _ => "https://forgejo.org/docs/latest/user/actions/",
            },
        ));
    }
    if a.build_level < 2 || (target >= 3 && a.build_level < 3) {
        match m.forge.as_str() {
            "github" => {
                if target >= 3 {
                    out.push(Remedy::link(
                        "Build L3: generate provenance with slsa-github-generator's isolated reusable workflow",
                        "https://github.com/slsa-framework/slsa-github-generator",
                    ));
                }
                out.push(Remedy::link(
                    "Build L2: add actions/attest-build-provenance after the build step",
                    "https://github.com/actions/attest-build-provenance",
                ));
            }
            "gitlab" => out.push(Remedy::link(
                "Build L2: set RUNNER_GENERATE_ARTIFACTS_METADATA so GitLab runners attest artifacts",
                "https://docs.gitlab.com/ci/runners/configure_runners/#artifact-provenance-metadata",
            )),
            _ => out.push(Remedy::link(
                "Build L2: sign provenance in CI with cosign attest-blob",
                "https://docs.sigstore.dev/cosign/verifying/attestation/",
            )),
        }
    }
    out.push(Remedy::link(
        "SLSA build levels",
        "https://slsa.dev/spec/v1.0/levels",
    ));
    out
}

/// One action per project (forge remote), however many clones of it the
/// machine has: the clone with the latest commit stands for it, and every
/// clone's path is listed.
pub fn eval(f: &Facts, l: &Lookups, o: &RuleOpts, out: &mut Out) {
    let mut projects: std::collections::BTreeMap<String, Vec<(&Repo, &Remote)>> =
        Default::default();
    for (r, m) in f.forge_repos() {
        if m.forge != "bitbucket" {
            projects.entry(m.slug()).or_default().push((r, m));
        }
    }
    let signed_percent = o
        .overrides
        .threshold(LEVEL, crate::overrides::SIGNED_PERCENT)
        .unwrap_or(80) as usize;
    for (slug, clones) in projects {
        let paths: Vec<&str> = clones.iter().map(|(r, _)| r.path.as_str()).collect();
        let latest = |r: &Repo| r.commits.iter().map(|c| c.at_ms).max().unwrap_or(0);
        let Some(&(r, m)) = clones.iter().max_by_key(|(r, _)| latest(r)) else {
            continue;
        };
        let scope = Scope::machine(LEVEL, slug.clone());
        // Only repositories you can change get recommendations; a clone of
        // someone else's project is not yours to fix.
        match l.remote(&m.slug()).and_then(|x| x.can_push).or(m.can_push) {
            Some(true) => {}
            Some(false) => continue,
            None => {
                out.unknown(scope);
                continue;
            }
        }
        let a = assess(r, m, l);
        let mut gaps = Vec::new();
        if a.build_level < o.slsa_target {
            gaps.push(format!("build L{} of L{}", a.build_level, o.slsa_target));
        }
        if a.protected == Some(false) {
            gaps.push("default branch unprotected".to_string());
        }
        if a.recent_total > 0 && a.recent_signed * 100 < a.recent_total * signed_percent {
            gaps.push(format!(
                "{} of {} recent commits signed",
                a.recent_signed, a.recent_total
            ));
        }
        if gaps.is_empty() {
            // Protection unknown: cannot say the repository meets the target.
            if a.protected.is_none() {
                out.unknown(scope);
            }
            continue;
        }
        let mut remedies = build_steps(m, &a, o.slsa_target);
        if a.protected == Some(false) {
            remedies.push(Remedy::link(
                format!(
                    "Protect the default branch on {} (require reviews and signed commits)",
                    m.host
                ),
                match m.forge.as_str() {
                    "github" => format!("https://{}/{}/{}/settings/rules", m.host, m.owner, m.repo),
                    "gitlab" => format!(
                        "https://{}/{}/{}/-/settings/repository#js-protected-branches-settings",
                        m.host, m.owner, m.repo
                    ),
                    _ => format!(
                        "https://{}/{}/{}/settings/branches",
                        m.host, m.owner, m.repo
                    ),
                },
            ));
        }
        out.found(
            scope,
            if a.build_level < o.slsa_target {
                Severity::Medium
            } else {
                Severity::Low
            },
            format!(
                "{}/{} is below SLSA target: {}",
                m.owner,
                m.repo,
                gaps.join(", ")
            ),
            json!({
                "repo": r.path,
                "repos": paths,
                "remote": slug,
                "target": o.slsa_target,
                "assessment": a,
                "gaps": gaps,
            }),
            remedies,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::{CiFile, Commit};
    use crate::lookups::RemoteLookup;
    use crate::rules::test_util::*;

    fn ci(tokens: &[&str]) -> CiFile {
        CiFile {
            path: ".github/workflows/release.yml".into(),
            system: "github-actions".into(),
            tokens: tokens.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn levels_from_ci() {
        let mut r = repo("~/a", "https://github.com/x/a.git");
        let m = r.remotes[0].clone();
        let l = Lookups::default();
        assert_eq!(assess(&r, &m, &l).build_level, 0);
        r.ci = vec![ci(&["uses:actions/attest-build-provenance"])];
        assert_eq!(assess(&r, &m, &l).build_level, 2);
        r.ci = vec![ci(&[
            "uses:slsa-framework/slsa-github-generator/.github/workflows/generator_generic_slsa3.yml",
        ])];
        assert_eq!(assess(&r, &m, &l).build_level, 3);
        r.ci[0].path = "bitbucket-pipelines.yml".into();
        r.ci[0].system = "bitbucket-pipelines".into();
        assert_eq!(assess(&r, &m, &l).build_level, 1);
    }

    #[test]
    fn below_target_is_found_and_meeting_it_needs_protection_known() {
        let mut r = repo("~/a", "https://github.com/x/a.git");
        r.commits = vec![Commit {
            signature: "G".into(),
            ..Default::default()
        }];
        let f = facts(vec![r.clone()]);
        let pushable = |protected: Option<bool>| {
            let mut l = Lookups::default();
            l.remotes.insert(
                "github.com/x/a".into(),
                RemoteLookup {
                    protected,
                    can_push: Some(true),
                    ..Default::default()
                },
            );
            l
        };
        let mut out = Out::default();
        eval(&f, &pushable(None), &RuleOpts::default(), &mut out);
        assert_eq!(
            found(&out.0),
            vec![(LEVEL.into(), "".into(), "github.com/x/a".into())]
        );

        r.ci = vec![ci(&["uses:actions/attest-build-provenance"])];
        let f = facts(vec![r]);
        let mut out = Out::default();
        eval(&f, &pushable(None), &RuleOpts::default(), &mut out);
        assert_eq!(
            unknown(&out.0),
            vec![(LEVEL.into(), "".into(), "github.com/x/a".into())]
        );

        let mut out = Out::default();
        eval(&f, &pushable(Some(true)), &RuleOpts::default(), &mut out);
        assert!(out.0.is_empty());
    }

    #[test]
    fn only_repositories_you_can_push_to_get_recommendations() {
        let r = repo("~/a", "https://github.com/x/a.git");
        let f = facts(vec![r]);
        // Push permission not known yet: no verdict either way.
        let mut out = Out::default();
        eval(&f, &Lookups::default(), &RuleOpts::default(), &mut out);
        assert_eq!(
            unknown(&out.0),
            vec![(LEVEL.into(), "".into(), "github.com/x/a".into())]
        );
        // Someone else's project: nothing to recommend (an open action clears).
        let mut l = Lookups::default();
        l.remotes.insert(
            "github.com/x/a".into(),
            RemoteLookup {
                can_push: Some(false),
                ..Default::default()
            },
        );
        let mut out = Out::default();
        eval(&f, &l, &RuleOpts::default(), &mut out);
        assert!(out.0.is_empty());
    }
}
