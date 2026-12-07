//! Sign a forge CLI in (github.com through `gh` by default): browser
//! (one-time device code copied and the device page opened; or the CLI's
//! own browser flow with a countdown) or a guided token walk-through
//! (pre-filled token page where the forge has one, a scopes checklist where
//! it does not). And the Connect dialog that adds a forge connection.

use super::repos::{Task, fact};
use crate::icons;
use crate::kit;
use crate::kit::dialog::{Act, Dialog, Foot};
use crate::kit::field::{Field, help_line, weight};
use crate::model::{Model, Notice};
use crate::theme;
use kls_forge::forge::auth::{CliProbe, SignInMethod, auth_for};
use kls_forge::forge::normalize_host;
use kls_forge::forge::server::ServerInfo;
use kls_forge::login::{WebLogin, WebState};
use kls_forge::{CliKind, Connection, ForgeKind};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum TokenState {
    #[default]
    Idle,
    Busy,
    Done,
    Failed(String),
}

/// The sign-in methods a CLI offers for a host, and its probe.
type Offered = (Vec<SignInMethod>, CliProbe);

/// The local command shown for hosts without a window.
pub const HEADLESS_CMD: &str = "keleustes github login --with-token < token.txt";

fn headless_cmd(conn: &Connection) -> String {
    if conn.is_github_com() {
        HEADLESS_CMD.into()
    } else {
        format!(
            "keleustes forge login --kind {} --host {} --with-token < token.txt",
            conn.kind.id(),
            conn.host
        )
    }
}

/// What the sign-in dialog shows.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    Loading,
    /// The connection could not be read.
    Broken(String),
    /// The CLI is not installed.
    Missing,
    Start,
    Starting,
    Code {
        code: String,
        url: String,
    },
    Browser {
        url: String,
        until: i64,
    },
    Failed(String),
    Token(TokenState),
    Done,
}

impl Step {
    /// A sign-in is under way: a stray click outside must not end it.
    fn running(&self) -> bool {
        matches!(
            self,
            Step::Starting
                | Step::Code { .. }
                | Step::Browser { .. }
                | Step::Token(TokenState::Busy)
        )
    }
}

fn step(
    broken: Option<String>,
    offered: &Offered,
    mode: SignInMethod,
    web: Option<WebState>,
    token: TokenState,
) -> Step {
    let (methods, probe) = offered;
    if let Some(e) = broken {
        return Step::Broken(e);
    }
    if methods.is_empty() {
        return Step::Loading;
    }
    if !probe.installed {
        return Step::Missing;
    }
    if mode == SignInMethod::Token {
        return match token {
            TokenState::Done => Step::Done,
            t => Step::Token(t),
        };
    }
    match web {
        None | Some(WebState::Cancelled) => Step::Start,
        Some(WebState::Starting) => Step::Starting,
        Some(WebState::Code { code, url }) => Step::Code { code, url },
        Some(WebState::Browser { url, until }) => Step::Browser { url, until },
        Some(WebState::Failed(e)) => Step::Failed(e),
        Some(WebState::Done) => Step::Done,
    }
}

pub struct SignIn {
    open: bool,
    conn: Connection,
    mode: SignInMethod,
    /// Methods the CLI offers for this host (github.com: device, token).
    methods: Arc<Mutex<Option<Offered>>>,
    web: Option<WebLogin>,
    /// The device code (or URL) already copied and opened in the browser.
    handled: Option<String>,
    token: String,
    token_state: Arc<Mutex<TokenState>>,
    /// Add scopes to the signed-in account (`gh auth refresh`).
    refresh: bool,
    /// Start the browser flow on the next frame (deep link).
    autostart: bool,
    /// Open a connection by id on the next frame (deep link).
    pending_id: Arc<Mutex<Option<String>>>,
    /// The connection as loaded (a deep link names only its id).
    fresh: Option<Arc<Mutex<Option<Connection>>>>,
    /// `conn` is a stand-in until the one the deep link names is loaded.
    unknown: bool,
    broken: Arc<Mutex<Option<String>>>,
}

impl Default for SignIn {
    fn default() -> Self {
        Self {
            open: false,
            conn: Connection::github_com(),
            mode: SignInMethod::DeviceCode,
            methods: Arc::default(),
            web: None,
            handled: None,
            token: String::new(),
            token_state: Arc::default(),
            refresh: false,
            autostart: false,
            pending_id: Arc::default(),
            fresh: None,
            unknown: false,
            broken: Arc::default(),
        }
    }
}

