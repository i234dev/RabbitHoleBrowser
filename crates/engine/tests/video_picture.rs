//! A video's `readyState` reaches HAVE_CURRENT_DATA once the page holds its
//! first picture, so that what the page draws at `loadeddata`, `canplay`,
//! a resolved `play()` or a video frame callback is that picture. Where no
//! picture comes, the events still do.

use std::io::{BufRead as _, Write as _};
use std::time::{Duration, Instant};

const WEBM: &[u8] = include_bytes!("../../media/tests/fixtures/red-av1.webm");
const OTHER: &[u8] = include_bytes!("../../media/tests/fixtures/blue-vp9.webm");
const TONE: &[u8] = include_bytes!("../../media/tests/fixtures/tone.webm");
const BLUE: &[u8] = include_bytes!("fixtures/images/blue_40x20.png");

fn serve(page: String) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}/", listener.local_addr().unwrap());
    let page = std::sync::Arc::new(page);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let page = page.clone();
            std::thread::spawn(move || {
                let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                if reader.read_line(&mut first).unwrap_or(0) == 0 { return; }
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) <= 2 { break; }
                }
                let (mime, body) = match first.split(' ').nth(1).unwrap_or("").split('?').next().unwrap_or("") {
                    "/v.webm" => ("video/webm", WEBM),
                    "/b.webm" => ("video/webm", OTHER),
                    "/tone.webm" => ("video/webm", TONE),
                    "/blue.png" => ("image/png", BLUE),
                    "/none.webm" => ("video/webm", &[][..]),
                    _ => ("text/html", page.as_bytes()),
                };
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(body);
            });
        }
    });
    origin
}

/// `watch(setup, url)` answers, for a new video, what a canvas got from it at
/// each of the four moments: 1 its picture, 0 nothing.
const LIBRARY: &str = r#"
var out = [], done = false;
function drawn(v) {
  const c = document.createElement('canvas'); c.width = c.height = 1;
  const x = c.getContext('2d'); x.drawImage(v, 0, 0, 1, 1);
  return x.getImageData(0, 0, 1, 1).data[0] > 200 ? 1 : 0;
}
function watch(setup, url) {
  const v = document.createElement('video');
  v.muted = true; v.preload = 'auto';
  setup(v);
  const moments = ['loadeddata', 'canplay'].map(type => new Promise(resolve => v.addEventListener(type, () => resolve(drawn(v)), { once: true })));
  moments.push(new Promise(resolve => v.requestVideoFrameCallback(() => resolve(drawn(v)))));
  v.src = url;
  moments.push(v.play().then(() => drawn(v), e => e.name));
  return Promise.all(moments).then(got => got.join(''));
}
async function main(cases) {
  await Promise.all(Object.entries(cases).map(async ([name, source]) => out.push(name + ':' + await source())));
  done = true;
}
"#;

/// Runs `cases` in a page whose videos decode their first picture after `delay`.
fn run(cases: &str, hidden: bool, delay: Duration) -> (String, Duration) {
    rabbithole_script::delay_video_pictures(delay);
    let page = format!("<!doctype html><body><script>{LIBRARY}</script><script>main({{{cases}}})</script>");
    let origin = serve(page);
    let mut engine = rabbithole_engine::Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    rabbithole_script::set_page_hidden(hidden);
    rabbithole_script::set_autoplay_allowed(true);
    let mut page = engine.load(&origin, rabbithole_engine::Viewport { width: 640.0, height: 480.0 }).unwrap();
    let start = Instant::now();
    while engine.eval_in_page(&mut page, "done") != "true" {
        assert!(start.elapsed() < Duration::from_secs(30), "did not finish: {} {:?}", engine.eval_in_page(&mut page, "out.join(' ')"), page.take_console());
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(2));
    }
    let got = engine.eval_in_page(&mut page, "out.sort().join(' ')").trim_matches('\'').to_string();
    rabbithole_script::set_page_hidden(false);
    (got, start.elapsed())
}

