//! WebGL drawn by a GPU process: here the real client and service over a
//! socket pair, the service drawing in software. `RH_TEST_WEBGL_GPU=1` runs
//! every other test of the crate this way too.
use crate::tests::{run, setup, MockEnv};
use crate::ScriptHost;
use rabbithole_gfx::Rect;
use rabbithole_webgl::client::Client;
use rabbithole_webgl::service::{self, Budgets};
use std::sync::Arc;

pub(crate) fn gpu(budgets: Budgets) -> (Arc<Client>, Arc<Budgets>) {
    let (client, peer) = rabbithole_webgl::loopback::pair().unwrap();
    let budgets = Arc::new(budgets);
    service::spawn(Box::new(peer), Box::new(|create| create.context().ok()), budgets.clone(), Arc::new(())).unwrap();
    (Client::new(Box::new(client)), budgets)
}

pub(crate) fn connect(client: &Arc<Client>) {
    let client = client.clone();
    crate::webgl_gpu::set_connector(Some(Box::new(move || Some(client.clone()))));
}

const HTML: &str = "<canvas id=c width=4 height=4></canvas><canvas id=d width=4 height=4></canvas><canvas id=r width=4 height=4></canvas>";

/// `scene(id, options, version)`: a context with a program drawing a triangle
/// over the whole target in the colour of `gl.paint(r, g, b)`.
const PRELUDE: &str = r#"
  window.scene = (id, options, version) => {
    const gl = document.getElementById(id).getContext(version || 'webgl', options);
    function compile(kind, source) { const s = gl.createShader(kind); gl.shaderSource(s, source); gl.compileShader(s); return s; }
    const p = gl.createProgram();
    gl.attachShader(p, compile(gl.VERTEX_SHADER, 'attribute vec2 position;void main(){gl_Position=vec4(position,0.0,1.0);}'));
    gl.attachShader(p, compile(gl.FRAGMENT_SHADER, 'precision mediump float;uniform vec4 tint;void main(){gl_FragColor=tint;}'));
    gl.linkProgram(p); gl.useProgram(p); gl.program = p;
    const buffer = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
    const position = gl.getAttribLocation(p, 'position'); gl.vertexAttribPointer(position, 2, gl.FLOAT, false, 0, 0); gl.enableVertexAttribArray(position);
    const tint = gl.getUniformLocation(p, 'tint');
    gl.paint = (r, g, b, a) => { gl.uniform4f(tint, r / 255, g / 255, b / 255, a === undefined ? 1 : a / 255); gl.drawArrays(gl.TRIANGLES, 0, 3); };
    return gl;
  };
  window.pixel = (gl) => { const px = new Uint8Array(4); gl.readPixels(1, 1, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px); return px.join(','); };
  // The canvas as a 2D canvas sees it.
  window.seen = (id) => { const c = document.getElementById('r').getContext('2d'); c.clearRect(0, 0, 4, 4); c.drawImage(document.getElementById(id), 0, 0); return c.getImageData(1, 1, 1, 1).data.join(','); };
  window.url = (id) => document.getElementById(id).toDataURL();
  window.watch = (id, gl, keep) => {
    const canvas = document.getElementById(id);
    canvas.addEventListener('webglcontextlost', (e) => { console.log(id, 'lost', gl.isContextLost(), e.cancelable); if (keep) e.preventDefault(); });
    canvas.addEventListener('webglcontextrestored', () => console.log(id, 'restored', gl.isContextLost(), gl.getError()));
  };
"#;

struct Page {
    env: MockEnv,
    host: ScriptHost,
    now: f64,
}

