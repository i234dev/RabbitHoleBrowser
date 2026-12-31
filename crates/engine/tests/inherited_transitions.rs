//! What elements inherit from one that runs a transition or an animation: its value of
//! the moment while it runs, and the final one afterwards, however they were restyled meanwhile.
//! Every restyle is compared with one from scratch.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};
use std::time::Duration;

struct T { e: Engine, p: Page }

const SLOW: u64 = 50;

impl T {
    /// `.red` is the state before, `.p` has a transition of 50 seconds.
    fn new(body: &str) -> T {
        std::env::set_var("RH_VERIFY_INCREMENTAL", "1");
        let mut e = Engine::new_bundled_fonts_only();
        e.scripting = true;
        let html = format!("<!doctype html><style>#d {{ color: rgb(0, 0, 255) }} #d.red {{ color: rgb(255, 0, 0); visibility: hidden }} .p {{ transition: all 50s linear }}</style>{body}
            <script>const $ = i => document.getElementById(i), c = i => {{ const s = getComputedStyle($(i)); return s.color + ' ' + s.visibility; }};
            const ran = []; document.addEventListener('transitionrun', e => ran.push(e.target.id + ' ' + e.propertyName));</script>");
        let p = e.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 400., height: 300. });
        let mut t = T { e, p };
        t.wait(20);
        t
    }

    fn js(&mut self, script: &str) -> String {
        let out = self.e.eval_in_page(&mut self.p, script).trim_matches('\'').to_string();
        assert!(!out.contains("Error"), "{script}: {out}");
        out
    }

    /// Some frames in which `ms` thousandths of `.p`'s duration go by. The clock is moved, over effects that
    /// last [`SLOW`] times that, so what the machine takes does not count.
    fn wait(&mut self, ms: u64) {
        for step in 0..5 {
            // (What just changed starts in the first one.)
            if step > 0 { self.pass(ms / 4); }
            self.e.tick(&mut self.p);
            self.e.update_rendering(&mut self.p);
        }
    }

    fn pass(&mut self, ms: u64) {
        self.e.start -= Duration::from_millis(ms * SLOW);
    }

    /// The colors of the elements in one go; `true`: all are the same and lie between red and blue.
    #[track_caller]
    fn halfway(&mut self, ids: &str) {
        let got = self.js(&format!("'{ids}'.split(' ').map(c).join('|')"));
        let mut all = got.split('|');
        let first = all.next().unwrap();
        assert!(all.all(|o| o == first), "{ids}: {got}");
        assert!(first.ends_with("visible") && !first.starts_with("rgb(0, 0, 255)") && !first.starts_with("rgb(255, 0, 0)"), "{ids}: {got}");
    }

    #[track_caller]
    fn done(&mut self, ids: &str) {
        let got = self.js(&format!("'{ids}'.split(' ').map(i => i + ' ' + c(i)).filter(s => !s.endsWith(' rgb(0, 0, 255) visible')).join()"));
        assert_eq!(got, "", "not at the end value");
    }
}

const NEST: &str = "<div id=d class=red><a id=a class=p><i id=m><span id=s>x</span><span id=t>x</span></i></a></div>";

#[test]
fn a_child_follows_the_transition_and_ends_where_it_ends() {
    let mut t = T::new(NEST);
    t.js("c('s'); d.className = ''; 0");
    t.wait(250);
    t.halfway("a m s t");
    // (Restyled alone, and one between them.)
    t.js("s.style.outline = '0 solid red'; 0");
    t.halfway("a m s t");
    t.js("m.style.outline = '0 solid red'; 0");
    t.halfway("a m s t");
    t.js("a.style.outline = '0 solid red'; 0");
    t.halfway("a m s t");
    t.wait(100);
    t.halfway("a m s t");
    t.wait(900);
    t.done("a m s t");
}

