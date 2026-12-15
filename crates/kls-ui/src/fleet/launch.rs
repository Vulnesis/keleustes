//! Fleet's Add node window. "This host" launches belai and the model broker
//! on this machine, with nothing to copy: Keleustes mints and passes the join
//! tokens itself. "Remote host" turns the same options into one command to
//! paste there.

use crate::icons;
use crate::kit;
use crate::kit::dialog::{self, Act, Dialog, Foot};
use crate::kit::field::{self, Field, Num, Sep, help_line};
use crate::model::Model;
use crate::theme::palette;
use egui::RichText;
use kls_core::belai::bootstrap::{self as belai_boot, BootstrapStatus};
use kls_core::belai::launch::{
    BelaiRun, BrokerOptions, BrokerRun, DEFAULT_IDLE_MINUTES, DEFAULT_MAX, Install, Manage,
    RcOptions, RemoteOptions, Tokens, VARIANTS, WORKSPACE, check_cidr, check_listen, check_path,
    remote_command,
};
use kls_core::llm::bootstrap::{self as broker_boot, Phase as BrokerPhase, Status as BrokerStatus};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Side {
    #[default]
    Here,
    Remote,
}

/// What belai and the broker on this machine were last launched with.
#[derive(Clone, Debug, Default, PartialEq)]
struct Saved {
    rc: Option<RcOptions>,
    broker: BrokerOptions,
}

/// The launch on this machine.
#[derive(Clone, Debug, PartialEq)]
struct Here {
    belai: bool,
    broker: bool,
    rc: RcOptions,
    broker_opts: BrokerOptions,
    saved: Saved,
}

impl Here {
    fn new(saved: Saved) -> Self {
        Self {
            belai: true,
            broker: true,
            rc: saved.rc.clone().unwrap_or_else(RcOptions::this_host),
            broker_opts: saved.broker.clone(),
            saved,
        }
    }

    /// belai has something to do: start, rejoin, or restart with other options.
    fn belai_turn(&self, st: &BootstrapStatus) -> bool {
        self.belai && (!st.rc_running || st.revoked || self.saved.rc.as_ref() != Some(&self.rc))
    }

    fn broker_turn(&self, st: &BrokerStatus) -> bool {
        self.broker
            && st.phase != BrokerPhase::Unsupported
            && (st.phase != BrokerPhase::Running
                || self.saved.broker.listen != self.broker_opts.listen)
    }

    /// What the footer says, and whether Launch can be used.
    fn say(&self, rc: &BootstrapStatus, broker: &BrokerStatus) -> (String, bool) {
        let no = |s: &str| (s.to_string(), false);
        let unsupported = broker.phase == BrokerPhase::Unsupported;
        if rc.busy() || broker.phase == BrokerPhase::Working {
            return no("Setting up this host");
        }
        if !self.belai && (!self.broker || unsupported) {
            return no("Choose belai, the model broker or both");
        }
        if self.belai
            && let Err(e) = self.rc.validate(cfg!(windows))
        {
            return (e, false);
        }
        if self.broker && !unsupported {
            if let Err(e) = check_listen(&self.broker_opts.listen) {
                return (e, false);
            }
            if broker.elsewhere && !self.broker_opts.replace {
                return no("Let this Keleustes take the model broker over, or turn it off");
            }
        }
        let verb = |again: bool| if again { "Restarts" } else { "Starts" };
        let belai = self.belai_turn(rc).then(|| {
            if rc.revoked {
                "Rejoins"
            } else {
                verb(rc.rc_running)
            }
        });
        let kls = self
            .broker_turn(broker)
            .then(|| verb(broker.phase == BrokerPhase::Running));
        let what = match (belai, kls) {
            (None, None) => return no("Running with these options"),
            (Some(a), None) => format!("{a} belai"),
            (None, Some(b)) => format!("{b} the model broker"),
            (Some(a), Some(b)) if a == b => format!("{a} belai and the model broker"),
            (Some(a), Some(b)) => {
                format!("{a} belai and {} the model broker", b.to_lowercase())
            }
        };
        (format!("{what} on this host"), true)
    }
}

/// Tokens shown for one open window, with what they were minted for.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Minted {
    /// (token, expiry)
    belai: Option<(String, i64)>,
    broker: Option<(String, i64)>,
    label: String,
    ttl: i64,
}

