//! Machine-wide wiring the factory acts on: which user-level package
//! manager config routes through the Package Firewall, which AI clients
//! go through the AI Firewall, and which clouds have CLI config. Files are
//! searched for the firewall hosts and markers only; names are all that is
//! kept, never profiles, accounts or keys.

use crate::pb;
use std::path::Path;

/// User-level registry config the Vulnesis CLI's `package-firewall`
/// command writes (cli `pkg/packagefirewall/config.go`), home-relative.
const USER_REGISTRY_CONFIG: &[(&str, &str)] = &[
    (".npmrc", "npm"),
    (".yarnrc.yml", "npm"),
    (".config/pip/pip.conf", "pypi"),
    (".pip/pip.conf", "pypi"),
    (".config/uv/uv.toml", "pypi"),
    (".cargo/config.toml", "cargo"),
    (".gemrc", "gem"),
    (".bundle/config", "gem"),
    (".m2/settings.xml", "maven"),
    (".nuget/NuGet/NuGet.Config", "nuget"),
    (".config/composer/config.json", "composer"),
    (".composer/config.json", "composer"),
    (".pub-cache/credentials.json", "pub"),
    (".hex/hex.config", "hex"),
    (".conan2/remotes.json", "conan"),
    (".Rprofile", "cran"),
    (".docker/daemon.json", "oci"),
    (".config/helm/repositories.yaml", "helm"),
];

/// AI client config the CLI's `ai-firewall` command writes (cli
/// `pkg/aifirewall/clients.go`), home-relative.
const AI_CLIENT_CONFIG: &[(&str, &str)] = &[
    (".claude/settings.json", "claude"),
    (".claude/settings.local.json", "claude"),
    (".codex/config.toml", "codex"),
    (".continue/config.yaml", "continue"),
    (".continue/config.json", "continue"),
    (".aider.conf.yml", "aider"),
    (".bashrc", "shell"),
    (".zshrc", "shell"),
    (".config/fish/config.fish", "shell"),
    (".profile", "shell"),
];

/// Text that means a config goes through the AI Firewall.
pub const AI_FIREWALL_MARKERS: &[&str] = &[
    "guardrails.vulnetix.com",
    "guardrails.vulnes.is",
    "Vulnetix AI Firewall",
    "Vulnesis AI Firewall",
];

/// CLI config whose presence names a cloud, home-relative.
const CLOUD_CONFIG: &[(&str, &str)] = &[
    (".aws/config", "aws"),
    (".aws/credentials", "aws"),
    (".config/gcloud/configurations", "gcp"),
    (".azure/azureProfile.json", "azure"),
    (".kube/config", "kubernetes"),
    (".config/.wrangler", "cloudflare"),
    (".wrangler", "cloudflare"),
    (".config/doctl/config.yaml", "digitalocean"),
    (".fly/config.yml", "fly"),
    (".config/hcloud/cli.toml", "hetzner"),
    (".oci/config", "oracle"),
    (".pulumi/credentials.json", "pulumi"),
    (".terraform.d/credentials.tfrc.json", "terraform-cloud"),
];

/// Reads the machine context under `home`.
pub fn read(home: &Path) -> pb::ReadinessMachineContext {
    let mut ai: Vec<String> = Vec::new();
    for (rel, client) in AI_CLIENT_CONFIG {
        if let Some(t) = super::read_small(&home.join(rel), 512 * 1024)
            && AI_FIREWALL_MARKERS.iter().any(|m| t.contains(m))
            && !ai.iter().any(|c| c == client)
        {
            ai.push((*client).into());
        }
    }
    ai.sort();
    let mut clouds: Vec<String> = CLOUD_CONFIG
        .iter()
        .filter(|(rel, _)| home.join(rel).exists())
        .map(|(_, c)| c.to_string())
        .collect();
    clouds.sort();
    clouds.dedup();
    pb::ReadinessMachineContext {
        package_firewall: super::firewall_ecosystems(home, USER_REGISTRY_CONFIG),
        ai_firewall: ai,
        clouds,
        harnesses: crate::harness::read(home),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_firewalls_and_clouds_by_marker_only() {
        let d = tempfile::tempdir().unwrap();
        let h = d.path();
        let w = |rel: &str, body: &str| {
            let p = h.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        };
        w(".npmrc", "registry=https://packages.vulnetix.com/npm/\n");
        w(
            ".config/pip/pip.conf",
            "[global]\nindex-url = https://pypi.org/simple\n",
        );
        w(
            ".cargo/config.toml",
            "# Vulnetix Package Firewall\n[registries]\n",
        );
        w(
            ".claude/settings.json",
            r#"{"env":{"ANTHROPIC_BASE_URL":"https://guardrails.vulnetix.com/anthropic/x/v1"}}"#,
        );
        w(".codex/config.toml", "model = \"x\"\n");
        w(".aws/config", "[default]\nregion = x\n");
        w(".kube/config", "apiVersion: v1\n");
        let m = read(h);
        assert_eq!(m.package_firewall, vec!["cargo", "npm"]);
        assert_eq!(m.ai_firewall, vec!["claude"]);
        assert_eq!(m.clouds, vec!["aws", "kubernetes"]);
    }
}
