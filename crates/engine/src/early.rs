//! Requests made while a document is still arriving.
//!
//! The document is parsed as its bytes come ([`Arriving`]). The styles,
//! scripts and preloads its elements name are asked for at once
//! ([`EarlyRequests`]), not when the whole document is here, styled and
//! painted. Nothing else changes: whoever needs a resource builds its request
//! as before and, if the very same one is on its way, takes that answer.
//! `<link rel=preconnect>` has its connection made in the same way.
//!
//! Only what an element of the document names is asked for, in the document's
//! name and under what is known of it by then: the response's own
//! restrictions, its referrer policy and Content Security Policy, and those of
//! the `<meta>` elements that came so far.

use crate::{images, link_cors, meta_referrer_policy, FetchError, Loader, ResourceTimings, Viewport, MAX_FONT_BYTES, MAX_IMAGE_BYTES, MAX_SCRIPT_BYTES};
use rabbithole_css::parse_media_query;
use rabbithole_dom::{Document, NodeId};
use rabbithole_html::{ParseStatus, Parser};
use rabbithole_net::charset::TextStream;
use rabbithole_net::{csp, Fetcher, PreconnectBudget, Request, Response, Url};
use std::collections::HashMap;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

/// A response with the URLs it came through.
pub(crate) type Answer = Result<(Response, Vec<Url>), FetchError>;

/// More than any head names; a document of nothing but links stops here and
/// has the rest asked for as usual.
const MAX_EARLY: usize = 64;

/// The requests of one document on their way, each taken once at most.
#[derive(Default)]
pub(crate) struct EarlyRequests {
    pub timings: ResourceTimings,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    started: usize,
    answers: HashMap<String, Receiver<Answer>>,
}

/// What makes two requests the same one. The priority and the Resource Timing
/// labels do not change the answer.
fn key(r: &Request) -> String {
    format!("{} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {}", r.url.without_fragment(), r.dest, r.mode, r.credentials, r.referrer_policy, r.cache, r.script_encoding, r.client(),
        r.referer.as_ref().map(|u| u.without_fragment().to_string()).unwrap_or_default())
}

impl EarlyRequests {
    fn start(&self, fetcher: Fetcher, request: Request) {
        // (A request with anything of its own is not one of these.)
        if !request.url.is_http() || request.method != "GET" || request.body.is_some() || !request.headers.is_empty() {
            return;
        }
        let mut state = self.state.lock().unwrap();
        let key = key(&request);
        if state.started >= MAX_EARLY || state.answers.contains_key(&key) {
            return;
        }
        let (tx, rx) = rabbithole_net::wake::wake_channel(fetcher.signal.as_ref());
        let thread = std::thread::Builder::new().name("rabbithole-ahead".into()).spawn(move || {
            let _ = tx.send(fetcher.request_with_url_list(&request));
        });
        if thread.is_ok() {
            state.started += 1;
            state.answers.insert(key, rx);
        }
    }

    /// The answer to `request`, if it is on its way.
    pub(crate) fn take(&self, request: &Request) -> Option<Receiver<Answer>> {
        let mut state = self.state.lock().unwrap();
        if state.answers.is_empty() || request.method != "GET" || request.body.is_some() || !request.headers.is_empty() {
            return None;
        }
        state.answers.remove(&key(request))
    }

    /// The document has loaded: what nobody took is not kept.
    pub(crate) fn clear(&self) {
        let mut state = self.state.lock().unwrap();
        state.started = MAX_EARLY;
        state.answers.clear();
    }

    #[cfg(test)]
    fn waiting(&self) -> usize {
        self.state.lock().unwrap().answers.len()
    }
}

pub(crate) fn answer(rx: Receiver<Answer>) -> Answer {
    rx.recv().unwrap_or_else(|_| Err(FetchError::Other("the request was interrupted".into())))
}

impl Loader {
    /// [`Fetcher::request_many_with_url_lists`], with the answers that are on
    /// their way already.
    pub(crate) fn request_many(&self, fetcher: &Fetcher, requests: &[Request], parallelism: usize) -> Vec<Answer> {
        let held = |r: &Request| !self.blobs.is_empty() && self.blobs.contains_key(&r.url.to_string());
        if !requests.iter().any(held) {
            return self.request_from_network(fetcher, requests, parallelism);
        }
        // Object URLs are answered here; the rest go on side by side.
        let others: Vec<Request> = requests.iter().filter(|r| !held(r)).cloned().collect();
        let mut others = self.request_from_network(fetcher, &others, parallelism).into_iter();
        requests.iter().map(|r| if held(r) { self.request_one(fetcher, r) } else { others.next().expect("one answer per request") }).collect()
    }

