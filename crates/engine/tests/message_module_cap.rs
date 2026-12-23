//! The table of one agent cluster holds a bounded number of bytes of module
//! binaries. (One test: the cap and the count are the process's.)

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

/// `module(name)` is a module of 12 bytes: one empty custom section.
const PAGE: &str = r#"<!doctype html><script>
    var arrived = 0, other = '';
    const module = name => new WebAssembly.Module(new Uint8Array([0,97,115,109,1,0,0,0, 0,2,1,name]));
    const send = name => { try { postMessage(module(name), '*'); return 'sent'; }
        catch (e) { return e.name + ' ' + (e instanceof DOMException); } };
    addEventListener('message', e => { if (e.data instanceof WebAssembly.Module) arrived++; else other = e.data; });
</script><iframe sandbox="allow-scripts" srcdoc="<script>
    for (const name of [68, 69, 70]) structuredClone(new WebAssembly.Module(new Uint8Array([0,97,115,109,1,0,0,0, 0,2,1,name])));
    parent.postMessage('kept', '*')</script>"></iframe>"#;

#[test]
fn a_cluster_keeps_modules_up_to_its_cap() {
    rabbithole_engine::script::override_message_module_cap(36);
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load_html(PAGE, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let wait = |engine: &mut Engine, page: &mut rabbithole_engine::Page, js: &str| {
        while engine.eval_in_page(page, js) != "true" && std::time::Instant::now() < deadline {
            engine.tick(page);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(engine.eval_in_page(page, js), "true", "{js}");
    };
    // The sandboxed frame is a cluster of its own, and fills its own table.
    wait(&mut engine, &mut page, "other === 'kept'");
    assert_eq!(rabbithole_engine::script::message_module_bytes(), 36);
    assert_eq!(engine.eval_in_page(&mut page, "[send(65), send(66), send(67)].join()"), "'sent,sent,sent'");
    assert_eq!(engine.eval_in_page(&mut page, "send(71)"), "'DataCloneError true'");
    // What is in the table is still sent.
    assert_eq!(engine.eval_in_page(&mut page, "send(65)"), "'sent'");
    wait(&mut engine, &mut page, "arrived === 4");
    assert_eq!(rabbithole_engine::script::message_module_bytes(), 72);
    drop(page);
    assert_eq!(rabbithole_engine::script::message_module_bytes(), 0);
}
