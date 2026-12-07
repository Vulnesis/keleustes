//! Repos screen. Owner: M4 GitHub workstream.
//!
//! Managed orgs and repositories, bulk switches, a repository's defaults
//! and autonomy, its open pull requests with their actions, the route to
//! GitHub (local gh, a node, or why neither) and the rate budget.

use crate::fmt;
use crate::icons;
use crate::kit;
use crate::kit::dialog::{self, Act, Dialog, Foot};
use crate::kit::field::{self, Field, Num, Sep, weight};
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::theme;
use egui_extras::{Column, TableBuilder};
use kls_core::board::sync::{BACKFILL, BackfillCounts, FIELDS, MirrorRow};
use kls_engine::triggers::RepoProfile;
use kls_forge::service::{ConnView, QuotaView};
use kls_forge::sync::PullAction;
use kls_forge::{Connection, RouteStatus};
use kls_store::github::{AUTONOMY_LEVELS, GhOrg, GhPull, GhRepo, Mirroring, RepoSettings};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

pub const READY: bool = true;

#[derive(Clone)]
struct Data {
    orgs: Vec<GhOrg>,
    repos: Vec<GhRepo>,
    open: BTreeMap<String, usize>,
    route: RouteStatus,
    quota: QuotaView,
    last_poll: Option<kls_forge::poller::PollReport>,
    local: kls_forge::LocalAuth,
    /// Every connection (github.com first) with its route, sign-in and budget.
    conns: Vec<ConnView>,
    /// Live workflows and the repositories their scope names.
    workflows: Vec<Attached>,
    /// Repo -> security alerts and risk signals seen in the last 90 days.
    findings: BTreeMap<String, i64>,
    /// Repo (lower case) -> what the repo scout found.
    profiles: BTreeMap<String, RepoProfile>,
}

/// A workflow and its scope (`owner/name`, `owner/*`, `*`).
#[derive(Clone)]
struct Attached {
    id: String,
    name: String,
    enabled: bool,
    system: bool,
    scope: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum SortBy {
    #[default]
    Name,
    Prs,
    Findings,
    Synced,
}

#[derive(Clone, Default)]
struct Detail {
    /// The repository this was loaded for. After another one is opened, the
    /// last one's detail is still here until the load finishes.
    key: String,
    repo: Option<GhRepo>,
    pulls: Vec<GhPull>,
    /// "pull request", or "merge request" on GitLab.
    noun: &'static str,
    /// "GitHub", "GitLab", …
    forge: &'static str,
}

#[derive(Default)]
enum TaskState {
    #[default]
    Idle,
    Busy,
    Done,
    Failed(String),
}

/// A dialog's background action. Its error shows in the dialog's footer and
/// as a notice, since the dialog may be closed by then.
#[derive(Clone, Default)]
pub(super) struct Task(Arc<Mutex<TaskState>>);

impl Task {
    pub fn run<F, Fut>(&self, model: &Model, f: F)
    where
        F: FnOnce(Model) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = anyhow::Result<Option<Notice>>> + Send,
    {
        let slot = self.0.clone();
        *slot.lock().unwrap() = TaskState::Busy;
        model.act(move |m| async move {
            let r = f(m).await;
            *slot.lock().unwrap() = match &r {
                Ok(_) => TaskState::Done,
                Err(e) => TaskState::Failed(format!("{e:#}")),
            };
            r
        });
    }

    pub fn busy(&self) -> bool {
        matches!(*self.0.lock().unwrap(), TaskState::Busy)
    }

    /// Why the last run failed, or nothing.
    pub fn error(&self) -> String {
        match &*self.0.lock().unwrap() {
            TaskState::Failed(e) => e.clone(),
            _ => String::new(),
        }
    }

    /// True once after a run succeeded.
    pub fn take_done(&self) -> bool {
        let mut s = self.0.lock().unwrap();
        let done = matches!(*s, TaskState::Done);
        if done {
            *s = TaskState::Idle;
        }
        done
    }
}

/// The settings dialog's unsaved values.
struct Draft {
    settings: RepoSettings,
    cap: String,
    /// The stored settings the draft started from.
    base: RepoSettings,
    revision: i64,
    saving: Task,
}

fn cap_text(cap: Option<i64>) -> String {
    cap.map(|c| c.to_string()).unwrap_or_default()
}

impl Draft {
    fn of(repo: &GhRepo) -> Self {
        Self {
            settings: repo.settings.clone(),
            cap: cap_text(repo.settings.monthly_token_cap),
            base: repo.settings.clone(),
            revision: repo.revision,
            saving: Task::default(),
        }
    }

    fn dirty(&self) -> bool {
        self.settings != self.base || self.cap.trim() != cap_text(self.base.monthly_token_cap)
    }

    /// The cap typed. A stored one nobody touched is kept whatever it is.
    fn cap(&self) -> Result<Option<i64>, &'static str> {
        let t = self.cap.trim();
        if t == cap_text(self.base.monthly_token_cap) {
            return Ok(self.base.monthly_token_cap);
        }
        if t.is_empty() {
            return Ok(None);
        }
        match t.parse::<i64>() {
            Ok(n) if n >= 0 => Ok(Some(n)),
            _ => Err("Use a whole number, 0 or more."),
        }
    }

    /// The settings to save.
    fn request(&self) -> Result<RepoSettings, &'static str> {
        Ok(RepoSettings {
            monthly_token_cap: self.cap()?,
            ..self.settings.clone()
        })
    }

    fn say(&self) -> String {
        match self.cap() {
            Err(_) => "Fix the token cap".into(),
            Ok(_) if !self.dirty() => "Nothing changed".into(),
            Ok(None) => "No token cap".into(),
            Ok(Some(n)) => format!("Records a cap of {n} tokens a month"),
        }
    }
}

/// Opts the repository out of the `known` default workflows missing from
/// `runs`, and back into those in it. Keys this version does not know stay.
fn set_runs(off: &mut Vec<String>, known: &[&str], runs: &[String]) {
    for k in known {
        let on = runs.iter().any(|r| r == k);
        if on {
            off.retain(|o| o != k);
        } else if !off.iter().any(|o| o == k) {
            off.push(k.to_string());
        }
    }
}

pub struct Screen {
    data: Loader<Data>,
    detail: Loader<Detail>,
    focus: Arc<Mutex<Option<String>>>,
    selected: BTreeSet<String>,
    filter: String,
    org: Option<String>,
    managed_only: bool,
    /// The settings dialog, while it is open.
    draft: Option<Draft>,
    reviewers: String,
    sort: SortBy,
    desc: bool,
    signin: super::forge_signin::SignIn,
    connect: super::forge_signin::Connect,
    /// AGENTS.md drafts for the open repository (row 54).
    agents_md: super::init_draft::Window,
    /// Board project <-> repository mirror rows (`github.issue_mirror`).
    mirrors: Loader<Mirrors>,
    /// The issue mirror dialog, while it is open.
    mirror_draft: Option<MirrorDraft>,
    /// The connection whose removal waits for a yes.
    removing: Option<Connection>,
}

/// The mirror rows, backfill counts per repository and the known projects.
#[derive(Clone)]
struct Mirrors {
    rows: Vec<MirrorRow>,
    counts: BTreeMap<String, BackfillCounts>,
    projects: Vec<String>,
}

/// The unsaved mirror row of the open repository.
struct MirrorDraft {
    repo: String,
    row: MirrorRow,
    hours: String,
    /// The stored row the draft started from.
    base: Option<MirrorRow>,
    /// "Stop mirroring" waits for a yes.
    stopping: bool,
    saving: Task,
}

impl MirrorDraft {
    /// Every mirror row with this one in place, ready to save.
    fn request(&self, rows: &[MirrorRow]) -> Result<Vec<MirrorRow>, &'static str> {
        let hours = match self.hours.trim().parse::<i64>() {
            Ok(h) if h >= 0 => h,
            _ => return Err("Fix the hours"),
        };
        let project = self.row.project.trim();
        if project.is_empty() {
            return Err("Name a board project");
        }
        let row = MirrorRow {
            project: project.into(),
            repo: self.repo.clone(),
            escalate_hours: hours,
            ..self.row.clone()
        };
        Ok(rows_with(rows, &self.repo, Some(row)))
    }

    /// A field's rule. "Ask" is no rule at all, so picking it drops the key.
    fn set_rule(&mut self, f: &str, rule: String) {
        if rule == "ask" {
            self.row.rules.remove(f);
        } else {
            self.row.rules.insert(f.to_string(), rule);
        }
    }

    fn say(&self) -> String {
        if let Err(why) = self.request(&[]) {
            return why.into();
        }
        if !self.dirty() {
            return "Nothing changed".into();
        }
        let ask: Vec<&str> = FIELDS
            .into_iter()
            // Core asks for any rule it does not know.
            .filter(|f| {
                let r = self.row.rules.get(*f).map(String::as_str);
                !matches!(r, Some("board" | "github"))
            })
            .collect();
        if ask.is_empty() {
            "Conflicts settle without you".into()
        } else {
            format!("You decide conflicts in {}", ask.join(", "))
        }
    }

    fn of(repo: &str, stored: Option<&MirrorRow>) -> Self {
        let row = stored.cloned().unwrap_or_else(|| MirrorRow {
            repo: repo.into(),
            ..Default::default()
        });
        Self {
            repo: repo.into(),
            hours: row.escalate_hours.to_string(),
            row,
            base: stored.cloned(),
            stopping: false,
            saving: Task::default(),
        }
    }

    fn dirty(&self) -> bool {
        let base = self.base.clone().unwrap_or_else(|| MirrorRow {
            repo: self.repo.clone(),
            ..Default::default()
        });
        self.base.is_none()
            || self.row != base
            || self.hours.trim() != base.escalate_hours.to_string()
    }
}

impl Screen {
    pub fn new(model: &Model) -> Self {
        let data = Loader::new(
            model,
            &["github.", "node.", "forge.", "workflow."],
            |core| async move {
                let svc = kls_forge::service(&core);
                let mut route = svc.route().await;
                let local = svc.local_auth().await;
                // Signed in elsewhere (the CLI, a terminal): take the local route now.
                if local.signed_in() && route.route != kls_forge::Route::Local {
                    route = svc.recheck_route().await;
                }
                let store = core.store();
                let mut open = BTreeMap::new();
                for p in store.gh_pulls(None, Some("open")).await? {
                    *open.entry(p.repo).or_insert(0) += 1;
                }
                let repos = store.gh_repos(None).await?;
                let mut profiles = BTreeMap::new();
                for r in &repos {
                    if let Some(s) = store.setting(&RepoProfile::key(&r.full_name)).await?
                        && let Ok(p) = serde_json::from_str::<RepoProfile>(&s)
                    {
                        profiles.insert(r.full_name.to_lowercase(), p);
                    }
                }
                Ok(Data {
                    workflows: attached_workflows(&core).await?,
                    findings: findings_by_repo(&core).await?,
                    profiles,
                    orgs: store.gh_orgs().await?,
                    repos,
                    open,
                    route,
                    quota: svc.quota().await?,
                    last_poll: svc.last_poll(),
                    local,
                    conns: svc.connection_views().await.unwrap_or_default(),
                })
            },
        );
        let focus: Arc<Mutex<Option<String>>> = Arc::default();
        let f2 = focus.clone();
        let detail = Loader::new(model, &["github."], move |core| {
            let f = f2.lock().unwrap().clone();
            async move {
                let Some(repo) = f else {
                    return Ok(Detail::default());
                };
                let store = core.store();
                let kind = kls_forge::service(&core)
                    .connection_of(&repo)
                    .await
                    .map(|c| c.kind)
                    .ok();
                Ok(Detail {
                    repo: store.gh_repo(&repo).await?,
                    pulls: store.gh_pulls(Some(&repo), Some("open")).await?,
                    noun: kind.map(|k| k.pr_noun()).unwrap_or("pull request"),
                    forge: match kind {
                        None | Some(kls_forge::ForgeKind::Ghes) => "GitHub",
                        Some(k) => k.label(),
                    },
                    key: repo,
                })
            }
        });
        Self {
            data,
            detail,
            focus,
            selected: BTreeSet::new(),
            filter: String::new(),
            org: None,
            managed_only: false,
            draft: None,
            reviewers: String::new(),
            sort: SortBy::Name,
            desc: false,
            signin: Default::default(),
            connect: Default::default(),
            agents_md: super::init_draft::Window::new(model),
            mirrors: Loader::new(model, &["audit.appended", "card."], |core| async move {
                let mut projects = BTreeSet::new();
                for c in core.store().cards(false).await? {
                    for l in &c.labels {
                        if let Some(p) = l.strip_prefix(kls_core::board::sync::BOARD_ONLY_PREFIX) {
                            projects.insert(p.to_string());
                        }
                    }
                }
                Ok(Mirrors {
                    rows: core.issue_mirrors().await?,
                    counts: core.backfill_counts().await?,
                    projects: projects.into_iter().collect(),
                })
            }),
            mirror_draft: None,
            removing: None,
        }
    }

