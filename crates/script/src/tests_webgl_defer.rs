//! A WebGL canvas that nobody can see does not rasterise its animation, and
//! still shows exactly what was drawn when somebody looks.
use crate::tests::{run, setup, MockEnv};
use crate::ScriptHost;
use rabbithole_gfx::Rect;
use rabbithole_webgl::default_framebuffer_rasters as rasters;

/// A page with a tall document: a canvas, a 2D canvas for reading pixels back
/// and one that animates.
const PAGE: &str = "<div style='height:5000px'></div><canvas id=c width=4 height=4></canvas><canvas id=r width=4 height=4></canvas><canvas id=d width=4 height=4></canvas>";

/// Shared helpers: a program drawing a full-target triangle in a colour that
/// depends on the frame number; `frame` counts animation frames.
const PRELUDE: &str = r#"
  window.frame = 0;
  const canvas = document.getElementById('c');
  const gl = canvas.getContext('webgl', { preserveDrawingBuffer: !!window.preserve });
  function compile(kind, source) { const s = gl.createShader(kind); gl.shaderSource(s, source); gl.compileShader(s); return s; }
  const p = gl.createProgram();
  gl.attachShader(p, compile(gl.VERTEX_SHADER, 'attribute vec2 position;void main(){gl_Position=vec4(position,0.0,1.0);}'));
  gl.attachShader(p, compile(gl.FRAGMENT_SHADER, 'precision mediump float;uniform vec4 tint;void main(){gl_FragColor=tint;}'));
  gl.linkProgram(p); gl.useProgram(p);
  const buffer = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
  const position = gl.getAttribLocation(p, 'position'); gl.vertexAttribPointer(position, 2, gl.FLOAT, false, 0, 0); gl.enableVertexAttribArray(position);
  const tint = gl.getUniformLocation(p, 'tint');
  // Level of the red channel for frame n (kept far from 0 and 255).
  window.level = (n) => 20 + (n % 200);
  window.paint = (n) => { gl.clearColor(0, 0, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT); gl.uniform4f(tint, level(n) / 255, 0, 0, 1); gl.drawArrays(gl.TRIANGLES, 0, 3); };
  window.pixel = () => { const px = new Uint8Array(4); gl.readPixels(1, 1, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px); return px[0]; };
  // The red channel of the canvas as a 2D canvas sees it.
  window.seen = () => { const c2 = document.getElementById('r').getContext('2d'); c2.clearRect(0, 0, 4, 4); c2.drawImage(canvas, 0, 0); return c2.getImageData(1, 1, 1, 1).data[0]; };
"#;

const LOOP: &str = "const tick = () => { frame++; paint(frame); requestAnimationFrame(tick); }; requestAnimationFrame(tick);";

struct Page {
    env: MockEnv,
    host: ScriptHost,
    now: f64,
    canvas: rabbithole_dom::NodeId,
    start: u64,
}

impl Page {
    fn new(prelude_vars: &str) -> Page {
        let start = rasters();
        let (mut env, mut host) = setup(PAGE);
        env.takes_canvas_surfaces = true;
        host.document_ready(&mut env);
        let canvas = env.doc.element_by_id("c").unwrap();
        env.rects.insert(canvas, Rect::new(0.0, 5000.0, 4.0, 4.0));
        run(&mut env, &mut host, &format!("{prelude_vars}{PRELUDE}"));
        Page { env, host, now: 1000.0, canvas, start }
    }
    /// Draws and clears rasterised since the page was made.
    fn rasters(&self) -> u64 {
        rasters() - self.start
    }
    fn run(&mut self, src: &str) {
        run(&mut self.env, &mut self.host, src);
    }
    /// One animation frame.
    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.now += 17.0;
            self.env.now = self.now;
            self.host.run_timers(&mut self.env, self.now);
        }
    }
    fn eval(&mut self, src: &str) -> String {
        run(&mut self.env, &mut self.host, &format!("console.log(String({src}))")).remove(0)
    }
    fn on_screen(&mut self) {
        self.env.rects.insert(self.canvas, Rect::new(0.0, 100.0, 4.0, 4.0));
    }
    /// The red channel the engine gets when it takes the canvas pixels.
    fn taken(&mut self) -> u8 {
        let surface = self.env.canvas_surfaces.iter().find(|c| c.0 == self.canvas).expect("the surface was handed over").1;
        self.host.canvas_pixels(surface).unwrap().2[20]
    }
    fn level(&mut self, n: &str) -> u8 {
        self.eval(&format!("level({n})")).parse().unwrap()
    }
}

