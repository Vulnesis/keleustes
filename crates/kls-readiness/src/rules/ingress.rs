//! Webhooks Keleustes added (docs/webhooks.md): still as it left them, the
//! forge's deliveries arriving, and an address a forge can reach. Silent
//! while deliveries are off, and about repositories without a webhook.

use kls_forge::ingress::reconcile::{Action, Need, Step, refresh};
use serde_json::json;

use super::q;
use crate::lookups::Lookups;
use crate::model::{Out, Remedy, Scope, Severity};

pub const ADDRESS: &str = "ingress.address";
pub const DRIFT: &str = "ingress.drift";
pub const PERMISSION: &str = "ingress.permission";
pub const UNREACHABLE: &str = "ingress.unreachable";

const DOCS: &str = "https://github.com/Vulnesis/keleustes/blob/main/docs/webhooks.md";

pub fn eval(l: &Lookups, out: &mut Out) {
    let Some(w) = &l.webhooks else { return };
    if let Some(why) = &w.private_address {
        out.found(
            Scope::machine(ADDRESS, "public_base"),
            Severity::High,
            format!("Webhooks point at an address forges cannot reach: {why}"),
            json!({ "address": w.address, "why": why }),
            vec![
                Remedy::command(
                    "Set the address forges deliver to",
                    "keleustes config ingress.public_base http://<public ip>:<port>",
                ),
                Remedy::link("How to make the port reachable", DOCS),
            ],
        );
    }
    for s in &w.steps {
        permission(s, w.refused.get(&s.repo), out);
        drift(s, w.refused.contains_key(&s.repo), out);
        if matches!(s.action, Action::Blocked { .. }) {
            out.unknown(Scope::machine(UNREACHABLE, &s.repo));
        } else if s.failing {
            out.found(
                Scope::machine(UNREACHABLE, &s.repo),
                Severity::Medium,
                format!("Webhook deliveries for {} fail", s.repo),
                json!({ "repo": s.repo, "url": s.url, "forgeSays": s.forge_says,
                        "note": "Polling still picks changes up. Check the port forward, proxy \
                                 or tunnel; behind carrier-grade NAT only a tunnel works. Then \
                                 send a test delivery from the forge." }),
                vec![
                    Remedy::link("The repository's webhooks", &s.settings_url),
                    Remedy::link("How to make the port reachable", DOCS),
                ],
            );
        }
    }
}

/// `asked`: refused before, and the issue that asks for it.
fn permission(s: &Step, asked: Option<&String>, out: &mut Out) {
    let scope = Scope::machine(PERMISSION, &s.repo);
    let Action::Blocked { why, need } = &s.action else {
        return;
    };
    let host = match s.repo.split('/').collect::<Vec<_>>()[..] {
        [_, _] => "github.com",
        [host, ..] => host,
        [] => "",
    };
    let by_hand = Remedy::command(
        "Show the settings to send an administrator",
        format!("keleustes webhooks show {} --secret", q(&s.repo)),
    );
    let remedies = match (need, asked.map(String::as_str)) {
        (Need::Other, _) => return out.unknown(scope),
        (Need::Scope, _) => vec![Remedy::command("Let gh manage webhooks", refresh(host))],
        (Need::Admin, None | Some("")) => vec![
            by_hand,
            Remedy::fix(
                "Ask in an issue",
                "webhook_ask",
                json!({ "repo": s.repo }),
                format!("keleustes webhooks ask {}", q(&s.repo)),
            ),
        ],
        (Need::Admin, Some(url)) => vec![Remedy::link("The issue that asks", url), by_hand],
    };
    out.found(
        scope,
        Severity::Low,
        format!("You may not manage the webhook of {}", s.repo),
        json!({ "repo": s.repo, "why": why, "need": need,
                "note": "Polling picks changes up meanwhile." }),
        remedies,
    );
}

