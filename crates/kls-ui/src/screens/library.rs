//! Library screen. Owner: M5 vault and workforce workstream.
//!
//! Prompts, skills, commands and processes. Every save is a new version;
//! older versions can be opened and restored. Items import from and export
//! to Markdown files (front matter: kind, name, description).

use crate::fmt;
use crate::icons;
use crate::kit;
use crate::kit::dialog::{self, Act, Dialog, Foot};
use crate::kit::field::{self, Field};
use crate::loader::Loader;
use crate::model::{Model, Notice};
use crate::theme;
use egui::{Align, Layout, Margin, RichText, Ui, vec2};
use egui_extras::{Column, TableBuilder};
use kls_core::vault::{self as v, LIBRARY_KINDS, LibraryItem, LibraryVersion};
use kls_store::libsearch::BundleEntry;
use std::path::PathBuf;

pub const READY: bool = true;

/// Space between panels.
const GAP: f32 = 16.0;
/// The width of the items table; a narrower list pushed the editor off the page.
const LIST_W: f32 = 738.0;

#[derive(Default)]
struct Editor {
    id: String,
    kind: String,
    name: String,
    description: String,
    body: String,
    note: String,
    /// Version the body was loaded from (0 for new or edited).
    loaded: i64,
}

/// The Library screen's tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Items,
    Discover,
    Files,
    Map,
}

pub struct Screen {
    items: Loader<Vec<LibraryItem>>,
    versions: Option<(String, Loader<Vec<LibraryVersion>>)>,
    kind: String,
    filter: String,
    selected: Option<String>,
    editor: Option<Editor>,
    /// Item id whose latest body should be loaded into the editor once its
    /// versions arrive.
    load_latest: Option<String>,
    io_path: String,
    confirm_delete: Option<(String, String)>,
    /// A new item just saved: select it by (kind, name) when it appears.
    pending_name: Option<(String, String)>,
    tab: Tab,
    /// The Discover tab (library search, `library_search.rs`).
    discover: super::library_search::Discover,
    /// The Files tab: the library folder (`library_files.rs`).
    files: super::library_files::Files,
    /// The Map tab: trigger to model tier (`library_map.rs`).
    map: super::library_map::Map,
    /// Where imported items came from (library search provenance).
    origins: Loader<
        Vec<(
            kls_store::libsearch::Provenance,
            Option<kls_store::libsearch::UpdateState>,
        )>,
    >,
    /// Hosts that take a library install.
    nodes: Loader<Vec<kls_store::Node>>,
    /// The install row: chosen node and how far the confirmations went.
    install: Install,
}

/// Installing the open item on a host. A hook or MCP server runs code, so
/// it needs a second click; a hook that carries files then needs the files
/// confirmed one by one (`Core::confirm_bundle_files`) before it is sent.
#[derive(Default)]
pub(crate) struct Install {
    node: String,
    /// 0 idle, 1 armed (runs code), 2 the files window is open.
    step: u8,
    /// The files were ticked as checked for this node.
    checked: bool,
    files: Option<(BundleKey, Loader<Vec<BundleEntry>>)>,
}

/// The library item and version whose bundle files are being confirmed.
type BundleKey = (String, i64);

/// What the install button does next for an item of `kind` carrying
/// `files` bundle files at confirmation `step`: `Some(next step)` to ask
/// again, `None` to send.
pub(crate) fn install_next(kind: &str, files: usize, step: u8) -> Option<u8> {
    let code = matches!(kind, "hook" | "mcp");
    match step {
        0 if code => Some(1),
        1 if kind == "hook" && files > 0 => Some(2),
        _ => None,
    }
}

/// The second confirmation for a hook's bundle files, shared by the Host
/// screen's Library tab and the Fleet Library row: the files (path, size,
/// hash) are listed, and Install, once they are ticked as checked, records
/// `Core::confirm_bundle_files` before `hosts::library_dispatch`.
pub(crate) struct FilesConfirm {
    pub(crate) node: String,
    pub(crate) item: LibraryItem,
    /// The nodes it may go to, (id, name). One fixes the node.
    nodes: Vec<(String, String)>,
    checked: bool,
    files: Loader<Vec<BundleEntry>>,
}

/// What a [`FilesConfirm`] window decided this frame.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FilesStep {
    /// The file list is loading, or the person has not answered yet.
    Waiting,
    /// Send: `confirm` says whether files were confirmed first.
    Send {
        confirm: bool,
    },
    Cancel,
}

/// The step for a hook whose file list is `loaded` (`None` while loading)
/// and the person's answer (`Some(true)` Confirm, `Some(false)` Cancel).
pub(crate) fn files_step(loaded: Option<usize>, answer: Option<bool>) -> FilesStep {
    match (loaded, answer) {
        (_, Some(false)) => FilesStep::Cancel,
        (Some(0), _) => FilesStep::Send { confirm: false },
        (Some(_), Some(true)) => FilesStep::Send { confirm: true },
        _ => FilesStep::Waiting,
    }
}

