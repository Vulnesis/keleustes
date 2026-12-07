use super::*;

async fn core() -> (Core, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    (Core::open(dir.path(), None).await.unwrap(), dir)
}

fn read(root: &Path, rel: &str) -> String {
    std::fs::read_to_string(root.join(rel)).unwrap()
}

#[test]
fn every_kind_has_one_path_and_back() {
    for (kind, name, path) in [
        ("agent", "belai:security", "agents/belai+security.md"),
        ("crew", "fixers", "crews/fixers.yaml"),
        ("skill", "triage", "skills/triage/SKILL.md"),
        ("prompt", "review.v2", "prompt/review.v2.md"),
        ("mcp", "github", "mcp/github.md"),
    ] {
        assert_eq!(path_for(kind, name), path);
        assert_eq!(
            kind_of_path(path),
            Some((kind.into(), name.into())),
            "{path}"
        );
    }
    for not in [
        "notes.md",
        "agents/a.txt",
        "skill/x.md",
        "skills/x/README.md",
        "unknown/x.md",
        "agents/.md",
    ] {
        assert_eq!(kind_of_path(not), None, "{not}");
    }
}

#[test]
fn an_agent_file_round_trips_with_its_skills_on_their_own_line() {
    let a = AgentProfile {
        id: "a1".into(),
        name: "belai:fixer".into(),
        description: "Fixes things".into(),
        prompt: "You fix things.\n\nCarefully.".into(),
        provider: "anthropic".into(),
        model: "claude-x".into(),
        tools: vec!["Read".into(), "Edit".into()],
        avatar_svg: "<svg/>".into(),
        meta_json: json!({"skills": ["triage"], "mode": "worker"}).to_string(),
        ..Default::default()
    };
    let text = render_agent(&a);
    assert!(text.contains("\nskills: triage\n"), "{text}");
    assert!(text.contains("\nmodel: anthropic/claude-x\n"), "{text}");
    assert!(!text.contains("\"skills\""), "{text}");
    let back = parse_agent(&text, "ignored", &a).unwrap();
    assert_eq!(back.name, a.name);
    assert_eq!(back.prompt, a.prompt);
    assert_eq!(back.tools, a.tools);
    assert_eq!(
        (back.provider.as_str(), back.model.as_str()),
        ("anthropic", "claude-x")
    );
    assert_eq!(back.avatar_svg, "<svg/>", "the avatar is the saved one");
    let meta: Value = serde_json::from_str(&back.meta_json).unwrap();
    assert_eq!(meta, json!({"skills": ["triage"], "mode": "worker"}));
    // A hand-written Claude agent file needs only a name and a prompt.
    let plain = parse_agent(
        "---\nname: helper\ntools: Read, Grep\n---\nHelp.\n",
        "x",
        &AgentProfile::default(),
    )
    .unwrap();
    assert_eq!(
        (plain.name.as_str(), plain.prompt.as_str()),
        ("helper", "Help.")
    );
    assert!(plain.meta_json.is_empty());
    assert!(
        parse_agent(
            "---\nname: x\nmeta: [1]\n---\n",
            "x",
            &AgentProfile::default()
        )
        .is_err()
    );
}

#[test]
fn a_crew_file_round_trips() {
    let c = Crew {
        id: "c1".into(),
        name: "fixers".into(),
        description: "Two fixers".into(),
        process: "parallel".into(),
        members: vec![CrewMember {
            agent: "ana".into(),
            role: "lead".into(),
            count: 2,
            model: String::new(),
        }],
        ..Default::default()
    };
    let text = render_crew(&c);
    let back = parse_crew(&text, "x", &c).unwrap();
    assert_eq!(back, c);
    assert!(parse_crew("members: [", "x", &c).is_err());
}

