//! Sizes a page chooses for canvases, bitmaps and image data: what cannot be
//! allocated is refused with an error; it never takes the process down.

use rabbithole_engine::{Engine, Viewport};
use std::time::{Duration, Instant};

/// The budget these tests run under, so that they do not depend on the
/// platform's: four 4096 x 4096 bitmaps.
const BUDGET_BYTES: u64 = 4 * 4096 * 4096 * 4;

const PAGE: &str = r#"<!doctype html><body><script>
var out = [], done = false;
const BIG = 100000000;
function canvas(w, h) { const c = document.createElement('canvas'); c.width = w; c.height = h; return c; }
// (A bitmap copied from image data of its own size: scaling one up to the
// size costs far more than the copy, and no test here is about that.)
const sources = {};
function sized(n) { return createImageBitmap(sources[n] ||= new ImageData(n, n)); }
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

thread_local!(
    /// The canvas pixels (MiB) still held when the last page finished.
    static HELD: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The most budgeted bytes held until the page last logged `half`.
    static FIRST_HALF_PEAK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The most canvas pixels (MiB) a finished page may go on holding: it is
    /// kept running, for a while, until no more than that is left.
    static SETTLES_TO: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) });

/// Runs `page` until it sets `done`, and returns its `out`.
fn run(source: &str) -> Vec<String> {
    rabbithole_script::override_canvas_budget(BUDGET_BYTES);
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    let base = rabbithole_net::Url::parse("https://canvas.test/").unwrap();
    let mut page = engine.load_html(source, base, Viewport { width: 640.0, height: 480.0 });
    let end = Instant::now() + Duration::from_secs(60);
    while engine.eval_in_page(&mut page, "done") != "true" {
        for line in page.take_console() {
            if line.1 == "half" {
                FIRST_HALF_PEAK.set(rabbithole_script::take_canvas_peak());
            }
            eprintln!("{}", line.1);
        }
        assert!(Instant::now() < end, "did not finish: {}", engine.eval_in_page(&mut page, "out.join(' ')"));
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(2));
    }
    let got = engine.eval_in_page(&mut page, "out.join(' ')");
    if let Some(limit) = SETTLES_TO.get() {
        let (before, start) = (rabbithole_script::canvas_pixel_bytes() >> 20, Instant::now());
        while rabbithole_script::canvas_pixel_bytes() >> 20 > limit && start.elapsed() < Duration::from_secs(10) {
            engine.tick(&mut page);
            std::thread::sleep(Duration::from_millis(2));
        }
        println!("held {before} MiB as the page finished, {} MiB after {:.1} s more", rabbithole_script::canvas_pixel_bytes() >> 20, start.elapsed().as_secs_f64());
    }
    HELD.set(rabbithole_script::canvas_pixel_bytes() >> 20);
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
    held: () => { window.held = [0, 1, 2, 3].map(() => { const c = new OffscreenCanvas(4096, 4096); c.getContext('2d').fillRect(0, 0, 1, 1); return c; }); return held.map(c => c.getContext('2d').getImageData(0, 0, 1, 1).data[3]).join('/'); },
    offscreen: () => { window.more = new OffscreenCanvas(10, 10); const x = more.getContext('2d'); x.fillRect(0, 0, 10, 10); return x.getImageData(1, 1, 1, 1).data[3]; },
    element: () => { const x = canvas(4096, 4096).getContext('2d'); x.fillRect(0, 0, 10, 10); return x.getImageData(1, 1, 1, 1).data[3]; },
    bitmap: () => createImageBitmap(new ImageData(10, 10)),
    pattern: () => canvas(10, 10).getContext('2d').createPattern(new ImageData(10, 10), 'repeat'),
    webgl: () => new OffscreenCanvas(10, 10).getContext('webgl') ? 'context' : 'none',
    webglElement: () => canvas(10, 10).getContext('webgl') ? 'context' : 'none',
    released: () => { held[3].width = 0; const x = new OffscreenCanvas(10, 10).getContext('2d'); x.fillRect(0, 0, 10, 10); return x.getImageData(1, 1, 1, 1).data[3]; },
    releasedWebgl: async () => { const gl = new OffscreenCanvas(2048, 2048).getContext('webgl'); if (!gl) return 'none'; gl.canvas.width = 0; const b = await sized(4000), w = b.width; b.close(); return w; },
    large: async () => { window.big = await sized(4000); return big.width; },
    second: () => sized(4000),
    closed: async () => { big.close(); return (await sized(4000)).width; },
