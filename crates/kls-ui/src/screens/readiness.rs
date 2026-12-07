//! Readiness screen: what each machine needs before the factory can work
//! there (forge sign-in, the tools CI names, author identity, commit
//! signing, SLSA), as actions with their remedies; the machines that report
//! and the repositories each one has. Mark done checks first: if the gap is
//! still there the action stays open and the problems show here.

use crate::fmt;
use crate::icons;
use crate::kit;
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::theme::{self, Palette};
use egui::{Color32, RichText, Ui};
use kls_readiness::Checked;
use kls_readiness::facts::Repo;
use kls_store::readiness::{ReadinessAction, ReadinessActionQuery, ReadinessHost};
use serde_json::Value;
use std::sync::{Arc, Mutex};

pub const READY: bool = true;

#[derive(Clone, Default)]
pub struct Data {
    hosts: Vec<ReadinessHost>,
    actions: Vec<ReadinessAction>,
    /// This machine's key.
    me: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Actions,
    Machines,
    Repos,
}

#[derive(Clone, Copy, PartialEq)]
enum Show {
    Open,
    Done,
    Dismissed,
    All,
}

impl Show {
    fn states(self) -> &'static [&'static str] {
        match self {
            Show::Open => &["open"],
            Show::Done => &["done"],
            Show::Dismissed => &["dismissed"],
            Show::All => &["open", "done", "dismissed", "archived"],
        }
    }
}

/// The last mark-done check that failed: (action id, problems).
type Blocked = Arc<Mutex<Option<(String, Vec<String>)>>>;

pub struct Screen {
    data: Loader<Arc<Data>>,
    tab: Tab,
    show: Show,
    /// A machine key, or every machine.
    machine: Option<String>,
    selected: Option<String>,
    /// The last mark-done check that failed: (action id, problems).
    blocked: Blocked,
    repos: Loader<Arc<(String, Vec<Repo>)>>,
    repos_for: Arc<Mutex<Option<String>>>,
    filter: String,
}

fn severity_color(p: &Palette, s: &str) -> Color32 {
    match s {
        "high" | "critical" => p.red,
        "medium" => p.amber,
        "low" => p.blue,
        _ => p.muted,
    }
}

fn state_color(p: &Palette, s: &str) -> Color32 {
    match s {
        "open" => p.amber,
        "done" => p.green,
        _ => p.muted,
    }
}

impl Screen {
    pub fn new(model: &Model) -> Self {
        let data = Loader::new(model, &["readiness."], |core| async move {
            let hosts = core.store().readiness_hosts().await?;
            let actions = kls_readiness::actions(
                &core,
                &ReadinessActionQuery {
                    states: vec![
                        "open".into(),
                        "done".into(),
                        "dismissed".into(),
                        "archived".into(),
                    ],
                    limit: 5000,
                    ..Default::default()
                },
            )
            .await?;
            Ok(Arc::new(Data {
                hosts,
                actions,
                me: kls_readiness::machine_key().await,
            }))
        });
        let repos_for: Arc<Mutex<Option<String>>> = Arc::default();
        let rf = repos_for.clone();
        let repos = Loader::new(model, &["readiness.run"], move |core| {
            let rf = rf.clone();
            async move {
                let chosen = rf.lock().unwrap().clone();
                let key = match chosen {
                    Some(k) => k,
                    None => kls_readiness::machine_key().await,
                };
                let rows = core.store().readiness_repos(&key, false).await?;
                Ok(Arc::new((
                    key,
                    rows.iter()
                        .map(kls_readiness::ingest::repo_from_row)
                        .collect(),
                )))
            }
        });
        Self {
            data,
            tab: Tab::Actions,
            show: Show::Open,
            machine: None,
            selected: None,
            blocked: Arc::default(),
            repos,
            repos_for,
            filter: String::new(),
        }
    }

