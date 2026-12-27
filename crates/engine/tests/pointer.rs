//! Hit testing at viewport coordinates and the mouse event sequence /
//! default actions, through the same engine entry points the GUI uses
//! (`Page::node_at_viewport`, `Engine::pointer_move/down/up`, `click_at`).

use rabbithole_engine::net::Url;
use rabbithole_engine::{ClickAction, Engine, Modifiers, Page, Viewport};

const CSS_RESET: &str = "<style>html,body{margin:0;padding:0;font-size:16px;line-height:20px}</style>";

fn load(engine: &mut Engine, body: &str) -> Page {
    let html = format!("<!doctype html><html><head>{CSS_RESET}</head><body>{body}</body></html>");
    let url = Url::parse("https://example.test/dir/page.html").unwrap();
    engine.load_html(&html, url, Viewport { width: 800.0, height: 600.0 })
}

fn engine(scripting: bool) -> Engine {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = scripting;
    e.loader.load_scripts = scripting;
    e
}

fn id_at(page: &Page, x: f32, y: f32) -> Option<String> {
    let n = page.node_at_viewport(x, y)?;
    // Climb to the nearest element with an id.
    let mut cur = Some(n);
    while let Some(c) = cur {
        if let Some(id) = page.doc.attr(c, "id") {
            return Some(id.to_string());
        }
        cur = page.doc.parent(c);
    }
    None
}

