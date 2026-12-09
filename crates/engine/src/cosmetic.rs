//! Element hiding for the ad blocker's cosmetic filters.
//!
//! `Loader::cosmetic_sheet` is called when a page is built (after parsing)
//! and once more when the `load` event fires; the result is cached in
//! `Page::cosmetic_sheet` and appended to later sheet collections. It turns the filter lists' selectors
//! for the page's host into one extra author sheet, appended last:
//! `sel1,sel2,...{display:none!important}`. The document is walked once for
//! its class names and ids, so generic selectors are included only when
//! their class or id occurs in the page. Pages that are not http(s) (about:,
//! rabbithole:, file:, data:) and loaders with blocking off are untouched.

use super::{parsed_sheet_cached, Loader};
use rabbithole_adblock::DocKeys;
use rabbithole_css::Stylesheet;
use rabbithole_dom::Document;
use rabbithole_net::Url;
use std::collections::HashMap;

impl Loader {
    /// Does cosmetic filtering apply to documents at `page`?
    pub(crate) fn cosmetic_filtering_applies(&self, page: &Url) -> bool {
        self.fetcher.block_trackers && page.is_http()
    }

    pub(crate) fn cosmetic_sheet(&self, doc: &Document, page: Option<&Url>) -> Option<Stylesheet> {
        let page = page.filter(|p| self.cosmetic_filtering_applies(p))?;
        // Until the engine is built (first moments of a process) there is
        // nothing to hide; the load-event pass picks it up.
        let engine = rabbithole_adblock::engine()?;
        let host = page.host.trim_end_matches('.').to_ascii_lowercase();
        if !engine.cosmetics_possible(&host) {
            return None;
        }
        let mut keys = DocKeys::default();
        for n in doc.descendants(Document::ROOT) {
            let Some(el) = doc.element(n) else { continue };
            if let Some(id) = el.attr("id").filter(|i| !i.is_empty()) {
                if !keys.ids.contains(id) {
                    keys.ids.insert(id.to_string());
                }
            }
            if let Some(class) = el.attr("class") {
                for c in class.split_ascii_whitespace() {
                    if !keys.classes.contains(c) {
                        keys.classes.insert(c.to_string());
                    }
                }
            }
        }
        let selectors: Vec<String> = engine
            .hidden_selectors(&host, &keys)
            .into_iter()
            .filter(|s| selector_is_valid(s))
            .collect();
        if selectors.is_empty() {
            return None;
        }
        let css = format!("{}{{display:none!important}}", selectors.join(","));
        let mut sheet = parsed_sheet_cached(&css, None, "adblock-cosmetic", || {
            rabbithole_css::parse_stylesheet(&css)
        });
        sheet.source_id = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            css.hash(&mut h);
            h.finish() | 1
        };
        Some(sheet)
    }
}

/// One selector the CSS parser accepts on its own (a single invalid
/// selector would otherwise drop the whole selector list).
fn selector_is_valid(sel: &str) -> bool {
    rabbithole_tls::thread_local! {
        static CACHE: std::cell::RefCell<HashMap<String, bool>> = std::cell::RefCell::new(HashMap::new());
    }
    if let Some(v) = CACHE.with(|c| c.borrow().get(sel).copied()) {
        return v;
    }
    let sheet = rabbithole_css::parse_stylesheet(&format!("{sel}{{display:none}}"));
    let ok = sheet.rules.len() == 1;
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() > 20_000 {
            c.clear();
        }
        c.insert(sel.to_string(), ok);
    });
    ok
}
