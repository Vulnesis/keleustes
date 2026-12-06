//! Git hooks a repository runs: active scripts in its hooks directory and
//! the hook managers it configures (lefthook, pre-commit, husky,
//! simple-git-hooks), each reduced to the event and the programs it runs.

use crate::pb;
use serde_norway::Value;
use std::collections::BTreeSet;
use std::path::Path;

/// Client-side hook events git runs.
pub const EVENTS: &[&str] = &[
    "applypatch-msg",
    "pre-applypatch",
    "post-applypatch",
    "pre-commit",
    "pre-merge-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-rebase",
    "post-checkout",
    "post-merge",
    "pre-push",
    "post-rewrite",
    "pre-auto-gc",
    "reference-transaction",
    "push-to-checkout",
];

const LEFTHOOK_FILES: &[&str] = &[
    "lefthook.yml",
    "lefthook.yaml",
    ".lefthook.yml",
    ".lefthook.yaml",
    "lefthook.json",
    ".lefthook.json",
];

const MAX_SCRIPT: u64 = 64 * 1024;

/// Reads the hooks `root` runs. `hooks_dir` is git's resolved hooks
/// directory, `hooks_path` the `core.hooksPath` value.
pub fn read(root: &Path, hooks_dir: Option<&Path>, hooks_path: &str) -> pb::ReadinessGitHooks {
    let mut h = pb::ReadinessGitHooks {
        hooks_path: hooks_path.into(),
        ..Default::default()
    };
    let mut managers: BTreeSet<String> = BTreeSet::new();

    // Manager configs.
    if let Some(f) = LEFTHOOK_FILES.iter().find(|f| root.join(f).is_file()) {
        managers.insert("lefthook".into());
        // The shared config, then the untracked local override (where the
        // install_hook fix adds its commands).
        for p in [
            root.join(f),
            root.join("lefthook-local.yml"),
            root.join("lefthook-local.yaml"),
        ] {
            if let Some(v) = load(&p) {
                lefthook(&mut h, &v);
            }
        }
    }
    if let Some(v) = load(&root.join(".pre-commit-config.yaml")) {
        managers.insert("pre-commit".into());
        let default_stages: Vec<String> = strings(&v["default_stages"]);
        let mut by_event: Vec<(String, Vec<String>)> = Vec::new();
        if let Value::Sequence(repos) = &v["repos"] {
            for r in repos {
                if let Value::Sequence(hs) = &r["hooks"] {
                    for x in hs {
                        let Some(id) = x["id"].as_str() else { continue };
                        let mut stages = strings(&x["stages"]);
                        if stages.is_empty() {
                            stages = default_stages.clone();
                        }
                        if stages.is_empty() {
                            stages.push("pre-commit".into());
                        }
                        let mut tokens = vec![id.to_string()];
                        if let Some(entry) = x["entry"].as_str() {
                            tokens.extend(crate::ci::commands(entry));
                            tokens.extend(marks(entry));
                        }
                        for s in stages {
                            let e = pre_commit_stage(&s);
                            match by_event.iter_mut().find(|(ev, _)| *ev == e) {
                                Some((_, t)) => t.extend(tokens.clone()),
                                None => by_event.push((e, tokens.clone())),
                            }
                        }
                    }
                }
            }
        }
        for (e, t) in by_event {
            push(&mut h, &e, "pre-commit", t);
        }
    }
    let husky = root.join(".husky");
    if husky.is_dir() {
        managers.insert("husky".into());
        for e in EVENTS {
            if let Some(t) = super::read_small(&husky.join(e), MAX_SCRIPT) {
                push(&mut h, e, "husky", all_tokens(&t));
            }
        }
    }
    if let Some(v) = super::read_small(&root.join("package.json"), 1024 * 1024)
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        && let Some(m) = v["simple-git-hooks"].as_object()
    {
        managers.insert("simple-git-hooks".into());
        for (e, cmd) in m {
            if let (true, Some(cmd)) = (EVENTS.contains(&e.as_str()), cmd.as_str()) {
                push(
                    &mut h,
                    e,
                    "simple-git-hooks",
                    [crate::ci::commands(cmd), marks(cmd)].concat(),
                );
            }
        }
    }

    // Active scripts in the hooks directory. A manager's own shims are
    // already described by its config above.
    if let Some(dir) = hooks_dir.filter(|d| d.is_dir()) {
        let managed_dir =
            dir.starts_with(&husky) || dir.components().any(|c| c.as_os_str() == ".husky");
        for e in EVENTS {
            let p = dir.join(e);
            if !executable(&p) || managed_dir {
                continue;
            }
            let Some(text) = super::read_small(&p, MAX_SCRIPT) else {
                continue;
            };
            let source = shim_owner(&text).unwrap_or("git");
            if source != "git" {
                managers.insert(source.into());
                if h.hooks.iter().any(|x| x.event == *e && x.source == source) {
                    continue;
                }
            }
            let mut tokens = all_tokens(&text);
            // A Keleustes dispatcher runs everything in <event>.d.
            if text.contains(crate::hookfix::DISPATCHER_MARK) {
                tokens.extend(dispatched(&dir.join(format!("{e}.d"))));
            }
            push(&mut h, e, source, tokens);
        }
    }
    h.managers = managers.into_iter().collect();
    h.hooks
        .sort_by(|a, b| a.event.cmp(&b.event).then(a.source.cmp(&b.source)));
    h
}