impl FilesConfirm {
    pub(crate) fn open(
        model: &Model,
        node: &str,
        nodes: Vec<(String, String)>,
        item: LibraryItem,
    ) -> Self {
        let (id, v) = (item.id.clone(), item.latest_version);
        let files = Loader::new(model, &["library."], move |core| {
            let id = id.clone();
            async move { core.store().bundle_files(&id, v).await }
        });
        FilesConfirm {
            node: node.to_string(),
            item,
            nodes,
            checked: false,
            files,
        }
    }

    /// Shows the window (when the hook has files) and returns the decision.
    pub(crate) fn show(&mut self, ctx: &egui::Context) -> FilesStep {
        let files = match self.files.get() {
            Some(Err(e)) => {
                let title = format!("Install {}", self.item.name);
                let act =
                    Dialog::new("lib_files_error", icons::DOWNLOAD_SIMPLE, &title).show(ctx, |d| {
                        d.body(|ui| ui.label("Its files could not be read."));
                        d.foot(Foot::new("").error(e).cancel("Close"))
                    });
                return files_step(None, (act == Act::Close).then_some(false));
            }
            Some(Ok(f)) => Some(f),
            None => None,
        };
        let answer = files.as_ref().filter(|f| !f.is_empty()).and_then(|files| {
            files_dialog(
                ctx,
                (&self.item.name, self.item.latest_version),
                files,
                &self.nodes,
                &mut self.node,
                &mut self.checked,
            )
        });
        files_step(files.map(|f| f.len()), answer)
    }

    /// Sends the install: the files' confirmation first when `confirm`.
    pub(crate) fn send(self, model: &Model, confirm: bool, origin: kls_core::hosts::Origin) {
        send_install(model, &self.node, &self.item, confirm, origin);
    }
}

/// Puts a library item on `node`: a hook's files are confirmed first when
/// `confirm` (the owner saw them), then `hosts::library_dispatch` sends it.
pub(crate) fn send_install(
    model: &Model,
    node: &str,
    it: &LibraryItem,
    confirm: bool,
    origin: kls_core::hosts::Origin,
) {
    let r = install_ref(&it.kind, &it.id, &it.name, it.latest_version);
    send_ref(model, node, &it.kind, r, confirm, origin);
}

/// What an install names. A library agent is a profile on the host.
fn install_ref(kind: &str, id: &str, name: &str, version: i64) -> kls_core::gateway::LibraryRef {
    kls_core::gateway::LibraryRef {
        kind: if kind == v::AGENT_KIND {
            "profile".to_string()
        } else {
            kind.to_string()
        },
        id: id.to_string(),
        name: name.to_string(),
        version,
        ..Default::default()
    }
}

/// The confirmation is recorded for `node`, the one the install goes to.
fn send_ref(
    model: &Model,
    node: &str,
    kind: &str,
    item: kls_core::gateway::LibraryRef,
    confirm: bool,
    origin: kls_core::hosts::Origin,
) {
    let (node, kind) = (node.to_string(), kind.to_string());
    model.act(move |m| async move {
        if confirm {
            m.core()
                .confirm_bundle_files(&node, &item.id, item.version, &origin.label())
                .await?;
        }
        let sent = format!("Sent {kind} {}", item.name);
        kls_core::hosts::library_dispatch(
            m.core(),
            &node,
            "library_install",
            vec![item],
            matches!(kind.as_str(), "hook" | "mcp"),
            origin,
        )
        .await?;
        Ok(Some(Notice::Info(sent)))
    });
}

fn n_files(n: usize) -> String {
    format!("{n} file{}", if n == 1 { "" } else { "s" })
}

/// The files window's footer.
fn files_say(n: usize, node: &str, checked: bool) -> String {
    if checked {
        format!("Writes {} on {node}", n_files(n))
    } else if n == 1 {
        format!("This file runs code on {node}")
    } else {
        format!("These files run code on {node}")
    }
}

