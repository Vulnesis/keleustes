use super::*;
use kls_readiness::context::{Harness as Found, Manifest, RepoContext};
use kls_readiness::facts::{Item, Remote};

fn rule(id: &str) -> Rule {
    crate::rules::merge(&[], &[])
        .0
        .into_iter()
        .find(|r| r.id == id)
        .unwrap()
}

fn repo(name: &str, ecosystem: &str) -> Repo {
    Repo {
        path: format!("~/src/{name}"),
        remotes: vec![Remote {
            name: "origin".into(),
            host: "github.com".into(),
            owner: "Acme".into(),
            repo: name.into(),
            forge: "github".into(),
            issues: Some(vec![Item::default()]),
            ..Default::default()
        }],
        context: RepoContext {
            known: true,
            manifests: vec![Manifest {
                path: "m".into(),
                kind: "m".into(),
                ecosystem: ecosystem.into(),
                lock: false,
            }],
            ..Default::default()
        },
        ..Default::default()
    }
}

fn facts(repos: Vec<Repo>, harnesses: &[&str]) -> Facts {
    let mut f = Facts {
        machine_key: "m".into(),
        local: true,
        repos,
        ..Default::default()
    };
    f.machine.harnesses = harnesses
        .iter()
        .map(|h| Found {
            id: (*h).into(),
            ..Default::default()
        })
        .collect();
    f
}

fn run(id: &str, f: &Facts, st: &State) -> Option<Finding> {
    let r = rule(id);
    match evaluate(&r, r.offer.as_ref().unwrap(), f, Some(st))? {
        Outcome::Found(x) => Some(x),
        o @ (Outcome::Unknown(_) | Outcome::Off(_)) => panic!("{o:?}"),
    }
}

#[test]
fn a_workflow_is_offered_for_the_managed_repositories_without_one() {
    let f = facts(
        vec![repo("api", "npm"), repo("web", "npm"), repo("fork", "npm")],
        &[],
    );
    let mut st = State {
        managed: vec!["acme/api".into(), "acme/web".into()],
        unanswered: [("secret_scanning_alert.created".to_string(), 4)].into(),
        ..Default::default()
    };
    let x = run("workflow-secret-alerts", &f, &st).unwrap();
    assert_eq!(x.details["repositories"], json!(["acme/api", "acme/web"]));
    assert_eq!(x.details["unansweredEvents"], 4);
    assert_eq!(x.remedies[0].fix, USE_TEMPLATE);
    assert_eq!(x.scope.repo, "");

    // One live workflow on the event covers its own repository only, and
    // not while it is off.
    let flow = |live: bool, repos: &[&str]| Flow {
        template: String::new(),
        live,
        events: vec!["secret_scanning_alert.created".into()],
        repos: repos.iter().map(|r| r.to_string()).collect(),
    };
    st.flows = vec![flow(true, &["acme/api"]), flow(false, &[])];
    let x = run("workflow-secret-alerts", &f, &st).unwrap();
    assert_eq!(x.details["repositories"], json!(["acme/web"]));
    st.flows = vec![flow(true, &["acme/*"])];
    assert!(run("workflow-secret-alerts", &f, &st).is_none());

    // A draft made from the template counts: the person is on it.
    st.flows = vec![Flow {
        template: "secret-leak-response".into(),
        ..Default::default()
    }];
    assert!(run("workflow-secret-alerts", &f, &st).is_none());

    // Another machine's clones do not raise it twice.
    st.flows.clear();
    let mut other = f.clone();
    other.local = false;
    assert!(run("workflow-secret-alerts", &other, &st).is_none());
}

#[test]
fn agents_follow_the_ecosystems_and_go_to_the_harnesses_that_take_them() {
    let mut st = State::default();
    for a in &rule("agents-dependencies").offer.unwrap().agents {
        let p = catalogue::profile(&a.name).unwrap_or_else(|| panic!("{}", a.name));
        st.agents.insert(
            a.name.clone(),
            Agent {
                description: p.description.clone(),
                prompt: p.system_prompt.clone(),
                tools: p.tools.clone(),
            },
        );
    }
    let repos = vec![repo("api", "golang"), repo("web", "npm")];
    let mut f = facts(repos, &["claude-code", "codex", "opencode"]);
    let x = run("agents-dependencies", &f, &st).unwrap();
    assert_eq!(x.details["names"], json!(["deps-go", "deps-javascript"]));
    let to: Vec<&str> = x
        .remedies
        .iter()
        .map(|r| r.args["harness"].as_str().unwrap())
        .collect();
    assert_eq!(to, ["claude-code", "opencode"], "Codex has no agent files");

    f.machine.harnesses[0].agents = vec!["deps-go".into()];
    let x = run("agents-dependencies", &f, &st).unwrap();
    assert_eq!(x.remedies[0].args["files"].as_array().unwrap().len(), 1);
    f.machine.harnesses[0].agents.push("deps-javascript".into());
    assert!(run("agents-dependencies", &f, &st).is_none());
    assert!(run("agents-dependencies", &facts(vec![], &["claude-code"]), &st).is_none());
}

