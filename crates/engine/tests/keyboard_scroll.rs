//! Keyboard scrolling: the scroll target (focused or last pressed
//! element), its scroll-container chain with `overscroll-behavior`, the
//! viewport, canceled keys, editable controls and smooth scrolling.

use rabbithole_engine::dom::NodeId;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Modifiers, Page, Viewport};

const PAGE: &str = r#"<!doctype html><html><head><style>
body { margin: 0 }
.outer { height: 400px; width: 1000px }
.content { height: 600px; width: 1200px }
#root { overflow: scroll; height: 600px; width: 800px }
#container { overflow: scroll }
#clip { overflow: clip }
#spacer { height: 3000px }
</style></head><body>
<div id=root>
  <div id=clip class=outer><div class=content></div></div>
  <div id=container class=outer><div class=content></div></div>
</div>
<input id=field value=text>
<div id=spacer></div>
</body></html>"#;

fn load(scripting: bool, html: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = scripting;
    e.loader.load_scripts = scripting;
    e.loader.load_images = false;
    let page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    (e, page)
}

fn id(page: &Page, id: &str) -> NodeId {
    page.doc.element_by_id(id).unwrap_or_else(|| panic!("no #{id}"))
}

fn offset(e: &Engine, page: &Page, node: &str) -> (f32, f32) {
    e.element_scroll(page, id(page, node)).unwrap().0
}

/// The largest vertical scroll offset of `node`.
fn max_y(e: &Engine, page: &Page, node: &str) -> f32 {
    let n = id(page, node);
    let size = e.element_scroll(page, n).unwrap().1;
    size.1 - page.layout.box_of(&page.doc, n).unwrap().padding_rect().h
}

fn press(e: &Engine, page: &mut Page, key: &str, times: usize) {
    for _ in 0..times {
        e.key_input(page, key, key, true, Modifiers::default());
        e.key_input(page, key, key, false, Modifiers::default());
    }
}

fn set(e: &Engine, page: &mut Page, node: &str, at: (f32, f32)) {
    let n = id(page, node);
    e.set_element_scroll(page, n, at.0, at.1);
}

#[test]
fn keys_scroll_the_pressed_container_and_chain_by_overscroll_behavior() {
    let (e, mut page) = load(false, PAGE);
    set(&e, &mut page, "root", (100.0, 100.0));
    // Press inside #container (at 0,0 of its own scroll range).
    e.pointer_down(&mut page, 200.0, 400.0, 0, Modifiers::default());
    e.pointer_up(&mut page, 200.0, 400.0, 0, Modifiers::default());
    // Up: #container cannot move up, so #root does.
    press(&e, &mut page, "ArrowUp", 1);
    assert_eq!(offset(&e, &page, "root"), (100.0, 60.0));
    assert_eq!(offset(&e, &page, "container"), (0.0, 0.0));
    // Down: #container itself scrolls.
    press(&e, &mut page, "ArrowDown", 2);
    assert_eq!(offset(&e, &page, "container"), (0.0, 80.0));
    // overscroll-behavior-y: none on #container stops the chain.
    let c = id(&page, "container");
    page.doc.set_attr(c, "style", Some("overscroll-behavior-y: none"));
    e.restyle(&mut page);
    set(&e, &mut page, "container", (0.0, 0.0));
    press(&e, &mut page, "ArrowUp", 3);
    assert_eq!(offset(&e, &page, "root"), (100.0, 60.0));
    // ...but not on the other axis.
    press(&e, &mut page, "ArrowLeft", 10);
    assert_eq!(offset(&e, &page, "root"), (0.0, 60.0));
    // `contain` stops it too; Home / End go to the edges.
    page.doc.set_attr(c, "style", Some("overscroll-behavior: contain"));
    e.restyle(&mut page);
    press(&e, &mut page, "End", 1);
    assert_eq!(offset(&e, &page, "container").1, max_y(&e, &page, "container"));
    press(&e, &mut page, "End", 1);
    assert_eq!(offset(&e, &page, "root").1, 60.0);
    assert_eq!(page.page_scroll, (0.0, 0.0));
}

