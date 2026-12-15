//! The Repos screen's page: a left panel of forges (with their orgs) and
//! machines, the facts of the one picked, and its repositories.
//!
//! A forge lists every repository of its connection (or of one org) with the
//! machines holding a clone. A machine lists every clone found there with its
//! remote and how it links to a forge repository. Only forge repositories
//! can be managed: a linked clone's switch is its forge repository's switch,
//! so both lists stay in step. A clone with no forge repository gets a way
//! to link one instead (docs/forges.md, "Clones and forges").

use super::{Data, Screen, SortBy, kind_icon};
use crate::fmt;
use crate::icons;
use crate::kit;
use crate::kit::dialog::{Act, Dialog, Foot};
use crate::kit::field::{self, Field};
use crate::model::{Model, Notice};
use crate::theme;
use egui_extras::{Column, TableBuilder};
use kls_forge::Connection;
use kls_forge::service::ConnView;
use kls_readiness::repo_index::{CloneRow, Link, Machine, connection_of_key, forge_label};
use kls_store::github::{GITHUB_COM, GhOrg, GhRepo};

/// What the left panel has picked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum View {
    /// A forge connection (by id), or one of its orgs (by login).
    Forge { conn: String, org: Option<String> },
    /// A machine, by its index key.
    Machine(String),
}

impl Default for View {
    fn default() -> Self {
        View::Forge {
            conn: GITHUB_COM.into(),
            org: None,
        }
    }
}

/// The "Show" pills over the list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Show {
    #[default]
    All,
    Managed,
    NotManaged,
}

impl Show {
    fn keeps(self, managed: bool) -> bool {
        match self {
            Show::All => true,
            Show::Managed => managed,
            Show::NotManaged => !managed,
        }
    }
}

/// The "Link to a forge repo" dialog for a clone with no remote.
pub(super) struct LinkDraft {
    machine: String,
    path: String,
    query: String,
    pick: Option<String>,
}

/// The connection a repository or org key belongs to.
pub(super) fn conn_of<'a>(data: &'a Data, key: &str) -> Option<&'a ConnView> {
    let c = connection_of_key(&data.connections, key)?;
    data.conns.iter().find(|v| v.conn.id == c.id)
}

fn in_conn(data: &Data, key: &str, conn: &str) -> bool {
    conn_of(data, key).is_some_and(|v| v.conn.id == conn)
}

/// The forge repositories a view lists, before the search and the pills.
pub(super) fn forge_repos<'a>(data: &'a Data, conn: &str, org: Option<&str>) -> Vec<&'a GhRepo> {
    data.repos
        .iter()
        .filter(|r| in_conn(data, &r.full_name, conn))
        .filter(|r| org.is_none_or(|o| r.owner.eq_ignore_ascii_case(o)))
        .collect()
}

/// Whether a forge repository matches the search.
fn repo_matches(r: &GhRepo, q: &str) -> bool {
    q.is_empty()
        || r.full_name.to_lowercase().contains(q)
        || r.description.to_lowercase().contains(q)
}

/// Whether a clone matches the search.
fn clone_matches(c: &CloneRow, q: &str) -> bool {
    q.is_empty()
        || c.path.to_lowercase().contains(q)
        || c.remote_url.to_lowercase().contains(q)
        || c.remote_name.to_lowercase().contains(q)
}

/// (all, managed, not managed) among `items`.
pub(super) fn counts(managed: impl Iterator<Item = bool>) -> (usize, usize, usize) {
    let (mut all, mut on) = (0, 0);
    for m in managed {
        all += 1;
        on += usize::from(m);
    }
    (all, on, all - on)
}

/// Whether a linked clone's repository is managed now (the repository list
/// wins over the index, which may be a load behind).
fn clone_managed(data: &Data, c: &CloneRow) -> bool {
    match c.link.repo_key() {
        Some(k) => data
            .repos
            .iter()
            .find(|r| r.full_name == k)
            .map_or(c.link.managed(), |r| r.managed),
        None => false,
    }
}

/// The forge's name for the forge view ("GitHub", "GitLab", a label).
fn conn_name(c: &Connection) -> String {
    if c.label.is_empty() {
        match c.kind {
            kls_forge::ForgeKind::Github => "GitHub".into(),
            kls_forge::ForgeKind::Gitlab if c.host == "gitlab.com" => "GitLab".into(),
            _ => c.host.clone(),
        }
    } else {
        c.label.clone()
    }
}

/// The Connect dialog's kind for a scanned forge word; `None` for a forge
/// Keleustes cannot connect.
fn connect_kind(forge: &str) -> Option<&'static str> {
    match forge {
        "github" => Some("ghes"),
        "gitlab" => Some("gitlab"),
        "gitea" => Some("gitea"),
        "forgejo" => Some("forgejo"),
        "codeberg" => Some("codeberg"),
        "" => Some(""),
        _ => None,
    }
}

/// The command that points a clone at a forge repository.
pub(super) fn remote_add_command(c: &Connection, key: &str, path: &str) -> String {
    let name = c.forge_name(key);
    let url = if c.git_protocol == "ssh" {
        format!("git@{}:{name}.git", c.host)
    } else {
        c.clone_url(name)
    };
    let dir = match path.strip_prefix("~/") {
        Some(rest) => format!("\"$HOME/{rest}\""),
        None if path == "~" => "\"$HOME\"".into(),
        None => format!("\"{path}\""),
    };
    format!("git -C {dir} remote add origin {url}")
}

