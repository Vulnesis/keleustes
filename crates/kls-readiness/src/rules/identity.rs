//! git identity: set at all, and an email the forge account has verified
//! (otherwise the forge cannot tie signed commits to the account, and
//! "Verified" never shows).

use serde_json::json;
use std::collections::BTreeMap;

use crate::facts::Facts;
use crate::lookups::Lookups;
use crate::model::{Out, Remedy, Scope, Severity};
use crate::rules::q;

pub const MISSING: &str = "identity.missing";
pub const UNVERIFIED: &str = "identity.unverified";

/// The account settings page where emails are added and verified.
pub fn emails_page(forge: &str, host: &str) -> String {
    match forge {
        "github" => format!("https://{host}/settings/emails"),
        "gitlab" => format!("https://{host}/-/user_settings/profile"),
        _ => format!("https://{host}/user/settings/account"),
    }
}

/// Verified emails on `host`'s account, primary-looking (noreply) last.
fn verified(l: &Lookups, host: &str) -> Vec<String> {
    let mut v: Vec<String> = l
        .account(host)
        .and_then(|a| a.emails.as_ref())
        .map(|e| {
            e.iter()
                .filter(|(_, ok)| *ok)
                .map(|(e, _)| e.clone())
                .collect()
        })
        .unwrap_or_default();
    v.sort_by_key(|e| e.contains("noreply"));
    v
}

pub fn eval(f: &Facts, l: &Lookups, out: &mut Out) {
    // ---- missing -----------------------------------------------------------
    let missing: Vec<&str> = f
        .repos
        .iter()
        .filter(|r| r.git.user_name.trim().is_empty() || r.git.user_email.trim().is_empty())
        .map(|r| r.path.as_str())
        .collect();
    if !missing.is_empty() {
        let g = &f.git_global;
        let suggestion = f
            .forge_repos()
            .find_map(|(_, m)| verified(l, &m.host).into_iter().next());
        let mut remedies = Vec::new();
        if g.user_name.trim().is_empty() {
            remedies.push(Remedy::command(
                "Set your name for every repository",
                "git config --global user.name 'Your Name'",
            ));
        }
        if g.user_email.trim().is_empty() {
            match &suggestion {
                Some(e) => remedies.push(Remedy::fix(
                    format!("Use {e} (verified on your forge account) for every repository"),
                    "git_config",
                    json!({ "scope": "global", "key": "user.email", "value": e }),
                    format!("git config --global user.email {}", q(e)),
                )),
                None => remedies.push(Remedy::command(
                    "Set your email for every repository (use one your forge account has verified)",
                    "git config --global user.email you@example.com",
                )),
            }
        }
        out.found(
            Scope::machine(MISSING, "user"),
            Severity::High,
            format!(
                "git has no author identity for {} {}",
                missing.len(),
                if missing.len() == 1 {
                    "repository"
                } else {
                    "repositories"
                }
            ),
            json!({
                "repos": missing,
                "globalName": g.user_name,
                "globalEmail": g.user_email,
            }),
            remedies,
        );
    }

    // ---- unverified --------------------------------------------------------
    // (email, host) → (forge, repos)
    let mut by: BTreeMap<(String, String), (String, Vec<String>)> = BTreeMap::new();
    for (r, m) in f.forge_repos() {
        let email = r.git.user_email.trim().to_ascii_lowercase();
        if email.is_empty() || m.forge == "bitbucket" {
            continue;
        }
        by.entry((email, m.host.clone()))
            .or_insert_with(|| (m.forge.clone(), Vec::new()))
            .1
            .push(r.path.clone());
    }
    for ((email, host), (forge, repos)) in by {
        let scope = Scope::machine(UNVERIFIED, format!("{email}@{host}"));
        let Some(emails) = l.account(&host).and_then(|a| a.emails.as_ref()) else {
            out.unknown(scope);
            continue;
        };
        if emails.iter().any(|(e, ok)| *ok && *e == email) {
            continue;
        }
        let login = l
            .account(&host)
            .map(|a| a.login.clone())
            .unwrap_or_default();
        let listed = emails.iter().any(|(e, _)| *e == email);
        let mut remedies = vec![Remedy::link(
            if listed {
                format!("Verify {email} on {host}")
            } else {
                format!("Add and verify {email} on {host}")
            },
            emails_page(&forge, &host),
        )];
        for v in verified(l, &host).into_iter().take(3) {
            remedies.push(Remedy::fix(
                format!("Commit as {v} instead (verified on {host})"),
                "git_config",
                json!({ "scope": "global", "key": "user.email", "value": v }),
                format!("git config --global user.email {}", q(&v)),
            ));
        }
        out.found(
            scope,
            Severity::Medium,
            format!("{email} is not a verified email of {login} on {host}"),
            json!({
                "email": email,
                "host": host,
                "account": login,
                "listedUnverified": listed,
                "repos": repos,
                "why": "The forge ties commits to an account by email. Unverified, signed commits show as Unverified and count against SLSA source requirements.",
            }),
            remedies,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lookups::AccountLookup;
    use crate::rules::test_util::*;

    #[test]
    fn missing_identity_suggests_a_verified_email() {
        let f = facts(vec![repo("~/a", "https://github.com/x/a.git")]);
        let mut l = Lookups::default();
        l.accounts.insert(
            "github.com".into(),
            AccountLookup {
                login: "ada".into(),
                emails: Some(vec![("ada@x.com".into(), true)]),
                ..Default::default()
            },
        );
        let mut out = Out::default();
        eval(&f, &l, &mut out);
        assert_eq!(
            found(&out.0),
            vec![(MISSING.into(), "".into(), "user".into())]
        );
        let crate::model::Outcome::Found(fd) = &out.0[0] else {
            panic!()
        };
        assert!(
            fd.remedies
                .iter()
                .any(|r| r.fix == "git_config" && r.args["value"] == "ada@x.com")
        );
    }

    #[test]
    fn unverified_email_is_grouped_and_unknown_without_lookups() {
        let mut a = repo("~/a", "https://github.com/x/a.git");
        a.git.user_name = "Ada".into();
        a.git.user_email = "Ada@Work.com".into();
        let mut b = a.clone();
        b.path = "~/b".into();
        let f = facts(vec![a, b]);

        let mut out = Out::default();
        eval(&f, &Lookups::default(), &mut out);
        assert_eq!(
            unknown(&out.0),
            vec![(
                UNVERIFIED.into(),
                "".into(),
                "ada@work.com@github.com".into()
            )]
        );

        let mut l = Lookups::default();
        l.accounts.insert(
            "github.com".into(),
            AccountLookup {
                login: "ada".into(),
                emails: Some(vec![
                    ("ada@home.com".into(), true),
                    ("ada@work.com".into(), false),
                ]),
                ..Default::default()
            },
        );
        let mut out = Out::default();
        eval(&f, &l, &mut out);
        assert_eq!(
            found(&out.0),
            vec![(
                UNVERIFIED.into(),
                "".into(),
                "ada@work.com@github.com".into()
            )]
        );

        l.accounts.get_mut("github.com").unwrap().emails =
            Some(vec![("ada@work.com".into(), true)]);
        let mut out = Out::default();
        eval(&f, &l, &mut out);
        assert!(out.0.is_empty());
    }
}
