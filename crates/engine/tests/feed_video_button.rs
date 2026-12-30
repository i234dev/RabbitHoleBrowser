//! The play button on the videos of a list, whichever way the page sets them
//! up: a video that may not start by itself says so.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

const CLIP: &[u8] = include_bytes!("../../media/tests/fixtures/blue-vp9.webm");
const PARTS: &[u8] = include_bytes!("../../media/tests/fixtures/green-h264-frag.mp4");

/// A list of posts, each with its player in a shadow tree. `setup` gets the
/// video, and the bytes and the type of a clip.
fn feed(player: &str, setup: &str, after: &str) -> String {
    let list = |b: &[u8]| b.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
    let (bytes, parts) = (list(CLIP), list(PARTS));
    format!("<!doctype html><style>body{{margin:0;font:16px sans-serif}} x-post{{display:block;margin:0 0 20px}}</style><main id=list></main><script>
        const CLIP = new Uint8Array([{bytes}]), H264 = 'video/mp4; codecs=\"avc1.42E01E\"', [TYPE, PARTS] = MediaSource.isTypeSupported(H264) ? [H264, new Uint8Array([{parts}])] : ['video/webm; codecs=\"vp9\"', CLIP];
        const file = () => URL.createObjectURL(new Blob([CLIP], {{ type: 'video/webm' }}));
        const stream = () => {{ const m = new MediaSource(); m.addEventListener('sourceopen', () => {{ const b = m.addSourceBuffer(TYPE); b.addEventListener('updateend', () => m.readyState === 'open' && m.endOfStream(), {{ once: true }}); b.appendBuffer(PARTS); }}); return URL.createObjectURL(m); }};
        const seen = (el, fn) => {{ const o = new IntersectionObserver(l => {{ if (l.some(e => e.isIntersecting)) {{ o.disconnect(); fn(); }} }}, {{ threshold: .5 }}); o.observe(el); }};
        window.log = []; window.vs = [];
        customElements.define('x-player', class extends HTMLElement {{ connectedCallback() {{
            const r = this.attachShadow({{ mode: 'open' }}); r.innerHTML = `{player}`; const v = r.querySelector('video'); vs.push(v);
            const play = () => v.play().then(() => log.push('played'), e => log.push(e.name));
            {setup} }} }});
        customElements.define('x-post', class extends HTMLElement {{ connectedCallback() {{ this.attachShadow({{ mode: 'open' }}).innerHTML = '<h3><slot name=title></slot></h3><div style=\"position:relative\"><slot name=media></slot></div><slot name=text></slot>'; }} }});
        for (let i = 0; i < 6; i++) document.getElementById('list').insertAdjacentHTML('beforeend', `<x-post><span slot=title>Post ${{i}}</span><x-player slot=media></x-player><p slot=text>What somebody wrote about this today, in a line or two, so that there is something to read under it.</p></x-post>`);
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

/// Nothing starts by itself, and what the page wanted to start says so.
#[test]
fn a_video_of_a_list_that_waits_for_a_tap_has_our_button() {
    let auto = PLAIN.replace("<video", "<video autoplay");
    let link = auto.replace("</video>", "</video><a href='/post' style='position:absolute;inset:0;z-index:10'></a>").replace(":host{display:block}", ":host{display:block;position:relative}");
    let cases: Vec<(&str, String)> = vec![
        ("autoplay file", feed(&auto, "v.src = file();", "")),
        ("autoplay stream", feed(&auto, "v.src = stream();", "")),
        ("autoplay stream when seen", feed(&auto, "seen(v, () => v.src = stream());", "")),
        ("autoplay srcObject-like late attribute", feed(PLAIN, "v.src = file(); setTimeout(() => v.autoplay = true, 200);", "")),
        ("autoplay set by script after src", feed(PLAIN, "v.src = file(); v.autoplay = true;", "")),
        ("play() of a file", feed(PLAIN, "v.src = file(); play();", "")),
        ("play() of a stream", feed(PLAIN, "v.src = stream(); play();", "")),
        ("play() when seen", feed(PLAIN, "seen(v, () => { v.src = stream(); play(); });", "")),
        ("play() on canplay", feed(PLAIN, "v.src = stream(); v.addEventListener('canplay', play, { once: true });", "")),
        ("refused, then another source", feed(PLAIN, "v.src = file(); v.play().catch(() => { v.src = stream(); });", "")),
        ("refused, then load()", feed(PLAIN, "v.src = file(); v.play().catch(() => { v.load(); });", "")),
        ("refused, then removed and put back", feed(PLAIN, "v.src = file(); v.play().catch(() => { const p = v.parentNode; v.remove(); setTimeout(() => p.append(v), 50); });", "")),
        ("transparent link", feed(&link, "v.src = file();", "")),
        ("transparent link, stream", feed(&link, "v.src = stream();", "")),
        ("behind a modal, then closed", feed(PLAIN, "seen(v, () => { v.src = stream(); play(); });", "const d = document.createElement('dialog'); d.textContent = 'Wall'; document.body.append(d); d.showModal(); setTimeout(() => d.close(), 300);")),
    ];
    for (what, html) in &cases {
        let (mut e, mut page) = load(html);
        assert_eq!(eval(&e, &mut page, "String(vs.some(v => !v.paused))"), "false", "{what}: started by itself");
        assert_eq!(buttons(&mut e, &mut page), [("waits", true); 2], "{what}");
        e.set_page_scroll(&mut page, 0.0, 800.0);
        settle(&mut e, &mut page, 700);
        // (A tap a moment before lets the page start the next ones.)
        let next = buttons(&mut e, &mut page);
        assert!(!next.is_empty() && next.iter().all(|b| b.0 != "nothing" && b.1), "{what}: {next:?}");
    }
}

/// The first video, started with a tap and then dealt with by `then`.
fn played(player: &str, then: &str) -> (Engine, Page) {
    let (mut e, mut page) = load(&feed(player, "v.src = stream(); play();", ""));
    assert_eq!(buttons(&mut e, &mut page)[0], ("waits", true));
    settle(&mut e, &mut page, 700);
    eval(&e, &mut page, &format!("{{ const v = vs[0]; {then} }} 0"));
    settle(&mut e, &mut page, 900);
    (e, page)
}

#[test]
fn a_video_the_page_paused_and_left_has_our_button_again() {
    let (mut e, mut page) = played(PLAIN, "v.pause();");
    assert_eq!(buttons(&mut e, &mut page)[0], ("waits", true));
    // Out of sight and back.
    let (mut e, mut page) = played(PLAIN, "v.pause();");
    e.set_page_scroll(&mut page, 0.0, 1200.0);
    settle(&mut e, &mut page, 200);
    e.set_page_scroll(&mut page, 0.0, 0.0);
    settle(&mut e, &mut page, 900);
    assert_eq!(buttons(&mut e, &mut page)[0], ("waits", true));
}

#[test]
fn a_video_with_another_way_on_has_one_button() {
    let mark = |s: &str| PLAIN.replace("</video>", &format!("</video>{s}")).replace(":host{display:block}", ":host{display:block;position:relative}");
    let sign = mark("<div style='position:absolute;left:170px;top:120px;width:60px;height:60px;background:#fff;pointer-events:none'></div>");
    let button = mark("<button style='position:absolute;left:150px;top:100px;width:100px;height:100px;opacity:0'>Play</button>");
    let controls = "v.pause(); v.setAttribute('controls', '');";
    let frames = "v.pause(); for (const t of [.1, .2, .3, .1]) v.currentTime = t;";
    for (what, player, then) in [("a sign the page paints", &sign[..], "v.pause();"), ("a button of the page", &button, "v.pause();"), ("controls", PLAIN, controls), ("moved through by a script", PLAIN, frames)] {
        // (Under a sign it is the page that starts it the first time.)
        let (mut e, mut page) = load(&feed(player, "v.src = stream(); play(); document.addEventListener('click', play);", ""));
        e.click_at(&mut page, 20.0, 690.0, Default::default());
        settle(&mut e, &mut page, 700);
        assert_eq!(eval(&e, &mut page, "String(vs[0].paused)"), "false", "{what}");
        eval(&e, &mut page, &format!("{{ const v = vs[0]; {then} }} 0"));
        settle(&mut e, &mut page, 1200);
        assert_eq!(buttons(&mut e, &mut page)[0].0, "nothing", "{what}");
    }
}

/// Who pauses it with a press knows how to start it.
#[test]
fn a_video_paused_with_a_press_gets_no_button() {
    let (mut e, mut page) = played(PLAIN, "v.addEventListener('click', () => v.pause());");
    let at = eval(&e, &mut page, "{ const r = vs[0].getBoundingClientRect(); r.top + r.height / 2 }").parse::<f32>().unwrap();
    e.click_at(&mut page, 200.0, at, Default::default());
    settle(&mut e, &mut page, 1000);
    assert_eq!(eval(&e, &mut page, "String(vs[0].paused)"), "true");
    assert!(!page.doc.media_ui.iter().any(|(&n, ui)| ui.blocked && page.video_button_visible_at(n, 200.0, at)));
}

/// A list takes its players out of the document while they are far.
#[test]
fn a_streamed_video_put_back_after_a_while_goes_on() {
    let (mut e, mut page) = played(PLAIN, "window.home = v.parentNode; window.was = v.currentTime; v.remove();");
    settle(&mut e, &mut page, 11_000);
    eval(&e, &mut page, "home.append(vs[0]); vs[0].loop = true; vs[0].play().catch(e => log.push(e.name)); 0");
    settle(&mut e, &mut page, 1500);
    assert_eq!(eval(&e, &mut page, "[vs[0].paused, vs[0].readyState >= 3, vs[0].error, vs[0].getVideoPlaybackQuality().totalVideoFrames > 0].join()"), "false,true,,true");
}

/// A fragmented file with sound has no table of key frames: a paused video
/// moved between two of them shows the picture there, as it is all it shows.
#[test]
fn a_place_between_key_frames_of_a_fragmented_file_has_its_picture() {
    const FILE: &[u8] = include_bytes!("../../media/tests/fixtures/count-av1-tone-frag.mp4");
    let bytes = FILE.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
    for at in [0.5, 1.6, 2.4, 3.9] {
        let (e, mut page) = load(&format!("<!doctype html><video muted playsinline style='width:300px;height:200px'></video><script>
            const v = document.querySelector('video'), shown = () => v.getVideoPlaybackQuality().totalVideoFrames;
            v.onloadeddata = () => {{ window.before = shown(); v.currentTime = {at}; }};
            v.src = URL.createObjectURL(new Blob([new Uint8Array([{bytes}])], {{ type: 'video/mp4' }}));</script>"));
        let mut e = e;
        settle(&mut e, &mut page, 1200);
        assert_eq!(eval(&e, &mut page, "[v.paused, v.seeking, v.currentTime, shown() > window.before, v.readyState, v.error && v.error.message].join()"), format!("true,false,{at},true,4,"));
    }
}
