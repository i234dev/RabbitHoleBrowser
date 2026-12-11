use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, ScrollMovement, Viewport};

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
<script>
var snap = document.getElementById('snap'), events = [], detachOnScroll = false;
snap.addEventListener('scroll', () => {
    events.push('scroll:' + snap.scrollTop);
    if (detachOnScroll) snap.remove();
});
snap.addEventListener('scrollend', () => events.push('end:' + snap.scrollTop));
</script>
"#;

const PLAIN: (f32, f32) = (30.0, 60.0);
const SNAP: (f32, f32) = (180.0, 60.0);

fn fixture(extra_style: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    let page = engine.load_html(
        &format!("{FIXTURE}<style>{extra_style}</style>"),
        Url::parse("https://example.test/scroll-snap").unwrap(),
        Viewport { width: 360.0, height: 560.0 },
    );
    (engine, page)
}

fn position(engine: &Engine, page: &Page, id: &str) -> f32 {
    let node = page.doc.element_by_id(id).expect("scroller in DOM");
    engine.element_scroll(page, node).expect("laid-out scroller").0.1
}

fn apply_steps(engine: &Engine, page: &mut Page, point: (f32, f32), deltas: &[f32]) {
    for &dy in deltas {
        assert!(matches!(engine.touch_scroll_delta(page, point, point, 0.0, dy), ScrollMovement::Element { .. }));
    }
}

fn events(engine: &Engine, page: &mut Page) -> String {
    engine.eval_in_page(page, "events.join(',')").trim_matches(['\'', '"']).to_owned()
}

#[test]
fn touch_scroll_snap_only_on_the_terminal() {
    let (engine, mut page) = fixture("");
    for _ in 0..6 {
        assert!(engine.scroll_at_view(&mut page, SNAP, SNAP, 0.0, 37.0));
    }
    engine.end_touch_scroll(&mut page);
    assert_eq!(position(&engine, &page, "snap"), 222.0, "legacy route without Begin");
    engine.eval_in_page(&mut page, "snap.scrollTop=0;events=[]");

    engine.begin_touch_scroll(&mut page);
    apply_steps(&engine, &mut page, PLAIN, &[37.0; 6]);
    engine.end_touch_scroll(&mut page);
    assert_eq!(position(&engine, &page, "plain"), 222.0);

    for (steps, raw, settled, trace) in [
        ([37.0; 6], 222.0, 0.0, "scroll:0,end:0"),
        ([37.0, 37.0, 37.0, 37.0, 37.0, 45.0], 230.0, 452.0, "scroll:452,end:452"),
    ] {
        engine.begin_touch_scroll(&mut page);
        apply_steps(&engine, &mut page, SNAP, &steps);
        assert!((position(&engine, &page, "snap") - raw).abs() < 0.001);
        engine.tick(&mut page);
        assert!((position(&engine, &page, "snap") - raw).abs() < 0.001);
        assert_eq!(events(&engine, &mut page), "");
        engine.end_touch_scroll(&mut page);
        engine.end_touch_scroll(&mut page);
        assert_eq!(position(&engine, &page, "snap"), settled);
        assert_eq!(events(&engine, &mut page), trace);
        engine.eval_in_page(&mut page, "snap.scrollTop=0;events=[]");
    }
}

#[test]
fn touch_scroll_snap_preserves_fractional_panel_positions() {
    for (style, travel, target) in [
        ("", 230.0, 452.0),
        (".scroller, section {height:226.25px}", 130.0, 226.25),
    ] {
        let (engine, mut page) = fixture(style);
        engine.begin_touch_scroll(&mut page);
        apply_steps(&engine, &mut page, SNAP, &[travel / 6.0; 6]);
        let raw = position(&engine, &page, "snap");
        assert!((raw - travel).abs() < 0.001 && (raw - target).abs() > 90.0);
        assert!(events(&engine, &mut page).is_empty());

        engine.end_touch_scroll(&mut page);
        engine.end_touch_scroll(&mut page);
        let offset = position(&engine, &page, "snap");
        assert!((offset - target).abs() < 0.001, "snap position {offset}, target {target}");
        let trace = events(&engine, &mut page);
        let positions: Vec<_> = trace.split(',').map(|entry| entry.split_once(':').unwrap()).collect();
        assert_eq!(positions.iter().map(|(name, _)| *name).collect::<Vec<_>>(), ["scroll", "end"]);
        for (_, value) in positions {
            assert!((value.parse::<f32>().unwrap() - target).abs() < 0.001, "{value} vs {target}");
        }
    }
}

