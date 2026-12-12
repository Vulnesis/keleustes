//! Whether Keleustes can run anything now, and bringing belai and the model
//! broker on this machine back when they are gone.
//!
//! - **State** ([`state`]): work needs a host that runs `belai rc`, on this
//!   machine or any other, or a harness Keleustes runs itself (kls-local).
//!   belai's host needs a model: a provider it has a
//!   key for, a key in the vault it may get, or a local model served by a
//!   broker. [`look`] reads the facts; the window shows the answer.
//! - **Recovery** ([`keep`]): the start-up runs of [`bootstrap`] and
//!   [`broker`], again after 1, 5, 15 and then every 60 minutes while they
//!   are needed. They decide as they do at start-up: the settings, a revoked
//!   node, another Keleustes's and a broker the owner stopped stand.

use crate::Core;
use crate::belai::bootstrap::{self, BootstrapStatus, JoinMinter, Trigger, setting_on};
use crate::llm::bootstrap as broker;
use crate::llm::status::BrokerStatus;
use anyhow::Result;
use kls_store::{Node, now_ms};
use std::time::Duration;

/// How long belai may take to link after it starts.
const LINK_GRACE_MS: i64 = 60_000;
const TICK: Duration = Duration::from_secs(15);
const MINUTE_MS: i64 = 60_000;
const WAITS_MS: [i64; 4] = [MINUTE_MS, 5 * MINUTE_MS, 15 * MINUTE_MS, 60 * MINUTE_MS];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum State {
    /// Work can run, or nobody has looked yet.
    #[default]
    Ready,
    /// Something is being started. What, in one line.
    Recovering(String),
    /// No host runs belai.
    NoHarness {
        /// Why belai here does not, in one line. Empty: unknown.
        why: String,
        /// The node belai here was before it was revoked.
        rejoin: Option<String>,
    },
    /// belai has no provider, and no broker is online. `here`: one can run
    /// on this machine.
    NoBroker { here: bool },
    /// The only model is still on its way.
    ModelLoading,
    /// belai has no provider, and no broker serves a model.
    NoModel,
}

/// A vault key belai could be granted: the nodes it is kept to, or none.
pub type KeyNodes = Vec<String>;

pub struct Facts<'a> {
    pub now: i64,
    pub nodes: &'a [Node],
    pub online: &'a [String],
    pub belai: &'a BootstrapStatus,
    pub broker: &'a broker::Status,
    pub keys: &'a [KeyNodes],
    /// What each broker last reported.
    pub brokers: &'a [(String, BrokerStatus)],
}

/// A provider whose name says nothing about a model being there: a broker's,
/// or one that needs no key, which belai lists on every host.
fn local(provider: &str) -> bool {
    provider.starts_with("local-") || ["llama-server", "ollama"].contains(&provider)
}

pub fn state(f: &Facts<'_>) -> State {
    let up = |kind: &str| -> Vec<&Node> {
        f.nodes
            .iter()
            .filter(|n| n.kind == kind && n.revoked_at.is_none() && f.online.contains(&n.id))
            .collect()
    };
    let hosts: Vec<&Node> = up("node")
        .into_iter()
        .filter(|n| n.host.capabilities.remote_control)
        .collect();
    if hosts.is_empty() {
        // A harness Keleustes runs itself (kls-local) has its own models.
        let able = |n: &&Node| n.host.harnesses.iter().any(|h| h.launchable());
        let mut own = up("node").into_iter();
        if own.any(|n| n.host.capabilities.harness_only && able(&n)) {
            return State::Ready;
        }
        return no_host(f.belai, f.now);
    }
    let has_key = |n: &Node| {
        n.host.capabilities.providers.iter().any(|p| !local(p))
            || f.keys.iter().any(|k| k.is_empty() || k.contains(&n.id))
    };
    if hosts.iter().any(|n| has_key(n)) {
        return State::Ready;
    }
    let brokers = up("broker");
    if brokers.is_empty() {
        return match f.broker.phase {
            broker::Phase::Working => State::Recovering(f.broker.message.clone()),
            p => State::NoBroker {
                here: p != broker::Phase::Unsupported,
            },
        };
    }
    let reports: Vec<&BrokerStatus> = f
        .brokers
        .iter()
        .filter(|(id, _)| brokers.iter().any(|n| n.id == *id))
        .map(|(_, s)| s)
        .collect();
    let any = |states: &[&str]| {
        let mut servers = reports.iter().flat_map(|r| &r.servers);
        servers.any(|s| states.contains(&s.state.as_str()))
    };
    if any(&["ready", "degraded"]) {
        State::Ready
    } else if any(&["starting", "loading"]) {
        State::ModelLoading
    } else {
        State::NoModel
    }
}

