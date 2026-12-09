//! Parse time, memory and match cost of the bundled lists:
//! `cargo run --release -p rabbithole-adblock --example bench`
use rabbithole_adblock::{bundled_list, Engine, RequestInfo, RequestType};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size(), Ordering::Relaxed);
        System.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Ordering::Relaxed);
        System.dealloc(p, l)
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        LIVE.fetch_add(n, Ordering::Relaxed);
        LIVE.fetch_sub(l.size(), Ordering::Relaxed);
        System.realloc(p, l, n)
    }
}
#[global_allocator]
static A: Counting = Counting;

fn median<T: Ord + Copy>(mut v: Vec<T>) -> T {
    v.sort();
    v[v.len() / 2]
}

fn main() {
    let t = Instant::now();
    let texts: Vec<String> = ["easylist", "easyprivacy"]
        .iter()
        .map(|n| bundled_list(n).unwrap())
        .collect();
    println!("gunzip both lists: {:?}", t.elapsed());
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    let mut times = Vec::new();
    for _ in 0..5 {
        let t = Instant::now();
        let e = Engine::from_lists(&refs);
        times.push(t.elapsed());
        std::hint::black_box(&e);
    }
    println!(
        "parse+index (median of 5): {:?}  all: {:?}",
        median(times.clone()),
        times
    );
    let before = LIVE.load(Ordering::Relaxed);
    let e = Engine::from_lists(&refs);
    let live = LIVE.load(Ordering::Relaxed) - before;
    let st = e.stats();
    for l in &st.lists {
        println!(
            "{}: version {} lines {} block {} (important {}) exceptions {} site-exceptions {} cosmetic {} cosmetic-exceptions {} | supported {} unsupported {} {:?}",
            l.title, l.version, l.lines, l.block, l.important, l.exceptions, l.site_exceptions, l.cosmetic_hide, l.cosmetic_exceptions, l.supported(), l.unsupported_total(), l.unsupported
        );
    }
    println!(
        "network {} (host-keyed {}, token-keyed {}, fallback {}), cosmetic generic {} (unkeyed {}) specific {}",
        st.network_filters, st.host_keyed, st.token_keyed, st.fallback, st.generic_cosmetic, st.unkeyed_generic, st.specific_cosmetic
    );
    println!(
        "memory: allocator live delta {:.1} MiB, engine estimate {:.1} MiB",
        live as f64 / 1048576.0,
        st.memory_estimate as f64 / 1048576.0
    );

    // Corpus: 5000 URLs on hosts taken from `||host^` filters, 5000 on
    // ordinary-looking hosts; mixed paths, types and parties.
    let mut hosts: Vec<&str> = Vec::new();
    for t in &texts {
        for l in t.lines() {
            if let Some(h) = l.strip_prefix("||").and_then(|r| r.strip_suffix('^')) {
                if h.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
                    && h.contains('.')
                {
                    hosts.push(h);
                }
            }
        }
    }
    let plain = [
        "www.example.org",
        "cdn.example.com",
        "static.news-site.test",
        "api.shop.example",
        "images.photos.example",
        "fonts.cdn.example",
        "video.stream.example",
        "app.service.example",
    ];
    let paths = [
        "/",
        "/index.html",
        "/static/app.js",
        "/assets/logo.png",
        "/api/v1/items?id=42&lang=en",
        "/ads/banner.gif",
        "/pixel?cid=1",
        "/analytics.js",
        "/css/site.css",
        "/img/hero.jpg",
        "/collect?v=1&tid=UA-1",
        "/track/view?x=1",
    ];
    let types = [
        RequestType::Script,
        RequestType::Image,
        RequestType::Stylesheet,
        RequestType::XmlHttpRequest,
        RequestType::SubDocument,
        RequestType::Font,
        RequestType::Other,
    ];
    let mut seed = 12345u64;
    let mut next = move || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize
    };
    let mut corpus: Vec<(String, String, RequestType, bool)> = Vec::new();
    for i in 0..10_000 {
        let host = if i % 2 == 0 {
            hosts[next() % hosts.len()].to_string()
        } else {
            format!("{}", plain[next() % plain.len()])
        };
        let url = format!("https://{}{}", host, paths[next() % paths.len()]);
        corpus.push((url, host, types[next() % types.len()], next() % 4 != 0));
    }
    let run = || {
        let mut blocked = 0;
        for (url, host, ty, third) in &corpus {
            let r = e.check(&RequestInfo {
                url,
                url_host: host,
                source_host: "page.example",
                request_type: *ty,
                third_party: *third,
            });
            blocked += r.blocked as usize;
        }
        blocked
    };
    let blocked = run();
    let mut per = Vec::new();
    for _ in 0..5 {
        let t = Instant::now();
        std::hint::black_box(run());
        per.push(t.elapsed().as_nanos() as u64 / corpus.len() as u64);
    }
    println!(
        "match: {} URLs, {} blocked; ns/request per pass {:?}, median {}",
        corpus.len(),
        blocked,
        per,
        median(per.clone())
    );
}