#[tokio::test]
async fn the_folder_and_the_database_stay_in_step() {
    let (core, _d) = core().await;
    let root = root(&core).await;
    let (pid, _) = vault::save_library(
        &core,
        "",
        "prompt",
        "review",
        "Reviews",
        "Review the diff.",
        "",
    )
    .await
    .unwrap();
    let ana = vault::save_agent(
        &core,
        &AgentProfile {
            name: "ana".into(),
            prompt: "Be careful.".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // The first pass writes the library out.
    let r = reconcile(&core).await.unwrap();
    assert_eq!(
        r.written,
        ["agents/ana.md", "prompt/review.md", "models.yaml"],
        "{r:?}"
    );
    assert_eq!(
        read(&root, "prompt/review.md"),
        "---\nkind: prompt\nname: review\ndescription: Reviews\n---\nReview the diff."
    );
    assert!(read(&root, "agents/ana.md").ends_with("---\nBe careful.\n"));
    let has_git = std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if has_git {
        assert!(r.committed, "one commit for the export");
        assert!(root.join(".git").exists());
    }
    // Nothing changed, nothing happens.
    assert!(!reconcile(&core).await.unwrap().changed());

    // An edit on disk is a new version.
    std::fs::write(
        root.join("prompt/review.md"),
        "---\nkind: prompt\nname: review\ndescription: Reviews\n---\nReview the diff twice.",
    )
    .unwrap();
    let r = reconcile(&core).await.unwrap();
    assert_eq!(r.read, ["prompt/review.md"]);
    let v = core.store().library_latest(&pid).await.unwrap().unwrap();
    assert_eq!(
        (v.body.as_str(), v.note.as_str()),
        ("Review the diff twice.", "edited on disk")
    );
    assert!(!reconcile(&core).await.unwrap().changed());

    // A file the validators refuse stays as it is, once.
    std::fs::write(
        root.join("agents/ana.md"),
        "---\nname: ana\nmeta: not json\n---\nBe careful.\n",
    )
    .unwrap();
    let r = reconcile(&core).await.unwrap();
    assert_eq!(r.refused.len(), 1, "{r:?}");
    assert!(
        read(&root, "agents/ana.md").contains("not json"),
        "the edit is kept"
    );
    assert_eq!(
        core.store()
            .agent_profile(&ana.id)
            .await
            .unwrap()
            .unwrap()
            .prompt,
        "Be careful."
    );
    assert!(
        reconcile(&core).await.unwrap().refused.is_empty(),
        "not retried"
    );

    // A new file is a new item; renaming in the file moves it.
    std::fs::create_dir_all(root.join("crews")).unwrap();
    std::fs::write(
        root.join("crews/pair.yaml"),
        "name: pair\nmembers:\n- agent: ana\n  role: lead\n  count: 1\n",
    )
    .unwrap();
    let r = reconcile(&core).await.unwrap();
    assert_eq!(r.read, ["crews/pair.yaml"], "{r:?}");
    let crew = core
        .store()
        .crews()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.name == "pair")
        .unwrap();
    std::fs::write(
        root.join("crews/pair.yaml"),
        "name: duo\nmembers:\n- agent: ana\n  role: lead\n  count: 1\n",
    )
    .unwrap();
    reconcile(&core).await.unwrap();
    assert!(!root.join("crews/pair.yaml").exists());
    assert!(read(&root, "crews/duo.yaml").contains("name: duo"));
    assert_eq!(
        core.store().crew(&crew.id).await.unwrap().unwrap().name,
        "duo"
    );

    // Deleting a file deletes the item.
    std::fs::remove_file(root.join("crews/duo.yaml")).unwrap();
    let r = reconcile(&core).await.unwrap();
    assert_eq!(r.deleted, ["crews/duo.yaml"]);
    assert!(core.store().crew(&crew.id).await.unwrap().is_none());

    // A save in the app writes the file; a delete removes it.
    vault::save_library(&core, &pid, "prompt", "review", "Reviews", "Review it.", "")
        .await
        .unwrap();
    let r = reconcile(&core).await.unwrap();
    assert_eq!(r.written, ["prompt/review.md"]);
    assert!(read(&root, "prompt/review.md").ends_with("Review it."));
    vault::delete_library(&core, &pid).await.unwrap();
    let r = reconcile(&core).await.unwrap();
    assert_eq!(r.removed, ["prompt/review.md"]);
    assert!(!root.join("prompt/review.md").exists());

    // Off: the folder is left alone.
    core.store().set_setting(FILES, "false").await.unwrap();
    vault::save_library(&core, "", "prompt", "late", "", "Late.", "")
        .await
        .unwrap();
    assert!(!reconcile(&core).await.unwrap().changed());
    assert!(!root.join("prompt/late.md").exists());
}

#[tokio::test]
async fn files_already_in_the_folder_are_read_in_on_the_first_pass() {
    let (core, _d) = core().await;
    let root = root(&core).await;
    std::fs::create_dir_all(root.join("skills/triage")).unwrap();
    std::fs::write(
        root.join("skills/triage/SKILL.md"),
        "---\nname: triage\ndescription: Sort findings\n---\nSort them.\n",
    )
    .unwrap();
    let r = reconcile(&core).await.unwrap();
    assert_eq!(r.read, ["skills/triage/SKILL.md"], "{r:?}");
    let it = core
        .store()
        .library_item_by_name("skill", "triage")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(it.description, "Sort findings");
    assert!(read(&root, "skills/triage/SKILL.md").contains("Sort them."));
}

#[tokio::test]
async fn each_pass_that_changes_something_is_one_commit() {
    let has_git = std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_git {
        return;
    }
    let (core, _d) = core().await;
    let root = root(&core).await;
    vault::save_library(&core, "", "prompt", "a", "", "A.", "")
        .await
        .unwrap();
    reconcile(&core).await.unwrap();
    std::fs::write(
        root.join("prompt/a.md"),
        "---\nkind: prompt\nname: a\ndescription: \n---\nA, edited.",
    )
    .unwrap();
    reconcile(&core).await.unwrap();
    reconcile(&core).await.unwrap();
    let log = git(&root, &["log", "--format=%s"]).unwrap();
    let subjects = String::from_utf8_lossy(&log.stdout).to_string();
    let lines: Vec<&str> = subjects.lines().collect();
    assert_eq!(
        lines,
        [
            "edited on disk: prompt/a.md",
            "Write the library out of the database"
        ],
        "{subjects}"
    );
}

#[tokio::test]
async fn models_yaml_holds_the_tiers_in_the_settings() {
    let (core, _d) = core().await;
    let root = root(&core).await;
    reconcile(&core).await.unwrap();
    let text = read(&root, "models.yaml");
    assert!(
        text.contains("smart:") && text.contains("fast:") && text.contains("decide:"),
        "{text}"
    );

    // An edit on disk is a settings change, audited there.
    let edited = text.replacen(
        "smart:\n    model: ''",
        "smart:\n    model: anthropic/claude-opus-5-5",
        1,
    );
    assert_ne!(edited, text, "{text}");
    std::fs::write(root.join("models.yaml"), &edited).unwrap();
    let r = reconcile(&core).await.unwrap();
    assert_eq!(r.read, ["models.yaml"], "{r:?}");
    let doc = core.settings_doc().await.unwrap();
    assert_eq!(
        doc.values["models.default"],
        json!("anthropic/claude-opus-5-5")
    );

    // A tier that does not exist is refused and left on disk.
    std::fs::write(
        root.join("models.yaml"),
        "tiers:\n  huge:\n    model: a/b\n",
    )
    .unwrap();
    let r = reconcile(&core).await.unwrap();
    assert_eq!(r.refused.len(), 1, "{r:?}");
    assert!(read(&root, "models.yaml").contains("huge"));
    assert!(reconcile(&core).await.unwrap().refused.is_empty());

    // A model the settings refuse is refused too.
    std::fs::write(
        root.join("models.yaml"),
        "tiers:\n  fast:\n    model: no slash\n",
    )
    .unwrap();
    assert_eq!(reconcile(&core).await.unwrap().refused.len(), 1);

    // Fixed on disk, then changed in Settings: the file follows.
    std::fs::write(root.join("models.yaml"), &edited).unwrap();
    reconcile(&core).await.unwrap();
    let doc = core.settings_doc().await.unwrap();
    let mut ch = std::collections::BTreeMap::new();
    ch.insert(
        "models.fast".to_string(),
        json!("anthropic/claude-haiku-5-5"),
    );
    core.settings_save(doc.revision, ch).await.unwrap();
    let r = reconcile(&core).await.unwrap();
    assert_eq!(r.written, ["models.yaml"], "{r:?}");
    assert!(read(&root, "models.yaml").contains("model: anthropic/claude-haiku-5-5"));
}

#[tokio::test]
async fn the_screen_saves_files_and_shows_why_one_was_refused() {
    let (core, _d) = core().await;
    reconcile(&core).await.unwrap();

    let agent = "---\nname: ana\ndescription: Helps\n---\nYou help.\n";
    let rep = apply_text(&core, "agents/ana.md", agent, Some(""))
        .await
        .unwrap();
    assert_eq!(rep.read, vec!["agents/ana.md".to_string()]);
    assert!(
        core.store()
            .agent_profile_by_name("ana")
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(super::read(&core, "agents/ana.md").await.unwrap(), agent);

    // Refused from the app: not written. Written in an editor: shown.
    let root = root(&core).await;
    assert!(
        apply_text(&core, "crews/bad.yaml", "name: [\n", None)
            .await
            .is_err()
    );
    assert!(!root.join("crews/bad.yaml").exists());
    std::fs::create_dir_all(root.join("crews")).unwrap();
    std::fs::write(root.join("crews/bad.yaml"), "name: [\n").unwrap();
    let rep = reconcile(&core).await.unwrap();
    assert_eq!(rep.refused.len(), 1, "{rep:?}");
    let (_, list) = files(&core).await.unwrap();
    let state = |p: &str| list.iter().find(|f| f.path == p).map(|f| f.status.clone());
    assert_eq!(state("agents/ana.md"), Some(FileStatus::Synced));
    assert_eq!(state(models::PATH), Some(FileStatus::Synced));
    match state("crews/bad.yaml") {
        Some(FileStatus::Refused(why)) => assert!(!why.is_empty()),
        other => panic!("{other:?}"),
    }
    // A fixed file is accepted and the refusal goes.
    let rep = apply_text(
        &core,
        "crews/bad.yaml",
        "name: bad\nprocess: parallel\nmembers:\n- agent: ana\n  role: help\n  count: 1\n",
        Some(&sha("name: [\n")),
    )
    .await
    .unwrap();
    let (_, list) = files(&core).await.unwrap();
    assert!(rep.refused.is_empty(), "{rep:?}");
    assert!(
        list.iter()
            .any(|f| f.path == "crews/bad.yaml" && f.status == FileStatus::Synced)
    );

    for bad in [
        "../x.md",
        "/etc/passwd",
        "agents/../../x.md",
        ".git/config",
        "notes.md",
        "builtin/agents/x.md",
    ] {
        assert!(apply_text(&core, bad, "x", None).await.is_err(), "{bad}");
    }
    assert!(super::read(&core, "../x").await.is_err());

    let rep = delete(&core, "agents/ana.md", Some(&sha(agent)))
        .await
        .unwrap();
    assert_eq!(rep.deleted, vec!["agents/ana.md".to_string()]);
    assert!(
        core.store()
            .agent_profile_by_name("ana")
            .await
            .unwrap()
            .is_none()
    );
}

/// Good A, broken B, good C, Restore, for a file whose item is in the
/// database.
async fn falls_back(core: &Core, path: &str, a: &str, broken: &str, c: &str) {
    apply_text(core, path, a, Some("")).await.unwrap();
    let a = working(core, path).await.unwrap().unwrap();
    assert!(
        apply_text(core, path, broken, None).await.is_err(),
        "{path}"
    );
    assert_eq!(working(core, path).await.unwrap().as_ref(), Some(&a));
    assert_eq!(super::read(core, path).await.unwrap(), a);
    apply_text(core, path, c, Some(&sha(&a))).await.unwrap();
    let c = working(core, path).await.unwrap().unwrap();
    assert_ne!(a, c);
    assert!(apply_text(core, path, &a, Some(&sha(&a))).await.is_err());
    restore(core, path, Some(&sha(&c))).await.unwrap();
    assert_eq!(working(core, path).await.unwrap(), Some(a), "{path}");
}

#[tokio::test]
async fn the_version_before_can_be_restored() {
    for on in ["true", "false"] {
        let (core, _d) = core().await;
        core.store().set_setting(FILES, on).await.unwrap();
        falls_back(
            &core,
            "agents/ana.md",
            "---\nname: ana\n---\nA.\n",
            "---\nname: ana\nmeta: [1]\n---\nB.\n",
            "---\nname: ana\n---\nC.\n",
        )
        .await;
        falls_back(
            &core,
            "crews/pair.yaml",
            "name: pair\nmembers:\n- agent: ana\n  role: a\n  count: 1\n",
            "name: [\n",
            "name: pair\nmembers:\n- agent: ana\n  role: c\n  count: 1\n",
        )
        .await;
        falls_back(
            &core,
            "mcp/files.md",
            "---\nkind: mcp\nname: files\n---\n{\"name\":\"files\",\"command\":\"a\"}",
            "---\nkind: mcp\nname: files\n---\nnot json",
            "---\nkind: mcp\nname: files\n---\n{\"name\":\"files\",\"command\":\"c\"}",
        )
        .await;
        let root = root(&core).await;
        assert_eq!(root.join("agents/ana.md").exists(), on == "true");
    }
}

#[tokio::test]
async fn models_yaml_can_be_restored() {
    let (core, _d) = core().await;
    reconcile(&core).await.unwrap();
    let a = super::read(&core, models::PATH).await.unwrap();
    let c = a.replacen("model: ''", "model: anthropic/claude-opus-5-5", 1);
    assert_ne!(a, c);
    let huge = "tiers:\n  huge:\n    model: a/b\n";
    assert!(apply_text(&core, models::PATH, huge, None).await.is_err());
    assert_eq!(super::read(&core, models::PATH).await.unwrap(), a);
    apply_text(&core, models::PATH, &c, Some(&sha(&a)))
        .await
        .unwrap();
    restore(&core, models::PATH, None).await.unwrap();
    assert_eq!(super::read(&core, models::PATH).await.unwrap(), a);
}

#[tokio::test]
async fn a_kind_this_process_does_not_know_is_left_alone() {
    let (core, _d) = core().await;
    reconcile(&core).await.unwrap();
    // An engine workflow, indexed by an app run, with this process not
    // knowing the kind (a CLI sync before the engine registered it).
    let root = root(&core).await;
    std::fs::create_dir_all(root.join("gadgets")).unwrap();
    std::fs::write(root.join("gadgets/x.yaml"), "x: 1\n").unwrap();
    let e = LibraryFsEntry {
        path: "gadgets/x.yaml".into(),
        kind: "gadget".into(),
        item_id: "g1".into(),
        sha256: sha("x: 1\n"),
        ..Default::default()
    };
    let folder = folder_key(&core, &root).unwrap();
    core.store().put_library_fs(&folder, &e).await.unwrap();
    let rep = reconcile(&core).await.unwrap();
    assert!(rep.deleted.is_empty() && rep.removed.is_empty(), "{rep:?}");
    assert!(root.join("gadgets/x.yaml").exists());
    assert_eq!(
        core.store()
            .library_fs_entries(&folder)
            .await
            .unwrap()
            .iter()
            .filter(|x| x.kind == "gadget")
            .count(),
        1
    );
}

// ---- one index per folder -------------------------------------------------------

/// Two installs on one database, each with its own data folder.
async fn two_installs() -> (Core, Core, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("shared.db").display()
    );
    let a = Core::open(&dir.path().join("a"), Some(&url)).await.unwrap();
    let b = Core::open(&dir.path().join("b"), Some(&url)).await.unwrap();
    (a, b, dir)
}

async fn add_prompt(core: &Core, name: &str, body: &str) {
    vault::save_library(core, "", "prompt", name, "", body, "")
        .await
        .unwrap();
}

/// The library's live prompts, as the files they are written to.
async fn prompts(core: &Core) -> Vec<String> {
    let mut v: Vec<String> = held(core)
        .await
        .unwrap()
        .into_iter()
        .filter(|h| h.kind == "prompt")
        .map(|h| h.path)
        .collect();
    v.sort();
    v
}

/// Puts the index back as it was before migration 0284.
async fn as_before_folders(core: &Core) {
    let s = core.store();
    let folder = folder_key(core, &root(core).await).unwrap();
    for e in s.library_fs_entries(&folder).await.unwrap() {
        s.put_library_fs("", &e).await.unwrap();
        s.delete_library_fs(&folder, &e.path).await.unwrap();
    }
}

#[tokio::test]
async fn installs_sharing_a_database_keep_their_own_index() {
    let (a, b, _d) = two_installs().await;
    let (ra, rb) = (root(&a).await, root(&b).await);
    add_prompt(&a, "one", "First.").await;
    add_prompt(&a, "two", "Second.").await;
    reconcile(&a).await.unwrap();

    // B's empty folder is not two deletions.
    let rep = reconcile(&b).await.unwrap();
    assert!(rep.deleted.is_empty(), "{rep:?}");
    assert_eq!(prompts(&a).await, ["prompt/one.md", "prompt/two.md"]);
    assert_eq!(read(&ra, "prompt/one.md"), read(&rb, "prompt/one.md"));

    // An edit in A's folder reaches B's, and B's old copy does not undo it.
    let edited = read(&ra, "prompt/one.md").replace("First.", "Edited.");
    std::fs::write(ra.join("prompt/one.md"), &edited).unwrap();
    reconcile(&a).await.unwrap();
    let rep = reconcile(&b).await.unwrap();
    assert!(rep.read.is_empty(), "{rep:?}");
    assert!(read(&rb, "prompt/one.md").contains("Edited."));
    reconcile(&a).await.unwrap();
    assert!(read(&ra, "prompt/one.md").contains("Edited."));

    // A file really deleted from one folder goes from both.
    std::fs::remove_file(rb.join("prompt/two.md")).unwrap();
    let rep = reconcile(&b).await.unwrap();
    assert_eq!(rep.deleted, ["prompt/two.md"]);
    reconcile(&a).await.unwrap();
    assert!(!ra.join("prompt/two.md").exists());
    assert_eq!(prompts(&a).await, ["prompt/one.md"]);
}

#[tokio::test]
async fn an_upgrade_keeps_the_index_of_the_folder_it_describes() {
    let (a, b, _d) = two_installs().await;
    add_prompt(&a, "one", "First.").await;
    add_prompt(&a, "two", "Second.").await;
    reconcile(&a).await.unwrap();
    as_before_folders(&a).await;
    let old = a.store().library_fs_entries("").await.unwrap();

    // An empty folder does not take the rows, nor delete by them.
    let rep = reconcile(&b).await.unwrap();
    assert!(rep.deleted.is_empty(), "{rep:?}");
    assert_eq!(a.store().library_fs_entries("").await.unwrap(), old);

    // The folder they describe does, and reads nothing in again.
    let rep = reconcile(&a).await.unwrap();
    assert!(rep.read.is_empty() && rep.deleted.is_empty(), "{rep:?}");
    assert!(a.store().library_fs_entries("").await.unwrap().is_empty());
    let folder = folder_key(&a, &root(&a).await).unwrap();
    assert_eq!(a.store().library_fs_entries(&folder).await.unwrap(), old);
}

#[tokio::test]
async fn an_upgrade_does_not_delete_what_the_folder_lacks() {
    let (core, _d) = core().await;
    let root = root(&core).await;
    add_prompt(&core, "one", "First.").await;
    add_prompt(&core, "two", "Second.").await;
    reconcile(&core).await.unwrap();
    as_before_folders(&core).await;
    // Indexed by another machine, so never in this folder.
    std::fs::remove_file(root.join("prompt/two.md")).unwrap();
    let rep = reconcile(&core).await.unwrap();
    assert!(rep.deleted.is_empty(), "{rep:?}");
    assert_eq!(prompts(&core).await, ["prompt/one.md", "prompt/two.md"]);
    assert!(root.join("prompt/two.md").exists());
}

#[tokio::test]
async fn moving_to_an_empty_folder_deletes_nothing() {
    let (core, d) = core().await;
    add_prompt(&core, "one", "First.").await;
    reconcile(&core).await.unwrap();
    let to = d.path().join("elsewhere");
    core.store()
        .set_setting(DIR, &to.display().to_string())
        .await
        .unwrap();
    let rep = reconcile(&core).await.unwrap();
    assert!(rep.deleted.is_empty(), "{rep:?}");
    assert_eq!(prompts(&core).await, ["prompt/one.md"]);
    assert!(to.join("prompt/one.md").exists());
}

#[test]
fn an_install_keeps_one_id() {
    let d = tempfile::tempdir().unwrap();
    let ids: BTreeSet<String> = std::thread::scope(|s| {
        let t: Vec<_> = (0..8)
            .map(|_| s.spawn(|| install_id(d.path()).unwrap()))
            .collect();
        t.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert_eq!(ids.len(), 1, "{ids:?}");
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    std::fs::write(d.path().join(ID_FILE), "").unwrap();
    assert!(install_id(d.path()).is_err());
}
