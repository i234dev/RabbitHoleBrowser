//! Running tests: a child process per test page (crash and hang
//! isolation) loads the page in the engine and prints the harness results;
//! the parent schedules children over a few jobs and collects results.

use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rabbithole_engine::pointer::PointerUp;
use rabbithole_engine::{ClickAction, Engine, Page, ScrollInput, ScrollStep, TouchAction, TouchPhase, Viewport};
use serde_json::Value;

use crate::discover::TestId;

/// Subtest status names (testharness.js numbering).
pub const SUBTEST_STATUS: [&str; 5] = ["PASS", "FAIL", "TIMEOUT", "NOTRUN", "PRECONDITION_FAILED"];
/// Harness status names (testharness.js numbering).
pub const HARNESS_STATUS: [&str; 4] = ["OK", "ERROR", "TIMEOUT", "PRECONDITION_FAILED"];

#[derive(Debug, Clone, PartialEq)]
pub struct Subtest {
    pub name: String,
    pub status: String,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TestResult {
    pub url: String,
    /// OK, ERROR, TIMEOUT, PRECONDITION_FAILED (harness), or CRASH /
    /// NORESULT (runner).
    pub harness: String,
    pub message: Option<String>,
    pub subtests: Vec<Subtest>,
    pub ms: u64,
}

impl TestResult {
    /// (passed, total) as counted for pass rates: each subtest counts; a
    /// page without subtests counts as one test that passes when the
    /// harness completed OK.
    pub fn counts(&self) -> (usize, usize) {
        if self.subtests.is_empty() {
            return (usize::from(self.harness == "OK"), 1);
        }
        (self.subtests.iter().filter(|s| s.status == "PASS").count(), self.subtests.len())
    }
}

fn status_name(table: &[&str], v: &Value) -> String {
    match v.as_u64() {
        Some(i) => table.get(i as usize).copied().unwrap_or("UNKNOWN").to_string(),
        None => v.as_str().unwrap_or("UNKNOWN").to_string(),
    }
}

/// Parse the JSON line the report script prints.
pub fn parse_report(url: &str, json: &str, ms: u64) -> Option<TestResult> {
    let v: Value = serde_json::from_str(json).ok()?;
    let subtests = v["tests"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|t| Subtest {
                    name: t["name"].as_str().unwrap_or("").to_string(),
                    status: status_name(&SUBTEST_STATUS, &t["status"]),
                    message: t["message"].as_str().map(|s| s.to_string()),
                })
                .collect()
        })
        .unwrap_or_default();
    Some(TestResult {
        url: url.to_string(),
        harness: status_name(&HARNESS_STATUS, &v["status"]),
        message: v["message"].as_str().map(|s| s.to_string()),
        subtests,
        ms,
    })
}

/// A script can stop while registering synchronous tests and leave an OK
/// report for only the prefix it reached. Preserve that prefix, but mark
/// execution incomplete using the engine's expiry count (a task whose
/// first timeout error was caught still overran its budget), never log text.
fn report_after_watchdog_abort(json: &str, watchdog_expiries: u64) -> String {
    if watchdog_expiries == 0 {
        return json.to_string();
    }
    let Ok(mut report) = serde_json::from_str::<Value>(json) else { return json.to_string() };
    if report["status"].as_u64() != Some(0) && report["status"].as_str() != Some("OK") {
        return json.to_string();
    }
    report["status"] = Value::from(2);
    let reason = format!("Execution watchdog expired in {watchdog_expiries} page task(s); registered subtests may be incomplete.");
    let message = match report["message"].as_str() {
        Some(message) if !message.is_empty() => format!("{reason} {message}"),
        _ => reason,
    };
    report["message"] = Value::from(message);
    report.to_string()
}

const MARKER: &str = "@@WPT@@";
const TD_MARKER: &str = "@@TD@@";

/// WebDriver key → (DOM key, DOM code).
fn webdriver_key(c: char) -> (String, String) {
    let named = match c {
        '\u{E003}' => Some(("Backspace", "Backspace")),
        '\u{E004}' => Some(("Tab", "Tab")),
        '\u{E006}' | '\u{E007}' => Some(("Enter", "Enter")),
        '\u{E008}' | '\u{E050}' => Some(("Shift", "ShiftLeft")),
        '\u{E009}' | '\u{E051}' => Some(("Control", "ControlLeft")),
        '\u{E00A}' | '\u{E052}' => Some(("Alt", "AltLeft")),
        '\u{E00C}' => Some(("Escape", "Escape")),
        '\u{E00D}' => Some((" ", "Space")),
        '\u{E00E}' => Some(("PageUp", "PageUp")),
        '\u{E00F}' => Some(("PageDown", "PageDown")),
        '\u{E010}' => Some(("End", "End")),
        '\u{E011}' => Some(("Home", "Home")),
        '\u{E012}' => Some(("ArrowLeft", "ArrowLeft")),
        '\u{E013}' => Some(("ArrowUp", "ArrowUp")),
        '\u{E014}' => Some(("ArrowRight", "ArrowRight")),
        '\u{E015}' => Some(("ArrowDown", "ArrowDown")),
        '\u{E017}' => Some(("Delete", "Delete")),
        '\u{E03D}' | '\u{E053}' => Some(("Meta", "MetaLeft")),
        _ => None,
    };
    if let Some((k, code)) = named {
        return (k.to_string(), code.to_string());
    }
    let code = if c.is_ascii_alphabetic() {
        format!("Key{}", c.to_ascii_uppercase())
    } else if c.is_ascii_digit() {
        format!("Digit{c}")
    } else if c == ' ' {
        "Space".to_string()
    } else {
        String::new()
    };
    (c.to_string(), code)
}

