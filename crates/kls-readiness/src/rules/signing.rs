//! Commit signing: on, with a key that exists, registered on the forge
//! account (so the forge shows "Verified"), and verifiable locally.
//! Keleustes recommends SSH signing keys: one key type every supported
//! forge verifies, and `ssh-keygen` is everywhere git is.

use serde_json::json;
use std::collections::BTreeMap;

use crate::facts::{Facts, GitConfig, Key};
use crate::lookups::Lookups;
use crate::model::{Out, Remedy, Scope, Severity};
use crate::rules::q;

pub const OFF: &str = "signing.off";
pub const NO_KEY: &str = "signing.no_key";
pub const NOT_ON_FORGE: &str = "signing.not_on_forge";
pub const ALLOWED_SIGNERS: &str = "signing.allowed_signers";

/// Where Keleustes suggests the new signing key lives.
pub const NEW_KEY: &str = "~/.ssh/id_ed25519_signing";
/// The allowed signers file Keleustes suggests.
pub const ALLOWED_FILE: &str = "~/.config/git/allowed_signers";

/// An SSH key that looks meant for signing, else any ed25519 key.
fn best_ssh_key(keys: &[Key]) -> Option<&Key> {
    let ssh: Vec<&Key> = keys.iter().filter(|k| k.kind == "ssh").collect();
    ssh.iter()
        .find(|k| k.path.contains("sign"))
        .or_else(|| ssh.iter().find(|k| k.algorithm == "ssh-ed25519"))
        .or_else(|| ssh.first())
        .copied()
}

fn generate_remedy(email: &str) -> Remedy {
    let comment = if email.is_empty() {
        "git signing".to_string()
    } else {
        email.to_string()
    };
    Remedy::fix(
        "Create an SSH signing key (no passphrase; run the command yourself to set one)",
        "ssh_keygen",
        json!({ "path": NEW_KEY, "comment": comment }),
        format!("ssh-keygen -t ed25519 -C {} -f {NEW_KEY}", q(&comment)),
    )
}

/// Turns signing on with an SSH key at `pubkey`.
fn configure_remedy(scope: &str, repo: &str, pubkey: &str) -> Remedy {
    let at = if scope == "global" {
        "--global".to_string()
    } else {
        format!("-C {} config --local", q(repo))
    };
    let cmd = if scope == "global" {
        format!(
            "git config --global gpg.format ssh && git config --global user.signingkey {pubkey} && \
             git config --global commit.gpgsign true && git config --global tag.gpgsign true"
        )
    } else {
        format!(
            "git {at} gpg.format ssh && git {at} user.signingkey {pubkey} && git {at} commit.gpgsign true"
        )
    };
    Remedy::fix(
        format!("Sign commits with {pubkey}"),
        "enable_signing",
        json!({ "scope": scope, "repo": repo, "key": pubkey }),
        cmd,
    )
}

fn upload_remedy(forge: &str, host: &str, pubkey: &str) -> Remedy {
    match forge {
        "github" => Remedy::fix(
            format!("Register {pubkey} as a signing key on {host}"),
            "upload_signing_key",
            json!({ "cli": "gh", "host": host, "key": pubkey }),
            format!(
                "GH_HOST={host} gh ssh-key add {pubkey} --type signing --title 'git signing (keleustes)'"
            ),
        ),
        "gitlab" => Remedy::fix(
            format!("Register {pubkey} as a signing key on {host}"),
            "upload_signing_key",
            json!({ "cli": "glab", "host": host, "key": pubkey }),
            format!(
                "GITLAB_HOST={host} glab ssh-key add {pubkey} --title 'git signing (keleustes)' --usage-type signing"
            ),
        ),
        _ => Remedy::link(
            format!("Add {pubkey} under SSH keys on {host}"),
            format!("https://{host}/user/settings/keys"),
        ),
    }
}

/// The signing setup a repository ends up with.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Setup {
    format: String,
    key: String,
    fingerprint: String,
}

fn setup(g: &GitConfig) -> Setup {
    Setup {
        format: g.format().to_string(),
        key: g.signing_key.clone(),
        fingerprint: g.signing_key_fingerprint.clone(),
    }
}

/// Repository paths, and (forge, host) pairs.
type ReposAndHosts = (Vec<String>, Vec<(String, String)>);

