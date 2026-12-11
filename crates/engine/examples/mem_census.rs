//! Memory census and navigation-teardown probe:
//! `cargo run --release -p rabbithole-engine --example mem_census -- <file.html> [--wait-ms N] [--total] [--compact]`
//!
//! Loads a local HTML file (as https://example.test/), lets timers run for
//! N ms (default 2000), forces a full GC, prints the live bytes seen by a
//! counting allocator (wrapping the browser's allocator), the page census,
//! then times a full GC, the drop of the page (the teardown of a navigation;
//! by default the script host is dropped first and timed apart from the
//! rest, `--total` drops the page as the app does) and the allocator
//! reclaim right after it.
use rabbithole_engine::script::js::alloc::{self, RhAlloc};
use rabbithole_engine::{Engine, Viewport};
use rabbithole_engine::net::Url;
use std::alloc::{GlobalAlloc, Layout};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};

static LIVE: AtomicIsize = AtomicIsize::new(0);

struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, Ordering::Relaxed);
        RhAlloc.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Ordering::Relaxed);
        RhAlloc.dealloc(p, l)
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, Ordering::Relaxed);
        RhAlloc.alloc_zeroed(l)
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        LIVE.fetch_add(n as isize - l.size() as isize, Ordering::Relaxed);
        RhAlloc.realloc(p, l, n)
    }
}

#[global_allocator]
static A: Counting = Counting;

fn rss_kb() -> usize {
    if let Ok(s) = std::fs::read_to_string("/proc/self/status") {
        for l in s.lines() {
            if let Some(v) = l.strip_prefix("VmRSS:") {
                return v.trim().trim_end_matches("kB").trim().parse().unwrap_or(0);
            }
        }
    }
    std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().ok().and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok()).unwrap_or(0)
}

fn mb(b: isize) -> String {
    format!("{:.1} MB", b as f64 / 1048576.0)
}

fn state(tag: &str) {
    println!("[{tag}] counted_live={} thread_bytes={} rss={:.1} MB", mb(LIVE.load(Ordering::Relaxed)), mb(alloc::thread_bytes_in_use()), rss_kb() as f64 / 1024.0);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let Some(path) = args.get(1) else {
        eprintln!("usage: mem_census <file.html> [--wait-ms N] [--total] [--compact]");
        std::process::exit(2);
    };
    let wait: u64 = args.iter().position(|a| a == "--wait-ms").and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(2000);
    let total_only = args.iter().any(|a| a == "--total");
    let html = std::fs::read_to_string(path).expect("read html");
    alloc::enable_for_this_thread();
    state("start");
    let mut engine = Engine::new();
    engine.loader.load_fonts = false;
    engine.loader.load_images = false;
    let vp = Viewport { width: 1200.0, height: 900.0 };
    let t0 = Instant::now();
    let mut page = engine.load_html(&html, Url::parse("https://example.test/").unwrap(), vp);
    println!("load_html {:?}", t0.elapsed());
    state("loaded");
    let deadline = Instant::now() + Duration::from_millis(wait);
    while Instant::now() < deadline {
        match page.next_script_due() {
            Some(due) => {
                let now = engine.start.elapsed().as_secs_f64() * 1000.0;
                if due > now {
                    let w = Duration::from_micros(((due - now) * 1000.0) as u64).min(Duration::from_millis(20));
                    engine.idle_gc(&mut page, Instant::now() + w);
                    std::thread::sleep(w.min(deadline.saturating_duration_since(Instant::now())));
                }
                engine.tick(&mut page);
            }
            None => break,
        }
    }
    for (level, msg) in page.take_console() {
        println!("[console.{level}] {msg}");
    }
    state("settled");
    let t = Instant::now();
    let freed = page.collect_garbage();
    println!("full_gc {:?} freed_objects={freed}", t.elapsed());
    state("after_gc");
    let census = page.memory_census();
    for l in census.lines() {
        println!("{l}");
    }
    let js_total: usize = census.js.iter().map(|(_, c)| c.accounted()).sum();
    println!("accounted js={} non_js={} counted_live={}", mb(js_total as isize), mb(census.non_js_bytes() as isize), mb(LIVE.load(Ordering::Relaxed)));
    if args.iter().any(|a| a == "--compact") {
        // The idle compaction as the app runs it: a requested cycle, then
        // slices of the given budget until no work remains.
        let budget: u64 = args.iter().position(|a| a == "--slice-us").and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(4000);
        engine.request_idle_gc(&mut page);
        let (mut calls, mut max, mut total) = (0u32, Duration::ZERO, Duration::ZERO);
        loop {
            let t = Instant::now();
            let more = engine.idle_gc(&mut page, t + Duration::from_micros(budget));
            let d = t.elapsed();
            calls += 1;
            max = max.max(d);
            total += d;
            if !more {
                break;
            }
        }
        println!("compact: calls={calls} total={total:?} max_call={max:?} budget={budget}us");
        if let Some(h) = page.script.host.as_mut() {
            println!("compact stats: {:?}", h.realm().last_compaction());
        }
        state("after_compact");
        let census = page.memory_census();
        for l in census.lines() {
            println!("{l}");
        }
        let js_total: usize = census.js.iter().map(|(_, c)| c.accounted()).sum();
        println!("accounted js={} non_js={} counted_live={}", mb(js_total as isize), mb(census.non_js_bytes() as isize), mb(LIVE.load(Ordering::Relaxed)));
    }
    // Teardown.
    let before = LIVE.load(Ordering::Relaxed);
    let t = Instant::now();
    if total_only {
        drop(page);
        println!("drop_page(total) {:?}", t.elapsed());
    } else {
        let host = page.script.host.take();
        let t1 = Instant::now();
        drop(host);
        println!("drop_script_host {:?}", t1.elapsed());
        let t2 = Instant::now();
        drop(page);
        println!("drop_page_rest {:?}", t2.elapsed());
        println!("drop_total {:?}", t.elapsed());
    }
    println!("freed_by_drop={}", mb(before - LIVE.load(Ordering::Relaxed)));
    state("after_drop");
    let t = Instant::now();
    let st = alloc::reclaim_stats();
    println!("reclaim_stats {:?} {:?}", t.elapsed(), st);
    state("after_reclaim");
}
