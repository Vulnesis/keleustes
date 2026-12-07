//! The budget and routing rule dialogs: their fields, what they save and
//! what their footers say.

use crate::kit;
use crate::kit::field::{self, Field, Num, Sep};
use crate::theme::palette;
use egui::Ui;
use kls_core::vault::{Budget, BudgetsView, RoutingRule};

const SCOPES: [(&str, &str); 8] = [
    ("all", "All work"),
    ("org", "The whole factory"),
    ("provider", "One provider"),
    ("model", "One model"),
    ("agent", "One agent"),
    ("repo", "One repository"),
    ("workflow", "One workflow"),
    ("node", "One node"),
];
const PERIODS: [(&str, &str); 4] = [
    ("day", "Day"),
    ("week", "Week"),
    ("month", "Month"),
    ("total", "Total"),
];
const ACTIONS: [(&str, &str); 5] = [
    ("alert_only", "Only alert"),
    ("downgrade_to_fast", "Downgrade to the fast model"),
    ("escalate_human", "Ask a person"),
    ("pause_run", "Pause the run"),
    ("hard_stop", "Hard stop"),
];
const ACTION_DEFAULT: &str = "The default in Settings";
/// Kinds of work people route by. A rule may name any other.
const KINDS: [&str; 4] = ["code_smart", "code_fast", "planner_reviewer", "images"];

pub struct BudgetForm {
    b: Budget,
    /// Empty for every provider, which is stored as "all".
    providers: String,
    tokens: String,
    usd: String,
    alerts: Vec<String>,
}

fn usd_rule() -> Num<'static> {
    Num::decimal(0.0, f64::MAX).step(10.0).blank()
}

fn token_rule() -> Num<'static> {
    Num::whole(0, i64::MAX).step(1_000_000.0).blank()
}

/// The label and example of what a scope names, if it names anything.
fn subject_of(scope: &str) -> Option<(&'static str, &'static str)> {
    Some(match scope {
        "all" | "org" => return None,
        "provider" => ("Provider", "Any"),
        "model" => ("Model", "provider/model"),
        "agent" => ("Agent", ""),
        "workflow" => ("Workflow", "workflow id"),
        "node" => ("Node", "node id"),
        _ => ("Repository", "owner/name or owner/*"),
    })
}

/// Likely subjects from what the screen already holds.
fn subjects(scope: &str, view: &BudgetsView) -> Vec<String> {
    let used = |rows: &[kls_core::vault::UsageTotal]| {
        rows.iter()
            .map(|u| u.key.clone())
            .filter(|k| !k.is_empty())
            .collect()
    };
    match scope {
        "provider" => view.providers.iter().map(|p| p.id.clone()).collect(),
        "model" => models(view),
        "agent" => used(&view.by_agent),
        "repo" => used(&view.by_repo),
        "node" => view.hosts.iter().map(|h| h.node_id.clone()).collect(),
        _ => Vec::new(),
    }
}

/// Every known model as `provider/model`.
pub fn models(view: &BudgetsView) -> Vec<String> {
    view.providers
        .iter()
        .flat_map(|p| p.models.iter().map(move |m| format!("{}/{m}", p.id)))
        .collect()
}

impl BudgetForm {
    pub fn new(b: Budget) -> Self {
        Self {
            providers: if b.provider.trim() == "all" {
                String::new()
            } else {
                b.provider.clone()
            },
            tokens: b.limit_tokens.map(|t| t.to_string()).unwrap_or_default(),
            usd: b.limit_usd.map(|u| u.to_string()).unwrap_or_default(),
            alerts: b.alert_at.iter().map(|a| a.to_string()).collect(),
            b,
        }
    }

