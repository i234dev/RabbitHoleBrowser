//! WebGL bindings exercise the real software backend through JavaScript.
use crate::tests::{run, setup};

#[path = "tests_webgl_offsets.rs"]
mod offsets;
#[path = "tests_webgl_preprocessor.rs"]
mod preprocessing;


#[test]
fn webgl_float_uniform_families_cannot_be_inferred_from_array_lengths() {
    let(mut env,mut host)=setup("<canvas id=a width=1 height=1></canvas><canvas id=b width=1 height=1></canvas>");
    let out=run(&mut env,&mut host,r#"
      for(const [id,version] of [['a',1],['b',2]]) {
        const gl=document.getElementById(id).getContext(version===2?'webgl2':'webgl',{preserveDrawingBuffer:true,premultipliedAlpha:false});
        const prefix=version===2?'#version 300 es\n':'';
        const vertex=prefix+(version===2?'in':'attribute')+' vec2 position;void main(){gl_Position=vec4(position,0.0,1.0);}';
        const fragment=prefix+'precision mediump float;'+(version===2?'out vec4 pixel;':'')+'uniform bool flag;uniform float gain;uniform vec4 tint;void main(){if(flag){'+(version===2?'pixel':'gl_FragColor')+'=tint*gain;}else{'+(version===2?'pixel':'gl_FragColor')+'=vec4(0.0);}}';
        function compile(kind,source){const s=gl.createShader(kind);gl.shaderSource(s,source);gl.compileShader(s);if(!gl.getShaderParameter(s,gl.COMPILE_STATUS))throw new Error(gl.getShaderInfoLog(s));return s;}
        const p=gl.createProgram();gl.attachShader(p,compile(gl.VERTEX_SHADER,vertex));gl.attachShader(p,compile(gl.FRAGMENT_SHADER,fragment));gl.linkProgram(p);
        if(!gl.getProgramParameter(p,gl.LINK_STATUS))throw new Error(gl.getProgramInfoLog(p));gl.useProgram(p);
        const buffer=gl.createBuffer();gl.bindBuffer(gl.ARRAY_BUFFER,buffer);gl.bufferData(gl.ARRAY_BUFFER,new Float32Array([-1,-1,3,-1,-1,3]),gl.STATIC_DRAW);
        const position=gl.getAttribLocation(p,'position');gl.vertexAttribPointer(position,2,gl.FLOAT,false,0,0);gl.enableVertexAttribArray(position);
        const locations={flag:gl.getUniformLocation(p,'flag'),gain:gl.getUniformLocation(p,'gain'),tint:gl.getUniformLocation(p,'tint')};
        gl.uniform1i(locations.flag,1);gl.uniform1fv(locations.gain,[0.5]);gl.uniform4fv(locations.tint,[1,0.5,0.25,1]);
        function pixel(){gl.drawArrays(gl.TRIANGLES,0,3);const bytes=new Uint8Array(4);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,bytes);return Array.from(bytes).join(',');}
        console.log(version,pixel());
        for(const [target,method,data,error] of [
          ['tint','uniform1fv',[0,0,0,0],gl.INVALID_OPERATION],
          ['tint','uniform2fv',[0,0,0,0],gl.INVALID_OPERATION],
          ['gain','uniform4fv',[0,0,0,0],gl.INVALID_OPERATION],
          ['gain','uniform2fv',[0],gl.INVALID_VALUE],
          ['flag','uniform2fv',[0,0],gl.INVALID_OPERATION],
          ['gain','uniform1fv',[],gl.INVALID_VALUE]
        ]) {
          gl[method](locations[target],new Float32Array(data));
          console.log(gl.getError()===error,gl.getUniform(p,locations.flag),gl.getUniform(p,locations.gain),Array.from(gl.getUniform(p,locations.tint)).join(','),pixel());
        }
        gl.uniform1fv(null,new Float32Array([]));console.log(gl.getError(),pixel());
        gl.uniform1fv(locations.gain,[0.25]);console.log(gl.getError(),pixel());
      }
    "#);
    let mut expected=Vec::new();
    for version in [1,2] {
        expected.push(format!("{version} 128,64,32,128"));
        for _ in 0..6 { expected.push("true true 0.5 1,0.5,0.25,1 128,64,32,128".to_string()); }
        expected.push("0 128,64,32,128".to_string());
        expected.push("0 64,32,16,64".to_string());
    }
    assert_eq!(out,expected);assert!(env.errors().is_empty(),"{:?}",env.errors());
}


#[test]
fn webgl_scalar_boolean_uniforms_preserve_types_updates_and_relink_defaults() {
    let(mut env,mut host)=setup("<canvas id=a width=1 height=1></canvas><canvas id=b width=1 height=1></canvas>");
    let out=run(&mut env,&mut host,r#"
      for(const [id,version] of [['a',1],['b',2]]) {
        const gl=document.getElementById(id).getContext(version===2?'webgl2':'webgl',{preserveDrawingBuffer:true,premultipliedAlpha:false});
        const prefix=version===2?'#version 300 es\n':'';
        const vertex=prefix+(version===2?'in':'attribute')+' vec2 position;void main(){gl_Position=vec4(position,0.0,1.0);}';
        const fragment=prefix+'precision mediump float;'+(version===2?'out vec4 pixel;':'')+'uniform bool enabled;bool original(){return enabled;}vec4 shade(bool enabled){if(original())return vec4(1.0,0.0,0.0,1.0);return vec4(0.0,1.0,0.0,1.0);}void main(){'+(version===2?'pixel':'gl_FragColor')+'=shade(false);}';
        function compile(kind,source){const s=gl.createShader(kind);gl.shaderSource(s,source);gl.compileShader(s);if(!gl.getShaderParameter(s,gl.COMPILE_STATUS))throw new Error(gl.getShaderInfoLog(s));return s;}
        const p=gl.createProgram();gl.attachShader(p,compile(gl.VERTEX_SHADER,vertex));gl.attachShader(p,compile(gl.FRAGMENT_SHADER,fragment));gl.linkProgram(p);
        if(!gl.getProgramParameter(p,gl.LINK_STATUS))throw new Error(gl.getProgramInfoLog(p));gl.useProgram(p);
        const buffer=gl.createBuffer();gl.bindBuffer(gl.ARRAY_BUFFER,buffer);gl.bufferData(gl.ARRAY_BUFFER,new Float32Array([-1,-1,3,-1,-1,3]),gl.STATIC_DRAW);
        const position=gl.getAttribLocation(p,'position');gl.vertexAttribPointer(position,2,gl.FLOAT,false,0,0);gl.enableVertexAttribArray(position);
        let enabled=gl.getUniformLocation(p,'enabled');const info=gl.getActiveUniform(p,0);
        function pixel(){gl.drawArrays(gl.TRIANGLES,0,3);const bytes=new Uint8Array(4);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,bytes);return Array.from(bytes).join(',');}
        console.log(version,info.type===gl.BOOL,typeof gl.getUniform(p,enabled),gl.getUniform(p,enabled),pixel());
        gl.uniform1i(enabled,-500);console.log(gl.getUniform(p,enabled),pixel());
        gl.uniform1iv(enabled,new Int32Array([0]));console.log(gl.getUniform(p,enabled),pixel());
        gl.uniform1f(enabled,0.25);console.log(gl.getUniform(p,enabled),pixel());
        gl.uniform1fv(enabled,new Float32Array([-0]));console.log(gl.getUniform(p,enabled),pixel());
        gl.uniform1i(enabled,1);gl.uniform2f(enabled,0,0);console.log(gl.getError()===gl.INVALID_OPERATION,gl.getUniform(p,enabled),pixel());
        const old=enabled;gl.linkProgram(p);enabled=gl.getUniformLocation(p,'enabled');gl.uniform1i(old,1);
        console.log(gl.getError()===gl.INVALID_OPERATION,typeof gl.getUniform(p,enabled),gl.getUniform(p,enabled),pixel());
      }
    "#);
    let mut expected=Vec::new();
    for version in [1,2] {
        expected.push(format!("{version} true boolean false 0,255,0,255"));
        expected.extend(["true 255,0,0,255","false 0,255,0,255","true 255,0,0,255","false 0,255,0,255","true true 255,0,0,255","true boolean false 0,255,0,255"].map(String::from));
    }
    assert_eq!(out,expected);
    assert!(env.errors().is_empty(),"{:?}",env.errors());
}


#[test]
fn webgl_boolean_selection_block_scopes_and_early_returns_draw_real_pixels() {
    let (mut env,mut host)=setup("<canvas id=a width=2 height=1></canvas><canvas id=b width=2 height=1></canvas>");
    let out=run(&mut env,&mut host,r#"
      for(const [id,version] of [['a',1],['b',2]]) {
        const gl=document.getElementById(id).getContext(version===2?'webgl2':'webgl',{preserveDrawingBuffer:true,premultipliedAlpha:false});
        const prefix=version===2?'#version 300 es\n':'';
        const target=version===2?'pixel':'gl_FragColor';
        const vs=prefix+(version===2?'in':'attribute')+' vec2 position;vec4 project(vec2 p){if(p.x<0.0)return vec4(p,0.0,1.0);return vec4(p,0.0,1.0);}void main(){gl_Position=project(position);}';
        const fs=prefix+'precision mediump float;'+(version===2?'out vec4 pixel;':'')+'uniform float gain;bool isLeft(float x){return x<gain;}vec4 shade(bool selected){if(selected){vec4 value=vec4(1.0,0.0,0.0,1.0);{vec4 value=vec4(0.0,1.0,0.0,1.0);}return value;}else return vec4(0.0,1.0,0.0,1.0);}void main(){bool gain=isLeft(gl_FragCoord.x);'+target+'=shade(gain);if(gain)return;'+target+'=shade(gain);}';
        function compile(kind,source){const s=gl.createShader(kind);gl.shaderSource(s,source);gl.compileShader(s);if(!gl.getShaderParameter(s,gl.COMPILE_STATUS))throw new Error(gl.getShaderInfoLog(s));return s;}
        const p=gl.createProgram();gl.attachShader(p,compile(gl.VERTEX_SHADER,vs));gl.attachShader(p,compile(gl.FRAGMENT_SHADER,fs));gl.linkProgram(p);
        if(!gl.getProgramParameter(p,gl.LINK_STATUS))throw new Error(gl.getProgramInfoLog(p));gl.useProgram(p);
        const buffer=gl.createBuffer();gl.bindBuffer(gl.ARRAY_BUFFER,buffer);gl.bufferData(gl.ARRAY_BUFFER,new Float32Array([-1,-1,3,-1,-1,3]),gl.STATIC_DRAW);
        const position=gl.getAttribLocation(p,'position');gl.vertexAttribPointer(position,2,gl.FLOAT,false,0,0);gl.enableVertexAttribArray(position);
        const gain=gl.getUniformLocation(p,'gain');gl.uniform1f(gain,1);gl.drawArrays(gl.TRIANGLES,0,3);
        const bytes=new Uint8Array(8);gl.readPixels(0,0,2,1,gl.RGBA,gl.UNSIGNED_BYTE,bytes);console.log(version,gain!==null,Array.from(bytes).join(','));
        for(const extra of [(version===2?'in':'varying')+' bool unsupported;','']) {
          const bad=gl.createShader(gl.FRAGMENT_SHADER);
          const body=extra?'': 'if(1.0){}';
          gl.shaderSource(bad,prefix+'precision mediump float;'+(version===2?'out vec4 pixel;':'')+extra+'void main(){'+body+target+'=vec4(1.0);}');gl.compileShader(bad);
          console.log(!gl.getShaderParameter(bad,gl.COMPILE_STATUS),gl.getShaderInfoLog(bad).includes('bool'),gl.getError());
        }
      }
    "#);
    assert_eq!(out,["1 true 255,0,0,255,0,255,0,255","true true 0","true true 0","2 true 255,0,0,255,0,255,0,255","true true 0","true true 0"]);
    assert!(env.errors().is_empty(),"{:?}",env.errors());
}

#[test]
fn webgl_user_shader_helpers_preserve_scopes_types_and_pixel_results() {
    let (mut env, mut host) =
        setup("<canvas id=a width=1 height=1></canvas><canvas id=b width=1 height=1></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
      for (const [id, version] of [['a',1],['b',2]]) {
        const gl=document.getElementById(id).getContext(version===2?'webgl2':'webgl',{preserveDrawingBuffer:true,premultipliedAlpha:false});
        const prefix=version===2?'#version 300 es\n':'';
        const vertex=prefix+(version===2?'in':'attribute')+' vec2 position;vec2 copy(in vec2 value){return value;}void main(){gl_Position=vec4(copy(position),0.0,1.0);}';
        const target=version===2?'pixel':'gl_FragColor';
        const fragment=prefix+'precision mediump float;'+(version===2?'out vec4 pixel;':'')+'uniform float gain;float globalGain(){float gain=gain;return gain;}float nested(float gain){float local=gain;gain=0.0;return local+globalGain();}vec4 shade(in vec4 color){return color*nested(0.25);}vec4 color(){vec4 shade=shade(vec4(1.0,0.5,0.25,1.0));return shade;}void main(){'+target+'=color();}';
        function compile(kind,source){const s=gl.createShader(kind);gl.shaderSource(s,source);gl.compileShader(s);if(!gl.getShaderParameter(s,gl.COMPILE_STATUS))throw new Error(gl.getShaderInfoLog(s));return s;}
        const p=gl.createProgram();gl.attachShader(p,compile(gl.VERTEX_SHADER,vertex));gl.attachShader(p,compile(gl.FRAGMENT_SHADER,fragment));gl.linkProgram(p);
        if(!gl.getProgramParameter(p,gl.LINK_STATUS))throw new Error(gl.getProgramInfoLog(p));gl.useProgram(p);
        const buffer=gl.createBuffer();gl.bindBuffer(gl.ARRAY_BUFFER,buffer);gl.bufferData(gl.ARRAY_BUFFER,new Float32Array([-1,-1,3,-1,-1,3]),gl.STATIC_DRAW);
        const position=gl.getAttribLocation(p,'position');gl.vertexAttribPointer(position,2,gl.FLOAT,false,0,0);gl.enableVertexAttribArray(position);
        const gain=gl.getUniformLocation(p,'gain');gl.uniform1f(gain,0.25);gl.drawArrays(gl.TRIANGLES,0,3);
        const bytes=new Uint8Array(4);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,bytes);console.log(version,gain!==null,Array.from(bytes).join(','));
        const invalid=gl.createShader(gl.FRAGMENT_SHADER);
        gl.shaderSource(invalid,prefix+'precision mediump float;'+(version===2?'out vec4 pixel;':'')+'float f(float x){return f(x);}void main(){'+target+'=vec4(f(1.0));}');gl.compileShader(invalid);
        console.log(!gl.getShaderParameter(invalid,gl.COMPILE_STATUS),gl.getShaderInfoLog(invalid).includes('recursive'),gl.getError());
      }
    "#,
    );
    assert_eq!(
        out,
        [
            "1 true 128,64,32,128",
            "true true 0",
            "2 true 128,64,32,128",
            "true true 0"
        ]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

const SHADERS: &str = r#"
function shader(gl, type, source) {
  const object = gl.createShader(type);
  gl.shaderSource(object, source); gl.compileShader(object);
  if (!gl.getShaderParameter(object, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(object));
  return object;
}
function triangleProgram(gl) {
  const program = gl.createProgram();
  gl.attachShader(program, shader(gl, gl.VERTEX_SHADER, 'attribute vec2 position; void main() { gl_Position = vec4(position, 0.0, 1.0); }'));
  gl.attachShader(program, shader(gl, gl.FRAGMENT_SHADER, 'precision mediump float; void main() { gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0); }'));
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(program));
  gl.useProgram(program);
  const buffer = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1,-1, 1,-1, 0,1]), gl.STATIC_DRAW);
  const location = gl.getAttribLocation(program, 'position');
  gl.vertexAttribPointer(location, 2, gl.FLOAT, false, 0, 0); gl.enableVertexAttribArray(location);
  return program;
}
"#;

