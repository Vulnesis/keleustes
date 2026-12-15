//! Providers: a model served by a broker under one name.
//!
//! A provider points at a model card, an active launch profile and a
//! broker node. Turning it on asks the broker to start the server through
//! a host action (`server_start`, with the kill switch, A2A, policy and
//! audit of every host action); turning it off asks for `server_stop`.
//! Its client key lives in the vault as provider `local-<id>`, and only its
//! SHA-256 is sent to the broker. With dispatch on, belai hosts are offered
//! it as a `keleustes-broker` provider document and the key rides in their
//! grants.

use anyhow::{Context, Result, anyhow, bail};
use kls_llm_presets::{LaunchProfile, seeds};
use kls_store::llm::{LaunchProfileRow, LlmProvider};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{kinds, rollout};
use crate::Core;
use crate::hosts::{ActionRequest, Origin, request_action};
use kls_store::host::HostActionRow;

/// `[a-z0-9-]`, 1 to 40, starting with a letter.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The vault provider name holding a provider's client key.
pub fn vault_provider(id: &str) -> String {
    format!("local-{id}")
}

/// The env name a belai host reads the key from.
pub fn key_env(id: &str) -> String {
    format!(
        "KLS_LOCAL_{}_KEY",
        id.to_ascii_uppercase().replace('-', "_")
    )
}

fn origin() -> Origin {
    Origin::owner("llm")
}

fn profile_row(p: &LaunchProfile, builtin: bool) -> Result<LaunchProfileRow> {
    let now = kls_store::now_ms();
    Ok(LaunchProfileRow {
        id: p.id.clone(),
        card_id: p.card.clone().unwrap_or_default(),
        name: p.name.clone(),
        runtime: p.runtime.id().into(),
        profile_json: serde_json::to_string(p)?,
        preferred: p.preferred,
        builtin,
        verified_json: "{}".into(),
        created_at: now,
        updated_at: now,
    })
}

/// Brings the built-in launch profiles up to what this Keleustes ships. A
/// profile of a person's own is left alone, also one with a built-in's id
/// ([`super::profile_files`]). A running server takes a new built-in at its
/// next start. Returns how many changed.
pub async fn ensure_seed_profiles(core: &Core) -> Result<usize> {
    let store = core.store();
    let mut n = 0;
    for p in seeds::all() {
        let row = profile_row(&p, true)?;
        if let Some(old) = store.launch_profile(&p.id).await?
            && (!old.builtin || old.profile_json == row.profile_json)
        {
            continue;
        }
        store.upsert_launch_profile(&row).await?;
        n += 1;
    }
    Ok(n)
}

/// Saves a person's launch profile (validated whole).
pub async fn save_profile(core: &Core, p: &LaunchProfile) -> Result<()> {
    p.validate()?;
    if let Some(old) = core.store().launch_profile(&p.id).await?
        && old.builtin
    {
        bail!("{} is built in; save a copy under another id", p.id);
    }
    put_profile(core, p, false).await
}

/// Saves a checked profile as a person's own, or as the built-in it is.
pub(super) async fn put_profile(core: &Core, p: &LaunchProfile, builtin: bool) -> Result<()> {
    core.store()
        .upsert_launch_profile(&profile_row(p, builtin)?)
        .await?;
    core.emit(
        kinds::PROFILE_SAVED,
        &p.id,
        &json!({ "runtime": p.runtime.id(), "card": p.card }),
    )
    .await?;
    Ok(())
}

pub async fn profile(core: &Core, id: &str) -> Result<LaunchProfile> {
    let row = core
        .store()
        .launch_profile(id)
        .await?
        .ok_or_else(|| anyhow!("no launch profile {id}"))?;
    let p: LaunchProfile = serde_json::from_str(&row.profile_json).context("stored profile")?;
    p.validate()?;
    Ok(p)
}

