//! What a repository is built with: languages, manifests, IaC, test
//! suites, linters, security scanner config, git hooks, clouds and Package
//! Firewall wiring, as a [`pb::ReadinessRepoContext`].
//!
//! The manifest, lockfile and CI-path tables are belai's
//! (`internal/depwatch`), vendored as `belai_detectors.json` and pinned by
//! hash, so a Keleustes scan and belai's repository map agree on what a
//! manifest is. The test-suite and linter rules are ported from belai's
//! `internal/testdetect` and `internal/lintdetect`.
//!
//! Detection works from file names. The only files opened are a short
//! allow-list: hook configs and scripts, Terraform files (provider names),
//! repo-level package manager registry config (firewall host only),
//! `package.json` (script names only), the justfile (recipe names only) and
//! the first 4 KiB of small YAML files (top-level `apiVersion`/`kind`,
//! `services:`, `AWSTemplateFormatVersion`). Nothing read is kept beyond the
//! names and markers in the result.

mod commands;
pub mod hooks;
pub mod machine;

use crate::pb;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Files looked at per repository.
pub const MAX_FILES: usize = 2000;
/// Wall-clock budget per repository.
pub const BUDGET: Duration = Duration::from_secs(5);
/// Directory depth below the repository root.
const MAX_DEPTH: usize = 8;
/// Languages kept, most files first.
const MAX_LANGUAGES: usize = 12;
/// Entries kept per list (manifests, IaC files, scanner configs).
const MAX_ENTRIES: usize = 200;

/// Directories never descended into (belai's repomap skip list plus build
/// output and caches).
const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "vendor",
    "target",
    "dist",
    "build",
    ".vulnesis",
    ".vulnetix",
    ".idea",
    ".vscode",
    ".venv",
    "venv",
    "__pycache__",
    ".tox",
    ".terraform",
    ".next",
    ".nuxt",
    ".cache",
    ".gradle",
    "bower_components",
    ".direnv",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
];

/// belai's manifest tables (see the module docs).
static BELAI_DETECTORS: &str = include_str!("belai_detectors.json");

#[derive(Debug, Deserialize)]
struct Detectors {
    manifest_files: BTreeMap<String, Info>,
    manifest_extensions: BTreeMap<String, Info>,
    ci_pipeline_dirs: Vec<String>,
    ci_pipeline_suffixes: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct Info {
    #[serde(rename = "type")]
    typ: String,
    ecosystem: String,
    #[serde(default)]
    lock: bool,
}

fn detectors() -> &'static Detectors {
    static D: OnceLock<Detectors> = OnceLock::new();
    D.get_or_init(|| serde_json::from_str(BELAI_DETECTORS).expect("belai_detectors.json"))
}

/// Extension to language name.
const LANGUAGES: &[(&str, &str)] = &[
    ("rs", "rust"),
    ("go", "go"),
    ("py", "python"),
    ("pyi", "python"),
    ("js", "javascript"),
    ("mjs", "javascript"),
    ("cjs", "javascript"),
    ("jsx", "javascript"),
    ("ts", "typescript"),
    ("mts", "typescript"),
    ("cts", "typescript"),
    ("tsx", "typescript"),
    ("vue", "vue"),
    ("svelte", "svelte"),
    ("java", "java"),
    ("kt", "kotlin"),
    ("kts", "kotlin"),
    ("scala", "scala"),
    ("groovy", "groovy"),
    ("clj", "clojure"),
    ("cljs", "clojure"),
    ("rb", "ruby"),
    ("php", "php"),
    ("cs", "csharp"),
    ("fs", "fsharp"),
    ("vb", "visualbasic"),
    ("swift", "swift"),
    ("m", "objective-c"),
    ("mm", "objective-c"),
    ("c", "c"),
    ("h", "c"),
    ("cc", "cpp"),
    ("cpp", "cpp"),
    ("cxx", "cpp"),
    ("hpp", "cpp"),
    ("hh", "cpp"),
    ("dart", "dart"),
    ("ex", "elixir"),
    ("exs", "elixir"),
    ("erl", "erlang"),
    ("hs", "haskell"),
    ("ml", "ocaml"),
    ("zig", "zig"),
    ("nim", "nim"),
    ("jl", "julia"),
    ("r", "r"),
    ("lua", "lua"),
    ("pl", "perl"),
    ("pm", "perl"),
    ("sh", "shell"),
    ("bash", "shell"),
    ("zsh", "shell"),
    ("fish", "shell"),
    ("ps1", "powershell"),
    ("tf", "hcl"),
    ("hcl", "hcl"),
    ("nix", "nix"),
    ("sol", "solidity"),
    ("proto", "protobuf"),
    ("sql", "sql"),
    ("cr", "crystal"),
    ("v", "v"),
];