fn github_methods() -> (Vec<SignInMethod>, CliProbe) {
    (
        vec![SignInMethod::DeviceCode, SignInMethod::Token],
        CliProbe {
            installed: true,
            ..Default::default()
        },
    )
}

/// "GitHub", or the connection's own name.
fn site(conn: &Connection) -> String {
    if conn.is_github_com() {
        "GitHub".into()
    } else {
        conn.name().to_string()
    }
}

fn method_word(m: SignInMethod, cli: CliKind) -> &'static str {
    match m {
        // gh's device code runs in the browser: keep its label.
        SignInMethod::DeviceCode if cli == CliKind::Gh => "Browser",
        SignInMethod::DeviceCode => "Device",
        SignInMethod::BrowserLoopback => "Browser",
        SignInMethod::Token => "Token",
    }
}

fn web_login(conn: &Connection, mode: SignInMethod, refresh: bool) -> WebLogin {
    match (conn.is_github_com(), refresh) {
        (true, true) => WebLogin::refresh(),
        (true, false) => WebLogin::default(),
        (false, _) => WebLogin::for_conn(conn, mode, refresh),
    }
}

/// "4:05" until `until`, and whether it is nearly over.
fn countdown(until: i64, now: i64) -> (String, bool) {
    let left = ((until - now) / 1000).max(0);
    (format!("{}:{:02}", left / 60, left % 60), left < 15)
}

impl SignIn {
    /// Opens the dialog for github.com: a new sign-in, or `refresh` to
    /// grant the missing scopes to the signed-in account.
    pub fn open(&mut self, refresh: bool) {
        self.open_conn(Connection::github_com(), refresh);
    }

    /// Opens the dialog for one connection.
    pub fn open_conn(&mut self, conn: Connection, refresh: bool) {
        // A deep link can arrive while another sign-in runs.
        self.close();
        self.open = true;
        self.refresh = refresh;
        if conn.is_github_com() {
            *self.methods.lock().unwrap() = Some(github_methods());
        }
        if refresh && conn.cli() != CliKind::Gh {
            // Other CLIs have no scope refresh: a new token with every scope.
            self.mode = SignInMethod::Token;
            self.refresh = false;
        }
        self.conn = conn;
    }

    /// Opens the dialog for a connection id (deep link); resolved on the next frame.
    pub fn open_id(&mut self, id: &str, refresh: bool) {
        self.open_conn(Connection::github_com(), refresh);
        self.unknown = true;
        *self.pending_id.lock().unwrap() = Some(id.to_string());
        *self.methods.lock().unwrap() = None;
    }

    /// From a deep link: pick Token, or start the browser flow at once.
    pub fn preset(&mut self, token: bool, start_browser: bool) {
        if token {
            self.mode = SignInMethod::Token;
        } else if start_browser {
            self.mode = SignInMethod::DeviceCode;
            self.autostart = true;
        }
    }

    fn load(&mut self, model: &Model) {
        if self.methods.lock().unwrap().is_some() {
            return;
        }
        let slot = self.methods.clone();
        let pending = self.pending_id.lock().unwrap().take();
        let conn = self.conn.clone();
        let fresh = Arc::new(Mutex::new(None::<Connection>));
        *slot.lock().unwrap() = Some((Vec::new(), CliProbe::default()));
        let got = fresh.clone();
        let broken = self.broken.clone();
        model.act(move |m| async move {
            let svc = kls_forge::service(m.core());
            let conn = match pending {
                Some(id) => match svc.connection(&id).await {
                    Ok(c) => c,
                    Err(e) => {
                        *broken.lock().unwrap() = Some(format!("{e:#}"));
                        return Ok(None);
                    }
                },
                None => conn,
            };
            let probe = svc.probe(&conn).await;
            let methods = auth_for(conn.cli()).methods(&probe, &conn);
            // The connection first: the methods open the dialog for it.
            *got.lock().unwrap() = Some(conn);
            *slot.lock().unwrap() = Some((methods, probe));
            m.egui_ctx().request_repaint();
            Ok(None)
        });
        self.fresh = Some(fresh);
    }