/// What a person fills in.
#[derive(Clone, Debug, Default)]
pub struct ProviderInput {
    pub id: String,
    pub name: String,
    pub node_id: String,
    pub profile_id: String,
    /// "auto", "direct" or "relay".
    pub reach: String,
}

/// Creates or updates a provider. A new one gets a fresh client key in
/// the vault; the returned key is shown to the person once and never again.
pub async fn save(core: &Core, input: ProviderInput) -> Result<(LlmProvider, Option<String>)> {
    if !valid_id(&input.id) {
        bail!("a provider id is lower-case letters, digits and dashes, starting with a letter");
    }
    let node = core
        .store()
        .node(&input.node_id)
        .await?
        .ok_or_else(|| anyhow!("unknown broker"))?;
    if node.kind != "broker" {
        bail!("{} is not a broker", node.name);
    }
    let p = profile(core, &input.profile_id).await?;
    let reach = match input.reach.as_str() {
        "" | "auto" => "auto",
        "direct" => "direct",
        "relay" => "relay",
        _ => bail!("reach is auto, direct or relay"),
    };
    let store = core.store();
    let prev = store.llm_provider(&input.id).await?;
    if let Some(old) = &prev
        && old.served_model_name != p.served_model_name
        && old.enabled
    {
        bail!("turn the provider off before changing its served model name");
    }
    let now = kls_store::now_ms();
    let mut key = None;
    let key_sha256 = match &prev {
        Some(old) if !old.key_sha256.is_empty() => old.key_sha256.clone(),
        _ => {
            let k = new_key();
            let h = hex::encode(Sha256::digest(k.as_bytes()));
            crate::vault::put_secret(
                core,
                &vault_provider(&input.id),
                &key_env(&input.id),
                &format!("{} client key", input.id),
                kls_vault::SecretString::new(k.clone()),
            )
            .await?;
            key = Some(k);
            h
        }
    };
    let row = LlmProvider {
        id: input.id.clone(),
        name: if input.name.trim().is_empty() {
            input.id.clone()
        } else {
            input.name.trim().chars().take(80).collect()
        },
        node_id: input.node_id.clone(),
        card_id: p.card.clone().unwrap_or_default(),
        profile_id: p.id.clone(),
        served_model_name: p.served_model_name.clone(),
        managed: true,
        enabled: prev.as_ref().is_some_and(|o| o.enabled),
        dispatch_enabled: prev.as_ref().is_some_and(|o| o.dispatch_enabled),
        reach: reach.into(),
        base_url: prev
            .as_ref()
            .map(|o| o.base_url.clone())
            .unwrap_or_default(),
        port: prev.as_ref().map(|o| o.port).unwrap_or(0),
        key_sha256,
        created_at: prev.as_ref().map(|o| o.created_at).unwrap_or(now),
        updated_at: now,
    };
    store.upsert_llm_provider(&row).await?;
    core.emit(
        kinds::PROVIDER_SAVED,
        &row.id,
        &json!({ "node": row.node_id, "profile": row.profile_id, "model": row.served_model_name }),
    )
    .await?;
    Ok((row, key))
}

fn new_key() -> String {
    use rand::RngCore;
    let mut b = [0u8; 24];
    rand::rng().fill_bytes(&mut b);
    format!("kls-local-{}", hex::encode(b))
}

async fn get(core: &Core, id: &str) -> Result<LlmProvider> {
    core.store()
        .llm_provider(id)
        .await?
        .ok_or_else(|| anyhow!("no provider {id}"))
}

/// Asks the broker to start the provider's server.
pub async fn enable(core: &Core, id: &str) -> Result<HostActionRow> {
    let mut p = get(core, id).await?;
    let prof = rollout::profile_for(core, &p).await?;
    let row = rollout::send(core, &p, &prof, "server_start").await?;
    p.enabled = true;
    p.updated_at = kls_store::now_ms();
    core.store().upsert_llm_provider(&p).await?;
    core.emit(kinds::PROVIDER_ENABLED, id, &json!({ "action": row.id }))
        .await?;
    Ok(row)
}

