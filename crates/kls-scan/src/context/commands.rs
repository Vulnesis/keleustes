//! Test suites and linters, ported from belai's `internal/repomap`
//! (`commands`), `internal/testdetect` and `internal/lintdetect`. Only
//! marker-file presence, justfile recipe names and `package.json` script
//! names are read.

use crate::pb;
use std::path::Path;

/// The test suites the repository's marker files name, in belai's order.
pub fn test_suites(root: &Path) -> Vec<pb::ReadinessTestSuite> {
    let has = |n: &str| root.join(n).exists();
    let mut out: Vec<pb::ReadinessTestSuite> = Vec::new();
    let mut add = |name: &str, eco: &str, fw: &str, cmd: &[&str]| {
        if !out.iter().any(|s| s.name == name) {
            out.push(pb::ReadinessTestSuite {
                name: name.into(),
                ecosystem: eco.into(),
                framework: fw.into(),
                command: cmd.iter().map(|s| s.to_string()).collect(),
            });
        }
    };
    let recipes = just_recipes(root);
    for r in ["check", "test"] {
        if recipes.iter().any(|x| x == r) {
            add(&format!("just-{r}"), "just", "just", &["just", r]);
        }
    }
    if has("Makefile") {
        add("make-test", "make", "make", &["make", "test"]);
    }
    if has("go.mod") {
        add("go", "go", "go", &["go", "test", "./..."]);
    }
    if has("Cargo.toml") {
        add("cargo", "rust", "cargo", &["cargo", "test"]);
    }
    if has("pyproject.toml") {
        add("pytest", "python", "pytest", &["pytest"]);
    }
    if has_script(root, "test") {
        let fw = node_framework(root);
        add("node", "node", fw, &["npm", "test"]);
    }
    if has("Gemfile") && has(".rspec") {
        add("rspec", "ruby", "rspec", &["bundle", "exec", "rspec"]);
    } else if has("Rakefile") {
        add("rake-test", "ruby", "minitest", &["rake", "test"]);
    }
    if has("gradlew") {
        add("gradle", "jvm", "gradle", &["./gradlew", "test"]);
    }
    if has("mvnw") {
        add("maven", "jvm", "maven", &["./mvnw", "test"]);
    }
    if has_dotnet_project(root) {
        add("dotnet", "dotnet", "dotnet", &["dotnet", "test"]);
    }
    out
}

/// (name, tool, ecosystem, argv, marker files).
type LinterRule = (
    &'static str,
    &'static str,
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
);

/// belai's lintdetect table.
const LINTERS: &[LinterRule] = &[
    (
        "lint-golangci",
        "golangci-lint",
        "go",
        &["golangci-lint", "run"],
        &[".golangci.yml", ".golangci.yaml"],
    ),
    (
        "lint-ruff",
        "ruff",
        "python",
        &["ruff", "check"],
        &["ruff.toml", ".ruff.toml"],
    ),
    (
        "lint-rustfmt",
        "rustfmt",
        "rust",
        &["cargo", "fmt", "--check"],
        &["rustfmt.toml", ".rustfmt.toml"],
    ),
    (
        "lint-clippy",
        "clippy",
        "rust",
        &["cargo", "clippy"],
        &["clippy.toml", ".clippy.toml"],
    ),
    (
        "lint-rubocop",
        "rubocop",
        "ruby",
        &["rubocop"],
        &[".rubocop.yml"],
    ),
];

const ESLINT_MARKERS: &[&str] = &[
    "eslint.config.js",
    "eslint.config.mjs",
    "eslint.config.cjs",
    "eslint.config.ts",
    "eslint.config.mts",
    "eslint.config.cts",
    ".eslintrc",
    ".eslintrc.js",
    ".eslintrc.cjs",
    ".eslintrc.json",
    ".eslintrc.yml",
    ".eslintrc.yaml",
];

/// The linters whose rule files are checked in. ESLint counts only with a
/// config and a `lint` script, run through the lockfile's package manager.
pub fn linters(root: &Path) -> Vec<pb::ReadinessLinter> {
    let mut out = Vec::new();
    for (name, tool, eco, cmd, markers) in LINTERS {
        if let Some(m) = markers.iter().find(|m| root.join(m).exists()) {
            out.push(pb::ReadinessLinter {
                name: (*name).into(),
                tool: (*tool).into(),
                ecosystem: (*eco).into(),
                marker: (*m).into(),
                command: cmd.iter().map(|s| s.to_string()).collect(),
            });
        }
    }
    if has_script(root, "lint")
        && let Some(m) = ESLINT_MARKERS.iter().find(|m| root.join(m).exists())
    {
        let pm = if root.join("pnpm-lock.yaml").exists() {
            "pnpm"
        } else if root.join("yarn.lock").exists() {
            "yarn"
        } else {
            "npm"
        };
        out.push(pb::ReadinessLinter {
            name: "lint-eslint".into(),
            tool: "eslint".into(),
            ecosystem: "node".into(),
            marker: (*m).into(),
            command: vec![pm.into(), "run".into(), "lint".into()],
        });
    }
    out
}

/// Whether `package.json` declares the script (its key only).
pub(crate) fn has_script(root: &Path, name: &str) -> bool {
    super::read_small(&root.join("package.json"), 1024 * 1024)
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .is_some_and(|v| v["scripts"].get(name).is_some())
}

fn node_framework(root: &Path) -> &'static str {
    let any = |names: &[&str]| names.iter().any(|n| root.join(n).exists());
    if any(&[
        "jest.config.js",
        "jest.config.ts",
        "jest.config.mjs",
        "jest.config.cjs",
        "jest.config.json",
    ]) {
        "jest"
    } else if any(&[
        "vitest.config.ts",
        "vitest.config.js",
        "vitest.config.mts",
        "vitest.workspace.ts",
        "vitest.workspace.js",
    ]) {
        "vitest"
    } else if any(&[
        ".mocharc.json",
        ".mocharc.js",
        ".mocharc.yml",
        ".mocharc.yaml",
        "mocha.opts",
    ]) {
        "mocha"
    } else {
        ""
    }
}

fn has_dotnet_project(root: &Path) -> bool {
    std::fs::read_dir(root).is_ok_and(|rd| {
        rd.flatten().any(|e| {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            [".sln", ".slnx", ".csproj", ".fsproj", ".vbproj"]
                .iter()
                .any(|x| n.ends_with(x))
        })
    })
}

/// Recipe names in the justfile (belai's `justRecipes`).
pub(crate) fn just_recipes(root: &Path) -> Vec<String> {
    let Some(text) = ["justfile", "Justfile", ".justfile"]
        .iter()
        .find_map(|n| super::read_small(&root.join(n), 1024 * 1024))
    else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        if line.is_empty() || line.starts_with([' ', '\t', '#', '[']) {
            continue;
        }
        let Some(colon) = line.find(':') else {
            continue;
        };
        if colon == 0 || line[colon..].starts_with(":=") {
            continue;
        }
        let Some(head) = line[..colon].split_whitespace().next() else {
            continue;
        };
        if matches!(head, "set" | "alias" | "import" | "mod" | "export") {
            continue;
        }
        let name = head.trim_start_matches('@');
        let ok = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if ok && !out.iter().any(|x| x == name) {
            out.push(name.into());
        }
    }
    out
}
