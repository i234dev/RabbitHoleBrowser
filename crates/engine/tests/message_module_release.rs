//! The binaries kept so messages can carry modules are freed with the last
//! realm of their agent cluster. (One test: the count is the process's.)

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

const CLONE: &str = "structuredClone(new WebAssembly.Module(new Uint8Array([0,97,115,109,1,0,0,0])))";

#[test]
fn leaving_a_page_or_removing_a_frame_frees_the_modules_of_its_cluster() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    // A sandboxed frame has an opaque origin, so a cluster of its own.
    let html = format!(r#"<!doctype html><iframe sandbox="allow-scripts" srcdoc="<script>{CLONE}; parent.postMessage('kept', '*')</script>"></iframe>
        <script>var kept = ''; addEventListener('message', e => kept = e.data);</script>"#);
    let url = || Url::parse("https://example.test/").unwrap();
    let viewport = Viewport { width: 800.0, height: 600.0 };
    let mut page = engine.load_html(&html, url(), viewport);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while engine.eval_in_page(&mut page, "kept") != "'kept'" && std::time::Instant::now() < deadline {
        engine.tick(&mut page);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(rabbithole_engine::script::message_module_bytes(), 8);
    engine.eval_in_page(&mut page, "document.querySelector('iframe').remove()");
    while rabbithole_engine::script::message_module_bytes() != 0 && std::time::Instant::now() < deadline {
        engine.tick(&mut page);
        page.collect_garbage();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(rabbithole_engine::script::message_module_bytes(), 0, "after the frame was removed");
    engine.eval_in_page(&mut page, CLONE);
    assert_eq!(rabbithole_engine::script::message_module_bytes(), 8);
    drop(page);
    assert_eq!(rabbithole_engine::script::message_module_bytes(), 0, "after the page was left");
}
