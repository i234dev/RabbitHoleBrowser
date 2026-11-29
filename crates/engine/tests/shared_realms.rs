//! Same-origin frames of a page share one agent (one heap, one execution
//! context stack), each with its own realm: objects and functions cross
//! between them directly, scripts of one frame call into another while it
//! runs, and nodes keep their document whichever realm handles them.
//! Frames of another origin get nothing but the cross-origin WindowProxy.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn engine() -> Engine {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    e
}

fn load(engine: &mut Engine, html: &str) -> Page {
    let url = Url::parse("https://example.test/").unwrap();
    let mut page = engine.load_html(html, url, Viewport { width: 800.0, height: 600.0 });
    settle(engine, &mut page);
    page
}

fn settle(engine: &Engine, page: &mut Page) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut quiet = 0;
    while std::time::Instant::now() < deadline && quiet < 5 {
        let busy = page.frames_loading();
        engine.tick(page);
        std::thread::sleep(std::time::Duration::from_millis(10));
        if busy {
            quiet = 0;
        } else {
            quiet += 1;
        }
    }
}

fn eval(engine: &Engine, page: &mut Page, js: &str) -> String {
    engine.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

/// A JavaScript string literal of `s`.
fn js_str(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'").replace('\n', "\\n"))
}

/// Evaluate `js` (statements, the last one's value is the result) with `f`
/// bound to the element with id `frame`.
fn check(engine: &Engine, page: &mut Page, frame: &str, js: &str) -> String {
    eval(engine, page, &format!("var f = document.getElementById('{frame}'); String(eval({}))", js_str(js)))
}

fn escape_attr(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;")
}

fn with_frame(inner: &str) -> String {
    format!(r#"<p id=outer>outer</p><iframe id="f" srcdoc="{}"></iframe>"#, escape_attr(inner))
}

#[test]
fn same_origin_frames_share_objects_with_per_realm_intrinsics() {
    let mut e = engine();
    let mut page = load(&mut e, &with_frame("<p id=inner>inner</p><script>var made = {n: 1}; function add(o) { return o.a + 1; } function kind(x) { return x instanceof Array; }</script>"));
    let checks = [
        // The frame's window is its global itself, not a stand-in.
        ("f.contentWindow.document === f.contentDocument", "true"),
        ("f.contentWindow.made === f.contentWindow.made", "true"),
        ("f.contentWindow.add({a: 41})", "42"),
        // Its intrinsics are its own.
        ("f.contentWindow.Array !== Array", "true"),
        ("f.contentWindow.kind([])", "false"),
        ("f.contentWindow.kind(new f.contentWindow.Array())", "true"),
        ("Object.getPrototypeOf(f.contentWindow.made) === f.contentWindow.Object.prototype", "true"),
        // Its nodes are its realm's wrappers.
        ("f.contentDocument.body instanceof f.contentWindow.HTMLElement", "true"),
        ("f.contentDocument.body instanceof HTMLElement", "false"),
        ("f.contentDocument.getElementById('inner') === f.contentWindow.document.getElementById('inner')", "true"),
        ("f.contentDocument.getElementById('inner').textContent", "inner"),
        // Objects stored across keep their identity.
        ("var mine = {}; f.contentWindow.kept = mine; f.contentWindow.kept === mine", "true"),
        ("f.contentWindow.parent === window && f.contentWindow.top === window", "true"),
        ("f.contentWindow.frameElement === f", "true"),
    ];
    for (js, want) in checks {
        assert_eq!(check(&e, &mut page, "f", js), want, "{js}");
    }
}

#[test]
fn a_frame_calls_into_its_parent_while_the_parent_runs() {
    let mut e = engine();
    let inner = "<script>function relay(n) { return parent.back(n) + 1; } function leaf(n) { return n * 2; }</script>";
    let mut page = load(&mut e, &format!(
        r#"<script>
            var log = [];
            function back(n) {{ log.push('back'); return frames[0].leaf(n) + 1; }}
        </script>{}"#,
        with_frame(inner)
    ));
    // parent -> frame -> parent -> frame, nested on one stack.
    assert_eq!(eval(&e, &mut page, "String(frames[0].relay(10))"), "22");
    assert_eq!(eval(&e, &mut page, "log.join()"), "back");
    // Callbacks registered across realms run with their own realm.
    let out = eval(&e, &mut page, "var got = []; var d = document.getElementById('f').contentDocument; d.body.addEventListener('ping', function (ev) { got.push(ev.type, this === d.body, Array.isArray([]) ); }); d.body.dispatchEvent(new (document.getElementById('f').contentWindow.Event)('ping')); got.join()");
    assert_eq!(out, "ping,true,true");
}

#[test]
fn nodes_of_another_frame_are_never_taken_for_local_ones() {
    let mut e = engine();
    let mut page = load(&mut e, &with_frame("<p id=inner>inner</p>"));
    let checks = [
        // A child native given a parent node, and the other way around.
        ("f.contentDocument.documentElement.contains(document.body)", "false"),
        ("document.documentElement.contains(f.contentDocument.body)", "false"),
        ("f.contentDocument.body.compareDocumentPosition(document.body) & Node.DOCUMENT_POSITION_DISCONNECTED ? 'disconnected' : 'connected'", "disconnected"),
        ("Node.prototype.contains.call(f.contentDocument.documentElement, f.contentDocument.getElementById('inner'))", "true"),
        ("Node.prototype.contains.call(document.documentElement, f.contentDocument.getElementById('inner'))", "false"),
        ("f.contentWindow.Node.prototype.contains.call(document.documentElement, document.getElementById('outer'))", "true"),
        // Moving a node between documents adopts it.
        ("var p = document.createElement('b'); p.textContent = 'moved'; f.contentDocument.body.appendChild(p); p.ownerDocument === f.contentDocument", "true"),
        ("f.contentDocument.body.lastChild.textContent", "moved"),
        ("f.contentDocument.body.lastChild === p", "true"),
        ("var hits = 0; p.addEventListener('poke', function () { hits++; }); f.contentDocument.body.lastChild.dispatchEvent(new Event('poke')); p.dispatchEvent(new f.contentWindow.Event('poke')); hits", "2"),
        ("document.getElementById('outer').textContent", "outer"),
    ];
    for (js, want) in checks {
        assert_eq!(check(&e, &mut page, "f", js), want, "{js}");
    }
}

#[test]
fn removed_frames_keep_their_objects_but_lose_their_document() {
    let mut e = engine();
    let mut page = load(&mut e, &with_frame("<p id=inner>inner</p><script>var data = [1, 2, 3]; function sum() { return data.reduce((a, b) => a + b, 0); }</script>"));
    eval(&e, &mut page, "var f = document.getElementById('f'); var w = f.contentWindow; var d = f.contentDocument; var inner = d.getElementById('inner'); f.remove(); 0");
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "String(w.sum())"), "6");
    assert_eq!(eval(&e, &mut page, "String(w.data.length)"), "3");
    // The old document never resolves to this document's nodes.
    // (The engine dropped that document: its nodes answer like nodes of an
    // empty document or throw, never like this document's.)
    let got = eval(&e, &mut page, "(function () { try { return String(inner.contains(document.body)) + String(document.documentElement.contains(inner)); } catch (e) { return e.name; } })()");
    assert!(got == "falsefalse" || got == "TypeError", "{got}");
    assert_eq!(eval(&e, &mut page, "String(document.getElementById('outer').textContent)"), "outer");
    assert_eq!(eval(&e, &mut page, "try { inner.textContent = 'x'; } catch (e) {} String(document.body.textContent.includes('x'))"), "false");
}

