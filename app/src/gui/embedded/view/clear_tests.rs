//! Frames of other sites that show the page under them.
use super::super::{Document, FrameLoad, Node};
use super::*;
use crate::gui::content::{ContentHandle, Frame, PageState, Pixels, ViewSize};
use rabbithole_engine::gfx::Color;
use rabbithole_engine::layout::paint::{LayerMotion, PageLayer};
use rabbithole_engine::net::{Request, Url};
use rabbithole_engine::{remote_frame_color, MatteBuilder, RemoteAnchor, RemoteFrame, RemoteUnder, UnderPiece};
use std::sync::Arc;
use std::time::Instant;

const W: u32 = 100;
const VIEW: u32 = 80;
/// The page canvas is taller than the window.
const H: u32 = 140;
/// Where the frame lies on the page, or in the window when it is fixed.
const BOX: (u32, u32, u32, u32) = (10, 30, 20, 12);

fn page_pixel(x: u32, y: u32) -> u32 { ((40 + y) << 16) | ((200 - x) << 8) | 90 }

fn frame(w: u32, h: u32, base: impl Fn(u32, u32) -> u32, layers: Vec<PageLayer>) -> Frame {
    let pixels: Vec<u32> = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).map(|(x, y)| base(x, y)).collect();
    Frame {
        remote_revision: 0, mattes: Default::default(), backdrop: Default::default(), unders: Default::default(),
        #[cfg(target_os = "android")]
        hold_scroll: false,
        seq: 1, canvas: Arc::new(Pixels::from_slice(w, h, &pixels)), tiles: None, origin: (0.0, 0.0), scale: 1.0,
        scroll: (0.0, 0.0), content: (w as f32, 1000.0), min_scroll_x: 0.0, background: Color::WHITE, layers: layers.into_iter().map(Arc::new).collect(),
        video: Vec::new(), raster_timing: None, scroll_containers: Arc::default(), touch_areas: Default::default(), blocked_buttons: Arc::default(),
    }
}

fn inside(x: u32, y: u32) -> bool { (BOX.0..BOX.0 + BOX.2).contains(&x) && (BOX.1..BOX.1 + BOX.3).contains(&y) }

fn boxed(w: u32, h: u32, motion: LayerMotion, fills: Vec<(Rect, Color)>) -> PageLayer {
    PageLayer::from_rows(w, 0, h, motion, move |c| for &(r, color) in &fills { c.fill_rect(r, color); })
}

fn marker(id: u64) -> Color {
    let [_, r, g, b] = remote_frame_color(id).to_be_bytes();
    Color::rgb(r, g, b)
}

/// The pixels of a box in pieces of 7 by 5.
fn boxed_under(id: u64, layer: u16, (left, top, width, height): (u32, u32, u32, u32), pixels: impl Fn(u32, u32) -> u32) -> RemoteUnder {
    let mut pieces = Vec::new();
    for y0 in (0..height).step_by(5) { for x0 in (0..width).step_by(7) {
        let (w, h) = ((width - x0).min(7), (height - y0).min(5));
        let mut runs = MatteBuilder::default();
        for y in y0..y0 + h { for x in x0..x0 + w { runs.push(pixels(x, y), 1); } }
        pieces.push(UnderPiece { stamp: u64::from(y0 * 1000 + x0), offset: ((left + x0) as i32, (top + y0) as i32), width: w, height: h, pixels: runs.finish() });
    } }
    RemoteUnder { id, layer, pieces }
}

fn under(id: u64, layer: u16, pixels: impl Fn(u32, u32) -> u32) -> RemoteUnder { boxed_under(id, layer, BOX, pixels) }

/// The document of a frame: half transparent red, then green, then nothing.
fn child() -> Frame {
    let mut f = frame(BOX.2, BOX.3, |_, _| 0xff_ffff, vec![boxed(BOX.2, BOX.3, LayerMotion::Scroll, vec![
        (Rect::new(0.0, 0.0, 5.0, BOX.3 as f32), Color { r: 255, g: 0, b: 0, a: 128 }),
        (Rect::new(5.0, 0.0, 5.0, BOX.3 as f32), Color::rgb(0, 200, 0)),
    ])]);
    f.backdrop = Backdrop::Clear { dark: false };
    f
}

