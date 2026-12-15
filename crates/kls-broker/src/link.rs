//! The broker's connection to Keleustes: one mTLS channel carrying
//! `Node.Link` (Hello, advert, heartbeats, the status frame every 5 s and on
//! change), `Host.Report`, `Host.Actions` with `Host.Progress`, `Broker.Logs`,
//! `Sessions.Audit` and `Broker.Relay`. When any of them ends the whole set
//! is torn down and redialled with backoff; log lines spill to disk
//! meanwhile.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use kls_proto::v1 as pb;
use pb::node_frame::Body as NB;
use pb::server_frame::Body as SB;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::Channel;

use crate::Broker;
use crate::identity::Joined;
use crate::logs::LogQueue;
use crate::proxy::Proxy;

/// The host audit stream id the broker's chain uploads under.
pub fn audit_stream(node_id: &str) -> String {
    format!(
        "broker-{}",
        node_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(64)
            .collect::<String>()
    )
}

/// What Keleustes answers a node it no longer knows as joined. Said when a
/// revoked node dials again, so one revoked while offline learns it too.
fn says_revoked(s: &tonic::Status) -> bool {
    s.code() == tonic::Code::PermissionDenied && s.message() == "node revoked"
}

/// Runs until Keleustes revokes this broker, and returns its reason.
pub async fn run(b: Arc<Broker>, joined: Joined, proxy: Proxy, logq: LogQueue) -> String {
    let logq = Arc::new(tokio::sync::Mutex::new(logq));
    let mut backoff = Duration::from_secs(1);
    let mut seen: HashSet<String> = HashSet::new();
    let readiness = kls_scan::reporter::shared();
    loop {
        let started = std::time::Instant::now();
        match joined.channel().await {
            Ok(ch) => {
                tracing::info!("linked to {}", joined.node.server_name);
                let out = session(&b, &joined, ch, &proxy, &logq, &mut seen, &readiness).await;
                match out {
                    Ok(Ended::Revoked(r)) => return r,
                    Err(e) if e.downcast_ref().is_some_and(says_revoked) => {
                        return "node revoked".into();
                    }
                    Ok(Ended::Closed) => tracing::warn!("link closed"),
                    Err(e) => tracing::warn!("link: {e:#}"),
                }
            }
            Err(e) => tracing::warn!("dial: {e:#}"),
        }
        logq.lock().await.spill_queued();
        if started.elapsed() > Duration::from_secs(60) {
            backoff = Duration::from_secs(1);
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(60));
    }
}

enum Ended {
    Revoked(String),
    Closed,
}

