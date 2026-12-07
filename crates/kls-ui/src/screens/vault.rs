//! Provider Vault screen. Owner: governance workstream.
//!
//! Keys in one table with the chosen key's facts and actions beside it, the
//! providers below; then the grant log, MCP bindings, connector secrets and
//! the vault activity log. A key test is an indicator only: saving never
//! waits for it and is never refused because of it.

mod access;
mod connector;
mod key;
mod lineage;
mod mcp;
mod provider;
mod table;

use crate::fmt;
use crate::icons;
use crate::kit;
use crate::kit::dialog::{self, Act};
use crate::kit::field::{Field, help_line, weight};
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::theme;
use access::{AccessForm, NodeName, expires, node_name, nodes_of};
use connector::ConnectorForm;
use egui::{Align, Layout, RichText, vec2};
use key::KeyForm;
use kls_core::gateway::McpBinding;
use kls_core::vault::{
    self as v, ProbeResult, ProbeState, Provider, SecretMeta, SecretString, VaultActivity,
    VaultView, connectors, probe,
};
use lineage::History;
use mcp::McpTab;
use provider::ProviderForm;
use std::sync::{Arc, Mutex};
use table::{Col, Pick};

pub const READY: bool = true;

const DAY_MS: i64 = 86_400_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Keys,
    Grants,
    Mcp,
    Connectors,
    Activity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Filter {
    #[default]
    All,
    Changes,
    Denied,
}

/// A one-shot background result the window polls each frame.
type Slot<T> = Arc<Mutex<Option<T>>>;
/// A save's outcome: on failure the reason and the typed value back.
type SaveResult = Result<(), (String, Option<SecretString>)>;

/// Something about to be taken away, and what to call it.
#[derive(Clone, Debug, PartialEq)]
enum Confirm {
    Secret(SecretMeta),
    /// A provider and how many keys it leaves behind.
    Provider(Provider, usize),
    Connector(connectors::Connector),
    /// A grant's id and its providers.
    Grant(String, String),
    Unbind(McpBinding),
}

impl Confirm {
    /// Icon, title, verb and what is lost.
    fn words(&self) -> (&'static str, String, &'static str, String) {
        match self {
            Confirm::Secret(k) => (
                icons::TRASH,
                format!("Delete {}?", key_title(k)),
                "Delete key",
                format!(
                    "{} is removed from the vault with its history. It cannot be restored. A copy already sent to a node is not recalled.",
                    k.env
                ),
            ),
            Confirm::Provider(p, n) => (
                icons::TRASH,
                format!("Delete {}?", p.name),
                "Delete provider",
                match n {
                    0 => "Its settings are removed.".into(),
                    1 => "Its settings are removed. Its key stays in the vault.".into(),
                    n => format!("Its settings are removed. Its {n} keys stay in the vault."),
                },
            ),
            Confirm::Connector(c) => (
                icons::PROHIBIT,
                format!("Revoke {}?", connector_title(c)),
                "Revoke connector",
                if c.used_by.is_empty() {
                    "It is removed from the vault. What uses it stops working.".into()
                } else {
                    format!(
                        "It is removed from the vault. What uses it stops working: {}.",
                        c.used_by.join(", ")
                    )
                },
            ),
            Confirm::Grant(_, providers) => (
                icons::PROHIBIT,
                "Revoke this grant?".into(),
                "Revoke grant",
                format!(
                    "The grant for {providers} is marked revoked. A key already sent to a node is not recalled: rotate it to cut it off."
                ),
            ),
            Confirm::Unbind(b) => (
                icons::LINK,
                format!("Unbind {}:{}?", b.server, b.key),
                "Unbind",
                format!(
                    "New sessions no longer get {} for this server. The secret stays in the vault.",
                    b.secret
                ),
            ),
        }
    }

    async fn run(self, core: &kls_core::Core) -> anyhow::Result<Option<Notice>> {
        let mut said = None;
        match self {
            Confirm::Secret(k) => {
                v::delete_secret(core, &k.id).await?;
            }
            Confirm::Provider(p, _) => {
                v::delete_provider(core, &p.id).await?;
            }
            Confirm::Connector(c) => {
                connectors::revoke(core, &c.meta.id).await?;
            }
            Confirm::Grant(id, _) => {
                v::revoke_grant(core, &id).await?;
                said = Some(Notice::Info("Grant revoked".into()));
            }
            Confirm::Unbind(b) => {
                kls_core::sessions::start::mcp_unbind(core, &b.server, &b.key, &mcp::origin())
                    .await?;
                said = Some(Notice::Info("Unbound".into()));
            }
        }
        Ok(said)
    }
}

pub struct Screen {
    data: Loader<VaultView>,
    tab: Tab,
    filter: Filter,
    /// The key shown beside the table, and whether to scroll to it.
    chosen: Option<String>,
    scroll: bool,
    /// Key ids as listed. Kept while a test runs, so rows do not jump.
    order: Vec<String>,
    key_form: Option<KeyForm>,
    provider_form: Option<ProviderForm>,
    confirm: Option<Confirm>,
    access: Option<AccessForm>,
    history: Option<History>,
    /// MCP secret bindings (#26).
    mcp: McpTab,
    /// Connector secrets and what opened each.
    connectors: Loader<Vec<connectors::Connector>>,
    connector_form: Option<ConnectorForm>,
}

