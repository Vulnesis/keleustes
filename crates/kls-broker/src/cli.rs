//! `kls-broker` command line (Unix). See docs/local-llm.md.

use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use kls_broker::{
    Broker, Paths, actions, audit, download, identity, link, logs, nonce, probe, proxy, supervisor,
    usage,
};
use kls_llm_presets::{LaunchProfile, seeds};

#[derive(Parser)]
#[command(
    name = "kls-broker",
    version,
    about = "Keleustes local model server broker"
)]
struct Cli {
    /// Data directory (default: $KLS_BROKER_HOME or ~/.local/share/kls-broker).
    #[arg(long, global = true)]
    data: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Join Keleustes with a broker token read from stdin.
    Join {
        /// Read the token from this file instead of stdin.
        #[arg(long)]
        token_file: Option<PathBuf>,
        /// Join even when this data directory is joined to another Keleustes
        /// (that enrollment stops working).
        #[arg(long)]
        replace: bool,
    },
    /// Run the broker: link to Keleustes and serve OpenAI clients.
    Run {
        /// Address the OpenAI proxy listens on.
        #[arg(long, default_value = "127.0.0.1:18090")]
        listen: String,
    },
    /// Serve one launch profile without Keleustes (testing, a standalone box).
    Serve {
        /// A built-in profile id (see `kls-broker profiles`).
        #[arg(long, conflicts_with = "profile")]
        seed: Option<String>,
        /// A launch profile JSON file.
        #[arg(long)]
        profile: Option<PathBuf>,
        /// Client key the proxy accepts (read from $KLS_BROKER_KEY if unset).
        #[arg(long, env = "KLS_BROKER_KEY", hide_env_values = true)]
        key: String,
        #[arg(long, default_value = "127.0.0.1:18090")]
        listen: String,
        /// Run the server inside bubblewrap.
        #[arg(long)]
        sandbox: bool,
    },
    /// Print the runtime presets as JSON.
    Presets,
    /// Print the built-in launch profiles as JSON.
    Profiles,
    /// Print the command a profile would run.
    Plan {
        #[arg(long)]
        seed: Option<String>,
        #[arg(long)]
        profile: Option<PathBuf>,
        #[arg(long, default_value_t = 18080)]
        port: u16,
    },
    /// Probe GPUs, memory, runtimes and the sandbox, as JSON.
    Probe,
    /// Fetch a model card (cached for a day).
    Card {
        repo: String,
        #[arg(long, default_value = "main")]
        revision: String,
        #[arg(long)]
        force: bool,
    },
    /// Download one artifact of a model into the models directory.
    Pull {
        repo: String,
        #[arg(long, default_value = "main")]
        revision: String,
        /// gguf, awq, gptq, fp8 or bf16.
        #[arg(long, default_value = "gguf")]
        format: String,
        #[arg(long, default_value = "")]
        quant: String,
    },
    /// Print the version.
    Version,
    /// Version, join state and service state, as JSON with --json.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Run the broker as this user's service (systemd user unit or launchd
    /// agent).
    Service {
        #[command(subcommand)]
        cmd: ServiceCmd,
    },
}

#[derive(Subcommand)]
enum ServiceCmd {
    /// Write and start the service (needs a joined broker).
    Install {
        /// Address the OpenAI proxy listens on (default: what the installed
        /// service has, else 127.0.0.1:18090).
        #[arg(long)]
        listen: Option<String>,
    },
    /// Start the installed service.
    Start,
    /// Stop the service and its model servers. It starts again at the next
    /// login.
    Stop {
        /// Do not load the same models when it starts again.
        #[arg(long)]
        forget: bool,
    },
    /// Stop the service and remove its definition.
    Uninstall,
    /// Print the service state.
    Status,
}

fn load_profile(seed: Option<&str>, file: Option<&PathBuf>) -> Result<LaunchProfile> {
    if let Some(s) = seed {
        return seeds::all()
            .into_iter()
            .find(|p| p.id == s)
            .with_context(|| format!("no built-in profile {s}; see `kls-broker profiles`"));
    }
    if let Some(f) = file {
        let p: LaunchProfile =
            serde_json::from_slice(&std::fs::read(f)?).context("profile JSON")?;
        p.validate()?;
        return Ok(p);
    }
    bail!("give --seed or --profile")
}

