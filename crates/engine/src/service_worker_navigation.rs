//! Controlled top-level GET navigation. Realms and reserved clients stay on the
//! Engine thread; embedders may send only the owned response to a loader thread.
use crate::{Engine, EngineError, Page, Viewport};
use rabbithole_dom::{Document, NodeId};
use rabbithole_gfx::Rect;
use rabbithole_net::{Request, Response, Url};
use rabbithole_script::HostEnv;
use rabbithole_style::ComputedStyle;
use std::rc::Rc;

/// No provisional Page or ScriptHost is created: existing worker realms only
/// need network, clocks and their own empty worker documents while navigating.
struct NavigationEnv<'a> {
    engine: &'a Engine,
    network_restrictions: rabbithole_net::local_network::Restrictions,
    doc: Document,
    url: Url,
    viewport: Viewport,
    console: Vec<(String, String)>,
}
impl NavigationEnv<'_> {
    /// Service workers belong to web origins.
    fn web_fetcher(&self) -> rabbithole_net::Fetcher {
        let mut fetcher = self.engine.loader.fetcher.clone();
        fetcher.local_files = rabbithole_net::LocalFiles::Refused;
        fetcher.restrict_local_network(self.network_restrictions);
        fetcher
    }
}
impl HostEnv for NavigationEnv<'_> {
    fn service_worker_registry(&self) -> Option<rabbithole_script::ServiceWorkerRegistry> { Some(self.engine.service_workers.clone()) }
    fn doc(&mut self) -> &mut Document { &mut self.doc }
    fn document_url(&self) -> Url { self.url.clone() }
    fn base_url(&self) -> Url { self.url.clone() }
    fn mark_dom_dirty(&mut self) {}
    fn ensure_layout(&mut self) {}
    fn node_rect(&mut self, _: NodeId) -> Option<Rect> { None }
    fn computed_style(&mut self, _: NodeId) -> Option<Rc<ComputedStyle>> { None }
    fn viewport(&self) -> (f32, f32) { (self.viewport.width, self.viewport.height) }
    fn scroll(&self) -> (f32, f32) { (0.0, 0.0) }
    fn set_scroll(&mut self, _: f32, _: f32) {}
    fn fetch(&mut self, request: Request) -> Result<Response, String> { self.web_fetcher().request(&request).map_err(|e| e.to_string()) }
    fn fetch_background(&mut self, request: Request) -> Option<std::sync::mpsc::Receiver<Result<Response, String>>> {
        if !request.url.is_http() { return None; }
        let fetcher = self.web_fetcher();
        let (tx, rx) = rabbithole_net::wake::wake_channel(fetcher.signal.as_ref());
        std::thread::spawn(move || { let _ = tx.send(fetcher.request(&request).map_err(|e| e.to_string())); });
        Some(rx)
    }
    fn media_fetcher(&mut self) -> Option<rabbithole_net::Fetcher> {
        Some(self.web_fetcher())
    }
    fn detached_fetcher(&mut self) -> Option<rabbithole_net::Fetcher> {
        let mut fetcher = self.web_fetcher();
        fetcher.timing = None;
        Some(fetcher)
    }
    fn network_signal(&self) -> Option<rabbithole_net::wake::NetworkSignal> { self.engine.loader.fetcher.signal.clone() }
    fn font_context(&mut self) -> Option<Rc<rabbithole_gfx::FontContext>> { Some(self.engine.fonts.clone()) }
    fn navigate(&mut self, _: Url, _: bool) {}
    fn cookies(&mut self, _url: &Url) -> String { String::new() }
    fn set_cookie(&mut self, _url: &Url, _: &str) {}
    fn storage_get(&mut self, _: bool, _: &str) -> Option<String> { None }
    fn storage_set(&mut self, _: bool, _: &str, _: Option<&str>) {}
    fn storage_keys(&mut self, _: bool) -> Vec<String> { Vec::new() }
    fn log(&mut self, level: &str, message: &str) {
        if self.engine.console_to_stderr { eprintln!("[js:{level}] {message}"); }
        self.console.push((level.into(), message.into()));
    }
    fn alert(&mut self, _: &str) {}
    fn confirm(&mut self, _: &str) -> bool { false }
    fn prompt(&mut self, _: &str, _: &str) -> Option<String> { None }
    fn user_agent(&self) -> String { self.engine.loader.fetcher.user_agent.clone() }
    fn accept_language(&self) -> String { self.engine.loader.fetcher.accept_language.clone() }
    fn title_changed(&mut self, _: &str) {}
    fn now_ms(&self) -> f64 { self.engine.start.elapsed().as_secs_f64() * 1000.0 }
    fn random_bytes(&mut self, bytes: &mut [u8]) -> std::io::Result<()> { crate::scripting::fill_random(bytes) }
    fn open_window(&mut self, _: Url, _: bool) {}
    fn focus_node(&mut self, _: Option<NodeId>) {}
    fn submit_form(&mut self, _: NodeId, _: Option<NodeId>) {}
}

