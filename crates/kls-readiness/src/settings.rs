//! Readiness settings (the `settings` table), with their defaults.

use kls_core::Core;
use std::collections::HashMap;
use std::time::Duration;

pub const ON_STARTUP: &str = "readiness.on_startup";
/// JSON array or comma/newline-separated list of roots ("~", "~/src").
pub const ROOTS: &str = "readiness.roots";
pub const EXCLUDES: &str = "readiness.excludes";
pub const MAX_DEPTH: &str = "readiness.max_depth";
pub const COMMIT_WINDOW: &str = "readiness.commit_window";
/// Minutes between scans.
pub const INTERVAL: &str = "readiness.interval_min";
/// Seconds the walk may take.
pub const BUDGET: &str = "readiness.budget_s";
/// Days without a report before a machine counts as stale.
pub const STALE_AFTER: &str = "readiness.stale_after_days";
/// Desktop notice when a run finds new actions.
pub const NOTIFY: &str = "notify.readiness";
/// Existing setting: the SLSA build level to aim for.
pub const SLSA_MIN: &str = "security.slsa_min";

const KEYS: [&str; 10] = [
    ON_STARTUP,
    ROOTS,
    EXCLUDES,
    MAX_DEPTH,
    COMMIT_WINDOW,
    INTERVAL,
    BUDGET,
    STALE_AFTER,
    NOTIFY,
    SLSA_MIN,
];

/// Adds the Readiness section to the settings document and screen (once
/// per process).
pub fn register() {
    use kls_core::audit::config::{Field, Kind, register_extra};
    register_extra(
        "readiness",
        "Readiness",
        "What each machine needs before the factory can work there: forge sign-in, the tools CI names, author identity, commit signing and SLSA. Scanned at start and on an interval.",
        vec![
            Field::new(ON_STARTUP, "Scan at start", Kind::Bool, "true"),
            Field::new(ROOTS, "Folders to scan", Kind::StrList, "~")
                .help("Where to look for git repositories. ~ is the home folder."),
            Field::new(EXCLUDES, "Folders to skip", Kind::StrList, "").help(
                "Folder names or paths left out of the scan, besides build output and caches.",
            ),
            Field::new(MAX_DEPTH, "Folder depth", Kind::Int, "6")
                .unit("levels")
                .range(1.0, 32.0),
            Field::new(COMMIT_WINDOW, "Recent commits checked", Kind::Int, "20")
                .unit("commits")
                .step(5.0)
                .range(0.0, 1000.0),
            Field::new(INTERVAL, "Time between scans", Kind::Int, "30")
                .unit("minutes")
                .step(5.0)
                .range(5.0, 1440.0),
            Field::new(BUDGET, "A folder walk may take", Kind::Int, "30")
                .unit("seconds")
                .step(5.0)
                .range(5.0, 3600.0),
            Field::new(
                STALE_AFTER,
                "A silent machine is stale after",
                Kind::Int,
                "7",
            )
            .unit("days")
            .range(1.0, 365.0),
            Field::new(SLSA_MIN, "SLSA build level to aim for", Kind::Enum, "2").opts(&[
                ("0", "L0: no requirement"),
                ("1", "L1: provenance exists"),
                ("2", "L2: signed provenance from a hosted build"),
                ("3", "L3: hardened, isolated build"),
            ]),
        ],
    );
    register_extra(
        "notifications",
        "",
        "",
        vec![Field::new(NOTIFY, "New readiness actions", Kind::Bool, "true")
            .help("One notice when a scan finds something new to do. Actions already known never notify again.")],
    );
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub on_startup: bool,
    pub roots: Vec<String>,
    pub excludes: Vec<String>,
    pub max_depth: usize,
    pub commit_window: usize,
    pub interval: Duration,
    pub budget: Duration,
    pub stale_after: Duration,
    pub notify: bool,
    pub slsa_target: u8,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            on_startup: true,
            roots: vec!["~".into()],
            excludes: Vec::new(),
            max_depth: 6,
            commit_window: 20,
            interval: Duration::from_secs(30 * 60),
            budget: Duration::from_secs(30),
            stale_after: Duration::from_secs(7 * 24 * 3600),
            notify: true,
            slsa_target: 2,
        }
    }
}

/// A list setting: a JSON array, or items separated by commas or newlines.
pub fn list(s: &str) -> Vec<String> {
    let s = s.trim();
    if s.starts_with('[')
        && let Ok(v) = serde_json::from_str::<Vec<String>>(s)
    {
        return v
            .into_iter()
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect();
    }
    s.split([',', '\n'])
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .collect()
}

fn flag(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

pub async fn load(core: &Core) -> Settings {
    let mut raw: HashMap<&'static str, String> = HashMap::new();
    for k in KEYS {
        if let Ok(Some(v)) = core.store().setting(k).await {
            raw.insert(k, v);
        }
    }
    parse(&raw)
}

/// Settings from raw values; anything missing or out of range keeps its
/// default.
pub fn parse(raw: &HashMap<&'static str, String>) -> Settings {
    let mut s = Settings::default();
    let get = |k: &str| raw.get(k).map(String::as_str);
    let num = |k: &str| get(k).and_then(|x| x.trim().parse::<u64>().ok());
    if let Some(v) = get(ON_STARTUP).and_then(flag) {
        s.on_startup = v;
    }
    if let Some(v) = get(ROOTS) {
        let roots = list(v);
        if !roots.is_empty() {
            s.roots = roots;
        }
    }
    if let Some(v) = get(EXCLUDES) {
        s.excludes = list(v);
    }
    if let Some(n) = num(MAX_DEPTH).filter(|n| (1..=32).contains(n)) {
        s.max_depth = n as usize;
    }
    if let Some(n) = num(COMMIT_WINDOW).filter(|n| *n <= 1000) {
        s.commit_window = n as usize;
    }
    if let Some(n) = num(INTERVAL).filter(|n| *n >= 5) {
        s.interval = Duration::from_secs(n * 60);
    }
    if let Some(n) = num(BUDGET).filter(|n| (5..=3600).contains(n)) {
        s.budget = Duration::from_secs(n);
    }
    if let Some(n) = num(STALE_AFTER).filter(|n| *n >= 1) {
        s.stale_after = Duration::from_secs(n * 24 * 3600);
    }
    if let Some(v) = get(NOTIFY).and_then(flag) {
        s.notify = v;
    }
    if let Some(v) = get(SLSA_MIN) {
        let n = v.trim().trim_start_matches(['L', 'l']).parse::<u8>().ok();
        if let Some(n) = n.filter(|n| *n <= 3) {
            s.slsa_target = n;
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists() {
        assert_eq!(list(r#"["~", " ~/src "]"#), vec!["~", "~/src"]);
        assert_eq!(list("~, /srv/git\n~/work"), vec!["~", "/srv/git", "~/work"]);
        assert!(list("  ").is_empty());
    }

    #[test]
    fn parse_keeps_defaults_for_bad_values() {
        let mut raw = HashMap::new();
        raw.insert(MAX_DEPTH, "99".to_string());
        raw.insert(INTERVAL, "10".to_string());
        raw.insert(SLSA_MIN, "L3".to_string());
        raw.insert(ON_STARTUP, "off".to_string());
        let s = parse(&raw);
        assert_eq!(s.max_depth, 6);
        assert_eq!(s.interval, Duration::from_secs(600));
        assert_eq!(s.slsa_target, 3);
        assert!(!s.on_startup);
    }
}
