//! Dates, numbers and sorting without a locale follow `navigator.language`, as the user reads the rest of the page.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(languages: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    e.loader.fetcher.accept_language = languages.into();
    let page = e.load_html("<!doctype html><p>x</p>", Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    (e, page)
}

#[test]
fn numbers_and_dates_without_a_locale_speak_the_language_of_the_browser() {
    let js = "const d = new Date(2026, 0, 5); [navigator.language, new Intl.NumberFormat().resolvedOptions().locale, (12345.6).toLocaleString(), \
        (12345.6).toLocaleString('en-US'), d.toLocaleDateString(), d.toLocaleDateString(undefined, { month: 'long' }), d.toLocaleDateString([], { weekday: 'long' })].join('|')";
    for (languages, expected) in [
        ("es-ES,es;q=0.9,en;q=0.8", "es-ES|es-ES|12.345,6|12,345.6|5/1/2026|enero|lunes"),
        ("en-US,en;q=0.9", "en-US|en-US|12,345.6|12,345.6|1/5/2026|January|Monday"),
        ("de-DE", "de-DE|de-DE|12.345,6|12,345.6|5.1.2026|Januar|Montag"),
        // No data for it: English, as before.
        ("eo", "eo|en-US|12,345.6|12,345.6|1/5/2026|January|Monday"),
    ] {
        let (e, mut page) = load(languages);
        assert_eq!(e.eval_in_page(&mut page, js).trim_matches('\''), expected, "{languages}");
    }
}
