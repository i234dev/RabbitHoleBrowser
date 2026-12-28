//! `pinch X Y RATIO [DX DY]` and `pan DX DY` of a scripted session: fingers on
//! the page, with the events the page gets for them and its say in it. The
//! window's gesture code (Android) has its own states; the page, the zoom and
//! the drawing are the same.

use super::Session;
use crate::gui::content::{ToContent, TouchPhase as Phase};
use crate::gui::pinch::Pinch;
use crate::gui::touch::{TOUCH_ACTION_AUTO, TOUCH_ACTION_PINCH};
use rabbithole_engine::Modifiers;
use std::time::Duration;
use winit::dpi::PhysicalPosition;

/// Distance (window px) between the fingers when they go down.
const SPAN: f32 = 120.0;
const SLOP: f32 = 16.0; // (Of the distance: two of one finger's.)
const STEPS: usize = 8;

fn numbers(arg: &str, least: usize) -> Result<Vec<f32>, String> {
    let v: Vec<f32> = arg.split_whitespace().map(|v| v.parse::<f32>().ok().filter(|v| v.is_finite()).ok_or(format!("{v:?} is not a number"))).collect::<Result<_, _>>()?;
    if v.len() < least { Err(format!("needs {least} numbers")) } else { Ok(v) }
}

impl Session {
    fn finger(&mut self, seq: u32, phase: Phase, id: u32, at: (f32, f32), cancelable: bool) -> bool {
        let css = self.app.to_css_clamped(PhysicalPosition::new(at.0 as f64, at.1 as f64));
        let Some(tab) = self.app.tab() else { return false };
        if phase == Phase::Start && id == 1 {
            tab.embeds.second_finger();
        }
        tab.send(ToContent::Touch { seq, phase, id, x: css.0, y: css.1, mods: Modifiers::default(), cancelable });
        tab.embeds.touch_delivered()
    }

    pub(super) fn pinch(&mut self, arg: &str) -> Result<String, String> {
        let v = numbers(arg, 3)?;
        let (ratio, drag) = (v[2], (v.get(3).copied().unwrap_or(0.0), v.get(4).copied().unwrap_or(0.0)));
        if !(0.05..=20.0).contains(&ratio) {
            return Err("pinch needs a ratio from 0.05 to 20".into());
        }
        let (area, s) = (self.app.chrome().page_area(), self.app.page_scale());
        let middle = (area.x + v[0] * s, area.y + v[1] * s);
        // The fingers go down so far apart that the closing ones end SPAN apart.
        let first = if ratio < 1.0 { SPAN / ratio } else { SPAN };
        let pair = |span: f32, t: f32| {
            let (x, y) = (middle.0 + drag.0 * s * t, middle.1 + drag.1 * s * t);
            [(x - span / 2.0, y), (x + span / 2.0, y)]
        };
        let mut seq = 0;
        let mut next = || { seq += 1; seq };
        self.app.touch_answers.clear();
        let down = pair(first, 0.0);
        let mut asked = 0;
        for (id, at) in down.into_iter().enumerate() {
            asked += self.finger(next(), Phase::Start, id as u32, at, true) as usize;
        }
        // Past the slop before the zoom starts, as on a screen.
        let past = pair(first + if ratio < 1.0 { -SLOP - 1.0 } else { SLOP + 1.0 }, 0.0);
        for (id, at) in past.into_iter().enumerate() {
            asked += self.finger(next(), Phase::Move, id as u32, at, true) as usize;
        }
        self.pump_until(Duration::from_secs(5), |s| s.app.touch_answers.len() >= asked);
        let answers = std::mem::take(&mut self.app.touch_answers);
        let prevented = answers.iter().any(|a| a.1);
        // (Only the answers to the first events carry `touch-action`.)
        let action = answers.iter().filter(|a| a.0 <= 2).fold(TOUCH_ACTION_AUTO, |bits, a| bits & a.2);
        let taken = !prevented && action & TOUCH_ACTION_PINCH != 0;
        let mut pinch = Pinch::new(down, SLOP / 2.0);
        for (i, at) in past.into_iter().enumerate() {
            pinch.moved(i, at);
        }
        let mut scroll = self.app.tab().ok_or("no tab")?.scroll;
        if taken {
            pinch.start();
            for id in 0..2 {
                self.app.send_active(ToContent::TouchPointerCancel { id, mods: Modifiers::default() });
            }
        }
        let start = first + if ratio < 1.0 { -SLOP - 1.0 } else { SLOP + 1.0 };
        for i in 1..=STEPS {
            let t = i as f32 / STEPS as f32;
            for (id, at) in pair(start * ratio.powf(t), t).into_iter().enumerate() {
                pinch.moved(id, at);
                self.finger(next(), Phase::Move, id as u32, at, !taken);
            }
            if let Some(step) = pinch.step() {
                scroll = self.app.pinch_by(scroll, step.ratio, step.from, step.to);
            }
            self.step();
        }
        for (id, at) in pair(start * ratio, 1.0).into_iter().enumerate() {
            self.finger(next(), Phase::End, id as u32, at, !taken);
        }
        self.app.end_pinch();
        self.pump(Duration::from_millis(500));
        let v = self.app.visual();
        Ok(format!("{}scale={:.3} x={:.1} y={:.1} scroll={:.1},{:.1}", if taken { "" } else { "refused " }, v.scale, v.x, v.y, scroll.0, scroll.1))
    }