/// What [`child`] shows at (x, y) over `below`.
fn shown(x: u32, below: u32) -> u32 {
    match x {
        0..=4 => { let mix = |s: u32, c: u32| (c * 128 + ((below >> s) & 255) * 127 + 127) / 255; (mix(16, 255) << 16) | (mix(8, 0) << 8) | mix(0, 0) }
        5..=9 => 0x00_c800,
        _ => below,
    }
}

fn near(a: u32, b: u32) -> bool { [16, 8, 0].iter().all(|s| ((a >> s) & 255).abs_diff((b >> s) & 255) <= 2) }

fn node(tree: &mut Tree, owner: Route, at: (u32, u32, u32, u32), anchor: RemoteAnchor, frame: Frame) -> Route {
    let n = tree.nodes.len() as u64 + 1;
    let (handle, _) = ContentHandle::detached(CHILD | n, n + 1, None);
    let route = Route::of(&handle);
    let url = Url::parse_absolute("https://child.test/").unwrap();
    let rect = Rect::new(at.0 as f32, at.1 as f32, at.2 as f32, at.3 as f32);
    let spec = RemoteFrame {
        name: String::new(), id: n, navigation: 1, request: Arc::new(Request::get(url.clone())), placement_only: true, anchor, rect, clip: rect,
        interactive: true, warped: false, ancestors: Vec::new(), frame_policy: Vec::new(), scripts_disabled: false, margins: Default::default(), forms_disabled: false,
        origin_sandboxed: false, sandbox_flags: 0, popups_disabled: false, apps_disabled: false, top_disabled: false, top_unasked: false, containers: Vec::new(), fullscreen: false, dark: false,
    };
    let document = Document {
        handle, owner_scale: 1.0, url: Some(url), view: ViewSize::new(at.2, at.3, 1.0), scroll: (0.0, 0.0), sharpened: None, frame: Some(frame), state: PageState::default(), text_field: None, revision: 0,
        handoffs: 0, retry: None, touched: Default::default(), first_url: None, started: Instant::now(),
    };
    tree.nodes.push(Node {
        owner, spec, delegation: Default::default(), fullscreen: Default::default(), fullscreen_deadline: None, document: Some(document), load: FrameLoad::new(Instant::now()),
        stopped: None, far: false, distant: false, distance: 0.0, evicted: None, held: Vec::new(), restoring: false, waiting: None,
    });
    route
}

const ROOT: Route = Route { tab: 1, epoch: 1 };
/// The page starts below a toolbar.
const TOP: u32 = 7;

fn window(tree: &mut Tree, root: &Frame, scroll: f32) -> Canvas {
    let mut dst = Canvas::new(W, VIEW + TOP);
    dst.data.fill(0x123456);
    let area = Rect::new(0.0, TOP as f32, W as f32, VIEW as f32);
    root.present(&mut dst, area, (0.0, scroll), 1.0);
    tree.present(root, &mut dst, area, (0.0, scroll), 1.0);
    dst
}

fn check(dst: &Canvas, want: impl Fn(u32, u32) -> u32, what: &str) {
    for y in 0..VIEW { for x in 0..W {
        let got = dst.data[((y + TOP) * W + x) as usize] & 0xff_ffff;
        assert!(near(got, want(x, y)), "{what}: ({x},{y}) shows {got:06x} for {:06x}", want(x, y));
    } }
}

#[test]
fn a_frame_in_the_page_shows_it_at_any_scroll() {
    let mut root = frame(W, H, |x, y| if inside(x, y) { remote_frame_color(1) } else { page_pixel(x, y) }, Vec::new());
    root.unders = Arc::new(vec![under(1, 0, |x, y| 0xff00_0000 | page_pixel(x + BOX.0, y + BOX.1))]);
    let mut tree = Tree::default();
    node(&mut tree, ROOT, BOX, RemoteAnchor::Document, child());
    for scroll in [0, 17, 35, 55] {
        let dst = window(&mut tree, &root, scroll as f32);
        check(&dst, |x, y| if inside(x, y + scroll) { shown(x - BOX.0, page_pixel(x, y + scroll)) } else { page_pixel(x, y + scroll) }, &format!("scroll {scroll}"));
    }
}

