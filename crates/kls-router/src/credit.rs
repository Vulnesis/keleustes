//! Credit left on each provider key. OpenRouter says what is left; for the
//! others a person enters a balance (or a top-up) and Keleustes subtracts the
//! spend it tracked since. A provider that refuses for lack of credit is
//! marked exhausted until a top-up or a fresh balance read.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use kls_core::Core;
use kls_store::now_ms;
use kls_store::router::ProviderCredit;
use serde_json::{Value, json};

use crate::events as ev;
use crate::facts::Credit;

/// How often the OpenRouter balance is read.
pub const API_EVERY: Duration = Duration::from_secs(15 * 60);

/// Providers whose balance can be read from the provider itself.
pub fn has_api(provider: &str) -> bool {
    provider == "openrouter"
}

/// What the gate sees for one stored balance, given what was spent since.
pub fn view(c: &ProviderCredit, spent_since: f64) -> Credit {
    let left = (c.balance_usd - spent_since).max(0.0);
    Credit {
        left_usd: (left * 100.0).round() / 100.0,
        low_at: c.low_at,
        exhausted: c.exhausted_at > c.as_of,
        source: c.source.clone(),
    }
}

pub async fn views(core: &Core) -> Result<HashMap<String, Credit>> {
    let store = core.store();
    let mut out = HashMap::new();
    for c in store.provider_credits().await? {
        let spent = store
            .provider_spend_since(&c.provider, c.as_of)
            .await
            .unwrap_or(0.0);
        out.insert(c.provider.clone(), view(&c, spent));
    }
    Ok(out)
}

/// Sets a balance by hand: `balance` dollars as of now (`top_up` adds to
/// what is left instead). Clears an exhausted mark.
pub async fn set(
    core: &Core,
    provider: &str,
    amount: f64,
    top_up: bool,
    low_at: Option<f64>,
    by: &str,
) -> Result<ProviderCredit> {
    let provider = provider.trim().to_ascii_lowercase();
    if provider.is_empty()
        || !provider
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        bail!("a provider id is letters, digits, - and _");
    }
    if !amount.is_finite() || amount < 0.0 || amount > 1e7 {
        bail!("an amount is between 0 and 10,000,000 dollars");
    }
    let store = core.store();
    let prior = store.provider_credit(&provider).await?;
    let left_now = match &prior {
        Some(p) => {
            view(
                p,
                store
                    .provider_spend_since(&provider, p.as_of)
                    .await
                    .unwrap_or(0.0),
            )
            .left_usd
        }
        None => 0.0,
    };
    let c = ProviderCredit {
        provider: provider.clone(),
        balance_usd: if top_up { left_now + amount } else { amount },
        source: "ledger".into(),
        as_of: now_ms(),
        low_at: low_at
            .or(prior.as_ref().map(|p| p.low_at))
            .unwrap_or(5.0)
            .max(0.0),
        exhausted_at: 0,
        note: format!("{} by {by}", if top_up { "topped up" } else { "set" }),
        updated_at: now_ms(),
    };
    store.provider_credit_put(&c).await?;
    audit(core, "set", &c, by).await;
    let _ = core
        .emit(ev::CREDIT, &provider, &json!({ "provider": provider, "change": if top_up { "top_up" } else { "set" }, "balanceUsd": c.balance_usd }))
        .await;
    Ok(c)
}

/// Whether a provider's error says the account is out of credit.
pub fn is_insufficient(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    [
        "402",
        "insufficient credit",
        "insufficient_quota",
        "insufficient funds",
        "credit balance is too low",
        "billing hard limit",
        "exceeded your current quota",
        "payment required",
        "out of credits",
    ]
    .iter()
    .any(|p| t.contains(p))
}

/// Marks `provider` out of credit after a refusal; items that need it park
/// until a top-up or a fresh read.
pub async fn mark_exhausted(core: &Core, provider: &str, why: &str) -> Result<()> {
    let store = core.store();
    let mut c = store
        .provider_credit(provider)
        .await?
        .unwrap_or(ProviderCredit {
            provider: provider.to_string(),
            source: if has_api(provider) { "api" } else { "ledger" }.into(),
            low_at: 5.0,
            ..Default::default()
        });
    c.exhausted_at = now_ms();
    c.note = crate::scrub(why).chars().take(300).collect();
    store.provider_credit_put(&c).await?;
    audit(core, "exhausted", &c, "provider").await;
    core.emit(ev::CREDIT_EXHAUSTED, provider, &json!({ "provider": provider, "change": "exhausted", "why": c.note, "title": format!("{provider} is out of credit") }))
        .await?;
    Ok(())
}

