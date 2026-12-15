//! The harnesses Keleustes runs itself: how each is found, checked and
//! started. The argv comes only from here; what a person chooses fills fixed
//! places in it, and every prompt goes in on stdin.

use crate::env;
use crate::launch::{self, Launch, numbers};
use kls_store::{HarnessCaveat, HarnessInfo, now_ms};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Claude,
    Codex,
    Pi,
}

pub struct Profile {
    pub kind: Kind,
    pub id: &'static str,
    pub name: &'static str,
    bin: &'static str,
    /// The oldest version whose output this reads.
    min: [u32; 3],
    modes: &'static [(&'static str, &'static [&'static str])],
    caveats: &'static [(&'static str, &'static str)],
}

pub const PROFILES: &[Profile] = &[
    Profile {
        kind: Kind::Claude,
        id: "claude-code",
        name: "Claude Code",
        bin: "claude",
        min: [2, 1, 330],
        modes: &[
            ("default", &[]),
            ("ask", &["--permission-mode", "manual"]),
            ("plan", &["--permission-mode", "plan"]),
            ("accept_edits", &["--permission-mode", "acceptEdits"]),
        ],
        caveats: &[],
    },
    Profile {
        kind: Kind::Codex,
        id: "codex",
        name: "Codex",
        bin: "codex",
        min: [0, 164, 0],
        modes: &[
            ("default", &[]),
            ("read_only", &["-s", "read-only"]),
            ("workspace_write", &["-s", "workspace-write"]),
        ],
        caveats: &[(
            "never_asks",
            "It cannot ask you here: what its sandbox does not allow fails",
        )],
    },
    Profile {
        kind: Kind::Pi,
        id: "pi",
        name: "pi",
        bin: "pi",
        min: [1, 0, 3],
        modes: &[
            ("default", &[]),
            ("read_only", &["--no-mcp", "--tools", "read,grep,find,ls"]),
        ],
        caveats: &[(
            "no_permissions",
            "It has no permission rules: it runs any command without asking",
        )],
    },
];

pub fn by_id(id: &str) -> Option<&'static Profile> {
    PROFILES.iter().find(|p| p.id == id)
}

/// One turn of a session.
#[derive(Clone, Debug, Default)]
pub struct Turn<'a> {
    pub mode: &'a str,
    pub model: &'a str,
    /// The harness's own session id; empty for a Codex session not yet begun.
    pub native: &'a str,
    /// The native session exists already.
    pub resume: bool,
    /// The person has told the harness it may trust the folder.
    pub trusted: bool,
    /// The arguments its chosen options add (`harness::options`).
    pub extra: &'a [String],
}

impl Profile {
    /// The arguments of one turn, or why it cannot be started.
    pub fn args(&self, t: &Turn) -> Result<Vec<String>, String> {
        let mode = if t.mode.is_empty() { "default" } else { t.mode };
        let Some((_, flags)) = self.modes.iter().find(|(m, _)| *m == mode) else {
            return Err(format!("{} has no mode {mode}", self.name));
        };
        if !t.model.is_empty() && !kls_core::harness::model_shape(t.model) {
            return Err("the model is not a model id".into());
        }
        let shape = |c: char| c.is_ascii_alphanumeric() || c == '-';
        if t.native.starts_with('-') || !t.native.chars().all(shape) {
            return Err("the native session id is not one".into());
        }
        let fixed: &[&str] = match self.kind {
            Kind::Claude => &[
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--permission-prompt-tool",
                "stdio",
            ],
            // The offered folders are the gate, not whether it is a repository.
            Kind::Codex => &["exec", "--json", "--skip-git-repo-check"],
            Kind::Pi => &["--mode", "json", "-p"],
        };
        let mut a: Vec<&str> = fixed.to_vec();
        a.extend(*flags);
        if !t.model.is_empty() {
            a.extend(["--model", t.model]);
        }
        a.extend(t.extra.iter().map(String::as_str));
        match self.kind {
            Kind::Claude => {
                if !t.trusted {
                    // This mode skips the trust question, so a repository's
                    // own hooks and settings would run unasked.
                    a.extend(["--setting-sources", "user"]);
                }
                a.extend([if t.resume { "--resume" } else { "--session-id" }, t.native]);
            }
            Kind::Codex => {
                if t.resume {
                    a.extend(["resume", t.native]);
                }
                a.push("-");
            }
            Kind::Pi => a.extend(["--session-id", t.native]),
        }
        Ok(a.into_iter().map(Into::into).collect())
    }