    /// Opens a repository (`owner/name`) in the detail panel.
    pub fn focus(&mut self, id: &str) {
        // keleustes://repos/signin[:refresh][:browser|:token][@<connection id>]
        if let Some(rest) = id.strip_prefix("signin") {
            let (rest, conn) = match rest.split_once('@') {
                Some((r, c)) => (r, Some(c.to_string())),
                None => (rest, None),
            };
            let parts: Vec<&str> = rest.split(':').filter(|s| !s.is_empty()).collect();
            match conn {
                Some(c) if c != kls_store::github::GITHUB_COM => {
                    self.signin.open_id(&c, parts.contains(&"refresh"))
                }
                _ => self.signin.open(parts.contains(&"refresh")),
            }
            self.signin
                .preset(parts.contains(&"token"), parts.contains(&"browser"));
            return;
        }
        // keleustes://repos/connect[:gitlab|:codeberg|…]
        if let Some(rest) = id.strip_prefix("connect") {
            self.connect.open(rest.trim_start_matches(':'));
            return;
        }
        let repo = id.split('#').next().unwrap_or(id).to_string();
        *self.focus.lock().unwrap() = Some(repo);
        self.draft = None;
        self.mirror_draft = None;
        self.detail.reload();
    }

    fn open(&self) -> Option<String> {
        self.focus.lock().unwrap().clone()
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        let p = theme::palette(ui.ctx());
        kit::page_header(ui, icons::GIT_BRANCH, "Repositories", |ui| {
            if theme::primary_button(ui, &icons::label(icons::ARROWS_CLOCKWISE, "Refresh orgs"))
                .clicked()
            {
                refresh_orgs(model);
            }
            if kit::ghost_button(ui, &icons::label(icons::DOWNLOAD_SIMPLE, "Poll")).clicked() {
                model.act(|m| async move {
                    let r = kls_forge::service(m.core()).poll_once().await?;
                    Ok(Some(Notice::Info(match r.refused {
                        Some(why) => format!("Poll stopped: {why}"),
                        None => format!(
                            "Polled {} repositories: {} pulls, {} issues changed",
                            r.repos, r.pulls_changed, r.issues_changed
                        ),
                    })))
                });
            }
            if kit::ghost_button(ui, &icons::label(icons::PLUGS_CONNECTED, "Recheck"))
                .on_hover_text("Recheck route to GitHub")
                .clicked()
            {
                model.act(|m| async move {
                    let s = kls_forge::service(m.core()).recheck_route().await;
                    Ok(Some(Notice::Info(format!("GitHub {}", s.label()))))
                });
            }
        });
        self.agents_md.ui(ui.ctx(), model);
        if self.signin.ui(ui, model) {
            self.data.reload();
        }
        if let Some(conn) = self.connect.ui(ui, model) {
            self.signin.open_conn(conn, false);
            self.data.reload();
        }
        let data = match self.data.get() {
            None => {
                ui.spinner();
                return;
            }
            Some(Err(e)) => {
                ui.colored_label(p.red, e);
                return;
            }
            Some(Ok(d)) => d,
        };
        egui::ScrollArea::vertical()
            .id_salt("repos_page")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if let Some(refresh) = status_tiles(ui, &data) {
                    self.signin.open(refresh);
                }
                ui.add_space(10.0);
                match connections_strip(ui, model, &data) {
                    Some(StripAction::SignIn(c, refresh)) => self.signin.open_conn(*c, refresh),
                    Some(StripAction::Connect) => self.connect.open(""),
                    Some(StripAction::Remove(c)) => self.removing = Some(*c),
                    None => {}
                }
                self.confirm_remove(ui.ctx(), model);
                ui.add_space(14.0);
                if self.open().is_some() {
                    kit::Split::new(560.0, 340.0, kit::Widths::Second(0.34)).show(
                        ui,
                        |ui, side| {
                            if side == 0 {
                                self.repo_table(ui, model, &data);
                            } else {
                                self.detail_panel(ui, model);
                            }
                        },
                    );
                } else {
                    self.repo_table(ui, model, &data);
                }
            });
    }

    fn confirm_remove(&mut self, ctx: &egui::Context, model: &Model) {
        let Some(c) = &self.removing else { return };
        let title = format!("Remove {}?", c.name());
        match dialog::confirm(ctx, "forge_remove", icons::TRASH, &title, "Remove", |ui| {
            let p = theme::palette(ui.ctx());
            ui.label(kit::mono(&c.host, 13.0, p.text));
            ui.label(
                "Its orgs and repositories leave this list with their settings. Nothing changes on the forge.",
            );
        }) {
            Act::Go => {
                let id = c.id.clone();
                model.act(move |m| async move {
                    kls_forge::service(m.core())
                        .remove_connection(&id, "user")
                        .await?;
                    Ok(Some(Notice::Info("Connection removed".into())))
                });
                self.removing = None;
            }
            Act::Close => self.removing = None,
            _ => {}
        }
    }

    /// The org filter: one chip per org, with its switches in a menu.
    fn orgs_bar(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data) {
        let p = theme::palette(ui.ctx());
        ui.horizontal_wrapped(|ui| {
            ui.label(kit::caps(&icons::label(icons::USERS, "Orgs"), p.muted));
            if data.orgs.is_empty() {
                ui.label(egui::RichText::new("No orgs").color(p.muted));
                return;
            }
            if kit::pick_chip(ui, "All", self.org.is_none(), p.muted).clicked() {
                self.org = None;
            }
            for o in &data.orgs {
                let label = format!(
                    "{}{} {}",
                    if o.kind == "User" {
                        format!("{} ", icons::USER)
                    } else {
                        String::new()
                    },
                    o.login,
                    o.repo_count
                );
                let color = if !o.enabled {
                    p.red
                } else if o.managed {
                    p.cyan
                } else {
                    p.muted
                };
                let hover = match (o.managed, o.enabled) {
                    (_, false) => "Disabled",
                    (true, true) => "Managed",
                    (false, true) => "Not managed",
                };
                if kit::pick_chip(ui, &label, self.org.as_deref() == Some(&o.login), color)
                    .on_hover_text(hover)
                    .clicked()
                {
                    self.org = Some(o.login.clone());
                }
                ui.menu_button(icons::CARET_DOWN, |ui| {
                    ui.set_width(230.0);
                    ui.spacing_mut().item_spacing.y = 8.0;
                    let mut managed = o.managed;
                    if Field::new("Managed").switch(ui, &mut managed).changed() {
                        let login = o.login.clone();
                        model.act(move |m| async move {
                            kls_forge::service(m.core())
                                .set_org_managed(&login, managed)
                                .await?;
                            Ok(None)
                        });
                        ui.close();
                    }
                    if ui
                        .button(icons::label(icons::ARROWS_CLOCKWISE, "Refresh"))
                        .clicked()
                    {
                        let login = o.login.clone();
                        model.act(move |m| async move {
                            let r = kls_forge::service(m.core())
                                .refresh_org_repos(&login)
                                .await?;
                            Ok(Some(Notice::Info(format!(
                                "{login}: {} repositories",
                                r.repos
                            ))))
                        });
                        ui.close();
                    }
                    let toggle = if o.enabled {
                        icons::label(icons::POWER, "Disable")
                    } else {
                        icons::label(icons::POWER, "Enable")
                    };
                    let hit = ui.button(toggle).clicked();
                    field::help_line(
                        ui,
                        "A disabled org starts no new work. Its data stays.",
                        p.muted,
                    );
                    if hit {
                        let login = o.login.clone();
                        let on = !o.enabled;
                        model.act(move |m| async move {
                            kls_forge::service(m.core())
                                .set_org_enabled(&login, on)
                                .await?;
                            Ok(None)
                        });
                        ui.close();
                    }
                })
                .response
                .on_hover_text(format!("{} options", o.login));
            }
        });
    }

    fn filter_bar(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui.ctx());
        // From the right, so the search box takes what the filter leaves.
        let row = egui::Layout::right_to_left(egui::Align::Min);
        let size = egui::vec2(ui.available_width(), field::HEIGHT);
        ui.allocate_ui_with_layout(size, row, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            Field::new("Show").filter(
                ui,
                &mut self.managed_only,
                &false,
                &[(false, "All"), (true, "Managed only")],
            );
            Field::search("owner/name").text(ui, &mut self.filter);
        });
        ui.add_space(4.0);
        let n = usize::from(!self.filter.is_empty())
            + usize::from(self.managed_only)
            + usize::from(self.org.is_some());
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(filters_on(n)).size(13.0).color(p.muted));
            if n > 0 && kit::link(ui, "Clear", p.text).clicked() {
                self.filter.clear();
                self.managed_only = false;
                self.org = None;
            }
        });
    }

    fn repo_table(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data) {
        let p = theme::palette(ui.ctx());
        kit::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Toolbar: org filter, search, bulk actions.
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.orgs_bar(ui, model, data);
                    ui.add_space(8.0);
                    self.filter_bar(ui);
                    if !self.selected.is_empty() {
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            self.bulk_bar(ui, model, &data.repos, &data.workflows);
                        });
                    }
                });
            kit::hline_full(ui, p.line);
            let q = self.filter.to_lowercase();
            let rows: Vec<&GhRepo> = data
                .repos
                .iter()
                .filter(|r| self.org.as_ref().is_none_or(|o| &r.owner == o))
                .filter(|r| !self.managed_only || r.managed)
                .filter(|r| q.is_empty() || r.full_name.to_lowercase().contains(&q))
                .collect();
            let mut rows = rows;
            sort_rows(&mut rows, self.sort, self.desc, data);
            if rows.is_empty() {
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(12, 14))
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(icons::label(icons::GIT_BRANCH, "No repositories"))
                                .color(p.muted),
                        )
                        .on_hover_text("Manage an org, or Refresh orgs");
                    });
                return;
            }
            let open_repo = self.open();
            let mut clicked: Option<String> = None;
            let mut lines: Vec<egui::Rect> = Vec::new();
            egui::ScrollArea::horizontal()
                .id_salt("repos_table_h")
                .show(ui, |ui| {
                    egui::Frame::new()
                        .inner_margin(egui::Margin::symmetric(8, 0))
                        .show(ui, |ui| {
                            TableBuilder::new(ui)
                                .id_salt("repos_table")
                                .striped(false)
                                .resizable(true)
                                .vscroll(false)
                                .sense(egui::Sense::click())
                                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                                .column(Column::auto())
                                .column(Column::remainder().at_least(200.0))
                                .column(Column::auto().at_least(70.0))
                                .column(Column::auto().at_least(110.0))
                                .column(Column::auto().at_least(140.0))
                                .column(Column::auto().at_least(80.0))
                                .column(Column::auto().at_least(70.0))
                                .column(Column::auto().at_least(90.0))
                                .column(Column::auto().at_least(70.0))
                                .column(Column::auto().at_least(60.0))
                                .header(34.0, |mut h| {
                                    let (r, _) = h.col(|ui| {
                                        let all = rows
                                            .iter()
                                            .all(|r| self.selected.contains(&r.full_name));
                                        let mut v = all;
                                        if Field::bare("Select all").check(ui, &mut v).changed() {
                                            for r in &rows {
                                                if v {
                                                    self.selected.insert(r.full_name.clone());
                                                } else {
                                                    self.selected.remove(&r.full_name);
                                                }
                                            }
                                        }
                                    });
                                    lines.push(r);
                                    for (t, by) in [
                                        ("Repository", Some(SortBy::Name)),
                                        ("Open PRs", Some(SortBy::Prs)),
                                        ("Autonomy", None),
                                        ("Mirroring", None),
                                        ("Managed", None),
                                        ("Synced", Some(SortBy::Synced)),
                                        ("Signals", None),
                                        ("Findings", Some(SortBy::Findings)),
                                        ("SLSA", None),
                                    ] {
                                        let (r, _) = h.col(|ui| match by {
                                            Some(b) => {
                                                let arrow = match (self.sort == b, self.desc) {
                                                    (true, true) => icons::ARROW_DOWN,
                                                    (true, false) => icons::ARROW_UP,
                                                    _ => "",
                                                };
                                                if ui
                                                    .add(
                                                        egui::Label::new(kit::caps(
                                                            &format!("{t} {arrow}"),
                                                            p.muted,
                                                        ))
                                                        .sense(egui::Sense::click()),
                                                    )
                                                    .on_hover_text("Sort")
                                                    .clicked()
                                                {
                                                    if self.sort == b {
                                                        self.desc = !self.desc;
                                                    } else {
                                                        self.sort = b;
                                                        self.desc = b != SortBy::Name;
                                                    }
                                                }
                                            }
                                            None => kit::th(ui, t),
                                        });
                                        lines.push(r);
                                    }
                                })
                                .body(|mut body| {
                                    let now = kls_store::now_ms();
                                    for r in &rows {
                                        body.row(36.0, |mut row| {
                                            row.set_selected(
                                                open_repo.as_deref() == Some(&r.full_name),
                                            );
                                            row.col(|ui| {
                                                let mut v = self.selected.contains(&r.full_name);
                                                let name = format!("Select {}", r.full_name);
                                                if Field::bare(name).check(ui, &mut v).changed() {
                                                    if v {
                                                        self.selected.insert(r.full_name.clone());
                                                    } else {
                                                        self.selected.remove(&r.full_name);
                                                    }
                                                }
                                            });
                                            row.col(|ui| {
                                                let vis = if r.visibility == "public" {
                                                    icons::GLOBE
                                                } else {
                                                    icons::LOCK_SIMPLE
                                                };
                                                ui.label(egui::RichText::new(vis).color(p.muted))
                                                    .on_hover_text(&r.visibility);
                                                let (host, name) = split_host(&r.full_name);
                                                if let Some(h) = host {
                                                    kit::chip(
                                                        ui,
                                                        &icons::label(host_icon(&data.conns, h), h),
                                                        p.muted,
                                                    );
                                                }
                                                let mut text = egui::RichText::new(name).strong();
                                                if r.archived {
                                                    text = text.color(p.muted);
                                                }
                                                ui.add(egui::Label::new(text).truncate())
                                                    .on_hover_text(&r.description);
                                                if r.archived {
                                                    ui.label(
                                                        egui::RichText::new(icons::ARCHIVE)
                                                            .color(p.muted),
                                                    )
                                                    .on_hover_text("Archived");
                                                }
                                            });
                                            row.col(|ui| {
                                                let n = data
                                                    .open
                                                    .get(&r.full_name)
                                                    .copied()
                                                    .unwrap_or(0);
                                                ui.label(
                                                    egui::RichText::new(n.to_string()).monospace(),
                                                );
                                            });
                                            row.col(|ui| {
                                                let a = &r.settings.autonomy;
                                                // A cell is as tall as its row, and a chip fills it.
                                                ui.horizontal(|ui| {
                                                    kit::chip(
                                                        ui,
                                                        autonomy_word(a),
                                                        autonomy_color(&p, a),
                                                    )
                                                });
                                            });
                                            row.col(|ui| {
                                                ui.label(
                                                    egui::RichText::new(mirroring_word(r))
                                                        .color(p.muted),
                                                );
                                            });
                                            row.col(|ui| {
                                                let (c, w) = if r.managed {
                                                    (p.green, "yes")
                                                } else {
                                                    (p.muted, "no")
                                                };
                                                kit::dot(ui, c);
                                                ui.label(egui::RichText::new(w).color(c));
                                            });
                                            row.col(|ui| {
                                                ui.label(
                                                    egui::RichText::new(if r.synced_at > 0 {
                                                        fmt::ago(now, r.synced_at)
                                                    } else {
                                                        "-".into()
                                                    })
                                                    .color(p.muted),
                                                );
                                            });
                                            row.col(|ui| signal_chips(ui, r, data, &p));
                                            row.col(|ui| {
                                                match data.findings.get(&r.full_name.to_lowercase())
                                                {
                                                    Some(n) => {
                                                        ui.label(
                                                            egui::RichText::new(n.to_string())
                                                                .monospace()
                                                                .color(p.amber),
                                                        )
                                                        .on_hover_text(
                                                            "Alerts and risk signals, 90d",
                                                        );
                                                    }
                                                    None => {
                                                        ui.label(
                                                            egui::RichText::new("-").color(p.muted),
                                                        );
                                                    }
                                                }
                                            });
                                            row.col(|ui| {
                                                let (w, hover) = slsa_word(
                                                    data.profiles.get(&r.full_name.to_lowercase()),
                                                );
                                                ui.label(
                                                    egui::RichText::new(w)
                                                        .monospace()
                                                        .color(p.muted),
                                                )
                                                .on_hover_text(hover);
                                            });
                                            let resp = row.response();
                                            lines.push(resp.rect);
                                            if resp.clicked() {
                                                clicked = Some(r.full_name.clone());
                                            }
                                        });
                                    }
                                });
                        });
                });
            kit::row_lines(ui, &lines, p.line);
            if let Some(r) = clicked {
                self.focus(&r);
            }
        });
    }

    fn bulk_bar(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        repos: &[GhRepo],
        workflows: &[Attached],
    ) {
        let p = theme::palette(ui.ctx());
        let sel: Vec<String> = self.selected.iter().cloned().collect();
        let n = sel.len();
        ui.label(egui::RichText::new(format!("{n} selected")).color(p.muted));
        let run = |sel: Vec<String>, managed: bool| {
            model.act(move |m| async move {
                let k = kls_forge::service(m.core())
                    .set_repos_managed(&sel, managed)
                    .await?;
                Ok(Some(Notice::Info(format!(
                    "{k} repositories {}",
                    if managed {
                        "managed"
                    } else {
                        "no longer managed"
                    }
                ))))
            })
        };
        if kit::ghost_button(ui, &icons::label(icons::CHECK, "Manage")).clicked() {
            run(sel.clone(), true);
        }
        if kit::ghost_button(ui, &icons::label(icons::PROHIBIT, "Unmanage")).clicked() {
            run(sel.clone(), false);
        }
        let mirror = |sel: Vec<String>, f: fn(&mut Mirroring, bool), on: bool| {
            // Each repository keeps its other switches.
            let current: Vec<(String, Mirroring)> = repos
                .iter()
                .filter(|r| sel.contains(&r.full_name))
                .map(|r| {
                    let mut m = Mirroring {
                        pulls: r.mirror_pulls,
                        issues: r.mirror_issues,
                        labels: r.sync_labels,
                    };
                    f(&mut m, on);
                    (r.full_name.clone(), m)
                })
                .collect();
            model.act(move |m| async move {
                let svc = kls_forge::service(m.core());
                for (r, mir) in current {
                    svc.set_mirroring(&[r], mir).await?;
                }
                Ok(None)
            });
        };
        for (label, f) in [
            (
                "Mirror pulls",
                (|m: &mut Mirroring, on| m.pulls = on) as fn(&mut Mirroring, bool),
            ),
            ("Mirror issues", |m: &mut Mirroring, on| m.issues = on),
            ("Keep labels", |m: &mut Mirroring, on| m.labels = on),
        ] {
            ui.menu_button(icons::label(icons::ARROWS_CLOCKWISE, label), |ui| {
                if ui.button(icons::label(icons::CHECK, "On")).clicked() {
                    mirror(sel.clone(), f, true);
                    ui.close();
                }
                if ui.button(icons::label(icons::MINUS, "Off")).clicked() {
                    mirror(sel.clone(), f, false);
                    ui.close();
                }
            });
        }
        if kit::ghost_button(ui, &icons::label(icons::TAG, "Sync labels"))
            .on_hover_text("Create sf: labels (one call per missing label; 1 to 20 repos)")
            .clicked()
        {
            let s = sel.clone();
            model.act(move |m| async move {
                let res = kls_forge::service(m.core()).sync_labels(&s).await?;
                let created: usize = res.iter().map(|r| r.created.len()).sum();
                let failed: Vec<String> = res
                    .iter()
                    .filter(|r| !r.error.is_empty())
                    .map(|r| format!("{}: {}", r.repo, r.error))
                    .collect();
                Ok(Some(if failed.is_empty() {
                    Notice::Info(format!("Created {created} labels"))
                } else {
                    Notice::Error(failed.join("; "))
                }))
            });
        }
        let watched: Vec<(String, RepoSettings, i64)> = repos
            .iter()
            .filter(|r| sel.contains(&r.full_name) && r.settings.watched)
            .map(|r| {
                let mut s = r.settings.clone();
                s.watched = false;
                (r.full_name.clone(), s, r.revision)
            })
            .collect();
        if !watched.is_empty()
            && kit::ghost_button(ui, &icons::label(icons::EYE_SLASH, "Stop watching"))
                .on_hover_text(format!("{} watched", watched.len()))
                .clicked()
        {
            model.act(move |m| async move {
                let svc = kls_forge::service(m.core());
                let n = watched.len();
                for (r, s, rev) in watched {
                    svc.save_repo_settings(&r, &s, rev).await?;
                }
                Ok(Some(Notice::Info(format!("Stopped watching {n}"))))
            });
        }
        if !workflows.is_empty() {
            ui.menu_button(icons::label(icons::FLOW_ARROW, "Attach"), |ui| {
                for w in workflows {
                    if ui
                        .button(icons::label(icons::FLOW_ARROW, &w.name))
                        .on_hover_text("Add to the workflow's scope and publish")
                        .clicked()
                    {
                        let id = w.id.clone();
                        let s = sel.clone();
                        model.act(move |m| async move {
                            let n = attach_repos(m.core(), &id, &s).await?;
                            Ok(Some(Notice::Info(format!("Attached {n}"))))
                        });
                        ui.close();
                    }
                }
            });
        }
        if kit::ghost_button(ui, &icons::label(icons::X, "Clear selection")).clicked() {
            self.selected.clear();
        }
    }

    fn detail_panel(&mut self, ui: &mut egui::Ui, model: &Model) {
        kit::glow(ui)
            .inner_margin(egui::Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                self.detail_body(ui, model);
            });
    }

    fn detail_body(&mut self, ui: &mut egui::Ui, model: &Model) {
        let p = theme::palette(ui.ctx());
        let Some(open) = self.open() else { return };
        ui.horizontal(|ui| {
            ui.label(kit::caps("Repository", p.gold_text));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if kit::ghost_button(ui, icons::X)
                    .on_hover_text("Close")
                    .clicked()
                {
                    *self.focus.lock().unwrap() = None;
                    self.draft = None;
                    self.mirror_draft = None;
                }
                if kit::ghost_button(ui, &icons::label(icons::FILE_TEXT, "Draft AGENTS.md"))
                    .on_hover_text("A host drafts it and you review it before anything is opened")
                    .clicked()
                {
                    let noun = match self.detail.get() {
                        Some(Ok(d)) if d.key == open => noun_or_default(d.noun),
                        _ => noun_or_default(""),
                    };
                    self.agents_md.open(&open, noun);
                }
                if kit::ghost_button(ui, icons::ARROWS_CLOCKWISE)
                    .on_hover_text("Refresh repository and pulls")
                    .clicked()
                {
                    let r = open.clone();
                    model.act(move |m| async move {
                        kls_forge::service(m.core()).refresh_repo(&r).await?;
                        Ok(None)
                    });
                }
            });
        });
        ui.label(egui::RichText::new(&open).size(20.0).strong());
        let detail = match self.detail.get() {
            Some(Ok(d)) => d,
            Some(Err(e)) => {
                ui.colored_label(p.red, e);
                return;
            }
            None => {
                ui.spinner();
                return;
            }
        };
        if detail.key != open {
            ui.spinner();
            return;
        }
        let Some(repo) = detail.repo.clone() else {
            kit::empty(ui, icons::GIT_BRANCH, "Not in the list of repositories");
            return;
        };
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(icons::label(
                    if repo.visibility == "public" {
                        icons::EYE
                    } else {
                        icons::LOCK_SIMPLE
                    },
                    &repo.visibility,
                ))
                .color(p.muted),
            );
            ui.label(
                egui::RichText::new(icons::label(icons::GIT_BRANCH, &repo.default_branch))
                    .color(p.muted),
            )
            .on_hover_text("Default branch");
            if !repo.can_push {
                kit::chip(ui, &icons::label(icons::LOCK_SIMPLE, "read only"), p.amber);
            }
            if !repo.html_url.is_empty() {
                ui.hyperlink_to(
                    icons::label(icons::ARROW_SQUARE_OUT, detail.forge),
                    &repo.html_url,
                );
            }
        });
        ui.add_space(8.0);

        // Settings and the issue mirror, each edited in its own dialog.
        let mirrors = self.mirrors.get();
        self.overview(ui, &repo, &mirrors);
        self.settings_dialog(ui.ctx(), model, &repo, &detail);
        if let Some(Ok(m)) = &mirrors {
            self.mirror_dialog(ui.ctx(), model, m, detail.forge);
        }

        // Mirroring switches (applied at once).
        ui.add_space(14.0);
        ui.label(kit::caps("Mirroring", p.muted));
        ui.add_space(6.0);
        let mut m = Mirroring {
            pulls: repo.mirror_pulls,
            issues: repo.mirror_issues,
            labels: repo.sync_labels,
        };
        let mut managed = repo.managed;
        let mut changed = false;
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 12.0;
            if Field::new("Managed").switch(ui, &mut managed).changed() {
                let r = open.clone();
                model.act(move |mm| async move {
                    kls_forge::service(mm.core())
                        .set_repos_managed(&[r], managed)
                        .await?;
                    Ok(None)
                });
            }
            changed |= Field::new("Mirror pulls")
                .switch(ui, &mut m.pulls)
                .changed();
            changed |= Field::new("Mirror issues")
                .help("Issue events feed the board.")
                .switch(ui, &mut m.issues)
                .changed();
            changed |= Field::new("Keep labels")
                .help("Keeps the sf: labels on the repository.")
                .switch(ui, &mut m.labels)
                .changed();
        });
        if changed {
            let r = open.clone();
            model.act(move |mm| async move {
                kls_forge::service(mm.core()).set_mirroring(&[r], m).await?;
                Ok(None)
            });
        }

        // Attached workflows.
        ui.add_space(12.0);
        let attached: Vec<Attached> = self
            .data
            .get()
            .and_then(|d| d.ok())
            .map(|d| d.workflows)
            .unwrap_or_default()
            .into_iter()
            .filter(|w| kls_engine::ops::attached_to(&w.scope, &open))
            .collect();
        ui.label(kit::caps(
            &icons::label(icons::FLOW_ARROW, &format!("Workflows {}", attached.len())),
            p.muted,
        ));
        if attached.is_empty() {
            ui.label(
                egui::RichText::new(icons::label(icons::MINUS, "None attached")).color(p.muted),
            );
        }
        ui.horizontal_wrapped(|ui| {
            for w in &attached {
                let c = if w.enabled { p.cyan } else { p.muted };
                let icon = if w.system {
                    icons::SPARKLE
                } else {
                    icons::FLOW_ARROW
                };
                kit::chip(ui, &icons::label(icon, &w.name), c).on_hover_text(format!(
                    "{} · {}",
                    if w.enabled { "on" } else { "off" },
                    if w.scope.is_empty() {
                        "any repository".to_string()
                    } else {
                        w.scope.join(", ")
                    }
                ));
            }
        });

        // Pull requests.
        ui.add_space(12.0);
        ui.label(kit::caps(
            &icons::label(
                icons::GIT_PULL_REQUEST,
                &format!("{} {}", plural_title(detail.noun), detail.pulls.len()),
            ),
            p.muted,
        ));
        ui.add_space(6.0);
        Field::new("Reviewers")
            .hint("ana, acme/ops")
            .help("Request asks these people. Press Enter after each name.")
            .tags_str(ui, &mut self.reviewers, Sep::Space);
        ui.add_space(4.0);
        if detail.pulls.is_empty() {
            ui.label(
                egui::RichText::new(if repo.mirror_pulls {
                    icons::label(
                        icons::CHECK,
                        &format!("No open {}s", noun_or_default(detail.noun)),
                    )
                } else {
                    icons::label(icons::MINUS, "Mirroring off")
                })
                .color(p.muted),
            );
        }
        let reviewers = Sep::Space.split(&self.reviewers);
        for pr in &detail.pulls {
            ui.add_space(6.0);
            kit::card(ui)
                .fill(p.panel2)
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    pull_card(
                        ui,
                        model,
                        pr,
                        &repo,
                        &reviewers,
                        noun_or_default(detail.noun),
                    );
                });
        }
    }

    /// What is set now, and the two dialogs that change it.
    fn overview(
        &mut self,
        ui: &mut egui::Ui,
        repo: &GhRepo,
        mirrors: &Option<Result<Mirrors, String>>,
    ) {
        let p = theme::palette(ui.ctx());
        let s = &repo.settings;
        let stored = match mirrors {
            Some(Ok(m)) => m.rows.iter().find(|r| r.repo == repo.full_name),
            _ => None,
        };
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 5.0;
            fact_text(ui, "Autonomy", autonomy_word(&s.autonomy));
            fact_text(ui, "Board", word_of(&BOARD_MODES, &s.kanban_mode));
            fact_text(ui, "Merge method", word_of(&MERGE_METHODS, &s.merge_method));
            let off = s.defaults_off.len();
            if off > 0 {
                fact_text(ui, "Default workflows", &format!("{off} off"));
            }
            match mirrors {
                None => fact(ui, "Issue mirror", |ui| {
                    ui.spinner();
                }),
                Some(Err(e)) => {
                    ui.colored_label(p.red, e);
                }
                Some(Ok(_)) => fact_text(
                    ui,
                    "Issue mirror",
                    stored.map_or("Off", |r| r.project.as_str()),
                ),
            }
        });
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            if kit::ghost_button(ui, &icons::label(icons::SLIDERS, "Settings")).clicked() {
                self.draft = Some(Draft::of(repo));
            }
            ui.add_enabled_ui(matches!(mirrors, Some(Ok(_))), |ui| {
                if kit::ghost_button(ui, &icons::label(icons::ARROWS_CLOCKWISE, "Issue mirror"))
                    .clicked()
                {
                    self.mirror_draft = Some(MirrorDraft::of(&repo.full_name, stored));
                }
            });
        });
    }

    fn settings_dialog(
        &mut self,
        ctx: &egui::Context,
        model: &Model,
        repo: &GhRepo,
        detail: &Detail,
    ) {
        let Some(d) = self.draft.as_mut() else { return };
        if d.saving.take_done() {
            self.draft = None;
            return;
        }
        let busy = d.saving.busy();
        if !busy && !d.dirty() && (d.revision != repo.revision || d.base != repo.settings) {
            *d = Draft::of(repo);
        }
        let act = Dialog::new("repo_settings", icons::GIT_BRANCH, "Repository settings")
            .width(640.0)
            .locked(busy)
            .show(ctx, |parts| {
                parts.body(|ui| settings_form(ui, d, repo, detail));
                let foot = Foot::new("Save")
                    .icon(icons::FLOPPY_DISK)
                    .say(d.say())
                    .error(d.saving.error())
                    .ready(d.dirty() && d.cap().is_ok())
                    .busy(busy);
                parts.foot(if d.dirty() {
                    foot.also("Discard")
                } else {
                    foot
                })
            });
        match act {
            Act::Go => {
                if let Ok(s) = d.request() {
                    let (r, rev) = (repo.full_name.clone(), d.revision);
                    d.saving.run(model, move |m| async move {
                        kls_forge::service(m.core())
                            .save_repo_settings(&r, &s, rev)
                            .await?;
                        Ok(Some(Notice::Info(format!("Saved {r}"))))
                    });
                }
            }
            Act::Also => *d = Draft::of(repo),
            Act::Close => self.draft = None,
            Act::None => {}
        }
    }

    /// The board project <-> repository mirror row: project, inbound list,
    /// outbound, merge rules, escalation and what happens to the cards
    /// already on the board. Saved as one audited write.
    fn mirror_dialog(&mut self, ctx: &egui::Context, model: &Model, m: &Mirrors, forge: &str) {
        let Some(d) = self.mirror_draft.as_mut() else {
            return;
        };
        if d.saving.take_done() {
            self.mirror_draft = None;
            return;
        }
        let repo = d.repo.clone();
        let stored = m.rows.iter().find(|r| r.repo == repo);
        let busy = d.saving.busy();
        if !busy
            && ((!d.dirty() && d.base.as_ref() != stored) || (d.base.is_none() && stored.is_some()))
        {
            *d = MirrorDraft::of(&repo, stored);
        }
        let request = d.request(&m.rows);
        let act = Dialog::new("repo_mirror", icons::ARROWS_CLOCKWISE, "Issue mirror")
            .width(640.0)
            .locked(busy)
            .show(ctx, |parts| {
                parts.body(|ui| mirror_form(ui, d, m, stored, forge));
                let foot = Foot::new("Save mirror")
                    .icon(icons::FLOPPY_DISK)
                    .say(d.say())
                    .error(d.saving.error())
                    .ready(d.dirty() && request.is_ok())
                    .busy(busy);
                parts.foot(if d.dirty() && stored.is_some() {
                    foot.also("Discard")
                } else {
                    foot
                })
            });
        match act {
            Act::Go => {
                if let Ok(rows) = request {
                    d.saving.run(model, move |mm| async move {
                        mm.core()
                            .save_issue_mirrors(&rows, kls_core::board::OWNER)
                            .await?;
                        Ok(Some(Notice::Info(format!("Mirror saved for {repo}"))))
                    });
                }
                return;
            }
            Act::Also => {
                *d = MirrorDraft::of(&repo, stored);
                return;
            }
            Act::Close => {
                self.mirror_draft = None;
                return;
            }
            Act::None => {}
        }
        if !d.stopping {
            return;
        }
        let title = "Stop mirroring?";
        match dialog::confirm(
            ctx,
            "repo_mirror_stop",
            icons::STOP,
            title,
            "Stop mirroring",
            |ui| {
                let p = theme::palette(ui.ctx());
                ui.label(kit::mono(&repo, 13.0, p.text));
                ui.label(
                    "The mirror's settings are removed. Cards and issues stay where they are.",
                );
            },
        ) {
            Act::Go => {
                let rows = rows_with(&m.rows, &repo, None);
                model.act(move |mm| async move {
                    mm.core()
                        .save_issue_mirrors(&rows, kls_core::board::OWNER)
                        .await?;
                    Ok(Some(Notice::Info(format!("Stopped mirroring {repo}"))))
                });
                self.mirror_draft = None;
            }
            Act::Close => d.stopping = false,
            _ => {}
        }
    }
}

