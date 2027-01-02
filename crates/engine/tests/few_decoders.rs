//! A phone decodes few videos at once and a list has many: those out of sight
//! lend their decoders, and neither the page nor who watches notices.

use rabbithole_engine::net::Url;
use rabbithole_engine::gfx::Canvas;
use rabbithole_engine::script::{delay_video_pictures, perf::live_decoders, set_all_in_use, set_page_hidden, set_video_stream_limit};
use rabbithole_engine::{Engine, Page, Viewport};

const CLIP: &[u8] = include_bytes!("../../media/tests/fixtures/blue-vp9.webm");
const SOUND: &[u8] = include_bytes!("../../media/tests/fixtures/blue-vp9-tone.webm");
const PARTS: &[u8] = include_bytes!("../../media/tests/fixtures/green-h264-frag.mp4");

/// A list of posts, each with its player in a shadow tree. `setup` gets the
/// video, and the bytes and the type of a clip.
fn feed(player: &str, setup: &str, after: &str) -> String {
    let list = |b: &[u8]| b.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
    let (bytes, parts, sound) = (list(CLIP), list(PARTS), list(SOUND));
    format!("<!doctype html><style>body{{margin:0;font:16px sans-serif}} x-post{{display:block;margin:0 0 20px}}</style><main id=list></main><script>
        const CLIP = new Uint8Array([{bytes}]), H264 = 'video/mp4; codecs=\"avc1.42E01E\"', [TYPE, PARTS] = MediaSource.isTypeSupported(H264) ? [H264, new Uint8Array([{parts}])] : ['video/webm; codecs=\"vp9\"', CLIP];
        const file = () => URL.createObjectURL(new Blob([CLIP], {{ type: 'video/webm' }}));
        const sound = () => URL.createObjectURL(new Blob([new Uint8Array([{sound}])], {{ type: 'video/webm' }}));
        const stream = () => {{ const m = new MediaSource(); m.addEventListener('sourceopen', () => {{ const b = m.addSourceBuffer(TYPE); b.addEventListener('updateend', () => m.readyState === 'open' && m.endOfStream(), {{ once: true }}); b.appendBuffer(PARTS); }}); return URL.createObjectURL(m); }};
        const seen = (el, fn) => {{ const o = new IntersectionObserver(l => {{ if (l.some(e => e.isIntersecting)) {{ o.disconnect(); fn(); }} }}, {{ threshold: .5 }}); o.observe(el); }};
        window.log = []; window.vs = [];
        customElements.define('x-player', class extends HTMLElement {{ connectedCallback() {{
            const r = this.attachShadow({{ mode: 'open' }}); r.innerHTML = `{player}`; const v = r.querySelector('video'); vs.push(v);
            const play = () => v.play().then(() => log.push('played'), e => log.push(e.name));
            {setup} }} }});
        customElements.define('x-post', class extends HTMLElement {{ connectedCallback() {{ this.attachShadow({{ mode: 'open' }}).innerHTML = '<h3><slot name=title></slot></h3><div style=\"position:relative\"><slot name=media></slot></div><slot name=text></slot>'; }} }});
        for (let i = 0; i < 12; i++) document.getElementById('list').insertAdjacentHTML('beforeend', `<x-post><span slot=title>Post ${{i}}</span><x-player slot=media></x-player><p slot=text>What somebody wrote about this today, in a line or two, so that there is something to read under it.</p></x-post>`);
        {after}</script>")
}

const PLAIN: &str = "<style>:host{display:block} video{display:block;width:100%;height:300px}</style><video muted loop playsinline></video>";

fn settle(e: &mut Engine, page: &mut Page, ms: u64) {
    let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    while std::time::Instant::now() < end {
        e.tick(page);
        let _ = e.update_rendering(page);
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
    e.restyle(page);
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

fn load(html: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let mut page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 400.0, height: 700.0 });
    settle(&mut e, &mut page, 900);
    (e, page)
}

/// Of each video whose middle is in view: does it play, or wait with our
/// button? And does a tap there start it?
fn buttons(e: &mut Engine, page: &mut Page) -> Vec<(&'static str, bool)> {
    let at = eval(e, page, "vs.map((v, i) => { const r = v.getBoundingClientRect(); return [i, r.left + r.width / 2, r.top + r.height / 2, +!v.paused]; }).filter(m => m[2] > 0 && m[2] < innerHeight).join(' ')");
    at.split(' ').map(|m| {
        let m: Vec<f32> = m.split(',').map(|n| n.parse().unwrap()).collect();
        let shown = page.doc.media_ui.iter().any(|(&n, ui)| ui.blocked && page.video_button_visible_at(n, m[1], m[2]));
        let state = if m[3] == 1.0 { "plays" } else if shown { "waits" } else { "nothing" };
        if state != "plays" { e.click_at(page, m[1], m[2], Default::default()); }
        settle(e, page, 60);
        (state, eval(e, page, &format!("String(vs[{}].paused)", m[0])) == "false")
    }).collect()
}


/// The decoders of the process are counted, so one test at a time.
fn few(limit: usize) -> impl Drop {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    struct Few(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);
    impl Drop for Few {
        fn drop(&mut self) {
            set_video_stream_limit(None);
            set_all_in_use(false);
            set_page_hidden(false);
        }
    }
    let one = Few(ONE.lock().unwrap_or_else(|e| e.into_inner()));
    set_video_stream_limit(Some(limit));
    one
}

/// What `js` answers once it is `want`, or what it still answers after a second.
/// (A clip that starts over has no picture for some 50 ms, twice a second with
/// these short ones: one look can fall on that.)
fn soon(e: &mut Engine, page: &mut Page, js: &str, want: impl Fn(&str) -> bool) -> String {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(1);
    loop {
        let got = eval(e, page, js);
        if want(&got) || std::time::Instant::now() >= end { return got; }
        settle(e, page, 30);
    }
}

const HEARS: &str = "['error', 'emptied', 'abort', 'pause', 'waiting', 'stalled'].forEach(t => v.addEventListener(t, () => log.push(t + vs.indexOf(v))));";
const EACH: &str = "seen(v, play);";
const POST: f32 = 420.0;

fn to(e: &mut Engine, page: &mut Page, y: f32, ms: u64) {
    e.set_page_scroll(page, 0.0, y);
    settle(e, page, ms);
}

fn number(e: &Engine, page: &mut Page, js: &str) -> f64 {
    let got = eval(e, page, &format!("String({js})"));
    got.parse().unwrap_or_else(|_| panic!("{js}: {got}"))
}

/// Down and up, twice: each plays when it is its turn, and shows its picture.
#[test]
fn every_video_of_a_long_list_plays_whenever_it_is_seen() {
    let _few = few(3);
    let pauses = "new IntersectionObserver(l => l.at(-1).isIntersecting ? play() : v.pause(), { threshold: .1 }).observe(v);";
    for (what, setup) in [("left playing", EACH), ("paused by the page out of sight", pauses)] {
        for src in ["file()", "stream()"] {
            let (mut e, mut page) = load(&feed(PLAIN, &format!("v.src = {src}; {HEARS} {setup}"), ""));
            for at in [0, 3, 6, 9, 5, 0, 6, 0] {
                to(&mut e, &mut page, at as f32 * POST, 700);
                let all = buttons(&mut e, &mut page);
                assert!(!all.is_empty() && all.iter().all(|b| b.0 != "nothing" && b.1), "{what}, {src} at {at}: {all:?}");
                settle(&mut e, &mut page, 700);
                let on = soon(&mut e, &mut page, "vs.filter(v => { const r = v.getBoundingClientRect(), m = r.top + r.height / 2; return m > 0 && m < innerHeight; }).map(v => +(!v.paused && v.readyState >= 2 && v.getVideoPlaybackQuality().totalVideoFrames > 0)).join('')", |on| on.bytes().all(|b| b == b'1'));
                assert!(on.bytes().all(|b| b == b'1'), "{what}, {src} at {at}: {on}");
                assert!(live_decoders() <= 3, "{what}, {src} at {at}: {}", live_decoders());
            }
            let log = eval(&e, &mut page, "log.join()");
            assert!(!["error", "emptied", "abort"].iter().any(|t| log.contains(t)), "{what}, {src}: {log}");
            assert!(what != "left playing" || !log.contains("pause"), "{what}, {src}: {log}");
        }
    }
}

/// The first video plays, is left behind and lends its decoder.
fn lent(setup: &str) -> (Engine, Page) {
    let (mut e, mut page) = load(&feed(PLAIN, &format!("v.src = stream(); {HEARS} {setup} {EACH}"), ""));
    assert!(buttons(&mut e, &mut page).iter().all(|b| b.1));
    settle(&mut e, &mut page, 600);
    eval(&e, &mut page, "log.length = 0; 0");
    for at in [3.0, 6.0] {
        to(&mut e, &mut page, at * POST, 700);
        assert!(buttons(&mut e, &mut page).iter().all(|b| b.1));
        settle(&mut e, &mut page, 500);
    }
    (e, page)
}

const FIRST: &str = "[vs[0].paused, vs[0].ended, vs[0].readyState, vs[0].muted, vs[0].volume, log.filter(l => l.endsWith('0')).join('+')].join()";

#[test]
fn the_page_of_a_video_that_lends_hears_of_nothing() {
    let _few = few(2);
    let (mut e, mut page) = lent("v.volume = .5; v.playbackRate = .0625;");
    assert_eq!(eval(&e, &mut page, FIRST), "false,false,4,true,0.5,");
    // Its time goes on, and does not go back when it has a decoder again.
    let mut last = number(&e, &mut page, "vs[0].currentTime");
    settle(&mut e, &mut page, 300);
    let on = number(&e, &mut page, "vs[0].currentTime");
    assert!(on > last, "{last} {on}");
    e.set_page_scroll(&mut page, 0.0, 0.0);
    for _ in 0..60 {
        settle(&mut e, &mut page, 16);
        let t = number(&e, &mut page, "vs[0].currentTime");
        assert!(t >= last, "{last} {t}");
        last = t;
    }
    assert_eq!(eval(&e, &mut page, FIRST), "false,false,4,true,0.5,");
}

#[test]
fn a_paused_video_is_as_it_was_when_it_is_back() {
    let _few = few(2);
    let (mut e, mut page) = load(&feed(PLAIN, &format!("v.src = stream(); {HEARS} {EACH}"), ""));
    buttons(&mut e, &mut page);
    settle(&mut e, &mut page, 500);
    eval(&e, &mut page, "vs[0].pause(); vs[0].currentTime = .4; 0");
    settle(&mut e, &mut page, 400);
    eval(&e, &mut page, "log.length = 0; 0");
    for at in [3.0, 6.0, 0.0] {
        to(&mut e, &mut page, at * POST, 600);
        if at > 0.0 { buttons(&mut e, &mut page); }
        assert_eq!(eval(&e, &mut page, FIRST), "true,false,4,true,1,", "{at}");
        assert!((number(&e, &mut page, "vs[0].currentTime") - 0.4).abs() < 0.05, "{at}");
    }
    assert_eq!(buttons(&mut e, &mut page)[0].1, true);
    assert_eq!(eval(&e, &mut page, "String(vs[0].paused)"), "false");
}

/// One that is heard, drawn or asked about by the page keeps its decoder, and
/// one that is unmuted gets its own back.
#[test]
fn only_what_nobody_misses_is_lent() {
    let _few = few(4);
    for (what, setup, then, keeps) in [
        ("nothing special", "", "", 0),
        ("frames asked for", "if (vs.length === 1) v.requestVideoFrameCallback(() => {});", "", 1),
        ("drawn", "if (vs.length === 1) v.addEventListener('playing', () => document.createElement('canvas').getContext('2d').drawImage(v, 0, 0));", "", 1),
        ("filling the screen", "if (vs.length === 1) Object.defineProperty(document, 'fullscreenElement', { get: () => v });", "", 1),
        ("asked about once it was lent", "", "vs[0].requestVideoFrameCallback(() => {});", 1),
        ("heard", "if (vs.length === 1) { v.src = sound(); v.muted = false; }", "", 1),
        ("heard again out of sight", "if (vs.length === 1) v.src = sound();", "vs[0].muted = false;", 1),
        ("with sound, but not heard", "if (vs.length === 1) v.src = sound();", "", 0),
    ] {
        let (mut e, mut page) = lent(setup);
        assert!(live_decoders() <= 4, "{what}");
        eval(&e, &mut page, &format!("{then} 0"));
        settle(&mut e, &mut page, 700);
        // The decoder that is left when the others are gone is its own.
        eval(&e, &mut page, "vs.slice(1).forEach(v => { v.removeAttribute('src'); v.load(); }); 0");
        settle(&mut e, &mut page, 150);
        assert_eq!(live_decoders(), keeps, "{what}");
        assert_eq!(eval(&e, &mut page, "String(vs[0].paused)"), "false", "{what}");
    }
}

/// With every decoder in use elsewhere a video says that it waits, and goes on
/// by itself, once tapped, when there is one.
#[test]
fn a_video_that_finds_no_decoder_waits_with_the_button() {
    let _few = few(2);
    for src in ["file()", "stream()"] {
        set_all_in_use(true);
        let (mut e, mut page) = load(&feed(PLAIN, &format!("v.src = {src}; {HEARS}"), ""));
        settle(&mut e, &mut page, 400);
        assert_eq!(buttons(&mut e, &mut page)[0].0, "waits", "{src}: not one the page asked for either");
        settle(&mut e, &mut page, 900);
        assert_eq!(eval(&e, &mut page, "log.filter(l => l.startsWith('error')).join() + vs[0].error"), "null", "{src}");
        let shown = page.doc.media_ui.values().any(|ui| ui.blocked);
        assert!(shown, "{src}: tapped, and still there");
        set_all_in_use(false);
        settle(&mut e, &mut page, 4000);
        let plays = "false,4,true";
        assert_eq!(soon(&mut e, &mut page, "[vs[0].paused, vs[0].readyState, vs[0].currentTime > 0].join()", |now| now == plays), plays, "{src}");
    }
}

/// More than there are decoders for on the screen at once.
#[test]
fn the_videos_on_the_screen_keep_their_decoders() {
    let _few = few(2);
    let small = PLAIN.replace("height:300px", "height:60px");
    let (mut e, mut page) = load(&feed(&small, &format!("v.src = stream(); {HEARS} {EACH}"), ""));
    buttons(&mut e, &mut page);
    settle(&mut e, &mut page, 1500);
    let plays = "vs.slice(0, 4).map(v => +(!v.paused && v.readyState >= 2)).join('')";
    let first = eval(&e, &mut page, plays);
    assert_eq!(first.matches('1').count(), 2, "{first}");
    assert!(page.doc.media_ui.values().filter(|ui| ui.blocked).count() >= 2);
    settle(&mut e, &mut page, 1500);
    assert_eq!(eval(&e, &mut page, plays), first, "none is taken from another");
    assert_eq!(eval(&e, &mut page, "log.filter(l => /error|emptied|abort|pause/.test(l)).join()"), "");
}

#[test]
fn a_hidden_tab_leaves_its_decoders() {
    let _few = few(4);
    // (So slow that the clip does not start again meanwhile: a loop is a seek,
    // which says `waiting` here as in other browsers.)
    let (mut e, mut page) = load(&feed(PLAIN, &format!("v.src = stream(); v.playbackRate = .0625; {HEARS} {EACH}"), ""));
    buttons(&mut e, &mut page);
    settle(&mut e, &mut page, 600);
    assert!(live_decoders() > 0);
    eval(&e, &mut page, "log.length = 0; 0");
    set_page_hidden(true);
    e.set_page_visibility(&mut page, true);
    settle(&mut e, &mut page, 700);
    assert_eq!(live_decoders(), 0);
    set_page_hidden(false);
    e.set_page_visibility(&mut page, false);
    settle(&mut e, &mut page, 1200);
    assert!(live_decoders() > 0);
    assert_eq!(eval(&e, &mut page, FIRST), "false,false,4,true,1,");
}

/// The new decoder takes a while to give a picture: the page hears of nothing
/// and the last picture stays, whichever way the video comes back.
#[test]
fn nothing_shows_while_the_decoder_comes_back_slowly() {
    struct Quick;
    impl Drop for Quick {
        fn drop(&mut self) {
            delay_video_pictures(std::time::Duration::ZERO);
        }
    }
    let _few = few(2);
    let _quick = Quick;
    for (playing, by_tab) in [(true, false), (false, false), (true, true), (false, true)] {
        let what = format!("playing {playing}, by the tab {by_tab}");
        let (mut e, mut page) = load(&feed(PLAIN, &format!("v.src = stream(); v.playbackRate = .0625; {HEARS} {EACH}"), ""));
        buttons(&mut e, &mut page);
        settle(&mut e, &mut page, 600);
        if !playing { eval(&e, &mut page, "vs[0].pause(); 0"); }
        settle(&mut e, &mut page, 100);
        eval(&e, &mut page, "log.length = 0; 0");
        let shown = |e: &mut Engine, page: &mut Page| {
            e.flush_display_list(page);
            let mut canvas = Canvas::new(400, 700);
            e.render(page, &mut canvas, 0.0, page.page_scroll.1);
            let at = eval(e, page, "(() => { const r = vs[0].getBoundingClientRect(); return [Math.round(r.left + 60), Math.round(r.top + 60)].join(); })()");
            let (x, y) = at.split_once(',').unwrap();
            canvas.data[y.parse::<usize>().unwrap() * 400 + x.parse::<usize>().unwrap()] & 0xff_ffff
        };
        let picture = shown(&mut e, &mut page);
        assert!(picture != 0 && picture != 0xff_ffff, "{what}: {picture:06x}");
        if by_tab {
            set_page_hidden(true);
            e.set_page_visibility(&mut page, true);
            settle(&mut e, &mut page, 500);
            assert_eq!(live_decoders(), 0, "{what}");
        } else {
            for at in [3.0, 6.0] {
                to(&mut e, &mut page, at * POST, 700);
                buttons(&mut e, &mut page);
                settle(&mut e, &mut page, 400);
            }
        }
        delay_video_pictures(std::time::Duration::from_millis(900));
        if by_tab {
            set_page_hidden(false);
            e.set_page_visibility(&mut page, false);
        } else {
            e.set_page_scroll(&mut page, 0.0, 0.0);
        }
        let want = format!("{},false,4,true,1,", !playing);
        for step in 0..30 {
            settle(&mut e, &mut page, 50);
            assert_eq!(eval(&e, &mut page, FIRST), want, "{what}, step {step}");
            assert_eq!(shown(&mut e, &mut page), picture, "{what}, step {step}");
        }
        assert!(live_decoders() > 0, "{what}");
        delay_video_pictures(std::time::Duration::ZERO);
    }
}

/// The length of a file in fragments is known once it was read to its end: the
/// time of one that lends its decoder does not run past it.
#[test]
fn a_file_of_unknown_length_goes_on_where_it_was() {
    const FILE: &[u8] = include_bytes!("../../media/tests/fixtures/count-av1-tone-frag.mp4");
    let _few = few(2);
    let bytes = FILE.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
    let (mut e, mut page) = lent(&format!("if (vs.length === 1) v.src = URL.createObjectURL(new Blob([new Uint8Array([{bytes}])], {{ type: 'video/mp4' }}));"));
    settle(&mut e, &mut page, 3000);
    let t = number(&e, &mut page, "vs[0].currentTime");
    assert!(t < 4.2, "{t}");
    to(&mut e, &mut page, 0.0, 1200);
    let count = "vs[0].getVideoPlaybackQuality().totalVideoFrames";
    let before = number(&e, &mut page, count);
    settle(&mut e, &mut page, 600);
    assert!(number(&e, &mut page, count) > before);
    assert_eq!(eval(&e, &mut page, "log.filter(l => /(error|emptied|abort|pause)0/.test(l)).join()"), "");
    // A place after the end is the end.
    eval(&e, &mut page, "vs[0].currentTime = 100; 0");
    settle(&mut e, &mut page, 2000);
    assert_eq!(eval(&e, &mut page, "[vs[0].paused, vs[0].readyState, vs[0].error, log.filter(l => /(error|emptied|abort|pause)0/.test(l)).join()].join()"), "false,4,,");
    assert!(number(&e, &mut page, "vs[0].currentTime") < 4.2);
}