    /// Whether the person has trusted `cwd` in the harness itself. Codex and
    /// pi look this up themselves when they cannot ask.
    pub fn trusts(&self, home: &Path, cwd: &Path) -> bool {
        if self.kind != Kind::Claude {
            return true;
        }
        let dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
        let file = dir
            .unwrap_or_else(|| home.to_path_buf())
            .join(".claude.json");
        let Ok(raw) = std::fs::read(file) else {
            return false;
        };
        let v: serde_json::Value = serde_json::from_slice(&raw).unwrap_or_default();
        cwd.ancestors()
            .filter_map(Path::to_str)
            .any(|d| v["projects"][d]["hasTrustDialogAccepted"] == true)
    }

    /// Whether it can ask, and wait for the answer, in this mode.
    pub fn answers(&self) -> bool {
        self.kind == Kind::Claude
    }

    async fn signed_in(&self, bin: &Path, home: &Path) -> bool {
        match self.kind {
            Kind::Claude => {
                let out = ask(bin, &["auth", "status"]).await;
                let v: serde_json::Value = out
                    .and_then(|(_, s)| serde_json::from_str(&s).ok())
                    .unwrap_or_default();
                v["loggedIn"] == true
            }
            Kind::Codex => ask(bin, &["login", "status"]).await.is_some_and(|o| o.0),
            Kind::Pi => {
                let dir = std::env::var_os("PI_CODING_AGENT_DIR").map(PathBuf::from);
                let dir = dir.unwrap_or_else(|| home.join(".pi/agent"));
                let raw = std::fs::read(dir.join("settings.json")).unwrap_or_default();
                let v: serde_json::Value = serde_json::from_slice(&raw).unwrap_or_default();
                let Some(provider) = v["defaultProvider"].as_str() else {
                    return false;
                };
                // pi says whether it has a sign-in for it, not which.
                let args = ["auth", "check", "--provider", provider, "--no-refresh"];
                ask(bin, &args).await.is_some_and(|o| o.0)
            }
        }
    }

    async fn look(&'static self, home: &Path) -> Option<Found> {
        let path = kls_scan::which::which(self.bin)?;
        let said = ask(&path, &["--version"]).await;
        let version = said
            .as_ref()
            .map(|(_, s)| kls_scan::exec::version_in(s))
            .unwrap_or_default();
        let (mut state, mut detail) = ("launch", String::new());
        let mut logged_in = false;
        if !said.is_some_and(|s| s.0) || version.is_empty() {
            (state, detail) = ("broken", format!("{} --version did not answer", self.bin));
        } else if numbers(&version) < self.min {
            let [a, b, c] = self.min;
            detail = format!("{version} is too old; Keleustes needs {a}.{b}.{c}");
            state = "too old";
        } else {
            logged_in = self.signed_in(&path, home).await;
            if !logged_in {
                detail = format!(
                    "{} has no sign-in of its own: sign in with it in a terminal. A key in \
                     your shell's environment is not passed on",
                    self.name
                );
                state = "signed out";
            }
        }
        Some(Found {
            profile: Some(self),
            launch: None,
            info: HarnessInfo {
                id: self.id.into(),
                name: self.name.into(),
                version,
                state: state.into(),
                detail,
                resume: true,
                logged_in,
                modes: self.modes.iter().map(|(m, _)| (*m).into()).collect(),
                transcript: JSON.into(),
                runs: vec![JSON.into()],
                path: path.display().to_string(),
                probed_at_ms: now_ms(),
                kill: true,
                asks: self.answers(),
                named: self.kind != Kind::Codex,
                caveats: self
                    .caveats
                    .iter()
                    .map(|(code, note)| HarnessCaveat {
                        code: (*code).into(),
                        note: (*note).into(),
                    })
                    .collect(),
                ..Default::default()
            },
            path,
            pre: Vec::new(),
        })
    }
}

