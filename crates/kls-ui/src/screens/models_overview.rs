//! The Local models overview: each machine's memory, the models loaded now
//! (each with Unload and when it unloads by itself), and what is on disk but
//! not loaded (each with Load). The broker behind a machine stays out of
//! the way until something is wrong; its panel is `models_machine.rs`.

use super::load::Pick;
use super::{BrokerView, Data, Screen, gib, name_in};
use crate::icons;
use crate::kit;
use crate::kit::field::Field;
use crate::model::{Model, Notice};
use crate::theme::{Palette, palette};
use egui::{Color32, RichText, Sense, vec2};
use kls_core::llm::models;
use kls_core::llm::status::ModelServer;
use kls_core::llm::{idle, power, providers, rollout};

/// A model in memory now: a server an online broker reports.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Loaded {
    pub provider: String,
    /// The provider's name, else the served model name.
    pub name: String,
    pub node: String,
    pub machine: String,
    /// Whether a provider of that id is on this broker. A server without one
    /// (its provider removed or moved) can still be unloaded.
    pub known: bool,
    pub server: ModelServer,
    /// Minutes idle before it unloads by itself; 0 never.
    pub limit: u32,
}

impl Loaded {
    /// What it holds and where: GPU memory when the broker measured some,
    /// else resident memory; None when neither was reported.
    pub fn held(&self) -> Option<(u64, &'static str)> {
        if self.server.vram_bytes > 0 {
            Some((self.server.vram_bytes, "VRAM"))
        } else if self.server.mem_bytes > 0 {
            Some((self.server.mem_bytes, "RAM"))
        } else {
            None
        }
    }

    /// Bytes it would give back if unloaded, on the GPU or in RAM.
    fn frees(&self, gpu: bool) -> u64 {
        if gpu {
            self.server.vram_bytes
        } else {
            self.server.mem_bytes
        }
    }
}

/// Every model loaded now, on the brokers that are online. An offline
/// broker's last frame says what ran then, not what holds memory now.
pub(super) fn loaded(d: &Data) -> Vec<Loaded> {
    let mut out = Vec::new();
    for b in d.brokers.iter().filter(|b| b.online) {
        for s in b.status.servers.iter().filter(|s| s.state != "stopped") {
            let p = d
                .providers
                .iter()
                .find(|p| p.id == s.provider_id && p.node_id == b.id);
            out.push(Loaded {
                provider: s.provider_id.clone(),
                name: p.map_or_else(|| s.served_model_name.clone(), |p| p.name.clone()),
                node: b.id.clone(),
                machine: b.name.clone(),
                known: p.is_some(),
                server: s.clone(),
                limit: d.idle.get(&s.provider_id).copied().unwrap_or(0),
            });
        }
    }
    out
}

/// A machine's memory: the GPU's (summed over its GPUs) and RAM, each as
/// (total, used, held by models).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Memory {
    pub vram: (u64, u64, u64),
    pub ram: (u64, u64, u64),
}

impl Memory {
    pub fn has_gpu(&self) -> bool {
        self.vram.0 > 0
    }
    /// Free bytes where models run: the GPU when there is one, else RAM.
    pub fn free(&self) -> u64 {
        let (t, u, _) = if self.has_gpu() { self.vram } else { self.ram };
        t.saturating_sub(u)
    }
}

pub(super) fn memory(b: &BrokerView) -> Memory {
    let gpus = if b.status.gpus.is_empty() {
        &b.caps.gpus
    } else {
        &b.status.gpus
    };
    let vt: u64 = gpus.iter().map(|g| g.vram_total).sum();
    let vf: u64 = gpus.iter().map(|g| g.vram_free).sum();
    let live = b.status.servers.iter().filter(|s| s.state != "stopped");
    let (vm, rm) = live.fold((0, 0), |(v, r), s| (v + s.vram_bytes, r + s.mem_bytes));
    let rt = b.caps.ram_bytes;
    let ru = if rt > 0 && b.status.ram_free > 0 {
        rt.saturating_sub(b.status.ram_free)
    } else {
        0
    };
    Memory {
        vram: (vt, vt.saturating_sub(vf), vm.min(vt)),
        ram: (rt, ru, rm.min(rt)),
    }
}

/// Whether a model of `need` bytes fits on a machine now.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Fit {
    Fits,
    /// It fits once these providers are unloaded (largest first).
    AfterUnload(Vec<String>),
    /// It does not fit even with everything unloaded: this many bytes over,
    /// which a GPU machine puts in RAM, slowly.
    Over(u64),
    /// The file's size or the machine's memory is not known.
    Unknown,
    Offline,
}

