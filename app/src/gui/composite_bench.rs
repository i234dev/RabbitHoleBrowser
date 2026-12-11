//! `rabbithole composite-bench <URL> [--gpu] [--seconds N] [--check-every N] [--anim]`:
//! compare the software and the GPU presenters without a window.
//!
//! Like `ui-bench` it drives a real content thread and runs a 60 Hz UI
//! loop that scrolls 20 px per frame down and back up (`--anim` keeps the
//! scroll still, to measure animation frames). Each frame is presented
//! the way the window would: software is `Frame::present` into a
//! window-sized canvas plus a copy into a second buffer (the softbuffer
//! copy); `--gpu` uploads what changed, draws into an offscreen
//! framebuffer and waits for the GPU (`glFinish`). Chrome painting is not
//! part of the loop: it is the same canvas every frame in both modes, so
//! the numbers are the cost of presenting the page, not of the whole
//! `App::redraw`.
//!
//! `--selftest` instead runs the synthetic GL-versus-software comparison.
//!
//! With `--check-every N` (GPU) every N frames the GPU picture of the page
//! area is read back and compared with `Frame::present` of the same frame
//! and scroll.

use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rabbithole_engine::gfx::{Canvas, Color, Rect};
use rabbithole_engine::net::{Request, Url};
use rabbithole_engine::LocalStorage;

use super::content::{ContentConfig, ContentHandle, ContentSettings, Frame, FromContent, Sink, ToContent, ViewSize};
use super::gpu::{self, plan::IRect, Backend, Scene};

const W: u32 = 1200;
const H: u32 = 800;
const CHROME: Color = Color { r: 0xf1, g: 0xf3, b: 0xf4, a: 255 };

/// CPU time of the calling thread (ms).
fn thread_cpu_ms() -> f64 {
    #[cfg(unix)]
    {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: plain syscall writing into `ts`.
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
        return ts.tv_sec as f64 * 1e3 + ts.tv_nsec as f64 / 1e6;
    }
    #[allow(unreachable_code)]
    0.0
}

/// User + system CPU time of the process (ms).
fn process_cpu_ms() -> f64 {
    #[cfg(unix)]
    {
        // SAFETY: getrusage fills the zeroed struct.
        let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
        unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
        let tv = |t: libc::timeval| t.tv_sec as f64 * 1e3 + t.tv_usec as f64 / 1e3;
        return tv(ru.ru_utime) + tv(ru.ru_stime);
    }
    #[allow(unreachable_code)]
    0.0
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let i = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

struct Options {
    url: String,
    gpu: bool,
    seconds: u64,
    check_every: Option<u32>,
    anim: bool,
    /// Wait for the GPU after each frame (honest wall time); `--no-finish` measures submission only.
    finish: bool,
}

fn parse(args: &[String]) -> Result<Options, String> {
    let (mut url, mut gpu, mut seconds, mut check_every, mut anim, mut finish) = (None, false, 15u64, None, false, true);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--gpu" => gpu = true,
            "--anim" => anim = true,
            "--no-finish" => finish = false,
            "--seconds" => seconds = it.next().and_then(|s| s.parse().ok()).ok_or("--seconds needs a number")?,
            "--check-every" => check_every = Some(it.next().and_then(|s| s.parse().ok()).filter(|n| *n > 0).ok_or("--check-every needs a positive number")?),
            s if !s.starts_with('-') => url = Some(s.to_string()),
            other => return Err(format!("unknown option `{other}`")),
        }
    }
    let url = url.ok_or("usage: rabbithole composite-bench <URL> [--gpu] [--seconds N] [--check-every N] [--anim]")?;
    Ok(Options { url, gpu, seconds, check_every, anim, finish })
}

#[derive(Default)]
struct Diff {
    checks: u32,
    max: u32,
    over2: u64,
    pixels: u64,
}

fn compare(gpu_px: &[u32], soft: &Canvas, rect: IRect, diff: &mut Diff) {
    diff.checks += 1;
    let w = rect.w as usize;
    for row in 0..rect.h as usize {
        let s = &soft.data[(rect.y as usize + row) * soft.width as usize + rect.x as usize..][..w];
        for (g, s) in gpu_px[row * w..(row + 1) * w].iter().zip(s) {
            let d = (0..3).map(|c| (((g >> (c * 8)) & 255) as i32 - ((s >> (c * 8)) & 255) as i32).unsigned_abs()).max().unwrap_or(0);
            diff.max = diff.max.max(d);
            diff.over2 += (d > 2) as u64;
            diff.pixels += 1;
        }
    }
}