/// The two ways a harness runs: `HarnessInfo::runs`, the setting and the
/// choice of one session.
pub const JSON: &str = "json";
pub const TERMINAL: &str = "terminal";

#[derive(Clone)]
pub struct Found {
    /// Set when it can run in its JSON mode.
    pub profile: Option<&'static Profile>,
    /// Set when it can run in a terminal.
    pub launch: Option<&'static Launch>,
    pub path: PathBuf,
    /// Arguments before the profile's own. Only the tests have any: they run
    /// a script through `sh`.
    pub pre: Vec<String>,
    pub info: HarnessInfo,
}

impl Found {
    /// Adds what a terminal brings to what is known of it.
    fn in_terminal(mut self, l: &'static Launch) -> Self {
        self.launch = Some(l);
        let i = &mut self.info;
        i.runs.push(TERMINAL.into());
        i.allow_keys = l.keys.allow.clone();
        i.asks |= !l.dialogs.is_empty();
        i.resume |= l.resumes();
        for m in l.modes.keys() {
            if !i.modes.contains(m) {
                i.modes.push(m.clone());
            }
        }
        self
    }

    /// The flags of `mode` in a terminal. A mode only the JSON runs name
    /// has the same flags there.
    pub fn flags(&self, mode: &str) -> Result<Vec<String>, String> {
        let mode = if mode.is_empty() { "default" } else { mode };
        if let Some(f) = self.launch.and_then(|l| l.modes.get(mode)) {
            return Ok(f.clone());
        }
        let own = self.profile.into_iter().flat_map(|p| p.modes);
        match own.into_iter().find(|(m, _)| *m == mode) {
            Some((_, f)) => Ok(f.iter().map(|f| (*f).into()).collect()),
            None if mode == "default" => Ok(Vec::new()),
            None => Err(format!("{} has no mode {mode}", self.info.name)),
        }
    }
}

/// A harness that runs in a terminal only.
async fn look(l: &'static Launch) -> Option<Found> {
    let path = l.bins.iter().find_map(|b| kls_scan::which::which(b))?;
    let args: Vec<&str> = l.version_args.iter().map(String::as_str).collect();
    let args = if args.is_empty() {
        vec!["--version"]
    } else {
        args
    };
    let said = ask(&path, &args).await;
    let version = said.map(|(_, s)| kls_scan::exec::version_in(&s));
    let version = version.unwrap_or_default();
    let mut fit = l.takes(&version);
    if fit.is_ok()
        && let Some(args) = l.help()
    {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let help = ask(&path, &args).await.unwrap_or_default().1;
        fit = l.named_in(&help);
    }
    let name = kls_scan::harness::by_id(&l.id).map_or(l.id.as_str(), |h| h.name.as_str());
    let found = Found {
        profile: None,
        launch: None,
        info: HarnessInfo {
            id: l.id.clone(),
            name: name.into(),
            version,
            state: if fit.is_ok() { "launch" } else { "unverified" }.into(),
            detail: fit.err().unwrap_or_default(),
            modes: vec!["default".into()],
            transcript: "screen".into(),
            path: path.display().to_string(),
            probed_at_ms: now_ms(),
            kill: true,
            caveats: vec![HarnessCaveat {
                code: "sign_in_unknown".into(),
                note: "Keleustes cannot tell whether it is signed in: the Screen tab shows it"
                    .into(),
            }],
            ..Default::default()
        },
        path,
        pre: Vec::new(),
    };
    Some(found.in_terminal(l))
}