#[test]
fn a_canvas_on_screen_rasterises_every_frame() {
    let mut page = Page::new("");
    page.on_screen();
    page.run(LOOP);
    page.frames(12);
    // Two commands (clear and draw) every frame.
    assert_eq!(page.rasters(), 24);
    assert_eq!(page.eval("seen() === level(frame)"), "true");
}

#[test]
fn a_canvas_scrolled_off_screen_stops_rasterising_after_three_frames() {
    let mut page = Page::new("");
    page.run(LOOP);
    page.frames(3);
    assert_eq!(page.rasters(), 6, "the warm-up");
    page.frames(30);
    assert_eq!(page.eval("frame"), "33", "the animation frames keep running");
    assert_eq!(page.rasters(), 6);
}

#[test]
fn a_deferred_canvas_is_rasterised_once_when_the_engine_takes_it() {
    let mut page = Page::new("");
    page.run(LOOP);
    page.frames(30);
    let level = page.level("frame");
    assert_eq!(page.taken(), level);
    assert_eq!(page.rasters(), 8, "only the frame shown");
    assert_eq!(page.taken(), level);
    assert_eq!(page.rasters(), 8);
}

#[test]
fn a_finite_animation_run_out_of_sight_shows_its_last_frame() {
    let mut page = Page::new("");
    page.run("const tick = () => { paint(++frame); if (frame < 20) requestAnimationFrame(tick); }; requestAnimationFrame(tick);");
    page.frames(40);
    assert_eq!(page.rasters(), 6);
    let last = page.level("20");
    assert_eq!(page.taken(), last);
}

#[test]
fn scrolling_back_rasterises_the_next_frame() {
    let mut page = Page::new("");
    page.run(LOOP);
    page.frames(20);
    let done = page.rasters();
    page.env.scroll = (0.0, 4900.0);
    let images = page.env.canvas_images;
    page.frames(1);
    assert_eq!(page.rasters(), done + 2, "the first frame in view rasterises");
    assert!(page.env.canvas_images > images);
    assert_eq!(page.eval("seen() === level(frame)"), "true");
}

#[test]
fn a_canvas_drawn_once_off_screen_is_drawn_at_once() {
    let mut page = Page::new("");
    page.run("paint(7);");
    page.frames(10);
    assert_eq!(page.rasters(), 2);
    assert_eq!(page.eval("seen() === level(7)"), "true");
}

#[test]
fn deferred_draws_still_report_the_gl_errors() {
    let mut page = Page::new("");
    page.run(&format!("{LOOP} window.bad = () => {{ gl.drawElements(gl.TRIANGLES, 3, 0x1234, 0); return gl.getError(); }};"));
    page.frames(10);
    assert_eq!(page.rasters(), 6);
    assert_eq!(page.eval("bad() === gl.INVALID_ENUM"), "true");
    assert_eq!(page.eval("(() => { gl.bindBuffer(gl.ARRAY_BUFFER, null); gl.vertexAttribPointer(position, 2, gl.FLOAT, false, 0, 0); gl.drawArrays(gl.TRIANGLES, 0, 3); const e = gl.getError(); gl.bindBuffer(gl.ARRAY_BUFFER, buffer); gl.vertexAttribPointer(position, 2, gl.FLOAT, false, 0, 0); return e === gl.INVALID_OPERATION; })()"), "true");
    assert_eq!(page.eval("(() => { gl.drawArrays(gl.TRIANGLES, -1, 3); const e = gl.getError(); gl.drawArrays(gl.TRIANGLES, 0, 3); return e === gl.INVALID_VALUE && gl.getError() === 0; })()"), "true");
}

#[test]
fn draws_into_framebuffer_objects_still_happen_off_screen() {
    let mut page = Page::new("");
    page.run(r#"
      const tex = gl.createTexture(); gl.bindTexture(gl.TEXTURE_2D, tex);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 4, 4, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
      const fbo = gl.createFramebuffer(); gl.bindFramebuffer(gl.FRAMEBUFFER, fbo);
      gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, tex, 0);
      gl.bindFramebuffer(gl.FRAMEBUFFER, null);
      window.offscreen = (n) => { gl.bindFramebuffer(gl.FRAMEBUFFER, fbo); paint(n); gl.bindFramebuffer(gl.FRAMEBUFFER, null); };
      window.fboLevel = () => { gl.bindFramebuffer(gl.FRAMEBUFFER, fbo); const px = pixel(); gl.bindFramebuffer(gl.FRAMEBUFFER, null); return px; };
      const tick = () => { frame++; offscreen(frame); paint(frame); requestAnimationFrame(tick); }; requestAnimationFrame(tick);
    "#);
    page.frames(30);
    assert_eq!(page.rasters(), 6, "the default framebuffer draws wait");
    assert_eq!(page.eval("fboLevel() === level(frame)"), "true", "the framebuffer object draws do not");
    // Reading a framebuffer object is not reading the canvas.
    page.frames(5);
    assert_eq!(page.rasters(), 6);
}

