//! Bootstrap planning and the run, on a fake machine.

use super::*;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use std::collections::HashMap;
use std::sync::Mutex as StdMutex;

const SERVER: &str = "srv-1";

#[derive(Default)]
struct State {
    which: HashMap<String, PathBuf>,
    files: HashMap<PathBuf, String>,
    /// path → --version output.
    versions: HashMap<PathBuf, String>,
    urls: HashMap<String, Vec<u8>>,
    runs: Vec<Vec<String>>,
    installed: Vec<PathBuf>,
    rc_live: bool,
    scoop_buckets: String,
    connect_fails: bool,
    rc_fails: bool,
    /// belai trusts nothing here yet.
    no_projects: bool,
    /// Where brew links what it installs when PATH does not name it.
    brew_bin: Option<PathBuf>,
    made: Vec<PathBuf>,
}

struct Fake {
    env: Env,
    st: StdMutex<State>,
}

impl Fake {
    fn new(env: Env) -> Self {
        Self {
            env,
            st: StdMutex::default(),
        }
    }
    fn with(self, f: impl FnOnce(&mut State)) -> Self {
        f(&mut self.st.lock().unwrap());
        self
    }
    fn runs(&self) -> Vec<String> {
        self.st
            .lock()
            .unwrap()
            .runs
            .iter()
            .map(|a| a.join(" "))
            .collect()
    }
    fn profile_dir(&self) -> PathBuf {
        self.env.belai_home.clone().unwrap().join("factory")
    }
}

#[async_trait]
impl Sys for Fake {
    fn make_dir(&self, p: &Path) -> Result<()> {
        self.st.lock().unwrap().made.push(p.to_path_buf());
        Ok(())
    }
    fn env(&self) -> Env {
        self.env.clone()
    }
    fn which(&self, bin: &str) -> Option<PathBuf> {
        self.st.lock().unwrap().which.get(bin).cloned()
    }
    fn is_file(&self, p: &Path) -> bool {
        let st = self.st.lock().unwrap();
        st.installed.iter().any(|x| x == p) || st.versions.contains_key(p)
    }
    fn read(&self, p: &Path) -> Option<String> {
        self.st.lock().unwrap().files.get(p).cloned()
    }
    async fn run(&self, argv: &[String], _t: Duration) -> Result<Ran> {
        let mut st = self.st.lock().unwrap();
        st.runs.push(argv.to_vec());
        let args: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
        let ok = |out: &str| Ran {
            code: Some(0),
            out: out.into(),
        };
        Ok(match args.as_slice() {
            ["--version"] => match st.versions.get(Path::new(&argv[0])) {
                Some(v) => ok(v),
                None => Ran {
                    code: Some(1),
                    out: "no such file".into(),
                },
            },
            ["install", tools @ ..] => {
                for t in tools {
                    let bin = t.rsplit('/').next().unwrap().to_string();
                    let p = match &st.brew_bin {
                        Some(d) => d.join(bin),
                        None => {
                            let p = PathBuf::from(format!("/brew/bin/{bin}"));
                            st.which.insert(bin, p.clone());
                            p
                        }
                    };
                    st.versions.insert(p, "v0.1.0".into());
                }
                ok("installed")
            }
            ["bucket", "list"] => ok(&st.scoop_buckets.clone()),
            ["bucket", "add", ..] => ok(""),
            ["connect", token] => {
                assert!(token.starts_with("kls1."), "the minted token is passed");
                if st.connect_fails {
                    return Ok(Ran {
                        code: Some(1),
                        out: "connect: \x1b[31mserver unreachable\x1b[0m".into(),
                    });
                }
                let dir = self.profile_dir();
                st.files.insert(dir.join("active"), format!("{SERVER}\n"));
                st.files.insert(
                    dir.join(SERVER).join("profile.json"),
                    json!({"serverId": SERVER, "serverName": "here", "nodeId": "n9"}).to_string(),
                );
                ok("joined")
            }
            ["rc", "--status"] => Ran {
                code: Some(if st.rc_live { 0 } else { 1 }),
                out: String::new(),
            },
            ["rc", "--stop"] => {
                st.rc_live = false;
                ok("stopped belai rc (pid 42)")
            }
            ["rc", "--detach", ..] if st.rc_live => Ran {
                code: Some(1),
                out: "belai rc is already running".into(),
            },
            ["rc", "--detach", rest @ ..] if st.no_projects && !rest.contains(&"--dir") => Ran {
                code: Some(1),
                out: "  ✗ Directories  no directory to offer: nothing is trusted yet\n\
                      belai rc did not start"
                    .into(),
            },
            ["rc", "--detach", ..] if st.rc_fails => Ran {
                code: Some(2),
                out: "belai rc: refused".into(),
            },
            ["rc", "--detach", ..] => {
                st.rc_live = true;
                ok("started belai rc (pid 42)")
            }
            _ => Ran {
                code: Some(2),
                out: "unexpected".into(),
            },
        })
    }
    async fn fetch(&self, url: &str, _max: usize) -> Result<Option<Vec<u8>>> {
        Ok(self.st.lock().unwrap().urls.get(url).cloned())
    }
    fn install(&self, dest: &Path, _bytes: &[u8]) -> Result<()> {
        let mut st = self.st.lock().unwrap();
        st.installed.push(dest.to_path_buf());
        st.versions.insert(dest.to_path_buf(), "v0.0.3".into());
        Ok(())
    }
}