#[test]
fn a_fixed_frame_shows_the_page_that_scrolls_under_it() {
    let fixed = Rect::new(BOX.0 as f32, BOX.1 as f32, BOX.2 as f32, BOX.3 as f32);
    // Its layer also holds a translucent bar that reaches under the frame.
    let bar = Color { r: 0, g: 0, b: 255, a: 128 };
    let bar_box = Rect::new(0.0, BOX.1 as f32, W as f32, 6.0);
    let mut root = frame(W, H, page_pixel, vec![boxed(W, VIEW, LayerMotion::Fixed, vec![(bar_box, bar), (fixed, marker(1))])]);
    root.unders = Arc::new(vec![under(1, 1, |_, y| if y < 6 { 0x8000_0080 } else { 0 })]);
    let mut tree = Tree::default();
    node(&mut tree, ROOT, BOX, RemoteAnchor::Viewport, child());
    for scroll in [0, 1, 23, 60] {
        let below = |x: u32, y: u32| {
            let p = page_pixel(x, y + scroll);
            if (BOX.1..BOX.1 + 6).contains(&y) { let mix = |s: u32, c: u32| (c * 128 + ((p >> s) & 255) * 127 + 127) / 255; (mix(16, 0) << 16) | (mix(8, 0) << 8) | mix(0, 255) } else { p }
        };
        let dst = window(&mut tree, &root, scroll as f32);
        check(&dst, |x, y| if inside(x, y) { shown(x - BOX.0, below(x, y)) } else { below(x, y) }, &format!("scroll {scroll}"));
    }
}

#[test]
fn a_frame_in_a_clear_frame_shows_the_page_too() {
    // The outer frame fills the window width; the inner one lies in its layer over a yellow band.
    let mut root = frame(W, H, |x, y| if y < 60 { remote_frame_color(1) } else { page_pixel(x, y) }, Vec::new());
    root.unders = Arc::new(vec![boxed_under(1, 0, (0, 0, W, 60), |x, y| 0xff00_0000 | page_pixel(x, y))]);
    let mut outer = frame(W, 60, |_, _| 0xff_ffff, vec![boxed(W, 60, LayerMotion::Scroll, vec![
        (Rect::new(0.0, 36.0, W as f32, 10.0), Color::rgb(250, 240, 0)),
        (Rect::new(BOX.0 as f32, BOX.1 as f32, BOX.2 as f32, BOX.3 as f32), marker(2)),
    ])]);
    outer.backdrop = Backdrop::Clear { dark: false };
    outer.unders = Arc::new(vec![under(2, 1, |_, y| if y >= 6 { 0xfffa_f000 } else { 0 })]);
    let mut tree = Tree::default();
    let route = node(&mut tree, ROOT, (0, 0, W, 60), RemoteAnchor::Document, outer);
    node(&mut tree, route, BOX, RemoteAnchor::Document, child());
    for scroll in [0, 13] {
        let below = |x: u32, y: u32| if (36..46).contains(&y) { 0xfa_f000 } else { page_pixel(x, y) };
        let dst = window(&mut tree, &root, scroll as f32);
        check(&dst, |x, y| if inside(x, y + scroll) { shown(x - BOX.0, below(x, y + scroll)) } else { below(x, y + scroll) }, &format!("scroll {scroll}"));
    }
}

#[test]
fn a_frame_is_opaque_without_an_answer_or_with_another_color_scheme() {
    let base = |x, y| if inside(x, y) { remote_frame_color(1) } else { page_pixel(x, y) };
    let patch = Arc::new(vec![under(1, 0, |x, y| 0xff00_0000 | page_pixel(x + BOX.0, y + BOX.1))]);
    for (unders, element, document, canvas) in [
        (Arc::default(), false, false, 0xff_ffff),
        (patch.clone(), true, false, 0xff_ffff),
        (patch.clone(), false, true, 0x12_1212),
        (Arc::default(), true, true, 0x12_1212),
    ] {
        let mut root = frame(W, H, base, Vec::new());
        root.unders = unders;
        let mut inner = child();
        inner.backdrop = Backdrop::Clear { dark: document };
        let mut tree = Tree::default();
        node(&mut tree, ROOT, BOX, RemoteAnchor::Document, inner);
        tree.nodes[0].spec.dark = element;
        let dst = window(&mut tree, &root, 0.0);
        check(&dst, |x, y| if inside(x, y) { shown(x - BOX.0, canvas) } else { page_pixel(x, y) }, &format!("element dark {element}, document dark {document}"));
    }
}

