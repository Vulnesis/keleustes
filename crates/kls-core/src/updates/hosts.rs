//! Updates on joined hosts: belai, the CLI and brokers on other machines.
//!
//! A host updates its own programs, through its own install channel, when
//! Keleustes asks with `component_update`; it refuses when its owner said so
//! (`belai rc --keleustes-updates=false`). Asking is automatic while
//! [`super::keys::HOSTS`] is on. `component_relaunch`, which starts the new
//! version once the host's work has ended, only ever follows a click.
//!
//! Every refused action is stored, emitted and audited, so the automatic path
//! looks first and asks only a host that can say yes.

use super::{File, HOUR_MS, State, keys, load, older, on, retry_ms};
use crate::hosts::{
    ActionRequest, COMPONENT_RELAUNCH, COMPONENT_UPDATE, ComponentFact, HostActionRowExt, Level,
    Origin,
};
use crate::{Core, hosts};
use anyhow::{Context, Result, bail};
use kls_store::host::HostActionRow;
use kls_store::{Node, now_ms};
use kls_update::Component;
use serde::Serialize;

/// How long an action without an answer counts as under way.
const LOST_MS: i64 = 2 * HOUR_MS;
/// How long a relaunched host may take to come back.
const BACK_MS: i64 = 3 * 60_000;

/// One program on one host.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostItem {
    pub node_id: String,
    pub node: String,
    pub component: Component,
    pub running: String,
    pub installed: String,
    /// The latest release, when known.
    pub latest: String,
    pub channel: String,
    pub state: State,
    /// Why it failed, is busy or is left to a person.
    pub detail: String,
    pub command: String,
    /// The host does not update it by itself.
    pub blocked: bool,
}

/// The rows about `c`, newest first.
fn about(rows: &[HostActionRow], c: Component) -> Vec<&HostActionRow> {
    rows.iter()
        .filter(|r| {
            !r.dry_run
                && (r.kind == COMPONENT_UPDATE || r.kind == COMPONENT_RELAUNCH)
                && r.params().get("component").map(String::as_str) == Some(c.id())
        })
        .collect()
}

/// Whether the last relaunch of `c` is still under way.
pub(super) fn relaunching(rows: &[HostActionRow], c: Component, now: i64) -> bool {
    about(rows, c)
        .iter()
        .find(|r| r.kind == COMPONENT_RELAUNCH)
        .is_some_and(|r| {
            if r.settled() {
                // The host says done, then goes away and comes back.
                r.state == "done" && now - r.finished_at.unwrap_or(0) < BACK_MS
            } else {
                now - r.requested_at < LOST_MS
            }
        })
}

fn state_of(
    f: &ComponentFact,
    c: Component,
    latest: &str,
    rows: &[HostActionRow],
    now: i64,
) -> (State, String) {
    let mine = about(rows, c);
    let last = |kind: &str| mine.iter().find(|r| r.kind == kind);
    let failed = |r: &&&HostActionRow| matches!(r.state.as_str(), "failed" | "refused");
    if last(COMPONENT_UPDATE).is_some_and(|r| !r.settled() && now - r.requested_at < LOST_MS) {
        return (State::Installing, String::new());
    }
    if older(&f.running, &f.installed) {
        if relaunching(rows, c, now) {
            return (State::Relaunching, String::new());
        }
        let why = last(COMPONENT_RELAUNCH).filter(failed);
        return (
            State::Relaunch,
            why.map(|r| r.error.clone()).unwrap_or_default(),
        );
    }
    if !older(&f.installed, latest) {
        return (State::Current, String::new());
    }
    if !f.blocked.is_empty() {
        return (State::Manual, f.blocked.clone());
    }
    let tag = format!("v{latest}");
    match last(COMPONENT_UPDATE)
        .filter(failed)
        .filter(|r| r.params().get("version") == Some(&tag))
    {
        Some(r) => (State::Failed, r.error.clone()),
        None => (State::Available, String::new()),
    }
}