#[test]
fn read_pixels_right_after_a_deferred_draw_is_exact_and_ends_the_deferring() {
    let mut page = Page::new("");
    page.run(LOOP);
    page.frames(20);
    assert_eq!(page.eval("(() => { paint(5); return pixel() === level(5); })()"), "true");
    let done = page.rasters();
    page.frames(6);
    assert_eq!(page.rasters(), done + 12);
}

#[test]
fn reading_a_deferred_canvas_as_an_image_is_exact_and_ends_the_deferring() {
    for read in [
        "seen() === level(frame)",
        "(() => { const c2 = document.getElementById('r').getContext('2d'); const image = new Image(); return canvas.toDataURL().length > 0 && (c2.drawImage(canvas, 0, 0), c2.getImageData(1, 1, 1, 1).data[0] === level(frame)); })()",
        "(() => { const t = gl.createTexture(); gl.bindTexture(gl.TEXTURE_2D, t); gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, canvas); const f = gl.createFramebuffer(); gl.bindFramebuffer(gl.FRAMEBUFFER, f); gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, t, 0); const v = pixel(); gl.bindFramebuffer(gl.FRAMEBUFFER, null); return v === level(frame); })()",
    ] {
        let mut page = Page::new("");
        page.run(LOOP);
        page.frames(20);
        assert_eq!(page.rasters(), 6, "{read}");
        assert_eq!(page.eval(read), "true", "{read}");
        let done = page.rasters();
        page.frames(6);
        assert_eq!(page.rasters(), done + 12, "{read}");
    }
}

#[test]
fn a_canvas_that_preserves_its_drawing_buffer_is_never_deferred() {
    let mut page = Page::new("window.preserve = true;");
    page.run(LOOP);
    page.frames(20);
    assert_eq!(page.rasters(), 40);
}

/// Every 2D canvas call goes through the canvas store: none of them may
/// rasterise the frames of a WebGL canvas nobody asked about.
#[test]
fn a_2d_canvas_animating_beside_a_deferred_one_rasterises_nothing() {
    let mut page = Page::new("");
    page.run(LOOP);
    page.frames(10);
    page.run("const other = document.getElementById('d').getContext('2d'); const lines = () => { other.fillRect(0, 0, 2, 2); other.getImageData(0, 0, 1, 1); requestAnimationFrame(lines); }; requestAnimationFrame(lines);");
    page.frames(20);
    let other = page.env.doc.element_by_id("d").unwrap();
    let surface = page.env.canvas_surfaces.iter().find(|c| c.0 == other).expect("the 2D canvas was presented").1;
    assert!(page.host.canvas_pixels(surface).is_some());
    assert_eq!(page.rasters(), 6);
}

#[test]
fn a_hidden_document_runs_no_animation_frames() {
    let mut page = Page::new("");
    page.on_screen();
    page.run(LOOP);
    page.frames(5);
    page.host.set_hidden(true, page.now);
    page.host.set_throttled(true);
    let done = page.rasters();
    let frame = page.eval("frame");
    page.frames(10);
    assert_eq!(page.rasters(), done);
    assert_eq!(page.eval("frame"), frame);
    assert_eq!(page.eval("document.hidden"), "true");
    page.host.set_hidden(false, page.now);
    page.host.set_throttled(false);
    page.frames(3);
    assert_eq!(page.rasters(), done + 6);
}

/// The replay comes late: the planes it draws on, or the surface copy, may not
/// be had by then. The canvas is then blank, not stale, and the next frames are
/// drawn.
#[test]
fn a_deferred_picture_without_memory_leaves_the_canvas_blank() {
    // The first allocation is the replay's, the second the surface's.
    for nth in [1, 2] {
        let mut page = Page::new("");
        page.run(LOOP);
        page.frames(20);
        assert_eq!(page.rasters(), 6, "{nth}");
        crate::fail_canvas_allocation(nth);
        assert_eq!(page.eval("canvas.toDataURL()"), "data:,", "{nth}");
        crate::fail_canvas_allocation(0);
        page.frames(2);
        assert_eq!(page.eval("seen() === level(frame)"), "true", "{nth}");
    }
}