/// The provider's mark (a Phosphor glyph from the embedded font).
pub fn provider_logo(id: &str) -> &'static str {
    match id {
        "openai" => "\u{E7D2}",            // open-ai-logo
        "google" | "gemini" => "\u{E292}", // google-logo
        "anthropic" => "\u{E0AA}",         // asterisk
        "mistral" => "\u{E5D2}",           // wind
        "openrouter" => "\u{E67C}",        // tree-structure
        "meta" | "llama" => "\u{ED02}",    // meta-logo
        "bedrock" | "aws" => "\u{E96C}",   // amazon-logo
        "azure" => "\u{E1AA}",             // cloud
        "kiro" => "\u{E62A}",              // ghost
        "env" => icons::TERMINAL,
        p if v::is_management_provider(p) => icons::FINGERPRINT,
        _ => icons::PLUGS_CONNECTED,
    }
}

impl Screen {
    pub fn new(model: &Model) -> Self {
        let data = Loader::new(model, &["vault.", "budget.provider"], |core| async move {
            v::vault_view(&core).await
        });
        Self {
            data,
            tab: Tab::default(),
            filter: Filter::default(),
            chosen: None,
            scroll: false,
            order: Vec::new(),
            key_form: None,
            provider_form: None,
            confirm: None,
            access: None,
            history: None,
            mcp: McpTab::new(model),
            connectors: Loader::new(model, &["vault."], |core| async move {
                connectors::list(&core).await
            }),
            connector_form: None,
        }
    }

    /// `activity`, `grants`, `add`, `add:<provider>`, or a key id.
    pub fn focus(&mut self, id: &str) {
        match id {
            "activity" => self.tab = Tab::Activity,
            "grants" => self.tab = Tab::Grants,
            "mcp" => self.tab = Tab::Mcp,
            "connectors" => self.tab = Tab::Connectors,
            "add" => self.key_form = Some(KeyForm::add("")),
            id if id.starts_with("add:") || id.starts_with("key:") => {
                self.tab = Tab::Keys;
                let p = id.split_once(':').map(|(_, p)| p).unwrap_or("");
                self.key_form = Some(KeyForm::add(p));
            }
            id => {
                self.tab = Tab::Keys;
                self.chosen = Some(id.to_string());
                self.scroll = true;
            }
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        let p = theme::palette(ui.ctx());
        self.header(ui, model);
        let view = match self.data.get() {
            None => {
                ui.spinner();
                return;
            }
            Some(Err(e)) => {
                ui.colored_label(p.red, e);
                return;
            }
            Some(Ok(v)) => v,
        };
        egui::ScrollArea::vertical()
            .id_salt("vault_page")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if let Some(w) = &view.vault_warning {
                    help_line(ui, &icons::label(icons::WARNING, w), p.amber);
                    ui.add_space(6.0);
                }
                if let Some(e) = &view.vault_error {
                    help_line(ui, &icons::label(icons::X_CIRCLE, e), p.red);
                    ui.add_space(6.0);
                }
                stats(ui, &view);
                ui.add_space(18.0);
                Field::bare("Vault view").segments(
                    ui,
                    &mut self.tab,
                    &[
                        (Tab::Keys, "Keys"),
                        (Tab::Grants, "Grants"),
                        (Tab::Mcp, "MCP"),
                        (Tab::Connectors, "Connectors"),
                        (Tab::Activity, "Activity"),
                    ],
                );
                ui.add_space(12.0);
                match self.tab {
                    Tab::Keys => self.keys(ui, model, &view),
                    Tab::Grants => {
                        if let Some(c) = grants(ui, &view) {
                            self.confirm = Some(c);
                        }
                    }
                    Tab::Mcp => {
                        if let Some(b) = self.mcp.ui(ui, &view) {
                            self.confirm = Some(Confirm::Unbind(b));
                        }
                    }
                    Tab::Connectors => self.connectors_tab(ui),
                    Tab::Activity => self.activity(ui, &view),
                }
                ui.add_space(16.0);
            });
        let ctx = ui.ctx().clone();
        self.dialogs(&ctx, model, &view);
        // A test under way shows a spinner; repaint until it settles.
        if testing(&view, kls_store::now_ms()) {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
    }

    fn header(&mut self, ui: &mut egui::Ui, model: &Model) {
        // Laid out from the right, so the main action is first.
        kit::page_header(ui, icons::LOCK_SIMPLE, "Vault", |ui| {
            if theme::primary_button(ui, &icons::label(icons::PLUS, "Add key")).clicked() {
                self.key_form = Some(KeyForm::add(""));
            }
            if kit::ghost_button(ui, "Add provider").clicked() {
                self.provider_form = Some(ProviderForm::add());
            }
            if kit::ghost_button(ui, "As code")
                .on_hover_text("Every entry as YAML, never the values")
                .clicked()
            {
                model.act(|m| async move {
                    let yaml = v::entries_as_code(m.core()).await?;
                    let dir = m.core().data_dir().join("exports");
                    std::fs::create_dir_all(&dir)?;
                    let path = dir.join("vault-entries.yaml");
                    std::fs::write(&path, yaml)?;
                    Ok(Some(Notice::Info(format!(
                        "Entries (no values) in {}",
                        path.display()
                    ))))
                });
            }
            if kit::ghost_button(ui, "Run checks")
                .on_hover_text("Each key opens with the master key and matches its fingerprint")
                .clicked()
            {
                model.act(|m| async move {
                    let (ok, bad) = v::verify_all(m.core()).await?;
                    Ok(Some(if bad == 0 {
                        Notice::Info(format!("{ok} keys verified"))
                    } else {
                        Notice::Error(format!("{bad} keys failed the check, {ok} verified"))
                    }))
                });
            }
            if kit::ghost_button(ui, "Test all")
                .on_hover_text("One free request per key, in the background")
                .clicked()
            {
                model.act(|m| async move {
                    let n = probe::test_all(m.core()).await?;
                    Ok(Some(Notice::Info(format!("Tested {n} keys"))))
                });
            }
        });
    }

