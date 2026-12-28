//! `rabbithole ui-bench <URL> [--legacy] [--seconds N] [--shot FILE.png]`: measure how long
//! the UI thread is kept busy while a page loads, without a window.
//!
//! The default mode drives a content thread like the GUI does (60 Hz loop
//! presenting the latest frame and scrolling 20 px per frame) and reports
//! the worst time one loop iteration took. `--legacy` replays the old
//! single-threaded design, where building the page (style, layout,
//! scripts), timers and painting ran on the UI thread, and reports the
//! worst of those steps. `--until JS` stops early once the expression is
//! true (polled every 500 ms, `--seconds` is the limit), `--eval JS` prints
//! `eval: <result>` at the end, `--size WxH` sets the window. `--shot` saves the last canvas, or the composited viewport for pages with isolated frames;
//! when the tab runs in a renderer process, the
//! report adds its pid, resident memory and frame delivery times.

use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rabbithole_engine::gfx::{Canvas, Rect};
use rabbithole_engine::net::{Request, Url};
use rabbithole_engine::{Engine, Loaded, LocalStorage, Viewport};

use super::content::{ContentConfig, ContentHandle, ContentSettings, Frame, FromContent, Sink, ToContent, ViewSize};

const W: u32 = 1200;
const H: u32 = 800;

pub fn run(args: &[String]) -> Result<(), String> {
    let mut url = None;
    let mut legacy = false;
    let mut seconds = 15u64;
    let mut shot = None;
    let mut probe = Probe::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--legacy" => legacy = true,
            "--seconds" => seconds = it.next().and_then(|s| s.parse().ok()).ok_or("--seconds needs a number")?,
            "--shot" => shot = Some(it.next().ok_or("--shot needs a file name")?.clone()),
            "--until" => probe.until = Some(it.next().ok_or("--until needs a JavaScript expression")?.clone()),
            "--eval" => probe.eval = Some(it.next().ok_or("--eval needs a JavaScript expression")?.clone()),
            "--size" => probe.size = Some(parse_size(it.next().ok_or("--size needs WxH")?)?),
            s if !s.starts_with('-') => url = Some(s.to_string()),
            other => return Err(format!("unknown option `{other}`")),
        }
    }
    let url = url.ok_or("usage: rabbithole ui-bench <URL> [--legacy] [--seconds N] [--shot FILE.png] [--until JS] [--eval JS] [--size WxH]")?;
    let url = Url::parse(&super::omnibox::resolve_input(&url, crate::settings::SearchEngine::DuckDuckGo, "about:home")).ok_or("bad URL")?;
    if legacy {
        legacy_run(url, Duration::from_secs(seconds))
    } else {
        let result = threaded_run(url, Duration::from_secs(seconds), shot, probe);
        #[cfg(windows)]
        super::ipc::host::shutdown_renderers();
        result
    }
}

/// Options of the threaded run that need the page's script: stop when
/// `until` evaluates to true, print `eval` at the end, window size.
#[derive(Default)]
struct Probe {
    until: Option<String>,
    eval: Option<String>,
    size: Option<(u32, u32)>,
}

fn parse_size(text: &str) -> Result<(u32, u32), String> {
    let (w, h) = text.split_once('x').ok_or("--size needs WxH")?;
    match (w.parse::<u32>(), h.parse::<u32>()) {
        (Ok(w), Ok(h)) if (200..=8192).contains(&w) && (200..=8192).contains(&h) => Ok((w, h)),
        _ => Err("--size needs WxH between 200 and 8192".into()),
    }
}

/// The benchmark uses its own profile and one visible tab. Route through
/// the same browser-owned frame tree as a window, including nested messages,
/// deadlines, site grants and compositing. Child frames must never count as
/// top-level paints, complete a probe or answer an evaluation.
struct BenchPage {
    app: super::App,
    config: ContentConfig,
    navigations: u8,
    _profile: crate::profile::PrivateProfile,
}

