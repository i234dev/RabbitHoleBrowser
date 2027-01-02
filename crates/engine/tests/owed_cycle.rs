//! Removed documents are freed when nothing runs any more, also by an embedder that has no idle time.

use rabbithole_engine::{Engine, Viewport};
use std::time::{Duration, Instant};

const PAGE: &str = r#"<!doctype html><body><script>
var done = false;
(async () => {
  for (let i = 0; i < 40; i++) {
    const frame = document.body.appendChild(document.createElement('iframe'));
    const canvas = frame.contentDocument.body.appendChild(frame.contentDocument.createElement('canvas'));
    canvas.width = canvas.height = 2048;
    canvas.getContext('2d').fillRect(0, 0, 1, 1);
    canvas.getContext('2d').getImageData(0, 0, 1, 1);
    frame.remove();
    await new Promise(r => setTimeout(r, 0));
  }
  done = true;
})();
</script>"#;

#[test]
fn removed_documents_are_freed_without_idle_time() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    let base = rabbithole_net::Url::parse("https://frames.test/").unwrap();
    let mut page = engine.load_html(PAGE, base, Viewport { width: 640.0, height: 480.0 });
    let end = Instant::now() + Duration::from_secs(60);
    while engine.eval_in_page(&mut page, "done") != "true" {
        assert!(Instant::now() < end, "did not finish");
        engine.tick(&mut page);
    }
    // (Nothing ticks from here on, as between two commands of a remote client.)
    let before = rabbithole_script::canvas_pixel_bytes() >> 20;
    assert!(!engine.finish_owed_gc(&mut page, Instant::now() + Duration::from_secs(20)));
    if std::env::var_os("RH_GC_STRESS").is_some() {
        // (Idle collection is off in the stress modes: the cycle owed runs after tasks only.)
        let end = Instant::now() + Duration::from_secs(20);
        while rabbithole_script::canvas_pixel_bytes() >> 20 > 96 && Instant::now() < end {
            engine.tick(&mut page);
        }
    }
    let after = rabbithole_script::canvas_pixel_bytes() >> 20;
    println!("held {before} MiB, then {after} MiB");
    // (What the last turns made since the last request may wait for the next one.)
    assert!(after <= 96, "{after} MiB held, {before} before");
}
