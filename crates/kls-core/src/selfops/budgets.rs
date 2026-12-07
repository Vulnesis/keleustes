//! Budgets: the list with what each has spent, and changes checked against
//! what they name before a person is asked. The ledger keeps the old and new
//! values, so a change can be put back.

use anyhow::{Result, anyhow, bail};
use kls_store::vault::Budget;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json};

use super::ACTOR;
use super::provider::Target;
use crate::Core;
use crate::vault::{self, BudgetCheck, Spend};

/// A budget change waiting for the person. No `after` is a delete.
#[derive(Clone, Debug)]
pub(super) struct Change {
    before: Option<Budget>,
    after: Option<Budget>,
}

/// A field that can be left out (keep) or null (clear).
fn given<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Save {
    #[serde(rename = "action")]
    _action: String,
    #[serde(default)]
    id: String,
    name: Option<String>,
    applies_to: Option<String>,
    subject: Option<String>,
    provider: Option<String>,
    period: Option<String>,
    #[serde(default, deserialize_with = "given")]
    limit_tokens: Option<Option<i64>>,
    #[serde(default, deserialize_with = "given")]
    limit_usd: Option<Option<f64>>,
    alert_at: Option<Vec<i64>>,
    action_at_limit: Option<String>,
}

fn fields(b: &Budget) -> Map<String, Value> {
    let v = json!({
        "name": b.name, "appliesTo": b.applies_to, "subject": b.subject,
        "provider": b.provider, "period": b.period, "limitTokens": b.limit_tokens,
        "limitUsd": b.limit_usd, "alertAt": b.alert_at, "actionAtLimit": b.action_at_limit,
    });
    v.as_object().cloned().unwrap_or_default()
}

pub(super) async fn list(core: &Core) -> Result<Value> {
    let rows: Vec<Value> = vault::budget_statuses(core)
        .await?
        .into_iter()
        .map(|s| {
            let mut m = fields(&s.budget);
            m.insert("id".into(), json!(s.budget.id));
            m.insert("spentTokens".into(), json!(s.spent_tokens));
            m.insert("spentUsd".into(), json!(s.spent_usd));
            Value::Object(m)
        })
        .collect();
    Ok(json!(rows))
}

async fn existing(core: &Core, id: &str) -> Result<Budget> {
    core.store()
        .budget(id)
        .await?
        .ok_or_else(|| anyhow!("no budget {id:?}; budgets.list gives the ids"))
}

/// The preview and the change for `budgets.save`.
pub(super) async fn save(core: &Core, t: &Target, v: &Value) -> Result<(String, Change)> {
    let s: Save = super::actions::args(v)?;
    let before = if s.id.is_empty() {
        None
    } else {
        Some(existing(core, &s.id).await?)
    };
    let mut b = before.clone().unwrap_or_else(|| Budget {
        applies_to: "all".into(),
        period: "month".into(),
        ..Default::default()
    });
    for (field, new) in [
        (&mut b.name, s.name),
        (&mut b.applies_to, s.applies_to),
        (&mut b.subject, s.subject),
        (&mut b.provider, s.provider),
        (&mut b.period, s.period),
        (&mut b.action_at_limit, s.action_at_limit),
    ] {
        if let Some(new) = new {
            *field = new.trim().to_string();
        }
    }
    if let Some(l) = s.limit_tokens {
        b.limit_tokens = l;
    }
    if let Some(l) = s.limit_usd {
        b.limit_usd = l;
    }
    if let Some(a) = s.alert_at {
        b.alert_at = a;
    }
    let mut b = vault::checked_budget(core, &b).await?;
    let mut warn = subject(core, &mut b).await?;
    warn.extend(on_itself(core, t, &b).await?);

    let new = fields(&b);
    let mut lines = match &before {
        None => vec!["new budget".to_string()],
        Some(old) => vec![format!("budget {}", old.name)],
    };
    let old = before.as_ref().map(fields);
    for (k, v) in &new {
        match old.as_ref().and_then(|o| o.get(k)) {
            Some(was) if was == v => {}
            Some(was) => lines.push(format!("{k}: {was} → {v}")),
            None => lines.push(format!("{k}: {v}")),
        }
    }
    if before.is_some() && lines.len() == 1 {
        bail!("nothing would change");
    }
    lines.extend(warn.into_iter().map(|w| format!("Warning: {w}")));
    Ok((
        lines.join("\n"),
        Change {
            before,
            after: Some(b),
        },
    ))
}

