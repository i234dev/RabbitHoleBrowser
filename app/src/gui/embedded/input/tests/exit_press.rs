use super::*;
use crate::gui::embedded::Fullscreen;
use crate::gui::tab::{Tab, ACTIVATION};
use rabbithole_engine::gfx::Canvas;

fn leaving(depth: usize) -> (Tab, Vec<Route>, Vec<Inbox>, Inbox) {
    let (mut tree, routes, children) = nest(&vec![(None, (300.0, 300.0)); depth]);
    let (root, inbox) = ContentHandle::detached(1, 1, None);
    let mut tab = Tab::new(1);
    tab.content = Some(root);
    for node in &mut tree.nodes {
        node.fullscreen = Fullscreen::Shown;
        node.spec.fullscreen = true;
        node.document.as_mut().unwrap().state.fullscreen = true;
    }
    tab.state = tree.root_state(PageState { fullscreen: true, ..Default::default() });
    tab.embeds = tree;
    tab.uncover();
    assert!(matches!(inbox().as_slice(), [ToContent::ExitFullscreen]));
    assert_eq!(tab.embeds.exiting_frame(), routes.last().copied());
    (tab, routes, children, Box::new(inbox))
}

fn left(tab: &mut Tab) {
    tab.state = tab.embeds.root_state(PageState::default());
    tab.fullscreen_ended();
    for node in &mut tab.embeds.nodes {
        node.fullscreen = Fullscreen::None;
        node.spec.fullscreen = false;
        node.document.as_mut().unwrap().state.fullscreen = false;
    }
}

fn down(x: f32) -> ToContent {
    ToContent::PointerDown { x, y: 75.0, button: 0, click_count: 1, mods: Modifiers::default() }
}

fn up(x: f32) -> ToContent {
    ToContent::PointerUp { x, y: 75.0, button: 0, inside: true, mods: Modifiers::default() }
}

fn click(tab: &Tab, x: f32) {
    tab.send(down(x));
    tab.send(up(x));
}

fn got_click(inbox: &Inbox, at: f32) {
    assert!(matches!(inbox().as_slice(), [
        ToContent::PointerDown { x, button: 0, .. },
        ToContent::PointerUp { x: x1, button: 0, inside: true, .. }
    ] if (*x, *x1) == (at, at)));
}

#[test]
fn the_busy_owner_and_every_ancestor_must_have_left_before_a_press_counts() {
    let (mut tab, routes, children, owner) = leaving(2);
    let touch = tab.embeds.touch_target((60.0, 75.0), tab.scroll);
    assert_eq!(touch, Some((routes[1].epoch, 60, 75)));
    tab.embeds.display.invalidate();
    assert_eq!(tab.embeds.touch_target((60.0, 75.0), tab.scroll), touch);
    assert_eq!(tab.embeds.target((60.0, 75.0), tab.scroll), Target::Blocked);
    click(&tab, 60.0);
    let released = Instant::now();
    tab.embeds.display = Display::staged(&[(routes[0], None), (routes[1], None)], 300);
    tab.finish_fullscreen_press();
    assert!(children[1]().is_empty() && tab.presses.take(ACTIVATION).is_none());
    left(&mut tab);
    tab.embeds.nodes[0].spec.fullscreen = true;
    tab.finish_fullscreen_press();
    assert!(children[1]().is_empty() && tab.presses.take(ACTIVATION).is_none());
    tab.embeds.nodes[0].spec.fullscreen = false;
    tab.embeds.nodes[0].document.as_mut().unwrap().revision = 1;
    tab.finish_fullscreen_press();
    assert!(children[1]().is_empty() && tab.presses.take(ACTIVATION).is_none());
    tab.embeds.nodes[0].document.as_mut().unwrap().revision = 0;
    tab.finish_fullscreen_press();
    tab.finish_fullscreen_press();
    got_click(&children[1], 60.0);
    assert!(owner().is_empty() && children[0]().is_empty());
    assert!(tab.presses.take(ACTIVATION).unwrap().at <= released);
    tab.state.fullscreen = true;
    assert!(tab.covers_window());
}

#[test]
fn only_exposed_marker_pixels_survive_the_gap_between_the_two_rasters() {
    let (mut tab, routes, children, owner) = leaving(1);
    left(&mut tab);
    let old = tab.embeds.nodes[0].document.as_mut().unwrap().frame.take().unwrap();
    let mut canvas = Canvas::new(300, 300);
    let marker = rabbithole_engine::remote_frame_color(1);
    canvas.data.fill(marker);
    canvas.data[75 * 300 + 50] = marker ^ 1;
    let original = canvas.data.clone();
    let area = Rect::new(0.0, 0.0, 300.0, 300.0);
    let root = frame((300.0, 300.0), Vec::new());
    tab.embeds.present(&root, &mut canvas, area, tab.scroll, 1.0);
    assert_eq!(canvas.data, original);
    assert!(tab.embeds.exit_point((50.0, 75.0), tab.scroll).is_none());
    assert_eq!(tab.embeds.target((60.0, 75.0), tab.scroll), Target::Blocked);
    click(&tab, 60.0);
    tab.finish_fullscreen_press();
    assert!(owner().is_empty() && children[0]().is_empty() && tab.presses.take(ACTIVATION).is_none());
    tab.embeds.nodes[0].document.as_mut().unwrap().frame = Some(old);
    tab.embeds.display = Display::staged(&[(routes[0], None)], 300);
    tab.finish_fullscreen_press();
    got_click(&children[0], 60.0);
    assert!(owner().is_empty());
}

