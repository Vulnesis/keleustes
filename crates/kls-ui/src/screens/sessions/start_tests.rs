use super::*;

#[derive(Default)]
struct Gw {
    sent: Mutex<Vec<(String, DispatchSpec)>>,
}

#[async_trait::async_trait]
impl kls_core::NodeGateway for Gw {
    async fn online(&self) -> Vec<String> {
        vec!["n1".into()]
    }
    async fn dispatch(&self, node_id: &str, spec: DispatchSpec) -> anyhow::Result<String> {
        let mut s = self.sent.lock().unwrap();
        s.push((node_id.into(), spec));
        Ok(format!("d{}", s.len()))
    }
    async fn job(
        &self,
        _: Option<&str>,
        _: &str,
        _: &str,
        _: kls_core::JobNeeds,
        _: i64,
    ) -> anyhow::Result<kls_core::gateway::JobOutcome> {
        anyhow::bail!("no jobs")
    }
}

fn on(node: &str) -> NewSession {
    NewSession {
        node_id: node.into(),
        cwd: " /src ".into(),
        prompt: " go \n".into(),
        ..NewSession::open()
    }
}

/// What a belai start sends.
fn started(n: &NewSession) -> (DispatchSpec, StartFields, Origin) {
    match n.outgoing(&HarnessCtx::default()).unwrap() {
        Outgoing::Start {
            node_id,
            spec,
            fields,
            origin,
        } => {
            assert_eq!(node_id, n.node_id);
            (*spec, *fields, origin)
        }
        o => panic!("not a belai start: {o:?}"),
    }
}

fn dispatch(id: &str, status: &str) -> Dispatch {
    Dispatch {
        id: id.into(),
        status: status.into(),
        ..Default::default()
    }
}

#[test]
fn an_untouched_dialog_sends_the_defaults() {
    let (spec, fields, origin) = started(&on("n1"));
    let want = DispatchSpec {
        kind: "session".into(),
        cwd: "/src".into(),
        prompt: "go".into(),
        mode: "agent".into(),
        ..Default::default()
    };
    assert_eq!(spec, want);
    assert_eq!(fields, StartFields::default());
    assert_eq!(origin, new_session_origin());
    let none = ListData::default();
    let hc = HarnessCtx::default();
    let n = on("n1");
    let f = Facts::new(&n, &none, &hc);
    assert_eq!((n.launch(&f).set, n.launch(&f).after.len()), (0, 0));
}

#[test]
fn session_worker_and_crew_send_only_what_is_in_view() {
    let mut n = on("n1");
    (n.agent, n.crew) = ("belai:builder".into(), "belai:repro".into());
    // Options of the other kind stay in the form, unsent.
    (n.stay, n.fill, n.git_sync) = (true, true, Some(false));
    let sent = |n: &NewSession| {
        let (s, f, _) = started(n);
        ((s.kind, s.agent, s.crew), (f.stay, f.fill, f.git_sync))
    };
    let ids = |k: &str, a: &str, c: &str| (k.to_string(), a.to_string(), c.to_string());
    let want = (
        ids("session", "belai:builder", ""),
        (false, false, Some(false)),
    );
    assert_eq!(sent(&n), want);
    n.run = RunAs::Worker;
    let want = (ids("worker", "belai:builder", ""), (true, false, None));
    assert_eq!(sent(&n), want);
    n.run = RunAs::Crew;
    assert_eq!(
        sent(&n),
        (ids("crew", "", "belai:repro"), (true, true, None))
    );
}