impl BenchPage {
    fn new(config: ContentConfig, sink: Sink) -> Result<Self, String> {
        let profile = crate::profile::PrivateProfile::new().map_err(|e| format!("benchmark profile: {:?}", e.kind()))?;
        let options = super::GuiOptions { private: true, new_window: true, from_page: None };
        let mut app = super::App::new(Vec::new(), options, profile.profile(), sink);
        app.tabs.push(super::Tab::new(1));
        app.next_tab_id = 2;
        app.next_epoch = 1;
        Ok(Self { app, config, navigations: 0, _profile: profile })
    }

    fn handle(&self) -> &ContentHandle {
        self.app.tabs[0].content.as_ref().expect("benchmark tab started")
    }

    fn navigate(&mut self, request: Request) -> Result<Instant, String> {
        use super::ipc::sites;
        // Only the CLI may select local files or internal documents.
        if self.navigations != 0 && (!request.url.is_http() || request.dest != rabbithole_engine::net::Destination::Document) {
            return Err("unsupported page-initiated benchmark navigation".into());
        }
        let epoch = self.app.next_epoch;
        let key = sites::key_for_url(&request.url);
        if sites::active() && !sites::can_start(1, epoch, Some(&key)) {
            return Err(sites::FULL.into());
        }
        let mut tab = super::Tab::new(1);
        tab.handoffs = sites::handoffs(self.app.tabs[0].handoffs, request.navigation_redirect.is_some())
            .ok_or("too many benchmark redirects")?;
        if self.navigations >= 20 {
            return Err("too many benchmark navigations".into());
        }
        self.navigations += 1;
        self.app.next_epoch += 1;
        self.config.site = Some(key);
        tab.view = Some(self.config.view);
        // As a tab's: what a page of this device asks for goes on. (Nobody is
        // here to give a public one permission.)
        let network = rabbithole_engine::net::local_network::LocalNetwork::default();
        if let Some(before) = self.app.tabs[0].content.as_ref().and_then(|content| content.local_network.as_ref()) { network.inherit(before); }
        self.config.loader.fetcher.local_network = Some(network);
        tab.content = Some(ContentHandle::spawn(1, epoch, self.config.clone(), self.app.sink.clone()));
        self.app.tabs[0] = tab;
        self.handle().send(ToContent::SetActive(true));
        let sent = Instant::now();
        self.handle().send(ToContent::Navigate { request, push_history: true });
        Ok(sent)
    }

    fn route(&mut self, tab: u64, epoch: u64, msg: FromContent) -> Option<FromContent> {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        if super::embedded::child_id(tab) {
            self.app.on_embedded(tab, epoch, msg);
            return None;
        }
        if tab != 1 || self.handle().epoch != epoch || !self.handle().accept_load(&msg) {
            return None;
        }
        match msg {
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            FromContent::RemoteFrames(snapshot) => self.app.on_remote_frames(0, tab, epoch, snapshot),
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            FromContent::RemoteMessage(message) => self.app.on_remote_message(0, tab, epoch, message),
            FromContent::Committed { ref url, .. } => {
                self.app.tabs[0].current_url = Some(url.clone());
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
                { self.app.tabs[0].embeds = Default::default(); }
                return Some(msg);
            }
            _ => return Some(msg),
        }
        None
    }

    fn expire_loads(&mut self) {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        self.app.check_embedded_loads();
    }

    fn present(&mut self, frame: &Frame, target: &mut Canvas, area: Rect, scroll: f32) {
        let tab = &mut self.app.tabs[0];
        tab.scroll = (0.0, scroll);
        frame.present(target, area, tab.scroll, self.config.view.scale);
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        tab.embeds.present(frame, target, area, tab.scroll, self.config.view.scale);
    }

    fn embedded(&self) -> (usize, usize) {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        return self.app.tabs[0].embeds.live_frames()
            .fold((0, 0), |(painted, total), (_, ready)| (painted + usize::from(ready), total + 1));
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
        (0, 0)
    }
}