#[test]
fn a_frame_without_a_picture_yet_shows_the_page_and_leaves_it_the_pointer() {
    let base = |x, y| if inside(x, y) { remote_frame_color(1) } else { page_pixel(x, y) };
    let mut root = frame(W, H, base, Vec::new());
    root.unders = Arc::new(vec![under(1, 0, |x, y| 0xff00_0000 | page_pixel(x + BOX.0, y + BOX.1))]);
    let mut tree = Tree::default();
    let route = node(&mut tree, ROOT, BOX, RemoteAnchor::Document, child());
    let picture = tree.nodes[0].document.as_mut().unwrap().frame.take();
    let at = ((BOX.0 + 12) as f32, (BOX.1 + 6) as f32);
    for scroll in [0, 9] {
        let dst = window(&mut tree, &root, scroll as f32);
        check(&dst, |x, y| page_pixel(x, y + scroll), "loading");
        assert!(tree.display.hit(at.0, at.1 - scroll as f32, (0.0, scroll as f32)).is_none());
    }
    // The first picture needs no other frame of the page.
    tree.nodes[0].document.as_mut().unwrap().frame = picture;
    let dst = window(&mut tree, &root, 0.0);
    check(&dst, |x, y| if inside(x, y) { shown(x - BOX.0, page_pixel(x, y)) } else { page_pixel(x, y) }, "loaded");
    assert!(tree.display.hit(at.0, at.1, (0.0, 0.0)).is_some_and(|p| p.route == route));
    // A frame that has gone shows the page too.
    tree.nodes[0].document = None;
    let dst = window(&mut tree, &root, 0.0);
    check(&dst, |x, y| page_pixel(x, y), "gone");
}

#[test]
fn where_a_piece_is_missing_the_page_background_shows() {
    let base = |x, y| if inside(x, y) { remote_frame_color(1) } else { page_pixel(x, y) };
    let mut root = frame(W, H, base, Vec::new());
    root.background = Color::rgb(10, 120, 60);
    let mut patch = under(1, 0, |x, y| 0xff00_0000 | page_pixel(x + BOX.0, y + BOX.1));
    // (The one in the corner.)
    patch.pieces.retain(|p| p.offset != (BOX.0 as i32, BOX.1 as i32));
    root.unders = Arc::new(vec![patch]);
    let mut tree = Tree::default();
    node(&mut tree, ROOT, BOX, RemoteAnchor::Document, child());
    let dst = window(&mut tree, &root, 0.0);
    check(&dst, |x, y| if inside(x, y) {
        shown(x - BOX.0, if x < BOX.0 + 7 && y < BOX.1 + 5 { 0x0a_783c } else { page_pixel(x, y) })
    } else { page_pixel(x, y) }, "a piece less");
}

/// A document whose picture has `boxes` layers that each filter the whole of what is below them.
fn glazed(boxes: u16) -> Frame {
    use crate::gui::content::{LayerInfo, LayerTree, TileData, TileKey, TileLayerKind, TileUpdate, TiledFrame};
    use rabbithole_engine::{layout::paint::LiveBackdrop, style::FilterOp};
    let base = LayerInfo { id: 0, kind: TileLayerKind::Base, origin_dev: (0, 0), size_dev: (W, VIEW), offset_dev: (0, 0), opaque: true, sticky: None, props: None, backdrop: None };
    let glass = Arc::new(LiveBackdrop { x: 0, y: 0, w: W, h: VIEW, filters: vec![FilterOp::Invert(1.0); 15], cover: vec![(W * VIEW, 255)] });
    let over = (1..=boxes).map(|id| LayerInfo { id, kind: TileLayerKind::Fixed, opaque: false, backdrop: Some(glass.clone()), ..base.clone() });
    let layers = std::iter::once(base.clone()).chain(over).collect();
    let tile = TileUpdate { key: TileKey { layer: 0, col: 0, row: 0 }, gen: 1, data: TileData::Solid(0x10_2030), patch: None };
    let mut f = frame(W, VIEW, |_, _| 0, Vec::new());
    f.canvas = Arc::new(Pixels::default());
    f.tiles = Some(TiledFrame::new(Arc::new(LayerTree { layers, scale: 1.0, background: Color::WHITE }), vec![tile]));
    f
}

