//! A worker's collector runs between its tasks: a worker that produces
//! garbage does not keep it, and state kept across messages survives
//! collections (also with the collector forced to run at every safe point).

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rabbithole_engine::net::Url;
use rabbithole_engine::{teardown_finish, Engine, Page, Viewport, LIVE_REALMS};

const VIEW: Viewport = Viewport { width: 800.0, height: 600.0 };

/// The tests share the process-wide realm counter and the environment.
static SERIAL: Mutex<()> = Mutex::new(());

/// A counter kept across messages, garbage made on every message and a
/// busy loop on request.
const WORKER: &str = "var count = 0;
var kept = { items: [] };
onmessage = function (e) {
  var m = e.data;
  if (m === 'ping') { count++; kept.items.push({ n: count }); postMessage('pong ' + count + ' ' + kept.items.length); }
  else if (m === 'churn') {
    var t = 0;
    for (var round = 0; round < 40; round++) {
      var junk = [];
      for (var i = 0; i < 20000; i++) junk.push({ a: i, b: [i, i + 1] });
      t += junk.length;
    }
    postMessage('churned ' + t + ' ' + kept.items.length);
  }
  else if (m === 'churnp') {
    // The same garbage made inside a Promise executor: a native that is not
    // collector-safe is on the stack for the whole task.
    new Promise(function (resolve) {
      var t = 0;
      for (var round = 0; round < 40; round++) {
        var junk = [];
        for (var i = 0; i < 20000; i++) junk.push({ a: i, b: [i, i + 1] });
        t += junk.length;
      }
      resolve(t);
    }).then(function (t) { postMessage('churnedp ' + t + ' ' + kept.items.length); });
  }
  else if (m === 'types') postMessage('long tasks ' + PerformanceObserver.supportedEntryTypes.includes('longtask') + ' ' + PerformanceObserver.supportedEntryTypes.includes('mark'));
  else if (m === 'bye') { postMessage('closing'); close(); }
};
postMessage('ready');";

const PAGE: &str = "<!doctype html><script>
var w = new Worker('/w');
var log = [];
w.onmessage = function (e) { log.push(e.data); document.title = log.length + ':' + e.data; };
function send(m) { w.postMessage(m); }
</script>";

const FRAME_PAGE: &str = "<!doctype html><iframe src='/inner'></iframe>";

const INNER: &str = "<!doctype html><script>
var w = new Worker('/w');
w.onmessage = function (e) { top.document.title = e.data; };
function send(m) { w.postMessage(m); }
</script>";

fn serve() -> String {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let Ok(mut stream) = stream else { break };
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let path = line.split_whitespace().nth(1).unwrap_or_default().to_string();
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                }
                let (ct, body) = match path.as_str() {
                    "/page" => ("text/html", PAGE),
                    "/framed" => ("text/html", FRAME_PAGE),
                    "/inner" => ("text/html", INNER),
                    "/w" => ("text/javascript", WORKER),
                    _ => ("text/plain", ""),
                };
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    origin
}

fn new_engine() -> Engine {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    engine
}

fn open(engine: &mut Engine, origin: &str, path: &str) -> Page {
    let url = Url::parse(&format!("{origin}{path}")).unwrap();
    let Ok(rabbithole_engine::Loaded::Page(loaded)) = engine.loader.load_request(&rabbithole_engine::Request::get(url), VIEW) else { panic!("page load failed") };
    engine.build_page(loaded, VIEW)
}

fn title(page: &Page) -> String {
    page.doc.title().unwrap_or_default()
}

