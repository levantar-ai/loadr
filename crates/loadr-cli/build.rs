//! Puts the docs in the binary, for `loadr mcp`.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn pages(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("docs/src").flatten() {
        let path = entry.path();
        if path.is_dir() {
            pages(&path, found);
        } else if path.extension().is_some_and(|e| e == "md" || e == "ts") {
            found.push(path);
        }
    }
}

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/src");
    println!("cargo::rerun-if-changed={}", root.display());
    let mut found = Vec::new();
    // Not in the crate as it is on crates.io.
    if root.is_dir() {
        pages(&root, &mut found);
    }
    found.sort();
    let mut code = String::from("&[\n");
    for path in &found {
        let name = path.strip_prefix(&root).expect("below the root");
        let name = name.to_string_lossy().replace('\\', "/");
        if name != "SUMMARY.md" {
            writeln!(code, "({name:?}, include_str!({path:?})),").expect("a string");
        }
    }
    code.push(']');
    let out = std::env::var_os("OUT_DIR").expect("OUT_DIR");
    std::fs::write(Path::new(&out).join("docs.rs"), code).expect("docs.rs");
}