#[test]
fn answers_gates_and_plan_mode_are_sent() {
    let mut n = NewSession {
        answers: r#"[{"choose":0}]"#.into(),
        mode: "plan".into(),
        gate_on: vec!["finish_review".into(), "code_mode".into()],
        commit_mode: "off".into(),
        ..on("n1")
    };
    let (spec, f, _) = started(&n);
    assert_eq!(spec.mode, "plan");
    assert_eq!(f.answers_json, r#"[{"choose":0}]"#);
    assert_eq!(f.gates.get("finish_review").unwrap(), "on");
    assert_eq!(f.gates.get("code_mode").unwrap(), "off");
    assert_eq!(f.gates.get("commit_mode").unwrap(), "off");
    let none = ListData::default();
    let hc = HarnessCtx::default();
    let f = Facts::new(&n, &none, &hc);
    assert_eq!(n.launch(&f).set, 4, "mode, commit and two gates");
    n.answers = "not json".into();
    assert!(n.outgoing(&HarnessCtx::default()).is_err());
}

/// A host's Dispatch sends what its own window sent: no mode, the console
/// trigger with the host page, and the host page as the audit origin.
#[test]
fn a_host_dispatch_sends_what_its_window_did() {
    let mut origin = Origin::owner("repos");
    origin.reason = "nightly".into();
    let mut n = NewSession::on_host(Preset {
        node_id: "n1".into(),
        cwd: "/w".into(),
        dirs: vec!["/w".into()],
        origin: origin.clone(),
    });
    n.prompt = " go \n".into();
    let want = DispatchSpec {
        kind: "session".into(),
        cwd: "/w".into(),
        prompt: "go".into(),
        trigger: Some(Trigger {
            source: "console".into(),
            subject: origin.surface.clone(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let (spec, fields, by) = started(&n);
    assert_eq!((&spec, &by), (&want, &origin));
    assert_eq!(fields, StartFields::default());
    (n.run, n.agent) = (RunAs::Worker, "belai:scout".into());
    let want = DispatchSpec {
        kind: "worker".into(),
        agent: "belai:scout".into(),
        ..want
    };
    assert_eq!(started(&n).0, want);
}

#[test]
fn auto_sends_only_what_the_router_takes() {
    let mut n = NewSession {
        clone: "acme/web@main".into(),
        agent: "reviewer".into(),
        effort: "high".into(),
        ..on(AUTO_NODE)
    };
    // Chosen before Auto was: not in view, so it does not count.
    n.picker.harness = Some("codex".into());
    let Outgoing::Route { request, event } = n.outgoing(&HarnessCtx::default()).unwrap() else {
        panic!("not routed");
    };
    let want = kls_router::request::Request {
        prompt: "go".into(),
        repo: "acme/web".into(),
        cwd: "/src".into(),
        dispatch: "session".into(),
        agent: "reviewer".into(),
        mode: "agent".into(),
        ..Default::default()
    };
    assert_eq!(*request, want);
    assert_eq!(
        event,
        serde_json::json!({"source": "console", "prompt": "go", "cwd": "/src", "repo": "acme/web"})
    );
    assert_eq!(n.becomes(), "worker");
}

#[test]
fn a_harness_start_resumes_or_adopts_what_is_in_view() {
    let row = |dir: &str, id: &str| {
        let s = |x: &str| x.to_string();
        (s("n1"), s("codex"), s(dir), s(id), s("Title"))
    };
    let ctx = HarnessCtx {
        resumable: vec![
            row("/src", "own"),
            row("/src", "native"),
            row("/other", "far"),
        ],
        native_keys: vec![("n1".into(), "codex".into(), "native".into(), "key1".into())],
        ..Default::default()
    };
    let mut n = on("n1");
    n.picker.harness = Some("codex".into());
    let want = HarnessRequest {
        node_id: "n1".into(),
        harness: "codex".into(),
        cwd: "/src".into(),
        prompt: "go".into(),
        actor: "owner".into(),
        ..Default::default()
    };
    assert_eq!(n.outgoing(&ctx), Ok(Outgoing::Harness(want.clone())));
    n.picker.resume = "own".into();
    let own = HarnessRequest {
        resume: "own".into(),
        ..want.clone()
    };
    assert_eq!(n.outgoing(&ctx), Ok(Outgoing::Harness(own)));
    n.picker.resume = "far".into();
    let sent = n.outgoing(&ctx);
    assert_eq!(sent, Ok(Outgoing::Harness(want)), "of another directory");
    n.picker.resume = "native".into();
    let adopt = AdoptRequest {
        node_id: "n1".into(),
        key: "key1".into(),
        action: "resume".into(),
        actor: "owner".into(),
        ..Default::default()
    };
    assert_eq!(n.outgoing(&ctx), Ok(Outgoing::Adopt(adopt)));
}

#[test]
fn retry_sends_the_same_again_once() {
    let ctx = HarnessCtx::default();
    let mut n = on("n1");
    let (first, reply) = n.attempt(&ctx).unwrap();
    assert!(n.attempt(&ctx).is_none(), "one is under way");
    *reply.lock().unwrap() = Some(Ok(Reply::Sent("d1".into())));
    let ds = [dispatch("d1", "failed")];
    n.settle(&ds);
    assert!(matches!(n.phase(&ds), Phase::Failed(_)));
    let (again, _) = n.retry(&ctx).unwrap();
    assert_eq!(again, first);
    assert!(n.attempt(&ctx).is_none());
    // A late answer of the first attempt does not reach the second.
    *reply.lock().unwrap() = Some(Ok(Reply::Sent("d1".into())));
    n.settle(&ds);
    assert_eq!(n.phase(&ds), Phase::Going(0));
}

#[test]
fn retry_under_auto_asks_the_router_again() {
    let ctx = HarnessCtx::default();
    let mut n = on(AUTO_NODE);
    let (_, reply) = n.attempt(&ctx).unwrap();
    assert_eq!(n.phase(&[]), Phase::Going(0));
    *reply.lock().unwrap() = Some(Ok(Reply::Routed("item-1".into(), None)));
    let spec = DispatchSpec {
        origin_json: r#"{"actor":"router","routeItem":"item-1"}"#.into(),
        ..Default::default()
    };
    let ds = [Dispatch {
        spec_json: serde_json::to_string(&spec).unwrap(),
        ..dispatch("d1", "failed")
    }];
    n.settle(&ds);
    assert!(matches!(n.phase(&ds), Phase::Failed(_)));
    assert!(n.retry(&ctx).is_some());
    n.settle(&ds);
    assert_eq!(n.phase(&ds), Phase::Going(0), "the old item is let go");
    n.edit();
    assert_eq!(n.phase(&ds), Phase::Form);
    assert_eq!(n.prompt, " go \n", "the form is kept");
    assert!(dispatch_of_route(&ds, "item-9").is_none());
}

#[test]
fn an_attempt_goes_through_its_phases() {
    let ctx = HarnessCtx::default();
    let mut n = on("n1");
    n.attempt(&ctx).unwrap();
    *n.reply.lock().unwrap() = Some(Err("no gateway".into()));
    n.settle(&[]);
    assert_eq!(n.phase(&[]), Phase::Form);
    assert_eq!(n.error.as_deref(), Some("no gateway"));

    n.sent = Some("d1".into());
    let at = |status: &str| n.phase(&[dispatch("d1", status)]);
    assert_eq!(at("queued"), Phase::Going(0));
    assert_eq!(at("delivered"), Phase::Going(2));
    assert_eq!(at("started"), Phase::Started, "no session named");

    let mut n = on(AUTO_NODE);
    n.attempt(&ctx).unwrap();
    *n.reply.lock().unwrap() = Some(Ok(Reply::Routed("i".into(), Some("all busy".into()))));
    n.settle(&[]);
    assert_eq!(n.phase(&[]), Phase::Waiting("all busy".into()));
}

#[test]
fn the_failed_title_says_who_and_what() {
    let mut d = dispatch("d1", "failed");
    d.error = "refused: untrusted directory".into();
    assert_eq!(failed_title("box", &d), "box refused the session");
    (d.kind, d.error) = ("crew".into(), "exit 1".into());
    assert_eq!(failed_title("box", &d), "box could not start the crew");
}

/// P3 acceptance: the dialog's dirs, effort and stay reach the gateway
/// through core (provenance and audit), and the kill switch refuses.
#[tokio::test]
async fn dialog_dispatch_carries_dirs_effort_and_stay() {
    let dir = tempfile::tempdir().unwrap();
    let core = kls_core::Core::open(dir.path(), None).await.unwrap();
    let gw = Arc::new(Gw::default());
    core.set_gateway(gw.clone());
    let bindings = vec![McpBinding {
        server: "github".into(),
        key: "token".into(),
        secret: "GH_MCP_TOKEN".into(),
    }];
    let mut n = NewSession {
        cwd: "/src/app".into(),
        dirs: vec!["/src/lib".into(), "/src/app".into()],
        effort: "high".into(),
        git_sync: Some(false),
        // Worker-only: left out of a session.
        stay: true,
        mcp: vec![("github".into(), "token".into())],
        ..on("n1")
    };
    let f = n.fields(&bindings).unwrap();
    assert_eq!(f.dirs, ["/src/lib"], "the primary directory is not extra");
    assert!(!f.stay);
    let o = new_session_origin();
    start::dispatch(&core, "n1", n.spec(), &f, &o)
        .await
        .unwrap();
    // The same dialog as a staying worker.
    n.agent = "patcher".into();
    n.run = RunAs::Worker;
    n.stay_idle_min = "15".into();
    let f = n.fields(&bindings).unwrap();
    start::dispatch(&core, "n1", n.spec(), &f, &o)
        .await
        .unwrap();
    {
        let sent = gw.sent.lock().unwrap();
        let (node, s) = &sent[0];
        assert_eq!(node, "n1");
        assert_eq!(s.kind, "session");
        assert_eq!(s.dirs, ["/src/lib"]);
        assert_eq!(s.effort, "high");
        assert_eq!(s.git_sync, Some(false));
        assert_eq!(s.mcp, bindings);
        assert_eq!(s.trigger.as_ref().unwrap().source, "console");
        let s = &sent[1].1;
        assert_eq!(s.kind, "worker");
        assert!(s.stay);
        assert_eq!(s.stay_idle_max_s, 900);
        assert_eq!(s.effort, "high");
        assert!(s.dirs.is_empty());
    }
    let audited = core
        .audit_entries(&Default::default())
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "dispatch" && e.payload["origin"]["surface"] == SURFACE)
        .count();
    assert_eq!(audited, 2);
    // A bad idle wait never leaves the dialog.
    n.stay_idle_min = "soon".into();
    assert!(n.fields(&bindings).is_err());
    n.stay_idle_min.clear();

    kls_core::control::stop(&core, "test").await.unwrap();
    let f = n.fields(&bindings).unwrap();
    let r = start::dispatch(&core, "n1", n.spec(), &f, &o).await;
    assert!(r.is_err());
    assert_eq!(gw.sent.lock().unwrap().len(), 2);
}

#[test]
fn a_node_without_belai_gets_a_harness_session() {
    let harness = |id: &str, state: &str| HarnessInfo {
        id: id.into(),
        state: state.into(),
        ..Default::default()
    };
    let node = Node {
        id: "own".into(),
        kind: "node".into(),
        name: "here (without belai)".into(),
        host: kls_store::HostInfo {
            capabilities: kls_store::Capabilities {
                harness_only: true,
                ..Default::default()
            },
            harnesses: vec![harness("codex", "signed out"), harness("pi", "launch")],
            ..Default::default()
        },
        cert_serial: String::new(),
        created_at: 0,
        last_seen_at: None,
        revoked_at: None,
        revoked_reason: None,
        node_seq: 0,
        server_acked: 0,
    };
    let data = ListData {
        nodes: vec![node.clone()].into(),
        online: vec!["own".into()].into(),
        ..Default::default()
    };
    let mut n = on("own");
    n.run = RunAs::Crew;
    n.fit(&data);
    assert_eq!(n.harness(), Some("pi"), "the first it can start");
    assert_eq!(n.becomes(), "session");
    let mut other = on("n1");
    other.fit(&data);
    assert_eq!(other.harness(), None, "belai's nodes are left alone");
    let rows =
        |online: &[String]| harness_picker::node_rows(std::slice::from_ref(&node), online, 0);
    assert!(rows(&["own".into()])[0].usable);
    assert_eq!(rows(&[]), [], "it shows only while it serves");
}

#[test]
fn local_models_are_offered_and_pick_their_own_provider() {
    let node = Node {
        id: "n1".into(),
        kind: "node".into(),
        name: "dakwara".into(),
        host: kls_store::HostInfo {
            capabilities: kls_store::Capabilities {
                remote_control: true,
                providers: vec!["llama-server".into()],
                models: vec![kls_store::ProviderModels {
                    provider: "llama-server".into(),
                    models: vec!["default".into()],
                }],
                ..Default::default()
            },
            ..Default::default()
        },
        cert_serial: String::new(),
        created_at: 0,
        last_seen_at: None,
        revoked_at: None,
        revoked_reason: None,
        node_seq: 0,
        server_acked: 0,
    };
    let data = ListData {
        nodes: vec![node].into(),
        online: vec!["n1".into()].into(),
        ..Default::default()
    };
    let local = |provider: &str, model: &str, ready: bool| kls_core::llm::providers::SessionModel {
        provider: provider.into(),
        model: model.into(),
        name: model.into(),
        node_id: "b1".into(),
        ready,
    };
    let ctx = HarnessCtx {
        local_models: vec![
            local("local-nanbeige", "nanbeige4.1-3b", true),
            local("local-minicpm", "minicpm4.1-8b", false),
        ],
        ..Default::default()
    };
    let n = on("n1");
    let f = Facts::new(&n, &data, &ctx);
    let all = vec!["default", "nanbeige4.1-3b", "minicpm4.1-8b"];
    assert_eq!(f.models("llama-server"), all, "the host's, then local ones");
    assert_eq!(f.models(""), all, "host default lists every provider's");
    assert!(
        f.local("llama-server", "default").is_none(),
        "the host's own"
    );
    let m = f.local("llama-server", "minicpm4.1-8b").unwrap();
    assert_eq!((m.provider.as_str(), m.ready), ("local-minicpm", false));
}

fn claude_node() -> (Node, HarnessInfo) {
    let h = HarnessInfo {
        id: "claude-code".into(),
        name: "Claude Code".into(),
        state: "launch".into(),
        path: "/usr/bin/claude".into(),
        runs: vec!["json".into(), "terminal".into()],
        ..Default::default()
    };
    let node = Node {
        id: "n1".into(),
        kind: "node".into(),
        name: "dakwara".into(),
        host: kls_store::HostInfo {
            harnesses: vec![h.clone()],
            capabilities: kls_store::Capabilities {
                remote_control: true,
                ..Default::default()
            },
            ..Default::default()
        },
        cert_serial: String::new(),
        created_at: 0,
        last_seen_at: None,
        revoked_at: None,
        revoked_reason: None,
        node_seq: 0,
        server_acked: 0,
    };
    (node, h)
}

#[test]
fn harness_options_go_on_the_request_and_the_plan_shows_what_runs() {
    let (node, h) = claude_node();
    let data = ListData {
        nodes: vec![node].into(),
        online: vec!["n1".into()].into(),
        ..Default::default()
    };
    let ctx = HarnessCtx::default();
    let mut n = on("n1");
    n.picker.harness = Some("claude-code".into());
    n.picker.run = "terminal".into();
    n.sync_options();
    n.opt_text.insert("effort".into(), "high".into());
    n.opt_text
        .insert("append_system_prompt".into(), "~/rules.md".into());
    n.opt_file.insert("append_system_prompt".into());
    n.opt_text.insert("allowed_tools".into(), " ".into());
    n.after_start = "/fast\nRead AGENTS.md first.".into();
    let Outgoing::Harness(req) = n.outgoing(&ctx).unwrap() else {
        panic!("not a harness start");
    };
    assert_eq!(
        serde_json::to_value(&req.options).unwrap(),
        serde_json::json!({"effort": "high", "append_system_prompt": {"file": "~/rules.md"}})
    );
    assert_eq!(req.after_start, "/fast\nRead AGENTS.md first.");
    let f = Facts::new(&n, &data, &ctx);
    let plan = n.launch(&f);
    assert_eq!(plan.error, None);
    assert!(plan.cmd.starts_with("claude"), "{}", plan.cmd);
    assert!(plan.cmd.contains("--effort high"), "{}", plan.cmd);
    assert!(
        plan.cmd.contains("--append-system-prompt-file ~/rules.md"),
        "{}",
        plan.cmd
    );
    assert_eq!(plan.set, 2);
    assert_eq!(plan.after, ["/fast", "Send “Read AGENTS.md first.”"]);
    // The preview is what the dispatch carries.
    let sent = kls_core::harness::plan(&req, &[h], &Default::default(), &[]).unwrap();
    let args = kls_core::harness::launch_plan(&req, &f.harnesses[0])
        .unwrap()
        .args;
    assert_eq!(
        sent.spec.options.get("harness_args").unwrap(),
        &serde_json::to_string(&args).unwrap()
    );
    // Another harness starts its options afresh.
    n.picker.harness = Some("codex".into());
    n.sync_options();
    assert!(n.opt_text.is_empty() && n.opt_file.is_empty());
}

#[test]
fn what_cannot_be_passed_stops_the_start_and_says_why() {
    let (node, _) = claude_node();
    let data = ListData {
        nodes: vec![node].into(),
        online: vec!["n1".into()].into(),
        ..Default::default()
    };
    let ctx = HarnessCtx::default();
    let mut n = on("n1");
    n.picker.harness = Some("claude-code".into());
    n.sync_options();
    n.opt_on.insert("skip_permissions".into());
    let f = Facts::new(&n, &data, &ctx);
    assert!(n.launch(&f).error.unwrap().contains("never passes"));
    assert!(n.need(&f).unwrap().contains("never passes"));
    n.opt_on.clear();
    n.picker.run = "json".into();
    n.after_start = "/a;b".into();
    let f = Facts::new(&n, &data, &ctx);
    assert!(n.need(&f).unwrap().contains("not a command"));
}

#[test]
fn belai_guardrails_go_off_after_start_only() {
    let mut n = on("n1");
    n.guardrails_off = true;
    n.after_start = "Read the plan.".into();
    let (_, f, _) = started(&n);
    assert_eq!(f.after_start, "/guardrails off\nRead the plan.");
    let none = ListData::default();
    let hc = HarnessCtx::default();
    let facts = Facts::new(&n, &none, &hc);
    assert_eq!(
        n.launch(&facts).after,
        ["/guardrails off", "Send “Read the plan.”"]
    );
    n.reset_options();
    assert!(!n.guardrails_off && n.after_start.is_empty());
    assert_eq!(n.prompt, " go \n", "the task stays");
}

/// The texts inside the window one frame paints.
fn shown(shape: &egui::Shape, clip: egui::Rect, out: &mut String) {
    match shape {
        egui::Shape::Text(t) if clip.intersects(t.visual_bounding_rect()) => {
            out.push_str(t.galley.text());
            out.push('\n');
        }
        egui::Shape::Vec(v) => v.iter().for_each(|s| shown(s, clip, out)),
        _ => {}
    }
}

/// What the dialog's form shows at `width`.
fn painted(model: &Model, n: &mut NewSession, data: &ListData, width: f32) -> String {
    let ctx = model.egui_ctx();
    let hctx = HarnessCtx::default();
    let mut text = String::new();
    for _ in 0..6 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 3200.0),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            let f = Facts::new(n, data, &hctx);
            Dialog::new("t", icons::TERMINAL_WINDOW, "New session")
                .width(1280.0)
                .show(ui.ctx(), |d| n.form(d, model, &f));
        });
        out.textures_delta.clear();
        text.clear();
        for s in &out.shapes {
            shown(&s.shape, s.clip_rect, &mut text);
        }
    }
    text
}

