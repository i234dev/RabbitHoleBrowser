//! Touch input through the engine entry points the Android UI uses:
//! `Engine::touch`, `touch_pointer_cancel`, `touch_listeners`,
//! `uses_touch_action` and the compatibility mouse events of a tap.

use rabbithole_engine::net::Url;
use rabbithole_engine::{ClickAction, Engine, Modifiers, Page, TouchAction, TouchPhase, Viewport};

const CSS_RESET: &str = "<style>html,body{margin:0;padding:0;font-size:16px;line-height:20px}</style>";

fn with_logger(body: &str) -> String {
    body.replace("@@LOGGER@@", LOGGER)
}

fn engine() -> Engine {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    e
}

fn load(engine: &mut Engine, body: &str) -> Page {
    let html = format!("<!doctype html><html><head>{CSS_RESET}</head><body>{body}</body></html>");
    let url = Url::parse("https://example.test/dir/page.html").unwrap();
    let mut page = engine.load_html(&html, url, Viewport { width: 800.0, height: 600.0 });
    page.pointer.touch_compat = true;
    page
}

fn eval(engine: &Engine, page: &mut Page, js: &str) -> String {
    engine.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

const M: Modifiers = Modifiers { ctrl: false, shift: false, alt: false, meta: false };

fn start(e: &Engine, p: &mut Page, x: f32, y: f32) -> rabbithole_engine::TouchResult {
    e.touch(p, TouchPhase::Start, 0, x, y, M, true)
}
fn mv(e: &Engine, p: &mut Page, x: f32, y: f32) -> rabbithole_engine::TouchResult {
    e.touch(p, TouchPhase::Move, 0, x, y, M, true)
}
fn end(e: &Engine, p: &mut Page, x: f32, y: f32) -> rabbithole_engine::TouchResult {
    e.touch(p, TouchPhase::End, 0, x, y, M, true)
}

/// The embedder's tap path after `Touch End`: hover, press, release.
fn compat_tap(e: &Engine, p: &mut Page, x: f32, y: f32) -> rabbithole_engine::pointer::PointerUp {
    e.pointer_move(p, x, y, M);
    e.pointer_down(p, x, y, 0, M);
    e.pointer_up(p, x, y, 0, M)
}

const LOGGER: &str = r#"
<script>
window.log = [];
window.record = (el, types, extra) => types.forEach(t => el.addEventListener(t, ev => {
  log.push(ev.type + (extra ? extra(ev) : ''));
}));
const ALL_POINTER = ['pointerover','pointerenter','pointerdown','pointermove','pointerup','pointercancel','pointerout','pointerleave','gotpointercapture','lostpointercapture'];
const ALL_TOUCH = ['touchstart','touchmove','touchend','touchcancel'];
const ALL_MOUSE = ['mouseover','mouseenter','mousemove','mousedown','mouseup','click','focus'];
</script>"#;

#[test]
fn tap_event_order_and_compat_mouse_events() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<button id=b style="position:absolute;left:0;top:0;width:100px;height:50px">go</button>@@LOGGER@@
      <script>record(b, [...ALL_POINTER, ...ALL_TOUCH, ...ALL_MOUSE]);</script>"#));
    let s = start(&e, &mut p, 20.0, 20.0);
    assert!(!s.prevented);
    assert_eq!(s.touch_action, TouchAction::AUTO);
    mv(&e, &mut p, 21.0, 21.0);
    end(&e, &mut p, 21.0, 21.0);
    let up = compat_tap(&e, &mut p, 21.0, 21.0);
    assert!(up.clicked.is_some());
    assert_eq!(eval(&e, &mut p, "log.join(',')"),
        "pointerover,pointerenter,pointerdown,touchstart,gotpointercapture,pointermove,touchmove,pointerup,lostpointercapture,pointerout,pointerleave,touchend,mouseover,mouseenter,mousemove,mousedown,focus,mouseup,click");
}

#[test]
fn touch_pointer_event_attributes() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<div id=d style="position:absolute;left:0;top:0;width:300px;height:300px"></div>@@LOGGER@@
      <script>
      window.rec = [];
      for (const t of ['pointerdown','pointermove','pointerup']) d.addEventListener(t, ev => rec.push([ev.type, ev.pointerType, ev.pointerId, ev.isPrimary, ev.button, ev.buttons, ev.pressure, ev.width >= 1 && ev.height >= 1, ev.clientX, ev.clientY, ev.pageX, ev.pageY, ev.cancelable, ev instanceof PointerEvent].join(':')));
      </script>"#));
    p.page_scroll = (0.0, 40.0);
    start(&e, &mut p, 30.0, 40.0);
    mv(&e, &mut p, 35.0, 45.0);
    end(&e, &mut p, 35.0, 45.0);
    assert_eq!(eval(&e, &mut p, "rec.join('|')"),
        "pointerdown:touch:2:true:0:1:0.5:true:30:40:30:80:true:true|pointermove:touch:2:true:-1:1:0.5:true:35:45:35:85:true:true|pointerup:touch:2:true:0:0:0:true:35:45:35:85:true:true");
}

#[test]
fn touchend_prevent_default_swallows_click_and_navigation() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<a id=a href="/next" style="position:absolute;left:0;top:0;width:100px;height:50px;display:block">link</a>
      <input id=i style="position:absolute;left:0;top:100px;width:100px;height:30px">@@LOGGER@@
      <script>record(a, [...ALL_MOUSE, 'touchend']); a.addEventListener('touchend', ev => ev.preventDefault());</script>"#));
    start(&e, &mut p, 10.0, 10.0);
    let r = end(&e, &mut p, 10.0, 10.0);
    assert!(r.prevented);
    e.pointer_move(&mut p, 10.0, 10.0, M);
    let down = e.pointer_down(&mut p, 10.0, 10.0, 0, M);
    assert!(down.prevented);
    let up = e.pointer_up(&mut p, 10.0, 10.0, 0, M);
    assert!(up.clicked.is_none());
    assert_eq!(up.action, ClickAction::None);
    assert!(up.outcome.navigation.is_none());
    assert_eq!(eval(&e, &mut p, "log.join(',')"), "touchend");
    // The next tap is not swallowed.
    start(&e, &mut p, 150.0, 10.0);
    end(&e, &mut p, 150.0, 10.0);
    let up = compat_tap(&e, &mut p, 10.0, 10.0);
    assert!(matches!(up.action, ClickAction::Navigate { .. }) || up.clicked.is_some());
}

#[test]
fn touchstart_prevent_default_swallows_the_tap() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<button id=b style="position:absolute;left:0;top:0;width:100px;height:50px">go</button>
      <input id=i style="position:absolute;left:0;top:100px;width:100px;height:30px">@@LOGGER@@
      <script>record(b, ['click','mousedown']); b.addEventListener('touchstart', ev => ev.preventDefault());</script>"#));
    assert!(start(&e, &mut p, 10.0, 10.0).prevented);
    end(&e, &mut p, 10.0, 10.0);
    let up = compat_tap(&e, &mut p, 10.0, 10.0);
    assert!(up.clicked.is_none());
    assert_eq!(eval(&e, &mut p, "log.length"), "0");
}

#[test]
fn slider_set_pointer_capture_receives_moves_outside_the_element() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<div id=thumb style="position:absolute;left:0;top:0;width:50px;height:50px"></div>
      <div id=other style="position:absolute;left:100px;top:0;width:200px;height:50px"></div>@@LOGGER@@
      <script>
      let err = 'none';
      thumb.addEventListener('pointerdown', ev => { try { thumb.setPointerCapture(ev.pointerId); } catch (x) { err = x.name; } log.push('has:' + thumb.hasPointerCapture(ev.pointerId)); });
      record(thumb, ['gotpointercapture','pointermove','pointerup','lostpointercapture'], ev => ev.target === thumb ? '' : '!');
      record(other, ['pointerover','pointermove']);
      </script>"#));
    start(&e, &mut p, 10.0, 10.0);
    mv(&e, &mut p, 200.0, 20.0);
    mv(&e, &mut p, 250.0, 20.0);
    end(&e, &mut p, 250.0, 20.0);
    assert_eq!(eval(&e, &mut p, "err"), "none");
    assert_eq!(eval(&e, &mut p, "log.join(',')"),
        "has:true,gotpointercapture,pointermove,pointermove,pointerup,lostpointercapture");
    assert_eq!(eval(&e, &mut p, "thumb.hasPointerCapture(2)"), "false");
}

#[test]
fn implicit_capture_without_explicit_set() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<div id=a style="position:absolute;left:0;top:0;width:50px;height:50px"></div>
      <div id=b style="position:absolute;left:100px;top:0;width:200px;height:50px"></div>@@LOGGER@@
      <script>
      a.addEventListener('pointerdown', ev => log.push('has:' + a.hasPointerCapture(ev.pointerId)));
      record(a, ['pointermove','pointerup','pointerout','pointerleave']);
      record(b, ['pointermove','pointerover','pointerenter']);
      </script>"#));
    start(&e, &mut p, 10.0, 10.0);
    mv(&e, &mut p, 200.0, 20.0);
    end(&e, &mut p, 200.0, 20.0);
    assert_eq!(eval(&e, &mut p, "log.join(',')"), "has:true,pointermove,pointerup,pointerout,pointerleave");
}