impl Page {
    fn new(client: Option<&Arc<Client>>) -> Page {
        match client {
            Some(client) => connect(client),
            None => crate::webgl_gpu::set_connector(None),
        }
        let (mut env, mut host) = setup(HTML);
        // (`setup` connects by itself when every test runs through a service.)
        match client {
            Some(client) => connect(client),
            None => crate::webgl_gpu::set_connector(None),
        }
        env.takes_canvas_surfaces = true;
        host.document_ready(&mut env);
        run(&mut env, &mut host, PRELUDE);
        Page { env, host, now: 1000.0 }
    }
    fn run(&mut self, src: &str) -> Vec<String> {
        run(&mut self.env, &mut self.host, src)
    }
    /// Runs the timers that are due: what was logged by them.
    fn tick(&mut self) -> Vec<String> {
        let before = self.env.logs.len();
        for _ in 0..4 {
            self.now += 17.0;
            self.env.now = self.now;
            self.host.run_timers(&mut self.env, self.now);
        }
        self.env.logs[before..].iter().filter(|(l, _)| l == "log").map(|(_, m)| m.clone()).collect()
    }
    /// Puts canvas `id` far below the viewport.
    fn hide(&mut self, id: &str) {
        let canvas = self.env.doc.element_by_id(id).unwrap();
        self.env.rects.insert(canvas, Rect::new(0.0, 5000.0, 4.0, 4.0));
    }
    /// What the engine gets when it takes the surface of canvas `id`.
    fn taken(&mut self, id: &str) -> Vec<u8> {
        let canvas = self.env.doc.element_by_id(id).unwrap();
        let surface = self.env.canvas_surfaces.iter().find(|c| c.0 == canvas).expect("the surface was handed over").1;
        self.host.canvas_pixels(surface).unwrap().2
    }
}

/// Every way a page has to read a canvas, between frames and after them.
fn pictures(client: Option<&Arc<Client>>, version: &str, preserve: bool, alpha: bool, premultiplied: bool) -> Vec<String> {
    let mut page = Page::new(client);
    let mut out = page.run(&format!(
        "window.gl = scene('c', {{ preserveDrawingBuffer: {preserve}, alpha: {alpha}, premultipliedAlpha: {premultiplied} }}, '{version}');
         console.log(url('c'), seen('c'), pixel(gl));
         gl.paint(200, 40, 10, 128);
         console.log(url('c'), seen('c'), pixel(gl));
         gl.paint(20, 90, 250, 128);"
    ));
    // Presented.
    out.extend(page.run("console.log(url('c'), seen('c'), pixel(gl)); console.log(url('c'))"));
    out.extend(page.run(
        "gl.enable(gl.SCISSOR_TEST); gl.scissor(0, 0, 2, 2); gl.paint(5, 250, 5); gl.disable(gl.SCISSOR_TEST);
         const other = scene('d', { preserveDrawingBuffer: true });
         const texture = other.createTexture(); other.bindTexture(other.TEXTURE_2D, texture);
         other.texImage2D(other.TEXTURE_2D, 0, other.RGBA, other.RGBA, other.UNSIGNED_BYTE, document.getElementById('c'));
         const fb = other.createFramebuffer(); other.bindFramebuffer(other.FRAMEBUFFER, fb);
         other.framebufferTexture2D(other.FRAMEBUFFER, other.COLOR_ATTACHMENT0, other.TEXTURE_2D, texture, 0);
         console.log(pixel(other), seen('c'));",
    ));
    out.extend(page.run("console.log(url('c'), pixel(gl)); document.getElementById('c').width = 3; console.log(url('c'), gl.drawingBufferWidth)"));
    out.extend(page.run("gl.viewport(0, 0, 3, 4); gl.paint(90, 80, 70); console.log(gl.getError())"));
    out.extend(page.run("console.log(url('c'), pixel(gl), gl.isContextLost())"));
    let held = crate::canvas2d::store_unsynced(|store| store.webgl.drawing_buffer_bytes());
    assert_eq!(held == 0, client.is_some(), "drawn where it was meant to be");
    out
}

#[test]
fn the_same_pictures_through_the_gpu_process() {
    for version in ["webgl", "webgl2"] {
        for (preserve, alpha, premultiplied) in [(false, true, true), (true, true, false), (false, false, true)] {
            let (client, _) = gpu(Budgets::default());
            let software = pictures(None, version, preserve, alpha, premultiplied);
            let remote = pictures(Some(&client), version, preserve, alpha, premultiplied);
            assert_eq!(remote, software, "{version} preserve {preserve} alpha {alpha}");
        }
    }
}

#[test]
fn a_context_of_the_gpu_process_holds_no_drawing_buffer_in_the_page() {
    let (client, budgets) = gpu(Budgets::default());
    let mut page = Page::new(Some(&client));
    page.run("scene('c').paint(1, 2, 3)");
    assert_eq!(budgets.live(), 1);
    assert_eq!(crate::canvas2d::store_unsynced(|store| store.webgl.drawing_buffer_bytes()), 0);
}