fn set_modifier(m: &mut rabbithole_engine::Modifiers, key: &str, down: bool) {
    match key {
        "Shift" => m.shift = down,
        "Control" => m.ctrl = down,
        "Alt" => m.alt = down,
        "Meta" => m.meta = down,
        _ => {}
    }
}

/// Follow hyperlinks that navigate the runner's live document in place.
fn apply_click_navigation(engine: &Engine, page: &mut Page, up: PointerUp) {
    if up.outcome.navigation.is_some() {
        return;
    }
    if let ClickAction::Navigate { url, new_tab: false, .. } = up.action {
        let current = page.location_url();
        if current.without_fragment() == url.without_fragment() && (current.fragment.is_some() || url.fragment.is_some()) {
            let push = current != url;
            let _ = engine.navigate_fragment(page, url, push, false);
        }
    }
}

/// Perform one test_driver request with the engine's input pipeline.
/// WebDriver cookie commands on the target document's associated cookies
/// (None: not a cookie command).
fn cookie_test_driver(engine: &Engine, page: &mut Page, req: &Value) -> Option<Result<Value, String>> {
    let action = req["action"].as_str().unwrap_or("");
    if !matches!(action, "delete_all_cookies" | "get_all_cookies" | "get_named_cookie") {
        return None;
    }
    let Some(jar) = &engine.loader.fetcher.cookies else { return Some(Err("No cookie store".to_owned())) };
    let mut jar = jar.lock().unwrap();
    if action == "delete_all_cookies" {
        jar.delete_associated(&page.url);
        return Some(Ok(Value::Null));
    }
    let serialize = |c: &rabbithole_engine::net::Cookie| {
        let mut o = serde_json::json!({
            "name": c.name, "value": c.value, "path": c.path,
            "domain": if c.host_only { c.domain.clone() } else { format!(".{}", c.domain) },
            "secure": c.secure, "httpOnly": c.http_only,
            "sameSite": match c.same_site.as_str() { "Strict" => "Strict", "None" => "None", _ => "Lax" },
        });
        if let Some(expiry) = c.expires {
            o["expiry"] = Value::from(expiry);
        }
        o
    };
    let cookies = jar.associated(&page.url);
    Some(Ok(if action == "get_all_cookies" {
        Value::Array(cookies.iter().map(serialize).collect())
    } else {
        let name = req["name"].as_str().unwrap_or("");
        cookies.iter().find(|c| c.name == name).map_or(Value::Null, serialize)
    }))
}

/// How far a finger may move before the browser decides who owns the
/// gesture (CSS px), as the Android UI does.
const TOUCH_SLOP: f32 = 8.0;
/// How far apart two taps may land and still count as a double tap (CSS px).
const DOUBLE_TAP_SLOP: f32 = 25.0;

#[derive(Clone, Copy, PartialEq)]
enum TouchOwner {
    /// Still inside the slop: a tap so far.
    Undecided,
    /// The browser pans; the page only sees non-cancelable touch moves.
    Browser,
    /// The page keeps the gesture.
    Page,
}

/// One touch pointer source of a `test_driver` action sequence.
struct Finger {
    /// The engine's finger id (stable per source).
    id: u32,
    pos: (f32, f32),
    start: (f32, f32),
    last_scroll: (f32, f32),
    down: bool,
    /// No other finger was down when this one went down: it is the one that
    /// pans and taps.
    leads: bool,
    owner: TouchOwner,
    action: TouchAction,
    /// touchstart or a cancelable touchmove before the decision was cancelled.
    prevented: bool,
    /// Position and click count of the last tap that clicked, so a second
    /// tap close to it is a double tap (click count 2, then `dblclick`).
    last_tap: Option<(f32, f32, u8)>,
}

impl Finger {
    fn new(id: u32) -> Finger {
        Finger { id, pos: (0.0, 0.0), start: (0.0, 0.0), last_scroll: (0.0, 0.0), down: false, leads: true, owner: TouchOwner::Undecided, action: TouchAction::AUTO, prevented: false, last_tap: None }
    }
}

