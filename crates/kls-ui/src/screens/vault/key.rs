//! The Add key dialog, and its Rotate and Edit label modes. A test of the
//! typed key is an indicator: saving never waits for it.

use super::access::{NodeName, granted_to, node_field, nodes_of};
use super::{DAY_MS, SaveResult, Slot, key_head, provider_logo, test_words};
use crate::fmt;
use crate::icons;
use crate::kit;
use crate::kit::dialog::{Act, Dialog, Foot};
use crate::kit::field::{self, Field, Limit, help_line};
use crate::model::{Model, Notice};
use crate::theme;
use egui::{Align, Layout, RichText, vec2};
use kls_core::Core;
use kls_core::vault::{
    self as v, ProbeResult, ProbeState, Provider, SecretMeta, SecretString, VaultView, kiro, probe,
};
use std::path::PathBuf;
use std::sync::Arc;

/// The longest label the vault takes.
const LABEL_MAX: usize = 120;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Kind {
    #[default]
    Provider,
    /// A variable for a tool or MCP server.
    Env,
    Kiro,
}

enum Mode {
    Add,
    Rotate(SecretMeta),
    Label(SecretMeta),
}

/// What a save does. The value travels beside it, never in it.
#[derive(Clone, Debug, PartialEq)]
enum Save {
    Label {
        id: String,
        label: String,
    },
    Rotate {
        id: String,
    },
    Env {
        env: String,
        label: String,
    },
    KiroLogin {
        label: String,
        source: &'static str,
    },
    KiroApi {
        label: String,
    },
    Provider {
        provider: String,
        env: String,
        label: String,
    },
}

impl Save {
    /// `scope` is (days until it expires, nodes) for a new key; `None` when
    /// neither was set, which leaves a replaced key's own.
    async fn run(
        self,
        core: &Core,
        value: SecretString,
        scope: Option<(i64, Vec<String>)>,
    ) -> anyhow::Result<()> {
        let saved = match self {
            Save::Label { id, label } => {
                v::set_secret_label(core, &id, &label).await?;
                return Ok(());
            }
            Save::Rotate { id } => {
                v::rotate_secret(core, &id, value).await?;
                return Ok(());
            }
            Save::Env { env, label } => v::put_env_secret(core, &env, &label, value).await?,
            Save::KiroLogin { label, source } => {
                kiro::put_login(core, &label, value, source).await?.0
            }
            Save::KiroApi { label } => kiro::put_api_key(core, &label, value).await?,
            Save::Provider {
                provider,
                env,
                label,
            } => v::put_secret(core, &provider, &env, &label, value).await?,
        };
        if let Some((days, nodes)) = scope {
            let at = (days > 0).then(|| kls_store::now_ms() + days * DAY_MS);
            v::set_secret_scope(core, &saved.id, at, &nodes).await?;
        }
        Ok(())
    }
}

/// The typed value stays only until the save succeeds; on an error it comes
/// back so nothing typed is lost.
pub struct KeyForm {
    mode: Mode,
    kind: Kind,
    /// With `Kind::Kiro`: a kiro-cli API key instead of a sign-in.
    kiro_api: bool,
    provider: String,
    env: String,
    env_touched: bool,
    label: String,
    label_touched: bool,
    value: String,
    /// Counts edits of what a test covers, so a result is never shown for
    /// another value.
    edit: u64,
    /// Shows the Kiro sign-in (a one-line key has its own Show).
    reveal: bool,
    /// Days until it expires (0: never).
    days: i64,
    nodes: Vec<String>,
    kiro_path: String,
    /// Where the typed sign-in came from.
    source: &'static str,
    saving: Option<Slot<SaveResult>>,
    error: String,
    testing: Option<(u64, Slot<ProbeResult>)>,
    tested: Option<(u64, ProbeResult)>,
    /// The boxes that held the value, to clear their undo history.
    boxes: Vec<egui::Id>,
}

