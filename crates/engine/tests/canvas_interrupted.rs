//! What an on-screen WebGL canvas shows after a frame that was cut short: the
//! drawing buffer is presented when it was drawn to or cleared since it was
//! last composited, and keeps what was last shown otherwise.
use rabbithole_engine::gfx::Canvas;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

/// Frame 1 draws red all over. Frame 2 runs `before`, passes into a
/// framebuffer object, and ends with `end` in place of the final draw.
#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    preserve: bool,
    before: &'static str,
    end: &'static str,
}

const THROW: &str = "throw new Error('frame cut');";
/// Only the watchdog's uncatchable stop ends this.
const STOPPED: &str = "for (;;) { try { for (;;) {} } catch (e) {} }";

const CLEAR: &str = "gl.clearColor(0, 0, 1, 1); gl.clear(gl.COLOR_BUFFER_BIT);";
const CLEAR_BUFFER: &str = "gl.clearBufferfv(gl.COLOR, 0, [0, 0, 1, 1]);";
const CLEAR_DEPTH: &str = "gl.clear(gl.DEPTH_BUFFER_BIT);";

fn page(case: &Case) -> String {
    format!(
        "<!doctype html><style>body{{margin:0}}canvas{{display:block}}</style><canvas id=c width=50 height=50></canvas><script>\
         const gl = document.getElementById('c').getContext('webgl2', {{ preserveDrawingBuffer: {preserve} }});\
         const compile = (k, s) => {{ const sh = gl.createShader(k); gl.shaderSource(sh, s); gl.compileShader(sh); return sh; }};\
         const p = gl.createProgram();\
         gl.attachShader(p, compile(gl.VERTEX_SHADER, 'attribute vec2 a;void main(){{gl_Position=vec4(a,0.0,1.0);}}'));\
         gl.attachShader(p, compile(gl.FRAGMENT_SHADER, 'precision mediump float;uniform vec4 c;void main(){{gl_FragColor=c;}}'));\
         gl.linkProgram(p); gl.useProgram(p); const u = gl.getUniformLocation(p, 'c');\
         gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());\
         gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);\
         gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0); gl.enableVertexAttribArray(0);\
         const draw = (r, g, b) => {{ gl.uniform4f(u, r, g, b, 1); gl.drawArrays(gl.TRIANGLES, 0, 3); }};\
         const fbo = gl.createFramebuffer(), tex = gl.createTexture();\
         gl.bindTexture(gl.TEXTURE_2D, tex); gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 50, 50, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);\
         gl.bindTexture(gl.TEXTURE_2D, null);\
         gl.bindFramebuffer(gl.FRAMEBUFFER, fbo); gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, tex, 0);\
         gl.bindFramebuffer(gl.FRAMEBUFFER, null);\
         window.frame = 0; window.shownAt = 0;\
         const one = () => {{ draw(1, 0, 0); frame = 1; }};\
         const two = () => {{ frame = 2; {before}\
           gl.bindFramebuffer(gl.FRAMEBUFFER, fbo); gl.clearColor(0, 0, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT); draw(0, 1, 1); gl.bindFramebuffer(gl.FRAMEBUFFER, null);\
           {end} }};\
         const three = () => {{ draw(0, 1, 0); frame = 3; }};\
         window.one = one; window.two = two; window.three = three;\
         </script>",
        preserve = case.preserve,
        before = case.before,
        end = case.end,
    )
}

fn step(engine: &mut Engine, page: &mut Page, screen: &mut Canvas) {
    for _ in 0..25 {
        if engine.tick(page).relayout {
            engine.render_damage(page, screen);
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

fn colour(screen: &Canvas) -> &'static str {
    let p = screen.data[25 * 400 + 25];
    match (p >> 16 & 255, p >> 8 & 255, p & 255) {
        (255, 0, 0) => "red (frame 1)",
        (0, 0, 255) => "blue (frame 2's clear)",
        (0, 255, 0) => "green (frame 3)",
        (255, 255, 255) => "blank",
        (0, 0, 0) => "black",
        _ => "other",
    }
}

/// Runs the frames as animation frames (the third draws green all over); what
/// is on screen after the second and after the third.
fn run(case: &Case) -> (String, String) {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut loaded = engine.load_html(&page(case), Url::parse("https://example.test/").unwrap(), Viewport { width: 400., height: 600. });
    let mut screen = Canvas::new(400, 600);
    engine.render_damage(&mut loaded, &mut screen);
    let mut frame = |name: &str, engine: &mut Engine, screen: &mut Canvas| {
        let outcome = engine.eval_with_outcome(&mut loaded, &format!("requestAnimationFrame({name}); 0")).1;
        if outcome.relayout {
            engine.render_damage(&mut loaded, screen);
        }
        step(engine, &mut loaded, screen);
    };
    frame("one", &mut engine, &mut screen);
    let first = colour(&screen);
    assert_eq!(first, "red (frame 1)", "{}", case.name);
    frame("two", &mut engine, &mut screen);
    let second = colour(&screen).to_string();
    frame("three", &mut engine, &mut screen);
    let third = colour(&screen).to_string();
    (second, third)
}

#[test]
fn what_a_cut_frame_shows() {
    // (Read once, before any realm exists.)
    std::env::set_var("RH_TASK_BUDGET_MS", "400");
    std::env::set_var("RH_TASK_GRACE_MS", "400");
    let mut cases = Vec::new();
    for preserve in [false, true] {
        for (name, before, end) in [
            ("clear, throw", CLEAR, THROW),
            ("no clear, throw", "", THROW),
            ("clearBufferfv, throw", CLEAR_BUFFER, THROW),
            ("depth clear, throw", CLEAR_DEPTH, THROW),
            ("clear, stopped", CLEAR, STOPPED),
            ("no clear, stopped", "", STOPPED),
        ] {
            cases.push(Case { name, preserve, before, end });
        }
    }
    let mut failures = Vec::new();
    for case in &cases {
        let (second, third) = run(case);
        // A clear of the canvas is presented even when the frame ends there. A
        // buffer that is not preserved was emptied by the last composite, so
        // clearing its depth alone presents it empty.
        let want = match case.before {
            CLEAR | CLEAR_BUFFER => "blue (frame 2's clear)",
            CLEAR_DEPTH if !case.preserve => "blank",
            _ => "red (frame 1)",
        };
        if second != want || third != "green (frame 3)" {
            failures.push(format!("preserve={} {}: after frame 2 {second}; after frame 3 {third}", case.preserve, case.name));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