    fn dialogs(&mut self, ctx: &egui::Context, model: &Model, view: &VaultView) {
        if let Some(f) = &mut self.key_form
            && f.show(ctx, model, view)
        {
            self.key_form = None;
        }
        if let Some(f) = &mut self.provider_form
            && f.show(ctx, model, view)
        {
            self.provider_form = None;
        }
        if let Some(f) = &mut self.access
            && f.show(ctx, model, view)
        {
            self.access = None;
        }
        if let Some(h) = &mut self.history
            && h.show(ctx, model)
        {
            self.history = None;
        }
        if let Some(f) = &mut self.connector_form {
            let held = match self.connectors.get() {
                Some(Ok(l)) => l,
                _ => Vec::new(),
            };
            if f.show(ctx, model, &held) {
                self.connector_form = None;
                self.connectors.reload();
            }
        }
        self.mcp.dialog(ctx, model, view);
        if let Some(c) = &self.confirm {
            let p = theme::palette(ctx);
            let (icon, title, verb, body) = c.words();
            let act = dialog::confirm(ctx, "vault_confirm", icon, &title, verb, |ui| {
                ui.label(RichText::new(body).size(14.0).color(p.text));
            });
            if act != Act::None
                && let Some(c) = self.confirm.take()
                && act == Act::Go
            {
                model.act(move |m| async move { c.run(m.core()).await });
            }
        }
    }

    // ---- keys --------------------------------------------------------------

    fn keys(&mut self, ui: &mut egui::Ui, model: &Model, view: &VaultView) {
        let now = kls_store::now_ms();
        if self.order.is_empty() || !testing(view, now) {
            self.order = listed(view, now);
        }
        let mut rows: Vec<&SecretMeta> = keys_of(view).collect();
        rows.sort_by_key(|k| {
            let at = self.order.iter().position(|id| *id == k.id);
            at.unwrap_or(usize::MAX)
        });
        if rows.is_empty() {
            kit::empty(
                ui,
                icons::KEY,
                "No keys. Nodes use their own configuration.",
            );
        } else {
            let at = rows
                .iter()
                .position(|k| self.chosen.as_ref() == Some(&k.id))
                .unwrap_or(0);
            // Held by id: the row order changes when a test fails.
            self.chosen = Some(rows[at].id.clone());
            let pick = Pick {
                row: Some(at),
                scroll: std::mem::take(&mut self.scroll),
                names: rows.iter().map(|k| key_title(k).to_string()).collect(),
            };
            let nodes = nodes_of(model);
            let mut act = None;
            let split = kit::Split::new(520.0, 340.0, kit::Widths::Second(0.0)).gap(20.0);
            // Beside the card there is room under the keys; stacked, the
            // card stays next to its table.
            let beside = split.widths(ui.available_width()).is_some();
            split.show(ui, |ui, side| {
                if side == 0 {
                    if let Some(i) = key_table(ui, &rows, view, &pick, now) {
                        self.chosen = Some(rows[i].id.clone());
                    }
                    if beside {
                        self.providers(ui, view);
                    }
                } else if let Some(a) = key_card(ui, rows[at], view, &nodes, now) {
                    act = Some(a);
                }
            });
            if let Some(a) = act {
                self.key_act(a, rows[at].clone(), model);
            }
            if beside {
                return;
            }
        }
        self.providers(ui, view);
    }

    fn key_act(&mut self, act: KeyAct, k: SecretMeta, model: &Model) {
        let id = k.id.clone();
        match act {
            KeyAct::Test => model.act(move |m| async move {
                probe::probe_stored(m.core(), &id, "owner").await?;
                Ok(None)
            }),
            KeyAct::Check => model.act(move |m| async move {
                let e = v::verify_secret(m.core(), &id).await?;
                Ok(Some(if e.is_empty() {
                    Notice::Info("Key verified".into())
                } else {
                    Notice::Error(format!("Check failed: {e}"))
                }))
            }),
            KeyAct::ApplyModels => model.act(move |m| async move {
                let added = probe::apply_discovered_models(m.core(), &id).await?;
                Ok(Some(Notice::Info(if added.is_empty() {
                    "Models already listed".into()
                } else {
                    format!("{} models added", added.len())
                })))
            }),
            KeyAct::Access => self.access = Some(AccessForm::new(k)),
            KeyAct::History => self.history = Some(History::new(k, model)),
            KeyAct::Label => self.key_form = Some(KeyForm::label(k)),
            KeyAct::Rotate => self.key_form = Some(KeyForm::rotate(k)),
            KeyAct::Delete => self.confirm = Some(Confirm::Secret(k)),
        }
    }

