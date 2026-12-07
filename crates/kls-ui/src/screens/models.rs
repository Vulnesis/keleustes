//! Local models screen (docs/local-llm.md): the brokers (link and model
//! server state, GPUs, runtimes, the sandbox), the providers they serve
//! (on/off, belai dispatch, launch profile), a wizard to add one, and a live
//! tail of a broker's logs. Every change goes through
//! `kls_core::llm::providers`, the same code the `keleustes llm` CLI uses.

use crate::fmt;
use crate::icons;
use crate::kit;
use crate::kit::dialog;
use crate::kit::field::{self, Field};
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::theme::{palette, primary_button};
use egui::RichText;
use kls_core::hosts::Origin;
use kls_core::llm::models::{self, ModelCard};
use kls_core::llm::providers::{self, ProviderInput};
use kls_core::llm::rollout;
use kls_core::llm::status::{BrokerCaps, BrokerStatus};
use kls_llm_presets::{LaunchProfile, Runtime};
use kls_store::llm::{BrokerLogLine, LlmProvider};
use std::sync::{Arc, Mutex};

#[path = "models_flow.rs"]
mod flow;
pub use flow::{Step, set_step, step};
#[path = "models_power.rs"]
mod power;

pub const READY: bool = true;

#[derive(Clone)]
struct BrokerView {
    id: String,
    name: String,
    online: bool,
    at: i64,
    status: BrokerStatus,
    caps: BrokerCaps,
}

#[derive(Clone)]
struct Data {
    brokers: Vec<BrokerView>,
    providers: Vec<LlmProvider>,
    runs: Vec<kls_store::llm_runs::ProviderRun>,
    profiles: Vec<LaunchProfile>,
    on_disk: Vec<models::OnDisk>,
    cards: Vec<ModelCard>,
}

/// The name of a stored launch profile.
fn name_in(json: &str) -> Option<String> {
    serde_json::from_str::<LaunchProfile>(json)
        .ok()
        .map(|p| p.name)
}

/// A result an async step fills: nothing yet, a value, or an error to show.
type Slot<T> = Arc<Mutex<Option<Result<T, String>>>>;

/// The model library: fetch a card, preview and confirm a pull, remove a
/// snapshot. Results land in the shared slots the async steps fill.
#[derive(Default)]
struct Library {
    broker: String,
    repo: String,
    revision: String,
    /// The card shown, by `repo@revision`.
    card: Slot<ModelCard>,
    artifact: Option<usize>,
    /// A pull preview: the preview action id and what it would fetch.
    preview: Slot<(String, serde_json::Value)>,
    typed: String,
    /// A removal waiting for its second click: (node, key).
    remove: Option<(String, String)>,
}

#[derive(Default)]
struct Wizard {
    open: bool,
    profile: String,
    broker: String,
    id: String,
    name: String,
    reach: String,
}

pub struct Screen {
    data: Loader<Arc<Data>>,
    logs: Loader<Vec<BrokerLogLine>>,
    log_node: Arc<Mutex<(String, String)>>,
    log_filter: String,
    wizard: Wizard,
    minted: Arc<Mutex<Option<(String, i64)>>>,
    key_once: Arc<Mutex<Option<(String, String)>>>,
    /// What "Install on this machine" reported (Ok text or an error).
    local: Arc<Mutex<Option<Result<String, String>>>>,
    library: Library,
    flow: flow::Flow,
    /// The broker on this machine, if one is installed.
    here: Loader<Option<kls_core::llm::local::Local>>,
    ask: Option<power::Ask>,
}

