//! The programs this crate updates.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Component {
    Keleustes,
    Broker,
    Belai,
    Cli,
}

impl Component {
    pub const ALL: [Component; 4] = [
        Component::Keleustes,
        Component::Broker,
        Component::Belai,
        Component::Cli,
    ];

    /// The id used on the wire, in state and on the command line.
    pub fn id(self) -> &'static str {
        match self {
            Component::Keleustes => "keleustes",
            Component::Broker => "broker",
            Component::Belai => "belai",
            Component::Cli => "cli",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.id() == s)
    }

    pub fn label(self) -> &'static str {
        match self {
            Component::Keleustes => "Keleustes",
            Component::Broker => "Model broker",
            Component::Belai => "Belai",
            Component::Cli => "Vulnesis CLI",
        }
    }

    pub fn bin(self) -> &'static str {
        match self {
            Component::Keleustes => "keleustes",
            Component::Broker => "kls-broker",
            Component::Belai => "belai",
            Component::Cli => "vulnesis",
        }
    }

    pub fn repo(self) -> &'static str {
        match self {
            Component::Keleustes | Component::Broker => "Vulnesis/keleustes",
            Component::Belai => "Vulnesis/belai",
            Component::Cli => "Vulnesis/cli",
        }
    }

    /// The Homebrew formula and Scoop manifest name. The broker ships in the
    /// Keleustes formula.
    pub fn package(self) -> &'static str {
        match self {
            Component::Keleustes | Component::Broker => "keleustes",
            Component::Belai => "belai",
            Component::Cli => "vulnesis",
        }
    }

    /// Whether a running process keeps the old version until a relaunch.
    pub fn relaunches(self) -> bool {
        self != Component::Cli
    }

    pub fn file_name(self, os: &str) -> String {
        if os == "windows" {
            format!("{}.exe", self.bin())
        } else {
            self.bin().to_string()
        }
    }

    /// Every release asset that is this program for `os`/`arch` (Rust's
    /// `std::env::consts` names). belai has one per build variant, and an
    /// update keeps the variant.
    pub fn assets(self, os: &str, arch: &str) -> Vec<String> {
        let os = match os {
            "linux" => "linux",
            "macos" => "darwin",
            "windows" => "windows",
            _ => return Vec::new(),
        };
        let arch = match (self, os, arch) {
            (_, _, "x86_64") => "amd64",
            // Windows on Arm runs the amd64 build.
            (Component::Keleustes, "windows", "aarch64") => "amd64",
            (_, _, "aarch64") => "arm64",
            (Component::Cli, "linux", "x86") => "386",
            (Component::Cli, "linux", "arm") => "arm",
            _ => return Vec::new(),
        };
        if self == Component::Broker && os == "windows" {
            return Vec::new();
        }
        let ext = if os == "windows" { ".exe" } else { "" };
        let variants: &[&str] = match self {
            Component::Belai => &[
                "",
                "-no-classifier",
                "-bert-guardrails",
                "-bert-guardrails-jailbreak",
                "-pix-sandbox",
            ],
            _ => &[""],
        };
        variants
            .iter()
            .map(|v| format!("{}{v}-{os}-{arch}{ext}", self.bin()))
            .collect()
    }

    /// What a person runs to install the latest release by hand.
    pub fn manual(self, os: &str) -> String {
        if os == "windows" {
            return format!("https://github.com/{}/releases/latest", self.repo());
        }
        let args = if self == Component::Broker {
            " -s -- --broker"
        } else {
            ""
        };
        format!(
            "curl -fsSL https://github.com/{}/releases/latest/download/install.sh | sh{args}",
            self.repo()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assets_match_the_published_names() {
        let one = |c: Component, os, arch| c.assets(os, arch).join(" ");
        assert_eq!(
            one(Component::Keleustes, "linux", "x86_64"),
            "keleustes-linux-amd64"
        );
        assert_eq!(
            one(Component::Keleustes, "windows", "aarch64"),
            "keleustes-windows-amd64.exe"
        );
        assert_eq!(
            one(Component::Broker, "macos", "aarch64"),
            "kls-broker-darwin-arm64"
        );
        assert_eq!(one(Component::Broker, "windows", "x86_64"), "");
        assert_eq!(
            one(Component::Cli, "windows", "aarch64"),
            "vulnesis-windows-arm64.exe"
        );
        let belai = Component::Belai.assets("linux", "x86_64");
        assert_eq!(belai.len(), 5);
        assert!(belai.contains(&"belai-linux-amd64".to_string()));
        assert!(belai.contains(&"belai-bert-guardrails-linux-amd64".to_string()));
        for c in Component::ALL {
            assert_eq!(Component::parse(c.id()), Some(c));
        }
    }
}