#[test]
fn webgl_clear_context_lock_and_aliases() {
    let (mut env, mut host) =
        setup("<canvas id=a width=8 height=8></canvas><canvas id=b></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
      const a = document.getElementById('a'), b = document.getElementById('b');
      console.log(new OffscreenCanvas(1,1).getContext('webgl2') instanceof WebGL2RenderingContext);
      const gl = a.getContext('webgl', {preserveDrawingBuffer:true});
      console.log(gl instanceof WebGLRenderingContext, gl.canvas === a, gl === a.getContext('experimental-webgl'), a.getContext('2d') === null);
      b.getContext('2d'); console.log(b.getContext('webgl') === null);
      gl.clearColor(.25,.5,.75,1); gl.clear(gl.COLOR_BUFFER_BIT);
      const pixel = new Uint8Array(4); gl.readPixels(4,4,1,1,gl.RGBA,gl.UNSIGNED_BYTE,pixel);
      console.log(Array.from(pixel).join(','), gl.getError(), gl.drawingBufferWidth, gl.drawingBufferHeight);
      console.log(gl.getContextAttributes().antialias, gl.getSupportedExtensions().length, gl.getExtension('imaginary') === null);
      console.log(gl.getParameter(0x9245), gl.getError() === gl.INVALID_ENUM);
      console.log(gl.getParameter(gl.VENDOR), gl.getParameter(gl.RENDERER), /^WebGL 1\.0 \(/.test(gl.getParameter(gl.VERSION)));
      const info = gl.getExtension('WEBGL_debug_renderer_info');
      console.log(info === gl.getExtension('webgl_debug_renderer_info'), String(info), info.UNMASKED_VENDOR_WEBGL, gl.getParameter(info.UNMASKED_VENDOR_WEBGL), typeof gl.getParameter(info.UNMASKED_RENDERER_WEBGL), gl.getError());
    "#,
    );
    assert_eq!(
        out,
        [
            "true",
            "true true true true",
            "true",
            "64,128,191,255 0 8 8",
            "false 18 true",
            "null true",
            "WebKit WebKit WebGL true",
            "true [object WebGLDebugRendererInfo] 37445 Google Inc. (RabbitHole) string 0"
        ]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl_triangle_pixels_reach_canvas2d_sources() {
    let (mut env, mut host) =
        setup("<canvas id=a width=8 height=8></canvas><canvas id=b width=8 height=8></canvas>");
    let source = format!(
        "{SHADERS}\n{}",
        r#"
      const a = document.getElementById('a'), gl = a.getContext('webgl', {premultipliedAlpha:false,preserveDrawingBuffer:true});
      triangleProgram(gl); gl.drawArrays(gl.TRIANGLES,0,3);
      const pixel = new Uint8Array(4); gl.readPixels(4,3,1,1,gl.RGBA,gl.UNSIGNED_BYTE,pixel);
      console.log(Array.from(pixel).join(','), gl.getError());
      gl.readPixels(0,7,1,1,gl.RGBA,gl.UNSIGNED_BYTE,pixel); console.log(Array.from(pixel).join(','));
      const copy = document.getElementById('b').getContext('2d'); copy.drawImage(a,0,0);
      console.log(Array.from(copy.getImageData(4,4,1,1).data).join(','));
      console.log(a.toDataURL().startsWith('data:image/png;base64,'));
    "#
    );
    let out = run(&mut env, &mut host, &source);
    assert_eq!(out, ["255,0,0,255 0", "0,0,0,0", "255,0,0,255", "true"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl_objects_errors_and_shader_failures_are_observable() {
    let (mut env, mut host) =
        setup("<canvas id=a width=4 height=4></canvas><canvas id=b width=4 height=4></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
      const gl=document.getElementById('a').getContext('webgl',{preserveDrawingBuffer:true});
      const other=document.getElementById('b').getContext('webgl',{preserveDrawingBuffer:true});
      console.log(gl.createShader(12345)===null,gl.getError()===gl.INVALID_ENUM);
      const bad=gl.createShader(gl.FRAGMENT_SHADER);gl.shaderSource(bad,'void main(){float x=1.0;gl_FragColor=vec4(x);}');gl.compileShader(bad);
      console.log(gl.getShaderParameter(bad,gl.COMPILE_STATUS)===false,gl.getShaderInfoLog(bad).length>0);
      const p=gl.createProgram();gl.attachShader(p,bad);gl.linkProgram(p);
      console.log(gl.getProgramParameter(p,gl.LINK_STATUS)===false,gl.getProgramInfoLog(p).length>0);
      gl.useProgram(p);console.log(gl.getError()===gl.INVALID_OPERATION);
      gl.viewport(0,0,-1,4);console.log(gl.getError()===gl.INVALID_VALUE);
      let threw=false;try{gl.bindBuffer(gl.ARRAY_BUFFER,bad);}catch(e){threw=e instanceof TypeError;}console.log(threw);
      gl.compileShader(other.createShader(gl.VERTEX_SHADER));console.log(gl.getError()===gl.INVALID_OPERATION);
      console.log(gl.createFramebuffer() instanceof WebGLFramebuffer,gl.getError()===gl.NO_ERROR);
      gl.enable(gl.CULL_FACE);console.log(gl.getError()===gl.NO_ERROR&&gl.isEnabled(gl.CULL_FACE));
      const data=new Uint8Array([17,18,19,20]);gl.readPixels(0,0,2,2,gl.RGBA,gl.UNSIGNED_BYTE,data);
      console.log(gl.getError()===gl.INVALID_OPERATION,Array.from(data).join(','));
      let constructor=false;try{new WebGLBuffer();}catch(e){constructor=e instanceof TypeError;}console.log(constructor);
      const buffer=gl.createBuffer();console.log(gl.isBuffer(buffer));gl.bindBuffer(gl.ARRAY_BUFFER,buffer);gl.bufferData(gl.ARRAY_BUFFER,16,gl.STATIC_DRAW);
      console.log(gl.isBuffer(buffer),gl.getBufferParameter(gl.ARRAY_BUFFER,gl.BUFFER_SIZE));gl.deleteBuffer(buffer);console.log(gl.isBuffer(buffer),gl.getParameter(gl.ARRAY_BUFFER_BINDING)===null);
    "#,
    );
    assert_eq!(
        out,
        [
            "true true",
            "true true",
            "true true",
            "true",
            "true",
            "true",
            "true",
            "true true",
            "true",
            "true 17,18,19,20",
            "true",
            "false",
            "true 16",
            "false true"
        ]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl_framebuffer_objects_depth_queries_and_errors_are_real() {
    let (mut env, mut host) =
        setup("<canvas id=a width=2 height=2></canvas><canvas id=b></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
      const gl=document.getElementById('a').getContext('webgl',{preserveDrawingBuffer:true});
      const other=document.getElementById('b').getContext('webgl');
      const f=gl.createFramebuffer(),r=gl.createRenderbuffer(),t=gl.createTexture();
      console.log(f instanceof WebGLFramebuffer,r instanceof WebGLRenderbuffer,gl.isFramebuffer(f),gl.isRenderbuffer(r));
      gl.bindFramebuffer(gl.FRAMEBUFFER,f);console.log(gl.isFramebuffer(f),gl.getParameter(gl.FRAMEBUFFER_BINDING)===f,gl.checkFramebufferStatus(gl.FRAMEBUFFER)===gl.FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT);
      gl.clear(gl.COLOR_BUFFER_BIT);console.log(gl.getError()===gl.INVALID_FRAMEBUFFER_OPERATION);
      gl.bindTexture(gl.TEXTURE_2D,t);gl.framebufferTexture2D(gl.FRAMEBUFFER,gl.COLOR_ATTACHMENT0,gl.TEXTURE_2D,t,0);console.log(gl.checkFramebufferStatus(gl.FRAMEBUFFER)===gl.FRAMEBUFFER_INCOMPLETE_ATTACHMENT);
      gl.bindTexture(gl.TEXTURE_2D,t);gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,2,2,0,gl.RGBA,gl.UNSIGNED_BYTE,null);
      gl.bindRenderbuffer(gl.RENDERBUFFER,r);gl.renderbufferStorage(gl.RENDERBUFFER,gl.DEPTH_COMPONENT16,2,2);gl.framebufferRenderbuffer(gl.FRAMEBUFFER,gl.DEPTH_ATTACHMENT,gl.RENDERBUFFER,r);
      console.log(gl.isRenderbuffer(r),gl.getParameter(gl.RENDERBUFFER_BINDING)===r,gl.checkFramebufferStatus(gl.FRAMEBUFFER)===gl.FRAMEBUFFER_COMPLETE);
      console.log(gl.getRenderbufferParameter(gl.RENDERBUFFER,gl.RENDERBUFFER_WIDTH),gl.getRenderbufferParameter(gl.RENDERBUFFER,gl.RENDERBUFFER_DEPTH_SIZE),gl.getParameter(gl.ALPHA_BITS),gl.getParameter(gl.DEPTH_BITS));
      console.log(gl.getFramebufferAttachmentParameter(gl.FRAMEBUFFER,gl.COLOR_ATTACHMENT0,gl.FRAMEBUFFER_ATTACHMENT_OBJECT_NAME)===t,gl.getFramebufferAttachmentParameter(gl.FRAMEBUFFER,gl.DEPTH_ATTACHMENT,gl.FRAMEBUFFER_ATTACHMENT_OBJECT_NAME)===r);
      let conversions=0;gl.bindFramebuffer({valueOf(){conversions++;return gl.FRAMEBUFFER;}},f);console.log(conversions,gl.getError());
      gl.bindFramebuffer(gl.FRAMEBUFFER,other.createFramebuffer());console.log(gl.getError()===gl.INVALID_OPERATION,gl.getParameter(gl.FRAMEBUFFER_BINDING)===f);
      let brand=false;try{gl.bindFramebuffer(gl.FRAMEBUFFER,t);}catch(e){brand=e instanceof TypeError;}console.log(brand);
      gl.deleteRenderbuffer(r);console.log(gl.isRenderbuffer(r),gl.getParameter(gl.RENDERBUFFER_BINDING)===null,gl.getParameter(gl.DEPTH_BITS));
      gl.deleteTexture(t);console.log(gl.getFramebufferAttachmentParameter(gl.FRAMEBUFFER,gl.COLOR_ATTACHMENT0,gl.FRAMEBUFFER_ATTACHMENT_OBJECT_NAME)===null,gl.checkFramebufferStatus(gl.FRAMEBUFFER)===gl.FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT);
      gl.deleteFramebuffer(f);console.log(gl.isFramebuffer(f),gl.getParameter(gl.FRAMEBUFFER_BINDING)===null,gl.getError());
    "#,
    );
    assert_eq!(
        out,
        [
            "true true false false",
            "true true true",
            "true",
            "true",
            "true true true",
            "2 16 8 16",
            "true true",
            "1 0",
            "true true",
            "true",
            "false true 0",
            "true true",
            "false true 0"
        ]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl_offscreen_framebuffer_pixels_sample_into_default_without_presentation_leaks() {
    let (mut env, mut host) = setup("<canvas id=a width=1 height=1></canvas>");
    let source = format!(
        "{SHADERS}\n{TEXTURED_QUAD}\n{}",
        r#"
      const canvas=document.getElementById('a'),gl=canvas.getContext('webgl',{preserveDrawingBuffer:true,alpha:false,premultipliedAlpha:false});
      gl.clearColor(0,0,1,1);gl.clear(gl.COLOR_BUFFER_BIT);
      const f=gl.createFramebuffer(),t=gl.createTexture();gl.bindTexture(gl.TEXTURE_2D,t);
      gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,3,2,0,gl.RGBA,gl.UNSIGNED_BYTE,null);gl.bindFramebuffer(gl.FRAMEBUFFER,f);gl.framebufferTexture2D(gl.FRAMEBUFFER,gl.COLOR_ATTACHMENT0,gl.TEXTURE_2D,t,0);
      gl.clearColor(1,0,0,.5);gl.clear(gl.COLOR_BUFFER_BIT);const pixel=new Uint8Array(4);gl.readPixels(2,1,1,1,gl.RGBA,gl.UNSIGNED_BYTE,pixel);console.log(Array.from(pixel).join(','));
      const copy=document.createElement('canvas');copy.width=1;copy.height=1;const ctx=copy.getContext('2d');ctx.drawImage(canvas,0,0);console.log(Array.from(ctx.getImageData(0,0,1,1).data).join(','));
      gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,2,2,0,gl.RGBA,gl.UNSIGNED_BYTE,null);gl.clearColor(1,0,0,1);gl.clear(gl.COLOR_BUFFER_BIT);
      gl.enable(gl.SCISSOR_TEST);gl.scissor(0,1,2,1);gl.clearColor(0,1,0,1);gl.clear(gl.COLOR_BUFFER_BIT);gl.disable(gl.SCISSOR_TEST);
      gl.bindFramebuffer(gl.FRAMEBUFFER,null);canvas.width=2;canvas.height=2;gl.viewport(0,0,2,2);textureQuad(gl);gl.bindTexture(gl.TEXTURE_2D,t);
      gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_MIN_FILTER,gl.NEAREST);gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_MAG_FILTER,gl.NEAREST);
      gl.drawArrays(gl.TRIANGLE_STRIP,0,4);for(const y of [0,1]){gl.readPixels(0,y,1,1,gl.RGBA,gl.UNSIGNED_BYTE,pixel);console.log(Array.from(pixel).join(','));}
      console.log(gl.drawingBufferWidth,gl.drawingBufferHeight,gl.getError());
    "#
    );
    assert_eq!(
        run(&mut env, &mut host, &source),
        [
            "255,0,0,128",
            "0,0,255,255",
            "255,0,0,255",
            "0,255,0,255",
            "2 2 0"
        ]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl_framebuffer_feedback_and_incomplete_read_do_not_change_pixels() {
    let (mut env, mut host) = setup("<canvas id=a width=2 height=2></canvas>");
    let source = format!(
        "{SHADERS}\n{TEXTURED_QUAD}\n{}",
        r#"
      const gl=document.getElementById('a').getContext('webgl',{preserveDrawingBuffer:true});textureQuad(gl);
      const t=gl.getParameter(gl.TEXTURE_BINDING_2D);gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,2,2,0,gl.RGBA,gl.UNSIGNED_BYTE,null);
      const f=gl.createFramebuffer();gl.bindFramebuffer(gl.FRAMEBUFFER,f);gl.framebufferTexture2D(gl.FRAMEBUFFER,gl.COLOR_ATTACHMENT0,gl.TEXTURE_2D,t,0);gl.clearColor(1,0,0,1);gl.clear(gl.COLOR_BUFFER_BIT);
      gl.drawArrays(gl.TRIANGLE_STRIP,0,4);console.log(gl.getError()===gl.INVALID_OPERATION);
      const pixel=new Uint8Array(4);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,pixel);console.log(Array.from(pixel).join(','));
      gl.framebufferTexture2D(gl.FRAMEBUFFER,gl.COLOR_ATTACHMENT0,gl.TEXTURE_2D,null,0);pixel.fill(17);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,pixel);console.log(gl.getError()===gl.INVALID_FRAMEBUFFER_OPERATION,Array.from(pixel).join(','));
      gl.bindFramebuffer(gl.FRAMEBUFFER,null);gl.drawArrays(gl.TRIANGLE_STRIP,0,4);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,pixel);console.log(Array.from(pixel).join(','),gl.getError());
    "#
    );
    assert_eq!(
        run(&mut env, &mut host, &source),
        ["true", "255,0,0,255", "true 17,17,17,17", "255,0,0,255 0"]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl2_framebuffer_bindings_and_deleted_inactive_attachments_survive() {
    let (mut env, mut host) = setup("<canvas id=a width=2 height=2></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
      const gl=document.getElementById('a').getContext('webgl2',{preserveDrawingBuffer:true});
      function make(w,color){const t=gl.createTexture();gl.bindTexture(gl.TEXTURE_2D,t);gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,w,1,0,gl.RGBA,gl.UNSIGNED_BYTE,null);const f=gl.createFramebuffer();gl.bindFramebuffer(gl.FRAMEBUFFER,f);gl.framebufferTexture2D(gl.FRAMEBUFFER,gl.COLOR_ATTACHMENT0,gl.TEXTURE_2D,t,0);gl.clearColor(...color);gl.clear(gl.COLOR_BUFFER_BIT);return [f,t];}
      const [a,ta]=make(1,[1,0,0,1]),[b,tb]=make(3,[0,1,0,1]),pixel=new Uint8Array(4);
      gl.bindFramebuffer(gl.READ_FRAMEBUFFER,a);gl.clearColor(0,0,1,1);gl.clear(gl.COLOR_BUFFER_BIT);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,pixel);
      console.log(gl.getParameter(gl.READ_FRAMEBUFFER_BINDING)===a,gl.getParameter(gl.DRAW_FRAMEBUFFER_BINDING)===b,Array.from(pixel).join(','));
      gl.bindFramebuffer(gl.FRAMEBUFFER,null);gl.deleteTexture(ta);gl.bindFramebuffer(gl.READ_FRAMEBUFFER,a);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,pixel);
      console.log(gl.isTexture(ta),gl.checkFramebufferStatus(gl.READ_FRAMEBUFFER)===gl.FRAMEBUFFER_COMPLETE,gl.getFramebufferAttachmentParameter(gl.READ_FRAMEBUFFER,gl.COLOR_ATTACHMENT0,gl.FRAMEBUFFER_ATTACHMENT_OBJECT_NAME)===ta,Array.from(pixel).join(','));
      gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER,b);gl.deleteFramebuffer(b);console.log(gl.getParameter(gl.DRAW_FRAMEBUFFER_BINDING)===null,gl.getParameter(gl.READ_FRAMEBUFFER_BINDING)===a);
      gl.bindFramebuffer(gl.READ_FRAMEBUFFER,null);gl.deleteFramebuffer(a);console.log(gl.getError());
    "#,
    );
    assert_eq!(
        out,
        [
            "true true 255,0,0,255",
            "false true true 255,0,0,255",
            "true true",
            "0"
        ]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl_framebuffer_depth_is_independent_of_default_context_depth_attribute() {
    let (mut env, mut host) = setup("<canvas id=a width=2 height=2></canvas>");
    let source = format!(
        "{SHADERS}\n{}",
        r#"
      const gl=document.getElementById('a').getContext('webgl',{depth:false,preserveDrawingBuffer:true});
      const p=gl.createProgram();
      gl.attachShader(p,shader(gl,gl.VERTEX_SHADER,'attribute vec2 position;uniform float z;void main(){gl_Position=vec4(position,z,1.0);}'));
      gl.attachShader(p,shader(gl,gl.FRAGMENT_SHADER,'precision mediump float;uniform vec4 color;void main(){gl_FragColor=color;}'));gl.linkProgram(p);gl.useProgram(p);
      const b=gl.createBuffer();gl.bindBuffer(gl.ARRAY_BUFFER,b);gl.bufferData(gl.ARRAY_BUFFER,new Float32Array([-1,-1,3,-1,-1,3]),gl.STATIC_DRAW);const a=gl.getAttribLocation(p,'position');gl.vertexAttribPointer(a,2,gl.FLOAT,false,0,0);gl.enableVertexAttribArray(a);
      const z=gl.getUniformLocation(p,'z'),color=gl.getUniformLocation(p,'color'),pixel=new Uint8Array(4);
      function draw(depth,c){gl.uniform1f(z,depth);gl.uniform4fv(color,c);gl.drawArrays(gl.TRIANGLES,0,3);}
      function sample(){gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,pixel);return Array.from(pixel).join(',');}
      gl.enable(gl.DEPTH_TEST);
      const t=gl.createTexture();gl.bindTexture(gl.TEXTURE_2D,t);gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,2,2,0,gl.RGBA,gl.UNSIGNED_BYTE,null);
      const f=gl.createFramebuffer();gl.bindFramebuffer(gl.FRAMEBUFFER,f);gl.framebufferTexture2D(gl.FRAMEBUFFER,gl.COLOR_ATTACHMENT0,gl.TEXTURE_2D,t,0);
      const r=gl.createRenderbuffer();gl.bindRenderbuffer(gl.RENDERBUFFER,r);gl.renderbufferStorage(gl.RENDERBUFFER,gl.DEPTH_COMPONENT16,2,2);gl.framebufferRenderbuffer(gl.FRAMEBUFFER,gl.DEPTH_ATTACHMENT,gl.RENDERBUFFER,r);
      draw(-.8,[0,1,0,1]);draw(.8,[1,0,0,1]);console.log(sample(),gl.isEnabled(gl.DEPTH_TEST),gl.getParameter(gl.DEPTH_BITS));
      gl.bindFramebuffer(gl.FRAMEBUFFER,null);draw(-.8,[0,1,0,1]);draw(.8,[1,0,0,1]);console.log(sample(),gl.isEnabled(gl.DEPTH_TEST),gl.getParameter(gl.DEPTH_BITS));
      gl.bindFramebuffer(gl.FRAMEBUFFER,f);gl.disable(gl.DEPTH_TEST);gl.enable(gl.DEPTH_TEST);gl.clear(gl.DEPTH_BUFFER_BIT);draw(-.8,[0,1,0,1]);draw(.8,[1,0,0,1]);console.log(sample(),gl.getError());
    "#
    );
    assert_eq!(
        run(&mut env, &mut host, &source),
        ["0,255,0,255 true 16", "255,0,0,255 true 0", "0,255,0,255 0"]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl_resize_clears_pixels_but_preserves_gl_state() {
    let (mut env, mut host) = setup("<canvas id=a width=4 height=4></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
      const a=document.getElementById('a'),gl=a.getContext('webgl',{preserveDrawingBuffer:true});
      gl.clearColor(1,0,0,1);gl.clear(gl.COLOR_BUFFER_BIT);gl.viewport(1,1,2,2);
      a.width=4;
      const pixel=new Uint8Array(4);gl.readPixels(1,1,1,1,gl.RGBA,gl.UNSIGNED_BYTE,pixel);console.log(Array.from(pixel).join(','));
      a.width=8;a.height=6;
      console.log(gl.drawingBufferWidth,gl.drawingBufferHeight,Array.from(gl.getParameter(gl.VIEWPORT)).join(','));
      console.log(Array.from(gl.getParameter(gl.COLOR_CLEAR_VALUE)).join(','));
      gl.clear(gl.COLOR_BUFFER_BIT);gl.readPixels(7,5,1,1,gl.RGBA,gl.UNSIGNED_BYTE,pixel);console.log(Array.from(pixel).join(','),gl.getError());
    "#,
    );
    assert_eq!(out, ["0,0,0,0", "8 6 1,1,2,2", "1,0,0,1", "255,0,0,255 0"]);
}

#[test]
fn webgl_readback_orientation_alignment_and_outside_pixels() {
    let (mut env, mut host) =
        setup("<canvas id=a width=4 height=4></canvas><canvas id=b width=4 height=4></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
      const a=document.getElementById('a'),gl=a.getContext('webgl',{preserveDrawingBuffer:true});
      gl.clearColor(0,0,1,1);gl.clear(gl.COLOR_BUFFER_BIT);gl.enable(gl.SCISSOR_TEST);gl.scissor(0,0,4,2);gl.clearColor(1,0,0,1);gl.clear(gl.COLOR_BUFFER_BIT);
      const rgba=new Uint8ClampedArray(64);gl.readPixels(0,0,4,4,gl.RGBA,gl.UNSIGNED_BYTE,rgba);
      console.log(Array.from(rgba.slice(0,4)).join(','),Array.from(rgba.slice(60,64)).join(','));
      const copy=document.getElementById('b').getContext('2d');copy.drawImage(a,0,0);
      console.log(Array.from(copy.getImageData(0,0,1,1).data).join(','),Array.from(copy.getImageData(0,3,1,1).data).join(','));
      const padded=new Uint8Array(12);padded.fill(7);gl.pixelStorei(gl.PACK_ALIGNMENT,8);gl.readPixels(0,0,1,2,gl.RGBA,gl.UNSIGNED_BYTE,padded);
      console.log(Array.from(padded).join(','));
      gl.pixelStorei(gl.PACK_ALIGNMENT,4);const outside=new Uint8Array(16);outside.fill(9);gl.readPixels(-1,-1,2,2,gl.RGBA,gl.UNSIGNED_BYTE,outside);
      console.log(Array.from(outside).join(','),gl.getError());
    "#,
    );
    assert_eq!(
        out,
        [
            "255,0,0,255 0,0,255,255",
            "0,0,255,255 255,0,0,255",
            "255,0,0,255,7,7,7,7,255,0,0,255",
            "9,9,9,9,9,9,9,9,9,9,9,9,255,0,0,255 0"
        ]
    );
}

#[test]
fn webgl_linked_reflection_and_uniform_values_are_real() {
    let (mut env, mut host) = setup("<canvas id=a width=4 height=4></canvas>");
    let source = format!(
        "{SHADERS}\n{}",
        r#"
      const gl=document.getElementById('a').getContext('webgl',{preserveDrawingBuffer:true});
      const p=gl.createProgram();gl.attachShader(p,shader(gl,gl.VERTEX_SHADER,'attribute vec2 position;void main(){gl_Position=vec4(position,0.0,1.0);}'));
      gl.attachShader(p,shader(gl,gl.FRAGMENT_SHADER,'precision mediump float;uniform vec4 color;void main(){gl_FragColor=color;}'));gl.linkProgram(p);gl.useProgram(p);
      console.log(gl.getProgramParameter(p,gl.ACTIVE_ATTRIBUTES),gl.getProgramParameter(p,gl.ACTIVE_UNIFORMS));
      const a=gl.getActiveAttrib(p,0),u=gl.getActiveUniform(p,0);console.log(a.name,a.type===gl.FLOAT_VEC2,u.name,u.type===gl.FLOAT_VEC4);
      const location=gl.getUniformLocation(p,'color');console.log(location instanceof WebGLUniformLocation,Array.from(gl.getUniform(p,location)).join(','));
      gl.uniform4fv(location,new Float32Array([0,.5,1,1]));console.log(Array.from(gl.getUniform(p,location)).join(','),gl.getError());
      gl.linkProgram(p);gl.uniform4f(location,1,0,0,1);console.log(gl.getError()===gl.INVALID_OPERATION);
    "#
    );
    let out = run(&mut env, &mut host, &source);
    assert_eq!(
        out,
        [
            "1 1",
            "position true color true",
            "true 0,0,0,0",
            "0,0.5,1,1 0",
            "true"
        ]
    );
}

#[test]
fn webgl_context_loss_on_oversized_resize_is_bounded() {
    let (mut env, mut host) = setup("<canvas id=a width=4 height=4></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
      const a=document.getElementById('a'),gl=a.getContext('webgl');
      a.addEventListener('webglcontextlost',event=>console.log(event instanceof WebGLContextEvent,event.cancelable,event.statusMessage.length>0));
      a.width=50000;
      console.log(gl.isContextLost(),gl.drawingBufferWidth,gl.getContextAttributes()===null,gl.getError()===gl.CONTEXT_LOST_WEBGL,gl.getError());
      console.log(a.toDataURL()==='data:,');
    "#,
    );
    assert_eq!(out, ["true 0 true true 0", "true", "true true true"]);
}

#[test]
fn webgl_presentation_respects_alpha_and_default_buffer_discard() {
    let (mut env, mut host) = setup("<canvas id=a width=2 height=2></canvas><canvas id=b width=2 height=2></canvas><canvas id=c width=2 height=2></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
      const a=document.getElementById('a'),gl=a.getContext('webgl',{preserveDrawingBuffer:true,premultipliedAlpha:true});
      gl.clearColor(.5,0,0,.5);gl.clear(gl.COLOR_BUFFER_BIT);const raw=new Uint8Array(4);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,raw);console.log(Array.from(raw).join(','));
      const copy=document.getElementById('b').getContext('2d');copy.drawImage(a,0,0);console.log(Array.from(copy.getImageData(0,0,1,1).data).join(','));
      const opaque=document.getElementById('c').getContext('webgl',{alpha:false,preserveDrawingBuffer:true});opaque.clearColor(0,1,0,0);opaque.clear(opaque.COLOR_BUFFER_BIT);opaque.readPixels(0,0,1,1,opaque.RGBA,opaque.UNSIGNED_BYTE,raw);console.log(Array.from(raw).join(','),opaque.getContextAttributes().alpha);
      const transient=document.createElement('canvas');document.body.appendChild(transient);transient.width=2;transient.height=2;const t=transient.getContext('webgl');t.clearColor(1,0,0,1);t.clear(t.COLOR_BUFFER_BIT);
      queueMicrotask(()=>{const data=new Uint8Array(4);t.readPixels(0,0,1,1,t.RGBA,t.UNSIGNED_BYTE,data);console.log(Array.from(data).join(','));});
    "#,
    );
    assert_eq!(
        out,
        ["128,0,0,128", "255,0,0,128", "0,255,0,255 false", "0,0,0,0"]
    );
}

#[test]
fn webgl_textured_quad_reads_real_rgba_and_unpack_transformations() {
    let (mut env, mut host) = setup("<canvas id=a width=4 height=4></canvas>");
    let source = format!(
        "{SHADERS}\n{}",
        r#"
      const gl=document.getElementById('a').getContext('webgl',{preserveDrawingBuffer:true,premultipliedAlpha:false});
      const p=gl.createProgram();
      gl.attachShader(p,shader(gl,gl.VERTEX_SHADER,'attribute vec2 position;attribute vec2 uv;varying vec2 vUv;void main(){gl_Position=vec4(position,0.0,1.0);vUv=uv;}'));
      gl.attachShader(p,shader(gl,gl.FRAGMENT_SHADER,'precision mediump float;uniform sampler2D image;varying vec2 vUv;void main(){gl_FragColor=texture2D(image,vUv);}'));gl.linkProgram(p);gl.useProgram(p);
      for(const pair of [['position',[-1,-1,1,-1,-1,1,1,1]],['uv',[0,0,1,0,0,1,1,1]]]){const b=gl.createBuffer();gl.bindBuffer(gl.ARRAY_BUFFER,b);gl.bufferData(gl.ARRAY_BUFFER,new Float32Array(pair[1]),gl.STATIC_DRAW);const a=gl.getAttribLocation(p,pair[0]);gl.vertexAttribPointer(a,2,gl.FLOAT,false,0,0);gl.enableVertexAttribArray(a);}
      const t=gl.createTexture();gl.bindTexture(gl.TEXTURE_2D,t);gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_MIN_FILTER,gl.NEAREST);gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_MAG_FILTER,gl.NEAREST);
      const source=new Uint8Array([255,0,0,255,0,255,0,255,0,0,255,255,255,255,255,255]);
      gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,2,2,0,gl.RGBA,gl.UNSIGNED_BYTE,source);gl.uniform1i(gl.getUniformLocation(p,'image'),0);gl.drawArrays(gl.TRIANGLE_STRIP,0,4);
      const data=new Uint8Array(4);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,data);console.log(Array.from(data).join(','),gl.getError());
      gl.readPixels(0,3,1,1,gl.RGBA,gl.UNSIGNED_BYTE,data);console.log(Array.from(data).join(','));
      gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL,true);gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,2,2,0,gl.RGBA,gl.UNSIGNED_BYTE,source);gl.drawArrays(gl.TRIANGLE_STRIP,0,4);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,data);console.log(Array.from(data).join(','));
      gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_MAG_FILTER,gl.NEAREST_MIPMAP_LINEAR);console.log(gl.getError()===gl.INVALID_ENUM,gl.getTexParameter(gl.TEXTURE_2D,gl.TEXTURE_MAG_FILTER)===gl.NEAREST);
      gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,2,2,0,gl.RGBA,gl.UNSIGNED_BYTE,new Uint8Array(3));console.log(gl.getError()===gl.INVALID_OPERATION);
      gl.deleteTexture(t);console.log(gl.isTexture(t),gl.getParameter(gl.TEXTURE_BINDING_2D)===null);
    "#
    );
    let out = run(&mut env, &mut host, &source);
    assert_eq!(
        out,
        [
            "255,0,0,255 0",
            "0,0,255,255",
            "0,0,255,255",
            "true true",
            "true",
            "false true"
        ]
    );
}

