//! Document-scoped SVG resources. Only an explicit CSS filter CORS
//! request can use an external origin. References made by the SVG
//! itself and documents loaded by `<use>` keep their same-origin rule.

use super::{Engine, Loader, Page};
use rabbithole_css::urls::UrlRequest;
use rabbithole_gfx::Image;
use rabbithole_net::{decode_text, CredentialsMode, Destination, ReferrerPolicy, Request, RequestMode, Response, Url};
use rabbithole_svg::{filter::{FilterDef, FilterImage, ImageRef}, FilterResources, SvgTree};
use std::{cell::RefCell, collections::HashMap, sync::Arc};

#[derive(Default)]
pub(crate) struct Cache {
    pub(crate) policies: Vec<rabbithole_net::csp::Policy>,
    images: RefCell<HashMap<String, Option<FilterImage>>>,
    documents: RefCell<HashMap<String, Option<Arc<SvgTree>>>>,
    used: RefCell<HashMap<String, UsedDocument>>,
    /// Some of `used` has not been asked for yet.
    wanted: std::cell::Cell<bool>,
}

/// A document named by `<use href="file.svg#id">`. It loads in the
/// background: a drawing without it is drawn again when it arrives.
enum UsedDocument {
    Wanted(Url),
    Loading,
    Done(Option<Arc<SvgTree>>),
}

/// Most of them one page may load, and the largest one.
const MAX_USED_DOCUMENTS: usize = 64;
const MAX_USED_BYTES: usize = 8 * 1024 * 1024;

/// A finished load: the document's key and its text, when it is one.
pub(crate) struct UsedArrival {
    key: String,
    source: Option<String>,
}

#[derive(Clone, Copy)]
pub(crate) struct Resolver<'a> {
    pub loader: &'a Loader,
    pub page_url: &'a Url,
    pub inherited_origin: Option<&'a str>,
    pub document: &'a Url,
    pub base: &'a Url,
    pub referrer_policy: ReferrerPolicy,
    pub cache: &'a Cache,
    /// The document's Resource Timing records.
    pub timings: &'a crate::ResourceTimings,
    pub restrictions: rabbithole_net::local_network::Restrictions,
}

/// A same-origin request or a CSS filter with explicit CORS.
struct Prepared {
    fetcher: rabbithole_net::Fetcher,
    request: Request,
    origin: String,
    csp: Vec<rabbithole_net::csp::Policy>,
}

impl Prepared {
    fn run(&self) -> Option<Response> {
        let (response, urls) = self.fetcher.request_with_url_list(&self.request).ok()?;
        let origins = crate::response_origins(&response, &urls);
        if !crate::sources::Sources::new(&self.csp).accept("img-src", &self.request.url, &origins) {
            return None;
        }
        let cors = self.request.mode == Some(RequestMode::Cors) && rabbithole_net::cors_enforced();
        ((200..300).contains(&response.status) && (cors || response.url.origin() == self.origin)).then_some(response)
    }
}

impl<'a> Resolver<'a> {
    pub fn for_page(loader: &'a Loader, page: &'a Page) -> Self {
        Self { loader, page_url: &page.url, inherited_origin: page.frame_origin.as_deref(), document: &page.url,
            base: &page.base_url, referrer_policy: page.referrer_policy, cache: &page.svg_filters, timings: &page.resource_timings, restrictions: page.network_restrictions }
    }

    fn within_budget(&self) -> bool {
        self.cache.images.borrow().len() + self.cache.documents.borrow().len() < self.loader.max_background_images
    }

    fn fetch(&self, url: &Url) -> Option<Response> {
        self.prepare(url, 32 * 1024 * 1024)?.run()
    }

    fn prepare(&self, url: &Url, max_body: usize) -> Option<Prepared> {
        self.prepare_with(url, max_body, None)
    }