"#;

#[test]
fn a_realm_holds_only_so_many_pixels() {
    let want = "held:255/255/255/255 offscreen:0 element:255 bitmap:InvalidStateError pattern:null webgl:none webglElement:context released:255 \
        releasedWebgl:4000 large:4000 second:InvalidStateError closed:4000";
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
    offscreen: () => { let read = 0; for (let i = 0; i < 12; i++) { const x = new OffscreenCanvas(4096, 4096).getContext('2d'); x.fillRect(0, 0, 1, 1); read += x.getImageData(0, 0, 1, 1).data[3] === 255; } return read; },
    webgl: () => { let made = 0; for (let i = 0; i < 100; i++) { const gl = new OffscreenCanvas(2048, 2048).getContext('webgl'); if (!gl) break; made++; } return made; },
    bitmaps: async () => { let made = 0; for (let i = 0; i < 12; i++) made += (await sized(4096)).width === 4096; return made; },
    patterns: () => { const source = new OffscreenCanvas(4096, 4096); source.getContext('2d'); const x = canvas(10, 10).getContext('2d'); let made = 0; for (let i = 0; i < 12; i++) made += !!x.createPattern(source, 'repeat'); return made; },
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
        "const canvas = null; const sources = {{}}; function sized(n) {{ return createImageBitmap(sources[n] ||= new ImageData(n, n)); }} (async () => {{ const out = []; const cases = {{{cases}}}; for (const [name, run] of Object.entries(cases)) {{ try {{ out.push(name + ':' + await run()); }} catch (e) {{ out.push(name + ':' + e.name); }} }} postMessage(out.join(' ')); }})();"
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
    rabbithole_script::override_canvas_budget(BUDGET_BYTES);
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
    held: () => { window.held = [['2d', 0], ['2d', 1], ['webgl', 0], ['webgl', 1]].map(([kind]) => { const c = new OffscreenCanvas(4096, 4096); c.getContext(kind); return c; }); return held.length; },
    full: () => createImageBitmap(new ImageData(1, 1)),
    zeroed: () => { held[0].width = 0; held[2].height = 0; return room(2); },
    shrunk: () => { held[1].width = 10; held[3].height = 10; return room(2); },
"#;
    let room = "function room(n) { const kept = []; for (let i = 0; i < n; i++) { const c = new OffscreenCanvas(4000, 4000); c.getContext('2d'); kept.push(c.getContext('2d').getImageData(0, 0, 1, 1) && (c.getContext('2d').fillRect(0, 0, 1, 1), c)); } const answer = kept.map(c => c.getContext('2d').getImageData(0, 0, 1, 1).data[3]).join('/'); kept.forEach(c => c.width = 0); return answer; }\n";
    let source = page(cases).replacen("async function main", &format!("{room}async function main"), 1);
    assert_eq!(run(&source), ["held:4", "full:InvalidStateError", "zeroed:255/255", "shrunk:255/255"]);
}