    fn providers(&mut self, ui: &mut egui::Ui, view: &VaultView) {
        let p = theme::palette(ui.ctx());
        ui.add_space(20.0);
        ui.label(weight("Providers", 600.0).size(15.0).color(p.text));
        ui.add_space(8.0);
        if view.providers.is_empty() {
            kit::empty(ui, icons::PLUGS_CONNECTED, "No providers");
            return;
        }
        let cols = [
            Col("Provider", 190.0, 2.0),
            Col("Keys", 90.0, 1.0),
            Col("Factory work", 130.0, 1.0),
            Col("Key test", 160.0, 1.0),
            Col("", 210.0, 0.0),
        ];
        let size = (view.providers.len(), table::TWO);
        table::show(ui, "vault_providers", &cols, size, None, |ui, i, c| {
            let pr = &view.providers[i];
            let keys = view.secrets.iter().filter(|s| s.provider == pr.id).count();
            match c {
                0 => table::two(
                    ui,
                    weight(icons::label(provider_logo(&pr.id), &pr.name), 600.0).size(14.0),
                    kit::mono(&pr.id, 12.0, p.muted),
                ),
                1 if keys == 0 => {
                    table::say(ui, RichText::new("No key").color(p.muted))
                        .on_hover_text("Nodes use their own configuration");
                }
                1 => {
                    table::say(ui, RichText::new(keys.to_string()));
                }
                2 => {
                    let (icon, word, c) = if pr.factory {
                        (icons::CHECK, "Allowed", p.green)
                    } else {
                        (icons::PROHIBIT, "Off", p.amber)
                    };
                    table::say(ui, RichText::new(icons::label(icon, word)).color(c));
                }
                3 => {
                    let word = if probe::target(pr).is_some() {
                        RichText::new("Ready")
                    } else {
                        RichText::new(icons::label(icons::MINUS, "No test address")).color(p.muted)
                    };
                    table::say(ui, word);
                }
                _ => table::actions(ui, |ui| {
                    if kit::link(ui, "Delete", p.red).clicked() {
                        self.confirm = Some(Confirm::Provider(pr.clone(), keys));
                    }
                    if kit::link(ui, "Edit", p.text).clicked() {
                        self.provider_form = Some(ProviderForm::edit(pr.clone()));
                    }
                    if kit::link(ui, "Add key", p.text).clicked() {
                        self.key_form = Some(KeyForm::add(&pr.id));
                    }
                }),
            }
        });
    }

    // ---- activity ------------------------------------------------------------

    fn activity(&mut self, ui: &mut egui::Ui, view: &VaultView) {
        let p = theme::palette(ui.ctx());
        Field::new("Show").filter(
            ui,
            &mut self.filter,
            &Filter::All,
            &[
                (Filter::All, "All"),
                (Filter::Changes, "Changes"),
                (Filter::Denied, "Denied"),
            ],
        );
        ui.add_space(10.0);
        let rows: Vec<&VaultActivity> = view
            .activity
            .iter()
            .filter(|a| match self.filter {
                Filter::All => true,
                Filter::Changes => a.change,
                Filter::Denied => a.denied,
            })
            .collect();
        if rows.is_empty() {
            kit::empty(ui, icons::SCROLL, "No activity");
            return;
        }
        let cols = [
            Col("When", 180.0, 0.0),
            Col("What", 120.0, 1.0),
            Col("Provider", 140.0, 1.0),
            Col("Result", 200.0, 3.0),
            Col("By", 110.0, 0.5),
        ];
        let size = (rows.len(), table::LINE);
        table::show(ui, "vault_activity", &cols, size, None, |ui, i, c| {
            let a = rows[i];
            let muted = |s: &str| RichText::new(s).color(p.muted);
            match c {
                0 => table::say(ui, muted(&fmt::when(a.at))),
                1 if a.denied => {
                    let t = icons::label(icons::PROHIBIT, &a.what);
                    table::say(ui, RichText::new(t).color(p.red))
                }
                1 if a.change => table::say(ui, RichText::new(&a.what)),
                1 => table::say(ui, muted(&a.what)),
                2 => table::say(ui, RichText::new(&a.provider)),
                3 => table::say(ui, muted(&a.result)),
                _ => table::say(ui, muted(&a.by)),
            };
        });
    }

    // ---- connectors ------------------------------------------------------------

    /// Connector secrets: what Keleustes itself uses to reach a tool. Never
    /// granted to a node; replaced or revoked here.
    fn connectors_tab(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui.ctx());
        ui.horizontal_wrapped(|ui| {
            if kit::ghost_button(ui, &icons::label(icons::PLUS, "Add connector")).clicked() {
                self.connector_form = Some(ConnectorForm::add("slack"));
            }
            let note = "What Keleustes itself uses to reach a tool. Never granted to a node.";
            ui.label(RichText::new(note).size(13.0).color(p.muted));
        });
        ui.add_space(10.0);
        let list = match self.connectors.get() {
            None => {
                ui.spinner();
                return;
            }
            Some(Err(e)) => {
                ui.colored_label(p.red, e);
                return;
            }
            Some(Ok(l)) => l,
        };
        if list.is_empty() {
            kit::empty(ui, icons::PLUGS_CONNECTED, "No connectors");
            return;
        }
        let cols = [
            Col("Connector", 220.0, 1.0),
            Col("Version", 100.0, 0.0),
            Col("Used by", 200.0, 1.0),
            Col("", 160.0, 0.0),
        ];
        let size = (list.len(), table::TWO);
        table::show(ui, "vault_connectors", &cols, size, None, |ui, i, c| {
            let x = &list[i];
            match c {
                0 => table::two(
                    ui,
                    weight(connector_title(x), 600.0).size(14.0),
                    kit::mono(&format!("{} · {}", x.kind_label, x.name), 12.0, p.muted),
                ),
                1 => {
                    let t = format!("v{}", x.meta.version.max(1));
                    ui.label(kit::mono(&t, 12.5, p.text));
                }
                2 if x.used_by.is_empty() => {
                    table::say(ui, RichText::new("Nothing").color(p.muted));
                }
                2 => {
                    table::say(ui, RichText::new(x.used_by.join(", ")));
                }
                _ => table::actions(ui, |ui| {
                    if kit::link(ui, "Revoke", p.red).clicked() {
                        self.confirm = Some(Confirm::Connector(x.clone()));
                    }
                    if kit::link(ui, "Replace", p.text).clicked() {
                        self.connector_form = Some(ConnectorForm::replace(x.clone()));
                    }
                }),
            }
        });
    }
}