#[test]
fn the_operator_skill_needs_no_repository_but_this_machine() {
    let st = State {
        skills: [(SKILLS[0].0.to_string(), SKILLS[0].1.to_string())].into(),
        ..Default::default()
    };
    let mut f = facts(vec![], &["codex"]);
    let x = run("skill-operator", &f, &st).unwrap();
    assert_eq!(x.remedies[0].args["files"][0]["name"], "keleustes-operator");
    f.local = false;
    assert!(run("skill-operator", &f, &st).is_none());
}

#[test]
fn without_state_an_offer_is_unknown_not_settled() {
    let r = rule("skill-operator");
    let f = facts(vec![], &["codex"]);
    assert!(matches!(
        evaluate(&r, r.offer.as_ref().unwrap(), &f, None),
        Some(Outcome::Unknown(_))
    ));
}

#[test]
fn a_read_only_agent_stays_read_only() {
    let a = Agent {
        description: "Reads: \"all\"".into(),
        prompt: "Look.".into(),
        tools: vec!["Vulnetix".into(), "Read".into()],
    };
    let h = |id: &str| harness::by_id(id).unwrap();
    assert_eq!(
        agent_file(h("claude-code"), "belai:look", &a).unwrap(),
        "---\nname: look\ndescription: \"Reads: \\\"all\\\"\"\ntools: Read\n---\nLook.\n"
    );
    let o = agent_file(h("opencode"), "belai:look", &a).unwrap();
    assert!(o.contains("mode: subagent\npermission:\n  edit: deny\n  bash: deny\n"));
    assert!(agent_file(h("droid"), "belai:look", &a).is_none());
    // Only tools Claude Code lacks: leaving the line out would give it all.
    let odd = Agent {
        tools: vec!["Vulnetix".into()],
        ..a
    };
    assert!(agent_file(h("claude-code"), "belai:look", &odd).is_none());
}

#[test]
fn offers_are_checked() {
    let parse = |o: &str| {
        crate::rules::parse(&format!(
            "rules:\n  - id: x\n    title: X\n    offer: {o}\n"
        ))
    };
    assert!(parse("{workflow: issue-fix}").is_ok());
    assert!(parse("{workflow: nope}").is_err());
    assert!(parse("{}").is_err());
    assert!(parse("{workflow: issue-fix, skill: a}").is_err());
    assert!(parse("{skill: ../a}").is_err());
    assert!(parse("{skill: a}\n    event: pre-commit").is_err());
}

#[tokio::test]
async fn state_reads_workflows_and_the_fix_drafts_one() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    let rules = crate::rules::merge(&[], &[]).0;
    let s = core.store();
    s.gh_upsert_org(&kls_store::github::GhOrg {
        login: "Acme".into(),
        managed: true,
        enabled: true,
        ..Default::default()
    })
    .await
    .unwrap();
    s.gh_upsert_repo(&kls_store::github::GhRepo {
        full_name: "Acme/api".into(),
        owner: "Acme".into(),
        name: "api".into(),
        ..Default::default()
    })
    .await
    .unwrap();
    s.gh_set_repo_managed("Acme/api", true).await.unwrap();
    let st = state(&core, &rules).await.unwrap();
    assert_eq!(st.managed, ["acme/api"]);
    assert!(st.skills.contains_key("keleustes-operator"));
    assert!(st.agents.contains_key("belai:deps-go"));
    let f = facts(vec![repo("api", "npm")], &[]);
    let x = run("workflow-issue-fix", &f, &st).unwrap();

    assert!(
        use_template(
            core.clone(),
            json!({ "template": "issue-fix", "repos": [] })
        )
        .await
        .is_err()
    );
    use_template(core.clone(), x.remedies[0].args.clone())
        .await
        .unwrap();
    let st = state(&core, &rules).await.unwrap();
    let w = st.flows.iter().find(|w| w.template == "issue-fix").unwrap();
    assert!(!w.live, "a draft, not published");
    assert_eq!(w.repos, ["acme/api"]);
    assert!(run("workflow-issue-fix", &f, &st).is_none());
}