/// No collection is possible while a native runs the callback: temporaries
/// made there must still be had, up to twice the budget. (There was no such
/// ceiling before, and this test made more.) Each case starts from an empty
/// budget: `settle` makes a canvas of the whole budget outside a callback,
/// which is had only once every earlier case's garbage has been collected.
#[test]
fn temporaries_inside_native_callbacks_are_not_refused() {
    let cases = r#"
    map: () => Array.from({ length: 8 }).map(() => { const x = new OffscreenCanvas(4096, 4096).getContext('2d'); x.fillRect(0, 0, 1, 1); return x.getImageData(0, 0, 1, 1).data[3] === 255; }).filter(Boolean).length,
    forEach: async () => { await settle(); let read = 0; Array.from({ length: 8 }).forEach(() => { const x = new OffscreenCanvas(4096, 4096).getContext('2d'); x.fillRect(0, 0, 1, 1); read += x.getImageData(0, 0, 1, 1).data[3] === 255; }); return read; },
    sort: async () => { await settle(); let read = 0, n = 0; [3, 1, 2, 5, 4, 7, 6, 9, 8].sort((a, b) => { if (n++ < 8) { const x = new OffscreenCanvas(4096, 4096).getContext('2d'); x.fillRect(0, 0, 1, 1); read += x.getImageData(0, 0, 1, 1).data[3] === 255; } return a - b; }); return read; },
    after: async () => { await settle(); let read = 0; for (let i = 0; i < 6; i++) { const x = new OffscreenCanvas(4096, 4096).getContext('2d'); x.fillRect(0, 0, 1, 1); read += x.getImageData(0, 0, 1, 1).data[3] === 255; } return read; },
"#;
    // (A number on the stack can keep a canvas of the case before, and the budget gives way by it:
    // it goes with the cycle that follows, and the second time the budget is empty.)
    let settle = "async function settle() { for (let turn = 0; turn < 2; turn++) { for (let i = 0; i < 40; i++) await new Promise(r => setTimeout(r, 2)); const x = new OffscreenCanvas(8192, 8192).getContext('2d'); x.fillRect(0, 0, 1, 1); if (x.getImageData(0, 0, 1, 1).data[3] !== 255) throw new Error('the budget is not empty'); x.canvas.width = 0; } for (let i = 0; i < 40; i++) await new Promise(r => setTimeout(r, 2)); }\n";
    let source = page(cases).replacen("async function main", &format!("{settle}async function main"), 1);
    assert_eq!(run(&source), ["map:8", "forEach:8", "sort:8", "after:6"]);
}

/// Several GiB of bitmaps, canvases and patterns, made and dropped one after
/// another by a page with a large heap. Two marks bound what is held: at the
/// growth step a collection is asked for, to run in slices; at the hard mark
/// (four steps) it runs at once. So what is held never passes the hard mark,
/// far below the budget, however long the page goes on. The slices run at the
/// script's safe points: where the turns are as short as these, a cycle may
/// not end before the hard mark is reached, which then collects at once. So
/// the hard mark is the bound, with or without `RH_GC_STRESS`.
#[test]
fn a_page_that_keeps_making_canvases_stays_flat() {
    const PER_KIND: usize = 100;
    let cases = r#"
    loop: async () => {
      let made = 0;
      // A large heap, whose own collections are far apart.
      window.ballast = Array.from({ length: 600000 }, (_, i) => ({ i, name: 'item ' + i, list: [i] }));
      const source = new OffscreenCanvas(2048, 2048);
      source.getContext('2d').fillRect(0, 0, 1, 1);
      const x = canvas(10, 10).getContext('2d');
      for (let i = 0; i < PER_KIND; i++) {
        await new Promise(r => setTimeout(r, 0));
        made += (await sized(2048)).width === 2048;
        const c = new OffscreenCanvas(2048, 2048).getContext('2d'); c.fillRect(0, 0, 1, 1);
        made += c.getImageData(0, 0, 1, 1).data[3] === 255;
        made += !!x.createPattern(source, 'repeat');
        if (i === PER_KIND / 2) console.log('half');
      }
      return made;
    },
"#
    .replace("PER_KIND", &PER_KIND.to_string());
    rabbithole_script::take_canvas_peak();
    rabbithole_script::take_canvas_growth_requests();
    FIRST_HALF_PEAK.set(0);
    let (rss, start) = (resident_mb(), Instant::now());
    assert_eq!(run(&page(&cases)), [format!("loop:{}", 3 * PER_KIND)]);
    let (first, second) = (FIRST_HALF_PEAK.get() >> 20, rabbithole_script::take_canvas_peak() >> 20);
    let peak = first.max(second);
    println!("peak held in the first half {first} MiB, in the second {second} MiB");
    println!("made {} MiB of pixels; peak held {peak} MiB, process +{} MiB, {:.1} ms per turn", 3 * PER_KIND * 16, resident_mb().saturating_sub(rss), start.elapsed().as_secs_f64() * 1000.0 / PER_KIND as f64);
    let requests = rabbithole_script::take_canvas_growth_requests();
    let hard = rabbithole_script::canvas_hard_mark() >> 20;
    println!("{requests} collections asked for at the growth step; hard mark {hard} MiB");
    // (Holding no more than this of what was made: the rest was given back.)
    assert!(peak <= hard, "{peak} MiB held");
    let made = 3 * PER_KIND as u64 * 16;
    // (The test switch collects before every allocation: no step is reached.)
    if std::env::var_os("RH_CANVAS_COLLECT").is_none() {
        assert!(requests >= made / hard - 1, "{requests} collections asked for at the growth step");
    }
    // (It stays flat: the second half holds no more than the first did, give
    // or take one turn, a collection coming a turn later: a bitmap, a canvas
    // and a pattern, 2048 x 2048 each.)
    let turn = (3 * 2048 * 2048 * 4) >> 20;
    assert!(first > 0 && second > 0 && second <= first + turn, "{first} MiB held in the first half, {second} in the second");
}