const TEXTURED_QUAD: &str = r#"
function textureQuad(gl) {
  const p=gl.createProgram();
  gl.attachShader(p,shader(gl,gl.VERTEX_SHADER,'attribute vec2 position;attribute vec2 uv;varying vec2 vUv;void main(){gl_Position=vec4(position,0.0,1.0);vUv=uv;}'));
  gl.attachShader(p,shader(gl,gl.FRAGMENT_SHADER,'precision mediump float;uniform sampler2D image;varying vec2 vUv;void main(){gl_FragColor=texture2D(image,vUv);}'));
  gl.linkProgram(p);gl.useProgram(p);
  for(const pair of [['position',[-1,-1,1,-1,-1,1,1,1]],['uv',[0,0,1,0,0,1,1,1]]]){
    const b=gl.createBuffer();gl.bindBuffer(gl.ARRAY_BUFFER,b);gl.bufferData(gl.ARRAY_BUFFER,new Float32Array(pair[1]),gl.STATIC_DRAW);
    const a=gl.getAttribLocation(p,pair[0]);gl.vertexAttribPointer(a,2,gl.FLOAT,false,0,0);gl.enableVertexAttribArray(a);
  }
  const t=gl.createTexture();gl.bindTexture(gl.TEXTURE_2D,t);gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_MIN_FILTER,gl.NEAREST);gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_MAG_FILTER,gl.NEAREST);
  gl.uniform1i(gl.getUniformLocation(p,'image'),0);return p;
}
"#;

