//! The launch options of each harness that the New session dialog offers
//! (`options.json`), and turning a person's choices into arguments.
//!
//! Each option's flags were read from the installed harness's `--help`
//! (`conf` H) or its vendor docs (M). An option that would pass one of the
//! harness's never flags is listed with `blocked` and can never be set; the
//! host checks the produced arguments against its never flags again.

use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

/// The dispatch option carrying the produced arguments (a JSON array of
/// strings), as belai and Keleustes's own runner read it.
pub const OPT_HARNESS_ARGS: &str = "harness_args";

/// At most this many arguments from options in one start (belai's bound).
pub const MAX_ARGS: usize = 32;
/// At most this many bytes in one text value (an appended prompt).
pub const MAX_TEXT: usize = 8 << 10;
/// At most this many entries in one list option.
pub const MAX_LIST: usize = 16;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// On or off: the flag alone when on.
    Switch,
    /// One of `values`.
    Select,
    /// One line of text.
    Text,
    /// Several values, separated by spaces; the flag repeats per value.
    List,
    /// Text, or a file on the node holding it (`file_flag`).
    TextOrFile,
}

/// One option of one harness.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Opt {
    pub key: String,
    pub label: String,
    /// The dialog section it is drawn in.
    pub section: String,
    pub kind: Kind,
    #[serde(default)]
    pub values: Vec<String>,
    /// The arguments it adds; `{value}` is the value.
    pub flag: Vec<String>,
    #[serde(default)]
    pub file_flag: Vec<String>,
    /// It also works in JSON (print) mode.
    #[serde(default)]
    pub json_ok: bool,
    #[serde(default)]
    pub placeholder: String,
    #[serde(default)]
    pub help: String,
    /// Why it can never be set; empty when it can.
    #[serde(default)]
    pub blocked: String,
}

/// One harness's options.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct HarnessOptions {
    /// H: read from the installed binary's help; M: from vendor docs.
    pub conf: String,
    pub options: Vec<Opt>,
}

/// Every harness's options, by harness id.
pub fn catalog() -> &'static HashMap<String, HarnessOptions> {
    static C: OnceLock<HashMap<String, HarnessOptions>> = OnceLock::new();
    C.get_or_init(|| {
        serde_json::from_str(include_str!("options.json")).expect("options.json is valid")
    })
}

/// The options of `harness`, in the order the dialog draws them.
pub fn of(harness: &str) -> &'static [Opt] {
    catalog()
        .get(harness)
        .map(|h| h.options.as_slice())
        .unwrap_or_default()
}

/// A text value fit for an argument: not empty, not a flag, no control
/// characters but newlines and tabs, and not too long.
fn value_ok(v: &str, max: usize) -> bool {
    !v.is_empty()
        && v.len() <= max
        && !v.starts_with('-')
        && !v.chars().any(|c| c.is_control() && c != '\n' && c != '\t')
}

fn fill(template: &[String], value: &str) -> Vec<String> {
    template
        .iter()
        .map(|a| a.replace("{value}", value))
        .collect()
}

/// The arguments the chosen options add for `harness`, in catalog order, or
/// why they cannot be passed. Values are JSON: a bool for a switch, a string
/// for select, text and list, and `{"file": path}` or `{"text": t}` (or a
/// plain string, which is text) for text or file. An unset, empty or `false`
/// value adds nothing. `json` is a run in JSON (print) mode.
pub fn args(
    harness: &str,
    chosen: &BTreeMap<String, Value>,
    json: bool,
) -> Result<Vec<String>, String> {
    let opts = of(harness);
    if let Some(k) = chosen.keys().find(|k| !opts.iter().any(|o| &o.key == *k)) {
        return Err(format!("{harness} has no option {k}"));
    }
    let mut out = Vec::new();
    for o in opts {
        let Some(v) = chosen.get(&o.key) else {
            continue;
        };
        let add = option_args(o, v)?;
        if add.is_empty() {
            continue;
        }
        if !o.blocked.is_empty() {
            return Err(o.blocked.clone());
        }
        if json && !o.json_ok {
            return Err(format!("{} cannot be set in JSON mode", o.label));
        }
        out.extend(add);
    }
    if out.len() > MAX_ARGS {
        return Err("too many options".into());
    }
    Ok(out)
}

