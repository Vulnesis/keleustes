//! What a harness in a terminal writes to its own transcript, followed while
//! it runs. The files are only read, and only inside the harness's own store.

use crate::launch::Transcript;
use crate::output::{self, Event, call, entry, n, s, text};
use kls_core::belai::ModelUsage;
use serde_json::{Value, json};
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tokio::sync::mpsc;

const POLL: Duration = Duration::from_millis(300);
/// Read at a time; a longer line is skipped.
const MAX_LINE: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub enum Seen {
    /// The file, and the harness's id for the session.
    Found(String),
    /// A prompt it took.
    User(String),
    Event(Event),
    /// What one answer used so far; a later one of the same id replaces it.
    Used(String, ModelUsage),
    /// The turn is over.
    Over,
}

pub struct Spec {
    pub transcript: Transcript,
    pub home: PathBuf,
    pub cwd: PathBuf,
    /// Empty when the harness picks the id itself.
    pub native: String,
    pub resume: bool,
}

/// The dialects this reads. For the others the screen is the record.
pub fn reads(t: &Transcript) -> bool {
    matches!(
        t.dialect.as_str(),
        "jsonl-claude" | "jsonl-codex" | "jsonl-pi"
    )
}

/// Where the harness keeps its sessions, if it was told another place.
fn home_of(path: &str, home: &Path) -> PathBuf {
    let moved = [
        ("~/.claude/", "CLAUDE_CONFIG_DIR"),
        ("~/.codex/", "CODEX_HOME"),
        ("~/.pi/agent/", "PI_CODING_AGENT_DIR"),
    ];
    for (at, var) in moved {
        if let Some(rest) = path.strip_prefix(at)
            && let Some(dir) = std::env::var_os(var).filter(|d| !d.is_empty())
        {
            return PathBuf::from(dir).join(rest);
        }
    }
    home.join(path.strip_prefix("~/").unwrap_or(path))
}

/// The files that fit `pattern`, in which a * stands for part of one name, and
/// the folder all of them are under.
fn fitting(pattern: &Path) -> (PathBuf, Vec<PathBuf>) {
    let mut root = PathBuf::new();
    let mut found = vec![PathBuf::new()];
    let mut stars = false;
    for part in pattern.components() {
        let name = part.as_os_str().to_string_lossy().into_owned();
        let Some((head, tail)) = name.split_once('*') else {
            found.iter_mut().for_each(|f| f.push(&name));
            if !stars {
                root.push(&name);
            }
            continue;
        };
        stars = true;
        let fits = |n: &str| {
            n.len() >= head.len() + tail.len() && n.starts_with(head) && n.ends_with(tail)
        };
        let inside = |dir: &PathBuf| {
            let all = std::fs::read_dir(dir).into_iter().flatten().flatten();
            let fit = all.filter(|e| e.file_name().to_str().is_some_and(fits));
            fit.map(|e| e.path()).collect::<Vec<_>>()
        };
        found = found.iter().flat_map(inside).collect();
    }
    if !stars {
        root.pop();
    }
    found.retain(|f| f.is_file());
    (root, found)
}

impl Spec {
    fn pattern(&self) -> PathBuf {
        // The id is in the name, so the folder it made of cwd need not be known.
        let mut p = self.transcript.path.replace("{cwd_slug}", "*");
        if self.resume && !p.contains("{native_id}") {
            // It goes on in the file named after it.
            p = p.replace("*.jsonl", "*{native_id}.jsonl");
        }
        home_of(&p.replace("{native_id}", &self.native), &self.home)
    }

