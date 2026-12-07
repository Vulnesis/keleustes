//! Every form field and a dialog, to check by eye.
//!
//! `cargo run -p kls-ui --example fields` opens it.
//! `… -- --light --dialog --shot out.png` saves a picture and quits.

use eframe::egui;
use kls_ui::kit::dialog::{Act, Dialog, Foot};
use kls_ui::kit::field::{self, Field, Limit, Num, Sep};
use kls_ui::{icons, kit, theme};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

struct Gallery {
    shot: Option<String>,
    saved: Arc<AtomicBool>,
    frame: u32,
    dialog: bool,
    name: String,
    dir: String,
    key: String,
    query: String,
    effort: String,
    node: String,
    model: String,
    guard: Option<bool>,
    cost: String,
    finalize: String,
    lease: String,
    paths: Vec<String>,
    lists: Vec<String>,
    commit: bool,
    protect: bool,
    read: bool,
    brief: String,
    prefix: String,
    runs: String,
    listen: String,
    quiet: String,
    state: String,
    source: String,
}

impl Default for Gallery {
    fn default() -> Self {
        let s = String::from;
        Self {
            shot: None,
            saved: Arc::default(),
            frame: 0,
            dialog: false,
            name: s("nightly triage"),
            dir: s("~/src/api"),
            key: s("sample-value"),
            query: String::new(),
            effort: s("medium"),
            node: s("any"),
            model: String::new(),
            guard: None,
            cost: s("5"),
            finalize: s("85"),
            lease: s("30"),
            paths: vec![s("src/**"), s("proto/**")],
            lists: vec![s("backlog")],
            commit: true,
            protect: false,
            read: true,
            brief: String::new(),
            prefix: s("agent/K-"),
            runs: s("90"),
            listen: s("0.0.0.0:7443"),
            quiet: String::new(),
            state: s("live"),
            source: String::new(),
        }
    }
}

fn card(ui: &mut egui::Ui, title: &str, note: &str, add: impl FnOnce(&mut egui::Ui)) {
    let p = theme::palette(ui.ctx());
    kit::card(ui).inner_margin(20).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.label(field::weight(title, 600.0).size(15.0));
        ui.label(egui::RichText::new(note).size(12.5).color(p.muted));
        ui.add_space(14.0);
        ui.spacing_mut().item_spacing.y = field::GAP;
        add(ui);
    });
}

impl Gallery {
    fn cell(&mut self, ui: &mut egui::Ui, i: usize) {
        match i {
            0 => card(ui, "Typing", "Replaces plain text boxes", |ui| {
                Field::new("Name").text(ui, &mut self.name);
                Field::new("Directory")
                    .mono()
                    .icon(icons::FOLDER)
                    .help("Paths, ids and globs use mono.")
                    .text(ui, &mut self.dir);
                Field::new("API key")
                    .help("Sealed when saved. It cannot be read back.")
                    .secret(ui, &mut self.key);
                Field::search("Search sessions").text(ui, &mut self.query);
            }),
            1 => card(
                ui,
                "Choosing",
                "Replaces dropdowns and radio buttons",
                |ui| {
                    Field::new("Effort")
                        .help("Up to four short choices: show them all.")
                        .segments(
                            ui,
                            &mut self.effort,
                            &[("low", "Low"), ("medium", "Medium"), ("high", "High")],
                        );
                    Field::new("Node")
                        .help("Five or more, or names that change: a dropdown.")
                        .select(
                            ui,
                            &mut self.node,
                            &[("any", "Any online node"), ("a", "build-box")],
                        );
                    Field::new("Model").mono().hint("provider/model").suggest(
                        ui,
                        &mut self.model,
                        &["anthropic/model", "ollama/model"],
                    );
                    Field::new("Guard").tri(ui, &mut self.guard);
                },
            ),
            2 => card(ui, "Numbers", "Replaces sliders and bare text", |ui| {
                Field::new("Cost per card").number(
                    ui,
                    &mut self.cost,
                    Num::decimal(0.0, 10_000.0).unit("USD"),
                );
                Field::new("Finalize at").number(
                    ui,
                    &mut self.finalize,
                    Num::whole(1, 100).step(5.0).unit("% of budget"),
                );
                Field::new("Lease").number(
                    ui,
                    &mut self.lease,
                    Num::whole(1, 1440).step(5.0).unit("minutes"),
                );
            }),
            3 => card(ui, "Lists", "Replaces comma separated text", |ui| {
                Field::new("Changed paths")
                    .help("Enter or a comma adds one. Pasted lists are split.")
                    .tags(ui, &mut self.paths, Sep::Comma);
                Field::new("Claims from").choices(
                    ui,
                    &mut self.lists,
                    &[
                        ("backlog", "Backlog"),
                        ("doing", "Doing"),
                        ("review", "Review"),
                        ("done", "Done"),
                    ],
                );
            }),
            4 => card(ui, "On and off", "Replaces most checkboxes", |ui| {
                Field::new("Commit after each task")
                    .help("A switch is a setting.")
                    .switch(ui, &mut self.commit);
                Field::new("Never push to protected branches")
                    .help("The line under it says what happens.")
                    .switch(ui, &mut self.protect);
                Field::new("I have read the 3 files this hook installs").check(ui, &mut self.read);
            }),
            _ => card(ui, "Long text", "Replaces multi-line boxes", |ui| {
                Field::new("Brief")
                    .hint("What should the agent do?")
                    .limit(Limit::Bytes(16 * 1024))
                    .area_with(ui, &mut self.brief, 5, |ui, _| {
                        kit::ghost_button(ui, "Attach");
                    });
            }),
        }
    }

