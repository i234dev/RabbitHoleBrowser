//! Headless command line subcommands: screenshot, text, links, dump, cookies.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rabbithole_engine::net::Initiator;
use rabbithole_engine::net::{blocker, CookieJar, Request, Url};
use rabbithole_engine::{Engine, EngineError, Loaded, Page, Viewport};

use crate::profile::{blocking_for, AdblockSites, Profile};
use crate::settings::Settings;

/// Whether CLI sessions identify as RabbitHoleBot (`--bot`) instead of the
/// default standard browser identity shared with the GUI.
static BOT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// `--no-robots`: with `--bot`, skip the robots.txt checks.
static NO_ROBOTS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Set by `--bot` (any headless subcommand).
pub fn set_bot(on: bool) {
    BOT.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Set by `--no-robots` (any headless subcommand).
pub fn set_no_robots(on: bool) {
    NO_ROBOTS.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Hard cap on the height of a full-page capture (CSS px).
pub const MAX_FULL_HEIGHT: u32 = 20_000;

/// Options for a headless capture.
#[derive(Debug, Clone)]
pub struct CaptureOptions {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub full_page: bool,
    pub scroll_y: f32,
    pub images: bool,
}

impl Default for CaptureOptions {
    fn default() -> Self {
        CaptureOptions { width: 1280, height: 800, scale: 1.0, full_page: false, scroll_y: 0.0, images: true }
    }
}

/// Result of a headless capture: tightly packed RGBA8 pixels.
pub struct Capture {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub title: String,
}

/// An engine wired to the persistent cookie jar of the profile.
pub struct Session {
    pub engine: Engine,
    pub profile: Profile,
    pub cookies: Arc<Mutex<CookieJar>>,
    block_trackers: bool,
    adblock_sites: AdblockSites,
    /// How long to let timers run after load (ms) so script-rendered
    /// content settles.
    pub wait_ms: u64,
    /// Print page console output to stderr.
    pub verbose: bool,
}

/// Script-related command line options shared by all subcommands.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JsOptions {
    pub enabled: bool,
    pub wait_ms: u64,
    pub verbose: bool,
}

impl JsOptions {
    /// From `--no-js`, `--wait <ms>` and `--verbose` (default wait when JS
    /// is on: `default_wait`).
    pub fn from_flags(flags: &[(&str, &str)], default_wait: u64) -> Result<JsOptions, String> {
        let enabled = !has_flag(flags, "no-js");
        let wait_ms = parse_num(flags, "wait", if enabled { default_wait } else { 0 })?;
        Ok(JsOptions { enabled, wait_ms, verbose: has_flag(flags, "verbose") })
    }
}

impl Session {
    /// `system_fonts`: scan platform fonts (slower start; needed for
    /// faithful screenshots).
    pub fn new(system_fonts: bool) -> Session {
        let profile = Profile::locate();
        let cookies = profile.load_cookies();
        let mut engine = if system_fonts { Engine::new() } else { Engine::new_bundled_fonts_only() };
        engine.system_generics = system_fonts;
        engine.loader.fetcher.cookies = Some(cookies.clone());
        engine.loader.fetcher.signal = Some(rabbithole_engine::net::wake::NetworkSignal::for_waiting());
        // Text and capture commands read the whole page.
        engine.render_skipped_contents = true;
        let block_trackers = Settings::load(&profile.settings_path()).block_trackers;
        let adblock_sites = AdblockSites::load(&profile.adblock_sites_path());
        engine.loader.fetcher.block_trackers = block_trackers;
        blocker::configure_profile(&profile.dir);
        // Same standard browser identity as the GUI unless `--bot` asked
        // for the RabbitHoleBot identity (which also respects robots.txt).
        if BOT.load(std::sync::atomic::Ordering::Relaxed) {
            engine.loader.fetcher.set_header_profile(rabbithole_engine::net::HeaderProfile::Bot);
            if NO_ROBOTS.load(std::sync::atomic::Ordering::Relaxed) {
                engine.loader.fetcher.respect_robots = false;
            }
        }
        profile.configure_web_storage(&mut engine);
        Session { engine, profile, cookies, block_trackers, adblock_sites, wait_ms: 1000, verbose: false }
    }

    /// Apply `--no-js` / `--wait` / `--verbose`.
    pub fn with_js(mut self, js: JsOptions) -> Session {
        self.engine.scripting = js.enabled;
        self.engine.loader.load_scripts = js.enabled;
        self.wait_ms = js.wait_ms;
        self.verbose = js.verbose;
        self
    }

    pub fn save(&self) {
        self.profile.save_cookies(&self.cookies);
    }

    fn load_top_level(&mut self, req: &Request, viewport: Viewport) -> Result<Loaded, EngineError> {
        let blocking = blocking_for(self.block_trackers, &self.adblock_sites.sites, &req.url);
        if self.engine.loader.fetcher.block_trackers != blocking {
            self.engine.loader.clear_image_cache();
        }
        self.engine.loader.fetcher.block_trackers = blocking;
        if blocking && req.url.is_http() {
            blocker::wait_until_ready();
        }
        self.engine.loader.load_request(req, viewport)
    }

    /// Load a page with an arbitrary request; downloads are an error here.
    pub fn load_request(&mut self, req: &Request, viewport: Viewport) -> Result<Page, String> {
        let loaded = self.load_top_level(req, viewport).map_err(|e| e.to_string())?;
        let mut page = match loaded {
            Loaded::Page(p) => self.engine.build_page(p, viewport),
            Loaded::Download(s) => return Err(format!("{} is a download ({}), not a page", s.url, s.content_type)),
            Loaded::NoContent => return Err(format!("{} has no content", req.url)),
        };
        // Follow redirects requested by the page itself (script during load
        // or timers, `<meta http-equiv=refresh>`), up to a few hops.
        for _hop in 0..5 {
            let mut nav = self.engine.take_page_navigation(&mut page);
            if nav.is_none() && page.has_scripts() && self.wait_ms > 0 {
                nav = crate::scripting::settle(&self.engine, &mut page, self.wait_ms);
            }
            let Some(nav) = nav else { break };
            if std::env::var_os("RH_DEBUG_SCRIPTS").is_some() {
                eprintln!("[cli] following page navigation to {}", nav.request.url);
            }
            self.flush_console(&mut page);
            match self.load_top_level(&nav.request, viewport).map_err(|e| e.to_string())? {
                Loaded::Page(p) => page = self.engine.build_page(p, viewport),
                Loaded::Download(s) => return Err(format!("{} is a download ({}), not a page", s.url, s.content_type)),
                Loaded::NoContent => break,
            }
        }
        self.flush_console(&mut page);
        self.save();
        Ok(page)
    }

    /// Print (when verbose) and clear the page's console messages.
    pub fn flush_console(&self, page: &mut Page) {
        for (level, msg) in page.take_console() {
            if self.verbose || level == "error" && std::env::var("RH_JS_LOG").is_ok() {
                eprintln!("[console.{level}] {msg}");
            }
        }
    }
}

/// Load `url` and render it into an RGBA buffer according to `opts`.
pub fn capture(session: &mut Session, url: &str, opts: &CaptureOptions) -> Result<Capture, String> {
    session.engine.loader.load_images = opts.images;
    let scale = if opts.scale.is_finite() && opts.scale > 0.0 { opts.scale } else { 1.0 };
    let width = opts.width.max(1);
    let viewport_h = opts.height.max(1);
    let viewport = Viewport { width: width as f32, height: viewport_h as f32 };
    let parsed = Url::parse(url).ok_or_else(|| format!("invalid URL: {url}"))?;
    let mut page = session.load_request(&Request::get(parsed).from_client(Initiator::Browser), viewport)?;
    if opts.full_page && opts.images {
        // Images far down the page wait for scrolling otherwise.
        session.engine.load_images_for_capture(&mut page, None);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while page.images_in_flight() > 0 && std::time::Instant::now() < deadline {
            // (Pictures that arrive together are taken in together.)
            std::thread::sleep(std::time::Duration::from_millis(25));
            let seen = session.engine.loader.fetcher.signal.as_ref().map(|s| s.arrivals());
            let _ = session.engine.tick(&mut page);
            if let (Some(signal), Some(seen)) = (&session.engine.loader.fetcher.signal, seen) {
                if page.images_in_flight() > 0 {
                    signal.wait(seen, Some(deadline.saturating_duration_since(std::time::Instant::now())));
                }
            }
        }
    }
    let css_height = if opts.full_page { (page.content_height().ceil() as u32).clamp(1, MAX_FULL_HEIGHT) } else { viewport_h };
    let px_w = ((width as f32) * scale).round().max(1.0) as u32;
    let px_h = ((css_height as f32) * scale).round().max(1.0) as u32;
    let mut canvas = rabbithole_engine::gfx::Canvas::new(px_w, px_h);
    let max_scroll = (page.content_height() - css_height as f32).max(0.0);
    // Without an explicit scroll, scroll to the URL's fragment like a
    // browser navigating to it.
    let wanted = match opts.scroll_y {
        y if y != 0.0 => y,
        _ => page.url.fragment.clone().and_then(|f| page.fragment_scroll(&f)).unwrap_or(0.0),
    };
    let scroll_y = if opts.full_page { 0.0 } else { wanted.clamp(0.0, max_scroll) };
    session.engine.set_page_scroll(&mut page, 0.0, scroll_y);
    session.engine.present(&mut page);
    session.engine.render_scaled(&page, &mut canvas, 0.0, scroll_y, scale);
    Ok(Capture { rgba: canvas.to_rgba8(), width: px_w, height: px_h, title: page.title.clone() })
}

pub const TEXT_VIEWPORT: Viewport = Viewport { width: 1280.0, height: 800.0 };

/// Load a page for text-oriented commands (images disabled).
pub fn load_text_page(session: &mut Session, url: &str) -> Result<Page, String> {
    session.engine.loader.load_images = false;
    if url.trim_start().starts_with('<') {
        // Inline HTML (handy for tests and quick experiments).
        let base = Url::parse("about:blank").ok_or("bad base")?;
        let mut page = session.engine.load_html(url, base, TEXT_VIEWPORT);
        let _ = crate::scripting::settle(&session.engine, &mut page, session.wait_ms);
        session.flush_console(&mut page);
        return Ok(page);
    }
    session.engine.loader.load_fonts = false;
    let parsed = Url::parse(url).ok_or_else(|| format!("invalid URL: {url}"))?;
    session.load_request(&Request::get(parsed).from_client(Initiator::Browser), TEXT_VIEWPORT)
}

/// Minimal option parser: returns the positional arguments and a list of
/// (flag, value) pairs. Flags listed in `takes_value` consume the next arg.
pub fn parse_args<'a>(args: &'a [String], takes_value: &[&str]) -> Result<(Vec<&'a str>, Vec<(&'a str, &'a str)>), String> {
    let mut positional = Vec::new();
    let mut flags = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if let Some(stripped) = a.strip_prefix("--") {
            if let Some((k, v)) = stripped.split_once('=') {
                flags.push((k, v));
            } else if takes_value.contains(&stripped) {
                i += 1;
                let v = args.get(i).ok_or_else(|| format!("--{stripped} needs a value"))?;
                flags.push((stripped, v.as_str()));
            } else {
                flags.push((stripped, ""));
            }
        } else if a == "-o" {
            i += 1;
            let v = args.get(i).ok_or_else(|| "-o needs a value".to_string())?;
            flags.push(("output", v.as_str()));
        } else if a.starts_with('-') && a.len() > 1 {
            return Err(format!("unknown option `{a}`"));
        } else {
            positional.push(a);
        }
        i += 1;
    }
    Ok((positional, flags))
}

