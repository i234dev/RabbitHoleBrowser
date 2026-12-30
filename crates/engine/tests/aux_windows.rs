//! `window.open()` popups kept by the engine as auxiliary browsing contexts
//! (`Engine::aux_windows`): scriptable from a same-origin opener, `opener`,
//! named targets, navigation, messages back, `close()`.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load_with(aux: bool, html: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.aux_windows = aux;
    let mut page = engine.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    settle(&engine, &mut page);
    (engine, page)
}

fn load(html: &str) -> (Engine, Page) {
    load_with(true, html)
}

fn settle(engine: &Engine, page: &mut Page) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut quiet = 0;
    while std::time::Instant::now() < deadline && quiet < 5 {
        let loading = page.frames_loading();
        engine.tick(page);
        if loading { quiet = 0; } else { quiet += 1; }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn assert_js(engine: &Engine, page: &mut Page, script: &str) {
    assert_eq!(engine.eval_in_page(page, script), "true", "{script}");
}

#[test]
fn blank_popup_is_a_top_level_context_scriptable_by_its_opener() {
    let (engine, mut page) = load("<!doctype html><body></body>");
    assert_js(&engine, &mut page, r#"(function () {
        var w = window.open();
        if (!w || w.closed || w.opener !== window || w.top !== w || w.parent !== w) return false;
        if (window.length !== 0 || document.querySelector('iframe')) return false;
        var p = w.document.createElement('p');
        p.textContent = 'hello';
        w.document.body.appendChild(p);
        return w.document.body.textContent === 'hello' && w.location.href === 'about:blank' && w.document.URL === 'about:blank';
    })()"#);
}

#[test]
fn close_marks_the_popup_closed_and_removes_it() {
    let (engine, mut page) = load("<!doctype html><body></body>");
    assert_js(&engine, &mut page, "window.w = window.open(); w.close(); w.closed");
    settle(&engine, &mut page);
    assert_js(&engine, &mut page, "w.closed && w.opener === null");
    assert_js(&engine, &mut page, "var again = window.open(); !again.closed");
}

#[test]
fn named_popups_are_reused_and_not_named_children() {
    let (engine, mut page) = load("<!doctype html><body></body>");
    assert_js(&engine, &mut page, r#"(function () {
        var a = window.open('about:blank', 'target');
        var b = window.open('about:blank', 'target');
        return a === b && a.name === 'target' && window.target === undefined && window.length === 0;
    })()"#);
}