fn threaded_run(url: Url, duration: Duration, shot: Option<String>, opts: Probe) -> Result<(), String> {
    let (w, h) = opts.size.unwrap_or((W, H));
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = Mutex::new(tx);
    let sink: Sink = Arc::new(move |tab, epoch, msg| {
        let _ = tx.lock().unwrap().send((Instant::now(), tab, epoch, msg));
    });
    let bench_scale: f32 = std::env::var("RH_BENCH_SCALE").ok().and_then(|v| v.parse().ok()).unwrap_or(1.0);
    // RH_BENCH_SCROLL=from,until: scroll only between these seconds (default: always).
    let scroll_window: (f32, f32) = std::env::var("RH_BENCH_SCROLL").ok().and_then(|v| {
        let (a, b) = v.split_once(',')?;
        Some((a.parse().ok()?, b.parse().ok()?))
    }).unwrap_or((0.0, f32::MAX));
    // RH_BENCH_INNER=<any id>: a touch scroll of 20 CSS px per loop at viewport (100, 150) (the scroller there) instead of the page.
    let inner_id: Option<String> = std::env::var("RH_BENCH_INNER").ok().filter(|v| v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
    let view = ViewSize::new(w, h - 120, bench_scale);
    let config = ContentConfig {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        embedding: None,
        window_context: None,
        loader: rabbithole_engine::Loader::new(),
        // As a new profile: no ad blocker. RH_BENCH_BLOCKER turns it on.
        settings: ContentSettings::new(true, true, std::env::var_os("RH_BENCH_BLOCKER").is_some()),
        local_storage: Arc::new(Mutex::new(LocalStorage::default())),
        // (With a tab's limits: a store without them takes no writes of a renderer.)
        session_storage: Arc::new(Mutex::new(LocalStorage::session(Default::default()))),
        indexed_db: Default::default(),
        cache_storage: Default::default(),
        next_download_id: Arc::new(AtomicU64::new(1)),
        view,
        system_fonts: true,
        console_to_stderr: std::env::var_os("RH_BENCH_CONSOLE").is_some(),
        download: None,
        // The process key for the page's site, used by the browser's site policy.
        site: Some(super::ipc::sites::key_for_url(&url)),
    };
    let mut page = BenchPage::new(config, sink)?;
    let start = Instant::now();
    let mut nav_sent = page.navigate(Request::get(url.clone()).from_client(rabbithole_engine::net::Initiator::Browser))?;
    let mut first_frame_from_nav = None;
    // Scroll positions sent and when, to time the frame painted for each.
    let mut scrolls_sent: std::collections::VecDeque<(f32, Instant)> = Default::default();
    let mut scroll_latencies: Vec<Duration> = Vec::new();
    let mut window = Canvas::new(w, h);
    let area = Rect::new(0.0, 80.0, w as f32, (h - 120) as f32);
    let mut frame: Option<Frame> = None;
    let mut scroll = 0.0f32;
    let (mut first_paint, mut committed, mut done) = (None, None, None);
    let (mut frames, mut iterations) = (0u32, 0u32);
    let mut worst = Duration::ZERO;
    let mut busy_max = Duration::ZERO;
    let mut stalls_over_16 = 0u32;
    // Content-thread busy periods: (start stamp, longest duration seen).
    let mut periods: Vec<(u64, Duration)> = Vec::new();
    // `--until`: one poll in flight at a time, every 500 ms.
    let mut poll_pending = false;
    let mut last_poll: Option<Instant> = None;
    let mut until_reached: Option<Duration> = None;
    // Window pixels a present with damage would copy, against whole presents.
    let (mut damage, mut damage_px, mut whole_px, mut presents) = (super::present_damage::DamageTracker::default(), 0u64, 0u64, 0u64);
    // What the frames' tiles changed (the UI's tile store): tiles sent with new pixels, tiles already held, pixel bytes of the new ones.
    let (mut tile_store, mut tiles_sent, mut tiles_same, mut tile_bytes, mut tile_frames) = (super::content::TileStore::new(), 0u64, 0u64, 0u64, 0u64);
    while start.elapsed() < duration {
        let tick = Instant::now();
        if let Some(expr) = &opts.until {
            if !poll_pending && last_poll.map_or(true, |t| t.elapsed() >= Duration::from_millis(500)) {
                page.handle().send(ToContent::Eval(expr.clone()));
                poll_pending = true;
                last_poll = Some(Instant::now());
            }
        }
        page.expire_loads();
        while let Ok((t, tab, epoch, msg)) = rx.try_recv() {
            let Some(msg) = page.route(tab, epoch, msg) else { continue };
            match msg {
                FromContent::Navigate { request, .. } => {
                    nav_sent = page.navigate(request)?;
                    frame = None;
                    scroll = 0.0;
                    scrolls_sent.clear();
                    poll_pending = false;
                    last_poll = None;
                    until_reached = None;
                    done = None;
                }
                FromContent::Frame(f) => {
                    frames += 1;
                    if let Some(t) = &f.tiles {
                        let d = tile_store.apply(&mut t.clone());
                        tile_frames += 1;
                        tiles_sent += d.changed.len() as u64;
                        tiles_same += d.unchanged as u64;
                        tile_bytes += d.bytes as u64;
                    }
                    first_paint.get_or_insert(t.duration_since(start));
                    first_frame_from_nav.get_or_insert(t.duration_since(nav_sent));
                    if let Some(at) = scrolls_sent.iter().position(|(y, _)| *y == f.scroll.1) {
                        scroll_latencies.push(t.duration_since(scrolls_sent[at].1));
                        scrolls_sent.drain(..=at);
                    }
                    frame = Some(f);
                }
                FromContent::Committed { .. } => {
                    committed.get_or_insert(t.duration_since(start));
                }
                FromContent::Loading { phase: None, .. } => {
                    done.get_or_insert(t.duration_since(start));
                }
                FromContent::ScrollTo { y, .. } => scroll = y,
                FromContent::EvalResult(r) if poll_pending => {
                    poll_pending = false;
                    if r.trim() == "true" {
                        until_reached = Some(start.elapsed());
                    }
                }
                FromContent::Crashed(why) => return Err(format!("tab crashed: {why}")),
                _ => {}
            }
        }
        // Present + scroll like a user flicking the wheel.
        window.clear(rabbithole_engine::gfx::Color::rgb(0xf1, 0xf3, 0xf4));
        if let Some(f) = &frame {
            let max = (f.content.1 - view.viewport.height).max(0.0);
            let el = start.elapsed().as_secs_f32();
            let next = if el >= scroll_window.0 && el < scroll_window.1 { (scroll + 20.0).min(max) } else { scroll };
            if inner_id.is_some() && el >= scroll_window.0 && el < scroll_window.1 {
                // A touch scroll at a point inside the element, as a finger moves it.
                page.handle().send(ToContent::TouchScroll { x: 100.0, y: 150.0, dx: 0.0, dy: 20.0 });
            }
            if next != scroll {
                // A shrinking document can revisit old coordinates. Discard
                // stale timings and never time repeated requests at the end.
                if next < scroll {
                    scrolls_sent.clear();
                }
                scroll = next;
                page.handle().send(ToContent::Scroll { x: 0.0, y: scroll });
                if scrolls_sent.len() < 4096 {
                    scrolls_sent.push_back((scroll, Instant::now()));
                }
            }
            page.present(f, &mut window, area, scroll);
            if super::present_damage::enabled() {
                let n = (w as u64) * (h as u64);
                whole_px += n;
                presents += 1;
                damage_px += match damage.diff(&window.data, w as usize, h as usize, 0) { None => n, Some(d) => (d.w * d.h).max(1) as u64 };
            }
        }
        let spent = tick.elapsed();
        worst = worst.max(spent);
        if spent > Duration::from_millis(16) {
            stalls_over_16 += 1;
        }
        let handle = page.handle();
        if let (Some(since), Some(b)) = (handle.busy_since(), handle.busy_for()) {
            busy_max = busy_max.max(b);
            match periods.last_mut() {
                Some((s, d)) if *s == since => *d = (*d).max(b),
                _ => periods.push((since, b)),
            }
        }
        iterations += 1;
        if until_reached.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(16).saturating_sub(spent));
    }
    // `--eval`: one evaluation at the end (after a poll still in flight).
    let mut final_eval = None;
    if let Some(expr) = &opts.eval {
        page.handle().send(ToContent::Eval(expr.clone()));
        let mut skip = poll_pending as u32;
        let wait = Instant::now();
        while final_eval.is_none() && wait.elapsed() < Duration::from_secs(30) {
            page.expire_loads();
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok((_, tab, epoch, msg)) => match page.route(tab, epoch, msg) {
                    Some(FromContent::EvalResult(_)) if skip > 0 => skip -= 1,
                    Some(FromContent::EvalResult(r)) => final_eval = Some(r),
                    Some(FromContent::Crashed(why)) => return Err(format!("tab crashed: {why}")),
                    Some(FromContent::Navigate { .. } | FromContent::Committed { .. }) => {
                        return Err("document changed during final evaluation".into());
                    }
                    Some(FromContent::Frame(f)) => frame = Some(f),
                    _ => {}
                },
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err("tab disconnected during evaluation".into()),
                _ => {}
            }
        }
    }
    let (painted, embedded) = page.embedded();
    if embedded != 0 {
        println!("isolated frames painted: {painted}/{embedded} (renderer RSS and frame timings cover the top document)");
    }
    let handle = page.handle();
    if handle.renderer_pid().is_none() {
        println!("mode: content thread");
    }
    println!("url: {url}");
    if opts.until.is_some() {
        match until_reached {
            Some(t) => println!("until: reached after {:.2} s", t.as_secs_f64()),
            None => println!("until: not reached within {} s", duration.as_secs()),
        }
    }
    println!("commit: {}", fmt(committed));
    println!("first paint: {}", fmt(first_paint));
    println!("load finished: {}", fmt(done));
    if presents > 0 {
        println!("window copy bytes with damage: {} of {} ({} presents)", damage_px * 4, whole_px * 4, presents);
    }
    if tile_frames > 0 {
        println!("tile frames: {tile_frames}, tiles sent: {tiles_sent}, tiles unchanged: {tiles_same}, tile bytes: {tile_bytes}");
    }
    println!("frames received: {frames}, UI iterations: {iterations}, iterations over 16 ms: {stalls_over_16}");
    println!("worst UI-thread stall: {:.1} ms", worst.as_secs_f64() * 1000.0);
    println!("longest content-thread task seen (off the UI thread): {:.0} ms", busy_max.as_secs_f64() * 1000.0);
    let over = |ms: u64| periods.iter().filter(|(_, d)| *d >= Duration::from_millis(ms)).count();
    println!("content-thread busy periods >= 100 ms: {}, >= 500 ms: {}, >= 1 s: {}, >= 2.5 s: {}", over(100), over(500), over(1000), over(2500));
    let mut top: Vec<Duration> = periods.iter().map(|(_, d)| *d).collect();
    top.sort_by(|a, b| b.cmp(a));
    let top: Vec<String> = top.iter().take(8).map(|d| format!("{:.0}", d.as_secs_f64() * 1000.0)).collect();
    println!("longest busy periods (ms): {}", top.join(" "));
    if let Some(pid) = handle.renderer_pid() {
        println!("mode: renderer process, pid {pid}");
        match handle.sandbox_layers() {
            Some(layers) if layers.is_empty() => println!("sandbox: none (RH_SANDBOX=0 or unsupported)"),
            Some(layers) => println!("sandbox: {}", layers.join("+")),
            None => println!("sandbox: not reported"),
        }
        match super::session::rss_kb(pid) {
            Some(kb) => println!("renderer RSS after the run: {:.1} MB", kb as f64 / 1024.0),
            None => println!("renderer RSS after the run: unavailable"),
        }
        println!("first frame from spawn: {}, from Navigate sent: {}", fmt(first_paint), fmt(first_frame_from_nav));
        scroll_latencies.sort();
        if scroll_latencies.is_empty() {
            println!("scroll to frame latency: no samples");
        } else {
            let mean = scroll_latencies.iter().sum::<Duration>() / scroll_latencies.len() as u32;
            let p95 = scroll_latencies[(scroll_latencies.len() * 95 / 100).min(scroll_latencies.len() - 1)];
            println!(
                "scroll to frame latency (Scroll sent to the frame painted for it, browser clock): n={} mean {:.1} ms, p95 {:.1} ms",
                scroll_latencies.len(),
                mean.as_secs_f64() * 1000.0,
                p95.as_secs_f64() * 1000.0
            );
        }
    }
    match (&opts.eval, final_eval) {
        (Some(_), Some(r)) => println!("eval: {}", r.trim()),
        (Some(_), None) => println!("eval: no result"),
        _ => {}
    }
    if let Some(path) = shot {
        match &frame {
            // Compose like the window does: tile frames keep fixed-position
            // and canvas layers outside the base canvas, so the flattened base
            // alone misses them.
            Some(f) if embedded != 0 || f.has_moving_layers() || !f.layers.is_empty() => {
                let height = h - 120;
                let mut viewport = Canvas::new(w, height);
                viewport.clear(rabbithole_engine::gfx::Color::rgb(0xf1, 0xf3, 0xf4));
                page.present(f, &mut viewport, Rect::new(0.0, 0.0, w as f32, height as f32), scroll);
                save_png(&viewport.data, w, height, &path)?;
                println!("screenshot: {path} ({w}x{height}, composited viewport)");
            }
            Some(f) => {
                // A tile frame is composed into one canvas for the file.
                let f = f.flattened();
                save_png(&f.canvas.data, f.canvas.width, f.canvas.height, &path)?;
                println!("screenshot: {path} ({}x{})", f.canvas.width, f.canvas.height);
            }
            None => println!("screenshot: no frame to save"),
        }
    }
    Ok(())
}