struct Minter(StdMutex<u32>);

#[async_trait]
impl JoinMinter for Minter {
    async fn mint_join(&self, _label: &str) -> Result<(String, String)> {
        *self.0.lock().unwrap() += 1;
        Ok(("tok-1".into(), "kls1.secret".into()))
    }
    async fn mint_broker_join(&self, _label: &str) -> Result<(String, String)> {
        unreachable!("belai never joins as a broker")
    }
}

fn linux() -> Env {
    Env {
        os: "linux".into(),
        arch: "x86_64".into(),
        exe: Some("/opt/keleustes/bin/keleustes".into()),
        home: Some("/home/u".into()),
        belai_home: Some("/home/u/.vulnetix/belai".into()),
        ..Default::default()
    }
}

fn found(path: &str, v: &str) -> Found {
    Found {
        path: Some(path.into()),
        raw: v.into(),
        version: Version::parse(v),
    }
}

#[test]
fn versions_follow_the_retired_line_rule() {
    let v = |s: &str| Version::parse(s).unwrap();
    assert!(v("0.175.2") < v("0.0.1"), "the retired line ranks below");
    assert!(v("0.100.0") < v("0.0.1"));
    assert!(v("0.99.0") > v("0.0.1"), "0.99 is the new line");
    assert!(v("0.0.1") < v("0.0.2"));
    assert!(v("0.1.0-rc.5") < v("0.1.0"));
    assert!(v("1.0.0") > v("0.9.9"));
    assert_eq!(Version::parse("dev"), None);
    assert_eq!(Version::parse("1.2"), None);
    assert_eq!(Version::parse("1.2.3.4"), None);
    assert_eq!(version_in(" $$\\ banner\nv0.0.1\n"), Some(v("0.0.1")));
    assert_eq!(version_in("belai (v0.2.0-rc.1)"), Some(v("0.2.0-rc.1")));
    assert_eq!(version_in("dev"), None);
}

#[test]
fn verdicts_never_replace_an_installed_binary() {
    assert_eq!(verdict(Tool::Belai, &Found::default()), Verdict::Missing);
    assert_eq!(
        verdict(Tool::Belai, &found("/b", "0.1.0")),
        Verdict::Current
    );
    assert_eq!(
        verdict(Tool::Belai, &found("/b", "0.0.1")),
        Verdict::Stale,
        "below MIN_BELAI"
    );
    assert_eq!(
        verdict(Tool::Belai, &found("/b", "0.175.2")),
        Verdict::Stale
    );
    assert_eq!(verdict(Tool::Belai, &found("/b", "dev")), Verdict::Unknown);
    assert_eq!(
        verdict(Tool::Cli, &found("/c", "0.175.2")),
        Verdict::Current
    );

    let mut env = linux();
    env.brew = Some("/brew/bin/brew".into());
    let p = plan(&env, &found("/b", "0.175.2"), &found("/c", "dev")).unwrap();
    assert!(p.install.is_empty(), "stale and dev builds are left alone");
    assert!(p.steps.is_empty());
    assert!(
        p.notes[0].contains("brew upgrade vulnesis/tap/belai"),
        "{:?}",
        p.notes
    );
    assert!(p.notes[1].contains("development build"));
}

#[test]
fn a_cellar_keleustes_uses_brew() {
    let mut env = linux();
    env.exe = Some("/home/linuxbrew/.linuxbrew/Cellar/keleustes/0.1.0/bin/keleustes".into());
    assert_eq!(
        choose_channel(&env),
        Channel::Brew("/home/linuxbrew/.linuxbrew/bin/brew".into()),
        "the Cellar's own brew when none is on PATH"
    );
    env.scoop = Some("/s/scoop".into());
    env.brew = Some("/usr/bin/brew".into());
    assert_eq!(choose_channel(&env), Channel::Brew("/usr/bin/brew".into()));
    let p = plan(&env, &Found::default(), &found("/c", "0.0.1")).unwrap();
    assert_eq!(
        p.steps,
        vec![Step::Run(vec![
            "/usr/bin/brew".into(),
            "install".into(),
            "vulnesis/tap/belai".into()
        ])],
        "only the missing binary"
    );
    assert_eq!(p.manual, vec!["/usr/bin/brew install vulnesis/tap/belai"]);
}

