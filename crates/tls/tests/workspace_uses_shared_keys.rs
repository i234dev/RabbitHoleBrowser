//! The engine's thread-local variables use `rabbithole_tls::thread_local!`:
//! on Android each `std::thread_local!` takes one of the process's 128
//! pthread keys (see the crate documentation).

use std::path::{Path, PathBuf};

/// Files that keep `std::thread_local!`: the global allocator (the shared
/// table allocates), Windows-only code and unit tests. `alloc_sample.rs` is
/// called from inside the allocator, so like `alloc.rs` it cannot use the
/// shared table, which allocates. On Android its 5 variables take 5 pthread
/// keys, but only when the diagnostic `alloc-sample` feature is compiled in
/// (the file is empty otherwise); release builds do not enable it.
/// `webgl/src/alloc_count.rs` is the counting allocator of that crate's unit
/// tests and is called from inside the allocator too.
const ALLOWED: [&str; 5] = ["crates/js/src/alloc.rs", "crates/js/src/alloc_sample.rs", "crates/js/src/jit/windows_unwind.rs", "crates/js/src/tests_vm.rs", "crates/webgl/src/alloc_count.rs"];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn engine_sources_do_not_use_std_thread_local() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for top in ["crates", "app", "app-android"] {
        let Ok(entries) = std::fs::read_dir(root.join(top)) else { continue };
        for e in entries.flatten() {
            // Library and binary sources only (not tests, examples or
            // benches), and not this crate.
            let src = if top == "crates" { e.path().join("src") } else if e.file_name() == "src" { e.path() } else { continue };
            if e.file_name() != "tls" {
                rust_files(&src, &mut files);
            }
        }
    }
    assert!(files.len() > 100, "sources not found under {}", root.display());
    let mut found = Vec::new();
    for f in files {
        let rel = f.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        if ALLOWED.contains(&rel.as_str()) {
            continue;
        }
        let text = std::fs::read_to_string(&f).unwrap();
        for (i, line) in text.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            let mut rest = code;
            while let Some(at) = rest.find("thread_local!") {
                if !rest[..at].ends_with("rabbithole_tls::") {
                    found.push(format!("{rel}:{}", i + 1));
                }
                rest = &rest[at + 1..];
            }
        }
    }
    assert!(found.is_empty(), "use rabbithole_tls::thread_local! instead of std's in: {found:?}");
}