/// A hook's files, read before they go to a node: `Some(true)` to install,
/// `Some(false)` to leave. Another node needs its own tick.
fn files_dialog(
    ctx: &egui::Context,
    (name, version): (&str, i64),
    files: &[BundleEntry],
    nodes: &[(String, String)],
    node: &mut String,
    checked: &mut bool,
) -> Option<bool> {
    let title = format!("Install {name}");
    let act = Dialog::new("lib_files", icons::DOWNLOAD_SIMPLE, &title)
        .width(600.0)
        .show(ctx, |d| {
            d.body(|ui| {
                let pal = theme::palette(ui.ctx());
                match nodes {
                    [(_, only)] => {
                        Field::new("Node").read_only(ui, only);
                    }
                    _ => {
                        if Field::new("Node").select(ui, node, nodes).changed() {
                            *checked = false;
                        }
                    }
                }
                field::facts(ui, &[("Version", &format!("v{version}"), true)]);
                kit::table_frame(ui)
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let w = (ui.available_width() - 230.0).max(80.0);
                        egui::Grid::new("lib_files_table")
                            .num_columns(3)
                            .spacing([16.0, 8.0])
                            .show(ui, |ui| {
                                for h in ["File", "Size", "SHA-256"] {
                                    kit::th(ui, h);
                                }
                                ui.end_row();
                                for f in files {
                                    kit::fixed(
                                        ui,
                                        w,
                                        egui::Label::new(kit::mono(&f.path, 12.5, pal.text))
                                            .truncate(),
                                    )
                                    .on_hover_text(&f.path);
                                    ui.label(format!("{} B", f.size_bytes));
                                    let sha: String = f.sha256.chars().take(12).collect();
                                    ui.label(kit::mono(&sha, 12.5, pal.muted))
                                        .on_hover_text(&f.sha256);
                                    ui.end_row();
                                }
                            });
                    });
                let tick = match files.len() {
                    1 => "I have checked this file".to_string(),
                    n => format!("I have checked these {n} files"),
                };
                Field::new(&tick).salt("lib_files_ok").check(ui, checked);
            });
            let to = nodes
                .iter()
                .find(|(id, _)| id == node)
                .map_or("the node", |(_, n)| n.as_str());
            d.foot(
                Foot::new("Install")
                    .icon(icons::DOWNLOAD_SIMPLE)
                    .say(files_say(files.len(), to, *checked))
                    .ready(*checked),
            )
        });
    match act {
        Act::Go => Some(true),
        Act::Close => Some(false),
        _ => None,
    }
}

impl Screen {
    pub fn new(model: &Model) -> Self {
        Self {
            items: Loader::new(model, &["library."], |core| async move {
                core.store().library_items("").await
            }),
            origins: Loader::new(model, &["library."], |core| async move {
                kls_core::libsearch::origins(&core).await
            }),
            versions: None,
            kind: String::new(),
            filter: String::new(),
            selected: None,
            editor: None,
            load_latest: None,
            io_path: default_dir(),
            confirm_delete: None,
            pending_name: None,
            discover: super::library_search::Discover::new(model),
            tab: Tab::Items,
            files: super::library_files::Files::new(model),
            map: super::library_map::Map::new(model),
            nodes: Loader::new(model, &["node."], |core| async move {
                Ok(core
                    .store()
                    .nodes()
                    .await?
                    .into_iter()
                    .filter(|n| {
                        n.revoked_at.is_none()
                            && n.host.capabilities.takes_dispatch("library_install")
                    })
                    .collect())
            }),
            install: Install::default(),
        }
    }

    /// An item id, a kind (`prompt`, `skill`, `command`, `process`), or a
    /// tab (`files`, `map`, `discover`).
    pub fn focus(&mut self, id: &str) {
        self.tab = match id {
            "files" => Tab::Files,
            "map" => Tab::Map,
            "discover" => Tab::Discover,
            _ => Tab::Items,
        };
        if self.tab != Tab::Items {
            return;
        }
        let k = id.trim_end_matches('s');
        if LIBRARY_KINDS.contains(&k) {
            self.kind = k.to_string();
        } else {
            self.selected = Some(id.to_string());
            self.load_latest = Some(id.to_string());
        }
    }

    fn versions_for(&mut self, model: &Model, id: &str) -> Option<Vec<LibraryVersion>> {
        if self.versions.as_ref().is_none_or(|(vid, _)| vid != id) {
            let item = id.to_string();
            let l = Loader::new(model, &["library."], move |core| {
                let item = item.clone();
                async move { core.store().library_versions(&item).await }
            });
            self.versions = Some((id.to_string(), l));
        }
        match self.versions.as_ref().and_then(|(_, l)| l.get()) {
            Some(Ok(v)) => Some(v),
            _ => None,
        }
    }