/// A command for another host.
struct Remote {
    opts: RemoteOptions,
    label: String,
    ttl_minutes: String,
    /// The command last copied.
    copied: String,
    /// The revoked node the token takes back under its own id.
    rejoin_node: Option<String>,
}

impl Remote {
    fn new() -> Self {
        Self {
            opts: RemoteOptions::default(),
            label: String::new(),
            ttl_minutes: (kls_node::token::DEFAULT_TTL_MS / 60_000).to_string(),
            copied: String::new(),
            rejoin_node: None,
        }
    }

    /// For a host that has the programs and its projects already.
    fn rejoin(name: &str, broker: bool, node_id: &str) -> Self {
        let mut r = Self::new();
        r.label = name.into();
        r.rejoin_node = Some(node_id.into());
        r.opts.rejoin = true;
        (r.opts.belai, r.opts.broker) = (!broker, broker);
        r.opts.install = Install::Present;
        r.opts.rc.dirs.clear();
        r
    }

    /// The tokens that still fit the form, as (belai, broker).
    fn live<'a>(&self, m: &'a Minted, now: i64) -> Tokens<'a> {
        let same = m.label == self.label.trim() && super::ttl_ms(&self.ttl_minutes) == Some(m.ttl);
        let ok = |t: &'a Option<(String, i64)>| {
            t.as_ref()
                .filter(|(_, exp)| same && *exp > now)
                .map(|(t, _)| t.as_str())
        };
        Tokens {
            belai: ok(&m.belai),
            broker: ok(&m.broker),
        }
    }

    /// Which tokens the command still needs, as (belai, broker).
    fn needs(&self, t: Tokens<'_>) -> (bool, bool) {
        (
            self.opts.belai && t.belai.is_none(),
            self.opts.with_broker() && t.broker.is_none(),
        )
    }
}

/// What the window asks its owner to do.
#[derive(Debug, PartialEq)]
enum Do {
    Nothing,
    Close,
    Mint {
        belai: bool,
        broker: bool,
        label: String,
        ttl: i64,
    },
    Launch {
        rc: Option<RcOptions>,
        broker: Option<BrokerOptions>,
    },
}

/// The state of this machine one frame draws.
struct Facts {
    rc: BootstrapStatus,
    broker: BrokerStatus,
    listen_addr: String,
    now: i64,
}

pub(super) struct Launch {
    side: Side,
    /// None until the saved options are read.
    here: Arc<Mutex<Option<Here>>>,
    remote: Remote,
    minted: Arc<Mutex<Minted>>,
    /// Restarting belai ends its sessions: asked first.
    confirm: bool,
}

/// Looks at this machine again, in the background.
fn look(model: &Model) {
    model.act(|m| async move {
        tokio::join!(belai_boot::check(m.core()), broker_boot::check(m.core()));
        Ok(None)
    });
}

async fn saved(core: &kls_core::Core) -> Saved {
    Saved {
        rc: belai_boot::saved_options(core).await,
        broker: broker_boot::saved_options(core).await,
    }
}

impl Launch {
    pub(super) fn open(model: &Model) -> Self {
        let up = belai_boot::status().rc_running
            && matches!(
                broker_boot::status().phase,
                BrokerPhase::Running | BrokerPhase::Unsupported
            );
        Self::new(if up { Side::Remote } else { Side::Here }).load(model, None)
    }

    /// The window for a node that was revoked, with only its own program on.
    pub(super) fn rejoin(model: &Model, node: &kls_store::Node, here: bool) -> Self {
        let broker = node.kind == "broker";
        let mut l = Self::new(if here { Side::Here } else { Side::Remote });
        l.remote = Remote::rejoin(&node.name, broker, &node.id);
        l.load(model, Some(broker))
    }

    /// Reads this machine and its saved options. `only` leaves one program on:
    /// the broker (true) or belai.
    fn load(self, model: &Model, only: Option<bool>) -> Self {
        look(model);
        let here = self.here.clone();
        model.act(move |m| async move {
            let mut h = Here::new(saved(m.core()).await);
            if let Some(broker) = only {
                (h.belai, h.broker) = (!broker, broker);
            }
            *here.lock().unwrap() = Some(h);
            Ok(None)
        });
        self
    }

