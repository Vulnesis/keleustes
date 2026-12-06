//! What CI steps need on a machine: a fixed table from action references,
//! script commands and images to the programs that do the same work
//! locally, with the ways to install each.
//!
//! The scanner probes every program here; the readiness rules match a
//! repository's CI tokens (see [`crate::ci`]) against it.

/// What kind of program a [`ToolSpec`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolKind {
    /// Security and quality scanners (semgrep, trivy, ...).
    Scanner,
    /// Language toolchains (go, cargo, node, ...).
    Toolchain,
    /// Build and release tools (docker, goreleaser, just, ...).
    Build,
    /// Runs CI definitions locally (act, gitlab-ci-local).
    Runner,
    /// Container engines a runner needs.
    Engine,
    /// Signing and attestation (gpg, ssh-keygen, gitsign, cosign).
    Signing,
    /// Forge CLIs.
    Forge,
    /// Git itself.
    Vcs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub kind: ToolKind,
    /// Program names, first preferred.
    pub bins: &'static [&'static str],
    /// Arguments that print the version.
    pub version_args: &'static [&'static str],
    /// `uses:` prefixes (lowercase, no `@ref`).
    pub uses: &'static [&'static str],
    /// Script commands: a first word, or "word1 word2" for dispatchers.
    pub cmds: &'static [&'static str],
    /// Image name prefixes (no tag).
    pub images: &'static [&'static str],
    /// (package manager, command) pairs.
    pub install: &'static [(&'static str, &'static str)],
    pub docs: &'static str,
}

const V: &[&str] = &["--version"];

macro_rules! tool {
    ($id:literal, $label:literal, $kind:ident, bins: $bins:expr, uses: $uses:expr, cmds: $cmds:expr,
     images: $images:expr, install: $install:expr, docs: $docs:literal $(, version: $v:expr)?) => {
        ToolSpec {
            id: $id,
            label: $label,
            kind: ToolKind::$kind,
            bins: $bins,
            version_args: { let _v: &[&str] = V; $( let _v = $v; )? _v },
            uses: $uses,
            cmds: $cmds,
            images: $images,
            install: $install,
            docs: $docs,
        }
    };
}