async fn session(
    b: &Arc<Broker>,
    joined: &Joined,
    ch: Channel,
    proxy: &Proxy,
    logq: &Arc<tokio::sync::Mutex<LogQueue>>,
    seen: &mut HashSet<String>,
    readiness: &kls_scan::reporter::Shared,
) -> Result<Ended> {
    let mut node = pb::node_client::NodeClient::new(ch.clone());
    let mut host = pb::host_client::HostClient::new(ch.clone());
    let broker = pb::broker_client::BrokerClient::new(ch.clone());
    let sessions = pb::sessions_client::SessionsClient::new(ch.clone());

    let (tx, rx) = mpsc::channel::<pb::NodeFrame>(64);
    tx.send(pb::NodeFrame {
        body: Some(NB::Hello(pb::Hello {
            resume_after: 0,
            belai_version: format!("kls-broker {}", env!("CARGO_PKG_VERSION")),
            kind: "broker".into(),
        })),
        ..Default::default()
    })
    .await?;
    tx.send(pb::NodeFrame {
        body: Some(NB::Host(crate::identity::advert(b.caps().await))),
        ..Default::default()
    })
    .await?;
    let mut down = node.link(ReceiverStream::new(rx)).await?.into_inner();

    let _ = host.report(inventory(b).await).await;

    // Readiness: this machine's repositories, CI tools, forge sign-in and
    // signing, reported to Keleustes while the broker owns the machine (it
    // stays to heartbeats when Keleustes itself runs here). A server too old
    // for it, or a failed scan, never takes the link down.
    let readiness_task = {
        let ch = ch.clone();
        let st = readiness.clone();
        tokio::spawn(async move {
            let o = kls_scan::reporter::ReporterOpts {
                reporter: "broker".into(),
                version: env!("CARGO_PKG_VERSION").into(),
            };
            loop {
                if let Err(e) =
                    kls_scan::reporter::run_over(ch.clone(), st.clone(), o.clone()).await
                {
                    tracing::debug!("readiness: {e:#}");
                }
                tokio::time::sleep(Duration::from_secs(300)).await;
            }
        })
    };

    // Status and heartbeat.
    let status_task = {
        let b = b.clone();
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut beat = tokio::time::interval(Duration::from_secs(15));
            let mut status = tokio::time::interval(Duration::from_secs(5));
            let mut probe = tokio::time::interval(Duration::from_secs(30));
            loop {
                tokio::select! {
                    _ = beat.tick() => {
                        if tx.send(pb::NodeFrame { body: Some(NB::Heartbeat(pb::Heartbeat { sent_at_ms: crate::nonce::now_ms() })), ..Default::default() }).await.is_err() { return; }
                        continue;
                    }
                    _ = probe.tick() => {
                        let root = b.paths.root.clone();
                        crate::probe::refresh(&mut *b.machine.write().await, &root).await;
                        continue;
                    }
                    _ = status.tick() => {}
                    _ = b.sup.changed.notified() => {}
                }
                if tx
                    .send(pb::NodeFrame {
                        body: Some(NB::BrokerStatus(b.status().await)),
                        ..Default::default()
                    })
                    .await
                    .is_err()
                {
                    return;
                }
            }
        })
    };

    // Host inventory every 60 s.
    let report_task = {
        let b = b.clone();
        let mut host = host.clone();
        tokio::spawn(async move {
            let mut t = tokio::time::interval(Duration::from_secs(60));
            t.tick().await;
            loop {
                tokio::select! {
                    _ = t.tick() => {}
                    _ = b.report.notified() => {}
                }
                if host.report(inventory(&b).await).await.is_err() {
                    return;
                }
            }
        })
    };

    // Host actions.
    let (utx, mut urx) = mpsc::channel::<pb::HostActionUpdate>(256);
    let progress_task = {
        let mut host = host.clone();
        tokio::spawn(async move {
            while let Some(u) = urx.recv().await {
                if let Err(e) = host.progress(u).await {
                    tracing::warn!("progress: {}", e.message());
                }
            }
        })
    };
    let mut actions = host
        .actions(pb::HostActionsRequest {
            belai_version: format!("kls-broker {}", env!("CARGO_PKG_VERSION")),
        })
        .await?
        .into_inner();

    // Audit upload every 10 s.
    let audit_task = {
        let b = b.clone();
        let mut sessions = sessions.clone();
        let stream_id = audit_stream(&joined.node.node_id);
        tokio::spawn(async move {
            let mut t = tokio::time::interval(Duration::from_secs(10));
            loop {
                t.tick().await;
                let head = match sessions
                    .audit_head(pb::AuditStreamRequest {
                        stream_id: stream_id.clone(),
                    })
                    .await
                {
                    Ok(h) => h.into_inner().last_index,
                    Err(_) => return,
                };
                let events = b.audit.since(head);
                for chunk in events.chunks(200) {
                    let lines = chunk
                        .iter()
                        .map(|e| pb::AuditLine {
                            index: e.seq as u64,
                            at_ms: e.at,
                            kind: e.kind.clone(),
                            json: serde_json::to_string(e).unwrap_or_default(),
                        })
                        .collect();
                    if sessions
                        .audit(pb::AuditBatch {
                            session_id: String::new(),
                            lines,
                            stream_id: stream_id.clone(),
                        })
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }
        })
    };

    // Relay.
    let relay_task = {
        let proxy = proxy.clone();
        let mut broker = broker.clone();
        tokio::spawn(async move {
            if let Err(e) = crate::relay::run(proxy, &mut broker).await {
                tracing::warn!("relay: {e:#}");
            }
        })
    };

    // Logs: the queue stays in the Arc when the task is aborted.
    let mut log_task = {
        let mut broker = broker.clone();
        let logq = logq.clone();
        tokio::spawn(async move {
            let mut q = logq.lock().await;
            upload_logs(&mut broker, &mut q).await
        })
    };

    let result = loop {
        tokio::select! {
            f = down.message() => match f {
                Ok(Some(f)) => match f.body {
                    Some(SB::Revoked(r)) => break Ok(Ended::Revoked(r.reason)),
                    Some(SB::Welcome(w)) => tracing::info!("welcome from {} as {}", w.server_name, w.node_id),
                    _ => {}
                },
                Ok(None) => break Ok(Ended::Closed),
                Err(e) => break Err(anyhow::Error::new(e).context("link")),
            },
            a = actions.message() => match a {
                Ok(Some(a)) => {
                    // Replays after a reconnect are de-duplicated by id.
                    if seen.insert(a.id.clone()) {
                        tokio::spawn(crate::actions::run(b.clone(), a, utx.clone()));
                    }
                }
                Ok(None) => break Ok(Ended::Closed),
                Err(e) => break Err(anyhow::Error::new(e).context("actions")),
            },
            r = &mut log_task => {
                break match r { Ok(r) => r.map(|_| Ended::Closed), Err(e) => Err(anyhow!("logs task: {e}")) };
            }
        }
    };
    log_task.abort();
    for t in [
        status_task,
        readiness_task,
        report_task,
        progress_task,
        audit_task,
        relay_task,
    ] {
        t.abort();
    }
    result
}

