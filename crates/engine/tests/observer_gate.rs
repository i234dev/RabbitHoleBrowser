//! Intersection and resize observers measure again only when boxes or
//! styles may have changed. These tests run with the verification mode on:
//! a rendering update that would have been skipped is carried out and ends
//! the process if an observer has something to report.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};
use std::time::Duration;

const VP: Viewport = Viewport { width: 800.0, height: 600.0 };

fn load(body: &str) -> (Engine, Page) {
    static ON: std::sync::Once = std::sync::Once::new();
    ON.call_once(|| std::env::set_var("RH_VERIFY_OBSERVERS", "1"));
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let html = format!("<!doctype html><style>body {{ margin: 0 }} .hide {{ display: none }} .t {{ width: 50px; height: 20px }} .far {{ margin-top: 3000px }}
        @keyframes away {{ from, to {{ transform: translateX(3000px) }} }}</style><body>{body}
        <script>window.log = []; const io = (o, ...ts) => {{ const i = new IntersectionObserver(l => {{ for (const e of l) log.push(e.target.id + (e.isIntersecting ? '+' : '-') + (e.isVisible ? 'v' : '')) }}, o); ts.forEach(t => i.observe(t)); return i }};
        const ro = (box, t) => new ResizeObserver(l => {{ for (const e of l) log.push(e.target.id + ':' + (box === 'content-box' ? e.contentRect.width : e.devicePixelContentBoxSize[0].inlineSize)) }}).observe(t, {{ box }});</script></body>");
    let mut page = engine.load_html(&html, Url::parse("https://example.test/").unwrap(), VP);
    frames(&mut engine, &mut page);
    (engine, page)
}

/// A few frames, a second apart.
fn frames(engine: &mut Engine, page: &mut Page) {
    for _ in 0..4 {
        engine.start -= Duration::from_secs(1);
        let _ = engine.tick(page);
        let _ = engine.update_rendering(page);
        engine.flush_display_list(page);
    }
}

/// Run `js` and give what the observers reported because of it.
fn after(engine: &mut Engine, page: &mut Page, js: &str) -> String {
    let r = engine.eval_in_page(page, &format!("log.length = 0; {js}; 1"));
    assert_eq!(r, "1", "{js}");
    frames(engine, page);
    engine.eval_in_page(page, "log.sort().join(' ')").trim_matches('\'').to_string()
}

#[test]
fn what_an_observer_can_see_reaches_it() {
    let (mut e, mut p) = load(
        "<div id=a class=t></div><div id=menu class=hide><div id=m class=t></div></div>
         <div id=box style='width:200px;height:100px;overflow:auto'><div id=in class=t></div><div style='height:900px'></div><div id=low class=t></div></div>
         <div id=v class=t style='background:red'></div><div id=far class='t far'></div>",
    );
    let mut wrong = Vec::new();
    let mut on = |js: &str, want: &str| {
        let got = after(&mut e, &mut p, js);
        if got != want {
            wrong.push(format!("after {js}: {got:?}, not {want:?}"));
        }
    };
    on("io({}, a, m, far); io({ root: box }, low); io({ rootMargin: '4000px' }, document.getElementById('in')); io({ trackVisibility: true, delay: 100 }, v)", "a+ far- in+ low- m- v+v");
    on("ro('content-box', a); ro('device-pixel-content-box', v)", "a:50 v:50");
    // Nothing on the screen changes.
    on("document.head.appendChild(document.createElement('link')).rel = 'prefetch'", "");
    on("a.dataset.n = 1; a.title = 'x'", "");
    // Classes, inline styles, sheets.
    on("menu.className = ''", "m+");
    on("menu.className = 'hide'", "m-");
    on("window.s = document.head.appendChild(document.createElement('style')); s.textContent = '#a { width: 80px }'", "a:80");
    on("s.sheet.deleteRule(0)", "a:50");
    on("s.sheet.insertRule('.far { margin-top: 0 !important }')", "far+");
    on("s.remove()", "far-");
    on("v.style.paddingRight = '9px'; v.style.boxSizing = 'border-box'", "v:41");
    // Moves without layout.
    on("a.style.transform = 'translateX(2000px)'", "a-");
    on("a.style.transform = ''", "a+");
    on("a.style.animation = 'away 100s infinite'", "a-");
    on("a.style.animation = ''", "a+");
    on("window.w = a.animate([{ transform: 'translateX(3000px)' }, { transform: 'translateX(3000px)' }], { duration: 1e6 })", "a-");
    on("w.cancel()", "a+");
    on("v.style.opacity = '0.5'", "v+");
    // Scrolling a box and the page.
    on("box.scrollTop = 900", "in- low+");
    on("box.scrollTop = 0", "in+ low-");
    on("scrollTo(0, 3000)", "a- far+ v-");
    on("scrollTo(0, 0)", "a+ far- v+");
    // The tree.
    on("window.n = document.createElement('p'); n.id = 'n'; n.className = 't'; window.o = io({}, n)", "");
    on("document.body.prepend(n)", "n+");
    on("n.remove()", "n-");
    on("o.unobserve(n); document.body.prepend(n)", "");
    on("o.observe(n)", "n+");
    on("box.appendChild(n); box.scrollTop = 0", "n-");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_frame_moved_by_its_parent_sees_it() {
    let (mut e, mut p) = load(
        "<iframe id=f srcdoc=\"<body style='margin:0'><div id=d style='width:20px;height:20px'></div><script>new IntersectionObserver(l => { for (const e of l) parent.log.push('d' + (e.isIntersecting ? '+' : '-')) }).observe(d)</script>\"></iframe>",
    );
    frames(&mut e, &mut p);
    assert_eq!(after(&mut e, &mut p, "f.style.marginTop = '4000px'"), "d-");
    assert_eq!(after(&mut e, &mut p, "f.style.marginTop = ''"), "d+");
}

/// What a clipping box shows of a strip while an animation moves it.
#[test]
fn an_observer_sees_the_items_of_a_strip_that_an_animation_moves() {
    let items: String = (0..8).map(|i| format!("<div class=i id=i{i}></div>")).collect();
    let body = format!("<style>.s {{ overflow: hidden; width: 300px }} #t {{ display: flex; width: max-content }} .i {{ width: 200px; height: 20px; margin-right: 200px }}
        @keyframes strip {{ to {{ transform: translateX(-2800px) }} }}</style><div class=s><div id=t>{items}</div></div>");
    for js in [
        "t.style.transition = 'transform 2s linear'; t.style.transform = 'translateX(-2800px)'",
        "t.style.animation = 'strip 2s linear forwards'",
        "t.animate([{ transform: 'translateX(0)' }, { transform: 'translateX(-2800px)' }], { duration: 2000, fill: 'forwards' })",
    ] {
        let (mut e, mut p) = load(&body);
        assert_eq!(after(&mut e, &mut p, "io({}, ...document.querySelectorAll('.i'))"), "i0+ i1- i2- i3- i4- i5- i6- i7-");
        e.eval_in_page(&mut p, &format!("log.length = 0; {js}; 0"));
        for _ in 0..50 {
            e.start -= Duration::from_millis(50);
            let _ = e.tick(&mut p);
            let _ = e.update_rendering(&mut p);
            e.flush_display_list(&mut p);
        }
        let seen = e.eval_in_page(&mut p, "log.filter(x => x.endsWith('+')).join(' ')");
        assert_eq!(seen.trim_matches('\''), "i1+ i2+ i3+ i4+ i5+ i6+ i7+", "{js}");
    }
}

/// Images that wait to come near the viewport: by attribute and by an observer.
#[test]
fn lazy_pictures_load_when_they_come_near() {
    let dot = "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";
    let (mut e, mut p) = load(&format!("<div id=pad style='height:9000px'></div><img id=l loading=lazy src='{dot}' width=10 height=10><img id=o data-src='{dot}' width=10 height=10>"));
    let start = "const i = new IntersectionObserver(l => { for (const e of l) if (e.isIntersecting) { e.target.src = e.target.dataset.src; i.unobserve(e.target) } }); i.observe(o);
        l.onload = () => log.push('l'); o.onload = () => log.push('o')";
    assert_eq!(after(&mut e, &mut p, start), "");
    assert_eq!(after(&mut e, &mut p, "document.head.appendChild(document.createElement('meta'))"), "");
    assert_eq!(after(&mut e, &mut p, "pad.style.height = '0'"), "l o");
}

/// Random changes under observation: the verification mode finds a skipped
/// update that an observer would have reported.
#[test]
fn random_changes_are_never_missed() {
    let seeds: u64 = std::env::var("RH_FUZZ_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(4);
    for seed in 1..=seeds {
        let mut state = 0x9e37_79b9_7f4a_7c15u64 ^ seed.wrapping_mul(0x1234_5678_9abc);
        let mut next = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as usize
        };
        let body: String = (0..12).map(|i| format!("<section id=s{i} style='overflow:auto;height:80px'><div id=d{i} class=t><b id=b{i}>x{i}</b></div><div style='height:200px'></div></section>")).collect();
        let (mut e, mut p) = load(&body);
        after(&mut e, &mut p, "for (let i = 0; i < 12; i++) { io({ threshold: [0, .5, 1] }, window['d' + i], window['b' + i]); io({ root: window['s' + i] }, window['b' + i]); ro('content-box', window['d' + i]) }");
        for _ in 0..60 {
            let (a, b) = (next(12), next(12));
            let js = match next(13) {
                0 => format!("d{a}.className = '{}'", ["t", "hide", "", "far"][next(4)]),
                1 => format!("d{a}.style.width = '{}px'", next(90)),
                2 => format!("s{a}.style.height = '{}px'", next(120)),
                3 => format!("s{a}.scrollTop = {}", next(200)),
                4 => format!("scrollTo(0, {})", next(900)),
                5 => format!("d{a}.style.transform = '{}'", ["", "translateX(1500px)", "scale(2)", "rotate(30deg)"][next(4)]),
                6 => format!("d{a}.style.animation = '{}'", ["", "away 9s"][next(2)]),
                7 => format!("s{a}.append(d{b})"),
                8 => format!("s{a}.style.clipPath = '{}'", ["", "inset(0 0 60px)"][next(2)]),
                9 => format!("d{a}.dataset.k = {b}"),
                10 => "document.head.append(document.createElement('link'))".to_string(),
                11 => format!("b{a}.textContent = '{}'", ["", "word", "several words here"][next(3)]),
                _ => format!("{{ const s = document.createElement('style'); s.textContent = '#d{a} {{ height: {b}px }}'; document.head.append(s) }}"),
            };
            after(&mut e, &mut p, &js);
        }
    }
}

/// The host's walk over the containing blocks of a target finds what the
/// script's does (in the verification mode every one is made twice, and a
/// difference ends the process), whatever clips, moves or contains it.
#[test]
fn the_walk_of_the_host_is_that_of_the_script() {
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut upto = move |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as usize % n
    };
    const STYLES: [&str; 32] = [
        "", "", "overflow:hidden;width:90px;height:60px", "overflow:auto;height:70px", "overflow-x:clip;overflow-y:visible;width:40px", "overflow:clip;overflow-clip-margin:12px;height:30px",
        "position:relative;left:30px", "position:absolute;top:20px;left:300px", "position:fixed;bottom:5px;right:5px", "position:sticky;top:0",
        "transform:rotate(20deg)", "transform:scale(1.5);overflow:hidden;width:70px;height:50px", "perspective:200px", "filter:blur(1px)", "backdrop-filter:blur(1px)",
        "will-change:transform", "contain:paint;height:40px", "contain:layout", "contain:strict;width:80px;height:80px", "content-visibility:hidden", "display:none", "display:contents;overflow:hidden",
        "display:inline", "display:flex", "border:5px solid;overflow:scroll;width:100px;height:60px", "clip-path:inset(10px 20%)", "clip-path:circle(40%)", "margin-top:900px", "zoom:1.5;overflow:hidden;height:50px",
        "display:table;overflow:hidden", "float:right;width:50px", "width:0;height:0",
    ];
    fn tree(upto: &mut dyn FnMut(usize) -> usize, depth: usize, out: &mut String) {
        for _ in 0..1 + upto(3) {
            let style = format!("{};{}", STYLES[upto(STYLES.len())], STYLES[upto(STYLES.len())]);
            let tag = ["div", "div", "div", "span"][upto(4)];
            out.push_str(&format!("<{tag} style='{style}'>t"));
            match upto(8) {
                0 => out.push_str("<svg width=60 height=40 style='overflow:hidden'><rect width=90 height=20 /></svg>"),
                1 => out.push_str("<div><template shadowrootmode=open><p style='overflow:hidden;height:20px'><slot></slot></p></template><b>in</b></div>"),
                2 => out.push_str("<div><template shadowrootmode=closed><p style='overflow:hidden;height:20px'><slot></slot></p></template><b>in</b></div>"),
                _ => {}
            }
            if depth > 0 {
                tree(upto, depth - 1, out);
            }
            out.push_str(&format!("</{tag}>"));
        }
    }
    for _ in 0..12 {
        let mut body = String::new();
        tree(&mut upto, 4, &mut body);
        let (mut e, mut p) = load(&body);
        let all = "const all = [...document.body.querySelectorAll('*')].filter(n => n.tagName !== 'SCRIPT');";
        let (a, b) = (upto(1000), upto(1000));
        let seen = after(&mut e, &mut p, &format!("{{ {all} all.forEach((n, i) => {{ n.id = 'n' + i }}); io({{}}, ...all); io({{ rootMargin: '-10px 5% 20px' }}, ...all); io({{ root: all[{a} % all.length] }}, ...all); io({{ root: document, threshold: [0, .5, 1] }}, ...all) }}"));
        assert!(!seen.is_empty());
        for _ in 0..12 {
            let style = STYLES[upto(STYLES.len())];
            let js = match upto(4) {
                0 => format!("{{ {all} all[{} % all.length].style.cssText = '{style}' }}", upto(1000)),
                1 => format!("scrollTo(0, {})", upto(1500)),
                2 => format!("{{ {all} for (const n of all) n.scrollTop = {} }}", upto(90)),
                _ => format!("{{ {all} if (all.length < 300) all[{} % all.length].append(all[{b} % all.length].cloneNode(true)) }}", upto(1000)),
            };
            after(&mut e, &mut p, &js);
        }
    }
}

#[test]
fn an_empty_inline_element_has_a_place() {
    // The numbers are those of Chrome 157.
    let (mut e, mut p) = load(
        "<style>body { font: 16px/30px Arial } #sec > div { width: 200px; margin-left: 10px } p { margin: 0 }</style><div id=sec>
         <div>text</div><i id=alone></i><div><span id=a></span></div><div>  <b id=b> </b> </div><div style='text-align:center'><span id=c></span></div>
         <div style='text-align:right'><span id=d></span></div><div style='direction:rtl'><span id=e></span></div><div><span><span id=f></span></span></div>
         <div>abc<br><span id=g></span></div><div><span id=h style='position:relative;top:7px;left:3px'></span></div><div style='text-indent:25px'><span id=i></span></div>
         <div><span id=j></span><p>block</p><span id=k></span></div><div style='padding:5px;line-height:50px'><span id=l style='font-size:40px'></span></div>
         <div><span id=m>x</span><span id=n></span></div><div><span id=o style='display:none'></span></div></div>",
    );
    let place = "[...document.querySelectorAll('#sec [id]')].map(e => { const r = e.getBoundingClientRect(); return e.id + ':' + [r.x, r.y, r.width, r.height, e.offsetLeft, e.offsetTop, e.getClientRects().length] }).filter(s => !/^[mn]:/.test(s)).join(' ')";
    assert_eq!(e.eval_in_page(&mut p, place).trim_matches('\''), "alone:0,30,0,0,0,30,1 a:10,30,0,0,10,30,1 b:10,30,0,0,10,30,1 c:110,30,0,0,110,30,1 d:210,30,0,0,210,30,1 \
         e:210,30,0,0,210,30,1 f:10,30,0,0,10,30,1 g:10,60,0,0,10,60,1 h:13,67,0,0,13,67,1 i:35,60,0,0,35,60,1 j:10,60,0,0,10,60,1 k:10,90,0,0,10,90,1 l:15,95,0,0,15,95,1 o:0,0,0,0,0,0,0");
    // On a line with content it has the height of its text, as before.
    assert_eq!(e.eval_in_page(&mut p, "n.getBoundingClientRect().height === m.getBoundingClientRect().height && n.getBoundingClientRect().x === m.getBoundingClientRect().right"), "true");
    // It makes no line.
    assert_eq!(e.eval_in_page(&mut p, "[alone, a, b, h].map(x => x.parentNode.id ? 0 : x.parentNode.offsetHeight).join()").trim_matches('\''), "0,0,0,0");
}

/// It goes with the contents of its box: aligned, scrolled, in columns, in
/// vertical lines, and again after another layout.
#[test]
fn an_empty_inline_element_moves_with_what_holds_it() {
    // The numbers are those of Chrome 157.
    let (mut e, mut p) = load(
        "<style>body { margin: 0; font: 16px/30px Arial } p { margin: 0 }</style><div id=top></div>
         <table cellspacing=0 cellpadding=0><tr><td style='height:100px;vertical-align:middle;width:50px'><span id=a></span></td><td style='width:50px'>x</td></tr></table>
         <div id=s style='overflow:auto;height:60px;width:100px;position:relative'><div style='height:200px'></div><span id=b></span></div>
         <div style='writing-mode:vertical-rl;width:90px;height:80px'><div>tx</div><div><span id=c></span></div></div>
         <div><span id=d></span><p>block</p>after</div>
         <div style='columns:2;column-gap:0;width:200px;height:60px;column-fill:auto'>a<br>b<br>c<br><span id=f></span></div>
         <div style='display:flex;height:90px;align-items:center'><div><span id=g></span></div></div>
         <div style='columns:2;column-gap:0;width:200px;height:60px;column-fill:auto'><div>a<br>b<br><span id=h></span></div></div>",
    );
    let place = "[a, b, c, d, f, g, h].map(e => { const r = e.getBoundingClientRect(); return e.id + ':' + [r.x, r.y, r.width, r.height, e.getClientRects().length] }).join(' ')";
    e.eval_in_page(&mut p, "s.scrollTop = 100; 0");
    let at = |d: i32| format!("a:0,{},0,0,1 b:0,{},0,0,1 c:60,{},0,0,1 d:0,{},0,0,1 f:100,{},0,0,1 g:0,{},0,0,1 h:0,{},0,0,1", 50 + d, 200 + d, 160 + d, 240 + d, 330 + d, 405 + d, 510 + d);
    assert_eq!(e.eval_in_page(&mut p, place).trim_matches('\''), at(0));
    // All of it moves down, and the contents are not laid out again.
    e.eval_in_page(&mut p, "document.getElementById('top').style.height = '40px'; 0");
    assert_eq!(e.eval_in_page(&mut p, place).trim_matches('\''), at(40));
    e.eval_in_page(&mut p, "document.getElementById('top').style.height = '70px'; 0");
    assert_eq!(e.eval_in_page(&mut p, place).trim_matches('\''), at(70));
}

#[test]
fn an_empty_inline_element_has_no_used_size() {
    let (mut e, mut p) = load("<p><i id=a style='width:45px;height:10%'></i></p><p><i id=b></i></p><p><img id=c style='width:0;height:0'></p>");
    let sizes = e.eval_in_page(&mut p, "[a, b, c].map(e => getComputedStyle(e).width + ' ' + getComputedStyle(e).height).join()");
    assert_eq!(sizes.trim_matches('\''), "45px 10%,auto auto,0px 0px");
}

#[test]
fn an_empty_inline_element_stays_in_a_full_column() {
    // The numbers are those of Chrome 157.
    let (mut e, mut p) = load(
        "<style>body, p { margin: 0; font: 16px/30px Arial } .m { columns: 2; column-gap: 0; width: 200px; height: 60px; column-fill: auto }</style>
         <div class=m><p style='height:60px'>a</p><span id=a></span></div>
         <div class=m><div><p style='height:60px'>a</p><span id=b></span></div></div>
         <div class=m><p style='height:30px'>a</p><div style='break-before:column'><span id=c></span></div></div>
         <div class=m><p style='height:60px'>a</p><div><span id=d></span></div></div>
         <div class=m><p style='height:60px'>a</p><span id=e></span><p>b</p></div>
         <div class=m><p style='height:30px'>a</p><div style='break-before:column'><span id=f></span><p>b</p></div></div>",
    );
    let at = e.eval_in_page(&mut p, "[a, b, c, d, e, f].map((e, i) => { const r = e.getBoundingClientRect(); return e.id + ':' + r.x + ',' + (r.y - 60 * i) }).join(' ')");
    assert_eq!(at.trim_matches('\''), "a:0,60 b:0,60 c:100,0 d:0,60 e:0,60 f:100,0");
}

#[test]
fn a_list_grows_when_the_empty_inline_at_its_end_comes_near() {
    let (mut e, mut p) = load(
        "<div id=list></div><script>
         const end = document.body.appendChild(document.createElement('i')); end.id = 'end'; let n = 0;
         const more = () => { for (let k = 0; k < 10; k++, n++) { const d = document.createElement('div'); d.style.height = '100px'; list.append(d) } };
         more(); new IntersectionObserver(l => { if (l[0].isIntersecting && n < 200) more() }, { rootMargin: '100px' }).observe(end);</script>",
    );
    let count = |e: &mut Engine, p: &mut Page| e.eval_in_page(p, "n");
    assert_eq!(count(&mut e, &mut p), "10", "far from it nothing is added");
    for want in ["20", "30", "40"] {
        e.eval_in_page(&mut p, "scrollTo(0, 1e6)");
        frames(&mut e, &mut p);
        assert_eq!(count(&mut e, &mut p), want);
    }
    // It is seen again when its place moves, though nothing else about it changes.
    assert_eq!(after(&mut e, &mut p, "scrollTo(0, 0); io({}, end)"), "end-");
    assert_eq!(after(&mut e, &mut p, "list.style.display = 'none'"), "end+");
}