#[test]
fn keys_scroll_the_viewport_without_a_target_and_spare_controls() {
    let (e, mut page) = load(false, PAGE);
    // Nothing pressed or focused: the viewport.
    press(&e, &mut page, "ArrowDown", 1);
    assert_eq!(page.page_scroll, (0.0, 40.0));
    press(&e, &mut page, "PageDown", 1);
    assert_eq!(page.page_scroll, (0.0, 40.0 + 560.0));
    press(&e, &mut page, " ", 1);
    assert_eq!(page.page_scroll.1, 40.0 + 2.0 * 560.0);
    e.key_input(&mut page, " ", "Space", true, Modifiers { shift: true, ..Default::default() });
    assert_eq!(page.page_scroll.1, 40.0 + 560.0);
    press(&e, &mut page, "End", 1);
    let max = page.content_height() - 600.0;
    assert_eq!(page.page_scroll.1, max);
    press(&e, &mut page, "Home", 1);
    assert_eq!(page.page_scroll.1, 0.0);
    // Pressing in an element that does not scroll (overflow: clip) also
    // reaches the viewport... after #root, which scrolls.
    e.pointer_down(&mut page, 100.0, 100.0, 0, Modifiers::default());
    press(&e, &mut page, "ArrowDown", 1);
    assert_eq!(offset(&e, &page, "root").1, 40.0);
    assert_eq!(page.page_scroll.1, 0.0);
    // A focused text field keeps its keys (and shows: the caret does not
    // scroll the page either).
    let f = id(&page, "field");
    e.set_page_scroll(&mut page, 0.0, 30.0);
    e.focus_element(&mut page, Some(f));
    press(&e, &mut page, "ArrowDown", 1);
    press(&e, &mut page, "End", 1);
    assert_eq!(offset(&e, &page, "root").1, 40.0);
    assert_eq!(page.page_scroll.1, 30.0);
}

#[test]
fn canceled_keydown_does_not_scroll_and_smooth_scrolls_animate() {
    let html = PAGE.replace("<div id=spacer></div>", "<div id=spacer></div><script>addEventListener('keydown', e => { if (e.key == 'PageDown') e.preventDefault(); });</script>")
        .replace("#root { overflow: scroll;", "#root { scroll-behavior: smooth; overflow: scroll;");
    let (e, mut page) = load(true, &html);
    press(&e, &mut page, "PageDown", 1);
    assert_eq!(page.page_scroll, (0.0, 0.0));
    press(&e, &mut page, "ArrowDown", 1);
    assert_eq!(page.page_scroll, (0.0, 40.0));
    // #root scrolls smoothly: it gets there over a few frames.
    e.pointer_down(&mut page, 100.0, 100.0 - 40.0, 0, Modifiers::default());
    press(&e, &mut page, "End", 1);
    let first = offset(&e, &page, "root").1;
    let end = max_y(&e, &page, "root");
    assert!(first < end, "{first}");
    let reached_end = |page: &Page| (offset(&e, page, "root").1 - end).abs() < 0.001;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !reached_end(&page) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(16));
        e.tick(&mut page);
    }
    assert!(reached_end(&page), "expected {end}, got {}", offset(&e, &page, "root").1);
}

#[test]
fn a_container_clipping_the_key_axis_passes_the_scroll_on() {
    let html = r#"<!doctype html><html><head><style>
    body { margin: 0 }
    #parent { width: 200px; height: 200px; overflow: scroll }
    #parent > .content { width: 400px; height: 400px; display: flex }
    .scroller { width: 100px; height: 100px; flex-shrink: 0 }
    .content { width: 200px; height: 200px }
    #x { overflow-x: scroll; overflow-y: clip; overscroll-behavior-y: contain }
    </style></head><body>
    <div id=parent><div class=content><div id=x class=scroller><div class=content></div></div></div></div>
    </body></html>"#;
    let (e, mut page) = load(false, html);
    e.pointer_down(&mut page, 50.0, 50.0, 0, Modifiers::default());
    press(&e, &mut page, "ArrowDown", 1);
    assert_eq!(offset(&e, &page, "x"), (0.0, 0.0));
    assert_eq!(offset(&e, &page, "parent").1, 40.0);
    press(&e, &mut page, "ArrowRight", 1);
    assert_eq!(offset(&e, &page, "x").0, 40.0);
}