#[test]
fn popup_navigates_and_reports_back_to_its_opener() {
    let (engine, mut page) = load(r#"<!doctype html><script>
        window.got = [];
        addEventListener('message', function (e) { got.push(e.data + ':' + (e.source === window.popup)); });
        window.popup = window.open('data:text/html,<script>opener.postMessage("ready", "*")<\/script>');
    </script>"#);
    settle(&engine, &mut page);
    assert_js(&engine, &mut page, "got.length === 1 && got[0] === 'ready:true'");
    // Navigating the popup again from the opener.
    assert_js(&engine, &mut page, r#"popup.location = 'data:text/html,<script>opener.postMessage("second", "*")<\/script>'; true"#);
    settle(&engine, &mut page);
    assert_js(&engine, &mut page, "got.length === 2 && got[1] === 'second:true'");
}

#[test]
fn noopener_popups_are_not_returned_and_have_no_opener() {
    let (engine, mut page) = load(r#"<!doctype html><script>
        window.result = window.open('data:text/html,<script>parent.postMessage(String(opener), "*")<\/script>', '_blank', 'noopener');
        window.seen = [];
        addEventListener('message', function (e) { seen.push(e.data); });
    </script>"#);
    settle(&engine, &mut page);
    assert_js(&engine, &mut page, "result === null");
}

#[test]
fn without_the_option_open_stays_with_the_embedder() {
    let (engine, mut page) = load_with(false, "<!doctype html><body></body>");
    assert_js(&engine, &mut page, "window.open('about:blank') === null");
}

#[test]
fn link_targets_open_named_popups_and_blank_links_have_no_opener() {
    let (engine, mut page) = load(r#"<!doctype html><script>
        window.name = 'top';
        window.got = [];
        addEventListener('message', function (e) { got.push(JSON.stringify(e.data)); });
        var info = 'data:text/html,<script>(opener||parent).postMessage({name:window.name,opener:!!window.opener,top:window.top===window},"*")<\/script>';
        function click(target, rel) {
            var a = document.createElement('a');
            a.href = info;
            if (target) a.target = target;
            if (rel) a.rel = rel;
            document.body.appendChild(a);
            a.click();
        }
        click('linked');
        click('_blank');
    </script><body></body>"#);
    settle(&engine, &mut page);
    // The `_blank` popup has no opener: its message goes to itself, not here.
    assert_js(&engine, &mut page, r#"got.length === 1 && got[0] === '{"name":"linked","opener":true,"top":true}'"#);
    // Naming the same target again reuses the popup.
    assert_js(&engine, &mut page, "click('linked'); true");
    settle(&engine, &mut page);
    assert_js(&engine, &mut page, "got.length === 2 && got[1] === got[0]");
}

#[test]
fn form_targets_a_named_popup_and_window_name_outlives_navigation() {
    let (engine, mut page) = load(r#"<!doctype html><script>
        window.popup = window.open('about:blank', 'target');
        popup.name = 'renamed';
    </script><form id="f" method="get" action="about:blank" target="renamed"></form>"#);
    settle(&engine, &mut page);
    assert_js(&engine, &mut page, "var before = popup; document.getElementById('f').submit(); true");
    settle(&engine, &mut page);
    // The form reached the existing popup by its new name and the name survived.
    assert_js(&engine, &mut page, "popup.name === 'renamed' && window.open('about:blank', 'renamed') === before");
}

#[test]
fn opener_is_replaceable_and_null_disowns() {
    let (engine, mut page) = load("<!doctype html><body></body>");
    assert_js(&engine, &mut page, r#"(function () {
        var w = window.open();
        w.opener = 'immaterial';
        if (w.opener !== 'immaterial') return false;
        var w2 = window.open();
        w2.opener = null;
        return w2.opener === null && w2.name === '';
    })()"#);
}

#[test]
fn popup_navigated_to_about_srcdoc_gets_an_opaque_error_page() {
    let (engine, mut page) = load("<!doctype html><body></body>");
    assert_js(&engine, &mut page, "window.w = window.open(); w.location = 'about:srcdoc'; true");
    settle(&engine, &mut page);
    assert_js(&engine, &mut page, "var blocked = false; try { w.origin; } catch (e) { blocked = e.name === 'SecurityError'; } blocked");
}

#[test]
fn a_page_with_a_strict_policy_still_writes_into_its_blank_windows() {
    let (engine, mut page) = load("<!doctype html><meta http-equiv=Content-Security-Policy content=\"default-src 'self'; script-src 'nonce-n'; style-src 'nonce-n'\"><body></body>");
    // Through the DOM, and as a print window: with the nonce, scripts and styles of its own too.
    assert_js(&engine, &mut page, r#"(function () {
        var w = window.open('about:blank', '_blank');
        w.document.title = 'Receipt';
        w.document.body.innerHTML = '<p id=p>text</p>';
        w.document.getElementById('p').style.color = 'red';
        return w.document.body.textContent === 'text' && w.document.title === 'Receipt' && w.getComputedStyle(w.document.getElementById('p')).color === 'rgb(255, 0, 0)';
    })()"#);
    assert_js(&engine, &mut page, r#"(function () {
        window.w = window.open('', 'print');
        w.document.open();
        w.document.write('<!doctype html><title>Print</title><style nonce=n>p { margin-left: 5px }</style><style>p { margin-left: 9px }</style><p id=p>text</p>'
            + '<script nonce=n>window.ran = 1<\/script><script>window.other = 1<\/script>');
        w.document.close();
        return true;
    })()"#);
    settle(&engine, &mut page);
    assert_js(&engine, &mut page, "w.document.title === 'Print' && w.ran === 1 && w.other === undefined && w.getComputedStyle(w.document.getElementById('p')).marginLeft === '5px'");
}
