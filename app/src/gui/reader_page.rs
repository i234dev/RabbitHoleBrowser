//! Reader view (`about:reader?url=<original>`): the page generated from the
//! article that `rabbithole_engine::reader` extracts from the original
//! document.
//!
//! The extraction runs on the tab's content thread, which owns the DOM. The
//! extracted article is cached there (one entry, keyed by the original URL)
//! so that reloading the reader page or switching the theme re-renders
//! without the original document. If the cache has no entry for the URL (for
//! instance after a session restore) the tab goes back to the original page.

use std::cell::RefCell;

use rabbithole_engine::net::{Initiator, Url};
use rabbithole_engine::reader::{self, Article};
use rabbithole_engine::Page;

use super::pages::{escape, is_dark, percent_encode};

rabbithole_tls::thread_local! {
    /// Last extraction on this content thread: original URL and the result
    /// (`None`: the page is not an article).
    static CACHE: RefCell<Option<(String, Option<Article>)>> = const { RefCell::new(None) };
}

/// What the content thread should show for a reader request.
pub enum Reader {
    Article(Article),
    /// The document is not an article.
    Unavailable,
    /// Neither the document nor a cached extraction is at hand.
    Missing,
}

fn key(url: &Url) -> String {
    let mut u = url.clone();
    u.fragment = None;
    u.to_string()
}

/// Article for `source`: extracted from the live `page` when it is that
/// document, otherwise from the cache.
pub fn resolve(page: Option<&Page>, source: &Url) -> Reader {
    let k = key(source);
    if let Some(p) = page.filter(|p| key(&p.url) == k) {
        let article = reader::extract(&p.doc, &p.base_url);
        CACHE.with(|c| *c.borrow_mut() = Some((k, article.clone())));
        return article.map(Reader::Article).unwrap_or(Reader::Unavailable);
    }
    CACHE.with(|c| match c.borrow().as_ref() {
        Some((ck, a)) if *ck == k => a
            .clone()
            .map(Reader::Article)
            .unwrap_or(Reader::Unavailable),
        _ => Reader::Missing,
    })
}

/// `about:reader?url=...` address of the reader view of `source`.
pub fn address(source: &Url) -> String {
    format!("about:reader?url={}", percent_encode(&source.to_string()))
}

/// The original page's URL from an `about:reader?url=...` address that
/// `client` asked for. Only the user reads a local file this way.
pub fn source_of(about: &Url, client: &Initiator) -> Option<Url> {
    let v = super::pages::query_value(about.query.as_deref(), "url")?;
    Url::parse(&v).filter(|u| matches!(u.scheme.as_str(), "http" | "https") || (u.scheme == "file" && *client == Initiator::Browser))
}

const CSS_LIGHT: &str =
    "--bg:#fbfaf7;--fg:#222;--muted:#6b6b6b;--link:#1a0dab;--rule:#e2dfd8;--code:#f0eee8;";
const CSS_DARK: &str =
    "--bg:#1b1c1e;--fg:#dcdcdc;--muted:#9a9a9a;--link:#8ab4f8;--rule:#38393c;--code:#27282b;";

fn shell(title: &str, body: &str) -> String {
    let vars = if is_dark() { format!(":root{{{CSS_DARK}}}") } else { format!(":root{{{CSS_LIGHT}}}@media (prefers-color-scheme:dark){{:root{{{CSS_DARK}}}}}") };
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{}</title><style>\
{vars}\
body{{margin:0;background:var(--bg);color:var(--fg);font-family:Georgia,'Times New Roman',serif;font-size:19px;line-height:1.6}}\
.reader{{max-width:38em;margin:0 auto;padding:28px 18px 64px 18px}}\
.reader a{{color:var(--link);text-decoration:underline}}\
.meta{{font-family:sans-serif;font-size:14px;color:var(--muted);margin:0 0 4px 0}}\
.meta a{{color:var(--muted)}}\
h1{{font-size:1.8em;line-height:1.2;margin:6px 0 10px 0}}\
.byline{{font-family:sans-serif;font-size:15px;color:var(--muted);margin:0 0 22px 0;padding-bottom:16px;border-bottom:1px solid var(--rule)}}\
.lead{{display:block;max-width:100%;height:auto;margin:0 0 22px 0}}\
h2,h3,h4,h5,h6{{line-height:1.25;margin:1.6em 0 0.5em 0}}h2{{font-size:1.4em}}h3{{font-size:1.2em}}h4,h5,h6{{font-size:1em}}\
p{{margin:0 0 1em 0}}\
img{{max-width:100%;height:auto}}\
figure{{margin:1.2em 0}}figcaption{{font-family:sans-serif;font-size:14px;color:var(--muted);margin-top:6px}}\
blockquote{{margin:1em 0;padding:0 0 0 1em;border-left:3px solid var(--rule);color:var(--muted)}}\
pre{{background:var(--code);padding:12px;overflow:auto;font-size:15px;line-height:1.4;white-space:pre-wrap;overflow-wrap:anywhere}}\
code{{font-family:monospace;font-size:0.9em;background:var(--code);padding:0 3px}}pre code{{background:none;padding:0}}\
ul,ol{{margin:0 0 1em 0;padding-left:1.5em}}li{{margin:0.2em 0}}\
table{{border-collapse:collapse;max-width:100%;margin:1em 0;font-size:16px}}td,th{{border:1px solid var(--rule);padding:4px 8px;vertical-align:top}}\
.note{{font-family:sans-serif;margin-top:60px}}\
</style></head><body><div class=\"reader\">{body}</div></body></html>",
        escape(title)
    )
}

