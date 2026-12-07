//! The agent builder's typed sections: mode, behaviour, handoffs, workspace,
//! limits and memory. They edit a belai [`ProfileSpec`] that is saved as the
//! profile's `meta_json` (the format a node reads). Only what is edited
//! changes: every other stored value is sent back as it was.

use crate::kit::field::{Field, Num, Sep, help_line, row, weight};
use crate::{icons, kit, theme::palette};
use kls_engine::catalogue::{CLAIM_LISTS, CardMove, KnowledgeSpec, MemorySpec, ProfileSpec};

const MODES: [(&str, &str); 6] = [
    ("", "Default"),
    ("worker", "Worker"),
    ("single", "Single"),
    ("goal", "Goal"),
    ("monitor", "Monitor"),
    ("schedule", "Schedule"),
];
const AUTONOMY: [(&str, &str); 3] = [
    ("", "Default"),
    ("autonomous", "Autonomous"),
    ("supervised", "Supervised"),
];
const EFFORT: [(&str, &str); 4] = [
    ("", "Default"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
];
const ISOLATION: [(&str, &str); 3] = [
    ("", "Default"),
    ("worktree", "Own worktree"),
    ("none", "None"),
];
const PUBLISH: [(&str, &str); 3] = [
    ("", "Default"),
    ("agent", "The agent publishes"),
    ("none", "Nothing"),
];
/// belai's checkpoint reasons a handoff can hold for.
const CHECKPOINTS: [(&str, &str); 5] = [
    ("", "Nothing"),
    ("plan_approval", "Plan approval"),
    ("root_cause", "Root cause"),
    ("visual", "Visual"),
    ("pre_pr", "Before the pull request"),
];

/// A belai list as it is shown.
pub fn list_label(list: &str) -> String {
    let s = list.replace('_', " ");
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// The part of the builder in view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Section {
    #[default]
    Profile,
    Behaviour,
    Handoffs,
    Workspace,
    Limits,
}

impl Section {
    pub const ALL: [(Section, &str); 5] = [
        (Section::Profile, "Profile"),
        (Section::Behaviour, "Behaviour"),
        (Section::Handoffs, "Handoffs"),
        (Section::Workspace, "Workspace"),
        (Section::Limits, "Limits and memory"),
    ];
}

/// The seconds in a Go duration (`2h`, `1h30m`, `90s`).
fn go_seconds(s: &str) -> Option<f64> {
    let mut rest = s.trim();
    if rest.is_empty() {
        return None;
    }
    let mut total = 0.0;
    while !rest.is_empty() {
        let n = rest.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let value: f64 = rest[..n].parse().ok()?;
        rest = &rest[n..];
        let end = rest
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(rest.len());
        total += value
            * match &rest[..end] {
                "h" => 3600.0,
                "m" => 60.0,
                "s" => 1.0,
                "ms" => 1e-3,
                "us" | "µs" => 1e-6,
                "ns" => 1e-9,
                _ => return None,
            };
        rest = &rest[end..];
    }
    Some(total)
}

/// A Go duration as whole minutes; `None` when it is not (`90s`, junk).
fn minutes(s: &str) -> Option<i64> {
    let m = go_seconds(s)? / 60.0;
    (m >= 1.0 && m.fract() == 0.0).then_some(m as i64)
}

/// A share (0.85) as a percentage (85).
fn percent(share: f64) -> f64 {
    (share * 1e6).round() / 1e4
}

fn share(percent: f64) -> f64 {
    (percent * 1e4).round() / 1e6
}

/// The text in a number box. The spec follows it while it can be read.
#[derive(Clone, Debug, Default)]
struct Typed {
    text: String,
    bad: String,
}

impl Typed {
    fn of(text: Option<String>) -> Self {
        Self {
            text: text.unwrap_or_default(),
            bad: String::new(),
        }
    }

    /// A count where 0 is unset.
    fn count(n: i64) -> Self {
        Self::of((n != 0).then(|| n.to_string()))
    }

    fn duration(s: &str) -> Self {
        Self::of(Some(
            minutes(s).map_or_else(|| s.to_string(), |m| m.to_string()),
        ))
    }

    /// The number after an edit that can be read (`None` inside: blank).
    fn ui(&mut self, ui: &mut egui::Ui, f: Field<'_>, num: Num<'_>) -> Option<Option<f64>> {
        f.number(ui, &mut self.text, num)
            .changed()
            .then(|| self.read(num))
            .flatten()
    }

    fn read(&mut self, num: Num<'_>) -> Option<Option<f64>> {
        match num.read(&self.text) {
            Ok(v) => {
                self.bad.clear();
                Some(v)
            }
            Err(e) => {
                self.bad = e;
                None
            }
        }
    }

    /// A Go duration edited as minutes. One that is not whole minutes shows
    /// as it is written and stays until it is edited.
    fn duration_ui(&mut self, ui: &mut egui::Ui, label: &str, stored: &mut String) {
        let num = Num::whole(1, i64::MAX).step(10.0).unit("minutes").blank();
        let f = Field::new(label);
        let odd = self.bad.is_empty() && num.read(&self.text).is_err();
        let edited = if odd {
            let say = format!("Kept as {}. Type minutes to change it.", self.text.trim());
            f.mono().help(say).text(ui, &mut self.text).changed()
        } else {
            f.number(ui, &mut self.text, num).changed()
        };
        if edited {
            self.duration_edited(num, stored);
        }
    }

    fn duration_edited(&mut self, num: Num<'_>, stored: &mut String) {
        if !stored.is_empty() && self.text == *stored {
            self.bad.clear();
        } else if let Some(v) = self.read(num) {
            *stored = v.map(|m| format!("{m}m")).unwrap_or_default();
        }
    }
}

/// A [`ProfileSpec`] with the text of its number boxes.
#[derive(Clone, Debug, Default)]
pub struct SpecForm {
    pub spec: ProfileSpec,
    iterations: Typed,
    attempts: Typed,
    lease: Typed,
    cost: Typed,
    finalize: Typed,
    passes: Typed,
    wall: Typed,
}

impl SpecForm {
    pub fn from_meta(meta_json: &str) -> Self {
        Self::from_spec(ProfileSpec::parse(meta_json))
    }

    pub fn from_spec(spec: ProfileSpec) -> Self {
        let k = spec.kanban.clone().unwrap_or_default();
        let b = spec.budget.clone().unwrap_or_default();
        Self {
            iterations: Typed::count(spec.max_iterations),
            attempts: Typed::count(k.max_attempts),
            lease: Typed::duration(&k.lease),
            cost: Typed::of(b.max_cost_usd_per_item.map(|v| v.to_string())),
            finalize: Typed::of(b.finalize_at.map(|v| percent(v).to_string())),
            passes: Typed::of(b.max_passes_per_item.map(|v| v.to_string())),
            wall: Typed::duration(&b.max_wall_per_item),
            spec,
        }
    }

    /// The `meta_json` to save: the spec without the fields the profile
    /// row already holds (name, prompt, tools, provider, model ...).
    pub fn meta_json(&self) -> String {
        let mut s = self.spec.clone();
        s.name.clear();
        s.description.clear();
        s.display_name.clear();
        s.system_prompt.clear();
        s.tools.clear();
        s.provider.clear();
        s.model.clear();
        s.to_json()
    }

    /// Blocking problems (belai's rules plus numbers that cannot be read).
    pub fn problems(&self) -> Vec<String> {
        let mut out: Vec<String> = [
            ("Max iterations", &self.iterations),
            ("Max attempts", &self.attempts),
            ("Lease", &self.lease),
            ("Cost per item", &self.cost),
            ("Finalize at", &self.finalize),
            ("Passes per item", &self.passes),
            ("Wall time per item", &self.wall),
        ]
        .iter()
        .filter(|(_, t)| !t.bad.is_empty())
        .map(|(label, t)| format!("{label}: {}", t.bad))
        .collect();
        out.extend(self.spec.problems().iter().map(|p| sentence(p)));
        out
    }

    /// What saving gives, when nothing blocks it.
    pub fn summary(&self) -> String {
        match self.spec.mode.as_str() {
            "worker" => {
                let lists = self.spec.kanban.as_ref().map(|k| k.lists.join(", "));
                format!(
                    "Claims from {}",
                    lists.unwrap_or_default().replace('_', " ")
                )
            }
            "" => "Runs in the default mode".into(),
            m => format!("Runs in {m} mode"),
        }
    }

    pub fn mode_ui(&mut self, ui: &mut egui::Ui) {
        let s = &mut self.spec;
        pick(ui, "Mode", &mut s.mode, &MODES);
        if s.mode == "schedule" {
            Field::new("Schedule")
                .mono()
                .icon(icons::CALENDAR)
                .hint("0 9 * * 1-5")
                .text(ui, &mut s.schedule);
        }
        if s.mode == "monitor" {
            Field::new("Monitor condition").text(ui, &mut s.monitor_condition);
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, section: Section) {
        match section {
            Section::Profile => {}
            Section::Behaviour => self.behaviour_ui(ui),
            Section::Handoffs => self.handoffs_ui(ui),
            Section::Workspace => self.workspace_ui(ui),
            Section::Limits => self.limits_ui(ui),
        }
    }

    fn behaviour_ui(&mut self, ui: &mut egui::Ui) {
        let s = &mut self.spec;
        row(ui, 300.0, 4, |ui, i| match i {
            0 => pick(ui, "Autonomy", &mut s.autonomy, &AUTONOMY),
            1 => pick(ui, "Effort", &mut s.effort, &EFFORT),
            2 => {
                Field::new("Guardrails").tri(ui, &mut s.guardrails);
            }
            _ => {
                Field::new("Ask permission").tri(ui, &mut s.ask_permission);
            }
        });
        let num = Num::whole(0, 1000).step(10.0).blank();
        let f = Field::new("Max iterations")
            .width(260.0)
            .help("Blank or 0 sets no limit of its own.");
        if let Some(v) = self.iterations.ui(ui, f, num) {
            s.max_iterations = v.unwrap_or(0.0) as i64;
        }
        Field::new("Reflection").switch(ui, &mut s.reflection);
    }

    fn handoffs_ui(&mut self, ui: &mut egui::Ui) {
        let s = &mut self.spec;
        if s.mode != "worker" {
            let p = palette(ui.ctx());
            help_line(
                ui,
                "Only a worker claims cards. Set the mode to Worker to edit handoffs.",
                p.muted,
            );
            return;
        }
        let was = s.kanban.clone().unwrap_or_default();
        let mut k = was.clone();
        let lists: Vec<(&str, String)> = CLAIM_LISTS.iter().map(|l| (*l, list_label(l))).collect();
        Field::new("Claims from").choices(ui, &mut k.lists, &lists);
        Field::new("Claim labels")
            .help("A card needs all of them to be claimed.")
            .tags(ui, &mut k.labels, Sep::Comma);
        row(ui, 300.0, 2, |ui, i| {
            let (icon, title, mv) = if i == 0 {
                (icons::CHECK, "On success", &mut k.on_success)
            } else {
                (icons::X, "On failure", &mut k.on_failure)
            };
            kit::inset(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 14.0;
                ui.label(weight(icons::label(icon, title), 600.0));
                ui.push_id(i, |ui| move_ui(ui, mv));
            });
        });
        row(ui, 300.0, 2, |ui, i| {
            let (label, help, v) = if i == 0 {
                (
                    "Hands to",
                    "Agents by name, such as belai:builder.",
                    &mut k.handoff_to,
                )
            } else {
                (
                    "Handoff labels",
                    "Put on the card it hands over.",
                    &mut k.handoff_labels,
                )
            };
            Field::new(label).help(help).tags(ui, v, Sep::Comma);
        });
        row(ui, 200.0, 3, |ui, i| match i {
            0 => {
                Field::new("Hold for")
                    .fallback(k.handoff_checkpoint.clone())
                    .select(ui, &mut k.handoff_checkpoint, &CHECKPOINTS);
            }
            1 => {
                let num = Num::whole(1, 10).blank();
                if let Some(v) = self.attempts.ui(ui, Field::new("Max attempts"), num) {
                    k.max_attempts = v.unwrap_or(0.0) as i64;
                }
            }
            _ => self.lease.duration_ui(ui, "Lease", &mut k.lease),
        });
        if k != was {
            s.kanban = Some(k);
        }
    }

    fn workspace_ui(&mut self, ui: &mut egui::Ui) {
        let was = self.spec.workspace.clone().unwrap_or_default();
        let mut w = was.clone();
        pick(ui, "Isolation", &mut w.isolation, &ISOLATION);
        pick(ui, "Publish", &mut w.publish, &PUBLISH);
        Field::new("Read only").switch(ui, &mut w.read_only);
        if w != was {
            self.spec.workspace = (w != Default::default()).then_some(w);
        }
    }

    fn limits_ui(&mut self, ui: &mut egui::Ui) {
        let was = self.spec.budget.clone().unwrap_or_default();
        let mut b = was.clone();
        row(ui, 200.0, 4, |ui, i| match i {
            0 => {
                let num = Num::decimal(0.0, f64::MAX).unit("USD").blank();
                if let Some(v) = self.cost.ui(ui, Field::new("Cost per item"), num) {
                    b.max_cost_usd_per_item = v;
                }
            }
            1 => {
                let num = Num::decimal(0.0, 100.0).step(5.0).unit("%").blank();
                if let Some(v) = self.finalize.ui(ui, Field::new("Finalize at"), num) {
                    b.finalize_at = v.map(share);
                }
            }
            2 => {
                let num = Num::whole(0, i64::MAX).blank();
                if let Some(v) = self.passes.ui(ui, Field::new("Passes per item"), num) {
                    b.max_passes_per_item = v.map(|n| n as i64);
                }
            }
            _ => self
                .wall
                .duration_ui(ui, "Wall time per item", &mut b.max_wall_per_item),
        });
        if b != was {
            self.spec.budget = (b != Default::default()).then_some(b);
        }
        let s = &mut self.spec;
        let p = palette(ui.ctx());
        help_line(ui, "A blank limit is not set.", p.muted);
        let mut mem = s.memory.as_ref().is_some_and(|m| m.enabled);
        if Field::new("Memory").switch(ui, &mut mem).changed() {
            s.memory = mem.then_some(MemorySpec { enabled: true });
        }
        let mut paths = s
            .knowledge
            .as_ref()
            .map(|k| k.paths.clone())
            .unwrap_or_default();
        if Field::new("Knowledge paths")
            .help("Files and folders it reads for background.")
            .tags(ui, &mut paths, Sep::Comma)
            .changed()
        {
            s.knowledge = (!paths.is_empty()).then_some(KnowledgeSpec { paths });
        }
        if !s.extra.is_empty() {
            let keys: Vec<&str> = s.extra.keys().map(String::as_str).collect();
            let say = icons::label(icons::INFO, &format!("Kept: {}", keys.join(", ")));
            help_line(ui, &say, p.muted);
        }
    }
}

/// belai's messages start in lower case.
pub fn sentence(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// Short choices where a value from elsewhere keeps a place of its own.
fn pick(ui: &mut egui::Ui, label: &str, v: &mut String, opts: &[(&str, &str)]) {
    Field::new(label).fallback(v.clone()).segments(ui, v, opts);
}

fn move_ui(ui: &mut egui::Ui, stored: &mut Option<CardMove>) {
    let was = stored.clone().unwrap_or_default();
    let mut m = was.clone();
    let lists: Vec<(&str, String)> = std::iter::once(("", "Stay where it is".to_string()))
        .chain(CLAIM_LISTS.iter().map(|l| (*l, list_label(l))))
        .collect();
    Field::new("Move to")
        .fallback(m.list.clone())
        .select(ui, &mut m.list, &lists);
    Field::new("Add labels").tags(ui, &mut m.labels, Sep::Comma);
    Field::new("Drop labels").tags(ui, &mut m.drop_labels, Sep::Comma);
    if m != was {
        *stored = (m != CardMove::default()).then_some(m);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kls_engine::catalogue;

    fn show(f: &mut SpecForm) {
        let ctx = egui::Context::default();
        for _ in 0..2 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    f.mode_ui(ui);
                    for (s, _) in Section::ALL {
                        ui.push_id(s as u8, |ui| f.ui(ui, s));
                    }
                });
            });
            out.textures_delta.clear();
        }
    }

    #[test]
    fn opening_and_saving_a_builtin_changes_nothing() {
        for p in catalogue::profiles() {
            let mut f = SpecForm::from_spec(p.clone());
            show(&mut f);
            assert!(f.problems().is_empty(), "{}: {:?}", p.name, f.problems());
            assert_eq!(&f.spec, p, "{}", p.name);
            let back = ProfileSpec::parse(&f.meta_json());
            assert!(back.system_prompt.is_empty() && back.name.is_empty());
            assert_eq!(back.kanban, p.kanban, "{}", p.name);
            assert_eq!(back.budget, p.budget, "{}", p.name);
        }
    }

    #[test]
    fn opening_and_saving_odd_values_changes_nothing() {
        // Durations that are not whole minutes, values from a newer belai,
        // blank limits, and handoffs of an agent that is not a worker.
        for meta in [
            r#"{"mode":"worker","autonomy":"later","effort":"max","kanban":{"lists":["backlog","someday"],"labels":["a b"],"on_success":{"list":"archive"},"handoff_checkpoint":"new_reason","lease":"90s","gates":{"x":1}},"workspace":{"isolation":"vm","publish":"draft"},"budget":{"max_wall_per_item":"soon","finalize_at":0.0},"facts":[1]}"#,
            r#"{"mode":"single","kanban":{"handoff_to":["belai:builder"]},"budget":{"max_wall_per_item":"2h","finalize_at":0.333}}"#,
            r#"{}"#,
        ] {
            let was = ProfileSpec::parse(meta);
            let mut f = SpecForm::from_meta(meta);
            show(&mut f);
            assert_eq!(f.spec, was);
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&f.meta_json()).unwrap(),
                serde_json::from_str::<serde_json::Value>(&was.to_json()).unwrap()
            );
        }
    }

    #[test]
    fn durations_are_minutes_when_they_fit() {
        assert_eq!(minutes("2h"), Some(120));
        assert_eq!(minutes("1h30m"), Some(90));
        assert_eq!(minutes("20m"), Some(20));
        assert_eq!(minutes("1.5h"), Some(90));
        assert_eq!(minutes("120s"), Some(2));
        for s in ["90s", "", "soon", "5", "0s", "2d"] {
            assert_eq!(minutes(s), None, "{s}");
        }
    }

    #[test]
    fn an_edited_duration_is_written_in_minutes() {
        let num = Num::whole(1, i64::MAX).blank();
        let mut stored = "90s".to_string();
        let mut t = Typed::duration(&stored);
        assert_eq!(t.text, "90s");
        t.text = "90x".into();
        t.duration_edited(num, &mut stored);
        assert_eq!(stored, "90s", "kept while it cannot be read");
        assert!(!t.bad.is_empty());
        t.text = "90s".into();
        t.duration_edited(num, &mut stored);
        assert!(t.bad.is_empty(), "back to what is stored");
        t.text = "120".into();
        t.duration_edited(num, &mut stored);
        assert_eq!(stored, "120m");
        t.text.clear();
        t.duration_edited(num, &mut stored);
        assert_eq!(stored, "");
    }

    #[test]
    fn a_share_shows_as_a_percentage_and_back() {
        for (s, p) in [(0.85, 85.0), (0.0, 0.0), (0.333, 33.3), (1.0, 100.0)] {
            assert_eq!(percent(s), p);
            assert_eq!(share(p), s);
        }
    }

    #[test]
    fn bad_numbers_block() {
        let mut f = SpecForm::from_meta(
            r#"{"mode":"worker","kanban":{"lists":["backlog"],"labels":["fix"]}}"#,
        );
        f.cost.text = "x".into();
        f.cost.read(Num::decimal(0.0, f64::MAX).blank());
        f.attempts.text = "11".into();
        f.attempts.read(Num::whole(1, 10).blank());
        let pr = f.problems();
        assert!(pr.iter().any(|x| x.starts_with("Max attempts")), "{pr:?}");
        assert!(pr.iter().any(|x| x.starts_with("Cost per item")));
        f.cost.text = "2.5".into();
        assert_eq!(
            f.cost.read(Num::decimal(0.0, f64::MAX).blank()),
            Some(Some(2.5))
        );
        f.attempts.text.clear();
        f.attempts.read(Num::whole(1, 10).blank());
        assert!(f.problems().is_empty(), "{:?}", f.problems());
        assert_eq!(f.summary(), "Claims from backlog");
    }
}
