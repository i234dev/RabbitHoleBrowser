//! The same-document View Transitions API against the real engine: the state
//! machine's phases, the duplicate name checks of the captures and the
//! `:active-view-transition` pseudo-classes.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};
use std::time::{Duration, Instant};

fn load(html: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    (e, page)
}

/// Run `js` (which sets `window.result` when done) and tick the page until it did.
fn run(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, &format!("window.result = undefined; {js}; 0"));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let _ = e.tick(page);
        let r = e.eval_in_page(page, "String(window.result)");
        if r.trim_matches('\'') != "undefined" || Instant::now() > deadline {
            return r.trim_matches(|c| c == '\'' || c == '"').to_string();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

const PAGE: &str = "<!doctype html><style>
  #a, #b { width: 50px; height: 50px; }
  #a { view-transition-name: card; }
  :root:active-view-transition { --vt: on; }
  :root:active-view-transition-type(slide) { --kind: slide; }
</style><div id=a></div><div id=b></div>";

#[test]
fn a_transition_with_unique_names_runs_and_finishes() {
    let (e, mut page) = load(PAGE);
    let r = run(&e, &mut page, r#"
        const log = [];
        const root = () => getComputedStyle(document.documentElement);
        log.push('before=' + root().getPropertyValue('--vt'));
        const t = document.startViewTransition({ update() { log.push('update=' + root().getPropertyValue('--vt') + '/' + root().getPropertyValue('--kind')); }, types: ['slide'] });
        t.finished.then(() => { log.push('after=' + root().getPropertyValue('--vt') + '/' + document.activeViewTransition); window.result = log.join(' '); });
    "#);
    assert_eq!(r, "before= update=on/slide after=/null");
}

#[test]
fn duplicate_names_in_the_old_state_skip_the_transition() {
    let (e, mut page) = load(PAGE);
    let r = run(&e, &mut page, r#"
        document.getElementById('b').style.viewTransitionName = 'card';
        const t = document.startViewTransition(() => {});
        t.ready.catch((x) => { window.result = x.name; });
    "#);
    assert_eq!(r, "InvalidStateError");
}

#[test]
fn duplicate_names_in_the_new_state_skip_the_transition() {
    let (e, mut page) = load(PAGE);
    let r = run(&e, &mut page, r#"
        const t = document.startViewTransition(() => { document.getElementById('b').style.viewTransitionName = 'card'; });
        t.ready.catch((x) => { window.result = x.name; });
    "#);
    assert_eq!(r, "InvalidStateError");
}

#[test]
fn elements_without_a_box_do_not_count_as_duplicates() {
    let (e, mut page) = load(PAGE);
    let r = run(&e, &mut page, r#"
        const b = document.getElementById('b');
        b.style.viewTransitionName = 'card';
        b.style.display = 'none';
        document.startViewTransition(() => {}).ready.then(() => { window.result = 'ready'; }, (x) => { window.result = x.name; });
    "#);
    assert_eq!(r, "ready");
}

#[test]
fn scoped_capture_disconnected_still_runs_callback_and_forwards_its_error() {
    let (e, mut page) = load(PAGE);
    let r = run(&e, &mut page, r#"
        const node = document.createElement('section');
        const error = new Error('callback');
        let calls = 0;
        const t = node.startViewTransition(() => { ++calls; throw error; });
        const before = [node.activeViewTransition === null, calls];
        Promise.all([t.ready.catch(e => e.name), t.updateCallbackDone.catch(e => e === error),
                     t.finished.catch(e => e === error)])
          .then(x => result = [...before, ...x, calls].join(','));
    "#);
    assert_eq!(r, "true,0,InvalidStateError,true,true,1");
}

#[test]
fn scoped_capture_document_element_shares_the_documents_transition() {
    let (e, mut page) = load(PAGE);
    let r = run(&e, &mut page, r#"
        const root = document.documentElement;
        const calls = [];
        const old = document.startViewTransition(() => calls.push(1));
        const first = root.activeViewTransition === old;
        const t = root.startViewTransition(() => calls.push(2));
        const second = t.transitionRoot === root && document.activeViewTransition === t;
        Promise.all([old.ready.catch(e => e.name), old.finished, t.ready, t.finished])
          .then(([name]) => result = [first, second, name, calls.join(''),
              root.activeViewTransition === null, document.activeViewTransition === null].join(','));
    "#);
    assert_eq!(r, "true,true,AbortError,12,true,true");
}

#[test]
fn scoped_capture_skips_a_removed_scope_and_its_descendant() {
    let (e, mut page) = load(PAGE);
    let r = run(&e, &mut page, r#"
        const box = document.getElementById('a');
        const inner = document.getElementById('b');
        box.appendChild(inner);
        const outer = box.startViewTransition();
        const nested = inner.startViewTransition();
        box.remove();
        const reason = t => t.ready.then(() => 'ok', e => e.name);
        Promise.all([reason(nested), reason(outer), outer.finished, nested.finished])
          .then(([a,b]) => result = a + ',' + b);
    "#);
    assert_eq!(r, "InvalidStateError,InvalidStateError");
}

#[test]
fn scoped_capture_rechecks_eligibility_after_the_update_callback() {
    let (e, mut page) = load(PAGE);
    let r = run(&e, &mut page, r#"
        const node = document.getElementById('a');
        const t = node.startViewTransition(() => { node.style.display = 'none'; });
        Promise.all([t.ready.then(() => 'ok', e => e.name), t.finished])
          .then(([name]) => result = name);
    "#);
    assert_eq!(r, "InvalidStateError");
}

#[test]
fn scoped_capture_in_inactive_frame_preserves_types_and_settles() {
    let (e, mut page) = load(PAGE);
    let r = run(&e, &mut page, r#"
        const frame = document.createElement('iframe');
        document.body.appendChild(frame);
        const doc = frame.contentDocument;
        frame.remove();
        let calls = 0;
        const t = doc.startViewTransition({types: ['slide'], update: () => { ++calls; }});
        Promise.all([t.ready.then(() => 'ok', e => e.name), t.finished])
          .then(([name]) => result = [name, t.types.has('slide'), calls].join(','));
    "#);
    assert_eq!(r, "AbortError,true,1");
}

#[test]
fn scoped_capture_keeps_callbacks_in_creation_order_for_overlapping_roots() {
    let (e, mut page) = load(PAGE);
    let r = run(&e, &mut page, r#"
        const box = document.getElementById('a');
        const inner = document.getElementById('b');
        box.appendChild(inner);
        const log = [];
        const group = [document, inner, box].map((root, n) =>
            root.startViewTransition(() => { log.push(n); }));
        Promise.all(group.map(t => t.ready)).then(
            () => { result = log.join(''); for (const t of group) t.skipTransition(); },
            e => { result = e.name; });
    "#);
    assert_eq!(r, "012");
}

#[test]
fn pseudo_elements_have_user_agent_styles_without_a_transition() {
    let (e, mut page) = load("<!doctype html><style>:root.k::view-transition-group(foo) { border-radius: 3px; animation-duration: 3s }</style><div></div>");
    let r = run(&e, &mut page, r#"
        const cs = (p) => getComputedStyle(document.documentElement, p);
        const log = [cs('::view-transition').position, cs('::view-transition').top,
            cs('::view-transition-group(root)').position, cs('::view-transition-group(root)').animationDuration,
            cs('::view-transition-old(root)').position];
        document.documentElement.className = 'k';
        log.push(cs('::view-transition-group(foo)').borderRadius, cs('::view-transition-group(foo)').animationDuration, cs('::view-transition-image-pair(foo)').animationDuration);
        window.result = log.join(' ');
    "#);
    assert_eq!(r, "absolute 0px absolute 0.25s absolute 3px 3s 3s");
}

fn paint(e: &Engine, page: &mut Page) -> rabbithole_engine::gfx::Canvas {
    let mut canvas = rabbithole_engine::gfx::Canvas::new(300, 200);
    let _ = e.render_damage(page, &mut canvas);
    canvas
}

const VT_PAGE: &str = "<!doctype html><style>
  body { margin: 0; background: white }
  #a { position: absolute; left: 20px; top: 30px; width: 100px; height: 50px; background: rgb(255, 0, 0); view-transition-name: card; }
  #a.next { background: rgb(0, 128, 0); left: 150px }
  html::view-transition-group(*) { animation-duration: 300s; }
  html::view-transition-group(root) { animation: unset; opacity: 0; }
  html::view-transition { background: rgb(255, 192, 203); }
</style><div id=a></div>";

#[test]
fn the_old_snapshot_is_painted_until_the_animation_moves_it() {
    let (e, mut page) = load(VT_PAGE);
    let r = run(&e, &mut page, r#"
        const t = document.startViewTransition(() => { document.getElementById('a').className = 'next'; });
        t.ready.then(() => { window.result = 'ready'; });
    "#);
    assert_eq!(r, "ready");
    let _ = e.tick(&mut page);
    let canvas = paint(&e, &mut page);
    let px = |x: usize, y: usize| canvas.data[y * 300 + x] & 0xffffff;
    // The pseudo-element tree's background, the old snapshot at the old place, nothing at the new one.
    assert_eq!(px(5, 5), 0xffc0cb, "::view-transition background");
    assert_eq!(px(30, 40), 0xff0000, "old image at the old position");
    assert_eq!(px(200, 40), 0xffc0cb, "new image is invisible at its start");
}

#[test]
fn the_new_element_is_not_painted_by_the_page_during_the_transition() {
    let (e, mut page) = load(VT_PAGE);
    let r = run(&e, &mut page, r#"
        const t = document.startViewTransition(() => { document.getElementById('a').className = 'next'; });
        t.ready.then(() => { window.result = 'ready'; });
    "#);
    assert_eq!(r, "ready");
    let _ = e.tick(&mut page);
    let canvas = paint(&e, &mut page);
    // The live element is at x=150 and green: only its group (at the old place) shows.
    assert_ne!(canvas.data[40 * 300 + 200] & 0xffffff, 0x008000);
}

const FADE_PAGE: &str = "<!doctype html><style>
  body { margin: 0; background: white }
  #a { position: absolute; left: 20px; top: 30px; width: 100px; height: 50px; background: rgb(0, 128, 0); display: none }
  #a.on { display: block }
  html::view-transition-new(*) { animation: unset; opacity: 1; }
  html::view-transition-old(*) { animation-duration: 30s; opacity: 0; }
</style><div id=a></div>";

#[test]
fn the_default_fade_keyframes_start_from_the_authors_opacity() {
    // The user-agent fade-out only has a `to` keyframe: its start is the
    // underlying `opacity`, which the author set to 0, so the old image
    // stays invisible under the new one for the whole animation.
    let (e, mut page) = load(FADE_PAGE);
    let r = run(&e, &mut page, r#"
        const t = document.startViewTransition(() => { document.getElementById('a').className = 'on'; });
        t.ready.then(() => { window.result = 'ready'; });
    "#);
    assert_eq!(r, "ready");
    let _ = e.tick(&mut page);
    let canvas = paint(&e, &mut page);
    assert_eq!(canvas.data[40 * 300 + 30] & 0xffffff, 0x008000, "new image over an invisible old one");
}

#[test]
fn groups_follow_the_paint_order_not_the_tree_order() {
    // #a comes first in the tree but its z-index puts it above #b, so its
    // group is the later one and shows over the other.
    let (e, mut page) = load("<!doctype html><style>
        body { margin: 0; background: white }
        #a, #b { position: absolute; left: 20px; top: 30px; width: 100px; height: 50px; }
        #a { background: rgb(255, 0, 0); z-index: 1; view-transition-name: a }
        #b { background: rgb(0, 128, 0); view-transition-name: b }
        html::view-transition-group(*) { animation-duration: 300s; }
        html::view-transition-group(root) { animation: unset; opacity: 0; }
    </style><div id=a></div><div id=b></div>");
    let r = run(&e, &mut page, r#"
        const t = document.startViewTransition(() => {});
        t.ready.then(() => { window.result = 'ready'; });
    "#);
    assert_eq!(r, "ready");
    let _ = e.tick(&mut page);
    let canvas = paint(&e, &mut page);
    assert_eq!(canvas.data[40 * 300 + 30] & 0xffffff, 0xff0000);
}

#[test]
fn a_fixed_element_past_the_end_of_the_page_is_captured() {
    // The element lies far right of the page's extent (a fixed box does
    // not extend it); its group shows it at the top left all the same.
    let (e, mut page) = load("<!doctype html><style>
        body { margin: 0; background: white }
        #a { position: fixed; left: 5000px; top: 0; width: 100px; height: 50px; background: rgb(255, 0, 0); view-transition-name: a }
        html::view-transition-group(a) { animation: unset; transform: unset; position: fixed; left: 0; top: 0 }
        html::view-transition-group(root) { animation-duration: 300s; opacity: 0; }
        html::view-transition-old(a) { animation: unset; opacity: 0 }
        html::view-transition-new(a) { animation: unset; opacity: 1 }
    </style><div id=a></div>");
    let r = run(&e, &mut page, r#"
        const t = document.startViewTransition(() => {});
        t.ready.then(() => { window.result = 'ready'; });
    "#);
    assert_eq!(r, "ready");
    let _ = e.tick(&mut page);
    let canvas = paint(&e, &mut page);
    assert_eq!(canvas.data[25 * 300 + 50] & 0xffffff, 0xff0000);
}

#[test]
fn an_image_pair_member_honours_object_fit_and_position() {
    // The 100px wide element (red left half, green right half) is shown
    // unscaled from its top left corner in a 50px wide box (and overflowing
    // it, nothing clips it).
    let (e, mut page) = load("<!doctype html><style>
        body { margin: 0; background: white }
        #a { position: absolute; left: 0; top: 0; width: 0; height: 100px; border-left: 50px solid rgb(255, 0, 0); border-right: 50px solid rgb(0, 128, 0); view-transition-name: a }
        html::view-transition-group(a) { animation: unset; transform: unset; position: absolute; left: 100px; top: 10px; width: 50px; height: 50px }
        html::view-transition-group(root) { animation-duration: 300s; opacity: 0; }
        html::view-transition-new(a) { animation: unset; opacity: 0 }
        html::view-transition-old(a) { animation: unset; opacity: 1; object-fit: none; object-position: 0 0 }
        html::view-transition { background: rgb(255, 192, 203) }
    </style><div id=a></div>");
    let r = run(&e, &mut page, r#"
        const t = document.startViewTransition(() => {});
        t.ready.then(() => { window.result = 'ready'; });
    "#);
    assert_eq!(r, "ready");
    let _ = e.tick(&mut page);
    let canvas = paint(&e, &mut page);
    let px = |x: usize, y: usize| canvas.data[y * 300 + x] & 0xffffff;
    assert_eq!(px(145, 30), 0xff0000, "unscaled: still the red half at the box's right edge");
    assert_eq!(px(160, 30), 0x008000, "overflows the box unclipped");
}

#[test]
fn an_image_pair_member_honours_object_view_box() {
    let (e, mut page) = load("<!doctype html><style>
        body { margin: 0; background: white }
        #a { position: absolute; left: 20px; top: 0; width: 0; height: 100px; border-left: 50px solid rgb(255, 0, 0); border-right: 50px solid rgb(0, 128, 0); view-transition-name: a }
        html::view-transition-group(a) { animation: unset; transform: unset; position: absolute; left: 100px; top: 10px; width: 100px; height: 100px }
        html::view-transition-group(root) { animation-duration: 300s; opacity: 0; }
        html::view-transition-new(a) { animation: unset; opacity: 0 }
        html::view-transition-old(a) { animation: unset; opacity: 1; object-view-box: inset(0 50px 0 0); width: 100px; height: 100px }
        html::view-transition { background: rgb(255, 192, 203) }
    </style><div id=a></div>");
    let r = run(&e, &mut page, r#"
        const t = document.startViewTransition(() => {});
        t.ready.then(() => { window.result = 'ready'; });
    "#);
    assert_eq!(r, "ready");
    let _ = e.tick(&mut page);
    let canvas = paint(&e, &mut page);
    let px = |x: usize, y: usize| canvas.data[y * 300 + x] & 0xffffff;
    // Only the red left half is shown, stretched over the whole box.
    assert_eq!(px(190, 30), 0xff0000);
}

#[test]
fn an_author_inset_on_a_group_is_honoured_even_when_the_size_matches() {
    // The element is 100x100 at the origin (identity transform), the same
    // size the author gives the group: the author's `left` still places it.
    let (e, mut page) = load("<!doctype html><style>
        body { margin: 0; background: white }
        #a { position: absolute; left: 0; top: 0; width: 100px; height: 100px; background: rgb(255, 0, 0); view-transition-name: a }
        html::view-transition-group(a) { animation: unset; transform: unset; position: absolute; left: 100px; top: 10px; width: 100px; height: 100px }
        html::view-transition-group(root) { animation-duration: 300s; opacity: 0; }
        html::view-transition-new(a) { animation: unset; opacity: 0 }
        html::view-transition-old(a) { animation: unset; opacity: 1 }
        html::view-transition { background: rgb(255, 192, 203) }
    </style><div id=a></div>");
    let r = run(&e, &mut page, r#"
        const t = document.startViewTransition(() => {});
        t.ready.then(() => { window.result = 'ready'; });
    "#);
    assert_eq!(r, "ready");
    let _ = e.tick(&mut page);
    let canvas = paint(&e, &mut page);
    let px = |x: usize, y: usize| canvas.data[y * 300 + x] & 0xffffff;
    assert_eq!(px(150, 50), 0xff0000, "at the author's left/top");
    assert_eq!(px(50, 50), 0xffc0cb, "not at the element's own place");
}

#[test]
fn a_fixed_element_past_the_end_of_a_vertical_page_is_captured() {
    let (e, mut page) = load("<!doctype html><style>
        :root { writing-mode: vertical-lr }
        body { margin: 0; background: white }
        #a { position: fixed; inset-block-start: 5000px; inset-inline-start: 0; inline-size: 50px; block-size: 100px; background: rgb(255, 0, 0); view-transition-name: a }
        html::view-transition-group(a) { animation: unset; transform: unset; position: fixed; left: 0; top: 0 }
        html::view-transition-group(root) { animation-duration: 300s; opacity: 0; }
        html::view-transition-old(a) { animation: unset; opacity: 0 }
        html::view-transition-new(a) { animation: unset; opacity: 1 }
    </style><div id=a></div>");
    let r = run(&e, &mut page, r#"
        const t = document.startViewTransition(() => {});
        t.ready.then(() => { window.result = 'ready'; });
    "#);
    assert_eq!(r, "ready");
    let _ = e.tick(&mut page);
    let canvas = paint(&e, &mut page);
    assert_eq!(canvas.data[25 * 300 + 50] & 0xffffff, 0xff0000);
}

/// Start a transition with `update`, wait for `ready` and paint a frame.
fn painted(html: &str, update: &str) -> impl Fn(usize, usize) -> u32 {
    let (e, mut page) = load(html);
    let r = run(&e, &mut page, &format!("document.startViewTransition(() => {{ {update} }}).ready.then(() => {{ window.result = 'ready'; }}, (x) => {{ window.result = x.message; }});"));
    assert_eq!(r, "ready");
    let _ = e.tick(&mut page);
    let canvas = paint(&e, &mut page);
    move |x, y| canvas.data[y * 300 + x] & 0xffffff
}

/// Old images held at their first frame over a pink background.
// (A transition ends with its last animation: one that never moves holds it.)
const HELD: &str = "body { margin: 0; background: white }
  @keyframes held { to { visibility: visible } }
  html::view-transition { background: rgb(255, 192, 203); animation: held 300s }
  html::view-transition-group(*) { animation-duration: 300s; }
  html::view-transition-group(root) { animation: unset; opacity: 0; }
  html::view-transition-old(*) { animation: unset; opacity: 1 }
  html::view-transition-new(*) { animation: unset; opacity: 0 }";

#[test]
fn an_authors_group_offset_applies_along_with_the_animated_transform() {
    let px = painted(&format!("<!doctype html><style>{HELD}
        #a {{ position: absolute; left: 0; top: 100px; width: 50px; height: 50px; background: rgb(255, 0, 0); view-transition-name: a }}
        html::view-transition-group(a) {{ top: -100px }}
    </style><div id=a></div>"), "");
    assert_eq!(px(25, 25), 0xff0000);
    assert_eq!(px(25, 125), 0xffc0cb);
}

#[test]
fn pseudo_element_boxes_paint_their_borders() {
    let px = painted(&format!("<!doctype html><style>{HELD}
        #a {{ width: 50px; height: 50px; background: rgb(0, 0, 255); view-transition-name: a; view-transition-class: c d }}
        html::view-transition-old(a) {{ border: 10px solid rgb(255, 0, 0) }}
        html::view-transition-old(*.c.d) {{ border: 10px solid rgb(0, 128, 0) }}
    </style><div id=a></div>"), "");
    assert_eq!(px(5, 5), 0x008000, "border");
    assert_eq!(px(35, 35), 0x0000ff, "image inside the border");
}

#[test]
fn a_named_backdrop_is_captured_and_sized_by_its_style() {
    let px = painted(&format!("<!doctype html><style>{HELD}
        dialog {{ border: 0; padding: 0; margin: 0; width: 50px; height: 50px; background: rgb(0, 128, 0); view-transition-name: dialog }}
        dialog::backdrop {{ width: 50px; height: 50px; background: rgb(0, 0, 255); view-transition-name: back }}
        html::view-transition-group(back) {{ top: 100px }}
    </style><dialog></dialog><script>document.querySelector('dialog').showModal()</script>"), "");
    assert_eq!(px(25, 25), 0x008000, "the dialog");
    assert_eq!(px(25, 125), 0x0000ff, "the backdrop, moved by its group");
    assert_eq!(px(200, 25), 0xffc0cb, "not the whole viewport");
}

#[test]
fn shadow_tree_names_count_only_through_the_documents_part_rules() {
    let px = painted(&format!("<!doctype html><style>{HELD}
        #h::part(p) {{ view-transition-name: parted }}
    </style><div id=h></div><script>
        document.getElementById('h').attachShadow({{ mode: 'open' }}).innerHTML =
            '<style>div {{ width: 50px; height: 50px; background: rgb(255, 0, 0) }} #b {{ view-transition-name: inner }}</style><div part=p></div><div id=b></div>';
    </script>"), "document.getElementById('h').style.display = 'none'");
    assert_eq!(px(25, 25), 0xff0000, "the part's old image");
    assert_eq!(px(25, 75), 0xffc0cb, "the shadow tree's own name is not seen by the document");
}

#[test]
fn a_named_element_is_a_stacking_context() {
    let (e, mut page) = load("<!doctype html><style>body { margin: 0 } #a { view-transition-name: a; width: 50px; height: 50px; background: rgb(255, 0, 0) } #b { position: relative; z-index: -1; width: 50px; height: 50px; margin-top: -50px; background: rgb(0, 128, 0) } #a #b { margin-top: 0 }</style><div id=a><div id=b></div></div>");
    let canvas = paint(&e, &mut page);
    assert_eq!(canvas.data[25 * 300 + 25] & 0xffffff, 0x008000, "the negative z-index child stays above its parent's background");
}

#[test]
fn fixed_boxes_of_a_vertical_root_use_the_physical_viewport() {
    let (e, mut page) = load("<!doctype html><style>:root { writing-mode: vertical-lr } body { margin: 0 } #a { position: fixed; inset-block-end: 0; inset-inline-start: 0; block-size: 1000px; inline-size: 50px }</style><div id=a></div>");
    assert_eq!(run(&e, &mut page, "window.result = document.getElementById('a').getBoundingClientRect().right"), "800");
}

#[test]
fn an_inline_element_is_captured_from_its_lines() {
    let px = painted(&format!("<!doctype html><style>{HELD}
        body {{ font-size: 20px; line-height: 40px }}
        #a {{ view-transition-name: a; padding: 0 30px; background: rgb(0, 128, 0) }}
        html::view-transition-group(a) {{ top: 100px }}
    </style><div><span id=a></span></div>"), "");
    assert_eq!(px(10, 120), 0x008000, "the inline box's snapshot, moved by its group");
    assert_eq!(px(10, 20), 0xffc0cb);
}

#[test]
fn the_root_image_holds_the_opaque_canvas_and_old_images_take_their_transform() {
    let px = painted("<!doctype html><style>
        body { margin: 0 }
        #a { width: 50px; height: 50px; background: rgb(0, 128, 0) }
        html::view-transition { background: rgb(255, 0, 0) }
        html::view-transition-group(root) { animation-duration: 300s }
        html::view-transition-new(root) { animation: unset; opacity: 0 }
        html::view-transition-old(root) { animation: unset; opacity: 1; transform: translateY(100px) }
    </style><div id=a></div>", "");
    assert_eq!(px(25, 125), 0x008000, "the old image moved by its transform");
    assert_eq!(px(200, 150), 0xffffff, "the canvas is part of the image");
}

#[test]
fn reserved_transition_types_never_match() {
    let (e, mut page) = load("<!doctype html><style>
        html:active-view-transition-type(foo) { --a: yes }
        html:active-view-transition-type(none, -ua-x) { --b: yes }
    </style>");
    let r = run(&e, &mut page, r#"
        document.startViewTransition({ types: ['foo', 'none', '-ua-x'] });
        const cs = getComputedStyle(document.documentElement);
        window.result = cs.getPropertyValue('--a') + '/' + cs.getPropertyValue('--b');
    "#);
    assert_eq!(r, "yes/");
}

#[test]
fn nested_groups_move_and_clip_inside_their_parent_group() {
    let px = painted(&format!("<!doctype html><style>{HELD}
        #p {{ position: absolute; left: 20px; top: 20px; width: 60px; height: 60px; border: 10px solid rgb(0, 0, 255); view-transition-name: p; view-transition-group: contain }}
        #c {{ position: relative; left: -10px; width: 100px; height: 20px; background: rgb(255, 0, 0); view-transition-name: c }}
        html::view-transition-group(p) {{ top: 100px }}
        html::view-transition-group-children(p) {{ overflow: clip }}
    </style><div id=p><div id=c></div></div>"), "");
    assert_eq!(px(50, 135), 0xff0000, "the child moves with its parent's group");
    assert_eq!(px(25, 135), 0x0000ff, "clipped to the parent's padding box");
    assert_eq!(px(50, 35), 0xffc0cb, "not at its own place");
}

#[test]
fn nested_groups_are_clipped_by_the_shaped_corners_of_their_parent() {
    let px = painted(&format!("<!doctype html><style>{HELD}
        #p {{ position: absolute; left: 20px; top: 20px; width: 80px; height: 80px; border-radius: 40px 0 0 0; corner-shape: notch; view-transition-name: p; view-transition-group: contain }}
        #c {{ width: 80px; height: 80px; background: rgb(255, 0, 0); view-transition-name: c }}
        html::view-transition-group-children(p) {{ overflow: clip }}
    </style><div id=p><div id=c></div></div>"), "");
    assert_eq!(px(80, 80), 0xff0000);
    assert_eq!(px(50, 50), 0xffc0cb, "inside the notch, where a round corner would show the child");
}

/// The color painted at (`x`, `y`) of the page as it would be presented.
fn pixel(e: &Engine, page: &mut Page, x: u32, y: u32) -> [u8; 3] {
    let mut canvas = rabbithole_engine::gfx::Canvas::new(800, 600);
    canvas.fill_rect(rabbithole_engine::gfx::Rect::new(0.0, 0.0, 800.0, 600.0), rabbithole_engine::gfx::Color::WHITE);
    e.render(page, &mut canvas, 0.0, 0.0);
    let p = canvas.to_rgba8();
    let i = ((y * 800 + x) * 4) as usize;
    [p[i], p[i + 1], p[i + 2]]
}

#[test]
fn rendering_and_input_are_held_while_the_update_callback_runs() {
    let (e, mut page) = load("<!doctype html><style>body { margin: 0 } #a { width: 100px; height: 100px; background: rgb(0, 0, 255) }</style><div id=a></div>");
    let r = run(&e, &mut page, r#"
        const a = document.getElementById('a');
        document.startViewTransition(() => {
            a.style.background = 'rgb(0, 128, 0)';
            const hit = document.elementFromPoint(10, 10);
            window.result = hit === document.documentElement ? 'root' : hit.id;
            return new Promise(() => {});
        });
    "#);
    assert_eq!(r, "root");
    let _ = e.tick(&mut page);
    e.relayout_only(&mut page);
    assert_eq!(pixel(&e, &mut page, 10, 10), [0, 0, 255]);
}

#[test]
fn a_frames_transition_holds_only_that_frames_rendering() {
    let (e, mut page) = load(r#"<!doctype html><style>body { margin: 0 } iframe { display: block; border: 0; width: 100px; height: 100px } #b { width: 100px; height: 100px; background: rgb(255, 0, 0) }</style><iframe id=f srcdoc="<body style='margin: 0; background: rgb(0, 0, 255)'>"></iframe><div id=b></div>"#);
    let r = run(&e, &mut page, r#"
        const go = () => {
            const doc = document.getElementById('f').contentDocument;
            if (!doc.body || !doc.body.style.background) return setTimeout(go, 10);
            doc.startViewTransition(() => {
                doc.body.style.background = 'rgb(0, 128, 0)';
                document.getElementById('b').style.background = 'rgb(0, 0, 0)';
                window.result = 'held';
                return new Promise(() => {});
            });
        };
        go();
    "#);
    assert_eq!(r, "held");
    for _ in 0..3 {
        let _ = e.tick(&mut page);
        std::thread::sleep(Duration::from_millis(20));
    }
    e.relayout_only(&mut page);
    assert_eq!(pixel(&e, &mut page, 50, 50), [0, 0, 255]);
    assert_eq!(pixel(&e, &mut page, 50, 150), [0, 0, 0]);
}

#[test]
fn the_old_capture_shows_the_frames_as_they_are_now() {
    let (e, mut page) = load(r#"<!doctype html><style>body { margin: 0 } iframe { display: block; border: 0; width: 100px; height: 100px } ::view-transition-group(root) { animation-duration: 300s } ::view-transition-old(root) { animation: none; opacity: 1 } ::view-transition-new(root) { animation: none; opacity: 0 }</style><iframe id=f srcdoc="<body style='margin: 0; background: rgb(255, 0, 0)'>"></iframe>"#);
    let r = run(&e, &mut page, r#"
        const go = () => {
            const doc = document.getElementById('f').contentDocument;
            if (!doc.body || !doc.body.style.background) return setTimeout(go, 10);
            doc.body.style.background = 'rgb(0, 0, 255)';
            document.startViewTransition().ready.then(() => { window.result = 'ready'; });
        };
        go();
    "#);
    assert_eq!(r, "ready");
    assert_eq!(pixel(&e, &mut page, 50, 50), [0, 0, 255]);
}

#[test]
fn filters_of_the_pseudo_elements_apply_to_what_they_paint() {
    let (e, mut page) = load("<!doctype html><style>body { margin: 0 } #a { width: 100px; height: 100px; background: rgb(255, 0, 0); view-transition-name: a } ::view-transition-group(*) { animation-duration: 300s } ::view-transition-image-pair(a) { filter: invert(1) } ::view-transition-old(a) { animation: none; opacity: 1 } ::view-transition-new(a) { animation: none; opacity: 0 }</style><div id=a></div>");
    let r = run(&e, &mut page, r#"
        document.startViewTransition().ready.then(() => { window.result = 'ready'; });
    "#);
    assert_eq!(r, "ready");
    assert_eq!(pixel(&e, &mut page, 50, 50), [0, 255, 255]);
}

#[test]
fn the_tree_is_animated_by_real_animations_scripts_can_hold() {
    let (e, mut page) = load(PAGE);
    let r = run(&e, &mut page, r#"
        const t = document.startViewTransition();
        const root = document.documentElement;
        t.finished.then(() => { window.result = 'finished early'; });
        t.ready.then(() => {
            const all = document.getAnimations();
            const of = (p) => all.filter((a) => a.effect.pseudoElement === p).map((a) => a.animationName).sort().join('+');
            const log = [all.every((a) => a.effect.target === root), of('::view-transition-group(card)'), of('::view-transition-old(card)')];
            for (const a of all) { a.pause(); a.currentTime = 100; }
            const own = root.animate({ opacity: [0.5, 0.5] }, { duration: 100000, pseudoElement: '::view-transition-new(card)' });
            log.push(getComputedStyle(root, '::view-transition-new(card)').opacity, document.getAnimations().includes(own));
            setTimeout(() => { window.result = log.join(' '); }, 400);
        });
    "#);
    assert_eq!(r, "true -ua-view-transition-group-anim-card -ua-mix-blend-mode-plus-lighter+-ua-view-transition-fade-out 0.5 true");
}

#[test]
fn a_group_with_one_state_has_no_animation_of_its_own() {
    let (e, mut page) = load(PAGE);
    let r = run(&e, &mut page, r#"
        const cs = (p) => getComputedStyle(document.documentElement, p).animationName;
        const t = document.startViewTransition(() => document.getElementById('a').remove());
        t.ready.then(() => { window.result = [cs('::view-transition-group(card)'), cs('::view-transition-old(card)'), cs('::view-transition-new(card)')].join(' '); });
    "#);
    assert_eq!(r, "none -ua-view-transition-fade-out none");
}

#[test]
fn a_part_of_the_running_transition_reads_its_inherited_timing_once() {
    let (e, mut page) = load(PAGE);
    let r = run(&e, &mut page, r#"
        const t = document.startViewTransition();
        t.ready.then(() => {
            const cs = getComputedStyle(document.documentElement, '::view-transition-old(card)');
            window.result = [cs.animationName, cs.animationDuration, cs.animationPlayState].join(' ');
        });
    "#);
    assert_eq!(r, "-ua-view-transition-fade-out, -ua-mix-blend-mode-plus-lighter 0.25s running");
}

#[test]
fn a_group_takes_the_writing_mode_of_its_element() {
    let (e, mut page) = load(PAGE);
    let r = run(&e, &mut page, r#"
        const card = document.getElementById('a');
        card.style.writingMode = 'vertical-lr';
        card.style.direction = 'rtl';
        const t = document.startViewTransition(() => card.remove());
        t.ready.then(() => {
            const of = p => getComputedStyle(document.documentElement, p);
            const old = of('::view-transition-old(card)');
            window.result = [of('::view-transition-group(card)').writingMode, old.writingMode, old.direction].join(' ');
        });
    "#);
    assert_eq!(r, "vertical-lr vertical-lr rtl");
}

#[test]
fn text_captured_inside_a_vertical_lr_wrapper_is_not_mirrored() {
    let (e, mut page) = load("<!doctype html><style>
      :root { writing-mode: vertical-lr; view-transition-name: none }
      body { margin: 0 }
      #a { width: 100px; height: 200px; font-size: 30px; background: rgb(200, 220, 255); view-transition-name: a }
      ::view-transition-group(a) { animation-play-state: paused }
      ::view-transition-old(a) { animation: none }
      ::view-transition-new(a) { animation: none; opacity: 0 }
    </style><div id=a>Fjlr</div>");
    let shot = |e: &Engine, page: &mut Page| {
        let mut canvas = rabbithole_engine::gfx::Canvas::new(800, 600);
        canvas.fill_rect(rabbithole_engine::gfx::Rect::new(0.0, 0.0, 800.0, 600.0), rabbithole_engine::gfx::Color::WHITE);
        e.render(page, &mut canvas, 0.0, 0.0);
        canvas.to_rgba8()
    };
    let live = shot(&e, &mut page);
    let r = run(&e, &mut page, r#"
        const t = document.startViewTransition(() => document.getElementById('a').textContent = '');
        t.ready.then(() => window.result = 'ready');
    "#);
    assert_eq!(r, "ready");
    let held = shot(&e, &mut page);
    let differ = live.chunks(4).zip(held.chunks(4)).filter(|(a, b)| a.iter().zip(*b).any(|(x, y)| x.abs_diff(*y) > 40)).count();
    assert!(differ < 20, "{differ} pixels differ");
}

#[test]
fn an_image_the_transition_lacks_is_styled_by_the_rules_alone() {
    let (e, mut page) = load("<!doctype html><style>
      ::view-transition-new(root) { color: rgb(0, 0, 255) }
      ::view-transition-new(root):only-child { color: rgb(255, 0, 0) }
    </style><div id=a></div>");
    let r = run(&e, &mut page, r#"
        const t = document.startViewTransition(() => {
            document.documentElement.style.viewTransitionName = 'none';
            document.getElementById('a').style.viewTransitionName = 'a';
        });
        t.ready.then(() => {
            const cs = getComputedStyle(document.documentElement, '::view-transition-new(root)');
            window.result = cs.color + ' ' + cs.animationName;
        });
    "#);
    assert_eq!(r, "rgb(0, 0, 255) none");
}

#[test]
fn an_escaped_star_names_a_group_and_is_not_the_wildcard() {
    let (e, mut page) = load(
        "<!doctype html><style>#a { view-transition-name: card; }
        ::view-transition-group(*) { outline-color: rgb(1, 2, 3); }
        ::view-transition-group(\\*) { outline-color: rgb(4, 5, 6); }</style><div id=a></div>",
    );
    let r = run(&e, &mut page, r#"
        const t = document.startViewTransition();
        t.ready.then(() => {
            const color = (name) => getComputedStyle(document.documentElement, `::view-transition-group(${name})`).outlineColor;
            window.result = [color('card'), color('\\*')].join(' ');
        });
    "#);
    assert_eq!(r, "rgb(1, 2, 3) rgb(4, 5, 6)");
}
