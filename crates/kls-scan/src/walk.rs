//! Finds git repositories under the scan roots: a bounded walk that stops
//! at each repository, skips dependency and build trees and hidden
//! directories, and never follows symlinks.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Directory names never entered.
pub const SKIP: &[&str] = &[
    "node_modules",
    "target",
    "vendor",
    "dist",
    "build",
    "out",
    "__pycache__",
    "venv",
    "site-packages",
    "Library",
    "AppData",
    "Applications",
    "snap",
    // GOPATH module cache (~/go/pkg/mod): no repositories, many files.
    "pkg",
    "bower_components",
    "Pods",
    "DerivedData",
];

#[derive(Clone, Debug)]
pub struct WalkOpts {
    pub roots: Vec<PathBuf>,
    /// Extra directory names or absolute paths to skip.
    pub excludes: Vec<String>,
    pub max_depth: usize,
    pub budget: Duration,
}

#[derive(Clone, Debug, Default)]
pub struct Walked {
    /// Repository roots: directories holding `.git` (a dir or, for linked
    /// worktrees, a file).
    pub repos: Vec<PathBuf>,
    /// False when a limit was hit or a directory could not be read.
    pub complete: bool,
    pub notes: Vec<String>,
}

pub fn walk(o: &WalkOpts) -> Walked {
    let started = Instant::now();
    let mut w = Walked {
        complete: true,
        ..Default::default()
    };
    for root in &o.roots {
        // (dir, depth)
        let mut stack = vec![(root.clone(), 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            if started.elapsed() > o.budget {
                if w.complete {
                    w.notes.push("time budget".into());
                }
                w.complete = false;
                break;
            }
            if is_repo(&dir) {
                w.repos.push(dir);
                continue;
            }
            if depth >= o.max_depth {
                continue;
            }
            let rd = match std::fs::read_dir(&dir) {
                Ok(rd) => rd,
                Err(e) => {
                    // Unreadable roots matter; unreadable subdirectories are
                    // usually other users' or system dirs.
                    if depth == 0 {
                        w.complete = false;
                        w.notes
                            .push(format!("{}: {}", crate::machine::home_rel(&dir), e.kind()));
                    }
                    continue;
                }
            };
            let mut subdirs: Vec<PathBuf> = rd
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path())
                .filter(|p| !skipped(p, &o.excludes))
                .collect();
            // Reverse so the stack pops in name order.
            subdirs.sort_by(|a, b| b.cmp(a));
            stack.extend(subdirs.into_iter().map(|p| (p, depth + 1)));
        }
    }
    w.repos.sort();
    w.repos.dedup();
    w
}

/// A working tree: `.git` is a directory with a `HEAD`, or a file that
/// points at one (`gitdir: ...`, a linked worktree or submodule). Leftover
/// `.git` folders (a copied `hooks/` and nothing else) are not, and the
/// walk goes on below them.
pub fn is_repo(dir: &Path) -> bool {
    let git = dir.join(".git");
    match std::fs::symlink_metadata(&git) {
        Ok(m) if m.is_dir() => git.join("HEAD").is_file(),
        Ok(m) if m.is_file() => std::fs::read_to_string(&git)
            .map(|s| s.trim_start().starts_with("gitdir:"))
            .unwrap_or(false),
        _ => false,
    }
}

fn skipped(p: &Path, excludes: &[String]) -> bool {
    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
    name.starts_with('.')
        || SKIP.contains(&name)
        || excludes.iter().any(|x| {
            if x.contains('/') || x.contains('\\') {
                p == crate::machine::expand(x)
            } else {
                x == name
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A repository at `rel` (a `.git` with a HEAD).
    fn mk(root: &Path, rel: &str) {
        let git = root.join(rel).join(".git");
        std::fs::create_dir_all(&git).unwrap();
        std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    }

    #[test]
    fn finds_repos_and_stops_at_them() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        mk(r, "a");
        mk(r, "a/nested"); // inside a repo: not walked
        mk(r, "b/c");
        std::fs::create_dir_all(r.join("wt")).unwrap();
        std::fs::write(r.join("wt/.git"), "gitdir: /x").unwrap(); // linked worktree
        mk(r, "node_modules/x");
        mk(r, ".cache/y");
        mk(r, "skipme/z");
        mk(r, "deep/1/2/3");
        // A leftover .git (hooks only) is not a repository: the walk goes on.
        std::fs::create_dir_all(r.join("stray/.git/hooks")).unwrap();
        mk(r, "stray/inner");
        let w = walk(&WalkOpts {
            roots: vec![r.to_path_buf()],
            excludes: vec!["skipme".into()],
            max_depth: 3,
            budget: Duration::from_secs(10),
        });
        let rel: Vec<String> = w
            .repos
            .iter()
            .map(|p| p.strip_prefix(r).unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(rel, vec!["a", "b/c", "stray/inner", "wt"]);
        assert!(w.complete);
    }

    #[test]
    fn a_missing_root_makes_the_walk_incomplete() {
        let w = walk(&WalkOpts {
            roots: vec![PathBuf::from("/nonexistent/readiness-root")],
            excludes: vec![],
            max_depth: 3,
            budget: Duration::from_secs(1),
        });
        assert!(!w.complete);
        assert_eq!(w.notes.len(), 1);
    }
}