pub static TOOLS: &[ToolSpec] = &[
    // ---- scanners ----------------------------------------------------------
    tool!("semgrep", "Semgrep", Scanner, bins: &["semgrep"],
        uses: &["returntocorp/semgrep-action", "semgrep/semgrep-action"], cmds: &["semgrep"],
        images: &["returntocorp/semgrep", "semgrep/semgrep"],
        install: &[("pipx", "pipx install semgrep"), ("brew", "brew install semgrep"), ("uv", "uv tool install semgrep")],
        docs: "https://semgrep.dev/docs/getting-started/"),
    tool!("codeql", "CodeQL", Scanner, bins: &["codeql"],
        uses: &["github/codeql-action"], cmds: &["codeql"], images: &[],
        install: &[("gh", "gh extension install github/gh-codeql"), ("brew", "brew install --cask codeql")],
        docs: "https://docs.github.com/code-security/codeql-cli"),
    tool!("trivy", "Trivy", Scanner, bins: &["trivy"],
        uses: &["aquasecurity/trivy-action", "aquasecurity/setup-trivy"], cmds: &["trivy"], images: &["aquasec/trivy"],
        install: &[("brew", "brew install trivy"), ("pacman", "sudo pacman -S trivy"), ("go", "go install github.com/aquasecurity/trivy/cmd/trivy@latest")],
        docs: "https://trivy.dev/latest/getting-started/installation/"),
    tool!("grype", "Grype", Scanner, bins: &["grype"],
        uses: &["anchore/scan-action"], cmds: &["grype"], images: &["anchore/grype"],
        install: &[("brew", "brew install grype"), ("pacman", "sudo pacman -S grype")],
        docs: "https://github.com/anchore/grype#installation"),
    tool!("syft", "Syft", Scanner, bins: &["syft"],
        uses: &["anchore/sbom-action"], cmds: &["syft"], images: &["anchore/syft"],
        install: &[("brew", "brew install syft"), ("pacman", "sudo pacman -S syft")],
        docs: "https://github.com/anchore/syft#installation"),
    tool!("osv-scanner", "OSV-Scanner", Scanner, bins: &["osv-scanner"],
        uses: &["google/osv-scanner-action"], cmds: &["osv-scanner"], images: &[],
        install: &[("brew", "brew install osv-scanner"), ("go", "go install github.com/google/osv-scanner/v2/cmd/osv-scanner@latest")],
        docs: "https://google.github.io/osv-scanner/installation/"),
    tool!("gitleaks", "Gitleaks", Scanner, bins: &["gitleaks"],
        uses: &["gitleaks/gitleaks-action"], cmds: &["gitleaks"], images: &["zricethezav/gitleaks", "ghcr.io/gitleaks/gitleaks"],
        install: &[("brew", "brew install gitleaks"), ("pacman", "sudo pacman -S gitleaks"), ("go", "go install github.com/zricethezav/gitleaks/v8@latest")],
        docs: "https://github.com/gitleaks/gitleaks#installing", version: &["version"]),
    tool!("trufflehog", "TruffleHog", Scanner, bins: &["trufflehog"],
        uses: &["trufflesecurity/trufflehog"], cmds: &["trufflehog"], images: &["trufflesecurity/trufflehog"],
        install: &[("brew", "brew install trufflehog")],
        docs: "https://github.com/trufflesecurity/trufflehog#floppy_disk-installation"),
    tool!("gosec", "gosec", Scanner, bins: &["gosec"],
        uses: &["securego/gosec"], cmds: &["gosec"], images: &["securego/gosec"],
        install: &[("go", "go install github.com/securego/gosec/v2/cmd/gosec@latest"), ("brew", "brew install gosec")],
        docs: "https://github.com/securego/gosec#install", version: &["-version"]),
    tool!("govulncheck", "govulncheck", Scanner, bins: &["govulncheck"],
        uses: &["golang/govulncheck-action"], cmds: &["govulncheck"], images: &[],
        install: &[("go", "go install golang.org/x/vuln/cmd/govulncheck@latest")],
        docs: "https://go.dev/doc/tutorial/govulncheck", version: &["-version"]),
    tool!("golangci-lint", "golangci-lint", Scanner, bins: &["golangci-lint"],
        uses: &["golangci/golangci-lint-action"], cmds: &["golangci-lint"], images: &["golangci/golangci-lint"],
        install: &[("brew", "brew install golangci-lint"), ("pacman", "sudo pacman -S golangci-lint")],
        docs: "https://golangci-lint.run/welcome/install/"),
    tool!("cargo-audit", "cargo-audit", Scanner, bins: &["cargo-audit"],
        uses: &["rustsec/audit-check", "actions-rs/audit-check"], cmds: &["cargo audit"], images: &[],
        install: &[("cargo", "cargo install cargo-audit --locked"), ("pacman", "sudo pacman -S cargo-audit")],
        docs: "https://github.com/rustsec/rustsec/tree/main/cargo-audit"),
    tool!("cargo-deny", "cargo-deny", Scanner, bins: &["cargo-deny"],
        uses: &["embarkstudios/cargo-deny-action"], cmds: &["cargo deny"], images: &[],
        install: &[("cargo", "cargo install cargo-deny --locked"), ("pacman", "sudo pacman -S cargo-deny")],
        docs: "https://embarkstudios.github.io/cargo-deny/"),
    tool!("hadolint", "Hadolint", Scanner, bins: &["hadolint"],
        uses: &["hadolint/hadolint-action"], cmds: &["hadolint"], images: &["hadolint/hadolint"],
        install: &[("brew", "brew install hadolint")],
        docs: "https://github.com/hadolint/hadolint#install"),
    tool!("shellcheck", "ShellCheck", Scanner, bins: &["shellcheck"],
        uses: &["ludeeus/action-shellcheck"], cmds: &["shellcheck"], images: &["koalaman/shellcheck"],
        install: &[("brew", "brew install shellcheck"), ("apt", "sudo apt install shellcheck"), ("pacman", "sudo pacman -S shellcheck")],
        docs: "https://github.com/koalaman/shellcheck#installing"),
    tool!("checkov", "Checkov", Scanner, bins: &["checkov"],
        uses: &["bridgecrewio/checkov-action"], cmds: &["checkov"], images: &["bridgecrew/checkov"],
        install: &[("pipx", "pipx install checkov"), ("brew", "brew install checkov")],
        docs: "https://www.checkov.io/2.Basics/Installing%20Checkov.html"),
    tool!("scorecard", "OpenSSF Scorecard", Scanner, bins: &["scorecard"],
        uses: &["ossf/scorecard-action"], cmds: &["scorecard"], images: &["gcr.io/openssf/scorecard"],
        install: &[("brew", "brew install scorecard"), ("go", "go install github.com/ossf/scorecard/v5@latest")],
        docs: "https://github.com/ossf/scorecard#installation", version: &["version"]),
    tool!("vulnesis", "Vulnesis CLI", Scanner, bins: &["vulnesis", "vulnetix"],
        uses: &["vulnesis/cli", "vulnetix/cli"], cmds: &["vulnesis", "vulnetix"], images: &[],
        install: &[("curl", "curl -fsSL https://cli.vulnes.is/install.sh | sh"), ("brew", "brew install vulnetix/tap/vulnetix"), ("go", "go install github.com/vulnetix/cli/v4@latest")],
        docs: "https://github.com/Vulnesis/cli#install", version: &["version"]),
    tool!("pip-audit", "pip-audit", Scanner, bins: &["pip-audit"],
        uses: &["pypa/gh-action-pip-audit"], cmds: &["pip-audit"], images: &[],
        install: &[("uv", "uv tool install pip-audit"), ("pipx", "pipx install pip-audit"), ("brew", "brew install pip-audit")],
        docs: "https://github.com/pypa/pip-audit"),
    tool!("bundler-audit", "bundler-audit", Scanner, bins: &["bundle-audit", "bundler-audit"],
        uses: &[], cmds: &["bundle-audit", "bundler-audit"], images: &[],
        install: &[("gem", "gem install bundler-audit")],
        docs: "https://github.com/rubysec/bundler-audit"),
    tool!("tflint", "TFLint", Scanner, bins: &["tflint"],
        uses: &["terraform-linters/setup-tflint"], cmds: &["tflint"], images: &["ghcr.io/terraform-linters/tflint"],
        install: &[("brew", "brew install tflint")],
        docs: "https://github.com/terraform-linters/tflint"),
    // ---- infrastructure and clouds ----------------------------------------
    tool!("terraform", "Terraform", Build, bins: &["terraform", "tofu"],
        uses: &["hashicorp/setup-terraform", "opentofu/setup-opentofu"], cmds: &["terraform", "tofu"], images: &["hashicorp/terraform"],
        install: &[("brew", "brew install opentofu"), ("pacman", "sudo pacman -S opentofu")],
        docs: "https://opentofu.org/docs/intro/install/", version: &["version"]),
    tool!("helm", "Helm", Build, bins: &["helm"],
        uses: &["azure/setup-helm"], cmds: &["helm"], images: &["alpine/helm"],
        install: &[("brew", "brew install helm"), ("pacman", "sudo pacman -S helm")],
        docs: "https://helm.sh/docs/intro/install/", version: &["version", "--short"]),
    tool!("kubectl", "kubectl", Build, bins: &["kubectl"],
        uses: &["azure/setup-kubectl"], cmds: &["kubectl"], images: &["bitnami/kubectl"],
        install: &[("brew", "brew install kubectl"), ("pacman", "sudo pacman -S kubectl")],
        docs: "https://kubernetes.io/docs/tasks/tools/", version: &["version", "--client"]),
    tool!("cdk", "AWS CDK", Build, bins: &["cdk"],
        uses: &[], cmds: &["cdk"], images: &[],
        install: &[("npm", "npm install -g aws-cdk")],
        docs: "https://docs.aws.amazon.com/cdk/v2/guide/cli.html"),
    tool!("pulumi", "Pulumi", Build, bins: &["pulumi"],
        uses: &["pulumi/actions"], cmds: &["pulumi"], images: &["pulumi/pulumi"],
        install: &[("brew", "brew install pulumi/tap/pulumi")],
        docs: "https://www.pulumi.com/docs/install/", version: &["version"]),
    tool!("aws", "AWS CLI", Build, bins: &["aws"],
        uses: &["aws-actions/configure-aws-credentials"], cmds: &["aws"], images: &["amazon/aws-cli"],
        install: &[("brew", "brew install awscli"), ("pacman", "sudo pacman -S aws-cli-v2")],
        docs: "https://docs.aws.amazon.com/cli/latest/userguide/getting-started-install.html"),
    tool!("gcloud", "Google Cloud CLI", Build, bins: &["gcloud"],
        uses: &["google-github-actions/setup-gcloud", "google-github-actions/auth"], cmds: &["gcloud"], images: &["google/cloud-sdk"],
        install: &[("brew", "brew install --cask google-cloud-sdk")],
        docs: "https://cloud.google.com/sdk/docs/install"),
    tool!("az", "Azure CLI", Build, bins: &["az"],
        uses: &["azure/login", "azure/cli"], cmds: &["az"], images: &["mcr.microsoft.com/azure-cli"],
        install: &[("brew", "brew install azure-cli")],
        docs: "https://learn.microsoft.com/cli/azure/install-azure-cli"),
    tool!("wrangler", "Cloudflare Wrangler", Build, bins: &["wrangler"],
        uses: &["cloudflare/wrangler-action"], cmds: &["wrangler"], images: &[],
        install: &[("npm", "npm install -g wrangler")],
        docs: "https://developers.cloudflare.com/workers/wrangler/install-and-update/"),
    tool!("doctl", "DigitalOcean doctl", Build, bins: &["doctl"],
        uses: &["digitalocean/action-doctl"], cmds: &["doctl"], images: &[],
        install: &[("brew", "brew install doctl")],
        docs: "https://docs.digitalocean.com/reference/doctl/how-to/install/", version: &["version"]),
    // ---- git hook managers ------------------------------------------------
    tool!("lefthook", "Lefthook", Build, bins: &["lefthook"],
        uses: &[], cmds: &["lefthook"], images: &[],
        install: &[("brew", "brew install lefthook"), ("npm", "npm install -g lefthook"), ("go", "go install github.com/evilmartians/lefthook@latest")],
        docs: "https://lefthook.dev/installation/", version: &["version"]),
    tool!("pre-commit", "pre-commit", Build, bins: &["pre-commit"],
        uses: &["pre-commit/action"], cmds: &["pre-commit"], images: &[],
        install: &[("uv", "uv tool install pre-commit"), ("pipx", "pipx install pre-commit"), ("brew", "brew install pre-commit")],
        docs: "https://pre-commit.com/#install"),
    // ---- signing -----------------------------------------------------------
    tool!("cosign", "cosign", Signing, bins: &["cosign"],
        uses: &["sigstore/cosign-installer"], cmds: &["cosign"], images: &[],
        install: &[("brew", "brew install cosign"), ("pacman", "sudo pacman -S cosign"), ("go", "go install github.com/sigstore/cosign/v2/cmd/cosign@latest")],
        docs: "https://docs.sigstore.dev/cosign/system_config/installation/", version: &["version"]),
    tool!("gitsign", "gitsign", Signing, bins: &["gitsign"],
        uses: &["chainguard-dev/actions/setup-gitsign"], cmds: &["gitsign"], images: &[],
        install: &[("brew", "brew install sigstore/tap/gitsign"), ("go", "go install github.com/sigstore/gitsign@latest")],
        docs: "https://docs.sigstore.dev/cosign/signing/gitsign/", version: &["version"]),
    tool!("gpg", "GnuPG", Signing, bins: &["gpg", "gpg2"],
        uses: &["crazy-max/ghaction-import-gpg"], cmds: &["gpg"], images: &[],
        install: &[("brew", "brew install gnupg"), ("apt", "sudo apt install gnupg"), ("pacman", "sudo pacman -S gnupg")],
        docs: "https://gnupg.org/download/"),
    tool!("ssh-keygen", "OpenSSH ssh-keygen", Signing, bins: &["ssh-keygen"],
        uses: &[], cmds: &["ssh-keygen"], images: &[],
        install: &[("apt", "sudo apt install openssh-client"), ("pacman", "sudo pacman -S openssh")],
        docs: "https://www.openssh.com/", version: &["-V"]),
    // ---- toolchains --------------------------------------------------------
    tool!("go", "Go", Toolchain, bins: &["go"],
        uses: &["actions/setup-go"], cmds: &["go"], images: &["golang"],
        install: &[("brew", "brew install go"), ("pacman", "sudo pacman -S go"), ("apt", "sudo apt install golang")],
        docs: "https://go.dev/doc/install", version: &["version"]),
    tool!("cargo", "Rust (cargo)", Toolchain, bins: &["cargo"],
        uses: &["dtolnay/rust-toolchain", "actions-rs/toolchain", "actions-rust-lang/setup-rust-toolchain"],
        cmds: &["cargo", "rustup"], images: &["rust"],
        install: &[("rustup", "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"), ("brew", "brew install rustup")],
        docs: "https://rustup.rs/"),
    tool!("node", "Node.js", Toolchain, bins: &["node"],
        uses: &["actions/setup-node"], cmds: &["node", "npm", "npx", "pnpm", "yarn"], images: &["node"],
        install: &[("brew", "brew install node"), ("pacman", "sudo pacman -S nodejs npm"), ("apt", "sudo apt install nodejs npm")],
        docs: "https://nodejs.org/en/download"),
    tool!("python", "Python", Toolchain, bins: &["python3", "python"],
        uses: &["actions/setup-python"], cmds: &["python", "python3", "pip", "pip3", "pipx", "uv", "poetry"], images: &["python"],
        install: &[("brew", "brew install python"), ("pacman", "sudo pacman -S python"), ("apt", "sudo apt install python3")],
        docs: "https://www.python.org/downloads/"),
    tool!("java", "Java", Toolchain, bins: &["java"],
        uses: &["actions/setup-java"], cmds: &["java", "mvn", "gradle", "./gradlew", "./mvnw"], images: &["eclipse-temurin", "maven", "gradle", "openjdk"],
        install: &[("brew", "brew install openjdk"), ("pacman", "sudo pacman -S jdk-openjdk"), ("apt", "sudo apt install default-jdk")],
        docs: "https://adoptium.net/installation/", version: &["-version"]),
    // ---- build -------------------------------------------------------------
    tool!("docker", "Docker", Engine, bins: &["docker"],
        uses: &["docker/build-push-action", "docker/setup-buildx-action", "docker/login-action", "docker/setup-qemu-action"],
        cmds: &["docker"], images: &["docker"],
        install: &[("brew", "brew install --cask docker"), ("pacman", "sudo pacman -S docker"), ("apt", "sudo apt install docker.io")],
        docs: "https://docs.docker.com/engine/install/"),
    tool!("podman", "Podman", Engine, bins: &["podman"],
        uses: &["redhat-actions/podman-login", "redhat-actions/buildah-build"], cmds: &["podman", "buildah"], images: &[],
        install: &[("brew", "brew install podman"), ("pacman", "sudo pacman -S podman"), ("apt", "sudo apt install podman")],
        docs: "https://podman.io/docs/installation"),
    tool!("goreleaser", "GoReleaser", Build, bins: &["goreleaser"],
        uses: &["goreleaser/goreleaser-action"], cmds: &["goreleaser"], images: &["goreleaser/goreleaser"],
        install: &[("brew", "brew install goreleaser"), ("go", "go install github.com/goreleaser/goreleaser/v2@latest")],
        docs: "https://goreleaser.com/install/"),
    tool!("just", "just", Build, bins: &["just"],
        uses: &["extractions/setup-just"], cmds: &["just"], images: &[],
        install: &[("brew", "brew install just"), ("pacman", "sudo pacman -S just"), ("cargo", "cargo install just --locked")],
        docs: "https://just.systems/man/en/packages.html"),
    tool!("make", "GNU Make", Build, bins: &["make"],
        uses: &[], cmds: &["make"], images: &[],
        install: &[("apt", "sudo apt install make"), ("pacman", "sudo pacman -S make"), ("brew", "brew install make")],
        docs: "https://www.gnu.org/software/make/"),
    // ---- runners -----------------------------------------------------------
    tool!("act", "act (GitHub Actions locally)", Runner, bins: &["act"],
        uses: &[], cmds: &[], images: &[],
        install: &[("brew", "brew install act"), ("pacman", "sudo pacman -S act"), ("gh", "gh extension install https://github.com/nektos/gh-act")],
        docs: "https://nektosact.com/installation/"),
    tool!("gitlab-ci-local", "gitlab-ci-local", Runner, bins: &["gitlab-ci-local"],
        uses: &[], cmds: &[], images: &[],
        install: &[("npm", "npm install -g gitlab-ci-local"), ("brew", "brew install gitlab-ci-local")],
        docs: "https://github.com/firecow/gitlab-ci-local#installation"),
    // ---- forge CLIs and git ------------------------------------------------
    tool!("gh", "GitHub CLI", Forge, bins: &["gh"],
        uses: &[], cmds: &["gh"], images: &[],
        install: &[("brew", "brew install gh"), ("pacman", "sudo pacman -S github-cli"), ("apt", "sudo apt install gh")],
        docs: "https://cli.github.com/"),
    tool!("glab", "GitLab CLI", Forge, bins: &["glab"],
        uses: &[], cmds: &["glab"], images: &[],
        install: &[("brew", "brew install glab"), ("pacman", "sudo pacman -S glab")],
        docs: "https://gitlab.com/gitlab-org/cli#installation"),
    tool!("tea", "Gitea/Forgejo CLI", Forge, bins: &["tea"],
        uses: &[], cmds: &["tea"], images: &[],
        install: &[("brew", "brew install tea"), ("go", "go install code.gitea.io/tea@latest")],
        docs: "https://gitea.com/gitea/tea#installation"),
    tool!("git", "Git", Vcs, bins: &["git"],
        uses: &[], cmds: &["git"], images: &[],
        install: &[("brew", "brew install git"), ("apt", "sudo apt install git"), ("pacman", "sudo pacman -S git")],
        docs: "https://git-scm.com/downloads"),
];