fn flag<'a>(flags: &[(&'a str, &'a str)], name: &str) -> Option<&'a str> {
    flags.iter().find(|(k, _)| *k == name).map(|(_, v)| *v)
}

fn has_flag(flags: &[(&str, &str)], name: &str) -> bool {
    flags.iter().any(|(k, _)| *k == name)
}

fn parse_num<T: std::str::FromStr>(flags: &[(&str, &str)], name: &str, default: T) -> Result<T, String> {
    match flag(flags, name) {
        None => Ok(default),
        Some(v) => v.parse().map_err(|_| format!("invalid value for --{name}: {v}")),
    }
}

fn url_arg<'a>(positional: &[&'a str], cmd: &str) -> Result<&'a str, String> {
    positional.first().copied().ok_or_else(|| format!("usage: rabbithole {cmd} <URL> [options]"))
}

/// `rabbithole screenshot <URL> [-o out.png] [--width W] [--height H] [--scale S] [--full] [--scroll Y] [--no-images]`
pub fn screenshot(args: &[String]) -> Result<(), String> {
    let (positional, flags) = parse_args(args, &["output", "width", "height", "scroll", "scale", "wait"])?;
    let url = url_arg(&positional, "screenshot")?;
    let js = JsOptions::from_flags(&flags, 1000)?;
    let opts = CaptureOptions {
        width: parse_num(&flags, "width", 1280u32)?,
        height: parse_num(&flags, "height", 800u32)?,
        scale: parse_num(&flags, "scale", 1.0f32)?,
        full_page: has_flag(&flags, "full"),
        scroll_y: parse_num(&flags, "scroll", 0.0f32)?,
        images: !has_flag(&flags, "no-images"),
    };
    let output = flag(&flags, "output").unwrap_or("screenshot.png");
    let mut session = Session::new(true).with_js(js);
    let cap = capture(&mut session, url, &opts)?;
    image::save_buffer(output, &cap.rgba, cap.width, cap.height, image::ExtendedColorType::Rgba8).map_err(|e| format!("could not write {output}: {e}"))?;
    eprintln!("{} ({}x{}) -> {output}", cap.title, cap.width, cap.height);
    Ok(())
}