#[test]
fn scoop_keleustes_or_windows_with_scoop_uses_scoop() {
    let mut env = Env {
        os: "windows".into(),
        arch: "x86_64".into(),
        exe: Some(r"C:\Users\u\scoop\apps\keleustes\current\keleustes.exe".into()),
        local_app_data: Some(r"C:\Users\u\AppData\Local".into()),
        ..Default::default()
    };
    if cfg!(windows) {
        assert!(matches!(choose_channel(&env), Channel::Scoop(_)));
    }
    env.exe = Some("/home/u/scoop/apps/keleustes/current/keleustes".into());
    assert_eq!(
        choose_channel(&env),
        Channel::Scoop("/home/u/scoop/shims/scoop.cmd".into())
    );
    env.exe = Some("/w/keleustes.exe".into());
    env.scoop = Some("/w/shims/scoop.cmd".into());
    assert_eq!(
        choose_channel(&env),
        Channel::Scoop("/w/shims/scoop.cmd".into())
    );
    let p = plan(&env, &Found::default(), &Found::default()).unwrap();
    assert_eq!(
        p.manual,
        vec![
            "/w/shims/scoop.cmd bucket add vulnesis https://github.com/Vulnesis/scoop-bucket",
            "/w/shims/scoop.cmd install vulnesis/belai vulnesis/vulnesis",
        ]
    );
    env.scoop_bucket = true;
    let p = plan(&env, &Found::default(), &Found::default()).unwrap();
    assert_eq!(p.steps.len(), 1, "the bucket is added only when absent");

    env.scoop = None;
    match choose_channel(&env) {
        Channel::Release { dir } => {
            assert_eq!(
                dir,
                Some(
                    PathBuf::from(r"C:\Users\u\AppData\Local")
                        .join("Programs")
                        .join("Vulnesis")
                )
            )
        }
        c => panic!("{c:?}"),
    }
}

#[test]
fn brew_on_path_then_the_release() {
    let mut env = linux();
    env.brew = Some("/usr/local/bin/brew".into());
    assert_eq!(
        choose_channel(&env),
        Channel::Brew("/usr/local/bin/brew".into())
    );
    env.brew = None;
    assert_eq!(
        choose_channel(&env),
        Channel::Release {
            dir: Some("/home/u/.local/bin".into())
        }
    );
    env.exe_dir_writable = true;
    assert_eq!(
        choose_channel(&env),
        Channel::Release {
            dir: Some("/opt/keleustes/bin".into())
        }
    );
    let p = plan(&env, &Found::default(), &Found::default()).unwrap();
    assert_eq!(
        p.steps[0],
        Step::Fetch {
            tool: Tool::Belai,
            base: "https://github.com/Vulnesis/belai/releases/latest/download".into(),
            asset: "belai-bert-guardrails-linux-amd64".into(),
            dest: "/opt/keleustes/bin/belai".into(),
        }
    );
    match &p.steps[1] {
        Step::Fetch { asset, dest, .. } => {
            assert_eq!(asset, "vulnesis-linux-amd64");
            assert_eq!(dest, Path::new("/opt/keleustes/bin/vulnesis"));
        }
        s => panic!("{s:?}"),
    }
    assert_eq!(
        Tool::Cli.asset("macos", "aarch64").unwrap(),
        "vulnesis-darwin-arm64"
    );
    assert_eq!(
        Tool::Belai.asset("windows", "x86_64").unwrap(),
        "belai-bert-guardrails-windows-amd64.exe"
    );
    env.arch = "riscv64".into();
    assert!(plan(&env, &Found::default(), &Found::default()).is_err());
}

fn sums(asset: &str, bytes: &[u8]) -> String {
    format!(
        "{}  other\n{}  {asset}\n",
        "0".repeat(64),
        hex::encode(Sha256::digest(bytes))
    )
}