impl KeyForm {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            kind: Kind::default(),
            kiro_api: false,
            provider: String::new(),
            env: String::new(),
            env_touched: false,
            label: String::new(),
            label_touched: false,
            value: String::new(),
            edit: 0,
            reveal: false,
            days: 0,
            nodes: Vec::new(),
            kiro_path: String::new(),
            source: "paste",
            saving: None,
            error: String::new(),
            testing: None,
            tested: None,
            boxes: Vec::new(),
        }
    }

    /// A new key, for `provider` when it is not empty.
    pub fn add(provider: &str) -> Self {
        Self {
            provider: provider.into(),
            ..Self::new(Mode::Add)
        }
    }

    pub fn rotate(k: SecretMeta) -> Self {
        Self {
            provider: k.provider.clone(),
            env: k.env.clone(),
            ..Self::new(Mode::Rotate(k))
        }
    }

    pub fn label(k: SecretMeta) -> Self {
        Self {
            provider: k.provider.clone(),
            env: k.env.clone(),
            label: k.label.clone(),
            ..Self::new(Mode::Label(k))
        }
    }

    fn adding(&self) -> bool {
        matches!(self.mode, Mode::Add)
    }

    fn set_kind(&mut self, kind: Kind) {
        self.kind = kind;
        self.edit += 1;
        // What was filled in for the last kind does not suit this one.
        if !self.env_touched || kind == Kind::Kiro {
            self.env.clear();
            self.env_touched = false;
        }
        if !self.label_touched {
            self.label.clear();
        }
        match kind {
            Kind::Provider => self.provider.clear(),
            Kind::Env => self.provider = v::ENV_PROVIDER.into(),
            Kind::Kiro => self.set_kiro_api(self.kiro_api),
        }
    }

    fn set_kiro_api(&mut self, api: bool) {
        self.kiro_api = api;
        self.edit += 1;
        self.provider = kiro::PROVIDER.into();
        let (env, label) = if api {
            (kiro::API_KEY_ENV, "kiro-cli")
        } else {
            (kiro::LOGIN_ENV, "kiro-signin")
        };
        self.env = env.into();
        if !self.label_touched {
            self.label = label.into();
        }
    }

    /// Fills in what follows from the provider. An edited label stays.
    fn pick_provider(&mut self, p: &Provider) {
        self.provider = p.id.clone();
        self.env = p.env.clone();
        self.env_touched = false;
        self.edit += 1;
        if !self.label_touched {
            self.label = format!("{}-prod", p.id);
        }
    }

    fn is_login(&self) -> bool {
        kiro::is_login(&self.provider, &self.env)
    }

    /// The key a save would replace.
    fn replaces<'a>(&self, view: &'a VaultView) -> Option<&'a SecretMeta> {
        let typed = self.env.trim();
        let env = match self.kind {
            Kind::Env => typed.to_ascii_uppercase(),
            Kind::Provider if typed.is_empty() => view
                .providers
                .iter()
                .find(|p| p.id == self.provider)?
                .env
                .clone(),
            _ => typed.to_string(),
        };
        self.adding()
            .then(|| {
                view.secrets
                    .iter()
                    .find(|s| s.provider == self.provider && s.env == env)
            })
            .flatten()
    }

    fn request(&self) -> Save {
        let (env, label) = (self.env.clone(), self.label.clone());
        match &self.mode {
            Mode::Label(k) => Save::Label {
                id: k.id.clone(),
                label,
            },
            Mode::Rotate(k) => Save::Rotate { id: k.id.clone() },
            Mode::Add if self.kind == Kind::Env => Save::Env { env, label },
            Mode::Add if self.is_login() => Save::KiroLogin {
                label,
                source: self.source,
            },
            Mode::Add if self.provider == kiro::PROVIDER && env == kiro::API_KEY_ENV => {
                Save::KiroApi { label }
            }
            Mode::Add => Save::Provider {
                provider: self.provider.clone(),
                env,
                label,
            },
        }
    }

    fn scope(&self) -> Option<(i64, Vec<String>)> {
        (self.adding() && (self.days > 0 || !self.nodes.is_empty()))
            .then(|| (self.days, self.nodes.clone()))
    }

    fn label_error(&self) -> String {
        if self.label.chars().count() > LABEL_MAX {
            format!("Use at most {LABEL_MAX} characters.")
        } else {
            String::new()
        }
    }

    /// What is missing before it can be saved. A test is never needed; a
    /// sign-in must parse, like any required field.
    fn missing(&self) -> Option<&'static str> {
        if matches!(self.mode, Mode::Label(_)) {
            return (!self.label_error().is_empty()).then_some("Shorten the label.");
        }
        let empty = self.value.trim().is_empty();
        match () {
            _ if self.provider.is_empty() => Some("Choose a provider."),
            _ if self.kind == Kind::Env && self.env.trim().is_empty() => Some("Name the variable."),
            _ if empty && self.is_login() => Some("Paste the sign-in or open its file."),
            _ if empty => Some("Paste the key."),
            _ if self.is_login() && !kiro::login_rule(&self.value).is_empty() => {
                Some("Fix the sign-in.")
            }
            _ => None,
        }
    }

    /// What a save will do.
    fn says(&self, view: &VaultView, nodes: &[NodeName]) -> String {
        if let Some(m) = self.missing() {
            return m.into();
        }
        match self.mode {
            Mode::Label(_) => "Only the label changes.".into(),
            Mode::Rotate(_) => "Saved as a new version. Expiry and nodes stay the same.".into(),
            Mode::Add if self.replaces(view).is_some() && self.scope().is_none() => {
                "The key it replaces keeps its expiry and nodes.".into()
            }
            Mode::Add => granted_to(&self.provider, &self.nodes, nodes),
        }
    }

    /// The last test, if it was of what is typed now.
    fn result(&self) -> Option<&ProbeResult> {
        self.tested
            .as_ref()
            .filter(|(edit, _)| *edit == self.edit)
            .map(|(_, r)| r)
    }

    fn forget(&mut self, ctx: &egui::Context) {
        for id in self.boxes.drain(..) {
            field::forget(ctx, id);
        }
    }

    /// Takes in a save or a test that finished. True when the save worked.
    fn settle(&mut self) -> bool {
        let done = self.saving.as_ref().and_then(|s| s.lock().unwrap().take());
        match done {
            Some(Ok(())) => return true,
            Some(Err((e, value))) => {
                self.error = e;
                if let Some(v) = value {
                    self.value = v.expose().to_string();
                }
                self.saving = None;
            }
            None => {}
        }
        let done = self
            .testing
            .as_ref()
            .and_then(|(edit, s)| Some((*edit, s.lock().unwrap().take()?)));
        if done.is_some() {
            self.tested = done;
            self.testing = None;
        }
        false
    }

    fn open_file(&mut self, path: PathBuf) {
        match kiro::read_login_file(&path) {
            Ok(v) => {
                self.value = v.expose().to_string();
                self.edit += 1;
                self.source = "file";
                self.error.clear();
            }
            Err(e) => self.error = format!("{e:#}"),
        }
    }

    /// True when the dialog is done.
    pub fn show(&mut self, ctx: &egui::Context, model: &Model, view: &VaultView) -> bool {
        if self.settle() {
            self.forget(ctx);
            return true;
        }
        // Opened for a provider: the rest follows, as if it was picked here.
        if self.adding()
            && self.edit == 0
            && let Some(p) = view.providers.iter().find(|p| p.id == self.provider)
        {
            self.pick_provider(p);
        }
        let saving = self.saving.is_some();
        if self.is_login()
            && !saving
            && !matches!(self.mode, Mode::Label(_))
            && let Some(p) =
                ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()))
        {
            self.open_file(p);
        }
        let nodes = nodes_of(model);
        let (icon, title, verb, verb_icon) = match self.mode {
            Mode::Add => (icons::KEY, "Add key", "Save key", icons::LOCK_SIMPLE),
            Mode::Rotate(_) => (
                icons::ARROWS_CLOCKWISE,
                "Rotate key",
                "Rotate key",
                icons::ARROWS_CLOCKWISE,
            ),
            Mode::Label(_) => (
                icons::PENCIL_SIMPLE,
                "Edit label",
                "Save label",
                icons::FLOPPY_DISK,
            ),
        };
        let mut test = false;
        let act = Dialog::new("vault_key", icon, title)
            .locked(saving)
            .show(ctx, |d| {
                let opened = d.opened;
                d.body(|ui| {
                    ui.add_enabled_ui(!saving, |ui| {
                        test = self.body(ui, view, &nodes, opened);
                    })
                });
                d.foot(
                    Foot::new(verb)
                        .icon(verb_icon)
                        .say(self.says(view, &nodes))
                        .error(self.error.clone())
                        .ready(self.missing().is_none())
                        .busy(saving),
                )
            });
        if test {
            self.start_test(ctx, model, view);
        }
        match act {
            Act::Go => self.start_save(ctx, model),
            Act::Close if !saving => {
                self.forget(ctx);
                return true;
            }
            _ => {}
        }
        false
    }

    fn start_test(&mut self, ctx: &egui::Context, model: &Model, view: &VaultView) {
        if self.is_login() {
            // Checked here only: a mint could rotate the typed refresh token.
            self.tested = Some((self.edit, kiro::check_typed(&self.value)));
            return;
        }
        let Some(p) = view.providers.iter().find(|p| p.id == self.provider) else {
            return;
        };
        let slot: Slot<ProbeResult> = Arc::default();
        let (p, s2, ctx2) = (p.clone(), slot.clone(), ctx.clone());
        let value = SecretString::new(self.value.trim());
        model.rt.spawn(async move {
            let r = probe::probe_key(&p, &value).await;
            *s2.lock().unwrap() = Some(r);
            ctx2.request_repaint();
        });
        self.testing = Some((self.edit, slot));
    }

    fn start_save(&mut self, ctx: &egui::Context, model: &Model) {
        self.error.clear();
        let (save, scope) = (self.request(), self.scope());
        // Move the buffer into a zeroizing SecretString; it comes back only
        // if the save fails.
        let value = SecretString::new(std::mem::take(&mut self.value));
        self.forget(ctx);
        let slot: Slot<SaveResult> = Arc::default();
        let (s2, ctx2, m) = (slot.clone(), ctx.clone(), model.clone());
        model.rt.spawn(async move {
            let out = match save.run(m.core(), value.clone(), scope).await {
                Ok(()) => {
                    m.notify(Notice::Info("Saved".into()));
                    Ok(())
                }
                Err(e) => Err((format!("{e:#}"), Some(value))),
            };
            *s2.lock().unwrap() = Some(out);
            ctx2.request_repaint();
        });
        self.saving = Some(slot);
    }

    /// True when a test is asked for.
    fn body(
        &mut self,
        ui: &mut egui::Ui,
        view: &VaultView,
        nodes: &[NodeName],
        opened: bool,
    ) -> bool {
        match &self.mode {
            Mode::Label(k) => {
                key_head(ui, k);
                Field::new("Label")
                    .error(self.label_error())
                    .focus(opened)
                    .text(ui, &mut self.label);
                return false;
            }
            Mode::Rotate(k) => {
                key_head(ui, k);
                return self.value_field(ui, view, opened);
            }
            Mode::Add => {}
        }
        let mut kind = self.kind;
        Field::new("Kind")
            .help(match kind {
                Kind::Provider => "",
                Kind::Env => "A token for a tool or MCP server, not a model provider.",
                Kind::Kiro => "A Kiro sign-in or a kiro-cli API key.",
            })
            .segments(
                ui,
                &mut kind,
                &[
                    (Kind::Provider, "Provider key".to_string()),
                    (Kind::Env, "Env var".into()),
                    (
                        Kind::Kiro,
                        icons::label(provider_logo(kiro::PROVIDER), "Kiro"),
                    ),
                ],
            );
        if kind != self.kind {
            self.set_kind(kind);
        }
        if self.kind == Kind::Provider {
            let options: Vec<(String, &str)> = view
                .providers
                .iter()
                .map(|p| (p.id.clone(), p.name.as_str()))
                .collect();
            let mut id = self.provider.clone();
            let out = Field::new("Provider")
                .hint("Choose a provider")
                .fallback(self.provider.clone())
                .select(ui, &mut id, &options);
            if out.changed()
                && let Some(p) = view.providers.iter().find(|p| p.id == id)
            {
                self.pick_provider(p);
            }
        }
        if self.kind == Kind::Kiro {
            let mut api = self.kiro_api;
            Field::new("Credential").segments(
                ui,
                &mut api,
                &[(false, "Sign-in (JSON)"), (true, "API key")],
            );
            if api != self.kiro_api {
                self.set_kiro_api(api);
            }
        }
        let (kiro, label_error) = (self.kind == Kind::Kiro, self.label_error());
        let env_hint = if self.kind == Kind::Env {
            "GITHUB_TOKEN"
        } else {
            "ANTHROPIC_API_KEY"
        };
        field::row(ui, 220.0, 2, |ui, i| {
            if i == 0 && kiro {
                Field::new("Env var").mono().read_only(ui, &self.env);
            } else if i == 0 {
                let out = Field::new("Env var")
                    .mono()
                    .hint(env_hint)
                    .text(ui, &mut self.env);
                if out.changed() {
                    self.env_touched = true;
                    self.edit += 1;
                }
            } else {
                let out = Field::new("Label")
                    .optional()
                    .error(label_error.clone())
                    .text(ui, &mut self.label);
                self.label_touched |= out.changed();
            }
        });
        let test = self.value_field(ui, view, false);
        if let Some(k) = self.replaces(view) {
            kit::inset(ui, |ui| {
                let p = theme::palette(ui.ctx());
                let ago = fmt::ago(kls_store::now_ms(), k.created_at);
                ui.label(
                    field::weight(
                        icons::label(icons::WARNING, &format!("Replaces the key added {ago}")),
                        600.0,
                    )
                    .color(p.amber),
                );
                help_line(
                    ui,
                    "The old value cannot be restored. To keep it for a while, rotate that key instead.",
                    p.muted,
                );
            });
        }
        Field::new("Expires").select(
            ui,
            &mut self.days,
            &[
                (0i64, "Never"),
                (1, "1 day"),
                (7, "7 days"),
                (30, "30 days"),
                (90, "90 days"),
                (365, "365 days"),
            ],
        );
        node_field(ui, &mut self.nodes, nodes);
        test
    }

    /// The key or sign-in with its Test button. True when it was clicked.
    fn value_field(&mut self, ui: &mut egui::Ui, view: &VaultView, focus: bool) -> bool {
        let p = theme::palette(ui.ctx());
        let mut test = false;
        let busy = self.testing.is_some();
        let some = !self.value.trim().is_empty();
        if self.is_login() {
            let rule = if some {
                kiro::login_rule(&self.value)
            } else {
                String::new()
            };
            let mut reveal = self.reveal;
            let out = Field::new("Kiro sign-in")
                .mono()
                .masked(!self.reveal)
                .hint("Paste the sign-in, or drop the file on the window")
                .help(format!(
                    "Sealed when you save and never shown again. Get one with {}.",
                    kiro::LOGIN_HINT
                ))
                .error(rule)
                .limit(Limit::Bytes(kiro::MAX_LOGIN_BYTES))
                .focus(focus)
                .area_with(ui, &mut self.value, 4, |ui, _| {
                    let word = if reveal { "Hide" } else { "Show" };
                    if kit::link(ui, word, p.text).clicked() {
                        reveal = !reveal;
                    }
                    if some && kit::link(ui, "Test", p.text).clicked() {
                        test = true;
                    }
                });
            self.reveal = reveal;
            self.note_value(&out);
            if some {
                ui.scope(|ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    if let Some(r) = self.result() {
                        let (icon, text, c) = typed_words(&p, r, true);
                        help_line(ui, &icons::label(icon, &text), c);
                    }
                    kiro_status(ui, &self.value);
                });
            }
            let path = &mut self.kiro_path;
            let open = beside(ui, "Open", true, |ui| {
                Field::new("Or open a file")
                    .mono()
                    .icon(icons::FILE_TEXT)
                    .hint("/path/to/kiro-signin.json")
                    .text(ui, path);
            });
            let path = self.kiro_path.trim();
            if open && !path.is_empty() {
                self.open_file(path.into());
            }
            return test;
        }
        let pr = view.providers.iter().find(|p| p.id == self.provider);
        let testable = pr.is_some_and(|p| probe::target(p).is_some());
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            let mut out = None;
            let (value, can) = (&mut self.value, some && testable && !busy);
            test = beside(ui, "Test", can, |ui| {
                out = Some(
                    Field::new("Key")
                        .hint("Paste the key")
                        .focus(focus)
                        .secret(ui, value),
                );
            });
            if let Some(out) = out {
                self.note_value(&out);
            }
            if busy {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(13.0));
                    help_line(ui, "Testing", p.muted);
                });
            } else if let Some(r) = self.result() {
                let (icon, text, c) = typed_words(&p, r, false);
                help_line(ui, &icons::label(icon, &text), c);
            }
            let tests = if testable {
                "Testing is optional."
            } else if pr.is_some() {
                "To test keys here, set a test address on the provider."
            } else if self.provider == v::ENV_PROVIDER {
                "An env var cannot be tested."
            } else {
                ""
            };
            help_line(
                ui,
                &format!("Sealed when you save and never shown again. {tests}"),
                p.muted,
            );
        });
        test
    }

    fn note_value(&mut self, out: &field::Out) {
        if out.changed() {
            self.edit += 1;
            self.source = "paste";
        }
        if !self.boxes.contains(&out.id) {
            self.boxes.push(out.id);
        }
    }
}

