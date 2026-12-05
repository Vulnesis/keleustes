//! Model management on a broker: fetch a model card and keep it, pull an
//! artifact (preview, then the person types the broker's name), list what is
//! on disk and downloading, and remove a snapshot. Every step is a host
//! action through [`hosts::request_action`], so the kill switch, policy and
//! audit apply exactly as for any other host action.
//!
//! A card's README is untrusted text from Hugging Face: it is cleaned, capped
//! and kept for display only, never sent to a model or the audit ledger.

use anyhow::{Context, Result, anyhow, bail};
pub use kls_llm_presets::card::ModelCard;
use kls_llm_presets::{LaunchProfile, ModelSource};
use kls_store::host::HostActionRow;
use kls_store::llm::ModelCardRow;
use serde::Serialize;
use std::time::Duration;

use crate::Core;
use crate::hosts::{self, ActionRequest, Origin};

/// The longest README kept with a card.
pub const README_CAP: usize = 64 * 1024;

/// A model on one broker's disk.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct OnDisk {
    pub node_id: String,
    pub broker: String,
    /// `repo@revision`.
    pub key: String,
    pub repo: String,
    pub revision: String,
    pub bytes: u64,
    /// Providers on that broker whose server is running from this model.
    pub in_use: Vec<String>,
}

/// A download a broker reports.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Downloading {
    pub node_id: String,
    pub broker: String,
    pub repo: String,
    pub bytes: u64,
    pub total: u64,
    pub state: String,
    pub error: String,
}

/// What every broker holds and is fetching, from the last status frames.
pub async fn library(core: &Core) -> Result<(Vec<OnDisk>, Vec<Downloading>)> {
    let mut disk = Vec::new();
    let mut dl = Vec::new();
    let providers = core.store().llm_providers().await?;
    let profiles: Vec<(String, LaunchProfile)> = core
        .store()
        .launch_profiles("")
        .await?
        .into_iter()
        .filter_map(|r| Some((r.id.clone(), serde_json::from_str(&r.profile_json).ok()?)))
        .collect();
    for n in core.store().nodes().await? {
        if n.kind != "broker" || n.revoked_at.is_some() {
            continue;
        }
        let Some((_, st, _)) = core.broker_status_of(&n.id).await? else {
            continue;
        };
        for m in &st.models {
            let (repo, revision) = m.key.split_once('@').unwrap_or((m.key.as_str(), ""));
            let in_use = st
                .servers
                .iter()
                .filter(|s| s.state != "stopped")
                .filter_map(|s| providers.iter().find(|p| p.id == s.provider_id))
                .filter(|p| p.node_id == n.id)
                .filter(|p| {
                    profiles
                        .iter()
                        .any(|(id, prof)| *id == p.profile_id && uses(prof, repo))
                })
                .map(|p| p.id.clone())
                .collect();
            disk.push(OnDisk {
                node_id: n.id.clone(),
                broker: n.name.clone(),
                key: m.key.clone(),
                repo: repo.into(),
                revision: revision.into(),
                bytes: m.bytes,
                in_use,
            });
        }
        for d in &st.downloads {
            dl.push(Downloading {
                node_id: n.id.clone(),
                broker: n.name.clone(),
                repo: d.repo.clone(),
                bytes: d.bytes,
                total: d.total,
                state: d.state.clone(),
                error: d.error.clone(),
            });
        }
    }
    Ok((disk, dl))
}

/// Whether a launch profile runs from `repo`: by name for a Hugging Face
/// source, by the broker's `owner--name` directory for a local one.
pub fn uses(p: &LaunchProfile, repo: &str) -> bool {
    match &p.model {
        ModelSource::Hf { repo: r, .. } => r == repo,
        ModelSource::Local { path } => {
            let dir = repo.replacen('/', "--", 1);
            std::path::Path::new(path)
                .components()
                .any(|c| c.as_os_str() == dir.as_str())
        }
        ModelSource::Named { .. } => false,
    }
}