/// A row of the left panel: highlighted when picked.
#[allow(clippy::too_many_arguments)]
fn nav_row(
    ui: &mut egui::Ui,
    salt: &str,
    on: bool,
    indent: f32,
    lead: &str,
    name: &str,
    note: &str,
    count: usize,
) -> egui::Response {
    let p = theme::palette(ui.ctx());
    let out = ui.scope_builder(
        egui::UiBuilder::new()
            .id_salt(("repos_nav", salt))
            .sense(egui::Sense::click()),
        |ui| {
            let hovered = ui.response().contains_pointer();
            let bg = ui.painter().add(egui::Shape::Noop);
            let inner = egui::Frame::new()
                .inner_margin(egui::Margin {
                    left: 8 + indent as i8,
                    right: 8,
                    top: 6,
                    bottom: 6,
                })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        if !lead.is_empty() {
                            ui.label(egui::RichText::new(lead).size(15.0).color(p.muted));
                        }
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.set_max_width((ui.available_width() - 36.0).max(40.0));
                            let mut t = egui::RichText::new(name).size(14.0);
                            if on {
                                t = t.strong().color(p.gold_text);
                            }
                            ui.add(egui::Label::new(t).truncate().selectable(false));
                            if !note.is_empty() {
                                ui.add(
                                    egui::Label::new(kit::mono(note, 11.0, p.muted))
                                        .truncate()
                                        .selectable(false),
                                );
                            }
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(kit::mono(&count.to_string(), 11.0, p.muted));
                        });
                    });
                });
            let rect = inner.response.rect;
            if on {
                ui.painter()
                    .set(bg, egui::Shape::rect_filled(rect, 6.0, p.gold_wash));
            } else if hovered {
                ui.painter()
                    .set(bg, egui::Shape::rect_filled(rect, 6.0, p.panel2));
            }
        },
    );
    let r = out.response.on_hover_cursor(egui::CursorIcon::PointingHand);
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, name));
    r
}

impl Screen {
    /// The view, or the first forge when the picked one is gone.
    fn current_view(&mut self, data: &Data) -> View {
        let ok = match &self.view {
            View::Forge { conn, org } => {
                data.conns.iter().any(|v| &v.conn.id == conn)
                    && org
                        .as_ref()
                        .is_none_or(|o| data.orgs.iter().any(|g| &g.login == o))
            }
            View::Machine(k) => data.index.machine(k).is_some(),
        };
        if !ok {
            self.view = match data.conns.first() {
                Some(v) => View::Forge {
                    conn: v.conn.id.clone(),
                    org: None,
                },
                None => View::default(),
            };
        }
        self.view.clone()
    }

    fn pick(&mut self, v: View) {
        if v != self.view {
            self.view = v;
            self.selected.clear();
            self.show = Show::All;
        }
    }