fn resident_mb() -> u64 {
    let out = std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output();
    out.ok().and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().ok()).unwrap_or(0) / 1024
}

/// A page left for another takes its canvases with it at once.
#[test]
fn the_canvases_of_a_page_that_was_left_are_freed_at_once() {
    rabbithole_script::override_canvas_budget(BUDGET_BYTES);
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    let base = rabbithole_net::Url::parse("https://canvas.test/").unwrap();
    let source = "<canvas width=2048 height=2048></canvas><script>document.querySelector('canvas').getContext('2d').fillRect(0, 0, 9, 9)</script>";
    let viewport = Viewport { width: 640.0, height: 480.0 };
    // Without and with a frame (which shares the page's agent).
    for extra in ["", "<iframe></iframe><script>document.querySelector('iframe').contentDocument.body.append('x')</script>"] {
        for _ in 0..5 {
            let mut page = engine.load_html(&format!("{source}{extra}"), base.clone(), viewport);
            engine.tick(&mut page);
            assert_eq!(rabbithole_script::canvas_pixel_bytes() >> 20, 16, "{extra}");
            drop(page);
            // (What a shared agent keeps is freed in idle time.)
            let mut other = engine.load_html("<p>", base.clone(), viewport);
            let end = Instant::now() + Duration::from_secs(10);
            while !extra.is_empty() && rabbithole_script::canvas_pixel_bytes() != 0 && Instant::now() < end {
                engine.tick(&mut other);
            }
            assert_eq!(rabbithole_script::canvas_pixel_bytes(), 0, "{extra}");
        }
    }
}

/// A canvas taken out of a frame before the frame goes keeps its pixels.
#[test]
fn a_canvas_adopted_out_of_a_removed_frame_stays() {
    let cases = r#"
    adopted: async () => {
      const kept = [];
      for (let i = 0; i < 8; i++) {
        const frame = document.body.appendChild(document.createElement('iframe'));
        const canvas = frame.contentDocument.body.appendChild(frame.contentDocument.createElement('canvas'));
        canvas.width = canvas.height = 2048;
        canvas.getContext('2d').fillRect(0, 0, 2048, 2048);
        kept.push(document.body.appendChild(document.adoptNode(canvas)));
        frame.remove();
        await new Promise(r => setTimeout(r, 0));
      }
      const x = window.canvas(1, 1).getContext('2d');
      return kept.map(c => { x.clearRect(0, 0, 1, 1); x.drawImage(c, 0, 0); return x.getImageData(0, 0, 1, 1).data[3]; }).join('/');
    },
"#;
    assert_eq!(run(&page(cases)), ["adopted:255/255/255/255/255/255/255/255"]);
}

