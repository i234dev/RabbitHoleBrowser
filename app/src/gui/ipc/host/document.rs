//! What the browser itself knows about each tab's document: what it asked the
//! tab to load, what committed there, and whether the user touched it lately.
//! A renderer's word on who it is or where it is gets held against this.

use super::*;
use crate::gui::content::KeyInput;
use crate::gui::tab::{is_passive_key, ACTIVATION};
use crate::profile::EntrySource;
use rabbithole_engine::net::local_network::AddressSpace;
use rabbithole_engine::net::{CacheMode, CredentialsMode, Destination, Initiator, RedirectMode, ReferrerPolicy, RequestMode};

#[derive(Default)]
pub(super) struct DocumentState {
    /// Counted here as orders leave for the renderer, independently of the UI.
    pub(super) loads: crate::gui::content::LoadSequence,
    /// The committed document's URL, as the browser accepted it.
    committed: Option<Url>,
    /// Orders waiting for their acknowledgements, including Stop. An earlier
    /// document may still commit in the meantime, even to the same URL. `None`:
    /// not a request, or one of many that wait ([`MOST_ORDERS`]).
    pending: std::collections::VecDeque<Option<Box<Request>>>,
    /// The load the tab last read and has not seen commit.
    issued: Option<Request>,
    /// The top-level request the browser ran for the tab since.
    loading: Option<Request>,
    /// Where the response it delivered came from, and whether that gives its
    /// document an opaque origin.
    delivered: Option<(Url, bool)>,
    /// The committed document's origin is opaque, whatever its address.
    pub(super) opaque: bool,
    /// Who asked for the committed document.
    source: Option<EntrySource>,
    input: Option<Instant>,
    /// A press or a key that has not opened a tab yet.
    tab_input: Option<Instant>,
    /// When the browser was last told of a tab a frame may not open.
    blocked: Option<Instant>,
    worker: WorkerLoad,
}

/// What a service worker may ask for the load the tab last read. The renderer
/// runs the worker, so its request comes like any other of the page: it is
/// held against the order the browser sent.
#[derive(Default)]
struct WorkerLoad {
    /// Tells the answers of one load from those of the next.
    serial: u64,
    /// The request a worker may still make: the order's own, or what the
    /// answer to the one before redirected it to. Each once.
    next: Option<Box<Request>>,
    /// The one the browser runs, or ran last.
    asked: Option<Box<Request>>,
    /// Where that one was redirected to.
    redirected: Option<Url>,
    /// Where the answer came from that was no redirect.
    answer: Option<AddressSpace>,
    /// Somebody public had a part in it: a redirect, or the answer.
    public: bool,
}

/// Requests kept while the tab does not read its orders, and the bytes of their
/// addresses and bodies together (the newest is kept at any size). An older one
/// was replaced by those after it: should the tab still ask for it, it is taken
/// as the page's own request.
const MOST_ORDERS: usize = 64;
const MOST_ORDER_BYTES: usize = 40 << 20;

fn same_target(a: &Url, b: &Url) -> bool {
    a.without_fragment().to_string() == b.without_fragment().to_string()
}

/// The worker's site, at `from`, sends the load on to `next`.
fn step(request: &mut Request, next: &Url, from: AddressSpace) {
    let here = request.url.clone();
    request.referer = request.referer.as_ref()
        .and_then(|url| rabbithole_engine::net::cors::referrer_for(url, &here, request.referrer_policy))
        .and_then(|url| Url::parse_absolute(&url));
    if next.origin() != here.origin() { request.headers.retain(|(name, _)| !name.eq_ignore_ascii_case("authorization")); }
    request.follow_known_redirect(next, from);
}

fn form_body(request: &Request) -> bool {
    request.body.as_ref().is_some_and(|body| {
        let kind = body.content_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
        matches!(kind.as_str(), "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain")
    })
}