    /// Everything under the dialogs: header, facts, panel, list, detail.
    pub(super) fn page(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data) {
        let view = self.current_view(data);
        self.header(ui, model, data, &view);
        egui::ScrollArea::vertical()
            .id_salt("repos_page")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                match &view {
                    View::Forge { conn, .. } => {
                        if let Some(v) = data.conns.iter().find(|v| &v.conn.id == conn)
                            && let Some((c, refresh)) = super::status_tiles(ui, data, v)
                        {
                            if c.is_github_com() {
                                self.signin.open(refresh);
                            } else {
                                self.signin.open_conn(c, refresh);
                            }
                        }
                    }
                    View::Machine(k) => {
                        if let Some(m) = data.index.machine(k) {
                            machine_facts(ui, data, m);
                        }
                    }
                }
                ui.add_space(16.0);
                kit::Split::new(
                    220.0,
                    480.0,
                    kit::Widths::FirstClamped {
                        share: 0.2,
                        max: 260.0,
                    },
                )
                .show(ui, |ui, side| {
                    if side == 0 {
                        self.nav_panel(ui, model, data, &view);
                    } else if self.open().is_some() {
                        kit::Split::new(480.0, 320.0, kit::Widths::Second(0.36)).show(
                            ui,
                            |ui, side| {
                                if side == 0 {
                                    self.list(ui, model, data, &view);
                                } else {
                                    self.detail_panel(ui, model);
                                }
                            },
                        );
                    } else {
                        self.list(ui, model, data, &view);
                    }
                });
            });
        self.link_dialog(ui.ctx(), data);
    }

    fn header(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data, view: &View) {
        let p = theme::palette(ui.ctx());
        let managed = data.repos.iter().filter(|r| r.managed).count();
        let (forges, machines) = (data.conns.len(), data.index.machines.len());
        let plural = |n: usize, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(icons::GIT_BRANCH)
                    .size(28.0)
                    .color(p.gold_text),
            );
            ui.label(egui::RichText::new("Repositories").size(28.0).strong());
            ui.add_space(6.0);
            ui.label(kit::mono(
                &format!(
                    "{managed} managed · {} · {}",
                    plural(forges, "forge"),
                    plural(machines, "machine")
                ),
                13.0,
                p.muted,
            ));
            ui.with_layout(
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| match view {
                    View::Forge { conn, .. } => {
                        let Some(v) = data.conns.iter().find(|v| &v.conn.id == conn) else {
                            return;
                        };
                        self.forge_menu(ui, model, v);
                        let name = conn_name(&v.conn);
                        if theme::primary_button(
                            ui,
                            &icons::label(icons::ARROWS_CLOCKWISE, &format!("Sync {name}")),
                        )
                        .on_hover_text("Refresh the orgs and their repositories, then poll")
                        .clicked()
                        {
                            sync(model);
                        }
                        if kit::ghost_button(ui, &icons::label(icons::PLUS, "Connect forge"))
                            .clicked()
                        {
                            self.connect.open("");
                        }
                    }
                    View::Machine(k) => {
                        let Some(m) = data.index.machine(k) else {
                            return;
                        };
                        ui.menu_button(icons::DOTS_THREE, |ui| {
                            if let Some(id) = &m.node_id
                                && ui
                                    .button(icons::label(icons::ARROW_SQUARE_OUT, "Open in Fleet"))
                                    .clicked()
                            {
                                model.go(crate::Screen::Fleet, Some(format!("{id}/repos")));
                                ui.close();
                            }
                            if ui
                                .button(icons::label(icons::LIST_CHECKS, "Readiness"))
                                .clicked()
                            {
                                model.go(crate::Screen::Readiness, Some("machines".into()));
                                ui.close();
                            }
                        })
                        .response
                        .on_hover_text("More");
                        if theme::primary_button(
                            ui,
                            &icons::label(icons::ARROWS_CLOCKWISE, &format!("Rescan {}", m.name)),
                        )
                        .clicked()
                        {
                            rescan(model, m);
                        }
                        if kit::ghost_button(
                            ui,
                            &icons::label(icons::FOLDER_SIMPLE, "Edit scan paths"),
                        )
                        .on_hover_text("Where readiness looks for repositories")
                        .clicked()
                        {
                            model.go(crate::Screen::Readiness, Some("machines".into()));
                        }
                    }
                },
            );
        });
        ui.add_space(10.0);
    }

    /// The forge's overflow: recheck, poll, and the connection's own options.
    fn forge_menu(&mut self, ui: &mut egui::Ui, model: &Model, v: &ConnView) {
        ui.menu_button(icons::DOTS_THREE, |ui| {
            if ui
                .button(icons::label(icons::PLUGS_CONNECTED, "Recheck route"))
                .clicked()
            {
                let c = v.conn.clone();
                model.act(move |m| async move {
                    let svc = kls_forge::service(m.core());
                    let s = if c.is_github_com() {
                        svc.recheck_route().await
                    } else {
                        svc.recheck_conn(&c).await
                    };
                    Ok(Some(Notice::Info(format!("{} {}", c.name(), s.label()))))
                });
                ui.close();
            }
            if ui
                .button(icons::label(icons::DOWNLOAD_SIMPLE, "Poll now"))
                .clicked()
            {
                model.act(|m| async move {
                    let r = kls_forge::service(m.core()).poll_once().await?;
                    Ok(Some(Notice::Info(poll_word(&r))))
                });
                ui.close();
            }
            if ui
                .button(icons::label(icons::KEY, "Sign in again"))
                .clicked()
            {
                if v.conn.is_github_com() {
                    self.signin.open(false);
                } else {
                    self.signin.open_conn(v.conn.clone(), false);
                }
                ui.close();
            }
            if !v.conn.is_github_com() {
                let toggle = if v.conn.enabled { "Disable" } else { "Enable" };
                if ui.button(icons::label(icons::POWER, toggle)).clicked() {
                    let (id, on) = (v.conn.id.clone(), !v.conn.enabled);
                    model.act(move |m| async move {
                        kls_forge::service(m.core())
                            .set_connection_enabled(&id, on, "user")
                            .await?;
                        Ok(None)
                    });
                    ui.close();
                }
                if ui.button(icons::label(icons::TRASH, "Remove")).clicked() {
                    self.removing = Some(v.conn.clone());
                    ui.close();
                }
            }
        })
        .response
        .on_hover_text("More");
    }

    /// Forges with their orgs, then machines.
    fn nav_panel(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data, view: &View) {
        let p = theme::palette(ui.ctx());
        kit::card(ui)
            .inner_margin(egui::Margin::symmetric(8, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(kit::caps("  Forges", p.muted));
                ui.add_space(4.0);
                for v in &data.conns {
                    let c = &v.conn;
                    let n = forge_repos(data, &c.id, None).len();
                    let on_conn = matches!(view, View::Forge { conn, .. } if conn == &c.id);
                    let on = on_conn && matches!(view, View::Forge { org: None, .. });
                    let login = if c.is_github_com() {
                        match &data.local {
                            kls_forge::LocalAuth::SignedIn { login, .. } => login.clone(),
                            _ => String::new(),
                        }
                    } else {
                        v.auth.login().to_string()
                    };
                    let note = match (c.enabled, login.is_empty()) {
                        (false, _) => "disabled".to_string(),
                        (true, true) => c.host.clone(),
                        (true, false) => format!("{} · {login}", c.host),
                    };
                    if nav_row(
                        ui,
                        &c.id,
                        on,
                        0.0,
                        kind_icon(c.kind, &c.host),
                        &conn_name(c),
                        &note,
                        n,
                    )
                    .clicked()
                    {
                        self.pick(View::Forge {
                            conn: c.id.clone(),
                            org: None,
                        });
                    }
                    if on_conn {
                        let orgs: Vec<&GhOrg> = data
                            .orgs
                            .iter()
                            .filter(|o| in_conn(data, &o.login, &c.id))
                            .collect();
                        for o in orgs {
                            self.org_row(ui, model, data, view, &c.id, o);
                        }
                    }
                }
                if kit::link(ui, &icons::label(icons::PLUS, "Connect forge"), p.cyan).clicked() {
                    self.connect.open("");
                }
                ui.add_space(10.0);
                kit::rule(ui);
                ui.add_space(8.0);
                ui.label(kit::caps("  Machines", p.muted));
                ui.add_space(4.0);
                if data.index.machines.is_empty() {
                    ui.label(
                        egui::RichText::new("No machine scanned yet")
                            .size(13.0)
                            .color(p.muted),
                    );
                }
                for m in &data.index.machines {
                    let on = matches!(view, View::Machine(k) if k == &m.key);
                    let n = data.index.on(&m.key).count();
                    if nav_row(
                        ui,
                        &m.key,
                        on,
                        0.0,
                        icons::HARD_DRIVES,
                        &m.name,
                        &machine_note(m),
                        n,
                    )
                    .clicked()
                    {
                        self.pick(View::Machine(m.key.clone()));
                    }
                }
                if kit::link(ui, &icons::label(icons::PLUS, "Scan paths"), p.cyan)
                    .on_hover_text("Where readiness looks for repositories")
                    .clicked()
                {
                    model.go(crate::Screen::Readiness, Some("machines".into()));
                }
            });
    }

    /// One org under its forge; the picked one shows its switch and options.
    fn org_row(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        data: &Data,
        view: &View,
        conn: &str,
        o: &GhOrg,
    ) {
        let p = theme::palette(ui.ctx());
        let on = matches!(view, View::Forge { org: Some(g), .. } if g == &o.login);
        let short = o.login.rsplit('/').next().unwrap_or(&o.login);
        let n = data.repos.iter().filter(|r| r.owner == o.login).count();
        let lead = if o.kind == "User" { icons::USER } else { "" };
        let note = if o.enabled { "" } else { "disabled" };
        if nav_row(ui, &o.login, on, 22.0, lead, short, note, n).clicked() {
            self.pick(View::Forge {
                conn: conn.into(),
                org: Some(o.login.clone()),
            });
        }
        if !on {
            return;
        }
        egui::Frame::new()
            .inner_margin(egui::Margin {
                left: 30,
                right: 8,
                top: 4,
                bottom: 8,
            })
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                let mut managed = o.managed;
                if Field::new(&format!("Manage new repos in {short}"))
                    .help("Repositories the next sync finds in it start managed.")
                    .switch(ui, &mut managed)
                    .changed()
                {
                    let login = o.login.clone();
                    model.act(move |m| async move {
                        kls_forge::service(m.core())
                            .set_org_managed(&login, managed)
                            .await?;
                        Ok(None)
                    });
                }
                ui.horizontal_wrapped(|ui| {
                    if kit::link(
                        ui,
                        &icons::label(icons::ARROWS_CLOCKWISE, "Refresh"),
                        p.text,
                    )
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
                    }
                    let word = if o.enabled { "Disable" } else { "Enable" };
                    if kit::link(ui, &icons::label(icons::POWER, word), p.text)
                        .on_hover_text("A disabled org starts no new work. Its data stays.")
                        .clicked()
                    {
                        let (login, on) = (o.login.clone(), !o.enabled);
                        model.act(move |m| async move {
                            kls_forge::service(m.core())
                                .set_org_enabled(&login, on)
                                .await?;
                            Ok(None)
                        });
                    }
                });
            });
    }

    /// The search, the pills, the bulk bar, the table and its footer.
    fn list(&mut self, ui: &mut egui::Ui, model: &Model, data: &Data, view: &View) {
        let p = theme::palette(ui.ctx());
        let q = self.filter.trim().to_lowercase();
        kit::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let (placeholder, managed): (&str, Vec<bool>) = match view {
                View::Forge { conn, org } => (
                    "Search owner/name or description",
                    forge_repos(data, conn, org.as_deref())
                        .into_iter()
                        .filter(|r| repo_matches(r, &q))
                        .map(|r| r.managed)
                        .collect(),
                ),
                View::Machine(k) => (
                    "Search path or remote",
                    data.index
                        .on(k)
                        .filter(|c| clone_matches(c, &q))
                        .map(|c| clone_managed(data, c))
                        .collect(),
                ),
            };
            let (all, on, off) = counts(managed.into_iter());
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    field::bar(ui, |ui| {
                        field::in_bar(ui, (ui.available_width() - 330.0).max(200.0), |ui| {
                            Field::search(placeholder).text(ui, &mut self.filter);
                        });
                        for (s, word, n) in [
                            (Show::All, "All", all),
                            (Show::Managed, "Managed", on),
                            (Show::NotManaged, "Not managed", off),
                        ] {
                            if kit::pill(ui, &format!("{word} {n}"), self.show == s).clicked() {
                                self.show = s;
                            }
                        }
                    });
                    if !self.selected.is_empty() {
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            self.bulk_bar(ui, model, &data.repos, &data.workflows);
                        });
                    }
                });
            kit::hline_full(ui, p.line);
            let (shown, total, name) = match view {
                View::Forge { conn, org } => {
                    let (shown, total) = self.forge_table(ui, model, data, conn, org.as_deref());
                    let c = data.conns.iter().find(|v| &v.conn.id == conn);
                    let mut name = c.map(|v| conn_name(&v.conn)).unwrap_or_default();
                    if let Some(o) = org {
                        name.push_str(&format!(" · {}", o.rsplit('/').next().unwrap_or(o)));
                    }
                    (shown, total, name)
                }
                View::Machine(k) => {
                    let (shown, total) = self.machine_table(ui, model, data, k);
                    let name = data.index.machine(k).map_or("", |m| m.name.as_str());
                    (shown, total, format!("scanned on {name}"))
                }
            };
            kit::hline_full(ui, p.line);
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.label(kit::mono(
                        &format!("Showing {shown} of {total} · {name}"),
                        12.0,
                        p.muted,
                    ));
                });
        });
    }

    /// Returns (shown, in this forge or org).
    fn forge_table(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        data: &Data,
        conn: &str,
        org: Option<&str>,
    ) -> (usize, usize) {
        let p = theme::palette(ui.ctx());
        let q = self.filter.trim().to_lowercase();
        let all = forge_repos(data, conn, org);
        let total = all.len();
        let cv = data.conns.iter().find(|v| v.conn.id == conn);
        if total == 0 {
            let name = cv.map(|v| conn_name(&v.conn)).unwrap_or_default();
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(16, 24))
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.label(
                            egui::RichText::new(icons::label(
                                icons::GIT_BRANCH,
                                &format!("No repositories from {name} yet"),
                            ))
                            .size(15.0),
                        );
                        if let Some(v) = cv {
                            ui.label(
                                egui::RichText::new(v.route.label())
                                    .size(12.5)
                                    .color(p.muted),
                            );
                        }
                        ui.add_space(8.0);
                        if theme::primary_button(
                            ui,
                            &icons::label(icons::ARROWS_CLOCKWISE, &format!("Sync {name}")),
                        )
                        .clicked()
                        {
                            sync(model);
                        }
                    });
                });
            return (0, 0);
        }
        let mut rows: Vec<&GhRepo> = all
            .into_iter()
            .filter(|r| repo_matches(r, &q) && self.show.keeps(r.managed))
            .collect();
        super::sort_rows(&mut rows, self.sort, self.desc, data);
        if rows.is_empty() {
            no_matches(ui);
            return (0, total);
        }
        let pr = match cv.map(|v| v.conn.kind) {
            Some(kls_forge::ForgeKind::Gitlab) => "MRs",
            _ => "PRs",
        };
        let open_repo = self.open();
        let mut clicked: Option<String> = None;
        let mut lines: Vec<egui::Rect> = Vec::new();
        let now = kls_store::now_ms();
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
                            .column(Column::auto().at_least(76.0))
                            .column(Column::auto().at_least(150.0))
                            .column(Column::auto().at_least(84.0))
                            .column(Column::auto().at_least(56.0))
                            .column(Column::auto().at_least(150.0))
                            .header(34.0, |mut h| {
                                let keys: Vec<String> =
                                    rows.iter().map(|r| r.full_name.clone()).collect();
                                lines.push(h.col(|ui| self.select_all(ui, &keys)).0);
                                for (t, by) in [
                                    ("Repository", Some(SortBy::Name)),
                                    ("Visibility", None),
                                    ("On machines", None),
                                    ("Last push", Some(SortBy::Pushed)),
                                    (pr, Some(SortBy::Prs)),
                                    ("Managed", None),
                                ] {
                                    lines.push(h.col(|ui| self.sort_head(ui, t, by)).0);
                                }
                            })
                            .body(|mut body| {
                                for r in &rows {
                                    body.row(48.0, |mut row| {
                                        row.set_selected(
                                            open_repo.as_deref() == Some(&r.full_name),
                                        );
                                        row.col(|ui| self.select_one(ui, &r.full_name));
                                        row.col(|ui| repo_cell(ui, r, data));
                                        row.col(|ui| {
                                            let vis = if r.visibility.is_empty() {
                                                "-"
                                            } else {
                                                r.visibility.as_str()
                                            };
                                            kit::tag(ui, vis);
                                        });
                                        row.col(|ui| {
                                            let ms = data.index.machines_of(&r.full_name);
                                            if ms.is_empty() {
                                                ui.label(kit::mono("not cloned", 12.0, p.muted));
                                            }
                                            let c = if r.managed { p.green } else { p.muted };
                                            for m in ms {
                                                kit::chip(ui, &format!("● {m}"), c);
                                            }
                                        });
                                        row.col(|ui| {
                                            let w = r
                                                .pushed_at
                                                .map_or("-".to_string(), |t| fmt::ago(now, t));
                                            ui.label(kit::mono(&w, 12.0, p.muted));
                                        });
                                        row.col(|ui| {
                                            let n = data.open.get(&r.full_name).copied();
                                            let w = n
                                                .filter(|n| *n > 0)
                                                .map_or("-".to_string(), |n| n.to_string());
                                            ui.label(kit::mono(&w, 12.0, p.muted));
                                        });
                                        row.col(|ui| {
                                            let cloned =
                                                data.index.clones_of(&r.full_name).next().is_some();
                                            managed_cell(
                                                ui,
                                                model,
                                                &r.full_name,
                                                r.managed,
                                                match (r.managed, cloned) {
                                                    (true, true) => "managed",
                                                    (true, false) => "managed, no clone",
                                                    _ => "off",
                                                },
                                            );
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
        (rows.len(), total)
    }

    /// Returns (shown, clones on the machine).
    fn machine_table(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        data: &Data,
        machine: &str,
    ) -> (usize, usize) {
        let p = theme::palette(ui.ctx());
        let q = self.filter.trim().to_lowercase();
        let total = data.index.on(machine).count();
        if total == 0 {
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(16, 24))
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.label(
                            egui::RichText::new(icons::label(
                                icons::FOLDER_SIMPLE,
                                "No clones found here",
                            ))
                            .size(15.0),
                        );
                        if kit::link(ui, "Edit scan paths", p.cyan).clicked() {
                            model.go(crate::Screen::Readiness, Some("machines".into()));
                        }
                    });
                });
            return (0, 0);
        }
        let rows: Vec<&CloneRow> = data
            .index
            .on(machine)
            .filter(|c| clone_matches(c, &q) && self.show.keeps(clone_managed(data, c)))
            .collect();
        if rows.is_empty() {
            no_matches(ui);
            return (0, total);
        }
        let machine_name = data
            .index
            .machine(machine)
            .map_or(String::new(), |m| m.name.clone());
        let open_repo = self.open();
        let mut clicked: Option<String> = None;
        let mut lines: Vec<egui::Rect> = Vec::new();
        egui::ScrollArea::horizontal()
            .id_salt("repos_clones_h")
            .show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(8, 0))
                    .show(ui, |ui| {
                        TableBuilder::new(ui)
                            .id_salt("repos_clones")
                            .striped(false)
                            .resizable(true)
                            .vscroll(false)
                            .sense(egui::Sense::click())
                            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                            .column(Column::auto().at_least(24.0))
                            .column(Column::remainder().at_least(200.0))
                            .column(Column::auto().at_least(220.0))
                            .column(Column::auto().at_least(190.0))
                            .column(Column::auto().at_least(130.0))
                            .header(34.0, |mut h| {
                                let keys: Vec<String> = rows
                                    .iter()
                                    .filter_map(|c| c.link.repo_key().map(String::from))
                                    .collect();
                                lines.push(h.col(|ui| self.select_all(ui, &keys)).0);
                                for t in ["Local path", "Remote", "Forge link", "Managed"] {
                                    lines.push(h.col(|ui| kit::th(ui, t)).0);
                                }
                            })
                            .body(|mut body| {
                                for (i, c) in rows.iter().enumerate() {
                                    body.row(48.0, |mut row| {
                                        let key = c.link.repo_key();
                                        row.set_selected(
                                            key.is_some() && open_repo.as_deref() == key,
                                        );
                                        row.col(|ui| {
                                            if let Some(k) = key {
                                                self.select_one(ui, k);
                                            }
                                        });
                                        row.col(|ui| {
                                            ui.vertical(|ui| {
                                                ui.spacing_mut().item_spacing.y = 1.0;
                                                ui.add(
                                                    egui::Label::new(kit::mono(
                                                        &c.path, 13.0, p.text,
                                                    ))
                                                    .truncate(),
                                                );
                                                let mut b = if c.branch.is_empty() {
                                                    "detached".to_string()
                                                } else {
                                                    format!("on {}", c.branch)
                                                };
                                                if c.dirty {
                                                    b.push_str(" · uncommitted changes");
                                                }
                                                ui.label(
                                                    egui::RichText::new(b)
                                                        .size(12.0)
                                                        .color(p.muted),
                                                );
                                            });
                                        });
                                        row.col(|ui| remote_cell(ui, data, c));
                                        row.col(|ui| {
                                            if let Some(a) = self.link_cell(ui, c, &machine_name, i)
                                            {
                                                match a {
                                                    LinkAct::Connect(kind) => {
                                                        self.connect.open(kind)
                                                    }
                                                    LinkAct::Link => {
                                                        self.linking = Some(LinkDraft {
                                                            machine: machine_name.clone(),
                                                            path: c.path.clone(),
                                                            query: String::new(),
                                                            pick: None,
                                                        })
                                                    }
                                                }
                                            }
                                        });
                                        row.col(|ui| {
                                            if let Some(k) = key {
                                                let on = clone_managed(data, c);
                                                managed_cell(
                                                    ui,
                                                    model,
                                                    k,
                                                    on,
                                                    if on { "managed" } else { "off" },
                                                );
                                            }
                                        });
                                        let resp = row.response();
                                        lines.push(resp.rect);
                                        if resp.clicked()
                                            && let Some(k) = key
                                        {
                                            clicked = Some(k.to_string());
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
        (rows.len(), total)
    }

    /// The forge link: its state in words and, without a forge repository,
    /// the way to get one.
    fn link_cell(
        &mut self,
        ui: &mut egui::Ui,
        c: &CloneRow,
        _machine: &str,
        i: usize,
    ) -> Option<LinkAct> {
        let p = theme::palette(ui.ctx());
        let mut out = None;
        ui.push_id(("repos_link", i), |ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                let (word, color) = match &c.link {
                    Link::Connected { managed: true, .. } => {
                        ("Connected · managed".to_string(), p.green)
                    }
                    Link::Connected { .. } => ("Connected · not managed".to_string(), p.muted),
                    Link::Upstream { .. } => ("Upstream, not yours".to_string(), p.muted),
                    Link::ForgeNotConnected { forge, host } => (
                        format!("{} not connected", forge_label(forge, host)),
                        p.amber,
                    ),
                    Link::NoRemote => ("Local only".to_string(), p.muted),
                };
                ui.horizontal(|ui| {
                    kit::dot(ui, color);
                    ui.label(egui::RichText::new(word).size(13.0).color(color));
                });
                match &c.link {
                    Link::Upstream { .. } => {
                        ui.label(
                            egui::RichText::new("Fork it to manage pull requests")
                                .size(12.0)
                                .color(p.muted),
                        );
                    }
                    Link::ForgeNotConnected { forge, host } => match connect_kind(forge) {
                        Some(kind) => {
                            let label = format!("Connect {}", forge_label(forge, host));
                            if kit::link(ui, &label, p.cyan).clicked() {
                                out = Some(LinkAct::Connect(kind));
                            }
                        }
                        None => {
                            ui.label(
                                egui::RichText::new(format!(
                                    "Keleustes cannot connect {}",
                                    forge_label(forge, host)
                                ))
                                .size(12.0)
                                .color(p.muted),
                            );
                        }
                    },
                    Link::NoRemote => {
                        if kit::link(ui, "Link to a forge repo", p.cyan).clicked() {
                            out = Some(LinkAct::Link);
                        }
                    }
                    Link::Connected { .. } => {}
                }
            });
        });
        out
    }

    fn select_all(&mut self, ui: &mut egui::Ui, keys: &[String]) {
        let all = !keys.is_empty() && keys.iter().all(|k| self.selected.contains(k));
        let mut v = all;
        if Field::bare("Select all").check(ui, &mut v).changed() {
            for k in keys {
                if v {
                    self.selected.insert(k.clone());
                } else {
                    self.selected.remove(k);
                }
            }
        }
    }

    fn select_one(&mut self, ui: &mut egui::Ui, key: &str) {
        let mut v = self.selected.contains(key);
        if Field::bare(format!("Select {key}"))
            .check(ui, &mut v)
            .changed()
        {
            if v {
                self.selected.insert(key.to_string());
            } else {
                self.selected.remove(key);
            }
        }
    }

    fn sort_head(&mut self, ui: &mut egui::Ui, t: &str, by: Option<SortBy>) {
        let p = theme::palette(ui.ctx());
        let Some(b) = by else {
            kit::th(ui, t);
            return;
        };
        let arrow = match (self.sort == b, self.desc) {
            (true, true) => icons::ARROW_DOWN,
            (true, false) => icons::ARROW_UP,
            _ => "",
        };
        if ui
            .add(
                egui::Label::new(kit::caps(&format!("{t} {arrow}"), p.muted))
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

    /// The "Link to a forge repo" dialog: Keleustes has no allowed command
    /// that changes a remote on a node, so it gives the command to run there.
    fn link_dialog(&mut self, ctx: &egui::Context, data: &Data) {
        let Some(d) = self.linking.as_mut() else {
            return;
        };
        let q = d.query.trim().to_lowercase();
        let picked = d
            .pick
            .as_deref()
            .and_then(|k| data.repos.iter().find(|r| r.full_name == k));
        let cmd = picked.and_then(|r| {
            let c = connection_of_key(&data.connections, &r.full_name)?;
            Some(remote_add_command(c, &r.full_name, &d.path))
        });
        let act = Dialog::new("repo_link", icons::LINK, "Link to a forge repo")
            .width(600.0)
            .show(ctx, |parts| {
                parts.body(|ui| {
                    let p = theme::palette(ui.ctx());
                    ui.label(
                        egui::RichText::new(format!(
                            "{} on {} has no remote. Pick the forge repository it belongs to \
                             and run the command on that machine. The next scan links it.",
                            d.path, d.machine
                        ))
                        .color(p.text),
                    );
                    Field::search("Search owner/name").text(ui, &mut d.query);
                    let hits: Vec<&GhRepo> = data
                        .repos
                        .iter()
                        .filter(|r| repo_matches(r, &q))
                        .take(12)
                        .collect();
                    if hits.is_empty() {
                        ui.label(egui::RichText::new("No repository matches").color(p.muted));
                    }
                    for r in hits {
                        let on = d.pick.as_deref() == Some(r.full_name.as_str());
                        let (resp, _) = kit::list_row(ui, ("repo_link_pick", &r.full_name), on, |ui| {
                            ui.label(kit::mono(&r.full_name, 13.0, p.text));
                        });
                        if resp.clicked() {
                            d.pick = Some(r.full_name.clone());
                        }
                    }
                    if let Some(cmd) = &cmd {
                        Field::new(&format!("Run on {}", d.machine))
                            .mono()
                            .help("Keleustes has no allowed command that changes a remote, so it does not run this for you.")
                            .read_only(ui, cmd);
                    }
                });
                parts.foot(
                    Foot::new("Copy command")
                        .icon(icons::COPY)
                        .say(match &cmd {
                            Some(_) => "Copies the command",
                            None => "Pick a repository",
                        })
                        .ready(cmd.is_some())
                        .cancel("Close"),
                )
            });
        match act {
            Act::Go => {
                if let Some(cmd) = cmd {
                    ctx.copy_text(cmd);
                }
                self.linking = None;
            }
            Act::Close => self.linking = None,
            _ => {}
        }
    }
}

enum LinkAct {
    Connect(&'static str),
    Link,
}

fn no_matches(ui: &mut egui::Ui) {
    let p = theme::palette(ui.ctx());
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(16, 24))
        .show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.label(
                    egui::RichText::new(
                        "No matches. Clear the search or pick another forge or machine.",
                    )
                    .color(p.muted),
                );
            });
        });
}

/// `owner/` muted, the name, signals, and the description under them.
fn repo_cell(ui: &mut egui::Ui, r: &GhRepo, data: &Data) {
    let p = theme::palette(ui.ctx());
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let (owner, name) = match r.full_name.rsplit_once('/') {
                Some((o, n)) => (format!("{}/", o.rsplit('/').next().unwrap_or(o)), n),
                None => (String::new(), r.full_name.as_str()),
            };
            ui.label(kit::mono(&owner, 13.0, p.muted));
            let c = if r.archived { p.muted } else { p.text };
            ui.add(egui::Label::new(kit::mono(name, 13.0, c).strong()).truncate())
                .on_hover_text(&r.full_name);
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.add_space(6.0);
            if r.archived {
                ui.label(egui::RichText::new(icons::ARCHIVE).color(p.muted))
                    .on_hover_text("Archived");
            }
            super::signal_chips(ui, r, data, &p);
            if let Some(n) = data.findings.get(&r.full_name.to_lowercase()) {
                ui.label(
                    egui::RichText::new(icons::label(icons::WARNING, &n.to_string()))
                        .size(12.0)
                        .color(p.amber),
                )
                .on_hover_text("Alerts and risk signals, 90d");
            }
        });
        let (slsa, why) = super::slsa_word(data.profiles.get(&r.full_name.to_lowercase()));
        let sub = if r.description.is_empty() {
            "-"
        } else {
            r.description.as_str()
        };
        ui.add(egui::Label::new(egui::RichText::new(sub).size(12.0).color(p.muted)).truncate())
            .on_hover_text(format!("SLSA: {slsa} ({why})"));
    });
}

