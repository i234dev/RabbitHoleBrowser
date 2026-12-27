//! CSSOM View scrolling APIs: smooth `scroll-behavior` / `behavior` for
//! scrollTo, scrollBy, scrollIntoView and scrollTop, argument checks and
//! the `scroll-behavior` property in computed style.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

const PAGE: &str = r#"<!doctype html><html><head><style>
body { margin: 0 }
#box { width: 200px; height: 200px; overflow: scroll }
#box > div { width: 1000px; height: 1000px }
#tall { height: 3000px; width: 100px }
</style></head><body>
<div id=box><div id=inner></div></div><div id=tall></div>
</body></html>"#;

fn load(html: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    e.loader.load_images = false;
    let page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    (e, page)
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

fn run_until(e: &Engine, page: &mut Page, js: &str, want: &str) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut got = eval(e, page, js);
    while got != want && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(16));
        e.tick(page);
        got = eval(e, page, js);
    }
    got
}

#[test]
fn element_scroll_to_smooth_animates_and_instant_jumps() {
    let (e, mut page) = load(PAGE);
    eval(&e, &mut page, "document.getElementById('box').scrollTo({top: 500, behavior: 'smooth'}); 0");
    let first: f64 = eval(&e, &mut page, "document.getElementById('box').scrollTop").parse().unwrap();
    assert!(first < 500.0, "smooth scroll must not jump: {first}");
    assert_eq!(run_until(&e, &mut page, "document.getElementById('box').scrollTop", "500"), "500");
    eval(&e, &mut page, "document.getElementById('box').scrollTo({top: 100, behavior: 'instant'}); 0");
    assert_eq!(eval(&e, &mut page, "document.getElementById('box').scrollTop"), "100");
}

#[test]
fn css_scroll_behavior_smooth_applies_to_auto_and_scroll_top() {
    let html = PAGE.replace("#tall {", "#box { scroll-behavior: smooth } html { scroll-behavior: smooth } #tall {");
    let (e, mut page) = load(&html);
    eval(&e, &mut page, "document.getElementById('box').scrollTop = 400; 0");
    let first: f64 = eval(&e, &mut page, "document.getElementById('box').scrollTop").parse().unwrap();
    assert!(first < 400.0, "{first}");
    assert_eq!(run_until(&e, &mut page, "document.getElementById('box').scrollTop", "400"), "400");
    eval(&e, &mut page, "scrollTo(0, 900); 0");
    let first: f64 = eval(&e, &mut page, "scrollY").parse().unwrap();
    assert!(first < 900.0, "{first}");
    assert_eq!(run_until(&e, &mut page, "scrollY", "900"), "900");
    // An instant scroll cancels what is running.
    eval(&e, &mut page, "scrollTo({top: 0, behavior: 'smooth'}); scrollTo({top: 50, behavior: 'instant'}); 0");
    assert_eq!(eval(&e, &mut page, "scrollY"), "50");
    for _ in 0..5 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        e.tick(&mut page);
    }
    assert_eq!(eval(&e, &mut page, "scrollY"), "50");
}

#[test]
fn smooth_scroll_by_and_into_view_and_scrollend() {
    let (e, mut page) = load(PAGE);
    eval(&e, &mut page, "window.ends = 0; document.getElementById('box').addEventListener('scrollend', () => ends++); document.getElementById('box').scrollBy({top: 300, behavior: 'smooth'}); 0");
    assert!(eval(&e, &mut page, "document.getElementById('box').scrollTop").parse::<f64>().unwrap() < 300.0);
    assert_eq!(run_until(&e, &mut page, "document.getElementById('box').scrollTop", "300"), "300");
    assert_eq!(run_until(&e, &mut page, "ends", "1"), "1");
    eval(&e, &mut page, "document.getElementById('tall').scrollIntoView({behavior: 'smooth', block: 'end'}); 0");
    assert_eq!(eval(&e, &mut page, "scrollY"), "0");
    assert_eq!(run_until(&e, &mut page, "scrollY", "2600"), "2600");
}