#[test]
fn release_pointer_capture_sends_moves_to_the_element_under_the_finger() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<div id=a style="position:absolute;left:0;top:0;width:50px;height:50px"></div>
      <div id=b style="position:absolute;left:100px;top:0;width:200px;height:50px"></div>@@LOGGER@@
      <script>
      a.addEventListener('pointerdown', ev => a.releasePointerCapture(ev.pointerId));
      record(a, ['gotpointercapture','pointermove','pointerout','pointerleave','lostpointercapture']);
      record(b, ['pointermove','pointerover','pointerenter','pointerup']);
      </script>"#));
    start(&e, &mut p, 10.0, 10.0);
    mv(&e, &mut p, 200.0, 20.0);
    end(&e, &mut p, 200.0, 20.0);
    assert_eq!(eval(&e, &mut p, "log.join(',')"), "pointerout,pointerleave,pointerover,pointerenter,pointermove,pointerup");
}

#[test]
fn non_passive_touchmove_cancellation_is_reported() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<div id=card style="position:absolute;left:0;top:0;width:300px;height:300px"></div>@@LOGGER@@
      <script>card.addEventListener('touchmove', ev => ev.preventDefault(), {passive: false});</script>"#));
    start(&e, &mut p, 10.0, 10.0);
    assert!(mv(&e, &mut p, 60.0, 10.0).prevented);
    // Not cancelable: no cancellation reported.
    assert!(!e.touch(&mut p, TouchPhase::Move, 0, 70.0, 10.0, M, false).prevented);
    end(&e, &mut p, 70.0, 10.0);
    assert_eq!(e.touch_listeners(&p), (true, true));
}

#[test]
fn passive_listeners_cannot_cancel() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<div id=card style="position:absolute;left:0;top:0;width:300px;height:300px"></div>@@LOGGER@@
      <script>card.addEventListener('touchmove', ev => { ev.preventDefault(); log.push('d' + ev.defaultPrevented); }, {passive: true});</script>"#));
    start(&e, &mut p, 10.0, 10.0);
    assert!(!mv(&e, &mut p, 60.0, 10.0).prevented);
    assert_eq!(eval(&e, &mut p, "log.join(',')"), "dfalse");
    assert_eq!(e.touch_listeners(&p), (false, true));
}

#[test]
fn window_document_and_body_listeners_are_passive_by_default() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<div id=card style="position:absolute;left:0;top:0;width:300px;height:300px"></div>@@LOGGER@@
      <script>
      for (const t of [window, document, document.body]) for (const type of ['touchstart', 'touchmove']) t.addEventListener(type, ev => ev.preventDefault());
      </script>"#));
    assert!(!start(&e, &mut p, 10.0, 10.0).prevented);
    assert!(!mv(&e, &mut p, 60.0, 10.0).prevented);
    assert_eq!(e.touch_listeners(&p), (false, true));
    end(&e, &mut p, 60.0, 10.0);
    // An explicit non-passive window listener can cancel.
    eval(&e, &mut p, "window.addEventListener('touchstart', ev => ev.preventDefault(), {passive:false})");
    assert!(start(&e, &mut p, 10.0, 10.0).prevented);
    assert_eq!(e.touch_listeners(&p).0, true);
}

#[test]
fn browser_takes_the_gesture_pointercancel_then_non_cancelable_touch_events() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<div id=card style="position:absolute;left:0;top:0;width:300px;height:300px"></div>@@LOGGER@@
      <script>
      record(card, [...ALL_POINTER, ...ALL_TOUCH, 'click', 'mousedown'], ev => ev.type.startsWith('touch') ? ':' + ev.cancelable : '');
      card.addEventListener('touchmove', ev => ev.preventDefault());
      </script>"#));
    start(&e, &mut p, 10.0, 10.0);
    mv(&e, &mut p, 60.0, 10.0);
    e.touch_pointer_cancel(&mut p, 0, M);
    let r = e.touch(&mut p, TouchPhase::Move, 0, 90.0, 10.0, M, false);
    assert!(!r.prevented);
    let r = end(&e, &mut p, 90.0, 10.0);
    assert!(!r.prevented);
    assert_eq!(eval(&e, &mut p, "log.join(',')"),
        "pointerover,pointerenter,pointerdown,touchstart:true,gotpointercapture,pointermove,touchmove:true,pointercancel,pointerout,pointerleave,lostpointercapture,touchmove:false,touchend:false");
    // After the sequence the pointer is gone.
    assert_eq!(eval(&e, &mut p, "(() => { try { card.setPointerCapture(2); return 'ok'; } catch (x) { return x.name; } })()"), "NotFoundError");
}

#[test]
fn touch_cancel_dispatches_pointercancel_and_touchcancel() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<div id=card style="position:absolute;left:0;top:0;width:300px;height:300px"></div>@@LOGGER@@
      <script>record(card, [...ALL_POINTER, ...ALL_TOUCH]);</script>"#));
    start(&e, &mut p, 10.0, 10.0);
    e.touch(&mut p, TouchPhase::Cancel, 0, 10.0, 10.0, M, false);
    assert_eq!(eval(&e, &mut p, "log.join(',')"),
        "pointerover,pointerenter,pointerdown,touchstart,gotpointercapture,pointercancel,pointerout,pointerleave,lostpointercapture,touchcancel");
}

#[test]
fn touch_events_target_touchstart_element_and_carry_touch_lists() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<div id=a style="position:absolute;left:0;top:0;width:50px;height:400px"></div>
      <div id=b style="position:absolute;left:100px;top:0;width:200px;height:50px"></div>@@LOGGER@@
      <script>
      for (const type of ALL_TOUCH) document.addEventListener(type, ev => {
        const t = (ev.changedTouches[0]);
        log.push([ev.type, ev.target.id, ev.touches.length, ev.targetTouches.length, ev.changedTouches.length, t.identifier, t.target.id, t.clientX, t.clientY, t.pageX, t.pageY, t.screenX, t.radiusX > 0, t instanceof Touch, ev instanceof UIEvent, ev instanceof TouchEvent].join(':'));
      }, {passive: true});
      </script>"#));
    p.page_scroll = (0.0, 100.0);
    start(&e, &mut p, 10.0, 10.0);
    mv(&e, &mut p, 200.0, 20.0);
    // Chrome keeps the removed node as the target.
    eval(&e, &mut p, "a.remove()");
    end(&e, &mut p, 200.0, 25.0);
    let log = eval(&e, &mut p, "log.join('|')");
    let parts: Vec<_> = log.split('|').collect();
    assert_eq!(parts[0], "touchstart:a:1:1:1:0:a:10:10:10:110:10:true:true:true:true");
    assert_eq!(parts[1], "touchmove:a:1:1:1:0:a:200:20:200:120:200:true:true:true:true");
    // Removed from the document: the event only reaches its detached tree.
    assert_eq!(log.matches("touchend").count(), 0);
}

#[test]
fn removed_target_still_receives_touchend() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<div id=a style="position:absolute;left:0;top:0;width:50px;height:50px"></div>@@LOGGER@@
      <script>for (const t of ALL_TOUCH) a.addEventListener(t, ev => log.push(ev.type + ':' + ev.changedTouches[0].target.id + ':' + ev.touches.length));</script>"#));
    start(&e, &mut p, 10.0, 10.0);
    eval(&e, &mut p, "a.remove()");
    mv(&e, &mut p, 300.0, 300.0);
    end(&e, &mut p, 300.0, 300.0);
    assert_eq!(eval(&e, &mut p, "log.join(',')"), "touchstart:a:1,touchmove:a:1,touchend:a:0");
}

#[test]
fn touch_and_touch_event_constructors() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<div id=a></div>"#);
    let js = r#"(() => {
      const t = new Touch({identifier: 7, target: a, clientX: 3, clientY: 4, pageX: 5, pageY: 6, radiusX: 2, force: 0.5});
      const ev = new TouchEvent('touchstart', {touches: [t], targetTouches: [t], changedTouches: [t], cancelable: true, bubbles: true, ctrlKey: true});
      let got = 0;
      a.addEventListener('touchstart', e => { got = e.touches.length + e.changedTouches[0].identifier; e.preventDefault(); });
      const handled = a.dispatchEvent(ev);
      return [t.identifier, t.target === a, t.clientX, t.pageY, t.radiusX, t.radiusY, t.rotationAngle, t.force,
        ev instanceof UIEvent, ev.ctrlKey, ev.touches[0] === t, ev.touches.length, ev.cancelable, got, handled, ev.defaultPrevented,
        new TouchEvent('touchend').touches.length].join(',');
    })()"#;
    assert_eq!(eval(&e, &mut p, js), "7,true,3,6,2,0,0,0.5,true,true,true,1,true,8,false,true,0");
}