fn no_host(belai: &BootstrapStatus, now: i64) -> State {
    if belai.busy() {
        return State::Recovering(belai.message.clone());
    }
    if belai.at_ms == 0 {
        return State::Recovering("Looking for belai on this machine…".into());
    }
    let linking = belai.rc_running && !belai.revoked;
    if linking && now - belai.at_ms < LINK_GRACE_MS {
        return State::Recovering("belai is connecting…".into());
    }
    State::NoHarness {
        why: if linking {
            "belai rc runs on this machine but is not connected".into()
        } else {
            belai.message.clone()
        },
        rejoin: (belai.revoked && !belai.node_id.is_empty()).then(|| belai.node_id.clone()),
    }
}

/// [`state`] of this Keleustes now.
pub async fn look(core: &Core, nodes: &[Node], online: &[String]) -> Result<State> {
    let store = core.store();
    let now = now_ms();
    let models: Vec<String> = store.providers().await?.into_iter().map(|p| p.id).collect();
    let keys: Vec<KeyNodes> = store
        .vault_secrets()
        .await?
        .into_iter()
        .filter(|s| {
            models.contains(&s.provider)
                && !local(&s.provider)
                && s.test_state != "refused"
                && s.expires_at.is_none_or(|t| t > now)
        })
        .map(|s| s.nodes)
        .collect();
    let brokers: Vec<(String, BrokerStatus)> = store
        .broker_statuses()
        .await?
        .into_iter()
        .filter_map(|r| Some((r.node_id, serde_json::from_str(&r.status_json).ok()?)))
        .collect();
    Ok(state(&Facts {
        now,
        nodes,
        online,
        belai: &bootstrap::status(),
        broker: &broker::status(),
        keys: &keys,
        brokers: &brokers,
    }))
}

/// When to try again: each wait is longer, until all is well.
#[derive(Debug, Default)]
struct Retry {
    tries: usize,
    at: i64,
}

impl Retry {
    fn due(&mut self, well: bool, now: i64) -> bool {
        if well {
            *self = Self::default();
            return false;
        }
        let first = self.at == 0;
        if !first && now < self.at {
            return false;
        }
        let wait = WAITS_MS[self.tries.min(WAITS_MS.len() - 1)];
        self.tries += 1;
        self.at = now + wait;
        // What has just gone may come back by itself.
        !first
    }
}

/// Sets belai and the model broker up on this machine, then keeps them up.
/// Never returns.
pub async fn keep(core: Core, minter: impl JoinMinter) {
    let belai = || bootstrap::run(&core, &minter, Trigger::Startup);
    let models = || broker::start(&core, &minter);
    tokio::join!(belai(), models());
    let (mut rc, mut serve) = (Retry::default(), Retry::default());
    loop {
        tokio::time::sleep(TICK).await;
        let online = match core.gateway() {
            Ok(g) => g.online().await,
            Err(_) => continue,
        };
        let st = bootstrap::status();
        let wanted = setting_on(&core, bootstrap::keys::RC_AUTOSTART).await;
        if rc.due(belai_well(&st, &online, wanted), now_ms()) {
            tracing::info!("belai on this machine is not connected; setting it up again");
            belai().await;
        }
        // Its service restarts a broker that crashed, and one the owner
        // stopped stays stopped: only a set-up that failed is run again.
        let failed = broker::status().phase == broker::Phase::Failed
            && setting_on(&core, broker::keys::AUTOSTART).await;
        if serve.due(!failed, now_ms()) {
            tracing::info!("the model broker's set-up failed; running it again");
            models().await;
        }
    }
}