/// Actions that need no program on the machine: they move files around the
/// hosted runner or talk to the forge.
pub const NO_LOCAL_TOOL: &[&str] = &[
    "actions/checkout",
    "actions/cache",
    "actions/upload-artifact",
    "actions/download-artifact",
    "actions/github-script",
    "actions/labeler",
    "actions/stale",
    "actions/upload-pages-artifact",
    "actions/deploy-pages",
    "actions/configure-pages",
    "actions/create-github-app-token",
    "softprops/action-gh-release",
    "peter-evans/create-pull-request",
    "swatinem/rust-cache",
    "taiki-e/install-action",
    "github/dependency-review-action",
    "dependabot/fetch-metadata",
];

/// CI steps that make build provenance or attestations (SLSA build track).
pub const PROVENANCE: &[&str] = &[
    "uses:slsa-framework/slsa-github-generator",
    "uses:actions/attest-build-provenance",
    "uses:actions/attest-sbom",
    "uses:actions/attest",
    "run:cosign attest",
    "run:cosign attest-blob",
    "run:gh attestation",
];

/// Commands whose second word names the real tool ("cargo audit").
pub const DISPATCHERS: &[&str] = &["cargo", "npx", "pipx", "uvx", "gh", "cosign"];

/// Shell words that are not programs.
pub const SHELL_WORDS: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "do", "done", "while", "case", "esac", "export",
    "echo", "cd", "set", "test", "[", "[[", "true", "false", "exit", "source", ".", "printf",
    "mkdir", "rm", "cp", "mv", "cat", "ls", "chmod", "sudo", "env", "local", "return", "shift",
    "unset", "read", "eval", "exec", "{", "}", "(", ")", "tee", "grep", "sed", "awk", "tr", "cut",
    "sort", "uniq", "head", "tail", "xargs", "find", "touch", "ln", "pwd", "wc", "curl", "wget",
    "tar", "unzip", "sh", "bash", "zsh", "pushd", "popd", "sleep", "date", "basename", "dirname",
];

