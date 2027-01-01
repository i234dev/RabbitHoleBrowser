//! Tests with a mock environment (no network, no layout engine).

use crate::*;
use rabbithole_dom::{Document, NodeId};
use rabbithole_gfx::Rect;
use rabbithole_net::{Request, Response, Url};
use rabbithole_style::ComputedStyle;
use std::collections::HashMap;
use std::rc::Rc;

/// A test's turn at the permission decisions, which the whole process shares:
/// every test that makes a decision, or reads one that another test makes,
/// holds it. Dropping it takes its decisions back, also when the test fails.
pub(crate) struct PermissionTurn {
    decided: Vec<&'static str>,
    _turn: std::sync::MutexGuard<'static, ()>,
}

pub(crate) fn permission_turn() -> PermissionTurn {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    PermissionTurn { decided: Vec::new(), _turn: TURN.lock().unwrap_or_else(|e| e.into_inner()) }
}

impl PermissionTurn {
    pub(crate) fn decide(&mut self, name: &'static str, state: &str) {
        crate::set_permission_override(name, state);
        self.decided.push(name);
    }
}

impl Drop for PermissionTurn {
    fn drop(&mut self) {
        for name in &self.decided {
            crate::set_permission_override(name, "");
        }
    }
}

pub(crate) struct MockEnv {
    pub(crate) doc: Document,
    pub(crate) url: Url,
    pub(crate) dirty: u32,
    pub(crate) manual_scroll: bool,
    pub(crate) logs: Vec<(String, String)>,
    pub(crate) fetches: HashMap<String, (u16, String, String)>,
    /// Opt in to manual completion of background requests in module tests.
    pub(crate) background_requests: Option<Vec<(Request, std::sync::mpsc::Sender<Result<Response, String>>)>>,
    pub(crate) navigations: Vec<(String, bool)>,
    pub(crate) storage: HashMap<(bool, String), String>,
    pub(crate) rects: HashMap<NodeId, Rect>,
    pub(crate) scroll: (f32, f32),
    pub(crate) cookies: String,
    pub(crate) title: Option<String>,
    pub(crate) submitted: Vec<(NodeId, Option<NodeId>)>,
    pub(crate) focused: Option<NodeId>,
    pub(crate) now: f64,
    pub(crate) opened: Vec<String>,
    random_requests: Vec<usize>,
    random_failure: bool,
    /// Who the environment's requests are for, and who a socket was last
    /// opened for.
    pub(crate) client: Option<rabbithole_net::Initiator>,
    pub(crate) opened_for: Option<rabbithole_net::Initiator>,
    /// Real network client for WebSocket / EventSource tests.
    pub(crate) net: Option<rabbithole_net::Fetcher>,
    /// A realm without a fetcher, like a removed frame's.
    pub(crate) no_media_fetcher: bool,
    pub(crate) service_worker_registry: Option<ServiceWorkerRegistry>,
    /// Video pictures the page took from players.
    pub(crate) video_images: u32,
    /// Touch targets of the play buttons of blocked videos (viewport coordinates).
    pub(crate) button_hits: Vec<(NodeId, Rect)>,
    /// The page was not painted since they were asked for.
    pub(crate) buttons_not_drawn: bool,
    /// Layout viewport, device pixel ratio and display size the page sees.
    pub(crate) viewport: (f32, f32),
    pub(crate) dpr: f32,
    pub(crate) screen: Option<(f32, f32)>,
    /// Canvas bitmaps the page handed over (`set_canvas_image`).
    pub(crate) canvas_images: u32,
    /// The pixels of the last one.
    pub(crate) canvas_image: Option<Vec<u8>>,
    /// Take canvas surfaces like the engine does (`set_canvas_surface`), and
    /// read their pixels later.
    pub(crate) takes_canvas_surfaces: bool,
    /// The surfaces taken: (canvas element, surface).
    pub(crate) canvas_surfaces: Vec<(NodeId, u32)>,
}

impl MockEnv {
    pub(crate) fn new(html: &str) -> MockEnv {
        MockEnv {
            manual_scroll: false,
            doc: rabbithole_html::parse(html),
            url: Url::parse_absolute("https://example.test/dir/page.html?q=1#frag").unwrap(),
            dirty: 0,
            logs: Vec::new(),
            fetches: HashMap::new(),
            background_requests: None,
            navigations: Vec::new(),
            storage: HashMap::new(),
            rects: HashMap::new(),
            scroll: (0.0, 0.0),
            cookies: String::new(),
            title: None,
            submitted: Vec::new(),
            focused: None,
            now: 1000.0,
            opened: Vec::new(),
            random_requests: Vec::new(),
            random_failure: false,
            client: None,
            opened_for: None,
            net: None,
            no_media_fetcher: false,
            service_worker_registry: None,
            video_images: 0,
            button_hits: Vec::new(),
            buttons_not_drawn: false,
            viewport: (1000.0, 800.0),
            dpr: 1.0,
            screen: None,
            canvas_images: 0,
            canvas_image: None,
            takes_canvas_surfaces: false,
            canvas_surfaces: Vec::new(),
        }
    }

    pub(crate) fn errors(&self) -> Vec<String> {
        self.logs.iter().filter(|(l, _)| l == "error").map(|(_, m)| m.clone()).collect()
    }

}

impl HostEnv for MockEnv {
    fn set_canvas_image(&mut self, _node: NodeId, _width: u32, _height: u32, rgba: Option<Vec<u8>>) {
        self.canvas_images += 1;
        self.canvas_image = rgba;
    }
    fn set_canvas_surface(&mut self, node: NodeId, surface: u32, _width: u32, _height: u32) -> bool {
        if self.takes_canvas_surfaces {
            self.canvas_surfaces.retain(|c| c.0 != node);
            self.canvas_surfaces.push((node, surface));
        }
        self.takes_canvas_surfaces
    }
    /// Near when the node's rect touches the viewport widened by a viewport
    /// height (a node without a rect: unknown, near).
    fn canvas_near_viewport(&mut self, node: NodeId) -> bool {
        let Some(r) = self.rects.get(&node) else { return true };
        let (top, bottom) = (self.scroll.1 - self.viewport.1, self.scroll.1 + 2.0 * self.viewport.1);
        r.y + r.h >= top && r.y <= bottom
    }
    /// Every `<link>` of the mock document has a loaded, readable sheet.
    fn linked_sheet(&mut self, _frame: Option<u64>, node: NodeId) -> crate::LinkedSheet {
        if self.doc.is_element(node, "link") { crate::LinkedSheet::Text("".into()) } else { crate::LinkedSheet::NotLoaded }
    }
    fn video_button_drawn(&mut self, _node: NodeId) -> bool {
        !self.buttons_not_drawn
    }
    fn video_button_hit(&mut self, node: NodeId, x: f32, y: f32) -> bool {
        self.button_hits.iter().any(|(n, r)| *n == node && x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h)
    }
    fn set_video_image(&mut self, _node: NodeId, _width: u32, _height: u32, _rgba: Vec<u8>, _reader: crate::VideoReader) {
        self.video_images += 1;
    }
    fn service_worker_registry(&self) -> Option<ServiceWorkerRegistry> {
        self.service_worker_registry.clone()
    }
    fn doc(&mut self) -> &mut Document {
        &mut self.doc
    }
    fn media_fetcher(&mut self) -> Option<rabbithole_net::Fetcher> {
        (!self.no_media_fetcher).then(|| self.net.clone().unwrap_or_else(rabbithole_net::Fetcher::isolated))
    }
    fn client(&mut self) -> rabbithole_net::Initiator {
        self.client.clone().unwrap_or_else(|| rabbithole_net::Initiator::of(&self.url))
    }
    fn open_websocket(&mut self, url: Url, protocols: Vec<String>) -> Option<Result<rabbithole_net::WebSocket, String>> {
        let client = self.client();
        self.open_websocket_for(url, protocols, &client)
    }
    fn open_websocket_for(&mut self, url: Url, protocols: Vec<String>, client: &rabbithole_net::Initiator) -> Option<Result<rabbithole_net::WebSocket, String>> {
        self.opened_for = Some(client.clone());
        let f = self.net.as_ref()?;
        Some(rabbithole_net::WebSocket::connect(f, &url, &protocols, client, None))
    }
    fn open_event_source(&mut self, url: Url, with_credentials: bool) -> Option<Result<rabbithole_net::EventSource, String>> {
        let client = self.client();
        self.open_event_source_for(url, with_credentials, &client)
    }
    fn open_event_source_for(&mut self, url: Url, with_credentials: bool, client: &rabbithole_net::Initiator) -> Option<Result<rabbithole_net::EventSource, String>> {
        self.opened_for = Some(client.clone());
        let f = self.net.as_ref()?;
        Some(rabbithole_net::EventSource::connect(f, &url, with_credentials, Some(&self.url), client, None))
    }
    fn document_url(&self) -> Url {
        self.url.clone()
    }
    fn base_url(&self) -> Url {
        self.url.clone()
    }
    fn mark_dom_dirty(&mut self) {
        self.dirty += 1;
    }
    fn ensure_layout(&mut self) {}
    fn node_rect(&mut self, node: NodeId) -> Option<Rect> {
        // Scripts can move a box through `data-test-rect="x y w h"`.
        if let Some(v) = self.doc.element(node).and_then(|e| e.attr("data-test-rect")) {
            let n: Vec<f32> = v.split_ascii_whitespace().filter_map(|p| p.parse().ok()).collect();
            if let [x, y, w, h] = n[..] {
                return Some(Rect::new(x, y, w, h));
            }
        }
        self.rects.get(&node).copied()
    }
    fn computed_style(&mut self, _node: NodeId) -> Option<Rc<ComputedStyle>> {
        let mut s = ComputedStyle::initial();
        s.display = rabbithole_style::Display::Block;
        s.color = rabbithole_gfx::Color::rgb(255, 0, 0);
        Some(Rc::new(s))
    }
    fn viewport(&self) -> (f32, f32) {
        self.viewport
    }
    fn device_pixel_ratio(&self) -> f32 {
        self.dpr
    }
    fn screen_size(&self) -> Option<(f32, f32)> {
        self.screen
    }
    fn manual_scroll_restoration(&self) -> bool {
        self.manual_scroll
    }
    fn set_manual_scroll_restoration(&mut self, manual: bool) {
        self.manual_scroll = manual;
    }
    fn scroll(&self) -> (f32, f32) {
        self.scroll
    }
    fn set_scroll(&mut self, x: f32, y: f32) {
        self.scroll = (x, y);
    }
    fn fetch(&mut self, req: Request) -> Result<Response, String> {
        let key = req.url.to_string();
        match self.fetches.get(&key) {
            Some((status, ct, body)) => Ok(Response {
                from: None,
                url: req.url.clone(),
                opaque: false,
                status: *status,
                content_type: ct.clone(),
                charset: Some("utf-8".into()),
                body: body.clone().into_bytes(),
                headers: vec![("content-type".into(), ct.clone()), ("x-test".into(), "yes".into())],
                status_text: None,
            }),
            None => Err(format!("no mock for {key}")),
        }
    }
    fn fetch_background(&mut self, req: Request) -> Option<std::sync::mpsc::Receiver<Result<Response, String>>> {
        let pending = self.background_requests.as_mut()?;
        let (tx, rx) = std::sync::mpsc::channel();
        pending.push((req, tx));
        Some(rx)
    }
    fn fetch_background_stream(&mut self, req: Request) -> Option<std::sync::mpsc::Receiver<Result<rabbithole_net::fetch::ApiStreamResponse, rabbithole_net::fetch::FetchError>>> {
        Some(self.net.as_ref()?.fetch_api_stream_async(req))
    }
    fn navigate(&mut self, url: Url, replace: bool) {
        self.navigations.push((url.to_string(), replace));
    }
    fn cookies(&mut self, _url: &Url) -> String {
        self.cookies.clone()
    }
    fn set_cookie(&mut self, _url: &Url, value: &str) {
        self.cookies = value.split(';').next().unwrap_or("").to_string();
    }
    fn storage_get(&mut self, local: bool, key: &str) -> Option<String> {
        self.storage.get(&(local, key.to_string())).cloned()
    }
    fn storage_set(&mut self, local: bool, key: &str, value: Option<&str>) {
        match value {
            Some(v) => {
                self.storage.insert((local, key.to_string()), v.to_string());
            }
            None => {
                self.storage.remove(&(local, key.to_string()));
            }
        }
    }
    fn storage_keys(&mut self, local: bool) -> Vec<String> {
        let mut k: Vec<String> = self.storage.keys().filter(|(l, _)| *l == local).map(|(_, k)| k.clone()).collect();
        k.sort();
        k
    }
    fn log(&mut self, level: &str, msg: &str) {
        self.logs.push((level.to_string(), msg.to_string()));
    }
    fn alert(&mut self, msg: &str) {
        self.logs.push(("alert".into(), msg.to_string()));
    }
    fn confirm(&mut self, _msg: &str) -> bool {
        true
    }
    fn prompt(&mut self, _msg: &str, default: &str) -> Option<String> {
        Some(default.to_string())
    }
    fn user_agent(&self) -> String {
        "RabbitHole/test".into()
    }
    fn title_changed(&mut self, title: &str) {
        self.title = Some(title.to_string());
    }
    fn now_ms(&self) -> f64 {
        self.now
    }
    fn random_bytes(&mut self, buf: &mut [u8]) -> std::io::Result<()> {
        self.random_requests.push(buf.len());
        if self.random_failure {
            if let Some(first) = buf.first_mut() {
                *first = 255;
            }
            return Err(std::io::Error::other("mock entropy source failure"));
        }
        for (i, b) in buf.iter_mut().enumerate() {
            *b = (i * 37 + 11) as u8;
        }
        Ok(())
    }
    fn open_window(&mut self, url: Url, _: bool) {
        self.opened.push(url.to_string());
    }
    fn focus_node(&mut self, node: Option<NodeId>) {
        self.focused = node;
    }
    fn submit_form(&mut self, form: NodeId, submitter: Option<NodeId>) {
        self.submitted.push((form, submitter));
    }
}

pub(crate) fn setup(html: &str) -> (MockEnv, ScriptHost) {
    let mut env = MockEnv::new(html);
    let host = ScriptHost::new(&mut env);
    #[cfg(unix)]
    if std::env::var_os("RH_TEST_WEBGL_GPU").is_some() {
        crate::tests_webgl_gpu::connect(&crate::tests_webgl_gpu::gpu(Default::default()).0);
    }
    (env, host)
}

/// Run a script and return the console.log lines it produced.
pub(crate) fn run(env: &mut MockEnv, host: &mut ScriptHost, src: &str) -> Vec<String> {
    let before = env.logs.len();
    let r = host.run_script(env, src, "test.js", false);
    if let Err(e) = &r {
        panic!("script error: {e}\nlogs: {:?}", env.logs);
    }
    host.run_jobs(env);
    env.logs[before..].iter().filter(|(l, _)| l == "log").map(|(_, m)| m.clone()).collect()
}

pub(crate) fn find(env: &MockEnv, tag: &str) -> NodeId {
    env.doc.find_element(tag).unwrap()
}

#[test]
fn webcrypto_random_get_random_values_uses_native_view_and_quota() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const bytes = new Uint8Array(24).fill(77);
        const view = new BigUint64Array(bytes.buffer, 8, 1);
        for (const prop of ['length', 'byteLength', 'byteOffset', 'buffer', Symbol.toStringTag]) {
          Object.defineProperty(view, prop, { get() { throw new Error('unexpected property lookup'); } });
        }
        console.log(crypto.getRandomValues(view) === view, bytes.join(','));

        const empty = new Uint32Array(0);
        console.log(crypto.getRandomValues(empty) === empty);

        const limit = new BigInt64Array(8192);
        const limitBytes = new Uint8Array(limit.buffer);
        console.log(crypto.getRandomValues(limit) === limit, limitBytes[0], limitBytes[65535]);

        const over = new BigUint64Array(8193);
        Object.defineProperty(over, 'byteLength', { value: 0 });
        try { crypto.getRandomValues(over); } catch (e) {
          console.log(e.name, e instanceof QuotaExceededError, over[0] === 0n);
        }

        const float = new Float32Array(2);
        Object.defineProperty(float, Symbol.toStringTag, { value: 'Uint32Array' });
        const detached = new Uint8Array(4);
        detached.buffer.transfer();
        const immutable = new Uint8Array(new ArrayBuffer(4).transferToImmutable());
        const shared = new Uint8Array(new SharedArrayBuffer(4));
        for (const arg of [float, new DataView(new ArrayBuffer(4)), {}, detached, immutable, shared]) {
          try { crypto.getRandomValues(arg); } catch (e) { console.log(e.name); }
        }
        console.log(immutable.join(','), shared.join(','));
    "#);
    assert_eq!(out, [
        "true 77,77,77,77,77,77,77,77,11,48,85,122,159,196,233,14,77,77,77,77,77,77,77,77",
        "true",
        "true 11 230",
        "QuotaExceededError true true",
        "TypeMismatchError", "TypeMismatchError", "TypeError", "TypeError", "TypeError", "TypeError",
        "0,0,0,0 0,0,0,0",
    ]);
    assert_eq!(env.random_requests, [8, 65_536]);
}

#[test]
fn webcrypto_random_failure_leaves_typed_arrays_and_blob_store_unchanged() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        console.log(crypto.randomUUID());
        console.log(URL.createObjectURL(new Blob(['kept'], { type: 'text/plain' })));
    "#);
    assert_eq!(out, [
        "0b30557a-9fc4-490e-b358-7da2c7ec1136",
        "blob:https://example.test/0b30557a-9fc4-490e-b358-7da2c7ec1136",
    ]);
    let urls_before_failure = host.state.borrow().blob_urls.clone();
    assert_eq!(urls_before_failure[&out[1]], (b"kept".to_vec(), "text/plain".to_string(), "https://example.test".to_string()));

    env.random_failure = true;
    let out = run(&mut env, &mut host, r#"
        const bytes = new Uint8Array([9, 8, 7, 6, 5, 4]);
        const view = new Uint16Array(bytes.buffer, 2, 1);
        const ops = [
          () => crypto.getRandomValues(view),
          () => crypto.randomUUID(),
          () => URL.createObjectURL(new Blob(['discarded'])),
          () => URL.createObjectURL(new MediaSource()),
        ];
        for (const op of ops) {
          try { op(); } catch (e) { console.log(e.name, e instanceof DOMException); }
        }
        console.log(bytes.join(','));
    "#);
    assert_eq!(out, [
        "OperationError true", "OperationError true", "OperationError true", "OperationError true",
        "9,8,7,6,5,4",
    ]);
    assert_eq!(host.state.borrow().blob_urls, urls_before_failure);
    assert_eq!(env.random_requests, [16, 16, 2, 16, 16, 16]);
}