/// The harnesses installed here, and whether each can be started.
pub async fn find(home: &Path) -> Vec<Found> {
    let mut out = Vec::new();
    for p in PROFILES {
        let Some(f) = p.look(home).await else {
            continue;
        };
        let l = launch::by_id(p.id).filter(|l| l.takes(&f.info.version).is_ok());
        out.push(match l {
            Some(l) => f.in_terminal(l),
            None => f,
        });
    }
    let others = launch::all().iter().filter(|l| l.runs());
    let others = others.filter(|l| by_id(&l.id).is_none());
    let mut looks: tokio::task::JoinSet<_> = others.map(look).collect();
    let mut more = Vec::new();
    while let Some(f) = looks.join_next().await {
        more.extend(f.ok().flatten());
    }
    more.sort_by(|a, b| a.info.name.cmp(&b.info.name));
    out.extend(more);
    out
}

async fn ask(bin: &Path, args: &[&str]) -> Option<(bool, String)> {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args)
        .env_clear()
        .envs(env::clean())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(10), cmd.output());
    let out = out.await.ok()?.ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    Some((out.status.success(), text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(id: &str, t: Turn) -> String {
        by_id(id).unwrap().args(&t).unwrap().join(" ")
    }

    #[test]
    fn each_harness_starts_and_goes_on() {
        let t = |mode, native, resume| Turn {
            mode,
            native,
            resume,
            trusted: true,
            ..Default::default()
        };
        let c = "-p --input-format stream-json --output-format stream-json --verbose \
                 --permission-prompt-tool stdio";
        assert_eq!(
            args("claude-code", t("", "a-1", false)),
            format!("{c} --session-id a-1")
        );
        assert_eq!(
            args("claude-code", t("plan", "a-1", true)),
            format!("{c} --permission-mode plan --resume a-1")
        );
        assert_eq!(
            args("codex", t("read_only", "", false)),
            "exec --json --skip-git-repo-check -s read-only -"
        );
        assert_eq!(
            args("codex", t("", "b-2", true)),
            "exec --json --skip-git-repo-check resume b-2 -"
        );
        assert_eq!(
            args("pi", t("", "c-3", true)),
            "--mode json -p --session-id c-3"
        );
    }

    #[test]
    fn an_untrusted_folder_brings_no_settings_of_its_own() {
        let t = Turn {
            native: "a-1",
            ..Default::default()
        };
        assert!(args("claude-code", t).contains("--setting-sources user"));
        let home = tempfile::tempdir().unwrap();
        let repo = home.path().join("src/repo");
        let p = by_id("claude-code").unwrap();
        assert!(!p.trusts(home.path(), &repo));
        let src = home.path().join("src");
        let v = serde_json::json!({"projects": {src.to_str().unwrap(): {"hasTrustDialogAccepted": true}}});
        std::fs::write(home.path().join(".claude.json"), v.to_string()).unwrap();
        assert!(p.trusts(home.path(), &repo), "a trusted parent counts");
        assert!(!p.trusts(home.path(), Path::new("/elsewhere")));
    }

    #[test]
    fn nothing_chosen_becomes_a_flag() {
        for p in PROFILES {
            let bad = |t: Turn| assert!(p.args(&t).is_err(), "{} {t:?}", p.id);
            bad(Turn {
                model: "--yolo",
                ..Default::default()
            });
            bad(Turn {
                native: "--yolo",
                ..Default::default()
            });
            bad(Turn {
                mode: "bypass",
                ..Default::default()
            });
            for (mode, _) in p.modes {
                let t = Turn {
                    mode,
                    native: "x",
                    ..Default::default()
                };
                let a = p.args(&t).unwrap().join(" ");
                for never in ["bypass", "dangerously", "danger-full", "yolo", "dontAsk"] {
                    assert!(!a.contains(never), "{a}");
                }
            }
        }
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(numbers("2.1.346") >= [2, 1, 330]);
        assert!(numbers("0.99.0") < [0, 164, 0]);
        assert_eq!(numbers("v1.8"), [1, 8, 0]);
    }
}