/// A user scroll by (dx, dy) over viewport point `at`, as the app applies
/// it: what is there, else the page, then its `scroll` event.
fn user_scroll(engine: &Engine, page: &mut Page, at: (f32, f32), dx: f32, dy: f32, input: ScrollInput) {
    match engine.user_scroll_step(page, at, dx, dy, input) {
        ScrollStep::Moved(Some(node)) => {
            let _ = engine.dispatch_event(page, node, "scroll", rabbithole_engine::script::EventInit::simple(false, false));
            return;
        }
        ScrollStep::Moved(None) | ScrollStep::Kept => return,
        ScrollStep::Free => {}
    }
    let max = ((page.content_width() - page.viewport.width).max(0.0), (page.content_height() - page.viewport.height).max(0.0));
    let (sx, sy) = page.page_scroll;
    let to = ((sx + dx).clamp(0.0, max.0), (sy + dy).clamp(0.0, max.1));
    if to != (sx, sy) {
        engine.user_scroll_page(page, to.0, to.1);
        let _ = engine.dispatch_window_event(page, "scroll");
    }
}

/// Pan the scroller under the finger, else the page, by the finger's travel
/// since the last step.
fn touch_pan(engine: &Engine, page: &mut Page, f: &mut Finger) {
    // The browser pans with the gesture, not once per finger.
    if !f.leads {
        return;
    }
    let (dx, dy) = (f.last_scroll.0 - f.pos.0, f.last_scroll.1 - f.pos.1);
    f.last_scroll = f.pos;
    if dx == 0.0 && dy == 0.0 {
        return;
    }
    user_scroll(engine, page, f.start, dx, dy, ScrollInput::Touch);
}

/// One action of a touch pointer source: the events of a finger, with the
/// gesture decision the Android UI makes (pan along the dominant axis when
/// the page did not cancel the touch events and `touch-action` allows it),
/// then the compatibility mouse events of a tap.
fn touch_action_step(engine: &Engine, page: &mut Page, m: rabbithole_engine::Modifiers, f: &mut Finger, a: &Value) {
    let num = |v: &Value| v.as_f64().unwrap_or(0.0) as f32;
    match a["type"].as_str().unwrap_or("") {
        "pointerMove" => {
            f.pos = if a["origin"].as_str() == Some("pointer") { (f.pos.0 + num(&a["x"]), f.pos.1 + num(&a["y"])) } else { (num(&a["x"]), num(&a["y"])) };
            if !f.down {
                return;
            }
            let cancelable = f.owner != TouchOwner::Browser;
            let r = engine.touch(page, TouchPhase::Move, f.id, f.pos.0, f.pos.1, m, cancelable);
            if f.owner == TouchOwner::Undecided {
                f.prevented |= r.prevented;
                let (dx, dy) = (f.pos.0 - f.start.0, f.pos.1 - f.start.1);
                if dx.hypot(dy) > TOUCH_SLOP {
                    let vertical = dy.abs() >= dx.abs();
                    if f.prevented || !f.action.allows_pan(vertical) {
                        f.owner = TouchOwner::Page;
                    } else {
                        f.owner = TouchOwner::Browser;
                        engine.hold_user_scroll(page, true);
                        let _ = engine.touch_pointer_cancel(page, f.id, m);
                        f.last_scroll = f.start;
                        touch_pan(engine, page, f);
                    }
                }
            } else if f.owner == TouchOwner::Browser {
                touch_pan(engine, page, f);
            }
        }
        "pointerDown" if !f.down => {
            f.down = true;
            f.start = f.pos;
            f.owner = TouchOwner::Undecided;
            let r = engine.touch(page, TouchPhase::Start, f.id, f.pos.0, f.pos.1, m, true);
            f.action = r.touch_action;
            f.prevented = r.prevented;
        }
        "pointerUp" if f.down => {
            f.down = false;
            engine.hold_user_scroll(page, false);
            engine.touch(page, TouchPhase::End, f.id, f.pos.0, f.pos.1, m, f.owner != TouchOwner::Browser);
            if f.owner == TouchOwner::Undecided && f.leads {
                // A tap: the compatibility mouse events (swallowed by the
                // engine when touchstart or touchend was cancelled).
                let was = std::mem::replace(&mut page.pointer.touch_compat, true);
                let _ = engine.pointer_move(page, f.pos.0, f.pos.1, m);
                let count = f.last_tap.filter(|&(x, y, _)| (f.pos.0 - x).hypot(f.pos.1 - y) <= DOUBLE_TAP_SLOP)
                    .map_or(1, |(_, _, count)| count.saturating_add(1));
                let _ = engine.pointer_down_counted(page, f.pos.0, f.pos.1, 0, m, count);
                let up = engine.pointer_up_counted(page, f.pos.0, f.pos.1, 0, m, count);
                f.last_tap = up.clicked.map(|_| (f.pos.0, f.pos.1, count));
                page.pointer.touch_compat = was;
                apply_click_navigation(engine, page, up);
            } else {
                f.last_tap = None;
            }
        }
        "pointerCancel" if f.down => {
            f.down = false;
            engine.hold_user_scroll(page, false);
            if f.owner != TouchOwner::Browser {
                let _ = engine.touch_pointer_cancel(page, f.id, m);
            }
            engine.touch(page, TouchPhase::Cancel, f.id, f.pos.0, f.pos.1, m, false);
        }
        _ => {}
    }
}