    fn new(side: Side) -> Self {
        Self {
            side,
            here: Arc::default(),
            remote: Remote::new(),
            minted: Arc::default(),
            confirm: false,
        }
    }

    /// A belai token minted elsewhere (the tray): its command is ready.
    pub(super) fn show_token(&mut self, token: String, expires_at: i64) {
        self.side = Side::Remote;
        self.remote = Remote::new();
        self.remote.opts.broker = false;
        *self.minted.lock().unwrap() = Minted {
            belai: Some((token, expires_at)),
            broker: None,
            label: String::new(),
            ttl: kls_node::token::DEFAULT_TTL_MS,
        };
    }

    /// Draws the window. False once it is closed.
    pub(super) fn ui(&mut self, ctx: &egui::Context, model: &Model, listen_addr: &str) -> bool {
        let facts = Facts {
            rc: belai_boot::status(),
            broker: broker_boot::status(),
            listen_addr: listen_addr.into(),
            now: kls_store::now_ms(),
        };
        match self.show(ctx, &facts) {
            Do::Nothing => {}
            Do::Close => return false,
            Do::Mint {
                belai,
                broker,
                label,
                ttl,
            } => {
                let slot = self.minted.clone();
                let rejoin = self.remote.rejoin_node.clone();
                model.act(move |m| async move {
                    let mint = async |on: bool, kind: &str| -> anyhow::Result<_> {
                        if !on {
                            return Ok(None);
                        }
                        let t = m
                            .hub
                            .mint_token_full(&label, ttl, "owner", kind, rejoin.as_deref())
                            .await?;
                        Ok(Some((t.token, t.expires_at)))
                    };
                    let b = mint(belai, "node").await?;
                    let k = mint(broker, "broker").await?;
                    let mut s = slot.lock().unwrap();
                    if s.label != label || s.ttl != ttl {
                        *s = Minted::default();
                    }
                    s.belai = b.or(s.belai.take());
                    s.broker = k.or(s.broker.take());
                    (s.label, s.ttl) = (label.clone(), ttl);
                    Ok(None)
                });
            }
            Do::Launch { rc, broker } => {
                let slot = self.here.clone();
                model.act(move |m| async move {
                    let belai = async {
                        match &rc {
                            Some(o) => belai_boot::launch(m.core(), &m.hub, o).await,
                            None => Ok(()),
                        }
                    };
                    let kls = async {
                        match &broker {
                            Some(o) => broker_boot::launch(m.core(), &m.hub, o).await,
                            None => Ok(()),
                        }
                    };
                    let (a, b) = tokio::join!(belai, kls);
                    let now = saved(m.core()).await;
                    if let Some(h) = slot.lock().unwrap().as_mut() {
                        // What belai took, with ~ written out.
                        if now.rc != h.saved.rc
                            && let Some(rc) = &now.rc
                        {
                            h.rc = rc.clone();
                        }
                        h.broker_opts.replace = false;
                        h.saved = now;
                    }
                    a.and(b)?;
                    Ok(None)
                });
            }
        }
        true
    }

    fn show(&mut self, ctx: &egui::Context, f: &Facts) -> Do {
        if self.confirm {
            return self.confirm_restart(ctx, f);
        }
        let mut side = self.side;
        let mut out = Do::Nothing;
        let act = Dialog::new("launch", icons::PLUS, "Add node")
            .width(760.0)
            .show(ctx, |d| {
                let mut pick = |ui: &mut egui::Ui| {
                    Field::new("Where").segments(
                        ui,
                        &mut side,
                        &[(Side::Here, "This host"), (Side::Remote, "Remote host")],
                    );
                };
                match self.side {
                    Side::Here => {
                        d.pinned(&mut pick);
                        let mut here = self.here.lock().unwrap();
                        let Some(h) = here.as_mut() else {
                            d.body(|ui| ui.spinner());
                            return d.foot(Foot::new("Launch").ready(false).cancel("Close"));
                        };
                        d.body(|ui| ui.push_id("here", |ui| here_ui(ui, h, f)));
                        let (say, ready) = h.say(&f.rc, &f.broker);
                        let restart = h.belai_turn(&f.rc) && f.rc.rc_running;
                        let act = d.foot(
                            Foot::new(if restart { "Restart" } else { "Launch" })
                                .icon(icons::PLAY)
                                .say(say)
                                .ready(ready)
                                .cancel("Close"),
                        );
                        if act == Act::Go {
                            if restart {
                                self.confirm = true;
                            } else {
                                out = launch(h, f);
                            }
                        }
                        act
                    }
                    Side::Remote => {
                        let minted = self.minted.lock().unwrap().clone();
                        remote_window(d, &mut self.remote, &minted, f, &mut pick, &mut out)
                    }
                }
            });
        self.side = side;
        if act == Act::Close { Do::Close } else { out }
    }

