//! A navigation to another site, asked for by the browser before the tab gives
//! up its page.
//!
//! The tab's renderer is replaced when the answer's head is here and brings a
//! document. Until then the page the user is on stays, whole: a download and a
//! response without content end the navigation with nothing changed. The
//! redirects are followed here, each hop under the policy of its own site, and
//! the renderer of the last one is given the open response: the server is
//! asked once.
//!
//! The request is the one the browser would have sent the new renderer: who
//! asked, the referrer and the state of the redirect chain are in it from the
//! start, whatever the page does meanwhile. No body is read here.

use super::*;
use crate::gui::auth::Asker;
use rabbithole_engine::net::csp::RefusedForm;
use rabbithole_engine::net::{BrokeredResponse, RedirectHandoff};

/// How a navigation without a renderer ended.
#[derive(Clone)]
pub(crate) struct Arrived {
    pub token: u64,
    pub end: End,
    /// How often the navigation went to another site so far.
    pub handoffs: u8,
}

#[derive(Clone)]
pub(crate) enum End {
    /// A document or an error for the tab to show.
    Document(Answer),
    /// Neither: a download, or no content.
    Nothing,
    /// A redirect the submitting document does not allow its forms.
    Refused(RefusedForm),
    /// From site to site without an end.
    TooMany,
    /// A redirect to another program (see `app_links`).
    App(Box<Request>),
}

impl std::fmt::Debug for Arrived {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let end = match self.end { End::Document(_) => "document", End::Nothing => "nothing", End::Refused(_) => "refused", End::TooMany => "too many redirects", End::App(_) => "another program" };
        write!(f, "Arrived({}, {end})", self.token)
    }
}

/// The open response to `request` (its last hop between sites), or the error.
/// None: the chain came back to the site of the page on show, whose renderer
/// may have a service worker for it and asks itself.
#[derive(Clone)]
pub(crate) struct Answer {
    pub request: Request,
    open: Arc<Mutex<Option<Open>>>,
}

/// A response nobody reads yet. Dropped, it ends the transfer.
struct Open(Option<Result<BrokeredResponse, FetchError>>);

impl Drop for Open {
    fn drop(&mut self) {
        if let Some(Ok(mut response)) = self.0.take() {
            if let Some(abort) = response.abort.take() { abort(); }
        }
    }
}

/// A navigation in flight, owned by its tab. Dropped, it is cancelled.
pub(crate) struct Early {
    pub token: u64,
    pub push_history: bool,
    /// The page on show asked for it. What the user asked for that page may
    /// not replace unasked.
    pub by_page: bool,
    /// The process the answer will be shown in, if it was started already.
    pub ahead: Option<super::ahead::Ahead>,
    cancelled: CancelToken,
}

impl Drop for Early {
    fn drop(&mut self) { self.cancelled.cancel_in_background(); }
}

/// What the browser knows of the tab a navigation is for.
pub(crate) struct ForTab {
    pub tab: u64,
    pub epoch: u64,
    /// The site of its renderer.
    pub home: Option<String>,
    /// How often the navigation went to another site before.
    pub handoffs: u8,
    pub fetcher: Fetcher,
    pub settings: ContentSettings,
    pub next_download_id: Arc<AtomicU64>,
    pub sink: Sink,
}

/// Ask for `request`; the answer comes to the tab as `FromContent::Arrived`.
/// None: no thread could be started.
pub(crate) fn start(request: Request, push_history: bool, by_page: bool, to: ForTab) -> Option<Early> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let token = NEXT.fetch_add(1, Ordering::Relaxed);
    let cancelled = CancelToken::new();
    let stop = cancelled.clone();
    let run = move || {
        let mut handoffs = to.handoffs;
        let end = ask(request, &to, &stop, &mut handoffs);
        if !stop.is_cancelled() {
            (to.sink)(to.tab, to.epoch, FromContent::Arrived(Arrived { token, end, handoffs }));
        }
    };
    spawn_stream_thread("rabbithole-early".into(), run).then_some(Early { token, push_history, by_page, ahead: None, cancelled })
}

fn ask(mut request: Request, to: &ForTab, stop: &CancelToken, handoffs: &mut u8) -> End {
    let source = crate::profile::EntrySource::of(&request);
    request.dest = rabbithole_engine::net::Destination::Document;
    request.main_navigation = true;
    // (A redirect that a service worker gave has not been judged.)
    if let Some(form) = request.form_action.as_ref().filter(|_| request.navigation_redirect.is_some()).and_then(|form| form.refuses(&request.url)) {
        return End::Refused(form);
    }
    loop {
        if stop.is_cancelled() { return End::Nothing; }
        let asked = request.clone();
        request.cancel = Some(stop.clone());
        let (result, next) = hop(request, to, stop);
        if stop.is_cancelled() { drop(Open(Some(result))); return End::Nothing; }
        if let Some(next) = next {
            if next.url.leaves_browser() { return End::App(Box::new(next)); }
            let Some(n) = sites::handoffs(*handoffs, true) else { return End::TooMany };
            *handoffs = n;
            if to.home.as_deref() == Some(&*sites::key_for_url(&next.url)) {
                return End::Document(Answer { request: next, open: Arc::default() });
            }
            request = next;
            continue;
        }
        let response = match result {
            Ok(response) => response,
            Err(error) => return match RefusedForm::parse(&error.to_string()) {
                Some(form) => End::Refused(form),
                None => answer(asked, Err(error)),
            },
        };
        if matches!(response.status, 204 | 205) {
            drop(Open(Some(Ok(response))));
            return End::Nothing;
        }
        if nav::is_download(&response) {
            nav::save(response, source, &to.settings, &to.next_download_id, &to.sink, (to.tab, to.epoch));
            return End::Nothing;
        }
        return answer(asked, Ok(response));
    }
}