/// The forge chip and `owner/name`, or the URL, or "no remote".
fn remote_cell(ui: &mut egui::Ui, data: &Data, c: &CloneRow) {
    let p = theme::palette(ui.ctx());
    if c.remote_url.is_empty() {
        ui.label(kit::mono("no remote", 12.0, p.muted));
        return;
    }
    let conn =
        kls_readiness::repo_index::connection_for(&data.connections, &c.forge, &c.remote_host);
    match conn {
        Some(k) => {
            ui.label(egui::RichText::new(kind_icon(k.kind, &k.host)).color(p.muted))
                .on_hover_text(k.name());
        }
        None if !c.remote_host.is_empty() => {
            kit::tag(ui, &c.remote_host);
        }
        None => {}
    }
    let shown = if c.remote_name.is_empty() {
        c.remote_url.as_str()
    } else {
        c.remote_name.as_str()
    };
    ui.add(egui::Label::new(kit::mono(shown, 12.0, p.text)).truncate())
        .on_hover_text(&c.remote_url);
}

/// The state in words and the switch. A change goes to the forge
/// repository at once.
fn managed_cell(ui: &mut egui::Ui, model: &Model, key: &str, on: bool, word: &str) {
    let p = theme::palette(ui.ctx());
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let mut v = on;
        if Field::bare(format!("Manage {key}"))
            .width(44.0)
            .switch(ui, &mut v)
            .changed()
        {
            let k = key.to_string();
            model.act(move |m| async move {
                kls_forge::service(m.core())
                    .set_repos_managed(&[k], v)
                    .await?;
                Ok(None)
            });
        }
        ui.label(
            egui::RichText::new(word)
                .size(12.0)
                .color(if on { p.green } else { p.muted }),
        );
    });
}