/// Weights plus room for the context and the runtime: the estimate a fit
/// is judged on when only the file's size is known.
pub(super) fn need(bytes: u64) -> u64 {
    bytes + bytes / 6
}

pub(super) fn fit(need: Option<u64>, b: &BrokerView, here: &[&Loaded]) -> Fit {
    if !b.online {
        return Fit::Offline;
    }
    let m = memory(b);
    let total = if m.has_gpu() { m.vram.0 } else { m.ram.0 };
    let Some(need) = need.filter(|n| *n > 0 && total > 0) else {
        return Fit::Unknown;
    };
    let mut room = m.free();
    if need <= room {
        return Fit::Fits;
    }
    let mut by_size: Vec<&&Loaded> = here.iter().collect();
    by_size.sort_by_key(|l| std::cmp::Reverse(l.frees(m.has_gpu())));
    let mut out = Vec::new();
    for l in by_size {
        let f = l.frees(m.has_gpu());
        if f == 0 {
            continue;
        }
        room += f;
        out.push(l.provider.clone());
        if need <= room {
            return Fit::AfterUnload(out);
        }
    }
    Fit::Over(need - room)
}

impl Fit {
    pub fn word(&self, gpu: bool) -> String {
        match self {
            Fit::Fits => "fits".into(),
            Fit::AfterUnload(_) => "fits after unload".into(),
            Fit::Over(n) if gpu => format!("spills {} to RAM, slow", gib(*n)),
            Fit::Over(n) => format!("{} short", gib(*n)),
            Fit::Unknown => "size unknown".into(),
            Fit::Offline => "machine offline".into(),
        }
    }

    pub fn color(&self, p: &Palette) -> Color32 {
        match self {
            Fit::Fits | Fit::AfterUnload(_) => p.green,
            Fit::Over(_) => p.amber,
            Fit::Unknown | Fit::Offline => p.muted,
        }
    }

    pub fn glyph(&self) -> &'static str {
        match self {
            Fit::Fits | Fit::AfterUnload(_) => "●",
            Fit::Over(_) => "▲",
            Fit::Unknown | Fit::Offline => "○",
        }
    }
}

/// What can be loaded: a provider that is off, or a file on disk that no
/// provider uses yet.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Shelf {
    pub pick: Option<Pick>,
    pub title: String,
    /// The repository, or the served name and settings.
    pub sub: String,
    pub node: String,
    pub machine: String,
    pub online: bool,
    pub bytes: Option<u64>,
    /// The file on disk, `repo@revision`, when there is one.
    pub file: Option<String>,
    /// For a file no launch settings use: its repository, to set it up.
    pub setup: Option<String>,
}

pub(super) fn shelf(d: &Data) -> Vec<Shelf> {
    let live = loaded(d);
    let name_of = |node: &str| {
        d.brokers
            .iter()
            .find(|b| b.id == node)
            .map_or(("removed machine".to_string(), false), |b| {
                (b.name.clone(), b.online)
            })
    };
    let mut out = Vec::new();
    let mut used_files = Vec::new();
    for p in &d.providers {
        if live.iter().any(|l| l.provider == p.id) {
            continue;
        }
        let prof = d.profiles.iter().find(|x| x.id == p.profile_id);
        let file = prof.and_then(|prof| {
            d.on_disk
                .iter()
                .find(|f| f.node_id == p.node_id && models::uses(prof, &f.repo))
        });
        if let Some(f) = file {
            used_files.push((f.node_id.clone(), f.key.clone()));
        }
        let (machine, online) = name_of(&p.node_id);
        out.push(Shelf {
            pick: Some(Pick::Saved(p.id.clone())),
            title: p.name.clone(),
            sub: format!(
                "{} · {}",
                p.served_model_name,
                prof.map_or(p.profile_id.as_str(), |x| x.name.as_str())
            ),
            node: p.node_id.clone(),
            machine,
            online,
            bytes: file.map(|f| f.bytes),
            file: file.map(|f| f.key.clone()),
            setup: None,
        });
    }
    for f in &d.on_disk {
        if !f.in_use.is_empty() || used_files.contains(&(f.node_id.clone(), f.key.clone())) {
            continue;
        }
        let prof = d.profiles.iter().find(|x| models::uses(x, &f.repo));
        let (machine, online) = name_of(&f.node_id);
        out.push(Shelf {
            pick: prof.map(|x| Pick::Profile(x.id.clone())),
            title: kls_core::llm::search::friendly_name(&f.repo),
            sub: f.repo.clone(),
            node: f.node_id.clone(),
            machine,
            online,
            bytes: Some(f.bytes),
            file: Some(f.key.clone()),
            setup: prof.is_none().then(|| f.repo.clone()),
        });
    }
    out
}