/// Reads the `harness_args` a dispatch carries and checks them where the
/// harness runs: at most [`MAX_ARGS`], and every flag in them one an option
/// of `harness` passes (not blocked; working in JSON mode when `json`). So
/// nothing outside the catalog, such as a flag that would undo the fixed
/// arguments of a JSON run, gets through. None carried is no arguments.
pub fn carried(harness: &str, raw: Option<&String>, json: bool) -> Result<Vec<String>, String> {
    let Some(raw) = raw.filter(|r| !r.is_empty()) else {
        return Ok(vec![]);
    };
    let args: Vec<String> = serde_json::from_str(raw)
        .map_err(|_| "the harness arguments are not a list".to_string())?;
    if args.len() > MAX_ARGS {
        return Err("too many harness arguments".into());
    }
    let flags: Vec<&str> = of(harness)
        .iter()
        .filter(|o| o.blocked.is_empty() && (o.json_ok || !json))
        .flat_map(|o| o.flag.iter().chain(&o.file_flag))
        .filter(|f| !f.contains("{value}"))
        .map(String::as_str)
        .collect();
    for a in &args {
        if a.is_empty() || a.len() > MAX_TEXT || a.contains('\0') {
            return Err("a harness argument cannot be passed".into());
        }
        if a.starts_with('-') && !flags.contains(&a.as_str()) {
            return Err(format!("{a} is not an option Keleustes passes"));
        }
    }
    Ok(args)
}

/// The arguments one option adds for value `v`; empty for "not set".
fn option_args(o: &Opt, v: &Value) -> Result<Vec<String>, String> {
    let bad = || format!("{}: that value cannot be passed", o.label);
    Ok(match (o.kind, v) {
        (_, Value::Null) => vec![],
        (Kind::Switch, Value::Bool(on)) => {
            if *on {
                o.flag.clone()
            } else {
                vec![]
            }
        }
        (Kind::Select, Value::String(s)) => match s.as_str() {
            "" => vec![],
            s if o.values.iter().any(|x| x == s) => fill(&o.flag, s),
            _ => return Err(format!("{} has no value {s}", o.label)),
        },
        (Kind::Text, Value::String(s)) => match s.trim() {
            "" => vec![],
            s if value_ok(s, MAX_TEXT) && !s.contains('\n') => fill(&o.flag, s),
            _ => return Err(bad()),
        },
        (Kind::List, Value::String(s)) => {
            let items: Vec<&str> = s.split_whitespace().collect();
            if items.len() > MAX_LIST {
                return Err(format!("{}: at most {MAX_LIST} values", o.label));
            }
            let mut out = Vec::new();
            for i in items {
                if !value_ok(i, 1024) {
                    return Err(bad());
                }
                out.extend(fill(&o.flag, i));
            }
            out
        }
        (Kind::TextOrFile, Value::String(s)) => text(o, s, &bad)?,
        (Kind::TextOrFile, Value::Object(m)) => match (m.get("file"), m.get("text")) {
            (Some(Value::String(p)), _) if !p.trim().is_empty() => {
                let p = p.trim();
                if !value_ok(p, 4096) || p.contains('\n') || o.file_flag.is_empty() {
                    return Err(bad());
                }
                fill(&o.file_flag, p)
            }
            (_, Some(Value::String(t))) => text(o, t, &bad)?,
            _ => vec![],
        },
        _ => return Err(bad()),
    })
}