#[test]
fn cross_origin_frames_get_no_objects() {
    let mut e = engine();
    let mut page = load(
        &mut e,
        r#"<script>var mine = {m: 1};</script><iframe id="f" src="data:text/html,<script>var secret = {s: 1}; var probe = (function () { try { return typeof parent.mine; } catch (e) { return e.name; } })();</script>"></iframe><iframe id="s" sandbox="allow-scripts" srcdoc="<script>var secret = {s: 2};</script>"></iframe>"#,
    );
    let checks = [
        ("f.contentDocument === null", "true"),
        ("(function () { try { return String(f.contentWindow.secret); } catch (e) { return e.name; } })()", "SecurityError"),
        ("(function () { try { return typeof f.contentWindow.Array; } catch (e) { return e.name; } })()", "SecurityError"),
        ("f.contentWindow === window", "false"),
    ];
    for (js, want) in checks {
        let got = check(&e, &mut page, "f", js);
        // A cross-origin window answers undefined or throws, never the value.
        if want == "SecurityError" {
            assert!(got == "SecurityError" || got == "undefined", "{js} = {got}");
        } else {
            assert_eq!(got, want, "{js}");
        }
    }
    // A sandboxed document (opaque origin) never joins the parent's agent:
    // whatever its window offers, it is not the frame's global.
    let checks = [
        ("(function () { try { return f.contentWindow.Array === undefined || f.contentWindow.Array === Array; } catch (e) { return true; } })()", "true"),
        ("(function () { try { return f.contentWindow.secret === f.contentWindow.secret; } catch (e) { return false; } })()", "false"),
    ];
    for (js, want) in checks {
        assert_eq!(check(&e, &mut page, "s", js), want, "sandboxed: {js}");
    }
}

#[test]
fn a_frame_scripting_its_parent_during_append_child() {
    let mut e = engine();
    let mut page = load(&mut e, r#"<script>
        var calls = [];
        function closeChild(f) { calls.push('close'); f.remove(); }
        var f = document.createElement('iframe');
        document.body.appendChild(f);
        var s = f.contentDocument.createElement('script');
        s.textContent = 'top.calls.push(typeof top.closeChild);';
        f.contentDocument.body.appendChild(s);
        calls.push('after');
    </script>"#);
    assert_eq!(eval(&e, &mut page, "calls.join()"), "function,after");
}

#[test]
fn a_frame_moves_its_own_frame_into_its_parent() {
    let mut e = engine();
    let grand = "<script>var p = window.frameElement.parentNode; p.setAttribute('data-runs', String(Number(p.getAttribute('data-runs') || 0) + 1));</script>";
    let child = format!(
        "<body><iframe id=g srcdoc=\"{}\"></iframe></body><script>var t = setInterval(function () {{ if (document.body.getAttribute('data-runs')) {{ window.frameElement.parentNode.appendChild(document.getElementById('g')); clearInterval(t); }} }}, 20);</script>",
        escape_attr(grand)
    );
    let mut page = load(&mut e, &format!("<body><iframe srcdoc=\"{}\"></iframe></body>", escape_attr(&child)));
    settle(&e, &mut page);
    // The grandchild ran in the child, then (moved, so reloaded) in the parent.
    assert_eq!(eval(&e, &mut page, "String(document.body.getAttribute('data-runs'))"), "1");
    assert_eq!(eval(&e, &mut page, "String(document.querySelectorAll('iframe').length)"), "2");
}
