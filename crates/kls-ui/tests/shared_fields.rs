//! Screens use the fields and dialogs in `kit/`, not egui's own
//! (docs/ui-fields.md).

use std::path::{Path, PathBuf};

const RAW: &[&str] = &[
    "TextEdit::singleline",
    "TextEdit::multiline",
    ".text_edit_singleline(",
    ".text_edit_multiline(",
    "ComboBox::",
    "DragValue::",
    "Slider::",
    "Checkbox::",
    "RadioButton::",
    ".checkbox(",
    ".radio(",
    ".radio_value(",
    "egui::Window::",
];

/// Whole-file editors, with how many raw inputs each may hold.
const ALLOWED: &[(&str, usize)] = &[
    ("kls-ui/src/screens/conflicts.rs", 1),
    ("kls-ui/src/screens/library_files.rs", 1),
];

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            sources(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn screens_use_the_shared_fields() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for dir in ["kls-ui/src", "kls-app/src"] {
        sources(&crates.join(dir), &mut files);
    }
    assert!(files.len() > 40, "found only {} files", files.len());
    let mut bad = Vec::new();
    for f in files {
        let name = f.strip_prefix(crates).unwrap().to_string_lossy();
        let name = name.replace('\\', "/");
        if name.starts_with("kls-ui/src/kit/") {
            continue;
        }
        let text = std::fs::read_to_string(&f).unwrap();
        let hits: Vec<String> = text
            .lines()
            .enumerate()
            .filter(|(_, l)| RAW.iter().any(|r| l.contains(r)))
            .map(|(i, l)| format!("{name}:{}: {}", i + 1, l.trim()))
            .collect();
        let allowed = ALLOWED.iter().find(|a| a.0 == name).map_or(0, |a| a.1);
        if hits.len() > allowed {
            bad.extend(hits);
        }
    }
    assert!(
        bad.is_empty(),
        "use kit::field or kit::dialog (docs/ui-fields.md):\n{}",
        bad.join("\n")
    );
}
