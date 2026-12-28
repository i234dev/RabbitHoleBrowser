//! The host's event tasks (`DOMContentLoaded`, `load`, `select`, `selectionchange` and the load and error events of
//! script elements) let the collector run while the page's listeners run: the same page gives the same result
//! with the collector off, collecting at every safe point (full and incremental), and under stress the collector
//! really runs inside the listeners.

use std::sync::Mutex;

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

/// Both tests set and remove `RH_GC_STRESS`, which belongs to the whole process: they run one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

fn load(html: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    for _ in 0..8 {
        engine.tick(&mut page);
    }
    (engine, page)
}

fn started(page: &mut Page) -> i64 {
    page.memory_census().gc.iter().map(|g| g[3]).sum()
}

/// One page per kind of task. The listener allocates (`heavy`) or does nothing (the baseline); it keeps a few objects
/// reachable from a global and records what it saw.
fn page(kind: &str, heavy: bool) -> String {
    let body = |tag: &str| {
        if heavy {
            format!("function() {{ var t = []; for (var q = 0; q < 400; q++) t.push({{ q: q, a: [q, '{tag}'] }}); keep.push(t[11]); out.push('{tag}:' + t.length + ':' + t[399].a[1]); }}")
        } else {
            format!("function() {{ keep.push({{ q: 11 }}); out.push('{tag}:400:{tag}'); }}")
        }
    };
    let wire = match kind {
        "select" => format!("var i = document.getElementById('i'); i.addEventListener('select', {}); i.select();", body("select")),
        "selectionchange" => format!("document.addEventListener('selectionchange', {}); document.getElementById('i').setSelectionRange(1, 2);", body("selectionchange")),
        "error" => format!("var s = document.createElement('script'); s.setAttribute('src', ''); s.addEventListener('error', {}); document.body.appendChild(s);", body("error")),
        // A document written after the load: its parser is script-created, which queues the DOMContentLoaded and load tasks.
        "dom" => format!("addEventListener('load', function() {{ setTimeout(function() {{ document.open(); document.write('<script>document.addEventListener(\\'DOMContentLoaded\\', ' + {dom:?} + ');<\\/script><p>x</p>'); document.close(); }}, 0); }});", dom = body("dom")),
        _ => unreachable!(),
    };
    format!(
        "<!doctype html><body><input id=i value=hello><script>var keep = [], out = []; {wire}</script>\
         <script>addEventListener('load', function() {{ setTimeout(function() {{ setTimeout(function() {{ setTimeout(function() {{ document.title = out.slice().sort().join(',') + '|' + keep.length; }}, 0); }}, 0); }}, 0); }});</script></body>"
    )
}

#[test]
fn event_tasks_run_their_listeners_with_the_collector_on() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    for kind in ["select", "selectionchange", "error", "dom"] {
        let html = page(kind, true);
        std::env::remove_var("RH_GC_STRESS");
        let (_e, plain_page) = load(&html);
        let expected = plain_page.title.clone();
        if kind != "dom" {
            assert!(expected.contains(&format!("{kind}:400:{kind}")), "the page itself works ({kind}): {expected}");
        }
        let mut counts = Vec::new();
        for mode in ["full", "inc"] {
            std::env::set_var("RH_GC_STRESS", mode);
            let (_e, mut p) = load(&html);
            let got = p.title.clone();
            counts.push((mode, started(&mut p)));
            assert_eq!(got, expected, "{kind}: {mode} stress differs");
        }
        // The same page with listeners that do nothing: the collections the rest of the page needs.
        std::env::set_var("RH_GC_STRESS", "full");
        let (_e, mut bare) = load(&page(kind, false));
        let bare_started = started(&mut bare);
        std::env::remove_var("RH_GC_STRESS");
        // The heavy listener adds hundreds of safe points; without the marking the collector cannot run in them.
        assert!(counts[0].1 - bare_started > 100, "{kind}: the collector ran inside the listeners: {counts:?}, with idle listeners {bare_started}");
    }
}

/// MutationObserver callbacks run from the host's notification job; they allocate and mutate the document.
/// All of them run in one checkpoint, whose 30 s of processor time a whole collection at each of 400 objects of
/// 12 callbacks used up on a busy machine: 40 are enough.
fn observer_page(listeners: bool) -> String {
    let wire = if listeners {
        "var mo = new MutationObserver(function (recs) { var t = []; for (var q = 0; q < 40; q++) t.push({ q: q, a: [q] }); keep.push(t[13]); out.push('mo:' + recs.length + ':' + t[39].q); \
         if (out.length < 12) document.getElementById('box').appendChild(document.createElement('b')); }); \
         mo.observe(document.getElementById('box'), { childList: true }); \
         for (var i = 0; i < 4; i++) document.getElementById('box').appendChild(document.createElement('i'));"
    } else {
        ""
    };
    format!(
        "<!doctype html><body><div id=box></div><script>var keep = [], out = []; {wire}</script>\
         <script>addEventListener('load', function() {{ setTimeout(function() {{ document.title = out.join(',') + '|' + keep.length + '|' + (keep[1] ? keep[1].q : 0) + '|' + document.getElementById('box').children.length; }}, 0); }});</script></body>"
    )
}

#[test]
fn mutation_observer_callbacks_run_with_the_collector_on() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let html = observer_page(true);
    std::env::remove_var("RH_GC_STRESS");
    let (_e, plain_page) = load(&html);
    let expected = plain_page.title.clone();
    assert!(expected.starts_with("mo:"), "the page itself works: {expected}");
    let mut counts = Vec::new();
    for mode in ["full", "inc"] {
        std::env::set_var("RH_GC_STRESS", mode);
        let (_e, mut p) = load(&html);
        let got = p.title.clone();
        counts.push((mode, started(&mut p)));
        assert_eq!(got, expected, "{mode} stress differs");
    }
    std::env::set_var("RH_GC_STRESS", "full");
    let (_e, mut bare) = load(&observer_page(false));
    let bare_started = started(&mut bare);
    std::env::remove_var("RH_GC_STRESS");
    assert!(counts[0].1 - bare_started > 100, "the collector ran inside the observer callbacks: {counts:?}, without them {bare_started}");
}
