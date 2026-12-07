//! Where a repository's webhook delivers: the user's public address plus a
//! path computed from the repository key, so the same repository has the
//! same path on every start and a bare IP works.

use crate::forge::{Connection, valid_forge_name};
use anyhow::{Result, bail};
use kls_core::Core;

const ROOT: &str = "/hooks/";

/// `/hooks/<forge>/<host>/<owner>/<repo>`, lower-cased (forges ignore case
/// in names, and the stored key may keep the owner's).
pub fn hook_path(conn: &Connection, key: &str) -> String {
    format!(
        "{ROOT}{}/{}/{}",
        conn.kind.id(),
        conn.host,
        conn.forge_name(key)
    )
    .to_ascii_lowercase()
}

/// The connection and managed repository whose path `path` is.
pub async fn repo_at(core: &Core, path: &str) -> Result<Option<(Connection, String)>> {
    let Some(rest) = path.strip_prefix(ROOT) else {
        return Ok(None);
    };
    let mut it = rest.splitn(3, '/');
    let (Some(kind), Some(host), Some(name)) = (it.next(), it.next(), it.next()) else {
        return Ok(None);
    };
    if !valid_forge_name(name) {
        return Ok(None);
    }
    let Some(conn) = crate::poller::connections(core)
        .await?
        .into_iter()
        .find(|c| c.kind.id() == kind && c.host == host)
    else {
        return Ok(None);
    };
    let want = conn.repo_key(name);
    let key = core
        .store()
        .gh_managed_repos()
        .await?
        .into_iter()
        .map(|r| r.full_name)
        .find(|k| k.eq_ignore_ascii_case(&want));
    Ok(key.map(|k| (conn, k)))
}

/// The address forges deliver to: scheme, host and port, no path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicBase(String);

impl PublicBase {
    pub fn parse(s: &str) -> Result<Self> {
        let u = reqwest::Url::parse(s.trim()).map_err(|_| {
            anyhow::anyhow!("not an address: write http://<ip>:<port> or https://<name>")
        })?;
        if !matches!(u.scheme(), "http" | "https") {
            bail!("must start with http:// or https://");
        }
        if !u.username().is_empty() || u.password().is_some() {
            bail!("must not hold a user name or password");
        }
        if u.path() != "/" || u.query().is_some() || u.fragment().is_some() {
            bail!("must be a host and port only; Keleustes adds the path");
        }
        Ok(Self(u.origin().ascii_serialization()))
    }

    pub fn https(&self) -> bool {
        self.0.starts_with("https://")
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Why no forge on the internet can deliver here, when the address
    /// itself says so (names are not resolved).
    pub fn private(&self) -> Option<String> {
        let u = reqwest::Url::parse(&self.0).ok()?;
        let host = u.host_str()?.trim_matches(['[', ']']);
        if host == "localhost" || host.ends_with(".local") {
            return Some(format!("{host} is a local name"));
        }
        let ip: std::net::IpAddr = host.parse().ok()?;
        let shared = matches!(ip, std::net::IpAddr::V4(v)
            if v.octets()[0] == 100 && v.octets()[1] & 0xc0 == 64);
        if shared {
            return Some(format!("{ip} is behind carrier-grade NAT"));
        }
        let private = match ip {
            std::net::IpAddr::V4(v) => {
                v.is_private() || v.is_loopback() || v.is_link_local() || v.is_unspecified()
            }
            std::net::IpAddr::V6(v) => {
                v.is_loopback()
                    || v.is_unspecified()
                    || v.is_unique_local()
                    || v.is_unicast_link_local()
            }
        };
        private.then(|| format!("{ip} is a private address"))
    }

    /// The payload URL of a hook path.
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.0)
    }
}