/// "idle 22 min", "busy", "loading 40%".
fn state_word(s: &ModelServer) -> (String, &'static str) {
    match s.state.as_str() {
        "ready" if s.in_flight + s.queued > 0 => ("serving".into(), "green"),
        "ready" if s.idle_ms >= 60_000 => (format!("idle {}", minutes(s.idle_ms)), "muted"),
        "ready" => ("ready".into(), "green"),
        "loading" if s.load_pct > 0 => (format!("loading {}%", s.load_pct), "gold"),
        "loading" | "starting" => (s.state.clone(), "gold"),
        "degraded" => ("degraded".into(), "amber"),
        "crashed" => ("crashed".into(), "red"),
        other => (other.into(), "muted"),
    }
}

fn minutes(ms: u64) -> String {
    let m = ms / 60_000;
    if m >= 120 {
        format!("{} h", m / 60)
    } else {
        format!("{m} min")
    }
}

/// When an idle model unloads by itself, for its facts line.
fn unloads_in(l: &Loaded) -> Option<String> {
    if l.limit == 0 || l.server.state != "ready" || l.server.in_flight + l.server.queued > 0 {
        return None;
    }
    let left = (u64::from(l.limit) * 60_000).saturating_sub(l.server.idle_ms);
    Some(if left < 60_000 {
        "unloads within a minute".into()
    } else {
        format!("unloads in {}", minutes(left))
    })
}

fn tone(p: &Palette, t: &str) -> Color32 {
    match t {
        "green" => p.green,
        "gold" => p.gold_text,
        "amber" => p.amber,
        "red" => p.red,
        _ => p.muted,
    }
}

/// A 12px bar: `parts` (bytes, colour) laid left to right over `total`.
fn stack_bar(ui: &mut egui::Ui, total: u64, parts: &[(u64, Color32)]) {
    let p = palette(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 12.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, p.panel2);
    if total == 0 {
        return;
    }
    let mut x = rect.left();
    for (b, c) in parts {
        let w = rect.width() * (*b as f32 / total as f32).clamp(0.0, 1.0);
        let w = w.min(rect.right() - x);
        if w <= 0.0 {
            continue;
        }
        let r = egui::Rect::from_min_size(egui::pos2(x, rect.top()), vec2(w, rect.height()));
        ui.painter().rect_filled(r, 0.0, *c);
        x += w;
    }
}

fn swatch(ui: &mut egui::Ui, c: Color32, text: &str) {
    let p = palette(ui.ctx());
    let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
    ui.painter().rect_filled(r, 0.0, c);
    ui.label(RichText::new(text).size(12.0).color(p.muted));
}

/// One memory bar with its caps label and "x of y used".
fn memory_bar(
    ui: &mut egui::Ui,
    label: &str,
    (total, used, models): (u64, u64, u64),
    model_c: Color32,
) {
    let p = palette(ui.ctx());
    ui.horizontal(|ui| {
        ui.label(kit::caps(label, p.muted));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(format!("{} of {} used", gib(used), gib(total)))
                    .size(12.0)
                    .color(p.muted),
            );
        });
    });
    let other = used.saturating_sub(models);
    stack_bar(ui, total, &[(models, model_c), (other, p.line_strong())]);
}

/// The Unload button: the main action on a loaded model, in the text colour
/// so it never reads as Load's gold.
fn unload_button(ui: &mut egui::Ui, busy: bool) -> egui::Response {
    let p = palette(ui.ctx());
    let text = if busy { "Unloading…" } else { "Unload" };
    ui.add_enabled(
        !busy,
        egui::Button::new(
            RichText::new(icons::label(icons::STOP, text))
                .color(p.bg)
                .strong(),
        )
        .fill(p.text)
        .min_size(vec2(0.0, 32.0)),
    )
}

impl Screen {
    pub(super) fn overview_ui(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data) {
        let live = loaded(data);
        self.unloading
            .retain(|id| live.iter().any(|l| &l.provider == id));
        self.unlisted_ui(ui, data);
        self.machines_ui(ui, model, data, &live);
        ui.add_space(14.0);
        self.loaded_ui(ui, model, data, &live);
        ui.add_space(14.0);
        self.shelf_ui(ui, model, data, &live);
    }