    /// Draws the dialog while it is open. True on the frame a sign-in
    /// succeeded.
    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model) -> bool {
        if !self.open {
            return false;
        }
        self.load(model);
        let offered = self.methods.lock().unwrap().clone().unwrap_or_default();
        if let Some(f) = &self.fresh
            && let Some(c) = f.lock().unwrap().take()
        {
            self.conn = c;
            self.unknown = false;
        }
        let methods = &offered.0;
        if !methods.is_empty() && !methods.contains(&self.mode) {
            self.mode = methods[0];
        }
        if !methods.is_empty()
            && std::mem::take(&mut self.autostart)
            && self.web.is_none()
            && self.mode != SignInMethod::Token
        {
            self.start_web(model);
        }
        let step = step(
            self.broken.lock().unwrap().clone(),
            &offered,
            self.mode,
            self.web.as_ref().map(WebLogin::state),
            self.token_state.lock().unwrap().clone(),
        );
        if let Step::Code { code, url } = &step
            && self.handled.as_deref() != Some(code)
        {
            self.handled = Some(code.clone());
            ui.ctx().copy_text(code.clone());
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
        let (icon, title) = if self.unknown {
            (icons::KEY, "Sign in".to_string())
        } else {
            let t = if self.refresh {
                "Grant scopes".to_string()
            } else {
                format!("Sign in to {}", site(&self.conn))
            };
            (super::repos::kind_icon(self.conn.kind, &self.conn.host), t)
        };
        let act = Dialog::new("forge_signin", icon, &title)
            .locked(step.running())
            .show(ui.ctx(), |d| {
                d.body(|ui| self.body(ui, &step, &offered));
                d.foot(self.foot(&step, methods))
            });
        let done = step == Step::Done && self.handled.as_deref() != Some("done");
        if done {
            self.handled = Some("done".into());
        }
        match (act, &step) {
            (Act::Close, _) | (Act::Go, Step::Done) => self.close(),
            (Act::Go, Step::Missing) => *self.methods.lock().unwrap() = None,
            (Act::Go, Step::Start | Step::Failed(_)) => self.start_web(model),
            (Act::Go, Step::Token(_)) => self.sign_in_with_token(model),
            (Act::Also, Step::Failed(_)) => self.mode = SignInMethod::Token,
            (Act::Also, Step::Code { .. } | Step::Browser { .. }) => {
                if let Some(w) = &self.web {
                    w.cancel();
                }
            }
            _ => {}
        }
        done
    }

    fn stop_web(&mut self) {
        if let Some(w) = self.web.take()
            && !w.state().finished()
        {
            w.cancel();
        }
    }

    fn close(&mut self) {
        self.stop_web();
        *self = Self {
            mode: self.mode,
            ..Self::default()
        };
    }

    fn body(&mut self, ui: &mut egui::Ui, step: &Step, offered: &Offered) {
        let p = theme::palette(ui.ctx());
        let (methods, probe) = offered;
        let conn = self.conn.clone();
        if !self.unknown {
            let scopes = auth_for(conn.cli()).token_page(&conn).scopes;
            ui.horizontal_wrapped(|ui| {
                kit::chip(
                    ui,
                    &icons::label(icons::TERMINAL, &format!("local {}", conn.cli().name())),
                    p.muted,
                );
                kit::chip(ui, &icons::label(icons::GLOBE, &conn.host), p.muted);
                kit::chip(
                    ui,
                    &icons::label(icons::KEY, &format!("{} scopes", scopes.len())),
                    p.muted,
                )
                .on_hover_text(scopes.join("\n"));
            });
        }
        match step {
            Step::Loading => {
                waiting(ui, "Looking for ways to sign in");
                return;
            }
            Step::Broken(e) => {
                problem(ui, e);
                return;
            }
            Step::Missing => {
                install(ui, conn.cli(), &probe.error);
                return;
            }
            Step::Done => {
                ui.label(
                    weight(
                        icons::label(
                            icons::CHECK_CIRCLE,
                            &format!("Signed in through the local {}", conn.cli().name()),
                        ),
                        600.0,
                    )
                    .size(16.0)
                    .color(p.green),
                );
                return;
            }
            _ => {}
        }
        let options: Vec<(SignInMethod, &str)> = methods
            .iter()
            .map(|m| (*m, method_word(*m, conn.cli())))
            .collect();
        if Field::new("Sign in with")
            .disabled_if(*step == Step::Token(TokenState::Busy), "Signing in now.")
            .segments(ui, &mut self.mode, &options)
            .changed()
        {
            self.stop_web();
            return;
        }
        match step {
            Step::Start => {
                let text = if self.mode == SignInMethod::DeviceCode {
                    format!(
                        "A one-time code is copied and the {} page opens in your browser.",
                        site(&conn)
                    )
                } else {
                    format!(
                        "{} opens the sign-in page in your browser.",
                        conn.cli().name()
                    )
                };
                ui.label(text);
            }
            Step::Starting => waiting(ui, &format!("Starting {}", conn.cli().name())),
            Step::Code { code, url } => {
                centred(ui, |ui| {
                    ui.label(
                        egui::RichText::new("One-time code")
                            .size(13.0)
                            .color(p.muted),
                    );
                    ui.label(kit::mono(code, 32.0, p.text).variation("wght", 600.0));
                    if kit::ghost_button(ui, &icons::label(icons::COPY, "Copy code")).clicked() {
                        ui.ctx().copy_text(code.clone());
                    }
                });
                ui.label(format!(
                    "The code is copied and the {} page is open. Paste it there and approve.",
                    site(&conn)
                ));
                open_again(ui, url);
            }
            Step::Browser { url, until } => {
                // The CLI opens the browser itself; Open again if it did not.
                let (left, soon) = countdown(*until, kls_store::now_ms());
                centred(ui, |ui| {
                    ui.label(egui::RichText::new("Time left").size(13.0).color(p.muted));
                    let c = if soon { p.amber } else { p.text };
                    ui.label(kit::mono(&left, 32.0, c).variation("wght", 600.0));
                });
                ui.label("Approve the sign-in in your browser.");
                open_again(ui, url);
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(500));
            }
            Step::Failed(e) => problem(ui, e),
            Step::Token(state) => self.token(ui, &conn, *state == TokenState::Busy),
            _ => {}
        }
    }

    fn foot(&self, step: &Step, methods: &[SignInMethod]) -> Foot<'static> {
        let cli = self.conn.cli().name();
        match step {
            Step::Loading => Foot::new(""),
            Step::Broken(_) => Foot::new("").cancel("Close"),
            Step::Missing => Foot::new("Check again")
                .icon(icons::ARROW_CLOCKWISE)
                .say(format!("Install {cli}, then check again")),
            Step::Start => Foot::new("Start")
                .icon(icons::GLOBE)
                .say(format!("Signs in through the local {cli}")),
            Step::Starting => Foot::new("Start")
                .icon(icons::GLOBE)
                .say(format!("Starting {cli}"))
                .busy(true),
            Step::Code { .. } | Step::Browser { .. } => Foot::new("")
                .say("Waiting for approval")
                .also("Stop waiting"),
            Step::Failed(_) => {
                let f = Foot::new("Retry")
                    .icon(icons::ARROW_CLOCKWISE)
                    .say("The sign-in did not finish");
                if methods.contains(&SignInMethod::Token) {
                    f.also("Use token")
                } else {
                    f
                }
            }
            Step::Token(state) => {
                let empty = self.token.trim().is_empty();
                let f = Foot::new("Sign in")
                    .icon(icons::KEY)
                    .say(if empty && *state != TokenState::Busy {
                        "Paste the token".to_string()
                    } else {
                        format!("Signs in through the local {cli}")
                    })
                    .ready(!empty)
                    .busy(*state == TokenState::Busy);
                match state {
                    // A new token in the box is a new try.
                    TokenState::Failed(e) if empty => f.error(e),
                    _ => f,
                }
            }
            Step::Done => Foot::new("Done").icon(icons::CHECK).cancel(""),
        }
    }

    fn start_web(&mut self, model: &Model) {
        let login = web_login(&self.conn, self.mode, self.refresh);
        self.web = Some(login.clone());
        self.handled = None;
        let name = site(&self.conn);
        model.act(move |m| async move {
            let ctx = m.egui_ctx();
            let route = kls_forge::service(m.core())
                .login_web(&login, move || ctx.request_repaint())
                .await;
            Ok(match login.state() {
                WebState::Done => Some(Notice::Info(format!("{name} {}", route.label()))),
                _ => None,
            })
        });
    }

    /// Hands the token to the CLI. It leaves the box first, so nothing here
    /// holds it while (or after) the CLI runs.
    fn sign_in_with_token(&mut self, model: &Model) {
        let token = std::mem::take(&mut self.token);
        let st = self.token_state.clone();
        *st.lock().unwrap() = TokenState::Busy;
        let conn = self.conn.clone();
        model.act(move |m| async move {
            let svc = kls_forge::service(m.core());
            let r = if conn.is_github_com() {
                svc.login_with_token(&token).await
            } else {
                svc.login_token_conn(&conn, &token, "user").await
            };
            let (next, notice) = match r {
                Ok(route) => (
                    TokenState::Done,
                    Some(Notice::Info(format!("{} {}", conn.name(), route.label()))),
                ),
                Err(e) => (TokenState::Failed(format!("{e:#}")), None),
            };
            *st.lock().unwrap() = next;
            m.egui_ctx().request_repaint();
            Ok(notice)
        });
    }

    fn token(&mut self, ui: &mut egui::Ui, conn: &Connection, busy: bool) {
        let p = theme::palette(ui.ctx());
        let page = auth_for(conn.cli()).token_page(conn);
        kit::inset(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            let title = if conn.is_github_com() {
                "Create a classic token"
            } else {
                "Create a token"
            };
            ui.label(weight(title, 600.0));
            help_line(
                ui,
                if page.prefilled {
                    "The page opens with every scope ticked. Pick an expiry, generate it and copy it."
                } else {
                    "Name it Keleustes, tick the scopes below, generate it and copy it."
                },
                p.muted,
            );
            if page.expiry_required {
                help_line(
                    ui,
                    "An expiry is required, up to 365 days from now.",
                    p.muted,
                );
            }
            if !page.prefilled {
                ui.horizontal_wrapped(|ui| {
                    for s in &page.scopes {
                        kit::chip(ui, s, p.text);
                    }
                });
            }
            ui.horizontal_wrapped(|ui| {
                if kit::ghost_button(ui, &icons::label(icons::ARROW_SQUARE_OUT, "New token"))
                    .clicked()
                {
                    let url = if conn.is_github_com() {
                        kls_forge::login::token_url()
                    } else {
                        page.url.clone()
                    };
                    ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                }
                if !page.prefilled
                    && kit::ghost_button(ui, &icons::label(icons::COPY, "Copy scopes")).clicked()
                {
                    ui.ctx().copy_text(page.scopes.join("\n"));
                }
            });
        });
        Field::new("Token")
            .hint(match conn.cli() {
                CliKind::Gh => "ghp_...",
                CliKind::Glab => "glpat-...",
                CliKind::Tea => "token",
            })
            .disabled_if(busy, "Signing in now.")
            .secret(ui, &mut self.token);
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.label(weight("On a machine with no window", 500.0).size(13.0));
            command(ui, &headless_cmd(conn));
        });
    }
}