#[test]
fn a_dead_or_full_gpu_process_is_not_the_pages_business() {
    let (dead, _) = gpu(Budgets::default());
    dead.shut_down();
    let (full, _) = gpu(Budgets::new(0, 0, 0));
    for client in [&dead, &full] {
        let mut page = Page::new(Some(client));
        let out = page.run("window.gl = scene('c'); watch('c', gl); gl.paint(10, 20, 30); console.log(pixel(gl), gl.getError(), gl.isContextLost())");
        assert_eq!(out, ["10,20,30,255 0 false"]);
        assert!(page.tick().is_empty());
        assert!(crate::canvas2d::store_unsynced(|store| store.webgl.drawing_buffer_bytes()) > 0);
    }
}

#[test]
fn a_loss_in_the_middle_of_a_frame_is_told_once_and_the_picture_stays() {
    let (client, _) = gpu(Budgets::default());
    let mut page = Page::new(Some(&client));
    page.run("window.gl = scene('c'); watch('c', gl); gl.paint(200, 0, 0)");
    let before = page.run("console.log(url('c'))");
    client.shut_down();
    let out = page.run("gl.paint(0, 200, 0); console.log('after', gl.isContextLost(), gl.getError() === gl.CONTEXT_LOST_WEBGL, gl.getError(), gl.createBuffer(), gl.getParameter(gl.VIEWPORT))");
    // (The event is a task: it has not run yet.)
    assert_eq!(out, ["after true true 0 null null"]);
    assert_eq!(page.tick(), ["c lost true true"]);
    assert_eq!(page.run("gl.paint(0, 0, 200); document.getElementById('c').getContext('webgl'); console.log(url('c'))"), before);
    assert!(page.tick().is_empty());
}

#[test]
fn a_page_that_prevents_the_default_gets_a_software_context() {
    let (client, _) = gpu(Budgets::default());
    let mut page = Page::new(Some(&client));
    page.run("window.gl = scene('c'); window.gl2 = scene('d', {}, 'webgl2'); watch('c', gl, true); watch('d', gl2, true); gl.paint(200, 0, 0); gl2.paint(0, 0, 200)");
    client.shut_down();
    page.run("window.old = gl.program; gl.paint(1, 1, 1); gl2.clear(gl2.COLOR_BUFFER_BIT)");
    let mut told = page.tick();
    told.sort();
    assert_eq!(told, ["c lost true true", "c restored false 0", "d lost true true", "d restored false 0"]);
    // Nothing of before is of this context, and it draws.
    let out = page.run(
        "console.log(gl.isProgram(old), gl.getParameter(gl.CURRENT_PROGRAM)); gl.useProgram(old); console.log(gl.getError() === gl.INVALID_OPERATION);
         const again = scene('c'); console.log(again === gl); again.paint(7, 8, 9); console.log(pixel(gl), seen('c'), gl.getError())",
    );
    assert_eq!(out, ["false null", "true", "true", "7,8,9,255 7,8,9,255 0"]);
    assert!(crate::canvas2d::store_unsynced(|store| store.webgl.drawing_buffer_bytes()) > 0);
}

#[test]
fn a_loss_found_by_a_read_of_the_canvas_is_told() {
    for read in ["url('c')", "seen('c')"] {
        // The service gives the context up for what it was sent.
        let (client, _) = gpu(Budgets::new(4, 4, 1 << 18));
        let mut page = Page::new(Some(&client));
        page.run("window.gl = scene('c', { preserveDrawingBuffer: true }); watch('c', gl); gl.paint(200, 0, 0)");
        let before = page.run(&format!("console.log({read})"));
        let out = page.run(&format!(
            "gl.paint(0, 200, 0); gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer()); gl.bufferData(gl.ARRAY_BUFFER, 1 << 19, gl.STATIC_DRAW); console.log({read})"
        ));
        assert_eq!(out, before, "the last picture");
        assert_eq!(page.tick(), ["c lost true true"], "{read}");
    }
}

#[test]
fn two_canvases_share_a_connection() {
    let (client, budgets) = gpu(Budgets::default());
    let mut page = Page::new(Some(&client));
    let out = page.run(
        "const a = scene('c'), b = scene('d', {}, 'webgl2'); window.a = a; watch('c', a); watch('d', b);
         a.paint(1, 0, 0); b.paint(0, 2, 0); console.log(pixel(a), pixel(b)); console.log(seen('c'), seen('d'))",
    );
    assert_eq!(out, ["1,0,0,255 0,2,0,255", "1,0,0,255 0,2,0,255"]);
    assert_eq!(budgets.live(), 2);
}