/// A field with a button at the right of its box. True when clicked.
fn beside(ui: &mut egui::Ui, text: &str, on: bool, field: impl FnOnce(&mut egui::Ui)) -> bool {
    const W: f32 = 72.0;
    let p = theme::palette(ui.ctx());
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let w = (ui.available_width() - W - 8.0).max(60.0);
        let box_end = ui
            .allocate_ui_with_layout(vec2(w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(w);
                field(ui)
            })
            .response
            .rect
            .right_bottom();
        // The field has no help line, so its box ends where it does.
        let size = vec2(W, field::HEIGHT);
        let at = egui::Rect::from_min_size(box_end + vec2(8.0, -field::HEIGHT), size);
        let c = if on { p.text } else { p.muted };
        let b = egui::Button::new(RichText::new(text).size(14.0).color(c))
            .fill(egui::Color32::TRANSPARENT)
            .stroke(egui::Stroke::new(1.0, p.line_strong()))
            .min_size(size);
        ui.add_enabled_ui(on, |ui| ui.put(at, b).clicked()).inner
    })
    .inner
}

/// A test of the typed value, with the provider's reason.
fn typed_words(
    p: &theme::Palette,
    r: &ProbeResult,
    login: bool,
) -> (&'static str, String, egui::Color32) {
    if login && r.state == ProbeState::Skipped {
        return (
            icons::CHECK_CIRCLE,
            "Well formed. Test it at AWS once it is saved.".into(),
            p.green,
        );
    }
    let (icon, mut text, c) = test_words(p, r);
    if !r.detail.is_empty() {
        text = format!("{text}: {}", r.detail);
    }
    (icon, text, c)
}

