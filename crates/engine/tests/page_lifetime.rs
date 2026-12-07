//! Documents that were navigated away from are freed: scripts that keep
//! closures, listeners, timers and observers referencing the DOM must not
//! keep the page or its realm alive once the page is dropped.
use std::sync::atomic::Ordering;

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport, LIVE_PAGES, LIVE_REALMS};

const VIEW: Viewport = Viewport { width: 800.0, height: 600.0 };

const HEAVY: &str = r#"<!doctype html><title>Heavy</title><div id=a>x</div><ul id=l></ul>
<script>
var keep = [];
for (var i = 0; i < 2000; i++) {
  var li = document.createElement('li');
  li.textContent = 'item ' + i;
  li.addEventListener('click', function () { keep.push(li); });
  document.getElementById('l').appendChild(li);
  keep.push({ el: li, f: function () { return li.parentNode; } });
}
new MutationObserver(function () { keep.push(document.body); }).observe(document.body, { childList: true, subtree: true });
setInterval(function () { keep.push(document.getElementById('a')); }, 1000);
setTimeout(function () { document.title = 'later'; }, 60000);
Promise.resolve().then(function () { keep.push(document); });
document.addEventListener('visibilitychange', function () { keep.push(window); });
window.addEventListener('resize', function () { keep.push(document.documentElement); });
</script>"#;

#[test]
fn dropped_pages_release_their_realms() {
    let mut engine = Engine::new_bundled_fonts_only();
    let base_pages = LIVE_PAGES.load(Ordering::Relaxed);
    let base_realms = LIVE_REALMS.load(Ordering::Relaxed);
    for round in 0..3 {
        let mut page = engine.load_html(HEAVY, Url::parse("https://example.test/").unwrap(), VIEW);
        engine.flush_display_list(&mut page);
        assert!(LIVE_PAGES.load(Ordering::Relaxed) > base_pages, "round {round}");
        assert!(LIVE_REALMS.load(Ordering::Relaxed) > base_realms, "round {round}: scripts ran in a realm");
        drop(page);
        assert_eq!(LIVE_PAGES.load(Ordering::Relaxed), base_pages, "round {round}: page leaked");
        assert_eq!(LIVE_REALMS.load(Ordering::Relaxed), base_realms, "round {round}: realm leaked");
    }
}
