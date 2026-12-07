//! The model behind a session: a local provider (through `llm::client`) or a
//! remote one whose key is in the vault, called from this process.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use kls_store::vault::{Provider, UsageRow};
use serde_json::{Value, json};

use super::{Msg, Role};
use crate::Core;
use crate::vault::{self, BudgetCheck, Spend};

const MAX_TOKENS: u32 = 4096;
const TIMEOUT: Duration = Duration::from_secs(180);

/// Which model a session talks to.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Target {
    pub provider: String,
    pub model: String,
    pub local: bool,
}

/// A provider a session can start on, with the models it offers.
#[derive(Clone, Debug)]
pub struct ProviderChoice {
    pub id: String,
    pub name: String,
    pub local: bool,
    /// The default first.
    pub models: Vec<String>,
}

/// Local providers that are on, then remote ones with a key and an endpoint.
pub async fn choices(core: &Core) -> Result<Vec<ProviderChoice>> {
    let store = core.store();
    let mut out: Vec<ProviderChoice> = store
        .llm_providers()
        .await?
        .into_iter()
        .filter(|p| p.enabled)
        .map(|p| ProviderChoice {
            id: p.id,
            name: p.name,
            local: true,
            models: vec![p.served_model_name],
        })
        .collect();
    let keys = store.vault_secrets().await?;
    for p in store.providers().await? {
        if base_url(&p).is_none() || !keys.iter().any(|k| k.provider == p.id && k.env == p.env) {
            continue;
        }
        let mut models = vec![p.default_model.clone(), p.fast_model.clone()];
        models.extend(p.models.clone());
        let mut seen = std::collections::HashSet::new();
        models.retain(|m| !m.is_empty() && seen.insert(m.clone()));
        if !models.is_empty() {
            out.push(ProviderChoice {
                id: p.id,
                name: p.name,
                local: false,
                models,
            });
        }
    }
    Ok(out)
}

/// The API root of a remote provider: the known ones, else the one its
/// models-list test URL sits under. HTTPS only, except on this machine.
pub(super) fn base_url(p: &Provider) -> Option<String> {
    let known = match p.id.as_str() {
        "anthropic" => Some("https://api.anthropic.com/v1"),
        "openai" => Some("https://api.openai.com/v1"),
        "google" => Some("https://generativelanguage.googleapis.com/v1beta/openai"),
        "openrouter" => Some("https://openrouter.ai/api/v1"),
        "mistral" => Some("https://api.mistral.ai/v1"),
        _ => None,
    };
    if let Some(k) = known {
        return Some(k.into());
    }
    let url = reqwest::Url::parse(p.probe_url.trim()).ok()?;
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if url.scheme() != "https" && !loopback {
        return None;
    }
    url.as_str()
        .trim_end_matches('/')
        .strip_suffix("/models")
        .map(str::to_string)
}

fn messages(history: &[Msg]) -> Vec<Value> {
    history
        .iter()
        .map(|m| {
            let role = match m.role {
                Role::User => "user",
                Role::Assistant => "assistant",
            };
            json!({"role": role, "content": m.text})
        })
        .collect()
}

fn with_system(system: &str, history: &[Msg]) -> Vec<Value> {
    let mut all = vec![json!({"role": "system", "content": system})];
    all.extend(messages(history));
    all
}

/// What answers for a target, beyond its names: the endpoint, or the local
/// server and the launch profile it runs with.
pub(super) async fn behind(core: &Core, t: &Target) -> Result<Value> {
    let store = core.store();
    if !t.local {
        let p = store
            .provider(&t.provider)
            .await?
            .ok_or_else(|| anyhow!("no provider {}", t.provider))?;
        return Ok(json!(base_url(&p)));
    }
    let p = store
        .llm_provider(&t.provider)
        .await?
        .ok_or_else(|| anyhow!("no provider {}", t.provider))?;
    // What the server was started with, which a later edit does not change.
    let sent = store.provider_run(&p.id).await?.sent_json;
    let profile = match sent.is_empty() {
        true => store
            .launch_profile(&p.profile_id)
            .await?
            .map(|r| r.profile_json),
        false => Some(sent),
    };
    Ok(json!([
        p.node_id,
        p.served_model_name,
        p.profile_id,
        profile
    ]))
}

/// Whether the name stands for whichever model OpenRouter picks for each
/// request.
fn routed(t: &Target) -> bool {
    !t.local && t.provider == "openrouter" && t.model.starts_with("openrouter/")
}