/// Reads OpenRouter's balance (`GET /api/v1/credits`) with the vault key.
/// Nothing happens when there is no OpenRouter key.
pub async fn refresh_api(core: &Core) -> Result<Option<ProviderCredit>> {
    let keyed = core
        .store()
        .vault_secrets()
        .await?
        .iter()
        .any(|m| m.provider == "openrouter");
    if !keyed {
        return Ok(None);
    }
    let Some(grant) = kls_core::vault::grant_for_node(
        core,
        &["openrouter".to_string()],
        60_000,
        "routing credit",
        None,
    )
    .await?
    else {
        return Ok(None);
    };
    let Some(key) = grant.secrets.first().map(|s| s.value.expose().to_string()) else {
        return Ok(None);
    };
    let url = std::env::var("KELEUSTES_OPENROUTER_URL")
        .unwrap_or_else(|_| "https://openrouter.ai".into());
    let resp = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()?
        .get(format!("{}/api/v1/credits", url.trim_end_matches('/')))
        .bearer_auth(key)
        .send()
        .await
        .context("reading the OpenRouter balance")?;
    if !resp.status().is_success() {
        bail!("OpenRouter answered {}", resp.status());
    }
    let v: Value = serde_json::from_slice(&resp.bytes().await?)?;
    let total = v["data"]["total_credits"].as_f64().unwrap_or(0.0);
    let used = v["data"]["total_usage"].as_f64().unwrap_or(0.0);
    let store = core.store();
    let prior = store.provider_credit("openrouter").await?;
    let c = ProviderCredit {
        provider: "openrouter".into(),
        balance_usd: (total - used).max(0.0),
        source: "api".into(),
        as_of: now_ms(),
        low_at: prior.as_ref().map(|p| p.low_at).unwrap_or(5.0),
        exhausted_at: 0,
        note: String::new(),
        updated_at: now_ms(),
    };
    store.provider_credit_put(&c).await?;
    check_low(core).await;
    Ok(Some(c))
}

/// Providers already warned about running low, so each crossing warns once
/// (cleared when the balance is back above the line).
fn warned() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static W: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    W.get_or_init(Default::default)
}

/// Which providers newly crossed their low line (pure: `seen` is updated).
pub fn newly_low(
    views: &HashMap<String, Credit>,
    seen: &mut std::collections::HashSet<String>,
) -> Vec<(String, f64)> {
    let mut out = Vec::new();
    for (p, c) in views {
        let low = !c.exhausted && c.left_usd <= c.low_at;
        if low && seen.insert(p.clone()) {
            out.push((p.clone(), c.left_usd));
        } else if !low {
            seen.remove(p);
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Emits `credit.low` for each balance that fell to its line (an API read
/// or spend against a balance set by hand). Run once a minute.
pub async fn check_low(core: &Core) {
    let Ok(v) = views(core).await else { return };
    let low = match warned().lock() {
        Ok(mut seen) => newly_low(&v, &mut seen),
        Err(_) => return,
    };
    for (p, left) in low {
        let _ = core
            .emit(ev::CREDIT_LOW, &p, &json!({ "provider": p, "change": "low", "balanceUsd": left, "title": format!("{p} credit is low (${left:.2})") }))
            .await;
    }
}

async fn audit(core: &Core, change: &str, c: &ProviderCredit, by: &str) {
    let draft = kls_store::audit::LedgerDraft {
        kind: "routing.credit".into(),
        actor: by.into(),
        actor_kind: if by == "provider" { "system" } else { "user" }.into(),
        msg: format!("credit {change}: {} ${:.2}", c.provider, c.balance_usd),
        subject: json!({ "provider": c.provider }),
        payload: json!({ "change": change, "balanceUsd": c.balance_usd, "source": c.source }),
        origin: "factory".into(),
        ..Default::default()
    };
    if let Err(e) = core.audit_record(draft).await {
        tracing::warn!("router credit audit: {e:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn balance_less_spend_and_exhaustion() {
        let c = ProviderCredit {
            provider: "anthropic".into(),
            balance_usd: 20.0,
            as_of: 100,
            low_at: 5.0,
            ..Default::default()
        };
        let v = view(&c, 7.256);
        assert_eq!(v.left_usd, 12.74);
        assert!(!v.exhausted);
        assert_eq!(view(&c, 50.0).left_usd, 0.0);
        let mut c2 = c.clone();
        c2.exhausted_at = 200;
        assert!(
            view(&c2, 0.0).exhausted,
            "refused after the balance was set"
        );
        c2.as_of = 300;
        assert!(!view(&c2, 0.0).exhausted, "a newer balance clears it");
    }

    #[test]
    fn low_warns_once_per_crossing() {
        let mut seen = std::collections::HashSet::new();
        let mut v = HashMap::new();
        v.insert(
            "a".to_string(),
            Credit {
                left_usd: 3.0,
                low_at: 5.0,
                ..Default::default()
            },
        );
        v.insert(
            "b".to_string(),
            Credit {
                left_usd: 30.0,
                low_at: 5.0,
                ..Default::default()
            },
        );
        assert_eq!(newly_low(&v, &mut seen), vec![("a".to_string(), 3.0)]);
        assert!(newly_low(&v, &mut seen).is_empty(), "once");
        v.get_mut("a").unwrap().left_usd = 50.0;
        assert!(newly_low(&v, &mut seen).is_empty());
        v.get_mut("a").unwrap().left_usd = 1.0;
        assert_eq!(
            newly_low(&v, &mut seen).len(),
            1,
            "again after a top-up and a new fall"
        );
        v.get_mut("b").unwrap().exhausted = true;
        v.get_mut("b").unwrap().left_usd = 0.0;
        assert!(
            newly_low(&v, &mut seen).is_empty(),
            "out of credit is its own event"
        );
    }

    #[test]
    fn insufficient_credit_errors() {
        assert!(is_insufficient("HTTP 402 Payment Required"));
        assert!(is_insufficient(
            "Your credit balance is too low to access the Anthropic API"
        ));
        assert!(is_insufficient(
            "You exceeded your current quota, please check your plan"
        ));
        assert!(!is_insufficient("rate limited, retry in 20s"));
    }
}