    /// The session's file, once it is there.
    fn locate(&self, since: SystemTime) -> Option<(PathBuf, String)> {
        let (root, files) = fitting(&self.pattern());
        let root = std::fs::canonicalize(root).ok()?;
        let own = |f: &PathBuf| std::fs::canonicalize(f).is_ok_and(|f| f.starts_with(&root));
        if !self.native.is_empty() {
            let f = files.into_iter().find(own)?;
            return Some((f, self.native.clone()));
        }
        let when = |f: &PathBuf| f.metadata().and_then(|m| m.modified()).ok();
        let mut new: Vec<(SystemTime, PathBuf)> = files
            .into_iter()
            .filter_map(|f| Some((when(&f)?, f)))
            .filter(|(t, _)| *t >= since)
            .collect();
        new.sort();
        new.into_iter().rev().find_map(|(_, f)| {
            let mut first = String::new();
            let from = std::fs::File::open(&f).ok()?.take(MAX_LINE);
            std::io::BufReader::new(from).read_line(&mut first).ok()?;
            let v: Value = serde_json::from_str(&first).ok()?;
            let at = Path::new(v["payload"]["cwd"].as_str()?);
            let here = at == self.cwd || std::fs::canonicalize(at).is_ok_and(|d| d == self.cwd);
            (here && own(&f)).then(|| (f, s(&v["payload"]["id"])))
        })
    }

    /// Whether the session to go on with is there. Without this check a
    /// harness may quietly begin a new one.
    pub fn exists(&self) -> bool {
        self.locate(SystemTime::UNIX_EPOCH).is_some()
    }

    /// Follows it until the receiver is dropped. What a resumed session said
    /// before is not read again.
    pub fn follow(self) -> mpsc::Receiver<Seen> {
        let (tx, rx) = mpsc::channel(256);
        std::thread::spawn(move || {
            let since = SystemTime::now() - Duration::from_secs(2);
            let mut at = match self.resume {
                true => self.locate(SystemTime::UNIX_EPOCH),
                false => None,
            };
            let mut off = at.as_ref().map_or(0, |(f, _)| len(f));
            let mut told = false;
            while !tx.is_closed() {
                at = at.or_else(|| self.locate(since));
                if let Some((f, id)) = &at {
                    if !std::mem::replace(&mut told, true)
                        && tx.blocking_send(Seen::Found(id.clone())).is_err()
                    {
                        return;
                    }
                    for line in fresh(f, &mut off) {
                        for seen in pick(&self.transcript.dialect, &line) {
                            if tx.blocking_send(seen).is_err() {
                                return;
                            }
                        }
                    }
                }
                std::thread::sleep(POLL);
            }
        });
        rx
    }
}

fn len(f: &Path) -> u64 {
    f.metadata().map_or(0, |m| m.len())
}

/// The whole lines after `off`, which moves past them.
fn fresh(f: &Path, off: &mut u64) -> Vec<String> {
    let now = len(f);
    if now < *off {
        *off = 0;
    }
    if now == *off {
        return Vec::new();
    }
    let mut buf = Vec::new();
    let read = std::fs::File::open(f).and_then(|mut f| {
        f.seek(SeekFrom::Start(*off))?;
        f.take(MAX_LINE).read_to_end(&mut buf)
    });
    if read.is_err() {
        return Vec::new();
    }
    let whole = match buf.iter().rposition(|b| *b == b'\n') {
        Some(i) => i + 1,
        None if buf.len() as u64 == MAX_LINE => buf.len(),
        None => 0,
    };
    *off += whole as u64;
    let text = String::from_utf8_lossy(&buf[..whole]);
    text.lines().map(Into::into).collect()
}

/// What one line of a transcript says.
pub fn pick(dialect: &str, line: &str) -> Vec<Seen> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    match dialect {
        "jsonl-claude" => claude(&v),
        "jsonl-codex" => codex(&v),
        "jsonl-pi" => pi(&v),
        _ => Vec::new(),
    }
}

fn claude(v: &Value) -> Vec<Seen> {
    // A subagent's own talk, and what the harness tells the model.
    if v["isSidechain"] == true || v["isMeta"] == true {
        return Vec::new();
    }
    let m = &v["message"];
    let mut out: Vec<Seen> = output::claude(v).into_iter().map(Seen::Event).collect();
    if v["type"] == "user" && out.is_empty() {
        out.push(Seen::User(text(&m["content"])));
    }
    if v["type"] != "assistant" {
        return out;
    }
    let u = &m["usage"];
    let model = s(&m["model"]);
    // The harness's own notes carry no real model.
    if !model.starts_with('<') {
        out.push(Seen::Event(Event::Model(model.clone())));
        out.push(Seen::Used(
            s(&m["id"]),
            ModelUsage {
                provider: "anthropic".into(),
                model,
                input_tokens: n(&u["input_tokens"]),
                output_tokens: n(&u["output_tokens"]),
                cache_read_tokens: n(&u["cache_read_input_tokens"]),
                cache_write_tokens: n(&u["cache_creation_input_tokens"]),
                ..Default::default()
            },
        ));
    }
    if matches!(
        m["stop_reason"].as_str(),
        Some("end_turn" | "stop_sequence" | "max_tokens" | "refusal")
    ) {
        out.push(Seen::Over);
    }
    out
}

