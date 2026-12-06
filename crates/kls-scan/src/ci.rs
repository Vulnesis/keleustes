//! Reads a repository's CI definitions down to tokens: `uses:<ref>`,
//! `run:<command>` and `image:<name>`. Nothing else of the file leaves the
//! machine.
//!
//! One walker serves GitHub Actions (and the Gitea/Forgejo copies of it),
//! GitLab CI and Bitbucket Pipelines: it collects every `uses` string, every
//! `image` (a string or `{name: ...}`), and the commands in `run`, `script`,
//! `before_script` and `after_script`.

use kls_proto::v1 as pb;
use serde_norway::Value;
use std::path::Path;

use crate::catalog::{DISPATCHERS, SHELL_WORDS};

/// Tokens kept per file.
const MAX_TOKENS: usize = 200;
/// CI files larger than this are skipped.
const MAX_FILE: u64 = 512 * 1024;
/// Workflow files read per directory.
const MAX_WORKFLOWS: usize = 64;
/// CI variable names reported (as `var:<name>`): GitLab's runner
/// provenance switch.
pub const VARIABLES: &[&str] = &["RUNNER_GENERATE_ARTIFACTS_METADATA"];

/// Every CI definition in the repository at `root`.
pub fn read_repo(root: &Path) -> Vec<pb::ReadinessCiFile> {
    let mut out = Vec::new();
    for dir in [
        ".github/workflows",
        ".gitea/workflows",
        ".forgejo/workflows",
    ] {
        let Ok(rd) = std::fs::read_dir(root.join(dir)) else {
            continue;
        };
        let mut files: Vec<_> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e == "yml" || e == "yaml")
            })
            .collect();
        files.sort();
        for p in files.into_iter().take(MAX_WORKFLOWS) {
            if let Some(f) = read_file(root, &p, "github-actions") {
                out.push(f);
            }
        }
    }
    for (name, system) in [
        (".gitlab-ci.yml", "gitlab-ci"),
        ("bitbucket-pipelines.yml", "bitbucket-pipelines"),
    ] {
        if let Some(f) = read_file(root, &root.join(name), system) {
            out.push(f);
        }
    }
    out
}

fn read_file(root: &Path, p: &Path, system: &str) -> Option<pb::ReadinessCiFile> {
    let m = std::fs::symlink_metadata(p).ok()?;
    if !m.is_file() || m.len() > MAX_FILE {
        return None;
    }
    let text = std::fs::read_to_string(p).ok()?;
    let rel = p
        .strip_prefix(root)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/");
    Some(pb::ReadinessCiFile {
        path: rel,
        system: system.into(),
        tokens: tokens(&text),
    })
}

/// The tokens of one CI file. A file that does not parse yields none.
pub fn tokens(yaml: &str) -> Vec<String> {
    let Ok(v) = serde_norway::from_str::<Value>(yaml) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    walk(&v, &mut out);
    out.truncate(MAX_TOKENS);
    out
}

fn push(out: &mut Vec<String>, t: String) {
    if out.len() < MAX_TOKENS && !out.contains(&t) {
        out.push(t);
    }
}

fn walk(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Mapping(m) => {
            for (k, val) in m {
                let key = k.as_str().unwrap_or("");
                match key {
                    "uses" => {
                        if let Some(s) = val.as_str() {
                            let r = s.split('@').next().unwrap_or(s).trim();
                            if !r.is_empty() && !r.contains("${{") {
                                push(out, format!("uses:{}", r.to_ascii_lowercase()));
                            }
                        }
                    }
                    "image" => {
                        let name = match val {
                            Value::String(s) => Some(s.as_str()),
                            Value::Mapping(_) => val.get("name").and_then(Value::as_str),
                            _ => None,
                        };
                        if let Some(n) = name
                            .map(str::trim)
                            .filter(|n| !n.is_empty() && !n.contains('$'))
                        {
                            push(out, format!("image:{n}"));
                        }
                    }
                    // Variable names only, and only the few readiness
                    // reads; values can be secrets.
                    "variables" => {
                        if let Value::Mapping(vars) = val {
                            for name in vars.keys().filter_map(Value::as_str) {
                                if VARIABLES.contains(&name) {
                                    push(out, format!("var:{name}"));
                                }
                            }
                        }
                    }
                    "run" | "script" | "before_script" | "after_script" => {
                        for line in script_lines(val) {
                            for c in commands(&line) {
                                push(out, format!("run:{c}"));
                            }
                        }
                        // Bitbucket nests steps under `script` lists of
                        // mappings (pipes); keep walking.
                        walk(val, out);
                    }
                    _ => walk(val, out),
                }
            }
        }
        Value::Sequence(s) => s.iter().for_each(|x| walk(x, out)),
        Value::Tagged(t) => walk(&t.value, out),
        _ => {}
    }
}

fn script_lines(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) => s.lines().map(str::to_string).collect(),
        Value::Sequence(items) => items
            .iter()
            .filter_map(Value::as_str)
            .flat_map(|s| s.lines().map(str::to_string).collect::<Vec<_>>())
            .collect(),
        _ => Vec::new(),
    }
}