impl DocumentState {
    /// A message the browser sends the tab.
    pub(super) fn sent(&mut self, msg: &ToContent) {
        if msg.is_load() {
            let own = |url: Url| Request::get(url).from_client(Initiator::Browser);
            let request = match msg {
                ToContent::Navigate { request, .. } | ToContent::ContextNavigate { request, .. }
                    if request.url.scheme != "javascript" => Some(request.clone()),
                ToContent::LoadHtml { url, .. } => Some(own(url.clone())),
                ToContent::ShowText { .. } => Some(own(crate::gui::about_page("text"))),
                ToContent::ShowReader { source, client, .. } => Url::parse(&crate::gui::reader_page::address(source))
                    .map(|url| Request::get(url).from_client(client.clone())),
                _ => None,
            };
            self.pending.push_back(request.map(Box::new));
            self.forget_old_orders();
            self.loads.issue();
            return;
        }
        match msg {
            // A new tab takes a press: a finger may be scrolling (a tap sends
            // PointerDown too), and a long press sends the right button.
            ToContent::PointerDown { button: 0 | 1, .. } => {
                self.input = Some(Instant::now());
                self.tab_input = self.input;
            }
            ToContent::Key(KeyInput { pressed: true, key, .. }) if !is_passive_key(key) => {
                self.input = Some(Instant::now());
                self.tab_input = self.input;
            }
            // The click comes with the release, however long the button was held.
            ToContent::PointerUp { .. } if self.tab_input.is_some() => {
                self.input = Some(Instant::now());
                self.tab_input = self.input;
            }
            ToContent::PointerDown { .. } | ToContent::PointerUp { .. } | ToContent::Key(_) | ToContent::Text(_) | ToContent::Touch { .. } | ToContent::SelectOption { .. } | ToContent::EditField(_) | ToContent::Ime { .. } => {
                self.input = Some(Instant::now());
            }
            _ => {}
        }
    }

    fn forget_old_orders(&mut self) {
        // (Each keeps its place: the tab counts them all.)
        let mut left = MOST_ORDER_BYTES;
        for (n, order) in self.pending.iter_mut().rev().enumerate() {
            let Some(request) = order else { continue };
            let size = request.url.to_string().len() + request.body.as_ref().map_or(0, |body| body.data.len());
            let fits = n < MOST_ORDERS && size <= left;
            left = left.saturating_sub(size);
            if n > 0 && !fits { *order = None; }
        }
    }

    /// Keep the request with its own order until the page reads it. Only a
    /// consecutive acknowledgement of an order we sent may consume a slot.
    pub(super) fn accept_load(&mut self, msg: &FromContent) -> bool {
        if !self.loads.accept(msg) { return false; }
        if matches!(msg, FromContent::LoadSeen(_)) {
            self.stayed();
            self.issued = self.pending.pop_front().flatten().map(|r| *r);
            self.worker.next = self.issued.as_ref().filter(|r| r.method == "GET" && r.body.is_none() && r.url.is_http()).cloned().map(Box::new);
        } else if matches!(msg, FromContent::NoDocument { .. }) {
            self.stayed();
        }
        true
    }

    fn end_worker_load(&mut self) {
        self.worker = WorkerLoad { serial: self.worker.serial + 1, ..WorkerLoad::default() };
    }

    /// `source`, a navigation request that did not come as the tab's own load:
    /// a service worker passes the load on. The browser's request for it, and
    /// the number to hand [`Self::worker_answered`]. None: it is no such thing.
    pub(super) fn worker_request(&mut self, source: &Request, scope: &Scope) -> Option<(Request, u64)> {
        let passed_on = source.method == "GET" && source.body.is_none() && source.dest == Destination::Document
            && source.mode == Some(RequestMode::Navigate) && source.redirect == RedirectMode::Manual;
        // (Another order is on its way: this one is over.)
        if !passed_on || self.loads.seen() != self.loads.sent() || !scope.hosts(&source.url) { return None; }
        let mut request = *self.worker.next.take_if(|next| same_target(&next.url, &source.url))?;
        request.dest = Destination::Document;
        request.mode = source.mode;
        request.credentials = CredentialsMode::Include;
        request.redirect = RedirectMode::Manual;
        request.follow_redirects = false;
        // A worker may add headers and choose the cache mode; who asks, and
        // from where, stays what the browser knows.
        request.headers = source.headers.clone();
        request.cache = source.cache;
        self.worker.asked = Some(Box::new(request.clone()));
        Some((request, self.worker.serial))
    }