/// The value of the first instant is the one from before: a child restyled there kept it for good.
#[test]
fn a_child_restyled_as_the_transition_starts_does_not_keep_the_old_value() {
    for own in ["", "transition: all 10s ease", "transition: all 100s ease"] {
        let mut t = T::new(NEST);
        t.js(&format!("s.style.cssText = '{own}'; c('s'); d.className = ''; c('s'); m.style.outline = s.style.outline = '0 solid red'; c('s'); a.append(document.createElement('b')); 0"));
        t.wait(1300);
        if own.contains("100s") { t.wait(900); }
        t.done("a m s t");
        assert!(t.js("getComputedStyle(a.lastChild).color") == "rgb(0, 0, 255)", "{own}");
    }
}

#[test]
fn a_child_inserted_halfway_follows() {
    let mut t = T::new(NEST);
    t.js("c('s'); d.className = ''; 0");
    t.wait(250);
    t.js("m.innerHTML += '<b id=n>n</b>'; a.insertAdjacentHTML('beforeend', '<b id=o><u id=q>n</u></b>'); 0");
    t.halfway("a m n o q s");
    t.wait(100);
    t.halfway("a m n o q s");
    t.wait(900);
    t.done("a m n o q s t");
}

#[test]
fn animations_and_script_animations_reach_the_child_too() {
    for start in ["a.style.animation = 'k 50s linear'", "a.animate({ color: ['rgb(255, 0, 0)', 'rgb(100, 0, 100)'] }, 50000)"] {
        let mut t = T::new("<style>@keyframes k { from { color: rgb(255, 0, 0) } to { color: rgb(100, 0, 100) } }</style><div id=d><a id=a><i id=m><span id=s>x</span></i></a></div>");
        t.js(&format!("c('s'); {start}; 0"));
        t.wait(250);
        t.halfway("a m s");
        t.js("s.style.outline = '0 solid red'; m.insertAdjacentHTML('beforeend', '<b id=n>n</b>'); 0");
        t.halfway("a m s n");
        t.wait(100);
        t.halfway("a m s n");
        t.wait(900);
        t.done("a m s n");
    }
}

/// Other inherited values do not go down with each frame, but none of the moment stays behind.
#[test]
fn no_other_inherited_value_of_the_moment_stays() {
    for start in ["a.style.fontSize = '40px'", "a.animate({ fontSize: ['10px', '20px'] }, 1000)"] {
        let mut t = T::new("<div id=d><a id=a class=p style='font-size: 10px'><i id=m><span id=s>x</span></i></a></div>");
        t.js(&format!("c('s'); {start}; 0"));
        t.wait(250);
        t.js("m.style.outline = '0 solid red'; a.insertAdjacentHTML('beforeend', '<b id=n>n</b>'); 0");
        t.wait(1100);
        assert_eq!(t.js("new Set([a, m, s, n].map(e => getComputedStyle(e).fontSize)).size"), "1", "{start}");
    }
}

#[test]
fn a_cancelled_transition_leaves_nothing_behind() {
    for (cancel, back) in [("a.style.display = 'none'", "a.style.display = ''"), ("a.style.transition = 'none'", ""), ("a.style.transitionProperty = 'opacity'", ""), ("d.style.display = 'none'", "d.style.display = ''"), ("a.getAnimations().forEach(x => x.cancel())", "")] {
        for touch in ["", "s.style.outline = '0 solid red'; c('s');"] {
            let mut t = T::new(NEST);
            t.js("c('s'); d.className = ''; 0");
            t.wait(250);
            t.halfway("a m s t");
            t.js(&format!("{touch} {cancel}; c('s'); {back}; 0"));
            t.wait(30);
            t.done("a m s t");
        }
    }
}