/// "this machine", "online · belai 0.8.0", "offline", "scanned 5m ago".
fn machine_note(m: &Machine) -> String {
    let belai = if m.belai_version.is_empty() {
        String::new()
    } else {
        format!(" · belai {}", m.belai_version)
    };
    match (m.local, m.online) {
        (true, _) => "this machine".into(),
        (_, Some(true)) => format!("online{belai}"),
        (_, Some(false)) => "offline".into(),
        (_, None) if m.last_scan_at > 0 => {
            format!("scanned {}", fmt::ago(kls_store::now_ms(), m.last_scan_at))
        }
        _ => "not scanned".into(),
    }
}

/// Last scan, how many clones link to a forge, and the node.
fn machine_facts(ui: &mut egui::Ui, data: &Data, m: &Machine) {
    let p = theme::palette(ui.ctx());
    let now = kls_store::now_ms();
    let clones: Vec<&CloneRow> = data.index.on(&m.key).collect();
    let linked = clones
        .iter()
        .filter(|c| matches!(c.link, Link::Connected { .. }))
        .count();
    let unconnected = clones
        .iter()
        .filter(|c| matches!(c.link, Link::ForgeNotConnected { .. }))
        .count();
    let upstream = clones
        .iter()
        .filter(|c| matches!(c.link, Link::Upstream { .. }))
        .count();
    let local = clones
        .iter()
        .filter(|c| matches!(c.link, Link::NoRemote))
        .count();
    let mut rest = Vec::new();
    for (n, w) in [
        (upstream, "upstream"),
        (unconnected, "on forges not connected"),
        (local, "no remote"),
    ] {
        if n > 0 {
            rest.push(format!("{n} {w}"));
        }
    }
    let scan = if m.last_scan_at > 0 {
        (p.green, fmt::ago(now, m.last_scan_at))
    } else {
        (p.muted, "Not scanned".into())
    };
    let roots = if m.roots.is_empty() {
        "belai inventory only".to_string()
    } else {
        m.roots.join(", ")
    };
    let (node_c, node_w) = match (m.local, m.online) {
        (true, _) => (p.green, "this machine".to_string()),
        (_, Some(true)) => (p.green, "online".into()),
        (_, Some(false)) => (p.red, "offline".into()),
        (_, None) => (p.muted, "not a fleet node".into()),
    };
    let mut node_sub = Vec::new();
    if !m.belai_version.is_empty() {
        node_sub.push(format!("belai {}", m.belai_version));
    }
    if !m.os.is_empty() {
        node_sub.push(m.os.clone());
    }
    let link_c = if unconnected > 0 { p.amber } else { p.green };
    let tiles = [
        ("Scan", scan.0, scan.1, roots),
        (
            "Linked",
            link_c,
            format!("{linked} of {} to a forge", clones.len()),
            rest.join(" · "),
        ),
        ("Node", node_c, node_w, node_sub.join(" · ")),
    ];
    kit::Grid::new(240.0).tall().show(ui, 3, |ui, i, _| {
        let (cap, color, main, sub) = &tiles[i.min(2)];
        kit::status_tile(ui, p.line, |ui| {
            ui.label(kit::caps(cap, p.muted));
            ui.horizontal(|ui| {
                kit::dot(ui, *color);
                ui.add(egui::Label::new(egui::RichText::new(main).size(18.0).strong()).truncate());
            });
            if !sub.is_empty() {
                ui.add(egui::Label::new(kit::mono(sub, 12.0, p.muted)).truncate());
            }
        });
    });
}

