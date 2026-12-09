//! Every channel against real files, with package managers and the network
//! played by [`Fake`]. A "binary" is a text file whose content is what its
//! `--version` prints.

use super::*;
use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;

type Effect = Box<dyn Fn() -> Ran + Send + Sync>;

struct Fake {
    dir: tempfile::TempDir,
    key: SigningKey,
    key_b64: String,
    urls: HashMap<String, Vec<u8>>,
    latest: HashMap<&'static str, &'static str>,
    /// The first command whose joined argv contains the text answers.
    cmds: Vec<(String, Effect)>,
    ran: Mutex<Vec<String>>,
}

fn out(code: i32, out: impl Into<String>) -> Ran {
    Ran {
        code: Some(code),
        out: out.into(),
    }
}

fn v(s: &str) -> Version {
    Version::parse(s).unwrap()
}

impl Fake {
    fn new() -> Self {
        let key = SigningKey::from_bytes(&rand::random());
        Fake {
            dir: tempfile::tempdir().unwrap(),
            key_b64: STANDARD.encode(key.verifying_key().as_bytes()),
            key,
            urls: HashMap::new(),
            latest: HashMap::new(),
            cmds: Vec::new(),
            ran: Mutex::default(),
        }
    }

    fn root(&self) -> PathBuf {
        std::fs::canonicalize(self.dir.path()).unwrap()
    }

    fn file(&self, p: &str, text: &str) -> PathBuf {
        let p = self.root().join(p);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        p
    }

    fn on(&mut self, cmd: &str, f: impl Fn() -> Ran + Send + Sync + 'static) {
        self.cmds.push((cmd.into(), Box::new(f)));
    }

    fn url(&self, c: Component, tag: &str, name: &str) -> String {
        format!(
            "https://github.com/{}/releases/download/{tag}/{name}",
            c.repo()
        )
    }

    /// Publishes a release of belai holding `assets`.
    fn publish(&mut self, tag: &str, assets: &[(&str, &str)], signed: bool) {
        let c = Component::Belai;
        let mut sums = String::new();
        for (name, body) in assets {
            let h = hex::encode(Sha256::digest(body.as_bytes()));
            sums += &format!("{h}  {name}\n");
            self.urls
                .insert(self.url(c, tag, name), body.as_bytes().into());
        }
        if signed {
            let sig = STANDARD.encode(self.key.sign(sums.as_bytes()).to_bytes());
            self.urls
                .insert(self.url(c, tag, "checksums.txt.sig"), sig.into());
        }
        self.urls
            .insert(self.url(c, tag, "checksums.txt"), sums.into());
    }

    #[cfg(unix)]
    fn ran(&self, what: &str) -> bool {
        self.ran.lock().unwrap().iter().any(|c| c.contains(what))
    }
}

#[async_trait]
impl Sys for Fake {
    fn os(&self) -> &str {
        "linux"
    }
    fn arch(&self) -> &str {
        "x86_64"
    }
    fn release_key(&self) -> &str {
        &self.key_b64
    }
    async fn run(&self, argv: &[String], env: &[(&str, &str)], _: Duration) -> Result<Ran> {
        if argv.len() == 2 && argv[1] == "--version" {
            let text =
                std::fs::read_to_string(&argv[0]).with_context(|| format!("run {}", argv[0]))?;
            return Ok(out(0, text));
        }
        let line = argv.join(" ");
        if line.contains("/bin/brew ") {
            for k in ["HOMEBREW_NO_ASK", "HOMEBREW_NO_INSTALL_CLEANUP"] {
                assert!(env.contains(&(k, "1")), "{line} without {k}");
            }
        }
        self.ran.lock().unwrap().push(line.clone());
        match self.cmds.iter().find(|(c, _)| line.contains(c.as_str())) {
            Some((_, f)) => Ok(f()),
            None => bail!("unexpected command: {line}"),
        }
    }
    async fn fetch(&self, url: &str, _: usize) -> Result<Option<Vec<u8>>> {
        Ok(self.urls.get(url).cloned())
    }
    async fn redirect(&self, url: &str) -> Result<Option<String>> {
        Ok(self
            .latest
            .iter()
            .find(|(repo, _)| url.ends_with(&format!("{repo}/releases/latest")))
            .map(|(repo, tag)| format!("https://github.com/{repo}/releases/tag/{tag}")))
    }
    async fn download(&self, url: &str, dest: &Path) -> Result<String> {
        let b = self.urls.get(url).ok_or_else(|| anyhow!("404 {url}"))?;
        std::fs::write(dest, b)?;
        Ok(hex::encode(Sha256::digest(b)))
    }
}