/// A name on the left and its value on the right, over a line. `value` adds
/// from right to left.
pub(super) fn fact(ui: &mut egui::Ui, name: &str, value: impl FnOnce(&mut egui::Ui)) {
    let p = theme::palette(ui.ctx());
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 5.0;
        ui.horizontal(|ui| {
            ui.set_min_height(26.0);
            ui.label(egui::RichText::new(name).size(13.5).color(p.muted));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), value);
        });
        kit::hline_full(ui, p.line);
    });
}

fn fact_text(ui: &mut egui::Ui, name: &str, value: &str) {
    fact(ui, name, |ui| {
        ui.add(egui::Label::new(egui::RichText::new(value).size(13.5)).truncate());
    });
}

const BOARD_MODES: [(&str, &str); 3] = [("off", "Off"), ("mirror", "Mirror"), ("all", "All")];
const MERGE_METHODS: [(&str, &str); 3] = [
    ("squash", "Squash"),
    ("merge", "Merge"),
    ("rebase", "Rebase"),
];

/// The label of a stored value, or the value itself when it is not known.
fn word_of<'a>(options: &[(&str, &'a str)], v: &'a str) -> &'a str {
    options.iter().find(|(k, _)| *k == v).map_or(v, |(_, w)| *w)
}

/// The settings dialog's fields.
fn settings_form(ui: &mut egui::Ui, d: &mut Draft, repo: &GhRepo, detail: &Detail) {
    let p = theme::palette(ui.ctx());
    let s = &mut d.settings;
    ui.horizontal_wrapped(|ui| {
        ui.label(kit::mono(&repo.full_name, 13.0, p.text));
        ui.label(
            egui::RichText::new(format!("Revision {}", d.revision))
                .size(12.5)
                .color(p.muted),
        );
    });
    Field::new("Autonomy")
        .fallback(s.autonomy.clone())
        .help("The factory maximum in Settings still applies. A repository can lower it, never raise it.")
        .segments(
            ui,
            &mut s.autonomy,
            &AUTONOMY_LEVELS.map(|a| (a, autonomy_word(a))),
        );
    field::row(ui, 240.0, 2, |ui, i| {
        if i == 0 {
            Field::new("Board")
                .fallback(s.kanban_mode.clone())
                .segments(ui, &mut s.kanban_mode, &BOARD_MODES);
        } else {
            Field::new("Merge method")
                .fallback(s.merge_method.clone())
                .segments(ui, &mut s.merge_method, &MERGE_METHODS);
        }
    });
    let bad = d.cap().err().unwrap_or_default();
    // A stored cap below 0 is kept, so it is not marked as wrong either.
    let low = d.base.monthly_token_cap.unwrap_or(0).min(0);
    Field::new("Monthly token cap")
        .width(320.0)
        .hint("No cap")
        .help("Kept as a note. Nothing stops when it is reached.")
        .error(bad)
        .number(
            ui,
            &mut d.cap,
            Num::whole(low, i64::MAX)
                .step(1_000_000.0)
                .unit("tokens")
                .blank(),
        );
    let s = &mut d.settings;
    Field::new("Protect branches")
        .help(format!(
            "Never pushed: the default branch, and any branch {} marks as protected.",
            detail.forge
        ))
        .switch(ui, &mut s.protected_branches);
    if s.protected_branches {
        ui.horizontal_wrapped(|ui| {
            for b in protected_list(repo, &detail.pulls) {
                let text = if b == repo.default_branch {
                    b
                } else {
                    format!("{b}, if {} protects it", detail.forge)
                };
                kit::chip(ui, &icons::label(icons::LOCK_SIMPLE, &text), p.muted);
            }
        });
    }
    Field::new("Watched").switch(ui, &mut s.watched);
    Field::new("TEA releases")
        .help("Publish releases to TEA.")
        .switch(ui, &mut s.tea_publish);

    // Only opt-outs are stored (`defaults_off`), so a chosen one runs.
    let all = kls_engine::defaults::entries();
    let keys: Vec<&str> = all.iter().map(|e| e.key).collect();
    let names: Vec<(&str, &str)> = all
        .iter()
        .map(|e| (e.key, e.name.strip_prefix("Default: ").unwrap_or(e.name)))
        .collect();
    let mut runs: Vec<String> = keys
        .iter()
        .filter(|k| !s.defaults_off.iter().any(|o| o == *k))
        .map(|k| k.to_string())
        .collect();
    let help = format!(
        "{} of {} default workflows may run here. Each still needs its own switch and enough autonomy.",
        runs.len(),
        keys.len()
    );
    if Field::new("Run here")
        .help(help)
        .choices(ui, &mut runs, &names)
        .changed()
    {
        set_runs(&mut s.defaults_off, &keys, &runs);
    }
    egui::CollapsingHeader::new("What each one does")
        .id_salt("repo_defaults")
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for (e, (_, name)) in all.iter().zip(&names) {
                ui.label(weight(*name, 500.0).size(13.0));
                field::help_line(ui, e.description, p.muted);
                ui.add_space(6.0);
            }
        });
}

