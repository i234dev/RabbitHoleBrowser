//! Sizes a page chooses for canvases, bitmaps and image data: what cannot be
//! allocated is refused with an error; it never takes the process down.

use rabbithole_engine::{Engine, Viewport};
use std::time::{Duration, Instant};

const PAGE: &str = r#"<!doctype html><body><script>
var out = [], done = false;
const BIG = 100000000;
function canvas(w, h) { const c = document.createElement('canvas'); c.width = w; c.height = h; return c; }
function named(f) { try { return String(f()); } catch (e) { return e.name; } }
function settled(f) { try { return f().then(String, e => e.name); } catch (e) { return Promise.resolve(e.name); } }
async function main() {
  const cases = {
    url: () => canvas(BIG, BIG).toDataURL(),
    blob: () => new Promise(r => canvas(BIG, BIG).toBlob(b => r(b))),
    drawnInto: () => { const c = canvas(BIG, BIG), x = c.getContext('2d'); x.fillRect(0, 0, 10, 10); return x.getImageData(1, 1, 1, 1).data[3]; },
    drawnFrom: () => { const x = canvas(10, 10).getContext('2d'); x.drawImage(canvas(BIG, BIG), 0, 0); return x.getImageData(1, 1, 1, 1).data[3]; },
    pattern: () => canvas(10, 10).getContext('2d').createPattern(canvas(BIG, BIG), 'repeat'),
    resized: () => { const c = canvas(10, 10), x = c.getContext('2d'); x.fillRect(0, 0, 10, 10); c.width = BIG; c.height = BIG; x.fillRect(0, 0, 10, 10); c.width = c.height = 10; x.fillRect(0, 0, 10, 10); return x.getImageData(1, 1, 1, 1).data[3]; },
    shown: () => { const c = canvas(BIG, BIG); document.body.appendChild(c); c.getContext('2d').fillRect(0, 0, 10, 10); return c.offsetWidth > 0; },
    wide: () => canvas(2000000000, 1).toDataURL(),
    captured: () => canvas(BIG, BIG).captureStream(),
    getImageData: () => canvas(10, 10).getContext('2d').getImageData(0, 0, BIG, BIG).data.length,
    getImageDataExtreme: () => canvas(10, 10).getContext('2d').getImageData(-2147483648, -2147483648, 2147483647, 2147483647).data.length,
    createImageData: () => canvas(10, 10).getContext('2d').createImageData(BIG, BIG).data.length,
    imageData: () => new ImageData(BIG, BIG).data.length,
    bitmapOfCanvas: () => createImageBitmap(canvas(BIG, BIG)),
    bitmapOfCanvasCropped: () => createImageBitmap(canvas(BIG, BIG), 0, 0, 10, 10),
    bitmapCrop: () => createImageBitmap(canvas(10, 10), 0, 0, BIG, BIG),
    bitmapResized: () => createImageBitmap(canvas(10, 10), { resizeWidth: 20000, resizeHeight: 20000 }),
    offscreen: () => new OffscreenCanvas(BIG, BIG).getContext('2d').getImageData(1, 1, 1, 1).data[3],
    offscreenBlob: () => new OffscreenCanvas(BIG, BIG).convertToBlob(),
    offscreenBitmap: () => createImageBitmap(new OffscreenCanvas(BIG, BIG)),
    offscreenTransfer: () => { const c = new OffscreenCanvas(BIG, BIG); c.getContext('2d'); return c.transferToImageBitmap(); },
    offscreenResized: () => { const c = new OffscreenCanvas(10, 10); c.getContext('2d'); c.width = BIG; c.height = BIG; return c.width; },
    // (No context, or a drawing buffer that was made smaller.)
    webgl: () => { const gl = canvas(BIG, BIG).getContext('webgl'); if (!gl) return 'bounded'; gl.clear(gl.COLOR_BUFFER_BIT); return gl.drawingBufferWidth < BIG && gl.drawingBufferHeight < BIG ? 'bounded' : 'over'; },
    webglSource: () => { const gl = canvas(10, 10).getContext('webgl'); gl.bindTexture(gl.TEXTURE_2D, gl.createTexture()); gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, canvas(BIG, BIG)); return gl.getError() !== 0; },
    usual: () => { const c = canvas(4096, 4096), x = c.getContext('2d'); x.fillRect(4000, 4000, 10, 10); return x.getImageData(4001, 4001, 1, 1).data[3]; },
  };
  for (const [name, run] of Object.entries(cases)) {
    // (Said before it runs: a case that ends the process is the last one.)
    console.log('case ' + name);
    out.push(name + ':' + await settled(async () => await run()));
  }
  done = true;
}
main();
</script>"#;