    fn prepare_with(&self, url: &Url, max_body: usize, options: Option<&UrlRequest>) -> Option<Prepared> {
        if !self.loader.load_images || !url.is_http() || !crate::sources::Sources::new(&self.cache.policies).ask("img-src", url) {
            return None;
        }
        let origin = self.inherited_origin.map(str::to_string).unwrap_or_else(|| self.page_url.origin());
        let cors = options.and_then(|o| o.modifiers.cross_origin)
            .filter(|_| self.document == self.page_url && rabbithole_net::cors_enforced());
        if cors.is_none() && url.origin() != origin {
            return None;
        }
        let mut request = Request::get(url.without_fragment())
            .with_dest(Destination::Image)
            .with_referer(self.page_url.clone())
            .with_referrer_policy(self.referrer_policy)
            .with_mode(RequestMode::SameOrigin, CredentialsMode::SameOrigin);
        request.set_client(rabbithole_net::Initiator::page(&origin)?);
        if let Some(credentials) = cors {
            request.cors_from(credentials);
        }
        crate::apply_css_referrer(&mut request, options);
        let mut fetcher = self.loader.fetcher.clone();
        crate::report_timings_to(&mut fetcher, self.timings);
        fetcher.restrict_local_network(self.restrictions);
        fetcher.max_body = max_body;
        Some(Prepared { fetcher, request, origin, csp: self.cache.policies.clone() })
    }

    fn at_document<'b>(&'b self, url: &'b Url) -> Resolver<'b> {
        Resolver { document: url, base: url, ..*self }
    }

    fn load_document(&self, url: &Url, options: Option<&UrlRequest>) -> Option<Arc<SvgTree>> {
        if !self.cache.policies.is_empty()
            && rabbithole_net::csp::check_url(&self.cache.policies, "img-src", url, false).iter().any(|v| !v.report_only) {
            return None;
        }
        let key = url.without_fragment().to_string();
        let key = match options { Some(o) => o.key(&key), None => key };
        if let Some(cached) = self.cache.documents.borrow().get(&key).cloned() {
            return cached;
        }
        if !self.within_budget() {
            return None;
        }
        // Mark this document before parsing it. Nested references may
        // otherwise load the same document again through a resource cycle.
        self.cache.documents.borrow_mut().insert(key.clone(), None);
        let loaded = self.prepare_with(url, 32 * 1024 * 1024, options).and_then(|prepared| {
            let response = prepared.run()?;
            if response.content_type != "image/svg+xml" || !crate::css_integrity(options, &response, || true) {
                return None;
            }
            let source = decode_text(&response.body, response.charset.as_deref());
            // A foreign document granted as a filter cannot load further
            // resources using the embedding document's privileges.
            let resolver = self.at_document(&response.url);
            let local = url.origin() == prepared.origin && response.url.origin() == prepared.origin;
            let resources = local.then_some(&resolver as &dyn FilterResources);
            SvgTree::parse_view_with_resources(&source, None, None, resources).map(Arc::new)
        });
        self.cache.documents.borrow_mut().insert(key, loaded.clone());
        loaded
    }
}