/// The after-change style of a child inherits from the after-change style of its parent.
#[test]
fn a_child_with_a_transition_of_its_own_starts_none_from_a_value_halfway() {
    let mut t = T::new("<div id=d class=red><a id=a class=p><i id=m><span id=s style='transition: color 5s linear, visibility 5s'>x</span><b id=u>y</b></i></a></div>");
    t.js("c('s'); d.className = ''; 0");
    t.wait(40);
    t.halfway("a m u");
    // (One for each property: another would start from what the parent shows.)
    let own = "ran.filter(r => r.startsWith('s ')).sort().join()";
    assert_eq!(t.js(own), "s color,s visibility");
    t.wait(210);
    t.halfway("a m u");
    t.done("s");
    assert_eq!(t.js(own), "s color,s visibility");
    t.js("ran.length = 0; s.style.outline = '0 solid red'; u.style.outline = '0 solid red'; 0");
    t.done("s");
    t.halfway("a m u");
    t.wait(100);
    t.js("m.style.outline = '0 solid red'; 0");
    t.wait(20);
    assert_eq!(t.js("ran.filter(r => !r.includes('outline')).join()"), "");
    t.done("s");
    t.wait(800);
    t.done("a m s u");
}

#[test]
fn a_color_that_changes_again_halfway_reaches_the_children() {
    let mut t = T::new(NEST);
    t.js("c('s'); d.className = ''; 0");
    t.wait(250);
    t.js("d.style.color = 'rgb(0, 200, 0)'; 0");
    t.wait(100);
    t.halfway("a m s t");
    t.wait(1100);
    assert_eq!(t.js("[a, m, s, $('t')].every(e => getComputedStyle(e).color === 'rgb(0, 200, 0)')"), "true");
}

#[test]
fn generated_content_follows() {
    let mut t = T::new("<style>#a::before { content: 'b' }</style><div id=d class=red><a id=a class=p></a></div>");
    let before = "getComputedStyle(a, '::before').color === getComputedStyle(a).color";
    t.js("c('a'); d.className = ''; 0");
    t.wait(250);
    assert_eq!(t.js(before), "true");
    t.halfway("a");
    t.wait(1000);
    assert_eq!(t.js(before), "true");
    t.done("a");
}