/// The preview and the change for `budgets.delete`.
pub(super) async fn delete(core: &Core, v: &Value) -> Result<(String, Change)> {
    let b = existing(core, v["id"].as_str().unwrap_or("")).await?;
    let mut lines = vec![format!("delete budget {}", b.name)];
    lines.extend(fields(&b).iter().map(|(k, v)| format!("{k}: {v}")));
    lines.push("Warning: what it limits is no longer limited by it.".into());
    Ok((
        lines.join("\n"),
        Change {
            before: Some(b),
            after: None,
        },
    ))
}

/// Checks that what the budget names exists. Refuses what can be looked up
/// for certain; warns about names a host may know and this app does not.
async fn subject(core: &Core, b: &mut Budget) -> Result<Vec<String>> {
    let store = core.store();
    let remote = store.providers().await?;
    let local = store.llm_providers().await?;
    let provider = |id: &str| -> Result<()> {
        let known = remote.iter().any(|p| p.id == id)
            || local
                .iter()
                .any(|p| crate::llm::providers::vault_provider(&p.id) == id);
        if !known {
            bail!("no provider {id:?}");
        }
        Ok(())
    };
    if b.provider != "all" {
        for id in b.provider.split(',').map(str::trim) {
            provider(id)?;
        }
    }
    let mut warn = Vec::new();
    match b.applies_to.as_str() {
        "provider" if !b.subject.is_empty() => provider(&b.subject)?,
        "node" if store.node(&b.subject).await?.is_none() => {
            bail!("no node {:?}", b.subject)
        }
        "workflow" => {
            b.subject = store
                .workflow(&b.subject)
                .await?
                .ok_or_else(|| anyhow!("no workflow {:?}", b.subject))?
                .id;
        }
        "agent" if store.agent_profile_by_name(&b.subject).await?.is_none() => {
            warn.push(format!("no agent profile is named {}", b.subject));
        }
        "model" => {
            let known = remote.iter().any(|p| {
                [&p.default_model, &p.fast_model]
                    .into_iter()
                    .chain(&p.models)
                    .any(|m| *m == b.subject || format!("{}/{m}", p.id) == b.subject)
            }) || local.iter().any(|p| {
                let id = crate::llm::providers::vault_provider(&p.id);
                p.served_model_name == b.subject
                    || format!("{id}/{}", p.served_model_name) == b.subject
            });
            if !known {
                warn.push(format!("no provider lists the model {}", b.subject));
            }
        }
        _ => {}
    }
    Ok(warn)
}

/// Says when the budget limits the model this session runs on (a local one
/// has no budget here).
async fn on_itself(core: &Core, t: &Target, b: &Budget) -> Result<Option<String>> {
    let spend = Spend {
        provider: t.provider.clone(),
        model: t.model.clone(),
        ..Default::default()
    };
    if t.local || !vault::budget_applies(b, &spend) {
        return Ok(None);
    }
    let st = vault::budget_status(core, b.clone()).await?;
    Ok(match vault::check_budget(&[st], &spend) {
        BudgetCheck::Block(_) => Some(
            "it is already spent, and Tune's own model is under it: this session stops \
             working once it is applied. Undo it on the Budgets screen."
                .into(),
        ),
        _ if matches!(
            b.action_at_limit.as_str(),
            "hard_stop" | "pause_run" | "escalate_human"
        ) =>
        {
            Some("Tune's own model is under it too, and stops when it is spent.".into())
        }
        _ => None,
    })
}

impl Change {
    pub(super) async fn apply(&self, core: &Core) -> Result<String> {
        const STALE: &str = "the budget changed since this was proposed; list it again";
        let (id, after, done) = match (&self.before, &self.after) {
            (before, Some(b)) => {
                // A budget deleted meanwhile would be saved as a new one.
                if before.is_some() && core.store().budget(&b.id).await?.is_none() {
                    bail!(STALE);
                }
                let b = vault::save_budget(core, b).await?;
                let done = format!("budget {} saved", b.name);
                (b.id.clone(), Some(b), done)
            }
            (Some(b), None) => {
                if !vault::delete_budget_at(core, &b.id, b.revision).await? {
                    bail!(STALE);
                }
                (b.id.clone(), None, format!("budget {} deleted", b.name))
            }
            (None, None) => bail!("nothing to change"),
        };
        core.audit_record(kls_store::audit::LedgerDraft {
            kind: "budget".into(),
            actor: ACTOR.into(),
            actor_kind: "user".into(),
            msg: done.clone(),
            subject: json!({ "budget": id }),
            payload: json!({
                "before": self.before.as_ref().map(fields),
                "after": after.as_ref().map(fields),
            }),
            ..Default::default()
        })
        .await?;
        Ok(done)
    }
}
