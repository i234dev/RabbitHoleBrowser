//! Native media controls show what the media bindings last reported. The
//! state is neither style nor layout, so a change must repaint on its own
//! (a plain page with an `<audio controls>` stayed at `0:00 / 0:00` after
//! the file loaded, until something else on the page changed).

use rabbithole_dom::MediaUi;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

#[test]
fn controls_repaint_when_the_media_state_changes() {
    let mut e = Engine::new_bundled_fonts_only();
    let html = "<!doctype html><body style=\"margin:0\"><audio id=a controls style=\"display:block;width:400px\"></audio>";
    let mut page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 500.0, height: 100.0 });
    let before = e.snapshot(&page).rgba;
    let node = page.doc.element_by_id("a").expect("audio element");
    // What `mediaSetUi` does once the metadata is known and playback runs.
    page.doc.media_ui.insert(node, MediaUi { paused: false, time: 2.0, duration: 8.0, muted: false, volume: 1.0, buffered_end: 8.0 });
    // Scripts mark the document dirty after reporting the state.
    e.restyle(&mut page);
    let after = e.snapshot(&page).rgba;
    assert_ne!(before, after, "the controls show the new time and the pause button");
    // The same state again changes nothing.
    e.restyle(&mut page);
    assert_eq!(after, e.snapshot(&page).rgba);
}

#[test]
fn media_elements_get_a_script_host_without_scripts() {
    // Playback and the controls live in the media bindings: a page whose
    // only dynamic parts are `<audio>`/`<video>` needs a realm too.
    let mut e = Engine::new_bundled_fonts_only();
    let load = |e: &mut Engine, body: &str| {
        let html = format!("<!doctype html><body>{body}");
        e.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 500.0, height: 100.0 })
    };
    assert!(load(&mut e, "<audio controls></audio>").has_scripts(), "audio");
    assert!(load(&mut e, "<div><video controls></video></div>").has_scripts(), "video");
    assert!(!load(&mut e, "<p>static</p>").has_scripts(), "a static page stays without a realm");
}