/// The issue mirror dialog's fields.
fn mirror_form(
    ui: &mut egui::Ui,
    d: &mut MirrorDraft,
    m: &Mirrors,
    stored: Option<&MirrorRow>,
    forge: &str,
) {
    let p = theme::palette(ui.ctx());
    ui.horizontal(|ui| {
        ui.label(kit::mono(&d.repo, 13.0, p.text));
        if stored.is_some() {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if kit::danger_button(ui, &icons::label(icons::STOP, "Stop mirroring")).clicked() {
                    d.stopping = true;
                }
            });
        }
    });
    field::row(ui, 240.0, 2, |ui, i| {
        if i == 0 {
            Field::new("Board project")
                .mono()
                .suggest(ui, &mut d.row.project, &m.projects);
        } else {
            Field::new("New issues land in")
                .fallback(d.row.inbound.clone())
                .segments(ui, &mut d.row.inbound, &INBOUND);
        }
    });
    Field::new(&format!("Push card edits to {forge}")).switch(ui, &mut d.row.outbound);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        ui.label(weight("When both sides changed", 600.0).size(14.0));
        let theirs = format!("{forge} wins");
        let options = [
            ("ask", "Ask"),
            ("board", "Board wins"),
            ("github", theirs.as_str()),
        ];
        for f in FIELDS {
            let mut v = d.row.rules.get(f).cloned().unwrap_or_else(|| "ask".into());
            let mut name = f.to_string();
            name[..1].make_ascii_uppercase();
            let mut changed = false;
            let size = egui::vec2(ui.available_width(), field::HEIGHT);
            let row = egui::Layout::left_to_right(egui::Align::Center);
            ui.allocate_ui_with_layout(size, row, |ui| {
                // A longer forge name needs a wider last segment.
                let w = 260.0 + 10.0 * forge.len().saturating_sub(6) as f32;
                let w = w.min(ui.available_width() - 70.0);
                let label = ui.label(weight(&name, 500.0).size(13.0));
                ui.add_space((ui.available_width() - w).max(0.0));
                let cell = egui::Layout::top_down(egui::Align::Min);
                ui.allocate_ui_with_layout(egui::vec2(w, field::HEIGHT), cell, |ui| {
                    changed = Field::bare(&name)
                        .fallback(v.clone())
                        .width(w)
                        .segments(ui, &mut v, &options)
                        .response
                        .clone()
                        .labelled_by(label.id)
                        .changed();
                });
            });
            if changed {
                d.set_rule(f, v);
            }
            kit::hline_full(ui, p.line);
        }
    });
    Field::new("Escalate an open conflict after")
        .width(320.0)
        .help("0 never escalates.")
        .number(ui, &mut d.hours, Num::whole(0, i64::MAX).unit("hours"));
    let counts = m.counts.get(&d.repo).copied();
    let cards: Vec<(&str, String)> = BACKFILL
        .iter()
        .map(|b| (*b, backfill_word(b, counts)))
        .collect();
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        Field::new("Existing cards")
            .fallback(d.row.backfill.clone())
            .help("Cards that get an issue when the mirror starts.")
            .segments(ui, &mut d.row.backfill, &cards);
        match stored {
            Some(s) if s.backfilled_at > 0 && s.backfill == d.row.backfill => {
                kit::chip(
                    ui,
                    &icons::label(
                        icons::CHECK,
                        &format!("Opened {}", fmt::when(s.backfilled_at)),
                    ),
                    p.green,
                );
            }
            Some(s) if s.backfill_due() && s.backfill == d.row.backfill => {
                kit::chip(
                    ui,
                    &icons::label(icons::HOURGLASS, "Issues open on the next poll"),
                    p.amber,
                );
            }
            _ => {}
        }
    });
}

