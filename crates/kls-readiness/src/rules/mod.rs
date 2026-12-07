//! The readiness rules. Each is a pure function from a machine's facts and
//! main's forge lookups to findings ("this needs doing") and unknowns
//! ("could not tell, leave it"). Anything a rule neither finds nor marks
//! unknown is in order, and reconcile closes its open action.

pub mod forge;
pub mod history;
pub mod identity;
pub mod ingress;
pub mod signing;
pub mod slsa;
pub mod tools;

use crate::facts::Facts;
use crate::lookups::Lookups;
use crate::model::{Out, Outcome};
use crate::overrides::{self, Overrides};
use std::sync::Arc;

/// Rules another crate adds (the recommender, `kls-recommend`): they see the
/// same facts and lookups and their findings go through the same
/// reconcile, so they open, refresh and close like any other action.
/// Every process that ingests reports must register the same set, or
/// reconcile would close the missing rules' actions.
pub type ExtraRules = Box<dyn Fn(&Facts, &Lookups, &RuleOpts) -> Vec<Outcome> + Send + Sync>;

static EXTRA: std::sync::RwLock<Vec<(&'static str, ExtraRules)>> =
    std::sync::RwLock::new(Vec::new());

/// Adds (or, under the same name, replaces) a set of extra rules.
pub fn register(name: &'static str, rules: ExtraRules) {
    let mut v = EXTRA.write().unwrap_or_else(|e| e.into_inner());
    v.retain(|(n, _)| *n != name);
    v.push((name, rules));
}

/// Whether this process evaluates `rule`: a built-in rule, a custom one, or
/// one in a registered extra set (named by its prefix: "recommend" covers
/// "recommend.*").
pub fn evaluated(rule: &str) -> bool {
    RULES.iter().any(|(id, _)| *id == rule)
        || rule.starts_with(crate::custom::PREFIX)
        || EXTRA
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|(n, _)| rule.strip_prefix(n).is_some_and(|r| r.starts_with('.')))
}

/// Rule ids, for docs and filters.
pub const RULES: &[(&str, &str)] = &[
    (
        forge::CLI,
        "Forge CLI installed and signed in for each forge the repositories use",
    ),
    (
        forge::UNREACHABLE,
        "Keleustes can reach each forge the repositories use",
    ),
    (
        forge::UNSUPPORTED,
        "Remotes on forges Keleustes does not support yet",
    ),
    (
        tools::MISSING,
        "Programs the CI definitions use, installed or runnable through a CI runner",
    ),
    (
        tools::RUNNER,
        "A CI runner for steps with no local equivalent",
    ),
    (identity::MISSING, "git user.name and user.email set"),
    (
        identity::UNVERIFIED,
        "Commit email verified on the forge account",
    ),
    (signing::OFF, "Commit signing on"),
    (signing::NO_KEY, "A signing key configured and present"),
    (
        signing::NOT_ON_FORGE,
        "The signing key registered on the forge account",
    ),
    (
        signing::ALLOWED_SIGNERS,
        "SSH signatures verifiable locally",
    ),
    (history::SIGNATURES, "Recent commits signed"),
    (
        slsa::LEVEL,
        "SLSA source and build track level against the target",
    ),
    (
        ingress::ADDRESS,
        "Webhooks point at an address forges can reach",
    ),
    (
        ingress::PERMISSION,
        "Permission to manage each repository's webhook",
    ),
    (ingress::DRIFT, "Webhooks as Keleustes set them"),
    (ingress::UNREACHABLE, "Webhook deliveries arrive"),
];

/// Options the rules take from settings and the library.
#[derive(Clone, Debug)]
pub struct RuleOpts {
    /// SLSA build level to aim for (security.slsa_min, default 2).
    pub slsa_target: u8,
    /// One copy for the whole evaluation, whatever changes meanwhile.
    pub overrides: Arc<Overrides>,
}

impl Default for RuleOpts {
    fn default() -> Self {
        Self {
            slsa_target: 2,
            overrides: Arc::new(overrides::merge(&[]).0),
        }
    }
}

pub fn evaluate(f: &Facts, l: &Lookups, o: &RuleOpts) -> Vec<Outcome> {
    let mut out = Out::default();
    forge::eval(f, l, &mut out);
    tools::eval(f, &mut out);
    identity::eval(f, l, &mut out);
    signing::eval(f, l, &mut out);
    history::eval(f, &mut out);
    slsa::eval(f, l, o, &mut out);
    ingress::eval(l, &mut out);
    out.0 = o.overrides.apply(out.0);
    crate::custom::eval(f, &o.overrides, &mut out);
    for (_, rules) in EXTRA.read().unwrap_or_else(|e| e.into_inner()).iter() {
        out.0.extend(rules(f, l, o));
    }
    out.0
}

/// Shell-quotes a value for a shown command.
pub fn q(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_~".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
pub(crate) mod test_util {
    use crate::facts::*;

    pub fn repo(path: &str, remote: &str) -> Repo {
        let r = kls_scan::git::remote("origin", remote);
        Repo {
            path: path.into(),
            branch: "main".into(),
            remotes: vec![Remote {
                name: r.name,
                url: r.url,
                host: r.host,
                owner: r.owner,
                repo: r.repo,
                forge: r.forge,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    pub fn tool(name: &str) -> Tool {
        Tool {
            name: name.into(),
            ..Default::default()
        }
    }

    pub fn facts(repos: Vec<Repo>) -> Facts {
        Facts {
            machine_key: "m".into(),
            hostname: "box".into(),
            os: "linux".into(),
            local: true,
            repos,
            ..Default::default()
        }
    }

    /// The (rule, repo, subject) of every finding.
    pub fn found(o: &[crate::model::Outcome]) -> Vec<(String, String, String)> {
        o.iter()
            .filter_map(|x| match x {
                crate::model::Outcome::Found(f) => Some((
                    f.scope.rule.clone(),
                    f.scope.repo.clone(),
                    f.scope.subject.clone(),
                )),
                _ => None,
            })
            .collect()
    }

    pub fn unknown(o: &[crate::model::Outcome]) -> Vec<(String, String, String)> {
        o.iter()
            .filter_map(|x| match x {
                crate::model::Outcome::Unknown(s) => {
                    Some((s.rule.clone(), s.repo.clone(), s.subject.clone()))
                }
                _ => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(q("a@b.com"), "a@b.com");
        assert_eq!(q("Ada Lovelace"), "'Ada Lovelace'");
        assert_eq!(q("it's"), r"'it'\''s'");
        assert_eq!(q(""), "''");
    }

    /// Reconcile never closes an action whose rule is not listed here.
    #[test]
    fn every_ingress_rule_is_listed() {
        for r in [
            ingress::ADDRESS,
            ingress::PERMISSION,
            ingress::DRIFT,
            ingress::UNREACHABLE,
        ] {
            assert!(evaluated(r), "{r}");
        }
    }
}