pub fn run(args: &[String]) -> Result<(), String> {
    if args.iter().any(|a| a == "--selftest") {
        let gpu = gpu::selftest::gl_readback()?;
        println!("composite-bench selftest: GL composite matches the software path on {gpu}");
        return Ok(());
    }
    let opt = parse(args)?;
    let url = Url::parse(&super::omnibox::resolve_input(&opt.url, crate::settings::SearchEngine::DuckDuckGo, "about:home")).ok_or("bad URL")?;
    let area = Rect::new(0.0, 80.0, W as f32, (H - 120) as f32);
    let mut compositor = if opt.gpu {
        let c = gpu::offscreen((W, H)).map_err(|e| format!("no offscreen GL context: {e}"))?;
        eprintln!("rh_gpu offscreen context: {}", c.backend.description);
        Some(c)
    } else {
        None
    };

    let (tx, rx) = std::sync::mpsc::channel();
    let tx = Mutex::new(tx);
    let sink: Sink = Arc::new(move |_tab, _epoch, msg| {
        let _ = tx.lock().unwrap().send(msg);
    });
    let view = ViewSize::new(W, H - 120, 1.0);
    let config = ContentConfig {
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
        site: None,
    };
    let start = Instant::now();
    let cpu_start = process_cpu_ms();
    let handle = ContentHandle::spawn(1, 1, config, sink);
    handle.send(ToContent::SetActive(true));
    if opt.gpu {
        handle.send(ToContent::Compositor(true));
    }
    handle.send(ToContent::Navigate { request: Request::get(url.clone()), push_history: true });

    // The window canvas the chrome is painted on: the same every frame.
    let mut window = Canvas::new(W, H);
    window.clear(CHROME);
    if opt.gpu {
        // Premultiplied chrome with a transparent page area.
        window.fill_rect(area, Color::BLACK);
    }
    let mut copy = vec![0u32; (W * H) as usize];
    let mut reference = Canvas::new(W, H);
    let area_i = IRect::covering(area);

    let mut frame: Option<Frame> = None;
    let mut scroll = 0.0f32;
    let mut down = true;
    let (mut frames_in, mut props_in) = (0u64, 0u64);
    let (mut wall, mut cpu): (Vec<f64>, Vec<f64>) = (Vec::new(), Vec::new());
    let mut diff = Diff::default();
    let mut presented = 0u32;
    let mut first_frame_at: Option<(Instant, f64)> = None;
    while start.elapsed() < Duration::from_secs(opt.seconds) {
        let tick = Instant::now();
        while let Ok(msg) = rx.try_recv() {
            match msg {
                FromContent::Frame(f) => {
                    frames_in += 1;
                    first_frame_at.get_or_insert((Instant::now(), process_cpu_ms()));
                    frame = Some(f);
                }
                FromContent::LayerProps { seq, props } => {
                    props_in += 1;
                    if let Some(f) = frame.as_mut().filter(|f| f.seq == seq) {
                        f.layer_props = props;
                    }
                }
                FromContent::ScrollTo { y, .. } => scroll = y,
                _ => {}
            }
        }
        if let Some(f) = &frame {
            if !opt.anim {
                let max = (f.content.1 - view.viewport.height).max(0.0);
                scroll = if down { scroll + 20.0 } else { scroll - 20.0 };
                if scroll >= max {
                    scroll = max;
                    down = false;
                } else if scroll <= 0.0 {
                    scroll = 0.0;
                    down = true;
                }
                handle.send(ToContent::Scroll { x: 0.0, y: scroll });
            }
            let cpu0 = thread_cpu_ms();
            let t0 = Instant::now();
            match compositor.as_mut() {
                None => {
                    window.clear(CHROME);
                    f.present(&mut window, area, (0.0, scroll), 1.0);
                    copy.copy_from_slice(&window.data);
                }
                Some(c) => {
                    let scene = Scene {
                        target: (W, H),
                        offset: (0, 0),
                        window: (W, H),
                        chrome: &window.data,
                        overlay: false,
                        area,
                        scroll: (0.0, scroll),
                        scale: 1.0,
                        frame: Some(f),
                        page_bg: Color::WHITE,
                        chrome_bg: CHROME,
                        clear: CHROME,
                    };
                    c.render(&scene)?;
                    if opt.finish {
                        c.backend.finish();
                    }
                }
            }
            wall.push(t0.elapsed().as_secs_f64() * 1e3);
            cpu.push(thread_cpu_ms() - cpu0);
            presented += 1;
            if let (Some(c), Some(n)) = (compositor.as_mut(), opt.check_every) {
                // `Frame::present` ignores layer properties: only compare identity frames.
                let identity = f.layer_props.iter().all(|p| p.is_identity());
                if presented % n == 0 && identity {
                    let px = c.backend.read_pixels(area_i);
                    reference.clear(CHROME);
                    f.present(&mut reference, area, (0.0, scroll), 1.0);
                    compare(&px, &reference, area_i, &mut diff);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(16).saturating_sub(tick.elapsed()));
    }
    let total_wall = start.elapsed().as_secs_f64();
    let total_cpu = process_cpu_ms() - cpu_start;
    wall.sort_by(|a, b| a.total_cmp(b));
    cpu.sort_by(|a, b| a.total_cmp(b));
    let after_first = first_frame_at.map(|(t, c)| (t.elapsed().as_secs_f64(), process_cpu_ms() - c));
    let stats = compositor.as_ref().map(|c| c.stats);
    let strategy = compositor.as_ref().map(|c| c.config().label()).unwrap_or_default();
    let opt_f = |v: Option<f64>| v.map(|v| format!("{v:.3}")).unwrap_or_else(|| "null".into());
    let check = if opt.gpu && opt.check_every.is_some() {
        format!("{{\"checks\":{},\"max_channel_diff\":{},\"fraction_over_2\":{:.6}}}", diff.checks, diff.max, if diff.pixels > 0 { diff.over2 as f64 / diff.pixels as f64 } else { 0.0 })
    } else {
        "null".into()
    };
    let gpu_stats = match stats {
        Some(s) => format!("{{\"tile_uploads\":{},\"layer_uploads\":{},\"chrome_rows\":{},\"soft_frames\":{},\"tiles_skipped\":{},\"video_uploads\":{},\"video_bytes\":{},\"video_soft_fallbacks\":{},\"upload_calls\":{},\"atlas_bands\":{},\"uploaded_mb\":{:.1},\"strategy\":\"{}\"}}", s.tile_uploads, s.layer_uploads, s.chrome_rows, s.soft_frames, s.tiles_skipped, s.video_uploads, s.video_bytes, s.video_soft_fallbacks, s.upload_calls, s.atlas_bands, s.bytes as f64 / 1e6, strategy),
        None => "null".into(),
    };
    let json = format!(
        "{{\"url\":\"{}\",\"mode\":\"{}\",\"finish\":{},\"anim\":{},\"window\":[{W},{H}],\"seconds\":{},\"frames\":{presented},\"ui_frame_ms\":{{\"median\":{:.3},\"p95\":{:.3},\"max\":{:.3}}},\"ui_cpu_ms_median\":{:.3},\"process_cpu_ms\":{total_cpu:.1},\"wall_s\":{total_wall:.2},\"process_cpu_ms_after_first_frame\":{},\"wall_s_after_first_frame\":{},\"content_frames\":{frames_in},\"layer_props_messages\":{props_in},\"check\":{check},\"gpu_stats\":{gpu_stats}}}",
        url.to_string().replace('\\', "\\\\").replace('"', "\\\""),
        if opt.gpu { "gpu" } else { "software" },
        opt.finish,
        opt.anim,
        opt.seconds,
        percentile(&wall, 0.5),
        percentile(&wall, 0.95),
        wall.last().copied().unwrap_or(0.0),
        percentile(&cpu, 0.5),
        opt_f(after_first.map(|a| a.1)),
        opt_f(after_first.map(|a| a.0)),
    );
    println!("mode: {}{}", if opt.gpu { "GPU (offscreen)" } else { "software" }, if opt.anim { ", animation (no scroll)" } else { "" });
    println!("url: {url}");
    println!("frames presented: {presented}, content frames received: {frames_in}, layer-props messages: {props_in}");
    println!("UI frame time: median {:.3} ms, p95 {:.3} ms, max {:.3} ms; UI-thread CPU median {:.3} ms", percentile(&wall, 0.5), percentile(&wall, 0.95), wall.last().copied().unwrap_or(0.0), percentile(&cpu, 0.5));
    println!("process CPU {total_cpu:.0} ms over {total_wall:.1} s wall");
    if opt.gpu && opt.check_every.is_some() {
        println!("pixel check: {} comparisons, max channel diff {}, {:.4}% of pixels differ by more than 2", diff.checks, diff.max, if diff.pixels > 0 { diff.over2 as f64 * 100.0 / diff.pixels as f64 } else { 0.0 });
    }
    println!("composite-bench: {json}");
    Ok(())
}