/// An element whose ancestor is hidden is not rendered: its transition is over, its animation starts anew.
#[test]
fn what_runs_inside_a_hidden_element_ends() {
    let mut t = T::new("<style>@keyframes k { from { color: rgb(255, 0, 0) } to { color: rgb(100, 0, 100) } }</style><div id=d class=red><a id=a class=p>x</a></div><div id=f><a id=g style='animation: k 500s linear'>y</a></div>
        <script>const ended = []; for (const n of ['transitioncancel', 'animationcancel', 'animationstart']) document.addEventListener(n, e => ended.push(e.target.id + ' ' + n), true)</script>");
    t.js("c('a'); d.className = ''; 0");
    t.wait(250);
    t.js("ended.length = 0; d.style.display = f.style.display = 'none'; c('a'); 0");
    t.wait(30);
    assert_eq!(t.js("ended.sort().join() + document.getAnimations().length"), "a transitioncancel,a transitioncancel,g animationcancel0");
    t.js("ended.length = 0; d.style.display = f.style.display = ''; 0");
    t.wait(30);
    t.done("a");
    assert_eq!(t.js("ended.join() + (document.getAnimations()[0].currentTime < 10000)"), "g animationstarttrue");
}

/// A keyframe that says `inherit`, or in units of the root or a container, follows them though the element's own style stays.
#[test]
fn keyframes_follow_what_is_around_the_element() {
    let mut t = T::new("<style>#box { container-type: size; width: 200px; height: 200px } @keyframes i { from { fill-opacity: inherit; left: 10rem; top: 10cqw } to { fill-opacity: inherit; left: 10rem; top: 10cqw } } .t { position: relative }</style>
        <div id=box><div id=w style='fill-opacity: 1'><div id=e class=t>x</div><div id=f class=t style='animation: i 500s linear paused'>x</div></div></div>
        <script>const k = {fillOpacity: 'inherit', left: '10rem', top: '10cqw'}; e.animate([k, k], 500000).pause();
        const all = () => [e, f].map(n => { const s = getComputedStyle(n); return s.fillOpacity + ' ' + s.left + ' ' + s.top; }).join('|')</script>");
    assert_eq!(t.js("all()"), "1 160px 20px|1 160px 20px");
    assert_eq!(t.js("w.style.fillOpacity = .5; all()"), "0.5 160px 20px|0.5 160px 20px");
    assert_eq!(t.js("box.style.width = '300px'; all()"), "0.5 160px 30px|0.5 160px 30px");
    assert_eq!(t.js("document.documentElement.style.fontSize = '20px'; all()"), "0.5 200px 30px|0.5 200px 30px");
}

/// Ticks until something changed, then: how many layouts it took and whether the picture is the one of a layout from scratch.
fn frame(t: &mut T) -> u64 {
    let layouts = |t: &T| t.p.incr.stats.layout_incremental + t.p.incr.stats.layout_full;
    let before = layouts(t);
    t.pass(30);
    t.e.tick(&mut t.p);
    t.e.flush_display_list(&mut t.p);
    let took = layouts(t) - before;
    let shown = format!("{:?}", t.p.display_list.items);
    t.p.incr.invalidate_layout();
    t.e.flush_display_list(&mut t.p);
    assert_eq!(shown, format!("{:?}", t.p.display_list.items), "not the picture of a new layout");
    took
}

/// A color that goes down is drawn without a layout where it is all that changes, and what sets its own stays.
#[test]
fn a_color_on_its_way_is_drawn_without_layout() {
    let body = "<div id=d class=red style='visibility: visible'><div id=a style='transition: color 200s linear'>text<p id=m>one <b id=s>two</b> <i style='background: #eee; padding: 2px'>three</i></p>
        <ul><li>item</li><li style='color: green'>own <u style='text-decoration: none'>in it</u></li></ul>loose<div>block</div>tail<span style='display: inline-block'>boxed</span>
        <div style='display: flex'>flex<b>item</b></div><div style='display: contents'>direct</div></div></div>";
    let mut t = T::new(body);
    t.js("c('s'); d.className = ''; c('s'); 0");
    frame(&mut t);
    for _ in 0..4 {
        assert_eq!(frame(&mut t), 0);
        t.halfway("a s");
    }
    // (Those that take the color are known anew after a restyle.)
    t.js("m.style.color = 'green'; a.append(s); s.offsetTop; 0");
    frame(&mut t);
    assert_eq!(frame(&mut t), 0);
    assert_eq!(t.js("getComputedStyle(m).color"), "rgb(0, 128, 0)");
    t.halfway("a s");
    t.js("d.append(s); s.offsetTop; 0");
    frame(&mut t);
    frame(&mut t);
    assert_eq!(t.js("getComputedStyle(s).color"), "rgb(0, 0, 255)");
    t.wait(4000);
    t.done("a s");
}

/// What is drawn in the color in other ways is laid out, and right.
#[test]
fn a_color_drawn_in_other_ways_is_right_in_every_frame() {
    for inside in ["<u>line <b>below</b></u>", "<b style='border: 1px solid'>border</b>", "<b style='text-shadow: 1px 1px'>x</b>", "<b style='-webkit-text-stroke: 1px'>x</b>", "<b style='text-emphasis: dot'>x</b>",
        "<p class=l>letter</p>", "<b class=g>x</b>", "<div style='writing-mode: vertical-rl'>x<b>y</b></div>", "<table style='border-collapse: collapse'><td style='border: 1px solid'>x</table>",
        "<svg width=9 height=9><rect width=9 height=9 fill=currentColor /></svg>", "<button>x</button><input value=y>", "<div style='width: 20px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap'>long text here</div>",
        "<b style='color: color-mix(in srgb, currentcolor, black)'>x</b>", "<ol><li>x<li class=k>y</ol>", "<table><td>cell</table>", "<div style='columns: 2; column-rule: 1px solid'>a<br>b</div>"] {
        let mut t = T::new(&format!("<style>.l::first-letter {{ font-size: 2em }} .g::before {{ content: 'g' }} .k::marker {{ color: green }}</style><div id=d class=red><a id=a class=p>text {inside} after</a></div>"));
        t.js("c('a'); d.className = ''; c('a'); 0");
        for _ in 0..4 { frame(&mut t); }
    }
}