#[test]
fn release_assets_are_checked_against_checksums() {
    let bin = vec![7u8; 4096];
    let a = "belai-bert-guardrails-linux-amd64";
    let ok = sums(a, &bin);
    assert_eq!(
        verify_release(a, &bin, &ok, None, RELEASE_PUBLIC_KEY).unwrap(),
        hex::encode(Sha256::digest(&bin))
    );
    let star = ok.replace(&format!("  {a}"), &format!(" *{a}"));
    assert!(verify_release(a, &bin, &star, None, RELEASE_PUBLIC_KEY).is_ok());
    let mut bad = bin.clone();
    bad[0] = 8;
    let e = verify_release(a, &bad, &ok, None, RELEASE_PUBLIC_KEY).unwrap_err();
    assert!(e.to_string().contains("checksum mismatch"), "{e}");
    let e =
        verify_release("vulnesis-linux-amd64", &bin, &ok, None, RELEASE_PUBLIC_KEY).unwrap_err();
    assert!(e.to_string().contains("no entry"), "{e}");
    assert!(
        verify_release(
            a,
            &bin[..10],
            &sums(a, &bin[..10]),
            None,
            RELEASE_PUBLIC_KEY
        )
        .is_err()
    );
}

#[test]
fn a_release_signature_is_checked_when_present() {
    use ed25519_dalek::{Signer, SigningKey};
    let key = SigningKey::from_bytes(&[9u8; 32]);
    let pk = STANDARD.encode(key.verifying_key().to_bytes());
    let bin = vec![1u8; 2048];
    let text = sums("x", &bin);
    let sig = STANDARD.encode(key.sign(text.as_bytes()).to_bytes());
    assert!(verify_release("x", &bin, &text, Some(&sig), &pk).is_ok());
    let tampered = text.replace("other", "evil");
    assert!(verify_release("x", &bin, &tampered, Some(&sig), &pk).is_err());
    assert!(verify_release("x", &bin, &text, Some("not base64!"), &pk).is_err());
    assert!(
        verify_release("x", &bin, &text, Some(&sig), RELEASE_PUBLIC_KEY).is_err(),
        "another key's signature"
    );
}

#[test]
fn profiles_relate_to_this_server() {
    let p = |id: &str, extra: Value| {
        let mut v = json!({"serverId": id, "serverName": "Office\u{1b}[2J Mac", "nodeId": "n1"});
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        v.to_string()
    };
    assert_eq!(profile_state(None, None, SERVER), Profile::None);
    assert_eq!(
        profile_state(Some("../x"), Some(&p("../x", json!({}))), SERVER),
        Profile::None
    );
    assert_eq!(
        profile_state(Some("srv-1\n"), Some(&p(SERVER, json!({}))), SERVER),
        Profile::Ours {
            node_id: "n1".into()
        }
    );
    assert_eq!(
        profile_state(
            Some(SERVER),
            Some(&p(SERVER, json!({"revoked": "revoked"}))),
            SERVER
        ),
        Profile::Revoked {
            node_id: "n1".into()
        }
    );
    match profile_state(Some("other"), Some(&p("other", json!({}))), SERVER) {
        Profile::Other { server_name } => assert!(!server_name.contains('\u{1b}')),
        x => panic!("{x:?}"),
    }
    assert_eq!(
        profile_state(Some(SERVER), Some("not json"), SERVER),
        Profile::None
    );
}

async fn core() -> (Core, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    core.store()
        .set_setting(crate::settings::SERVER_ID, SERVER)
        .await
        .unwrap();
    (core, dir)
}