#[test]
fn signed_wheel_and_keyboard_steps_respect_hidden_axes_and_nested_limits() {
    let html = r#"<!doctype html><style>
          body { margin:0 }
          #parent { width:220px; height:180px; overflow:auto }
          #rail { writing-mode:vertical-rl; width:160px; height:100px; overflow-x:auto; overflow-y:hidden }
        </style>
        <div id=parent><div style="width:200px;height:520px">
          <div id=rail><div style="width:330px;height:310px"></div></div>
        </div></div>"#;
    for scale in [1.0, 1.5, 2.0] {
        let (mut e, mut page) = load(false, html);
        e.device_pixel_ratio = scale;
        set(&e, &mut page, "rail", (-10., 24.));
        assert!(e.scroll_at(&mut page, 20., 20., -26.25, 30.));
        let rail = offset(&e, &page, "rail");
        assert!((rail.0 + 36.25).abs() <= 0.51 / scale, "scale={scale}: {rail:?}");
        assert_eq!(rail.1, 24.);
        assert_eq!(offset(&e, &page, "parent"), (0., 0.));
        assert!(e.scroll_at(&mut page, 20., 20., 0., 40.));
        assert_eq!(offset(&e, &page, "parent"), (0., 40.));
        assert_eq!(offset(&e, &page, "rail"), rail);
        assert!(e.scroll_at(&mut page, 20., 20., -1000., 0.));
        assert_eq!(offset(&e, &page, "rail"), (-170., 24.));
        assert!(!e.scroll_at(&mut page, 20., 20., -10., 0.));
        e.pointer_down(&mut page, 20., 20., 0, Modifiers::default());
        press(&e, &mut page, "ArrowRight", 1);
        assert_eq!(offset(&e, &page, "rail"), (-130., 24.));
        press(&e, &mut page, "ArrowDown", 1);
        assert_eq!(offset(&e, &page, "parent"), (0., 80.));
        assert_eq!(offset(&e, &page, "rail"), (-130., 24.));
    }
}

