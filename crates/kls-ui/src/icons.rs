//! Phosphor icons (regular), embedded as a font. MIT licensed; see
//! `assets/Phosphor-LICENSE`. Use as text: `icons::label(icons::CHECK, "Save")`.

pub(crate) static FONT: &[u8] = include_bytes!("../assets/Phosphor.ttf");
/// Geist and Geist Mono (variable weight), SIL Open Font License; see
/// `assets/Geist-LICENSE`.
static SANS: &[u8] = include_bytes!("../assets/Geist.ttf");
static MONO: &[u8] = include_bytes!("../assets/GeistMono.ttf");

pub const GAUGE: &str = "\u{e628}";
pub const PULSE: &str = "\u{e000}";
pub const KANBAN: &str = "\u{eb54}";
pub const SEAL_CHECK: &str = "\u{e606}";
pub const USERS_THREE: &str = "\u{e68e}";
pub const TERMINAL_WINDOW: &str = "\u{eae8}";
pub const FLOW_ARROW: &str = "\u{e6ec}";
pub const STACK: &str = "\u{e466}";
pub const PLAY_CIRCLE: &str = "\u{e3d2}";
pub const GIT_BRANCH: &str = "\u{e278}";
pub const GIT_MERGE: &str = "\u{e280}";
pub const CHART_BAR: &str = "\u{e150}";
pub const WALLET: &str = "\u{e68a}";
pub const SHIELD_CHECK: &str = "\u{e40c}";
pub const SCROLL: &str = "\u{eb7a}";
pub const BRAIN: &str = "\u{e74e}";
pub const BOOKS: &str = "\u{e758}";
pub const HARD_DRIVES: &str = "\u{e2a0}";
pub const GEAR_SIX: &str = "\u{e272}";
pub const SUN: &str = "\u{e472}";
pub const MOON: &str = "\u{e330}";
pub const PLUS: &str = "\u{e3d4}";
pub const CHECK: &str = "\u{e182}";
pub const X: &str = "\u{e4f6}";
pub const PAUSE: &str = "\u{e39e}";
pub const PLAY: &str = "\u{e3d0}";
pub const STOP: &str = "\u{e46c}";
pub const ARROW_CLOCKWISE: &str = "\u{e036}";
pub const DOWNLOAD_SIMPLE: &str = "\u{e20c}";
pub const UPLOAD_SIMPLE: &str = "\u{e4c0}";
pub const KEY: &str = "\u{e2d6}";
pub const TRASH: &str = "\u{e4a6}";
pub const PENCIL_SIMPLE: &str = "\u{e3b4}";
pub const COPY: &str = "\u{e1ca}";
pub const FUNNEL: &str = "\u{e266}";
pub const MAGNIFYING_GLASS: &str = "\u{e30c}";
pub const WARNING: &str = "\u{e4e0}";
pub const LOCK_SIMPLE: &str = "\u{e308}";
pub const ROBOT: &str = "\u{e762}";
pub const LIGHTNING: &str = "\u{e2de}";
pub const CLOCK: &str = "\u{e19a}";
pub const GIT_PULL_REQUEST: &str = "\u{e282}";
pub const CHAT_CIRCLE_DOTS: &str = "\u{e16c}";
pub const PLUGS_CONNECTED: &str = "\u{eb5a}";
pub const POWER: &str = "\u{e3da}";
pub const PROHIBIT: &str = "\u{e3de}";
pub const EXPORT: &str = "\u{eaf0}";
pub const LIST_CHECKS: &str = "\u{eadc}";
pub const QUESTION: &str = "\u{e3e8}";
pub const EYE: &str = "\u{e220}";
pub const TAG: &str = "\u{e478}";
pub const CPU: &str = "\u{e610}";
pub const GITHUB_LOGO: &str = "\u{e576}";
pub const CALENDAR: &str = "\u{e108}";
pub const ARROWS_CLOCKWISE: &str = "\u{e094}";
pub const CHECKS: &str = "\u{e53a}";
pub const FINGERPRINT: &str = "\u{e23e}";
pub const BELL: &str = "\u{e0ce}";
pub const BELL_SLASH: &str = "\u{e0d4}";
pub const ARROW_SQUARE_OUT: &str = "\u{e5de}";
pub const DOTS_THREE: &str = "\u{e1fe}";
pub const CARET_RIGHT: &str = "\u{e13a}";
pub const HAND_PALM: &str = "\u{e57e}";
pub const CIRCLE: &str = "\u{e18a}";
pub const BROADCAST: &str = "\u{e0f2}";
pub const TREE_STRUCTURE: &str = "\u{e67c}";
pub const ARCHIVE: &str = "\u{e00c}";
pub const ARROW_COUNTER_CLOCKWISE: &str = "\u{e038}";
pub const ARROW_LEFT: &str = "\u{e058}";
pub const ARROW_RIGHT: &str = "\u{e06c}";
pub const ARROW_U_UP_LEFT: &str = "\u{e08a}";
pub const BOOK_OPEN: &str = "\u{e0e6}";
pub const CARET_DOWN: &str = "\u{e136}";
pub const CHART_LINE: &str = "\u{e154}";
pub const CHAT_TEXT: &str = "\u{e17a}";
pub const CHECK_CIRCLE: &str = "\u{e184}";
pub const CIRCLE_NOTCH: &str = "\u{eb44}";
pub const CLIPBOARD_TEXT: &str = "\u{e198}";
pub const CODE: &str = "\u{e1bc}";
pub const COINS: &str = "\u{e78e}";
pub const CURRENCY_DOLLAR: &str = "\u{e550}";
pub const DATABASE: &str = "\u{e1de}";
pub const DOT_OUTLINE: &str = "\u{ece0}";
pub const EYE_SLASH: &str = "\u{e224}";
pub const FILE_TEXT: &str = "\u{e23a}";
pub const FLAG: &str = "\u{e244}";
pub const FLOPPY_DISK: &str = "\u{e248}";
pub const FOLDER: &str = "\u{e24a}";
pub const GIT_COMMIT: &str = "\u{e27a}";
pub const GIT_DIFF: &str = "\u{e27c}";
pub const HAND: &str = "\u{e298}";
pub const HASH: &str = "\u{e2a2}";
pub const HOURGLASS: &str = "\u{e2b2}";
pub const INFO: &str = "\u{e2ce}";
pub const LINK: &str = "\u{e2e2}";
pub const LIST: &str = "\u{e2f0}";
pub const MINUS: &str = "\u{e32a}";
pub const NOTE: &str = "\u{e348}";
pub const PAPER_PLANE_TILT: &str = "\u{e398}";
pub const PAUSE_CIRCLE: &str = "\u{e3a0}";
pub const PERCENT: &str = "\u{e3b6}";
pub const PLUG: &str = "\u{e946}";
pub const PLUS_CIRCLE: &str = "\u{e3d6}";
pub const RECORD: &str = "\u{e3ee}";
pub const ROCKET: &str = "\u{e3fc}";
pub const SEAL_WARNING: &str = "\u{e60c}";
pub const SHIELD_WARNING: &str = "\u{e412}";
pub const SLIDERS: &str = "\u{e432}";
pub const SPARKLE: &str = "\u{e6a2}";
pub const STOP_CIRCLE: &str = "\u{e46e}";
pub const TARGET: &str = "\u{e47c}";
pub const TERMINAL: &str = "\u{e47e}";
pub const TIMER: &str = "\u{e492}";
pub const GITLAB_LOGO: &str = "\u{e694}";
pub const BUILDINGS: &str = "\u{e102}";
pub const COFFEE: &str = "\u{e1c2}";
pub const GIT_FORK: &str = "\u{e27e}";
pub const MOUNTAINS: &str = "\u{e7ae}";
pub const DEVICE_MOBILE: &str = "\u{e1e0}";
pub const TRAY: &str = "\u{e4aa}";
pub const TREND_UP: &str = "\u{e4ae}";
pub const USER: &str = "\u{e4c2}";
pub const USER_PLUS: &str = "\u{e4d0}";
pub const WARNING_CIRCLE: &str = "\u{e4e2}";
pub const WARNING_OCTAGON: &str = "\u{e4e4}";
pub const WRENCH: &str = "\u{e5d4}";
pub const X_CIRCLE: &str = "\u{e4f8}";
pub const ARROW_DOWN: &str = "\u{e03e}";
pub const ARROW_UP: &str = "\u{e08e}";
pub const USERS: &str = "\u{e4d6}";
pub const GLOBE: &str = "\u{e288}";
pub const PACKAGE: &str = "\u{e390}";
pub const STETHOSCOPE: &str = "\u{e7ea}";
pub const FOLDER_SIMPLE: &str = "\u{e25a}";
pub const FOLDER_PLUS: &str = "\u{e258}";
pub const CLOUD_ARROW_DOWN: &str = "\u{e1ac}";
/// The bundled Phosphor has no radar glyph; crosshair stands in.
pub const RADAR: &str = "\u{e1d6}";

/// Puts Geist first in both text families, with egui's own fonts behind it
/// for what it lacks, and adds the icon font as the last fallback, so icon
/// codepoints render inline with any label.
pub fn install(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    for (name, data, family) in [
        ("geist", SANS, egui::FontFamily::Proportional),
        ("geist-mono", MONO, egui::FontFamily::Monospace),
    ] {
        let mut font = egui::FontData::from_static(data);
        // The file's own default may be its thinnest weight.
        font.tweak.coords = egui::epaint::text::VariationCoords::new([("wght", 400.0)]);
        fonts
            .font_data
            .insert(name.into(), std::sync::Arc::new(font));
        fonts
            .families
            .entry(family)
            .or_default()
            .insert(0, name.into());
    }
    fonts.font_data.insert(
        "phosphor".into(),
        std::sync::Arc::new(egui::FontData::from_static(FONT)),
    );
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .push("phosphor".into());
    }
    ctx.set_fonts(fonts);
}

/// "icon  label" for buttons, tabs and headings.
pub fn label(icon: &str, text: &str) -> String {
    format!("{icon}  {text}")
}