// ---- names and states ----------------------------------------------------------

/// Every secret that is a key: connectors have their own tab.
fn keys_of(view: &VaultView) -> impl Iterator<Item = &SecretMeta> {
    view.secrets
        .iter()
        .filter(|s| connectors::kind_of(&s.provider).is_none())
}

fn testing(view: &VaultView, now: i64) -> bool {
    view.secrets
        .iter()
        .any(|s| probe::effective(s, now).state == ProbeState::Testing)
}

/// The ids of the keys, those that need attention first.
fn listed(view: &VaultView, now: i64) -> Vec<String> {
    let mut keys: Vec<&SecretMeta> = keys_of(view).collect();
    keys.sort_by_key(|k| {
        let state = probe::effective(k, now).state;
        let life = v::lifetime(k, now);
        if !k.verify_error.is_empty()
            || life == v::Lifetime::Expired
            || matches!(state, ProbeState::Refused | ProbeState::Unreachable)
        {
            0
        } else if life == v::Lifetime::Expiring {
            1
        } else {
            2
        }
    });
    keys.iter().map(|k| k.id.clone()).collect()
}

fn key_title(k: &SecretMeta) -> &str {
    if k.label.is_empty() { &k.env } else { &k.label }
}

fn connector_title(c: &connectors::Connector) -> &str {
    if c.meta.label.is_empty() {
        &c.name
    } else {
        &c.meta.label
    }
}

/// A provider's name; a key may outlive its provider.
fn provider_name(id: &str, view: &VaultView) -> String {
    match view.providers.iter().find(|p| p.id == id) {
        Some(p) => p.name.clone(),
        None if id == v::ENV_PROVIDER => "Env var".into(),
        None => format!("{id} (not set up)"),
    }
}

/// A bold name over a small mono line: whose dialog this is.
fn name_head(ui: &mut egui::Ui, name: &str, mono: &str) {
    let p = theme::palette(ui.ctx());
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.label(weight(name, 600.0).size(14.0).color(p.text));
        ui.label(kit::mono(mono, 12.0, p.muted));
    });
}

fn key_head(ui: &mut egui::Ui, k: &SecretMeta) {
    name_head(ui, key_title(k), &k.env);
}

/// A test result in words: accepted N ms / refused HTTP N / unreachable.
fn test_words(p: &theme::Palette, r: &ProbeResult) -> (&'static str, String, egui::Color32) {
    let http = |word: &str| match r.status {
        Some(s) => format!("{word} · HTTP {s}"),
        None => word.to_string(),
    };
    match r.state {
        ProbeState::Untested => (icons::CIRCLE, "Untested".into(), p.muted),
        ProbeState::Testing => (icons::CIRCLE_NOTCH, "Testing".into(), p.cyan),
        ProbeState::Accepted => (
            icons::CHECK_CIRCLE,
            match r.ms {
                Some(ms) => format!("Accepted · {ms} ms"),
                None => "Accepted".into(),
            },
            p.green,
        ),
        ProbeState::Refused => (icons::X_CIRCLE, http("Refused"), p.red),
        ProbeState::Unreachable => (icons::WARNING, http("Unreachable"), p.amber),
        ProbeState::Skipped => (icons::MINUS, "Not testable".into(), p.muted),
    }
}

/// The stat tiles: keys, accepted, refused or unreachable, expiring,
/// verified.
fn stats(ui: &mut egui::Ui, view: &VaultView) {
    let p = theme::palette(ui.ctx());
    let now = kls_store::now_ms();
    let count = |f: &dyn Fn(&SecretMeta) -> bool| view.secrets.iter().filter(|s| f(s)).count();
    let state = |s: &SecretMeta| probe::effective(s, now).state;
    let accepted = count(&|s| state(s) == ProbeState::Accepted);
    let bad = count(&|s| matches!(state(s), ProbeState::Refused | ProbeState::Unreachable));
    let verified = count(&|s| s.verified_at.is_some() && s.verify_error.is_empty());
    let failed = count(&|s| !s.verify_error.is_empty());
    let expiring = count(&|s| v::lifetime(s, now) == v::Lifetime::Expiring);
    let expired = count(&|s| v::lifetime(s, now) == v::Lifetime::Expired);
    let last = view.secrets.iter().filter_map(|s| s.verified_at).max();
    let (keys, all) = (keys_of(view).count(), view.secrets.len());
    let mut checked = match last {
        Some(t) => format!("checked {}", fmt::ago(now, t)),
        None => "not checked".into(),
    };
    if all > keys {
        checked.push_str(" + connectors");
    }
    let tiles: [(&str, &str, String, String, Option<egui::Color32>); 5] = [
        (
            icons::KEY,
            "Keys",
            keys.to_string(),
            format!("{} providers", view.providers.len()),
            None,
        ),
        (
            icons::CHECK_CIRCLE,
            "Accepted",
            accepted.to_string(),
            "last test".into(),
            (accepted > 0).then_some(p.green),
        ),
        (
            icons::WARNING_CIRCLE,
            "Refused",
            bad.to_string(),
            "refused or unreachable".into(),
            (bad > 0).then_some(p.red),
        ),
        (
            icons::CLOCK,
            "Expiring",
            expiring.to_string(),
            format!("14 days · {expired} expired"),
            (expired > 0)
                .then_some(p.red)
                .or((expiring > 0).then_some(p.amber)),
        ),
        (
            icons::SHIELD_CHECK,
            "Verified",
            format!("{verified} / {all}"),
            checked,
            (failed > 0).then_some(p.red),
        ),
    ];
    kit::Grid::new(170.0).show(ui, tiles.len(), |ui, i, w| {
        let (icon, label, value, note, color) = &tiles[i];
        kit::kpi_tile(ui, w, icon, label, value, Some(note), *color);
    });
}

