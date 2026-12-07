//! Routing screen: the queue every unit of agent work passes through. Queue
//! (what waits, where each item went and why), Capacity (each host's slots,
//! plan windows and hardware, and credit per provider) and Rules (the kind
//! rules, tiers and weights in force). A parked item can be retried, routed
//! to a host you choose, given another kind, or given up.

use crate::fmt;
use crate::icons;
use crate::kit;
use crate::kit::dialog;
use crate::kit::field::{self, Field, Num};
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::theme::{self, Palette};
use egui::{Color32, RichText, Ui};
use kls_router::facts::Snapshot;
use kls_router::queue::{self, Outcome};
use kls_router::settings::Settings;
use kls_store::router::RouteItem;
use serde_json::Value;
use std::sync::Arc;

pub const READY: bool = true;

#[derive(Clone, Default)]
pub struct Data {
    items: Vec<RouteItem>,
    snap: Snapshot,
    settings: Option<Settings>,
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Queue,
    Capacity,
    Rules,
}

#[derive(Clone, Copy, PartialEq)]
enum Show {
    Waiting,
    Recent,
    All,
}

pub struct Screen {
    data: Loader<Arc<Data>>,
    tab: Tab,
    show: Show,
    selected: Option<String>,
    /// "Route to…" choices for the selected item.
    pin_node: String,
    pin_force: bool,
    kind: String,
    /// Credit form.
    credit_provider: String,
    credit_amount: String,
    credit_top_up: bool,
}

fn state_color(p: &Palette, s: &str) -> Color32 {
    match s {
        "parked" => p.amber,
        "failed" => p.red,
        "queued" | "routed" => p.blue,
        "dispatched" | "done" => p.green,
        _ => p.muted,
    }
}

fn outcome_notice(id: &str, o: Outcome) -> Option<Notice> {
    let short = &id[id.len().saturating_sub(6)..];
    Some(match o {
        Outcome::Routed(d) => Notice::Info(format!("…{short} routed: {}", d.summary)),
        Outcome::Parked(d) => Notice::Error(format!("…{short} still waits: {}", d.summary)),
        Outcome::Skipped => Notice::Info(format!("…{short} is being routed elsewhere")),
    })
}

fn gib(b: Option<f64>) -> String {
    b.map(|b| format!("{:.1} GiB", b / (1u64 << 30) as f64))
        .unwrap_or_else(|| "—".into())
}

impl Screen {
    pub fn new(model: &Model) -> Self {
        let data = Loader::new(
            model,
            &["route.", "credit.", "node.", "broker.status"],
            |core| async move {
                let items = core.store().route_items(&[], 500).await?;
                let snap = kls_router::facts::snapshot(&core).await?;
                let settings = Some(kls_router::settings::load(&core).await);
                Ok(Arc::new(Data {
                    items,
                    snap,
                    settings,
                }))
            },
        );
        Self {
            data,
            tab: Tab::Queue,
            show: Show::Waiting,
            selected: None,
            pin_node: String::new(),
            pin_force: false,
            kind: String::new(),
            credit_provider: String::new(),
            credit_amount: String::new(),
            credit_top_up: false,
        }
    }

