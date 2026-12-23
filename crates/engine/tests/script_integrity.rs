//! `integrity` on the scripts of a page's markup.

use rabbithole_engine::{Engine, Viewport};
use std::time::{Duration, Instant};

#[path = "../../../app/tests/support/integrity_site.rs"]
mod integrity_site;

#[test]
fn markup_scripts_run_only_what_their_integrity_allows() {
    let url = integrity_site::start();
    let view = Viewport { width: 800.0, height: 600.0 };
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    // The second load takes the scripts from the HTTP cache, where the ones
    // refused the first time are refused again.
    for _ in 0..2 {
        let mut page = engine.load(&url, view).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let result = loop {
            let _ = engine.tick(&mut page);
            let result = engine.eval_in_page(&mut page, "window.result").trim_matches(['\'', '"']).to_string();
            if result != "pending" || Instant::now() >= deadline {
                break result;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(result, integrity_site::EXPECTED);
    }
    assert_eq!(integrity_site::refused_fetches(), 1);
}