fn perform_test_driver(engine: &Engine, page: &mut Page, req: &Value) -> Result<(), String> {
    let num = |v: &Value| v.as_f64().unwrap_or(0.0) as f32;
    let mut m = rabbithole_engine::Modifiers::default();
    match req["action"].as_str().unwrap_or("") {
        "click" => {
            let up = engine.click_at(page, num(&req["x"]), num(&req["y"]), m);
            apply_click_navigation(engine, page, up);
        }
        "keys" => {
            for c in req["keys"].as_str().unwrap_or("").chars() {
                let (key, code) = webdriver_key(c);
                let modifier = matches!(key.as_str(), "Shift" | "Control" | "Alt" | "Meta");
                if modifier {
                    // Modifier keys stay pressed until the end (WebDriver).
                    set_modifier(&mut m, &key, true);
                    let _ = engine.key_input(page, &key, &code, true, m);
                    continue;
                }
                let _ = engine.key_input(page, &key, &code, true, m);
                let _ = engine.key_input(page, &key, &code, false, m);
            }
        }
        "actions" => {
            let sources = req["sources"].as_array().cloned().unwrap_or_default();
            let ticks = sources.iter().map(|s| s["actions"].as_array().map(|a| a.len()).unwrap_or(0)).max().unwrap_or(0);
            let (mut px, mut py) = (0.0f32, 0.0f32);
            let mut last_click: Option<(u8, f32, f32, u8)> = None;
            let mut pressed_click = None;
            let mut fingers: std::collections::HashMap<usize, Finger> = std::collections::HashMap::new();
            for i in 0..ticks {
                for (index, src) in sources.iter().enumerate() {
                    let Some(a) = src["actions"].as_array().and_then(|a| a.get(i)) else { continue };
                    if src["type"].as_str() == Some("pointer") && src["parameters"]["pointerType"].as_str() == Some("touch") {
                        let down = fingers.entry(index).or_insert_with(|| Finger::new(index as u32 + 2)).down;
                        if a["type"].as_str() == Some("pointerDown") && !down {
                            let alone = !fingers.values().any(|f| f.down);
                            fingers.get_mut(&index).expect("inserted").leads = alone;
                        }
                        touch_action_step(engine, page, m, fingers.get_mut(&index).expect("inserted"), a);
                        continue;
                    }
                    let button = a["button"].as_u64().unwrap_or(0) as u8;
                    match (src["type"].as_str().unwrap_or(""), a["type"].as_str().unwrap_or("")) {
                        ("pointer", "pointerMove") => {
                            let (x, y) = if a["origin"].as_str() == Some("pointer") { (px + num(&a["x"]), py + num(&a["y"])) } else { (num(&a["x"]), num(&a["y"])) };
                            px = x;
                            py = y;
                            if last_click.is_some_and(|(_, x, y, _)| (px - x).hypot(py - y) > 4.0) {
                                last_click = None;
                            }
                            let _ = engine.pointer_move(page, x, y, m);
                        }
                        ("pointer", "pointerDown") => {
                            let count = last_click.filter(|(previous, ..)| *previous == button)
                                .map_or(1, |(_, _, _, count)| count.saturating_add(1));
                            pressed_click = Some((button, count));
                            let _ = engine.pointer_down_counted(page, px, py, button, m, count);
                        }
                        ("wheel", "scroll") => {
                            // Scripts see the wheel first and may cancel it.
                            let (x, y, dx, dy) = (num(&a["x"]), num(&a["y"]), num(&a["deltaX"]), num(&a["deltaY"]));
                            let (prevented, _) = engine.wheel(page, x, y, dx, dy, m);
                            if !prevented {
                                engine.hold_user_scroll(page, false); // (Each action is a scroll of its own.)
                                user_scroll(engine, page, (x, y), dx, dy, ScrollInput::Wheel);
                            }
                        }
                        ("pointer", "pointerUp") => {
                            let count = pressed_click.take().filter(|(pressed, _)| *pressed == button).map_or(1, |(_, count)| count);
                            let up = engine.pointer_up_counted(page, px, py, button, m, count);
                            last_click = up.clicked.map(|_| (button, px, py, count));
                            apply_click_navigation(engine, page, up);
                        }
                        ("key", t @ ("keyDown" | "keyUp")) => {
                            let c = a["value"].as_str().and_then(|v| v.chars().next()).unwrap_or('\0');
                            let (key, code) = webdriver_key(c);
                            set_modifier(&mut m, &key, t == "keyDown");
                            let _ = engine.key_input(page, &key, &code, t == "keyDown", m);
                        }
                        _ => {}
                    }
                }
                let _ = engine.tick(page);
            }
        }
        other => return Err(format!("test_driver action '{other}' is not supported")),
    }
    Ok(())
}