/// Reads one lefthook config's events.
fn lefthook(h: &mut pb::ReadinessGitHooks, v: &Value) {
    for (event, cfg) in mapping(v) {
        if !EVENTS.contains(&event.as_str()) {
            continue;
        }
        let mut runs: Vec<String> = Vec::new();
        for key in ["commands", "scripts", "jobs"] {
            for (_, c) in mapping(&cfg[key]) {
                if let Some(run) = c["run"].as_str() {
                    runs.push(run.into());
                }
            }
        }
        if let Value::Sequence(jobs) = &cfg["jobs"] {
            for j in jobs {
                if let Some(run) = j["run"].as_str() {
                    runs.push(run.into());
                }
            }
        }
        let tokens = runs
            .iter()
            .flat_map(|r| [crate::ci::commands(r), marks(r)].concat())
            .collect();
        push(h, &event, "lefthook", tokens);
    }
}

/// The programs and Keleustes hook names in every executable of a
/// dispatcher's directory.
fn dispatched(dir: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    let mut tokens = Vec::new();
    for p in entries.into_iter().take(32) {
        if !executable(&p) {
            continue;
        }
        tokens.extend(marks(&p.file_name().unwrap_or_default().to_string_lossy()));
        if let Some(t) = super::read_small(&p, MAX_SCRIPT) {
            tokens.extend(all_tokens(&t));
        }
    }
    tokens
}

/// A script's programs and the Keleustes hooks it names.
fn all_tokens(text: &str) -> Vec<String> {
    [script_tokens(text), marks(text)].concat()
}

/// Keleustes hook names (`keleustes-<rule>`) mentioned in `text`: a
/// generated script's file name or header, or a manager command that runs
/// one. The recommender reads these to tell its own hooks are installed.
pub fn marks(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("keleustes-") {
        let after = &rest[i + "keleustes-".len()..];
        let name: String = after
            .chars()
            .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
            .collect();
        let name = name.trim_end_matches('-');
        if !name.is_empty() {
            let m = format!("keleustes-{name}");
            if !out.contains(&m) {
                out.push(m);
            }
        }
        rest = after;
    }
    out
}

/// Which manager wrote a hook script, if any.
fn shim_owner(text: &str) -> Option<&'static str> {
    let t = &text[..text.len().min(2048)];
    if t.contains("lefthook") {
        Some("lefthook")
    } else if t.contains("pre-commit.com")
        || t.contains("pre_commit")
        || t.contains("pre-commit run")
    {
        Some("pre-commit")
    } else if t.contains("husky") {
        Some("husky")
    } else if t.contains("simple-git-hooks") {
        Some("simple-git-hooks")
    } else {
        None
    }
}

fn pre_commit_stage(s: &str) -> String {
    match s {
        "commit" => "pre-commit".into(),
        "push" => "pre-push".into(),
        "merge-commit" => "pre-merge-commit".into(),
        "manual" => "manual".into(),
        other => other.into(),
    }
}

/// The programs a hook script runs.
pub fn script_tokens(text: &str) -> Vec<String> {
    text.lines()
        .skip_while(|l| l.starts_with("#!"))
        .flat_map(crate::ci::commands)
        .collect()
}

fn push(h: &mut pb::ReadinessGitHooks, event: &str, source: &str, tokens: Vec<String>) {
    let mut seen = BTreeSet::new();
    let tokens: Vec<String> = tokens
        .into_iter()
        .filter(|t| seen.insert(t.clone()))
        .take(40)
        .collect();
    match h
        .hooks
        .iter_mut()
        .find(|x| x.event == event && x.source == source)
    {
        Some(x) => {
            for t in tokens {
                if !x.tokens.contains(&t) {
                    x.tokens.push(t);
                }
            }
        }
        None => h.hooks.push(pb::ReadinessHook {
            event: event.into(),
            source: source.into(),
            tokens,
        }),
    }
}

fn load(p: &Path) -> Option<Value> {
    let text = super::read_small(p, 256 * 1024)?;
    serde_norway::from_str(&text).ok()
}

fn mapping(v: &Value) -> Vec<(String, Value)> {
    match v {
        Value::Mapping(m) => m
            .iter()
            .filter_map(|(k, v)| k.as_str().map(|k| (k.to_string(), v.clone())))
            .collect(),
        _ => Vec::new(),
    }
}

fn strings(v: &Value) -> Vec<String> {
    match v {
        Value::Sequence(s) => s
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(unix)]
fn executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn executable(p: &Path) -> bool {
    p.is_file()
}
