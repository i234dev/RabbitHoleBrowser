//! `rabbithole ui-session <SCRIPT-FILE> [--shots DIR]`: drive the real `App`
//! (tabs, omnibox navigation, process swaps, popups, the frame path) from a
//! script, without a window. A diagnostic tool like `ui-bench`, which only
//! drives one content handle and never goes through `App`.
//!
//! The `App` is built the way the GUI builds it (a real profile in a
//! temporary directory) with a sink that queues the content messages; the
//! driver hands them to `App::on_content` and paints the window into the
//! `App`'s own canvas at 60 Hz, which is what the event loop does.
//!
//! Script: one command per line, `#` starts a comment.
//!
//! ```text
//! open URL | newtab URL | back | forward | reload | close-tab | tab N
//! wait-load [SECONDS] | wait SECONDS
//! click X Y            (CSS viewport coordinates, real pointer events)
//! wheel X Y DX DY      (CSS viewport pixels, positive right/down, no wait)
//! click-text TEXT      (script click on the first link or button with that text; waits up to 20 seconds for it)
//! type TEXT | key NAME (Enter, Tab, Escape, ArrowDown, ...)
//! key-now NAME         (same key, no event loop turn before the next command)
//! eval JS | expect-eval JS EXPECTED | expect-tabs N
//! expect-url SUBSTRING     (wait up to 20 seconds for the address)
//! wait-eval JS EXPECTED    (poll a read-only expression for up to 20 seconds)
//! wait-tabs N              (wait up to 20 seconds for N open tabs)
//! expect-frames N [SECONDS] (N live, committed, painted frames in separate processes)
//! expect-process-key KEY   (skipped outside the site process model; a trailing * is a prefix)
//! wait-shown X Y RRGGBB [X Y RRGGBB ...]  (up to 20 seconds, until one picture of the window
//!                          has each colour at its point of the page; a press then goes by that picture)
//! shot NAME | tabs
//! phone                    (heed viewport metas; before the page is opened)
//! expect-list open|closed  (the list of a select)
//! page-shot NAME           (the page area alone, frames of other processes composed)
//! ```
//!
//! The summary at the end counts commands, renderer processes, swaps,
//! crashes and browser refusal / protocol diagnostics. The exit
//! status is non-zero when a command failed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
#[cfg(unix)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rabbithole_engine::Modifiers;

use super::content::{FromContent, Sink, ToContent};
use super::ipc::sites;
use super::{App, GuiOptions};
use crate::profile::PrivateProfile;

const FRAME: Duration = Duration::from_millis(16);
/// The answer to an `eval` whose page was replaced or closed before it ran.
const PAGE_GONE: &str = "the page went away before it answered";
/// Time a click, key or navigation gets to start a load before `wait-load`.
const SETTLE: Duration = Duration::from_millis(600);
/// How long `click-text` and `expect-url` wait for what they name.
const PATIENCE: Duration = Duration::from_secs(20);
/// The longest wait for the start page.
const START_PAGE: Duration = Duration::from_secs(20);

#[cfg(not(target_os = "android"))]
#[path = "session_pinch.rs"]
mod pinch;

type Msg = (u64, u64, FromContent);

fn wheel_input(arg: &str) -> Result<[f32; 4], &'static str> {
    let mut values = arg.split_whitespace();
    let mut out = [0.0; 4];
    for v in &mut out {
        *v = values.next().and_then(|s| s.parse::<f32>().ok()).filter(|x| x.is_finite()).ok_or("wheel needs finite X Y DX DY in CSS pixels")?;
    }
    if values.next().is_some() {
        return Err("wheel needs X Y DX DY");
    }
    Ok(out)
}

#[cfg(any(test, target_os = "linux", target_os = "macos", windows))]
fn frame_expectation(arg: &str) -> Result<(usize, Duration), &'static str> {
    let mut args = arg.split_whitespace();
    let count = args.next().and_then(|s| s.parse().ok()).ok_or("expect-frames needs a count")?;
    let seconds = args.next().unwrap_or("20").parse::<f64>().ok().filter(|s| (0.0..=600.0).contains(s))
        .ok_or("expect-frames timeout must be between 0 and 600 seconds")?;
    if args.next().is_some() {
        return Err("expect-frames needs a count and optional seconds");
    }
    Ok((count, Duration::from_secs_f64(seconds)))
}

type Shown = (f32, f32, [u8; 3]);

fn shown_points(arg: &str) -> Result<Vec<Shown>, &'static str> {
    const NEEDS: &str = "wait-shown needs X Y RRGGBB, once or more";
    let words: Vec<_> = arg.split_whitespace().collect();
    if words.is_empty() || words.len() % 3 != 0 { return Err(NEEDS); }
    words.chunks(3).map(|point| {
        let at = |s: &str| s.parse::<f32>().ok().filter(|v| v.is_finite());
        let colour = u32::from_str_radix(point[2], 16).ok().filter(|_| point[2].len() == 6).ok_or(NEEDS)?;
        let [_, r, g, b] = colour.to_be_bytes();
        Ok((at(point[0]).ok_or(NEEDS)?, at(point[1]).ok_or(NEEDS)?, [r, g, b]))
    }).collect()
}

/// Log lines about refused requests and protocol trouble (stderr is teed).
#[cfg(unix)]
static LOG_LINES: AtomicUsize = AtomicUsize::new(0);
#[cfg(unix)]
static LOG_SAMPLES: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[derive(Default)]
struct Stats {
    ok: usize,
    failed: usize,
    pids: BTreeSet<u32>,
    swaps: usize,
    crashes: usize,
    frames: usize,
    notes: Vec<String>,
    /// Largest resident size seen per renderer pid (KiB, from `tabs`).
    rss: BTreeMap<u32, u64>,
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut script = None;
    let mut shots = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--shots" => shots = Some(PathBuf::from(it.next().ok_or("--shots needs a directory")?)),
            s if !s.starts_with('-') => script = Some(s.to_string()),
            other => return Err(format!("unknown option `{other}`")),
        }
    }
    let script = script.ok_or("usage: rabbithole ui-session <SCRIPT-FILE> [--shots DIR]")?;
    let text = std::fs::read_to_string(&script).map_err(|e| format!("could not read {script}: {e}"))?;
    if let Some(dir) = &shots {
        std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    }
    #[cfg(unix)]
    tee_stderr();
    let mut session = Session::new(shots, true)?;
    session.run_script(&text);
    // Let the log thread catch up with the renderers' last lines.
    #[cfg(unix)]
    std::thread::sleep(Duration::from_millis(200));
    let failed = session.stats.failed;
    println!("{}", session.summary());
    session.finish();
    if failed > 0 {
        return Err(format!("{failed} command(s) failed"));
    }
    Ok(())
}

pub(crate) struct Session {
    pub(crate) app: App,
    rx: Receiver<Msg>,
    shots: Option<PathBuf>,
    owner: PrivateProfile,
    last_paint: Instant,
    /// The tab and epoch whose `EvalResult` the driver is waiting for.
    pending_eval: Option<(u64, u64)>,
    eval_result: Option<String>,
    /// Per tab: renderer pid, epoch and process key last seen.
    seen: HashMap<u64, (Option<u32>, u64, Option<String>)>,
    crashed: BTreeSet<u64>,
    stats: Stats,
}

impl Session {
    /// `real`: the binary's own run (loads the filter lists and tells the
    /// renderer host about the profile); tests leave both out.
    pub(crate) fn new(shots: Option<PathBuf>, real: bool) -> Result<Session, String> {
        let owner = PrivateProfile::new().map_err(|e| format!("session profile: {:?}", e.kind()))?;
        let profile = owner.profile();
        let dir = profile.dir.clone();
        if real {
            rabbithole_engine::net::blocker::configure_profile(&dir);
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            super::ipc::host::configure(Some(dir.clone()), Some(dir.clone()), false);
        }
        let (tx, rx) = channel::<Msg>();
        let tx = Mutex::new(tx);
        let sink: Sink = Arc::new(move |tab, epoch, msg| {
            if let Ok(tx) = tx.lock() {
                let _ = tx.send((tab, epoch, msg));
            }
        });
        let mut app = App::new(Vec::new(), GuiOptions { private: false, new_window: true, from_page: None }, profile, sink);
        app.lists_dir = dir;
        app.new_tab(None, false);
        let mut s = Session { app, rx, shots, owner, last_paint: Instant::now(), pending_eval: None, eval_result: None, seen: HashMap::new(), crashed: BTreeSet::new(), stats: Stats::default() };
        s.settle_start_page();
        Ok(s)
    }

    /// Let the start page finish. Without that, on a slow machine, its end
    /// would be taken for the end of the first page a command opens.
    fn settle_start_page(&mut self) {
        self.pump(Duration::from_millis(500));
        self.pump_until(START_PAGE, |s| !s.app.tab().is_some_and(|t| t.is_loading()));
    }

    /// Stop every tab (its renderer) and delete the profile.
    pub(crate) fn finish(self) {
        drop(self.app);
        #[cfg(windows)]
        super::ipc::host::shutdown_renderers();
        std::thread::sleep(Duration::from_millis(300));
        drop(self.owner);
    }

    // ------------------------------------------------------------ the loop

    /// One turn of the event loop: wait up to a frame for a message, hand
    /// over everything queued, paint at most every 16 ms.
    fn step(&mut self) {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        let _ = (self.app.check_embedded_loads(), self.app.expire_leaving());
        if let Ok(m) = self.rx.recv_timeout(FRAME) {
            self.on_message(m);
            while let Ok(m) = self.rx.try_recv() {
                self.on_message(m);
            }
        }
        if self.last_paint.elapsed() >= FRAME {
            self.last_paint = Instant::now();
            self.app.tick_scroll();
            self.app.sync_scroll_held();
            let _ = self.app.paint(1200, 800);
        }
        self.observe();
        if self.app.tabs.is_empty() {
            // The last tab closed on its own (a page closing its popup).
            self.app.new_tab(None, false);
        }
    }

    fn pump(&mut self, dur: Duration) {
        let end = Instant::now() + dur;
        while Instant::now() < end {
            self.step();
        }
    }

    /// Pump until `done` is true or `limit` passes; whether it became true.
    fn pump_until(&mut self, limit: Duration, mut done: impl FnMut(&mut Session) -> bool) -> bool {
        let end = Instant::now() + limit;
        loop {
            self.step();
            if done(self) {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
        }
    }

    fn on_message(&mut self, (tab, epoch, msg): Msg) {
        if let FromContent::EvalResult(r) = &msg {
            if self.pending_eval == Some((tab, epoch)) {
                self.eval_result = Some(r.clone());
                self.pending_eval = None;
                return;
            }
        }
        let current = self.app.tab_index(tab).and_then(|i| self.app.tabs[i].content.as_ref()).is_some_and(|c| c.epoch == epoch);
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        let current = current || (matches!(&msg, FromContent::Crashed(_)) && self.app.tabs.iter().any(|t| {
            t.embeds.live_frames().any(|(c, _)| c.tab_id == tab && c.epoch == epoch)
        }));
        match &msg {
            FromContent::Frame(_) if current => self.stats.frames += 1,
            FromContent::Crashed(why) if current => {
                self.stats.crashes += 1;
                self.stats.notes.push(format!("tab id {tab} crashed: {why}"));
                self.crashed.insert(tab);
            }
            _ => {}
        }
        self.app.on_content(None, tab, epoch, msg);
    }

    /// Note renderer processes and swaps (a new epoch for another key).
    fn observe(&mut self) {
        for t in &self.app.tabs {
            let Some(c) = t.content.as_ref() else { continue };
            let now = (c.renderer_pid(), c.epoch, c.site().map(str::to_string));
            if let Some(pid) = now.0 {
                self.stats.pids.insert(pid);
            }
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            self.stats.pids.extend(t.embeds.live_frames().filter_map(|(c, _)| c.renderer_pid()));
            match self.seen.get(&t.id) {
                Some(old) if old.1 != now.1 && old.2 != now.2 => self.stats.swaps += 1,
                _ => {}
            }
            self.seen.insert(t.id, now);
        }
    }

    // ------------------------------------------------------------ commands

    pub(crate) fn run_script(&mut self, text: &str) -> usize {
        let before = self.stats.failed;
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            match self.command(line) {
                Ok(note) => {
                    self.stats.ok += 1;
                    println!("[{}] ok   {line}{}", n + 1, if note.is_empty() { String::new() } else { format!("  -> {note}") });
                }
                Err(why) => {
                    self.stats.failed += 1;
                    println!("[{}] FAIL {line}  -> {why}", n + 1);
                }
            }
        }
        self.stats.failed - before
    }

    fn command(&mut self, line: &str) -> Result<String, String> {
        let (cmd, arg) = match line.split_once(char::is_whitespace) {
            Some((c, a)) => (c, a.trim()),
            None => (line, ""),
        };
        let need = |what: &str| if arg.is_empty() { Err(format!("{cmd} needs {what}")) } else { Ok(()) };
        match cmd {
            "open" => {
                need("a URL")?;
                self.app.url_field.set_text(arg);
                self.app.url_edited = true;
                self.app.submit_url_field();
                self.pump(SETTLE);
                Ok(String::new())
            }
            "newtab" => {
                need("a URL")?;
                let target = self.app.resolve_input(arg);
                self.app.new_tab(Some(&target), false);
                self.pump(SETTLE);
                Ok(String::new())
            }
            "back" | "forward" | "reload" => {
                match cmd {
                    "back" => self.app.go_history(-1),
                    "forward" => self.app.go_history(1),
                    _ => self.app.reload(false),
                }
                self.pump(SETTLE);
                Ok(String::new())
            }
            "close-tab" => {
                let i = self.app.active;
                self.app.close_tab_keep_app(i);
                self.pump(Duration::from_millis(300));
                Ok(String::new())
            }
            "duplicate-tab" => {
                self.app.duplicate_tab(self.app.active);
                self.pump(SETTLE);
                Ok(String::new())
            }
            "reopen-tab" => {
                self.app.reopen_closed_tab();
                self.pump(SETTLE);
                Ok(String::new())
            }
            "tab" => {
                let n: usize = arg.parse().map_err(|_| "tab needs an index".to_string())?;
                if n >= self.app.tabs.len() {
                    return Err(format!("no tab {n} ({} open)", self.app.tabs.len()));
                }
                self.app.activate_tab(n);
                self.pump(Duration::from_millis(300));
                Ok(String::new())
            }
            "wait" => {
                let s: f64 = arg.parse().map_err(|_| "wait needs seconds".to_string())?;
                self.pump(Duration::from_secs_f64(s.clamp(0.0, 600.0)));
                Ok(String::new())
            }
            "wait-load" => {
                let s: f64 = if arg.is_empty() { 30.0 } else { arg.parse().map_err(|_| "wait-load needs seconds".to_string())? };
                let mut quiet: Option<Instant> = None;
                let loaded = self.pump_until(Duration::from_secs_f64(s.clamp(0.0, 600.0)), |s| {
                    if s.app.tab().is_some_and(|t| t.is_loading()) {
                        quiet = None;
                        false
                    } else {
                        quiet.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(400)
                    }
                });
                if loaded {
                    Ok(String::new())
                } else {
                    Err(format!("still loading after {s} s"))
                }
            }
            "click" => {
                let mut it = arg.split_whitespace().map(|v| v.parse::<f32>());
                let (Some(Ok(x)), Some(Ok(y))) = (it.next(), it.next()) else { return Err("click needs X Y".into()) };
                let mods = Modifiers::default();
                self.app.send_active(ToContent::PointerMove { x, y, mods });
                self.app.send_active(ToContent::PointerDown { x, y, button: 0, mods, click_count: 1 });
                self.app.send_active(ToContent::PointerUp { x, y, button: 0, mods, inside: true });
                self.pump(SETTLE);
                Ok(String::new())
            }
            // The user pressed somewhere: the next script may open one tab.
            "press" => {
                self.app.tab().ok_or("no tab")?.presses.grant();
                Ok(String::new())
            }
            "wheel" => {
                let [x, y, dx, dy] = wheel_input(arg)?;
                let area = self.app.chrome().page_area();
                let scale = self.app.page_scale();
                let pos = winit::dpi::PhysicalPosition::new((area.x + x * scale) as f64, (area.y + y * scale) as f64);
                if self.app.to_css(pos).is_none() {
                    return Err("wheel position outside the page".into());
                }
                let (dx, dy) = (-dx * scale, -dy * scale);
                if !dx.is_finite() || !dy.is_finite() {
                    return Err("wheel delta too large".into());
                }
                self.app.cursor = pos;
                let delta = winit::dpi::PhysicalPosition::new(dx as f64, dy as f64);
                self.app.handle_wheel(winit::event::MouseScrollDelta::PixelDelta(delta));
                // A following shot can capture the browser's immediate scroll
                // before the renderer supplies its next frame.
                Ok(String::new())
            }
            // Heed the pages' viewport metas, as on a phone.
            "phone" => {
                self.app.viewport_meta = true;
                for i in 0..self.app.tabs.len() {
                    self.app.sync_view(i);
                }
                Ok(String::new())
            }
            // Is the list of a select on show, after another picture?
            "expect-list" => {
                let _ = self.app.paint(1200, 800);
                let shown = if self.app.dropdown.is_some() { "open" } else { "closed" };
                if shown == arg { Ok(String::new()) } else { Err(format!("the list is {shown}, expected {arg:?}")) }
            }
            // Two fingers around a point of the page area (CSS px).
            #[cfg(not(target_os = "android"))]
            "pinch" => self.pinch(arg),
            // Two taps at a point of the page area (CSS px).
            #[cfg(not(target_os = "android"))]
            "double-tap" => self.double_tap(arg),
            // One finger over the page.
            #[cfg(not(target_os = "android"))]
            "pan" => self.pan(arg),
            "click-text" => {
                need("the text")?;
                let js = format!(
                    "(function(t){{t=t.toLowerCase();var l=document.querySelectorAll('a,button,input[type=submit],input[type=button],[role=button],summary');\
                     for(var i=0;i<l.length;i++){{var e=l[i];var s=((e.innerText||e.textContent||e.value||'')+' '+(e.getAttribute('aria-label')||'')).toLowerCase();\
                     if(s.indexOf(t)>=0){{e.click();return 'clicked';}}}}return 'notfound';}})({})",
                    js_string(arg)
                );
                // A slow machine may not have the page yet.
                let deadline = Instant::now() + PATIENCE;
                loop {
                    if let Some(tab) = self.app.tab() { tab.presses.grant(); }
                    if self.eval(&js)?.contains("clicked") { break; }
                    if Instant::now() >= deadline {
                        return Err(format!("no link or button with the text {arg:?}"));
                    }
                    self.pump(FRAME);
                }
                self.pump(SETTLE);
                Ok(String::new())
            }
            "type" => {
                need("the text")?;
                self.app.handle_text_input(arg);
                self.pump(Duration::from_millis(200));
                Ok(String::new())
            }
            "key" | "key-now" => {
                need("a key name")?;
                #[cfg(any(target_os = "linux", target_os = "macos", windows))]
                {
                    use winit::keyboard::NamedKey;
                    if self.app.embedded_select_key(match arg {
                        "ArrowUp" => Some(NamedKey::ArrowUp),
                        "ArrowDown" => Some(NamedKey::ArrowDown),
                        "Enter" => Some(NamedKey::Enter),
                        "Space" => Some(NamedKey::Space),
                        "Escape" => Some(NamedKey::Escape),
                        _ => None,
                    }) {
                        if cmd == "key" { self.pump(SETTLE); }
                        return Ok(String::new());
                    }
                }
                if self.app.ui_focus == super::UiFocus::Url && arg == "Enter" {
                    self.app.submit_url_field();
                } else {
                    for pressed in [true, false] {
                        let code = if arg.chars().count() == 1 { format!("Key{}", arg.to_uppercase()) } else { arg.to_string() };
                        let text = (pressed && arg.chars().count() == 1).then(|| arg.to_string());
                        self.app.send_active(ToContent::Key(super::content::KeyInput { key: arg.to_string(), code, text, mods: Modifiers::default(), repeat: false, pressed, clipboard: None }));
                    }
                }
                if cmd == "key" { self.pump(SETTLE); }
                Ok(String::new())
            }
            "eval" => {
                need("JavaScript")?;
                self.eval(arg)
            }
            "expect-eval" | "wait-eval" => {
                let (js, expected) = arg.rsplit_once(char::is_whitespace).ok_or_else(|| format!("{cmd} needs JS and the expected text"))?;
                let deadline = Instant::now() + Duration::from_secs(20);
                loop {
                    let got = match self.eval(js.trim()) {
                        // The next page may be the one waited for.
                        Err(e) if e == PAGE_GONE && cmd == "wait-eval" && Instant::now() < deadline => {
                            self.pump(FRAME);
                            continue;
                        }
                        got => got?,
                    };
                    let plain = got.trim().trim_matches('"').trim_matches('\'');
                    if got.trim() == expected || plain == expected {
                        return Ok(got);
                    }
                    if cmd == "expect-eval" || Instant::now() >= deadline {
                        return Err(format!("expected {expected}, got {got}"));
                    }
                    self.pump(FRAME);
                }
            }
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            "expect-frames" => {
                let (count, limit) = frame_expectation(arg)?;
                self.expect_frames(count, limit)
            }
            "expect-url" => {
                need("a text")?;
                let url = |s: &Session| s.app.tab().and_then(|t| t.current_url.as_ref()).map(|u| u.to_string()).unwrap_or_default();
                let there = url(self).contains(arg) || self.pump_until(PATIENCE, |s| url(s).contains(arg));
                if there { Ok(url(self)) } else { Err(format!("url is {}", url(self))) }
            }
            "expect-tabs" | "wait-tabs" => {
                let n: usize = arg.parse().map_err(|_| format!("{cmd} needs a number"))?;
                if cmd == "wait-tabs" {
                    self.pump_until(Duration::from_secs(20), |s| s.app.tabs.len() == n);
                }
                if self.app.tabs.len() == n {
                    Ok(String::new())
                } else {
                    Err(format!("{} tabs open", self.app.tabs.len()))
                }
            }
            "expect-process-key" => {
                need("a key")?;
                if !sites::active() {
                    return Ok("skipped (thread mode)".into());
                }
                let key = self.app.tab().and_then(|t| t.content.as_ref()).and_then(|c| c.site()).unwrap_or("-").to_string();
                let want = arg.strip_suffix('*');
                if key == arg || want.is_some_and(|p| key.starts_with(p)) {
                    Ok(key)
                } else {
                    Err(format!("renderer key is {key}"))
                }
            }
            "wait-shown" => {
                let points = shown_points(arg)?;
                self.wait_shown(&points)
            }
            "shot" => {
                need("a name")?;
                self.shot(arg, false)
            }
            "page-shot" => {
                need("a name")?;
                self.shot(arg, true)
            }
            "tabs" => {
                self.print_tabs();
                Ok(String::new())
            }
            other => Err(format!("unknown command `{other}`")),
        }
    }

    /// Check the browser-owned tree. A pending handle counts as live, so a
    /// pending denial cannot satisfy zero, and a commit without pixels cannot
    /// satisfy a positive expectation. Same-site children may share a worker,
    /// but no embedded worker may belong to any open top-level tab.
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    fn expect_frames(&mut self, count: usize, limit: Duration) -> Result<String, String> {
        if !sites::active() {
            return Err("expect-frames requires site renderer processes".into());
        }
        let owner = self.app.tab().ok_or("no active tab")?.id;
        let mut observed = String::new();
        let ready = self.pump_until(limit, |s| {
            let Some(tab) = s.app.tab().filter(|t| t.id == owner) else { return false };
            let frames = tab.embeds.live_frames().collect::<Vec<_>>();
            let painted = frames.iter().filter(|(_, raster)| *raster).count();
            let pids = frames.iter().filter_map(|(c, _)| c.renderer_pid()).collect::<Vec<_>>();
            let top = s.active_pid();
            observed = format!("top={top:?} live={} painted={painted} pids={pids:?}", frames.len());
            if top.is_none() || tab.is_loading() || tab.frame.is_none() || frames.len() != count || painted != count || pids.len() != count {
                return false;
            }
            let mut tops = s.app.tabs.iter().filter_map(|t| t.content.as_ref()?.renderer_pid());
            !tops.any(|pid| pids.contains(&pid))
        });
        if !ready {
            return Err(format!("expected {count} isolated frames within {limit:?}, observed {observed}"));
        }
        let tab = self.app.tab().ok_or("no active tab")?;
        for (c, _) in tab.embeds.live_frames() {
            let layers = c.sandbox_layers().map(|l| l.join("+")).unwrap_or_default();
            println!("  isolated-frame pid={} site={} sandbox={}", c.renderer_pid().unwrap_or_default(), c.site().unwrap_or("-"), layers);
        }
        Ok(observed)
    }

    /// Evaluate script in the active tab and wait for the result.
    pub(crate) fn eval(&mut self, js: &str) -> Result<String, String> {
        let Some(tab) = self.app.tab() else { return Err("no tab".into()) };
        let Some(content) = tab.content.as_ref() else { return Err("tab has no content".into()) };
        let asked = (tab.id, content.epoch);
        self.pending_eval = Some(asked);
        self.eval_result = None;
        self.app.send_active(ToContent::Eval(js.to_string()));
        // A page that closed or went on to another process does not answer.
        let gone = |s: &Session| !s.app.tabs.iter().any(|t| t.content.as_ref().is_some_and(|c| (t.id, c.epoch) == asked));
        let got = self.pump_until(Duration::from_secs(20), |s| s.eval_result.is_some() || gone(&*s));
        self.pending_eval = None;
        match (got, self.eval_result.take()) {
            (true, Some(r)) => Ok(r.trim().to_string()),
            (true, None) => Err(PAGE_GONE.into()),
            _ => Err("no result within 20 s".into()),
        }
    }