fn poll_word(r: &kls_forge::poller::PollReport) -> String {
    match &r.refused {
        Some(why) => format!("Poll stopped: {why}"),
        None => format!(
            "Polled {} repositories: {} pulls, {} issues changed",
            r.repos, r.pulls_changed, r.issues_changed
        ),
    }
}

/// Refreshes every connection's orgs and their repositories, then polls.
fn sync(model: &Model) {
    model.act(|m| async move {
        let svc = kls_forge::service(m.core());
        let r = svc.refresh_orgs().await?;
        let poll = svc.poll_once().await?;
        Ok(Some(Notice::Info(format!(
            "{} orgs, {} repositories ({} new). {}",
            r.orgs,
            r.repos,
            r.added.len(),
            poll_word(&poll)
        ))))
    });
}

/// Scans the machine again: here at once, through its reporter elsewhere,
/// or (a node no scan covers) by asking belai for a new inventory.
fn rescan(model: &Model, m: &Machine) {
    let (key, local, node) = (m.key.clone(), m.local, m.node_id.clone());
    model.act(move |mm| async move {
        if local {
            let r = kls_readiness::scan_local(mm.core(), "owner", None).await?;
            return Ok(Some(Notice::Info(format!(
                "Scanned {} repositories",
                r.repos
            ))));
        }
        if key.starts_with("node:")
            && let Some(id) = node
        {
            use kls_core::hosts;
            let req =
                hosts::ActionRequest::new(&id, "inventory_refresh", hosts::Origin::owner("repos"));
            hosts::request_action(mm.core(), req).await?;
            return Ok(Some(Notice::Info("Inventory requested".into())));
        }
        kls_readiness::request_rescan(mm.core(), &key, &[], false, "owner").await?;
        Ok(Some(Notice::Info("Rescan requested".into())))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_remote_command_names_the_forge_url_and_the_folder() {
        let gh = Connection::github_com();
        assert_eq!(
            remote_add_command(&gh, "acme/api", "~/src/api"),
            "git -C \"$HOME/src/api\" remote add origin https://github.com/acme/api.git"
        );
        let mut gl = Connection::new(kls_forge::ForgeKind::Gitlab, "gitlab.com", "test").unwrap();
        gl.git_protocol = "ssh".into();
        assert_eq!(
            remote_add_command(&gl, "gitlab.com/labs/evals", "/srv/evals"),
            "git -C \"/srv/evals\" remote add origin git@gitlab.com:labs/evals.git"
        );
        assert_eq!(connect_kind("gitlab"), Some("gitlab"));
        assert_eq!(connect_kind("bitbucket"), None);
        assert_eq!(counts([true, false, true].into_iter()), (3, 2, 1));
        assert!(Show::Managed.keeps(true) && !Show::NotManaged.keeps(true));
    }
}
