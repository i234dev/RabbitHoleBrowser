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
    e.shared_frame_agents = true;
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
fn adopted_controls_focus_and_blur_in_their_new_document() {
    let mut engine = engine();
    let mut page = load(&mut engine, &with_frame("<p>child</p>"));
    let result = check(&engine, &mut page, "f", r#"
        const doc = f.contentDocument;
        const input = document.createElement('input');
        doc.body.append(input);
        input.focus();
        const focused = doc.activeElement === input && document.activeElement === f;
        input.blur();
        focused && doc.activeElement === doc.body;
    "#);
    assert_eq!(result, "true");
}

#[test]
fn a_range_created_in_the_parent_drives_editing_in_the_frame() {
    let mut engine = engine();
    let mut page = load(&mut engine, &with_frame("<div id=editor contenteditable>abc</div>"));
    let selected = check(&engine, &mut page, "f", r#"
        const doc = f.contentDocument;
        const editor = doc.getElementById('editor');
        editor.focus();
        const range = document.createRange();
        range.setStart(editor.firstChild, 3);
        range.collapse(true);
        const selection = doc.getSelection();
        selection.removeAllRanges();
        selection.addRange(range);
        selection.getRangeAt(0) === range;
    "#);
    assert_eq!(selected, "true");
    engine.key_input(&mut page, "x", "KeyX", true, Default::default());
    assert_eq!(check(&engine, &mut page, "f", "f.contentDocument.getElementById('editor').textContent"), "abcx");
}

#[test]
fn accessing_a_running_iframe_from_its_timer_callback_preserves_the_document() {
    let mut e = engine();
    let mut page = load(&mut e, &with_frame("<p id=marker>original</p>"));
    eval(&e, &mut page, r#"
        var observed;
        const frame = document.getElementById('f');
        const originalWindow = frame.contentWindow;
        const originalDocument = frame.contentDocument;
        originalWindow.setTimeout(() => {
            observed = [
                frame.contentWindow === originalWindow,
                frame.contentDocument === originalDocument,
                frame.contentDocument.getElementById('marker')?.textContent,
                frame.contentWindow.location.href,
            ].join(',');
        }, 0);
    "#);
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "observed"), "true,true,original,about:srcdoc");
}

#[test]
fn response_body_buffers_use_the_receivers_realm() {
    let mut e = engine();
    let mut page = load(&mut e, &with_frame("<p>receiver</p>"));
    eval(&e, &mut page, r#"
        var bufferRealms;
        (async () => {
            const realm = frames[0];
            const arrayBuffer = await Response.prototype.arrayBuffer.call(new realm.Response(new realm.Uint8Array([1])));
            const bytes = await Response.prototype.bytes.call(new realm.Response(new realm.Uint8Array([2])));
            bufferRealms = [
                Object.getPrototypeOf(arrayBuffer) === realm.ArrayBuffer.prototype,
                Object.getPrototypeOf(bytes) === realm.Uint8Array.prototype,
                Object.getPrototypeOf(bytes.buffer) === realm.ArrayBuffer.prototype,
                new Uint8Array(arrayBuffer)[0], bytes[0],
            ].join();
        })().catch(error => bufferRealms = String(error));
    "#);
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "bufferRealms"), "true,true,true,1,2");
}

