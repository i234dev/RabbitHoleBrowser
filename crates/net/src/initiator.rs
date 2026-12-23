//! Who a request is made for, as SameSite cookies, `Origin`, Fetch Metadata,
//! CORS and the `file:` rule see it.

use crate::url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Initiator {
    /// The user or the browser itself: typed address, bookmark, another
    /// application, an entry restored from such a load.
    Browser,
    /// A document with a web origin, kept origin-only.
    Page(Url),
    /// An opaque or unknown document: cross-site to everything, `Origin: null`.
    /// The URL says where it came from, for mixed content, the `file:` rule and
    /// the broker's process attribution only.
    Opaque(Option<Url>),
}

/// Something nobody set is never taken for the user's own navigation.
impl Default for Initiator {
    fn default() -> Initiator {
        Initiator::Opaque(None)
    }
}

fn origin_only(url: &Url) -> Option<Url> {
    Url::parse_absolute(&format!("{}/", url.origin())).filter(Url::is_http)
}

impl Initiator {
    /// The initiator that a referrer source stands for.
    pub fn of(url: &Url) -> Initiator {
        match url.scheme.as_str() {
            "http" | "https" => origin_only(url).map_or_else(Initiator::default, Initiator::Page),
            "file" | "about" | "rabbithole" => Initiator::Opaque(Some(url.clone())),
            "blob" => Initiator::Opaque(origin_only(url)),
            _ => Initiator::Opaque(None),
        }
    }

    /// Whether `url` is one of the browser's own pages, whose loads are the
    /// user's: `rabbithole:` and `about:`, except the blank and srcdoc
    /// documents that web pages create.
    pub fn is_browser_page(url: &Url) -> bool {
        url.scheme == "rabbithole"
            || (url.scheme == "about"
                && matches!(url.path.as_str(), "home" | "newtab" | "about" | "version" | "history" | "bookmarks" | "downloads" | "settings" | "preferences" | "autocookies" | "crashes" | "media" | "text"))
    }

    /// A document whose serialized origin is `origin` (`null`: opaque).
    pub fn page(origin: &str) -> Option<Initiator> {
        Url::parse_absolute(&format!("{origin}/")).filter(Url::is_http).map(Initiator::Page)
    }

    /// The client of a document at `url` with serialized `origin`.
    pub fn of_document(origin: &str, url: &Url) -> Initiator {
        Initiator::page(origin).unwrap_or_else(|| match Initiator::of(url) {
            Initiator::Page(_) => Initiator::default(),
            other => other,
        })
    }

    /// The URL the request is made from, or descends from.
    pub fn creator(&self) -> Option<&Url> {
        match self {
            Initiator::Page(url) => Some(url),
            Initiator::Opaque(url) => url.as_ref(),
            Initiator::Browser => None,
        }
    }

    /// The URL that stands for the client in origin and site comparisons: an
    /// opaque one gets a URL that equals no other.
    pub(crate) fn client_url(&self) -> Option<Url> {
        match self {
            Initiator::Browser => None,
            Initiator::Page(url) => Some(url.clone()),
            Initiator::Opaque(_) => Url::parse_absolute("https://opaque-origin.invalid/"),
        }
    }

    /// The serialized origin, if the request has a client.
    pub fn origin(&self) -> Option<String> {
        match self {
            Initiator::Browser => None,
            Initiator::Page(url) => Some(url.origin()),
            Initiator::Opaque(_) => Some("null".into()),
        }
    }

    /// Whether the client is a secure context for mixed content.
    pub fn is_secure(&self) -> bool {
        self.creator().is_some_and(|c| matches!(c.scheme.as_str(), "https" | "wss"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Request;

    fn url(value: &str) -> Url {
        Url::parse_absolute(value).unwrap()
    }

    /// What script host requests rely on: one that names nobody is an opaque
    /// document's, never the browser's or the user's.
    #[test]
    fn a_request_without_a_client_is_an_opaque_documents() {
        let target = url("https://target.test/");
        let request = Request::get(target.clone());
        for client in [request.client(), &Initiator::default()] {
            assert_eq!(*client, Initiator::Opaque(None));
            assert_ne!(*client, Initiator::Browser);
            assert_eq!(client.origin().as_deref(), Some("null"));
            assert_eq!(crate::fetch::fetch_site(client, &target), "cross-site");
            assert!(!client.is_secure() && !crate::may_load_file(client));
        }
        assert_eq!(crate::fetch::fetch_site(&Initiator::Browser, &target), "none");
    }

    #[test]
    fn a_referrer_names_the_initiator_only_while_nothing_else_has() {
        let target = url("https://target.test/");
        assert_eq!(*Request::get(target.clone()).client(), Initiator::Opaque(None));
        let linked = Request::get(target.clone()).with_referer(url("https://a.test:8443/p?q#f"));
        assert_eq!(*linked.client(), Initiator::Page(url("https://a.test:8443/")));
        let data = Request::get(target.clone()).with_referer(url("data:text/html,x"));
        assert_eq!(*data.client(), Initiator::Opaque(None));
        let blank = Request::get(target.clone()).from_client(Initiator::page("https://a.test").unwrap()).with_referer(url("about:blank"));
        assert_eq!(*blank.client(), Initiator::Page(url("https://a.test/")));
        let typed = Request::get(target).from_client(Initiator::Browser).with_referer(url("https://a.test/"));
        assert_eq!(*typed.client(), Initiator::Browser);
    }

    #[test]
    fn an_opaque_client_set_explicitly_stays_opaque_in_either_order() {
        let (target, page) = (url("https://target.test/"), url("https://a.test/p"));
        for request in [
            Request::get(target.clone()).from_client(Initiator::default()).with_referer(page.clone()),
            Request::get(target.clone()).with_referer(page.clone()).from_client(Initiator::default()),
        ] {
            assert_eq!(*request.client(), Initiator::default());
        }
    }

    #[test]
    fn only_the_browser_and_local_documents_load_files() {
        assert!(crate::may_load_file(&Initiator::Browser));
        assert!(crate::may_load_file(&Initiator::of(&url("file:///a.html"))));
        for client in [Initiator::default(), Initiator::of(&url("https://a.test/")), Initiator::of(&url("data:text/html,x"))] {
            assert!(!crate::may_load_file(&client), "{client:?}");
        }
    }
}
