//! Session titles drawn from the first prompt by a local model.
//!
//! The title goes to harnesses that accept a name (belai's `{thread_name}`,
//! checked against `ThreadNameShape`), so it is held to that shape here:
//! letters, digits, space and `._:-`, starting with a letter or digit, at
//! most 64 characters. When naming is off, no provider is set, the model
//! fails or its answer does not fit, the title is the first line of the
//! prompt, cut to fit. The prompt is the
//! person's own text; the reply is model output and is only ever used as
//! this short label.

use std::time::Duration;

use anyhow::Result;

use super::settings;
use crate::Core;

pub const MAX_TITLE: usize = 64;

const SYSTEM: &str = "You name chat sessions. Reply with a title of 3 to 7 words for the user's request. \
Plain words only: no quotes, no punctuation at the end, no emoji, no explanation.";

/// belai's `harness.ThreadNameShape`, `^[A-Za-z0-9][A-Za-z0-9 ._:-]{0,63}$`, so
/// a harness gets the title as given.
pub fn fits(s: &str) -> bool {
    s.len() <= MAX_TITLE
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.chars().all(allowed)
}

fn allowed(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | ':' | '-')
}

/// Cleans a model's answer into a title, or None when nothing fits.
pub fn clean(reply: &str) -> Option<String> {
    let first = reply
        .lines()
        .map(|l| crate::hosts::scrub_line(l).trim().to_string())
        .find(|l| !l.is_empty())?;
    let line = first.trim_start_matches(|c: char| c == '#' || c == '*' || c.is_whitespace());
    let line = line
        .strip_prefix("Title:")
        .or_else(|| line.strip_prefix("title:"))
        .unwrap_or(line);
    let mut s: String = line
        .chars()
        .map(|c| if allowed(c) { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let edge = |c: char| !c.is_ascii_alphanumeric();
    s = s.trim_start_matches(edge).to_string();
    if s.len() > MAX_TITLE {
        let cut = s[..MAX_TITLE].rfind(' ').unwrap_or(MAX_TITLE);
        s.truncate(cut);
    }
    s = s.trim_end_matches(edge).to_string();
    fits(&s).then_some(s)
}

/// The first line of the prompt, as a title.
pub fn fallback(prompt: &str) -> String {
    clean(prompt).unwrap_or_else(|| "session".into())
}

/// A title for a session that starts with `prompt`.
pub async fn suggest_title(core: &Core, prompt: &str) -> String {
    match model_title(core, prompt).await {
        Ok(Some(t)) => t,
        Ok(None) => fallback(prompt),
        Err(e) => {
            tracing::info!("session title from the prompt: the model gave none ({e:#})");
            fallback(prompt)
        }
    }
}

async fn model_title(core: &Core, prompt: &str) -> Result<Option<String>> {
    let store = core.store();
    if store.setting(settings::NAMING_ENABLED).await?.as_deref() == Some("false") {
        return Ok(None);
    }
    let provider = match store.setting(settings::NAMING_PROVIDER).await? {
        Some(p) if !p.is_empty() => p,
        _ => match store.setting(settings::DEFAULT_PROVIDER).await? {
            Some(p) if !p.is_empty() => p,
            _ => return Ok(None),
        },
    };
    let user: String = prompt.chars().take(2000).collect();
    let reply = super::client::chat(
        core,
        &provider,
        &super::client::Chat {
            system: SYSTEM.into(),
            user,
            max_tokens: 24,
            temperature: 0.2,
            timeout: Duration::from_secs(4),
            purpose: "naming",
        },
    )
    .await?;
    let t = clean(&reply);
    if let Some(t) = &t {
        core.emit(
            super::kinds::TITLE_SUGGESTED,
            &provider,
            &serde_json::json!({ "chars": t.len() }),
        )
        .await?;
    }
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_are_held_to_the_harness_shape() {
        assert_eq!(
            clean("\"Fix the login redirect bug.\"").as_deref(),
            Some("Fix the login redirect bug")
        );
        assert_eq!(
            clean("Title: Upgrade Gemma broker\nexplanation").as_deref(),
            Some("Upgrade Gemma broker")
        );
        assert_eq!(clean("--rm -rf").as_deref(), Some("rm -rf"));
        assert_eq!(clean("   \n  "), None);
        assert_eq!(clean("日本語").as_deref(), None);
        let long = "word ".repeat(40);
        let t = clean(&long).unwrap();
        assert!(t.len() <= MAX_TITLE && fits(&t));
        assert_eq!(
            fallback("add retries to the downloader\nmore detail"),
            "add retries to the downloader"
        );
        assert_eq!(fallback("\u{1b}[31m"), "session");
        assert!(fits("ok title") && !fits("-x") && !fits(""));
        assert_eq!(clean("Fix it, now!").as_deref(), Some("Fix it now"));
        assert_eq!(clean("(draft) v2: plan").as_deref(), Some("draft v2: plan"));
        assert!(!fits("bad;title") && !fits(" lead") && fits("a.b_c:d-e"));
    }

    #[tokio::test]
    async fn without_a_provider_the_prompt_names_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path(), None).await.unwrap();
        assert_eq!(
            suggest_title(&core, "Review the broker PR").await,
            "Review the broker PR"
        );
    }
}