#[tokio::test(flavor = "multi_thread")]
async fn the_dialog_shows_ready_agents_their_options_and_the_plan() {
    let dir = tempfile::tempdir().unwrap();
    let core = kls_core::Core::open(dir.path(), None).await.unwrap();
    let hub = kls_node::hub(core).await.unwrap();
    let model = Model::new(
        hub,
        tokio::runtime::Handle::current(),
        egui::Context::default(),
    );
    let (mut node, _) = claude_node();
    node.host.belai_version = "0.8.0".into();
    node.host.harnesses.push(HarnessInfo {
        id: "aider".into(),
        name: "Aider".into(),
        state: "configured".into(),
        ..Default::default()
    });
    let data = ListData {
        nodes: vec![node].into(),
        online: vec!["n1".into()].into(),
        ..Default::default()
    };
    let mut n = on("n1");
    n.picker.harness = Some("claude-code".into());
    n.picker.run = "terminal".into();
    let wide = painted(&model, &mut n, &data, 1440.0);
    for want in [
        "belai",
        "Claude Code",
        "Show 1 unavailable",
        "Effort",
        "Append system prompt",
        "Skip all permission checks",
        "never passes --dangerously-skip-permissions",
        "Send before hand-off",
        "LAUNCH PLAN",
        "Hand-off to you",
        "Claude Code on dakwara · 0 at launch · 0 after start",
        "Save as preset",
    ] {
        assert!(wide.contains(want), "{want} not in:\n{wide}");
    }
    assert!(!wide.contains("Aider"), "unavailable ones wait behind Show");
    n.show_unavailable = true;
    n.opt_text.insert("effort".into(), "max".into());
    let shown = painted(&model, &mut n, &data, 1440.0);
    assert!(
        shown.contains("Aider") && shown.contains("config only"),
        "{shown}"
    );
    assert!(shown.contains("--effort max"), "{shown}");
    // Narrow, the plan goes under the form and nothing is lost.
    let narrow = painted(&model, &mut n, &data, 900.0);
    assert!(
        narrow.contains("LAUNCH PLAN") && narrow.contains("Effort"),
        "{narrow}"
    );
    // belai's own sections.
    n.picker = AgentPicker::default();
    let belai = painted(&model, &mut n, &data, 1440.0);
    for want in [
        "Guardrails and gates",
        "Git and workspace",
        "Behaviour",
        "POST /sessions",
    ] {
        assert!(belai.contains(want), "{want} not in:\n{belai}");
    }
    assert!(belai.contains("This host takes no controls"), "{belai}");
}