/// Asks the broker to stop the provider's server.
pub async fn disable(core: &Core, id: &str) -> Result<HostActionRow> {
    let p = get(core, id).await?;
    let row = request_action(
        core,
        ActionRequest::new(&p.node_id, "server_stop", origin()).param("provider_id", &p.id),
    )
    .await?;
    super::power::mark_off(core, p, &row.id).await?;
    Ok(row)
}

/// Switches the active launch profile; the served model name must stay.
pub async fn switch_profile(
    core: &Core,
    id: &str,
    profile_id: &str,
) -> Result<Option<HostActionRow>> {
    let mut p = get(core, id).await?;
    let prof = profile(core, profile_id).await?;
    if prof.served_model_name != p.served_model_name {
        bail!(
            "{} serves {}, not {}",
            profile_id,
            prof.served_model_name,
            p.served_model_name
        );
    }
    rollout::forgive(core, id).await?;
    let row = if p.enabled {
        Some(rollout::send(core, &p, &prof, "profile_switch").await?)
    } else {
        None
    };
    p.profile_id = profile_id.into();
    p.updated_at = kls_store::now_ms();
    core.store().upsert_llm_provider(&p).await?;
    core.emit(kinds::PROVIDER_SAVED, id, &json!({ "profile": profile_id }))
        .await?;
    Ok(row)
}

/// Turns belai dispatch on or off for a provider.
pub async fn set_dispatch(core: &Core, id: &str, on: bool) -> Result<LlmProvider> {
    let mut p = get(core, id).await?;
    p.dispatch_enabled = on;
    p.updated_at = kls_store::now_ms();
    core.store().upsert_llm_provider(&p).await?;
    core.emit(kinds::PROVIDER_DISPATCH, id, &json!({ "on": on }))
        .await?;
    if on {
        publish(core, &p).await?;
    }
    Ok(p)
}

/// Saves the provider document in the library and installs it on every
/// belai host that takes library installs. Returns how many hosts were
/// asked; a host that refuses is recorded by the dispatch path and skipped.
/// In a process with no node server (the CLI) nobody is asked here: the
/// server's sweep (`sync_hosts`) installs the saved document.
pub async fn publish(core: &Core, p: &LlmProvider) -> Result<usize> {
    let doc = dispatch_doc(core, p).await?;
    let name = vault_provider(&p.id);
    let (item, version) = crate::vault::save_library(
        core,
        "",
        "provider",
        &name,
        &format!("{} served by a local broker", p.served_model_name),
        &serde_json::to_string_pretty(&doc)?,
        "llm dispatch",
    )
    .await?;
    let Ok(gw) = core.gateway() else { return Ok(0) };
    let live = gw.online().await;
    let mut asked = 0;
    for n in core.store().nodes().await? {
        if !takes_provider(&n, &live) {
            continue;
        }
        if install_on(core, &n, p, &item, &name, version).await {
            asked += 1;
        }
    }
    Ok(asked)
}

/// Installs each offered provider's saved document on every online belai
/// host that takes library installs and does not list it in its inventory
/// yet: a host that joined or came back after the provider was offered, or
/// one the CLI offered it to (the CLI has no node server to ask). `asked`
/// remembers what was sent this run, so a host that refuses (its
/// `sync.providers` is off) is not asked again until the document changes.
pub async fn sync_hosts(
    core: &Core,
    asked: &mut std::collections::HashSet<(String, String, i64)>,
) -> Result<usize> {
    let offered = dispatchable(core).await?;
    if offered.is_empty() {
        return Ok(0);
    }
    let Ok(gw) = core.gateway() else { return Ok(0) };
    let live = gw.online().await;
    let nodes = core.store().nodes().await?;
    let mut sent = 0;
    for p in &offered {
        let name = vault_provider(&p.id);
        let Some(item) = core.store().library_item_by_name("provider", &name).await? else {
            continue;
        };
        let Some(latest) = core.store().library_latest(&item.id).await? else {
            continue;
        };
        for n in nodes.iter().filter(|n| takes_provider(n, &live)) {
            let has = n
                .host
                .capabilities
                .inventory
                .iter()
                .any(|r| r.kind == "provider" && r.name == name);
            let key = (n.id.clone(), p.id.clone(), latest.version);
            if has || asked.contains(&key) {
                continue;
            }
            asked.insert(key);
            if install_on(core, n, p, &item.id, &name, latest.version).await {
                sent += 1;
            }
        }
    }
    Ok(sent)
}