impl Screen {
    pub fn new(model: &Model) -> Self {
        let data = Loader::new(
            model,
            &["broker.", "llm.", "node.", "host.action"],
            |core| async move {
                providers::ensure_seed_profiles(&core).await?;
                let online = match core.gateway() {
                    Ok(g) => g.online().await,
                    Err(_) => Vec::new(),
                };
                let mut brokers = Vec::new();
                for n in core
                    .store()
                    .nodes()
                    .await?
                    .into_iter()
                    .filter(|n| n.kind == "broker" && n.revoked_at.is_none())
                {
                    let (at, status, caps) =
                        core.broker_status_of(&n.id).await?.unwrap_or_default();
                    brokers.push(BrokerView {
                        online: online.contains(&n.id),
                        id: n.id,
                        name: n.name,
                        at,
                        status,
                        caps,
                    });
                }
                let mut profiles = Vec::new();
                for r in core.store().launch_profiles("").await? {
                    if let Ok(p) = serde_json::from_str::<LaunchProfile>(&r.profile_json) {
                        profiles.push(p);
                    }
                }
                let (on_disk, _) = models::library(&core).await?;
                Ok(Arc::new(Data {
                    brokers,
                    providers: core.store().llm_providers().await?,
                    runs: core.store().provider_runs().await?,
                    profiles,
                    on_disk,
                    cards: models::cards(&core).await?,
                }))
            },
        );
        let log_node: Arc<Mutex<(String, String)>> = Arc::default();
        let ln = log_node.clone();
        let logs = Loader::new(model, &["broker."], move |core| {
            let (node, source) = ln.lock().unwrap().clone();
            async move {
                if node.is_empty() {
                    return Ok(Vec::new());
                }
                let mut l = core
                    .store()
                    .broker_log_tail(&node, &source, "", 300)
                    .await?;
                l.reverse();
                Ok(l)
            }
        });
        Self {
            data,
            logs,
            log_node,
            log_filter: String::new(),
            wizard: Wizard {
                reach: "auto".into(),
                ..Default::default()
            },
            minted: Arc::default(),
            key_once: Arc::default(),
            local: Arc::default(),
            library: Library::default(),
            flow: flow::Flow::default(),
            here: Loader::new(model, &["node.", "host.action.finished"], |_| power::here()),
            ask: None,
        }
    }