#[test]
fn input_routes_match_wheel_hit_testing_across_writing_mode_wrappers() {
    let (_, page) = load(false, r#"<!doctype html><body style="margin:0">
        <div style="height:60px"></div>
        <div id=rail style="writing-mode:vertical-rl;overflow-x:auto;overflow-y:hidden;width:210px;height:80px">
          <div style="width:450px;height:300px"></div>
        </div>
        <div style="overflow:hidden;width:10px;height:10px"><div style="width:70px;height:70px"></div></div>
        <div style="position:fixed;left:300px;top:10px;width:200px;height:80px">
          <div id=panel style="overflow-y:auto;overflow-x:hidden;width:130px;height:50px">
            <div style="width:50px;height:160px"></div>
          </div>
        </div>"#);
    let mut routes = vec![];
    page.layout.root.visit_user_scroll_containers(|info, fixed, _| {
        routes.push((info, fixed));
        true
    });
    let route = |at, axes| page.layout.scroll_container_under_axes(&page.doc, at, at, axes);
    let rail = route((180., 100.), (true, false)).unwrap();
    let panel = route((310., 45.), (false, true)).unwrap();
    assert_eq!(rail.user_axes, (true, false));
    assert_eq!(panel.user_axes, (false, true));
    assert_eq!(routes, [(rail, false), (panel, true)]);
    assert!(route((180., 100.), (false, true)).is_none());
    assert!(route((40., 160.), (true, true)).is_none());
    let mut seen = 0;
    page.layout.root.visit_user_scroll_containers(|_, _, _| { seen += 1; false });
    assert_eq!(seen, 1);
}

#[test]
fn a_visible_axis_paired_with_scrolling_or_hidden_computes_to_auto_for_input() {
    for mode in ["horizontal-tb", "vertical-lr"] {
        for (pair, axes) in [
            ("visible hidden", (true, false)),
            ("hidden visible", (false, true)),
            ("visible auto", (true, true)),
            ("scroll visible", (true, true)),
            ("visible clip", (false, false)),
            ("clip visible", (false, false)),
        ] {
            let (e, mut page) = load(false, &format!(r#"<!doctype html>
                <style>body{{margin:0}}</style>
                <div id=p style="width:100px;height:80px;overflow:{pair};writing-mode:{mode}">
                  <div style="width:300px;height:270px"></div>
                </div>"#));
            let hit = page.layout.scroll_container_under_axes(&page.doc, (20.,20.), (20.,20.), (true,true));
            assert_eq!(hit.map_or((false,false), |s| s.user_axes), axes, "{mode}/{pair}");
            let mut routes = vec![];
            page.layout.root.visit_user_scroll_containers(|info, _, _| {
                routes.push(info);
                true
            });
            assert_eq!(routes.as_slice(), hit.as_slice(), "{mode}/{pair}");
            e.scroll_at(&mut page, 20., 20., 10., 10.);
            e.pointer_down(&mut page, 20., 20., 0, Modifiers::default());
            press(&e, &mut page, "ArrowRight", 1);
            press(&e, &mut page, "ArrowDown", 1);
            let want = |allowed| if allowed { 50. } else { 0. };
            assert_eq!(offset(&e, &page, "p"), (want(axes.0),want(axes.1)), "{mode}/{pair}");
        }
    }
}

#[test]
fn scrolled_distinguishes_relative_keys_and_wheel_from_home_and_end() {
    let (e, mut page) = load(false, r#"<!doctype html>
        <style>
          body {margin:0}
          #p {width:160px;height:120px;overflow:auto;container-type:scroll-state}
          #a {height:700px;--last:unknown}
          @container scroll-state(scrolled:none) { #a {--last:none} }
          @container scroll-state(scrolled:top) { #a {--last:top} }
          @container scroll-state(scrolled:bottom) { #a {--last:bottom} }
        </style>
        <div id=p><div id=a></div></div>"#);
    let check = |page: &mut Page, expected: &str| {
        let value=e.eval_in_page(page, "getComputedStyle(document.getElementById('a')).getPropertyValue('--last').trim()");
        assert_eq!(value.trim_matches(|c| c=='\'' || c=='"'), expected);
    };
    e.pointer_down(&mut page, 20., 20., 0, Modifiers::default());
    press(&e, &mut page, "End", 1);
    check(&mut page, "none");
    assert_eq!(offset(&e, &page, "p"), (0., 580.));
    press(&e, &mut page, "ArrowUp", 1);
    check(&mut page, "top");
    press(&e, &mut page, "End", 1);
    check(&mut page, "top");
    press(&e, &mut page, "Home", 1);
    check(&mut page, "top");
    press(&e, &mut page, "PageDown", 1);
    check(&mut page, "bottom");
    assert!(e.scroll_at(&mut page, 20., 20., 0., -40.));
    check(&mut page, "top");
    assert!(e.scroll_at(&mut page, 20., 20., 0., 40.));
    check(&mut page, "bottom");
}

#[test]
fn scrolled_tracks_viewport_keys_without_assigning_motion_to_the_embedder() {
    let (e, mut page) = load(false, r#"<!doctype html>
        <style>
          html {container-type:scroll-state}
          body {margin:0;height:3000px}
          div {--last:none}
          @container scroll-state(scrolled:top) { div {--last:top} }
          @container scroll-state(scrolled:bottom) { div {--last:bottom} }
        </style>
        <div id=a></div>"#);
    let check = |page: &mut Page, expected: &str| {
        let value=e.eval_in_page(page, "getComputedStyle(document.getElementById('a')).getPropertyValue('--last').trim()");
        assert_eq!(value.trim_matches(|c| c=='\'' || c=='"'), expected);
    };
    e.set_page_scroll(&mut page, 0., 40.);
    check(&mut page, "none");
    press(&e, &mut page, " ", 1);
    check(&mut page, "bottom");
    press(&e, &mut page, "Home", 1);
    check(&mut page, "bottom");
    press(&e, &mut page, "ArrowUp", 1);
    check(&mut page, "bottom");
    e.set_page_scroll(&mut page, 0., 100.);
    press(&e, &mut page, "ArrowUp", 1);
    check(&mut page, "top");
    press(&e, &mut page, "End", 1);
    check(&mut page, "top");
}

#[test]
fn a_scrollable_region_can_receive_focus_and_page_up_without_tabindex() {
    let (e, mut page) = load(true, r#"<!doctype html>
        <style>
          #p {width:160px;height:120px;overflow-y:scroll;container-type:scroll-state}
          #a {height:600px;--top:no}
          @container scroll-state(scrolled:top) { #a {--top:yes} }
        </style>
        <div id=p><div id=a></div></div>"#);
    let status = |page: &mut Page| {
        let value=e.eval_in_page(page, "[document.activeElement.id,document.getElementById('p').scrollTop,getComputedStyle(document.getElementById('a')).getPropertyValue('--top').trim()].join()");
        value.trim_matches(|c| c=='\'' || c=='"').to_string()
    };
    e.eval_in_page(&mut page, "const p=document.getElementById('p');p.scrollTop=100;p.focus()");
    assert_eq!(status(&mut page), "p,100,no");
    press(&e, &mut page, "PageUp", 2);
    assert_eq!(status(&mut page), "p,0,yes");
}

#[test]
fn implicit_scroll_focus_requires_real_overflow_on_an_input_axis() {
    let (e, mut page) = load(true, r#"<!doctype html>
        <style>
          #p {width:120px;height:120px}
          #a {width:30px;height:330px}
        </style>
        <button id=base>base</button><div id=p><div id=a><a href='#x'>link</a></div></div>"#);
    let result=e.eval_in_page(&mut page, r#"(() => {
        const p=document.getElementById('p'), a=document.getElementById('a'), base=document.getElementById('base');
        const take=()=>{
            base.focus();
            p.focus({preventScroll:true});
            return +(document.activeElement===p);
        };
        const results=[];
        for (const axis of ['visible','clip','hidden','auto','scroll']) {
            p.style.overflow=axis;
            results.push(take());
        }
        p.style.overflow='clip auto';
        results.push(take());
        a.style.height='30px';
        results.push(take());
        a.style.width='330px';
        results.push(take());
        p.style.overflow='auto hidden';
        results.push(take());
        p.style.visibility='hidden';
        results.push(take());
        p.style.visibility='visible';
        p.inert=true;
        results.push(take());
        p.inert=false;
        p.style.overflow='hidden';
        p.tabIndex=-1;
        results.push(take());
        return results.join('');
    })()"#);
    assert_eq!(result.trim_matches(|c| c=='\'' || c=='"'), "000111001001");
}

const EVENT_PORTS: &str = r#"<!doctype html>
    <style>body{margin:0;height:2000px}section{width:120px;height:80px;overflow:auto}div{height:500px}</style>
    <main id=parentBox>
      <section id=a><div></div></section>
      <section id=b><div></div></section>
    </main>
    <script>
      var log = [];
      for (const name of ['scroll','scrollend']) {
        parentBox.addEventListener(name, e => log.push('c'+e.target.id), true);
        parentBox.addEventListener(name, () => log.push('unexpected bubble'));
        for (const port of [a,b]) port.addEventListener(name, e => {
          if (e.currentTarget !== port || e.target !== port || e.bubbles || e.cancelable || !e.isTrusted)
            log.push('unexpected flags');
          log.push(port.id + ':' + name);
        });
        document.addEventListener(name, e => log.push(e.target === document && e.bubbles ? 'd:'+name : 'wrong target'));
      }
    </script>"#;

#[test]
fn element_scroll_events_coalesce_and_preserve_order_with_the_document() {
    let (e, mut page) = load(true, EVENT_PORTS);
    assert_eq!(e.eval_in_page(&mut page, "b.scrollTop=20; scrollTo(0,40); a.scrollTo(0,60); b.scrollBy(0,5); [log.length,b.scrollTop].join()"), "'0,25'");
    assert!(page.next_script_due().is_some());
    e.tick(&mut page);
    assert_eq!(e.eval_in_page(&mut page, "log.join()"), "'cb,b:scroll,d:scroll,ca,a:scroll,cb,b:scrollend,d:scrollend,ca,a:scrollend'");
    e.eval_in_page(&mut page, "log=[]; b.scrollTop=25; a.scrollBy(0,0); scrollTo(0,40)");
    e.tick(&mut page);
    assert_eq!(e.eval_in_page(&mut page, "log.length"), "0");
}

#[test]
fn element_scroll_events_from_a_listener_wait_for_the_next_turn() {
    let (e, mut page) = load(true, EVENT_PORTS);
    e.eval_in_page(&mut page, "a.onscroll=()=>{ if (a.scrollTop===50) a.scrollTop=80; }; a.scrollTop=50");
    e.tick(&mut page);
    assert_eq!(e.eval_in_page(&mut page, "[a.scrollTop,log.join()].join('/')"), "'80/ca,a:scroll,ca,a:scrollend'");
    assert!(page.next_script_due().is_some());
    e.tick(&mut page);
    assert_eq!(e.eval_in_page(&mut page, "log.join()"), "'ca,a:scroll,ca,a:scrollend,ca,a:scroll,ca,a:scrollend'");
    e.tick(&mut page);
    assert_eq!(e.eval_in_page(&mut page, "log.length"), "8");
}

#[test]
fn element_scroll_events_from_input_cover_an_already_queued_position() {
    for key in [false, true] {
        let (e, mut page) = load(true, EVENT_PORTS);
        e.pointer_down(&mut page, 40., 20., 0, Modifiers::default());
        e.pointer_up(&mut page, 40., 20., 0, Modifiers::default());
        e.eval_in_page(&mut page, "a.scrollTop=10");
        if key {
            press(&e, &mut page, "ArrowDown", 1);
        } else {
            // The GUI routes wheel/touch movement and then notifies the element.
            let target = id(&page, "a");
            assert!(e.scroll_at_view(&mut page, (40., 20.), (40., 20.), 0., 40.));
            e.dispatch_event(&mut page, target, "scroll", rabbithole_engine::script::EventInit::simple(false, false));
        }
        assert_eq!(offset(&e, &page, "a").1, 50.);
        e.tick(&mut page);
        let expected = if key { "'ca,a:scroll,ca,a:scrollend'" } else { "'ca,a:scroll'" };
        assert_eq!(e.eval_in_page(&mut page, "log.join()"), expected, "keyboard={key}");
    }
}

#[test]
fn element_scroll_events_created_during_dispatch_are_a_new_batch() {
    let (mut e, mut page) = load(true, EVENT_PORTS);
    e.eval_in_page(&mut page, "a.onscroll=()=>{b.scrollTop=80}; a.scrollTop=50; b.scrollTop=40; requestAnimationFrame(()=>log.push('frame'))");
    // Make the first animation frame due even on a fast initial load.
    e.start -= std::time::Duration::from_millis(32);
    e.tick(&mut page);
    assert_eq!(e.eval_in_page(&mut page, "[b.scrollTop, log.join()].join('/')"), "'80/ca,a:scroll,cb,b:scroll,ca,a:scrollend,cb,b:scrollend,frame'");
    e.tick(&mut page);
    assert_eq!(e.eval_in_page(&mut page, "log.slice(9).join()"), "'cb,b:scroll,cb,b:scrollend'");
}

#[test]
fn element_scroll_events_reach_a_detached_scroller_but_not_its_former_ancestors() {
    let (e, mut page) = load(true, EVENT_PORTS);
    e.eval_in_page(&mut page, "a.scrollTop=10; a.remove()");
    e.tick(&mut page);
    assert_eq!(e.eval_in_page(&mut page, "log.join()"), "'a:scroll,a:scrollend'");
}

#[test]
fn layout_clamping_keeps_the_new_offset_and_queues_one_event_pair() {
    for overflow in ["auto", "hidden"] {
        let (e, mut page) = load(true, EVENT_PORTS);
        e.eval_in_page(&mut page, &format!("a.style.overflow='{overflow}'; a.scrollTop=100; b.scrollTop=120"));
        e.tick(&mut page);
        // Changing both before a single layout makes them move in
        // layout order, independent of the order of the mutations.
        let now = e.eval_in_page(&mut page, r#"
          log=[]; b.firstChild.style.height='80px'; a.firstChild.style.height='140px';
          [a.scrollTop,b.scrollTop,log.length].join()
        "#);
        assert_eq!(now, "'60,0,0'");
        e.tick(&mut page);
        assert_eq!(e.eval_in_page(&mut page, "log.join()"), "'ca,a:scroll,cb,b:scroll,ca,a:scrollend,cb,b:scrollend'");
        e.eval_in_page(&mut page, "log=[]; a.firstChild.style.height=b.firstChild.style.height='500px'");
        e.tick(&mut page);
        assert_eq!(e.eval_in_page(&mut page, "[a.scrollTop,b.scrollTop,log.length].join()"), "'60,0,0'");
    }
}

#[test]
fn only_a_real_layout_clamp_changes_the_requested_offset() {
    for (change, expected, events) in [
        ("a.style.display='none'", 100, 0),
        ("a.style.overflow='visible'", 100, 0),
        ("a.style.overflow='clip'", 100, 0),
        ("a.firstChild.style.height='80px';a.firstChild.style.height='500px'", 100, 0),
        ("a.firstChild.style.height='80px';a.scrollTop;a.firstChild.style.height='500px'", 0, 4),
    ] {
        let (e, mut page) = load(true, EVENT_PORTS);
        e.eval_in_page(&mut page, "a.scrollTop=100");
        e.tick(&mut page);
        e.eval_in_page(&mut page, &format!("log=[]; {change}"));
        e.tick(&mut page);
        e.eval_in_page(&mut page, "a.style.display='block';a.style.overflow='auto'");
        e.tick(&mut page);
        assert_eq!(e.eval_in_page(&mut page, "[a.scrollTop,log.length].join()"), format!("'{expected},{events}'"), "{change}");
    }
}

#[test]
fn layout_clamping_tracks_the_negative_inline_axis() {
    let (e, mut page) = load(true, EVENT_PORTS);
    e.eval_in_page(&mut page, "a.style.direction='rtl';a.firstChild.style.width='500px';a.scrollTo(-100,100)");
    e.tick(&mut page);
    e.eval_in_page(&mut page, "log=[];a.firstChild.style.width='150px'");
    e.tick(&mut page);
    assert_eq!(e.eval_in_page(&mut page, "[a.scrollLeft,a.scrollTop,log.join()].join('/')"), "'-30/100/ca,a:scroll,ca,a:scrollend'");
    e.eval_in_page(&mut page, "log=[];a.firstChild.style.width='500px'");
    e.tick(&mut page);
    assert_eq!(e.eval_in_page(&mut page, "[a.scrollLeft,a.scrollTop,log.length].join()"), "'-30,100,0'");
}

#[test]
fn snap_after_layout_notifies_on_a_forced_read_or_a_normal_update() {
    for read in [false, true] {
        let (e, mut page) = load(true, EVENT_PORTS);
        e.eval_in_page(&mut page, "a.style.display='none';a.style.scrollSnapType='y mandatory';a.firstChild.style='margin-top:40px;height:500px;scroll-snap-align:start'");
        e.tick(&mut page);
        e.eval_in_page(&mut page, "log=[];a.style.display='block'");
        if read {
            assert_eq!(e.eval_in_page(&mut page, "[a.scrollTop,log.length].join()"), "'40,0'");
        }
        e.tick(&mut page);
        assert_eq!(e.eval_in_page(&mut page, "[a.scrollTop,log.join()].join('/')"), "'40/ca,a:scroll,ca,a:scrollend'", "read={read}");
        e.eval_in_page(&mut page, "log=[];a.firstChild.style.marginTop='110px'");
        e.tick(&mut page);
        assert_eq!(e.eval_in_page(&mut page, "[a.scrollTop,log.join()].join('/')"), "'110/ca,a:scroll,ca,a:scrollend'");
        e.eval_in_page(&mut page, "log=[];a.firstChild.style.width='95px'");
        e.tick(&mut page);
        assert_eq!(e.eval_in_page(&mut page, "[a.scrollTop,log.length].join()"), "'110,0'");
    }
}

#[test]
fn skipped_contents_keep_the_saved_offset_until_they_are_shown_again() {
    let (e, mut page) = load(true, EVENT_PORTS);
    e.eval_in_page(&mut page, "a.scrollTop=100");
    e.tick(&mut page);
    e.eval_in_page(&mut page, "log=[];a.style.contentVisibility='hidden'");
    e.tick(&mut page);
    e.tick(&mut page);
    e.eval_in_page(&mut page, "a.style.contentVisibility='visible'");
    e.tick(&mut page);
    e.tick(&mut page);
    assert_eq!(e.eval_in_page(&mut page, "a.scrollTop"), "100");
}

#[test]
fn containers_no_input_reaches_are_not_routes() {
    let (_, page) = load(false, r#"<!doctype html>
        <style>body{margin:0} .c{overflow-y:auto;width:100px;height:50px} .c div{height:200px} .out{position:absolute;top:0;width:100px;height:60px}</style>
        <div class="c" id=seen><div></div></div>
        <div class="c" style="visibility:hidden"><div></div></div>
        <div class="c" style="visibility:hidden" id=inside><div style="visibility:visible"></div></div>
        <div class="c" style="pointer-events:none"><div></div></div>
        <div style="position:relative;overflow:hidden;width:100px;height:60px">
          <div class="out" style="left:100px"><div class="c"><div></div></div></div>
          <div class="out" style="left:70px" id=part><div class="c"><div></div></div></div>
        </div>"#);
    let mut seen = vec![];
    page.layout.root.visit_user_scroll_containers(|_, _, r| { seen.push((r.x, r.y, r.w, r.h)); true });
    assert_eq!(seen, [(0., 0., 100., 50.), (0., 100., 100., 50.), (70., 200., 30., 50.)]);
}