    fn confirm_restart(&mut self, ctx: &egui::Context, f: &Facts) -> Do {
        let act = dialog::confirm(
            ctx,
            "restart_belai",
            icons::ARROW_CLOCKWISE,
            "Restart belai on this host?",
            "Restart belai",
            |ui| {
                ui.label("Every session belai is running on this host ends.");
            },
        );
        if act == Act::None {
            return Do::Nothing;
        }
        self.confirm = false;
        match (act, self.here.lock().unwrap().as_ref()) {
            (Act::Go, Some(h)) => launch(h, f),
            _ => Do::Nothing,
        }
    }
}

fn launch(h: &Here, f: &Facts) -> Do {
    Do::Launch {
        rc: h.belai_turn(&f.rc).then(|| h.rc.clone()),
        broker: h.broker_turn(&f.broker).then(|| h.broker_opts.clone()),
    }
}

// ---- this host ---------------------------------------------------------------

fn here_ui(ui: &mut egui::Ui, h: &mut Here, f: &Facts) {
    Field::new("belai")
        .help("Runs agents and sessions on this host.")
        .switch(ui, &mut h.belai);
    belai_state(ui, &f.rc);
    if h.belai {
        rc_fields(ui, &mut h.rc, true);
    }
    kit::hline_full(ui, palette(ui.ctx()).line);
    Field::new("Model broker")
        .help("Serves local models from this host. It loads none until you choose one.")
        .disabled_if(
            f.broker.phase == BrokerPhase::Unsupported,
            f.broker.message.as_str(),
        )
        .switch(ui, &mut h.broker);
    if f.broker.phase == BrokerPhase::Unsupported {
        return;
    }
    broker_state(ui, &f.broker);
    if h.broker {
        if f.broker.elsewhere {
            replace_field(ui, &mut h.broker_opts.replace);
        }
        listen_field(ui, &mut h.broker_opts.listen);
    }
    help_line(
        ui,
        "Keleustes installs what is missing and joins both with keys it makes and keeps itself. They start with these options each time Keleustes opens.",
        palette(ui.ctx()).muted,
    );
}

fn state(ui: &mut egui::Ui, busy: bool, failed: bool, up: bool, message: &str, manual: &[String]) {
    let p = palette(ui.ctx());
    if busy {
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new().size(14.0));
            ui.label(RichText::new(message).size(13.0));
        });
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(500));
    } else if failed {
        let text = icons::label(icons::WARNING, message);
        ui.add(egui::Label::new(RichText::new(text).size(13.0).color(p.red)).wrap());
    } else if !message.is_empty() {
        ui.horizontal(|ui| {
            kit::dot(ui, if up { p.green } else { p.muted });
            ui.label(RichText::new(message).size(13.0).color(p.muted));
        });
    }
    if failed && !manual.is_empty() {
        kit::inset(ui, |ui| {
            ui.label(kit::caps("Or run it yourself", p.muted));
            for c in manual {
                let text = kit::mono(c, 12.5, p.text);
                ui.add(egui::Label::new(text).wrap().selectable(true));
            }
        });
    }
}

pub(super) fn belai_state(ui: &mut egui::Ui, st: &BootstrapStatus) {
    let failed = st.phase == belai_boot::Phase::Failed;
    state(
        ui,
        st.busy(),
        failed,
        st.rc_running,
        &st.message,
        &st.manual,
    );
    for n in &st.notes {
        help_line(ui, &icons::label(icons::INFO, n), palette(ui.ctx()).amber);
    }
}

pub(crate) fn broker_state(ui: &mut egui::Ui, st: &BrokerStatus) {
    state(
        ui,
        st.phase == BrokerPhase::Working,
        st.phase == BrokerPhase::Failed,
        st.phase == BrokerPhase::Running,
        &st.message,
        &st.manual,
    );
}

