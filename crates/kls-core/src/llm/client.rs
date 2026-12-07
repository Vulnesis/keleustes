//! Keleustes as a client of its own providers. Every call checks the kill
//! switch, reads the provider's key from the vault for that call only,
//! reaches the broker directly or over the relay, and records an event of
//! ids and counts (never the prompt or the reply).

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::Core;
use crate::gateway::RelayRequest;

/// A chat completion request Keleustes makes for itself.
#[derive(Clone, Debug)]
pub struct Chat {
    pub system: String,
    pub user: String,
    pub max_tokens: u32,
    pub temperature: f32,
    pub timeout: Duration,
    /// What the call is for, recorded on the event ("naming").
    pub purpose: &'static str,
}

/// The reply text of one chat completion on provider `id`.
pub async fn chat(core: &Core, id: &str, c: &Chat) -> Result<String> {
    let messages = vec![
        json!({"role": "system", "content": c.system}),
        json!({"role": "user", "content": c.user}),
    ];
    complete(
        core,
        id,
        messages,
        c.max_tokens,
        c.temperature,
        c.timeout,
        c.purpose,
    )
    .await
}

/// [`chat`] over a whole conversation (OpenAI message objects).
pub async fn complete(
    core: &Core,
    id: &str,
    messages: Vec<Value>,
    max_tokens: u32,
    temperature: f32,
    timeout: Duration,
    purpose: &'static str,
) -> Result<String> {
    let p = core
        .store()
        .llm_provider(id)
        .await?
        .ok_or_else(|| anyhow!("no provider {id}"))?;
    if !p.enabled {
        bail!("provider {id} is off");
    }
    crate::control::check(core, "llm", id, purpose).await?;
    let key = super::providers::client_key(core, id, purpose).await?;
    let body = json!({
        "model": p.served_model_name,
        "messages": messages,
        "max_tokens": max_tokens,
        "temperature": temperature,
        "stream": false,
    });
    let started = kls_store::now_ms();
    let mut url = super::providers::endpoint(core, &p).await?;
    // Only the process holding the broker's link can relay (the CLI holds
    // none): elsewhere it uses the broker's own proxy when it reported one.
    let linked_here = match core.gateway() {
        Ok(gw) => gw.online().await.contains(&p.node_id),
        Err(_) => false,
    };
    if url.starts_with("keleustes-relay://")
        && !linked_here
        && let Some(d) = super::providers::direct_url(core, &p).await?
    {
        url = d;
    }
    let raw: Vec<u8> = if let Some(rest) = url.strip_prefix("keleustes-relay://") {
        let _ = rest;
        let gw = core.gateway()?;
        let r = tokio::time::timeout(
            timeout,
            gw.llm_relay(
                &p.node_id,
                RelayRequest {
                    provider_id: p.id.clone(),
                    method: "POST".into(),
                    path: "/v1/chat/completions".into(),
                    headers: vec![
                        ("authorization".into(), format!("Bearer {key}")),
                        ("content-type".into(), "application/json".into()),
                    ],
                    body: serde_json::to_vec(&body)?,
                },
            ),
        )
        .await
        .map_err(|_| anyhow!("the model did not answer in time"))??;
        if !(200..300).contains(&r.status) {
            bail!("the model answered {}", r.status);
        }
        r.body
    } else {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            .build()?;
        let r = client
            .post(format!("{}/chat/completions", url.trim_end_matches('/')))
            .bearer_auth(&key)
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&body)?)
            .send()
            .await
            .map_err(|e| anyhow!("{}", e.without_url()))?;
        if !r.status().is_success() {
            bail!("the model answered {}", r.status().as_u16());
        }
        r.bytes()
            .await
            .map_err(|e| anyhow!("{}", e.without_url()))?
            .to_vec()
    };
    let v: Value = serde_json::from_slice(&raw).context("model answer")?;
    let text = v["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or("")
        .to_string();
    core.emit(
        "llm.call",
        id,
        &json!({
            "purpose": purpose,
            "via": if url.starts_with("keleustes-relay://") { "relay" } else { "direct" },
            "ms": kls_store::now_ms() - started,
            "promptTokens": v["usage"]["prompt_tokens"],
            "completionTokens": v["usage"]["completion_tokens"],
        }),
    )
    .await?;
    Ok(text)
}
