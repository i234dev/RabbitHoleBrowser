//! Calling into a same-origin frame that has its own heap is not a structured
//! clone: arguments and results without serialization steps do not throw.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

const CHILD: &str = r#"<script>
    function take(v) { return typeof v; }
    function make(kind) { return make.all[kind](); }
    make.all = [() => new URL('https://example.test/'), () => new Response(), () => new FormData(), () => Promise.resolve(1), () => new WeakMap()];
    var held = new URL('https://example.test/');
</script>"#;

#[test]
fn platform_objects_pass_through_scripted_calls() {
    let html = format!(r#"<!doctype html><iframe srcdoc="{}"></iframe>"#, CHILD.replace('"', "&quot;"));
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    engine.shared_frame_agents = false;
    let mut page = engine.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline && (page.frames_loading() || engine.eval_in_page(&mut page, "typeof frames[0].take") != "'function'") {
        engine.tick(&mut page);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let arguments = engine.eval_in_page(&mut page, r#"[new URL('https://example.test/'), new Response(), new FormData(), Promise.resolve(1), new WeakMap()]
        .map((v) => { try { return frames[0].take(v); } catch (e) { return e.name; } }).join()"#);
    assert_eq!(arguments, "'object,object,object,object,object'");
    let results = engine.eval_in_page(&mut page, "[0, 1, 2, 3, 4].map((kind) => typeof frames[0].make(kind)).concat(typeof frames[0].held).join()");
    assert_eq!(results, "'object,object,object,object,object,object'");
    // The state of a history entry is serialized as the standard says, and the
    // URL argument is a string.
    let history = engine.eval_in_page(&mut page, r#"
        let refused = 'accepted';
        try { frames[0].history.pushState(new URL('https://example.test/'), ''); } catch (e) { refused = e.name; }
        frames[0].history.pushState(null, '', new URL('about:srcdoc#entry'));
        [refused, frames[0].location.hash].join()"#);
    assert_eq!(history, "'DataCloneError,#entry'");
    // Records of this path stay internal, whatever the page replaces.
    let records = engine.eval_in_page(&mut page, r#"
        const seen = [];
        for (const name of ['t', 'v', 'id', 'l', 'p'])
          Object.defineProperty(Object.prototype, name, { configurable: true, get() { seen.push(name); }, set() { seen.push(name); } });
        const push = Array.prototype.push, stringify = JSON.stringify;
        JSON.stringify = function (value) { push.call(seen, 'stringify'); return stringify.apply(JSON, arguments); };
        const type = frames[0].take({ list: [1, { deep: true }] });
        [type, seen.join(' ')].join()"#);
    assert_eq!(records, "'object,'");
}
