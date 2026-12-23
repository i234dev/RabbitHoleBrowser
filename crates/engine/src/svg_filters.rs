//! Document-scoped loading of same-origin resources used by SVG filters.

use super::{Loader, Page};
use rabbithole_gfx::Image;
use rabbithole_net::{decode_text, CredentialsMode, Destination, ReferrerPolicy, Request, RequestMode, Response, Url};
use rabbithole_svg::{filter::{FilterDef, FilterImage, ImageRef}, FilterResources, SvgTree};
use std::{cell::RefCell, collections::HashMap, sync::Arc};

#[derive(Default)]
pub(crate) struct Cache {
    images: RefCell<HashMap<String, Option<FilterImage>>>,
    documents: RefCell<HashMap<String, Option<Arc<SvgTree>>>>,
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
}

impl<'a> Resolver<'a> {
    pub fn for_page(loader: &'a Loader, page: &'a Page) -> Self {
        Self { loader, page_url: &page.url, inherited_origin: page.frame_origin.as_deref(), document: &page.url,
            base: &page.base_url, referrer_policy: page.referrer_policy, cache: &page.svg_filters, timings: &page.resource_timings }
    }

    fn within_budget(&self) -> bool {
        self.cache.images.borrow().len() + self.cache.documents.borrow().len() < self.loader.max_background_images
    }

    fn fetch(&self, url: &Url) -> Option<Response> {
        if !self.loader.load_images || !url.is_http() {
            return None;
        }
        let origin = self.inherited_origin.map(str::to_string).unwrap_or_else(|| self.page_url.origin());
        if url.origin() != origin {
            return None;
        }
        let mut request = Request::get(url.without_fragment())
            .with_dest(Destination::Image)
            .with_referer(self.page_url.clone())
            .with_referrer_policy(self.referrer_policy)
            .with_mode(RequestMode::SameOrigin, CredentialsMode::SameOrigin);
        request.set_client(rabbithole_net::Initiator::page(&origin)?);
        let mut fetcher = self.loader.fetcher.clone();
        crate::report_timings_to(&mut fetcher, self.timings);
        fetcher.max_body = 32 * 1024 * 1024;
        let response = fetcher.request(&request).ok()?;
        ((200..300).contains(&response.status) && response.url.origin() == origin).then_some(response)
    }

    fn at_document<'b>(&'b self, url: &'b Url) -> Resolver<'b> {
        Resolver { document: url, base: url, ..*self }
    }

    fn load_document(&self, url: &Url) -> Option<Arc<SvgTree>> {
        let key = url.without_fragment().to_string();
        if let Some(cached) = self.cache.documents.borrow().get(&key).cloned() {
            return cached;
        }
        if !self.within_budget() {
            return None;
        }
        // Mark this document before parsing it. Nested references may
        // otherwise load the same document again through a resource cycle.
        self.cache.documents.borrow_mut().insert(key.clone(), None);
        let loaded = self.fetch(url).and_then(|response| {
            if response.content_type != "image/svg+xml" {
                return None;
            }
            let source = decode_text(&response.body, response.charset.as_deref());
            let resolver = self.at_document(&response.url);
            SvgTree::parse_view_with_resources(&source, None, None, Some(&resolver)).map(Arc::new)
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

    fn filter(&self, url: &str) -> Option<(Arc<FilterDef>, Arc<SvgTree>)> {
        let url = self.base.join(url)?;
        let id = url.fragment.as_deref().filter(|id| !id.is_empty())?;
        if url.without_fragment() == self.document.without_fragment() {
            return None;
        }
        let document = self.load_document(&url)?;
        Some((document.imported_filter(id)?, document))
    }

    fn local_filter_id(&self, url: &str) -> Option<String> {
        let url = self.base.join(url)?;
        if url.without_fragment() != self.document.without_fragment() {
            return None;
        }
        url.fragment
    }
}
