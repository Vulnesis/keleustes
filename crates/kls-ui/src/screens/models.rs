//! Local models screen (docs/local-llm.md): the brokers (link and model
//! server state, GPUs, runtimes, the sandbox), the providers they serve
//! (on/off, belai dispatch, launch profile), a wizard to add one, and a live
//! tail of a broker's logs. Every change goes through
//! `kls_core::llm::providers`, the same code the `keleustes llm` CLI uses.

use crate::fmt;
use crate::icons;
use crate::kit;
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::theme::{palette, primary_button};
use egui::RichText;
use kls_core::llm::providers::{self, ProviderInput};
use kls_core::llm::status::{BrokerCaps, BrokerStatus};
use kls_llm_presets::{LaunchProfile, Runtime};
use kls_store::llm::{BrokerLogLine, LlmProvider};
use std::sync::{Arc, Mutex};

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
    profiles: Vec<LaunchProfile>,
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
                Ok(Arc::new(Data {
                    brokers,
                    providers: core.store().llm_providers().await?,
                    profiles,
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
        }
    }

    pub fn focus(&mut self, id: &str) {
        self.log_node.lock().unwrap().0 = id.to_string();
        self.logs.reload();
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        let mut add_provider = false;
        let mut add_broker = false;
        kit::page_header(ui, icons::CPU, "Local models", |ui| {
            add_provider = primary_button(ui, &icons::label(icons::PLUS, "Add provider")).clicked();
            add_broker = kit::ghost_button(ui, &icons::label(icons::KEY, "Add broker")).clicked();
        });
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
        let data = match self.data.get() {
            Some(Ok(d)) => d,
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
                return;
            }
            None => {
                ui.spinner();
                return;
            }
        };
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.minted_panel(ui, model, &data);
                self.key_panel(ui);
                if self.wizard.open {
                    self.wizard_ui(ui, model, &data);
                    ui.add_space(12.0);
                }
                self.brokers_ui(ui, &data);
                ui.add_space(12.0);
                self.providers_ui(ui, model, &data);
                ui.add_space(12.0);
                self.logs_ui(ui, &data);
            });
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

    fn brokers_ui(&mut self, ui: &mut egui::Ui, data: &Data) {
        let p = palette(ui.ctx());
        kit::section(
            ui,
            icons::CPU,
            "Brokers",
            false,
            |_| {},
            |ui| {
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
                                kit::meter(ui, frac, p.cyan);
                                ui.label(
                                    RichText::new(format!(
                                        "{} / {} GiB",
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
                                kit::chip(ui, &state, server_color(&p, &s.state));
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
                    ui.horizontal_wrapped(|ui| {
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
                        if ui.checkbox(&mut on, "on").changed() {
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
                        if ui
                            .checkbox(&mut dispatch, "belai dispatch")
                            .on_hover_text("Offer to belai hosts; the key rides in their grants")
                            .changed()
                        {
                            model.act(move |m| async move {
                                providers::set_dispatch(m.core(), &id, dispatch).await?;
                                Ok(None)
                            });
                        }
                        let same: Vec<&LaunchProfile> = data
                            .profiles
                            .iter()
                            .filter(|x| x.served_model_name == pr.served_model_name)
                            .collect();
                        let mut chosen = pr.profile_id.clone();
                        egui::ComboBox::from_id_salt(("profile", &pr.id))
                            .selected_text(
                                data.profiles
                                    .iter()
                                    .find(|x| x.id == chosen)
                                    .map(|x| x.name.clone())
                                    .unwrap_or(chosen.clone()),
                            )
                            .show_ui(ui, |ui| {
                                for x in &same {
                                    let mut label = x.name.clone();
                                    if x.preferred {
                                        label.push_str(" · preferred");
                                    }
                                    for l in &x.labels {
                                        label.push_str(&format!(" · {l}"));
                                    }
                                    ui.selectable_value(&mut chosen, x.id.clone(), label);
                                }
                            });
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
                ui.horizontal_wrapped(|ui| {
                    kit::field(ui, "Id", |ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.wizard.id).desired_width(180.0))
                    });
                    kit::field(ui, "Name", |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.wizard.name)
                                .hint_text("optional")
                                .desired_width(200.0),
                        )
                    });
                    kit::field(ui, "Reach", |ui| {
                        egui::ComboBox::from_id_salt("reach")
                            .selected_text(self.wizard.reach.clone())
                            .show_ui(ui, |ui| {
                                for r in ["auto", "direct", "relay"] {
                                    ui.selectable_value(&mut self.wizard.reach, r.to_string(), r);
                                }
                            });
                    });
                });
                let ready = !self.wizard.profile.is_empty()
                    && !self.wizard.broker.is_empty()
                    && providers::valid_id(&self.wizard.id);
                if ui
                    .add_enabled(
                        ready,
                        egui::Button::new(icons::label(icons::PLAY, "Create and start")),
                    )
                    .clicked()
                {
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
                ui.horizontal_wrapped(|ui| {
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
                    ui.add(
                        egui::TextEdit::singleline(&mut self.log_filter)
                            .hint_text("search")
                            .desired_width(200.0),
                    );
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