/// One model in place of a router's name, so the model that passes the trial
/// is the one that answers. Asks the router which it picks.
pub(super) async fn settle(core: &Core, t: &Target) -> Result<Target> {
    if !routed(t) {
        return Ok(t.clone());
    }
    let hello = [Msg {
        role: Role::User,
        text: "Say hello.".into(),
    }];
    let (_, served) = remote(core, t, "Answer in one word.", &hello).await?;
    settled(t, &served)
}

pub(super) fn settled(t: &Target, served: &str) -> Result<Target> {
    let one = Target {
        model: served.to_string(),
        ..t.clone()
    };
    if served.is_empty() || routed(&one) {
        bail!("{} did not say which model answered", t.model);
    }
    // Asked for by name, any other variant costs money.
    if t.model == "openrouter/free" && !served.ends_with(":free") {
        bail!("{} picked {served}, which is not free", t.model);
    }
    Ok(one)
}

/// The model's reply; empty when it gave none.
pub(super) async fn complete(
    core: &Core,
    t: &Target,
    system: &str,
    history: &[Msg],
) -> Result<String> {
    let reply = if t.local {
        let all = with_system(system, history);
        crate::llm::client::complete(core, &t.provider, all, MAX_TOKENS, 0.1, TIMEOUT, "selfops")
            .await?
    } else {
        remote(core, t, system, history).await?.0
    };
    Ok(answer(&reply).to_string())
}

/// The reply without the reasoning some servers leave at its start. A reply
/// cut off while still reasoning has no answer.
pub(super) fn answer(reply: &str) -> &str {
    match reply.trim_start().strip_prefix("<think>") {
        Some(r) => r.split_once("</think>").map_or("", |(_, a)| a.trim_start()),
        None => reply,
    }
}

/// The reply, and the model the provider says gave it.
async fn remote(
    core: &Core,
    t: &Target,
    system: &str,
    history: &[Msg],
) -> Result<(String, String)> {
    let p = core
        .store()
        .provider(&t.provider)
        .await?
        .ok_or_else(|| anyhow!("no provider {}", t.provider))?;
    let base = base_url(&p).ok_or_else(|| anyhow!("{} has no API endpoint", p.id))?;
    let spend = Spend {
        provider: p.id.clone(),
        model: t.model.clone(),
        ..Default::default()
    };
    if let BudgetCheck::Block(hit) = vault::check_budget_now(core, &spend).await? {
        bail!("budget {} is spent: {}", hit.name, hit.reason);
    }
    // Checks the kill switch and logs the grant.
    let grant = vault::grant_for_purpose(core, std::slice::from_ref(&p.id), 60_000, "selfops")
        .await?
        .ok_or_else(|| anyhow!("the vault holds no usable key for {}", p.id))?;
    let key = &grant
        .secrets
        .iter()
        .find(|s| s.env == p.env)
        .ok_or_else(|| anyhow!("the vault holds no {} for {}", p.env, p.id))?
        .value;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(TIMEOUT)
        .build()?;
    let anthropic = p.id == "anthropic";
    let (request, body) = if anthropic {
        (
            client
                .post(format!("{base}/messages"))
                .header("x-api-key", key.expose())
                .header("anthropic-version", "2023-06-01"),
            json!({"model": t.model, "system": system, "messages": messages(history),
                   "max_tokens": MAX_TOKENS}),
        )
    } else {
        let mut body = json!({
            "model": t.model,
            "messages": with_system(system, history),
            "stream": false,
        });
        // OpenAI's newer models refuse `max_tokens`.
        let limit = if p.id == "openai" {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        body[limit] = json!(MAX_TOKENS);
        (
            client
                .post(format!("{base}/chat/completions"))
                .bearer_auth(key.expose()),
            body,
        )
    };
    let r = request
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&body)?)
        .send()
        .await
        .map_err(|e| anyhow!("{}", e.without_url()))?;
    if !r.status().is_success() {
        bail!("{} answered {}", p.id, r.status().as_u16());
    }
    let raw = r
        .bytes()
        .await
        .map_err(|e| anyhow!("{}", e.without_url()))?;
    let v: Value = serde_json::from_slice(&raw).context("model answer")?;
    let (text, input, output) = if anthropic {
        let text = v["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|b| b["text"].as_str())
            .collect::<String>();
        (text, "input_tokens", "output_tokens")
    } else {
        let text = v["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or("")
            .to_string();
        (text, "prompt_tokens", "completion_tokens")
    };
    vault::record_usage(
        core,
        &UsageRow {
            source: "job".into(),
            provider: p.id.clone(),
            model: t.model.clone(),
            input_tokens: v["usage"][input].as_i64().unwrap_or(0),
            output_tokens: v["usage"][output].as_i64().unwrap_or(0),
            ..Default::default()
        },
    )
    .await?;
    Ok((text, v["model"].as_str().unwrap_or("").to_string()))
}