    pub(super) fn double_tap(&mut self, arg: &str) -> Result<String, String> {
        let v = numbers(arg, 2)?;
        if !self.app.double_tap_zooms() {
            return Ok("no double-tap zoom here".into());
        }
        let (x, y) = self.app.visual().to_layout((v[0], v[1]));
        self.app.double_tap(x, y);
        self.pump(Duration::from_millis(900));
        let v = self.app.visual();
        Ok(format!("scale={:.3} x={:.1} y={:.1}", v.scale, v.x, v.y))
    }

    pub(super) fn pan(&mut self, arg: &str) -> Result<String, String> {
        let v = numbers(arg, 2)?;
        let scroll = self.app.tab().ok_or("no tab")?.scroll;
        let scale = self.app.visual().scale;
        let (x, y) = self.app.pan_viewports(scroll, v[0] / scale, v[1] / scale);
        self.pump(Duration::from_millis(500));
        let v = self.app.visual();
        Ok(format!("scale={:.3} x={:.1} y={:.1} scroll={x:.1},{y:.1}", v.scale, v.x, v.y))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::content::tests::far::Tiles;
    use crate::gui::content::FromContent;

    /// A session and what keeps its tiles on: without them a zoomed page is
    /// never sharp.
    struct Open(Session, #[allow(dead_code)] Tiles);

    impl Open {
        /// Ends the session and lets the next one have the tiles: a test may
        /// open several, one after the other.
        fn finish(self) {
            self.0.finish();
        }
    }

    impl std::ops::Deref for Open {
        type Target = Session;
        fn deref(&self) -> &Session {
            &self.0
        }
    }

    impl std::ops::DerefMut for Open {
        fn deref_mut(&mut self) -> &mut Session {
            &mut self.0
        }
    }

    /// A session showing `html`, served from this machine.
    fn open(html: &str) -> Open {
        open_at(html, 1200, 800)
    }

    fn open_at(html: &str, width: u32, height: u32) -> Open {
        use std::io::{Read, Write};
        let page = format!("<!doctype html><title>zoom</title>{html}");
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for conn in server.incoming() {
                let Ok(mut c) = conn else { return };
                let mut request = [0; 4096];
                let _ = c.read(&mut request);
                let (mime, page) = if request.starts_with(b"GET /phone ") {
                    ("text/html", "<!doctype html><meta name=viewport content='width=device-width'><title>phone</title>")
                } else if request.starts_with(b"GET /plain.txt ") {
                    ("text/plain", "Plain text")
                } else if request.starts_with(b"GET /single.svg ") {
                    ("image/svg+xml", "<svg xmlns='http://www.w3.org/2000/svg' width='800' height='600'/>")
                } else {
                    ("text/html", page.as_str())
                };
                let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
            }
        });
        let tiles = Tiles::on();
        let mut s = Open(Session::new(None, false).unwrap(), tiles);
        s.app.viewport_meta = true; // (As on a phone.)
        s.app.windowless_size = winit::dpi::PhysicalSize::new(width, height);
        s.app.sync_view(0);
        s.command(&format!("open http://127.0.0.1:{port}/")).unwrap();
        s.command("wait-load").unwrap();
        assert_eq!(ask(&mut s, "document.title"), "zoom");
        s
    }

    /// What `js` gives, a string without its quotes.
    fn ask(s: &mut Session, js: &str) -> String {
        s.eval(js).unwrap().trim_matches('\'').to_string()
    }

    fn near(a: f32, b: f32) {
        assert!((a - b).abs() < 0.6, "{a} is not {b}");
    }

    /// The window at a point of the page area (px), and the picture around it.
    fn pixel(s: &mut Session, x: f32, y: f32) -> u32 {
        let size = s.app.windowless_size;
        let _ = s.app.paint(size.width, size.height);
        let area = s.app.chrome().page_area();
        let c = &s.app.canvas;
        c.data[(area.y + y) as usize * c.width as usize + (area.x + x) as usize] & 0xff_ffff
    }

    /// That point shows `color`, at once or when the sharp picture has come.
    fn shows(s: &mut Session, x: f32, y: f32, color: u32) -> bool {
        s.pump_until(Duration::from_secs(10), |s| pixel(s, x, y) == color)
    }

    const TALL: &str = "<style>body{margin:0;height:5000px}#bar{position:fixed;left:0;top:0;width:100%;height:20px;background:#00f}
        #lines{position:absolute;left:0;top:100px;width:600px;height:300px;background:repeating-linear-gradient(90deg,#f00 0 1px,#0f0 1px 2px)}</style>
        <div id=lines></div><div id=bar></div>";

