//! A changed launch profile on a running server, with a fake broker: kept
//! when the server gets ready, taken back when it does not.

use std::sync::Arc;

use super::*;
use crate::gateway::{DispatchSpec, JobNeeds, JobOutcome, NodeGateway};
use crate::hosts::{self, HostManage, Inventory};
use crate::library_fs;
use crate::llm::profile_files;
use crate::llm::status::ModelServer;

struct Online;

#[async_trait::async_trait]
impl NodeGateway for Online {
    async fn online(&self) -> Vec<String> {
        vec!["b1".into()]
    }
    async fn dispatch(&self, _: &str, _: DispatchSpec) -> Result<String> {
        anyhow::bail!("no dispatches")
    }
    async fn job(
        &self,
        _: Option<&str>,
        _: &str,
        _: &str,
        _: JobNeeds,
        _: i64,
    ) -> Result<JobOutcome> {
        anyhow::bail!("no jobs")
    }
}

const ID: &str = "gemma-4-e2b-llama-vulkan-q4km";
const PATH: &str = "launch-profiles/gemma-4-e2b-llama-vulkan-q4km.yaml";

struct T {
    core: Core,
    _dir: tempfile::TempDir,
}

/// The built-in text with another context size.
fn text(ctx: &str) -> String {
    let (_, t) = kls_builtin::FILES.iter().find(|(p, _)| *p == PATH).unwrap();
    assert!(t.contains("'131072'"));
    t.replace("'131072'", &format!("'{ctx}'"))
}