#[test]
fn a_canvas_out_of_sight_sends_its_commands_and_asks_for_no_picture() {
    let (client, _) = gpu(Budgets::default());
    let mut page = Page::new(Some(&client));
    page.hide("c");
    crate::webgl::SYNCS.with(|n| n.set(0));
    page.run("window.gl = scene('c'); window.n = 0; const tick = () => { n++; gl.paint(n, 0, 0); if (n < 5) requestAnimationFrame(tick); }; requestAnimationFrame(tick)");
    for _ in 0..3 {
        page.tick();
    }
    assert_eq!(crate::webgl::SYNCS.with(|n| n.get()), 1, "only the blank one of a new context");
    // The engine takes it when the canvas is seen: the last frame.
    assert_eq!(page.taken("c")[..4], [5, 0, 0, 255]);
    assert_eq!(crate::webgl::SYNCS.with(|n| n.get()), 2);
    // A read after the frame clears the buffer, not the picture of the frame.
    page.run("gl.paint(9, 0, 0)");
    assert_eq!(page.run("console.log(pixel(gl), seen('c'))"), ["0,0,0,0 9,0,0,255"]);
}

#[test]
fn a_canvas_on_screen_gets_one_picture_a_frame() {
    let (client, _) = gpu(Budgets::default());
    let mut page = Page::new(Some(&client));
    page.run("window.gl = scene('c')");
    crate::webgl::SYNCS.with(|n| n.set(0));
    page.run("gl.paint(1, 0, 0); gl.paint(2, 0, 0); gl.paint(3, 0, 0)");
    assert_eq!(crate::webgl::SYNCS.with(|n| n.get()), 1);
    page.run("gl.flush()");
    assert_eq!(crate::webgl::SYNCS.with(|n| n.get()), 1, "nothing was drawn");
}

#[test]
fn a_gpu_that_cannot_filter_float_textures_does_not_offer_to() {
    let (client, _) = gpu(Budgets::default());
    let mut page = Page::new(Some(&client));
    crate::webgl::NO_FLOAT_LINEAR.set(true);
    let ask = "console.log(gl.getSupportedExtensions().includes('OES_texture_float_linear'), gl.getExtension('OES_texture_float_linear') === null, gl.getSupportedExtensions().includes('EXT_texture_filter_anisotropic'))";
    for (id, version) in [("c", "webgl"), ("d", "webgl2")] {
        let out = page.run(&format!("window.gl = scene('{id}', {{}}, '{version}'); {ask}"));
        assert_eq!(out, ["false true true"], "{version}");
    }
    // The software context that takes its place does.
    page.run("watch('d', gl, true)");
    client.shut_down();
    page.run("gl.clear(gl.COLOR_BUFFER_BIT)");
    page.tick();
    assert_eq!(page.run(ask), ["true false true"]);
}

/// `count` animation frames painting red 1, 2, 3...
fn animate(page: &mut Page, count: u32) {
    page.run(&format!("window.n = 0; window.step = () => {{ gl.paint(++n, 0, 0); if (n < {count}) requestAnimationFrame(step); }}; requestAnimationFrame(step);"));
}

