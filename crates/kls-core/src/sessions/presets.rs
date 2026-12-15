//! Named New session settings: the agent and its options, saved from the
//! dialog and loaded back into it. A preset holds no task and no directory.
//! Saving and deleting are audited (`session_preset`), and refused under the
//! kill switch as any other change is.

use super::start::audit;
use crate::Core;
use crate::control;
use crate::hosts::Origin;
use anyhow::{Result, bail};
use kls_store::presets::SessionPreset;
use serde_json::json;

pub mod kinds {
    /// Subject: the preset id. Data: `{name, harness, op}`.
    pub const PRESET_CHANGED: &str = "preset.changed";
}

/// The longest preset name.
pub const MAX_NAME: usize = 60;
/// The most a preset's fields may hold.
pub const MAX_FIELDS: usize = 64 << 10;

/// A name fit for a preset, or why not.
pub fn check_name(name: &str) -> std::result::Result<String, String> {
    let n = name.trim();
    if n.is_empty() {
        return Err("name the preset".into());
    }
    if n.chars().count() > MAX_NAME {
        return Err(format!("a preset name has at most {MAX_NAME} characters"));
    }
    if n.chars().any(char::is_control) {
        return Err("a preset name is one line of text".into());
    }
    Ok(n.to_string())
}

/// Every preset, by name.
pub async fn list(core: &Core) -> Result<Vec<SessionPreset>> {
    core.store().session_presets().await
}

/// Saves `fields` (the dialog's, as JSON) under `name`, replacing one of the
/// same name.
pub async fn save(
    core: &Core,
    name: &str,
    harness: &str,
    node_id: Option<&str>,
    fields: &serde_json::Value,
    origin: &Origin,
) -> Result<SessionPreset> {
    let name = check_name(name).map_err(anyhow::Error::msg)?;
    let fields_json = serde_json::to_string(fields)?;
    if fields_json.len() > MAX_FIELDS {
        bail!("the preset is too large");
    }
    control::check(core, "preset", &name, &origin.label()).await?;
    let p = core
        .store()
        .put_session_preset(&SessionPreset {
            id: uuid::Uuid::now_v7().to_string(),
            name: name.clone(),
            harness: harness.into(),
            node_id: node_id.filter(|n| !n.is_empty()).map(String::from),
            fields_json,
            ..Default::default()
        })
        .await?;
    changed(core, &p, "save", origin).await;
    Ok(p)
}

/// Deletes the preset `id`.
pub async fn delete(core: &Core, id: &str, origin: &Origin) -> Result<()> {
    let Some(p) = list(core).await?.into_iter().find(|p| p.id == id) else {
        bail!("that preset does not exist");
    };
    control::check(core, "preset", &p.name, &origin.label()).await?;
    core.store().delete_session_preset(id).await?;
    changed(core, &p, "delete", origin).await;
    Ok(())
}

async fn changed(core: &Core, p: &SessionPreset, op: &str, origin: &Origin) {
    let data = json!({"name": p.name, "harness": p.harness, "op": op});
    let _ = core.emit(kinds::PRESET_CHANGED, &p.id, &data).await;
    audit(
        core,
        "session_preset",
        "user",
        format!("session preset {op} {:?} by {}", p.name, origin.label()),
        json!({ "preset": p.id, "name": p.name }),
        json!({ "op": op, "harness": p.harness, "node": p.node_id, "origin": origin }),
        p.node_id.as_deref().unwrap_or_default(),
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn presets_save_by_name_and_are_audited() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path(), None).await.unwrap();
        let o = Origin::owner("sessions/new");
        let a = save(&core, " review ", "claude-code", None, &json!({"x": 1}), &o)
            .await
            .unwrap();
        assert_eq!(a.name, "review");
        let b = save(&core, "review", "codex", Some("n1"), &json!({"x": 2}), &o)
            .await
            .unwrap();
        assert_eq!(b.id, a.id, "same name, same preset");
        assert_eq!(
            (b.harness.as_str(), b.node_id.as_deref()),
            ("codex", Some("n1"))
        );
        assert_eq!(list(&core).await.unwrap().len(), 1);
        assert!(save(&core, " ", "", None, &json!({}), &o).await.is_err());
        assert!(save(&core, "a\nb", "", None, &json!({}), &o).await.is_err());
        delete(&core, &a.id, &o).await.unwrap();
        assert!(list(&core).await.unwrap().is_empty());
        assert!(delete(&core, &a.id, &o).await.is_err());
        let audited = core
            .audit_entries(&Default::default())
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "session_preset")
            .count();
        assert_eq!(audited, 3);
        control::stop(&core, "test").await.unwrap();
        assert!(save(&core, "x", "", None, &json!({}), &o).await.is_err());
    }
}
