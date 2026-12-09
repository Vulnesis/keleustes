//! The broker's setup, with a shell script as the broker.

use super::*;
use crate::belai::bootstrap::Ran;
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// Keeps its state in files beside itself and logs every argv.
const BROKER: &str = r#"#!/bin/sh
d=$(dirname "$0")
echo "$*" >> "$d/log"
case "$1 $2" in
"status --json")
  printf '{"node_id":"%s","service":"%s"}\n' "$(cat "$d/node" 2>/dev/null)" "$(cat "$d/service" 2>/dev/null || echo absent)" ;;
"join "*) cat > "$d/stdin"; printf b-new > "$d/node" ;;
"service install") if [ -e "$d/busy" ]; then echo inactive > "$d/service"; else printf active > "$d/service"; fi ;;
esac
"#;

struct Machine {
    real: RealSys,
    env: Env,
    urls: HashMap<String, Vec<u8>>,
}

#[async_trait]
impl Sys for Machine {
    fn make_dir(&self, _p: &Path) -> Result<()> {
        unreachable!("the broker makes its own")
    }
    fn env(&self) -> Env {
        self.env.clone()
    }
    fn which(&self, _bin: &str) -> Option<PathBuf> {
        None
    }
    fn is_file(&self, p: &Path) -> bool {
        self.real.is_file(p)
    }
    fn read(&self, _p: &Path) -> Option<String> {
        None
    }
    async fn run(&self, _argv: &[String], _t: Duration) -> Result<Ran> {
        unreachable!()
    }
    async fn fetch(&self, url: &str, _max: usize) -> Result<Option<Vec<u8>>> {
        Ok(self.urls.get(url).cloned())
    }
    fn install(&self, dest: &Path, bytes: &[u8]) -> Result<()> {
        std::fs::create_dir_all(dest.parent().unwrap())?;
        crate::testing::script(dest, std::str::from_utf8(bytes)?);
        Ok(())
    }
}

struct Minter(Mutex<u32>);

#[async_trait]
impl JoinMinter for Minter {
    async fn mint_join(&self, _l: &str) -> Result<(String, String)> {
        unreachable!("a broker needs a broker token")
    }
    async fn mint_broker_join(&self, _l: &str) -> Result<(String, String)> {
        *self.0.lock().unwrap() += 1;
        Ok(("tok-1".into(), "kls1.secret".into()))
    }
}

struct T {
    core: Core,
    sys: Machine,
    minter: Minter,
    st: Mutex<Status>,
    bin: PathBuf,
    _d: tempfile::TempDir,
}

impl T {
    /// A machine whose release has the broker, but nothing installed.
    async fn new() -> Self {
        let d = tempfile::tempdir().unwrap();
        let core = Core::open(d.path(), None).await.unwrap();
        // Padded past the smallest download taken.
        let body = format!("{BROKER}exit 0\n{}", "#".repeat(2048)).into_bytes();
        let asset = "kls-broker-linux-amd64";
        let sums = format!("{}  {asset}\n", hex::encode(Sha256::digest(&body)));
        let urls = [
            (format!("{}/{asset}", release_base()), body),
            (
                format!("{}/checksums.txt", release_base()),
                sums.into_bytes(),
            ),
        ];
        let bin = d.path().join("home/.local/bin");
        T {
            sys: Machine {
                real: RealSys::new(d.path()),
                env: Env {
                    os: "linux".into(),
                    arch: "x86_64".into(),
                    home: Some(d.path().join("home")),
                    ..Default::default()
                },
                urls: urls.into(),
            },
            core,
            minter: Minter(Mutex::new(0)),
            st: Mutex::default(),
            bin,
            _d: d,
        }
    }

    /// The broker is installed, joined as `node` with its service in `state`.
    async fn with(node: &str, state: &str) -> Self {
        let t = Self::new().await;
        t.sys
            .install(&t.bin.join(BIN), format!("{BROKER}exit 0\n").as_bytes())
            .unwrap();
        std::fs::write(t.bin.join("node"), node).unwrap();
        std::fs::write(t.bin.join("service"), state).unwrap();
        let s = t.core.store();
        s.insert_join_token_kind("t1", "h", "", i64::MAX, "broker")
            .await
            .unwrap();
        s.insert_node_kind("b1", "box", &Default::default(), "serial", "t1", "broker")
            .await
            .unwrap();
        t
    }

    async fn run(&self, trigger: Trigger, opts: &BrokerOptions) -> Status {
        run_with(&self.core, &self.sys, &self.minter, trigger, opts, &self.st).await;
        self.st.lock().unwrap().clone()
    }

    async fn startup(&self) -> Status {
        self.run(Trigger::Startup, &saved_options(&self.core).await)
            .await
    }

    /// What the broker was asked, but for its status.
    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.bin.join("log"))
            .unwrap_or_default()
            .lines()
            .filter(|l| *l != "status --json")
            .map(str::to_string)
            .collect()
    }

    fn minted(&self) -> u32 {
        *self.minter.0.lock().unwrap()
    }
}

#[tokio::test]
async fn a_fresh_machine_gets_a_running_broker() {
    let t = T::new().await;
    let s = t.startup().await;
    assert_eq!(s.phase, Phase::Running, "{s:?}");
    assert_eq!(t.log(), ["join", "service install"]);
    let stdin = std::fs::read_to_string(t.bin.join("stdin")).unwrap();
    assert_eq!(stdin, "kls1.secret");
    let entries = t.core.audit_entries(&Default::default()).await.unwrap();
    let mut kinds: Vec<_> = entries
        .iter()
        .filter(|e| e.kind.starts_with("broker."))
        .map(|e| e.kind.as_str())
        .collect();
    kinds.sort();
    assert_eq!(kinds, ["broker.autostart", "broker.install"]);
    assert!(
        !entries
            .iter()
            .any(|e| e.payload.to_string().contains("kls1."))
    );
}