impl Page {
    fn red(&self) -> u8 {
        self.env.canvas_image.as_ref().expect("a picture was shown")[0]
    }
    fn red_after_waiting(&mut self) -> u8 {
        for _ in 0..200 {
            self.tick();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        self.red()
    }
}

#[test]
fn an_animation_does_not_wait_for_its_pictures_and_ends_with_its_last() {
    let (client, _) = gpu(Budgets::default());
    let mut page = Page::new(Some(&client));
    page.run("window.gl = scene('c')");
    animate(&mut page, 30);
    let mut before = 0;
    for _ in 0..7 {
        page.tick();
        let shown = page.env.canvas_image.as_ref().map_or(0, |p| p[0]);
        let drawn: u8 = page.run("console.log(n)")[0].parse().unwrap();
        assert!(shown >= before && drawn - shown <= 1, "{shown} of {drawn}, after {before}");
        before = shown;
    }
    assert_eq!(page.red_after_waiting(), 30);
    let images = page.env.canvas_images;
    page.tick();
    assert_eq!(page.env.canvas_images, images, "nothing is shown twice");
    assert_eq!(page.run("console.log(gl.getError(), gl.isContextLost())"), ["0 false"]);
}

#[test]
fn a_page_reads_the_frame_it_drew_while_the_picture_is_on_its_way() {
    for preserve in [false, true] {
        let (client, _) = gpu(Budgets::default());
        let mut page = Page::new(Some(&client));
        page.run(&format!("window.gl = scene('c', {{ preserveDrawingBuffer: {preserve} }})"));
        // Read after the frame, in another task.
        page.run(
            "window.n = 0; window.bad = [];
             window.step = () => {
               gl.paint(++n, 0, 0); const now = n;
               if (n % 3 == 0 && seen('c') !== now + ',0,0,255') bad.push('in ' + now);
               Promise.resolve().then(() => 0).then(() => 0).then(() => 0).then(() => { if (seen('c') !== now + ',0,0,255') bad.push('after ' + now + ': ' + seen('c')); });
               if (n < 20) requestAnimationFrame(step);
             }; requestAnimationFrame(step);",
        );
        for _ in 0..6 {
            page.tick();
            let drawn: u8 = page.run("console.log(n)")[0].parse().unwrap();
            assert!(drawn - page.red() <= 1, "{} of {drawn}, {preserve}", page.red());
        }
        assert_eq!(page.run("console.log(n, bad.join())"), ["20 "], "{preserve}");
        assert_eq!(page.red_after_waiting(), 20);
    }
}

#[test]
fn a_slow_gpu_holds_the_animation_and_not_the_page() {
    crate::webgl::SOON.set(std::time::Duration::ZERO);
    for preserve in [false, true] {
        for read in [false, true] {
            let (client, _) = gpu(Budgets::default());
            let mut page = Page::new(Some(&client));
            page.run(&format!("window.gl = scene('c', {{ preserveDrawingBuffer: {preserve} }}); window.timers = 0; setInterval(() => timers++, 4)"));
            animate(&mut page, 30);
            let mut drawn = 0;
            for turn in 0.. {
                page.tick();
                if read {
                    assert_eq!(page.run("console.log(n === 0 || seen('c') === n + ',0,0,255' || n + ': ' + seen('c'))"), ["true"], "{preserve}");
                }
                drawn = page.run("console.log(n)")[0].parse().unwrap();
                if drawn == 30 {
                    break;
                }
                assert!(turn < 5000, "stuck at {drawn}");
            }
            assert_eq!((drawn, page.red_after_waiting()), (30, 30), "{preserve} {read}");
            assert_eq!(page.run("console.log(timers > 30, gl.getError(), gl.isContextLost())"), ["true 0 false"]);
        }
    }
}

/// Holds the service up while somebody has the lock, as a busy driver does.
struct Gate(Arc<std::sync::Mutex<()>>);
impl service::Watchdog for Gate {
    fn begin(&self) {
        drop(self.0.lock());
    }
    fn progress(&self) {}
    fn end(&self) {}
}

#[test]
fn animation_frames_wait_for_a_picture_that_is_late() {
    crate::webgl::SOON.set(std::time::Duration::ZERO);
    let (client, peer) = rabbithole_webgl::loopback::pair().unwrap();
    let gate = Arc::new(std::sync::Mutex::new(()));
    let factory = Box::new(|create: &rabbithole_webgl::trace::Create| create.context().ok());
    service::spawn(Box::new(peer), factory, Arc::new(Budgets::default()), Arc::new(Gate(gate.clone()))).unwrap();
    let client = Client::new(Box::new(client));
    let mut page = Page::new(Some(&client));
    page.run("window.gl = scene('c'); window.timers = 0; setInterval(() => timers++, 4)");
    let closed = gate.lock().unwrap();
    animate(&mut page, 10);
    for _ in 0..5 {
        page.tick();
    }
    let out = page.run("console.log(n, timers >= 10)");
    assert_eq!(out, ["2 true"], "one on its way, one behind it, and the timers run");
    drop(closed);
    assert_eq!(page.red_after_waiting(), 10);
}

#[test]
fn a_canvas_resized_or_dropped_with_a_picture_on_its_way() {
    let (client, budgets) = gpu(Budgets::default());
    let mut page = Page::new(Some(&client));
    page.run("window.gl = scene('c'); window.other = scene('d')");
    page.run(
        "window.n = 0; window.sizes = [];
         window.step = () => {
           if (n % 5 == 4) { const c = document.getElementById('c'); c.width = 4 + n; gl.viewport(0, 0, c.width, 4); }
           gl.paint(++n, 0, 0); other.paint(0, n, 0);
           if (n < 20) requestAnimationFrame(step);
         }; requestAnimationFrame(step);",
    );
    for _ in 0..3 {
        page.tick();
    }
    assert_eq!(page.run("console.log(gl.getError(), other.getError(), gl.isContextLost(), other.isContextLost(), seen('c') === n + ',0,0,255' || n)"), ["0 0 false false true"]);
    drop(page);
    crate::webgl_gpu::set_connector(None);
    assert!(!client.is_dead(), "an answer nobody wants any more is no offence");
    drop(budgets);
}

#[test]
fn a_service_that_dies_with_a_picture_on_its_way_loses_the_context_once() {
    let (client, _) = gpu(Budgets::default());
    let mut page = Page::new(Some(&client));
    page.run("window.gl = scene('c'); watch('c', gl, false)");
    animate(&mut page, 200);
    let mut out = page.tick();
    client.shut_down();
    for _ in 0..4 {
        out.extend(page.tick());
    }
    assert_eq!(out, ["c lost true true"]);
    assert_eq!(page.run("console.log(gl.isContextLost())"), ["true"]);
}

/// A service whose process ends when `gone` is set, whatever it was doing.
struct Mortal<T>(T, Arc<std::sync::atomic::AtomicBool>);
impl<T: rabbithole_webgl::messages::Transport> rabbithole_webgl::messages::Transport for Mortal<T> {
    fn send(&mut self, message: &[u8], block: Option<&Arc<dyn rabbithole_webgl::messages::Block>>, deadline: std::time::Instant) -> Result<(), rabbithole_webgl::messages::TransportError> {
        self.0.send(message, block, deadline)
    }
    fn receive(&mut self, limit: usize, _: Option<std::time::Instant>) -> Result<rabbithole_webgl::messages::Received, rabbithole_webgl::messages::TransportError> {
        use rabbithole_webgl::messages::TransportError::{Closed, Timeout};
        loop {
            if self.1.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(Closed);
            }
            match self.0.receive(limit, Some(std::time::Instant::now() + std::time::Duration::from_millis(2))) {
                Err(Timeout) => {}
                received => return received,
            }
        }
    }
    fn create_block(&mut self, len: usize) -> Option<Arc<dyn rabbithole_webgl::messages::Block>> {
        self.0.create_block(len)
    }
    fn shut_down(&mut self) {
        self.0.shut_down();
    }
}