/// Resolve a WebDriver frame index path against the live frame tree.
fn context_id(engine: &Engine, root: u64, path: &Value) -> Option<u64> {
    let frames = engine.frames.borrow();
    let steps = path.as_array()?;
    // A popup (auxiliary context) is the root of its own tree: the path
    // starts with `{"aux": frame id}`.
    let (root, steps) = match steps.first().and_then(|first| first.get("aux")) {
        Some(aux) => (aux.as_u64().filter(|&id| frames.exists(id))?, &steps[1..]),
        None => (root, &steps[..]),
    };
    steps.iter().try_fold(root, |id, index| {
        frames.children(id).get(usize::try_from(index.as_u64()?).ok()?).copied()
    })
}

fn driver_message(mut message: &str) -> Option<&str> {
    // The engine tags each nested console line with its frame URL.
    while let Some(rest) = message.strip_prefix("[frame ") {
        message = rest.split_once("] ")?.1;
    }
    message.strip_prefix(TD_MARKER)
}

/// Child side: load `url`, run its event loop until the harness reports
/// (or `timeout` passes, then ask the harness to time out), and print the
/// report JSON line on stdout.
pub fn run_child(url: &str, timeout: Duration, verbose: bool) -> i32 {
    let start = Instant::now();
    let mut engine = Engine::new_bundled_fonts_only();
    // Pages load their @font-face fonts, as in a browser.
    engine.loader.load_fonts = true;
    // Images load wherever they are, as in the browser window (only the
    // command line and the agent wait for scrolling).
    engine.loader.defer_offscreen_images = false;
    // `window.open()` creates popups as browsing contexts of the test page
    // (the runner has no tabs), so tests can script and close them.
    engine.aux_windows = true;
    // A cookie store for this test only (each test runs in its own child).
    engine.loader.fetcher.cookies = Some(Arc::new(Mutex::new(rabbithole_engine::net::CookieJar::new())));
    // Like the reference browsers' WPT setups (and the reftest runner),
    // the Ahem test font is installed as a family.
    if let Some(data) = std::env::var_os("RH_WPT_AHEM").and_then(|p| std::fs::read(p).ok()) {
        engine.fonts.add_font_data("Ahem", 400, false, &data);
    }
    // The page is told of what the network brings, as in the browser. With
    // `RH_WPT_WAKE=1` it also runs only when something is due, so a result
    // that wakes nobody fails its test.
    let signal = rabbithole_engine::net::wake::NetworkSignal::for_waiting();
    engine.loader.fetcher.signal = Some(signal.clone());
    let only_when_due = std::env::var_os("RH_WPT_WAKE").is_some_and(|v| v == "1");
    let viewport = Viewport { width: 800.0, height: 600.0 };
    let mut page = match engine.load(url, viewport) {
        Ok(p) => p,
        Err(e) => {
            println!("{{\"status\":\"NORESULT\",\"message\":{},\"tests\":[]}}", Value::from(format!("load failed: {e}")));
            return 0;
        }
    };
    let mut driver_requests: Vec<String> = Vec::new();
    let check = |page: &mut rabbithole_engine::Page, driver: &mut Vec<String>| -> Option<String> {
        let mut found = None;
        for (level, msg) in page.take_console() {
            if let Some(j) = msg.strip_prefix(MARKER) {
                found = Some(j.to_string());
            } else if let Some(j) = driver_message(&msg) {
                driver.push(j.to_string());
            } else if verbose {
                eprintln!("[console.{level}] {msg}");
            }
        }
        found
    };
    let deadline = start + timeout;
    let mut timed_out = false;
    let mut grace_end = None;
    loop {
        if let Some(j) = check(&mut page, &mut driver_requests) {
            println!("{}", report_after_watchdog_abort(&j, page.script.watchdog_expiry_count()));
            return 0;
        }
        for r in std::mem::take(&mut driver_requests) {
            let Ok(req) = serde_json::from_str::<Value>(&r) else { continue };
            let id = req["id"].as_u64().unwrap_or(0);
            let Some(sender) = context_id(&engine, page.frame_id, &req["sender"]) else { continue };
            let target = context_id(&engine, page.frame_id, &req["target"]);
            let res = target.and_then(|id| engine.with_browsing_context(&mut page, id, |child| {
                if child.frame_depth > 0 && req["targetRealm"].is_string() {
                    let live = format!("self.__rhTestDriverRealm === {}", req["targetRealm"]);
                    if engine.eval_in_page(child, &live) != "true" {
                        return Err("Target document navigated".to_owned());
                    }
                }
                if let Some(result) = cookie_test_driver(&engine, child, &req) {
                    return result;
                }
                if req["action"].as_str() == Some("window_state") {
                    rabbithole_engine::script::set_page_hidden(req["hidden"].as_bool().unwrap_or(false));
                    // The visibilitychange events run before the request completes.
                    let _ = engine.tick(child);
                    return Ok(Value::Null);
                }
                if req["action"].as_str() == Some("set_permission") {
                    let name = req["name"].as_str().unwrap_or("");
                    rabbithole_engine::script::set_permission_override(name, req["state"].as_str().unwrap_or(""));
                    let notify = format!("self.__rhPermissionChanged && self.__rhPermissionChanged({}); 0", Value::from(name));
                    engine.eval_in_page(child, &notify);
                    return Ok(Value::Null);
                }
                perform_test_driver(&engine, child, &req).map(|()| Value::Null)
            })).unwrap_or_else(|| Err("Target browsing context was removed".to_owned()));
            let (err, value) = match res {
                Ok(value) => ("null".to_string(), value.to_string()),
                Err(e) => (Value::from(e).to_string(), "null".to_string()),
            };
            if let Some(realm) = req["realm"].as_str() {
                let complete = format!("self.__rhTestDriverRealm === {} && self.__rhTestDriverDone({id}, {err}, {value}); 0", Value::from(realm));
                engine.with_browsing_context(&mut page, sender, |child| engine.eval_in_page(child, &complete));
            }
        }
        let now = Instant::now();
        if !timed_out && now >= deadline {
            timed_out = true;
            grace_end = Some(now + Duration::from_millis(1500));
            // explicit_timeout: the harness waits for the runner to call
            // `timeout()`, which reports the unfinished tests as TIMEOUT.
            let _ = engine.eval_in_page(&mut page, "typeof timeout === 'function' && timeout(); 0");
            continue;
        }
        if let Some(g) = grace_end {
            if now >= g {
                break;
            }
        }
        let now_ms = engine.start.elapsed().as_secs_f64() * 1000.0;
        if only_when_due {
            let seen = signal.arrivals();
            let until = grace_end.unwrap_or(deadline).saturating_duration_since(now);
            let wait = page.next_script_due().map_or(until, |due| Duration::from_secs_f64((due - now_ms).max(0.0) / 1000.0).min(until));
            signal.wait(seen, Some(wait));
            if page.next_script_due().is_none_or(|due| due > engine.start.elapsed().as_secs_f64() * 1000.0 + 0.5) {
                continue;
            }
            let _ = engine.tick(&mut page);
            continue;
        }
        let wait = match page.next_script_due() {
            Some(due) if due > now_ms => Duration::from_micros(((due - now_ms) * 1000.0) as u64).min(Duration::from_millis(5)),
            Some(_) => Duration::ZERO,
            None => Duration::from_millis(5),
        };
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        let _ = engine.tick(&mut page);
    }
    println!("{{\"status\":\"TIMEOUT\",\"message\":\"no harness report\",\"tests\":[]}}");
    0
}