fn waiting(ui: &mut egui::Ui, text: &str) {
    let p = theme::palette(ui.ctx());
    ui.horizontal(|ui| {
        ui.spinner();
        ui.label(egui::RichText::new(text).color(p.muted));
    });
}

fn problem(ui: &mut egui::Ui, text: &str) {
    let p = theme::palette(ui.ctx());
    let t = egui::RichText::new(icons::label(icons::WARNING_CIRCLE, text)).color(p.red);
    ui.add(egui::Label::new(t).wrap());
}

fn centred(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    kit::inset(ui, |ui| {
        ui.vertical_centered(|ui| {
            ui.spacing_mut().item_spacing.y = 10.0;
            ui.add_space(2.0);
            add(ui);
            ui.add_space(2.0);
        });
    });
}

fn open_again(ui: &mut egui::Ui, url: &str) {
    let p = theme::palette(ui.ctx());
    if url.is_empty() {
        return;
    }
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        if kit::link(ui, "Open the page again", p.gold_text).clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
        ui.add(egui::Label::new(kit::mono(url, 12.0, p.muted)).truncate())
            .on_hover_text(url);
    });
}

/// A command in a frame, with Copy.
fn command(ui: &mut egui::Ui, cmd: &str) {
    let p = theme::palette(ui.ctx());
    egui::Frame::new()
        .fill(p.bg)
        .stroke(egui::Stroke::new(1.0, p.line))
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 84.0).max(80.0);
                ui.scope(|ui| {
                    ui.set_width(w);
                    ui.add(egui::Label::new(kit::mono(cmd, 12.5, p.text)).wrap());
                });
                if kit::ghost_button(ui, &icons::label(icons::COPY, "Copy")).clicked() {
                    ui.ctx().copy_text(cmd.to_string());
                }
            });
        });
}

