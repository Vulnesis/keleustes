//! Webhooks Keleustes added (docs/webhooks.md): still as it left them, the
//! forge's deliveries arriving, and an address a forge can reach. Silent
//! while deliveries are off, and about repositories without a webhook.

use kls_forge::ingress::reconcile::{Action, Step};
use serde_json::json;

use super::q;
use crate::lookups::Lookups;
use crate::model::{Out, Remedy, Scope, Severity};

pub const ADDRESS: &str = "ingress.address";
pub const DRIFT: &str = "ingress.drift";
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
        drift(s, out);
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

fn drift(s: &Step, out: &mut Out) {
    let scope = Scope::machine(DRIFT, &s.repo);
    let command = format!("keleustes webhooks apply --repo {}", q(&s.repo));
    let fix =
        |label: &str| Remedy::fix(label, "webhook_apply", json!({ "repo": s.repo }), &command);
    let (title, remedy) = match &s.action {
        Action::Nothing { .. } => return,
        Action::Blocked { .. } => return out.unknown(scope),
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
        // The forge did not answer: both rules leave their actions alone.
        let o = run(Some(step(Action::Blocked { why: "x".into() }, false)));
        assert_eq!(o.len(), 2);
        assert!(o.iter().all(|o| matches!(o, Outcome::Unknown(_))));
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