    fn machines_ui(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data, live: &[Loaded]) {
        let p = palette(ui.ctx());
        let mut add = false;
        kit::section(
            ui,
            icons::CPU,
            "Machines",
            false,
            |ui| add = kit::link(ui, &icons::label(icons::PLUS, "Add machine"), p.cyan).clicked(),
            |ui| {
                if data.brokers.is_empty() {
                    kit::empty(
                        ui,
                        icons::CPU,
                        "No machine yet. Add machine gives you the command that installs kls-broker on a GPU host and links it here.",
                    );
                    return;
                }
                let here = self.here();
                kit::Grid::new(320.0).show(ui, data.brokers.len(), |ui, i, w| {
                    let b = &data.brokers[i];
                    ui.set_width(w);
                    kit::card(ui).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 8.0;
                        let is_here = here.as_ref().is_some_and(|l| l.node_id == b.id);
                        ui.horizontal(|ui| {
                            kit::dot(ui, if b.online { p.green } else { p.muted });
                            ui.label(RichText::new(&b.name).size(15.0).strong());
                            let mut note = Vec::new();
                            if is_here {
                                note.push("this machine".to_string());
                            }
                            note.push(if b.online {
                                "online".into()
                            } else if b.at > 0 {
                                format!("offline since {}", crate::fmt::when(b.at))
                            } else {
                                "never reported".into()
                            });
                            ui.label(RichText::new(note.join(" · ")).size(12.0).color(p.muted));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if kit::link(ui, "Machine details", p.cyan).clicked() {
                                    self.machine = Some(b.id.clone());
                                }
                            });
                        });
                        if b.online {
                            let m = memory(b);
                            if m.has_gpu() {
                                let gpu = b
                                    .status
                                    .gpus
                                    .first()
                                    .or(b.caps.gpus.first())
                                    .map(|g| g.name.clone())
                                    .unwrap_or_default();
                                memory_bar(ui, &format!("VRAM · {gpu}"), m.vram, p.blue);
                            }
                            if m.ram.0 > 0 {
                                memory_bar(ui, "RAM", m.ram, p.violet);
                            }
                            ui.horizontal_wrapped(|ui| {
                                if m.has_gpu() {
                                    swatch(ui, p.blue, "models in VRAM");
                                }
                                swatch(ui, p.violet, "models in RAM");
                                swatch(ui, p.line_strong(), "everything else");
                            });
                            let n = live.iter().filter(|l| l.node == b.id).count();
                            if n == 0 && m.vram.1 + m.ram.1 > 0 {
                                ui.label(
                                    RichText::new("No model loaded here.")
                                        .size(12.0)
                                        .color(p.muted),
                                );
                            }
                        } else {
                            let last = b.status.servers.iter().filter(|s| s.state != "stopped").count();
                            let held = if last > 0 {
                                format!(" When it was last heard from it had {last} model(s) loaded, which may still hold memory there.")
                            } else {
                                String::new()
                            };
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!(
                                        "Its broker stopped reporting, so Keleustes cannot unload anything there until it is back.{held}"
                                    ))
                                    .size(13.0)
                                    .color(p.muted),
                                )
                                .wrap(),
                            );
                            ui.horizontal_wrapped(|ui| {
                                if let Some(l) = here.as_ref().filter(|l| l.node_id == b.id && l.installed && !l.active) {
                                    if kit::ghost_button(ui, &icons::label(icons::PLAY, "Start broker")).clicked() {
                                        self.start_here(model, l.clone());
                                    }
                                } else if kit::ghost_button(ui, &icons::label(icons::COPY, "Copy start command"))
                                    .on_hover_text("Run it on that machine")
                                    .clicked()
                                {
                                    ui.ctx().copy_text("kls-broker service start".into());
                                }
                            });
                        }
                    });
                });
            },
        );
        if add {
            self.mint_broker(model);
        }
    }

    fn loaded_ui(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data, live: &[Loaded]) {
        let held: u64 = live.iter().filter_map(|l| l.held()).map(|(b, _)| b).sum();
        let machines = {
            let mut m: Vec<&str> = live.iter().map(|l| l.node.as_str()).collect();
            m.sort();
            m.dedup();
            m.len()
        };
        let title = if live.is_empty() {
            "Loaded now".to_string()
        } else {
            let mut t = format!(
                "Loaded now · {} on {} machine{}",
                live.len(),
                machines,
                if machines == 1 { "" } else { "s" }
            );
            if held > 0 {
                t.push_str(&format!(" · {} held", gib(held)));
            }
            t
        };
        let mut all = false;
        kit::section(
            ui,
            icons::PULSE,
            &title,
            false,
            |ui| {
                if !live.is_empty() {
                    all = kit::danger_button(ui, "Unload all").clicked();
                }
            },
            |ui| {
                if live.is_empty() {
                    kit::empty(
                        ui,
                        icons::PULSE,
                        "Nothing loaded. Memory on every online machine is free of models. Load one from the list below.",
                    );
                    return;
                }
                for l in live {
                    self.loaded_card(ui, model, data, l);
                    ui.add_space(8.0);
                }
            },
        );
        if all {
            let mut b: Vec<(String, String)> = live
                .iter()
                .map(|l| (l.node.clone(), l.machine.clone()))
                .collect();
            b.sort();
            b.dedup();
            self.ask = Some(super::power::Ask::Free(b));
        }
    }

    fn loaded_card(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data, l: &Loaded) {
        let p = palette(ui.ctx());
        let s = &l.server;
        let busy = self.unloading.contains(&l.provider);
        egui::Frame::new()
            .fill(p.panel2)
            .corner_radius(kit::RADIUS_INSET)
            .inner_margin(16)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 16.0;
                    let left = (ui.available_width() - 420.0).max(300.0);
                    ui.vertical(|ui| {
                        ui.set_width(left);
                        ui.spacing_mut().item_spacing.y = 4.0;
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(&l.name).size(15.0).strong());
                            let (word, t) = if busy {
                                ("unloading…".to_string(), "amber")
                            } else {
                                state_word(s)
                            };
                            kit::chip(ui, &word, tone(&p, t));
                            if s.sandboxed {
                                kit::tag(ui, "sandbox");
                            }
                        });
                        let mut facts = vec![s.runtime.clone()];
                        if s.max_model_len > 0 {
                            facts.push(format!("ctx {}", s.max_model_len));
                        }
                        if s.tok_s > 0.0 {
                            facts.push(format!("{:.1} tok/s", s.tok_s));
                        }
                        if s.in_flight + s.queued > 0 {
                            facts.push(format!("{} in flight · {} queued", s.in_flight, s.queued));
                        }
                        facts.push(format!("{} requests", s.requests));
                        if let Some(u) = unloads_in(l) {
                            facts.push(u);
                        }
                        ui.label(RichText::new(facts.join(" · ")).size(12.0).color(p.muted));
                        let mut route = format!("routed as {}", s.served_model_name);
                        if !s.base_url.is_empty() {
                            route.push_str(&format!(" · {}", s.base_url));
                        }
                        ui.label(kit::mono(&route, 12.0, p.muted));
                        if s.state == "loading" && s.load_pct > 0 {
                            kit::meter(ui, s.load_pct as f32 / 100.0, p.gold);
                        }
                        if !s.last_error_class.is_empty() {
                            kit::chip(ui, &format!("last error: {}", s.last_error_class), p.red);
                        }
                        if !l.known {
                            ui.label(
                                RichText::new("Not one of your saved models any more: Unload frees it all the same.")
                                    .size(12.0)
                                    .color(p.amber),
                            );
                        }
                        self.rollout_note(ui, model, data, &l.provider);
                    });
                    ui.vertical(|ui| {
                        ui.set_width(110.0);
                        ui.with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
                            let (v, w) = match l.held() {
                                Some((b, wh)) => (gib(b), format!("{wh} on {}", l.machine)),
                                None => ("—".into(), format!("on {}", l.machine)),
                            };
                            ui.label(RichText::new(v).size(22.0).strong());
                            ui.label(RichText::new(w).size(12.0).color(p.muted));
                        });
                    });
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if l.known {
                            let mut limit = l.limit;
                            Field::bare("Unload when idle")
                                .salt(("idle", &l.provider))
                                .width(150.0)
                                .tip("Unloads by itself once nothing has used it for this long")
                                .select(ui, &mut limit, &idle::CHOICES);
                            if limit != l.limit {
                                let id = l.provider.clone();
                                model.act(move |m| async move {
                                    idle::set_limit(m.core(), &id, limit).await?;
                                    Ok(Some(Notice::Info(format!(
                                        "{id} unloads {} idle",
                                        idle::label(limit)
                                    ))))
                                });
                            }
                        }
                        if unload_button(ui, busy)
                            .on_hover_text("Requests in flight get up to 30 seconds to finish, then its memory is freed")
                            .clicked()
                        {
                            self.unloading.insert(l.provider.clone());
                            let (node, id) = (l.node.clone(), l.provider.clone());
                            model.act(move |m| async move {
                                power::stop_server(m.core(), &node, &id).await?;
                                Ok(Some(Notice::Info(format!("unloading {id}"))))
                            });
                        }
                        self.model_menu(ui, model, data, l);
                    });
                });
            });
    }

    /// The "···" menu of a loaded model: what a person needs now and then.
    fn model_menu(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data, l: &Loaded) {
        let pr = data
            .providers
            .iter()
            .find(|p| p.id == l.provider && p.node_id == l.node)
            .cloned();
        ui.menu_button(icons::DOTS_THREE, |ui| {
            if ui.button(icons::label(icons::TERMINAL, "Logs")).clicked() {
                *self.log_node.lock().unwrap() = (l.node.clone(), format!("server:{}", l.provider));
                self.logs.reload();
                self.machine = Some(l.node.clone());
                ui.close();
            }
            if !l.server.base_url.is_empty()
                && ui
                    .button(icons::label(icons::COPY, "Copy address"))
                    .clicked()
            {
                ui.ctx().copy_text(l.server.base_url.clone());
                ui.close();
            }
            if ui
                .button(icons::label(icons::ARROW_CLOCKWISE, "Restart"))
                .on_hover_text("Stops and loads it again with the same settings")
                .clicked()
            {
                let (node, id) = (l.node.clone(), l.provider.clone());
                model.act(move |m| async move {
                    power::restart_server(m.core(), &node, &id).await?;
                    Ok(Some(Notice::Info(format!("restarting {id}"))))
                });
                ui.close();
            }
            let Some(pr) = pr else { return };
            ui.separator();
            self.provider_items(ui, model, data, &pr);
        })
        .response
        .on_hover_text("More");
    }

    /// Menu items every saved model has, loaded or not.
    fn provider_items(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        data: &Data,
        pr: &kls_store::llm::LlmProvider,
    ) {
        let mut dispatch = pr.dispatch_enabled;
        if Field::new("Offer to Belai hosts")
            .salt(("dispatch", &pr.id))
            .check(ui, &mut dispatch)
            .response
            .on_hover_text("Belai hosts may use it; the key rides in their grants")
            .changed()
        {
            let id = pr.id.clone();
            model.act(move |m| async move {
                providers::set_dispatch(m.core(), &id, dispatch).await?;
                Ok(None)
            });
        }
        let same: Vec<&kls_llm_presets::LaunchProfile> = data
            .profiles
            .iter()
            .filter(|x| x.served_model_name == pr.served_model_name)
            .collect();
        if same.len() > 1 {
            ui.menu_button(icons::label(icons::GEAR_SIX, "Launch settings"), |ui| {
                for x in same {
                    let on = x.id == pr.profile_id;
                    if ui.selectable_label(on, &x.name).clicked() && !on {
                        let (id, to) = (pr.id.clone(), x.id.clone());
                        model.act(move |m| async move {
                            providers::switch_profile(m.core(), &id, &to).await?;
                            Ok(Some(Notice::Info(format!("{id} switched to {to}"))))
                        });
                        ui.close();
                    }
                }
            });
        }
        if ui
            .button(icons::label(icons::KEY, "Rotate client key"))
            .clicked()
        {
            let (id, key) = (pr.id.clone(), self.key_once.clone());
            model.act(move |m| async move {
                let k = providers::rotate_key(m.core(), &id).await?;
                *key.lock().unwrap() = Some((id, k));
                Ok(None)
            });
            ui.close();
        }
        if !pr.enabled
            && ui
                .button(
                    RichText::new(icons::label(icons::TRASH, "Forget these settings"))
                        .color(palette(ui.ctx()).red),
                )
                .on_hover_text("Removes the saved model and its client key; files on disk stay")
                .clicked()
        {
            let id = pr.id.clone();
            model.act(move |m| async move {
                providers::delete(m.core(), &id).await?;
                Ok(Some(Notice::Info(format!("forgot {id}"))))
            });
            ui.close();
        }
    }

    /// A launch profile that did not start, under its model.
    fn rollout_note(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data, provider: &str) {
        let p = palette(ui.ctx());
        let run = data.runs.iter().find(|r| r.provider_id == provider);
        let Some((r, failed)) = run
            .filter(|r| !r.failed_json.is_empty())
            .and_then(|r| Some((r, name_in(&r.failed_json)?)))
        else {
            return;
        };
        ui.horizontal_wrapped(|ui| {
            let back = match r.sent_json != r.failed_json {
                true => " The last settings that worked are used instead.",
                false => "",
            };
            ui.colored_label(
                p.amber,
                format!("{failed} did not start: {}.{back}", r.failed_why),
            );
            if kit::link(ui, "Try again", p.cyan).clicked() {
                let id = provider.to_string();
                model.act(move |m| async move {
                    rollout::retry(m.core(), &id).await?;
                    Ok(None)
                });
            }
        });
    }

    fn shelf_ui(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data, live: &[Loaded]) {
        let p = palette(ui.ctx());
        let rows = shelf(data);
        let downloads: Vec<(&BrokerView, &kls_core::llm::status::ModelDownload)> = data
            .brokers
            .iter()
            .flat_map(|b| b.status.downloads.iter().map(move |d| (b, d)))
            .filter(|(_, d)| d.state != "done")
            .collect();
        let total: u64 = rows.iter().filter_map(|r| r.bytes).sum();
        let title = if rows.is_empty() {
            "On disk, not loaded".to_string()
        } else {
            format!("On disk, not loaded · {} · {}", rows.len(), gib(total))
        };
        kit::section(
            ui,
            icons::HARD_DRIVES,
            &title,
            false,
            |_| {},
            |ui| {
                if rows.is_empty() && downloads.is_empty() {
                    kit::empty(
                        ui,
                        icons::HARD_DRIVES,
                        "Nothing waiting on disk. Find a new model to download one.",
                    );
                    return;
                }
                for (b, d) in &downloads {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("Downloading {} on {}", d.repo, b.name))
                                .size(13.0),
                        );
                        let frac = if d.total > 0 {
                            d.bytes as f32 / d.total as f32
                        } else {
                            0.0
                        };
                        kit::meter_with(
                            ui,
                            frac,
                            p.cyan,
                            RichText::new(if d.error.is_empty() {
                                format!("{} of {}", gib(d.bytes), gib(d.total))
                            } else {
                                d.error.clone()
                            })
                            .size(12.0)
                            .color(if d.error.is_empty() {
                                p.muted
                            } else {
                                p.red
                            }),
                        );
                    });
                }
                if rows.is_empty() {
                    return;
                }
                egui::ScrollArea::horizontal().id_salt("shelf").show(ui, |ui| {
                egui::Grid::new("shelf_grid")
                    .num_columns(5)
                    .spacing(vec2(24.0, 10.0))
                    .min_col_width(80.0)
                    .show(ui, |ui| {
                        for h in ["MODEL", "MACHINE", "SIZE", "FIT", ""] {
                            ui.label(kit::caps(h, p.muted));
                        }
                        ui.end_row();
                        for r in &rows {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.label(RichText::new(&r.title).strong());
                                ui.label(kit::mono(&r.sub, 12.0, p.muted));
                            });
                            ui.label(&r.machine);
                            ui.label(r.bytes.map_or("—".to_string(), gib));
                            let b = data.brokers.iter().find(|b| b.id == r.node);
                            let f = match b {
                                Some(b) => {
                                    let here: Vec<&Loaded> =
                                        live.iter().filter(|l| l.node == b.id).collect();
                                    (fit(r.bytes.map(need), b, &here), memory(b).has_gpu())
                                }
                                None => (Fit::Offline, false),
                            };
                            ui.label(
                                RichText::new(format!("{} {}", f.0.glyph(), f.0.word(f.1)))
                                    .size(12.0)
                                    .color(f.0.color(&p)),
                            );
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                match (&r.pick, &r.setup) {
                                    (Some(pick), _) => {
                                        let go = egui::Button::new(
                                            RichText::new(icons::label(icons::PLAY, "Load")).color(p.gold_text),
                                        )
                                        .fill(Color32::TRANSPARENT)
                                        .stroke(egui::Stroke::new(1.0, p.gold_text));
                                        if ui.add(go).clicked() {
                                            self.load.open(data, Some(pick.clone()));
                                            self.load.node = r.node.clone();
                                        }
                                    }
                                    (None, Some(repo))
                                        if kit::ghost_button(ui, "Set up")
                                            .on_hover_text("No launch settings use this file yet: choose them in Find a new model")
                                            .clicked() =>
                                    {
                                        self.set_up(ui.ctx(), model, repo);
                                    }
                                    _ => {}
                                }
                                if let Some(Pick::Saved(id)) = &r.pick
                                    && let Some(pr) = data.providers.iter().find(|p| &p.id == id)
                                {
                                    let pr = pr.clone();
                                    ui.menu_button(icons::DOTS_THREE, |ui| {
                                        self.provider_items(ui, model, data, &pr);
                                        if let Some(key) = &r.file
                                            && ui.button(icons::label(icons::TRASH, "Delete file")).clicked()
                                        {
                                            self.library.remove =
                                                Some((r.node.clone(), key.clone(), r.title.clone()));
                                            ui.close();
                                        }
                                    });
                                } else if let Some(key) = &r.file
                                    && ui
                                        .add_enabled(
                                            r.online,
                                            egui::Button::new(icons::TRASH).fill(Color32::TRANSPARENT),
                                        )
                                        .on_hover_text("Delete the file from disk")
                                        .clicked()
                                {
                                    self.library.remove =
                                        Some((r.node.clone(), key.clone(), r.title.clone()));
                                }
                            });
                            ui.end_row();
                        }
                    });
            });
            },
        );
    }

    /// Opens Find a new model on a file nothing uses yet.
    fn set_up(&mut self, ctx: &egui::Context, model: &Model, repo: &str) {
        self.find_repo(model, repo);
        super::set_step(ctx, super::Step::Find);
    }

    /// "Delete this file?" for a file on disk.
    pub(super) fn remove_dialog(&mut self, ctx: &egui::Context, model: &Model) {
        let Some((node, key, name)) = self.library.remove.clone() else {
            return;
        };
        let act = crate::kit::dialog::confirm(
            ctx,
            "model_remove",
            icons::TRASH,
            &format!("Delete {name} from disk?"),
            "Delete file",
            |ui| {
                ui.label(format!("{key} is removed from the machine's disk. Downloading it again takes as long as the first time."));
            },
        );
        match act {
            crate::kit::dialog::Act::Go => {
                model.act(move |m| async move {
                    models::remove(m.core(), &node, &key, false, super::origin()).await?;
                    Ok(Some(Notice::Info(format!("deleted {key}"))))
                });
                self.library.remove = None;
            }
            crate::kit::dialog::Act::Close => self.library.remove = None,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kls_core::llm::status::{BrokerCaps, BrokerStatus, Gpu};

    const G: u64 = 1 << 30;

    fn broker(
        online: bool,
        vram_total: u64,
        vram_free: u64,
        servers: Vec<ModelServer>,
    ) -> BrokerView {
        BrokerView {
            id: "b1".into(),
            name: "workstation".into(),
            online,
            at: 1,
            status: BrokerStatus {
                gpus: vec![Gpu {
                    vram_total,
                    vram_free,
                    ..Default::default()
                }],
                ram_free: 50 * G,
                servers,
                ..Default::default()
            },
            caps: BrokerCaps {
                ram_bytes: 64 * G,
                ..Default::default()
            },
        }
    }

    fn server(id: &str, vram: u64) -> ModelServer {
        ModelServer {
            provider_id: id.into(),
            served_model_name: id.into(),
            state: "ready".into(),
            vram_bytes: vram,
            mem_bytes: G,
            ..Default::default()
        }
    }

    fn data(brokers: Vec<BrokerView>) -> Data {
        Data {
            brokers,
            providers: vec![],
            runs: vec![],
            profiles: vec![],
            on_disk: vec![],
            cards: vec![],
            idle: [("big".to_string(), 30)].into(),
        }
    }

    #[test]
    fn only_online_brokers_have_models_loaded() {
        let d = data(vec![
            broker(true, 24 * G, 4 * G, vec![server("big", 18 * G)]),
            BrokerView {
                id: "b2".into(),
                ..broker(false, 24 * G, 4 * G, vec![server("old", G)])
            },
        ]);
        let l = loaded(&d);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].provider, "big");
        assert_eq!(l[0].limit, 30);
        assert!(!l[0].known, "no saved provider matches it");
        assert_eq!(l[0].held(), Some((18 * G, "VRAM")));
    }

    #[test]
    fn memory_splits_what_models_hold_from_the_rest() {
        let b = broker(true, 24 * G, 4 * G, vec![server("big", 18 * G)]);
        let m = memory(&b);
        assert_eq!(m.vram, (24 * G, 20 * G, 18 * G));
        assert_eq!(m.ram, (64 * G, 14 * G, G));
        assert_eq!(m.free(), 4 * G);
    }

    #[test]
    fn fit_says_what_to_unload_first() {
        let b = broker(
            true,
            24 * G,
            4 * G,
            vec![server("big", 18 * G), server("small", G)],
        );
        let d = data(vec![b.clone()]);
        let l = loaded(&d);
        let here: Vec<&Loaded> = l.iter().collect();
        assert_eq!(fit(Some(3 * G), &b, &here), Fit::Fits);
        assert_eq!(
            fit(Some(16 * G), &b, &here),
            Fit::AfterUnload(vec!["big".into()])
        );
        assert_eq!(fit(Some(30 * G), &b, &here), Fit::Over(7 * G));
        assert_eq!(fit(None, &b, &here), Fit::Unknown);
        let off = broker(false, 24 * G, 4 * G, vec![]);
        assert_eq!(fit(Some(G), &off, &[]), Fit::Offline);
        assert_eq!(Fit::Over(7 * G).word(true), "spills 7.0 GiB to RAM, slow");
    }

    #[test]
    fn an_idle_model_says_when_it_unloads() {
        let d = data(vec![broker(
            true,
            24 * G,
            4 * G,
            vec![ModelServer {
                idle_ms: 22 * 60_000,
                ..server("big", G)
            }],
        )]);
        let l = &loaded(&d)[0];
        assert_eq!(state_word(&l.server).0, "idle 22 min");
        assert_eq!(unloads_in(l).as_deref(), Some("unloads in 8 min"));
    }
}