/// Runs `page` until it sets `done`, and returns its `out`.
fn run(source: &str) -> Vec<String> {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    let base = rabbithole_net::Url::parse("https://canvas.test/").unwrap();
    let mut page = engine.load_html(source, base, Viewport { width: 640.0, height: 480.0 });
    let end = Instant::now() + Duration::from_secs(60);
    while engine.eval_in_page(&mut page, "done") != "true" {
        for line in page.take_console() {
            eprintln!("{}", line.1);
        }
        assert!(Instant::now() < end, "did not finish: {}", engine.eval_in_page(&mut page, "out.join(' ')"));
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(2));
    }
    let got = engine.eval_in_page(&mut page, "out.join(' ')");
    got.trim_matches('\'').split(' ').map(str::to_string).collect()
}

#[test]
fn sizes_that_cannot_be_allocated_are_refused() {
    let want = "url:data:, blob:null drawnInto:0 drawnFrom:0 pattern:null resized:255 shown:true wide:data:, captured:null \
        getImageData:RangeError getImageDataExtreme:RangeError createImageData:RangeError imageData:RangeError \
        bitmapOfCanvas:InvalidStateError bitmapOfCanvasCropped:InvalidStateError bitmapCrop:InvalidStateError bitmapResized:InvalidStateError \
        offscreen:0 offscreenBlob:IndexSizeError offscreenBitmap:InvalidStateError offscreenTransfer:InvalidStateError offscreenResized:100000000 \
        webgl:bounded webglSource:true usual:255";
    assert_eq!(run(PAGE), want.split_whitespace().collect::<Vec<_>>());
}

/// A page whose `cases` run in order; `out` is `name:answer`.
fn page(cases: &str) -> String {
    let (start, rest) = PAGE.split_once("  const cases = {").unwrap();
    let (_, end) = rest.split_once("  };\n").unwrap();
    format!("{start}  const cases = {{{cases}  }};\n{end}")
}

const BUDGET: &str = r#"
    held: () => { window.held = [0, 1, 2, 3].map(() => { const c = new OffscreenCanvas(8192, 8192); c.getContext('2d').fillRect(0, 0, 1, 1); return c; }); return held.map(c => c.getContext('2d').getImageData(0, 0, 1, 1).data[3]).join('/'); },
    offscreen: () => { window.more = new OffscreenCanvas(10, 10); const x = more.getContext('2d'); x.fillRect(0, 0, 10, 10); return x.getImageData(1, 1, 1, 1).data[3]; },
    element: () => { const x = canvas(8192, 8192).getContext('2d'); x.fillRect(0, 0, 10, 10); return x.getImageData(1, 1, 1, 1).data[3]; },
    bitmap: () => createImageBitmap(new ImageData(10, 10)),
    pattern: () => canvas(10, 10).getContext('2d').createPattern(new ImageData(10, 10), 'repeat'),
    webgl: () => new OffscreenCanvas(10, 10).getContext('webgl') ? 'context' : 'none',
    webglElement: () => canvas(10, 10).getContext('webgl') ? 'context' : 'none',
    released: () => { held[3].width = 0; const x = new OffscreenCanvas(10, 10).getContext('2d'); x.fillRect(0, 0, 10, 10); return x.getImageData(1, 1, 1, 1).data[3]; },
    releasedWebgl: async () => { const gl = new OffscreenCanvas(2048, 2048).getContext('webgl'); if (!gl) return 'none'; gl.canvas.width = 0; const b = await createImageBitmap(new ImageData(1, 1), { resizeWidth: 8000, resizeHeight: 8000 }), w = b.width; b.close(); return w; },
    large: async () => { window.big = await createImageBitmap(new ImageData(1, 1), { resizeWidth: 8000, resizeHeight: 8000 }); return big.width; },
    second: () => createImageBitmap(new ImageData(1, 1), { resizeWidth: 8000, resizeHeight: 8000 }),
    closed: async () => { big.close(); return (await createImageBitmap(new ImageData(1, 1), { resizeWidth: 8000, resizeHeight: 8000 })).width; },
"#;