    fn request_from_network(&self, fetcher: &Fetcher, requests: &[Request], parallelism: usize) -> Vec<Answer> {
        let Some(early) = &self.early else { return fetcher.request_many_with_url_lists(requests, parallelism) };
        let mut coming: Vec<Option<Receiver<Answer>>> = requests.iter().map(|r| early.take(r)).collect();
        let rest: Vec<Request> = requests.iter().zip(&coming).filter(|(_, rx)| rx.is_none()).map(|(r, _)| r.clone()).collect();
        let mut rest = fetcher.request_many_with_url_lists(&rest, parallelism).into_iter();
        coming.iter_mut().map(|rx| match rx.take() {
            Some(rx) => answer(rx),
            None => rest.next().expect("one answer per request"),
        }).collect()
    }

    /// [`Fetcher::request_with_url_list`], likewise.
    pub(crate) fn request_one(&self, fetcher: &Fetcher, request: &Request) -> Answer {
        if let Some(response) = self.blobs.get(&request.url.to_string()) {
            return Ok((response.clone(), vec![request.url.clone()]));
        }
        match self.early.as_ref().and_then(|early| early.take(request)) {
            Some(rx) => answer(rx),
            None => fetcher.request_with_url_list(request),
        }
    }
}

/// A document parsed while its bytes arrive.
pub(crate) struct Arriving {
    /// Bound to the response (see [`Loader::bound_to_response`]).
    loader: Loader,
    early: Arc<EarlyRequests>,
    url: Url,
    viewport: Viewport,
    /// None once the bytes turned out not to be the text they looked like.
    text: Option<TextStream>,
    parser: Parser,
    doc: Document,
    /// The nodes before this one were looked at.
    seen: NodeId,
    /// The base URL of styles and preloads, once a `<base>` was seen.
    base: Option<Url>,
    /// That of scripts (see `ScriptBase`).
    script_base: crate::ScriptBase,
    policies: Vec<csp::Policy>,
    connected: PreconnectBudget,
}

impl Arriving {
    /// The HTML document that comes as the response `headers` from `url`.
    pub(crate) fn new(loader: &Loader, headers: &[(String, String)], url: &Url, charset: Option<&str>, viewport: Viewport) -> Arriving {
        let early = loader.early.clone().unwrap_or_default();
        let mut loader = loader.clone();
        loader.report_to(&early.timings);
        let mut parser = Parser::new(loader.load_scripts);
        // The scripts run after parsing.
        parser.set_pause_on_scripts(false);
        let mut doc = Document::new();
        doc.allow_declarative_shadow_roots = true;
        let policies = crate::frames::embedding_headers(headers).0.iter().flat_map(|(value, report_only)| csp::parse_header(value, url, *report_only)).collect();
        let viewport = if let Some(phone) = loader.phone_viewport {
            rabbithole_css::media::set_device_size(Some(phone.screen_css()));
            phone.layout(true, 1.0).viewport
        } else {
            viewport
        };
        Arriving { loader, early, url: url.clone(), viewport, text: Some(TextStream::new(charset)), parser, doc, seen: 0, base: None, script_base: Default::default(), policies, connected: Default::default() }
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) {
        let Some(stream) = &mut self.text else { return };
        let mut text = String::new();
        if stream.push(bytes, &mut text).is_err() {
            self.text = None;
            return;
        }
        if !text.is_empty() {
            let encoding = stream.encoding();
            if self.doc.character_set != encoding {
                self.doc.character_set = encoding.to_string();
            }
            self.parser.append(&text);
            self.run();
            self.look();
        }
    }

    /// The end of the body: the document and the name of its encoding, or
    /// None if it has to be parsed from the whole body.
    pub(crate) fn finish(mut self) -> Option<(Document, &'static str)> {
        let mut text = String::new();
        let encoding = self.text.take()?.finish(&mut text).ok()?;
        self.doc.character_set = encoding.to_string();
        self.parser.append(&text);
        self.parser.close();
        self.run();
        self.look();
        self.parser.is_finished().then_some((self.doc, encoding))
    }

    fn run(&mut self) {
        while let ParseStatus::Script(_) = self.parser.run(&mut self.doc) {}
    }