    /// The answer to that request, before the renderer hears of it. A redirect
    /// within the process's sites is one more request the worker may make.
    pub(super) fn worker_answered(&mut self, serial: u64, status: u16, headers: &[(String, String)], from: Option<AddressSpace>, scope: &Scope) {
        if self.worker.serial != serial { return; }
        let Some(asked) = self.worker.asked.as_deref() else { return };
        let from = from.unwrap_or(AddressSpace::Public);
        let header = |name: &str| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim());
        let next = header("location").filter(|_| matches!(status, 301 | 302 | 303 | 307 | 308)).and_then(|to| asked.url.join(to));
        self.worker.public |= from == AddressSpace::Public;
        let Some(next) = next.filter(Url::is_http) else {
            self.worker.answer = Some(from);
            return;
        };
        if scope.hosts(&next) && crate::gui::ipc::embedding::clean_url(&next) {
            let mut request = asked.clone();
            step(&mut request, &next, from);
            if let Some(policy) = ReferrerPolicy::from_headers(headers) { request.referrer_policy = policy; }
            self.worker.next = Some(Box::new(request));
        }
        self.worker.redirected = Some(next);
    }

    /// Where the worker's answer to the load that commits came from, as far as
    /// the browser gave it one.
    pub(super) fn end_worker_answer(&mut self) -> Option<AddressSpace> {
        let answer = if self.worker.public { Some(AddressSpace::Public) } else { self.worker.answer };
        self.end_worker_load();
        answer
    }

    /// Where the embedded document came from: what the browser delivered, or
    /// what committed since. Never what its renderer says.
    pub(super) fn address(&self) -> Option<&Url> {
        self.delivered.as_ref().map(|(url, _)| url).or(self.committed.as_ref())
    }

    /// Who the committed page is, for a request that names nobody.
    pub(super) fn page_client(&self) -> Initiator {
        self.committed.as_ref().filter(|url| url.is_http()).map_or_else(Initiator::default, |url| self.client_of(url))
    }

    /// Spend the input a new tab needs.
    pub(super) fn take_tab_input(&mut self) -> bool {
        self.tab_input.take().is_some_and(|at| at.elapsed() < ACTIVATION)
    }

    /// A frame that asks again and again is reported a few times a second.
    pub(super) fn may_note_blocked(&mut self) -> bool {
        let due = self.blocked.is_none_or(|at| at.elapsed() >= std::time::Duration::from_millis(250));
        if due { self.blocked = Some(Instant::now()); }
        due
    }

    /// `rebuild` for a frame in this process: the client and referrer are its
    /// committed document's, whatever it claims.
    pub(super) fn rebuild_frame(&self, source: &Request, scope: &Scope) -> Request {
        let mut request = self.rebuild(source, scope);
        let own = self.committed.as_ref().map_or_else(Initiator::default, |url| self.client_of(url));
        let opaque = matches!(request.client(), Initiator::Opaque(_));
        request.set_client(if opaque { Initiator::Opaque(own.creator().cloned()) } else { own });
        request.referer = request.referer.and_then(|_| self.committed.clone().filter(Url::is_http));
        request
    }

    pub(super) fn delivered(&mut self, url: &Url, opaque: bool) {
        self.delivered = Some((url.clone(), opaque));
    }

    /// May the renderer speak for `url`: the committed origin, or a site its
    /// process is for.
    fn believes(&self, url: &Url, scope: &Scope) -> bool {
        self.may_use_origin(&url.origin(), scope) || (scope.restrict && scope.hosts(url))
    }

    /// Whether the document that commits now has an opaque origin: when the
    /// renderer says so (`claimed`) or the response it was given does. One that
    /// nothing was `asked` or delivered for descends from the document before
    /// it, so the renderer cannot take back what a response said.
    fn settle_opaque(&mut self, claimed: bool, asked: bool) {
        let delivered = self.delivered.take().map(|(_, opaque)| opaque);
        self.opaque = claimed || delivered.unwrap_or(!asked && self.opaque);
    }

    /// Who the committed document at `url` is.
    fn client_of(&self, url: &Url) -> Initiator {
        let client = Initiator::of(url);
        if self.opaque { Initiator::Opaque(client.creator().cloned()) } else { client }
    }

    /// May the renderer act for `origin`: the committed document's, or one of
    /// a site its process is for.
    pub(super) fn may_use_origin(&self, origin: &str, scope: &Scope) -> bool {
        origin != "null"
            && (!self.opaque && self.committed.as_ref().is_some_and(|c| c.origin() == origin)
                || scope.restrict && Url::parse_absolute(origin).is_some_and(|url| url.origin() == origin && scope.hosts(&url)))
    }

    /// The request the browser makes for what the renderer's `source` asks of
    /// its own document: method, address and form, and nothing it could not
    /// have known for itself.
    pub(super) fn rebuild(&self, source: &Request, scope: &Scope) -> Request {
        let post = source.method == "POST" && form_body(source);
        let mut request = Request::new(if post { "POST" } else { "GET" }, source.url.clone());
        if post {
            request.body = source.body.clone();
        }
        if matches!(source.cache, CacheMode::Reload | CacheMode::NoCache) {
            request.cache = source.cache;
        }
        request.referrer_policy = source.referrer_policy;
        // (A sandboxed frame opens nothing instead of a program.)
        if crate::gui::app_links::taken(&source.url) { request.redirect = source.redirect; }
        request.form_action = source.form_action.clone();
        // Only a browser page in a process without web sites acts for the user.
        let own = self.committed.as_ref().map_or_else(Initiator::default, |url| {
            if Initiator::is_browser_page(url) && scope.primary_url().is_none() { Initiator::Browser } else { self.client_of(url) }
        });
        request.set_client(match source.client() {
            Initiator::Page(url) if self.believes(url, scope) => source.client().clone(),
            Initiator::Opaque(from) => Initiator::Opaque(from.clone().filter(|url| self.believes(url, scope)).or_else(|| own.creator().cloned())),
            _ => own,
        });
        request.referer = source.referer.as_ref().and_then(|claimed| {
            Some(claimed.clone()).filter(|url| self.believes(url, scope)).or_else(|| self.committed.clone().filter(Url::is_http))
        });
        let touched = self.input.is_some_and(|at| at.elapsed() < ACTIVATION);
        request.user_activation = source.user_activation && touched;
        request
    }

    /// The top-level request to run for the renderer's `source`: the one the
    /// browser sent the tab when it is that navigation, else a rebuilt one.
    pub(super) fn fetch_for(&mut self, source: &Request, scope: &Scope) -> Request {
        let issued = self.issued.as_ref().filter(|issued| issued.method == source.method && same_target(&issued.url, &source.url));
        let mut request = match issued {
            Some(issued) => {
                let mut request = issued.clone();
                if matches!(source.cache, CacheMode::Reload | CacheMode::NoCache) {
                    request.cache = source.cache;
                }
                request
            }
            None => match self.reader_article(source) {
                Some(request) => request,
                None => self.rebuild(source, scope),
            },
        };
        request.dest = Destination::Document;
        self.loading = None;
        self.end_worker_load();
        request
    }

    /// Whether the tab was told to load the file at `url`.
    pub(super) fn loads_file(&self, url: &Url) -> bool {
        url.scheme == "file" && self.issued.as_ref().is_some_and(|request| same_target(&request.url, url))
    }

    pub(super) fn issued_origin(&self) -> Option<String> {
        self.issued.as_ref().map(|request| request.url.origin())
    }

    /// The load the browser sent the tab, and the request for `next`, which a
    /// service worker redirects it to. The worker's site is one hop of the
    /// chain, as if its server had answered.
    /// A redirect the browser saw in an answer comes from there; one the
    /// worker made itself from `worker`, where its script came from.
    pub(super) fn redirected(&self, next: &Url, policy: ReferrerPolicy, worker: AddressSpace, scope: &Scope) -> Option<(Url, Request)> {
        // (No other request reaches a service worker.)
        let issued = self.issued.as_ref().filter(|r| r.method == "GET" && r.body.is_none() && r.url.is_http() && scope.hosts(&r.url))?;
        if crate::gui::app_links::taken(next) {
            let mut request = issued.clone();
            request.leave_browser(&issued.url, next);
            return Some((issued.url.clone(), request));
        }
        if !crate::gui::ipc::embedding::clean_url(next) || scope.hosts(next) {
            return None;
        }
        let seen = self.worker.redirected.as_ref().is_some_and(|url| same_target(url, next));
        let from = if self.worker.public { AddressSpace::Public } else if seen { AddressSpace::Local } else { worker };
        let mut request = issued.clone();
        step(&mut request, next, from);
        request.referrer_policy = policy;
        request.dest = Destination::Document;
        Some((issued.url.clone(), request))
    }

    /// A reader address the browser sent also asks, once, for its article: the
    /// renderer loads that one itself when it does not have it.
    fn reader_article(&mut self, source: &Request) -> Option<Request> {
        let client = self.issued.as_ref().filter(|issued| {
            source.method == "GET" && issued.url.scheme == "about" && issued.url.path == "reader"
                && crate::gui::reader_page::source_of(&issued.url, issued.client()).is_some_and(|url| url == source.url)
        })?.client().clone();
        self.issued = None;
        let mut request = Request::get(source.url.clone()).from_client(client);
        if matches!(source.cache, CacheMode::Reload | CacheMode::NoCache) {
            request.cache = source.cache;
        }
        Some(request)
    }

    /// The browser runs `request` for the tab. Only a web address it accepted
    /// speaks for what commits next.
    pub(super) fn accepted(&mut self, request: &Request) {
        if request.url.is_http() {
            let mut request = request.clone();
            request.redirect_handoff = None;
            self.loading = Some(request);
        }
    }

    /// The load brought no document: nothing that was asked for or delivered
    /// speaks for what the tab shows.
    pub(super) fn stayed(&mut self) {
        self.end_worker_load();
        self.issued = None;
        self.loading = None;
        self.delivered = None;
    }

    /// Whether the tab may show `url` as its document. What is checked here is
    /// what the user reads: the text of the address, with the origin that a
    /// `blob:` one starts with.
    pub(super) fn may_show(&self, url: &Url, scope: &Scope) -> bool {
        let said = url.scheme != "blob" || !Url::parse_absolute(&url.path).is_some_and(|inner| inner.is_http())
            || url.path.strip_prefix(&url.origin()).is_some_and(|rest| rest.starts_with('/'));
        if !said || !url.is_canonical() { return false; }
        let named = self.issued.iter().chain(&self.loading).map(|r| &r.url).chain(self.delivered.iter().map(|(url, _)| url)).any(|u| same_target(u, url));
        let shown = self.committed.as_ref().is_some_and(|c| same_target(c, url));
        match url.scheme.as_str() {
            "about" => named || shown || url.is_inherited_document(),
            "http" | "https" | "blob" => {
                !scope.restrict || named || self.believes(url, scope)
                    || self.issued.as_ref().is_some_and(|r| r.url.origin() == url.origin())
            }
            "file" => named || shown || policy::allow_file(scope),
            // Content the document made itself, with an origin of its own.
            "data" => true,
            _ => named || shown,
        }
    }

    /// A window's address and origin as the renderer reports them.
    pub(super) fn claims_hold(&self, url: &Url, origin: &str, scope: &Scope) -> bool {
        let blank = url.is_inherited_document();
        // A blank document takes the origin the browser gave it.
        blank || self.may_show(url, scope)
            && (origin == "null" || origin == url.origin() || matches!(url.scheme.as_str(), "about" | "file"))
    }

    /// The renderer reports `url` committed: who asked for it, by the
    /// browser's record, or None when the tab was never given that address.
    /// `opaque`: the renderer says its origin is (see [`Self::settle_opaque`]).
    pub(super) fn commit(&mut self, url: &Url, opaque: bool, scope: &Scope) -> Option<EntrySource> {
        if !self.may_show(url, scope) {
            return None;
        }
        let issued = self.issued.take_if(|r| same_target(&r.url, url));
        let fetched = self.loading.take().filter(|r| same_target(self.delivered.as_ref().map_or(&r.url, |(url, _)| url), url));
        let request = fetched.or(issued);
        let asked = request.is_some();
        let source = match request {
            Some(request) => EntrySource::of(&request),
            // Nothing was asked for: the same document keeps its source, any
            // other descends from the one before it and is never the user's.
            None => match &self.committed {
                Some(c) if same_target(c, url) => self.source.clone(),
                Some(c) if c.is_http() => Some(EntrySource { client: self.client_of(c), referrer: None }),
                _ => None,
            }
            .unwrap_or(EntrySource { client: Initiator::default(), referrer: None }),
        };
        self.settle_opaque(opaque, asked);
        self.committed = Some(url.clone());
        self.source = Some(source.clone());
        Some(source)
    }

    /// An embedded document's commit, approved elsewhere.
    pub(super) fn committed_embedded(&mut self, url: &Url, opaque: bool) {
        self.settle_opaque(opaque, false);
        self.committed = Some(url.clone());
    }

    /// The document moved itself to `url` without loading: same origin only.
    pub(super) fn moved(&mut self, url: &Url, scope: &Scope) -> bool {
        let allowed = match &self.committed {
            Some(c) => {
                let origin = c.origin();
                origin == url.origin() && (origin != "null" || same_target(c, url))
            }
            None => self.may_show(url, scope),
        };
        if allowed {
            self.committed = Some(url.clone());
        }
        allowed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl DocumentState {
        fn read_order(&mut self, msg: &ToContent) {
            self.sent(msg);
            assert!(self.accept_load(&FromContent::LoadSeen(self.loads.sent())));
        }
    }

    #[test]
    fn a_tab_that_does_not_read_its_orders_has_few_of_them_kept() {
        let go = |n: usize, body: usize| {
            let mut request = Request::get(Url::parse_absolute(&format!("https://a.test/{n}")).unwrap()).from_client(Initiator::Browser);
            if body > 0 { request.body = Some(rabbithole_engine::net::Body { content_type: "text/plain".into(), data: vec![0; body] }); }
            ToContent::Navigate { request, push_history: true }
        };
        let kept = |state: &DocumentState| state.pending.iter().map(|o| o.is_some()).collect::<Vec<_>>();
        let mut state = DocumentState::default();
        for n in 1..=MOST_ORDERS + 2 { state.sent(&go(n, 0)); }
        // The tab reads them one by one all the same.
        for n in 1..=MOST_ORDERS + 2 {
            assert!(state.accept_load(&FromContent::LoadSeen(n as u32)));
            let path = state.issued.as_ref().map(|r| r.url.path.clone());
            assert_eq!(path, (n > 2).then(|| format!("/{n}")), "order {n}");
        }
        // Bodies count by their size; the last order stands whatever it weighs.
        let mut state = DocumentState::default();
        let half = MOST_ORDER_BYTES / 2;
        state.sent(&go(1, half));
        state.sent(&go(2, 0));
        state.sent(&go(3, half - 1000));
        assert_eq!(kept(&state), [true; 3]);
        state.sent(&go(4, half - 1000));
        assert_eq!(kept(&state), [false, true, true, true]);
        state.sent(&go(5, MOST_ORDER_BYTES + 1));
        assert_eq!(kept(&state), [false, false, false, false, true]);
    }

    #[test]
    fn a_load_without_a_document_leaves_no_claim_to_its_address() {
        let url = |s: &str| Url::parse_absolute(s).unwrap();
        let scope = Scope::new(vec!["https://a.test".into()], true);
        let mut state = DocumentState::default();
        let go = |to: &str| ToContent::Navigate { request: Request::get(url(to)).from_client(Initiator::Browser), push_history: true };
        state.read_order(&go("https://a.test/page"));
        assert!(state.commit(&url("https://a.test/page"), false, &scope).is_some());
        state.read_order(&go("https://b.test/file"));
        assert!(state.may_show(&url("https://b.test/file"), &scope));
        state.stayed();
        assert!(!state.may_show(&url("https://b.test/file"), &scope));
        assert!(state.may_show(&url("https://a.test/page"), &scope));
    }

    #[test]
    fn a_browser_page_in_a_web_process_does_not_act_for_the_user() {
        let url = |s: &str| Url::parse_absolute(s).unwrap();
        let target = Request::get(url("https://a.test/next")).from_client(Initiator::Browser);
        for (keys, page, browser) in [("internal:", "about:bookmarks", true), ("https://a.test", "about:reader?x", false)] {
            let scope = Scope::new(vec![keys.into()], true);
            let mut state = DocumentState::default();
            state.read_order(&ToContent::LoadHtml { url: url(page), html: String::new(), push_history: true });
            assert!(state.commit(&url(page), false, &scope).is_some(), "{page}");
            assert_eq!(*state.rebuild(&target, &scope).client() == Initiator::Browser, browser, "{page}");
        }
    }

    /// A service worker names the next address and no more: who asked, and
    /// how, is what the browser sent, with the worker's site as a hop.
    #[test]
    fn a_service_workers_redirect_is_one_hop_of_the_browsers_own_load() {
        let url = |s: &str| Url::parse_absolute(s).unwrap();
        let scope = Scope::new(vec!["https://login.test".into()], true);
        let (here, next) = (url("https://login.test/auth?x"), url("https://app.test/back"));
        let sent = |request: Request| {
            let mut state = DocumentState::default();
            state.read_order(&ToContent::Navigate { request, push_history: true });
            state
        };
        let app = url("https://app.test/page?secret");
        let state = sent(Request::get(here.clone()).with_referer(app.clone()).from_client(Initiator::of(&app)));
        let (_, request) = state.redirected(&next, ReferrerPolicy::UnsafeUrl, AddressSpace::Public, &scope).unwrap();
        assert_eq!((&request.url, request.method.as_str(), request.dest), (&next, "GET", Destination::Document));
        assert_eq!(request.client().origin().as_deref(), Some("https://app.test"));
        assert_eq!(request.referer.map(|r| r.to_string()).as_deref(), Some("https://app.test/"), "cut for the hop before");
        let context = request.navigation_redirect.unwrap();
        assert_eq!((context.site(), context.same_site_chain()), ("cross-site", false), "back to its own site by way of another");
        // Not to the worker's own site, a local address, or for another load.
        for address in ["https://www.login.test/", "file:///etc/hosts", "about:blank", "https://user@app.test/"] {
            assert!(state.redirected(&url(address), ReferrerPolicy::Origin, AddressSpace::Public, &scope).is_none(), "{address}");
        }
        let form = Request::post(here.clone(), rabbithole_engine::net::Body { content_type: "text/plain".into(), data: Vec::new() });
        for state in [DocumentState::default(), sent(form), sent(Request::get(app))] {
            assert!(state.redirected(&next, ReferrerPolicy::Origin, AddressSpace::Public, &scope).is_none());
        }
    }

    #[test]
    fn a_document_shows_only_an_address_that_reads_as_itself() {
        let scope = Scope::new(vec!["https://a.test".into()], true);
        let own = Url::parse_absolute("https://www.a.test/").unwrap();
        let mut state = DocumentState::default();
        assert!(state.commit(&own, false, &scope).is_some());
        for host in ["b.test/x.a.test", "b.test#.a.test", "b.test?.a.test", "b.test\\.a.test", "b.test\r\n.a.test", "u@www.a.test"] {
            let mut url = own.clone();
            url.host = host.into();
            assert!(state.commit(&url, false, &scope).is_none(), "{host:?}");
            assert!(!state.may_show(&url, &scope) && !state.moved(&url, &scope) && !state.claims_hold(&url, &url.origin(), &scope), "{host:?}");
            assert_eq!(state.committed.as_ref(), Some(&own));
        }
        for (text, shown) in [("blob:https://www.a.test/1", true), ("blob:https://b.test@www.a.test/1", false), ("blob:https:www.a.test/1", false), ("blob:https://b.test/1", false)] {
            assert_eq!(state.may_show(&Url::parse_absolute(text).unwrap(), &scope), shown, "{text}");
        }
    }

    #[test]
    fn a_commit_of_another_address_leaves_the_issued_load_waiting() {
        let url = |s: &str| Url::parse_absolute(s).unwrap();
        let scope = Scope::new(vec!["https://a.test".into()], true);
        let mut state = DocumentState::default();
        state.read_order(&ToContent::Navigate { request: Request::get(url("https://a.test/typed")).from_client(Initiator::Browser), push_history: true });
        state.commit(&url("https://a.test/other"), false, &scope).expect("own site");
        assert_eq!(state.commit(&url("https://a.test/typed"), false, &scope).expect("issued").client, Initiator::Browser);
    }

    /// The response decides, whether the renderer says so or not; one it had
    /// from elsewhere (a service worker's) is what the renderer says.
    #[test]
    fn a_sandboxed_response_makes_an_opaque_document() {
        let url = |s: &str| Url::parse_absolute(s).unwrap();
        let elsewhere = Scope::new(vec!["https://b.test".into()], true);
        let page = url("https://a.test/page");
        let policy = |value: &str| vec![("content-security-policy".to_string(), value.to_string())];
        for (headers, claimed, opaque) in [
            (policy("sandbox allow-scripts"), false, true),
            (policy("sandbox allow-same-origin"), false, false),
            (policy("default-src 'self'"), false, false),
            (policy("default-src 'self'"), true, true),
        ] {
            let mut state = DocumentState::default();
            state.read_order(&ToContent::Navigate { request: Request::get(page.clone()).from_client(Initiator::Browser), push_history: true });
            state.delivered(&page, rabbithole_engine::response_is_opaque(&headers, &page));
            state.commit(&page, claimed, &elsewhere).expect("issued");
            assert_eq!(state.opaque, opaque, "{headers:?}");
            assert_eq!(state.may_use_origin("https://a.test", &elsewhere), !opaque, "{headers:?}");
            let asked = state.rebuild(&Request::get(url("https://a.test/next")).from_client(Initiator::of(&page)), &elsewhere);
            assert_eq!(matches!(asked.client(), Initiator::Opaque(Some(_))), opaque, "{headers:?}: {:?}", asked.client());
            // Committing it again without a new load, or a blank document
            // after it, takes nothing back.
            for again in [page.clone(), url("about:blank"), page.clone()] {
                if state.commit(&again, false, &Scope::new(vec!["https://a.test".into()], true)).is_some() {
                    assert_eq!(state.opaque, opaque, "{headers:?}: {again}");
                }
            }
            // The next document is judged by its own response.
            state.read_order(&ToContent::Navigate { request: Request::get(page.clone()).from_client(Initiator::Browser), push_history: true });
            state.delivered(&page, false);
            state.commit(&page, false, &elsewhere).expect("issued");
            assert!(!state.opaque);
        }
    }

    #[test]
    fn a_frames_response_decides_like_a_pages() {
        let url = |s: &str| Url::parse_absolute(s).unwrap();
        let scope = Scope::new(vec!["https://b.test".into()], true);
        let frame = url("https://a.test/frame");
        let mut state = DocumentState::default();
        for (delivered, claimed, opaque) in [(Some(true), false, true), (None, false, true), (Some(false), false, false), (None, true, true)] {
            if let Some(opaque) = delivered { state.delivered(&frame, opaque); }
            state.committed_embedded(&frame, claimed);
            assert_eq!((state.opaque, state.may_use_origin("https://a.test", &scope)), (opaque, !opaque), "{delivered:?} {claimed}");
            let asked = state.rebuild_frame(&Request::get(url("https://b.test/")).from_client(Initiator::of(&frame)), &scope);
            assert_eq!(matches!(asked.client(), Initiator::Opaque(Some(_))), opaque, "{delivered:?} {claimed}: {:?}", asked.client());
        }
    }

    #[test]
    fn an_origin_is_the_documents_or_one_of_a_site_of_the_process() {
        let url = |s: &str| Url::parse_absolute(s).unwrap();
        let web = Scope::new(vec!["https://a.test".into()], true);
        let none = Scope::new(vec!["internal:".into()], true);
        let mut state = DocumentState::default();
        assert!(!state.may_use_origin("https://b.test", &web), "nothing committed, foreign");
        assert!(state.may_use_origin("https://a.test", &web), "nothing committed, own site");
        assert!(!state.may_use_origin("https://a.test", &none));
        state.committed_embedded(&url("https://doc.test/page"), false);
        for (origin, scope, may) in [
            ("https://doc.test", &web, true),
            ("https://doc.test", &none, true),
            ("null", &web, false),
            ("https://www.a.test", &web, true),
            ("https://a.test/path", &web, false),
            ("https://b.test", &web, false),
            ("https://a.test", &none, false),
        ] {
            assert_eq!(state.may_use_origin(origin, scope), may, "{origin}");
        }
    }

    #[test]
    fn the_reader_view_keeps_who_asked_for_it() {
        let scope = Scope::new(vec!["https://a.test".into()], true);
        let page = Initiator::of(&Url::parse_absolute("https://b.test/list").unwrap());
        for client in [page, Initiator::Browser] {
            let source = Url::parse_absolute("https://a.test/article").unwrap();
            let shown = Url::parse(&crate::gui::reader_page::address(&source)).unwrap();
            let mut state = DocumentState::default();
            state.read_order(&ToContent::ShowReader { source, push_history: true, client: client.clone() });
            assert_eq!(state.commit(&shown, false, &scope).expect("issued").client, client);
        }
    }

    #[test]
    fn a_reader_address_stands_once_for_its_own_article() {
        let scope = Scope::new(vec!["https://a.test".into()], true);
        let url = |s: &str| Url::parse_absolute(s).unwrap();
        let source = url("https://a.test/article");
        let sent = || {
            let mut state = DocumentState::default();
            let shown = Url::parse(&crate::gui::reader_page::address(&source)).unwrap();
            state.read_order(&ToContent::Navigate { request: Request::get(shown).from_client(Initiator::Browser), push_history: true });
            state
        };
        let article = Request::get(source.clone());
        let mut state = sent();
        assert_eq!(*state.fetch_for(&article, &scope).client(), Initiator::Browser);
        assert_ne!(*state.fetch_for(&article, &scope).client(), Initiator::Browser, "once");
        for other in [Request::get(url("https://a.test/other")), Request::new("POST", source.clone())] {
            assert_ne!(*sent().fetch_for(&other, &scope).client(), Initiator::Browser);
        }
    }
}