#[test]
fn an_idle_page_is_told_that_its_context_is_lost() {
    for keep in [false, true] {
        let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (client, peer) = rabbithole_webgl::loopback::pair().unwrap();
        let factory = Box::new(|create: &rabbithole_webgl::trace::Create| create.context().ok());
        let service = service::spawn(Box::new(Mortal(peer, gone.clone())), factory, Arc::new(Budgets::default()), Arc::new(())).unwrap();
        let client = Client::new(Box::new(client));
        let mut page = Page::new(Some(&client));
        page.run(&format!("window.gl = scene('c'); watch('c', gl, {keep}); gl.paint(7, 0, 0)"));
        // Two seconds of nothing.
        let mut idle = |page: &mut Page| (0..30).flat_map(|_| page.tick()).collect::<Vec<_>>();
        assert_eq!(idle(&mut page), Vec::<String>::new());
        gone.store(true, std::sync::atomic::Ordering::SeqCst);
        service.join().unwrap();
        let told: &[&str] = if keep { &["c lost true true", "c restored false 0"] } else { &["c lost true true"] };
        assert_eq!(idle(&mut page), told, "{keep}");
        assert_eq!(idle(&mut page), Vec::<String>::new(), "once");
        assert_eq!(page.run("console.log(gl.isContextLost(), seen('c'))")[0].starts_with(if keep { "false" } else { "true 7,0,0,255" }), true);
    }
}