struct Built {
    broker: Arc<Broker>,
    queue: logs::LogQueue,
    usage_rx: tokio::sync::mpsc::Receiver<usage::Usage>,
    usage_tx: tokio::sync::mpsc::Sender<usage::Usage>,
}

async fn build(paths: Paths) -> Result<Built> {
    std::fs::create_dir_all(&paths.root)?;
    let (hub, queue) = logs::LogHub::new(&paths.logs());
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(hub.clone())
        .with_ansi(false)
        .init();
    let host = identity::hostname();
    let chain = Arc::new(audit::Chain::open(&paths.audit(), &host)?);
    let machine = probe::machine(&paths.root).await;
    let dirs = supervisor::Dirs {
        models: paths.models(),
        cache: paths.cache(),
        scratch: paths.scratch(),
        state: paths.state(),
    };
    let sup = supervisor::Supervisor::new(
        hub.clone(),
        chain.clone(),
        dirs,
        machine.bwrap.clone(),
        machine.devices.clone(),
    );
    let (usage_tx, usage_rx) = usage::channel();
    let broker = Arc::new(Broker {
        cards: download::CardCache::new(paths.cards()),
        paths,
        logs: hub,
        audit: chain,
        sup,
        machine: tokio::sync::RwLock::new(machine),
        downloads: Mutex::new(HashMap::new()),
        specs: Mutex::new(HashMap::new()),
        proxy_url: Mutex::new(String::new()),
        quit: tokio::sync::Notify::new(),
        relaunch: tokio::sync::Notify::new(),
        report: tokio::sync::Notify::new(),
        working: Default::default(),
        update: Default::default(),
        hub_base: download::HF_BASE.into(),
    });
    let _ = broker
        .audit
        .record(audit::Fact::new("broker.started").with("version", env!("CARGO_PKG_VERSION")));
    Ok(Built {
        broker,
        queue,
        usage_rx,
        usage_tx,
    })
}

async fn serve_proxy(
    b: &Arc<Broker>,
    listen: &str,
    usage_tx: tokio::sync::mpsc::Sender<usage::Usage>,
    node_id: String,
) -> Result<proxy::Proxy> {
    let secret = kls_broker::nonce_secret(&b.paths.secret())?;
    let p = proxy::Proxy::new(
        b.sup.clone(),
        Arc::new(nonce::Issuer::new(secret)),
        usage_tx,
        b.logs.clone(),
        b.audit.clone(),
        node_id,
    );
    let l = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("listen on {listen}"))?;
    let addr = l.local_addr()?;
    let shown = if addr.ip().is_unspecified() {
        format!("http://{}:{}", identity::hostname(), addr.port())
    } else {
        format!("http://{addr}")
    };
    *b.proxy_url.lock().unwrap() = shown.clone();
    tracing::info!("OpenAI proxy on {shown}/v1");
    let app = p.clone().router();
    tokio::spawn(async move {
        if let Err(e) = axum::serve(l, app).await {
            tracing::error!("proxy: {e}");
        }
    });
    Ok(p)
}

async fn shutdown(b: &Arc<Broker>) {
    let (_, left) = b.sup.close().await;
    if !left.is_empty() {
        tracing::error!("still running: {}", left.join(", "));
    }
}