#[test]
fn idle_page_has_no_scroll_frames_after_a_smooth_scroll() {
    let (e, mut page) = load(PAGE);
    eval(&e, &mut page, "scrollTo({top: 200, behavior: 'smooth'}); 0");
    assert_eq!(run_until(&e, &mut page, "scrollY", "200"), "200");
    // (Real time passes between the ticks: a frame due a little later, such as
    // the end of the scroll, must be reached on a slow or loaded machine too.)
    for _ in 0..150 {
        e.tick(&mut page);
        if page.next_script_due().is_none() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(page.next_script_due().is_none(), "{:?}", page.next_script_due());
}

#[test]
fn scroll_arguments_are_checked() {
    let (e, mut page) = load(PAGE);
    let js = |body: &str| format!("(function(){{ try {{ {body}; return 'ok' }} catch (e) {{ return e.constructor.name }} }})()");
    for call in ["scrollTo", "scroll", "scrollBy"] {
        assert_eq!(eval(&e, &mut page, &js(&format!("window.{call}(25)"))), "TypeError");
        assert_eq!(eval(&e, &mut page, &js(&format!("document.getElementById('box').{call}(25)"))), "TypeError");
        assert_eq!(eval(&e, &mut page, &js(&format!("window.{call}({{behavior: 'abcd'}})"))), "TypeError");
        assert_eq!(eval(&e, &mut page, &js(&format!("document.getElementById('box').{call}({{top: 1, behavior: ''}})"))), "TypeError");
        assert_eq!(eval(&e, &mut page, &js(&format!("document.getElementById('box').{call}()"))), "ok");
        assert_eq!(eval(&e, &mut page, &js(&format!("document.getElementById('box').{call}({{}})"))), "ok");
        assert_eq!(eval(&e, &mut page, &js(&format!("document.getElementById('box').{call}(1, 2)"))), "ok");
    }
    assert_eq!(eval(&e, &mut page, &js("document.getElementById('tall').scrollIntoView({behavior: 'nope'})")), "TypeError");
}

#[test]
fn scroll_behavior_property_serializes_and_validates() {
    let (e, mut page) = load(PAGE);
    let out = eval(&e, &mut page, r#"(function(){
        const b = document.getElementById('box');
        const r = [getComputedStyle(b).scrollBehavior];
        b.style.scrollBehavior = 'smooth'; r.push(getComputedStyle(b).scrollBehavior);
        const c = document.createElement('div');
        c.style.scrollBehavior = 'normal'; r.push('[' + c.style.scrollBehavior + ']');
        c.style.scrollBehavior = 'auto smooth'; r.push('[' + c.style.scrollBehavior + ']');
        return r.join('|');
    })()"#);
    assert_eq!(out, "auto|smooth|[]|[]");
}

/// MediaQueryList of an iframe: resizing the frame reports `change`, also to
/// listeners added through the legacy `addListener`, with the event or its
/// `handleEvent` object (CSSOM View §4.2, "evaluate media queries and report
/// changes").
#[test]
fn media_query_list_of_a_resized_iframe_reports_changes() {
    let (e, mut page) = load("<!doctype html><body><iframe id=f srcdoc='' width=200 height=200 style='border:0' onload='window.loaded = 1'></iframe></body>");
    assert_eq!(run_until(&e, &mut page, "String(window.loaded)", "1"), "1");
    eval(&e, &mut page, r#"(function(){
        const w = document.getElementById('f').contentWindow;
        w.document.body.offsetWidth;
        window.mql = w.matchMedia('(max-width: 200px)');
        window.log = [];
        mql.addListener(ev => log.push('fn:' + ev.matches + ':' + ev.media));
        const obj = { handleEvent(ev) { log.push('obj:' + (this === obj) + ':' + ev.matches); } };
        mql.addListener(obj);
        mql.onchange = ev => log.push('on:' + ev.matches);
        document.getElementById('f').width = '250';
        return 1;
    })()"#);
    let out = run_until(&e, &mut page, "log.join(',')", "fn:false:(max-width: 200px),obj:true:false,on:false");
    assert_eq!(out, "fn:false:(max-width: 200px),obj:true:false,on:false");
}