/// A live belai host (not a broker) that takes library installs.
fn takes_provider(n: &kls_store::Node, live: &[String]) -> bool {
    n.kind == "node"
        && n.revoked_at.is_none()
        && live.contains(&n.id)
        && n.host.capabilities.takes_dispatch("library_install")
}

async fn install_on(
    core: &Core,
    n: &kls_store::Node,
    p: &LlmProvider,
    item: &str,
    name: &str,
    version: i64,
) -> bool {
    let r = crate::hosts::library_dispatch_with(
        core,
        &n.id,
        "library_install",
        vec![crate::gateway::LibraryRef {
            kind: "provider".into(),
            id: item.to_string(),
            name: name.to_string(),
            version,
            sha256: String::new(),
        }],
        false,
        true,
        origin(),
    )
    .await;
    match r {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!("provider {} not installed on {}: {e:#}", p.id, n.name);
            false
        }
    }
}

/// The provider's client key, read from the vault for one call.
pub async fn client_key(core: &Core, id: &str, purpose: &str) -> Result<String> {
    let grant = crate::vault::grant_for_node(core, &[vault_provider(id)], 60_000, purpose, None)
        .await?
        .ok_or_else(|| anyhow!("no client key for {id} in the vault"))?;
    grant
        .secrets
        .first()
        .map(|s| s.value.expose().to_string())
        .ok_or_else(|| anyhow!("no client key for {id}"))
}

/// The vault provider a dispatch to `provider` needs in its grant, when it
/// is a local provider that is on and offered to hosts.
pub async fn grant_for_dispatch(core: &Core, provider: &str) -> Result<Option<String>> {
    let Some(id) = provider.strip_prefix("local-") else {
        return Ok(None);
    };
    Ok(core
        .store()
        .llm_provider(id)
        .await?
        .filter(|p| p.enabled && p.dispatch_enabled)
        .map(|p| vault_provider(&p.id)))
}

/// Replaces the client key: a new value in the vault, its hash on the
/// broker. Returns the new key, shown once.
pub async fn rotate_key(core: &Core, id: &str) -> Result<String> {
    let mut p = get(core, id).await?;
    let k = new_key();
    crate::vault::put_secret(
        core,
        &vault_provider(id),
        &key_env(id),
        &format!("{id} client key"),
        kls_vault::SecretString::new(k.clone()),
    )
    .await?;
    p.key_sha256 = hex::encode(Sha256::digest(k.as_bytes()));
    p.updated_at = kls_store::now_ms();
    core.store().upsert_llm_provider(&p).await?;
    if p.enabled {
        request_action(
            core,
            ActionRequest::new(&p.node_id, "key_rotate", origin())
                .param("provider_id", id)
                .param("key_hashes", &p.key_sha256),
        )
        .await?;
    }
    Ok(k)
}

pub async fn delete(core: &Core, id: &str) -> Result<bool> {
    let p = get(core, id).await?;
    if p.enabled {
        bail!("turn {id} off first");
    }
    let gone = core.store().delete_llm_provider(id).await?;
    core.store().delete_provider_run(id).await?;
    if super::idle::limit(core, id).await? > 0 {
        super::idle::set_limit(core, id, 0).await?;
    }
    if let Some(s) = crate::vault::existing_secret(core, &vault_provider(id), &key_env(id)).await? {
        crate::vault::delete_secret(core, &s.id).await?;
    }
    core.emit(kinds::PROVIDER_DELETED, id, &json!({})).await?;
    Ok(gone)
}

