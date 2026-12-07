//! Lists every file under the repository's `library/` as
//! `(path, include_str!(file))`, in path order.

use std::path::{Path, PathBuf};
use std::{env, fs};

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    println!("cargo:rerun-if-changed={}", dir.display());
    for e in fs::read_dir(dir).expect("reading library/") {
        let p = e.expect("reading library/").path();
        let hidden = p
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('.'));
        if hidden {
            continue;
        }
        if p.is_dir() {
            walk(&p, out);
        } else {
            println!("cargo:rerun-if-changed={}", p.display());
            out.push(p);
        }
    }
}

fn main() {
    let root = Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../library");
    let mut files = Vec::new();
    walk(&root, &mut files);
    let mut rows: Vec<(String, String)> = files
        .iter()
        .map(|p| {
            let rel = p.strip_prefix(&root).unwrap();
            let rel: Vec<_> = rel.iter().map(|x| x.to_string_lossy()).collect();
            (rel.join("/"), p.to_string_lossy().into_owned())
        })
        .filter(|(rel, _)| rel != "README.md")
        .collect();
    rows.sort();
    let mut s = String::from("&[\n");
    for (rel, abs) in rows {
        s.push_str(&format!("    ({rel:?}, include_str!({abs:?})),\n"));
    }
    s.push_str("]\n");
    let out = Path::new(&env::var("OUT_DIR").unwrap()).join("files.rs");
    fs::write(out, s).expect("writing files.rs");
}
