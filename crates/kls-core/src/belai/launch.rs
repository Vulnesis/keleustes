//! How a host is launched: the options of `belai rc` and `kls-broker`, as
//! Fleet's Add node window edits them.
//!
//! [`RcOptions::args`] is the only place a `belai rc` command line is built:
//! the launch on this machine runs it as an argv, and [`remote_command`]
//! quotes it into the text a person pastes on another host.

use serde::{Deserialize, Serialize};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;

/// What belai does when not told (`rc.DefaultMax`, `rc.DefaultIdle`).
pub const DEFAULT_MAX: u32 = 3;
pub const DEFAULT_IDLE_MINUTES: u32 = 30;
/// Where the broker's OpenAI proxy listens unless told otherwise.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:18090";
/// The folder Keleustes makes for a host with nothing else to offer: `belai rc`
/// does not start without a directory.
pub const WORKSPACE: &str = "~/keleustes-work";
/// Most ranges belai takes (`netguard.MaxAllowedPrefixes` is no lower).
const MAX_CIDRS: usize = 8;

const BELAI_INSTALLER: &str = "https://raw.githubusercontent.com/Vulnesis/belai/main/install.sh";
const BROKER_INSTALLER: &str =
    "https://raw.githubusercontent.com/Vulnesis/keleustes/main/install.sh";

/// What stands in for a token that is not minted yet.
pub const PLACEHOLDER: &str = "<token>";

/// `--keleustes-manage`: what Keleustes may do on the host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Manage {
    Off,
    #[default]
    Read,
    Config,
    Provision,
}

impl Manage {
    fn word(self) -> &'static str {
        match self {
            Manage::Off => "off",
            Manage::Read => "read",
            Manage::Config => "config",
            Manage::Provision => "provision",
        }
    }
}

/// The options of `belai rc`. None and the default are belai's own.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RcOptions {
    pub dirs: Vec<String>,
    /// Sessions at once. Without `max_workers` it caps the workers too.
    pub max: Option<u32>,
    pub max_workers: Option<u32>,
    pub reserved_workers: Option<u32>,
    pub idle_minutes: Option<u32>,
    pub no_clone: bool,
    pub manage: Manage,
    pub shell: bool,
    pub web_controls: bool,
    pub web_guardrails_off: bool,
    pub web_project_settings: bool,
    pub web_shell: bool,
    pub private_cidrs: Vec<String>,
}

impl RcOptions {
    /// What the window preselects for this machine.
    pub fn this_host() -> Self {
        Self {
            manage: Manage::Provision,
            ..Default::default()
        }
    }

    /// Takes the flags an rc_restart set (its relaunch parameters, as
    /// belai names them), so the next start of belai uses them too.
    /// Parameters that are not flags (`force_after_s`, `persist`) are
    /// ignored. True when anything changed.
    pub fn apply_relaunch(&mut self, params: &std::collections::BTreeMap<String, String>) -> bool {
        let before = self.clone();
        let num = |v: &String| v.trim().parse::<u32>().ok();
        for (k, v) in params {
            let on = v.trim() == "true";
            match k.as_str() {
                "web_controls" => self.web_controls = on,
                "web_allow_guardrails_off" => self.web_guardrails_off = on,
                "web_project_settings" => self.web_project_settings = on,
                "web_shell" => self.web_shell = on,
                "no_clone" => self.no_clone = on,
                "max" => self.max = num(v).or(self.max),
                "max_workers" => self.max_workers = num(v).or(self.max_workers),
                "factory_reserved_workers" => {
                    self.reserved_workers = num(v).or(self.reserved_workers)
                }
                // belai takes seconds; the option is minutes, rounded up.
                "idle_s" => {
                    self.idle_minutes = num(v).map(|s| s.div_ceil(60).max(1)).or(self.idle_minutes)
                }
                _ => {}
            }
        }
        *self != before
    }