pub fn by_id(id: &str) -> Option<&'static ToolSpec> {
    TOOLS.iter().find(|t| t.id == id)
}

/// Every program the scanner probes, de-duplicated.
pub fn all_bins() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for t in TOOLS {
        for b in t.bins {
            if !out.contains(b) {
                out.push(b);
            }
        }
    }
    out
}

/// What a CI token (see [`crate::ci`]) needs locally.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// A known program.
    Tool(&'static ToolSpec),
    /// Nothing local (checkout, cache, ...), or a shell builtin.
    Nothing,
    /// A provenance or attestation step.
    Provenance,
    /// An action or image we do not know: runs only under a CI runner.
    Unknown,
}

/// Classifies one token: `uses:<ref>`, `run:<command>` or `image:<name>`.
pub fn classify(token: &str) -> Need {
    if PROVENANCE.iter().any(|p| token.starts_with(p)) {
        return Need::Provenance;
    }
    if let Some(r) = token.strip_prefix("uses:") {
        if let Some(image) = r.strip_prefix("docker://") {
            return classify(&format!("image:{image}"));
        }
        if r.starts_with("./") {
            return Need::Unknown;
        }
        if NO_LOCAL_TOOL.iter().any(|p| prefixed(r, p)) {
            return Need::Nothing;
        }
        return TOOLS
            .iter()
            .find(|t| t.uses.iter().any(|p| prefixed(r, p)))
            .map_or(Need::Unknown, Need::Tool);
    }
    if let Some(c) = token.strip_prefix("run:") {
        let first = c.split(' ').next().unwrap_or("");
        if SHELL_WORDS.contains(&first) {
            return Need::Nothing;
        }
        // Prefer a two-word match ("cargo audit") over the dispatcher.
        if let Some(t) = TOOLS.iter().find(|t| t.cmds.contains(&c)) {
            return Need::Tool(t);
        }
        if let Some(t) = TOOLS.iter().find(|t| t.cmds.contains(&first)) {
            return Need::Tool(t);
        }
        // An unknown command: a project script or a tool we do not list.
        return Need::Nothing;
    }
    if let Some(i) = token.strip_prefix("image:") {
        let name = image_name(i);
        return TOOLS
            .iter()
            .find(|t| t.images.iter().any(|p| prefixed(&name, p)))
            .map_or(Need::Unknown, Need::Tool);
    }
    Need::Nothing
}