// ---- the keys table and the chosen key -----------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyAct {
    Test,
    Check,
    Label,
    Rotate,
    Delete,
    Access,
    History,
    ApplyModels,
}

fn life_color(p: &theme::Palette, k: &SecretMeta, now: i64) -> egui::Color32 {
    match v::lifetime(k, now) {
        v::Lifetime::Expired => p.red,
        v::Lifetime::Expiring => p.amber,
        v::Lifetime::Serving => p.text,
    }
}

fn key_table(
    ui: &mut egui::Ui,
    rows: &[&SecretMeta],
    view: &VaultView,
    pick: &Pick,
    now: i64,
) -> Option<usize> {
    let p = theme::palette(ui.ctx());
    let cols = [
        Col("Key", 190.0, 2.0),
        Col("Provider", 150.0, 1.0),
        Col("Last test", 180.0, 1.0),
        Col("Expires", 110.0, 0.3),
    ];
    let size = (rows.len(), table::TWO);
    table::show(ui, "vault_keys", &cols, size, Some(pick), |ui, i, c| {
        let k = rows[i];
        match c {
            0 => {
                let sub = if k.verify_error.is_empty() {
                    kit::mono(&k.env, 12.0, p.muted)
                } else {
                    let t = icons::label(icons::SHIELD_WARNING, "Check failed");
                    RichText::new(t).size(12.0).color(p.red)
                };
                table::two(ui, weight(key_title(k), 600.0).size(14.0), sub);
            }
            1 => {
                let name = provider_name(&k.provider, view);
                table::say(
                    ui,
                    RichText::new(icons::label(provider_logo(&k.provider), &name)),
                );
            }
            2 => {
                let (icon, text, c) = test_words(&p, &probe::effective(k, now));
                table::say(ui, RichText::new(icons::label(icon, &text)).color(c));
            }
            _ => {
                let text = expires(k.expires_at, now);
                table::say(ui, RichText::new(text).color(life_color(&p, k, now)));
            }
        }
    })
}

/// What needs attention on a key: icon, colour, headline and what to do.
fn alerts(
    p: &theme::Palette,
    k: &SecretMeta,
    now: i64,
) -> Vec<(&'static str, egui::Color32, String, String)> {
    let mut out = Vec::new();
    if !k.verify_error.is_empty() {
        out.push((
            icons::SHIELD_WARNING,
            p.red,
            "The last check failed".into(),
            k.verify_error.clone(),
        ));
    }
    let t = probe::effective(k, now);
    let why = |what: &str| {
        if t.detail.is_empty() {
            what.to_string()
        } else {
            format!("{}\n{what}", t.detail)
        }
    };
    match t.state {
        ProbeState::Refused => out.push((
            icons::X_CIRCLE,
            p.red,
            "The provider refused this key".into(),
            why("Rotate it with a new value, or test it again."),
        )),
        ProbeState::Unreachable => out.push((
            icons::WARNING,
            p.amber,
            "The provider could not be reached".into(),
            why("The key may still work. Test it again."),
        )),
        _ => {}
    }
    match v::lifetime(k, now) {
        v::Lifetime::Expired => out.push((
            icons::CLOCK,
            p.red,
            "This key expired".into(),
            "It is refused when a node asks for it. The value is kept, so you can extend it."
                .into(),
        )),
        v::Lifetime::Expiring => out.push((
            icons::CLOCK,
            p.amber,
            format!("Expires {}", expires(k.expires_at, now).to_lowercase()),
            "After that it is refused when a node asks for it. The value is kept, so you can extend it."
                .into(),
        )),
        v::Lifetime::Serving => {}
    }
    out
}

/// What the card lists, in order.
fn facts(k: &SecretMeta, nodes: &[NodeName], now: i64) -> Vec<(&'static str, String)> {
    let scope = if v::is_management_provider(&k.provider) {
        "Never granted".into()
    } else if k.nodes.is_empty() {
        "Every node".into()
    } else {
        let names: Vec<String> = k.nodes.iter().map(|id| node_name(id, nodes)).collect();
        names.join(", ")
    };
    let mut out = vec![("Nodes", scope)];
    if let Some(e) = k.expires_at {
        out.push(("Expires", fmt::when(e)));
    }
    let rotate = match k.rotate_every_days {
        0 => "Off".into(),
        1 => "Every day".into(),
        n => format!("Every {n} days"),
    };
    out.push(("Auto-rotate", rotate));
    out.push(("Version", format!("v{}", k.version.max(1))));
    if !k.fingerprint.is_empty() {
        out.push(("Fingerprint", k.fingerprint.clone()));
    }
    out.push(("Added", fmt::when(k.created_at)));
    if let Some(r) = k.rotated_at {
        out.push(("Rotated", format!("{}, {}", fmt::when(r), fmt::ago(now, r))));
    }
    let used = k.last_used_at.map_or("Never".into(), fmt::when);
    out.push(("Last granted", used));
    if let Some(t) = k.tested_at {
        out.push(("Last test", fmt::when(t)));
    }
    out
}

fn fact(ui: &mut egui::Ui, name: &str, value: impl FnOnce(&mut egui::Ui)) {
    let p = theme::palette(ui.ctx());
    ui.add_space(8.0);
    ui.horizontal_top(|ui| {
        ui.label(RichText::new(name).size(13.5).color(p.muted));
        ui.with_layout(Layout::right_to_left(Align::Min), value);
    });
    ui.add_space(8.0);
    kit::hline_full(ui, p.line);
}