// ---- shared options ------------------------------------------------------------

/// The first complaint about a list's entries.
fn bad(items: &[String], check: impl Fn(&str) -> Result<(), String>) -> String {
    items
        .iter()
        .find_map(|i| check(i).err())
        .unwrap_or_default()
}

fn listen_field(ui: &mut egui::Ui, listen: &mut String) {
    let error = check_listen(listen).err().unwrap_or_default();
    Field::new("Broker address")
        .mono()
        .help("127.0.0.1 keeps it on its own host. 0.0.0.0 serves other machines too; every call needs a client key.")
        .error(error)
        .text(ui, listen);
}

fn replace_field(ui: &mut egui::Ui, on: &mut bool) {
    Field::new("Take over from another Keleustes")
        .help("A broker belongs to one Keleustes. The other one loses it.")
        .switch(ui, on);
}

/// Every option of `belai rc`.
fn rc_fields(ui: &mut egui::Ui, o: &mut RcOptions, here: bool) {
    let mut help =
        "belai offers these as well as the projects it already trusts. Adding one trusts it."
            .to_string();
    if here && o.dirs.is_empty() {
        help += &format!(" If it has none, Keleustes makes {WORKSPACE} for it.");
    } else if !here && o.dirs.is_empty() {
        help += " It does not start on a host that has none.";
    } else if !here && o.dirs.iter().any(|d| d == WORKSPACE) {
        help += &format!(" The command makes {WORKSPACE}.");
    }
    let error = bad(&o.dirs, |d| {
        check_path(d, false).or_else(|e| check_path(d, true).map_err(|_| e))
    });
    Field::new("Directories")
        .optional()
        .mono()
        .hint("~/src/project")
        .help(help)
        .error(error)
        .tags(ui, &mut o.dirs, Sep::Semicolon);
    Field::new("Keleustes may")
        .help(match o.manage {
            Manage::Off => "Keleustes sees nothing of the host beyond its sessions.",
            Manage::Read => "Keleustes can look at the host's tools, settings and repositories.",
            Manage::Config => "Keleustes can also change belai's settings on the host.",
            Manage::Provision => {
                "Keleustes can also install, upgrade and remove products on the host."
            }
        })
        .segments(
            ui,
            &mut o.manage,
            &[
                (Manage::Off, "Nothing"),
                (Manage::Read, "Read"),
                (Manage::Config, "Configure"),
                (Manage::Provision, "Provision"),
            ],
        );
    let quiet = RcOptions {
        dirs: o.dirs.clone(),
        manage: o.manage,
        ..Default::default()
    };
    let set = *o != quiet;
    field::disclosure(
        ui,
        "rc_more",
        ("More belai options", "Fewer belai options"),
        set,
        |ui| {
            field::row(ui, 200.0, 2, |ui, i| match i {
                0 => {
                    Field::new("Sessions at once")
                        .hint(DEFAULT_MAX.to_string())
                        .help("A number here caps the workers too, unless they have their own.")
                        .opt_number(ui, &mut o.max, Num::whole(1, 1000).blank());
                }
                _ => {
                    Field::new("End idle sessions after")
                        .hint(DEFAULT_IDLE_MINUTES.to_string())
                        .opt_number(
                            ui,
                            &mut o.idle_minutes,
                            Num::whole(1, 10_080).blank().unit("minutes").step(5.0),
                        );
                }
            });
            field::row(ui, 200.0, 2, |ui, i| match i {
                0 => {
                    Field::new("Workers at once")
                        .hint("belai's setting")
                        .opt_number(ui, &mut o.max_workers, Num::whole(1, 1000).blank());
                }
                _ => {
                    Field::new("Workers kept for Keleustes")
                        .hint("belai's setting")
                        .opt_number(ui, &mut o.reserved_workers, Num::whole(0, 1000).blank());
                }
            });
            let mut clone = !o.no_clone;
            Field::new("Clone repositories")
                .help("belai clones a repository Keleustes names when the host does not have it.")
                .switch(ui, &mut clone);
            o.no_clone = !clone;
            Field::new("Run commands from Keleustes")
                .help("Each command is confirmed before it runs on the host.")
                .disabled_if(o.manage != Manage::Provision, "Needs Provision above.")
                .switch(ui, &mut o.shell);
            Field::new("Change sessions from the web")
                .help("A web session may change its own mode, model and switches.")
                .switch(ui, &mut o.web_controls);
            Field::new("Turn guardrails off from the web")
                .disabled_if(!o.web_controls, "Needs Change sessions from the web.")
                .switch(ui, &mut o.web_guardrails_off);
            Field::new("Edit project preferences from the web")
                .switch(ui, &mut o.web_project_settings);
            Field::new("Run shell lines from web sessions")
                .help("Under belai's permission rules and sandbox.")
                .switch(ui, &mut o.web_shell);
            let error = bad(&o.private_cidrs, check_cidr);
            Field::new("Private networks agents may fetch from")
                .optional()
                .mono()
                .hint("10.0.0.0/8")
                .error(error)
                .tags(ui, &mut o.private_cidrs, Sep::Space);
        },
    );
}