const PLAIN: &str = "belai-linux-amd64";
const BERT: &str = "belai-bert-guardrails-linux-amd64";

/// belai 0.5.1 (the bert-guardrails build) from an unsigned release, as
/// published today, with 0.5.2 out.
fn release_machine(signed: bool) -> (Fake, PathBuf) {
    let mut f = Fake::new();
    f.publish(
        "v0.5.1",
        &[(PLAIN, "v0.5.1 plain"), (BERT, "v0.5.1 bert")],
        false,
    );
    f.publish(
        "v0.5.2",
        &[(PLAIN, "v0.5.2 plain"), (BERT, "v0.5.2 bert")],
        signed,
    );
    f.latest.insert("Vulnesis/belai", "v0.5.2");
    let exe = f.file("bin/belai", "v0.5.1 bert");
    (f, exe)
}

#[tokio::test]
async fn a_release_binary_is_updated_and_keeps_its_variant() {
    let (f, exe) = release_machine(true);
    let i = inspect(&f, Component::Belai, &exe).await.unwrap();
    assert_eq!(i.origin, Origin::Release { asset: BERT.into() });
    assert_eq!(
        available(&f, &i).await.unwrap(),
        Available::Update(v("0.5.2"))
    );
    let o = install(&f, &i, &v("0.5.2")).await.unwrap();
    assert_eq!((o.from, o.to), (v("0.5.1"), v("0.5.2")));
    assert_eq!(o.sha256.len(), 64);
    assert_eq!(std::fs::read_to_string(&exe).unwrap(), "v0.5.2 bert");
    let prev = exe.with_file_name("belai.prev");
    assert_eq!(std::fs::read_to_string(prev).unwrap(), "v0.5.1 bert");
    // Again: nothing to do, and no second download over the backup.
    let o = install(&f, &i, &v("0.5.2")).await.unwrap();
    assert_eq!((o.from, o.sha256.as_str()), (v("0.5.2"), ""));
}

#[tokio::test]
async fn a_release_that_does_not_check_out_is_refused() {
    type Break = fn(&mut Fake);
    let cases: [(&str, Break, &str); 6] = [
        (
            "unsigned",
            |f| {
                let u = f.url(Component::Belai, "v0.5.2", "checksums.txt.sig");
                f.urls.remove(&u);
            },
            "not signed",
        ),
        (
            "garbled signature",
            |f| {
                let u = f.url(Component::Belai, "v0.5.2", "checksums.txt.sig");
                f.urls.insert(u, b"!!".to_vec());
            },
            "not base64",
        ),
        (
            "another key",
            |f| {
                let mine = f.key_b64.clone();
                f.key = SigningKey::from_bytes(&rand::random());
                f.publish("v0.5.2", &[(BERT, "v0.5.2 evil")], true);
                f.key_b64 = mine;
            },
            "does not match its signature",
        ),
        (
            "cut short",
            |f| {
                let u = f.url(Component::Belai, "v0.5.2", BERT);
                f.urls.insert(u, b"v0.5.2".to_vec());
            },
            "checksum mismatch",
        ),
        (
            "an old signed release under a new tag",
            |f| f.publish("v0.5.2", &[(BERT, "v0.4.0 bert")], true),
            "really 0.4.0",
        ),
        (
            "no such variant",
            |f| f.publish("v0.5.2", &[(PLAIN, "v0.5.2 plain")], true),
            "has no belai-bert",
        ),
    ];
    for (name, break_it, why) in cases {
        let (mut f, exe) = release_machine(true);
        break_it(&mut f);
        let i = inspect(&f, Component::Belai, &exe).await.unwrap();
        let e = install(&f, &i, &v("0.5.2")).await.unwrap_err();
        assert!(format!("{e:#}").contains(why), "{name}: {e:#}");
        assert_eq!(
            std::fs::read_to_string(&exe).unwrap(),
            "v0.5.1 bert",
            "{name}"
        );
        let n = std::fs::read_dir(exe.parent().unwrap()).unwrap().count();
        assert_eq!(n, 1, "{name}: no litter");
    }
}