    /// Focuses an item id, or a tab ("capacity", "rules").
    pub fn focus(&mut self, id: &str) {
        match id {
            "capacity" | "credit" => self.tab = Tab::Capacity,
            "rules" => self.tab = Tab::Rules,
            "" | "queue" => self.tab = Tab::Queue,
            _ => {
                self.tab = Tab::Queue;
                self.show = Show::All;
                self.selected = Some(id.to_string());
            }
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, model: &Model) {
        let pal = theme::palette(ui.ctx());
        let loaded = self.data.get();
        kit::page_header(ui, icons::TRAY, "Routing", |ui| {
            if kit::ghost_button(ui, icons::ARROW_CLOCKWISE)
                .on_hover_text("Refresh")
                .clicked()
            {
                self.data.reload();
            }
            if kit::ghost_button(ui, &icons::label(icons::PLAY, "Route now"))
                .on_hover_text("Route every due item now")
                .clicked()
            {
                model.act(|m| async move {
                    let n = kls_router::pass(m.core(), "owner").await;
                    Ok(Some(Notice::Info(format!("{n} routed"))))
                });
            }
        });
        let d = match loaded {
            Some(Ok(d)) => d,
            Some(Err(e)) => {
                ui.colored_label(pal.red, e);
                return;
            }
            None => {
                ui.spinner();
                return;
            }
        };
        ui.horizontal(|ui| {
            let waiting = d
                .items
                .iter()
                .filter(|i| kls_store::router::ROUTE_OPEN.contains(&i.state.as_str()))
                .count();
            if kit::tab(ui, &format!("Queue ({waiting})"), self.tab == Tab::Queue).clicked() {
                self.tab = Tab::Queue;
            }
            if kit::tab(
                ui,
                &format!("Capacity ({})", d.snap.hosts.len()),
                self.tab == Tab::Capacity,
            )
            .clicked()
            {
                self.tab = Tab::Capacity;
            }
            if kit::tab(ui, "Rules", self.tab == Tab::Rules).clicked() {
                self.tab = Tab::Rules;
            }
        });
        ui.add_space(8.0);
        match self.tab {
            Tab::Queue => self.queue_ui(ui, model, &d, &pal),
            Tab::Capacity => self.capacity_ui(ui, model, &d, &pal),
            Tab::Rules => self.rules_ui(ui, &d, &pal),
        }
    }

    fn queue_ui(&mut self, ui: &mut Ui, model: &Model, d: &Data, pal: &Palette) {
        ui.horizontal(|ui| {
            for (s, name) in [
                (Show::Waiting, "Waiting"),
                (Show::Recent, "Recent"),
                (Show::All, "All"),
            ] {
                if kit::pill(ui, name, self.show == s).clicked() {
                    self.show = s;
                }
            }
        });
        ui.add_space(8.0);
        let day_ago = kls_store::now_ms() - 86_400_000;
        let list: Vec<&RouteItem> = d
            .items
            .iter()
            .filter(|i| match self.show {
                Show::Waiting => kls_store::router::ROUTE_OPEN.contains(&i.state.as_str()),
                Show::Recent => i.updated_at >= day_ago,
                Show::All => true,
            })
            .collect();
        if list.is_empty() {
            kit::empty(
                ui,
                icons::CHECK_CIRCLE,
                if self.show == Show::Waiting {
                    "Nothing waits. Every item found a host."
                } else {
                    "No items here."
                },
            );
            return;
        }
        if self
            .selected
            .as_ref()
            .is_none_or(|s| !list.iter().any(|i| i.id == *s))
        {
            self.selected = list.first().map(|i| i.id.clone());
        }
        let now = kls_store::now_ms();
        kit::Split::new(320.0, 420.0, kit::Widths::First(0.42)).show(ui, |ui, col| {
            if col == 0 {
                egui::ScrollArea::vertical()
                    .id_salt("routing_list")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for i in &list {
                            let sel = self.selected.as_deref() == Some(i.id.as_str());
                            let r = queue::request_of(i);
                            if kit::item_card(ui, sel, |ui| {
                                ui.horizontal(|ui| {
                                    kit::chip(ui, &i.state, state_color(pal, &i.state));
                                    if !i.task_kind.is_empty() {
                                        kit::chip(ui, &i.task_kind, pal.violet);
                                    }
                                    ui.label(
                                        RichText::new(format!(
                                            "p{} · {} · {}",
                                            i.priority,
                                            i.source,
                                            fmt::ago(now, i.created_at)
                                        ))
                                        .color(pal.muted)
                                        .size(12.0),
                                    );
                                });
                                ui.add(
                                    egui::Label::new(RichText::new(queue::title(&r)).strong())
                                        .wrap(),
                                );
                                if !i.park_reason.is_empty() {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&i.park_reason)
                                                .color(pal.muted)
                                                .size(12.0),
                                        )
                                        .wrap(),
                                    );
                                }
                            })
                            .clicked()
                            {
                                self.selected = Some(i.id.clone());
                                self.pin_node.clear();
                                self.kind.clear();
                            }
                            ui.add_space(6.0);
                        }
                    });
            } else if let Some(i) = list
                .iter()
                .find(|i| Some(i.id.as_str()) == self.selected.as_deref())
            {
                egui::ScrollArea::vertical()
                    .id_salt("routing_detail")
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.detail_ui(ui, model, d, i, pal));
            }
        });
    }

    fn detail_ui(&mut self, ui: &mut Ui, model: &Model, d: &Data, i: &RouteItem, pal: &Palette) {
        let r = queue::request_of(i);
        let dec: Value = serde_json::from_str(&i.decision_json).unwrap_or_default();
        kit::card_head(
            ui,
            &queue::title(&r),
            &format!(
                "{} · {} · created {} · {} attempt{}",
                i.source,
                if i.task_kind.is_empty() {
                    "kind not set".to_string()
                } else {
                    format!("{} ({})", i.task_kind, i.kind_source)
                },
                fmt::when(i.created_at),
                i.attempts,
                if i.attempts == 1 { "" } else { "s" }
            ),
            |ui| {
                kit::chip(ui, &i.state, state_color(pal, &i.state));
            },
        );
        if let Some(s) = dec["summary"].as_str().filter(|s| !s.is_empty()) {
            let color = if i.state == "parked" || i.state == "failed" {
                pal.amber
            } else {
                pal.green
            };
            kit::status_tile(ui, color, |ui| {
                ui.add(egui::Label::new(RichText::new(s).strong()).wrap());
                if i.not_before > kls_store::now_ms() {
                    ui.label(
                        RichText::new(format!("Tries again {}", fmt::when(i.not_before)))
                            .color(pal.muted),
                    );
                }
            });
        }
        let open = kls_store::router::ROUTE_OPEN.contains(&i.state.as_str());
        if open {
            ui.horizontal(|ui| {
                if kit::ghost_button(ui, &icons::label(icons::ARROW_CLOCKWISE, "Retry now"))
                    .clicked()
                {
                    let id = i.id.clone();
                    model.act(move |m| async move {
                        let o = queue::retry(m.core(), &id, "owner").await?;
                        Ok(outcome_notice(&id, o))
                    });
                }
                if kit::ghost_button(ui, &icons::label(icons::PROHIBIT, "Give up"))
                    .on_hover_text("A workflow step waiting on it fails")
                    .clicked()
                {
                    let id = i.id.clone();
                    model.act(move |m| async move {
                        queue::cancel(m.core(), &id, "owner").await?;
                        Ok(Some(Notice::Info("Given up".into())))
                    });
                }
            });
            ui.add_space(6.0);
            field::bar(ui, |ui| {
                let hosts: Vec<(String, String)> = d
                    .snap
                    .hosts
                    .iter()
                    .filter(|h| !h.revoked)
                    .map(|h| {
                        let state = if h.online {
                            format!("{}/{} slots", h.slots_used, h.slots_max)
                        } else {
                            "offline".into()
                        };
                        (h.node_id.clone(), format!("{} · {state}", h.name))
                    })
                    .collect();
                Field::bare("Choose a host")
                    .width(280.0)
                    .select(ui, &mut self.pin_node, &hosts);
                if dialog::plain_button(
                    ui,
                    &icons::label(icons::ARROW_RIGHT, "Route there"),
                    !self.pin_node.is_empty(),
                )
                .clicked()
                {
                    let id = i.id.clone();
                    let pin = kls_router::Pin {
                        node_id: self.pin_node.clone(),
                        override_soft: self.pin_force,
                        ..Default::default()
                    };
                    model.act(move |m| async move {
                        let o = queue::pin(m.core(), &id, pin, "owner").await?;
                        Ok(outcome_notice(&id, o))
                    });
                }
            });
            Field::new("Pass soft refusals")
                .help("A nearly used window, a full host, low credit or a busy machine. Offline, missing harness and the kill switch still refuse.")
                .check(ui, &mut self.pin_force);
            ui.add_space(6.0);
            field::bar(ui, |ui| {
                let kinds: Vec<(&str, &str)> =
                    kls_router::kinds::KINDS.iter().map(|k| (*k, *k)).collect();
                Field::bare("Change the kind")
                    .width(280.0)
                    .select(ui, &mut self.kind, &kinds);
                let ready = !self.kind.is_empty() && self.kind != i.task_kind;
                if dialog::plain_button(ui, "Route as this kind", ready).clicked() {
                    let id = i.id.clone();
                    let kind = self.kind.clone();
                    model.act(move |m| async move {
                        let o = queue::set_kind(m.core(), &id, &kind, "owner").await?;
                        Ok(outcome_notice(&id, o))
                    });
                }
            });
        } else if i.source != "workflow"
            && kit::ghost_button(ui, &icons::label(icons::ARROW_COUNTER_CLOCKWISE, "Requeue"))
                .on_hover_text("A new item with the same event and request")
                .clicked()
        {
            let id = i.id.clone();
            model.act(move |m| async move {
                let n = queue::requeue(m.core(), &id, "owner").await?;
                let o = queue::route_one(m.core(), &n.id, "owner:requeue").await?;
                Ok(outcome_notice(&n.id, o))
            });
        }
        ui.add_space(10.0);
        ui.label(RichText::new("Candidates").strong());
        let ranked = dec["ranked"].as_array().cloned().unwrap_or_default();
        if ranked.is_empty() {
            ui.label(RichText::new("None passed every gate.").color(pal.muted));
        }
        for (n, c) in ranked.iter().enumerate() {
            let k = &c["candidate"];
            ui.label(format!(
                "#{} {:.2}  {} on {}  {}/{}",
                n + 1,
                c["score"].as_f64().unwrap_or(0.0),
                k["harness"].as_str().unwrap_or(""),
                k["nodeName"].as_str().unwrap_or(""),
                k["provider"].as_str().unwrap_or(""),
                k["model"].as_str().unwrap_or("")
            ))
            .on_hover_text(c["terms"].to_string());
        }
        let rejected = dec["rejected"].as_array().cloned().unwrap_or_default();
        if !rejected.is_empty() {
            ui.add_space(6.0);
            ui.label(RichText::new("Refused").strong());
            for x in &rejected {
                let k = &x["candidate"];
                let rf = &x["refusal"];
                let soft = rf["soft"].as_bool().unwrap_or(false);
                ui.add(
                    egui::Label::new(
                        RichText::new(format!(
                            "{} {} on {}: {}",
                            if soft { "◐" } else { "✕" },
                            k["harness"].as_str().unwrap_or(""),
                            k["nodeName"].as_str().unwrap_or(""),
                            rf["why"].as_str().unwrap_or("")
                        ))
                        .color(if soft { pal.amber } else { pal.red }),
                    )
                    .wrap(),
                );
            }
        }
        ui.add_space(10.0);
        egui::CollapsingHeader::new("Source event")
            .id_salt(("routing_event", &i.id))
            .show(ui, |ui| {
                let v: Value = serde_json::from_str(&i.event_json).unwrap_or_default();
                ui.monospace(serde_json::to_string_pretty(&v).unwrap_or_default());
            });
        egui::CollapsingHeader::new("Request")
            .id_salt(("routing_request", &i.id))
            .show(ui, |ui| {
                let v: Value = serde_json::from_str(&i.request_json).unwrap_or_default();
                ui.monospace(serde_json::to_string_pretty(&v).unwrap_or_default());
            });
    }

    fn capacity_ui(&mut self, ui: &mut Ui, model: &Model, d: &Data, pal: &Palette) {
        if let Some(h) = &d.snap.halted {
            kit::status_tile(ui, pal.amber, |ui| {
                ui.label(RichText::new(format!("Dispatch is held: {h}")).strong());
            });
        }
        egui::ScrollArea::vertical().id_salt("routing_capacity").auto_shrink([false, false]).show(ui, |ui| {
            egui::Grid::new("routing_hosts").striped(true).num_columns(7).spacing([16.0, 6.0]).show(ui, |ui| {
                for h in ["Host", "State", "Slots", "Load", "RAM free", "Disk free", "Plan windows"] {
                    ui.label(RichText::new(h).strong());
                }
                ui.end_row();
                for h in &d.snap.hosts {
                    let m = &h.machine;
                    ui.label(&h.name);
                    let (state, color) = if h.revoked {
                        ("revoked", pal.muted)
                    } else if h.online {
                        ("online", pal.green)
                    } else {
                        ("offline", pal.red)
                    };
                    ui.colored_label(color, state);
                    ui.colored_label(if h.slots_used >= h.slots_max { pal.amber } else { pal.text }, format!("{}/{}", h.slots_used, h.slots_max));
                    ui.label(match (m.load1, m.cpu_count) {
                        (Some(l), Some(c)) => format!("{l:.1} / {c:.0} CPU"),
                        (Some(l), None) => format!("{l:.1}"),
                        _ => "—".into(),
                    });
                    ui.label(gib(m.ram_free));
                    ui.label(gib(m.disk_free));
                    ui.horizontal_wrapped(|ui| {
                        for l in &h.plan {
                            let c = if l.used_fraction >= 1.0 {
                                pal.red
                            } else if l.used_fraction >= d.snap.skip_at {
                                pal.amber
                            } else {
                                pal.muted
                            };
                            ui.colored_label(c, format!("{} {} {:.0}%", l.provider, l.window, l.used_fraction * 100.0));
                        }
                    });
                    ui.end_row();
                }
            });
            ui.add_space(14.0);
            ui.label(RichText::new("Credit").strong());
            let mut credit: Vec<_> = d.snap.credit.iter().collect();
            credit.sort_by(|a, b| a.0.cmp(b.0));
            if credit.is_empty() {
                ui.label(RichText::new("No balances yet. OpenRouter is read from the provider; set the others here.").color(pal.muted));
            }
            for (p, c) in credit {
                let color = if c.exhausted || c.left_usd <= 0.0 {
                    pal.red
                } else if c.left_usd <= c.low_at {
                    pal.amber
                } else {
                    pal.text
                };
                ui.colored_label(color, format!("{p}: ${:.2} left ({}){}", c.left_usd, c.source, if c.exhausted { ", refused for credit" } else { "" }));
            }
            ui.add_space(6.0);
            let mut known: Vec<&String> = d.snap.credit.keys().collect();
            known.sort();
            // The range `credit::set` takes. Empty is not an error yet.
            let usd = Num::decimal(0.0, 1e7).unit("USD").step(5.0).blank();
            field::row(ui, 200.0, 2, |ui, i| match i {
                0 => {
                    Field::new("Provider")
                        .hint("openai")
                        .suggest(ui, &mut self.credit_provider, &known);
                }
                _ => {
                    Field::new("Amount").number(ui, &mut self.credit_amount, usd);
                }
            });
            ui.add_space(8.0);
            Field::new("Add to the balance")
                .help("Off replaces the balance with this amount.")
                .check(ui, &mut self.credit_top_up);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let amount = usd.read(&self.credit_amount).ok().flatten();
                let verb = if self.credit_top_up { "Add credit" } else { "Set balance" };
                if dialog::plain_button(ui, verb, amount.is_some() && !self.credit_provider.trim().is_empty()).clicked() {
                    let p = self.credit_provider.trim().to_string();
                    let a = amount.unwrap_or(0.0);
                    let top = self.credit_top_up;
                    model.act(move |m| async move {
                        let c = kls_router::credit::set(m.core(), &p, a, top, None, "owner").await?;
                        Ok(Some(Notice::Info(format!("{}: ${:.2}", c.provider, c.balance_usd))))
                    });
                    self.credit_amount.clear();
                }
            });
        });
    }

    fn rules_ui(&mut self, ui: &mut Ui, d: &Data, pal: &Palette) {
        let Some(s) = &d.settings else { return };
        ui.label(RichText::new("How work is sent where. Change these in Settings or with `keleustes config router.<key> <value>`.").color(pal.muted));
        ui.add_space(8.0);
        egui::Grid::new("routing_rules")
            .num_columns(2)
            .spacing([16.0, 6.0])
            .show(ui, |ui| {
                ui.label(RichText::new("Default kind").strong());
                ui.label(&s.default_kind);
                ui.end_row();
                ui.label(RichText::new("Classifier").strong());
                ui.label(if s.classifier {
                    "on (a local model names the kind when no rule does)"
                } else {
                    "off"
                });
                ui.end_row();
                ui.label(RichText::new("Parked items fail after").strong());
                ui.label(format!("{} h", s.park_ttl_ms / 3_600_000));
                ui.end_row();
                ui.label(RichText::new("Weights").strong());
                ui.label(serde_json::to_string(&s.weights).unwrap_or_default());
                ui.end_row();
                ui.label(RichText::new("Samples kept").strong());
                ui.label(format!(
                    "1 min for {} h · 15 min for {} days · 1 h for {} days",
                    s.retention.keep_1m / 3_600_000,
                    s.retention.keep_15m / 86_400_000,
                    s.retention.keep_1h / 86_400_000
                ));
                ui.end_row();
            });
        ui.add_space(10.0);
        ui.label(RichText::new("Kind rules").strong());
        if s.kind_rules.is_empty() {
            ui.label(RichText::new("Built-in only: labels (quick, typo, docs → code_fast; security, refactor, bug → code_smart; review; plan; question → chat; local, private → local_only), images → vision, long input → long_context.").color(pal.muted));
        }
        for r in &s.kind_rules {
            ui.monospace(serde_json::to_string(r).unwrap_or_default());
        }
        ui.add_space(10.0);
        ui.label(RichText::new("Model tiers").strong());
        if s.tiers.is_empty() {
            ui.label(RichText::new("From each factory provider: its default model for smart kinds, its fast model for the others.").color(pal.muted));
        }
        for (k, models) in &s.tiers {
            ui.label(format!("{k}: {}", models.join(" → ")));
        }
    }
}
