//! One screen of the app over an empty temporary database, to check by eye.
//! Nothing listens, no tray opens, and your own data is not read.
//!
//! `cargo run -p kls-ui --example screens -- budgets` opens it. Steps replay
//! input before a picture is taken:
//! `… -- budgets --light --size 1440x950 --do click:1300,60 --do type:Monthly --shot out.png`
//! `--data <dir>` keeps the database, so a later run can start from it.

use eframe::egui::{self, Event, Key, Modifiers, PointerButton, pos2};
use kls_ui::{App, Model, Screen, theme};
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// Frames to wait for loaders and layout between steps.
const SETTLE: u32 = 25;

struct Preview {
    app: App,
    steps: Vec<String>,
    shot: Option<String>,
    frame: u32,
    asked: bool,
    saved: Arc<AtomicBool>,
}

fn events(step: &str, part: u32) -> Vec<Event> {
    let (verb, arg) = step.split_once(':').unwrap_or((step, ""));
    let xy = || {
        let (x, y) = arg.split_once(',').expect("x,y");
        pos2(x.parse().expect("x"), y.parse().expect("y"))
    };
    match (verb, part) {
        ("click" | "move" | "scroll", 0) if arg.contains(',') => vec![Event::PointerMoved(xy())],
        ("click", 1 | 2) => vec![Event::PointerButton {
            pos: xy(),
            button: PointerButton::Primary,
            pressed: part == 1,
            modifiers: Modifiers::NONE,
        }],
        ("scroll", 1) => vec![Event::MouseWheel {
            unit: egui::MouseWheelUnit::Page,
            delta: egui::vec2(0.0, -0.8),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: Modifiers::NONE,
        }],
        ("type", 0) => vec![Event::Text(arg.into())],
        ("key", 0) => vec![Event::Key {
            key: Key::from_name(arg).expect("a key name"),
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
        _ => vec![],
    }
}

impl eframe::App for Preview {
    fn raw_input_hook(&mut self, _: &egui::Context, raw: &mut egui::RawInput) {
        // A picture is taken without a focused window; fields still show
        // their cursor and focus ring.
        raw.focused = true;
        let (n, part) = (self.frame / SETTLE, self.frame % SETTLE);
        if let Some(step) = n.checked_sub(1).and_then(|i| self.steps.get(i as usize)) {
            raw.events.extend(events(step, part));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.app.ui(ui, frame);
        let ctx = ui.ctx().clone();
        self.frame += 1;
        let Some(path) = self.shot.clone() else {
            return;
        };
        if !self.asked && self.frame >= SETTLE * (self.steps.len() as u32 + 2) {
            self.asked = true;
            let saved = self.saved.clone();
            ctx.request_screenshot(move |img| {
                save(&path, &img);
                saved.store(true, Ordering::SeqCst);
            });
        }
        if self.saved.load(Ordering::SeqCst) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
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

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let all = |flag: &str| -> Vec<String> {
        args.windows(2)
            .filter(|w| w[0] == flag)
            .map(|w| w[1].clone())
            .collect()
    };
    let one = |flag: &str| all(flag).pop();
    let name = args.first().cloned().unwrap_or_default().to_lowercase();
    let screen = Screen::ALL
        .into_iter()
        .chain([Screen::Routing])
        .find(|s| format!("{s:?}").to_lowercase() == name)
        .ok_or_else(|| anyhow::anyhow!("name a screen: {:?}", Screen::ALL))?;
    let light = args.iter().any(|a| a == "--light");
    let size = one("--size").unwrap_or_else(|| "1440x950".into());
    let (w, h) = size.split_once('x').expect("WxH");
    let size = [w.parse::<f32>()?, h.parse::<f32>()?];

    let temp = tempfile::tempdir()?;
    let data = one("--data").map_or_else(|| temp.path().to_path_buf(), PathBuf::from);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let hub = rt.block_on(async {
        let core = kls_core::Core::open(&data, None).await?;
        let mode = if light { "light" } else { "dark" };
        core.store().set_setting(theme::SETTING, mode).await?;
        kls_node::hub(core).await
    })?;
    let handle = rt.handle().clone();
    let (steps, shot, focus) = (all("--do"), one("--shot"), one("--focus"));
    eframe::run_native(
        "Keleustes preview",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default().with_inner_size(size),
            ..Default::default()
        },
        Box::new(move |cc| {
            let model = Model::new(hub, handle, cc.egui_ctx.clone());
            model.go(screen, focus);
            Ok(Box::new(Preview {
                app: App::new(model),
                steps,
                shot,
                frame: 0,
                asked: false,
                saved: Arc::default(),
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("window: {e}"))
}