/// Canvases of documents that are gone (a removed frame, a frame that
/// navigated) do not stay: not necessarily gone as the page finishes, which
/// depends on the pace of the collector, but soon after.
#[test]
fn the_canvases_of_a_document_that_is_gone_are_freed() {
    let only = std::env::var("RH_ONLY").ok();
    SETTLES_TO.set(Some(128));
    for (name, cases) in [("removed", REMOVED_FRAMES), ("navigated", NAVIGATED_FRAME)].into_iter().filter(|c| only.as_deref().is_none_or(|o| o == c.0)) {
        let rss = resident_mb();
        let answer = run(&page(cases));
        let held = HELD.get();
        println!("{name}: {answer:?}; held {held} MiB, process +{} MiB", resident_mb().saturating_sub(rss));
        assert_eq!(answer, [format!("{name}:50")]);
        assert!(held <= 128, "{name}: {held} MiB held");
    }
}

const REMOVED_FRAMES: &str = r#"
    removed: async () => {
      let drawn = 0;
      for (let i = 0; i < 50; i++) {
        const frame = document.body.appendChild(document.createElement('iframe'));
        const canvas = frame.contentDocument.body.appendChild(frame.contentDocument.createElement('canvas'));
        canvas.width = canvas.height = 2048;
        const x = canvas.getContext('2d'); x.fillRect(0, 0, 2048, 2048);
        drawn += x.getImageData(0, 0, 1, 1).data[3] === 255;
        frame.remove();
        await new Promise(r => setTimeout(r, 0));
      }
      return drawn;
    },
"#;

const NAVIGATED_FRAME: &str = r#"
    navigated: async () => {
      const frame = document.body.appendChild(document.createElement('iframe'));
      let drawn = 0;
      for (let i = 0; i < 50; i++) {
        const loaded = new Promise(r => frame.onload = r);
        frame.srcdoc = `<canvas width=2048 height=2048></canvas><script>const x = document.querySelector('canvas').getContext('2d'); x.fillRect(0, 0, 2048, 2048); parent.lastDrawn = x.getImageData(0, 0, 1, 1).data[3]; /* ${i} */</` + 'script>';
        await loaded;
        drawn += window.lastDrawn === 255;
        window.lastDrawn = 0;
      }
      return drawn;
    },
"#;

/// Where no collection is possible the budget gives way, but not without end:
/// a callback that keeps what it makes is refused at twice the budget, with
/// an exception, and the page goes on.
#[test]
fn a_callback_that_keeps_its_canvases_is_refused_at_twice_the_budget() {
    let cases = r#"
    kept: () => {
      const bitmaps = [], refused = [];
      Array.from({ length: 16 }).forEach(() => {
        try { const c = new OffscreenCanvas(4096, 4096); c.getContext('2d'); bitmaps.push(c.transferToImageBitmap()); } catch (e) { refused.push(e.name); }
      });
      window.bitmaps = bitmaps;
      return bitmaps.length + '/' + [...new Set(refused)].join('+');
    },
    after: () => { window.bitmaps.forEach(b => b.close()); const c = new OffscreenCanvas(4096, 4096).getContext('2d'); c.fillRect(0, 0, 1, 1); return c.getImageData(0, 0, 1, 1).data[3]; },
"#;
    rabbithole_script::take_canvas_peak();
    let got = run(&page(cases));
    let peak = rabbithole_script::take_canvas_peak();
    let (kept, refused) = got[0].strip_prefix("kept:").and_then(|k| k.split_once('/')).unwrap_or_else(|| panic!("{got:?}"));
    // (Each turn's canvas stays too: fewer than the eight that twice the
    // budget would hold.)
    assert!((1..8).contains(&kept.parse::<u32>().unwrap()) && refused == "InvalidStateError", "{got:?}");
    assert!(peak <= 2 * BUDGET_BYTES, "{} MiB held", peak >> 20);
    assert_eq!(got[1], "after:255");
}