/// `rows` with `repo`'s row replaced by `row` (or dropped for `None`).
fn rows_with(rows: &[MirrorRow], repo: &str, row: Option<MirrorRow>) -> Vec<MirrorRow> {
    let mut out: Vec<MirrorRow> = rows.iter().filter(|r| r.repo != repo).cloned().collect();
    out.extend(row);
    out
}

const INBOUND: [(&str, &str); 3] = [("triage", "Triage"), ("review", "Review"), ("off", "Off")];

fn filters_on(n: usize) -> String {
    match n {
        0 => "No filters on".into(),
        1 => "1 filter on".into(),
        n => format!("{n} filters on"),
    }
}

/// The existing-cards choice with its count (web `backfillTitles`).
fn backfill_word(b: &str, counts: Option<BackfillCounts>) -> String {
    match (b, counts) {
        ("recent", Some(c)) => format!("Recent 30 days ({})", c.recent),
        ("recent", None) => "Recent 30 days".into(),
        ("all", Some(c)) => format!("All ({})", c.all),
        ("all", None) => "All".into(),
        _ => "None".into(),
    }
}

/// Live (published or draft) workflows with their scope.
async fn attached_workflows(core: &kls_core::Core) -> anyhow::Result<Vec<Attached>> {
    let s = core.store();
    let mut out = Vec::new();
    for w in s.workflows(false).await? {
        let Some(v) = kls_engine::ops::live_version(&w) else {
            continue;
        };
        let Some(ver) = s.workflow_version(&w.id, v).await? else {
            continue;
        };
        let g = kls_engine::graph::Graph::parse(&ver.graph_json).unwrap_or_default();
        out.push(Attached {
            id: w.id,
            name: w.name,
            enabled: w.enabled,
            system: w.origin == "system",
            scope: g.scope.repos,
        });
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    Ok(out)
}

/// Security alerts and risk signals per repository (lower case), last 90 days.
async fn findings_by_repo(core: &kls_core::Core) -> anyhow::Result<BTreeMap<String, i64>> {
    use kls_core::github::kinds;
    let evs = core
        .store()
        .events_query(&kls_store::audit::EventQuery {
            prefixes: vec![kinds::ALERT.into(), kinds::RISK.into()],
            from_at: Some(kls_store::now_ms() - 90 * 86_400_000),
            limit: 5000,
            ..Default::default()
        })
        .await?;
    let mut out = BTreeMap::new();
    for e in evs {
        let d: serde_json::Value = serde_json::from_str(&e.data_json).unwrap_or_default();
        if let Some(r) = d.get("repo").and_then(|v| v.as_str())
            && !r.is_empty()
        {
            *out.entry(r.to_lowercase()).or_insert(0) += 1;
        }
    }
    Ok(out)
}

fn sort_rows(rows: &mut [&GhRepo], by: SortBy, desc: bool, data: &Data) {
    let findings = |r: &GhRepo| {
        data.findings
            .get(&r.full_name.to_lowercase())
            .copied()
            .unwrap_or(-1)
    };
    rows.sort_by(|a, b| {
        let o = match by {
            SortBy::Name => a.full_name.to_lowercase().cmp(&b.full_name.to_lowercase()),
            SortBy::Prs => data
                .open
                .get(&a.full_name)
                .unwrap_or(&0)
                .cmp(data.open.get(&b.full_name).unwrap_or(&0)),
            SortBy::Findings => findings(a).cmp(&findings(b)),
            SortBy::Synced => a.synced_at.cmp(&b.synced_at),
        };
        let o = if desc { o.reverse() } else { o };
        o.then(a.full_name.cmp(&b.full_name))
    });
}

/// Opt-in signals: watched, board bound, TEA, profile signals.
fn signal_chips(ui: &mut egui::Ui, r: &GhRepo, data: &Data, p: &theme::Palette) {
    let s = &r.settings;
    let mut any = false;
    if s.watched {
        ui.label(egui::RichText::new(icons::EYE).color(p.cyan))
            .on_hover_text("Watched");
        any = true;
    }
    if s.kanban_mode != "off" {
        ui.label(egui::RichText::new(icons::KANBAN).color(p.cyan))
            .on_hover_text(format!("Board: {}", s.kanban_mode));
        any = true;
    }
    if s.tea_publish {
        ui.label(egui::RichText::new(icons::UPLOAD_SIMPLE).color(p.cyan))
            .on_hover_text("TEA releases");
        any = true;
    }
    if let Some(prof) = data.profiles.get(&r.full_name.to_lowercase())
        && !prof.signals.is_empty()
    {
        ui.label(
            egui::RichText::new(icons::label(
                icons::SPARKLE,
                &prof.signals.len().to_string(),
            ))
            .color(p.muted),
        )
        .on_hover_text(prof.signals.join(", "));
        any = true;
    }
    if !any {
        ui.label(egui::RichText::new("-").color(p.muted));
    }
}

/// The SLSA column from the scout's profile: signed releases (sigstore) or
/// release artifacts without signing; "-" when the repo was never scouted.
fn slsa_word(p: Option<&RepoProfile>) -> (&'static str, &'static str) {
    match p {
        None => ("-", "Not scouted"),
        Some(p) if p.signals.iter().any(|s| s == "sigstore") => ("signed", "Sigstore provenance"),
        Some(p) if p.signals.iter().any(|s| s == "release-artifacts") => {
            ("unsigned", "Release artifacts, no provenance")
        }
        Some(_) => ("none", "No release provenance"),
    }
}

/// Branches the factory never pushes to: the default branch and every open
/// pull request's base.
fn protected_list(repo: &GhRepo, pulls: &[GhPull]) -> Vec<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    if !repo.default_branch.is_empty() {
        out.insert(repo.default_branch.clone());
    }
    for p in pulls {
        if !p.base_ref.is_empty() {
            out.insert(p.base_ref.clone());
        }
    }
    out.into_iter().collect()
}

