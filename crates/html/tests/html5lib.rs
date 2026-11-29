//! html5lib tree-construction tests (the `.dat` files shipped with
//! web-platform-tests in `html/syntax/parsing/resources/`), run directly
//! against the parser. Skipped when no WPT checkout is present (set
//! `RH_WPT_ROOT`); `RH_HTML5LIB_VERBOSE=1` prints every failure.
//! The `scripted_*.dat` files need script execution and run through the
//! engine instead (`crates/engine/tests/html5lib_scripted.rs`).

#[path = "support/html5lib_dat.rs"]
mod dat;

use dat::{parse_dat, serialize, Case};
use rabbithole_dom::{Document, Namespace};

fn run_case(c: &Case) -> String {
    match &c.fragment {
        Some(ctx) => {
            let (ns, name) = match ctx.split_once(' ') {
                Some(("svg", n)) => (Namespace::Svg, n),
                Some(("math", n)) => (Namespace::MathMl, n),
                _ => (Namespace::Html, ctx.as_str()),
            };
            let (doc, container) = rabbithole_html::parse_fragment_in(&c.data, name, ns, true, rabbithole_dom::QuirksMode::NoQuirks);
            serialize(&doc, container)
        }
        None => {
            let doc = rabbithole_html::parse_with_scripting(&c.data, true);
            serialize(&doc, Document::ROOT)
        }
    }
}

#[test]
fn html5lib_tree_construction() {
    let root = std::env::var_os("RH_WPT_ROOT").map(std::path::PathBuf::from).unwrap_or_else(|| "/mnt/hdd5tb/rabbithole/suites/wpt-dom".into());
    let dir = root.join("html/syntax/parsing/resources");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        eprintln!("skipping: no html5lib data at {}", dir.display());
        return;
    };
    let verbose = std::env::var_os("RH_HTML5LIB_VERBOSE").is_some();
    let mut files: Vec<_> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().map(|e| e == "dat").unwrap_or(false))
        .filter(|p| !p.file_name().unwrap().to_string_lossy().starts_with("scripted_"))
        .collect();
    files.sort();
    let (mut pass, mut total) = (0, 0);
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        let (mut fp, mut ft) = (0, 0);
        for c in parse_dat(&text).iter().filter(|c| !c.script_off) {
            ft += 1;
            let got = std::panic::catch_unwind(|| run_case(c)).unwrap_or_else(|_| "PANIC".into());
            if got == c.document {
                fp += 1;
            } else if verbose {
                eprintln!("--- {} {:?}\n{}\nexpected:\n{}\ngot:\n{}\n", f.file_name().unwrap().to_string_lossy(), c.fragment, c.data, c.document, got);
            }
        }
        eprintln!("{:<45} {fp}/{ft}", f.file_name().unwrap().to_string_lossy());
        pass += fp;
        total += ft;
    }
    eprintln!("html5lib: {pass}/{total}");
    assert_eq!(pass, total, "html5lib tree-construction failures");
}

/// Parse a document through the incremental parser, `chunk` characters
/// per `write` (as `document.write` after `document.open()`).
fn run_incremental(data: &str, chunk: usize) -> String {
    let mut doc = Document::new();
    let mut p = rabbithole_html::Parser::new(true);
    p.set_insertion_point_at_end();
    let chars: Vec<char> = data.chars().collect();
    let drive = |p: &mut rabbithole_html::Parser, doc: &mut Document| loop {
        match p.run(doc) {
            rabbithole_html::ParseStatus::Script(_) => continue,
            _ => break,
        }
    };
    for piece in chars.chunks(chunk.clamp(1, chars.len().max(1))) {
        p.write(&piece.iter().collect::<String>());
        drive(&mut p, &mut doc);
    }
    p.close();
    drive(&mut p, &mut doc);
    assert!(p.is_finished());
    serialize(&doc, Document::ROOT)
}

/// The incremental parser builds the same trees as the one-shot parser,
/// whole and one character per write.
#[test]
fn html5lib_incremental_matches() {
    let root = std::env::var_os("RH_WPT_ROOT").map(std::path::PathBuf::from).unwrap_or_else(|| "/mnt/hdd5tb/rabbithole/suites/wpt-dom".into());
    let dir = root.join("html/syntax/parsing/resources");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        eprintln!("skipping: no html5lib data at {}", dir.display());
        return;
    };
    let mut files: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().map(|e| e == "dat").unwrap_or(false)).collect();
    files.sort();
    let mut bad = Vec::new();
    let mut n = 0;
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        for c in parse_dat(&text).iter().filter(|c| !c.script_off && c.fragment.is_none()) {
            n += 1;
            let whole = serialize(&rabbithole_html::parse_with_scripting(&c.data, true), Document::ROOT);
            for chunk in [usize::MAX, 1, 3] {
                let got = std::panic::catch_unwind(|| run_incremental(&c.data, chunk)).unwrap_or_else(|_| "PANIC".into());
                if got != whole {
                    bad.push(format!("--- {} chunk {chunk}\n{}\nwhole:\n{}\nincremental:\n{}\n", f.file_name().unwrap().to_string_lossy(), c.data, whole, got));
                    break;
                }
            }
        }
    }
    for b in bad.iter().take(10) {
        eprintln!("{b}");
    }
    assert!(bad.is_empty(), "{} of {n} documents differ when parsed incrementally", bad.len());
}
