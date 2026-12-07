//! `keleustes llm …`: local model providers from the command line
//! (docs/local-llm.md). Every change goes through `kls_core::llm::providers`,
//! the same code as the Local models screen; starting and stopping a server
//! is a host action the running app delivers to the broker.

use anyhow::Result;
use clap::Subcommand;
use kls_core::Core;
use kls_core::hosts::Origin;
use kls_core::llm::models::ModelCard;
use kls_core::llm::providers::{self, ProviderInput};
use kls_core::llm::{local, models, power};
use serde_json::json;
use std::time::Duration;

fn origin() -> Origin {
    Origin::owner("llm")
}

/// A broker by node id or name.
async fn broker_id(core: &Core, s: &str) -> Result<String> {
    let brokers: Vec<_> = core
        .store()
        .nodes()
        .await?
        .into_iter()
        .filter(|n| n.kind == "broker" && n.revoked_at.is_none())
        .collect();
    if let Some(n) = brokers.iter().find(|n| n.id == s) {
        return Ok(n.id.clone());
    }
    let named: Vec<_> = brokers.iter().filter(|n| n.name == s).collect();
    match named.as_slice() {
        [n] => Ok(n.id.clone()),
        [] => anyhow::bail!("no broker {s}"),
        _ => anyhow::bail!("{} brokers are named {s}; use the node id", named.len()),
    }
}

fn card_json(c: &ModelCard) -> serde_json::Value {
    json!({
        "key": c.key(), "meta": c.meta,
        "artifacts": c.artifacts.iter().map(|a| json!({
            "format": a.format, "repo": a.repo, "quant": a.quant, "bytes": a.size(),
            "files": a.files.len(), "mmproj": a.mmproj.is_some(),
        })).collect::<Vec<_>>(),
        "readme_bytes": c.readme.len(),
    })
}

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
    /// Stop every model server on a broker and free its memory; the broker
    /// stays linked.
    Free {
        /// Broker node id or name.
        broker: String,
    },
    /// Stop a broker: its model servers, then its process.
    StopBroker {
        /// Broker node id or name.
        broker: String,
    },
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
    /// Models on each broker's disk and downloads in progress.
    Models,
    /// Model cards Keleustes holds.
    Cards,
    /// Fetch a model card from Hugging Face through a broker and keep it.
    Card {
        /// Broker node id or name.
        broker: String,
        /// Hugging Face repository, such as unsloth/gemma-4-E2B-it-GGUF.
        repo: String,
        #[arg(long, default_value = "main")]
        revision: String,
        /// Ask Hugging Face again instead of the broker's 24 h cache.
        #[arg(long)]
        refresh: bool,
    },
    /// Download a model artifact to a broker. Without --confirm it prints what
    /// would be fetched; pass the broker's name to --confirm to start.
    Pull {
        broker: String,
        repo: String,
        #[arg(long, default_value = "main")]
        revision: String,
        /// gguf, awq, gptq, fp8 or bf16.
        #[arg(long, default_value = "gguf")]
        format: String,
        /// GGUF quant such as Q4_K_M (default: the first of the format).
        #[arg(long, default_value = "")]
        quant: String,
        /// The broker's name, typed to confirm the download.
        #[arg(long, default_value = "")]
        confirm: String,
        /// Seconds to wait for the download (0: return once it is queued).
        #[arg(long, default_value_t = 3600)]
        wait: u64,
    },
    /// Remove a model (repo@revision) from a broker's disk. Without --yes it
    /// prints the path and size.
    Rm {
        broker: String,
        key: String,
        #[arg(long)]
        yes: bool,
    },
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
                .filter(|n| n.kind == "broker" && n.revoked_at.is_none())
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
        LlmCmd::Free { broker } => {
            let node = broker_id(core, broker).await?;
            out(json!({ "broker": node, "stopping": power::free(core, &node).await? }))
        }
        LlmCmd::StopBroker { broker } => {
            let node = broker_id(core, broker).await?;
            let here = local::find().and_then(|e| local::status(&e).ok());
            power::stop_broker(core, &node, here).await?;
            out(json!({ "broker": node, "stopping": true }))
        }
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
        LlmCmd::Models => {
            let (disk, dl) = models::library(core).await?;
            out(json!({ "models": disk, "downloads": dl }));
        }
        LlmCmd::Cards => {
            let rows: Vec<_> = models::cards(core)
                .await?
                .into_iter()
                .map(|c| card_json(&c))
                .collect();
            out(json!(rows));
        }
        LlmCmd::Card {
            broker,
            repo,
            revision,
            refresh,
        } => {
            let node = broker_id(core, broker).await?;
            let c = models::fetch_card(core, &node, repo, revision, *refresh, origin()).await?;
            out(card_json(&c));
        }
        LlmCmd::Pull {
            broker,
            repo,
            revision,
            format,
            quant,
            confirm,
            wait,
        } => {
            let node = broker_id(core, broker).await?;
            let p = models::Pull {
                node_id: node,
                repo: repo.clone(),
                revision: revision.clone(),
                format: format.clone(),
                quant: quant.clone(),
            };
            let pre = models::preview_pull(core, &p, origin()).await?;
            let preview: serde_json::Value =
                serde_json::from_str(&pre.preview_json).unwrap_or_default();
            if confirm.is_empty() {
                out(json!({ "preview": preview }));
                eprintln!("Run again with --confirm <broker name> to download.");
                return Ok(0);
            }
            let row = models::confirm(core, &pre.id, confirm, origin()).await?;
            if *wait == 0 {
                out(json!({ "action": row.id, "state": row.state }));
                return Ok(0);
            }
            let r = models::wait(core, &row.id, Duration::from_secs(*wait)).await?;
            out(json!({ "action": r.id, "state": r.state, "error": r.error,
                "result": serde_json::from_str::<serde_json::Value>(&r.result_json).unwrap_or_default() }));
            return Ok(if r.state == "done" { 0 } else { 1 });
        }
        LlmCmd::Rm { broker, key, yes } => {
            let node = broker_id(core, broker).await?;
            let r = models::remove(core, &node, key, !*yes, origin()).await?;
            let v = if *yes {
                &r.result_json
            } else {
                &r.preview_json
            };
            out(serde_json::from_str(v).unwrap_or_default());
        }
    }
    Ok(0)
}