    pub fn title(&self) -> &'static str {
        if self.b.id.is_empty() {
            "New budget"
        } else {
            "Edit budget"
        }
    }

    fn tokens(&self) -> Result<Option<i64>, String> {
        // Straight to an integer first: a float cannot hold every i64.
        match self.tokens.trim().parse::<i64>() {
            Ok(n) if n >= 0 => Ok(Some(n)),
            _ => Ok(token_rule().read(&self.tokens)?.map(|n| n as i64)),
        }
    }

    fn alerts(&self) -> Result<Vec<i64>, String> {
        self.alerts
            .iter()
            .map(|a| match a.trim_end_matches('%').parse::<i64>() {
                Ok(n) if (1..=100).contains(&n) => Ok(n),
                _ => Err("Use whole numbers from 1 to 100.".to_string()),
            })
            .collect()
    }

    /// The budget to save, or what is missing.
    pub fn request(&self) -> Result<Budget, String> {
        let mut b = self.b.clone();
        if b.name.trim().is_empty() {
            return Err("Name the budget.".into());
        }
        b.limit_usd = usd_rule()
            .read(&self.usd)
            .map_err(|_| "Fix the USD limit.".to_string())?;
        b.limit_tokens = self
            .tokens()
            .map_err(|_| "Fix the token limit.".to_string())?;
        if b.limit_usd.is_none_or(|l| l <= 0.0) && b.limit_tokens.is_none_or(|l| l <= 0) {
            return Err("Set a USD or token limit.".into());
        }
        b.alert_at = self
            .alerts()
            .map_err(|_| "Fix the alert percentages.".to_string())?;
        if let Some((what, _)) = subject_of(&b.applies_to)
            && b.applies_to != "provider"
            && b.subject.trim().is_empty()
        {
            return Err(format!("Say which {} it covers.", what.to_lowercase()));
        }
        if !self.providers.trim().is_empty() {
            b.provider = self.providers.clone();
        } else if !b.provider.trim().is_empty() {
            b.provider = "all".into();
        }
        Ok(b)
    }

    pub fn ui(&mut self, ui: &mut Ui, view: &BudgetsView, first: bool) {
        Field::new("Name").focus(first).text(ui, &mut self.b.name);

        let subject = subject_of(&self.b.applies_to);
        let options = subjects(&self.b.applies_to, view);
        field::row(ui, 200.0, 1 + usize::from(subject.is_some()), |ui, i| {
            if i == 0 {
                let scope = self.b.applies_to.clone();
                Field::new("Applies to")
                    .help(if scope == "org" {
                        "Every provider counts."
                    } else {
                        ""
                    })
                    .fallback(scope)
                    .select(ui, &mut self.b.applies_to, &SCOPES);
            } else if let Some((label, hint)) = subject {
                Field::new(label)
                    .mono()
                    .hint(hint)
                    .suggest(ui, &mut self.b.subject, &options);
            }
        });

        if self.b.applies_to != "org" {
            let known: Vec<&str> = view.providers.iter().map(|p| p.id.as_str()).collect();
            Field::new("Providers")
                .optional()
                .hint("All")
                .help(if known.is_empty() {
                    "Leave empty for all.".to_string()
                } else {
                    format!("Leave empty for all. Known: {}.", known.join(", "))
                })
                .tags_str(ui, &mut self.providers, Sep::Comma);
        }

        let period = self.b.period.clone();
        Field::new("Period")
            .fallback(period)
            .segments(ui, &mut self.b.period, &PERIODS);

        field::row(ui, 200.0, 2, |ui, i| {
            let (label, value, rule) = if i == 0 {
                ("USD limit", &mut self.usd, usd_rule())
            } else {
                ("Token limit", &mut self.tokens, token_rule())
            };
            if Field::new(label)
                .hint("None")
                .number(ui, value, rule)
                .changed()
            {
                // People type and paste $1,000 and 1_000_000.
                value.retain(|c| !matches!(c, ',' | '_' | '$'));
            }
        });

        field::row(ui, 200.0, 2, |ui, i| {
            if i == 0 {
                let wrong = self.alerts().err().unwrap_or_default();
                Field::new("Alert at %").hint("50, 80").error(wrong).tags(
                    ui,
                    &mut self.alerts,
                    Sep::Space,
                );
                return;
            }
            // A new budget that names no action takes the one in Settings.
            let mut options = Vec::new();
            if self.b.id.is_empty() {
                options.push(("", ACTION_DEFAULT));
            }
            options.extend(ACTIONS);
            let now = self.b.action_at_limit.clone();
            Field::new("At the limit")
                .fallback(if now.is_empty() {
                    ACTION_DEFAULT.into()
                } else {
                    now
                })
                .select(ui, &mut self.b.action_at_limit, &options);
        });
    }
}

