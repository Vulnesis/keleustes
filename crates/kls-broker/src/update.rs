//! The broker updates itself through the channel it was installed from, and
//! starts the new version when a person asks (docs/updates.md).
//!
//! `component_update` changes the file on disk and nothing else. The running
//! broker and its model servers go on until `component_relaunch`, which a
//! person clicks: new requests get a 503, the ones in flight finish, the model
//! servers stop, and the process replaces itself in place with the arguments
//! it was started with. The service manager sees one process throughout, and
//! the servers come back from `state/servers.json`. Work that does not finish
//! in time is never cut off: the broker takes requests again and says it is
//! busy.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use kls_proto::v1 as pb;
use kls_update::{Available, Component, Installed, Origin, Sys, Version};
use serde_json::{Value, json};

use crate::Broker;
use crate::actions::Done;
use crate::audit::Fact;
use crate::supervisor::Supervisor;

pub const UPDATE: &str = "component_update";
pub const RELAUNCH: &str = "component_relaunch";
/// Set to anything but empty or "0", the broker refuses both.
pub const ENV_OFF: &str = "KLS_BROKER_NO_UPDATE";

/// How long requests in flight may take to finish before a relaunch.
const DRAIN: Duration = Duration::from_secs(60);
/// How long to wait for another Vulnesis program's update.
const LOCK_WAIT: Duration = Duration::from_secs(60);
/// Where a binary came from is looked up again after this: the lookup needs
/// the network for a release binary, and may have failed.
const LOOK_AGAIN: Duration = Duration::from_secs(3600);

const RUNNING: &str = env!("CARGO_PKG_VERSION");

pub fn off() -> bool {
    std::env::var(ENV_OFF).is_ok_and(|v| !v.is_empty() && v != "0")
}

/// The installed broker as last looked at.
#[derive(Default)]
pub struct Known {
    at: Option<(Instant, File)>,
    installed: Option<Installed>,
    /// Why the channel will not move it (a pinned formula) and what to run.
    held: Option<(String, String)>,
}

/// Which file a path leads to and when it changed. Both: Homebrew moves a
/// link, a release binary is replaced in place, and every file in the Nix
/// store has the same time.
type File = (Option<PathBuf>, Option<SystemTime>);

fn file(p: &Path) -> File {
    (
        p.canonicalize().ok(),
        std::fs::metadata(p).and_then(|m| m.modified()).ok(),
    )
}

fn sys(b: &Broker) -> kls_update::RealSys {
    kls_update::RealSys::new(&b.paths.root.join("updates.log"))
}

/// Looks at the broker on disk, or returns the last look while the file is
/// the same.
async fn installed(b: &Broker, sys: &dyn Sys) -> Option<Installed> {
    let mut k = b.update.lock().await;
    let path = k
        .installed
        .as_ref()
        .map(|i| i.path.clone())
        .or_else(kls_update::own_exe)?;
    let now = file(&path);
    if k.at
        .as_ref()
        .is_none_or(|(at, seen)| *seen != now || at.elapsed() > LOOK_AGAIN)
    {
        match kls_update::inspect(sys, Component::Broker, &path).await {
            Ok(i) => k.installed = Some(i),
            // A development build reports no version: not ours to update.
            Err(e) => tracing::debug!("own version: {e:#}"),
        }
        k.held = None;
        k.at = Some((Instant::now(), now));
    }
    k.installed.clone()
}

/// What the inventory says about the broker's own version.
pub async fn fact(b: &Broker) -> Option<pb::ComponentFact> {
    let i = installed(b, &sys(b)).await?;
    let held = b.update.lock().await.held.clone();
    let (blocked, command) = match (&i.origin, held) {
        _ if off() => (format!("{ENV_OFF} is set on this host"), String::new()),
        (Origin::Other { why, command }, _) => (why.clone(), command.clone()),
        (_, Some(h)) => h,
        _ => Default::default(),
    };
    Some(pb::ComponentFact {
        component: Component::Broker.id().into(),
        running: RUNNING.into(),
        installed: i.version.to_string(),
        channel: i.origin.name().into(),
        blocked,
        command,
    })
}