impl T {
    /// A provider that is on, with its built-in profile ready.
    async fn new() -> T {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path(), None).await.unwrap();
        let store = core.store();
        store
            .insert_join_token_kind("t1", "h", "", i64::MAX, "broker")
            .await
            .unwrap();
        store
            .insert_node_kind("b1", "gpu box", &Default::default(), "s1", "t1", "broker")
            .await
            .unwrap();
        core.set_gateway(Arc::new(Online));
        let inv = Inventory {
            at_ms: kls_store::now_ms(),
            manage: HostManage {
                host_actions: hosts::KINDS.iter().map(|(k, _)| k.to_string()).collect(),
                manage_level: "config".into(),
                manage_shell: false,
            },
            ..Default::default()
        };
        hosts::report_inventory(&core, "b1", &inv).await.unwrap();
        profile_files::register();
        providers::ensure_seed_profiles(&core).await.unwrap();
        let input = providers::ProviderInput {
            id: "gemma".into(),
            node_id: "b1".into(),
            profile_id: ID.into(),
            ..Default::default()
        };
        providers::save(&core, input).await.unwrap();
        let t = T { core, _dir: dir };
        providers::enable(&t.core, "gemma").await.unwrap();
        t.done().await;
        t.frame("ready", 10).await;
        assert_eq!(ctx(&t.run().await.ready_json), "131072");
        t
    }

    async fn run(&self) -> ProviderRun {
        self.core.store().provider_run("gemma").await.unwrap()
    }

    /// The broker finishes the last start it was asked for.
    async fn settle(&self, state: &str, error: &str) {
        let id = self.run().await.action_id;
        let s = self.core.store();
        assert!(s.settle_host_action(&id, state, error).await.unwrap());
    }

    async fn done(&self) {
        self.settle("done", "").await;
    }

    /// A frame `secs` from now.
    async fn frame(&self, state: &str, secs: i64) {
        let s = BrokerStatus {
            servers: vec![ModelServer {
                provider_id: "gemma".into(),
                state: state.into(),
                last_error_class: if state == "crashed" { "oom" } else { "" }.into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let at = kls_store::now_ms() + secs * 1000;
        observe_at(&self.core, "b1", &s, at).await.unwrap();
    }

    async fn save(&self, text: &str) -> Result<()> {
        library_fs::apply_text(&self.core, PATH, text, None)
            .await
            .map(|_| ())
    }

    async fn own(&self) -> String {
        let p = self.core.store().launch_profile(ID).await.unwrap().unwrap();
        ctx(&p.profile_json)
    }
}

fn ctx(json: &str) -> String {
    let p: LaunchProfile = serde_json::from_str(json).unwrap();
    p.values["ctx_size"].clone()
}

#[tokio::test]
async fn a_changed_file_is_switched_to_and_kept_once_ready() {
    let t = T::new().await;
    let say = library_fs::effect(&t.core, PATH, Some(&text("8192")))
        .await
        .unwrap();
    assert!(
        say.contains("gemma now") && say.contains("--ctx-size 8192"),
        "{say}"
    );
    t.save(&text("8192")).await.unwrap();
    t.frame("ready", 0).await;
    let r = t.run().await;
    assert_eq!((ctx(&r.sent_json).as_str(), r.trial), ("8192", TRYING));

    // The old server's last frames say nothing about the new one.
    t.frame("ready", 10).await;
    t.done().await;
    t.frame("ready", 0).await;
    t.frame("crashed", 0).await;
    assert_eq!(t.run().await.trial, TRYING);
    t.frame("loading", 10).await;
    t.frame("ready", 20).await;
    let r = t.run().await;
    assert_eq!((ctx(&r.ready_json).as_str(), r.trial), ("8192", SETTLED));

    // What is only shown restarts nothing.
    let sent = r.sent_at;
    t.save(&text("8192").replace("\nname: ", "\nname: My "))
        .await
        .unwrap();
    t.frame("ready", 30).await;
    let r = t.run().await;
    assert_eq!((r.sent_at, r.trial), (sent, SETTLED));

    // Without the file the built-in is back, and the server takes it.
    library_fs::delete(&t.core, PATH, None).await.unwrap();
    t.frame("ready", 0).await;
    assert_eq!(ctx(&t.run().await.sent_json), "131072");
    let row = t.core.store().launch_profile(ID).await.unwrap().unwrap();
    assert!(row.builtin);
}

#[tokio::test]
async fn a_profile_that_crashes_is_taken_back_until_it_changes() {
    let t = T::new().await;
    t.save(&text("2000000")).await.unwrap();
    t.frame("ready", 0).await;
    t.done().await;
    t.frame("crashed", 10).await;
    let r = t.run().await;
    assert_eq!((ctx(&r.sent_json).as_str(), r.trial), ("131072", SETTLED));
    assert!(r.failed_why.contains("oom"), "{}", r.failed_why);
    assert_eq!(t.own().await, "2000000", "the file stays as it was written");
    let back = r.action_id;
    t.frame("crashed", 20).await;
    assert_eq!(t.run().await.action_id, back, "one way back, once");

    // Turned off and on, it starts what worked.
    t.done().await;
    providers::disable(&t.core, "gemma").await.unwrap();
    providers::enable(&t.core, "gemma").await.unwrap();
    assert_eq!(ctx(&t.run().await.sent_json), "131072");

    // A person can try it again, and a changed one is tried by itself.
    t.done().await;
    retry(&t.core, "gemma").await.unwrap();
    t.frame("ready", 10).await;
    assert_eq!(ctx(&t.run().await.sent_json), "2000000");
    t.save(&text("4096")).await.unwrap();
    t.frame("loading", 10).await;
    assert_eq!(ctx(&t.run().await.sent_json), "4096");
}

#[tokio::test]
async fn a_refused_or_slow_start_is_taken_back() {
    let t = T::new().await;
    t.save(&text("8192")).await.unwrap();
    t.frame("ready", 0).await;
    let asked = t.run().await.action_id;
    t.settle("failed", "no such flag").await;
    // The old server never stopped, so nothing is sent.
    t.frame("ready", 10).await;
    let r = t.run().await;
    assert!(r.action_id.is_empty() && asked != r.action_id);
    assert!(r.failed_why.contains("no such flag"));
    assert_eq!(ctx(&r.sent_json), "131072");

    t.save(&text("4096")).await.unwrap();
    t.frame("ready", 0).await;
    t.done().await;
    t.frame("loading", 60).await;
    assert_eq!(t.run().await.trial, TRYING);
    t.frame("loading", READY_WITHIN_MS / 1000 + 60).await;
    let r = t.run().await;
    assert_eq!(ctx(&r.sent_json), "131072");
    assert!(r.failed_why.contains("30 minutes"));
}

#[tokio::test]
async fn files_that_would_break_a_provider_are_refused() {
    let t = T::new().await;
    for (bad, why) in [
        (
            text("8192").replace("served_model_name: gemma-4-e2b", "served_model_name: other"),
            "cannot change",
        ),
        (
            text("8192").replace("runtime: llama-server", "runtime: custom"),
            "any program",
        ),
        (text("lots"), "ctx"),
    ] {
        let e = t.save(&bad).await.unwrap_err();
        assert!(format!("{e:#}").to_lowercase().contains(why), "{e:#}");
    }
    assert_eq!(t.own().await, "131072");

    // A person's own profile in use stays until the provider leaves it.
    const MINE: &str = "launch-profiles/mine.yaml";
    let put = |s: String| {
        let core = t.core.clone();
        async move { library_fs::apply_text(&core, MINE, &s, None).await }
    };
    put(text("8192")).await.unwrap();
    providers::switch_profile(&t.core, "gemma", "mine")
        .await
        .unwrap();
    let e = library_fs::delete(&t.core, MINE, None).await.unwrap_err();
    assert!(format!("{e:#}").contains("gemma"), "{e:#}");
    // It crashes: back to the profile before it, which frees the file.
    t.done().await;
    t.frame("crashed", 10).await;
    let p = t.core.store().llm_provider("gemma").await.unwrap().unwrap();
    assert_eq!(p.profile_id, ID);
    library_fs::delete(&t.core, MINE, None).await.unwrap();
}

#[tokio::test]
async fn built_ins_follow_the_release_and_overrides_do_not() {
    let t = T::new().await;
    let s = t.core.store();
    let mut old = s.launch_profile(ID).await.unwrap().unwrap();
    old.profile_json = old.profile_json.replace("131072", "1024");
    s.upsert_launch_profile(&old).await.unwrap();
    assert_eq!(providers::ensure_seed_profiles(&t.core).await.unwrap(), 1);
    assert_eq!(t.own().await, "131072");
    t.save(&text("8192")).await.unwrap();
    assert_eq!(providers::ensure_seed_profiles(&t.core).await.unwrap(), 0);
    assert_eq!(t.own().await, "8192");
}

async fn kinds_sent(t: &T) -> Vec<String> {
    let mut k: Vec<String> = t
        .core
        .store()
        .host_actions("b1", 50)
        .await
        .unwrap()
        .into_iter()
        .filter(|a| a.state == "queued")
        .map(|a| a.kind)
        .collect();
    k.sort();
    k
}

#[tokio::test]
async fn freeing_a_broker_stops_every_server_under_the_kill_switch() {
    let t = T::new().await;
    // A server whose provider is gone is in the broker's frame only.
    let s = BrokerStatus {
        servers: vec![ModelServer {
            provider_id: "orphan".into(),
            state: "ready".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    t.core.broker_status_apply("b1", s).await.unwrap();
    crate::control::stop(&t.core, "incident").await.unwrap();
    assert_eq!(super::super::power::free(&t.core, "b1").await.unwrap(), 2);
    assert_eq!(kinds_sent(&t).await, ["server_stop", "server_stop"]);
    let p = t.core.store().llm_provider("gemma").await.unwrap().unwrap();
    assert!(!p.enabled);
    // Turning it on again is still refused.
    assert!(providers::enable(&t.core, "gemma").await.is_err());
}

#[tokio::test]
async fn stopping_a_broker_turns_its_providers_off() {
    let t = T::new().await;
    super::super::power::stop_broker(&t.core, "b1", None)
        .await
        .unwrap();
    assert_eq!(kinds_sent(&t).await, ["broker_stop"]);
    let p = t.core.store().llm_provider("gemma").await.unwrap().unwrap();
    assert!(!p.enabled);
}