    /// The flags after `belai rc`, without `--detach`. A switch whose parent
    /// is off is left out.
    pub fn args(&self) -> Vec<String> {
        let mut a: Vec<String> = Vec::new();
        let mut pair = |k: &str, v: String| a.extend([k.to_string(), v]);
        for d in &self.dirs {
            pair("--dir", d.clone());
        }
        if let Some(n) = self.max {
            pair("--max", n.to_string());
        }
        if let Some(n) = self.max_workers {
            pair("--max-workers", n.to_string());
        }
        if let Some(n) = self.reserved_workers {
            pair("--factory-reserved-workers", n.to_string());
        }
        if let Some(n) = self.idle_minutes {
            pair("--idle", format!("{n}m"));
        }
        if self.manage != Manage::Read {
            pair("--keleustes-manage", self.manage.word().into());
        }
        for c in &self.private_cidrs {
            pair("--allow-private-cidr", c.clone());
        }
        for (on, flag) in [
            (
                self.shell && self.manage == Manage::Provision,
                "--keleustes-shell",
            ),
            (self.no_clone, "--no-clone"),
            (self.web_controls, "--web-controls"),
            (
                self.web_guardrails_off && self.web_controls,
                "--web-allow-guardrails-off",
            ),
            (self.web_project_settings, "--web-project-settings"),
            (self.web_shell, "--web-shell"),
        ] {
            if on {
                a.push(flag.into());
            }
        }
        a
    }

    /// What must change before belai would take these, as a sentence.
    pub fn validate(&self, windows: bool) -> Result<(), String> {
        for d in &self.dirs {
            check_path(d, windows)?;
        }
        if self.max == Some(0) {
            return Err("Allow at least 1 session".into());
        }
        if self.max_workers == Some(0) {
            return Err("Allow at least 1 worker".into());
        }
        if self.idle_minutes == Some(0) {
            return Err("Let a session idle for at least 1 minute".into());
        }
        if self.private_cidrs.len() > MAX_CIDRS {
            return Err(format!("Allow at most {MAX_CIDRS} private ranges"));
        }
        self.private_cidrs.iter().try_for_each(|c| check_cidr(c))
    }

    /// These options for a launch without a shell: `~` is `home`, and every
    /// directory must exist here.
    pub fn resolved(&self, home: Option<&Path>) -> Result<Self, String> {
        self.validate(cfg!(windows))?;
        let mut out = self.clone();
        for d in &mut out.dirs {
            let rest = d.strip_prefix('~').map(|r| r.trim_start_matches('/'));
            if let Some(rest) = rest {
                let home = home.ok_or("This machine has no home directory for ~")?;
                let full = if rest.is_empty() {
                    home.to_path_buf()
                } else {
                    home.join(rest)
                };
                *d = full.to_string_lossy().into_owned();
            }
            if !Path::new(d.as_str()).is_dir() {
                return Err(format!("{d} is not a directory on this machine"));
            }
        }
        Ok(out)
    }
}

/// An absolute path or one under `~/`, with nothing a terminal would act on.
pub fn check_path(p: &str, windows: bool) -> Result<(), String> {
    let b = p.as_bytes();
    let drive = windows
        && b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && matches!(b[2], b'\\' | b'/');
    if p.chars().any(char::is_control) {
        return Err("A path cannot hold control characters".into());
    }
    if drive || p == "~" || p.starts_with("~/") || (!windows && p.starts_with('/')) {
        return Ok(());
    }
    Err(format!("{p} is not a full path"))
}

