//! Headless screenshot helper used during development:
//! `cargo run --release -p rabbithole-engine --example shot -- <url> <out.png> [width] [height]`
use rabbithole_engine::{Engine, Viewport};
use rabbithole_gfx::Canvas;

/// The browser's allocator (as in `app/src/main.rs`), so script memory and
/// the collector's byte-based trigger behave as in the browser.
#[global_allocator]
static ALLOC: rabbithole_engine::script::js::alloc::RhAlloc = rabbithole_engine::script::js::alloc::RhAlloc;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let url = args.get(1).map(String::as_str).unwrap_or("about:home");
    let out = args.get(2).map(String::as_str).unwrap_or("shot.png");
    let w: u32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(1200);
    let h: u32 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(900);
    let mut engine = Engine::new();
    // The screenshot helper enables network and cosmetic filters by default.
    // RH_NO_ADBLOCK=1 turns them off. When on, wait for the filter engine so
    // the page is not loaded with the small fallback list.
    engine.loader.fetcher.block_trackers = std::env::var("RH_NO_ADBLOCK").is_err();
    if engine.loader.fetcher.block_trackers {
        let t = std::time::Instant::now();
        rabbithole_engine::net::blocker::wait_until_ready();
        eprintln!("[adblock] engine ready in {:?}", t.elapsed());
    }
    if let Ok(ua) = std::env::var("RH_UA") { engine.loader.fetcher.user_agent = ua; }
    let t0 = std::time::Instant::now();
    engine.loader.load_fonts = std::env::var("RH_NO_FONTS").is_err();
    engine.loader.load_images = std::env::var("RH_NO_IMAGES").is_err();
    engine.loader.load_scripts = std::env::var("RH_NO_JS").is_err();
    engine.scripting = engine.loader.load_scripts;
    let t1 = std::time::Instant::now();
    let vp = Viewport { width: w as f32, height: h as f32 };
    let loaded = match engine.loader.load(url, vp) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    };
    // RH_INJECT=<file.js>: run this script before the page's own.
    let mut loaded = loaded;
    if let Ok(path) = std::env::var("RH_INJECT") {
        let source = std::fs::read_to_string(&path).expect("read RH_INJECT");
        loaded.scripts.insert(0, rabbithole_engine::ScriptSource {
            cors: None,
            node: rabbithole_engine::dom::Document::ROOT,
            url: None,
            source,
            is_module: false,
            script_encoding: None,
            defer: false,
            is_async: false,
            render_blocking: false,
            fetched: false,
            opaque: false,
            failed: false,
            integrity: None,
            prepared: false,
        });
    }
    let t1b = std::time::Instant::now();
    eprintln!("fetch+discovery {:?} ({} sheets, {} images, {} fonts)", t1b - t1, loaded.sheets.len(), loaded.images.len(), loaded.fonts.len());
    let page = engine.build_page(loaded, vp);
    let tb = std::time::Instant::now();
    eprintln!("build_page {:?}", tb - t1b);
    let page: Result<_, rabbithole_engine::EngineError> = Ok(page);
    let page = match page {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    };
    let t2 = std::time::Instant::now();
    if std::env::var("RH_DUMP_LAYOUT").is_ok() {
        eprintln!("{}", page.layout.dump());
    }
    if std::env::var("RH_DEBUG_ITEMS").is_ok() {
        for it in &page.display_list.items {
            if let rabbithole_engine::layout::DisplayItem::Image { rect, src, image, opacity, .. } = it {
                eprintln!("Image item: dest={rect:?} src={src:?} image={}x{} opacity={opacity}", image.width, image.height);
            }
        }
        eprintln!("images map: {}", page.images.len());
    }
    if let Ok(needle) = std::env::var("RH_DEBUG_TEXT") {
        use rabbithole_engine::layout::DisplayItem as D;
        let items = &page.display_list.items;
        for (i, it) in items.iter().enumerate() {
            if let D::Text { x, y, text, .. } = it {
                if text.contains(&needle) {
                    eprintln!("{i}: Text {text:?} at ({x}, {y})");
                    // Print the open stack above it.
                    let mut depth: i32 = 0;
                    for j in (0..i).rev() {
                        match &items[j] {
                            D::PopClip | D::PopTransform | D::PopLayer(_) | D::PopFixed => depth += 1,
                            D::PushClip(_) | D::PushClipRounded(..) | D::PushClipPath { .. } | D::PushTransform(_) | D::PushLayer(_) | D::PushFixed => {
                                if depth == 0 {
                                    eprintln!("   open at {j}: {:?}", items[j]);
                                } else {
                                    depth -= 1;
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }
    if std::env::var("RH_DEBUG_DL").is_ok() {
        use rabbithole_engine::layout::DisplayItem as D;
        for (i, it) in page.display_list.items.iter().enumerate() {
            match it {
                D::PushTransform(m) => eprintln!("{i}: PushTransform {m:?}"),
                D::PushFixed => eprintln!("{i}: PushFixed"),
                D::PushLayer(r) => eprintln!("{i}: PushLayer {r:?}"),
                D::PushClip(r) => eprintln!("{i}: PushClip {r:?}"),
                D::PushClipRounded(r, _) => eprintln!("{i}: PushClipRounded {r:?}"),
                D::PushClipPath { bounds, clip, .. } => {
                    use rabbithole_engine::layout::clip_path::PaintClip;
                    let rounded = match clip {
                        PaintClip::Path { rounded, .. } => *rounded,
                        PaintClip::Svg(_) => None,
                    };
                    eprintln!("{i}: PushClipPath {bounds:?} {rounded:?}");
                }
                D::PopClip => eprintln!("{i}: PopClip"),
                D::Rect { rect, .. } | D::RectRadii { rect, .. } => eprintln!("{i}: Fill {rect:?}"),
                _ => {}
            }
        }
    }
    // Let timers run for a bit (like a browser would) before painting.
    let mut page = page;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(std::env::var("RH_JS_WAIT").ok().and_then(|v| v.parse().ok()).unwrap_or(300));
    // RH_PROGRESS=<js>: evaluated and printed every 10 s while waiting;
    // RH_DONE=<js>: stop waiting once it evaluates to true.
    let progress = std::env::var("RH_PROGRESS").ok();
    let done = std::env::var("RH_DONE").ok();
    let mut next_report = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let (mut idle_waits, mut idle_time) = (0u32, std::time::Duration::ZERO);
    let mut playback_canvas = (std::env::var("RH_MEDIA_STATS").as_deref() == Ok("1")).then(|| Canvas::new(w, h));
    if let Some(canvas) = &mut playback_canvas {
        engine.render_damage(&mut page, canvas);
    }
    while std::time::Instant::now() < deadline {
        if std::time::Instant::now() >= next_report {
            next_report = std::time::Instant::now() + std::time::Duration::from_secs(10);
            if let Some(js) = &progress {
                eprintln!("[progress {:?}] {}", t0.elapsed(), engine.eval_in_page(&mut page, js));
                for (level, msg) in page.take_console() {
                    eprintln!("[console.{level}] {msg}");
                }
            }
            if let Some(js) = &done {
                if engine.eval_in_page(&mut page, js) == "true" {
                    break;
                }
            }
        }
        match page.next_script_due() {
            Some(due) => {
                let now = engine.start.elapsed().as_secs_f64() * 1000.0;
                if due > now {
                    // Idle until the next task: collector work first, then
                    // sleep. A sleep wakes up late (0.1-1 ms, more in VMs),
                    // which timers and animation frames would inherit: the
                    // last stretch is spun so they run on time.
                    const SPIN: std::time::Duration = std::time::Duration::from_micros(1500);
                    let wait = std::time::Duration::from_micros(((due - now) * 1000.0) as u64).min(std::time::Duration::from_millis(50));
                    let until = std::time::Instant::now() + wait;
                    let wake = until.checked_sub(SPIN).unwrap_or(until);
                    idle_waits += 1;
                    idle_time += wait;
                    engine.idle_gc(&mut page, wake);
                    std::thread::sleep(wake.saturating_duration_since(std::time::Instant::now()));
                    while std::time::Instant::now() < until {
                        std::hint::spin_loop();
                    }
                }
                let outcome = engine.tick(&mut page);
                if let Some(canvas) = &mut playback_canvas {
                    let start = page.video_paint_start();
                    if outcome.relayout || start.is_some() {
                        let damage = engine.render_damage(&mut page, canvas);
                        page.finish_video_paint(start);
                        if start.is_some() {
                            eprintln!("rh_video damage {:?}", damage);
                        }
                    }
                }
            }
            None => break,
        }
    }
    // Then let background image loads (lazy, srcset, script-driven) land.
    let img_deadline = std::time::Instant::now() + std::time::Duration::from_millis(std::env::var("RH_IMG_WAIT").ok().and_then(|v| v.parse().ok()).unwrap_or(4000));
    while page.images_in_flight() > 0 && std::time::Instant::now() < img_deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
        let _ = engine.tick(&mut page);
    }
    let _ = engine.tick(&mut page);
    if std::env::var("RH_DEBUG_ITEMS").is_ok() {
        eprintln!("images after wait: {} (in flight {})", page.images.len(), page.images_in_flight());
    }
    // RH_CLICK=<css selector> clicks the element's center like the GUI
    // does; RH_TYPE=<text> then types into the focused control.
    // RH_CLICK_AT=x,y clicks a viewport point (e.g. inside an iframe).
    if let Some((x, y)) = std::env::var("RH_CLICK_AT").ok().and_then(|v| v.split_once(',').and_then(|(a, b)| Some((a.trim().parse::<f32>().ok()?, b.trim().parse::<f32>().ok()?)))) {
        let up = engine.click_at(&mut page, x, y, Default::default());
        eprintln!("click at ({x}, {y}): target {:?} action {:?}", up.target.and_then(|t| page.doc.tag(t).map(str::to_string)), up.action);
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(std::env::var("RH_JS_WAIT").ok().and_then(|v| v.parse().ok()).unwrap_or(300));
        while std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
            let _ = engine.tick(&mut page);
        }
        if let Ok(js) = std::env::var("RH_FRAME_EVAL") {
            for c in page.frames.children.iter_mut() {
                if let Some(child) = c.page.as_mut() {
                    let url = child.url.to_string();
                    eprintln!("frame {url}: {}", engine.eval_in_page(child, &js));
                }
            }
        }
    }
    if let Ok(sel) = std::env::var("RH_CLICK") {
        let js = format!("(()=>{{const e=document.querySelector({sel:?}); if(!e) return ''; const r=e.getBoundingClientRect(); return (r.x+r.width/2)+','+(r.y+r.height/2)}})()");
        let at = engine.eval_in_page(&mut page, &js);
        let at = at.trim_matches(|c| c == '\'' || c == '"');
        if let Some((x, y)) = at.split_once(',').and_then(|(a, b)| Some((a.parse::<f32>().ok()?, b.parse::<f32>().ok()?))) {
            eprintln!("click {sel} at ({x}, {y})");
            let up = engine.click_at(&mut page, x, y, Default::default());
            eprintln!("click action {:?}", up.action);
            if let Ok(text) = std::env::var("RH_TYPE") {
                if let Some(f) = page.state.focused {
                    page.set_control_text(f, &text);
                    engine.restyle(&mut page);
                }
            }
        } else {
            eprintln!("click target {sel} not found ({at})");
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(std::env::var("RH_JS_WAIT").ok().and_then(|v| v.parse().ok()).unwrap_or(300));
        while std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
            let _ = engine.tick(&mut page);
        }
    }
    if let Ok(needle) = std::env::var("RH_DEBUG_TEXT") {
        use rabbithole_engine::layout::DisplayItem as D;
        for (i, it) in page.display_list.items.iter().enumerate() {
            if let D::Text { x, y, text, color, .. } = it {
                if text.contains(&needle) {
                    eprintln!("after: {i}: Text {text:?} at ({x}, {y}) color {color:?}");
                }
            }
        }
        eprintln!("layout:\n{}", page.layout_dump().lines().filter(|l| l.contains(&needle) || l.contains("textarea")).collect::<Vec<_>>().join("\n"));
    }
    if let Ok(js) = std::env::var("RH_EVAL") {
        eprintln!("eval: {}", engine.eval_in_page(&mut page, &js));
    }
    if rabbithole_engine::script::js::gcstats::enabled() {
        eprintln!("[idle] {idle_waits} waits, {:.1} ms", idle_time.as_secs_f64() * 1000.0);
    }
    rabbithole_engine::script::js::gcstats::report();
    for (level, msg) in page.take_console() {
        eprintln!("[console.{level}] {msg}");
    }
    if std::env::var("RH_DUMP_GROUPS").is_ok() {
        use rabbithole_engine::layout::DisplayItem as D;
        for (i, it) in page.display_list.items.iter().enumerate() {
            match it {
                D::Filtered { bounds, filters, items, svg } => eprintln!("[groups] {i}: Filtered {bounds:?} {filters:?} svg={} n={}", svg.is_some(), items.len()),
                D::Blended { bounds, mode, .. } => eprintln!("[groups] {i}: Blended {bounds:?} mode={mode}"),
                D::Isolated { bounds, .. } => eprintln!("[groups] {i}: Isolated {bounds:?}"),
                D::BackdropFilter { rect, filters, .. } => eprintln!("[groups] {i}: Backdrop {rect:?} {filters:?}"),
                D::Image { rect, image, .. } if image.width > 64 && image.height > 64 => eprintln!("[groups] {i}: Image {rect:?} {}x{}", image.width, image.height),
                _ => {}
            }
        }
    }
    let mut canvas = Canvas::new(w, h);
    if std::env::var("RH_PROFILE").is_ok() {
        let t = std::time::Instant::now();
        engine.restyle(&mut page);
        eprintln!("[profile] restyle+layout+display list {:?}", t.elapsed());
        let t = std::time::Instant::now();
        engine.relayout_only(&mut page);
        eprintln!("[profile] layout+display list {:?}", t.elapsed());
        let t = std::time::Instant::now();
        engine.rebuild_display_list(&mut page);
        eprintln!("[profile] display list {:?}", t.elapsed());
        // Per-item-kind paint cost.
        use rabbithole_engine::layout::{DisplayItem as D, DisplayList};
        let mut kinds: std::collections::BTreeMap<&'static str, (usize, std::time::Duration)> = Default::default();
        let mut c2 = Canvas::new(w, h);
        let mut stack_items = Vec::new();
        for it in &page.display_list.items {
            let name = match it {
                D::Rect { .. } => "Rect", D::RectRadii { .. } => "RectRadii", D::Border { .. } => "Border", D::BoxShadow { .. } => "BoxShadow",
                D::Text { .. } => "Text", D::Image { .. } => "Image", D::ImageTiled { .. } => "ImageTiled", D::Line { .. } => "Line",
                D::PushClip(_) | D::PushClipRounded(..) | D::PushClipPath { .. } | D::PopClip => "Clip", D::PushTransform(_) | D::PopTransform => "Transform",
                D::PushLayer(_) | D::PopLayer(_) | D::LayerMask(_) | D::MaskComposite(_) | D::LayerBlend(_) => "Layer", D::PushFixed | D::PopFixed => "Fixed",
                D::Filtered { .. } | D::BackdropFilter { .. } | D::Isolated { .. } | D::Blended { .. } => "Filter", D::Transform3d(_) => "Transform3d",
            };
            let single = DisplayList { items: vec![it.clone()], ..Default::default() };
            let t = std::time::Instant::now();
            if matches!(name, "Clip" | "Transform" | "Layer" | "Fixed") {
                stack_items.push(it.clone());
                continue;
            }
            rabbithole_engine::layout::paint(&single, &mut c2, &page.fonts, 0.0, 0.0);
            let e = kinds.entry(name).or_insert((0, std::time::Duration::ZERO));
            e.0 += 1;
            e.1 += t.elapsed();
        }
        for (k, (n, d)) in &kinds {
            eprintln!("[profile] paint {k}: {n} items {d:?}");
        }
        let mut flat = page.display_list.clone();
        for it in &mut flat.items {
            if let D::PushClipRounded(r, _) = it {
                *it = D::PushClip(*r);
            }
        }
        let mut c3 = Canvas::new(w, h);
        let t = std::time::Instant::now();
        rabbithole_engine::layout::paint(&flat, &mut c3, &page.fonts, 0.0, 0.0);
        eprintln!("[profile] full paint with no-rounded-clips {:?}", t.elapsed());
        let mut c4 = Canvas::new(w, h);
        let t = std::time::Instant::now();
        rabbithole_engine::layout::paint(&page.display_list, &mut c4, &page.fonts, 0.0, 0.0);
        eprintln!("[profile] full paint {:?}", t.elapsed());
        let mut nolayer = page.display_list.clone();
        nolayer.items.retain(|it| !matches!(it, D::PushLayer(_) | D::PopLayer(_)));
        let mut c5 = Canvas::new(w, h);
        let t = std::time::Instant::now();
        rabbithole_engine::layout::paint(&nolayer, &mut c5, &page.fonts, 0.0, 0.0);
        eprintln!("[profile] full paint without layers {:?}", t.elapsed());
    }
    // Scroll like a browser navigating to the URL's fragment (or RH_SCROLL).
    let scroll_y = std::env::var("RH_SCROLL")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .or_else(|| page.url.fragment.clone().and_then(|f| page.fragment_scroll(&f)))
        .unwrap_or(0.0);
    engine.set_page_scroll(&mut page, 0.0, scroll_y);
    engine.present(&mut page);
    engine.render(&page, &mut canvas, 0.0, scroll_y);
    let t3 = std::time::Instant::now();
    image::save_buffer(out, &canvas.to_rgba8(), w, h, image::ExtendedColorType::Rgba8).expect("write png");
    let rss_kb = std::fs::read_to_string("/proc/self/status").ok().and_then(|s| s.lines().find(|l| l.starts_with("VmHWM:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok()));
    eprintln!(
        "[adblock] enabled={} blocked_requests={} wall={:?} peak_rss_kb={}",
        engine.loader.fetcher.block_trackers,
        engine.loader.fetcher.blocked_requests.load(std::sync::atomic::Ordering::Relaxed),
        t0.elapsed(),
        rss_kb.map_or("?".to_string(), |v| v.to_string())
    );
    eprintln!(
        "{} | fonts {:?} load+layout {:?} paint {:?} | {}x{} content {}x{} | {} display items",
        page.title,
        t1 - t0,
        t2 - t1,
        t3 - t2,
        w,
        h,
        page.content_width(),
        page.content_height(),
        page.display_list.items.len()
    );
}
