//! `keleustes llm …`: local model providers from the command line
//! (docs/local-llm.md). Every change goes through `kls_core::llm::providers`,
//! the same code as the Local models screen; starting and stopping a server
//! is a host action the running app delivers to the broker.

use anyhow::Result;
use clap::Subcommand;
use kls_core::Core;
use kls_core::llm::providers::{self, ProviderInput};
use serde_json::json;

#[derive(Subcommand)]
pub enum LlmCmd {
    /// Brokers, with their last status.
    Brokers,
    /// Providers and their state.
    Providers,
    /// Launch profiles (built in and saved).
    Profiles,
    /// Create or update a provider. A new provider's client key is printed once.
    Add {
        id: String,
        /// The broker node id.
        #[arg(long)]
        broker: String,
        /// The launch profile id.
        #[arg(long)]
        profile: String,
        #[arg(long, default_value = "")]
        name: String,
        /// auto, direct or relay.
        #[arg(long, default_value = "auto")]
        reach: String,
    },
    /// Start the provider's server on its broker.
    Enable { id: String },
    /// Stop the provider's server.
    Disable { id: String },
    /// Switch the provider to another launch profile of the same model.
    Switch { id: String, profile: String },
    /// Offer the provider to belai hosts (on) or stop offering it (off).
    Dispatch { id: String, state: String },
    /// Replace the client key; the new key is printed once.
    RotateKey { id: String },
    /// Delete a provider that is off.
    Remove { id: String },
    /// Suggest a session title for a prompt (naming check).
    Title { prompt: String },
}

pub async fn run(core: &Core, cmd: &LlmCmd) -> Result<i32> {
    providers::ensure_seed_profiles(core).await?;
    let out =
        |v: serde_json::Value| println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    match cmd {
        LlmCmd::Brokers => {
            let mut rows = Vec::new();
            for n in core
                .store()
                .nodes()
                .await?
                .into_iter()
                .filter(|n| n.kind == "broker")
            {
                let st = core.broker_status_of(&n.id).await?;
                rows.push(json!({
                    "id": n.id, "name": n.name,
                    "statusAt": st.as_ref().map(|s| s.0),
                    "status": st.as_ref().map(|s| &s.1),
                    "caps": st.as_ref().map(|s| &s.2),
                }));
            }
            out(json!(rows));
        }
        LlmCmd::Providers => {
            let rows: Vec<_> = core
                .store()
                .llm_providers()
                .await?
                .into_iter()
                .map(|p| {
                    json!({
                        "id": p.id, "name": p.name, "broker": p.node_id, "profile": p.profile_id,
                        "model": p.served_model_name, "enabled": p.enabled,
                        "dispatch": p.dispatch_enabled, "reach": p.reach,
                    })
                })
                .collect();
            out(json!(rows));
        }
        LlmCmd::Profiles => {
            let rows: Vec<_> = core
                .store()
                .launch_profiles("")
                .await?
                .into_iter()
                .map(|p| json!({ "id": p.id, "name": p.name, "runtime": p.runtime, "preferred": p.preferred, "builtin": p.builtin }))
                .collect();
            out(json!(rows));
        }
        LlmCmd::Add {
            id,
            broker,
            profile,
            name,
            reach,
        } => {
            let (p, key) = providers::save(
                core,
                ProviderInput {
                    id: id.clone(),
                    name: name.clone(),
                    node_id: broker.clone(),
                    profile_id: profile.clone(),
                    reach: reach.clone(),
                },
            )
            .await?;
            out(json!({ "id": p.id, "model": p.served_model_name }));
            if let Some(k) = key {
                eprintln!(
                    "Client key (shown once, kept in the vault as {}): {k}",
                    providers::vault_provider(id)
                );
            }
        }
        LlmCmd::Enable { id } => out(json!({ "action": providers::enable(core, id).await?.id })),
        LlmCmd::Disable { id } => out(json!({ "action": providers::disable(core, id).await?.id })),
        LlmCmd::Switch { id, profile } => out(
            json!({ "action": providers::switch_profile(core, id, profile).await?.map(|r| r.id) }),
        ),
        LlmCmd::Dispatch { id, state } => {
            let on = match state.as_str() {
                "on" => true,
                "off" => false,
                _ => anyhow::bail!("dispatch is on or off"),
            };
            out(
                json!({ "id": id, "dispatch": providers::set_dispatch(core, id, on).await?.dispatch_enabled }),
            )
        }
        LlmCmd::RotateKey { id } => {
            let k = providers::rotate_key(core, id).await?;
            eprintln!("New client key (shown once): {k}");
        }
        LlmCmd::Remove { id } => {
            out(json!({ "id": id, "removed": providers::delete(core, id).await? }))
        }
        LlmCmd::Title { prompt } => println!(
            "{}",
            kls_core::llm::naming::suggest_title(core, prompt).await
        ),
    }
    Ok(0)
}
