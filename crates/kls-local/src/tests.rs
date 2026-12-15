//! Sessions against a stand-in harness, through the real hub and store.

mod terminal;

use super::*;
use kls_core::harness::HarnessRequest;
use kls_core::sessions::{Entry, Session};

struct Rig {
    core: Core,
    hub: Hub,
    end: watch::Sender<End>,
    task: tokio::task::JoinHandle<()>,
    work: PathBuf,
    tmp: tempfile::TempDir,
    harness: String,
    /// How the sessions run, if not as it is set.
    run: String,
}

fn found() -> Found {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-claude.sh");
    Found {
        profile: profile::by_id("claude-code"),
        launch: None,
        path: "/bin/sh".into(),
        pre: vec![script.display().to_string()],
        info: kls_store::HarnessInfo {
            id: "claude-code".into(),
            name: "Claude Code".into(),
            version: "2.1.346".into(),
            state: "launch".into(),
            resume: true,
            logged_in: true,
            modes: vec!["default".into(), "plan".into()],
            ..Default::default()
        },
    }
}

/// Serves `hub` as the app does, without waiting for belai first.
fn serve(
    hub: &Hub,
    home: &Path,
    fixed: Vec<Found>,
) -> (watch::Sender<End>, tokio::task::JoinHandle<()>) {
    let (end, mut stop) = watch::channel(End::No);
    let host = Host {
        hub: hub.clone(),
        home: home.into(),
        fixed: Some(fixed),
    };
    let task = tokio::spawn(async move {
        host.serve(&mut stop).await.unwrap();
    });
    (end, task)
}