/// `rabbithole diff <URL-A> <URL-B | image.png> [--out diff.png] [--width W] [--height H] [--tolerance T] [--max-percent P]`
///
/// Renders both pages (or the page and a PNG) and compares them pixel by
/// pixel; prints the mismatch count/percentage and the changed regions.
/// Fails when the mismatch exceeds `--max-percent` (default 0).
pub fn diff(args: &[String]) -> Result<(), String> {
    use rabbithole_engine::diff::{diff_frames_image, DiffOptions, Frame};
    let (positional, flags) = parse_args(args, &["out", "output", "width", "height", "tolerance", "max-percent", "wait", "scale"])?;
    let (Some(a), Some(b)) = (positional.first().copied(), positional.get(1).copied()) else {
        return Err("usage: rabbithole diff <URL-A> <URL-B | image.png> [--out diff.png] [--width W] [--height H] [--tolerance T] [--max-percent P]".into());
    };
    let js = JsOptions::from_flags(&flags, 0)?;
    let opts = CaptureOptions {
        width: parse_num(&flags, "width", 800u32)?,
        height: parse_num(&flags, "height", 600u32)?,
        scale: parse_num(&flags, "scale", 1.0f32)?,
        ..CaptureOptions::default()
    };
    let tolerance: u8 = parse_num(&flags, "tolerance", 0u8)?;
    let max_percent: f64 = parse_num(&flags, "max-percent", 0.0f64)?;
    let mut session = Session::new(true).with_js(js);
    let mut frame_of = |src: &str| -> Result<Frame, String> {
        let path = std::path::Path::new(src);
        let is_image = matches!(path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(), Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp"));
        if is_image && path.exists() {
            return Frame::load_png(path);
        }
        let url = to_url(src);
        let cap = capture(&mut session, &url, &opts)?;
        Ok(Frame { rgba: cap.rgba, width: cap.width, height: cap.height })
    };
    let fa = frame_of(a)?;
    let fb = frame_of(b)?;
    let (result, image) = diff_frames_image(&fa, &fb, &DiffOptions { tolerance, ..DiffOptions::default() });
    if let Some(out) = flag(&flags, "out").or_else(|| flag(&flags, "output")) {
        image.save_png(std::path::Path::new(out))?;
    }
    println!(
        "{} of {} pixels differ ({:.4}%), max channel delta {}, {}x{}",
        result.mismatched,
        result.total,
        result.percent(),
        result.max_delta,
        result.width,
        result.height
    );
    for r in &result.regions {
        println!("  region x={} y={} w={} h={} ({} px)", r.x, r.y, r.w, r.h, r.pixels);
    }
    if result.percent() > max_percent {
        return Err(format!("images differ by {:.4}% (allowed {max_percent}%)", result.percent()));
    }
    Ok(())
}

/// A command line page argument as a URL: absolute URLs as is, existing
/// local paths as `file://` URLs.
fn to_url(src: &str) -> String {
    if src.contains("://") || src.starts_with("about:") || src.starts_with("data:") {
        return src.to_string();
    }
    let (path, frag) = match src.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (src, None),
    };
    match std::fs::canonicalize(path) {
        Ok(abs) => {
            let mut u = format!("file://{}", abs.to_string_lossy().replace('\\', "/"));
            if let Some(f) = frag {
                u.push('#');
                u.push_str(f);
            }
            u
        }
        Err(_) => src.to_string(),
    }
}