/// Adds `repos` to a workflow's scope: saves the draft, and publishes it when
/// the workflow was live with no draft of its own. Audited with the owner as
/// the actor. Returns how many were added (a workflow with no scope already
/// runs on every repository).
async fn attach_repos(core: &kls_core::Core, id: &str, repos: &[String]) -> anyhow::Result<usize> {
    use anyhow::Context;
    let s = core.store();
    let w = s.workflow(id).await?.context("no such workflow")?;
    let had_draft = w.draft_version > 0;
    let v = if had_draft {
        w.draft_version
    } else {
        w.published_version
    };
    let ver = s
        .workflow_version(&w.id, v)
        .await?
        .context("the workflow has no version")?;
    let mut g = kls_engine::graph::Graph::parse(&ver.graph_json)?;
    if g.scope.repos.is_empty() {
        return Ok(0);
    }
    let mut added = Vec::new();
    for r in repos {
        if !kls_engine::ops::repo_in_scope(&g.scope.repos, r) {
            g.scope.repos.push(r.clone());
            added.push(r.clone());
        }
    }
    if added.is_empty() {
        return Ok(0);
    }
    let saved =
        kls_engine::ops::save_draft(core, &w.id, if had_draft { ver.revision } else { 0 }, &g)
            .await?;
    let published = !had_draft && w.published_version > 0;
    if published {
        kls_engine::ops::publish(core, &w.id, saved.version, "attached repositories").await?;
    }
    core.audit_record(kls_store::audit::LedgerDraft {
        kind: "workflow".into(),
        actor: "owner".into(),
        actor_kind: "user".into(),
        msg: format!("workflow attach {} {}", w.name, added.join(", ")),
        subject: serde_json::json!({ "action": "workflow.attach", "workflowId": w.id }),
        payload: serde_json::json!({ "repos": added, "version": saved.version,
                                     "published": published, "origin": "repos screen" }),
        origin: "factory".into(),
        ..Default::default()
    })
    .await?;
    Ok(added.len())
}

fn refresh_orgs(model: &Model) {
    model.act(|m| async move {
        let r = kls_forge::service(m.core()).refresh_orgs().await?;
        Ok(Some(Notice::Info(format!(
            "{} orgs, {} repositories of managed orgs ({} new)",
            r.orgs,
            r.repos,
            r.added.len()
        ))))
    });
}