#[test]
fn a_realm_holds_only_so_many_pixels() {
    let want = "held:255/255/255/255 offscreen:0 element:255 bitmap:InvalidStateError pattern:null webgl:none webglElement:context released:255 \
        releasedWebgl:8000 large:8000 second:InvalidStateError closed:8000";
    assert_eq!(run(&page(BUDGET)), want.split_whitespace().collect::<Vec<_>>());
}

#[test]
fn the_largest_canvas_still_works() {
    let cases = "    largest: () => { const x = canvas(16384, 16384).getContext('2d'); x.fillRect(16000, 16000, 10, 10); return x.getImageData(16001, 16001, 1, 1).data[3]; },\n";
    assert_eq!(run(&page(cases)), ["largest:255"]);
}

// Far more than the budget in all, each dropped before the next; no waiting
// and no collection asked for from outside.
const TEMPORARY: &str = r#"
    offscreen: () => { let read = 0; for (let i = 0; i < 12; i++) { const x = new OffscreenCanvas(8192, 8192).getContext('2d'); x.fillRect(0, 0, 1, 1); read += x.getImageData(0, 0, 1, 1).data[3] === 255; } return read; },
    webgl: () => { let made = 0; for (let i = 0; i < 100; i++) { const gl = new OffscreenCanvas(2048, 2048).getContext('webgl'); if (!gl) break; made++; } return made; },
    bitmaps: async () => { let made = 0; for (let i = 0; i < 12; i++) made += (await createImageBitmap(new ImageData(1, 1), { resizeWidth: 8192, resizeHeight: 8192 })).width === 8192; return made; },
    patterns: () => { const source = new OffscreenCanvas(8192, 8192); source.getContext('2d'); const x = canvas(10, 10).getContext('2d'); let made = 0; for (let i = 0; i < 12; i++) made += !!x.createPattern(source, 'repeat'); return made; },
    elements: () => { let read = 0; for (let i = 0; i < 6; i++) { const x = canvas(8192, 8192).getContext('2d'); x.fillRect(0, 0, 1, 1); read += x.getImageData(0, 0, 1, 1).data[3] === 255; } return read; },
    after: () => { const x = new OffscreenCanvas(10, 10).getContext('2d'); x.fillRect(0, 0, 10, 10); return x.getImageData(1, 1, 1, 1).data[3]; },
"#;

const TEMPORARY_ANSWERS: [&str; 6] = ["offscreen:12", "webgl:100", "bitmaps:12", "patterns:12", "elements:6", "after:255"];

#[test]
fn temporary_canvases_bitmaps_and_patterns_never_fill_the_budget() {
    assert_eq!(run(&page(TEMPORARY)), TEMPORARY_ANSWERS);
}

#[test]
fn a_worker_frees_its_temporary_canvases() {
    let cases = TEMPORARY.split("    elements:").next().unwrap().replace("canvas(10, 10)", "new OffscreenCanvas(10, 10)");
    let worker = format!(
        "const canvas = null; (async () => {{ const out = []; const cases = {{{cases}}}; for (const [name, run] of Object.entries(cases)) {{ try {{ out.push(name + ':' + await run()); }} catch (e) {{ out.push(name + ':' + e.name); }} }} postMessage(out.join(' ')); }})();"
    );
    let source = format!(
        "<!doctype html><body><script>var out = [], done = false; const w = new Worker(URL.createObjectURL(new Blob([{}], {{ type: 'text/javascript' }}))); w.onmessage = e => {{ out = e.data.split(' '); done = true; }};</script>",
        js_string(&worker)
    );
    assert_eq!(run(&source), TEMPORARY_ANSWERS[..4]);
}

fn js_string(text: &str) -> String {
    format!("`{}`", text.replace('\\', "\\\\").replace('`', "\\`").replace("${", "\\${"))
}

/// `case` run on `setup` with the `nth` pixel allocation failing, then `after`.
fn with_failed_allocation(nth: u32, setup: &str, case: &str, after: &str) -> String {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    let base = rabbithole_net::Url::parse("https://canvas.test/").unwrap();
    let mut page = engine.load_html("<!doctype html><body>", base, Viewport { width: 640.0, height: 480.0 });
    engine.eval_in_page(&mut page, &format!("var out = 'pending'; {setup}"));
    rabbithole_script::fail_canvas_allocation(nth);
    engine.eval_in_page(&mut page, &format!("(async () => {{ try {{ out = String(await (() => {{ {case} }})()); }} catch (e) {{ out = e.name; }} }})()"));
    let end = Instant::now() + Duration::from_secs(30);
    while engine.eval_in_page(&mut page, "out").trim_matches('\'') == "pending" {
        assert!(Instant::now() < end, "did not finish");
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(2));
    }
    rabbithole_script::fail_canvas_allocation(0);
    let answer = engine.eval_in_page(&mut page, "out").trim_matches('\'').to_string();
    let after = engine.eval_in_page(&mut page, after).trim_matches('\'').to_string();
    format!("{answer} {after}")
}