/// belai's `ParseAllowCIDRs`: a private-use range with no host bits set.
pub fn check_cidr(s: &str) -> Result<(), String> {
    let bad = || format!("{s} is not a private range such as 10.0.0.0/8");
    let (ip, bits) = s.split_once('/').ok_or_else(bad)?;
    let ip: IpAddr = ip.parse().map_err(|_| bad())?;
    if bits.is_empty() || !bits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let bits: u32 = bits.parse().map_err(|_| bad())?;
    // (address, width) left-aligned in 128 bits, so one rule fits both.
    let wide = |ip: IpAddr| match ip {
        IpAddr::V4(a) => (u128::from(u32::from(a)) << 96, 32),
        IpAddr::V6(a) => (u128::from(a), 128),
    };
    let mask = |n: u32| u128::MAX.checked_shl(128 - n).unwrap_or(0);
    let (addr, width) = wide(ip);
    if bits > width {
        return Err(bad());
    }
    if addr & !mask(bits) != 0 {
        return Err(format!("{s} has host bits set"));
    }
    let inside = [
        ("10.0.0.0", 8),
        ("172.16.0.0", 12),
        ("192.168.0.0", 16),
        ("100.64.0.0", 10),
        ("fc00::", 7),
    ]
    .iter()
    .any(|(net, n)| {
        let net: IpAddr = net.parse().expect("a constant address");
        net.is_ipv4() == ip.is_ipv4() && bits >= *n && addr & mask(*n) == wide(net).0
    });
    if inside { Ok(()) } else { Err(bad()) }
}

/// An address and port the broker can bind.
pub fn check_listen(s: &str) -> Result<(), String> {
    match s.parse::<SocketAddr>() {
        Ok(a) if a.port() != 0 && !s.contains('%') => Ok(()),
        _ => Err(format!(
            "Use an address and port such as {DEFAULT_LISTEN} for the broker"
        )),
    }
}

/// How `kls-broker` keeps running.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrokerRun {
    #[default]
    Service,
    Foreground,
    JoinOnly,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrokerOptions {
    pub listen: String,
    /// Take over a data directory joined to another Keleustes. A decision
    /// for one launch, never stored.
    #[serde(skip)]
    pub replace: bool,
    /// Empty: the broker's own. Only for a remote host.
    #[serde(skip)]
    pub data: String,
    #[serde(skip)]
    pub run: BrokerRun,
}

impl Default for BrokerOptions {
    fn default() -> Self {
        Self {
            listen: DEFAULT_LISTEN.into(),
            replace: false,
            data: String::new(),
            run: BrokerRun::Service,
        }
    }
}

impl BrokerOptions {
    pub fn validate(&self) -> Result<(), String> {
        if self.run != BrokerRun::JoinOnly {
            check_listen(&self.listen)?;
        }
        if self.data.is_empty() {
            return Ok(());
        }
        check_path(&self.data, false)?;
        // `kls_broker::service::plain_path`.
        let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+@~".contains(c);
        if self.run == BrokerRun::Service && !self.data.chars().all(plain) {
            return Err(
                "A service's data directory may hold only letters, digits and / . _ - + @".into(),
            );
        }
        Ok(())
    }

    /// `--data`, which goes before the verb.
    fn global(&self) -> Vec<String> {
        if self.data.is_empty() {
            Vec::new()
        } else {
            vec!["--data".into(), self.data.clone()]
        }
    }

    /// `join` and its flags; the token goes to stdin.
    pub fn join_args(&self) -> Vec<String> {
        let mut a = self.global();
        a.push("join".into());
        if self.replace {
            a.push("--replace".into());
        }
        a
    }

    /// What keeps it running, None when it only joins.
    pub fn run_args(&self) -> Option<Vec<String>> {
        let mut a = self.global();
        match self.run {
            BrokerRun::Service => a.extend(["service".into(), "install".into()]),
            BrokerRun::Foreground => a.push("run".into()),
            BrokerRun::JoinOnly => return None,
        }
        if self.listen != DEFAULT_LISTEN {
            a.extend(["--listen".into(), self.listen.clone()]);
        }
        Some(a)
    }
}

/// How a remote host gets the binaries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Install {
    #[default]
    Script,
    Brew,
    /// Windows; the command is for PowerShell.
    Scoop,
    /// Already there, on PATH.
    Present,
}

/// How belai serves Keleustes after it joined.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BelaiRun {
    /// `belai rc --detach`
    #[default]
    Detached,
    /// `belai rc`
    Foreground,
    /// `belai connect serve`: the link, with no sessions.
    Link,
    JoinOnly,
}

