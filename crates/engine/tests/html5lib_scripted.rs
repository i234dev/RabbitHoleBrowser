//! The html5lib tree-construction cases that need script execution
//! (`scripted_*.dat` from web-platform-tests'
//! `html/syntax/parsing/resources/`), loaded through the engine so that
//! parser-inserted scripts run and `document.write` feeds the parser.
//! Skipped when no WPT checkout is present (set `RH_WPT_ROOT`);
//! `RH_HTML5LIB_VERBOSE=1` prints every failure.

#[path = "../../html/tests/support/html5lib_dat.rs"]
mod dat;

use rabbithole_dom::Document;
use rabbithole_engine::{net::Url, Engine, Viewport};

#[test]
fn html5lib_scripted_tree_construction() {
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
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("scripted_"))
        .collect();
    files.sort();
    let mut engine = Engine::new_bundled_fonts_only();
    engine.loader.load_images = false;
    let (mut pass, mut total) = (0, 0);
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        let (mut fp, mut ft) = (0, 0);
        for c in dat::parse_dat(&text).iter().filter(|c| !c.script_off && c.fragment.is_none()) {
            ft += 1;
            let page = engine.load_html(&c.data, Url::parse("https://example.test/").unwrap(), Viewport { width: 800., height: 600. });
            let got = dat::serialize(&page.doc, Document::ROOT);
            if got == c.document {
                fp += 1;
            } else if verbose {
                eprintln!("--- {}\n{}\nexpected:\n{}\ngot:\n{}\n", f.file_name().unwrap().to_string_lossy(), c.data, c.document, got);
            }
        }
        eprintln!("{:<45} {fp}/{ft}", f.file_name().unwrap().to_string_lossy());
        pass += fp;
        total += ft;
    }
    eprintln!("html5lib scripted: {pass}/{total}");
    assert_eq!(pass, total, "html5lib scripted tree-construction failures");
}