/// The chosen key: what needs attention, its facts and its actions.
fn key_card(
    ui: &mut egui::Ui,
    k: &SecretMeta,
    view: &VaultView,
    nodes: &[NodeName],
    now: i64,
) -> Option<KeyAct> {
    let p = theme::palette(ui.ctx());
    let mut act = None;
    kit::glow(ui)
        .inner_margin(egui::Margin::same(20))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 14.0;
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let name = weight(key_title(k), 600.0).size(18.0).color(p.text);
                ui.add(egui::Label::new(name).wrap());
                ui.label(kit::mono(&k.env, 12.0, p.muted));
            });
            for (icon, color, head, what) in alerts(&p, k, now) {
                kit::inset(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(icon).size(16.0).color(color));
                        ui.label(weight(head, 600.0).size(14.0).color(p.text));
                    });
                    help_line(ui, &what, p.muted);
                });
            }
            let busy = probe::effective(k, now).state == ProbeState::Testing;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let w = (ui.available_width() - 8.0) / 2.0;
                let button = |icon: &str, text: &str, fill| {
                    egui::Button::new(weight(icons::label(icon, text), 500.0).color(p.text))
                        .fill(fill)
                        .stroke(egui::Stroke::new(1.0, p.line_strong()))
                        .min_size(vec2(w, 36.0))
                };
                if ui
                    .add(button(icons::ARROWS_CLOCKWISE, "Rotate", p.panel2))
                    .clicked()
                {
                    act = Some(KeyAct::Rotate);
                }
                let (icon, word) = if busy {
                    (icons::CIRCLE_NOTCH, "Testing")
                } else {
                    (icons::PLUGS_CONNECTED, "Test again")
                };
                let clear = egui::Color32::TRANSPARENT;
                if ui.add_enabled(!busy, button(icon, word, clear)).clicked() {
                    act = Some(KeyAct::Test);
                }
            });
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (name, value) in facts(k, nodes, now) {
                    fact(ui, name, |ui| {
                        let text = if matches!(name, "Version" | "Fingerprint") {
                            kit::mono(&value, 12.5, p.text)
                        } else {
                            RichText::new(&value).size(13.5).color(p.text)
                        };
                        ui.add(egui::Label::new(text).wrap());
                    });
                }
                if !k.models.is_empty() {
                    fact(ui, "Models", |ui| {
                        let known = view.providers.iter().any(|x| x.id == k.provider);
                        if known && kit::link(ui, "Add to provider", p.text).clicked() {
                            act = Some(KeyAct::ApplyModels);
                        }
                        let text = format!("{} listed", k.models.len());
                        let some: Vec<&str> = k.models.iter().take(20).map(|m| &**m).collect();
                        ui.label(RichText::new(text).size(13.5).color(p.text))
                            .on_hover_text(some.join(", "));
                    });
                }
                fact(ui, "Check", |ui| {
                    let (icon, text, c) = match k.verified_at {
                        _ if !k.verify_error.is_empty() => {
                            (icons::SHIELD_WARNING, "Failed".to_string(), p.red)
                        }
                        Some(at) => (
                            icons::SHIELD_CHECK,
                            format!("Verified {}", fmt::ago(now, at)),
                            p.green,
                        ),
                        None => (icons::MINUS, "Not checked".into(), p.muted),
                    };
                    ui.label(RichText::new(icons::label(icon, &text)).size(13.5).color(c));
                });
            });
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(18.0, 10.0);
                for (text, a) in [
                    ("Expiry and nodes", KeyAct::Access),
                    ("History", KeyAct::History),
                    ("Run check", KeyAct::Check),
                    ("Edit label", KeyAct::Label),
                    ("Delete", KeyAct::Delete),
                ] {
                    let c = if a == KeyAct::Delete { p.red } else { p.text };
                    // A link moves to the next line whole.
                    let font = egui::FontId::proportional(13.0);
                    let g = ui.painter().layout_no_wrap(text.into(), font, c);
                    if g.size().x > ui.available_size_before_wrap().x {
                        ui.end_row();
                    }
                    if kit::link(ui, text, c).clicked() {
                        act = Some(a);
                    }
                }
            });
        });
    act
}

// ---- grants ----------------------------------------------------------------------