pub fn eval(f: &Facts, l: &Lookups, out: &mut Out) {
    let email = f.git_global.user_email.clone();
    let best = best_ssh_key(&f.keys);
    let pubkey = |k: Option<&Key>| {
        k.map(|k| k.path.clone())
            .unwrap_or_else(|| format!("{NEW_KEY}.pub"))
    };

    // ---- off ---------------------------------------------------------------
    let off: Vec<&str> = f
        .forge_repos()
        .filter(|(r, _)| !r.git.commit_gpgsign)
        .map(|(r, _)| r.path.as_str())
        .collect();
    if !f.git_global.commit_gpgsign {
        if !off.is_empty() {
            let mut remedies = Vec::new();
            if best.is_none() {
                remedies.push(generate_remedy(&email));
            }
            remedies.push(configure_remedy("global", "", &pubkey(best)));
            out.found(
                Scope::machine(OFF, "global"),
                Severity::High,
                format!("Commits are not signed in {} {}", off.len(), if off.len() == 1 { "repository" } else { "repositories" }),
                json!({
                    "repos": off,
                    "suggestedKey": best.map(|k| &k.path),
                    "why": "Unsigned commits cannot be tied to you. SLSA source track and most forge rulesets expect signed commits.",
                }),
                remedies,
            );
        }
    } else {
        // Signing is on globally; a repository that turns it off locally.
        for p in off {
            out.found(
                Scope::repo(OFF, p, "local"),
                Severity::Medium,
                format!("{p} turns commit signing off"),
                json!({ "repo": p }),
                vec![Remedy::fix(
                    "Use the global setting (signing on)",
                    "git_config",
                    json!({ "scope": "local", "repo": p, "key": "commit.gpgsign", "unset": true }),
                    format!("git -C {} config --local --unset commit.gpgsign", q(p)),
                )],
            );
        }
    }

    // ---- no key / not on forge / allowed signers ---------------------------
    // Setups in use by repositories that sign, with their repos and hosts.
    let mut setups: BTreeMap<Setup, ReposAndHosts> = BTreeMap::new();
    for (r, m) in f.forge_repos() {
        if !r.git.commit_gpgsign {
            continue;
        }
        let e = setups.entry(setup(&r.git)).or_default();
        e.0.push(r.path.clone());
        let h = (m.forge.clone(), m.host.clone());
        if !e.1.contains(&h) {
            e.1.push(h);
        }
    }
    let gpg_keys = f.keys.iter().filter(|k| k.kind == "openpgp").count();
    for (s, (repos, hosts)) in &setups {
        let subject = format!("{}:{}", s.format, s.key);
        match s.format.as_str() {
            "ssh" => {
                if s.key.is_empty() || s.fingerprint.is_empty() {
                    let mut remedies = Vec::new();
                    if best.is_none() {
                        remedies.push(generate_remedy(&email));
                    }
                    remedies.push(configure_remedy("global", "", &pubkey(best)));
                    out.found(
                        Scope::machine(NO_KEY, subject.clone()),
                        Severity::High,
                        if s.key.is_empty() {
                            "SSH signing is on but no signing key is set".to_string()
                        } else {
                            format!("The SSH signing key {} cannot be read", s.key)
                        },
                        json!({ "key": s.key, "repos": repos }),
                        remedies,
                    );
                    continue;
                }
                for (forge, host) in hosts {
                    if forge == "bitbucket" {
                        continue;
                    }
                    let scope = Scope::machine(NOT_ON_FORGE, format!("{}@{host}", s.fingerprint));
                    let Some(keys) = l.account(host).and_then(|a| a.signing_keys.as_ref()) else {
                        out.unknown(scope);
                        continue;
                    };
                    if keys.contains(&s.fingerprint) {
                        continue;
                    }
                    let pubpath = if s.key.ends_with(".pub") || s.key.starts_with("key::") {
                        s.key.clone()
                    } else {
                        format!("{}.pub", s.key)
                    };
                    let on_host: Vec<&String> = repos
                        .iter()
                        .filter(|p| {
                            f.repos.iter().any(|r| {
                                &r.path == *p && r.forge_remote().is_some_and(|m| &m.host == host)
                            })
                        })
                        .collect();
                    out.found(
                        scope,
                        Severity::High,
                        format!("Your signing key is not registered on {host}"),
                        json!({
                            "fingerprint": s.fingerprint,
                            "key": s.key,
                            "host": host,
                            "account": l.account(host).map(|a| a.login.clone()),
                            "repos": on_host,
                            "why": "The forge shows signed commits as Unverified until the key is on the author's account.",
                        }),
                        vec![upload_remedy(forge, host, &pubpath)],
                    );
                }
                let allowed = f
                    .repos
                    .iter()
                    .find(|r| repos.contains(&r.path))
                    .map(|r| r.git.allowed_signers_file.clone())
                    .unwrap_or_default();
                if allowed.is_empty() {
                    let pubpath = if s.key.ends_with(".pub") {
                        s.key.clone()
                    } else {
                        format!("{}.pub", s.key)
                    };
                    let who = if email.is_empty() {
                        "you@example.com".to_string()
                    } else {
                        email.clone()
                    };
                    out.found(
                        Scope::machine(ALLOWED_SIGNERS, s.fingerprint.clone()),
                        Severity::Low,
                        "git cannot check SSH signatures locally".to_string(),
                        json!({
                            "fingerprint": s.fingerprint,
                            "why": "Without gpg.ssh.allowedSignersFile, `git log --show-signature` and Keleustes' history check cannot tell good signatures from bad.",
                        }),
                        vec![Remedy::fix(
                            format!("Trust {pubpath} for {who}"),
                            "allowed_signers",
                            json!({ "email": who, "key": pubpath, "file": ALLOWED_FILE }),
                            format!(
                                "mkdir -p ~/.config/git && echo \"{who} namespaces=\\\"git\\\" $(cat {pubpath})\" >> {ALLOWED_FILE} && \
                                 git config --global gpg.ssh.allowedSignersFile {ALLOWED_FILE}"
                            ),
                        )],
                    );
                }
            }
            "openpgp" if !f.has("gpg") || (s.key.is_empty() && gpg_keys == 0) => {
                let mut remedies = vec![];
                if best.is_none() {
                    remedies.push(generate_remedy(&email));
                }
                remedies.push(configure_remedy("global", "", &pubkey(best)));
                out.found(
                    Scope::machine(NO_KEY, subject),
                    Severity::High,
                    if f.has("gpg") {
                        "OpenPGP signing is on but gpg has no secret key".to_string()
                    } else {
                        "OpenPGP signing is on but gpg is not installed".to_string()
                    },
                    json!({ "repos": repos, "gpgInstalled": f.has("gpg") }),
                    remedies,
                );
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lookups::AccountLookup;
    use crate::rules::test_util::*;

    fn key() -> Key {
        Key {
            kind: "ssh".into(),
            fingerprint: "SHA256:abc".into(),
            path: "~/.ssh/id_ed25519.pub".into(),
            algorithm: "ssh-ed25519".into(),
            comment: String::new(),
        }
    }

    #[test]
    fn signing_off_globally_offers_an_existing_key() {
        let mut f = facts(vec![repo("~/a", "https://github.com/x/a.git")]);
        f.keys = vec![key()];
        let mut out = Out::default();
        eval(&f, &Lookups::default(), &mut out);
        assert_eq!(
            found(&out.0),
            vec![(OFF.into(), "".into(), "global".into())]
        );
        let crate::model::Outcome::Found(fd) = &out.0[0] else {
            panic!()
        };
        assert_eq!(fd.remedies.len(), 1);
        assert_eq!(fd.remedies[0].args["key"], "~/.ssh/id_ed25519.pub");
    }

    #[test]
    fn no_key_means_generate_first() {
        let f = facts(vec![repo("~/a", "https://github.com/x/a.git")]);
        let mut out = Out::default();
        eval(&f, &Lookups::default(), &mut out);
        let crate::model::Outcome::Found(fd) = &out.0[0] else {
            panic!()
        };
        assert_eq!(fd.remedies[0].fix, "ssh_keygen");
        assert_eq!(fd.remedies[1].args["key"], format!("{NEW_KEY}.pub"));
    }

    #[test]
    fn key_must_be_on_the_forge_and_allowed_locally() {
        let mut a = repo("~/a", "https://github.com/x/a.git");
        a.git.commit_gpgsign = true;
        a.git.gpg_format = "ssh".into();
        a.git.signing_key = "~/.ssh/id_ed25519.pub".into();
        a.git.signing_key_fingerprint = "SHA256:abc".into();
        let mut f = facts(vec![a]);
        f.git_global = f.repos[0].git.clone();

        let mut out = Out::default();
        eval(&f, &Lookups::default(), &mut out);
        assert_eq!(
            unknown(&out.0),
            vec![(
                NOT_ON_FORGE.into(),
                "".into(),
                "SHA256:abc@github.com".into()
            )]
        );
        assert_eq!(
            found(&out.0),
            vec![(ALLOWED_SIGNERS.into(), "".into(), "SHA256:abc".into())]
        );

        let mut l = Lookups::default();
        l.accounts.insert(
            "github.com".into(),
            AccountLookup {
                signing_keys: Some(vec![]),
                ..Default::default()
            },
        );
        let mut out = Out::default();
        eval(&f, &l, &mut out);
        assert!(found(&out.0).contains(&(
            NOT_ON_FORGE.into(),
            "".into(),
            "SHA256:abc@github.com".into()
        )));

        l.accounts.get_mut("github.com").unwrap().signing_keys = Some(vec!["SHA256:abc".into()]);
        f.repos[0].git.allowed_signers_file = "~/.config/git/allowed_signers".into();
        let mut out = Out::default();
        eval(&f, &l, &mut out);
        assert!(out.0.is_empty(), "{:?}", found(&out.0));
    }

    #[test]
    fn local_override_off_is_per_repo() {
        let mut a = repo("~/a", "https://github.com/x/a.git");
        a.git.commit_gpgsign = false;
        let mut f = facts(vec![a]);
        f.git_global.commit_gpgsign = true;
        let mut out = Out::default();
        eval(&f, &Lookups::default(), &mut out);
        assert_eq!(
            found(&out.0),
            vec![(OFF.into(), "~/a".into(), "local".into())]
        );
    }
}
