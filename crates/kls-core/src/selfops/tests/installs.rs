//! Hooks and MCP servers against stand-in hosts that fetch each document the
//! way belai does.

use std::collections::BTreeMap;

use serde_json::Value;

use super::*;
use crate::gateway::{DispatchSpec, JobNeeds, JobOutcome, NodeGateway};
use crate::sessions::Completion;

/// Hosts that install what they are sent. The node id is the host's name.
struct Hosts {
    core: Core,
    online: Mutex<Vec<String>>,
    /// Hosts that refuse every install.
    broken: Mutex<Vec<String>>,
    /// The document each host holds, by host.
    holds: Mutex<BTreeMap<String, Value>>,
    sent: Mutex<i64>,
}

#[async_trait::async_trait]
impl NodeGateway for Hosts {
    async fn online(&self) -> Vec<String> {
        self.online.lock().unwrap().clone()
    }

    async fn dispatch(&self, node: &str, spec: DispatchSpec) -> Result<String> {
        let id = {
            let mut n = self.sent.lock().unwrap();
            *n += 1;
            format!("d{n}")
        };
        assert!(spec.overwrite);
        self.core
            .store()
            .insert_dispatch(&kls_store::sessions::Dispatch {
                id: id.clone(),
                node_id: node.into(),
                kind: spec.kind.clone(),
                spec_json: serde_json::to_string(&spec)?,
                ..Default::default()
            })
            .await?;
        let error = if self.broken.lock().unwrap().iter().any(|b| b == node) {
            "sync is off".to_string()
        } else {
            match self
                .core
                .library_fetch_files(node, &id, &spec.library[0])
                .await
            {
                Ok((_, doc, _)) => {
                    let doc = serde_json::from_slice(&doc)?;
                    self.holds.lock().unwrap().insert(node.into(), doc);
                    String::new()
                }
                Err(e) => format!("{e:#}"),
            }
        };
        let status = if error.is_empty() { "ok" } else { "refused" };
        let done = Completion {
            job_id: id.clone(),
            status: status.into(),
            error,
            ..Default::default()
        };
        self.core.complete(node, &done).await?;
        Ok(id)
    }

    async fn job(
        &self,
        _node_id: Option<&str>,
        _kind: &str,
        _payload_json: &str,
        _needs: JobNeeds,
        _timeout_ms: i64,
    ) -> Result<JobOutcome> {
        bail!("no jobs here")
    }
}

async fn fleet() -> (Core, Arc<Hosts>, tempfile::TempDir) {
    let (core, dir) = core().await;
    let mut info = kls_store::HostInfo::default();
    info.capabilities.dispatch_kinds = vec!["library_install".into()];
    for n in ["one", "two"] {
        let store = core.store();
        store
            .insert_node(n, n, &info, &format!("serial-{n}"), &format!("tok-{n}"))
            .await
            .unwrap();
    }
    let hosts = Arc::new(Hosts {
        core: core.clone(),
        online: Mutex::new(vec!["one".into(), "two".into()]),
        broken: Mutex::default(),
        holds: Mutex::default(),
        sent: Mutex::default(),
    });
    core.set_gateway(hosts.clone());
    (core, hosts, dir)
}

const SERVER: &str = r#"{"name":"gh","transport":"stdio","command":"gh-mcp","args":["--org","acme"],"env":{"REGION":"eu-secret-place","GH_TOKEN":"env:GH_TOKEN"}}"#;