/// Whether there is nothing to do about belai here: it is linked, someone is
/// at it, or the owner does not want it.
fn belai_well(st: &BootstrapStatus, online: &[String], wanted: bool) -> bool {
    !wanted || st.revoked || st.busy() || online.contains(&st.node_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::belai::bootstrap::Phase;
    use crate::llm::status::ModelServer;

    fn node(id: &str, kind: &str, providers: &[&str]) -> Node {
        let mut host = kls_store::HostInfo::default();
        host.capabilities.remote_control = kind == "node";
        host.capabilities.providers = providers.iter().map(|p| p.to_string()).collect();
        Node {
            id: id.into(),
            name: id.into(),
            host,
            cert_serial: String::new(),
            created_at: 0,
            last_seen_at: None,
            revoked_at: None,
            revoked_reason: None,
            node_seq: 0,
            server_acked: 0,
            kind: kind.into(),
        }
    }

    fn report(server: &str) -> BrokerStatus {
        BrokerStatus {
            servers: vec![ModelServer {
                state: server.into(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    /// The state with every node online, belai here stopped a while ago.
    fn with(nodes: &[Node], keys: &[KeyNodes], server: &str) -> State {
        let online: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
        state(&Facts {
            now: 10 * MINUTE_MS,
            nodes,
            online: &online,
            belai: &stopped(),
            broker: &broker::Status::default(),
            keys,
            brokers: &[("b".into(), report(server))],
        })
    }

    fn stopped() -> BootstrapStatus {
        BootstrapStatus {
            phase: Phase::Failed,
            message: "belai rc did not start".into(),
            at_ms: 1,
            ..Default::default()
        }
    }

    #[test]
    fn a_harness_here_is_enough_without_belai() {
        let mut own = node("own", "node", &[]);
        own.host.capabilities.remote_control = false;
        own.host.capabilities.harness_only = true;
        let none = with(&[own.clone()], &[], "");
        assert!(matches!(none, State::NoHarness { .. }), "{none:?}");
        own.host.harnesses = vec![kls_store::HarnessInfo {
            state: "launch".into(),
            ..Default::default()
        }];
        assert_eq!(with(&[own.clone()], &[], ""), State::Ready);
        // belai has the last word where there is one.
        let both = [own, node("a", "node", &[])];
        assert_ne!(with(&both, &[], ""), State::Ready);
    }

    #[test]
    fn a_host_with_a_provider_needs_no_broker() {
        assert_eq!(
            with(&[node("a", "node", &["anthropic"])], &[], ""),
            State::Ready
        );
        let bare = [node("a", "node", &[])];
        assert_eq!(with(&bare, &[vec![]], ""), State::Ready, "a vault key");
        assert_eq!(with(&bare, &[vec!["a".into()]], ""), State::Ready);
        let no_broker = State::NoBroker { here: true };
        assert_eq!(with(&bare, &[vec!["z".into()]], ""), no_broker);
        assert_eq!(with(&bare, &[], ""), no_broker);
        // A broker's model is no provider once the broker is gone.
        let served = ["local-x", "llama-server", "ollama"];
        assert_eq!(with(&[node("a", "node", &served)], &[], ""), no_broker);
    }

    #[test]
    fn without_a_provider_a_broker_must_serve_a_model() {
        let both = [node("a", "node", &[]), node("b", "broker", &[])];
        for (server, want) in [
            ("ready", State::Ready),
            ("degraded", State::Ready),
            ("loading", State::ModelLoading),
            ("crashed", State::NoModel),
            ("stopped", State::NoModel),
        ] {
            assert_eq!(with(&both, &[], server), want, "{server}");
        }
    }

    #[test]
    fn no_host_is_an_error_until_one_is_on_its_way() {
        let none = |why: &str, rejoin: Option<&str>| State::NoHarness {
            why: why.into(),
            rejoin: rejoin.map(Into::into),
        };
        // A broker runs no work, nor does a host that is only connected.
        let mut idle = node("a", "node", &["anthropic"]);
        idle.host.capabilities.remote_control = false;
        let nodes = [idle, node("b", "broker", &[])];
        assert_eq!(
            with(&nodes, &[], "ready"),
            none("belai rc did not start", None)
        );

        let at = |st: BootstrapStatus| no_host(&st, 10 * MINUTE_MS);
        let recovers = |s: State| matches!(s, State::Recovering(_));
        assert!(recovers(at(BootstrapStatus::default())), "not looked yet");
        assert!(recovers(at(BootstrapStatus {
            phase: Phase::Installing,
            ..stopped()
        })));
        let running = BootstrapStatus {
            phase: Phase::Done,
            rc_running: true,
            ..stopped()
        };
        assert_eq!(
            at(running.clone()),
            none("belai rc runs on this machine but is not connected", None)
        );
        assert!(recovers(at(BootstrapStatus {
            at_ms: 10 * MINUTE_MS - 1,
            ..running
        })));
        let revoked = BootstrapStatus {
            revoked: true,
            node_id: "n1".into(),
            ..stopped()
        };
        assert_eq!(at(revoked), none("belai rc did not start", Some("n1")));
    }

    #[test]
    fn retries_wait_longer_until_all_is_well() {
        let mut r = Retry::default();
        assert!(!r.due(true, 1));
        assert!(!r.due(false, 1), "it may come back by itself");
        let mut ran = Vec::new();
        for m in 1..=150 {
            if r.due(false, 1 + m * MINUTE_MS) {
                ran.push(m);
            }
        }
        assert_eq!(ran, [1, 6, 21, 81, 141]);
        assert!(!r.due(true, 151 * MINUTE_MS));
        assert!(!r.due(false, 152 * MINUTE_MS), "starts over");
        assert!(r.due(false, 153 * MINUTE_MS));
    }

    #[test]
    fn the_owners_choice_stands() {
        let gone = BootstrapStatus {
            node_id: "n1".into(),
            ..stopped()
        };
        let up = ["n1".to_string()];
        assert!(!belai_well(&gone, &[], true));
        assert!(belai_well(&gone, &up, true));
        assert!(belai_well(&gone, &[], false), "autostart is off");
        let revoked = BootstrapStatus {
            revoked: true,
            ..gone
        };
        assert!(belai_well(&revoked, &[], true));
    }
}
