//! `<iframe>`: nested browsing contexts with their own document, layout
//! and realm, painted into the parent, receiving input, and talking to
//! other frames with `postMessage`.

use rabbithole_engine::layout::DisplayItem;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Modifiers, Page, Viewport};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::Duration;

#[path = "frames/focus_transfer.rs"]
mod focus_transfer;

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

/// Run ticks until frames are loaded and messages delivered.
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

#[test]
fn shared_frame_native_reads_do_not_invalidate_the_frame() {
    let mut engine = engine();
    engine.shared_frame_agents = true;
    let mut page = load(&mut engine, r#"<iframe srcdoc="<p id=target data-state=ready>Text</p>"></iframe>"#);
    eval(&engine, &mut page, "const target = document.querySelector('iframe').contentDocument.getElementById('target')");
    settle(&engine, &mut page);

    let (value, read) = engine.eval_with_outcome(&mut page, "target.getAttribute('data-state')");
    assert_eq!(value.trim_matches(['\'', '"']), "ready");
    assert!(!read.relayout);

    let (_, write) = engine.eval_with_outcome(&mut page, "target.textContent = 'Updated'");
    assert!(write.relayout);
    assert_eq!(eval(&engine, &mut page, "target.textContent"), "Updated");
}

#[test]
fn request_and_response_slots_cross_into_a_frame_of_the_same_agent() {
    let mut engine = engine();
    engine.shared_frame_agents = true;
    let mut page = load(&mut engine, "<!doctype html><iframe></iframe>");
    let out = eval(&engine, &mut page, r#"
        const frame = document.querySelector('iframe').contentWindow;
        const request = new Request('/x', { mode: 'same-origin', redirect: 'manual', method: 'PUT' });
        const copy = new frame.Request(request);
        const response = new frame.Response('body', { status: 201, statusText: 'Made' });
        const clone = new Response(response.body, response);
        [copy.mode, copy.redirect, copy.method, clone.status, clone.statusText].join(',');
    "#);
    assert_eq!(out, "same-origin,manual,PUT,201,Made");
}

#[test]
fn pending_custom_element_connection_follows_the_adopted_wrapper() {
    let mut engine = engine();
    engine.shared_frame_agents = true;
    let mut page = load(&mut engine, "<!doctype html><iframe></iframe>");
    let out = eval(&engine, &mut page, r#"
        const frame = document.querySelector('iframe').contentWindow;
        const log = [];
        let child;
        let constructors = 0;
        class Parent extends frame.HTMLElement {
            connectedCallback() {
                log.push('begin');
                document.adoptNode(this.firstChild);
                log.push('end');
            }
        }
        class Child extends frame.HTMLElement {
            constructor() { super(); constructors++; }
            connectedCallback() {
                log.push('connected:' + (this === child) + ':' + (this.ownerDocument === document));
            }
        }
        frame.customElements.define('x-parent', Parent);
        frame.customElements.define('x-child', Child);
        const parentElement = new Parent;
        child = new Child;
        parentElement.appendChild(child);
        frame.document.body.appendChild(parentElement);
        log.join(',') + '|' + constructors;
    "#);
    assert_eq!(out, "begin,end,connected:true:true|1");
}

fn escape_attr(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;")
}

#[test]
fn secondary_contextmenu_uses_the_child_target_and_cancellation() {
    let child = escape_attr(r#"
        <!doctype html><body style="margin:0">
        <div id=target style="width:100px;height:80px">Right click</div>
        <script>
        document.getElementById('target').addEventListener('contextmenu', event => {
            event.preventDefault();
            event.currentTarget.setAttribute('data-event',
                [event.isTrusted && event instanceof PointerEvent, event.clientX, event.clientY, event.button].join(','));
        });
        </script>
    "#);
    let html = format!(r#"<!doctype html><iframe id=child style="position:absolute;left:30px;top:20px;border:0" srcdoc="{child}"></iframe>
        <script>let outerMenus = 0; document.addEventListener('contextmenu', () => ++outerMenus);</script>"#);
    let mut engine = engine();
    let mut page = load(&mut engine, &html);
    let button = rabbithole_engine::pointer::BUTTON_SECONDARY;
    let down = engine.pointer_down(&mut page, 45.0, 40.0, button, Modifiers::default());
    assert!(down.context_menu_prevented);
    engine.pointer_up(&mut page, 45.0, 40.0, button, Modifiers::default());
    assert_eq!(eval(&engine, &mut page, r#"
        const inner = document.getElementById('child').contentDocument;
        outerMenus + ':' + inner.getElementById('target').getAttribute('data-event')
    "#), "0:true,15,20,2");
}

/// Scripts keep pristine copies of the natives from a hidden same-origin
/// iframe and call them on the page's window; a frame's `EventTarget`
/// methods accept the parent's window as their receiver.
#[test]
fn frame_event_target_methods_accept_the_parents_window() {
    let mut engine = engine();
    let mut page = load(&mut engine, r#"<!doctype html><iframe id=child srcdoc="<p>x</p>"></iframe>"#);
    let result = eval(&engine, &mut page, r#"
        const proto = document.getElementById('child').contentWindow.EventTarget.prototype;
        const seen = [];
        const handler = (e) => seen.push(e.type);
        proto.addEventListener.call(window, 'pristine', handler);
        proto.dispatchEvent.call(window, new Event('pristine'));
        window.dispatchEvent(new Event('pristine'));
        proto.removeEventListener.call(window, 'pristine', handler);
        window.dispatchEvent(new Event('pristine'));
        seen.join(',')
    "#);
    assert_eq!(result, "pristine,pristine");
}

#[test]
fn bridged_client_geometry_uses_the_iframe_viewport_and_scroll() {
    let mut engine = engine();
    engine.shared_frame_agents = false;
    let srcdoc = escape_attr(r#"<!doctype html>
        <style>
            body {margin:0;height:2000px;font:10px/12px monospace}
            #target {position:absolute;top:180px;transform:translateY(15px)}
            #fixed {position:fixed;top:25px;left:0;width:50px}
        </style>
        <div id=target>scrolled</div>
        <div id=fixed><span id=inline>fixed text on several lines</span></div>
        <script>scrollTo(0,100);</script>
    "#);
    let mut page = load(&mut engine, &format!(r#"<!doctype html>
        <iframe id=child srcdoc="{srcdoc}"></iframe><div style="height:2000px"></div>
    "#));
    let result = eval(&engine, &mut page, r#"
        const inner = document.getElementById('child').contentDocument;
        const target = inner.getElementById('target');
        const fixed = inner.getElementById('fixed');
        const inline = inner.getElementById('inline');
        const measure = () => [target.getBoundingClientRect().top,
            target.getClientRects()[0]?.top, fixed.getBoundingClientRect().top,
            inline.getClientRects().length];
        const before = measure();
        window.scrollTo(0, 250);
        const after = measure();
        [window.scrollY === 250, before[0] === 95, before[1] === 95,
         before[2] === 25, before[3] > 1, before.join() === after.join()].join(',');
    "#);
    assert_eq!(result, "true,true,true,true,true,true");
}

struct FrameRequestRecorder {
    origin: String,
    requests: Receiver<(String, Option<String>)>,
    _stop: Sender<()>,
}

impl FrameRequestRecorder {
    fn paths(&self) -> Vec<String> {
        self.requests.try_iter().map(|(path, _)| path).collect()
    }
}

fn record_frame_requests() -> FrameRequestRecorder {
    record_frame_requests_with_gates(HashMap::new())
}

fn record_frame_requests_with_gates(mut gates: HashMap<&'static str, Receiver<()>>) -> FrameRequestRecorder {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", server.local_addr().unwrap());
    let (tx, requests) = mpsc::channel();
    let (stop, closed) = mpsc::channel();
    std::thread::spawn(move || {
        while let Err(TryRecvError::Empty) = closed.try_recv() {
            let mut stream = match server.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(_) => break,
            };
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or_default() == 0 {
                continue;
            }
            let path = line.split_whitespace().nth(1).unwrap_or_default().to_owned();
            let mut referrer = None;
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or_default() == 0 || line == "\r\n" { break; }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("referer") {
                        referrer = Some(value.trim().to_owned());
                    }
                }
            }
            let (status, content_type, body) = match path.as_str() {
                "/async/block.js" => ("200 OK", "text/javascript", "mark('block:' + document.readyState)"),
                "/async/defer.js" => ("200 OK", "text/javascript", "mark('defer')"),
                "/async/slow.js" => ("200 OK", "text/javascript", "mark('slow'); Promise.resolve().then(() => mark('slow job'))"),
                "/async/fast.js" => ("200 OK", "text/javascript", "mark('fast:' + document.currentScript.id); document.write('<p id=ignored>'); Promise.resolve().then(() => mark('fast job'))"),
                "/async/child.js" => ("200 OK", "text/javascript", "parent.mark('child script')"),
                "/async/missing.js" => ("404 Not Found", "text/javascript", "mark('unexpected')"),
                "/attachment" => ("200 OK", "application/octet-stream", "download"),
                "/original-frame" => ("200 OK", "text/html", "<p>original</p><script>addEventListener('unload', () => parent.postMessage('unloaded', '*'))</script>"),
                "/proxy-document/first" => ("200 OK", "text/html", "<p id=first>First</p>"),
                "/proxy-document/second" => ("200 OK", "text/html", "<p id=second>Second</p>"),
                "/leave/first" => ("200 OK", "text/html", "
                    <script>
                        window.onbeforeunload = () => {
                            parent.postMessage('leaving:' + location.pathname, '*');
                        };
                    </script>"),
                "/leave/reentrant" => ("200 OK", "text/html", "
                    <script>
                        window.onbeforeunload = () => {
                            window.onbeforeunload = null;
                            parent.replaceFrameSource();
                            parent.postMessage('leaving:' + location.pathname, '*');
                        };
                    </script>"),
                path if path.ends_with(".svg") => ("200 OK", "image/svg+xml", r#"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2"><rect width="2" height="2"/></svg>"#),
                _ => ("200 OK", "text/html", "<p>"),
            };
            let disposition = if path == "/attachment" { "Content-Disposition: attachment; filename=download.bin\r\n" } else { "" };
            let gate = gates.remove(path.as_str());
            if path != "/favicon.ico" && tx.send((path, referrer)).is_err() { break; }
            let mut respond = move || {
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\n{disposition}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            };
            if let Some(gate) = gate {
                std::thread::spawn(move || {
                    if gate.recv_timeout(Duration::from_secs(8)).is_ok() {
                        respond();
                    }
                });
            } else {
                respond();
            }
        }
    });
    FrameRequestRecorder { origin, requests, _stop: stop }
}

#[test]
fn retained_window_proxy_exposes_the_last_committed_document() {
    for (shared, read_second_before_removal) in [(false, false), (false, true), (true, false), (true, true)] {
        let recorder = record_frame_requests();
        let mut engine = engine();
        engine.shared_frame_agents = shared;
        let url = Url::parse(&format!("{}/parent", recorder.origin)).unwrap();
        let mut page = engine.load_html(
            r#"<!doctype html><iframe id=subject src="/proxy-document/first"></iframe>"#,
            url,
            Viewport { width: 800.0, height: 600.0 },
        );
        settle(&engine, &mut page);
        assert_eq!(recorder.paths(), ["/proxy-document/first"]);
        assert_eq!(eval(&engine, &mut page, r#"
            const subjectFrame = document.getElementById('subject');
            const proxy = subjectFrame.contentWindow, firstDocument = proxy.document;
            let secondLoaded = false, secondDocument;
            subjectFrame.addEventListener('load', () => secondLoaded = true, {once: true});
            subjectFrame.src = '/proxy-document/second';
            !!firstDocument.getElementById('first')
        "#), "true");
        settle(&engine, &mut page);
        assert_eq!(recorder.paths(), ["/proxy-document/second"]);
        assert_eq!(eval(&engine, &mut page, "secondLoaded"), "true");
        if read_second_before_removal {
            eval(&engine, &mut page, "secondDocument = proxy.document");
        } else {
            // The retained proxy is the only observer of the second
            // Document. Its first getter runs after the old frame and a GC.
            eval(&engine, &mut page, "subjectFrame.remove()");
            page.script.host.as_mut().unwrap().gc();
            page.script.host.as_mut().unwrap().gc();
        }
        assert_eq!(eval(&engine, &mut page, r#"
            subjectFrame.remove();
            const retained = proxy.document;
            [
                proxy.closed, subjectFrame.contentDocument === null,
                !!retained.getElementById('second'), retained.URL.endsWith('/proxy-document/second'),
                retained.defaultView === null, retained === proxy.document,
                retained !== firstDocument, !!firstDocument.getElementById('first'),
                secondDocument === undefined || retained === secondDocument
            ].join(',')
        "#), "true,true,true,true,true,true,true,true,true",
            "shared realms {shared}, second read before removal {read_second_before_removal}");
    }
}

#[test]
fn retained_window_proxy_ignores_a_pending_uncommitted_navigation() {
    for shared in [false, true] {
        let (release, gate) = mpsc::channel();
        let recorder = record_frame_requests_with_gates(HashMap::from([("/proxy-document/second", gate)]));
        let mut engine = engine();
        engine.shared_frame_agents = shared;
        let url = Url::parse(&format!("{}/parent", recorder.origin)).unwrap();
        let mut page = engine.load_html(
            r#"<!doctype html><iframe id=subject src="/proxy-document/first"></iframe>"#,
            url,
            Viewport { width: 800.0, height: 600.0 },
        );
        settle(&engine, &mut page);
        assert_eq!(recorder.paths(), ["/proxy-document/first"]);
        eval(&engine, &mut page, r#"
            const subjectFrame = document.getElementById('subject');
            const proxy = subjectFrame.contentWindow, firstDocument = proxy.document;
            subjectFrame.src = '/proxy-document/second';
        "#);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let pending = loop {
            engine.tick(&mut page);
            if let Ok((path, _)) = recorder.requests.try_recv() {
                break path;
            }
            assert!(std::time::Instant::now() < deadline, "second request did not start");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(pending, "/proxy-document/second");
        assert_eq!(eval(&engine, &mut page, r#"
            subjectFrame.remove();
            [proxy.document === firstDocument, !!proxy.document.getElementById('first')].join(',')
        "#), "true,true", "shared realms {shared}");
        release.send(()).unwrap();
        settle(&engine, &mut page);
        assert_eq!(eval(&engine, &mut page, "proxy.document === firstDocument"), "true", "shared realms {shared}");
    }
}

#[test]
fn retained_window_proxy_keeps_live_expandos_until_the_context_is_removed() {
    let mut engine = engine();
    engine.shared_frame_agents = false;
    let mut page = load(&mut engine, "<!doctype html><iframe id=subject></iframe>");
    eval(&engine, &mut page, r#"
        const subjectFrame = document.getElementById('subject');
        subjectFrame.contentWindow.bag = {number: 7};
        subjectFrame.contentWindow.call = () => 11;
        globalThis.proxyProbe = subjectFrame.contentWindow;
    "#);
    let proxy = {
        let realm = page.script.host.as_mut().unwrap().realm();
        realm.get_str(rabbithole_script::js::Value::Object(realm.global()), "proxyProbe").unwrap().as_object().unwrap()
    };
    eval(&engine, &mut page, "delete globalThis.proxyProbe; void 0");
    let host = page.script.host.as_mut().unwrap();
    host.gc();
    assert!(host.realm().heap.try_get(proxy).is_some());
    assert_eq!(eval(&engine, &mut page, r#"
        [subjectFrame.contentWindow.bag.number, subjectFrame.contentWindow.call()].join(',')
    "#), "7,11");
    eval(&engine, &mut page, "subjectFrame.remove()");
    settle(&engine, &mut page);
    let host = page.script.host.as_mut().unwrap();
    host.gc();
    assert!(host.realm().heap.try_get_cached(proxy).is_none());
}

#[test]
fn download_fallback_document_inherits_its_owners_base_url() {
    for shared in [false, true] {
        let recorder = record_frame_requests();
        let mut engine = engine();
        engine.shared_frame_agents = shared;
        let url = Url::parse(&format!("{}/parent", recorder.origin)).unwrap();
        let mut page = engine.load_html(r#"
            <!doctype html><base href="/assets/">
            <script>var loaded = '';</script>
            <iframe src="/attachment" onload="loaded = [this.contentDocument.URL, this.contentDocument.baseURI].join(',')"></iframe>
        "#, url, Viewport { width: 800.0, height: 600.0 });
        settle(&engine, &mut page);
        assert_eq!(recorder.paths(), ["/attachment"]);
        assert_eq!(eval(&engine, &mut page, "loaded"), format!("about:blank,{}/assets/", recorder.origin));
    }
}

#[test]
fn downloads_leave_a_committed_document_in_place_without_resource_timings() {
    for shared in [false, true] {
        let recorder = record_frame_requests();
        let mut engine = engine();
        engine.shared_frame_agents = shared;
        let url = Url::parse(&format!("{}/parent", recorder.origin)).unwrap();
        let mut page = engine.load_html(r#"<!doctype html><iframe src="/original-frame"></iframe>"#,
            url, Viewport { width: 800.0, height: 600.0 });
        settle(&engine, &mut page);
        assert_eq!(recorder.paths(), ["/original-frame"]);
        eval(&engine, &mut page, r#"
            var unloaded = false, frame = document.querySelector('iframe');
            addEventListener('message', () => unloaded = true);
            frame.src = '/attachment';
        "#);
        settle(&engine, &mut page);
        assert_eq!(recorder.paths(), ["/attachment"]);
        assert_eq!(eval(&engine, &mut page, r#"
            [frame.contentDocument.querySelector('p').textContent, unloaded,
             performance.getEntriesByName(location.origin + '/attachment').length].join()
        "#), "original,false,0", "shared realms {shared}");
    }
}

#[test]
fn a_download_link_obeys_the_frame_sandbox_without_navigating() {
    for shared in [false, true] {
        let recorder = record_frame_requests();
        let mut engine = engine();
        engine.shared_frame_agents = shared;
        let url = Url::parse(&format!("{}/parent", recorder.origin)).unwrap();
        let child = |name, flags| format!(r#"
            <iframe sandbox="allow-scripts allow-same-origin {flags}" srcdoc="
                <a download rel=noreferrer href='/{name}'>file</a>
                <script>
                addEventListener('message', () => document.querySelector('a').click());
                addEventListener('unload', () => parent.postMessage('unloaded', '*'));
                </script>"></iframe>"#);
        let html = format!("<!doctype html>{}{}", child("allowed", "allow-downloads"), child("blocked", ""));
        let mut page = engine.load_html(&html, url, Viewport { width: 800.0, height: 600.0 });
        settle(&engine, &mut page);
        eval(&engine, &mut page, r#"
            var unloaded = false;
            addEventListener('message', () => unloaded = true);
            for (const frame of document.querySelectorAll('iframe')) frame.contentWindow.postMessage('click', '*');
        "#);
        settle(&engine, &mut page);
        assert_eq!(recorder.requests.recv_timeout(Duration::from_secs(2)).unwrap(), ("/allowed".into(), None));
        settle(&engine, &mut page);
        assert!(recorder.paths().is_empty());
        assert_eq!(eval(&engine, &mut page, r#"
            [unloaded, ...Array.from(document.querySelectorAll('iframe'), f => f.contentDocument.URL)].join()
        "#), "false,about:srcdoc,about:srcdoc", "shared realms {shared}");
    }
}

#[test]
fn lazy_frame_replacement_notifies_the_parent_before_request_and_load() {
    let (release, gate) = mpsc::channel();
    let recorder = record_frame_requests_with_gates(HashMap::from([("/leave/second", gate)]));
    let mut e = engine();
    let url = Url::parse(&format!("{}/parent", recorder.origin)).unwrap();
    let mut page = e.load_html(r#"
        <div style="height:6000px"></div>
        <iframe id="subject" loading="lazy" src="/leave/first"
                onload="log.push(this.contentWindow.location.pathname)"></iframe>
        <script>
            var log = [];
            var subject = document.getElementById('subject');
            addEventListener('message', e => {
                log.push(e.data + ':' + (e.source === subject.contentWindow));
            });
        </script>
    "#, url, Viewport { width: 800.0, height: 600.0 });

    e.set_page_scroll(&mut page, 0.0, 6000.0);
    settle(&e, &mut page);
    assert_eq!(recorder.paths(), ["/leave/first"]);
    assert_eq!(eval(&e, &mut page, "log.join()"), "/leave/first");

    e.set_page_scroll(&mut page, 0.0, 0.0);
    eval(&e, &mut page, "subject.src = '/leave/second'");
    settle(&e, &mut page);
    assert!(recorder.paths().is_empty());
    assert_eq!(eval(&e, &mut page, "log.join()"), "/leave/first");
    assert_eq!(eval(&e, &mut page, "subject.contentWindow.location.pathname"), "/leave/first");

    e.set_page_scroll(&mut page, 0.0, 6000.0);
    assert!(recorder.paths().is_empty());
    e.tick(&mut page);
    assert_eq!(recorder.requests.recv_timeout(Duration::from_secs(2)).unwrap().0, "/leave/second");
    assert_eq!(eval(&e, &mut page, "log.join()"), "/leave/first,leaving:/leave/first:true");
    assert_eq!(eval(&e, &mut page, "subject.contentWindow.location.pathname"), "/leave/first");

    release.send(()).unwrap();
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "log.join()"), "/leave/first,leaving:/leave/first:true,/leave/second");
}

#[test]
fn beforeunload_can_supersede_the_prepared_navigation() {
    let recorder = record_frame_requests();
    let mut e = engine();
    let url = Url::parse(&format!("{}/parent", recorder.origin)).unwrap();
    let mut page = e.load_html(r#"
        <iframe id="subject" src="/leave/reentrant"
                onload="log.push(this.contentWindow.location.pathname)"></iframe>
        <script>
            var log = [];
            var subject = document.getElementById('subject');
            function replaceFrameSource() { subject.src = '/leave/latest'; }
            addEventListener('message', e => log.push(e.data));
        </script>
    "#, url, Viewport { width: 800.0, height: 600.0 });
    settle(&e, &mut page);
    assert_eq!(recorder.paths(), ["/leave/reentrant"]);

    eval(&e, &mut page, "subject.src = '/leave/superseded'");
    settle(&e, &mut page);
    assert_eq!(recorder.paths(), ["/leave/latest"]);
    assert_eq!(eval(&e, &mut page, "log.join()"), "/leave/reentrant,leaving:/leave/reentrant,/leave/latest");
}

#[test]
fn nested_beforeunload_message_can_remove_its_receiving_frame() {
    let recorder = record_frame_requests();
    let mut e = engine();
    let url = Url::parse(&format!("{}/parent", recorder.origin)).unwrap();
    let mut page = e.load_html(r#"
        <iframe id="owner" srcdoc="
            <iframe id='leaf' src='/leave/first'></iframe>
            <script>
                addEventListener('message', e => {
                    if (e.data === 'leaving:/leave/first') frameElement.remove();
                });
            </script>
        "></iframe>
        <iframe id="sibling" srcdoc="<p id='preserved'>sibling</p>"></iframe>
    "#, url, Viewport { width: 800.0, height: 600.0 });
    settle(&e, &mut page);
    assert_eq!(recorder.paths(), ["/leave/first"]);

    eval(&e, &mut page, "document.getElementById('owner').contentDocument.getElementById('leaf').src = '/leave/replacement'");
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "document.getElementById('owner') === null"), "true");
    assert_eq!(eval(&e, &mut page, "document.getElementById('sibling').contentDocument.getElementById('preserved').textContent"), "sibling");
}

#[test]
fn dynamic_meta_refresh_survives_a_layout_flush_and_runs_once() {
    let recorder = record_frame_requests();
    let mut e = engine();
    let url = Url::parse(&format!("{}/folder/page.html", recorder.origin)).unwrap();
    let mut page = e.load_html("<!doctype html><title>refresh</title>", url, Viewport { width: 800.0, height: 600.0 });
    let (_, outcome) = e.eval_with_outcome(&mut page, r#"
        var refresh = document.createElement('meta');
        refresh.httpEquiv = 'Refresh';
        document.head.append(refresh);
        refresh.content = '0; url=next.html';
        document.body.offsetWidth;
    "#);
    let nav = outcome.navigation.expect("dynamic meta refresh");
    assert!(nav.replace);
    assert_eq!(nav.request.url.to_string(), format!("{}/folder/next.html", recorder.origin));

    let (_, again) = e.eval_with_outcome(&mut page, r#"
        refresh.content = '0; url=ignored.html';
        document.head.append(document.createElement('meta'));
    "#);
    assert!(again.navigation.is_none());
    assert!(e.tick(&mut page).navigation.is_none());
}

#[test]
fn dynamic_meta_refresh_supersedes_a_revealed_lazy_source_and_obeys_sandbox() {
    let recorder = record_frame_requests();
    let mut e = engine();
    let url = Url::parse(&format!("{}/folder/page.html", recorder.origin)).unwrap();
    let mut page = e.load_html(r#"
        <iframe id=refresh loading=lazy hidden src="/original"></iframe>
        <iframe id=sandboxed loading=lazy hidden sandbox=allow-same-origin src="/sandboxed"></iframe>
        <iframe id=replaced loading=lazy hidden src="/superseded"></iframe>
        <script>
        function addRefresh(frame, target) {
            const doc = frame.contentDocument;
            const meta = doc.createElement('meta');
            meta.httpEquiv = 'Refresh';
            meta.content = '0; url=' + target;
            doc.head.append(meta);
        }
        const refreshedFrame = document.getElementById('refresh');
        const sandboxedFrame = document.getElementById('sandboxed');
        const replacedFrame = document.getElementById('replaced');
        var loads = 0;
        refreshedFrame.onload = () => loads++;
        addRefresh(refreshedFrame, 'refresh-target');
        refreshedFrame.hidden = false;
        addRefresh(sandboxedFrame, '/forbidden');
        sandboxedFrame.hidden = false;
        addRefresh(replacedFrame, '/discarded');
        replacedFrame.src = '/new-src';
        replacedFrame.hidden = false;
        </script>
    "#, url, Viewport { width: 800.0, height: 600.0 });
    settle(&e, &mut page);
    let mut paths = recorder.paths();
    paths.sort();
    assert_eq!(paths, ["/folder/refresh-target", "/new-src", "/sandboxed"]);
    assert_eq!(eval(&e, &mut page, "String(loads)"), "1");
    assert_eq!(eval(&e, &mut page, "refreshedFrame.contentWindow.location.pathname"), "/folder/refresh-target");
}

#[test]
fn async_scripts_allow_parsing_and_nearby_frames_to_finish_before_window_load() {
    let (release_slow, slow_gate) = mpsc::channel();
    let (release_child, child_gate) = mpsc::channel();
    let recorder = record_frame_requests_with_gates(HashMap::from([
        ("/async/slow.js", slow_gate),
        ("/async/child.js", child_gate),
    ]));
    let mut e = engine();
    let page_url = Url::parse(&format!("{}/parent", recorder.origin)).unwrap();
    let mut page = e.load_html(r#"
        <script>
            var log = [];
            function mark(value) { log.push(value); }
            document.addEventListener('DOMContentLoaded', () => mark('dom:' + document.readyState));
            window.onload = () => {
                mark('window:' + document.readyState);
                document.getElementById('far').scrollIntoView();
            };
        </script>
        <script defer src="/async/defer.js"></script>
        <script src="/async/block.js"></script>
        <script async src="/async/slow.js" onload="mark('slow load')"></script>
        <script async id=fast src="/async/fast.js" onload="mark('fast load')"></script>
        <script async src="/async/missing.js" onerror="mark('missing error')"></script>
        <iframe loading=lazy src="/async/near" onload="mark('near')"></iframe>
        <iframe onload="mark('child load')"
            srcdoc="<script async src='/async/child.js'></script>
                    <script>document.addEventListener('DOMContentLoaded', () => parent.mark('child parsed'));</script>">
        </iframe>
        <div style="height:6000px"></div>
        <iframe id=far loading=lazy src="/async/far" onload="mark('far')"></iframe>
    "#, page_url, Viewport { width: 800.0, height: 600.0 });

    let wait = |page: &mut Page, js: &str| {
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        while eval(&e, page, js) != "true" {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for {js}: {}", eval(&e, page, "log.join()"));
            e.tick(page);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    wait(&mut page, "['fast load', 'missing error', 'near', 'child parsed'].every(x => log.includes(x))");
    let early = eval(&e, &mut page, "log.join()");
    assert!(early.starts_with("block:loading,defer,dom:interactive"));
    assert!(early.contains("fast:fast,fast job,fast load"));
    assert!(!early.contains("slow") && !early.contains("window:") && !early.contains("child load"));
    assert_eq!(eval(&e, &mut page, "String(document.getElementById('ignored') === null)"), "true");
    let mut paths = recorder.paths();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while paths.len() < 7 && std::time::Instant::now() < deadline {
        e.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
        paths.extend(recorder.paths());
    }
    paths.sort_unstable();
    assert_eq!(paths, ["/async/block.js", "/async/child.js", "/async/defer.js", "/async/fast.js", "/async/missing.js", "/async/near", "/async/slow.js"]);

    release_slow.send(()).unwrap();
    wait(&mut page, "log.includes('slow load')");
    assert_eq!(eval(&e, &mut page, "document.readyState"), "interactive");
    assert!(recorder.paths().is_empty());

    release_child.send(()).unwrap();
    wait(&mut page, "log.includes('far')");
    settle(&e, &mut page);
    assert_eq!(recorder.paths(), ["/async/far"]);
    let late = eval(&e, &mut page, "log.slice(log.indexOf('slow')).join()");
    assert_eq!(late, "slow,slow job,slow load,child script,child load,window:complete,far");
}

#[test]
fn lazy_iframes_wait_for_scrollports_and_request_the_latest_source_once() {
    let recorder = record_frame_requests();
    let mut e = engine();
    let mut page = load(&mut e, &format!(r#"
        <style>
            iframe {{ display: block; width: 150px; height: 100px; border: 0 }}
            #outer, #inner {{ overflow: auto; width: 250px; height: 150px }}
            .spacer {{ height: 4000px }}
            #eager {{ position: absolute; top: 12000px }}
        </style>
        <script>var parentLoaded = false; addEventListener('load', () => parentLoaded = true)</script>
        <iframe loading=lazy src="{0}/near"></iframe>
        <div id=outer><div id=inner><div class=spacer></div>
            <iframe id=nested loading=lazy src="{0}/superseded"></iframe>
        </div></div>
        <div class=spacer></div><iframe loading=lazy src="{0}/page-scroll"></iframe>
        <iframe id=eager loading=lazy src="{0}/promoted"></iframe>
    "#, recorder.origin));
    assert_eq!(recorder.paths(), ["/near"]);
    assert_eq!(eval(&e, &mut page, "String(parentLoaded)"), "true");
    assert_eq!(eval(&e, &mut page, "document.getElementById('nested').contentDocument.URL"), "about:blank");

    eval(&e, &mut page, &format!("document.getElementById('nested').src = '{}/nested'", recorder.origin));
    settle(&e, &mut page);
    assert!(recorder.requests.try_recv().is_err());

    let inner = page.doc.element_by_id("inner").unwrap();
    assert!(e.set_element_scroll(&mut page, inner, 0.0, 4000.0));
    settle(&e, &mut page);
    assert_eq!(recorder.paths(), ["/nested"]);

    e.set_page_scroll(&mut page, 0.0, 4000.0);
    settle(&e, &mut page);
    assert_eq!(recorder.paths(), ["/page-scroll"]);

    eval(&e, &mut page, "document.getElementById('eager').loading = 'eager'");
    settle(&e, &mut page);
    assert_eq!(recorder.paths(), ["/promoted"]);
}

#[test]
fn iframe_lazy_attribute_does_not_defer_loads_when_scripting_is_disabled() {
    let recorder = record_frame_requests();
    let mut e = engine();
    e.scripting = false;
    e.loader.load_scripts = false;
    let page = load(&mut e, &format!(r#"
        <iframe style="position:absolute;top:8000px" loading=lazy src="{}/no-scripts"></iframe>
    "#, recorder.origin));
    assert!(!page.frames_loading());
    assert_eq!(recorder.paths(), ["/no-scripts"]);
}

#[test]
fn a_foreign_frame_document_returns_its_own_location() {
    let mut e = engine();
    let mut page = load(&mut e, r#"<iframe srcdoc="<p>child</p>"></iframe>"#);
    let result = eval(&e, &mut page, r#"
        const frame = document.querySelector('iframe');
        const child = frame.contentDocument;
        [child.location === frame.contentWindow.location, child.location.href, document.location.href].join();
    "#);
    assert_eq!(result, "true,about:srcdoc,https://example.test/");
}

#[test]
fn reloading_a_hidden_lazy_frame_preserves_its_deferred_navigation() {
    let recorder = record_frame_requests();
    let mut e = engine();
    let page_url = Url::parse(&format!("{}/parent", recorder.origin)).unwrap();
    let mut page = e.load_html(r#"
        <iframe src="/via-location" loading=lazy hidden></iframe>
        <iframe src="/via-navigation" loading=lazy hidden></iframe>
    "#, page_url, Viewport { width: 800.0, height: 600.0 });
    settle(&e, &mut page);
    assert!(recorder.paths().is_empty());

    let reveal = eval(&e, &mut page, r#"
        var framesToReveal = document.querySelectorAll('iframe');
        framesToReveal[0].contentWindow.location.reload();
        var target = framesToReveal[1].contentWindow;
        var PromiseCtor = target.Promise;
        var result = target.navigation.reload();
        var blank = Array.from(framesToReveal, f => f.contentWindow.location.href).join();
        framesToReveal[0].hidden = false;
        framesToReveal[1].hidden = false;
        [blank, result.committed instanceof PromiseCtor, result.finished instanceof PromiseCtor].join();
    "#);
    assert_eq!(reveal, "about:blank,about:blank,true,true");
    settle(&e, &mut page);
    let mut paths = recorder.paths();
    paths.sort_unstable();
    assert_eq!(paths, ["/via-location", "/via-navigation"]);
}

#[test]
fn hidden_lazy_frames_distinguish_history_changes_from_explicit_navigation() {
    let recorder = record_frame_requests();
    let mut e = engine();
    let page_url = Url::parse(&format!("{}/parent", recorder.origin)).unwrap();
    let mut page = e.load_html(r#"
        <iframe src="/after-push" loading=lazy hidden></iframe>
        <iframe src="/after-replace" loading=lazy hidden></iframe>
        <iframe src="/unused" loading=lazy hidden></iframe>
    "#, page_url, Viewport { width: 800.0, height: 600.0 });
    settle(&e, &mut page);
    assert!(recorder.paths().is_empty());

    let reveal = eval(&e, &mut page, r#"
        const deferred = document.querySelectorAll('iframe');
        deferred[0].contentWindow.history.pushState(null, '', 'about:blank#pushed');
        deferred[1].contentWindow.history.replaceState(null, '', 'about:blank#replaced');
        deferred[2].contentWindow.navigation.navigate('/direct');
        const changedURLs = [deferred[0].contentWindow.location.href, deferred[1].contentWindow.location.href].join();
        for (const frame of deferred) frame.hidden = false;
        changedURLs;
    "#);
    assert_eq!(reveal, "about:blank#pushed,about:blank#replaced");
    settle(&e, &mut page);
    let mut paths = recorder.paths();
    paths.sort_unstable();
    assert_eq!(paths, ["/after-push", "/after-replace", "/direct"]);
}

#[test]
fn named_navigation_supersedes_the_lazy_source_without_discarding_a_fragment_document() {
    let recorder = record_frame_requests();
    let mut e = engine();
    let page_url = Url::parse(&format!("{}/parent", recorder.origin)).unwrap();
    let mut page = e.load_html(r#"
        <iframe name=linkTarget src="/unused-link" loading=lazy hidden></iframe>
        <iframe name=fragmentTarget src="/unused-fragment" loading=lazy hidden></iframe>
        <iframe name=openTarget src="/unused-open" loading=lazy hidden></iframe>
        <a id=link target=linkTarget href="/via-link"></a>
        <a id=fragment target=fragmentTarget href="about:blank#kept"></a>
    "#, page_url.clone(), Viewport { width: 800.0, height: 600.0 });
    settle(&e, &mut page);
    assert!(recorder.paths().is_empty());

    let result = eval(&e, &mut page, r#"
        var targets = Array.from(document.querySelectorAll('iframe'));
        var counts = [0, 0, 0];
        var initial = targets[1].contentDocument;
        initial.body.id = 'original';
        targets.forEach((frame, i) => frame.onload = () => ++counts[i]);
        document.querySelector('#link').click();
        document.querySelector('#fragment').click();
        var opened = window.open('/via-open', 'openTarget');
        targets.forEach(frame => frame.hidden = false);
        [opened === targets[2].contentWindow, initial === targets[1].contentDocument].join();
    "#);
    assert_eq!(result, "true,true");
    settle(&e, &mut page);
    let mut paths = recorder.paths();
    paths.sort_unstable();
    assert_eq!(paths, ["/via-link", "/via-open"]);
    assert_eq!(eval(&e, &mut page, "counts.join()"), "1,1,1");
    assert_eq!(eval(&e, &mut page, "targets[1].contentWindow.location.href"), "about:blank#kept");
    assert_eq!(eval(&e, &mut page, "targets[1].contentDocument.body.id"), "original");
    assert_eq!(eval(&e, &mut page, "location.href"), page_url.to_string());
}

#[test]
fn assigning_lazy_src_after_location_replace_wins_before_the_next_tick() {
    let recorder = record_frame_requests();
    let mut e = engine();
    let page_url = Url::parse(&format!("{}/parent", recorder.origin)).unwrap();
    let mut page = e.load_html(r#"
        <iframe loading=lazy hidden></iframe>
        <script>
            var frame = document.querySelector('iframe');
            var loads = 0;
            frame.onload = () => ++loads;
            frame.contentWindow.location.replace('/superseded');
            frame.src = '/new-source';
            frame.hidden = false;
        </script>
    "#, page_url, Viewport { width: 800.0, height: 600.0 });
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "frame.contentWindow.location.href"), format!("{}/new-source", recorder.origin));
    assert_eq!(eval(&e, &mut page, "String(loads)"), "1");
    let requests = recorder.paths();
    assert_eq!(requests.iter().filter(|url| url.as_str() == "/new-source").count(), 1);
    assert!(requests.iter().all(|url| matches!(url.as_str(), "/superseded" | "/new-source")));
}

#[test]
fn promoted_srcdoc_iframes_report_prefetched_image_load_before_frame_load() {
    let recorder = record_frame_requests();
    let mut e = engine();
    let page_url = Url::parse(&format!("{}/parent", recorder.origin)).unwrap();
    let mut page = e.load_html(r#"
        <script>
            var events = [[], []];
            function mark(index, name) { events[index].push(name); }
        </script>
        <iframe loading=lazy hidden onload="mark(0, 'iframe')"
            srcdoc="<body onload='parent.mark(0, &quot;window&quot;)'>
                <img src='/first.svg' onload='parent.mark(0, &quot;image&quot;)'>"></iframe>
        <iframe loading=lazy hidden onload="mark(1, 'iframe')"
            srcdoc="<body onload='parent.mark(1, &quot;window&quot;)'>
                <img src='/second.svg' onload='parent.mark(1, &quot;image&quot;)'>"></iframe>
    "#, page_url, Viewport { width: 800.0, height: 600.0 });
    settle(&e, &mut page);
    assert!(recorder.paths().is_empty());
    assert_eq!(eval(&e, &mut page, "events.map(e => e.length).join()"), "0,0");

    eval(&e, &mut page, r#"
        const frames = document.querySelectorAll('iframe');
        frames[0].loading = 'eager';
        frames[1].removeAttribute('loading');
    "#);
    settle(&e, &mut page);
    let mut paths = recorder.paths();
    paths.sort_unstable();
    assert_eq!(paths, ["/first.svg", "/second.svg"]);
    assert_eq!(eval(&e, &mut page, "events.map(e => e.join()).join(';')"), "image,window,iframe;image,window,iframe");
}

#[test]
fn deferred_iframe_navigation_snapshots_url_and_referrer_policy() {
    let recorder = record_frame_requests();
    let mut e = engine();
    let page_url = Url::parse(&format!("{}/source-page", recorder.origin)).unwrap();
    let mut page = e.load_html(&format!(r#"
        <base href="{}/original/">
        <style>iframe {{ position: absolute; top: 8000px }}</style>
        <iframe id=old loading=lazy referrerpolicy=no-referrer src=one></iframe>
        <iframe id=changed loading=lazy referrerpolicy=no-referrer src=two></iframe>
    "#, recorder.origin), page_url.clone(), Viewport { width: 800.0, height: 600.0 });
    settle(&e, &mut page);
    assert!(recorder.paths().is_empty());

    eval(&e, &mut page, r#"
        var oldFrame = document.getElementById('old');
        var changedFrame = document.getElementById('changed');
        document.querySelector('base').href = '/changed/';
        oldFrame.referrerPolicy = changedFrame.referrerPolicy = 'unsafe-url';
    "#);
    eval(&e, &mut page, "changedFrame.setAttribute('src', 'two'); oldFrame.loading = changedFrame.loading = 'eager';");
    settle(&e, &mut page);
    let mut requests = recorder.requests.try_iter().collect::<Vec<_>>();
    requests.sort_unstable();
    assert_eq!(requests, [("/changed/two".to_owned(), Some(page_url.to_string())), ("/original/one".to_owned(), None)]);
}

#[test]
fn parser_lazy_iframes_capture_the_history_url_at_their_insertion() {
    let recorder = record_frame_requests();
    let mut e = engine();
    let page_url = Url::parse(&format!("{}/original/page", recorder.origin)).unwrap();
    let mut page = e.load_html(r#"
        <script>
            window.onload = () => {
                history.pushState(null, '', '/ignored/');
                for (const frame of document.querySelectorAll('iframe')) frame.hidden = false;
            };
        </script>
        <iframe loading=lazy hidden src="first"></iframe>
        <script>
            history.pushState(null, '', '/intermediate/');
            Promise.resolve().then(() => history.replaceState(null, '', '/after-first-script/'));
        </script>
        <iframe loading=lazy hidden src="second"></iframe>
        <script>
            history.pushState(null, '', '/after-second-script/');
            const frame = document.createElement('iframe');
            frame.hidden = true;
            frame.loading = 'lazy';
            frame.src = 'dynamic';
            document.body.append(frame);
        </script>
        <iframe loading=lazy hidden src="third"></iframe>
    "#, page_url, Viewport { width: 800.0, height: 600.0 });
    settle(&e, &mut page);
    let mut requests = recorder.paths();
    requests.sort_unstable();
    assert_eq!(requests, [
        "/after-first-script/second",
        "/after-second-script/dynamic",
        "/after-second-script/third",
        "/original/first",
    ]);
    assert_eq!(eval(&e, &mut page, "location.pathname"), "/ignored/");
}

#[test]
fn newly_inserted_lazy_iframes_use_the_restored_history_base() {
    let recorder = record_frame_requests();
    let mut e = engine();
    let page_url = Url::parse(&format!("{}/original/page", recorder.origin)).unwrap();
    let mut page = e.load_html("<body></body>", page_url.clone(), Viewport { width: 800.0, height: 600.0 });
    eval(&e, &mut page, "history.pushState(null, '', '/other/')");
    assert!(e.navigate_fragment(&mut page, page_url, false, true).is_some());

    eval(&e, &mut page, r#"
        const frame = document.createElement('iframe');
        frame.loading = 'lazy';
        frame.src = 'restored';
        document.body.append(frame);
    "#);
    settle(&e, &mut page);
    assert_eq!(recorder.paths(), ["/original/restored"]);
}

#[test]
fn parser_scripts_resolve_against_the_base_seen_at_their_element() {
    let mut loader = rabbithole_engine::Loader::new();
    loader.defer_scripts = true;
    let loaded = loader.load_html(r#"
        <script src="first.js"></script>
        <base href="/resources/">
        <script src="second.js"></script>
        <base href="/unused/">
        <script src="third.js"></script>
    "#, Url::parse("https://example.test/initial/page").unwrap(), Viewport { width: 800.0, height: 600.0 });
    let urls = loaded.scripts.iter().map(|script| script.url.as_ref().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(urls, [
        "https://example.test/initial/first.js",
        "https://example.test/resources/second.js",
        "https://example.test/resources/third.js",
    ]);
}

#[test]
fn initial_blank_frames_fire_load_once_without_replacing_the_document() {
    let mut e = engine();
    let mut page = load(&mut e, r#"<script>
        var loads = [], loadInterfaces = [];
        for (var source of ['', 'about:blank']) {
            var f = document.createElement('iframe');
            if (source) f.src = source;
            f.onload = function (event) {
                loads.push(this.contentDocument.body.textContent);
                loadInterfaces.push(event.constructor === Event && event.isTrusted && !event.bubbles && !event.cancelable);
            };
            document.body.appendChild(f);
            f.contentDocument.body.textContent = source || 'no src';
        }
        loads.push('sync');
    </script>"#);
    // No src: initial insertion fires synchronously. Explicit about:blank
    // navigates asynchronously, while keeping the same initial document.
    assert_eq!(eval(&e, &mut page, "loads.join('|')"), "|sync|about:blank");
    assert_eq!(eval(&e, &mut page, "loadInterfaces.join('|')"), "true|true");
    assert_eq!(eval(&e, &mut page, "document.querySelector('iframe').contentDocument.body.textContent"), "no src");
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "loads.length"), "3");
    eval(&e, &mut page, "document.body.moveBefore(document.querySelector('iframe'), null)");
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "loads.length"), "3");
}

#[test]
fn fragment_replacement_delivers_blank_frame_loads_during_insertion() {
    for shared in [false, true] {
        let mut engine = engine();
        engine.shared_frame_agents = shared;
        let mut page = load(&mut engine, "<div id=host></div><div id=shadow-host></div>");
        assert_eq!(eval(&engine, &mut page, r#"
            const loads = [];
            window.recordFrameLoad = (frame, event) => {
                const valid = event.constructor === Event && event.isTrusted && !event.bubbles && !event.cancelable;
                loads.push(frame.id + ':' + frame.contentDocument.body.textContent + ':' + valid);
            };
            document.getElementById('host').innerHTML = `
                <section>
                    <iframe id="first" onload="recordFrameLoad(this, event); document.getElementById('removed').remove()"></iframe>
                    <iframe id="removed" onload="recordFrameLoad(this, event)"></iframe>
                    <iframe id="source" src="about:blank" onload="recordFrameLoad(this, event)"></iframe>
                    <iframe id="srcdoc" srcdoc="<p>ready</p>" onload="recordFrameLoad(this, event)"></iframe>
                    <script>loads.push('element script ran');</script>
                </section>`;
            loads.push('element setter returned');
            const shadow = document.getElementById('shadow-host').attachShadow({mode:'open'});
            shadow.innerHTML = `
                <iframe id="shadow" onload="recordFrameLoad(this, event)"></iframe>
                <script>loads.push('shadow script ran');</script>`;
            loads.push('shadow setter returned');
            loads.join('|');
        "#), "first::true|element setter returned|shadow::true|shadow setter returned");
        settle(&engine, &mut page);
        assert_eq!(eval(&engine, &mut page, "loads.slice(4).sort().join('|')"), "source::true|srcdoc:ready:true");
    }
}

#[test]
fn removed_iframes_stop_exposing_their_browsing_context_synchronously() {
    let mut e = engine();
    let mut page = load(&mut e, "<iframe></iframe>");
    let result = eval(&e, &mut page, r#"
        (() => {
            const outer = document.querySelector('iframe');
            const childDocument = outer.contentDocument;
            const inner = childDocument.createElement('iframe');
            childDocument.body.appendChild(inner);
            if (!inner.contentWindow || !inner.contentDocument || !outer.contentWindow) return false;
            inner.remove();
            if (inner.contentWindow !== null || inner.contentDocument !== null) return false;
            outer.remove();
            return outer.contentWindow === null && outer.contentDocument === null;
        })()
    "#);
    assert_eq!(result, "true");
}

#[test]
fn shared_node_adoption_preserves_creation_realm_after_frame_removal() {
    let mut engine = engine();
    engine.shared_frame_agents = true;
    let mut page = load(&mut engine, "<body></body>");
    assert_eq!(eval(&engine, &mut page, r#"
        (() => {
            const results = [];
            for (const detachFirst of [true, false]) {
                const frame = document.createElement('iframe');
                document.body.appendChild(frame);
                const w = frame.contentWindow, source = frame.contentDocument;
                const InnerParagraph = w.HTMLParagraphElement, InnerElement = w.HTMLElement;
                const container = source.createElement('div');
                container.innerHTML = '<p id=p><b id=b>text</b></p>';
                source.body.appendChild(container);
                if (detachFirst) container.remove();
                frame.remove();
                document.body.appendChild(container);

                // Access the never-wrapped descendants from the adopting
                // document before reaching them via the retained wrapper.
                const p = document.getElementById('p'), b = document.getElementById('b');
                results.push(
                    container.ownerDocument === document,
                    !!p && p.ownerDocument === document && p instanceof InnerParagraph,
                    !!b && b.ownerDocument === document && b instanceof InnerElement,
                    container.querySelector('p') === p && container.querySelector('b') === b
                );
                container.remove();
            }
            return results.join(',');
        })()
    "#), "true,true,true,true,true,true,true,true");
}

#[test]
fn shared_adopted_custom_element_can_update_form_value_after_its_frame_is_retired() {
    let mut engine = engine();
    engine.shared_frame_agents = true;
    let mut page = load(&mut engine, "<!doctype html><iframe></iframe><form></form>");
    assert_eq!(eval(&engine, &mut page, r#"
        const frame = document.querySelector('iframe');
        const source = frame.contentWindow;
        class Field extends source.HTMLElement {
            static formAssociated = true;
            constructor() { super(); this.internals = this.attachInternals(); }
        }
        source.customElements.define('face-field', Field);
        const control = new Field;
        control.setAttribute('name', 'field');
        control.internals.setFormValue('initial');
        const form = document.querySelector('form');
        form.appendChild(control);
        frame.remove();
        const initial = new FormData(form).get('field');
        control.internals.setFormValue('updated');
        [control.ownerDocument === document, initial, new FormData(form).get('field')].join('|');
    "#), "true|initial|updated");
}

#[test]
fn shared_adopted_node_remove_still_works_after_its_creation_frame_is_retired() {
    let mut engine = engine();
    engine.shared_frame_agents = true;
    let mut page = load(&mut engine, "<body></body>");
    assert_eq!(eval(&engine, &mut page, r#"
        (() => {
            const frame = document.createElement('iframe');
            document.body.appendChild(frame);
            const childDocument = frame.contentDocument;
            const child = childDocument.createElement('div');
            child.id = 'adopted';
            document.body.appendChild(child);
            let calls = 0;
            child.addEventListener('ping', () => calls++);
            child.dispatchEvent(new Event('ping'));
            frame.remove();
            child.dispatchEvent(new Event('ping'));
            const adopted = child.ownerDocument === document && child.parentNode === document.body && child.isConnected;
            const descendant = document.createElement('span');
            child.appendChild(descendant);
            const inserted = child.querySelector('span') === descendant;
            child.remove();
            const removed = document.getElementById('adopted') === null && !child.isConnected;

            const fromLive = document.createElement('p');
            childDocument.body.appendChild(fromLive);
            const movedBack = fromLive.ownerDocument === childDocument && fromLive.parentNode === childDocument.body;
            return [calls, adopted, inserted, removed, movedBack].join(',');
        })()
    "#), "2,true,true,true,true");
}

#[test]
fn iframe_reinsertion_restarts_only_the_removed_context() {
    for shared in [false, true] {
        let mut engine = engine();
        engine.shared_frame_agents = shared;
        let mut page = load(&mut engine, r#"<!doctype html>
            <section id=first><div id=owner><iframe id=child srcdoc="<p id=original>old</p>"></iframe></div></section>
            <section id=second></section><iframe id=sibling></iframe>
        "#);
        let result = eval(&engine, &mut page, r#"
            const iframe = document.getElementById('child');
            const frameOwner = document.getElementById('owner');
            var oldWindow = iframe.contentWindow, oldDocument = iframe.contentDocument;
            var oldNode = oldDocument.getElementById('original'), siblingWindow = sibling.contentWindow;
            second.moveBefore(frameOwner, null);
            const preserved = oldWindow === iframe.contentWindow && oldDocument === iframe.contentDocument;
            frameOwner.remove();
            const removed = iframe.contentWindow === null && iframe.contentDocument === null && window.length === 1;
            iframe.srcdoc = '<p id=fresh>new</p>';
            var loads = 0;
            iframe.onload = () => loads++;
            first.appendChild(frameOwner);
            var newWindow = iframe.contentWindow;
            [preserved, removed, newWindow !== oldWindow, iframe.contentDocument !== oldDocument,
             oldDocument.getElementById('original') === oldNode && oldNode.isConnected,
             oldDocument.defaultView === null, oldWindow.closed, sibling.contentWindow === siblingWindow].join();
        "#);
        assert_eq!(result, "true,true,true,true,true,true,true,true", "shared={shared}");
        settle(&engine, &mut page);
        assert_eq!(eval(&engine, &mut page, r#"
            const current = document.getElementById('child');
            [current.contentWindow === newWindow, current.contentDocument.getElementById('fresh').textContent,
             oldNode.textContent, loads, window.length].join();
        "#), "true,new,old,1,2", "shared={shared}");
    }
}

#[test]
fn a_pointer_callback_can_reinsert_its_own_frame() {
    for shared in [false, true] {
        let mut engine = engine();
        engine.shared_frame_agents = shared;
        let srcdoc = escape_attr(r#"<!doctype html><body style="margin:0">
            <button id=press style="width:80px;height:40px">Press</button>
            <script>document.getElementById('press').onmousedown = () => parent.reinsert();</script>
        "#);
        let mut page = load(&mut engine, &format!(r#"<!doctype html>
            <iframe id=child style="position:absolute;left:0;top:0;border:0" srcdoc="{srcdoc}"></iframe>
            <script>
                var previousWindow, reinserted = false;
                function reinsert() {{
                    const iframe = document.getElementById('child');
                    previousWindow = iframe.contentWindow;
                    iframe.remove();
                    document.body.appendChild(iframe);
                    reinserted = iframe.contentWindow !== previousWindow;
                }}
            </script>
        "#));
        engine.pointer_down(&mut page, 20.0, 20.0, 0, Modifiers::default());
        engine.pointer_up(&mut page, 20.0, 20.0, 0, Modifiers::default());
        settle(&engine, &mut page);
        assert_eq!(eval(&engine, &mut page, "[reinserted, previousWindow.closed, window.length].join()"), "true,true,1", "shared={shared}");
    }
}

/// A frame inside a shadow tree keeps its browsing context: frames were
/// only looked for in the document tree, so the shadow tree's frame lost
/// its document on the next sync, and nodes scripts had appended to it
/// (a font-size probe in a closed shadow root) vanished; re-appending
/// through the stale document then failed.
#[test]
fn frames_in_shadow_trees_keep_their_document() {
    let mut e = engine();
    let mut page = load(&mut e, r#"<script>
        var host = document.createElement('x-probe'), root = host.attachShadow({ mode: 'closed' });
        var f = document.createElement('iframe'), probe = document.createElement('div');
        document.body.appendChild(host);
        root.appendChild(f);
        f.contentDocument.body.appendChild(probe);
        var doc = f.contentDocument;
    </script>"#);
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "String(f.contentDocument === doc && doc.body.contains(probe))"), "true");
    assert_eq!(eval(&e, &mut page, "doc.body.appendChild(document.createElement('p')).isConnected"), "true");
}

#[test]
fn document_open_replaces_the_initial_frame_load_with_its_own() {
    let mut e = engine();
    let mut page = load(&mut e, r#"<script>
        var loads = [], f = document.createElement('iframe');
        f.src = 'about:blank';
        f.onload = function () { loads.push(this.contentDocument.body.textContent); };
        document.body.appendChild(f);
        var d = f.contentDocument;
        d.open();
        d.write('<body><p>written</p>');
    </script>"#);
    assert_eq!(eval(&e, &mut page, "loads.length"), "0");
    eval(&e, &mut page, "d.close()");
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "loads.join('|')"), "written");
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "loads.length"), "1");
}

fn child(page: &mut Page, i: usize) -> &mut Page {
    page.frames.children[i].page.as_mut().expect("frame loaded")
}

#[test]
fn frame_source_accepts_utf8_across_the_javascript_prefix_boundary() {
    let mut e = engine();
    // Byte 11 falls inside the last character of the data URL.
    let mut page = load(&mut e, r#"<iframe src="data:,abc天"></iframe><iframe src="JaVaScRiPt:void(0)"></iframe>"#);
    assert_eq!(child(&mut page, 0).url.scheme, "data");
    assert_eq!(child(&mut page, 1).url.to_string(), "about:blank");
}

#[test]
fn srcdoc_frame_is_laid_out_and_painted_into_the_parent() {
    let mut e = engine();
    let inner = r#"<style>html,body{margin:0;background:rgb(255,0,0)}</style><p>inside</p>"#;
    let mut page = load(
        &mut e,
        &format!(r#"<body style="margin:0"><iframe id="f" style="border:0;width:200px;height:100px" srcdoc="{}"></iframe><noscript><iframe srcdoc="fallback"></iframe></noscript></body>"#, escape_attr(inner)),
    );
    // The `<noscript>` fallback frame is inert with scripting on.
    assert_eq!(page.frames.children.len(), 1);
    let c = child(&mut page, 0);
    assert_eq!(c.viewport.width, 200.0);
    assert_eq!(c.viewport.height, 100.0);
    assert!(c.text().contains("inside"));
    let img = page
        .display_list
        .items
        .iter()
        .find_map(|it| match it {
            DisplayItem::Image { rect, image, .. } if rect.w == 200.0 && rect.h == 100.0 => Some(image.clone()),
            _ => None,
        })
        .expect("frame painted as an image item");
    assert_eq!(img.pixel(img.width / 2, img.height - 2), [255, 0, 0, 255]);
    // The iframe keeps its CSS size (no aspect ratio from the raster).
    let r = page.rect_of(page.doc.element_by_id("f").unwrap()).unwrap();
    assert_eq!((r.w, r.h), (200.0, 100.0));
}

#[test]
fn parent_reads_live_frame_custom_properties_and_pseudos() {
    let mut e = engine();
    let inner = r#"<style>
        #target { --size: small; }
        #target::before { content: ''; --size: pseudo; }
        @media (min-width: 100px) {
            #target { --size: large; }
            #target::before { --size: large-pseudo; }
        }
        </style><div id=target></div>"#;
    let mut page = load(
        &mut e,
        &format!(r#"<iframe id="frame" style="border:0;width:50px;height:50px" srcdoc="{}"></iframe>"#, escape_attr(inner)),
    );
    let actual = eval(&e, &mut page, r#"
        const frame = document.getElementById('frame');
        const target = frame.contentDocument.getElementById('target');
        const normal = getComputedStyle(target);
        const pseudo = getComputedStyle(target, '::before');
        const read = () => normal.getPropertyValue('--size') + ':' + pseudo.getPropertyValue('--size');
        const before = read();
        frame.style.width = '125px';
        const wider = read();
        frame.style.width = '50px';
        [before, wider, read()].join('|');
    "#);
    assert_eq!(actual, "small:pseudo|large:large-pseudo|small:pseudo");
}

#[test]
fn same_size_frame_updates_preserve_damage_from_the_earliest_cached_parent() {
    let mut e = engine();
    let inner = r#"<!doctype html><html style="background:white"><body style="margin:0"><script>
        function paint(color) { document.documentElement.style.backgroundColor = color; return color; }
    </script></body></html>"#;
    let mut page = load(
        &mut e,
        &format!(r#"<!doctype html><body style="margin:0"><script>
            function paintFrame(id, color) {{ return document.getElementById(id).contentWindow.paint(color); }}
        </script><iframe id="a" style="display:block;border:0;width:120px;height:80px" srcdoc="{0}"></iframe><iframe id="b" style="display:block;border:0;width:120px;height:80px" srcdoc="{0}"></iframe></body>"#, escape_attr(inner)),
    );
    assert_eq!(page.frames.children.len(), 2);
    assert!(!page.layout.has_sticky_or_fixed(), "exercise the worker's cached-paint path");
    let rects: Vec<_> = ["a", "b"].iter().map(|id| page.rect_of(page.doc.element_by_id(id).unwrap()).unwrap()).collect();
    for r in &rects {
        assert_eq!((r.w, r.h), (120.0, 80.0));
    }
    let centers: Vec<_> = rects.iter().map(|r| ((r.x + r.w / 2.0) as u32, (r.y + r.h / 2.0) as u32)).collect();
    let pixel = |canvas: &rabbithole_engine::gfx::Canvas, (x, y): (u32, u32)| canvas.data[(y * canvas.width + x) as usize];
    let mut cached = rabbithole_engine::gfx::Canvas::new(800, 600);
    e.render_damage(&mut page, &mut cached);
    for &point in &centers {
        assert_eq!(pixel(&cached, point), 0xffffff, "cache must begin with white frame pixels");
    }

    // Both calls run real child scripts and repaint their same-size rasters.
    // No parent canvas is painted between them. Saving the second intermediate
    // display list would lose the first frame's outstanding damage.
    for (id, color) in [("a", "red"), ("b", "lime")] {
        let (result, outcome) = e.eval_with_outcome(&mut page, &format!("paintFrame('{id}', '{color}')"));
        assert_eq!(result.trim_matches(|c| c == '\'' || c == '"'), color);
        assert!(outcome.relayout, "the child repaint must reach its parent");
    }
    // Like the GUI worker, flush after the in-place image updates, then ask
    // what changed relative to the canvas. Do not invalidate the parent here.
    let pending = e.paint_damage_since(&mut page, (0.0, 0.0)).expect("translation-only frame updates have bounded damage");
    let mut fresh = rabbithole_engine::gfx::Canvas::new(800, 600);
    e.render(&page, &mut fresh, 0.0, 0.0);
    for (&point, expected) in centers.iter().zip([0xff0000, 0x00ff00]) {
        assert_eq!(pixel(&fresh, point), expected, "the full paint must show the actual child mutation");
    }
    let damage = e.render_damage(&mut page, &mut cached);
    for (&point, expected) in centers.iter().zip([0xff0000, 0x00ff00]) {
        assert_eq!(pixel(&cached, point), expected, "cached frame pixels stayed stale: pending={pending:?}, damage={damage:?}");
        assert!(pending.iter().any(|r| r.contains(point.0 as f32, point.1 as f32)), "missing damage at {point:?}: {pending:?}");
    }
    assert_eq!(cached.data, fresh.data, "the cached repaint must equal a fresh full paint");
    let area: f32 = damage.iter().map(|r| r.w * r.h).sum();
    assert!(area > 0.0 && area < (cached.width * cached.height) as f32 / 2.0, "frame updates must not force a full repaint: {damage:?}");
}

#[test]
fn frames_see_their_parent_and_exchange_messages() {
    let mut e = engine();
    let inner = r#"<script>
        window.addEventListener('message', function (ev) {
            if (ev.data && ev.data.ping) ev.source.postMessage({ pong: ev.data.ping * 2, sawParent: window.parent !== window, top: window.top === window.parent, name: window.name }, '*');
        });
        parent.postMessage({ hello: 'from child', list: [1, 2, { x: new Date(5) }], m: new Map([[1, 'a']]) }, '*');
    </script>"#;
    let mut page = load(
        &mut e,
        &format!(
            r#"<script>
                window.got = [];
                window.addEventListener('message', function (ev) {{
                    var f = document.getElementById('f');
                    got.push(ev.source === f.contentWindow);
                    got.push(JSON.stringify(ev.data.pong !== undefined ? ev.data : {{ hello: ev.data.hello, x: ev.data.list[2].x.getTime(), m: ev.data.m.get(1) }}));
                    got.push(ev.origin);
                    if (ev.data.hello) f.contentWindow.postMessage({{ ping: 21 }}, '*');
                }});
            </script>
            <iframe id="f" name="kid" srcdoc="{}"></iframe>
            <iframe id="g" srcdoc="<p>second</p>"></iframe>"#,
            escape_attr(inner)
        ),
    );
    assert_eq!(eval(&e, &mut page, "frames.length"), "2");
    assert_eq!(eval(&e, &mut page, "window[0] === document.getElementById('f').contentWindow"), "true");
    assert_eq!(eval(&e, &mut page, "window.parent === window && window.top === window"), "true");
    // srcdoc documents share the parent's origin: their document is scriptable.
    assert_eq!(eval(&e, &mut page, "document.getElementById('f').contentDocument.nodeName"), "#document");
    let got = eval(&e, &mut page, "got.join(' | ')");
    assert!(got.contains(r#"{"hello":"from child","x":5,"m":"a"}"#), "{got}");
    assert!(got.contains(r#""pong":42"#), "{got}");
    assert!(got.contains(r#""sawParent":true"#), "{got}");
    assert!(got.contains(r#""name":"kid""#), "{got}");
    assert!(got.starts_with("true"), "{got}");
    // The child sees its own realm.
    let c = child(&mut page, 0);
    assert_eq!(eval(&e, c, "typeof got"), "undefined");
    assert_eq!(eval(&e, c, "parent.frames.length"), "2");
}

#[test]
fn target_origin_mismatch_drops_the_message() {
    let mut e = engine();
    let inner = r#"<script>parent.postMessage('wrong', 'https://other.test'); parent.postMessage('right', 'https://example.test');</script>"#;
    let mut page = load(
        &mut e,
        &format!(r#"<script>window.got = []; addEventListener('message', function (e) {{ got.push(e.data); }});</script><iframe srcdoc="{}"></iframe>"#, escape_attr(inner)),
    );
    assert_eq!(eval(&e, &mut page, "got.join(',')"), "right");
}

#[test]
fn window_post_message_rejects_null_transfer_in_both_overloads() {
    let mut e = engine();
    let mut page = load(&mut e, "<iframe></iframe>");
    let result = eval(&e, &mut page, r#"
        (() => {
            const errors = [];
            function record(send) {
                try { send(); errors.push('none'); }
                catch (error) { errors.push(error.name); }
            }
            const frame = document.querySelector('iframe').contentWindow;
            for (const target of [window, frame]) {
                record(() => target.postMessage('', {transfer: null}));
                record(() => target.postMessage('', '*', null));
                record(() => target.postMessage('', {transfer: undefined}));
            }
            const buffer = new ArrayBuffer(4);
            frame.postMessage('', {transfer: [buffer]});
            return [...errors, buffer.byteLength].join(',');
        })()
    "#);
    assert_eq!(result, "TypeError,TypeError,none,TypeError,TypeError,none,0");
}

#[test]
fn adjacent_high_z_indices_order_frame_and_mask_for_paint_and_input() {
    use rabbithole_engine::{gfx::Canvas, TouchPhase};

    // The mask comes last in tree order. Distinct large integers must not
    // collapse to the same stack level, which would let it win every time.
    let mut e = engine();
    let log = r#"<script>
        window.events = [];
        for (const type of ['touchstart', 'click'])
            addEventListener(type, ev => events.push(ev.type + ':' + ev.target.id));
    </script>"#;
    let inner = format!(r#"<!doctype html><body style="margin:0">{log}
        <button id="go" style="border:0;width:100px;height:60px;background:lime"></button>"#);
    for mask_z in [2147483646, 2147483645, 2147483644] {
        let html = format!(r#"<!doctype html><style>
            #panel, #mask {{ position:fixed; left:0; bottom:0; width:100px; height:60px }}
            #panel {{ z-index:2147483645 }}
            #mask {{ z-index:{mask_z}; background:red }}
            iframe {{ display:block; border:0; width:100%; height:100% }}
        </style>{log}<div id="panel"><iframe id="frame" srcdoc="{}"></iframe></div>
        <div id="mask"></div>"#, escape_attr(&inner));
        let mut page = load(&mut e, &html);
        page.pointer.touch_compat = true;
        let mut canvas = Canvas::new(800, 600);
        e.render_damage(&mut page, &mut canvas);
        let pixel = canvas.data[570 * 800 + 50];
        let hit = eval(&e, &mut page, "document.elementFromPoint(50, 570).id");
        for phase in [TouchPhase::Start, TouchPhase::End] {
            e.touch(&mut page, phase, 0, 50.0, 570.0, Modifiers::default(), true);
        }
        e.click_at(&mut page, 50.0, 570.0, Modifiers::default());
        let parent = eval(&e, &mut page, "events.join(',')");
        let button = eval(&e, child(&mut page, 0), "events.join(',')");
        let expected = if mask_z < 2147483645 {
            (0x00ff00, "frame", "", "touchstart:go,click:go")
        } else {
            (0xff0000, "mask", "touchstart:mask,click:mask", "")
        };
        assert_eq!((pixel, hit.as_str(), parent.as_str(), button.as_str()), expected, "mask z-index {mask_z}");
    }
}

#[test]
fn frame_input_uses_the_painted_coordinates_even_after_leaving_a_clip() {
    use rabbithole_engine::TouchPhase;
    let mut e = engine();
    let inner = r#"<!doctype html><body style="margin:0">
        <button id="go" style="border:0;width:60px;height:60px"></button>
        <script>
            window.events = [];
            for (const type of ['touchstart','touchmove','touchend','click']) {
                addEventListener(type, ev => {
                    const p = ev.changedTouches ? ev.changedTouches[0] : ev;
                    events.push(type + ':' + ev.target.id + '@' + p.clientX + ',' + p.clientY);
                });
            }
        </script>"#;
    // The visible part of the frame is 100 CSS pixels wide. Aim at the
    // button's centre (30,30), then move to (120,30) in the clipped part.
    for (style, x, y, outside) in [
        ("position:absolute", 70.0, 70.0, 160.0),
        ("position:fixed;transform:translate(30px,40px) scale(2)", 130.0, 180.0, 310.0),
    ] {
        let html = format!(r#"<!doctype html><body style="margin:0;height:1500px">
            <div style="{style};left:40px;top:80px;width:100px;height:80px;overflow:hidden;transform-origin:0 0">
                <iframe id="frame" style="display:block;border:0;width:200px;height:160px" srcdoc="{}"></iframe>
            </div>"#, escape_attr(inner));
        let mut page = load(&mut e, &html);
        page.pointer.touch_compat = true;
        e.set_page_scroll(&mut page, 0.0, 40.0);
        let frame = page.doc.element_by_id("frame").unwrap();
        assert_eq!(page.node_at_viewport(x, y), Some(frame), "{style}");
        assert_ne!(page.node_at_viewport(outside, y), Some(frame), "{style}");
        let m = Modifiers::default();
        // A fresh tap in the clipped part must stay outside the child.
        for phase in [TouchPhase::Start, TouchPhase::End] {
            e.touch(&mut page, phase, 0, outside, y, m, true);
        }
        e.click_at(&mut page, outside, y, m);
        for (phase, px) in [(TouchPhase::Start, x), (TouchPhase::Move, outside), (TouchPhase::End, outside)] {
            e.touch(&mut page, phase, 0, px, y, m, true);
        }
        for phase in [TouchPhase::Start, TouchPhase::End] {
            e.touch(&mut page, phase, 0, x, y, m, true);
        }
        e.click_at(&mut page, x, y, m);
        assert_eq!(eval(&e, child(&mut page, 0), "events.join('|')"), concat!(
            "touchstart:go@30,30|touchmove:go@120,30|touchend:go@120,30|",
            "touchstart:go@30,30|touchend:go@30,30|click:go@30,30"
        ), "{style}");
    }
}

#[test]
fn clicks_and_keys_are_routed_into_the_frame() {
    let mut e = engine();
    let inner = r#"<style>body{margin:0}</style><button id="b" style="width:100px;height:40px" onclick="document.body.dataset.clicked = 'yes'">go</button><input id="i" style="display:block;width:100px;height:20px">"#;
    let mut page = load(
        &mut e,
        &format!(
            r#"<body style="margin:0"><script>window.parentClicks = 0; addEventListener('click', function () {{ parentClicks++; }});</script><div style="height:50px"></div><iframe id="f" style="border:0;margin-left:20px;width:300px;height:200px" srcdoc="{}"></iframe>"#,
            escape_attr(inner)
        ),
    );
    // The button is at (0..100, 0..40) inside the frame at (20, 50).
    e.click_at(&mut page, 70.0, 70.0, Modifiers::default());
    settle(&e, &mut page);
    assert_eq!(eval(&e, child(&mut page, 0), "document.body.dataset.clicked"), "yes");
    assert_eq!(eval(&e, &mut page, "parentClicks"), "0", "clicks inside a frame stay in the frame");
    assert_eq!(eval(&e, &mut page, "document.activeElement.id"), "f");
    // Focus the input inside the frame and type.
    e.click_at(&mut page, 70.0, 105.0, Modifiers::default());
    for k in ["h", "i"] {
        e.frame_key_event(&mut page, k, "", true, Modifiers::default()).expect("routed");
        e.frame_key_event(&mut page, k, "", false, Modifiers::default());
    }
    assert_eq!(eval(&e, child(&mut page, 0), "document.getElementById('i').value"), "hi");
}

#[test]
fn nested_frames_and_src_changes() {
    let mut e = engine();
    let grandchild = "<p>deep</p>";
    let inner = format!(r#"<iframe srcdoc="{}"></iframe>"#, escape_attr(grandchild));
    let mut page = load(&mut e, &format!(r#"<iframe id="f" srcdoc="{}"></iframe>"#, escape_attr(&inner)));
    let c = child(&mut page, 0);
    assert_eq!(c.frames.children.len(), 1);
    let g = c.frames.children[0].page.as_mut().expect("grandchild");
    assert!(g.text().contains("deep"));
    assert_eq!(eval(&e, g, "window.top === window.parent.parent && window.top !== window.parent"), "true");
    // Removing the iframe drops its browsing context.
    eval(&e, &mut page, "document.getElementById('f').remove()");
    settle(&e, &mut page);
    assert!(page.frames.children.is_empty());
}

#[test]
fn message_ports_can_be_transferred_between_frames() {
    let mut e = engine();
    let inner = r#"<script>
        addEventListener('message', function (ev) {
            var port = ev.ports[0];
            port.onmessage = function (m) { port.postMessage('echo:' + m.data); };
            port.postMessage('ready:' + ev.data);
        });
    </script>"#;
    let mut page = load(
        &mut e,
        &format!(
            r#"<script>
                window.log = [];
                function go() {{
                    var ch = new MessageChannel();
                    ch.port1.onmessage = function (m) {{ log.push(m.data); if (m.data.indexOf('ready') === 0) ch.port1.postMessage('ping'); }};
                    document.getElementById('f').contentWindow.postMessage('hello', '*', [ch.port2]);
                }}
            </script><iframe id="f" onload="go()" srcdoc="{}"></iframe>"#,
            escape_attr(inner)
        ),
    );
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "log.join(',')"), "ready:hello,echo:ping");
}

#[test]
fn parent_reads_the_committed_frame_document_during_parser_script() {
    for shared in [false, true] {
        let mut e = engine();
        e.shared_frame_agents = shared;
        let mut page = load(&mut e, r#"<iframe id="frame" srcdoc="<p id=previous>old</p>"></iframe>"#);
        assert_eq!(eval(&e, &mut page, r#"
            const frame = document.getElementById('frame');
            const previous = frame.contentDocument;
            let duringParser, observations;
            window.inspectFrameDocument = () => {
                duringParser = frame.contentDocument;
                observations = [
                    duringParser !== previous,
                    duringParser.getElementById('incoming')?.textContent,
                    previous.getElementById('previous')?.textContent,
                ];
            };
            frame.srcdoc = '<p id=incoming>new</p><script>parent.inspectFrameDocument()</script>';
            String(frame.contentDocument === previous);
        "#), "true", "shared realms {shared}");
        settle(&e, &mut page);
        assert_eq!(eval(&e, &mut page, r#"
            observations.concat(duringParser === frame.contentDocument).join('|')
        "#), "true|new|old|true", "shared realms {shared}");
    }
}

#[test]
fn same_origin_content_document_is_scriptable() {
    let mut e = engine();
    let mut page = load(&mut e, r#"<iframe id="f" srcdoc="<p id=p>child</p>"></iframe>"#);
    assert_eq!(eval(&e, &mut page, "document.getElementById('f').contentDocument.getElementById('p').textContent"), "child");
    assert_eq!(eval(&e, &mut page, "var f = document.getElementById('f'); f.contentWindow.document === f.contentDocument"), "true");
    // Listener registration on another frame's WindowProxy must not throw.
    assert_eq!(eval(&e, &mut page, "var w = document.getElementById('f').contentWindow; w.addEventListener('message', function () {}); w.removeEventListener('message', function () {}); typeof w.addEventListener"), "function");
    eval(&e, &mut page, "document.getElementById('f').contentDocument.body.innerHTML = '<b id=b>changed</b>'");
    settle(&e, &mut page);
    let html = eval(&e, &mut page, "document.getElementById('f').contentDocument.body.innerHTML");
    let text = child(&mut page, 0).text();
    assert!(text.contains("changed"), "child text {text:?}, innerHTML seen from the parent {html:?}, dom {}", child(&mut page, 0).dom_dump());
    // An inserted iframe has its about:blank document right away.
    let r = eval(
        &e,
        &mut page,
        "var i = document.createElement('iframe'); document.body.appendChild(i); var d = i.contentDocument; var s = d.createElement('span'); s.textContent = 'dyn'; d.body.appendChild(s); [d.body.textContent, d.URL, i.contentWindow.parent === window].join()",
    );
    assert_eq!(r, "dyn,about:blank,true");
}

/// A frame that cannot share a realm with its parent (bridged mode, or
/// document.domain relaxation between subdomains) still passes its own
/// WindowProxy to a parent function by reference (`parent.register(window)`),
/// while postMessage keeps rejecting windows with DataCloneError.
#[test]
fn bridged_frames_pass_window_proxies_to_parent_functions_by_reference() {
    let mut e = engine();
    e.shared_frame_agents = false;
    let mut page = load(
        &mut e,
        r#"<script>
            var got = [];
            window.reg = function (a) { got.push(a); return a; };
            window.getSelf = function () { return window; };
        </script>
        <iframe id="f" srcdoc="<script>
            window.r1 = parent.reg(window);
            window.r2 = parent.reg([window]);
            window.r3 = parent.reg({w: window});
            window.r4 = parent.getSelf() === parent;
            window.r5 = parent.reg(parent) === parent;
            try { parent.postMessage([window], '*'); window.pm = 'nothrow'; } catch (err) { window.pm = err.name; }
            try { structuredClone({w: window}); window.sc = 'nothrow'; } catch (err) { window.sc = err.name; }
        </script>"></iframe>"#,
    );
    assert_eq!(
        eval(&e, &mut page, "var c = frames[0]; [got.length, got[0] === c, got[1][0] === c, got[2].w === c, got[3] === window, c.r1 === c, c.r4, c.r5].join()"),
        "4,true,true,true,true,true,true,true"
    );
    assert_eq!(eval(&e, &mut page, "[c.pm, c.sc].join()"), "DataCloneError,DataCloneError");
}

#[test]
fn old_frame_wrappers_keep_their_document_in_the_bridged_mode() {
    let mut e = engine();
    e.shared_frame_agents = false;
    let mut page = load(&mut e, r#"<iframe id="frame" srcdoc="<p id='probe' style='color:red'>old</p><iframe id='nested'></iframe>"></iframe>"#);
    assert_eq!(eval(&e, &mut page, r#"
        const frame = document.getElementById('frame');
        const originalWindow = frame.contentWindow;
        const oldDoc = frame.contentDocument;
        const old = oldDoc.getElementById('probe');
        const nested = oldDoc.getElementById('nested');
        const style = old.style;
        const computed = getComputedStyle(old);
        const children = old.childNodes;
        let oldHits = 0;
        old.addEventListener('probe', () => oldHits++);
        [old.textContent, nested.contentWindow !== null].join();
    "#), "old,true");
    eval(&e, &mut page, r#"frame.srcdoc = "<p id='probe' style='color:blue'>new</p><iframe id='nested'></iframe>";"#);
    settle(&e, &mut page);
    page.script.host.as_mut().unwrap().gc();
    assert_eq!(eval(&e, &mut page, r#"
        const freshDoc = frame.contentDocument;
        const fresh = freshDoc.getElementById('probe');
        let freshHits = 0;
        fresh.addEventListener('probe', () => freshHits++);
        old.dispatchEvent(new Event('probe'));
        fresh.dispatchEvent(new Event('probe'));
        [
            frame.contentWindow === originalWindow, old !== fresh, oldDoc !== freshDoc,
            oldDoc.getElementById('probe') === old, old.ownerDocument === oldDoc,
            old.childNodes === children, old.textContent, fresh.textContent,
            style.color, fresh.style.color, typeof computed.color,
            oldHits, freshHits, nested.contentWindow === null,
            oldDoc.defaultView === null, old.getBoundingClientRect().width
        ].join();
    "#), "true,true,true,true,true,true,old,new,red,blue,string,1,1,true,true,0");
    eval(&e, &mut page, "frame.remove()");
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "[old.textContent, fresh.textContent, frame.contentDocument === null].join()"), "old,new,true");
    assert_eq!(eval(&e, &mut page, r#"
        document.body.append(old);
        old.dispatchEvent(new Event('probe'));
        [old.ownerDocument === document, document.getElementById('probe') === old, oldHits].join();
    "#), "true,true,2");
}

#[test]
fn unreferenced_bridged_frame_wrappers_and_listener_cycles_are_collected() {
    use rabbithole_script::js::Value;

    let mut e = engine();
    e.shared_frame_agents = false;
    let mut page = load(&mut e, r#"<iframe srcdoc="<p class='probe'>probe</p>"></iframe>"#);
    eval(&e, &mut page, r#"
        (() => {
            const frame = document.querySelector('iframe');
            const probe = frame.contentDocument.querySelector('p');
            probe.addEventListener('probe', () => probe.textContent);
            globalThis.frameProbe = probe;
            globalThis.frameClasses = probe.classList;
            frame.remove();
        })();
    "#);
    settle(&e, &mut page);
    let probe = {
        let realm = page.script.host.as_mut().unwrap().realm();
        realm.get_str(Value::Object(realm.global()), "frameProbe").unwrap().as_object().unwrap()
    };
    eval(&e, &mut page, "delete globalThis.frameProbe; void 0");
    page.script.host.as_mut().unwrap().gc();
    assert_eq!(eval(&e, &mut page, "frameClasses[0]"), "probe");
    eval(&e, &mut page, "delete globalThis.frameClasses; void 0");
    let host = page.script.host.as_mut().unwrap();
    host.gc();
    assert!(host.realm().heap.try_get_cached(probe).is_none());
}

/// A signal ends the listener of a node whose frame, document and wrapper are gone.
#[test]
fn bridged_listeners_end_after_their_frame_is_gone() {
    let mut e = engine();
    e.shared_frame_agents = false;
    let mut page = load(&mut e, r#"<iframe srcdoc="<p>probe</p>"></iframe>"#);
    eval(&e, &mut page, r#"
        var ended = [], control = new AbortController();
        control.signal.addEventListener('abort', () => ended.push('signal'));
        (() => {
            const frame = document.querySelector('iframe');
            for (const node of [frame.contentDocument.body, frame.contentDocument.querySelector('p')])
                node.addEventListener('probe', () => ended.push('probe'), { signal: control.signal });
            frame.remove();
        })();
        document.body.addEventListener('probe', () => ended.push('own'), { signal: control.signal });
        void 0
    "#);
    settle(&e, &mut page);
    for _ in 0..3 { page.script.host.as_mut().unwrap().gc(); }
    assert_eq!(eval(&e, &mut page, "Array.from({ length: 5000 }, () => ({})); control.abort(); document.body.dispatchEvent(new Event('probe')); ended.join()"), "signal");
}

/// The functions that listen on a node go with it to a bridged document and
/// back, once each: what `removeEventListener` ends is let go.
#[test]
fn bridged_listeners_come_back_with_their_node_once() {
    use rabbithole_script::js::Value;

    let mut e = engine();
    e.shared_frame_agents = false;
    let mut page = load(&mut e, r#"<iframe srcdoc="<p>probe</p>"></iframe><div></div>"#);
    eval(&e, &mut page, r#"
        var heard = 0, inner = document.querySelector('iframe').contentDocument, node = document.querySelector('div');
        var ends = () => { heard++; }, stays = () => { heard += 10; };
        node.addEventListener('probe', ends);
        node.addEventListener('probe', stays);
        void 0
    "#);
    let object = |page: &mut Page, name: &str| {
        let realm = page.script.host.as_mut().unwrap().realm();
        realm.get_str(Value::Object(realm.global()), name).unwrap().as_object().unwrap()
    };
    let (ends, stays) = (object(&mut page, "ends"), object(&mut page, "stays"));
    for round in 1..=3 {
        for to in ["inner", "document"] {
            eval(&e, &mut page, &format!("{to}.body.append({to}.adoptNode(node)); void 0"));
            page.script.host.as_mut().unwrap().gc();
        }
        assert_eq!(eval(&e, &mut page, "node.dispatchEvent(new Event('probe')); heard"), (round * 11).to_string());
    }
    eval(&e, &mut page, "node.removeEventListener('probe', ends); ends = stays = null; void 0");
    let host = page.script.host.as_mut().unwrap();
    host.gc();
    host.gc();
    assert!(host.realm().heap.try_get_cached(ends).is_none(), "a copy of the listener that ended is still kept");
    assert!(host.realm().heap.try_get(stays).is_some());
    assert_eq!(eval(&e, &mut page, "node.dispatchEvent(new Event('probe')); heard"), "43");
}

#[test]
fn window_proxies_expose_builtins_and_named_frames() {
    let mut e = engine();
    let inner = r#"<script>window.fromChild = parent.frames['other'] ? 'found' : 'missing';</script>"#;
    let mut page = load(
        &mut e,
        &format!(r#"<iframe id="a" name="other" srcdoc="<p>x</p>"></iframe><iframe id="b" srcdoc="{}"></iframe>"#, escape_attr(inner)),
    );
    // A same-origin frame's WindowProxy serves the ECMAScript globals
    // (scripts take pristine JSON from a fresh iframe).
    let r = eval(&e, &mut page, "(() => { const w = document.getElementById('a').contentWindow; return [typeof w.JSON, w.JSON.parse('[1,2]').length, 'Array' in w, typeof w.nonexistent].join(); })()");
    assert_eq!(r, "object,2,true,undefined");
    // Named access to child frames, from the parent and from a sibling.
    let r = eval(&e, &mut page, "[window.frames[0] === document.getElementById('a').contentWindow, typeof document.getElementById('b').contentWindow.parent.frames['other'].postMessage].join()");
    assert_eq!(r, "true,function");
    let c = child(&mut page, 1);
    assert_eq!(e.eval_in_page(c, "window.fromChild").trim_matches('\''), "found");
}

#[test]
fn window_parent_and_top_follow_live_frame_relationships() {
    for shared in [false, true] {
        let mut engine = engine();
        engine.shared_frame_agents = shared;
        let mut page = load(&mut engine, r#"<!doctype html>
            <iframe id="outer" srcdoc="&lt;iframe id=inner&gt;&lt;/iframe&gt;"></iframe>
        "#);
        let result = eval(&engine, &mut page, r#"
            const outerFrame = document.getElementById('outer');
            const outerWindow = outerFrame.contentWindow;
            const innerFrame = outerFrame.contentDocument.getElementById('inner');
            const innerWindow = innerFrame.contentWindow;
            const active = [parent === window, top === window, outerWindow.parent === window,
                            innerWindow.parent === outerWindow, innerWindow.top === window];
            innerFrame.remove();
            active.concat([innerWindow.closed, innerWindow.parent === null,
                           innerWindow.top === null, outerWindow.parent === window]).join();
        "#);
        assert_eq!(result, "true,true,true,true,true,true,true,true,true", "shared={shared}");
    }
}

#[test]
fn abort_timeouts_follow_the_iframe_that_supplied_the_interface() {
    let mut engine = engine();
    let mut page = load(&mut engine, r#"<iframe id="live"></iframe>
        <iframe id="removed" srcdoc="<iframe></iframe>"></iframe>"#);
    let result = eval(&engine, &mut page, r#"
        var activeFrame = document.querySelector('#live');
        var removedFrame = document.querySelector('#removed');
        var liveInterface = activeFrame.contentWindow.AbortSignal;
        var removedInterface = removedFrame.contentWindow[0].AbortSignal;
        var activeSignal = liveInterface.timeout(0);
        var detachedSignal = removedInterface.timeout(0);
        var abortEvents = [];
        activeSignal.onabort = () => abortEvents.push(activeSignal.reason.name);
        detachedSignal.onabort = () => abortEvents.push('detached');
        removedFrame.remove();
        [liveInterface === activeFrame.contentWindow.AbortSignal,
         liveInterface !== removedInterface, activeSignal instanceof liveInterface].join(',');
    "#);
    assert_eq!(result, "true,true,true");
    settle(&engine, &mut page);
    assert_eq!(eval(&engine, &mut page, "[activeSignal.aborted, detachedSignal.aborted, ...abortEvents].join(',')"),
        "true,false,TimeoutError");
}

#[test]
fn a_saved_abort_timeout_does_not_run_in_the_iframes_next_document() {
    let mut engine = engine();
    let mut page = load(&mut engine, r#"<iframe id="child" srcdoc="<p>first</p>"></iframe>"#);
    eval(&engine, &mut page, r#"
        var frame = document.querySelector('#child');
        var proxy = frame.contentWindow;
        var oldInterface = proxy.AbortSignal;
        var oldTimeout = oldInterface.timeout;
        frame.srcdoc = '<p>second</p>';
    "#);
    settle(&engine, &mut page);
    assert_eq!(eval(&engine, &mut page, r#"
        var oldSignal = oldTimeout(0);
        var newSignal = proxy.AbortSignal.timeout(0);
        [proxy === frame.contentWindow, proxy.AbortSignal !== oldInterface, proxy.document.body.textContent].join(',');
    "#), "true,true,second");
    settle(&engine, &mut page);
    assert_eq!(eval(&engine, &mut page, "[oldSignal.aborted, newSignal.aborted].join(',')"), "false,true");
}

#[test]
fn resized_frame_is_painted_whole() {
    // A frame whose box grows after it was painted (reCAPTCHA's challenge
    // frame) must not keep the old raster's source rectangle.
    let mut e = engine();
    let inner = r#"<style>html,body{margin:0;background:rgb(0,0,255)}</style><p>inside</p>"#;
    let mut page = load(&mut e, &format!(r#"<body style="margin:0"><iframe id="f" style="border:0;width:200px;height:100px" srcdoc="{}"></iframe></body>"#, escape_attr(inner)));
    eval(&e, &mut page, "document.getElementById('f').style.cssText = 'border:0;width:300px;height:250px'");
    settle(&e, &mut page);
    let (src, image) = page
        .display_list
        .items
        .iter()
        .find_map(|it| match it {
            DisplayItem::Image { rect, src, image, .. } if rect.w == 300.0 && rect.h == 250.0 => Some((*src, image.clone())),
            _ => None,
        })
        .expect("resized frame painted");
    assert_eq!((src.w.round(), src.h.round()), (image.width as f32, image.height as f32), "source covers the whole raster");
    assert_eq!(image.pixel(image.width / 2, image.height - 2), [0, 0, 255, 255]);
}

#[test]
fn bridged_window_frame_element_keeps_the_owning_document_identity() {
    let mut e = engine();
    e.shared_frame_agents = false;
    let mut page = load(&mut e, r#"
        <iframe id=outer srcdoc="<iframe id='nested'></iframe>"></iframe>
        <script>
            let outerLoads = 0;
            const outerElement = outer.contentWindow.frameElement;
            const correctBeforeLoad = outerElement === outer;
            outerElement.addEventListener('load', () => outerLoads++);
        </script>
    "#);
    assert_eq!(eval(&e, &mut page, r#"
        const child = outer.contentDocument.getElementById('nested');
        const owner = child.contentWindow.frameElement;
        [correctBeforeLoad, outerLoads, outer.contentWindow.frameElement === outer,
         owner === child, owner.ownerDocument === outer.contentDocument].join('|');
    "#), "true|1|true|true|true");
}

#[test]
fn same_origin_child_scripts_its_parent() {
    let mut e = engine();
    let child_src = "<script>var d = parent.document; d.getElementById('out').textContent = 'from child:' + frameElement.id + ':' + (top.document === d) + ':' + d.title + ':' + (frameElement.ownerDocument === d); var s = d.createElement('span'); s.id = 'made'; d.body.appendChild(s);</script>";
    let mut page = load(&mut e, &format!(r#"<title>T</title><p id="out">none</p><iframe id="f" srcdoc="{}"></iframe>"#, escape_attr(child_src)));
    assert_eq!(eval(&e, &mut page, "document.getElementById('out').textContent"), "from child:f:true:T:true");
    assert_eq!(eval(&e, &mut page, "!!document.getElementById('made')"), "true");
    assert!(page.text().contains("from child"), "the parent was restyled: {}", page.text());
    // Later, from a timer in the child.
    let mut page2 = load(&mut e, &format!(r#"<p id="out">none</p><iframe srcdoc="{}"></iframe>"#, escape_attr("<script>setTimeout(function(){ parent.document.getElementById('out').textContent = 'timer'; }, 30);</script>")));
    settle(&e, &mut page2);
    assert_eq!(eval(&e, &mut page2, "document.getElementById('out').textContent"), "timer");
    assert!(page2.text().contains("timer"));
    // A top-level document has no frameElement.
    assert_eq!(eval(&e, &mut page2, "String(window.frameElement)"), "null");
}

#[test]
fn hover_feedback_comes_from_inside_frames() {
    let mut e = engine();
    let inner = r#"<style>html,body{margin:0;height:400px}</style><a id="l" href="https://example.test/inner" style="display:block;height:40px">link</a><input id="t" style="display:block;height:30px;width:100px">"#;
    let mut page = load(
        &mut e,
        &format!(r#"<body style="margin:0"><iframe style="border:0;width:300px;height:200px;display:block" srcdoc="{}"></iframe><p style="margin:0;height:50px">outside</p></body>"#, escape_attr(inner)),
    );
    let over_link = page.hover_info(20.0, 20.0);
    assert_eq!(over_link.cursor, "pointer");
    assert_eq!(over_link.link.map(|u| u.to_string()).as_deref(), Some("https://example.test/inner"));
    let over_input = page.hover_info(20.0, 55.0);
    assert_eq!(over_input.cursor, "text");
    assert!(over_input.link.is_none());
    let outside = page.hover_info(20.0, 220.0);
    assert!(outside.link.is_none());
    // The child's own scroll moves the input to the link's old position.
    assert!(e.scroll_at(&mut page, 20.0, 20.0, 0.0, 40.0));
    assert_eq!(page.hover_info(20.0, 15.0), over_input);
}

/// A same-origin parent drives its frame the way Speedometer does: events
/// it dispatches at the frame's nodes run the frame's listeners (in the
/// frame's realm, as that realm's event interfaces), `click()` runs the
/// frame's handlers and default actions, `contentWindow.f()` calls the
/// frame's functions (nodes come back as the parent's wrappers), and the
/// frame's microtasks run at the parent's microtask checkpoint.
#[test]
fn parent_scripts_drive_a_same_origin_frame() {
    let mut e = engine();
    let inner = r#"<input id=i><button id=b>b</button><input id=c type=checkbox>
      <script>var log = [];
        var i = document.getElementById('i');
        i.addEventListener('keydown', function (e) { log.push('key:' + e.key + ':' + e.keyCode + ':' + (e instanceof KeyboardEvent)); e.preventDefault(); });
        i.addEventListener('input', function (e) { log.push('input:' + e.target.value); });
        document.getElementById('b').onclick = function () { log.push('click'); Promise.resolve().then(function () { log.push('micro'); }); };
        function getLog() { return log.join(','); }
        function button() { return document.getElementById('b'); }
        var answer = { n: 42 };
      </script>"#;
    let mut page = load(&mut e, &format!(r#"<iframe id="f" srcdoc="{}"></iframe>"#, escape_attr(inner)));
    let r = eval(
        &e,
        &mut page,
        "(() => { const f = document.getElementById('f'), d = f.contentDocument, i = d.getElementById('i');
           i.value = 'hi'; i.dispatchEvent(new Event('input', { bubbles: true }));
           const ok = i.dispatchEvent(new f.contentWindow.KeyboardEvent('keydown', { key: 'Enter', keyCode: 13, bubbles: true, cancelable: true }));
           d.getElementById('b').click(); d.getElementById('c').click();
           return [ok, f.contentWindow.getLog(), f.contentWindow.button() === d.getElementById('b'), d.getElementById('c').checked, f.contentWindow.answer.n, typeof f.contentWindow.nothing].join('|'); })()",
    );
    assert_eq!(r, "false|input:hi,key:Enter:13:true,click|true|true|42|undefined");
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "document.getElementById('f').contentWindow.getLog()"), "input:hi,key:Enter:13:true,click,micro");
}

/// A frame whose realm used ranges in `DOMParser` / `createHTMLDocument`
/// documents is removed: its realm goes away, and the parent's ranges
/// (live slots in the parent's own documents) must be untouched by it. A
/// thread-wide list of released slots used to make the parent's next
/// `createRange` index documents it doesn't have (the tab crashed) or free
/// its own ranges' slots. Nodes of the removed frame's document held by
/// the parent fail with a JS error, never a crash.
#[test]
fn removed_frame_realm_leaves_the_parent_ranges_alone() {
    let mut e = engine();
    let inner = r#"<p>child</p><script>
        var d = new DOMParser().parseFromString('<p>a</p><p>b</p>', 'text/html');
        var h = document.implementation.createHTMLDocument('x');
        for (var i = 0; i < 6; i++) { var r = d.createRange(); r.selectNodeContents(d.body); var s = h.createRange(); s.selectNodeContents(h.body); var t = document.createRange(); t.selectNodeContents(document.body); }
        </script>"#;
    let mut page = load(&mut e, &format!(r#"<p id="x">hello</p><iframe id="f" srcdoc="{}"></iframe>"#, escape_attr(inner)));
    assert_eq!(eval(&e, &mut page, "window.r1 = document.createRange(); var t = document.getElementById('x').firstChild; r1.setStart(t, 1); r1.setEnd(t, 3); window.kept = document.getElementById('f').contentDocument.body; r1.toString()"), "el");
    eval(&e, &mut page, "document.getElementById('f').remove()");
    settle(&e, &mut page);
    assert_eq!(page.frames.children.len(), 0);
    let r = eval(&e, &mut page, "var r2 = document.createRange(); r2.selectNodeContents(document.body); var p = new DOMParser().parseFromString('<i>z</i>', 'text/html'); var r3 = p.createRange(); r3.selectNodeContents(p.body); [r1.startContainer.nodeName, r1.startOffset, r1.endOffset, r1.toString(), r3.toString()].join()");
    assert_eq!(r, "#text,1,3,el,z");
    let r = eval(&e, &mut page, "var out; try { out = String(kept.firstChild && kept.firstChild.nodeName); } catch (err) { out = 'threw'; } out + ',' + document.getElementById('x').textContent");
    assert!(r.ends_with(",hello"), "{r}");
}

/// A frame repainted after small changes (text, colors, a shadowed card
/// moving) keeps its canvas and repaints only the changed regions; every
/// result must equal painting the child from scratch. The page shows through
/// a frame without a background: there it is compared over white.
#[test]
fn damage_repainted_frames_match_full_paints() {
    for background in ["background:#fff", ""] { damage_repaints(background); }
}

fn damage_repaints(background: &str) {
    let mut e = engine();
    let mut items = String::new();
    for i in 0..12 {
        items.push_str(&format!(r#"<li id="i{i}" style="padding:3px;box-shadow:0 2px 6px rgba(0,0,0,.4);margin:6px">item {i}</li>"#));
    }
    let inner = format!(r#"<!doctype html><body style="margin:4px;font:14px sans-serif;{background}"><ul>{items}</ul><script>
        function step(n) {{
            document.getElementById('i' + (n % 12)).textContent = 'changed ' + n;
            document.getElementById('i' + ((n * 5) % 12)).style.background = n % 2 ? '#fe8' : '#8ef';
            document.getElementById('i' + ((n * 7) % 12)).style.marginLeft = (n % 3) * 9 + 'px';
            return n;
        }}
    </script></body>"#);
    let mut page = load(
        &mut e,
        &format!(r#"<!doctype html><body style="margin:0"><script>
            function stepFrame(n) {{ return document.getElementById('f').contentWindow.step(n); }}
        </script><iframe id="f" style="display:block;border:0;width:300px;height:420px" srcdoc="{}"></iframe></body>"#, escape_attr(&inner)),
    );
    let node = page.doc.element_by_id("f").unwrap();
    for n in 1..8 {
        assert_eq!(eval(&e, &mut page, &format!("stepFrame({n})")), n.to_string());
        settle(&e, &mut page);
        // Frames are rasterized when the page is presented.
        e.present(&mut page);
        let shown = page.images.get(&node).expect("frame image").clone();
        let c = child(&mut page, 0);
        let mut full = rabbithole_engine::gfx::Canvas::new(shown.width, shown.height);
        let (sx, sy) = c.page_scroll;
        e.render(c, &mut full, sx, sy);
        if !background.is_empty() {
            assert!(full.to_rgba8() == shown.pixels(), "step {n}: damage repaint differs from a full paint");
            continue;
        }
        let pixels = shown.pixels();
        assert!(pixels.chunks_exact(4).any(|p| p[3] == 0), "step {n}: the page shows through");
        // (Straight alpha of 8 bits: a level of rounding.)
        let over = |c: u8, a: u8| (c as u32 * a as u32 + 255 * (255 - a as u32) + 127) / 255;
        let off = full.to_rgba8().chunks_exact(4).zip(pixels.chunks_exact(4)).flat_map(|(f, p)| (0..3).map(move |i| over(p[i], p[3]).abs_diff(f[i] as u32))).max();
        assert!(off <= Some(1), "step {n}: damage repaint is {off:?} off a full paint");
    }
}

#[test]
fn a_fragment_navigation_during_load_does_not_reload_the_frame() {
    // A hash router setting `location` to `#/` while its document loads
    // stays in that document: the iframe fires `load` once and the page
    // is not fetched again (a second `load` restarted Speedometer steps).
    let mut e = engine();
    let child = "<p id=p>app</p><script>location.href = location.href.split('#')[0] + '#/'; document.getElementById('p').textContent = 'routed';</script>";
    let mut page = load(&mut e, &format!(
        r#"<script>var loads = 0;</script><iframe id="f" onload="loads++" src="data:text/html,{}"></iframe>"#,
        escape_attr(&child.replace('#', "%23").replace(' ', "%20"))
    ));
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "String(loads)"), "1");
}

/// A script keeps an element of a frame's first document and the frame
/// then navigates to a smaller document: reading `isConnected` or the
/// element's box (a ResizeObserver watching it does both every frame)
/// must not index the new document with the old node id.
#[test]
fn nodes_of_a_replaced_frame_document_stay_usable() {
    let mut e = engine();
    let mut page = load(&mut e, "<p>parent</p>");
    let r = eval(
        &e,
        &mut page,
        "var i = document.createElement('iframe'); document.body.appendChild(i); var d = i.contentDocument; \
         for (var k = 0; k < 40; k++) d.body.appendChild(d.createElement('div')); window.kept = d.body.lastChild; \
         i.srcdoc = 'x'; typeof kept.isConnected",
    );
    assert_eq!(r, "boolean");
    settle(&e, &mut page);
    let r = eval(&e, &mut page, "try { [typeof kept.isConnected, typeof kept.getBoundingClientRect().width, document.querySelector('iframe').contentDocument.body.textContent].join() } catch (err) { 'threw ' + err.message }");
    assert_eq!(r, "boolean,number,x");
}

/// A same-origin frame's WindowProxy is a Window: sandboxing libraries
/// create a hidden about:blank iframe and check that its window's
/// constructor is Window before taking pristine built-ins from it.
#[test]
fn same_origin_frame_window_is_a_window() {
    let mut e = engine();
    let mut page = load(&mut e, "<p>parent</p>");
    let r = eval(
        &e,
        &mut page,
        "var i = document.createElement('iframe'); i.style.display = 'none'; document.body.appendChild(i); var w = i.contentWindow; \
         [w.constructor === w.Window, w.constructor.name, w instanceof w.Window, Object.getPrototypeOf(w) === w.Window.prototype, Object.prototype.toString.call(w), typeof w.JSON.stringify].join()",
    );
    assert_eq!(r, "true,Window,true,true,[object Window],function");
}

#[test]
fn same_origin_window_assignment_runs_property_setters_in_the_child() {
    let mut e = engine();
    let inner = r#"<script>
        let writes = 0;
        Object.defineProperty(window, 'count', {
            get() { return writes; }, set(value) { writes += value; }
        });
        Object.defineProperty(window, 'fixed', {value: 1});
        function read() { return [count, initial, typeof missing].join(','); }
    </script>"#;
    let mut page = load(&mut e, &format!(r#"<iframe srcdoc="{}"></iframe>"#, escape_attr(inner)));
    let output = eval(&e, &mut page, r#"(() => {
        const child = window.frames[0];
        child.count = 5;
        child.initial = 'from parent';
        child.missing = undefined;
        return [child.read(), 'missing' in child, 'absent' in child, Reflect.set(child, 'fixed', 4)].join('|');
    })()"#);
    assert_eq!(output, "5,from parent,undefined|true|false|false");
}

#[test]
fn same_origin_window_keeps_assigned_objects_and_nodes_with_their_identity() {
    let mut e = engine();
    let mut page = load(&mut e, r#"<iframe srcdoc="<p id=text>child</p>"></iframe>"#);
    let output = eval(&e, &mut page, r#"(() => {
        const w = window.frames[0], obj = {a: 1}, node = w.document.getElementById('text'), own = document.createElement('div');
        w.obj = obj; w.node = node; w.own = own; w.fn = () => 7;
        const kept = [w.obj === obj, w.node === node, w.own === own, w.fn()];
        w.obj = 'text';
        return kept.concat([w.obj, w.read === undefined]).join(',');
    })()"#);
    assert_eq!(output, "true,true,true,7,text,true");
}

#[test]
fn adopted_declarative_shadow_roots_use_the_owner_documents_global_registry() {
    let mut e = engine();
    e.shared_frame_agents = true;
    let mut page = load(&mut e, r#"
        <template id=source>
          <div id=global><template shadowrootmode=open shadowrootclonable></template></div>
          <div id=keep-null><template shadowrootmode=open shadowrootclonable shadowrootcustomelementregistry></template></div>
        </template>
        <iframe srcdoc="<!doctype html><body>"></iframe>
    "#);
    let output = eval(&e, &mut page, r#"(() => {
        const clone = document.querySelector('#source').content.cloneNode(true);
        const frame = document.querySelector('iframe');
        const destination = frame.contentDocument;
        const registry = frame.contentWindow.customElements;
        destination.body.appendChild(clone);
        const root = destination.querySelector('#global').shadowRoot;
        const nullRoot = destination.querySelector('#keep-null').shadowRoot;
        const frameless = document.implementation.createHTMLDocument();
        const unmapped = frameless.createElement('div').attachShadow({mode: 'open'});
        return [
            !!registry && registry !== customElements,
            root.ownerDocument === destination,
            root.customElementRegistry === registry,
            nullRoot.customElementRegistry === null,
            unmapped.customElementRegistry === null,
        ].join(',');
    })()"#);
    assert_eq!(output, "true,true,true,true,true");
}

#[test]
fn bridged_shadow_root_registry_matches_the_bridged_document_after_adoption() {
    let mut e = engine();
    e.shared_frame_agents = false;
    let mut page = load(&mut e, r#"
        <div id=null-host><template shadowrootmode=open shadowrootcustomelementregistry></template></div>
        <iframe srcdoc="<!doctype html><body>"></iframe>
    "#);
    let output = eval(&e, &mut page, r#"(() => {
        const destination = document.querySelector('iframe').contentDocument;
        const host = document.createElement('div'), root = host.attachShadow({mode: 'closed'});
        const nullHost = document.querySelector('#null-host'), nullRoot = nullHost.shadowRoot;
        destination.body.appendChild(host);
        destination.body.appendChild(nullHost);
        return [
            !!destination.customElementRegistry,
            root.ownerDocument === destination,
            root.customElementRegistry === destination.customElementRegistry,
            nullRoot.customElementRegistry === null,
        ].join(',');
    })()"#);
    assert_eq!(output, "true,true,true,true");
}

#[test]
fn programmatic_focus_retargets_events_within_a_same_origin_frames_shadow_root() {
    let mut e = engine();
    e.shared_frame_agents = true;
    let mut page = load(&mut e, r#"<iframe srcdoc="<button id=outside>Outside</button><div id=host></div>"></iframe>"#);
    let output = eval(&e, &mut page, r#"(() => {
        const w = window.frames[0], d = w.document;
        const outside = d.getElementById('outside'), host = d.getElementById('host');
        const root = host.attachShadow({mode: 'open'});
        root.innerHTML = '<button id=first>First</button><button id=second>Second</button>';
        const first = root.getElementById('first'), second = root.getElementById('second');
        const log = [];
        first.addEventListener('focusin', e => log.push(e.relatedTarget === null && e.composedPath().at(-1) === w));
        host.addEventListener('focusin', e => log.push(e.target === host));
        host.addEventListener('focusout', e => log.push(e.target === host && e.relatedTarget === outside));
        first.addEventListener('blur', e => log.push(e.relatedTarget === second));
        second.addEventListener('focusin', e => log.push(e.relatedTarget === first &&
            e.composedPath().length === 2 && e.composedPath()[1] === root));
        second.addEventListener('blur', e => log.push(e.relatedTarget === outside));
        outside.addEventListener('focus', e => log.push(e.relatedTarget === host));
        first.focus();
        second.focus();
        outside.focus();
        log.push(d.activeElement === outside && root.activeElement === null);
        return log.join(',');
    })()"#);
    assert_eq!(output, "true,true,true,true,true,true,true,true");
}

#[test]
fn element_focus_events_expose_the_owning_window_as_view() {
    let source = escape_attr(r#"
        <button id=inner>Inner</button>
        <script>
            window.innerViews = [];
            for (const type of ['focus', 'focusin', 'blur', 'focusout']) {
                inner.addEventListener(type, ev => innerViews.push(ev.type + ':' + (ev.view === window)));
            }
            window.reportViews = () => innerViews.join('|');
        </script>
    "#);
    let expected = "focus:true|focusin:true|blur:true|focusout:true";
    for shared in [false, true] {
        let mut e = engine();
        e.shared_frame_agents = shared;
        let mut page = load(&mut e, &format!(r#"
            <button id=outer>Outer</button><iframe id=child srcdoc="{source}"></iframe>
        "#));
        eval(&e, &mut page, r#"
            const outerViews = [];
            for (const type of ['focus', 'focusin', 'blur', 'focusout']) {
                outer.addEventListener(type, ev => outerViews.push(ev.type + ':' + (ev.view === window)));
            }
        "#);
        let outer = page.doc.element_by_id("outer").unwrap();
        e.focus_element(&mut page, Some(outer));
        e.focus_element(&mut page, None);
        assert_eq!(eval(&e, &mut page, "outerViews.join('|')"), expected);
        eval(&e, &mut page, r#"
            const w = child.contentWindow, d = child.contentDocument;
            const button = d.getElementById('inner');
            const parentViews = [];
        "#);
        if shared {
            eval(&e, &mut page, r#"
                for (const type of ['focus', 'focusin', 'blur', 'focusout']) {
                    button.addEventListener(type, ev => parentViews.push(ev.type + ':' + (ev.view === w)));
                }
            "#);
        }
        eval(&e, &mut page, "button.focus(); button.blur()");
        assert_eq!(eval(&e, &mut page, "w.reportViews()"), expected, "shared realms {shared}");
        if shared {
            assert_eq!(eval(&e, &mut page, "parentViews.join('|')"), expected);
        }
    }
}

#[test]
fn shared_frame_focus_reentry_resumes_the_original_listener_without_stale_focusin() {
    let mut e = engine();
    e.shared_frame_agents = true;
    let inner = escape_attr(r#"
        <button id=a>A</button><button id=b>B</button>
        <script>
            window.trace = [];
            const active = () => document.activeElement.id || document.activeElement.localName;
            a.addEventListener("focus", () => trace.push("child-first:" + active()));
            a.addEventListener("blur", e => trace.push("blur:" + active() + ":" + e.relatedTarget.id));
            a.addEventListener("focusin", () => trace.push("stale"));
            b.addEventListener("focusin", () => trace.push("b:" + active()));
            function attachTail() {
                a.addEventListener("focus", e => trace.push("child-tail:" + e.target.id + ":" + active()));
            }
        </script>
    "#);
    let mut page = load(&mut e, &format!(r#"<iframe srcdoc="{inner}"></iframe>"#));
    let trace = eval(&e, &mut page, r#"(() => {
        const w = document.querySelector('iframe').contentWindow;
        const a = w.document.getElementById('a'), b = w.document.getElementById('b');
        a.addEventListener('focus', e => {
            w.trace.push('parent:' + e.target.id);
            b.focus();
            w.trace.push('parent-return:' + w.document.activeElement.id);
        }, {once: true});
        w.attachTail();
        a.focus();
        return w.trace.join('|');
    })()"#);
    assert_eq!(trace, concat!(
        "child-first:a|parent:a|blur:body:b|b:b|parent-return:b|child-tail:a:b"
    ));
}

#[test]
fn shared_frame_can_finish_local_focus_after_blur_redirects_the_active_context() {
    let mut e = engine();
    e.shared_frame_agents = true;
    let mut page = load(&mut e, r#"
        <button id=parentButton>Parent</button>
        <iframe id=first srcdoc="<button id='a'>A</button><button id='b'>B</button>"></iframe>
        <iframe id=second srcdoc="<button id='c'>C</button>"></iframe>
    "#);
    let trace = eval(&e, &mut page, r#"
        const p = document.getElementById('parentButton');
        const first = document.getElementById('first'), second = document.getElementById('second');
        const d = first.contentDocument, sibling = second.contentDocument;
        const a = d.getElementById('a'), b = d.getElementById('b'), c = sibling.getElementById('c');
        const active = doc => doc.activeElement.id || doc.activeElement.localName;
        const snapshot = () => [document, d, sibling].map(doc => active(doc) + ':' + doc.hasFocus()).join('|');
        const events = [];
        a.focus();
        for (const n of [p, first, a, b]) {
            for (const type of ['focus', 'focusin', 'blur', 'focusout']) {
                n.addEventListener(type, ev => events.push(
                    [n.id, type, ev.relatedTarget?.id || '-', active(document), active(d)].join(':')));
            }
        }
        a.addEventListener('blur', () => p.focus(), {once: true});
        b.focus();
        events.join('|') + ';' + snapshot() + ':' + b.matches(':focus');
    "#);
    assert_eq!(trace, concat!(
        "a:blur:b:first:body|parentButton:focus:-:parentButton:body|",
        "parentButton:focusin:-:parentButton:body|a:focusout:b:parentButton:body|",
        "b:focus:a:parentButton:b|b:focusin:a:parentButton:b;",
        "parentButton:true|b:false|body:false:false"
    ));
    assert_eq!(eval(&e, &mut page, "const count = events.length; b.focus(); [events.length === count, snapshot()].join('|')"),
        "true|parentButton:true|b:false|body:false");
    assert_eq!(eval(&e, &mut page, "c.focus(); snapshot()"), "second:true|b:false|c:true");
    assert_eq!(eval(&e, &mut page, "b.blur(); snapshot()"), "first:true|body:true|body:false");
}

#[test]
fn programmatic_child_focus_updates_the_parent_chain_synchronously() {
    let first = r#"
        <button id="a">A</button><button id="b">B</button>
        <script>
            window.parentAtFocus = null;
            window.keyHits = 0;
            a.addEventListener('focus', () => {
                window.parentAtFocus = parent.document.activeElement.id;
                b.focus();
            });
            b.addEventListener('keydown', () => window.keyHits++);
        </script>
    "#;
    for shared in [false, true] {
        let mut e = engine();
        e.shared_frame_agents = shared;
        let mut page = load(&mut e, &format!(r#"
            <button id="outside">Outside</button>
            <iframe id="first" srcdoc="{}"></iframe>
            <iframe id="second" srcdoc="<button id='c'>C</button>"></iframe>
        "#, escape_attr(first)));
        assert_eq!(eval(&e, &mut page, r#"
            const outside = document.getElementById('outside');
            const first = document.getElementById('first'), second = document.getElementById('second');
            const one = first.contentDocument, two = second.contentDocument;
            const a = one.getElementById('a'), b = one.getElementById('b'), c = two.getElementById('c');
            const active = doc => doc.activeElement.id || doc.activeElement.localName;
            const snapshot = () => [active(document), active(one), active(two)].join('|');
            outside.focus();
            a.focus();
            [first.contentWindow.parentAtFocus, snapshot()].join('|');
        "#), "first|first|b|body", "shared realms {shared}");
        e.key_input(&mut page, "x", "KeyX", true, Default::default());
        assert_eq!(eval(&e, &mut page, "first.contentWindow.keyHits"), "1");
        assert_eq!(eval(&e, &mut page, "b.blur(); snapshot()"), "first|body|body");
        assert_eq!(eval(&e, &mut page, "a.focus(); outside.focus(); snapshot()"), "outside|body|body");
        assert_eq!(eval(&e, &mut page, "a.focus(); c.focus(); snapshot()"), "second|body|c");
        eval(&e, &mut page, "second.srcdoc = '<button id=next>Next</button>'");
        settle(&e, &mut page);
        assert_eq!(eval(&e, &mut page, "[active(document), active(second.contentDocument)].join('|')"), "second|body");
        assert_eq!(eval(&e, &mut page, "second.remove(); active(document)"), "body");
    }
}

#[test]
fn a_same_origin_frames_range_keeps_its_identity_and_tracks_both_realms_edits() {
    let mut e = engine();
    let inner = "<p id=text>alphabet</p><script>var live=document.createRange();live.setStart(text.firstChild,1);live.setEnd(text.firstChild,5);function contents(){return live.toString()} function move(){live.setStart(text.firstChild,2)}</script>";
    let mut page = load(&mut e,&format!(r#"<iframe id="child" srcdoc="{}"></iframe>"#,escape_attr(inner)));
    let result = eval(&e,&mut page,r#"(() => {
      const w=child.contentWindow, r=w.live, t=child.contentDocument.getElementById('text').firstChild;
      const initial=[r instanceof w.Range,r===w.live,r.startContainer===t,r.toString()];
      r.setEnd(t,6);
      const changed=w.contents();
      w.move();
      t.insertData(0,'x');
      return [...initial,changed,r.startOffset,r.endOffset,r.toString(),w.contents()].join('|');
    })()"#);
    assert_eq!(result,"true|true|true|lpha|lphab|3|7|phab|phab");
}

#[test]
fn an_exported_range_keeps_its_original_frame_document_after_navigation() {
    let mut e = engine();
    e.shared_frame_agents = false;
    let inner = "<p id=text>alphabet</p><script>var live=document.createRange();live.setStart(text.firstChild,1);live.setEnd(text.firstChild,5)</script>";
    let mut page = load(&mut e, &format!(r#"<iframe id="child" srcdoc="{}"></iframe>"#, escape_attr(inner)));
    eval(&e, &mut page, r#"
        globalThis.savedRange = child.contentWindow.live;
        child.srcdoc = '<p id=text>replaced</p>';
    "#);
    settle(&e, &mut page);
    page.script.host.as_mut().unwrap().gc();
    assert_eq!(eval(&e, &mut page, r#"(() => {
        const original = savedRange.startContainer;
        const fresh = child.contentDocument.getElementById('text').firstChild;
        original.insertData(0, 'x');
        return [savedRange.toString(), savedRange.startContainer === original,
                original !== fresh, savedRange.startOffset, fresh.data].join('|');
    })()"#), "lpha|true|true|2|replaced");
    let range = {
        let realm = page.script.host.as_mut().unwrap().realm();
        realm.get_str(rabbithole_script::js::Value::Object(realm.global()), "savedRange").unwrap().as_object().unwrap()
    };
    eval(&e, &mut page, "delete globalThis.savedRange; void 0");
    let host = page.script.host.as_mut().unwrap();
    host.gc();
    assert!(host.realm().heap.try_get_cached(range).is_none());
}

#[test]
fn an_exported_range_can_move_to_the_owning_frame_before_it_navigates() {
    let mut e = engine();
    e.shared_frame_agents = false;
    let inner = r#"<p id=text>alphabet</p><script>
      var live = document.createRange();
      live.selectNodeContents(parent.document.querySelector('p').firstChild);
      function moveHome() {
        live.setStart(text.firstChild, 1);
        live.setEnd(text.firstChild, 5);
      }
    </script>"#;
    let mut page = load(&mut e, &format!(r#"<p>outside</p><iframe id="child" srcdoc="{}"></iframe>"#, escape_attr(inner)));
    assert_eq!(eval(&e, &mut page, r#"
        const w = child.contentWindow;
        const saved = w.live;
        const before = saved.toString();
        const same = saved === w.live;
        w.moveHome();
        [before, same, saved.toString()].join('|');
    "#), "outside|true|lpha");
    eval(&e, &mut page, "child.srcdoc = '<p>new</p>'");
    settle(&e, &mut page);
    page.script.host.as_mut().unwrap().gc();
    assert_eq!(eval(&e, &mut page, "saved.toString()"), "lpha");
}

#[test]
fn editing_commands_use_the_current_frame_document_after_navigation() {
    let mut engine = engine();
    let mut page = load(&mut engine, r#"
        <iframe srcdoc="<div contenteditable><p>abcdef</p></div>"></iframe>
        <script>
        const editorFrame = document.querySelector('iframe');
        function editAndUndo() {
            const doc = editorFrame.contentDocument;
            const host = doc.querySelector('div');
            const range = document.createRange();
            range.setStart(host.firstChild.firstChild, 3);
            range.collapse(true);
            const selection = doc.getSelection();
            selection.removeAllRanges();
            selection.addRange(range);
            return [doc.queryCommandState('styleWithCSS'),
                doc.queryCommandValue('defaultParagraphSeparator'),
                doc.execCommand('insertParagraph'), host.innerHTML,
                doc.execCommand('undo'), host.innerHTML].join('|');
        }
        </script>"#);
    eval(&engine, &mut page, "editorFrame.contentDocument.execCommand('styleWithCSS', false, 'true'); editorFrame.contentDocument.execCommand('defaultParagraphSeparator', false, 'p')");
    assert_eq!(eval(&engine, &mut page, "editAndUndo()"), "true|p|true|<p>abc</p><p>def</p>|true|<p>abcdef</p>");
    eval(&engine, &mut page, "editorFrame.srcdoc = editorFrame.srcdoc");
    settle(&engine, &mut page);
    assert_eq!(eval(&engine, &mut page, "editAndUndo()"), "false|div|true|<p>abc</p><p>def</p>|true|<p>abcdef</p>");
}

#[test]
fn same_origin_frames_share_detached_documents_and_their_live_ranges() {
    let mut e = engine();
    let inner = r#"<script>
        var detached = new DOMParser().parseFromString('<p>alphabet</p>', 'text/html');
        var text = detached.body.firstChild.firstChild;
        var live = detached.createRange();
        live.setStart(text, 1);
        live.setEnd(text, 5);
        function contents() { return live.toString(); }
    </script>"#;
    let mut page = load(&mut e, &format!(r#"<iframe id="child" srcdoc="{}"></iframe>"#, escape_attr(inner)));
    let result = eval(&e, &mut page, r#"(() => {
        const local = document.implementation.createHTMLDocument('separate');
        const w = child.contentWindow, doc = w.detached, r = w.live, text = w.text;
        const identities = [doc !== local, text.ownerDocument === doc,
                            r.startContainer === text, doc === w.detached];
        text.insertData(0, 'x');
        r.setEnd(text, 7);
        const shared = w.contents();
        child.remove();
        return [...identities, shared, r.toString(), local.title].join('|');
    })()"#);
    assert_eq!(result, "true|true|true|true|lphab|lphab|separate");
}

#[test]
fn bridged_focus_respects_prevent_scroll_in_the_child_document() {
    let mut e = engine();
    e.shared_frame_agents = false;
    let mut page = load(&mut e, r#"
        <iframe id=child height=100 srcdoc="<button id='offscreen' style='position:absolute;top:210px'>Focus</button>"></iframe>
    "#);
    eval(&e, &mut page, r#"
        const doc = document.getElementById('child').contentDocument;
        const button = doc.getElementById('offscreen');
        button.focus({preventScroll: true});
    "#);
    assert_eq!(child(&mut page, 0).page_scroll.1, 0.0);
    eval(&e, &mut page, "button.blur(); button.focus()");
    assert!(child(&mut page, 0).page_scroll.1 > 0.0);
}

#[test]
fn srcdoc_loads_before_its_owner_and_reloads_on_an_identical_assignment() {
    let mut engine = engine();
    let mut page = load(&mut engine, r#"<iframe id="f" srcdoc="<script>window.ready=1</script>"></iframe>
      <script>
        var events = [];
        document.addEventListener('DOMContentLoaded', () => events.push(document.readyState));
        f.onload = () => events.push('child:' + f.contentWindow.ready);
        window.onload = () => events.push('parent:' + f.contentWindow.ready);
      </script>"#);
    assert_eq!(eval(&engine, &mut page, "events.join('|')"), "interactive|child:1|parent:1");
    eval(&engine, &mut page, "f.contentWindow.ready=2; f.srcdoc=f.srcdoc");
    settle(&engine, &mut page);
    assert_eq!(eval(&engine, &mut page, "events.join('|')"), "interactive|child:1|parent:1|child:1");
}

#[test]
fn srcdoc_reload_restores_the_committed_markup_and_base() {
    for shared in [false, true] {
        for api in ["location", "navigation"] {
            let mut e = engine();
            e.shared_frame_agents = shared;
            let mut page = load(&mut e, r#"
                <base id=base href="/initial/">
                <iframe id=child srcdoc="<base href='inside/'><p id=original>original</p>"></iframe>
            "#);
            assert_eq!(eval(&e, &mut page, r#"
                const frame = document.getElementById('child');
                const proxy = frame.contentWindow;
                const previous = frame.contentDocument;
                const initial = proxy.location.href;
                proxy.location.href = 'about:srcdoc#anchor';
                initial;
            "#), "about:srcdoc");
            settle(&e, &mut page);
            assert_eq!(eval(&e, &mut page, r#"
                [frame.contentDocument === previous, proxy.location.href].join('|')
            "#), "true|about:srcdoc#anchor");
            assert_eq!(eval(&e, &mut page, &format!(r#"
                const parentHistoryLength = history.length;
                document.getElementById('base').href = '/changed/';
                previous.getElementById('original').textContent = 'live mutation';
                let loads = 0;
                frame.onload = () => loads++;
                proxy.{api}.reload();
                String(frame.contentDocument === previous);
            "#)), "true", "{api}.reload, shared realms {shared}");
            settle(&e, &mut page);
            assert_eq!(eval(&e, &mut page, r#"
                const current = frame.contentDocument;
                [current !== previous, frame.contentWindow === proxy, proxy.location.href,
                 current.getElementById('original')?.textContent,
                 previous.getElementById('original')?.textContent,
                 loads, history.length === parentHistoryLength].join('|');
            "#), "true|true|about:srcdoc#anchor|original|live mutation|1|true",
                "{api}.reload, shared realms {shared}");
            assert_eq!(child(&mut page, 0).base_url.to_string(), "https://example.test/initial/inside/");
        }
    }
}

#[test]
fn clipboard_shortcuts_share_memory_only_with_pages_of_the_same_engine() {
    let mut e = engine();
    let mut source = load(&mut e, "<p id=s>one <b>two</b></p>");
    let mut dest = load(&mut e, "<div id=t contenteditable=plaintext-only></div>");
    e.eval_in_page(&mut source, "getSelection().selectAllChildren(s)");
    let ctrl = Modifiers { ctrl: true, ..Default::default() };
    e.key_input(&mut source, "c", "KeyC", true, ctrl);
    e.eval_in_page(&mut dest, "t.focus();getSelection().collapse(t,0);var events=[];for (const k of ['paste','beforeinput','input']) t.addEventListener(k,e=>events.push([k,e.isTrusted,(e.clipboardData||e.dataTransfer)?.getData('text/plain')]))");
    e.key_input(&mut dest, "v", "KeyV", true, ctrl);
    assert_eq!(e.eval_in_page(&mut dest, "t.textContent"), "'one two'");
    assert_eq!(e.eval_in_page(&mut dest, "events.length===3&&events.every(x=>x[1]&&x[2]==='one two')"), "true");
    assert_eq!(e.eval_in_page(&mut dest, "document.execCommand('paste')"), "false");
    let mut other = engine();
    let mut blank = load(&mut other, "<textarea id=t></textarea>");
    other.eval_in_page(&mut blank, "t.focus()");
    other.key_input(&mut blank, "v", "KeyV", true, ctrl);
    assert_eq!(other.eval_in_page(&mut blank, "t.value"), "''");
}

/// A page of `n` 200px-high iframes stacked in a 600px viewport.
fn stacked_frames(e: &mut Engine, n: usize) -> Page {
    let mut html = String::from(r#"<!doctype html><body style="margin:0">"#);
    for i in 0..n {
        let inner = format!("<body style='margin:0'><p id=p>frame {i}</p></body>");
        html.push_str(&format!(r#"<iframe id=f{i} style="display:block;border:0;width:300px;height:200px" srcdoc="{}"></iframe>"#, escape_attr(&inner)));
    }
    load(e, &html)
}

#[test]
fn present_rasters_only_the_frames_that_changed() {
    let mut e = engine();
    let mut page = stacked_frames(&mut e, 10);
    e.present(&mut page);
    let base = page.incr.frame_rasters;
    // Nothing changed: nothing is rasterized again.
    e.present(&mut page);
    assert_eq!(page.incr.frame_rasters, base);
    // A change in the parent leaves the frames alone.
    eval(&e, &mut page, "document.body.style.background = 'red'");
    settle(&e, &mut page);
    e.present(&mut page);
    assert_eq!(page.incr.frame_rasters, base, "unrelated change re-rasterized frames");
    // A change inside one frame rasterizes that one only.
    eval(&e, &mut page, "document.getElementById('f3').contentDocument.getElementById('p').textContent = 'changed'");
    settle(&e, &mut page);
    e.present(&mut page);
    assert_eq!(page.incr.frame_rasters, base + 1, "only the changed frame is rasterized");
}

#[test]
fn present_skips_changed_frames_far_from_the_painted_area() {
    let mut e = engine();
    let mut page = stacked_frames(&mut e, 10);
    e.present(&mut page);
    let base = page.incr.frame_rasters;
    eval(&e, &mut page, "document.getElementById('f0').contentDocument.getElementById('p').textContent = 'near'");
    eval(&e, &mut page, "document.getElementById('f9').contentDocument.getElementById('p').textContent = 'far'");
    settle(&e, &mut page);
    // Painting the top 600px: frame 0 is raster, frame 9 (y 1800) waits.
    page.incr.present_area = Some(rabbithole_engine::gfx::Rect::new(0.0, 0.0, 800.0, 600.0));
    e.present(&mut page);
    assert_eq!(page.incr.frame_rasters, base + 1);
    // Presenting again changes nothing.
    e.present(&mut page);
    assert_eq!(page.incr.frame_rasters, base + 1);
    // Once the area reaches it, the far frame is rasterized.
    page.incr.present_area = Some(rabbithole_engine::gfx::Rect::new(0.0, 1500.0, 800.0, 600.0));
    e.present(&mut page);
    assert_eq!(page.incr.frame_rasters, base + 2);
    // Without an area everything is brought up to date.
    page.incr.present_area = None;
    e.present(&mut page);
    assert_eq!(page.incr.frame_rasters, base + 2);
}

#[test]
fn host_exit_leaves_fullscreen_in_the_frame_and_its_parent() {
    let mut e = engine();
    let inner = r#"<style>body{margin:0}</style><div id="player" style="width:200px;height:100px"><button id="b" style="width:100px;height:40px">go</button></div>
        <script>
        window.changes = 0;
        document.addEventListener('fullscreenchange', () => { window.changes++; });
        document.getElementById('b').addEventListener('click', () => {
            document.getElementById('player').requestFullscreen().catch(() => {});
        });
        </script>"#;
    let mut page = load(
        &mut e,
        &format!(r#"<body style="margin:0"><iframe id="f" allowfullscreen style="border:0;width:300px;height:200px" srcdoc="{}"></iframe>"#, escape_attr(inner)),
    );
    assert!(!page.fullscreen_active());
    e.click_at(&mut page, 50.0, 20.0, Modifiers::default());
    settle(&e, &mut page);
    assert!(page.fullscreen_active(), "the frame's container is fullscreen in the top-level document");
    assert_eq!(eval(&e, child(&mut page, 0), "document.fullscreenElement && document.fullscreenElement.id"), "player");
    assert_eq!(eval(&e, child(&mut page, 0), "String(window.changes)"), "1");
    // Back / a system gesture: the host unfullscreens everything.
    assert!(page.exit_fullscreen_all());
    settle(&e, &mut page);
    assert!(!page.fullscreen_active());
    assert_eq!(eval(&e, child(&mut page, 0), "String(document.fullscreenElement)"), "null");
    assert_eq!(eval(&e, child(&mut page, 0), "String(window.changes)"), "2", "fullscreenchange fires on exit");
    assert!(!page.exit_fullscreen_all());
}

/// The press that follows the exit at once enters again before the next frame:
/// the page hears of both, each while it is so.
#[test]
fn a_frame_that_enters_again_at_once_hears_of_the_exit() {
    let mut e = engine();
    let inner = r#"<style>body{margin:0}</style><button id="b" style="width:100px;height:40px">go</button>
        <script>
        window.seen = [];
        document.addEventListener('fullscreenchange', () => seen.push(document.fullscreenElement ? 'in' : 'out'));
        document.getElementById('b').addEventListener('click', () => document.body.requestFullscreen().catch(() => seen.push('refused')));
        </script>"#;
    let mut page = load(
        &mut e,
        &format!(r#"<body style="margin:0"><iframe id="f" allowfullscreen style="border:0;width:300px;height:200px" srcdoc="{}"></iframe>"#, escape_attr(inner)),
    );
    e.click_at(&mut page, 50.0, 20.0, Modifiers::default());
    settle(&e, &mut page);
    assert!(page.exit_fullscreen_all());
    e.click_at(&mut page, 50.0, 20.0, Modifiers::default());
    settle(&e, &mut page);
    assert!(page.fullscreen_active());
    assert_eq!(eval(&e, child(&mut page, 0), "seen.join()"), "in,out,in");
    // Without another entry it is told in the next frame, once.
    assert!(page.exit_fullscreen_all());
    settle(&e, &mut page);
    assert_eq!(eval(&e, child(&mut page, 0), "seen.join()"), "in,out,in,out");
}

/// The frame element is fullscreen for the document in it, not for whatever
/// the frame shows next.
#[test]
fn navigating_a_fullscreen_frame_leaves_fullscreen() {
    let mut e = engine();
    let inner = r#"<style>body{margin:0}</style><button id="b" style="width:100px;height:40px">go</button>
        <script>document.getElementById('b').addEventListener('click', () => document.body.requestFullscreen());</script>"#;
    let mut page = load(
        &mut e,
        &format!(r#"<body style="margin:0"><script>window.changes = 0; document.addEventListener('fullscreenchange', () => {{ changes++; }});</script>
            <iframe id="f" allowfullscreen style="border:0;width:300px;height:200px" srcdoc="{}"></iframe>"#, escape_attr(inner)),
    );
    e.click_at(&mut page, 50.0, 20.0, Modifiers::default());
    settle(&e, &mut page);
    assert!(page.fullscreen_active());
    eval(&e, &mut page, "document.getElementById('f').srcdoc = '<p>next</p>'");
    settle(&e, &mut page);
    assert!(!page.fullscreen_active());
    assert_eq!(eval(&e, &mut page, "String(document.fullscreenElement) + changes"), "null2");
}

/// `navigator.language(s)` report the `Accept-Language` the requests carry,
/// so markup a server picked by that header agrees with what scripts see.
#[test]
fn navigator_languages_follow_the_accept_language_setting() {
    let mut engine = engine();
    engine.loader.fetcher.accept_language = "es-ES,es;q=0.9,en;q=0.8".into();
    let mut page = load(&mut engine, "<!doctype html><p>x</p>");
    assert_eq!(eval(&engine, &mut page, "navigator.language + '|' + navigator.languages.join(',')"), "es-ES|es-ES,es,en");
}

/// Removing an iframe unloads its document: `pagehide` then `unload` run,
/// also for the documents nested in it, once the removing script is done.
/// (The handlers report with keepalive requests, which outlive the frame.)
#[test]
fn removing_an_iframe_fires_pagehide_and_unload() {
    for shared in [false, true] {
        let recorder = record_frame_requests();
        let mut engine = engine();
        engine.shared_frame_agents = shared;
        let url = Url::parse(&format!("{}/parent", recorder.origin)).unwrap();
        let report = |name: &str| format!("fetch('/event/{name}', {{ keepalive: true }});");
        let inner = format!("<script>addEventListener('unload', () => {{ {} }});</script>", report("inner-unload"));
        let outer = format!(
            "<script>addEventListener('pagehide', e => {{ {} }}); addEventListener('unload', () => {{ {} }});</script><iframe srcdoc=\"{}\"></iframe>",
            report("pagehide"), report("unload"), inner.replace('"', "&quot;"));
        let html = format!("<!doctype html><iframe id=subject srcdoc=\"{}\"></iframe>", outer.replace('"', "&quot;"));
        let mut page = engine.load_html(&html, url, Viewport { width: 800.0, height: 600.0 });
        settle(&engine, &mut page);
        assert!(recorder.paths().is_empty(), "shared realms {shared}");
        eval(&engine, &mut page, "document.getElementById('subject').remove()");
        settle(&engine, &mut page);
        std::thread::sleep(Duration::from_millis(300));
        let mut paths = recorder.paths();
        paths.sort();
        assert_eq!(paths, ["/event/inner-unload", "/event/pagehide", "/event/unload"], "shared realms {shared}");
    }
}

/// A keepalive request started from an `unload` handler is not abandoned
/// with the document.
#[test]
fn keepalive_request_from_unload_outlives_its_frame() {
    let recorder = record_frame_requests();
    let mut engine = engine();
    engine.shared_frame_agents = false;
    let url = Url::parse(&format!("{}/parent", recorder.origin)).unwrap();
    let html = "<!doctype html><iframe id=subject srcdoc=\"<script>addEventListener('unload', () => { fetch('/beacon-target', { keepalive: true }); });</script>\"></iframe>";
    let mut page = engine.load_html(html, url, Viewport { width: 800.0, height: 600.0 });
    settle(&engine, &mut page);
    eval(&engine, &mut page, "document.getElementById('subject').remove()");
    settle(&engine, &mut page);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(recorder.paths(), ["/beacon-target"]);
}

/// Removing a frame must retire its DOM at once, even though its pagehide
/// and unload callbacks are still waiting for the removing script to finish.
#[test]
fn retained_frame_document_survives_queued_unload() {
    for shared in [false, true] {
        let mut engine = engine();
        engine.shared_frame_agents = shared;
        let mut page = load(&mut engine, r#"<!doctype html>
            <iframe srcdoc="<p id=subject>old</p>
                <script>
                addEventListener('pagehide', () => document.getElementById('subject').textContent += '-hidden');
                addEventListener('unload', () => document.getElementById('subject').textContent += '-unloaded');
                </script>"></iframe>"#);
        let at_removal = eval(&engine, &mut page, r#"
            const frame = document.querySelector('iframe');
            const proxy = frame.contentWindow, old = proxy.document;
            const subject = old.getElementById('subject');
            frame.remove();
            subject.textContent += '-retained';
            [proxy.closed, proxy.document === old, old.defaultView === null,
                old.getElementById('subject') === subject, subject.textContent].join('|')
        "#);
        assert_eq!(at_removal, "true|true|true|true|old-retained", "shared realms {shared}");
        settle(&engine, &mut page);
        assert_eq!(eval(&engine, &mut page, "proxy.document.getElementById('subject').textContent"),
            "old-retained-hidden-unloaded", "shared realms {shared}");
    }
}

#[test]
fn parent_reads_a_retained_node_during_the_childs_unload() {
    for shared in [true, false] {
        let mut engine = engine();
        engine.shared_frame_agents = shared;
        let mut page = load(&mut engine, r#"<!doctype html>
            <iframe srcdoc="<p id=subject>old</p>
                <script>
                addEventListener('unload', () => {
                    document.getElementById('subject').textContent = 'updated';
                    parent.inspectRetained();
                });
                </script>"></iframe>"#);
        eval(&engine, &mut page, r#"
            const frame = document.querySelector('iframe');
            const old = frame.contentDocument, subject = old.getElementById('subject');
            let during;
            window.inspectRetained = () => { during = subject.textContent; };
            frame.remove();
        "#);
        settle(&engine, &mut page);
        assert_eq!(eval(&engine, &mut page, "[during, subject.textContent].join('|')"),
            "updated|updated", "shared realms {shared}");
    }
}

#[test]
fn nested_removal_during_pagehide_keeps_the_inner_document() {
    for shared in [false, true] {
        let mut engine = engine();
        engine.shared_frame_agents = shared;
        let inner = r#"<p id=subject>before</p><script>
            addEventListener('unload', () => document.getElementById('subject').textContent += '-after');
        </script>"#;
        let outer = format!(r#"<iframe srcdoc="{}"></iframe><script>
            addEventListener('pagehide', () => document.querySelector('iframe').remove());
        </script>"#, escape_attr(inner));
        let mut page = load(&mut engine, &format!(r#"<iframe srcdoc="{}"></iframe>"#, escape_attr(&outer)));
        let retained = eval(&engine, &mut page, r#"
            const frame = document.querySelector('iframe');
            const inner = frame.contentDocument.querySelector('iframe').contentDocument;
            const subject = inner.getElementById('subject');
            frame.remove();
            subject.textContent += '-during';
            subject.textContent
        "#);
        assert_eq!(retained, "before-during", "shared realms {shared}");
        settle(&engine, &mut page);
        assert_eq!(eval(&engine, &mut page, "subject.textContent"),
            "before-during-after", "shared realms {shared}");
    }
}

#[test]
fn geometry_tracks_the_transformed_frame_content_origin_in_both_directions() {
    let mut e = engine();
    let mut page = load(&mut e, r#"
        <iframe id=f style="position:absolute;left:23px;top:31px;width:160px;height:80px;
            border:2px solid;padding:3px;transform:scale(2);transform-origin:0 0"
            srcdoc="<div id=s style='position:absolute;left:11px;top:13px;width:20px;height:8px'></div>"></iframe>"#);
    let read = eval(&e, &mut page, r#"(() => {
        const f=document.getElementById('f'), s=f.contentDocument.getElementById('s');
        const p=document.convertPointFromNode({x:1,y:2}, s);
        const b=s.convertPointFromNode(p, document);
        const q=s.getBoxQuads({relativeTo:document})[0];
        f.style.left='53px';
        const moved=s.getBoxQuads({relativeTo:document})[0];
        return [p.x,p.y,b.x,b.y,q.p1.x,q.p1.y,q.p3.x,q.p3.y,moved.p1.x].join();
    })()"#);
    // (23,31) + 2 * ((2,2) border + (3,3) padding + (11,13) offset).
    assert_eq!(read, "57,71,1,2,55,67,95,83,85");
}

#[test]
fn geometry_rejects_an_opaque_intermediate_document_even_with_same_origin_endpoints() {
    use rabbithole_engine::scripting::EngineEnv;
    use rabbithole_script::geometry::{Area, Error, Node};
    use rabbithole_script::HostEnv;

    let mut e = engine();
    let nested = r#"<iframe srcdoc="<div id=leaf style='width:20px;height:10px'></div>"></iframe>"#;
    let mut page = load(&mut e, &format!(r#"<iframe srcdoc="{}"></iframe>"#, escape_attr(nested)));
    let middle = child(&mut page, 0);
    let inner = child(middle, 0);
    let from = Node { id: inner.doc.element_by_id("leaf").unwrap(), frame: Some(inner.frame_id), area: Area::Border, pseudo: None };
    let to = Node { id: rabbithole_dom::Document::ROOT, frame: None, area: Area::Border, pseudo: None };
    let mut env = EngineEnv { engine: &e, page: &mut page };
    let point = [[0.0, 0.0]];
    assert_eq!(env.geometry(from, Some(to), Some(&point)).unwrap().len(), 1);
    // Keep the frame tree, handles and two accessible endpoint documents.
    // Isolate only the origin check on the intermediate owner.
    child(env.page, 0).frame_origin = Some("null#middle".into());
    assert!(matches!(env.geometry(from, Some(to), Some(&point)), Err(Error::CrossOrigin)));
    assert!(matches!(env.geometry(to, Some(from), None), Err(Error::CrossOrigin)));
}

#[test]
fn auxiliary_document_insertion_records_the_fragment_neighbors() {
    let mut e = engine();
    let mut page = load(&mut e, "<!doctype html><body>");
    let result = eval(&e, &mut page, r#"(() => {
        const d = document.implementation.createHTMLDocument('');
        const p = d.createElement('p');
        d.body.appendChild(p);
        p.append('a', 'd');
        const left = p.firstChild, right = p.lastChild;
        const fragment = d.createDocumentFragment();
        fragment.append('b', 'c');
        const observer = new MutationObserver(() => {});
        observer.observe(d, {subtree:true, childList:true});
        p.insertBefore(fragment, right);
        const records = observer.takeRecords();
        const r = records[0];
        return [records.length, r.target === p, r.previousSibling === left, r.nextSibling === right,
                r.addedNodes.length, r.addedNodes[0].ownerDocument === d, p.textContent].join('/');
    })()"#);
    assert_eq!(result, "1/true/true/true/2/true/abcd");
}

#[test]
fn adopting_an_observed_frame_node_into_an_auxiliary_document_preserves_the_frame() {
    let mut e = engine();
    let mut page = load(&mut e, r#"<iframe id=f srcdoc="<!doctype html><body><p>old</p><script>window.marker=42</script>"></iframe>"#);
    let result = eval(&e, &mut page, r#"(() => {
        const frame = document.getElementById('f'), w = frame.contentWindow, d = frame.contentDocument;
        const p = d.querySelector('p');
        const other = d.implementation.createHTMLDocument('');
        const text = other.createTextNode('abcdefgh');
        other.body.appendChild(text);
        const range = other.createRange();
        range.setStart(text, 2);
        range.setEnd(text, 6);
        const fragment = range.extractContents();
        p.removeChild(p.firstChild);
        const observer = new w.MutationObserver(() => {});
        observer.observe(d, {childList:true, subtree:true});
        p.remove();
        range.insertNode(p);
        p.appendChild(fragment);
        const records = observer.takeRecords();
        return [p.ownerDocument === other, other.body.innerHTML, records.length,
                records[1].target === p, records[1].addedNodes[0] === p.firstChild,
                frame.contentDocument === d, frame.contentWindow === w, w.marker].join('/');
    })()"#);
    assert_eq!(result, "true/ab<p>cdef</p>gh/2/true/true/true/true/42");
}

#[test]
fn shared_adopted_tree_reads_use_the_current_document_after_retirement() {
    let mut engine = engine();
    engine.shared_frame_agents = true;
    let mut page = load(&mut engine, "<body></body>");
    let out = eval(&engine, &mut page, r#"
        (() => {
            const frame = document.createElement('iframe');
            document.body.appendChild(frame);
            const doc = frame.contentDocument;
            const subtree = doc.createElement('section');
            const left = doc.createElement('b'), right = doc.createElement('i');
            const text = doc.createTextNode('current');
            subtree.append(left, text, right);
            subtree.setAttribute('title','original');
            document.body.appendChild(subtree);
            frame.remove();
            const p = document.createElement('p');
            subtree.append(p);
            return [
                subtree.nodeType, text.nodeType, subtree.nodeName, subtree.localName, right.tagName,
                subtree.firstElementChild === left, subtree.lastElementChild === p,
                left.nextElementSibling === right, right.previousElementSibling === left,
                subtree.firstChild === left, subtree.lastChild === p,
                left.nextSibling === text, right.previousSibling === text,
                subtree.childElementCount, subtree.children.length, subtree.childNodes.length,
                subtree.hasChildNodes(), subtree.textContent, text.nodeValue,
                subtree.hasAttribute('title'), subtree.getAttribute('title'), subtree.getRootNode() === document
            ].join('|');
        })()
    "#);
    assert_eq!(out, "1|3|SECTION|section|I|true|true|true|true|true|true|true|true|3|3|4|true|current|current|true|original|true");
}

#[test]
fn rejection_target_matches_the_rejecting_global_across_frame_removal() {
    let mut e = engine();
    let mut page = load(&mut e, "<!doctype html><iframe id=f></iframe>");
    eval(&e, &mut page, r#"
        window.rejections = [];
        const record = (win, name) => {
          for (const type of ['unhandledrejection', 'rejectionhandled']) {
            win.addEventListener(type, ev => {
              ev.preventDefault();
              rejections.push([name, ev.target === win, ev.reason, type].join(':'));
            });
          }
        };
        record(window, 'top');
        const child = f.contentWindow;
        record(child, 'child');
        window.caughtLater = child.Promise.reject('one');
        Promise.reject('two');
        0
    "#);
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "rejections.join(',')"),
        "child:true:one:unhandledrejection,top:true:two:unhandledrejection");
    eval(&e, &mut page, "rejections.length = 0; caughtLater.catch(() => {}); 0");
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "rejections.join(',')"), "child:true:one:rejectionhandled");
    eval(&e, &mut page, r#"
        rejections.length = 0;
        const other = child.Promise;
        f.remove();
        other.reject('detached');
        Promise.reject('active');
        0
    "#);
    settle(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "rejections.join(',')"), "top:true:active:unhandledrejection");
}

#[test]
fn inline_style_held_before_adoption_keeps_its_identity_and_mutates_the_current_owner() {
    for shared in [false, true] {
        let mut e = engine();
        e.shared_frame_agents = shared;
        let mut page = load(&mut e, "<body><section><i style='width:15px'></i></section>");
        let out = eval(&e, &mut page, r#"(() => {
            const parent = document.querySelector('section'), b = parent.firstChild;
            const declaration = b.style;
            const other = document.implementation.createHTMLDocument('');
            other.body.appendChild(parent);
            b.setAttribute('style', 'width: 25px;');
            const during = declaration.width;
            declaration.height = '35px';
            const wrote = b.getAttribute('style').includes('height: 35px');
            document.body.appendChild(parent);
            b.style.setProperty('width', '45px');
            return [during, wrote, declaration === b.style, declaration.width, declaration.height,
                getComputedStyle(b).width, b.ownerDocument === document].join('/');
        })()"#);
        assert_eq!(out, "25px/true/true/45px/35px/45px/true", "shared={shared}");
    }
}

#[test]
fn shared_inline_style_follows_the_adopted_element_across_frame_retirement() {
    let mut e = engine();
    e.shared_frame_agents = true;
    let mut page = load(&mut e, "<body></body>");
    let out = eval(&e, &mut page, r#"(() => {
        const f = document.createElement('iframe');
        document.body.appendChild(f);
        const win = f.contentWindow;
        win.eval("var el=document.createElement('b'), held=el.style; el.style.width='10px'; document.body.appendChild(el)");
        const b = win.el, declaration = win.held, lazy = win.document.createElement('i');
        document.body.appendChild(document.adoptNode(b));
        document.body.appendChild(document.adoptNode(lazy));
        const active = win.document.createElement('span');
        document.body.appendChild(document.adoptNode(active));
        const life = active.style;
        life.width = '13px';
        b.setAttribute('style', 'width: 20px;');
        const read = win.eval("held.width");
        win.eval("held.height='30px'");
        const wrote = b.getAttribute('style').includes('height: 30px');
        declaration.setProperty('width', '40px');
        const readAgain = win.eval("el.style.width");
        f.remove();
        b.setAttribute('style', 'width: 50px;');
        declaration.height = '60px';
        declaration.setProperty('top', '70px', 'important');
        const text = declaration.cssText, indexed = declaration.item(1) === declaration[1];
        lazy.style = 'width: 80px';
        lazy.style.height = '90px';
        return [declaration === b.style, read, wrote, readAgain, declaration.width,
            declaration.getPropertyValue('height'), b.getAttribute('style').includes('height: 60px'),
            declaration.length, indexed, '2' in declaration, declaration.getPropertyPriority('top'),
            text.includes('top: 70px !important'), declaration.removeProperty('top'),
            lazy.style.width, lazy.style.height, life.width, life === active.style].join('/');
    })()"#);
    assert_eq!(out, "true/20px/true/40px/50px/60px/true/3/true/true/important/true/70px/80px/90px/13px/true");
}

#[test]
fn inline_style_and_attributes_follow_readoption_after_the_frame_is_reused() {
    let mut e = engine();
    e.shared_frame_agents = true;
    let mut page = load(&mut e, "<body></body>");
    let out = eval(&e, &mut page, r#"(() => {
        const f = document.createElement('iframe');
        document.body.appendChild(f);
        const first = f.contentDocument, b = first.createElement('b'), style = b.style;
        first.body.appendChild(b);
        document.body.appendChild(b);
        f.remove();
        document.body.appendChild(f);
        const next = f.contentDocument, control = next.createElement('b');
        next.body.appendChild(control);
        control.style.width = '13px';
        b.id = 'moved';
        b.className = 'primary';
        b.setAttribute('data-a', 'a');
        b.setAttributeNS('urn:example', 'x:test', 'b');
        b.toggleAttribute('data-enabled');
        const read = b.getAttribute('data-a') + b.getAttributeNS('urn:example','test');
        const enabled = b.toggleAttribute('data-enabled');
        b.removeAttribute('data-a');
        b.removeAttributeNS('urn:example','test');
        const absent = !b.hasAttribute('data-a') && !b.hasAttributeNS('urn:example','test');
        next.body.appendChild(next.adoptNode(b));
        style.cssText = 'width: 25px;';
        const there = b.ownerDocument === next && b.getAttribute('style').includes('25px');
        document.body.appendChild(document.adoptNode(b));
        f.remove();
        b.style.setProperty('height', '40px');
        return [next !== first, b.id, b.className, read, enabled, absent, there,
            style === b.style, style.width, style.height, control.style.width,
            b.ownerDocument === document].join('/');
    })()"#);
    assert_eq!(out, "true/moved/primary/ab/false/true/true/true/25px/40px/13px/true");
}

#[test]
fn retained_inline_style_keeps_the_adopted_document_across_collection() {
    let mut e = engine();
    e.shared_frame_agents = true;
    let mut page = load(&mut e, "<body><iframe id=f></iframe></body>");
    let out = eval(&e, &mut page, r#"
        const frame = document.getElementById('f');
        const retained = (() => {
            const b = document.createElement('b');
            b.__style = 'expando';
            const style = b.style;
            style.width = '27px';
            frame.contentDocument.body.appendChild(b);
            frame.remove();
            document.body.appendChild(frame);
            const fresh = frame.contentDocument.createElement('b');
            fresh.style.width = '43px';
            frame.contentDocument.body.appendChild(fresh);
            return style;
        })();
        retained.width
    "#);
    assert_eq!(out, "27px");
    page.script.host.as_mut().unwrap().gc();
    assert_eq!(eval(&e, &mut page, r#"
        retained.setProperty('height', '57px');
        const fresh = frame.contentDocument.body.firstChild;
        [retained.width, retained.height, fresh.style.width, fresh.style.height,
         Reflect.ownKeys(retained).includes('height')].join('/')
    "#), "27px/57px/43px//true");
}

#[test]
fn typed_percentage_units_follow_the_element_after_its_frame_retires() {
    let mut e = engine();
    e.shared_frame_agents = true;
    let mut page = load(&mut e, "<body><iframe id=f></iframe></body>");
    let out = eval(&e, &mut page, r#"(() => {
        const f = document.getElementById('f'), w = f.contentWindow;
        w.eval("var b=document.createElement('i'), map=b.attributeStyleMap, value=CSS.percent(75); map.set('opacity',CSS.percent(25))");
        const b = w.b, map = w.map, value = w.value;
        document.body.appendChild(b);
        const first = b.style.opacity;
        w.eval("map.set('fill-opacity',CSS.percent(50))");
        const second = b.style.fillOpacity;
        f.remove();
        map.set('opacity', value);
        const after = b.style.opacity;
        b.style.fillOpacity = '10%';
        return [first, second, after, b.attributeStyleMap === map, map.get('fill-opacity').unit,
            b.style.fillOpacity, b.getAttribute('style').includes('75%')].join('/');
    })()"#);
    assert_eq!(out, "25%/50%/75%/true/number/0.1/true");
}

#[test]
fn typed_paint_order_follows_adoption_and_frame_retirement() {
    let mut e = engine();
    e.shared_frame_agents = true;
    let mut page = load(&mut e, "<body><iframe id=f></iframe></body>");
    let out = eval(&e, &mut page, r#"(() => {
        const f=document.getElementById('f'), w=f.contentWindow, key='paint-order';
        w.eval("var b=document.createElement('i'), m=b.attributeStyleMap, k=new CSSKeywordValue('stroke'); m.set('paint-order',k)");
        const b=w.b, m=w.m, k=w.k;
        document.body.appendChild(b);
        const type=()=>m.get(key).constructor.name;
        const before=type();
        w.eval("b.style.paintOrder='fill stroke'");
        const after=type();
        f.remove();
        m.set(key,k);
        return [before,after,type(),b.attributeStyleMap===m,b.style.paintOrder].join('/');
    })()"#);
    assert_eq!(out, "CSSKeywordValue/CSSStyleValue/CSSKeywordValue/true/stroke");
}

#[test]
fn setting_the_same_frame_src_again_loads_it_again() {
    let mut engine = engine();
    let mut page = load(&mut engine, "<!doctype html><iframe></iframe>");
    eval(&engine, &mut page, "window.loads = 0; const frame = document.querySelector('iframe'); frame.onload = () => window.loads++; frame.src = 'data:text/html,a'");
    settle(&engine, &mut page);
    assert_eq!(eval(&engine, &mut page, "window.loads"), "1");
    eval(&engine, &mut page, "frame.src = frame.src");
    settle(&engine, &mut page);
    assert_eq!(eval(&engine, &mut page, "window.loads"), "2");
}

#[test]
fn overscroll_behavior_on_a_frame_root_keeps_the_scroll_inside() {
    let mut engine = engine();
    let mut page = load(&mut engine, r#"<!doctype html><style>body { margin: 0 } iframe { display: block; border: 0; width: 200px; height: 100px }</style>
        <iframe srcdoc="<style>:root { overscroll-behavior-y: contain }</style>"></iframe>"#);
    use rabbithole_engine::{ScrollInput::Wheel, ScrollStep::{Free, Kept}};
    assert_eq!(engine.user_scroll_step(&mut page, (50.0, 50.0), 0.0, -10.0, Wheel), Kept);
    assert_eq!(engine.user_scroll_step(&mut page, (50.0, 50.0), -10.0, 0.0, Wheel), Free);
    assert_eq!(engine.user_scroll_step(&mut page, (50.0, 300.0), 0.0, -10.0, Wheel), Free);
}

#[test]
fn a_pull_reaches_the_page_only_where_nothing_above_can_scroll() {
    let mut engine = engine();
    let mut page = load(&mut engine, r#"<!doctype html><style>
        body { margin: 0; height: 3000px } div, iframe { display: block; border: 0; width: 200px; height: 100px }
        div { overflow: auto } p { margin: 0; height: 500px } #kept { overscroll-behavior-y: contain }</style>
        <div id=outer><div id=inner style="width: 150px; height: 300px"><p></p></div></div><div id=kept><p></p></div>
        <iframe srcdoc="<style>body { margin: 0; height: 900px }</style>"></iframe>
        <iframe srcdoc="<style>body { overscroll-behavior: none }</style>"></iframe>"#);
    settle(&engine, &mut page);
    let reaches = |page: &rabbithole_engine::Page, y: f32| engine.pull_reaches_page(page, (50.0, y));
    assert!(reaches(&page, 50.0), "both scrollers at their top");
    assert!(!reaches(&page, 150.0), "contain");
    assert!(reaches(&page, 250.0), "a frame at its top");
    assert!(!reaches(&page, 350.0), "a frame that keeps it");
    assert!(reaches(&page, 500.0), "the page alone");
    eval(&engine, &mut page, "outer.scrollTop = 20");
    settle(&engine, &mut page);
    assert!(!reaches(&page, 50.0), "the outer scroller has something above");
    eval(&engine, &mut page, "outer.scrollTop = 0; inner.scrollTop = 20");
    settle(&engine, &mut page);
    assert!(!reaches(&page, 50.0), "and so has the inner one");
    eval(&engine, &mut page, "frames[0].scrollTo(0, 40)");
    settle(&engine, &mut page);
    assert!(!reaches(&page, 250.0), "a scrolled frame");
    eval(&engine, &mut page, "document.body.style.overscrollBehaviorY = 'contain'");
    settle(&engine, &mut page);
    assert!(!reaches(&page, 500.0), "the page keeps it");
}