fn text(o: &Opt, s: &str, bad: &dyn Fn() -> String) -> Result<Vec<String>, String> {
    Ok(match s.trim() {
        "" => vec![],
        t if value_ok(t, MAX_TEXT) => fill(&o.flag, t),
        _ => return Err(bad()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn chosen(v: Value) -> BTreeMap<String, Value> {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn the_catalog_holds_together() {
        for (h, c) in catalog() {
            assert!(matches!(c.conf.as_str(), "H" | "M"), "{h}");
            let mut keys = std::collections::HashSet::new();
            for o in &c.options {
                assert!(keys.insert(&o.key), "{h}: {} twice", o.key);
                assert!(!o.flag.is_empty() && !o.section.is_empty(), "{h}.{}", o.key);
                let takes = o.flag.iter().any(|a| a.contains("{value}"));
                assert_eq!(takes, o.kind != Kind::Switch, "{h}.{}", o.key);
                assert_eq!(
                    o.kind == Kind::Select,
                    !o.values.is_empty(),
                    "{h}.{}",
                    o.key
                );
                assert_eq!(
                    o.kind == Kind::TextOrFile,
                    !o.file_flag.is_empty(),
                    "{h}.{}",
                    o.key
                );
            }
        }
    }

    #[test]
    fn choices_become_arguments_in_catalog_order() {
        let got = args(
            "claude-code",
            &chosen(json!({
                "add_dir": "~/a ~/b",
                "effort": "high",
                "append_system_prompt": {"file": "~/rules.md"},
                "allowed_tools": "",
            })),
            false,
        )
        .unwrap();
        assert_eq!(
            got,
            [
                "--effort",
                "high",
                "--append-system-prompt-file",
                "~/rules.md",
                "--add-dir",
                "~/a",
                "--add-dir",
                "~/b"
            ]
        );
        let text = args(
            "claude-code",
            &chosen(json!({"append_system_prompt": "Never push to main."})),
            true,
        )
        .unwrap();
        assert_eq!(text, ["--append-system-prompt", "Never push to main."]);
        let codex = args("codex", &chosen(json!({"reasoning_effort": "high"})), true).unwrap();
        assert_eq!(codex, ["-c", "model_reasoning_effort=high"]);
    }

    #[test]
    fn what_cannot_be_passed_is_refused() {
        let refused = |h: &str, v: Value, json: bool| args(h, &chosen(v), json).unwrap_err();
        assert!(refused("claude-code", json!({"skip_permissions": true}), false).contains("never"));
        assert!(refused("codex", json!({"bypass": true}), false).contains("never"));
        assert!(refused("claude-code", json!({"nope": 1}), false).contains("no option"));
        assert!(refused("claude-code", json!({"effort": "turbo"}), false).contains("no value"));
        assert!(
            refused(
                "claude-code",
                json!({"add_dir": "--dangerously-skip-permissions"}),
                false
            )
            .contains("cannot be passed")
        );
        assert!(
            refused("claude-code", json!({"fallback_model": "-x"}), false)
                .contains("cannot be passed")
        );
        assert!(refused("codex", json!({"search": true}), true).contains("JSON mode"));
        assert!(
            refused("gemini-cli", json!({"approval_mode": "yolo"}), false).contains("no value")
        );
        // Off or empty is not set, blocked or not.
        assert_eq!(
            args(
                "claude-code",
                &chosen(json!({"skip_permissions": false})),
                false
            )
            .unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            args("no-such-harness", &BTreeMap::new(), false).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn the_node_passes_only_catalog_flags() {
        let raw = |a: &[&str]| Some(serde_json::to_string(a).unwrap());
        let ok = carried(
            "claude-code",
            raw(&["--effort", "high", "--add-dir", "~/a"]).as_ref(),
            true,
        );
        assert_eq!(ok.unwrap(), ["--effort", "high", "--add-dir", "~/a"]);
        assert_eq!(
            carried("claude-code", None, true).unwrap(),
            Vec::<String>::new()
        );
        let refused =
            |h: &str, a: &[&str], json: bool| carried(h, raw(a).as_ref(), json).unwrap_err();
        assert!(
            refused("claude-code", &["--permission-prompt-tool", "x"], true)
                .contains("not an option")
        );
        assert!(
            refused("claude-code", &["--dangerously-skip-permissions"], false)
                .contains("not an option")
        );
        assert!(refused("codex", &["--search"], true).contains("not an option"));
        assert!(carried("codex", raw(&["--search"]).as_ref(), false).is_ok());
        assert!(
            carried("claude-code", Some(&"nope".to_string()), false)
                .unwrap_err()
                .contains("not a list")
        );
        let many = vec!["x"; MAX_ARGS + 1];
        assert!(refused("pi", &many, false).contains("too many"));
    }
}
