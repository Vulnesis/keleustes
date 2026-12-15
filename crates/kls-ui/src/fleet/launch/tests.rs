use super::*;
use egui::{Context, Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, vec2};

const MIN: i64 = 60_000;

fn facts(rc_running: bool, phase: BrokerPhase) -> Facts {
    Facts {
        rc: BootstrapStatus {
            rc_running,
            ..Default::default()
        },
        broker: BrokerStatus {
            phase,
            ..Default::default()
        },
        listen_addr: "0.0.0.0:7443".into(),
        now: 1000,
    }
}

/// Every text one frame paints, with where it is.
fn texts(shape: &Shape, out: &mut Vec<(String, Pos2)>) {
    match shape {
        Shape::Text(t) => out.push((t.galley.text().to_string(), t.pos + t.galley.size() / 2.0)),
        Shape::Vec(v) => v.iter().for_each(|s| texts(s, out)),
        _ => {}
    }
}

struct Win {
    ctx: Context,
    l: Launch,
    f: Facts,
    copied: String,
}

impl Win {
    fn new(side: Side, f: Facts) -> Self {
        let l = Launch::new(side);
        *l.here.lock().unwrap() = Some(Here::new(Saved::default()));
        Self {
            ctx: Context::default(),
            l,
            f,
            copied: String::new(),
        }
    }

    fn frame(&mut self, events: Vec<Event>) -> (Do, Vec<(String, Pos2)>) {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 1600.0))),
            events,
            ..Default::default()
        };
        let mut act = Do::Nothing;
        let mut out = self.ctx.run_ui(input, |ui| {
            let a = self.l.show(ui.ctx(), &self.f);
            if a != Do::Nothing {
                act = a;
            }
        });
        out.textures_delta.clear();
        for c in &out.platform_output.commands {
            if let egui::OutputCommand::CopyText(t) = c {
                self.copied = t.clone();
            }
        }
        let mut seen = Vec::new();
        out.shapes.iter().for_each(|s| texts(&s.shape, &mut seen));
        (act, seen)
    }

    /// A dialog finds its size and place over a few frames.
    fn settle(&mut self) {
        for _ in 0..6 {
            self.frame(vec![]);
        }
    }

    fn all(&mut self) -> String {
        self.settle();
        let t = self.frame(vec![]).1;
        t.into_iter().map(|t| t.0 + "\n").collect()
    }

    /// Clicks the last text that ends in `label`.
    fn click(&mut self, label: &str) -> Do {
        self.settle();
        let seen = self.frame(vec![]).1;
        let pos = seen
            .iter()
            .rev()
            .find(|(t, _)| t.trim().ends_with(label))
            .unwrap_or_else(|| panic!("no {label:?} in {seen:?}"))
            .1;
        let b = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        self.frame(vec![Event::PointerMoved(pos)]);
        self.frame(vec![b(true)]);
        self.frame(vec![b(false)]).0
    }
}

#[test]
fn the_command_shows_for_a_remote_host_only() {
    let mut w = Win::new(Side::Here, facts(false, BrokerPhase::Stopped));
    let t = w.all();
    assert!(
        !t.contains("belai connect") && !t.contains("Create token"),
        "{t}"
    );
    w.click("Remote host");
    let t = w.all();
    assert!(t.contains("belai connect '<token>'"), "{t}");
    assert!(t.contains("Create token"));
    w.click("This host");
    assert!(!w.all().contains("belai connect"));
}

#[test]
fn launching_here_hands_over_both_with_the_defaults() {
    let mut w = Win::new(Side::Here, facts(false, BrokerPhase::Stopped));
    assert_eq!(
        w.click("Launch"),
        Do::Launch {
            rc: Some(RcOptions::this_host()),
            broker: Some(BrokerOptions::default()),
        }
    );
}

#[test]
fn restarting_belai_is_asked_first() {
    let mut w = Win::new(Side::Here, facts(true, BrokerPhase::Running));
    assert!(w.all().contains("Restarts belai on this host"));
    assert_eq!(w.click("Restart"), Do::Nothing);
    assert!(w.all().contains("Every session belai is running"));
    assert_eq!(
        w.click("Restart belai"),
        Do::Launch {
            rc: Some(RcOptions::this_host()),
            broker: None,
        }
    );
}