    pub fn focus(&mut self, id: &str) {
        self.log_node.lock().unwrap().0 = id.to_string();
        self.logs.reload();
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        let data = match self.data.get() {
            Some(Ok(d)) => Some(d),
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
                return;
            }
            None => None,
        };
        let (add_provider, add_broker) = self.flow_header(ui, data.as_deref());
        if add_provider {
            self.wizard.open = true;
        }
        if add_broker {
            let minted = self.minted.clone();
            model.act(move |m| async move {
                let t = m
                    .hub
                    .mint_token_kind("broker", 30 * 60_000, "owner", "broker")
                    .await?;
                *minted.lock().unwrap() = Some((t.token, t.expires_at));
                Ok(None)
            });
        }
        let Some(data) = data else {
            ui.spinner();
            return;
        };
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // A broker token or a provider key shown once stays in view
                // on every step until it is dismissed.
                if flow::step(ui.ctx()) != flow::Step::Machines {
                    self.minted_panel(ui, model, &data);
                }
                if flow::step(ui.ctx()) != flow::Step::Routing {
                    self.key_panel(ui);
                }
                self.flow_ui(ui, model, &data);
            });
        self.power_dialog(ui.ctx(), model);
    }

    fn minted_panel(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data) {
        let Some((token, exp)) = self.minted.lock().unwrap().clone() else {
            return;
        };
        let p = palette(ui.ctx());
        let mut done = false;
        kit::section(
            ui,
            icons::KEY,
            "Add broker",
            true,
            |ui| done = kit::ghost_button(ui, "Done").clicked(),
            |ui| {
                ui.label("On the GPU host, install kls-broker (`install.sh --broker`, or Homebrew with keleustes), then paste this token into `kls-broker join` and install its service.");
                let cmd = format!("echo {token} | kls-broker join && kls-broker service install");
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::Label::new(kit::mono(&cmd, 12.0, p.text))
                            .wrap_mode(egui::TextWrapMode::Wrap)
                            .selectable(true),
                    );
                    if primary_button(ui, &icons::label(icons::COPY, "Copy")).clicked() {
                        ui.ctx().copy_text(cmd.clone());
                    }
                });
                // "This machine": the kls-broker installed beside keleustes.
                if let Some(exe) = kls_core::llm::local::find() {
                    ui.horizontal_wrapped(|ui| {
                        if kit::ghost_button(
                            ui,
                            &icons::label(icons::DOWNLOAD_SIMPLE, "Install on this machine"),
                        )
                        .on_hover_text(exe.display().to_string())
                        .clicked()
                        {
                            let out = self.local.clone();
                            let token = token.clone();
                            *out.lock().unwrap() = Some(Ok("joining…".into()));
                            model.act(move |_m| async move {
                                let r = tokio::task::spawn_blocking(move || {
                                    kls_core::llm::local::enroll(&exe, &token)
                                })
                                .await
                                .map_err(|e| anyhow::anyhow!("{e}"))
                                .and_then(|r| r);
                                *out.lock().unwrap() = Some(r.map_err(|e| format!("{e:#}")));
                                Ok(None)
                            });
                        }
                        match self.local.lock().unwrap().as_ref() {
                            Some(Ok(t)) => {
                                ui.label(RichText::new(t).size(12.0).color(p.muted));
                            }
                            Some(Err(e)) => {
                                ui.colored_label(ui.visuals().error_fg_color, e);
                            }
                            None => {}
                        }
                    });
                }
                ui.label(
                    RichText::new(format!("single use · expires {}", fmt::when(exp)))
                        .size(12.0)
                        .color(p.muted),
                );
                // Progress from what the newest broker has told us so far.
                let newest = data
                    .brokers
                    .iter()
                    .filter(|b| b.online)
                    .max_by_key(|b| b.at);
                let reached = match newest {
                    None => 0,
                    Some(b) if b.status.gpus.is_empty() => 3,
                    Some(b) if !b.caps.runtimes.iter().any(|r| r.installed) => 4,
                    Some(_) => 5,
                };
                steps(
                    ui,
                    &[
                        "installed",
                        "enrolled",
                        "linked",
                        "GPU found",
                        "ready for a model",
                    ],
                    reached,
                );
            },
        );
        if done {
            *self.minted.lock().unwrap() = None;
        }
        ui.add_space(12.0);
    }

    fn key_panel(&mut self, ui: &mut egui::Ui) {
        let Some((id, key)) = self.key_once.lock().unwrap().clone() else {
            return;
        };
        let p = palette(ui.ctx());
        let mut done = false;
        kit::section(
            ui,
            icons::KEY,
            &format!("Client key for {id}"),
            true,
            |ui| done = kit::ghost_button(ui, "Done").clicked(),
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.add(egui::Label::new(kit::mono(&key, 12.0, p.text)).selectable(true));
                    if primary_button(ui, &icons::label(icons::COPY, "Copy")).clicked() {
                        ui.ctx().copy_text(key.clone());
                    }
                });
                ui.label(
                    RichText::new(format!(
                        "Shown once. Kept in the vault as {} for belai grants.",
                        providers::vault_provider(&id)
                    ))
                    .size(12.0)
                    .color(p.muted),
                );
            },
        );
        if done {
            *self.key_once.lock().unwrap() = None;
        }
        ui.add_space(12.0);
    }

    fn brokers_ui(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data) {
        let p = palette(ui.ctx());
        kit::section(
            ui,
            icons::CPU,
            "Brokers",
            false,
            |_| {},
            |ui| {
                self.free_all_button(ui, data);
                self.unlisted_ui(ui, data);
                if data.brokers.is_empty() {
                    kit::empty(
                        ui,
                        icons::CPU,
                        "No broker yet. Add broker mints a join token for kls-broker.",
                    );
                    return;
                }
                for b in &data.brokers {
                    kit::card(ui).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            kit::dot(ui, if b.online { p.green } else { p.muted });
                            ui.label(RichText::new(&b.name).strong());
                            ui.label(
                                RichText::new(if b.online { "linked" } else { "offline" })
                                    .color(p.muted),
                            );
                            if !b.status.version.is_empty() {
                                kit::tag(ui, &format!("v{}", b.status.version));
                            }
                            if b.caps.sandbox {
                                kit::tag(ui, "sandbox");
                            }
                            if b.at > 0 {
                                ui.label(
                                    RichText::new(format!("status {}", fmt::when(b.at)))
                                        .size(12.0)
                                        .color(p.muted),
                                );
                            }
                            if ui.small_button("Logs").clicked() {
                                *self.log_node.lock().unwrap() = (b.id.clone(), String::new());
                                self.logs.reload();
                            }
                            self.broker_buttons(ui, model, b);
                        });
                        for g in &b.status.gpus {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("{} · {}", g.backend, g.name)).size(12.0),
                                );
                                let used = g.vram_total.saturating_sub(g.vram_free);
                                let frac = if g.vram_total > 0 {
                                    used as f32 / g.vram_total as f32
                                } else {
                                    0.0
                                };
                                kit::meter_with(
                                    ui,
                                    frac,
                                    p.cyan,
                                    RichText::new(format!(
                                        "{} / {} GiB used",
                                        used >> 30,
                                        g.vram_total >> 30
                                    ))
                                    .size(12.0)
                                    .color(p.muted),
                                );
                            });
                        }
                        ui.horizontal_wrapped(|ui| {
                            for r in &b.caps.runtimes {
                                let t = if r.installed {
                                    format!("{} {}", r.id, r.version)
                                } else {
                                    format!("{} (not installed)", r.id)
                                };
                                kit::chip(ui, &t, if r.installed { p.green } else { p.muted });
                            }
                        });
                        for s in &b.status.servers {
                            ui.horizontal_wrapped(|ui| {
                                let state = if s.state == "loading" && s.load_pct > 0 {
                                    format!("loading {}%", s.load_pct)
                                } else {
                                    s.state.clone()
                                };
                                let (text, color) = match b.online {
                                    true => (state, server_color(&p, &s.state)),
                                    false => server_state(&p, false, &s.state),
                                };
                                kit::chip(ui, &text, color);
                                ui.label(RichText::new(&s.provider_id).strong());
                                ui.label(
                                    RichText::new(format!(
                                        "{} · {}",
                                        s.runtime, s.served_model_name
                                    ))
                                    .color(p.muted),
                                );
                                if s.max_model_len > 0 {
                                    kit::tag(ui, &format!("ctx {}", s.max_model_len));
                                }
                                if s.sandboxed {
                                    kit::tag(ui, "sandbox");
                                }
                                if s.tok_s > 0.0 {
                                    kit::tag(ui, &format!("{:.1} tok/s", s.tok_s));
                                }
                                if s.in_flight + s.queued > 0 {
                                    kit::tag(
                                        ui,
                                        &format!("{} in flight · {} queued", s.in_flight, s.queued),
                                    );
                                }
                                if !s.last_error_class.is_empty() {
                                    kit::chip(ui, &s.last_error_class, p.red);
                                }
                                self.stop_model_button(ui, model, b, &s.provider_id);
                            });
                        }
                        for d in b.status.downloads.iter().filter(|d| d.state != "done") {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("{} {}", d.repo, d.file)).size(12.0),
                                );
                                let frac = if d.total > 0 {
                                    d.bytes as f32 / d.total as f32
                                } else {
                                    0.0
                                };
                                kit::meter(ui, frac, p.gold_text);
                                if !d.error.is_empty() {
                                    ui.colored_label(p.red, &d.error);
                                }
                            });
                        }
                    });
                    ui.add_space(6.0);
                }
            },
        );
    }

    fn providers_ui(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data) {
        let p = palette(ui.ctx());
        kit::section(
            ui,
            icons::ROBOT,
            "Providers",
            false,
            |_| {},
            |ui| {
                if data.providers.is_empty() {
                    kit::empty(
                        ui,
                        icons::ROBOT,
                        "No provider yet. Add provider picks a model, a launch profile and a broker.",
                    );
                    return;
                }
                for pr in &data.providers {
                    let server = data
                        .brokers
                        .iter()
                        .find(|b| b.id == pr.node_id)
                        .and_then(|b| b.status.servers.iter().find(|s| s.provider_id == pr.id));
                    let broker = data
                        .brokers
                        .iter()
                        .find(|b| b.id == pr.node_id)
                        .map(|b| b.name.clone())
                        .unwrap_or_default();
                    field::bar(ui, |ui| {
                        let state = server
                            .map(|s| s.state.clone())
                            .unwrap_or_else(|| "stopped".into());
                        kit::chip(ui, &state, server_color(&p, &state));
                        ui.label(RichText::new(&pr.name).strong());
                        ui.label(
                            RichText::new(format!("{} on {broker}", pr.served_model_name))
                                .color(p.muted),
                        );
                        let id = pr.id.clone();
                        let mut on = pr.enabled;
                        if Field::new("On").salt(&pr.id).check(ui, &mut on).changed() {
                            model.act(move |m| async move {
                                if on {
                                    providers::enable(m.core(), &id).await?;
                                } else {
                                    providers::disable(m.core(), &id).await?;
                                }
                                Ok(None)
                            });
                        }
                        let id = pr.id.clone();
                        let mut dispatch = pr.dispatch_enabled;
                        if Field::new("Belai dispatch")
                            .salt(&pr.id)
                            .check(ui, &mut dispatch)
                            .response
                            .on_hover_text("Offer to belai hosts; the key rides in their grants")
                            .changed()
                        {
                            model.act(move |m| async move {
                                providers::set_dispatch(m.core(), &id, dispatch).await?;
                                Ok(None)
                            });
                        }
                        let same: Vec<(String, String)> = data
                            .profiles
                            .iter()
                            .filter(|x| x.served_model_name == pr.served_model_name)
                            .map(|x| {
                                let mut label = x.name.clone();
                                if x.preferred {
                                    label.push_str(" · preferred");
                                }
                                for l in &x.labels {
                                    label.push_str(&format!(" · {l}"));
                                }
                                (x.id.clone(), label)
                            })
                            .collect();
                        let mut chosen = pr.profile_id.clone();
                        let known = data.profiles.iter().find(|x| x.id == chosen);
                        Field::bare("Launch profile")
                            .salt(&pr.id)
                            .width(280.0)
                            .fallback(known.map_or(chosen.clone(), |x| x.name.clone()))
                            .select(ui, &mut chosen, &same);
                        if chosen != pr.profile_id {
                            let id = pr.id.clone();
                            model.act(move |m| async move {
                                providers::switch_profile(m.core(), &id, &chosen).await?;
                                Ok(Some(Notice::Info(format!("{id} switched to {chosen}"))))
                            });
                        }
                        let id = pr.id.clone();
                        let key = self.key_once.clone();
                        if ui.small_button("Rotate key").clicked() {
                            model.act(move |m| async move {
                                let k = providers::rotate_key(m.core(), &id).await?;
                                *key.lock().unwrap() = Some((id, k));
                                Ok(None)
                            });
                        }
                        let id = pr.id.clone();
                        if !pr.enabled && kit::danger_button(ui, "Remove").clicked() {
                            model.act(move |m| async move {
                                providers::delete(m.core(), &id).await?;
                                Ok(None)
                            });
                        }
                    });
                    let run = data.runs.iter().find(|r| r.provider_id == pr.id);
                    if let Some((r, failed)) = run
                        .filter(|r| !r.failed_json.is_empty())
                        .and_then(|r| Some((r, name_in(&r.failed_json)?)))
                    {
                        ui.horizontal_wrapped(|ui| {
                            let back = match r.sent_json != r.failed_json {
                                true => " The last profile that worked is used instead.",
                                false => "",
                            };
                            ui.colored_label(
                                p.amber,
                                format!("{failed} did not start: {}.{back}", r.failed_why),
                            );
                            let id = pr.id.clone();
                            if ui
                                .small_button("Try again")
                                .on_hover_text("Start the provider's own profile again")
                                .clicked()
                            {
                                model.act(move |m| async move {
                                    rollout::retry(m.core(), &id).await?;
                                    Ok(None)
                                });
                            }
                        });
                    }
                }
            },
        );
    }

    fn wizard_ui(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data) {
        let p = palette(ui.ctx());
        let mut created = false;
        let mut close = false;
        kit::section(
            ui,
            icons::PLUS,
            "Add provider",
            true,
            |ui| close = kit::ghost_button(ui, "Cancel").clicked(),
            |ui| {
                ui.label(RichText::new("1 · Launch profile").strong());
                for prof in &data.profiles {
                    let preset = prof.runtime.preset();
                    let on = self.wizard.profile == prof.id;
                    kit::tile(ui, on, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(&prof.name).strong());
                            ui.label(RichText::new(preset.label).color(p.muted));
                            if prof.preferred {
                                kit::chip(ui, "preferred", p.green);
                            }
                            for l in &prof.labels {
                                kit::chip(ui, l, p.amber);
                            }
                        });
                        ui.horizontal_wrapped(|ui| {
                            for f in preset.features {
                                kit::tag(ui, f.label());
                            }
                        });
                        if prof.runtime == Runtime::Custom {
                            ui.label(
                                RichText::new("Custom providers: some features may not work.")
                                    .size(12.0)
                                    .color(p.muted),
                            );
                        }
                    })
                    .clicked()
                    .then(|| {
                        self.wizard.profile = prof.id.clone();
                        if self.wizard.id.is_empty() {
                            self.wizard.id = prof
                                .served_model_name
                                .chars()
                                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                                .collect::<String>()
                                .to_ascii_lowercase();
                        }
                    });
                }
                ui.add_space(8.0);
                ui.label(RichText::new("2 · Broker").strong());
                ui.horizontal_wrapped(|ui| {
                    for b in &data.brokers {
                        let label =
                            format!("{}{}", b.name, if b.online { "" } else { " (offline)" });
                        if kit::pick_chip(ui, &label, self.wizard.broker == b.id, p.cyan).clicked()
                        {
                            self.wizard.broker = b.id.clone();
                        }
                    }
                    if data.brokers.is_empty() {
                        ui.label(RichText::new("Add a broker first.").color(p.muted));
                    }
                });
                if let (Some(prof), Some(b)) = (
                    data.profiles.iter().find(|x| x.id == self.wizard.profile),
                    data.brokers.iter().find(|x| x.id == self.wizard.broker),
                ) {
                    if prof.sandbox != kls_llm_presets::SandboxMode::Off && !b.caps.sandbox {
                        ui.colored_label(p.red, "This profile asks for the sandbox and the broker has no working bubblewrap: it will refuse to start.");
                    }
                    let installed = b
                        .caps
                        .runtimes
                        .iter()
                        .any(|r| r.id == prof.runtime.id() && r.installed);
                    if !installed {
                        ui.colored_label(p.amber, format!("{} is not installed on {}. Use the host's runtime_install action first.", prof.runtime.id(), b.name));
                    }
                }
                ui.add_space(8.0);
                ui.label(RichText::new("3 · Name").strong());
                let w = &mut self.wizard;
                field::row(ui, 220.0, 3, |ui, i| match i {
                    0 => {
                        let bad = !w.id.is_empty() && !providers::valid_id(&w.id);
                        Field::new("Id")
                            .mono()
                            .error(if bad { "This id can't be used." } else { "" })
                            .text(ui, &mut w.id);
                    }
                    1 => {
                        Field::new("Name").optional().text(ui, &mut w.name);
                    }
                    _ => {
                        Field::new("Reach").segments(
                            ui,
                            &mut w.reach,
                            &[("auto", "Auto"), ("direct", "Direct"), ("relay", "Relay")],
                        );
                    }
                });
                ui.add_space(8.0);
                let ready = !self.wizard.profile.is_empty()
                    && !self.wizard.broker.is_empty()
                    && providers::valid_id(&self.wizard.id);
                let go = icons::label(icons::PLAY, "Create and start");
                if dialog::go_button(ui, &go, ready).clicked() {
                    let input = ProviderInput {
                        id: self.wizard.id.clone(),
                        name: self.wizard.name.clone(),
                        node_id: self.wizard.broker.clone(),
                        profile_id: self.wizard.profile.clone(),
                        reach: self.wizard.reach.clone(),
                    };
                    let key = self.key_once.clone();
                    model.act(move |m| async move {
                        let (p, k) = providers::save(m.core(), input).await?;
                        if let Some(k) = k {
                            *key.lock().unwrap() = Some((p.id.clone(), k));
                        }
                        providers::enable(m.core(), &p.id).await?;
                        Ok(Some(Notice::Info(format!(
                            "{} is starting on its broker",
                            p.id
                        ))))
                    });
                    created = true;
                }
            },
        );
        if close || created {
            self.wizard = Wizard {
                reach: "auto".into(),
                ..Default::default()
            };
        }
    }

    fn logs_ui(&mut self, ui: &mut egui::Ui, data: &Data) {
        let p = palette(ui.ctx());
        let (node, source) = self.log_node.lock().unwrap().clone();
        if node.is_empty() {
            return;
        }
        let name = data
            .brokers
            .iter()
            .find(|b| b.id == node)
            .map(|b| b.name.clone())
            .unwrap_or(node.clone());
        kit::section(
            ui,
            icons::TERMINAL,
            &format!("Logs · {name}"),
            false,
            |_| {},
            |ui| {
                field::bar(ui, |ui| {
                    for s in ["", "broker", "server:", "download", "usage"] {
                        let label = if s.is_empty() {
                            "all"
                        } else {
                            s.trim_end_matches(':')
                        };
                        if kit::pick_chip(ui, label, source == s, p.cyan).clicked() {
                            self.log_node.lock().unwrap().1 = s.to_string();
                            self.logs.reload();
                        }
                    }
                    Field::search("Search the log")
                        .width(220.0)
                        .text(ui, &mut self.log_filter);
                });
                let q = self.log_filter.to_lowercase();
                if let Some(Ok(lines)) = self.logs.get() {
                    egui::ScrollArea::vertical()
                        .max_height(320.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for l in lines
                                .iter()
                                .filter(|l| q.is_empty() || l.text.to_lowercase().contains(&q))
                            {
                                let c = match l.level.as_str() {
                                    "error" => p.red,
                                    "warn" => p.amber,
                                    _ => p.text,
                                };
                                ui.label(kit::mono(
                                    &format!("{} {} {}", fmt::when(l.at), l.source, l.text),
                                    11.5,
                                    c,
                                ));
                            }
                        });
                }
            },
        );
    }
}