/// `rabbithole text <URL>`
pub fn text(args: &[String]) -> Result<(), String> {
    let (positional, flags) = parse_args(args, &["wait"])?;
    let url = url_arg(&positional, "text")?;
    let mut session = Session::new(false).with_js(JsOptions::from_flags(&flags, 1000)?);
    let page = load_text_page(&mut session, url)?;
    emit(&page.text());
    Ok(())
}

/// `rabbithole reader <URL> [--dark] [-o FILE]`: the reader view as HTML
/// (the page `about:reader` shows), to stdout or a file.
pub fn reader(args: &[String]) -> Result<(), String> {
    use crate::gui::reader_page;
    let (positional, flags) = parse_args(args, &["wait", "output"])?;
    let url = url_arg(&positional, "reader")?;
    let mut session = Session::new(false).with_js(JsOptions::from_flags(&flags, 1000)?);
    let page = load_text_page(&mut session, url)?;
    crate::gui::pages::set_dark(has_flag(&flags, "dark"));
    let html = match rabbithole_engine::reader::extract(&page.doc, &page.base_url) {
        Some(a) => reader_page::article_html(&a, &page.url),
        None => reader_page::unavailable_html(&page.url),
    };
    match flag(&flags, "output") {
        Some(path) => std::fs::write(path, html).map_err(|e| format!("could not write {path}: {e}")),
        None => {
            emit(&html);
            Ok(())
        }
    }
}

/// `rabbithole links <URL>`
pub fn links(args: &[String]) -> Result<(), String> {
    let (positional, flags) = parse_args(args, &["wait"])?;
    let url = url_arg(&positional, "links")?;
    let mut session = Session::new(false).with_js(JsOptions::from_flags(&flags, 1000)?);
    let page = load_text_page(&mut session, url)?;
    for link in page.links() {
        let text = link.text.split_whitespace().collect::<Vec<_>>().join(" ");
        emit(&format!("{text}\t{}", link.href));
    }
    Ok(())
}