/// What a typed Kiro sign-in is: its region, kind and registration expiry.
/// Never a token. Nothing while it breaks a rule (the field says which).
fn kiro_status(ui: &mut egui::Ui, raw: &str) {
    let p = theme::palette(ui.ctx());
    let now = kls_store::now_ms();
    let Ok((_, s)) = kiro::parse_login(raw, now) else {
        return;
    };
    ui.horizontal_wrapped(|ui| {
        kit::chip(ui, &icons::label(icons::CHECK, "Sign-in"), p.green);
        kit::chip(ui, &icons::label(icons::GLOBE, &s.region), p.muted);
        let kind = if s.identity_center {
            "Identity Center"
        } else {
            "Builder ID"
        };
        kit::chip(ui, &icons::label(icons::USER, kind), p.muted);
        if let Some(e) = s.registration_expires_at {
            let day = fmt::when(e).get(..10).unwrap_or("?").to_string();
            let c = if e - now < v::EXPIRING_MS {
                p.amber
            } else {
                p.muted
            };
            kit::chip(
                ui,
                &icons::label(icons::CLOCK, &format!("Registered until {day}")),
                c,
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOGIN: &str = r#"{"refresh_token":"r-0123456789","client_id":"c",
        "client_secret":"s-0123456789","region":"eu-central-1"}"#;

    fn view() -> VaultView {
        VaultView {
            providers: ["anthropic", "openai"]
                .map(|id| Provider {
                    id: id.into(),
                    name: id.into(),
                    env: format!("{}_API_KEY", id.to_uppercase()),
                    ..Default::default()
                })
                .to_vec(),
            secrets: vec![
                SecretMeta {
                    id: "k1".into(),
                    provider: "anthropic".into(),
                    env: "ANTHROPIC_API_KEY".into(),
                    label: "mine".into(),
                    ..Default::default()
                },
                SecretMeta {
                    id: "k2".into(),
                    provider: "env".into(),
                    env: "GITHUB_TOKEN".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn each_kind_asks_for_the_same_save_as_before() {
        let v = view();
        let mut f = KeyForm::add("");
        assert_eq!(f.missing(), Some("Choose a provider."));
        f.pick_provider(&v.providers[1]);
        assert_eq!(f.missing(), Some("Paste the key."));
        f.value = "sk-1".into();
        assert_eq!(f.missing(), None);
        assert_eq!(
            f.request(),
            Save::Provider {
                provider: "openai".into(),
                env: "OPENAI_API_KEY".into(),
                label: "openai-prod".into()
            }
        );
        assert_eq!(f.scope(), None, "nothing set, nothing written");
        (f.days, f.nodes) = (7, vec!["n1".into()]);
        assert_eq!(f.scope(), Some((7, vec!["n1".into()])));

        f.set_kind(Kind::Env);
        assert_eq!(f.missing(), Some("Name the variable."));
        f.env = "github_token".into();
        assert_eq!(
            f.request(),
            Save::Env {
                env: "github_token".into(),
                label: String::new()
            }
        );
        assert_eq!(f.replaces(&v).unwrap().id, "k2", "stored in upper case");

        f.set_kind(Kind::Kiro);
        assert_eq!(f.missing(), Some("Fix the sign-in."));
        f.value = LOGIN.into();
        assert_eq!(f.missing(), None);
        assert_eq!(
            f.request(),
            Save::KiroLogin {
                label: "kiro-signin".into(),
                source: "paste"
            }
        );
        f.set_kiro_api(true);
        assert_eq!(
            f.request(),
            Save::KiroApi {
                label: "kiro-cli".into()
            }
        );
    }

    #[test]
    fn another_provider_keeps_an_edited_label() {
        let v = view();
        let mut f = KeyForm::add("");
        f.pick_provider(&v.providers[0]);
        assert_eq!(f.label, "anthropic-prod");
        (f.label, f.label_touched) = ("team".into(), true);
        f.pick_provider(&v.providers[1]);
        assert_eq!(
            (f.label.as_str(), f.env.as_str()),
            ("team", "OPENAI_API_KEY")
        );
        f.set_kind(Kind::Kiro);
        assert_eq!(f.label, "team");
    }

    #[test]
    fn rotate_and_label_touch_only_their_key() {
        let v = view();
        let f = KeyForm::label(v.secrets[0].clone());
        assert_eq!(f.missing(), None);
        assert_eq!(
            f.request(),
            Save::Label {
                id: "k1".into(),
                label: "mine".into()
            },
            "open and save sends the stored label"
        );
        let mut f = KeyForm::rotate(v.secrets[0].clone());
        assert_eq!(f.missing(), Some("Paste the key."));
        f.value = "sk-2".into();
        assert_eq!(f.request(), Save::Rotate { id: "k1".into() });
        assert_eq!(f.scope(), None);
        assert!(f.replaces(&v).is_none());
    }

    #[test]
    fn the_footer_says_what_a_replaced_key_keeps() {
        let v = view();
        let mut f = KeyForm::add("");
        f.pick_provider(&v.providers[0]);
        f.value = "sk-1".into();
        assert!(f.says(&v, &[]).contains("keeps its expiry and nodes"));
        f.days = 30;
        assert_eq!(f.says(&v, &[]), "Granted to every node");
    }

    #[test]
    fn a_test_of_another_value_of_the_same_length_is_dropped() {
        let mut f = KeyForm::add("openai");
        f.value = "aaaa".into();
        f.tested = Some((f.edit, ProbeResult::default()));
        assert!(f.result().is_some());
        (f.value, f.edit) = ("bbbb".into(), f.edit + 1);
        assert!(f.result().is_none());
    }

    #[test]
    fn a_failed_save_gives_the_typed_value_back() {
        let mut f = KeyForm::add("openai");
        let failed: SaveResult = Err(("no".into(), Some(SecretString::new("sk-typed"))));
        f.saving = Some(Arc::new(std::sync::Mutex::new(Some(failed))));
        assert!(!f.settle());
        assert_eq!((f.value.as_str(), f.error.as_str()), ("sk-typed", "no"));
        assert!(f.saving.is_none());
    }

    #[test]
    fn kiro_status_renders_a_good_and_a_bad_sign_in() {
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            kiro_status(ui, LOGIN);
            kiro_status(ui, "{}");
        });
        out.textures_delta.clear();
        assert!(kiro::login_rule(LOGIN).is_empty());
        assert!(!kiro::login_rule("{}").is_empty());
    }
}