/// Save the canvas of a frame as a PNG.
fn save_png(pixels: &[u32], width: u32, height: u32, path: &str) -> Result<(), String> {
    let mut rgba = Vec::with_capacity(pixels.len() * 4);
    for p in pixels {
        rgba.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255]);
    }
    image::save_buffer(path, &rgba, width, height, image::ExtendedColorType::Rgba8).map_err(|e| format!("could not write {path}: {e}"))
}

fn legacy_run(url: Url, duration: Duration) -> Result<(), String> {
    let mut engine = Engine::new();
    let vp = Viewport { width: W as f32, height: (H - 120) as f32 };
    let loader = engine.loader.clone();
    let start = Instant::now();
    // Fetching ran on a worker thread in the old design too.
    let req = Request::get(url.clone()).from_client(rabbithole_engine::net::Initiator::Browser);
    let loaded = std::thread::spawn(move || loader.load_request(&req, vp)).join().map_err(|_| "loader panicked")?.map_err(|e| e.to_string())?;
    let Loaded::Page(loaded) = loaded else { return Err("not a page".into()) };
    let fetched = start.elapsed();
    let mut stalls: Vec<(&str, Duration)> = Vec::new();
    // On the UI thread: build the page (style, layout, scripts) ...
    let t = Instant::now();
    let mut page = engine.build_page(loaded, vp);
    stalls.push(("build page (style+layout+scripts)", t.elapsed()));
    let first_paint = start.elapsed();
    let mut canvas = Canvas::new(W, H - 120);
    let t = Instant::now();
    engine.render(&page, &mut canvas, 0.0, 0.0);
    stalls.push(("paint", t.elapsed()));
    // ... then timers, image loads and repaints, plus scrolling.
    let mut scroll = 0.0f32;
    while start.elapsed() < duration {
        let t = Instant::now();
        let out = engine.tick(&mut page);
        let tick = t.elapsed();
        stalls.push(("timers", tick));
        let t = Instant::now();
        scroll = (scroll + 20.0).min((page.content_height() - vp.height).max(0.0));
        engine.set_page_scroll(&mut page, 0.0, scroll);
        engine.render(&page, &mut canvas, 0.0, scroll);
        stalls.push(("scroll + paint", t.elapsed()));
        let _ = out;
        std::thread::sleep(Duration::from_millis(16));
    }
    let worst = stalls.iter().max_by_key(|(_, d)| *d).cloned().unwrap_or(("", Duration::ZERO));
    println!("mode: everything on the UI thread (old)");
    println!("url: {url}");
    println!("fetch (worker thread): {:.0} ms", fetched.as_secs_f64() * 1000.0);
    println!("first paint: {:.0} ms", first_paint.as_secs_f64() * 1000.0);
    println!("iterations over 16 ms: {}", stalls.iter().filter(|(_, d)| *d > Duration::from_millis(16)).count());
    println!("worst UI-thread stall: {:.1} ms ({})", worst.1.as_secs_f64() * 1000.0, worst.0);
    Ok(())
}

fn fmt(d: Option<Duration>) -> String {
    d.map(|d| format!("{:.0} ms", d.as_secs_f64() * 1000.0)).unwrap_or_else(|| "-".into())
}