/// Long enough after the data is there, well within what `readyState` waits.
const SLOW: Duration = Duration::from_millis(500);

#[test]
fn what_is_drawn_when_a_video_has_data_is_its_picture() {
    let cases: Vec<String> = (10..14).map(|i| format!("v{i}: () => watch(v => document.body.appendChild(v), '/v.webm?{i}')")).collect();
    let want: Vec<String> = (10..14).map(|i| format!("v{i}:1111")).collect();
    assert_eq!(run(&cases.join(", "), false, SLOW).0, want.join(" "));
    // Longer than the whole video: its end waits for the data too.
    let played = "once: () => watch(v => document.body.appendChild(v), '/v.webm')";
    assert_eq!(run(played, false, Duration::from_millis(2000)).0, "once:1111");
}

#[test]
fn a_video_that_is_not_seen_still_gets_its_picture_and_events() {
    let cases = "detached: () => watch(v => {}, '/v.webm'), \
        none: () => watch(v => { v.style.display = 'none'; document.body.appendChild(v); }, '/v.webm'), \
        off: () => watch(v => { v.style.cssText = 'position:absolute;top:100000px'; document.body.appendChild(v); }, '/v.webm')";
    for hidden in [false, true] {
        assert_eq!(run(cases, hidden, SLOW).0, "detached:1111 none:1111 off:1111", "hidden page: {hidden}");
    }
}

#[test]
fn a_video_that_gives_no_picture_holds_no_event_back_for_long() {
    let (got, took) = run("audio: () => watch(v => {}, '/tone.webm')", false, Duration::ZERO);
    assert!(got.starts_with("audio:00") && took < Duration::from_millis(2500), "{got} after {took:?}");
    // A video track whose picture never comes: the events come after the hold.
    let (got, took) = run("lost: () => watch(v => document.body.appendChild(v), '/v.webm')", false, Duration::from_secs(60));
    assert!(got.starts_with("lost:00") && took >= Duration::from_millis(2500) && took < Duration::from_secs(10), "{got} after {took:?}");
}

/// A second source on a video that already shows a picture, where no picture
/// is being taken (far off screen, parked there, or in a hidden page): the
/// data is announced without waiting for the hold to run out.
#[test]
fn a_new_source_far_off_screen_is_not_held_back() {
    let again = |parked: u32| format!("async () => {{ \
        const v = document.createElement('video'); v.muted = true; v.loop = true; v.preload = 'auto'; \
        v.style.cssText = 'position:absolute;top:100000px'; document.body.appendChild(v); \
        const data = () => new Promise(resolve => v.addEventListener('loadeddata', resolve, {{ once: true }})); \
        let next = data(); v.src = '/v.webm'; await next; \
        if ({parked}) {{ await v.play(); await new Promise(resolve => setTimeout(resolve, {parked})); }} \
        const start = performance.now(); next = data(); v.src = '/v.webm?2'; await next; \
        const took = performance.now() - start; \
        return took < 2000 ? drawn(v) : Math.round(took); }}");
    for hidden in [false, true] {
        let cases = format!("paused: {}, parked: {}", again(0), again(1200));
        assert_eq!(run(&cases, hidden, Duration::ZERO).0, "parked:1 paused:1", "hidden page: {hidden}");
    }
}

/// What the box of a video shows.
fn color(engine: &rabbithole_engine::Engine, page: &rabbithole_engine::Page) -> u32 {
    let mut canvas = rabbithole_gfx::Canvas::new(200, 100);
    engine.render(page, &mut canvas, 0.0, 0.0);
    canvas.data[20 * 200 + 20] & 0xff_ffff
}

