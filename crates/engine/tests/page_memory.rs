//! Loading a heavy page and then dropping it returns (almost) all of its
//! memory: nothing process- or thread-wide keeps the old document's data.
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering};

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

struct Counting;
static LIVE: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, Ordering::Relaxed);
        System.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Ordering::Relaxed);
        System.dealloc(p, l)
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        LIVE.fetch_add(n as isize - l.size() as isize, Ordering::Relaxed);
        System.realloc(p, l, n)
    }
}

#[global_allocator]
static A: Counting = Counting;

const VIEW: Viewport = Viewport { width: 800.0, height: 600.0 };

fn heavy(n: usize) -> String {
    let mut css = String::new();
    for i in 0..400 {
        css.push_str(&format!(".c{i} {{ color: #{:06x}; margin: {}px; }} .c{i}:hover > span {{ opacity: .5 }}\n", i * 977 % 0xffffff, i % 9));
    }
    format!(
        r#"<!doctype html><title>Heavy</title><style>{css}</style><div id=root></div>
<script>
var keep = [];
var root = document.getElementById('root');
for (var i = 0; i < {n}; i++) {{
  var d = document.createElement('div');
  d.className = 'c' + (i % 400);
  d.innerHTML = '<span>item ' + i + '</span><b>' + i + '</b>';
  d.addEventListener('click', function () {{ keep.push(d); }});
  root.appendChild(d);
  keep.push({{ a: i, b: 'v' + i, c: [i, i + 1, i + 2], el: d }});
}}
for (var j = 0; j < 100000; j++) keep.push({{ k: j, s: 'str' + j, o: {{ x: j }} }});
setInterval(function () {{ keep.push(document.body); }}, 1000);
</script>"#
    )
}

fn settle(engine: &mut Engine) -> isize {
    // A trivial page, so per-engine state is in its steady shape.
    let page = engine.load_html("<!doctype html><title>x</title><p>hello</p>", Url::parse("https://example.test/").unwrap(), VIEW);
    drop(page);
    LIVE.load(Ordering::Relaxed)
}

#[test]
fn heavy_page_memory_is_returned_after_navigation() {
    let mut engine = Engine::new_bundled_fonts_only();
    // Warm up once so one-time state does not count.
    let mut page = engine.load_html(&heavy(500), Url::parse("https://example.test/").unwrap(), VIEW);
    engine.flush_display_list(&mut page);
    drop(page);
    let base = settle(&mut engine);
    let mut peak = 0;
    for _ in 0..3 {
        let mut page = engine.load_html(&heavy(3000), Url::parse("https://example.test/").unwrap(), VIEW);
        engine.flush_display_list(&mut page);
        peak = peak.max(LIVE.load(Ordering::Relaxed) - base);
        drop(page);
        let after = settle(&mut engine);
        let kept = after - base;
        eprintln!("peak {} KB, kept after navigation {} KB", peak / 1024, kept / 1024);
        assert!(kept < (peak / 10).max(2 << 20), "kept {} KB of a {} KB page", kept / 1024, peak / 1024);
    }
}
