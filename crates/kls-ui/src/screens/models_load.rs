//! Load a model: one dialog instead of a wizard. Pick what to load (a saved
//! model that is off, or launch settings for a file on disk), the machine,
//! and see whether it fits. When it fits only once something else is
//! unloaded, the dialog offers exactly that, and Load becomes "Swap and
//! load" ([`kls_core::llm::power::swap`]: unload, wait until the memory is
//! free, then load).

use super::overview::{Fit, Loaded, fit, loaded, memory, need};
use super::{Data, Screen, Slot, gib};
use crate::icons;
use crate::kit;
use crate::kit::dialog::{Act, Dialog, Foot};
use crate::kit::field::{self, Field};
use crate::model::{Model, Notice};
use crate::theme::palette;
use egui::RichText;
use kls_core::llm::providers::{self, ProviderInput};
use kls_core::llm::{idle, models, power};
use kls_llm_presets::{LaunchProfile, Runtime, SandboxMode};
use std::collections::BTreeSet;

/// What to load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Pick {
    /// A saved model (a provider) that is off.
    Saved(String),
    /// Launch settings no saved model uses yet: a new one is made from them.
    Profile(String),
}

impl Pick {
    fn key(&self) -> String {
        match self {
            Pick::Saved(id) => format!("saved:{id}"),
            Pick::Profile(id) => format!("profile:{id}"),
        }
    }

    fn from_key(k: &str) -> Option<Pick> {
        match k.split_once(':')? {
            ("saved", id) => Some(Pick::Saved(id.into())),
            ("profile", id) => Some(Pick::Profile(id.into())),
            _ => None,
        }
    }
}

/// The open dialog's form.
#[derive(Default)]
pub(super) struct Load {
    pub open: bool,
    pick: String,
    /// The machine chosen.
    pub node: String,
    /// The launch settings chosen.
    profile: String,
    idle: u32,
    /// Models to unload first.
    unload: BTreeSet<String>,
    /// Whether the person changed `unload` (else it follows the fit).
    touched: bool,
    /// The id a new saved model gets (the name clients call).
    id: String,
    reach: String,
    dispatch: bool,
    error: Slot<String>,
}

impl Load {
    /// Opens the dialog, on `pick` when given.
    pub fn open(&mut self, d: &Data, pick: Option<Pick>) {
        *self = Load {
            open: true,
            idle: idle::DEFAULT_MINUTES,
            reach: "auto".into(),
            ..Default::default()
        };
        let pick = pick.or_else(|| options(d).first().and_then(|(k, _)| Pick::from_key(k)));
        if let Some(p) = pick {
            self.choose(d, &p);
        }
        if self.node.is_empty()
            && let Some(b) = d.brokers.iter().find(|b| b.online)
        {
            self.node = b.id.clone();
        }
    }

    /// Fills the form from what was picked.
    fn choose(&mut self, d: &Data, pick: &Pick) {
        self.pick = pick.key();
        self.touched = false;
        self.unload.clear();
        match pick {
            Pick::Saved(id) => {
                if let Some(p) = d.providers.iter().find(|p| &p.id == id) {
                    self.node = p.node_id.clone();
                    self.profile = p.profile_id.clone();
                    self.reach = p.reach.clone();
                    self.dispatch = p.dispatch_enabled;
                    self.id = p.id.clone();
                    self.idle = d.idle.get(id).copied().unwrap_or(idle::DEFAULT_MINUTES);
                }
            }
            Pick::Profile(id) => {
                self.profile = id.clone();
                self.id = d
                    .profiles
                    .iter()
                    .find(|x| &x.id == id)
                    .map(|x| x.served_model_name.clone())
                    .unwrap_or_default();
            }
        }
    }
}

/// What the Model list offers: saved models that are off, then launch
/// settings no saved model uses.
fn options(d: &Data) -> Vec<(String, String)> {
    let live = loaded(d);
    let mut out: Vec<(String, String)> = d
        .providers
        .iter()
        .filter(|p| !live.iter().any(|l| l.provider == p.id))
        .map(|p| (Pick::Saved(p.id.clone()).key(), p.name.clone()))
        .collect();
    out.extend(
        d.profiles
            .iter()
            .filter(|x| !d.providers.iter().any(|p| p.profile_id == x.id))
            .map(|x| {
                (
                    Pick::Profile(x.id.clone()).key(),
                    format!("{} · new from {}", x.served_model_name, x.name),
                )
            }),
    );
    out
}

