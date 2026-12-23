// Web APIs implemented in JavaScript on top of the native bindings.
// Evaluated once per ScriptHost, before page scripts.
(function () {
  'use strict';
  const g = globalThis;
  const define = (name, value) => Object.defineProperty(g, name, { value, writable: true, configurable: true });

  // WebIDL names for operations and attribute accessors defined from JS
  // (`fn.name` is the operation name, "get x" / "set x" for accessors).
  // A function already named for another member gets a forwarding copy.
  const namedFns = new WeakSet();
  g.__rhNative.named = (fn, name) => {
    if (typeof fn !== 'function' || fn.name === name) return fn;
    if (namedFns.has(fn)) {
      // (A native forwarder: no wrapper frame on calls.)
      fn = g.__rhNative.idl(fn, undefined, 0, fn.length, name, '');
    } else {
      try { Object.defineProperty(fn, 'name', { value: name, configurable: true }); } catch (e) { return fn; }
    }
    namedFns.add(fn);
    return fn;
  };
  // WebIDL's receiver check for an interface member defined from JS: a
  // getter, setter or operation of interface C throws a TypeError unless
  // `this` implements C (never C.prototype itself). Members of the global
  // object's interfaces keep their implicit-window behaviour.
  const globalProtos = new Set();
  for (let o = Object.getPrototypeOf(g); o; o = Object.getPrototypeOf(o)) globalProtos.add(o);
  g.__rhNative.branded = (C, fn, kind, name) => {
    const n = kind === 'method' ? name : kind + ' ' + name;
    if (typeof fn !== 'function' || !C || typeof C !== 'function' || !C.prototype || globalProtos.has(C.prototype) || C === Object) return g.__rhNative.named(fn, n);
    // The check runs natively before `fn`'s own frame (no wrapper).
    return g.__rhNative.idl(fn, C.prototype, 0, kind === 'method' ? fn.length : kind === 'set' ? 1 : 0, n, C.name);
  };

  // ---------------------------------------------------------- DOMMatrix
  // (Geometry Interfaces Module: DOMMatrixReadOnly, DOMMatrix, DOMPoint,
  // DOMRect, DOMQuad. State lives in WeakMaps keyed by the instance, so
  // own properties a page defines never leak into a clone and methods
  // reject receivers that are not instances.)
  const IDENT = () => [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1];
  // (The native helpers object is removed after setup.)
  const transformList = g.__rhNative.cssomTransformList;
  const nameFn = g.__rhNative.named;
  const codec = g.__rhClone;
  let inWorker = false;
  const illegal = () => { throw new TypeError('Illegal invocation'); };
  const needArgs = (n, got, fn) => { if (got < n) throw new TypeError(`Failed to execute '${fn}': ${n} argument${n > 1 ? 's' : ''} required, but only ${got} present.`); };
  // Column-major 4x4 like the spec's m11..m44 (m[i*4+j] = m(i+1)(j+1)).
  function mul(a, b) {
    const r = new Array(16).fill(0);
    for (let i = 0; i < 4; i++)
      for (let j = 0; j < 4; j++) {
        let s = 0;
        for (let k = 0; k < 4; k++) s += b[i * 4 + k] * a[k * 4 + j];
        r[i * 4 + j] = s;
      }
    return r;
  }
  // A rotation by `deg` about (x, y, z), as `rotate3d()` (column-major).
  function rotate3d(x, y, z, deg) {
    const len = Math.hypot(x, y, z);
    if (len === 0) return IDENT();
    x /= len; y /= len; z /= len;
    const a = deg * Math.PI / 180, s = Math.sin(a / 2), sc = s * Math.cos(a / 2), sq = s * s;
    return [
      1 - 2 * (y * y + z * z) * sq, 2 * (x * y * sq + z * sc), 2 * (x * z * sq - y * sc), 0,
      2 * (x * y * sq - z * sc), 1 - 2 * (x * x + z * z) * sq, 2 * (y * z * sq + x * sc), 0,
      2 * (x * z * sq + y * sc), 2 * (y * z * sq - x * sc), 1 - 2 * (x * x + y * y) * sq, 0,
      0, 0, 0, 1,
    ];
  }
  function parseTransform(str) {
    // (Parsed natively as a CSS <transform-list> of absolute values.)
    const ops = transformList(String(str));
    if (ops === null) throw new DOMException("Failed to parse '" + str + "'", 'SyntaxError');
    let m = IDENT();
    let is2D = true;
    const rad = (d) => d * Math.PI / 180;
    for (const [fn, ...a] of ops) {
      let t = IDENT();
      switch (fn) {
        case 'matrix': t = [a[0], a[1], 0, 0, a[2], a[3], 0, 0, 0, 0, 1, 0, a[4], a[5], 0, 1]; break;
        case 'matrix3d': t = a.slice(); is2D = false; break;
        case 'translate': t[12] = a[0]; t[13] = a.length > 1 ? a[1] : 0; break;
        case 'translatex': t[12] = a[0]; break;
        case 'translatey': t[13] = a[0]; break;
        case 'translatez': t[14] = a[0]; is2D = false; break;
        case 'translate3d': t[12] = a[0]; t[13] = a[1]; t[14] = a[2]; is2D = false; break;
        case 'scale': t[0] = a[0]; t[5] = a.length > 1 ? a[1] : a[0]; break;
        case 'scalex': t[0] = a[0]; break;
        case 'scaley': t[5] = a[0]; break;
        case 'scalez': t[10] = a[0]; is2D = false; break;
        case 'scale3d': t[0] = a[0]; t[5] = a[1]; t[10] = a[2]; is2D = false; break;
        case 'rotate': { const r = rad(a[0]); t[0] = Math.cos(r); t[1] = Math.sin(r); t[4] = -Math.sin(r); t[5] = Math.cos(r); break; }
        case 'rotatex': t = rotate3d(1, 0, 0, a[0]); is2D = false; break;
        case 'rotatey': t = rotate3d(0, 1, 0, a[0]); is2D = false; break;
        case 'rotate3d': t = rotate3d(a[0], a[1], a[2], a[3]); is2D = false; break;
        case 'skew': t[4] = Math.tan(rad(a[0])); t[1] = Math.tan(rad(a.length > 1 ? a[1] : 0)); break;
        case 'skewx': t[4] = Math.tan(rad(a[0])); break;
        case 'skewy': t[1] = Math.tan(rad(a[0])); break;
        case 'perspective': if (a.length && a[0] > 0) { t[11] = -1 / a[0]; } is2D = false; break;
      }
      m = mul(m, t);
    }
    return { m, is2D };
  }
  const NAMES = ['m11', 'm12', 'm13', 'm14', 'm21', 'm22', 'm23', 'm24', 'm31', 'm32', 'm33', 'm34', 'm41', 'm42', 'm43', 'm44'];
  const ALIASES = { a: 0, b: 1, c: 4, d: 5, e: 12, f: 13 };
  // [2D member, matrix member, index] and the 3D-only members with the
  // value that keeps a matrix 2D.
  const INIT2D = [['a', 'm11', 0], ['b', 'm12', 1], ['c', 'm21', 4], ['d', 'm22', 5], ['e', 'm41', 12], ['f', 'm42', 13]];
  const INIT3D = [['m13', 2, 0], ['m14', 3, 0], ['m23', 6, 0], ['m24', 7, 0], ['m31', 8, 0], ['m32', 9, 0], ['m33', 10, 1], ['m34', 11, 0], ['m43', 14, 0], ['m44', 15, 1]];
  const MS = new WeakMap();
  const ms = (o) => MS.get(o) || illegal();
  // DOMMatrixInit: validate and fixup -> { m, is2D } (TypeError when invalid).
  function fixupInit(init) {
    if (init === undefined || init === null) init = {};
    else if (typeof init !== 'object' && typeof init !== 'function') throw new TypeError('The provided value is not a valid DOMMatrixInit');
    const m = IDENT();
    for (const [alias, name, i] of INIT2D) {
      const va = init[alias], vm = init[name];
      if (va !== undefined && vm !== undefined) {
        const x = Number(va), y = Number(vm);
        if (!(x === y || (x !== x && y !== y))) throw new TypeError(`The ${alias} and ${name} members are both present with different values`);
        m[i] = y;
      } else if (vm !== undefined) m[i] = Number(vm);
      else if (va !== undefined) m[i] = Number(va);
    }
    let flat = true;
    for (const [name, i, keep] of INIT3D) {
      const v = init[name];
      if (v !== undefined) m[i] = Number(v);
      if (m[i] !== keep) flat = false;
    }
    let is2D = init.is2D;
    if (is2D === undefined) is2D = flat;
    else {
      is2D = !!is2D;
      if (is2D && !flat) throw new TypeError('is2D is true but a 3D member is not at its 2D value');
    }
    return { m, is2D };
  }
  function make(C, m, is2D) {
    const o = Object.create(C.prototype);
    MS.set(o, { m, d: is2D });
    return o;
  }
  function fromSequence(a) {
    if (a.length === 6) return { m: [a[0], a[1], 0, 0, a[2], a[3], 0, 0, 0, 0, 1, 0, a[4], a[5], 0, 1], d: true };
    if (a.length === 16) return { m: a, d: false };
    throw new TypeError('The sequence must contain 6 or 16 elements');
  }
  function initialState(init) {
    if (init === undefined) return { m: IDENT(), d: true };
    if ((typeof init === 'object' && init !== null) || typeof init === 'function') {
      const s = MS.get(init);
      if (s) return { m: s.m.slice(), d: s.d };
      if (typeof init[Symbol.iterator] === 'function') return fromSequence(Array.from(init, Number));
    }
    if (inWorker) throw new TypeError('A DOMMatrix cannot be built from a string in a worker');
    const { m, is2D } = parseTransform(String(init));
    return { m, d: is2D };
  }
  const typedState = (a, T) => {
    if (!(a instanceof T)) throw new TypeError('The argument is not a ' + T.name);
    return fromSequence(Array.from(a));
  };
  class DOMMatrixReadOnly {
    constructor(init = undefined) { MS.set(this, initialState(init)); }
    static fromMatrix(other = {}) { const { m, is2D } = fixupInit(other); return make(DOMMatrixReadOnly, m, is2D); }
    static fromFloat32Array(array32) { const s = typedState(array32, Float32Array); return make(DOMMatrixReadOnly, s.m, s.d); }
    static fromFloat64Array(array64) { const s = typedState(array64, Float64Array); return make(DOMMatrixReadOnly, s.m, s.d); }
    get is2D() { return ms(this).d; }
    get isIdentity() { const i = IDENT(); return ms(this).m.every((v, k) => v === i[k]); }
    translate(tx = 0, ty = 0, tz = 0) { return make(DOMMatrix, ms(this).m.slice(), ms(this).d).translateSelf(tx, ty, tz); }
    scale(scaleX = 1, scaleY = undefined, scaleZ = 1, originX = 0, originY = 0, originZ = 0) { return make(DOMMatrix, ms(this).m.slice(), ms(this).d).scaleSelf(scaleX, scaleY, scaleZ, originX, originY, originZ); }
    scaleNonUniform(scaleX = 1, scaleY = 1) { return make(DOMMatrix, ms(this).m.slice(), ms(this).d).scaleSelf(scaleX, scaleY, 1, 0, 0, 0); }
    scale3d(scale = 1, originX = 0, originY = 0, originZ = 0) { return make(DOMMatrix, ms(this).m.slice(), ms(this).d).scale3dSelf(scale, originX, originY, originZ); }
    rotate(rotX = 0, rotY = undefined, rotZ = undefined) { return make(DOMMatrix, ms(this).m.slice(), ms(this).d).rotateSelf(rotX, rotY, rotZ); }
    rotateFromVector(x = 0, y = 0) { return make(DOMMatrix, ms(this).m.slice(), ms(this).d).rotateFromVectorSelf(x, y); }
    rotateAxisAngle(x = 0, y = 0, z = 0, angle = 0) { return make(DOMMatrix, ms(this).m.slice(), ms(this).d).rotateAxisAngleSelf(x, y, z, angle); }
    skewX(sx = 0) { return make(DOMMatrix, ms(this).m.slice(), ms(this).d).skewXSelf(sx); }
    skewY(sy = 0) { return make(DOMMatrix, ms(this).m.slice(), ms(this).d).skewYSelf(sy); }
    multiply(other = {}) { return make(DOMMatrix, ms(this).m.slice(), ms(this).d).multiplySelf(other); }
    flipX() { return make(DOMMatrix, mul(ms(this).m, [-1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]), ms(this).d); }
    flipY() { return make(DOMMatrix, mul(ms(this).m, [1, 0, 0, 0, 0, -1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]), ms(this).d); }
    inverse() { return make(DOMMatrix, ms(this).m.slice(), ms(this).d).invertSelf(); }
    transformPoint(point = {}) {
      const s = ms(this), p = pointInit(point), m = s.m;
      const x = p[0], y = p[1], z = p[2], w = p[3];
      return makePoint(DOMPoint, m[0] * x + m[4] * y + m[8] * z + m[12] * w, m[1] * x + m[5] * y + m[9] * z + m[13] * w, m[2] * x + m[6] * y + m[10] * z + m[14] * w, m[3] * x + m[7] * y + m[11] * z + m[15] * w);
    }
    toFloat32Array() { return new Float32Array(ms(this).m); }
    toFloat64Array() { return new Float64Array(ms(this).m); }
    toString() {
      const s = ms(this), m = s.m;
      const v = s.d ? [m[0], m[1], m[4], m[5], m[12], m[13]] : m;
      if (!v.every(Number.isFinite)) throw new DOMException('Cannot serialize a matrix with non-finite values', 'InvalidStateError');
      return `${s.d ? 'matrix' : 'matrix3d'}(${v.join(', ')})`;
    }
    toJSON() {
      const s = ms(this), m = s.m;
      const o = { a: m[0], b: m[1], c: m[4], d: m[5], e: m[12], f: m[13] };
      NAMES.forEach((n, i) => (o[n] = m[i]));
      o.is2D = s.d;
      o.isIdentity = m.every((v, k) => v === (k % 5 === 0 ? 1 : 0));
      return o;
    }
  }
  const accessor = (proto, name, idx, writable) => {
    const get = nameFn(function () { return ms(this).m[idx]; }, 'get ' + name);
    let set;
    if (writable) {
      set = nameFn(function (v) {
        const s = ms(this); v = Number(v);
        s.m[idx] = v;
        // Members outside the 2D subset leave 2D mode (for good) unless
        // set to their 2D value (0 or -0; 1 for m33 and m44).
        const i = INIT3D.find((e) => e[1] === idx);
        if (i && v !== i[2]) s.d = false;
      }, 'set ' + name);
    }
    Object.defineProperty(proto, name, { get, set, enumerable: true, configurable: true });
  };
  for (const n of Object.keys(ALIASES)) accessor(DOMMatrixReadOnly.prototype, n, ALIASES[n], false);
  NAMES.forEach((n, i) => accessor(DOMMatrixReadOnly.prototype, n, i, false));
  class DOMMatrix extends DOMMatrixReadOnly {
    static fromMatrix(other = {}) { const { m, is2D } = fixupInit(other); return make(DOMMatrix, m, is2D); }
    static fromFloat32Array(array32) { const s = typedState(array32, Float32Array); return make(DOMMatrix, s.m, s.d); }
    static fromFloat64Array(array64) { const s = typedState(array64, Float64Array); return make(DOMMatrix, s.m, s.d); }
    multiplySelf(other = {}) {
      const s = ms(this), o = fixupInit(other);
      s.m = mul(s.m, o.m); s.d = s.d && o.is2D;
      return this;
    }
    preMultiplySelf(other = {}) {
      const s = ms(this), o = fixupInit(other);
      s.m = mul(o.m, s.m); s.d = s.d && o.is2D;
      return this;
    }
    translateSelf(tx = 0, ty = 0, tz = 0) {
      const s = ms(this), t = IDENT();
      tx = Number(tx); ty = Number(ty); tz = Number(tz);
      t[12] = tx; t[13] = ty; t[14] = tz;
      if (tz !== 0) s.d = false;
      s.m = mul(s.m, t);
      return this;
    }
    scaleSelf(scaleX = 1, scaleY = undefined, scaleZ = 1, originX = 0, originY = 0, originZ = 0) {
      const s = ms(this);
      scaleX = Number(scaleX); scaleZ = Number(scaleZ); originX = Number(originX); originY = Number(originY); originZ = Number(originZ);
      scaleY = scaleY === undefined ? scaleX : Number(scaleY);
      this.translateSelf(originX, originY, originZ);
      const t = IDENT(); t[0] = scaleX; t[5] = scaleY; t[10] = scaleZ;
      if (scaleZ !== 1) s.d = false;
      s.m = mul(s.m, t);
      return this.translateSelf(-originX, -originY, -originZ);
    }
    scale3dSelf(scale = 1, originX = 0, originY = 0, originZ = 0) { return this.scaleSelf(scale, scale, scale, originX, originY, originZ); }
    rotateSelf(rotX = 0, rotY = undefined, rotZ = undefined) {
      const s = ms(this);
      rotX = Number(rotX);
      if (rotY === undefined && rotZ === undefined) { rotZ = rotX; rotX = 0; rotY = 0; }
      rotY = rotY === undefined ? 0 : Number(rotY);
      rotZ = rotZ === undefined ? 0 : Number(rotZ);
      if (rotX !== 0 || rotY !== 0) s.d = false;
      if (rotZ !== 0) s.m = mul(s.m, rotate3d(0, 0, 1, rotZ));
      if (rotY !== 0) s.m = mul(s.m, rotate3d(0, 1, 0, rotY));
      if (rotX !== 0) s.m = mul(s.m, rotate3d(1, 0, 0, rotX));
      return this;
    }
    rotateFromVectorSelf(x = 0, y = 0) {
      const s = ms(this);
      x = Number(x); y = Number(y);
      const deg = x === 0 && y === 0 ? 0 : Math.atan2(y, x) * 180 / Math.PI;
      if (deg !== 0) s.m = mul(s.m, rotate3d(0, 0, 1, deg));
      return this;
    }
    rotateAxisAngleSelf(x = 0, y = 0, z = 0, angle = 0) {
      const s = ms(this);
      x = Number(x); y = Number(y); z = Number(z); angle = Number(angle);
      if (x !== 0 || y !== 0) s.d = false;
      s.m = mul(s.m, rotate3d(x, y, z, angle));
      return this;
    }
    skewXSelf(sx = 0) { const s = ms(this); const t = IDENT(); t[4] = Math.tan(Number(sx) * Math.PI / 180); s.m = mul(s.m, t); return this; }
    skewYSelf(sy = 0) { const s = ms(this); const t = IDENT(); t[1] = Math.tan(Number(sy) * Math.PI / 180); s.m = mul(s.m, t); return this; }
    invertSelf() {
      const s = ms(this), m = s.m;
      let out;
      if (s.d) {
        const a = m[0], b = m[1], c = m[4], d = m[5], e = m[12], f = m[13];
        const det = a * d - b * c;
        if (det !== 0 && Number.isFinite(det)) {
          out = IDENT();
          out[0] = d / det; out[1] = -b / det; out[4] = -c / det; out[5] = a / det;
          out[12] = (c * f - d * e) / det; out[13] = (b * e - a * f) / det;
        }
      } else {
        const inv = new Array(16);
        inv[0] = m[5] * m[10] * m[15] - m[5] * m[11] * m[14] - m[9] * m[6] * m[15] + m[9] * m[7] * m[14] + m[13] * m[6] * m[11] - m[13] * m[7] * m[10];
        inv[4] = -m[4] * m[10] * m[15] + m[4] * m[11] * m[14] + m[8] * m[6] * m[15] - m[8] * m[7] * m[14] - m[12] * m[6] * m[11] + m[12] * m[7] * m[10];
        inv[8] = m[4] * m[9] * m[15] - m[4] * m[11] * m[13] - m[8] * m[5] * m[15] + m[8] * m[7] * m[13] + m[12] * m[5] * m[11] - m[12] * m[7] * m[9];
        inv[12] = -m[4] * m[9] * m[14] + m[4] * m[10] * m[13] + m[8] * m[5] * m[14] - m[8] * m[6] * m[13] - m[12] * m[5] * m[10] + m[12] * m[6] * m[9];
        inv[1] = -m[1] * m[10] * m[15] + m[1] * m[11] * m[14] + m[9] * m[2] * m[15] - m[9] * m[3] * m[14] - m[13] * m[2] * m[11] + m[13] * m[3] * m[10];
        inv[5] = m[0] * m[10] * m[15] - m[0] * m[11] * m[14] - m[8] * m[2] * m[15] + m[8] * m[3] * m[14] + m[12] * m[2] * m[11] - m[12] * m[3] * m[10];
        inv[9] = -m[0] * m[9] * m[15] + m[0] * m[11] * m[13] + m[8] * m[1] * m[15] - m[8] * m[3] * m[13] - m[12] * m[1] * m[11] + m[12] * m[3] * m[9];
        inv[13] = m[0] * m[9] * m[14] - m[0] * m[10] * m[13] - m[8] * m[1] * m[14] + m[8] * m[2] * m[13] + m[12] * m[1] * m[10] - m[12] * m[2] * m[9];
        inv[2] = m[1] * m[6] * m[15] - m[1] * m[7] * m[14] - m[5] * m[2] * m[15] + m[5] * m[3] * m[14] + m[13] * m[2] * m[7] - m[13] * m[3] * m[6];
        inv[6] = -m[0] * m[6] * m[15] + m[0] * m[7] * m[14] + m[4] * m[2] * m[15] - m[4] * m[3] * m[14] - m[12] * m[2] * m[7] + m[12] * m[3] * m[6];
        inv[10] = m[0] * m[5] * m[15] - m[0] * m[7] * m[13] - m[4] * m[1] * m[15] + m[4] * m[3] * m[13] + m[12] * m[1] * m[7] - m[12] * m[3] * m[5];
        inv[14] = -m[0] * m[5] * m[14] + m[0] * m[6] * m[13] + m[4] * m[1] * m[14] - m[4] * m[2] * m[13] - m[12] * m[1] * m[6] + m[12] * m[2] * m[5];
        inv[3] = -m[1] * m[6] * m[11] + m[1] * m[7] * m[10] + m[5] * m[2] * m[11] - m[5] * m[3] * m[10] - m[9] * m[2] * m[7] + m[9] * m[3] * m[6];
        inv[7] = m[0] * m[6] * m[11] - m[0] * m[7] * m[10] - m[4] * m[2] * m[11] + m[4] * m[3] * m[10] + m[8] * m[2] * m[7] - m[8] * m[3] * m[6];
        inv[11] = -m[0] * m[5] * m[11] + m[0] * m[7] * m[9] + m[4] * m[1] * m[11] - m[4] * m[3] * m[9] - m[8] * m[1] * m[7] + m[8] * m[3] * m[5];
        inv[15] = m[0] * m[5] * m[10] - m[0] * m[6] * m[9] - m[4] * m[1] * m[10] + m[4] * m[2] * m[9] + m[8] * m[1] * m[6] - m[8] * m[2] * m[5];
        const det = m[0] * inv[0] + m[1] * inv[4] + m[2] * inv[8] + m[3] * inv[12];
        if (det !== 0 && Number.isFinite(det)) out = inv.map((v) => v / det);
      }
      if (out) s.m = out;
      else { s.m = new Array(16).fill(NaN); s.d = false; }
      return this;
    }
    setMatrixValue(transformList) {
      const s = ms(this);
      needArgs(1, arguments.length, 'setMatrixValue');
      const { m, is2D } = parseTransform(String(transformList));
      s.m = m; s.d = is2D;
      return this;
    }
  }
  for (const n of Object.keys(ALIASES)) accessor(DOMMatrix.prototype, n, ALIASES[n], true);
  NAMES.forEach((n, i) => accessor(DOMMatrix.prototype, n, i, true));
  // (The setter above: 2D-subset members keep 2D mode; the rest clear it
  // unless set to their 2D value.)
  Object.defineProperty(DOMMatrixReadOnly.prototype, Symbol.toStringTag, { value: 'DOMMatrixReadOnly', configurable: true });
  Object.defineProperty(DOMMatrix.prototype, Symbol.toStringTag, { value: 'DOMMatrix', configurable: true });

  // ------------------------------------------------------------ DOMPoint
  const PS = new WeakMap();
  const ps = (o) => PS.get(o) || illegal();
  // DOMPointInit -> [x, y, z, w]
  function pointInit(p) {
    if (p === undefined || p === null) p = {};
    else if (typeof p !== 'object' && typeof p !== 'function') throw new TypeError('The provided value is not a valid DOMPointInit');
    const f = (v, d) => (v === undefined ? d : Number(v));
    return [f(p.x, 0), f(p.y, 0), f(p.z, 0), f(p.w, 1)];
  }
  function makePoint(C, x, y, z, w) {
    const o = Object.create(C.prototype);
    PS.set(o, [x, y, z, w]);
    return o;
  }
  class DOMPointReadOnly {
    constructor(x = 0, y = 0, z = 0, w = 1) { PS.set(this, [Number(x), Number(y), Number(z), Number(w)]); }
    static fromPoint(other = {}) { const p = pointInit(other); return makePoint(DOMPointReadOnly, p[0], p[1], p[2], p[3]); }
    get x() { return ps(this)[0]; } get y() { return ps(this)[1]; } get z() { return ps(this)[2]; } get w() { return ps(this)[3]; }
    matrixTransform(matrix = {}) {
      ps(this);
      const { m, is2D } = fixupInit(matrix);
      return make(DOMMatrixReadOnly, m, is2D).transformPoint(this);
    }
    toJSON() { const p = ps(this); return { x: p[0], y: p[1], z: p[2], w: p[3] }; }
  }
  class DOMPoint extends DOMPointReadOnly {
    static fromPoint(other = {}) { const p = pointInit(other); return makePoint(DOMPoint, p[0], p[1], p[2], p[3]); }
    get x() { return ps(this)[0]; } set x(v) { ps(this)[0] = Number(v); }
    get y() { return ps(this)[1]; } set y(v) { ps(this)[1] = Number(v); }
    get z() { return ps(this)[2]; } set z(v) { ps(this)[2] = Number(v); }
    get w() { return ps(this)[3]; } set w(v) { ps(this)[3] = Number(v); }
  }
  Object.defineProperty(DOMPointReadOnly.prototype, Symbol.toStringTag, { value: 'DOMPointReadOnly', configurable: true });
  Object.defineProperty(DOMPoint.prototype, Symbol.toStringTag, { value: 'DOMPoint', configurable: true });

  // ------------------------------------------------------------- DOMRect
  const RS = new WeakMap();
  const rs = (o) => RS.get(o) || illegal();
  const rectInit = (o) => {
    if (o === undefined || o === null) o = {};
    else if (typeof o !== 'object' && typeof o !== 'function') throw new TypeError('The provided value is not a valid DOMRectInit');
    const f = (v) => (v === undefined ? 0 : Number(v));
    return [f(o.x), f(o.y), f(o.width), f(o.height)];
  };
  function makeRect(C, x, y, w, h) {
    const o = Object.create(C.prototype);
    RS.set(o, [x, y, w, h]);
    return o;
  }
  class DOMRectReadOnly {
    constructor(x = 0, y = 0, width = 0, height = 0) { RS.set(this, [Number(x), Number(y), Number(width), Number(height)]); }
    static fromRect(other = {}) { const r = rectInit(other); return makeRect(DOMRectReadOnly, r[0], r[1], r[2], r[3]); }
    get x() { return rs(this)[0]; } get y() { return rs(this)[1]; }
    get width() { return rs(this)[2]; } get height() { return rs(this)[3]; }
    get top() { const r = rs(this); return Math.min(r[1], r[1] + r[3]); }
    get right() { const r = rs(this); return Math.max(r[0], r[0] + r[2]); }
    get bottom() { const r = rs(this); return Math.max(r[1], r[1] + r[3]); }
    get left() { const r = rs(this); return Math.min(r[0], r[0] + r[2]); }
    toJSON() { const r = rs(this); return { x: r[0], y: r[1], width: r[2], height: r[3], top: this.top, right: this.right, bottom: this.bottom, left: this.left }; }
  }
  class DOMRect extends DOMRectReadOnly {
    static fromRect(other = {}) { const r = rectInit(other); return makeRect(DOMRect, r[0], r[1], r[2], r[3]); }
    get x() { return rs(this)[0]; } set x(v) { rs(this)[0] = Number(v); }
    get y() { return rs(this)[1]; } set y(v) { rs(this)[1] = Number(v); }
    get width() { return rs(this)[2]; } set width(v) { rs(this)[2] = Number(v); }
    get height() { return rs(this)[3]; } set height(v) { rs(this)[3] = Number(v); }
  }
  Object.defineProperty(DOMRectReadOnly.prototype, Symbol.toStringTag, { value: 'DOMRectReadOnly', configurable: true });
  Object.defineProperty(DOMRect.prototype, Symbol.toStringTag, { value: 'DOMRect', configurable: true });
  const R = Symbol('rect');
  class DOMRectList {
    constructor() { throw new TypeError('Illegal constructor'); }
    get length() { return this[R].length; }
    item(index) { needArgs(1, arguments.length, 'item'); return this[R][index >>> 0] ?? null; }
    [Symbol.iterator]() { return this[R][Symbol.iterator](); }
  }
  Object.defineProperty(DOMRectList.prototype, Symbol.toStringTag, { value: 'DOMRectList', configurable: true });
  function makeRectList(rects) {
    const l = Object.create(DOMRectList.prototype);
    Object.defineProperty(l, R, { value: rects });
    rects.forEach((r, i) => Object.defineProperty(l, i, { value: r, enumerable: true }));
    return l;
  }

  // ------------------------------------------------------------- DOMQuad
  const QS = new WeakMap();
  const qs = (o) => QS.get(o) || illegal();
  const toPoint = (p) => { const v = pointInit(p); return makePoint(DOMPoint, v[0], v[1], v[2], v[3]); };
  class DOMQuad {
    constructor(p1 = {}, p2 = {}, p3 = {}, p4 = {}) { QS.set(this, [toPoint(p1), toPoint(p2), toPoint(p3), toPoint(p4)]); }
    static fromRect(other = {}) {
      const [x, y, w, h] = rectInit(other);
      return new DOMQuad({ x, y }, { x: x + w, y }, { x: x + w, y: y + h }, { x, y: y + h });
    }
    static fromQuad(other = {}) {
      if (other === null) other = {};
      else if (typeof other !== 'object' && typeof other !== 'function') throw new TypeError('The provided value is not a valid DOMQuadInit');
      return new DOMQuad(other.p1, other.p2, other.p3, other.p4);
    }
    get p1() { return qs(this)[0]; } get p2() { return qs(this)[1]; } get p3() { return qs(this)[2]; } get p4() { return qs(this)[3]; }
    getBounds() {
      const q = qs(this);
      const xs = q.map((p) => p.x), ys = q.map((p) => p.y);
      const x = Math.min(...xs), y = Math.min(...ys);
      return makeRect(DOMRect, x, y, Math.max(...xs) - x, Math.max(...ys) - y);
    }
    toJSON() { const q = qs(this); return { p1: q[0], p2: q[1], p3: q[2], p4: q[3] }; }
  }
  Object.defineProperty(DOMQuad.prototype, Symbol.toStringTag, { value: 'DOMQuad', configurable: true });

  define('DOMMatrixReadOnly', DOMMatrixReadOnly);
  define('DOMMatrix', DOMMatrix);
  define('WebKitCSSMatrix', DOMMatrix);
  define('SVGMatrix', DOMMatrix);
  define('DOMPointReadOnly', DOMPointReadOnly);
  define('DOMPoint', DOMPoint);
  define('SVGPoint', DOMPoint);
  define('DOMRectReadOnly', DOMRectReadOnly);
  define('DOMRect', DOMRect);
  define('SVGRect', DOMRect);
  define('DOMRectList', DOMRectList);
  define('DOMQuad', DOMQuad);
  // Natives build rects / rect lists through these.
  g.__rhNative.setFactory('rect', (x, y, w, h) => makeRect(DOMRect, x, y, w, h));
  g.__rhNative.makeRectList = makeRectList;
  g.__rhNative.setFactory('rectList', (rects) => makeRectList(Array.from(rects)));
  // A worker scope has no CSS parsing: no string constructor, no
  // setMatrixValue, no WebKitCSSMatrix alias and the default stringifier
  // (worker.js calls this).
  g.__rhNative.geometryForWorker = () => {
    inWorker = true;
    delete DOMMatrix.prototype.setMatrixValue;
    delete DOMMatrixReadOnly.prototype.toString;
    delete g.WebKitCSSMatrix;
    delete g.SVGMatrix; delete g.SVGPoint; delete g.SVGRect;
  };
  // Structured clone (postMessage, structuredClone, IndexedDB): the
  // serialization steps read the internal slots, never the attributes.
  if (codec && codec.platform) {
    // Bound before any page script: these run over decoded records.
    const uncurry = Function.prototype.bind.bind(Function.prototype.call);
    const has = uncurry(WeakMap.prototype.has), get = uncurry(WeakMap.prototype.get), set = uncurry(WeakMap.prototype.set);
    const inherits = uncurry(Object.prototype.isPrototypeOf);
    const create = Object.create, defineSlot = Object.defineProperty, same = Object.is, text = String, number = Number;
    const MatrixP = DOMMatrix.prototype, MatrixRO = DOMMatrixReadOnly.prototype, PointP = DOMPoint.prototype,
      PointRO = DOMPointReadOnly.prototype, RectP = DOMRect.prototype, RectRO = DOMRectReadOnly.prototype,
      QuadP = DOMQuad.prototype, RectListP = DOMRectList.prototype;
    const DOMExceptionC = DOMException;
    const enc = (x) => (same(x, -0) ? '-0' : text(x));
    const map = (list, f) => {
      const out = [];
      for (let i = 0; i < list.length; i++) defineSlot(out, i, { __proto__: null, value: f(list[i]), writable: true, enumerable: true, configurable: true });
      return out;
    };
    const object = (prototype, store, state) => { const o = create(prototype); set(store, o, state); return o; };
    const point = (prototype, r) => object(prototype, PS, [number(r[0]), number(r[1]), number(r[2]), number(r[3])]);
    const kinds = [
      ['DOMPoint', PS, PointP, PointP],
      ['DOMPointReadOnly', PS, PointRO, null],
      ['DOMRect', RS, RectP, RectP],
      ['DOMRectReadOnly', RS, RectRO, null],
    ];
    for (let i = 0; i < kinds.length; i++) {
      const kind = kinds[i][0], store = kinds[i][1], prototype = kinds[i][2], only = kinds[i][3];
      codec.platform.push({
        kind,
        encode: (v) => (has(store, v) && (only === null || inherits(only, v)) ? map(get(store, v), enc) : null),
        // (Points and rectangles are both four numbers in their own store.)
        decode: (r) => object(prototype, store, [number(r[0]), number(r[1]), number(r[2]), number(r[3])]),
      });
    }
    codec.platform.push({
      kind: 'DOMMatrix',
      encode(v) {
        const s = get(MS, v);
        if (!s) return null;
        const m = s.m;
        return { w: inherits(MatrixP, v), d: s.d, m: map(s.d ? [m[0], m[1], m[4], m[5], m[12], m[13]] : m, enc) };
      },
      decode(r) {
        const m = map(r.m, number);
        const state = m.length === 6
          ? { m: [m[0], m[1], 0, 0, m[2], m[3], 0, 0, 0, 0, 1, 0, m[4], m[5], 0, 1], d: true }
          : { m, d: false };
        return object(r.w ? MatrixP : MatrixRO, MS, state);
      },
    });
    // (A DOMRectList is a platform object that is not serializable.)
    codec.platform.push({
      kind: 'DOMRectList',
      encode(v) {
        if (inherits(RectListP, v)) throw new DOMExceptionC('DOMRectList could not be cloned.', 'DataCloneError');
        return null;
      },
      decode() { return undefined; },
    });
    codec.platform.push({
      kind: 'DOMQuad',
      encode(v) { const q = get(QS, v); return q ? map(q, (p) => map(get(PS, p), enc)) : null; },
      decode(r) { return object(QuadP, QS, map(r, (a) => point(PointP, a))); },
    });
  }
})();