/// The connection's word for a pull request (before the detail loads: "pull request").
fn noun_or_default(noun: &'static str) -> &'static str {
    if noun.is_empty() {
        "pull request"
    } else {
        noun
    }
}

/// "Pull requests" / "Merge requests".
fn plural_title(noun: &'static str) -> String {
    let n = noun_or_default(noun);
    let mut c = n.chars();
    match c.next() {
        Some(f) => format!("{}{}s", f.to_uppercase(), c.as_str()),
        None => String::new(),
    }
}

/// One open pull request in the detail panel: state chips and actions.
fn pull_card(
    ui: &mut egui::Ui,
    model: &Model,
    pr: &GhPull,
    repo: &GhRepo,
    reviewers: &[String],
    noun: &str,
) {
    let p = theme::palette(ui.ctx());
    ui.horizontal_wrapped(|ui| {
        ui.label(
            egui::RichText::new(format!("#{}", pr.number))
                .monospace()
                .color(p.muted),
        );
        ui.label(egui::RichText::new(&pr.title).strong());
    });
    ui.horizontal_wrapped(|ui| {
        if pr.draft {
            kit::chip(ui, &icons::label(icons::PENCIL_SIMPLE, "draft"), p.muted);
        }
        let (c, g, t) = match pr.mergeable.as_str() {
            "clean" => (p.green, icons::CHECK, "mergeable"),
            "conflict" => (p.red, icons::X, "conflicts"),
            _ => (p.muted, icons::QUESTION, "unknown"),
        };
        kit::chip(ui, &icons::label(g, t), c).on_hover_text("Mergeability");
        let (c, g, t) = match pr.checks_state.as_str() {
            "success" => (
                p.green,
                icons::CHECK,
                format!("{}/{}", pr.checks.success, pr.checks.total),
            ),
            "failure" => (p.red, icons::X, pr.checks.failing.join(", ")),
            "pending" => (
                p.amber,
                icons::CLOCK,
                format!("{} pending", pr.checks.pending),
            ),
            _ => (p.muted, icons::MINUS, "none".into()),
        };
        kit::chip(ui, &format!("{g} {} {t}", icons::LIST_CHECKS), c).on_hover_text("Checks");
        let (c, g, t) = match pr.review_decision.as_str() {
            "APPROVED" => (p.green, icons::CHECK, "approved"),
            "CHANGES_REQUESTED" => (p.red, icons::WARNING, "changes"),
            _ => (p.muted, icons::CLOCK, "review"),
        };
        kit::chip(ui, &icons::label(g, t), c).on_hover_text("Review");
    });
    ui.label(
        egui::RichText::new(format!(
            "{} → {} · @{}",
            pr.head_ref, pr.base_ref, pr.author
        ))
        .monospace()
        .size(12.0)
        .color(p.muted),
    );
    ui.horizontal_wrapped(|ui| {
        let act = |a: PullAction| {
            let r = pr.repo.clone();
            let n = pr.number;
            let name = a.name();
            model.act(move |m| async move {
                kls_forge::service(m.core()).pull_action(&r, n, a).await?;
                Ok(Some(Notice::Info(format!("{r}#{n}: {name} done"))))
            });
        };
        if pr.draft {
            if kit::ghost_button(ui, &icons::label(icons::CHECK, "Ready"))
                .on_hover_text("Ready for review")
                .clicked()
            {
                act(PullAction::Ready);
            }
        } else if kit::ghost_button(ui, &icons::label(icons::PENCIL_SIMPLE, "Draft"))
            .on_hover_text("Convert to draft")
            .clicked()
        {
            act(PullAction::Draft);
        }
        if kit::ghost_button(ui, &icons::label(icons::ARROWS_CLOCKWISE, "Update"))
            .on_hover_text("Update branch; GitHub makes and signs the merge")
            .clicked()
        {
            act(PullAction::UpdateBranch);
        }
        if ui
            .add_enabled_ui(!reviewers.is_empty(), |ui| {
                kit::ghost_button(ui, &icons::label(icons::USER_PLUS, "Request"))
            })
            .inner
            .on_hover_text("Request reviewers")
            .clicked()
        {
            act(PullAction::RequestReviewers(reviewers.to_vec()));
        }
        if ui
            .add_enabled_ui(pr.mergeable != "conflict" && !pr.draft, |ui| {
                kit::ghost_button(ui, &icons::label(icons::GIT_MERGE, "Merge"))
            })
            .inner
            .on_hover_text(format!("Merge ({})", repo.settings.merge_method))
            .clicked()
        {
            act(PullAction::Merge(repo.settings.merge_method.clone()));
        }
        if pr.mergeable == "conflict"
            && kit::ghost_button(ui, &icons::label(icons::GIT_MERGE, "Resolve")).clicked()
        {
            model.go(
                crate::Screen::Conflicts,
                Some(format!("{}#{}", pr.repo, pr.number)),
            );
        }
        if kit::ghost_button(ui, icons::ARROWS_CLOCKWISE)
            .on_hover_text(format!("Refresh {noun}"))
            .clicked()
        {
            let r = pr.repo.clone();
            let n = pr.number;
            model.act(move |m| async move {
                kls_forge::service(m.core()).refresh_pull(&r, n).await?;
                Ok(None)
            });
        }
        if !pr.html_url.is_empty() {
            ui.hyperlink_to(icons::ARROW_SQUARE_OUT, &pr.html_url)
                .on_hover_text("Open on GitHub");
        }
    });
}

/// The three status tiles: route to GitHub, rate budget, polling.
/// `Some(refresh)` when "Sign in" (false) or "Grant scopes" (true) was clicked.
fn status_tiles(ui: &mut egui::Ui, data: &Data) -> Option<bool> {
    let p = theme::palette(ui.ctx());
    let now = kls_store::now_ms();
    let sign_in = std::cell::Cell::new(None);
    kit::Grid::new(260.0).tall().show(ui, 3, |ui, i, _| match i {
        0 => {
            let ok = data.route.route.available();
            let edge = if ok { p.gold_edge } else { p.red };
            kit::status_tile(ui, edge, |ui| {
                ui.label(kit::caps(
                    &icons::label(icons::GITHUB_LOGO, "GitHub route"),
                    p.muted,
                ));
                ui.horizontal(|ui| {
                    kit::dot(ui, if ok { p.green } else { p.red });
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(data.route.label()).size(18.0).strong(),
                        )
                        .truncate(),
                    )
                    .on_hover_text(data.route.label());
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "checked {}",
                            fmt::ago(now, data.route.checked_at)
                        ))
                        .size(12.0)
                        .color(p.muted),
                    );
                    match &data.local {
                        kls_forge::LocalAuth::SignedIn { login, missing } => {
                            if !login.is_empty() {
                                kit::chip(ui, &icons::label(icons::USER, login), p.muted);
                            }
                            if !missing.is_empty()
                                && kit::ghost_button(
                                    ui,
                                    &icons::label(
                                        icons::KEY,
                                        &format!("Grant scopes · {}", missing.len()),
                                    ),
                                )
                                .on_hover_text(missing.join("\n"))
                                .clicked()
                            {
                                sign_in.set(Some(true));
                            }
                        }
                        kls_forge::LocalAuth::SignedOut(why) => {
                            if kit::ghost_button(
                                ui,
                                &icons::label(icons::KEY, "Sign in"),
                            )
                            .on_hover_text(why)
                            .clicked()
                            {
                                sign_in.set(Some(false));
                            }
                        }
                        kls_forge::LocalAuth::Missing(why) => {
                            ui.hyperlink_to(
                                icons::label(icons::DOWNLOAD_SIMPLE, "Install gh"),
                                "https://cli.github.com",
                            )
                            .on_hover_text(why);
                        }
                    }
                });
            });
        }
        1 => kit::status_tile(ui, p.line, |ui| {
            ui.label(kit::caps(
                &icons::label(icons::GAUGE, "Rate budget"),
                p.muted,
            ));
            match &data.quota.core {
                Some(q) => {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            egui::RichText::new(q.remaining.to_string())
                                .size(18.0)
                                .strong(),
                        );
                        ui.label(
                            egui::RichText::new(format!(
                                "of {} left · resets {}",
                                q.limit,
                                clock(q.reset_at)
                            ))
                            .size(13.0)
                            .color(p.muted),
                        );
                    })
                    .response
                    .on_hover_text(format!("Resets {}", fmt::when(q.reset_at)));
                    let frac = if q.limit > 0 {
                        q.remaining as f32 / q.limit as f32
                    } else {
                        0.0
                    };
                    kit::meter(ui, frac, p.cyan);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            egui::RichText::new(icons::label(
                                icons::ROBOT,
                                &format!(
                                    "{}/{} /h",
                                    data.quota.factory_used, data.quota.factory_limit
                                ),
                            ))
                            .size(12.0)
                            .color(p.muted),
                        )
                        .on_hover_text(format!(
                            "Poller calls this hour. Factory share {}%, reserve {}% ({} calls kept for people). 304 answers are free.",
                            data.quota.budget.map(|b| b.0).unwrap_or(0),
                            data.quota.budget.map(|b| b.1).unwrap_or(0),
                            data.quota.reserve
                        ));
                        if q.secondary_until > now {
                            ui.label(
                                egui::RichText::new(icons::label(
                                    icons::PAUSE,
                                    &format!("Backoff until {}", clock(q.secondary_until)),
                                ))
                                .size(12.0)
                                .color(p.amber),
                            );
                        }
                    });
                }
                None => {
                    ui.label(egui::RichText::new("Not read yet").size(18.0).strong());
                    kit::meter(ui, 0.0, p.cyan);
                }
            }
        }),
        _ => kit::status_tile(ui, p.line, |ui| {
            ui.label(kit::caps(&icons::label(icons::CLOCK, "Polling"), p.muted));
            match &data.last_poll {
                Some(r) => {
                    ui.label(egui::RichText::new(fmt::ago(now, r.at)).size(18.0).strong())
                        .on_hover_text(format!("Last poll {}", fmt::when(r.at)));
                    match &r.refused {
                        Some(why) => {
                            ui.label(
                                egui::RichText::new(icons::label(icons::WARNING, why))
                                    .size(12.0)
                                    .color(p.amber),
                            );
                        }
                        None => {
                            ui.label(
                                egui::RichText::new(format!(
                                    "{} repos · {} pulls · {} issues changed",
                                    r.repos, r.pulls_changed, r.issues_changed
                                ))
                                .size(12.0)
                                .color(p.muted),
                            );
                        }
                    }
                }
                None => {
                    ui.label(egui::RichText::new("No poll yet").size(18.0).strong());
                }
            }
            let calls: i64 = data.quota.calls.iter().map(|c| c.calls).sum();
            let not_modified: i64 = data.quota.calls.iter().map(|c| c.not_modified).sum();
            if calls > 0 {
                ui.label(
                    egui::RichText::new(format!(
                        "304 rate {:.0}%",
                        not_modified as f64 * 100.0 / calls as f64
                    ))
                    .size(12.0)
                    .color(p.muted),
                )
                .on_hover_text("Answers served from the ETag cache");
            }
        }),
    });
    sign_in.get()
}

fn autonomy_word(a: &str) -> &'static str {
    match a {
        "observe" => "Observe only",
        "suggest" => "Suggest",
        "draft_pr" => "Draft PR",
        "pr" => "Pull request",
        "merge" => "Merge",
        _ => "Unknown",
    }
}

fn autonomy_color(p: &theme::Palette, a: &str) -> egui::Color32 {
    match a {
        "draft_pr" => p.cyan,
        "pr" => p.violet,
        "merge" => p.gold_text,
        _ => p.muted,
    }
}

fn mirroring_word(r: &GhRepo) -> String {
    let on: Vec<&str> = [
        (r.mirror_pulls, "pulls"),
        (r.mirror_issues, "issues"),
        (r.sync_labels, "labels"),
    ]
    .into_iter()
    .filter_map(|(on, w)| on.then_some(w))
    .collect();
    if on.is_empty() {
        "off".into()
    } else {
        on.join(" · ")
    }
}

/// "HH:MM" local time.
fn clock(ms: i64) -> String {
    match jiff::Timestamp::from_millisecond(ms) {
        Ok(ts) => ts
            .to_zoned(jiff::tz::TimeZone::system())
            .strftime("%H:%M")
            .to_string(),
        Err(_) => "?".into(),
    }
}

/// `codeberg.org/ana/app` -> (`codeberg.org`, `ana/app`); github.com keys have no host.
fn split_host(key: &str) -> (Option<&str>, &str) {
    match key.split_once('/') {
        Some((h, rest)) if h.contains('.') && rest.contains('/') => (Some(h), rest),
        _ => (None, key),
    }
}

/// The icon of a forge kind (Codeberg has its own).
pub(crate) fn kind_icon(kind: kls_forge::ForgeKind, host: &str) -> &'static str {
    use kls_forge::ForgeKind as K;
    match kind {
        K::Github => icons::GITHUB_LOGO,
        K::Ghes => icons::BUILDINGS,
        K::Gitlab => icons::GITLAB_LOGO,
        K::Gitea => icons::COFFEE,
        K::Forgejo if host == "codeberg.org" => icons::MOUNTAINS,
        K::Forgejo => icons::GIT_FORK,
    }
}

fn host_icon(conns: &[ConnView], host: &str) -> &'static str {
    conns
        .iter()
        .find(|c| c.conn.host == host)
        .map(|c| kind_icon(c.conn.kind, host))
        .unwrap_or(icons::GIT_BRANCH)
}

enum StripAction {
    SignIn(Box<Connection>, bool),
    Connect,
    Remove(Box<Connection>),
}