/// The reader page for an extracted article of `source`.
pub fn article_html(a: &Article, source: &Url) -> String {
    let mut b = String::new();
    let site = a.site_name.as_deref().unwrap_or("");
    b.push_str(&format!(
        "<p class=\"meta\">{}{}<a href=\"{}\">View original</a></p>",
        if site.is_empty() {
            String::new()
        } else {
            format!("{} &middot; ", escape(site))
        },
        a.published
            .as_ref()
            .map(|d| format!("{} &middot; ", escape(d)))
            .unwrap_or_default(),
        escape(&source.to_string())
    ));
    if !a.title.is_empty() {
        b.push_str(&format!("<h1>{}</h1>", escape(&a.title)));
    }
    if let Some(by) = &a.byline {
        b.push_str(&format!("<p class=\"byline\">By {}</p>", escape(by)));
    } else {
        b.push_str("<div class=\"byline\" style=\"padding:0\"></div>");
    }
    if let Some(img) = &a.lead_image {
        b.push_str(&format!(
            "<img class=\"lead\" src=\"{}\" alt=\"\">",
            escape(img)
        ));
    }
    b.push_str(&a.content_html);
    let title = if a.title.is_empty() {
        "Reader view"
    } else {
        &a.title
    };
    shell(title, &b)
}

/// Shown when the page is not an article.
pub fn unavailable_html(source: &Url) -> String {
    shell(
        "Reader view not available",
        &format!(
            "<div class=\"note\"><h1>Reader view not available</h1><p>This page does not look like an article, so there is no clean text to show.</p><p><a href=\"{}\">View original</a></p></div>",
            escape(&source.to_string())
        ),
    )
}

impl super::App {
    /// Reader view applies to web pages (and local files), not to internal
    /// pages (including the reader page itself).
    pub(crate) fn reader_available(&self) -> bool {
        self.tab()
            .and_then(|t| t.current_url.as_ref())
            .map(|u| matches!(u.scheme.as_str(), "http" | "https" | "file"))
            .unwrap_or(false)
    }

    pub(crate) fn open_reader(&mut self, idx: usize) {
        let url = self.tabs.get(idx).and_then(|t| t.current_url.clone());
        match url {
            Some(u) if matches!(u.scheme.as_str(), "http" | "https" | "file") => {
                self.navigate_tab(idx, &address(&u), true)
            }
            _ => self.set_status("Reader view is only available for web pages".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn article() -> Article {
        Article {
            title: "A <b>title</b>".into(),
            byline: Some("Jane & Co".into()),
            site_name: Some("Example".into()),
            published: Some("2026-03-04".into()),
            lead_image: Some("https://example.com/a.jpg".into()),
            content_html: "<p>Body</p>".into(),
            text_len: 4,
        }
    }

    #[test]
    fn address_round_trips() {
        let src = Url::parse("https://example.com/a?b=1&c=2#frag").unwrap();
        let about = Url::parse(&address(&src)).unwrap();
        assert_eq!(
            (about.scheme.as_str(), about.path.as_str()),
            ("about", "reader")
        );
        assert_eq!(source_of(&about, &Initiator::Browser).unwrap().to_string(), src.to_string());
        assert!(
            source_of(&Url::parse("about:reader?url=javascript%3Aalert(1)").unwrap(), &Initiator::Browser).is_none()
        );
        assert!(source_of(&Url::parse("about:reader").unwrap(), &Initiator::Browser).is_none());
        let local = Url::parse(&address(&Url::parse("file:///a.html").unwrap())).unwrap();
        assert!(source_of(&local, &Initiator::Browser).is_some());
        assert!(source_of(&local, &Initiator::default()).is_none());
    }

    #[test]
    fn page_escapes_metadata_and_links_to_the_original() {
        let src = Url::parse("https://example.com/post").unwrap();
        let html = article_html(&article(), &src);
        assert!(html.contains("A &lt;b&gt;title&lt;/b&gt;") && !html.contains("<b>title"));
        assert!(
            html.contains("By Jane &amp; Co")
                && html.contains("href=\"https://example.com/post\">View original")
        );
        assert!(
            html.contains("<meta name=\"viewport\"")
                && html.contains("max-width:38em")
                && html.contains("<p>Body</p>")
        );
        assert!(unavailable_html(&src).contains("Reader view not available"));
    }

    #[test]
    fn cache_serves_reloads_and_misses_without_the_page() {
        let src = Url::parse("https://example.com/post").unwrap();
        assert!(matches!(resolve(None, &src), Reader::Missing));
        CACHE.with(|c| *c.borrow_mut() = Some((key(&src), Some(article()))));
        assert!(matches!(resolve(None, &src), Reader::Article(_)));
        let other = Url::parse("https://example.com/other").unwrap();
        assert!(matches!(resolve(None, &other), Reader::Missing));
    }

    #[test]
    fn the_view_is_dark_when_the_document_prefers_it() {
        use rabbithole_engine::{gfx::Canvas, Engine, Viewport};
        let src = Url::parse("https://example.com/post").unwrap();
        let mut corner = Vec::new();
        for dark in [false, true] {
            for (name, html) in [("reader", article_html(&article(), &src)), ("reader-missing", unavailable_html(&src))] {
                let mut engine = Engine::new_bundled_fonts_only();
                engine.set_prefers_dark(dark);
                let mut page = engine.load_html(&html, src.clone(), Viewport { width: 400.0, height: 600.0 });
                engine.flush_display_list(&mut page);
                let mut canvas = Canvas::new(400, 600);
                engine.render(&page, &mut canvas, 0.0, 0.0);
                crate::gui::snapshots::save_png(&canvas, &format!("{}-page-{name}.png", if dark { "dark" } else { "light" }));
                corner.push((canvas.data[400 * 595 + 3] & 0xff) > 0x80);
            }
        }
        assert_eq!(corner, [true, true, false, false], "a light corner");
    }
}
