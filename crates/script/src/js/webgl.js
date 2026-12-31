// Experimental WebGL software contexts with real buffers, shaders and pixels.
// Unsupported commands set GL errors; extensions remain unavailable.
(function (bindings, exports) {
  'use strict';
  const { g, N, Event, WeakMap, WeakRef, Symbol, setTimeout, queueMicrotask, HTMLCanvasElementC, invoke, UniformFloats, UniformInts, uniformLength, truncateOffset, finiteOffset, defineProperty, getOwnPropertyDescriptor, entries, ownKeys } = bindings;
  const hidden = (o, k, value) => defineProperty(o, k, { value, configurable: true, writable: true });
  const tag = (C, name) => defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const illegal = () => { throw new TypeError('Illegal constructor'); };
  const contexts = new WeakMap(), objects = new WeakMap(), locations = new WeakMap();
  // Canvas (element or offscreen) of each context the GPU process draws.
  const remotes = new WeakMap();
  const limits = N.webglLimits();
  const GL = {
    FRONT: 0x0404, BACK: 0x0405, FRONT_AND_BACK: 0x0408, LINE_WIDTH: 0x0B21, ALIASED_POINT_SIZE_RANGE: 0x846D, ALIASED_LINE_WIDTH_RANGE: 0x846E, CULL_FACE_MODE: 0x0B45, DEPTH_RANGE: 0x0B70, STENCIL_CLEAR_VALUE: 0x0B91, STENCIL_FUNC: 0x0B92, STENCIL_FAIL: 0x0B94, STENCIL_PASS_DEPTH_FAIL: 0x0B95, STENCIL_PASS_DEPTH_PASS: 0x0B96, STENCIL_REF: 0x0B97, STENCIL_VALUE_MASK: 0x0B93, STENCIL_WRITEMASK: 0x0B98, STENCIL_BACK_FUNC: 0x8800, STENCIL_BACK_FAIL: 0x8801, STENCIL_BACK_PASS_DEPTH_FAIL: 0x8802, STENCIL_BACK_PASS_DEPTH_PASS: 0x8803, STENCIL_BACK_REF: 0x8CA3, STENCIL_BACK_VALUE_MASK: 0x8CA4, STENCIL_BACK_WRITEMASK: 0x8CA5, SUBPIXEL_BITS: 0x0D50, POLYGON_OFFSET_UNITS: 0x2A00, POLYGON_OFFSET_FACTOR: 0x8038, SAMPLE_COVERAGE_VALUE: 0x80AA, SAMPLE_COVERAGE_INVERT: 0x80AB, COMPRESSED_TEXTURE_FORMATS: 0x86A3, DONT_CARE: 0x1100, FASTEST: 0x1101, NICEST: 0x1102, GENERATE_MIPMAP_HINT: 0x8192, DEPTH_COMPONENT: 0x1902, UNSIGNED_SHORT_4_4_4_4: 0x8033, UNSIGNED_SHORT_5_5_5_1: 0x8034, UNSIGNED_SHORT_5_6_5: 0x8363, MAX_VERTEX_UNIFORM_VECTORS: 0x8DFB, MAX_VARYING_VECTORS: 0x8DFC, MAX_VERTEX_TEXTURE_IMAGE_UNITS: 0x8B4C, MAX_FRAGMENT_UNIFORM_VECTORS: 0x8DFD, KEEP: 0x1E00, REPLACE: 0x1E01, INCR: 0x1E02, DECR: 0x1E03, INVERT: 0x150A, INCR_WRAP: 0x8507, DECR_WRAP: 0x8508, TEXTURE_BINDING_CUBE_MAP: 0x8514, TEXTURE_CUBE_MAP_POSITIVE_X: 0x8515, TEXTURE_CUBE_MAP_NEGATIVE_X: 0x8516, TEXTURE_CUBE_MAP_POSITIVE_Y: 0x8517, TEXTURE_CUBE_MAP_NEGATIVE_Y: 0x8518, TEXTURE_CUBE_MAP_POSITIVE_Z: 0x8519, TEXTURE_CUBE_MAP_NEGATIVE_Z: 0x851A, MAX_CUBE_MAP_TEXTURE_SIZE: 0x851C, TEXTURE1: 0x84C1, TEXTURE2: 0x84C2, TEXTURE3: 0x84C3, TEXTURE4: 0x84C4, TEXTURE5: 0x84C5, TEXTURE6: 0x84C6, TEXTURE7: 0x84C7, TEXTURE8: 0x84C8, TEXTURE9: 0x84C9, TEXTURE10: 0x84CA, TEXTURE11: 0x84CB, TEXTURE12: 0x84CC, TEXTURE13: 0x84CD, TEXTURE14: 0x84CE, TEXTURE15: 0x84CF, TEXTURE16: 0x84D0, TEXTURE17: 0x84D1, TEXTURE18: 0x84D2, TEXTURE19: 0x84D3, TEXTURE20: 0x84D4, TEXTURE21: 0x84D5, TEXTURE22: 0x84D6, TEXTURE23: 0x84D7, TEXTURE24: 0x84D8, TEXTURE25: 0x84D9, TEXTURE26: 0x84DA, TEXTURE27: 0x84DB, TEXTURE28: 0x84DC, TEXTURE29: 0x84DD, TEXTURE30: 0x84DE, TEXTURE31: 0x84DF, INT_VEC2: 0x8B53, INT_VEC3: 0x8B54, INT_VEC4: 0x8B55, BOOL_VEC2: 0x8B57, BOOL_VEC3: 0x8B58, BOOL_VEC4: 0x8B59, SAMPLER_CUBE: 0x8B60, RGB5_A1: 0x8057, RGBA8: 0x8058, RGB565: 0x8D62, STENCIL_INDEX8: 0x8D48, DEPTH_STENCIL: 0x84F9,
    NO_ERROR: 0, INVALID_ENUM: 0x0500, INVALID_VALUE: 0x0501, INVALID_OPERATION: 0x0502, OUT_OF_MEMORY: 0x0505, INVALID_FRAMEBUFFER_OPERATION: 0x0506, CONTEXT_LOST_WEBGL: 0x9242,
    DEPTH_BUFFER_BIT: 0x0100, STENCIL_BUFFER_BIT: 0x0400, COLOR_BUFFER_BIT: 0x4000,
    POINTS: 0, LINES: 1, LINE_LOOP: 2, LINE_STRIP: 3, TRIANGLES: 4, TRIANGLE_STRIP: 5, TRIANGLE_FAN: 6,
    CW: 0x0900, CCW: 0x0901, FRONT_FACE: 0x0B46,
    SRC_COLOR: 0x0300, ONE_MINUS_SRC_COLOR: 0x0301, SRC_ALPHA: 0x0302, ONE_MINUS_SRC_ALPHA: 0x0303,
    DST_ALPHA: 0x0304, ONE_MINUS_DST_ALPHA: 0x0305, DST_COLOR: 0x0306, ONE_MINUS_DST_COLOR: 0x0307, SRC_ALPHA_SATURATE: 0x0308,
    CONSTANT_COLOR: 0x8001, ONE_MINUS_CONSTANT_COLOR: 0x8002, CONSTANT_ALPHA: 0x8003, ONE_MINUS_CONSTANT_ALPHA: 0x8004,
    FUNC_ADD: 0x8006, FUNC_SUBTRACT: 0x800A, FUNC_REVERSE_SUBTRACT: 0x800B, BLEND_COLOR: 0x8005,
    BLEND_EQUATION: 0x8009, BLEND_EQUATION_RGB: 0x8009, BLEND_EQUATION_ALPHA: 0x883D,
    BLEND_DST_RGB: 0x80C8, BLEND_SRC_RGB: 0x80C9, BLEND_DST_ALPHA: 0x80CA, BLEND_SRC_ALPHA: 0x80CB,
    ZERO: 0, ONE: 1, NONE: 0, BYTE: 0x1400, UNSIGNED_BYTE: 0x1401, SHORT: 0x1402, UNSIGNED_SHORT: 0x1403, INT: 0x1404, UNSIGNED_INT: 0x1405, FLOAT: 0x1406,
    ARRAY_BUFFER: 0x8892, ELEMENT_ARRAY_BUFFER: 0x8893, ARRAY_BUFFER_BINDING: 0x8894, ELEMENT_ARRAY_BUFFER_BINDING: 0x8895,
    STREAM_DRAW: 0x88E0, STATIC_DRAW: 0x88E4, DYNAMIC_DRAW: 0x88E8, BUFFER_SIZE: 0x8764, BUFFER_USAGE: 0x8765,
    VERTEX_SHADER: 0x8B31, FRAGMENT_SHADER: 0x8B30, SHADER_TYPE: 0x8B4F, DELETE_STATUS: 0x8B80, COMPILE_STATUS: 0x8B81, LINK_STATUS: 0x8B82, VALIDATE_STATUS: 0x8B83,
    ATTACHED_SHADERS: 0x8B85, ACTIVE_UNIFORMS: 0x8B86, ACTIVE_ATTRIBUTES: 0x8B89, CURRENT_PROGRAM: 0x8B8D,
    FLOAT_VEC2: 0x8B50, FLOAT_VEC3: 0x8B51, FLOAT_VEC4: 0x8B52, FLOAT_MAT2: 0x8B5A, FLOAT_MAT3: 0x8B5B, FLOAT_MAT4: 0x8B5C, BOOL: 0x8B56,
    HIGH_FLOAT: 0x8DF2, MEDIUM_FLOAT: 0x8DF1, LOW_FLOAT: 0x8DF0, HIGH_INT: 0x8DF5, MEDIUM_INT: 0x8DF4, LOW_INT: 0x8DF3, SHADER_COMPILER: 0x8DFA,
    RGBA: 0x1908, RGB: 0x1907, ALPHA: 0x1906, LUMINANCE: 0x1909, LUMINANCE_ALPHA: 0x190A,
    SCISSOR_TEST: 0x0C11, DEPTH_TEST: 0x0B71, BLEND: 0x0BE2, CULL_FACE: 0x0B44, STENCIL_TEST: 0x0B90, DITHER: 0x0BD0, POLYGON_OFFSET_FILL: 0x8037, SAMPLE_ALPHA_TO_COVERAGE: 0x809E, SAMPLE_COVERAGE: 0x80A0,
    NEVER: 0x0200, LESS: 0x0201, EQUAL: 0x0202, LEQUAL: 0x0203, GREATER: 0x0204, NOTEQUAL: 0x0205, GEQUAL: 0x0206, ALWAYS: 0x0207,
    VIEWPORT: 0x0BA2, SCISSOR_BOX: 0x0C10, COLOR_CLEAR_VALUE: 0x0C22, COLOR_WRITEMASK: 0x0C23, DEPTH_CLEAR_VALUE: 0x0B73, DEPTH_WRITEMASK: 0x0B72, DEPTH_FUNC: 0x0B74,
    VERSION: 0x1F02, VENDOR: 0x1F00, RENDERER: 0x1F01, SHADING_LANGUAGE_VERSION: 0x8B8C,
    MAX_VERTEX_ATTRIBS: 0x8869, MAX_VIEWPORT_DIMS: 0x0D3A, MAX_RENDERBUFFER_SIZE: 0x84E8, MAX_TEXTURE_SIZE: 0x0D33,
    RED_BITS: 0x0D52, GREEN_BITS: 0x0D53, BLUE_BITS: 0x0D54, ALPHA_BITS: 0x0D55, DEPTH_BITS: 0x0D56, STENCIL_BITS: 0x0D57, SAMPLES: 0x80A9, SAMPLE_BUFFERS: 0x80A8,
    PACK_ALIGNMENT: 0x0D05, UNPACK_ALIGNMENT: 0x0CF5, UNPACK_FLIP_Y_WEBGL: 0x9240, UNPACK_PREMULTIPLY_ALPHA_WEBGL: 0x9241, UNPACK_COLORSPACE_CONVERSION_WEBGL: 0x9243, BROWSER_DEFAULT_WEBGL: 0x9244,
    IMPLEMENTATION_COLOR_READ_TYPE: 0x8B9A, IMPLEMENTATION_COLOR_READ_FORMAT: 0x8B9B,
    VERTEX_ATTRIB_ARRAY_ENABLED: 0x8622, VERTEX_ATTRIB_ARRAY_SIZE: 0x8623, VERTEX_ATTRIB_ARRAY_STRIDE: 0x8624, VERTEX_ATTRIB_ARRAY_TYPE: 0x8625, CURRENT_VERTEX_ATTRIB: 0x8626, VERTEX_ATTRIB_ARRAY_NORMALIZED: 0x886A, VERTEX_ATTRIB_ARRAY_POINTER: 0x8645, VERTEX_ATTRIB_ARRAY_BUFFER_BINDING: 0x889F,
    FRAMEBUFFER: 0x8D40, RENDERBUFFER: 0x8D41, FRAMEBUFFER_BINDING: 0x8CA6, RENDERBUFFER_BINDING: 0x8CA7, FRAMEBUFFER_COMPLETE: 0x8CD5,
    FRAMEBUFFER_INCOMPLETE_ATTACHMENT: 0x8CD6, FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT: 0x8CD7, FRAMEBUFFER_INCOMPLETE_DIMENSIONS: 0x8CD9, FRAMEBUFFER_UNSUPPORTED: 0x8CDD,
    COLOR_ATTACHMENT0: 0x8CE0, DEPTH_ATTACHMENT: 0x8D00, STENCIL_ATTACHMENT: 0x8D20, DEPTH_STENCIL_ATTACHMENT: 0x821A,
    FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE: 0x8CD0, FRAMEBUFFER_ATTACHMENT_OBJECT_NAME: 0x8CD1, FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL: 0x8CD2, FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE: 0x8CD3,
    TEXTURE: 0x1702, DEPTH_COMPONENT16: 0x81A5, RGBA4: 0x8056,
    RENDERBUFFER_WIDTH: 0x8D42, RENDERBUFFER_HEIGHT: 0x8D43, RENDERBUFFER_INTERNAL_FORMAT: 0x8D44,
    RENDERBUFFER_RED_SIZE: 0x8D50, RENDERBUFFER_GREEN_SIZE: 0x8D51, RENDERBUFFER_BLUE_SIZE: 0x8D52, RENDERBUFFER_ALPHA_SIZE: 0x8D53, RENDERBUFFER_DEPTH_SIZE: 0x8D54, RENDERBUFFER_STENCIL_SIZE: 0x8D55,
    TEXTURE_2D: 0x0DE1, TEXTURE_CUBE_MAP: 0x8513, TEXTURE0: 0x84C0, ACTIVE_TEXTURE: 0x84E0, TEXTURE_BINDING_2D: 0x8069,
    TEXTURE_MIN_FILTER: 0x2801, TEXTURE_MAG_FILTER: 0x2800, TEXTURE_WRAP_S: 0x2802, TEXTURE_WRAP_T: 0x2803,
    NEAREST: 0x2600, LINEAR: 0x2601, NEAREST_MIPMAP_LINEAR: 0x2702, NEAREST_MIPMAP_NEAREST: 0x2700, LINEAR_MIPMAP_NEAREST: 0x2701, LINEAR_MIPMAP_LINEAR: 0x2703,
    CLAMP_TO_EDGE: 0x812F, REPEAT: 0x2901, MIRRORED_REPEAT: 0x8370, SAMPLER_2D: 0x8B5E,
    MAX_TEXTURE_IMAGE_UNITS: 0x8872, MAX_COMBINED_TEXTURE_IMAGE_UNITS: 0x8B4D,
  };
  for (let i = 1; i < 32; i++) GL['TEXTURE' + i] = GL.TEXTURE0 + i;
  const clamp = (v) => Math.max(0, Math.min(1, Number.isNaN(v) ? 0 : v));
  const state = (ctx) => { const s = contexts.get(ctx); if (!s) throw new TypeError('Illegal invocation'); return s; };
  const flag = (s, error) => { if (!s.lost && !s.errors.includes(error)) s.errors.push(error); };
  const required = (name, count, args) => { if (args.length < count) throw new TypeError(`${name}: ${count} arguments required`); };
  const DONE = Object.freeze({ __proto__: null, error: 0, value: undefined });
  // (The native reads a missing argument as undefined, so the usual few are
  // passed as they are: this runs for every call of a page.)
  function call(s, command, a, b, c, d) {
    // (The native looks at the size of the <canvas> itself if it can.)
    if (s.polls) syncSize(s);
    if (s.lost) return { error: GL.CONTEXT_LOST_WEBGL, value: null };
    const owner = s.surface.owner;
    let list, result;
    if (arguments.length > 6) {
      // Native invocation consumes an array-like list, never a page iterator.
      list = { __proto__: null, 0: owner, length: arguments.length };
      for (let i = 1; i < arguments.length; ++i) list[i] = arguments[i];
      result = invoke(N.webglCall, N, list);
    } else result = N.webglCall(owner, command, a, b, c, d);
    if (typeof result === 'boolean') {
      s.polls = !result;
      syncSize(s);
      if (s.lost) return { error: GL.CONTEXT_LOST_WEBGL, value: null };
      result = list ? invoke(N.webglCall, N, list) : N.webglCall(owner, command, a, b, c, d);
    }
    if (result === undefined) return DONE;
    // Only a context the GPU process draws is ever lost by a call.
    if (result.error === GL.CONTEXT_LOST_WEBGL) gpuLost(s);
    else if (result.error) flag(s, result.error);
    return result;
  };
  function resize(s, width, height) {
    if (s.lost) return;
    const result = N.webglResize(s.surface.owner, width, height);
    s.logicalWidth = width; s.logicalHeight = height;
    if (result.error === GL.CONTEXT_LOST_WEBGL) gpuLost(s);
    else if (result.error) {
      N.webglLose(s.surface.owner);
      s.surface.lost = true;
      markLost(s);
      queueMicrotask(() => s.canvas.dispatchEvent(new WebGLContextEvent('webglcontextlost', { cancelable: true, statusMessage: 'Drawing buffer allocation failed' })));
    }
  }
  function markLost(s) {
    s.lost = true;
    s.errors = [GL.CONTEXT_LOST_WEBGL];
  }
  // The GPU process lost the context. The canvas keeps its picture; a page that
  // prevents the default of the event gets a context drawn here instead.
  function gpuLost(s) {
    if (s.lost) return;
    N.webglDrop(s.surface.owner);
    markLost(s);
    setTimeout(() => {
      const event = new WebGLContextEvent('webglcontextlost', { cancelable: true, statusMessage: 'The GPU context was lost' });
      if (!s.canvas.dispatchEvent(event)) setTimeout(() => restore(s), 0);
    }, 0);
  }
  // A page that makes no call is told too: contexts the GPU process draws are
  // looked at once a second while there are any. (Held weakly: a context nobody
  // keeps is still collected.)
  let watched = [];
  function watchContexts() {
    watched = watched.filter((ref) => {
      const s = ref.deref();
      if (!s || s.lost) return false;
      if (N.webglWatch(s.surface.owner)) gpuLost(s);
      return !s.lost;
    });
    if (watched.length) setTimeout(watchContexts, 1000);
  }
  function watchContext(s) {
    watched.push(new WeakRef(s));
    if (watched.length === 1) setTimeout(watchContexts, 1000);
  }
  N.registerProto('__webgl_lost', (owner) => { const ctx = remotes.get(owner); if (ctx) gpuLost(contexts.get(ctx)); });
  function syncSize(s) {
    if (s.lost) return;
    if (typeof HTMLCanvasElementC === 'function' && s.canvas instanceof HTMLCanvasElementC) N.canvasRefresh(s.canvas);
    else if (s.logicalWidth !== s.surface.width || s.logicalHeight !== s.surface.height) resize(s, s.surface.width, s.surface.height);
  }
  function owned(s, object, kind, nullable = false, deleted = false) {
    if ((object === null || object === undefined) && nullable) return { id: 0 }; // WebIDL: undefined converts to null
    if (object === null || (typeof object !== 'object' && typeof object !== 'function')) throw new TypeError(`Expected WebGL${kind}`);
    const record = objects.get(object);
    if (!record || record.kind !== kind) throw new TypeError(`Expected WebGL${kind}`);
    if (record.context !== s) { flag(s, GL.INVALID_OPERATION); return null; }
    // Deleted objects: bind points report INVALID_OPERATION, other uses INVALID_VALUE.
    if (record.deleted && !deleted) { flag(s, nullable ? GL.INVALID_OPERATION : GL.INVALID_VALUE); return null; }
    return record;
  }
  // Shader variable names: length limit and the ESSL character set (WebGL 1 §6.21-6.22).
  function validName(s, name) {
    if (name.length > (s.version === 2 ? 1024 : 256)) { flag(s, GL.INVALID_VALUE); return false; }
    if (/[^\t\n\v\f\r -~]|["$'@\\`]/.test(name)) { flag(s, GL.INVALID_VALUE); return false; }
    return true;
  }
  function wrap(s, kind, id, extra = {}) {
    if (!id) { flag(s, GL.OUT_OF_MEMORY); return null; }
    const C = { Shader: WebGLShader, Program: WebGLProgram, Buffer: WebGLBuffer, VertexArrayObject: WebGLVertexArrayObject, Sampler: WebGLSampler, TransformFeedback: WebGLTransformFeedback, Texture: WebGLTexture, Framebuffer: WebGLFramebuffer, Renderbuffer: WebGLRenderbuffer }[kind];
    const object = Object.create(C.prototype);
    objects.set(object, { context: s, kind, id, deleted: false, ...extra });
    return object;
  }
  // WebGL 2 §5.1: element-array data and other data never share a buffer. A buffer's
  // type is fixed by its first bind: ELEMENT_ARRAY_BUFFER or any other target.
  function bufferKind(target) { return target === GL.ELEMENT_ARRAY_BUFFER ? 'element' : 'other'; }
  function bufferTypeAllows(s, b, target) { const k = bufferKind(target); return s.version !== 2 || !k || !b.bufferType || b.bufferType === k; }
  function noteBufferType(s, b, target) { if (!b.bufferType) b.bufferType = bufferKind(target) || undefined; }
  // State that belongs to the bound transform feedback object (or the default one).
  function feedbackHolder(s) { return s.feedback ? objects.get(s.feedback) : (s.defaultFeedback = s.defaultFeedback || {}); }
  function buffer(s, target) {
    target >>>= 0;
    const generic = s.version === 2 && [0x8F36, 0x8F37, 0x8A11, 0x8C8E, 0x88EB, 0x88EC].includes(target);
    if (target !== GL.ARRAY_BUFFER && target !== GL.ELEMENT_ARRAY_BUFFER && !generic) { flag(s, GL.INVALID_ENUM); return null; }
    const object = s.bindings[target];
    if (!object) { flag(s, GL.INVALID_OPERATION); return null; }
    return objects.get(object);
  }
  function framebufferTarget(s, target) {
    if (target === GL.FRAMEBUFFER || (s.version === 2 && (target === 0x8CA8 || target === 0x8CA9))) return true;
    flag(s, GL.INVALID_ENUM); return false;
  }
  function setAttachment(s, target, attachment, object) {
    const a = objects.get(framebufferObject(s, target)).attachments;
    if (attachment === 0x821A) { a[0x8D00] = object; a[0x8D20] = object; } else { a[attachment] = object; if (attachment === 0x8D00 || attachment === 0x8D20) a[0x821A] = a[0x8D00] === a[0x8D20] ? object : null; }
    a[attachment] = object;
  }
  function framebufferObject(s, target) { return target === 0x8CA8 ? s.readFramebuffer : s.drawFramebuffer; }
  function detachBoundAttachment(s, object, attachment) {
    for (const fb of [s.drawFramebuffer, s.readFramebuffer]) {
      const f = fb && objects.get(fb);
      if (f && f.attachments[attachment] === object) f.attachments[attachment] = null;
    }
  }
  // The typed array class of a value from any realm ('' for other values).
  const typedArrayTag = getOwnPropertyDescriptor(Object.getPrototypeOf(Uint8Array.prototype), Symbol.toStringTag).get;
  const typedName = (value) => (ArrayBuffer.isView(value) && invoke(typedArrayTag, value, [])) || '';
  function dataView(value) {
    if (N.isArrayBuffer(value) || (typeof SharedArrayBuffer === 'function' && value instanceof SharedArrayBuffer)) return new Uint8Array(value);
    if (!ArrayBuffer.isView(value)) throw new TypeError('Expected an ArrayBuffer or ArrayBufferView');
    return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
  }
  function offset(s, value) {
    value = +value;
    // GLintptr/GLsizeiptr are ordinary signed Web IDL long long values:
    // non-finite values become zero, fractions truncate, then wrap at 64 bits.
    // Keep a signed remainder so adding 2^64 cannot round a small negative to zero.
    if (!finiteOffset(value) || value === 0) return 0;
    value = truncateOffset(value) % 0x10000000000000000;
    if (value >= 0x8000000000000000) value -= 0x10000000000000000;
    else if (value < -0x8000000000000000) value += 0x10000000000000000;
    if (value < 0) { flag(s, GL.INVALID_VALUE); return null; }
    return value === 0 ? 0 : value;
  }
  const index = (s, value) => { value >>>= 0; if (value >= limits.maxVertexAttribs) { flag(s, GL.INVALID_VALUE); return null; } return value; };
  function uniformLocation(s, value) {
    if (value === null) return null;
    const location = locations.get(value);
    if (!location) throw new TypeError('Expected WebGLUniformLocation');
    const p = objects.get(location.program);
    if (location.context !== s || s.program !== location.program || p.generation !== location.generation) { flag(s, GL.INVALID_OPERATION); return null; }
    return location;
  }
  function floats(value) {
    if (value instanceof Float32Array) return value;
    if (value === null || typeof value !== 'object' || typeof value[Symbol.iterator] !== 'function') throw new TypeError('Expected a Float32Array or a sequence of numbers');
    const values = [];
    for (const n of value) { values.push(+(n)); if (values.length > 16) break; }
    return new Float32Array(values);
  }
  function uniformArgument(value) {
    if (value === undefined || value === null) return null;
    if (!locations.has(value)) throw new TypeError('Expected WebGLUniformLocation');
    return value;
  }
  // Converts a uniform argument to numbers. `kind` 0: float, 1: int, 2: uint.
  function uniformValues(value, kind = 0) {
    const convert = kind === 1 ? (n) => n | 0 : kind === 2 ? (n) => n >>> 0 : (n) => Math.fround(n);
    if (kind === 0 ? value instanceof UniformFloats : kind === 1 ? value instanceof UniformInts : value instanceof Uint32Array) {
      const length = invoke(uniformLength, value, []);
      const data = new Float64Array(length);
      for (let i = 0; i < length; ++i) data[i] = convert(value[i]);
      return { data, length };
    }
    if (value === null || (typeof value !== 'object' && typeof value !== 'function')) throw new TypeError('Expected a typed array or a sequence of numbers');
    const iterate = value[Symbol.iterator];
    if (typeof iterate !== 'function') throw new TypeError('Expected a typed array or a sequence of numbers');
    const iterator = invoke(iterate, value, []);
    if (iterator === null || (typeof iterator !== 'object' && typeof iterator !== 'function')) throw new TypeError('Expected an iterator');
    const next = iterator.next;
    const items = [];
    // Web IDL consumes the whole sequence before validating GL state.
    while (true) {
      const item = invoke(next, iterator, []);
      if (item === null || (typeof item !== 'object' && typeof item !== 'function')) throw new TypeError('Expected an iterator result');
      if (item.done) break;
      items.push(convert(+item.value));
    }
    return { data: new Float64Array(items), length: items.length };
  }
  function subarray(values, srcOffset, srcLength) {
    if (srcOffset === undefined && srcLength === undefined) return values;
    const offset = srcOffset === undefined ? 0 : srcOffset >>> 0, length = srcLength === undefined || srcLength === 0 ? values.length - offset : srcLength >>> 0;
    if (offset > values.length || offset + length > values.length) return null;
    return { data: values.data.subarray(offset, offset + length), length };
  }
  function matrix(s, location, transpose, data, cols, rows, srcOffset, srcLength) {
    if (s.version !== 2) srcOffset = srcLength = undefined; // WebGL 1 has no offset overloads
    location = uniformArgument(location);
    let values = uniformValues(data);
    values = subarray(values, srcOffset, srcLength);
    if (!values) { flag(s, GL.INVALID_VALUE); return; }
    const loc = uniformLocation(s, location);
    if (!loc) return;
    call(s, 'matrixv', loc.id, cols, rows, !!transpose, new Float32Array(values.data));
  }
  function uniform(s, location, data, components, kind = 0, srcOffset, srcLength) {
    if (s.version !== 2) srcOffset = srcLength = undefined; // WebGL 1 has no offset overloads
    location = uniformArgument(location);
    let values = uniformValues(data, kind);
    values = subarray(values, srcOffset, srcLength);
    if (!values) { flag(s, GL.INVALID_VALUE); return; }
    setUniform(s, location, values, components, kind);
  }
  function uniformScalars(s, location, data, components, kind = 0) {
    location = uniformArgument(location);
    const converted = new Float64Array(components);
    for (let i = 0; i < components; ++i) {
      const number = +data[i];
      converted[i] = kind === 1 ? number | 0 : kind === 2 ? number >>> 0 : Math.fround(number);
    }
    setUniform(s, location, { data: converted, length: components }, components, kind);
  }
  function setUniform(s, location, values, components, kind) {
    const loc = uniformLocation(s, location);
    if (!loc) return;
    if (values.length === 0 || values.length % components !== 0) { flag(s, GL.INVALID_VALUE); return; }
    call(s, 'uniformv', loc.id, components, kind === 1 ? GL.INT : kind === 2 ? 0x1405 : GL.FLOAT, values.data);
  }
  function changed(s, result) { if (!result.error && !s.drawFramebuffer) N.canvasMarkDirty(s.surface); }

  class WebGLObject { constructor() { illegal(); } }
  class WebGLShader extends WebGLObject { constructor() { illegal(); } }
  class WebGLProgram extends WebGLObject { constructor() { illegal(); } }
  class WebGLBuffer extends WebGLObject { constructor() { illegal(); } }
  class WebGLTexture extends WebGLObject { constructor() { illegal(); } }
  class WebGLFramebuffer extends WebGLObject { constructor() { illegal(); } }
  class WebGLRenderbuffer extends WebGLObject { constructor() { illegal(); } }
  class WebGLVertexArrayObject extends WebGLObject { constructor() { illegal(); } }
  class WebGLSampler extends WebGLObject { constructor() { illegal(); } }
  class WebGLQuery extends WebGLObject { constructor() { illegal(); } }
  class WebGLTransformFeedback extends WebGLObject { constructor() { illegal(); } }
  class WebGLSync extends WebGLObject { constructor() { illegal(); } }
  class WebGLUniformLocation { constructor() { illegal(); } }
  class WebGLActiveInfo { constructor() { illegal(); } }
  class WebGLShaderPrecisionFormat { constructor() { illegal(); } }
  function extensionNames(s) {
    const common = ['WEBGL_debug_renderer_info', 'EXT_texture_filter_anisotropic', 'OES_texture_float_linear'];
    // Some phone GPUs cannot filter float textures.
    if (s.noFloatLinear) common.splice(common.indexOf('OES_texture_float_linear'), 1);
    if (!s.noFloatBlend) common.push('EXT_float_blend');
    if (s.version === 2) return common.concat(['EXT_color_buffer_float']);
    return common.concat(['OES_standard_derivatives', 'EXT_shader_texture_lod', 'EXT_frag_depth', 'WEBGL_draw_buffers', 'OES_element_index_uint', 'OES_vertex_array_object', 'ANGLE_instanced_arrays', 'EXT_blend_minmax', 'WEBGL_depth_texture', 'WEBGL_color_buffer_float', 'EXT_color_buffer_half_float', 'OES_texture_float', 'OES_texture_half_float', 'OES_texture_half_float_linear']);
  }
  function makeExtension(ctx, s, name) {
    const proto = extensionProtos[name] || (extensionProtos[name] = (() => { const C = function () { illegal(); }; defineProperty(C, 'name', { value: name }); tag(C, name); return C.prototype; })());
    const e = Object.create(proto);
    const constant = (k, v) => defineProperty(e, k, { value: v, enumerable: true });
    const method = (k, f) => defineProperty(e, k, { value: f, configurable: true, writable: true });
    const gl2p = WebGL2RenderingContext.prototype;
    // Extension entry points reuse the WebGL 2 implementations, which otherwise
    // reject WebGL 1 receivers.
    const via = (f) => function (...a) { s.viaExtension = true; try { return f.apply(ctx, a); } finally { s.viaExtension = false; } };
    const gl2 = { createVertexArray: via(gl2p.createVertexArray), deleteVertexArray: via(gl2p.deleteVertexArray), isVertexArray: via(gl2p.isVertexArray), bindVertexArray: via(gl2p.bindVertexArray), drawArraysInstanced: via(gl2p.drawArraysInstanced), drawElementsInstanced: via(gl2p.drawElementsInstanced), vertexAttribDivisor: via(gl2p.vertexAttribDivisor) };
    switch (name) {
      case 'WEBGL_debug_renderer_info': return s.debugInfo || (s.debugInfo = Object.create(WEBGL_debug_renderer_info.prototype));
      case 'EXT_texture_filter_anisotropic': constant('TEXTURE_MAX_ANISOTROPY_EXT', 0x84FE); constant('MAX_TEXTURE_MAX_ANISOTROPY_EXT', 0x84FF); break;
      case 'OES_standard_derivatives': constant('FRAGMENT_SHADER_DERIVATIVE_HINT_OES', 0x8B8B); break;
      case 'WEBGL_draw_buffers':
        for (let i = 0; i < 16; i++) { constant('COLOR_ATTACHMENT' + i + '_WEBGL', 0x8CE0 + i); constant('DRAW_BUFFER' + i + '_WEBGL', 0x8825 + i); }
        constant('MAX_COLOR_ATTACHMENTS_WEBGL', 0x8CDF); constant('MAX_DRAW_BUFFERS_WEBGL', 0x8824);
        method('drawBuffersWEBGL', function (buffers) {
          required('drawBuffersWEBGL', 1, arguments);
          if (buffers === null || (typeof buffers !== 'object' && typeof buffers !== 'function')) throw new TypeError('buffers must be iterable');
          const list = []; for (const value of buffers) list.push(value >>> 0);
          if (list.length > 4) { flag(s, GL.INVALID_VALUE); return; }
          call(s, 'drawBuffers', list.length, ...list.concat([0, 0, 0, 0]).slice(0, 4));
        });
        break;
      case 'WEBGL_depth_texture': constant('UNSIGNED_INT_24_8_WEBGL', 0x84FA); break;
      case 'WEBGL_color_buffer_float': case 'EXT_color_buffer_half_float':
        s.floatTargets = true;
        if (name === 'WEBGL_color_buffer_float') constant('RGBA32F_EXT', 0x8814); else { constant('RGBA16F_EXT', 0x881A); constant('RGB16F_EXT', 0x881B); } constant('FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT', 0x8211); constant('UNSIGNED_NORMALIZED_EXT', 0x8C17);
        break;
      // (Float targets come with it, as in other browsers.)
      case 'OES_texture_float': s.floatTargets = true; break;
      case 'EXT_blend_minmax': constant('MIN_EXT', 0x8007); constant('MAX_EXT', 0x8008); break;
      case 'OES_texture_half_float': s.floatTargets = true; constant('HALF_FLOAT_OES', 0x8D61); break;
      case 'OES_vertex_array_object':
        constant('VERTEX_ARRAY_BINDING_OES', 0x85B5);
        method('createVertexArrayOES', function () { return gl2.createVertexArray(); });
        method('deleteVertexArrayOES', function (v) { return gl2.deleteVertexArray(v); });
        method('isVertexArrayOES', function (v) { return gl2.isVertexArray(v); });
        method('bindVertexArrayOES', function (v) { return gl2.bindVertexArray(v); });
        break;
      case 'ANGLE_instanced_arrays':
        s.instancing = true; constant('VERTEX_ATTRIB_ARRAY_DIVISOR_ANGLE', 0x88FE);
        method('drawArraysInstancedANGLE', function (...a) { return gl2.drawArraysInstanced(...a); });
        method('drawElementsInstancedANGLE', function (...a) { return gl2.drawElementsInstanced(...a); });
        method('vertexAttribDivisorANGLE', function (...a) { return gl2.vertexAttribDivisor(...a); });
        break;
    }
    return e;
  }
  const extensionProtos = {};
  class WEBGL_debug_renderer_info { constructor() { illegal(); } }
  for (const [k, v] of [['UNMASKED_VENDOR_WEBGL', 0x9245], ['UNMASKED_RENDERER_WEBGL', 0x9246]]) defineProperty(WEBGL_debug_renderer_info.prototype, k, { value: v, enumerable: true });
  class WebGLContextEvent extends Event {
    constructor(type, init = {}) { super(type, init); defineProperty(this, 'statusMessage', { value: String(init.statusMessage || ''), enumerable: true }); }
  }
  class WebGLRenderingContext {
    constructor() { illegal(); }
    get canvas() { return state(this).canvas; }
    get drawingBufferWidth() { const s = state(this); return s.lost ? 0 : call(s, 'width').value || 0; }
    get drawingBufferHeight() { const s = state(this); return s.lost ? 0 : call(s, 'height').value || 0; }
    getContextAttributes() { const s = state(this); syncSize(s); return s.lost ? null : { ...s.attrs }; }
    isContextLost() { const s = state(this); syncSize(s); return s.lost; }
    getError() { const s = state(this); syncSize(s); return s.errors.length ? s.errors.shift() : GL.NO_ERROR; }
    getSupportedExtensions() { const s = state(this); return s.lost ? null : extensionNames(s); }
    getExtension(name) {
      required('getExtension', 1, arguments); const s = state(this); name = String(name);
      if (s.lost) return null;
      // Names match case-insensitively; each context returns the same object every time.
      const real = extensionNames(s).find((n) => n.toLowerCase() === name.toLowerCase());
      if (!real) return null;
      s.extensions = s.extensions || {};
      if (!s.extensions[real]) {
        if (real !== 'WEBGL_debug_renderer_info') call(s, 'enableExtension', real);
        s.extensions[real] = makeExtension(this, s, real);
      }
      return s.extensions[real];
    }
    createShader(type) { required('createShader', 1, arguments); const s = state(this); type >>>= 0; const r = call(s, 'createShader', type); return r.error ? null : wrap(s, 'Shader', r.value, { type, source: '' }); }
    shaderSource(shader, source) { required('shaderSource', 2, arguments); const s = state(this), o = owned(s, shader, 'Shader'); source = String(source); if (o && !call(s, 'shaderSource', o.id, source).error) o.source = source; }
    compileShader(shader) { required('compileShader', 1, arguments); const s = state(this), o = owned(s, shader, 'Shader'); if (o) call(s, 'compileShader', o.id); }
    getShaderParameter(shader, pname) {
      required('getShaderParameter', 2, arguments); const s = state(this), o = owned(s, shader, 'Shader', false, true); if (!o) return null;
      if (o.deleted && !call(s, 'isShader', o.id).value) { flag(s, GL.INVALID_VALUE); return null; }
      switch (pname >>> 0) { case GL.COMPILE_STATUS: return call(s, 'shaderStatus', o.id).value; case GL.SHADER_TYPE: return o.type; case GL.DELETE_STATUS: return o.deleted; default: flag(s, GL.INVALID_ENUM); return null; }
    }
    getShaderInfoLog(shader) { required('getShaderInfoLog', 1, arguments); const s = state(this), o = owned(s, shader, 'Shader', false, true); return o ? call(s, 'shaderLog', o.id).value : null; }
    getShaderSource(shader) { required('getShaderSource', 1, arguments); const s = state(this), o = owned(s, shader, 'Shader', false, true); return o ? call(s, 'getShaderSource', o.id).value : null; }
    deleteShader(shader) { required('deleteShader', 1, arguments); const s = state(this); if (shader === null) return; const o = owned(s, shader, 'Shader', false, true); if (o && !o.deleted && !call(s, 'deleteShader', o.id).error) o.deleted = true; }
    isShader(shader) { required('isShader', 1, arguments); const s = state(this), o = objects.get(shader); return !!o && o.context === s && o.kind === 'Shader' && !s.lost && !!call(s, 'isShader', o.id).value; }
    createProgram() { const s = state(this), r = call(s, 'createProgram'); return r.error ? null : wrap(s, 'Program', r.value, { shaders: new Set(), generation: 0 }); }
    detachShader(program, shader) { required('detachShader', 2, arguments); const s = state(this), p = owned(s, program, 'Program', false, true), o = owned(s, shader, 'Shader', false, true); if (p && o && !call(s, 'detachShader', p.id, o.id).error) p.shaders.delete(shader); }
    attachShader(program, shader) { required('attachShader', 2, arguments); const s = state(this), p = owned(s, program, 'Program'), o = owned(s, shader, 'Shader'); if (p && o && !call(s, 'attachShader', p.id, o.id).error) p.shaders.add(shader); }
    getAttachedShaders(program) { const s = state(this), p = owned(s, program, 'Program', false, true); return p ? Array.from(p.shaders) : null; }
    bindAttribLocation(program, location, name) { required('bindAttribLocation', 3, arguments); const s = state(this), p = owned(s, program, 'Program'); name = String(name); if (p && validName(s, name)) call(s, 'bindAttrib', p.id, location >>> 0, name); }
    linkProgram(program) { required('linkProgram', 1, arguments); const s = state(this), p = owned(s, program, 'Program'); if (p && !call(s, 'linkProgram', p.id).error) p.generation++; }
    validateProgram(program) { required('validateProgram', 1, arguments); const s = state(this), p = owned(s, program, 'Program', false, true); if (p) call(s, 'validateProgram', p.id); }
    getProgramParameter(program, pname) {
      required('getProgramParameter', 2, arguments); const s = state(this), p = owned(s, program, 'Program', false, true); if (!p) return null;
      if (p.deleted && !call(s, 'isProgram', p.id).value) { flag(s, GL.INVALID_VALUE); return null; }
      switch (pname >>> 0) {
        case GL.LINK_STATUS: return call(s, 'programStatus', p.id).value;
        case GL.VALIDATE_STATUS: return call(s, 'programValidationStatus', p.id).value;
        case GL.DELETE_STATUS: return p.deleted;
        case GL.ATTACHED_SHADERS: return p.shaders.size;
        case 0x8C83: case 0x8C7F: { if (s.version !== 2) break; const r = call(s, 'feedbackVaryingCount', p.id); if (r.error) return pname === 0x8C83 ? 0 : 0x8C8C; const v = new Float64Array(r.value); return pname === 0x8C83 ? v[0] : v[1]; }
        case GL.ACTIVE_ATTRIBUTES: { const r = call(s, 'activeAttribs', p.id); return r.error ? null : r.value.length; }
        case 0x8A36: { if (s.version !== 2) break; const r = call(s, 'uniformBlockCount', p.id); return r.error ? null : r.value; }
        case GL.ACTIVE_UNIFORMS: { const r = call(s, 'activeUniforms', p.id); return r.error ? null : r.value.length; }
        default: flag(s, GL.INVALID_ENUM); return null;
      }
    }
    getProgramInfoLog(program) { const s = state(this), p = owned(s, program, 'Program', false, true); return p ? call(s, 'programLog', p.id).value : null; }
    useProgram(program) { required('useProgram', 1, arguments); const s = state(this), p = owned(s, program, 'Program', true); if (p && !call(s, 'useProgram', p.id).error) s.program = program; }
    deleteProgram(program) { required('deleteProgram', 1, arguments); const s = state(this); if (program === null) return; const p = owned(s, program, 'Program', false, true); if (p && !p.deleted && !call(s, 'deleteProgram', p.id).error) p.deleted = true; }
    isProgram(program) { required('isProgram', 1, arguments); const s = state(this), p = objects.get(program); return !!p && p.context === s && p.kind === 'Program' && !s.lost && !!call(s, 'isProgram', p.id).value; }
    getAttribLocation(program, name) { required('getAttribLocation', 2, arguments); const s = state(this), p = owned(s, program, 'Program'); if (!p) return -1; name = String(name); if (!validName(s, name)) return -1; if (/^(webgl_|_webgl_)/.test(name)) return -1; const r = call(s, 'attribLocation', p.id, name); return r.error ? -1 : r.value; }
    getUniformLocation(program, name) {
      required('getUniformLocation', 2, arguments); const s = state(this), p = owned(s, program, 'Program'); if (!p) return null;
      name = String(name); if (!validName(s, name) || /^(webgl_|_webgl_)/.test(name)) return null;
      const r = call(s, 'uniformLocation', p.id, name); if (r.error || r.value < 0) return null;
      const location = Object.create(WebGLUniformLocation.prototype); locations.set(location, { context: s, program, generation: p.generation, id: r.value }); return location;
    }
    getActiveAttrib(program, index) { required('getActiveAttrib', 2, arguments); return activeInfo(state(this), program, index, 'activeAttribs'); }
    getActiveUniform(program, index) { required('getActiveUniform', 2, arguments); return activeInfo(state(this), program, index, 'activeUniforms'); }
    getUniform(program, location) {
      required('getUniform', 2, arguments); const s = state(this), p = owned(s, program, 'Program'); if (!p) return null;
      const loc = locations.get(location); if (!loc) throw new TypeError('Expected WebGLUniformLocation');
      if (loc.context !== s || loc.program !== program || loc.generation !== p.generation) { flag(s, GL.INVALID_OPERATION); return null; }
      const r = call(s, 'getUniform', p.id, loc.id); if (r.error) return null;
      const all = new Float64Array(r.value), kind = all[0], v = all.subarray(1);
      if (kind === 0x8B56) return v[0] !== 0;
      if (kind >= 0x8B57 && kind <= 0x8B59) return Array.from(v, (x) => x !== 0);
      if (kind >= 0x8B53 && kind <= 0x8B55) return new Int32Array(v);
      if (kind >= 0x8DC6 && kind <= 0x8DC8) return new Uint32Array(v);
      if (kind === 0x1404 || kind === 0x1405 || (kind >= 0x8B5E && kind <= 0x8B62) || (kind >= 0x8DC1 && kind <= 0x8DD7)) return v[0];
      return v.length === 1 ? v[0] : new Float32Array(v);
    }
    uniform1i(location, value) { required('uniform1i', 2, arguments); uniformScalars(state(this), location, [value], 1, 1); }
    uniform2i(location, x, y) { required('uniform2i', 3, arguments); uniformScalars(state(this), location, [x, y], 2, 1); }
    uniform3i(location, x, y, z) { required('uniform3i', 4, arguments); uniformScalars(state(this), location, [x, y, z], 3, 1); }
    uniform4i(location, x, y, z, w) { required('uniform4i', 5, arguments); uniformScalars(state(this), location, [x, y, z, w], 4, 1); }
    uniform1iv(location, values, srcOffset, srcLength) { required('uniform1iv', 2, arguments); uniform(state(this), location, values, 1, 1, srcOffset, srcLength); }
    uniform2iv(location, values, srcOffset, srcLength) { required('uniform2iv', 2, arguments); uniform(state(this), location, values, 2, 1, srcOffset, srcLength); }
    uniform3iv(location, values, srcOffset, srcLength) { required('uniform3iv', 2, arguments); uniform(state(this), location, values, 3, 1, srcOffset, srcLength); }
    uniform4iv(location, values, srcOffset, srcLength) { required('uniform4iv', 2, arguments); uniform(state(this), location, values, 4, 1, srcOffset, srcLength); }
    uniform1f(location, x) { required('uniform1f', 2, arguments); uniformScalars(state(this), location, [x], 1); }
    uniform2f(location, x, y) { required('uniform2f', 3, arguments); uniformScalars(state(this), location, [x, y], 2); }
    uniform3f(location, x, y, z) { required('uniform3f', 4, arguments); uniformScalars(state(this), location, [x, y, z], 3); }
    uniform4f(location, x, y, z, w) { required('uniform4f', 5, arguments); uniformScalars(state(this), location, [x, y, z, w], 4); }
    uniform1fv(location, value, srcOffset, srcLength) { required('uniform1fv', 2, arguments); uniform(state(this), location, value, 1, 0, srcOffset, srcLength); }
    uniform2fv(location, value, srcOffset, srcLength) { required('uniform2fv', 2, arguments); uniform(state(this), location, value, 2, 0, srcOffset, srcLength); }
    uniform3fv(location, value, srcOffset, srcLength) { required('uniform3fv', 2, arguments); uniform(state(this), location, value, 3, 0, srcOffset, srcLength); }
    uniform4fv(location, value, srcOffset, srcLength) { required('uniform4fv', 2, arguments); uniform(state(this), location, value, 4, 0, srcOffset, srcLength); }
    uniformMatrix2fv(location, transpose, value, srcOffset, srcLength) { required('uniformMatrix2fv', 3, arguments); matrix(state(this), location, !!transpose, value, 2, 2, srcOffset, srcLength); }
    uniformMatrix3fv(location, transpose, value, srcOffset, srcLength) { required('uniformMatrix3fv', 3, arguments); matrix(state(this), location, !!transpose, value, 3, 3, srcOffset, srcLength); }
    uniformMatrix4fv(location, transpose, value, srcOffset, srcLength) { required('uniformMatrix4fv', 3, arguments); matrix(state(this), location, !!transpose, value, 4, 4, srcOffset, srcLength); }
    createBuffer() { const s = state(this), r = call(s, 'createBuffer'); return r.error ? null : wrap(s, 'Buffer', r.value, { target: null, size: 0, usage: GL.STATIC_DRAW }); }
    bindBuffer(target, object) {
      required('bindBuffer', 2, arguments); const s = state(this), b = owned(s, object, 'Buffer', true); target >>>= 0;
      if (b && object && !bufferTypeAllows(s, b, target)) { flag(s, GL.INVALID_OPERATION); return; }
      if (b && !call(s, 'bindBuffer', target, b.id).error) { s.bindings[target] = object; if (object) { b.target = target; noteBufferType(s, b, target); } }
    }
    bufferData(target, data, usage) {
      required('bufferData', 3, arguments); const s = state(this); target >>>= 0; const b = buffer(s, target); if (!b) return;
      usage >>>= 0; if (![GL.STATIC_DRAW, GL.DYNAMIC_DRAW, GL.STREAM_DRAW].includes(usage) && !(s.version === 2 && [0x88E1, 0x88E2, 0x88E5, 0x88E6, 0x88E9, 0x88EA].includes(usage))) { flag(s, GL.INVALID_ENUM); return; }
      let r, size;
      if (typeof data === 'number') { size = offset(s, data); if (size === null) return; if (size > limits.maxUploadBytes) { flag(s, GL.OUT_OF_MEMORY); return; } r = call(s, 'bufferSize', target, size); }
      else { const bytes = data === null ? new Uint8Array(0) : dataView(data); size = bytes.byteLength; if (size > limits.maxUploadBytes) { flag(s, GL.OUT_OF_MEMORY); return; } r = call(s, 'bufferData', target, bytes); }
      if (!r.error) { b.size = size; b.usage = usage; }
    }
    bufferSubData(target, destination, data) { required('bufferSubData', 3, arguments); const s = state(this); target >>>= 0; const b = buffer(s, target); if (!b) return; destination = offset(s, destination); if (destination === null) return; const bytes = dataView(data); if (destination + bytes.byteLength > b.size) { flag(s, GL.INVALID_VALUE); return; } call(s, 'bufferSubData', target, destination, bytes); }
    getBufferParameter(target, pname) { required('getBufferParameter', 2, arguments); const s = state(this), b = buffer(s, target); if (!b) return null; if ((pname >>> 0) === GL.BUFFER_SIZE) return b.size; if ((pname >>> 0) === GL.BUFFER_USAGE) return b.usage; flag(s, GL.INVALID_ENUM); return null; }
    deleteBuffer(object) {
      required('deleteBuffer', 1, arguments); const s = state(this); if (object === null) return; const b = owned(s, object, 'Buffer', false, true);
      if (b && !b.deleted && !call(s, 'deleteBuffer', b.id).error) { b.deleted = true; for (const key of Object.keys(s.bindings)) if (s.bindings[key] === object) s.bindings[key] = null; for (const a of s.attribs) if (a.buffer === object) a.buffer = null; }
    }
    isBuffer(object) { required('isBuffer', 1, arguments); const s = state(this), b = objects.get(object); return !!b && b.context === s && b.kind === 'Buffer' && !b.deleted && b.target !== null && !s.lost; }
    vertexAttribPointer(location, size, type, normalized, stride, byteOffset) {
      required('vertexAttribPointer', 6, arguments); const s = state(this), i = index(s, location); if (i === null) return; size |= 0; stride |= 0; byteOffset = offset(s, byteOffset); if (byteOffset === null) return;
      if (size < 1 || size > 4 || stride < 0 || stride > 255) { flag(s, GL.INVALID_VALUE); return; }
      if (!call(s, 'attribPointer', i, size, type >>> 0, !!normalized, stride, byteOffset).error) Object.assign(s.attribs[i], { size, type: type >>> 0, normalized: !!normalized, integer: false, stride, offset: byteOffset, buffer: s.bindings[GL.ARRAY_BUFFER] || null });
    }
    enableVertexAttribArray(location) { required('enableVertexAttribArray', 1, arguments); const s = state(this), i = index(s, location); if (i !== null && !call(s, 'enableAttrib', i, true).error) s.attribs[i].enabled = true; }
    disableVertexAttribArray(location) { required('disableVertexAttribArray', 1, arguments); const s = state(this), i = index(s, location); if (i !== null && !call(s, 'enableAttrib', i, false).error) s.attribs[i].enabled = false; }
    getVertexAttrib(location, pname) {
      required('getVertexAttrib', 2, arguments); const s = state(this), i = index(s, location); if (i === null) return null; const a = s.attribs[i]; pname >>>= 0;
      if (pname === 0x88FD && s.version === 2) return !!a.integer;
      if (pname === 0x88FE) { if (s.version === 2 || s.instancing) return a.divisor; flag(s, GL.INVALID_ENUM); return null; }
      switch (pname) { case GL.VERTEX_ATTRIB_ARRAY_ENABLED: return a.enabled; case GL.VERTEX_ATTRIB_ARRAY_BUFFER_BINDING: return a.buffer; case GL.VERTEX_ATTRIB_ARRAY_SIZE: return a.size; case GL.VERTEX_ATTRIB_ARRAY_TYPE: return a.type; case GL.VERTEX_ATTRIB_ARRAY_NORMALIZED: return a.normalized; case GL.VERTEX_ATTRIB_ARRAY_STRIDE: return a.stride; case GL.CURRENT_VERTEX_ATTRIB: return a.currentKind === 'i' ? new Int32Array(a.current) : a.currentKind === 'u' ? new Uint32Array(a.current) : new Float32Array(a.current); default: flag(s, GL.INVALID_ENUM); return null; }
    }
    getVertexAttribOffset(location, pname) { required('getVertexAttribOffset', 2, arguments); const s = state(this), i = index(s, location); if (i === null) return 0; if ((pname >>> 0) !== GL.VERTEX_ATTRIB_ARRAY_POINTER) { flag(s, GL.INVALID_ENUM); return 0; } return s.attribs[i].offset; }
    viewport(x, y, width, height) { required('viewport', 4, arguments); const s = state(this); width |= 0; height |= 0; if (width < 0 || height < 0) { flag(s, GL.INVALID_VALUE); return; } x |= 0; y |= 0; if (!call(s, 'viewport', x, y, width, height).error) s.viewport = [x, y, Math.min(width, limits.maxDimension), Math.min(height, limits.maxDimension)]; }
    scissor(x, y, width, height) { required('scissor', 4, arguments); const s = state(this); width |= 0; height |= 0; if (width < 0 || height < 0) { flag(s, GL.INVALID_VALUE); return; } x |= 0; y |= 0; if (!call(s, 'scissor', x, y, width, height).error) s.scissor = [x, y, width, height]; }
    enable(cap) { required('enable', 1, arguments); capability(state(this), cap >>> 0, true); }
    disable(cap) { required('disable', 1, arguments); capability(state(this), cap >>> 0, false); }
    isEnabled(cap) { required('isEnabled', 1, arguments); const s = state(this); cap >>>= 0; syncSize(s); if (s.lost) return false; if (cap === GL.SCISSOR_TEST) return s.scissorEnabled; if (cap === GL.DEPTH_TEST) return s.depthEnabled; if (cap === GL.BLEND) return s.blendEnabled; if (cap in rasterState(s).caps) return rasterState(s).caps[cap]; if (cap === 0x8C89 && s.version === 2) return !!s.rasterizerDiscard; flag(s, GL.INVALID_ENUM); return false; }
    blendFunc(source, destination) {
      required('blendFunc', 2, arguments); const s = state(this); source >>>= 0; destination >>>= 0;
      if (!call(s, 'blendFunc', source, destination, source, destination).error) s.blendFactors = [source, destination, source, destination];
    }
    blendFuncSeparate(srcRGB, dstRGB, srcAlpha, dstAlpha) {
      required('blendFuncSeparate', 4, arguments); const s = state(this); srcRGB >>>= 0; dstRGB >>>= 0; srcAlpha >>>= 0; dstAlpha >>>= 0;
      if (!call(s, 'blendFunc', srcRGB, dstRGB, srcAlpha, dstAlpha).error) s.blendFactors = [srcRGB, dstRGB, srcAlpha, dstAlpha];
    }
    blendEquation(equation) {
      required('blendEquation', 1, arguments); const s = state(this); equation >>>= 0;
      if (!call(s, 'blendEquation', equation, equation).error) s.blendEquations = [equation, equation];
    }
    blendEquationSeparate(rgb, alpha) {
      required('blendEquationSeparate', 2, arguments); const s = state(this); rgb >>>= 0; alpha >>>= 0;
      if (!call(s, 'blendEquation', rgb, alpha).error) s.blendEquations = [rgb, alpha];
    }
    blendColor(r, green, b, a) {
      required('blendColor', 4, arguments); const s = state(this), color = new Float32Array([+r, +green, +b, +a]);
      if (!call(s, 'blendColor', ...color).error) s.blendColor = Array.from(color, clamp);
    }
    clearColor(r, green, b, a) { required('clearColor', 4, arguments); const s = state(this), color = [+(r), +(green), +(b), +(a)]; if (!call(s, 'clearColor', ...color).error) s.clearColor = s.version === 2 || s.floatTargets ? color.map(Math.fround) : color.map(clamp); }
    clearDepth(depth) { required('clearDepth', 1, arguments); const s = state(this); depth = +(depth); if (!call(s, 'clearDepth', depth).error) s.clearDepth = clamp(depth); }
    colorMask(r, green, b, a) { required('colorMask', 4, arguments); const s = state(this), mask = [!!r, !!green, !!b, !!a]; if (!call(s, 'colorMask', ...mask).error) s.colorMask = mask; }
    depthMask(value) { required('depthMask', 1, arguments); const s = state(this); if (!call(s, 'depthMask', !!value).error) s.depthMask = !!value; }
    depthFunc(func) { required('depthFunc', 1, arguments); const s = state(this); if (!call(s, 'depthFunc', func >>> 0).error) s.depthFunc = func >>> 0; }
    frontFace(winding) { required('frontFace', 1, arguments); const s = state(this); winding >>>= 0; if (!call(s, 'frontFace', winding).error) s.frontFace = winding; }
    cullFace(mode) { required('cullFace', 1, arguments); const s = state(this); mode >>>= 0; if (!call(s, 'cullFace', mode).error) rasterState(s).cullMode = mode; }
    polygonOffset(factor, units) { required('polygonOffset', 2, arguments); const s = state(this); factor = Math.fround(+factor); units = Math.fround(+units); if (!call(s, 'polygonOffset', factor, units).error) rasterState(s).polygonOffset = [factor, units]; }
    depthRange(near, far) { required('depthRange', 2, arguments); const s = state(this); if (+near > +far) { flag(s, GL.INVALID_OPERATION); return; } near = Math.fround(Math.min(1, Math.max(0, +near))); far = Math.fround(Math.min(1, Math.max(0, +far))); if (!call(s, 'depthRange', near, far).error) rasterState(s).depthRange = [near, far]; }
    lineWidth(width) { required('lineWidth', 1, arguments); const s = state(this); width = Math.fround(+width); if (!(width > 0)) { flag(s, GL.INVALID_VALUE); return; } rasterState(s).lineWidth = width; }
    sampleCoverage(value, invert) { required('sampleCoverage', 2, arguments); const s = state(this); rasterState(s).sampleCoverage = [Math.fround(Math.min(1, Math.max(0, +value))), !!invert]; }
    clearStencil(value) { required('clearStencil', 1, arguments); const s = state(this); rasterState(s).clearStencil = value | 0; call(s, 'clearStencil', value | 0); }
    stencilFunc(func, ref, mask) { required('stencilFunc', 3, arguments); this.stencilFuncSeparate(GL.FRONT_AND_BACK, func, ref, mask); }
    stencilFuncSeparate(face, func, ref, mask) {
      required('stencilFuncSeparate', 4, arguments); const s = state(this); func >>>= 0; const faces = stencilFaces(s, face); if (!faces) return;
      if (!stencilFuncs.includes(func)) { flag(s, GL.INVALID_ENUM); return; }
      for (const f of faces) Object.assign(rasterState(s).stencil[f], { func, ref: ref | 0, mask: mask >>> 0 }); syncStencil(s);
    }
    stencilOp(fail, zfail, zpass) { required('stencilOp', 3, arguments); this.stencilOpSeparate(GL.FRONT_AND_BACK, fail, zfail, zpass); }
    stencilOpSeparate(face, fail, zfail, zpass) {
      required('stencilOpSeparate', 4, arguments); const s = state(this); const faces = stencilFaces(s, face); if (!faces) return; fail >>>= 0; zfail >>>= 0; zpass >>>= 0;
      if (![fail, zfail, zpass].every((o) => stencilOps.includes(o))) { flag(s, GL.INVALID_ENUM); return; }
      for (const f of faces) Object.assign(rasterState(s).stencil[f], { fail, zfail, zpass }); syncStencil(s);
    }
    stencilMask(mask) { required('stencilMask', 1, arguments); this.stencilMaskSeparate(GL.FRONT_AND_BACK, mask); }
    stencilMaskSeparate(face, mask) { required('stencilMaskSeparate', 2, arguments); const s = state(this); const faces = stencilFaces(s, face); if (!faces) return; for (const f of faces) rasterState(s).stencil[f].writemask = mask >>> 0; syncStencil(s); }
    clear(mask) { required('clear', 1, arguments); const s = state(this); changed(s, call(s, 'clear', mask >>> 0)); }
    drawArrays(mode, first, count) { required('drawArrays', 3, arguments); const s = state(this); first |= 0; count |= 0; if (first < 0 || count < 0) { flag(s, GL.INVALID_VALUE); return; } changed(s, call(s, 'drawArrays', mode >>> 0, first, count)); }
    drawElements(mode, count, type, byteOffset) { required('drawElements', 4, arguments); const s = state(this); count |= 0; byteOffset = offset(s, byteOffset); if (count < 0) { flag(s, GL.INVALID_VALUE); return; } if (byteOffset !== null) changed(s, call(s, 'drawElements', mode >>> 0, count, type >>> 0, byteOffset)); }
    readPixels(x, y, width, height, format, type, pixels) {
      required('readPixels', 7, arguments); const s = state(this); width |= 0; height |= 0; x |= 0; y |= 0;
      if (width < 0 || height < 0) { flag(s, GL.INVALID_VALUE); return; }
      // WebGL 2 reads integer and float buffers with their own format/type pair.
      // Unknown formats and types are INVALID_ENUM; known but unsupported pairs INVALID_OPERATION.
      const [formats, types] = readEnums[s.version === 2 ? 1 : 0];
      if (!formats.includes(format >>> 0) || !types.includes(type >>> 0)) { flag(s, GL.INVALID_ENUM); return; }
      const kind = s.version === 2 || s.floatTargets ? call(s, 'readKind').value | 0 : 0;
      const [wantFormat, wantType, View] = readCombos[kind];
      if ((format >>> 0) !== wantFormat || (type >>> 0) !== wantType) { flag(s, GL.INVALID_OPERATION); return; }
      if (pixels !== null && !ArrayBuffer.isView(pixels)) throw new TypeError('Expected an ArrayBufferView');
      if (pixels === null) { flag(s, GL.INVALID_VALUE); return; }
      if (kind === 0 ? typedName(pixels) !== 'Uint8Array' && typedName(pixels) !== 'Uint8ClampedArray' : typedName(pixels) !== View.name) { flag(s, GL.INVALID_OPERATION); return; }
      if (kind !== 0) {
        const layout = packLayout(s, width, height, 16);
        if (!layout) return;
        if (!Number.isSafeInteger(layout.length) || layout.length > pixels.byteLength) { flag(s, GL.INVALID_OPERATION); return; }
        const r = call(s, 'readPixelsWide', x, y, width, height); if (r.error) return;
        const bytes = new Uint8Array(r.value), out = new Uint8Array(pixels.buffer, pixels.byteOffset, pixels.byteLength), row = width * 16;
        const bw = call(s, 'readWidth').value, bh = call(s, 'readHeight').value;
        const first = Math.max(0, -x), last = Math.min(width, bw - x);
        for (let iy = 0; iy < height; iy++) if (y + iy >= 0 && y + iy < bh && last > first) out.set(bytes.subarray(iy * row + first * 16, iy * row + last * 16), layout.start + iy * layout.stride + first * 16);
        return;
      }
      const layout = packLayout(s, width, height);
      if (!layout) return;
      if (!Number.isSafeInteger(layout.length) || layout.length > pixels.byteLength) { flag(s, GL.INVALID_OPERATION); return; }
      const r = call(s, 'readPixels', x, y, width, height); if (r.error) return;
      const bytes = new Uint8Array(r.value), row = width * 4;
      const bw = call(s, 'readWidth').value, bh = call(s, 'readHeight').value;
      const first = Math.max(0, -x), last = Math.min(width, bw - x);
      for (let iy = 0; iy < height; iy++) if (y + iy >= 0 && y + iy < bh && last > first) {
        pixels.set(bytes.subarray(iy * row + first * 4, iy * row + last * 4), layout.start + iy * layout.stride + first * 4);
      }
    }
    createTexture() { const s = state(this), r = call(s, 'createTexture'); return r.error ? null : wrap(s, 'Texture', r.value, { bound: false }); }
    activeTexture(unit) { required('activeTexture', 1, arguments); const s = state(this); unit >>>= 0; if (!call(s, 'activeTexture', unit).error) s.activeTexture = unit - GL.TEXTURE0; }
    bindTexture(target, object) { required('bindTexture', 2, arguments); const s = state(this), t = owned(s, object, 'Texture', true); target >>>= 0; if (t && !call(s, 'bindTexture', target, t.id).error) { if (target === GL.TEXTURE_2D) s.textures[s.activeTexture] = object; else { s.texBindings = s.texBindings || {}; (s.texBindings[target] = s.texBindings[target] || [])[s.activeTexture] = object; } if (object) t.bound = true; } }
    deleteTexture(object) { required('deleteTexture', 1, arguments); const s = state(this); if (object === null) return; const t = owned(s, object, 'Texture', false, true); if (t && !t.deleted && !call(s, 'deleteTexture', t.id).error) { t.deleted = true; for (let i = 0; i < s.textures.length; i++) if (s.textures[i] === object) s.textures[i] = null; detachBoundAttachment(s, object, GL.COLOR_ATTACHMENT0); } }
    isTexture(object) { required('isTexture', 1, arguments); const s = state(this), t = objects.get(object); return !!t && t.context === s && t.kind === 'Texture' && t.bound && !t.deleted && !s.lost; }
    texParameteri(target, pname, value) { required('texParameteri', 3, arguments); call(state(this), 'texParameter', target >>> 0, pname >>> 0, value | 0); }
    texParameterf(target, pname, value) { required('texParameterf', 3, arguments); const s = state(this); value = Math.fround(+(value)); call(s, 'texParameterF', target >>> 0, pname >>> 0, value); }
    getTexParameter(target, pname) { required('getTexParameter', 2, arguments); pname >>>= 0; const r = call(state(this), 'getTexParameter', target >>> 0, pname); if (r.error) return null; return pname === 0x912F ? !!r.value : r.value; }
    generateMipmap(target) { required('generateMipmap', 1, arguments); call(state(this), 'generateMipmap', target >>> 0); }
    copyTexImage2D(target, level, internal, x, y, width, height, border) { required('copyTexImage2D', 8, arguments); call(state(this), 'copyTexImage', target >>> 0, level | 0, internal >>> 0, x | 0, y | 0, width | 0, height | 0, border | 0); }
    copyTexSubImage2D(target, level, xoff, yoff, x, y, width, height) { required('copyTexSubImage2D', 8, arguments); call(state(this), 'copyTexSubImage', target >>> 0, level | 0, xoff | 0, yoff | 0, 0, x | 0, y | 0, width | 0, height | 0); }
    texImage2D(...args) { uploadTexture(state(this), false, args); }
    texSubImage2D(...args) { uploadTexture(state(this), true, args); }
    pixelStorei(pname, value) {
      required('pixelStorei', 2, arguments); const s = state(this); pname >>>= 0;
      if (pname === GL.PACK_ALIGNMENT || pname === GL.UNPACK_ALIGNMENT) { value |= 0; if (![1, 2, 4, 8].includes(value)) { flag(s, GL.INVALID_VALUE); return; } if (pname === GL.PACK_ALIGNMENT) s.packAlignment = value; else s.unpackAlignment = value; return; }
      const unpack2 = { 0x0CF2: 'unpackRowLength', 0x0CF3: 'unpackSkipRows', 0x0CF4: 'unpackSkipPixels', 0x806E: 'unpackImageHeight', 0x806D: 'unpackSkipImages', 0x0D02: 'packRowLength', 0x0D03: 'packSkipRows', 0x0D04: 'packSkipPixels' }[pname];
      if (unpack2 && s.version === 2) { value |= 0; if (value < 0) { flag(s, GL.INVALID_VALUE); return; } s[unpack2] = value; return; }
      if (pname === GL.UNPACK_FLIP_Y_WEBGL) { s.flipY = !!value; return; } if (pname === GL.UNPACK_PREMULTIPLY_ALPHA_WEBGL) { s.unpackPremultiplied = !!value; return; }
      if (pname === GL.UNPACK_COLORSPACE_CONVERSION_WEBGL) { value >>>= 0; if (value !== GL.NONE && value !== GL.BROWSER_DEFAULT_WEBGL) { flag(s, GL.INVALID_VALUE); return; } s.unpackColorspace = value; return; }
      flag(s, GL.INVALID_ENUM);
    }
    hint(target, mode) {
      required('hint', 2, arguments); const s = state(this); target >>>= 0; mode >>>= 0;
      if (![0x1100, 0x1101, 0x1102].includes(mode)) { flag(s, GL.INVALID_ENUM); return; }
      if (target === 0x8192) { s.mipmapHint = mode; return; }
      if (target === 0x8B8B && (s.version === 2 || (s.extensions || {}).OES_standard_derivatives)) { s.derivativeHint = mode; return; }
      flag(s, GL.INVALID_ENUM);
    }
    getParameter(pname) {
      required('getParameter', 1, arguments); const s = state(this); syncSize(s); if (s.lost) return null;
      pname >>>= 0;
      const ext = s.extensions || {};
      if (pname === 0x84FF && ext.EXT_texture_filter_anisotropic) return 16;
      if (pname === 0x8B8B && (ext.OES_standard_derivatives || s.version === 2)) return s.derivativeHint || 0x1100;
      if (pname === 0x85B5 && ext.OES_vertex_array_object) return s.currentVAO || null;
      if (s.drawFramebuffer && pname >= GL.RED_BITS && pname <= GL.STENCIL_BITS) { const r = call(s, 'framebufferBits', pname); return r.error ? null : r.value; }
      switch (pname) {
        case GL.VERSION: return s.version === 2 ? 'WebGL 2.0 (RabbitHole experimental software subset)' : 'WebGL 1.0 (RabbitHole experimental software subset)';
        case GL.SHADING_LANGUAGE_VERSION: return s.version === 2 ? 'WebGL GLSL ES 3.00 (experimental subset)' : 'WebGL GLSL ES 1.0 (experimental subset)';
        // The masked strings every Chromium-family browser returns; the unmasked ones are in ANGLE's format and say what renders.
        case GL.VENDOR: return 'WebKit'; case GL.RENDERER: return 'WebKit WebGL';
        case 0x9245: case 0x9246: if (!s.debugInfo) { flag(s, GL.INVALID_ENUM); return null; } return pname === 0x9245 ? 'Google Inc. (RabbitHole)' : 'ANGLE (RabbitHole, RabbitHole Software Rasterizer, Unspecified Version)';
        case GL.SHADER_COMPILER: return true;
        case 0x85B5: if (s.version === 2) return s.currentVAO; flag(s, GL.INVALID_ENUM); return null;
        case 0x8D6B: if (s.version === 2) return 4294967294; flag(s, GL.INVALID_ENUM); return null;
        case 0x8824: case 0x8CDF: if (s.version === 2 || (s.extensions && s.extensions.WEBGL_draw_buffers)) return 4; flag(s, GL.INVALID_ENUM); return null;
        case 0x8826: case 0x8827: case 0x8828: { if (s.version !== 2 && !(s.extensions && s.extensions.WEBGL_draw_buffers)) { flag(s, GL.INVALID_ENUM); return null; } const r = call(s, 'drawBufferAt', pname - 0x8825); return r.error ? null : r.value; }
        case 0x0C02: case 0x8825: {
          if (s.version !== 2 && !(pname === 0x8825 && s.extensions && s.extensions.WEBGL_draw_buffers)) { flag(s, GL.INVALID_ENUM); return null; }
          const r = call(s, 'bufferSelection', pname === 0x0C02); return r.error ? null : r.value;
        }
        case GL.MAX_VERTEX_ATTRIBS: return limits.maxVertexAttribs;
        case GL.MAX_VIEWPORT_DIMS: return new Int32Array([limits.maxDimension, limits.maxDimension]);
        case GL.MAX_RENDERBUFFER_SIZE: case GL.MAX_TEXTURE_SIZE: return limits.maxDimension;
        case GL.MAX_TEXTURE_IMAGE_UNITS: case GL.MAX_COMBINED_TEXTURE_IMAGE_UNITS: return limits.maxTextureUnits;
        case GL.ACTIVE_TEXTURE: return GL.TEXTURE0 + s.activeTexture; case GL.TEXTURE_BINDING_2D: return s.textures[s.activeTexture] || null;
        case GL.VIEWPORT: return new Int32Array(s.viewport); case GL.SCISSOR_BOX: return new Int32Array(s.scissor);
        case GL.BLEND: return s.blendEnabled;
        case GL.BLEND_SRC_RGB: return s.blendFactors[0]; case GL.BLEND_DST_RGB: return s.blendFactors[1];
        case GL.BLEND_SRC_ALPHA: return s.blendFactors[2]; case GL.BLEND_DST_ALPHA: return s.blendFactors[3];
        case GL.BLEND_EQUATION_RGB: return s.blendEquations[0]; case GL.BLEND_EQUATION_ALPHA: return s.blendEquations[1];
        case GL.BLEND_COLOR: return new Float32Array(s.blendColor);
        case GL.SCISSOR_TEST: return s.scissorEnabled; case GL.DEPTH_TEST: return s.depthEnabled;
        case GL.COLOR_CLEAR_VALUE: return new Float32Array(s.clearColor); case GL.COLOR_WRITEMASK: return s.colorMask.slice();
        case GL.DEPTH_CLEAR_VALUE: return s.clearDepth; case GL.DEPTH_WRITEMASK: return s.depthMask; case GL.DEPTH_FUNC: return s.depthFunc;
        case GL.FRONT_FACE: return s.frontFace;
        case GL.CULL_FACE: case GL.DITHER: case GL.POLYGON_OFFSET_FILL: case GL.SAMPLE_ALPHA_TO_COVERAGE: case GL.SAMPLE_COVERAGE: case GL.STENCIL_TEST: return rasterState(s).caps[pname];
        case GL.CULL_FACE_MODE: return rasterState(s).cullMode;
        case GL.LINE_WIDTH: return rasterState(s).lineWidth;
        case GL.ALIASED_LINE_WIDTH_RANGE: return new Float32Array([1, 1]);
        case GL.ALIASED_POINT_SIZE_RANGE: return new Float32Array([1, 64]);
        case GL.DEPTH_RANGE: return new Float32Array(rasterState(s).depthRange);
        case GL.POLYGON_OFFSET_FACTOR: return rasterState(s).polygonOffset[0]; case GL.POLYGON_OFFSET_UNITS: return rasterState(s).polygonOffset[1];
        case GL.SAMPLE_COVERAGE_VALUE: return rasterState(s).sampleCoverage[0]; case GL.SAMPLE_COVERAGE_INVERT: return rasterState(s).sampleCoverage[1];
        case GL.STENCIL_CLEAR_VALUE: return rasterState(s).clearStencil;
        case GL.STENCIL_FUNC: return rasterState(s).stencil[0].func; case GL.STENCIL_REF: return rasterState(s).stencil[0].ref; case GL.STENCIL_VALUE_MASK: return rasterState(s).stencil[0].mask;
        case GL.STENCIL_FAIL: return rasterState(s).stencil[0].fail; case GL.STENCIL_PASS_DEPTH_FAIL: return rasterState(s).stencil[0].zfail; case GL.STENCIL_PASS_DEPTH_PASS: return rasterState(s).stencil[0].zpass; case GL.STENCIL_WRITEMASK: return rasterState(s).stencil[0].writemask;
        case GL.STENCIL_BACK_FUNC: return rasterState(s).stencil[1].func; case GL.STENCIL_BACK_REF: return rasterState(s).stencil[1].ref; case GL.STENCIL_BACK_VALUE_MASK: return rasterState(s).stencil[1].mask;
        case GL.STENCIL_BACK_FAIL: return rasterState(s).stencil[1].fail; case GL.STENCIL_BACK_PASS_DEPTH_FAIL: return rasterState(s).stencil[1].zfail; case GL.STENCIL_BACK_PASS_DEPTH_PASS: return rasterState(s).stencil[1].zpass; case GL.STENCIL_BACK_WRITEMASK: return rasterState(s).stencil[1].writemask;
        case GL.GENERATE_MIPMAP_HINT: return s.mipmapHint || 0x1100;
        case GL.SUBPIXEL_BITS: return 4;
        case GL.MAX_CUBE_MAP_TEXTURE_SIZE: return limits.maxDimension;
        case GL.MAX_VERTEX_TEXTURE_IMAGE_UNITS: return limits.maxTextureUnits;
        case GL.MAX_VARYING_VECTORS: return s.version === 2 ? 15 : 8;
        case GL.MAX_VERTEX_UNIFORM_VECTORS: return 256; case GL.MAX_FRAGMENT_UNIFORM_VECTORS: return 224;
        case GL.TEXTURE_BINDING_CUBE_MAP: return ((s.texBindings || {})[GL.TEXTURE_CUBE_MAP] || [])[s.activeTexture] || null;
        case GL.COMPRESSED_TEXTURE_FORMATS: return new Uint32Array(0);
        case GL.CURRENT_PROGRAM: return s.program;
        case GL.ARRAY_BUFFER_BINDING: return s.bindings[GL.ARRAY_BUFFER] || null; case GL.ELEMENT_ARRAY_BUFFER_BINDING: return s.bindings[GL.ELEMENT_ARRAY_BUFFER] || null;
        case GL.PACK_ALIGNMENT: return s.packAlignment; case GL.UNPACK_ALIGNMENT: return s.unpackAlignment;
        case 0x0CF2: case 0x0CF3: case 0x0CF4: case 0x806E: case 0x806D: case 0x0D02: case 0x0D03: case 0x0D04: if (s.version === 2) return s[{ 0x0CF2: 'unpackRowLength', 0x0CF3: 'unpackSkipRows', 0x0CF4: 'unpackSkipPixels', 0x806E: 'unpackImageHeight', 0x806D: 'unpackSkipImages', 0x0D02: 'packRowLength', 0x0D03: 'packSkipRows', 0x0D04: 'packSkipPixels' }[pname]] || 0; break;
        case GL.UNPACK_FLIP_Y_WEBGL: return s.flipY; case GL.UNPACK_PREMULTIPLY_ALPHA_WEBGL: return s.unpackPremultiplied; case GL.UNPACK_COLORSPACE_CONVERSION_WEBGL: return s.unpackColorspace;
        case GL.IMPLEMENTATION_COLOR_READ_FORMAT: case GL.IMPLEMENTATION_COLOR_READ_TYPE: {
          if (s.version === 2 ? call(s, 'checkFramebuffer', 0x8CA8).value !== GL.FRAMEBUFFER_COMPLETE || call(s, 'bufferSelection', true).value === GL.NONE : s.floatTargets && call(s, 'checkFramebuffer', GL.FRAMEBUFFER).value !== GL.FRAMEBUFFER_COMPLETE) { flag(s, GL.INVALID_OPERATION); return null; }
          const combo = readCombos[s.version === 2 || s.floatTargets ? call(s, 'readKind').value | 0 : 0];
          return pname === GL.IMPLEMENTATION_COLOR_READ_FORMAT ? combo[0] : combo[1];
        }
        case GL.RED_BITS: case GL.GREEN_BITS: case GL.BLUE_BITS: return 8; case GL.ALPHA_BITS: return s.attrs.alpha ? 8 : 0;
        case GL.DEPTH_BITS: return s.attrs.depth ? 24 : 0; case GL.STENCIL_BITS: return s.attrs.stencil ? 8 : 0; case GL.SAMPLES: case GL.SAMPLE_BUFFERS: return 0;
        case GL.FRAMEBUFFER_BINDING: return s.drawFramebuffer;
        case 0x8CAA: if (s.version === 2) return s.readFramebuffer; flag(s, GL.INVALID_ENUM); return null;
        case GL.RENDERBUFFER_BINDING: return s.renderbuffer;
        default: {
          if (s.version === 2) {
            const v2 = { 0x9247: 0, 0x8073: 2048, 0x88FF: 256, 0x80E8: 1048576, 0x80E9: 1048576, 0x8A2F: 24, 0x8A30: 16384, 0x8A34: 256, 0x8A2E: 24, 0x8A2B: 12, 0x8A2D: 12, 0x8C8A: 64, 0x8C8B: 4, 0x8C80: 4,
              0x9122: 64, 0x9125: 60, 0x8B4A: 1024, 0x8B49: 896, 0x8A31: 1024 * 4 + 16384 * 3, 0x8A33: 896 * 4 + 16384 * 3, 0x8904: -8, 0x8905: 7, 0x8D57: 4, 0x9111: 0, 0x84FD: 2, 0x8B4B: 60, 0x8B4D: 16 };
            if (pname in v2) return v2[pname];
            const tb = (t) => ((s.texBindings || {})[t] || [])[s.activeTexture] || null;
            switch (pname) {
              case 0x806A: return tb(0x806F); case 0x8C1D: return tb(0x8C1A);
              case 0x8919: return (s.samplerBindings || [])[s.activeTexture] || null;
              case 0x8F36: return s.bindings[0x8F36] || null; case 0x8F37: return s.bindings[0x8F37] || null;
              case 0x8A28: return s.bindings[0x8A11] || null; case 0x8C8F: return s.bindings[0x8C8E] || null;
              case 0x88ED: return s.bindings[0x88EB] || null; case 0x88EF: return s.bindings[0x88EC] || null;
              case 0x8E25: return s.feedback || null; case 0x8E24: return !!feedbackHolder(s).active; case 0x8E23: return !!feedbackHolder(s).paused;
              case 0x8C89: return !!s.rasterizerDiscard;
            }
          }
          flag(s, GL.INVALID_ENUM); return null;
        }
      }
    }
    getShaderPrecisionFormat(shaderType, precisionType) {
      required('getShaderPrecisionFormat', 2, arguments); const s = state(this); if (![GL.VERTEX_SHADER, GL.FRAGMENT_SHADER].includes(shaderType >>> 0) || ![GL.LOW_FLOAT, GL.MEDIUM_FLOAT, GL.HIGH_FLOAT].includes(precisionType >>> 0)) { flag(s, GL.INVALID_ENUM); return null; }
      return Object.assign(Object.create(WebGLShaderPrecisionFormat.prototype), { rangeMin: 127, rangeMax: 127, precision: 23 });
    }
    createFramebuffer() { const s = state(this), r = call(s, 'createFramebuffer'); return r.error ? null : wrap(s, 'Framebuffer', r.value, { bound: false, attachments: {} }); }
    bindFramebuffer(target, object) {
      required('bindFramebuffer', 2, arguments); const s = state(this); target >>>= 0;
      const f = owned(s, object, 'Framebuffer', true); if (!f || !framebufferTarget(s, target)) return;
      if (!call(s, 'bindFramebuffer', target, f.id).error) { if (target !== 0x8CA8) s.drawFramebuffer = object; if (target !== 0x8CA9) s.readFramebuffer = object; f.bound = true; }
    }
    deleteFramebuffer(object) {
      required('deleteFramebuffer', 1, arguments); const s = state(this); if (object === null) return;
      const f = owned(s, object, 'Framebuffer', false, true);
      if (f && !f.deleted && !call(s, 'deleteFramebuffer', f.id).error) { f.deleted = true; f.attachments = {}; if (s.drawFramebuffer === object) s.drawFramebuffer = null; if (s.readFramebuffer === object) s.readFramebuffer = null; }
    }
    isFramebuffer(object) { required('isFramebuffer', 1, arguments); const s = state(this); syncSize(s); const f = objects.get(object); return !!f && f.context === s && f.kind === 'Framebuffer' && f.bound && !f.deleted && !s.lost; }
    checkFramebufferStatus(target) { required('checkFramebufferStatus', 1, arguments); const s = state(this); target >>>= 0; if (!framebufferTarget(s, target)) return 0; const r = call(s, 'checkFramebuffer', target); return r.error ? 0 : r.value; }
    framebufferTexture2D(target, attachment, textarget, texture, level) {
      required('framebufferTexture2D', 5, arguments); const s = state(this); target >>>= 0; attachment >>>= 0; textarget >>>= 0; level |= 0;
      const t = owned(s, texture, 'Texture', true); if (!t || !framebufferTarget(s, target)) return;
      if (!call(s, 'framebufferTexture', target, attachment, textarget, t.id, level).error) setAttachment(s, target, attachment, texture);
    }
    createRenderbuffer() { const s = state(this), r = call(s, 'createRenderbuffer'); return r.error ? null : wrap(s, 'Renderbuffer', r.value, { bound: false }); }
    bindRenderbuffer(target, object) {
      required('bindRenderbuffer', 2, arguments); const s = state(this); target >>>= 0; const r = owned(s, object, 'Renderbuffer', true); if (!r) return;
      if (!call(s, 'bindRenderbuffer', target, r.id).error) { s.renderbuffer = object; r.bound = true; }
    }
    deleteRenderbuffer(object) {
      required('deleteRenderbuffer', 1, arguments); const s = state(this); if (object === null) return; const r = owned(s, object, 'Renderbuffer', false, true);
      if (r && !r.deleted && !call(s, 'deleteRenderbuffer', r.id).error) { r.deleted = true; if (s.renderbuffer === object) s.renderbuffer = null; detachBoundAttachment(s, object, GL.DEPTH_ATTACHMENT); }
    }
    isRenderbuffer(object) { required('isRenderbuffer', 1, arguments); const s = state(this); syncSize(s); const r = objects.get(object); return !!r && r.context === s && r.kind === 'Renderbuffer' && r.bound && !r.deleted && !s.lost; }
    renderbufferStorage(target, format, width, height) { required('renderbufferStorage', 4, arguments); const s = state(this); target >>>= 0; format >>>= 0; width |= 0; height |= 0; if (width < 0 || height < 0) { flag(s, GL.INVALID_VALUE); return; } call(s, 'renderbufferStorage', target, format, width, height); }
    framebufferRenderbuffer(target, attachment, rbtarget, object) {
      required('framebufferRenderbuffer', 4, arguments); const s = state(this); target >>>= 0; attachment >>>= 0; rbtarget >>>= 0;
      const r = owned(s, object, 'Renderbuffer', true); if (!r || !framebufferTarget(s, target)) return;
      if (!call(s, 'framebufferRenderbuffer', target, attachment, rbtarget, r.id).error) setAttachment(s, target, attachment, object);
    }
    getRenderbufferParameter(target, pname) { required('getRenderbufferParameter', 2, arguments); const s = state(this), r = call(s, 'renderbufferParameter', target >>> 0, pname >>> 0); return r.error ? null : r.value; }
    getFramebufferAttachmentParameter(target, attachment, pname) {
      required('getFramebufferAttachmentParameter', 3, arguments); const s = state(this); target >>>= 0; attachment >>>= 0; pname >>>= 0;
      if (!framebufferTarget(s, target)) return null; const r = call(s, 'framebufferAttachment', target, attachment, pname); if (r.error) return null;
      return pname === GL.FRAMEBUFFER_ATTACHMENT_OBJECT_NAME ? objects.get(framebufferObject(s, target)).attachments[attachment] || null : r.value;
    }
    flush() { const s = state(this); syncSize(s); if (!s.lost) N.canvasMarkDirty(s.surface); }
    finish() { const s = state(this); syncSize(s); if (!s.lost) N.canvasMarkDirty(s.surface); }
  }

  function activeInfo(s, program, index, command) {
    const p = owned(s, program, 'Program'); if (!p) return null;
    const r = call(s, command, p.id); if (r.error) return null; index >>>= 0;
    if (index >= r.value.length) { flag(s, GL.INVALID_VALUE); return null; }
    const item = r.value[index], result = Object.create(WebGLActiveInfo.prototype);
    for (const key of ['name', 'size', 'type']) defineProperty(result, key, { value: item[key], enumerable: true });
    return result;
  }
  // Typed array class a texImage `type` requires (WebGL 1 §5.14.8, WebGL 2 §5.36).
  function typedArrayOk(pixels, type) {
    const name = typedName(pixels);
    switch (type) {
      case GL.UNSIGNED_BYTE: return name === 'Uint8Array' || name === 'Uint8ClampedArray';
      case 0x1400: return name === 'Int8Array';
      case 0x1403: case 0x8363: case 0x8033: case 0x8034: case 0x140B: case 0x8D61: return name === 'Uint16Array';
      case 0x1402: return name === 'Int16Array';
      case 0x1405: case 0x8368: case 0x8C3B: case 0x8C3E: case 0x84FA: return name === 'Uint32Array';
      case 0x1404: return name === 'Int32Array';
      case GL.FLOAT: return name === 'Float32Array';
      default: return false;
    }
  }
  function unpackArgs(s) { return [s.unpackAlignment, s.unpackRowLength || 0, s.unpackImageHeight || 0, s.unpackSkipPixels || 0, s.unpackSkipRows || 0, s.unpackSkipImages || 0, !!s.flipY, !!s.unpackPremultiplied]; }
  // Destination layout of readPixels RGBA8 rows under the PACK_* parameters.
  function packLayout(s, width, height, bpp = 4) {
    const rowLength = s.version === 2 ? s.packRowLength || 0 : 0, skipPixels = s.version === 2 ? s.packSkipPixels || 0 : 0, skipRows = s.version === 2 ? s.packSkipRows || 0 : 0;
    if (skipPixels + width > (rowLength || width)) { flag(s, GL.INVALID_OPERATION); return null; }
    const row = (rowLength || width) * bpp, stride = Math.ceil(row / s.packAlignment) * s.packAlignment;
    const start = skipRows * stride + skipPixels * bpp;
    return { start, stride, length: width && height ? start + (height - 1) * stride + width * bpp : 0 };
  }
  // readPixels format, type and array type by read buffer kind (normalized, float, int, uint).
  const readEnums = [
    [[0x1908, 0x1907, 0x1906], [0x1401, 0x8363, 0x8033, 0x8034, 0x1406]],
    [[0x1908, 0x1907, 0x1906, 0x1903, 0x8227, 0x8D94, 0x8228, 0x8D98, 0x8D99, 0x1909, 0x190A], [0x1401, 0x1400, 0x1403, 0x1402, 0x1405, 0x1404, 0x140B, 0x1406, 0x8033, 0x8034, 0x8363, 0x8368, 0x8C3B, 0x8C3E]],
  ];
  const readCombos = [[0x1908, 0x1401, Uint8Array], [0x1908, 0x1406, Float32Array], [0x8D99, 0x1404, Int32Array], [0x8D99, 0x1405, Uint32Array]];
  function isSource(v) { return v !== null && typeof v === 'object' && !ArrayBuffer.isView(v) && !N.isArrayBuffer(v); }
  // Shared texImage/texSubImage 2D/3D path. `dims` is 2 or 3.
  function uploadTexture(s, sub, args, dims = 2) {
    const target = args[0] >>> 0, level = args[1] | 0;
    // texImage3D takes only 3D/array targets, texImage2D never does.
    if ((dims === 3) !== (target === 0x806F || target === 0x8C1A)) { flag(s, GL.INVALID_ENUM); return; }
    let i = 2, x = 0, y = 0, z = 0, internal = 0, width, height, depth = 1, border = 0;
    if (sub) { x = args[i++] | 0; y = args[i++] | 0; if (dims === 3) z = args[i++] | 0; } else internal = args[i++] >>> 0;
    const sizedForm = s.version === 2 || dims === 3 || args.length >= (sub ? 9 : 9);
    let source;
    if (dims === 2 && args.length === (sub ? 7 : 6)) {
      // (… format, type, source): size comes from the source.
      const format = args[i++] >>> 0, type = args[i++] >>> 0; source = args[i];
      return uploadSource(s, sub, target, level, internal, x, y, z, null, null, 1, format, type, source);
    }
    if (!sizedForm) throw new TypeError('No matching texImage2D/texSubImage2D overload');
    width = args[i++] | 0; height = args[i++] | 0; if (dims === 3) depth = args[i++] | 0; if (!sub) border = args[i++] | 0;
    const format = args[i++] >>> 0, type = args[i++] >>> 0; source = args[i++]; const srcOffset = args[i];
    if (args.length < i) throw new TypeError('Not enough arguments');
    if (width < 0 || height < 0 || depth < 0) { flag(s, GL.INVALID_VALUE); return; }
    const unpackBuffer = s.version === 2 ? s.bindings[0x88EC] : null;
    let bytes = null;
    if (unpackBuffer || typeof source === 'number') {
      // WebGL 2 §5.14.5: with a PIXEL_UNPACK_BUFFER bound only the offset overloads apply.
      if (!unpackBuffer || typeof source !== 'number') { flag(s, GL.INVALID_OPERATION); return; }
      if (s.flipY || s.unpackPremultiplied) { flag(s, GL.INVALID_OPERATION); return; }
      if (source < 0) { flag(s, GL.INVALID_VALUE); return; }
      const b = objects.get(unpackBuffer), off = Math.floor(source);
      if (!b || off > b.size) { flag(s, GL.INVALID_OPERATION); return; }
      const r = call(s, 'getBufferSubData', 0x88EC, off, b.size - off); if (r.error) return;
      bytes = new Uint8Array(r.value);
    } else if (isSource(source)) return uploadSource(s, sub, target, level, internal, x, y, z, width, height, depth, format, type, source, border);
    else if (source != null) {
      if (!ArrayBuffer.isView(source)) throw new TypeError('Expected an ArrayBufferView');
      if (!typedArrayOk(source, type)) { flag(s, GL.INVALID_OPERATION); return; }
      let view = dataView(source);
      if (srcOffset !== undefined) {
        const off = (srcOffset >>> 0) * (source.BYTES_PER_ELEMENT || 1);
        if (off > view.byteLength) { flag(s, GL.INVALID_OPERATION); return; } // too little data, as for a short view
        view = view.subarray(off);
      }
      if (dims === 3 && (s.flipY || s.unpackPremultiplied)) { flag(s, GL.INVALID_OPERATION); return; }
      bytes = view;
    } else if (sub) { throw new TypeError('Expected pixel data'); }
    if (bytes && unpackBuffer && dims === 3 && (s.flipY || s.unpackPremultiplied)) { flag(s, GL.INVALID_OPERATION); return; }
    if (sub) call(s, dims === 3 ? 'texSubImage3' : 'texSubImageX', target, level, x, y, z, width, height, depth, format, type, bytes, ...unpackArgs(s));
    else call(s, 'texImageX', target, level, internal, width, height, depth, border, format, type, bytes, ...unpackArgs(s));
  }
  function uploadSource(s, sub, target, level, internal, x, y, z, width, height, depth, format, type, source, border = 0) {
    // (A canvas element may have been resized since its context last looked.)
    if (typeof HTMLCanvasElementC === 'function' && source instanceof HTMLCanvasElementC) N.canvasRefresh(source);
    // The native side resolves the source and checks its origin in the call
    // that hands the pixels over. A texture can be read back: nothing of
    // another origin goes in.
    let image = N.canvasSourceRead(source);
    if (image === true) image = source;
    if (image === 'tainted') throw new g.DOMException('The image source is cross-origin and may not be loaded into a texture.', 'SecurityError');
    if (image === 'closed') throw new g.DOMException('The image source is detached.', 'InvalidStateError');
    if (image === false) throw new TypeError('The provided value is not a TexImageSource.');
    if (!image) { flag(s, GL.INVALID_VALUE); return; }
    const bitmap = !!image.bitmap;
    if (source.colorSpace && source.colorSpace !== 'srgb' && s.unpackColorspace !== GL.NONE) { flag(s, GL.INVALID_OPERATION); return; }
    if (border !== 0) { flag(s, GL.INVALID_VALUE); return; }
    const w = width === null ? image.width : width, h = height === null ? image.height : height;
    if (w > limits.maxDimension || h > limits.maxDimension || w * h * depth > limits.maxPixels) { flag(s, GL.OUT_OF_MEMORY); return; }
    // UNPACK_FLIP_Y_WEBGL flips the whole source first; the w×(h·depth) rectangle at
    // UNPACK_SKIP_PIXELS/ROWS is then taken from the flipped image (WebGL 2 §5.35).
    // An ImageBitmap ignores the unpack flags and carries its own premultiplyAlpha choice.
    const flip = !bitmap && !!s.flipY, premult = bitmap ? image.premultiply : !!s.unpackPremultiplied;
    const sx = s.unpackSkipPixels || 0, sy = s.unpackSkipRows || 0, rows = h * depth;
    // Slice z of a 3D upload starts UNPACK_IMAGE_HEIGHT (default: h) rows after slice z-1.
    const sliceRows = (target === 0x806F || target === 0x8C1A) && s.unpackImageHeight ? s.unpackImageHeight : h;
    // (The native side hands a buffer; the page's own ImageData has a view.)
    let data = ArrayBuffer.isView(image.data) ? image.data : new Uint8Array(image.data), flipped = false;
    const pixels = data;
    // (Slices of a flipped 3D upload come from the flipped whole image, so they are cut here too.)
    if (w !== image.width || rows !== image.height || sx || sy || sliceRows !== h || (flip && depth > 1)) {
      data = new Uint8Array(w * rows * 4);
      for (let r = 0; r < rows; r++) {
        const fy = sy + Math.floor(r / h) * sliceRows + r % h; if (fy >= image.height) continue;
        const iy = flip ? image.height - 1 - fy : fy;
        for (let c = 0; c < w; c++) {
          const ix = sx + c; if (ix >= image.width) continue;
          const from = (iy * image.width + ix) * 4, to = (r * w + c) * 4;
          for (let k = 0; k < 4; k++) data[to + k] = pixels[from + k];
        }
      }
      flipped = flip;
    }
    if (sub) call(s, 'texSubImageDom', target, level, x, y, z, w, h, depth, format, type, data, flip && !flipped, premult);
    else call(s, 'texImageDom', target, level, internal, format, type, w, h, depth, data, flip && !flipped, premult);
  }

  // Fixed-function state that only JS reports (the native side mirrors what it renders with).
  function rasterState(s) {
    return s.raster || (s.raster = {
      caps: { [GL.CULL_FACE]: false, [GL.DITHER]: true, [GL.POLYGON_OFFSET_FILL]: false, [GL.SAMPLE_ALPHA_TO_COVERAGE]: false, [GL.SAMPLE_COVERAGE]: false, [GL.STENCIL_TEST]: false },
      cullMode: GL.BACK, lineWidth: 1, depthRange: [0, 1], polygonOffset: [0, 0], sampleCoverage: [1, false],
      stencil: [{ func: GL.ALWAYS, ref: 0, mask: 0xFFFFFFFF, fail: GL.KEEP, zfail: GL.KEEP, zpass: GL.KEEP, writemask: 0xFFFFFFFF }, { func: GL.ALWAYS, ref: 0, mask: 0xFFFFFFFF, fail: GL.KEEP, zfail: GL.KEEP, zpass: GL.KEEP, writemask: 0xFFFFFFFF }],
      clearStencil: 0,
    });
  }
  function stencilFaces(s, face) { face >>>= 0; if (face === GL.FRONT) return [0]; if (face === GL.BACK) return [1]; if (face === GL.FRONT_AND_BACK) return [0, 1]; flag(s, GL.INVALID_ENUM); return null; }
  function syncStencil(s) { const st = rasterState(s).stencil; call(s, 'stencilState', ...[0, 1].flatMap((i) => [st[i].func, st[i].ref, st[i].mask >>> 0, st[i].fail, st[i].zfail, st[i].zpass, st[i].writemask >>> 0])); }
  const stencilFuncs = [GL.NEVER, GL.LESS, GL.EQUAL, GL.LEQUAL, GL.GREATER, GL.NOTEQUAL, GL.GEQUAL, GL.ALWAYS];
  const stencilOps = [GL.ZERO, GL.KEEP, GL.REPLACE, GL.INCR, GL.DECR, GL.INVERT, GL.INCR_WRAP, GL.DECR_WRAP];
  function capability(s, cap, enabled) {
    if (cap === GL.SCISSOR_TEST) { if (!call(s, 'enableScissor', enabled).error) s.scissorEnabled = enabled; return; }
    if (cap === GL.BLEND) { if (!call(s, 'enableBlend', enabled).error) s.blendEnabled = enabled; return; }
    if (cap === 0x8C89 && s.version === 2) { if (!call(s, 'rasterizerDiscard', enabled).error) s.rasterizerDiscard = enabled; return; }
    if (cap === GL.DEPTH_TEST) { if (!call(s, 'enableDepth', enabled).error) s.depthEnabled = enabled; return; }
    const st = rasterState(s);
    if (cap === GL.CULL_FACE) { if (!call(s, 'enableCull', enabled).error) st.caps[cap] = enabled; return; }
    if (cap === GL.POLYGON_OFFSET_FILL) { if (!call(s, 'enablePolygonOffset', enabled).error) st.caps[cap] = enabled; return; }
    if (cap === GL.STENCIL_TEST) { if (!call(s, 'enableStencil', enabled).error) st.caps[cap] = enabled; return; }
    if ([GL.DITHER, GL.SAMPLE_ALPHA_TO_COVERAGE, GL.SAMPLE_COVERAGE].includes(cap)) { st.caps[cap] = enabled; return; }
    flag(s, GL.INVALID_ENUM);
  }
  for (let size = 1; size <= 4; size++) {
    hidden(WebGLRenderingContext.prototype, 'vertexAttrib' + size + 'f', function (location, ...values) {
      required('vertexAttrib' + size + 'f', size + 1, arguments); const s = state(this), i = index(s, location); if (i === null) return; const v = [0, 0, 0, 1]; for (let j = 0; j < size; j++) v[j] = +(values[j]); if (!call(s, 'attrib', i, ...v).error) { s.attribs[i].current = v; s.attribs[i].currentKind = null; }
    });
    hidden(WebGLRenderingContext.prototype, 'vertexAttrib' + size + 'fv', function (location, values) {
      required('vertexAttrib' + size + 'fv', 2, arguments); const s = state(this), i = index(s, location); if (i === null) return; values = floats(values); if (values.length < size) { flag(s, GL.INVALID_VALUE); return; } const v = [0, 0, 0, 1]; for (let j = 0; j < size; j++) v[j] = values[j]; if (!call(s, 'attrib', i, ...v).error) { s.attribs[i].current = v; s.attribs[i].currentKind = null; }
    });
  }
  // These operations are deliberately unavailable until their rendering
  // semantics exist. Libraries get an observable GL error, never fake IDs.
  // No compressed texture format is exposed, so every format is an unknown enum.
  for (const [name, n] of [['compressedTexImage2D', 7], ['compressedTexSubImage2D', 8]]) hidden(WebGLRenderingContext.prototype, name, function () { required(name, n, arguments); flag(state(this), GL.INVALID_ENUM); });
  for (const [name, value] of entries(GL)) {
    defineProperty(WebGLRenderingContext, name, { value, enumerable: true });
    defineProperty(WebGLRenderingContext.prototype, name, { value, enumerable: true });
  }
  class WebGL2RenderingContext { constructor() { illegal(); }
    readBuffer(selection) {
      required('readBuffer', 1, arguments); const s = state(this); if (s.version !== 2) throw new TypeError('Illegal invocation');
      call(s, 'readBuffer', selection >>> 0);
    }
    drawBuffers(buffers) {
      required('drawBuffers', 1, arguments); const s = state(this); if (s.version !== 2) throw new TypeError('Illegal invocation');
      if (buffers === null || (typeof buffers !== 'object' && typeof buffers !== 'function')) throw new TypeError('buffers must be iterable');
      const list = []; for (const value of buffers) list.push(value >>> 0);
      if (list.length > 4) { flag(s, GL.INVALID_VALUE); return; }
      call(s, 'drawBuffers', list.length, ...list.concat([0, 0, 0, 0]).slice(0, 4));
    }
    blitFramebuffer(srcX0, srcY0, srcX1, srcY1, dstX0, dstY0, dstX1, dstY1, mask, filter) {
      required('blitFramebuffer', 10, arguments); const s = state(this); if (s.version !== 2) throw new TypeError('Illegal invocation');
      srcX0 |= 0; srcY0 |= 0; srcX1 |= 0; srcY1 |= 0; dstX0 |= 0; dstY0 |= 0; dstX1 |= 0; dstY1 |= 0; mask >>>= 0; filter >>>= 0;
      changed(s, call(s, 'blitFramebuffer', srcX0, srcY0, srcX1, srcY1, dstX0, dstY0, dstX1, dstY1, mask, filter));
    }
    vertexAttribDivisor(location, divisor) {
      required('vertexAttribDivisor', 2, arguments); const s = state(this); if (s.version !== 2 && !s.viaExtension) throw new TypeError('Illegal invocation'); location >>>= 0; divisor >>>= 0; const i = index(s, location);
      if (i !== null && !call(s, 'attribDivisor', i, divisor).error) s.attribs[i].divisor = divisor;
    }
    drawArraysInstanced(mode, first, count, instances) {
      required('drawArraysInstanced', 4, arguments); const s = state(this); if (s.version !== 2 && !s.viaExtension) throw new TypeError('Illegal invocation'); mode >>>= 0; first |= 0; count |= 0; instances |= 0;
      if (first < 0 || count < 0 || instances < 0) { flag(s, GL.INVALID_VALUE); return; }
      changed(s, call(s, 'drawArraysInstanced', mode, first, count, instances));
    }
    drawElementsInstanced(mode, count, type, byteOffset, instances) {
      required('drawElementsInstanced', 5, arguments); const s = state(this); if (s.version !== 2 && !s.viaExtension) throw new TypeError('Illegal invocation'); mode >>>= 0; count |= 0; type >>>= 0; byteOffset = +byteOffset; instances |= 0; byteOffset = offset(s, byteOffset);
      if (count < 0 || instances < 0) { flag(s, GL.INVALID_VALUE); return; }
      if (byteOffset !== null) changed(s, call(s, 'drawElementsInstanced', mode, count, type, byteOffset, instances));
    }
    createVertexArray() { const s = state(this); if (s.version !== 2 && !s.viaExtension) throw new TypeError('Illegal invocation'); const r = call(s, 'createVertexArray'); return r.error ? null : wrap(s, 'VertexArrayObject', r.value, { bound: false, element: null, attribs: freshAttributes() }); }
    bindVertexArray(object) {
      required('bindVertexArray', 1, arguments); const s = state(this); if (s.version !== 2 && !s.viaExtension) throw new TypeError('Illegal invocation'); const v = owned(s, object, 'VertexArrayObject', true); if (!v || call(s, 'bindVertexArray', v.id).error) return;
      const old = s.currentVAO ? objects.get(s.currentVAO) : s.defaultVAO;
      old.element = s.bindings[GL.ELEMENT_ARRAY_BUFFER] || null; old.attribs = s.attribs;
      const next = object ? v : s.defaultVAO, constants = s.attribs.map(a => a.current);
      s.attribs = next.attribs; for (let i = 0; i < constants.length; i++) s.attribs[i].current = constants[i];
      s.bindings[GL.ELEMENT_ARRAY_BUFFER] = next.element; s.currentVAO = object; if (object) v.bound = true;
    }
    deleteVertexArray(object) {
      required('deleteVertexArray', 1, arguments); const s = state(this); if (s.version !== 2 && !s.viaExtension) throw new TypeError('Illegal invocation'); if (object === null) return;
      const v = owned(s, object, 'VertexArrayObject', false, true); if (!v || v.deleted) return;
      if (!call(s, 'deleteVertexArray', v.id).error) { if (s.currentVAO === object) WebGL2RenderingContext.prototype.bindVertexArray.call(this, null); v.deleted = true; }
    }
    isVertexArray(object) { required('isVertexArray', 1, arguments); const s = state(this); if (s.version !== 2 && !s.viaExtension) throw new TypeError('Illegal invocation'); const v = objects.get(object); return !!v && v.context === s && v.kind === 'VertexArrayObject' && !v.deleted && !s.lost && !!call(s, 'isVertexArray', v.id).value; }
  }
  function freshAttributes() { return Array.from({ length: limits.maxVertexAttribs }, () => ({ enabled: false, buffer: null, size: 4, type: GL.FLOAT, normalized: false, stride: 0, offset: 0, divisor: 0, current: [0, 0, 0, 1] })); }
  // These interfaces implement separate WebIDL mixins; WebGL2 is not a WebGL1 subclass.
  for (const key of ownKeys(WebGLRenderingContext.prototype)) if (key !== 'constructor') defineProperty(WebGL2RenderingContext.prototype, key, getOwnPropertyDescriptor(WebGLRenderingContext.prototype, key));
  // WebGL2 adds source/destination-offset overloads; reject these until implemented.
  for (const [name, maxArgs] of entries({ bufferData: 5, bufferSubData: 5, readPixels: 8, texImage2D: 10, texSubImage2D: 10, uniform1fv: 4, uniform2fv: 4, uniform3fv: 4, uniform4fv: 4, uniform1iv: 4, uniform2iv: 4, uniform3iv: 4, uniform4iv: 4, uniformMatrix2fv: 5, uniformMatrix3fv: 5, uniformMatrix4fv: 5 })) {
    const base = WebGL2RenderingContext.prototype[name];
    hidden(WebGL2RenderingContext.prototype, name, function (...args) { const s = state(this); if (s.version !== 2) throw new TypeError('Illegal invocation'); if (args.length > maxArgs) { flag(s, GL.INVALID_OPERATION); return null; } return base.apply(this, args); });
  }
  {
    // WebGL 2 element-offset overloads: srcOffset/length count elements of the view.
    const P2 = WebGL2RenderingContext.prototype;
    const elements = (s, src, srcOffset, length) => {
      if (!ArrayBuffer.isView(src)) throw new TypeError('Expected an ArrayBufferView');
      const unit = src.BYTES_PER_ELEMENT || 1, count = Math.floor(src.byteLength / unit), off = srcOffset >>> 0;
      const len = length === undefined || (length >>> 0) === 0 ? count - off : length >>> 0;
      if (off > count || off + len > count) { flag(s, GL.INVALID_VALUE); return null; }
      return new Uint8Array(src.buffer, src.byteOffset + off * unit, len * unit);
    };
    const bufferData = P2.bufferData, bufferSubData = P2.bufferSubData, readPixels = P2.readPixels;
    hidden(P2, 'bufferData', function (target, data, usage, srcOffset, length) {
      if (arguments.length <= 3) return bufferData.apply(this, arguments);
      const v = elements(state(this), data, srcOffset, length); if (v) bufferData.call(this, target, v, usage);
    });
    hidden(P2, 'bufferSubData', function (target, dstByteOffset, data, srcOffset, length) {
      if (arguments.length <= 3) return bufferSubData.apply(this, arguments);
      const v = elements(state(this), data, srcOffset, length); if (v) bufferSubData.call(this, target, dstByteOffset, v);
    });
    hidden(P2, 'readPixels', function (x, y, width, height, format, type, dst, dstOffset) {
      required('readPixels', 7, arguments); const s = state(this), packBuffer = s.bindings[0x88EB];
      if (packBuffer || typeof dst === 'number') {
        if (!packBuffer || typeof dst !== 'number') { flag(s, GL.INVALID_OPERATION); return; }
        if (dst < 0) { flag(s, GL.INVALID_VALUE); return; }
        const [formats, types] = readEnums[1];
        if (!formats.includes(format >>> 0) || !types.includes(type >>> 0)) { flag(s, GL.INVALID_ENUM); return; }
        if ((format >>> 0) !== GL.RGBA || (type >>> 0) !== GL.UNSIGNED_BYTE) { flag(s, GL.INVALID_OPERATION); return; }
        const layout = packLayout(s, width | 0, height | 0); if (!layout) return;
        const b = objects.get(packBuffer), off = Math.floor(dst);
        if (!b || off + layout.length > b.size) { flag(s, GL.INVALID_OPERATION); return; }
        const old = call(s, 'getBufferSubData', 0x88EB, off, layout.length); if (old.error) return;
        const tmp = new Uint8Array(old.value);
        readPixels.call(this, x, y, width, height, format, type, tmp);
        // tmp starts as the buffer's bytes, so pixels readPixels leaves alone stay unchanged.
        call(s, 'bufferSubData', 0x88EB, off, tmp);
        return;
      }
      if (arguments.length <= 7 || dst === null || !ArrayBuffer.isView(dst)) return readPixels.call(this, x, y, width, height, format, type, dst);
      const unit = dst.BYTES_PER_ELEMENT || 1, off = dstOffset >>> 0;
      if (off * unit > dst.byteLength) { flag(s, GL.INVALID_VALUE); return; }
      readPixels.call(this, x, y, width, height, format, type, new dst.constructor(dst.buffer, dst.byteOffset + off * unit, Math.floor((dst.byteLength - off * unit) / unit)));
    });
  }
  for (const [name, value] of entries({ ...GL, READ_BUFFER: 3074, UNPACK_ROW_LENGTH: 3314, UNPACK_SKIP_ROWS: 3315, UNPACK_SKIP_PIXELS: 3316, PACK_ROW_LENGTH: 3330, PACK_SKIP_ROWS: 3331, PACK_SKIP_PIXELS: 3332, COLOR: 6144, DEPTH: 6145, STENCIL: 6146, RED: 6403, RGB8: 32849, RGB10_A2: 32857, TEXTURE_BINDING_3D: 32874, UNPACK_SKIP_IMAGES: 32877, UNPACK_IMAGE_HEIGHT: 32878, TEXTURE_3D: 32879, TEXTURE_WRAP_R: 32882, MAX_3D_TEXTURE_SIZE: 32883, UNSIGNED_INT_2_10_10_10_REV: 33640, MAX_ELEMENTS_VERTICES: 33000, MAX_ELEMENTS_INDICES: 33001, TEXTURE_MIN_LOD: 33082, TEXTURE_MAX_LOD: 33083, TEXTURE_BASE_LEVEL: 33084, TEXTURE_MAX_LEVEL: 33085, MIN: 32775, MAX: 32776, DEPTH_COMPONENT24: 33190, MAX_TEXTURE_LOD_BIAS: 34045, TEXTURE_COMPARE_MODE: 34892, TEXTURE_COMPARE_FUNC: 34893, CURRENT_QUERY: 34917, QUERY_RESULT: 34918, QUERY_RESULT_AVAILABLE: 34919, STREAM_READ: 35041, STREAM_COPY: 35042, STATIC_READ: 35045, STATIC_COPY: 35046, DYNAMIC_READ: 35049, DYNAMIC_COPY: 35050, MAX_DRAW_BUFFERS: 34852, DRAW_BUFFER0: 34853, DRAW_BUFFER1: 34854, DRAW_BUFFER2: 34855, DRAW_BUFFER3: 34856, DRAW_BUFFER4: 34857, DRAW_BUFFER5: 34858, DRAW_BUFFER6: 34859, DRAW_BUFFER7: 34860, DRAW_BUFFER8: 34861, DRAW_BUFFER9: 34862, DRAW_BUFFER10: 34863, DRAW_BUFFER11: 34864, DRAW_BUFFER12: 34865, DRAW_BUFFER13: 34866, DRAW_BUFFER14: 34867, DRAW_BUFFER15: 34868, MAX_FRAGMENT_UNIFORM_COMPONENTS: 35657, MAX_VERTEX_UNIFORM_COMPONENTS: 35658, SAMPLER_3D: 35679, SAMPLER_2D_SHADOW: 35682, FRAGMENT_SHADER_DERIVATIVE_HINT: 35723, PIXEL_PACK_BUFFER: 35051, PIXEL_UNPACK_BUFFER: 35052, PIXEL_PACK_BUFFER_BINDING: 35053, PIXEL_UNPACK_BUFFER_BINDING: 35055, FLOAT_MAT2x3: 35685, FLOAT_MAT2x4: 35686, FLOAT_MAT3x2: 35687, FLOAT_MAT3x4: 35688, FLOAT_MAT4x2: 35689, FLOAT_MAT4x3: 35690, SRGB: 35904, SRGB8: 35905, SRGB8_ALPHA8: 35907, COMPARE_REF_TO_TEXTURE: 34894, RGBA32F: 34836, RGB32F: 34837, RGBA16F: 34842, RGB16F: 34843, VERTEX_ATTRIB_ARRAY_INTEGER: 35069, MAX_ARRAY_TEXTURE_LAYERS: 35071, MIN_PROGRAM_TEXEL_OFFSET: 35076, MAX_PROGRAM_TEXEL_OFFSET: 35077, MAX_VARYING_COMPONENTS: 35659, TEXTURE_2D_ARRAY: 35866, TEXTURE_BINDING_2D_ARRAY: 35869, R11F_G11F_B10F: 35898, UNSIGNED_INT_10F_11F_11F_REV: 35899, RGB9_E5: 35901, UNSIGNED_INT_5_9_9_9_REV: 35902, TRANSFORM_FEEDBACK_BUFFER_MODE: 35967, MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS: 35968, TRANSFORM_FEEDBACK_VARYINGS: 35971, TRANSFORM_FEEDBACK_BUFFER_START: 35972, TRANSFORM_FEEDBACK_BUFFER_SIZE: 35973, TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN: 35976, RASTERIZER_DISCARD: 35977, MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS: 35978, MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS: 35979, INTERLEAVED_ATTRIBS: 35980, SEPARATE_ATTRIBS: 35981, TRANSFORM_FEEDBACK_BUFFER: 35982, TRANSFORM_FEEDBACK_BUFFER_BINDING: 35983, RGBA32UI: 36208, RGB32UI: 36209, RGBA16UI: 36214, RGB16UI: 36215, RGBA8UI: 36220, RGB8UI: 36221, RGBA32I: 36226, RGB32I: 36227, RGBA16I: 36232, RGB16I: 36233, RGBA8I: 36238, RGB8I: 36239, RED_INTEGER: 36244, RGB_INTEGER: 36248, RGBA_INTEGER: 36249, SAMPLER_2D_ARRAY: 36289, SAMPLER_2D_ARRAY_SHADOW: 36292, SAMPLER_CUBE_SHADOW: 36293, UNSIGNED_INT_VEC2: 36294, UNSIGNED_INT_VEC3: 36295, UNSIGNED_INT_VEC4: 36296, INT_SAMPLER_2D: 36298, INT_SAMPLER_3D: 36299, INT_SAMPLER_CUBE: 36300, INT_SAMPLER_2D_ARRAY: 36303, UNSIGNED_INT_SAMPLER_2D: 36306, UNSIGNED_INT_SAMPLER_3D: 36307, UNSIGNED_INT_SAMPLER_CUBE: 36308, UNSIGNED_INT_SAMPLER_2D_ARRAY: 36311, DEPTH_COMPONENT32F: 36012, DEPTH32F_STENCIL8: 36013, FLOAT_32_UNSIGNED_INT_24_8_REV: 36269, FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING: 33296, FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE: 33297, FRAMEBUFFER_ATTACHMENT_RED_SIZE: 33298, FRAMEBUFFER_ATTACHMENT_GREEN_SIZE: 33299, FRAMEBUFFER_ATTACHMENT_BLUE_SIZE: 33300, FRAMEBUFFER_ATTACHMENT_ALPHA_SIZE: 33301, FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE: 33302, FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE: 33303, FRAMEBUFFER_DEFAULT: 33304, UNSIGNED_INT_24_8: 34042, DEPTH24_STENCIL8: 35056, UNSIGNED_NORMALIZED: 35863, DRAW_FRAMEBUFFER_BINDING: 36006, READ_FRAMEBUFFER: 36008, DRAW_FRAMEBUFFER: 36009, READ_FRAMEBUFFER_BINDING: 36010, RENDERBUFFER_SAMPLES: 36011, FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER: 36052, MAX_COLOR_ATTACHMENTS: 36063, COLOR_ATTACHMENT1: 36065, COLOR_ATTACHMENT2: 36066, COLOR_ATTACHMENT3: 36067, COLOR_ATTACHMENT4: 36068, COLOR_ATTACHMENT5: 36069, COLOR_ATTACHMENT6: 36070, COLOR_ATTACHMENT7: 36071, COLOR_ATTACHMENT8: 36072, COLOR_ATTACHMENT9: 36073, COLOR_ATTACHMENT10: 36074, COLOR_ATTACHMENT11: 36075, COLOR_ATTACHMENT12: 36076, COLOR_ATTACHMENT13: 36077, COLOR_ATTACHMENT14: 36078, COLOR_ATTACHMENT15: 36079, FRAMEBUFFER_INCOMPLETE_MULTISAMPLE: 36182, MAX_SAMPLES: 36183, HALF_FLOAT: 5131, RG: 33319, RG_INTEGER: 33320, R8: 33321, RG8: 33323, R16F: 33325, R32F: 33326, RG16F: 33327, RG32F: 33328, R8I: 33329, R8UI: 33330, R16I: 33331, R16UI: 33332, R32I: 33333, R32UI: 33334, RG8I: 33335, RG8UI: 33336, RG16I: 33337, RG16UI: 33338, RG32I: 33339, RG32UI: 33340, VERTEX_ARRAY_BINDING: 34229, R8_SNORM: 36756, RG8_SNORM: 36757, RGB8_SNORM: 36758, RGBA8_SNORM: 36759, SIGNED_NORMALIZED: 36764, COPY_READ_BUFFER: 36662, COPY_WRITE_BUFFER: 36663, COPY_READ_BUFFER_BINDING: 36662, COPY_WRITE_BUFFER_BINDING: 36663, UNIFORM_BUFFER: 35345, UNIFORM_BUFFER_BINDING: 35368, UNIFORM_BUFFER_START: 35369, UNIFORM_BUFFER_SIZE: 35370, MAX_VERTEX_UNIFORM_BLOCKS: 35371, MAX_FRAGMENT_UNIFORM_BLOCKS: 35373, MAX_COMBINED_UNIFORM_BLOCKS: 35374, MAX_UNIFORM_BUFFER_BINDINGS: 35375, MAX_UNIFORM_BLOCK_SIZE: 35376, MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS: 35377, MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS: 35379, UNIFORM_BUFFER_OFFSET_ALIGNMENT: 35380, ACTIVE_UNIFORM_BLOCKS: 35382, UNIFORM_TYPE: 35383, UNIFORM_SIZE: 35384, UNIFORM_BLOCK_INDEX: 35386, UNIFORM_OFFSET: 35387, UNIFORM_ARRAY_STRIDE: 35388, UNIFORM_MATRIX_STRIDE: 35389, UNIFORM_IS_ROW_MAJOR: 35390, UNIFORM_BLOCK_BINDING: 35391, UNIFORM_BLOCK_DATA_SIZE: 35392, UNIFORM_BLOCK_ACTIVE_UNIFORMS: 35394, UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES: 35395, UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER: 35396, UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER: 35398, INVALID_INDEX: 4294967295, MAX_VERTEX_OUTPUT_COMPONENTS: 37154, MAX_FRAGMENT_INPUT_COMPONENTS: 37157, MAX_SERVER_WAIT_TIMEOUT: 37137, OBJECT_TYPE: 37138, SYNC_CONDITION: 37139, SYNC_STATUS: 37140, SYNC_FLAGS: 37141, SYNC_FENCE: 37142, SYNC_GPU_COMMANDS_COMPLETE: 37143, UNSIGNALED: 37144, SIGNALED: 37145, ALREADY_SIGNALED: 37146, TIMEOUT_EXPIRED: 37147, CONDITION_SATISFIED: 37148, WAIT_FAILED: 37149, SYNC_FLUSH_COMMANDS_BIT: 1, VERTEX_ATTRIB_ARRAY_DIVISOR: 35070, ANY_SAMPLES_PASSED: 35887, ANY_SAMPLES_PASSED_CONSERVATIVE: 36202, SAMPLER_BINDING: 35097, RGB10_A2UI: 36975, INT_2_10_10_10_REV: 36255, TRANSFORM_FEEDBACK: 36386, TRANSFORM_FEEDBACK_PAUSED: 36387, TRANSFORM_FEEDBACK_ACTIVE: 36388, TRANSFORM_FEEDBACK_BINDING: 36389, TEXTURE_IMMUTABLE_FORMAT: 37167, MAX_ELEMENT_INDEX: 36203, TEXTURE_IMMUTABLE_LEVELS: 33503, MAX_CLIENT_WAIT_TIMEOUT_WEBGL: 37447, TIMEOUT_IGNORED: -1 })) { defineProperty(WebGL2RenderingContext, name, { value, enumerable: true }); if (!(name in WebGL2RenderingContext.prototype)) defineProperty(WebGL2RenderingContext.prototype, name, { value, enumerable: true }); }
  for (const name of ['compressedTexImage3D', 'compressedTexSubImage3D', 'uniform1ui', 'uniform2ui', 'uniform3ui', 'uniform4ui', 'uniform1uiv', 'uniform2uiv', 'uniform3uiv', 'uniform4uiv', 'uniformMatrix2x3fv', 'uniformMatrix3x2fv', 'uniformMatrix2x4fv', 'uniformMatrix4x2fv', 'uniformMatrix3x4fv', 'uniformMatrix4x3fv']) hidden(WebGL2RenderingContext.prototype, name, function () { const s = state(this); if (s.version !== 2) throw new TypeError('Illegal invocation'); flag(s, GL.INVALID_OPERATION); return null; });
  for (const [name, n] of [['compressedTexImage3D', 8], ['compressedTexSubImage3D', 10]]) hidden(WebGL2RenderingContext.prototype, name, function () { const s = state(this); if (s.version !== 2) throw new TypeError('Illegal invocation'); required(name, n, arguments); flag(s, GL.INVALID_ENUM); });
  {
    const gl2 = (name, fn) => hidden(WebGL2RenderingContext.prototype, name, function (...args) { const s = state(this); if (s.version !== 2) throw new TypeError('Illegal invocation'); return fn(s, ...args); });
    gl2('vertexAttribIPointer', (s, location, size, type, stride, byteOffset) => {
      const i = index(s, location); if (i === null) return; size |= 0; stride |= 0; byteOffset = offset(s, byteOffset); if (byteOffset === null) return;
      if (size < 1 || size > 4 || stride < 0 || stride > 255) { flag(s, GL.INVALID_VALUE); return; }
      if (!call(s, 'attribIPointer', i, size, type >>> 0, stride, byteOffset).error) Object.assign(s.attribs[i], { size, type: type >>> 0, normalized: false, integer: true, stride, offset: byteOffset, buffer: s.bindings[GL.ARRAY_BUFFER] || null });
    });
    // Integer current values are reported back as Int32Array/Uint32Array.
    const attribInt = (s, i, x, y, z, w, signed) => { if (!call(s, 'attribI', i, x, y, z, w, signed).error) { s.attribs[i].current = [x, y, z, w]; s.attribs[i].currentKind = signed ? 'i' : 'u'; } };
    gl2('vertexAttribI4i', (s, location, x, y, z, w) => { const i = index(s, location); if (i !== null) attribInt(s, i, x | 0, y | 0, z | 0, w | 0, true); });
    gl2('vertexAttribI4ui', (s, location, x, y, z, w) => { const i = index(s, location); if (i !== null) attribInt(s, i, x >>> 0, y >>> 0, z >>> 0, w >>> 0, false); });
    gl2('vertexAttribI4iv', (s, location, v) => { const i = index(s, location); const a = Array.from(v); if (a.length < 4) { flag(s, GL.INVALID_VALUE); return; } if (i !== null) attribInt(s, i, a[0] | 0, a[1] | 0, a[2] | 0, a[3] | 0, true); });
    gl2('vertexAttribI4uiv', (s, location, v) => { const i = index(s, location); const a = Array.from(v); if (a.length < 4) { flag(s, GL.INVALID_VALUE); return; } if (i !== null) attribInt(s, i, a[0] >>> 0, a[1] >>> 0, a[2] >>> 0, a[3] >>> 0, false); });
    hidden(WebGL2RenderingContext.prototype, 'drawRangeElements', function (mode, start, end, count, type, off) { const s = state(this); if (s.version !== 2) throw new TypeError('Illegal invocation'); if ((end >>> 0) < (start >>> 0)) { flag(s, GL.INVALID_VALUE); return; } this.drawElements(mode, count, type, off); });
    gl2('getFragDataLocation', (s, program, name) => { const p = owned(s, program, 'Program'); if (!p) return -1; const r = call(s, 'fragDataLocation', p.id, String(name)); return r.error ? -1 : r.value; });
    // Invalidation is a hint the software renderer may ignore; only arguments are checked.
    const invalidate = (s, target, attachments, sub) => {
      target >>>= 0; if (![0x8D40, 0x8CA8, 0x8CA9].includes(target)) { flag(s, GL.INVALID_ENUM); return; }
      const list = Array.from(attachments, (a) => a >>> 0), fb = target === 0x8CA8 ? s.readFramebuffer : s.drawFramebuffer;
      for (const a of list) {
        const ok = fb ? (a >= GL.COLOR_ATTACHMENT0 && a < GL.COLOR_ATTACHMENT0 + 16) || [GL.DEPTH_ATTACHMENT, GL.STENCIL_ATTACHMENT, 0x821A].includes(a) : [0x1800, 0x1801, 0x1802].includes(a);
        if (!ok) { flag(s, GL.INVALID_ENUM); return; }
        if (fb && a >= GL.COLOR_ATTACHMENT0 + 4 && a < GL.COLOR_ATTACHMENT0 + 16) { flag(s, GL.INVALID_OPERATION); return; }
      }
      if (sub && (sub[2] < 0 || sub[3] < 0)) flag(s, GL.INVALID_VALUE);
    };
    gl2('invalidateFramebuffer', (s, target, attachments) => invalidate(s, target, attachments, null));
    gl2('invalidateSubFramebuffer', (s, target, attachments, x, y, w, h) => invalidate(s, target, attachments, [x | 0, y | 0, w | 0, h | 0]));
    const clearBuffer = (kind) => (s, buffer, drawbuffer, values, srcOffset = 0) => {
      buffer >>>= 0; const list = Array.from(values); const need = buffer === 0x1800 ? 4 : 1; const off = srcOffset >>> 0;
      if (list.length - off < need) { flag(s, GL.INVALID_VALUE); return; }
      const v = list.slice(off, off + 4).map((x) => kind === 0 ? Math.fround(+x) : kind === 1 ? x | 0 : x >>> 0);
      if (kind !== 0 && buffer !== 0x1800 && buffer !== 0x1802) { flag(s, GL.INVALID_ENUM); return; }
      if (kind === 0 && buffer === 0x1802) { flag(s, GL.INVALID_ENUM); return; }
      changed(s, call(s, 'clearBuffer', buffer, drawbuffer | 0, kind === 0 ? v[0] : 0, v[0] ?? 0, v[1] ?? 0, v[2] ?? 0, v[3] ?? 0, kind));
    };
    gl2('clearBufferfv', clearBuffer(0)); gl2('clearBufferiv', clearBuffer(1)); gl2('clearBufferuiv', clearBuffer(2));
    gl2('clearBufferfi', (s, buffer, drawbuffer, depth, stencil) => { buffer >>>= 0; if (buffer !== 0x84F9) { flag(s, GL.INVALID_ENUM); return; } changed(s, call(s, 'clearBuffer', buffer, drawbuffer | 0, Math.fround(+depth), stencil | 0, 0, 0, 0, 1)); });
    gl2('copyBufferSubData', (s, read, write, ro, wo, size) => {
      const r = objects.get(s.bindings[read >>> 0]), w = objects.get(s.bindings[write >>> 0]);
      if (r && w && r.bufferType && w.bufferType && r.bufferType !== w.bufferType) { flag(s, GL.INVALID_OPERATION); return; }
      if (!call(s, 'copyBufferSubData', read >>> 0, write >>> 0, +ro, +wo, +size).error && r && w && !w.bufferType) w.bufferType = r.bufferType;
    });
    gl2('getBufferSubData', (s, target, srcByteOffset, dst, dstOffset = 0, length = 0) => {
      if (!ArrayBuffer.isView(dst)) throw new TypeError('Expected an ArrayBufferView');
      const view = dataView(dst), unit = dst.BYTES_PER_ELEMENT || 1, start = (dstOffset >>> 0) * unit;
      const bytes = length ? (length >>> 0) * unit : view.byteLength - start;
      if (start > view.byteLength || start + bytes > view.byteLength) { flag(s, GL.INVALID_VALUE); return; }
      const r = call(s, 'getBufferSubData', target >>> 0, +srcByteOffset, bytes); if (r.error) return;
      view.set(new Uint8Array(r.value), start);
    });
    // Queries: occlusion results come from the native count of fragments that
    // passed; results become available only after control returns to the event loop.
    const later = (f) => { if (typeof g.setTimeout === 'function') g.setTimeout(f, 0); else queueMicrotask(f); };
    const queryTargets = [0x8C2F, 0x8D6A, 0x8C88];
    gl2('createQuery', (s) => { const q = Object.create(WebGLQuery.prototype); objects.set(q, { context: s, kind: 'Query', deleted: false, target: 0, result: 0, available: false }); return q; });
    gl2('deleteQuery', (s, q) => { if (q === null) return; const o = objects.get(q); if (!o || o.kind !== 'Query') throw new TypeError('Expected WebGLQuery'); if (o.context !== s) { flag(s, GL.INVALID_OPERATION); return; } if (s.activeQueries && s.activeQueries[o.target] === q) s.activeQueries[o.target] = null; o.deleted = true; });
    gl2('isQuery', (s, q) => { const o = objects.get(q); return !!o && o.kind === 'Query' && o.context === s && !o.deleted && o.target !== 0; });
    gl2('beginQuery', (s, target, q) => {
      target >>>= 0; if (!queryTargets.includes(target)) { flag(s, GL.INVALID_ENUM); return; }
      const o = objects.get(q); if (!o || o.kind !== 'Query') throw new TypeError('Expected WebGLQuery');
      s.activeQueries = s.activeQueries || {};
      const conflict = target !== 0x8C88 ? (s.activeQueries[0x8C2F] || s.activeQueries[0x8D6A]) : s.activeQueries[target];
      if (o.context !== s || o.deleted || conflict || (o.target && o.target !== target) || Object.values(s.activeQueries).includes(q)) { flag(s, GL.INVALID_OPERATION); return; }
      o.target = target; o.available = false; o.start = call(s, target === 0x8C88 ? 'feedbackPrimitives' : 'samplesPassed').value; s.activeQueries[target] = q;
    });
    gl2('endQuery', (s, target) => {
      target >>>= 0; if (!queryTargets.includes(target)) { flag(s, GL.INVALID_ENUM); return; }
      const q = (s.activeQueries || {})[target]; if (!q) { flag(s, GL.INVALID_OPERATION); return; }
      const o = objects.get(q); s.activeQueries[target] = null;
      o.result = target === 0x8C88 ? call(s, 'feedbackPrimitives').value - o.start : (call(s, 'samplesPassed').value - o.start > 0 ? 1 : 0);
      const token = o.token = {}; later(() => { if (o.token === token) o.available = true; });
    });
    gl2('getQuery', (s, target, pname) => { target >>>= 0; if (!queryTargets.includes(target) || (pname >>> 0) !== 0x8865) { flag(s, GL.INVALID_ENUM); return null; } return (s.activeQueries || {})[target] || null; });
    gl2('getQueryParameter', (s, q, pname) => {
      const o = objects.get(q); if (!o || o.kind !== 'Query') throw new TypeError('Expected WebGLQuery');
      if (o.context !== s || o.deleted || !o.target || Object.values(s.activeQueries || {}).includes(q)) { flag(s, GL.INVALID_OPERATION); return null; }
      pname >>>= 0; if (pname === 0x8867) return o.available; if (pname === 0x8866) return o.available ? (o.target === 0x8C88 ? o.result : !!o.result) : (o.target === 0x8C88 ? 0 : false);
      flag(s, GL.INVALID_ENUM); return null;
    });
    // Sync objects signal once control returns to the event loop.
    gl2('fenceSync', (s, condition, flags) => { if ((condition >>> 0) !== 0x9117) { flag(s, GL.INVALID_ENUM); return null; } if ((flags >>> 0) !== 0) { flag(s, GL.INVALID_VALUE); return null; } const y = Object.create(WebGLSync.prototype); const o = { context: s, kind: 'Sync', deleted: false, signaled: false }; objects.set(y, o); later(() => { o.signaled = true; }); return y; });
    const sync = (s, y) => { const o = objects.get(y); if (!o || o.kind !== 'Sync') throw new TypeError('Expected WebGLSync'); if (o.context !== s || o.deleted) { flag(s, GL.INVALID_VALUE); return null; } return o; };
    gl2('isSync', (s, y) => { const o = objects.get(y); return !!o && o.kind === 'Sync' && o.context === s && !o.deleted; });
    gl2('deleteSync', (s, y) => { if (y === null) return; const o = sync(s, y); if (o) o.deleted = true; });
    gl2('clientWaitSync', (s, y, flags, timeout) => { const o = sync(s, y); if (!o) return 0x911D; if ((flags >>> 0) & ~1) { flag(s, GL.INVALID_VALUE); return 0x911D; } return o.signaled ? 0x911A : 0x911B; });
    gl2('waitSync', (s, y, flags, timeout) => { const o = sync(s, y); if (!o) return; if ((flags >>> 0) !== 0 || timeout !== -1) flag(s, GL.INVALID_VALUE); });
    gl2('getSyncParameter', (s, y, pname) => { const o = sync(s, y); if (!o) return null; switch (pname >>> 0) { case 0x9112: return 0x9116; case 0x9113: return 0x9117; case 0x9114: return o.signaled ? 0x9119 : 0x9118; case 0x9115: return 0; } flag(s, GL.INVALID_ENUM); return null; });
    // TRANSFORM_FEEDBACK_BUFFER bindings belong to the bound transform feedback object.
    const indexed = (s, target, index, object) => {
      if (target === 0x8C8E) { const h = feedbackHolder(s); (h.tfBuffers = h.tfBuffers || [])[index] = object; return; }
      s.indexedBuffers = s.indexedBuffers || {}; (s.indexedBuffers[target] = s.indexedBuffers[target] || [])[index] = object;
    };
    gl2('bindBufferBase', (s, target, index, object) => { const b = owned(s, object, 'Buffer', true); if (b && object && !bufferTypeAllows(s, b, target >>> 0)) { flag(s, GL.INVALID_OPERATION); return; } if (b && !call(s, 'bindBufferRange', target >>> 0, index >>> 0, b.id, 0, 0).error) { if (object) noteBufferType(s, b, target >>> 0); s.bindings[target >>> 0] = object; indexed(s, target >>> 0, index >>> 0, object); if (object) b.target = target >>> 0; } });
    gl2('bindBufferRange', (s, target, index, object, offset, size) => { const b = owned(s, object, 'Buffer', true); if (!b) return; if (object && !bufferTypeAllows(s, b, target >>> 0)) { flag(s, GL.INVALID_OPERATION); return; } if (object && (+size) <= 0) { flag(s, GL.INVALID_VALUE); return; } if (object) noteBufferType(s, b, target >>> 0); if (!call(s, 'bindBufferRange', target >>> 0, index >>> 0, b.id, +offset, +size).error) { s.bindings[target >>> 0] = object; indexed(s, target >>> 0, index >>> 0, object); if (object) b.target = target >>> 0; } });
    gl2('getIndexedParameter', (s, pname, index) => { pname >>>= 0; const r = call(s, 'indexedParameter', pname, index >>> 0); if (r.error) return null; if (pname === 0x8A28) return ((s.indexedBuffers || {})[0x8A11] || [])[index >>> 0] || null; if (pname === 0x8C8F) return (feedbackHolder(s).tfBuffers || [])[index >>> 0] || null; return r.value; });
    gl2('getUniformBlockIndex', (s, program, name) => { const p = owned(s, program, 'Program'); if (!p) return 0xFFFFFFFF; const r = call(s, 'uniformBlockIndex', p.id, String(name)); return r.error ? 0xFFFFFFFF : r.value; });
    gl2('getActiveUniformBlockName', (s, program, index) => { const p = owned(s, program, 'Program'); if (!p) return null; const r = call(s, 'uniformBlockName', p.id, index >>> 0); return r.error ? null : r.value; });
    gl2('getActiveUniformBlockParameter', (s, program, index, pname) => {
      const p = owned(s, program, 'Program'); if (!p) return null; pname >>>= 0; const r = call(s, 'uniformBlockParameter', p.id, index >>> 0, pname); if (r.error) return null;
      const v = Array.from(new Float64Array(r.value));
      if (pname === 0x8A43) return new Uint32Array(v); if (pname === 0x8A44 || pname === 0x8A46) return !!v[0]; return v[0];
    });
    gl2('uniformBlockBinding', (s, program, index, binding) => { const p = owned(s, program, 'Program'); if (p) call(s, 'uniformBlockBinding', p.id, index >>> 0, binding >>> 0); });
    gl2('getUniformIndices', (s, program, names) => { const p = owned(s, program, 'Program'); if (!p) return null; const list = Array.from(names, String); const r = call(s, 'uniformIndices', p.id, list.join('\u0000')); return r.error ? null : Array.from(new Float64Array(r.value)); });
    gl2('getActiveUniforms', (s, program, indices, pname) => {
      const p = owned(s, program, 'Program'); if (!p) return null; pname >>>= 0; const list = Array.from(indices, (x) => x >>> 0);
      const r = call(s, 'activeUniformsParameter', p.id, new Float64Array(list), pname); if (r.error) return null;
      const v = Array.from(new Float64Array(r.value)); return pname === 0x8A3E ? v.map((x) => !!x) : v;
    });
    gl2('transformFeedbackVaryings', (s, program, names, mode) => { const p = owned(s, program, 'Program'); if (p) call(s, 'feedbackVaryings', p.id, Array.from(names, String).join('\u0000'), mode >>> 0); });
    gl2('getTransformFeedbackVarying', (s, program, index) => { const p = owned(s, program, 'Program'); if (!p) return null; const r = call(s, 'feedbackVarying', p.id, index >>> 0); if (r.error) return null; const result = Object.create(WebGLActiveInfo.prototype); for (const key of ['name', 'size', 'type']) defineProperty(result, key, { value: r.value[0][key], enumerable: true }); return result; });
    gl2('createTransformFeedback', (s) => { const r = call(s, 'createFeedback'); return r.error ? null : wrap(s, 'TransformFeedback', r.value, { bound: false }); });
    gl2('deleteTransformFeedback', (s, object) => { if (object === null) return; const o = owned(s, object, 'TransformFeedback', false, true); if (o && !o.deleted && !call(s, 'deleteFeedback', o.id).error) { o.deleted = true; if (s.feedback === object) s.feedback = null; } });
    gl2('isTransformFeedback', (s, object) => { const o = objects.get(object); return !!o && o.context === s && o.kind === 'TransformFeedback' && o.bound && !o.deleted; });
    gl2('bindTransformFeedback', (s, target, object) => { if ((target >>> 0) !== 0x8E22) { flag(s, GL.INVALID_ENUM); return; } const o = owned(s, object, 'TransformFeedback', true); if (o && !call(s, 'bindFeedback', o.id).error) { s.feedback = object; if (object) o.bound = true; } });
    gl2('beginTransformFeedback', (s, mode) => { if (!call(s, 'beginFeedback', mode >>> 0).error) Object.assign(feedbackHolder(s), { active: true, paused: false }); });
    gl2('endTransformFeedback', (s) => { if (!call(s, 'endFeedback').error) Object.assign(feedbackHolder(s), { active: false, paused: false }); });
    gl2('pauseTransformFeedback', (s) => { if (!call(s, 'pauseFeedback', true).error) feedbackHolder(s).paused = true; });
    gl2('resumeTransformFeedback', (s) => { if (!call(s, 'pauseFeedback', false).error) feedbackHolder(s).paused = false; });
    gl2('createSampler', (s) => { const r = call(s, 'createSampler'); return r.error ? null : wrap(s, 'Sampler', r.value, {}); });
    gl2('deleteSampler', (s, object) => { if (object === null) return; const o = owned(s, object, 'Sampler', false, true); if (o && !o.deleted && !call(s, 'deleteSampler', o.id).error) o.deleted = true; });
    gl2('isSampler', (s, object) => { const o = objects.get(object); return !!o && o.context === s && o.kind === 'Sampler' && !o.deleted; });
    gl2('bindSampler', (s, unit, object) => { const o = owned(s, object, 'Sampler', true); if (o && !call(s, 'bindSampler', unit >>> 0, o.id).error) (s.samplerBindings = s.samplerBindings || [])[unit >>> 0] = object; });
    gl2('samplerParameteri', (s, object, pname, value) => { const o = owned(s, object, 'Sampler'); if (o) call(s, 'samplerParameter', o.id, pname >>> 0, value | 0); });
    gl2('samplerParameterf', (s, object, pname, value) => { const o = owned(s, object, 'Sampler'); if (o) call(s, 'samplerParameter', o.id, pname >>> 0, Math.fround(+value)); });
    gl2('getSamplerParameter', (s, object, pname) => { const o = owned(s, object, 'Sampler'); if (!o) return null; const r = call(s, 'getSamplerParameter', o.id, pname >>> 0); return r.error ? null : r.value; });
    gl2('framebufferTextureLayer', (s, target, attachment, texture, level, layer) => { const t = owned(s, texture, 'Texture', true); if (t && !call(s, 'framebufferTextureLayer', target >>> 0, attachment >>> 0, t.id, level | 0, layer | 0).error) { const f = framebufferObject(s, target >>> 0); if (f) objects.get(f).attachments[attachment >>> 0] = texture; } });
    gl2('renderbufferStorageMultisample', (s, target, samples, format, width, height) => { samples |= 0; width |= 0; height |= 0; if (samples < 0 || width < 0 || height < 0) { flag(s, GL.INVALID_VALUE); return; } call(s, 'renderbufferMultisample', target >>> 0, samples, format >>> 0, width, height); });
    // Renderable sized internal formats other than the integer ones (whose
    // only sample count is 0): color, float color, depth and stencil.
    const RENDERABLE_FORMATS = [0x8058, 0x8051, 0x8D62, 0x8056, 0x8057, 0x8059, 0x8C43, 0x8229, 0x822B, 0x822D, 0x822F, 0x881A, 0x822E, 0x8230, 0x8814, 0x8C3A, 0x81A5, 0x81A6, 0x8CAC, 0x88F0, 0x8CAD, 0x8D48];
    gl2('getInternalformatParameter', (s, target, format, pname) => { if ((target >>> 0) !== GL.RENDERBUFFER) { flag(s, GL.INVALID_ENUM); return null; } if ((pname >>> 0) !== 0x80A9) { flag(s, GL.INVALID_ENUM); return null; } const f = format >>> 0; const ints = [0x8D7C, 0x8D8E, 0x8D76, 0x8D88, 0x8D70, 0x8D82, 0x8232, 0x8231, 0x8234, 0x8233, 0x8236, 0x8235, 0x8238, 0x8237, 0x823A, 0x8239, 0x823C, 0x823B, 0x906F]; if (!ints.includes(f) && !RENDERABLE_FORMATS.includes(f)) { flag(s, GL.INVALID_ENUM); return null; } return new Int32Array(ints.includes(f) ? [] : [4]); });
    gl2('texImage3D', (s, ...a) => { if (a.length < 10) throw new TypeError('Not enough arguments'); uploadTexture(s, false, a, 3); });
    gl2('texSubImage3D', (s, ...a) => { if (a.length < 11) throw new TypeError('Not enough arguments'); uploadTexture(s, true, a, 3); });
    gl2('texStorage2D', (s, target, levels, internal, w, h) => { if (![GL.TEXTURE_2D, GL.TEXTURE_CUBE_MAP].includes(target >>> 0)) { flag(s, GL.INVALID_ENUM); return; } call(s, 'texStorage', target >>> 0, levels | 0, internal >>> 0, w | 0, h | 0, 1); });
    gl2('texStorage3D', (s, target, levels, internal, w, h, d) => { if (![0x806F, 0x8C1A].includes(target >>> 0)) { flag(s, GL.INVALID_ENUM); return; } call(s, 'texStorage', target >>> 0, levels | 0, internal >>> 0, w | 0, h | 0, d | 0); });
    gl2('copyTexSubImage3D', (s, target, level, xo, yo, zo, x, y, w, h) => { call(s, 'copyTexSubImage', target >>> 0, level | 0, xo | 0, yo | 0, zo | 0, x | 0, y | 0, w | 0, h | 0); });
    gl2('uniform1ui', (s, l, x) => uniformScalars(s, l, [x], 1, 2));
    gl2('uniform2ui', (s, l, x, y) => uniformScalars(s, l, [x, y], 2, 2));
    gl2('uniform3ui', (s, l, x, y, z) => uniformScalars(s, l, [x, y, z], 3, 2));
    gl2('uniform4ui', (s, l, x, y, z, w) => uniformScalars(s, l, [x, y, z, w], 4, 2));
    for (const n of [1, 2, 3, 4]) gl2('uniform' + n + 'uiv', (s, l, v, o, len) => uniform(s, l, v, n, 2, o, len));
    for (const [c, r] of [[2, 3], [3, 2], [2, 4], [4, 2], [3, 4], [4, 3]]) gl2('uniformMatrix' + c + 'x' + r + 'fv', (s, l, t, v, o, len) => matrix(s, l, t, v, c, r, o, len));
  }
  for (const C of [WebGLObject, WebGL2RenderingContext, WebGLVertexArrayObject, WebGLSampler, WebGLQuery, WebGLSync, WebGLTransformFeedback, WebGLRenderingContext, WebGLShader, WebGLProgram, WebGLBuffer, WebGLTexture, WebGLFramebuffer, WebGLRenderbuffer, WebGLUniformLocation, WebGLActiveInfo, WebGLShaderPrecisionFormat, WebGLContextEvent]) { tag(C, C.name); hidden(exports, C.name, C); }
  // is*(object) take a nullable WebGL object of one interface (WebIDL): anything else throws.
  for (const proto of [WebGLRenderingContext.prototype, WebGL2RenderingContext.prototype]) {
    for (const [name, kind] of [['isBuffer', 'Buffer'], ['isFramebuffer', 'Framebuffer'], ['isProgram', 'Program'], ['isRenderbuffer', 'Renderbuffer'], ['isShader', 'Shader'], ['isTexture', 'Texture'], ['isQuery', 'Query'], ['isSampler', 'Sampler'], ['isSync', 'Sync'], ['isTransformFeedback', 'TransformFeedback'], ['isVertexArray', 'VertexArrayObject']]) {
      const base = getOwnPropertyDescriptor(proto, name)?.value;
      if (typeof base !== 'function') continue;
      hidden(proto, name, { [name](object) {
        if (arguments.length < 1) return base.apply(this, arguments);
        if (object !== null && object !== undefined) {
          const record = objects.get(object);
          if (!record || record.kind !== kind) throw new TypeError(`Failed to execute '${name}': parameter 1 is not of type 'WebGL${kind === 'VertexArrayObject' ? 'VertexArrayObject' : kind}'.`);
        }
        return base.call(this, object === undefined ? null : object);
      } }[name]);
    }
  }
  tag(WEBGL_debug_renderer_info, 'WebGLDebugRendererInfo');
  // The JavaScript state of a context as it is made: also of a restored one,
  // which knows none of the objects and settings of the lost one.
  function freshState(ctx, canvas, surface, attrs, version, w, h) {
    const s = { ctx, canvas, surface, attrs, version, drawFramebuffer: null, readFramebuffer: null, renderbuffer: null, currentVAO: null, defaultVAO: null, lost: false, errors: [], logicalWidth: w, logicalHeight: h, viewport: [0, 0, Math.max(w, 1), Math.max(h, 1)], scissor: [0, 0, Math.max(w, 1), Math.max(h, 1)], scissorEnabled: false, depthEnabled: false, blendEnabled: false, blendFactors: [GL.ONE, GL.ZERO, GL.ONE, GL.ZERO], blendEquations: [GL.FUNC_ADD, GL.FUNC_ADD], blendColor: [0, 0, 0, 0], clearColor: [0, 0, 0, 0], clearDepth: 1, depthMask: true, depthFunc: GL.LESS, frontFace: GL.CCW, colorMask: [true, true, true, true], program: null, bindings: {}, activeTexture: 0, textures: Array.from({ length: limits.maxTextureUnits }, () => null), packAlignment: 4, unpackAlignment: 4, flipY: false, unpackPremultiplied: false, unpackColorspace: GL.BROWSER_DEFAULT_WEBGL, attribs: Array.from({ length: limits.maxVertexAttribs }, () => ({ enabled: false, buffer: null, size: 4, type: GL.FLOAT, normalized: false, stride: 0, offset: 0, divisor: 0, current: [0, 0, 0, 1] })) };
    s.defaultVAO = { attribs: s.attribs, element: null };
    contexts.set(ctx, s);
    return s;
  }
  // The software context that takes the place of one the GPU process lost.
  function restore(lost) {
    const { ctx, canvas, surface, attrs, version } = lost;
    if (typeof HTMLCanvasElementC === 'function' && canvas instanceof HTMLCanvasElementC) N.canvasRefresh(canvas);
    const w = surface.width, h = surface.height;
    if (Math.max(w, 1) > limits.maxDimension || Math.max(h, 1) > limits.maxDimension || Math.max(w, 1) * Math.max(h, 1) > limits.maxPixels) return;
    if (N.webglNew(surface.owner, w, h, attrs.alpha, attrs.premultipliedAlpha, version, attrs.depth, attrs.stencil, attrs.preserveDrawingBuffer, true).error) return;
    remotes.delete(surface.owner);
    freshState(ctx, canvas, surface, attrs, version, w, h);
    N.canvasMarkDirty(surface);
    canvas.dispatchEvent(new WebGLContextEvent('webglcontextrestored', { cancelable: true, statusMessage: '' }));
  }
  hidden(exports, 'makeWebGLContext', function (canvas, surface, options, version = 1) {
    if (options !== null && typeof options !== 'object' && typeof options !== 'function') throw new TypeError('WebGL context attributes must be a dictionary');
    const alpha = options.alpha, depth = options.depth, premultipliedAlpha = options.premultipliedAlpha, powerPreference = options.powerPreference;
    const attrs = { alpha: alpha === undefined ? true : !!alpha, depth: depth === undefined ? true : !!depth, stencil: !!options.stencil, antialias: false, premultipliedAlpha: premultipliedAlpha === undefined ? true : !!premultipliedAlpha, preserveDrawingBuffer: !!options.preserveDrawingBuffer, powerPreference: powerPreference === undefined ? 'default' : String(powerPreference), failIfMajorPerformanceCaveat: !!options.failIfMajorPerformanceCaveat, desynchronized: false };
    if (!['default', 'high-performance', 'low-power'].includes(attrs.powerPreference)) throw new TypeError('Invalid WebGL powerPreference');
    // Dictionary getters may have recursively selected another context.
    if (surface.ctx) return null;
    const w = surface.width, h = surface.height;
    if (Math.max(w, 1) > limits.maxDimension || Math.max(h, 1) > limits.maxDimension || Math.max(w, 1) * Math.max(h, 1) > limits.maxPixels) return null;
    if (attrs.failIfMajorPerformanceCaveat) { canvas.dispatchEvent(new WebGLContextEvent('webglcontextcreationerror', { cancelable: true, statusMessage: 'The software renderer is a major performance caveat' })); return null; }
    const result = N.webglNew(surface.owner, w, h, attrs.alpha, attrs.premultipliedAlpha, version, attrs.depth, attrs.stencil, attrs.preserveDrawingBuffer, false);
    if (result.error) { canvas.dispatchEvent(new WebGLContextEvent('webglcontextcreationerror', { cancelable: true, statusMessage: 'Software drawing buffer creation failed' })); return null; }
    const ctx = Object.create(version === 2 ? WebGL2RenderingContext.prototype : WebGLRenderingContext.prototype);
    const made = freshState(ctx, canvas, surface, attrs, version, w, h);
    if (result.value) { remotes.set(surface.owner, ctx); made.noFloatLinear = !!(result.value & 2); made.noFloatBlend = !!(result.value & 4); watchContext(made); }
    surface.ctx = ctx; surface.mode = 'webgl';
    N.canvasMarkDirty(surface);
    return ctx;
  });
  hidden(exports, 'resizeWebGLSurface', function (surface, w, h) { if (surface.ctx) resize(state(surface.ctx), w, h); });
  hidden(exports, 'webglSurfacePresented', function (surface) { const s = state(surface.ctx); if (!s.lost && !s.attrs.preserveDrawingBuffer) { const result = N.webglDiscard(surface.owner); if (result.error) flag(s, result.error); } });
})