// ---- remote host ---------------------------------------------------------------

/// A token as the window shows it; Copy has all of it. Plain dots keep it
/// one unquoted word, as the whole token is.
fn short(t: &str) -> String {
    format!("{}...", t.chars().take(13).collect::<String>())
}

fn remote_window(
    d: &mut dialog::Parts<'_>,
    r: &mut Remote,
    minted: &Minted,
    f: &Facts,
    pick: &mut dyn FnMut(&mut egui::Ui),
    out: &mut Do,
) -> Act {
    d.pinned(|ui| {
        pick(ui);
        let t = r.live(minted, f.now);
        let (b, k) = (t.belai.map(short), t.broker.map(short));
        let shown = remote_command(
            &r.opts,
            Tokens {
                belai: b.as_deref(),
                broker: k.as_deref(),
            },
        );
        let p = palette(ui.ctx());
        kit::inset(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("command")
                .max_height(190.0)
                .min_scrolled_height(190.0)
                .show(ui, |ui| {
                    // Not selectable: the tokens in it are cut short.
                    let text = kit::mono(&shown, 12.5, p.text);
                    ui.add(egui::Label::new(text).wrap().selectable(false));
                });
        });
    });
    d.body(|ui| ui.push_id("remote", |ui| remote_ui(ui, r, f)));

    let t = r.live(minted, f.now);
    let (belai, broker) = r.needs(t);
    let ttl = super::ttl_ms(&r.ttl_minutes);
    if let Err(e) = r.opts.validate() {
        return d.foot(
            Foot::new("Copy command")
                .say(e)
                .ready(false)
                .cancel("Close"),
        );
    }
    if belai || broker {
        let say = match ttl {
            Some(_) => "Makes a single-use join token for the command",
            None => "Enter how long the token lasts",
        };
        let act = d.foot(
            Foot::new("Create token")
                .icon(icons::KEY)
                .say(say)
                .ready(ttl.is_some())
                .cancel("Close"),
        );
        if let (Act::Go, Some(ttl)) = (act, ttl) {
            *out = Do::Mint {
                belai,
                broker,
                label: r.label.trim().into(),
                ttl,
            };
        }
        return act;
    }
    let command = remote_command(&r.opts, t);
    let expires = [
        (r.opts.belai, &minted.belai),
        (r.opts.with_broker(), &minted.broker),
    ]
    .into_iter()
    .filter_map(|(on, t)| t.as_ref().filter(|_| on).map(|t| t.1))
    .min()
    .unwrap_or_default();
    let say = if r.copied == command {
        "Copied. Paste it in a terminal on the other host".into()
    } else {
        format!("Works once, until {}", crate::fmt::when(expires))
    };
    let mut foot = Foot::new("Copy command")
        .icon(icons::COPY)
        .say(say)
        .cancel("Close");
    if r.opts.belai {
        foot = foot.also("Copy /connect");
    }
    let act = d.foot(foot);
    let ctx = d.ui().ctx().clone();
    // An expired token is noticed without any input.
    ctx.request_repaint_after(std::time::Duration::from_secs(1));
    match (act, t.belai) {
        (Act::Go, _) => {
            ctx.copy_text(command.clone());
            r.copied = command;
        }
        // For belai's own prompt, on a host where it is open.
        (Act::Also, Some(t)) => ctx.copy_text(format!("/connect {t}")),
        _ => {}
    }
    act
}