/// Sends log batches on one client stream until it fails.
async fn upload_logs(
    broker: &mut pb::broker_client::BrokerClient<Channel>,
    q: &mut LogQueue,
) -> Result<()> {
    loop {
        let batch = q.next_batch(Duration::from_secs(2)).await;
        if batch.is_empty() {
            continue;
        }
        let msg = pb::LogBatch {
            lines: batch.iter().map(|l| l.to_pb()).collect(),
        };
        match broker.logs(tokio_stream::once(msg)).await {
            Ok(_) => {}
            Err(e) => {
                q.spill(&batch);
                return Err(anyhow!("logs: {}", e.message()));
            }
        }
    }
}

/// The host inventory a broker reports: itself as its one product, the
/// action kinds it runs and its runtimes as tools.
pub async fn inventory(b: &Broker) -> pb::HostInventory {
    let fact = crate::update::fact(b).await;
    let me = pb::ProductStatus {
        product: "broker".into(),
        state: "active".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        install_method: fact.as_ref().map(|f| f.channel.clone()).unwrap_or_default(),
        running: true,
        probed_at_ms: crate::nonce::now_ms(),
        ..Default::default()
    };
    let components = fact.into_iter().collect();
    let updates = !crate::update::off();
    let m = b.machine.read().await;
    pb::HostInventory {
        at_ms: crate::nonce::now_ms(),
        products: vec![me],
        tools: m
            .runtimes
            .iter()
            .map(|r| pb::ToolFact {
                name: r.id.clone(),
                version: r.version.clone(),
                ok: r.installed,
                note: r.runner.clone(),
            })
            .collect(),
        components,
        manage: Some(pb::HostManage {
            host_actions: crate::actions::KINDS
                .iter()
                .filter(|(_, c)| updates || *c != crate::actions::Class::Update)
                .map(|(k, _)| k.to_string())
                .collect(),
            manage_level: "provision".into(),
            manage_shell: false,
        }),
        sandbox: Some(pb::SandboxFact {
            ..Default::default()
        }),
        ..Default::default()
    }
}