#[test]
fn an_unidentified_pixel_while_the_view_is_stale_grants_nothing() {
    let (mut tab, _, children, owner) = leaving(1);
    tab.embeds.display.invalidate();
    click(&tab, 310.0);
    left(&mut tab);
    tab.finish_fullscreen_press();
    assert!(children[0]().is_empty() && owner().is_empty());
    assert!(tab.presses.take(ACTIVATION).is_none());
    tab.state.fullscreen = true;
    assert!(!tab.covers_window());
}

#[test]
fn an_exit_reported_by_the_page_itself_also_protects_the_press() {
    let (mut tab, routes, children, owner) = leaving(1);
    // No browser exit request. The page's state arrives before its layout.
    tab.embeds.cancel_fullscreen_exit();
    tab.state = tab.embeds.root_state(PageState::default());
    tab.fullscreen_ended();
    assert_eq!(tab.embeds.exiting_frame(), Some(routes[0]));
    click(&tab, 60.0);
    tab.finish_fullscreen_press();
    assert!(children[0]().is_empty() && tab.presses.take(ACTIVATION).is_none());
    left(&mut tab);
    tab.finish_fullscreen_press();
    got_click(&children[0], 60.0);
    assert!(owner().is_empty());
}

#[test]
fn the_slot_is_bounded_and_can_resume_before_the_button_is_released() {
    let (mut tab, _, children, owner) = leaving(1);
    for x in 1..100 { click(&tab, x as f32); }
    tab.send(down(110.0));
    left(&mut tab);
    tab.finish_fullscreen_press();
    tab.send(up(110.0));
    got_click(&children[0], 110.0);
    assert!(owner().is_empty());
}

#[test]
fn expiring_a_press_gives_no_activation_even_if_its_release_arrives_late() {
    for late_up in [false, true] {
        let (mut tab, _, children, owner) = leaving(1);
        tab.presses.grant();
        tab.presses.age(ACTIVATION * 2);
        tab.send(down(60.0));
        if !late_up { tab.send(up(60.0)); }
        let deadline = tab.embeds.exit_deadline(Instant::now()).unwrap();
        assert!(tab.embeds.exit_deadline(deadline).is_none());
        left(&mut tab);
        if late_up { tab.send(up(60.0)); }
        tab.finish_fullscreen_press();
        assert!(owner().is_empty() && children[0]().is_empty());
        assert!(tab.presses.take(ACTIVATION).is_none());
        tab.state.fullscreen = true;
        assert!(!tab.covers_window());
    }
}

#[test]
fn a_held_press_waits_for_a_slow_owner_and_another_takes_its_place() {
    let ms = std::time::Duration::from_millis;
    let (mut tab, _, children, owner) = leaving(1);
    click(&tab, 60.0);
    tab.embeds.input.exit.age(ms(2500));
    tab.finish_fullscreen_press();
    assert!(children[0]().is_empty());
    left(&mut tab);
    tab.finish_fullscreen_press();
    got_click(&children[0], 60.0);
    assert!(owner().is_empty());
    // Long after the exit nothing more is held, nor is the first press delivered.
    let (mut tab, _, children, _) = leaving(1);
    click(&tab, 60.0);
    tab.embeds.input.exit.age(ms(1500));
    click(&tab, 70.0);
    assert!(tab.embeds.exiting_frame().is_none());
    left(&mut tab);
    tab.finish_fullscreen_press();
    assert!(!children[0]().iter().any(|m| matches!(m, ToContent::PointerDown { x, .. } if *x == 60.0)));
}

#[test]
fn a_moved_covered_replaced_or_abandoned_player_gets_no_click() {
    for change in ["moved", "owner", "sibling", "document", "paused", "drag", "scroll"] {
        let (mut tab, routes, children, owner) = leaving(1);
        tab.send(down(60.0));
        tab.send(up(if change == "drag" { 120.0 } else { 60.0 }));
        left(&mut tab);
        match change {
            "moved" => tab.embeds.display = Display::staged(&[(routes[0], Some([1.0, 0.0, 0.0, 1.0, 16.0, 0.0]))], 300),
            "owner" => tab.embeds.display = Display::staged(&[], 300),
            "sibling" => tab.embeds.display = Display::staged(&[(NEXT, None)], 300),
            "document" => tab.document += 1,
            "paused" => { tab.embeds.cancel_input(); tab.embeds.resume_input(); }
            "scroll" => {
                tab.scroll = (0.0, 5.0);
                tab.send(ToContent::Scroll { x: 0.0, y: 5.0 });
                assert!(matches!(owner().as_slice(), [ToContent::Scroll { .. }]));
                tab.scroll = (0.0, 0.0);
            }
            "drag" => {}
            _ => unreachable!(),
        }
        tab.finish_fullscreen_press();
        tab.embeds.display = Display::staged(&[(routes[0], None)], 300);
        tab.finish_fullscreen_press();
        assert!(owner().is_empty() && children[0]().is_empty(), "{change}");
        assert!(tab.presses.take(ACTIVATION).is_none(), "{change}");
    }
}
