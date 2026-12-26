//! Keyboard scrolling through the content thread: the pressed scroll
//! container scrolls (and the UI is told not to scroll the viewport
//! itself), otherwise the viewport does.
use super::*;

const PAGE: &str = r#"<!doctype html><body style="margin:0">
<div id=box style="overflow:auto;height:300px;width:400px"><div style="height:2000px">inner</div></div>
<div style="height:5000px">outer</div>"#;

fn eval(h: &ContentHandle, rx: &Received, source: &str) -> String {
    h.send(ToContent::Eval(source.into()));
    let (_, result) = wait_for(rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::EvalResult(_))).expect("eval reply");
    let FromContent::EvalResult(result) = result else { unreachable!() };
    result.trim_matches(|c| c == '\'' || c == '"').to_string()
}

fn press(h: &ContentHandle, key: &str) {
    for pressed in [true, false] {
        h.send(ToContent::Key(KeyInput { key: key.into(), pressed, ..Default::default() }));
    }
}

fn click(h: &ContentHandle, x: f32, y: f32) {
    let mods = rabbithole_engine::Modifiers::default();
    h.send(ToContent::PointerDown { x, y, button: 0, mods, click_count: 1 });
    h.send(ToContent::PointerUp { x, y, button: 0, mods, inside: true });
}

#[test]
fn keys_scroll_the_pressed_container_then_the_viewport() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, PAGE);
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("initial frame");
    // Inside the box: it scrolls, the page does not, and the UI learns that
    // scroll keys must reach the page.
    click(&h, 100.0, 100.0);
    wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::State(s) if s.inner_scroll_target)).expect("inner scroll target state");
    press(&h, "ArrowDown");
    press(&h, "PageDown");
    assert_eq!(eval(&h, &rx, "document.getElementById('box').scrollTop + '|' + scrollY"), "300|0");
    // Below it: the viewport scrolls, and the UI is told where.
    click(&h, 100.0, 450.0);
    wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::State(s) if !s.inner_scroll_target)).expect("viewport target state");
    press(&h, "End");
    wait_for(&rx, 1, Duration::from_secs(10), |m| matches!(m, FromContent::ScrollTo { y, .. } if *y > 4000.0)).expect("viewport scroll sent to the UI");
    assert_eq!(eval(&h, &rx, "document.getElementById('box').scrollTop + '|' + (scrollY > 4000)"), "300|true");
}

#[test]
fn a_scroll_by_the_user_ends_once_the_ui_lets_go() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, PAGE);
    wait_for(&rx, 1, Duration::from_secs(10), is_frame).expect("initial frame");
    eval(&h, &rx, "window.ends = []; document.addEventListener('scrollend', () => ends.push(scrollY)); 0");
    h.send(ToContent::ScrollHeld(true));
    for y in [50.0, 100.0, 150.0] {
        h.send(ToContent::Scroll { x: 0.0, y });
    }
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(eval(&h, &rx, "ends.join()"), "");
    h.send(ToContent::ScrollHeld(false));
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while eval(&h, &rx, "ends.join()").is_empty() && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(eval(&h, &rx, "ends.join()"), "150");
}