async fn add_server(core: &Core, hosts: &str) -> String {
    let save = format!(r#"{{"action":"mcp.save","document":{SERVER},"hosts":{hosts}}}"#);
    apply(core, &save).await
}

/// Proposes and applies; the note it leaves.
async fn apply(core: &Core, json: &str) -> String {
    let mut s = propose(core, json).await;
    assert!(s.pending.is_some(), "{json}: {}", note(&s));
    s.decide_with(core, true, "", script(&["Ok."]))
        .await
        .unwrap();
    note(&s).to_string()
}

async fn refused(core: &Core, json: &str, why: &str) {
    let s = propose(core, json).await;
    assert!(s.pending.is_none(), "{json}");
    assert!(note(&s).contains(why), "{json}: {}", note(&s));
}

async fn version(core: &Core, kind: &str, name: &str) -> Option<i64> {
    let item = core.store().library_item_by_name(kind, name).await.unwrap();
    item.map(|i| i.latest_version)
}

#[tokio::test]
async fn the_model_never_sees_a_servers_values_and_can_keep_them() {
    let (core, hosts, _d) = fleet().await;
    let said = add_server(&core, r#"["one"]"#).await;
    assert!(said.contains("one: installed"), "{said}");
    assert!(!said.contains("acme"), "{said}");

    // What the model is told, word for word.
    let mut s = Session::on(remote("acme"));
    let read = block(r#"{"action":"mcp.read","name":"gh"}"#);
    s.send_with(&core, "look", script(&[&read, "Ok."]))
        .await
        .unwrap();
    let told = format!("{:?}", s.history);
    assert!(
        told.contains("env:GH_TOKEN") && told.contains("<kept 1>"),
        "{told}"
    );
    assert!(
        !told.contains("eu-secret-place") && !told.contains("--org"),
        "{told}"
    );

    let save = r#"{"action":"mcp.save","version":1,"hosts":["one"],"document":{"name":"gh","transport":"stdio","command":"gh-mcp","args":["-v","<kept 0>","<kept 1>"],"env":{"REGION":"<kept>","GH_TOKEN":"env:GH_TOKEN"}}}"#;
    let s = propose(&core, save).await;
    // The person sees the whole document.
    let shown = &s.pending.as_ref().unwrap().preview;
    assert!(shown.contains("eu-secret-place"), "{shown}");
    apply(&core, save).await;
    let held = hosts.holds.lock().unwrap()["one"].clone();
    assert_eq!(held["args"], json!(["-v", "--org", "acme"]));
    assert_eq!(held["env"]["REGION"], "eu-secret-place");

    // A value is kept only where it was.
    let moved = save
        .replace("\"version\":1", "\"version\":2")
        .replace("REGION", "PLACE");
    refused(&core, &moved, "no value to keep").await;

    let back = r#"{"action":"mcp.restore","name":"gh","version":2,"hosts":["one"]}"#;
    apply(&core, back).await;
    let held = hosts.holds.lock().unwrap()["one"].clone();
    assert_eq!(held["args"], json!(["--org", "acme"]));
}

#[tokio::test]
async fn a_server_leaves_the_library_once_every_host_has_it_off() {
    let (core, hosts, _d) = fleet().await;
    add_server(&core, r#"["one","two"]"#).await;
    let remove = |v: i64| format!(r#"{{"action":"mcp.remove","name":"gh","version":{v}}}"#);

    hosts.broken.lock().unwrap().push("two".into());
    let said = apply(&core, &remove(1)).await;
    assert!(
        said.contains("two: NOT installed") && said.contains("kept in the library"),
        "{said}"
    );
    assert_eq!(hosts.holds.lock().unwrap()["one"]["disabled"], true);
    assert_eq!(version(&core, "mcp", "gh").await, Some(2));

    hosts.broken.lock().unwrap().clear();
    hosts.online.lock().unwrap().retain(|n| n == "one");
    let said = apply(&core, &remove(2)).await;
    assert!(said.contains("not reached: two"), "{said}");
    assert_eq!(version(&core, "mcp", "gh").await, Some(2));

    // One is offline but already has the disabled version.
    *hosts.online.lock().unwrap() = vec!["two".into()];
    apply(&core, &remove(2)).await;
    assert_eq!(hosts.holds.lock().unwrap()["two"]["disabled"], true);
    assert_eq!(version(&core, "mcp", "gh").await, None);
}

#[tokio::test]
async fn nothing_is_saved_when_it_cannot_be_installed() {
    let (core, hosts, _d) = fleet().await;
    let save = format!(r#"{{"action":"mcp.save","document":{SERVER},"hosts":["one"]}}"#);
    let mut waiting = propose(&core, &save).await;
    crate::control::set_a2a_blackout(&core, true, "quiet", "owner")
        .await
        .unwrap();
    refused(&core, &save, "blackout").await;
    waiting
        .decide_with(&core, true, "", script(&["Oh."]))
        .await
        .unwrap();
    assert!(note(&waiting).contains("not applied"), "{}", note(&waiting));
    assert_eq!(version(&core, "mcp", "gh").await, None);
    crate::control::set_a2a_blackout(&core, false, "", "owner")
        .await
        .unwrap();

    hosts.online.lock().unwrap().clear();
    refused(&core, &save, "offline").await;
    refused(&core, &save.replace("gh-mcp", ""), "command").await;
    let token = save.replace("acme", &format!("ghp_{}", "a1".repeat(18)));
    refused(&core, &token, "secret").await;
    refused(&core, &save.replace("acme", "ac\u{202e}me"), "do not show").await;
}

#[tokio::test]
async fn a_hooks_scripts_are_confirmed_by_name() {
    let (core, hosts, _d) = fleet().await;
    let body = |cmd: &str| {
        format!(
            r#"{{"name":"guard","hooks":{{"PreToolUse":[{{"matcher":"Bash","hooks":[{{"type":"command","command":"{cmd}"}}]}}]}}}}"#
        )
    };
    let (id, v) = vault::save_library(&core, "", "hook", "guard", "", &body("guard.sh"), "")
        .await
        .unwrap();
    let files = [("guard.sh".to_string(), b"#!/bin/sh\nexit 0\n".to_vec())];
    core.store()
        .save_bundle_files(&id, v, &files)
        .await
        .unwrap();

    let save = format!(
        r#"{{"action":"hooks.save","version":1,"document":{},"hosts":["one"]}}"#,
        body("guard.sh --strict")
    );
    let mut s = propose(&core, &save).await;
    let p = s.pending.as_ref().unwrap_or_else(|| panic!("{}", note(&s)));
    assert_eq!(p.confirm(), Some("guard"));
    assert!(p.preview.contains("guard.sh  17 B"), "{}", p.preview);
    assert!(s.decide_with(&core, true, "", script(&[])).await.is_err());
    s.decide_with(&core, true, "guard", script(&["Ok."]))
        .await
        .unwrap();
    assert!(note(&s).contains("one: installed"), "{}", note(&s));
    assert!(hosts.holds.lock().unwrap().contains_key("one"));

    let s = propose(
        &core,
        r#"{"action":"hooks.delete","name":"guard","version":2}"#,
    )
    .await;
    let shown = &s.pending.as_ref().unwrap().preview;
    assert!(shown.contains("keeps running on one"), "{shown}");
}

#[tokio::test]
async fn a_change_made_elsewhere_is_not_overwritten() {
    let (core, _hosts, _d) = fleet().await;
    add_server(&core, "[]").await;
    let off = SERVER.replacen('{', r#"{"disabled":true,"#, 1);
    let save = format!(r#"{{"action":"mcp.save","version":1,"document":{off}}}"#);
    let mut s = propose(&core, &save).await;
    let other = SERVER.replace("acme", "other");
    vault::save_library(&core, "", "mcp", "gh", "", &other, "")
        .await
        .unwrap();
    s.decide_with(&core, true, "", script(&["Oh."]))
        .await
        .unwrap();
    assert!(note(&s).contains("changed in the library"), "{}", note(&s));
    assert_eq!(version(&core, "mcp", "gh").await, Some(2));
}

#[tokio::test]
async fn a_policy_change_is_a_pull_request_to_a_managed_repository() {
    let (core, _d) = core().await;
    let forge = Arc::new(Pulls::default());
    core.set_pull_requests(forge.clone());
    let repo = |name: &str, managed| kls_store::github::GhRepo {
        full_name: format!("acme/{name}"),
        owner: "acme".into(),
        name: name.into(),
        managed,
        ..Default::default()
    };
    for r in [repo("app", true), repo("other", false)] {
        core.store().gh_upsert_repo(&r).await.unwrap();
        core.store()
            .gh_set_repo_managed(&r.full_name, r.managed)
            .await
            .unwrap();
    }
    let old = ".vulnetix/ai-firewall.yaml";
    *forge.file.lock().unwrap() = Some((old, "mode: audit\n"));
    let at = &crate::library_fs::sha("mode: audit\n")[..12];
    let json = format!(
        r#"{{"action":"policy.propose","repo":"acme/app","file":"ai-firewall","version":"{at}","text":"mode: block","summary":"block by default","why":"Audit is over."}}"#
    );
    refused(&core, &json.replace("acme/app", "acme/other"), "manages").await;
    refused(&core, &json.replace("ai-firewall", "ci"), "file is").await;
    refused(&core, &json.replace("mode: block", "- block"), "by name").await;
    refused(&core, &json.replace(at, "000000000000"), "read it again").await;

    let shown = propose(&core, &json).await.pending.unwrap().preview;
    assert!(shown.contains("-mode: audit\n+mode: block"), "{shown}");
    let said = apply(&core, &json).await;
    assert!(said.contains("once it is merged"), "{said}");
    let sent = forge.opened.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert!(!sent[0].fork);
    // Changed where the repository has it.
    let file = |path: &str| (path.to_string(), "mode: block\n".to_string());
    assert_eq!(sent[0].files, [file(old)]);

    // A new one goes in the folder in use now.
    *forge.file.lock().unwrap() = None;
    apply(&core, &json.replace(&format!(r#""version":"{at}","#), "")).await;
    let sent = forge.opened.lock().unwrap().clone();
    assert_eq!(sent[1].files, [file(".vulnesis/ai-firewall.yaml")]);
}

#[derive(Default)]
struct Pulls {
    /// The one file the repository has: path and text.
    file: Mutex<Option<(&'static str, &'static str)>>,
    opened: Mutex<Vec<crate::contribute::PullRequest>>,
}

#[async_trait::async_trait]
impl crate::contribute::PullRequests for Pulls {
    async fn route(&self, _repo: &str) -> Result<crate::contribute::Route> {
        Ok(crate::contribute::Route {
            login: "ana".into(),
            can_push: true,
            public: false,
        })
    }
    async fn file(&self, _repo: &str, path: &str) -> Result<Option<String>> {
        let has = self.file.lock().unwrap().filter(|(p, _)| *p == path);
        Ok(has.map(|(_, t)| t.to_string()))
    }
    async fn open(&self, pr: &crate::contribute::PullRequest) -> Result<String> {
        self.opened.lock().unwrap().push(pr.clone());
        Ok("https://example.com/pull/1".into())
    }
}

#[tokio::test]
async fn a_contribution_waits_for_the_person() {
    let (core, _d) = core().await;
    let forge = Arc::new(Pulls::default());
    core.set_pull_requests(forge.clone());
    crate::vault::save_library(&core, "", "prompt", "triage", "", "Sort them.\n", "")
        .await
        .unwrap();
    crate::library_fs::reconcile(&core).await.unwrap();
    let json = r#"{"action":"contribute.propose","paths":["prompt/triage.md"],"summary":"add a triage prompt","why":"It helps."}"#;
    let shown = propose(&core, json).await.pending.unwrap().preview;
    assert!(shown.starts_with("PUBLIC"), "{shown}");
    assert!(shown.contains("Sort them."), "{shown}");
    assert!(forge.opened.lock().unwrap().is_empty());
    let said = apply(&core, json).await;
    assert!(said.contains("https://example.com/pull/1"), "{said}");
    assert_eq!(forge.opened.lock().unwrap().len(), 1);
}
