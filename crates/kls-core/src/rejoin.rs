//! Which revoked nodes can join again under their own id.
//!
//! A rejoin keeps the node's id, so its name, sessions and audit trail come
//! back with it (`Service::join` with a rejoin token). It takes over the
//! host: a live node of the same kind on that host is revoked when the
//! rejoin lands, since the host now answers as the rejoined node.

use kls_store::Node;

/// Why a revoked node cannot rejoin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ineligible {
    /// Not a belai host or a model broker (a satellite Keleustes, say).
    Kind,
    /// It never connected, so no host ever held its key.
    NeverConnected,
    /// A later revoked node of the same kind on the same host is the one
    /// to rejoin there (`by`).
    Superseded { by: String },
}

impl Ineligible {
    /// One line for the Rejoin window.
    pub fn say(&self, nodes: &[Node]) -> String {
        match self {
            Ineligible::Kind => "only belai hosts and model brokers rejoin".into(),
            Ineligible::NeverConnected => {
                "never connected, so there is no host to take back".into()
            }
            Ineligible::Superseded { by } => {
                let name = nodes
                    .iter()
                    .find(|n| &n.id == by)
                    .map_or(by.as_str(), |n| n.name.as_str());
                format!("a later node on this host, {name}, is the one to rejoin")
            }
        }
    }
}

/// A revoked node that can rejoin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Eligible {
    /// Live nodes of its kind on its host that the rejoin revokes.
    pub replaces: Vec<String>,
}

fn same(a: &str, b: &str) -> bool {
    !a.is_empty() && a == b
}

/// Whether `a` and `b` run on one host: the same host id, or with none,
/// the same hostname.
pub fn same_host(a: &Node, b: &Node) -> bool {
    same(&a.host.host_id, &b.host.host_id) || same(&a.host.hostname, &b.host.hostname)
}

/// `None` for a node that is not revoked; otherwise whether it can rejoin.
pub fn eligibility(n: &Node, nodes: &[Node]) -> Option<Result<Eligible, Ineligible>> {
    n.revoked_at?;
    if !matches!(n.kind.as_str(), "node" | "broker") {
        return Some(Err(Ineligible::Kind));
    }
    if n.last_seen_at.is_none() {
        return Some(Err(Ineligible::NeverConnected));
    }
    // One candidate per host and kind: the one revoked last.
    let later = nodes
        .iter()
        .filter(|x| {
            x.id != n.id
                && x.kind == n.kind
                && x.last_seen_at.is_some()
                && same_host(x, n)
                && x.revoked_at
                    .is_some_and(|t| (t, &x.id) > (n.revoked_at.unwrap_or(0), &n.id))
        })
        .max_by_key(|x| x.revoked_at);
    if let Some(x) = later {
        return Some(Err(Ineligible::Superseded { by: x.id.clone() }));
    }
    let replaces = nodes
        .iter()
        .filter(|x| x.id != n.id && x.revoked_at.is_none() && x.kind == n.kind && same_host(x, n))
        .map(|x| x.id.clone())
        .collect();
    Some(Ok(Eligible { replaces }))
}

/// Whether `n` can rejoin.
pub fn can_rejoin(n: &Node, nodes: &[Node]) -> bool {
    matches!(eligibility(n, nodes), Some(Ok(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, kind: &str, host: &str, revoked: Option<i64>, seen: bool) -> Node {
        Node {
            id: id.into(),
            name: format!("n-{id}"),
            host: kls_store::HostInfo {
                hostname: host.into(),
                ..Default::default()
            },
            cert_serial: String::new(),
            created_at: 0,
            last_seen_at: seen.then_some(1),
            revoked_at: revoked,
            revoked_reason: None,
            node_seq: 0,
            server_acked: 0,
            kind: kind.into(),
        }
    }

    #[test]
    fn a_live_node_has_no_eligibility() {
        let n = node("a", "node", "box", None, true);
        assert_eq!(eligibility(&n, std::slice::from_ref(&n)), None);
    }

    #[test]
    fn the_last_revoked_on_a_host_rejoins_and_replaces_the_live_one() {
        let nodes = vec![
            node("old", "node", "box", Some(10), true),
            node("new", "node", "box", Some(20), true),
            node("live", "node", "box", None, true),
            node("broker", "broker", "box", None, true),
        ];
        assert_eq!(
            eligibility(&nodes[1], &nodes),
            Some(Ok(Eligible {
                replaces: vec!["live".into()]
            }))
        );
        assert_eq!(
            eligibility(&nodes[0], &nodes),
            Some(Err(Ineligible::Superseded { by: "new".into() }))
        );
    }

    #[test]
    fn a_node_alone_on_its_host_replaces_nothing() {
        let nodes = vec![
            node("gone", "broker", "far", Some(5), true),
            node("here", "broker", "box", None, true),
        ];
        assert_eq!(
            eligibility(&nodes[0], &nodes),
            Some(Ok(Eligible { replaces: vec![] }))
        );
    }

    #[test]
    fn never_connected_and_satellites_cannot_rejoin() {
        let nodes = vec![
            node("boot", "node", "box", Some(5), false),
            node("sat", "keleustes", "box", Some(5), true),
        ];
        assert_eq!(
            eligibility(&nodes[0], &nodes),
            Some(Err(Ineligible::NeverConnected))
        );
        assert_eq!(eligibility(&nodes[1], &nodes), Some(Err(Ineligible::Kind)));
    }

    #[test]
    fn a_never_connected_node_does_not_supersede_one_that_did() {
        let nodes = vec![
            node("real", "node", "box", Some(5), true),
            node("boot", "node", "box", Some(9), false),
        ];
        assert!(can_rejoin(&nodes[0], &nodes));
    }
}