    /// Ask for what the new elements name.
    fn look(&mut self) {
        let new = self.seen..self.doc.node_count();
        self.seen = new.end;
        // Not what is in a shadow tree, or in no tree.
        let named: Vec<NodeId> = new.filter(|&n| {
            self.doc.element(n).is_some_and(|el| matches!(el.tag.as_str(), "base" | "meta" | "link" | "script" | "img")) && self.doc.tree_root(n) == Document::ROOT
        }).collect();
        // Use the layout known so far for media-dependent early requests.
        // Re-evaluate the complete document for the final discovery pass.
        if let Some(phone) = self.loader.phone_viewport {
            if named.iter().any(|&n| crate::visual::viewport_tag(&self.doc, n)) {
                self.viewport = phone.for_document(&self.doc).viewport;
            }
        }
        // The rules first: they hold for all that came with them.
        for &n in &named {
            self.look_at_rules(n);
        }
        for &n in &named {
            if let Some((url, policy)) = crate::element_referrer_policy(&self.doc, n, self.base()) {
                Arc::make_mut(&mut self.loader.element_referrer_policies).insert(url, policy);
            }
        }
        let mut requests: Vec<(Request, usize)> = named.iter().filter_map(|&n| self.request_of(n)).collect();
        requests.sort_by_key(|(r, _)| std::cmp::Reverse(r.effective_priority()));
        for (request, max_body) in requests {
            let mut fetcher = self.loader.fetcher.clone();
            fetcher.max_body = max_body;
            self.early.start(fetcher, request);
        }
        // (After the requests: a host that is asked has its connection.)
        for &n in &named {
            self.connect_to(n);
        }
    }

    /// `<link rel=preconnect>`.
    fn connect_to(&self, n: NodeId) {
        let Some(el) = self.doc.element(n).filter(|el| el.tag == "link") else { return };
        if !el.attr("rel").is_some_and(|rel| rel.split_ascii_whitespace().any(|r| r.eq_ignore_ascii_case("preconnect"))) {
            return;
        }
        if !self.media_matches(el.attr("media")) {
            return;
        }
        if let Some(url) = el.attr("href").and_then(|href| self.base().join(href)).filter(|url| self.may_be_asked(url)) {
            self.loader.fetcher.preconnect(&url, &self.loader.font_client(), &self.connected);
        }
    }

    /// Whether the document's policies leave anything it could ask `url`'s
    /// host for. (By host: the path of a source says nothing here.)
    fn may_be_asked(&self, url: &Url) -> bool {
        const KINDS: [&str; 10] = ["connect-src", "font-src", "frame-src", "img-src", "manifest-src", "media-src", "object-src", "script-src-elem", "style-src-elem", "worker-src"];
        KINDS.iter().any(|kind| csp::check_url(&self.policies, kind, url, true).iter().all(|v| v.report_only))
    }

    /// Whether a link with this `media` applies to the screen.
    fn media_matches(&self, media: Option<&str>) -> bool {
        self.use_color_scheme();
        media.filter(|m| !m.trim().is_empty()).is_none_or(|m| parse_media_query(m).evaluate_dpr(&crate::media_env(self.viewport, self.loader.load_scripts), self.loader.device_pixel_ratio))
    }

    /// (This thread may have styled another page last.)
    fn use_color_scheme(&self) {
        rabbithole_css::media::set_color_scheme(rabbithole_css::media::ColorScheme::new(self.loader.prefers_dark, None));
    }

    fn base(&self) -> &Url {
        self.base.as_ref().unwrap_or(&self.url)
    }

    fn look_at_rules(&mut self, n: NodeId) {
        let Some(el) = self.doc.element(n) else { return };
        match el.tag.as_str() {
            // (The first one counts, whether it has an address or not.)
            "base" if self.base.is_none() => {
                self.base = Some(el.attr("href").and_then(|href| self.url.join(href)).unwrap_or_else(|| self.url.clone()));
            }
            "meta" => {
                if let Some(policy) = meta_referrer_policy(&self.doc, n) {
                    self.loader.referrer_policy = Some(policy);
                }
                if el.attr("http-equiv").is_some_and(|v| v.trim().eq_ignore_ascii_case("content-security-policy")) {
                    self.policies.extend(csp::parse_header(el.attr("content").unwrap_or(""), &self.url, false));
                }
            }
            _ => {}
        }
    }

