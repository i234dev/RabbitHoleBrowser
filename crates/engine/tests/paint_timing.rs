//! Paint Timing and Largest Contentful Paint report what the document really
//! shows: no entries for an empty page, a first-contentful-paint once text
//! is visible, and a largest-contentful-paint entry for the biggest text block.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn engine() -> Engine {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e
}

fn load(engine: &mut Engine, html: &str) -> Page {
    let url = Url::parse("https://example.test/").unwrap();
    engine.load_html(html, url, Viewport { width: 400.0, height: 300.0 })
}

fn logs(page: &mut Page) -> Vec<String> {
    page.take_console().into_iter().map(|(_, m)| m).collect()
}

fn run_for(e: &mut Engine, p: &mut Page, ms: u64) -> Vec<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    let mut out = Vec::new();
    while std::time::Instant::now() < deadline {
        e.tick(p);
        out.extend(logs(p));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    out
}

const REPORT: &str = "<script>addEventListener('load', () => setTimeout(() => setTimeout(() => console.log(\
    performance.getEntriesByType('paint').map((e) => e.name).join(), \
    performance.getEntriesByType('largest-contentful-paint').length), 50), 0));</script>";

#[test]
fn empty_page_reports_no_paint_entries() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("<!doctype html><body><div id=x style='width:100px;height:100px'></div>   {REPORT}"));
    let out = run_for(&mut e, &mut p, 800);
    assert_eq!(out, vec![" 0"]);
}

#[test]
fn text_page_reports_first_contentful_paint_and_lcp() {
    let mut e = engine();
    let mut p = load(&mut e, &format!("<!doctype html><body><p style='font:20px sans-serif'>Hello world</p>{REPORT}"));
    let out = run_for(&mut e, &mut p, 800);
    assert_eq!(out, vec!["first-paint,first-contentful-paint 1"]);
}

#[test]
fn gradient_and_hidden_content_are_not_contentful() {
    let mut e = engine();
    let html = "<!doctype html><body><div style='width:100px;height:100px;background-image:linear-gradient(red,blue)'></div>\
        <div style='visibility:hidden'>hidden</div><div style='opacity:0'>transparent</div><div style='display:none'>none</div>";
    let mut p = load(&mut e, &format!("{html}{REPORT}"));
    let out = run_for(&mut e, &mut p, 800);
    assert_eq!(out, vec![" 0"]);
}

#[test]
fn late_buffered_lcp_observer_gets_the_entry_after_the_tracker_stopped() {
    let mut e = engine();
    let script = "<script>addEventListener('load', () => setTimeout(() => { \
        const got = []; \
        const po = new PerformanceObserver((l) => got.push(...l.getEntries().map((e) => e.entryType))); \
        po.observe({ type: 'largest-contentful-paint', buffered: true }); \
        setTimeout(() => console.log(performance.getEntriesByType('paint').map((e) => e.name).join(), got.join()), 80); \
    }, 600));</script>";
    let mut p = load(&mut e, &format!("<!doctype html><body><p style='font:20px sans-serif'>Hello world</p>{script}"));
    let out = run_for(&mut e, &mut p, 1500);
    assert_eq!(out, vec!["first-paint,first-contentful-paint largest-contentful-paint"]);
}

#[test]
fn elementtiming_attribute_alone_starts_element_tracking_for_a_late_reader() {
    let mut e = engine();
    let script = "<script>addEventListener('load', () => setTimeout(() => { \
        const got = []; \
        const po = new PerformanceObserver((l) => got.push(...l.getEntries().map((e) => e.identifier))); \
        po.observe({ type: 'element', buffered: true }); \
        setTimeout(() => console.log(got.join()), 80); \
    }, 400));</script>";
    let mut p = load(&mut e, &format!("<!doctype html><body><p elementtiming='hero' style='font:20px sans-serif'>Hello</p>{script}"));
    let out = run_for(&mut e, &mut p, 1200);
    assert_eq!(out, vec!["hero"]);
}

/// A list replaced many times in one task from parsed documents: what is in
/// the page at the end is what paints, also where a node left and came back,
/// and the page's own observer still gets every record.
#[test]
fn a_list_rebuilt_in_one_task_reports_what_stays() {
    let mut e = engine();
    let html = "<!doctype html><body><ul style='margin:0;font:20px sans-serif'></ul><script>
        const ul = document.querySelector('ul');
        let seen = 0;
        new MutationObserver((list) => { seen += list.length; }).observe(ul, { childList: true });
        const kept = document.createElement('li'); kept.id = 'kept'; kept.textContent = 'the widest text of the whole list by far';
        addEventListener('load', () => {
            for (let i = 0; i < 30; i++) ul.replaceChildren(...new DOMParser().parseFromString('<li>one</li><li>two</li>', 'text/html').body.childNodes);
            ul.append(kept); kept.remove(); ul.append(kept);
            new PerformanceObserver((l) => { for (const x of l.getEntries()) console.log(seen, x.element.id); }).observe({ type: 'largest-contentful-paint', buffered: true });
        });
        setTimeout(() => console.log(performance.getEntriesByType('paint').map((x) => x.name).join()), 600);
    </script>";
    let mut p = load(&mut e, html);
    assert_eq!(run_for(&mut e, &mut p, 1200), ["33 kept", "first-paint,first-contentful-paint"]);
}