    #[test]
    fn two_fingers_zoom_the_page_and_the_page_hears_of_it() {
        let mut s = open(&format!("{TALL}<script>log=[];
            for (const t of ['touchstart','touchmove','touchend']) addEventListener(t, e => log.push(t + e.touches.length));
            visualViewport.addEventListener('resize', () => log.push('resize'));
            visualViewport.addEventListener('scroll', () => log.push('scroll'));
            addEventListener('resize', () => log.push('WINDOW'));</script>"));
        let inner = ask(&mut s, "innerWidth+' '+innerHeight");
        s.pinch("300 200 3").unwrap();
        let v = s.app.visual();
        near(v.scale, 3.0);
        // What was under the fingers is under them still.
        let (x, y) = v.to_layout((300.0, 200.0));
        near(x, 300.0);
        near(y, 200.0);
        let told: Vec<f32> = ask(&mut s, "[visualViewport.scale,visualViewport.offsetLeft,visualViewport.offsetTop,visualViewport.width*visualViewport.scale].join(' ')").split(' ').map(|v| v.parse().unwrap()).collect();
        for (a, b) in told.iter().zip([v.scale, v.x, v.y, 1200.0]) {
            near(*a, b);
        }
        assert_eq!(ask(&mut s, "innerWidth+' '+innerHeight"), inner);
        let log = ask(&mut s, "log.join(' ')");
        assert!(log.starts_with("touchstart1 touchstart2 touchmove2") && log.contains("resize") && log.contains("scroll") && log.ends_with("touchend1 touchend0"), "{log}");
        assert!(!log.contains("WINDOW"), "{log}");
        // Zooming out ends at the page as it was.
        s.pinch("300 200 0.1").unwrap();
        assert_eq!(s.app.visual(), Default::default());
        assert_eq!(ask(&mut s, "visualViewport.scale+' '+visualViewport.offsetTop"), "1 0");
        s.finish();
    }

    #[test]
    fn the_picture_is_sharp_after_the_gesture_and_input_lands_where_it_shows() {
        let mut s = open(&format!("{TALL}<script>hit='';addEventListener('click',e=>hit=e.clientX+' '+e.clientY)</script>"));
        s.pinch("300 200 3").unwrap();
        // Lines of one CSS px, three px wide now, without a blurred edge.
        let area = s.app.chrome().page_area();
        let mut row: Vec<u32> = Vec::new();
        let sharp = s.pump_until(Duration::from_secs(10), |s| {
            let _ = s.app.paint(1200, 800);
            let from = (area.y as usize + 200) * 1200;
            row = s.app.canvas.data[from + 100..from + 700].iter().map(|p| p & 0xff_ffff).collect();
            row.iter().all(|&p| p == 0xff0000 || p == 0x00ff00)
        });
        assert!(sharp, "{:x?}", &row[..20]);
        let changes = row.windows(2).filter(|w| w[0] != w[1]).count();
        assert!((196..=203).contains(&changes), "{changes} edges in 200 CSS px");
        let (x, y) = s.app.to_css(PhysicalPosition::new((area.x + 330.0) as f64, (area.y + 260.0) as f64)).unwrap();
        near(x, 310.0);
        near(y, 220.0);
        s.command(&format!("click {x} {y}")).unwrap();
        let hit = ask(&mut s, "hit");
        near(hit.split(' ').next().unwrap().parse().unwrap(), 310.0);
        s.finish();
    }

    #[test]
    fn a_finger_moves_the_screen_first_and_then_the_page() {
        let mut s = open(TALL);
        s.pinch("0 0 2").unwrap();
        let vp = s.app.css_viewport();
        s.pan("0 100").unwrap();
        near(s.app.visual().y, 50.0);
        assert_eq!(s.app.tab().unwrap().scroll.1, 0.0);
        // The fixed bar belongs to the layout viewport: it went off screen.
        assert_ne!(pixel(&mut s, 400.0, 5.0), 0x0000ff);
        s.pan(&format!("0 {}", vp.height + 200.0)).unwrap();
        near(s.app.visual().y, vp.height / 2.0);
        near(s.app.tab().unwrap().scroll.1, 150.0);
        near(ask(&mut s, "scrollY").parse().unwrap(), 150.0);
        s.pan("0 -10000").unwrap();
        assert_eq!((s.app.visual().y, s.app.tab().unwrap().scroll.1), (0.0, 0.0));
        assert!(shows(&mut s, 400.0, 5.0, 0x0000ff));
        assert!(shows(&mut s, 400.0, 39.0, 0x0000ff), "twice as tall");
        assert_ne!(pixel(&mut s, 400.0, 41.0), 0x0000ff);
        s.finish();
    }

    #[test]
    fn a_page_can_keep_or_forbid_the_pinch() {
        for (html, why) in [
            ("<style>html{touch-action:pan-y}</style><p>x", "touch-action"),
            ("<script>addEventListener('touchstart',e=>e.preventDefault(),{passive:false})</script><p>x", "touchstart"),
            ("<script>addEventListener('touchmove',e=>{if(e.touches.length==2)e.preventDefault()},{passive:false})</script><p>x", "touchmove"),
        ] {
            let mut s = open(html);
            let r = s.pinch("300 200 2").unwrap();
            assert!(r.starts_with("refused") && !s.app.visual().zoomed(), "{why}: {r}");
            s.finish();
        }
        // A page that may not be zoomed follows the point between the fingers.
        for meta in ["width=device-width,user-scalable=no", "maximum-scale=1"] {
            let mut s = open(&format!("<meta name=viewport content='{meta}'>{TALL}"));
            for (gesture, scroll) in [("300 200 3", 0.0), ("300 200 3 0 -150", 150.0), ("300 200 0.4", 150.0)] {
                s.pinch(gesture).unwrap();
                let tab = s.app.tab().unwrap();
                assert!(!tab.visual.zoomed() && !tab.zoomed_by_hand, "{meta}: {gesture}");
                near(tab.scroll.1, scroll);
            }
            s.finish();
        }
        for (html, max) in [("<meta name=viewport content='maximum-scale=2.5'><p>x", 2.5), ("<style>html{touch-action:manipulation}</style><p>x", 5.0), ("<meta name=viewport content='maximum-scale=99'><p>x", 10.0)] {
            let mut s = open(html);
            s.pinch("300 200 20").unwrap();
            near(s.app.visual().scale, max);
            s.finish();
        }
    }

    #[test]
    fn scroll_snap_does_not_pull_a_zoomed_page() {
        let mut s = open("<style>html{scroll-snap-type:y mandatory}body{margin:0}section{height:100vh;scroll-snap-align:start}</style><section>a</section><section>b</section><section>c</section>");
        let page = s.app.css_viewport().height;
        s.pinch("300 200 2 0 -30").unwrap();
        let v = s.app.visual();
        assert_eq!(s.app.tab().unwrap().scroll.1, 0.0);
        s.pan("0 100").unwrap();
        s.pump(Duration::from_millis(800));
        near(s.app.visual().y, v.y + 50.0);
        assert_eq!(s.app.tab().unwrap().scroll.1, 0.0, "only the screen moved");
        // Zooming out over the page boundary: at rest on a snap position.
        s.pan(&format!("0 {}", page * 1.8)).unwrap();
        s.pinch("300 200 0.1").unwrap();
        s.pump(Duration::from_millis(1500));
        let at = s.app.tab().unwrap().scroll.1 / page;
        assert!((at - at.round()).abs() < 0.01, "{at} pages");
        s.finish();
    }

    /// One finger goes down at `at` (page px) and `way` px on: does it pull?
    fn pull(s: &mut Session, at: (f32, f32), way: f32) -> bool {
        let area = s.app.chrome().page_area();
        let on = |dy: f32| (area.x + at.0, area.y + at.1 + dy);
        s.app.touch_answers.clear();
        let from_top = s.app.page_at_top();
        assert!(s.finger(1, Phase::Start, 0, on(0.0), true));
        assert!(s.pump_until(Duration::from_secs(5), |s| !s.app.touch_answers.is_empty()));
        let (_, prevented, bits) = s.app.touch_answers[0];
        let state = s.app.pull_state_at(at, Some(bits & crate::gui::touch::TOUCH_PULLS_PAGE != 0));
        let drag = crate::gui::pull::Drag { dy: way, from_top, browsers: !prevented, ..state };
        let pulls = drag.verdict() == crate::gui::pull::Verdict::Pull;
        if pulls {
            s.app.begin_pull(false);
            assert_eq!(s.app.drag_pull(way), 0.0);
        }
        s.finger(2, Phase::Move, 0, on(way), false);
        s.finger(3, Phase::End, 0, on(way), false);
        pulls
    }

    #[test]
    fn a_page_pulled_down_from_its_top_loads_again() {
        let mut s = open(&format!("{TALL}<script>scrolls=0;addEventListener('scroll',()=>scrolls++);addEventListener('resize',()=>scrolls++)</script>"));
        // Pulled and let go before the threshold: the picture comes back, the page hears nothing.
        ask(&mut s, "window.same = 1");
        assert!(shows(&mut s, 50.0, 5.0, 0x0000ff));
        assert!(pull(&mut s, (300.0, 200.0), 60.0));
        let down = s.app.pull_offset();
        assert!(down > 10.0 && down < 60.0, "{down}");
        // The fixed bar goes with everything else; over it is the page's color.
        assert_eq!(pixel(&mut s, 50.0, 5.0), 0xffffff);
        assert_eq!(pixel(&mut s, 50.0, down + 5.0), 0x0000ff);
        s.app.release_pull();
        assert!(s.pump_until(Duration::from_secs(5), |s| { s.app.tick_pull(); s.app.pull.is_none() }));
        assert!(shows(&mut s, 50.0, 5.0, 0x0000ff));
        assert_eq!(ask(&mut s, "same+' '+scrolls+' '+scrollY"), "1 0 0");
        // Past it.
        assert!(pull(&mut s, (300.0, 200.0), 400.0));
        s.app.release_pull();
        assert!(s.app.tab().unwrap().is_loading());
        assert!(s.pump_until(Duration::from_secs(20), |s| { s.app.tick_pull(); s.app.pull.is_none() }));
        s.command("wait-load").unwrap();
        assert_eq!(ask(&mut s, "typeof same"), "undefined");
        // Not from further down.
        ask(&mut s, "scrollTo(0,500)");
        assert!(s.pump_until(Duration::from_secs(5), |s| s.app.tab().unwrap().scroll.1 == 500.0));
        assert!(!pull(&mut s, (300.0, 200.0), 400.0));
        s.finish();
    }

    #[test]
    fn a_page_that_keeps_the_finger_or_the_overscroll_is_not_pulled() {
        for keeps in ["<style>html{overscroll-behavior-y:contain}</style>", "<style>body{overscroll-behavior:none}</style>", "<style>body{overflow:hidden}</style>",
            "<script>addEventListener('touchstart',e=>e.preventDefault(),{passive:false})</script>"] {
            let mut s = open(&format!("{TALL}{keeps}"));
            assert!(!pull(&mut s, (300.0, 200.0), 400.0), "{keeps}");
            s.finish();
        }
    }

    #[test]
    fn the_find_bar_brings_a_match_on_screen() {
        let mut s = open("<style>body{margin:0;height:4000px}p{position:absolute;left:900px;top:2500px}</style><p>needle");
        s.pinch("0 0 4").unwrap();
        s.app.tab().unwrap().send(ToContent::Find("needle".into()));
        s.pump(Duration::from_millis(600));
        let r = ask(&mut s, "(r=>r.x+' '+r.y)(document.querySelector('p').getBoundingClientRect())");
        let (x, y) = r.split_once(' ').unwrap();
        let (x, y): (f32, f32) = (x.parse().unwrap(), y.parse().unwrap());
        let vp = s.app.css_viewport();
        let shown = s.app.visual().rect((vp.width, vp.height));
        assert!(shown.contains(x + 5.0, y + 5.0), "{shown:?} does not hold {x},{y}");
        s.finish();
    }

    #[test]
    fn reload_and_back_show_what_was_on_screen_and_a_new_page_is_not_zoomed() {
        let mut s = open(TALL);
        s.pinch("300 200 3").unwrap();
        s.pan("0 2700").unwrap();
        let (left, scroll) = (s.app.visual(), s.app.tab().unwrap().scroll);
        assert!(scroll.1 > 100.0 && left.zoomed());
        let same = |s: &mut Session, how: &str| {
            s.command("wait-load").unwrap();
            s.pump(Duration::from_millis(500));
            let (v, at) = (s.app.visual(), s.app.tab().unwrap().scroll);
            assert!((v.scale - left.scale).abs() < 1e-3 && (v.x - left.x).abs() < 0.5 && (v.y - left.y).abs() < 0.5, "{how}: {v:?}, not {left:?}");
            assert!((at.1 - scroll.1).abs() < 1.0, "{how}: scrolled to {at:?}, not {scroll:?}");
            near(ask(s, "visualViewport.scale").parse().unwrap(), left.scale);
        };
        s.command("reload").unwrap();
        same(&mut s, "reload");
        ask(&mut s, "location.href = '/other'");
        s.pump(Duration::from_millis(300));
        s.command("wait-load").unwrap();
        assert_eq!((s.app.visual(), ask(&mut s, "location.pathname+visualViewport.scale").as_str()), (Default::default(), "/other1"));
        s.command("back").unwrap();
        same(&mut s, "back");
        s.finish();
    }

    /// As Chrome, unless the page says it does that itself.
    #[test]
    fn back_and_reload_show_an_unzoomed_page_where_it_was_too() {
        for (script, back) in [("", 1500.0), ("history.scrollRestoration='nonsense'", 1500.0), ("history.scrollRestoration='manual'", 0.0)] {
            let mut s = open(&format!("{TALL}<script>{script}</script>"));
            let at = |s: &mut Session, how: &str, y: f32| {
                s.command("wait-load").unwrap();
                s.pump(Duration::from_millis(500));
                assert_eq!((s.app.visual(), s.app.tab().unwrap().scroll.1), (Default::default(), y), "{how} {script}");
                near(ask(s, "scrollY").parse().unwrap(), y);
            };
            ask(&mut s, "scrollTo(0,1500)");
            at(&mut s, "scrolled", 1500.0);
            ask(&mut s, "location.href = '/other'");
            s.pump(Duration::from_millis(300));
            at(&mut s, "another page", 0.0);
            s.command("back").unwrap();
            at(&mut s, "back", back);
            ask(&mut s, "scrollTo(0,700)");
            at(&mut s, "scrolled", 700.0);
            s.command("reload").unwrap();
            at(&mut s, "reload", if back > 0.0 { 700.0 } else { 0.0 });
            s.finish();
        }
    }

    #[test]
    fn a_double_tap_zooms_only_a_wide_page_not_made_for_phones() {
        let mut s = open(TALL);
        assert!(s.double_tap("200 200").unwrap().starts_with("no"));
        s.finish();
        // Wide, but made for phones: Chrome's own answer is no.
        let mut s = open("<meta name=viewport content='width=device-width'><style>body{width:3000px}</style><p>x");
        assert!(s.double_tap("200 200").unwrap().starts_with("no"));
        s.finish();
        let mut s = open("<style>body{margin:0;width:3000px;height:4000px}#a{position:absolute;left:100px;top:300px;width:400px;height:200px}</style><p id=a>some <b id=b>text</b></p>");
        s.double_tap("120 310").unwrap();
        let v = s.app.visual();
        near(v.scale, 1.2);
        // The paragraph, not the word, in the middle of the screen or as near as the page's edge lets it.
        assert!(v.x < 1.0, "{v:?}");
        s.pinch("120 310 3").unwrap();
        s.double_tap("50 50").unwrap();
        near(s.app.visual().scale, 1.0);
        s.finish();
    }

    /// Chrome 159, 360x640 at scale 2.5: the screen moves over the layout
    /// viewport first, the page scrolls by the rest; focus moves no more than
    /// it must, `scrollTo` never moves the screen.
    #[test]
    fn scripts_bring_an_element_on_the_zoomed_screen() {
        let mut s = open("<style>body{margin:0;height:5000px}input{position:absolute;left:700px;top:3000px;width:100px;height:20px;padding:0;border:0}
            #f{position:fixed;left:600px;top:500px;width:50px;height:20px}</style><input id=i><a id=t name=t style='position:absolute;top:2000px'>t</a><a id=end style='position:absolute;top:4700px'>e</a><a id=l href='#end'>l</a><button id=f>f</button>");
        s.pinch("0 0 4").unwrap();
        let vp = s.app.css_viewport();
        let room = vp.height * 0.75;
        ask(&mut s, "scrollTo(0,500)");
        s.pump(Duration::from_millis(200));
        assert_eq!((s.app.visual().x, s.app.visual().y, s.app.tab().unwrap().scroll.1), (0.0, 0.0, 500.0));
        // Scripts see it at once.
        let told = ask(&mut s, "log=0;visualViewport.addEventListener('scroll',()=>log++);i.scrollIntoView();[visualViewport.pageTop,visualViewport.offsetTop,visualViewport.offsetLeft].join(' ')");
        let told: Vec<f32> = told.split(' ').map(|v| v.parse().unwrap()).collect();
        s.pump(Duration::from_millis(300));
        let v = s.app.visual();
        near(told[0], 3000.0);
        near(v.y, room);
        near(told[1], v.y);
        near(v.x, 800.0 - vp.width / 4.0);
        near(told[2], v.x);
        near(s.app.tab().unwrap().scroll.1, 3000.0 - room);
        assert_eq!(ask(&mut s, "log"), "1");
        // Focus: in the middle when it was off screen, across nothing changes.
        ask(&mut s, "scrollTo(0,0);i.focus()");
        s.pump(Duration::from_millis(300));
        near(s.app.visual().x, v.x);
        near(s.app.visual().y, room);
        near(s.app.tab().unwrap().scroll.1, 3010.0 - vp.height / 8.0 - room);
        // It is on screen: nothing moves.
        let before = (s.app.visual(), s.app.tab().unwrap().scroll);
        ask(&mut s, "i.blur();i.focus()");
        s.pump(Duration::from_millis(200));
        assert_eq!((s.app.visual(), s.app.tab().unwrap().scroll), before);
        // A fixed box: only the screen moves.
        ask(&mut s, "f.scrollIntoView()");
        s.pump(Duration::from_millis(200));
        near(s.app.visual().y, 500.0f32.min(room));
        assert_eq!(s.app.tab().unwrap().scroll, before.1);
        // A link to a place in the page.
        ask(&mut s, "location.hash='t'");
        s.pump(Duration::from_millis(400));
        near(s.app.visual().y + s.app.tab().unwrap().scroll.1, 2000.0);
        // To the very end of it, which the page cannot scroll to alone.
        ask(&mut s, "l.click()");
        s.pump(Duration::from_millis(500));
        near(s.app.visual().scale, 4.0);
        near(s.app.visual().y + s.app.tab().unwrap().scroll.1, 4700.0);
        s.finish();
    }

    #[test]
    fn a_page_opens_at_the_scale_it_asks_for() {
        for (content, scale, out) in [("initial-scale=2", 2.0, 1.0), ("minimum-scale=2", 2.0, 2.0), ("initial-scale=2,user-scalable=no", 2.0, 2.0), ("initial-scale=2,maximum-scale=1", 1.0, 1.0)] {
            let mut s = open(&format!("<meta name=viewport content='width=device-width,{content}'>{TALL}"));
            s.pump(Duration::from_millis(300));
            near(s.app.visual().scale, scale);
            assert_eq!((s.app.visual().x, s.app.visual().y), (0.0, 0.0));
            near(ask(&mut s, "visualViewport.scale").parse().unwrap(), scale);
            s.pinch("300 200 0.2").unwrap();
            near(s.app.visual().scale, out);
            s.finish();
        }
    }

    #[test]
    fn a_page_without_a_width_fills_the_screen_at_its_initial_scale() {
        let mut s = open(&format!("<meta name=viewport content='initial-scale=2'>{TALL}<script>hit='';addEventListener('click',e=>hit=e.clientX+' '+e.clientY)</script>"));
        s.pump(Duration::from_millis(500));
        assert_eq!(s.app.visual(), Default::default());
        assert_eq!(ask(&mut s, "[innerWidth,document.documentElement.clientWidth,visualViewport.width,visualViewport.scale,devicePixelRatio,matchMedia('(width: 600px)').matches].join(' ')"), "600 600 600 2 1 true");
        assert!(shows(&mut s, 400.0, 39.0, 0x0000ff), "twice as tall");
        assert_ne!(pixel(&mut s, 400.0, 41.0), 0x0000ff);
        s.command("click 100 60").unwrap();
        assert_eq!(ask(&mut s, "hit"), "100 60");
        // 5 times the screen at most, as any page.
        s.pinch("300 200 9").unwrap();
        near(s.app.visual().scale, 2.5);
        near(ask(&mut s, "visualViewport.scale").parse().unwrap(), 5.0);
        s.finish();
    }

    #[test]
    fn phone_fit_keeps_the_css_width_the_raster_and_the_screen_distinct() {
        use crate::gui::content::ViewSize;
        for (width, height, dpr) in [(360, 640, 1.0), (900, 1600, 2.5), (1080, 2115, 2.75), (720, 1280, 3.0)] {
            let device = ViewSize::new(width, height, dpr).with_screen(width, height + 40);
            let wide = device.with_wide_viewport();
            assert_eq!(wide.viewport.width, 980.0);
            assert_eq!(wide.device_scale, dpr);
            assert_eq!(wide.screen_css(), device.screen_css());
            assert_eq!((wide.width, wide.height), (width, height));
            assert!((wide.scale * 980.0 - width as f32).abs() < 0.001);
            assert!((wide.viewport.height * wide.scale - height as f32).abs() < 0.001);
            assert!((wide.viewport_meta.unwrap() * dpr - wide.scale).abs() < 1e-5);
            assert_eq!(wide.with_wide_viewport(), wide);
            assert_eq!(wide.with_viewport_meta(1.0), device.with_viewport_meta(1.0));
            assert_eq!(wide.with_viewport_meta(2.0).with_wide_viewport(), wide);
        }
        let large = ViewSize::new(2400, 1520, 2.0);
        assert_eq!(large.with_wide_viewport(), large.with_viewport_meta(1.0));
        let tiny = ViewSize::new(1, 1, 2.0).with_wide_viewport();
        assert!(tiny.scale >= 0.01 && tiny.viewport.height.is_finite());
    }

    #[test]
    fn a_phone_fits_the_whole_layout_and_uses_it_for_input() {
        let mut s = open_at(r#"<style>body{margin:0}#bar{position:fixed;inset:0 0 auto;height:49px;background:#00f}
            @media (max-width:600px){#bar{background:#f00}}</style>
            <div id=bar></div><script>
            window.size=()=>[innerWidth,Math.round(visualViewport.width),Math.round(visualViewport.scale*980),
                screen.width,devicePixelRatio,matchMedia('(width:980px)').matches].join();
            window.first=size();
            </script>"#, 360, 800);
        assert_eq!(ask(&mut s, "first"), "980,980,360,360,1,true");
        assert_eq!(ask(&mut s, "size()"), "980,980,360,360,1,true");
        assert!(s.app.tab().unwrap().state.wide_viewport);
        assert_eq!(s.app.visual(), Default::default());
        let area = s.app.chrome().page_area();
        let point = PhysicalPosition::new((area.x + 342.0) as f64, (area.y + 9.0) as f64);
        let (x, y) = s.app.to_css(point).unwrap();
        near(x, 931.0);
        near(y, 24.5);
        let rect = s.app.doc_to_screen(rabbithole_engine::gfx::Rect::new(x, y, 49.0, 49.0));
        near(rect.x, point.x as f32);
        near(rect.y, point.y as f32);
        near(rect.w, 18.0);
        assert!(shows(&mut s, 345.0, 14.0, 0x0000ff), "the far edge of the fixed bar");
        assert_ne!(pixel(&mut s, 345.0, 22.0), 0x0000ff);
        s.pinch("420 300 2").unwrap();
        assert_eq!(ask(&mut s, "size()"), "980,490,720,360,1,true");
        s.pinch("420 300 0.1").unwrap();
        assert_eq!(ask(&mut s, "size()"), "980,980,360,360,1,true");
        s.finish();
    }

    #[test]
    fn a_reduced_page_does_not_pass_its_fit_to_reader_text_images_or_home() {
        let prose = "A page with enough words to read, sentences, and a little punctuation. ".repeat(12);
        let mut s = open_at(&format!("<article><h1>Story</h1><p>{prose}</p><p>{prose}</p></article>"), 360, 800);
        let source = s.app.tab().unwrap().current_url.clone().unwrap();
        let device = |s: &mut Session| {
            s.command("wait-load").unwrap();
            assert!(!s.app.tab().unwrap().state.wide_viewport);
            assert_eq!(s.app.css_viewport().width, 360.0);
            assert_eq!(s.app.visual(), Default::default());
            assert_eq!(ask(s, "[innerWidth,visualViewport.width,visualViewport.scale,screen.width].join()"), "360,360,1,360");
        };
        s.pinch("490 240 2").unwrap();
        let idx = s.app.active;
        let document = s.app.tab().unwrap().document;
        s.app.open_reader(idx);
        assert!(s.pump_until(Duration::from_secs(10), |s| s.app.tab().unwrap().document != document));
        device(&mut s);
        assert_eq!(s.app.tab().unwrap().current_url.as_ref().unwrap().path, "reader");
        assert_eq!(ask(&mut s, "document.body.textContent.includes('enough words')"), "true");
        s.command("back").unwrap();
        s.command("wait-load").unwrap();
        assert_eq!(ask(&mut s, "innerWidth+' '+Math.round(visualViewport.scale*980)"), "980 720");

        for path in ["plain.txt", "single.svg"] {
            s.command(&format!("open {source}{path}")).unwrap();
            device(&mut s);
            assert_eq!(s.app.tab().unwrap().current_url.as_ref().unwrap().path, format!("/{path}"));
            s.command("back").unwrap();
            s.command("wait-load").unwrap();
            assert_eq!(ask(&mut s, "innerWidth"), "980");
        }
        s.command("open about:home").unwrap();
        device(&mut s);
        assert_eq!(s.app.tab().unwrap().current_url.as_ref().unwrap().path, "home");
        s.finish();
    }

    #[test]
    fn adding_and_removing_a_viewport_refits_the_same_document() {
        let mut s = open_at("<p>page", 360, 800);
        let set = |s: &mut Session, js: &str, width: f32, scale: f32| {
            let first = ask(s, &format!("{js};innerWidth"));
            assert_eq!(first, width.to_string());
            assert!(s.pump_until(Duration::from_secs(5), |s| s.app.css_viewport().width == width));
            assert!((s.app.page_scale() - scale).abs() < 1e-5);
            s.pump(Duration::from_millis(150));
            assert_eq!(ask(s, "innerWidth"), first);
        };
        ask(&mut s, "window.sizes=[];addEventListener('resize',()=>sizes.push(innerWidth))");
        set(&mut s, "window.m=document.createElement('meta');m.name='viewport';document.head.appendChild(m)", 360.0, 1.0);
        set(&mut s, "m.content='initial-scale=2'", 180.0, 2.0);
        set(&mut s, "m.content='width=600'", 360.0, 1.0);
        set(&mut s, "m.remove()", 980.0, 360.0 / 980.0);
        assert_eq!(ask(&mut s, "sizes.join()"), "360,180,360,980");
        s.finish();
    }

    #[test]
    fn double_tap_can_read_a_column_without_horizontal_overflow() {
        let mut s = open_at("<style>body{margin:0;height:3000px}#column{width:440px;margin:auto;height:1500px}</style>
            <div id=column>text</div>", 360, 800);
        assert!(s.app.tab().unwrap().content_size().0 <= 980.1);
        assert!(s.app.double_tap_zooms());
        s.double_tap("490 160").unwrap();
        let zoom = s.app.visual().scale;
        assert!(zoom > 2.0 && zoom < 2.3, "{zoom}");
        s.double_tap("490 160").unwrap();
        assert_eq!(s.app.visual(), Default::default());
        assert_eq!(ask(&mut s, "Math.round(visualViewport.scale*980)"), "360");
        s.finish();
    }

    #[test]
    fn a_fitted_phone_page_keeps_user_zoom_across_turns_reload_and_history() {
        let mut s = open_at("<style>body{margin:0}main{height:6000px}</style><main>page</main>", 360, 800);
        let turn = |s: &mut Session, w, h| {
            s.app.windowless_size = winit::dpi::PhysicalSize::new(w, h);
            s.app.sync_view(0);
            s.pump(Duration::from_millis(500));
        };
        turn(&mut s, 640, 480);
        assert_eq!(ask(&mut s, "[innerWidth,Math.round(visualViewport.scale*980)].join()"), "980,640");
        assert_eq!(s.app.visual(), Default::default());
        turn(&mut s, 360, 800);
        s.pinch("490 220 3").unwrap();
        s.pan("0 2400").unwrap();
        let position = |s: &mut Session| {
            let at = ask(s, "[innerWidth,visualViewport.scale,visualViewport.offsetLeft+visualViewport.width/2,visualViewport.pageTop].join(' ')");
            let values: Vec<f32> = at.split_whitespace().map(|n| n.parse().unwrap()).collect();
            assert_eq!(values[0], 980.0);
            assert!((values[1] - s.app.visual().scale * s.app.page_scale()).abs() < 1e-4);
            (values[1], values[2], values[3])
        };
        let left = position(&mut s);
        assert!(left.0 > 1.0 && left.2 > 500.0);
        let same = |s: &mut Session| {
            let at = position(s);
            assert!((left.0 - at.0).abs() < 1e-4 && (left.1 - at.1).abs() < 1.0 && (left.2 - at.2).abs() < 2.0, "{left:?} -> {at:?}");
        };
        turn(&mut s, 640, 480);
        same(&mut s);
        s.command("reload").unwrap();
        s.command("wait-load").unwrap();
        same(&mut s);
        ask(&mut s, "location.href='/phone'");
        s.pump(Duration::from_millis(300));
        s.command("wait-load").unwrap();
        assert_eq!(ask(&mut s, "innerWidth+' '+visualViewport.scale"), "640 1");
        assert!(!s.app.double_tap_zooms());
        turn(&mut s, 360, 800);
        s.command("back").unwrap();
        s.command("wait-load").unwrap();
        same(&mut s);
        s.finish();
    }

    /// Chrome 159: the scale stays, and what was at the middle of the top edge.
    #[test]
    fn turning_the_phone_keeps_the_zoom() {
        // The block moves up and gets narrower in a narrower window.
        let mut s = open("<meta name=viewport content='width=device-width'><style>body{margin:0;height:5000px}#a{height:50vw}#b{margin:0 25%;height:2000px}</style><div id=a></div><div id=b></div>");
        s.pinch("500 600 2.5").unwrap();
        s.pan("100 1500").unwrap();
        let scale = s.app.visual().scale;
        // Where in the block the middle of the top edge of the screen is.
        let place = |s: &mut Session| -> Vec<f32> {
            let at = ask(s, "(r=>[(visualViewport.offsetLeft+visualViewport.width/2-r.x)/r.width,visualViewport.offsetTop-r.y,visualViewport.scale,scrollY].join(' '))(b.getBoundingClientRect())");
            let at: Vec<f32> = at.split(' ').map(|v| v.parse().unwrap()).collect();
            near(at[2], scale);
            near(at[3], s.app.tab().unwrap().scroll.1);
            assert_eq!(s.app.visual().scale, scale);
            at
        };
        let turn = |s: &mut Session, w: u32, h: u32| {
            s.app.windowless_size = winit::dpi::PhysicalSize::new(w, h);
            s.app.sync_view(0);
            s.pump(Duration::from_millis(400));
        };
        let before = place(&mut s);
        assert!(before[0] > 0.0 && before[0] < 1.0 && before[1] > 50.0, "{before:?}");
        for (w, h) in [(800, 1200), (1200, 800)] {
            turn(&mut s, w, h);
            assert_eq!(s.app.css_viewport().width, w as f32);
            let now = place(&mut s);
            assert!((now[0] - before[0]).abs() < 0.01 && (now[1] - before[1]).abs() < 1.5, "{now:?}, not {before:?}");
        }
        s.finish();
    }

    #[test]
    fn a_window_that_heeds_no_viewport_meta_is_not_zoomed_by_a_page() {
        let mut s = open("<p>text");
        let state = crate::gui::content::PageState { zoom_max: 10.0, zoom_min: 3.0, zoom_initial: 3.0, zoom_layout: 2.0, ..s.app.tab().unwrap().state };
        let say = |s: &mut Session| {
            let (id, epoch) = s.app.tab().map(|t| (t.id, t.content.as_ref().unwrap().epoch)).unwrap();
            s.app.on_content(None, id, epoch, FromContent::State(state));
            (s.app.visual().scale, s.app.tab().unwrap().layout_zoom())
        };
        s.app.viewport_meta = false;
        assert_eq!(say(&mut s), (1.0, 1.0));
        s.app.viewport_meta = true;
        assert_eq!(say(&mut s), (3.0, 2.0));
        s.finish();
    }

    #[test]
    fn a_page_laid_out_narrow_stays_within_the_scales_of_a_frame() {
        use crate::gui::content::{layout_zoom_at, ViewSize};
        for scale in [1.0, 3.0, 15.0, 64.0] {
            let view = ViewSize::new(1200, 800, scale).with_viewport_meta(10.0);
            assert_eq!(view.scale, scale * layout_zoom_at(10.0, scale));
            assert_eq!(view.scale, (scale * 10.0).min(64.0));
            assert_eq!(view.viewport_meta, Some(view.scale / scale));
        }
    }
}