#[test]
fn ontouchstart_presence_follows_the_touch_surface() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<div id=a></div>"#);
    let r = eval(&e, &mut p, "['ontouchstart' in window, 'ontouchstart' in document, 'ontouchstart' in a, typeof window.TouchEvent, navigator.maxTouchPoints].join(',')");
    eprintln!("touch surface: {r}");
    assert!(r.contains("function"));
}

fn action_page(e: &mut Engine, body: &str) -> Page {
    load(e, body)
}

fn action_at(e: &Engine, p: &mut Page, x: f32, y: f32) -> TouchAction {
    let r = start(e, p, x, y);
    e.touch(p, TouchPhase::Cancel, 0, x, y, M, false);
    r.touch_action
}

#[test]
fn touch_action_values_and_pan_decisions() {
    let mut e = engine();
    let mut p = action_page(&mut e, r#"
      <div id=none style="touch-action:none;position:absolute;left:0;top:0;width:100px;height:50px"></div>
      <div id=pany style="touch-action:pan-y;position:absolute;left:0;top:60px;width:100px;height:50px"></div>
      <div id=panx style="touch-action:pan-x pinch-zoom;position:absolute;left:0;top:120px;width:100px;height:50px"></div>
      <div id=manip style="touch-action:manipulation;position:absolute;left:0;top:180px;width:100px;height:50px"></div>
      <div id=auto style="position:absolute;left:0;top:240px;width:100px;height:50px"></div>
      <div id=outer style="touch-action:pan-x;position:absolute;left:0;top:300px;width:100px;height:100px">
        <div id=inner style="touch-action:pan-y;width:100px;height:50px"></div>
        <div id=child style="top:60px;width:100px;height:30px;position:absolute"><span id=leaf style="display:block;height:20px"></span></div>
      </div>
      <div id=contents style="touch-action:none;display:contents"><div id=under style="position:absolute;left:200px;top:0;width:50px;height:50px"></div></div>
    "#);
    let none = action_at(&e, &mut p, 10.0, 10.0);
    assert_eq!(none, TouchAction::NONE);
    assert!(!none.allows_pan(true) && !none.allows_pan(false));
    let pany = action_at(&e, &mut p, 10.0, 70.0);
    assert_eq!(pany, TouchAction::PAN_Y);
    assert!(pany.allows_pan(true) && !pany.allows_pan(false));
    let panx = action_at(&e, &mut p, 10.0, 130.0);
    assert_eq!(panx, TouchAction::PAN_X | TouchAction::PINCH);
    assert!(panx.allows_pan(false) && !panx.allows_pan(true));
    let manip = action_at(&e, &mut p, 10.0, 190.0);
    assert_eq!(manip, TouchAction::MANIPULATION);
    assert!(manip.allows_pan(true) && manip.allows_pan(false));
    assert_eq!(action_at(&e, &mut p, 10.0, 250.0), TouchAction::AUTO);
    // Nested: pan-x intersected with pan-y leaves nothing.
    assert_eq!(action_at(&e, &mut p, 10.0, 310.0), TouchAction::NONE);
    // Inherited through ancestors: the child under `outer` is limited to pan-x.
    assert_eq!(action_at(&e, &mut p, 10.0, 365.0), TouchAction::PAN_X);
    // display:contents ancestors still apply.
    assert_eq!(action_at(&e, &mut p, 210.0, 10.0), TouchAction::NONE);
    assert!(e.uses_touch_action(&p));
}

#[test]
fn uses_touch_action_is_false_without_declarations() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<div id=a style="touch-action:auto">x</div>"#);
    assert!(!e.uses_touch_action(&p));
    eval(&e, &mut p, "a.style.touchAction = 'none'");
    e.tick(&mut p);
    let _ = start(&e, &mut p, 5.0, 5.0);
    assert!(e.uses_touch_action(&p));
}

#[test]
fn hover_state_only_in_compat_mode() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<style>#a:hover{background:red}</style><div id=a style="position:absolute;left:0;top:0;width:50px;height:50px"></div>@@LOGGER@@
      <script>record(a, ['pointerover','pointermove','mouseover','mousemove','mouseout','pointerout']);</script>"#));
    e.pointer_move(&mut p, 10.0, 10.0, M);
    e.pointer_leave(&mut p, M);
    assert_eq!(eval(&e, &mut p, "log.length"), "0");
    assert!(p.pointer.hover.is_none());
}

#[test]
fn desktop_mode_is_unchanged() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<button id=b style="position:absolute;left:0;top:0;width:100px;height:50px">go</button>@@LOGGER@@
      <script>record(b, [...ALL_POINTER.filter(t => !t.includes('capture')), 'mousedown', 'mouseup', 'click']);</script>"#));
    p.pointer.touch_compat = false;
    let up = e.click_at(&mut p, 10.0, 10.0, M);
    assert!(up.clicked.is_some());
    assert_eq!(eval(&e, &mut p, "log.join(',')"),
        "pointerover,pointerenter,pointermove,pointerdown,mousedown,pointerup,mouseup,click");
}

#[test]
fn iframe_sequence_goes_to_the_frame_document_with_frame_local_coordinates() {
    let mut e = engine();
    let mut p = load(&mut e, r#"
      <iframe id=frame style="position:absolute;left:100px;top:50px;border:0;width:200px;height:200px"
        srcdoc="<!doctype html><body style='margin:0'><div id=inner style='width:200px;height:200px;touch-action:pan-y'></div><script>
          window.log = [];
          for (const t of ['pointerdown','pointermove','pointerup','touchstart','touchmove','touchend']) inner.addEventListener(t, ev => { const c = ev.changedTouches ? ev.changedTouches[0] : ev; log.push(ev.type + ':' + c.clientX + ',' + c.clientY + ':' + (ev.pointerType || c.target.id)); });
          document.title = 'ready';
        </script>"></iframe>
      <div id=outside style="position:absolute;left:0;top:0;width:50px;height:50px"></div>"#);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while p.frames_loading() && std::time::Instant::now() < deadline {
        e.tick(&mut p);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(!p.frames_loading());
    let frame = p.doc.element_by_id("frame").unwrap();
    let s = start(&e, &mut p, 130.0, 80.0);
    assert_eq!(s.target, Some(frame));
    assert_eq!(s.touch_action, TouchAction::PAN_Y);
    // The finger leaves the frame; the sequence still belongs to it.
    mv(&e, &mut p, 20.0, 20.0);
    end(&e, &mut p, 20.0, 20.0);
    let title = eval(&e, &mut p, "frame.contentWindow.log.join('|')");
    let first = title.split('|').next().unwrap();
    assert_eq!(first, "pointerdown:30,30:touch");
    assert!(title.contains("touchstart:30,30:inner"), "{title}");
    assert!(title.contains("touchmove:-80,-30:inner"), "{title}");
    assert!(title.contains("touchend:-80,-30:inner"), "{title}");
    assert!(e.touch_listeners(&p).1);
    assert!(e.uses_touch_action(&p));
}

#[test]
fn boundary_events_after_pointerup_report_no_buttons() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<div id=d style="position:absolute;left:0;top:0;width:300px;height:300px"></div>@@LOGGER@@
      <script>for (const t of ['pointerup','lostpointercapture','pointerout','pointerleave','pointerdown']) d.addEventListener(t, ev => log.push(ev.type + ':' + ev.buttons));</script>"#));
    start(&e, &mut p, 10.0, 10.0);
    end(&e, &mut p, 10.0, 10.0);
    assert_eq!(eval(&e, &mut p, "log.join(',')"), "pointerdown:1,pointerup:0,lostpointercapture:0,pointerout:0,pointerleave:0");
}

#[test]
fn touch_idl_surface_is_on_the_prototypes() {
    let mut e = engine();
    let mut p = load(&mut e, "<div id=a></div>");
    let js = r#"(() => {
      const names = ['touches', 'targetTouches', 'changedTouches', 'ctrlKey', 'altKey'].map(k => Object.getOwnPropertyDescriptor(TouchEvent.prototype, k).get.name);
      const t = new Touch({identifier: 1, target: a, altitudeAngle: 0.1});
      return [names.join('/'), Object.getOwnPropertyDescriptor(Touch.prototype, 'identifier').get.name,
        t.altitudeAngle === Math.fround(0.1), typeof new TouchEvent('x').getModifierState, new TouchEvent('x').hasOwnProperty('touches')].join(',');
    })()"#;
    assert_eq!(eval(&e, &mut p, js), "get touches/get targetTouches/get changedTouches/get ctrlKey/get altKey,get identifier,true,function,false");
}

