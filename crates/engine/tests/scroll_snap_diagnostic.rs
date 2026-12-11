//! Private reproduction of an ordinary vertical mandatory snap container.
//! Invoke with `--ignored --nocapture` to see the known failure on 0.2.66.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};
use std::time::{Duration, Instant};

const FIXTURE: &str = r#"
<!doctype html>
<meta charset="utf-8">
<style>
html, body { margin: 0; height: 100%; overflow: hidden }
main { display: flex }
.scroller { width: 150px; height: 452px; overflow-y: auto }
#snap { scroll-snap-type: y mandatory }
section { height: 452px; scroll-snap-align: start }
</style>
<main>
  <div id="plain" class="scroller"><section>A</section><section>B</section><section>C</section></div>
  <div id="snap" class="scroller"><section>A</section><section>B</section><section>C</section></div>
</main>
"#;

fn report(engine: &Engine, page: &mut Page, name: &str) -> String {
    engine
        .eval_in_page(page, &format!(r#"
            (() => {{
                const box = document.getElementById('{name}');
                return [getComputedStyle(box).scrollSnapType, box.clientHeight,
                        box.scrollHeight, box.scrollTop].join('|');
            }})()
        "#))
        .trim_matches(['\'', '"'])
        .to_string()
}

#[test]
#[ignore = "known failure while end-of-scroll snapping is unimplemented"]
fn ordinary_mandatory_scroll_settles_on_a_panel() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(
        FIXTURE,
        Url::parse("https://example.test/scroll-snap").unwrap(),
        Viewport { width: 360.0, height: 560.0 },
    );
    assert_eq!(report(&engine, &mut page, "plain"), "none|452|1356|0");
    assert_eq!(report(&engine, &mut page, "snap"), "y mandatory|452|1356|0");
    let plain = page.doc.element_by_id("plain").unwrap();
    let snap = page.doc.element_by_id("snap").unwrap();

    for (node, point) in [(plain, (30.0, 60.0)), (snap, (180.0, 60.0))] {
        // Exercise the same hit-testing and scroll update used by each
        // TouchScroll message. An Android gesture, including its timed
        // release or fling, is outside this host fixture.
        for _ in 0..6 {
            let target = page.layout.scroll_container_under(&page.doc, point, point).unwrap();
            assert_eq!(target.node, node);
            assert!(engine.scroll_at_view(&mut page, point, point, 0.0, 37.0));
            engine.tick(&mut page);
        }
    }
    let deadline = Instant::now() + Duration::from_millis(350);
    while Instant::now() < deadline {
        engine.tick(&mut page);
        engine.present(&mut page);
        std::thread::sleep(Duration::from_millis(16));
    }

    let plain_y = engine.element_scroll(&page, plain).unwrap().0.1;
    let snap_y = engine.element_scroll(&page, snap).unwrap().0.1;
    eprintln!("after six 37 px deltas and 350 ms of ticks, plain={plain_y} snap={snap_y}");
    eprintln!("CSSOM plain: {}", report(&engine, &mut page, "plain"));
    eprintln!("CSSOM snap: {}", report(&engine, &mut page, "snap"));
    assert_eq!(plain_y, 222.0, "ordinary scrolling must keep the requested position");
    assert!(
        [0.0, 452.0, 904.0].iter().any(|offset| (snap_y - offset).abs() < 0.5),
        "vertical mandatory scrolling stopped between panel positions at {snap_y} px"
    );
}