#[test]
fn touch_scroll_snap_ties_follow_the_consumed_direction() {
    let (engine, mut page) = fixture("");
    for (start, delta, settled) in [(0.0, 226.0, 452.0), (452.0, -226.0, 0.0), (452.0, 230.0, 904.0)] {
        let node = page.doc.element_by_id("snap").unwrap();
        engine.set_element_scroll(&mut page, node, 0.0, start);
        engine.begin_touch_scroll(&mut page);
        apply_steps(&engine, &mut page, SNAP, &[delta]);
        engine.end_touch_scroll(&mut page);
        assert_eq!(position(&engine, &page, "snap"), settled);
    }
    engine.eval_in_page(&mut page, "snap.scrollTop=0;events=[]");
    engine.begin_touch_scroll(&mut page);
    apply_steps(&engine, &mut page, SNAP, &[452.0]);
    engine.end_touch_scroll(&mut page);
    assert_eq!(events(&engine, &mut page), "end:452", "aligned movement only needs scrollend at the terminal");
}

#[test]
fn touch_scroll_snap_cancel_handoff_and_script_scroll_stay_raw() {
    let (engine, mut page) = fixture("");
    for cancel in [0, 1, 2, 3] {
        engine.eval_in_page(&mut page, "snap.scrollTop=0;events=[]");
        engine.begin_touch_scroll(&mut page);
        apply_steps(&engine, &mut page, SNAP, &[222.0]);
        match cancel {
            0 => engine.cancel_touch_scroll(&mut page),
            1 => assert!(matches!(engine.touch_scroll_delta(&mut page, (355.0, 530.0), (355.0, 530.0), 0.0, 20.0), ScrollMovement::Unmoved)),
            2 => { engine.eval_in_page(&mut page, "snap.scrollTop=100;snap.scrollTop=222;events=[]"); }
            3 => apply_steps(&engine, &mut page, PLAIN, &[31.0]),
            _ => unreachable!(),
        }
        engine.end_touch_scroll(&mut page);
        assert_eq!(position(&engine, &page, "snap"), 222.0);
        assert_eq!(events(&engine, &mut page), "");
    }
}

#[test]
fn touch_scroll_snap_revalidates_on_end_and_after_scroll_callback() {
    let (engine, mut page) = fixture("");
    engine.begin_touch_scroll(&mut page);
    apply_steps(&engine, &mut page, SNAP, &[222.0]);
    engine.eval_in_page(&mut page, "detachOnScroll=true");
    engine.end_touch_scroll(&mut page);
    assert_eq!(events(&engine, &mut page), "scroll:0", "removed scroller must not receive scrollend");

    let (engine, mut page) = fixture("");
    engine.begin_touch_scroll(&mut page);
    apply_steps(&engine, &mut page, SNAP, &[222.0]);
    engine.eval_in_page(&mut page, "snap.style.scrollSnapType='none'");
    engine.end_touch_scroll(&mut page);
    assert_eq!(position(&engine, &page, "snap"), 222.0);
    assert_eq!(events(&engine, &mut page), "");
}

#[test]
fn touch_scroll_snap_leaves_unsupported_geometries_raw() {
    for extra_style in [
        "main { transform: translateX(10px) }",
        "#snap { scroll-padding-top: 40px }",
        "#snap section { scroll-margin-top: 10px }",
        "#snap section:last-child { scroll-snap-align: center }",
        "#snap section { height: 500px }",
        "#snap { overscroll-behavior-y: contain }",
        "#snap { scroll-snap-type: y proximity }",
    ] {
        let (engine, mut page) = fixture(extra_style);
        engine.begin_touch_scroll(&mut page);
        apply_steps(&engine, &mut page, SNAP, &[222.0]);
        engine.end_touch_scroll(&mut page);
        assert_eq!(position(&engine, &page, "snap"), 222.0, "{extra_style}");
        assert_eq!(events(&engine, &mut page), "", "{extra_style}");
    }
}