#[test]
fn webgl_texture_uploads_canvas_imagedata_and_imagebitmap_pixels() {
    let (mut env, mut host) = setup(
        "<canvas id=a width=4 height=4></canvas><canvas id=source width=2 height=2></canvas>",
    );
    let source = format!(
        "{SHADERS}\n{TEXTURED_QUAD}\n{}",
        r#"
      const gl=document.getElementById('a').getContext('webgl',{preserveDrawingBuffer:true,premultipliedAlpha:false});textureQuad(gl);
      const image=document.getElementById('source'),ctx=image.getContext('2d');ctx.fillStyle='rgba(255,0,0,0.5)';ctx.fillRect(0,0,2,1);ctx.fillStyle='blue';ctx.fillRect(0,1,2,1);
      const data=new Uint8Array(4);function pixel(){gl.drawArrays(gl.TRIANGLE_STRIP,0,4);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,data);return Array.from(data).join(',');}
      gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,gl.RGBA,gl.UNSIGNED_BYTE,image);console.log(pixel());
      gl.pixelStorei(gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL,true);gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,gl.RGBA,gl.UNSIGNED_BYTE,image);console.log(pixel());
      gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL,true);gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,gl.RGBA,gl.UNSIGNED_BYTE,image);console.log(pixel());
      createImageBitmap(image).then(bitmap=>{
        gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,gl.RGBA,gl.UNSIGNED_BYTE,bitmap);console.log(pixel());
        gl.texSubImage2D(gl.TEXTURE_2D,0,0,0,gl.RGBA,gl.UNSIGNED_BYTE,new ImageData(new Uint8ClampedArray([0,255,0,255]),1,1));console.log(pixel(),gl.getError());
      });
    "#
    );
    let mut out = run(&mut env, &mut host, &source);
    // createImageBitmap resolves from a task.
    let before = env.logs.len();
    let now = env.now + 1000.0;
    host.run_timers(&mut env, now);
    host.run_jobs(&mut env);
    out.extend(env.logs[before..].iter().filter(|(l, _)| l == "log").map(|(_, m)| m.clone()));
    assert_eq!(
        out,
        [
            "255,0,0,128",
            "128,0,0,128",
            "0,0,255,255",
            "255,0,0,128",
            "0,255,0,255 0"
        ]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl_deleted_attached_resources_remain_live_until_released() {
    let (mut env, mut host) = setup("<canvas id=a width=4 height=4></canvas>");
    let source = format!(
        "{SHADERS}\n{}",
        r#"
      const gl=document.getElementById('a').getContext('webgl',{preserveDrawingBuffer:true});const p=triangleProgram(gl);
      const attached=gl.getAttachedShaders(p)[0];console.log(attached instanceof WebGLObject,p instanceof WebGLObject);
      gl.deleteShader(attached);console.log(gl.isShader(attached),gl.getShaderParameter(attached,gl.DELETE_STATUS));
      gl.deleteProgram(p);console.log(gl.isProgram(p),gl.getProgramParameter(p,gl.DELETE_STATUS));gl.drawArrays(gl.TRIANGLES,0,3);console.log(gl.getError());
      gl.useProgram(null);console.log(gl.isProgram(p),gl.isShader(attached));
      console.log(gl.getShaderParameter(attached,gl.DELETE_STATUS)===null,gl.getError()===gl.INVALID_VALUE);
    "#
    );
    let out = run(&mut env, &mut host, &source);
    assert_eq!(
        out,
        [
            "true true",
            "true true",
            "true true",
            "0",
            "false false",
            "true true"
        ]
    );
}

#[test]
fn webgl_argument_errors_alignment_and_creation_limits_do_not_allocate_huge_buffers() {
    let (mut env,mut host)=setup("<canvas id=a width=4 height=4></canvas><canvas id=huge width=50000 height=50000></canvas><canvas id=reentrant width=4 height=4></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
      const a=document.getElementById('a'),gl=a.getContext('webgl',{preserveDrawingBuffer:true});
      let thrown=0;for(const callback of [()=>gl.enableVertexAttribArray(),()=>gl.getExtension(),()=>gl.getShaderPrecisionFormat(),()=>gl.isShader(),()=>gl.clear()]){try{callback();}catch(error){if(error instanceof TypeError)thrown++;}}console.log(thrown);
      const b=gl.createBuffer();gl.bindBuffer(gl.ARRAY_BUFFER,b);gl.bufferData(gl.ARRAY_BUFFER,32,gl.STATIC_DRAW);gl.vertexAttribPointer(0,2,gl.FLOAT,false,0,1);console.log(gl.getError()===gl.INVALID_OPERATION);
      gl.vertexAttribPointer(0,2,gl.FLOAT,false,256,0);console.log(gl.getError()===gl.INVALID_VALUE);
      const huge=document.getElementById('huge');huge.addEventListener('webglcontextcreationerror',event=>console.log(event.cancelable,event.statusMessage.length>0));console.log(huge.getContext('webgl')===null);
      const c=document.getElementById('reentrant');const options={get alpha(){c.getContext('2d');return true;}};console.log(c.getContext('webgl',options)===null,c.getContext('2d')!==null);
    "#,
    );
    assert_eq!(out, ["5", "true", "true", "true true", "true", "true true"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl1_context_lock_and_glsl100_ceiling_remain_independent_of_webgl2() {
    let (mut env, mut host) = setup("<canvas id=a width=4 height=4></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
      const canvas=document.getElementById('a'),gl=canvas.getContext('webgl');console.log(canvas.getContext('webgl2')===null);
      const s=gl.createShader(gl.FRAGMENT_SHADER);
      gl.shaderSource(s,'#version 300 es\nprecision mediump float;out vec4 color;void main(){color=vec4(1.0);}');gl.compileShader(s);
      console.log(gl.getShaderParameter(s,gl.COMPILE_STATUS)===false,gl.getShaderInfoLog(s).length>0,gl.getParameter(gl.VERSION).startsWith('WebGL 1.0'),gl.getError());
    "#,
    );
    assert_eq!(out, ["true", "true true true 0"]);
}

#[test]
fn webgl_sampler_integer_sequences_do_not_round_through_float32() {
    let (mut env, mut host) = setup("<canvas id=a width=4 height=4></canvas>");
    let source = format!(
        "{SHADERS}\n{TEXTURED_QUAD}\n{}",
        r#"
      const gl=document.getElementById('a').getContext('webgl',{preserveDrawingBuffer:true});const p=textureQuad(gl);
      const loc=gl.getUniformLocation(p,'image');gl.uniform1iv(loc,[4294967297]);console.log(gl.getUniform(p,loc),gl.getError());
    "#
    );
    assert_eq!(run(&mut env, &mut host, &source), ["1 0"]);
}

#[test]
fn webgl_enum_arguments_are_converted_once_before_native_commands() {
    let (mut env, mut host) = setup("<canvas id=a width=4 height=4></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
      const gl=document.getElementById('a').getContext('webgl',{preserveDrawingBuffer:true});
      let shaderConversions=0;const shader=gl.createShader({valueOf(){shaderConversions++;return shaderConversions===1?gl.VERTEX_SHADER:gl.FRAGMENT_SHADER;}});
      console.log(shaderConversions,gl.getShaderParameter(shader,gl.SHADER_TYPE)===gl.VERTEX_SHADER);
      const b=gl.createBuffer();gl.bindBuffer(gl.ARRAY_BUFFER,b);
      let targets=0;gl.bufferData({valueOf(){targets++;return targets===1?gl.ARRAY_BUFFER:gl.ELEMENT_ARRAY_BUFFER;}},new Float32Array([1]),gl.STATIC_DRAW);
      console.log(targets,gl.getBufferParameter(gl.ARRAY_BUFFER,gl.BUFFER_SIZE),gl.getError());
      let numberError=false;try{gl.clearColor(1n,0,0,1);}catch(error){numberError=error instanceof TypeError;}console.log(numberError);
      targets=0;gl.bufferSubData({valueOf(){targets++;return targets===1?gl.ARRAY_BUFFER:gl.ELEMENT_ARRAY_BUFFER;}},0,new Float32Array([.5]));console.log(targets,gl.getError());
    "#,
    );
    assert_eq!(out, ["1 true", "1 4 0", "true", "1 0"]);
}

#[test]
fn webgl_linear_texture_filtering_reads_interpolated_pixels() {
    let (mut env, mut host) = setup("<canvas id=a width=3 height=3></canvas>");
    let source = format!(
        "{SHADERS}\n{TEXTURED_QUAD}\n{}",
        r#"
      const gl=document.getElementById('a').getContext('webgl',{preserveDrawingBuffer:true,premultipliedAlpha:false});textureQuad(gl);
      gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_WRAP_S,gl.CLAMP_TO_EDGE);gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_WRAP_T,gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_MIN_FILTER,gl.LINEAR);gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_MAG_FILTER,gl.LINEAR);
      gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,2,2,0,gl.RGBA,gl.UNSIGNED_BYTE,new Uint8Array([255,0,0,255,0,255,0,255,0,0,255,255,255,255,255,255]));
      gl.drawArrays(gl.TRIANGLE_STRIP,0,4);const data=new Uint8Array(4);
      for(const xy of [[0,0],[1,1],[0,2]]){gl.readPixels(xy[0],xy[1],1,1,gl.RGBA,gl.UNSIGNED_BYTE,data);console.log(Array.from(data).join(','));}
      console.log(gl.getError(),gl.getTexParameter(gl.TEXTURE_2D,gl.TEXTURE_MIN_FILTER)===gl.LINEAR,gl.getTexParameter(gl.TEXTURE_2D,gl.TEXTURE_MAG_FILTER)===gl.LINEAR);
      gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_MAG_FILTER,gl.NEAREST);gl.drawArrays(gl.TRIANGLE_STRIP,0,4);console.log(gl.getError()===gl.INVALID_OPERATION);
      gl.readPixels(1,1,1,1,gl.RGBA,gl.UNSIGNED_BYTE,data);console.log(Array.from(data).join(','));
    "#
    );
    assert_eq!(
        run(&mut env, &mut host, &source),
        [
            "255,0,0,255",
            "128,128,128,255",
            "0,0,255,255",
            "0 true true",
            // Mixed filters are valid; NEAREST magnification picks one texel.
            "false",
            "255,255,255,255"
        ]
    );
}