/// The CLI is missing: install commands with Copy, and the docs.
fn install(ui: &mut egui::Ui, cli: CliKind, why: &str) {
    let p = theme::palette(ui.ctx());
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        problem(ui, &format!("{} is not installed", cli.name()));
        help_line(ui, why, p.muted);
        for (os, cmd) in cli.install() {
            ui.add_space(4.0);
            ui.label(weight(*os, 500.0).size(13.0));
            command(ui, cmd);
        }
        ui.add_space(4.0);
        ui.hyperlink_to(
            icons::label(icons::ARROW_SQUARE_OUT, "Docs"),
            cli.docs_url(),
        );
    });
}

// ---- Connect a forge ---------------------------------------------------------

/// The kinds the Connect dialog offers (Codeberg is Forgejo on codeberg.org).
const CHOICES: [(&str, ForgeKind, Option<&str>); 6] = [
    ("GitHub", ForgeKind::Github, Some("github.com")),
    ("GitHub Enterprise", ForgeKind::Ghes, None),
    ("GitLab", ForgeKind::Gitlab, Some("gitlab.com")),
    ("Gitea", ForgeKind::Gitea, Some("gitea.com")),
    ("Forgejo", ForgeKind::Forgejo, None),
    ("Codeberg", ForgeKind::Forgejo, Some("codeberg.org")),
];