/// Parent-side options.
#[derive(Debug, Clone)]
pub struct RunOptions {
    pub jobs: usize,
    pub timeout: Duration,
    pub long_timeout: Duration,
    pub verbose: bool,
    /// Address-space limit for each child (KiB, 0 = none).
    pub memory_kb: u64,
    /// Load tests from the official wptserve origins (see [`crate::wptserve`])
    /// instead of `base`.
    pub wptserve: bool,
    /// Extra arguments for every child (host and CA configuration).
    pub child_args: Vec<String>,
}

/// Run one test in a child process with a hard kill deadline.
pub fn run_one(exe: &std::path::Path, base: &str, test: &TestId, opts: &RunOptions) -> TestResult {
    let start = Instant::now();
    let timeout = if test.long { opts.long_timeout } else { opts.timeout };
    let url = if opts.wptserve { crate::wptserve::test_url(&test.url) } else { format!("{base}{}", test.url) };
    // Each page runs under an address-space limit (the machines running
    // this are small and shared).
    let mut cmd = Command::new(exe);
    if opts.memory_kb > 0 {
        limit_address_space(&mut cmd, opts.memory_kb);
    }
    cmd.arg("child").arg(&url).arg(timeout.as_millis().to_string()).args(&opts.child_args);
    if opts.verbose {
        cmd.arg("--verbose");
    }
    cmd.stdout(Stdio::piped()).stderr(if opts.verbose { Stdio::inherit() } else { Stdio::null() }).stdin(Stdio::null());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return crash(test, &format!("spawn failed: {e}"), 0),
    };
    let mut stdout = child.stdout.take().expect("piped stdout");
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    // Hard deadline: the child's own timeout plus time to report.
    let kill_at = start + timeout + Duration::from_secs(8);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() >= kill_at => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => break None,
        }
    };
    let out = reader.join().unwrap_or_default();
    let ms = start.elapsed().as_millis() as u64;
    let line = BufReader::new(out.as_bytes()).lines().map_while(Result::ok).filter(|l| l.starts_with('{')).last();
    match (status, line) {
        (_, Some(l)) => parse_report(&test.url, &l, ms).unwrap_or_else(|| crash(test, "unparsable report", ms)),
        (None, None) => TestResult { url: test.url.clone(), harness: "TIMEOUT".into(), message: Some("killed".into()), subtests: Vec::new(), ms },
        (Some(s), None) => crash(test, &format!("exited with {s}"), ms),
    }
}

