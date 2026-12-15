//! A machine's panel: the broker behind it in plain words, its facts, and
//! what to do when something is wrong, each action labelled with what it
//! costs. Loading and unloading are not here: they live on the overview.

use super::overview::{loaded, memory};
use super::power::{Ask, can_restart};
use super::{Data, Screen, gib};
use crate::icons;
use crate::kit;
use crate::kit::dialog::{Act, Dialog, Foot};
use crate::kit::field;
use crate::model::{Model, Notice};
use crate::theme::palette;
use egui::RichText;

/// One "if something is wrong" row: what it is, what it costs, a button.
fn remedy(ui: &mut egui::Ui, title: &str, cost: &str, button: &str, danger: bool) -> bool {
    let p = palette(ui.ctx());
    let mut clicked = false;
    ui.horizontal(|ui| {
        let w = (ui.available_width() - 170.0).max(200.0);
        ui.vertical(|ui| {
            ui.set_width(w);
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(RichText::new(title).strong());
            ui.add(egui::Label::new(RichText::new(cost).size(12.0).color(p.muted)).wrap());
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            clicked = if danger {
                kit::danger_button(ui, button).clicked()
            } else {
                kit::ghost_button(ui, button).clicked()
            };
        });
    });
    ui.add_space(6.0);
    kit::hline_full(ui, p.line);
    ui.add_space(6.0);
    clicked
}

