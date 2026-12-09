//! Where the time goes when a heavy page is dropped at a navigation: each
//! big part is moved out and dropped on its own, timed (printed; the only
//! assertion is that the parts add up to the whole).
use std::time::{Duration, Instant};

use rabbithole_engine::net::Url;
use rabbithole_engine::script::js::alloc;
use rabbithole_engine::{defer_teardown, teardown_finish, Engine, Viewport};

#[global_allocator]
static A: alloc::RhAlloc = alloc::RhAlloc;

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
for (var j = 0; j < 200000; j++) keep.push({{ k: j, s: 'str' + j, o: {{ x: j }} }});
</script>"#
    )
}

fn timed<T>(name: &str, v: T, out: &mut Vec<(String, Duration)>) {
    let t = Instant::now();
    drop(v);
    out.push((name.to_string(), t.elapsed()));
}

fn main() {
    let mut engine = Engine::new_bundled_fonts_only();
    defer_teardown(true);
    for round in 0..2 {
        let mut page = engine.load_html(&heavy(9000), Url::parse("https://example.test/").unwrap(), VIEW);
        engine.flush_display_list(&mut page);
        let mut parts = Vec::new();
        let host = page.script.host.take();
        timed("script host (realm, heap parked)", host, &mut parts);
        timed("display list", std::mem::take(&mut page.display_list), &mut parts);
        timed("layout tree", std::mem::replace(&mut page.layout, rabbithole_engine::layout::LayoutTree::empty()), &mut parts);
        timed("styles", std::mem::replace(&mut page.styles, rabbithole_engine::style::StyledTree::empty()), &mut parts);
        timed("incremental state", std::mem::take(&mut page.incr), &mut parts);
        timed("images", std::mem::take(&mut page.images), &mut parts);
        timed("sheets", std::mem::take(&mut page.sheets), &mut parts);
        let nodes = page.doc.nodes.len();
        timed("document", std::mem::replace(&mut page.doc, rabbithole_engine::dom::Document::new()), &mut parts);
        let t = Instant::now();
        drop(page);
        parts.push(("rest of the page".into(), t.elapsed()));
        let total: Duration = parts.iter().map(|p| p.1).sum();
        eprintln!("round {round}: {nodes} DOM nodes, total {total:?}");
        for (n, d) in &parts {
            eprintln!("  {n:36} {d:?}");
        }
        teardown_finish();
        // The whole page at once, as at a navigation (passive parts and the
        // heap parked), then the teardown in 4 ms slices.
        let mut page = engine.load_html(&heavy(9000), Url::parse("https://example.test/").unwrap(), VIEW);
        engine.flush_display_list(&mut page);
        let t = Instant::now();
        drop(page);
        let at_commit = t.elapsed();
        let (mut slices, mut max) = (0, Duration::ZERO);
        let t = Instant::now();
        loop {
            let s = Instant::now();
            let more = rabbithole_engine::teardown_step(s + Duration::from_millis(4));
            max = max.max(s.elapsed());
            slices += 1;
            if !more {
                break;
            }
        }
        eprintln!("  whole page: drop at commit {at_commit:?}; teardown {slices} slices, max {max:?}, total {:?}", t.elapsed());
    }
}