    /// The request element `n` stands for, as its later owner will build it,
    /// and the largest answer that one takes.
    fn request_of(&mut self, n: NodeId) -> Option<(Request, usize)> {
        self.use_color_scheme();
        let script = crate::plan_script(&self.doc, n, &self.url, &mut self.script_base);
        let el = self.doc.element(n)?;
        let attr = |name: &str| el.attr(name).map(str::trim).filter(|v| !v.is_empty());
        let nonce = el.attr("nonce");
        let allowed = |violations: Vec<csp::Violation>| violations.iter().all(|v| v.report_only);
        let policies = &self.policies;
        let loader = &self.loader;
        match el.tag.as_str() {
            "script" => {
                let script = script.filter(|_| loader.load_scripts)?;
                let url = script.url.clone()?;
                if !allowed(csp::check_script_element(policies, &url, nonce, script.integrity.as_deref(), true, false)) {
                    return None;
                }
                Some((loader.script_request(url, &self.url, &script), MAX_SCRIPT_BYTES))
            }
            "img" => {
                if !attr("fetchpriority").is_some_and(|v| v.eq_ignore_ascii_case("high")) || images::is_lazy(&self.doc, n) || !loader.load_images {
                    return None;
                }
                let choice = images::select_image(&self.doc, n, self.viewport, loader.device_pixel_ratio, loader.load_scripts, None).filter(|c| !images::is_dangling_fetch(&c.url))?;
                let url = crate::encoding_join(&self.doc, self.base(), &choice.url)?;
                if images::is_blocked_set(&self.doc, n, &url, || rabbithole_net::Initiator::of(&self.url)) {
                    return None;
                }
                self.image_request(url, images::cors_credentials(&self.doc, n))
            }
            "link" => {
                let rel = attr("rel")?.to_ascii_lowercase();
                let is = |name: &str| rel.split_ascii_whitespace().any(|r| r == name);
                if images::is_image_preload(&self.doc, n) {
                    let choice = images::preload_choice(&self.doc, n, self.viewport, loader.device_pixel_ratio, loader.load_scripts).filter(|_| loader.load_images)?;
                    return self.image_request(crate::encoding_join(&self.doc, self.base(), &choice.url)?, None);
                }
                let sheet = is("stylesheet");
                if !(sheet || is("preload")) {
                    return None;
                }
                let url = self.base().join(el.attr("href")?)?;
                let env = crate::media_env(self.viewport, loader.load_scripts);
                if !sheet && (el.attr("disabled").is_some() || !self.media_matches(el.attr("media"))) {
                    return None;
                }
                let kind = if sheet { "style".into() } else { attr("as")?.to_ascii_lowercase() };
                let mime = attr("type").map(str::to_ascii_lowercase);
                let mime = mime.as_deref();
                match kind.as_str() {
                    "style" if loader.load_stylesheets && (sheet || mime.is_none_or(|t| t == "text/css")) && allowed(csp::check_style_element(policies, &url, nonce, false)) => {
                        let cors = link_cors(&url, el.attr("crossorigin"));
                        let in_use = !sheet || crate::sheet_applies(&self.doc, n, &env, loader.device_pixel_ratio);
                        let blocking = sheet && in_use && rabbithole_script::element_render_blocking(&self.doc, n, true);
                        let request = loader.css_request(&url, blocking, cors);
                        Some((if in_use { request } else { request.with_priority(rabbithole_net::Priority::Low) }, loader.fetcher.max_body))
                    }
                    "script" if loader.load_scripts && mime.is_none_or(|t| t.contains("javascript") || t.contains("ecmascript")) && allowed(csp::check_script_element(policies, &url, nonce, el.attr("integrity"), true, false)) => {
                        let cors = el.attr("crossorigin").map(|v| v.eq_ignore_ascii_case("use-credentials"));
                        Some((loader.script_request(url, &self.url, &crate::ScriptSource::preload(n, cors)), MAX_SCRIPT_BYTES))
                    }
                    "font" if loader.load_fonts && mime.is_none_or(|t| t.contains("font") || t == "application/octet-stream") && allowed(csp::check_url(policies, "font-src", &url, false)) => {
                        let credentials = el.attr("crossorigin").is_some_and(|s| s.eq_ignore_ascii_case("use-credentials"));
                        Some((loader.font_request(&url, credentials), MAX_FONT_BYTES))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn image_request(&self, url: Url, cors: Option<bool>) -> Option<(Request, usize)> {
        if csp::check_request(&self.policies, "img-src", &url, &rabbithole_net::Initiator::of(&self.url)).iter().any(|v| !v.report_only) {
            return None;
        }
        self.early.timings.lock().unwrap().asked_by_element(&url);
        Some((self.loader.image_request(&url, cors).0, MAX_IMAGE_BYTES))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Engine, Loaded, LoadedPage, Page};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Condvar;
    use std::time::Duration;

    const VIEW: Viewport = Viewport { width: 400.0, height: 600.0 };

    /// The heads of the requests so far, and a wait for more of them.
    #[derive(Default)]
    struct Seen(Mutex<Vec<String>>, Condvar);

    impl Seen {
        /// What was asked for. (The page's icon comes with the images.)
        fn paths(&self) -> Vec<String> {
            let mut paths: Vec<String> = self.0.lock().unwrap().iter().map(|h| h.split(' ').nth(1).unwrap_or("").to_owned()).filter(|path| path != "/favicon.ico").collect();
            paths.sort();
            paths
        }

        /// Whether `path` was asked for within a time no working load needs.
        fn wait_for(&self, path: &str) -> bool {
            let asked = |heads: &Vec<String>| heads.iter().any(|h| h.split(' ').nth(1) == Some(path));
            let heads = self.1.wait_timeout_while(self.0.lock().unwrap(), Duration::from_secs(10), |heads| !asked(heads)).unwrap().0;
            asked(&heads)
        }
    }

    /// Serve `first`, then, once every path of `awaited` was asked for,
    /// `rest`. Anything else is answered by its extension. The flag says
    /// whether the document had to go on without them.
    fn serve(headers: &'static str, first: Vec<u8>, awaited: &'static [&'static str], rest: Vec<u8>) -> (Url, Arc<Seen>, Arc<Mutex<bool>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse_absolute(&format!("http://{}/doc", listener.local_addr().unwrap())).unwrap();
        let (seen, late) = (Arc::new(Seen::default()), Arc::new(Mutex::new(false)));
        let (log, missed, page) = (seen.clone(), late.clone(), Arc::new((first, rest)));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let (log, missed, page) = (log.clone(), missed.clone(), page.clone());
                std::thread::spawn(move || {
                    let head = read_head(&mut stream);
                    // (A connection made ahead that asks for nothing.)
                    if head.is_empty() { return; }
                    let path = head.split(' ').nth(1).unwrap_or("").to_owned();
                    log.0.lock().unwrap().push(head);
                    log.1.notify_all();
                    if path == "/doc" {
                        let _ = write!(stream, "HTTP/1.1 200 OK\r\n{headers}Connection: close\r\n\r\n");
                        let _ = stream.write_all(&page.0);
                        let _ = stream.flush();
                        if !awaited.iter().all(|path| log.wait_for(path)) {
                            *missed.lock().unwrap() = true;
                        }
                        let _ = stream.write_all(&page.1);
                        return;
                    }
                    let (mime, body) = match path.rsplit('.').next() {
                        Some("css") => ("text/css", "p { color: rgb(1, 2, 3) }".to_owned()),
                        Some("js") => ("text/javascript", format!("(window.ran = window.ran || []).push('{path}');")),
                        _ => ("application/octet-stream", String::new()),
                    };
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                });
            }
        });
        (url, seen, late)
    }

    fn read_head(stream: &mut TcpStream) -> String {
        let (mut head, mut buf) = (Vec::new(), [0u8; 1024]);
        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
            let Ok(n @ 1..) = stream.read(&mut buf) else { break };
            head.extend_from_slice(&buf[..n]);
        }
        String::from_utf8_lossy(&head).to_ascii_lowercase()
    }

    /// The app's loader.
    fn loader() -> Loader {
        let mut loader = Loader::new();
        loader.fetcher = Fetcher::isolated();
        loader.defer_scripts = true;
        loader.prefetch_images = false;
        loader
    }

    fn load(loader: &Loader, url: &Url) -> LoadedPage {
        match loader.load_request(&Request::get(url.clone()).from_client(rabbithole_net::Initiator::Browser), VIEW) {
            Ok(Loaded::Page(page)) => page,
            Ok(_) => panic!("not a page"),
            Err(error) => panic!("{error}"),
        }
    }

    /// Show the page and run it to its `load` event, as the app does.
    fn run(loader: &Loader, loaded: LoadedPage) -> (Engine, Page) {
        let mut engine = Engine::new_bundled_fonts_only();
        engine.loader = loader.clone();
        let (url, mut scripts, bound) = (loaded.url.clone(), loaded.scripts.clone(), loaded.bind_loader(loader));
        let mut page = engine.build_page_unscripted(loaded, VIEW);
        bound.fetch_non_async_script_sources(&url, &mut scripts);
        page.scripts = scripts;
        engine.finish_page_load(&mut page);
        let start = std::time::Instant::now();
        while !page.script.load_complete {
            assert!(start.elapsed() < Duration::from_secs(20), "no load event");
            engine.tick(&mut page);
            std::thread::sleep(Duration::from_millis(2));
        }
        (engine, page)
    }

    const HTML: &str = "Content-Type: text/html; charset=utf-8\r\n";

    #[test]
    fn an_object_url_in_a_batch_leaves_the_others_side_by_side() {
        // Neither is answered before both have been asked for.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Seen::default());
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let log = log.clone();
                std::thread::spawn(move || {
                    let head = read_head(&mut stream);
                    if head.is_empty() { return; }
                    log.0.lock().unwrap().push(head);
                    log.1.notify_all();
                    let both = log.wait_for("/a.png") && log.wait_for("/b.png");
                    let status = if both { "200 OK" } else { "503 Alone" };
                    let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                });
            }
        });
        let url = |u: String| Url::parse_absolute(&u).unwrap();
        let blob = url(format!("blob:{origin}/1"));
        let held = Response { from: None, url: blob.clone(), opaque: false, status: 200, content_type: "image/png".into(), charset: None, body: b"held".to_vec(), headers: Vec::new(), status_text: None };
        let mut loader = loader();
        loader.blobs = Arc::new([(blob.to_string(), held)].into_iter().collect());
        let requests = [url(format!("{origin}/a.png")), blob, url(format!("{origin}/b.png"))].map(Request::get);
        let answers: Vec<(u16, String)> = loader.request_many(&loader.fetcher, &requests, 8).into_iter().map(|a| a.map(|(r, _)| (r.status, r.url.path)).expect("answered")).collect();
        assert_eq!(answers.iter().map(|a| a.0).collect::<Vec<_>>(), [200, 200, 200], "{answers:?}");
        assert!(answers[0].1 == "/a.png" && answers[2].1 == "/b.png", "{answers:?}");
    }
    const HEAD: &str = "<!doctype html><html><head><link rel=stylesheet href=a.css><script src=a.js></script><script async src=b.js></script>\
        <script defer src=c.js></script><script type=module src=d.js></script><link rel=preload as=style href=e.css><link rel=preload as=font crossorigin href=f.woff2>\
        <link rel=preload as=script href=g.js><link rel=preload as=image href=h.png></head><body><p>text</p>";
    const NAMED: &[&str] = &["/a.css", "/a.js", "/b.js", "/c.js", "/d.js", "/e.css", "/f.woff2", "/g.js", "/h.png"];

    /// A document whose end does not come before all it names was asked for,
    /// each of which is asked for once, although it is needed again later.
    #[test]
    fn what_a_document_names_is_asked_for_while_it_arrives_and_once() {
        let (url, seen, late) = serve(HTML, HEAD.into(), NAMED, b"<script src=g.js></script><img src=h.png>".to_vec());
        let loader = loader();
        let loaded = load(&loader, &url);
        assert!(!*late.lock().unwrap(), "asked for only later: {:?}", seen.paths());
        let (_engine, page) = run(&loader, loaded);
        let mut expected: Vec<&str> = NAMED.to_vec();
        expected.push("/doc");
        expected.sort();
        assert_eq!(seen.paths(), expected);
        assert!(page.early.is_none(), "kept after the load");
        let p = page.doc.find_element("p").unwrap();
        assert_eq!(page.styles.get(p).unwrap().color, rabbithole_gfx::Color::rgb(1, 2, 3));
    }

    /// What may not be asked for, or not in this way, is not.
    #[test]
    fn nothing_else_is_asked_for() {
        let html = "<!doctype html><meta http-equiv=Content-Security-Policy content=\"script-src 'self' 'nonce-abcdef'; style-src 'none'\">\
            <link rel=stylesheet href=/refused.css><script src=http://refused.localhost:1/x.js></script>\
            <!-- <script src=/comment.js></script> --><template><script src=/template.js></script><link rel=stylesheet href=/template.css></template>\
            <noscript><link rel=stylesheet href=/noscript.css></noscript><script nomodule src=/old.js></script><script type=text/template src=/data.js></script>\
            <div><template shadowrootmode=open><script src=/shadow.js></script></template></div><img src=/later.png><img loading=lazy fetchpriority=high src=/lazy.png>\
            <link rel=preload as=style media=print href=/print.css><link rel=preload as=font type=text/plain href=/no.woff2><link rel=prefetch href=/next.html>\
            <script src=/yes.js></script>";
        let loader = loader();
        let url = Url::parse_absolute("http://127.0.0.1:1/doc").unwrap();
        let mut arriving = Arriving::new(&loader.bound_to_response(&[], &url), &[], &url, None, VIEW);
        // (Nobody listens there: only which requests were started counts.)
        arriving.push(html.as_bytes());
        arriving.push(&[b' '; 2048]);
        let state = arriving.early.state.lock().unwrap();
        let mut keys: Vec<&str> = state.answers.keys().map(|k| k.split(' ').next().unwrap()).collect();
        keys.sort();
        assert_eq!(keys, ["http://127.0.0.1:1/yes.js"]);
    }

    /// The referrer policy of the response, of a `<meta>` and of an element
    /// hold for every request, early or not.
    #[test]
    fn the_referrer_policy_holds_for_all_requests() {
        for (headers, meta) in [("Content-Type: text/html; charset=utf-8\r\nReferrer-Policy: no-referrer\r\n", ""), (HTML, "<meta name=referrer content=no-referrer>")] {
            let (url, seen, _) = serve(headers, format!("{meta}{HEAD}").into(), &[], b"<script src=late.js></script>".to_vec());
            let loader = loader();
            let loaded = load(&loader, &url);
            run(&loader, loaded);
            let heads = seen.0.lock().unwrap();
            assert!(heads.len() > NAMED.len(), "{}", heads.len());
            for head in heads.iter() {
                assert!(!head.contains("\r\nreferer:"), "{headers}{meta}: {head}");
            }
        }
        let (url, seen, _) = serve(HTML, b"<script src=a.js referrerpolicy=no-referrer></script><script src=b.js></script>".to_vec(), &[], Vec::new());
        let loader = loader();
        run(&loader, load(&loader, &url));
        let heads = seen.0.lock().unwrap();
        let referrer = |path: &str| heads.iter().find(|h| h.contains(path)).unwrap().contains("\r\nreferer:");
        assert!(!referrer("/a.js ") && referrer("/b.js "));
    }

    /// A body that is not the UTF-8 it began as is read again as a whole.
    #[test]
    fn a_document_that_turns_out_to_be_latin1_is_read_as_such() {
        let filler = "<p>x</p>".repeat(400);
        let (url, seen, _) = serve("Content-Type: text/html\r\n", format!("<script src=a.js></script>{filler}").into(), &["/a.js"], b"<i>caf\xe9</i>".to_vec());
        let loader = loader();
        let loaded = load(&loader, &url);
        assert_eq!(loaded.doc.character_set, "windows-1252");
        let i = loaded.doc.find_element("i").unwrap();
        assert_eq!(loaded.doc.text_content(i), "caf\u{e9}");
        run(&loader, loaded);
        assert_eq!(seen.paths(), ["/a.js", "/doc"]);
    }

    /// An image's query is in the encoding of the document, early or not.
    #[test]
    fn an_image_of_a_document_that_is_not_utf8_is_asked_for_once() {
        const IMAGES: &[u8] = b"<link rel=preload as=image href='b.png?q=caf\xe9'><img fetchpriority=high src='a.png?q=caf\xe9'>";
        let declared: Vec<u8> = [b"<meta charset=windows-1252>".as_slice(), IMAGES].concat();
        const LATIN1: &[&str] = &["/a.png?q=caf%e9", "/b.png?q=caf%e9"];
        const UTF8: &[&str] = &["/a.png?q=caf%c3%a9", "/b.png?q=caf%c3%a9"];
        let utf8 = String::from_utf8_lossy(IMAGES).replace('\u{fffd}', "\u{e9}").into_bytes();
        for (headers, first, asked) in [("Content-Type: text/html; charset=windows-1252\r\n", IMAGES.to_vec(), LATIN1), ("Content-Type: text/html\r\n", declared, LATIN1), (HTML, utf8, UTF8)] {
            let (url, seen, late) = serve(headers, first, asked, b"<img src='b.png?q=caf&eacute;'>".to_vec());
            let loader = loader();
            let loaded = load(&loader, &url);
            assert!(!*late.lock().unwrap(), "asked for only later: {:?}", seen.paths());
            run(&loader, loaded);
            assert_eq!(seen.paths(), [asked, &["/doc"]].concat(), "{headers}");
        }
    }

    #[test]
    fn mobile_media_queries_track_the_arriving_viewport_tag() {
        let mut loader = loader();
        loader.device_pixel_ratio = 2.0;
        loader.phone_viewport = Some(crate::PhoneViewport {
            width: 800, height: 1200, device_scale: 2.0, screen: Some((400.0, 640.0)),
        });
        let url = Url::parse_absolute("https://example.test/doc").unwrap();
        let mut arriving = Arriving::new(&loader.bound_to_response(&[], &url), &[], &url, Some("utf-8"), VIEW);
        arriving.push(b"<!doctype html><head><meta name=description content='page'><meta name=view");
        assert!(arriving.media_matches(Some("(width:980px) and (device-width:400px)")));
        arriving.push(b"port content='initial-scale=2'><title>Page</title>");
        assert!(arriving.media_matches(Some("(width:200px) and (device-width:400px)")));
        arriving.push(b"<meta name=viewport content='width=600'><body>");
        assert!(arriving.media_matches(Some("(width:400px) and (device-width:400px)")));
        assert!(!arriving.media_matches(Some("(width:980px)")));
    }

    /// A `media` that does not match the screen keeps a link from being used.
    #[test]
    fn only_a_link_in_use_has_its_connection_made() {
        let hosts: Vec<TcpListener> = (0..3).map(|_| TcpListener::bind("127.0.0.1:0").unwrap()).collect();
        let origin = |n: usize| format!("http://{}", hosts[n].local_addr().unwrap());
        let html = format!("<!doctype html><link rel=preconnect media='(min-width: 9000px)' href={}><link rel=preconnect media='(max-width: 9000px)' href={}><link rel=preconnect href={}>", origin(0), origin(1), origin(2));
        let loader = loader();
        let url = Url::parse_absolute("http://127.0.0.1:1/doc").unwrap();
        let mut arriving = Arriving::new(&loader.bound_to_response(&[], &url), &[], &url, Some("utf-8"), VIEW);
        arriving.push(html.as_bytes());
        let started = format!("{:?}", arriving.connected);
        assert_eq!([0, 1, 2].map(|n| started.contains(&hosts[n].local_addr().unwrap().to_string())), [false, true, true], "{started}");
    }

    /// No connection to a host that the document's policies close to all.
    #[test]
    fn a_host_that_no_request_may_go_to_is_not_connected_to() {
        let host = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", host.local_addr().unwrap());
        for (policy, connected) in [
            ("default-src 'none'".to_string(), false),
            (format!("default-src 'none'; font-src {origin}/fonts/"), true),
            ("script-src 'none'".to_string(), true),
        ] {
            let loader = loader();
            let url = Url::parse_absolute("http://127.0.0.1:1/doc").unwrap();
            let mut arriving = Arriving::new(&loader.bound_to_response(&[], &url), &[], &url, Some("utf-8"), VIEW);
            arriving.push(format!("<!doctype html><meta http-equiv=Content-Security-Policy content=\"{policy}\"><link rel=preconnect href={origin}>").as_bytes());
            assert_eq!(format!("{:?}", arriving.connected).contains(&origin), connected, "{policy}");
        }
    }

    /// An answer is for the same request only, and for one taker.
    #[test]
    fn an_answer_is_taken_once_by_an_equal_request() {
        let early = EarlyRequests::default();
        let url = Url::parse_absolute("http://127.0.0.1:1/a.js").unwrap();
        let request = Request::get(url.clone()).with_dest(rabbithole_net::Destination::Script);
        early.start(Fetcher::isolated(), request.clone());
        early.start(Fetcher::isolated(), request.clone());
        assert_eq!(early.waiting(), 1);
        let mut cors = request.clone();
        cors.cors_from(false);
        let other_policy = request.clone().with_referrer_policy(rabbithole_net::ReferrerPolicy::NoReferrer);
        let other_client = request.clone().with_referer(url);
        for other in [cors, other_policy, other_client, request.clone().with_header("x", "y"), Request::post(request.url.clone(), rabbithole_net::Body::form(&[]))] {
            assert!(early.take(&other).is_none());
        }
        assert!(early.take(&request.clone().with_render_blocking(true)).is_some());
        assert!(early.take(&request).is_none());
        early.start(Fetcher::isolated(), request.clone());
        early.clear();
        early.start(Fetcher::isolated(), request);
        assert_eq!(early.waiting(), 0);
    }
}