    fn tab_actions(&mut self, ui: &mut Ui, model: &Model) {
        match self.tab {
            Tab::Discover => self.discover.header_actions(ui, model),
            Tab::Files => self.files.header_actions(ui, model),
            _ => {}
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, model: &Model) {
        // The title and every action need this much on one line.
        let wide = ui.available_width() >= 1100.0;
        kit::page_header(ui, icons::BOOKS, "Library", |ui| {
            if wide {
                self.tab_actions(ui, model);
            }
            for (t, icon, name) in [
                (Tab::Discover, icons::MAGNIFYING_GLASS, "Discover"),
                (Tab::Map, icons::TREE_STRUCTURE, "Map"),
                (Tab::Files, icons::FOLDER, "Files"),
                (Tab::Items, icons::BOOKS, "Items"),
            ] {
                if kit::tab(ui, &icons::label(icon, name), self.tab == t).clicked() {
                    self.tab = t;
                }
            }
            if self.tab != Tab::Items {
                return;
            }
            if theme::primary_button(ui, &icons::label(icons::PLUS, "New item")).clicked() {
                self.selected = None;
                self.editor = Some(Editor {
                    kind: if self.kind.is_empty() {
                        "prompt".into()
                    } else {
                        self.kind.clone()
                    },
                    ..Default::default()
                });
            }
            if wide {
                self.io_bar(ui, model);
            }
        });
        if !wide && self.tab != Tab::Map {
            let size = vec2(ui.available_width(), field::HEIGHT);
            ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
                if self.tab == Tab::Items {
                    self.io_bar(ui, model);
                }
                self.tab_actions(ui, model);
            });
            ui.add_space(10.0);
        }
        match self.tab {
            Tab::Discover => return self.discover.ui(ui, model),
            Tab::Files => return self.files.ui(ui, model),
            Tab::Map => {
                if let Some(super::library_map::Go::File(p)) = self.map.ui(ui, model) {
                    self.files.open_path(model, &p);
                    self.tab = Tab::Files;
                }
                return;
            }
            Tab::Items => {}
        }
        let items = match self.items.get() {
            None => {
                ui.spinner();
                return;
            }
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
                return;
            }
            Some(Ok(i)) => i,
        };
        if let Some((kind, name)) = &self.pending_name
            && let Some(it) = items.iter().find(|i| &i.kind == kind && &i.name == name)
        {
            self.selected = Some(it.id.clone());
            self.load_latest = Some(it.id.clone());
            self.pending_name = None;
        }
        ui.horizontal_wrapped(|ui| {
            if kit::pill(ui, &format!("All  {}", items.len()), self.kind.is_empty()).clicked() {
                self.kind.clear();
            }
            for k in LIBRARY_KINDS {
                let n = items.iter().filter(|i| i.kind == k).count();
                if kit::pill(ui, &format!("{}  {n}", kind_plural(k)), self.kind == k).clicked() {
                    self.kind = k.to_string();
                }
            }
            ui.add_space(8.0);
            Field::search("Search items")
                .width(190.0)
                .text(ui, &mut self.filter);
        });
        ui.add_space(14.0);

        // Fill the editor from the latest version once it has loaded.
        if let Some(id) = self.load_latest.clone()
            && let Some(item) = items.iter().find(|i| i.id == id).cloned()
            && let Some(vs) = self.versions_for(model, &id)
        {
            let latest = vs.first().cloned().unwrap_or_default();
            self.editor = Some(Editor {
                id: item.id.clone(),
                kind: item.kind.clone(),
                name: item.name.clone(),
                description: item.description.clone(),
                body: latest.body,
                note: String::new(),
                loaded: latest.version,
            });
            self.load_latest = None;
        }
        let versions = self
            .editor
            .as_ref()
            .filter(|e| !e.id.is_empty())
            .map(|e| e.id.clone())
            .and_then(|id| self.versions_for(model, &id))
            .unwrap_or_default();

        egui::ScrollArea::vertical()
            .id_salt("library_page")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let w = ui.available_width();
                if w >= LIST_W + GAP + 380.0 {
                    let wa = ((w - GAP) * 0.5).max(LIST_W);
                    let wb = w - GAP - wa;
                    let h = ui.available_height();
                    ui.horizontal_top(|ui| {
                        let sp = ui.spacing().item_spacing.x;
                        ui.allocate_ui_with_layout(
                            vec2(wa, h),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_width(wa);
                                self.list_ui(ui, &items);
                            },
                        );
                        ui.add_space(GAP - sp);
                        ui.allocate_ui_with_layout(
                            vec2(wb, h),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_width(wb);
                                self.aside_ui(ui, model, &versions);
                            },
                        );
                    });
                } else {
                    egui::ScrollArea::horizontal()
                        .id_salt("library_list")
                        .show(ui, |ui| self.list_ui(ui, &items));
                    ui.add_space(GAP);
                    self.aside_ui(ui, model, &versions);
                }
            });
        self.confirm_ui(ui.ctx(), model);
    }

    /// The items table: name, type, version, last saved.
    fn list_ui(&mut self, ui: &mut Ui, items: &[LibraryItem]) {
        let pal = theme::palette(ui.ctx());
        let f = self.filter.to_lowercase();
        let rows: Vec<&LibraryItem> = items
            .iter()
            .filter(|i| {
                (self.kind.is_empty() || i.kind == self.kind)
                    && (f.is_empty()
                        || i.name.contains(&f)
                        || i.description.to_lowercase().contains(&f))
            })
            .collect();
        let now = kls_store::now_ms();
        let mut picked = None;
        kit::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if rows.is_empty() {
                egui::Frame::new()
                    .inner_margin(Margin::same(16))
                    .show(ui, |ui| {
                        ui.weak(icons::label(icons::BOOKS, "No items"));
                    });
                return;
            }
            let origins = self.origins.get().and_then(|r| r.ok()).unwrap_or_default();
            TableBuilder::new(ui)
                .id_salt("library_items")
                .striped(false)
                .resizable(true)
                .sense(egui::Sense::click())
                .max_scroll_height(560.0)
                .column(Column::remainder().at_least(160.0).clip(true))
                .column(Column::initial(100.0))
                .column(Column::initial(80.0))
                .column(Column::initial(110.0))
                .column(Column::initial(150.0).clip(true))
                .column(Column::initial(90.0))
                .header(32.0, |mut h| {
                    for t in ["Name", "Type", "Version", "Saved", "Origin", "Pinned"] {
                        h.col(|ui| {
                            kit::rule(ui);
                            kit::th(ui, t);
                        });
                    }
                })
                .body(|body| {
                    body.rows(36.0, rows.len(), |mut row| {
                        let it = rows[row.index()];
                        row.set_selected(self.selected.as_deref() == Some(it.id.as_str()));
                        row.col(|ui| {
                            kit::rule(ui);
                            let r = ui
                                .add(egui::Label::new(RichText::new(&it.name).strong()).truncate());
                            if !it.description.is_empty() {
                                r.on_hover_text(&it.description);
                            }
                        });
                        row.col(|ui| {
                            kit::rule(ui);
                            ui.label(RichText::new(cap(&it.kind)).color(pal.muted));
                        });
                        row.col(|ui| {
                            kit::rule(ui);
                            ui.label(RichText::new(format!("v{}", it.latest_version)).monospace());
                        });
                        row.col(|ui| {
                            kit::rule(ui);
                            ui.label(RichText::new(fmt::ago(now, it.updated_at)).color(pal.muted))
                                .on_hover_text(fmt::when(it.updated_at));
                        });
                        let origin = origins
                            .iter()
                            .find(|(p, _)| p.item_kind != "agent" && p.item_id == it.id);
                        row.col(|ui| {
                            kit::rule(ui);
                            match origin {
                                Some((p, upd)) => {
                                    ui.label(
                                        RichText::new(icons::label(icons::GLOBE, &p.source))
                                            .color(pal.muted),
                                    )
                                    .on_hover_text(format!("{} · {}", p.ecosystem, p.licence));
                                    if upd.as_ref().is_some_and(|u| u.state == "behind") {
                                        kit::chip(
                                            ui,
                                            &icons::label(icons::ARROW_CLOCKWISE, "update"),
                                            pal.amber,
                                        );
                                    }
                                }
                                None => {
                                    ui.label(
                                        RichText::new(icons::label(icons::USER, "local"))
                                            .color(pal.muted),
                                    );
                                }
                            }
                        });
                        row.col(|ui| {
                            kit::rule(ui);
                            if let Some((p, _)) = origin {
                                let pin = if !p.upstream_commit.is_empty() {
                                    p.upstream_commit.chars().take(10).collect::<String>()
                                } else {
                                    p.upstream_version.clone()
                                };
                                ui.label(RichText::new(pin).monospace().color(pal.muted))
                                    .on_hover_text(&p.upstream_sha256);
                            }
                        });
                        if row.response().clicked() {
                            picked = Some(it.id.clone());
                        }
                    });
                });
        });
        if let Some(id) = picked {
            self.selected = Some(id.clone());
            self.load_latest = Some(id);
            self.editor = None;
        }
    }

    /// Path field, Import, Export all and (with an item open) Export, laid
    /// right to left inside the page header.
    fn io_bar(&mut self, ui: &mut egui::Ui, model: &Model) {
        let sel = self
            .editor
            .as_ref()
            .filter(|e| !e.id.is_empty())
            .map(|e| (e.id.clone(), e.name.clone()));
        if let Some((id, name)) = sel
            && kit::ghost_button(ui, &icons::label(icons::EXPORT, "Export"))
                .on_hover_text("Latest version to path")
                .clicked()
        {
            let mut p = PathBuf::from(self.io_path.trim());
            if p.is_dir() || p.extension().is_none() {
                p = p.join(format!("{name}.md"));
            }
            model.act(move |m| async move {
                v::export_library_item(m.core(), &id, &p).await?;
                Ok(Some(Notice::Info(format!("Wrote {}", p.display()))))
            });
        }
        if kit::ghost_button(ui, &icons::label(icons::EXPORT, "Export all"))
            .on_hover_text("<folder>/<kind>/<name>.md")
            .clicked()
        {
            let p = PathBuf::from(self.io_path.trim());
            model.act(move |m| async move {
                let n = v::export_library(m.core(), &p).await?;
                Ok(Some(Notice::Info(format!(
                    "Exported {n} item(s) to {}",
                    p.display()
                ))))
            });
        }
        if kit::ghost_button(ui, &icons::label(icons::DOWNLOAD_SIMPLE, "Import file"))
            .on_hover_text("Read .md file or folder")
            .clicked()
        {
            let p = PathBuf::from(self.io_path.trim());
            model.act(move |m| async move {
                let n = v::import_library(m.core(), &p).await?;
                Ok(Some(Notice::Info(format!("Imported {n} item(s)"))))
            });
        }
        Field::bare("A .md file or a folder")
            .icon(icons::FOLDER)
            .mono()
            .width(260.0)
            .text(ui, &mut self.io_path);
    }

    /// The selected item in a glowing panel, or a placeholder.
    fn aside_ui(&mut self, ui: &mut Ui, model: &Model, versions: &[LibraryVersion]) {
        let pal = theme::palette(ui.ctx());
        kit::glow(ui).inner_margin(Margin::same(16)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if self.editor.is_none() {
                ui.label(
                    RichText::new(icons::label(icons::BOOK_OPEN, "No item selected"))
                        .color(pal.muted),
                );
                return;
            }
            self.editor_ui(ui, model, versions);
            self.install_ui(ui, model);
        });
    }

    /// Send the open item to a host (`hosts::library_dispatch`). A hook or
    /// MCP server needs a second click; a hook with files then opens a
    /// window listing each file and its hash, and only "Confirm files"
    /// records the confirmation and sends it.
    fn install_ui(&mut self, ui: &mut Ui, model: &Model) {
        let Some(e) = self
            .editor
            .as_ref()
            .filter(|e| !e.id.is_empty() && e.loaded > 0)
        else {
            return;
        };
        let (id, kind, name, version) = (e.id.clone(), e.kind.clone(), e.name.clone(), e.loaded);
        let nodes = self.nodes.get().and_then(|r| r.ok()).unwrap_or_default();
        if nodes.is_empty() {
            return;
        }
        let key = (id.clone(), version);
        if kind == "hook" && self.install.files.as_ref().is_none_or(|(k, _)| *k != key) {
            let (item, v) = key.clone();
            let l = Loader::new(model, &["library."], move |core| {
                let item = item.clone();
                async move { core.store().bundle_files(&item, v).await }
            });
            self.install.files = Some((key, l));
        }
        // `None` while a hook's files are not known: it must not be sent as
        // if it had none.
        let files = match kind.as_str() {
            "hook" => self
                .install
                .files
                .as_ref()
                .and_then(|(_, l)| l.get())
                .and_then(|r| r.ok()),
            _ => Some(Vec::new()),
        };
        let pal = theme::palette(ui.ctx());
        ui.add_space(14.0);
        let nodes: Vec<(String, String)> = nodes.into_iter().map(|n| (n.id, n.name)).collect();
        let mut send = false;
        let say = match &files {
            None => "Reading its files".to_string(),
            Some(f) if !f.is_empty() => format!("{} to check first", n_files(f.len())),
            _ => String::new(),
        };
        if Field::new("Install on")
            .hint("Choose a node")
            .help(say)
            .select(ui, &mut self.install.node, &nodes)
            .changed()
        {
            self.install.step = 0;
            self.install.checked = false;
        }
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            let chosen = nodes.iter().any(|(id, _)| *id == self.install.node);
            let label = match self.install.step {
                1 => icons::label(icons::WARNING, "Install (runs code)"),
                _ => icons::label(icons::DOWNLOAD_SIMPLE, "Install"),
            };
            if dialog::plain_button(ui, &label, chosen && files.is_some()).clicked() {
                let n = files.as_ref().map_or(0, Vec::len);
                match install_next(&kind, n, self.install.step) {
                    Some(s) => {
                        self.install.step = s;
                        self.install.checked = false;
                    }
                    None => send = true,
                }
            }
            if self.install.step > 0 {
                if dialog::plain_button(ui, "Cancel", true).clicked() {
                    self.install.step = 0;
                }
                ui.label(RichText::new("It runs code on the node").color(pal.muted));
            }
        });
        let files = files.unwrap_or_default();
        if self.install.step == 2 {
            match files_dialog(
                ui.ctx(),
                (&name, version),
                &files,
                &nodes,
                &mut self.install.node,
                &mut self.install.checked,
            ) {
                Some(true) => send = true,
                Some(false) => self.install.step = 0,
                None => {}
            }
        }
        if !send {
            return;
        }
        self.install.step = 0;
        send_ref(
            model,
            &self.install.node,
            &kind,
            install_ref(&kind, &id, &name, version),
            kind == "hook" && !files.is_empty(),
            kls_core::hosts::Origin::fleet("library"),
        );
    }

    fn editor_ui(&mut self, ui: &mut egui::Ui, model: &Model, versions: &[LibraryVersion]) {
        let pal = theme::palette(ui.ctx());
        let Some(e) = &mut self.editor else {
            return;
        };
        let mut delete = None;
        let mut restore: Option<LibraryVersion> = None;
        let ver = if e.id.is_empty() {
            "new".to_string()
        } else {
            format!("v{}", e.loaded)
        };
        ui.label(kit::caps(&format!("{} · {ver}", e.kind), pal.gold_text));
        self.discover.origin_chip(ui, &e.kind, &e.id);
        ui.add_space(2.0);
        ui.label(
            RichText::new(if e.name.is_empty() {
                "Untitled"
            } else {
                &e.name
            })
            .size(20.0)
            .strong(),
        );
        ui.add_space(8.0);
        // The item's own id keeps one item's undo history out of another's.
        let salt = e.id.clone();
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = field::GAP;
            let kinds = LIBRARY_KINDS.map(|k| (k, kind_one(k)));
            field::row(ui, 180.0, 2, |ui, i| {
                if i == 0 {
                    let other = cap(&e.kind);
                    Field::new("Kind")
                        .fallback(other)
                        .select(ui, &mut e.kind, &kinds);
                } else {
                    Field::new("Name")
                        .salt(&salt)
                        .mono()
                        .hint("review-pr")
                        .error(name_error(&e.name))
                        .text(ui, &mut e.name);
                }
            });
            Field::new("Description")
                .salt(&salt)
                .optional()
                .text(ui, &mut e.description);
            Field::new("Text")
                .salt(&salt)
                .mono()
                .area(ui, &mut e.body, 16);
        });
        if e.kind == "hook" {
            self.discover.bundle_ui(ui, model, &e.id, e.loaded);
        }
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(icons::label(icons::CLOCK, "Versions"))
                    .size(12.0)
                    .color(pal.muted),
            );
            if versions.is_empty() {
                ui.label(RichText::new("Unsaved").size(12.0).color(pal.muted));
            }
            for ver in versions {
                let cur = ver.version == e.loaded;
                let text = if cur {
                    format!("v{} (current)", ver.version)
                } else {
                    format!("v{}", ver.version)
                };
                let r = if cur {
                    kit::chip_filled(ui, &text)
                } else {
                    kit::chip(ui, &text, pal.text)
                };
                let mut hover = fmt::when(ver.created_at);
                if !ver.note.is_empty() {
                    hover.push_str(&format!(" · {}", ver.note));
                }
                if ui
                    .interact(r.rect, r.id.with("ver"), egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(hover)
                    .clicked()
                {
                    restore = Some(ver.clone());
                }
            }
        });
        if let Some(ver) = restore {
            e.body = ver.body;
            e.loaded = ver.version;
            e.note = format!("restored from v{}", ver.version);
        }
        ui.add_space(14.0);
        Field::new("Version note")
            .salt(&e.id)
            .optional()
            .text(ui, &mut e.note);
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            let valid = v::valid_name(e.name.trim());
            let save = icons::label(icons::FLOPPY_DISK, "Save");
            if dialog::go_button(ui, &save, valid).clicked() {
                let (id, kind, name, desc, body, note) = (
                    e.id.clone(),
                    e.kind.clone(),
                    e.name.trim().to_string(),
                    e.description.clone(),
                    e.body.clone(),
                    e.note.clone(),
                );
                model.act(move |m| async move {
                    let (_, ver) =
                        v::save_library(m.core(), &id, &kind, &name, &desc, &body, &note).await?;
                    Ok(Some(Notice::Info(format!("Saved {name} v{ver}"))))
                });
                e.note.clear();
                if e.id.is_empty() {
                    // Reopen by name once the list reloads.
                    self.pending_name = Some((e.kind.clone(), e.name.trim().to_string()));
                }
            }
            ui.spacing_mut().interact_size.y = field::HEIGHT;
            if !e.id.is_empty()
                && kit::danger_button(ui, &icons::label(icons::TRASH, "Delete")).clicked()
            {
                delete = Some((e.id.clone(), e.name.clone()));
            }
        });
        if delete.is_some() {
            self.confirm_delete = delete;
        }
    }

    fn confirm_ui(&mut self, ctx: &egui::Context, model: &Model) {
        let Some((id, name)) = self.confirm_delete.clone() else {
            return;
        };
        let title = format!("Delete {name}?");
        let act = dialog::confirm(
            ctx,
            "lib_delete",
            icons::TRASH,
            &title,
            "Delete item",
            |ui| {
                ui.label("Every version of it is removed from the library.");
            },
        );
        match act {
            Act::Go => {
                model.act(move |m| async move {
                    v::delete_library(m.core(), &id).await?;
                    Ok(None)
                });
                self.editor = None;
                self.selected = None;
                self.confirm_delete = None;
            }
            Act::Close => self.confirm_delete = None,
            _ => {}
        }
    }
}