fn remote_ui(ui: &mut egui::Ui, r: &mut Remote, f: &Facts) {
    let p = palette(ui.ctx());
    field::row(ui, 220.0, 2, |ui, i| {
        if i == 0 {
            Field::new("Name").optional().text(ui, &mut r.label);
        } else {
            Field::new("Token expires after").number(ui, &mut r.ttl_minutes, super::ttl_num());
        }
    });
    let o = &mut r.opts;
    Field::new("Install with").segments(
        ui,
        &mut o.install,
        &[
            (Install::Script, "Script"),
            (Install::Brew, "Homebrew"),
            (Install::Scoop, "Scoop (Windows)"),
            (Install::Present, "Already installed"),
        ],
    );
    if o.install == Install::Script {
        Field::new("Install into")
            .mono()
            .error(check_path(&o.install_dir, false).err().unwrap_or_default())
            .text(ui, &mut o.install_dir);
    }
    kit::hline_full(ui, p.line);
    Field::new("belai")
        .help("Runs agents and sessions on that host.")
        .switch(ui, &mut o.belai);
    if o.belai {
        if o.install == Install::Script {
            field::row(ui, 220.0, 2, |ui, i| {
                if i == 0 {
                    Field::new("belai version")
                        .mono()
                        .hint("Latest")
                        .text(ui, &mut o.belai_version);
                } else {
                    let all = VARIANTS.map(|v| (v.to_string(), v));
                    Field::new("belai build").select(ui, &mut o.variant, &all);
                }
            });
        }
        Field::new("Run belai")
            .help(match o.run {
                BelaiRun::Detached => "belai rc takes sessions from Keleustes and keeps running.",
                BelaiRun::Foreground => "belai rc takes sessions until you close the terminal.",
                BelaiRun::Link => "The host shows in Fleet but takes no sessions.",
                BelaiRun::JoinOnly => "The host joins and is online whenever belai is open.",
            })
            .segments(
                ui,
                &mut o.run,
                &[
                    (BelaiRun::Detached, "In the background"),
                    (BelaiRun::Foreground, "In the terminal"),
                    (BelaiRun::Link, "Link only"),
                    (BelaiRun::JoinOnly, "Join only"),
                ],
            );
        if o.run.rc() {
            rc_fields(ui, &mut o.rc, false);
        }
    }
    kit::hline_full(ui, p.line);
    Field::new("Model broker")
        .help("Serves local models from that host.")
        .disabled_if(
            o.install == Install::Scoop,
            "The model broker runs on Linux and macOS.",
        )
        .switch(ui, &mut o.broker);
    if o.with_broker() {
        Field::new("Run the broker").segments(
            ui,
            &mut o.broker_opts.run,
            &[
                (BrokerRun::Service, "As a service"),
                (BrokerRun::Foreground, "In the terminal"),
                (BrokerRun::JoinOnly, "Join only"),
            ],
        );
        if o.broker_opts.run != BrokerRun::JoinOnly {
            listen_field(ui, &mut o.broker_opts.listen);
        }
        let b = &o.broker_opts;
        let set = b.replace
            || !b.data.is_empty()
            || !o.broker_version.is_empty()
            || o.require_signature
            || o.require_provenance;
        field::disclosure(
            ui,
            "broker_more",
            ("More broker options", "Fewer broker options"),
            set,
            |ui| {
                Field::new("Broker data directory")
                    .mono()
                    .hint("~/.local/share/kls-broker")
                    .help("Models are kept here. A second broker on one host needs its own.")
                    .text(ui, &mut o.broker_opts.data);
                replace_field(ui, &mut o.broker_opts.replace);
                if o.install == Install::Script {
                    Field::new("Broker version")
                        .mono()
                        .hint("Latest")
                        .text(ui, &mut o.broker_version);
                    Field::new("Require the release signature")
                        .help("Stops the install on a host whose openssl cannot check it.")
                        .switch(ui, &mut o.require_signature);
                    Field::new("Require signed provenance")
                        .help("Needs cosign on the host.")
                        .switch(ui, &mut o.require_provenance);
                }
            },
        );
    }
    help_line(ui, &format!("Nodes connect to {}", f.listen_addr), p.muted);
}

#[cfg(test)]
mod tests;