#[test]
fn quirks_scrolling_element_and_table_client_sizes() {
    let (e, mut page) = load("<body><table id=t style='width:20px;height:30px;border:2px solid;box-sizing:content-box'></table></body>");
    let out = eval(&e, &mut page, r#"(function(){
        const t = document.getElementById('t'), r = [];
        r.push([t.clientWidth, t.clientHeight, t.clientLeft, t.clientTop, t.scrollWidth, t.scrollHeight].join(' '));
        const d = document;
        const se = () => d.scrollingElement === d.body ? 'body' : String(d.scrollingElement);
        d.documentElement.style.overflow = 'clip'; d.body.style.overflow = 'auto'; r.push(se());
        d.body.style.overflow = 'clip'; r.push(se());
        d.documentElement.style.overflow = 'visible'; d.body.style.overflow = 'scroll'; r.push(se());
        return r.join('|');
    })()"#);
    assert_eq!(out, "24 34 0 0 24 34|null|body|body");
}

#[test]
fn smooth_scroll_into_view_reaches_a_far_element_of_the_viewport() {
    let html = "<!doctype html><style>body{margin:0}</style><div style='position:absolute;left:0;top:0;width:4050px;height:3000px'><div id=t style='position:absolute;left:2430px;top:2400px;width:10px;height:15px'></div></div>";
    let (e, mut page) = load(html);
    eval(&e, &mut page, "document.getElementById('t').scrollIntoView({inline: 'start', block: 'start', behavior: 'smooth'}); 0");
    assert_eq!(eval(&e, &mut page, "scrollX + ',' + scrollY"), "0,0");
    assert_eq!(run_until(&e, &mut page, "scrollX + ',' + scrollY", "2430,2400"), "2430,2400");
}

#[test]
fn smooth_scroll_into_view_of_nested_scrollers_uses_the_final_positions() {
    let html = "<!doctype html><style>body{margin:0}.s{overflow-y:scroll;position:relative;width:400px;height:400px}.i{position:absolute;top:150%;width:200px;height:200px;overflow-y:scroll}.sp{height:2000px}.t{position:absolute;top:150%;width:50px;height:50px}</style>\
        <div id=o class='s'><div class=sp></div><div id=n class='i'><div class=sp></div><div id=t class=t></div></div></div>";
    let (e, mut page) = load(html);
    eval(&e, &mut page, "document.getElementById('t').scrollIntoView({block: 'start', behavior: 'smooth'}); 0");
    assert_eq!(eval(&e, &mut page, "document.getElementById('o').scrollTop"), "0");
    let want = eval(&e, &mut page, "document.getElementById('n').offsetTop");
    assert_eq!(run_until(&e, &mut page, "document.getElementById('o').scrollTop", &want), want);
    let inner = eval(&e, &mut page, "document.getElementById('t').offsetTop");
    assert_eq!(run_until(&e, &mut page, "document.getElementById('n').scrollTop", &inner), inner);
}

const FRACTIONAL: &str = r#"<!doctype html><style>
.scrollable { overflow: auto; width: 400px; height: 200px; scroll-behavior: smooth }
</style>
<div id=o class=scrollable><div style="width: 2000px; height: 1000px">
<span style="display: inline-block; width: 500px; height: 250px"></span><span id=t style="display: inline-block; vertical-align: -15px; width: 10px; height: 15px"></span>
</div></div>"#;

#[test]
fn instant_scroll_into_view_after_smooth_scrolls_lands_on_whole_offsets() {
    let (e, mut page) = load(FRACTIONAL);
    let reset = "o.scrollLeft = 0; o.scrollTop = 0; o.scroll({left: 0, top: 0, behavior: 'instant'});";
    eval(&e, &mut page, &format!("window.o = document.getElementById('o'); {reset} t.scrollIntoView({{inline: 'start', block: 'start', behavior: 'smooth'}}); 0"));
    assert_eq!(run_until(&e, &mut page, "o.scrollLeft + ',' + o.scrollTop", "500,250"), "500,250");
    eval(&e, &mut page, &format!("{reset} t.scrollIntoView({{inline: 'start', block: 'start', behavior: 'instant'}}); 0"));
    assert_eq!(eval(&e, &mut page, "o.scrollLeft + ',' + o.scrollTop"), "500,250");
}