    /// Focuses an action id, or a tab ("machines", "repos").
    pub fn focus(&mut self, id: &str) {
        match id {
            "machines" | "hosts" => self.tab = Tab::Machines,
            "repos" | "repositories" => self.tab = Tab::Repos,
            _ => {
                self.tab = Tab::Actions;
                self.show = Show::All;
                self.selected = Some(id.to_string());
            }
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, model: &Model) {
        let pal = theme::palette(ui.ctx());
        let loaded = self.data.get();
        kit::page_header(ui, icons::LIST_CHECKS, "Readiness", |ui| {
            if kit::ghost_button(ui, icons::ARROW_CLOCKWISE)
                .on_hover_text("Refresh")
                .clicked()
            {
                self.data.reload();
                self.repos.reload();
            }
            if kit::ghost_button(ui, &icons::label(icons::BROADCAST, "Rescan all"))
                .on_hover_text("Ask every reporting machine to scan now")
                .clicked()
            {
                model.act(|m| async move {
                    kls_readiness::request_rescan(m.core(), "*", &[], false, "owner").await?;
                    Ok(Some(Notice::Info("Asked every machine to scan".into())))
                });
            }
            if kit::ghost_button(ui, &icons::label(icons::PLAY, "Scan this machine"))
                .on_hover_text("Repositories, CI tools, forge sign-in, identity and signing")
                .clicked()
            {
                model.act(|m| async move {
                    let r = kls_readiness::scan_local(m.core(), "owner", None).await?;
                    Ok(Some(Notice::Info(format!(
                        "Scanned {} repositories: {} new, {} reopened, {} resolved; {} open",
                        r.repos, r.counts.new, r.counts.reopened, r.counts.resolved, r.counts.open
                    ))))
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
            let open = d.actions.iter().filter(|a| a.state == "open").count();
            if kit::tab(ui, &format!("Actions ({open})"), self.tab == Tab::Actions).clicked() {
                self.tab = Tab::Actions;
            }
            if kit::tab(
                ui,
                &format!("Machines ({})", d.hosts.len()),
                self.tab == Tab::Machines,
            )
            .clicked()
            {
                self.tab = Tab::Machines;
            }
            if kit::tab(ui, "Repositories", self.tab == Tab::Repos).clicked() {
                self.tab = Tab::Repos;
            }
        });
        ui.add_space(8.0);
        match self.tab {
            Tab::Actions => self.actions_ui(ui, model, &d, &pal),
            Tab::Machines => self.machines_ui(ui, &d, &pal),
            Tab::Repos => self.repos_ui(ui, &d, &pal),
        }
    }

    fn host_name<'a>(d: &'a Data, key: &str) -> &'a str {
        d.hosts
            .iter()
            .find(|h| h.machine_key == key)
            .map(|h| h.hostname.as_str())
            .unwrap_or("?")
    }

    fn machine_picker(&mut self, ui: &mut Ui, d: &Data) {
        let label = match &self.machine {
            Some(k) => Self::host_name(d, k).to_string(),
            None => "Every machine".into(),
        };
        egui::ComboBox::from_id_salt("readiness_machine")
            .selected_text(label)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.machine, None, "Every machine");
                for h in &d.hosts {
                    let me = if h.machine_key == d.me {
                        " (this machine)"
                    } else {
                        ""
                    };
                    ui.selectable_value(
                        &mut self.machine,
                        Some(h.machine_key.clone()),
                        format!("{}{me}", h.hostname),
                    );
                }
            });
    }

    fn actions_ui(&mut self, ui: &mut Ui, model: &Model, d: &Data, pal: &Palette) {
        ui.horizontal(|ui| {
            for (s, name) in [
                (Show::Open, "Open"),
                (Show::Done, "Done"),
                (Show::Dismissed, "Dismissed"),
                (Show::All, "All"),
            ] {
                if kit::pill(ui, name, self.show == s).clicked() {
                    self.show = s;
                }
            }
            ui.add_space(12.0);
            self.machine_picker(ui, d);
            ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .hint_text(icons::label(icons::FUNNEL, "Filter"))
                    .desired_width(200.0),
            );
        });
        ui.add_space(8.0);
        let f = self.filter.to_ascii_lowercase();
        let list: Vec<&ReadinessAction> = d
            .actions
            .iter()
            .filter(|a| self.show.states().contains(&a.state.as_str()))
            .filter(|a| self.machine.as_ref().is_none_or(|m| *m == a.machine_key))
            .filter(|a| {
                f.is_empty()
                    || a.title.to_ascii_lowercase().contains(&f)
                    || a.repo_path.to_ascii_lowercase().contains(&f)
                    || a.rule_id.contains(&f)
            })
            .collect();
        if list.is_empty() {
            kit::empty(
                ui,
                icons::CHECK_CIRCLE,
                if self.show == Show::Open {
                    "Nothing to do. Every scanned machine is ready."
                } else {
                    "No actions here."
                },
            );
            return;
        }
        if self
            .selected
            .as_ref()
            .is_none_or(|s| !list.iter().any(|a| a.id == *s))
        {
            self.selected = list.first().map(|a| a.id.clone());
        }
        kit::Split::new(320.0, 420.0, kit::Widths::First(0.42)).show(ui, |ui, col| {
            if col == 0 {
                egui::ScrollArea::vertical()
                    .id_salt("readiness_list")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for a in &list {
                            let sel = self.selected.as_deref() == Some(a.id.as_str());
                            let host = Self::host_name(d, &a.machine_key);
                            let at = if a.repo_path.is_empty() {
                                host.to_string()
                            } else {
                                format!("{host} · {}", a.repo_path)
                            };
                            if kit::item_card(ui, sel, |ui| {
                                ui.horizontal(|ui| {
                                    kit::chip(ui, &a.severity, severity_color(pal, &a.severity));
                                    if a.state != "open" {
                                        kit::chip(ui, &a.state, state_color(pal, &a.state));
                                    }
                                    ui.label(RichText::new(&a.rule_id).color(pal.muted).size(12.0));
                                });
                                ui.add(egui::Label::new(RichText::new(&a.title).strong()).wrap());
                                ui.label(RichText::new(at).color(pal.muted).size(12.0));
                            })
                            .clicked()
                            {
                                self.selected = Some(a.id.clone());
                            }
                            ui.add_space(6.0);
                        }
                    });
            } else if let Some(a) = list
                .iter()
                .find(|a| Some(a.id.as_str()) == self.selected.as_deref())
            {
                egui::ScrollArea::vertical()
                    .id_salt("readiness_detail")
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.detail_ui(ui, model, d, a, pal));
            }
        });
    }

    fn detail_ui(
        &mut self,
        ui: &mut Ui,
        model: &Model,
        d: &Data,
        a: &ReadinessAction,
        pal: &Palette,
    ) {
        let host = Self::host_name(d, &a.machine_key);
        let local = a.machine_key == d.me;
        // Fixes run on this machine, or on another through its reporter.
        let runnable = local
            || d.hosts
                .iter()
                .any(|h| h.machine_key == a.machine_key && h.state == "live");
        kit::card_head(
            ui,
            &a.title,
            &format!(
                "{}{} · seen {} · first {}",
                host,
                if a.repo_path.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", a.repo_path)
                },
                fmt::when(a.last_seen_at),
                fmt::when(a.first_seen_at)
            ),
            |ui| {
                kit::chip(ui, &a.state, state_color(pal, &a.state));
            },
        );
        ui.horizontal(|ui| {
            if a.state == "open" {
                if kit::ghost_button(ui, &icons::label(icons::CHECK, "Mark done"))
                    .on_hover_text("Checks first; stays open if the gap is still there")
                    .clicked()
                {
                    let id = a.id.clone();
                    let blocked = self.blocked.clone();
                    model.act(move |m| async move {
                        match kls_readiness::complete(m.core(), &id, "owner").await? {
                            Checked::Done { action } => {
                                *blocked.lock().unwrap() = None;
                                Ok(Some(Notice::Info(format!("Done: {}", action.title))))
                            }
                            Checked::Blocked { problems, .. } => {
                                let msg = problems.join("; ");
                                *blocked.lock().unwrap() = Some((id, problems));
                                Ok(Some(Notice::Error(format!("Still open: {msg}"))))
                            }
                        }
                    });
                }
                if kit::ghost_button(ui, &icons::label(icons::EYE_SLASH, "Dismiss"))
                    .on_hover_text("Stays dismissed while the gap persists")
                    .clicked()
                {
                    let id = a.id.clone();
                    model.act(move |m| async move {
                        kls_readiness::set_dismissed(m.core(), &id, true, "owner").await?;
                        Ok(None)
                    });
                }
            } else if a.state == "dismissed"
                && kit::ghost_button(ui, &icons::label(icons::ARROW_COUNTER_CLOCKWISE, "Restore"))
                    .clicked()
            {
                let id = a.id.clone();
                model.act(move |m| async move {
                    kls_readiness::set_dismissed(m.core(), &id, false, "owner").await?;
                    Ok(None)
                });
            }
            if !local
                && kit::ghost_button(ui, &icons::label(icons::ARROW_CLOCKWISE, "Rescan machine"))
                    .on_hover_text(format!("Ask {host} to scan now"))
                    .clicked()
            {
                let key = a.machine_key.clone();
                model.act(move |m| async move {
                    kls_readiness::request_rescan(m.core(), &key, &[], false, "owner").await?;
                    Ok(Some(Notice::Info("Rescan requested".into())))
                });
            }
        });
        // The last failed check, or the stored one.
        let problems: Vec<String> = match &*self.blocked.lock().unwrap() {
            Some((id, p)) if *id == a.id => p.clone(),
            _ => serde_json::from_str::<Value>(&a.check_result_json)
                .ok()
                .and_then(|v| v["problems"].as_array().cloned())
                .unwrap_or_default()
                .iter()
                .filter_map(|p| p.as_str().map(str::to_string))
                .collect(),
        };
        if a.state == "open" && !problems.is_empty() {
            kit::status_tile(ui, pal.red, |ui| {
                ui.label(
                    RichText::new(icons::label(
                        icons::WARNING,
                        "The last check found the gap still there",
                    ))
                    .color(pal.red)
                    .strong(),
                );
                for p in &problems {
                    ui.label(format!("• {p}"));
                }
            });
        }
        if a.state == "done" && !a.done_by.is_empty() {
            ui.label(
                RichText::new(if a.done_by == kls_readiness::reconcile::RULE_OFF {
                    format!("Closed {}: this rule is turned off", fmt::when(a.done_at))
                } else {
                    format!("Done {} by {}", fmt::when(a.done_at), a.done_by)
                })
                .color(pal.muted),
            );
        }
        let details: Value = serde_json::from_str(&a.details_json).unwrap_or_default();
        if let Some(why) = details["why"].as_str() {
            ui.add(egui::Label::new(RichText::new(why).color(pal.muted)).wrap());
        }
        kit::section(
            ui,
            icons::WRENCH,
            "How to fix it",
            false,
            |_| {},
            |ui| {
                let remedies: Value = serde_json::from_str(&a.remedies_json).unwrap_or_default();
                let list = remedies.as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    ui.label(RichText::new("No remedy recorded").color(pal.muted));
                }
                for (i, r) in list.iter().enumerate() {
                    let label = r["label"].as_str().unwrap_or("");
                    let command = r["command"].as_str().unwrap_or("");
                    ui.add(egui::Label::new(RichText::new(label).strong()).wrap());
                    match r["kind"].as_str().unwrap_or("") {
                        "link" => {
                            let url = r["url"].as_str().unwrap_or("");
                            ui.hyperlink_to(icons::label(icons::ARROW_SQUARE_OUT, url), url);
                        }
                        kind => {
                            ui.horizontal_wrapped(|ui| {
                            if !command.is_empty() {
                                ui.label(kit::mono(&format!("$ {command}"), 12.0, pal.text));
                                if kit::ghost_button(ui, icons::COPY).on_hover_text("Copy").clicked() {
                                    ui.ctx().copy_text(command.to_string());
                                }
                            }
                            if kind == "fix" && a.state == "open" {
                                let b = ui.add_enabled(
                                    runnable,
                                    egui::Button::new(icons::label(icons::PLAY, "Run")),
                                );
                                let b = if local {
                                    b.on_hover_text("Runs on this machine, then checks the action")
                                } else {
                                    b.on_hover_text(format!("Runs on {host} through its reporter, then checks the action"))
                                        .on_disabled_hover_text(format!("{host} is not reporting: copy the command there"))
                                };
                                if b.clicked() {
                                    let id = a.id.clone();
                                    let blocked = self.blocked.clone();
                                    model.act(move |m| async move {
                                        let f = kls_readiness::fix::run_fix(m.core(), &id, i, "owner").await?;
                                        Ok(Some(match f.checked {
                                            Checked::Done { action } => {
                                                *blocked.lock().unwrap() = None;
                                                Notice::Info(format!("Fixed: {}", action.title))
                                            }
                                            Checked::Blocked { problems, .. } => {
                                                let msg = problems.join("; ");
                                                *blocked.lock().unwrap() = Some((id, problems));
                                                Notice::Error(format!("Ran the fix; still open: {msg}"))
                                            }
                                        }))
                                    });
                                }
                            }
                        });
                        }
                    }
                    ui.add_space(6.0);
                }
            },
        );
        let mut rest = details.clone();
        if let Some(o) = rest.as_object_mut() {
            o.remove("why");
        }
        if rest.as_object().is_some_and(|o| !o.is_empty()) {
            egui::CollapsingHeader::new("Details")
                .id_salt(("readiness_details", &a.id))
                .show(ui, |ui| {
                    ui.label(kit::mono(
                        &serde_json::to_string_pretty(&rest).unwrap_or_default(),
                        12.0,
                        pal.muted,
                    ));
                });
        }
    }

    fn machines_ui(&mut self, ui: &mut Ui, d: &Data, pal: &Palette) {
        if d.hosts.is_empty() {
            kit::empty(
                ui,
                icons::HARD_DRIVES,
                "No machine has reported yet. Scan this machine to start.",
            );
            return;
        }
        let now = kls_store::now_ms();
        egui::ScrollArea::vertical()
            .id_salt("readiness_hosts")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for h in &d.hosts {
                    let open = d
                        .actions
                        .iter()
                        .filter(|a| a.state == "open" && a.machine_key == h.machine_key)
                        .count();
                    let me = h.machine_key == d.me;
                    let r = kit::item_card(ui, false, |ui| {
                        kit::card_head(
                            ui,
                            &format!("{}{}", h.hostname, if me { " (this machine)" } else { "" }),
                            &format!(
                                "{} {} · reported {} · by {}",
                                h.os,
                                h.arch,
                                fmt::ago(now, h.last_report_at),
                                h.owner_reporter
                            ),
                            |ui| {
                                kit::chip(
                                    ui,
                                    &h.state,
                                    if h.state == "live" {
                                        pal.green
                                    } else {
                                        pal.muted
                                    },
                                );
                                kit::chip(
                                    ui,
                                    &format!("{open} open"),
                                    if open > 0 { pal.amber } else { pal.green },
                                );
                            },
                        );
                        let clis: Vec<Value> =
                            serde_json::from_str(&h.forge_clis_json).unwrap_or_default();
                        ui.horizontal_wrapped(|ui| {
                            for c in &clis {
                                let signed = c["signedIn"].as_bool().unwrap_or(false);
                                let text = format!(
                                    "{} · {}{}",
                                    c["cli"].as_str().unwrap_or(""),
                                    c["host"].as_str().unwrap_or(""),
                                    c["account"]
                                        .as_str()
                                        .filter(|a| !a.is_empty())
                                        .map(|a| format!(" · {a}"))
                                        .unwrap_or_default()
                                );
                                kit::chip(ui, &text, if signed { pal.green } else { pal.amber });
                            }
                        });
                        let g: Value = serde_json::from_str(&h.git_global_json).unwrap_or_default();
                        ui.label(
                            RichText::new(format!(
                                "git: {} <{}> · signing {} ({})",
                                g["userName"].as_str().unwrap_or("-"),
                                g["userEmail"].as_str().unwrap_or("-"),
                                if g["commitGpgsign"].as_bool().unwrap_or(false) {
                                    "on"
                                } else {
                                    "off"
                                },
                                g["gpgFormat"]
                                    .as_str()
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or("openpgp")
                            ))
                            .color(pal.muted)
                            .size(12.0),
                        );
                    });
                    if r.clicked() {
                        self.machine = Some(h.machine_key.clone());
                        self.tab = Tab::Actions;
                    }
                    ui.add_space(6.0);
                }
            });
    }

    fn repos_ui(&mut self, ui: &mut Ui, d: &Data, pal: &Palette) {
        ui.horizontal(|ui| {
            let before = self.machine.clone();
            self.machine_picker(ui, d);
            if self.machine.is_none() {
                self.machine = Some(d.me.clone());
            }
            if before != self.machine {
                *self.repos_for.lock().unwrap() = self.machine.clone();
                self.repos.reload();
            }
            ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .hint_text(icons::label(icons::FUNNEL, "Filter"))
                    .desired_width(200.0),
            );
        });
        if *self.repos_for.lock().unwrap() != self.machine {
            *self.repos_for.lock().unwrap() = self.machine.clone();
            self.repos.reload();
        }
        ui.add_space(8.0);
        let loaded = self.repos.get();
        let repos = match loaded {
            Some(Ok(r)) => r,
            Some(Err(e)) => {
                ui.colored_label(pal.red, e);
                return;
            }
            None => {
                ui.spinner();
                return;
            }
        };
        let f = self.filter.to_ascii_lowercase();
        let list: Vec<&Repo> = repos
            .1
            .iter()
            .filter(|r| f.is_empty() || r.path.to_ascii_lowercase().contains(&f))
            .collect();
        if list.is_empty() {
            kit::empty(
                ui,
                icons::GIT_BRANCH,
                "No repositories recorded for this machine.",
            );
            return;
        }
        egui::ScrollArea::vertical()
            .id_salt("readiness_repos")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for r in list {
                    kit::item_card(ui, false, |ui| {
                        let head = if r.detached {
                            format!("detached at {}", &r.head[..r.head.len().min(10)])
                        } else {
                            format!("{} at {}", r.branch, &r.head[..r.head.len().min(10)])
                        };
                        let signing = r.commits.iter().filter(|c| c.signed()).count();
                        kit::card_head(
                            ui,
                            &r.path,
                            &format!(
                                "{head}{} · {} branches · {signing} of {} recent commits signed",
                                if r.dirty {
                                    " · uncommitted changes"
                                } else {
                                    ""
                                },
                                r.branches.len(),
                                r.commits.len()
                            ),
                            |ui| {
                                for c in &r.ci {
                                    kit::tag(ui, &c.system);
                                }
                            },
                        );
                        for m in &r.remotes {
                            let n = |v: &Option<Vec<kls_readiness::facts::Item>>| {
                                v.as_ref().map_or("?".to_string(), |v| v.len().to_string())
                            };
                            ui.horizontal_wrapped(|ui| {
                                ui.label(kit::mono(
                                    &format!("{} {}", m.name, m.url),
                                    12.0,
                                    pal.text,
                                ));
                                if m.on_forge() {
                                    ui.label(
                                        RichText::new(format!(
                                            "PRs {} · issues {}",
                                            n(&m.pulls),
                                            n(&m.issues)
                                        ))
                                        .color(pal.muted)
                                        .size(12.0),
                                    );
                                }
                            });
                        }
                    });
                    ui.add_space(6.0);
                }
            });
    }
}
