//! The Local models flow from the approved design: find a model, pick the
//! variant and the server, check the machines, set the launch settings,
//! watch it run, route it. The sidebar lists the steps under Local models
//! (`step` and `set_step` keep the current one in the egui context).
//!
//! Search and file sizes come from Hugging Face through
//! `kls_core::llm::search`; the fit check reads the brokers' own hardware
//! reports; saving a card, pulling weights, saving a launch profile and
//! starting a provider all go through `kls_core::llm::{models, providers}`,
//! the same code the `keleustes llm` CLI uses.

use super::{Data, Screen, Slot, origin};
use crate::icons;
use crate::kit;
use crate::model::{Model, Notice};
use crate::theme::{Palette, palette, primary_button};
use egui::RichText;
use kls_core::llm::models;
use kls_core::llm::providers::{self, ProviderInput};
use kls_core::llm::search::{self, Fit, Hit, Machine, Quant, Task};
use kls_llm_presets::profile::PlanContext;
use kls_llm_presets::{LaunchProfile, ModelSource, Runner, Runtime, SandboxMode};
use std::collections::BTreeMap;

/// The steps of the flow, in order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Step {
    #[default]
    Find,
    Variant,
    Machines,
    Launch,
    Running,
    Routing,
}

impl Step {
    pub const ALL: [Step; 6] = [
        Step::Find,
        Step::Variant,
        Step::Machines,
        Step::Launch,
        Step::Running,
        Step::Routing,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Step::Find => "Find a model",
            Step::Variant => "Variant and server",
            Step::Machines => "Machines",
            Step::Launch => "Launch settings",
            Step::Running => "Running",
            Step::Routing => "Routing and keys",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Step::Find => icons::MAGNIFYING_GLASS,
            Step::Variant => icons::STACK,
            Step::Machines => icons::CPU,
            Step::Launch => icons::GEAR_SIX,
            Step::Running => icons::PULSE,
            Step::Routing => icons::SCROLL,
        }
    }
}

fn step_id() -> egui::Id {
    egui::Id::unique("kls.models.step")
}

/// The step the Local models screen shows.
pub fn step(ctx: &egui::Context) -> Step {
    ctx.data(|d| d.get_temp(step_id())).unwrap_or_default()
}

pub fn set_step(ctx: &egui::Context, s: Step) {
    ctx.data_mut(|d| d.insert_temp(step_id(), s));
}

/// What the flow remembers between frames.
pub(super) struct Flow {
    query: String,
    task: Task,
    fits_only: bool,
    /// The search the results belong to; None until the first one runs.
    searched: Option<(String, Task)>,
    results: Slot<Vec<Hit>>,
    chosen: Option<Hit>,
    builds: Slot<Vec<Hit>>,
    builds_for: String,
    /// The GGUF repository chosen for the model.
    build: String,
    quants: Slot<Vec<Quant>>,
    quants_for: String,
    all_quants: bool,
    quant: String,
    broker: String,
    served: String,
    ctx: u32,
    gpu_all: bool,
    parallel: u32,
    sandbox: bool,
    reach: String,
    saving: Slot<String>,
}

impl Default for Flow {
    fn default() -> Self {
        Flow {
            query: String::new(),
            task: Task::All,
            fits_only: true,
            searched: None,
            results: Slot::default(),
            chosen: None,
            builds: Slot::default(),
            builds_for: String::new(),
            build: String::new(),
            quants: Slot::default(),
            quants_for: String::new(),
            all_quants: false,
            quant: String::new(),
            broker: String::new(),
            served: String::new(),
            ctx: 32_768,
            gpu_all: true,
            parallel: 1,
            sandbox: false,
            reach: "auto".into(),
            saving: Slot::default(),
        }
    }
}

/// Each broker's hardware, as the fit check reads it.
fn machines(data: &Data) -> Vec<Machine> {
    data.brokers
        .iter()
        .map(|b| Machine::from_broker(&b.id, &b.name, &b.status, &b.caps))
        .collect()
}

/// The machine fits are judged against: the chosen broker, else the first
/// online one, else the first.
fn primary<'a>(data: &Data, ms: &'a [Machine], chosen: &str) -> Option<&'a Machine> {
    ms.iter()
        .find(|m| m.node == chosen)
        .or_else(|| {
            data.brokers
                .iter()
                .find(|b| b.online)
                .and_then(|b| ms.iter().find(|m| m.node == b.id))
        })
        .or(ms.first())
}

fn fit_color(p: &Palette, f: Fit) -> egui::Color32 {
    match f {
        Fit::Easy => p.green,
        Fit::Tight => p.amber,
        Fit::No => p.red,
        Fit::Unknown => p.muted,
    }
}

/// `8.0B`, `135M`.
fn params_label(n: Option<u64>) -> String {
    match n {
        Some(n) if n >= 1_000_000_000 => format!("{:.1}B", n as f64 / 1e9),
        Some(n) if n >= 1_000_000 => format!("{}M", n / 1_000_000),
        Some(n) => n.to_string(),
        None => "size not listed".into(),
    }
}

fn count_label(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1_000 {
        format!("{}K", n / 1_000)
    } else {
        n.to_string()
    }
}