/// The belai audit entries, oldest first.
async fn kinds(core: &Core) -> Vec<(String, String)> {
    core.audit_entries(&Default::default())
        .await
        .unwrap()
        .into_iter()
        .rev()
        .filter(|e| e.kind.starts_with("belai."))
        .map(|e| {
            (
                e.kind.clone(),
                e.payload["outcome"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn release_fake(bin: &[u8], good_sums: bool) -> Fake {
    let mut env = linux();
    env.exe_dir_writable = true;
    let fake = Fake::new(env);
    fake.with(|st| {
        for t in Tool::ALL {
            let asset = t.asset("linux", "x86_64").unwrap();
            let base = t.release_base();
            st.urls.insert(format!("{base}/{asset}"), bin.to_vec());
            let sums = if good_sums {
                sums(&asset, bin)
            } else {
                sums(&asset, b"something else entirely")
            };
            st.urls
                .insert(format!("{base}/checksums.txt"), sums.into_bytes());
        }
    })
}

/// Keleustes from Homebrew, started by a desktop menu: PATH names neither
/// brew nor what it installed.
fn from_the_menu(brew_bin: &str) -> Fake {
    let mut env = linux();
    env.exe = Some("/home/linuxbrew/.linuxbrew/Cellar/keleustes/0.5.0/bin/keleustes".into());
    env.exe_dir_writable = true;
    Fake::new(env).with(|st| st.brew_bin = Some(brew_bin.into()))
}

#[tokio::test]
async fn brews_belai_is_found_without_path() {
    let (core, _d) = core().await;
    let fake = from_the_menu("/home/linuxbrew/.linuxbrew/bin");
    let minter = Minter(StdMutex::new(0));
    let st = Mutex::default();
    run_with(&core, &fake, &minter, Trigger::Owner, &st).await;
    let s = st.lock().unwrap().clone();
    assert_eq!(
        (s.phase, s.rc_running),
        (Phase::Done, true),
        "{}",
        s.message
    );
    assert_eq!(
        fake.runs().last().unwrap(),
        "/home/linuxbrew/.linuxbrew/bin/belai rc --detach"
    );
    // Installed already: the next run does not install it again.
    let n = fake.runs().len();
    run_with(&core, &fake, &minter, Trigger::Owner, &st).await;
    assert!(!fake.runs()[n..].iter().any(|r| r.contains("install")));
}

#[tokio::test]
async fn an_install_that_leaves_no_belai_says_where_it_looked() {
    let (core, _d) = core().await;
    let fake = from_the_menu("/nowhere");
    let st = Mutex::default();
    run_with(&core, &fake, &Minter(StdMutex::new(0)), Trigger::Owner, &st).await;
    let s = st.lock().unwrap().clone();
    assert_eq!(s.phase, Phase::Failed);
    assert!(
        s.message.starts_with("brew installed belai, but"),
        "{}",
        s.message
    );
    assert!(s.message.contains("/home/linuxbrew/.linuxbrew/bin"));
    assert!(!s.manual.is_empty());
}

#[tokio::test]
async fn a_fresh_machine_installs_joins_and_starts_rc() {
    let (core, _d) = core().await;
    let fake = release_fake(&[3u8; 4096], true);
    let minter = Minter(StdMutex::new(0));
    let st = Mutex::default();
    run_with(&core, &fake, &minter, Trigger::Startup, &st).await;
    let s = st.lock().unwrap().clone();
    assert_eq!(s.phase, Phase::Done, "{s:?}");
    assert!(s.rc_running);
    assert_eq!(s.channel, "release");
    assert_eq!(
        fake.st.lock().unwrap().installed,
        vec![
            PathBuf::from("/opt/keleustes/bin/belai"),
            PathBuf::from("/opt/keleustes/bin/vulnesis")
        ]
    );
    assert_eq!(*minter.0.lock().unwrap(), 1);
    let runs = fake.runs();
    assert!(runs.contains(&"/opt/keleustes/bin/belai connect kls1.secret".to_string()));
    assert_eq!(runs.last().unwrap(), "/opt/keleustes/bin/belai rc --detach");
    assert_eq!(
        kinds(&core).await,
        vec![
            ("belai.install".into(), "ok".into()),
            ("belai.rc_autostart".into(), "ok".into()),
            ("belai.rc_autostart".into(), "ok".into()),
        ]
    );
}

#[tokio::test]
async fn a_checksum_mismatch_installs_nothing() {
    let (core, _d) = core().await;
    let fake = release_fake(&[3u8; 4096], false);
    let st = Mutex::default();
    run_with(
        &core,
        &fake,
        &Minter(StdMutex::new(0)),
        Trigger::Startup,
        &st,
    )
    .await;
    let s = st.lock().unwrap().clone();
    assert_eq!(s.phase, Phase::Failed);
    assert!(s.message.contains("checksum mismatch"), "{}", s.message);
    assert!(s.manual[0].starts_with("download https://github.com/Vulnesis/belai/"));
    assert!(fake.st.lock().unwrap().installed.is_empty());
    assert_eq!(
        kinds(&core).await,
        vec![("belai.install".into(), "failed".into())]
    );
}

fn paired(fake: Fake, rc_live: bool) -> Fake {
    let dir = fake.profile_dir();
    fake.with(|st| {
        for (b, p) in [("belai", "/u/bin/belai"), ("vulnesis", "/u/bin/vulnesis")] {
            st.which.insert(b.into(), p.into());
            st.versions.insert(p.into(), "v0.1.0".into());
        }
        st.files.insert(dir.join("active"), SERVER.into());
        st.files.insert(
            dir.join(SERVER).join("profile.json"),
            json!({"serverId": SERVER, "nodeId": "n1"}).to_string(),
        );
        st.rc_live = rc_live;
    })
}

#[tokio::test]
async fn a_live_rc_is_left_alone() {
    let (core, _d) = core().await;
    let fake = paired(Fake::new(linux()), true);
    let st = Mutex::default();
    run_with(
        &core,
        &fake,
        &Minter(StdMutex::new(0)),
        Trigger::Startup,
        &st,
    )
    .await;
    assert_eq!(st.lock().unwrap().phase, Phase::Done);
    assert!(st.lock().unwrap().rc_running);
    assert!(
        !fake.runs().iter().any(|r| r.ends_with("--detach")),
        "{:?}",
        fake.runs()
    );
    assert!(
        kinds(&core).await.is_empty(),
        "nothing changed, nothing audited"
    );
}

#[tokio::test]
async fn a_paired_machine_starts_rc_without_joining() {
    let (core, _d) = core().await;
    let fake = paired(Fake::new(linux()), false);
    let minter = Minter(StdMutex::new(0));
    let st = Mutex::default();
    run_with(&core, &fake, &minter, Trigger::Startup, &st).await;
    assert_eq!(st.lock().unwrap().phase, Phase::Done);
    assert_eq!(*minter.0.lock().unwrap(), 0);
    assert_eq!(fake.runs().last().unwrap(), "/u/bin/belai rc --detach");
}

#[tokio::test]
async fn another_servers_profile_is_never_replaced() {
    let (core, _d) = core().await;
    let fake = paired(Fake::new(linux()), false);
    let dir = fake.profile_dir();
    let fake = fake.with(|st| {
        st.files.insert(dir.join("active"), "elsewhere".into());
        st.files.insert(
            dir.join("elsewhere").join("profile.json"),
            json!({"serverId": "elsewhere", "serverName": "Lab"}).to_string(),
        );
    });
    let minter = Minter(StdMutex::new(0));
    let st = Mutex::default();
    run_with(&core, &fake, &minter, Trigger::Startup, &st).await;
    let s = st.lock().unwrap().clone();
    assert_eq!(s.phase, Phase::Failed);
    assert!(
        s.message.contains("another Keleustes (Lab)"),
        "{}",
        s.message
    );
    assert_eq!(*minter.0.lock().unwrap(), 0);
    assert!(!fake.runs().iter().any(|r| r.contains(" rc ")));
}

#[tokio::test]
async fn a_failed_join_shows_a_clean_line() {
    let (core, _d) = core().await;
    let fake = paired(Fake::new(linux()), false);
    let dir = fake.profile_dir();
    let fake = fake.with(|st| {
        st.files.remove(&dir.join("active"));
        st.connect_fails = true;
    });
    let st = Mutex::default();
    run_with(
        &core,
        &fake,
        &Minter(StdMutex::new(0)),
        Trigger::Startup,
        &st,
    )
    .await;
    let s = st.lock().unwrap().clone();
    assert_eq!(s.phase, Phase::Failed);
    assert_eq!(
        s.message,
        "belai connect failed: connect: server unreachable"
    );
    assert_eq!(
        kinds(&core).await,
        vec![("belai.rc_autostart".into(), "failed".into())]
    );
    let log = core
        .audit_entries(&Default::default())
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.payload.to_string())
        .collect::<String>();
    assert!(
        !log.contains("kls1.secret"),
        "the token never reaches the ledger"
    );
}

#[tokio::test]
async fn the_settings_turn_the_startup_run_off() {
    let (core, _d) = core().await;
    for k in [keys::AUTO_INSTALL, keys::RC_AUTOSTART] {
        core.store().set_setting(k, "false").await.unwrap();
    }
    let fake = release_fake(&[3u8; 4096], true);
    let st = Mutex::default();
    run_with(
        &core,
        &fake,
        &Minter(StdMutex::new(0)),
        Trigger::Startup,
        &st,
    )
    .await;
    assert_eq!(st.lock().unwrap().phase, Phase::Disabled);
    assert!(fake.runs().is_empty());

    // Install off, rc on: a missing belai is reported with the commands.
    core.store()
        .set_setting(keys::RC_AUTOSTART, "true")
        .await
        .unwrap();
    run_with(
        &core,
        &fake,
        &Minter(StdMutex::new(0)),
        Trigger::Startup,
        &st,
    )
    .await;
    let s = st.lock().unwrap().clone();
    assert_eq!(s.phase, Phase::Failed);
    assert!(s.message.contains("automatic install is off"));
    assert!(fake.st.lock().unwrap().installed.is_empty());

    // The owner's button runs regardless.
    run_with(&core, &fake, &Minter(StdMutex::new(0)), Trigger::Owner, &st).await;
    assert_eq!(st.lock().unwrap().phase, Phase::Done);
    assert_eq!(fake.st.lock().unwrap().installed.len(), 2);
}

#[test]
fn join_tokens_are_redacted_in_the_log() {
    let argv = vec!["belai".to_string(), "connect".into(), "kls1.abc".into()];
    assert_eq!(redact(&argv), "belai connect kls1.…");
}

#[cfg(unix)]
#[tokio::test]
async fn the_real_install_is_atomic_and_executable() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let sys = RealSys::new(dir.path());
    let dest = dir.path().join("bin").join("belai");
    sys.install(&dest, b"#!/bin/sh\necho v0.0.1\n").unwrap();
    let mode = std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755);
    assert!(sys.is_file(&dest));
    let leftovers: Vec<_> = std::fs::read_dir(dest.parent().unwrap())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
        .collect();
    assert!(leftovers.is_empty());
    let ran = sys
        .run(
            &[dest.to_string_lossy().into_owned(), "--version".into()],
            QUICK,
        )
        .await
        .unwrap();
    assert!(ran.ok());
    assert_eq!(version_in(&ran.out), Version::parse("0.0.1"));
    let log = std::fs::read_to_string(dir.path().join("belai-bootstrap.log")).unwrap();
    assert!(log.contains("--version"));
}

#[test]
fn belai_home_follows_the_rename() {
    let d = tempfile::tempdir().unwrap();
    let (old, new) = (
        d.path().join(".vulnetix/belai"),
        d.path().join(".vulnesis/belai"),
    );
    assert_eq!(belai_dir(d.path()), new);
    std::fs::create_dir_all(&old).unwrap();
    assert_eq!(belai_dir(d.path()), old);
    std::fs::create_dir_all(&new).unwrap();
    assert_eq!(belai_dir(d.path()), new);
}

#[tokio::test]
async fn a_launch_restarts_rc_and_later_starts_keep_its_options() {
    let (core, d) = core().await;
    let fake = paired(Fake::new(linux()), true);
    let minter = Minter(StdMutex::new(0));
    let st = Mutex::default();
    let dir = d.path().join("src");
    std::fs::create_dir(&dir).unwrap();
    let opts = RcOptions {
        dirs: vec![dir.to_string_lossy().into_owned()],
        ..RcOptions::this_host()
    };
    launch_with(&core, &fake, &minter, &opts, &st)
        .await
        .unwrap();
    assert_eq!(st.lock().unwrap().phase, Phase::Done);
    let want = format!(
        "/u/bin/belai rc --detach --dir {} --keleustes-manage provision",
        dir.display()
    );
    let runs = fake.runs();
    assert_eq!(
        runs[runs.len() - 2..],
        ["/u/bin/belai rc --stop".to_string(), want.clone()]
    );
    assert_eq!(saved_options(&core).await, Some(opts));

    // The next app start uses them, and leaves a live rc alone.
    let n = fake.runs().len();
    run_with(&core, &fake, &minter, Trigger::Startup, &st).await;
    assert!(!fake.runs()[n..].iter().any(|r| r.contains("--detach")));
    fake.st.lock().unwrap().rc_live = false;
    run_with(&core, &fake, &minter, Trigger::Startup, &st).await;
    assert_eq!(fake.runs().last(), Some(&want));

    // A directory removed since does not keep belai from starting.
    std::fs::remove_dir(&dir).unwrap();
    fake.st.lock().unwrap().rc_live = false;
    run_with(&core, &fake, &minter, Trigger::Startup, &st).await;
    assert_eq!(
        fake.runs().last().unwrap(),
        "/u/bin/belai rc --detach --keleustes-manage provision"
    );
    assert!(st.lock().unwrap().notes[0].contains("is gone"));
}

#[tokio::test]
async fn a_host_with_no_projects_gets_a_folder() {
    let (core, _d) = core().await;
    let fake = paired(Fake::new(linux()), false).with(|st| st.no_projects = true);
    let minter = Minter(StdMutex::new(0));
    let st = Mutex::default();
    run_with(&core, &fake, &minter, Trigger::Startup, &st).await;
    let dir = fake.env.home.clone().unwrap().join("keleustes-work");
    assert_eq!(fake.st.lock().unwrap().made, std::slice::from_ref(&dir));
    assert_eq!(
        fake.runs().last().unwrap(),
        &format!("/u/bin/belai rc --detach --dir {}", dir.display())
    );
    let s = st.lock().unwrap().clone();
    assert_eq!((s.phase, s.rc_running), (Phase::Done, true));
    assert!(s.notes.iter().any(|n| n.contains("keleustes-work")));
}

#[tokio::test]
async fn a_look_only_asks_belai() {
    let (core, _d) = core().await;
    let fake = paired(Fake::new(linux()), true);
    let st = Mutex::default();
    check_with(&core, &fake, &st).await;
    assert!(st.lock().unwrap().rc_running);
    fake.st.lock().unwrap().rc_live = false;
    check_with(&core, &fake, &st).await;
    let s = st.lock().unwrap().clone();
    assert_eq!((s.phase, s.rc_running), (Phase::Idle, false));
    assert!(
        fake.runs()
            .iter()
            .all(|r| r.ends_with("--version") || r.ends_with("rc --status"))
    );
}

#[tokio::test]
async fn a_failed_launch_keeps_the_earlier_options() {
    let (core, _d) = core().await;
    let fake = paired(Fake::new(linux()), false).with(|st| st.rc_fails = true);
    let minter = Minter(StdMutex::new(0));
    let st = Mutex::default();
    let opts = RcOptions::this_host();
    launch_with(&core, &fake, &minter, &opts, &st)
        .await
        .unwrap();
    let s = st.lock().unwrap().clone();
    assert_eq!(s.phase, Phase::Failed);
    assert_eq!(
        s.manual,
        ["/u/bin/belai rc --detach --keleustes-manage provision"]
    );
    assert_eq!(saved_options(&core).await, None);

    let n = fake.runs().len();
    let bad = RcOptions {
        dirs: vec!["/no/such/dir".into()],
        ..opts
    };
    assert!(launch_with(&core, &fake, &minter, &bad, &st).await.is_err());
    assert_eq!(fake.runs().len(), n, "nothing ran");
}

/// belai's own profile says the node was revoked.
fn marked(fake: Fake) -> Fake {
    let profile = fake.profile_dir().join(SERVER).join("profile.json");
    let json = json!({"serverId": SERVER, "nodeId": "n1", "revoked": "revoked from Fleet"});
    fake.with(|st| {
        st.files.insert(profile, json.to_string());
    })
}

#[tokio::test]
async fn a_revoked_node_rejoins_only_when_the_owner_asks() {
    for trigger in [Trigger::Owner, Trigger::Launch] {
        let (core, _d) = core().await;
        let fake = marked(paired(Fake::new(linux()), false));
        let minter = Minter(StdMutex::new(0));
        let st = Mutex::default();
        run_with(&core, &fake, &minter, Trigger::Startup, &st).await;
        let s = st.lock().unwrap().clone();
        assert_eq!((s.phase, s.revoked), (Phase::Idle, true));
        assert_eq!((s.message.as_str(), s.node_id.as_str()), (REVOKED, "n1"));
        assert_eq!(*minter.0.lock().unwrap(), 0);
        assert!(kinds(&core).await.is_empty());

        run_with(&core, &fake, &minter, trigger, &st).await;
        let s = st.lock().unwrap().clone();
        assert_eq!((s.phase, s.revoked), (Phase::Done, false));
        assert_eq!((s.rc_running, s.node_id.as_str()), (true, "n9"));
        assert_eq!(*minter.0.lock().unwrap(), 1);
        assert_eq!(fake.runs().last().unwrap(), "/u/bin/belai rc --detach");
    }
}

#[tokio::test]
async fn a_live_rc_restarts_on_the_new_identity() {
    let (core, _d) = core().await;
    // Revoked while belai was not linked: only this server knows.
    core.store()
        .insert_node("n1", "box", &Default::default(), "c", "t")
        .await
        .unwrap();
    core.store().revoke_node("n1", "test").await.unwrap();
    let fake = paired(Fake::new(linux()), true);
    let st = Mutex::default();
    check_with(&core, &fake, &st).await;
    let s = st.lock().unwrap().clone();
    assert_eq!(
        (s.phase, s.revoked, s.rc_running),
        (Phase::Idle, true, true)
    );
    assert_eq!(s.message, REVOKED);

    let minter = Minter(StdMutex::new(0));
    run_with(&core, &fake, &minter, Trigger::Owner, &st).await;
    let runs = fake.runs();
    assert_eq!(
        runs[runs.len() - 2..],
        ["/u/bin/belai rc --stop", "/u/bin/belai rc --detach"]
    );
    assert!(!st.lock().unwrap().revoked);
}

#[tokio::test]
async fn a_failed_rejoin_stays_revoked() {
    let (core, _d) = core().await;
    let fake = marked(paired(Fake::new(linux()), false)).with(|st| st.connect_fails = true);
    let st = Mutex::default();
    run_with(&core, &fake, &Minter(StdMutex::new(0)), Trigger::Owner, &st).await;
    let s = st.lock().unwrap().clone();
    assert_eq!((s.phase, s.revoked), (Phase::Failed, true));
    assert!(!fake.runs().iter().any(|r| r.contains("--detach")));
}