#[tokio::test]
async fn a_look_changes_nothing() {
    for (node, state, phase) in [
        ("", "absent", Phase::Stopped),
        ("b1", "active", Phase::Running),
        ("b1", "inactive", Phase::Stopped),
        ("other", "active", Phase::Stopped),
    ] {
        let t = T::with(node, state).await;
        check_with(&t.core, &t.sys, &t.st).await.unwrap();
        let s = t.st.lock().unwrap().clone();
        assert_eq!((s.phase, s.elsewhere), (phase, node == "other"));
        assert!(t.log().is_empty());
        assert_eq!(t.minted(), 0);
    }
    // Why the last launch failed stays in view.
    let t = T::with("b1", "inactive").await;
    set(&t.st, Phase::Failed, "port in use");
    check_with(&t.core, &t.sys, &t.st).await.unwrap();
    assert_eq!(t.st.lock().unwrap().phase, Phase::Failed);
}

#[tokio::test]
async fn a_changed_download_is_not_installed() {
    let mut t = T::new().await;
    for (u, b) in &mut t.sys.urls {
        if !u.ends_with("checksums.txt") {
            b[40] ^= 1;
        }
    }
    let s = t.startup().await;
    assert_eq!(s.phase, Phase::Failed);
    assert!(s.message.contains("checksum mismatch"), "{}", s.message);
    assert!(!t.bin.join(BIN).exists());
    assert_eq!(t.minted(), 0);
}

#[tokio::test]
async fn settings_and_windows_turn_it_off() {
    let mut t = T::new().await;
    for (key, v) in [
        (keys::AUTOSTART, "false"),
        (bootstrap::keys::AUTO_INSTALL, "false"),
    ] {
        t.core.store().set_setting(key, v).await.unwrap();
        assert_eq!(t.startup().await.phase, Phase::Stopped);
        assert!(!t.bin.join(BIN).exists());
        t.core.store().set_setting(key, "true").await.unwrap();
    }
    t.sys.env.os = "windows".into();
    assert_eq!(t.startup().await.phase, Phase::Unsupported);
    assert_eq!(t.minted(), 0);

    let t = T::with("", "absent").await;
    let s = t.core.store();
    s.set_setting(keys::AUTOSTART, "false").await.unwrap();
    assert_eq!(t.startup().await.phase, Phase::Stopped);
    assert!(t.log().is_empty());
    let s = t.run(Trigger::Launch, &BrokerOptions::default()).await;
    assert_eq!(s.phase, Phase::Running, "the owner asked: {s:?}");
}

#[tokio::test]
async fn a_stopped_broker_stays_stopped_until_launched() {
    for state in ["inactive", "absent"] {
        let t = T::with("b1", state).await;
        assert_eq!(t.startup().await.phase, Phase::Stopped);
        assert!(t.log().is_empty());
        let s = t.run(Trigger::Launch, &BrokerOptions::default()).await;
        assert_eq!(s.phase, Phase::Running);
        assert_eq!(t.log(), ["service install"], "it is joined already");
        assert_eq!(t.minted(), 0);
    }
}

#[tokio::test]
async fn a_running_broker_restarts_only_for_a_new_address() {
    let t = T::with("b1", "active").await;
    assert_eq!(t.startup().await.phase, Phase::Running);
    let mut o = BrokerOptions::default();
    t.run(Trigger::Launch, &o).await;
    assert!(t.log().is_empty());
    o.listen = "127.0.0.1:9000".into();
    assert_eq!(t.run(Trigger::Launch, &o).await.phase, Phase::Running);
    assert_eq!(t.log(), ["service install --listen 127.0.0.1:9000"]);
    assert_eq!(saved_options(&t.core).await.listen, o.listen);
}

#[tokio::test]
async fn another_enrollment_is_replaced_only_when_asked() {
    let t = T::with("someone-elses", "active").await;
    let s = t.startup().await;
    assert!(s.phase == Phase::Stopped && s.elsewhere, "{s:?}");
    let mut o = BrokerOptions::default();
    assert!(t.run(Trigger::Launch, &o).await.elsewhere);
    assert!(t.log().is_empty());
    o.replace = true;
    assert_eq!(t.run(Trigger::Launch, &o).await.phase, Phase::Running);
    assert_eq!(t.log(), ["join --replace", "service install"]);
    assert!(!saved_options(&t.core).await.replace, "for one launch only");
}

#[tokio::test]
async fn a_revoked_broker_rejoins_only_when_launched() {
    let t = T::with("b1", "active").await;
    t.core.store().revoke_node("b1", "test").await.unwrap();
    assert_eq!(t.startup().await.phase, Phase::Stopped);
    assert!(t.log().is_empty());
    let s = t.run(Trigger::Launch, &BrokerOptions::default()).await;
    assert_eq!(s.phase, Phase::Running);
    assert_eq!(t.log(), ["join", "service install"]);
}

#[tokio::test]
async fn a_service_that_dies_is_a_failure_with_the_commands() {
    let t = T::with("", "absent").await;
    std::fs::write(t.bin.join("busy"), "").unwrap();
    let s = t.startup().await;
    assert_eq!(s.phase, Phase::Failed);
    assert!(s.message.contains("127.0.0.1:18090"), "{}", s.message);
    assert_eq!(s.manual.last().unwrap(), "kls-broker service install");
}