/// Security scanner config: (exact repo-relative path or base name, tool).
/// A trailing "/" names a directory.
const SCANNERS: &[(&str, &str)] = &[
    (".semgrep.yml", "semgrep"),
    (".semgrep.yaml", "semgrep"),
    (".semgrep/", "semgrep"),
    (".semgrepignore", "semgrep"),
    (".gitleaks.toml", "gitleaks"),
    (".gitleaksignore", "gitleaks"),
    ("trivy.yaml", "trivy"),
    (".trivy.yaml", "trivy"),
    (".trivyignore", "trivy"),
    (".github/codeql/", "codeql"),
    (".github/dependabot.yml", "dependabot"),
    (".github/dependabot.yaml", "dependabot"),
    ("renovate.json", "renovate"),
    ("renovate.json5", "renovate"),
    (".renovaterc", "renovate"),
    (".renovaterc.json", "renovate"),
    (".github/renovate.json", "renovate"),
    (".github/renovate.json5", "renovate"),
    (".snyk", "snyk"),
    (".checkov.yml", "checkov"),
    (".checkov.yaml", "checkov"),
    (".hadolint.yaml", "hadolint"),
    (".hadolint.yml", "hadolint"),
    (".grype.yaml", "grype"),
    (".grype.yml", "grype"),
    ("osv-scanner.toml", "osv-scanner"),
    ("deny.toml", "cargo-deny"),
    (".cargo/audit.toml", "cargo-audit"),
    (".bandit", "bandit"),
    (".tflint.hcl", "tflint"),
    (".kics.yml", "kics"),
    (".tfsec/", "tfsec"),
    (".trufflehogignore", "trufflehog"),
    (".vulnesis/", "vulnesis"),
    (".vulnetix/", "vulnesis"),
];

/// Extra IaC markers belai's tables lack: (base name, kind).
const IAC_FILES: &[(&str, &str)] = &[
    ("cdk.json", "cdk"),
    ("Pulumi.yaml", "pulumi"),
    ("Pulumi.yml", "pulumi"),
    ("serverless.yml", "serverless"),
    ("serverless.yaml", "serverless"),
    ("serverless.ts", "serverless"),
    ("kustomization.yaml", "kustomize"),
    ("kustomization.yml", "kustomize"),
    ("ansible.cfg", "ansible"),
    ("galaxy.yml", "ansible"),
    ("wrangler.toml", "wrangler"),
    ("wrangler.json", "wrangler"),
    ("wrangler.jsonc", "wrangler"),
    ("samconfig.toml", "cloudformation"),
];

/// Files that name a cloud by their presence: (base name, cloud).
const CLOUD_FILES: &[(&str, &str)] = &[
    ("app.yaml", "gcp"),
    ("cloudbuild.yaml", "gcp"),
    ("cloudbuild.yml", "gcp"),
    ("firebase.json", "gcp"),
    ("amplify.yml", "aws"),
    ("buildspec.yml", "aws"),
    ("buildspec.yaml", "aws"),
    ("fly.toml", "fly"),
    ("vercel.json", "vercel"),
    ("netlify.toml", "netlify"),
    ("render.yaml", "render"),
    ("heroku.yml", "heroku"),
    ("Procfile", "heroku"),
];

/// IaC kinds that imply a cloud.
const IAC_CLOUDS: &[(&str, &str)] = &[
    ("cdk", "aws"),
    ("cloudformation", "aws"),
    ("serverless", "aws"),
    ("wrangler", "cloudflare"),
    ("bicep", "azure"),
    ("kubernetes", "kubernetes"),
    ("helm", "kubernetes"),
    ("kustomize", "kubernetes"),
];

/// Terraform provider names to clouds.
const TF_PROVIDERS: &[(&str, &str)] = &[
    ("aws", "aws"),
    ("awscc", "aws"),
    ("google", "gcp"),
    ("google-beta", "gcp"),
    ("azurerm", "azure"),
    ("azuread", "azure"),
    ("azapi", "azure"),
    ("cloudflare", "cloudflare"),
    ("digitalocean", "digitalocean"),
    ("kubernetes", "kubernetes"),
    ("helm", "kubernetes"),
    ("oci", "oracle"),
    ("linode", "linode"),
    ("hcloud", "hetzner"),
    ("vercel", "vercel"),
    ("fastly", "fastly"),
    ("heroku", "heroku"),
    ("vultr", "vultr"),
    ("scaleway", "scaleway"),
    ("alicloud", "alibaba"),
];

