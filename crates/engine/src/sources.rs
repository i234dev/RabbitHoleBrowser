//! What a document lets its style ask for: its policies' source lists, for
//! the images and fonts that its sheets name, wherever they are asked for.

use crate::{hash_of, refuses, Page, StyleViolation};
use rabbithole_dom::Document;
use rabbithole_net::{csp::{self, Policy, Violation}, Url};
use std::cell::RefCell;

/// A request that violates a policy, which may only want a report.
pub(crate) struct Found {
    effective: &'static str,
    pub url: Url,
    pub violations: Vec<Violation>,
}

/// The source lists of a document, and the violations found with them.
pub(crate) struct Sources<'a> {
    pub csp: &'a [Policy],
    found: RefCell<Vec<Found>>,
}

impl<'a> Sources<'a> {
    pub fn new(csp: &'a [Policy]) -> Sources<'a> {
        Sources { csp, found: RefCell::default() }
    }

    /// Whether `url` may be asked for, or taken from a cache.
    pub fn ask(&self, effective: &'static str, url: &Url) -> bool {
        self.csp.is_empty() || self.note(effective, url, csp::check_request(self.csp, effective, url, &self.csp[0].client()))
    }

    /// Whether what `url` answered, through the `origins` of its redirects,
    /// may be used. (Its own was looked at when it was asked for.)
    pub fn accept(&self, effective: &'static str, url: &Url, origins: &[String]) -> bool {
        let own = url.origin();
        self.csp.is_empty() || self.note(effective, url, way(origins.iter().filter(|origin| **origin != own), |hop| csp::check_url(self.csp, effective, hop, true)))
    }

    pub fn take(self) -> Vec<Found> {
        self.found.into_inner()
    }

    fn note(&self, effective: &'static str, url: &Url, violations: Vec<Violation>) -> bool {
        let allowed = !refuses(&violations);
        if !violations.is_empty() {
            self.found.borrow_mut().push(Found { effective, url: url.clone(), violations });
        }
        allowed
    }
}

/// The violations of a response that came through `origins`, one of each
/// policy. (Paths do not count after a redirect: the origins are enough.)
pub(crate) fn way<'o>(origins: impl IntoIterator<Item = &'o String>, check: impl Fn(&Url) -> Vec<Violation>) -> Vec<Violation> {
    let mut out: Vec<Violation> = Vec::new();
    for origin in origins {
        let Some(hop) = Url::parse_absolute(&format!("{origin}/")) else { continue };
        for v in check(&hop) {
            if !out.iter().any(|o| o.report_only == v.report_only && o.original_policy == v.original_policy) {
                out.push(v);
            }
        }
    }
    out
}

impl Page {
    /// Queue the reports of `found` at the document, each request once.
    pub(crate) fn report_found(&mut self, found: Vec<Found>) {
        for Found { effective, url, violations } in found {
            if self.csp_style_reported.insert((Document::ROOT, hash_of(&(effective, url.to_string())))) {
                self.csp_style_violations.push(StyleViolation { node: Document::ROOT, effective, url: Some(url), source: String::new(), found: violations });
            }
        }
    }
}