/// Whether the updater may ask for `version` now. One hour after the first
/// time (a tap follows a release within the half hour), then ever longer,
/// however it ended.
fn due(rows: &[HostActionRow], c: Component, version: &str, now: i64) -> bool {
    let tag = format!("v{version}");
    let asked: Vec<i64> = about(rows, c)
        .iter()
        .filter(|r| r.kind == COMPONENT_UPDATE && r.params().get("version") == Some(&tag))
        .map(|r| r.requested_at)
        .collect();
    let wait = match asked.len() as u32 {
        0 => return true,
        1 => HOUR_MS,
        n => retry_ms(n - 1),
    };
    now - asked.iter().max().copied().unwrap_or(0) >= wait
}

/// What an older host, which reports no components, is known to run.
fn from_hello(n: &Node) -> Option<(Component, ComponentFact)> {
    let c = match n.kind.as_str() {
        "broker" => Component::Broker,
        "node" | "" => Component::Belai,
        _ => return None,
    };
    let v = kls_update::version::version_in(&n.host.belai_version)?.to_string();
    let f = ComponentFact {
        component: c.id().into(),
        running: v.clone(),
        installed: v,
        blocked: "this version cannot update itself. Update it once on the host, the way it was \
                  installed; later versions come by themselves"
            .into(),
        ..Default::default()
    };
    Some((c, f))
}

async fn of_node(core: &Core, f: &File, n: &Node) -> Result<(Vec<HostItem>, Vec<HostActionRow>)> {
    let inv = hosts::inventory(core, &n.id).await?.map(|(_, i)| i);
    let rows = core.store().host_actions(&n.id, 200).await?;
    let mut facts: Vec<(Component, ComponentFact)> = inv
        .unwrap_or_default()
        .components
        .into_iter()
        .filter_map(|f| Some((Component::parse(&f.component)?, f)))
        .filter(|(c, _)| *c != Component::Keleustes)
        .collect();
    if facts.is_empty() {
        facts.extend(from_hello(n));
    }
    let now = now_ms();
    let items = facts
        .into_iter()
        .map(|(c, fact)| {
            let latest = f.latest.get(c.id()).cloned().unwrap_or_default();
            let (state, detail) = state_of(&fact, c, &latest, &rows, now);
            HostItem {
                node_id: n.id.clone(),
                node: n.name.clone(),
                component: c,
                running: fact.running,
                installed: fact.installed,
                latest,
                channel: fact.channel,
                state,
                detail,
                command: fact.command,
                blocked: !fact.blocked.is_empty(),
            }
        })
        .collect();
    Ok((items, rows))
}

/// The programs on every joined host.
pub async fn view(core: &Core) -> Result<Vec<HostItem>> {
    let f = load(core);
    let mut out = Vec::new();
    for n in core.store().nodes().await? {
        if n.revoked_at.is_none() {
            out.extend(of_node(core, &f, &n).await?.0);
        }
    }
    Ok(out)
}

/// Asks each host that is behind, can update and has not been asked lately.
/// Not this machine's own nodes: they are updated directly. Returns how many
/// were asked.
pub(super) async fn update_all(core: &Core) -> Result<usize> {
    if !on(core, keys::HOSTS, true).await
        || !crate::control::state(core).await?.mode.running()
        || crate::control::window_hold(core, "provision", now_ms())
            .await?
            .is_some()
    {
        return Ok(0);
    }
    let f = load(core);
    let mut behind = Vec::new();
    for n in core.store().nodes().await? {
        if n.revoked_at.is_some() || !hosts::online(core, &n.id).await {
            continue;
        }
        let inv = hosts::inventory(core, &n.id).await?.map(|(_, i)| i);
        let can = inv.is_some_and(|i| i.offers(COMPONENT_UPDATE) && i.level() >= Level::Read);
        if !can {
            continue;
        }
        let (items, rows) = of_node(core, &f, &n).await?;
        // A host that still has to be relaunched takes the next version too:
        // one relaunch then covers both.
        behind.extend(items.into_iter().filter(|i| {
            !i.blocked
                && older(&i.installed, &i.latest)
                && !matches!(i.state, State::Installing | State::Relaunching)
                && due(&rows, i.component, &i.latest, now_ms())
        }));
    }
    if behind.is_empty() {
        return Ok(0);
    }
    let here = super::nodes_here(core).await;
    behind.retain(|i| !here.contains(&i.node_id));
    let mut asked = 0;
    for i in behind {
        match ask(core, &i.node_id, i.component, &i.latest, Origin::updates()).await {
            Ok(_) => asked += 1,
            Err(e) => tracing::debug!("updating {} on {}: {e:#}", i.component.id(), i.node),
        }
    }
    Ok(asked)
}