/// Ctrl-C, or the TERM that `systemctl stop`, launchd and `kill` send. Without
/// the TERM arm the broker died with its servers still running: a container
/// outlived its engine client and blocked the next start.
async fn stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[tokio::main]
pub async fn main() -> Result<()> {
    // Where this binary is, before an update can move it.
    let _ = kls_update::own_exe();
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cli = Cli::parse();
    let paths = Paths::new(cli.data.clone().unwrap_or_else(Paths::default_root));
    match cli.cmd {
        Cmd::Pull {
            repo,
            revision,
            format,
            quant,
        } => {
            let cache = download::CardCache::new(paths.cards());
            let hub = download::Hub::huggingface(std::env::var("HF_TOKEN").ok());
            let (card, _) = cache.fetch(&hub, &repo, &revision, false).await?;
            let fmt: kls_llm_presets::ArtifactFormat =
                serde_json::from_value(serde_json::json!(format)).context("format")?;
            let art = card
                .artifacts
                .iter()
                .find(|a| {
                    a.repo == repo
                        && a.format == fmt
                        && (quant.is_empty() || a.quant.eq_ignore_ascii_case(&quant))
                })
                .context("no such artifact on the card")?;
            let files = download::files_for(&card, art);
            let dest = download::model_dir(&paths.models(), &repo, &card.revision)?;
            let total: u64 = files.iter().map(|f| f.size).sum();
            eprintln!(
                "pulling {} files, {total} bytes into {}",
                files.len(),
                dest.display()
            );
            let last = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let progress: download::Progress = Arc::new(move |done, total| {
                let pct = (done * 100).checked_div(total).unwrap_or(0);
                if last.swap(pct, std::sync::atomic::Ordering::Relaxed) != pct {
                    eprintln!("{pct}%");
                }
            });
            hub.pull(
                &repo,
                &card.revision,
                &files,
                &dest,
                progress,
                Arc::default(),
            )
            .await?;
            for f in &files {
                println!("{}", dest.join(&f.name).display());
            }
        }
        Cmd::Version => println!("kls-broker {}", env!("CARGO_PKG_VERSION")),
        Cmd::Status { json } => {
            let joined = identity::Joined::load(&paths.identity()).ok();
            let state = kls_broker::service::this_host(&kls_broker::service::Exec).state();
            let v = serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "joined": joined.is_some(),
                "node_id": joined.as_ref().map(|j| j.node.node_id.clone()),
                "server_name": joined.as_ref().map(|j| j.node.server_name.clone()),
                "service": state,
            });
            if json {
                println!("{v}");
            } else {
                println!("kls-broker {}", env!("CARGO_PKG_VERSION"));
                match &joined {
                    Some(j) => {
                        println!("joined {} as broker {}", j.node.server_name, j.node.node_id)
                    }
                    None => println!("not joined"),
                }
                println!(
                    "service: {}",
                    serde_json::to_value(state)?.as_str().unwrap_or("")
                );
            }
        }
        Cmd::Service { cmd } => {
            let m = kls_broker::service::this_host(&kls_broker::service::Exec);
            match cmd {
                ServiceCmd::Install { listen } => {
                    identity::Joined::load(&paths.identity())?;
                    std::fs::create_dir_all(&paths.root)?;
                    let exe =
                        kls_broker::service::stable_exe(&std::env::current_exe()?.canonicalize()?);
                    let data = paths.root.canonicalize()?;
                    let listen = listen
                        .or_else(|| m.listen())
                        .unwrap_or_else(|| kls_broker::service::LISTEN.into());
                    let f = m.install(&exe, &data, &listen)?;
                    println!("installed {}", f.display());
                    if std::env::consts::OS == "linux" {
                        eprintln!("To keep it running after you log out: loginctl enable-linger");
                    }
                }
                ServiceCmd::Start => {
                    m.start()?;
                    println!("started");
                }
                ServiceCmd::Stop { forget } => {
                    m.stop()?;
                    if forget && paths.servers().exists() {
                        identity::write_private(&paths.servers(), b"[]")?;
                    }
                    println!("stopped");
                }
                ServiceCmd::Uninstall => {
                    m.uninstall()?;
                    println!("removed");
                }
                ServiceCmd::Status => println!(
                    "{}",
                    serde_json::to_value(m.state())?.as_str().unwrap_or("")
                ),
            }
        }
        Cmd::Presets => {
            let v: Vec<_> = kls_llm_presets::preset::PRESETS.iter().collect();
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::Profiles => println!("{}", serde_json::to_string_pretty(&seeds::all())?),
        Cmd::Plan {
            seed,
            profile,
            port,
        } => {
            let p = load_profile(seed.as_deref(), profile.as_ref())?;
            // As the supervisor would run it: a pulled model from its copy.
            let p = kls_broker::download::localize(&paths.models(), &p).unwrap_or(p);
            let spec = if p.sandbox == kls_llm_presets::SandboxMode::Bwrap {
                probe::probe_bwrap().await
            } else {
                None
            };
            let ctx = kls_llm_presets::profile::PlanContext {
                host: "127.0.0.1".into(),
                port,
                sandbox: spec.map(|bwrap| kls_llm_presets::BwrapSpec {
                    bwrap,
                    read_only: vec![],
                    writable: vec![],
                    hidden: vec![],
                    gpu: kls_llm_presets::GpuDevices::detect(),
                    chdir: None,
                }),
                hf_cache: Some(paths.cache().join("huggingface").display().to_string()),
            };
            println!("{}", p.plan(&ctx)?.display());
        }
        Cmd::Probe => println!(
            "{}",
            serde_json::to_string_pretty(&probe::machine(&paths.root).await)?
        ),
        Cmd::Card {
            repo,
            revision,
            force,
        } => {
            let cache = download::CardCache::new(paths.cards());
            let hub = download::Hub::huggingface(std::env::var("HF_TOKEN").ok());
            let (card, cached) = cache.fetch(&hub, &repo, &revision, force).await?;
            let mut v = serde_json::to_value(&card)?;
            v["readme"] = serde_json::json!(format!("{} bytes", card.readme.len()));
            v["cached"] = serde_json::json!(cached);
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::Join {
            token_file,
            replace,
        } => {
            let token = match token_file {
                Some(f) => std::fs::read_to_string(f)?,
                None => {
                    let mut s = String::new();
                    std::io::stdin().read_to_string(&mut s)?;
                    s
                }
            };
            let m = probe::machine(&paths.root).await;
            let node = identity::join(
                &paths.identity(),
                token.trim(),
                kls_broker::caps_for(&m, ""),
                replace,
            )
            .await?;
            println!("joined {} as broker {}", node.server_name, node.node_id);
            println!("next: kls-broker run");
        }
        Cmd::Run { listen } => {
            let joined = identity::Joined::load(&paths.identity())?;
            let built = build(paths).await?;
            let b = built.broker.clone();
            tokio::spawn(usage::drain(built.usage_rx, b.logs.clone()));
            let p = serve_proxy(&b, &listen, built.usage_tx, joined.node.node_id.clone()).await?;
            for spec in actions::load_specs(&b) {
                b.specs
                    .lock()
                    .unwrap()
                    .insert(spec.provider_id.clone(), spec.clone());
                if let Err(e) = b.sup.start(spec).await {
                    tracing::warn!("restore server: {e:#}");
                }
            }
            tokio::select! {
                // Only a revocation ends the link. The exit is clean: a
                // failure would have systemd start the broker, and its
                // models, again.
                why = link::run(b.clone(), joined, p, built.queue) => {
                    tracing::error!("Keleustes revoked this broker ({why}); stopping its servers");
                    actions::release(&b).await;
                    kls_broker::service::leave_launchd();
                }
                _ = b.quit.notified() => {
                    tracing::info!("stopped by Keleustes");
                    kls_broker::service::leave_launchd();
                }
                _ = b.relaunch.notified() => {
                    // The saved servers stay: the new version starts them.
                    shutdown(&b).await;
                    let exe = kls_broker::update::path(&b).await.context("own path")?;
                    tracing::info!("starting {}", exe.display());
                    // A failure exit has the service manager start the broker.
                    return Err(kls_broker::update::exec(&exe));
                }
                _ = stop_signal() => { shutdown(&b).await; }
            }
        }
        Cmd::Serve {
            seed,
            profile,
            key,
            listen,
            sandbox,
        } => {
            if key.len() < 16 {
                bail!("--key must be at least 16 characters");
            }
            let mut p = load_profile(seed.as_deref(), profile.as_ref())?;
            if sandbox {
                p.sandbox = kls_llm_presets::SandboxMode::Bwrap;
            }
            let built = build(paths).await?;
            let b = built.broker.clone();
            tokio::spawn(usage::drain(built.usage_rx, b.logs.clone()));
            // Standalone: the model server's lines go to stderr (the broker's
            // own already do, through tracing).
            tokio::spawn(async move {
                let mut q = built.queue;
                loop {
                    for l in q.next_batch(std::time::Duration::from_secs(1)).await {
                        if l.source != "broker" {
                            eprintln!("[{}] {}", l.source, l.text);
                        }
                    }
                }
            });
            let px = serve_proxy(&b, &listen, built.usage_tx, "standalone".into()).await?;
            let spec = supervisor::ServerSpec {
                provider_id: "local".into(),
                key_hashes: vec![proxy::key_hash(&key)],
                hf_token: std::env::var("HF_TOKEN").ok(),
                profile: p,
                managed: true,
                attach_url: None,
            };
            b.sup.start(spec).await?;
            let _ = px;
            stop_signal().await;
            shutdown(&b).await;
        }
    }
    Ok(())
}