/// The name clients call: the repository's last part, lower case, without
/// the usual suffixes (`gemma-4-e4b`).
fn served_name(repo: &str) -> String {
    let leaf = repo.rsplit('/').next().unwrap_or(repo).to_ascii_lowercase();
    let mut s = leaf
        .trim_end_matches("-gguf")
        .trim_end_matches("-it")
        .trim_end_matches("-instruct")
        .to_string();
    s.retain(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
    let s = s.replace('.', "-");
    s.chars().take(48).collect()
}

/// The launch profile the settings describe: llama-server on the chosen
/// GGUF build and quant.
fn profile_from(f: &Flow) -> LaunchProfile {
    let mut values = BTreeMap::new();
    values.insert("ctx_size".to_string(), f.ctx.to_string());
    values.insert(
        "n_gpu_layers".to_string(),
        if f.gpu_all { "99" } else { "0" }.to_string(),
    );
    values.insert("flash_attn".to_string(), "auto".to_string());
    values.insert("jinja".to_string(), "true".to_string());
    if f.parallel > 1 {
        values.insert("parallel".to_string(), f.parallel.to_string());
    }
    let quant = f.quant.to_ascii_lowercase().replace('_', "");
    LaunchProfile {
        id: format!(
            "{}-llama-{}{}",
            f.served,
            if f.gpu_all { "gpu-" } else { "cpu-" },
            quant
        ),
        name: format!(
            "llama-server ({}, {}, {}K)",
            if f.gpu_all { "GPU" } else { "CPU" },
            f.quant,
            f.ctx / 1024
        ),
        card: f.chosen.as_ref().map(|h| h.repo.clone()),
        runtime: Runtime::LlamaServer,
        runner: Runner::Native,
        model: ModelSource::Hf {
            repo: f.build.clone(),
            revision: None,
            quant: Some(f.quant.clone()),
        },
        values,
        extra_args: vec![],
        env: BTreeMap::new(),
        sandbox: if f.sandbox {
            SandboxMode::Bwrap
        } else {
            SandboxMode::Off
        },
        preferred: false,
        served_model_name: f.served.clone(),
        labels: vec![],
    }
}

impl Screen {
    pub(super) fn flow_ui(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data) {
        match step(ui.ctx()) {
            Step::Find => self.find_ui(ui, model, data),
            Step::Variant => self.variant_ui(ui, model, data),
            Step::Machines => {
                self.minted_panel(ui, model, data);
                self.brokers_ui(ui, data);
                ui.add_space(12.0);
                self.library_ui(ui, model, data);
            }
            Step::Launch => {
                self.launch_ui(ui, model, data);
                if self.wizard.open {
                    ui.add_space(12.0);
                    self.wizard_ui(ui, model, data);
                }
            }
            Step::Running => self.running_ui(ui, data),
            Step::Routing => {
                self.key_panel(ui);
                self.providers_ui(ui, model, data);
            }
        }
    }

    /// The page header: the step's icon and title, and the machine the fit
    /// checks read, as a link to Machines.
    pub(super) fn flow_header(&mut self, ui: &mut egui::Ui, data: Option<&Data>) -> (bool, bool) {
        let p = palette(ui.ctx());
        let s = step(ui.ctx());
        let mut add_provider = false;
        let mut add_broker = false;
        let line = data.map(|d| {
            let ms = machines(d);
            primary(d, &ms, &self.flow.broker)
                .map(|m| format!("{} · {}", m.name, m.line()))
                .unwrap_or_else(|| "no broker linked".into())
        });
        kit::page_header(ui, s.icon(), s.title(), |ui| match s {
            Step::Machines => {
                add_broker = primary_button(ui, &icons::label(icons::PLUS, "Add broker")).clicked();
            }
            Step::Launch | Step::Routing => {
                add_provider =
                    kit::ghost_button(ui, &icons::label(icons::PLAY, "Start a saved profile"))
                        .clicked();
            }
            _ => {
                if let Some(l) = &line
                    && kit::link(ui, &icons::label(icons::CPU, l), p.cyan).clicked()
                {
                    set_step(ui.ctx(), Step::Machines);
                }
            }
        });
        (add_provider, add_broker)
    }

    fn search(&mut self, model: &Model) {
        let (q, t) = (self.flow.query.trim().to_string(), self.flow.task);
        self.flow.searched = Some((q.clone(), t));
        let slot = self.flow.results.clone();
        *slot.lock().unwrap() = None;
        model.act(move |_| async move {
            let r = search::search(&q, t).await;
            *slot.lock().unwrap() = Some(r.map_err(|e| format!("{e:#}")));
            Ok(None)
        });
    }

    fn find_ui(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data) {
        let p = palette(ui.ctx());
        if self.flow.searched.is_none() {
            self.search(model);
        }
        ui.label(
            RichText::new(
                "Search by what the model should do. Each result says whether it fits, which \
                 variant to download and which server runs it.",
            )
            .color(p.muted),
        );
        ui.add_space(4.0);
        let mut run = false;
        kit::section(
            ui,
            icons::MAGNIFYING_GLASS,
            "Find a model",
            false,
            |ui| {
                ui.label(RichText::new("Hugging Face").size(12.0).color(p.muted));
            },
            |ui| {
                ui.horizontal(|ui| {
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut self.flow.query)
                            .hint_text("coding, vision, gemma, or a Hugging Face repo id")
                            .desired_width((ui.available_width() - 260.0).max(240.0))
                            .min_size(egui::vec2(0.0, 30.0)),
                    );
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        run = true;
                    }
                    if primary_button(ui, &icons::label(icons::MAGNIFYING_GLASS, "Search"))
                        .clicked()
                    {
                        run = true;
                    }
                    if kit::toggle_chip(ui, "Fits this machine", self.flow.fits_only).clicked() {
                        self.flow.fits_only = !self.flow.fits_only;
                    }
                });
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(kit::caps("Task", p.muted));
                    for t in Task::ALL {
                        if kit::pill(ui, t.label(), self.flow.task == t).clicked()
                            && self.flow.task != t
                        {
                            self.flow.task = t;
                            run = true;
                        }
                    }
                });
            },
        );
        if run {
            self.search(model);
        }
        ui.add_space(12.0);
        let ms = machines(data);
        let m = primary(data, &ms, &self.flow.broker).cloned();
        let results = self.flow.results.lock().unwrap().clone();
        let mut hits = match results {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Asking Hugging Face").color(p.muted));
                });
                return;
            }
            Some(Err(e)) => {
                ui.colored_label(p.red, e);
                return;
            }
            Some(Ok(h)) => h,
        };
        search::rank(&mut hits, m.as_ref());
        if self.flow.fits_only && m.is_some() {
            hits.retain(|h| matches!(search::fit(h.params, m.as_ref()), Fit::Easy | Fit::Tight));
        }
        ui.horizontal(|ui| {
            let what = match &m {
                Some(m) if self.flow.fits_only => format!(" that fit {}", m.name),
                _ => String::new(),
            };
            ui.label(kit::caps(
                &format!(
                    "{} model{}{what}",
                    hits.len(),
                    if hits.len() == 1 { "" } else { "s" }
                ),
                p.muted,
            ));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new("Ranked by fit, then by downloads")
                        .size(12.0)
                        .color(p.muted),
                );
            });
        });
        ui.add_space(6.0);
        if hits.is_empty() {
            kit::empty(
                ui,
                icons::MAGNIFYING_GLASS,
                "No matches. Clear a filter, or paste a Hugging Face repo id.",
            );
            return;
        }
        let mut choose: Option<Hit> = None;
        let on_disk: Vec<String> = data
            .on_disk
            .iter()
            .map(|d| d.repo.to_ascii_lowercase())
            .collect();
        kit::Grid::new(340.0)
            .gap(16.0)
            .show(ui, hits.len(), |ui, i, w| {
                ui.set_width(w);
                ui.set_max_width(w);
                let h = &hits[i];
                let fit = search::fit(h.params, m.as_ref());
                let leaf = h.repo.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
                let downloaded = on_disk.iter().any(|d| d.contains(&leaf));
                kit::item_card(ui, i == 0 && fit == Fit::Easy, |ui| {
                    kit::card_head(
                        ui,
                        &h.name,
                        &format!(
                            "{} · {} · {} downloads",
                            h.maker,
                            params_label(h.params),
                            count_label(h.downloads)
                        ),
                        |ui| {
                            kit::chip(ui, &format!("● {}", fit.label()), fit_color(&p, fit));
                        },
                    );
                    ui.label(h.summary());
                    ui.horizontal_wrapped(|ui| {
                        for b in h.badges() {
                            kit::tag(ui, &b);
                        }
                    });
                    kit::inset(ui, |ui| {
                        ui.label(kit::caps(
                            if m.is_some() {
                                "Best for this machine"
                            } else {
                                "Usual choice"
                            },
                            p.muted,
                        ));
                        ui.label(search::recommend(h, fit, m.as_ref()));
                        ui.add(egui::Label::new(kit::mono(&h.repo, 12.0, p.muted)).truncate())
                            .on_hover_text(&h.repo);
                    });
                    ui.horizontal(|ui| {
                        if primary_button(ui, if downloaded { "Run again" } else { "Choose" })
                            .clicked()
                        {
                            choose = Some(h.clone());
                        }
                        if kit::link(ui, "Read the card", p.cyan).clicked() {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(format!(
                                "https://huggingface.co/{}",
                                h.repo
                            )));
                        }
                        if downloaded {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    kit::chip(
                                        ui,
                                        &icons::label(icons::CHECK_CIRCLE, "on disk"),
                                        p.green,
                                    );
                                },
                            );
                        }
                    });
                });
            });
        if let Some(h) = choose {
            self.choose(ui.ctx(), h);
        }
    }

    fn choose(&mut self, ctx: &egui::Context, h: Hit) {
        self.flow.served = served_name(&h.repo);
        if let Some(c) = h.context {
            self.flow.ctx = self.flow.ctx.min(c as u32);
        }
        self.flow.chosen = Some(h);
        self.flow.builds_for.clear();
        self.flow.build.clear();
        self.flow.quants_for.clear();
        self.flow.quant.clear();
        set_step(ctx, Step::Variant);
    }

    fn variant_ui(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data) {
        let p = palette(ui.ctx());
        let Some(h) = self.flow.chosen.clone() else {
            kit::empty(ui, icons::STACK, "Choose a model in Find a model first.");
            if kit::link(ui, "Find a model", p.cyan).clicked() {
                set_step(ui.ctx(), Step::Find);
            }
            return;
        };
        if kit::link(
            ui,
            &icons::label(icons::ARROW_LEFT, "Back to results"),
            p.cyan,
        )
        .clicked()
        {
            set_step(ui.ctx(), Step::Find);
        }
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(&h.name).size(22.0).strong());
            ui.label(kit::mono(&h.repo, 12.0, p.muted));
        });
        ui.label(RichText::new(h.summary()).color(p.muted));
        ui.add_space(8.0);
        let facts = [
            ("Parameters", params_label(h.params)),
            (
                "Context",
                h.context
                    .map(|c| format!("{}K tokens", c / 1024))
                    .unwrap_or_else(|| "from the build".into()),
            ),
            (
                "License",
                if h.license.is_empty() {
                    "not listed".into()
                } else {
                    h.license.clone()
                },
            ),
            ("Downloads", count_label(h.downloads)),
        ];
        kit::cell_grid(ui, facts.len(), 160.0, 4, |ui, i| {
            ui.label(kit::caps(facts[i].0, p.muted));
            ui.label(RichText::new(&facts[i].1).size(16.0).strong());
        });
        ui.add_space(12.0);

        // The builds: GGUF re-uploads (and the repository itself when it is one).
        if self.flow.builds_for != h.repo {
            self.flow.builds_for = h.repo.clone();
            let slot = self.flow.builds.clone();
            *slot.lock().unwrap() = None;
            let (repo, own) = (h.repo.clone(), h.clone());
            model.act(move |_| async move {
                let r = search::builds(&repo).await.map(|mut b| {
                    if own.own_gguf {
                        b.insert(0, own);
                    }
                    b
                });
                *slot.lock().unwrap() = Some(r.map_err(|e| format!("{e:#}")));
                Ok(None)
            });
        }
        let builds = self.flow.builds.lock().unwrap().clone();
        let ggufs: Vec<Hit> = match &builds {
            Some(Ok(b)) => b.iter().filter(|b| b.has("gguf")).cloned().collect(),
            _ => vec![],
        };
        let awqs: Vec<Hit> = match &builds {
            Some(Ok(b)) => b
                .iter()
                .filter(|b| b.has("awq") && !b.has("gguf"))
                .cloned()
                .collect(),
            _ => vec![],
        };
        if self.flow.build.is_empty()
            && let Some(g) = ggufs.first()
        {
            self.flow.build = g.repo.clone();
        }
        kit::section(
            ui,
            icons::PACKAGE,
            "1 · Which build",
            false,
            |_| {},
            |ui| match &builds {
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new("Looking for builds").color(p.muted));
                    });
                }
                Some(Err(e)) => {
                    ui.colored_label(p.red, e);
                }
                Some(Ok(_)) if ggufs.is_empty() => {
                    ui.label(
                        RichText::new(
                            "No GGUF build of this model on Hugging Face, so llama-server cannot \
                             run it. vLLM can serve the original or an AWQ build.",
                        )
                        .color(p.muted),
                    );
                }
                Some(Ok(_)) => {
                    ui.label(
                        RichText::new("GGUF builds for llama-server, most downloaded first.")
                            .size(13.0)
                            .color(p.muted),
                    );
                    ui.horizontal_wrapped(|ui| {
                        for g in &ggufs {
                            let label = format!("{} · {}", g.repo, count_label(g.downloads));
                            if kit::pick_chip(ui, &label, self.flow.build == g.repo, p.cyan)
                                .clicked()
                            {
                                self.flow.build = g.repo.clone();
                                self.flow.quant.clear();
                            }
                        }
                    });
                    if !awqs.is_empty() {
                        ui.label(
                            RichText::new(format!(
                                "AWQ builds for vLLM: {}",
                                awqs.iter()
                                    .map(|a| a.repo.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ))
                            .size(12.0)
                            .color(p.muted),
                        );
                    }
                }
            },
        );
        if self.flow.build.is_empty() {
            return;
        }

        // The quants of the chosen build.
        if self.flow.quants_for != self.flow.build {
            self.flow.quants_for = self.flow.build.clone();
            let slot = self.flow.quants.clone();
            *slot.lock().unwrap() = None;
            let repo = self.flow.build.clone();
            model.act(move |_| async move {
                let r = search::quants(&repo).await;
                *slot.lock().unwrap() = Some(r.map_err(|e| format!("{e:#}")));
                Ok(None)
            });
        }
        let ms = machines(data);
        let m = primary(data, &ms, &self.flow.broker).cloned();
        let quants = self.flow.quants.lock().unwrap().clone();
        if self.flow.quant.is_empty()
            && let Some(Ok(qs)) = &quants
        {
            self.flow.quant = qs
                .iter()
                .find(|q| q.tag == "Q4_K_M")
                .or_else(|| {
                    qs.iter()
                        .rev()
                        .find(|q| search::fit_bytes(q.bytes, m.as_ref()) == Fit::Easy)
                })
                .or(qs.first())
                .map(|q| q.tag.clone())
                .unwrap_or_default();
        }
        ui.add_space(12.0);
        kit::section(
            ui,
            icons::STACK,
            "2 · How much of the model",
            false,
            |ui| {
                ui.label(
                    RichText::new("Smaller downloads answer a little less well")
                        .size(12.0)
                        .color(p.muted),
                );
            },
            |ui| match &quants {
                None => {
                    ui.spinner();
                }
                Some(Err(e)) => {
                    ui.colored_label(p.red, e);
                }
                Some(Ok(qs)) => {
                    if qs.is_empty() {
                        ui.label(
                            RichText::new("This build has no GGUF files to download. Pick another build above.")
                                .color(p.muted),
                        );
                        return;
                    }
                    ui.horizontal(|ui| {
                        for (t, wd) in [("Variant", 240.0), ("Code", 110.0), ("Size", 80.0)] {
                            kit::fixed(ui, wd, egui::Label::new(kit::caps(t, p.muted)));
                        }
                        ui.label(kit::caps("On this machine", p.muted));
                    });
                    let common = ["Q3_K_M", "Q4_K_M", "Q5_K_M", "Q6_K", "Q8_0"];
                    let shown: Vec<&Quant> = qs
                        .iter()
                        .filter(|q| {
                            self.flow.all_quants
                                || common.contains(&q.tag.as_str())
                                || q.tag == self.flow.quant
                        })
                        .collect();
                    let hidden = qs.len() - shown.len();
                    for q in shown {
                        let fit = search::fit_bytes(q.bytes, m.as_ref());
                        let on = self.flow.quant == q.tag;
                        let (resp, _) = kit::list_row(ui, ("quant", &q.tag), on, |ui| {
                            ui.horizontal(|ui| {
                                let (name, note) = q.quality();
                                kit::fixed(
                                    ui,
                                    240.0,
                                    egui::Label::new(
                                        RichText::new(format!("{name} · {note}")).strong(),
                                    )
                                    .truncate(),
                                );
                                kit::fixed(
                                    ui,
                                    110.0,
                                    egui::Label::new(kit::mono(&q.tag, 12.0, p.muted)),
                                );
                                kit::fixed(ui, 80.0, egui::Label::new(search::gb(q.bytes)));
                                kit::chip(ui, &format!("● {}", fit.label()), fit_color(&p, fit));
                            });
                        });
                        if resp.clicked() {
                            self.flow.quant = q.tag.clone();
                        }
                    }
                    if hidden > 0 && ui.link(format!("Show all {} variants", qs.len())).clicked() {
                        self.flow.all_quants = true;
                    } else if self.flow.all_quants && ui.link("Show the common ones").clicked() {
                        self.flow.all_quants = false;
                    }
                }
            },
        );
        ui.add_space(12.0);
        let caps_of = |id: &str| data.brokers.iter().find(|b| b.id == id).map(|b| &b.caps);
        let broker_id = m.as_ref().map(|m| m.node.clone()).unwrap_or_default();
        kit::section(
            ui,
            icons::CPU,
            "3 · Which server runs it",
            false,
            |_| {},
            |ui| {
                let runtimes: Vec<(String, bool, String)> = caps_of(&broker_id)
                    .map(|c| {
                        c.runtimes
                            .iter()
                            .map(|r| (r.id.clone(), r.installed, r.version.clone()))
                            .collect()
                    })
                    .unwrap_or_default();
                kit::Grid::new(260.0).show(ui, 3, |ui, i, w| {
                    ui.set_width(w);
                    let (id, title, note, fits) = [
                        (
                            "llama-server",
                            "llama-server",
                            "Runs this GGUF build on the GPU (Vulkan, CUDA, Metal) or CPU.",
                            true,
                        ),
                        (
                            "vllm-rocm",
                            "vLLM",
                            "Needs the original or an AWQ build; fastest on big GPUs.",
                            !awqs.is_empty(),
                        ),
                        (
                            "ollama",
                            "ollama",
                            "Runs GGUF by its own tag; set up from Machines.",
                            false,
                        ),
                    ][i];
                    let installed = runtimes.iter().find(|r| r.0.starts_with(id));
                    kit::tile(ui, i == 0, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(title).strong());
                            if i == 0 {
                                kit::chip(ui, "recommended", p.green);
                            }
                        });
                        ui.label(RichText::new(note).size(13.0).color(p.muted));
                        match installed {
                            Some((_, true, v)) => {
                                kit::chip(ui, &format!("installed {v}"), p.green);
                            }
                            Some((_, false, _)) | None if fits => {
                                kit::chip(ui, "not installed", p.muted);
                            }
                            _ => {
                                kit::chip(ui, "not for this build", p.muted);
                            }
                        }
                    });
                });
            },
        );
        ui.add_space(12.0);
        let quant = quants
            .as_ref()
            .and_then(|q| q.as_ref().ok())
            .and_then(|qs| qs.iter().find(|q| q.tag == self.flow.quant))
            .cloned();
        let mut go_launch = false;
        kit::section(
            ui,
            icons::BELL,
            "Ready to set up",
            true,
            |_| {},
            |ui| {
                let Some(q) = &quant else {
                    ui.label(RichText::new("Pick a variant above.").color(p.muted));
                    return;
                };
                ui.label(format!(
                    "{} · {} ({}) · {} · llama-server",
                    h.name,
                    q.quality().0,
                    q.tag,
                    search::gb(q.bytes)
                ));
                ui.horizontal_wrapped(|ui| {
                    ui.label(kit::caps("Broker", p.muted));
                    for b in &data.brokers {
                        let label =
                            format!("{}{}", b.name, if b.online { "" } else { " (offline)" });
                        let on = self.flow.broker == b.id
                            || (self.flow.broker.is_empty() && b.id == broker_id);
                        if kit::pick_chip(ui, &label, on, p.cyan).clicked() {
                            self.flow.broker = b.id.clone();
                        }
                    }
                    if data.brokers.is_empty() {
                        ui.label(
                            RichText::new("No broker yet: add one in Machines.").color(p.muted),
                        );
                    }
                });
                ui.horizontal(|ui| {
                    let node = if self.flow.broker.is_empty() {
                        broker_id.clone()
                    } else {
                        self.flow.broker.clone()
                    };
                    let can = !node.is_empty();
                    if ui
                        .add_enabled(
                            can,
                            egui::Button::new(icons::label(
                                icons::DOWNLOAD_SIMPLE,
                                &format!("Download {}", search::gb(q.bytes)),
                            )),
                        )
                        .on_hover_text(
                            "Saves the card on Keleustes, then asks the broker what it would fetch",
                        )
                        .clicked()
                    {
                        self.flow.broker = node.clone();
                        self.library.broker = node.clone();
                        self.library.repo = self.flow.build.clone();
                        self.library.typed.clear();
                        let slot = self.library.preview.clone();
                        *slot.lock().unwrap() = None;
                        let pull = models::Pull {
                            node_id: node.clone(),
                            repo: self.flow.build.clone(),
                            revision: String::new(),
                            format: "gguf".into(),
                            quant: q.tag.clone(),
                        };
                        let repo = self.flow.build.clone();
                        model.act(move |m| async move {
                            // Keep the card, so the screens work while the broker is away.
                            let _ = models::fetch_card(m.core(), &node, &repo, "", false, origin())
                                .await;
                            let r =
                                models::preview_pull(m.core(), &pull, origin())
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
                    if primary_button(ui, &icons::label(icons::GEAR_SIX, "Set up launch")).clicked()
                    {
                        go_launch = true;
                    }
                });
                self.pull_confirm(ui, model, data);
            },
        );
        if go_launch {
            if self.flow.broker.is_empty() {
                self.flow.broker = broker_id;
            }
            set_step(ui.ctx(), Step::Launch);
        }
    }

    /// The typed confirmation for a previewed pull.
    fn pull_confirm(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data) {
        let p = palette(ui.ctx());
        let preview = self.library.preview.lock().unwrap().clone();
        match preview {
            Some(Err(e)) => {
                ui.colored_label(p.red, e);
            }
            Some(Ok((id, v))) => {
                let bytes = v["bytes"].as_u64().unwrap_or(0);
                let broker = data
                    .brokers
                    .iter()
                    .find(|b| b.id == self.library.broker)
                    .map(|b| b.name.clone())
                    .unwrap_or_default();
                ui.label(format!(
                    "{} into {}",
                    search::gb(bytes),
                    v["dest"].as_str().unwrap_or("")
                ));
                ui.horizontal(|ui| {
                    kit::field(ui, &format!("Type {broker} to confirm"), |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.library.typed)
                                .desired_width(160.0),
                        )
                    });
                    if ui
                        .add_enabled(
                            !broker.is_empty() && self.library.typed == broker,
                            egui::Button::new(icons::label(icons::DOWNLOAD_SIMPLE, "Download")),
                        )
                        .clicked()
                    {
                        let typed = self.library.typed.clone();
                        model.act(move |m| async move {
                            models::confirm(m.core(), &id, &typed, origin()).await?;
                            Ok(Some(Notice::Info(
                                "Download started; progress shows under Running".into(),
                            )))
                        });
                        *self.library.preview.lock().unwrap() = None;
                        self.library.typed.clear();
                    }
                });
            }
            None => {}
        }
    }

    fn launch_ui(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data) {
        let p = palette(ui.ctx());
        let Some(h) = self.flow.chosen.clone() else {
            kit::empty(
                ui,
                icons::GEAR_SIX,
                "Choose a model and a variant first, or start a saved profile.",
            );
            if kit::link(ui, "Find a model", p.cyan).clicked() {
                set_step(ui.ctx(), Step::Find);
            }
            return;
        };
        if self.flow.build.is_empty() || self.flow.quant.is_empty() {
            kit::empty(ui, icons::STACK, "Pick a variant first.");
            if kit::link(ui, "Variant and server", p.cyan).clicked() {
                set_step(ui.ctx(), Step::Variant);
            }
            return;
        }
        if kit::link(
            ui,
            &icons::label(icons::ARROW_LEFT, "Back to variant"),
            p.cyan,
        )
        .clicked()
        {
            set_step(ui.ctx(), Step::Variant);
        }
        let ms = machines(data);
        let m = primary(data, &ms, &self.flow.broker).cloned();
        let broker = data
            .brokers
            .iter()
            .find(|b| Some(&b.id) == m.as_ref().map(|m| &m.node));
        ui.label(
            RichText::new(format!(
                "{} · {} · llama-server · {}",
                h.name,
                self.flow.quant,
                m.as_ref().map(|m| m.name.as_str()).unwrap_or("no broker")
            ))
            .color(p.muted),
        );
        ui.add_space(6.0);
        let max_ctx = h.context.unwrap_or(131_072) as u32;
        kit::section(
            ui,
            icons::GEAR_SIX,
            "Basics",
            false,
            |_| {},
            |ui| {
                kit::field(ui, "Name clients call", |ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.flow.served).desired_width(260.0))
                });
                ui.label(
                RichText::new(
                    "Stays the same when you switch variant or server, so Belai hosts keep working.",
                )
                .size(12.0)
                .color(p.muted),
            );
                ui.add_space(6.0);
                ui.label(kit::caps("How much text it remembers (context)", p.muted));
                ui.horizontal_wrapped(|ui| {
                    for (n, note) in [
                        (8_192u32, "short chats"),
                        (32_768, "documents"),
                        (131_072, "long work"),
                        (262_144, "the most"),
                    ] {
                        if n > max_ctx {
                            continue;
                        }
                        let kv = h
                            .params
                            .map(|pp| search::kv_bytes(pp, n as u64))
                            .unwrap_or(0);
                        let label = format!("{}K · {note} · {}", n / 1024, search::gb(kv));
                        if kit::pill(ui, &label, self.flow.ctx == n).clicked() {
                            self.flow.ctx = n;
                        }
                    }
                });
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(kit::caps("Run on", p.muted));
                    if kit::pill(ui, "GPU (fastest)", self.flow.gpu_all).clicked() {
                        self.flow.gpu_all = true;
                    }
                    if kit::pill(ui, "CPU only", !self.flow.gpu_all).clicked() {
                        self.flow.gpu_all = false;
                    }
                    ui.add_space(16.0);
                    ui.label(kit::caps("Requests at once", p.muted));
                    for n in [1u32, 2, 4] {
                        if kit::pill(ui, &n.to_string(), self.flow.parallel == n).clicked() {
                            self.flow.parallel = n;
                        }
                    }
                });
            },
        );
        ui.add_space(12.0);
        let bwrap = broker.is_some_and(|b| b.caps.sandbox);
        kit::section(
            ui,
            icons::SHIELD_CHECK,
            "Safety and reach",
            false,
            |_| {},
            |ui| {
                ui.add_enabled_ui(bwrap, |ui| {
                    ui.checkbox(&mut self.flow.sandbox, "Run in the sandbox (bubblewrap)");
                });
                ui.label(
                RichText::new(if bwrap {
                    "Read-only system and model files, a private /tmp, no home directory, only the \
                     GPU device passed through. If bubblewrap stops working the server will not \
                     start unsandboxed."
                } else {
                    "This broker reported no working bubblewrap, so the sandbox is not offered."
                })
                .size(12.0)
                .color(p.muted),
            );
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(kit::caps("Who can reach it", p.muted));
                    for (r, label) in [
                        ("auto", "Direct when reachable, else the relay"),
                        ("direct", "Direct HTTP only"),
                        ("relay", "Through Keleustes only"),
                    ] {
                        if kit::pill(ui, label, self.flow.reach == r).clicked() {
                            self.flow.reach = r.into();
                        }
                    }
                });
            },
        );
        ui.add_space(12.0);
        let q_bytes = self
            .flow
            .quants
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .and_then(|qs| {
                qs.iter()
                    .find(|q| q.tag == self.flow.quant)
                    .map(|q| q.bytes)
            })
            .unwrap_or(0);
        let kv = h
            .params
            .map(|pp| search::kv_bytes(pp, self.flow.ctx as u64))
            .unwrap_or(0);
        kit::section(
            ui,
            icons::GAUGE,
            "Will it fit",
            false,
            |_| {},
            |ui| {
                let need = q_bytes + kv;
                let (room, wher) = match (&m, self.flow.gpu_all) {
                    (Some(m), true) if m.gpu.is_some() => {
                        let (n, _, free, _) = m.gpu.clone().unwrap();
                        (free, n)
                    }
                    (Some(m), _) => (m.ram_free.max(m.ram_total / 2), "RAM".to_string()),
                    _ => (0, String::new()),
                };
                if room == 0 {
                    ui.label(
                        RichText::new("No broker has reported its hardware yet.").color(p.muted),
                    );
                } else {
                    let ok = need as f64 <= room as f64 * 0.9;
                    ui.label(
                        RichText::new(format!(
                            "{} · {} of {} free on {wher}",
                            if ok { "Yes" } else { "No" },
                            search::gb(need),
                            search::gb(room)
                        ))
                        .size(18.0)
                        .strong()
                        .color(if ok { p.green } else { p.red }),
                    );
                    kit::meter(
                        ui,
                        (need as f32 / room as f32).min(1.0),
                        if ok { p.gold } else { p.red },
                    );
                }
                ui.label(format!("Model weights {}", search::gb(q_bytes)));
                ui.label(format!(
                    "Context memory for {}K · {}",
                    self.flow.ctx / 1024,
                    search::gb(kv)
                ));
            },
        );
        ui.add_space(12.0);
        let profile = profile_from(&self.flow);
        let plan = profile.plan(&PlanContext::loopback(
            profile.runtime.preset().default_port,
        ));
        kit::section(
            ui,
            icons::TERMINAL,
            "Command the broker runs",
            false,
            |ui| {
                if let Ok(pl) = &plan
                    && kit::link(ui, &icons::label(icons::COPY, "Copy"), p.cyan).clicked()
                {
                    ui.ctx().copy_text(pl.display());
                }
            },
            |ui| match &plan {
                Ok(pl) => {
                    kit::inset(ui, |ui| {
                        ui.add(egui::Label::new(kit::mono(&pl.display(), 12.0, p.text)).wrap());
                    });
                }
                Err(e) => {
                    ui.colored_label(p.red, format!("{e:#}"));
                }
            },
        );
        ui.add_space(12.0);
        let node = m.as_ref().map(|m| m.node.clone()).unwrap_or_default();
        let saving = self.flow.saving.lock().unwrap().clone();
        let mut started = false;
        kit::section(
            ui,
            icons::BELL,
            "Start",
            true,
            |_| {},
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(kit::caps("Broker", p.muted));
                    for b in &data.brokers {
                        let label =
                            format!("{}{}", b.name, if b.online { "" } else { " (offline)" });
                        if kit::pick_chip(ui, &label, node == b.id, p.cyan).clicked() {
                            self.flow.broker = b.id.clone();
                        }
                    }
                });
                ui.label(
                    RichText::new(format!("Saved as launch profile {}", profile.id))
                        .size(12.0)
                        .color(p.muted),
                );
                let ready =
                    plan.is_ok() && providers::valid_id(&self.flow.served) && !node.is_empty();
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            plan.is_ok(),
                            egui::Button::new(icons::label(icons::FLOPPY_DISK, "Save profile")),
                        )
                        .clicked()
                    {
                        let (prof, slot) = (profile.clone(), self.flow.saving.clone());
                        model.act(move |m| async move {
                            let r = providers::save_profile(m.core(), &prof)
                                .await
                                .map(|_| format!("Saved launch profile {}", prof.id));
                            *slot.lock().unwrap() = Some(r.map_err(|e| format!("{e:#}")));
                            Ok(None)
                        });
                    }
                    if ui
                        .add_enabled(
                            ready,
                            egui::Button::new(
                                RichText::new(icons::label(icons::PLAY, "Save and start"))
                                    .color(p.on_gold),
                            )
                            .fill(p.gold),
                        )
                        .clicked()
                    {
                        let prof = profile.clone();
                        let input = ProviderInput {
                            id: self.flow.served.clone(),
                            name: h.name.clone(),
                            node_id: node.clone(),
                            profile_id: prof.id.clone(),
                            reach: self.flow.reach.clone(),
                        };
                        let (key, slot) = (self.key_once.clone(), self.flow.saving.clone());
                        model.act(move |m| async move {
                            let r = async {
                                providers::save_profile(m.core(), &prof).await?;
                                let (pv, k) = providers::save(m.core(), input).await?;
                                if let Some(k) = k {
                                    *key.lock().unwrap() = Some((pv.id.clone(), k));
                                }
                                providers::enable(m.core(), &pv.id).await?;
                                anyhow::Ok(format!("{} is starting on its broker", pv.id))
                            }
                            .await;
                            *slot.lock().unwrap() = Some(r.map_err(|e| format!("{e:#}")));
                            Ok(None)
                        });
                        started = true;
                    }
                });
                match &saving {
                    Some(Ok(s)) => {
                        ui.colored_label(p.green, s);
                    }
                    Some(Err(e)) => {
                        ui.colored_label(p.red, e);
                    }
                    None => {}
                }
            },
        );
        if started {
            self.focus(&node);
            set_step(ui.ctx(), Step::Running);
        }
    }

    fn running_ui(&mut self, ui: &mut egui::Ui, data: &Data) {
        let p = palette(ui.ctx());
        if self.log_node.lock().unwrap().0.is_empty()
            && let Some(b) = data
                .brokers
                .iter()
                .find(|b| b.online)
                .or(data.brokers.first())
        {
            self.focus(&b.id.clone());
        }
        let servers: Vec<_> = data
            .brokers
            .iter()
            .flat_map(|b| b.status.servers.iter().map(move |s| (b, s)))
            .collect();
        let downloads: Vec<_> = data
            .brokers
            .iter()
            .flat_map(|b| b.status.downloads.iter().map(move |d| (b, d)))
            .filter(|(_, d)| d.state != "done")
            .collect();
        if servers.is_empty() && downloads.is_empty() {
            kit::empty(
                ui,
                icons::PULSE,
                "Nothing running. Start a model from Launch settings.",
            );
        }
        for (b, d) in &downloads {
            kit::section(
                ui,
                icons::DOWNLOAD_SIMPLE,
                &format!("Downloading on {}", b.name),
                false,
                |_| {},
                |ui| {
                    ui.label(format!("{} · {}", d.repo, d.file));
                    let frac = if d.total > 0 {
                        d.bytes as f32 / d.total as f32
                    } else {
                        0.0
                    };
                    kit::meter(ui, frac, p.cyan);
                    ui.label(
                        RichText::new(format!(
                            "{} of {} · {}{}",
                            search::gb(d.bytes),
                            search::gb(d.total),
                            d.state,
                            if d.error.is_empty() {
                                String::new()
                            } else {
                                format!(" · {}", d.error)
                            }
                        ))
                        .size(12.0)
                        .color(p.muted),
                    );
                },
            );
            ui.add_space(12.0);
        }
        for (b, s) in &servers {
            let color = super::server_color(&p, &s.state);
            kit::section(
                ui,
                icons::PULSE,
                &format!("{} on {}", s.served_model_name, b.name),
                s.state == "crashed",
                |ui| {
                    if s.sandboxed {
                        kit::chip(ui, &icons::label(icons::SHIELD_CHECK, "sandbox"), p.cyan);
                    }
                    kit::chip(ui, &format!("● {}", s.state), color);
                },
                |ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} · profile {} · port {} · pid {}{}",
                            s.runtime,
                            s.profile_id,
                            s.port,
                            s.pid,
                            if s.last_error_class.is_empty() {
                                String::new()
                            } else {
                                format!(" · last error: {}", s.last_error_class)
                            }
                        ))
                        .size(12.0)
                        .color(p.muted),
                    );
                    if s.state == "loading" {
                        kit::meter(ui, s.load_pct as f32 / 100.0, p.gold);
                    }
                    let kpis = [
                        ("Speed", format!("{:.1} tok/s", s.tok_s), "median"),
                        ("First token", format!("{} ms", s.ttft_p50_ms), "median"),
                        ("Requests", s.requests.to_string(), "since start"),
                        ("Errors", s.errors.to_string(), "since start"),
                        (
                            "Queue",
                            format!("{} / {}", s.queued, s.in_flight),
                            "waiting / running",
                        ),
                        ("Context", format!("{}K", s.max_model_len / 1024), "tokens"),
                    ];
                    kit::Grid::new(150.0).show(ui, kpis.len(), |ui, i, w| {
                        let (l, v, n) = &kpis[i];
                        kit::kpi_tile(ui, w, icons::GAUGE, l, v, Some(n), None);
                    });
                },
            );
            ui.add_space(12.0);
        }
        self.logs_ui(ui, data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn served_names_are_plain() {
        assert_eq!(served_name("google/gemma-4-E4B-it"), "gemma-4-e4b");
        assert_eq!(served_name("unsloth/gemma-4-E4B-it-GGUF"), "gemma-4-e4b");
        assert_eq!(served_name("Qwen/Qwen3.8-27B"), "qwen3-8-27b");
        assert!(providers::valid_id(&served_name(
            "HuggingFaceTB/SmolLM2-135M-Instruct"
        )));
    }

    #[test]
    fn a_chosen_variant_makes_a_valid_profile() {
        let f = Flow {
            chosen: Some(Hit {
                repo: "google/gemma-4-E4B-it".into(),
                ..Default::default()
            }),
            build: "unsloth/gemma-4-E4B-it-GGUF".into(),
            quant: "Q4_K_M".into(),
            served: "gemma-4-e4b".into(),
            ctx: 131_072,
            parallel: 2,
            ..Default::default()
        };
        let prof = profile_from(&f);
        prof.validate().unwrap();
        let plan = prof.plan(&PlanContext::loopback(18421)).unwrap().display();
        assert!(plan.contains("unsloth/gemma-4-E4B-it-GGUF"), "{plan}");
        assert!(plan.contains("131072"), "{plan}");
        assert!(plan.contains("gemma-4-e4b"), "{plan}");
        assert_eq!(prof.id, "gemma-4-e4b-llama-gpu-q4km");
    }

    #[test]
    fn steps_are_listed_once_in_order() {
        assert_eq!(Step::ALL.len(), 6);
        assert_eq!(Step::ALL[0], Step::default());
    }
}
