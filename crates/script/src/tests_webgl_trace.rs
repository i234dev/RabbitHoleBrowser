//! A recorded page, run again, shows the pictures the page saw.
use crate::tests::{run, setup};
use rabbithole_webgl::trace::{Record, Trace};

/// A textured square, then the same texture through a framebuffer object,
/// tinted. Each frame logs the picture it left.
const SCENE: &str = r#"
  const canvas=document.getElementById('c');
  const gl=canvas.getContext('webgl',{preserveDrawingBuffer:PRESERVE});
  function shader(kind,source){const s=gl.createShader(kind);gl.shaderSource(s,source);gl.compileShader(s);if(!gl.getShaderParameter(s,gl.COMPILE_STATUS))throw new Error(gl.getShaderInfoLog(s));return s;}
  globalThis.p=gl.createProgram();
  gl.attachShader(p,shader(gl.VERTEX_SHADER,'attribute vec2 position;uniform float size;varying vec2 uv;void main(){uv=position*0.5+0.5;gl_Position=vec4(position*size,0.0,1.0);}'));
  gl.attachShader(p,shader(gl.FRAGMENT_SHADER,'precision mediump float;uniform sampler2D image;uniform vec4 tint;varying vec2 uv;void main(){gl_FragColor=texture2D(image,uv)*tint;}'));
  gl.linkProgram(p);gl.useProgram(p);
  gl.bindBuffer(gl.ARRAY_BUFFER,gl.createBuffer());gl.bufferData(gl.ARRAY_BUFFER,new Float32Array([-1,-1,1,-1,-1,1,-1,1,1,-1,1,1]),gl.STATIC_DRAW);
  gl.vertexAttribPointer(0,2,gl.FLOAT,false,0,0);gl.enableVertexAttribArray(0);
  const texels=new Uint8Array([255,0,0,255, 0,255,0,255, 0,0,255,255, 255,255,0,255]);
  globalThis.image=gl.createTexture();gl.bindTexture(gl.TEXTURE_2D,image);gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,2,2,0,gl.RGBA,gl.UNSIGNED_BYTE,texels);
  for(const n of [gl.TEXTURE_MIN_FILTER,gl.TEXTURE_MAG_FILTER])gl.texParameteri(gl.TEXTURE_2D,n,gl.NEAREST);
  globalThis.size=gl.getUniformLocation(p,'size');globalThis.tint=gl.getUniformLocation(p,'tint');
  globalThis.shoot=function(){const out=new Uint8Array(canvas.width*canvas.height*4);gl.readPixels(0,0,canvas.width,canvas.height,gl.RGBA,gl.UNSIGNED_BYTE,out);console.log(Array.from(out).join(','));};
  globalThis.gl=gl;
  gl.viewport(0,0,canvas.width,canvas.height);gl.clearColor(0.2,0.2,0.2,1);gl.clear(gl.COLOR_BUFFER_BIT);
  gl.uniform1f(size,0.75);gl.uniform4f(tint,1,1,1,1);gl.drawArrays(gl.TRIANGLES,0,6);
  shoot();
"#;

const FRAMEBUFFER_FRAME: &str = r#"
  // A command that fails, and queries: none of them may shift what follows.
  gl.linkProgram(gl.createProgram());gl.bindTexture(0,image);gl.getError();gl.getParameter(gl.VIEWPORT);gl.getProgramParameter(p,gl.LINK_STATUS);gl.getUniformLocation(p,'size');
  const target=gl.createTexture();gl.bindTexture(gl.TEXTURE_2D,target);gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,16,16,0,gl.RGBA,gl.UNSIGNED_BYTE,null);
  for(const n of [gl.TEXTURE_MIN_FILTER,gl.TEXTURE_MAG_FILTER])gl.texParameteri(gl.TEXTURE_2D,n,gl.NEAREST);
  const fbo=gl.createFramebuffer();gl.bindFramebuffer(gl.FRAMEBUFFER,fbo);gl.framebufferTexture2D(gl.FRAMEBUFFER,gl.COLOR_ATTACHMENT0,gl.TEXTURE_2D,target,0);
  gl.viewport(0,0,16,16);gl.bindTexture(gl.TEXTURE_2D,image);gl.clear(gl.COLOR_BUFFER_BIT);gl.uniform1f(size,0.5);gl.uniform4f(tint,0.5,1,1,1);gl.drawArrays(gl.TRIANGLES,0,6);
  gl.bindFramebuffer(gl.FRAMEBUFFER,null);gl.viewport(0,0,canvas.width,canvas.height);gl.bindTexture(gl.TEXTURE_2D,target);
  gl.clear(gl.COLOR_BUFFER_BIT);gl.uniform1f(size,1.0);gl.uniform4f(tint,1,1,1,1);gl.drawArrays(gl.TRIANGLES,0,6);
  shoot();
"#;

const RESIZED_FRAME: &str = r#"
  canvas.width=29;canvas.height=19;gl.viewport(0,0,29,19);gl.clear(gl.COLOR_BUFFER_BIT);gl.drawArrays(gl.TRIANGLES,0,6);
  shoot();
"#;

/// The picture as `readPixels` lists it: bottom row first.
fn as_read(rgba: &[u8], width: u32) -> String {
    rgba.chunks_exact(width as usize * 4).rev().flatten().map(u8::to_string).collect::<Vec<_>>().join(",")
}

#[test]
fn a_recorded_page_replays_picture_by_picture() {
    let dir = std::env::temp_dir().join(format!("rh-webgl-trace-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for preserve in [false, true] {
        let (width, height) = if preserve { (39u32, 23u32) } else { (37, 23) };
        let (mut env, mut host) = setup(&format!("<canvas id=c width={width} height={height}></canvas>"));
        crate::set_webgl_trace_dir(Some(dir.clone()));
        let mut seen = run(&mut env, &mut host, &SCENE.replace("PRESERVE", &preserve.to_string()));
        crate::set_webgl_trace_dir(None);
        seen.extend(run(&mut env, &mut host, FRAMEBUFFER_FRAME));
        seen.extend(run(&mut env, &mut host, RESIZED_FRAME));
        assert_eq!(seen.len(), 3, "{:?}", env.errors());

        let file = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| std::fs::read(entry.ok()?.path()).ok())
            .find(|bytes| Trace::parse(bytes).is_ok_and(|t| (t.create.width, t.create.height) == (width, height)))
            .expect("a trace of this canvas");
        assert!(file.starts_with(b"# RabbitHole WebGL trace. It may hold page content"));
        let trace = Trace::parse(&file).unwrap();
        assert_eq!(trace.create.preserve, preserve);
        let records: Vec<_> = Trace::parse(&file).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(records.iter().filter(|r| matches!(r, Record::Present)).count(), 3);
        assert!(records.iter().any(|r| *r == Record::Resize { width: 29, height: 19 }));
        let mut context = trace.create.context().unwrap();
        let mut pictures = Vec::new();
        trace.replay(&mut context, |c| pictures.push(as_read(c.framebuffer_rgba(), c.dimensions().0))).unwrap();
        assert_eq!(pictures.len(), 3);
        for (i, (replayed, live)) in pictures.iter().zip(&seen).enumerate() {
            assert!(replayed == live, "preserve {preserve}: frame {i} differs");
        }
        // The frames are not blank, nor all the same.
        assert!(seen[0] != seen[1]);
        assert!(seen[0].contains("255,0,0,255"), "the texture was sampled");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