#[test]
fn window_replaceable_strict_representatives_and_viewport_value() {
    let (mut env, mut host) = setup("<button>go</button>");
    let out = run(&mut env, &mut host, r#"
        'use strict';
        for (const name of ['event', 'innerWidth', 'self', 'performance', 'screen']) {
            const saved = window[name];
            window[name] = saved;
            console.log(name, window[name] === saved);
        }
        window.innerWidth = 500;
        console.log('width', window.innerWidth);
    "#);
    assert_eq!(out, ["event true", "innerWidth true", "self true", "performance true", "screen true", "width 500"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn window_replaceable_all_reported_attributes_and_existing_idl_attributes() {
    let (mut env, mut host) = setup("<p>attributes</p>");
    let out = run(&mut env, &mut host, r#"
        'use strict';
        const target = window;
        const names = ['event', 'innerWidth', 'innerHeight', 'outerWidth', 'outerHeight',
            'scrollX', 'scrollY', 'pageXOffset', 'pageYOffset', 'screenX', 'screenY',
            'screenLeft', 'screenTop', 'origin', 'self', 'performance', 'screen',
            'locationbar', 'menubar', 'personalbar', 'scrollbars', 'statusbar', 'toolbar',
            'external', 'visualViewport', 'clientInformation',
            'devicePixelRatio', 'frames', 'length', 'parent', 'navigation'];
        for (const name of names) {
            const before = Object.getOwnPropertyDescriptor(target, name);
            if (!before || typeof before.get !== 'function' || typeof before.set !== 'function'
                || !before.enumerable || !before.configurable) throw new Error(name + ': accessor');
            const original = target[name];
            target[name] = original;
            const d = Object.getOwnPropertyDescriptor(target, name);
            if (!Object.prototype.hasOwnProperty.call(d, 'value') || d.value !== original
                || !d.writable || !d.enumerable || !d.configurable || 'get' in d || 'set' in d)
                throw new Error(name + ': replacement descriptor');
            const marker = {name};
            target[name] = marker;
            if (target[name] !== marker) throw new Error(name + ': second assignment');
            before.set.call(target, 500);
            if (target[name] !== 500) throw new Error(name + ': saved setter');
            if (before.get.call(target) !== original) throw new Error(name + ': host value changed');
        }
        console.log('replaced', names.length);
    "#);
    assert_eq!(out, ["replaced 31"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}


#[test]
fn window_replaceable_sloppy_assignment_keeps_the_exact_value() {
    let (mut env, mut host) = setup("<p>sloppy</p>");
    let out = run(&mut env, &mut host, r#"
        const marker = {value: 500};
        for (const name of ['event', 'innerWidth', 'self', 'performance', 'screen', 'locationbar', 'navigation']) {
            window[name] = marker;
            if (window[name] !== marker) throw new Error(name + ': sloppy assignment ignored');
        }
        console.log('sloppy', window.innerWidth === marker, window.performance === marker);
    "#);
    assert_eq!(out, ["sloppy true true"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}



#[test]
fn window_replaceable_nullish_setter_receiver_uses_its_realm_global() {
    let (mut env, mut host) = setup("<p>nullish receiver</p>");
    let out = run(&mut env, &mut host, r#"
        'use strict';
        const names = ['event', 'innerWidth', 'screen', 'locationbar', 'visualViewport', 'navigation', 'frames'];
        for (const name of names) {
            const setter = Object.getOwnPropertyDescriptor(window, name).set;
            for (const receiver of [null, undefined]) {
                const marker = {name, receiver};
                setter.call(receiver, marker);
                const d = Object.getOwnPropertyDescriptor(window, name);
                if (window[name] !== marker || d.value !== marker || !d.writable
                    || !d.enumerable || !d.configurable || 'get' in d || 'set' in d)
                    throw new Error(name + ': nullish receiver');
            }
            for (const receiver of [{}, 0, true, 'not a Window']) {
                let rejected = false;
                try { setter.call(receiver, 500); } catch (e) { rejected = e instanceof TypeError; }
                if (!rejected) throw new Error(name + ': invalid receiver accepted');
            }
        }
        console.log('nullish', names.length * 2);
    "#);
    assert_eq!(out, ["nullish 14"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn window_replaceable_setters_use_bootstrap_intrinsics_after_site_monkeypatch() {
    let (mut env, mut host) = setup("<p>intrinsics</p>");
    let out = run(&mut env, &mut host, r#"
        'use strict';
        const define = Object.defineProperty;
        let intercepted = 0;
        const target = window;
        const names = ['event', 'innerWidth', 'self', 'performance', 'screen', 'visualViewport',
            'locationbar', 'menubar', 'personalbar', 'scrollbars', 'statusbar', 'toolbar',
            'external', 'navigation', 'parent', 'frames', 'length'];
        Object.defineProperty = function() { intercepted++; throw new Error('site defineProperty was called'); };
        try {
            for (const name of names) {
                const marker = {name};
                target[name] = marker;
                const d = Object.getOwnPropertyDescriptor(target, name);
                if (target[name] !== marker || d.value !== marker || !d.writable
                    || !d.enumerable || !d.configurable || 'get' in d || 'set' in d)
                    throw new Error(name + ': intrinsic replacement failed');
            }
        } finally { Object.defineProperty = define; }
        console.log('intrinsics', names.length, intercepted);
    "#);
    assert_eq!(out, ["intrinsics 17 0"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn window_replaceable_event_tracks_native_and_nested_dispatch_before_assignment() {
    let (mut env, mut host) = setup("<button>go</button>");
    let out = run(&mut env, &mut host, r#"
        'use strict';
        console.log('initial', window.event === undefined);
        const button = document.querySelector('button');
        const eventOrder = [];
        button.addEventListener('click', function(e) {
            eventOrder.push(window.event === e);
            button.dispatchEvent(new Event('nested'));
            eventOrder.push(window.event === e);
        });
        button.addEventListener('nested', e => eventOrder.push(window.event === e));
    "#);
    assert_eq!(out, ["initial true"]);
    let button = find(&env, "button");
    host.dispatch_event(&mut env, button, "click", EventInit::simple(true, true));
    let out = run(&mut env, &mut host, "console.log(eventOrder.join(','), window.event === undefined, typeof Object.getOwnPropertyDescriptor(window, 'event').set)");
    assert_eq!(out, ["true,true,true true function"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn window_replaceable_event_react_style_restore_and_own_value_survive_dispatch() {
    let (mut env, mut host) = setup("<button>go</button>");
    let out = run(&mut env, &mut host, r#"
        'use strict';
        const button = document.querySelector('button');
        const getter = Object.getOwnPropertyDescriptor(window, 'event').get;
        const order = [];
        function guardedDispatch(event) {
            const saved = window.event;
            try { button.dispatchEvent(event); } finally { window.event = saved; }
        }
        button.addEventListener('outer', function(e) {
            order.push(window.event === e);
            guardedDispatch(new Event('inner'));
            order.push(window.event === e);
        });
        button.addEventListener('inner', e => order.push(window.event === e));
        guardedDispatch(new Event('outer'));
        const d = Object.getOwnPropertyDescriptor(window, 'event');
        console.log(order.join(','), window.event === undefined, 'value' in d, d.writable);
        const marker = {kept: true};
        window.event = marker;
        button.addEventListener('later', e => console.log('later', window.event === marker, getter.call(window) === e));
        button.dispatchEvent(new Event('later'));
        console.log('after', window.event === marker, getter.call(window) === undefined);
    "#);
    assert_eq!(out, ["true,true,true true true true", "later true true", "after true true"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn window_replaceable_setter_checks_descriptor_and_receiver_without_relaxing_readonly() {
    let (mut env, mut host) = setup("<p>readonly</p>");
    let out = run(&mut env, &mut host, r#"
        'use strict';
        for (const name of ['event', 'innerWidth', 'screen', 'locationbar', 'external', 'navigation', 'parent', 'frames', 'length']) {
            const setter = Object.getOwnPropertyDescriptor(window, name).set;
            if (typeof setter !== 'function') throw new Error(name + ': missing setter');
            const receiver = {};
            let rejected = false;
            try { setter.call(receiver, 1); } catch (e) { rejected = e instanceof TypeError; }
            if (!rejected || Object.prototype.hasOwnProperty.call(receiver, name)) throw new Error(name + ': receiver');
        }
        Object.defineProperty(window, 'innerWidth', {configurable: false});
        let rejected = false;
        try { window.innerWidth = 500; } catch (e) { rejected = e instanceof TypeError; }
        console.log('locked', rejected, window.innerWidth === 1000);
        for (const name of ['window', 'top', 'document', 'navigator', 'isSecureContext']) {
            const saved = window[name];
            let rejected = false;
            try { window[name] = 500; } catch (e) { rejected = e instanceof TypeError; }
            if (!rejected || window[name] !== saved) throw new Error(name + ': readonly changed');
        }
        const location = Object.getOwnPropertyDescriptor(window, 'location');
        console.log('readonly', typeof location.get, typeof location.set);
    "#);
    assert_eq!(out, ["locked true true", "readonly function function"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn query_and_basic_properties() {
    let (mut env, mut host) = setup(r#"<div id="a" class="x y"><p class="p1">one</p><p class="p2" data-foo-bar="baz">two</p><span>three</span></div>"#);
    let out = run(
        &mut env,
        &mut host,
        r#"
        const a = document.getElementById('a');
        console.log(a.tagName, a.id, a.className, a.children.length, a.childElementCount);
        console.log(document.querySelectorAll('#a > p').length, document.querySelector('p.p2').textContent);
        console.log(document.querySelectorAll('p:not(.p1)').length, a.querySelector('span').nodeName);
        console.log(document.querySelector('[data-foo-bar="baz"]').dataset.fooBar);
        console.log(a.firstElementChild.nextElementSibling.className, a.lastChild.previousSibling.className);
        console.log(a.classList.contains('y'), a.matches('div.x'), a.querySelector('p').closest('#a') === a);
        console.log(a.textContent, document.body.innerText.includes('two'));
        console.log(a instanceof HTMLDivElement, a instanceof Element, a instanceof Node, a instanceof EventTarget);
        console.log(Object.prototype.toString.call(a), document.documentElement.tagName, document.head !== null);
    "#,
    );
    assert_eq!(out[0], "DIV a x y 3 3");
    assert_eq!(out[1], "2 two");
    assert_eq!(out[2], "1 SPAN");
    assert_eq!(out[3], "baz");
    assert_eq!(out[4], "p2 p2");
    assert_eq!(out[5], "true true true");
    assert_eq!(out[6], "onetwothree true");
    assert_eq!(out[7], "true true true true");
    assert_eq!(out[8], "[object HTMLDivElement] HTML true");
}

#[test]
fn mutation_and_inner_html() {
    let (mut env, mut host) = setup(r#"<div id="root"></div>"#);
    let out = run(
        &mut env,
        &mut host,
        r#"
        const root = document.getElementById('root');
        const el = document.createElement('p');
        el.textContent = 'hello';
        el.setAttribute('title', 't');
        root.appendChild(el);
        const t = document.createTextNode(' world');
        el.appendChild(t);
        console.log(root.innerHTML);
        root.innerHTML = '<ul><li>a</li><li>b</li></ul><script>window.ran = true</script>';
        console.log(root.querySelectorAll('li').length, typeof window.ran, root.firstChild.tagName);
        root.firstChild.insertAdjacentHTML('beforeend', '<li>c</li>');
        root.firstChild.firstChild.remove();
        console.log(root.innerHTML);
        const frag = document.createDocumentFragment();
        frag.appendChild(document.createElement('i'));
        frag.append('txt', document.createElement('b'));
        root.append(frag);
        console.log(root.innerHTML, frag.childNodes.length);
        root.replaceChildren();
        console.log(root.childNodes.length, root.outerHTML);
        const clone = el.cloneNode(true);
        console.log(clone.outerHTML, clone.isConnected, el.contains(t), clone.contains(t));
        console.log(document.body.contains(root), root.parentNode === document.body, root.ownerDocument === document);
    "#,
    );
    assert_eq!(out[0], r#"<p title="t">hello world</p>"#);
    assert_eq!(out[1], "2 undefined UL");
    assert_eq!(out[2], "<ul><li>b</li><li>c</li></ul><script>window.ran = true</script>");
    assert_eq!(out[3], "<ul><li>b</li><li>c</li></ul><script>window.ran = true</script><i></i>txt<b></b> 0");
    assert_eq!(out[4], r#"0 <div id="root"></div>"#);
    assert_eq!(out[5], r#"<p title="t">hello world</p> false true false"#);
    assert_eq!(out[6], "true true true");
    assert!(env.dirty > 0);
    assert!(host.take_dirty());
    assert!(!host.dirty());
}

#[test]
fn class_list_style_and_attributes() {
    let (mut env, mut host) = setup(r#"<div id="d" class="a" style="color: blue; margin-top: 2px"></div>"#);
    let out = run(
        &mut env,
        &mut host,
        r#"
        const d = document.getElementById('d');
        d.classList.add('b', 'c'); d.classList.remove('a'); d.classList.toggle('z'); d.classList.toggle('z');
        console.log(d.getAttribute('class'), d.classList.length, d.classList.replace('b', 'q'), d.className);
        d.style.color = 'red';
        d.style.backgroundColor = 'green';
        d.style.setProperty('--x', '1');
        d.style.removeProperty('margin-top');
        console.log(d.getAttribute('style'));
        console.log(d.style.color, d.style.backgroundColor, d.style.getPropertyValue('background-color'), d.style.cssText);
        d.hidden = true; d.tabIndex = 3; d.dataset.testValue = 'v';
        console.log(d.hasAttribute('hidden'), d.getAttribute('tabindex'), d.getAttribute('data-test-value'), Object.keys(d.dataset).join(','));
        delete d.dataset.testValue;
        d.toggleAttribute('hidden');
        console.log(d.hasAttribute('data-test-value'), d.hidden, d.getAttributeNames().join('|'));
        const cs = getComputedStyle(d);
        console.log(cs.color, cs.display, cs.getPropertyValue('display'));
    "#,
    );
    assert_eq!(out[0], "b c 2 true q c");
    assert_eq!(out[1], "color: red; background-color: green; --x: 1;");
    assert_eq!(out[2], "red green green color: red; background-color: green; --x: 1;");
    assert_eq!(out[3], "true 3 v testValue");
    assert_eq!(out[4], "false false id|class|style|tabindex");
    assert_eq!(out[5], "rgb(255, 0, 0) block block");
}

#[test]
fn scroll_driven_animation_declarations() {
    let (mut env, mut host) = setup(r#"<div id="d"></div>"#);
    let out = run(
        &mut env,
        &mut host,
        r#"
        const d = document.getElementById('d');
        const log = [];
        d.style.animationTimeline = 'view(1px 2px y)';
        log.push(d.style.animationTimeline);
        d.style.animationTimeline = 'scroll(self block)';
        log.push(d.style.animationTimeline);
        d.style.animationTimeline = 'scroll(abc)';
        log.push(d.style.animationTimeline);
        d.style.animationRange = 'entry 0% entry 100%, 100px';
        log.push(d.style.animationRange, d.style.animationRangeStart, d.style.animationRangeEnd);
        d.style.viewTimeline = '--a y 1px 1px, --b';
        log.push(d.style.viewTimeline, d.style.viewTimelineInset);
        d.style.animation = 'x 1s linear 2s infinite';
        log.push(d.style.animation, d.style.animationDuration, d.style.animationName, d.style.animationTimeline);
        d.style.animationRangeEnd = 'exit';
        log.push(d.style.animation === '', d.style.animationName);
        d.style.animation = '';
        d.style.timelineScope = '--a, --b';
        log.push(d.style.timelineScope, d.style.cssText);
        console.log(log.join('|'));
    "#,
    );
    assert_eq!(out[0], "view(y 1px 2px)|scroll(self)|scroll(self)|entry, 100px|entry, 100px|entry, normal|--a y 1px, --b|1px, auto|1s linear 2s infinite x|1s|x|auto|true|x|--a, --b|view-timeline: --a y 1px, --b; timeline-scope: --a, --b;");
}

#[test]
fn box_decoration_break_is_supported_and_serialized() {
    let (mut env, mut host) = setup(r#"<div id="d"></div>"#);
    let out = run(
        &mut env,
        &mut host,
        r#"
        const d = document.getElementById('d');
        d.style.boxDecorationBreak = 'clone';
        console.log(CSS.supports('box-decoration-break', 'clone'), CSS.supports('-webkit-box-decoration-break', 'slice'));
        console.log(d.style.getPropertyValue('box-decoration-break'), d.style.cssText);
    "#,
    );
    assert_eq!(out[0], "true true");
    assert!(out[1].starts_with("clone box-decoration-break: clone"), "{}", out[1]);
}

#[test]
fn events_bubbling_capture_and_default() {
    let (mut env, mut host) = setup(r#"<div id="outer"><div id="inner"><button id="btn" onclick="window.inlineRan = (window.inlineRan||0)+1">x</button></div></div>"#);
    let out = run(
        &mut env,
        &mut host,
        r#"
        window.order = [];
        const outer = document.getElementById('outer'), inner = document.getElementById('inner'), btn = document.getElementById('btn');
        outer.addEventListener('click', e => order.push('outer-capture:' + e.eventPhase), true);
        outer.addEventListener('click', e => order.push('outer-bubble:' + e.eventPhase));
        inner.addEventListener('click', e => { order.push('inner:' + e.eventPhase + ':' + (e.target === btn) + ':' + (e.currentTarget === inner)); });
        btn.addEventListener('click', e => { order.push('btn:' + e.eventPhase); e.preventDefault(); }, { once: true });
        btn.addEventListener('click', e => order.push('btn2'));
        document.addEventListener('click', () => order.push('document'));
        window.addEventListener('click', () => order.push('window'));
        console.log('ready');
    "#,
    );
    assert_eq!(out, vec!["ready"]);
    let btn = find(&env, "button");
    let r = host.dispatch_event(&mut env, btn, "click", EventInit { bubbles: true, cancelable: true, detail: Some(EventDetail::Mouse { x: 1.0, y: 2.0, button: 0, buttons: 0, ctrl: false, shift: false, alt: false, meta: false }) });
    assert!(r.default_prevented);
    assert!(r.handled);
    let order = run(&mut env, &mut host, "console.log(order.join(','), window.inlineRan)");
    assert_eq!(order[0], "outer-capture:1,btn:2,btn2,inner:3:true:true,outer-bubble:3,document,window 1");
    // Second dispatch: `once` listener gone, no preventDefault.
    let r = host.dispatch_event(&mut env, btn, "click", EventInit::simple(true, true));
    assert!(!r.default_prevented);
    let order = run(&mut env, &mut host, "console.log(order.length, window.inlineRan)");
    assert_eq!(order[0], "13 2");
    // stopPropagation stops bubbling.
    run(&mut env, &mut host, "order = []; inner.addEventListener('click', e => e.stopPropagation());");
    host.dispatch_event(&mut env, btn, "click", EventInit::simple(true, true));
    let order = run(&mut env, &mut host, "console.log(order.join(','))");
    assert_eq!(order[0], "outer-capture:1,btn2,inner:3:true:true");
    assert!(host.has_listeners(btn, "click"));
    assert!(!host.has_listeners(btn, "keydown"));
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn dispatch_event_from_script_and_custom_events() {
    let (mut env, mut host) = setup(r#"<div id="d"></div>"#);
    let out = run(
        &mut env,
        &mut host,
        r#"
        const d = document.getElementById('d');
        let got = null;
        d.addEventListener('custom', e => { got = e.detail.x + ':' + e.bubbles + ':' + e.type + ':' + (e instanceof CustomEvent) + ':' + e.isTrusted; });
        const r = d.dispatchEvent(new CustomEvent('custom', { detail: { x: 42 }, bubbles: true, cancelable: true }));
        console.log(got, r);
        const et = new EventTarget();
        et.addEventListener('ping', e => console.log('ping', e.target === et));
        et.dispatchEvent(new Event('ping'));
        d.onclick = function (e) { console.log('onclick', this === d, e.clientX); return false; };
        const me = new MouseEvent('click', { clientX: 7, bubbles: true, cancelable: true });
        console.log(d.dispatchEvent(me), me.defaultPrevented, typeof d.onclick);
        const ke = new KeyboardEvent('keydown', { key: 'Enter' });
        console.log(ke.keyCode, ke.which, ke.key);
    "#,
    );
    assert_eq!(out[0], "42:true:custom:true:false true");
    assert_eq!(out[1], "ping true");
    assert_eq!(out[2], "onclick true 7");
    assert_eq!(out[3], "false true function");
    assert_eq!(out[4], "13 13 Enter");
}

/// Listeners of `dispatchEvent` (a framework's whole work loop, posted
/// through a MessageChannel) run with the collector enabled: their garbage
/// is collected (a news site's render grew the heap to millions of objects
/// and the process aborted on a 370 MB heap reallocation), and the event,
/// its path and the remaining listeners survive the collections.
#[test]
fn collection_runs_inside_dispatch_event_listeners() {
    let (mut env, mut host) = setup(r#"<div id="d"><span id="s"></span></div>"#);
    host.realm().gc_threshold = 1000;
    // (The room that a busy script gets between two cycles is of another size.)
    host.realm().gc_headroom_enabled = false;
    let out = run(
        &mut env,
        &mut host,
        r#"
        const s = document.getElementById('s');
        const log = [];
        s.addEventListener('work', e => { let t = 0; for (let i = 0; i < 300000; i++) { const o = { a: [i] }; t += o.a[0] & 1; } log.push('target:' + t + ':' + e.detail.k); });
        document.getElementById('d').addEventListener('work', e => log.push('bubble:' + (e.target === s) + ':' + e.detail.k));
        const et = new EventTarget();
        et.addEventListener('work', function () { let t = 0; for (let i = 0; i < 300000; i++) t += [i].length; log.push('et:' + t); });
        const r1 = s.dispatchEvent(new CustomEvent('work', { detail: { k: 'x' }, bubbles: true }));
        const r2 = et.dispatchEvent(new Event('work'));
        console.log(log.join(), r1, r2);
    "#,
    );
    assert_eq!(out[0], "target:150000:x,bubble:true:x,et:300000 true true");
    let slots = host.realm().heap.len();
    assert!(slots < 200_000, "heap grew to {slots} slots");
}

#[test]
fn timers_intervals_and_microtasks() {
    let (mut env, mut host) = setup("<div></div>");
    run(
        &mut env,
        &mut host,
        r#"
        window.log = [];
        setTimeout(() => log.push('t20'), 20);
        const id = setTimeout(() => log.push('never'), 5);
        clearTimeout(id);
        setTimeout((a, b) => log.push('t0:' + a + b), 0, 'x', 'y');
        let n = 0;
        const iv = setInterval(() => { n++; log.push('iv' + n); if (n === 3) clearInterval(iv); }, 10);
        Promise.resolve().then(() => log.push('micro'));
        requestAnimationFrame(ts => log.push('raf:' + (ts >= 0)));
        log.push('sync');
    "#,
    );
    // After run (jobs drained): sync + micro.
    let out = run(&mut env, &mut host, "console.log(log.join(','))");
    assert_eq!(out[0], "sync,micro");
    assert!(host.next_due().is_some());
    env.now = 1000.0;
    assert!(host.run_timers(&mut env, 1000.0)); // t0
    env.now = 1016.0;
    host.run_timers(&mut env, 1016.0); // iv1 at 1010, raf
    env.now = 1030.0;
    host.run_timers(&mut env, 1030.0); // t20, iv2 (1020)
    env.now = 1050.0;
    host.run_timers(&mut env, 1050.0); // iv3 (1030→ re-armed at 1026+10=1036... )
    env.now = 1100.0;
    host.run_timers(&mut env, 1100.0);
    let out = run(&mut env, &mut host, "console.log(log.join(','))");
    assert_eq!(out[0], "sync,micro,t0:xy,iv1,raf:true,t20,iv2,iv3");
    assert!(host.next_due().is_none());
}

#[test]
fn a_throttled_document_batches_timers_and_runs_no_animation_frames() {
    let (mut env, mut host) = setup("<div></div>");
    host.document_ready(&mut env);
    run(&mut env, &mut host, "window.log = []; setInterval(() => log.push('i'), 10); requestAnimationFrame(() => log.push('raf'));");
    host.set_throttled(true);
    env.now = 1100.0;
    host.run_timers(&mut env, 1100.0);
    env.now = 1200.0;
    host.run_timers(&mut env, 1200.0);
    let out = run(&mut env, &mut host, "console.log(log.join(','))");
    assert_eq!(out[0], "i", "one batch, no animation frame");
    // The next batch is not due before a second has passed, and neither
    // timers nor frames wake the loop earlier.
    assert!(host.next_due().is_some_and(|due| due >= 2100.0));
    env.now = 2100.0;
    host.run_timers(&mut env, 2100.0);
    let out = run(&mut env, &mut host, "console.log(log.join(','))");
    assert_eq!(out[0], "i,i");
    // Showing the document again releases the frame and the timers at once.
    host.set_throttled(false);
    env.now = 2110.0;
    host.run_timers(&mut env, 2110.0);
    let out = run(&mut env, &mut host, "console.log(log.join(','))");
    assert!(out[0].contains("raf"), "{}", out[0]);
}

/// What the embedder does for a tab that went to the background.
fn hide(host: &mut ScriptHost, env: &mut MockEnv, at: f64) {
    host.set_throttled(true);
    assert!(host.set_hidden(true, at));
    env.now = at;
}

#[test]
fn a_hidden_document_reports_it_and_fires_visibilitychange() {
    let (mut env, mut host) = setup("<div></div>");
    host.document_ready(&mut env);
    run(&mut env, &mut host, "window.log = []; document.addEventListener('visibilitychange', () => log.push(document.visibilityState + ':' + document.hidden));");
    let out = run(&mut env, &mut host, "console.log(document.visibilityState + ':' + document.hidden)");
    assert_eq!(out[0], "visible:false");
    assert!(host.set_hidden(true, 1000.0));
    assert!(!host.set_hidden(true, 1001.0), "no change, no event");
    host.dispatch_document_event(&mut env, "visibilitychange", true);
    assert!(host.set_hidden(false, 2000.0));
    host.dispatch_document_event(&mut env, "visibilitychange", true);
    let out = run(&mut env, &mut host, "console.log(log.join(','))");
    assert_eq!(out[0], "hidden:true,visible:false");
}

#[test]
fn a_hidden_document_runs_no_animation_frames_and_one_timer_batch_a_second() {
    let (mut env, mut host) = setup("<div></div>");
    host.document_ready(&mut env);
    run(&mut env, &mut host, "window.log = []; setInterval(() => log.push('i'), 16); requestAnimationFrame(function f() { log.push('raf'); requestAnimationFrame(f); });");
    hide(&mut host, &mut env, 1000.0);
    let mut t = 1000.0;
    while t < 6000.0 {
        t += 16.0;
        env.now = t;
        host.run_timers(&mut env, t);
    }
    let out = run(&mut env, &mut host, "console.log(log.filter(x => x == 'raf').length + ',' + log.filter(x => x == 'i').length)");
    let (raf, i) = out[0].split_once(',').unwrap();
    assert_eq!(raf, "0", "no animation frame while hidden");
    let i: u32 = i.parse().unwrap();
    assert!((4..=6).contains(&i), "about one interval run per second over five seconds, got {i}");
    // Shown again: frames and the normal timer rate come back at once.
    host.set_hidden(false, t);
    host.set_throttled(false);
    for _ in 0..4 {
        t += 16.0;
        env.now = t;
        host.run_timers(&mut env, t);
    }
    let out = run(&mut env, &mut host, "console.log(log.filter(x => x == 'raf').length + ',' + log.filter(x => x == 'i').length)");
    assert!(out[0].starts_with(|c: char| c != '0'), "frames resumed: {}", out[0]);
}

#[test]
fn a_document_hidden_for_five_minutes_runs_long_timer_chains_once_a_minute() {
    let (mut env, mut host) = setup("<div></div>");
    host.document_ready(&mut env);
    run(&mut env, &mut host, "window.log = []; window.chain = 0; (function f() { chain++; log.push('c'); setTimeout(f, 0); })(); setInterval(() => log.push('s'), 1000);");
    hide(&mut host, &mut env, 1000.0);
    let count = |env: &mut MockEnv, host: &mut ScriptHost, what: &str| -> usize {
        run(env, host, &format!("console.log(log.filter(x => x == '{what}').length)"))[0].parse().unwrap()
    };
    // Five minutes in the basic mode: both the chain and the interval run once a second.
    let mut t = 1000.0;
    while t < 301_000.0 {
        t += 100.0;
        env.now = t;
        host.run_timers(&mut env, t);
    }
    let (c0, s0) = (count(&mut env, &mut host, "c"), count(&mut env, &mut host, "s"));
    assert!(c0 >= 250, "a chain runs once a second in basic throttling, got {c0}");
    // Five more minutes: intensive mode, the chain runs about once a minute, a short interval is as before.
    while t < 601_000.0 {
        t += 100.0;
        env.now = t;
        host.run_timers(&mut env, t);
    }
    let (c1, s1) = (count(&mut env, &mut host, "c"), count(&mut env, &mut host, "s"));
    assert!(c1 - c0 <= 12, "about five chain runs in five minutes, got {}", c1 - c0);
    assert!(s1 - s0 <= 12, "an interval counts as a chain, got {}", s1 - s0);
    let _ = s0;
    // A fresh timer (not part of a chain) still runs within a second.
    run(&mut env, &mut host, "setTimeout(() => log.push('n'), 0);");
    for _ in 0..12 {
        t += 100.0;
        env.now = t;
        host.run_timers(&mut env, t);
    }
    assert_eq!(count(&mut env, &mut host, "n"), 1, "a timer that starts a new chain is only batched by a second");
    // Back in front: everything is released at once.
    host.set_hidden(false, t);
    host.set_throttled(false);
    // A chain nested deeper than five levels waits 4 ms a step, so it runs about once per 16 ms pass.
    for _ in 0..10 {
        t += 16.0;
        env.now = t;
        host.run_timers(&mut env, t);
    }
    assert!(count(&mut env, &mut host, "c") > c1 + 6, "the chain runs freely again");
}

#[test]
fn an_incoming_message_keeps_a_throttled_document_responsive_for_a_while() {
    let (mut env, mut host) = setup("<div></div>");
    host.document_ready(&mut env);
    run(&mut env, &mut host, "window.log = []; setInterval(() => log.push('i'), 10);");
    host.set_throttled(true);
    env.now = 1100.0;
    host.run_timers(&mut env, 1100.0);
    env.now = 1200.0;
    host.run_timers(&mut env, 1200.0);
    assert_eq!(run(&mut env, &mut host, "console.log(log.join(','))")[0], "i", "batched");
    // The page sat idle for ten seconds (no timer pass since 1100) and a
    // message arrives: what it sets off is not delayed a second per step.
    env.now = 11000.0;
    host.deliver_message(&mut env, "1", "https://a.test", 0);
    host.run_timers(&mut env, 11000.0);
    env.now = 11020.0;
    host.run_timers(&mut env, 11020.0);
    let out = run(&mut env, &mut host, "console.log(log.join(','))");
    assert_eq!(out[0], "i,i,i", "two passes 20 ms apart both run after a message: {}", out[0]);
}

#[test]
fn a_throttled_document_waiting_for_a_fetch_is_not_batched() {
    let (mut env, mut host) = setup("<div></div>");
    host.document_ready(&mut env);
    env.background_requests = Some(Vec::new());
    run(&mut env, &mut host, "window.log = []; setInterval(() => log.push('i'), 10); fetch('https://example.test/a.json').then(() => log.push('ok'), () => log.push('f'));");
    // Holding the senders keeps the request open (nothing answers it).
    let held = env.background_requests.take().unwrap();
    assert_eq!(held.len(), 1);
    host.set_throttled(true);
    assert!(!host.throttling(), "a pending fetch exempts the document");
    env.now = 1100.0;
    host.run_timers(&mut env, 1100.0);
    env.now = 1120.0;
    host.run_timers(&mut env, 1120.0);
    let out = run(&mut env, &mut host, "console.log(log.join(','))");
    assert!(out[0].matches('i').count() >= 2, "the interval keeps its normal rate while the fetch is pending: {}", out[0]);
    // The request ends (the senders go away): the document is throttled again.
    drop(held);
    for t in [1140.0, 1160.0, 1180.0] {
        env.now = t;
        host.run_timers(&mut env, t);
    }
    let out = run(&mut env, &mut host, "console.log(log.join(','))");
    assert!(out[0].contains('f'), "{}", out[0]);
    assert!(host.throttling(), "throttled once nothing is pending");
}

#[test]
fn fetch_and_xhr() {
    let (mut env, mut host) = setup("<div></div>");
    env.fetches.insert("https://example.test/api/data.json".into(), (200, "application/json".into(), r#"{"ok":true,"n":3}"#.into()));
    env.fetches.insert("https://example.test/dir/rel.txt".into(), (404, "text/plain".into(), "nope".into()));
    let out = run(
        &mut env,
        &mut host,
        r#"
        fetch('/api/data.json').then(r => { console.log('status', r.status, r.ok, r.headers.get('X-Test')); return r.json(); }).then(j => console.log('json', j.ok, j.n));
        fetch('rel.txt').then(r => r.text()).then(t => console.log('rel', t));
        fetch('https://nowhere.test/').catch(e => console.log('err', e instanceof TypeError));
        const xhr = new XMLHttpRequest();
        xhr.open('GET', '/api/data.json', false);
        xhr.send();
        console.log('sync', xhr.status, xhr.readyState, JSON.parse(xhr.responseText).n, xhr.getResponseHeader('x-test'));
        const ax = new XMLHttpRequest();
        ax.open('POST', '/api/data.json');
        ax.onload = () => console.log('async', ax.status, ax.response.length > 0);
        ax.addEventListener('readystatechange', () => { if (ax.readyState === 4) console.log('rs4'); });
        ax.send('a=1');
        console.log('sent');
        const u = new URL('../x/y?z=1#h', 'https://a.b/c/d/e');
        console.log(u.href, u.pathname, u.search, u.hash, u.host, u.origin);
        u.searchParams.set('q', 'a b'); u.hash = '';
        console.log(u.toString(), [...new URLSearchParams('a=1&b=2&a=3').getAll('a')].join('|'), new URLSearchParams({x: 'y z'}).toString());
        console.log(btoa('hi'), atob('aGk='), new TextDecoder().decode(new TextEncoder().encode('ñ')));
    "#,
    );
    assert!(out.contains(&"status 200 true yes".to_string()), "{out:?}");
    assert!(out.contains(&"json true 3".to_string()));
    assert!(out.contains(&"rel nope".to_string()));
    assert!(out.contains(&"err true".to_string()));
    assert!(out.contains(&"sync 200 4 3 yes".to_string()));
    assert!(out.iter().any(|line| line == "sent"));
    assert!(!out.iter().any(|line| line == "rs4" || line.starts_with("async ")), "{out:?}");
    let before_task = env.logs.len();
    let now = env.now;
    assert!(host.run_timers(&mut env, now));
    let xhr_events: Vec<_> = env.logs[before_task..].iter().map(|(_, line)| line.as_str()).collect();
    assert_eq!(xhr_events, ["rs4", "async 200 true"]);
    assert!(out.contains(&"https://a.b/c/x/y?z=1#h /c/x/y ?z=1 #h a.b https://a.b".to_string()));
    assert!(out.contains(&"https://a.b/c/x/y?z=1&q=a+b 1|3 x=y+z".to_string()));
    assert!(out.contains(&"aGk= hi ñ".to_string()));
}

/// Fragment navigations of the current document (`location.href`,
/// `assign`, `replace`, `location = ...`, fragment links) stay in it: the
/// embedder only hears about the new URL and session entries; other URLs
/// and reloads still navigate.
#[test]
fn fragment_navigations_stay_in_the_document() {
    let (mut env, mut host) = setup(r##"<a id="l" href="#sec">sec</a>"##);
    let out = run(
        &mut env,
        &mut host,
        r#"
        location.href = '#inbox';
        location.assign(location.pathname + location.search + '#inbox/1');
        location.replace('#inbox/2');
        location = '#inbox';
        document.getElementById('l').click();
        history.pushState({n: 1}, '', 'other');
        history.replaceState({n: 2}, '', '#x');
        console.log(location.hash, history.state.n, history.length);
        history.go(-9);
        location.reload();
    "#,
    );
    assert_eq!(out, ["#x 2 6"]);
    let changes: Vec<String> = host.take_session_changes().into_iter().map(|c| match c {
        SessionChange::Url { url, replace } => format!("{} {replace}", url.trim_start_matches("https://example.test/dir/")),
        SessionChange::Go(d) => format!("go {d}"),
        SessionChange::Traversed { delta, url } => format!("traversed {delta} {url}"),
    }).collect();
    assert_eq!(changes, ["page.html?q=1#inbox false", "page.html?q=1#inbox/1 false", "page.html?q=1#inbox/2 true", "page.html?q=1#inbox false", "page.html?q=1#sec false", "other false", "other#x true", "go -9"]);
    // Only the reload reached the embedder as a navigation.
    assert_eq!(env.navigations, vec![("https://example.test/dir/other#x".to_string(), true)]);
}

#[test]
fn storage_cookie_location_and_navigation() {
    let (mut env, mut host) = setup(r#"<a id="l" href="/go?x=1">go</a><form id="f" action="/post" method="post"><input name="q" value="v"><button id="s">ok</button></form>"#);
    let out = run(
        &mut env,
        &mut host,
        r#"
        localStorage.setItem('k', 'v'); localStorage.other = 'w'; sessionStorage.setItem('s', '1');
        console.log(localStorage.getItem('k'), localStorage.k, localStorage.length, Object.keys(localStorage).join(','), sessionStorage.length);
        localStorage.removeItem('k'); delete localStorage.other;
        console.log(localStorage.length, localStorage.getItem('k'));
        document.cookie = 'a=1; path=/';
        console.log(document.cookie);
        console.log(location.href, location.pathname, location.search, location.hash, location.origin, location.hostname);
        history.pushState({p: 1}, '', '/pushed?y=2');
        console.log(location.pathname, history.state.p, history.length);
        document.getElementById('l').click();
        document.getElementById('s').click();
        document.title = 'New title';
        console.log(document.title, document.readyState, document.URL.includes('pushed'));
        window.open('/popup');
    "#,
    );
    assert_eq!(out[0], "v v 2 k,other 1");
    assert_eq!(out[1], "0 null");
    assert_eq!(out[2], "a=1");
    assert_eq!(out[3], "https://example.test/dir/page.html?q=1#frag /dir/page.html ?q=1 #frag https://example.test example.test");
    assert_eq!(out[4], "/pushed 1 2");
    assert_eq!(env.navigations, vec![("https://example.test/go?x=1".to_string(), false)]);
    assert_eq!(env.submitted.len(), 1);
    assert_eq!(out[5], "New title loading true");
    assert_eq!(env.title.as_deref(), Some("New title"));
    assert_eq!(env.opened, vec!["https://example.test/popup".to_string()]);
    assert_eq!(host.location_href(&mut env), "https://example.test/pushed?y=2");
}

#[test]
fn window_open_self_targets_navigate_the_existing_context() {
    let (mut env, mut host) = setup("<title>Existing context</title>");
    let out = run(&mut env, &mut host, r#"
      console.log(window.open('/callback','_self')===window);
      console.log(window.open('','_top','noopener')===window);
      console.log(window.open('','_PARENT')===window);
    "#);
    assert_eq!(out, ["true", "true", "true"]);
    assert_eq!(env.navigations, vec![("https://example.test/callback".to_string(), false)]);
    assert!(env.opened.is_empty(), "self/parent/top must not create another context");
}

#[test]
fn forms_controls_reflect() {
    let (mut env, mut host) = setup(r#"<form id="f"><input id="t" name="t" value="a"><input id="c" type="checkbox" name="c"><input type="radio" name="r" value="1" id="r1" checked><input type="radio" name="r" value="2" id="r2"><select id="sel"><option>one</option><option value="2" selected>two</option></select><textarea id="ta">hello</textarea></form>"#);
    let out = run(
        &mut env,
        &mut host,
        r#"
        const t = document.getElementById('t'), c = document.getElementById('c'), sel = document.getElementById('sel'), ta = document.getElementById('ta');
        t.value = 'b';
        c.checked = true;
        document.getElementById('r2').checked = true;
        console.log(t.value, t.getAttribute('value'), c.checked, c.hasAttribute('checked'), document.getElementById('r1').checked, t.type, c.type, t.form.id);
        console.log(sel.value, sel.selectedIndex, sel.options.length, sel.options[1].text, ta.value);
        sel.value = 'one'; ta.value = 'changed';
        console.log(sel.value, sel.selectedIndex, ta.value, ta.textContent);
        const fd = new FormData(document.getElementById('f'));
        console.log([...fd.entries()].map(e => e.join('=')).join('&'));
        const f = document.getElementById('f');
        console.log(f.elements.length, f.elements.t === t, f.method, f.action.endsWith('page.html?q=1#frag'));
    "#,
    );
    // The value / checkedness changed; the attributes keep the defaults.
    assert_eq!(out[0], "b a true false false text checkbox f");
    assert_eq!(out[1], "2 1 2 two hello");
    assert_eq!(out[2], "one 0 changed hello");
    assert_eq!(out[3], "t=b&c=on&r=2");
    assert_eq!(out[4], "6 true get true");
}

#[test]
fn mutation_observer_and_dynamic_scripts() {
    let (mut env, mut host) = setup(r#"<div id="d"></div>"#);
    env.fetches.insert("https://example.test/dir/ext.js".into(), (200, "application/javascript".into(), "window.ext = 'loaded'".into()));
    let out = run(
        &mut env,
        &mut host,
        r#"
        const d = document.getElementById('d');
        const mo = new MutationObserver(records => {
            console.log('mo', records.length, records[0].type, records[0].addedNodes.length, records[0].target === d, records.map(r => r.attributeName).join(','));
        });
        mo.observe(d, { childList: true, attributes: true, subtree: true });
        d.appendChild(document.createElement('span'));
        d.setAttribute('x', '1');
        const s = document.createElement('script');
        s.textContent = 'window.dyn = 5';
        document.body.appendChild(s);
        console.log('dyn', window.dyn);
        const ext = document.createElement('script');
        ext.src = 'ext.js';
        ext.onload = () => console.log('ext load', window.ext);
        document.head.appendChild(ext);
        console.log('ext sync', window.ext);
    "#,
    );
    assert_eq!(out[0], "dyn 5");
    assert_eq!(out[1], "ext sync loaded");
    assert!(out.contains(&"ext load loaded".to_string()), "{out:?}");
    assert!(out.iter().any(|l| l.starts_with("mo 2 childList 1 true ,x")), "{out:?}");
}

#[test]
fn document_ready_order_and_write() {
    let (mut env, mut host) = setup(r#"<p id="p">x</p><script id="s"></script>"#);
    let script_node = find(&env, "script");
    host.set_current_script(Some(script_node));
    run(
        &mut env,
        &mut host,
        r#"
        window.seq = [];
        document.addEventListener('DOMContentLoaded', () => seq.push('dcl:' + document.readyState));
        window.addEventListener('load', () => seq.push('load:' + document.readyState));
        window.onload = () => seq.push('onload');
        document.write('<b>written</b>');
        seq.push('state:' + document.readyState);
        console.log(document.currentScript.id);
    "#,
    );
    host.set_current_script(None);
    host.document_ready(&mut env);
    let out = run(&mut env, &mut host, "console.log(seq.join(','), document.body.innerHTML)");
    assert_eq!(out[0], r#"state:loading,dcl:interactive,load:complete,onload <p id="p">x</p><script id="s"></script><b>written</b>"#);
}

#[test]
fn media_list_and_match_media_serialize_queries() {
    let (mut env, mut host) = setup("<html>");
    let out = run(
        &mut env,
        &mut host,
        r#"
        console.log(matchMedia(' ( color  ), all,').media, '|', matchMedia('(aspect-ratio: 1/3)').media, '|', matchMedia('(color').media);
        console.log(matchMedia('(min-width: 1px), not all and (min-width: 1px)').matches, matchMedia('(overflow-block: ?), not all and (overflow-block: ?)').matches);
        const sheet = new CSSStyleSheet();
        sheet.replaceSync('@media not and { a { color: red } } @media (width>=1px) { a { color: red } }');
        console.log(sheet.cssRules[0].conditionText, '|', sheet.cssRules[1].conditionText);
        const m = sheet.cssRules[1].media;
        m.mediaText = 'print,  (min-width:0px)';
        console.log(m.mediaText, m.length, m[1]);
        m.appendMedium('screen'); m.deleteMedium('PRINT');
        console.log(m.mediaText);
    "#,
    );
    assert_eq!(out[0], "(color), all, not all | (aspect-ratio: 1 / 3) | (color)");
    assert_eq!(out[1], "true false");
    assert_eq!(out[2], "not all | (width >= 1px)");
    assert_eq!(out[3], "print, (min-width: 0px) 2 (min-width: 0px)");
    assert_eq!(out[4], "(min-width: 0px), screen");
}

#[test]
fn geometry_match_media_and_scroll() {
    let (mut env, mut host) = setup(r#"<div id="d"></div><html>"#);
    let d = find(&env, "div");
    env.rects.insert(d, Rect::new(10.0, 500.0, 100.0, 50.0));
    env.scroll = (0.0, 100.0);
    let out = run(
        &mut env,
        &mut host,
        r#"
        const d = document.getElementById('d');
        const r = d.getBoundingClientRect();
        console.log(r.x, r.top, r.width, r.bottom, d.offsetWidth, d.offsetHeight, JSON.stringify(r.toJSON()).length > 10);
        console.log(window.innerWidth, innerHeight, scrollY, matchMedia('(max-width: 1200px)').matches, matchMedia('(min-width: 1200px)').matches);
        d.scrollIntoView();
        console.log(window.scrollY);
        window.scrollTo(0, 42); console.log(scrollY, document.compatMode, document.documentElement.scrollTop, document.body.scrollTop, document.body.clientWidth);
        window.scrollBy({ top: 8 }); console.log(pageYOffset);
    "#,
    );
    assert_eq!(out[0], "10 400 100 450 100 50 true");
    assert_eq!(out[1], "1000 800 100 true false");
    assert_eq!(out[2], "500");
    // No doctype: quirks mode, where <body> (not <html>) reflects the
    // document's scroll position (CSSOM View scrollingElement).
    assert_eq!(out[3], "42 BackCompat 0 42 1000");
    assert_eq!(out[4], "50");
}

#[test]
fn fractional_scroll_offset_reads_the_same_everywhere() {
    let (mut env, mut host) = setup("<!DOCTYPE html><html><body></body></html>");
    env.scroll = (0.0, 75.416664);
    let out = run(
        &mut env,
        &mut host,
        "console.log([scrollY, pageYOffset, document.documentElement.scrollTop, document.scrollingElement.scrollTop].join(' '));",
    );
    assert_eq!(out[0], "75.416664 75.416664 75.416664 75.416664");
}

#[test]
fn errors_are_logged_not_fatal() {
    let (mut env, mut host) = setup("<div id='d'></div>");
    assert!(host.run_script(&mut env, "null.x", "bad.js", false).is_err());
    assert!(env.errors().iter().any(|e| e.contains("Cannot read properties of null")));
    run(&mut env, &mut host, "document.getElementById('d').addEventListener('click', () => { throw new Error('boom'); }); Promise.reject(new Error('rej'));");
    let div = find(&env, "div");
    host.dispatch_event(&mut env, div, "click", EventInit::simple(true, true));
    assert!(env.errors().iter().any(|e| e.contains("boom")));
    assert!(env.errors().iter().any(|e| e.contains("rej")));
    let out = host.eval_for_console(&mut env, "1 + 2");
    assert_eq!(out, "3");
    let out = host.eval_for_console(&mut env, "nope");
    assert!(out.contains("nope is not defined"));
}

#[test]
fn todo_app_end_to_end() {
    let html = r#"
    <div id="app">
      <form id="form"><input id="new" name="new" placeholder="todo"><button type="submit" id="add">Add</button></form>
      <ul id="list"></ul>
      <p id="count">0 items</p>
      <button id="clear">Clear done</button>
    </div>"#;
    let (mut env, mut host) = setup(html);
    run(
        &mut env,
        &mut host,
        r#"
        (function () {
          const form = document.getElementById('form');
          const input = document.getElementById('new');
          const list = document.getElementById('list');
          const count = document.getElementById('count');
          const todos = [];
          function render() {
            list.innerHTML = '';
            todos.forEach((t, i) => {
              const li = document.createElement('li');
              li.className = t.done ? 'done' : '';
              li.dataset.index = i;
              const cb = document.createElement('input');
              cb.type = 'checkbox'; cb.checked = t.done;
              cb.addEventListener('change', () => { t.done = cb.checked; render(); });
              li.appendChild(cb);
              li.appendChild(document.createTextNode(' ' + t.text));
              list.appendChild(li);
            });
            const n = todos.filter(t => !t.done).length;
            count.textContent = n + (n === 1 ? ' item' : ' items') + ' left';
          }
          form.addEventListener('submit', e => {
            e.preventDefault();
            const text = input.value.trim();
            if (!text) return;
            todos.push({ text, done: false });
            input.value = '';
            render();
          });
          document.getElementById('clear').addEventListener('click', () => {
            for (let i = todos.length - 1; i >= 0; i--) if (todos[i].done) todos.splice(i, 1);
            render();
          });
          list.addEventListener('click', e => {
            if (e.target.tagName === 'LI') { const t = todos[e.target.dataset.index]; t.done = !t.done; render(); }
          });
          render();
        })();
    "#,
    );
    let input = find(&env, "input");
    let form = find(&env, "form");
    for text in ["Buy carrots", "Feed rabbits", "Write browser"] {
        env.doc.set_control_value(input, Some(text)); // the user types
        let r = host.dispatch_event(&mut env, form, "submit", EventInit::simple(true, true));
        assert!(r.default_prevented);
    }
    let out = run(&mut env, &mut host, "console.log(document.querySelectorAll('#list li').length, document.getElementById('count').textContent, document.getElementById('new').value === '')");
    assert_eq!(out[0], "3 3 items left true");
    // Toggle the second one via a click on the li, then clear done.
    let lis: Vec<NodeId> = env.doc.descendants(0).filter(|&n| env.doc.is_element(n, "li")).collect();
    host.dispatch_event(&mut env, lis[1], "click", EventInit::simple(true, true));
    let out = run(&mut env, &mut host, "console.log(document.querySelector('#list li.done') !== null, document.getElementById('count').textContent)");
    assert_eq!(out[0], "true 2 items left");
    // Checkbox change on the first item through the checkbox element.
    let first_cb = env.doc.descendants(0).find(|&n| env.doc.is_element(n, "input") && env.doc.attr(n, "type") == Some("checkbox")).unwrap();
    env.doc.set_checked(first_cb, Some(true)); // the user checks it
    host.dispatch_event(&mut env, first_cb, "change", EventInit::simple(true, false));
    let out = run(&mut env, &mut host, "console.log(document.querySelectorAll('#list li.done').length)");
    assert_eq!(out[0], "2");
    let add_btn = find(&env, "button");
    host.dispatch_event(&mut env, add_btn, "click", EventInit::simple(true, true)); // "Add" button – no-op (submit handled above)
    let clear = env.doc.element_by_id("clear").unwrap();
    host.dispatch_event(&mut env, clear, "click", EventInit::simple(true, true));
    let out = run(&mut env, &mut host, "console.log(document.querySelectorAll('#list li').length, document.getElementById('count').textContent, document.getElementById('list').innerHTML)");
    assert_eq!(out[0], r#"1 1 item left <li class="" data-index="0"><input type="checkbox"> Write browser</li>"#);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn misc_apis() {
    let (mut env, mut host) = setup(r#"<div id="d"><p>a</p><!-- c --><p>b</p></div><template id="t"><span>tpl</span></template>"#);
    let out = run(
        &mut env,
        &mut host,
        r#"
        const parsed = new DOMParser().parseFromString('<html><body><p class="x">hi</p></body></html>', 'text/html');
        console.log(parsed.querySelector('p.x').textContent, parsed.body.children.length, new XMLSerializer().serializeToString(parsed.body));
        const imported = document.importNode(parsed.querySelector('p'), true);
        document.getElementById('d').appendChild(imported);
        console.log(document.querySelectorAll('#d p').length);
        const w = document.createTreeWalker(document.getElementById('d'), NodeFilter.SHOW_ELEMENT);
        const names = []; let n; while ((n = w.nextNode())) names.push(n.tagName);
        console.log(names.join(','));
        const it = document.createNodeIterator(document.getElementById('d'), NodeFilter.SHOW_COMMENT);
        console.log(it.nextNode().nodeValue.trim());
        const tpl = document.getElementById('t');
        console.log(tpl.content.firstChild.tagName, tpl.content.nodeType);
        const ac = new AbortController();
        document.addEventListener('x', () => console.log('never'), { signal: ac.signal });
        ac.abort();
        document.dispatchEvent(new Event('x'));
        console.log(ac.signal.aborted, ac.signal.reason.name);
        class MyEl extends HTMLElement { connectedCallback() { this.textContent = 'custom!'; } }
        customElements.define('my-el', MyEl);
        const el = document.createElement('my-el');
        document.body.appendChild(el);
        console.log(el.textContent, customElements.get('my-el') === MyEl);
        console.log(typeof performance.now(), crypto.randomUUID().length, navigator.userAgent, typeof structuredClone({a:1}).a);
        try { document.querySelector('p:::bad'); } catch (e) { console.log(e.name, e instanceof DOMException, e instanceof Error); }
        const io = new IntersectionObserver(entries => console.log('io', entries.length, entries[0].isIntersecting));
        io.observe(document.getElementById('d'));
        console.log(CSS.supports('display', 'flex'), CSS.escape('1a'), document.compatMode, document.characterSet);
    "#,
    );
    assert_eq!(out[0], r#"hi 1 <body xmlns="http://www.w3.org/1999/xhtml"><p class="x">hi</p></body>"#);
    assert_eq!(out[1], "3");
    assert_eq!(out[2], "P,P,P");
    assert_eq!(out[3], "c");
    assert_eq!(out[4], "SPAN 11");
    assert_eq!(out[5], "true AbortError");
    assert_eq!(out[6], "custom! true");
    assert_eq!(out[7], "number 36 RabbitHole/test number");
    assert_eq!(out[8], "SyntaxError true true");
    // IntersectionObserver delivers at the next rendering update; the mock
    // has no layout box for #d, so it is not intersecting.
    host.run_timers(&mut env, 1100.0);
    assert!(env.logs.iter().any(|(l, m)| l == "log" && m == "io 1 false"), "{:?}", env.logs);
    // No DOCTYPE: quirks mode.
    assert!(out.contains(&"true \\31 a BackCompat UTF-8".to_string()), "{out:?}");
}

#[test]
fn realistic_vanilla_script() {
    let html = r##"<nav id="nav"><a href="#home" class="active">Home</a><a href="#about">About</a></nav>
    <main><section id="home" class="page">Home page</section><section id="about" class="page" hidden>About page</section></main>
    <div id="counter"><button id="inc">+</button><span id="n">0</span></div>
    <ul id="items"></ul><input id="search" placeholder="search">"##;
    let (mut env, mut host) = setup(html);
    run(
        &mut env,
        &mut host,
        r#"
        'use strict';
        const $ = sel => document.querySelector(sel);
        const $$ = sel => Array.from(document.querySelectorAll(sel));
        // Router via hashchange
        function show(id) {
          $$('.page').forEach(p => p.hidden = p.id !== id);
          $$('#nav a').forEach(a => a.classList.toggle('active', a.getAttribute('href') === '#' + id));
        }
        window.addEventListener('hashchange', () => show(location.hash.slice(1) || 'home'));
        // Counter with closures and dataset
        let n = 0;
        $('#inc').addEventListener('click', () => { n++; $('#n').textContent = String(n); $('#inc').dataset.count = n; });
        // List rendering with template literals + event delegation
        const data = ['alpha', 'beta', 'gamma', 'delta'];
        const items = $('#items');
        function renderItems(filter = '') {
          items.innerHTML = data.filter(d => d.includes(filter)).map((d, i) => `<li data-i="${i}" class="item">${d.toUpperCase()}</li>`).join('');
        }
        renderItems();
        items.addEventListener('click', e => {
          const li = e.target.closest('li.item');
          if (li) li.classList.toggle('selected');
        });
        $('#search').addEventListener('input', e => renderItems(e.target.value));
        // Async flow
        window.asyncDone = false;
        (async () => { await new Promise(r => setTimeout(r, 5)); await null; window.asyncDone = true; })();
        // Map/Set/JSON/regex
        const m = new Map([['a', 1]]); m.set('b', 2);
        window.summary = JSON.stringify({ keys: [...m.keys()], ok: /^al/.test(data[0]), n: data.length });
    "#,
    );
    let inc = env.doc.element_by_id("inc").unwrap();
    for _ in 0..3 {
        host.dispatch_event(&mut env, inc, "click", EventInit::simple(true, true));
    }
    let out = run(&mut env, &mut host, "console.log($('#n').textContent, $('#inc').dataset.count, window.summary, document.querySelectorAll('li.item').length)");
    assert_eq!(out[0], r#"3 3 {"keys":["a","b"],"ok":true,"n":4} 4"#);
    // Hash navigation from script queues hashchange (a task, so a listener
    // that sets the hash again cannot recurse) and routes; setting the
    // current fragment again does not navigate.
    let out = run(&mut env, &mut host, "window.hc = 0; addEventListener('hashchange', () => { hc++; location.hash = location.hash; }); location.hash = '#about'; location.hash = '#about'; console.log(hc)");
    assert_eq!(out[0], "0");
    let now = env.now;
    host.run_timers(&mut env, now);
    let out = run(&mut env, &mut host, "console.log($('#about').hidden, $('#home').hidden, $('#nav a.active').textContent, hc)");
    assert_eq!(out[0], "false true About 1");
    // Delegated click.
    let lis: Vec<NodeId> = env.doc.descendants(0).filter(|&n| env.doc.is_element(n, "li")).collect();
    host.dispatch_event(&mut env, lis[2], "click", EventInit::simple(true, true));
    let out = run(&mut env, &mut host, "console.log($$('li.selected').map(l => l.textContent).join())");
    assert_eq!(out[0], "GAMMA");
    // Input event filtering.
    let search = env.doc.element_by_id("search").unwrap();
    env.doc.set_attr(search, "value", Some("a"));
    host.dispatch_event(&mut env, search, "input", EventInit { bubbles: true, cancelable: false, detail: Some(EventDetail::Input { data: Some("a".into()), input_type: "insertText".into(), is_composing: false, target_range: None }) });
    let out = run(&mut env, &mut host, "console.log($$('li.item').map(l => l.textContent).join())");
    assert_eq!(out[0], "ALPHA,BETA,GAMMA,DELTA");
    env.doc.set_attr(search, "value", Some("et"));
    host.dispatch_event(&mut env, search, "input", EventInit::simple(true, false));
    let out = run(&mut env, &mut host, "console.log($$('li.item').map(l => l.textContent).join())");
    assert_eq!(out[0], "BETA");
    env.now = 2000.0;
    host.run_timers(&mut env, 2000.0);
    let out = run(&mut env, &mut host, "console.log(window.asyncDone)");
    assert_eq!(out[0], "true");
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// Run a module script (inline, at the document URL) and return its
/// console.log lines plus the result.
fn run_module(env: &mut MockEnv, host: &mut ScriptHost, src: &str) -> (Vec<String>, Result<(), String>) {
    let before = env.logs.len();
    let url = env.url.to_string();
    let r = host.run_script(env, src, &url, true);
    host.run_jobs(env);
    let logs = env.logs[before..].iter().filter(|(l, _)| l == "log").map(|(_, m)| m.clone()).collect();
    (logs, r)
}

#[test]
fn external_module_entry_is_shared_by_cycles_dynamic_imports_and_repeated_tags() {
    let (mut env, mut host) = setup("<body></body>");
    let entry = "https://example.test/dir/entry.js";
    // Only the dependencies have responses. Fetching the entry again would fail.
    for (name, body) in [
        ("cycle", "import { key } from './entry.js'; export const check = value => value === key;"),
        ("part", "export { key } from './entry.js';"),
    ] {
        env.fetches.insert(format!("https://example.test/dir/{name}.js"), (200, "text/javascript".into(), body.into()));
    }
    let source = r#"
        import { check } from './cycle.js';
        export const key = {};
        globalThis.loads = (globalThis.loads || 0) + 1;
        globalThis.staticMatch = check(key);
        import('./part.js').then(m => globalThis.dynamicMatch = m.key === key);
    "#;
    for _ in 0..2 {
        host.run_external_module(&mut env, source, entry).unwrap();
    }
    let out = run(&mut env, &mut host, "console.log(loads, staticMatch, dynamicMatch)");
    assert_eq!(out, ["1 true true"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn module_entry_keys_keep_inline_scripts_queries_and_documents_separate() {
    for _ in 0..2 {
        let (mut env, mut host) = setup("<body></body>");
        for suffix in ["?a", "?b", "?a"] {
            let url = format!("https://example.test/dir/bundle.js{suffix}");
            host.run_external_module(&mut env, "globalThis.n = (globalThis.n || 0) + 1;", &url).unwrap();
        }
        run_module(&mut env, &mut host, "globalThis.n += 10;").1.unwrap();
        run_module(&mut env, &mut host, "globalThis.n += 100;").1.unwrap();
        assert_eq!(run(&mut env, &mut host, "console.log(n)"), ["112"]);
    }
}

#[test]
fn module_entry_cached_from_a_nonce_does_not_authorize_another_importer() {
    let html = r#"<head><meta http-equiv="Content-Security-Policy" content="script-src 'nonce-ok'">
        <script type="module" src="./entry.js" nonce="ok"></script></head>"#;
    let (mut env, mut host) = setup(html);
    let entry = "https://example.test/dir/entry.js";
    host.note_script_nonce(entry, find(&env, "script"), &env.doc);
    host.run_external_module(&mut env, "export const key = {};", entry).unwrap();
    let (_, result) = run_module(&mut env, &mut host, "import './entry.js';");
    assert!(result.unwrap_err().contains("Content Security Policy"));
}

#[test]
fn blob_module_policy_applies_to_script_elements_imports_and_worklets() {
    for (policy, expected) in [("'self'", "0 error blocked blocked"), ("blob:", "1 load loaded loaded")] {
        let html = format!(r#"<head><meta http-equiv="Content-Security-Policy" content="script-src {policy}"></head><body></body>"#);
        let (mut env, mut host) = setup(&html);
        run(&mut env, &mut host, r#"
            globalThis.loads = 0;
            const url = URL.createObjectURL(new Blob(['globalThis.loads += 1;'], {type: 'text/javascript'}));
            const script = document.createElement('script');
            script.type = 'module';
            script.src = url;
            script.onload = () => globalThis.tagResult = 'load';
            script.onerror = () => globalThis.tagResult = 'error';
            document.body.appendChild(script);
            import(url).then(() => globalThis.importResult = 'loaded', () => globalThis.importResult = 'blocked');
            CSS.paintWorklet.addModule(url).then(() => globalThis.workletResult = 'loaded', () => globalThis.workletResult = 'blocked');
        "#);
        drain_timers(&mut env, &mut host, 1100.0);
        assert_eq!(run(&mut env, &mut host, "console.log(loads, tagResult, importResult, workletResult)"), [expected], "{policy}");
    }
}

#[test]
fn blob_module_cached_from_a_nonce_checks_the_next_importer() {
    let html = r#"<head><meta http-equiv="Content-Security-Policy" content="script-src 'nonce-ok'"></head><body></body>"#;
    let (mut env, mut host) = setup(html);
    let out = run(&mut env, &mut host, r#"
        const url = URL.createObjectURL(new Blob(['globalThis.loaded = true;'], {type: 'text/javascript'}));
        const script = document.createElement('script');
        script.type = 'module';
        script.setAttribute('nonce', 'ok');
        script.src = url;
        document.body.appendChild(script);
        console.log(url);
    "#);
    assert_eq!(run(&mut env, &mut host, "console.log(globalThis.loaded)"), ["true"]);
    let (_, result) = run_module(&mut env, &mut host, &format!("import '{}';", out[0]));
    assert!(result.unwrap_err().contains("Content Security Policy"));
}

#[test]
fn blob_module_elements_check_integrity_and_mime_before_caching() {
    // A local script with no declared type keeps the existing local URL behavior.
    for (mime, integrity, expected) in [
        ("", "", "1 load"),
        ("text/plain", "", "0 error"),
        ("text/javascript", "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=", "0 error"),
        ("text/javascript", "sha256-JtiA8lrcW1ofF/5iSz33+j3/INucoJHQ9AkD4gbW3hI=", "1 load"),
    ] {
        let (mut env, mut host) = setup("<body></body>");
        let out = run(&mut env, &mut host, &format!(r#"
            globalThis.loads = 0;
            const script = document.createElement('script');
            script.type = 'module';
            script.src = URL.createObjectURL(new Blob(['globalThis.loads += 1;'], {{type: '{mime}'}}));
            script.setAttribute('integrity', '{integrity}');
            script.onload = () => console.log(loads, 'load');
            script.onerror = () => console.log(loads, 'error');
            document.body.appendChild(script);
        "#));
        assert_eq!(out, [expected], "{mime} {integrity}");
    }
}

#[test]
fn module_script_with_relative_imports() {
    let (mut env, mut host) = setup("<div id=out></div>");
    env.fetches.insert("https://example.test/dir/lib/util.js".into(), (200, "text/javascript".into(), "import { x } from '../shared.js'; export const greet = n => 'hi ' + n + ' ' + x; export default 7;".into()));
    env.fetches.insert("https://example.test/dir/shared.js".into(), (200, "text/javascript".into(), "export let x = 'shared'; export function setX(v) { x = v; }".into()));
    let (out, r) = run_module(
        &mut env,
        &mut host,
        "import d, { greet } from './lib/util.js'; import { setX } from './shared.js';\n\
         console.log(greet('mod'), d, this === undefined, typeof window.greet);\n\
         setX('changed'); console.log(greet('again'));\n\
         console.log(import.meta.url, import.meta.resolve('./lib/x.js'));\n\
         import('./lib/util.js').then(ns => console.log('dynamic', ns.default));\n\
         import('./nope.js').catch(e => console.log(e.name + ': ' + e.message));",
    );
    assert!(r.is_ok(), "{r:?} {:?}", env.logs);
    assert_eq!(out[0], "hi mod shared 7 true undefined");
    assert_eq!(out[1], "hi again changed");
    assert_eq!(out[2], "https://example.test/dir/page.html?q=1#frag https://example.test/dir/lib/x.js");
    assert!(out.contains(&"dynamic 7".to_string()), "{out:?}");
    assert!(out.contains(&"TypeError: Failed to fetch dynamically imported module: https://example.test/dir/nope.js".to_string()), "{out:?}");

    // A failing static import is logged with the specifier and URL.
    let (_, r) = run_module(&mut env, &mut host, "import { y } from './missing.js';");
    assert!(r.is_err());
    let errors = env.errors();
    assert!(errors.iter().any(|e| e.contains("\"./missing.js\"") && e.contains("https://example.test/dir/missing.js")), "{errors:?}");
    // Missing export → SyntaxError naming the module and export.
    let (_, r) = run_module(&mut env, &mut host, "import { nothing } from './shared.js';");
    assert!(r.unwrap_err().contains("SyntaxError: The requested module './shared.js' does not provide an export named 'nothing'"));

    // Dynamically inserted module scripts run through the same loader (and cache).
    let out = run(
        &mut env,
        &mut host,
        "const s = document.createElement('script'); s.type = 'module'; s.textContent = \"import d from './lib/util.js'; console.log('inserted', d);\"; document.body.appendChild(s);",
    );
    assert_eq!(out, vec!["inserted 7".to_string()]);
}

#[test]
fn import_maps_resolve_bare_specifiers() {
    let html = r#"<script type="importmap">{"imports":{"lodash":"/vendor/lodash.js","lib/":"./libs/"},"scopes":{"/dir/scoped/":{"lodash":"/vendor/lodash2.js"}}}</script><p>x</p>"#;
    let (mut env, mut host) = setup(html);
    env.fetches.insert("https://example.test/vendor/lodash.js".into(), (200, "text/javascript".into(), "export default 'lodash1';".into()));
    env.fetches.insert("https://example.test/vendor/lodash2.js".into(), (200, "text/javascript".into(), "export default 'lodash2';".into()));
    env.fetches.insert("https://example.test/dir/libs/a.js".into(), (200, "text/javascript".into(), "export const a = 'A';".into()));
    env.fetches.insert("https://example.test/dir/scoped/m.js".into(), (200, "text/javascript".into(), "import l from 'lodash'; export default l;".into()));
    let (out, r) = run_module(&mut env, &mut host, "import l from 'lodash'; import { a } from 'lib/a.js'; import s from './scoped/m.js'; console.log(l, a, s, import.meta.resolve('lodash'));");
    assert!(r.is_ok(), "{r:?} {:?}", env.logs);
    assert_eq!(out, vec!["lodash1 A lodash2 https://example.test/vendor/lodash.js".to_string()]);

    let (_, r) = run_module(&mut env, &mut host, "import x from 'not-mapped';");
    let e = r.unwrap_err();
    assert!(e.contains(r#"TypeError: Failed to resolve module specifier "not-mapped". Relative references must start with either "/", "./", or "../"."#), "{e}");

    // The embedder can install a map explicitly.
    let (mut env, mut host) = setup("<p>x</p>");
    env.fetches.insert("https://example.test/pkg/index.js".into(), (200, "text/javascript".into(), "export const v = 'pkg';".into()));
    host.set_import_map(r#"{"imports":{"pkg":"https://example.test/pkg/index.js"}}"#).unwrap();
    let (out, r) = run_module(&mut env, &mut host, "import { v } from 'pkg'; console.log(v);");
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(out, vec!["pkg".to_string()]);
    assert!(host.set_import_map("not json").is_err());
    // A map merged after resolutions were cached still applies.
    host.set_import_map(r#"{"imports":{"pkg2":"https://example.test/pkg/index.js","pkg":"https://example.test/ignored.js"}}"#).unwrap();
    let (out, r) = run_module(&mut env, &mut host, "console.log(import.meta.resolve('pkg2'), import.meta.resolve('pkg'));");
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(out, vec!["https://example.test/pkg/index.js https://example.test/pkg/index.js".to_string()]);
}

#[test]
fn an_import_map_entry_that_matches_decides() {
    let (mut env, mut host) = setup("<p>x</p>");
    host.set_import_map(r#"{"imports":{
        "lib/":"/lib/", "lib/none/":null, "lib/none/but/":"/but/", "lib/number":7, "lib/bad/":"https://:bad:/", "lib/flat/":"/flat",
        "gone":"/gone.js", "data:text/":"/lib/", "blob:x/":"/lib/", "data:text/whole":"/whole.js", "https://example.test/old/":"/new/"},
        "scopes":{"/dir/":{"gone":null}}}"#).unwrap();
    for (specifier, expected) in [
        ("lib/a.js", "https://example.test/lib/a.js"),
        ("lib/b/../a.js", "https://example.test/lib/a.js"),
        // Out of the prefix, also when it comes back.
        ("lib/..", "TypeError"),
        ("lib/../a.js", "TypeError"),
        ("lib/b/../../a.js", "TypeError"),
        ("lib//", "TypeError"),
        ("lib/../lib/a.js", "https://example.test/lib/a.js"),
        // No fallback to a shorter prefix or an outer scope.
        ("lib/none/x", "TypeError"),
        ("lib/none/but/x", "https://example.test/but/x"),
        ("lib/number", "TypeError"),
        ("lib/bad/x", "TypeError"),
        ("lib/flat/x", "TypeError"),
        ("lib/flat/", "TypeError"),
        ("gone", "TypeError"),
        // Prefixes are for special schemes.
        ("data:text/javascript,1", "data:text/javascript,1"),
        ("blob:x/y", "blob:x/y"),
        ("data:text/whole", "https://example.test/whole.js"),
        ("https://example.test/old/a.js", "https://example.test/new/a.js"),
        ("../old/a.js", "https://example.test/new/a.js"),
    ] {
        let (out, r) = run_module(&mut env, &mut host, &format!("let r; try {{ r = import.meta.resolve('{specifier}'); }} catch (e) {{ r = e.name; }} console.log(r);"));
        assert!(r.is_ok(), "{r:?}");
        assert_eq!(out, [expected], "{specifier}");
    }
}

#[test]
fn json_and_css_modules() {
    let (mut env, mut host) = setup("<p>x</p>");
    env.fetches.insert("https://example.test/dir/data.json".into(), (200, "application/json".into(), r#"{"a":[1,2],"name":"data"}"#.into()));
    env.fetches.insert("https://example.test/dir/s.css".into(), (200, "text/css".into(), "p { color: red }".into()));
    env.fetches.insert("https://example.test/dir/bad.json".into(), (200, "application/json".into(), "{nope".into()));
    let (out, r) = run_module(
        &mut env,
        &mut host,
        "import data from './data.json' with { type: 'json' }; import sheet from './s.css' with { type: 'css' };\nconsole.log(data.a.length, data.name, typeof sheet);",
    );
    assert!(r.is_ok(), "{r:?} {:?}", env.logs);
    assert_eq!(out, vec!["2 data object".to_string()]);
    let (_, r) = run_module(&mut env, &mut host, "import bad from './bad.json' with { type: 'json' };");
    assert!(r.unwrap_err().contains("SyntaxError"));
}

#[test]
fn custom_element_constructors_run() {
    let mut env = MockEnv::new("<html><body><x-old></x-old></body></html>");
    let mut host = ScriptHost::new(&mut env);
    host.run_script(
        &mut env,
        r#"
        const log = [];
        const priv = new WeakMap();
        class XEl extends HTMLElement {
          static get observedAttributes() { return ['src']; }
          #secret = 41;
          constructor() { super(); this.delegate = { connect: () => log.push('connect:' + this.localName) }; priv.set(this, 1); }
          connectedCallback() { this.delegate.connect(); log.push('secret:' + (this.#secret + 1)); }
          attributeChangedCallback(n, o, v) { log.push('attr:' + n + '=' + v); }
        }
        document.querySelector('x-old').setAttribute('src', 'a.html');
        customElements.define('x-old', XEl);
        customElements.define('x-new', class extends XEl {});
        const made = document.createElement('x-new');
        log.push('made:' + (made instanceof XEl) + ':' + priv.has(made) + ':' + (typeof made.delegate));
        document.body.appendChild(made);
        const viaNew = new XEl();
        log.push('new:' + (viaNew instanceof HTMLElement) + ':' + viaNew.localName);
        window.result = log.join(',');
        "#,
        "t.js",
        false,
    )
    .unwrap();
    let out = host.eval_for_console(&mut env, "result");
    assert_eq!(out, "'attr:src=a.html,connect:x-old,secret:42,made:true:true:object,connect:x-new,secret:42,new:true:x-old'");
}

#[test]
fn dommatrix_meta_and_node_classes() {
    let mut env = MockEnv::new(r#"<html><head><meta name="theme" content="dark"></head><body></body></html>"#);
    let mut host = ScriptHost::new(&mut env);
    host.run_script(
        &mut env,
        r#"
        const m = new DOMMatrix('translate(10px, 20px) scale(2)');
        const p = m.transformPoint({ x: 1, y: 1 });
        const inv = m.inverse().multiply(m);
        const meta = document.querySelector('meta');
        window.result = [m.toString(), p.x + ',' + p.y, inv.isIdentity, new DOMMatrix().is2D, typeof CDATASection.prototype, typeof ProcessingInstruction, meta.name + '=' + meta.content].join('|');
        "#,
        "t.js",
        false,
    )
    .unwrap();
    assert_eq!(host.eval_for_console(&mut env, "result"), "'matrix(2, 0, 0, 2, 10, 20)|12,22|true|true|object|function|theme=dark'");
}

#[test]
fn inner_html_on_script_is_raw_text() {
    let mut env = MockEnv::new("<html><head></head><body></body></html>");
    let mut host = ScriptHost::new(&mut env);
    host.run_script(
        &mut env,
        r#"
        const s = document.createElement('script');
        s.innerHTML = 'for (var r = 0; r < 3; r++) { window.count = (window.count || 0) + 1 } window.amp = 1 && 2;';
        document.head.appendChild(s);
        const t = document.createElement('textarea');
        t.innerHTML = 'a &amp; <b>b</b>';
        window.result = [window.count, window.amp, t.value, typeof DocumentType].join('|');
        "#,
        "t.js",
        false,
    )
    .unwrap();
    assert_eq!(host.eval_for_console(&mut env, "result"), "'3|2|a & <b>b</b>|function'");
}

#[test]
fn body_onload_attribute_is_the_window_load_handler() {
    // Acid3 starts from `<body onload="update()">`.
    let (mut env, mut host) = setup(r#"<body onload="window.loaded = (window.loaded || 0) + 1; window.evType = event.type"><p>x</p></body>"#);
    run(&mut env, &mut host, "window.loaded = 0;");
    host.document_ready(&mut env);
    let out = run(&mut env, &mut host, "console.log(window.loaded, window.evType)");
    assert_eq!(out[0], "1 load");
}

#[test]
fn node_iterator_starts_at_root_and_table_dom_api() {
    let (mut env, mut host) = setup(r#"<div id="r"><b>x</b><i>y</i></div>"#);
    let out = run(&mut env, &mut host, r#"
        const it = document.createNodeIterator(document.getElementById('r'), NodeFilter.SHOW_ELEMENT, null, true);
        const seq = [it.nextNode(), it.nextNode(), it.nextNode(), it.nextNode(), it.previousNode(), it.previousNode()].map((n) => n ? n.tagName : 'null');
        const t = document.createElement('table');
        const cap = t.createCaption(), th = t.createTHead(), tf = t.createTFoot();
        const r1 = t.insertRow(0); const r2 = th.insertRow(0);
        console.log(seq.join(','), t.caption === cap, t.tHead === th, t.tFoot === tf, t.rows.length, t.rows[0] === r2, r1.rowIndex, r1.sectionRowIndex, t.tBodies.length);
        t.deleteCaption(); t.deleteTHead(); t.deleteTFoot();
        console.log(t.childNodes.length, !!t.caption);
    "#);
    assert_eq!(out[0], "DIV,B,I,null,I,B true true true 2 true 1 0 1");
    assert_eq!(out[1], "1 false");
}

fn sleep_ms(_realm: &mut rabbithole_js::Realm, _this: rabbithole_js::Value, args: &[rabbithole_js::Value]) -> rabbithole_js::JsResult<rabbithole_js::Value> {
    let ms = args.first().and_then(|v| v.as_number()).unwrap_or(0.0);
    std::thread::sleep(std::time::Duration::from_millis(ms as u64));
    Ok(rabbithole_js::Value::Undefined)
}

fn timeouts(env: &MockEnv) -> usize {
    env.errors().iter().filter(|e| e.contains("Script execution timed out")).count()
}

/// Run timers due at `now` until none is left due (yielded runs included).
fn drain_timers(env: &mut MockEnv, host: &mut ScriptHost, now: f64) -> usize {
    env.now = now;
    let mut calls = 0;
    while host.next_due().map(|d| d <= now).unwrap_or(false) && calls < 50 {
        host.run_timers(env, now);
        host.run_jobs(env);
        calls += 1;
    }
    calls
}

#[test]
fn runaway_timer_is_stopped_alone() {
    let (mut env, mut host) = setup("<div></div>");
    host.realm().set_task_budget(Some(std::time::Duration::from_millis(150)));
    run(&mut env, &mut host, r#"
        window.log = [];
        setTimeout(() => log.push('a'), 0);
        setTimeout(() => { while (true) {} }, 0);
        setTimeout(() => { Promise.resolve().then(() => log.push('micro')); log.push('c'); }, 0);
        setTimeout(() => { try { while (true) {} } finally { log.push('finally runs'); } }, 0);
        setTimeout(() => log.push('d'), 0);
    "#);
    let t = std::time::Instant::now();
    drain_timers(&mut env, &mut host, 2000.0);
    assert!(t.elapsed() < std::time::Duration::from_secs(5));
    let out = run(&mut env, &mut host, "console.log(log.join(','))");
    // The first expiry is an ordinary exception: `finally` runs; uncaught,
    // it ends that timer's task only.
    assert_eq!(out[0], "a,c,micro,finally runs,d");
    assert_eq!(timeouts(&env), 2, "{:?}", env.errors());
    assert_eq!(host.watchdog_expiry_count(), 2);
    assert_eq!(host.watchdog_abort_count(), 0);
}

#[test]
fn timer_may_catch_the_timeout_and_carry_on() {
    let (mut env, mut host) = setup("<div></div>");
    host.realm().set_task_budget(Some(std::time::Duration::from_millis(100)));
    run(&mut env, &mut host, r#"
        window.log = [];
        setTimeout(() => { try { while (true) {} } catch (e) { log.push('caught ' + e.name); } finally { log.push('finally'); } log.push('went on'); }, 0);
        setTimeout(() => log.push('next'), 0);
    "#);
    drain_timers(&mut env, &mut host, 2000.0);
    let out = run(&mut env, &mut host, "console.log(log.join(','))");
    assert_eq!(out[0], "caught Error,finally,went on,next");
    assert_eq!(timeouts(&env), 0, "{:?}", env.errors());
    assert_eq!((host.watchdog_expiry_count(), host.watchdog_abort_count()), (1, 0));
}

#[test]
fn each_timer_gets_its_own_budget_and_soft_error() {
    let (mut env, mut host) = setup("<div></div>");
    host.realm().set_task_budget(Some(std::time::Duration::from_millis(100)));
    run(&mut env, &mut host, r#"
        window.log = [];
        for (let i = 0; i < 2; i++) setTimeout(() => { try { while (true) {} } catch (e) { log.push('caught' + i); } }, 0);
    "#);
    drain_timers(&mut env, &mut host, 2000.0);
    let out = run(&mut env, &mut host, "console.log(log.join(','))");
    assert_eq!(out[0], "caught0,caught1");
    assert_eq!((host.watchdog_expiry_count(), host.watchdog_abort_count()), (2, 0));
}

#[test]
fn page_swallowing_the_timeout_is_hard_stopped_after_the_grace_period() {
    let (mut env, mut host) = setup("<div></div>");
    host.realm().set_task_budget(Some(std::time::Duration::from_millis(100)));
    run(&mut env, &mut host, r#"
        window.log = [];
        setTimeout(() => { try { for (;;) { try { while (true) {} } catch (e) {} } } finally { log.push('finally must not run'); } }, 0);
        setTimeout(() => log.push('after'), 0);
    "#);
    let t = std::time::Instant::now();
    drain_timers(&mut env, &mut host, 2000.0);
    assert!(t.elapsed() < std::time::Duration::from_secs(5), "{:?}", t.elapsed());
    let out = run(&mut env, &mut host, "console.log(log.join(','))");
    assert_eq!(out[0], "after");
    assert_eq!(timeouts(&env), 1, "{:?}", env.errors());
    assert_eq!((host.watchdog_expiry_count(), host.watchdog_abort_count()), (1, 1));
}

#[test]
fn swallowing_microtask_loop_is_bounded() {
    let (mut env, mut host) = setup("<div></div>");
    host.realm().set_task_budget(Some(std::time::Duration::from_millis(100)));
    run(&mut env, &mut host, r#"
        window.log = [];
        function loop() { try { for (;;) {} } catch (e) {} Promise.resolve().then(loop); }
        setTimeout(() => { loop(); }, 0);
        setTimeout(() => log.push('after'), 0);
    "#);
    let t = std::time::Instant::now();
    drain_timers(&mut env, &mut host, 2000.0);
    assert!(t.elapsed() < std::time::Duration::from_secs(8), "{:?}", t.elapsed());
    let out = run(&mut env, &mut host, "console.log(log.join(','))");
    assert_eq!(out[0], "after");
    assert!(host.watchdog_expiry_count() >= 1);
    assert!(host.watchdog_expiry_count() >= host.watchdog_abort_count());
    assert!(host.watchdog_abort_count() >= 1, "the swallowing loop was hard-stopped");
}

#[test]
fn runaway_listener_does_not_stop_the_next_one() {
    let (mut env, mut host) = setup("<div id=d></div>");
    host.realm().set_task_budget(Some(std::time::Duration::from_millis(150)));
    run(&mut env, &mut host, r#"
        window.log = [];
        const d = document.getElementById('d');
        d.addEventListener('click', () => { while (true) {} });
        d.addEventListener('click', () => log.push('second'));
        // A runaway loop of nested dispatches must not restart its budget.
        d.addEventListener('ping', () => {});
        setTimeout(() => { for (;;) d.dispatchEvent(new Event('ping')); }, 0);
        setTimeout(() => log.push('after'), 0);
    "#);
    let div = find(&env, "div");
    host.realm().begin_task();
    host.dispatch_event(&mut env, div, "click", EventInit::simple(true, true));
    host.run_jobs(&mut env);
    let t = std::time::Instant::now();
    drain_timers(&mut env, &mut host, 2000.0);
    assert!(t.elapsed() < std::time::Duration::from_secs(3));
    let out = run(&mut env, &mut host, "console.log(log.join(','))");
    assert_eq!(out[0], "second,after");
    assert_eq!(timeouts(&env), 2, "{:?}", env.errors());
}

#[test]
fn long_timer_runs_yield_and_resume() {
    let (mut env, mut host) = setup("<div></div>");
    {
        let realm = host.realm();
        let g = realm.global();
        realm.define_method(g, "sleepMs", 1, sleep_ms);
    }
    run(&mut env, &mut host, r#"
        window.done = 0;
        for (let i = 0; i < 6; i++) setTimeout(() => { sleepMs(40); done++; }, 0);
    "#);
    env.now = 2000.0;
    host.run_timers(&mut env, 2000.0);
    let first = run(&mut env, &mut host, "console.log(done)")[0].parse::<u32>().unwrap();
    assert!((1..6).contains(&first), "ran {first} timers in one slice");
    assert!(host.next_due().unwrap() <= 2000.0, "the rest stay due");
    drain_timers(&mut env, &mut host, 2000.0);
    let out = run(&mut env, &mut host, "console.log(done)");
    assert_eq!(out[0], "6");
    assert_eq!(timeouts(&env), 0);
}

#[test]
fn doctype_node_compat_mode_and_xml_documents() {
    let (mut env, mut host) = setup(r#"<!DOCTYPE HTML PUBLIC "-//W3C//DTD HTML 4.01//EN" "http://www.w3.org/TR/html4/strict.dtd"><p>x</p>"#);
    let out = run(&mut env, &mut host, r#"
        const dt = document.firstChild;
        console.log(dt.nodeType, dt.name, dt.publicId, dt === document.doctype, document.compatMode, dt.textContent, dt.nextSibling === document.documentElement);
        const doctype = document.implementation.createDocumentType('html', '-//W3C//DTD XHTML 1.0 Strict//EN', 'x');
        const doc = document.implementation.createDocument('http://www.w3.org/1999/xhtml', 'html', doctype);
        doc.documentElement.appendChild(doc.createElementNS('http://www.w3.org/1999/xhtml', 'head'));
        doc.documentElement.appendChild(doc.createElementNS('http://www.w3.org/1999/xhtml', 'body'));
        const t = doc.createElementNS('http://www.w3.org/1999/xhtml', 'title');
        doc.documentElement.firstChild.appendChild(t);
        t.textContent = 'Sparrow';
        doc.body.appendChild(doc.createElementNS('http://www.w3.org/1999/xhtml', 'form'));
        console.log(String(doc), doctype.ownerDocument === doc, doc.firstChild === doctype, doc.title, doc.forms.length, doc.documentElement.tagName);
        let code = 0;
        // Doctype names are only checked for whitespace, NUL and '>' (whatwg/dom#1079).
        document.implementation.createDocumentType('a:', '', '');
        try { document.implementation.createDocumentType('a:>', '', ''); } catch (e) { code = e.code === e.INVALID_CHARACTER_ERR && e.INVALID_ACCESS_ERR === 15 ? 5 : -1; }
        console.log(code);
    "#);
    assert_eq!(out[0], "10 html -//W3C//DTD HTML 4.01//EN true CSS1Compat null true");
    assert_eq!(out[1], "[object XMLDocument] true true Sparrow 1 html");
    assert_eq!(out[2], "5");
    let (mut env, mut host) = setup("<p>no doctype</p>");
    let out = run(&mut env, &mut host, "console.log(document.compatMode, document.doctype)");
    assert_eq!(out[0], "BackCompat null");
}

#[test]
fn document_children_are_validated_and_namespaces_kept() {
    let (mut env, mut host) = setup("<!doctype html><p>x</p>");
    let out = run(&mut env, &mut host, r#"
        const codes = [];
        const t = (f) => { try { f(); codes.push(0); } catch (e) { codes.push(e.code); } };
        t(() => document.appendChild(document.createElement('a')));
        t(() => document.appendChild(document.createTextNode('x')));
        t(() => document.body.appendChild(document.implementation.createDocumentType('html', '', '')));
        t(() => document.appendChild(document.createComment('ok')));
        t(() => document.createElementNS(null, 'd:iv'));
        t(() => document.createElementNS('http://example.com/', 'xmlns:test'));
        t(() => document.createElementNS('http://www.w3.org/2000/xmlns/', 'x:test'));
        t(() => document.createElementNS('http://www.w3.org/2000/xmlns/', 'xmlns:test'));
        t(() => document.createElementNS(null, ':div'));
        t(() => document.createElementNS(null, '0div'));
        const e = document.createElementNS('http://ns.example.com/', 'prefix:localName');
        console.log(codes.join(','), e.tagName, e.localName, e.prefix, e.namespaceURI, document.createElement('DIV').tagName);
    "#);
    assert_eq!(out[0], "3,3,3,0,14,14,14,0,5,5 prefix:localName localName prefix http://ns.example.com/ DIV");
}

#[test]
fn live_ranges_follow_mutations() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const p = document.createElement('p');
        p.appendChild(document.createTextNode('12345'));
        document.body.appendChild(p);
        const r = document.createRange();
        r.setEnd(document.body, 1);
        r.setStart(p.firstChild, 2);
        document.body.removeChild(p);
        const a = [r.collapsed, r.startContainer === document.body, r.startOffset, r.endOffset];
        // insertNode splits the text node; the range keeps the inserted node.
        const q = document.createElement('p');
        const t1 = document.createTextNode('12345'), t2 = document.createTextNode('ABCDE');
        q.appendChild(t1); q.appendChild(t2); document.body.appendChild(q);
        const r2 = document.createRange();
        r2.setStart(t1, 2); r2.setEnd(t1, 3);
        r2.insertNode(t2);
        const b = [q.childNodes.length, t1.data, q.childNodes[2].data, r2.toString()];
        // extractContents moves fully contained nodes.
        const h = document.createElement('h1');
        const x1 = document.createTextNode('Hello '), em = document.createElement('em'), x2 = document.createTextNode('Wonderful'), x3 = document.createTextNode(' Kitty');
        em.appendChild(x2); h.appendChild(x1); h.appendChild(em); h.appendChild(x3);
        document.body.appendChild(h);
        const r3 = document.createRange();
        r3.setStart(x2, 6); r3.setEnd(h, 3);
        const f = r3.extractContents();
        const c = [f.childNodes[0].firstChild.data, f.childNodes[1] === x3, h.textContent, r3.startContainer === h, r3.startOffset];
        let code = 0;
        try { r3.setEndBefore(document); } catch (e) { code = e.code === e.INVALID_NODE_TYPE_ERR ? 24 : -1; }
        console.log(a.join(','), b.join(','), c.join(','), code);
    "#);
    assert_eq!(out[0], "true,true,0,0 3,12,345,ABCDE3 ful,true,Hello Wonder,true,2 24");
}

#[test]
fn live_ranges_identical_character_data_still_replaces_offsets() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const t = document.body.appendChild(document.createTextNode('A😀éZ'));
        const r = document.createRange();
        r.setStart(t, 2); r.setEnd(t, 3);
        const sel = getSelection();
        sel.removeAllRanges(); sel.addRange(r);
        t.replaceData(1, 2, '😀');
        console.log('span', t.data, r.startOffset, r.endOffset, sel.anchorOffset, sel.focusOffset);
        for (const key of ['data', 'nodeValue', 'textContent']) {
            r.setStart(t, 1); r.setEnd(t, 5);
            t[key] = t[key];
            console.log(key, r.collapsed, r.startOffset, r.endOffset, sel.isCollapsed);
        }
        const c = document.createComment('é•');
        r.setStart(c, 1); r.setEnd(c, 2);
        c.data = c.data;
        console.log('comment', c.data, r.startOffset, r.endOffset);
    "#);
    assert_eq!(out, [
        "span A😀éZ 1 1 1 1", "data true 0 0 true",
        "nodeValue true 0 0 true", "textContent true 0 0 true", "comment é• 0 0",
    ]);
}

#[test]
fn live_ranges_normalize_preserves_utf16_selection_and_observer_records() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const p = document.body.appendChild(document.createElement('p'));
        const empty = p.appendChild(document.createTextNode(''));
        const a = p.appendChild(document.createTextNode('A😀'));
        p.appendChild(document.createTextNode(''));
        const b = p.appendChild(document.createTextNode('é•'));
        const c = p.appendChild(document.createTextNode('Z'));
        const r = document.createRange();
        r.setStart(a, 2); r.setEnd(b, 1);
        const indices = document.createRange();
        indices.setStart(p, 3); indices.setEnd(p, 4);
        const sel = getSelection();
        sel.removeAllRanges(); sel.addRange(r);
        const observer = new MutationObserver(() => {});
        observer.observe(p, { subtree: true, characterData: true, characterDataOldValue: true, childList: true });
        p.normalize();
        console.log('text', p.childNodes.length, p.firstChild === a, a.data, empty.parentNode === null, b.data, c.data);
        console.log('range', r.startContainer === a, r.endContainer === a, r.startOffset, r.endOffset);
        console.log('indices', indices.startContainer === a, indices.endContainer === a, indices.startOffset, indices.endOffset);
        console.log('selection', sel.anchorNode === a, sel.focusNode === a, sel.anchorOffset, sel.focusOffset);
        const records = observer.takeRecords();
        console.log('records', records.map(x => x.type).join(','), records[1].target === a, records[1].oldValue === 'A😀');
        // A later split and merge must retain code-unit offsets, too.
        sel.setBaseAndExtent(a, 4, a, 2);
        const tail = a.splitText(3);
        console.log('split', a.data, tail.data, r.startContainer === a, r.endContainer === tail, r.endOffset);
        console.log('backward split', sel.anchorNode === tail, sel.focusNode === a, sel.anchorOffset, sel.focusOffset, sel.direction);
        p.normalize();
        console.log('merged', r.startOffset, r.endOffset, r.endContainer === a);
        console.log('backward merged', sel.anchorNode === a, sel.focusNode === a, sel.anchorOffset, sel.focusOffset, sel.direction);
    "#);
    assert_eq!(out, [
        "text 1 true A😀é•Z true é• Z", "range true true 2 4",
        "indices true true 3 5", "selection true true 2 4",
        "records childList,characterData,childList,childList,childList true true",
        "split A😀 é•Z true true 1", "backward split true true 1 2 backward",
        "merged 2 4 true", "backward merged true true 4 2 backward",
    ]);
}

#[test]
fn normalize_respects_text_receiver_empty_nodes_and_cdata_boundaries() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const p = document.createElement('p');
        const a = p.appendChild(document.createTextNode('A'));
        const b = p.appendChild(document.createTextNode('B'));
        a.normalize();
        console.log('receiver', p.childNodes.length, a.data, b.data);
        const empty = p.insertBefore(document.createTextNode(''), a);
        p.normalize();
        console.log('empty', p.childNodes.length, p.firstChild === a, a.data, empty.parentNode === null, b.data);
        const xml = new DOMParser().parseFromString('<root/>', 'text/xml');
        const root = xml.documentElement;
        const x = root.appendChild(xml.createTextNode('é'));
        const cdata = root.appendChild(xml.createCDATASection(''));
        const y = root.appendChild(xml.createTextNode('•'));
        root.normalize();
        console.log('cdata', root.childNodes.length, x.data, cdata.parentNode === root, cdata.nodeType, y.data);
    "#);
    assert_eq!(out, ["receiver 2 A B", "empty 1 true AB true B", "cdata 3 é true 4 •"]);
}

#[test]
fn character_data_substring_preserves_utf16_and_converts_unsigned_offsets() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const xml = new DOMParser().parseFromString('<root/>', 'text/xml');
        const nodes = [document.createTextNode('A😀é'), document.createComment('A😀é'),
            xml.createProcessingInstruction('pi', 'A😀é'), xml.createCDATASection('A😀é')];
        for (const n of nodes) {
            console.log('units', n.nodeType, n.substringData(1, 1).length,
                n.substringData(1, 1).charCodeAt(0), n.substringData(2, 1).charCodeAt(0));
            console.log('unsigned', n.substringData(4294967297, 4294967298),
                n.substringData(3, -1), n.substringData(Infinity, -1), n.substringData(0, 4294967296).length);
            const errors = [];
            for (const offset of [-1, 5, 4294967295]) {
                try { n.substringData(offset, 1); } catch (e) { errors.push(e.name); }
            }
            console.log('bounds', errors.join(','), n.data);
        }
        let order = '';
        try {
            nodes[0].substringData({valueOf() {order += 'o'; return -1;}}, {valueOf() {order += 'c'; return 1;}});
        } catch (e) { console.log('conversion', order, e.name); }
    "#);
    let mut expected = Vec::new();
    for kind in [3, 8, 7, 4] {
        expected.push(format!("units {kind} 1 55357 56832"));
        expected.push("unsigned 😀 é A😀é 0".to_string());
        expected.push("bounds IndexSizeError,IndexSizeError,IndexSizeError A😀é".to_string());
    }
    expected.push("conversion oc IndexSizeError".to_string());
    assert_eq!(out, expected);
}

#[test]
fn character_data_requires_arguments_before_conversion_or_mutation() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const xml = new DOMParser().parseFromString('<root/>', 'text/xml');
        const nodes = [document.createTextNode('é•'), document.createComment('é•'),
            xml.createProcessingInstruction('pi', 'é•'), xml.createCDATASection('é•')];
        for (const n of nodes) {
            const r = document.createRange(); r.selectNodeContents(n);
            const observer = new MutationObserver(() => {});
            observer.observe(n, {characterData: true});
            let converted = false;
            const offset = {valueOf() {converted = true; return 0;}};
            const calls = [() => n.appendData(), () => n.insertData(offset), () => n.deleteData(offset),
                () => n.replaceData(offset, 1), () => n.substringData(), () => n.substringData(offset)];
            const errors = calls.map(f => {try {f(); return 'missing';} catch (e) {return e.name;}});
            console.log(n.nodeType, errors.join(','), converted, n.data, r.startOffset, r.endOffset, observer.takeRecords().length);
        }
        const t = document.createTextNode('x');
        try { t.splitText(); } catch (e) { console.log('split', e.name, t.data); }
    "#);
    let mut expected = Vec::new();
    for kind in [3, 8, 7, 4] {
        expected.push(format!("{kind} TypeError,TypeError,TypeError,TypeError,TypeError,TypeError false é• 0 2 0"));
    }
    expected.push("split TypeError x".to_string());
    assert_eq!(out, expected);
}

#[test]
fn character_data_null_conversion_and_native_editing_ignore_method_overrides() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const xml = new DOMParser().parseFromString('<root/>', 'text/xml');
        const nodes = [document.createTextNode('x'), document.createComment('x'),
            xml.createProcessingInstruction('pi', 'x'), xml.createCDATASection('x')];
        for (const n of nodes) {
            n.data = null;
            const dataNull = n.length;
            n.data = undefined;
            const dataUndefined = n.data;
            n.nodeValue = null;
            const nodeNull = n.length;
            n.nodeValue = undefined;
            console.log('nulls', n.nodeType, dataNull, dataUndefined, nodeNull, n.length);
            n.appendData(null);
            n.insertData(0, undefined);
            console.log('methods', n.data);
            n.data = 'ab';
            n.replaceData = () => { throw new Error('overridden replaceData'); };
            n.insertData(1, null); n.deleteData(1, 4);
            console.log('native', n.data);
        }
        const p = document.createElement('p');
        const cd = CharacterData.prototype;
        const calls = [() => Object.getOwnPropertyDescriptor(cd, 'data').get.call(p),
            () => Object.getOwnPropertyDescriptor(cd, 'data').set.call(p, 'x'),
            () => Object.getOwnPropertyDescriptor(cd, 'length').get.call(p),
            () => cd.appendData.call(p, 'x'), () => cd.insertData.call(p, 0, 'x'),
            () => cd.deleteData.call(p, 0, 1), () => cd.replaceData.call(p, 0, 1, 'x'),
            () => cd.substringData.call(p, 0, 1), () => Text.prototype.splitText.call(document.createComment('x'), 0)];
        console.log('brands', calls.map(f => {try {f(); return false;} catch (e) {return e instanceof TypeError;}}).join(','));
    "#);
    let mut expected = Vec::new();
    for kind in [3, 8, 7, 4] {
        expected.push(format!("nulls {kind} 0 undefined 0 0"));
        expected.push("methods undefinednull".to_string());
        expected.push("native ab".to_string());
    }
    expected.push("brands true,true,true,true,true,true,true,true,true".to_string());
    assert_eq!(out, expected);
}

#[test]
fn range_comparisons_convert_unsigned_short_and_long_arguments() {
    let (mut env, mut host) = setup("<body>abcdef</body>");
    let out = run(&mut env, &mut host, r#"
        const t = document.body.firstChild;
        const a = document.createRange(), b = document.createRange();
        a.setStart(t, 1); a.setEnd(t, 4);
        b.setStart(t, 2); b.setEnd(t, 5);
        for (const base of [0, 65536, 4294967296, -65536]) {
            console.log('short', [0, 1, 2, 3].map(how => a.compareBoundaryPoints(base + how, b)).join(','));
        }
        console.log('strings', a.compareBoundaryPoints('1', b), a.compareBoundaryPoints({valueOf() {return 65537;}}, b));
        console.log('nonfinite', [NaN, Infinity, -Infinity].map(how => a.compareBoundaryPoints(how, b)).join(','));
        for (const offset of [4294967297, -4294967295, Infinity, NaN, '2', 4294967301]) {
            console.log('point', a.comparePoint(t, offset), a.isPointInRange(t, offset));
        }
        const errors = [];
        for (const offset of [-1, 4294967295]) {
            for (const method of ['comparePoint', 'isPointInRange']) {
                try { a[method](t, offset); } catch (e) { errors.push(e.name); }
            }
        }
        console.log('negative', errors.join(','));
        const foreign = document.implementation.createHTMLDocument('other').createRange();
        const precedence = [];
        for (const how of [4, 65540, -1, 0]) {
            try { a.compareBoundaryPoints(how, foreign); } catch (e) { precedence.push(e.name); }
        }
        console.log('precedence', precedence.join(','));
    "#);
    assert_eq!(out, [
        "short -1,1,-1,-1", "short -1,1,-1,-1", "short -1,1,-1,-1", "short -1,1,-1,-1",
        "strings 1 1", "nonfinite -1,-1,-1", "point 0 true", "point 0 true",
        "point -1 false", "point -1 false", "point 0 true", "point 1 false",
        "negative IndexSizeError,IndexSizeError,IndexSizeError,IndexSizeError",
        "precedence NotSupportedError,NotSupportedError,NotSupportedError,WrongDocumentError",
    ]);
}

#[test]
fn range_boundary_argument_errors_do_not_change_ranges_or_coerce_missing_arguments() {
    let (mut env, mut host) = setup("<body>abcdef</body>");
    let out = run(&mut env, &mut host, r#"
        const t = document.body.firstChild;
        const r = document.createRange(); r.setStart(t, 1); r.setEnd(t, 4);
        let conversions = 0;
        const value = {valueOf() {conversions++; return 0;}};
        const missing = [() => r.setStart(t), () => r.setEnd(t), () => r.comparePoint(t),
            () => r.isPointInRange(t), () => r.compareBoundaryPoints(value)];
        console.log('missing', missing.map(f => {try {f(); return false;} catch (e) {return e instanceof TypeError;}}).join(','), conversions);
        const invalid = [() => r.setStart(t, 1n), () => r.setEnd(t, 1n),
            () => r.comparePoint(t, 1n), () => r.isPointInRange(t, 1n), () => r.compareBoundaryPoints(0n, r),
            () => r.compareBoundaryPoints(Symbol(), r), () => r.compareBoundaryPoints(0, {}),
            () => r.comparePoint({}, 0), () => r.isPointInRange({}, 0)];
        console.log('types', invalid.map(f => {try {f(); return false;} catch (e) {return e instanceof TypeError;}}).join(','));
        console.log('unchanged', r.startContainer === t, r.endContainer === t, r.startOffset, r.endOffset);
    "#);
    assert_eq!(out, [
        "missing true,true,true,true,true 0", "types true,true,true,true,true,true,true,true,true",
        "unchanged true true 1 4",
    ]);
}

#[test]
fn node_iterator_survives_removal_by_its_filter() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const b = document.body;
        const [t1, t2, t3, t4] = [1, 2, 3, 4].map((i) => b.appendChild(document.createElement('t' + i)));
        const seen = [];
        let removing = null;
        const it = document.createNodeIterator(b, NodeFilter.SHOW_ELEMENT, (n) => { seen.push(n.tagName); if (n === removing) { b.removeChild(n); removing = null; return 2; } return 1; });
        it.nextNode(); it.nextNode(); it.nextNode(); it.nextNode(); it.nextNode();
        removing = t4;
        const prev = it.previousNode();
        console.log(prev && prev.tagName, seen.join(','), it.referenceNode.tagName, it.pointerBeforeReferenceNode);
    "#);
    assert_eq!(out[0], "T3 BODY,T1,T2,T3,T4,T4,T3 T3 true");
}

#[test]
fn input_value_and_checkedness_are_separate_from_attributes() {
    let (mut env, mut host) = setup("<form><input name=a value=def><input type=checkbox id=c checked><input type=radio name=r id=r1><input type=radio name=r id=r2></form>");
    let out = run(&mut env, &mut host, r#"
        const i = document.createElement('input');
        i.type = 'text'; i.value = 'test';
        const a = document.querySelector('[name=a]');
        a.value = 'typed';
        const c = document.getElementById('c');
        c.checked = false;
        const r1 = document.getElementById('r1'), r2 = document.getElementById('r2');
        r1.checked = true;
        r2.setAttribute('checked', 'checked');
        console.log(i.hasAttribute('value'), i.value, a.value, a.defaultValue, a.getAttribute('value'), c.checked, c.hasAttribute('checked'), r1.checked, r2.checked,
            document.querySelectorAll(':checked').length);
        document.forms[0].reset();
        console.log(a.value, c.checked, r1.checked, r2.checked);
    "#);
    assert_eq!(out[0], "false test typed def def false true true false 1");
    assert_eq!(out[1], "def true false true");
}

#[test]
fn document_open_write_close_replaces_the_document() {
    let (mut env, mut host) = setup("<!doctype html><p>x</p>");
    let out = run(&mut env, &mut host, r#"
        const doc = document.implementation.createHTMLDocument('t');
        doc.open();
        doc.write('<!DOCTYPE HTML PUBLIC "-//W3C//DTD HTML 4.0 Transitional//EN"><title></title><span></span>');
        doc.close();
        console.log(doc.childNodes.length, doc.firstChild.publicId, doc.compatMode, doc.body.firstChild.tagName);
    "#);
    assert_eq!(out[0], "2 -//W3C//DTD HTML 4.0 Transitional//EN BackCompat SPAN");
}

#[test]
fn load_event_connected_elements_capture_at_ancestors_and_document_not_window() {
    let (mut env, mut host) = setup("<section id=outer><script id=resource type=text/plain></script><img id=image></section>");
    run(&mut env, &mut host, r#"
        window.loadPath=[];window.loadPathsHaveWindow=[];
        window.addEventListener('load',()=>loadPath.push('window'),true);
        document.addEventListener('load',e=>{loadPath.push('document:'+e.target.id+':'+e.eventPhase);loadPathsHaveWindow.push(e.composedPath().includes(window));},true);
        document.getElementById('outer').addEventListener('load',e=>loadPath.push('ancestor:'+e.target.id+':'+e.eventPhase),true);
        for(const id of ['resource','image'])document.getElementById(id).addEventListener('load',e=>loadPath.push(id+':'+e.eventPhase));
    "#);
    let resource = env.doc.element_by_id("resource").unwrap();
    host.dispatch_event(&mut env, resource, "load", EventInit::simple(false, false));
    let out = run(&mut env, &mut host, r#"
        document.getElementById('image').dispatchEvent(new Event('load'));
        console.log(loadPath.join(','));console.log(loadPathsHaveWindow.join(','));
    "#);
    assert_eq!(out, ["document:resource:1,ancestor:resource:1,resource:2,document:image:1,ancestor:image:1,image:2", "false,false"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn load_event_dispatched_at_document_stops_before_window_even_if_bubbling() {
    let (mut env, mut host) = setup("<p>document load</p>");
    let out = run(&mut env, &mut host, r#"
        const order=[];
        window.addEventListener('load',()=>order.push('window-capture'),true);
        window.addEventListener('load',()=>order.push('window-bubble'));
        document.addEventListener('load',e=>order.push('document-capture:'+e.eventPhase),true);
        document.addEventListener('load',e=>order.push('document-bubble:'+e.eventPhase));
        const event=new Event('load',{bubbles:true,composed:true});
        document.dispatchEvent(event);
        console.log(order.join(','));
        console.log(event.target===document);
    "#);
    assert_eq!(out, ["document-capture:2,document-bubble:2", "true"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn load_event_direct_window_dispatch_keeps_window_capture_and_target_listeners() {
    let (mut env, mut host) = setup("<p>window load</p>");
    run(&mut env, &mut host, r#"
        window.loadCapture=0;window.loadBubble=0;window.loadDocument=0;window.loadTrusted=false;window.loadTarget=false;
        window.addEventListener('load',e=>{loadCapture++;loadTrusted=e.isTrusted;loadTarget=e.target===window&&e.currentTarget===window&&e.eventPhase===2&&e.composedPath().length===1;},true);
        window.addEventListener('load',()=>loadBubble++);
        document.addEventListener('load',()=>loadDocument++,true);
    "#);
    host.dispatch_window_event(&mut env, "load");
    let out = run(&mut env, &mut host, "console.log(loadCapture,loadBubble,loadDocument,loadTrusted,loadTarget)");
    assert_eq!(out, ["1 1 0 true true"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn load_event_exception_preserves_other_event_capture_and_case_sensitive_types() {
    let (mut env, mut host) = setup("<div id=outer><span id=target>target</span></div>");
    let out = run(&mut env, &mut host, r#"
        const path=[];
        window.addEventListener('probe',e=>path.push('window:'+e.eventPhase),true);
        document.addEventListener('probe',e=>path.push('document:'+e.eventPhase),true);
        document.getElementById('outer').addEventListener('probe',e=>path.push('ancestor:'+e.eventPhase),true);
        const target=document.getElementById('target');
        target.addEventListener('probe',e=>path.push('target:'+e.eventPhase));
        target.dispatchEvent(new Event('probe'));
        let upper=0;window.addEventListener('LOAD',()=>upper++,true);
        target.dispatchEvent(new Event('LOAD'));
        console.log(path.join(','),upper);
    "#);
    assert_eq!(out, ["window:1,document:1,ancestor:1,target:2 1"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn load_event_resource_rearms_do_not_amplify_a_window_ready_callback() {
    let (mut env, mut host) = setup("<script id=resource type=text/plain></script>");
    let before = run(&mut env, &mut host, r#"
        window.readyRearms=0;window.readyFinished=0;window.resourceWindowLoads=0;window.readyResult='';
        function whenComplete(callback){
          if(document.readyState!=='complete')addEventListener('load',()=>{readyRearms++;whenComplete(callback);},true);
          else setTimeout(callback);
        }
        addEventListener('load',()=>resourceWindowLoads++,true);
        whenComplete(()=>{readyFinished++;readyResult=document.readyState;});
        const resource=document.getElementById('resource');
        for(let i=0;i<8;i++)resource.dispatchEvent(new Event('load'));
        console.log(document.readyState,readyRearms,readyFinished,resourceWindowLoads);
    "#);
    // Eight unrelated resource loads must not be mistaken for Window.load.
    // The old path predicts 255 rearms and 256 pending readiness callbacks.
    host.document_ready(&mut env);
    host.run_timers(&mut env, 2000.0);
    host.run_jobs(&mut env);
    let after = run(&mut env, &mut host, "console.log(readyRearms,readyFinished,resourceWindowLoads,readyResult)");
    eprintln!("resource-load ready fixture before={before:?}, after={after:?}");
    assert_eq!(before, ["loading 0 0 0"]);
    assert_eq!(after, ["1 1 1 complete"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// `atob` is Infra's forgiving-base64 decode: whitespace and final padding
/// are optional, anything else outside the standard alphabet throws.
#[test]
fn atob_is_forgiving_base64() {
    let (mut env, mut host) = setup("<html><body></body></html>");
    let out = run(&mut env, &mut host, r#"
        const t = (s) => { try { return JSON.stringify(atob(s)); } catch (e) { return e.name; } };
        console.log(['YQ', 'YQ=', 'YQ==', ' Y Q\n=\t= ', 'YWJj', 'YWI', 'YQ===', 'Y', 'YQ==YQ==', '_-8', 'YQ=a', 'YW I', '/w=='].map(t).join(' '));
        console.log([...atob('/+7d')].map(c => c.charCodeAt(0)).join(','));
    "#);
    assert!(out.contains(&r#""a" InvalidCharacterError "a" "a" "abc" "ab" InvalidCharacterError InvalidCharacterError InvalidCharacterError InvalidCharacterError InvalidCharacterError InvalidCharacterError "ÿ""#.to_string()), "{out:?}");
    assert!(out.contains(&"255,238,221".to_string()), "{out:?}");
}

/// NodeList and HTMLCollection expose `length` as a prototype accessor,
/// like other interface attributes: scripts that capture native getters
/// (`Object.getOwnPropertyDescriptor(HTMLCollection.prototype, 'length').get`)
/// call them on collections later.
#[test]
fn collection_length_is_a_prototype_accessor() {
    let (mut env, mut host) = setup("<p>a</p><p>b</p><div></div>");
    let out = run(&mut env, &mut host, r#"
        const hc = Object.getOwnPropertyDescriptor(HTMLCollection.prototype, 'length');
        const nl = Object.getOwnPropertyDescriptor(NodeList.prototype, 'length');
        console.log(typeof hc.get, typeof nl.get, hc.get.call(document.getElementsByTagName('p')), nl.get.call(document.querySelectorAll('p, div')));
        console.log(document.getElementsByTagName('p').length, document.body.childNodes.length);
        try { hc.get.call({}); console.log('no error'); } catch (e) { console.log(e.name); }
    "#);
    assert_eq!(out, ["function function 2 3", "2 3", "TypeError"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// Window attributes are accessors on the global object, so scripts can
/// capture their native getters.
#[test]
fn window_attributes_are_accessors() {
    let (mut env, mut host) = setup("<p>a</p>");
    let out = run(&mut env, &mut host, r#"
        const names = ['closed', 'history', 'navigator', 'localStorage', 'sessionStorage', 'opener'];
        console.log(names.map(n => typeof Object.getOwnPropertyDescriptor(window, n).get).join(' '));
        const closed = Object.getOwnPropertyDescriptor(window, 'closed').get;
        console.log(closed.call(window), Object.getOwnPropertyDescriptor(window, 'navigator').get.call(window) === navigator);
        window.opener = 5;
        console.log(window.opener, typeof Object.getOwnPropertyDescriptor(window, 'opener').value);
    "#);
    assert_eq!(out, ["function function function function function function", "false true", "5 number"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// Storage named properties follow WebIDL legacy platform object rules:
/// prototype properties shadow stored keys, assignment always stores,
/// symbols are ordinary properties, IDL arguments are converted.
#[test]
fn storage_named_properties() {
    let (mut env, mut host) = setup("<p>a</p>");
    let out = run(&mut env, &mut host, r#"
        const s = localStorage; s.clear();
        Storage.prototype.x = 'proto';
        s.x = 'v';
        console.log(s.x, s.getItem('x'), Object.getOwnPropertyDescriptor(s, 'x'));
        delete Storage.prototype.x;
        console.log(s.x, JSON.stringify(Object.getOwnPropertyDescriptor(s, 'x')));
        Object.defineProperty(s, 'd', { value: { toString() { return 'dv'; } } });
        console.log(s.getItem('d'), Reflect.defineProperty(s, 'e', { get() {} }));
        const k = Symbol('k'); s[k] = 'sym';
        console.log(s[k], s.getItem(String(k.description)), s.length, Object.keys(s).join());
        Object.defineProperty(s, k, { value: 1, configurable: false });
        console.log(delete s[k], s[k]);
        console.log(s.key(0x100000000) !== null, s.key(-1));
        try { s.getItem(); } catch (e) { console.log(e.name); }
        try { s.setItem('a'); } catch (e) { console.log(e.name); }
        delete s.x; console.log('x' in s, s.length);
    "#);
    assert_eq!(out, ["proto v undefined", "v {\"value\":\"v\",\"writable\":true,\"enumerable\":true,\"configurable\":true}", "dv false", "sym null 2 d,x", "false 1", "true null", "TypeError", "TypeError", "false 1"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// DOM conformance details: ChildNode viable siblings, namespace lookup,
/// strict selector parsing, getElementsByTagNameNS, mutation record
/// siblings and replaceChildren's single record.
#[test]
fn dom_node_conformance_details() {
    let (mut env, mut host) = setup("<div id=p><b id=x></b><i id=y></i><u id=z></u></div>");
    let out = run(&mut env, &mut host, r#"
        const p = document.getElementById('p'), x = document.getElementById('x'), y = document.getElementById('y'), z = document.getElementById('z');
        x.after(y, z, 't');
        console.log(Array.from(p.childNodes).map(n => n.nodeName).join());
        const e = document.createElementNS('urn:a', 'pre:el');
        e.setAttributeNS('http://www.w3.org/2000/xmlns/', 'xmlns', 'urn:d');
        console.log(e.lookupNamespaceURI('pre'), e.lookupNamespaceURI(null), e.isDefaultNamespace('urn:d'), e.lookupPrefix('urn:a'), e.lookupNamespaceURI('xml'));
        for (const sel of [':example', '::example', 'div:not(:nope)']) { try { document.querySelector(sel); console.log('ok'); } catch (err) { console.log(err.name); } }
        console.log(document.querySelectorAll('[id="x"').length, document.querySelectorAll('::-webkit-scrollbar').length);
        try { document.querySelector(); } catch (err) { console.log(err.name); }
        const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg'); p.append(svg);
        console.log(document.getElementsByTagNameNS('http://www.w3.org/2000/svg', '*').length, document.getElementsByTagNameNS('*', 'B').length, document.createElementNS('http://www.w3.org/1999/xhtml', 'ABC').localName);
        const mo = new MutationObserver(() => {});
        mo.observe(p, { childList: true });
        y.remove();
        p.replaceChildren(x);
        const recs = mo.takeRecords();
        console.log(recs.length, recs[0].previousSibling.id, recs[0].nextSibling.id, recs[1].removedNodes.length, recs[1].addedNodes[0].id);
        console.log(Element.prototype[Symbol.unscopables].remove, Node.ELEMENT_NODE, Object.getOwnPropertyDescriptor(Node, 'ELEMENT_NODE').enumerable);
    "#);
    assert_eq!(out, ["B,I,U,#text", "urn:a urn:d true pre http://www.w3.org/XML/1998/namespace", "SyntaxError", "SyntaxError", "SyntaxError", "1 0", "TypeError", "1 0 ABC", "2 x z 4 x", "true 1 true"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn inserting_a_foreign_fragment_keeps_its_document_and_observer_identity() {
    let (mut env, mut host) = setup("<div id=target></div>");
    let out = run(&mut env, &mut host, r#"
        const source = document.implementation.createHTMLDocument();
        const target = document.querySelector('#target');
        for (const method of ['appendChild', 'insertBefore', 'replaceChildren']) {
            target.innerHTML = '<i></i>';
            const old = target.firstChild;
            const fragment = source.createDocumentFragment();
            const a = source.createElement('a');
            const b = source.createTextNode('b');
            fragment.append(a, b);
            const watcher = new MutationObserver(() => {});
            watcher.observe(fragment, { childList: true });
            watcher.observe(target, { childList: true });
            target[method](fragment, ...(method === 'insertBefore' ? [old] : []));
            const records = watcher.takeRecords();
            const [extraction, insertion] = records;
            console.log(method,
                fragment.ownerDocument === source, fragment.childNodes.length,
                a.ownerDocument === document, b.ownerDocument === document,
                a.parentNode === target, a.nextSibling === b,
                records.length, extraction.target === fragment,
                extraction.removedNodes.length, extraction.removedNodes[0] === a,
                extraction.removedNodes[1] === b, insertion.target === target,
                insertion.addedNodes[0] === a, insertion.addedNodes[1] === b,
                insertion.removedNodes[0] === old);
            watcher.disconnect();
        }
        const adopted = source.createDocumentFragment();
        const node = source.createElement('b');
        adopted.appendChild(node);
        console.log(document.adoptNode(adopted) === adopted,
                    adopted.ownerDocument === document,
                    adopted.firstChild === node, node.ownerDocument === document);
    "#);
    assert_eq!(out, [
        "appendChild true 0 true true true true 2 true 2 true true true true true false",
        "insertBefore true 0 true true true true 2 true 2 true true true true true false",
        "replaceChildren true 0 true true true true 2 true 2 true true true true true true",
        "true true true true",
    ]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn template_content_keeps_its_fragment_through_explicit_and_host_adoption() {
    let (mut env, mut host) = setup("<div></div>");
    let out = run(&mut env, &mut host, r#"
        const outer = document.createElement('template');
        const inner = document.createElement('template');
        const fragment = outer.content;
        const originalOwner = fragment.ownerDocument;
        const leaf = inner.content.appendChild(document.createElement('b'));
        const innerFragment = inner.content;
        fragment.appendChild(inner);
        console.log(originalOwner !== document, originalOwner.defaultView === null,
                    originalOwner.URL === 'about:blank', fragment.baseURI === 'about:blank',
                    document.createElement('template').content.ownerDocument === originalOwner,
                    inner.ownerDocument === originalOwner, inner.content === innerFragment,
                    inner.content.ownerDocument === originalOwner, leaf.ownerDocument === originalOwner);

        const other = document.implementation.createHTMLDocument();
        console.log(other.adoptNode(fragment) === fragment, outer.content === fragment,
                    fragment.ownerDocument === other, inner.ownerDocument === other);
        try { leaf.appendChild(outer); console.log('cycle allowed'); } catch (error) { console.log(error.name); }

        const third = document.implementation.createHTMLDocument();
        third.adoptNode(outer);
        const thirdOwner = third.createElement('template').content.ownerDocument;
        console.log(outer.ownerDocument === third, outer.content === fragment,
                    fragment.ownerDocument === thirdOwner, inner.ownerDocument === thirdOwner,
                    inner.content === innerFragment, leaf.ownerDocument === thirdOwner);

        const clone = outer.cloneNode(true);
        const imported = other.importNode(outer, true);
        const otherOwner = other.createElement('template').content.ownerDocument;
        console.log(clone.content !== fragment, clone.content.ownerDocument === thirdOwner,
                    clone.content.firstChild.content.firstChild.localName,
                    imported.ownerDocument === other, imported.content.ownerDocument === otherOwner,
                    imported.content.firstChild.content.firstChild.ownerDocument === otherOwner);
    "#);
    assert_eq!(out, [
        "true true true true true true true true true",
        "true true true true",
        "HierarchyRequestError",
        "true true true true true true",
        "true true b true true true",
    ]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn template_content_reflects_urls_against_its_actual_document() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const template = document.createElement('template');
        template.innerHTML = '<a href="relative.html"></a><img src="pic.png"><link href="theme.css"><form></form>';
        const [anchor, image, link, form] = template.content.children;
        anchor.hash = '#ignored';
        const missingAction = form.action;
        form.action = 'submit.html';
        console.log(template.content.baseURI, anchor.href, image.src, link.href, missingAction, form.action);
        document.body.appendChild(template.content);
        anchor.hash = '#live';
        console.log(anchor.href, image.src, link.href, form.action);
        form.action = '';
        console.log(form.action === document.URL);
    "#);
    assert_eq!(out, [
        "about:blank relative.html pic.png theme.css about:blank submit.html",
        "https://example.test/dir/relative.html#live https://example.test/dir/pic.png https://example.test/dir/theme.css https://example.test/dir/submit.html",
        "true",
    ]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn document_clone_separates_inherited_and_effective_base_urls() {
    let (mut env, mut host) = setup("<body></body>");
    let mut source = rabbithole_html::parse("<base href='sub/'>");
    source.url = Some("about:blank".into());
    source.fallback_base = Some("https://example.test/creator/".into());
    host.enter(&mut env, |realm| {
        let value = crate::document::new_aux_document_from(realm, source);
        realm.define_global("source", value);
    });
    let out = run(&mut env, &mut host, r#"
        const deep = source.cloneNode(true);
        const shallow = source.cloneNode(false);
        console.log(source.baseURI, deep.baseURI, shallow.baseURI);
        deep.querySelector('base').href = 'data:text/plain,ignored';
        const base = shallow.createElement('base');
        base.href = 'other/';
        shallow.appendChild(base);
        console.log(deep.baseURI, shallow.baseURI);
    "#);
    assert_eq!(out, [
        "https://example.test/creator/sub/ https://example.test/creator/sub/ https://example.test/creator/sub/",
        "https://example.test/creator/ https://example.test/creator/other/",
    ]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// Remove the last script reference without allocating more JS objects, so
/// that a collected object's slot cannot be reused before the assertion.
fn release_observer_global(host: &mut ScriptHost) -> rabbithole_js::ObjectId {
    let realm = host.realm();
    let global = rabbithole_js::Value::Object(realm.global());
    let id = realm.get_str(global, "testObserver").unwrap().as_object().unwrap();
    realm.define_global("testObserver", rabbithole_js::Value::Undefined);
    realm.gc();
    id
}

#[test]
fn observer_lifetime_disconnect_and_unregistered() {
    let (mut env, mut host) = setup("<div></div>");
    for ctor in ["MutationObserver", "PerformanceObserver"] {
        run(&mut env, &mut host, &format!("globalThis.testObserver = new {ctor}(() => {{}});"));
        let id = release_observer_global(&mut host);
        assert!(host.realm().heap.try_get_cached(id).is_none(), "{ctor} before observe");
    }
    run(&mut env, &mut host, r#"
        globalThis.testObserver = new MutationObserver(() => {});
        testObserver.observe(document.body, {childList: true});
        document.body.appendChild(document.createElement('b'));
        testObserver.disconnect();
    "#);
    let id = release_observer_global(&mut host);
    assert!(host.realm().heap.try_get_cached(id).is_none());
}

#[test]
fn observer_lifetime_live_target_and_delivery() {
    let (mut env, mut host) = setup("<div></div>");
    run(&mut env, &mut host, r#"
        globalThis.testObserver = new MutationObserver((records, observer) => {
            console.log(records[0].attributeName);
            observer.disconnect();
        });
        testObserver.observe(document.querySelector('div'), {attributes:true});
    "#);
    let id = release_observer_global(&mut host);
    assert!(host.realm().heap.try_get(id).is_some());
    assert_eq!(run(&mut env, &mut host, "document.querySelector('div').setAttribute('title', 'a')"), ["title"]);
    host.realm().gc();
    assert!(host.realm().heap.try_get_cached(id).is_none());
}

#[test]
fn observer_lifetime_transient_moved_subtree() {
    let (mut env, mut host) = setup("<div><span></span></div><p></p>");
    run(&mut env, &mut host, r#"
        globalThis.testObserver = new MutationObserver((records, observer) => {
            console.log(records.map(r => r.type).join(','));
            globalThis.testObserver = observer;
        });
        testObserver.observe(document.querySelector('div'), {attributes:true, subtree:true});
    "#);
    let id = release_observer_global(&mut host);
    assert!(host.realm().heap.try_get(id).is_some());
    assert_eq!(run(&mut env, &mut host, r#"
        var span = document.querySelector('span');
        document.querySelector('p').appendChild(span);
        span.setAttribute('title', 'before notification');
    "#), ["attributes"]);
    assert!(run(&mut env, &mut host, "span.setAttribute('title','after notification');testObserver.disconnect();").is_empty());
    assert_eq!(release_observer_global(&mut host), id);
    assert!(host.realm().heap.try_get_cached(id).is_none());
}

#[test]
fn observer_lifetime_performance_types() {
    let (mut env, mut host) = setup("<div></div>");
    run(&mut env, &mut host, r#"
        globalThis.testObserver = new PerformanceObserver((list, observer) => {
            console.log(list.getEntries()[0].name);
            observer.disconnect();
        });
        testObserver.observe({entryTypes:['mark']});
        testObserver.observe({entryTypes:['unsupported']});
    "#);
    let id = release_observer_global(&mut host);
    assert!(host.realm().heap.try_get(id).is_some());
    run(&mut env, &mut host, "performance.mark('observed')");
    host.run_timers(&mut env, 10000.0);
    assert!(env.logs.iter().any(|(_, msg)| msg == "observed"));
    host.realm().gc();
    assert!(host.realm().heap.try_get_cached(id).is_none());
}

#[test]
fn observer_lifetime_fragment_and_reregistration() {
    let (mut env, mut host) = setup("<div></div>");
    assert_eq!(run(&mut env, &mut host, r#"
        const frag = document.createDocumentFragment();
        const node = document.createElement('span');
        frag.appendChild(node);
        const obs = new MutationObserver(() => console.log('unexpected'));
        obs.observe(frag, {childList:true, attributes:true, subtree:true});
        document.body.appendChild(frag);
        node.setAttribute('title', 'before');
        console.log(obs.takeRecords().map(r => r.type).join(','));
        obs.observe(frag, {attributes:true, subtree:true});
        node.setAttribute('title', 'after');
        console.log(obs.takeRecords().length);
        obs.disconnect();
    "#), ["childList,attributes", "0"]);
}

#[test]
fn observer_lifetime_disconnect_during_delivery() {
    let (mut env, mut host) = setup("<div></div>");
    assert_eq!(run(&mut env, &mut host, r#"
        const first = new MutationObserver(() => { second.disconnect(); console.log('first'); });
        const second = new MutationObserver(() => console.log('second'));
        for (const obs of [first, second]) obs.observe(document.body, {attributes:true});
        document.body.setAttribute('title', 'changed');
    "#), ["first"]);
}

#[test]
fn observer_lifetime_microtask_order() {
    let (mut env, mut host) = setup("<div></div>");
    assert_eq!(run(&mut env, &mut host, r#"
        const div = document.querySelector('div');
        const observer = new MutationObserver(records => {
            console.log(records.map(r => r.attributeName).join(','));
            if (records[0].attributeName === 'id') div.setAttribute('title', 'next');
        });
        observer.observe(div, {attributes:true});
        Promise.resolve().then(() => console.log('first promise'));
        div.setAttribute('id', 'a');
        div.setAttribute('class', 'b');
        Promise.resolve().then(() => console.log('second promise'));
    "#), ["first promise", "id,class", "second promise", "title"]);
}

#[test]
fn submitting_an_invalid_form_sets_user_validity_and_stops() {
    let (mut env, mut host) = setup("<form id=f><input id=a required><input id=b><button id=s>go</button></form><form id=g novalidate><input required><button id=t>go</button></form>");
    let out = run(&mut env, &mut host, r#"
        let invalid = 0;
        document.getElementById('a').addEventListener('invalid', () => invalid++);
        document.getElementById('f').addEventListener('submit', () => console.log('submit event'));
        document.getElementById('s').click();
        console.log(invalid, document.querySelectorAll(':user-invalid').length, document.querySelectorAll(':user-valid').length);
        document.getElementById('t').click();
    "#);
    assert_eq!(out, vec!["1 1 1".to_string()]);
    // Only the novalidate form was submitted.
    assert_eq!(env.submitted.len(), 1);
}

/// Insert two external scripts that log `name` on run and `name load` or
/// `name error` on their events, then complete the downloads in `order`
/// (request index, whether it succeeds).
fn dynamic_script_run(prelude: &str, order: [(usize, bool); 2]) -> Vec<String> {
    let (mut env, mut host) = setup("<body></body>");
    env.background_requests = Some(Vec::new());
    let out = run(
        &mut env,
        &mut host,
        &format!(
            r#"
        for (const name of ['a', 'b']) {{
            const s = document.createElement('script');
            {prelude}
            s.src = name + '.js';
            s.onload = () => console.log(name + ' load');
            s.onerror = () => console.log(name + ' error');
            document.head.appendChild(s);
        }}
    "#
        ),
    );
    assert!(out.is_empty(), "{out:?}");
    let mut requests: Vec<_> = env.background_requests.take().unwrap().into_iter().map(Some).collect();
    assert_eq!(requests.len(), 2);
    let before = env.logs.len();
    for (i, ok) in order {
        let (req, tx) = requests[i].take().unwrap();
        let name = req.url.path.rsplit('/').next().unwrap().trim_end_matches(".js").to_string();
        let result = if ok {
            Ok(Response {
                from: None,
                url: req.url.clone(),
                opaque: false,
                status: 200,
                content_type: "application/javascript".into(),
                charset: None,
                headers: Vec::new(),
                body: format!("console.log('{name} run')").into_bytes(),
                status_text: None,
            })
        } else {
            Err("network error".to_string())
        };
        tx.send(result).unwrap();
        host.run_timers(&mut env, 2000.0);
        host.run_jobs(&mut env);
    }
    env.logs[before..].iter().filter(|(l, _)| l == "log").map(|(_, m)| m.clone()).collect()
}

#[test]
fn dynamic_scripts_finishing_after_the_poll_wait_for_their_resource_timings() {
    for (status, event) in [(200, "load"), (404, "error")] {
        let (mut env, mut host) = setup("<body></body>");
        env.background_requests = Some(Vec::new());
        run(&mut env, &mut host, r#"
            const s = document.createElement('script');
            window.events = [];
            s.src = 'delayed.js';
            s.onload = s.onerror = e => events.push(e.type + ' ' + performance.getEntriesByName(s.src).length);
            document.head.appendChild(s);
        "#);
        let (req, tx) = env.background_requests.take().unwrap().pop().unwrap();
        let name = req.url.to_string();

        // Simulate the network completing between the timing drain and the
        // script phase of a tick. The next drain will include this response.
        host.poll_script_fetches(None);
        host.deliver_resource_timings(&mut env, &[]);
        tx.send(Ok(Response {
            from: None,
            url: req.url, opaque: false, status, content_type: "application/javascript".into(),
            charset: None, headers: Vec::new(), body: Vec::new(), status_text: None,
        })).unwrap();
        host.run_timers_after_script_poll(&mut env, 2000.0);
        host.run_jobs(&mut env);
        assert_eq!(run(&mut env, &mut host, "console.log(events.length)"), ["0"]);

        host.poll_script_fetches(None);
        host.deliver_resource_timings(&mut env, &[ResourceTiming {
            name, initiator_type: "script", render_blocking: false,
            start_ms: 1999.0, response_ms: 2000.0, status, content_type: "application/javascript".into(), detail: None,
        }]);
        host.run_timers_after_script_poll(&mut env, 2001.0);
        host.run_jobs(&mut env);
        assert_eq!(run(&mut env, &mut host, "console.log(events.join())"), [format!("{event} 1")]);
    }
}

#[test]
fn simultaneous_dynamic_scripts_fire_load_before_the_next_script_runs() {
    let (mut env, mut host) = setup("<body></body>");
    env.background_requests = Some(Vec::new());
    run(&mut env, &mut host, r#"
        window.seen = [];
        for (const name of ['a', 'b']) {
            const s = document.createElement('script');
            s.src = name + '.js';
            s.onload = () => {
                seen.push(name + '=' + window.source);
                window.source = 'cleared';
            };
            document.head.appendChild(s);
        }
    "#);
    let requests = env.background_requests.take().unwrap();
    assert_eq!(requests.len(), 2);
    // Complete both before the next tick. Each handler must see its
    // own script's global even when the network delivers them together.
    for (req, tx) in requests {
        let name = req.url.path.rsplit('/').next().unwrap().trim_end_matches(".js");
        let body = format!("window.source = '{name}'").into_bytes();
        tx.send(Ok(Response {
            from: None,
            url: req.url, opaque: false, status: 200, content_type: "application/javascript".into(),
            charset: None, headers: Vec::new(), body, status_text: None,
        })).unwrap();
    }
    host.run_timers(&mut env, 2000.0);
    host.run_jobs(&mut env);
    assert_eq!(run(&mut env, &mut host, "console.log(seen.sort().join())"), ["a=a,b=b"]);
}

#[test]
fn async_false_scripts_run_in_insertion_order() {
    let out = dynamic_script_run("s.async = false;", [(1, true), (0, true)]);
    assert_eq!(out, ["a run", "a load", "b run", "b load"]);
}

#[test]
fn default_dynamic_scripts_run_in_completion_order() {
    let out = dynamic_script_run("", [(1, true), (0, true)]);
    assert_eq!(out, ["b run", "b load", "a run", "a load"]);
}

#[test]
fn script_async_flag_and_attribute() {
    let (mut env, mut host) = setup(r#"<script id="p">1</script><script id="q" async></script>"#);
    let out = run(
        &mut env,
        &mut host,
        r#"
        const s = document.createElement('script');
        console.log(s.async, s.hasAttribute('async'));
        s.async = false;
        console.log(s.async, s.hasAttribute('async'));
        s.async = true;
        console.log(s.async, s.getAttribute('async'));
        const t = document.createElement('script');
        t.setAttribute('async', '');
        console.log(t.async);
        t.removeAttribute('async');
        console.log(t.async);
        console.log(document.getElementById('p').async, document.getElementById('q').async);
    "#,
    );
    assert_eq!(out, ["true false", "false false", "true ", "true", "false", "false true"]);
}

#[test]
fn failed_ordered_script_does_not_block_the_next() {
    let out = dynamic_script_run("s.async = false;", [(1, true), (0, false)]);
    assert_eq!(out, ["a error", "b run", "b load"]);
}

#[test]
fn overflow_shorthand_and_scroll_properties_validate_and_serialize() {
    let (mut env, mut host) = setup(r#"<div id="d"></div>"#);
    let out = run(
        &mut env,
        &mut host,
        r#"
        const d = document.getElementById('d');
        d.style.overflowX = 'auto'; d.style.overflowY = 'hidden';
        console.log(d.style.overflow);
        d.style.overflow = 'scroll visible';
        console.log(d.style.overflow, d.style.overflowX, d.style.overflowY, d.getAttribute('style'));
        d.style.overflow = 'none';
        console.log(d.style.overflow);
        d.style.overflow = 'hidden hidden';
        console.log(d.style.overflow);
        d.style.scrollbarGutter = 'both-edges stable';
        console.log(d.style.scrollbarGutter);
        d.style.scrollbarGutter = 'auto stable';
        console.log(d.style.scrollbarGutter);
        for (const v of ['10px content-box', 'padding-box', 'border-box 0px', '-5px border-box', 'margin-box', '50px 50px', 'calc(100% - 5px)']) {
          d.style.overflowClipMargin = ''; d.style.overflowClipMargin = v;
          console.log(JSON.stringify(v), JSON.stringify(d.style.overflowClipMargin));
        }
    "#,
    );
    assert_eq!(out[0], "auto hidden");
    assert_eq!(out[1], "scroll visible scroll visible overflow: scroll visible;");
    assert_eq!(out[2], "scroll visible");
    assert_eq!(out[3], "hidden");
    assert_eq!(out[4], "stable both-edges");
    assert_eq!(out[5], "stable both-edges");
    assert_eq!(out[6], "\"10px content-box\" \"content-box 10px\"");
    assert_eq!(out[7], "\"padding-box\" \"0px\"");
    assert_eq!(out[8], "\"border-box 0px\" \"border-box\"");
    assert_eq!(out[9], "\"-5px border-box\" \"border-box -5px\"");
    assert_eq!(out[10], "\"margin-box\" \"\"");
    assert_eq!(out[11], "\"50px 50px\" \"\"");
    assert_eq!(out[12], "\"calc(100% - 5px)\" \"\"");
}


#[test]
fn device_pixel_ratio_follows_the_embedder_and_stays_replaceable() {
    let (mut env, mut host) = setup("<p>x</p>");
    assert_eq!(run(&mut env, &mut host, "console.log(devicePixelRatio)"), ["1"]);
    env.dpr = 2.625;
    let out = run(&mut env, &mut host, r#"
        console.log(window.devicePixelRatio);
        console.log(matchMedia('(min-resolution: 2dppx)').matches, matchMedia('(min-resolution: 3dppx)').matches);
        console.log(matchMedia('(-webkit-min-device-pixel-ratio: 2.5)').matches);
        window.devicePixelRatio = 7;
        console.log(window.devicePixelRatio, matchMedia('(min-resolution: 3dppx)').matches);
    "#);
    assert_eq!(out, ["2.625", "true false", "true", "7 false"]);
}

#[test]
fn media_query_lists_change_when_only_the_ratio_changes() {
    let (mut env, mut host) = setup("<p>x</p>");
    run(&mut env, &mut host, r#"
        window.log = [];
        window.mql = matchMedia('(min-resolution: 2dppx)');
        mql.addEventListener('change', e => log.push('change ' + e.matches));
        addEventListener('resize', () => log.push('resize'));
    "#);
    env.dpr = 2.0;
    host.dispatch_window_event(&mut env, "rh-mediachange");
    env.dpr = 1.0;
    host.dispatch_window_event(&mut env, "rh-mediachange");
    host.dispatch_window_event(&mut env, "rh-mediachange");
    assert_eq!(run(&mut env, &mut host, "console.log(log.join())"), ["change true,change false"]);
}

#[test]
fn inner_size_is_integral_and_screen_falls_back_to_the_viewport() {
    let (mut env, mut host) = setup("<p>x</p>");
    env.viewport = (411.428_55, 699.8);
    let probe = "console.log([innerWidth, innerHeight, outerWidth, outerHeight, visualViewport.width !== innerWidth, screen.width, screen.height, screen.availWidth, screen.availHeight].join())";
    assert_eq!(run(&mut env, &mut host, probe), ["411,700,411,700,true,411,700,411,700"]);
    env.screen = Some((412.0, 892.0));
    assert_eq!(run(&mut env, &mut host, probe), ["411,700,411,700,true,412,892,412,892"]);
}

#[test]
fn message_channel_tasks_do_not_inherit_the_nested_timer_delay() {
    let (mut env, mut host) = setup("<div></div>");
    host.document_ready(&mut env);
    run(&mut env, &mut host, r#"
        window.events = [];
        const {port1, port2} = new MessageChannel();
        port1.onmessage = e => {
            events.push(e.data);
            if (e.data < 11) port2.postMessage(e.data + 1);
            queueMicrotask(() => events.push('m'));
        };
        port2.postMessage(0);
    "#);
    assert_eq!(run(&mut env, &mut host, "console.log(events.length)")[0], "0");
    env.now = 1100.0;
    for _ in 0..15 { host.run_timers(&mut env, 1100.0); }
    assert_eq!(run(&mut env, &mut host, "console.log(events.join(''))")[0], "0m1m2m3m4m5m6m7m8m9m10m11m");
}

#[test]
fn message_channel_tasks_cannot_be_cancelled_by_clearing_timeout_ids() {
    let (mut env, mut host) = setup("<div></div>");
    host.document_ready(&mut env);
    run(&mut env, &mut host, r#"
        window.log = [];
        const before = setTimeout(()=>log.push('timer'), 0);
        const c = new MessageChannel();
        c.port1.onmessage = ({ data }) => log.push(data);
        c.port2.postMessage(42);
        const after = setTimeout(()=>log.push('timer'), 0);
        for(let id=before; id<=after; ++id) clearTimeout(id);
    "#);
    env.now = 1100.0;
    host.run_timers(&mut env, 1100.0);
    assert_eq!(run(&mut env, &mut host, "console.log(log.join(','))")[0], "42");
}

#[test]
fn page_timer_chains_keep_the_nested_delay_and_clear_timeout() {
    // Control for the message task tests above: page timers still clamp
    // from the sixth nesting level and clearTimeout still cancels them.
    let (mut env, mut host) = setup("<div></div>");
    host.document_ready(&mut env);
    run(&mut env, &mut host, r#"
        window.ticks = [];
        const step = n => { ticks.push(n); if (n < 11) setTimeout(() => step(n + 1), 0); };
        setTimeout(() => step(0), 0);
        window.cancelled = [];
        const id = setTimeout(() => cancelled.push('ran'), 0);
        clearTimeout(id);
    "#);
    env.now = 1100.0;
    for _ in 0..15 { host.run_timers(&mut env, 1100.0); }
    let ticks = run(&mut env, &mut host, "console.log(ticks.length)")[0].parse::<u32>().unwrap();
    assert!(ticks < 12, "a nested page timer chain must be clamped on a fixed clock, ran {ticks}");
    assert_eq!(run(&mut env, &mut host, "console.log(cancelled.length)")[0], "0");
    for i in 1..=40 {
        let t = 1100.0 + 5.0 * i as f64;
        env.now = t;
        host.run_timers(&mut env, t);
    }
    assert_eq!(run(&mut env, &mut host, "console.log(ticks.length)")[0], "12");
}