/// One row per connection off github.com (github.com has its route tile),
/// and the Connect button.
fn connections_strip(ui: &mut egui::Ui, model: &Model, data: &Data) -> Option<StripAction> {
    let p = theme::palette(ui.ctx());
    let mut out = None;
    kit::card(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(kit::caps(
                        &icons::label(icons::PLUGS_CONNECTED, "Forges"),
                        p.muted,
                    ));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if kit::ghost_button(ui, &icons::label(icons::PLUS, "Connect forge"))
                            .clicked()
                        {
                            out = Some(StripAction::Connect);
                        }
                    });
                });
                for v in data.conns.iter().filter(|v| !v.conn.is_github_com()) {
                    ui.add_space(4.0);
                    kit::rule(ui);
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let ok = v.route.route.available() && v.conn.enabled;
                        kit::dot(
                            ui,
                            if !v.conn.enabled {
                                p.muted
                            } else if ok {
                                p.green
                            } else {
                                p.red
                            },
                        );
                        ui.label(
                            egui::RichText::new(icons::label(
                                kind_icon(v.conn.kind, &v.conn.host),
                                v.conn.name(),
                            ))
                            .strong(),
                        )
                        .on_hover_text(format!(
                            "{} · {}",
                            v.conn.kind.label(),
                            v.conn.host
                        ));
                        match &v.auth {
                            kls_forge::forge::auth::AuthState::SignedIn {
                                login,
                                missing,
                                expires_at,
                            } => {
                                if !login.is_empty() {
                                    kit::chip(ui, &icons::label(icons::USER, login), p.muted);
                                }
                                if !missing.is_empty()
                                    && kit::ghost_button(
                                        ui,
                                        &icons::label(
                                            icons::KEY,
                                            &format!("Scopes · {}", missing.len()),
                                        ),
                                    )
                                    .on_hover_text(missing.join("\n"))
                                    .clicked()
                                {
                                    out = Some(StripAction::SignIn(Box::new(v.conn.clone()), true));
                                }
                                if let Some(exp) = expires_at {
                                    let soon = *exp - kls_store::now_ms() < 14 * 86_400_000;
                                    kit::chip(
                                        ui,
                                        &icons::label(icons::TIMER, &fmt::when(*exp)),
                                        if soon { p.amber } else { p.muted },
                                    )
                                    .on_hover_text("Token expires");
                                }
                            }
                            kls_forge::forge::auth::AuthState::Missing(why) => {
                                ui.hyperlink_to(
                                    icons::label(
                                        icons::DOWNLOAD_SIMPLE,
                                        &format!("Install {}", v.conn.cli().name()),
                                    ),
                                    v.conn.cli().docs_url(),
                                )
                                .on_hover_text(why);
                            }
                            other => {
                                ui.label(
                                    egui::RichText::new(icons::label(
                                        icons::X_CIRCLE,
                                        "Signed out",
                                    ))
                                    .color(p.red),
                                )
                                .on_hover_text(other.why());
                            }
                        }
                        ui.scope(|ui| {
                            // Room for the calls, Sign in and the menu.
                            ui.set_max_width((ui.available_width() - 230.0).max(40.0));
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(v.route.label())
                                        .size(12.0)
                                        .color(p.muted),
                                )
                                .truncate(),
                            )
                            .on_hover_text(v.route.label());
                        });
                        if let Some(q) = &v.quota.core {
                            let txt = if v.quota.budget_known {
                                format!("{}/{}", q.remaining, q.limit)
                            } else {
                                format!("{} calls/h", q.used)
                            };
                            ui.label(
                                egui::RichText::new(icons::label(icons::GAUGE, &txt))
                                    .size(12.0)
                                    .color(p.muted),
                            );
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let id = v.conn.id.clone();
                            ui.menu_button(icons::DOTS_THREE, |ui| {
                                if ui
                                    .button(icons::label(icons::PLUGS_CONNECTED, "Recheck"))
                                    .clicked()
                                {
                                    let c = v.conn.clone();
                                    model.act(move |m| async move {
                                        let s = kls_forge::service(m.core()).recheck_conn(&c).await;
                                        Ok(Some(Notice::Info(format!("{} {}", c.host, s.label()))))
                                    });
                                    ui.close();
                                }
                                if ui
                                    .button(icons::label(icons::KEY, "Sign in again"))
                                    .clicked()
                                {
                                    out =
                                        Some(StripAction::SignIn(Box::new(v.conn.clone()), false));
                                    ui.close();
                                }
                                let toggle = if v.conn.enabled { "Disable" } else { "Enable" };
                                if ui.button(icons::label(icons::POWER, toggle)).clicked() {
                                    let on = !v.conn.enabled;
                                    let id = id.clone();
                                    model.act(move |m| async move {
                                        kls_forge::service(m.core())
                                            .set_connection_enabled(&id, on, "user")
                                            .await?;
                                        Ok(None)
                                    });
                                    ui.close();
                                }
                                if ui.button(icons::label(icons::TRASH, "Remove")).clicked() {
                                    out = Some(StripAction::Remove(Box::new(v.conn.clone())));
                                    ui.close();
                                }
                            })
                            .response
                            .on_hover_text("Options");
                            if !v.auth.signed_in()
                                && !matches!(v.auth, kls_forge::forge::auth::AuthState::Missing(_))
                                && kit::ghost_button(ui, &icons::label(icons::KEY, "Sign in"))
                                    .clicked()
                            {
                                out = Some(StripAction::SignIn(Box::new(v.conn.clone()), false));
                            }
                        });
                    });
                }
            });
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_rows_replace_one_repository() {
        let row = |p: &str, r: &str| MirrorRow {
            project: p.into(),
            repo: r.into(),
            ..Default::default()
        };
        let rows = vec![row("web", "acme/api"), row("ops", "acme/infra")];
        let out = rows_with(&rows, "acme/api", Some(row("app", "acme/api")));
        assert_eq!(out, vec![row("ops", "acme/infra"), row("app", "acme/api")]);
        assert_eq!(
            rows_with(&rows, "acme/api", None),
            vec![row("ops", "acme/infra")]
        );
        let c = BackfillCounts { recent: 2, all: 7 };
        assert_eq!(backfill_word("recent", Some(c)), "Recent 30 days (2)");
        assert_eq!(backfill_word("all", Some(c)), "All (7)");
        assert_eq!(backfill_word("none", Some(c)), "None");
        // A new draft is dirty (nothing stored); a stored one is not until edited.
        let mut d = MirrorDraft::of("acme/api", None);
        assert!(d.dirty() && d.row.repo == "acme/api" && d.row.backfill == "none");
        let stored = row("web", "acme/api");
        d = MirrorDraft::of("acme/api", Some(&stored));
        assert!(!d.dirty());
        d.hours = "4".into();
        assert!(d.dirty());
    }

    /// Shows a form for a few frames with no input.
    fn show(mut add: impl FnMut(&mut egui::Ui)) {
        let ctx = egui::Context::default();
        for _ in 0..3 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| add(ui));
            out.textures_delta.clear();
        }
    }

    #[test]
    fn opening_and_saving_repository_settings_changes_nothing() {
        for settings in [
            RepoSettings::default(),
            RepoSettings {
                autonomy: "from-a-newer-version".into(),
                kanban_mode: "some".into(),
                merge_method: "ff".into(),
                monthly_token_cap: Some(-5),
                protected_branches: false,
                tea_publish: true,
                watched: true,
                defaults_off: vec!["gone".into(), "conflict-fix".into()],
            },
        ] {
            let repo = GhRepo {
                full_name: "acme/api".into(),
                settings: settings.clone(),
                revision: 7,
                ..Default::default()
            };
            let mut d = Draft::of(&repo);
            show(|ui| settings_form(ui, &mut d, &repo, &Detail::default()));
            assert!(!d.dirty());
            assert_eq!(d.request().unwrap(), settings);
            assert_eq!(d.revision, 7);
        }
    }

    #[test]
    fn the_token_cap_is_blank_or_a_whole_number() {
        let mut d = Draft::of(&GhRepo::default());
        assert_eq!((d.cap(), d.say().as_str()), (Ok(None), "Nothing changed"));
        d.cap = " 2000000 ".into();
        assert_eq!(d.request().unwrap().monthly_token_cap, Some(2_000_000));
        assert!(d.dirty());
        for bad in ["1.5", "1e6", "-1", "x"] {
            d.cap = bad.into();
            assert!(d.request().is_err(), "{bad}");
        }
    }

    #[test]
    fn the_filter_count_reads_as_a_sentence() {
        assert_eq!(
            [0, 1, 3].map(filters_on),
            ["No filters on", "1 filter on", "3 filters on"]
        );
    }

    #[test]
    fn run_here_is_the_inverse_of_the_opt_outs() {
        let mut off = vec!["newer".to_string(), "b".to_string()];
        set_runs(&mut off, &["a", "b", "c"], &["b".into(), "c".into()]);
        assert_eq!(off, ["newer", "a"]);
        set_runs(
            &mut off,
            &["a", "b", "c"],
            &["a".into(), "b".into(), "c".into()],
        );
        assert_eq!(off, ["newer"]);
    }

    #[test]
    fn opening_and_saving_a_mirror_changes_nothing() {
        let stored = MirrorRow {
            project: "web".into(),
            repo: "acme/api".into(),
            inbound: "review".into(),
            outbound: false,
            rules: [("title", "ask"), ("body", "newest"), ("state", "board")]
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .into(),
            // More than a month is fine: core sets no maximum.
            escalate_hours: 9000,
            backfill: "recent".into(),
            backfilled_at: 5,
        };
        let m = Mirrors {
            rows: vec![stored.clone()],
            counts: BTreeMap::new(),
            projects: vec!["ops".into()],
        };
        let mut d = MirrorDraft::of("acme/api", Some(&stored));
        show(|ui| mirror_form(ui, &mut d, &m, Some(&stored), "GitHub"));
        assert!(!d.dirty());
        assert_eq!(d.request(&m.rows).unwrap(), m.rows);
    }

    #[test]
    fn a_mirror_needs_a_project_and_ask_is_no_rule() {
        let mut d = MirrorDraft::of("acme/api", None);
        assert_eq!(d.say(), "Name a board project");
        d.row.project = " web ".into();
        assert_eq!(
            d.say(),
            "You decide conflicts in title, state, body, labels"
        );
        for f in FIELDS {
            d.set_rule(f, "github".into());
        }
        assert_eq!(d.say(), "Conflicts settle without you");
        d.set_rule("title", "ask".into());
        assert!(!d.row.rules.contains_key("title"));
        let saved = d.request(&[]).unwrap();
        assert_eq!((saved[0].project.as_str(), saved.len()), ("web", 1));
        d.hours = "-1".into();
        assert!(d.request(&[]).is_err());
    }

    #[tokio::test]
    async fn a_failed_action_says_why_and_can_run_again() {
        let dir = tempfile::tempdir().unwrap();
        let core = kls_core::Core::open(dir.path(), None).await.unwrap();
        let hub = kls_node::hub(core).await.unwrap();
        let model = Model::new(
            hub,
            tokio::runtime::Handle::current(),
            egui::Context::default(),
        );
        let t = Task::default();
        let settle = async || {
            while t.busy() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        t.run(&model, |_| async { anyhow::bail!("not a host") });
        settle().await;
        assert_eq!(t.error(), "not a host");
        assert!(!t.take_done());
        t.run(&model, |_| async { Ok(None) });
        settle().await;
        assert!(t.error().is_empty() && t.take_done() && !t.take_done());
    }

    #[test]
    fn slsa_and_protected_branches() {
        assert_eq!(slsa_word(None).0, "-");
        let p = RepoProfile {
            signals: vec!["sigstore".into()],
            ..Default::default()
        };
        assert_eq!(slsa_word(Some(&p)).0, "signed");
        let repo = GhRepo {
            default_branch: "main".into(),
            ..Default::default()
        };
        let pulls = [GhPull {
            base_ref: "release/1".into(),
            ..Default::default()
        }];
        assert_eq!(protected_list(&repo, &pulls), vec!["main", "release/1"]);
    }

    #[tokio::test]
    async fn attach_adds_repos_to_scope_publishes_and_audits() {
        let dir = std::env::temp_dir().join(format!(
            "kls-ui-attach-{}-{}",
            std::process::id(),
            kls_store::now_ms()
        ));
        let core = kls_core::Core::open(&dir, None).await.unwrap();
        let g: kls_engine::graph::Graph = serde_json::from_value(serde_json::json!({
            "nodes": [{"id":"t","type":"trigger","title":"Go","config":{"kind":"manual"}},
                      {"id":"b","type":"notify","title":"Say","config":{"message":"hi"}}],
            "edges": [{"from":"t","to":"b"}],
            "scope": {"repos": ["acme/api"]}
        }))
        .unwrap();
        let w = kls_engine::ops::create_workflow(
            &core,
            kls_engine::ops::NewWorkflow {
                name: "Scan".into(),
                graph: Some(g),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        kls_engine::ops::publish(&core, &w.id, 1, "first")
            .await
            .unwrap();
        let n = attach_repos(&core, &w.id, &["acme/web".into(), "acme/api".into()])
            .await
            .unwrap();
        assert_eq!(n, 1);
        let all = attached_workflows(&core).await.unwrap();
        let a = all.iter().find(|x| x.id == w.id).unwrap();
        assert!(kls_engine::ops::repo_in_scope(&a.scope, "acme/web"));
        let led = core
            .audit_entries(&kls_store::audit::LedgerQuery {
                kinds: vec!["workflow".into()],
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            led.iter()
                .any(|e| e.subject["action"] == "workflow.attach" && e.actor == "owner")
        );
        // Already attached: nothing to do.
        assert_eq!(
            attach_repos(&core, &w.id, &["acme/web".into()])
                .await
                .unwrap(),
            0
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