/// Whether `o` may ask for `kind`: an update comes from the owner's updater or
/// a click, a relaunch from a click only. Keleustes checks the same.
fn may_ask(kind: &str, o: Option<&pb::HostOrigin>) -> bool {
    let Some(o) = o else { return false };
    let person = o.actor == "owner"
        && o.run_id.is_empty()
        && o.workflow_id.is_empty()
        && o.plan_id.is_empty();
    let click = o.surface.starts_with("fleet/") || o.surface.starts_with("fleet.host/");
    person && (click || (kind == UPDATE && o.surface == "updates.auto"))
}

fn check(a: &pb::HostAction) -> Result<()> {
    if off() {
        bail!("updates are off on this host ({ENV_OFF})");
    }
    if !may_ask(&a.kind, a.origin.as_ref()) {
        bail!("{} is not allowed from here", a.kind);
    }
    if a.params.get("component").map(String::as_str) != Some(Component::Broker.id()) {
        bail!("this host only updates its broker");
    }
    Ok(())
}

pub async fn update(b: &Broker, a: &pb::HostAction) -> Result<Done> {
    check(a)?;
    let want = a.params.get("version").map(String::as_str).unwrap_or("");
    let to = Version::parse(want)
        .filter(Version::stable)
        .context("version must be a release, such as v1.2.3")?;
    let sys = sys(b);
    let i = installed(b, &sys)
        .await
        .context("this is a development build, so it is not updated")?;
    if a.dry_run {
        return Ok(Done::Preview(
            json!({"from": i.version.to_string(), "to": to.to_string(), "channel": i.origin.name()}),
        ));
    }
    let lock = kls_update::lock::path().context("no home directory for the update lock")?;
    let _lock = kls_update::lock::take(&lock, LOCK_WAIT)
        .await?
        .context("another Vulnesis program is updating; try again later")?;
    let (r, held) = apply(&sys, &i, to).await?;
    if r["from"] != r["installed"] {
        let _ = b.audit.record(
            Fact::new("broker.updated")
                .with("version", r["installed"].as_str().unwrap_or(""))
                .with("mode", i.origin.name()),
        );
    }
    {
        let mut k = b.update.lock().await;
        // Looked at again for the next report, which goes out now.
        if held.is_some() {
            k.held = held;
        } else {
            k.at = None;
        }
    }
    b.report.notify_one();
    Ok(Done::Result(r))
}

/// Moves `i` towards `to`. A package manager decides which version there is,
/// and may be behind the releases for a while; a release binary goes to `to`.
async fn apply(
    sys: &dyn Sys,
    i: &Installed,
    to: Version,
) -> Result<(Value, Option<(String, String)>)> {
    let said = |installed: &Version, sha: &str, note: &str| {
        json!({
            "component": "broker", "from": i.version.to_string(),
            "installed": installed.to_string(), "channel": i.origin.name(),
            "sha256": sha, "note": note,
        })
    };
    if let Origin::Other { why, .. } = &i.origin {
        bail!("not updated automatically: {why}");
    }
    if i.version >= to {
        return Ok((said(&i.version, "", "already installed"), None));
    }
    let target = if matches!(i.origin, Origin::Release { .. }) {
        to
    } else {
        kls_update::refresh(sys, i).await?;
        match kls_update::available(sys, i).await? {
            Available::Update(v) => v,
            Available::Current => {
                let note = format!("{} does not have {to} yet", i.origin.name());
                return Ok((said(&i.version, "", &note), None));
            }
            Available::Manual { why, command, .. } => {
                return Ok((said(&i.version, "", &why), Some((why.clone(), command))));
            }
        }
    };
    let o = kls_update::install(sys, i, &target).await?;
    Ok((said(&o.to, &o.sha256, ""), None))
}

/// Waits for the work to end and leaves the broker refusing new requests.
/// The caller then signals [`Broker::relaunch`].
pub async fn relaunch(b: &Broker, a: &pb::HostAction) -> Result<Done> {
    check(a)?;
    let i = installed(b, &sys(b))
        .await
        .context("this is a development build, so it is not relaunched")?;
    let running = Version::parse(RUNNING).context("own version")?;
    if i.version <= running {
        bail!("{RUNNING} is running and no newer version is installed");
    }
    if a.dry_run {
        return Ok(Done::Preview(
            json!({"from": RUNNING, "to": i.version.to_string()}),
        ));
    }
    if !drain(&b.sup, &b.working, DRAIN).await {
        bail!("busy: requests or downloads are still running; nothing was stopped");
    }
    let _ = b
        .audit
        .record(Fact::new("broker.relaunched").with("version", i.version.to_string()));
    Ok(Done::Result(
        json!({"component": "broker", "from": RUNNING, "to": i.version.to_string()}),
    ))
}