    /// Nothing comes between the picture found here and the next command.
    fn wait_shown(&mut self, points: &[Shown]) -> Result<String, String> {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            self.step();
            let _ = self.app.paint(1200, 800);
            let (area, scale) = (self.app.chrome().page_area(), self.app.page_scale());
            let canvas = &self.app.canvas;
            let rgba = canvas.to_rgba8();
            let seen: Vec<Option<[u8; 3]>> = points.iter().map(|&(x, y, _)| {
                let (x, y) = ((area.x + x * scale) as usize, (area.y + y * scale) as usize);
                let at = (y * canvas.width as usize + x) * 4;
                (x < canvas.width as usize).then(|| rgba.get(at..at + 3).map(|p| [p[0], p[1], p[2]])).flatten()
            }).collect();
            let shown = seen.iter().zip(points).all(|(seen, (.., want))| seen.is_some_and(|p| p.iter().zip(want).all(|(a, b)| a.abs_diff(*b) <= 8)));
            if shown { return Ok(String::new()); }
            if Instant::now() >= end { return Err(format!("not shown in 20 s, at those points: {seen:02x?}")); }
        }
    }

    fn shot(&mut self, name: &str, page: bool) -> Result<String, String> {
        let dir = self.shots.clone().ok_or("shot needs --shots DIR")?;
        let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
        let _ = self.app.paint(1200, 800);
        let c = &self.app.canvas;
        let path = dir.join(format!("{name}.png"));
        let area = if page { self.app.chrome().page_area() } else { rabbithole_engine::gfx::Rect::new(0.0, 0.0, c.width as f32, c.height as f32) };
        let (x, y) = ((area.x.max(0.0) as u32).min(c.width), (area.y.max(0.0) as u32).min(c.height));
        let (w, h) = ((area.w as u32).min(c.width - x), (area.h as u32).min(c.height - y));
        let all = c.to_rgba8();
        let rgba: Vec<u8> = (y..y + h).flat_map(|row| all[((row * c.width + x) * 4) as usize..((row * c.width + x + w) * 4) as usize].iter().copied()).collect();
        image::save_buffer(&path, &rgba, w, h, image::ExtendedColorType::Rgba8).map_err(|e| format!("could not write {}: {e}", path.display()))?;
        Ok(path.display().to_string())
    }

    /// The renderer pid of the active tab (None in thread mode).
    pub(crate) fn active_pid(&self) -> Option<u32> {
        self.app.tab().and_then(|t| t.content.as_ref()).and_then(|c| c.renderer_pid())
    }

    pub(crate) fn active_key(&self) -> Option<String> {
        self.app.tab().and_then(|t| t.content.as_ref()).and_then(|c| c.site()).map(str::to_string)
    }

    fn print_tabs(&mut self) {
        let mut lines = Vec::new();
        for (i, t) in self.app.tabs.iter().enumerate() {
            let c = t.content.as_ref();
            let pid = c.and_then(|c| c.renderer_pid());
            let layers = match c.and_then(|c| c.sandbox_layers()) {
                Some(l) if l.is_empty() => "none".to_string(),
                Some(l) => l.join("+"),
                None => "-".to_string(),
            };
            let rss = pid.and_then(rss_kb);
            if let (Some(pid), Some(kb)) = (pid, rss) {
                let e = self.stats.rss.entry(pid).or_insert(0);
                *e = (*e).max(kb);
            }
            lines.push(format!(
                "  tab {i}{}: url={} title={:?} pid={} site={} sandbox={} rss={} crashed={}{}",
                if i == self.app.active { "*" } else { "" },
                t.current_url.as_ref().map(|u| u.to_string()).unwrap_or_else(|| "-".into()),
                t.title,
                pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into()),
                c.and_then(|c| c.site()).unwrap_or("-"),
                layers,
                rss.map(|k| format!("{:.0} MB", k as f64 / 1024.0)).unwrap_or_else(|| "-".into()),
                self.crashed.contains(&t.id),
                if t.is_loading() { " loading" } else { "" },
            ));
        }
        for l in lines {
            println!("{l}");
        }
    }

    pub(crate) fn summary(&self) -> String {
        let s = &self.stats;
        let mut out = String::new();
        out += "---- ui-session summary ----\n";
        out += &format!("commands: {} ok, {} failed\n", s.ok, s.failed);
        out += &format!("mode: renderer processes: {}\n", super::ipc::mode_description());
        out += &format!("renderer processes started: {} {:?}\n", s.pids.len(), s.pids);
        out += &format!("process swaps: {}\n", s.swaps);
        out += &format!("crashes: {}\n", s.crashes);
        out += &format!("frames received (current epochs): {}\n", s.frames);
        #[cfg(windows)]
        {
            let (refusals, rejected) = super::ipc::host::session_diagnostics();
            out += &format!("browser refusal log lines: {refusals}\nrejected renderer messages: {rejected}\n");
        }
        #[cfg(unix)]
        {
            out += &format!("refusal / protocol log lines: {}\n", LOG_LINES.load(Ordering::SeqCst));
            if let Ok(samples) = LOG_SAMPLES.lock() {
                for l in samples.iter() {
                    out += &format!("  log: {l}\n");
                }
            }
        }
        for n in &s.notes {
            out += &format!("  note: {n}\n");
        }
        if !s.rss.is_empty() {
            let list: Vec<String> = s.rss.iter().map(|(p, k)| format!("{p}={:.0} MB", *k as f64 / 1024.0)).collect();
            out += &format!("renderer RSS (largest seen in `tabs`): {}\n", list.join(", "));
        }
        out
    }
}

/// A JavaScript string literal for `text`.
fn js_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Current working set in KiB. As with RSS this includes shared pages.
#[cfg(windows)]
pub(super) fn rss_kb(pid: u32) -> Option<u64> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    // SAFETY: this is an optional sample of a process we launched. The handle
    // remains alive until the call completes and the output has the given size.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() { return None; }
        let process = OwnedHandle::from_raw_handle(handle);
        let mut counters = PROCESS_MEMORY_COUNTERS::default();
        let size = std::mem::size_of_val(&counters) as u32;
        counters.cb = size;
        (K32GetProcessMemoryInfo(process.as_raw_handle(), &mut counters, size) != 0)
            .then_some(counters.WorkingSetSize as u64 / 1024)
    }
}