/// `rabbithole dump <URL> [--dom] [--layout]` (both when neither is given)
pub fn dump(args: &[String]) -> Result<(), String> {
    let (positional, flags) = parse_args(args, &["wait"])?;
    let url = url_arg(&positional, "dump")?;
    let js = JsOptions::from_flags(&flags, 1000)?;
    let want_dom = has_flag(&flags, "dom");
    let want_layout = has_flag(&flags, "layout");
    let (want_dom, want_layout) = if !want_dom && !want_layout { (true, true) } else { (want_dom, want_layout) };
    let mut session = Session::new(false).with_js(js);
    let page = load_text_page(&mut session, url)?;
    if want_dom {
        emit(&format!("=== DOM: {} ===", page.url));
        emit(&page.dom_dump());
    }
    if want_layout {
        emit(&format!("=== Layout ({}x{}) ===", page.content_width(), page.content_height()));
        emit(&page.layout_dump());
    }
    Ok(())
}

/// `rabbithole js <URL> <EXPRESSION> [--wait ms]`: evaluate JavaScript in
/// the loaded page (after its own scripts ran) and print the result.
pub fn js(args: &[String]) -> Result<(), String> {
    let (positional, flags) = parse_args(args, &["wait"])?;
    let (url, expr) = match positional.as_slice() {
        [u, rest @ ..] if !rest.is_empty() => (*u, rest.join(" ")),
        _ => return Err("usage: rabbithole js <URL> <EXPRESSION> [--wait ms] [--verbose]".into()),
    };
    let mut js = JsOptions::from_flags(&flags, 1000)?;
    js.enabled = true;
    let mut session = Session::new(false).with_js(js);
    let mut page = load_text_page(&mut session, url)?;
    let result = session.engine.eval_in_page(&mut page, &expr);
    let _ = crate::scripting::settle(&session.engine, &mut page, 0);
    session.flush_console(&mut page);
    emit(&result);
    Ok(())
}

/// `rabbithole click <URL> <X> <Y> [--scroll Y] [--width W] [--height H]
/// [--hit-only] [--wait ms]`: hit-test the viewport point like the GUI does
/// (same layout as `screenshot`), print what is under it, then click there
/// (full pointer event sequence + default action) and report the result.
pub fn click(args: &[String]) -> Result<(), String> {
    let (positional, flags) = parse_args(args, &["width", "height", "scroll", "wait"])?;
    let (url, x, y) = match positional.as_slice() {
        [u, x, y] => (*u, x.parse::<f32>().map_err(|_| format!("bad x `{x}`"))?, y.parse::<f32>().map_err(|_| format!("bad y `{y}`"))?),
        _ => return Err("usage: rabbithole click <URL> <X> <Y> [--scroll Y] [--width W] [--height H] [--hit-only]".into()),
    };
    let js = JsOptions::from_flags(&flags, 1000)?;
    let viewport = Viewport { width: parse_num(&flags, "width", 1280u32)? as f32, height: parse_num(&flags, "height", 800u32)? as f32 };
    let mut session = Session::new(true).with_js(js);
    let mut page = if url.trim_start().starts_with('<') {
        let base = Url::parse("about:blank").ok_or("bad base")?;
        session.engine.load_html(url, base, viewport)
    } else {
        let parsed = Url::parse(url).ok_or_else(|| format!("invalid URL: {url}"))?;
        session.load_request(&Request::get(parsed).from_client(Initiator::Browser), viewport)?
    };
    let scroll = parse_num(&flags, "scroll", 0.0f32)?.clamp(0.0, (page.content_height() - viewport.height).max(0.0));
    session.engine.set_page_scroll(&mut page, 0.0, scroll);
    let hits = page.nodes_at_viewport(x, y);
    if hits.is_empty() {
        emit(&format!("nothing at ({x}, {y})"));
        return Ok(());
    }
    let mut lines = vec![format!("at ({x}, {y}) scroll {scroll}: topmost first")];
    for n in &hits {
        lines.push(format!("  {}", crate::scripting::describe_node(&page.doc, *n)));
    }
    let top = hits[0];
    let mut path = Vec::new();
    let mut cur = Some(top);
    while let Some(c) = cur {
        if page.doc.element(c).is_some() {
            path.push(crate::scripting::describe_node(&page.doc, c));
        }
        cur = page.doc.parent(c);
    }
    path.reverse();
    lines.push(format!("path: {}", path.join(" > ")));
    if let Some(link) = page.link_of(top) {
        lines.push(format!("link: {link}"));
    }
    lines.push(format!("cursor: {}", page.cursor_at(x, y + scroll)));
    if !has_flag(&flags, "hit-only") {
        let (clicked, request) = crate::scripting::click_at(&session.engine, &mut page, x, y);
        lines.push(format!("clicked: {}", clicked.map(|n| crate::scripting::describe_node(&page.doc, n)).unwrap_or_else(|| "-".into())));
        match request {
            Some(req) => lines.push(format!("navigates: {} {}", req.method, req.url)),
            None => {
                let nav = crate::scripting::settle(&session.engine, &mut page, session.wait_ms);
                match nav {
                    Some(n) => lines.push(format!("navigates (script): {}", n.request.url)),
                    None => lines.push("no navigation".into()),
                }
            }
        }
        session.flush_console(&mut page);
    }
    emit(&lines.join("\n"));
    Ok(())
}