/// What Codex tells the model as if a person had said it.
const CODEX_OWN: [&str; 4] = [
    "<environment_context>",
    "<user_instructions>",
    "<permissions",
    "# AGENTS.md instructions",
];

fn codex(v: &Value) -> Vec<Seen> {
    let p = &v["payload"];
    let one = |e: Event| vec![Seen::Event(e)];
    match (
        v["type"].as_str().unwrap_or_default(),
        p["type"].as_str().unwrap_or_default(),
    ) {
        ("turn_context", _) => one(Event::Model(s(&p["model"]))),
        ("response_item", "message") => {
            let t = text(&p["content"]);
            match p["role"].as_str() {
                Some("user") if !CODEX_OWN.iter().any(|o| t.starts_with(o)) => vec![Seen::User(t)],
                Some("assistant") => one(entry("assistant", &t, "")),
                _ => Vec::new(),
            }
        }
        ("response_item", "function_call" | "custom_tool_call") => {
            // The arguments are JSON in a string; a custom tool's are text.
            let raw = s(&p["arguments"]) + &s(&p["input"]);
            let args = serde_json::from_str::<Value>(&raw);
            let said = args.map_or(raw, |a| call(&a));
            one(entry("tool", &said, &s(&p["name"])))
        }
        ("response_item", "function_call_output" | "custom_tool_call_output") => {
            let t = match &p["output"] {
                Value::String(o) => o.clone(),
                o => text(o),
            };
            let inner = serde_json::from_str::<Value>(&t).ok();
            let inner = inner.and_then(|i| i["output"].as_str().map(String::from));
            one(entry("tool_result", &inner.unwrap_or(t), ""))
        }
        ("event_msg", "error") => one(entry("error", &s(&p["message"]), "")),
        ("event_msg", "task_complete" | "turn_aborted") => vec![Seen::Over],
        ("event_msg", "token_count") => {
            let u = &p["info"]["last_token_usage"];
            let cached = n(&u["cached_input_tokens"]);
            let used = ModelUsage {
                provider: "openai".into(),
                input_tokens: (n(&u["input_tokens"]) - cached).max(0),
                output_tokens: n(&u["output_tokens"]),
                cache_read_tokens: cached,
                ..Default::default()
            };
            vec![Seen::Used(String::new(), used)]
        }
        _ => Vec::new(),
    }
}

fn pi(v: &Value) -> Vec<Seen> {
    let m = &v["message"];
    if v["type"] != "message" {
        return Vec::new();
    }
    if m["role"] == "user" {
        return vec![Seen::User(text(&m["content"]))];
    }
    let same = output::pi(&json!({"type": "message_end", "message": m}));
    let mut out: Vec<Seen> = same
        .into_iter()
        .map(|e| match e {
            Event::Used(u) => Seen::Used(s(&v["id"]), u),
            e => Seen::Event(e),
        })
        .collect();
    if m["stopReason"] == "error" {
        let why = m["errorMessage"].as_str().unwrap_or("the model failed");
        out.push(Seen::Event(entry("error", why, "")));
    }
    if m["role"] == "assistant" && !matches!(m["stopReason"].as_str(), None | Some("toolUse")) {
        out.push(Seen::Over);
    }
    out
}