#[test]
fn scroll_top_set_by_a_scroll_listener_replaces_the_running_smooth_scroll() {
    // The smooth scroll lasts 150 ms of wall-clock time: a stalled test
    // runner can reach its end in one frame, before any listener sees an
    // intermediate position. Such an attempt does not exercise the
    // replacement, so it is repeated from the top.
    let html = "<!doctype html><style>#s{overflow-y:hidden;width:100px;height:100px;scroll-behavior:smooth}.b{width:100px;height:100px}</style><div id=s><div class=b></div><div class=b></div><div class=b></div></div>";
    let (e, mut page) = load(html);
    eval(&e, &mut page, r#"window.ended = []; window.trace = []; window.replaced = false; window.armed = false;
        window.reset = 0; s.onscrollend = () => { if (armed) { ended.push(s.scrollTop); trace.push('end' + s.scrollTop); } else reset++; };
        s.onscroll = () => { if (!armed) return; trace.push(s.scrollTop); if (s.scrollTop > 1 && s.scrollTop < 200) { replaced = true; s.scrollTop = 1; } }; 0"#);
    for attempt in 0..10 {
        if attempt > 0 {
            // Back to the top, letting its scrollend pass unarmed.
            eval(&e, &mut page, "armed = false; reset = 0; s.scroll({top: 0, behavior: 'instant'}); 0");
            assert_eq!(run_until(&e, &mut page, "s.scrollTop + ',' + reset", "0,1"), "0,1");
        }
        eval(&e, &mut page, "ended = []; trace = []; replaced = false; armed = true; s.scrollTop = 200; 0");
        assert_eq!(run_until(&e, &mut page, "ended.length", "1"), "1");
        if eval(&e, &mut page, "replaced") == "true" {
            let trace = eval(&e, &mut page, "trace.join()");
            assert_eq!(eval(&e, &mut page, "ended[0]"), "1", "{trace}");
            return;
        }
    }
    panic!("no frame showed the smooth scroll in progress in 10 attempts");
}

#[test]
fn a_smooth_scroll_started_from_a_frame_callback_replaces_the_running_one() {
    let html = "<!doctype html><style>#o{overflow:auto;width:400px;height:200px}</style><div id=o><div style='width:2000px;height:1000px'></div></div>";
    let (e, mut page) = load(html);
    eval(&e, &mut page, r#"window.log = []; window.aborted = false; o.scroll({left: 1500, top: 750, behavior: 'smooth'});
        (function tick() {
            if (!aborted && o.scrollLeft > 1000) { aborted = true; o.scroll({left: 500, top: 250, behavior: 'smooth'}); }
            log.push(o.scrollLeft);
            requestAnimationFrame(tick);
        })(); 0"#);
    assert_eq!(run_until(&e, &mut page, "String(aborted && o.scrollLeft == 500 && o.scrollTop == 250)", "true"), "true");
}

/// The sequence the main-frame scroll-behavior page runs: instant and smooth
/// scrollIntoView calls under auto and smooth `scroll-behavior`, each waiting
/// for the position to stop changing.
#[test]
fn main_frame_scroll_into_view_sequence_completes() {
    let html = "<!doctype html><style>body{margin:0}.autoBehavior{scroll-behavior:auto}.smoothBehavior{scroll-behavior:smooth}</style>\
        <div id=pc style='position:absolute;left:0;top:0'><div id=t style='position:absolute;display:inline-block;width:10px;height:15px'></div></div>";
    let (e, mut page) = load(html);
    eval(&e, &mut page, r#"
        pc.style.width = (10 + innerWidth) * 5 + 'px'; pc.style.height = (20 + innerHeight) * 6 + 'px';
        window.L = (10 + innerWidth) * 3; window.T = (20 + innerHeight) * 4;
        t.style.left = L + 'px'; t.style.top = T + 'px';
        window.res = [];
        const se = document.scrollingElement, root = document.documentElement;
        function reset() { se.scrollLeft = 0; se.scrollTop = 0; se.scroll({left: 0, top: 0, behavior: 'instant'}); }
        function wait() { return new Promise(resolve => {
            let last = [se.scrollLeft, se.scrollTop], quiet = 0, frames = 0;
            (function tick() { frames++;
                const cur = [se.scrollLeft, se.scrollTop];
                if (cur[0] != last[0] || cur[1] != last[1]) { quiet = 0; last = cur; } else quiet++;
                if (quiet > 20 || frames > 5000) resolve(); else requestAnimationFrame(tick); })(); }); }
        async function run() {
            for (const css of ['autoBehavior', 'smoothBehavior']) for (const b of [undefined, 'auto', 'instant', 'smooth']) {
                reset(); root.className = css;
                const args = {inline: 'start', block: 'start'}; if (b) args.behavior = b;
                t.scrollIntoView(args);
                await wait();
                res.push(css + '/' + b + ':' + se.scrollLeft + ',' + se.scrollTop);
            }
            res.push('done');
        }
        run(); 0"#);
    let want = "done";
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut out = eval(&e, &mut page, "res[res.length - 1]");
    while out != want && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(16));
        e.tick(&mut page);
        out = eval(&e, &mut page, "res[res.length - 1]");
    }
    let info = eval(&e, &mut page, "res.join(' ') + ' | ' + scrollX + ',' + scrollY + ' | ' + root.className");
    let due = page.next_script_due();
    assert_eq!(out, want, "{info} due={due:?}");
}

#[test]
fn scroll_promises_settle_when_the_scroll_ends_or_is_interrupted() {
    let (e, mut page) = load(PAGE);
    eval(&e, &mut page, "window.log = []; var box = document.getElementById('box');
        var note = (name) => (r) => log.push(name + ':' + r.interrupted + ':' + box.scrollTop);
        box.scrollTo({top: 300, behavior: 'smooth'}).then(note('first'));
        box.scrollTo({top: 500, behavior: 'smooth'}).then(note('second')); 0");
    let done = "log.length === 2 ? log.map((l) => l.split(':').slice(0, 2).join(':')).sort().join() : ''";
    assert_eq!(run_until(&e, &mut page, done, "first:true,second:false"), "first:true,second:false");
    assert_eq!(eval(&e, &mut page, "log.find((l) => l.startsWith('second'))"), "second:false:500");
    // A plain assignment interrupts; a bad argument rejects.
    eval(&e, &mut page, "log = []; box.scrollBy({top: -400, behavior: 'smooth'}).then(note('cut')); box.scrollTop = 20;
        try { box.scroll(1); } catch (x) { log.push(x.name); } 0");
    assert_eq!(run_until(&e, &mut page, "log.sort().join()", "TypeError,cut:true:20"), "TypeError,cut:true:20");
}

/// A tab strip scrolled to an active tab that does not exist computes NaN:
/// that is position 0, not a box without a place.
#[test]
fn positions_that_are_not_finite_scroll_to_zero() {
    let (e, mut page) = load(PAGE);
    let js = r#"(() => {
      const box = document.getElementById('box'), out = [];
      const at = () => out.push(box.scrollLeft + ',' + box.scrollTop + ',' + document.getElementById('inner').getBoundingClientRect().left);
      const start = () => { box.scrollLeft = 50; box.scrollTop = 60; };
      start(); box.scrollLeft = NaN; at();
      start(); box.scrollTop = Infinity; at();
      start(); box.scrollTo({ left: undefined - 1 }); at();
      start(); box.scrollTo(NaN, -Infinity); at();
      start(); box.scrollBy(NaN, 5); at();
      scrollTo(0, 100); scrollTo(NaN, NaN); out.push(scrollX + ',' + scrollY);
      return out.join(' ');
    })()"#;
    assert_eq!(eval(&e, &mut page, js), "0,60,0 50,0,-50 0,60,0 0,0,0 50,65,-50 0,0");
}