/// What is wrong with a library name; a blank one is not said until saving
/// is tried.
pub(crate) fn name_error(name: &str) -> &'static str {
    let n = name.trim();
    if n.is_empty() || v::valid_name(n) {
        ""
    } else if n.len() > 64 {
        "Use at most 64 characters."
    } else {
        "Use lower case letters, digits and - _ : . only."
    }
}

/// One library kind, as a choice ("MCP server").
fn kind_one(kind: &str) -> String {
    match kind {
        "mcp" => "MCP server".into(),
        k => cap(k),
    }
}

/// The filter label for a library kind ("Processes", "MCP servers").
fn kind_plural(kind: &str) -> String {
    match kind {
        "process" => "Processes".into(),
        "mcp" => "MCP servers".into(),
        k => format!("{}s", cap(k)),
    }
}

fn cap(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

fn default_dir() -> String {
    std::env::var("HOME")
        .map(|h| format!("{h}/keleustes-library"))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::{FilesStep, files_say, files_step, install_next, install_ref, name_error};

    #[test]
    fn an_install_names_the_version_it_was_given() {
        let r = install_ref("hook", "i1", "format-on-save", 3);
        assert_eq!(
            (r.kind.as_str(), r.id.as_str(), r.name.as_str(), r.version),
            ("hook", "i1", "format-on-save", 3)
        );
        assert!(r.sha256.is_empty());
        let agent = install_ref(kls_core::vault::AGENT_KIND, "a", "builder", 1);
        assert_eq!(agent.kind, "profile");
    }

    #[test]
    fn the_files_window_says_where_they_go() {
        assert_eq!(
            files_say(2, "gpu-01", false),
            "These files run code on gpu-01"
        );
        assert_eq!(
            files_say(1, "gpu-01", false),
            "This file runs code on gpu-01"
        );
        assert_eq!(files_say(2, "gpu-01", true), "Writes 2 files on gpu-01");
        assert_eq!(files_say(1, "gpu-01", true), "Writes 1 file on gpu-01");
    }

    #[test]
    fn names_are_checked_in_words() {
        assert_eq!(name_error(""), "");
        assert_eq!(name_error("review-pr"), "");
        assert!(name_error("Review PR").contains("lower case"));
        assert!(name_error(&"a".repeat(65)).contains("64"));
    }

    /// The Host and Fleet hook windows (P5 item 1): nothing is sent while the
    /// file list loads or the person has not answered; a hook with files is
    /// sent only after "Confirm files" (which records the confirmation), and
    /// one with none is sent at once without it.
    #[test]
    fn host_and_fleet_hook_files_wait_for_confirm_files() {
        assert_eq!(files_step(None, None), FilesStep::Waiting);
        assert_eq!(files_step(None, Some(true)), FilesStep::Waiting);
        assert_eq!(files_step(Some(2), None), FilesStep::Waiting);
        assert_eq!(
            files_step(Some(2), Some(true)),
            FilesStep::Send { confirm: true }
        );
        assert_eq!(files_step(Some(2), Some(false)), FilesStep::Cancel);
        assert_eq!(
            files_step(Some(0), None),
            FilesStep::Send { confirm: false }
        );
    }

    /// A hook with files installs only after the second confirmation: the
    /// first click arms, the second opens the files window, and only its
    /// "Confirm files" sends. Without files a hook or MCP server needs two
    /// clicks; a prompt one.
    #[test]
    fn a_hook_with_files_needs_the_second_confirmation() {
        assert_eq!(install_next("hook", 2, 0), Some(1));
        assert_eq!(install_next("hook", 2, 1), Some(2));
        assert_eq!(install_next("hook", 2, 2), None);
        assert_eq!(install_next("hook", 0, 0), Some(1));
        assert_eq!(install_next("hook", 0, 1), None);
        assert_eq!(install_next("mcp", 0, 0), Some(1));
        assert_eq!(install_next("mcp", 0, 1), None);
        assert_eq!(install_next("prompt", 0, 0), None);
    }
}
