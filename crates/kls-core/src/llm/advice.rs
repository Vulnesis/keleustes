//! The advice model search gives (docs/local-llm.md, Your own advice): when a
//! model fits, what each size means, what to recommend. The defaults are the
//! shipped `library/model-advice/` files; a person's `model-advice/*.yaml`
//! change single values over them. How results are found and ranked is in
//! [`super::search`].

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, RwLock};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_norway::Value;

use super::search::{Fit, Task};
use crate::Core;
use crate::library_fs::{self, FileKind};

pub const KIND: &str = "model-advice";
pub const DIR: &str = "model-advice";

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Advice {
    pub fit: FitRules,
    pub recommend: Recommend,
    pub tasks: BTreeMap<String, TaskRule>,
    pub default_quant: String,
    pub common_quants: Vec<String>,
    /// By pattern: `*` at either end matches anything.
    pub quants: BTreeMap<String, QuantNote>,
    /// Tokens to what they are good for.
    pub contexts: BTreeMap<u32, String>,
    /// Hugging Face pipeline to what the model does.
    pub pipelines: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FitRules {
    pub bytes_per_param: f64,
    pub overhead_bytes: u64,
    pub gpu_share: f64,
    pub ram_share: f64,
    pub shared_gpu_bytes: u64,
    pub launch_share: f64,
    pub labels: Labels,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Labels {
    pub easy: String,
    pub tight: String,
    pub no: String,
    pub unknown: String,
}

/// Texts with `{size}` and, in `gpu`, `{backend}`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recommend {
    pub gpu: String,
    pub easy: String,
    pub tight: String,
    pub no: String,
    pub unknown: String,
    pub embeddings: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TaskRule {
    /// Lowercase; empty keeps everything.
    pub words: Vec<String>,
    pub max_params: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuantNote {
    pub name: String,
    pub note: String,
}

fn text(what: &str, s: &str) -> Result<()> {
    if s.trim().is_empty() || s.chars().count() > 160 || s.chars().any(char::is_control) {
        bail!("{what} must be one line of 1-160 characters");
    }
    Ok(())
}

/// A text whose only `{...}` are `allowed`.
fn template(what: &str, s: &str, allowed: &[&str]) -> Result<()> {
    text(what, s)?;
    let left = allowed
        .iter()
        .fold(s.to_string(), |s, a| s.replace(&format!("{{{a}}}"), ""));
    if left.contains(['{', '}']) {
        match allowed {
            [] => bail!("{what} takes no {{...}}"),
            a => bail!("{what} takes only {{{}}}", a.join("} and {")),
        }
    }
    Ok(())
}

fn share(what: &str, x: f64) -> Result<()> {
    if !(0.05..=1.0).contains(&x) {
        bail!("{what} must be between 0.05 and 1");
    }
    Ok(())
}

impl Advice {
    fn check(&self) -> Result<()> {
        const TB: u64 = 1_000_000_000_000;
        let f = &self.fit;
        if !(0.05..=4.0).contains(&f.bytes_per_param) {
            bail!("fit.bytes_per_param must be between 0.05 and 4");
        }
        if f.overhead_bytes > TB || f.shared_gpu_bytes > TB {
            bail!("fit.overhead_bytes and fit.shared_gpu_bytes must be at most 1 TB");
        }
        share("fit.gpu_share", f.gpu_share)?;
        share("fit.ram_share", f.ram_share)?;
        share("fit.launch_share", f.launch_share)?;
        for (k, s) in [
            ("easy", &f.labels.easy),
            ("tight", &f.labels.tight),
            ("no", &f.labels.no),
            ("unknown", &f.labels.unknown),
        ] {
            text(&format!("fit.labels.{k}"), s)?;
        }
        let r = &self.recommend;
        template("recommend.gpu", &r.gpu, &["size", "backend"])?;
        for (k, s) in [
            ("easy", &r.easy),
            ("tight", &r.tight),
            ("no", &r.no),
            ("unknown", &r.unknown),
        ] {
            template(&format!("recommend.{k}"), s, &["size"])?;
        }
        template("recommend.embeddings", &r.embeddings, &[])?;
        for (id, t) in &self.tasks {
            if !Task::ALL.iter().any(|t| *t != Task::All && t.id() == id) {
                let ids: Vec<&str> = Task::ALL[1..].iter().map(|t| t.id()).collect();
                bail!("tasks: {id:?} is not one of {}", ids.join(", "));
            }
            for w in &t.words {
                text(&format!("a word in tasks.{id}"), w)?;
                if *w != w.to_lowercase() {
                    bail!("tasks.{id}: write {w:?} in lowercase");
                }
            }
        }
        text("default_quant", &self.default_quant)?;
        for q in &self.common_quants {
            text("a size in common_quants", q)?;
        }
        for (p, q) in &self.quants {
            if p.trim_matches('*').contains('*') || p.len() > 40 || *p != p.to_uppercase() {
                bail!("quants: {p:?} must be capitals with `*` only at the ends");
            }
            text(&format!("quants.{p}.name"), &q.name)?;
            text(&format!("quants.{p}.note"), &q.note)?;
        }
        if !self.quants.contains_key("*") {
            bail!("quants needs \"*\", for sizes nothing else matches");
        }
        if self.contexts.is_empty() {
            bail!("contexts needs at least one size");
        }
        for (n, s) in &self.contexts {
            if !(1024..=16_777_216).contains(n) {
                bail!("contexts: {n} must be between 1024 and 16777216 tokens");
            }
            text(&format!("contexts.{n}"), s)?;
        }
        for (p, s) in &self.pipelines {
            text(&format!("pipelines.{p}"), s)?;
        }
        Ok(())
    }

    pub fn label(&self, f: Fit) -> &str {
        let l = &self.fit.labels;
        match f {
            Fit::Easy => &l.easy,
            Fit::Tight => &l.tight,
            Fit::No => &l.no,
            Fit::Unknown => &l.unknown,
        }
    }

    /// Whether a task keeps a result with these (lowercase) words.
    pub fn keeps(&self, task: Task, words: &str, params: Option<u64>) -> bool {
        let Some(t) = self.tasks.get(task.id()) else {
            return true;
        };
        (t.words.is_empty() || t.words.iter().any(|w| words.contains(w.as_str())))
            && t.max_params
                .is_none_or(|max| params.is_some_and(|p| p <= max))
    }

    /// The note for a size: an exact name, else the longest pattern.
    pub fn quant(&self, tag: &str) -> QuantNote {
        let t = tag.to_ascii_uppercase();
        // Unsloth's dynamic builds: UD-Q4_K_XL.
        let t = t.strip_prefix("UD-").unwrap_or(&t);
        self.quants
            .iter()
            .filter_map(|(p, q)| {
                let lit = p.trim_matches('*');
                let hit = match (p.starts_with('*'), p.ends_with('*')) {
                    (false, false) => t == lit,
                    (false, true) => t.starts_with(lit),
                    (true, false) => t.ends_with(lit),
                    (true, true) => t.contains(lit),
                };
                hit.then_some(((!p.contains('*'), lit.len()), q))
            })
            .max_by_key(|(rank, _)| *rank)
            .map(|(_, q)| q.clone())
            .unwrap_or(QuantNote {
                name: tag.into(),
                note: String::new(),
            })
    }
}

/// `over` on `base`: maps merge by key, `null` removes one, anything else
/// replaces.
fn lay(base: &mut Value, over: Value) {
    match (base, over) {
        (Value::Mapping(b), Value::Mapping(o)) => {
            for (k, v) in o {
                if v.is_null() {
                    b.remove(&k);
                } else if let Some(x) = b.get_mut(&k) {
                    lay(x, v);
                } else {
                    b.insert(k, v);
                }
            }
        }
        (b, o) => *b = o,
    }
}

/// `text` over `base`, checked: the merged document and the advice it makes.
fn over(base: &Value, text: &str) -> Result<(Value, Advice)> {
    let v: Value = serde_norway::from_str(text)?;
    if !v.is_mapping() {
        bail!("expected fields such as `fit:` or `quants:`");
    }
    let mut doc = base.clone();
    lay(&mut doc, v);
    let a: Advice = serde_norway::from_value(doc.clone())?;
    a.check()?;
    Ok((doc, a))
}

/// The shipped advice.
static SHIPPED: LazyLock<(Value, Advice)> = LazyLock::new(|| {
    let mut doc = Value::Mapping(Default::default());
    for (path, text) in kls_builtin::dir(DIR) {
        let v = serde_norway::from_str(text).unwrap_or_else(|e| panic!("{path}: {e}"));
        lay(&mut doc, v);
    }
    let a: Advice =
        serde_norway::from_value(doc.clone()).unwrap_or_else(|e| panic!("model advice: {e}"));
    (doc, a)
});

/// The shipped advice with `files` (`(name, text)`) laid over it in order,
/// and the files left out because they no longer pass.
pub fn merge(files: &[(String, String)]) -> (Advice, Vec<String>) {
    let (mut doc, mut advice) = SHIPPED.clone();
    let mut problems = Vec::new();
    for (name, text) in files {
        match over(&doc, text).with_context(|| name.clone()) {
            Ok(x) => (doc, advice) = x,
            Err(e) => problems.push(format!("{e:#}")),
        }
    }
    (advice, problems)
}

static IN_USE: LazyLock<RwLock<Arc<Advice>>> =
    LazyLock::new(|| RwLock::new(Arc::new(SHIPPED.1.clone())));

/// The advice in use now.
pub fn in_use() -> Arc<Advice> {
    IN_USE.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Adds the advice to the library sync. Call before
/// [`library_fs::load`], which puts the accepted files in use.
pub fn register() {
    library_fs::register(Arc::new(Files));
}

struct Files;

#[async_trait::async_trait]
impl FileKind for Files {
    fn kind(&self) -> &'static str {
        KIND
    }
    fn dir(&self) -> &'static str {
        DIR
    }
    fn ext(&self) -> &'static str {
        "yaml"
    }
    fn file_only(&self) -> bool {
        true
    }

    async fn check(
        &self,
        _core: &Core,
        _name: &str,
        text: &str,
        _known_id: Option<&str>,
    ) -> Result<()> {
        over(&SHIPPED.0, text).map(|_| ())
    }

    fn activate(&self, files: &[(String, String)]) -> Result<()> {
        let (advice, problems) = merge(files);
        for p in problems {
            tracing::warn!("model advice: {p}");
        }
        *IN_USE.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(advice);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(text: &str) -> (Advice, Vec<String>) {
        merge(&[("mine".into(), text.into())])
    }

    #[test]
    fn a_file_changes_only_what_it_names() {
        let (a, p) = one(
            "fit:\n  gpu_share: 0.5\nquants:\n  \"Q8*\": {note: big}\n  \"Q5_K_M\": {name: Mine, note: ours}\ncontexts:\n  262144: null\n  65536: books\n",
        );
        assert!(p.is_empty(), "{p:?}");
        assert_eq!(a.fit.gpu_share, 0.5);
        assert_eq!(a.fit.ram_share, SHIPPED.1.fit.ram_share);
        let q8 = a.quant("Q8_0");
        assert_eq!(
            (q8.name.as_str(), q8.note.as_str()),
            ("Near original", "big")
        );
        assert_eq!(a.quant("Q5_K_M").name, "Mine");
        assert_eq!(a.quant("Q5_K_S").name, "Good");
        assert!(a.contexts.contains_key(&65_536) && !a.contexts.contains_key(&262_144));
    }

    #[test]
    fn the_longest_match_names_a_size() {
        let a = &SHIPPED.1;
        for (tag, name, note) in [
            ("Q4_K_M", "Balanced", "the usual choice"),
            ("Q4_K_S", "Balanced", "a close cousin of Q4_K_M"),
            ("UD-Q4_K_XL", "Balanced", "a close cousin of Q4_K_M"),
            ("IQ3_XXS", "Small", "noticeably weaker answers"),
            ("bf16", "Original", "full quality, largest"),
            ("Q2_K", "Smallest", "only when nothing else fits"),
        ] {
            let q = a.quant(tag);
            assert_eq!((q.name.as_str(), q.note.as_str()), (name, note), "{tag}");
        }
    }

    #[test]
    fn bad_advice_is_refused_and_left_out() {
        for (text, why) in [
            ("fit:\n  gpu_share: 2\n", "gpu_share"),
            ("fit:\n  gpu_share: null\n", "gpu_share"),
            ("fit:\n  nope: 1\n", "nope"),
            ("recommend:\n  easy: \"on {backend}\"\n", "{size}"),
            ("tasks:\n  cooking: {words: [pan]}\n", "cooking"),
            ("tasks:\n  coding: {words: [Code]}\n", "lowercase"),
            ("quants:\n  \"*\": null\n", "\"*\""),
            ("quants:\n  \"Q*4\": {name: a, note: b}\n", "ends"),
            ("contexts:\n  12: tiny\n", "1024"),
            ("- a\n", "fields"),
            ("", "fields"),
        ] {
            let (a, p) = one(text);
            assert_eq!(a, SHIPPED.1, "{text}");
            assert!(p.len() == 1 && p[0].contains(why), "{text}: {p:?}");
        }
    }

    #[tokio::test]
    async fn an_accepted_file_is_used_at_once_and_a_broken_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path(), None).await.unwrap();
        register();
        library_fs::load(&core).await.unwrap();
        const MINE: &str = "model-advice/mine.yaml";
        // A pipeline no other test reads: the advice in use is the process's.
        let said = || in_use().pipelines.get("x-test").cloned();
        let a = "pipelines:\n  x-test: A\n";
        library_fs::apply_text(&core, MINE, a, Some(""))
            .await
            .unwrap();
        assert_eq!(said().as_deref(), Some("A"));
        let bad = "fit:\n  gpu_share: 9\n";
        assert!(
            library_fs::apply_text(&core, MINE, bad, Some(&library_fs::sha(a)))
                .await
                .is_err()
        );
        assert_eq!(said().as_deref(), Some("A"));
        library_fs::delete(&core, MINE, Some(&library_fs::sha(a)))
            .await
            .unwrap();
        assert_eq!(said(), None);
    }
}