/// "a/b" matches "a/b", "a/b/sub" and "a/b-x" only at a path boundary.
fn prefixed(s: &str, prefix: &str) -> bool {
    s == prefix
        || s.strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// An image reference without tag or digest, and without "docker.io/" or
/// "library/".
pub fn image_name(i: &str) -> String {
    let i = i.split('@').next().unwrap_or(i);
    // A tag is the part after the last ':' that follows the last '/'.
    let slash = i.rfind('/').map_or(0, |p| p + 1);
    let base = match i[slash..].find(':') {
        Some(c) => &i[..slash + c],
        None => i,
    };
    let base = base.strip_prefix("docker.io/").unwrap_or(base);
    base.strip_prefix("library/")
        .unwrap_or(base)
        .to_ascii_lowercase()
}

/// Every (reported name, program) pair the scanner looks for: "gpg" for the
/// first program of a tool, "gpg:gpg2" for the others. Sent to reporters
/// without the catalogue.
pub fn probe_names() -> Vec<(String, &'static str)> {
    let mut out = Vec::new();
    for t in TOOLS {
        for (i, b) in t.bins.iter().enumerate() {
            out.push((
                if i == 0 {
                    t.id.to_string()
                } else {
                    format!("{}:{b}", t.id)
                },
                *b,
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(t: &str) -> &'static str {
        match classify(t) {
            Need::Tool(s) => s.id,
            other => panic!("{t}: {other:?}"),
        }
    }

    #[test]
    fn classifies_actions_commands_and_images() {
        assert_eq!(tool("uses:returntocorp/semgrep-action"), "semgrep");
        assert_eq!(tool("uses:github/codeql-action/init"), "codeql");
        assert_eq!(tool("run:semgrep"), "semgrep");
        assert_eq!(tool("run:cargo audit"), "cargo-audit");
        assert_eq!(tool("run:cargo"), "cargo");
        assert_eq!(tool("image:returntocorp/semgrep"), "semgrep");
        assert_eq!(tool("image:golang"), "go");
        assert_eq!(classify("uses:actions/checkout"), Need::Nothing);
        assert_eq!(classify("uses:some/unknown-action"), Need::Unknown);
        assert_eq!(classify("uses:./.github/actions/local"), Need::Unknown);
        assert_eq!(classify("run:echo"), Need::Nothing);
        assert_eq!(classify("run:./scripts/build.sh"), Need::Nothing);
        assert_eq!(
            classify("uses:actions/attest-build-provenance"),
            Need::Provenance
        );
        assert_eq!(
            classify(
                "uses:slsa-framework/slsa-github-generator/.github/workflows/generator_generic_slsa3.yml"
            ),
            Need::Provenance
        );
        // A prefix only matches at a path boundary.
        assert_eq!(classify("uses:actions/setup-go-extra"), Need::Unknown);
    }

    #[test]
    fn image_names_drop_tags_digests_and_library() {
        assert_eq!(image_name("golang:1.23"), "golang");
        assert_eq!(image_name("docker.io/library/python:3.12-slim"), "python");
        assert_eq!(
            image_name("registry:5000/team/img:tag"),
            "registry:5000/team/img"
        );
        assert_eq!(image_name("aquasec/trivy@sha256:abc"), "aquasec/trivy");
    }

    #[test]
    fn every_tool_has_a_program_and_an_install_route() {
        for t in TOOLS {
            assert!(!t.bins.is_empty(), "{}", t.id);
            assert!(!t.install.is_empty() || !t.docs.is_empty(), "{}", t.id);
        }
        assert!(all_bins().contains(&"act"));
    }
}