/// The grant log; gives a grant to revoke once that is confirmed.
fn grants(ui: &mut egui::Ui, view: &VaultView) -> Option<Confirm> {
    let p = theme::palette(ui.ctx());
    let now = kls_store::now_ms();
    if view.grants.is_empty() {
        kit::empty(ui, icons::FINGERPRINT, "No grants");
        return None;
    }
    let mut revoke = None;
    let cols = [
        Col("When", 180.0, 0.0),
        Col("Providers", 160.0, 1.0),
        Col("Purpose", 200.0, 2.0),
        Col("State", 120.0, 0.0),
        Col("", 90.0, 0.0),
    ];
    let size = (view.grants.len(), table::LINE);
    table::show(ui, "vault_grants", &cols, size, None, |ui, i, c| {
        let g = &view.grants[i];
        let state = if g.revoked_at.is_some() {
            "revoked"
        } else if g.expires_at <= now {
            "expired"
        } else {
            "live"
        };
        match c {
            0 => {
                table::say(ui, RichText::new(fmt::when(g.created_at)).color(p.muted));
            }
            1 => {
                table::say(ui, RichText::new(g.providers.join(", ")));
            }
            2 => {
                if !g.missing.is_empty() {
                    let t = format!("No key: {}", g.missing.join(", "));
                    let t = icons::label(icons::WARNING, &t);
                    table::say(ui, RichText::new(t).color(p.amber));
                }
                table::say(ui, RichText::new(&g.purpose).color(p.muted));
            }
            3 => {
                let c = kit::status_color(&p, state);
                kit::dot(ui, c);
                let word = match state {
                    "revoked" => "Revoked",
                    "expired" => "Expired",
                    _ => "Live",
                };
                table::say(ui, RichText::new(word).color(c));
            }
            _ => table::actions(ui, |ui| {
                if state == "live" && kit::link(ui, "Revoke", p.red).clicked() {
                    revoke = Some(Confirm::Grant(g.id.clone(), g.providers.join(", ")));
                }
            }),
        }
    });
    revoke
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A core whose vault key is a file in `dir`, never the OS keyring.
    pub async fn core(dir: &std::path::Path) -> kls_core::Core {
        let core = kls_core::Core::open(dir, None).await.unwrap();
        let file = v::backend_named(&core, "file").await.unwrap();
        v::install_vault(&core, file).await.unwrap();
        // A saved key would otherwise be tested at its provider.
        let off = core.store().set_setting(probe::AUTO_TEST_SETTING, "off");
        off.await.unwrap();
        core
    }

    const NOW: i64 = 1_800_000_000_000;

    fn key(id: &str, state: &str, expires_at: Option<i64>) -> SecretMeta {
        SecretMeta {
            id: id.into(),
            provider: "acme".into(),
            env: "ACME_KEY".into(),
            test_state: state.into(),
            expires_at,
            ..Default::default()
        }
    }

    #[test]
    fn keys_that_need_attention_come_first_and_connectors_are_left_out() {
        let mut slack = key("slack", "", None);
        slack.provider = "connector-slack".into();
        let view = VaultView {
            secrets: vec![
                key("fine", "accepted", None),
                key("soon", "accepted", Some(NOW + 6 * DAY_MS)),
                slack,
                key("refused", "refused", None),
                key("expired", "accepted", Some(NOW - 1)),
            ],
            ..Default::default()
        };
        assert_eq!(listed(&view, NOW), ["refused", "expired", "soon", "fine"]);
    }

    #[test]
    fn a_key_says_everything_that_is_wrong_with_it() {
        let p = theme::DARK;
        let heads = |k: &SecretMeta| -> Vec<String> {
            alerts(&p, k, NOW).into_iter().map(|a| a.2).collect()
        };
        assert!(heads(&key("k", "accepted", None)).is_empty());
        assert_eq!(
            heads(&key("k", "unreachable", Some(NOW + 6 * DAY_MS))),
            ["The provider could not be reached", "Expires in 6 days"]
        );
        let mut k = key("k", "refused", Some(NOW - 1));
        k.verify_error = "bad tag".into();
        assert_eq!(
            heads(&k),
            [
                "The last check failed",
                "The provider refused this key",
                "This key expired"
            ]
        );
    }

    #[test]
    fn facts_keep_the_fingerprint_and_last_grant() {
        let mut k = key("k", "", None);
        (k.fingerprint, k.rotate_every_days) = ("abcd".into(), 30);
        let f = facts(&k, &[], NOW);
        let get = |n: &str| f.iter().find(|(k, _)| *k == n).map(|(_, v)| v.as_str());
        assert_eq!(get("Fingerprint"), Some("abcd"));
        assert_eq!(get("Last granted"), Some("Never"));
        assert_eq!(get("Auto-rotate"), Some("Every 30 days"));
        assert_eq!(get("Nodes"), Some("Every node"));
        assert_eq!(get("Version"), Some("v1"));
    }

    #[test]
    fn a_confirm_names_what_is_lost_and_does_only_that() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let dir = tempfile::tempdir().unwrap();
        rt.block_on(async {
            let core = core(dir.path()).await;
            let value = || SecretString::new("sk-test-0123456789");
            let k = v::put_secret(&core, "anthropic", "A_KEY", "a", value())
                .await
                .unwrap();
            v::put_env_secret(&core, "GITHUB_TOKEN", "", value())
                .await
                .unwrap();
            let b = McpBinding {
                server: "github".into(),
                key: "token".into(),
                secret: "GITHUB_TOKEN".into(),
            };
            kls_core::sessions::start::mcp_bind(&core, b.clone(), &mcp::origin())
                .await
                .unwrap();
            let g = v::grant_for(&core, &["anthropic".into()], 60_000)
                .await
                .unwrap()
                .unwrap();

            let c = Confirm::Unbind(b);
            assert!(c.words().3.contains("The secret stays"));
            c.run(&core).await.unwrap();
            let left = kls_core::sessions::start::mcp_bindings(&core)
                .await
                .unwrap();
            assert!(left.is_empty());

            let c = Confirm::Grant(g.grant_id.clone(), "anthropic".into());
            assert!(c.words().3.contains("not recalled"));
            c.run(&core).await.unwrap();
            let view = v::vault_view(&core).await.unwrap();
            assert!(view.grants[0].revoked_at.is_some());
            assert_eq!(view.secrets.len(), 2);

            let c = Confirm::Secret(k);
            assert_eq!(c.words().1, "Delete a?");
            c.run(&core).await.unwrap();
            let view = v::vault_view(&core).await.unwrap();
            assert_eq!(view.secrets.len(), 1);
        });
    }

    #[test]
    fn logos() {
        assert_eq!(provider_logo("kiro"), "\u{E62A}");
        assert_eq!(provider_logo("env"), icons::TERMINAL);
    }
}
