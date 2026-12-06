use super::*;
use sha2::{Digest, Sha256};

const BELAI_DETECTORS_SHA256: &str = include_str!("belai_detectors.sha256");

/// The vendored copy is belai's `internal/depwatch/testdata/detectors.json`
/// byte for byte. When belai changes a table: copy the file over, then
/// write its sha256 to `belai_detectors.sha256`.
#[test]
fn belai_detectors_pinned() {
    assert_eq!(
        hex::encode(Sha256::digest(BELAI_DETECTORS.as_bytes())),
        BELAI_DETECTORS_SHA256.trim()
    );
    let d = detectors();
    assert_eq!(d.manifest_files["go.mod"].ecosystem, "golang");
    assert!(d.manifest_files["Cargo.lock"].lock);
    assert_eq!(d.manifest_extensions[".tf"].ecosystem, "terraform");
}

/// With belai checked out beside Keleustes (as in the workspace), the
/// copy must match belai's current file.
#[test]
fn belai_detectors_match_checkout() {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../belai/internal/depwatch/testdata/detectors.json");
    if let Ok(theirs) = std::fs::read_to_string(&p) {
        assert_eq!(theirs, BELAI_DETECTORS, "re-vendor {}", p.display());
    }
}

fn write(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

#[cfg(unix)]
fn chmod_x(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn fixture() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    write(
        r,
        "package.json",
        r#"{"scripts":{"test":"vitest","lint":"eslint ."},"devDependencies":{}}"#,
    );
    write(r, "package-lock.json", "{}");
    write(r, "vitest.config.ts", "");
    write(r, "eslint.config.js", "");
    write(r, "src/a.ts", "");
    write(r, "src/b.ts", "");
    write(r, "src/c.tsx", "");
    write(r, "tools/x.go", "");
    write(r, "go.mod", "module x\n");
    write(r, ".golangci.yml", "");
    write(
        r,
        "justfile",
        "set shell := [\"bash\"]\nx := \"1\"\ncheck:\n    cargo test\n@build target:\n    echo\n",
    );
    write(r, "Dockerfile", "FROM scratch\n");
    write(r, "deploy/app.yaml.tmpl", "");
    write(
        r,
        "deploy/k8s/deploy.yaml",
        "apiVersion: apps/v1\nkind: Deployment\n",
    );
    write(
        r,
        "deploy/stack.yaml",
        "AWSTemplateFormatVersion: '2010-09-09'\nResources: {}\n",
    );
    write(
        r,
        "infra/main.tf",
        "terraform {\n  required_providers {\n    cloudflare = {\n      source = \"cloudflare/cloudflare\"\n    }\n  }\n}\nprovider \"aws\" {}\n",
    );
    write(r, "cdk.json", "{}");
    write(r, "worker/wrangler.toml", "name = \"x\"\n");
    write(r, ".github/workflows/codeql-analysis.yml", "on: push\n");
    write(r, ".github/dependabot.yml", "version: 2\n");
    write(r, ".semgrep.yml", "rules: []\n");
    write(r, ".npmrc", "registry=https://packages.vulnetix.com/npm/\n");
    write(r, ".vulnetix/config.yaml", "");
    write(
        r,
        "lefthook.yml",
        "pre-commit:\n  commands:\n    sca:\n      glob: \"package*.json\"\n      run: vulnesis scan --sca\n    lint:\n      run: npx eslint {staged_files}\nskip_output: [meta]\n",
    );
    write(
        r,
        ".pre-commit-config.yaml",
        "default_stages: [commit]\nrepos:\n  - repo: https://github.com/gitleaks/gitleaks\n    hooks:\n      - id: gitleaks\n  - repo: local\n    hooks:\n      - id: tests\n        entry: cargo test\n        stages: [push]\n",
    );
    // A nested repository is left to its own scan.
    write(r, "third_party/lib/.git/HEAD", "ref: refs/heads/main\n");
    write(r, "third_party/lib/Cargo.toml", "");
    d
}

#[test]
fn reads_a_repository() {
    let d = fixture();
    let r = d.path();
    let hooks = r.join(".git/hooks");
    write(
        r,
        ".git/hooks/pre-push",
        "#!/bin/sh\nset -e\ncargo audit\nnpm test\n",
    );
    write(r, ".git/hooks/pre-commit.sample", "#!/bin/sh\nexit 0\n");
    #[cfg(unix)]
    chmod_x(&hooks.join("pre-push"));

    let c = read_repo(r, Some(&hooks), "");

    let langs: Vec<_> = c
        .languages
        .iter()
        .map(|l| (l.name.as_str(), l.files))
        .collect();
    assert_eq!(langs[0], ("typescript", 4), "{langs:?}");
    assert!(langs.contains(&("go", 1)));
    assert!(langs.contains(&("hcl", 1)));

    let man = |p: &str| c.manifests.iter().find(|m| m.path == p).cloned();
    assert_eq!(man("package.json").unwrap().ecosystem, "npm");
    assert!(man("package-lock.json").unwrap().lock);
    assert_eq!(man("go.mod").unwrap().ecosystem, "golang");
    assert_eq!(man("Dockerfile").unwrap().ecosystem, "docker");
    assert_eq!(
        man("deploy/k8s/deploy.yaml").unwrap().ecosystem,
        "kubernetes"
    );
    assert_eq!(
        man(".github/workflows/codeql-analysis.yml")
            .unwrap()
            .ecosystem,
        "github-actions"
    );
    assert!(
        man("third_party/lib/Cargo.toml").is_none(),
        "nested repo skipped"
    );

    let iac: Vec<_> = c
        .iac
        .iter()
        .map(|f| (f.kind.as_str(), f.path.as_str()))
        .collect();
    for want in [
        ("dockerfile", "Dockerfile"),
        ("kubernetes", "deploy/k8s/deploy.yaml"),
        ("cloudformation", "deploy/stack.yaml"),
        ("terraform", "infra/main.tf"),
        ("cdk", "cdk.json"),
        ("wrangler", "worker/wrangler.toml"),
    ] {
        assert!(iac.contains(&want), "{want:?} in {iac:?}");
    }
    assert_eq!(c.clouds, vec!["aws", "cloudflare", "kubernetes"]);

    let sc: Vec<_> = c
        .scanners
        .iter()
        .map(|s| (s.tool.as_str(), s.path.as_str()))
        .collect();
    for want in [
        ("codeql", ".github/workflows/codeql-analysis.yml"),
        ("dependabot", ".github/dependabot.yml"),
        ("semgrep", ".semgrep.yml"),
        ("vulnesis", ".vulnetix"),
    ] {
        assert!(sc.contains(&want), "{want:?} in {sc:?}");
    }
    assert!(c.vulnesis_config);
    assert_eq!(c.package_firewall, vec!["npm"]);

    let suites: Vec<_> = c
        .test_suites
        .iter()
        .map(|s| (s.name.as_str(), s.framework.as_str()))
        .collect();
    assert_eq!(
        suites,
        vec![("just-check", "just"), ("go", "go"), ("node", "vitest")]
    );
    let linters: Vec<_> = c.linters.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(linters, vec!["lint-golangci", "lint-eslint"]);
    assert_eq!(c.linters[1].command, vec!["npm", "run", "lint"]);

    let h = c.hooks.unwrap();
    assert_eq!(h.managers, vec!["lefthook", "pre-commit"]);
    let hook = |e: &str, s: &str| {
        h.hooks
            .iter()
            .find(|x| x.event == e && x.source == s)
            .map(|x| x.tokens.clone())
    };
    assert_eq!(
        hook("pre-commit", "lefthook").unwrap(),
        vec!["vulnesis", "npx", "npx eslint"]
    );
    assert_eq!(hook("pre-commit", "pre-commit").unwrap(), vec!["gitleaks"]);
    assert_eq!(
        hook("pre-push", "pre-commit").unwrap(),
        vec!["tests", "cargo", "cargo test"]
    );
    #[cfg(unix)]
    assert_eq!(
        hook("pre-push", "git").unwrap(),
        vec!["cargo", "cargo audit", "npm"]
    );
    assert!(hook("pre-commit", "git").is_none(), "samples are not hooks");
    assert!(!c.truncated);
}

#[test]
fn husky_shims_are_not_reported_twice() {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    write(
        r,
        ".husky/pre-commit",
        "npx lint-staged\nvulnesis scan --sca\n",
    );
    write(
        r,
        ".husky/_/pre-commit",
        "#!/usr/bin/env sh\n. \"$(dirname \"$0\")/h\"\n",
    );
    #[cfg(unix)]
    chmod_x(&r.join(".husky/_/pre-commit"));
    let h = hooks::read(r, Some(&r.join(".husky/_")), ".husky/_");
    assert_eq!(h.hooks_path, ".husky/_");
    assert_eq!(h.managers, vec!["husky"]);
    assert_eq!(h.hooks.len(), 1);
    assert_eq!(
        h.hooks[0].tokens,
        vec!["npx", "npx lint-staged", "vulnesis"]
    );
}

#[test]
fn walk_stops_at_the_file_cap() {
    let d = tempfile::tempdir().unwrap();
    for i in 0..(MAX_FILES + 5) {
        write(d.path(), &format!("f/{i}.rs"), "");
    }
    write(d.path(), "Cargo.toml", "");
    let c = read_repo(d.path(), None, "");
    assert!(c.truncated);
    assert_eq!(c.files as usize, MAX_FILES);
    // Breadth first: the root manifest is always seen.
    assert!(c.manifests.iter().any(|m| m.path == "Cargo.toml"));
}

#[test]
fn manifest_detection_follows_belai_order() {
    let none = || None;
    let m = |rel: &str| {
        let base = rel.rsplit('/').next().unwrap();
        manifest(rel, base, none).map(|m| (m.r#type, m.ecosystem))
    };
    assert_eq!(
        m("svc/api.Dockerfile"),
        Some(("Dockerfile".into(), "docker".into()))
    );
    assert_eq!(
        m("requirements/dev.txt"),
        Some(("requirements.txt".into(), "pypi".into()))
    );
    assert_eq!(
        m("app/App.csproj"),
        Some(("*.csproj".into(), "nuget".into()))
    );
    assert_eq!(
        m(".circleci/config.yml"),
        Some(("ci-pipeline".into(), "ci".into()))
    );
    assert_eq!(m("README.md"), None);
}