/// Waits for an action to settle (done, failed, refused or cancelled).
pub async fn wait(core: &Core, id: &str, timeout: Duration) -> Result<HostActionRow> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let r = core
            .store()
            .host_action(id)
            .await?
            .ok_or_else(|| anyhow!("action {id} vanished"))?;
        if r.settled() {
            return Ok(r);
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "the broker has not answered action {id} (state {}); is it online and Keleustes running?",
                r.state
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn done(r: &HostActionRow) -> Result<()> {
    if r.state == "done" {
        Ok(())
    } else {
        bail!(
            "{} {}: {}",
            r.kind,
            r.state,
            if r.error.is_empty() {
                "no reason given"
            } else {
                &r.error
            }
        )
    }
}

/// Fetches a card through the broker (which caches it 24 h unless `force`)
/// and keeps it, so the card shows while the broker is offline.
pub async fn fetch_card(
    core: &Core,
    node_id: &str,
    repo: &str,
    revision: &str,
    force: bool,
    origin: Origin,
) -> Result<ModelCard> {
    let mut req = ActionRequest::new(node_id, "card_fetch", origin)
        .param("repo", repo)
        .param(
            "revision",
            if revision.is_empty() {
                "main"
            } else {
                revision
            },
        );
    if force {
        req = req.param("force", "true");
    }
    let row = hosts::request_action(core, req).await?;
    let r = wait(core, &row.id, Duration::from_secs(60)).await?;
    done(&r)?;
    let card: ModelCard =
        serde_json::from_str(&r.result_json).context("the broker's card does not parse")?;
    keep_card(core, node_id, &card).await?;
    Ok(card)
}

/// Stores a card with its README cleaned and capped.
pub async fn keep_card(core: &Core, node_id: &str, card: &ModelCard) -> Result<()> {
    core.store()
        .upsert_model_card(&ModelCardRow {
            id: card.key(),
            repo: card.repo.clone(),
            revision: card.revision.clone(),
            etag: card.etag.clone(),
            meta_json: serde_json::to_string(&card.meta)?,
            artifacts_json: serde_json::to_string(&card.artifacts)?,
            readme: clean_readme(&card.readme),
            fetched_at: if card.fetched_at_ms > 0 {
                card.fetched_at_ms
            } else {
                kls_store::now_ms()
            },
            node_id: node_id.into(),
        })
        .await
}

/// The cards Keleustes holds, newest revision of each repository first.
pub async fn cards(core: &Core) -> Result<Vec<ModelCard>> {
    Ok(core
        .store()
        .model_cards()
        .await?
        .into_iter()
        .filter_map(|r| card_from_row(&r))
        .collect())
}

pub fn card_from_row(r: &ModelCardRow) -> Option<ModelCard> {
    Some(ModelCard {
        repo: r.repo.clone(),
        revision: r.revision.clone(),
        meta: serde_json::from_str(&r.meta_json).ok()?,
        artifacts: serde_json::from_str(&r.artifacts_json).ok()?,
        readme: r.readme.clone(),
        etag: r.etag.clone(),
        fetched_at_ms: r.fetched_at,
    })
}

/// Drops control and bidirectional characters (newlines and tabs stay) and
/// caps the length on a character boundary.
pub fn clean_readme(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(README_CAP));
    for c in s.chars() {
        let bad = (c.is_control() && c != '\n' && c != '\t')
            || matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200B}'..='\u{200F}' | '\u{FEFF}');
        if bad {
            continue;
        }
        if out.len() + c.len_utf8() > README_CAP {
            break;
        }
        out.push(c);
    }
    out
}

/// What to pull.
#[derive(Clone, Debug, Default)]
pub struct Pull {
    pub node_id: String,
    pub repo: String,
    pub revision: String,
    /// gguf, awq, gptq, fp8 or bf16.
    pub format: String,
    /// A GGUF quant such as `Q4_K_M`; empty for the first artifact of the format.
    pub quant: String,
}

/// Asks the broker what a pull would fetch (files, bytes, destination). The
/// returned row's id is the preview a person confirms with [`confirm`].
pub async fn preview_pull(core: &Core, p: &Pull, origin: Origin) -> Result<HostActionRow> {
    let mut req = ActionRequest::new(&p.node_id, "model_pull", origin)
        .param("repo", &p.repo)
        .param(
            "revision",
            if p.revision.is_empty() {
                "main"
            } else {
                &p.revision
            },
        )
        .param("format", &p.format);
    if !p.quant.is_empty() {
        req = req.param("quant", &p.quant);
    }
    req.dry_run = true;
    let row = hosts::request_action(core, req).await?;
    let r = wait(core, &row.id, Duration::from_secs(60)).await?;
    done(&r)?;
    Ok(r)
}

/// Runs a previewed pull or removal once the person typed the broker's name.
/// Returns the queued action; progress arrives on it and in the broker's
/// status downloads.
pub async fn confirm(
    core: &Core,
    preview_id: &str,
    typed_name: &str,
    origin: Origin,
) -> Result<HostActionRow> {
    hosts::confirm(core, preview_id, typed_name, origin).await
}