pub(crate) fn load(engine: &mut Engine, url: Url, viewport: Viewport) -> Result<Option<Page>, EngineError> {
    if engine.frame_context.borrow().is_some() || !engine.scripting || !engine.service_workers.controls_navigation(&url) { return Ok(None); }
    let (navigation, console) = {
        let mut env = NavigationEnv { engine, network_restrictions: Default::default(), doc: Document::new(), url: url.clone(), viewport, console: Vec::new() };
        let navigation = engine.service_workers.navigate(&mut env, url, engine.loader.fetcher.timeout).map_err(EngineError::Fetch)?;
        (navigation, env.console)
    };
    let Some(navigation) = navigation else { return Ok(None) };
    engine.loader.retry_failed_images();
    let loaded = engine.loader.load_response(navigation.response, viewport);
    let mut page = engine.build_page_unscripted(loaded, viewport);
    if !page.frame_origin_sandboxed {
        page.script.service_worker_client = Some(navigation.client);
    }
    page.script.console.extend(console);
    engine.finish_page_load(&mut page);
    // A controlled Window is execution-ready even when its HTML has no script.
    // Adopt its reserved client before another worker can call clients.claim().
    engine.ensure_script_host(&mut page);
    Ok(Some(page))
}

/// A nonblocking navigation operation local to the Engine's owning thread.
pub struct PendingServiceWorkerNavigation {
    inner: rabbithole_script::ServiceWorkerNavigationHandle,
    pub(crate) network_restrictions: rabbithole_net::local_network::Restrictions,
    url: Url,
    viewport: Viewport,
    console: Vec<(String,String)>,
    dest: rabbithole_net::Destination,
    started: std::time::Instant,
}
impl PendingServiceWorkerNavigation {
    /// See [`rabbithole_script::ServiceWorkerNavigationHandle::redirected`].
    pub fn redirected(&self) -> Option<(&Url, rabbithole_net::ReferrerPolicy)> { self.inner.redirected() }

    /// When to poll it next (engine clock, ms).
    pub fn next_due(&self, now: f64) -> f64 { self.inner.next_due(now) }

    pub fn take_console(&mut self) -> Vec<(String,String)> { std::mem::take(&mut self.console) }

    /// The Resource Timing record of a frame navigation a worker answered,
    /// for the container that started it. Only the final response's headers
    /// are known, so a redirected one fails the timing allow check.
    pub(crate) fn report_to(&self, response: &Response, observer: &rabbithole_net::TimingObserver) {
        let redirected = response.url != self.url;
        let mut url_list = vec![self.url.clone()];
        if redirected { url_list.push(response.url.clone()); }
        let header = |name: &str| {
            let values: Vec<&str> = response.headers.iter().filter(|(k, _)| k == name).map(|(_, v)| v.as_str()).collect();
            (!values.is_empty()).then(|| values.join(", "))
        };
        let mut hop_timing_allow = vec![None; url_list.len()];
        hop_timing_allow[url_list.len() - 1] = header("timing-allow-origin");
        (observer.0)(rabbithole_net::TimingEvent {
            request_url: self.url.clone(), url: response.url.clone(), url_list, dest: self.dest,
            beacon: false, render_blocking: false, started: self.started, response_at: std::time::Instant::now(),
            status: response.status, response_type: "basic", redirected, content_type: response.content_type.clone(),
            content_disposition: header("content-disposition"), content_encoding: header("content-encoding").unwrap_or_default(),
            content_length: Some(response.body.len() as u64), hop_timing_allow,
            cors_request: false, cors_credentials: false, cors_headers: Vec::new(),
        });
    }
}
impl Engine {
    /// Returns None for unsupported methods, inactive scopes or disabled scripting.
    pub fn begin_service_worker_navigation(&self, request: Request, viewport: Viewport) -> Result<Option<PendingServiceWorkerNavigation>, EngineError> {
        if self.frame_context.borrow().is_some() || !self.scripting { return Ok(None); }
        let url = request.url.clone();
        let (dest, started) = (request.dest, std::time::Instant::now());
        self.service_workers.begin_navigation(request, self.loader.fetcher.timeout).map(|operation| operation.map(|mut inner| { inner.app_links = self.app_links; PendingServiceWorkerNavigation { inner, network_restrictions: Default::default(), url, viewport, console: Vec::new(), dest, started } })).map_err(EngineError::Fetch)
    }
    /// Pumps existing worker realms once, without waiting for network or timers.
    pub fn poll_service_worker_navigation(&self, navigation: &mut PendingServiceWorkerNavigation) -> std::task::Poll<Result<rabbithole_script::ServiceWorkerNavigation, EngineError>> {
        if !self.scripting { return std::task::Poll::Ready(Err(EngineError::Fetch("Scripting was disabled during navigation".into()))); }
        let mut env = NavigationEnv { engine: self, network_restrictions: navigation.network_restrictions, doc: Document::new(), url: navigation.url.clone(), viewport: navigation.viewport, console: Vec::new() };
        let result = navigation.inner.poll(&mut env).map(|result| result.map_err(EngineError::Fetch));
        navigation.console.extend(env.console);
        result
    }
    /// Bind only after the loader's matching generation becomes the real page.
    pub fn bind_service_worker_navigation_client(&self, page: &mut Page, client: rabbithole_script::ServiceWorkerClient) {
        if page.frame_origin_sandboxed || self.frame_isolation.is_some() && page.frame_scripts_disabled { return; }
        page.script.service_worker_client = Some(client);
        // The committed document owns its real client before deferred external
        // scripts arrive. Keep this realm when starting those scripts later.
        if page.script.host.is_none() {
            let host = self.new_script_host(page);
            page.script.host = Some(host);
        }
    }
}