// ------------------------------------------------- HTML table DOM API
// (HTML §4.9: caption/tHead/tFoot, create*/delete*, rows in header /
// body / footer order, insertRow/deleteRow, sectionRowIndex...)
(function () {
  'use strict';
  const g = globalThis;
  const T = g.HTMLTableElement && g.HTMLTableElement.prototype;
  const S = g.HTMLTableSectionElement && g.HTMLTableSectionElement.prototype;
  const R = g.HTMLTableRowElement && g.HTMLTableRowElement.prototype;
  if (!T || !S || !R) return;
  const tagOf = (n) => (n && n.nodeType === 1 ? String(n.localName || n.tagName).toLowerCase() : '');
  const kids = (n, tag) => Array.prototype.filter.call(n.childNodes, (c) => tagOf(c) === tag);
  const first = (n, tag) => kids(n, tag)[0] || null;
  const coll = (list) => {
    list.item = (i) => list[i] || null;
    list.namedItem = (name) => list.find((e) => e.id === name || e.getAttribute('name') === name) || null;
    return list;
  };
  const indexError = () => {
    try { return new DOMException('Index out of range', 'IndexSizeError'); } catch (e) { const err = new Error('IndexSizeError'); err.code = 1; return err; }
  };
  const hierarchyError = () => {
    try { return new DOMException('Wrong element type', 'HierarchyRequestError'); } catch (e) { const err = new Error('HierarchyRequestError'); err.code = 3; return err; }
  };
  const acc = (proto, name, get, set) => { try { Object.defineProperty(proto, name, { get, set, configurable: true, enumerable: true }); } catch (e) {} };
  const tableRows = (t) => {
    const out = [];
    const head = first(t, 'thead');
    const foot = first(t, 'tfoot');
    if (head) out.push(...kids(head, 'tr'));
    for (const c of t.childNodes) {
      const tg = tagOf(c);
      if (tg === 'tr') out.push(c);
      else if (tg === 'tbody') out.push(...kids(c, 'tr'));
    }
    if (foot) out.push(...kids(foot, 'tr'));
    return out;
  };
  acc(T, 'caption', function () { return first(this, 'caption'); }, function (v) {
    const old = first(this, 'caption');
    if (old === v) return;
    if (old) this.removeChild(old);
    if (v) {
      if (tagOf(v) !== 'caption') throw hierarchyError();
      this.insertBefore(v, this.firstChild);
    }
  });
  const section = (tag) => [function () { return first(this, tag); }, function (v) {
    const old = first(this, tag);
    if (old === v) return;
    if (v && tagOf(v) !== tag) throw hierarchyError();
    if (old) this.removeChild(old);
    if (!v) return;
    if (tag === 'thead') {
      const ref = Array.prototype.find.call(this.childNodes, (c) => c.nodeType === 1 && tagOf(c) !== 'caption' && tagOf(c) !== 'colgroup');
      this.insertBefore(v, ref || null);
    } else {
      this.appendChild(v);
    }
  }];
  acc(T, 'tHead', ...section('thead'));
  acc(T, 'tFoot', ...section('tfoot'));
  acc(T, 'tBodies', function () { return coll(kids(this, 'tbody')); });
  acc(T, 'rows', function () { return coll(tableRows(this)); });
  T.createCaption = function () {
    let c = first(this, 'caption');
    if (!c) {
      c = this.ownerDocument.createElement('caption');
      this.insertBefore(c, this.firstChild);
    }
    return c;
  };
  T.deleteCaption = function () { const c = first(this, 'caption'); if (c) this.removeChild(c); };
  T.createTHead = function () {
    let h = first(this, 'thead');
    if (!h) {
      h = this.ownerDocument.createElement('thead');
      this.tHead = h;
    }
    return h;
  };
  T.deleteTHead = function () { const h = first(this, 'thead'); if (h) this.removeChild(h); };
  T.createTFoot = function () {
    let f = first(this, 'tfoot');
    if (!f) {
      f = this.ownerDocument.createElement('tfoot');
      this.appendChild(f);
    }
    return f;
  };
  T.deleteTFoot = function () { const f = first(this, 'tfoot'); if (f) this.removeChild(f); };
  T.createTBody = function () {
    const b = this.ownerDocument.createElement('tbody');
    const bodies = kids(this, 'tbody');
    const last = bodies[bodies.length - 1];
    this.insertBefore(b, last ? last.nextSibling : null);
    return b;
  };
  T.insertRow = function (index) {
    index = index === undefined ? -1 : Math.trunc(Number(index)) || 0;
    const rows = tableRows(this);
    if (index < -1 || index > rows.length) throw indexError();
    const tr = this.ownerDocument.createElement('tr');
    if (rows.length === 0) {
      const bodies = kids(this, 'tbody');
      if (bodies.length) bodies[bodies.length - 1].appendChild(tr);
      else this.appendChild(this.ownerDocument.createElement('tbody')).appendChild(tr);
    } else if (index === -1 || index === rows.length) {
      const last = rows[rows.length - 1];
      last.parentNode.insertBefore(tr, last.nextSibling);
    } else {
      rows[index].parentNode.insertBefore(tr, rows[index]);
    }
    return tr;
  };
  T.deleteRow = function (index) {
    const rows = tableRows(this);
    index = Math.trunc(Number(index)) || 0;
    if (index === -1) index = rows.length - 1;
    if (index < 0 || index >= rows.length) { if (index === -1 && rows.length === 0) return; throw indexError(); }
    rows[index].parentNode.removeChild(rows[index]);
  };
  acc(S, 'rows', function () { return coll(kids(this, 'tr')); });
  S.insertRow = function (index) {
    index = index === undefined ? -1 : Math.trunc(Number(index)) || 0;
    const rows = kids(this, 'tr');
    if (index < -1 || index > rows.length) throw indexError();
    const tr = this.ownerDocument.createElement('tr');
    this.insertBefore(tr, index === -1 || index === rows.length ? null : rows[index]);
    return tr;
  };
  S.deleteRow = function (index) {
    const rows = kids(this, 'tr');
    index = Math.trunc(Number(index)) || 0;
    if (index === -1) index = rows.length - 1;
    if (index < 0 || index >= rows.length) { if (rows.length === 0) return; throw indexError(); }
    this.removeChild(rows[index]);
  };
  acc(R, 'cells', function () { return coll(Array.prototype.filter.call(this.childNodes, (c) => tagOf(c) === 'td' || tagOf(c) === 'th')); });
  acc(R, 'rowIndex', function () {
    let p = this.parentNode;
    if (p && tagOf(p) !== 'table') p = p.parentNode;
    if (!p || tagOf(p) !== 'table') return -1;
    return tableRows(p).indexOf(this);
  });
  acc(R, 'sectionRowIndex', function () {
    const p = this.parentNode;
    if (!p) return -1;
    return kids(p, 'tr').indexOf(this);
  });
  R.insertCell = function (index) {
    index = index === undefined ? -1 : Math.trunc(Number(index)) || 0;
    const cells = this.cells;
    if (index < -1 || index > cells.length) throw indexError();
    const td = this.ownerDocument.createElement('td');
    this.insertBefore(td, index === -1 || index === cells.length ? null : cells[index]);
    return td;
  };
  R.deleteCell = function (index) {
    const cells = this.cells;
    index = Math.trunc(Number(index)) || 0;
    if (index === -1) index = cells.length - 1;
    if (index < 0 || index >= cells.length) { if (cells.length === 0) return; throw indexError(); }
    this.removeChild(cells[index]);
  };
})();

// --------------------------------------------- legacy event initialisers
(function () {
  'use strict';
  const g = globalThis;
  const U = g.UIEvent && g.UIEvent.prototype;
  if (U && !U.initUIEvent) {
    U.initUIEvent = function (type, bubbles, cancelable, view, detail) {
      this.initEvent(type, bubbles, cancelable);
      Object.defineProperty(this, 'view', { value: view === undefined ? null : view, configurable: true });
      Object.defineProperty(this, 'detail', { value: Number(detail) || 0, configurable: true });
    };
  }
})();