#[test]
fn custom_element_prototype_fallback_uses_new_target_realm() {
    let mut e = engine();
    let mut page = load(&mut e, &with_frame("<p>inner</p>"));
    let result = check(&e, &mut page, "f", r#"
        const w = f.contentWindow;
        function test(name, interfaceName, extendsTag) {
            let defining = true;
            function Test() { return Reflect.construct(w[interfaceName], [], new.target); }
            const NewTarget = new w.Proxy(Test, {
                get(target, key) {
                    if (key === 'prototype') return defining ? {} : null;
                    return Reflect.get(target, key);
                }
            });
            w.customElements.define(name, NewTarget, extendsTag ? {extends: extendsTag} : {});
            defining = false;
            const el = new NewTarget();
            return Object.getPrototypeOf(el) === window[interfaceName].prototype && el.ownerDocument === w.document;
        }
        [test('x-autonomous-test', 'HTMLElement', ''), test('x-built-in-test', 'HTMLParagraphElement', 'p')].join(',');
    "#);
    assert_eq!(result, "true,true");
}

#[test]
fn frame_dom_mutations_deliver_custom_element_reactions_before_returning() {
    let mut e = engine();
    let mut page = load(&mut e, &with_frame("<title>Frame</title>"));
    let result = check(&e, &mut page, "f", r#"
        const w = f.contentWindow;
        const d = w.document;
        const reactions = [];
        class XFrame extends w.HTMLElement {
            constructor() { super(); reactions.push('construct:' + this.isConnected); }
            connectedCallback() { reactions.push('connect:' + this.parentNode.localName); }
            disconnectedCallback() { reactions.push('disconnect:' + (d.body && d.body.id)); }
        }
        w.customElements.define('x-frame-reaction', XFrame);
        const text = d.querySelector('title');
        text.append(d.createElement('x-frame-reaction'));
        text.text = 'new title';
        d.body.append(d.createElement('x-frame-reaction'));
        const replacement = d.createElement('body');
        replacement.id = 'replaced';
        replacement.append(d.createElement('x-frame-reaction'));
        d.body = replacement;
        const host = d.createElement('div');
        host.attachShadow({mode: 'open'}).innerHTML = '<x-frame-reaction></x-frame-reaction>';
        const template = d.createElement('template');
        template.innerHTML = '<x-frame-reaction></x-frame-reaction>';
        d.open();
        reactions.join('|');
    "#);
    assert_eq!(result, "construct:false|connect:title|disconnect:|construct:false|connect:body|construct:false|disconnect:replaced|connect:body|construct:false|disconnect:null");
}

#[test]
fn moving_custom_elements_to_a_frame_delivers_disconnection_before_adoption() {
    let mut e = engine();
    let mut page = load(&mut e, &with_frame("<title>Frame</title>"));
    let result = check(&e, &mut page, "f", r#"
        const target = f.contentDocument;
        let reactions = [];
        class XMoving extends HTMLElement {
            connectedCallback() { reactions.push('connected:' + (this.ownerDocument === target)); }
            disconnectedCallback() { reactions.push('disconnected:' + (this.ownerDocument === target) + ':' + this.isConnected); }
            adoptedCallback(from, to) { reactions.push('adopted:' + (from === document && to === target)); }
        }
        customElements.define('x-moving-reaction', XMoving);
        function move(wrapped) {
            const element = document.createElement('x-moving-reaction');
            const parent = wrapped ? document.createElement('section') : element;
            if (wrapped) parent.appendChild(element);
            document.body.appendChild(parent);
            reactions = [];
            target.body.appendChild(parent);
            return reactions.join(',') + ':' + (parent.ownerDocument === target && element instanceof XMoving);
        }
        function adoptDetached() {
            const element = document.createElement('x-moving-reaction');
            reactions = [];
            return (target.adoptNode(element) === element) + ':' + reactions.join(',');
        }
        [move(false), move(true), adoptDetached()].join('|');
    "#);
    assert_eq!(result, "disconnected:true:true,adopted:true,connected:true:true|disconnected:true:true,adopted:true,connected:true:true|true:adopted:true");
}

#[test]
fn moving_a_shadow_host_to_a_frame_adopts_its_root_and_custom_element() {
    let mut e = engine();
    let mut page = load(&mut e, &with_frame("<title>Frame</title>"));
    let result = check(&e, &mut page, "f", r#"
        const target = f.contentDocument;
        const trace = [];
        class XShadowChild extends HTMLElement {
            disconnectedCallback() { trace.push('disconnected'); }
            adoptedCallback(from, to) { trace.push('adopted:' + (from === document && to === target)); }
            connectedCallback() { trace.push('connected:' + (this.ownerDocument === target)); }
        }
        customElements.define('x-shadow-child', XShadowChild);
        const host = document.createElement('div');
        const root = host.attachShadow({mode: 'open'});
        const child = root.appendChild(document.createElement('x-shadow-child'));
        document.body.appendChild(host);
        trace.length = 0;
        target.body.appendChild(host);
        [...trace, host.shadowRoot === root, root.firstChild === child,
            root.ownerDocument === target, child.ownerDocument === target,
            child instanceof XShadowChild, child.matches(':defined')].join('|');
    "#);
    assert_eq!(result, "disconnected|adopted:true|connected:true|true|true|true|true|true|true");
}

#[test]
fn appending_a_shadow_root_to_a_frame_moves_only_its_children() {
    let mut e = engine();
    let mut page = load(&mut e, &with_frame("<title>Frame</title>"));
    let result = check(&e, &mut page, "f", r#"
        const target = f.contentDocument;
        const trace = [];
        class XShadowFragmentChild extends HTMLElement {
            disconnectedCallback() { trace.push('disconnected'); }
            adoptedCallback(from, to) { trace.push('adopted:' + (from === document && to === target)); }
            connectedCallback() { trace.push('connected:' + (this.ownerDocument === target)); }
        }
        customElements.define('x-shadow-fragment-child', XShadowFragmentChild);
        const host = document.body.appendChild(document.createElement('div'));
        const root = host.attachShadow({mode: 'open'});
        const child = root.appendChild(document.createElement('x-shadow-fragment-child'));
        trace.length = 0;
        const returned = target.body.appendChild(root);
        [...trace, returned === root, host.shadowRoot === root, root.ownerDocument === document,
            root.host === host, root.childNodes.length, child.ownerDocument === target,
            target.body.firstChild === child, child instanceof XShadowFragmentChild].join('|');
    "#);
    assert_eq!(result, "disconnected|adopted:true|connected:true|true|true|true|true|0|true|true|true");
}

#[test]
fn custom_element_construction_errors_report_to_the_definition_global() {
    let mut e = engine();
    let mut page = load(&mut e, &format!("{}<iframe id=owner srcdoc='<p>Owner</p>'></iframe>",
        with_frame("<script>globalThis.Test = class extends HTMLElement { constructor() { throw new Error('test'); } };</script>")));
    let result = check(&e, &mut page, "f", r#"
        const definition = f.contentWindow;
        const owner = document.getElementById('owner').contentWindow;
        const seen = [];
        definition.addEventListener('error', event => {
            seen.push(event.target === definition, event.error instanceof definition.Error);
            event.preventDefault();
        });
        owner.addEventListener('error', () => seen.push('owner'));
        owner.customElements.define('x-definition-error', definition.Test);
        const failed = owner.document.createElement('x-definition-error');
        [failed instanceof owner.HTMLUnknownElement, ...seen].join(',');
    "#);
    assert_eq!(result, "true,true,true");
}

#[test]
fn custom_element_callback_errors_report_to_the_callbacks_realm() {
    let mut e = engine();
    let mut page = load(&mut e, &with_frame("<title>Callbacks</title>"));
    let result = check(&e, &mut page, "f", r#"
        const target = f.contentWindow;
        const marker = new Error('marker');
        target.savedError = marker;
        const seen = [];
        window.addEventListener('error', event => { seen.push('owner'); event.preventDefault(); });
        target.onerror = function (message, source, line, column, error) {
            seen.push(this === target, error === marker, message);
            return true;
        };
        target.addEventListener('error', function (event) {
            seen.push(this === event.currentTarget, event.target === target, event.error === marker);
            event.preventDefault();
        });
        target.reportError = () => seen.push('overwritten');
        class XReported extends HTMLElement {}
        XReported.prototype.connectedCallback = new target.Function('throw savedError');
        customElements.define('x-reported', XReported);
        const element = document.createElement('x-reported');
        document.body.appendChild(element);
        [...seen, element instanceof XReported].join('|');
    "#);
    assert_eq!(result, "true|true|marker|true|true|true|true");
}

#[test]
fn window_event_targets_use_the_callers_window_identity() {
    let mut e = engine();
    let mut page = load(&mut e, &with_frame(r#"<script>
        window.addEventListener('probe', function (event) {
            window.seen = this === window && document.defaultView === window && event.target === window &&
                event.currentTarget === window && event.composedPath()[0] === window;
        });
    </script>"#));
    let result = check(&e, &mut page, "f", r#"
        const w = f.contentWindow;
        let observed, objectObserved;
        w.addEventListener('probe', function (event) {
            observed = this === w && event.target === w &&
                event.currentTarget === w && event.composedPath()[0] === w &&
                f.contentDocument.defaultView === w && w.document.defaultView === w;
        }, {once: true});
        const observer = {
            handleEvent(event) { objectObserved = this === observer && event.currentTarget === w; }
        };
        w.addEventListener('probe', observer);
        const event = new w.Event('probe');
        w.dispatchEvent(event);
        [observed, objectObserved, w.seen, event.target === w, event.currentTarget === null,
            document.defaultView === window, document.implementation.createHTMLDocument().defaultView === null].join(',');
    "#);
    assert_eq!(result, "true,true,true,true,true,true,true");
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
fn window_proxy_keeps_identity_across_navigation_while_its_document_changes() {
    let mut e = engine();
    let mut page = load(&mut e, &with_frame("<script>var state = {revision: 'first'};</script>"));
    eval(&e, &mut page, "var frame = document.getElementById('f'), saved = frame.contentWindow, first = saved.state, firstDocument = saved.document;");
    let second = js_str("<script>var state = {revision: 'second'};</script>");
    eval(&e, &mut page, &format!("frame.srcdoc = {second}"));
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "[saved === frame.contentWindow, saved.document !== firstDocument, first.revision, saved.state.revision].join()"), "true,true,first,second");

    eval(&e, &mut page, "frame.removeAttribute('srcdoc'); frame.src = 'data:text/html,<script>var state = {revision: 3};</script>';");
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "[saved === frame.contentWindow, (function () { try { saved.document; return 'readable'; } catch (e) { return e.name; } })(), (function () { try { return typeof saved.state; } catch (e) { return e.name; } })(), first.revision].join()"), "true,SecurityError,SecurityError,first");
}

#[test]
fn same_origin_frame_can_return_a_live_node_iterator() {
    let mut e = engine();
    let mut page = load(&mut e, &with_frame(r#"<script>
        function createIterator() {
            const iterator = parent.document.createNodeIterator(parent.document.body, NodeFilter.SHOW_ELEMENT, () => {
                iterator.filterCalls++;
                return NodeFilter.FILTER_ACCEPT;
            });
            iterator.filterCalls = 0;
            return iterator;
        }
    </script>"#));
    assert_eq!(eval(&e, &mut page, r#"
        var iterator = document.getElementById('f').contentWindow.createIterator();
        [iterator instanceof NodeIterator, iterator.root === document.body, iterator.nextNode() === document.body, iterator.filterCalls].join()
    "#), "true,true,true,1");
    assert_eq!(eval(&e, &mut page, r#"
        document.getElementById('f').remove();
        let error = '';
        try { iterator.nextNode(); } catch (e) { error = e.name; }
        [error, iterator.filterCalls].join();
    "#), "TypeError,1");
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

/// A page without scripts gets its realm while the one of a frame is set up,
/// when the frame's handler is the first script to run. What the page's realm
/// needs is not the frame's: it stays when the frame is removed.
#[test]
fn a_page_outlives_the_frame_whose_script_ran_first() {
    let mut engine = engine();
    let mut page = load(&mut engine, r#"<style>body{margin:0}iframe{display:block;border:0;width:300px;height:200px}</style>
        <iframe id="f" srcdoc="<style>body{margin:0}button{display:block;width:200px;height:100px}</style><button onclick='parent.document.title = 1'>go</button>"></iframe>"#);
    engine.pointer_down(&mut page, 20.0, 20.0, 0, Default::default());
    engine.pointer_up(&mut page, 20.0, 20.0, 0, Default::default());
    settle(&engine, &mut page);
    assert_eq!(page.doc.title().as_deref(), Some("1"), "the click ran the handler in the frame");
    eval(&engine, &mut page, "document.getElementById('f').remove()");
    settle(&engine, &mut page);
    for _ in 0..2 {
        page.collect_garbage();
    }
    // A long task is reported to a function that only the page's realm holds.
    assert_eq!(eval(&engine, &mut page, "var t = Date.now(); while (Date.now() - t < 80) {} 'done'"), "done");
    assert_eq!(eval(&engine, &mut page, "var d = document.createElement('div'); d.innerHTML = '<p>a</p>'; d.attributes.length + d.firstChild.localName"), "0p");
    // The frame's realm was the first of the heap and is gone: new frames get realms of their own.
    eval(&engine, &mut page, "for (const id of ['g', 'h']) { const e = document.createElement('iframe'); e.id = id; e.srcdoc = '<p>' + id; document.body.append(e); }");
    settle(&engine, &mut page);
    let own = "var g = document.getElementById('g'), h = document.getElementById('h'); [g.contentDocument === document, h.contentDocument === document, g.contentWindow.Array === h.contentWindow.Array, g.contentWindow.Array === Array, h.contentWindow.Array === Array, g.contentDocument.body.textContent, h.contentDocument.body.textContent, frames.length].join()";
    assert_eq!(eval(&engine, &mut page, own), "false,false,false,false,false,g,h,2");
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
        ("f.contentDocument === null", "true"),
        ("(function () { try { return f.contentWindow.Array === undefined || f.contentWindow.Array === Array; } catch (e) { return true; } })()", "true"),
        ("(function () { try { return typeof f.contentWindow.secret; } catch (e) { return 'undefined'; } })()", "undefined"),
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

/// A page creating and removing same-origin frames (an ad slot refreshed
/// a thousand times) keeps a bounded heap: the realm of a removed frame is
/// collected once nothing refers to its objects.
#[test]
fn realms_of_removed_frames_are_collected() {
    let mut e = engine();
    let mut page = load(&mut e, "<p id=outer>outer</p><script>var kept = [];</script>");
    let batch = |e: &Engine, page: &mut Page| {
        let r = eval(e, page, "(function () { for (let i = 0; i < 10; i++) { const f = document.createElement('iframe'); document.body.appendChild(f); const w = f.contentWindow; w.payload = new w.Array(200).fill(0).map(() => ({})); f.contentDocument.body.innerHTML = '<p>ad</p><div><span>x</span></div>'; w.addEventListener('message', () => {}); f.remove(); } return 'ok'; })()");
        assert_eq!(r, "ok");
        for _ in 0..2 {
            e.tick(page);
        }
    };
    let measure = |e: &Engine, page: &mut Page| -> (usize, usize) {
        page.script.host.as_mut().expect("script host").gc();
        e.tick(page);
        let host = page.script.host.as_mut().expect("script host");
        host.gc();
        host.gc();
        (host.realm().heap.live_count, host.realm().live_realm_count())
    };
    // (A page has at most 16 frames at once: removed ones go at the next
    // sync, so they are made ten at a time.)
    for _ in 0..10 {
        batch(&e, &mut page);
    }
    let (live_a, realms_a) = measure(&e, &mut page);
    for _ in 0..90 {
        batch(&e, &mut page);
    }
    let (live_b, realms_b) = measure(&e, &mut page);
    assert!(live_b <= live_a + live_a / 10, "heap grew from {live_a} to {live_b} live objects after 1000 frames");
    assert!(realms_b <= realms_a + 5 && realms_b < 20, "live realms grew from {realms_a} to {realms_b}");
    // A removed frame's objects that are still referenced keep working.
    let r = eval(&e, &mut page, "(function () { const f = document.createElement('iframe'); document.body.appendChild(f); kept.push(f.contentWindow, f.contentWindow.Array.of(1, 2, 3)); f.remove(); return kept.length; })()");
    assert_eq!(r, "2");
    for _ in 0..3 {
        e.tick(&mut page);
    }
    let _ = measure(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "String(kept[1].map(x => x * 2).join() + kept[0].Math.max(1, 5))"), "2,4,65");
    assert_eq!(eval(&e, &mut page, "document.getElementById('outer').textContent"), "outer");
}

#[test]
fn realms_of_removed_frames_are_collected_without_explicit_collections() {
    // Making and dropping frames allocates few objects in the page's own
    // heap: the frames' realms (and the documents they hold) must still be
    // collected as they pile up, not only when the heap grows.
    let mut e = engine();
    let mut page = load(&mut e, "<p>outer</p>");
    for _ in 0..24 {
        let r = eval(&e, &mut page, "(function () { for (let i = 0; i < 10; i++) { const f = document.createElement('iframe'); document.body.appendChild(f); getComputedStyle(f.contentDocument.body).marginLeft; f.remove(); } return 'ok'; })()");
        assert_eq!(r, "ok");
        for _ in 0..2 {
            e.tick(&mut page);
        }
    }
    let live = page.script.host.as_mut().expect("script host").realm().live_realm_count();
    // (A collection is due about every twelve dropped frames, and goes on in
    // slices of time, so a few dozen can be alive at once, and more on a busy
    // machine; without it all 240 would be.)
    assert!(live <= 120, "{live} realms alive after making 240 frames");
}

/// What a document was doing when its frame went must not keep its realm:
/// the first of these is a page that changes something as it loads.
#[test]
fn realms_of_removed_frames_are_collected_whatever_they_were_doing() {
    // Takes requests and never answers.
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    std::thread::spawn(move || server.incoming().collect::<Vec<_>>());
    let documents = [
        ("load change", "<p id=p>a</p><script>addEventListener('load', () => { p.textContent = 'b'; });</script>"),
        ("load insertion", "<ul id=u></ul><script>addEventListener('load', () => { u.appendChild(document.createElement('li')); });</script>"),
        ("late change", "<p id=p>a</p><script>addEventListener('load', () => setTimeout(() => { p.textContent = 'b'; }, 20));</script>"),
        ("observer", "<p id=p>a</p><script>new MutationObserver(() => { p.title = 'c'; }).observe(p, { childList: true }); setInterval(() => { p.textContent = 'b'; }, 5);</script>"),
        ("animation frame", "<p id=p>a</p><script>const f = () => { p.textContent = 'b'; requestAnimationFrame(f); }; f();</script>"),
        ("slot", "<div id=h><b></b></div><script>h.attachShadow({ mode: 'open' }).innerHTML = '<slot></slot>'; h.shadowRoot.addEventListener('slotchange', () => {}); addEventListener('load', () => h.append(document.createElement('i')));</script>"),
        ("custom element", "<x-a></x-a><script>customElements.define('x-a', class extends HTMLElement { disconnectedCallback() { this.gone = 1; } }); addEventListener('load', () => document.querySelector('x-a').remove());</script>"),
        ("pending import", "<script>import('/never.js').then(() => {});</script>"),
        ("pending fetch", "<script>fetch('/never.txt').then(r => r.text()).then(() => {});</script>"),
        ("pending promise", "<script>(async () => { await new Promise(() => {}); })();</script>"),
        ("nested", "<p id=p>a</p><iframe srcdoc=\"<p id=q>a</p><script>addEventListener('load', () => { q.textContent = 'b'; })</script>\"></iframe><script>addEventListener('load', () => { p.textContent = 'b'; });</script>"),
        ("removes itself", "<p id=p>a</p><script>addEventListener('load', () => { p.textContent = 'b'; frameElement.remove(); });</script>"),
        ("navigates", "<p id=p>a</p><script>addEventListener('load', () => { p.textContent = 'b'; location = 'about:blank'; });</script>"),
        ("unload handler", "<p id=p>a</p><script>addEventListener('unload', () => { p.textContent = 'b'; });</script>"),
    ];
    let mut kept = Vec::new();
    for (name, document) in documents {
        let mut e = engine();
        let url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
        let html = format!("<body><script>const f = document.createElement('iframe'); f.srcdoc = {}; document.body.append(f);</script>", js_str(document).replace("</", "<\\/"));
        let mut page = e.load_html(&html, url, Viewport { width: 800.0, height: 600.0 });
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(400);
        while std::time::Instant::now() < deadline {
            e.tick(&mut page);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let live = |page: &mut Page| {
            let realm = page.script.host.as_mut().expect("script host").realm();
            realm.gc();
            realm.gc();
            realm.live_realm_count()
        };
        // (Those two have left their document already.)
        if name != "removes itself" && name != "navigates" {
            assert!(live(&mut page) > 1, "{name}: the frame made no realm");
        }
        eval(&e, &mut page, "f.remove()");
        settle(&e, &mut page);
        if live(&mut page) != 1 {
            kept.push(name);
        }
    }
    assert!(kept.is_empty(), "realms kept after their frame was removed: {kept:?}");
}

/// The same for a window the page opened and closed.
#[test]
fn realms_of_closed_windows_are_collected() {
    let mut e = engine();
    e.aux_windows = true;
    let mut page = load(&mut e, "<p>opener</p>");
    let live = |page: &mut Page| {
        let realm = page.script.host.as_mut().expect("script host").realm();
        realm.gc();
        realm.gc();
        realm.live_realm_count()
    };
    let r = eval(&e, &mut page, "(function () { const w = window.open(); window.w = w; const s = w.document.createElement('script'); \
        s.textContent = \"new MutationObserver(() => {}).observe(document, { childList: true, subtree: true }); document.body.append('new');\"; \
        w.document.body.append(s); return w.document.body.textContent.endsWith('new'); })()");
    assert_eq!(r, "true");
    settle(&e, &mut page);
    assert_eq!(live(&mut page), 2);
    eval(&e, &mut page, "w.close(); w = null; 0");
    settle(&e, &mut page);
    assert_eq!(live(&mut page), 1, "the closed window's realm is kept");
}

#[test]
fn realm_of_removed_frame_with_custom_element_definition_is_collected() {
    let mut e = engine();
    let mut page = load(&mut e, &with_frame(r#"<body><script>
        class XFrameProbe extends HTMLElement {
            connectedCallback() { this.textContent = 'connected'; }
        }
        customElements.define('x-frame-probe', XFrameProbe);
        document.body.appendChild(document.createElement('x-frame-probe'));
    </script>"#));
    let text = eval(&e, &mut page, "document.getElementById('f').contentDocument.querySelector('x-frame-probe').textContent");
    assert_eq!(text, "connected");

    let live_realms = |page: &mut Page| {
        let realm = page.script.host.as_mut().expect("script host").realm();
        realm.gc();
        realm.gc();
        realm.live_realm_count()
    };
    assert_eq!(live_realms(&mut page), 2);

    eval(&e, &mut page, "document.getElementById('f').remove()");
    settle(&e, &mut page);
    assert_eq!(live_realms(&mut page), 1);
}

#[test]
fn adopted_custom_element_keeps_its_registered_callback_after_frame_removal() {
    let mut e = engine();
    let mut page = load(&mut e, &with_frame(r#"<body><script>
        (() => {
            class XAdoptedProbe extends HTMLElement {
                static get observedAttributes() { return ['data-value']; }
                attributeChangedCallback(name, oldValue, newValue) {
                    this.observed = name + ':' + oldValue + ':' + newValue;
                }
            }
            customElements.define('x-adopted-probe', XAdoptedProbe);
            delete XAdoptedProbe.prototype.attributeChangedCallback;
            document.body.appendChild(document.createElement('x-adopted-probe'));
        })();
    </script>"#));

    let adopted = eval(&e, &mut page, r#"
        (() => {
            const frame = document.getElementById('f');
            const source = frame.contentDocument.querySelector('x-adopted-probe');
            const element = document.adoptNode(source);
            Object.setPrototypeOf(element, null);
            document.body.appendChild(element);
            frame.remove();
            return element === source && document.querySelector('x-adopted-probe') === element;
        })()
    "#);
    assert_eq!(adopted, "true");
    settle(&e, &mut page);
    let realm = page.script.host.as_mut().expect("script host").realm();
    realm.gc();
    realm.gc();

    let result = eval(&e, &mut page, r#"
        (() => {
            const element = document.querySelector('x-adopted-probe');
            Element.prototype.setAttribute.call(element, 'data-value', 'changed');
            return [Object.getPrototypeOf(element) === null, element.observed].join(',');
        })()
    "#);
    assert_eq!(result, "true,data-value:null:changed");
}

/// `childNodes` of a node of another frame, read again after that frame's
/// first document went with its realm.
#[test]
fn child_nodes_of_a_frame_that_was_loaded_again() {
    let mut e = engine();
    let mut page = load(&mut e, "<iframe id=b srcdoc='<p>1</p><p>2</p>'></iframe><iframe id=c srcdoc='<p>c</p>'></iframe>");
    settle(&e, &mut page);
    eval(&e, &mut page, "var c = document.getElementById('c').contentWindow, b = document.getElementById('b'); c.eval(\"var read = n => Object.getOwnPropertyDescriptor(Node.prototype, 'childNodes').get.call(n)\"); 0");
    for round in 0..4 {
        let names = "[...c.read(b.contentDocument.body)].map(n => n.localName + n.textContent).join()";
        assert_eq!(eval(&e, &mut page, names), if round == 0 { "p1,p2".to_string() } else { format!("b{round}") });
        eval(&e, &mut page, &format!("b.srcdoc = '<b>{}</b>'; 0", round + 1));
        settle(&e, &mut page);
        for _ in 0..3 {
            page.collect_garbage();
            let _ = e.tick(&mut page);
        }
        assert_eq!(eval(&e, &mut page, "globalThis.lists = Array.from({ length: 3000 }, (_, i) => [i, i, i]); lists.length"), "3000");
        assert_eq!(eval(&e, &mut page, names), format!("b{}", round + 1));
        assert_eq!(eval(&e, &mut page, "lists.every((l, i) => l.length === 3 && l[0] === i)"), "true", "a list of the page was written over");
    }
}