#[test]
fn webgl_blending_state_validates_enums_atomically_and_converts_once() {
    let (mut env, mut host) = setup("<canvas id=a width=4 height=4></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
      const gl=document.getElementById('a').getContext('webgl',{preserveDrawingBuffer:true});
      console.log(gl.isEnabled(gl.BLEND),gl.getParameter(gl.BLEND),gl.getParameter(gl.BLEND_SRC_RGB)===gl.ONE,gl.getParameter(gl.BLEND_DST_ALPHA)===gl.ZERO,gl.getParameter(gl.BLEND_EQUATION)===gl.FUNC_ADD);
      gl.enable(gl.BLEND);console.log(gl.isEnabled(gl.BLEND),gl.getParameter(gl.BLEND),gl.getError());
      let count=0;gl.blendFunc({valueOf(){count++;return gl.SRC_ALPHA;}},gl.ONE_MINUS_SRC_ALPHA);
      console.log(count,gl.getParameter(gl.BLEND_SRC_RGB)===gl.SRC_ALPHA,gl.getParameter(gl.BLEND_SRC_ALPHA)===gl.SRC_ALPHA);
      gl.blendFuncSeparate(gl.CONSTANT_COLOR,gl.CONSTANT_ALPHA,gl.ONE,gl.ZERO);
      console.log(gl.getError()===gl.INVALID_OPERATION,gl.getParameter(gl.BLEND_SRC_RGB)===gl.SRC_ALPHA);
      gl.blendFuncSeparate(gl.ONE,gl.ZERO,gl.CONSTANT_COLOR,gl.CONSTANT_ALPHA);console.log(gl.getError());
      gl.blendFuncSeparate(gl.ONE,gl.SRC_ALPHA_SATURATE,gl.ONE,gl.ZERO);console.log(gl.getError()===gl.INVALID_ENUM,gl.getParameter(gl.BLEND_DST_ALPHA)===gl.CONSTANT_ALPHA);
      gl.blendEquationSeparate(gl.FUNC_SUBTRACT,0x8007);console.log(gl.getError()===gl.INVALID_ENUM,gl.getParameter(gl.BLEND_EQUATION_RGB)===gl.FUNC_ADD);
      gl.blendEquationSeparate(gl.FUNC_REVERSE_SUBTRACT,gl.FUNC_SUBTRACT);console.log(gl.getParameter(gl.BLEND_EQUATION_RGB)===gl.FUNC_REVERSE_SUBTRACT,gl.getParameter(gl.BLEND_EQUATION_ALPHA)===gl.FUNC_SUBTRACT);
      gl.blendColor(-1,2,0.25,NaN);const c=gl.getParameter(gl.BLEND_COLOR);c[2]=0;console.log(Array.from(gl.getParameter(gl.BLEND_COLOR)).join(','));
      let errors=0;for(const f of [()=>gl.blendFunc(1),()=>gl.blendFuncSeparate(1,0,1),()=>gl.blendEquation(),()=>gl.blendEquationSeparate(1),()=>gl.blendColor(1,0,0),()=>gl.blendColor(1n,0,0,0)]){try{f();}catch(e){if(e instanceof TypeError)errors++;}}
      gl.disable(gl.BLEND);console.log(errors,gl.isEnabled(gl.BLEND),gl.getError());
      document.getElementById('a').width=4;console.log(gl.getParameter(gl.BLEND_EQUATION_RGB)===gl.FUNC_REVERSE_SUBTRACT,gl.getParameter(gl.BLEND_SRC_ALPHA)===gl.CONSTANT_COLOR);
      gl.enable(gl.BLEND);document.getElementById('a').width=5000;console.log(gl.isEnabled(gl.BLEND),gl.getParameter(gl.BLEND));
    "#,
    );
    assert_eq!(
        out,
        [
            "false false true true true",
            "true true 0",
            "1 true true",
            "true true",
            "0",
            "true true",
            "true true",
            "true true",
            "0,1,0.25,0",
            "6 false 0",
            "true true",
            "false null"
        ]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl_blending_draws_real_pixels_and_clear_ignores_equations() {
    let (mut env, mut host) = setup("<canvas id=a width=4 height=4></canvas>");
    run(&mut env, &mut host, SHADERS);
    let out = run(
        &mut env,
        &mut host,
        r#"
      const gl=document.getElementById('a').getContext('webgl',{preserveDrawingBuffer:true,premultipliedAlpha:false});
      const p=triangleProgram(gl),fs=gl.getAttachedShaders(p).find(s=>gl.getShaderParameter(s,gl.SHADER_TYPE)===gl.FRAGMENT_SHADER);
      gl.shaderSource(fs,'precision mediump float; uniform vec4 color; void main(){gl_FragColor=color;}');gl.compileShader(fs);gl.linkProgram(p);gl.useProgram(p);
      const color=gl.getUniformLocation(p,'color'),pixel=new Uint8Array(4);
      const sample=()=>{gl.readPixels(1,1,1,1,gl.RGBA,gl.UNSIGNED_BYTE,pixel);return Array.from(pixel).join(',');};
      gl.clearColor(0,0,1,1);gl.clear(gl.COLOR_BUFFER_BIT);gl.enable(gl.BLEND);
      gl.blendFuncSeparate(gl.SRC_ALPHA,gl.ONE_MINUS_SRC_ALPHA,gl.ONE,gl.ONE_MINUS_SRC_ALPHA);
      gl.uniform4f(color,1,0,0,0.5);gl.drawArrays(gl.TRIANGLES,0,3);console.log(sample(),gl.getError());
      gl.blendEquation(gl.FUNC_REVERSE_SUBTRACT);gl.clearColor(0.25,0.5,0.75,0.5);gl.clear(gl.COLOR_BUFFER_BIT);console.log(sample());
      gl.blendFunc(gl.ONE,gl.ONE);gl.uniform4f(color,0.125,0.25,0.5,0.25);gl.drawArrays(gl.TRIANGLES,0,3);console.log(sample());
      gl.disable(gl.BLEND);gl.uniform4f(color,1,0,0,0.5);gl.drawArrays(gl.TRIANGLES,0,3);console.log(sample());
    "#,
    );
    assert_eq!(
        out,
        [
            "128,0,128,255 0",
            "64,128,191,128",
            "32,64,64,64",
            "255,0,0,128"
        ]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl_blending_rgb_only_destination_alpha_and_canvas_premultiplication() {
    let (mut env,mut host)=setup("<canvas id=a width=4 height=4></canvas><canvas id=b width=4 height=4></canvas><canvas id=c width=4 height=4></canvas>");
    run(&mut env, &mut host, SHADERS);
    let out = run(
        &mut env,
        &mut host,
        r#"
      for(const id of ['a','b','c']){
        const gl=document.getElementById(id).getContext('webgl',{preserveDrawingBuffer:true,alpha:id!=='a',premultipliedAlpha:id==='c'}),p=triangleProgram(gl);
        gl.clearColor(0,0,0,0);gl.clear(gl.COLOR_BUFFER_BIT);gl.enable(gl.BLEND);
        gl.blendFunc(gl.DST_ALPHA,gl.ZERO);gl.drawArrays(gl.TRIANGLES,0,3);
        const pixel=new Uint8Array(4);gl.readPixels(1,1,1,1,gl.RGBA,gl.UNSIGNED_BYTE,pixel);console.log(Array.from(pixel).join(','),gl.getError());
      }
    "#,
    );
    assert_eq!(out, ["255,0,0,255 0", "0,0,0,0 0", "0,0,0,0 0"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

const WEBGL2_SCENE: &str = r#"
function scene2(gl){
 const p=gl.createProgram();
 for(const [kind,source] of [[gl.VERTEX_SHADER,'#version 300 es\nlayout(location=0) in vec2 position;layout(location=1) in vec4 color;out vec4 v;void main(){gl_Position=vec4(position,0.0,1.0);v=color;}'],[gl.FRAGMENT_SHADER,'#version 300 es\nprecision mediump float;in vec4 v;out vec4 result;void main(){result=v;}']]){
 const s=gl.createShader(kind);gl.shaderSource(s,source);gl.compileShader(s);if(!gl.getShaderParameter(s,gl.COMPILE_STATUS))throw new Error(gl.getShaderInfoLog(s));gl.attachShader(p,s);}
 gl.linkProgram(p);if(!gl.getProgramParameter(p,gl.LINK_STATUS))throw new Error(gl.getProgramInfoLog(p));gl.useProgram(p);return p;
}
function geometry2(gl){const b=gl.createBuffer();gl.bindBuffer(gl.ARRAY_BUFFER,b);gl.bufferData(gl.ARRAY_BUFFER,new Float32Array([-1,-1,3,-1,-1,3]),gl.STATIC_DRAW);gl.vertexAttribPointer(0,2,gl.FLOAT,false,0,0);gl.enableVertexAttribArray(0);return b;}
function indices2(gl,data){const b=gl.createBuffer();gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER,b);gl.bufferData(gl.ELEMENT_ARRAY_BUFFER,data,gl.STATIC_DRAW);return b;}
function pixel2(gl){const p=new Uint8Array(4);gl.readPixels(1,1,1,1,gl.RGBA,gl.UNSIGNED_BYTE,p);return Array.from(p).join(',');}
"#;
#[test]
fn webgl2_interfaces_queries_and_context_selection_are_independent() {
    let (mut env, mut host) =
        setup("<canvas id=a width=4 height=4></canvas><canvas id=b width=4 height=4></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
 const c=document.getElementById('a'),gl=c.getContext('webgl2',{preserveDrawingBuffer:true}),one=document.getElementById('b').getContext('webgl');
 console.log(gl instanceof WebGL2RenderingContext,gl instanceof WebGLRenderingContext,Object.prototype.toString.call(gl),gl===c.getContext('webgl2'),c.getContext('webgl')===null,c.getContext('2d')===null);
 console.log(gl.getParameter(gl.VERSION).startsWith('WebGL 2.0'),gl.getParameter(gl.SHADING_LANGUAGE_VERSION).includes('3.00'),gl.getParameter(gl.VERTEX_ARRAY_BINDING)===null,gl.getParameter(gl.MAX_ELEMENT_INDEX));
 console.log(typeof one.createVertexArray,one.getParameter(0x85B5)===null,one.getError()===one.INVALID_ENUM);
 console.log(gl.createQuery() instanceof WebGLQuery,gl.getError()===gl.NO_ERROR,gl.createSampler() instanceof WebGLSampler,gl.getError()===gl.NO_ERROR);
 console.log(gl.getParameter(0x8A2F)===24&&gl.getError()===gl.NO_ERROR);
 const off=new OffscreenCanvas(2,2),other=off.getContext('webgl2');off.width=4;console.log(other instanceof WebGL2RenderingContext,other.drawingBufferWidth,off.getContext('webgl')===null);
 "#,
    );
    assert_eq!(
        out,
        [
            "true false [object WebGL2RenderingContext] true true true",
            "true true true 4294967294",
            "undefined true true",
            "true true true true",
            "true",
            "true 4 true"
        ]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}
#[test]
fn webgl2_vao_switching_captures_element_buffers_and_renders_glsl300_uint32() {
    let (mut env, mut host) = setup("<canvas id=a width=4 height=4></canvas>");
    run(&mut env, &mut host, WEBGL2_SCENE);
    let out = run(
        &mut env,
        &mut host,
        r#"
 const gl=document.getElementById('a').getContext('webgl2',{preserveDrawingBuffer:true});scene2(gl);
 const a=gl.createVertexArray();console.log(a instanceof WebGLVertexArrayObject,gl.isVertexArray(a));gl.bindVertexArray(a);const v=geometry2(gl),e=indices2(gl,new Uint32Array([0,1,2]));gl.vertexAttrib4f(1,1,0,0,1);
 const b=gl.createVertexArray();gl.bindVertexArray(b);console.log(gl.getParameter(gl.ELEMENT_ARRAY_BUFFER_BINDING)===null,gl.getParameter(gl.ARRAY_BUFFER_BINDING)===v,gl.getVertexAttrib(0,gl.VERTEX_ATTRIB_ARRAY_ENABLED));
 gl.vertexAttribPointer(0,2,gl.FLOAT,false,0,0);gl.enableVertexAttribArray(0);indices2(gl,new Uint32Array([0,0,0]));gl.vertexAttrib4f(1,0,1,0,1);
 gl.bindVertexArray(a);console.log(gl.isVertexArray(a),gl.getParameter(gl.VERTEX_ARRAY_BINDING)===a,gl.getParameter(gl.ELEMENT_ARRAY_BUFFER_BINDING)===e,gl.getVertexAttrib(0,gl.VERTEX_ATTRIB_ARRAY_BUFFER_BINDING)===v);
 gl.drawElements(gl.TRIANGLES,3,gl.UNSIGNED_INT,0);console.log(pixel2(gl),gl.getError());
 gl.clear(gl.COLOR_BUFFER_BIT);gl.bindVertexArray(b);gl.drawElements(gl.TRIANGLES,3,gl.UNSIGNED_INT,0);console.log(pixel2(gl),gl.getError());
 gl.bindVertexArray(a);gl.deleteVertexArray(a);console.log(gl.getParameter(gl.VERTEX_ARRAY_BINDING)===null,gl.isVertexArray(a));gl.bindVertexArray(a);console.log(gl.getError()===gl.INVALID_OPERATION);
 "#,
    );
    assert_eq!(
        out,
        [
            "true false",
            "true true false",
            "true true true true",
            "0,255,0,255 0",
            "0,0,0,0 0",
            "true false",
            "true"
        ]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}
#[test]
fn webgl2_deleted_buffer_lifetimes_restart_bounds_and_cross_context_brands() {
    let (mut env, mut host) =
        setup("<canvas id=a width=4 height=4></canvas><canvas id=b width=4 height=4></canvas>");
    run(&mut env, &mut host, WEBGL2_SCENE);
    let out = run(
        &mut env,
        &mut host,
        r#"
 const gl=document.getElementById('a').getContext('webgl2',{preserveDrawingBuffer:true}),other=document.getElementById('b').getContext('webgl2');scene2(gl);
 const a=gl.createVertexArray();gl.bindVertexArray(a);const v=geometry2(gl),e=indices2(gl,new Uint32Array([0,1,2,0xffffffff,0,1,2]));gl.vertexAttrib4f(1,1,0,0,1);
 gl.bindVertexArray(null);gl.deleteBuffer(v);gl.deleteBuffer(e);gl.bindVertexArray(a);gl.drawElements(gl.TRIANGLE_STRIP,7,gl.UNSIGNED_INT,0);console.log(pixel2(gl),gl.isBuffer(v),gl.getError());
 gl.clear(gl.COLOR_BUFFER_BIT);gl.drawElements(gl.TRIANGLES,3,gl.UNSIGNED_INT,2);console.log(gl.getError()===gl.INVALID_OPERATION,pixel2(gl));
 gl.drawElements(gl.TRIANGLES,8,gl.UNSIGNED_INT,0);console.log(gl.getError()===gl.INVALID_OPERATION,pixel2(gl));
 other.bindVertexArray(a);console.log(other.getError()===other.INVALID_OPERATION,other.getParameter(other.VERTEX_ARRAY_BINDING)===null);
 let bad=false;try{gl.bindVertexArray({});}catch(e){bad=e instanceof TypeError;}console.log(bad,other.isVertexArray(a));
 gl.deleteVertexArray(a);console.log(gl.getParameter(gl.VERTEX_ARRAY_BINDING)===null,gl.getError());
 "#,
    );
    assert_eq!(
        out,
        [
            "255,0,0,255 false 0",
            "true 0,0,0,0",
            "true 0,0,0,0",
            "true true",
            "true false",
            "true 0"
        ]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl2_npot_repeat_is_versioned_and_offset_overloads_validate() {
    let (mut env, mut host) =
        setup("<canvas id=a width=4 height=4></canvas><canvas id=b width=4 height=4></canvas>");
    run(&mut env, &mut host, SHADERS);
    run(&mut env, &mut host, TEXTURED_QUAD);
    let out = run(
        &mut env,
        &mut host,
        r#"
 for(const [id,type] of [['a','webgl'],['b','webgl2']]){
   const gl=document.getElementById(id).getContext(type,{preserveDrawingBuffer:true});textureQuad(gl);
   gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,3,1,0,gl.RGBA,gl.UNSIGNED_BYTE,new Uint8Array([0,255,0,255,0,255,0,255,0,255,0,255]));
   gl.drawArrays(gl.TRIANGLE_STRIP,0,4);const p=new Uint8Array(4);gl.readPixels(1,1,1,1,gl.RGBA,gl.UNSIGNED_BYTE,p);console.log(Array.from(p).join(','),gl.getError());
   if(type==='webgl2'){
     gl.bufferData(gl.ARRAY_BUFFER,new Float32Array([1,2]),gl.STATIC_DRAW,1,1);console.log(gl.getError()===gl.NO_ERROR&&gl.getBufferParameter(gl.ARRAY_BUFFER,gl.BUFFER_SIZE)===4);
     gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,p,5);console.log(gl.getError()===gl.INVALID_VALUE);
   }else{gl.drawElements(gl.TRIANGLES,0,gl.UNSIGNED_INT,0);console.log(gl.getError()===gl.INVALID_ENUM);}
 }
 "#,
    );
    assert_eq!(
        out,
        ["0,0,0,255 0", "true", "0,255,0,255 0", "true", "true"]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

const INSTANCING_SCENE: &str = r#"
function instancingScene(gl){
 const p=gl.createProgram();
 for(const [type,src] of [[gl.VERTEX_SHADER,'#version 300 es\nlayout(location=0) in vec2 position;layout(location=1) in vec2 offset;layout(location=2) in vec4 color;out vec4 v;void main(){gl_Position=vec4(position+offset,0.0,1.0);v=color;}'],[gl.FRAGMENT_SHADER,'#version 300 es\nprecision mediump float;in vec4 v;out vec4 result;void main(){result=v;}']]){const s=gl.createShader(type);gl.shaderSource(s,src);gl.compileShader(s);if(!gl.getShaderParameter(s,gl.COMPILE_STATUS))throw new Error(gl.getShaderInfoLog(s));gl.attachShader(p,s);}
 gl.linkProgram(p);if(!gl.getProgramParameter(p,gl.LINK_STATUS))throw new Error(gl.getProgramInfoLog(p));gl.useProgram(p);
 function attribute(index,size,data,divisor){const b=gl.createBuffer();gl.bindBuffer(gl.ARRAY_BUFFER,b);gl.bufferData(gl.ARRAY_BUFFER,new Float32Array(data),gl.STATIC_DRAW);gl.vertexAttribPointer(index,size,gl.FLOAT,false,0,0);gl.enableVertexAttribArray(index);gl.vertexAttribDivisor(index,divisor);return b;}
 attribute(0,2,[-.2,-.8,.2,-.8,0,.8],0);attribute(1,2,[-.5,0,.5,0],1);attribute(2,4,[1,0,0,1,0,1,0,1],1);
 return p;
}
function instancingPixel(gl,x){const p=new Uint8Array(4);gl.readPixels(x,4,1,1,gl.RGBA,gl.UNSIGNED_BYTE,p);return Array.from(p).join(',');}
"#;
#[test]
fn webgl2_instancing_renders_per_instance_attributes_and_uint32_restart() {
    let (mut env, mut host) = setup("<canvas id=a width=16 height=8></canvas>");
    run(&mut env, &mut host, INSTANCING_SCENE);
    let out = run(
        &mut env,
        &mut host,
        r#"
 const gl=document.getElementById('a').getContext('webgl2',{preserveDrawingBuffer:true});instancingScene(gl);
 gl.drawArraysInstanced(gl.TRIANGLES,0,3,2);console.log(instancingPixel(gl,4),instancingPixel(gl,12),gl.getError());
 const b=gl.createBuffer();gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER,b);gl.bufferData(gl.ELEMENT_ARRAY_BUFFER,new Uint32Array([0,1,2,0xffffffff,0,1,2]),gl.STATIC_DRAW);
 gl.clear(gl.COLOR_BUFFER_BIT);gl.drawElementsInstanced(gl.TRIANGLE_STRIP,7,gl.UNSIGNED_INT,0,2);console.log(instancingPixel(gl,4),instancingPixel(gl,12),gl.getError());
 gl.clear(gl.COLOR_BUFFER_BIT);gl.drawArrays(gl.TRIANGLES,0,3);console.log(instancingPixel(gl,4),instancingPixel(gl,12),gl.getError());
 "#,
    );
    assert_eq!(
        out,
        [
            "255,0,0,255 0,255,0,255 0",
            "255,0,0,255 0,255,0,255 0",
            "255,0,0,255 0,0,0,0 0"
        ]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}
#[test]
fn webgl2_instance_divisor_is_vao_state_and_converted_once() {
    let (mut env, mut host) =
        setup("<canvas id=a width=16 height=8></canvas><canvas id=b></canvas>");
    run(&mut env, &mut host, INSTANCING_SCENE);
    let out = run(
        &mut env,
        &mut host,
        r#"
 const gl=document.getElementById('a').getContext('webgl2',{preserveDrawingBuffer:true});instancingScene(gl);console.log(gl.getVertexAttrib(1,gl.VERTEX_ATTRIB_ARRAY_DIVISOR));
 let calls=0;gl.vertexAttribDivisor(1,{valueOf(){calls++;return 2;}});console.log(calls,gl.getVertexAttrib(1,gl.VERTEX_ATTRIB_ARRAY_DIVISOR));
 const vao=gl.createVertexArray();gl.bindVertexArray(vao);console.log(gl.getVertexAttrib(1,gl.VERTEX_ATTRIB_ARRAY_DIVISOR));gl.vertexAttribDivisor(1,7);gl.bindVertexArray(null);console.log(gl.getVertexAttrib(1,gl.VERTEX_ATTRIB_ARRAY_DIVISOR));gl.bindVertexArray(vao);console.log(gl.getVertexAttrib(1,gl.VERTEX_ATTRIB_ARRAY_DIVISOR));
 const one=document.getElementById('b').getContext('webgl');console.log(typeof one.vertexAttribDivisor,typeof one.drawArraysInstanced,one.getExtension('ANGLE_instanced_arrays')===null);one.getVertexAttrib(1,0x88fe);console.log(one.getError()===one.INVALID_ENUM);
 let bad=false;try{WebGL2RenderingContext.prototype.vertexAttribDivisor.call(one,1,1);}catch(e){bad=e instanceof TypeError;}console.log(bad);
 "#,
    );
    assert_eq!(
        out,
        [
            "1",
            "1 2",
            "0",
            "2",
            "7",
            "undefined undefined false",
            "false",
            "true"
        ]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}
#[test]
fn webgl2_instancing_ranges_negative_counts_and_zero_instances_are_atomic() {
    let (mut env, mut host) = setup("<canvas id=a width=16 height=8></canvas>");
    run(&mut env, &mut host, INSTANCING_SCENE);
    let out = run(
        &mut env,
        &mut host,
        r#"
 const gl=document.getElementById('a').getContext('webgl2',{preserveDrawingBuffer:true});instancingScene(gl);
 gl.drawArraysInstanced(gl.TRIANGLES,0,3,3);console.log(gl.getError()===gl.INVALID_OPERATION,instancingPixel(gl,4),instancingPixel(gl,12));
 gl.drawArraysInstanced(gl.TRIANGLES,0,3,0);console.log(gl.getError(),instancingPixel(gl,4));
 gl.drawArraysInstanced(gl.TRIANGLES,0,3,-1);console.log(gl.getError()===gl.INVALID_VALUE);gl.vertexAttribDivisor(16,1);console.log(gl.getError()===gl.INVALID_VALUE);
 const b=gl.createBuffer();gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER,b);gl.bufferData(gl.ELEMENT_ARRAY_BUFFER,new Uint32Array([0,1,2]),gl.STATIC_DRAW);gl.drawElementsInstanced(gl.TRIANGLES,3,gl.UNSIGNED_INT,2,2);console.log(gl.getError()===gl.INVALID_OPERATION,instancingPixel(gl,4));
 let errors=0;for(const f of [()=>gl.vertexAttribDivisor(1),()=>gl.drawArraysInstanced(4,0,3),()=>gl.drawElementsInstanced(4,3,gl.UNSIGNED_INT,0)]){try{f();}catch(e){if(e instanceof TypeError)errors++;}}console.log(errors);
 "#,
    );
    assert_eq!(
        out,
        [
            "true 0,0,0,0 0,0,0,0",
            "0 0,0,0,0",
            "true",
            "true",
            "true 0,0,0,0",
            "3"
        ]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl2_joint_framebuffer_instances_leave_default_canvas_pixels_unchanged() {
    let (mut env, mut host) = setup("<!doctype html><body></body>");
    let out = run(
        &mut env,
        &mut host,
        r#"
// Private joint regression to add after both feature branches are integrated.
// Expected logs: red FBO pixel, green FBO pixel, blue default canvas pixel, no error.
const canvas=document.createElement('canvas');canvas.width=4;canvas.height=2;
const gl=canvas.getContext('webgl2',{preserveDrawingBuffer:true,premultipliedAlpha:false});
gl.clearColor(0,0,1,1);gl.clear(gl.COLOR_BUFFER_BIT);
function compile(type,source){const s=gl.createShader(type);gl.shaderSource(s,source);gl.compileShader(s);if(!gl.getShaderParameter(s,gl.COMPILE_STATUS))throw new Error(gl.getShaderInfoLog(s));return s;}
const p=gl.createProgram();
gl.attachShader(p,compile(gl.VERTEX_SHADER,'attribute vec2 position;attribute vec2 offset;attribute vec3 color;varying vec3 tint;void main(){gl_Position=vec4(position+offset,0.0,1.0);tint=color;}'));
gl.attachShader(p,compile(gl.FRAGMENT_SHADER,'precision mediump float;varying vec3 tint;void main(){gl_FragColor=vec4(tint,1.0);}'));
gl.linkProgram(p);if(!gl.getProgramParameter(p,gl.LINK_STATUS))throw new Error(gl.getProgramInfoLog(p));gl.useProgram(p);
function attribute(name,size,data,divisor){const b=gl.createBuffer();gl.bindBuffer(gl.ARRAY_BUFFER,b);gl.bufferData(gl.ARRAY_BUFFER,new Float32Array(data),gl.STATIC_DRAW);const a=gl.getAttribLocation(p,name);gl.vertexAttribPointer(a,size,gl.FLOAT,false,0,0);gl.enableVertexAttribArray(a);gl.vertexAttribDivisor(a,divisor);}
attribute('position',2,[-.45,-1,.45,-1,0,1],0);
attribute('offset',2,[-.5,0,.5,0],1);
attribute('color',3,[1,0,0,0,1,0],1);
const t=gl.createTexture();gl.bindTexture(gl.TEXTURE_2D,t);gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,4,2,0,gl.RGBA,gl.UNSIGNED_BYTE,null);
const f=gl.createFramebuffer();gl.bindFramebuffer(gl.FRAMEBUFFER,f);gl.framebufferTexture2D(gl.FRAMEBUFFER,gl.COLOR_ATTACHMENT0,gl.TEXTURE_2D,t,0);
gl.drawArraysInstanced(gl.TRIANGLES,0,3,2);
const pixel=new Uint8Array(4);
for(const x of [0,3]){gl.readPixels(x,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,pixel);console.log(Array.from(pixel).join(','));}
const copy=document.createElement('canvas');copy.width=4;copy.height=2;const ctx=copy.getContext('2d');ctx.drawImage(canvas,0,0);console.log(Array.from(ctx.getImageData(0,0,1,1).data).join(','));
console.log(gl.getError());

"#,
    );
    assert_eq!(out, ["255,0,0,255", "0,255,0,255", "0,0,255,255", "0"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl2_blit_copies_real_pixels_and_keeps_default_canvas_separate() {
    let (mut env,mut host)=setup("<canvas id=a width=3 height=3></canvas><canvas id=b width=3 height=3></canvas>");
    let out=run(&mut env,&mut host,r#"
const canvas=document.getElementById('a'),gl=canvas.getContext('webgl2',{preserveDrawingBuffer:true,premultipliedAlpha:false});
gl.clearColor(0,0,1,1);gl.clear(gl.COLOR_BUFFER_BIT);
function target(w,h,data){const t=gl.createTexture();gl.bindTexture(gl.TEXTURE_2D,t);gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,w,h,0,gl.RGBA,gl.UNSIGNED_BYTE,data);const f=gl.createFramebuffer();gl.bindFramebuffer(gl.FRAMEBUFFER,f);gl.framebufferTexture2D(gl.FRAMEBUFFER,gl.COLOR_ATTACHMENT0,gl.TEXTURE_2D,t,0);return f;}
const src=target(2,2,new Uint8Array([255,0,0,255,0,255,0,255,0,0,255,255,255,255,255,255])),dst=target(3,3,null);
gl.bindFramebuffer(gl.READ_FRAMEBUFFER,src);gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER,dst);
gl.blitFramebuffer(0,0,2,2,0,0,3,3,gl.COLOR_BUFFER_BIT,gl.LINEAR);
console.log(gl.getParameter(gl.READ_FRAMEBUFFER_BINDING)===src,gl.getParameter(gl.DRAW_FRAMEBUFFER_BINDING)===dst);
function read(f,x,y){gl.bindFramebuffer(gl.READ_FRAMEBUFFER,f);const p=new Uint8Array(4);gl.readPixels(x,y,1,1,gl.RGBA,gl.UNSIGNED_BYTE,p);return Array.from(p).join(',');}
console.log(read(dst,1,1),read(null,1,1));
const copy=document.getElementById('b').getContext('2d');copy.drawImage(canvas,0,0);console.log(Array.from(copy.getImageData(1,1,1,1).data).join(','));
gl.bindFramebuffer(gl.READ_FRAMEBUFFER,dst);gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER,null);gl.viewport(10,10,0,0);gl.colorMask(false,false,false,false);
gl.blitFramebuffer(0,0,3,3,0,0,3,3,gl.COLOR_BUFFER_BIT,gl.NEAREST);console.log(read(null,1,1),gl.getError());
copy.drawImage(canvas,0,0);console.log(Array.from(copy.getImageData(1,1,1,1).data).join(','));
"#);
    assert_eq!(out,["true true","128,128,128,255 0,0,255,255","0,0,255,255","128,128,128,255 0","128,128,128,255"]);
    assert!(env.errors().is_empty(),"{:?}",env.errors());
}

#[test]
fn webgl2_blit_validates_before_writes_and_rejects_image_aliases() {
    let (mut env,mut host)=setup("<canvas id=a width=2 height=2></canvas><canvas id=b></canvas>");
    let out=run(&mut env,&mut host,r#"
const gl=document.getElementById('a').getContext('webgl2',{preserveDrawingBuffer:true}),old=document.getElementById('b').getContext('webgl');
console.log(typeof old.blitFramebuffer);let thrown=0;try{gl.blitFramebuffer();}catch(e){thrown+=e instanceof TypeError;}try{WebGL2RenderingContext.prototype.blitFramebuffer.call(old,0,0,1,1,0,0,1,1,0,gl.NEAREST);}catch(e){thrown+=e instanceof TypeError;}console.log(thrown);
gl.clearColor(0,0,1,1);gl.clear(gl.COLOR_BUFFER_BIT);
const t=gl.createTexture();gl.bindTexture(gl.TEXTURE_2D,t);gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,2,2,0,gl.RGBA,gl.UNSIGNED_BYTE,new Uint8Array([255,0,0,255,255,0,0,255,255,0,0,255,255,0,0,255]));
const f=gl.createFramebuffer();gl.bindFramebuffer(gl.FRAMEBUFFER,f);gl.framebufferTexture2D(gl.FRAMEBUFFER,gl.COLOR_ATTACHMENT0,gl.TEXTURE_2D,t,0);
const rb=gl.createRenderbuffer();gl.bindRenderbuffer(gl.RENDERBUFFER,rb);gl.renderbufferStorage(gl.RENDERBUFFER,gl.DEPTH_COMPONENT16,2,2);gl.framebufferRenderbuffer(gl.FRAMEBUFFER,gl.DEPTH_ATTACHMENT,gl.RENDERBUFFER,rb);
gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER,null);gl.blitFramebuffer(0,0,2,2,0,0,2,2,gl.COLOR_BUFFER_BIT|gl.DEPTH_BUFFER_BIT,gl.NEAREST);console.log(gl.getError()===gl.INVALID_OPERATION);
for(const args of [[-2147483648,0,0,2,0,0,2,2,gl.COLOR_BUFFER_BIT,gl.NEAREST],[0,0,2,2,0,0,2,2,gl.COLOR_BUFFER_BIT,123],[0,0,2,2,0,0,2,2,1,gl.NEAREST]]){gl.blitFramebuffer(...args);console.log(gl.getError());}
const p=new Uint8Array(4);gl.bindFramebuffer(gl.READ_FRAMEBUFFER,null);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,p);console.log(Array.from(p).join(','));
const alias=gl.createFramebuffer();gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER,alias);gl.framebufferTexture2D(gl.DRAW_FRAMEBUFFER,gl.COLOR_ATTACHMENT0,gl.TEXTURE_2D,t,0);gl.bindFramebuffer(gl.READ_FRAMEBUFFER,f);
gl.blitFramebuffer(0,0,1,1,1,1,2,2,gl.COLOR_BUFFER_BIT,gl.NEAREST);console.log(gl.getError()===gl.INVALID_OPERATION);
gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER,null);gl.enable(gl.SCISSOR_TEST);gl.scissor(1,0,1,1);gl.blitFramebuffer(0,0,2,2,2,2,0,0,gl.COLOR_BUFFER_BIT,gl.NEAREST);
gl.bindFramebuffer(gl.READ_FRAMEBUFFER,null);gl.readPixels(1,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,p);console.log(Array.from(p).join(','),gl.getError());
"#);
    assert_eq!(out,["undefined","2","true","1281","1280","1281","0,0,255,255","true","255,0,0,255 0"]);
    assert!(env.errors().is_empty(),"{:?}",env.errors());
}

#[test]
fn webgl2_buffer_selection_controls_reads_clears_and_blits() {
    let (mut env, mut host) = setup("<canvas id=a width=1 height=1></canvas>");
    let out = run(&mut env, &mut host, r#"
const gl=document.getElementById('a').getContext('webgl2',{preserveDrawingBuffer:true});
console.log(gl.getParameter(gl.READ_BUFFER)===gl.BACK,gl.getParameter(gl.DRAW_BUFFER0)===gl.BACK,gl.getParameter(gl.MAX_DRAW_BUFFERS),gl.getParameter(gl.MAX_COLOR_ATTACHMENTS));
gl.clearColor(0,0,1,1);gl.clear(gl.COLOR_BUFFER_BIT);gl.drawBuffers([gl.NONE]);gl.clearColor(1,0,0,1);gl.clear(gl.COLOR_BUFFER_BIT);
const p=new Uint8Array(4);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,p);console.log(Array.from(p).join(','));
const t=gl.createTexture();gl.bindTexture(gl.TEXTURE_2D,t);gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,1,1,0,gl.RGBA,gl.UNSIGNED_BYTE,new Uint8Array([255,0,0,255]));
const f=gl.createFramebuffer();gl.bindFramebuffer(gl.FRAMEBUFFER,f);gl.framebufferTexture2D(gl.FRAMEBUFFER,gl.COLOR_ATTACHMENT0,gl.TEXTURE_2D,t,0);
gl.readBuffer(gl.NONE);p.fill(7);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,p);console.log(gl.getError()===gl.INVALID_OPERATION,Array.from(p).join(','));
console.log(gl.getParameter(gl.IMPLEMENTATION_COLOR_READ_FORMAT)===null,gl.getError()===gl.INVALID_OPERATION);
gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER,null);gl.blitFramebuffer(0,0,1,1,0,0,1,1,gl.COLOR_BUFFER_BIT,gl.NEAREST);console.log(gl.getError());
gl.drawBuffers([gl.BACK]);gl.blitFramebuffer(0,0,1,1,0,0,1,1,gl.COLOR_BUFFER_BIT,gl.NEAREST);console.log(gl.getError()===gl.INVALID_OPERATION);
gl.readBuffer(gl.COLOR_ATTACHMENT0);gl.blitFramebuffer(0,0,1,1,0,0,1,1,gl.COLOR_BUFFER_BIT,gl.NEAREST);gl.bindFramebuffer(gl.READ_FRAMEBUFFER,null);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,p);console.log(Array.from(p).join(','),gl.getError());
gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER,f);gl.drawBuffers([]);gl.clearColor(0,1,0,1);gl.clear(gl.COLOR_BUFFER_BIT);gl.bindFramebuffer(gl.READ_FRAMEBUFFER,f);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,p);console.log(Array.from(p).join(','),gl.getParameter(gl.DRAW_BUFFER0)===gl.NONE);
gl.drawBuffers([gl.COLOR_ATTACHMENT0]);gl.clear(gl.COLOR_BUFFER_BIT);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,p);console.log(Array.from(p).join(','),gl.getError());
"#);
    assert_eq!(out, ["true true 4 4", "0,0,255,255", "true 7,7,7,7", "true true", "0", "true", "255,0,0,255 0", "255,0,0,255 true", "0,255,0,255 0"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl2_buffer_selection_validates_sequences_and_allows_conversion_reentry() {
    let (mut env, mut host) = setup("<canvas id=a></canvas><canvas id=b></canvas>");
    let out = run(&mut env, &mut host, r#"
const gl=document.getElementById('a').getContext('webgl2'),old=document.getElementById('b').getContext('webgl');
console.log(typeof old.readBuffer,typeof old.drawBuffers);
let thrown=0;for(const value of [null,{},'none']){try{gl.drawBuffers(value);}catch(e){thrown+=e instanceof TypeError;}}console.log(thrown);
gl.drawBuffers([]);console.log(gl.getError()===gl.INVALID_OPERATION);gl.drawBuffers([gl.BACK,gl.BACK]);console.log(gl.getError()===gl.INVALID_OPERATION);
gl.drawBuffers([123]);console.log(gl.getError()===gl.INVALID_ENUM,gl.getParameter(gl.DRAW_BUFFER0)===gl.BACK);
const a=gl.createFramebuffer(),b=gl.createFramebuffer();gl.bindFramebuffer(gl.FRAMEBUFFER,a);
gl.drawBuffers([{valueOf(){gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER,b);return gl.NONE;}}]);
console.log(gl.getParameter(gl.DRAW_FRAMEBUFFER_BINDING)===b,gl.getParameter(gl.DRAW_BUFFER0)===gl.NONE);
gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER,a);console.log(gl.getParameter(gl.DRAW_BUFFER0)===gl.COLOR_ATTACHMENT0);
gl.readBuffer({valueOf(){gl.bindFramebuffer(gl.READ_FRAMEBUFFER,b);return gl.NONE;}});
console.log(gl.getParameter(gl.READ_FRAMEBUFFER_BINDING)===b,gl.getParameter(gl.READ_BUFFER)===gl.NONE);
gl.bindFramebuffer(gl.READ_FRAMEBUFFER,a);console.log(gl.getParameter(gl.READ_BUFFER)===gl.COLOR_ATTACHMENT0);
gl.readBuffer(gl.COLOR_ATTACHMENT0+4);console.log(gl.getError()===gl.INVALID_OPERATION,gl.getParameter(gl.READ_BUFFER)===gl.COLOR_ATTACHMENT0);
gl.drawBuffers(new Uint32Array([gl.NONE]));console.log(gl.getParameter(gl.DRAW_BUFFER0)===gl.NONE,gl.getError());
"#);
    assert_eq!(out, ["undefined undefined", "3", "true", "true", "true true", "true true", "true", "true true", "true", "true true", "true 0"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl2_pixel_buffers_offsets_and_integer_dom_uploads() {
    let (mut env, mut host) = setup("<canvas id=a width=2 height=2></canvas><canvas id=c width=1 height=2></canvas>");
    let out = run(&mut env, &mut host, r#"
const gl=document.getElementById('a').getContext('webgl2',{preserveDrawingBuffer:true});
const c=document.getElementById('c').getContext('2d');c.fillStyle='#f00';c.fillRect(0,0,1,1);c.fillStyle='#0f0';c.fillRect(0,1,1,1);
const t=gl.createTexture();gl.bindTexture(gl.TEXTURE_2D,t);
gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA8UI,gl.RGBA_INTEGER,gl.UNSIGNED_BYTE,c.canvas);console.log(gl.getError());
gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL,true);gl.pixelStorei(gl.UNPACK_SKIP_ROWS,1);
gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,1,1,0,gl.RGBA,gl.UNSIGNED_BYTE,c.canvas);gl.pixelStorei(gl.UNPACK_SKIP_ROWS,0);gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL,false);
const f=gl.createFramebuffer();gl.bindFramebuffer(gl.FRAMEBUFFER,f);gl.framebufferTexture2D(gl.FRAMEBUFFER,gl.COLOR_ATTACHMENT0,gl.TEXTURE_2D,t,0);
const p=new Uint8Array(8);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,p,4);console.log(Array.from(p).join(','));
const pbo=gl.createBuffer();gl.bindBuffer(gl.PIXEL_PACK_BUFFER,pbo);gl.bufferData(gl.PIXEL_PACK_BUFFER,8,gl.STREAM_READ);
gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,4);const q=new Uint8Array(8);gl.getBufferSubData(gl.PIXEL_PACK_BUFFER,0,q);console.log(Array.from(q).join(','),gl.getError());
gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,p);console.log(gl.getError()===gl.INVALID_OPERATION);gl.bindBuffer(gl.PIXEL_PACK_BUFFER,null);
const ubo=gl.createBuffer();gl.bindBuffer(gl.PIXEL_UNPACK_BUFFER,ubo);gl.bufferData(gl.PIXEL_UNPACK_BUFFER,new Uint8Array([9,9,9,9,0,0,255,255]),gl.STATIC_DRAW,4);
gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,1,1,0,gl.RGBA,gl.UNSIGNED_BYTE,0);console.log(gl.getError());
gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,1,1,0,gl.RGBA,gl.UNSIGNED_BYTE,new Uint8Array(4));console.log(gl.getError()===gl.INVALID_OPERATION);
gl.bindBuffer(gl.PIXEL_UNPACK_BUFFER,null);gl.readPixels(0,0,1,1,gl.RGBA,gl.UNSIGNED_BYTE,p);console.log(Array.from(p.subarray(0,4)).join(','));
gl.pixelStorei(gl.UNPACK_ROW_LENGTH,1);gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,2,1,0,gl.RGBA,gl.UNSIGNED_BYTE,new Uint8Array(8));console.log(gl.getError()===gl.INVALID_OPERATION);
"#);
    assert_eq!(out, ["0", "0,0,0,0,255,0,0,255", "0,0,0,0,255,0,0,255 0", "true", "0", "true", "0,0,255,255", "true"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl_vertex_arrays_of_the_extension_keep_pointers_and_elements() {
    let (mut env, mut host) = setup("<canvas id=a width=2 height=2></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
      const gl = document.getElementById('a').getContext('webgl', {preserveDrawingBuffer:true}), ext = gl.getExtension('OES_vertex_array_object');
      const p = gl.createProgram();
      for (const [kind, src] of [[gl.VERTEX_SHADER, 'attribute vec2 p;void main(){gl_Position=vec4(p,0.0,1.0);}'], [gl.FRAGMENT_SHADER, 'precision mediump float;void main(){gl_FragColor=vec4(0.0,1.0,0.0,1.0);}']]) { const s = gl.createShader(kind); gl.shaderSource(s, src); gl.compileShader(s); gl.attachShader(p, s); }
      gl.linkProgram(p); gl.useProgram(p);
      const vao = ext.createVertexArrayOES(); console.log(vao !== null, ext.isVertexArrayOES(vao));
      ext.bindVertexArrayOES(vao); console.log(gl.getError(), ext.isVertexArrayOES(vao), gl.getParameter(ext.VERTEX_ARRAY_BINDING_OES) === vao);
      const elements = gl.createBuffer();
      gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer()); gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1,-1,3,-1,-1,3]), gl.STATIC_DRAW);
      gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, elements); gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, new Uint16Array([0,1,2]), gl.STATIC_DRAW);
      gl.enableVertexAttribArray(0); gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
      ext.bindVertexArrayOES(null); console.log(gl.getParameter(gl.ELEMENT_ARRAY_BUFFER_BINDING), gl.getVertexAttrib(0, gl.VERTEX_ATTRIB_ARRAY_ENABLED), gl.getError());
      ext.bindVertexArrayOES(vao); console.log(gl.getParameter(gl.ELEMENT_ARRAY_BUFFER_BINDING) === elements);
      gl.drawElements(gl.TRIANGLES, 3, gl.UNSIGNED_SHORT, 0);
      const px = new Uint8Array(4); gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px); console.log(Array.from(px).join(), gl.getError());
      ext.deleteVertexArrayOES(vao); console.log(ext.isVertexArrayOES(vao), gl.getParameter(ext.VERTEX_ARRAY_BINDING_OES), gl.getError());
    "#,
    );
    assert_eq!(out, ["true false", "0 true true", "null false 0", "true", "0,255,0,255 0", "false null 0"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// What is offered works: every call, constant and directive of each WebGL 1 extension.
#[test]
fn every_webgl_extension_offered_works() {
    let (mut env, mut host) = setup("<canvas id=a width=4 height=4></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
      const gl = document.getElementById('a').getContext('webgl', {preserveDrawingBuffer:true}), ext = {};
      const check = (name, ok = true) => { const e = gl.getError(); if (e || !ok) console.log('BAD', name, e); };
      for (const n of gl.getSupportedExtensions()) { ext[n] = gl.getExtension(n); check(n, !!ext[n]); }
      const program = (head, body, vs = 'attribute vec2 p;attribute float o;void main(){gl_Position=vec4(p+o,0.0,1.0);gl_PointSize=2.0;}') => {
        const p = gl.createProgram();
        for (const [kind, src] of [[gl.VERTEX_SHADER, vs], [gl.FRAGMENT_SHADER, head + 'precision highp float;uniform sampler2D t;void main(){' + body + '}']]) { const s = gl.createShader(kind); gl.shaderSource(s, src); gl.compileShader(s); if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) console.log('BAD', head, gl.getShaderInfoLog(s)); gl.attachShader(p, s); }
        gl.bindAttribLocation(p, 0, 'p'); gl.bindAttribLocation(p, 1, 'o'); gl.linkProgram(p); gl.useProgram(p); return p;
      };
      const texture = (type, linear) => { const t = gl.createTexture(); gl.bindTexture(gl.TEXTURE_2D, t); for (const p of [gl.TEXTURE_MIN_FILTER, gl.TEXTURE_MAG_FILTER]) gl.texParameteri(gl.TEXTURE_2D, p, linear ? gl.LINEAR : gl.NEAREST); gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 4, 4, 0, gl.RGBA, type, null); return t; };
      gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer()); gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1,-1,3,-1,-1,3]), gl.STATIC_DRAW);
      gl.enableVertexAttribArray(0); gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
      const indices = gl.createBuffer(); gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, indices); gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, new Uint32Array([0,1,2]), gl.STATIC_DRAW);
      const half = ext.OES_texture_half_float.HALF_FLOAT_OES;
      // Shader extensions.
      for (const [head, body] of [['#extension GL_OES_standard_derivatives : require\n', 'gl_FragColor=vec4(dFdx(gl_FragCoord.x))+fwidth(gl_FragCoord.y);'], ['#extension GL_EXT_shader_texture_lod : require\n', 'gl_FragColor=texture2DLodEXT(t,vec2(0.5),0.0)+texture2DGradEXT(t,vec2(0.5),vec2(0.1),vec2(0.1));'], ['#extension GL_EXT_frag_depth : require\n', 'gl_FragColor=vec4(1.0);gl_FragDepthEXT=0.5;'], ['#extension GL_EXT_draw_buffers : require\n', 'gl_FragData[0]=vec4(1.0);gl_FragData[1]=vec4(1.0);']]) { program(head, body); gl.drawArrays(gl.TRIANGLES, 0, 3); check(head); }
      gl.hint(ext.OES_standard_derivatives.FRAGMENT_SHADER_DERIVATIVE_HINT_OES, gl.NICEST); check('hint');
      program('', 'gl_FragColor=texture2D(t,vec2(0.5));');
      gl.drawElements(gl.TRIANGLES, 3, gl.UNSIGNED_INT, 0); check('uint');
      gl.blendEquation(ext.EXT_blend_minmax.MIN_EXT); gl.blendEquationSeparate(ext.EXT_blend_minmax.MAX_EXT, gl.FUNC_ADD); check('minmax'); gl.blendEquation(gl.FUNC_ADD);
      texture(gl.UNSIGNED_BYTE); gl.texParameterf(gl.TEXTURE_2D, ext.EXT_texture_filter_anisotropic.TEXTURE_MAX_ANISOTROPY_EXT, 4); check('anisotropy', gl.getParameter(ext.EXT_texture_filter_anisotropic.MAX_TEXTURE_MAX_ANISOTROPY_EXT) > 1 && gl.getTexParameter(gl.TEXTURE_2D, 0x84FE) === 4);
      check('renderer', !!gl.getParameter(ext.WEBGL_debug_renderer_info.UNMASKED_RENDERER_WEBGL));
      const vaos = ext.OES_vertex_array_object, vao = vaos.createVertexArrayOES(); vaos.bindVertexArrayOES(vao); check('vao', !!vao && vaos.isVertexArrayOES(vao)); vaos.bindVertexArrayOES(null); vaos.deleteVertexArrayOES(vao); check('no vao');
      const inst = ext.ANGLE_instanced_arrays; inst.vertexAttribDivisorANGLE(1, 1); check('divisor', gl.getVertexAttrib(1, inst.VERTEX_ATTRIB_ARRAY_DIVISOR_ANGLE) === 1);
      inst.drawArraysInstancedANGLE(gl.TRIANGLES, 0, 3, 2); check('arrays instanced'); inst.drawElementsInstancedANGLE(gl.TRIANGLES, 3, gl.UNSIGNED_INT, 0, 2); check('elements instanced');
      // Float images: whole and in part, filtered, drawn into, blended, read.
      const draws = ext.WEBGL_draw_buffers;
      for (const [type, data, sized] of [[gl.FLOAT, new Float32Array(4), ext.WEBGL_color_buffer_float.RGBA32F_EXT], [half, new Uint16Array(4), ext.EXT_color_buffer_half_float.RGBA16F_EXT]]) {
        const source = texture(type, true); gl.texSubImage2D(gl.TEXTURE_2D, 0, 1, 1, 1, 1, gl.RGBA, type, data); check('part ' + type);
        gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, gl.RGBA, type, new ImageData(1, 1)); check('part of a picture ' + type);
        const a = texture(type), b = texture(type); gl.bindFramebuffer(gl.FRAMEBUFFER, gl.createFramebuffer());
        gl.framebufferTexture2D(gl.FRAMEBUFFER, draws.COLOR_ATTACHMENT0_WEBGL, gl.TEXTURE_2D, a, 0); gl.framebufferTexture2D(gl.FRAMEBUFFER, draws.COLOR_ATTACHMENT1_WEBGL, gl.TEXTURE_2D, b, 0);
        draws.drawBuffersWEBGL([draws.COLOR_ATTACHMENT0_WEBGL, draws.COLOR_ATTACHMENT1_WEBGL]); check('draw buffers', gl.checkFramebufferStatus(gl.FRAMEBUFFER) === gl.FRAMEBUFFER_COMPLETE);
        gl.bindTexture(gl.TEXTURE_2D, source); gl.enable(gl.BLEND); gl.drawArrays(gl.TRIANGLES, 0, 3); gl.disable(gl.BLEND); check('blend ' + type);
        gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.FLOAT, new Float32Array(4)); check('read ' + type);
        const r = gl.createRenderbuffer(); gl.bindRenderbuffer(gl.RENDERBUFFER, r); gl.renderbufferStorage(gl.RENDERBUFFER, sized, 4, 4); gl.framebufferRenderbuffer(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.RENDERBUFFER, r); check('renderbuffer ' + type, gl.checkFramebufferStatus(gl.FRAMEBUFFER) === gl.FRAMEBUFFER_COMPLETE);
        gl.bindFramebuffer(gl.FRAMEBUFFER, null);
      }
      gl.bindTexture(gl.TEXTURE_2D, gl.createTexture()); gl.texImage2D(gl.TEXTURE_2D, 0, gl.DEPTH_STENCIL, 4, 4, 0, gl.DEPTH_STENCIL, ext.WEBGL_depth_texture.UNSIGNED_INT_24_8_WEBGL, null); check('depth');
      console.log(Object.keys(ext).sort().join());
    "#,
    );
    let offered = "ANGLE_instanced_arrays,EXT_blend_minmax,EXT_color_buffer_half_float,EXT_float_blend,EXT_frag_depth,EXT_shader_texture_lod,EXT_texture_filter_anisotropic,OES_element_index_uint,OES_standard_derivatives,OES_texture_float,OES_texture_float_linear,OES_texture_half_float,OES_texture_half_float_linear,OES_vertex_array_object,WEBGL_color_buffer_float,WEBGL_debug_renderer_info,WEBGL_depth_texture,WEBGL_draw_buffers";
    assert_eq!(out, [offered]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl_depth_textures_and_float_targets_come_with_their_extensions() {
    let (mut env, mut host) = setup("<canvas id=a width=2 height=2></canvas><canvas id=b width=2 height=2></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
      const gl = document.getElementById('a').getContext('webgl', {preserveDrawingBuffer:true});
      const names = ['WEBGL_depth_texture', 'WEBGL_color_buffer_float'];
      const depthImage = () => gl.texImage2D(gl.TEXTURE_2D, 0, gl.DEPTH_COMPONENT, 2, 2, 0, gl.DEPTH_COMPONENT, gl.UNSIGNED_INT, null);
      const texture = () => { const t = gl.createTexture(); gl.bindTexture(gl.TEXTURE_2D, t); for (const p of [gl.TEXTURE_MIN_FILTER, gl.TEXTURE_MAG_FILTER]) gl.texParameteri(gl.TEXTURE_2D, p, gl.NEAREST); return t; };
      const depth = texture(); depthImage();
      console.log(names.map((n) => gl.getSupportedExtensions().includes(n)).join(), gl.getError() !== 0);
      const ext = gl.getExtension('webgl_depth_texture'); depthImage();
      console.log(ext === gl.getExtension('WEBGL_depth_texture'), String(ext), ext.UNSIGNED_INT_24_8_WEBGL, gl.getError());
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.DEPTH_COMPONENT, 2, 2, 0, gl.DEPTH_COMPONENT, gl.UNSIGNED_INT, new Uint32Array(4));
      console.log(gl.getError() === gl.INVALID_OPERATION);
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, 1, 1, gl.DEPTH_COMPONENT, gl.UNSIGNED_INT, new Uint32Array(1));
      console.log(gl.getError() === gl.INVALID_OPERATION);
      gl.getExtension('OES_texture_float');
      const color = texture(); gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 2, 2, 0, gl.RGBA, gl.FLOAT, null);
      gl.bindFramebuffer(gl.FRAMEBUFFER, gl.createFramebuffer());
      gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, color, 0);
      gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.DEPTH_ATTACHMENT, gl.TEXTURE_2D, depth, 0);
      console.log(gl.checkFramebufferStatus(gl.FRAMEBUFFER) === gl.FRAMEBUFFER_COMPLETE, gl.getParameter(gl.DEPTH_BITS) >= 16, gl.getParameter(gl.STENCIL_BITS));
      gl.clearColor(-2, 0.5, 40, 1); gl.clearDepth(0.25); gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
      const pixel = new Float32Array(4); gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.FLOAT, pixel);
      console.log(Array.from(pixel).join(), gl.getParameter(gl.IMPLEMENTATION_COLOR_READ_TYPE) === gl.FLOAT, gl.getError());
      gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(4)); console.log(gl.getError() === gl.INVALID_OPERATION);
      const f = gl.getExtension('WEBGL_color_buffer_float');
      console.log(gl.getFramebufferAttachmentParameter(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, f.FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT) === gl.FLOAT, f.RGBA32F_EXT, f.UNSIGNED_NORMALIZED_EXT);
      gl.bindFramebuffer(gl.FRAMEBUFFER, null);
      const p = gl.createProgram();
      for (const [kind, src] of [[gl.VERTEX_SHADER, 'attribute vec2 p;void main(){gl_Position=vec4(p,0.0,1.0);}'], [gl.FRAGMENT_SHADER, 'precision highp float;uniform sampler2D c,d;void main(){gl_FragColor=vec4(texture2D(c,vec2(0.5)).z/80.0,texture2D(d,vec2(0.5)).r,0.0,1.0);}']]) { const s = gl.createShader(kind); gl.shaderSource(s, src); gl.compileShader(s); gl.attachShader(p, s); }
      gl.linkProgram(p); gl.useProgram(p); gl.uniform1i(gl.getUniformLocation(p, 'd'), 1);
      gl.activeTexture(gl.TEXTURE1); gl.bindTexture(gl.TEXTURE_2D, depth);
      gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer()); gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1,-1,3,-1,-1,3]), gl.STATIC_DRAW);
      gl.enableVertexAttribArray(0); gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0); gl.drawArrays(gl.TRIANGLES, 0, 3);
      const shown = new Uint8Array(4); gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, shown); console.log(Array.from(shown).join(), gl.getError());
      const gl2 = document.getElementById('b').getContext('webgl2');
      console.log(names.map((n) => gl2.getExtension(n)).join());
    "#,
    );
    assert_eq!(
        out,
        [
            "true,true true",
            "true [object WEBGL_depth_texture] 34042 0",
            "true",
            "true",
            "true true 0",
            "-2,0.5,40,1 true 0",
            "true",
            "true 34836 35863",
            "128,64,0,255 0",
            ","
        ]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl_draw_buffers_extension_exposes_constants_parameters_and_multiple_render_targets() {
    let (mut env, mut host) = setup("<canvas id=a width=2 height=2></canvas><canvas id=b width=2 height=2></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
      const gl = document.getElementById('a').getContext('webgl', {preserveDrawingBuffer:true});
      const compile = (kind, src) => { const s = gl.createShader(kind); gl.shaderSource(s, src); gl.compileShader(s); return gl.getShaderParameter(s, gl.COMPILE_STATUS); };
      const mrt = '#extension GL_EXT_draw_buffers : require\nprecision mediump float;void main(){gl_FragData[0]=vec4(1.0,0.0,0.0,1.0);gl_FragData[1]=vec4(0.0,1.0,0.0,1.0);}';
      console.log(gl.getSupportedExtensions().includes('WEBGL_draw_buffers'), gl.getParameter(0x8824), gl.getError() === gl.INVALID_ENUM, compile(gl.FRAGMENT_SHADER, mrt));
      const ext = gl.getExtension('WEBGL_draw_buffers');
      console.log(ext === gl.getExtension('webgl_draw_buffers'), ext.COLOR_ATTACHMENT0_WEBGL, ext.COLOR_ATTACHMENT15_WEBGL, ext.DRAW_BUFFER0_WEBGL, ext.DRAW_BUFFER15_WEBGL, ext.MAX_COLOR_ATTACHMENTS_WEBGL, ext.MAX_DRAW_BUFFERS_WEBGL);
      console.log(gl.getParameter(ext.MAX_DRAW_BUFFERS_WEBGL), gl.getParameter(ext.MAX_COLOR_ATTACHMENTS_WEBGL), gl.getParameter(ext.DRAW_BUFFER0_WEBGL), gl.getParameter(ext.DRAW_BUFFER1_WEBGL), gl.getError());
      console.log(compile(gl.FRAGMENT_SHADER, mrt), compile(gl.FRAGMENT_SHADER, 'precision mediump float;void main(){gl_FragData[1]=vec4(1.0);}'));
      const vs = gl.createShader(gl.VERTEX_SHADER); gl.shaderSource(vs, 'attribute vec2 p;void main(){gl_Position=vec4(p,0.0,1.0);}'); gl.compileShader(vs);
      const fs = gl.createShader(gl.FRAGMENT_SHADER); gl.shaderSource(fs, mrt); gl.compileShader(fs);
      const prog = gl.createProgram(); gl.attachShader(prog, vs); gl.attachShader(prog, fs); gl.linkProgram(prog); gl.useProgram(prog);
      const buf = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, buf); gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1,-1,3,-1,-1,3]), gl.STATIC_DRAW);
      const loc = gl.getAttribLocation(prog, 'p'); gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0); gl.enableVertexAttribArray(loc);
      const fbo = gl.createFramebuffer(); gl.bindFramebuffer(gl.FRAMEBUFFER, fbo);
      const tex = [0, 1].map((i) => { const t = gl.createTexture(); gl.bindTexture(gl.TEXTURE_2D, t); gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 2, 2, 0, gl.RGBA, gl.UNSIGNED_BYTE, null); gl.framebufferTexture2D(gl.FRAMEBUFFER, ext.COLOR_ATTACHMENT0_WEBGL + i, gl.TEXTURE_2D, t, 0); return t; });
      console.log(gl.getError());
      ext.drawBuffersWEBGL([ext.COLOR_ATTACHMENT1_WEBGL]); console.log(gl.getError() === gl.INVALID_OPERATION);
      ext.drawBuffersWEBGL([ext.COLOR_ATTACHMENT0_WEBGL, ext.COLOR_ATTACHMENT1_WEBGL]);
      console.log(gl.getError(), gl.getParameter(ext.DRAW_BUFFER0_WEBGL) === ext.COLOR_ATTACHMENT0_WEBGL, gl.getParameter(ext.DRAW_BUFFER1_WEBGL) === ext.COLOR_ATTACHMENT1_WEBGL, gl.getParameter(ext.DRAW_BUFFER2_WEBGL), gl.getError() === 0 || gl.getError());
      gl.drawArrays(gl.TRIANGLES, 0, 3);
      const read = (t) => { const r = gl.createFramebuffer(); gl.bindFramebuffer(gl.FRAMEBUFFER, r); gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, t, 0); const b = new Uint8Array(4); gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, b); return Array.from(b).join(','); };
      console.log(read(tex[0]), read(tex[1]));
      gl.bindFramebuffer(gl.FRAMEBUFFER, null); ext.drawBuffersWEBGL([ext.COLOR_ATTACHMENT0_WEBGL]); console.log(gl.getError() === gl.INVALID_OPERATION); ext.drawBuffersWEBGL([gl.BACK]); console.log(gl.getError());
      const gl2 = document.getElementById('b').getContext('webgl2');
      console.log(gl2.getSupportedExtensions().includes('WEBGL_draw_buffers'), gl2.getExtension('WEBGL_draw_buffers'));
    "#,
    );
    assert_eq!(
        out,
        [
            "true null true false",
            "true 36064 36079 34853 34868 36063 34852",
            "4 4 1029 0 0",
            "true false",
            "0",
            "true",
            "0 true true 0 true",
            "255,0,0,255 0,255,0,255",
            "true",
            "0",
            "false null",
        ]
    );
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl_shader_limits_match_get_parameter() {
    let (mut env, mut host) = setup("<canvas id=a width=1 height=1></canvas><canvas id=b width=1 height=1></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
      for (const [id, version] of [['a', 1], ['b', 2]]) {
        const gl = document.getElementById(id).getContext(version === 2 ? 'webgl2' : 'webgl', {preserveDrawingBuffer:true});
        const pairs = [['gl_MaxVertexAttribs', gl.getParameter(gl.MAX_VERTEX_ATTRIBS)], ['gl_MaxVertexUniformVectors', gl.getParameter(gl.MAX_VERTEX_UNIFORM_VECTORS)], ['gl_MaxFragmentUniformVectors', gl.getParameter(gl.MAX_FRAGMENT_UNIFORM_VECTORS)],
          ['gl_MaxTextureImageUnits', gl.getParameter(gl.MAX_TEXTURE_IMAGE_UNITS)], ['gl_MaxVertexTextureImageUnits', gl.getParameter(gl.MAX_VERTEX_TEXTURE_IMAGE_UNITS)], ['gl_MaxCombinedTextureImageUnits', gl.getParameter(gl.MAX_COMBINED_TEXTURE_IMAGE_UNITS)]];
        if (version === 2) pairs.push(['gl_MaxDrawBuffers', gl.getParameter(gl.MAX_DRAW_BUFFERS)], ['gl_MaxVaryingVectors', gl.getParameter(gl.MAX_VARYING_VECTORS)], ['gl_MaxFragmentInputVectors', gl.getParameter(gl.MAX_VARYING_VECTORS)], ['gl_MaxVertexOutputVectors', gl.getParameter(gl.MAX_VERTEX_OUTPUT_COMPONENTS) / 4], ['gl_MinProgramTexelOffset', gl.getParameter(gl.MIN_PROGRAM_TEXEL_OFFSET)], ['gl_MaxProgramTexelOffset', gl.getParameter(gl.MAX_PROGRAM_TEXEL_OFFSET)]);
        else pairs.push(['gl_MaxVaryingVectors', gl.getParameter(gl.MAX_VARYING_VECTORS)]);
        const prefix = version === 2 ? '#version 300 es\n' : '';
        const results = pairs.map(([name, value]) => {
          const cond = name + '==' + value;
          const fs = prefix + 'precision mediump float;' + (version === 2 ? 'out vec4 o;' : '') + 'void main(){' + (version === 2 ? 'o' : 'gl_FragColor') + '=(' + cond + ')?vec4(0.0,1.0,0.0,1.0):vec4(1.0,0.0,0.0,1.0);}';
          const vs = prefix + (version === 2 ? 'in' : 'attribute') + ' vec2 p;void main(){gl_Position=vec4(p,0.0,1.0);}';
          const p = gl.createProgram();
          for (const [kind, src] of [[gl.VERTEX_SHADER, vs], [gl.FRAGMENT_SHADER, fs]]) { const s = gl.createShader(kind); gl.shaderSource(s, src); gl.compileShader(s); gl.attachShader(p, s); }
          gl.linkProgram(p); gl.useProgram(p);
          const b = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, b); gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1,-1,3,-1,-1,3]), gl.STATIC_DRAW);
          const l = gl.getAttribLocation(p, 'p'); gl.vertexAttribPointer(l, 2, gl.FLOAT, false, 0, 0); gl.enableVertexAttribArray(l);
          gl.drawArrays(gl.TRIANGLES, 0, 3); const px = new Uint8Array(4); gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
          return name + '=' + value + ':' + (px[1] === 255 && px[0] === 0);
        });
        console.log(version, results.join(' '));
      }
    "#,
    );
    assert_eq!(out.len(), 2);
    for line in &out {
        assert!(!line.contains(":false"), "{line}");
    }
    assert!(out[0].contains("gl_MaxCombinedTextureImageUnits=16:true") && out[1].contains("gl_MaxFragmentInputVectors=15:true"), "{out:?}");
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn webgl_surface_is_copied_once_per_read_not_once_per_draw() {
    let (mut env, mut host) = setup("<canvas id=a width=2 height=2></canvas><canvas id=b width=2 height=2></canvas>");
    run(&mut env, &mut host, r#"
      const gl = document.getElementById('a').getContext('webgl', { preserveDrawingBuffer: true, premultipliedAlpha: false });
      globalThis.gl = gl;
    "#);
    crate::webgl::SYNCS.with(|n| n.set(0));
    run(&mut env, &mut host, r#"
      for (let i = 0; i < 5; i++) { gl.clearColor(i / 4, 0.5, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT); }
    "#);
    // The page is presented once at the end of the task: one copy for the five clears.
    let after_draws = crate::webgl::SYNCS.with(|n| n.get());
    assert_eq!(after_draws, 1, "the surface was copied {after_draws} times for 5 clears and one present");
    // Reading the canvas finds the surface up to date and the last clear in it.
    let out = run(&mut env, &mut host, r#"
      const copy = document.getElementById('b').getContext('2d');
      copy.drawImage(document.getElementById('a'), 0, 0);
      console.log(Array.from(copy.getImageData(0, 0, 1, 1).data).join(','));
      console.log(document.getElementById('a').toDataURL().startsWith('data:image/png'));
    "#);
    assert_eq!(out, ["255,128,0,255", "true"]);
    let reads = crate::webgl::SYNCS.with(|n| n.get());
    assert_eq!(reads, 1, "reads after the present copied the surface again ({reads} copies)");
}

#[test]
fn work_on_other_canvases_does_not_copy_a_drawing_buffer() {
    let (mut env, mut host) = setup("<canvas id=a width=2 height=2></canvas>");
    run(&mut env, &mut host, "globalThis.gl = document.getElementById('a').getContext('webgl', { preserveDrawingBuffer: true }); globalThis.kept = [];");
    crate::webgl::SYNCS.with(|n| n.set(0));
    run(&mut env, &mut host, r#"
      for (let i = 0; i < 5; i++) { gl.clearColor(i / 4, 0.5, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT); kept.push(new OffscreenCanvas(4, 4)); }
    "#);
    host.gc();
    let copies = crate::webgl::SYNCS.with(|n| n.get());
    assert_eq!(copies, 1, "{copies} copies for one present");
}

#[test]
fn webgl_discard_clears_the_buffer_but_keeps_the_presented_surface() {
    let (mut env, mut host) = setup("<canvas id=a width=2 height=2></canvas><canvas id=b width=2 height=2></canvas>");
    let out = run(&mut env, &mut host, r#"
      const gl = document.getElementById('a').getContext('webgl');
      gl.clearColor(1, 0, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT);
      globalThis.gl = gl;
    "#);
    assert!(out.is_empty());
    // The microtask at the end of the script presents the frame and discards the buffer.
    let out = run(&mut env, &mut host, r#"
      const px = new Uint8Array(4); gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
      console.log(Array.from(px).join(','));
      const copy = document.getElementById('b').getContext('2d');
      copy.drawImage(document.getElementById('a'), 0, 0);
      console.log(Array.from(copy.getImageData(0, 0, 1, 1).data).join(','));
    "#);
    assert_eq!(out, ["0,0,0,0", "255,0,0,255"]);
}

#[test]
fn a_canvas_resized_between_calls_is_new_at_the_next_call() {
    let (mut env, mut host) = setup("<!doctype html><canvas id=c width=4 height=4></canvas>");
    let out = run(
        &mut env,
        &mut host,
        r#"
Object.prototype[4] = 9; Object.prototype[5] = 9;
const c = document.getElementById('c'), gl = c.getContext('webgl', { preserveDrawingBuffer: true });
const pixel = new Uint8Array(4), read = (x, y) => { gl.readPixels(x, y, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixel); return Array.from(pixel).join(); };
const fill = () => { gl.clearColor(1, 0, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT); };
fill(); console.log(read(3, 3));
c.width = 8; fill(); console.log(read(7, 3), gl.drawingBufferWidth);
c.setAttribute('height', '6'); console.log(read(7, 3)); fill(); console.log(read(7, 5));
c.removeAttribute('width'); fill(); console.log(read(299, 5), gl.drawingBufferWidth);
fill(); c.width = 5; c.width = 300; console.log(read(1, 1));
console.log(gl.getError());
delete Object.prototype[4]; delete Object.prototype[5];
"#,
    );
    assert_eq!(out, ["255,0,0,255", "255,0,0,255 8", "0,0,0,0", "255,0,0,255", "255,0,0,255 300", "0,0,0,0", "0"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn an_offscreen_canvas_resized_between_calls_is_new_at_the_next_call() {
    let (mut env, mut host) = setup("<!doctype html><body></body>");
    let out = run(
        &mut env,
        &mut host,
        r#"
const c = new OffscreenCanvas(4, 4), gl = c.getContext('webgl', { preserveDrawingBuffer: true });
const pixel = new Uint8Array(4), read = (x, y) => { gl.readPixels(x, y, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixel); return Array.from(pixel).join(); };
gl.clearColor(1, 0, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT); console.log(read(3, 3));
c.width = 8; console.log(read(1, 1)); gl.clear(gl.COLOR_BUFFER_BIT); console.log(read(7, 3), gl.getError());
"#,
    );
    assert_eq!(out, ["255,0,0,255", "0,0,0,0", "255,0,0,255 0"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}