/// What a budget that is ready to save will do.
pub fn budget_sentence(b: &Budget) -> String {
    let mut limits = Vec::new();
    if let Some(u) = b.limit_usd.filter(|u| *u > 0.0) {
        limits.push(format!("USD {u}"));
    }
    if let Some(t) = b.limit_tokens.filter(|t| *t > 0) {
        limits.push(format!("{t} tokens"));
    }
    let alerts = if b.alert_at.is_empty() {
        String::new()
    } else {
        let at: Vec<String> = b.alert_at.iter().map(|a| a.to_string()).collect();
        format!("Alerts at {}%. ", at.join(", "))
    };
    let span = match b.period.as_str() {
        "total" => " in total".to_string(),
        p => format!(" a {p}"),
    };
    let then = match b.action_at_limit.as_str() {
        "" => "the default action in Settings applies",
        "alert_only" => "it only alerts",
        "downgrade_to_fast" => "it switches to the fast model",
        "escalate_human" => "it asks a person",
        "pause_run" => "it pauses the run",
        "hard_stop" => "it stops hard",
        _ => "its action applies",
    };
    format!("{alerts}At {}{span}, {then}.", limits.join(" or "))
}

pub struct RuleForm {
    r: RoutingRule,
    priority: String,
}

impl RuleForm {
    pub fn new(r: RoutingRule) -> Self {
        Self {
            priority: r.priority.to_string(),
            r,
        }
    }

    fn priority(&self) -> Result<i64, String> {
        self.priority
            .trim()
            .parse()
            .map_err(|_| "Use a whole number.".to_string())
    }

    /// The rule to save, or what is missing.
    pub fn request(&self) -> Result<RoutingRule, String> {
        if self.r.provider.trim().is_empty() {
            return Err("Choose a provider.".into());
        }
        let priority = self
            .priority()
            .map_err(|_| "Fix the priority.".to_string())?;
        Ok(RoutingRule {
            priority,
            ..self.r.clone()
        })
    }

    pub fn ui(&mut self, ui: &mut Ui, view: &BudgetsView, first: bool) {
        let p = palette(ui.ctx());
        let used = |rows: &[kls_core::vault::UsageTotal]| -> Vec<String> {
            rows.iter()
                .map(|u| u.key.clone())
                .filter(|k| !k.is_empty())
                .collect()
        };
        ui.horizontal_wrapped(|ui| {
            ui.label(kit::caps("When work matches", p.muted));
            ui.label(kit::mono("(empty matches anything)", 11.0, p.muted));
        });
        field::row(ui, 200.0, 4, |ui, i| match i {
            0 => {
                Field::new("Repository")
                    .mono()
                    .hint("owner/name or owner/*")
                    .focus(first)
                    .suggest(ui, &mut self.r.match_repo, &used(&view.by_repo));
            }
            1 => {
                Field::new("Kind")
                    .mono()
                    .hint("Any")
                    .suggest(ui, &mut self.r.match_kind, &KINDS);
            }
            2 => {
                Field::new("Agent").hint("Any").suggest(
                    ui,
                    &mut self.r.match_agent,
                    &used(&view.by_agent),
                );
            }
            _ => {
                Field::new("Card label")
                    .hint("Any")
                    .text(ui, &mut self.r.match_label);
            }
        });
        kit::hline_full(ui, p.line);
        ui.label(kit::caps("Send it to", p.muted));
        field::row(ui, 200.0, 2, |ui, i| {
            if i == 0 {
                let options: Vec<(String, String)> = view
                    .providers
                    .iter()
                    .map(|p| (p.id.clone(), p.name.clone()))
                    .collect();
                let now = self.r.provider.clone();
                Field::new("Provider")
                    .hint("Choose a provider")
                    .fallback(now)
                    .select(ui, &mut self.r.provider, &options);
                return;
            }
            let models = view
                .providers
                .iter()
                .find(|p| p.id == self.r.provider)
                .map(|p| p.models.clone())
                .unwrap_or_default();
            Field::new("Model").mono().hint("Provider default").suggest(
                ui,
                &mut self.r.model,
                &models,
            );
        });
        let wrong = self.priority().err().unwrap_or_default();
        Field::new("Priority")
            .width(200.0)
            .help("The lowest number is tried first.")
            .error(wrong)
            .number(ui, &mut self.priority, Num::whole(i64::MIN, i64::MAX));
        Field::new("Enabled")
            .help("Off keeps the rule without using it")
            .switch(ui, &mut self.r.enabled);
    }
}

