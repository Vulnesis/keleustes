//! Launch profiles in the library folder (docs/local-llm.md, Profiles as
//! files): `launch-profiles/<id>.yaml`.
//!
//! - A person's profile is a file, unless it holds what a file cannot
//!   ([`file::check`]); then it stays in the app only.
//! - A file with a built-in's id is used in its place. Deleting the file
//!   puts the built-in back.
//! - The built-in ones are copied to `builtin/launch-profiles/` with the
//!   other shipped files.

use std::sync::Arc;

use anyhow::{Result, bail};
use kls_llm_presets::{LaunchProfile, file, seeds};
use kls_store::llm::LaunchProfileRow;

use super::{providers, rollout};
use crate::Core;
use crate::library_fs::{self, FileKind};

pub const KIND: &str = "launch-profile";

/// Adds launch profiles to the library sync.
pub fn register() {
    library_fs::register(Arc::new(Files));
}

fn shipped(id: &str) -> Option<LaunchProfile> {
    seeds::all().into_iter().find(|p| p.id == id)
}

/// A provider keeps the model name its clients ask for, so a profile it uses
/// cannot change it.
async fn same_served_name(core: &Core, p: &LaunchProfile) -> Result<()> {
    for x in core.store().llm_providers().await? {
        if x.profile_id == p.id && x.served_model_name != p.served_model_name {
            bail!(
                "provider {} uses {} as {}; served_model_name cannot change while it does",
                x.id,
                p.id,
                x.served_model_name
            );
        }
    }
    Ok(())
}

fn text_of(r: &LaunchProfileRow) -> Option<String> {
    let p: LaunchProfile = serde_json::from_str(&r.profile_json).ok()?;
    file::check(&p).ok()?;
    file::render(&p).ok()
}

struct Files;

#[async_trait::async_trait]
impl FileKind for Files {
    fn kind(&self) -> &'static str {
        KIND
    }
    fn dir(&self) -> &'static str {
        file::DIR
    }
    fn ext(&self) -> &'static str {
        "yaml"
    }

    async fn held(&self, core: &Core) -> Result<Vec<(String, String, String)>> {
        Ok(core
            .store()
            .launch_profiles("")
            .await?
            .into_iter()
            .filter(|r| !r.builtin)
            .filter_map(|r| text_of(&r).map(|t| (r.id.clone(), r.id, t)))
            .collect())
    }

    async fn check(&self, core: &Core, name: &str, text: &str, _: Option<&str>) -> Result<()> {
        let p = file::parse(name, text)?;
        // One kept in the app only has no file to be replaced by.
        if let Some(r) = core.store().launch_profile(name).await?
            && !r.builtin
            && text_of(&r).is_none()
        {
            bail!("{name} is a profile in Models that cannot be a file; use another name");
        }
        same_served_name(core, &p).await
    }

    async fn apply(&self, core: &Core, name: &str, text: &str, _: Option<&str>) -> Result<String> {
        let p = file::parse(name, text)?;
        providers::put_profile(core, &p, false).await?;
        rollout::changed(core, name).await?;
        Ok(name.to_string())
    }

    async fn remove(&self, core: &Core, id: &str) -> Result<bool> {
        if let Some(p) = shipped(id) {
            same_served_name(core, &p).await?;
            providers::put_profile(core, &p, true).await?;
            rollout::changed(core, id).await?;
            return Ok(true);
        }
        let all = core.store().llm_providers().await?;
        if let Some(x) = all.iter().find(|x| x.profile_id == id) {
            bail!(
                "provider {} uses {id}; switch it to another profile first",
                x.id
            );
        }
        core.store().delete_launch_profile(id).await
    }

    fn touches(&self, event_kind: &str) -> bool {
        event_kind == super::kinds::PROFILE_SAVED
    }

    async fn effect(&self, core: &Core, name: &str, text: Option<&str>) -> Result<String> {
        let next = match text {
            Some(t) => Some(file::parse(name, t)?),
            None => shipped(name),
        };
        let Some(next) = next else {
            return Ok(String::new());
        };
        let mut on = Vec::new();
        for p in rollout::running(core, name).await? {
            let run = core.store().provider_run(&p.id).await?;
            if !rollout::starts_same(&run.sent_json, &next) {
                on.push(p.id);
            }
        }
        let mut out = String::new();
        if text.is_none() {
            out.push_str("The built-in profile is used again.\n");
        } else if shipped(name).is_some() {
            out.push_str("Used in place of the built-in profile.\n");
        }
        if !on.is_empty() {
            out.push_str(&format!(
                "Restarts the server of {} now. If it does not get ready, the last profile that did is started again.\n",
                on.join(", ")
            ));
        }
        let ctx =
            kls_llm_presets::profile::PlanContext::loopback(next.runtime.preset().default_port);
        let mut plain = next;
        plain.sandbox = Default::default();
        out.push_str(&format!("Runs: {}", plain.plan(&ctx)?.display()));
        Ok(out)
    }
}