/// What Check found, and the choice and host it was about.
type Checked = (usize, String, CliProbe);

#[derive(Default)]
pub struct Connect {
    open: bool,
    choice: usize,
    host: String,
    probe: Arc<Mutex<Option<Checked>>>,
    checking: Task,
    adding: Task,
    made: Arc<Mutex<Option<Connection>>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Ok,
    Warn,
    Unknown,
}

/// What the server says it is; a warning when that is another kind than the
/// one picked (Forgejo picked as Gitea).
fn server_line(s: &ServerInfo, picked: ForgeKind) -> (String, Tone) {
    if !s.known() {
        return (
            icons::label(icons::QUESTION, "The server did not say what it runs"),
            Tone::Unknown,
        );
    }
    match s.kind() {
        Some(k) if k != picked => (
            icons::label(
                icons::WARNING,
                &format!("The server is {}, not {}", s.chip(), picked.label()),
            ),
            Tone::Warn,
        ),
        _ => (
            icons::label(icons::CHECK, &format!("The server is {}", s.chip())),
            Tone::Ok,
        ),
    }
}

/// "Sign in with: Device, Token"
fn methods_line(methods: &[SignInMethod], cli: CliKind) -> String {
    let words: Vec<&str> = methods.iter().map(|m| method_word(*m, cli)).collect();
    format!("Sign in with: {}", words.join(", "))
}

impl Connect {
    /// Opens the dialog, with a kind preselected (`gitlab`, `codeberg`, …).
    pub fn open(&mut self, kind: &str) {
        *self = Self {
            open: true,
            ..Self::default()
        };
        if let Some(i) = CHOICES
            .iter()
            .position(|c| c.0.eq_ignore_ascii_case(kind) || c.1.id() == kind && !kind.is_empty())
        {
            self.choice = i;
        }
        self.host = CHOICES[self.choice].2.unwrap_or("").into();
    }

    /// Kind, host and label for `add_connection`.
    fn request(&self) -> (ForgeKind, String, String) {
        let (name, kind, _) = CHOICES[self.choice];
        let label = if name == "Codeberg" { name } else { "" };
        (kind, self.host.clone(), label.into())
    }

    /// The last check, unless the forge or host was changed since.
    fn checked(&self) -> Option<CliProbe> {
        let g = self.probe.lock().unwrap();
        let (choice, host, pr) = g.as_ref()?;
        (*choice == self.choice && *host == self.host).then(|| pr.clone())
    }

    fn check(&self, model: &Model) {
        let (choice, host, slot) = (self.choice, self.host.clone(), self.probe.clone());
        let Some(conn) = Connection::new(CHOICES[choice].1, &host, "user") else {
            return;
        };
        self.checking.run(model, move |m| async move {
            let pr = kls_forge::service(m.core()).probe(&conn).await;
            *slot.lock().unwrap() = Some((choice, host, pr));
            Ok(None)
        });
    }