/// Limit the child's address space to `kb` KiB, set between fork and exec
/// (what `ulimit -v` does in a shell). If the system refuses the limit the
/// child runs without it, as `ulimit -v N 2>/dev/null` did.
#[cfg(unix)]
fn limit_address_space(cmd: &mut Command, kb: u64) {
    use std::os::unix::process::CommandExt;
    let bytes = kb.saturating_mul(1024) as libc::rlim_t;
    // SAFETY: the closure runs in the forked child before exec; it only
    // calls setrlimit, which is async-signal-safe, and does not allocate.
    unsafe {
        cmd.pre_exec(move || {
            let lim = libc::rlimit { rlim_cur: bytes, rlim_max: bytes };
            let _ = libc::setrlimit(libc::RLIMIT_AS, &lim);
            Ok(())
        });
    }
    // The limit counts address space, and glibc reserves a 64 MiB
    // arena per thread that allocates: a page with a few hundred
    // concurrent requests (a thread each) would exhaust it without
    // using the memory. A few arenas keep the limit about real use.
    cmd.env("MALLOC_ARENA_MAX", "4");
}

/// No address-space limit outside Unix.
#[cfg(not(unix))]
fn limit_address_space(_cmd: &mut Command, _kb: u64) {}

fn crash(test: &TestId, msg: &str, ms: u64) -> TestResult {
    TestResult { url: test.url.clone(), harness: "CRASH".into(), message: Some(msg.to_string()), subtests: Vec::new(), ms }
}