impl Screen {
    pub(super) fn machine_dialog(&mut self, ctx: &egui::Context, model: &Model, d: &Data) {
        self.unlink_dialog(ctx, model);
        let Some(id) = self.machine.clone() else {
            return;
        };
        let Some(b) = d.brokers.iter().find(|b| b.id == id).cloned() else {
            self.machine = None;
            return;
        };
        let p = palette(ctx);
        let here = self.here();
        let is_here = here.as_ref().is_some_and(|l| l.node_id == b.id);
        let (free, stop, start) = self.controls(&b);
        let restart = can_restart(&b, here.as_ref());
        let live = loaded(d);
        let on_it: Vec<_> = live.iter().filter(|l| l.node == b.id).collect();
        let files: Vec<_> = d.on_disk.iter().filter(|f| f.node_id == b.id).collect();
        let m = memory(&b);
        let mut act_ask = None;
        let mut unlink = false;
        let mut do_start = false;
        let mut do_restart = false;
        let act = Dialog::new(("machine", &b.id), icons::CPU, &b.name)
            .width(680.0)
            .show(ctx, |dlg| {
                dlg.body(|ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Keleustes runs models here through kls-broker, a small service that downloads files and starts and stops model servers. You only need this panel when something is wrong: loading and unloading live on Local models.",
                            )
                            .color(p.muted),
                        )
                        .wrap(),
                    );
                    let state = if b.online {
                        format!(
                            "running · v{} · last heard {}{}",
                            b.status.version,
                            crate::fmt::when(b.at),
                            if b.caps.sandbox { " · sandbox available" } else { "" }
                        )
                    } else if is_here && here.as_ref().is_some_and(|l| l.active) {
                        "running here but not reporting to Keleustes".into()
                    } else if is_here {
                        "stopped on this machine".into()
                    } else if b.at > 0 {
                        format!("not reporting since {}", crate::fmt::when(b.at))
                    } else {
                        "has never reported".into()
                    };
                    let servers = if on_it.is_empty() {
                        "none loaded".to_string()
                    } else {
                        format!(
                            "{} loaded: {}",
                            on_it.len(),
                            on_it.iter().map(|l| l.name.as_str()).collect::<Vec<_>>().join(", ")
                        )
                    };
                    let gpus = b
                        .status
                        .gpus
                        .iter()
                        .chain(if b.status.gpus.is_empty() { b.caps.gpus.iter() } else { [].iter() })
                        .map(|g| format!("{} · {} ({})", g.name, gib(g.vram_total), g.backend))
                        .collect::<Vec<_>>()
                        .join("; ");
                    let runtimes = b
                        .caps
                        .runtimes
                        .iter()
                        .map(|r| {
                            if r.installed {
                                format!("{} {}", r.id, r.version)
                            } else {
                                format!("{} not installed", r.id)
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" · ");
                    let disk = format!(
                        "{} in {} file(s){}",
                        gib(files.iter().map(|f| f.bytes).sum()),
                        files.len(),
                        if b.status.disk_free > 0 {
                            format!(" · {} free", gib(b.status.disk_free))
                        } else {
                            String::new()
                        }
                    );
                    let memory = if m.ram.0 > 0 {
                        format!("{} RAM · {} used", gib(m.ram.0), gib(m.ram.1))
                    } else {
                        "not reported".into()
                    };
                    let mut rows: Vec<(&str, &str, bool)> = vec![
                        ("Broker", &state, false),
                        ("Models", &servers, false),
                    ];
                    if !gpus.is_empty() {
                        rows.push(("GPU", &gpus, false));
                    }
                    rows.push(("Memory", &memory, false));
                    if !runtimes.is_empty() {
                        rows.push(("Runtimes", &runtimes, false));
                    }
                    rows.push(("Disk", &disk, false));
                    rows.push(("Node", &b.id, true));
                    field::facts(ui, &rows);
                    ui.add_space(10.0);
                    ui.label(kit::caps("If something is wrong", p.muted));
                    ui.add_space(4.0);
                    if start
                        && remedy(ui, "Start broker", "Starts its service here. Models stay unloaded until you load them.", "Start", false)
                    {
                        do_start = true;
                    }
                    if !b.online && !is_here {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("To start it, run this on that machine:").size(13.0));
                            ui.label(kit::mono("kls-broker service start", 13.0, p.text));
                            if kit::link(ui, &icons::label(icons::COPY, "Copy"), p.cyan).clicked() {
                                ui.ctx().copy_text("kls-broker service start".into());
                            }
                        });
                        ui.add_space(6.0);
                    }
                    if restart
                        && remedy(ui, "Restart broker", "Running models stop, then load again with the same settings. About a minute.", "Restart", false)
                    {
                        do_restart = true;
                    }
                    if free
                        && remedy(ui, "Unload everything", "Each model finishes its requests (up to 30 seconds), then all their memory is freed. The broker keeps running.", "Unload all", false)
                    {
                        act_ask = Some(Ask::Free(vec![(b.id.clone(), b.name.clone())]));
                    }
                    if stop
                        && remedy(ui, "Stop broker", "Unloads every model and stops the service. Files stay on disk. It does not start again by itself.", "Stop and unload", true)
                    {
                        act_ask = Some(Ask::Stop { id: b.id.clone(), name: b.name.clone() });
                    }
                    unlink = remedy(
                        ui,
                        "Unlink machine",
                        "Keleustes forgets it and its certificate stops working. Unload first, or its models keep running unmanaged.",
                        "Unlink",
                        true,
                    );
                    ui.add_space(6.0);
                    field::disclosure(ui, ("machine_logs", &b.id), ("Broker logs", "Hide logs"), false, |ui| {
                        if self.log_node.lock().unwrap().0 != b.id {
                            *self.log_node.lock().unwrap() = (b.id.clone(), String::new());
                            self.logs.reload();
                        }
                        self.logs_ui(ui, d);
                    });
                });
                dlg.foot(Foot::new("").cancel("Close"))
            });
        if do_start && let Some(l) = here.clone() {
            self.start_here(model, l);
        }
        if do_restart && let Some(l) = here {
            self.restart_here(model, l);
        }
        if let Some(a) = act_ask {
            self.ask = Some(a);
            self.machine = None;
        }
        if unlink {
            self.unlink = Some((b.id.clone(), b.name.clone()));
            self.machine = None;
        }
        if act == Act::Close {
            self.machine = None;
        }
    }

    fn unlink_dialog(&mut self, ctx: &egui::Context, model: &Model) {
        let Some((id, name)) = self.unlink.clone() else {
            return;
        };
        let act = crate::fleet::revoke_dialog(ctx, &name);
        if act == Act::Go {
            model.act(move |m| async move {
                m.hub.revoke(&id, "unlinked from Local models").await?;
                Ok(Some(Notice::Info(format!("{name} unlinked"))))
            });
        }
        if matches!(act, Act::Go | Act::Close) {
            self.unlink = None;
        }
    }
}
