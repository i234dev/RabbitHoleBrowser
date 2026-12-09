//! Parse time, memory and match cost of the bundled lists:
//! `cargo run --release -p rabbithole-adblock --example bench`
//!
//! With `ADBLOCK_DUMP=<file>` the decisions of an extended corpus (network
//! requests and cosmetic selections) are written to `<file>`, one line each,
//! so that two revisions of the engine can be compared with `diff`.
use rabbithole_adblock::{bundled_list, DocKeys, Engine, RequestInfo, RequestType};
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

    // Memory split: network-only and cosmetic-only text.
    {
        let (mut net, mut cos) = (String::new(), String::new());
        for t in &texts {
            for l in t.lines() {
                let dst = if l.contains("##") || l.contains("#@#") || l.contains("#?#") {
                    &mut cos
                } else {
                    &mut net
                };
                dst.push_str(l);
                dst.push('\n');
            }
        }
        for (name, text) in [("network-only", &net), ("cosmetic-only", &cos)] {
            let b = LIVE.load(Ordering::Relaxed);
            let e2 = Engine::from_lists(&[text.as_str()]);
            let d = LIVE.load(Ordering::Relaxed) - b;
            println!(
                "memory {}: allocator live delta {:.2} MiB (estimate {:.2} MiB)",
                name,
                d as f64 / 1048576.0,
                e2.stats().memory_estimate as f64 / 1048576.0
            );
        }
    }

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
    if let Ok(path) = std::env::var("ADBLOCK_DUMP") {
        dump(&e, &texts, &hosts, &path);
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

/// Decisions of an extended corpus, for comparing engine revisions.
fn dump(e: &Engine, texts: &[String], hosts: &[&str], path: &str) {
    use std::fmt::Write as _;
    let sources = ["page.example", "news.test", "www.youtube.com", "reddit.com"];
    let paths = [
        "/",
        "/x.js",
        "/ads/banner.gif?a=1",
        "/pixel?cid=1",
        "/a/b/c.css",
        "/collect?v=1&tid=UA-1",
    ];
    let types = [
        RequestType::Script,
        RequestType::Image,
        RequestType::Stylesheet,
        RequestType::XmlHttpRequest,
        RequestType::SubDocument,
        RequestType::Font,
        RequestType::Media,
        RequestType::WebSocket,
        RequestType::Ping,
        RequestType::Object,
        RequestType::Other,
        RequestType::Document,
    ];
    let mut out = String::new();
    let mut seed = 777u64;
    let mut next = move || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize
    };
    // Every 3rd host of the lists, in several shapes.
    for (n, h) in hosts.iter().enumerate().filter(|(n, _)| n % 3 == 0) {
        let shapes = [
            h.to_string(),
            format!("a.b.{h}"),
            format!("not{h}"),
            format!("{h}.evil.net"),
            h.to_uppercase(),
        ];
        for host in shapes {
            let lower = host.to_ascii_lowercase();
            let path = paths[next() % paths.len()];
            let url = format!("https://{host}{path}");
            let ty = types[next() % types.len()];
            let src = sources[(n + next()) % sources.len()];
            let third = next() % 4 != 0;
            let r = e.check(&RequestInfo {
                url: &url,
                url_host: &lower,
                source_host: src,
                request_type: ty,
                third_party: third,
            });
            let d = r.matched.and_then(|m| e.describe(m)).unwrap_or_default();
            let _ = writeln!(
                out,
                "{url} {src} {ty:?} {third} -> {} {} {} {d}",
                r.blocked, r.exception, r.important
            );
        }
    }
    // Cosmetic: hosts and class/id keys taken from the lists.
    let mut cos_hosts: Vec<String> = vec!["plain.example".into(), "www.youtube.com".into()];
    let mut classes: Vec<String> = Vec::new();
    let mut ids: Vec<String> = Vec::new();
    for t in texts {
        for l in t.lines() {
            if let Some(i) = l.find("##") {
                let (dom, sel) = (&l[..i], &l[i + 2..]);
                if dom.is_empty() {
                    if let Some(c) = sel.strip_prefix('.') {
                        let c: String = c
                            .chars()
                            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                            .collect();
                        classes.push(c);
                    } else if let Some(c) = sel.strip_prefix('#') {
                        let c: String = c
                            .chars()
                            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                            .collect();
                        ids.push(c);
                    }
                } else if let Some(d) = dom.split(',').next() {
                    if !d.starts_with('~') && !d.contains('*') {
                        cos_hosts.push(d.to_string());
                    }
                }
            }
        }
    }
    let step = |v: &Vec<String>, k: usize| -> Vec<String> {
        v.iter().step_by(k.max(1)).cloned().collect()
    };
    let keys = DocKeys {
        classes: step(&classes, 3).into_iter().collect(),
        ids: step(&ids, 3).into_iter().collect(),
    };
    let empty = DocKeys::default();
    for (n, h) in cos_hosts.iter().enumerate().filter(|(n, _)| n % 4 == 0) {
        for (tag, k) in [("keys", &keys), ("none", &empty)] {
            let mut sels = e.hidden_selectors(h, k);
            sels.sort();
            let mut fnv = 0xcbf29ce484222325u64;
            for s in &sels {
                for b in s.bytes().chain(std::iter::once(0)) {
                    fnv = (fnv ^ b as u64).wrapping_mul(0x100000001b3);
                }
            }
            let _ = writeln!(
                out,
                "cos {n} {h} {tag} possible={} count={} hash={fnv:016x}",
                e.cosmetics_possible(h),
                sels.len()
            );
        }
    }
    std::fs::write(path, &out).unwrap();
    println!("dump: {} lines written to {path}", out.lines().count());
}