async fn until<T, F: Future<Output = Option<T>>>(what: &str, f: impl Fn() -> F) -> T {
    for _ in 0..3000 {
        if let Some(x) = f().await {
            return x;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("waited in vain: {what}");
}

impl Rig {
    async fn new() -> Self {
        Self::with(vec![found()], None).await
    }

    async fn with(found: Vec<Found>, home: Option<PathBuf>) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        std::fs::create_dir_all(work.join("repo")).unwrap();
        let work = std::fs::canonicalize(work).unwrap();
        let core = Core::open(&tmp.path().join("data"), None).await.unwrap();
        let dirs = work.display().to_string();
        core.store().set_setting(keys::DIRS, &dirs).await.unwrap();
        let hub = kls_node::hub(core.clone()).await.unwrap();
        let home = home.unwrap_or_else(|| tmp.path().into());
        let (end, task) = serve(&hub, &home, found);
        let r = Self {
            core,
            hub,
            end,
            task,
            work,
            tmp,
            harness: "claude-code".into(),
            run: String::new(),
        };
        r.node().await;
        r
    }

    async fn node(&self) -> Node {
        let id = until("the local node links", async || {
            self.hub.online().await.first().cloned()
        });
        self.core.store().node(&id.await).await.unwrap().unwrap()
    }

    async fn ask(&self, prompt: &str, cwd: &Path) -> Result<String> {
        self.ask_for("", prompt, cwd).await
    }

    /// As a step of the workflow run `run_id`, when there is one.
    async fn ask_for(&self, run_id: &str, prompt: &str, cwd: &Path) -> Result<String> {
        let n = self.node().await;
        let req = HarnessRequest {
            node_id: n.id.clone(),
            harness: self.harness.clone(),
            run: self.run.clone(),
            cwd: cwd.display().to_string(),
            prompt: prompt.into(),
            actor: "owner".into(),
            run_id: run_id.into(),
            ..Default::default()
        };
        self.core
            .dispatch_harness(&req, &n.host.harnesses, &[], &self.hub)
            .await
    }

    async fn session(&self, dispatch: &str, want: &str) -> Session {
        until(want, async || {
            let d = self.core.store().dispatch(dispatch).await.unwrap().unwrap();
            assert_ne!(d.status, "failed", "{}", d.error);
            let s = self.core.store().session(&d.session_id).await.unwrap();
            s.filter(|s| s.state == want)
        })
        .await
    }

    async fn start(&self, prompt: &str, want: &str) -> Session {
        let d = self.ask(prompt, &self.work.join("repo")).await.unwrap();
        self.session(&d, want).await
    }

    async fn refused(&self, dispatch: &str) -> String {
        until("a refusal", async || {
            let d = self.core.store().dispatch(dispatch).await.unwrap().unwrap();
            (d.status == "failed").then_some(d.error)
        })
        .await
    }

    async fn texts(&self, s: &Session) -> Vec<String> {
        let all: Vec<Entry> = self.core.store().entries(&s.id, 0, 100).await.unwrap();
        all.iter()
            .map(|e| format!("{}: {}", e.role, e.text))
            .collect()
    }

    /// The process the stand-in left running.
    async fn child(&self) -> i32 {
        let at = self.work.join("repo/child.pid");
        until("the harness starts something", async || {
            std::fs::read_to_string(&at).ok()?.trim().parse().ok()
        })
        .await
    }
}

async fn gone(pid: i32) {
    until("it has gone", async || {
        // SAFETY: signal 0 only asks whether the process exists.
        let there = unsafe { libc::kill(pid, 0) == 0 };
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        (!there || stat.contains(") Z ")).then_some(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_runs_goes_on_and_stops() {
    let r = Rig::new().await;
    let s = r.start("say hello", "idle").await;
    assert_eq!(r.texts(&s).await, ["user: say hello", "assistant: hello"]);
    assert_eq!(
        (s.kind.as_str(), s.provider.as_str()),
        ("harness", "claude-code")
    );
    assert_eq!((s.input_tokens, s.cost_usd), (10, 0.5));
    r.core
        .queue_prompt_from(&s.id, "again", "owner")
        .await
        .unwrap();
    until("a second answer", async || {
        (r.texts(&s).await.len() == 4).then_some(())
    })
    .await;
    let s = until("each run adds up", async || {
        let s = r.session(&s.dispatch_id, "idle").await;
        ((s.input_tokens, s.cost_usd) == (20, 1.0)).then_some(s)
    })
    .await;
    let args = std::fs::read_to_string(r.work.join("repo/args.log")).unwrap();
    let args: Vec<&str> = args.lines().collect();
    assert!(args[0].contains("--session-id"), "{args:?}");
    assert!(args[1].contains("--resume 11111111-2222"), "{args:?}");
    let env = std::fs::read_to_string(r.work.join("repo/env.log")).unwrap();
    assert!(!env.contains("CARGO_"), "only the named variables go in");
    r.core.queue_command(&s.id, "stop", &[]).await.unwrap();
    let s = r.session(&s.dispatch_id, "ended").await;
    assert_eq!(s.end_reason, "user_stop");
}

/// Starts a session with launch options `opts`; the dispatch id or why not.
async fn with_options(r: &Rig, opts: serde_json::Value) -> Result<String> {
    let n = r.node().await;
    let req = HarnessRequest {
        node_id: n.id.clone(),
        harness: r.harness.clone(),
        cwd: r.work.join("repo").display().to_string(),
        prompt: "say hello".into(),
        actor: "owner".into(),
        options: serde_json::from_value(opts).unwrap(),
        ..Default::default()
    };
    r.core
        .dispatch_harness(&req, &n.host.harnesses, &[], &r.hub)
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn launch_options_reach_the_harness_and_blocked_ones_do_not() {
    let r = Rig::new().await;
    let opts = serde_json::json!({
        "effort": "high",
        "append_system_prompt": {"text": "Never push to main."},
    });
    let d = with_options(&r, opts).await.unwrap();
    r.session(&d, "idle").await;
    let args = std::fs::read_to_string(r.work.join("repo/args.log")).unwrap();
    assert!(
        args.contains("--effort high --append-system-prompt Never push to main."),
        "{args}"
    );
    let e = with_options(&r, serde_json::json!({"skip_permissions": true}))
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("never passes"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn what_comes_after_start_is_applied_before_hand_off() {
    use kls_core::sessions::handoff;
    let r = Rig::new().await;
    let _sweeps = kls_core::sweeps::start(&r.core);
    let n = r.node().await;
    let req = HarnessRequest {
        node_id: n.id.clone(),
        harness: r.harness.clone(),
        cwd: r.work.join("repo").display().to_string(),
        prompt: "say hello".into(),
        actor: "owner".into(),
        after_start: "/fast\nsay hello again".into(),
        ..Default::default()
    };
    let d = r
        .core
        .dispatch_harness(&req, &n.host.harnesses, &[], &r.hub)
        .await
        .unwrap();
    let s = r.session(&d, "idle").await;
    let v = until("the hand-off is ready", async || {
        let v = handoff::of_session(&r.core, &s.id).await.unwrap()?;
        (!v.locked()).then_some(v)
    })
    .await;
    assert_eq!((v.done, v.total), (2, 2));
    let outcomes: Vec<_> = v
        .notes
        .iter()
        .map(|n| (n.label.as_str(), n.outcome.as_str()))
        .collect();
    assert_eq!(
        outcomes,
        [("/fast", "skipped"), ("Send “say hello again”", "applied")]
    );
    let texts = r.texts(&s).await;
    assert_eq!(
        texts.iter().filter(|t| t.starts_with("user:")).count(),
        2,
        "{texts:?}"
    );
    // A line that is no command refuses the start.
    let bad = HarnessRequest {
        after_start: "/a;b".into(),
        ..req
    };
    let e = r
        .core
        .dispatch_harness(&bad, &n.host.harnesses, &[], &r.hub)
        .await
        .unwrap_err();
    assert!(e.to_string().contains("not a command"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_waits_for_the_owner() {
    let r = Rig::new().await;
    for (say, said) in [
        ("allow_once", "assistant: wrote it"),
        ("deny", "assistant: was told no"),
    ] {
        let s = r.start("write a note", "waiting").await;
        assert!(s.pending_question.contains("Write"), "{s:?}");
        r.core
            .queue_ask_answer(&s.id, "r1", say, "", "owner")
            .await
            .unwrap();
        let s = r.session(&s.dispatch_id, "idle").await;
        assert_eq!(r.texts(&s).await.last().unwrap(), said);
        assert_eq!(s.pending_question_id, "");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_its_folders_and_only_harness_sessions() {
    let r = Rig::new().await;
    let out = r.tmp.path().join("elsewhere");
    std::fs::create_dir(&out).unwrap();
    let d = r.ask("say hello", &out).await.unwrap();
    assert!(r.refused(&d).await.contains("is not in a folder"));
    // A link inside an allowed folder does not lead out of it.
    let link = r.work.join("link");
    std::os::unix::fs::symlink(&out, &link).unwrap();
    let d = r.ask("say hello", &link).await.unwrap();
    assert!(r.refused(&d).await.contains("is not in a folder"));
    let d = r.ask("/permissions", &r.work).await.unwrap();
    assert!(r.refused(&d).await.contains("cannot start with"));
    let n = r.node().await;
    let spec = kls_core::gateway::DispatchSpec {
        kind: "session".into(),
        cwd: r.work.display().to_string(),
        prompt: "belai work".into(),
        ..Default::default()
    };
    let gw = r.core.gateway().unwrap();
    let e = gw.dispatch(&n.id, spec).await.unwrap_err().to_string();
    assert!(e.contains("harness sessions only"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_kill_switch_ends_it_and_what_it_started() {
    let r = Rig::new().await;
    let s = r.start("hang on", "live").await;
    let pid = r.child().await;
    kls_core::control::pause(&r.core, "test").await.unwrap();
    let e = r.ask("say hello", &r.work).await.unwrap_err().to_string();
    assert!(e.contains("paused"), "{e}");
    tokio::time::sleep(BEAT + Duration::from_secs(1)).await;
    let s = r.session(&s.dispatch_id, "live").await;
    kls_core::control::stop(&r.core, "test").await.unwrap();
    let s = r.session(&s.dispatch_id, "ended").await;
    assert_eq!(s.end_reason, "user_stop");
    gone(pid).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_ends_it_and_the_next_start_serves_again() {
    let r = Rig::new().await;
    let s = r.start("hang on", "live").await;
    let pid = r.child().await;
    r.end.send(End::Closing).unwrap();
    r.task.await.unwrap();
    gone(pid).await;
    let s = r.core.store().session(&s.id).await.unwrap().unwrap();
    assert_eq!(s.end_reason, "host_shutdown");
    until("the link closes", async || {
        r.hub.online().await.is_empty().then_some(())
    })
    .await;
    let (end, task) = serve(&r.hub, r.tmp.path(), vec![found()]);
    let r = Rig { end, task, ..r };
    assert_eq!(r.node().await.id, s.node_id, "the same node again");
    r.start("say hello", "idle").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_interrupt_stops_the_turn_and_a_crash_says_why() {
    let r = Rig::new().await;
    let s = r.start("hang on", "live").await;
    let pid = r.child().await;
    r.core.queue_command(&s.id, "interrupt", &[]).await.unwrap();
    let s = r.session(&s.dispatch_id, "idle").await;
    gone(pid).await;
    assert_eq!(r.texts(&s).await.last().unwrap(), "system: Interrupted.");
    let s = r.start("crash now", "idle").await;
    let last = r.texts(&s).await.pop().unwrap();
    assert_eq!(last, "error: Claude Code stopped: the disk is full");
}

/// A workflow step waits for the end of its session.
async fn a_steps_session_ends_with_its_work(r: &Rig) {
    let repo = r.work.join("repo");
    for (prompt, reason) in [("say hello", "completed"), ("crash now", "error")] {
        let d = r.ask_for("run1", prompt, &repo).await.unwrap();
        let s = r.session(&d, "ended").await;
        assert_eq!(s.end_reason, reason, "{prompt}: {:?}", r.texts(&s).await);
        assert!(r.texts(&s).await.len() > 1);
    }
    let d = r.ask_for("run1", "hang", &repo).await.unwrap();
    let s = r.session(&d, "live").await;
    let child = r.child().await;
    r.core.queue_command(&s.id, "interrupt", &[]).await.unwrap();
    let s = r.session(&d, "ended").await;
    assert_eq!(s.end_reason, "user_stop", "broken off is not done");
    gone(child).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workflows_session_ends_with_its_work() {
    a_steps_session_ends_with_its_work(&Rig::new().await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_host_stops_and_stays_away() {
    let r = Rig::new().await;
    let s = r.start("hang on", "live").await;
    let n = r.node().await;
    r.core.store().revoke_node(&n.id, "test").await.unwrap();
    r.task.await.unwrap();
    let s = r.core.store().session(&s.id).await.unwrap().unwrap();
    assert_eq!(s.state, "ended");
    let (_end, task) = serve(&r.hub, r.tmp.path(), vec![found()]);
    task.await.unwrap();
    assert!(!r.hub.online().await.contains(&n.id));
}

/// One tiny prompt and one more to each harness installed here, on its own
/// sign-in: `cargo test -p kls-local -- --ignored --nocapture`. HARNESS names
/// one, RUN=terminal runs it in its window, WORK is a folder they trust.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "uses the harnesses and accounts of this machine"]
async fn the_real_ones() {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let found = profile::find(&home).await;
    for f in &found {
        let i = &f.info;
        println!("{} {} {} {}", i.id, i.version, i.state, i.detail);
    }
    let only = std::env::var("HARNESS").unwrap_or_default();
    let able = found
        .iter()
        .filter(|f| f.info.launchable())
        .filter(|f| f.info.id == only || (only.is_empty() && f.profile.is_some()));
    for id in able.map(|f| f.info.id.clone()) {
        let mut r = Rig::with(found.clone(), Some(home.clone())).await;
        r.harness = id.clone();
        r.run = std::env::var("RUN").unwrap_or_default();
        if let Some(dir) = std::env::var_os("WORK") {
            // A folder the harnesses trust already, so none asks first.
            r.work = std::fs::canonicalize(dir).unwrap();
            std::fs::create_dir_all(r.work.join("repo")).unwrap();
            let dirs = r.work.display().to_string();
            r.core.store().set_setting(keys::DIRS, &dirs).await.unwrap();
            tokio::time::sleep(BEAT + Duration::from_secs(1)).await;
        }
        let s = r
            .start("Reply with the single word yes. Use no tools.", "idle")
            .await;
        r.core
            .queue_prompt_from(&s.id, "Repeat your last reply in capitals.", "owner")
            .await
            .unwrap();
        until("a second answer", async || {
            let t = r.texts(&s).await;
            println!("{id}: {}", t.last().unwrap());
            t.iter().any(|t| t == "assistant: YES").then_some(())
        })
        .await;
        let s = r.session(&s.dispatch_id, "idle").await;
        println!("{id}: {:#?}", r.texts(&s).await);
        println!(
            "{id}: {} {} in {} out {} $",
            s.model, s.input_tokens, s.output_tokens, s.cost_usd
        );
        r.core.queue_command(&s.id, "stop", &[]).await.unwrap();
        r.session(&s.dispatch_id, "ended").await;
    }
}
