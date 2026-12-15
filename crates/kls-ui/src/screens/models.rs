//! Local models screen (docs/local-llm.md), built around one question: what
//! is in memory, and how do I get it back. The overview
//! (`models_overview.rs`) shows each machine's memory, the models loaded
//! now with Unload, and what is on disk with Load; the Load dialog
//! (`models_load.rs`) picks a machine, checks the fit and can unload what
//! is in the way; the Machine panel (`models_machine.rs`) explains the
//! broker and holds what to do when it is wrong; finding a new model is a
//! three-step flow (`models_flow.rs`). Every change goes through
//! `kls_core::llm`, the same code the `keleustes llm` CLI uses.

use crate::fmt;
use crate::icons;
use crate::kit;
use crate::kit::dialog;
use crate::kit::field::{self, Field};
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::theme::{palette, primary_button};
use egui::RichText;
use kls_core::belai::launch;
use kls_core::hosts::Origin;
use kls_core::llm::bootstrap as local_broker;
use kls_core::llm::idle;
use kls_core::llm::models::{self, ModelCard};
use kls_core::llm::providers;
use kls_core::llm::status::{BrokerCaps, BrokerStatus};
use kls_llm_presets::LaunchProfile;
use kls_store::llm::{BrokerLogLine, LlmProvider};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

#[path = "models_flow.rs"]
mod flow;
pub use flow::{Step, set_step, step};
#[path = "models_load.rs"]
mod load;
#[path = "models_machine.rs"]
mod machine;
#[path = "models_overview.rs"]
mod overview;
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
    /// Each provider's "unload when idle" limit in minutes.
    idle: BTreeMap<String, u32>,
}

/// The name of a stored launch profile.
fn name_in(json: &str) -> Option<String> {
    serde_json::from_str::<LaunchProfile>(json)
        .ok()
        .map(|p| p.name)
}

/// A result an async step fills: nothing yet, a value, or an error to show.
type Slot<T> = Arc<Mutex<Option<Result<T, String>>>>;

/// Download by repository: fetch a card, preview and confirm a pull. Results
/// land in the shared slots the async steps fill.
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
    /// A file removal waiting for its confirmation: (node, key, name).
    remove: Option<(String, String, String)>,
}

pub struct Screen {
    data: Loader<Arc<Data>>,
    logs: Loader<Vec<BrokerLogLine>>,
    log_node: Arc<Mutex<(String, String)>>,
    log_filter: String,
    minted: Arc<Mutex<Option<(String, i64)>>>,
    key_once: Arc<Mutex<Option<(String, String)>>>,
    library: Library,
    flow: flow::Flow,
    /// The broker on this machine, if one is installed.
    here: Loader<Option<kls_core::llm::local::Local>>,
    ask: Option<power::Ask>,
    load: load::Load,
    /// The machine whose panel is open.
    machine: Option<String>,
    /// Providers an Unload was asked for, until their server is gone.
    unloading: BTreeSet<String>,
    /// A machine waiting for "Unlink": (node, name).
    unlink: Option<(String, String)>,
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
                    idle: idle::limits(&core).await?,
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
            minted: Arc::default(),
            key_once: Arc::default(),
            library: Library::default(),
            flow: flow::Flow::default(),
            here: Loader::new(model, &["node.", "host.action.finished"], |_| power::here()),
            ask: None,
            load: load::Load::default(),
            machine: None,
            unloading: BTreeSet::new(),
            unlink: None,
        }
    }

    /// Shows a broker's logs (`source` empty for all of them).
    pub fn focus(&mut self, id: &str) {
        self.log_node.lock().unwrap().0 = id.to_string();
        self.logs.reload();
    }

    /// How many models are loaded, from the last data read; for the sidebar.
    pub fn loaded_count(&self) -> usize {
        match self.data.get() {
            Some(Ok(d)) => overview::loaded(&d).len(),
            _ => 0,
        }
    }

    /// Asks for a one-time broker join token, shown above the overview.
    fn mint_broker(&self, model: &Model) {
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

    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        let data = match self.data.get() {
            Some(Ok(d)) => Some(d),
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
                return;
            }
            None => None,
        };
        self.flow_header(ui, data.as_deref());
        let Some(data) = data else {
            ui.spinner();
            return;
        };
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // A broker token or a client key shown once stays in view
                // until it is dismissed.
                self.minted_panel(ui, model, &data);
                self.key_panel(ui);
                self.flow_ui(ui, model, &data);
            });
        self.load_dialog(ui.ctx(), model, &data);
        self.machine_dialog(ui.ctx(), model, &data);
        self.power_dialog(ui.ctx(), model);
        self.remove_dialog(ui.ctx(), model);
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
                ui.label("Run this on the GPU host. It installs kls-broker, joins it and starts its service. Fleet → Add node has more options.");
                let opts = launch::RemoteOptions {
                    belai: false,
                    ..Default::default()
                };
                let tokens = launch::Tokens {
                    broker: Some(&token),
                    ..Default::default()
                };
                let cmd = launch::remote_command(&opts, tokens);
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
                // "This machine" needs no token from here: the launch makes its own.
                let here = local_broker::status();
                if here.phase != local_broker::Phase::Unsupported {
                    let busy = here.phase == local_broker::Phase::Working;
                    ui.horizontal_wrapped(|ui| {
                        let b = icons::label(icons::DOWNLOAD_SIMPLE, "Install on this machine");
                        if kit::ghost_button(ui, &b).clicked() && !busy {
                            model.act(|m| async move {
                                let o = local_broker::saved_options(m.core()).await;
                                local_broker::launch(m.core(), &m.hub, &o).await?;
                                Ok(None)
                            });
                        }
                    });
                    crate::fleet::broker_state(ui, &here);
                    if here.elsewhere {
                        ui.label("Fleet → Add node → This host can take it over.");
                    }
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
            "Download by repository",
            false,
            |_| {},
            |ui| {
                ui.label(RichText::new("Know the exact Hugging Face repository? Fetch its card and download a file without searching.").color(p.muted));
                if !data.brokers.iter().any(|b| b.id == lib.broker)
                    && let Some(b) = data.brokers.first()
                {
                    lib.broker = b.id.clone();
                }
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