impl BelaiRun {
    /// `belai rc` runs, so its options apply.
    pub fn rc(self) -> bool {
        matches!(self, BelaiRun::Detached | BelaiRun::Foreground)
    }
}

/// belai's `install.sh --variant` choices, its default first.
pub const VARIANTS: [&str; 4] = [
    "bert-guardrails",
    "bert-guardrails-jailbreak",
    "no-classifier",
    "vanilla",
];

/// Everything the command for another host depends on but the tokens.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteOptions {
    pub belai: bool,
    pub broker: bool,
    pub install: Install,
    pub install_dir: String,
    /// Empty: the latest release.
    pub belai_version: String,
    pub broker_version: String,
    pub variant: String,
    pub require_signature: bool,
    pub require_provenance: bool,
    pub run: BelaiRun,
    pub rc: RcOptions,
    pub broker_opts: BrokerOptions,
    /// The host was a node before: its `belai rc` may still run, with a link
    /// that ended for good when it was revoked.
    pub rejoin: bool,
}

impl Default for RemoteOptions {
    fn default() -> Self {
        Self {
            belai: true,
            broker: true,
            install: Install::Script,
            install_dir: "~/.local/bin".into(),
            belai_version: String::new(),
            broker_version: String::new(),
            variant: VARIANTS[0].into(),
            require_signature: false,
            require_provenance: false,
            run: BelaiRun::Detached,
            rc: RcOptions {
                dirs: vec![WORKSPACE.into()],
                ..Default::default()
            },
            broker_opts: BrokerOptions::default(),
            rejoin: false,
        }
    }
}

impl RemoteOptions {
    /// The broker has no Windows build.
    pub fn with_broker(&self) -> bool {
        self.broker && self.install != Install::Scoop
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.belai && !self.with_broker() {
            return Err("Choose belai, the model broker or both".into());
        }
        if self.install == Install::Script {
            check_path(&self.install_dir, false)?;
            for (on, v) in [
                (self.belai, &self.belai_version),
                (self.with_broker(), &self.broker_version),
            ] {
                let ok = |c: char| c.is_ascii_alphanumeric() || ".-+".contains(c);
                if on && !v.is_empty() && !(v.starts_with('v') && v.chars().all(ok)) {
                    return Err(format!("{v} is not a version such as v0.4.0"));
                }
            }
        }
        if self.belai && self.run.rc() {
            self.rc.validate(self.install == Install::Scoop)?;
        }
        if self.with_broker() {
            self.broker_opts.validate()?;
        }
        let holds = self.belai && matches!(self.run, BelaiRun::Foreground | BelaiRun::Link);
        if holds && self.with_broker() && self.broker_opts.run == BrokerRun::Foreground {
            return Err("Only one of belai and the broker can run in the foreground".into());
        }
        Ok(())
    }
}

/// The minted tokens. An absent one shows as [`PLACEHOLDER`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Tokens<'a> {
    pub belai: Option<&'a str>,
    pub broker: Option<&'a str>,
}