/// Resident set size of a process in KiB (`ps`, macOS and Linux).
#[cfg(not(windows))]
pub(super) fn rss_kb(pid: u32) -> Option<u64> {
    let out = std::process::Command::new("ps").args(["-o", "rss=", "-p", &pid.to_string()]).output().ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// Copy stderr (ours and the renderers', which inherit it) through a pipe
/// so the summary can count refusal and protocol lines. Best effort: on any
/// failure stderr is left alone.
#[cfg(unix)]
fn tee_stderr() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::fd::FromRawFd;
    let mut fds = [0i32; 2];
    // SAFETY: plain descriptor calls on descriptors this function owns; the
    // two files made from raw descriptors take over their ownership.
    unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return;
        }
        let orig = libc::dup(2);
        if orig < 0 || libc::dup2(fds[1], 2) < 0 {
            return;
        }
        libc::close(fds[1]);
        libc::fcntl(fds[0], libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(orig, libc::F_SETFD, libc::FD_CLOEXEC);
        let reader = std::fs::File::from_raw_fd(fds[0]);
        let mut out = std::fs::File::from_raw_fd(orig);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(reader);
            let mut line = Vec::new();
            while reader.read_until(b'\n', &mut line).map(|n| n > 0).unwrap_or(false) {
                let _ = out.write_all(&line);
                let text = String::from_utf8_lossy(&line);
                if ["refused", "violation", "bad message", "dropped a message", "unexpected message"].iter().any(|k| text.contains(k)) {
                    LOG_LINES.fetch_add(1, Ordering::SeqCst);
                    if let Ok(mut s) = LOG_SAMPLES.lock() {
                        if s.len() < 20 {
                            s.push(text.trim_end().chars().take(240).collect());
                        }
                    }
                }
                line.clear();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{frame_expectation, js_string, wheel_input};

    #[test]
    fn only_the_acknowledged_load_can_finish_or_replace_the_page() {
        use crate::gui::content::{ContentHandle, FromContent, ToContent};
        use rabbithole_engine::net::{Request, Url};

        let mut s = super::Session::new(None, false).unwrap();
        let tab = s.app.tab_mut().unwrap();
        let (id, epoch) = (tab.id, tab.content.as_ref().unwrap().epoch + 1);
        let (handle, _inbox) = ContentHandle::detached(id, epoch, None);
        let old = Url::parse("https://example.test/old").unwrap();
        let next = Url::parse("https://example.test/next").unwrap();
        for url in [&old, &next] {
            handle.send(ToContent::Navigate { request: Request::get(url.clone()), push_history: true });
        }
        let started = std::time::Instant::now();
        tab.content = Some(handle);
        tab.loading = Some(next.clone());
        tab.load_started = Some(started);
        let current = tab.current_url.clone();
        let history = tab.history.clone();
        let send = |s: &mut super::Session, msg| s.on_message((id, epoch, msg));
        let end = |load| FromContent::Loading { load, phase: None };

        send(&mut s, FromContent::LoadSeen(2)); // cannot skip the first order
        send(&mut s, end(2));
        assert_eq!(s.app.tab().unwrap().loading.as_ref(), Some(&next));
        send(&mut s, FromContent::LoadSeen(1));
        send(&mut s, end(1)); // the next order is already on its way
        assert_eq!(s.app.tab().unwrap().loading.as_ref(), Some(&next));
        send(&mut s, FromContent::LoadSeen(2));
        send(&mut s, FromContent::Loading { load: 2, phase: Some("Loading scripts") });
        for load in [1, 3, u32::MAX] {
            send(&mut s, FromContent::LoadSeen(load));
            send(&mut s, end(load));
            send(&mut s, FromContent::NoDocument { load });
            send(&mut s, FromContent::Committed {
                load, url: old.clone(), title: "late".into(), push_history: true, source: Default::default(), opaque: false,
            });
            let tab = s.app.tab().unwrap();
            assert_eq!(tab.loading.as_ref(), Some(&next));
            assert_eq!(tab.load_phase, Some("Loading scripts"));
            assert_eq!(tab.load_started, Some(started));
            assert_eq!(tab.current_url, current);
            assert_eq!(tab.history, history);
        }
        send(&mut s, end(2));
        assert!(!s.app.tab().unwrap().is_loading());
        s.finish();
    }

    #[test]
    fn a_session_waits_for_a_slow_start_page() {
        use crate::gui::content::FromContent;
        let mut s = super::Session::new(None, false).unwrap();
        let sink = s.app.sink.clone();
        let tab = s.app.tab_mut().unwrap();
        // As if the page's thread had not come to it yet.
        tab.loading = tab.current_url.clone();
        assert!(tab.is_loading());
        let (id, epoch) = (tab.id, tab.content.as_ref().unwrap().epoch);
        let load = tab.content.as_ref().unwrap().seen_load();
        let page = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            sink(id, epoch, FromContent::Loading { load, phase: None });
        });
        s.settle_start_page();
        assert!(!s.app.tab().unwrap().is_loading());
        page.join().unwrap();
        s.finish();
    }

    #[test]
    fn frame_expectations_require_a_count_and_a_bounded_timeout() {
        assert_eq!(frame_expectation("0"), Ok((0, std::time::Duration::from_secs(20))));
        assert_eq!(frame_expectation("2 0.25"), Ok((2, std::time::Duration::from_millis(250))));
        for bad in ["", "-1", "1.5", "1 inf", "1 NaN", "1 -2", "1 601", "1 2 3"] {
            assert!(frame_expectation(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn shown_points_come_in_threes_with_a_whole_colour() {
        assert_eq!(super::shown_points("40 80.5 cc8811 1 2 0000ff"), Ok(vec![(40.0, 80.5, [0xcc, 0x88, 0x11]), (1.0, 2.0, [0, 0, 0xff])]));
        for bad in ["", "40 80", "40 80 cc88", "40 80 cc8811 1", "NaN 1 cc8811", "1 1 zz8811"] {
            assert!(super::shown_points(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn wheel_requires_four_finite_coordinates_and_deltas() {
        assert_eq!(wheel_input("40 80 0 -12.5"), Ok([40.0, 80.0, 0.0, -12.5]));
        for bad in ["40 80 1", "40 80 1 2 3", "0 0 NaN 5", "0 0 1 inf", "0 0 0 1e50"] {
            assert!(wheel_input(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn js_strings_are_escaped() {
        assert_eq!(js_string("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod process_tests {
    use super::*;
    use crate::gui::ipc::host::tests::TestHost;
    use crate::gui::ipc::host::ProcessModel;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicBool;

    /// Requests the test server saw: (method, path, body).
    type Log = Arc<Mutex<Vec<(String, String, String)>>>;

    /// A small HTTP server on 127.0.0.1: the same pages answer on the hosts
    /// `127.0.0.1` and `localhost`, which are two sites.
    struct Server {
        port: u16,
        log: Log,
        stop: Arc<AtomicBool>,
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
        }
    }

    impl Server {
        fn start() -> Server {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let log: Log = Arc::default();
            let stop = Arc::new(AtomicBool::new(false));
            let (l, st) = (log.clone(), stop.clone());
            std::thread::spawn(move || {
                while !st.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((conn, _)) => {
                            let l = l.clone();
                            std::thread::spawn(move || serve(conn, port, l));
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(10)),
                    }
                }
            });
            Server { port, log, stop }
        }

        fn count(&self, method: &str, path: &str) -> usize {
            self.log.lock().unwrap().iter().filter(|(m, p, _)| m == method && p == path).count()
        }
    }

    fn serve(mut conn: std::net::TcpStream, port: u16, log: Log) {
        let _ = conn.set_nonblocking(false);
        let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let head_end = loop {
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
            match conn.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
        let mut first = head.lines().next().unwrap_or("").split(' ');
        let (method, path) = (first.next().unwrap_or("").to_string(), first.next().unwrap_or("").to_string());
        let len = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())).unwrap_or(0);
        while buf.len() < head_end + len {
            match conn.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
        let body = String::from_utf8_lossy(&buf[head_end..]).to_string();
        log.lock().unwrap().push((method.clone(), path.clone(), body.clone()));
        let page = |title: &str, inner: &str| format!("<!doctype html><html><head><title>{title}</title></head><body>{inner}</body></html>");
        let ok = |html: String| format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}", html.len());
        let reply = match path.as_str() {
            "/a" => ok(page(
                "A",
                &format!(
                    "<a id=l href=\"http://localhost:{port}/b\">to b</a>\
                     <form method=post action=\"http://localhost:{port}/post307\"><input name=x value=1><input type=submit value=send></form>\
                     <script>window.got='';window.addEventListener('message',function(e){{window.got=e.data}});</script>"
                ),
            )),
            "/b" => ok(page("B", "<p>page b</p>")),
            path if path.starts_with("/opaque-") => opaque_frame_reply(path, &head, port),
            "/post307" => format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{port}/landing\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
            "/landing" => ok(page("Landing", &format!("method={method} body={body}"))),
            "/popup" => ok(page("Popup", "<script>window.opener.postMessage('hi','*');</script>popup")),
            _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
        };
        let _ = conn.write_all(reply.as_bytes());
    }

    /// Two frames return to the parent's site. One crosses a second site
    /// on the way. Only the parent has a cookie and an ordinary origin.
    fn opaque_frame_reply(path: &str, head: &str, port: u16) -> String {
        let header = |name: &str| head.lines().find_map(|line| {
            let (field, value) = line.split_once(':')?;
            field.eq_ignore_ascii_case(name).then(|| value.trim())
        });
        let page = |headers: &str, html: &str| format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{html}", html.len());
        let hop = |host, next| format!(
            "HTTP/1.1 302 Found\r\nLocation: http://{host}:{port}/{next}\r\nSet-Cookie: hop=1; Path=/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        if path != "/opaque-parent" && (header("cookie").is_some() || header("authorization").is_some()) {
            return page("", "<body>unexpected credentials");
        }
        match path {
            "/opaque-parent" => page("Set-Cookie: parent=kept; Path=/\r\n", r#"<!doctype html>
                <title>waiting</title><script>
                var replies = [], bad = 0;
                addEventListener('message', e => {
                    const i = e.source === frames[0] ? 0 : e.source === frames[1] ? 1 : -1;
                    if (e.origin !== 'null' || i < 0) { bad++; return }
                    if (e.data === 'ready') {
                        e.source.postMessage('wrong', location.origin);
                        e.source.postMessage('wrong', '/');
                        e.source.postMessage('ping', '*');
                    } else if (e.data === 'pong') {
                        replies.push(i);
                        document.title = 'received-' + replies.length;
                    } else { bad++ }
                });
                </script><body>
                <iframe sandbox="allow-scripts" src="/opaque-child"></iframe>
                <iframe sandbox="allow-scripts" src="/opaque-away"></iframe>"#),
            "/opaque-nest-parent" => page("", r#"<!doctype html><title>waiting</title><script>
                addEventListener('message', e => { document.title = e.data; });
                </script><body><iframe sandbox="allow-scripts" src="/opaque-nest"></iframe>"#),
            "/opaque-nest" => page("", r#"<!doctype html><body><iframe src="/opaque-child"></iframe>
                <script>onload = () => parent.postMessage('nested', '*');</script>"#),
            // Two sandboxed frames change twenty times without waiting for
            // each other: a new address, then a new element.
            "/opaque-swap" => page("", r#"<!doctype html><title>waiting</title><body><script>
                var boxes = [0, 1].map(() => document.body.appendChild(document.createElement('div'))), round = 0, loads = 0;
                function put(box, n) {
                    const f = document.createElement('iframe');
                    f.sandbox = 'allow-scripts';
                    f.src = '/opaque-still?' + n;
                    if (n >= 20) f.onload = () => { if (++loads === 2) document.title = 'changed'; };
                    box.replaceChildren(f);
                }
                boxes.forEach(box => put(box, 0));
                function change() {
                    round++;
                    for (const box of boxes) {
                        if (round % 2) box.firstChild.src = '/opaque-still?' + round;
                        else put(box, round);
                    }
                    if (round < 20) setTimeout(change, 60);
                }
                onload = () => setTimeout(change, 200);
                </script>"#),
            "/opaque-quiet" => page("", r#"<!doctype html><title>quiet</title><body><iframe sandbox="allow-scripts" src="/opaque-still?a"></iframe>
                <iframe sandbox="allow-scripts" src="/opaque-still?b"></iframe>"#),
            "/opaque-one" => page("", r#"<!doctype html><title>one</title><body><iframe sandbox="allow-scripts" src="/opaque-still?c"></iframe>"#),
            "/opaque-plain" => page("", &r#"<!doctype html><title>plain</title><body><iframe src="http://localhost:PORT/opaque-still?d"></iframe>"#.replace("PORT", &port.to_string())),
            path if path.starts_with("/opaque-still?") => page("", "<!doctype html><body>still"),
            // Three sandboxed frames for two places, then one with a site.
            "/opaque-ads" => page("", &r#"<!doctype html><title>waiting</title><script>
                var heard = [];
                addEventListener('message', e => { heard.push(e.data); });
                onload = () => { document.title = 'loaded'; };
                </script><body><iframe sandbox="allow-scripts" src="/opaque-ad?1"></iframe>
                <iframe sandbox="allow-scripts" src="/opaque-ad?2"></iframe>
                <iframe sandbox="allow-scripts" src="/opaque-ad?3"></iframe>
                <iframe src="http://localhost:PORT/opaque-sign-in"></iframe>"#.replace("PORT", &port.to_string())),
            path if path.starts_with("/opaque-ad?") => page("", "<!doctype html><body>ad<script>parent.postMessage('ad', '*');</script>"),
            "/opaque-sign-in" => page("", "<!doctype html><body>sign in<script>parent.postMessage('sign-in', '*');</script>"),
            "/opaque-away" => hop("localhost", "opaque-back"),
            "/opaque-back" => hop("127.0.0.1", "opaque-child"),
            "/opaque-child" | "/opaque-next" => page("Set-Cookie: frame=1; Path=/\r\n", r#"<!doctype html><body>child
                <script>
                function denied(f) {
                    try { f(); return false } catch (e) { return e.name === 'SecurityError' }
                }
                addEventListener('message', async e => {
                    if (e.source !== parent || e.origin !== location.origin) return;
                    if (e.data === 'next') { location.href = '/opaque-next'; return }
                    if (e.data !== 'ping') { parent.postMessage('unexpected', '*'); return }
                    const result = await fetch('/opaque-data', {credentials:'include'});
                    parent.postMessage(await result.text(), e.origin);
                });
                if (self.origin === 'null' && denied(() => document.cookie) &&
                    denied(() => localStorage) && denied(() => sessionStorage) && denied(() => indexedDB.open('sample')))
                    parent.postMessage('ready', '*');
                </script>"#),
            "/opaque-data" if header("origin") == Some("null") => {
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nAccess-Control-Allow-Origin: null\r\nSet-Cookie: response=1; Path=/\r\nContent-Length: 4\r\nConnection: close\r\n\r\npong".into()
            }
            _ => page("", "<body>unexpected request"),
        }
    }

    /// The frames of a sandboxed frame stay empty, and it does not wait for them.
    #[test]
    fn an_opaque_frame_has_no_frames_and_loads_without_them() {
        let _host = TestHost::new(ProcessModel::Site, 8);
        let server = Server::start();
        let mut s = Session::new(None, false).unwrap();
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{}/opaque-nest-parent\nwait-load 20", server.port)), 0);
        assert!(s.pump_until(Duration::from_secs(20), |s| s.app.tab().unwrap().title == "nested"));
        assert_eq!(server.count("GET", "/opaque-child"), 0);
        s.finish();
    }

    /// Sandboxed frames take half of the places: the next one stays empty, the
    /// page still ends its load and a frame with a site opens.
    #[test]
    fn sandboxed_frames_leave_room_for_a_sign_in_frame() {
        let _host = TestHost::new(ProcessModel::Site, 4);
        let server = Server::start();
        let mut s = Session::new(None, false).unwrap();
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{}/opaque-ads\nwait-load 20", server.port)), 0);
        assert!(s.pump_until(Duration::from_secs(20), |s| s.app.tab().unwrap().title == "loaded"));
        s.expect_frames(3, Duration::from_secs(20)).unwrap();
        // (A frame may show before the page has its message.)
        s.pump_until(Duration::from_secs(20), |s| s.eval("heard.length > 2").unwrap() == "true");
        assert_eq!(s.eval("heard.slice().sort().join()").unwrap(), "'ad,ad,sign-in'");
        s.finish();
    }

    /// Frames that change with every place taken wait for the processes that
    /// leave, and the thread that draws the window never sleeps for them.
    #[test]
    fn sandboxed_frames_that_keep_changing_do_not_hold_the_window() {
        let host = TestHost::new(ProcessModel::Site, 4);
        // (A quick machine has them gone before anybody asks for the place.)
        host.frames_leave_in(Duration::from_millis(40));
        let server = Server::start();
        let mut s = Session::new(None, false).unwrap();
        let sleeps = || sites::SLEEPS.with(std::cell::Cell::get);
        let waits = || crate::gui::embedded::WAITS.with(std::cell::Cell::get);
        let before = (sleeps(), waits());
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{}/opaque-swap", server.port)), 0);
        let mut longest = Duration::ZERO;
        assert!(s.pump_until(Duration::from_secs(60), |s| {
            // What the timer does at each turn of the loop, starts included.
            let at = Instant::now();
            s.app.check_embedded_loads();
            longest = longest.max(at.elapsed());
            s.app.tab().unwrap().title == "changed"
        }));
        println!("longest turn {longest:?}, waits {}", waits() - before.1);
        assert_eq!(sleeps(), before.0);
        assert!(waits() > before.1, "the places were never full");
        s.expect_frames(2, Duration::from_secs(20)).unwrap();
        assert_eq!(s.app.tab().unwrap().embeds.waiting_frames(), 0);
        assert_eq!(s.stats.crashes, 0);
        s.finish();
    }

    /// The processes of the page before are still leaving when the frames of
    /// the next load ask for a place: with every place taken, also by other
    /// tabs, the same two open each time.
    #[test]
    fn a_reload_opens_as_many_sandboxed_frames_as_the_first_load() {
        let _host = TestHost::new(ProcessModel::Site, 4);
        let server = Server::start();
        let p = server.port;
        let mut s = Session::new(None, false).unwrap();
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{p}/opaque-ads\nwait-load 20\nwait-eval document.title loaded")), 0);
        let ads = "wait-eval heard.filter(x=>x==='ad').length 2";
        for round in 0..10 {
            assert_eq!(s.run_script(&format!("{ads}\nreload\nwait-load 20\nwait-eval document.readyState complete\n{ads}")), 0, "round {round}");
        }
        // Two other tabs with a frame each, and a page with two sandboxed ones.
        let plain = format!("http://127.0.0.1:{p}/opaque-plain");
        assert_eq!(s.run_script(&format!("open {plain}\nwait-load 20\nexpect-frames 1 20\nnewtab {plain}\nwait-load 20\nexpect-frames 1 20\n\
newtab http://127.0.0.1:{p}/opaque-quiet\nwait-load 20\nexpect-frames 2 20")), 0);
        for round in 0..10 {
            assert_eq!(s.run_script("reload\nwait-load 20\nexpect-frames 2 20"), 0, "round {round}, other tabs open");
        }
        assert_eq!(s.stats.crashes, 0);
        s.finish();
    }

    /// Only a tab behind with sandboxed frames gives places to one in front,
    /// it gives those alone, and nobody loses the page.
    #[test]
    fn sandboxed_frames_behind_give_their_places_and_no_page_is_discarded() {
        let _host = TestHost::new(ProcessModel::Site, 4);
        let server = Server::start();
        let p = server.port;
        let mut s = Session::new(None, false).unwrap();
        s.app.evict_on_full = true;
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{p}/opaque-plain\nwait-load 20\nexpect-frames 1 20\n\
newtab http://127.0.0.1:{p}/opaque-quiet\nwait-load 20\nexpect-frames 2 20")), 0);
        let live = |s: &Session| s.app.tabs.iter().map(|t| t.embeds.live_frames().count()).collect::<Vec<_>>();
        assert_eq!(live(&s), [1, 2]);
        // (A young frame is never released.)
        s.pump(Duration::from_millis(5500));
        let sleeps = sites::SLEEPS.with(std::cell::Cell::get);
        assert_eq!(s.run_script(&format!("newtab http://127.0.0.1:{p}/opaque-one\nwait-load 20\nexpect-frames 1 20")), 0);
        assert_eq!(live(&s), [1, 0, 1]);
        assert!(s.app.tabs.iter().all(|t| !t.discarded));
        assert_eq!(sites::SLEEPS.with(std::cell::Cell::get), sleeps);
        // They come back with their tab, as far as there are places.
        assert_eq!(s.run_script("tab 1\nexpect-frames 1 20"), 0);
        s.finish();
    }

    /// Tabs behind with the user's text keep their page. Their frames give
    /// their places to the page in front: those only pressed first, those
    /// written in last, those that sound never. A refused frame opens by
    /// itself when a place comes free.
    #[test]
    fn used_frames_behind_do_not_block_a_frame_in_front_for_ever() {
        let _host = TestHost::new(ProcessModel::Site, 3);
        let server = Server::start();
        let open = format!("newtab http://127.0.0.1:{}/opaque-plain\nwait-load 20", server.port);
        let mut s = Session::new(None, false).unwrap();
        s.app.evict_on_full = true;
        let frames = |s: &Session| s.app.tabs.iter().map(|t| t.embeds.live_frames().count()).collect::<Vec<_>>();
        // The page holds text; the frame was pressed, and perhaps more.
        let used = |s: &mut Session, typed, audible| {
            let tab = s.app.tabs.last_mut().unwrap();
            tab.state.typed = true;
            tab.embeds.used_for_test(typed, audible);
        };
        assert_eq!(s.run_script(&format!("{}\nexpect-frames 1 20", open.replacen("newtab", "open", 1))), 0);
        used(&mut s, true, false);
        for audible in [false, true] {
            assert_eq!(s.run_script(&format!("{open}\nexpect-frames 1 20")), 0);
            used(&mut s, false, audible);
        }
        // (A young frame is never released.)
        s.pump(Duration::from_millis(5500));
        assert_eq!(s.run_script(&format!("{open}\nexpect-frames 1 20")), 0);
        assert_eq!(frames(&s), [1, 0, 1, 1], "the pressed one, not the oldest");
        used(&mut s, false, true);
        assert_eq!(s.run_script(&format!("{open}\nexpect-frames 1 20")), 0);
        assert_eq!(frames(&s), [0, 0, 1, 1, 1], "the written one");
        used(&mut s, false, true);
        assert_eq!(s.run_script(&open), 0);
        s.pump(Duration::from_millis(1500));
        assert_eq!(frames(&s), [0, 0, 1, 1, 1, 0]);
        assert!(s.app.tabs.iter().all(|t| !t.discarded));
        s.app.close_tab_keep_app(2);
        assert!(s.pump_until(Duration::from_secs(20), |s| { s.app.check_embedded_loads(); frames(s) == [0, 0, 1, 1, 1] }), "{:?}", frames(&s));
        assert_eq!(s.stats.crashes, 0);
        s.finish();
    }

    #[test]
    fn opaque_frames_use_distinct_processes_across_redirects_and_self_navigation() {
        // With four places the two frames fill theirs: each hop waits.
        for places in [8, 4] { opaque_frames_use_distinct_processes(places); }
    }

    fn opaque_frames_use_distinct_processes(places: usize) {
        let _host = TestHost::new(ProcessModel::Site, places);
        let server = Server::start();
        let mut s = Session::new(None, false).unwrap();
        let url = format!("http://127.0.0.1:{}/opaque-parent", server.port);
        assert_eq!(s.run_script(&format!("open {url}\nwait-load 20\nexpect-frames 2 20")), 0);
        let processes = |s: &Session| {
            let handles = s.app.tab().unwrap().embeds.live_frames().collect::<Vec<_>>();
            assert_eq!(handles.len(), 2);
            let mut ids = std::collections::HashSet::new();
            for (handle, painted) in handles {
                assert!(painted);
                assert!(!handle.process_hosts("http://127.0.0.1"));
                assert_ne!(handle.renderer_pid(), s.active_pid());
                assert!(ids.insert(handle.renderer_pid().unwrap()));
            }
            ids
        };
        assert!(s.pump_until(Duration::from_secs(20), |s| s.app.tab().unwrap().title == "received-2"));
        let original = processes(&s);
        assert_eq!(s.eval("bad===0 && replies.slice().sort().join()==='0,1' && document.querySelector('iframe').contentDocument===null").unwrap(), "true");
        assert_eq!(server.count("GET", "/opaque-child"), 2);
        for path in ["/opaque-away", "/opaque-back"] { assert_eq!(server.count("GET", path), 1); }
        s.eval("frames[0].postMessage('next','*')").unwrap();
        assert!(s.pump_until(Duration::from_secs(20), |s| s.app.tab().unwrap().title == "received-3"));
        s.expect_frames(2, Duration::from_secs(20)).unwrap();
        assert_eq!(original.intersection(&processes(&s)).count(), 1);
        assert_eq!(server.count("GET", "/opaque-next"), 1);
        assert_eq!(server.count("GET", "/opaque-data"), 3);
        assert_eq!(s.eval("bad===0 && replies[2]===0 && document.cookie==='parent=kept'").unwrap(), "true");
        s.finish();
    }

    #[test]
    fn the_load_repeated_in_the_right_process_keeps_who_asked() {
        let _host = TestHost::new(ProcessModel::Site, 4);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let log = log.clone();
                std::thread::spawn(move || {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                        head.push(byte[0]);
                    }
                    let head = String::from_utf8_lossy(&head).into_owned();
                    let cookie = head.lines().find_map(|l| l.split_once(':').filter(|(n, _)| n.eq_ignore_ascii_case("cookie")).map(|(_, v)| v.trim().to_string())).unwrap_or_default();
                    let path = head.split_whitespace().nth(1).unwrap_or_default().to_string();
                    log.lock().unwrap().push((path, cookie));
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nSet-Cookie: s=1; SameSite=Strict\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
                });
            }
        });
        let mut s = Session::new(None, false).unwrap();
        assert_eq!(s.run_script(&format!("open http://localhost:{port}/set\nwait-load 20\nopen http://127.0.0.1:{port}/a\nwait-load 20")), 0);
        let idx = s.app.active;
        let typed = crate::profile::EntrySource::default();
        let url = rabbithole_engine::net::Url::parse_absolute(&format!("http://localhost:{port}/typed")).unwrap();
        assert!(s.app.commit_needs_swap(idx, &url, true, &typed));
        assert!(s.pump_until(Duration::from_secs(20), |_| seen.lock().unwrap().iter().any(|r| r.0 == "/typed")));
        let cookie = seen.lock().unwrap().iter().find(|r| r.0 == "/typed").unwrap().1.clone();
        assert_eq!(cookie, "s=1");
    }

    /// Frames of another site, in a process of their own, that have no
    /// background: the page shows through them.
    mod clear_frames {
        use super::*;

        const PAGE: u32 = 0xff_ee00;
        const WHITE: u32 = 0xff_ffff;

        /// Pages of one server on two sites. `/held` waits for the sender.
        fn serve() -> (u16, std::sync::mpsc::Sender<()>) {
            let (release, held) = std::sync::mpsc::channel::<()>();
            let held = Arc::new(Mutex::new(held));
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let held = held.clone();
                    std::thread::spawn(move || {
                        let mut head = Vec::new();
                        let mut byte = [0u8; 1];
                        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 { head.push(byte[0]); }
                        let path = String::from_utf8_lossy(&head).split_whitespace().nth(1).unwrap_or_default().to_string();
                        // The box at the left is blue, the rest is nothing.
                        let frame = |style: &str| format!("<!doctype html><title>frame</title><style>{style}</style><body style='margin:0'><div style='width:50px;height:100px;background:#00f'></div>");
                        let page = |frames: &str| format!("<!doctype html><title>owner</title><style>body{{margin:0;background:#fe0;height:3000px}}iframe{{position:absolute;left:0;width:100px;height:100px;border:0}}</style><div style='position:absolute;left:0;top:700px;width:300px;height:2000px;background:#0a0'></div>{frames}");
                        let at = |top: u32, path: &str, style: &str| format!("<iframe style='top:{top}px;{style}' src='http://localhost:{port}{path}'></iframe>");
                        let body = match path.as_str() {
                            "/clear" => frame(""),
                            "/solid" => frame("html{background:#fff}"),
                            "/dark" => frame(":root{color-scheme:dark}"),
                            "/held" => { let _ = held.lock().unwrap().recv(); frame("") }
                            "/outer" => format!("<!doctype html><body style='margin:0'><iframe style='position:absolute;left:0;top:0;width:100px;height:100px;border:0' src='http://127.0.0.1:{port}/clear'></iframe>"),
                            "/one" => page(&at(0, "/held", "")),
                            // Half red over white, once: also beside the frames, and under one that is itself half there.
                            "/tinted" => format!("<!doctype html><style>html{{background:rgba(255,0,0,.5)}}body{{margin:0;height:3000px}}iframe{{position:absolute;left:0;width:100px;height:100px;border:0}}</style>{}{}", at(0, "/clear", ""), at(110, "/solid", "opacity:.5")),
                            "/inside" => format!("<!doctype html><body style='margin:0'>{}", at(0, "/clear", "position:absolute;left:0;width:100px;height:100px;border:0")),
                            // One that sticks, one in a frame of the page's own site, one under a bar.
                            "/more" => page(&format!("<div style='position:sticky;top:20px;height:100px;width:100px;z-index:1'>{}</div><iframe style='top:300px' src='/inside'></iframe>{}<div style='position:absolute;left:60px;top:450px;width:40px;height:100px;background:rgba(0,0,0,.5)'></div>",
                                at(0, "/clear", ""), at(450, "/clear", ""))),
                            _ => page(&(at(0, "/clear", "") + &at(110, "/solid", "") + &at(220, "/dark", "") + &at(330, "/dark", "color-scheme:dark") + &at(440, "/outer", "")
                                + &at(550, "/clear", "position:fixed"))),
                        };
                        let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                    });
                }
            });
            (port, release)
        }

        /// What the window shows at (x, y) of the page area.
        fn pixel(s: &mut Session, x: u32, y: u32) -> u32 {
            let _ = s.app.paint(1200, 800);
            let area = s.app.chrome().page_area();
            let c = &s.app.canvas;
            c.data[((area.y as u32 + y) * c.width + area.x as u32 + x) as usize] & 0xff_ffff
        }

        /// How the documents are spread over processes; without renderer
        /// processes all of them are in one.
        type Model = Option<ProcessModel>;

        #[test]
        fn the_page_shows_through_frames_of_another_site() { shows_through(Some(ProcessModel::Site)); }
        #[test]
        fn the_page_shows_through_frames_with_a_process_per_tab() { shows_through(Some(ProcessModel::PerTab)); }
        #[test]
        fn the_page_shows_through_frames_in_one_process() { shows_through(None); }

        fn shows_through(model: Model) {
            let apart = matches!(model, Some(ProcessModel::Site));
            let _host = model.map(|model| TestHost::new(model, 12));
            let (port, _release) = serve();
            let mut s = Session::new(None, false).unwrap();
            assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/all\nwait-load 20{}", if apart { "\nexpect-frames 7 30" } else { "" })), 0);
            for (top, want) in [(0, PAGE), (110, WHITE), (220, 0x12_1212), (330, PAGE), (440, PAGE), (550, PAGE)] {
                assert!(s.pump_until(Duration::from_secs(10), |s| pixel(s, 25, top + 50) == 0xff && pixel(s, 75, top + 50) == want),
                    "frame at {top}: {:06x} {:06x} for {want:06x}", pixel(&mut s, 25, top + 50), pixel(&mut s, 75, top + 50));
            }
            // The page moves under the fixed one.
            assert_eq!(s.run_script("eval scrollTo(0, 400)\nwait 1"), 0);
            assert!(s.pump_until(Duration::from_secs(10), |s| pixel(s, 25, 600) == 0xff && pixel(s, 75, 600) == 0x00_aa00), "scrolled: {:06x}", pixel(&mut s, 75, 600));
            s.finish();
        }

        fn near(a: u32, b: u32) -> bool { [16, 8, 0].iter().all(|s| ((a >> s) & 255).abs_diff((b >> s) & 255) <= 3) }

        #[track_caller]
        fn settles(s: &mut Session, at: (u32, u32), want: u32) {
            assert!(s.pump_until(Duration::from_secs(10), |s| near(pixel(s, at.0, at.1), want)), "({}, {}): {:06x} for {want:06x}", at.0, at.1, pixel(s, at.0, at.1));
        }

        #[test]
        fn a_translucent_page_is_painted_once_under_its_frames() {
            let _host = TestHost::new(ProcessModel::Site, 12);
            let (port, _release) = serve();
            let mut s = Session::new(None, false).unwrap();
            assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/tinted\nwait-load 20\nexpect-frames 2 30")), 0);
            for (at, want) in [((300, 50), 0xff_7f7f), ((25, 50), 0xff), ((75, 50), 0xff_7f7f), ((25, 160), 0x7f_3fbf), ((75, 160), 0xff_bfbf)] { settles(&mut s, at, want); }
            s.finish();
        }

        #[test]
        fn the_page_shows_through_a_sticky_a_nested_and_a_covered_frame() {
            let _host = TestHost::new(ProcessModel::Site, 12);
            let (port, _release) = serve();
            let mut s = Session::new(None, false).unwrap();
            assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/more\nwait-load 20\nexpect-frames 3 30")), 0);
            for (at, want) in [((25, 50), 0xff), ((75, 50), PAGE), ((25, 350), 0xff), ((75, 350), PAGE), ((25, 500), 0xff), ((75, 500), 0x7f_7700)] { settles(&mut s, at, want); }
            // What sticks shows what passes under it.
            assert_eq!(s.run_script("eval scrollTo(0, 800)\nwait 1"), 0);
            for (at, want) in [((25, 70), 0xff), ((75, 70), 0x00_aa00)] { settles(&mut s, at, want); }
            s.finish();
        }

        /// Until it has a picture the page shows in its place, and no other color.
        #[test]
        fn a_frame_that_loads_never_flashes() { loads_quietly(Some(ProcessModel::Site)); }
        #[test]
        fn a_frame_that_loads_never_flashes_with_a_process_per_tab() { loads_quietly(Some(ProcessModel::PerTab)); }
        #[test]
        fn a_frame_that_loads_never_flashes_in_one_process() { loads_quietly(None); }

        fn loads_quietly(model: Model) {
            let _host = model.map(|model| TestHost::new(model, 12));
            let (port, release) = serve();
            let mut s = Session::new(None, false).unwrap();
            s.app.navigate_tab(s.app.active, &format!("http://127.0.0.1:{port}/one"), true);
            // (The page itself is on show.)
            assert!(s.pump_until(Duration::from_secs(20), |s| pixel(s, 200, 50) == PAGE));
            let mut seen = Vec::new();
            let mut look = |s: &mut Session| {
                for x in [25, 75] {
                    let got = (x, pixel(s, x, 50));
                    if !seen.contains(&got) { seen.push(got); }
                }
                pixel(s, 25, 50) == 0xff
            };
            assert!(!s.pump_until(Duration::from_secs(3), &mut look), "it has a picture already");
            release.send(()).unwrap();
            assert!(s.pump_until(Duration::from_secs(20), &mut look), "no picture");
            s.pump_until(Duration::from_secs(4), |s| { look(s); false });
            assert_eq!(seen, [(25, PAGE), (75, PAGE), (25, 0xff)], "{seen:06x?}");
            s.finish();
        }
    }

    /// Leaving a page: what answers a navigation decides what the tab shows.
    mod staying {
        use super::*;

        type Seen = Arc<Mutex<Vec<String>>>;

        /// The same paths on two sites, `127.0.0.1` and `localhost`.
        fn serve() -> (u16, Seen) {
            let (port, seen, _) = serve_holding();
            (port, seen)
        }

        /// `serve`, where each answer of `/held` and `/late-stuck` waits
        /// until the test sends for it (or has dropped the sender).
        fn serve_holding() -> (u16, Seen, std::sync::mpsc::Sender<()>) {
            let (release, held) = std::sync::mpsc::channel::<()>();
            let held = Arc::new(Mutex::new(held));
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let seen = Seen::default();
            let log = seen.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let (log, held) = (log.clone(), held.clone());
                    std::thread::spawn(move || {
                        let mut head = Vec::new();
                        let mut byte = [0u8; 1];
                        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 { head.push(byte[0]); }
                        let head = String::from_utf8_lossy(&head).into_owned();
                        let field = |name: &str| head.lines().find_map(|l| l.split_once(':').filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string())).unwrap_or_default();
                        let mut sent = vec![0; field("content-length").parse().unwrap_or(0)];
                        let _ = stream.read_exact(&mut sent);
                        let (host, path) = (field("host"), head.split_whitespace().nth(1).unwrap_or_default().to_string());
                        let host = host.split(':').next().unwrap_or_default().to_string();
                        if path != "/favicon.ico" { log.lock().unwrap().push(format!("{} {host}{path} site={} cookie={} referer={}", head.split(' ').next().unwrap_or_default(), field("sec-fetch-site"), field("cookie"), field("referer"))); }
                        let page = |title: &str| format!("<!doctype html><title>{title}</title><body>{title}<script>window.mark = 0; onpagehide = () => {{ localStorage.log = (localStorage.log || '') + 'h'; }};</script>");
                        let other = if host == "localhost" { "127.0.0.1" } else { "localhost" };
                        let to = |path: &str| ("302 Found", format!("Location: http://{other}:{port}{path}\r\n"), String::new());
                        let (status, extra, body) = match path.as_str() {
                            "/file" => ("200 OK", "Content-Disposition: attachment; filename=stay.bin\r\n".to_string(), "bytes".to_string()),
                            "/none" => ("204 No Content", String::new(), String::new()),
                            "/reset" => ("205 Reset Content", String::new(), String::new()),
                            // To the other site, and there and back.
                            "/to-file" => to("/file"),
                            "/to-file-twice" => to("/to-file"),
                            "/to-end" => to("/end"),
                            "/to-end-twice" => to("/to-end"),
                            "/loop" => to("/loop"),
                            "/cut" => return,
                            // A document that never gets anywhere.
                            "/stuck" | "/late-stuck" => {
                                if path == "/late-stuck" { let _ = held.lock().unwrap().recv(); }
                                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 99\r\n\r\n");
                                std::thread::sleep(Duration::from_secs(20));
                                return;
                            }
                            "/slow" => {
                                std::thread::sleep(Duration::from_millis(1500));
                                ("200 OK", String::new(), page("slow"))
                            }
                            _ if path.starts_with("/held") => {
                                let _ = held.lock().unwrap().recv();
                                ("200 OK", String::new(), page("held"))
                            }
                            // Its forms may go to its own site only.
                            "/form" => ("200 OK", "Content-Security-Policy: form-action 'self'\r\n".into(), page("form") + "<iframe name=inner></iframe><form method=post><input name=q value=1></form><script>window.refused = []; document.addEventListener('securitypolicyviolation', e => refused.push(e.effectiveDirective + ' ' + e.blockedURI)); function go(action, target) { const f = document.forms[0]; f.action = action; f.target = target || ''; f.submit(); }</script>"),
                            "/to-here" => ("307 Temporary Redirect", "Location: /end\r\n".into(), String::new()),
                            "/start" => ("200 OK", "Set-Cookie: strict=1; SameSite=Strict\r\nSet-Cookie: lax=1; SameSite=Lax\r\n".into(), page("start")),
                            _ => ("200 OK", String::new(), page("end")),
                        };
                        let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nCache-Control: no-store\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                    });
                }
            });
            (port, seen, release)
        }

        fn count(seen: &Seen, what: &str) -> usize {
            seen.lock().unwrap().iter().filter(|r| r.split(" site=").next() == Some(what)).count()
        }

        /// A page of 127.0.0.1 with a mark only this document has.
        fn begin(port: u16) -> Session {
            let mut s = Session::new(None, false).unwrap();
            assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/start\nwait-load 20\nexpect-eval document.title start\neval window.mark = 7")), 0);
            assert!(s.pump_until(Duration::from_secs(10), |s| s.app.tab().unwrap().frame.is_some()));
            s
        }

        fn stays(s: &mut Session, why: &str) {
            assert_eq!(s.run_script("expect-eval window.mark 7\nexpect-eval localStorage.log undefined\nexpect-url /start"), 0, "{why}");
            assert!(s.app.url_field.text.ends_with("/start"), "{why}: {}", s.app.url_field.text);
            let tab = s.app.tab().unwrap();
            assert!(!tab.is_loading() && tab.frame.is_some() && tab.index == tab.history.len() - 1, "{why}");
        }

        fn over(s: &mut Session, why: &str) {
            assert!(s.pump_until(Duration::from_secs(20), |s| s.app.tab().is_some_and(|t| !t.is_loading())), "{why}: it goes on loading");
        }

        #[test]
        fn a_download_or_no_content_leaves_the_page_as_it_was() {
            let _host = TestHost::new(ProcessModel::Site, 12);
            let (port, seen) = serve();
            let mut s = begin(port);
            for host in ["127.0.0.1", "localhost"] {
                for path in ["/file", "/to-file", "/to-file-twice", "/none", "/reset"] {
                    let why = format!("{host}{path}");
                    seen.lock().unwrap().clear();
                    s.command(&format!("eval location.href = 'http://{host}:{port}{path}'")).unwrap();
                    let asked = match path { "/to-file" => 2, "/to-file-twice" => 3, _ => 1 };
                    assert!(s.pump_until(Duration::from_secs(20), |_| seen.lock().unwrap().len() >= asked), "{why}: asked for");
                    s.pump(Duration::from_millis(400));
                    over(&mut s, &why);
                    stays(&mut s, &why);
                    assert_eq!(seen.lock().unwrap().len(), asked, "{why}: asked once each: {:?}", seen.lock().unwrap());
                }
            }
            assert!(s.pump_until(Duration::from_secs(10), |s| s.app.downloads.items.len() == 6), "{} files", s.app.downloads.items.len());
            assert_eq!(s.stats.crashes, 0);
            s.finish();
        }

        #[test]
        fn a_form_goes_only_where_its_page_lets_it() {
            let _host = TestHost::new(ProcessModel::Site, 12);
            let (port, seen) = serve();
            let mut s = Session::new(None, false).unwrap();
            assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/form\nwait-load 20\neval window.mark = 7")), 0);
            for (n, (action, target)) in [("http://localhost:PORT/end", ""), ("/to-end", ""), ("/to-end", "inner"), ("/to-end-twice", "")].into_iter().enumerate() {
                let action = action.replace("PORT", &port.to_string());
                seen.lock().unwrap().clear();
                s.command(&format!("eval go('{action}', '{target}')")).unwrap();
                s.pump_until(Duration::from_secs(5), |s| s.command("eval refused.length").unwrap() == (n + 1).to_string());
                let named = if action.starts_with('/') { format!("http://127.0.0.1:{port}{action}") } else { action.clone() };
                assert_eq!(s.command(&format!("eval refused[{n}]")).unwrap(), format!("'form-action {named}'"), "{action} {target}");
                over(&mut s, &action);
                assert_eq!(s.run_script("expect-eval window.mark 7\nexpect-url /form"), 0, "{action} {target}");
                let asked = seen.lock().unwrap().clone();
                assert!(!asked.iter().any(|r| r.contains(" localhost/")), "{action}: {asked:?}");
                assert_eq!(asked.len(), action.starts_with('/') as usize, "{action}: {asked:?}");
            }
            // Its own site, redirect and all.
            s.command("eval go('/to-here')").unwrap();
            assert_eq!(s.run_script("wait-load 20\nexpect-url /end"), 0);
            assert_eq!(count(&seen, "POST 127.0.0.1/end"), 1);
            assert_eq!(s.stats.crashes, 0);
            s.finish();
        }

        #[test]
        fn a_document_takes_the_place_of_the_page_when_it_comes() {
            let _host = TestHost::new(ProcessModel::Site, 12);
            let (port, seen, release) = serve_holding();
            for (path, end) in [("/held", "localhost"), ("/to-end", "127.0.0.1"), ("/to-end-twice", "localhost")] {
                let mut s = begin(port);
                seen.lock().unwrap().clear();
                s.command(&format!("eval location.href = 'http://localhost:{port}{path}'")).unwrap();
                if path == "/held" {
                    assert!(s.pump_until(Duration::from_secs(10), |_| count(&seen, "GET localhost/held") == 1));
                    // The page lives and keeps its address while it waits.
                    assert_eq!(s.run_script("expect-eval window.mark 7\nexpect-eval localStorage.log undefined"), 0);
                    assert!(s.app.tab().unwrap().is_loading() && s.app.url_field.text.ends_with("/start"), "{}", s.app.url_field.text);
                    release.send(()).unwrap();
                }
                let title = if path == "/held" { "held" } else { "end" };
                // (There is a picture all the way.)
                assert!(s.pump_until(Duration::from_secs(20), |s| {
                    assert!(s.app.tab().unwrap().frame.is_some(), "{path}: nothing to see");
                    s.app.tab().unwrap().title == title
                }), "{path}");
                over(&mut s, path);
                assert!(s.pump_until(Duration::from_secs(10), |s| s.app.tab().unwrap().leaving.is_none()), "{path}: its own picture");
                assert_eq!(s.run_script(&format!("expect-eval window.mark 0\nexpect-process-key http://{end}*")), 0, "{path}");
                let tab = s.app.tab().unwrap();
                assert_eq!((tab.history.len(), tab.index), (3, 2), "{path}: {:?}", tab.history);
                // Who asked, and the cookies of each hop.
                let first = seen.lock().unwrap().iter().find(|r| r.starts_with(&format!("GET localhost{path} "))).cloned().unwrap();
                assert_eq!(first, format!("GET localhost{path} site=cross-site cookie= referer=http://127.0.0.1:{port}/"), "{path}");
                assert_eq!(seen.lock().unwrap().len(), match path { "/held" => 1, "/to-end" => 2, _ => 3 }, "{path}: asked once each");
                if path == "/to-end" {
                    let last = seen.lock().unwrap().last().cloned().unwrap();
                    assert!(last.contains(" site=cross-site cookie=lax=1 "), "{last}");
                }
                // (The page gone back from says so too, to its own site.)
                let told = if end == "localhost" { "h" } else { "hh" };
                assert_eq!(s.run_script(&format!("back\nwait-load 20\nexpect-url /start\nexpect-eval localStorage.log {told}")), 0, "{path}: told when it was left");
                s.finish();
            }
        }

        /// The last page's picture is not the next one's: under the address
        /// of a page that paints nothing it must be gone soon.
        #[test]
        fn the_picture_of_the_last_page_does_not_stand_for_the_next() {
            let _host = TestHost::new(ProcessModel::Site, 12);
            let (port, _) = serve();
            let next = format!("http://localhost:{port}/stuck");
            for commits in [false, true] {
                let mut s = begin(port);
                let zoom = crate::gui::visual::Visual { scale: 2.0, x: 10.0, y: 20.0 };
                (s.app.tabs[s.app.active].scroll, s.app.tabs[s.app.active].visual) = ((0.0, 40.0), zoom);
                s.command(&format!("eval location.href = '{next}'")).unwrap();
                assert!(s.pump_until(Duration::from_secs(20), |s| s.app.tab().unwrap().leaving.is_some()));
                assert!(s.app.url_field.text.ends_with("/start"), "{}", s.app.url_field.text);
                if commits {
                    let tab = s.app.tab().unwrap();
                    let to = (tab.id, tab.content.as_ref().unwrap().epoch);
                    let url = rabbithole_engine::net::Url::parse_absolute(&next).unwrap();
                    let source = crate::profile::EntrySource::of(&rabbithole_engine::net::Request::new("GET", url.clone()));
                    let load = tab.content.as_ref().unwrap().seen_load();
                    s.on_message((to.0, to.1, FromContent::Committed { load, url, title: "stuck".into(), push_history: true, source, opaque: false }));
                    assert_eq!(s.app.url_field.text, next);
                }
                let tab = s.app.tab().unwrap();
                assert!(tab.frame.is_some(), "commits {commits}: no picture on the way");
                assert_eq!(tab.shown_scroll(), (0.0, 40.0), "commits {commits}: the picture moved");
                assert_eq!(tab.shown_visual(), zoom, "commits {commits}: the picture lost its zoom");
                let limit = Duration::from_millis(if commits { 500 } else { 3000 });
                // The time the browser itself set for it, not how long this machine takes.
                let until = s.app.tab().unwrap().leaving.as_ref().expect("on its way").until;
                assert!(until <= Instant::now() + limit, "commits {commits}: it is to stay too long");
                // And it is gone after the first turn that begins past that time.
                let mut turn = Instant::now();
                assert!(s.pump_until(Duration::from_secs(10), |s| {
                    let gone = s.app.tab().unwrap().frame.is_none();
                    assert!(gone || turn < until, "commits {commits}: it stays past its time");
                    turn = Instant::now();
                    gone
                }), "commits {commits}: it stays");
                assert!(s.app.tab().unwrap().leaving.is_none());
                s.finish();
            }
        }

        /// Nor is it kept for the next page while the app is hidden, whether
        /// the app is hidden after the next document has come or before.
        #[test]
        fn hiding_the_app_does_not_keep_the_picture_of_the_last_page_for_the_next() {
            let _host = TestHost::new(ProcessModel::Site, 12);
            let (port, seen, release) = serve_holding();
            // As `enter_background`: a page out of view does not paint.
            let hide = |s: &mut Session| {
                s.app.tab().unwrap().send(ToContent::SetActive(false));
                s.app.release_for_background();
                s.app.apply_trim(20);
            };
            let bytes = |s: &Session| s.app.tab().unwrap().frame.as_ref().map_or(0, |f| f.pixel_bytes());

            let mut s = begin(port);
            s.command(&format!("eval location.href = 'http://localhost:{port}/stuck'")).unwrap();
            assert!(s.pump_until(Duration::from_secs(20), |s| s.app.tab().unwrap().leaving.is_some()));
            assert!(bytes(&s) > 0, "no picture on the way");
            hide(&mut s);
            assert!(!s.app.tab().unwrap().kept && bytes(&s) == 0, "hidden after the document came: kept");
            s.finish();

            let mut s = begin(port);
            s.command(&format!("eval location.href = 'http://localhost:{port}/late-stuck'")).unwrap();
            assert!(s.pump_until(Duration::from_secs(10), |_| count(&seen, "GET localhost/late-stuck") == 1));
            // (What the page still had to paint comes before the app is hidden.)
            s.pump(Duration::from_millis(500));
            hide(&mut s);
            assert!(s.app.tab().unwrap().kept && bytes(&s) > 0, "its own page is on show: kept");
            let epoch = |s: &Session| s.app.tab().unwrap().content.as_ref().unwrap().epoch;
            let first = epoch(&s);
            // Only now does the next document come.
            release.send(()).unwrap();
            assert!(s.pump_until(Duration::from_secs(20), |s| {
                assert!(epoch(s) != first || s.app.tab().unwrap().kept, "the page painted again: the case is not tested");
                epoch(s) != first
            }));
            assert!(!s.app.tab().unwrap().kept && bytes(&s) == 0, "hidden before the document came: the picture is back");
            s.finish();
        }

        /// A page that paints all the time sends frames until it hears that the
        /// app is hidden. The next page of its site leaves none of them. That one
        /// can come before the page's thread hears it, for the two go by different
        /// threads, and then paints too: its own picture, kept as any other.
        #[test]
        fn frames_sent_as_the_app_is_hidden_do_not_outlive_their_page() {
            let _host = TestHost::new(ProcessModel::Site, 12);
            let (port, seen, release) = serve_holding();
            let color = |s: &Session| s.app.tab().unwrap().frame.as_ref().map(|f| f.background);
            let mut s = begin(port);
            s.command("eval document.body.style.background = '#c00'; var n = document.body.appendChild(document.createElement('p')); setInterval(() => n.textContent = +n.textContent + 1, 5)").unwrap();
            let red = Some(rabbithole_engine::gfx::Color::rgb(0xcc, 0, 0));
            for round in 0..6 {
                // Every other time the thread hears it after the next page.
                let late = round % 2 == 1;
                assert!(s.pump_until(Duration::from_secs(20), |s| color(s) == red), "round {round}: {:?}", color(&s));
                seen.lock().unwrap().clear();
                s.command("eval location.href = '/held'").unwrap();
                assert!(s.pump_until(Duration::from_secs(10), |_| count(&seen, "GET 127.0.0.1/held") == 1));
                if !late { s.app.tab().unwrap().send(ToContent::SetActive(false)); }
                s.app.in_background = true;
                s.app.release_for_background();
                // Its answer comes after all it sent before it heard.
                if !late { s.command("eval 0").unwrap(); }
                let mut sent = s.stats.frames;
                release.send(()).unwrap();
                assert!(s.pump_until(Duration::from_secs(20), |s| s.app.tab().unwrap().title == "held"), "round {round}");
                if late {
                    assert!(s.pump_until(Duration::from_secs(20), |s| { assert_ne!(color(s), red, "round {round}"); color(s).is_some() }), "round {round}: it did not paint");
                    let (tab, area) = (s.app.tab().unwrap(), s.app.chrome().page_area());
                    let bytes = tab.frame.as_ref().unwrap().pixel_bytes();
                    assert!(tab.kept && tab.stale && bytes <= (area.w * area.h) as usize * 4, "round {round}: more than what is on screen is held: {bytes}");
                    s.app.tab().unwrap().send(ToContent::SetActive(false));
                    s.command("eval 0").unwrap();
                    sent = s.stats.frames;
                }
                s.pump(Duration::from_millis(100));
                assert_eq!(s.stats.frames, sent, "round {round}: it paints though it knows that the app is hidden");
                if !late { assert_eq!(color(&s), None, "round {round}: a picture under the next address"); }
                assert_ne!(color(&s), red, "round {round}: a picture of the last page under the next address");
                s.app.in_background = false;
                s.app.tab().unwrap().send(ToContent::SetActive(true));
                assert!(s.pump_until(Duration::from_secs(10), |s| color(s).is_some_and(|c| Some(c) != red)), "round {round}: its own picture");
                assert_eq!(s.run_script("open about:blank\nwait-load 20"), 0);
                assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/start\nwait-load 20")), 0);
                s.command("eval document.body.style.background = '#c00'; var n = document.body.appendChild(document.createElement('p')); setInterval(() => n.textContent = +n.textContent + 1, 5)").unwrap();
            }
            s.finish();
        }

        #[test]
        fn an_error_is_shown_in_place_of_the_page() {
            let _host = TestHost::new(ProcessModel::Site, 12);
            let (port, seen) = serve();
            for path in ["/cut", "/loop"] {
                let mut s = begin(port);
                s.command(&format!("eval location.href = 'http://localhost:{port}{path}'")).unwrap();
                assert!(s.pump_until(Duration::from_secs(10), |_| count(&seen, &format!("GET localhost{path}")) > 0));
                over(&mut s, path);
                // (A loop ends in a notice the browser draws, without a renderer.)
                assert_ne!(s.command("eval window.mark").unwrap_or_default(), "7", "{path}");
                assert!(!s.app.url_field.text.ends_with("/start"), "{path}: {}", s.app.url_field.text);
                s.finish();
            }
            assert!(seen.lock().unwrap().iter().filter(|r| r.contains("/loop")).count() <= 21);
        }

        #[test]
        fn stop_and_another_navigation_end_the_one_that_waits() {
            let _host = TestHost::new(ProcessModel::Site, 12);
            let (port, seen, release) = serve_holding();
            let mut s = begin(port);
            let held = format!("eval location.href = 'http://localhost:{port}/held'");
            s.command(&held).unwrap();
            assert!(s.pump_until(Duration::from_secs(10), |_| count(&seen, "GET localhost/held") == 1));
            s.app.stop_loading();
            stays(&mut s, "stopped");
            // The late answer is nobody's.
            release.send(()).unwrap();
            s.pump(Duration::from_millis(1500));
            stays(&mut s, "stopped, answered");
            // The user's address, shown at once, does not give way to the page.
            s.app.navigate_tab(s.app.active, &format!("http://localhost:{port}/held"), true);
            assert!(s.app.url_field.text.ends_with("/held"), "{}", s.app.url_field.text);
            assert!(s.pump_until(Duration::from_secs(10), |_| count(&seen, "GET localhost/held") == 2));
            s.command("eval location.href = '/end'").unwrap();
            // (One more turn of the page: what it asked for has reached the browser before the answer.)
            s.command("eval 1").unwrap();
            release.send(()).unwrap();
            assert!(s.pump_until(Duration::from_secs(20), |s| s.app.tab().unwrap().title == "held"), "the page took the user's place");
            assert_eq!(count(&seen, "GET 127.0.0.1/end"), 0);
            s.finish();
            // The page's own next one does take the place of its last.
            let mut s = begin(port);
            s.command(&held).unwrap();
            assert!(s.pump_until(Duration::from_secs(10), |_| count(&seen, "GET localhost/held") == 3));
            s.command("eval location.href = '/end'").unwrap();
            assert!(s.pump_until(Duration::from_secs(20), |s| s.app.tab().unwrap().title == "end"));
            release.send(()).unwrap();
            s.pump(Duration::from_millis(1500));
            assert_eq!(s.run_script("expect-url /end\nexpect-eval document.title end"), 0);
            s.finish();
        }

        #[test]
        fn going_back_to_another_site_and_stopping_keeps_the_place_in_the_list() {
            let _host = TestHost::new(ProcessModel::Site, 12);
            let (port, seen, release) = serve_holding();
            let mut s = Session::new(None, false).unwrap();
            // (The first visit is answered at once; the way back waits.)
            release.send(()).unwrap();
            assert_eq!(s.run_script(&format!("open http://localhost:{port}/held\nwait-load 20\nopen http://127.0.0.1:{port}/start\nwait-load 20\neval window.mark = 7")), 0);
            assert!(s.pump_until(Duration::from_secs(10), |s| s.app.tab().unwrap().frame.is_some()));
            let active = s.app.active;
            s.app.go_history_tab(active, -1);
            assert!(s.pump_until(Duration::from_secs(10), |_| count(&seen, "GET localhost/held") == 2), "{:?} {:?} {:?}", seen.lock().unwrap(), s.app.status, s.app.tab().unwrap().history);
            // The page adds an entry of its own meanwhile.
            s.command("eval history.pushState(1, '', '/start?2')").unwrap();
            s.pump(Duration::from_millis(500));
            assert!(s.app.tab().unwrap().is_loading() && s.app.tab().unwrap().index == 1);
            s.app.stop_loading();
            // The late answer is nobody's.
            release.send(()).unwrap();
            let tab = s.app.tab().unwrap();
            assert_eq!((tab.index, tab.history.len()), (3, 4), "{:?}", tab.history);
            assert_eq!(s.run_script("expect-eval window.mark 7\nback\nwait 1\nexpect-eval window.mark 7\nexpect-url /start"), 0);
            s.finish();
        }

        /// The reader and text views are made from the page on show: the page
        /// asked for before does not take their place when its answer comes.
        #[test]
        fn a_view_of_the_page_ends_the_load_of_the_next_one() {
            let _host = TestHost::new(ProcessModel::Site, 12);
            for view in ["reader", "text"] {
                let (port, seen, release) = serve_holding();
                let mut s = begin(port);
                let idx = s.app.active;
                s.app.navigate_tab(idx, &format!("http://localhost:{port}/held"), true);
                assert!(s.pump_until(Duration::from_secs(10), |_| count(&seen, "GET localhost/held") == 1));
                if view == "reader" { s.app.open_reader(idx) } else { s.app.navigate_tab(idx, "about:text", true) }
                let shown = |s: &Session| s.app.tab().unwrap().current_url.as_ref().is_some_and(|u| u.scheme == "about" && u.path == view);
                assert!(s.pump_until(Duration::from_secs(20), |s| shown(s)), "{view}: not shown");
                over(&mut s, view);
                release.send(()).unwrap();
                s.pump(Duration::from_millis(1500));
                assert!(shown(&s) && !s.app.tab().unwrap().is_loading(), "{view}: {:?}", s.app.tab().unwrap().current_url);
                assert_eq!(count(&seen, "GET localhost/held"), 1, "{view}");
                s.finish();
            }
        }

        /// What the user asks for on the way back to a page that has not
        /// answered comes after the page on show, or takes its place.
        #[test]
        fn a_view_asked_for_on_the_way_back_comes_after_the_page_on_show() {
            let _host = TestHost::new(ProcessModel::Site, 12);
            for (host, drop_picture) in [("localhost", false), ("127.0.0.1", false), ("127.0.0.1", true)] {
                for view in ["reader", "text", "version", "reload"] {
                    let why = format!("{view}, back to {host}, dropped picture {drop_picture}");
                    let (port, seen, release) = serve_holding();
                    let mut s = Session::new(None, false).unwrap();
                    // (The first visit is answered at once; the way back waits.)
                    release.send(()).unwrap();
                    assert_eq!(s.run_script(&format!("open http://{host}:{port}/held\nwait-load 20\nopen http://127.0.0.1:{port}/start\nwait-load 20")), 0, "{why}");
                    assert!(s.pump_until(Duration::from_secs(10), |s| s.app.tab().unwrap().frame.is_some()));
                    let idx = s.app.active;
                    let list = |s: &Session| s.app.tab().unwrap().history.iter().map(|u| u.path.rsplit('/').next().unwrap_or_default().to_string()).collect::<Vec<_>>();
                    let at = s.app.tab().unwrap().index;
                    assert_eq!(list(&s)[at - 1..], ["held", "start"], "{why}");
                    if drop_picture { s.app.tabs[idx].drop_picture(); }
                    s.app.go_history_tab(idx, -1);
                    assert!(s.pump_until(Duration::from_secs(10), |_| count(&seen, &format!("GET {host}/held")) == 2), "{why}: not asked for");
                    match view {
                        "reader" => s.app.open_reader(idx),
                        "reload" => s.app.reload_tab(idx),
                        _ => s.app.navigate_tab(idx, &format!("about:{view}"), true),
                    }
                    let last = if view == "reload" { "start" } else { view };
                    let shown = |s: &Session| s.app.tab().unwrap().current_url.as_ref().is_some_and(|u| u.path.ends_with(last));
                    if view == "reload" { assert!(s.pump_until(Duration::from_secs(20), |_| count(&seen, "GET 127.0.0.1/start") == 2), "{why}: not loaded again"); }
                    assert!(s.pump_until(Duration::from_secs(20), |s| shown(s) && !s.app.tab().unwrap().is_loading()), "{why}: not shown");
                    release.send(()).unwrap();
                    s.pump(Duration::from_millis(500));
                    assert!(shown(&s), "{why}: {:?}", s.app.tab().unwrap().current_url);
                    let end = if view == "reload" { vec!["held", "start"] } else { vec!["held", "start", view] };
                    assert_eq!((list(&s)[at - 1..].to_vec(), s.app.tab().unwrap().index), (end.iter().map(|e| e.to_string()).collect(), at - 2 + end.len()), "{why}");
                    if view == "text" && drop_picture {
                        s.app.navigate_tab(idx, "about:version", true);
                        let version = |s: &Session| s.app.tab().unwrap().current_url.as_ref().is_some_and(|u| u.path == "version");
                        assert!(s.pump_until(Duration::from_secs(10), |s| version(s)));
                        let entries = list(&s);
                        s.app.go_history_tab(idx, -1);
                        assert!(s.pump_until(Duration::from_secs(10), |s| shown(s)));
                        assert_eq!(list(&s), entries);
                        s.app.go_history_tab(idx, 1);
                        assert!(s.pump_until(Duration::from_secs(10), |s| version(s)));
                        assert_eq!(list(&s), entries);
                    }
                    s.finish();
                }
            }
        }

        /// A document that is here when something else is asked for shows, in
        /// its own place of the list, and the tab goes on waiting.
        #[test]
        fn a_late_document_does_not_end_the_load_after_it() {
            let _host = TestHost::new(ProcessModel::Site, 12);
            for then in ["open", "back", "stop"] {
                let (port, seen, release) = serve_holding();
                let mut s = Session::new(None, false).unwrap();
                release.send(()).unwrap();
                assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/held?1\nwait-load 20\nopen http://127.0.0.1:{port}/start\nwait-load 20")), 0, "{then}");
                assert!(s.pump_until(Duration::from_secs(10), |s| s.app.tab().unwrap().frame.is_some()));
                let idx = s.app.active;
                let base = s.app.tab().unwrap().index - 1;
                let list = |s: &Session| {
                    let tab = s.app.tab().unwrap();
                    (tab.history[base..].iter().map(|u| u.query.clone().unwrap_or_else(|| "start".into())).collect::<Vec<_>>().join(" "), tab.index - base)
                };
                let shown = |s: &Session| s.app.tab().unwrap().current_url.as_ref().and_then(|u| u.query.clone()).unwrap_or_default();
                let asked = |n: &str| count(&seen, &format!("GET 127.0.0.1/held?{n}"));
                // Its document comes while the browser is busy: what is asked
                // for next is asked for before the browser hears of it.
                let late = |s: &mut Session, n: &str, times: usize| {
                    assert!(s.pump_until(Duration::from_secs(10), |_| asked(n) == times), "{then}: {n} not asked for");
                    release.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(1000));
                };
                if then == "stop" {
                    s.app.go_history_tab(idx, -1);
                    late(&mut s, "1", 2);
                    s.app.stop_loading();
                    assert!(s.pump_until(Duration::from_secs(10), |s| shown(s) == "1"), "{then}: the late document is not tested");
                    over(&mut s, then);
                    assert_eq!(list(&s), ("1 start".into(), 0), "{then}");
                    s.finish();
                    continue;
                }
                s.app.navigate_tab(idx, &format!("http://127.0.0.1:{port}/held?2"), true);
                late(&mut s, "2", 1);
                let (next, times, end) = if then == "open" { ("3", 1, ("1 start 2 3", 3)) } else { ("1", 2, ("1 start 2", 0)) };
                if then == "open" { s.app.navigate_tab(idx, &format!("http://127.0.0.1:{port}/held?3"), true) } else { s.app.go_history_tab(idx, -1) }
                assert!(s.pump_until(Duration::from_secs(10), |s| shown(s) == "2"), "{then}: the late document is not tested");
                for when in ["at once", "later"] {
                    let tab = s.app.tab().unwrap();
                    assert!(tab.is_loading() && tab.loading.is_some(), "{then}, {when}: the load has ended");
                    assert!(s.app.url_field.text.ends_with(&format!("?{next}")), "{then}, {when}: {}", s.app.url_field.text);
                    assert!(s.pump_until(Duration::from_secs(10), |_| asked(next) == times), "{then}: {next} not asked for");
                    s.pump(Duration::from_millis(500));
                }
                assert_eq!(list(&s).0, "1 start 2", "{then}");
                release.send(()).unwrap();
                assert!(s.pump_until(Duration::from_secs(20), |s| shown(s) == next && !s.app.tab().unwrap().is_loading()), "{then}: {next} not shown");
                assert_eq!(list(&s), (end.0.into(), end.1), "{then}");
                s.finish();
            }
        }

        #[test]
        fn the_page_on_show_cannot_hold_up_the_next_one() {
            let _host = TestHost::new(ProcessModel::Site, 12);
            let (port, seen, release) = serve_holding();
            for fate in ["hangs", "dies"] {
                let mut s = begin(port);
                seen.lock().unwrap().clear();
                s.app.navigate_tab(s.app.active, &format!("http://localhost:{port}/held"), true);
                assert!(s.pump_until(Duration::from_secs(10), |_| count(&seen, "GET localhost/held") == 1));
                if fate == "hangs" {
                    s.app.tab().unwrap().send(ToContent::Eval("for (;;) {}".into()));
                    assert!(s.pump_until(Duration::from_secs(20), |s| s.app.tab().unwrap().content.as_ref().is_some_and(|c| c.busy_for().is_some_and(|d| d >= Duration::from_millis(300)))), "it does not hang");
                } else {
                    let before = s.stats.crashes;
                    s.app.tab().unwrap().send(ToContent::Crash);
                    assert!(s.pump_until(Duration::from_secs(20), |s| s.stats.crashes > before), "it does not die");
                }
                release.send(()).unwrap();
                assert!(s.pump_until(Duration::from_secs(20), |s| s.app.tab().unwrap().title == "held"), "{fate}: no next page");
                over(&mut s, fate);
                assert_eq!(s.run_script("expect-eval window.mark 0\nexpect-url /held"), 0, "{fate}");
                assert_eq!(count(&seen, "GET localhost/held"), 1, "{fate}: asked once");
                s.finish();
            }
        }

        /// The answer goes with the tab, before and after its head is here.
        #[test]
        fn a_closed_tab_leaves_no_answer_behind() {
            let _host = TestHost::new(ProcessModel::Site, 12);
            let (port, seen) = serve();
            let mut s = begin(port);
            assert_eq!(s.run_script(&format!("newtab http://127.0.0.1:{port}/start\nwait-load 20")), 0);
            assert!(s.pump_until(Duration::from_secs(10), |s| s.app.tab().unwrap().frame.is_some()));
            s.app.navigate_tab(s.app.active, &format!("http://localhost:{port}/slow"), true);
            assert!(s.pump_until(Duration::from_secs(10), |_| count(&seen, "GET localhost/slow") == 1));
            assert!(!s.app.close_tab_keep_app(s.app.active));
            s.pump(Duration::from_millis(2500));
            assert_eq!(s.app.tabs.len(), 1);
            assert_eq!(s.run_script("expect-eval window.mark 7\nexpect-url /start"), 0);
            s.finish();
        }

        /// The process for another site starts with the request, unless it
        /// would take the last place, and ends with it if no page comes.
        #[test]
        fn the_next_site_has_its_process_before_its_answer() {
            let next = || crate::gui::ipc::host::overlay_processes().into_iter().filter(|p| p.key.as_deref().is_some_and(|key| key.contains("localhost"))).map(|p| (p.pid, p.tabs)).collect::<Vec<_>>();
            for (limit, fate) in [(12, "held"), (12, "stopped"), (12, "again"), (12, "file"), (2, "held")] {
                let why = format!("{fate}, {limit} places");
                let _host = TestHost::new(ProcessModel::Site, limit);
                let (port, seen, release) = serve_holding();
                let mut s = begin(port);
                assert_eq!(next(), [], "{why}");
                let idx = s.app.active;
                let path = if fate == "file" { "file" } else { "held" };
                s.app.navigate_tab(idx, &format!("http://localhost:{port}/{path}"), true);
                let ahead = next();
                assert_eq!(ahead.iter().map(|p| p.1).collect::<Vec<_>>(), if limit == 2 { vec![] } else { vec![0] }, "{why}");
                assert!(s.pump_until(Duration::from_secs(10), |_| count(&seen, &format!("GET localhost/{path}")) == 1), "{why}");
                match fate {
                    "stopped" => s.app.stop_loading(),
                    // (The same process serves the request that takes its place.)
                    "again" => {
                        s.app.navigate_tab(idx, &format!("http://localhost:{port}/end"), true);
                        assert_eq!(next(), ahead, "{why}");
                    }
                    "file" => {}
                    _ => release.send(()).unwrap(),
                }
                if matches!(fate, "stopped" | "file") {
                    over(&mut s, &why);
                    stays(&mut s, &why);
                    assert!(s.pump_until(Duration::from_secs(10), |_| next().is_empty()), "{why}: {:?} is left", next());
                } else {
                    let title = if fate == "again" { "end" } else { "held" };
                    assert!(s.pump_until(Duration::from_secs(20), |s| s.app.tab().unwrap().title == title), "{why}: not shown");
                    let pid = s.app.tab().unwrap().content.as_ref().unwrap().binding_id().unwrap();
                    assert_eq!(next(), [(pid, 1)], "{why}");
                    assert!(limit == 2 || ahead[0].0 == pid, "{why}: another process");
                }
                assert_eq!(s.stats.crashes, 0, "{why}");
                s.finish();
            }
        }

        /// A page that goes elsewhere all the time, unasked, starts nothing;
        /// nor do requests that replace each other start more than a few.
        #[test]
        fn processes_ahead_of_an_answer_are_few() {
            let _host = TestHost::new(ProcessModel::Site, 12);
            let started = || crate::gui::ipc::host::overlay_processes().iter().filter(|p| p.tabs == 0).count();
            let (port, seen, _release) = serve_holding();
            let mut s = begin(port);
            s.command(&format!("eval location.href = 'http://localhost:{port}/held'")).unwrap();
            assert!(s.pump_until(Duration::from_secs(10), |_| count(&seen, "GET localhost/held") == 1));
            assert_eq!(started(), 0, "for a page nobody touched");
            let idx = s.app.active;
            let mut most = 0;
            for n in 0..12 {
                s.app.navigate_tab(idx, &format!("http://127.0.0.{}:{port}/held", n + 2), true);
                assert!(started() <= 1, "{} wait for one tab", started());
                most = most.max(crate::gui::ipc::host::ahead::alive());
            }
            assert!((1..=2).contains(&most), "{most} at once");
            s.app.stop_loading();
            assert!(s.pump_until(Duration::from_secs(20), |_| crate::gui::ipc::host::ahead::alive() == 0), "{} are left", crate::gui::ipc::host::ahead::alive());
            s.finish();
        }

        #[test]
        fn a_tab_opened_for_a_download_closes() {
            let _host = TestHost::new(ProcessModel::Site, 12);
            let (port, _) = serve();
            let mut s = begin(port);
            for open in ["window.open('http://localhost:PORT/to-file')", "Object.assign(document.createElement('a'), { href: 'http://localhost:PORT/file', target: '_blank', rel: 'noopener' }).click()"] {
                let before = s.app.downloads.items.len();
                assert_eq!(s.run_script(&format!("press\neval void {}", open.replace("PORT", &port.to_string()))), 0);
                assert!(s.pump_until(Duration::from_secs(20), |s| s.app.downloads.items.len() > before), "{open}: saved");
                assert!(s.pump_until(Duration::from_secs(10), |s| s.app.tabs.len() == 1), "{open}: {} tabs", s.app.tabs.len());
                stays(&mut s, open);
            }
            // One the user opened stays, and so does one with a page in it.
            assert_eq!(s.run_script(&format!("newtab http://localhost:{port}/file\nwait 2\nexpect-tabs 2")), 0);
            s.finish();
        }
    }

    #[test]
    fn full_site_pool_preserves_forms_and_does_not_fetch_blocked_sites() {
        let _host = TestHost::new(ProcessModel::Site, 1);
        let server = Server::start();
        let p = server.port;
        let mut s = Session::new(None, false).unwrap();
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{p}/a
wait-load 20
newtab http://127.0.0.1:{p}/a
wait-load 20
eval document.querySelector('input').value='keep'")), 0);
        // Capacity denial must leave the painted, editable document in
        // place, including the interval before the next renderer message.
        let idx = s.app.active;
        assert!(s.pump_until(Duration::from_secs(20), |s| s.app.tabs[idx].frame.is_some()));
        let tab = &s.app.tabs[idx];
        let epoch = tab.content.as_ref().unwrap().epoch;
        let pixels = tab.frame.as_ref().unwrap().canvas.clone();
        let document = tab.document;
        assert!(!s.app.ensure_process(idx, Some("http://localhost".into())));
        let tab = &s.app.tabs[idx];
        assert_eq!(tab.content.as_ref().unwrap().epoch, epoch);
        assert!(Arc::ptr_eq(&tab.frame.as_ref().unwrap().canvas, &pixels));
        drop(pixels);
        assert_eq!(tab.document, document);
        assert_eq!(s.run_script(&format!("click-text send
wait-load 20
expect-eval document.querySelector('input').value keep
expect-process-key http://127.0.0.1
newtab http://localhost:{p}/b
wait-load 20
expect-process-key -
expect-tabs 3")), 0);
        assert_eq!(server.count("POST", "/post307"), 0);
        assert_eq!(server.count("GET", "/b"), 0);
        assert!(s.active_pid().is_none());
        assert_eq!(s.app.tab().unwrap().isolation_notice, Some(crate::gui::site_navigation::Notice::Full));
        assert_eq!(s.run_script("tab 0
close-tab
close-tab
wait 0.3
expect-process-key -
reload
wait-load 20
expect-process-key http://localhost
expect-eval document.title B"), 0);
        assert_eq!(server.count("GET", "/b"), 1);
        assert_eq!(server.count("POST", "/post307"), 0);
        assert_eq!(s.stats.crashes, 0);
    }

    #[test]
    fn full_site_pool_discards_the_least_recently_used_background_tab() {
        let _host = TestHost::new(ProcessModel::Site, 1);
        let server = Server::start();
        let p = server.port;
        let mut s = Session::new(None, false).unwrap();
        s.app.evict_on_full = true;
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{p}/a\nwait-load 20\nexpect-process-key http://127.0.0.1\n\
newtab http://localhost:{p}/b\nwait-load 20\nexpect-process-key http://localhost\nexpect-eval document.title B")), 0);
        // The visible navigation went ahead; the background tab kept its page address.
        assert!(s.app.tabs[0].discarded && s.app.tabs[0].content.is_none());
        assert!(s.app.tabs[1].isolation_notice.is_none());
        assert_eq!(s.app.tabs[0].display_url(), format!("http://127.0.0.1:{p}/a"));
        // Showing it again reloads it and sends the other one away.
        assert_eq!(s.run_script("tab 0\nwait-load 20\nexpect-process-key http://127.0.0.1\nexpect-eval document.title A"), 0);
        assert!(s.app.tabs[1].discarded && s.app.tabs[0].isolation_notice.is_none());
        assert_eq!(s.stats.crashes, 0);
    }

    #[test]
    fn a_tab_with_typed_text_survives_a_full_pool_and_critical_memory() {
        let _host = TestHost::new(ProcessModel::Site, 3);
        let server = Server::start();
        let p = server.port;
        let mut s = Session::new(None, false).unwrap();
        s.app.evict_on_full = true;
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{p}/a
wait-load 20
eval document.querySelector('input').focus()
type typed")), 0);
        assert!(s.pump_until(Duration::from_secs(20), |s| s.app.tabs[0].state.typed), "the page reports the text");
        // The oldest tab has the typed text; the next one only a script's value.
        assert_eq!(s.run_script(&format!("newtab http://localhost:{p}/a
wait-load 20
eval document.querySelector('input').value='script'
newtab data:text/html,<title>C</title>
wait-load 20
newtab data:text/html,<title>D</title>
wait-load 20
expect-eval document.title D")), 0);
        assert!(!s.app.tabs[0].discarded && s.app.tabs[1].discarded, "the pool takes the untouched tab");
        s.app.apply_trim_to(15, false);
        assert!(!s.app.tabs[0].discarded && s.app.tabs[2].discarded && !s.app.tabs[3].discarded);
        assert_eq!(s.run_script("tab 0
expect-eval document.querySelector('input').value.includes('typed') true"), 0);
        assert_eq!(s.stats.crashes, 0);
    }

    /// More tabs with typed text than places: the next pages open over the
    /// limit, no text is given up, and the places go back when one can go.
    #[test]
    fn typed_text_is_kept_in_every_tab_and_new_pages_still_open() {
        let host = TestHost::new(ProcessModel::Site, 2);
        let server = Server::start();
        let p = server.port;
        let mut s = Session::new(None, false).unwrap();
        s.app.evict_on_full = true;
        let kept = |s: &mut Session, tabs: std::ops::Range<usize>| for i in tabs {
            assert!(!s.app.tabs[i].discarded, "tab {i}");
            assert_eq!(s.command(&format!("tab {i}")).unwrap(), "");
            assert_eq!(s.run_script(&format!("expect-eval document.querySelector('input').value.includes('typed{i}') true")), 0);
        };
        // The third and the fourth are over the limit of two.
        for (i, open) in [format!("open http://127.0.0.1:{p}/a"), format!("newtab http://localhost:{p}/a"), "newtab data:text/html,<input>".into(), "newtab data:text/html,<input>".into()].iter().enumerate() {
            assert_eq!(s.run_script(&format!("{open}\nwait-load 20\neval document.querySelector('input').focus()\ntype typed{i}")), 0);
            assert!(s.app.tab().unwrap().isolation_notice.is_none(), "tab {i}");
            assert!(s.pump_until(Duration::from_secs(20), |s| s.app.tabs[i].state.typed), "tab {i}");
        }
        for level in [10, 15, 40, 80] {
            s.app.apply_trim_to(level, true);
        }
        s.app.give_places_back();
        kept(&mut s, 0..4);
        // Nothing more is lent: only now the user has to choose.
        assert_eq!(s.run_script("newtab data:text/html,<title>B</title>\nwait-load 20"), 0);
        assert_eq!(s.app.tab().unwrap().isolation_notice, Some(crate::gui::site_navigation::Notice::Full));
        assert_eq!(s.run_script("close-tab"), 0);
        // A tab whose text is gone gives its place up, without another page asking for it.
        assert_eq!(s.run_script("tab 1\neval document.querySelector('input').remove()"), 0);
        assert!(s.pump_until(Duration::from_secs(20), |s| !s.app.tabs[1].state.typed));
        assert_eq!(s.run_script("tab 0"), 0);
        assert!(s.pump_until(Duration::from_secs(20), |s| { s.app.give_places_back(); s.app.tabs[1].discarded }));
        assert!(s.pump_until(Duration::from_secs(20), |_| host.count() <= 3), "{} processes", host.count());
        kept(&mut s, 0..1);
        kept(&mut s, 2..4);
        assert_eq!(s.stats.crashes, 0);
    }

    /// `about:` with no path loads as a blank document. A web page that
    /// opens one and fills it from outside is still the one asking.
    #[test]
    fn a_blank_about_document_a_web_page_fills_is_not_the_users() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut conn) = stream else { continue };
                let log = log.clone();
                std::thread::spawn(move || {
                    let mut head = [0u8; 4096];
                    let n = conn.read(&mut head).unwrap_or(0);
                    let head = String::from_utf8_lossy(&head[..n]).to_ascii_lowercase();
                    let path = head.split_whitespace().nth(1).unwrap_or_default().to_string();
                    let cookie = head.contains("cookie: s=1");
                    let site = head.lines().find_map(|l| l.strip_prefix("sec-fetch-site: ")).unwrap_or("-").trim().to_string();
                    log.lock().unwrap().push(format!("{path} cookie={cookie} site={site}"));
                    let body = match path.as_str() {
                        "/set" => String::new(),
                        "/opener" => format!(
                            "<title>O</title><body><iframe id=f src='about:'></iframe><script>
                            window.report = [];
                            var t = 'http://localhost:{port}/';
                            var w;
                            function fill(win, tag) {{
                              try {{
                                var d = win.document;
                                d.body.innerHTML = '<img src=\"' + t + tag + '-image\"><form action=\"' + t + tag + '-form\"><input name=a></form>';
                                setTimeout(function() {{ try {{ d.forms[0].submit(); }} catch (e) {{ report.push(tag + ' submit ' + e.name); }} }}, 300);
                                report.push(tag + ' filled ' + win.location.href);
                              }} catch (e) {{ report.push(tag + ' ' + e.name); }}
                            }}
                            function start() {{ w = window.open('about:'); setTimeout(function() {{ fill(w, 'popup'); fill(document.getElementById('f').contentWindow, 'frame'); }}, 1500); }}
                            </script>"
                        ),
                        _ => String::new(),
                    };
                    let extra = if path == "/set" { "Set-Cookie: s=1; SameSite=Strict; Path=/\r\n" } else { "" };
                    let _ = write!(conn, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                });
            }
        });
        let mut s = Session::new(None, false).unwrap();
        assert_eq!(s.run_script(&format!("open http://localhost:{port}/set\nwait-load 20\nopen http://127.0.0.1:{port}/opener\nwait-load 20\npress\neval start()\nwait 5")), 0);
        s.app.activate_tab(0);
        let report = s.run_script("eval report.join(';')\nexpect-eval report.length>0 true");
        let seen = seen.lock().unwrap().clone();
        eprintln!("report status {report}; tabs {}; seen {seen:?}", s.app.tabs.len());
        for line in seen.iter().filter(|line| line.contains("-image") || line.contains("-form")) {
            assert!(line.contains("cookie=false") && !line.ends_with("site=none"), "{seen:?}");
        }
        s.finish();
    }

    /// Every way a page may name an address, all with an internal action that
    /// would clear the history. `DONE` tells the server the attempt was made; a
    /// route through `AWAY` is seen there.
    const ROUTES: &[&str] = &[
        "<script>try{location.href=T}finally{DONE}</script>",
        "<script>try{location.replace(T)}finally{DONE}</script>",
        "<script>location.assign('AWAY')</script>",
        "<script>setTimeout(()=>{try{window.open(T)}finally{DONE}},400)</script>",
        "<script>try{window.open(T,'_self')}finally{DONE}</script>",
        "<script>setTimeout(()=>{try{var w=window.open('about:blank');if(w)w.location=T}finally{DONE}},400)</script>",
        "<meta http-equiv=refresh content='0;url=rabbithole://history/clear'><script>onload=function(){setTimeout(function(){DONE},100)}</script>",
        "<form action='rabbithole://history/clear'><input name=a value=1></form><script>try{document.forms[0].submit()}finally{DONE}</script>",
        "<form method=post action='rabbithole://history/clear'><input name=a></form><script>try{document.forms[0].submit()}finally{DONE}</script>",
        "<form target=_blank action='rabbithole://history/clear'><input name=a></form><script>try{document.forms[0].submit()}finally{DONE}</script>",
        "<form action='AWAY'><input name=a></form><script>document.forms[0].submit()</script>",
        "<iframe src='rabbithole://history/clear'></iframe><iframe src='AWAY'></iframe>",
        "<iframe srcdoc=\"<script>try{top.location='rabbithole://history/clear'}finally{DONE}</script>\"></iframe>",
        "<a href='rabbithole://history/clear' onclick=\"DONE\">go</a>",
        "<a href='rabbithole://history/clear' target=_blank onclick=\"DONE\">go</a>",
        "<a href='rabbithole://history/clear' download=x onclick=\"DONE\">go</a>",
        "<a href='AWAY'>go</a>",
        "<a href='AWAY' target=_blank>go</a>",
    ];

    fn no_route_reaches_an_internal_action() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = asked.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { continue };
                let log = log.clone();
                std::thread::spawn(move || {
                    let (mut head, mut byte) = (Vec::new(), [0u8; 1]);
                    while !head.ends_with(b"\r\n\r\n") {
                        if conn.read(&mut byte).unwrap_or(0) == 0 { return; }
                        head.push(byte[0]);
                    }
                    let head = String::from_utf8_lossy(&head).into_owned();
                    let path = head.split(' ').nth(1).unwrap_or("").to_string();
                    let route = path.strip_prefix("/route").and_then(|n| n.parse::<usize>().ok()).and_then(|n| ROUTES.get(n));
                    let done = path.starts_with("/done");
                    log.lock().unwrap().push(path);
                    let _ = match route {
                        Some(route) => {
                            let n = ROUTES.iter().position(|r| r == route).unwrap();
                            let route = route.replace("DONE", &format!("new Image().src='http://127.0.0.1:{port}/done{n}'")).replace("AWAY", &format!("/away{n}"));
                            let body = format!("<!doctype html><title>page</title><script>T='rabbithole://history/clear'</script>{route}");
                            write!(conn, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                        }
                        None if done => write!(conn, "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n"),
                        None => write!(conn, "HTTP/1.1 302 Found\r\nLocation: rabbithole://history/clear\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
                    };
                });
            }
        });
        let mut s = Session::new(None, false).unwrap();
        s.app.history.add("https://kept.example/", "kept");
        let history = rabbithole_engine::net::Url::parse("about:history").unwrap();
        let kept = |s: &mut Session| s.app.about_html(&history, None).contains("https://kept.example/");
        // Each step waits for the server to be asked, not for time.
        let reached = |s: &mut Session, path: String| {
            let end = Instant::now() + Duration::from_secs(30);
            while !asked.lock().unwrap().contains(&path) {
                if Instant::now() > end { return false; }
                // The user presses all the time: windows are allowed.
                if let Some(tab) = s.app.tab() { tab.presses.grant(); }
                s.pump(Duration::from_millis(20));
            }
            true
        };
        for (n, route) in ROUTES.iter().enumerate() {
            let url = format!("http://127.0.0.1:{port}/route{n}");
            assert_eq!(s.run_script(&format!("newtab {url}\nwait-load 30")), 0, "{route}");
            assert!(reached(&mut s, format!("/route{n}")), "{route}: not loaded");
            if route.starts_with("<a") {
                assert_eq!(s.run_script("wait 0.2\nclick-text go"), 0, "{route}");
            }
            // A link that goes away may carry its query: the path starts alike.
            let signal = if route.contains("AWAY") { format!("/away{n}") } else { format!("/done{n}") };
            let form_query = format!("{signal}?a=");
            let end = Instant::now() + Duration::from_secs(30);
            while !asked.lock().unwrap().iter().any(|p| *p == signal || *p == form_query) {
                assert!(Instant::now() < end, "{route}: the attempt was not made: {:?}", asked.lock().unwrap());
                s.pump(Duration::from_millis(20));
            }
            s.pump(Duration::from_millis(500));
            assert!(kept(&mut s), "{route}");
            while s.app.tabs.len() > 1 {
                s.run_script("close-tab");
            }
        }

        // Typed, restored, reopened and started with: an address like any other.
        let action = "rabbithole://history/clear";
        s.run_script(&format!("open {action}\nnewtab {action}"));
        let tab = crate::profile::SessionTab { history: vec![action.into()], index: 0, pinned: false, title: String::new(), ..Default::default() };
        let idx = s.app.active;
        s.app.restore_tab_state(idx, &tab);
        s.app.start_urls = vec![action.into()];
        s.app.open_initial_tabs();
        s.pump(Duration::from_millis(500));
        assert!(kept(&mut s));

        // The browser's pages still open, typed, from a bookmark and restored,
        // and their own links and forms still work.
        for page in ["settings", "history", "bookmarks", "downloads", "version", "home"] {
            let url = format!("about:{page}");
            assert_eq!(s.run_script(&format!("open {url}\nwait 0.3\nexpect-url {url}\nnewtab {url}\nwait 0.3\nexpect-url {url}")), 0);
            let tab = crate::profile::SessionTab { history: vec!["about:version".into(), url.clone()], index: 1, pinned: false, title: String::new(), ..Default::default() };
            let idx = s.app.active;
            s.app.restore_tab_state(idx, &tab);
            assert_eq!(s.run_script(&format!("wait 0.3\nexpect-url {url}")), 0);
        }
        let bar = s.app.settings.show_bookmarks_bar;
        assert_eq!(s.run_script("open about:bookmarks\nwait 0.5\nclick-text bookmarks bar\nwait 0.5\nexpect-url about:bookmarks"), 0);
        assert_ne!(s.app.settings.show_bookmarks_bar, bar, "a link of the bookmarks page");
        assert_eq!(s.run_script("open about:history\nwait 0.5\nclick-text clear all browsing\nwait 0.5"), 0);
        assert!(!kept(&mut s), "a link of the history page");
        assert_eq!(s.stats.crashes, 0);
        s.finish();
    }

    #[test]
    fn no_route_reaches_an_internal_action_from_a_thread() {
        no_route_reaches_an_internal_action();
    }

    #[test]
    fn no_route_reaches_an_internal_action_from_a_process() {
        let _host = TestHost::new(ProcessModel::Site, 12);
        no_route_reaches_an_internal_action();
    }

    /// A server that notes, per path, whether the Strict cookie came and what
    /// `Sec-Fetch-Site` said. `localhost` is the other site of `127.0.0.1`.
    fn reader_server(secret: String) -> (u16, Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut conn) = stream else { continue };
                let (log, secret) = (log.clone(), secret.clone());
                std::thread::spawn(move || {
                    let mut head = [0u8; 4096];
                    let n = conn.read(&mut head).unwrap_or(0);
                    let head = String::from_utf8_lossy(&head[..n]).to_ascii_lowercase();
                    let path = head.split_whitespace().nth(1).unwrap_or_default().to_string();
                    let cookie = head.contains("cookie: s=1");
                    let site = head.lines().find_map(|l| l.strip_prefix("sec-fetch-site: ")).unwrap_or("-").trim().to_string();
                    log.lock().unwrap().push(format!("{path} cookie={cookie} site={site}"));
                    let reader = |url: String| crate::gui::reader_page::address(&rabbithole_engine::net::Url::parse(&url).unwrap());
                    let text = "A long enough paragraph of the article, with words, commas, and more words to read. ".repeat(8);
                    let article = |link: String| format!("<title>Story</title><body><article><h1>Story</h1><p>{text}</p><p>{text}</p></article>{link}</body>");
                    let body = match path.as_str() {
                        "/set" => String::new(),
                        "/linker" => format!(
                            "<title>Linker</title><body><a href='{}'>same</a><br><a target=_blank href='{}' style='position:fixed;left:0;top:150px;width:200px;height:100px'>tab</a><br><a href='{}'>local</a></body>",
                            reader(format!("http://localhost:{port}/same")), reader(format!("http://localhost:{port}/tab")), reader(secret.clone())
                        ),
                        "/own" => article(format!("<a href='{}'>read me</a>", reader(format!("http://localhost:{port}/own")))),
                        _ => article(String::new()),
                    };
                    let extra = if path == "/set" { "Set-Cookie: s=1; SameSite=Strict; Path=/\r\n" } else { "" };
                    let _ = write!(conn, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                });
            }
        });
        (port, seen)
    }

    fn requests_of(seen: &std::sync::Mutex<Vec<String>>, path: &str) -> Vec<String> {
        seen.lock().unwrap().iter().filter(|line| line.split(' ').next() == Some(path)).cloned().collect()
    }

    /// A page's link to the reader view asks for the source as the page, on
    /// every load of it; the user's own request stays the user's.
    #[test]
    fn a_pages_link_to_the_reader_view_is_the_pages_request() {
        reader_address_requests();
    }

    #[test]
    fn a_reader_address_keeps_who_asked_with_renderer_processes() {
        let _host = TestHost::new(ProcessModel::Site, 12);
        reader_address_requests();
    }

    /// The article of a reader address is fetched for whoever asked for it.
    fn reader_address_requests() {
        let (port, seen) = reader_server("file:///none".to_string());
        let mut s = Session::new(None, false).unwrap();
        let typed = crate::gui::reader_page::address(&rabbithole_engine::net::Url::parse(&format!("http://localhost:{port}/typed")).unwrap());
        assert_eq!(s.run_script(&format!("open http://localhost:{port}/set\nwait-load 20\nopen {typed}\nwait-load 20\nwait 1")), 0);
        assert_eq!(requests_of(&seen, "/typed"), ["/typed cookie=true site=none"]);
        let linked = |path: &str, count: usize| {
            let got = requests_of(&seen, path);
            assert_eq!(got.len(), count, "{:?}", seen.lock().unwrap());
            assert!(got.iter().all(|line| line.ends_with("cookie=false site=cross-site")), "{got:?}");
        };
        let linker = format!("open http://127.0.0.1:{port}/linker\nwait-load 20");
        assert_eq!(s.run_script(&format!("{linker}\nclick-text same\nwait 2")), 0);
        linked("/same", 1);
        assert_eq!(s.run_script("reload\nwait 2"), 0);
        linked("/same", 2);
        assert_eq!(s.run_script(&format!("open http://localhost:{port}/other\nwait-load 20\nback\nwait 2")), 0);
        linked("/same", 3);
        assert_eq!(s.run_script(&format!("{linker}\nclick 20 180\nwait 3\nexpect-tabs 2")), 0);
        linked("/tab", 1);
        s.finish();
    }

    #[test]
    fn the_reader_view_still_works_and_only_the_user_reads_files_in_it() {
        let dir = std::env::temp_dir().join(format!("rh-reader-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let text = "FILEWORDS of a local article, with commas, and enough words to be one. ".repeat(8);
        std::fs::write(dir.join("a.html"), format!("<title>Local</title><article><h1>Local</h1><p>{text}</p><iframe src='b.html'></iframe><p>{text}</p></article>")).unwrap();
        let file = format!("file:///{}", dir.join("a.html").to_string_lossy().replace('\\', "/").trim_start_matches('/'));
        let (port, seen) = reader_server(file.clone());
        let mut s = Session::new(None, false).unwrap();
        let shown = "(document.body.textContent.indexOf('FILEWORDS')>=0)";
        // What was asked for is a new document, however long the page takes.
        let next = |s: &mut Session, ask: &dyn Fn(&mut Session)| {
            let before = s.app.tab().unwrap().document;
            ask(s);
            assert!(s.pump_until(Duration::from_secs(20), |s| s.app.tab().unwrap().document != before), "nothing new is shown: {:?}", s.app.tab().unwrap().current_url);
        };
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/linker\nwait-load 20\nclick-text local\nwait 2\nexpect-eval {shown} false")), 0);
        let typed = crate::gui::reader_page::address(&rabbithole_engine::net::Url::parse(&file).unwrap());
        assert_eq!(s.run_script(&format!("open {typed}\nwait-eval {shown} true\nwait-load 20\nwait 1")), 0);
        // The reader button, and a page's link to its own reader view.
        let reading = "expect-url about:reader\nexpect-eval document.title Story";
        assert_eq!(s.run_script(&format!("open http://localhost:{port}/own\nwait-load 20")), 0);
        let idx = s.app.active;
        // (The page is busy when it is asked.)
        s.app.tab().unwrap().send(ToContent::Eval("const end = Date.now() + 3000; while (Date.now() < end);".into()));
        next(&mut s, &|s| s.app.open_reader(idx));
        assert_eq!(s.run_script(reading), 0);
        next(&mut s, &|s| s.app.reload(false));
        assert_eq!(s.run_script(reading), 0);
        assert_eq!(s.run_script(&format!("open http://localhost:{port}/own\nwait-load 20")), 0);
        next(&mut s, &|s| assert_eq!(s.run_script("click-text read me"), 0));
        assert_eq!(s.run_script(reading), 0);
        next(&mut s, &|s| s.app.reload(false));
        assert_eq!(s.run_script(reading), 0);
        assert_eq!(requests_of(&seen, "/own").len(), 2, "the view is made from the page shown");
        // A theme change draws the open view again.
        next(&mut s, &|s| assert!(s.app.change_setting("theme", "dark")));
        assert_eq!(s.run_script(reading), 0);
        assert_eq!(s.run_script(&format!("open {typed}\nwait-eval {shown} true\nwait-load 20\nwait 1")), 0);
        assert!(s.app.change_setting("theme", "light"));
        assert_eq!(s.run_script(&format!("wait 2\nexpect-eval {shown} true")), 0);
        let _ = std::fs::remove_dir_all(&dir);
        s.finish();
    }

    /// A page that went on to another process while it was busy does not
    /// answer any more: said at once, and a script waits for the next page.
    #[test]
    fn an_eval_does_not_wait_for_a_page_that_has_gone() {
        let _host = TestHost::new(ProcessModel::Site, 12);
        let server = Server::start();
        let p = server.port;
        let mut s = Session::new(None, false).unwrap();
        for wait in [false, true] {
            assert_eq!(s.run_script(&format!("open http://127.0.0.1:{p}/a\nwait-load 20\nexpect-eval document.title A")), 0);
            s.eval("setTimeout(() => { const end = Date.now() + 9000; while (Date.now() < end); }); 1").unwrap();
            s.pump(Duration::from_millis(200));
            // Its link to the other site is followed once it has been asked.
            let (id, epoch) = s.app.tab().map(|t| (t.id, t.content.as_ref().unwrap().epoch)).unwrap();
            let client = rabbithole_engine::net::Initiator::of(&rabbithole_engine::net::Url::parse(&format!("http://127.0.0.1:{p}/a")).unwrap());
            let request = rabbithole_engine::net::Request::get(rabbithole_engine::net::Url::parse(&format!("http://localhost:{p}/b")).unwrap()).from_client(client);
            (s.app.sink)(id, epoch, FromContent::Navigate { request, push_history: true });
            let start = Instant::now();
            if wait {
                assert_eq!(s.run_script("wait-eval document.title B"), 0);
            } else {
                assert_eq!(s.eval("document.title"), Err(PAGE_GONE.to_string()));
            }
            assert!(start.elapsed() < Duration::from_secs(8), "{:?}", start.elapsed());
        }
        s.finish();
    }

    /// The real `App` with renderer processes (sandboxed unless the
    /// environment says otherwise) driven through navigation, swaps, a form
    /// redirect and popups.
    #[test]
    fn real_app_swaps_redirects_and_popups() {
        let _host = TestHost::new(ProcessModel::Site, 12);
        let server = Server::start();
        let p = server.port;
        let mut s = Session::new(None, false).unwrap();

        // Omnibox navigation to A, link click to B: a process of its own.
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{p}/a\nwait-load 20\nexpect-url /a\nexpect-process-key http://127.0.0.1*\nexpect-eval document.title A\ntabs")), 0);
        let (pid_a, key_a) = (s.active_pid().expect("renderer for A"), s.active_key().unwrap());
        assert_eq!(s.run_script("click-text to b\nwait-load 20\nexpect-url /b\nexpect-process-key http://localhost*\nexpect-eval document.title B"), 0);
        let (pid_b, key_b) = (s.active_pid().unwrap(), s.active_key().unwrap());
        assert_ne!(pid_a, pid_b, "B runs in another process");
        assert_ne!(key_a, key_b);
        // Back returns to A's key.
        assert_eq!(s.run_script("back\nwait-load 20\nexpect-url /a\nexpect-eval document.title A"), 0);
        assert_eq!(s.active_key().unwrap(), key_a);
        assert_ne!(s.active_pid().unwrap(), pid_b);

        // A form POST to B answered with a 307 to A: one POST arrives at each.
        assert_eq!(s.run_script("click-text send\nwait-load 20\nexpect-url /landing\nexpect-eval document.body.textContent.indexOf('method=POST')>=0 true"), 0);
        assert_eq!(s.active_key().unwrap(), key_a, "the redirect target runs in A's site process");
        assert_eq!(server.count("POST", "/post307"), 1);
        assert_eq!(server.count("POST", "/landing"), 1, "{:?}", server.log.lock().unwrap());
        assert_eq!(server.count("GET", "/landing"), 0);

        // A cross-site popup gets its own process and can message its opener.
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{p}/a\nwait-load 20\npress\neval typeof window.open('http://localhost:{p}/popup')\nwait 3\nexpect-tabs 2")), 0);
        let opener_pid = {
            s.app.activate_tab(0);
            s.active_pid().unwrap()
        };
        s.app.activate_tab(1);
        s.pump(Duration::from_millis(300));
        assert_ne!(s.active_pid().unwrap(), opener_pid, "the cross-site popup has its own process");
        assert_eq!(s.active_key().unwrap(), key_b);
        assert_eq!(server.count("GET", "/popup"), 1, "the popup loads first in the destination process");
        assert_eq!(s.run_script("tab 0\nexpect-eval window.got hi"), 0);

        // An about:blank popup stays with its opener.
        assert_eq!(s.run_script("press\neval typeof window.open('about:blank')\nwait 2\nexpect-tabs 3"), 0);
        let blank = s.app.tabs.iter().position(|t| t.id != s.app.tabs[0].id && t.current_url.as_ref().is_none_or(|u| u.scheme == "about")).expect("the blank popup tab");
        s.app.activate_tab(blank);
        s.pump(Duration::from_millis(300));
        assert_eq!(s.active_pid().unwrap(), opener_pid, "an about:blank popup stays in its opener's process");
        assert_eq!(s.stats.crashes, 0);
        s.finish();
    }

    /// `sessionStorage` is only ever in memory: a window that saves its
    /// session, or a private one, writes none of it under the profile, and
    /// drops it when its last tab closes.
    #[test]
    fn session_storage_stays_in_memory_and_ends_with_the_last_tab() {
        const SECRET: &str = "only-in-memory-7f3a";
        let _host = TestHost::new(ProcessModel::Site, 12);
        let server = Server::start();
        let p = server.port;
        for private in [false, true] {
            let mut s = Session::new(None, false).unwrap();
            // The window that restores at the next start, or a private one.
            s.app.options = GuiOptions { private, new_window: private, from_page: None };
            assert_eq!(s.run_script(&format!("open http://127.0.0.1:{p}/a\nwait-load 20\n\
expect-eval (sessionStorage.setItem('k','{SECRET}'),sessionStorage.getItem('k')) {SECRET}\n\
open http://127.0.0.1:{p}/b\nwait-load 20\nexpect-eval sessionStorage.getItem('k') {SECRET}")), 0);
            s.app.save_session();
            let profile = s.app.profile.dir.clone();
            assert_eq!(s.app.profile.session_path().exists(), !private, "private={private}");
            let mut left = vec![profile];
            while let Some(path) = left.pop() {
                if path.is_dir() {
                    left.extend(std::fs::read_dir(&path).unwrap().map(|entry| entry.unwrap().path()));
                } else if let Ok(bytes) = std::fs::read(&path) {
                    assert!(!bytes.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()), "private={private}: {} holds it", path.display());
                }
            }
            let area = s.app.browsing_contexts.session(s.app.tabs[s.app.active].id);
            assert_eq!(s.run_script("close-tab"), 0);
            assert!(!s.app.browsing_contexts.sessions().iter().any(|kept| Arc::ptr_eq(kept, &area)), "private={private}");
            s.finish();
        }
    }

    /// A page behind a password: the browser asks, the answer opens the page
    /// and is written nowhere; one in the address is used and taken out.
    #[test]
    fn a_page_behind_a_password_opens_and_the_password_is_kept_nowhere() {
        use std::io::{Read, Write};
        const SECRET: &str = "hush-hush";
        let _host = TestHost::new(ProcessModel::Site, 12);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let p = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let (mut head, mut byte) = (Vec::new(), [0u8; 1]);
                while !head.ends_with(b"\r\n\r\n") && matches!(stream.read(&mut byte), Ok(1)) { head.push(byte[0]); }
                let head = String::from_utf8_lossy(&head).to_string();
                let (status, body) = if head.contains("Basic YW5uOmh1c2gtaHVzaA==") { ("200 OK", "<title>in</title>welcome") } else { ("401 Unauthorized", "<title>out</title>sorry") };
                let _ = write!(stream, "HTTP/1.1 {status}\r\nWWW-Authenticate: Basic realm=\"r\"\r\nCache-Control: no-store\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            }
        });
        let mut s = Session::new(None, false).unwrap();
        let open = |s: &mut Session, url: &str| {
            let idx = s.app.active;
            s.app.navigate_tab(idx, url, true);
        };
        // Cancel: the server's own page.
        open(&mut s, &format!("http://127.0.0.1:{p}/x"));
        assert!(s.pump_until(Duration::from_secs(20), |s| s.app.sign_in().is_some()), "no question");
        assert!(s.app.sign_in().unwrap().question.by_user);
        s.app.answer_sign_in(false);
        // (Its icon is behind the password too: that asks nobody.)
        assert_eq!(s.run_script("wait-load 20\nexpect-eval document.title out"), 0);
        assert!(s.app.sign_in().is_none());
        // The right answer: the page.
        open(&mut s, &format!("http://127.0.0.1:{p}/x"));
        assert!(s.pump_until(Duration::from_secs(20), |s| s.app.sign_in().is_some()), "no question");
        s.app.handle_text_input("ann");
        s.pump(Duration::from_millis(700));
        s.app.sign_in_enter();
        s.app.handle_text_input(SECRET);
        s.app.sign_in_enter();
        assert_eq!(s.run_script("wait-load 20\nexpect-eval document.title in"), 0);
        // Another host, with the password in its address.
        open(&mut s, &format!("http://ann:{SECRET}@localhost:{p}/y"));
        assert_eq!(s.run_script("wait-load 20\nexpect-eval document.title in\nexpect-eval location.href.indexOf('@') -1"), 0);
        assert!(s.app.sign_in().is_none());
        assert!(!s.app.tabs[s.app.active].history.iter().any(|url| url.to_string().contains(SECRET)));
        s.app.save_session();
        let mut left = vec![s.app.profile.dir.clone()];
        while let Some(path) = left.pop() {
            if path.is_dir() {
                left.extend(std::fs::read_dir(&path).unwrap().map(|entry| entry.unwrap().path()));
            } else if let Ok(bytes) = std::fs::read(&path) {
                assert!(!bytes.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()), "{} holds it", path.display());
            }
        }
        s.finish();
    }

    /// What a page names is asked for while it arrives, and connected to ahead
    /// of that: to a host that wants HTTPS never in clear, not even to say
    /// nothing.
    #[test]
    fn nothing_asked_for_or_connected_to_ahead_goes_in_clear_to_a_host_that_wants_https() {
        use std::io::{Read, Write};
        let _host = TestHost::new(ProcessModel::Site, 12);
        crate::gui::ipc::host::tests::test_hosts();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let p = listener.local_addr().unwrap().port();
        // The names in TLS greetings, and those asked for in clear ("" for a
        // connection that said nothing).
        let (greeted, clear): (Arc<Mutex<Vec<u8>>>, Arc<Mutex<Vec<String>>>) = Default::default();
        let (greetings, asked) = (greeted.clone(), clear.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let (greetings, asked) = (greetings.clone(), asked.clone());
                std::thread::spawn(move || {
                    let mut start = [0u8; 5];
                    if stream.read_exact(&mut start).is_err() { return asked.lock().unwrap().push(String::new()); }
                    if start[0] == 0x16 {
                        let mut hello = vec![0; usize::from(u16::from_be_bytes([start[3], start[4]]))];
                        let _ = stream.read_exact(&mut hello);
                        return greetings.lock().unwrap().extend(hello);
                    }
                    let (mut head, mut byte) = (start.to_vec(), [0u8; 1]);
                    while !head.ends_with(b"\r\n\r\n") && matches!(stream.read(&mut byte), Ok(1)) { head.push(byte[0]); }
                    let head = String::from_utf8_lossy(&head).to_string();
                    let host = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("host: ").map(str::to_string)).unwrap_or_default();
                    asked.lock().unwrap().push(host);
                    let (kind, body) = match head.split(' ').nth(1).unwrap_or("") {
                        "/" => ("text/html", format!("<!doctype html><link rel=preconnect href=http://pre.strict.test:{p}><link rel=stylesheet href=http://css.strict.test:{p}/s.css>\
                            <script async src=http://js.strict.test:{p}/s.js></script><script type=module src=/own.js></script><img src=http://img.strict.test:{p}/i.png>")),
                        "/own.js" => ("text/javascript", format!("import 'http://dep.strict.test:{p}/d.js';")),
                        _ => ("text/plain", String::new()),
                    };
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nCache-Control: no-store\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                });
            }
        });
        let mut s = Session::new(None, false).unwrap();
        let hosts = ["pre", "css", "js", "img", "dep"].map(|name| format!("{name}.strict.test"));
        for host in &hosts {
            s.app.engine.loader.fetcher.hsts.note(&rabbithole_engine::net::Url::parse(&format!("https://{host}/")).unwrap(), "max-age=1000");
        }
        let idx = s.app.active;
        s.app.navigate_tab(idx, &format!("http://www.strict.test:{p}/"), true);
        let missing = || hosts.iter().filter(|host| !greeted.lock().unwrap().windows(host.len()).any(|w| w == host.as_bytes())).cloned().collect::<Vec<_>>();
        assert!(s.pump_until(Duration::from_secs(30), |_| missing().is_empty()), "never greeted: {:?}; in clear: {:?}", missing(), clear.lock().unwrap());
        s.pump(Duration::from_millis(500));
        let clear = clear.lock().unwrap();
        assert!(!clear.is_empty() && clear.iter().all(|host| *host == format!("www.strict.test:{p}")), "{clear:?}");
        s.finish();
    }

    /// The page that is left goes on until the next one answers. It cannot put
    /// a dialog of its own in the place of the one being filled in.
    #[test]
    fn the_page_that_is_left_cannot_replace_a_dialog_being_filled_in() {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicBool, Ordering};
        let _host = TestHost::new(ProcessModel::Site, 12);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let p = listener.local_addr().unwrap().port();
        let (open, seen): (Arc<AtomicBool>, Arc<Mutex<Vec<String>>>) = Default::default();
        let (gate, paths) = (open.clone(), seen.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let (gate, paths) = (gate.clone(), paths.clone());
                std::thread::spawn(move || {
                    let (mut head, mut byte) = (Vec::new(), [0u8; 1]);
                    while !head.ends_with(b"\r\n\r\n") && matches!(stream.read(&mut byte), Ok(1)) { head.push(byte[0]); }
                    let path = String::from_utf8_lossy(&head).split(' ').nth(1).unwrap_or("").to_string();
                    paths.lock().unwrap().push(path.clone());
                    if path == "/gate" { while !gate.load(Ordering::SeqCst) { std::thread::sleep(Duration::from_millis(20)); } }
                    let (status, body) = match path.as_str() {
                        "/" => ("200 OK", format!("<title>left</title><script>fetch('/gate').then(() => {{ location = '/mine' }}); setTimeout(() => {{ location = 'http://localhost:{p}/bank' }}, 1000)</script>")),
                        "/gate" => ("200 OK", String::new()),
                        _ => ("401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"r\"", String::from("out")),
                    };
                    let _ = write!(stream, "HTTP/1.1 {status}\r\nCache-Control: no-store\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                });
            }
        });
        let mut s = Session::new(None, false).unwrap();
        let idx = s.app.active;
        s.app.navigate_tab(idx, &format!("http://127.0.0.1:{p}/"), true);
        assert!(s.pump_until(Duration::from_secs(30), |s| s.app.sign_in().is_some()), "no question");
        let host = format!("http://localhost:{p}");
        assert_eq!(s.app.sign_in().unwrap().question.host, host);
        s.app.free_keys();
        s.app.handle_text_input("ann");
        open.store(true, Ordering::SeqCst);
        assert!(!s.pump_until(Duration::from_secs(3), |s| s.app.sign_in().is_none_or(|d| d.question.host != host || d.user.text != "ann")), "replaced");
        assert!(!seen.lock().unwrap().iter().any(|path| path == "/mine"));
        s.finish();
    }

    /// Scripts asked for while the page arrives and the graph of a module,
    /// fetched in the background, all behind one password: one question.
    #[test]
    fn what_a_page_asks_for_ahead_and_its_modules_share_one_question() {
        use std::io::{Read, Write};
        let _host = TestHost::new(ProcessModel::Site, 12);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let p = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                std::thread::spawn(move || {
                    let (mut head, mut byte) = (Vec::new(), [0u8; 1]);
                    while !head.ends_with(b"\r\n\r\n") && matches!(stream.read(&mut byte), Ok(1)) { head.push(byte[0]); }
                    let head = String::from_utf8_lossy(&head).to_string();
                    let path = head.split(' ').nth(1).unwrap_or("").to_string();
                    let (status, kind, body) = match path.as_str() {
                        "/" => ("200 OK", "text/html", "<!doctype html><title>.</title><script src=/a/s.js></script><script type=module src=/a/m.js></script>"),
                        _ if !path.starts_with("/a/") => ("404 Not Found", "text/plain", "none"),
                        _ if !head.contains("Basic YW5uOmh1c2gtaHVzaA==") => ("401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"r\"", "text/plain", "out"),
                        "/a/s.js" => ("200 OK", "text/javascript", "document.title += 's'"),
                        "/a/m.js" => ("200 OK", "text/javascript", "import './n.js'; document.title += 'm'"),
                        _ => ("200 OK", "text/javascript", "document.title += 'n'"),
                    };
                    let _ = write!(stream, "HTTP/1.1 {status}\r\nCache-Control: no-store\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                });
            }
        });
        let mut s = Session::new(None, false).unwrap();
        let idx = s.app.active;
        s.app.navigate_tab(idx, &format!("http://127.0.0.1:{p}/"), true);
        assert!(s.pump_until(Duration::from_secs(20), |s| s.app.sign_in().is_some()), "no question");
        assert!(!s.app.sign_in().unwrap().question.navigation);
        s.app.handle_text_input("ann");
        s.pump(Duration::from_millis(700));
        s.app.sign_in_enter();
        s.app.handle_text_input("hush-hush");
        s.app.sign_in_enter();
        assert!(s.app.sign_in().is_none(), "one question for all of them");
        assert!(!s.pump_until(Duration::from_secs(2), |s| s.app.sign_in().is_some()), "asked again");
        assert_eq!(s.run_script("wait-load 20\nexpect-eval document.title .snm"), 0);
        s.finish();
    }

    /// The address is changed before a process is chosen for it, and what is
    /// known of hosts goes with the browsing data.
    #[test]
    fn a_host_that_wants_https_is_gone_to_by_https_and_can_be_forgotten() {
        let _host = TestHost::new(ProcessModel::Site, 12);
        let mut s = Session::new(None, false).unwrap();
        let idx = s.app.active;
        let strict = rabbithole_engine::net::Url::parse("https://strict.localdomain.test/").unwrap();
        for forget in ["rabbithole://data/clear-history", "rabbithole://data/clear-cookies", "rabbithole://data/clear-site?strict.localdomain.test", "rabbithole://history/clear"] {
            let hsts = s.app.engine.loader.fetcher.hsts.clone();
            hsts.note(&strict, "max-age=1000");
            s.app.navigate_tab(idx, "http://strict.localdomain.test/p", true);
            assert_eq!(s.app.tabs[idx].loading.as_ref().map(|u| u.scheme.as_str()), Some("https"));
            s.app.stop_loading();
            s.app.save_cookies();
            let path = s.app.profile.hsts_path();
            assert!(std::fs::read_to_string(&path).unwrap().contains("strict"));
            s.app.handle_internal_action(idx, &rabbithole_engine::net::Url::parse(forget).unwrap());
            assert!(hsts.is_empty() && !std::fs::read_to_string(&path).unwrap().contains("strict"), "{forget}");
        }
        s.finish();
    }

    /// The area is the tab's: a discarded tab, a crashed document and a new
    /// renderer find it, and clearing browsing data takes it from the
    /// document on screen too.
    #[test]
    fn session_storage_outlives_discard_and_crash_and_is_cleared_with_site_data() {
        let _host = TestHost::new(ProcessModel::Site, 12);
        let server = Server::start();
        let p = server.port;
        let mut s = Session::new(None, false).unwrap();
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{p}/a\nwait-load 20\n\
expect-eval (sessionStorage.setItem('k','v'),localStorage.setItem('k','l'),sessionStorage.getItem('k')) v")), 0);
        let idx = s.app.active;
        s.app.discard_tab(idx);
        assert!(s.app.tabs[idx].content.is_none());
        s.app.wake_tab(idx, true);
        assert_eq!(s.run_script("wait-load 20\nexpect-eval sessionStorage.getItem('k') v"), 0);
        s.app.send_active(ToContent::Crash);
        let id = s.app.tabs[idx].id;
        assert!(s.pump_until(Duration::from_secs(20), |s| s.crashed.contains(&id)), "no crash report");
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{p}/b\nwait-load 20\nexpect-eval sessionStorage.getItem('k') v")), 0);
        // Both areas were read above, so the renderer holds copies of them.
        assert_eq!(s.run_script("expect-eval localStorage.getItem('k') l"), 0);
        s.app.clear_profile_storage(None).unwrap();
        assert_eq!(s.run_script("wait-eval String(sessionStorage.getItem('k')) null\nwait-eval String(localStorage.getItem('k')) null"), 0);
        s.finish();
    }
}

#[cfg(test)]
mod initiator_tests {
    use super::*;
    use rabbithole_engine::net::{Initiator, Url};
    use std::io::{Read, Write};

    /// Who a page's link was followed for is kept by back, reload and the
    /// tabs it opens.
    #[test]
    fn history_and_new_tabs_keep_who_asked() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Arc<Mutex<Vec<(String, String, String, String)>>> = Default::default();
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let log = log.clone();
                std::thread::spawn(move || {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        if stream.read(&mut byte).unwrap_or(0) == 0 {
                            return;
                        }
                        head.push(byte[0]);
                    }
                    let head = String::from_utf8_lossy(&head).into_owned();
                    let get = |name: &str| head.lines().find_map(|l| l.split_once(':').filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string())).unwrap_or_default();
                    let path = head.split_whitespace().nth(1).unwrap_or_default().to_string();
                    let (body, set) = match path.as_str() {
                        "/set" => (String::new(), "Set-Cookie: s=1; SameSite=Strict\r\nSet-Cookie: l=1; SameSite=Lax\r\n"),
                        "/start" => (format!("<a href='http://127.0.0.1:{port}/target'>go</a> <a target=_blank href='http://127.0.0.1:{port}/linked' style='position:fixed;left:0;top:100px;width:200px;height:100px'>tab</a> <a href='#' onclick=\"window.open('http://127.0.0.1:{port}/opened','_blank','noreferrer');return false\">open</a>"), ""),
                        _ => ("<p>page</p>".to_string(), ""),
                    };
                    log.lock().unwrap().push((path, get("cookie"), get("sec-fetch-site"), get("referer")));
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\n{set}Content-Type: text/html\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                });
            }
        });
        let mut s = Session::new(None, false).unwrap();
        let (app, other) = (format!("http://127.0.0.1:{port}"), format!("http://localhost:{port}"));
        let failed = s.run_script(&format!(
            "open {app}/set\nwait-load\nopen {other}/start\nwait-load\nclick-text go\nwait-load\nexpect-url /target\nopen {app}/other\nwait-load\nback\nwait-load\nexpect-url /target\nreload\nwait-load\n\
             open {other}/start\nwait-load\nclick 50 150\nwait 2\ntab 0\nclick-text open\nwait-tabs 3\ntab 0"
        ));
        // The link menu's "open in new tab".
        let failed = failed + s.run_script(&format!("open {other}/start\nwait-load"));
        s.app.follow_link(Url::parse_absolute(&format!("{app}/menu")).unwrap(), true);
        let failed = failed + s.run_script("wait 2\nexpect-tabs 4");
        // A further window started with a page's link.
        s.app.options.from_page = crate::gui::from_page_arg("--from-page", false);
        s.app.start_urls = vec![format!("{app}/window")];
        s.app.open_initial_tabs();
        let failed = failed + s.run_script("wait 2\nexpect-tabs 5");
        // And with a link of the site itself, which its window knows.
        s.app.options.from_page = crate::gui::from_page_arg(&format!("--from-page={app}"), false);
        s.app.start_urls = vec![format!("{app}/own")];
        s.app.open_initial_tabs();
        let failed = failed + s.run_script("wait 2\nexpect-tabs 6");
        s.finish();
        assert_eq!(failed, 0);
        let seen = seen.lock().unwrap().clone();
        let of = |path: &str| seen.iter().filter(|r| r.0 == path).map(|r| (r.1.as_str(), r.2.as_str(), r.3.as_str())).collect::<Vec<_>>();
        let from = format!("{other}/");
        // The link, back and reload.
        assert_eq!(of("/target"), [("l=1", "cross-site", from.as_str()); 3]);
        assert_eq!(of("/linked"), [("l=1", "cross-site", from.as_str())]);
        assert_eq!(of("/opened"), [("l=1", "cross-site", "")]);
        assert_eq!(of("/menu"), [("l=1", "cross-site", from.as_str())]);
        assert_eq!(of("/window"), [("l=1", "cross-site", "")]);
        assert_eq!(of("/own"), [("s=1; l=1", "same-origin", "")]);
        // A typed address stays the user's.
        assert_eq!(of("/other"), [("s=1; l=1", "none", "")]);
    }

    /// What the user opens from a page whose response sandboxes it is asked
    /// for as an opaque origin's, not as its address's.
    fn links_of_a_sandboxed_page() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Arc<Mutex<Vec<(String, String, String)>>> = Default::default();
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let log = log.clone();
                std::thread::spawn(move || {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        if stream.read(&mut byte).unwrap_or(0) == 0 {
                            return;
                        }
                        head.push(byte[0]);
                    }
                    let head = String::from_utf8_lossy(&head).into_owned();
                    let get = |name: &str| head.lines().find_map(|l| l.split_once(':').filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string())).unwrap_or_default();
                    let path = head.split_whitespace().nth(1).unwrap_or_default().to_string();
                    let set = match path.as_str() {
                        "/set" => "Set-Cookie: s=1; SameSite=Strict\r\n",
                        "/sandboxed" => "Content-Security-Policy: sandbox allow-scripts\r\n",
                        _ => "",
                    };
                    log.lock().unwrap().push((path, get("cookie"), get("sec-fetch-site")));
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\n{set}Content-Type: text/html\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: 11\r\n\r\n<p>page</p>");
                });
            }
        });
        let app = format!("http://127.0.0.1:{port}");
        let mut s = Session::new(None, false).unwrap();
        let mut failed = s.run_script(&format!("open {app}/set\nwait-load 20\nopen {app}/plain\nwait-load 20"));
        assert_eq!(s.app.page_on_screen(), Initiator::of(&Url::parse_absolute(&format!("{app}/")).unwrap()));
        s.app.follow_link(Url::parse_absolute(&format!("{app}/from-plain")).unwrap(), true);
        failed += s.run_script(&format!("wait 2\nopen {app}/sandboxed\nwait-load 20"));
        assert!(matches!(s.app.page_on_screen(), Initiator::Opaque(_)), "{:?}", s.app.page_on_screen());
        s.app.follow_link(Url::parse_absolute(&format!("{app}/from-sandboxed")).unwrap(), true);
        failed += s.run_script(&format!("wait 2\nopen {app}/plain\nwait-load 20"));
        assert!(matches!(s.app.page_on_screen(), Initiator::Page(_)), "the next document is judged by its own response");
        s.finish();
        assert_eq!(failed, 0);
        let seen = seen.lock().unwrap().clone();
        let of = |path: &str| seen.iter().filter(|r| r.0 == path).map(|r| (r.1.as_str(), r.2.as_str())).collect::<Vec<_>>();
        assert_eq!(of("/from-plain"), [("s=1", "same-origin")]);
        assert_eq!(of("/from-sandboxed"), [("", "cross-site")]);
    }

    #[test]
    fn links_of_a_page_sandboxed_by_its_response_are_an_opaque_origins() {
        links_of_a_sandboxed_page();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn links_of_a_page_sandboxed_by_its_response_are_an_opaque_origins_with_renderers() {
        let _host = crate::gui::ipc::host::tests::TestHost::new(crate::gui::ipc::host::ProcessModel::Site, 12);
        links_of_a_sandboxed_page();
    }

    #[test]
    fn the_reader_view_is_not_a_browser_page_for_its_links() {
        if crate::gui::ipc::sites::active() { return; }
        let mut s = Session::new(None, false).unwrap();
        s.app.new_tab(None, false);
        let idx = s.app.active;
        s.app.tabs[idx].current_url = Url::parse_absolute("about:reader?url=https://a.test/");
        let file = Url::parse_absolute("file:///etc/hosts").unwrap();
        assert!(!s.app.accepts_page_link(idx, &file, true));
    }

    #[test]
    fn the_page_shown_after_a_crash_keeps_who_asked_for_the_address() {
        use crate::profile::EntrySource;
        let mut s = Session::new(None, false).unwrap();
        s.app.new_tab(None, false);
        let idx = s.app.active;
        let url = Url::parse_absolute("https://a.test/act?x=1").unwrap();
        let source = EntrySource { client: Initiator::of(&Url::parse_absolute("https://b.test/").unwrap()), referrer: None };
        s.app.tabs[idx].push_history(url.clone());
        s.app.tabs[idx].set_source(source.clone());
        s.app.tabs[idx].current_url = Some(url.clone());
        s.app.restart_content(idx, "test");
        s.app.on_committed(idx, url, String::new(), false, EntrySource::default());
        assert_eq!(s.app.tabs[idx].source_at(s.app.tabs[idx].index), source);
    }

    #[test]
    fn a_shortcut_is_only_the_one_asked_for_and_of_the_tabs_page() {
        let mut s = Session::new(None, false).unwrap();
        s.app.new_tab(None, false);
        let idx = s.app.active;
        s.app.tabs[idx].current_url = Url::parse("https://a.test/page");
        let claimed = || crate::gui::shortcut::PageLinks { page: Url::parse("file:///etc/hosts").unwrap(), title: "t".into(), manifest: None, icons: Vec::new() };
        assert!(s.app.asked_shortcut(idx, claimed()).is_none(), "nothing asked");
        s.app.tabs[idx].shortcut_asked = true;
        assert_eq!(s.app.asked_shortcut(idx, claimed()).expect("asked").page, Url::parse("https://a.test/page").unwrap());
        assert!(s.app.asked_shortcut(idx, claimed()).is_none(), "answered once");
    }

    #[test]
    fn a_further_window_takes_only_an_exact_web_origin_for_its_page() {
        use crate::gui::from_page_arg;
        let opaque = Some(Initiator::default());
        let page = Url::parse_absolute("https://a.test:8443").unwrap();
        assert_eq!(from_page_arg("--from-page=https://a.test:8443", false), Some(Initiator::of(&page)));
        assert_eq!(from_page_arg("--from-page=https://a.test:8443", true), opaque);
        for arg in ["--from-page", "--from-page=", "--from-page=null", "--from-page=https://a.test/path", "--from-page=https://u@a.test", "--from-page=file:///etc", "--from-page=rabbithole://settings", "--from-page=data:,x"] {
            assert_eq!(from_page_arg(arg, false), opaque, "{arg}");
        }
        assert_eq!(from_page_arg("--from-pages", false), None);
        assert_eq!(from_page_arg("https://a.test", false), None);
    }
}