#[test]
fn the_boxes_of_all_frames_have_one_limit_together() {
    let area = Rect::new(0.0, TOP as f32, W as f32, VIEW as f32);
    let most = cpu_filters::most(area);
    let one = 21 * 4 * u64::from(W * VIEW);
    assert!(one < most && most < 2 * one);
    let picture = |tree: &mut Tree, root: &Frame| {
        let _picture = cpu_filters::picture(area);
        let dst = window(tree, root, 0.0);
        (dst.data, cpu_filters::spent())
    };
    let place = |i: u32| (10 + 40 * i, 10, 30, 30);
    for children in 1..=3u32 {
        let within = |x: u32, y: u32| (0..children).find(|&i| { let b = place(i); (b.0..b.0 + b.2).contains(&x) && (b.1..b.1 + b.3).contains(&y) });
        let root = frame(W, H, |x, y| within(x, y).map_or(0xff_ffff, |i| remote_frame_color(u64::from(i) + 1)), Vec::new());
        let mut tree = Tree::default();
        for i in 0..children {
            node(&mut tree, ROOT, place(i), RemoteAnchor::Document, glazed(21));
            // (The document is as large as the window; its box shows a corner of it.)
            let node = tree.nodes.last_mut().unwrap();
            (node.spec.rect.w, node.spec.rect.h) = (W as f32, VIEW as f32);
            node.document.as_mut().unwrap().view = ViewSize::new(W, VIEW, 1.0);
        }
        let (first, spent) = picture(&mut tree, &root);
        // An odd number of times inverted.
        let shows = |i: u32| first[((TOP + place(i).1 + 5) * W + place(i).0 + 5) as usize] & 0xff_ffff;
        assert_eq!(shows(0), 0xef_dfcf);
        assert_eq!(spent.pixels, if children == 1 { one } else { most / (one / 21) * (one / 21) }, "{children} frames");
        assert_eq!(spent.refused, [0, 10, 31][children as usize - 1], "{children} frames");
        // And the next picture is the same, kept pixels or not.
        assert!(picture(&mut tree, &root) == (first, spent), "{children} frames");
    }
}