/// A server's state and its colour. An offline broker's last frame says what
/// ran then, not what holds memory now.
fn server_state(p: &crate::theme::Palette, online: bool, state: &str) -> (String, egui::Color32) {
    if online {
        (state.into(), server_color(p, state))
    } else {
        (format!("last seen {state}"), p.muted)
    }
}

fn server_color(p: &crate::theme::Palette, state: &str) -> egui::Color32 {
    match state {
        "ready" => p.green,
        "starting" | "loading" => p.gold_text,
        "degraded" => p.amber,
        "crashed" => p.red,
        _ => p.muted,
    }
}

fn steps(ui: &mut egui::Ui, names: &[&str], reached: usize) {
    let p = palette(ui.ctx());
    ui.horizontal_wrapped(|ui| {
        for (i, n) in names.iter().enumerate() {
            kit::chip(ui, n, if i < reached { p.green } else { p.muted });
        }
    });
}

fn gib(b: u64) -> String {
    if b >= 1 << 30 {
        format!("{:.1} GiB", b as f64 / (1u64 << 30) as f64)
    } else {
        format!("{} MiB", b >> 20)
    }
}

fn origin() -> Origin {
    Origin::owner("models")
}

impl Screen {
    fn library_ui(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data) {
        let p = palette(ui.ctx());
        let lib = &mut self.library;
        kit::section(
            ui,
            icons::HARD_DRIVES,
            "Model library",
            false,
            |_| {},
            |ui| {
                // On disk, per broker.
                if data.on_disk.is_empty() {
                    ui.label(RichText::new("No model on any broker's disk yet.").color(p.muted));
                }
                for m in &data.on_disk {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(&m.repo).strong());
                        kit::tag(ui, &m.revision.chars().take(12).collect::<String>());
                        ui.label(RichText::new(gib(m.bytes)).color(p.muted));
                        ui.label(RichText::new(format!("on {}", m.broker)).color(p.muted));
                        for u in &m.in_use {
                            kit::chip(ui, &format!("used by {u}"), p.green);
                        }
                        let pending =
                            lib.remove.as_ref() == Some(&(m.node_id.clone(), m.key.clone()));
                        if pending {
                            if kit::danger_button(ui, "Confirm remove").clicked() {
                                let (node, key) = (m.node_id.clone(), m.key.clone());
                                model.act(move |m| async move {
                                    models::remove(m.core(), &node, &key, false, origin()).await?;
                                    Ok(Some(Notice::Info(format!("removed {key}"))))
                                });
                                lib.remove = None;
                            }
                            if kit::ghost_button(ui, "Keep").clicked() {
                                lib.remove = None;
                            }
                        } else if m.in_use.is_empty()
                            && kit::ghost_button(ui, &icons::label(icons::TRASH, "Remove"))
                                .clicked()
                        {
                            lib.remove = Some((m.node_id.clone(), m.key.clone()));
                        }
                    });
                }
                ui.add_space(8.0);
                // With one broker (the usual case) there is nothing to choose.
                if !data.brokers.iter().any(|b| b.id == lib.broker)
                    && let Some(b) = data.brokers.first()
                {
                    lib.broker = b.id.clone();
                }
                ui.label(RichText::new("Pull a model").strong());
                ui.horizontal_wrapped(|ui| {
                    for b in &data.brokers {
                        if kit::pick_chip(ui, &b.name, lib.broker == b.id, p.cyan).clicked() {
                            lib.broker = b.id.clone();
                        }
                    }
                });
                field::row(ui, 240.0, 2, |ui, i| {
                    if i == 0 {
                        Field::new("Hugging Face repository")
                            .mono()
                            .hint("unsloth/gemma-4-E2B-it-GGUF")
                            .text(ui, &mut lib.repo);
                    } else {
                        Field::new("Revision")
                            .optional()
                            .mono()
                            .hint("main")
                            .text(ui, &mut lib.revision);
                    }
                });
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    let ok = !lib.broker.is_empty() && lib.repo.contains('/');
                    let fetch = icons::label(icons::MAGNIFYING_GLASS, "Fetch card");
                    if dialog::plain_button(ui, &fetch, ok).clicked() {
                        let (node, repo, rev) = (
                            lib.broker.clone(),
                            lib.repo.trim().to_string(),
                            lib.revision.trim().to_string(),
                        );
                        let slot = lib.card.clone();
                        *slot.lock().unwrap() = None;
                        *lib.preview.lock().unwrap() = None;
                        lib.artifact = None;
                        model.act(move |m| async move {
                            let r =
                                models::fetch_card(m.core(), &node, &repo, &rev, false, origin())
                                    .await;
                            *slot.lock().unwrap() = Some(r.map_err(|e| format!("{e:#}")));
                            Ok(None)
                        });
                    }
                });
                // Cards already kept: a click fills the form.
                if !data.cards.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Kept cards:").size(12.0).color(p.muted));
                        for c in &data.cards {
                            if ui.small_button(&c.repo).clicked() {
                                lib.repo = c.repo.clone();
                                lib.revision = c.revision.clone();
                                *lib.card.lock().unwrap() = Some(Ok(c.clone()));
                                *lib.preview.lock().unwrap() = None;
                                lib.artifact = None;
                            }
                        }
                    });
                }
                let card = lib.card.lock().unwrap().clone();
                match card {
                    Some(Err(e)) => {
                        ui.colored_label(p.red, e);
                    }
                    Some(Ok(c)) => {
                        kit::card(ui).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(c.key()).strong());
                                if let Some(n) = c.meta.context_length {
                                    kit::tag(ui, &format!("ctx {n}"));
                                }
                                if let Some(l) = &c.meta.license {
                                    kit::tag(ui, l);
                                }
                                if c.meta.multimodal {
                                    kit::tag(ui, "multimodal");
                                }
                                if c.meta.gated {
                                    kit::chip(ui, "gated: needs an HF token", p.amber);
                                }
                            });
                            ui.horizontal_wrapped(|ui| {
                                for (i, a) in c.artifacts.iter().enumerate() {
                                    let label = format!(
                                        "{} {} · {}{}",
                                        format!("{:?}", a.format).to_uppercase(),
                                        a.quant,
                                        gib(a.size()),
                                        if a.mmproj.is_some() { " · vision" } else { "" }
                                    );
                                    if kit::pick_chip(ui, &label, lib.artifact == Some(i), p.cyan)
                                        .clicked()
                                    {
                                        lib.artifact = Some(i);
                                        *lib.preview.lock().unwrap() = None;
                                    }
                                }
                            });
                            if let Some(a) = lib.artifact.and_then(|i| c.artifacts.get(i))
                                && ui.button("Preview download").clicked()
                            {
                                let pull = models::Pull {
                                    node_id: lib.broker.clone(),
                                    repo: a.repo.clone(),
                                    revision: c.revision.clone(),
                                    format: serde_json::to_value(a.format)
                                        .ok()
                                        .and_then(|v| v.as_str().map(String::from))
                                        .unwrap_or_default(),
                                    quant: a.quant.clone(),
                                };
                                let slot = lib.preview.clone();
                                lib.typed.clear();
                                model.act(move |m| async move {
                                    let r = models::preview_pull(m.core(), &pull, origin())
                                        .await
                                        .map(|row| {
                                            (
                                                row.id,
                                                serde_json::from_str(&row.preview_json)
                                                    .unwrap_or_default(),
                                            )
                                        });
                                    *slot.lock().unwrap() = Some(r.map_err(|e| format!("{e:#}")));
                                    Ok(None)
                                });
                            }
                        });
                    }
                    None => {}
                }
                let preview = lib.preview.lock().unwrap().clone();
                match preview {
                    Some(Err(e)) => {
                        ui.colored_label(p.red, e);
                    }
                    Some(Ok((id, v))) => {
                        let bytes = v["bytes"].as_u64().unwrap_or(0);
                        let files = v["files"].as_array().map(|f| f.len()).unwrap_or(0);
                        let broker = data
                            .brokers
                            .iter()
                            .find(|b| b.id == lib.broker)
                            .map(|b| b.name.clone())
                            .unwrap_or_default();
                        ui.label(format!(
                            "{files} file(s), {} into {}",
                            gib(bytes),
                            v["dest"].as_str().unwrap_or("")
                        ));
                        ui.add_space(8.0);
                        Field::new(&format!("Type {broker} to confirm"))
                            .mono()
                            .width(320.0)
                            .text(ui, &mut lib.typed);
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            let ok = !broker.is_empty() && lib.typed == broker;
                            let get = icons::label(icons::DOWNLOAD_SIMPLE, "Download");
                            if dialog::go_button(ui, &get, ok).clicked() {
                                let typed = lib.typed.clone();
                                model.act(move |m| async move {
                                    models::confirm(m.core(), &id, &typed, origin()).await?;
                                    Ok(Some(Notice::Info(
                                        "download started; progress shows on the broker".into(),
                                    )))
                                });
                                *lib.preview.lock().unwrap() = None;
                                lib.typed.clear();
                            }
                        });
                    }
                    None => {}
                }
            },
        );
    }
}