fn busy(sup: &Supervisor, working: &AtomicU32) -> bool {
    working.load(Ordering::SeqCst) > 0
        || sup
            .all()
            .iter()
            .any(|s| s.stats.in_flight.load(Ordering::SeqCst) > 0)
}

/// Turns new requests away until those in flight are done. False, and open
/// again, when they take longer than `wait`.
async fn drain(sup: &Supervisor, working: &AtomicU32, wait: Duration) -> bool {
    sup.draining.store(true, Ordering::SeqCst);
    let until = Instant::now() + wait;
    while busy(sup, working) {
        if Instant::now() >= until {
            sup.draining.store(false, Ordering::SeqCst);
            return false;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    true
}

/// The path that leads to the installed broker.
pub async fn path(b: &Broker) -> Option<PathBuf> {
    b.update
        .lock()
        .await
        .installed
        .as_ref()
        .map(|i| i.path.clone())
        .or_else(kls_update::own_exe)
}

/// Replaces this process with `exe` and the arguments it was started with.
/// Returns only when that failed.
pub fn exec(exe: &Path) -> anyhow::Error {
    use std::os::unix::process::CommandExt;
    let e = std::process::Command::new(exe)
        .args(std::env::args_os().skip(1))
        .exec();
    anyhow::Error::new(e).context(format!("start {}", exe.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use kls_update::Ran;

    fn origin(surface: &str) -> pb::HostOrigin {
        pb::HostOrigin {
            actor: "owner".into(),
            surface: surface.into(),
            ..Default::default()
        }
    }

    #[test]
    fn only_a_click_relaunches() {
        let ok = |k, o: &pb::HostOrigin| may_ask(k, Some(o));
        for s in ["fleet/updates", "fleet.host/overview"] {
            assert!(ok(UPDATE, &origin(s)) && ok(RELAUNCH, &origin(s)), "{s}");
        }
        let auto = origin("updates.auto");
        assert!(ok(UPDATE, &auto) && !ok(RELAUNCH, &auto));
        for s in ["plan:1", "workflow:1", "a2a", ""] {
            assert!(!ok(UPDATE, &origin(s)) && !ok(RELAUNCH, &origin(s)), "{s}");
        }
        let run = pb::HostOrigin {
            run_id: "r1".into(),
            ..origin("fleet/updates")
        };
        assert!(!ok(UPDATE, &run) && !ok(RELAUNCH, &run));
        let other = pb::HostOrigin {
            actor: "agent".into(),
            ..origin("fleet/updates")
        };
        assert!(!ok(UPDATE, &other) && !ok(RELAUNCH, &other));
        assert!(!may_ask(UPDATE, None));
    }

    /// A model server whose one answer takes `secs`, streamed.
    async fn model(secs: u64) -> String {
        use axum::routing::{get, post};
        let app = axum::Router::new()
            .route("/v1/models", get(|| async { "{}" }))
            .route(
                "/v1/chat/completions",
                post(move || async move {
                    let parts = futures::stream::unfold(0, move |n| async move {
                        if n == 2 {
                            return None;
                        }
                        tokio::time::sleep(Duration::from_secs(n * secs)).await;
                        Some((Ok::<_, std::io::Error>(format!("part{n} ")), n + 1))
                    });
                    axum::body::Body::from_stream(parts)
                }),
            );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await });
        url
    }

    #[tokio::test]
    async fn a_stream_in_flight_finishes_and_new_requests_are_turned_away() {
        use crate::proxy;
        let d = tempfile::tempdir().unwrap();
        let (logs, _q) = crate::logs::LogHub::new(&d.path().join("logs"));
        let audit = crate::audit::Chain::open(&d.path().join("a.jsonl"), "h").unwrap();
        let audit = std::sync::Arc::new(audit);
        let dirs = crate::supervisor::Dirs {
            models: d.path().join("models"),
            cache: d.path().join("cache"),
            scratch: d.path().join("scratch"),
            state: d.path().join("state"),
        };
        let sup = Supervisor::new(logs.clone(), audit.clone(), dirs, None, Default::default());
        let mut profile = kls_llm_presets::seeds::all().remove(0);
        profile.served_model_name = "m".into();
        let key = "k".repeat(20);
        let server = sup
            .start(crate::supervisor::ServerSpec {
                provider_id: "p".into(),
                profile,
                managed: false,
                attach_url: Some(model(2).await),
                key_hashes: vec![proxy::key_hash(&key)],
                hf_token: None,
            })
            .await
            .unwrap();
        for _ in 0..100 {
            if sup.route("m").is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let (usage, _rx) = crate::usage::channel();
        let nonces = std::sync::Arc::new(crate::nonce::Issuer::new([7; 32]));
        let p = proxy::Proxy::new(sup.clone(), nonces, usage, logs, audit, "n".into());
        let mut h = http::HeaderMap::new();
        h.insert("authorization", format!("Bearer {key}").parse().unwrap());
        let ask = || {
            let body = bytes::Bytes::from_static(br#"{"model":"m","stream":true}"#);
            proxy::handle(&p, http::Method::POST, "/v1/chat/completions", &h, body)
        };
        let open = ask().await;
        assert_eq!(open.status(), 200);
        assert_eq!(server.stats.in_flight.load(Ordering::SeqCst), 1);
        let read = tokio::spawn(axum::body::to_bytes(open.into_body(), 4096));

        // Too short a wait: nothing is cut off and the door opens again.
        let none = AtomicU32::new(0);
        assert!(!drain(&sup, &none, Duration::from_millis(300)).await);
        assert!(!sup.draining.load(Ordering::SeqCst));

        let (done, refused) = tokio::join!(drain(&sup, &none, Duration::from_secs(20)), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            ask().await
        });
        assert!(done);
        assert_eq!(refused.status(), 503);
        assert!(refused.headers().contains_key("retry-after"));
        assert_eq!(&read.await.unwrap().unwrap()[..], b"part0 part1 ");
        assert_eq!(server.stats.in_flight.load(Ordering::SeqCst), 0);

        // A download holds a relaunch too.
        assert!(!drain(&sup, &AtomicU32::new(1), Duration::ZERO).await);
    }

    /// A Homebrew whose tap offers `offer`, pinned or not.
    struct Brew {
        offer: &'static str,
        pinned: bool,
        now: std::sync::Mutex<String>,
    }

    #[async_trait]
    impl Sys for Brew {
        fn os(&self) -> &str {
            "linux"
        }
        async fn run(&self, argv: &[String], _: &[(&str, &str)], _: Duration) -> Result<Ran> {
            let out = match argv[1].as_str() {
                "--version" => format!("kls-broker {}", self.now.lock().unwrap()),
                "info" => json!({"formulae": [{"versions": {"stable": self.offer}, "pinned": self.pinned}]}).to_string(),
                "upgrade" => {
                    *self.now.lock().unwrap() = self.offer.into();
                    String::new()
                }
                _ => String::new(),
            };
            Ok(Ran { code: Some(0), out })
        }
        async fn fetch(&self, _: &str, _: usize) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
        async fn redirect(&self, _: &str) -> Result<Option<String>> {
            Ok(None)
        }
        async fn download(&self, _: &str, _: &Path) -> Result<String> {
            bail!("no downloads here")
        }
    }

    async fn run(offer: &'static str, pinned: bool) -> (Value, Option<(String, String)>) {
        let sys = Brew {
            offer,
            pinned,
            now: std::sync::Mutex::new("0.4.0".into()),
        };
        let i = Installed {
            component: Component::Broker,
            path: "/p/opt/keleustes/bin/kls-broker".into(),
            version: Version::parse("0.4.0").unwrap(),
            origin: Origin::Brew {
                prefix: "/p".into(),
            },
        };
        apply(&sys, &i, Version::parse("0.5.0").unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn the_channel_decides_which_version_there_is() {
        let (r, held) = run("0.5.0", false).await;
        assert_eq!((&r["installed"], held), (&json!("0.5.0"), None));
        // The tap follows a release within the half hour: no failure.
        let (r, held) = run("0.4.0", false).await;
        assert_eq!(r["installed"], "0.4.0");
        assert!(r["note"].as_str().unwrap().contains("does not have 0.5.0"));
        assert!(held.is_none());
        let (r, held) = run("0.5.0", true).await;
        assert_eq!(r["installed"], "0.4.0");
        assert!(held.unwrap().0.contains("pin"));
    }
}