/// The URL a client uses: the broker's advertised proxy, or the relay.
pub async fn endpoint(core: &Core, p: &LlmProvider) -> Result<String> {
    if p.reach != "relay"
        && let Some(u) = direct_url(core, p).await?
    {
        return Ok(u);
    }
    // belai accepts exactly keleustes-relay://<id>/v1 (provider.ValidRelayBaseURL).
    Ok(format!("keleustes-relay://{}/v1", p.id))
}

/// The broker's own proxy address plus `/v1`, when its last status reported one.
pub async fn direct_url(core: &Core, p: &LlmProvider) -> Result<Option<String>> {
    Ok(core
        .broker_status_of(&p.node_id)
        .await?
        .map(|(_, _, caps)| caps.proxy_url)
        .filter(|u| !u.is_empty())
        .map(|u| format!("{}/v1", u.trim_end_matches('/'))))
}

/// The `libitem.Provider` document a belai host installs when dispatch is
/// on: a `keleustes-broker` provider whose key comes from a grant. No key
/// value is in it.
pub async fn dispatch_doc(core: &Core, p: &LlmProvider) -> Result<Value> {
    // The context window the running server reported, when there is one.
    let ctx = core
        .broker_status_of(&p.node_id)
        .await?
        .and_then(|(_, s, _)| s.servers.into_iter().find(|v| v.provider_id == p.id))
        .map(|v| v.max_model_len)
        .filter(|n| *n > 0);
    let mut model = json!({ "id": p.served_model_name, "name": p.name });
    if let Some(n) = ctx {
        model["context_window"] = json!(n);
    }
    Ok(json!({
        "name": vault_provider(&p.id),
        "providers": {
            vault_provider(&p.id): {
                "kind": "keleustes-broker",
                "api": "openai-chat",
                "base_url": endpoint(core, p).await?,
                "api_key_env": key_env(&p.id),
                "models": [model],
            }
        }
    }))
}

/// A local model a belai session can run on: the provider name a belai host
/// knows it by (`local-<id>`) and the model name it serves.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionModel {
    pub provider: String,
    pub model: String,
    /// The provider's display name.
    pub name: String,
    /// The broker node serving it.
    pub node_id: String,
    /// Its server is on and it is offered to belai hosts. When not, starting
    /// a session on it turns both on first ([`ready_for_session`]).
    pub ready: bool,
}

/// Every local model a session may pick, ready ones first, then by model.
pub async fn session_models(core: &Core) -> Result<Vec<SessionModel>> {
    let mut out: Vec<SessionModel> = core
        .store()
        .llm_providers()
        .await?
        .into_iter()
        .filter(|p| !p.served_model_name.is_empty())
        .map(|p| SessionModel {
            provider: vault_provider(&p.id),
            model: p.served_model_name.clone(),
            name: p.name.clone(),
            node_id: p.node_id.clone(),
            ready: p.enabled && p.dispatch_enabled,
        })
        .collect();
    out.sort_by(|a, b| b.ready.cmp(&a.ready).then_with(|| a.model.cmp(&b.model)));
    Ok(out)
}

/// Before a session starts on a local provider (`local-<id>`): starts its
/// server when it is off and offers it to belai hosts when it is not.
/// Returns whether anything had to change; a provider name that is not a
/// local one is left alone.
pub async fn ready_for_session(core: &Core, provider: &str) -> Result<bool> {
    let Some(id) = provider.strip_prefix("local-") else {
        return Ok(false);
    };
    let p = get(core, id).await?;
    if p.enabled && p.dispatch_enabled {
        return Ok(false);
    }
    if !p.enabled {
        enable(core, id).await?;
    }
    if !p.dispatch_enabled {
        set_dispatch(core, id, true).await?;
    }
    Ok(true)
}