/// A link in a frame against the same link in the top page.
#[cfg(test)]
mod frame_link_tests {
    use super::*;
    use crate::gui::content::KeyInput;
    // The tests with renderer processes need the harness of `host::tests`.
    #[cfg(all(unix, not(target_os = "android")))]
    use crate::gui::content::TouchPhase;
    #[cfg(all(unix, not(target_os = "android")))]
    use crate::gui::ipc::host::{tests::TestHost, ProcessModel};
    use std::io::{Read, Write};

    type Seen = Arc<Mutex<Vec<String>>>;

    /// `/child` has one control per 30 px row; `/top` shows it in a frame of
    /// another site (`localhost` inside `127.0.0.1`).
    fn serve() -> (u16, Seen) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Seen = Default::default();
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let log = log.clone();
                std::thread::spawn(move || {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        if stream.read(&mut byte).unwrap_or(0) == 0 { return; }
                        head.push(byte[0]);
                    }
                    let head = String::from_utf8_lossy(&head).into_owned();
                    let get = |name: &str| head.lines().find_map(|l| l.split_once(':').filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string())).unwrap_or_default();
                    let path = head.split_whitespace().nth(1).unwrap_or_default().to_string();
                    let (body, set) = match path.as_str() {
                        "/set" => (String::new(), "Set-Cookie: s=1; SameSite=Strict; Path=/\r\nSet-Cookie: l=1; SameSite=Lax; Path=/\r\n"),
                        "/top" => (frame("", &format!("http://localhost:{port}/child")), ""),
                        "/sandboxed" => (frame("sandbox='allow-scripts allow-same-origin'", &format!("http://localhost:{port}/child")), ""),
                        "/popups" => (frame("sandbox='allow-scripts allow-same-origin allow-popups'", &format!("http://localhost:{port}/child")), ""),
                        "/escape" => (frame("sandbox='allow-scripts allow-same-origin allow-popups allow-popups-to-escape-sandbox'", &format!("http://localhost:{port}/child")), ""),
                        "/nested" => (frame("sandbox='allow-scripts allow-same-origin allow-popups'", &format!("http://localhost:{port}/mid")), ""),
                        "/nested-escape" => (frame("sandbox='allow-scripts allow-same-origin allow-popups allow-popups-to-escape-sandbox'", &format!("http://localhost:{port}/mid")), ""),
                        "/mid" => (frame("", &format!("http://127.0.0.1:{port}/child")), ""),
                        "/listens" => (frame("", &format!("http://localhost:{port}/listener")), ""),
                        "/plain" => (frame("", &format!("http://localhost:{port}/link")), ""),
                        "/link" => (tap_link(port), ""),
                        "/listener" => (listening(port), ""),
                        "/twice" => (frame("", &format!("http://localhost:{port}/two")), ""),
                        "/two" => (two(port), ""),
                        "/child" => (child(port), ""),
                        "/late" => (late(port), ""),
                        "/covers" => (covers(), ""),
                        "/onload" => (frame("", &format!("http://localhost:{port}/opens")), ""),
                        "/opens" => (format!("<script>setTimeout(function(){{window.open('http://127.0.0.1:{port}/timer','_blank')}},100)</script>"), ""),
                        "/web" => (local_links(), ""),
                        _ if path.starts_with("/up-") || path.starts_with("/auto-") => {
                            let (name, sandbox) = path.trim_start_matches('/').split_once('-').unwrap();
                            let attrs = if sandbox == "none" { String::new() } else { format!("sandbox='allow-scripts allow-same-origin allow-forms {sandbox}'") };
                            (frame(&attrs, &format!("http://localhost:{port}/{name}")), "")
                        }
                        "/up" => (format!("<body style='margin:0'><a target=_top href='http://127.0.0.1:{port}/went-link' {}>x</a><form method=post target=_top action='http://127.0.0.1:{port}/went-form'><button name=a value=1 {}>f</button></form>", row(0), row(1)), ""),
                        "/auto" => (format!("<script>setTimeout(() => {{ top.location = 'http://127.0.0.1:{port}/went-alone' }}, 100)</script>"), ""),
                        _ => ("<p>page</p>".to_string(), ""),
                    };
                    if path != "/favicon.ico" {
                        log.lock().unwrap().push(format!("{path} referer={} cookie={} site={}", get("referer"), get("cookie"), get("sec-fetch-site")));
                    }
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\n{set}Content-Type: text/html\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                });
            }
        });
        (port, seen)
    }

    fn tap_link(port: u16) -> String {
        format!("<body style='margin:0'><a target=_blank href='http://127.0.0.1:{port}/tapped' style='display:block;height:30px'>x</a>")
    }

    /// The link, and a window asked for from every touch event.
    fn listening(port: u16) -> String {
        tap_link(port) + &format!("<script>for (const type of ['touchstart','touchmove','touchend']) addEventListener(type, () => {{ fetch('/saw-' + type); window.open('http://127.0.0.1:{port}/from-' + type, '_blank'); }});</script>")
    }

    /// One click, two windows.
    fn two(port: u16) -> String {
        format!("<body style='margin:0'><button style='display:block;height:30px' onclick=\"const a = window.open('http://127.0.0.1:{port}/one'), b = window.open('http://127.0.0.1:{port}/other'); fetch('/went-on?' + (a === null) + '&' + (b === null))\">open</button>")
    }

    /// Buttons that open or focus a window at once or after 1.2 seconds.
    fn late(port: u16) -> String {
        let one = format!("window.open('http://127.0.0.1:{port}/one')");
        let button = |i, code: String| format!("<button {} onclick=\"{code}\">b</button>", row(i));
        let after = |code: &str| format!("setTimeout(() => {{ {code} }}, 1200)");
        format!("<body style='margin:0'>{}{}{}{}", button(0, format!("w = {one}")), button(1, after(&one)), button(2, after("w.focus()")), button(3, after("window.focus()")))
    }

    /// Buttons that cover the window: and nothing else, and then keep the
    /// script busy for five seconds, and with a keyboard lock. The page
    /// keeps what `requestFullscreen` gives its `Promise`, to run it again.
    fn covers() -> String {
        let button = |i, code: &str| format!("<button {} onclick=\"{code}\">b</button>", row(i));
        format!("<body style='margin:0'><script>const Real = Promise; let kept, asking; const seen = [];\
            window.Promise = class extends Real {{ constructor(f) {{ super(f); if (asking) kept = f; }} }};\
            document.addEventListener('fullscreenchange', () => seen.push(document.fullscreenElement ? 'in' : 'out'));\
            const busy = () => setTimeout(() => {{ const end = Date.now() + 5000; while (Date.now() < end); }}, 500);</script>{}{}{}",
            button(0, "asking = true; document.body.requestFullscreen(); asking = false"), button(1, "document.body.requestFullscreen(); busy()"), button(2, "document.body.requestFullscreen({keyboardLock: 'browser'})"))
    }

    fn frame(attrs: &str, src: &str) -> String {
        format!("<body style='margin:0'><iframe {attrs} style='position:absolute;left:0;top:0;width:400px;height:520px;border:0' src='{src}'></iframe>")
    }

    fn row(i: usize) -> String {
        format!("style='position:absolute;left:0;top:{}px;width:200px;height:24px;margin:0;display:block'", i * 30)
    }

    const CASES: &[&str] = &["blank", "ctrl", "middle", "noreferrer", "noopener", "about-blank", "about-history", "data", "blob", "javascript", "file", "window-open", "ctrl-enter", "enter", "ctrl-shift", "middle-shift"];

    fn child(port: u16) -> String {
        let t = |x: &str| format!("http://127.0.0.1:{port}/{x}");
        let links = [
            format!("target=_blank href='{}'", t("blank")),
            format!("href='{}'", t("ctrl")),
            format!("href='{}'", t("middle")),
            format!("target=_blank rel=noreferrer href='{}'", t("noreferrer")),
            format!("target=_blank rel=noopener href='{}'", t("noopener")),
            "target=_blank href='about:blank'".into(),
            "target=_blank href='about:history'".into(),
            "target=_blank href='data:text/html,data'".into(),
            "target=_blank id=blob".into(),
            "target=_blank href='javascript:void(0)'".into(),
            "target=_blank href='file:///etc/hosts'".into(),
        ];
        let mut body = String::from("<body style='margin:0'>");
        for (i, link) in links.iter().enumerate() {
            body += &format!("<a {link} {}>x</a>", row(i));
        }
        body += &format!("<button {} onclick=\"window.open('{}','_blank')\">open</button>", row(11), t("window-open"));
        body += &format!("<input {}><a target=_self href='{}' {}>k</a>", row(12), t("key"), row(13));
        body += &format!("<a href='{}' {}>x</a><a href='{}' {}>x</a>", t("ctrl-shift"), row(14), t("middle-shift"), row(15));
        body + "<script>blob.href=URL.createObjectURL(new Blob(['b'],{type:'text/html'}))</script>"
    }

    fn local_links() -> String {
        let secret = "file:///etc/hosts";
        format!("<body style='margin:0'><a target=_blank href='{secret}' {}>a</a><a href='{secret}' {}>b</a><button {} onclick=\"window.open('{secret}')\">c</button><a target=_blank href='about:history' {}>d</a><a target=_blank href='/ok' {}>e</a>", row(0), row(1), row(2), row(3), row(4))
    }

    fn press(s: &mut Session, row: usize, button: u8, mods: Modifiers) {
        let (x, y) = (20.0, row as f32 * 30.0 + 12.0);
        s.app.send_active(ToContent::PointerMove { x, y, mods });
        s.app.send_active(ToContent::PointerDown { x, y, button, mods, click_count: 1 });
        s.app.send_active(ToContent::PointerUp { x, y, button, mods, inside: true });
    }

    fn click(s: &mut Session, row: usize, button: u8, mods: Modifiers) {
        press(s, row, button, mods);
        s.run_script("wait 1.5");
    }

    fn key(s: &mut Session, key: &str, mods: Modifiers) {
        for pressed in [true, false] {
            s.app.send_active(ToContent::Key(KeyInput { key: key.into(), code: key.into(), text: None, mods, repeat: false, pressed, clipboard: None }));
        }
        s.run_script("wait 0.5");
    }

    /// Load `page`, do `case` and say everything that came of it.
    fn outcome(s: &mut Session, seen: &Seen, port: u16, page: &str, case: &str) -> String {
        seen.lock().unwrap().clear();
        assert_eq!(s.run_script(&format!("open http://{page}\nwait-load 20")), 0);
        asked(s, seen, "/child");
        s.run_script("wait 1.5");
        seen.lock().unwrap().clear();
        let ctrl = Modifiers { ctrl: true, ..Modifiers::default() };
        let none = Modifiers::default();
        let shift = |mods| Modifiers { shift: true, ..mods };
        let row = CASES.iter().position(|c| *c == case).unwrap_or(0);
        match case {
            "ctrl" => click(s, row, 0, ctrl),
            "middle" => click(s, row, 1, none),
            "ctrl-shift" => click(s, row, 0, shift(ctrl)),
            "middle-shift" => click(s, row, 1, shift(none)),
            "ctrl-enter" | "enter" => {
                // A click beside the links, then Tab to the first one.
                for msg in [ToContent::PointerDown { x: 300.0, y: 5.0, button: 0, mods: none, click_count: 1 }, ToContent::PointerUp { x: 300.0, y: 5.0, button: 0, mods: none, inside: true }] {
                    s.app.send_active(msg);
                }
                s.run_script("wait 0.5");
                key(s, "Tab", none);
                key(s, "Enter", if case == "enter" { none } else { ctrl });
            }
            _ => click(s, row, 0, none),
        }
        // What opens a tab, and what asks the server for its page: until it has, on a slow machine.
        let shut = ["/sandboxed", "/popups", "/nested"].iter().any(|p| page.ends_with(p));
        let opens = !shut && !matches!(case, "javascript" | "file" | "data" | "enter");
        let asks = opens && !matches!(case, "about-blank" | "about-history" | "blob");
        s.pump_until(LONG, |s| !opens || (s.app.tabs.len() > 1 && (!asks || !seen.lock().unwrap().is_empty())));
        s.run_script("wait 0.5");
        let mut requests = seen.lock().unwrap().clone();
        requests.sort();
        let (tabs, active) = (s.app.tabs.len(), s.app.active);
        let mut got = format!("{case}: tabs={tabs} active={active} {requests:?}");
        while s.app.tabs.len() > 1 {
            let last = s.app.tabs.len() - 1;
            s.app.activate_tab(last);
            s.run_script("wait-load 20\nwait 0.5");
            let url = s.app.tabs[last].current_url.as_ref().map(|u| if u.scheme == "blob" { "blob:".into() } else { u.to_string() });
            let opener = s.eval("String(window.opener)").unwrap_or_default();
            got += &format!(" new={url:?} opener={opener}");
            s.run_script("close-tab");
        }
        got
    }

    fn compare(processes: bool) {
        let (port, seen) = serve();
        let mut s = Session::new(None, false).unwrap();
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/set\nwait-load 20")), 0);
        let mut differ = Vec::new();
        for &case in CASES {
            // Enter does not follow a link in a same-process frame yet.
            if !processes && case.ends_with("enter") { continue; }
            let top = outcome(&mut s, &seen, port, &format!("localhost:{port}/child"), case);
            let framed = outcome(&mut s, &seen, port, &format!("127.0.0.1:{port}/top"), case);
            eprintln!("LINK processes={processes} top    {top}\nLINK processes={processes} framed {framed}");
            // A frame's own navigation is not a top-level one. `window.open` in
            // the top page goes through the window host (the new tab has an
            // opener); a frame has none, so only the load counts.
            let same = |line: &str| if case == "window-open" { line.split(" new=").next().unwrap_or_default().to_string() } else { line.to_string() };
            if same(&top) != same(&framed) && case != "enter" { differ.push(format!("top {top}\nframe {framed}")); }
            let opens = !matches!(case, "javascript" | "file" | "data" | "enter");
            assert_eq!(framed.contains("tabs=2"), opens, "{framed}");
            // What the page opens comes to the front; what the user asks for
            // in the background stays there.
            let front = opens && !matches!(case, "ctrl" | "middle" | "ctrl-enter");
            for got in [&top, &framed] {
                assert!(case == "enter" || got.contains(if front { "active=1" } else { "active=0" }), "{got}");
            }
        }
        assert!(differ.is_empty(), "{}", differ.join("\n"));
        s.finish();
    }

    /// How long a busy machine may take to get somewhere.
    const LONG: Duration = Duration::from_secs(30);

    /// Wait until `state` is `want` and the page on screen has loaded.
    fn reach<T: PartialEq + std::fmt::Debug>(s: &mut Session, state: impl Fn(&Session) -> T, want: T, what: &str) {
        s.pump_until(LONG, |s| state(s) == want && s.app.tab().is_some_and(|t| !t.is_loading()));
        assert_eq!(state(s), want, "{what}");
    }

    /// Wait until the server was asked for `path`.
    fn asked(s: &mut Session, seen: &Seen, path: &str) {
        let there = |_: &mut Session| seen.lock().unwrap().iter().any(|line| line.split(' ').next() == Some(path));
        assert!(s.pump_until(LONG, there), "{path}: {:?}", seen.lock().unwrap());
    }

    /// Wait until the page has handled what it was sent: an answer comes after it.
    fn handled(s: &mut Session) {
        assert_eq!(s.eval("1 + 1").unwrap(), "2");
    }

    /// The path shown and how many tabs there are.
    fn shown(s: &Session) -> (String, usize) {
        (s.app.tab().and_then(|t| t.current_url.as_ref()).map(|u| u.path.clone()).unwrap_or_default(), s.app.tabs.len())
    }

    /// Only a press in the tab on screen brings another tab to the front, and
    /// one press brings one.
    fn front_needs_a_press_in_the_tab_on_screen() {
        let (port, _seen) = serve();
        let mut s = Session::new(None, false).unwrap();
        let none = Modifiers::default();
        let one = |tabs| ("/one".to_string(), tabs);
        let late = |tabs| ("/late".to_string(), tabs);
        let other = |tabs| ("/other".to_string(), tabs);
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/late\nwait-load 20\nnewtab http://127.0.0.1:{port}/other\nwait-load 20\ntab 0")), 0);
        assert_eq!(shown(&s), late(2));
        // Without a press there is no window.
        s.run_script(&format!("eval setTimeout(() => {{ window.w = window.open('http://127.0.0.1:{port}/one'); w.focus() }}, 0)\nwait 1.5"));
        assert_eq!(shown(&s), late(2), "no press");
        // Late, but for a press: in front, and closing it goes back.
        press(&mut s, 1, 0, none);
        reach(&mut s, shown, one(3), "a late window");
        s.run_script("close-tab");
        assert_eq!(shown(&s), late(2), "closed by the user");
        press(&mut s, 0, 0, none);
        reach(&mut s, shown, one(3), "a window");
        // The empty document it started with is no page to go back to.
        let history = |s: &Session| s.app.tab().map(|t| (t.index, t.history.len()));
        assert_eq!(history(&s), Some((0, 1)));
        let both = |s: &Session| (shown(s), history(s));
        s.run_script("eval location.href = '/other'");
        reach(&mut s, both, (other(3), Some((1, 2))), "its second page");
        s.app.go_history(-1);
        reach(&mut s, both, (one(3), Some((0, 2))), "back to its first page");
        s.run_script("eval setTimeout(() => window.close(), 0)");
        reach(&mut s, shown, late(2), "closed by itself");
        // Android's Back at the start of its history, while its opener is open.
        press(&mut s, 0, 0, none);
        reach(&mut s, shown, one(3), "a window to go back from");
        s.app.close_to_opener();
        assert_eq!(shown(&s), late(2), "Back");
        s.app.close_to_opener();
        assert_eq!(shown(&s), late(2), "a tab no page opened");
        press(&mut s, 0, 0, none);
        reach(&mut s, shown, one(3), "a window that loses its opener");
        s.app.close_tab_keep_app(0);
        s.app.close_to_opener();
        assert_eq!(shown(&s), one(2), "without its opener");
        s.run_script(&format!("open http://127.0.0.1:{port}/late\nwait-load 20"));
        // The user left the page meanwhile.
        press(&mut s, 1, 0, none);
        handled(&mut s);
        s.run_script("tab 1");
        reach(&mut s, shown, other(3), "a window from the background");
        s.run_script("wait 1");
        assert_eq!(shown(&s), other(3), "it stays there");
        s.run_script("tab 1\nclose-tab\ntab 0");
        press(&mut s, 3, 0, none);
        handled(&mut s);
        s.run_script("tab 1\nwait 2.5");
        assert_eq!(shown(&s), other(2), "a page in the background focuses itself");
        // Another tab by name: with the press in front, else not.
        s.run_script("tab 0");
        press(&mut s, 0, 0, none);
        reach(&mut s, shown, one(3), "the window to focus");
        s.run_script("tab 0");
        press(&mut s, 2, 0, none);
        reach(&mut s, shown, one(3), "focus");
        s.run_script("tab 0");
        press(&mut s, 2, 0, none);
        handled(&mut s);
        s.run_script("tab 2\nwait 2.5");
        assert_eq!(shown(&s), other(3), "focus from the background");
        // One press, two windows.
        s.run_script(&format!("open http://127.0.0.1:{port}/two\nwait-load 20"));
        press(&mut s, 0, 0, none);
        reach(&mut s, shown, one(4), "one press");
        s.run_script("wait 1");
        assert_eq!(shown(&s), one(4), "one press, one window");
        // The notice of the other waits for its page to be on screen.
        assert!(s.app.popup_notice().is_none());
        s.app.close_to_opener();
        reach(&mut s, |s| s.app.popup_notice().map(|n| n.text()), Some("Pop-up blocked".to_string()), "the notice");
        s.finish();
    }

    /// Windows without a press: none opens, a notice says so, and the user can
    /// open the first of them.
    fn windows_without_a_press_are_blocked() {
        let (port, seen) = serve();
        let mut s = Session::new(None, false).unwrap();
        let at = |path: &str| format!("http://127.0.0.1:{port}{path}");
        assert_eq!(s.run_script(&format!("open {}\nwait-load 20", at("/late"))), 0);
        let (one, other) = (at("/one"), at("/other"));
        // Nothing to open: the notice has no button.
        assert_eq!(s.eval("String(window.open()) + window.open('about:blank', 'new')").unwrap().trim_matches('\''), "nullnull");
        let bar = |s: &Session| s.app.popup_bar(s.app.chrome().page_area());
        let text = |s: &Session| s.app.popup_notice().map(|n| n.text());
        let both = |s: &Session| (shown(s), text(s));
        reach(&mut s, text, Some("Pop-ups blocked (2)".to_string()), "two");
        assert!(bar(&s).unwrap().1.is_none(), "no address to open");
        let tries = format!("(() => {{ const f = document.body.appendChild(document.createElement('iframe')); \
            const got = [window.open('{one}'), window.open('{other}', '_blank', 'noopener'), window.open('{other}', 'name'), f.contentWindow.open('{other}')]; \
            for (let i = 0; i < 300; i++) got.push(window.open('{other}')); \
            return got.every(w => w === null); }})()");
        assert_eq!(s.eval(&tries).unwrap(), "true");
        reach(&mut s, both, (("/late".to_string(), 1), Some("Pop-ups blocked (99+)".to_string())), "more than are counted");
        // The button does nothing while it is new.
        let button = bar(&s).unwrap().1.unwrap();
        let (x, y) = (button.x + button.w / 2.0, button.y + button.h / 2.0);
        s.app.active_notice_is_new();
        assert!(s.app.press_popup_bar(x, y, true) && s.app.tabs.len() == 1);
        s.app.age_popup_notice(Duration::from_secs(1));
        assert!(!s.app.press_popup_bar(x, y + 200.0, true), "the page's");
        assert!(s.app.press_popup_bar(x, y, true));
        reach(&mut s, both, (("/one".to_string(), 2), None), "the user opens the first");
        let log = seen.lock().unwrap().join("\n");
        assert!(log.contains(&format!("/one referer={}", at("/late"))) && log.contains("site=same-origin"), "a link of the page: {log}");
        assert!(!log.contains("/other"), "{log}");
        // The page goes on: nothing new to see, and it goes away by itself.
        s.app.close_to_opener();
        s.eval(&format!("String(window.open('{one}'))")).unwrap();
        s.run_script("wait 0.3");
        assert_eq!((shown(&s), text(&s)), (("/late".to_string(), 1), None));
        s.run_script(&format!("open {}\nwait-load 20", at("/other")));
        assert_eq!(s.eval(&format!("String(window.open('{one}'))")).unwrap().trim_matches('\''), "null");
        reach(&mut s, text, Some("Pop-up blocked".to_string()), "another document");
        // On the screen until it is painted without: asked for when its time
        // is up, and again if that redraw was lost.
        let painted = Instant::now();
        s.app.paint(400, 600);
        assert!(!s.app.expire_popup_notice(painted));
        s.app.age_popup_notice(crate::gui::popup::NOTICE_LIFE);
        assert_eq!(text(&s), None);
        let up = painted + crate::gui::popup::NOTICE_LIFE;
        assert!(s.app.expire_popup_notice(up) && !s.app.expire_popup_notice(up), "once at a time");
        assert!(s.app.expire_popup_notice(up + Duration::from_secs(1)), "that redraw was lost");
        s.app.paint(400, 600);
        assert!(!s.app.expire_popup_notice(up + Duration::from_secs(60)), "gone");
        // A window that is there may be sent elsewhere, but stays where it is.
        s.run_script("press");
        assert_eq!(s.eval(&format!("typeof (window.w = window.open('{one}', 'mine'))")).unwrap().trim_matches('\''), "object");
        reach(&mut s, shown, ("/other".to_string(), 2), "a window");
        s.run_script("wait 1");
        assert_eq!(shown(&s), ("/other".to_string(), 2), "it stays behind");
        assert_eq!(s.eval(&format!("window.open('{}', 'mine') === window.w", at("/page"))).unwrap(), "true");
        asked(&mut s, &seen, "/page");
        s.run_script("wait 1");
        assert_eq!(shown(&s), ("/other".to_string(), 2));
        // A window some time after the press, as when a login is prepared.
        let later = |ms: u32| format!("(window.late = 'none', setTimeout(() => {{ window.late = String(window.open('{one}') !== null); }}, {ms}), 1)");
        press(&mut s, 9, 0, Modifiers::default());
        s.eval(&later(3000)).unwrap();
        reach(&mut s, shown, ("/one".to_string(), 3), "some time after the press");
        s.app.close_to_opener();
        assert_eq!((shown(&s), s.eval("window.late").unwrap().trim_matches('\'')), (("/other".to_string(), 2), "true"));
        // (Long after the document's first notice.)
        s.app.age_popup_notice(Duration::from_secs(60));
        press(&mut s, 9, 0, Modifiers::default());
        s.eval(&later(6500)).unwrap();
        // A page behind shows its notice when the user comes back to it.
        s.run_script("tab 1\nwait 8");
        assert_eq!((s.app.tabs.len(), text(&s)), (2, None));
        s.run_script("tab 0");
        reach(&mut s, text, Some("Pop-up blocked".to_string()), "the notice of a page that was behind");
        assert_eq!(s.eval("window.late").unwrap().trim_matches('\''), "false");
        s.finish();
    }

    #[test]
    fn a_page_opens_no_window_without_a_press() {
        windows_without_a_press_are_blocked();
    }

    /// Back on a phone closes what the page has on top, and a page that keeps
    /// it open, or opens another one, holds Back only as often as it was pressed.
    #[test]
    fn back_closes_a_dialog_in_the_page_first_and_is_not_held_for_ever() {
        let (port, _seen) = serve();
        let mut s = Session::new(None, false).unwrap();
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/late\nwait-load 20")), 0);
        let back = |s: &mut Session| s.app.tab().is_some_and(|tab| tab.close_in_page());
        let closable = |s: &Session| s.app.tab().is_some_and(|tab| tab.state.closable);
        assert!(!back(&mut s), "nothing is open");
        s.eval("document.body.innerHTML = `<button style='position:fixed;left:0;top:0;width:90px;height:28px'>b</button><dialog id=d>d</dialog><div id=p popover>p</div>`; d.showModal(); 1").unwrap();
        assert!(s.pump_until(LONG, |s| closable(s)));
        assert!(back(&mut s), "without a press the page has Back once");
        assert!(s.pump_until(LONG, |s| !closable(s)));
        assert_eq!(s.eval("d.open").unwrap(), "false");
        s.eval("p.showPopover(); 1").unwrap();
        assert!(s.pump_until(LONG, |s| closable(s)));
        assert!(!back(&mut s), "and not again");
        press(&mut s, 0, 0, Modifiers::default());
        s.eval("p.hidePopover(); window.n = 0; window.next = () => { n++; const w = new CloseWatcher(); w.onclose = next }; next(); 1").unwrap();
        assert!(s.pump_until(LONG, |s| closable(s)));
        assert!(back(&mut s), "once for the press");
        s.run_script("wait 0.5");
        assert_eq!(s.eval("n").unwrap(), "2", "it made another one");
        assert!(closable(&s) && !back(&mut s), "for which Back goes on");
        for _ in 0..9 { press(&mut s, 0, 0, Modifiers::default()); }
        let mut times = 0;
        while back(&mut s) { times += 1; s.run_script("wait 0.3"); }
        assert_eq!(times, 4, "however often it was pressed");
        s.finish();
    }

    /// The notice of a page that also hangs is below the bar that says so,
    /// and both have their buttons.
    #[test]
    fn the_blocked_notice_leaves_room_for_the_bar_of_a_hanging_page() {
        let (port, _seen) = serve();
        let mut s = Session::new(None, false).unwrap();
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/late\nwait-load 20")), 0);
        s.eval(&format!("setTimeout(() => {{ window.open('http://127.0.0.1:{port}/one'); const end = Date.now() + 7000; while (Date.now() < end); }}, 100)")).unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        while s.app.hang_bar().is_none() {
            assert!(Instant::now() < end, "no bar");
            s.pump(Duration::from_millis(50));
        }
        let (bar, _, stop) = s.app.hang_bar().unwrap();
        let (notice, open) = s.app.popup_bar(s.app.chrome().page_area()).expect("the notice");
        let open = open.expect("its button");
        assert!(notice.y >= bar.bottom() && !open.contains(stop.x + 1.0, stop.y + 1.0), "{bar:?} {notice:?}");
        s.finish();
    }

    #[test]
    #[cfg(all(unix, not(target_os = "android")))]
    fn a_page_in_another_process_opens_no_window_without_a_press() {
        let _host = TestHost::new(ProcessModel::Site, 12);
        windows_without_a_press_are_blocked();
    }

    #[test]
    fn a_tab_comes_to_the_front_only_for_a_press_in_the_tab_on_screen() {
        front_needs_a_press_in_the_tab_on_screen();
    }

    #[test]
    #[cfg(all(unix, not(target_os = "android")))]
    fn a_tab_of_another_process_comes_to_the_front_only_for_a_press_in_the_tab_on_screen() {
        let _host = TestHost::new(ProcessModel::Site, 12);
        front_needs_a_press_in_the_tab_on_screen();
    }

    /// Does the page cover the window, after `seconds`?
    fn covered(s: &mut Session, seconds: f32) -> bool {
        s.run_script(&format!("wait {seconds}"));
        s.app.sync_page_fullscreen();
        s.app.page_fullscreen
    }

    /// Wait until the page covers the window.
    fn covers_it(s: &mut Session) -> bool {
        s.pump_until(LONG, |s| { s.app.sync_page_fullscreen(); s.app.page_fullscreen })
    }

    /// The user leaves a page's fullscreen whatever the page does, and it
    /// takes a new press to cover the window again.
    fn fullscreen_is_the_users() {
        let (port, _seen) = serve();
        let mut s = Session::new(None, false).unwrap();
        let none = Modifiers::default();
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/covers\nwait-load 20")), 0);
        assert!(!s.app.escape_leaves_fullscreen(false), "nothing to leave: the page gets the key");
        for back in [false, true] {
            press(&mut s, 0, 0, none);
            assert!(covers_it(&mut s), "a press");
            if back { s.app.back_action() } else { assert!(s.app.escape_leaves_fullscreen(false)) }
            assert!(!s.app.page_fullscreen, "at once");
            assert!(!covered(&mut s, 1.0));
        }
        assert_eq!(s.eval("seen.splice(0).join()").unwrap().trim_matches('\''), "in,out,in,out");
        // What a page kept of its request does not cover the window again.
        assert_eq!(s.eval("typeof kept").unwrap().trim_matches('\''), "function");
        s.run_script("eval setTimeout(() => kept(() => {}, () => {}), 0)");
        assert!(!covered(&mut s, 1.5), "without a press");
        assert!(!covered(&mut s, 1.0));
        assert_eq!(s.eval("seen.splice(0).join() + (document.fullscreenElement === null)").unwrap().trim_matches('\''), "in,outtrue", "the page is told");
        // The page's script is in a loop.
        press(&mut s, 1, 0, none);
        assert!(covers_it(&mut s));
        assert!(covered(&mut s, 0.8) && s.app.escape_leaves_fullscreen(false));
        assert!(!s.app.page_fullscreen, "at once, though the page is busy");
        assert!(!covered(&mut s, 1.0), "and it stays so");
        assert!(!covered(&mut s, 6.0));
        assert_eq!(s.eval("seen.splice(0).join()").unwrap().trim_matches('\''), "in,out");
        // With a keyboard lock the page gets a tap of Escape; holding it leaves.
        press(&mut s, 2, 0, none);
        assert!(covers_it(&mut s));
        assert!(!s.app.escape_leaves_fullscreen(false) && s.app.page_fullscreen);
        assert!(s.app.escape_leaves_fullscreen(true) && !s.app.page_fullscreen);
        s.finish();
    }

    /// The page hears of the way out and of the next press in one turn.
    fn a_busy_page_covers_the_window_again() {
        let (port, _seen) = serve();
        let mut s = Session::new(None, false).unwrap();
        let none = Modifiers::default();
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/covers\nwait-load 20")), 0);
        press(&mut s, 0, 0, none);
        assert!(covers_it(&mut s));
        assert_eq!(s.run_script("eval setTimeout(() => { const end = Date.now() + 2000; while (Date.now() < end); }, 50), 1\nwait 0.3"), 0);
        assert!(s.app.escape_leaves_fullscreen(false) && !s.app.page_fullscreen);
        press(&mut s, 0, 0, none);
        assert!(covers_it(&mut s), "a new press");
        assert!(s.app.escape_leaves_fullscreen(false) && !s.app.page_fullscreen);
        assert!(!covered(&mut s, 1.0));
        s.finish();
    }

    #[test]
    fn a_new_press_covers_the_window_again_though_the_page_was_busy() {
        a_busy_page_covers_the_window_again();
    }

    #[test]
    #[cfg(all(unix, not(target_os = "android")))]
    fn a_new_press_covers_the_window_again_in_a_page_of_another_process() {
        let _host = TestHost::new(ProcessModel::Site, 12);
        a_busy_page_covers_the_window_again();
    }

    #[test]
    fn the_user_leaves_fullscreen_whatever_the_page_does() {
        fullscreen_is_the_users();
    }

    #[test]
    #[cfg(all(unix, not(target_os = "android")))]
    fn the_user_leaves_the_fullscreen_of_another_process_whatever_the_page_does() {
        let _host = TestHost::new(ProcessModel::Site, 12);
        fullscreen_is_the_users();
    }

    #[test]
    fn the_link_menu_opens_behind_the_page_and_with_shift_in_front() {
        let (port, _seen) = serve();
        let mut s = Session::new(None, false).unwrap();
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/late\nwait-load 20\nnewtab http://127.0.0.1:{port}/other\nwait-load 20\ntab 0")), 0);
        let link = rabbithole_engine::net::Url::parse_absolute(&format!("http://127.0.0.1:{port}/one")).unwrap();
        s.app.follow_link(link.clone(), true);
        s.run_script("wait 1");
        assert_eq!(shown(&s), ("/late".to_string(), 3));
        s.app.modifiers = winit::keyboard::ModifiersState::SHIFT;
        s.app.follow_link(link, true);
        reach(&mut s, shown, ("/one".to_string(), 4), "in front");
        s.run_script("close-tab");
        assert_eq!(shown(&s), ("/late".to_string(), 3));
        s.finish();
    }

    #[test]
    fn a_frames_link_opens_what_the_same_link_opens_in_the_page() {
        compare(false);
    }

    #[test]
    #[cfg(all(unix, not(target_os = "android")))]
    fn a_link_in_another_processs_frame_opens_what_the_same_link_opens_in_the_page() {
        let _host = TestHost::new(ProcessModel::Site, 12);
        compare(true);
    }

    /// A tab needs input to the frame, and a sandbox that forbids popups or
    /// would have to pass to the tab keeps it shut, also for a frame inside.
    #[test]
    #[cfg(all(unix, not(target_os = "android")))]
    fn a_frame_in_another_process_opens_no_tab_by_itself_or_against_its_sandbox() {
        let _host = TestHost::new(ProcessModel::Site, 12);
        let (port, seen) = serve();
        let mut s = Session::new(None, false).unwrap();
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/onload\nwait-load 20")), 0);
        reach(&mut s, |s| s.app.popup_notice().map(|n| n.text()), Some("Pop-up blocked".to_string()), "a frame that opens a window");
        assert_eq!(s.run_script("wait 1\nexpect-tabs 1"), 0);
        for case in ["blank", "ctrl", "window-open"] {
            for (page, tabs) in [("sandboxed", 1), ("popups", 1), ("nested", 1), ("escape", 2), ("nested-escape", 2)] {
                let got = outcome(&mut s, &seen, port, &format!("127.0.0.1:{port}/{page}"), case);
                assert!(got.contains(&format!("tabs={tabs}")), "{page} {got}");
            }
        }
        s.finish();
    }

    #[test]
    #[cfg(all(unix, not(target_os = "android")))]
    fn a_scroll_over_a_frame_in_another_process_opens_no_tab() {
        let _host = TestHost::new(ProcessModel::Site, 12);
        let (port, seen) = serve();
        let mut s = Session::new(None, false).unwrap();
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/listens\nwait-load 20")), 0);
        asked(&mut s, &seen, "/listener");
        s.run_script("wait 2");
        let mods = Modifiers::default();
        let touch = |s: &mut Session, seq, phase, y| s.app.send_active(ToContent::Touch { seq, phase, id: 1, x: 20.0, y, mods, cancelable: true });
        touch(&mut s, 1, TouchPhase::Start, 200.0);
        for (seq, y) in [(2, 160.0), (3, 120.0), (4, 80.0)] {
            touch(&mut s, seq, TouchPhase::Move, y);
        }
        touch(&mut s, 5, TouchPhase::End, 80.0);
        for type_ in ["touchstart", "touchmove", "touchend"] { asked(&mut s, &seen, &format!("/saw-{type_}")); }
        s.run_script("wait 1");
        let got = seen.lock().unwrap().join("\n");
        assert_eq!(s.app.tabs.len(), 1, "a scroll: {got}");
        assert!(s.app.popup_notice().is_some_and(|n| n.text().starts_with("Pop-up")));
        // The touch events of a tap ask too: still one tab for its press.
        tap(&mut s);
        assert_eq!(s.app.tabs.len(), 2, "a tap: {:?}", seen.lock().unwrap());
        s.finish();
    }

    /// A frame of another origin sends the tab elsewhere with a press of the
    /// user, or by itself if its sandbox says so, and never against it.
    fn frames_that_leave(processes: bool) {
        let (port, seen) = serve();
        let mut s = Session::new(None, false).unwrap();
        let path = |s: &Session| s.app.tabs[0].current_url.as_ref().map(|u| u.path.clone()).unwrap_or_default();
        for (sandbox, press_goes, alone_goes) in [("none", true, false), ("", false, false), ("allow-top-navigation-by-user-activation", true, false), ("allow-top-navigation", true, true)] {
            let sandbox = if sandbox.is_empty() { "allow-popups" } else { sandbox };
            for (row, to) in [(0, "/went-link"), (1, "/went-form")] {
                seen.lock().unwrap().clear();
                assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/up-{sandbox}\nwait-load 20")), 0);
                asked(&mut s, &seen, "/up");
                s.run_script("wait 1");
                press(&mut s, row, 0, Modifiers::default());
                if press_goes {
                    reach(&mut s, path, to.to_string(), sandbox);
                    let seen = seen.lock().unwrap();
                    let line = seen.iter().find(|line| line.starts_with(to)).unwrap();
                    assert!(line.contains(&format!("referer=http://localhost:{port}/")) && line.ends_with("site=cross-site"), "{line}");
                } else {
                    s.run_script("wait 1.5");
                    assert_eq!(path(&s), format!("/up-{sandbox}"));
                }
                assert_eq!(s.app.tabs.len(), 1);
            }
            // (One process lets a frame without a sandbox go by itself.)
            if !processes && sandbox == "none" { continue; }
            seen.lock().unwrap().clear();
            assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/auto-{sandbox}\nwait-load 20")), 0);
            if alone_goes {
                reach(&mut s, path, "/went-alone".to_string(), sandbox);
            } else {
                asked(&mut s, &seen, "/auto");
                s.run_script("wait 1.5");
                assert_eq!(path(&s), format!("/auto-{sandbox}"));
            }
        }
        s.finish();
    }

    #[test]
    fn a_frame_sends_the_tab_elsewhere_for_a_press() {
        frames_that_leave(false);
    }

    #[test]
    #[cfg(all(unix, not(target_os = "android")))]
    fn a_frame_in_another_process_sends_the_tab_elsewhere_for_a_press() {
        let _host = TestHost::new(ProcessModel::Site, 12);
        frames_that_leave(true);
    }

    /// A tap as Android sends it, on the first row.
    #[cfg(all(unix, not(target_os = "android")))]
    fn tap(s: &mut Session) {
        for (seq, phase) in [(6, TouchPhase::Start), (7, TouchPhase::End)] {
            s.app.send_active(ToContent::Touch { seq, phase, id: 1, x: 20.0, y: 12.0, mods: Modifiers::default(), cancelable: true });
        }
        press(s, 0, 0, Modifiers::default());
        s.pump_until(LONG, |s| s.app.tabs.len() > 1);
        s.run_script("wait 1");
    }

    #[test]
    #[cfg(all(unix, not(target_os = "android")))]
    fn a_tap_on_a_link_in_a_frame_in_another_process_opens_it() {
        let _host = TestHost::new(ProcessModel::Site, 12);
        let (port, seen) = serve();
        let mut s = Session::new(None, false).unwrap();
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/plain\nwait-load 20")), 0);
        asked(&mut s, &seen, "/link");
        s.run_script("wait 2");
        tap(&mut s);
        assert_eq!(s.app.tabs.len(), 2, "{:?}", seen.lock().unwrap());
        asked(&mut s, &seen, "/tapped");
        s.finish();
    }

    #[test]
    #[cfg(all(unix, not(target_os = "android")))]
    fn one_click_in_a_frame_in_another_process_opens_one_tab() {
        let _host = TestHost::new(ProcessModel::Site, 12);
        let (port, seen) = serve();
        let mut s = Session::new(None, false).unwrap();
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/twice\nwait-load 20")), 0);
        asked(&mut s, &seen, "/two");
        s.run_script("wait 2");
        press(&mut s, 0, 0, Modifiers::default());
        asked(&mut s, &seen, "/went-on?true&true");
        s.pump_until(LONG, |s| s.app.tabs.len() > 1);
        s.run_script("wait 1");
        assert_eq!(s.app.tabs.len(), 2, "{:?}", seen.lock().unwrap());
        s.finish();
    }

    /// In thread mode: with renderer processes a local file does not load a
    /// web frame.
    #[test]
    fn a_web_frame_of_a_local_file_opens_no_local_file() {
        let (port, seen) = serve();
        let dir = std::env::temp_dir().join(format!("rh-frame-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.html"), frame("", &format!("http://127.0.0.1:{port}/web"))).unwrap();
        let file = format!("file:///{}", dir.join("a.html").to_string_lossy().replace('\\', "/").trim_start_matches('/'));
        let mut s = Session::new(None, false).unwrap();
        let ctrl = Modifiers { ctrl: true, ..Modifiers::default() };
        assert_eq!(s.run_script(&format!("open {file}\nwait-load 20")), 0);
        asked(&mut s, &seen, "/web");
        s.run_script("wait 2");
        for (row, mods) in [(0, Modifiers::default()), (1, ctrl), (2, Modifiers::default())] {
            click(&mut s, row, 0, mods);
            assert_eq!(s.app.tabs.len(), 1, "row {row}: {:?}", s.app.tabs.last().and_then(|t| t.current_url.as_ref()));
        }
        // The frame's clicks do arrive: a web link of it opens.
        press(&mut s, 4, 0, Modifiers::default());
        s.pump_until(LONG, |s| s.app.tabs.len() > 1);
        assert_eq!(s.app.tabs.len(), 2, "{:?}", seen.lock().unwrap());
        s.finish();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos", windows)))]
mod internal_page_link_tests {
    use super::Session;
    #[cfg(all(unix, not(target_os = "android")))]
    use crate::gui::ipc::host::{tests::TestHost, ProcessModel};

    /// The links between the browser's pages, and those of an error page at a
    /// web address.
    fn links() {
        let mut s = Session::new(None, false).unwrap();
        let mut broken = Vec::new();
        let mut follow = |from: &str, text: &str, to: &str| {
            let script = format!("open {from}\nwait-load 20\nexpect-url {from}\nclick-text {text}\nexpect-url {to}");
            if s.run_script(&script) != 0 { broken.push(format!("{from} -> {to}")); }
        };
        for page in ["settings", "history", "bookmarks", "downloads", "crashes", "media", "home"] {
            follow("about:version", &format!("about:{page}"), &format!("about:{page}"));
        }
        follow("about:settings", "per-site rules", "about:autocookies");
        // Nothing listens on port 1.
        follow("http://127.0.0.1:1/", "Home", "about:home");
        assert!(broken.is_empty(), "{broken:?}");
        s.finish();
    }

    #[test]
    fn the_browsers_pages_link_to_each_other() {
        links();
    }

    #[test]
    #[cfg(all(unix, not(target_os = "android")))]
    fn the_browsers_pages_link_to_each_other_with_renderer_processes() {
        let _host = TestHost::new(ProcessModel::Site, 12);
        links();
    }
}

#[cfg(test)]
mod reader_original_tests {
    use super::*;

    /// The reader view of a file the user opened links back to that file.
    fn check() {
        let dir = std::env::temp_dir().join(format!("rh-orig-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let text = "FILEWORDS of a local article, with commas, and enough words to be one. ".repeat(8);
        std::fs::write(dir.join("a.html"), format!("<title>Local</title><article><h1>Local</h1><p>{text}</p><p>{text}</p></article>")).unwrap();
        let file = format!("file:///{}", dir.join("a.html").to_string_lossy().replace('\\', "/").trim_start_matches('/'));
        let original = rabbithole_engine::net::Url::parse(&file).unwrap();
        let reader = crate::gui::reader_page::address(&original);
        let view = rabbithole_engine::net::Url::parse(&reader).unwrap();
        let mut s = Session::new(None, false).unwrap();
        let return_to_file = |s: &mut Session| {
            assert_eq!(s.app.tab().unwrap().current_url.as_ref(), Some(&view));
            // No frame gets into the view, to borrow what it may open.
            assert_eq!(s.run_script("expect-eval document.querySelectorAll('iframe,frame').length 0\nclick-text View original"), 0);
            // The reader address itself contains the file name.
            assert!(s.pump_until(Duration::from_secs(3), |s| {
                s.app.tab().is_some_and(|t| t.current_url.as_ref() == Some(&original) && !t.is_loading())
            }), "still at {:?}", s.app.tab().unwrap().current_url);
        };
        // The reader button on the open file.
        assert_eq!(s.run_script(&format!("open {file}\nwait-load 20")), 0);
        let idx = s.app.active;
        s.app.open_reader(idx);
        assert!(s.app.tabs[idx].is_loading(), "the request is pending before the first reply");
        assert!(s.pump_until(Duration::from_secs(2), |s| !s.app.tabs[idx].is_loading()));
        return_to_file(&mut s);
        // The same view by its typed address.
        assert_eq!(s.run_script(&format!("open {reader}\nwait-load 20")), 0);
        return_to_file(&mut s);
        let other = rabbithole_engine::net::Url::parse(&format!("{}b.html", file.trim_end_matches("a.html"))).unwrap();
        let idx = s.app.active;
        s.app.tabs[idx].current_url = rabbithole_engine::net::Url::parse(&reader);
        assert!(!s.app.accepts_page_link(idx, &other, false), "another file");
        s.finish();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Such a view has no client of its own: the tab's address decides.
    #[test]
    fn only_the_reader_view_of_a_file_may_open_that_file() {
        use rabbithole_engine::net::{Initiator, Url};
        let url = |u: &str| Url::parse_absolute(u).unwrap();
        let view = |of: &str| crate::gui::reader_page::address(&url(of));
        let file = "file:///tmp/a.html";
        let mut s = Session::new(None, false).unwrap();
        let idx = s.app.active;
        let mut may = |page: &str, client: &Initiator, to: &str| {
            s.app.tabs[idx].current_url = Some(url(page));
            s.app.page_may_open(idx, &url(to), client, false)
        };
        let none = Initiator::default();
        assert!(may(&view(file), &none, file));
        assert!(may(&view(file), &none, "file:///tmp/a.html#part"));
        assert!(!may(&view(file), &none, "file:///tmp/b.html"));
        assert!(!may(&view(file), &none, "rabbithole://history/clear"));
        for page in [view("https://a.test/"), "https://a.test/reader?url=file%3A%2F%2F%2Ftmp%2Fa.html".into(), "data:text/html,x".into(), "about:blank".into()] {
            assert!(!may(&page, &none, file), "{page}");
        }
        // A client with an address of its own is judged by it.
        assert!(!may(&view(file), &Initiator::page("https://a.test").unwrap(), file));
        s.finish();
    }

    #[test]
    fn view_original_of_a_local_file() {
        check();
    }
}

#[cfg(test)]
mod web_compat_tests {
    use super::Session;
    use std::io::{Read, Write};

    /// `/p/*` keeps the `Referer` it got in `window.sent`; `/to?URL` redirects
    /// there; `/np?URL` does so forbidding the referrer.
    fn serve(pages: &'static [(&'static str, &'static str)]) -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                std::thread::spawn(move || {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        if stream.read(&mut byte).unwrap_or(0) == 0 { return; }
                        head.push(byte[0]);
                    }
                    let head = String::from_utf8_lossy(&head).into_owned();
                    let get = |name: &str| head.lines().find_map(|l| l.split_once(':').filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string())).unwrap_or_default();
                    let path = head.split_whitespace().nth(1).unwrap_or_default().to_string();
                    let (status, extra, body) = if let Some(to) = path.strip_prefix("/to?") {
                        ("302 Found", format!("Location: {to}\r\n"), String::new())
                    } else if let Some(to) = path.strip_prefix("/np?") {
                        ("302 Found", format!("Location: {to}\r\nReferrer-Policy: no-referrer\r\n"), String::new())
                    } else if path.contains(".svg") {
                        ("200 OK", String::new(), "<svg xmlns='http://www.w3.org/2000/svg' width='30' height='15'/>".to_string())
                    } else {
                        let page = pages.iter().find(|p| p.0 == path).map(|p| p.1.replace("@PORT@", &port.to_string()));
                        let page = page.unwrap_or_else(|| format!("<!doctype html><body><p id=part>page</p><script>window.sent = '{}';</script>", get("referer")));
                        ("200 OK", String::new(), page)
                    };
                    let kind = if path.contains(".svg") { "image/svg+xml" } else { "text/html; charset=utf-8" };
                    let _ = write!(stream, "HTTP/1.1 {status}\r\n{extra}Content-Type: {kind}\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                });
            }
        });
        port
    }

    #[test]
    fn document_referrer_is_what_the_request_sent() {
        let port = serve(&[
            ("/opener", "<!doctype html><body style=margin:0><button style='width:200px;height:100px' onclick=\"window.open('/p/popup')\">open</button>"),
            ("/message", "<!doctype html><script>parent.postMessage(document.referrer, '*')</script>"),
        ]);
        let (a, b) = (format!("http://127.0.0.1:{port}"), format!("http://localhost:{port}"));
        let mut s = Session::new(None, false).unwrap();
        // `[path, header, document.referrer]` of the page that has arrived.
        let at = |path: &str, referrer: &str| format!("wait-eval location.pathname+'|'+window.sent+'|'+document.referrer {path}|{referrer}|{referrer}\n");
        let go = |url: &str| format!("eval setTimeout(()=>location.href='{url}'),0\n");
        let mut script = format!("open {a}/p/start\nwait-load 20\n{}", at("/p/start", ""));
        script += &(go("/p/next") + &at("/p/next", &format!("{a}/p/start")));
        // To another site, its process, and back.
        script += &(go(&format!("{b}/p/cross")) + &at("/p/cross", &format!("{a}/")));
        script += &(go(&format!("{a}/p/again")) + &at("/p/again", &format!("{b}/")));
        // Across a redirect, and one that forbids it.
        script += &(go(&format!("{b}/to?{a}/p/red")) + &at("/p/red", &format!("{a}/")));
        script += &("reload\nwait-load 20\n".to_string() + &at("/p/red", &format!("{a}/")));
        script += &(go("/p/on") + &at("/p/on", &format!("{a}/p/red")));
        script += &format!("back\nwait-load 20\n{}", at("/p/red", &format!("{a}/")));
        script += &(go(&format!("{b}/np?{a}/p/forbidden")) + &at("/p/forbidden", ""));
        script += "eval setTimeout(()=>{const l=document.createElement('a');l.href='/p/noreferrer';l.rel='noreferrer';document.body.appendChild(l);l.click()}),0\n";
        script += &at("/p/noreferrer", "");
        // Frames: of the site, blank, srcdoc and of another site.
        script += &format!("open {a}/p/frames\nwait-load 20\n");
        script += "eval window.got={},['/p/own',null,'doc','other'].forEach((u,i)=>{const f=document.createElement('iframe');if(u=='doc')f.srcdoc='x';else if(u=='other'){addEventListener('message',e=>got[3]=e.data);f.src='";
        script += &format!("{b}/message'}}else if(u)f.src=u;f.onload=()=>{{if(i<3)got[i]=f.contentDocument.referrer}};document.body.appendChild(f)}}),1\n");
        script += &format!("wait-eval [got[0],got[1],got[2],got[3]].join('|') {a}/p/frames|{a}/p/frames|{a}/|{a}/\n");
        // A window the page opens.
        script += &format!("open {a}/opener\nwait-load 20\nclick 50 50\nwait 1\nwait-eval location.pathname+'|'+document.referrer /p/popup|{a}/opener\n");
        assert_eq!(s.run_script(&script), 0);
        s.finish();
    }

    #[test]
    fn a_press_a_busy_page_hears_of_late_still_opens_its_window() {
        let port = serve(&[
            ("/opener", "<!doctype html><body style=margin:0><style>button{display:block;width:200px;height:100px}</style><button onclick=\"window.result=!!window.open('/p/popup')\">now</button><button onclick=\"setTimeout(()=>window.result=!!window.open('/p/popup'),6000)\">much later</button><button onclick=\"location.href='/auto'\">next page</button>"),
            ("/auto", "<!doctype html><script>setTimeout(()=>window.result=!!window.open('/p/popup'),500)</script>"),
        ]);
        let mut s = Session::new(None, false).unwrap();
        assert_eq!(s.run_script(&format!("open http://127.0.0.1:{port}/opener\nwait-load 20")), 0);
        // The page is busy for longer than an activation lasts when the user
        // presses. (Sent one behind the other: a press that left later would be
        // heard in time, and its window would come to the front.)
        s.app.send_active(crate::gui::content::ToContent::Eval("{ const t = performance.now(); while (performance.now() - t < 6500); }".into()));
        assert_eq!(s.run_script("click 50 50\nwait-tabs 2\nexpect-eval location.pathname+result /openertrue"), 0);
        assert!(s.app.popup_notice().is_none());
        // One that waits that long after it heard of the press gets none.
        assert_eq!(s.run_script("click 50 150\nwait-eval result false\nwait 0.3\nexpect-tabs 2"), 0);
        assert_eq!(s.app.popup_notice().map(|n| n.text()).as_deref(), Some("Pop-up blocked"));
        // Nor does the page the press led to.
        assert_eq!(s.run_script("click 50 250\nwait-eval location.pathname+window.result /autofalse\nwait 0.3\nexpect-tabs 2"), 0);
        assert_eq!(s.app.popup_notice().map(|n| n.text()).as_deref(), Some("Pop-up blocked"));
        s.finish();
    }

    #[test]
    fn a_fragment_navigation_targets_its_element_and_fires_popstate() {
        let port = serve(&[("/t", "<!doctype html><style>:target{color:rgb(255,0,0)}</style><a href='#según' style='display:block;width:200px;height:100px'>go</a><a id=a2 href='#a%20b'>b</a><div style=height:1500px></div><p id=one>1</p><p id='según'>2</p><p id='a b'>3</p><div style=height:2000px></div><script>window.log=[];const at=()=>{const t=document.querySelector(':target');return t?t.id.replace(' ','_')+(getComputedStyle(t).color=='rgb(255,0,0)'||getComputedStyle(t).color=='rgb(255, 0, 0)'?'':'!'):'-'};addEventListener('popstate',()=>log.push('pop,'+at()));addEventListener('hashchange',()=>log.push('hash,'+at()));</script>")]);
        let mut s = Session::new(None, false).unwrap();
        // What is the target now, then the events since the last look.
        let step = |does: &str, state: &str| format!("eval setTimeout(()=>{{{does}}}),0\nwait-eval at()+'/'+log.join(';') {state}\neval log.length=0\n");
        let mut script = format!("open http://127.0.0.1:{port}/t#one\nwait-load 20\nwait-eval at()+'/'+log.join(';') one/\nwait-eval scrollY>1000 true\n");
        // A click of the user's, on a name that is not ASCII.
        script += "eval scrollTo(0,0)\nclick 20 20\nwait-eval at()+'/'+log.join(';') según/pop,one;hash,según\nwait-eval scrollY>1000 true\neval log.length=0\n";
        script += &step("a2.click()", "a_b/pop,según;hash,a_b");
        script += &step("history.pushState(1,'','#other')", "a_b/");
        script += &step("location.hash='one'", "one/pop,a_b;hash,one");
        script += &step("location.hash='nowhere'", "-/pop,one;hash,-");
        script += "back\nwait-eval at()+'/'+(log.length>1) one/true\n";
        assert_eq!(s.run_script(&script), 0);
        s.finish();
    }

    #[test]
    fn images_load_from_object_urls_of_the_pages_origin() {
        let port = serve(&[
            ("/blob", "<!doctype html><body><script>window.log=[];const load=(url,tag,i=new Image())=>new Promise(r=>{i.onload=()=>r(tag+'='+i.naturalWidth);i.onerror=()=>r(tag+'=error');i.src=url});(async()=>{const c=document.createElement('canvas');c.width=40;c.height=20;const blob=await new Promise(r=>c.toBlob(r));const url=()=>URL.createObjectURL(blob);log.push(await load(url(),'new'));const i=document.body.appendChild(document.createElement('img'));log.push(await load(url(),'img',i));c.getContext('2d').drawImage(i,0,0);log.push('read='+(c.toDataURL().length>30));const s=document.body.appendChild(document.createElement('img'));await new Promise(r=>{s.onload=s.onerror=r;s.srcset=url()+' 1x'});log.push('srcset='+s.naturalWidth);const u=url(),started=load(u,'kept');setTimeout(()=>URL.revokeObjectURL(u));log.push(await started);const dead=url();URL.revokeObjectURL(dead);log.push(await load(dead,'revoked'));const other=await new Promise(r=>{addEventListener('message',e=>r(e.data));const f=document.body.appendChild(document.createElement('iframe'));f.src='http://localhost:'+location.port+'/maker'});log.push(await load(other,'foreign'));const d=document.body.appendChild(document.createElement('div'));d.style.cssText='width:40px;height:20px;background:url('+url()+')';log.push('done')})()</script>"),
            ("/maker", "<!doctype html><script>const c=document.createElement('canvas');c.toBlob(b=>parent.postMessage(URL.createObjectURL(b),'*'))</script>"),
        ]);
        let mut s = Session::new(None, false).unwrap();
        let script = format!("open http://127.0.0.1:{port}/blob\nwait-load 20\nwait-eval log.join(';') new=40;img=40;read=true;srcset=40;kept=40;revoked=error;foreign=error;done\n");
        assert_eq!(s.run_script(&script), 0);
        s.finish();
    }

    #[test]
    fn hidden_and_cached_images_load_and_an_empty_src_fails() {
        let port = serve(&[
            ("/img", "<!doctype html><body><div style=display:none><img id=h src=a.svg><img id=l loading=lazy src=a.svg?lazy></div><img id=v src=a.svg?seen><img id=e src=''><script>window.log=[];for(const i of document.images){i.onload=()=>log.push(i.id+'+');i.onerror=()=>log.push(i.id+'-')}const state=()=>[h.complete,h.naturalWidth,l.complete,l.naturalWidth,log.sort()].join();const cached=()=>{const n=new Image();n.src='a.svg?seen';return n.complete+','+n.naturalWidth};const empty=()=>{const n=new Image();n.onerror=()=>log.push('n-');n.src='';}</script>"),
        ]);
        let mut s = Session::new(None, false).unwrap();
        let script = format!("open http://127.0.0.1:{port}/img\nwait-load 20\nwait-eval state() true,30,false,0,e-,h+,v+\nexpect-eval cached() true,30\neval log.length=0,empty()\nwait-eval log.join() n-\n");
        assert_eq!(s.run_script(&script), 0);
        s.finish();
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[path = "form_session_tests.rs"]
mod form_session_tests;
