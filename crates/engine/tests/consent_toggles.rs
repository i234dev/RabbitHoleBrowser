//! Rejecting a cookie dialog switches its purposes off one by one, with time
//! for the page in between: a panel that the page draws again has new ones.

use rabbithole_engine::consent::{Choice, ConsentDriver, ConsentStep};
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};
use std::time::{Duration, Instant};

const PANEL: &str = r#"
<div id=dialog style="position:fixed;left:0;top:0;width:500px;height:300px;z-index:100;background:#fff">
  <p>We and our partners use cookies to store and access information on your device. You can manage your consent to these cookies here.</p>
  <div id=purposes></div>
  <button onclick="this.remove(); draw(); save.style.display = ''">Cookie settings</button>
  <button id=save style="display:none" onclick="log.push('save'); dialog.remove()">Save settings</button>
</div>
<script>
  var log = [], drawn = 0;
  function draw() {
    drawn++;
    purposes.textContent = '';
    for (let i = 0; i < 3; i++) {
      const box = document.createElement('input'), panel = drawn;
      box.type = 'checkbox';
      box.checked = panel === 1;
      box.addEventListener('click', () => { log.push(panel + ':' + i + (box.isConnected ? '' : ' gone')); if (redrawn) draw(); });
      purposes.append(box);
    }
  }
</script>"#;

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;")
}

fn wait(engine: &Engine, page: &mut Page, time: Duration) {
    let end = Instant::now() + time;
    while Instant::now() < end || page.frames_loading() {
        let _ = engine.tick(page);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// What the dialog's page saw while the driver rejected it.
fn reject(html: &str, log: &str) -> String {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 900.0, height: 700.0 });
    wait(&engine, &mut page, Duration::from_millis(100));
    let mut driver = ConsentDriver::new(Choice::Reject, Instant::now());
    let mut now = Instant::now();
    let mut clicks = 0;
    for _ in 0..60 {
        now += Duration::from_millis(500);
        match driver.step(&engine, &mut page, now) {
            ConsentStep::Clicked { .. } => clicks += 1,
            ConsentStep::Finished(_) => break,
            ConsentStep::Idle => {}
        }
        wait(&engine, &mut page, Duration::from_millis(10));
    }
    format!("{clicks} {}", engine.eval_in_page(&mut page, log).trim_matches('\''))
}

#[test]
fn consent_toggles_are_switched_off_one_by_one() {
    let html = format!("<script>var redrawn = false;</script>{PANEL}");
    assert_eq!(reject(&html, "log.join()"), "5 1:2,1:1,1:0,save");
    let frame = format!("<iframe width=800 height=600 srcdoc=\"{}\"></iframe>", escape(&html));
    assert_eq!(reject(&frame, "frames[0].log.join()"), "5 1:2,1:1,1:0,save");
}

/// The first click draws the panel again, with its purposes off: the ones that
/// went get no click. (A guard: `dispatch_into` sees to it.)
#[test]
fn consent_toggles_that_the_page_replaced_are_left_alone() {
    let html = format!("<script>var redrawn = true;</script>{PANEL}");
    assert_eq!(reject(&html, "log.join()"), "5 1:2,save");
    let frame = format!("<iframe width=800 height=600 srcdoc=\"{}\"></iframe>", escape(&html));
    assert_eq!(reject(&frame, "frames[0].log.join()"), "5 1:2,save");
}