fn answer(mut request: Request, result: Result<BrokeredResponse, FetchError>) -> End {
    // (Nothing the next site has to know.)
    request.form_action = None;
    End::Document(Answer { request, open: Arc::new(Mutex::new(Some(Open(Some(result))))) })
}

/// One site's part of the chain, by the rules of a process for that site. A
/// redirect that leaves it gives the request for the next.
fn hop(request: Request, to: &ForTab, stop: &CancelToken) -> (Result<BrokeredResponse, FetchError>, Option<Request>) {
    let scope = Scope::new(vec![sites::key_for_url(&request.url)], true);
    let refused = |why: &str| (Err(FetchError::Other(format!("refused by the browser: {why}"))), None);
    let mut plan = match policy::plan_net(request, &scope) {
        Ok(plan) => plan,
        Err(policy::Refusal(why)) => return refused(why),
    };
    let moved: Arc<Mutex<Option<Request>>> = Arc::default();
    let (next, hosts) = (moved.clone(), scope.clone());
    plan.request.redirect_handoff = Some(RedirectHandoff(Arc::new(move |hop| {
        if !crate::gui::app_links::taken(&hop.request.url) && !hop.request.url.is_http() || hosts.hosts(&hop.request.url) { return false; }
        *lock(&next) = Some(hop.request.clone());
        true
    })));
    let guard = match frame_gate::Boundary::install(scope, &mut plan, true) {
        Ok(guard) => guard,
        Err(error) => return (Err(error), None),
    };
    if let Err(why) = response::limit_request(&mut plan.request) { return refused(why); }
    let mut fetcher = to.fetcher.clone();
    fetcher.orb = false;
    fetcher.block_trackers = crate::profile::blocking_for(to.settings.block_trackers, &to.settings.adblock_allowed, &plan.request.url);
    if !plan.credentials {
        fetcher.cookies = None;
        fetcher.cookie_broker = None;
        fetcher.auth = Arc::default();
    } else {
        let stop = stop.clone();
        fetcher.auth_prompt = Some(Arc::new(Asker { tab: to.tab, epoch: to.epoch, sink: to.sink.clone(), gone: Box::new(move || stop.is_cancelled()) }));
    }
    let result = LocalNetworkBroker { fetcher }.run(&plan.request, true, None);
    if let Some(next) = lock(&moved).take() {
        drop(Open(Some(result)));
        return (Err(FetchError::Other("moved".into())), Some(next));
    }
    let result = result.map_err(|error| guard.redirect_error(error)).and_then(|response| {
        if guard.allows_chain(&response.url, &response.url_list) { return Ok(response); }
        drop(Open(Some(Ok(response))));
        Err(FetchError::Other("navigation refused by the browser".into()))
    });
    (result, None)
}

/// Answers for renderers that have not asked yet, one for each at most.
static OFFERS: Mutex<Vec<(For, Request, Open)>> = Mutex::new(Vec::new());

/// A tab in a renderer process: its pid, the tab and the epoch.
pub(crate) type For = (u32, u64, u64);

impl Answer {
    /// Give the response to the renderer's tab, which is about to be sent
    /// [`Self::request`]. It is dropped with that tab.
    pub(crate) fn offer(&self, to: For) {
        withdraw(to);
        if let Some(open) = lock(&self.open).take() {
            lock(&OFFERS).push((to, self.request.clone(), open));
        }
    }
}

/// The renderer went away or was sent elsewhere.
pub(super) fn withdraw(from: For) {
    let gone: Vec<_> = {
        let mut offers = lock(&OFFERS);
        let (gone, kept) = offers.drain(..).partition(|(to, _, _)| *to == from);
        *offers = kept;
        gone
    };
    drop(gone);
}

/// The answer kept for the navigation `request` of a renderer's tab.
pub(super) fn take(by: For, request: &Request) -> Option<Result<BrokeredResponse, FetchError>> {
    let mut offers = lock(&OFFERS);
    let at = offers.iter().position(|(to, _, _)| *to == by)?;
    let (_, asked, mut open) = offers.swap_remove(at);
    drop(offers);
    // An answer is for what was asked, the form sent with it included.
    let same = asked.method == request.method && nav::same_target(&asked.url, &request.url) && asked.body == request.body;
    if same { open.0.take() } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_given_once_and_only_for_what_was_asked() {
        let form = |url: &str, data: &str| {
            let mut r = Request::new("POST", Url::parse_absolute(url).unwrap());
            r.body = Some(rabbithole_engine::net::Body { content_type: "text/plain".into(), data: data.into() });
            r
        };
        let to = (u32::MAX, 1, 1);
        let asked = form("https://a.test/", "a=1");
        let mut get = asked.clone();
        (get.method, get.body) = ("GET".into(), None);
        for (request, given) in [(asked.clone(), true), (form("https://a.test/", "a=2"), false), (form("https://a.test/b", "a=1"), false), (get, false)] {
            let End::Document(answer) = answer(asked.clone(), Err(FetchError::Other("the answer".into()))) else { unreachable!() };
            answer.offer(to);
            assert!(take((u32::MAX, 1, 2), &request).is_none(), "another tab's");
            assert_eq!(take(to, &request).is_some(), given, "{} {}", request.method, request.url);
            assert!(take(to, &asked).is_none(), "once");
        }
    }
}