#[test]
fn only_what_changes_is_launched() {
    let saved = Saved {
        rc: Some(RcOptions::this_host()),
        ..Default::default()
    };
    let mut h = Here::new(saved);
    let up = facts(true, BrokerPhase::Running);
    assert_eq!(
        h.say(&up.rc, &up.broker),
        ("Running with these options".into(), false)
    );
    h.broker_opts.listen = "127.0.0.1:9000".into();
    assert_eq!(
        h.say(&up.rc, &up.broker),
        ("Restarts the model broker on this host".into(), true)
    );
    assert!(!h.belai_turn(&up.rc));
    h.broker_opts.listen = "nowhere".into();
    assert!(!h.say(&up.rc, &up.broker).1);

    let mut other = facts(true, BrokerPhase::Stopped);
    other.broker.elsewhere = true;
    let mut h = Here::new(Saved::default());
    assert!(!h.say(&other.rc, &other.broker).1);
    h.broker_opts.replace = true;
    assert!(h.say(&other.rc, &other.broker).1);

    let win = facts(false, BrokerPhase::Unsupported);
    assert_eq!(
        h.say(&win.rc, &win.broker),
        ("Starts belai on this host".into(), true)
    );
}

#[test]
fn options_change_the_command_around_the_same_tokens() {
    let mut w = Win::new(Side::Remote, facts(false, BrokerPhase::Stopped));
    assert_eq!(
        w.click("Create token"),
        Do::Mint {
            belai: true,
            broker: true,
            label: String::new(),
            ttl: 15 * MIN,
        }
    );
    *w.l.minted.lock().unwrap() = Minted {
        belai: Some(("kls1.belai-token-in-full".into(), 5000)),
        broker: Some(("kls1.broker-token-in-full".into(), 5000)),
        label: String::new(),
        ttl: 15 * MIN,
    };
    let t = w.all();
    assert!(!t.contains("token-in-full"), "cut short on screen: {t}");
    w.click("Copy command");
    assert!(w.copied.contains("belai connect kls1.belai-token-in-full"));
    assert!(w.copied.contains("printf %s kls1.broker-token-in-full |"));
    assert!(w.all().contains("Copied."));

    w.click("Provision");
    let t = w.all();
    assert!(t.contains("--keleustes-manage provision"), "{t}");
    assert!(!t.contains("Copied."), "the copy is out of date");
    w.click("Copy command");
    assert!(w.copied.contains("kls1.belai-token-in-full"));
    assert!(w.copied.contains("--keleustes-manage provision"));
    w.click("Copy /connect");
    assert_eq!(w.copied, "/connect kls1.belai-token-in-full");
}

#[test]
fn a_token_is_made_again_when_it_no_longer_fits() {
    let mut r = Remote::new();
    let m = Minted {
        belai: Some(("kls1.a".into(), 5000)),
        broker: None,
        label: String::new(),
        ttl: 15 * MIN,
    };
    assert_eq!(r.needs(r.live(&m, 1000)), (false, true), "one was added");
    r.opts.broker = false;
    assert_eq!(r.needs(r.live(&m, 1000)), (false, false));
    assert_eq!(r.needs(r.live(&m, 5000)), (true, false), "expired");
    r.label = "build-box".into();
    assert_eq!(r.needs(r.live(&m, 1000)), (true, false), "renamed");
    r.label.clear();
    r.ttl_minutes = "30".into();
    assert_eq!(r.needs(r.live(&m, 1000)), (true, false), "another lifetime");
}

#[test]
fn the_trays_token_is_ready_to_copy() {
    let mut w = Win::new(Side::Here, facts(false, BrokerPhase::Stopped));
    w.l.show_token("kls1.from-the-tray".into(), 5000);
    w.click("Copy command");
    assert!(w.copied.contains("belai connect kls1.from-the-tray"));
    assert!(!w.copied.contains("kls-broker"));
}

#[test]
fn a_revoked_belai_can_be_launched_while_its_rc_runs() {
    let saved = Saved {
        rc: Some(RcOptions::this_host()),
        ..Default::default()
    };
    let mut h = Here::new(saved);
    let mut f = facts(true, BrokerPhase::Running);
    f.rc.revoked = true;
    assert_eq!(
        h.say(&f.rc, &f.broker),
        ("Rejoins belai on this host".into(), true)
    );
    assert!(h.belai_turn(&f.rc));
    h.belai = false;
    assert!(!h.say(&f.rc, &f.broker).1);
}

#[test]
fn a_remote_rejoin_has_the_nodes_name_and_program() {
    let r = Remote::rejoin("build-box", false, "n-1");
    assert_eq!(r.label, "build-box");
    assert_eq!(
        r.rejoin_node.as_deref(),
        Some("n-1"),
        "the token keeps its id"
    );
    assert_eq!((r.opts.belai, r.opts.with_broker()), (true, false));
    assert_eq!(r.opts.validate(), Ok(()));
    let r = Remote::rejoin("gpu", true, "n-2");
    assert_eq!((r.opts.belai, r.opts.with_broker()), (false, true));
    assert_eq!(r.opts.validate(), Ok(()));
}
