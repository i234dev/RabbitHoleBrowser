//! CryptoKeys stored by the published 0.2.80, of every kind it can make, are
//! read back, work and keep their usages and extractability.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

const KEYS: &str = include_str!("fixtures/idb-keys-0.2.80/keys.js");
/// The database of http://127.0.0.1:8765, with generated test keys only.
const STORE: &[u8] = include_bytes!("fixtures/idb-keys-0.2.80/325e82fcfa07cdfbdc337107102efdb761dc42a0ff310de70f057b3ef61042f5.idb");

#[test]
fn keys_stored_by_0_2_80_are_read_and_used() {
    let dir = std::env::temp_dir().join(format!("rh-idb-keys-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("325e82fcfa07cdfbdc337107102efdb761dc42a0ff310de70f057b3ef61042f5.idb"), STORE).unwrap();
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    engine.set_indexed_db_storage_path(dir.clone()).unwrap();
    let html = format!("<!doctype html><script>{KEYS}</script>");
    let mut page = engine.load_html(&html, Url::parse("http://127.0.0.1:8765/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let result = loop {
        engine.tick(&mut page);
        let result = engine.eval_in_page(&mut page, "String(window.result)");
        if result != "'undefined'" || std::time::Instant::now() >= deadline {
            break result;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(result, "'read 107 checks 344 failures []'");
}