/// Run all `tests` over `opts.jobs` worker threads; `progress` is called
/// after each result.
pub fn run_all(base: &str, tests: &[TestId], opts: &RunOptions, progress: &(dyn Fn(usize, usize, &TestResult) + Sync)) -> Vec<TestResult> {
    let exe = std::env::current_exe().expect("current exe");
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let results: Arc<Mutex<Vec<Option<TestResult>>>> = Arc::new(Mutex::new(vec![None; tests.len()]));
    std::thread::scope(|s| {
        for _ in 0..opts.jobs.max(1) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= tests.len() {
                    break;
                }
                let r = run_one(&exe, base, &tests[i], opts);
                let n = done.fetch_add(1, Ordering::SeqCst) + 1;
                progress(n, tests.len(), &r);
                results.lock().unwrap()[i] = Some(r);
            });
        }
    });
    let v = std::mem::take(&mut *results.lock().unwrap());
    v.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn child_runs_under_the_address_space_limit() {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg("ulimit -v; ulimit -H -v; printf %s \"$MALLOC_ARENA_MAX\"");
        limit_address_space(&mut cmd, 1_234_567);
        let out = cmd.output().expect("spawn sh");
        assert!(out.status.success());
        let text = String::from_utf8(out.stdout).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines, ["1234567", "1234567", "4"]);
    }

    #[cfg(unix)]
    #[test]
    fn limited_child_still_starts_and_reports() {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg("echo ok");
        limit_address_space(&mut cmd, 2_500_000);
        let out = cmd.output().expect("spawn sh");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ok");
    }
    use rabbithole_engine::net::Url;
    use serde_json::json;

    #[test]
    fn driver_clicks_follow_fragment_links_and_finish_scrolling() {
        let mut engine = Engine::new_bundled_fonts_only();
        engine.scripting = true;
        engine.loader.load_scripts = true;
        let html = r##"<!doctype html>
            <div style="width: 100px">
              <template shadowrootmode="open" shadowrootdelegatesfocus><slot></slot></template>
              <a id="link" href="#heading">Link</a>
              <div style="height: 2000px"></div>
              <h1 id="heading">Heading</h1>
            </div>
            <script>
              var events = [];
              document.addEventListener('scroll', () => events.push('scroll'));
              document.addEventListener('scrollend', () => events.push('scrollend'));
            </script>"##;
        for use_actions in [false, true] {
            let url = Url::parse("http://example.test/driver-fragment.html").unwrap();
            let mut page = engine.load_html(html, url, Viewport { width: 800.0, height: 600.0 });
            let document = page.doc.weak_identity();
            let click = |page: &mut Page, id: &str| {
                let rect = page.rect_of(page.doc.element_by_id(id).unwrap()).unwrap();
                let x = rect.x + rect.w / 2.0 - page.page_scroll.0;
                let y = rect.y + rect.h / 2.0 - page.page_scroll.1;
                let request = if use_actions {
                    json!({"action": "actions", "sources": [{"type": "pointer", "actions": [
                        {"type": "pointerMove", "x": x, "y": y},
                        {"type": "pointerDown", "button": 0},
                        {"type": "pointerUp", "button": 0}
                    ]}]})
                } else {
                    json!({"action": "click", "x": x, "y": y})
                };
                perform_test_driver(&engine, page, &request).unwrap();
                let _ = engine.tick(page);
            };

            click(&mut page, "link");
            assert!(document.is_for(&page.doc));
            assert_eq!(page.location_url().fragment.as_deref(), Some("heading"));
            let scrolled = page.page_scroll.1;
            assert!(scrolled > 1000.0);
            assert_eq!(engine.eval_in_page(&mut page, "events.join()"), "'scroll,scrollend'");

            click(&mut page, "heading");
            assert_eq!(page.page_scroll.1, scrolled);
            assert_eq!(engine.eval_in_page(&mut page, "events.join()"), "'scroll,scrollend'");
        }
    }

    fn touch_page(engine: &mut Engine, body: &str) -> Page {
        engine.scripting = true;
        engine.loader.load_scripts = true;
        let html = format!("<!doctype html><style>body {{ margin: 0 }} #t {{ width: 300px; height: 300px }}</style>{body}
            <script>
              var log = [];
              for (const type of ['pointerdown','pointermove','pointerup','pointercancel','touchstart','touchmove','touchend','mousedown','mouseup','click'])
                t.addEventListener(type, e => log.push(type + (e.pointerType ? ':' + e.pointerType : '')));
            </script>");
        let url = Url::parse("http://example.test/touch.html").unwrap();
        engine.load_html(&html, url, Viewport { width: 800.0, height: 600.0 })
    }

    fn touch_actions(moves: &[(i32, i32)]) -> Value {
        let mut actions = vec![json!({"type": "pointerMove", "x": moves[0].0, "y": moves[0].1}), json!({"type": "pointerDown", "button": 0})];
        for &(x, y) in &moves[1..] {
            actions.push(json!({"type": "pointerMove", "x": x, "y": y}));
        }
        actions.push(json!({"type": "pointerUp", "button": 0}));
        json!({"action": "actions", "sources": [{"type": "pointer", "id": "finger", "parameters": {"pointerType": "touch"}, "actions": actions}]})
    }

    #[test]
    fn touch_tap_delivers_touch_events_then_compatibility_mouse() {
        let mut engine = Engine::new_bundled_fonts_only();
        let mut page = touch_page(&mut engine, "<div id=t></div>");
        perform_test_driver(&engine, &mut page, &touch_actions(&[(50, 50)])).unwrap();
        let log = engine.eval_in_page(&mut page, "log.join()");
        assert!(log.contains("pointerdown:touch") && log.contains("touchstart") && log.contains("touchend"), "{log}");
        assert!(log.contains("mousedown") && log.contains("click"), "{log}");
        assert!(!log.contains("pointerdown:mouse"), "{log}");
    }

    #[test]
    fn touch_double_tap_fires_dblclick_even_when_pointerdown_is_cancelled() {
        let mut engine = Engine::new_bundled_fonts_only();
        let mut page = touch_page(&mut engine, "<div id=t></div>");
        engine.eval_in_page(&mut page, "t.addEventListener('pointerdown', e => e.preventDefault()); t.addEventListener('dblclick', e => log.push('dblclick:' + e.detail))");
        let tap = [json!({"type": "pointerDown", "button": 0}), json!({"type": "pointerUp", "button": 0})];
        let mut actions = vec![json!({"type": "pointerMove", "x": 50, "y": 50})];
        actions.extend(tap.iter().cloned());
        actions.push(json!({"type": "pause", "duration": 50}));
        actions.extend(tap.iter().cloned());
        let req = json!({"action": "actions", "sources": [{"type": "pointer", "id": "finger", "parameters": {"pointerType": "touch"}, "actions": actions}]});
        perform_test_driver(&engine, &mut page, &req).unwrap();
        let log = engine.eval_in_page(&mut page, "log.join()");
        assert!(log.contains("dblclick:2"), "{log}");
        assert!(!log.contains("mousedown"), "{log}");
    }

    #[test]
    fn touch_drag_pans_the_page_unless_touch_action_forbids_it() {
        for (style, scrolls) in [("", true), ("touch-action: none", false), ("touch-action: pan-x", false)] {
            let mut engine = Engine::new_bundled_fonts_only();
            let mut page = touch_page(&mut engine, &format!("<div id=t style='{style}'></div><div style='height: 3000px'></div>"));
            perform_test_driver(&engine, &mut page, &touch_actions(&[(50, 200), (50, 180), (50, 120), (50, 100)])).unwrap();
            let log = engine.eval_in_page(&mut page, "log.join()");
            if scrolls {
                assert_eq!(page.page_scroll.1, 100.0, "{log}");
                assert!(log.contains("pointercancel") && !log.contains("pointerup"), "{log}");
            } else {
                assert_eq!(page.page_scroll.1, 0.0, "{log}");
                assert!(log.contains("pointerup:touch") && !log.contains("pointercancel"), "{log}");
            }
            assert!(!log.contains("click"), "{log}");
        }
    }
}