/// Providers that are on and offered to belai hosts.
pub async fn dispatchable(core: &Core) -> Result<Vec<LlmProvider>> {
    Ok(core
        .store()
        .llm_providers()
        .await?
        .into_iter()
        .filter(|p| p.enabled && p.dispatch_enabled)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_names() {
        assert!(valid_id("gemma-4-e4b"));
        assert!(!valid_id("4b"));
        assert!(!valid_id("Gemma"));
        assert!(!valid_id(""));
        assert_eq!(key_env("gemma-4-e4b"), "KLS_LOCAL_GEMMA_4_E4B_KEY");
        assert_eq!(vault_provider("x"), "local-x");
    }

    #[tokio::test]
    async fn every_local_model_is_offered_to_sessions_ready_ones_first() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path(), None).await.unwrap();
        let store = core.store();
        for (id, model, on) in [
            ("minicpm", "minicpm4.1-8b", false),
            ("nanbeige", "nanbeige4.1-3b", true),
        ] {
            store
                .upsert_llm_provider(&LlmProvider {
                    id: id.into(),
                    name: id.into(),
                    node_id: "b1".into(),
                    served_model_name: model.into(),
                    enabled: on,
                    dispatch_enabled: on,
                    reach: "auto".into(),
                    ..Default::default()
                })
                .await
                .unwrap();
        }
        let list = session_models(&core).await.unwrap();
        let got: Vec<_> = list
            .iter()
            .map(|m| (m.provider.as_str(), m.model.as_str(), m.ready))
            .collect();
        assert_eq!(
            got,
            vec![
                ("local-nanbeige", "nanbeige4.1-3b", true),
                ("local-minicpm", "minicpm4.1-8b", false),
            ]
        );
        // Ready already, or not a local provider: nothing to do.
        assert!(!ready_for_session(&core, "local-nanbeige").await.unwrap());
        assert!(!ready_for_session(&core, "anthropic").await.unwrap());
        assert!(ready_for_session(&core, "local-nobody").await.is_err());
    }

    #[tokio::test]
    async fn seeds_load_once_and_builtins_are_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path(), None).await.unwrap();
        let n = ensure_seed_profiles(&core).await.unwrap();
        assert_eq!(n, seeds::all().len());
        assert_eq!(ensure_seed_profiles(&core).await.unwrap(), 0);
        let p = profile(&core, "gemma-4-e4b-llama-vulkan-q4km")
            .await
            .unwrap();
        assert!(p.preferred);
        assert!(save_profile(&core, &p).await.is_err());
        let mut copy = p.clone();
        copy.id = "my-gemma".into();
        save_profile(&core, &copy).await.unwrap();
    }

    #[tokio::test]
    async fn a_provider_needs_a_broker_and_its_key_hash_matches_the_vault() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path(), None).await.unwrap();
        ensure_seed_profiles(&core).await.unwrap();
        let store = core.store();
        let info = kls_store::HostInfo::default();
        store
            .insert_join_token_kind("t1", "h", "", i64::MAX, "broker")
            .await
            .unwrap();
        store
            .insert_node_kind("b1", "gpu box", &info, "s1", "t1", "broker")
            .await
            .unwrap();
        store
            .insert_join_token_kind("t2", "h2", "", i64::MAX, "node")
            .await
            .unwrap();
        store
            .insert_node_kind("n1", "laptop", &info, "s2", "t2", "node")
            .await
            .unwrap();
        let input = |node: &str| ProviderInput {
            id: "gemma".into(),
            node_id: node.into(),
            profile_id: "gemma-4-e2b-llama-vulkan-q4km".into(),
            ..Default::default()
        };
        assert!(save(&core, input("n1")).await.is_err());
        let (p, key) = save(&core, input("b1")).await.unwrap();
        let key = key.unwrap();
        assert_eq!(p.key_sha256, hex::encode(Sha256::digest(key.as_bytes())));
        assert_eq!(p.served_model_name, "gemma-4-e2b");
        // Saving again keeps the key.
        let (_, again) = save(&core, input("b1")).await.unwrap();
        assert!(again.is_none());
        // A switch to another model's profile is refused.
        assert!(
            switch_profile(&core, "gemma", "gemma-4-e4b-llama-vulkan-q4km")
                .await
                .is_err()
        );
        switch_profile(&core, "gemma", "gemma-4-e2b-vllm-cpu-bf16")
            .await
            .unwrap();
        let doc = dispatch_doc(&core, &get(&core, "gemma").await.unwrap())
            .await
            .unwrap();
        assert_eq!(
            doc["providers"]["local-gemma"]["base_url"],
            "keleustes-relay://gemma/v1"
        );
        assert_eq!(
            doc["providers"]["local-gemma"]["api_key_env"],
            "KLS_LOCAL_GEMMA_KEY"
        );
        assert!(!doc.to_string().contains(&key));
        assert!(delete(&core, "gemma").await.unwrap());
    }

    #[derive(Default)]
    struct Gw {
        sent: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl crate::gateway::NodeGateway for Gw {
        async fn online(&self) -> Vec<String> {
            vec!["n1".into()]
        }
        async fn dispatch(&self, node: &str, _: crate::DispatchSpec) -> Result<String> {
            self.sent.lock().unwrap().push(node.into());
            Ok("d1".into())
        }
        async fn job(
            &self,
            _: Option<&str>,
            _: &str,
            _: &str,
            _: crate::gateway::JobNeeds,
            _: i64,
        ) -> Result<crate::gateway::JobOutcome> {
            bail!("no jobs")
        }
    }

    #[tokio::test]
    async fn the_sweep_installs_an_offered_provider_once_on_hosts_that_lack_it() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path(), None).await.unwrap();
        ensure_seed_profiles(&core).await.unwrap();
        let store = core.store();
        store
            .insert_join_token_kind("t1", "h", "", i64::MAX, "broker")
            .await
            .unwrap();
        store
            .insert_node_kind("b1", "gpu box", &Default::default(), "s1", "t1", "broker")
            .await
            .unwrap();
        let mut host = kls_store::HostInfo::default();
        host.capabilities.dispatch_kinds = vec!["library_install".into()];
        store
            .insert_join_token_kind("t2", "h2", "", i64::MAX, "node")
            .await
            .unwrap();
        store
            .insert_node_kind("n1", "laptop", &host, "s2", "t2", "node")
            .await
            .unwrap();
        let (mut p, _) = save(
            &core,
            ProviderInput {
                id: "gemma".into(),
                node_id: "b1".into(),
                profile_id: "gemma-4-e2b-llama-vulkan-q4km".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        p.enabled = true;
        store.upsert_llm_provider(&p).await.unwrap();

        // Offered with no node server (the CLI): saved, nobody asked.
        set_dispatch(&core, "gemma", true).await.unwrap();
        let gw = std::sync::Arc::new(Gw::default());
        core.set_gateway(gw.clone());
        let mut asked = std::collections::HashSet::new();
        assert_eq!(sync_hosts(&core, &mut asked).await.unwrap(), 1);
        assert_eq!(gw.sent.lock().unwrap().as_slice(), ["n1"]);
        // Not asked again for the same version, refused or not.
        assert_eq!(sync_hosts(&core, &mut asked).await.unwrap(), 0);

        // A host that lists it in its inventory is not asked.
        let mut asked = std::collections::HashSet::new();
        host.capabilities.inventory = vec![kls_store::InventoryRef {
            kind: "provider".into(),
            name: "local-gemma".into(),
            ..Default::default()
        }];
        store.update_node_host("n1", &host).await.unwrap();
        assert_eq!(sync_hosts(&core, &mut asked).await.unwrap(), 0);

        // Nothing offered, nothing sent.
        host.capabilities.inventory.clear();
        store.update_node_host("n1", &host).await.unwrap();
        set_dispatch(&core, "gemma", false).await.unwrap();
        assert_eq!(sync_hosts(&core, &mut asked).await.unwrap(), 0);
    }
}
