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
//! `eval: <result>` at the end, `--size WxH` sets the window. `--shot` saves the last frame's canvas as a PNG;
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

fn threaded_run(url: Url, duration: Duration, shot: Option<String>, opts: Probe) -> Result<(), String> {
    let (w, h) = opts.size.unwrap_or((W, H));
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = Mutex::new(tx);
    let sink: Sink = Arc::new(move |_tab, _epoch, msg| {
        let _ = tx.lock().unwrap().send((Instant::now(), msg));
    });
    let view = ViewSize::new(w, h - 120, 1.0);
    let config = ContentConfig {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        embedding: None,
        window_context: None,
        loader: rabbithole_engine::Loader::new(),
        settings: ContentSettings::new(true, true, true),
        local_storage: Arc::new(Mutex::new(LocalStorage::default())),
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
    let start = Instant::now();
    let handle = ContentHandle::spawn(1, 1, config, sink);
    handle.send(ToContent::SetActive(true));
    let nav_sent = Instant::now();
    handle.send(ToContent::Navigate { request: Request::get(url.clone()), push_history: true });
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
    while start.elapsed() < duration {
        let tick = Instant::now();
        if let Some(expr) = &opts.until {
            if !poll_pending && last_poll.map_or(true, |t| t.elapsed() >= Duration::from_millis(500)) {
                handle.send(ToContent::Eval(expr.clone()));
                poll_pending = true;
                last_poll = Some(Instant::now());
            }
        }
        while let Ok((t, msg)) = rx.try_recv() {
            match msg {
                FromContent::Frame(f) => {
                    frames += 1;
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
                FromContent::Loading(None) => {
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
            let next = (scroll + 20.0).min(max);
            if next != scroll {
                // A shrinking document can revisit old coordinates. Discard
                // stale timings and never time repeated requests at the end.
                if next < scroll {
                    scrolls_sent.clear();
                }
                scroll = next;
                handle.send(ToContent::Scroll { x: 0.0, y: scroll });
                if scrolls_sent.len() < 4096 {
                    scrolls_sent.push_back((scroll, Instant::now()));
                }
            }
            f.present(&mut window, area, (0.0, scroll), 1.0);
        }
        let spent = tick.elapsed();
        worst = worst.max(spent);
        if spent > Duration::from_millis(16) {
            stalls_over_16 += 1;
        }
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
        handle.send(ToContent::Eval(expr.clone()));
        let mut skip = poll_pending as u32;
        let wait = Instant::now();
        while final_eval.is_none() && wait.elapsed() < Duration::from_secs(30) {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok((_, FromContent::EvalResult(r))) if skip > 0 => {
                    let _ = r;
                    skip -= 1;
                }
                Ok((_, FromContent::EvalResult(r))) => final_eval = Some(r),
                Ok((_, FromContent::Crashed(why))) => return Err(format!("tab crashed: {why}")),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err("tab disconnected during evaluation".into()),
                _ => {}
            }
        }
    }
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
            Some(f) => {
                save_png(f, &path)?;
                println!("screenshot: {path} ({}x{})", f.canvas.width, f.canvas.height);
            }
            None => println!("screenshot: no frame to save"),
        }
    }
    Ok(())
}

/// Save the canvas of a frame as a PNG.
fn save_png(frame: &Frame, path: &str) -> Result<(), String> {
    let canvas = &frame.canvas;
    let mut rgba = Vec::with_capacity(canvas.data.len() * 4);
    for p in canvas.data.iter() {
        rgba.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255]);
    }
    image::save_buffer(path, &rgba, canvas.width, canvas.height, image::ExtendedColorType::Rgba8).map_err(|e| format!("could not write {path}: {e}"))
}

fn legacy_run(url: Url, duration: Duration) -> Result<(), String> {
    let mut engine = Engine::new();
    let vp = Viewport { width: W as f32, height: (H - 120) as f32 };
    let loader = engine.loader.clone();
    let start = Instant::now();
    // Fetching ran on a worker thread in the old design too.
    let req = Request::get(url.clone());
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