/// The command that installs, joins and starts the chosen programs on
/// another host: POSIX shell, or PowerShell for a Scoop install.
pub fn remote_command(o: &RemoteOptions, t: Tokens<'_>) -> String {
    let windows = o.install == Install::Scoop;
    let q = if windows { ps_quote } else { sh_quote };
    let line = |words: &[&str], args: &[String]| -> String {
        words
            .iter()
            .map(|w| w.to_string())
            .chain(args.iter().map(|a| q(a)))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let broker = o.with_broker();
    // The installer's directory may not be on PATH yet.
    let bin = |name: &str| match o.install {
        Install::Script => q(&format!("{}/{name}", o.install_dir.trim_end_matches('/'))),
        _ => name.to_string(),
    };
    let (belai, kls) = (bin("belai"), bin("kls-broker"));
    let mut steps: Vec<String> = Vec::new();
    match o.install {
        Install::Script => {
            let script = |url: &str, args: &[String]| {
                line(&["curl", "-fsSL", url, "|", "sh", "-s", "--"], args)
            };
            let version = |v: &str| -> Vec<String> {
                let mut a = vec!["--install-dir".to_string(), o.install_dir.clone()];
                if !v.is_empty() {
                    a.extend(["--version".into(), v.into()]);
                }
                a
            };
            if o.belai {
                let mut a = version(&o.belai_version);
                if o.variant != VARIANTS[0] {
                    a.extend(["--variant".into(), o.variant.clone()]);
                }
                steps.push(script(BELAI_INSTALLER, &a));
            }
            if broker {
                let mut a = vec!["--broker".to_string()];
                a.extend(version(&o.broker_version));
                if o.require_signature {
                    a.push("--require-signature".into());
                }
                if o.require_provenance {
                    a.push("--require-provenance".into());
                }
                steps.push(script(BROKER_INSTALLER, &a));
            }
        }
        Install::Brew => {
            let mut s = "brew install".to_string();
            if o.belai {
                s.push_str(" vulnesis/tap/belai");
            }
            // The keleustes formula carries kls-broker.
            if broker {
                s.push_str(" vulnesis/tap/keleustes");
            }
            steps.push(s);
        }
        Install::Scoop => {
            steps.push(format!(
                "scoop bucket add vulnesis {}",
                super::bootstrap::SCOOP_BUCKET
            ));
            steps.push("scoop install vulnesis/belai".into());
        }
        Install::Present => {}
    }
    // What holds the terminal goes last.
    let mut last = None;
    if o.belai {
        // Any other directory is the person's own, and a typo in it should show.
        if o.run.rc() && o.rc.dirs.iter().any(|d| d == WORKSPACE) {
            let dir = q(WORKSPACE);
            steps.push(if windows {
                format!("New-Item -ItemType Directory -Force {dir} | Out-Null")
            } else {
                format!("mkdir -p {dir}")
            });
        }
        steps.push(line(
            &[&belai, "connect"],
            &[t.belai.unwrap_or(PLACEHOLDER).to_string()],
        ));
        if o.rejoin && o.run.rc() {
            let stop = line(&[&belai, "rc", "--stop"], &[]);
            steps.push(if windows {
                stop
            } else {
                format!("{{ {stop} || true; }}")
            });
        }
        match o.run {
            BelaiRun::Detached => steps.push(line(&[&belai, "rc", "--detach"], &o.rc.args())),
            BelaiRun::Foreground => last = Some(line(&[&belai, "rc"], &o.rc.args())),
            BelaiRun::Link => last = Some(line(&[&belai, "connect", "serve"], &[])),
            BelaiRun::JoinOnly => {}
        }
    }
    if broker {
        // printf is built into the shell, so the token is in no argv.
        steps.push(format!(
            "printf %s {} | {}",
            q(t.broker.unwrap_or(PLACEHOLDER)),
            line(&[&kls], &o.broker_opts.join_args())
        ));
        if let Some(a) = o.broker_opts.run_args() {
            let s = line(&[&kls], &a);
            if o.broker_opts.run == BrokerRun::Foreground {
                last = Some(s);
            } else {
                steps.push(s);
            }
        }
    }
    steps.extend(last);
    // Windows PowerShell 5 has no `&&`.
    steps.join(if windows { "\n" } else { " &&\n" })
}

/// One POSIX shell word. A leading `~/` still means the home directory.
pub fn sh_quote(s: &str) -> String {
    if s == "~" {
        return "\"$HOME\"".into();
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return match rest {
            "" => "\"$HOME\"/".into(),
            _ => format!("\"$HOME\"/{}", sh_quote_raw(rest)),
        };
    }
    sh_quote_raw(s)
}

fn sh_quote_raw(s: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
    if !s.is_empty() && s.chars().all(plain) {
        s.into()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// One PowerShell argument. A leading `~/` still means the home directory.
fn ps_quote(s: &str) -> String {
    if s == "~" {
        return "$HOME".into();
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return format!("(Join-Path $HOME {})", ps_quote_raw(rest));
    }
    ps_quote_raw(s)
}

fn ps_quote_raw(s: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_+=:./\\-".contains(c);
    if !s.is_empty() && s.chars().all(plain) {
        return s.into();
    }
    let mut out = String::from("'");
    for c in s.chars() {
        // PowerShell ends a string at a curly quote too.
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> RcOptions {
        RcOptions {
            dirs: vec!["/src/a".into(), "~/b c".into()],
            max: Some(5),
            max_workers: Some(6),
            reserved_workers: Some(2),
            idle_minutes: Some(45),
            no_clone: true,
            manage: Manage::Provision,
            shell: true,
            web_controls: true,
            web_guardrails_off: true,
            web_project_settings: true,
            web_shell: true,
            private_cidrs: vec!["10.1.0.0/16".into()],
        }
    }

    #[test]
    fn defaults_are_belais_and_give_no_flags() {
        assert!(RcOptions::default().args().is_empty());
        assert_eq!(
            RcOptions::this_host().args(),
            ["--keleustes-manage", "provision"]
        );
        let old: RcOptions = serde_json::from_str(r#"{"max":4,"gone":1}"#).unwrap();
        assert_eq!(old.args(), ["--max", "4"], "a stored form may be older");
    }

    #[test]
    fn every_option_reaches_the_command_line() {
        assert_eq!(
            all().args().join(" "),
            "--dir /src/a --dir ~/b c --max 5 --max-workers 6 --factory-reserved-workers 2 \
             --idle 45m --keleustes-manage provision --allow-private-cidr 10.1.0.0/16 \
             --keleustes-shell --no-clone --web-controls --web-allow-guardrails-off \
             --web-project-settings --web-shell"
        );
        assert_eq!(all().validate(false), Ok(()));
    }

    #[test]
    fn a_switch_needs_its_parent() {
        let o = RcOptions {
            manage: Manage::Config,
            web_controls: false,
            ..all()
        };
        let a = o.args();
        assert!(!a.contains(&"--keleustes-shell".to_string()));
        assert!(!a.contains(&"--web-allow-guardrails-off".to_string()));
    }

    #[test]
    fn only_private_ranges_without_host_bits() {
        for ok in [
            "10.0.0.0/8",
            "172.16.0.0/12",
            "192.168.4.0/24",
            "100.64.0.0/10",
            "fd00::/8",
            "10.1.2.3/32",
        ] {
            assert_eq!(check_cidr(ok), Ok(()), "{ok}");
        }
        for bad in [
            "",
            "10.0.0.0",
            "10.0.0.1/8",
            "8.8.8.0/24",
            "127.0.0.0/8",
            "169.254.0.0/16",
            "0.0.0.0/0",
            "::/0",
            "fe80::/10",
            "10.0.0.0/33",
            "10.0.0.0/+8",
            "a00::/8",
        ] {
            assert!(check_cidr(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_local_launch_needs_real_directories() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("src")).unwrap();
        let with = |dir: &str| RcOptions {
            dirs: vec![dir.into()],
            ..Default::default()
        };
        assert_eq!(
            with("~/src").resolved(Some(d.path())).unwrap().dirs,
            [d.path().join("src").to_string_lossy()]
        );
        assert!(with("~/none").resolved(Some(d.path())).is_err());
        assert!(with("~/src").resolved(None).is_err());
        assert!(with("src").resolved(Some(d.path())).is_err());
    }

    #[test]
    fn the_default_command_installs_joins_and_starts_both() {
        let t = Tokens {
            belai: Some("kls1.aa"),
            broker: Some("kls1.bb"),
        };
        assert_eq!(
            remote_command(&RemoteOptions::default(), t),
            "curl -fsSL https://raw.githubusercontent.com/Vulnesis/belai/main/install.sh | sh -s -- --install-dir \"$HOME\"/.local/bin &&\n\
             curl -fsSL https://raw.githubusercontent.com/Vulnesis/keleustes/main/install.sh | sh -s -- --broker --install-dir \"$HOME\"/.local/bin &&\n\
             mkdir -p \"$HOME\"/keleustes-work &&\n\
             \"$HOME\"/.local/bin/belai connect kls1.aa &&\n\
             \"$HOME\"/.local/bin/belai rc --detach --dir \"$HOME\"/keleustes-work &&\n\
             printf %s kls1.bb | \"$HOME\"/.local/bin/kls-broker join &&\n\
             \"$HOME\"/.local/bin/kls-broker service install"
        );
        let c = remote_command(&RemoteOptions::default(), Tokens::default());
        assert!(c.contains("connect '<token>'"), "{c}");
    }

    #[test]
    fn install_run_and_broker_choices_change_the_command() {
        let t = Tokens::default();
        let mut o = RemoteOptions {
            install: Install::Brew,
            run: BelaiRun::Foreground,
            ..Default::default()
        };
        o.broker_opts = BrokerOptions {
            listen: "0.0.0.0:9000".into(),
            replace: true,
            data: "~/broker".into(),
            run: BrokerRun::Service,
        };
        let c = remote_command(&o, t);
        assert!(c.starts_with("brew install vulnesis/tap/belai vulnesis/tap/keleustes &&\n"));
        assert!(c.contains("kls-broker --data \"$HOME\"/broker join --replace &&"));
        assert!(c.contains(
            "kls-broker --data \"$HOME\"/broker service install --listen 0.0.0.0:9000 &&"
        ));
        assert!(
            c.ends_with("\nbelai rc --dir \"$HOME\"/keleustes-work"),
            "the foreground one is last: {c}"
        );
        let mut own = o.clone();
        own.rc.dirs = vec!["~/src".into()];
        assert!(!remote_command(&own, t).contains("mkdir"));
        assert_eq!(o.validate(), Ok(()));
        o.broker_opts.run = BrokerRun::Foreground;
        assert!(o.validate().is_err(), "two cannot hold one terminal");

        let o = RemoteOptions {
            belai_version: "v0.4.0".into(),
            broker_version: "v0.3.1".into(),
            variant: "vanilla".into(),
            require_signature: true,
            require_provenance: true,
            run: BelaiRun::Link,
            ..Default::default()
        };
        let c = remote_command(&o, t);
        assert!(c.contains("--version v0.4.0 --variant vanilla &&"));
        assert!(c.contains("--version v0.3.1 --require-signature --require-provenance &&"));
        assert!(c.ends_with("belai connect serve"));

        let o = RemoteOptions {
            install: Install::Scoop,
            rc: RcOptions {
                dirs: vec![r"C:\a b".into(), "~/x".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(o.validate(), Ok(()));
        let c = remote_command(&o, t);
        assert!(!c.contains("kls-broker") && !c.contains("&&"), "{c}");
        assert!(
            c.ends_with(r"belai rc --detach --dir 'C:\a b' --dir (Join-Path $HOME x)"),
            "{c}"
        );
        assert_eq!(ps_quote("it\u{2019}s"), "'it\u{2019}\u{2019}s'");
    }

    #[test]
    fn what_cannot_work_is_refused() {
        let ok = RemoteOptions::default();
        assert_eq!(ok.validate(), Ok(()));
        let no = |f: fn(&mut RemoteOptions)| {
            let mut o = RemoteOptions::default();
            f(&mut o);
            o.validate().is_err()
        };
        assert!(no(|o| (o.belai, o.broker) = (false, false)));
        assert!(no(|o| (o.belai, o.install) = (false, Install::Scoop)));
        assert!(no(|o| o.install_dir = "bin".into()));
        assert!(no(|o| o.belai_version = "v1; reboot".into()));
        assert!(no(|o| o.rc.dirs = vec!["/a\nb".into()]));
        assert!(no(|o| o.broker_opts.listen = "localhost".into()));
        assert!(no(|o| o.broker_opts.data = "/a b".into()));
    }

    /// The real shell reads the command back into the argv it was built from.
    #[cfg(unix)]
    #[test]
    fn a_shell_reads_back_every_value_unchanged() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("ho me");
        std::fs::create_dir(&home).unwrap();
        let log = d.path().join("log");
        for bin in ["belai", "kls-broker"] {
            let p = d.path().join(bin);
            crate::testing::script(
                &p,
                &format!(
                    "#!/bin/sh\nfor a in {bin} \"$@\"; do printf '[%s]' \"$a\"; done >> \"$LOG\"\n\
                     case \"$*\" in *join*) printf ' <' >> \"$LOG\"; cat >> \"$LOG\";; esac\necho >> \"$LOG\"\n"
                ),
            );
        }
        let nasty = [
            "/a b",
            "/it's",
            "/$(touch pwned)`id`",
            "/\"q\" && false; #",
            "/*",
        ];
        let o = RemoteOptions {
            install: Install::Present,
            rc: RcOptions {
                dirs: nasty
                    .iter()
                    .map(|s| s.to_string())
                    .chain(["~/w $x".into()])
                    .collect(),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(o.validate(), Ok(()));
        let t = Tokens {
            belai: Some("kls1.aa"),
            broker: Some("kls1.bb"),
        };
        let st = std::process::Command::new("sh")
            .args(["-c", &remote_command(&o, t)])
            .current_dir(d.path())
            .env("HOME", &home)
            .env("LOG", &log)
            .env("PATH", format!("{}:/usr/bin:/bin", d.path().display()))
            .status()
            .unwrap();
        assert!(st.success());
        let dirs: String = nasty
            .iter()
            .map(|n| format!("[--dir][{n}]"))
            .chain([format!("[--dir][{}/w $x]", home.display())])
            .collect();
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            format!(
                "[belai][connect][kls1.aa]\n[belai][rc][--detach]{dirs}\n\
                 [kls-broker][join] <kls1.bb\n[kls-broker][service][install]\n"
            )
        );
        assert!(!d.path().join("pwned").exists());
    }

    #[test]
    fn a_relaunch_becomes_the_next_starts_flags() {
        let mut o = RcOptions {
            dirs: vec!["/w".into()],
            max: Some(4),
            ..RcOptions::this_host()
        };
        let p: std::collections::BTreeMap<String, String> = [
            ("force_after_s", "300"),
            ("web_controls", "true"),
            ("web_shell", "true"),
            ("max", "8"),
            ("idle_s", "90"),
            ("persist", "true"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        assert!(o.apply_relaunch(&p));
        assert!(o.web_controls && o.web_shell);
        assert_eq!((o.max, o.idle_minutes), (Some(8), Some(2)));
        assert_eq!(o.dirs, ["/w"], "what the relaunch did not name stays");
        let args = o.args().join(" ");
        assert!(
            args.contains("--max 8") && args.contains("--web-shell"),
            "{args}"
        );
        assert!(!o.apply_relaunch(&p), "a second time changes nothing");
        let off = [("web_shell".to_string(), "false".to_string())].into();
        assert!(o.apply_relaunch(&off));
        assert!(!o.web_shell);
    }

    #[test]
    fn a_rejoin_stops_the_rc_that_lost_its_link() {
        let mut o = RemoteOptions {
            broker: false,
            install: Install::Present,
            rejoin: true,
            rc: RcOptions::default(),
            ..Default::default()
        };
        let t = Tokens {
            belai: Some("kls1.a"),
            broker: None,
        };
        assert_eq!(
            remote_command(&o, t),
            "belai connect kls1.a &&\n{ belai rc --stop || true; } &&\nbelai rc --detach"
        );
        o.run = BelaiRun::JoinOnly;
        assert_eq!(remote_command(&o, t), "belai connect kls1.a");
    }
}