#[test]
fn a_preset_keeps_the_agent_and_options_but_not_the_task() {
    let mut n = on("n1");
    n.picker.harness = Some("claude-code".into());
    n.picker.run = "terminal".into();
    n.sync_options();
    n.opt_text.insert("effort".into(), "high".into());
    n.opt_text.insert("fallback_model".into(), " ".into());
    n.opt_file.insert("append_system_prompt".into());
    n.after_start = "/fast".into();
    let saved = serde_json::to_string(&n.preset_fields()).unwrap();
    let mut m = on("n2");
    m.prompt = "other task".into();
    m.apply_preset(serde_json::from_str(&saved).unwrap());
    assert_eq!(m.picker.harness.as_deref(), Some("claude-code"));
    assert_eq!(m.picker.run, "terminal");
    assert_eq!(m.opt_text.len(), 1, "blank values are not kept");
    assert!(m.opt_file.contains("append_system_prompt"));
    assert_eq!(m.after_start, "/fast");
    assert_eq!(
        (m.node_id.as_str(), m.prompt.as_str()),
        ("n2", "other task")
    );
    // The options stay with the harness they were loaded for.
    m.sync_options();
    assert_eq!(m.opt_text.get("effort").map(String::as_str), Some("high"));
    // An old preset with fewer fields still loads.
    let mut o = on("n1");
    o.apply_preset(serde_json::from_str(r#"{"effort":"low"}"#).unwrap());
    assert_eq!(o.effort, "low");
}