/// Repo-level package manager registry config: (repo-relative path,
/// ecosystem). The user-level files are in [`machine`].
const REPO_REGISTRY_CONFIG: &[(&str, &str)] = &[
    (".npmrc", "npm"),
    (".yarnrc.yml", "npm"),
    ("pip.conf", "pypi"),
    ("uv.toml", "pypi"),
    (".cargo/config.toml", "cargo"),
    (".cargo/config", "cargo"),
    ("nuget.config", "nuget"),
    ("NuGet.Config", "nuget"),
    (".bundle/config", "gem"),
    (".mvn/settings.xml", "maven"),
];

/// Text in a registry config that means the Package Firewall serves it.
pub const FIREWALL_MARKERS: &[&str] = &[
    "packages.vulnetix.com",
    "packages.vulnes.is",
    "Vulnetix Package Firewall",
    "Vulnesis Package Firewall",
];

/// Reads `root`. `hooks_dir` is git's resolved hooks directory
/// (`git rev-parse --git-path hooks`), `hooks_path` the `core.hooksPath`
/// setting.
pub fn read_repo(
    root: &Path,
    hooks_dir: Option<&Path>,
    hooks_path: &str,
) -> pb::ReadinessRepoContext {
    let files = walk(root);
    let mut c = pb::ReadinessRepoContext {
        files: files.paths.len() as u32,
        truncated: files.truncated,
        ..Default::default()
    };

    let mut langs: BTreeMap<&'static str, u32> = BTreeMap::new();
    let mut clouds: BTreeSet<String> = BTreeSet::new();
    let mut scanners: BTreeSet<(String, String)> = BTreeSet::new();
    for rel in &files.paths {
        let base = rel.rsplit('/').next().unwrap_or(rel);
        if let Some(lang) = language_of(base) {
            *langs.entry(lang).or_default() += 1;
        }
        if let Some(m) = manifest(rel, base, || head_of(root, rel)) {
            if let Some(kind) = iac_kind_of(&m) {
                push_iac(&mut c, kind, rel);
            }
            if c.manifests.len() < MAX_ENTRIES {
                c.manifests.push(m);
            }
        }
        if let Some((_, kind)) = IAC_FILES.iter().find(|(n, _)| *n == base) {
            push_iac(&mut c, kind, rel);
        }
        if base.ends_with(".bicep") {
            push_iac(&mut c, "bicep", rel);
        }
        if is_yaml(base)
            && !rel.starts_with(".github/")
            && head_of(root, rel).is_some_and(|h| h.contains("AWSTemplateFormatVersion"))
        {
            push_iac(&mut c, "cloudformation", rel);
        }
        if let Some((_, cloud)) = CLOUD_FILES.iter().find(|(n, _)| *n == base) {
            clouds.insert((*cloud).into());
        }
        if base.ends_with(".tf") {
            clouds.extend(tf_clouds(&root.join(rel)));
        }
        for (marker, tool) in SCANNERS {
            let hit = match marker.strip_suffix('/') {
                Some(dir) => rel.starts_with(&format!("{dir}/")),
                None => rel == marker,
            };
            if hit {
                let at = marker.strip_suffix('/').unwrap_or(rel);
                scanners.insert(((*tool).into(), at.into()));
            }
        }
        if rel.starts_with(".github/workflows/") && base.to_ascii_lowercase().contains("codeql") {
            scanners.insert(("codeql".into(), rel.clone()));
        }
    }
    let mut langs: Vec<_> = langs.into_iter().collect();
    langs.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    c.languages = langs
        .into_iter()
        .take(MAX_LANGUAGES)
        .map(|(name, files)| pb::ReadinessLanguage {
            name: name.into(),
            files,
        })
        .collect();
    for f in &c.iac {
        if let Some((_, cloud)) = IAC_CLOUDS.iter().find(|(k, _)| *k == f.kind) {
            clouds.insert((*cloud).into());
        }
    }
    c.clouds = clouds.into_iter().collect();
    // belai renames a project's .vulnetix to .vulnesis.
    for dir in [".vulnesis", ".vulnetix"] {
        if root.join(dir).is_dir() {
            c.vulnesis_config = true;
            scanners.insert(("vulnesis".into(), dir.into()));
        }
    }
    c.scanners = scanners
        .into_iter()
        .take(MAX_ENTRIES)
        .map(|(tool, path)| pb::ReadinessScannerConfig { tool, path })
        .collect();
    c.package_firewall = firewall_ecosystems(root, REPO_REGISTRY_CONFIG);
    c.test_suites = commands::test_suites(root);
    c.linters = commands::linters(root);
    c.hooks = Some(hooks::read(root, hooks_dir, hooks_path));
    c
}