fn drift(s: &Step, was_refused: bool, out: &mut Out) {
    let scope = Scope::machine(DRIFT, &s.repo);
    let command = format!("keleustes webhooks apply --repo {}", q(&s.repo));
    let fix =
        |label: &str| Remedy::fix(label, "webhook_apply", json!({ "repo": s.repo }), &command);
    let (title, remedy) = match &s.action {
        Action::Nothing { .. } => return,
        Action::Blocked { .. } => return out.unknown(scope),
        Action::Add if was_refused => (
            format!("You may add the webhook of {} now", s.repo),
            fix("Add it"),
        ),
        Action::Add => (
            format!("The webhook of {} is gone", s.repo),
            fix("Add it again"),
        ),
        Action::Update { why, .. } => (
            format!("The webhook of {} {}", s.repo, why.join(", ")),
            fix("Correct it"),
        ),
        // Taking it over may cut off someone else: never one click.
        Action::Elsewhere { url, .. } => (
            format!("The webhook of {} now delivers to {url}", s.repo),
            Remedy::command("Take it over", format!("{command} --adopt")),
        ),
    };
    out.found(
        scope,
        Severity::Medium,
        title,
        json!({ "repo": s.repo, "url": s.url, "state": s.action }),
        vec![
            remedy,
            Remedy::link("The repository's webhooks", &s.settings_url),
        ],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lookups::Webhooks;
    use crate::model::Outcome;

    fn run(w: Option<Webhooks>) -> Vec<Outcome> {
        let mut out = Out::default();
        let l = Lookups {
            webhooks: w,
            ..Default::default()
        };
        eval(&l, &mut out);
        out.0
    }

    fn step(action: Action, failing: bool) -> Webhooks {
        Webhooks {
            steps: vec![Step {
                repo: "acme/api".into(),
                url: "http://203.0.113.7:7480/hooks/github/github.com/acme/api".into(),
                settings_url: "https://github.com/acme/api/settings/hooks".into(),
                action,
                forge_says: String::new(),
                failing,
            }],
            ..Default::default()
        }
    }

    fn one(w: Webhooks) -> crate::model::Finding {
        match run(Some(w)).as_slice() {
            [Outcome::Found(f)] => f.clone(),
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn healthy_or_off_is_silent() {
        assert!(run(None).is_empty());
        assert!(run(Some(step(Action::Nothing { id: 1 }, false))).is_empty());
    }

    #[test]
    fn drift_has_a_fix_except_for_someone_elses_hook() {
        let f = one(step(Action::Add, false));
        assert_eq!(f.scope.rule, DRIFT);
        assert_eq!(f.remedies[0].fix, "webhook_apply");
        let why = vec!["is switched off".to_string()];
        let f = one(step(Action::Update { id: 1, why }, false));
        assert_eq!(f.title, "The webhook of acme/api is switched off");
        let url = "http://192.0.2.9/hooks".to_string();
        let f = one(step(Action::Elsewhere { id: 1, url }, false));
        assert_eq!(f.remedies[0].kind, "command");
        assert!(f.remedies[0].command.ends_with("--adopt"));
    }

    #[test]
    fn failing_deliveries_and_unknowns() {
        let f = one(step(Action::Nothing { id: 1 }, true));
        assert_eq!(f.scope.rule, UNREACHABLE);
        // The forge did not answer: every rule leaves its action alone.
        let o = run(Some(step(
            Action::Blocked {
                why: "x".into(),
                need: Need::Other,
            },
            false,
        )));
        assert_eq!(o.len(), 3);
        assert!(o.iter().all(|o| matches!(o, Outcome::Unknown(_))));
    }

    fn refused(need: Need, issue: &str) -> crate::model::Finding {
        let why = "no".to_string();
        let mut w = step(Action::Blocked { why, need }, false);
        w.refused.insert("acme/api".into(), issue.into());
        let found: Vec<_> = run(Some(w))
            .into_iter()
            .filter_map(|o| match o {
                Outcome::Found(f) => Some(f),
                _ => None,
            })
            .collect();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].scope.rule, PERMISSION);
        found[0].clone()
    }

    #[test]
    fn a_missing_permission_says_who_can_give_it() {
        let f = refused(Need::Scope, "");
        assert_eq!(
            f.remedies[0].command,
            "gh auth refresh --hostname github.com -s admin:repo_hook"
        );
        let f = refused(Need::Admin, "");
        assert_eq!(f.remedies[1].fix, "webhook_ask");
        // Asked once: the issue, not another one.
        let f = refused(Need::Admin, "https://github.com/acme/api/issues/3");
        assert!(f.remedies.iter().all(|r| r.fix.is_empty()));
        let mut w = step(Action::Add, false);
        w.refused.insert("acme/api".into(), String::new());
        assert_eq!(one(w).title, "You may add the webhook of acme/api now");
    }

    #[test]
    fn an_unreachable_address_is_one_action() {
        let f = one(Webhooks {
            private_address: Some("100.64.0.9 is behind carrier-grade NAT".into()),
            ..Default::default()
        });
        assert_eq!(f.scope.rule, ADDRESS);
        assert!(f.title.contains("carrier-grade NAT"));
    }
}
