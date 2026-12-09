//! Release versions.

use std::cmp::Ordering;

/// A release version, ordered by semver with one addition, the "retired
/// line" rule: belai and the CLI restarted their versions at 0.0.1, so
/// `0.MINOR` with MINOR >= 100 ranks below every version of the new line.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    /// The pre-release part ("rc.2"), empty for a release.
    pub pre: String,
}

impl Version {
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().trim_start_matches(['v', 'V']);
        // Build metadata takes no part in a version's order or identity.
        let s = s.split('+').next().unwrap_or(s);
        let (core, pre) = s.split_once('-').unwrap_or((s, ""));
        if !pre
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        {
            return None;
        }
        let mut it = core.split('.');
        let mut n = || it.next().and_then(|x| x.parse::<u64>().ok());
        let v = Self {
            major: n()?,
            minor: n()?,
            patch: n()?,
            pre: pre.into(),
        };
        it.next().is_none().then_some(v)
    }

    pub fn retired(&self) -> bool {
        self.major == 0 && self.minor >= 100
    }

    pub fn stable(&self) -> bool {
        self.pre.is_empty()
    }

    /// The release tag ("v1.2.3").
    pub fn tag(&self) -> String {
        format!("v{self}")
    }
}

fn cmp_pre(a: &str, b: &str) -> Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        _ => {}
    }
    let (mut x, mut y) = (a.split('.'), b.split('.'));
    loop {
        let (p, q) = match (x.next(), y.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(p), Some(q)) => (p, q),
        };
        let o = match (p.parse::<u64>(), q.parse::<u64>()) {
            (Ok(m), Ok(n)) => m.cmp(&n),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            _ => p.cmp(q),
        };
        if o != Ordering::Equal {
            return o;
        }
    }
}

impl Ord for Version {
    fn cmp(&self, o: &Self) -> Ordering {
        o.retired()
            .cmp(&self.retired())
            .then((self.major, self.minor, self.patch).cmp(&(o.major, o.minor, o.patch)))
            .then_with(|| cmp_pre(&self.pre, &o.pre))
            // Equal order only for equal text ("rc.01" and "rc.1").
            .then_with(|| self.pre.cmp(&o.pre))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre)?;
        }
        Ok(())
    }
}

/// The first version-shaped word of a `--version` output (a banner may come
/// first).
pub fn version_in(out: &str) -> Option<Version> {
    out.split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_ascii_alphanumeric()))
        .find_map(Version::parse)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap_or_else(|| panic!("{s}"))
    }

    #[test]
    fn order() {
        // Each ranks below the next. 0.176.3 and 0.100.0 are the retired line.
        let up = [
            "0.100.0",
            "0.176.3",
            "0.0.1",
            "0.1.0-alpha",
            "0.1.0-rc.1",
            "0.1.0-rc.2",
            "0.1.0-rc.10",
            "0.1.0",
            "0.5.1",
            "1.0.0",
        ];
        for (i, a) in up.iter().enumerate() {
            for b in &up[i + 1..] {
                assert!(v(a) < v(b), "{a} < {b}");
            }
        }
        assert_eq!(v("v1.2.3"), v("1.2.3+build5"));
    }

    #[test]
    fn parse_and_show() {
        for bad in ["", "dev", "1.2", "1.2.3.4", "1.x.3", "1.2.3-a/../b"] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
        assert_eq!(v("0.1.0-rc.2").to_string(), "0.1.0-rc.2");
        assert_eq!(v("0.5.1").tag(), "v0.5.1");
        assert_eq!(version_in("keleustes 0.4.0\n"), Some(v("0.4.0")));
        assert_eq!(version_in("v0.5.1"), Some(v("0.5.1")));
        assert_eq!(version_in("belai dev"), None);
    }
}