/// Removes a snapshot from a broker's disk. The broker refuses while a
/// running server uses it. `dry_run` answers with the path and size.
pub async fn remove(
    core: &Core,
    node_id: &str,
    key: &str,
    dry_run: bool,
    origin: Origin,
) -> Result<HostActionRow> {
    let (repo, revision) = key
        .split_once('@')
        .ok_or_else(|| anyhow!("{key} is not repo@revision"))?;
    let mut req = ActionRequest::new(node_id, "model_remove", origin)
        .param("repo", repo)
        .param("revision", revision);
    req.dry_run = dry_run;
    let row = hosts::request_action(core, req).await?;
    let r = wait(core, &row.id, Duration::from_secs(60)).await?;
    done(&r)?;
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readme_drops_controls_and_bidi_and_is_capped() {
        let s = "# Title\n\tok\u{1b}[31m\u{202E}evil\u{200B}";
        assert_eq!(clean_readme(s), "# Title\n\tok[31mevil");
        let long = "é".repeat(README_CAP);
        let c = clean_readme(&long);
        assert!(c.len() <= README_CAP);
        assert!(c.chars().all(|x| x == 'é'));
    }

    #[test]
    fn a_card_round_trips_through_its_row() {
        let card: ModelCard = serde_json::from_value(serde_json::json!({
            "repo": "org/m", "revision": "abc",
            "meta": {"multimodal": false, "gated": false, "chat_template": false}, "artifacts": [], "readme": "hi", "etag": "e", "fetched_at_ms": 5
        }))
        .unwrap();
        let row = ModelCardRow {
            id: card.key(),
            repo: card.repo.clone(),
            revision: card.revision.clone(),
            etag: card.etag.clone(),
            meta_json: serde_json::to_string(&card.meta).unwrap(),
            artifacts_json: "[]".into(),
            readme: card.readme.clone(),
            fetched_at: 5,
            node_id: "n".into(),
        };
        assert_eq!(card_from_row(&row).unwrap(), card);
    }

    #[test]
    fn a_profile_uses_a_repo_by_hf_name_or_local_directory() {
        let mut p: LaunchProfile = serde_json::from_value(serde_json::json!({
            "id": "x", "name": "x", "runtime": "llama-server",
            "model": {"type": "hf", "repo": "org/m-GGUF", "quant": "Q4_K_M"},
            "served_model_name": "m"
        }))
        .unwrap();
        assert!(uses(&p, "org/m-GGUF"));
        assert!(!uses(&p, "org/other"));
        p.model = ModelSource::Local {
            path: "/d/models/org--m-GGUF/abc/m.gguf".into(),
        };
        assert!(uses(&p, "org/m-GGUF"));
        assert!(!uses(&p, "org/m"));
        p.model = ModelSource::Named { id: "m".into() };
        assert!(!uses(&p, "org/m-GGUF"));
    }

    /// The library reads the last status frame; a card is kept with its
    /// README cleaned and read back.
    #[tokio::test]
    async fn the_library_lists_disk_and_downloads_and_cards_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path(), None).await.unwrap();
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
        let st: crate::llm::status::BrokerStatus = serde_json::from_value(serde_json::json!({
            "at_ms": 1,
            "models": [{"key": "org/m-GGUF@abc", "bytes": 42, "path": "/x"}],
            "downloads": [{"repo": "org/n", "bytes": 1, "total": 2, "state": "downloading"}]
        }))
        .unwrap();
        core.broker_status_apply("b1", st).await.unwrap();
        // A revoked broker's last status no longer counts.
        store
            .insert_join_token_kind("t2", "h2", "", i64::MAX, "broker")
            .await
            .unwrap();
        store
            .insert_node_kind("b2", "old box", &info, "s2", "t2", "broker")
            .await
            .unwrap();
        let old: crate::llm::status::BrokerStatus = serde_json::from_value(serde_json::json!({
            "at_ms": 1, "models": [{"key": "org/old@x", "bytes": 1, "path": "/y"}]
        }))
        .unwrap();
        core.broker_status_apply("b2", old).await.unwrap();
        store.revoke_node("b2", "gone").await.unwrap();
        let (disk, dl) = library(&core).await.unwrap();
        assert_eq!(disk.len(), 1);
        assert_eq!(
            (disk[0].repo.as_str(), disk[0].revision.as_str()),
            ("org/m-GGUF", "abc")
        );
        assert_eq!((disk[0].broker.as_str(), disk[0].bytes), ("gpu box", 42));
        assert!(disk[0].in_use.is_empty());
        assert_eq!(dl.len(), 1);
        assert_eq!(dl[0].state, "downloading");

        let card: ModelCard = serde_json::from_value(serde_json::json!({
            "repo": "org/m", "revision": "abc", "meta": {"multimodal": false, "gated": true, "chat_template": false},
            "artifacts": [], "readme": "hi\u{202E}there"
        }))
        .unwrap();
        keep_card(&core, "b1", &card).await.unwrap();
        let kept = cards(&core).await.unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].readme, "hithere");
        assert!(kept[0].meta.gated);
    }
}