fn eval(engine: &Engine, page: &mut Page, js: &str) -> String {
    engine.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

#[test]
fn secondary_contextmenu_is_trusted_and_keeps_popovers_open() {
    let mut engine = engine(true);
    let mut page = load(&mut engine, r#"
        <div id=target style="width:100px;height:80px">Right click</div>
        <div id=popover popover>Popover</div>
        <script>
        const target = document.getElementById('target');
        const popover = document.getElementById('popover');
        const events = [];
        let cancelDown = false, details;
        for (const type of ['pointerdown', 'mousedown', 'contextmenu', 'pointerup', 'mouseup', 'click']) {
            target.addEventListener(type, event => {
                events.push(event.type);
                if (type === 'pointerdown' && cancelDown) event.preventDefault();
                if (type === 'contextmenu') {
                    details = event.isTrusted && event instanceof PointerEvent && event.cancelable
                        && event.bubbles && event.composed && event.button === 2 && event.pointerType === 'mouse'
                        && event.clientX === 10 && event.clientY === 10;
                    if (!popover.matches(':popover-open')) popover.showPopover();
                    event.preventDefault();
                }
            });
        }
        </script>
    "#);
    let button = rabbithole_engine::pointer::BUTTON_SECONDARY;
    let down = engine.pointer_down(&mut page, 10.0, 10.0, button, Modifiers::default());
    assert!(!down.prevented && down.context_menu_prevented);
    assert_eq!(engine.pointer_up(&mut page, 10.0, 10.0, button, Modifiers::default()).action, ClickAction::None);
    assert_eq!(eval(&engine, &mut page, "[events.join(','), details, popover.matches(':popover-open')].join('|')"),
        "pointerdown,mousedown,contextmenu,pointerup,mouseup|true|true");

    eval(&engine, &mut page, "events.length = 0; cancelDown = true");
    let down = engine.pointer_down(&mut page, 10.0, 10.0, button, Modifiers::default());
    assert!(down.prevented && down.context_menu_prevented);
    assert_eq!(engine.pointer_up(&mut page, 10.0, 10.0, button, Modifiers::default()).action, ClickAction::None);
    assert_eq!(eval(&engine, &mut page, "[events.join(','), popover.matches(':popover-open')].join('|')"),
        "pointerdown,contextmenu,pointerup|true");
}

#[test]
fn z_index_wins_over_tree_order() {
    let mut e = engine(false);
    let page = load(
        &mut e,
        r#"<div id="hi" style="position:absolute;left:0;top:0;width:200px;height:200px;z-index:2"></div>
           <div id="lo" style="position:absolute;left:0;top:0;width:200px;height:200px;z-index:1"></div>"#,
    );
    assert_eq!(id_at(&page, 50.0, 50.0).as_deref(), Some("hi"));
}

#[test]
fn later_absolute_sibling_is_on_top() {
    let mut e = engine(false);
    let page = load(
        &mut e,
        r#"<div id="a" style="position:absolute;left:0;top:0;width:200px;height:200px"></div>
           <div id="b" style="position:absolute;left:100px;top:0;width:200px;height:200px"></div>"#,
    );
    assert_eq!(id_at(&page, 150.0, 50.0).as_deref(), Some("b"));
    assert_eq!(id_at(&page, 50.0, 50.0).as_deref(), Some("a"));
}

#[test]
fn positioned_element_covers_later_static_content() {
    // A relatively positioned menu overlapping following in-flow content
    // is painted (and clicked) on top of it.
    let mut e = engine(false);
    let page = load(
        &mut e,
        r#"<div id="menu" style="position:relative;height:40px;margin-bottom:-40px"><a id="link" href="/x" style="display:block;height:40px">menu</a></div>
           <div id="content" style="height:100px;background:#eee"></div>"#,
    );
    assert_eq!(id_at(&page, 20.0, 10.0).as_deref(), Some("link"));
}

#[test]
fn float_is_above_later_block_backgrounds() {
    // A floated toolbar of links followed by an in-flow block that spans
    // the same line: the block's background paints below the float
    // (CSS 2.1 Appendix E), so the links stay clickable.
    let mut e = engine(false);
    let page = load(
        &mut e,
        r#"<div><div style="float:left;width:200px;height:30px"><a id="comments" href="/c" style="display:inline-block;width:150px;height:30px">7 comments</a></div>
           <div id="after" style="height:30px;background:#eee"><span style="margin-left:300px">tags</span></div></div>"#,
    );
    assert_eq!(id_at(&page, 20.0, 10.0).as_deref(), Some("comments"));
    assert_eq!(id_at(&page, 400.0, 10.0).as_deref(), Some("after"));
}

#[test]
fn negative_z_index_is_below_in_flow_content() {
    let mut e = engine(false);
    let page = load(
        &mut e,
        r#"<div id="bg" style="position:absolute;left:0;top:0;width:300px;height:300px;z-index:-1"></div>
           <div id="text" style="height:100px">hello</div>"#,
    );
    assert_eq!(id_at(&page, 20.0, 50.0).as_deref(), Some("text"));
    assert_eq!(id_at(&page, 20.0, 200.0).as_deref(), Some("bg"));
}

#[test]
fn overflow_hidden_clips_hits() {
    let mut e = engine(false);
    let page = load(
        &mut e,
        r#"<div id="clip" style="overflow:hidden;width:100px;height:100px">
             <div id="big" style="position:relative;width:400px;height:400px"></div>
           </div>
           <div id="below" style="height:200px"></div>"#,
    );
    assert_eq!(id_at(&page, 50.0, 50.0).as_deref(), Some("big"));
    // Outside the clip the overflowing child is neither painted nor hit.
    assert_eq!(id_at(&page, 50.0, 150.0).as_deref(), Some("below"));
    assert_ne!(id_at(&page, 300.0, 50.0).as_deref(), Some("big"));
}

#[test]
fn pointer_events_none_and_visibility_hidden_pass_through() {
    let mut e = engine(false);
    let page = load(
        &mut e,
        r#"<a id="under" href="/u" style="display:block;width:300px;height:300px">under</a>
           <div id="overlay" style="position:absolute;left:0;top:0;width:300px;height:300px;pointer-events:none"></div>
           <div id="ghost" style="position:absolute;left:0;top:0;width:100px;height:100px;visibility:hidden"></div>"#,
    );
    assert_eq!(id_at(&page, 50.0, 50.0).as_deref(), Some("under"));
    assert_eq!(id_at(&page, 200.0, 200.0).as_deref(), Some("under"));
}

#[test]
fn opacity_zero_overlay_is_still_hit() {
    let mut e = engine(false);
    let page = load(
        &mut e,
        r#"<div id="under" style="width:300px;height:300px"></div>
           <input id="file" type="checkbox" style="position:absolute;left:0;top:0;width:300px;height:300px;opacity:0;margin:0">"#,
    );
    assert_eq!(id_at(&page, 50.0, 50.0).as_deref(), Some("file"));
}

#[test]
fn transformed_box_is_hit_where_painted() {
    let mut e = engine(false);
    let page = load(&mut e, r#"<div id="t" style="width:100px;height:100px;transform:translate(300px,200px)"></div>"#);
    assert_eq!(id_at(&page, 350.0, 250.0).as_deref(), Some("t"));
    assert_ne!(id_at(&page, 50.0, 50.0).as_deref(), Some("t"));
}

#[test]
fn fixed_header_hit_at_viewport_coordinates_when_scrolled() {
    let mut e = engine(false);
    let mut page = load(
        &mut e,
        r#"<div id="hdr" style="position:fixed;top:0;left:0;right:0;height:50px;z-index:10"></div>
           <div id="tall" style="height:3000px"><div id="spacer" style="height:1000px"></div><div id="target" style="height:100px"></div></div>"#,
    );
    e.set_page_scroll(&mut page, 0.0, 1000.0);
    assert_eq!(id_at(&page, 100.0, 10.0).as_deref(), Some("hdr"));
    // Below the header: document y = 1000 + 60.
    assert_eq!(id_at(&page, 100.0, 60.0).as_deref(), Some("target"));
    // Document-coordinate API agrees.
    let n = page.node_at(100.0, 1060.0).unwrap();
    assert_eq!(page.doc.attr(n, "id"), Some("target"));
}

#[test]
fn link_spanning_lines_and_block_inside_link() {
    let mut e = engine(false);
    let page = load(
        &mut e,
        r#"<div style="width:120px"><a id="wrap" href="/w">one two three four five six seven</a></div>
           <a href="/b"><div id="blk" style="height:40px">block in link</div></a>"#,
    );
    // Second line of the wrapped link.
    let n = page.node_at_viewport(10.0, 30.0).unwrap();
    assert_eq!(page.link_of(n).unwrap().path, "/w");
    // Anywhere in the block inside the link (even past the text).
    let r = page.rect_of(page.doc.element_by_id("blk").unwrap()).unwrap();
    let n = page.node_at_viewport(700.0, r.y + 20.0).unwrap();
    assert_eq!(page.link_of(n).unwrap().path, "/b");
}

#[test]
fn pointer_and_script_clicks_accept_utf8_across_the_javascript_prefix_boundary() {
    let mut e = engine(true);
    let mut page = load(&mut e, r#"<a href="images/café" style="display:block;height:30px">go</a>"#);
    let up = e.click_at(&mut page, 5.0, 10.0, Modifiers::default());
    let ClickAction::Navigate { url, .. } = up.action else { panic!("expected link navigation") };
    assert_eq!(url, page.url.join("images/café").unwrap());
    assert_eq!(eval(&e, &mut page, "document.querySelector('a').click(); 'done'"), "done");
}

#[test]
fn click_follows_link_with_modifiers_and_target() {
    let mut e = engine(false);
    let mut page = load(
        &mut e,
        r#"<a id="a" href="next.html" style="display:block;height:30px">go</a><a id="b" href="/blank" target="_blank" style="display:block;height:30px">new</a>"#,
    );
    let up = e.click_at(&mut page, 5.0, 10.0, Modifiers::default());
    match up.action {
        ClickAction::Navigate { url, new_tab, .. } => {
            assert_eq!(url.to_string(), "https://example.test/dir/next.html");
            assert!(!new_tab);
        }
        other => panic!("unexpected {other:?}"),
    }
    let up = e.click_at(&mut page, 5.0, 10.0, Modifiers { ctrl: true, ..Default::default() });
    assert!(matches!(up.action, ClickAction::Navigate { new_tab: true, .. }));
    let up = e.click_at(&mut page, 5.0, 40.0, Modifiers::default());
    assert!(matches!(up.action, ClickAction::Navigate { new_tab: true, .. }));
}

#[test]
fn mouse_event_sequence_and_coordinates() {
    let mut e = engine(true);
    let mut page = load(
        &mut e,
        r#"<div style="height:100px"></div>
           <button id="btn" style="margin-left:50px;width:100px;height:40px;border:2px solid black;padding:0">x</button>
           <div style="height:2000px"></div>
           <script>
             window.log = [];
             var b = document.getElementById('btn');
             ['pointerover','pointerenter','mouseover','mouseenter','pointermove','mousemove','pointerdown','mousedown','focus','pointerup','mouseup','click'].forEach(function (t) {
               b.addEventListener(t, function (ev) {
                 if (t === 'click') window.coords = [ev.clientX, ev.clientY, ev.pageX, ev.pageY, ev.offsetX, ev.offsetY, ev.button].join(',');
                 window.log.push(t);
               });
             });
           </script>"#,
    );
    // Scroll the page by 50px: the button's top is at document y ~100.
    e.set_page_scroll(&mut page, 0.0, 50.0);
    let r = page.rect_of(page.doc.element_by_id("btn").unwrap()).unwrap();
    let (vx, vy) = (r.x + 10.0, r.y - 50.0 + 10.0);
    let up = e.click_at(&mut page, vx, vy, Modifiers::default());
    assert_eq!(up.clicked, page.doc.element_by_id("btn"));
    let log = eval(&e, &mut page, "window.log.join(',')");
    assert_eq!(log, "pointerover,mouseover,pointerenter,mouseenter,pointermove,mousemove,pointerdown,mousedown,focus,pointerup,mouseup,click");
    let coords = eval(&e, &mut page, "window.coords");
    let expect = format!("{},{},{},{},8,8,0", vx, vy, vx, vy + 50.0);
    assert_eq!(coords, expect);
    assert_eq!(page.state.focused, page.doc.element_by_id("btn"));
}

#[test]
fn pointer_capture_retargets_events_and_click_until_implicit_release() {
    let mut e = engine(true);
    let mut page = load(&mut e, r#"
        <div id=press style="position:absolute;inset:0 auto auto 0;width:90px;height:90px"></div>
        <div id=held style="position:absolute;inset:0 auto auto 100px;width:90px;height:90px"></div>
        <div id=outside style="position:absolute;inset:0 auto auto 200px;width:90px;height:90px"></div>
        <script>
        const press = document.getElementById('press'), held = document.getElementById('held');
        const events = [];
        let pointerId;
        press.addEventListener('pointerdown', event => {
            pointerId = event.pointerId;
            held.setPointerCapture(pointerId);
            events.push('down:' + held.hasPointerCapture(pointerId));
        });
        for (const type of ['gotpointercapture','pointermove','pointerup','lostpointercapture','click']) {
            held.addEventListener(type, event => {
                if (type.endsWith('pointercapture') &&
                    (!(event instanceof PointerEvent) || !event.composed || event.cancelable ||
                     event.pointerId !== pointerId || !event.isTrusted)) {
                    events.push('invalid capture event');
                }
                events.push(type + ':' + held.hasPointerCapture(pointerId));
            });
        }
        </script>
    "#);
    e.pointer_down(&mut page, 25.0, 25.0, 0, Modifiers::default());
    e.pointer_move(&mut page, 225.0, 25.0, Modifiers::default());
    let up = e.pointer_up(&mut page, 225.0, 25.0, 0, Modifiers::default());
    let held = page.doc.element_by_id("held");
    assert_eq!(up.target, held);
    assert_eq!(up.clicked, held);
    assert_eq!(page.pointer.hover, page.doc.element_by_id("outside"));
    assert_eq!(eval(&e, &mut page, "events.join(',')"),
        "down:true,gotpointercapture:true,pointermove:true,pointerup:true,lostpointercapture:false,click:false");
}

#[test]
fn pointer_capture_keeps_default_details_summary_distinct_from_its_host() {
    let mut e = engine(true);
    let mut page = load(&mut e, r#"
        <details id=defaultDetails style="line-height:20px;padding:10px">Body</details>
        <details id=authorDetails><summary id=authorSummary>Label</summary>Body</details>
        <script>
        const defaultDetails = document.getElementById('defaultDetails');
        const authorSummary = document.getElementById('authorSummary');
        const capture = event => event.currentTarget.setPointerCapture(event.pointerId);
        defaultDetails.addEventListener('pointerdown', capture, {once:true});
        authorSummary.addEventListener('pointerdown', capture);
        </script>
    "#);
    let mods = Modifiers::default();
    let default_details = page.doc.element_by_id("defaultDetails").unwrap();
    let rect = page.client_rect_of(default_details).unwrap();
    let (x, y) = (rect.x + 16.0, rect.y + 16.0);
    e.pointer_down(&mut page, x, y, 0, mods);
    e.pointer_move(&mut page, x + 1.0, y, mods);
    let up = e.pointer_up(&mut page, x + 1.0, y, 0, mods);
    assert_eq!(up.clicked, Some(default_details));
    assert!(page.doc.attr(default_details, "open").is_none());
    e.click_at(&mut page, x, y, mods);
    assert!(page.doc.attr(default_details, "open").is_some());

    let author_details = page.doc.element_by_id("authorDetails").unwrap();
    let author_summary = page.doc.element_by_id("authorSummary").unwrap();
    let rect = page.client_rect_of(author_summary).unwrap();
    e.pointer_down(&mut page, rect.x + 8.0, rect.y + 8.0, 0, mods);
    e.pointer_move(&mut page, 300.0, 200.0, mods);
    let up = e.pointer_up(&mut page, 300.0, 200.0, 0, mods);
    assert_eq!(up.clicked, Some(author_summary));
    assert!(page.doc.attr(author_details, "open").is_some());
}

#[test]
fn pointer_capture_release_and_disconnection_resume_hit_testing() {
    let mut e = engine(true);
    let mut page = load(&mut e, r#"
        <div id=press style="position:absolute;inset:0 auto auto 0;width:90px;height:90px"></div>
        <div id=held style="position:absolute;inset:0 auto auto 100px;width:90px;height:90px"></div>
        <div id=outside style="position:absolute;inset:0 auto auto 200px;width:90px;height:90px"></div>
        <script>
        const press = document.getElementById('press'), held = document.getElementById('held');
        const events = [];
        let pointerId;
        press.addEventListener('pointerdown', event => {
            pointerId = event.pointerId;
            held.setPointerCapture(pointerId);
        });
        for (const type of ['gotpointercapture','lostpointercapture']) {
            document.addEventListener(type, event => {
                events.push(type + ':' + (event.target === document ? 'document' : event.target.id));
            });
        }
        </script>
    "#);
    let outside = page.doc.element_by_id("outside");
    e.pointer_down(&mut page, 25.0, 25.0, 0, Modifiers::default());
    e.pointer_move(&mut page, 225.0, 25.0, Modifiers::default());
    assert_eq!(eval(&e, &mut page, "held.releasePointerCapture(pointerId); held.hasPointerCapture(pointerId)"), "false");
    let up = e.pointer_up(&mut page, 225.0, 25.0, 0, Modifiers::default());
    assert_eq!(up.target, outside);
    e.pointer_down(&mut page, 25.0, 25.0, 0, Modifiers::default());
    e.pointer_move(&mut page, 225.0, 25.0, Modifiers::default());
    assert_eq!(eval(&e, &mut page, "held.remove(); held.hasPointerCapture(pointerId)"), "false");
    let up = e.pointer_up(&mut page, 225.0, 25.0, 0, Modifiers::default());
    assert_eq!(up.target, outside);
    assert_eq!(eval(&e, &mut page, "events.join(',')"),
        "gotpointercapture:held,lostpointercapture:held,gotpointercapture:held,lostpointercapture:document");
    assert_eq!(eval(&e, &mut page, r#"
        [() => press.setPointerCapture(-42),
         () => press.releasePointerCapture(-42),
         () => held.setPointerCapture(pointerId),
         () => press.hasPointerCapture()].map(action => {
            try { return action(); } catch (error) { return error.name; }
        }).join(',')
    "#), "NotFoundError,NotFoundError,InvalidStateError,TypeError");
}

#[test]
fn pointer_capture_survives_state_preserving_moves_but_not_reattachment() {
    let mut e = engine(true);
    for (mutation, preserves_capture) in [
        ("holder.remove(); document.body.append(holder)", false),
        ("document.body.append(holder)", false),
        ("document.body.moveBefore(holder, null)", true),
    ] {
        let mut page = load(&mut e, r#"
            <div id=press style="position:absolute;inset:0 auto auto 0;width:90px;height:90px"></div>
            <div id=holder><div id=held style="position:absolute;inset:0 auto auto 100px;width:90px;height:90px"></div></div>
            <div id=outside style="position:absolute;inset:0 auto auto 200px;width:90px;height:90px"></div>
            <script>
            const press = document.getElementById('press'), held = document.getElementById('held');
            const holder = document.getElementById('holder'), events = [];
            let pointerId;
            press.addEventListener('pointerdown', event => {
                pointerId = event.pointerId;
                held.setPointerCapture(pointerId);
            });
            for (const type of ['gotpointercapture','lostpointercapture','pointerup']) {
                document.addEventListener(type, event => {
                    events.push(type + ':' + (event.target === document ? 'document' : event.target.id));
                });
            }
            </script>
        "#);
        let mods = Modifiers::default();
        e.pointer_down(&mut page, 25.0, 25.0, 0, mods);
        e.pointer_move(&mut page, 225.0, 25.0, mods);
        let script = format!("{mutation}; held.hasPointerCapture(pointerId)");
        assert_eq!(eval(&e, &mut page, &script), preserves_capture.to_string(), "{mutation}");
        let up = e.pointer_up(&mut page, 225.0, 25.0, 0, mods);
        let (target, events) = if preserves_capture {
            ("held", "gotpointercapture:held,pointerup:held,lostpointercapture:held")
        } else {
            ("outside", "gotpointercapture:held,lostpointercapture:held,pointerup:outside")
        };
        assert_eq!(up.target, page.doc.element_by_id(target), "{mutation}");
        assert_eq!(eval(&e, &mut page, "events.join(',')"), events, "{mutation}");
    }
}

#[test]
fn pointer_capture_target_removed_during_got_reports_loss_before_new_hit() {
    let mut e = engine(true);
    let mut page = load(&mut e, r#"
        <div id=press style="position:absolute;inset:0 auto auto 0;width:90px;height:90px"></div>
        <div id=held style="position:absolute;inset:0 auto auto 100px;width:90px;height:90px"></div>
        <div id=outside style="position:absolute;inset:0 auto auto 200px;width:90px;height:90px"></div>
        <script>
        const press = document.getElementById('press'), held = document.getElementById('held');
        const outside = document.getElementById('outside'), events = [];
        press.addEventListener('pointerdown', event => held.setPointerCapture(event.pointerId));
        held.addEventListener('gotpointercapture', () => {
            events.push('got');
            held.remove();
            events.push('removed');
        });
        document.addEventListener('lostpointercapture', event => {
            events.push(event.target === document ? 'lost:document' : 'lost:wrong-target');
        });
        outside.addEventListener('pointerover', () => events.push('over'));
        outside.addEventListener('pointermove', () => events.push('move'));
        </script>
    "#);
    let mods = Modifiers::default();
    e.pointer_down(&mut page, 25.0, 25.0, 0, mods);
    e.pointer_move(&mut page, 225.0, 25.0, mods);
    e.pointer_up(&mut page, 225.0, 25.0, 0, mods);
    assert_eq!(eval(&e, &mut page, "events.join(',')"), "got,removed,lost:document,over,move");
}

#[test]
fn pointer_capture_inside_a_frame_keeps_delivery_outside_its_bounds() {
    for shared_realms in [false, true] {
        let mut e = engine(true);
        e.shared_frame_agents = shared_realms;
        let mut page = load(&mut e, r#"
            <iframe id=frame style="position:absolute;inset:0 auto auto 0;border:0;width:120px;height:120px"
              srcdoc="<!doctype html><button id=inner>Capture</button><script>
                const button = document.getElementById('inner');
                button.addEventListener('pointerdown', event => button.setPointerCapture(event.pointerId));
                for (const type of ['gotpointercapture','pointermove','pointerup','lostpointercapture']) {
                    button.addEventListener(type, () => { document.title += type + ','; });
                }
                document.title = 'ready,';
              </script>"></iframe>
            <div style="position:absolute;inset:0 auto auto 200px;width:100px;height:100px"></div>
        "#);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while page.frames_loading() && std::time::Instant::now() < deadline {
            e.tick(&mut page);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!page.frames_loading(), "srcdoc load timed out, shared realms {shared_realms}");
        let child_title = "document.getElementById('frame').contentDocument.title";
        assert_eq!(eval(&e, &mut page, child_title), "ready,");
        let frame = page.doc.element_by_id("frame").unwrap();
        let frame_rect = page.frame_content_rect(frame).unwrap();
        let mut button_rect = None;
        page.for_each_frame_page(&mut |child| {
            if let Some(button) = child.doc.element_by_id("inner") {
                button_rect = child.client_rect_of(button);
            }
        });
        let button_rect = button_rect.expect("button in the committed frame");
        let x = frame_rect.x + button_rect.x + button_rect.w / 2.0;
        let y = frame_rect.y + button_rect.y + button_rect.h / 2.0;
        let mods = Modifiers::default();
        assert_eq!(e.pointer_down(&mut page, x, y, 0, mods).target, Some(frame));
        e.pointer_move(&mut page, 230.0, 20.0, mods);
        assert_eq!(e.pointer_up(&mut page, 230.0, 20.0, 0, mods).target, Some(frame));
        assert_eq!(eval(&e, &mut page, child_title),
            "ready,gotpointercapture,pointermove,pointerup,lostpointercapture,", "shared realms {shared_realms}");
    }
}

#[test]
fn hover_enter_leave_bubbling_rules() {
    let mut e = engine(true);
    let mut page = load(
        &mut e,
        r#"<div id="outer" style="height:200px"><div id="inner" style="height:100px"></div></div><div id="other" style="height:100px"></div>
           <script>
             window.log = [];
             ['outer','inner','other'].forEach(function (id) {
               var el = document.getElementById(id);
               ['mouseenter','mouseleave','mouseover','mouseout'].forEach(function (t) {
                 el.addEventListener(t, function (ev) { if (ev.currentTarget === ev.target || t.indexOf('enter') > 0 || t.indexOf('leave') > 0) window.log.push(id + ':' + t); });
               });
             });
           </script>"#,
    );
    e.pointer_move(&mut page, 10.0, 50.0, Modifiers::default());
    e.pointer_move(&mut page, 10.0, 150.0, Modifiers::default());
    e.pointer_move(&mut page, 10.0, 250.0, Modifiers::default());
    let log = eval(&e, &mut page, "window.log.join(' ')");
    assert_eq!(
        log,
        "inner:mouseover outer:mouseenter inner:mouseenter inner:mouseout inner:mouseleave outer:mouseover outer:mouseout outer:mouseleave other:mouseover other:mouseenter"
    );
}

#[test]
fn pointer_leave_clears_hover() {
    let mut e = engine(true);
    let mut page = load(
        &mut e,
        r#"<style>#a{display:block;height:30px;color:rgb(0,0,255)}#a:hover{color:rgb(255,0,0)}</style><a id="a" href="/x">a</a>"#,
    );
    let color = "getComputedStyle(document.getElementById('a')).color";
    e.pointer_move(&mut page, 5.0, 10.0, Modifiers::default());
    assert!(page.pointer.hover.is_some());
    assert_eq!(eval(&e, &mut page, color), "rgb(255, 0, 0)");
    e.pointer_leave(&mut page, Modifiers::default());
    assert!(page.pointer.hover.is_none());
    assert_eq!(eval(&e, &mut page, color), "rgb(0, 0, 255)");
}

#[test]
fn onclick_attribute_and_prevent_default() {
    let mut e = engine(true);
    let mut page = load(
        &mut e,
        r#"<a id="a" href="/nav" onclick="window.hit = (window.hit||0) + 1; return false;" style="display:block;height:30px">a</a>
           <div id="d" onclick="window.divHit = true" style="height:30px;cursor:pointer">div</div>"#,
    );
    let up = e.click_at(&mut page, 5.0, 10.0, Modifiers::default());
    assert_eq!(up.action, ClickAction::None, "onclick returning false cancels navigation");
    assert_eq!(eval(&e, &mut page, "String(window.hit)"), "1");
    e.click_at(&mut page, 5.0, 40.0, Modifiers::default());
    assert_eq!(eval(&e, &mut page, "String(window.divHit)"), "true");
}

#[test]
fn label_toggles_checkbox_and_cancel_reverts() {
    let mut e = engine(true);
    let mut page = load(
        &mut e,
        r#"<label id="l" style="display:block;height:30px"><input id="c" type="checkbox"> remember me</label>
           <input id="c2" type="checkbox" style="display:block;width:20px;height:20px;margin:0">
           <script>
             window.changes = 0;
             document.getElementById('c').addEventListener('change', function () { window.changes++; });
             document.getElementById('c2').addEventListener('click', function (ev) { window.during = this.checked; ev.preventDefault(); });
           </script>"#,
    );
    let c = page.doc.element_by_id("c").unwrap();
    // Click on the label text (not the box).
    let up = e.click_at(&mut page, 150.0, 10.0, Modifiers::default());
    assert_eq!(up.action, ClickAction::Changed);
    assert!(page.doc.is_checked(c));
    assert_eq!(eval(&e, &mut page, "String(window.changes)"), "1");
    e.click_at(&mut page, 150.0, 10.0, Modifiers::default());
    assert!(!page.doc.is_checked(c));
    // A cancelled click sees the new state during dispatch, then reverts.
    let c2 = page.doc.element_by_id("c2").unwrap();
    let r = page.rect_of(c2).unwrap();
    e.click_at(&mut page, r.x + 5.0, r.y + 5.0, Modifiers::default());
    assert_eq!(eval(&e, &mut page, "String(window.during)"), "true");
    assert!(!page.doc.is_checked(c2));
}

#[test]
fn label_for_text_input_focuses_it() {
    let mut e = engine(false);
    let mut page = load(&mut e, r#"<label for="q" style="display:block;height:30px">Search</label><input id="q">"#);
    let up = e.click_at(&mut page, 5.0, 10.0, Modifiers::default());
    let q = page.doc.element_by_id("q").unwrap();
    assert_eq!(up.action, ClickAction::FocusControl(q));
    assert_eq!(page.state.focused, Some(q));
}

#[test]
fn summary_toggles_details() {
    let mut e = engine(false);
    let mut page = load(&mut e, r#"<details id="d"><summary style="display:block;height:30px">More</summary><p>hidden text</p></details>"#);
    let d = page.doc.element_by_id("d").unwrap();
    let up = e.click_at(&mut page, 5.0, 10.0, Modifiers::default());
    assert_eq!(up.action, ClickAction::Changed);
    assert!(page.doc.attr(d, "open").is_some());
    e.click_at(&mut page, 5.0, 10.0, Modifiers::default());
    assert!(page.doc.attr(d, "open").is_none());
}

#[test]
fn submit_button_and_disabled_button() {
    let mut e = engine(false);
    let mut page = load(
        &mut e,
        r#"<form id="f" action="/s"><input name="q" value="x"><button id="go" style="display:block;height:30px">Go<span> now</span></button><button id="off" disabled style="display:block;height:30px">Off</button></form>"#,
    );
    let go = page.doc.element_by_id("go").unwrap();
    let r = page.rect_of(go).unwrap();
    let up = e.click_at(&mut page, r.x + 5.0, r.y + 10.0, Modifiers::default());
    let request = up.outcome.navigation.expect("form navigation").request;
    assert_eq!(request.method, "GET");
    assert_eq!(request.url.to_string(), "https://example.test/s?q=x");

    let off = page.rect_of(page.doc.element_by_id("off").unwrap()).unwrap();
    let up = e.click_at(&mut page, off.x + 5.0, off.y + 10.0, Modifiers::default());
    assert_eq!(up.action, ClickAction::None);
    assert!(up.outcome.navigation.is_none());
}

#[test]
fn element_from_point_uses_paint_order() {
    let mut e = engine(true);
    let mut page = load(
        &mut e,
        r#"<div id="top" style="position:absolute;left:0;top:0;width:100px;height:100px;z-index:5"></div><div id="under" style="height:300px"></div>"#,
    );
    assert_eq!(eval(&e, &mut page, "document.elementFromPoint(50, 50).id"), "top");
    assert_eq!(eval(&e, &mut page, "document.elementFromPoint(50, 200).id"), "under");
}

/// "Update the rendering" before a paint runs the Resize / Intersection
/// observer steps whatever the time since they last ran, and restyles what
/// their callbacks change: the next frame never shows the state before
/// them.
#[test]
fn observers_run_before_each_painted_frame() {
    let mut e = engine(true);
    let mut page = load(
        &mut e,
        r#"<div id="box" style="width:100px;height:20px"></div><p id="label">none</p>
           <script>
             new ResizeObserver(es => {
               for (const en of es) document.getElementById('label').textContent = 'w' + Math.round(en.contentRect.width);
             }).observe(document.getElementById('box'));
           </script>"#,
    );
    let _ = e.update_rendering(&mut page);
    assert_eq!(eval(&e, &mut page, "document.getElementById('label').textContent"), "w100");
    for w in [150, 60, 220] {
        // A handler resizes the box; the frame painted right after (well
        // within 16 ms of the previous one) delivers the observation.
        eval(&e, &mut page, &format!("document.getElementById('box').style.width = '{w}px'; ''"));
        let _ = e.update_rendering(&mut page);
        let label = page.doc.element_by_id("label").unwrap();
        assert_eq!(page.doc.text_content(label), format!("w{w}"));
    }
}

#[test]
fn cssom_hit_queries_retarget_the_full_stack_across_shadow_and_top_layer() {
    let mut e = engine(true);
    let mut page = load(&mut e, r#"
        <style>
          body { height: 100vh }
          #host, #under { position: absolute; inset: 0 auto auto 0; width: 100px; height: 60px }
          #host { z-index: 1; font: 20px/24px sans-serif }
          dialog { position: fixed; top: 100px; left: 120px; right: auto; bottom: auto; margin: 0 }
        </style>
        <div id=under></div><div id=host></div><dialog id=modal>Modal</dialog>
    "#);
    let result = eval(&e, &mut page, r#"
        const host = document.getElementById('host');
        const under = document.getElementById('under');
        const root = host.attachShadow({mode: 'closed'});
        root.innerHTML = '<slot>fallback text</slot>';
        const slot = root.querySelector('slot');
        const docHits = document.elementsFromPoint(5, 6);
        const rootHits = root.elementsFromPoint(5, 6);
        const fallback = document.elementFromPoint(5, 6) === host &&
            root.elementFromPoint(5, 6) === slot &&
            docHits[0] === host && docHits.indexOf(under) > 0 &&
            rootHits[0] === slot && rootHits.indexOf(host) > 0 &&
            docHits.at(-1) === document.documentElement &&
            rootHits.at(-1) === document.documentElement;

        host.innerHTML = '<span id=assigned>light text</span>';
        const span = host.firstChild;
        const detached = document.createElement('div').attachShadow({mode: 'open'});
        const assigned = document.elementFromPoint(5, 6) === span &&
            root.elementFromPoint(5, 6) === span &&
            detached.elementsFromPoint(5, 6)[0] === span;
        let argumentErrors = 0;
        try { root.elementsFromPoint(1); } catch (e) { if (e instanceof TypeError) argumentErrors++; }
        try { document.elementFromPoint(NaN, 1); } catch (e) { if (e instanceof TypeError) argumentErrors++; }
        const viewport = root.elementFromPoint(-1, 4) === null &&
            document.elementsFromPoint(1, -2).length === 0;
        document.getElementById('modal').showModal();
        const hitsInModal = document.elementsFromPoint(5, 6);
        const modal = !hitsInModal.includes(host) && !hitsInModal.includes(under) && !hitsInModal.includes(span);
        [fallback, assigned, viewport, argumentErrors === 2, modal].join(',')
    "#);
    assert_eq!(result, "true,true,true,true,true");
}

#[test]
fn inline_shadow_hosts_follow_their_rendered_children_in_the_hit_stack() {
    let mut e = engine(true);
    let mut page = load(&mut e, "<div id=container></div>");
    let result = eval(&e, &mut page, r#"
        const container = document.getElementById('container');
        function check(shadowHtml, lightHtml, targetInLight, disabled) {
            const host = document.createElement('span');
            if (disabled) host.style.pointerEvents = 'none';
            const root = host.attachShadow({mode: 'closed'});
            root.innerHTML = shadowHtml;
            host.innerHTML = lightHtml;
            container.replaceChildren(host);
            const child = targetInLight ? host.firstElementChild : root.querySelector('.target');
            const block = root.querySelector('div');
            const expected = [child];
            if (block) expected.push(block);
            if (!disabled) expected.push(host);
            expected.push(container, document.body, document.documentElement);
            const hits = root.elementsFromPoint(5, 6);
            return root.elementFromPoint(5, 6) === child && hits.length === expected.length &&
                hits.every((node, i) => node === expected[i]);
        }
        [
            check('<span class=target>text</span>', '', false, false),
            check('<div><slot></slot></div>', '<span>assigned</span>', true, false),
            check('<div><slot class=target>fallback</slot></div>', '', false, false),
            check('<span class=target style="pointer-events:auto">text</span>', '', false, true),
        ].join(',')
    "#);
    assert_eq!(result, "true,true,true,true");
}

const BOUNDARY_PAGE: &str = r#"
    <div id=parent style="width:100px;height:100px"><div id=child style="width:100px;height:100px"></div></div>
    <script>
    window.log = [];
    for (const type of ['mouseover', 'mouseout', 'mouseenter', 'mouseleave', 'mousedown', 'mouseup', 'mousemove', 'click']) {
        for (const id of ['parent', 'child']) {
            document.getElementById(id).addEventListener(type, e => {
                if (e.target.id === id) log.push(type + '@' + id);
            }, {capture: true});
        }
    }
    </script>"#;

#[test]
fn removing_the_over_target_enters_what_is_under_the_pointer_without_leaving_ancestors() {
    let mut e = engine(true);
    let mut page = load(&mut e, BOUNDARY_PAGE);
    e.pointer_move(&mut page, 10.0, 10.0, Modifiers::default());
    eval(&e, &mut page, "log.length = 0; document.getElementById('child').remove(); ''");
    // The next pointer input first reports what the removal changed.
    e.pointer_move(&mut page, 10.0, 10.0, Modifiers::default());
    assert_eq!(eval(&e, &mut page, "log.join()"), "mouseover@parent,mousemove@parent");
}

#[test]
fn removing_the_mousedown_target_enters_its_parent_before_mouseup() {
    let mut e = engine(true);
    let mut page = load(&mut e, BOUNDARY_PAGE);
    eval(&e, &mut page, "document.getElementById('child').addEventListener('mousedown', e => e.target.remove()); ''");
    e.pointer_move(&mut page, 10.0, 10.0, Modifiers::default());
    eval(&e, &mut page, "log.length = 0; ''");
    e.pointer_down(&mut page, 10.0, 10.0, 0, Modifiers::default());
    e.pointer_up(&mut page, 10.0, 10.0, 0, Modifiers::default());
    assert_eq!(eval(&e, &mut page, "log.join()"), "mousedown@child,mouseover@parent,mouseup@parent");
}

#[test]
fn compat_mouse_event_follows_a_pointer_event_target_that_was_removed() {
    let mut e = engine(true);
    let mut page = load(&mut e, BOUNDARY_PAGE);
    eval(&e, &mut page, "document.getElementById('child').addEventListener('pointerdown', e => e.target.remove()); ''");
    e.pointer_move(&mut page, 10.0, 10.0, Modifiers::default());
    eval(&e, &mut page, "log.length = 0; ''");
    e.pointer_down(&mut page, 10.0, 10.0, 0, Modifiers::default());
    assert_eq!(eval(&e, &mut page, "log.filter(t => t.startsWith('mousedown')).join()"), "mousedown@parent");
}

#[test]
fn boundary_and_move_events_report_no_button_and_the_held_buttons() {
    let mut e = engine(true);
    let mut page = load(&mut e, BOUNDARY_PAGE);
    eval(&e, &mut page, r#"window.seen = [];
        for (const type of ['pointermove', 'pointerdown', 'pointerup', 'pointerover', 'mousemove', 'click']) {
            document.addEventListener(type, ev => seen.push(`${type}:${ev.button}:${ev.buttons}`), true);
        } ''"#);
    e.pointer_move(&mut page, 10.0, 10.0, Modifiers::default());
    e.pointer_down(&mut page, 10.0, 10.0, 0, Modifiers::default());
    e.pointer_move(&mut page, 12.0, 12.0, Modifiers::default());
    e.pointer_up(&mut page, 12.0, 12.0, 0, Modifiers::default());
    assert_eq!(
        eval(&e, &mut page, "seen.join()"),
        "pointerover:-1:0,pointermove:-1:0,mousemove:0:0,pointerdown:0:1,pointermove:-1:1,mousemove:0:1,pointerup:0:0,click:0:0"
    );
}

#[test]
fn clicks_are_pointer_events() {
    let mut e = engine(true);
    let mut page = load(&mut e, BOUNDARY_PAGE);
    let result = eval(&e, &mut page, r#"let r = [];
        document.getElementById('child').addEventListener('click', ev => r.push(ev.constructor.name, ev.pointerId, JSON.stringify(ev.pointerType)));
        document.getElementById('child').click();
        r.join()"#);
    assert_eq!(result, "PointerEvent,-1,");
}

#[test]
fn idle_frames_do_not_hit_test_under_a_resting_pointer() {
    let mut e = engine(true);
    let mut page = load(&mut e, BOUNDARY_PAGE);
    e.pointer_move(&mut page, 10.0, 10.0, Modifiers::default());
    let _ = e.tick(&mut page);
    let after_first = page.pointer.frame_refreshes;
    for _ in 0..20 {
        let _ = e.tick(&mut page);
    }
    assert_eq!(page.pointer.frame_refreshes, after_first, "idle ticks must not hit-test");
    // A change of the page makes the next frame look again.
    eval(&e, &mut page, "document.getElementById('child').style.height = '10px'; ''");
    let _ = e.tick(&mut page);
    assert!(page.pointer.frame_refreshes > after_first);
}

#[test]
fn inner_scroll_under_a_resting_pointer_updates_hover_then_idles() {
    let mut e = engine(true);
    let mut page = load(&mut e, r#"
        <div id=sc style="overflow:auto;width:100px;height:100px">
          <div id=a style="height:100px"></div><div id=b style="height:100px"></div>
        </div>
        <script>
        window.log = [];
        for (const id of ['a', 'b']) document.getElementById(id).addEventListener('pointerover', () => log.push(id));
        </script>"#);
    e.pointer_move(&mut page, 10.0, 10.0, Modifiers::default());
    let _ = e.tick(&mut page);
    assert_eq!(eval(&e, &mut page, "log.join()"), "a");
    eval(&e, &mut page, "document.getElementById('sc').scrollTop = 100; ''");
    let _ = e.tick(&mut page);
    assert_eq!(eval(&e, &mut page, "log.join()"), "a,b");
    let _ = e.tick(&mut page);
    let settled = page.pointer.frame_refreshes;
    for _ in 0..20 {
        let _ = e.tick(&mut page);
    }
    assert_eq!(page.pointer.frame_refreshes, settled, "idle ticks must not hit-test");
}

#[test]
fn pressed_element_and_ancestor_match_active_inside_pointerdown_and_mousedown_listeners() {
    for button in [0u8, 1, 2] {
        let mut engine = engine(true);
        let mut page = load(&mut engine, r#"
            <div id=outer><div id=target style="width:100px;height:80px">Press</div></div>
            <script>
            const log = [];
            const target = document.getElementById('target');
            for (const type of ['pointerdown', 'mousedown']) {
                target.addEventListener(type, event => {
                    log.push(type + ':' + target.matches(':active') + ':' + document.getElementById('outer').matches(':active'));
                    event.preventDefault();
                });
            }
            </script>"#);
        engine.pointer_down(&mut page, 10.0, 10.0, button, Modifiers::default());
        let out = eval(&engine, &mut page, "log.join(' ')");
        assert!(out.starts_with("pointerdown:true:true"), "button {button}: {out}");
        assert_eq!(eval(&engine, &mut page, "String(target.matches(':active'))"), "true", "held, button {button}");
        engine.pointer_up(&mut page, 10.0, 10.0, button, Modifiers::default());
        assert_eq!(eval(&engine, &mut page, "String(target.matches(':active'))"), "false", "released, button {button}");
    }
}

/// The link is chosen once the listeners have run, from the elements the click
/// went through. Expected values from Chrome 159, by script and by mouse.
#[test]
fn a_click_follows_the_address_a_link_got_from_a_listener() {
    const CASES: &[(&str, &str, &str, &str)] = &[
        ("plain", "<a id=x href='#plain'>x</a>", "", "#plain"),
        ("own listener", "<a id=x>x</a>", "x.onclick = () => x.href = '#new'", "#new"),
        ("listener of a child", "<a id=x><b id=y>x</b></a>", "y.onclick = () => x.href = '#new'", "#new"),
        ("child replaced", "<a id=x><b id=y>x</b></a>", "y.onclick = () => { x.href = '#new'; x.textContent = 'other'; }", "#new"),
        ("listener of the document", "<a id=x>x</a>", "document.addEventListener('click', () => x.href = '#new', { once: true })", "#new"),
        ("changed", "<a id=x href='#old'>x</a>", "x.onclick = () => x.href = '#new'", "#new"),
        ("removed", "<a id=x href='#old'>x</a>", "x.onclick = () => x.removeAttribute('href')", ""),
        ("too late", "<a id=x>x</a>", "x.onclick = () => setTimeout(() => x.href = '#new')", ""),
        ("cancelled", "<a id=x>x</a>", "x.onclick = e => { x.href = '#new'; e.preventDefault(); }", ""),
        ("inner link without address", "<a id=w href='#outer'></a>", "w.append(x)", "#outer"),
        ("inner link gets one", "<a id=w href='#outer'></a>", "w.append(x); x.onclick = () => x.href = '#new'", "#new"),
        ("in a button", "<form id=f><button><a id=x>x</a></button></form>", "f.onsubmit = () => { result = 'submit'; return false; }", "submit"),
        ("in a label", "<label><a id=x>x</a><input id=c type=checkbox></label>", "c.onclick = () => result = 'box'", "box"),
        ("in a summary", "<details id=d><summary><a id=x>x</a></summary>y</details>", "result = () => d.open ? 'open' : ''", "open"),
    ];
    for &(name, html, script, expected) in CASES {
        for by_mouse in [false, true] {
            let mut e = engine(true);
            let mut page = load(&mut e, &format!("<div id=t>{html}</div>"));
            let setup = format!(
                "var result = '', w = document.getElementById('w'), x = document.getElementById('x'); \
                 if (!x) {{ x = document.createElement('a'); x.id = 'x'; x.textContent = 'x'; }} \
                 var y = document.getElementById('y'), f = document.getElementById('f'), c = document.getElementById('c'), d = document.getElementById('d'); \
                 {script}; 'ready'"
            );
            assert_eq!(eval(&e, &mut page, &setup), "ready", "{name}");
            let mut hash = String::new();
            if by_mouse {
                let node = page.doc.element_by_id("y").or(page.doc.element_by_id("x")).unwrap();
                let r = page.rect_of(node).unwrap();
                if let ClickAction::Navigate { url, .. } = e.click_at(&mut page, r.x + r.w / 2.0, r.y + r.h / 2.0, Modifiers::default()).action {
                    hash = url.to_string().split_once('#').map(|(_, h)| format!("#{h}")).unwrap_or_default();
                }
            } else {
                eval(&e, &mut page, "(y || x).dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true })); ''");
            }
            let seen = eval(&e, &mut page, "location.hash || (typeof result === 'function' ? result() : result)");
            assert_eq!(if hash.is_empty() { &seen } else { &hash }, expected, "{name}, {}", if by_mouse { "mouse" } else { "script" });
        }
    }
}