fn push_iac(c: &mut pb::ReadinessRepoContext, kind: &str, rel: &str) {
    if c.iac.len() < MAX_ENTRIES && !c.iac.iter().any(|f| f.path == rel && f.kind == kind) {
        c.iac.push(pb::ReadinessIacFile {
            kind: kind.into(),
            path: rel.into(),
        });
    }
}

fn language_of(base: &str) -> Option<&'static str> {
    let ext = base.rsplit_once('.')?.1.to_ascii_lowercase();
    LANGUAGES.iter().find(|(e, _)| *e == ext).map(|(_, l)| *l)
}

fn is_yaml(base: &str) -> bool {
    base.ends_with(".yml") || base.ends_with(".yaml")
}

/// The IaC kind a manifest is, if any.
fn iac_kind_of(m: &pb::ReadinessManifest) -> Option<&'static str> {
    Some(match (m.ecosystem.as_str(), m.r#type.as_str()) {
        ("terraform", _) => "terraform",
        ("docker", "compose.yaml") => "compose",
        ("docker", _) => "dockerfile",
        ("helm", _) => "helm",
        ("kubernetes", _) => "kubernetes",
        _ => return None,
    })
}

/// belai's `depwatch.Detect` order: exact name, Dockerfile variants,
/// extension, requirements naming, then the content-checked kinds. `head`
/// gives the file's first bytes for the YAML checks.
fn manifest(
    rel: &str,
    base: &str,
    head: impl FnOnce() -> Option<String>,
) -> Option<pb::ReadinessManifest> {
    let d = detectors();
    let m = |i: &Info| pb::ReadinessManifest {
        path: rel.into(),
        r#type: i.typ.clone(),
        ecosystem: i.ecosystem.clone(),
        lock: i.lock,
    };
    let of = |typ: &str, eco: &str| pb::ReadinessManifest {
        path: rel.into(),
        r#type: typ.into(),
        ecosystem: eco.into(),
        lock: false,
    };
    if let Some(i) = d.manifest_files.get(base) {
        return Some(m(i));
    }
    let lower = base.to_ascii_lowercase();
    if lower.contains("dockerfile") || lower.contains("containerfile") {
        return Some(of("Dockerfile", "docker"));
    }
    if let Some((_, ext)) = lower.rsplit_once('.')
        && let Some(i) = d.manifest_extensions.get(&format!(".{ext}"))
    {
        return Some(m(i));
    }
    if looks_like_requirements_name(rel) {
        return Some(of("requirements.txt", "pypi"));
    }
    let lower_rel = rel.to_ascii_lowercase();
    if is_yaml(&lower) {
        if looks_like_github_actions_path(&lower_rel) {
            return Some(of("github-actions.yml", "github-actions"));
        }
        if let Some(h) = head() {
            if looks_like_compose(&h) {
                return Some(of("compose.yaml", "docker"));
            }
            if looks_like_kubernetes(&h) {
                return Some(of("kubernetes.yaml", "kubernetes"));
            }
        }
    }
    if looks_like_ci_path(&lower_rel, d) {
        return Some(of("ci-pipeline", "ci"));
    }
    None
}

fn looks_like_requirements_name(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    let Some((stem, ext)) = base.rsplit_once('.') else {
        return false;
    };
    if ext == "pip" {
        return true;
    }
    if ext == "txt" || ext == "in" {
        if stem.contains("requirements") || stem.contains("constraints") {
            return true;
        }
        let parent = lower.rsplit('/').nth(1).unwrap_or("");
        return parent == "requirements" || parent == "requires";
    }
    false
}

fn looks_like_github_actions_path(lower: &str) -> bool {
    let base = lower.rsplit('/').next().unwrap_or(lower);
    if base == "action.yml" || base == "action.yaml" {
        return true;
    }
    [
        ".github/workflows/",
        ".github/actions/",
        ".gitea/workflows/",
        ".forgejo/workflows/",
    ]
    .iter()
    .any(|d| lower.starts_with(d) || lower.contains(&format!("/{d}")))
}

fn looks_like_ci_path(lower: &str, d: &Detectors) -> bool {
    let ci_ext = [".yml", ".yaml", ".json", "/config", ".kts", ".groovy"]
        .iter()
        .any(|e| lower.ends_with(e));
    if !ci_ext {
        return false;
    }
    if d.ci_pipeline_dirs
        .iter()
        .any(|dir| lower.starts_with(&format!("{dir}/")) || lower.contains(&format!("/{dir}/")))
    {
        return true;
    }
    if lower.ends_with(".json") || lower.ends_with(".kts") || lower.ends_with(".groovy") {
        return false;
    }
    let slashed = format!("/{lower}");
    d.ci_pipeline_suffixes
        .iter()
        .any(|s| slashed.ends_with(s.as_str()))
}