#[test]
fn a_load_that_starts_over_takes_the_picture_away() {
    let page = "<!doctype html><style>body{margin:0}video{width:40px;height:40px;object-fit:fill}</style>\
        <video muted poster=/blue.png></video><script>var v = document.querySelector('video');</script>";
    let mut engine = rabbithole_engine::Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load(&serve(page.to_string()), rabbithole_engine::Viewport { width: 200.0, height: 100.0 }).unwrap();
    let mut shows = |script: &str, red: bool| {
        engine.eval_in_page(&mut page, script);
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            engine.tick(&mut page);
            let now = color(&engine, &page);
            if if red { now >> 16 > 200 && now & 0xffff < 0x4040 } else { now == 0x0000ff } {
                break;
            }
            assert!(Instant::now() < end, "{script}: {now:06x}");
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    shows("", false);
    shows("v.src = '/v.webm'", true);
    shows("v.load()", true);
    shows("v.removeAttribute('src'); v.load()", false);
    shows("v.src = '/v.webm'", true);
    shows("v.src = '/none.webm'", false);
}

/// The data is announced in the poll that takes the first picture: a page
/// never sees a picture it can draw on a video that has none yet.
#[test]
fn a_video_has_data_as_soon_as_the_page_holds_its_picture() {
    let cases = "held: () => new Promise(resolve => { \
        const v = document.createElement('video'); v.muted = true; v.preload = 'auto'; \
        const real = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'readyState').get; \
        Object.defineProperty(v, 'readyState', { get: () => 4 }); \
        let early = 0; \
        const timer = setInterval(() => { if (!drawn(v)) return; if (real.call(v) < 2) early++; else { clearInterval(timer); resolve(early); } }, 2); \
        v.src = '/v.webm'; })";
    assert_eq!(run(cases, false, Duration::ZERO).0, "held:0");
}

/// A load started by an event handler of a video, or its removal, leaves the
/// polls nothing to say about the old one; and they ask a video nothing
/// through functions the page can replace.
#[test]
fn page_code_between_and_during_polls_leaves_a_video_right() {
    let cases = r#"
    changed: () => new Promise(resolve => {
      const v = document.createElement('video'); v.muted = true; v.preload = 'auto';
      let switched = false, old = 0, ended = 0;
      const data = [];
      v.addEventListener('loadeddata', () => { if (switched) data.push(v.currentSrc.split('/').pop()); });
      v.addEventListener('ended', () => { if (switched) ended++; });
      v.addEventListener('loadeddata', () => { switched = true; v.src = '/b.webm'; }, { once: true });
      const timer = setInterval(() => {
        if (!switched) return;
        old += drawn(v);
        if (!data.length || v.readyState < 4) return;
        clearInterval(timer);
        setTimeout(() => resolve([old, data.join(), ended, v.ended, v.error === null].join('/')), 300);
      }, 2);
      v.src = '/v.webm';
    }),
    replaced: () => new Promise(resolve => {
      const v = document.createElement('video'); v.muted = true; v.preload = 'auto';
      let calls = 0;
      v.hasAttribute = function (name) { calls++; return Element.prototype.hasAttribute.call(this, name); };
      Object.defineProperty(v, 'localName', { get: () => { calls++; return 'video'; } });
      v.addEventListener('ended', () => setTimeout(() => resolve(calls), 300), { once: true });
      v.src = '/v.webm';
      v.play().catch(() => {});
    }),
    removed: () => new Promise(resolve => {
      const v = document.createElement('video'); v.muted = true; v.preload = 'auto';
      document.body.appendChild(v);
      v.addEventListener('loadeddata', () => { v.remove(); setTimeout(() => resolve([v.readyState, v.error === null].join('/')), 300); }, { once: true });
      v.src = '/v.webm';
    }),
    errors: async () => {
      let errors = 0;
      addEventListener('error', () => errors++);
      const report = console.error;
      console.error = function (...args) { errors++; report.apply(this, args); };
      await new Promise(r => setTimeout(r, 4000));
      return errors;
    },
"#;
    let want = "changed:0/b.webm/0/false/true errors:0 removed:4/true replaced:0";
    assert_eq!(run(cases, false, Duration::ZERO).0, want);
}
