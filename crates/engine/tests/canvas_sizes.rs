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
    held: () => { window.held = [0, 1, 2, 3].map(() => { const c = canvas(8192, 8192); c.getContext('2d').fillRect(0, 0, 1, 1); return c; }); return held.map(c => c.getContext('2d').getImageData(0, 0, 1, 1).data[3]).join('/'); },
    canvas: () => { window.more = canvas(10, 10); const x = more.getContext('2d'); x.fillRect(0, 0, 10, 10); return x.getImageData(1, 1, 1, 1).data[3]; },
    bitmap: () => createImageBitmap(new ImageData(10, 10)),
    pattern: () => held[0].getContext('2d').createPattern(new ImageData(10, 10), 'repeat'),
    webgl: () => canvas(10, 10).getContext('webgl') ? 'context' : 'none',
    released: () => { held[3].width = 0; held[3].getContext('2d').fillRect(0, 0, 1, 1); const x = canvas(10, 10).getContext('2d'); x.fillRect(0, 0, 10, 10); return x.getImageData(1, 1, 1, 1).data[3]; },
    large: async () => { window.big = await createImageBitmap(new ImageData(1, 1), { resizeWidth: 8000, resizeHeight: 8000 }); return big.width; },
    second: () => createImageBitmap(new ImageData(1, 1), { resizeWidth: 8000, resizeHeight: 8000 }),
    closed: async () => { big.close(); return (await createImageBitmap(new ImageData(1, 1), { resizeWidth: 8000, resizeHeight: 8000 })).width; },
"#;

#[test]
fn a_realm_holds_only_so_many_pixels() {
    let want = "held:255/255/255/255 canvas:0 bitmap:InvalidStateError pattern:null webgl:none released:255 large:8000 second:InvalidStateError closed:8000";
    assert_eq!(run(&page(BUDGET)), want.split(' ').collect::<Vec<_>>());
}

#[test]
fn the_largest_canvas_still_works() {
    let cases = "    largest: () => { const x = canvas(16384, 16384).getContext('2d'); x.fillRect(16000, 16000, 10, 10); return x.getImageData(16001, 16001, 1, 1).data[3]; },\n";
    assert_eq!(run(&page(cases)), ["largest:255"]);
}
