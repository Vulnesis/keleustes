//! Launch profiles as files (docs/local-llm.md, Profiles as files):
//! `launch-profiles/<id>.yaml`, one profile each, its id the file's name.
//!
//! A file can come from a chat, a pull request or another machine, so it
//! holds less than a profile saved in the app: no custom runtime, which runs
//! any program, and nothing that looks like a secret.

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::preset::Runtime;
use crate::profile::LaunchProfile;

pub const DIR: &str = "launch-profiles";

/// What a host action parameter takes; the broker gets the profile as one.
const MAX_JSON: usize = 4096;

/// Whether `id` can be a file's name.
fn valid_id(id: &str) -> bool {
    (1..=80).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b))
}

fn secret_name(s: &str) -> bool {
    let s = s.to_ascii_lowercase().replace('-', "_");
    ["token", "secret", "password", "api_key", "credential"]
        .iter()
        .any(|w| {
            // `max_tokens` and the like are counts.
            s.split('_').any(|p| p == *w) || (w.contains('_') && s.contains(w))
        })
}

/// Whether a profile can be a file.
pub fn check(p: &LaunchProfile) -> Result<()> {
    if !valid_id(&p.id) {
        bail!("a profile file is named with a-z, 0-9, dashes, dots and underscores");
    }
    if p.runtime == Runtime::Custom {
        bail!("a custom runtime runs any program, so it is set up in Models, not in a file");
    }
    let flags = p.extra_args.iter().map(|a| {
        let a = a.split_once('=').map_or(a.as_str(), |x| x.0);
        a.trim_start_matches('-')
    });
    if let Some(k) = p
        .env
        .keys()
        .chain(p.values.keys())
        .map(String::as_str)
        .chain(flags)
        .find(|k| secret_name(k))
    {
        bail!("{k} looks like a secret, which a file cannot hold; use the vault");
    }
    if p.name.trim().is_empty() || p.name.chars().any(char::is_control) {
        bail!("name is one line");
    }
    p.validate()?;
    if serde_json::to_string(p)?.len() > MAX_JSON {
        bail!("the profile is too long to send to a broker ({MAX_JSON} bytes)");
    }
    Ok(())
}

/// The first field of `given` that `known` does not have.
fn unknown(given: &Value, known: &Value, at: &str) -> Option<String> {
    let (Value::Object(g), Value::Object(k)) = (given, known) else {
        return None;
    };
    g.iter().find_map(|(name, v)| {
        let path = format!("{at}{name}");
        match k.get(name) {
            Some(x) => unknown(v, x, &format!("{path}.")),
            None if v.is_null() => None,
            None => Some(path),
        }
    })
}

/// Reads and checks the file of profile `id`.
pub fn parse(id: &str, text: &str) -> Result<LaunchProfile> {
    let mut v: Value = serde_norway::from_str(text).context("not valid YAML")?;
    let Some(fields) = v.as_object_mut() else {
        bail!("expected the fields of a launch profile, such as `runtime:` and `model:`");
    };
    match fields.insert("id".into(), id.into()) {
        Some(Value::String(x)) if x == id => {}
        None => {}
        Some(x) => bail!("the id is the file's name, {id}, not {x}"),
    }
    // `ctx_size: 8192` means the text "8192".
    for k in ["values", "env"] {
        let map = v.get_mut(k).and_then(Value::as_object_mut);
        for x in map.into_iter().flat_map(|m| m.values_mut()) {
            if x.is_number() || x.is_boolean() {
                *x = Value::String(x.to_string());
            }
        }
    }
    let p: LaunchProfile = serde_json::from_value(v.clone())?;
    if let Some(f) = unknown(&v, &serde_json::to_value(&p)?, "") {
        bail!("a launch profile has no {f:?}");
    }
    check(&p)?;
    Ok(p)
}

/// The file of a profile. Fields that say nothing are left out.
pub fn render(p: &LaunchProfile) -> Result<String> {
    let mut v = serde_json::to_value(p)?;
    if let Some(f) = v.as_object_mut() {
        f.remove("id");
        f.retain(|k, v| match v {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Array(a) => !a.is_empty(),
            Value::Object(o) => !o.is_empty() && !(k == "runner" && o["type"] == "native"),
            Value::String(s) => !(k == "sandbox" && s == "off"),
            _ => true,
        });
    }
    Ok(serde_norway::to_string(&v)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: &str = "name: Mine\nruntime: llama-server\nmodel: {type: hf, repo: a/b, quant: Q4_K_M}\nserved_model_name: b\n";

    #[test]
    fn a_profile_survives_its_file() {
        for p in crate::seeds::all() {
            assert_eq!(parse(&p.id, &render(&p).unwrap()).unwrap(), p);
        }
        let p = parse("mine", MIN).unwrap();
        assert_eq!((p.id.as_str(), p.preferred), ("mine", false));
        let p = parse(
            "mine",
            &format!("{MIN}values: {{ctx_size: 8192, jinja: true}}\n"),
        )
        .unwrap();
        assert_eq!(
            (p.values["ctx_size"].as_str(), p.values["jinja"].as_str()),
            ("8192", "true")
        );
        assert!(parse("mine", &format!("id: mine\n{MIN}")).is_ok());
    }

    #[test]
    fn bad_files_are_refused() {
        for (text, why) in [
            (String::new(), "fields"),
            (format!("id: other\n{MIN}"), "file's name"),
            (format!("{MIN}prefered: true\n"), "prefered"),
            (MIN.replace("quant:", "quants:"), "model.quants"),
            (format!("{MIN}values: {{nope: \"1\"}}\n"), "nope"),
            (format!("{MIN}env: {{HF_TOKEN: x}}\n"), "secret"),
            (format!("{MIN}extra_args: [\"--api-key=x\"]\n"), "secret"),
            (format!("{MIN}env: {{LD_PRELOAD: x}}\n"), "LD_PRELOAD"),
            (
                MIN.replace("llama-server", "custom") + "values: {binary: sh}\n",
                "any program",
            ),
            (format!("{MIN}labels: [\"{}\"]\n", "x".repeat(5000)), "long"),
        ] {
            let e = parse("mine", &text).expect_err(&text);
            assert!(format!("{e:#}").contains(why), "{text}: {e:#}");
        }
        assert!(parse("../x", MIN).is_err());
        assert!(!secret_name("max_tokens") && secret_name("HF_TOKEN"));
    }
}