/// `rabbithole consent <URL> [--accept] [--shot PREFIX] [--timeout S]
/// [--width W] [--height H] [--wait ms]`: run the automatic cookie-dialog
/// handling of the browser on a page and report what was detected and
/// clicked.
pub fn consent(args: &[String]) -> Result<(), String> {
    use rabbithole_engine::consent::{self, Choice, ConsentDriver, ConsentStep};
    let (positional, flags) = parse_args(args, &["width", "height", "wait", "shot", "timeout"])?;
    let url = url_arg(&positional, "consent")?;
    let choice = if has_flag(&flags, "accept") { Choice::Accept } else { Choice::Reject };
    let js = JsOptions::from_flags(&flags, 3000)?;
    let viewport = Viewport { width: parse_num(&flags, "width", 1280u32)? as f32, height: parse_num(&flags, "height", 800u32)? as f32 };
    let timeout = Duration::from_secs(parse_num(&flags, "timeout", 25u64)?);
    let shot = flag(&flags, "shot").map(|s| s.to_string());
    let mut session = Session::new(shot.is_some()).with_js(js);
    let parsed = Url::parse(url).ok_or_else(|| format!("invalid URL: {url}"))?;
    let t0 = Instant::now();
    let mut page = session.load_request(&Request::get(parsed).from_client(Initiator::Browser), viewport)?;
    let save = |session: &Session, page: &mut Page, name: &str| {
        if let Some(prefix) = &shot {
            session.engine.present(page);
            let mut canvas = rabbithole_engine::gfx::Canvas::new(viewport.width as u32, viewport.height as u32);
            session.engine.render(page, &mut canvas, 0.0, 0.0);
            let path = format!("{prefix}-{name}.png");
            let _ = image::save_buffer(&path, &canvas.to_rgba8(), canvas.width, canvas.height, image::ExtendedColorType::Rgba8);
            eprintln!("  saved {path}");
        }
    };
    let mut lines = vec![format!("{} — loaded {} in {:.1}s", page.title.trim(), page.url, t0.elapsed().as_secs_f32())];
    let mut driver = ConsentDriver::new(choice, Instant::now());
    let deadline = Instant::now() + timeout;
    let mut described = false;
    let mut shot_before = false;
    loop {
        if Instant::now() >= deadline {
            lines.push("timeout".into());
            break;
        }
        // Timers, frame loads, script work.
        if let Some(nav) = crate::scripting::settle(&session.engine, &mut page, 150) {
            lines.push(format!("page navigated by itself to {}", nav.request.url));
            break;
        }
        if !described {
            session.engine.restyle(&mut page);
            if let Some(d) = consent::detect(&page) {
                described = true;
                lines.push(format!(
                    "dialog: {}{} root <{}{}>",
                    d.vendor.unwrap_or("generic"),
                    if d.frames.is_empty() { String::new() } else { format!(" (in iframe, depth {})", d.frames.len()) },
                    consent::frame_page(&page, &d.frames).and_then(|p| p.doc.tag(d.root)).unwrap_or("?"),
                    consent::frame_page(&page, &d.frames).and_then(|p| p.doc.attr(d.root, "id")).map(|i| format!(" id={i}")).unwrap_or_default()
                ));
                for b in &d.buttons {
                    lines.push(format!("  button {:?}: {:?}", b.kind, b.name));
                }
                if !shot_before {
                    save(&session, &mut page, "before");
                    shot_before = true;
                }
            }
        }
        match driver.step(&session.engine, &mut page, Instant::now()) {
            ConsentStep::Idle => {
                if driver.finished() {
                    lines.push("no consent dialog found".into());
                    break;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            ConsentStep::Clicked { action, outcome } => {
                lines.push(format!("clicked at {:.1}s", t0.elapsed().as_secs_f32()));
                if let Some(req) = crate::scripting::click_request(&session.engine, &mut page, action, outcome.navigation) {
                    if let Some(r) = driver.navigated() {
                        lines.push(format!("result: {:?} via {:?} (steps {:?}) -> navigates to {} {}", r.outcome, r.button, r.steps, req.method, req.url));
                    } else {
                        lines.push(format!("navigates to {} {}", req.method, req.url));
                    }
                    match session.load_top_level(&req, viewport) {
                        Ok(Loaded::Page(p)) => {
                            page = session.engine.build_page(p, viewport);
                            let _ = crate::scripting::settle(&session.engine, &mut page, session.wait_ms);
                            lines.push(format!("now at {} — {}", page.url, page.title.trim()));
                            session.engine.restyle(&mut page);
                            lines.push(format!("dialog after: {}", if consent::detect(&page).is_some() { "still shown" } else { "none" }));
                        }
                        Ok(_) => {}
                        Err(e) => lines.push(format!("navigation failed: {e}")),
                    }
                    break;
                }
            }
            ConsentStep::Finished(r) => {
                lines.push(format!("result: {:?} — button {:?}, steps {:?}, vendor {:?}, in iframe: {}", r.outcome, r.button, r.steps, r.vendor, r.in_frame));
                break;
            }
        }
    }
    save(&session, &mut page, "after");
    session.save();
    emit(&lines.join("\n"));
    Ok(())
}

/// `rabbithole cookies <URL>`: the stored cookies that would be sent.
pub fn cookies(args: &[String]) -> Result<(), String> {
    let (positional, _flags) = parse_args(args, &[])?;
    let url = url_arg(&positional, "cookies")?;
    let parsed = Url::parse(url).ok_or_else(|| format!("invalid URL: {url}"))?;
    let profile = Profile::locate();
    let jar = profile.load_cookies();
    let guard = jar.lock().map_err(|_| "cookie jar poisoned".to_string())?;
    let lines = cookie_lines(&guard, &parsed);
    if lines.is_empty() {
        emit("(no cookies)");
    }
    for l in lines {
        emit(&l);
    }
    Ok(())
}

/// Cookies of a jar that apply to `url`, one `name=value  (domain path flags)` per line.
pub fn cookie_lines(jar: &CookieJar, url: &Url) -> Vec<String> {
    let host = url.host.to_ascii_lowercase();
    jar.cookies()
        .iter()
        .filter(|c| !c.is_expired() && (host == c.domain || host.ends_with(&format!(".{}", c.domain))))
        .map(|c| {
            let mut flags = Vec::new();
            if c.secure {
                flags.push("Secure");
            }
            if c.http_only {
                flags.push("HttpOnly");
            }
            let exp = c.expires.map(|e| format!("expires={e}")).unwrap_or_else(|| "session".into());
            format!("{}={}\t{} {} {} {}", c.name, c.value, c.domain, c.path, exp, flags.join(","))
        })
        .collect()
}

/// Write a line to stdout; a closed pipe (`| head`) ends the process
/// quietly instead of panicking.
fn emit(text: &str) {
    use std::io::Write;
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    if out.write_all(text.as_bytes()).and_then(|_| out.write_all(b"\n")).and_then(|_| out.flush()).is_err() {
        std::process::exit(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn parses_flags_and_positionals() {
        let args = s(&["https://x", "-o", "a.png", "--width", "640", "--full", "--scroll=10", "--scale", "2"]);
        let (pos, flags) = parse_args(&args, &["output", "width", "height", "scroll", "scale"]).unwrap();
        assert_eq!(pos, vec!["https://x"]);
        assert_eq!(flag(&flags, "output"), Some("a.png"));
        assert_eq!(parse_num(&flags, "width", 0u32).unwrap(), 640);
        assert_eq!(parse_num(&flags, "scroll", 0.0f32).unwrap(), 10.0);
        assert_eq!(parse_num(&flags, "scale", 1.0f32).unwrap(), 2.0);
        assert!(has_flag(&flags, "full"));
        assert!(!has_flag(&flags, "no-images"));
    }

    #[test]
    fn rejects_bad_values() {
        let args = s(&["u", "--width", "abc"]);
        let (_, flags) = parse_args(&args, &["width"]).unwrap();
        assert!(parse_num(&flags, "width", 1u32).is_err());
        assert!(parse_args(&s(&["--width"]), &["width"]).is_err());
        assert!(parse_args(&s(&["-x"]), &[]).is_err());
    }

    #[test]
    fn cookie_listing() {
        let url = Url::parse("https://www.example.com/a").unwrap();
        let mut jar = CookieJar::new();
        jar.store(rabbithole_engine::net::Cookie::parse("a=1; Domain=example.com; Path=/; Secure", &url).unwrap());
        jar.store(rabbithole_engine::net::Cookie::parse("b=2", &Url::parse("https://other.org/").unwrap()).unwrap());
        let lines = cookie_lines(&jar, &url);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("a=1\texample.com / session Secure"));
    }
}

/// `rabbithole agent [options] [-c CMD]... [--script FILE] [--replay FILE]`:
/// the agent tools from a shell. Without `-c`/`--script`/`--replay`, a REPL
/// reads one command per line from stdin (`open URL`, `click @e3`,
/// `type @e5 "text" submit=true`, `fill @f1 values={...}`, `tool {json}`).
pub fn agent(args: &[String]) -> Result<(), String> {
    let (opts, rest) = crate::mcp::parse_options(args)?;
    let mut commands: Vec<String> = Vec::new();
    let mut script: Option<String> = None;
    let mut replay: Option<String> = None;
    let mut no_robots = false;
    let mut out_png = String::from("screenshot.png");
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "-c" | "--command" => {
                i += 1;
                commands.push(rest.get(i).cloned().ok_or("-c needs a command")?);
            }
            "--script" => {
                i += 1;
                script = Some(rest.get(i).cloned().ok_or("--script needs a file")?);
            }
            "--replay" => {
                i += 1;
                replay = Some(rest.get(i).cloned().ok_or("--replay needs a file")?);
            }
            "-o" | "--output" => {
                i += 1;
                out_png = rest.get(i).cloned().ok_or("-o needs a file")?;
            }
            "--no-robots" => no_robots = true,
            other => return Err(format!("unknown agent option `{other}` (try --help)")),
        }
        i += 1;
    }
    let mut agent = rabbithole_agent::Agent::new(opts.cfg.clone());
    if no_robots {
        agent.set_robots(false);
    }
    if opts.live {
        let l = rabbithole_agent::live::Live::start(0)?;
        eprintln!("live view: {}", l.url);
        agent.live = Some(l);
    }
    if let Some(file) = replay {
        return replay_test(&mut agent, &file);
    }
    let run_line = |agent: &mut rabbithole_agent::Agent, line: &str| -> bool {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return true;
        }
        if matches!(line, "quit" | "exit") {
            return false;
        }
        if line == "help" {
            emit(&format!("tools: {}\nsyntax: <tool> [positional] [key=value ...] | <tool> {{json}}", agent.cfg.tools.names().join(", ")));
            return true;
        }
        match rabbithole_agent::parse_line(line) {
            Ok((tool, mut args)) => {
                let path = args.get("path").and_then(|v| v.as_str()).map(|s| s.to_string()).filter(|_| tool == "screenshot");
                if tool == "screenshot" {
                    if let Some(o) = args.as_object_mut() {
                        o.remove("path");
                    }
                }
                match rabbithole_agent::call(agent, &tool, &args) {
                    Ok(out) => {
                        if let Some(png) = out.png {
                            let p = path.unwrap_or_else(|| out_png.clone());
                            match std::fs::write(&p, png) {
                                Ok(()) => emit(&format!("(PNG written to {p})")),
                                Err(e) => emit(&format!("could not write {p}: {e}")),
                            }
                        }
                        emit(&out.text);
                    }
                    Err(e) => emit(&format!("error: {e}")),
                }
            }
            Err(e) => emit(&format!("error: {e}")),
        }
        true
    };
    if let Some(file) = script {
        let text = std::fs::read_to_string(&file).map_err(|e| format!("cannot read {file}: {e}"))?;
        for l in text.lines() {
            if !run_line(&mut agent, l) {
                break;
            }
        }
        return Ok(());
    }
    if !commands.is_empty() {
        for c in &commands {
            if !run_line(&mut agent, c) {
                break;
            }
        }
        return Ok(());
    }
    use std::io::IsTerminal;
    let tty = std::io::stdin().is_terminal();
    if tty {
        eprintln!("rabbithole agent — tools: {} (help, quit)", agent.cfg.tools.names().join(", "));
    }
    let commands = crate::commands::Commands::read(std::io::stdin())?;
    loop {
        if tty {
            eprint!("> ");
        }
        let Some(line) = commands.next(|slice| agent.rest(slice)) else { break };
        let line = line.map_err(|e| e.to_string())?;
        if !run_line(&mut agent, &line) {
            break;
        }
    }
    Ok(())
}