fn tick_until(engine: &mut Engine, page: &mut Page, what: &str, done: &dyn Fn(&Page) -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !done(page) && Instant::now() < end {
        let _ = engine.tick(page);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(done(page), "timed out waiting for {what}; title is {:?}", title(page));
}

/// Run `send('<m>')` in the page (or its first frame) and wait for the title to satisfy `done`.
fn say(engine: &mut Engine, page: &mut Page, framed: bool, m: &str, done: &dyn Fn(&str) -> bool) {
    let js = format!("send('{m}')");
    if framed {
        let child = page.frames.children[0].page.as_mut().expect("the frame's page");
        engine.eval_in_page(child, &js);
    } else {
        engine.eval_in_page(page, &js);
    }
    tick_until(engine, page, m, &|p| done(&title(p)));
}

fn worker_heap(engine: &Engine, page: &mut Page) -> serde_json::Value {
    let r = engine.memory_json(&mut [("tab".to_string(), page)], false);
    let heaps = r["tabs"][0]["js"].as_array().unwrap().clone();
    heaps.into_iter().find(|h| h["realm"].as_str().unwrap_or("").contains("worker")).expect("a worker heap in the report")
}

/// Sets `RH_GC_STRESS` for a run and puts back what the environment had, even when the run panics.
struct StressEnv(Option<std::ffi::OsString>);

impl StressEnv {
    fn set(stress: bool) -> StressEnv {
        let inherited = std::env::var_os("RH_GC_STRESS");
        // SAFETY: the tests of this file run one at a time (SERIAL).
        unsafe {
            if stress {
                std::env::set_var("RH_GC_STRESS", "inc");
            } else {
                std::env::remove_var("RH_GC_STRESS");
            }
        }
        StressEnv(inherited)
    }
}

impl Drop for StressEnv {
    fn drop(&mut self) {
        // SAFETY: as in `set`.
        unsafe {
            match self.0.take() {
                Some(v) => std::env::set_var("RH_GC_STRESS", v),
                None => std::env::remove_var("RH_GC_STRESS"),
            }
        }
    }
}

fn run(framed: bool, stress: bool) {
    let origin = serve();
    // The collector mode is read when a realm is made. A run that is not about
    // the forced collector must not inherit one from the environment (the CI
    // sets it for the whole suite): 1.6 million objects of garbage collected
    // at every safe point takes minutes on a slow host, and whether it did
    // depended on which test took the lock first. Restored at the end.
    let _env = StressEnv::set(stress);
    let mut engine = new_engine();
    let mut page = open(&mut engine, &origin, if framed { "/framed" } else { "/page" });
    tick_until(&mut engine, &mut page, "ready", &|p| title(p).ends_with("ready"));
    // State kept across messages survives collections between them.
    for n in 1..=5 {
        say(&mut engine, &mut page, framed, "ping", &|t| t.ends_with(&format!("pong {n} {n}")));
    }
    // A busy loop making garbage: the answer is right, the garbage is not kept.
    say(&mut engine, &mut page, framed, "churn", &|t| t.contains("churned 800000 5"));
    for _ in 0..40 {
        let _ = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    // Messages after the churn still see the state.
    say(&mut engine, &mut page, framed, "ping", &|t| t.ends_with("pong 6 6"));
    // (A cycle can be under way when the churn ends: a slow machine needs more
    // ticks to finish it. Known: on a heavily loaded machine this fails once in some hundreds
    // of runs. A slow last cycle keeps what was made while it ran, and nothing
    // starts another one until the worker works again.)
    let started = Instant::now();
    let h = loop {
        let h = worker_heap(&engine, &mut page);
        if h["live_objects"].as_u64().unwrap() < 200_000 || started.elapsed() > Duration::from_secs(30) { break h; }
        let _ = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    };
    eprintln!("the garbage of a busy worker is gone {:?} after its work: live {}", started.elapsed(), h["live_objects"]);
    let live = h["live_objects"].as_u64().unwrap();
    // (Nobody gives this worker idle time, so what the collector lets a busy
    // script allocate between two cycles may still be there: see `gc_headroom`.
    // It made 1.6 million objects.)
    assert!(live < 200_000, "the worker's garbage was collected between tasks: {h}");
    drop(page);
    teardown_finish();
}

#[test]
fn worker_garbage_is_collected_between_tasks_and_state_survives() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    run(false, false);
}

/// What drives the page after a worker task made 1.6 million objects of garbage.
#[derive(Clone, Copy, PartialEq)]
enum Drive {
    /// Only `engine.tick` (no idle time at all).
    TicksOnly,
    /// `engine.tick` and `engine.idle_gc` between ticks (what the app does when idle).
    WithIdleTime,
    /// `engine.tick` only, while a page script keeps the thread busy with short tasks back to back.
    BusyPage,
}

/// Run the executor churn in the worker and wait for its heap to get clean.
/// Without `RH_GC_STRESS`: under it garbage never piles up, so the table of
/// objects does not grow and there is nothing to give back.
fn executor_garbage_is_collected(drive: Drive) {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let _env = StressEnv::set(false);
    let origin = serve();
    let mut engine = new_engine();
    let mut page = open(&mut engine, &origin, "/page");
    tick_until(&mut engine, &mut page, "ready", &|p| title(p).ends_with("ready"));
    say(&mut engine, &mut page, false, "ping", &|t| t.ends_with("pong 1 1"));
    if drive == Drive::BusyPage {
        // Short tasks back to back, never idle: the thread is saturated.
        engine.eval_in_page(&mut page, "(function spin() { var t = Date.now(); while (Date.now() - t < 3) {} setTimeout(spin, 0); })();");
    }
    say(&mut engine, &mut page, false, "churnp", &|t| t.contains("churnedp 800000 1"));
    let started = Instant::now();
    let mut ticks = 0;
    let mut clean = false;
    while started.elapsed() < Duration::from_secs(60) {
        let _ = engine.tick(&mut page);
        if drive == Drive::WithIdleTime {
            engine.idle_gc(&mut page, Instant::now() + Duration::from_millis(4));
        }
        ticks += 1;
        if worker_heap(&engine, &mut page)["live_objects"].as_u64().unwrap() < 100_000 {
            clean = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let h = worker_heap(&engine, &mut page);
    eprintln!("worker heap clean after {ticks} ticks in {:?}: live {} slots {}", started.elapsed(), h["live_objects"], h["slots"]);
    assert!(clean, "the garbage of the executor was collected after the task ({ticks} ticks, {:?}): {h}", started.elapsed());
    // The table follows: one more cycle after the big one lets its empty tail go.
    // (Not while the numbers of freed objects are held back, see `Heap::trim_slots`.)
    let held_back = std::env::var("RH_GC_QUARANTINE").is_ok_and(|v| v != "0");
    let shrinking = Instant::now();
    let mut table_ticks = 0;
    while !held_back {
        let _ = engine.tick(&mut page);
        if drive == Drive::WithIdleTime {
            engine.idle_gc(&mut page, Instant::now() + Duration::from_millis(4));
        }
        table_ticks += 1;
        let h = worker_heap(&engine, &mut page);
        let (live, slots) = (h["live_objects"].as_u64().unwrap(), h["slots"].as_u64().unwrap());
        // (A table that is an eighth full or more is left as it is, see `Realm::gc_followup_pending`.)
        if slots <= (live * 4 + 50_000).max(live * 8) {
            eprintln!("worker table near its live size after {table_ticks} more ticks in {:?}: live {live} slots {slots}", shrinking.elapsed());
            break;
        }
        assert!(shrinking.elapsed() < Duration::from_secs(30), "the table of the quiet worker shrank: live {live}, slots {slots}: {h}");
        std::thread::sleep(Duration::from_millis(2));
    }
    say(&mut engine, &mut page, false, "ping", &|t| t.ends_with("pong 2 2"));
    if drive != Drive::BusyPage {
        // Once the heap is clean nothing keeps the page ticking for the worker's sake.
        // (The last cycle may still be ending: a busy machine takes longer.)
        let resting = Instant::now();
        while page.next_script_due().is_some() && resting.elapsed() < Duration::from_secs(20) {
            let _ = engine.tick(&mut page);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(page.next_script_due().is_none(), "no tick is due once the worker heap is clean: {:?}", page.next_script_due());
    }
}

#[test]
fn garbage_made_inside_a_promise_executor_is_collected_after_the_task() {
    executor_garbage_is_collected(Drive::TicksOnly);
}

#[test]
fn executor_garbage_is_collected_with_idle_time() {
    executor_garbage_is_collected(Drive::WithIdleTime);
}

#[test]
fn executor_garbage_is_collected_on_a_busy_page_without_idle_time() {
    executor_garbage_is_collected(Drive::BusyPage);
}

#[test]
fn worker_state_survives_collections_at_every_safe_point() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    run(false, true);
}

#[test]
fn worker_in_an_iframe_is_collected_too() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    run(true, false);
}

/// The long tasks of a worker are not observed, so nothing is kept of them.
#[test]
fn long_tasks_of_a_worker_leave_no_entries() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let origin = serve();
    let mut engine = new_engine();
    let mut page = open(&mut engine, &origin, "/page");
    tick_until(&mut engine, &mut page, "ready", &|p| title(p).ends_with("ready"));
    say(&mut engine, &mut page, false, "types", &|t| t.ends_with("long tasks false true"));
    assert_eq!(engine.eval_in_page(&mut page, "PerformanceObserver.supportedEntryTypes.includes('longtask')").trim(), "true");
    drop(page);
    teardown_finish();
}

#[test]
fn worker_terminated_between_collection_slices_is_dropped() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let origin = serve();
    let mut engine = new_engine();
    let base = LIVE_REALMS.load(std::sync::atomic::Ordering::Relaxed);
    let mut page = open(&mut engine, &origin, "/page");
    tick_until(&mut engine, &mut page, "ready", &|p| title(p).ends_with("ready"));
    // Garbage in the worker's heap, a collection under way when it ends.
    engine.eval_in_page(&mut page, "send('churn'); setTimeout(function () { w.terminate(); document.title = 'gone'; }, 30);");
    tick_until(&mut engine, &mut page, "terminate", &|p| title(p) == "gone");
    for _ in 0..40 {
        let _ = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    teardown_finish();
    assert_eq!(LIVE_REALMS.load(std::sync::atomic::Ordering::Relaxed), base + 1, "only the page's realm is left");
    assert!(page.next_script_due().is_none(), "no tick is due for a terminated worker: {:?}", page.next_script_due());
    drop(page);
    teardown_finish();
    assert_eq!(LIVE_REALMS.load(std::sync::atomic::Ordering::Relaxed), base);
}

#[test]
fn worker_that_closes_itself_after_garbage_is_dropped() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let origin = serve();
    let mut engine = new_engine();
    let base = LIVE_REALMS.load(std::sync::atomic::Ordering::Relaxed);
    let mut page = open(&mut engine, &origin, "/page");
    tick_until(&mut engine, &mut page, "ready", &|p| title(p).ends_with("ready"));
    say(&mut engine, &mut page, false, "churn", &|t| t.contains("churned"));
    say(&mut engine, &mut page, false, "bye", &|t| t.ends_with("closing"));
    for _ in 0..40 {
        let _ = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    teardown_finish();
    assert_eq!(LIVE_REALMS.load(std::sync::atomic::Ordering::Relaxed), base + 1);
    assert!(page.next_script_due().is_none(), "no tick is due for a worker that closed itself: {:?}", page.next_script_due());
    drop(page);
    teardown_finish();
    assert_eq!(LIVE_REALMS.load(std::sync::atomic::Ordering::Relaxed), base);
}

#[test]
fn idle_collection_reaches_a_quiet_worker() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let origin = serve();
    let mut engine = new_engine();
    let mut page = open(&mut engine, &origin, "/page");
    tick_until(&mut engine, &mut page, "ready", &|p| title(p).ends_with("ready"));
    say(&mut engine, &mut page, false, "churn", &|t| t.contains("churned 800000 0"));
    // No more messages: the page's idle time carries the worker's collection on.
    let end = Instant::now() + Duration::from_secs(20);
    while engine.idle_gc(&mut page, Instant::now() + Duration::from_millis(20)) && Instant::now() < end {}
    let h = worker_heap(&engine, &mut page);
    assert!(h["live_objects"].as_u64().unwrap() < 100_000, "the quiet worker's garbage was collected in idle time: {h}");
}

#[test]
fn explicit_collection_reaches_the_workers() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let origin = serve();
    let mut engine = new_engine();
    let mut page = open(&mut engine, &origin, "/page");
    tick_until(&mut engine, &mut page, "ready", &|p| title(p).ends_with("ready"));
    say(&mut engine, &mut page, false, "churn", &|t| t.contains("churned 800000 0"));
    // (The cycle that follows one under script may have freed it already.)
    let before = worker_heap(&engine, &mut page)["live_objects"].as_u64().unwrap();
    let freed = page.collect_garbage();
    assert!(freed > 0 || before < 100_000, "the collection freed the worker's garbage: {before} before");
    let h = worker_heap(&engine, &mut page);
    assert!(h["live_objects"].as_u64().unwrap() < 100_000, "the worker heap was collected: {h}");
    let freed_again = page.compact_garbage();
    let h = worker_heap(&engine, &mut page);
    assert!(h["live_objects"].as_u64().unwrap() < 100_000, "and stays collected after a trim ({freed_again} more freed): {h}");
}
