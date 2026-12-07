//! The library files Keleustes ships: the repository's `library/` folder,
//! in the same layout as a person's own library (docs/library.md), compiled
//! in. Knows nothing of what the files mean; the crate that owns a kind
//! reads its folder with [`dir`].

/// Every shipped file as `(path, text)`, in path order.
pub const FILES: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/files.rs"));

/// The shipped files directly in `dir` as `(path, text)`, in path order.
pub fn dir(dir: &str) -> impl Iterator<Item = (&'static str, &'static str)> {
    FILES.iter().copied().filter(move |(p, _)| {
        p.strip_prefix(dir)
            .and_then(|r| r.strip_prefix('/'))
            .is_some_and(|r| !r.contains('/'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_listed_by_folder_with_unix_lines() {
        assert!(dir("recommendations").any(|(p, _)| p == "recommendations/keleustes.yaml"));
        assert_eq!(dir("recommend").count(), 0);
        assert!(FILES.is_sorted());
        for (p, t) in FILES {
            assert!(!p.contains('\\'), "{p}");
            assert!(!t.contains('\r'), "{p} has CRLF line ends");
            assert!(!t.trim().is_empty(), "{p} is empty");
        }
    }
}