/// Replay a JSON test exported with `debug log=json`, checking that each
/// step succeeds and lands on the expected URL.
fn replay_test(agent: &mut rabbithole_agent::Agent, file: &str) -> Result<(), String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("cannot read {file}: {e}"))?;
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("bad test file: {e}"))?;
    let steps = v.get("steps").and_then(|s| s.as_array()).ok_or("test file has no steps")?;
    let mut failures = 0;
    for (i, st) in steps.iter().enumerate() {
        let tool = st.get("tool").and_then(|t| t.as_str()).unwrap_or("");
        let args = st.get("args").cloned().unwrap_or_default();
        let expect = st.get("expect_url").and_then(|u| u.as_str()).unwrap_or("");
        match rabbithole_agent::call(agent, tool, &args) {
            Ok(_) => {
                let url = agent.active.and_then(|t| agent.tabs[t].page().map(|p| p.url.to_string())).unwrap_or_default();
                if !expect.is_empty() && url != expect {
                    failures += 1;
                    emit(&format!("step {}: {tool} → {url} (expected {expect})  FAIL", i + 1));
                } else {
                    emit(&format!("step {}: {tool} ok", i + 1));
                }
            }
            Err(e) => {
                failures += 1;
                emit(&format!("step {}: {tool} error: {}  FAIL", i + 1, e.lines().next().unwrap_or("")));
            }
        }
    }
    if failures > 0 {
        return Err(format!("{failures} of {} steps failed", steps.len()));
    }
    emit(&format!("all {} steps passed", steps.len()));
    Ok(())
}
