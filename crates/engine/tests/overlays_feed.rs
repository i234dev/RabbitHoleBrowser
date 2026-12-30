//! The videos of a list after a wall was taken away: the page may go on as if
//! it were there, and then our play button is the way to see them.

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

const SHOW: &str = "document.body.style.overflow = 'hidden'; const w = document.createElement('div'); w.id = 'wall'; w.style = 'position:fixed;inset:0;background:#fff;z-index:99'; w.innerHTML = '<p>Get the app to go on</p><button>Open the app</button>'; document.body.append(w);";

fn walls() -> Vec<(&'static str, String)> {
    let quiet = "window.modalOpen = true; vs.forEach(v => v.pause());";
    vec![
        ("only over the page", SHOW.into()),
        ("the page pauses its players and waits", format!("{quiet} {SHOW}")),
        ("the list is inert and hidden to readers", format!("{SHOW} const l = document.getElementById('list'); l.inert = true; l.ariaHidden = 'true'; l.style.pointerEvents = 'none';")),
        ("body fixed in place", format!("{SHOW} document.body.style.position = 'fixed'; document.body.style.width = '100%'; document.body.style.top = -scrollY + 'px';")),
        ("a modal dialog whose close event is waited for", format!("{quiet} const d = document.createElement('dialog'); d.style = 'width:100%;height:100%;max-width:none;max-height:none;margin:0;border:0'; d.innerHTML = '<p>Get the app to go on</p><button>Open the app</button>'; d.addEventListener('close', () => {{ window.modalOpen = false; }}); document.body.append(d); d.showModal(); document.body.style.overflow = 'hidden';")),
    ]
}

/// A list whose videos play in view and are paused out of it, unless the page
/// thinks that its wall is open.
const LIST: &str = "v.src = SRC(); new IntersectionObserver(l => { if (window.modalOpen) return; if (l.at(-1).isIntersecting) play(); else v.pause(); }, { threshold: .1 }).observe(v);";

/// The steps of the user who found it: a video is started, the list scrolled
/// far, a wall opens, it is taken away, and back up.
fn back_after(src: &str, wall: &str) -> (Engine, Page) {
    let (mut e, mut page) = load(&feed(PLAIN, &LIST.replace("SRC", src), ""));
    assert_eq!(buttons(&mut e, &mut page), [("waits", true); 2]);
    settle(&mut e, &mut page, 400);
    e.set_page_scroll(&mut page, 0.0, 1300.0);
    settle(&mut e, &mut page, 500);
    eval(&e, &mut page, &format!("{{ {wall} }} 0"));
    settle(&mut e, &mut page, 300);
    let done = e.remove_overlays(&mut page, false);
    assert!(done.hidden == 1 && done.freed, "{done:?}");
    if let Some(y) = done.scroll_to { e.set_page_scroll(&mut page, 0.0, y); }
    settle(&mut e, &mut page, 300);
    (e, page)
}

#[test]
fn videos_seen_before_a_wall_can_be_seen_after_it() {
    for src in ["file", "stream"] {
        for (what, wall) in walls() {
            let (mut e, mut page) = back_after(src, &wall);
            e.set_page_scroll(&mut page, 0.0, 0.0);
            settle(&mut e, &mut page, 900);
            let state = if wall.contains("modalOpen") { "waits" } else { "plays" };
            assert_eq!(buttons(&mut e, &mut page), [(state, true); 2], "{src}, {what}");
        }
    }
}

/// Those further down the page never asked for, and the one that was under
/// the wall. Until the wall is back.
#[test]
fn videos_the_page_no_longer_asks_for_wait_for_a_tap() {
    let quiet = walls().remove(1).1;
    let (mut e, mut page) = load(&feed(PLAIN, &format!("window.modalOpen = true; {}", LIST.replace("SRC", "stream")), ""));
    eval(&e, &mut page, &format!("{{ {quiet} }} 0"));
    settle(&mut e, &mut page, 900);
    let shown = |page: &Page| page.doc.media_ui.values().filter(|u| u.blocked).count();
    assert_eq!(shown(&page), 0);
    assert_eq!(e.remove_overlays(&mut page, false).hidden, 1);
    settle(&mut e, &mut page, 900);
    assert!(shown(&page) >= 2);
    assert_eq!(eval(&e, &mut page, "String(vs.some(v => !v.paused))"), "false", "none starts by itself");
    e.show_overlays(&mut page);
    settle(&mut e, &mut page, 300);
    assert_eq!(shown(&page), 0);
    e.remove_overlays(&mut page, false);
    e.set_page_scroll(&mut page, 0.0, 1300.0);
    settle(&mut e, &mut page, 900);
    let all = buttons(&mut e, &mut page);
    assert!(!all.is_empty() && all.iter().all(|b| *b == ("waits", true)), "{all:?}");
}
