use super::*;
use kls_store::vault::CrewMember;

fn workflow(id: &str, name: &str, graph: &str) -> (Workflow, Graph) {
    // The engine registers the workflow kind at start.
    crate::library_files::register();
    (
        Workflow {
            id: id.into(),
            slug: id.into(),
            name: name.into(),
            enabled: true,
            origin: "user".into(),
            ..Default::default()
        },
        Graph::parse(graph).unwrap(),
    )
}

fn find<'a>(m: &'a LibraryMap, key: &str) -> (usize, &'a MapNode) {
    m.nodes
        .iter()
        .enumerate()
        .find(|(_, n)| n.key == key)
        .unwrap_or_else(|| panic!("no {key} in {:?}", m.nodes))
}

fn joined(m: &LibraryMap, a: &str, b: &str) -> bool {
    m.edges.contains(&(find(m, a).0, find(m, b).0))
}

#[test]
fn the_map_runs_from_trigger_to_tier() {
    let fix = workflow(
        "w1",
        "Fix an issue",
        r#"{"nodes":[
            {"id":"t","type":"trigger","config":{"kind":"label","label":"sf:fix"}},
            {"id":"c","type":"crew","config":{"crew":"fixers","tier":"smart"}},
            {"id":"d","type":"decision","config":{}},
            {"id":"b","type":"crew","config":{"agent":"belai:builder"}},
            {"id":"g","type":"crew","config":{"agent":"ghost"}}
        ],"edges":[]}"#,
    );
    let src = Sources {
        workflows: vec![fix],
        crews: vec![Crew {
            name: "fixers".into(),
            process: "parallel".into(),
            members: vec![CrewMember {
                agent: "ana".into(),
                count: 2,
                ..Default::default()
            }],
            ..Default::default()
        }],
        agents: vec![AgentProfile {
            name: "ana".into(),
            meta_json: r#"{"skills":["triage","nope"]}"#.into(),
            ..Default::default()
        }],
        skills: BTreeSet::from(["triage".to_string()]),
        tiers: vec![
            ("smart".into(), "anthropic/claude-opus-5-5".into()),
            ("decide".into(), String::new()),
        ],
    };
    let m = build(&src);

    assert!(joined(&m, "trigger:label sf:fix", "workflow:w1"));
    assert!(joined(&m, "workflow:w1", "crew:fixers"));
    assert!(joined(&m, "crew:fixers", "agent:ana"));
    assert!(joined(&m, "agent:ana", "skill:triage"));
    assert!(joined(&m, "workflow:w1", "tier:smart"));
    assert!(joined(&m, "workflow:w1", "tier:decide"));
    assert!(joined(&m, "workflow:w1", "agent:belai:builder"));

    assert_eq!(
        find(&m, "workflow:w1").1.path.as_deref(),
        Some("workflows/w1.yaml")
    );
    assert_eq!(
        find(&m, "agent:ana").1.path.as_deref(),
        Some("agents/ana.md")
    );
    let builder = find(&m, "agent:belai:builder").1;
    assert_eq!(builder.note, "builtin");
    assert_eq!(
        builder.path.as_deref(),
        Some("builtin/agents/belai+builder.md")
    );
    assert!(find(&m, "agent:ghost").1.missing);
    assert!(find(&m, "skill:nope").1.missing);
    assert!(!find(&m, "skill:triage").1.missing);
    assert_eq!(find(&m, "tier:smart").1.note, "anthropic/claude-opus-5-5");
    assert_eq!(find(&m, "tier:decide").1.note, "each host's choice");

    // Nodes come in column order.
    let cols: Vec<Col> = m.nodes.iter().map(|n| n.col).collect();
    let mut sorted = cols.clone();
    sorted.sort();
    assert_eq!(cols, sorted);
    // Edges run left to right.
    assert!(
        m.edges
            .iter()
            .all(|&(a, b)| m.nodes[a].col < m.nodes[b].col)
    );
}

#[test]
fn a_builtin_crew_shows_its_members_and_a_saved_one_wins() {
    let w = workflow(
        "w1",
        "Bugs",
        r#"{"nodes":[{"id":"c","type":"crew","config":{"crew":"belai:bug"}}],"edges":[]}"#,
    );
    let mut src = Sources {
        workflows: vec![w],
        ..Default::default()
    };
    let m = build(&src);
    assert_eq!(find(&m, "crew:belai:bug").1.note, "builtin");
    assert!(joined(&m, "crew:belai:bug", "agent:belai:repro"));

    src.crews.push(Crew {
        name: "belai:bug".into(),
        process: "sequential".into(),
        members: vec![CrewMember {
            agent: "ana".into(),
            count: 1,
            ..Default::default()
        }],
        ..Default::default()
    });
    let m = build(&src);
    assert_eq!(
        find(&m, "crew:belai:bug").1.path.as_deref(),
        Some("crews/belai+bug.yaml")
    );
    assert!(joined(&m, "crew:belai:bug", "agent:ana"));
    assert!(!m.nodes.iter().any(|n| n.key == "agent:belai:repro"));
}

#[test]
fn reach_follows_a_node_both_ways() {
    let a = workflow(
        "a",
        "A",
        r#"{"nodes":[
            {"id":"t","type":"trigger","config":{"kind":"manual"}},
            {"id":"c","type":"crew","config":{"agent":"x"}}
        ],"edges":[]}"#,
    );
    let b = workflow(
        "b",
        "B",
        r#"{"nodes":[{"id":"c","type":"crew","config":{"agent":"y"}}],"edges":[]}"#,
    );
    let m = build(&Sources {
        workflows: vec![a, b],
        ..Default::default()
    });
    let (x, _) = find(&m, "agent:x");
    let r: BTreeSet<&str> = m
        .reach(x)
        .iter()
        .map(|&i| m.nodes[i].key.as_str())
        .collect();
    assert_eq!(
        r,
        BTreeSet::from(["agent:x", "workflow:a", "trigger:manual"])
    );
}