/// Whether `seen` is the prompt that was typed, whatever the harness did to
/// its spaces.
pub fn same_prompt(typed: &str, seen: &str) -> bool {
    let plain = |t: &str| -> String {
        t.split_whitespace()
            .flat_map(str::chars)
            .take(200)
            .collect()
    };
    let (a, b) = (plain(typed), plain(seen));
    !a.is_empty() && b.contains(&a)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAUDE: &str = include_str!("../tests/fixtures/transcript-claude.jsonl");
    const CODEX: &str = include_str!("../tests/fixtures/transcript-codex.jsonl");
    const PI: &str = include_str!("../tests/fixtures/transcript-pi.jsonl");

    fn all(dialect: &str, lines: &str) -> Vec<Seen> {
        lines.lines().flat_map(|l| pick(dialect, l)).collect()
    }

    #[test]
    fn each_transcript_reads_the_same() {
        for (dialect, lines) in [
            ("jsonl-claude", CLAUDE),
            ("jsonl-codex", CODEX),
            ("jsonl-pi", PI),
        ] {
            let seen = all(dialect, lines);
            let users: Vec<&Seen> = seen.iter().filter(|s| matches!(s, Seen::User(_))).collect();
            assert_eq!(users, [&Seen::User("list the crates".into())], "{dialect}");
            let roles: Vec<&str> = seen
                .iter()
                .filter_map(|s| match s {
                    Seen::Event(Event::Entry { role, .. }) => Some(*role),
                    _ => None,
                })
                .collect();
            assert_eq!(roles, ["tool", "tool_result", "assistant"], "{dialect}");
            assert_eq!(seen.last(), Some(&Seen::Over), "{dialect}");
            let used = seen
                .iter()
                .any(|s| matches!(s, Seen::Used(_, u) if u.output_tokens > 0));
            assert!(used, "{dialect}");
        }
    }

    #[test]
    fn half_a_line_waits_and_a_shorter_file_starts_again() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("t.jsonl");
        let mut off = 0;
        std::fs::write(&f, "one\ntw").unwrap();
        assert_eq!(fresh(&f, &mut off), ["one"]);
        std::fs::write(&f, "one\ntwo\n").unwrap();
        assert_eq!(fresh(&f, &mut off), ["two"]);
        assert!(fresh(&f, &mut off).is_empty());
        std::fs::write(&f, "new\n").unwrap();
        assert_eq!(fresh(&f, &mut off), ["new"]);
    }

    fn spec(home: &Path, native: &str, resume: bool) -> Spec {
        Spec {
            transcript: crate::launch::by_id("codex")
                .unwrap()
                .transcript
                .clone()
                .unwrap(),
            home: home.into(),
            cwd: home.join("w"),
            native: native.into(),
            resume,
        }
    }

    #[test]
    fn a_session_is_found_by_its_folder_or_its_id() {
        if std::env::var_os("CODEX_HOME").is_some() {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(home.path()).unwrap();
        let day = home.join(".codex/sessions/2026/12/13");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::create_dir_all(home.join("w")).unwrap();
        let put = |id: &str, cwd: PathBuf| {
            let v = json!({"type": "session_meta", "payload": {"id": id, "cwd": cwd}});
            std::fs::write(day.join(format!("rollout-1-{id}.jsonl")), format!("{v}\n")).unwrap();
        };
        put("other", home.join("elsewhere"));
        let find = |s: Spec| s.locate(SystemTime::UNIX_EPOCH).map(|(_, id)| id);
        assert_eq!(find(spec(&home, "", false)), None);
        put("mine", home.join("w"));
        assert_eq!(find(spec(&home, "", false)).as_deref(), Some("mine"));
        assert!(spec(&home, "mine", true).exists());
        assert!(!spec(&home, "gone", true).exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_store_is_not_followed() {
        if std::env::var_os("CODEX_HOME").is_some() {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let day = home.path().join(".codex/sessions/2026/12/13");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(home.path().join("secret.jsonl"), "{}\n").unwrap();
        let link = day.join("rollout-1-x.jsonl");
        std::os::unix::fs::symlink(home.path().join("secret.jsonl"), link).unwrap();
        assert!(!spec(home.path(), "x", true).exists());
    }

    #[test]
    fn a_prompt_is_known_again() {
        assert!(same_prompt("fix  the\nbug", "fix the bug"));
        assert!(!same_prompt("fix the bug", "something else"));
    }
}
