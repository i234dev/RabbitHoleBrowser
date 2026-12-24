//! An image can be there before the document's scripts are: its `load` or
//! `error` event waits until the parser would have created the element.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};
use std::time::{Duration, Instant};

const VP: Viewport = Viewport { width: 800.0, height: 600.0 };

fn engine() -> Engine {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.loader.prefetch_images = false;
    engine
}

/// The page as it is first painted, its scripts still to come, with every
/// image already answered.
fn painted(engine: &Engine, html: &str) -> Page {
    let base = Url::parse(&format!("file://{}/tests/fixtures/images/page.html", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let loaded = engine.loader.load_html(html, base, VP);
    let mut page = engine.build_page_unscripted(loaded, VP);
    settle(engine, &mut page);
    page
}

fn settle(engine: &Engine, page: &mut Page) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        engine.tick(page);
        if page.images_in_flight() == 0 || Instant::now() > deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    engine.tick(page);
}

#[test]
fn events_of_images_answered_before_the_scripts_are_not_lost() {
    let mut engine = engine();
    let mut page = painted(&engine, r#"<!doctype html>
        <link rel=preload as=image href="blue_40x20.png" onload="note('preload')">
        <script>var seen = []; function note(what) { seen.push(what); } onload = () => note('window');</script>
        <img src="red_20x10.png" onload="note('load')" onerror="note('wrong')">
        <img src="missing.png" onload="note('wrong')" onerror="note('error')">"#);
    assert!(page.next_script_due().is_none_or(|due| due > 0.0), "nothing to do until the scripts start: {:?}", page.next_script_due());
    engine.finish_page_load(&mut page);
    settle(&engine, &mut page);
    assert_eq!(engine.eval_in_page(&mut page, "seen.at(-1) + ':' + seen.sort().join()"), "'window:error,load,preload,window'");
}

#[test]
fn an_image_waits_only_for_the_scripts_before_it() {
    let mut engine = engine();
    let mut page = painted(&engine, r#"<!doctype html>
        <script>var seen = ['one'];</script>
        <img src="red_20x10.png" onload="seen.push('first image')">
        <script>seen.push('two')</script>
        <img src="blue_40x20.png" onload="seen.push('second image')">
        <script>seen.push('three')</script>"#);
    engine.start_page_load_scripts(&mut page);
    while !engine.continue_page_load(&mut page, Some(Duration::ZERO)) {
        engine.tick(&mut page);
    }
    settle(&engine, &mut page);
    assert_eq!(engine.eval_in_page(&mut page, "seen.join()"), "'one,first image,two,second image,three'");
}

#[test]
fn a_new_source_cancels_the_event_of_the_old_one() {
    let mut engine = engine();
    let mut page = painted(&engine, r#"<!doctype html>
        <img id=i src="red_20x10.png" onload="seen.push(this.naturalWidth)">
        <script>var seen = []; document.getElementById('i').src = 'blue_40x20.png';</script>"#);
    engine.finish_page_load(&mut page);
    settle(&engine, &mut page);
    assert_eq!(engine.eval_in_page(&mut page, "seen.join()"), "'40'");
}

#[test]
fn a_document_without_script_elements_keeps_its_image_events() {
    let mut engine = engine();
    let mut page = painted(&engine, r#"<!doctype html><img src="red_20x10.png" onload="document.title = 'loaded'">"#);
    engine.finish_page_load(&mut page);
    settle(&engine, &mut page);
    assert_eq!(engine.eval_in_page(&mut page, "document.title"), "'loaded'");
}