    /// Draws the dialog; returns the connection once added (open its sign-in).
    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model) -> Option<Connection> {
        if !self.open {
            return None;
        }
        let made = self.made.lock().unwrap().take();
        if made.is_some() {
            *self = Self::default();
            return made;
        }
        let host_ok = normalize_host(&self.host).is_some();
        let adding = self.adding.busy();
        let mut check = false;
        let act = Dialog::new("forge_connect", icons::GIT_BRANCH, "Connect a forge")
            .locked(adding)
            .show(ui.ctx(), |d| {
                d.body(|ui| check = self.form(ui, host_ok, adding));
                d.foot(
                    Foot::new("Continue")
                        .icon(icons::ARROW_RIGHT)
                        .say(if host_ok {
                            "Next: sign in"
                        } else {
                            "Enter a host name"
                        })
                        .error(self.adding.error())
                        .ready(host_ok)
                        .busy(adding),
                )
            });
        if check {
            self.check(model);
        }
        match act {
            // A connection still being added then opens no sign-in.
            Act::Close => *self = Self::default(),
            Act::Go => {
                let (kind, host, label) = self.request();
                let made = self.made.clone();
                self.adding.run(model, move |m| async move {
                    let c = kls_forge::service(m.core())
                        .add_connection(kind, &host, &label, "user")
                        .await?;
                    *made.lock().unwrap() = Some(c);
                    Ok(None)
                });
            }
            _ => {}
        }
        None
    }

    /// True when Check was clicked.
    fn form(&mut self, ui: &mut egui::Ui, host_ok: bool, adding: bool) -> bool {
        let p = theme::palette(ui.ctx());
        if adding {
            ui.disable();
        }
        let options: Vec<(usize, &str)> =
            CHOICES.iter().enumerate().map(|(i, c)| (i, c.0)).collect();
        if Field::new("Forge")
            .select(ui, &mut self.choice, &options)
            .changed()
        {
            self.host = CHOICES[self.choice].2.unwrap_or("").into();
            self.adding = Task::default();
        }
        let (_, kind, fixed) = CHOICES[self.choice];
        let checking = self.checking.busy();
        let mut check = false;
        if matches!(fixed, Some("github.com" | "codeberg.org")) {
            fact(ui, "Host", |ui| {
                ui.add_enabled_ui(!checking, |ui| {
                    check = kit::ghost_button(ui, "Check").clicked();
                });
                ui.label(kit::mono(&self.host, 13.0, p.text));
            });
        } else {
            let bad = !self.host.trim().is_empty() && !host_ok;
            check = Field::new("Host")
                .mono()
                .icon(icons::GLOBE)
                .hint("git.example.com")
                .error(if bad {
                    "Use a host name such as git.example.com, with a port if it needs one."
                } else {
                    ""
                })
                .text_with(ui, &mut self.host, "Check", host_ok && !checking)
                .1;
        }
        if checking {
            waiting(ui, "Checking the command line tool and the server");
        } else if let Some(pr) = self.checked() {
            if pr.installed {
                let methods = Connection::new(kind, &self.host, "user")
                    .map(|c| auth_for(kind.cli()).methods(&pr, &c))
                    .unwrap_or_default();
                kit::inset(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.horizontal_wrapped(|ui| {
                        ui.label(egui::RichText::new(icons::CHECK_CIRCLE).color(p.green));
                        ui.label(weight("Command line tool found", 600.0));
                        let v = format!("{} {}", kind.cli().name(), pr.version);
                        ui.label(kit::mono(v.trim(), 12.5, p.muted));
                    });
                    if let Some(s) = &pr.server {
                        let (line, tone) = server_line(s, kind);
                        let c = match tone {
                            Tone::Ok => p.text,
                            Tone::Warn => p.amber,
                            Tone::Unknown => p.muted,
                        };
                        ui.add(egui::Label::new(egui::RichText::new(line).color(c)).wrap());
                    }
                    help_line(ui, &methods_line(&methods, kind.cli()), p.muted);
                });
            } else {
                install(ui, kind.cli(), &pr.error);
            }
        }
        check
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kls_forge::forge::server::parse;
    use serde_json::json;

    #[test]
    fn the_server_line_says_what_the_server_is() {
        let fj = parse(ForgeKind::Gitea, &json!({"version": "13.0.5+gitea-1.22.0"}));
        assert_eq!(
            server_line(&fj, ForgeKind::Forgejo),
            (
                icons::label(icons::CHECK, "The server is Forgejo 13.0"),
                Tone::Ok
            )
        );
        assert_eq!(
            server_line(&fj, ForgeKind::Gitea),
            (
                icons::label(icons::WARNING, "The server is Forgejo 13.0, not Gitea"),
                Tone::Warn
            )
        );
        assert_eq!(
            server_line(&ServerInfo::default(), ForgeKind::Gitlab).1,
            Tone::Unknown
        );
    }

    #[test]
    fn connect_sends_the_picked_forge_and_the_host_as_typed() {
        let mut c = Connect::default();
        c.open("");
        assert_eq!(
            c.request(),
            (ForgeKind::Github, "github.com".into(), String::new())
        );
        c.open("codeberg");
        assert_eq!(
            c.request(),
            (
                ForgeKind::Forgejo,
                "codeberg.org".into(),
                "Codeberg".to_string()
            )
        );
        c.open("gitlab");
        assert_eq!(c.host, "gitlab.com");
        c.open("gitea");
        assert_eq!(c.host, "gitea.com");
        c.open("ghes");
        assert_eq!(c.host, "");
        c.host = "https://Git.Example.com/".into();
        assert!(normalize_host(&c.host).is_some());
        assert_eq!(c.request().1, "https://Git.Example.com/");
    }

    #[test]
    fn a_check_counts_only_for_the_host_it_was_about() {
        let mut c = Connect::default();
        c.open("gitlab");
        *c.probe.lock().unwrap() = Some((c.choice, c.host.clone(), CliProbe::default()));
        assert!(c.checked().is_some());
        c.host = "git.example.com".into();
        assert!(c.checked().is_none());
    }

    #[test]
    fn web_sign_in_asks_for_the_same_login_as_before() {
        let gh = Connection::github_com();
        let l = web_login(&gh, SignInMethod::DeviceCode, true);
        assert!(l.is_refresh() && l.connection().is_github_com());
        assert!(!web_login(&gh, SignInMethod::DeviceCode, false).is_refresh());
        let gl = Connection::new(ForgeKind::Gitlab, "gitlab.com", "user").unwrap();
        let l = web_login(&gl, SignInMethod::BrowserLoopback, true);
        assert!(!l.is_refresh());
        assert_eq!(l.method(), SignInMethod::BrowserLoopback);
        assert_eq!(l.connection().host, "gitlab.com");
    }

    #[test]
    fn each_state_has_its_step_and_a_running_one_is_locked() {
        let (dev, tok) = (SignInMethod::DeviceCode, SignInMethod::Token);
        let ok = github_methods();
        let at = |mode, web, token| step(None, &ok, mode, web, token);
        let idle = TokenState::Idle;
        assert_eq!(at(dev, None, idle.clone()), Step::Start);
        assert_eq!(
            at(dev, Some(WebState::Cancelled), idle.clone()),
            Step::Start
        );
        let code = WebState::Code {
            code: "AB12-CD34".into(),
            url: "https://github.com/login/device".into(),
        };
        let wait = WebState::Browser {
            url: String::new(),
            until: 0,
        };
        for w in [WebState::Starting, code, wait] {
            assert!(at(dev, Some(w), idle.clone()).running());
        }
        assert!(at(tok, None, TokenState::Busy).running());
        let failed = at(dev, Some(WebState::Failed("no".into())), idle.clone());
        assert!(failed == Step::Failed("no".into()) && !failed.running());
        assert_eq!(at(dev, Some(WebState::Done), idle.clone()), Step::Done);
        assert_eq!(at(tok, None, TokenState::Done), Step::Done);
        let none = (vec![], CliProbe::default());
        assert_eq!(step(None, &none, dev, None, idle.clone()), Step::Loading);
        assert_eq!(
            step(Some("gone".into()), &none, dev, None, idle.clone()),
            Step::Broken("gone".into())
        );
        let missing = (vec![tok], CliProbe::default());
        assert_eq!(step(None, &missing, tok, None, idle), Step::Missing);
    }

    #[test]
    fn closing_forgets_the_token_and_keeps_the_method() {
        let mut s = SignIn::default();
        s.open(false);
        s.mode = SignInMethod::Token;
        s.token = "ghp_secret".into();
        s.web = Some(WebLogin::default());
        s.close();
        assert!(!s.open && s.token.is_empty() && s.web.is_none());
        assert_eq!(s.mode, SignInMethod::Token);
    }

    #[test]
    fn countdown_and_headless_command() {
        assert_eq!(countdown(245_000, 0), ("4:05".into(), false));
        assert_eq!(countdown(0, 9_000), ("0:00".into(), true));
        assert_eq!(headless_cmd(&Connection::github_com()), HEADLESS_CMD);
        let c = Connection::new(ForgeKind::Gitea, "gitea.com", "user").unwrap();
        assert_eq!(
            headless_cmd(&c),
            "keleustes forge login --kind gitea --host gitea.com --with-token < token.txt"
        );
    }
}