#[test]
fn compatibility_mouse_move_precedes_the_button_press() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<div id=d style="width:100px;height:50px"></div>@@LOGGER@@
      <script>record(d, ['mouseover','mouseenter','mousemove','mousedown','mouseup','click'], ev => ':' + ev.buttons);</script>"#));
    start(&e, &mut p, 10.0, 10.0);
    end(&e, &mut p, 10.0, 10.0);
    compat_tap(&e, &mut p, 10.0, 10.0);
    assert_eq!(eval(&e, &mut p, "log.join(',')"), "mouseover:0,mouseenter:0,mousemove:0,mousedown:1,mouseup:0,click:0");
}

#[test]
fn compat_click_is_a_touch_pointer_event() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<button id=b style="position:absolute;left:0;top:0;width:100px;height:50px">go</button>@@LOGGER@@
      <script>b.addEventListener('click', ev => log.push([ev instanceof PointerEvent, ev.pointerType, ev.pointerId, ev.detail, ev.buttons].join(':')));</script>"#));
    start(&e, &mut p, 10.0, 10.0);
    end(&e, &mut p, 10.0, 10.0);
    compat_tap(&e, &mut p, 10.0, 10.0);
    assert_eq!(eval(&e, &mut p, "log.join(',')"), "true:touch:2:1:0");
}

#[test]
fn cancelled_pointerdown_suppresses_compat_mousedown_but_not_click() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<button id=b style="position:absolute;left:0;top:0;width:100px;height:50px">go</button>@@LOGGER@@
      <script>record(b, ['mouseover','mousemove','mousedown','mouseup','click']);
      b.addEventListener('pointerdown', ev => ev.preventDefault());</script>"#));
    start(&e, &mut p, 10.0, 10.0);
    end(&e, &mut p, 10.0, 10.0);
    let up = compat_tap(&e, &mut p, 10.0, 10.0);
    assert!(up.clicked.is_some());
    assert_eq!(eval(&e, &mut p, "log.join(',')"), "click");
}