#[tokio::test]
async fn never_down_and_never_to_a_prerelease() {
    let (mut f, exe) = release_machine(true);
    let i = inspect(&f, Component::Belai, &exe).await.unwrap();
    for to in ["0.5.0", "0.176.3", "0.6.0-rc.1"] {
        assert!(install(&f, &i, &v(to)).await.is_err(), "{to}");
    }
    f.latest.insert("Vulnesis/belai", "v0.5.0");
    assert_eq!(available(&f, &i).await.unwrap(), Available::Current);
    f.latest.insert("Vulnesis/belai", "v0.6.0-rc.1");
    assert!(available(&f, &i).await.is_err());
}

#[tokio::test]
async fn a_binary_from_elsewhere_is_only_reported() {
    let (f, _) = release_machine(true);
    // Built here: the same version, other bytes.
    let exe = f.file("cargo/bin/belai", "v0.5.1 mine");
    let i = inspect(&f, Component::Belai, &exe).await.unwrap();
    let Available::Manual {
        version,
        why,
        command,
    } = available(&f, &i).await.unwrap()
    else {
        panic!("not manual");
    };
    assert_eq!(version, v("0.5.2"));
    assert!(why.contains("not a published release"), "{why}");
    assert!(command.contains("Vulnesis/belai"), "{command}");
    assert!(install(&f, &i, &v("0.5.2")).await.is_err());
    assert_eq!(std::fs::read_to_string(&exe).unwrap(), "v0.5.1 mine");
    // A development build has no version to compare.
    let dev = f.file("dev/belai", "dev");
    assert!(inspect(&f, Component::Belai, &dev).await.is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn a_directory_this_user_cannot_write_is_only_reported() {
    use std::os::unix::fs::PermissionsExt;
    let (f, exe) = release_machine(true);
    let dir = exe.parent().unwrap();
    let mode = |m| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o555);
    let blocked = !swap::dir_writable(&exe);
    let i = inspect(&f, Component::Belai, &exe).await.unwrap();
    mode(0o755);
    // Root writes anywhere.
    if blocked {
        let Origin::Other { why, .. } = i.origin else {
            panic!("{:?}", i.origin);
        };
        assert!(why.contains("administrator"), "{why}");
    }
}

#[cfg(unix)]
mod brew {
    use super::*;

    fn keg(f: &Fake, version: &str, tap: &str) {
        let keg = format!("brew/Cellar/keleustes/{version}");
        f.file(
            &format!("{keg}/bin/keleustes"),
            &format!("keleustes {version}"),
        );
        f.file(
            &format!("{keg}/bin/kls-broker"),
            &format!("kls-broker {version}"),
        );
        f.file(
            &format!("{keg}/INSTALL_RECEIPT.json"),
            &format!(r#"{{"source":{{"tap":"{tap}"}}}}"#),
        );
        link(&f.root(), version);
    }

    fn link(root: &Path, version: &str) {
        let opt = root.join("brew/opt/keleustes");
        std::fs::create_dir_all(opt.parent().unwrap()).unwrap();
        let _ = std::fs::remove_file(&opt);
        let keg = root.join("brew/Cellar/keleustes").join(version);
        std::os::unix::fs::symlink(keg, opt).unwrap();
    }

    fn machine(tap: &str, pinned: bool) -> (Fake, PathBuf) {
        let mut f = Fake::new();
        keg(&f, "0.4.0", tap);
        f.on("brew update --quiet", || out(0, ""));
        f.on("brew info --json=v2 --formula vulnesis/tap/keleustes", move || {
            let body = format!(
                r#"{{"formulae":[{{"versions":{{"stable":"0.5.0"}},"pinned":{pinned}}}],"casks":[]}}"#
            );
            out(0, format!("Warning: something\n{body}\n"))
        });
        let root = f.root();
        f.on("brew upgrade --formula vulnesis/tap/keleustes", move || {
            for b in ["keleustes", "kls-broker"] {
                let p = root.join("brew/Cellar/keleustes/0.5.0/bin").join(b);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(p, format!("{b} 0.5.0")).unwrap();
            }
            link(&root, "0.5.0");
            out(0, "")
        });
        let exe = f.root().join("brew/Cellar/keleustes/0.4.0/bin");
        (f, exe)
    }

    #[tokio::test]
    async fn one_upgrade_moves_the_app_and_its_broker() {
        let (f, bin) = machine("vulnesis/tap", false);
        let app = inspect(&f, Component::Keleustes, &bin.join("keleustes"))
            .await
            .unwrap();
        let broker = inspect(&f, Component::Broker, &bin.join("kls-broker"))
            .await
            .unwrap();
        // The path to relaunch is the link, not the old version's directory.
        assert_eq!(app.path, f.root().join("brew/opt/keleustes/bin/keleustes"));
        for i in [&app, &broker] {
            assert_eq!(i.origin.name(), "brew");
            let a = available(&f, i).await.unwrap();
            assert_eq!(a, Available::Update(v("0.5.0")));
        }
        for i in [&app, &broker] {
            assert_eq!(install(&f, i, &v("0.5.0")).await.unwrap().to, v("0.5.0"));
        }
        let upgrades = f
            .ran
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.contains(" upgrade "))
            .count();
        assert_eq!(upgrades, 1);
        // Looking from the old directory, as the still running process does.
        let again = inspect(&f, Component::Keleustes, &bin.join("keleustes"))
            .await
            .unwrap();
        assert_eq!(again.version, v("0.5.0"));
    }

    #[tokio::test]
    async fn a_pin_and_another_tap_are_respected() {
        let (f, bin) = machine("vulnesis/tap", true);
        let i = inspect(&f, Component::Keleustes, &bin.join("keleustes"))
            .await
            .unwrap();
        let a = available(&f, &i).await.unwrap();
        assert!(matches!(a, Available::Manual { why, .. } if why.contains("pinned")));

        let (f, bin) = machine("vulnetix/tap", false);
        let i = inspect(&f, Component::Keleustes, &bin.join("keleustes"))
            .await
            .unwrap();
        assert_eq!(i.origin.name(), "other");
        assert!(install(&f, &i, &v("0.5.0")).await.is_err());
        assert!(!f.ran("brew"));
    }
}

#[tokio::test]
async fn an_upgrade_that_changed_nothing_is_a_failure() {
    let mut f = Fake::new();
    let exe = f.file("scoop/apps/belai/current/belai", "v0.5.1");
    f.file(
        "scoop/apps/belai/current/install.json",
        r#"{"bucket":"vulnesis"}"#,
    );
    f.file("scoop/shims/scoop", "");
    f.file(
        "scoop/buckets/vulnesis/bucket/belai.json",
        r#"{"version":"0.5.2"}"#,
    );
    f.on("scoop update belai", || out(0, "belai is still running"));
    f.on("scoop update", || out(0, ""));
    let i = inspect(&f, Component::Belai, &exe).await.unwrap();
    assert_eq!(i.origin.name(), "scoop");
    assert_eq!(
        available(&f, &i).await.unwrap(),
        Available::Update(v("0.5.2"))
    );
    let e = install(&f, &i, &v("0.5.2")).await.unwrap_err();
    assert!(e.to_string().contains("still 0.5.1"), "{e:#}");

    f.file(
        "scoop/apps/belai/current/install.json",
        r#"{"bucket":"vulnesis","hold":true}"#,
    );
    let a = available(&f, &i).await.unwrap();
    assert!(matches!(a, Available::Manual { why, .. } if why.contains("held")));
}

#[tokio::test]
async fn a_scoop_shim_leads_to_its_program() {
    let f = Fake::new();
    let app = f.file("scoop/apps/belai/current/belai.exe", "v0.5.1");
    let shim = f.file("scoop/shims/belai.exe", "shim");
    f.file(
        "scoop/shims/belai.shim",
        &format!("path = \"{}\"\n", app.display()),
    );
    assert_eq!(origin::resolve(&shim), app);
}

#[tokio::test]
async fn nix_follows_the_release_branch_only() {
    let exe = Path::new("/nix/store/abc-keleustes-0.4.0/bin/.keleustes-wrapped");
    for (url, why) in [
        (Some("github:Vulnesis/keleustes"), "not the releases"),
        (Some("github:Vulnesis/keleustes/v0.4.0"), "not the releases"),
        (None, "Nix configuration"),
    ] {
        let mut f = Fake::new();
        let elements = url.map_or("{}".into(), |u| {
            format!(
                r#"{{"keleustes":{{"originalUrl":"{u}","storePaths":["/nix/store/abc-keleustes-0.4.0"]}}}}"#
            )
        });
        f.on("profile list --json", move || {
            out(0, format!(r#"{{"elements":{elements},"version":3}}"#))
        });
        let o = origin::detect(&f, Component::Keleustes, exe, &v("0.4.0")).await;
        let Origin::Other { why: got, .. } = o else {
            panic!("{url:?}: {o:?}");
        };
        assert!(got.contains(why), "{url:?}: {got}");
    }
}