/// Launch settings that serve the same model as `served`.
fn same_model<'a>(d: &'a Data, served: &str) -> Vec<&'a LaunchProfile> {
    d.profiles
        .iter()
        .filter(|x| x.served_model_name == served)
        .collect()
}

/// The file on `node` that `profile` runs from, if it is there.
fn file_on<'a>(d: &'a Data, node: &str, profile: &LaunchProfile) -> Option<&'a models::OnDisk> {
    d.on_disk
        .iter()
        .find(|f| f.node_id == node && models::uses(profile, &f.repo))
}

/// "llama-server · ctx 32768 · GPU · sandbox".
fn settings_line(p: &LaunchProfile) -> String {
    let mut parts = vec![p.runtime.preset().label.to_string()];
    if let Some(c) = p.values.get("ctx_size") {
        parts.push(format!("ctx {c}"));
    }
    match p.values.get("n_gpu_layers").map(String::as_str) {
        Some("0") => parts.push("CPU".into()),
        Some(_) => parts.push("GPU".into()),
        None => {}
    }
    if p.sandbox != SandboxMode::Off {
        parts.push("sandbox".into());
    }
    parts.join(" · ")
}

impl Screen {
    pub(super) fn load_dialog(&mut self, ctx: &egui::Context, model: &Model, d: &Data) {
        if !self.load.open {
            return;
        }
        let p = palette(ctx);
        let opts = options(d);
        let live = loaded(d);
        let f = &mut self.load;
        let pick = Pick::from_key(&f.pick);
        let saved = match &pick {
            Some(Pick::Saved(id)) => d.providers.iter().find(|p| &p.id == id),
            _ => None,
        };
        let profile = d.profiles.iter().find(|x| x.id == f.profile).cloned();
        let broker = d.brokers.iter().find(|b| b.id == f.node);
        let here: Vec<&Loaded> = live.iter().filter(|l| l.node == f.node).collect();
        let file = profile.as_ref().and_then(|x| file_on(d, &f.node, x));
        let bytes = file.map(|x| x.bytes);
        let verdict = broker.map_or(Fit::Offline, |b| fit(bytes.map(need), b, &here));
        // Unless the person chose, unload exactly what the fit needs.
        if !f.touched {
            f.unload = match &verdict {
                Fit::AfterUnload(ids) => ids.iter().cloned().collect(),
                _ => BTreeSet::new(),
            };
        }
        let new_id_ok = saved.is_some() || providers::valid_id(&f.id);
        let taken = saved.is_none() && d.providers.iter().any(|p| p.id == f.id);
        let online = broker.is_some_and(|b| b.online);
        let ready = pick.is_some() && profile.is_some() && online && new_id_ok && !taken;
        let title = match (saved, &profile) {
            (Some(s), _) => format!("Load {}", s.name),
            (None, Some(x)) => format!("Load {}", x.served_model_name),
            _ => "Load a model".into(),
        };
        let error = self.load.error.lock().unwrap().clone();
        let f = &mut self.load;
        let act = Dialog::new("load_model", icons::PLAY, &title)
            .width(640.0)
            .show(ctx, |dlg| {
                dlg.body(|ui| {
                    if opts.is_empty() {
                        kit::empty(
                            ui,
                            icons::HARD_DRIVES,
                            "Nothing to load: every saved model is loaded. Find a new model to add one.",
                        );
                        return;
                    }
                    let mut key = f.pick.clone();
                    Field::new("Model").select(ui, &mut key, &opts);
                    if key != f.pick
                        && let Some(np) = Pick::from_key(&key)
                    {
                        f.choose(d, &np);
                    }
                    // Machine.
                    ui.label(RichText::new("Machine").size(13.0).strong());
                    kit::Grid::new(220.0).show(ui, d.brokers.len(), |ui, i, w| {
                        let b = &d.brokers[i];
                        ui.set_width(w);
                        let line = if b.online {
                            let m = memory(b);
                            if m.has_gpu() {
                                format!("{} free on the GPU", gib(m.free()))
                            } else {
                                format!("{} RAM free", gib(m.free()))
                            }
                        } else {
                            "offline".into()
                        };
                        ui.add_enabled_ui(b.online, |ui| {
                            if kit::tile(ui, f.node == b.id, |ui| {
                                ui.label(RichText::new(&b.name).strong());
                                ui.label(RichText::new(&line).size(12.0).color(p.muted));
                            })
                            .clicked()
                            {
                                f.node = b.id.clone();
                                f.touched = false;
                            }
                        });
                    });
                    if d.brokers.is_empty() {
                        ui.label(RichText::new("No machine is linked yet. Add one from Local models.").color(p.muted));
                    }
                    // Fit.
                    kit::inset(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let gpu = broker.is_some_and(|b| memory(b).has_gpu());
                        ui.horizontal(|ui| {
                            ui.label(kit::caps(if gpu { "GPU memory" } else { "Memory" }, p.muted));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format!("{} {}", verdict.glyph(), verdict.word(gpu)))
                                        .size(12.0)
                                        .color(verdict.color(&p)),
                                );
                            });
                        });
                        let text = match (&verdict, bytes) {
                            (Fit::Offline, _) => "The machine is offline.".to_string(),
                            (Fit::Unknown, None) => "The file is not on this machine yet: it downloads when the model loads, so the fit is not known.".into(),
                            (Fit::Unknown, Some(_)) => "This machine has not reported its memory yet.".into(),
                            (Fit::Fits, Some(b)) => format!("About {} for the {} file and its context; it fits beside what is loaded.", gib(need(b)), gib(b)),
                            (Fit::AfterUnload(_), Some(b)) => format!("About {} for the {} file and its context: it fits once the model(s) below are unloaded.", gib(need(b)), gib(b)),
                            (Fit::Over(n), Some(b)) if gpu => format!("About {} needed for the {} file, more than the card holds even with everything unloaded. {} would run from RAM, several times slower.", gib(need(b)), gib(b), gib(*n)),
                            (Fit::Over(n), Some(b)) => format!("About {} needed for the {} file, {} more than this machine has free with everything unloaded.", gib(need(b)), gib(b), gib(*n)),
                            _ => String::new(),
                        };
                        ui.add(egui::Label::new(RichText::new(text).size(13.0)).wrap());
                        for l in &here {
                            let mut on = f.unload.contains(&l.provider);
                            let mut label = format!("Unload {} first", l.name);
                            if l.server.in_flight + l.server.queued > 0 {
                                label.push_str(&format!(
                                    " ({} request(s) in flight get up to 30 seconds to finish)",
                                    l.server.in_flight + l.server.queued
                                ));
                            }
                            if Field::new(&label).salt(("unload_first", &l.provider)).check(ui, &mut on).changed() {
                                f.touched = true;
                                if on {
                                    f.unload.insert(l.provider.clone());
                                } else {
                                    f.unload.remove(&l.provider);
                                }
                            }
                        }
                    });
                    // Settings.
                    let served = profile
                        .as_ref()
                        .map(|x| x.served_model_name.clone())
                        .unwrap_or_default();
                    let choices: Vec<(String, String)> = same_model(d, &served)
                        .into_iter()
                        .map(|x| (x.id.clone(), x.name.clone()))
                        .collect();
                    field::row(ui, 180.0, 2, |ui, i| {
                        if i == 0 {
                            Field::new("Launch settings")
                                .help(profile.as_ref().map(settings_line).unwrap_or_default())
                                .select(ui, &mut f.profile, &choices);
                        } else {
                            Field::new("Unload when idle").select(ui, &mut f.idle, &idle::CHOICES);
                        }
                    });
                    if let Some(x) = &profile {
                        let preset = x.runtime.preset();
                        ui.horizontal_wrapped(|ui| {
                            for feat in preset.features {
                                kit::tag(ui, feat.label());
                            }
                        });
                        if x.runtime == Runtime::Custom {
                            ui.label(
                                RichText::new("Custom providers: some features may not work.")
                                    .size(12.0)
                                    .color(p.amber),
                            );
                        }
                    }
                    match saved {
                        Some(s) => {
                            Field::new("Route as")
                                .mono()
                                .help("The name clients call. It stays the same whichever settings or machine it runs on.")
                                .read_only(ui, &s.served_model_name);
                        }
                        None => {
                            Field::new("Route as")
                                .mono()
                                .error(if taken {
                                    "A saved model already has this name."
                                } else if !new_id_ok && !f.id.is_empty() {
                                    "Lower-case letters, digits and dashes, starting with a letter."
                                } else {
                                    ""
                                })
                                .help("The name clients call, and the saved model's name.")
                                .text(ui, &mut f.id);
                        }
                    }
                    field::disclosure(ui, "load_advanced", ("Who can reach it", "Fewer options"), false, |ui| {
                        Field::new("Reach").segments(
                            ui,
                            &mut f.reach,
                            &[
                                ("auto", "Direct when reachable, else the relay"),
                                ("direct", "Direct only"),
                                ("relay", "Through Keleustes only"),
                            ],
                        );
                        Field::new("Offer to Belai hosts")
                            .help("Belai hosts may use it; its key rides in their grants.")
                            .check(ui, &mut f.dispatch);
                    });
                });
                let go = if f.unload.is_empty() { "Load" } else { "Swap and load" };
                let say = if !online {
                    "Choose a machine that is online.".to_string()
                } else if f.unload.is_empty() {
                    format!("Loads on {}.", broker.map_or("", |b| b.name.as_str()))
                } else {
                    format!(
                        "Unloads {} first, then loads.",
                        f.unload.iter().cloned().collect::<Vec<_>>().join(", ")
                    )
                };
                dlg.foot(
                    Foot::new(go)
                        .icon(icons::PLAY)
                        .say(say)
                        .error(error.and_then(|r| r.err()).unwrap_or_default())
                        .ready(ready),
                )
            });
        match act {
            Act::Go => {
                let f = &self.load;
                let input = ProviderInput {
                    id: f.id.clone(),
                    name: saved.map_or_else(
                        || {
                            profile
                                .as_ref()
                                .map(|x| x.served_model_name.clone())
                                .unwrap_or_default()
                        },
                        |s| s.name.clone(),
                    ),
                    node_id: f.node.clone(),
                    profile_id: f.profile.clone(),
                    reach: f.reach.clone(),
                };
                // A saved model is saved again only when something changed.
                let resave = saved.is_none_or(|s| {
                    s.node_id != f.node || s.profile_id != f.profile || s.reach != f.reach
                });
                let dispatch =
                    (saved.map(|s| s.dispatch_enabled) != Some(f.dispatch)).then_some(f.dispatch);
                let (minutes, unload) = (f.idle, f.unload.iter().cloned().collect::<Vec<_>>());
                let (key, machine) = (
                    self.key_once.clone(),
                    broker.map(|b| b.name.clone()).unwrap_or_default(),
                );
                self.unloading.extend(unload.iter().cloned());
                model.act(move |m| async move {
                    let core = m.core();
                    let id = if resave {
                        let (pv, k) = providers::save(core, input).await?;
                        if let Some(k) = k {
                            *key.lock().unwrap() = Some((pv.id.clone(), k));
                        }
                        pv.id
                    } else {
                        input.id
                    };
                    if let Some(on) = dispatch {
                        providers::set_dispatch(core, &id, on).await?;
                    }
                    idle::set_limit(core, &id, minutes).await?;
                    power::swap(core, &unload, &id).await?;
                    Ok(Some(Notice::Info(format!("loading {id} on {machine}"))))
                });
                self.load.open = false;
            }
            Act::Close => self.load.open = false,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pick_round_trips_through_its_key() {
        for p in [Pick::Saved("gemma".into()), Pick::Profile("a:b".into())] {
            assert_eq!(Pick::from_key(&p.key()), Some(p));
        }
        assert_eq!(Pick::from_key("nonsense"), None);
    }
}