#[test]
fn a_failed_allocation_leaves_the_page_alive() {
    // A drawn canvas; `still` draws on a new one afterwards.
    let drawn = "var c = document.createElement('canvas'); c.width = c.height = 8; var x = c.getContext('2d'); x.fillRect(0, 0, 8, 8);";
    let still = "(() => { const n = document.createElement('canvas'), y = n.getContext('2d'); y.fillRect(0, 0, 8, 8); return y.getImageData(1, 1, 1, 1).data[3]; })()";
    let offscreen = "var o = new OffscreenCanvas(8, 8); o.getContext('2d').fillRect(0, 0, 8, 8);";
    let cases = [
        ("create", "", "const n = document.createElement('canvas'), y = n.getContext('2d'); y.fillRect(0, 0, 8, 8); return y.getImageData(1, 1, 1, 1).data[3];", "0 255"),
        ("resize", drawn, "c.width = 16; x.fillRect(0, 0, 8, 8); return x.getImageData(1, 1, 1, 1).data[3];", "0 255"),
        ("drawImage", drawn, "const y = document.createElement('canvas').getContext('2d'); window.y = y; y.getImageData(0, 0, 1, 1); return 'ready';", "ready 255"),
        ("getImageData", drawn, "return x.getImageData(0, 0, 8, 8).data[3];", "RangeError 255"),
        ("transfer", offscreen, "return o.transferToImageBitmap().width;", "InvalidStateError 255"),
        ("bitmap", drawn, "return createImageBitmap(c).then(b => b.width);", "InvalidStateError 255"),
        ("pattern", drawn, "return x.createPattern(c, 'repeat');", "null 255"),
        ("webgl", "var g = new OffscreenCanvas(8, 8);", "return g.getContext('webgl') ? 'context' : 'none';", "none 255"),
    ];
    for (name, setup, case, want) in cases {
        // (The third allocation of `drawImage` is made below.)
        if name != "drawImage" {
            assert_eq!(with_failed_allocation(1, setup, case, still), want, "{name}");
        }
    }
    let both = format!("{drawn} var y = document.createElement('canvas').getContext('2d'); y.getImageData(0, 0, 1, 1);");
    let case = "y.drawImage(c, 0, 0); return y.getImageData(1, 1, 1, 1).data[3];";
    assert_eq!(with_failed_allocation(1, &both, case, still), "0 255", "drawImage");
}

/// Width or height set to 0, or made smaller, gives the pixels back at once:
/// the budget left afterwards says how much is held.
#[test]
fn a_resized_canvas_releases_its_pixels_at_once() {
    let cases = r#"
    held: () => { window.held = [['2d', 0], ['2d', 1], ['webgl', 0], ['webgl', 1]].map(([kind]) => { const c = new OffscreenCanvas(8192, 8192); c.getContext(kind); return c; }); return held.length; },
    full: () => createImageBitmap(new ImageData(1, 1)),
    zeroed: () => { held[0].width = 0; held[2].height = 0; return room(2); },
    shrunk: () => { held[1].width = 10; held[3].height = 10; return room(2); },
"#;
    let room = "function room(n) { const kept = []; for (let i = 0; i < n; i++) { const c = new OffscreenCanvas(8000, 8000); c.getContext('2d'); kept.push(c.getContext('2d').getImageData(0, 0, 1, 1) && (c.getContext('2d').fillRect(0, 0, 1, 1), c)); } const answer = kept.map(c => c.getContext('2d').getImageData(0, 0, 1, 1).data[3]).join('/'); kept.forEach(c => c.width = 0); return answer; }\n";
    let source = page(cases).replacen("async function main", &format!("{room}async function main"), 1);
    assert_eq!(run(&source), ["held:4", "full:InvalidStateError", "zeroed:255/255", "shrunk:255/255"]);
}