/// A dialog in a frame over a page that scrolls: what the dialog hides is not painted again, and the
/// picture is the one of a window that shows nothing else first.
#[test]
fn a_page_that_scrolls_under_a_dialog_is_painted_only_beside_it() {
    const AT: (u32, u32, u32, u32) = (4, 2, 90, 70);
    let dialog = Rect::new(9.0, 12.0, 70.0, 50.0);
    let whole = Rect::new(AT.0 as f32, AT.1 as f32, AT.2 as f32, AT.3 as f32);
    let page = || {
        let mut root = frame(W, H, page_pixel, vec![boxed(W, VIEW, LayerMotion::Fixed, vec![(whole, marker(1))])]);
        root.unders = Arc::new(vec![boxed_under(1, 1, AT, |_, _| 0)]);
        root
    };
    let picture = |ink: Color| {
        let mut f = frame(AT.2, AT.3, |_, _| 0xff_ffff, vec![boxed(AT.2, AT.3, LayerMotion::Scroll, vec![
            (Rect::new(0.0, 0.0, AT.2 as f32, AT.3 as f32), Color { r: 0, g: 0, b: 0, a: 91 }), (dialog, Color::WHITE), (Rect::new(20.0, 20.0, 30.0, 9.0), ink)])]);
        f.backdrop = Backdrop::Clear { dark: false };
        f
    };
    let alone = |root: &Frame, scroll: u32, ink: Color| {
        let mut tree = Tree::default();
        node(&mut tree, ROOT, AT, RemoteAnchor::Viewport, picture(ink));
        window(&mut tree, root, scroll as f32).data
    };
    let red = Color::rgb(200, 0, 0);
    let mut tree = Tree::default();
    let route = node(&mut tree, ROOT, AT, RemoteAnchor::Viewport, picture(red));
    for scroll in [0, 3, 21, 22, 40] {
        let root = page();
        assert_eq!(window(&mut tree, &root, scroll as f32).data, alone(&root, scroll, red), "scroll {scroll}");
    }
    let hidden = tree.display.scratch.solid.expect("asked").1;
    assert!(hidden.w >= 48.0 && hidden.h >= 32.0 && dialog.intersect(&hidden) == hidden, "{hidden:?}");
    // Another picture of the dialog is painted as such.
    let green = Color::rgb(0, 160, 0);
    tree.nodes[0].document.as_mut().unwrap().frame = Some(picture(green));
    tree.display.frame_changed(route);
    for scroll in [40, 41, 60] {
        let root = page();
        assert_eq!(window(&mut tree, &root, scroll as f32).data, alone(&root, scroll, green), "new picture, scroll {scroll}");
    }

    // Asked for only beside the box from the third picture on.
    let (size, whole) = ((90, 70), Rect::new(0.0, 0.0, 90.0, 70.0));
    let mut scratch = Scratch::default();
    let areas = std::cell::RefCell::new(Vec::new());
    for step in 0..4 {
        let view = ChildView { route, seq: 1, visible: whole, scroll: (0.0, 0.0), scale: 1.0, under: Some((ROOT, 1, (0.0, step as f32), (4, 2))) };
        areas.borrow_mut().push(0.0);
        scratch.pixels_over(size, view, whole, |c, r| {
            c.fill_rect(r, Color::rgb(step, 0, 0));
            c.fill_rect(dialog.intersect(&r), Color::WHITE);
            *areas.borrow_mut().last_mut().unwrap() += r.w * r.h;
        }, |c| c.fill_rect(dialog, Color::WHITE));
        let c = scratch.canvas.as_ref().unwrap();
        assert!((0..70).all(|y| (0..90).all(|x| c.data[y * 90 + x] & 0xff_ffff == if dialog.contains(x as f32 + 0.5, y as f32 + 0.5) { 0xff_ffff } else { u32::from(step) << 16 })), "step {step}");
    }
    let areas = areas.into_inner();
    assert!(areas[..2] == [6300.0; 2] && areas[2] == areas[3] && areas[2] <= 6300.0 - 48.0 * 32.0, "{areas:?}");
}

/// The box for a frame that did not start takes the pixels of the frame, not
/// those of a bar that the page keeps above it, nor its taps.
#[test]
fn a_placeholder_stays_under_the_fixed_bar_of_the_page() {
    use super::super::placeholder::{Kind, Stopped};
    let bar = Rect::new(0.0, 20.0, W as f32, 16.0);
    let root = frame(W, H, |x, y| if inside(x, y) { remote_frame_color(1) } else { page_pixel(x, y) },
        vec![boxed(W, VIEW, LayerMotion::Fixed, vec![(bar, Color::rgb(0, 0, 255))])]);
    let mut tree = Tree::default();
    node(&mut tree, ROOT, BOX, RemoteAnchor::Document, child());
    tree.nodes[0].document = None;
    tree.nodes[0].stopped = Some(Stopped::new(Kind::ProcessLimit, Some(&Request::get(Url::parse_absolute("https://child.test/").unwrap()))));
    for scroll in [0, 17, 29] {
        let mut dst = window(&mut tree, &root, scroll as f32);
        let area = Rect::new(0.0, TOP as f32, W as f32, VIEW as f32);
        tree.collect_holes(&root, area, 1.0);
        assert_eq!(tree.placeholders().count(), 1);
        tree.paint_holes(&root, &mut dst, |canvas, rect, _, _| canvas.fill_rect(rect, Color::rgb(250, 250, 0)));
        let in_bar = |y: u32| (20..36).contains(&y);
        check(&dst, |x, y| match () {
            _ if in_bar(y) => 0x0000ff,
            _ if inside(x, y + scroll) => 0xfafa00,
            _ => page_pixel(x, y + scroll),
        }, &format!("scroll {scroll}"));
        let mut boxes = 0;
        for y in 0..VIEW {
            let hit = tree.display.hole_at(BOX.0 as f32 + 2.5, y as f32 + 0.5, (0.0, scroll as f32)).is_some();
            assert_eq!(hit, inside(BOX.0, y + scroll) && !in_bar(y), "scroll {scroll}, line {y}");
            boxes += u32::from(hit);
        }
        assert!(boxes > 0, "scroll {scroll}");
    }
}
