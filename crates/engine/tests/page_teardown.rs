//! Navigating away from a heavy page: the old page's JS heap is freed in
//! short slices after the navigation instead of in the navigation itself,
//! and the memory it held goes back to the system through the background
//! reclaim.
use std::time::{Duration, Instant};

use rabbithole_engine::net::Url;
use rabbithole_engine::script::js::alloc;
use rabbithole_engine::{defer_teardown, take_teardown_stats, teardown_finish, teardown_pending, teardown_step, Engine, Viewport, LIVE_REALMS};
use std::sync::atomic::Ordering;

#[global_allocator]
static A: alloc::RhAlloc = alloc::RhAlloc;

const VIEW: Viewport = Viewport { width: 800.0, height: 600.0 };

fn heavy(n: usize) -> String {
    let mut css = String::new();
    for i in 0..400 {
        css.push_str(&format!(".c{i} {{ color: #{:06x}; margin: {}px; }} .c{i}:hover > span {{ opacity: .5 }}\n", i * 977 % 0xffffff, i % 9));
    }
    format!(
        r#"<!doctype html><title>Heavy</title><style>{css}</style><div id=root></div>
<script>
var keep = [];
var root = document.getElementById('root');
for (var i = 0; i < {n}; i++) {{
  var d = document.createElement('div');
  d.className = 'c' + (i % 400);
  d.innerHTML = '<span>item ' + i + '</span><b>' + i + '</b>';
  d.addEventListener('click', function () {{ keep.push(d); }});
  root.appendChild(d);
  keep.push({{ a: i, b: 'v' + i, c: [i, i + 1, i + 2], el: d }});
}}
for (var j = 0; j < 200000; j++) keep.push({{ k: j, s: 'str' + j, o: {{ x: j }} }});
setInterval(function () {{ keep.push(document.body); }}, 1000);
</script>"#
    )
}

const LIGHT: &str = "<!doctype html><title>x</title><p>hello</p>";

fn url() -> Url {
    Url::parse("https://example.test/").unwrap()
}

#[test]
fn old_heap_is_freed_in_short_slices_and_memory_comes_back() {
    // A collection at every allocation keeps the heap too small to park.
    if std::env::var("RH_GC_STRESS").is_ok_and(|v| v == "1") {
        return;
    }
    let mut engine = Engine::new_bundled_fonts_only();
    let base_realms = LIVE_REALMS.load(Ordering::Relaxed);

    // Control: the heavy page dropped with its realm, as before.
    defer_teardown(false);
    let mut page = engine.load_html(&heavy(3000), url(), VIEW);
    engine.flush_display_list(&mut page);
    let t = Instant::now();
    drop(page);
    let sync_drop = t.elapsed();
    assert!(!teardown_pending());

    // The same page, replaced by a light one.
    defer_teardown(true);
    let before = alloc::thread_bytes_in_use();
    let mut old = engine.load_html(&heavy(3000), url(), VIEW);
    engine.flush_display_list(&mut old);
    let peak = alloc::thread_bytes_in_use() - before;
    let new = engine.load_html(LIGHT, url(), VIEW);
    let t = Instant::now();
    drop(old);
    let commit_drop = t.elapsed();
    eprintln!("heavy page {} KB: synchronous drop {sync_drop:?}, drop at commit {commit_drop:?}", peak / 1024);
    assert!(LIVE_REALMS.load(Ordering::Relaxed) <= base_realms + 1, "the old realm is gone");
    assert!(teardown_pending(), "the heap waits in the graveyard");
    assert!(
        alloc::thread_bytes_in_use() - before > peak / 2,
        "the heap was not freed yet: {} of {} KB",
        (alloc::thread_bytes_in_use() - before) / 1024,
        peak / 1024
    );
    assert!(commit_drop < sync_drop / 2 || commit_drop < Duration::from_millis(15), "commit {commit_drop:?} vs {sync_drop:?}");

    // The teardown, in slices of 4 ms.
    let mut slices = 0;
    let mut max = Duration::ZERO;
    loop {
        let t = Instant::now();
        let more = teardown_step(t + Duration::from_millis(4));
        max = max.max(t.elapsed());
        slices += 1;
        if !more {
            break;
        }
        assert!(slices < 1_000_000);
    }
    eprintln!("teardown: {slices} slices, max {max:?}");
    assert!(!teardown_pending());
    assert!(max < Duration::from_millis(25), "a slice took {max:?}");
    assert!(slices >= 1);
    let stats = take_teardown_stats().expect("stats");
    assert_eq!(stats.heaps, 1);
    let kept = alloc::thread_bytes_in_use() - before;
    assert!(kept < peak / 5, "kept {} KB of {} KB", kept / 1024, peak / 1024);

    // The free memory goes back to the system without this thread's help
    // (Windows has no reclaim).
    if !cfg!(windows) {
        let (reclaimed, decommitted) = (alloc::reclaimed_chunks(), alloc::decommitted_bytes());
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(alloc::reclaim_in_background(move |st, took| tx.send((st, took)).unwrap()));
        // Allocating on this thread meanwhile is fine.
        let churn: Vec<Vec<u64>> = (0..20_000).map(|i| vec![i as u64; 8]).collect();
        let (st, took) = rx.recv_timeout(Duration::from_secs(60)).expect("the background reclaim finished");
        assert!(churn.iter().enumerate().all(|(i, v)| v.iter().all(|&x| x == i as u64)));
        eprintln!("background reclaim: {st:?} in {took:?}");
        assert!(st.released_chunks + st.decommitted_pages > 0, "{st:?}");
        assert!(alloc::reclaimed_chunks() > reclaimed || alloc::decommitted_bytes() > decommitted);
    }
    drop(new);

    // The page that replaced it still works after all of it.
    let mut again = engine.load_html(&heavy(300), url(), VIEW);
    engine.flush_display_list(&mut again);
    drop(again);
    teardown_finish();
    assert!(!teardown_pending());
}

#[test]
fn teardown_can_be_abandoned_by_dropping_the_thread() {
    std::thread::spawn(|| {
        let mut engine = Engine::new_bundled_fonts_only();
        defer_teardown(true);
        let mut page = engine.load_html(&heavy(500), url(), VIEW);
        engine.flush_display_list(&mut page);
        drop(page);
        assert!(teardown_pending());
        // One slice, then the thread ends with the rest parked.
        teardown_step(Instant::now() + Duration::from_millis(1));
    })
    .join()
    .unwrap();
}
