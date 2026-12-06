//! Forge CLIs installed and signed in, forges reachable, forges supported.

use serde_json::json;

use crate::facts::Facts;
use crate::lookups::Lookups;
use crate::model::{Out, Remedy, Scope, Severity};

pub const CLI: &str = "forge.cli";
pub const UNREACHABLE: &str = "forge.unreachable";
pub const UNSUPPORTED: &str = "forge.unsupported";

/// The CLI for a forge, and its kls-forge kind for install hints.
pub fn cli_of(forge: &str) -> Option<kls_forge::CliKind> {
    match forge {
        "github" => Some(kls_forge::CliKind::Gh),
        "gitlab" => Some(kls_forge::CliKind::Glab),
        "gitea" | "forgejo" | "codeberg" => Some(kls_forge::CliKind::Tea),
        _ => None,
    }
}

fn install_remedies(cli: kls_forge::CliKind) -> Vec<Remedy> {
    let mut r: Vec<Remedy> = cli
        .install()
        .iter()
        .map(|(how, cmd)| Remedy::command(format!("Install with {how}"), *cmd))
        .collect();
    r.push(Remedy::link("Install guide", cli.docs_url()));
    r
}

fn login_remedy(cli: &str, host: &str) -> Remedy {
    let command = match cli {
        "gh" => format!("gh auth login --hostname {host} --git-protocol https --web"),
        "glab" => format!("glab auth login --hostname {host}"),
        _ => format!("tea login add --url https://{host}"),
    };
    // Interactive (browser or device code): the person runs it.
    Remedy::command(format!("Sign {cli} in to {host}"), command)
}

/// Repos (paths) whose forge remote is on `host`.
fn repos_on<'a>(f: &'a Facts, host: &str) -> Vec<&'a str> {
    f.forge_repos()
        .filter(|(_, m)| m.host == host)
        .map(|(r, _)| r.path.as_str())
        .collect()
}

pub fn eval(f: &Facts, l: &Lookups, out: &mut Out) {
    for c in &f.forge_clis {
        let scope = Scope::machine(CLI, format!("{}@{}", c.cli, c.host));
        let repos = repos_on(f, &c.host);
        if repos.is_empty() {
            continue;
        }
        let kind = match c.cli.as_str() {
            "gh" => kls_forge::CliKind::Gh,
            "glab" => kls_forge::CliKind::Glab,
            _ => kls_forge::CliKind::Tea,
        };
        if c.note == "not installed" {
            out.found(
                scope,
                Severity::High,
                format!("Install {} to work with {}", c.cli, c.host),
                json!({ "cli": c.cli, "host": c.host, "repos": repos }),
                install_remedies(kind),
            );
        } else if !c.signed_in {
            out.found(
                scope,
                Severity::High,
                format!("Sign {} in to {}", c.cli, c.host),
                json!({ "cli": c.cli, "host": c.host, "version": c.version, "why": c.note, "repos": repos }),
                vec![login_remedy(&c.cli, &c.host)],
            );
        }
    }

    // Hosts main itself cannot reach (no connection, CLI signed out here).
    let mut hosts: Vec<(&str, &str)> = f
        .forge_repos()
        .map(|(_, m)| (m.host.as_str(), m.forge.as_str()))
        .collect();
    hosts.sort();
    hosts.dedup();
    for (host, forge) in hosts {
        if forge == "bitbucket" {
            out.found(
                Scope::machine(UNSUPPORTED, format!("bitbucket@{host}")),
                Severity::Info,
                format!("{host} (Bitbucket) is not supported yet"),
                json!({
                    "host": host,
                    "repos": repos_on(f, host),
                    "why": "Keleustes reads its CI tools, but cannot list pull requests or issues, check sign-in or verify signatures on Bitbucket yet.",
                }),
                vec![Remedy::link("Bitbucket commit signing", "https://support.atlassian.com/bitbucket-cloud/docs/use-ssh-keys-to-sign-commits/")],
            );
            continue;
        }
        if let Some(why) = l.unreachable.get(host) {
            let mut remedies = Vec::new();
            // A GitHub host other than github.com is Enterprise Server.
            let kind = match forge {
                "github" if host != "github.com" => "ghes",
                other => other,
            };
            if host != "github.com" {
                remedies.push(Remedy::command(
                    format!("Connect Keleustes to {host}"),
                    format!("keleustes forge connect --kind {kind} --host {host}"),
                ));
            }
            if let Some(cli) = cli_of(forge) {
                remedies.push(Remedy::command(
                    format!(
                        "Sign {} in to {host} on the Keleustes machine",
                        cli.program()
                    ),
                    format!("keleustes forge login --kind {kind} --host {host}"),
                ));
            }
            out.found(
                Scope::machine(UNREACHABLE, host.to_string()),
                Severity::Medium,
                format!("Keleustes cannot reach {host}"),
                json!({ "host": host, "why": why, "repos": repos_on(f, host) }),
                remedies,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::ForgeCli;
    use crate::rules::test_util::*;

    #[test]
    fn cli_missing_or_signed_out_is_found_once_per_host() {
        let mut f = facts(vec![
            repo("~/a", "https://github.com/x/a.git"),
            repo("~/b", "https://github.com/x/b.git"),
            repo("~/c", "git@gitlab.com:x/c.git"),
            repo("~/d", "https://bitbucket.org/x/d.git"),
        ]);
        f.forge_clis = vec![
            ForgeCli {
                cli: "gh".into(),
                host: "github.com".into(),
                signed_in: false,
                note: "not signed in".into(),
                ..Default::default()
            },
            ForgeCli {
                cli: "glab".into(),
                host: "gitlab.com".into(),
                note: "not installed".into(),
                ..Default::default()
            },
            // No repo uses it: ignored.
            ForgeCli {
                cli: "tea".into(),
                host: "codeberg.org".into(),
                note: "not installed".into(),
                ..Default::default()
            },
        ];
        let mut l = Lookups::default();
        l.unreachable
            .insert("gitlab.com".into(), "no forge connection".into());
        let mut out = Out::default();
        eval(&f, &l, &mut out);
        let got = found(&out.0);
        assert_eq!(
            got,
            vec![
                (CLI.into(), "".into(), "gh@github.com".into()),
                (CLI.into(), "".into(), "glab@gitlab.com".into()),
                (
                    UNSUPPORTED.into(),
                    "".into(),
                    "bitbucket@bitbucket.org".into()
                ),
                (UNREACHABLE.into(), "".into(), "gitlab.com".into()),
            ]
        );
    }

    #[test]
    fn signed_in_cli_is_in_order() {
        let mut f = facts(vec![repo("~/a", "https://github.com/x/a.git")]);
        f.forge_clis = vec![ForgeCli {
            cli: "gh".into(),
            host: "github.com".into(),
            signed_in: true,
            ..Default::default()
        }];
        let mut out = Out::default();
        eval(&f, &Lookups::default(), &mut out);
        assert!(out.0.is_empty());
    }
}