/// The commands a script line runs: the first word of each pipeline stage
/// (two words for dispatchers like `cargo audit`), past `sudo` and
/// `VAR=value` prefixes. Builtins and variables are dropped.
pub fn commands(line: &str) -> Vec<String> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return Vec::new();
    }
    let mut out = Vec::new();
    for stage in line.split(['|', ';', '&']) {
        let mut words = stage
            .split_whitespace()
            .skip_while(|w| *w == "sudo" || *w == "time" || *w == "exec" || is_assignment(w));
        let Some(first) = words.next() else {
            continue;
        };
        let first = first.trim_matches(|c| c == '(' || c == ')' || c == '"' || c == '\'');
        // Redirections ("2>&1"), variables and flags are not programs.
        if !first
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '.' || c == '/')
            || first.contains("${{")
            || SHELL_WORDS.contains(&first)
        {
            continue;
        }
        // "/usr/bin/semgrep" names semgrep; "./scripts/x.sh" stays a path.
        let first = if first.starts_with('/') {
            first.rsplit('/').next().unwrap_or(first)
        } else {
            first
        };
        out.push(first.to_string());
        if !DISPATCHERS.contains(&first) {
            continue;
        }
        let mut args = words.filter(|w| !w.starts_with('-') && !w.starts_with('+'));
        let word = |w: &str| {
            w.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        };
        match args.next() {
            // "pipx run semgrep" runs semgrep.
            Some("run" | "exec") => {
                if let Some(tool) = args.next().filter(|w| word(w)) {
                    out.push(tool.to_string());
                }
            }
            Some(second) if word(second) => out.push(format!("{first} {second}")),
            _ => {}
        }
    }
    out
}

fn is_assignment(w: &str) -> bool {
    w.split_once('=').is_some_and(|(k, _)| {
        !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_workflow_tokens() {
        let y = r#"
name: ci
on: [push]
jobs:
  scan:
    runs-on: ubuntu-latest
    container: { image: "returntocorp/semgrep:latest" }
    steps:
      - uses: actions/checkout@v4
      - uses: GitHub/CodeQL-Action/init@v3
      - run: |
          sudo apt-get install -y jq
          FOO=1 semgrep ci --config auto | tee out.txt
          cargo +nightly audit && echo ok
      - uses: ${{ matrix.action }}
  provenance:
    uses: slsa-framework/slsa-github-generator/.github/workflows/generator_generic_slsa3.yml@v2.0.0
"#;
        let t = tokens(y);
        assert!(t.contains(&"uses:actions/checkout".into()), "{t:?}");
        assert!(t.contains(&"uses:github/codeql-action/init".into()));
        assert!(t.contains(&"image:returntocorp/semgrep:latest".into()));
        assert!(t.contains(&"run:apt-get".into()));
        assert!(t.contains(&"run:semgrep".into()));
        assert!(t.contains(&"run:cargo".into()));
        assert!(t.contains(&"run:cargo audit".into()));
        assert!(!t.iter().any(|x| x.contains("tee") || x.contains("echo")));
        assert!(!t.iter().any(|x| x.contains("matrix")));
        assert!(
            t.iter()
                .any(|x| x.starts_with("uses:slsa-framework/slsa-github-generator"))
        );
    }

    #[test]
    fn gitlab_and_bitbucket_tokens() {
        let gl = r#"
image: golang:1.23
variables:
  RUNNER_GENERATE_ARTIFACTS_METADATA: "true"
  DEPLOY_TOKEN: hunter2
lint:
  image: { name: golangci/golangci-lint:v1.61 }
  before_script: [ "go mod download" ]
  script:
    - golangci-lint run
    - /usr/local/bin/trivy fs .
"#;
        let t = tokens(gl);
        assert_eq!(
            t,
            vec![
                "image:golang:1.23",
                "var:RUNNER_GENERATE_ARTIFACTS_METADATA",
                "image:golangci/golangci-lint:v1.61",
                "run:go",
                "run:golangci-lint",
                "run:trivy"
            ]
        );
        let bb = r#"
pipelines:
  default:
    - step:
        image: python:3.12
        script:
          - pipx run semgrep --config auto
          - pipe: atlassian/git-secrets-scan:0.5.1
"#;
        let t = tokens(bb);
        assert!(t.contains(&"image:python:3.12".into()), "{t:?}");
        assert!(t.contains(&"run:pipx".into()));
        assert!(t.contains(&"run:semgrep".into()), "{t:?}");
        assert!(!t.iter().any(|x| x.starts_with("run:pipe")), "{t:?}");
    }

    #[test]
    fn bad_yaml_gives_nothing() {
        assert!(tokens("jobs: [unclosed").is_empty());
    }

    #[test]
    fn reads_ci_files_from_a_repo() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join(".github/workflows")).unwrap();
        std::fs::write(
            d.path().join(".github/workflows/ci.yml"),
            "jobs: {a: {steps: [{uses: aquasecurity/trivy-action@master}]}}",
        )
        .unwrap();
        std::fs::write(d.path().join(".github/workflows/notes.txt"), "x").unwrap();
        std::fs::write(
            d.path().join(".gitlab-ci.yml"),
            "t: {script: [gitleaks detect]}",
        )
        .unwrap();
        let files = read_repo(d.path());
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, ".github/workflows/ci.yml");
        assert_eq!(files[0].system, "github-actions");
        assert_eq!(files[0].tokens, vec!["uses:aquasecurity/trivy-action"]);
        assert_eq!(files[1].system, "gitlab-ci");
        assert_eq!(files[1].tokens, vec!["run:gitleaks"]);
    }
}