impl FilterResources for Resolver<'_> {
    fn image(&self, url: &str) -> Option<FilterImage> {
        let url = self.base.join(url.trim())?;
        let key = url.to_string();
        if let Some(cached) = self.cache.images.borrow().get(&key).cloned() {
            return cached;
        }
        if !self.within_budget() || url.without_fragment() == self.document.without_fragment() {
            return None;
        }
        self.cache.images.borrow_mut().insert(key.clone(), None);
        let loaded = self.fetch(&url).and_then(|response| {
            if response.content_type == "image/svg+xml" {
                let source = decode_text(&response.body, response.charset.as_deref());
                let resolver = self.at_document(&response.url);
                FilterImage::parse_svg(&source, url.fragment.as_deref(), Some(&resolver))
            } else {
                Image::decode(&response.body).map(|image| FilterImage::Raster(ImageRef(Arc::new(image))))
            }
        });
        self.cache.images.borrow_mut().insert(key, loaded.clone());
        loaded
    }

    fn integrity_matches(&self, metadata: &str, body: &[u8]) -> bool {
        crate::sri_allows(metadata, true, body)
    }

    fn filter(&self, source: &rabbithole_style::ImageUrl) -> Option<(Arc<FilterDef>, Arc<SvgTree>)> {
        let url = self.base.join(source)?;
        let id = url.fragment.as_deref().filter(|id| !id.is_empty())?;
        if url.without_fragment() == self.document.without_fragment() {
            return None;
        }
        let document = self.load_document(&url, source.options().map(Arc::as_ref))?;
        Some((document.imported_filter(id)?, document))
    }

    fn used_document(&self, url: &str) -> Option<Arc<SvgTree>> {
        let url = self.base.join(url.trim())?;
        let key = url.without_fragment().to_string();
        let mut used = self.cache.used.borrow_mut();
        match used.get(&key) {
            Some(UsedDocument::Done(tree)) => return tree.clone(),
            Some(_) => {}
            None if used.len() < MAX_USED_DOCUMENTS => {
                used.insert(key, UsedDocument::Wanted(url));
                self.cache.wanted.set(true);
            }
            None => {}
        }
        None
    }

    fn local_filter_id(&self, url: &str) -> Option<String> {
        let url = self.base.join(url)?;
        if url.without_fragment() != self.document.without_fragment() {
            return None;
        }
        url.fragment
    }
}

impl Engine {
    /// Ask for the documents that drawings built since the last call use.
    pub(crate) fn start_used_documents(&self, page: &mut Page) {
        if !page.svg_filters.wanted.replace(false) {
            return;
        }
        let urls: Vec<Url> = page.svg_filters.used.borrow().values().filter_map(|u| match u {
            UsedDocument::Wanted(url) => Some(url.clone()),
            _ => None,
        }).collect();
        let policies = crate::page_csp(page);
        for url in urls {
            let key = url.without_fragment().to_string();
            // Content Security Policy: they are images.
            let allowed = policies.is_empty() || {
                let violations = rabbithole_net::csp::check_url(&policies, "img-src", &url, false);
                violations.iter().all(|v| v.report_only)
            };
            let prepared = if allowed { Resolver::for_page(&self.loader, page).prepare(&url, MAX_USED_BYTES) } else { None };
            let state = match prepared {
                Some(prepared) => {
                    let (tx, key, loader) = (page.resources.used_document_started(self.start), key.clone(), self.loader.clone());
                    std::thread::spawn(move || {
                        let source = prepared.run().filter(|r| r.content_type == "image/svg+xml")
                            .map(|r| decode_text(&r.body, r.charset.as_deref()));
                        tx(UsedArrival { key, source });
                        loader.notify_arrival();
                    });
                    UsedDocument::Loading
                }
                None => UsedDocument::Done(None),
            };
            page.svg_filters.used.borrow_mut().insert(key, state);
        }
    }

    /// A document arrived: draw the `<svg>` elements that use it again.
    pub(crate) fn used_document_arrived(&self, page: &mut Page, arrival: UsedArrival) {
        // (What it refers to outside itself is not loaded.)
        let tree = arrival.source.and_then(|s| SvgTree::parse_view(&s, None, None)).map(Arc::new);
        let found = tree.is_some();
        page.svg_filters.used.borrow_mut().insert(arrival.key.clone(), UsedDocument::Done(tree));
        if !found {
            return;
        }
        let users: Vec<_> = {
            let doc = &page.doc;
            doc.shadow_including_descendants(rabbithole_dom::Document::ROOT).into_iter().filter(|&n| {
                doc.is_element(n, "use") && doc.attr(n, "href").or_else(|| doc.attr(n, "xlink:href")).is_some_and(|href| {
                    href.contains('#') && !href.trim_start().starts_with('#')
                        && page.base_url.join(href.trim()).is_some_and(|u| u.without_fragment().to_string() == arrival.key)
                })
            }).collect()
        };
        for n in users {
            crate::incremental::redraw_inline_svg(page, n);
        }
    }
}