fn looks_like_compose(head: &str) -> bool {
    let l = head.to_ascii_lowercase();
    l.contains("services:")
        && ["\n    image:", "\n  image:", "\n    build:", "\n  build:"]
            .iter()
            .any(|p| l.contains(p))
}

fn looks_like_kubernetes(head: &str) -> bool {
    let top = |p: &str| head.lines().any(|l| l.starts_with(p));
    top("apiVersion:") && top("kind:")
}

/// The first 4 KiB of a YAML file of at most 64 KiB.
fn head_of(root: &Path, rel: &str) -> Option<String> {
    use std::io::Read;
    let p = root.join(rel);
    if std::fs::metadata(&p).ok()?.len() > 64 * 1024 {
        return None;
    }
    let mut buf = vec![0; 4096];
    let n = std::fs::File::open(&p).ok()?.read(&mut buf).ok()?;
    buf.truncate(n);
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Clouds named by a Terraform file's `provider "x"` blocks and
/// `source = "ns/x"` lines.
fn tf_clouds(p: &Path) -> Vec<String> {
    let Some(text) = read_small(p, 256 * 1024) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        let name = if let Some(rest) = l.strip_prefix("provider") {
            rest.trim().trim_start_matches('"').split('"').next()
        } else if let Some(rest) = l.strip_prefix("source") {
            rest.trim()
                .strip_prefix('=')
                .map(|v| v.trim().trim_matches('"'))
                .and_then(|v| v.rsplit('/').next())
        } else {
            None
        };
        if let Some(cloud) = name.and_then(|n| TF_PROVIDERS.iter().find(|(p, _)| *p == n))
            && !out.iter().any(|c| c == cloud.1)
        {
            out.push(cloud.1.to_string());
        }
    }
    out
}

/// Ecosystems whose config file (relative to `base`) names the Package
/// Firewall.
pub(crate) fn firewall_ecosystems(base: &Path, files: &[(&str, &str)]) -> Vec<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    for (rel, eco) in files {
        if read_small(&base.join(rel), 256 * 1024)
            .is_some_and(|t| FIREWALL_MARKERS.iter().any(|m| t.contains(m)))
        {
            out.insert((*eco).into());
        }
    }
    out.into_iter().collect()
}

pub(crate) fn read_small(p: &Path, max: u64) -> Option<String> {
    let md = std::fs::metadata(p).ok()?;
    if !md.is_file() || md.len() > max {
        return None;
    }
    std::fs::read_to_string(p).ok()
}

struct Walked {
    /// Repo-relative, "/"-separated, sorted.
    paths: Vec<String>,
    truncated: bool,
}

/// Lists up to [`MAX_FILES`] files under `root`, breadth first so the
/// top of the tree (where manifests and configs live) is always seen.
/// Nested repositories (a `.git` entry below the root) are left to their
/// own scan.
fn walk(root: &Path) -> Walked {
    let started = Instant::now();
    let mut paths = Vec::new();
    let mut truncated = false;
    let mut queue: std::collections::VecDeque<(PathBuf, usize)> = [(root.to_path_buf(), 0)].into();
    'outer: while let Some((dir, depth)) = queue.pop_front() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            if paths.len() >= MAX_FILES || started.elapsed() > BUDGET {
                truncated = true;
                break 'outer;
            }
            let Ok(ft) = e.file_type() else { continue };
            let name = e.file_name().to_string_lossy().into_owned();
            let p = e.path();
            if ft.is_dir() {
                if SKIP_DIRS.contains(&name.as_str())
                    || depth + 1 > MAX_DEPTH
                    || (depth > 0 && p.join(".git").exists())
                {
                    continue;
                }
                // Scanner config directories count as entries themselves.
                if let Ok(rel) = p.strip_prefix(root) {
                    let rel = rel.to_string_lossy().replace('\\', "/");
                    if SCANNERS
                        .iter()
                        .any(|(m, _)| m.strip_suffix('/') == Some(rel.as_str()))
                    {
                        paths.push(format!("{rel}/"));
                    }
                }
                queue.push_back((p, depth + 1));
            } else if ft.is_file()
                && let Ok(rel) = p.strip_prefix(root)
            {
                paths.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    paths.sort();
    Walked { paths, truncated }
}

#[cfg(test)]
mod tests;