async fn ask(core: &Core, node: &str, c: Component, v: &str, origin: Origin) -> Result<String> {
    let req = ActionRequest::new(node, COMPONENT_UPDATE, origin)
        .param("component", c.id())
        .param("version", &format!("v{v}"));
    Ok(hosts::request_action(core, req).await?.id)
}

/// The owner clicked Update. Returns the action's id.
pub async fn update(core: &Core, node_id: &str, c: Component) -> Result<String> {
    let latest = load(core).latest.get(c.id()).cloned();
    let latest = latest.context("the latest version is not known yet; check for updates first")?;
    ask(core, node_id, c, &latest, Origin::fleet("updates")).await
}

/// The owner clicked Relaunch. Returns the action's id.
pub async fn relaunch(core: &Core, node_id: &str, c: Component) -> Result<String> {
    if !c.relaunches() {
        bail!("{} has no daemon to relaunch", c.label());
    }
    let req = ActionRequest::new(node_id, COMPONENT_RELAUNCH, Origin::fleet("updates"))
        .param("component", c.id());
    Ok(hosts::request_action(core, req).await?.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hosts::{HostManage, Inventory, Update, apply_update, report_inventory};

    fn fact(c: Component, running: &str, installed: &str) -> ComponentFact {
        ComponentFact {
            component: c.id().into(),
            running: running.into(),
            installed: installed.into(),
            channel: "release".into(),
            ..Default::default()
        }
    }

    async fn report(core: &Core, level: &str, kinds: &[&str], components: Vec<ComponentFact>) {
        let inv = Inventory {
            at_ms: now_ms(),
            manage: HostManage {
                host_actions: kinds.iter().map(|k| k.to_string()).collect(),
                manage_level: level.into(),
                manage_shell: false,
            },
            components,
            ..Default::default()
        };
        report_inventory(core, "n1", &inv).await.unwrap();
    }

    const BOTH: [&str; 2] = [COMPONENT_UPDATE, COMPONENT_RELAUNCH];

    async fn setup() -> (Core, tempfile::TempDir) {
        let d = tempfile::tempdir().unwrap();
        let core = Core::open(d.path(), None).await.unwrap();
        let s = core.store();
        s.insert_node("n1", "build-01", &Default::default(), "serial", "tok")
            .await
            .unwrap();
        s.touch_node("n1").await.unwrap();
        let mut f = File::default();
        for c in ["belai", "cli", "broker"] {
            f.latest.insert(c.into(), "0.6.0".into());
        }
        super::super::save(&core, &f).unwrap();
        (core, d)
    }

    async fn rows(core: &Core) -> Vec<HostActionRow> {
        core.store().host_actions("n1", 100).await.unwrap()
    }

    async fn answer(core: &Core, id: &str, state: &str, error: &str) {
        let u = Update {
            action_id: id.into(),
            seq: 1,
            state: state.into(),
            error: error.into(),
            ..Default::default()
        };
        apply_update(core, "n1", u).await.unwrap();
    }

    async fn state(core: &Core) -> (State, String) {
        let v = view(core).await.unwrap();
        let i = v.iter().find(|i| i.component == Component::Belai).unwrap();
        (i.state.clone(), i.detail.clone())
    }

    #[tokio::test]
    async fn asks_a_host_once_and_a_relaunch_only_on_a_click() {
        let (core, _d) = setup().await;
        let old = || {
            vec![
                fact(Component::Belai, "0.5.1", "0.5.1"),
                fact(Component::Cli, "", "0.6.0"),
            ]
        };
        report(&core, "read", &BOTH, old()).await;
        assert_eq!(state(&core).await.0, State::Available);
        assert_eq!(update_all(&core).await.unwrap(), 1, "the CLI is current");
        assert_eq!(state(&core).await.0, State::Installing);
        assert_eq!(update_all(&core).await.unwrap(), 0, "asked already");
        let r = rows(&core).await;
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].origin(), Origin::updates());
        assert_eq!(r[0].params()["version"], "v0.6.0");

        answer(&core, &r[0].id, "failed", "no space").await;
        assert_eq!(state(&core).await, (State::Failed, "no space".into()));
        assert_eq!(update_all(&core).await.unwrap(), 0, "not again at once");

        report(
            &core,
            "read",
            &BOTH,
            vec![fact(Component::Belai, "0.5.1", "0.6.0")],
        )
        .await;
        assert_eq!(state(&core).await.0, State::Relaunch);
        assert_eq!(update_all(&core).await.unwrap(), 0);
        assert!(rows(&core).await.iter().all(|r| r.kind == COMPONENT_UPDATE));

        let id = relaunch(&core, "n1", Component::Belai).await.unwrap();
        assert_eq!(state(&core).await.0, State::Relaunching);
        answer(&core, &id, "failed", "busy: 2 sessions").await;
        assert_eq!(
            state(&core).await,
            (State::Relaunch, "busy: 2 sessions".into())
        );
        report(
            &core,
            "read",
            &BOTH,
            vec![fact(Component::Belai, "0.6.0", "0.6.0")],
        )
        .await;
        assert_eq!(state(&core).await.0, State::Current);
        assert!(relaunch(&core, "n1", Component::Cli).await.is_err());
    }

    /// A refusal writes a row, an event and a ledger entry, so the updater
    /// does not collect them.
    #[tokio::test]
    async fn never_asks_a_host_that_would_refuse() {
        let (core, _d) = setup().await;
        let old = || vec![fact(Component::Belai, "0.5.1", "0.5.1")];
        report(&core, "off", &BOTH, old()).await;
        assert_eq!(update_all(&core).await.unwrap(), 0, "gate off");
        report(&core, "read", &[], old()).await;
        assert_eq!(update_all(&core).await.unwrap(), 0, "not offered");
        let mut held = old();
        held[0].blocked = "pinned".into();
        report(&core, "read", &BOTH, held).await;
        assert_eq!(update_all(&core).await.unwrap(), 0, "blocked");
        assert_eq!(state(&core).await, (State::Manual, "pinned".into()));
        report(&core, "read", &BOTH, old()).await;
        crate::control::stop(&core, "incident").await.unwrap();
        assert_eq!(update_all(&core).await.unwrap(), 0, "stopped");
        crate::control::resume(&core).await.unwrap();
        core.store()
            .set_setting(keys::HOSTS, "false")
            .await
            .unwrap();
        assert_eq!(update_all(&core).await.unwrap(), 0, "turned off");
        assert!(rows(&core).await.is_empty(), "nothing was sent or refused");
        core.store().set_setting(keys::HOSTS, "true").await.unwrap();
        assert_eq!(update_all(&core).await.unwrap(), 1);
    }

    #[test]
    fn asks_again_after_ever_longer_waits() {
        let row = |at: i64, v: &str| HostActionRow {
            kind: COMPONENT_UPDATE.into(),
            params_json: format!(r#"{{"component":"belai","version":"v{v}"}}"#),
            state: "done".into(),
            requested_at: at,
            ..Default::default()
        };
        let ask = |r: &[HostActionRow], now| due(r, Component::Belai, "0.6.0", now);
        assert!(ask(&[], 0));
        assert!(ask(&[row(0, "0.5.9")], 1), "another version");
        assert!(!ask(&[row(0, "0.6.0")], HOUR_MS - 1));
        assert!(ask(&[row(0, "0.6.0")], HOUR_MS));
        let two = [row(HOUR_MS, "0.6.0"), row(0, "0.6.0")];
        assert!(!ask(&two, 7 * HOUR_MS - 1));
        assert!(ask(&two, 7 * HOUR_MS));
    }

    #[test]
    fn an_older_host_is_shown_with_what_it_said() {
        let mut n = Node {
            id: "n1".into(),
            name: "b".into(),
            host: Default::default(),
            cert_serial: String::new(),
            created_at: 0,
            last_seen_at: None,
            revoked_at: None,
            revoked_reason: None,
            node_seq: 0,
            server_acked: 0,
            kind: "broker".into(),
        };
        n.host.belai_version = "kls-broker 0.4.0".into();
        let (c, f) = from_hello(&n).unwrap();
        assert_eq!((c, f.running.as_str()), (Component::Broker, "0.4.0"));
        assert_eq!(state_of(&f, c, "0.6.0", &[], 0).0, State::Manual);
        assert_eq!(state_of(&f, c, "", &[], 0).0, State::Current, "not known");
        n.kind = "satellite".into();
        assert!(from_hello(&n).is_none());
    }
}
