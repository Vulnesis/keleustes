use super::*;
use kls_core::library_fs::{reconcile, root};

async fn core() -> (Core, tempfile::TempDir) {
    register();
    let dir = tempfile::tempdir().unwrap();
    (Core::open(dir.path(), None).await.unwrap(), dir)
}

fn graph(title: &str) -> Graph {
    Graph::parse(
        &serde_json::json!({
            "nodes": [
                {"id":"t","type":"trigger","title":title,"config":{"kind":"manual"}},
                {"id":"c","type":"github","title":"Comment","config":{"action":"issue_comment"}}
            ],
            "edges": [{"from":"t","to":"c"}]
        })
        .to_string(),
    )
    .unwrap()
}

async fn published(core: &Core, slug: &str) -> kls_store::engine::Workflow {
    let w = ops::create_workflow(
        core,
        ops::NewWorkflow {
            name: "Say hello".into(),
            slug: Some(slug.into()),
            graph: Some(graph("Go")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    ops::publish(core, &w.id, w.draft_version, "")
        .await
        .unwrap();
    core.store().workflow(&w.id).await.unwrap().unwrap()
}

#[tokio::test]
async fn a_published_workflow_is_a_file_and_edits_publish() {
    let (core, _d) = core().await;
    let w = published(&core, "hello").await;
    let root = root(&core).await;
    reconcile(&core).await.unwrap();
    let path = root.join("workflows/hello.yaml");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("name: Say hello") && text.contains("title: Go"),
        "{text}"
    );

    // Edited on disk: a new published version.
    std::fs::write(&path, text.replace("title: Go", "title: Start here")).unwrap();
    let r = reconcile(&core).await.unwrap();
    assert_eq!(r.read, ["workflows/hello.yaml"], "{r:?}");
    let now = core.store().workflow(&w.id).await.unwrap().unwrap();
    assert_eq!(now.published_version, w.published_version + 1);
    let v = core
        .store()
        .workflow_version(&w.id, now.published_version)
        .await
        .unwrap()
        .unwrap();
    assert!(v.graph_json.contains("Start here"));
    assert_eq!(v.note, "edited on disk");
    assert!(!reconcile(&core).await.unwrap().changed());

    // A graph publishing refuses stays on disk, and nothing is published.
    let broken = std::fs::read_to_string(&path)
        .unwrap()
        .replace("to: c", "to: nowhere");
    std::fs::write(&path, &broken).unwrap();
    let r = reconcile(&core).await.unwrap();
    assert_eq!(r.refused.len(), 1, "{r:?}");
    assert_eq!(
        core.store()
            .workflow(&w.id)
            .await
            .unwrap()
            .unwrap()
            .published_version,
        now.published_version
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);

    // Disabled on disk.
    let fixed = broken
        .replace("to: nowhere", "to: c")
        .replace("enabled: true", "enabled: false");
    std::fs::write(&path, fixed).unwrap();
    reconcile(&core).await.unwrap();
    assert!(!core.store().workflow(&w.id).await.unwrap().unwrap().enabled);

    // Deleting the file archives the workflow.
    std::fs::remove_file(&path).unwrap();
    let r = reconcile(&core).await.unwrap();
    assert_eq!(r.deleted, ["workflows/hello.yaml"], "{r:?}");
    assert_eq!(
        core.store().workflow(&w.id).await.unwrap().unwrap().status,
        "archived"
    );
    assert!(!path.exists());
}

#[tokio::test]
async fn a_new_file_is_a_new_published_workflow() {
    let (core, _d) = core().await;
    let root = root(&core).await;
    reconcile(&core).await.unwrap();
    std::fs::create_dir_all(root.join("workflows")).unwrap();
    std::fs::write(
        root.join("workflows/nightly.yaml"),
        render("Nightly", "Runs at night", true, &graph("Night").to_json()),
    )
    .unwrap();
    let r = reconcile(&core).await.unwrap();
    assert_eq!(r.read, ["workflows/nightly.yaml"], "{r:?}");
    let w = core.store().workflow("nightly").await.unwrap().unwrap();
    assert_eq!(
        (w.name.as_str(), w.status.as_str()),
        ("Nightly", "published")
    );
}

#[tokio::test]
async fn builtins_are_copies_and_a_copy_in_agents_is_yours() {
    let (core, _d) = core().await;
    let root = root(&core).await;
    let r = reconcile(&core).await.unwrap();
    assert!(r.builtins > 10, "{r:?}");
    let sec = root.join("builtin/agents/belai+builder.md");
    let text = std::fs::read_to_string(&sec).unwrap();
    assert!(text.starts_with("---\nname: belai:builder\n"), "{text}");
    assert!(root.join("builtin/README.md").exists());
    assert!(root.join("builtin/crews").is_dir());
    // The copies are not library items, and stay as shipped.
    assert!(core.store().agent_profiles().await.unwrap().is_empty());
    std::fs::write(&sec, "changed").unwrap();
    let r = reconcile(&core).await.unwrap();
    assert_eq!(r.builtins, 1);
    assert_eq!(std::fs::read_to_string(&sec).unwrap(), text);

    // Copied into agents/: a saved profile of that name.
    std::fs::create_dir_all(root.join("agents")).unwrap();
    std::fs::copy(&sec, root.join("agents/belai+builder.md")).unwrap();
    let r = reconcile(&core).await.unwrap();
    assert_eq!(r.read, ["agents/belai+builder.md"], "{r:?}");
    let a = core
        .store()
        .agent_profile_by_name("belai:builder")
        .await
        .unwrap()
        .unwrap();
    let spec = crate::catalogue::ProfileSpec::parse(&a.meta_json);
    assert_eq!(
        spec.kanban,
        crate::catalogue::profile("belai:builder").unwrap().kanban
    );
}

#[tokio::test]
async fn a_refused_save_changes_nothing_and_the_version_before_comes_back() {
    use kls_core::library_fs::{apply_text, restore, sha, working};
    let (core, _d) = core().await;
    let w = published(&core, "hello").await;
    let path = "workflows/hello.yaml";
    reconcile(&core).await.unwrap();
    let a = working(&core, path).await.unwrap().unwrap();

    // A new name with a graph that cannot be published: neither is taken.
    let broken = a
        .replace("name: Say hello", "name: Other")
        .replace("to: c", "to: nowhere");
    assert!(
        apply_text(&core, path, &broken, Some(&sha(&a)))
            .await
            .is_err()
    );
    assert_eq!(core.store().workflow(&w.id).await.unwrap().unwrap(), w);
    std::fs::write(root(&core).await.join(path), &broken).unwrap();
    assert_eq!(reconcile(&core).await.unwrap().refused.len(), 1);
    assert_eq!(core.store().workflow(&w.id).await.unwrap().unwrap(), w);

    let c = a.replace("title: Go", "title: Start here");
    apply_text(&core, path, &c, Some(&sha(&broken)))
        .await
        .unwrap();
    assert_eq!(working(&core, path).await.unwrap(), Some(c));
    restore(&core, path, None).await.unwrap();
    assert_eq!(working(&core, path).await.unwrap(), Some(a));
}

#[tokio::test]
async fn a_file_leaves_the_editors_draft_alone() {
    let (core, _d) = core().await;
    let w = published(&core, "hello").await;
    let saved = ops::save_draft(&core, &w.id, 0, &graph("Half done"))
        .await
        .unwrap();
    let s = core.store();
    let draft = s.workflow_version(&w.id, saved.version).await.unwrap();
    reconcile(&core).await.unwrap();
    let path = "workflows/hello.yaml";
    let text = library_fs::read(&core, path).await.unwrap();
    let edit = text
        .replace("title: Go", "title: Start here")
        .replace("name: Say hello", "name: Say hi")
        .replace("enabled: true", "enabled: false");
    library_fs::apply_text(&core, path, &edit, None)
        .await
        .unwrap();
    let now = s.workflow(&w.id).await.unwrap().unwrap();
    assert_eq!((now.name.as_str(), now.enabled), ("Say hi", false));
    assert_eq!(now.published_version, saved.version + 1);
    assert_eq!(now.draft_version, saved.version);
    assert_eq!(
        s.workflow_version(&w.id, saved.version).await.unwrap(),
        draft
    );
    // The draft can still be saved and published.
    let again = ops::save_draft(&core, &w.id, saved.revision, &graph("Done"))
        .await
        .unwrap();
    ops::publish(&core, &w.id, again.version, "").await.unwrap();
    let doc = ops::workflow_doc(&core, &w.id).await.unwrap().unwrap();
    assert_eq!(doc.published.unwrap().0.version, saved.version);
    assert!(doc.draft.is_none());
}

#[tokio::test]
async fn names_must_exist_and_schedules_must_come_up() {
    let (core, _d) = core().await;
    let with = |trigger: Value, crew: Value| {
        let g = serde_json::json!({
            "nodes": [
                {"id":"t","type":"trigger","title":"Go","config":trigger},
                {"id":"c","type":"crew","title":"Work","config":crew}
            ],
            "edges": [{"from":"t","to":"c"}]
        });
        let g = Graph::parse(&g.to_string()).unwrap();
        render("W", "", true, &g.to_json())
    };
    let manual = serde_json::json!({"kind":"manual"});
    let agent = |a: &str| serde_json::json!({"dispatch":"worker","agent":a,"brief":"Do it."});
    let path = "workflows/w.yaml";
    let refused = async |text: &str| {
        let e = library_fs::check(&core, path, text).await.unwrap_err();
        format!("{e:#}")
    };
    let why = refused(&with(manual.clone(), agent("nobody"))).await;
    assert!(why.contains("no agent named nobody"), "{why}");
    let crew = serde_json::json!({"dispatch":"crew","crew":"nobody","brief":"Do it."});
    let why = refused(&with(manual.clone(), crew)).await;
    assert!(why.contains("no crew named nobody"), "{why}");
    let never = serde_json::json!({"kind":"cron","cron":"0 3 31 2 *","tz":"UTC"});
    let why = refused(&with(never, agent("belai:builder"))).await;
    assert!(why.contains("never comes up"), "{why}");
    assert!(core.store().workflows(true).await.unwrap().is_empty());

    library_fs::check(&core, path, &with(manual.clone(), agent("belai:builder")))
        .await
        .unwrap();
    // A name the published version already uses stays allowed.
    let g = parse(&with(manual.clone(), agent("on-a-host")))
        .unwrap()
        .graph;
    let w = ops::create_workflow(
        &core,
        ops::NewWorkflow {
            name: "W".into(),
            slug: Some("w".into()),
            graph: Some(g),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    ops::publish(&core, &w.id, w.draft_version, "")
        .await
        .unwrap();
    library_fs::check(&core, path, &with(manual, agent("on-a-host")))
        .await
        .unwrap();
}