#[test]
fn a_tap_does_not_leave_a_hovering_mouse_for_layout_to_refresh() {
    let mut e = engine();
    let mut p = load(&mut e, r#"
        <div id=box style="width:160px;height:120px"></div>
        <script>
        window.seen = [];
        const box = document.getElementById("box");
        for (const type of ["mouseover", "mouseout", "mouseenter", "mouseleave"]) {
            box.addEventListener(type, ev => seen.push(ev.type + "-" + ev.target.id));
        }
        box.onmouseup = () => {
            if (!box.firstChild) box.innerHTML = '<div id=child style="width:160px;height:120px"></div>';
        };
        </script>"#);
    start(&e, &mut p, 20.0, 20.0);
    end(&e, &mut p, 20.0, 20.0);
    compat_tap(&e, &mut p, 20.0, 20.0);
    // A mixed-input embedder may enable compatibility mode just for the tap.
    p.pointer.touch_compat = false;
    e.tick(&mut p);
    e.tick(&mut p);
    assert_eq!(eval(&e, &mut p, "seen.join(',')"), "mouseover-box,mouseenter-box");
    p.pointer.touch_compat = true;
    start(&e, &mut p, 20.0, 20.0);
    end(&e, &mut p, 20.0, 20.0);
    compat_tap(&e, &mut p, 20.0, 20.0);
    assert_eq!(eval(&e, &mut p, "seen.join(',')"), "mouseover-box,mouseenter-box,mouseout-box,mouseover-child");
}

// Several fingers.

fn finger(e: &Engine, p: &mut Page, phase: TouchPhase, id: u32, x: f32, y: f32) -> rabbithole_engine::TouchResult {
    e.touch(p, phase, id, x, y, M, true)
}

const TWO_BOXES: &str = r#"<div id=a style="position:absolute;left:0;top:0;width:100px;height:100px"></div>
    <div id=b style="position:absolute;left:200px;top:0;width:100px;height:100px"></div>@@LOGGER@@"#;

#[test]
fn two_fingers_carry_touch_lists_and_their_own_pointers() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(&format!(r#"{TWO_BOXES}
      <script>
      const ids = list => Array.from(list, t => t.identifier + t.target.id + '@' + t.clientX).join('+');
      for (const type of ALL_TOUCH) document.addEventListener(type, ev =>
        log.push([ev.type, ev.target.id, ids(ev.touches), ids(ev.targetTouches), ids(ev.changedTouches)].join(' ')), {{passive: true}});
      for (const type of ['pointerdown', 'pointermove', 'pointerup']) document.addEventListener(type, ev =>
        log.push([ev.type, ev.target.id, ev.pointerId, ev.isPrimary].join(' ')));
      </script>"#)));
    finger(&e, &mut p, TouchPhase::Start, 0, 10.0, 10.0);
    finger(&e, &mut p, TouchPhase::Start, 1, 210.0, 10.0);
    finger(&e, &mut p, TouchPhase::Move, 0, 20.0, 10.0);
    finger(&e, &mut p, TouchPhase::End, 0, 20.0, 10.0);
    finger(&e, &mut p, TouchPhase::Move, 1, 220.0, 10.0);
    // A finger that goes down while another is still down is not primary.
    finger(&e, &mut p, TouchPhase::Start, 0, 30.0, 10.0);
    finger(&e, &mut p, TouchPhase::Cancel, 1, 220.0, 10.0);
    finger(&e, &mut p, TouchPhase::End, 0, 30.0, 10.0);
    assert_eq!(eval(&e, &mut p, "log.join('|')"), concat!(
        "pointerdown a 2 true|touchstart a 0a@10 0a@10 0a@10|",
        "pointerdown b 3 false|touchstart b 0a@10+1b@210 1b@210 1b@210|",
        "pointermove a 2 true|touchmove a 0a@20+1b@210 0a@20 0a@20|",
        "pointerup a 2 true|touchend a 1b@210  0a@20|",
        "pointermove b 3 false|touchmove b 1b@220 1b@220 1b@220|",
        "pointerdown a 2 false|touchstart a 1b@220+0a@30 0a@30 0a@30|",
        "touchcancel b 0a@30  1b@220|",
        "pointerup a 2 false|touchend a   0a@30",
    ));
}

#[test]
fn second_finger_reports_its_own_touch_action_and_cancellation() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(&format!(r#"{TWO_BOXES}
      <script>
      b.style.touchAction = 'none';
      document.getElementById('a').addEventListener('touchmove', ev => {{ if (ev.touches.length > 1) ev.preventDefault(); }}, {{passive: false}});
      record(a, ['pointercancel', 'touchmove']);
      record(b, ['pointercancel', 'touchmove']);
      </script>"#)));
    e.tick(&mut p);
    assert_eq!(finger(&e, &mut p, TouchPhase::Start, 0, 10.0, 10.0).touch_action, TouchAction::AUTO);
    assert!(!finger(&e, &mut p, TouchPhase::Move, 0, 12.0, 10.0).prevented);
    assert_eq!(finger(&e, &mut p, TouchPhase::Start, 1, 210.0, 10.0).touch_action, TouchAction::NONE);
    assert!(finger(&e, &mut p, TouchPhase::Move, 0, 14.0, 10.0).prevented);
    // The browser takes the gesture: each finger's pointer is cancelled.
    e.touch_pointer_cancel(&mut p, 0, M);
    e.touch_pointer_cancel(&mut p, 1, M);
    assert!(!finger(&e, &mut p, TouchPhase::Move, 0, 40.0, 10.0).prevented);
    assert_eq!(eval(&e, &mut p, "log.join(',')"), "touchmove,touchmove,pointercancel,pointercancel,touchmove");
}

#[test]
fn each_finger_captures_on_its_own() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(&format!(r#"{TWO_BOXES}
      <div id=c style="position:absolute;left:0;top:200px;width:300px;height:100px"></div>
      <script>
      window.has = () => [a.hasPointerCapture(2), c.hasPointerCapture(2), b.hasPointerCapture(3), c.hasPointerCapture(3)].join();
      for (const el of [a, b, c]) record(el, ['gotpointercapture', 'lostpointercapture', 'pointermove'], ev => ':' + el.id + ev.pointerId);
      </script>"#)));
    finger(&e, &mut p, TouchPhase::Start, 0, 10.0, 10.0);
    finger(&e, &mut p, TouchPhase::Start, 1, 210.0, 10.0);
    // Both captured implicitly, whichever stepped last.
    assert_eq!(eval(&e, &mut p, "has()"), "true,false,true,false");
    finger(&e, &mut p, TouchPhase::Move, 0, 10.0, 210.0);
    finger(&e, &mut p, TouchPhase::Move, 1, 210.0, 210.0);
    // Move the capture of the finger that did not step last.
    eval(&e, &mut p, "c.setPointerCapture(2)");
    assert_eq!(eval(&e, &mut p, "has()"), "false,true,true,false");
    finger(&e, &mut p, TouchPhase::Move, 1, 211.0, 210.0);
    finger(&e, &mut p, TouchPhase::Move, 0, 11.0, 210.0);
    eval(&e, &mut p, "c.releasePointerCapture(2)");
    finger(&e, &mut p, TouchPhase::End, 1, 211.0, 210.0);
    finger(&e, &mut p, TouchPhase::Move, 0, 12.0, 210.0);
    assert_eq!(eval(&e, &mut p, "log.join(',')"), concat!(
        "gotpointercapture:a2,pointermove:a2,gotpointercapture:b3,pointermove:b3,pointermove:b3,",
        "lostpointercapture:a2,gotpointercapture:c2,pointermove:c2,lostpointercapture:b3,",
        "lostpointercapture:c2,pointermove:c2",
    ));
}

#[test]
fn a_second_finger_leaves_the_tap_of_the_next_touch_alone() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<button id=b style="position:absolute;left:0;top:0;width:100px;height:50px">go</button>
      <div id=pad style="position:absolute;left:0;top:100px;width:100px;height:100px"></div>@@LOGGER@@
      <script>pad.addEventListener('touchstart', ev => ev.preventDefault(), {passive: false});
      b.addEventListener('click', ev => log.push(ev.pointerId + ':' + ev.isPrimary));</script>"#));
    // The primary finger's tap is cancelled, a second one comes and goes,
    // and no compatibility events follow: the gesture was not a tap.
    finger(&e, &mut p, TouchPhase::Start, 0, 10.0, 150.0);
    finger(&e, &mut p, TouchPhase::Start, 1, 10.0, 10.0);
    finger(&e, &mut p, TouchPhase::End, 0, 10.0, 150.0);
    finger(&e, &mut p, TouchPhase::End, 1, 10.0, 10.0);
    finger(&e, &mut p, TouchPhase::Start, 4, 10.0, 10.0);
    finger(&e, &mut p, TouchPhase::End, 4, 10.0, 10.0);
    compat_tap(&e, &mut p, 10.0, 10.0);
    assert_eq!(eval(&e, &mut p, "log.join(',')"), "6:true");
}

// Pinch zoom limits and `window.visualViewport`.

#[test]
fn viewport_meta_limits_the_pinch_zoom() {
    let mut e = engine();
    e.viewport_meta = Some(1.0);
    let mut p = load(&mut e, "");
    assert_eq!(e.pinch_zoom_limits(&p).max, 5.0);
    eval(&e, &mut p, "window.m = document.head.appendChild(document.createElement('meta')); m.name = 'Viewport'");
    for (content, max) in [
        ("", 5.0),
        ("width=device-width, initial-scale=1", 5.0),
        ("user-scalable=no", 1.0),
        ("USER-SCALABLE = 0", 1.0),
        ("user-scalable=-0.5", 1.0),
        ("user-scalable=what", 1.0),
        ("user-scalable=yes", 5.0),
        ("user-scalable=-1", 5.0),
        ("user-scalable=device-width", 5.0),
        ("width=device-width;maximum-scale=1.0;user-scalable=1", 1.0),
        ("maximum-scale=2.5x", 2.5),
        ("maximum-scale\t=\n3 minimum-scale=1", 3.0),
        ("maximum-scale=20", 10.0),
        ("maximum-scale=0.5", 1.0),
        ("maximum-scale=yes", 1.0),
        ("maximum-scale=no", 1.0),
        ("maximum-scale=big", 1.0),
        ("maximum-scale=device-height", 10.0),
        ("maximum-scale=-1", 5.0),
        ("maximum-scale=2, minimum-scale=3", 3.0),
        ("minimum-scale=8", 8.0),
        ("maximum-scale=2, maximum-scale=4", 4.0),
        ("maximum-scale=4, user-scalable=no", 1.0),
    ] {
        eval(&e, &mut p, &format!("m.content = {content:?}"));
        assert_eq!(e.pinch_zoom_limits(&p).max, max, "{content}");
    }
    // The last one in the document counts, one without content does not.
    eval(&e, &mut p, "m.content = 'maximum-scale=2'; window.n = document.body.appendChild(document.createElement('meta')); n.name = 'viewport'");
    assert_eq!(e.pinch_zoom_limits(&p).max, 2.0);
    eval(&e, &mut p, "n.content = 'maximum-scale=3'");
    assert_eq!(e.pinch_zoom_limits(&p).max, 3.0);
    eval(&e, &mut p, "n.remove()");
    assert_eq!(e.pinch_zoom_limits(&p).max, 2.0);
    eval(&e, &mut p, "m.remove()");
    assert_eq!(e.pinch_zoom_limits(&p).max, 5.0);
}

/// What Chrome opens such pages with, as measured with a phone's viewport.
#[test]
fn a_page_opens_at_its_initial_scale_within_its_limits() {
    let mut e = engine();
    // A desktop does not ask it.
    let p = load(&mut e, "<meta name=viewport content='width=device-width,minimum-scale=2'><p>x");
    assert_eq!(e.pinch_zoom_limits(&p), Default::default());
    assert_eq!(eval(&e, &mut { p }, "innerWidth"), "800");
    e.viewport_meta = Some(1.0);
    for (content, min, max, initial) in [
        ("width=device-width", 1.0, 5.0, 1.0),
        ("width=device-width,initial-scale=2", 1.0, 5.0, 2.0),
        ("width=device-width,minimum-scale=2", 2.0, 5.0, 2.0),
        ("width=device-width,initial-scale=1,minimum-scale=2", 2.0, 5.0, 2.0),
        ("width=device-width,initial-scale=8", 1.0, 5.0, 5.0),
        ("width=device-width,initial-scale=2,maximum-scale=1", 1.0, 1.0, 1.0),
        ("width=device-width,initial-scale=2,user-scalable=no", 2.0, 2.0, 2.0),
        ("width=device-width,initial-scale=0.5", 1.0, 5.0, 1.0),
        // Laid out half as wide: the scales are of that.
        ("initial-scale=2", 1.0, 2.5, 1.0),
        ("initial-scale=2,user-scalable=no", 1.0, 1.0, 1.0),
        // A layout of another width, which there is not.
        ("width=600,initial-scale=2", 1.0, 5.0, 1.0),
    ] {
        let p = load(&mut e, &format!("<meta name=viewport content='{content}'><p>x"));
        let l = e.pinch_zoom_limits(&p);
        assert_eq!((l.min, l.max, l.initial), (min, max, initial), "{content}");
    }
    for (content, for_phones) in [("", false), ("width=device-width", true), ("width=device-width,initial-scale=1", true), ("width=device-width,initial-scale=0.5", false), ("initial-scale=1", true), ("width=600", false), ("user-scalable=yes", false)] {
        let p = load(&mut e, &format!("<meta name=viewport content='{content}'><p>x"));
        assert_eq!(e.pinch_zoom_limits(&p).for_phones, for_phones, "{content}");
    }
}

#[test]
fn a_page_without_a_width_is_laid_out_as_its_initial_scale_says() {
    let mut e = engine();
    e.viewport_meta = Some(1.0);
    for (content, layout) in [("", 1.0), ("initial-scale=1", 1.0), ("initial-scale=2", 2.0), ("initial-scale=0.5", 1.0), ("minimum-scale=2", 1.0), ("initial-scale=1,minimum-scale=2", 2.0),
        ("initial-scale=3,maximum-scale=2", 2.0), ("initial-scale=2,width=device-width", 1.0), ("initial-scale=2,height=device-height", 1.0)] {
        let p = load(&mut e, &format!("<meta name=viewport content='{content}'><p>x"));
        assert_eq!(e.pinch_zoom_limits(&p).layout, layout, "{content}");
    }
}

/// Chrome's numbers for a phone's screen of 360x640.
#[test]
fn inner_width_is_that_of_the_page_zoomed_out() {
    let mut e = engine();
    let ask = "[innerWidth, innerHeight, document.documentElement.clientWidth, matchMedia('(width: 800px)').matches].join()";
    for (content, zoom, inner) in [("minimum-scale=2", 2.0, "400,300,800,true"), ("initial-scale=2,user-scalable=no", 2.0, "400,300,800,true"), ("initial-scale=2", 2.0, "800,600,800,true"), ("minimum-scale=0.5", 1.0, "800,600,800,true")] {
        e.viewport_meta = Some(1.0);
        let mut p = load(&mut e, &format!("<meta name=viewport content='width=device-width,{content}'><p>x"));
        e.set_visual_viewport(&mut p, zoom, 0.0, 0.0);
        assert_eq!(eval(&e, &mut p, ask), inner, "{content}");
        e.set_visual_viewport(&mut p, 4.0, 0.0, 0.0);
        assert_eq!(eval(&e, &mut p, ask), inner, "{content}, zoomed in");
    }
    // The view is as narrow as the page asked: the scale tells.
    let mut p = load(&mut e, "<meta name=viewport content='initial-scale=2'><p>x");
    e.viewport_meta = Some(2.0);
    let vv = "[innerWidth, visualViewport.scale, visualViewport.width].join()";
    assert_eq!(eval(&e, &mut p, vv), "800,2,800");
    e.set_visual_viewport(&mut p, 2.0, 0.0, 0.0);
    assert_eq!(eval(&e, &mut p, vv), "800,4,400");
}

#[test]
fn visual_viewport_reports_the_zoom_and_only_its_own_events() {
    let mut e = engine();
    let mut p = load(&mut e, &with_logger(r#"<div style="height:2000px"></div>@@LOGGER@@
      <script>
      window.vv = () => { const v = visualViewport; return [v.scale, v.offsetLeft, v.offsetTop, v.pageLeft, v.pageTop, v.width, v.height, innerWidth, innerHeight, scrollY].join(); };
      for (const t of ['resize', 'scroll']) {
        visualViewport.addEventListener(t, () => log.push('vv ' + t + ' ' + visualViewport.scale));
        addEventListener(t, () => log.push('window ' + t));
      }
      </script>"#));
    e.set_page_scroll(&mut p, 0.0, 100.0);
    assert_eq!(eval(&e, &mut p, "vv()"), "1,0,0,0,100,800,600,800,600,100");
    eval(&e, &mut p, "log.length = 0");
    e.set_visual_viewport(&mut p, 3.0, 10.5, 20.0);
    assert_eq!(eval(&e, &mut p, "vv()"), "3,10.5,20,10.5,120,266.6666666666667,200,800,600,100");
    assert_eq!(eval(&e, &mut p, "log.join()"), "vv resize 3,vv scroll 3");
    eval(&e, &mut p, "log.length = 0");
    e.set_visual_viewport(&mut p, 3.0, 10.5, 20.0);
    e.set_visual_viewport(&mut p, 3.0, 11.0, 20.0);
    e.set_visual_viewport(&mut p, 2.0, 11.0, 20.0);
    assert_eq!(eval(&e, &mut p, "log.join()"), "vv scroll 3,vv resize 2");
    eval(&e, &mut p, "log.length = 0");
    e.set_visual_viewport(&mut p, 1.0, 0.0, 0.0);
    assert_eq!(eval(&e, &mut p, "vv()"), "1,0,0,0,100,800,600,800,600,100");
    assert_eq!(eval(&e, &mut p, "log.join()"), "vv resize 1,vv scroll 1");
}

fn phone_response(e: &mut Engine, mime: &str, body: &str) -> rabbithole_engine::LoadedPage {
    use rabbithole_engine::{net::Response, PhoneViewport};
    e.viewport_meta = Some(1.0);
    e.set_device_pixel_ratio(2.5);
    e.set_screen_size(Some((360.0, 720.0)));
    e.loader.load_images = false;
    let mut loader = e.loader.clone();
    let phone = PhoneViewport { width: 900, height: 1600, device_scale: 2.5, screen: e.screen_size };
    loader.phone_viewport = Some(phone);
    loader.load_response(Response {
        from: None,
        url: Url::parse("https://example.test/page").unwrap(),
        opaque: false, status: 200, content_type: mime.into(), charset: None,
        body: body.as_bytes().to_vec(), headers: Vec::new(), status_text: None,
    }, phone.layout(false, 1.0).viewport)
}

const PHONE_AREA: Viewport = Viewport { width: 360.0, height: 640.0 };

fn phone_page(e: &mut Engine, body: &str) -> Page {
    let loaded = phone_response(e, "text/html", &format!("<!doctype html>{body}"));
    e.build_page(loaded, PHONE_AREA)
}

#[test]
fn desktop_layout_is_used_for_discovery_css_the_first_script_and_pinch() {
    let mut e = engine();
    let mut p = phone_page(&mut e, r#"
        <style>#probe{width:3px}@media (width:980px) and (device-width:360px){#probe{width:50vw}}</style>
        <div id=probe></div><script>
        window.readSize = () => [innerWidth,innerHeight,document.documentElement.clientWidth,
          window.visualViewport.width, Math.round(visualViewport.scale*980),
          devicePixelRatio, screen.width, screen.height, matchMedia('(width:980px)').matches,
          document.getElementById('probe').offsetWidth].join();
        window.first = readSize();
        </script>"#);
    assert!(p.wide_viewport());
    assert_eq!(p.viewport.width, 980.0);
    assert_eq!(eval(&e, &mut p, "Math.round(visualViewport.height*10)"), "17422");
    assert_eq!(eval(&e, &mut p, "first"), "980,1743,980,980,360,2.5,360,720,true,490");
    e.set_visual_viewport(&mut p, 2.0, 100.0, 50.0);
    assert_eq!(eval(&e, &mut p, "readSize()"), "980,1743,980,490,720,2.5,360,720,true,490");
    let loaded = phone_response(&mut e, "text/html; charset=utf-8", "<p>text");
    assert_eq!(loaded.viewport.width, 980.0);
    let loaded = phone_response(&mut e, "TEXT/HTML; charset=utf-8", "<title>HTML</title>");
    assert_eq!(loaded.viewport.width, 980.0);
    assert_eq!(loaded.title, "HTML");
}

/// A script ahead of the viewport tag used to lay the page out, and ask for
/// its images, at the desktop width before it ran. Now the work is that of
/// the same page with the tag first. The script still sees no tag.
#[test]
fn a_script_ahead_of_the_viewport_tag_costs_no_second_layout_and_no_more_images() {
    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAABQAAAAKCAIAAAA7N+mxAAAAFUlEQVR4nGP4z8BANiJf56jmEaMZADFExzl02osRAAAAAElFTkSuQmCC";
    let body: String = (0..90).map(|i| format!(
        "<article><img src='data:image/png;base64,{PNG}#{i}' width=400 height=260 loading=lazy><p>Text</article>")).collect();
    let style = "<style>body{margin:0}main{display:grid;grid-template-columns:repeat(auto-fill,minmax(220px,1fr))}
        img{width:100%;height:auto;display:block}</style>";
    let meta = "<meta name=viewport content='width=device-width'>";
    let work = |head: String| {
        let mut e = engine();
        let loaded = phone_response(&mut e, "text/html", &format!("<!doctype html>{head}{style}<main>{body}</main>"));
        e.loader.load_images = true;
        let mut p = e.build_page_unscripted(loaded, PHONE_AREA);
        let first = (p.viewport, p.wide_viewport());
        e.finish_page_load(&mut p);
        let s = &p.incr.stats;
        let passes = (s.style_full, s.layout_full, s.layout_incremental);
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while p.images_in_flight() > 0 {
            assert!(std::time::Instant::now() < end, "images still on their way");
            e.tick(&mut p);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        e.tick(&mut p);
        assert_eq!(p.viewport, PHONE_AREA);
        (first, p.images.len(), passes, eval(&e, &mut p, "window.seen"))
    };
    let tag_first = work(format!("{meta}<script>window.seen=0;addEventListener('load',()=>0)</script>"));
    let script_first = work(format!("<script>window.seen=0;addEventListener('load',()=>0)</script>{meta}"));
    assert_eq!(tag_first.0, (PHONE_AREA, false));
    assert!((1..30).contains(&tag_first.1), "{tag_first:?}");
    assert_eq!(script_first, tag_first);
    // One that measures is answered as in a parser that has not come to the
    // tag, and asks for no other images.
    let measures = work(format!("<script>window.seen=innerWidth+','+document.documentElement.offsetWidth</script>{meta}"));
    assert_eq!((measures.0, measures.1, measures.3.as_str()), (tag_first.0, tag_first.1, "980,980"));
}

#[test]
fn parser_viewport_follows_blocking_scripts_and_their_own_insertions() {
    let mut e = engine();
    let mut p = phone_page(&mut e, r#"
        <style>#probe{width:3px}@media (width:980px){#probe{width:50vw}}</style>
        <div id=probe></div><script>
        window.sample = () => [innerWidth, Math.round(visualViewport.scale*980),
            matchMedia('(width:980px)').matches, document.getElementById('probe').offsetWidth].join();
        window.startSize = sample();
        let added = document.createElement('meta');
        added.name = 'viewport'; added.content = 'width=device-width';
        document.head.appendChild(added);
        window.insertSize = sample();
        added.remove();
        window.removedSize = sample();
        </script>
        <meta name=viewport content="initial-scale=2">
        <script>window.laterSize = sample();</script>
        <meta name=viewport content="width=device-width">"#);
    assert_eq!(eval(&e, &mut p, "startSize"), "980,360,true,490");
    assert_eq!(eval(&e, &mut p, "insertSize"), "360,980,false,3");
    assert_eq!(eval(&e, &mut p, "removedSize"), "980,360,true,490");
    assert_eq!(eval(&e, &mut p, "laterSize"), "180,1960,false,3");
    assert_eq!(eval(&e, &mut p, "sample()"), "360,980,false,3");
    assert_eq!(p.viewport, PHONE_AREA);

    // Check the linear tree walk as well as the cache of a few candidates.
    let many = "<meta name=viewport content='initial-scale=2'>".repeat(10);
    let mut p = phone_page(&mut e, &format!(
        "{many}<script>window.earlyWidth=innerWidth</script><meta name=viewport content='width=device-width'>"
    ));
    assert_eq!(eval(&e, &mut p, "earlyWidth"), "180");
    assert_eq!(p.viewport, PHONE_AREA);
}

#[test]
fn late_viewport_tags_are_read_in_tree_order_even_within_one_script() {
    let mut e = engine();
    let mut p = phone_page(&mut e, r#"<style>div{width:100vw}</style><div id=box></div>"#);
    let read = r#"
        window.size = () => [innerWidth,Math.round(visualViewport.scale*980),
            matchMedia('(width:980px)').matches,document.getElementById('box').offsetWidth].join();
        window.m = document.createElement('meta');
        m.name='VIEWPORT'; m.content='width=device-width'; size()
    "#;
    let wide = "980,360,true,980";
    let narrow = "360,980,false,360";
    assert_eq!(eval(&e, &mut p, read), wide, "detached");
    assert_eq!(eval(&e, &mut p, "document.head.appendChild(m); size()"), narrow);
    assert_eq!(eval(&e, &mut p, "m.content='initial-scale=2'; size()"), "180,1960,false,180");
    assert_eq!(eval(&e, &mut p, "window.n=m.cloneNode(true); n.content='width=600'; document.body.appendChild(n); size()"), narrow);
    assert_eq!(eval(&e, &mut p, "document.head.insertBefore(n,m); size()"), "180,1960,false,180");
    assert_eq!(eval(&e, &mut p, "m.name='other'; size()"), narrow);
    assert_eq!(eval(&e, &mut p, "n.remove(); size()"), wide);
    assert!(p.wide_viewport());
}

#[test]
fn only_missing_viewport_tags_select_the_wide_default() {
    let mut e = engine();
    for (meta, width) in [
        ("<meta name=viewport>", 360.0),
        ("<meta name=Viewport content=''>", 360.0),
        ("<meta name=viewport content='unknown=1'>", 360.0),
        ("<meta name=viewport content='width=600,initial-scale=2'>", 360.0),
        ("<meta name=viewport content='initial-scale=0.5'>", 360.0),
        ("<meta name=viewport content='initial-scale=2'>", 180.0),
        ("<meta name=viewport content='width=device-width'>", 360.0),
        ("<meta name=description content='viewport'>", 980.0),
        ("<template><meta name=viewport></template>", 980.0),
    ] {
        let p = phone_page(&mut e, &format!("{meta}<p>text"));
        assert_eq!(p.viewport.width, width, "{meta}");
        assert_eq!(p.wide_viewport(), width == 980.0, "{meta}");
    }
}

#[test]
fn other_media_internal_documents_and_desktop_keep_their_own_viewport() {
    let mut e = engine();
    for mime in ["text/plain", "application/json", "image/png", "image/svg+xml"] {
        let loaded = phone_response(&mut e, mime, "<svg/>");
        assert_eq!(loaded.viewport, PHONE_AREA, "{mime}");
        let p = e.build_page_unscripted(loaded, PHONE_AREA);
        assert!(p.phone_layout().is_none(), "{mime}");
        assert_eq!(p.viewport, PHONE_AREA);
    }
    for address in ["about:home", "about:blank", "about:reader", "https://example.test/error"] {
        let p = e.load_html("<p>generated", Url::parse(address).unwrap(), PHONE_AREA);
        assert!(p.phone_layout().is_none());
        assert_eq!(p.viewport, PHONE_AREA);
    }
    let loaded = phone_response(&mut e, "text/html", "<p>page");
    e.viewport_meta = None;
    let mut p = e.build_page(loaded, PHONE_AREA);
    assert!(!p.wide_viewport());
    assert_eq!(eval(&e, &mut p, "innerWidth+' '+visualViewport.scale"), "360 1");
}

/// Measure the runs actually laid out, including the line breaks resulting
/// from the used font size. The style tree keeps its original CSS lengths.
fn paragraph(page: &Page, id: &str) -> (f32, usize, f32) {
    use rabbithole_engine::layout::tree::FragmentKind;
    let node = page.doc.element_by_id(id).unwrap();
    let b = page.layout.box_of(&page.doc, node).unwrap();
    let size = b.lines.iter().flat_map(|line| &line.fragments).find_map(|f| match &f.kind {
        FragmentKind::Text { size, .. } => Some(*size),
        _ => None,
    }).unwrap_or_else(|| panic!("no text in {id}"));
    (size, b.lines.len(), b.rect.h)
}

#[test]
fn phone_text_autosizing_wraps_prose_and_respects_the_authors_opt_out() {
    let mut e = engine();
    let text = "A paragraph of ordinary text with enough words to fill several lines. ".repeat(10);
    let mut p = phone_page(&mut e, &format!(r#"
        <style>body,p{{margin:0;font:16px/21px sans-serif}} #column{{width:690px}}
        #off{{text-size-adjust:none}} #fixed{{height:80px}}
        #narrow{{width:240px}} #small{{-webkit-text-size-adjust:100%}}
        #percent{{text-size-adjust:150%}}</style>
        <p id=wide>{text}</p><p id=off>{text}</p><p id=column>{text}</p>
        <p id=narrow>{text}</p><p id=small>{text}</p><p id=percent>{text}</p>
        <p id=short>Short label</p><nav><p id=links>{text}</p></nav>
        <p id=fixed>{text}</p><div style="max-height:140px"><p id=limited>{text}</p></div>"#));
    let full = paragraph(&p, "wide");
    let off = paragraph(&p, "off");
    assert!((full.0 * 360.0 / 980.0 - 16.0).abs() < 0.1);
    assert!(full.1 > off.1 && full.2 > 2.0 * off.2, "{full:?} {off:?}");
    let column = paragraph(&p, "column").0;
    assert!(column > 16.0 && column < full.0 && column * 360.0 / 980.0 >= 11.99);
    for id in ["off", "narrow", "small", "short", "links", "limited", "fixed"] {
        assert_eq!(paragraph(&p, id).0, 16.0, "{id}");
    }
    assert_eq!(paragraph(&p, "percent").0, 24.0);
    e.check_layout_idempotent(&mut p).unwrap();
    e.check_incremental(&mut p).unwrap();
    // Inheritance and a fresh layout after a script write.
    eval(&e, &mut p, "document.body.style.setProperty('-webkit-text-size-adjust','none')");
    e.flush_layout(&mut p);
    assert_eq!(paragraph(&p, "wide"), off);
    eval(&e, &mut p, "document.body.removeAttribute('style')");
    e.flush_layout(&mut p);
    assert_eq!(paragraph(&p, "wide"), full);
}

#[test]
fn autosizing_tracks_the_fit_even_if_the_layout_viewport_is_unchanged() {
    use rabbithole_engine::PhoneViewport;
    let mut e = engine();
    let text = "Words separated by spaces in a long paragraph. ".repeat(18);
    let mut p = phone_page(&mut e, &format!("<style>body,p{{margin:0;font-size:16px}}</style><p id=para>{text}</p>"));
    let first = paragraph(&p, "para");
    let viewport = p.viewport;
    let larger = PhoneViewport { width: 1800, height: 3200, device_scale: 2.5, screen: None };
    p.resize_phone(Some(larger));
    e.relayout(&mut p, viewport);
    assert_eq!(p.viewport, viewport);
    let second = paragraph(&p, "para");
    assert!((first.0 - 2.0 * second.0).abs() < 0.01);
    // A pinch changes neither the lines nor the column width.
    e.set_visual_viewport(&mut p, 2.0, 0.0, 30.0);
    e.flush_layout(&mut p);
    assert_eq!(paragraph(&p, "para"), second);
    eval(&e, &mut p, "window.m=document.createElement('meta');m.name='viewport';document.head.appendChild(m)");
    e.flush_layout(&mut p);
    assert_eq!(paragraph(&p, "para").0, 16.0);
    eval(&e, &mut p, "m.remove()");
    e.flush_layout(&mut p);
    assert_eq!(paragraph(&p, "para"), second);
    e.check_incremental(&mut p).unwrap();
}

#[test]
fn a_phone_frame_measures_its_box_and_ignores_its_own_viewport_meta() {
    let mut e = engine();
    let mut p = phone_page(&mut e, r#"<iframe id=child style="border:0;width:300px;height:120px"
        srcdoc="<meta name=viewport content='initial-scale=2'><script>window.size=()=>[innerWidth,visualViewport.scale,devicePixelRatio].join()</script>"></iframe>"#);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while p.frames_loading() && std::time::Instant::now() < deadline {
        e.tick(&mut p);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    e.set_visual_viewport(&mut p, 3.0, 40.0, 50.0);
    assert_eq!(eval(&e, &mut p, "innerWidth+' '+child.contentWindow.size()"), "980 300,1,2.5");
}

#[test]
fn a_subframe_sees_no_pinch_zoom() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<iframe id=frame style="border:0;width:200px;height:100px"
      srcdoc="<script>window.vv = () => { const v = visualViewport; return [v.scale, v.offsetLeft, v.width, v.height].join(); };</script>"></iframe>"#);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while p.frames_loading() && std::time::Instant::now() < deadline {
        e.tick(&mut p);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    e.set_visual_viewport(&mut p, 2.0, 30.0, 40.0);
    assert_eq!(eval(&e, &mut p, "frame.contentWindow.vv()"), "1,0,200,100");
    assert_eq!(eval(&e, &mut p, "visualViewport.scale"), "2");
}

/// Sliders at y 0, 40... or side by side, 216px of track with 8px in at each end.
fn sliders(body: &str) -> (Engine, Page) {
    let mut e = engine();
    let p = load(&mut e, &format!("<style>input{{position:absolute;margin:0}}.h{{left:0;width:216px;height:20px}}.v{{top:0;width:20px;height:216px;writing-mode:vertical-lr}}</style>{body}\
        <script>window.log=[];for(const n of document.querySelectorAll('input'))for(const t of ['input','change'])n.addEventListener(t,()=>log.push(t+':'+n.value));\
        window.out=()=>log.splice(0).join(' ')</script>"));
    (e, p)
}

const PAN_ACROSS: TouchAction = TouchAction(TouchAction::PAN_Y.0 | TouchAction::PINCH.0);
const PAN_ALONG: TouchAction = TouchAction(TouchAction::PAN_X.0 | TouchAction::PINCH.0);

#[test]
fn a_finger_takes_the_thumb_of_a_slider_along() {
    let (e, mut p) = sliders("<input class=h type=range id=r max=10 value=5>");
    assert_eq!(start(&e, &mut p, 108.0, 10.0).touch_action, PAN_ACROSS);
    assert_eq!(eval(&e, &mut p, "out()"), "");
    // Too short a way to say where the finger goes.
    mv(&e, &mut p, 113.0, 10.0);
    assert_eq!(eval(&e, &mut p, "out()"), "");
    assert!(!mv(&e, &mut p, 148.0, 14.0).prevented);
    mv(&e, &mut p, 149.0, 14.0);
    // Once it holds the thumb it may leave the slider.
    mv(&e, &mut p, 168.0, 90.0);
    assert_eq!(eval(&e, &mut p, "out()"), "input:7 input:8");
    end(&e, &mut p, 168.0, 90.0);
    assert_eq!(eval(&e, &mut p, "out()"), "change:8");
    // Back where it was: nothing changed.
    start(&e, &mut p, 168.0, 10.0);
    mv(&e, &mut p, 68.0, 10.0);
    mv(&e, &mut p, 168.0, 10.0);
    end(&e, &mut p, 168.0, 10.0);
    assert_eq!(eval(&e, &mut p, "out()"), "input:3 input:8");
    // A tap goes on as a press.
    start(&e, &mut p, 28.0, 10.0);
    end(&e, &mut p, 28.0, 10.0);
    compat_tap(&e, &mut p, 28.0, 10.0);
    assert_eq!(eval(&e, &mut p, "out()"), "input:1 change:1");
}

#[test]
fn a_finger_across_a_slider_leaves_it_alone() {
    let (e, mut p) = sliders("<input class=h type=range id=r max=10 value=5>");
    start(&e, &mut p, 108.0, 10.0);
    mv(&e, &mut p, 110.0, 30.0);
    // (Also when it turns along the track later.)
    mv(&e, &mut p, 190.0, 30.0);
    end(&e, &mut p, 190.0, 30.0);
    start(&e, &mut p, 108.0, 10.0);
    mv(&e, &mut p, 110.0, 30.0);
    e.touch_pointer_cancel(&mut p, 0, M);
    e.touch(&mut p, TouchPhase::Move, 0, 190.0, 60.0, M, false);
    end(&e, &mut p, 190.0, 60.0);
    assert_eq!(eval(&e, &mut p, "out()+r.value"), "5");
}

#[test]
fn an_upright_slider_and_one_from_right_to_left_follow_the_finger() {
    let (e, mut p) = sliders("<input class=v type=range id=v style='left:0'><input class=v type=range id=u style='left:40px;direction:rtl'>\
        <input class=h type=range dir=rtl style='left:100px'>");
    for (x, value) in [(10.0, 75), (50.0, 25)] {
        assert_eq!(start(&e, &mut p, x, 108.0).touch_action, PAN_ALONG);
        mv(&e, &mut p, x + 3.0, 158.0);
        end(&e, &mut p, x + 3.0, 158.0);
        assert_eq!(eval(&e, &mut p, "out()"), format!("input:{value} change:{value}"), "at {x}");
        start(&e, &mut p, x, 108.0);
        mv(&e, &mut p, x + 30.0, 110.0);
        end(&e, &mut p, x + 30.0, 110.0);
        assert_eq!(eval(&e, &mut p, "out()"), "", "across, at {x}");
    }
    assert_eq!(start(&e, &mut p, 208.0, 10.0).touch_action, PAN_ACROSS);
    mv(&e, &mut p, 258.0, 10.0);
    end(&e, &mut p, 258.0, 10.0);
    assert_eq!(eval(&e, &mut p, "out()"), "input:25 change:25");
}

#[test]
fn a_disabled_or_cancelled_slider_stays() {
    let (e, mut p) = sliders("<input class=h type=range id=r><input class=h type=range id=off disabled style='top:40px'>");
    assert_eq!(start(&e, &mut p, 108.0, 50.0).touch_action, TouchAction::AUTO);
    mv(&e, &mut p, 168.0, 50.0);
    end(&e, &mut p, 168.0, 50.0);
    for event in ["touchstart", "touchmove"] {
        eval(&e, &mut p, &format!("r.on{event}=null;r.ontouchstart=null;r.addEventListener('{event}',e=>e.preventDefault(),{{passive:false,once:true}})"));
        start(&e, &mut p, 108.0, 10.0);
        mv(&e, &mut p, 168.0, 10.0);
        end(&e, &mut p, 168.0, 10.0);
        assert_eq!(eval(&e, &mut p, "out()+r.value+off.value"), "5050", "{event}");
    }
    // Disabled, or taken out of the page, while the finger holds it.
    eval(&e, &mut p, "r.addEventListener('input',()=>{r.disabled=true},{once:true})");
    start(&e, &mut p, 108.0, 10.0);
    mv(&e, &mut p, 158.0, 10.0);
    mv(&e, &mut p, 188.0, 10.0);
    end(&e, &mut p, 188.0, 10.0);
    assert_eq!(eval(&e, &mut p, "r.value"), "75");
    eval(&e, &mut p, "r.disabled=false;out();r.addEventListener('input',()=>r.remove(),{once:true})");
    start(&e, &mut p, 158.0, 10.0);
    mv(&e, &mut p, 108.0, 10.0);
    mv(&e, &mut p, 58.0, 10.0);
    end(&e, &mut p, 58.0, 10.0);
    assert_eq!(eval(&e, &mut p, "out()"), "input:50");
}

#[test]
fn a_slider_keeps_the_touch_action_of_the_page() {
    let (e, mut p) = sliders("<div style='touch-action:none'><input class=h type=range id=r></div>");
    assert!(e.uses_touch_action(&p));
    assert_eq!(start(&e, &mut p, 108.0, 10.0).touch_action, TouchAction::NONE);
    end(&e, &mut p, 108.0, 10.0);
    let (e, p) = sliders("<input class=h type=range>");
    assert!(e.uses_touch_action(&p));
    let (e, p) = sliders("<input class=h>");
    assert!(!e.uses_touch_action(&p));
}

#[test]
fn a_slider_in_a_frame_follows_the_finger() {
    let (e, mut p) = sliders("<iframe id=f style='position:absolute;left:100px;top:50px;border:0;width:300px;height:100px'\
        srcdoc=\"<body style='margin:0'><input id=r type=range style='margin:0;display:block;width:216px;height:20px'><script>\
        parent.seen=[];for(const t of ['input','change'])r.addEventListener(t,()=>parent.seen.push(t+':'+r.value))</script>\"></iframe>");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while p.frames_loading() && std::time::Instant::now() < deadline {
        e.tick(&mut p);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(start(&e, &mut p, 208.0, 60.0).touch_action, PAN_ACROSS);
    mv(&e, &mut p, 258.0, 60.0);
    end(&e, &mut p, 258.0, 60.0);
    assert_eq!(eval(&e, &mut p, "seen.join(' ')"), "input:75 change:75");
}