/// What a rule that is ready to save will do.
pub fn rule_sentence(r: &RoutingRule) -> String {
    let mut when = Vec::new();
    for (word, value) in [
        ("in", &r.match_repo),
        ("by", &r.match_agent),
        ("labelled", &r.match_label),
        ("of kind", &r.match_kind),
    ] {
        if !value.trim().is_empty() {
            when.push(format!("{word} {}", value.trim()));
        }
    }
    let what = if when.is_empty() {
        "All work".to_string()
    } else {
        format!("Work {}", when.join(", "))
    };
    let mut to = r.provider.clone();
    if !r.model.trim().is_empty() {
        to = format!("{to} {}", r.model.trim());
    }
    if r.enabled {
        format!("{what} goes to {to}.")
    } else {
        format!("Off. When on, {} goes to {to}.", lower_first(&what))
    }
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_lowercase().chain(c).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kls_core::vault::{BUDGET_ACTIONS, BUDGET_PERIODS, BUDGET_SCOPES};

    fn budget() -> Budget {
        Budget {
            id: "b1".into(),
            name: "Monthly cap".into(),
            applies_to: "all".into(),
            provider: "all".into(),
            period: "month".into(),
            limit_usd: Some(50.0),
            alert_at: vec![80],
            action_at_limit: "pause_run".into(),
            revision: 3,
            ..Default::default()
        }
    }

    /// Draws the form once, as opening it does.
    fn shown(ctx: &egui::Context, mut add: impl FnMut(&mut Ui)) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(560.0, 900.0),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| add(ui));
        out.textures_delta.clear();
    }

    #[test]
    fn the_choices_are_the_ones_core_takes() {
        assert_eq!(SCOPES.map(|x| x.0), BUDGET_SCOPES);
        assert_eq!(PERIODS.map(|x| x.0), BUDGET_PERIODS);
        assert_eq!(ACTIONS.map(|x| x.0), BUDGET_ACTIONS);
    }

    #[test]
    fn opening_and_saving_a_budget_changes_nothing() {
        let view = BudgetsView::default();
        for b in [
            budget(),
            Budget {
                provider: "openai,  anthropic".into(),
                limit_usd: Some(0.1 + 0.2),
                limit_tokens: Some(i64::MAX),
                alert_at: vec![],
                ..budget()
            },
            Budget {
                applies_to: "org".into(),
                subject: "left over".into(),
                provider: "openai".into(),
                limit_usd: Some(0.0),
                limit_tokens: Some(5),
                action_at_limit: String::new(),
                ..budget()
            },
            Budget {
                applies_to: "provider".into(),
                provider: String::new(),
                period: "quarter".into(),
                action_at_limit: "page_oncall".into(),
                ..budget()
            },
        ] {
            let mut f = BudgetForm::new(b.clone());
            let ctx = egui::Context::default();
            shown(&ctx, |ui| f.ui(ui, &view, true));
            assert_eq!(f.request(), Ok(b));
        }
    }

    #[test]
    fn a_limit_that_is_not_a_number_holds_the_save() {
        let mut f = BudgetForm::new(budget());
        f.usd = "fifty".into();
        assert_eq!(f.request(), Err("Fix the USD limit.".into()));
        f.usd.clear();
        assert_eq!(f.request(), Err("Set a USD or token limit.".into()));
        f.tokens = "1.5".into();
        assert_eq!(f.request(), Err("Fix the token limit.".into()));
        f.tokens = "2000000".into();
        let b = f.request().unwrap();
        assert_eq!((b.limit_usd, b.limit_tokens), (None, Some(2_000_000)));
    }

    #[test]
    fn alerts_are_one_to_a_hundred() {
        let mut f = BudgetForm::new(budget());
        f.alerts = vec!["50%".into(), "100".into()];
        assert_eq!(f.request().unwrap().alert_at, [50, 100]);
        for bad in ["0", "101", "soon", "7.5"] {
            f.alerts = vec![bad.into()];
            assert_eq!(f.request(), Err("Fix the alert percentages.".into()));
        }
    }

    #[test]
    fn every_scope_but_a_provider_names_its_subject() {
        let mut f = BudgetForm::new(budget());
        f.b.applies_to = "repo".into();
        assert_eq!(
            f.request(),
            Err("Say which repository it covers.".to_string())
        );
        f.b.applies_to = "provider".into();
        assert!(f.request().is_ok());
        f.b.name = " ".into();
        assert_eq!(f.request(), Err("Name the budget.".into()));
    }

    #[test]
    fn clearing_the_providers_means_all() {
        let mut f = BudgetForm::new(Budget {
            provider: "openai".into(),
            ..budget()
        });
        f.providers.clear();
        assert_eq!(f.request().unwrap().provider, "all");
    }

    #[test]
    fn budget_footer() {
        assert_eq!(
            budget_sentence(&budget()),
            "Alerts at 80%. At USD 50 a month, it pauses the run."
        );
        let b = Budget {
            limit_tokens: Some(1000),
            alert_at: vec![],
            period: "total".into(),
            action_at_limit: String::new(),
            ..budget()
        };
        assert_eq!(
            budget_sentence(&b),
            "At USD 50 or 1000 tokens in total, the default action in Settings applies."
        );
    }

    fn rule() -> RoutingRule {
        RoutingRule {
            id: "r1".into(),
            priority: i64::MAX - 1,
            match_kind: "vision".into(),
            provider: "gone".into(),
            enabled: true,
            created_at: 7,
            ..Default::default()
        }
    }

    #[test]
    fn opening_and_saving_a_rule_changes_nothing() {
        let view = BudgetsView::default();
        for r in [
            rule(),
            RoutingRule {
                priority: -5,
                match_repo: " acme/* ".into(),
                enabled: false,
                ..rule()
            },
        ] {
            let mut f = RuleForm::new(r.clone());
            let ctx = egui::Context::default();
            shown(&ctx, |ui| f.ui(ui, &view, true));
            assert_eq!(f.request(), Ok(r));
        }
    }

    #[test]
    fn a_rule_needs_a_provider_and_a_number() {
        let mut f = RuleForm::new(RoutingRule::default());
        assert_eq!(f.request(), Err("Choose a provider.".into()));
        f.r.provider = "openai".into();
        f.priority = "high".into();
        assert_eq!(f.request(), Err("Fix the priority.".into()));
        f.priority = "20".into();
        assert_eq!(f.request().unwrap().priority, 20);
    }

    #[test]
    fn rule_footer() {
        let mut r = rule();
        assert_eq!(rule_sentence(&r), "Work of kind vision goes to gone.");
        r.enabled = false;
        r.match_repo = "acme/api".into();
        r.model = "m1".into();
        assert_eq!(
            rule_sentence(&r),
            "Off. When on, work in acme/api, of kind vision goes to gone m1."
        );
        r = RoutingRule {
            provider: "openai".into(),
            enabled: true,
            ..Default::default()
        };
        assert_eq!(rule_sentence(&r), "All work goes to openai.");
    }
}
