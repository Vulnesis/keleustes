//! How each harness is run in its own terminal window, as data: belai's
//! launch profiles (its tools/gen-harnesses/launch.json), copied whole and
//! pinned by hash. Every argument is a literal or one of a few placeholders,
//! so nothing a person types becomes a flag.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::OnceLock;

static TABLE: &str = include_str!("launch.json");

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Launch {
    #[serde(skip)]
    pub id: String,
    tier: String,
    /// "H": checked on an installed binary. "M": from the vendor's pages, so
    /// the installed one must name every flag. "L": never started.
    conf: String,
    pub bins: Vec<String>,
    pub version_args: Vec<String>,
    argv: Vec<String>,
    model_flag: Vec<String>,
    pub modes: BTreeMap<String, Vec<String>>,
    resume_argv: Vec<String>,
    /// "uuid4": it takes an id for a new session.
    native_id: String,
    pub transcript: Option<Transcript>,
    pub input: Input,
    pub keys: Keys,
    quiet_ms: u64,
    pub dialogs: Vec<Dialog>,
    /// Whole lines on the screen while it still loads.
    pub starting: Vec<String>,
    pub caveats: Vec<Caveat>,
    never_flags: Vec<String>,
    min_version: String,
    help_args: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Transcript {
    pub dialect: String,
    pub path: String,
    pub locate: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Input {
    pub submit: String,
    pub submit_delay_ms: u64,
    /// Without bracketed paste: "refuse", "join" or "backslash".
    pub multiline: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Keys {
    pub interrupt: String,
    /// Key names, or a line to type.
    pub exit: Vec<String>,
    pub allow: Vec<String>,
}

/// A question the harness puts on its screen.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Dialog {
    pub id: String,
    pub title: String,
    /// All of these are on the screen while it is up.
    #[serde(rename = "match")]
    pub on: Vec<String>,
    pub options: Vec<Choice>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Choice {
    pub id: String,
    pub label: String,
    pub keys: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Caveat {
    pub code: String,
    pub note: String,
}

/// What a key name types. A name that is not here is no key.
pub fn key(name: &str) -> Option<&'static [u8]> {
    Some(match name {
        "enter" => b"\r",
        "esc" => b"\x1b",
        "tab" => b"\t",
        "up" => b"\x1b[A",
        "down" => b"\x1b[B",
        "left" => b"\x1b[D",
        "right" => b"\x1b[C",
        "ctrl-c" => b"\x03",
        "space" => b" ",
        "backspace" => b"\x7f",
        "y" => b"y",
        "n" => b"n",
        "p" => b"p",
        "1" => b"1",
        "2" => b"2",
        "3" => b"3",
        "4" => b"4",
        _ => return None,
    })
}

/// What fills the placeholders of one start.
#[derive(Clone, Debug, Default)]
pub struct Values<'a> {
    pub native: &'a str,
    /// The session's id here, which some take as a name.
    pub sid: &'a str,
    pub resume: bool,
    pub model: &'a str,
    /// The flags of the chosen permission mode.
    pub mode: &'a [String],
}

impl Launch {
    /// Whether it may be started once the installed one is checked.
    pub fn runs(&self) -> bool {
        self.tier == "pty" && matches!(self.conf.as_str(), "H" | "M") && !self.argv.is_empty()
    }

    pub fn presets_id(&self) -> bool {
        self.native_id == "uuid4"
    }

    pub fn resumes(&self) -> bool {
        !self.resume_argv.is_empty()
    }

    pub fn quiet_ms(&self) -> i64 {
        match self.quiet_ms {
            0 => 1500,
            n => n as i64,
        }
    }

    /// The help to check the flags in; None when they were checked already.
    pub fn help(&self) -> Option<Vec<String>> {
        let args = || match self.help_args.is_empty() {
            true => vec!["--help".into()],
            false => self.help_args.clone(),
        };
        (self.conf != "H").then(args)
    }

    /// Whether `version` is one the profile holds for, or why not.
    pub fn takes(&self, version: &str) -> Result<(), String> {
        if self.min_version.is_empty() {
            return Ok(());
        }
        if version.is_empty() {
            return Err(format!(
                "its version is unknown; Keleustes needs {}",
                self.min_version
            ));
        }
        if numbers(version) < numbers(&self.min_version) {
            let min = &self.min_version;
            return Err(format!("{version} is too old; Keleustes needs {min}"));
        }
        Ok(())
    }

    /// Whether the installed one's help names every flag this would pass.
    pub fn named_in(&self, help: &str) -> Result<(), String> {
        let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
        let names = |flag: &str| {
            help.match_indices(flag).any(|(at, _)| {
                !help[..at].ends_with(word) && !help[at + flag.len()..].starts_with(word)
            })
        };
        let lists = [&self.argv, &self.resume_argv, &self.model_flag];
        let all = lists.into_iter().chain(self.modes.values()).flatten();
        for a in all.filter(|a| a.starts_with('-') && !matches!(a.as_str(), "-" | "--")) {
            let flag = a.split('=').next().unwrap_or(a);
            if !names(flag) {
                return Err(format!("the installed version does not know {flag}"));
            }
        }
        Ok(())
    }

    /// The arguments after the program, or why it cannot be started.
    pub fn args(&self, v: &Values) -> Result<Vec<String>, String> {
        let from = if v.resume {
            &self.resume_argv
        } else {
            &self.argv
        };
        if from.first().map(String::as_str) != Some("{bin}") {
            return Err("it cannot be started that way".into());
        }
        let id = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
        let fits = |t: &str| !t.starts_with('-') && t.len() <= 64 && t.chars().all(id);
        if !fits(v.native) || !fits(v.sid) {
            return Err("the native session id is not one".into());
        }
        if !v.model.is_empty() && !kls_core::harness::model_shape(v.model) {
            return Err("the model is not a model id".into());
        }
        let model: &[String] = match v.model {
            "" => &[],
            _ if self.model_flag.is_empty() => return Err("it takes no model here".into()),
            _ => &self.model_flag,
        };
        let mut out = Vec::new();
        for a in from[1..].iter().chain(model).chain(v.mode) {
            let a = a
                .replace("{native_id}", v.native)
                .replace("{model}", v.model)
                .replace("{sid}", v.sid);
            if a.contains('{') || a.is_empty() {
                return Err(format!(
                    "its profile asks for more than Keleustes has ({a})"
                ));
            }
            let never = |f: &String| a == *f || a.starts_with(&format!("{f}="));
            if a != v.model && self.never_flags.iter().any(never) {
                return Err(format!("{a} is never passed"));
            }
            out.push(a);
        }
        Ok(out)
    }

    /// The bytes of one prompt, without the key that sends it.
    pub fn typed(&self, text: &str, bracketed: bool) -> Result<Vec<u8>, String> {
        if bracketed {
            return Ok(format!("\x1b[200~{text}\x1b[201~").into_bytes());
        }
        if !text.contains('\n') {
            return Ok(text.into());
        }
        match self.input.multiline.as_str() {
            "join" => Ok(text.split_whitespace().collect::<Vec<_>>().join(" ").into()),
            "backslash" => Ok(text.replace('\n', "\\\r").into()),
            _ => Err("it takes one line at a time".into()),
        }
    }
}

/// A version's numbers, for comparing.
pub fn numbers(v: &str) -> [u32; 3] {
    let v = v.trim_start_matches('v');
    let mut n = v
        .split(|c: char| !c.is_ascii_digit())
        .map(|p| p.parse().unwrap_or(0));
    std::array::from_fn(|_| n.next().unwrap_or(0))
}

pub fn all() -> &'static [Launch] {
    static T: OnceLock<Vec<Launch>> = OnceLock::new();
    T.get_or_init(|| {
        let table: BTreeMap<String, Launch> = serde_json::from_str(TABLE).expect("launch.json");
        let named = table.into_iter().map(|(id, l)| Launch { id, ..l });
        named.collect()
    })
}

pub fn by_id(id: &str) -> Option<&'static Launch> {
    all().iter().find(|l| l.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    /// The table is belai's: copy it again when that changes, never edit it.
    #[test]
    fn the_table_is_pinned_and_sound() {
        let hash = hex::encode(Sha256::digest(TABLE.as_bytes()));
        assert_eq!(hash, include_str!("launch.sha256").trim());
        for l in all().iter().filter(|l| l.runs()) {
            assert!(l.bins.iter().all(|b| !b.contains(['/', ' '])), "{}", l.id);
            let keys = l.keys.allow.iter().chain([&l.keys.interrupt]);
            for k in keys.filter(|k| !k.is_empty()) {
                assert!(key(k).is_some(), "{}: {k}", l.id);
            }
            for d in &l.dialogs {
                assert!(!d.on.is_empty() && d.options.len() > 1, "{}", l.id);
                let keys = d.options.iter().flat_map(|o| &o.keys);
                assert!(keys.into_iter().all(|k| key(k).is_some()), "{}", l.id);
            }
            let v = Values {
                native: "a-1",
                sid: "s-1",
                ..Default::default()
            };
            assert!(l.args(&v).is_ok(), "{}: {:?}", l.id, l.args(&v));
            for m in l.modes.values() {
                assert!(
                    l.args(&Values {
                        mode: m,
                        ..v.clone()
                    })
                    .is_ok(),
                    "{}",
                    l.id
                );
            }
        }
    }

    #[test]
    fn nothing_chosen_becomes_a_flag() {
        let l = by_id("claude-code").unwrap();
        let v = |native, model, resume| Values {
            native,
            sid: "s-1",
            model,
            resume,
            mode: &[],
        };
        assert_eq!(
            l.args(&v("a-1", "opus", false)).unwrap().join(" "),
            "--session-id a-1 --model opus"
        );
        assert_eq!(
            l.args(&v("a-1", "", true)).unwrap().join(" "),
            "--resume a-1"
        );
        assert!(l.args(&v("--print", "", false)).is_err());
        assert!(l.args(&v("a-1", "--print", false)).is_err());
        let never = ["--dangerously-skip-permissions".to_string()];
        let bad = Values {
            native: "a-1",
            mode: &never,
            ..Default::default()
        };
        assert!(l.args(&bad).is_err());
    }

    #[test]
    fn an_unchecked_profile_needs_its_flags_in_the_help() {
        let l = Launch {
            argv: vec!["{bin}".into(), "--mode".into()],
            ..Default::default()
        };
        assert!(l.named_in("  --mode <m>").is_ok());
        assert!(
            l.named_in("  --model <m>").is_err(),
            "a longer flag is another"
        );
    }

    #[test]
    fn a_prompt_of_lines_is_pasted_or_refused() {
        let l = by_id("codex").unwrap();
        assert_eq!(l.typed("a\nb", true).unwrap(), b"\x1b[200~a\nb\x1b[201~");
        assert!(l.typed("a\nb", false).is_err());
        assert_eq!(l.typed("a", false).unwrap(), b"a");
    }
}