    fn states(&mut self, ui: &mut egui::Ui) {
        card(
            ui,
            "States",
            "Every state has words as well as a colour",
            |ui| {
                field::row(ui, 270.0, 6, |ui, i| {
                    match i {
                        0 => {
                            let f = Field::new("Branch prefix").mono();
                            let dirty = self.prefix != "belai/K-";
                            if f.changed(dirty).text(ui, &mut self.prefix).undo {
                                self.prefix = "belai/K-".into();
                            }
                        }
                        1 => {
                            Field::new("Max concurrent runs").number(
                                ui,
                                &mut self.runs,
                                Num::whole(1, 64),
                            );
                        }
                        2 => {
                            Field::new("Listen address")
                                .mono()
                                .mark("Needs a restart")
                                .text(ui, &mut self.listen);
                        }
                        3 => {
                            Field::new("Provider")
                                .fallback("None available")
                                .disabled("build-box has no provider key. Add one in Vault.")
                                .select(ui, &mut String::new(), &[("x", "x")]);
                        }
                        4 => {
                            Field::new("Database")
                                .mono()
                                .help("Read only: plain text, no frame.")
                                .read_only(ui, "~/data/keleustes.db");
                        }
                        _ => {
                            Field::new("Quiet hours")
                                .optional()
                                .hint("daily 22:00-07:00")
                                .help("Empty fields show an example, not an instruction.")
                                .text(ui, &mut self.quiet);
                        }
                    };
                });
                ui.horizontal(|ui| {
                    Field::new("State").filter(
                        ui,
                        &mut self.state,
                        &"",
                        &[("", "Any"), ("live", "Live"), ("ended", "Ended")],
                    );
                    Field::new("Source").filter(ui, &mut self.source, &"", &[("", "Any")]);
                });
            },
        );
    }

    fn window(&mut self, ctx: &egui::Context) {
        let ok = !self.name.trim().is_empty();
        let say = if ok {
            format!("{} starts on the next free node.", self.name)
        } else {
            "Give it a name.".into()
        };
        let act = Dialog::new("gallery", icons::PLUS, "New schedule").show(ctx, |d| {
            let first = d.opened;
            d.body(|ui| {
                Field::new("Name").focus(first).text(ui, &mut self.name);
                field::row(ui, 200.0, 2, |ui, i| match i {
                    0 => {
                        Field::new("Node").select(ui, &mut self.node, &[("any", "Any")]);
                    }
                    _ => {
                        Field::new("Lease").number(
                            ui,
                            &mut self.lease,
                            Num::whole(1, 1440).unit("minutes"),
                        );
                    }
                });
                Field::new("Commit after each task").switch(ui, &mut self.commit);
            });
            d.foot(Foot::new("Create").icon(icons::CHECK).say(say).ready(ok))
        });
        if matches!(act, Act::Close | Act::Go) {
            self.dialog = false;
        }
    }
}

impl eframe::App for Gallery {
    fn ui(&mut self, root: &mut egui::Ui, _: &mut eframe::Frame) {
        let ctx = root.ctx().clone();
        let p = theme::palette(&ctx);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.bg).inner_margin(28))
            .show(root, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.label(field::weight("Fields", 600.0).size(28.0));
                    ui.add_space(12.0);
                    kit::Grid::new(360.0)
                        .gap(20.0)
                        .show(ui, 6, |ui, i, _| self.cell(ui, i));
                    ui.add_space(20.0);
                    self.states(ui);
                    if kit::ghost_button(ui, "Open a dialog").clicked() {
                        self.dialog = true;
                    }
                });
            });
        if self.dialog {
            self.window(&ctx);
        }
        self.frame += 1;
        if let Some(path) = self.shot.clone() {
            // A few frames for the layout to settle.
            if self.frame == 8 {
                let saved = self.saved.clone();
                ctx.request_screenshot(move |img| {
                    save(&path, &img);
                    saved.store(true, Ordering::SeqCst);
                });
            }
            if self.saved.load(Ordering::SeqCst) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ctx.request_repaint();
        }
    }
}

fn save(path: &str, img: &egui::ColorImage) {
    let file = std::fs::File::create(path).expect("create the picture");
    let mut e = png::Encoder::new(file, img.size[0] as u32, img.size[1] as u32);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    let bytes: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
    e.write_header()
        .and_then(|mut w| w.write_image_data(&bytes))
        .expect("write the picture");
}

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().collect();
    let has = |f: &str| args.iter().any(|a| a == f);
    let shot = args
        .iter()
        .position(|a| a == "--shot")
        .and_then(|i| args.get(i + 1).cloned());
    let mode = if has("--light") {
        theme::Mode::Light
    } else {
        theme::Mode::Dark
    };
    let dialog = has("--dialog");
    let width = if has("--narrow") { 460.0 } else { 1360.0 };
    eframe::run_native(
        "Fields",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default().with_inner_size([width, 1250.0]),
            ..Default::default()
        },
        Box::new(move |cc| {
            icons::install(&cc.egui_ctx);
            theme::apply(&cc.egui_ctx, mode);
            Ok(Box::new(Gallery {
                shot,
                dialog,
                ..Default::default()
            }))
        }),
    )
}
