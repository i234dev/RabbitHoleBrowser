// Canvas 2D (HTML §4.12.5): CanvasRenderingContext2D / OffscreenCanvas /
// OffscreenCanvasRenderingContext2D drawing through the native rasterizer
// (crates/gfx: anti-aliased fill/stroke, dashes, clipping, gradients,
// patterns, compositing/blend modes, shadows, image drawing, text with the
// engine fonts), Path2D (incl. SVG path data), TextMetrics, ImageData,
// ImageBitmap / createImageBitmap, ImageBitmapRenderingContext, toDataURL /
// toBlob (PNG, JPEG). The bitmap of a connected <canvas> is handed to the
// engine for painting. Experimental software WebGL1 is in webgl.js;
// WebGL2 / WebGPU contexts remain unavailable.
//
// Loaded on first use (lazy.js): the interfaces become globals and the
// __rhNative hooks are defined then; the HTMLCanvasElement members,
// createImageBitmap and the clone codec entries are installed eagerly and
// call into __hooks.
(function (bindings, exports) {
  'use strict';
  // The engine's own timers and the interfaces as they were at startup:
  // a page may replace or remove the globals before the first use.
  const { g, N, setTimeout, queueMicrotask, defineProperty, getOwnPropertyDescriptor, Symbol, Map, Set, WeakMap, cloneCodec } = bindings;
  const HTMLCanvasElement = bindings.HTMLCanvasElementC, HTMLImageElement = bindings.HTMLImageElementC, HTMLVideoElement = bindings.HTMLVideoElementC;
  const define = (name, value) => defineProperty(exports, name, { value, writable: true, configurable: true });
  const hidden = (o, k, v) => defineProperty(o, k, { value: v, writable: true, configurable: true });
  const hooks = {};
  defineProperty(exports, '__hooks', { value: hooks });
  const isA = (x, C) => typeof C === 'function' && x instanceof C;
  const tag = (C, name) => defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const S = Symbol('canvas');
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const domError = (msg, name) => new g.DOMException(msg, name);

  // -------------------------------------------------------------- colors
  const NAMED = { black: '000000', white: 'ffffff', red: 'ff0000', green: '008000', blue: '0000ff', yellow: 'ffff00', cyan: '00ffff', aqua: '00ffff', magenta: 'ff00ff', fuchsia: 'ff00ff', gray: '808080', grey: '808080', silver: 'c0c0c0', maroon: '800000', olive: '808000', lime: '00ff00', navy: '000080', purple: '800080', teal: '008080', orange: 'ffa500', pink: 'ffc0cb', brown: 'a52a2a', gold: 'ffd700', indigo: '4b0082', violet: 'ee82ee', coral: 'ff7f50', salmon: 'fa8072', tomato: 'ff6347', crimson: 'dc143c', darkgray: 'a9a9a9', lightgray: 'd3d3d3', darkblue: '00008b', darkred: '8b0000', darkgreen: '006400', lightblue: 'add8e6', lightgreen: '90ee90', beige: 'f5f5dc', khaki: 'f0e68c', turquoise: '40e0d0', chocolate: 'd2691e', tan: 'd2b48c', skyblue: '87ceeb', steelblue: '4682b4', slategray: '708090', whitesmoke: 'f5f5f5', ivory: 'fffff0', lavender: 'e6e6fa', plum: 'dda0dd', orchid: 'da70d6', royalblue: '4169e1', dodgerblue: '1e90ff', firebrick: 'b22222', seagreen: '2e8b57', forestgreen: '228b22', hotpink: 'ff69b4', deeppink: 'ff1493', midnightblue: '191970', darkorange: 'ff8c00', rebeccapurple: '663399' };
  // `noContext`: no style context (OffscreenCanvas), where colors
  // depending on one (font-relative lengths) are invalid.
  function parseColor(str, noContext) {
    let s = String(str).trim().toLowerCase();
    if (s === 'transparent') return [0, 0, 0, 0];
    if (NAMED[s]) s = '#' + NAMED[s];
    let m;
    if ((m = /^#([0-9a-f]{3,8})$/.exec(s))) {
      let h = m[1];
      if (h.length === 3 || h.length === 4) h = h.split('').map((c) => c + c).join('');
      if (h.length !== 6 && h.length !== 8) return null;
      return [parseInt(h.slice(0, 2), 16), parseInt(h.slice(2, 4), 16), parseInt(h.slice(4, 6), 16), h.length === 8 ? parseInt(h.slice(6, 8), 16) / 255 : 1];
    }
    // The common legacy form `rgb(r, g, b)` / `rgba(r, g, b, a)` with
    // integer channels and a plain decimal alpha, parsed here (charts set
    // many distinct ones); everything else goes to the CSS parser.
    if (s.charCodeAt(0) === 114) { const f = legacyRgb(s); if (f) return f; }
    // Every other CSS color (functions, named, Color 4/5), gamut mapped.
    const r = N.canvasColor(s, !!noContext);
    if (!r) return null;
    const c = r.slice(0, 4);
    // Non-legacy colors (color-mix(), relative colors, color(), lab(), ...)
    // serialize as color(srgb r g b [/ a]).
    if (r[4] === false) {
      const num = (x) => String(+x.toFixed(6));
      defineProperty(c, 'css', { value: `color(srgb ${num(r[5])} ${num(r[6])} ${num(r[7])}${c[3] < 1 ? ' / ' + num(c[3]) : ''})` });
    }
    return c;
  }
  // `rgb(` / `rgba(` with comma-separated unsigned integers and an optional
  // unsigned decimal alpha (no exponents, signs or percentages), else null.
  function legacyRgb(s) {
    const open = s.startsWith('rgba(') ? 5 : s.startsWith('rgb(') ? 4 : 0;
    if (!open || s.charCodeAt(s.length - 1) !== 41) return null;
    const out = [0, 0, 0, 1];
    let k = 0, i = open;
    const end = s.length - 1;
    while (true) {
      while (i < end && s.charCodeAt(i) === 32) i++;
      const start = i;
      let v = 0, digits = 0, dot = false, fracDigits = 0;
      for (; i < end; i++) {
        const c = s.charCodeAt(i);
        if (c >= 48 && c <= 57) { if (dot) fracDigits++; else v = v * 10 + (c - 48); digits++; }
        else if (c === 46 && !dot && k === 3) dot = true;
        else break;
      }
      if (!digits || (dot && !fracDigits)) return null;
      out[k] = k < 3 ? Math.min(255, v) : Math.min(1, dot ? parseFloat(s.slice(start, i)) : v);
      k++;
      while (i < end && s.charCodeAt(i) === 32) i++;
      if (i === end) break;
      if (s.charCodeAt(i) !== 44 || k === 4) return null;
      i++;
    }
    return k === 3 || k === 4 ? out : null;
  }
  // Parsed colors by source text: [serialization, rgba] or null. Pages
  // set the same few colors over and over.
  const colorCache = new Map();
  // A color for a 2D context: `currentcolor` is the canvas element's
  // computed color when it has one (black otherwise).
  // (Without a regular expression or a lower-cased copy per color set.)
  function isCurrentColor(text) {
    if (text.length < 12 || text.length > 64 || text.indexOf('(') >= 0) return false;
    return text.trim().toLowerCase() === 'currentcolor';
  }
  function contextColor(ctx, v) {
    const el = ctx[S].el;
    let e, text = String(v);
    if (el && isCurrentColor(text)) {
      let c = null;
      try { if (el.isConnected && g.getComputedStyle) c = g.getComputedStyle(el).color; } catch (e2) {}
      text = c || 'black';
      e = parseColorCached(text, false);
    } else e = parseColorCached(v, !el);
    // Painted in the canvas's color space (the serialization stays sRGB).
    const space = surfaceSpace(ctx[S].surface);
    if (e && space !== 'srgb') {
      const wide = N.canvasColor(text, !el, space);
      const rgb = wide ? wide.slice(0, 3) : convertRgb8(e[1], 'srgb', space);
      e = [e[0], Object.freeze(rgb.concat([e[1][3]]))];
    }
    return e;
  }
  function parseColorCached(v, noContext) {
    const s = String(v);
    const key = noContext ? '\u0001' + s : s;
    let e = colorCache.get(key);
    if (e === undefined) {
      const c = parseColor(s, noContext);
      e = c ? [serializeColor(c), Object.freeze(c)] : null;
      if (colorCache.size >= 512) colorCache.clear();
      colorCache.set(key, e);
    }
    return e;
  }
  function serializeColor(c) {
    if (c.css) return c.css;
    const hex = (v) => v.toString(16).padStart(2, '0');
    return c[3] === 1 ? `#${hex(c[0])}${hex(c[1])}${hex(c[2])}` : `rgba(${c[0]}, ${c[1]}, ${c[2]}, ${+c[3].toFixed(3)})`;
  }

  // ---------------------------------------------- gradients and patterns

  // ---------------------------------------------- gradients and patterns
  class CanvasGradient {
    constructor() { ILLEGAL(); }
    addColorStop(offset, color) {
      offset = +offset;
      if (!Number.isFinite(offset)) throw new TypeError("Failed to execute 'addColorStop' on 'CanvasGradient': The provided double value is non-finite.");
      if (!(offset >= 0 && offset <= 1)) throw domError(`Failed to execute 'addColorStop' on 'CanvasGradient': The provided value (${offset}) is outside the range (0.0, 1.0).`, 'IndexSizeError');
      const e = parseColorCached(color, this[S].noContext), c = e && e[1];
      if (!c) throw domError(`Failed to execute 'addColorStop' on 'CanvasGradient': The value provided ('${color}') could not be parsed as a color.`, 'SyntaxError');
      const stops = this[S].stops;
      let i = stops.length;
      while (i > 0 && stops[i - 1][0] > offset) i--;
      stops.splice(i, 0, [offset, c]);
    }
  }
  tag(CanvasGradient, 'CanvasGradient');
  class CanvasPattern {
    constructor() { ILLEGAL(); }
    setTransform(m = {}) { const x = g.DOMMatrix.fromMatrix(m); this[S].matrix = [x.a, x.b, x.c, x.d, x.e, x.f]; }
  }
  tag(CanvasPattern, 'CanvasPattern');
  const F64 = (a) => new Float64Array(a);
  const imageSize = Symbol('canvas image dimensions');
  function paintOf(style, solid) {
    if (style instanceof CanvasGradient) {
      const st = style[S];
      // Degenerate gradients (a linear one whose points coincide, a radial
      // one with equal circles) paint nothing.
      if ((st.type === 'linear' && st.x0 === st.x1 && st.y0 === st.y1) || (st.type === 'radial' && st.x0 === st.x1 && st.y0 === st.y1 && st.r0 === st.r1)) return { kind: 'solid', color: F64([0, 0, 0, 0]) };
      const stops = F64(st.stops.flatMap(([o, c]) => [o, c[0], c[1], c[2], c[3]]));
      return Object.assign({}, st, { kind: st.type, stops });
    }
    if (style instanceof CanvasPattern) {
      const st = style[S];
      let matrix = st.matrix;
      // The pattern transform follows the mapping from raster pixels to
      // SVG coordinates, even after CanvasPattern.setTransform().
      if (st.vectorScale) {
        const [sx, sy] = st.vectorScale;
        const [a,b,c,d,e,f] = matrix || [1,0,0,1,0,0];
        matrix = [a*sx, b*sx, c*sy, d*sy, e, f];
      }
      return { kind: 'pattern', width: st.src.width, height: st.src.height, data: st.src.data, repetition: st.repetition, matrix: matrix ? F64(matrix) : null };
    }
    return { kind: 'solid', color: F64(solid) };
  }

  // ----------------------------------------------------------------- paths
  // A path records ops (0 move, 1 line, 2 quad, 3 cubic, 4 close) with
  // points mapped by `map` (the context transform for the current path,
  // identity for Path2D objects, which are in user space).
  const IDENT = [1, 0, 0, 1, 0, 0];
  function newPathState(map) { return { ops: [], map: map || null, last: null, start: null }; }
  function mapPt(st, x, y) { const m = st.map ? st.map() : IDENT; return [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]]; }
  // (No rest array or callback per call.)
  function ok() { for (let i = 0; i < arguments.length; i++) if (!Number.isFinite(arguments[i])) return false; return true; }
  // Fixed-arity forms for the hot operations (no rest array per call).
  const fin = Number.isFinite;
  const ok2 = (a, b) => fin(a) && fin(b);
  const ok4 = (a, b, c, d) => fin(a) && fin(b) && fin(c) && fin(d);
  const ok6 = (a, b, c, d, e, f) => fin(a) && fin(b) && fin(c) && fin(d) && fin(e) && fin(f);
  const P = {
    moveTo(st, x, y) { if (!ok2(x, y)) return; const p = mapPt(st, x, y); st.ops.push(0, p[0], p[1]); st.last = [x, y]; st.start = [x, y]; },
    lineTo(st, x, y) { if (!ok2(x, y)) return; if (!st.last) { P.moveTo(st, x, y); return; } const p = mapPt(st, x, y); st.ops.push(1, p[0], p[1]); st.last = [x, y]; },
    quadraticCurveTo(st, cx, cy, x, y) { if (!ok4(cx, cy, x, y)) return; if (!st.last) P.moveTo(st, cx, cy); const c = mapPt(st, cx, cy), p = mapPt(st, x, y); st.ops.push(2, c[0], c[1], p[0], p[1]); st.last = [x, y]; },
    bezierCurveTo(st, a, b, c, d, x, y) { if (!ok6(a, b, c, d, x, y)) return; if (!st.last) P.moveTo(st, a, b); const c1 = mapPt(st, a, b), c2 = mapPt(st, c, d), p = mapPt(st, x, y); st.ops.push(3, c1[0], c1[1], c2[0], c2[1], p[0], p[1]); st.last = [x, y]; },
    closePath(st) { if (!st.last) return; st.ops.push(4); st.last = st.start; },
    ellipse(st, x, y, rx, ry, rot, a0, a1, ccw = false) {
      if (!(ok4(x, y, rx, ry) && fin(rot) && fin(a0) && fin(a1))) return;
      if (rx < 0 || ry < 0) throw domError(`The ${rx < 0 ? 'major' : 'minor'}-axis radius provided (${rx < 0 ? rx : ry}) is negative.`, 'IndexSizeError');
      const TAU = Math.PI * 2;
      let sweep = a1 - a0;
      if (!ccw && sweep >= TAU) sweep = TAU;
      else if (ccw && -sweep >= TAU) sweep = -TAU;
      else { if (!ccw && sweep < 0) sweep = (sweep % TAU) + TAU; if (ccw && sweep > 0) sweep = (sweep % TAU) - TAU; }
      const cr = Math.cos(rot), sr = Math.sin(rot);
      const pt = (a) => { const ex = rx * Math.cos(a), ey = ry * Math.sin(a); return [x + ex * cr - ey * sr, y + ex * sr + ey * cr]; };
      const d = (a) => { const ex = -rx * Math.sin(a), ey = ry * Math.cos(a); return [ex * cr - ey * sr, ex * sr + ey * cr]; };
      const p0 = pt(a0);
      if (st.last) P.lineTo(st, p0[0], p0[1]); else P.moveTo(st, p0[0], p0[1]);
      const n = Math.max(1, Math.ceil(Math.abs(sweep) / (Math.PI / 2)));
      const step = sweep / n, k = (4 / 3) * Math.tan(step / 4);
      for (let i = 0; i < n; i++) {
        const s = a0 + step * i, e = s + step;
        const ps = pt(s), pe = pt(e), ds = d(s), de = d(e);
        P.bezierCurveTo(st, ps[0] + k * ds[0], ps[1] + k * ds[1], pe[0] - k * de[0], pe[1] - k * de[1], pe[0], pe[1]);
      }
    },
    arc(st, x, y, r, a0, a1, ccw = false) {
      // Non-finite arguments are ignored before the radius is checked.
      if (!(fin(+x) && fin(+y) && fin(+r) && fin(+a0) && fin(+a1))) return;
      if (r < 0) throw domError(`The radius provided (${r}) is negative.`, 'IndexSizeError');
      P.ellipse(st, x, y, r, r, 0, a0, a1, ccw);
    },
    arcTo(st, x1, y1, x2, y2, r) {
      if (!ok(x1, y1, x2, y2, r)) return;
      if (r < 0) throw domError(`The radius provided (${r}) is negative.`, 'IndexSizeError');
      if (!st.last) P.moveTo(st, x1, y1);
      const [x0, y0] = st.last;
      const v1 = [x0 - x1, y0 - y1], v2 = [x2 - x1, y2 - y1];
      const l1 = Math.hypot(...v1), l2 = Math.hypot(...v2);
      const cross = v1[0] * v2[1] - v1[1] * v2[0];
      if (!l1 || !l2 || !r || Math.abs(cross) < 1e-9) { P.lineTo(st, x1, y1); return; }
      const ang = Math.acos(Math.max(-1, Math.min(1, (v1[0] * v2[0] + v1[1] * v2[1]) / (l1 * l2))));
      const dd = r / Math.tan(ang / 2);
      const t1 = [x1 + (v1[0] / l1) * dd, y1 + (v1[1] / l1) * dd], t2 = [x1 + (v2[0] / l2) * dd, y1 + (v2[1] / l2) * dd];
      const bis = [v1[0] / l1 + v2[0] / l2, v1[1] / l1 + v2[1] / l2], bl = Math.hypot(...bis);
      const dc = r / Math.sin(ang / 2);
      const c = [x1 + (bis[0] / bl) * dc, y1 + (bis[1] / bl) * dc];
      P.lineTo(st, t1[0], t1[1]);
      P.ellipse(st, c[0], c[1], r, r, 0, Math.atan2(t1[1] - c[1], t1[0] - c[0]), Math.atan2(t2[1] - c[1], t2[0] - c[0]), cross > 0);
    },
    rect(st, x, y, w, h) { if (!ok4(x, y, w, h)) return; P.moveTo(st, x, y); P.lineTo(st, x + w, y); P.lineTo(st, x + w, y + h); P.lineTo(st, x, y + h); P.closePath(st); },
    // HTML "roundRect(x, y, w, h, radii)": radii are numbers or
    // DOMPointInit (elliptical corners); negative sizes mirror the corners.
    roundRect(st, x, y, w, h, radii = 0) {
      if (!ok4(x, y, w, h)) return;
      x = +x; y = +y; w = +w; h = +h;
      const list = (radii !== null && typeof radii === 'object' && typeof radii[Symbol.iterator] === 'function') ? Array.from(radii) : [radii];
      if (list.length < 1 || list.length > 4) throw new RangeError(`Failed to execute 'roundRect': ${list.length} radii provided. Between one and four radii are necessary.`);
      const norm = [];
      let skip = false;
      for (const v of list) {
        if (v !== null && typeof v === 'object') {
          const rx = v.x === undefined ? 0 : +v.x, ry = v.y === undefined ? 0 : +v.y;
          if (!Number.isFinite(rx) || !Number.isFinite(ry)) { skip = true; continue; }
          if (rx < 0 || ry < 0) throw new RangeError(`Failed to execute 'roundRect': X and Y radii must be positive.`);
          norm.push([rx, ry]);
        } else {
          const r = +v;
          if (!Number.isFinite(r)) { skip = true; continue; }
          if (r < 0) throw new RangeError("Failed to execute 'roundRect': Radius value is negative.");
          norm.push([r, r]);
        }
      }
      if (skip) return;
      const n = norm.length;
      let [ul, ur, lr, ll] = n === 1 ? [norm[0], norm[0], norm[0], norm[0]] : n === 2 ? [norm[0], norm[1], norm[0], norm[1]] : n === 3 ? [norm[0], norm[1], norm[2], norm[1]] : norm;
      if (w < 0) { [ul, ur] = [ur, ul]; [ll, lr] = [lr, ll]; }
      if (h < 0) { [ul, ll] = [ll, ul]; [ur, lr] = [lr, ur]; }
      const top = ul[0] + ur[0], right = ur[1] + lr[1], bottom = lr[0] + ll[0], left = ul[1] + ll[1];
      const fit = (len, sum) => (sum > 0 ? Math.abs(len) / sum : Infinity);
      const f = Math.min(1, fit(w, top), fit(h, right), fit(w, bottom), fit(h, left));
      [ul, ur, lr, ll] = [ul, ur, lr, ll].map((r) => [r[0] * f, r[1] * f]);
      const sx = w < 0 ? -1 : 1, sy = h < 0 ? -1 : 1;
      const corner = (cx, cy, r, fromX, fromY, toX, toY) => {
        if (r[0] > 0 && r[1] > 0) {
          const a0 = Math.atan2((fromY - cy) / r[1], (fromX - cx) / r[0]);
          const a1 = Math.atan2((toY - cy) / r[1], (toX - cx) / r[0]);
          P.ellipse(st, cx, cy, r[0], r[1], 0, a0, a1, sx * sy < 0);
        } else P.lineTo(st, toX, toY);
      };
      P.moveTo(st, x + sx * ul[0], y);
      P.lineTo(st, x + w - sx * ur[0], y);
      corner(x + w - sx * ur[0], y + sy * ur[1], ur, x + w - sx * ur[0], y, x + w, y + sy * ur[1]);
      P.lineTo(st, x + w, y + h - sy * lr[1]);
      corner(x + w - sx * lr[0], y + h - sy * lr[1], lr, x + w, y + h - sy * lr[1], x + w - sx * lr[0], y + h);
      P.lineTo(st, x + sx * ll[0], y + h);
      corner(x + sx * ll[0], y + h - sy * ll[1], ll, x + sx * ll[0], y + h, x, y + h - sy * ll[1]);
      P.lineTo(st, x, y + sy * ul[1]);
      corner(x + sx * ul[0], y + sy * ul[1], ul, x, y + sy * ul[1], x + sx * ul[0], y);
      P.closePath(st);
      P.moveTo(st, x, y);
    },
  };
  class Path2D {
    constructor(arg) {
      const p = Object.create(new.target ? new.target.prototype : Path2D.prototype);
      hidden(p, S, newPathState(null));
      if (arg instanceof Path2D) { p[S].ops = arg[S].ops.slice(); p[S].last = arg[S].last; p[S].start = arg[S].start; }
      else if (typeof arg === 'string') parseSvgPath(p[S], arg);
      return p;
    }
    addPath(path, m) {
      const mat = m ? g.DOMMatrix.fromMatrix(m) : null;
      const t = mat ? [mat.a, mat.b, mat.c, mat.d, mat.e, mat.f] : IDENT;
      if (!t.every(Number.isFinite)) return;
      this[S].ops.push(...transformOps(path[S].ops, t));
    }
  }
  // The path methods of Path2D and of the context (CanvasPath), with
  // fixed parameter lists: plain calls without rest or spread arrays.
  function pathMethods(stOf) {
    return {
      moveTo(x, y) { P.moveTo(stOf(this), x, y); },
      lineTo(x, y) { P.lineTo(stOf(this), x, y); },
      quadraticCurveTo(cx, cy, x, y) { P.quadraticCurveTo(stOf(this), cx, cy, x, y); },
      bezierCurveTo(a, b, c, d, x, y) { P.bezierCurveTo(stOf(this), a, b, c, d, x, y); },
      closePath() { P.closePath(stOf(this)); },
      ellipse(x, y, rx, ry, rot, a0, a1, ccw) { P.ellipse(stOf(this), x, y, rx, ry, rot, a0, a1, ccw); },
      arc(x, y, r, a0, a1, ccw) { P.arc(stOf(this), x, y, r, a0, a1, ccw); },
      arcTo(x1, y1, x2, y2, r) { P.arcTo(stOf(this), x1, y1, x2, y2, r); },
      rect(x, y, w, h) { P.rect(stOf(this), x, y, w, h); },
      roundRect(x, y, w, h, radii) { P.roundRect(stOf(this), x, y, w, h, radii); },
    };
  }
  const PATH2D_METHODS = pathMethods((o) => o[S]);
  for (const k of Object.keys(P)) hidden(Path2D.prototype, k, PATH2D_METHODS[k]);
  tag(Path2D, 'Path2D');
  function transformOps(ops, m) {
    const out = [];
    for (let i = 0; i < ops.length;) {
      const op = ops[i];
      const n = op === 0 || op === 1 ? 1 : op === 2 ? 2 : op === 3 ? 3 : 0;
      out.push(op);
      for (let j = 0; j < n; j++) { const x = ops[i + 1 + 2 * j], y = ops[i + 2 + 2 * j]; out.push(m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]); }
      i += 1 + 2 * n;
    }
    return out;
  }
  function parseSvgPath(st, d) {
    const toks = String(d).match(/[MmLlHhVvCcSsQqTtAaZz]|-?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?/g) || [];
    let i = 0, cmd = '', cx = 0, cy = 0, sx = 0, sy = 0, lcx = 0, lcy = 0, lastCmd = '';
    const num = () => parseFloat(toks[i++]);
    while (i < toks.length) {
      if (/[A-Za-z]/.test(toks[i])) cmd = toks[i++];
      const rel = cmd === cmd.toLowerCase(), C = cmd.toUpperCase();
      const ox = rel ? cx : 0, oy = rel ? cy : 0;
      switch (C) {
        case 'M': cx = ox + num(); cy = oy + num(); P.moveTo(st, cx, cy); sx = cx; sy = cy; cmd = rel ? 'l' : 'L'; break;
        case 'L': cx = ox + num(); cy = oy + num(); P.lineTo(st, cx, cy); break;
        case 'H': cx = (rel ? cx : 0) + num(); P.lineTo(st, cx, cy); break;
        case 'V': cy = (rel ? cy : 0) + num(); P.lineTo(st, cx, cy); break;
        case 'C': { const a = ox + num(), b = oy + num(), c = ox + num(), e = oy + num(); cx = ox + num(); cy = oy + num(); P.bezierCurveTo(st, a, b, c, e, cx, cy); lcx = c; lcy = e; break; }
        case 'S': { const a = /[CS]/.test(lastCmd) ? 2 * cx - lcx : cx, b = /[CS]/.test(lastCmd) ? 2 * cy - lcy : cy; const c = ox + num(), e = oy + num(); cx = ox + num(); cy = oy + num(); P.bezierCurveTo(st, a, b, c, e, cx, cy); lcx = c; lcy = e; break; }
        case 'Q': { const a = ox + num(), b = oy + num(); cx = ox + num(); cy = oy + num(); P.quadraticCurveTo(st, a, b, cx, cy); lcx = a; lcy = b; break; }
        case 'T': { const a = /[QT]/.test(lastCmd) ? 2 * cx - lcx : cx, b = /[QT]/.test(lastCmd) ? 2 * cy - lcy : cy; cx = ox + num(); cy = oy + num(); P.quadraticCurveTo(st, a, b, cx, cy); lcx = a; lcy = b; break; }
        case 'A': { const rx = num(), ry = num(), rot = num(), large = num(), sweep = num(); const x = ox + num(), y = oy + num(); svgArc(st, cx, cy, rx, ry, rot, large, sweep, x, y); cx = x; cy = y; break; }
        case 'Z': P.closePath(st); cx = sx; cy = sy; break;
        default: i++;
      }
      lastCmd = C;
      if (Number.isNaN(cx) || Number.isNaN(cy)) break;
    }
  }
  function svgArc(st, x1, y1, rx, ry, phiDeg, fa, fs, x2, y2) {
    if (!rx || !ry) { P.lineTo(st, x2, y2); return; }
    rx = Math.abs(rx); ry = Math.abs(ry);
    const phi = (phiDeg * Math.PI) / 180, cp = Math.cos(phi), sp = Math.sin(phi);
    const dx = (x1 - x2) / 2, dy = (y1 - y2) / 2;
    const x1p = cp * dx + sp * dy, y1p = -sp * dx + cp * dy;
    const lam = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if (lam > 1) { rx *= Math.sqrt(lam); ry *= Math.sqrt(lam); }
    const sign = fa === fs ? -1 : 1;
    const nm = rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p;
    const co = sign * Math.sqrt(Math.max(0, nm / (rx * rx * y1p * y1p + ry * ry * x1p * x1p)));
    const cxp = (co * rx * y1p) / ry, cyp = (-co * ry * x1p) / rx;
    const cx = cp * cxp - sp * cyp + (x1 + x2) / 2, cy = sp * cxp + cp * cyp + (y1 + y2) / 2;
    const ang = (ux, uy, vx, vy) => Math.atan2(ux * vy - uy * vx, ux * vx + uy * vy);
    const t1 = ang(1, 0, (x1p - cxp) / rx, (y1p - cyp) / ry);
    let dt = ang((x1p - cxp) / rx, (y1p - cyp) / ry, (-x1p - cxp) / rx, (-y1p - cyp) / ry);
    if (!fs && dt > 0) dt -= 2 * Math.PI; else if (fs && dt < 0) dt += 2 * Math.PI;
    P.ellipse(st, cx, cy, rx, ry, phi, t1, t1 + dt, !fs);
  }
  // Point-in-path (device space) by flattening curves.
  function flattenOps(ops) {
    const polys = [];
    let cur = null, last = [0, 0], start = [0, 0];
    for (let i = 0; i < ops.length;) {
      const op = ops[i];
      if (op === 0) { cur = [[ops[i + 1], ops[i + 2]]]; polys.push(cur); last = start = cur[0]; i += 3; }
      else if (op === 1) { if (!cur) { cur = [last]; polys.push(cur); } last = [ops[i + 1], ops[i + 2]]; cur.push(last); i += 3; }
      else if (op === 2 || op === 3) {
        const n = op === 2 ? 2 : 3;
        const pts = [last]; for (let j = 0; j < n; j++) pts.push([ops[i + 1 + 2 * j], ops[i + 2 + 2 * j]]);
        if (!cur) { cur = [last]; polys.push(cur); }
        for (let s = 1; s <= 12; s++) {
          const t = s / 12, u = 1 - t;
          cur.push(n === 2 ? [u * u * pts[0][0] + 2 * u * t * pts[1][0] + t * t * pts[2][0], u * u * pts[0][1] + 2 * u * t * pts[1][1] + t * t * pts[2][1]]
            : [u * u * u * pts[0][0] + 3 * u * u * t * pts[1][0] + 3 * u * t * t * pts[2][0] + t * t * t * pts[3][0], u * u * u * pts[0][1] + 3 * u * u * t * pts[1][1] + 3 * u * t * t * pts[2][1] + t * t * t * pts[3][1]]);
        }
        last = pts[n];
        i += 1 + 2 * n;
      } else { if (cur) { cur = null; last = start; } i += 1; }
    }
    return polys;
  }
  function pointInPolys(polys, x, y, evenOdd) {
    let wind = 0;
    for (const pts of polys) for (let i = 0; i < pts.length; i++) {
      const a = pts[i], b = pts[(i + 1) % pts.length];
      if ((a[1] <= y) !== (b[1] <= y)) {
        const xi = a[0] + ((y - a[1]) * (b[0] - a[0])) / (b[1] - a[1]);
        if (xi > x) wind += evenOdd ? 1 : a[1] < b[1] ? 1 : -1;
      }
    }
    return evenOdd ? wind % 2 === 1 : wind !== 0;
  }
  function nearPolyline(polys, x, y, hw) {
    for (const pts of polys) for (let i = 0; i < pts.length - 1; i++) {
      const [ax, ay] = pts[i], [bx, by] = pts[i + 1];
      const dx = bx - ax, dy = by - ay, len = dx * dx + dy * dy;
      const t = len ? Math.max(0, Math.min(1, ((x - ax) * dx + (y - ay) * dy) / len)) : 0;
      if (Math.hypot(x - (ax + t * dx), y - (ay + t * dy)) <= hw) return true;
    }
    return false;
  }

  // SVG geometry (svg.js): path data → flattened subpaths with a closed flag.
  define('svgPathPolys', (d) => {
    const ops = new Path2D(String(d))[S].ops;
    const out = [];
    let cur = null, last = [0, 0];
    for (let i = 0; i < ops.length;) {
      const op = ops[i];
      if (op === 0) { cur = { pts: [[ops[i + 1], ops[i + 2]]], closed: false }; out.push(cur); last = cur.pts[0]; i += 3; }
      else if (op === 1) { if (!cur) { cur = { pts: [last], closed: false }; out.push(cur); } last = [ops[i + 1], ops[i + 2]]; cur.pts.push(last); i += 3; }
      else if (op === 2 || op === 3) {
        const n = op === 2 ? 2 : 3;
        const p = [last]; for (let j = 0; j < n; j++) p.push([ops[i + 1 + 2 * j], ops[i + 2 + 2 * j]]);
        if (!cur) { cur = { pts: [last], closed: false }; out.push(cur); }
        for (let s = 1; s <= 32; s++) {
          const t = s / 32, u = 1 - t;
          cur.pts.push(n === 2 ? [u * u * p[0][0] + 2 * u * t * p[1][0] + t * t * p[2][0], u * u * p[0][1] + 2 * u * t * p[1][1] + t * t * p[2][1]]
            : [u * u * u * p[0][0] + 3 * u * u * t * p[1][0] + 3 * u * t * t * p[2][0] + t * t * t * p[3][0], u * u * u * p[0][1] + 3 * u * u * t * p[1][1] + 3 * u * t * t * p[2][1] + t * t * t * p[3][1]]);
        }
        last = p[n];
        i += 1 + 2 * n;
      } else { if (cur) { cur.closed = true; last = cur.pts[0]; cur = null; } i += 1; }
    }
    return out;
  });
  define('measureText', (text, font) => N.canvasMeasureText(String(text), String(font)));

  // -------------------------------------------------------- color spaces
  // PredefinedColorSpace: 8-bit canvas and ImageData pixels are encoded in
  // one of these spaces and converted (through linear-light sRGB) when
  // they move between spaces.
  const COLOR_SPACES = ['srgb', 'display-p3', 'srgb-linear', 'display-p3-linear'];
  function colorSpaceOf(settings, fallback, what) {
    const v = settings && settings.colorSpace;
    if (v === undefined) return fallback;
    const cs = String(v);
    if (!COLOR_SPACES.includes(cs)) throw new TypeError(`Failed to read the 'colorSpace' property from '${what}': The provided value '${cs}' is not a valid enum value of type PredefinedColorSpace.`);
    return cs;
  }
  const srgbDecode = (c) => (c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4));
  const srgbEncode = (c) => (c <= 0.0031308 ? c * 12.92 : 1.055 * Math.pow(c, 1 / 2.4) - 0.055);
  const P3_TO_SRGB = [1.2249401, -0.2249404, 0, -0.0420569, 1.0420571, 0, -0.0196376, -0.0786361, 1.0982735];
  const SRGB_TO_P3 = [0.8224621, 0.177538, 0, 0.0331941, 0.9668058, 0, 0.0170827, 0.0723974, 0.9105199];
  const mul3 = (m, v) => [m[0] * v[0] + m[1] * v[1] + m[2] * v[2], m[3] * v[0] + m[4] * v[1] + m[5] * v[2], m[6] * v[0] + m[7] * v[1] + m[8] * v[2]];
  // Linear-light sRGB of an encoded [0, 1] triple, and back.
  function toLinearSrgb(space, v) {
    const lin = space === 'srgb' || space === 'display-p3' ? v.map(srgbDecode) : v;
    return space === 'display-p3' || space === 'display-p3-linear' ? mul3(P3_TO_SRGB, lin) : lin;
  }
  function fromLinearSrgb(space, lin) {
    const v = space === 'display-p3' || space === 'display-p3-linear' ? mul3(SRGB_TO_P3, lin) : lin;
    return space === 'srgb' || space === 'display-p3' ? v.map((c) => srgbEncode(Math.max(0, c))) : v;
  }
  // An 8-bit RGB triple converted between spaces (clamped).
  function convertRgb8(rgb, from, to) {
    const out = fromLinearSrgb(to, toLinearSrgb(from, [rgb[0] / 255, rgb[1] / 255, rgb[2] / 255]));
    return out.map((c) => Math.max(0, Math.min(255, Math.round(c * 255))));
  }
  // RGBA pixels converted between spaces (alpha unchanged); a new array.
  function convertPixels(data, from, to) {
    if (from === to || !data.length) return data;
    const out = new Uint8ClampedArray(data.length);
    const memo = new Map();
    for (let i = 0; i < data.length; i += 4) {
      const key = (data[i] << 16) | (data[i + 1] << 8) | data[i + 2];
      let c = memo.get(key);
      if (!c) { c = convertRgb8([data[i], data[i + 1], data[i + 2]], from, to); memo.set(key, c); }
      out[i] = c[0]; out[i + 1] = c[1]; out[i + 2] = c[2]; out[i + 3] = data[i + 3];
    }
    return out;
  }
  const surfaceSpace = (sf) => (sf && sf.colorSpace) || 'srgb';

  // ------------------------------------------------------------- ImageData
  class ImageData {
    constructor(a, b, c, d) {
      let data, w, h, settings;
      if (a instanceof Uint8ClampedArray) {
        data = a; w = b >>> 0;
        if (!data.length || data.length % 4) throw domError("Failed to construct 'ImageData': The input data length is zero or not a multiple of 4.", 'InvalidStateError');
        if (!w || data.length % (4 * w)) throw domError("Failed to construct 'ImageData': The input data length is not a multiple of (4 * width).", 'IndexSizeError');
        h = c === undefined ? data.length / 4 / w : c >>> 0;
        if (data.length !== w * h * 4) throw domError("Failed to construct 'ImageData': The input data length is not equal to (4 * width * height).", 'IndexSizeError');
        settings = d;
      } else {
        w = a >>> 0; h = b >>> 0; settings = c;
        if (!w || !h) throw domError(`Failed to construct 'ImageData': The source ${!w ? 'width' : 'height'} is zero or not a number.`, 'IndexSizeError');
        data = new Uint8ClampedArray(w * h * 4);
      }
      const o = Object.create(new.target ? new.target.prototype : ImageData.prototype);
      hidden(o, S, { data, width: w, height: h, colorSpace: colorSpaceOf(settings, 'srgb', 'ImageDataSettings'), pixelFormat: (settings && settings.pixelFormat) || 'rgba-unorm8' });
      return o;
    }
    get width() { return this[S].width; }
    get height() { return this[S].height; }
    get data() { return this[S].data; }
    get colorSpace() { return this[S].colorSpace; }
    get pixelFormat() { return this[S].pixelFormat; }
  }
  tag(ImageData, 'ImageData');

  // ------------------------------------------------------------- surfaces
  // A surface: { id (native), width, height, owner, ctx }.
  // `el`: the owner is a <canvas> element (shown on the page), decided
  // once instead of an instanceof check per drawing operation.
  function newSurface(w, h, owner) { return { id: N.canvasNew(w, h), width: w, height: h, owner, el: isA(owner, HTMLCanvasElement), ctx: null }; }
  const surfaces = new WeakMap();
  function surfaceOf(canvas) {
    let s = surfaces.get(canvas);
    const w = canvas.width >>> 0, h = canvas.height >>> 0;
    if (!s) { s = newSurface(w, h, canvas); surfaces.set(canvas, s); }
    else if (s.width !== w || s.height !== h) {
      // Resizing a canvas clears it and resets the context.
      s.width = w; s.height = h;
      if (s.mode === 'webgl') N.resizeWebGLSurface(s, w, h);
      else {
        N.canvasResize(s.id, w, h);
        if (s.ctx) resetState(s.ctx);
      }
      markDirty(s);
    }
    return s;
  }
  const pixelsOf = (s) => (!s.lost && s.width && s.height ? new Uint8ClampedArray(N.canvasGetImageData(s.id, 0, 0, s.width, s.height)) : new Uint8ClampedArray(0));
  const pendingFlush = new Set();
  let flushQueued = false;
  function markDirty(s) {
    if (!s.el) return;
    pendingFlush.add(s);
    if (!flushQueued) { flushQueued = true; queueMicrotask(flushCanvases); }
  }
  // A canvas whose document is gone (its frame was removed or navigated
  // away) is no longer a node of any live document: it is not connected,
  // and presenting it is skipped instead of throwing from a microtask.
  function ownerConnected(owner) {
    try { return owner.isConnected; } catch (e) { return false; }
  }
  function flushCanvases() {
    flushQueued = false;
    for (const s of pendingFlush) if (ownerConnected(s.owner)) {
      N.canvasPresent(s.id, s.owner, s.colorSpace);
      if (s.mode === 'webgl') N.webglSurfacePresented(s);
    }
    pendingFlush.clear();
  }

  // Internal shared surface hooks: WebGL presents actual pixels through
  // the same canvas pipeline, including drawImage and PNG/JPEG encoding.
  define('canvasMarkDirty', markDirty);
  define('canvasSurface', surfaceOf);

  // ------------------------------------------------ CanvasRenderingContext2D
  const DEFAULT_STATE = () => ({ fillStyle: '#000000', fill: [0, 0, 0, 1], strokeStyle: '#000000', stroke: [0, 0, 0, 1], globalAlpha: 1, globalCompositeOperation: 'source-over', lineWidth: 1, lineCap: 'butt', lineJoin: 'miter', miterLimit: 10, lineDash: [], lineDashOffset: 0, font: '10px sans-serif', textAlign: 'start', textBaseline: 'alphabetic', direction: 'inherit', letterSpacing: '0px', wordSpacing: '0px', fontKerning: 'auto', fontStretch: 'normal', fontVariantCaps: 'normal', textRendering: 'auto', shadowBlur: 0, shadowColor: 'rgba(0, 0, 0, 0)', shadow: [0, 0, 0, 0], shadowOffsetX: 0, shadowOffsetY: 0, filter: 'none', imageSmoothingEnabled: true, imageSmoothingQuality: 'low', lang: 'inherit', m: [1, 0, 0, 1, 0, 0], clip: null });
  function resetState(ctx) { ctx[S].state = DEFAULT_STATE(); ctx[S].stack = []; ctx[S].path = newPathState(() => ctx[S].state.m); }
  const surf = (ctx) => { const c = ctx[S]; return c.el ? surfaceOf(c.canvas) : c.surface; };
  function params(ctx) {
    const st = ctx[S].state;
    return { alpha: st.globalAlpha, op: st.globalCompositeOperation, clip: st.clip, shadowColor: st.shadow[3] > 0 ? F64(st.shadow) : null, shadowBlur: st.shadowBlur, shadowOffsetX: st.shadowOffsetX, shadowOffsetY: st.shadowOffsetY };
  }
  // Ops of the current path or of a Path2D (user space → device).
  const opsOf = (ctx, path) => F64(path ? transformOps(path[S].ops, ctx[S].state.m) : ctx[S].path.ops);
  function strokeSpec(st) {
    return { width: st.lineWidth, cap: st.lineCap, join: st.lineJoin, miter: st.miterLimit, dashes: st.lineDash.length ? F64(st.lineDash) : null, dashOffset: st.lineDashOffset };
  }
  function transformBy(ctx, a, b, c, d, e, f) {
    if (!ok6(a, b, c, d, e, f)) return;
    const st = ctx[S].state, m = st.m;
    st.m = [m[0] * a + m[2] * b, m[1] * a + m[3] * b, m[0] * c + m[2] * d, m[1] * c + m[3] * d, m[0] * e + m[2] * f + m[4], m[1] * e + m[3] * f + m[5]];
  }
  class CanvasRenderingContext2D {
    constructor() { ILLEGAL(); }
    get canvas() { return this[S].canvas; }
    getContextAttributes() { return Object.assign({}, this[S].attrs); }
    save() { const st = this[S].state; this[S].stack.push(Object.assign({}, st, { m: st.m.slice(), lineDash: st.lineDash.slice() })); }
    restore() {
      const s = this[S].stack.pop();
      if (!s) return;
      const old = this[S].state.clip;
      this[S].state = s;
      releaseClip(this, old);
    }
    reset() { const sf = surf(this); N.canvasResize(sf.id, sf.width, sf.height); resetState(this); markDirty(sf); }
    isContextLost() { return false; }
    // (scale, rotate and translate transform directly, not through the
    // public operation and its checks.)
    scale(x, y) { transformBy(this, x, 0, 0, y, 0, 0); }
    rotate(a) { const c = Math.cos(a), s = Math.sin(a); transformBy(this, c, s, -s, c, 0, 0); }
    translate(x, y) { transformBy(this, 1, 0, 0, 1, x, y); }
    transform(a, b, c, d, e, f) { transformBy(this, a, b, c, d, e, f); }
    getTransform() { const m = this[S].state.m; return new g.DOMMatrix([m[0], m[1], m[2], m[3], m[4], m[5]]); }
    setTransform(a, b, c, d, e, f) {
      if (typeof a === 'object' || a === undefined) {
        const mm = g.DOMMatrix.fromMatrix(a || {});
        const v = [mm.a, mm.b, mm.c, mm.d, mm.e, mm.f];
        // (A non-finite entry leaves the transform as it was.)
        if (v.every(Number.isFinite)) this[S].state.m = v;
        return;
      }
      if (!ok6(a, b, c, d, e, f)) return;
      this[S].state.m = [a, b, c, d, e, f];
    }
    resetTransform() { this[S].state.m = [1, 0, 0, 1, 0, 0]; }
    beginPath() { this[S].path = newPathState(() => this[S].state.m); }
    fill(a, b) {
      const [path, rule] = a instanceof Path2D ? [a, b] : [null, a];
      const st = this[S].state, sf = surf(this);
      N.canvasFill(sf.id, opsOf(this, path), rule === 'evenodd' ? 'evenodd' : 'nonzero', paintOf(st.fillStyle, st.fill), F64(st.m), params(this));
      markDirty(sf);
    }
    stroke(path) {
      const st = this[S].state, sf = surf(this);
      N.canvasStroke(sf.id, opsOf(this, path instanceof Path2D ? path : null), strokeSpec(st), paintOf(st.strokeStyle, st.stroke), F64(st.m), params(this));
      markDirty(sf);
    }
    clip(a, b) {
      const [path, rule] = a instanceof Path2D ? [a, b] : [null, a];
      const sf = surf(this);
      const old = this[S].state.clip;
      this[S].state.clip = N.canvasClip(sf.id, opsOf(this, path), rule === 'evenodd' ? 'evenodd' : 'nonzero', old);
      releaseClip(this, old);
    }
    isPointInPath(a, b, c, d) {
      const [path, x, y, rule] = a instanceof Path2D ? [a, b, c, d] : [null, a, b, c];
      return pointInPolys(flattenOps(Array.from(opsOf(this, path))), +x, +y, rule === 'evenodd');
    }
    isPointInStroke(a, b, c) {
      const [path, x, y] = a instanceof Path2D ? [a, b, c] : [null, a, b];
      const st = this[S].state;
      const scale = Math.sqrt(Math.abs(st.m[0] * st.m[3] - st.m[1] * st.m[2])) || 1;
      return nearPolyline(flattenOps(Array.from(opsOf(this, path))), +x, +y, (st.lineWidth * scale) / 2);
    }
    fillRect(x, y, w, h) {
      if (!ok4(x, y, w, h)) return;
      const p = newPathState(() => this[S].state.m); P.rect(p, +x, +y, +w, +h);
      const st = this[S].state, sf = surf(this);
      N.canvasFill(sf.id, F64(p.ops), 'nonzero', paintOf(st.fillStyle, st.fill), F64(st.m), params(this));
      markDirty(sf);
    }
    strokeRect(x, y, w, h) {
      if (!ok4(x, y, w, h)) return;
      const p = newPathState(() => this[S].state.m); P.rect(p, +x, +y, +w, +h);
      const st = this[S].state, sf = surf(this);
      N.canvasStroke(sf.id, F64(p.ops), strokeSpec(st), paintOf(st.strokeStyle, st.stroke), F64(st.m), params(this));
      markDirty(sf);
    }
    clearRect(x, y, w, h) {
      if (!ok4(x, y, w, h)) return;
      const p = newPathState(() => this[S].state.m); P.rect(p, +x, +y, +w, +h);
      const sf = surf(this);
      N.canvasClear(sf.id, F64(p.ops), { clip: this[S].state.clip });
      markDirty(sf);
    }
    createImageData(a, b, settings) {
      if (a instanceof ImageData) return new ImageData(a.width, a.height, { colorSpace: a.colorSpace });
      // ([EnforceRange] long sw, sh; an ImageData otherwise.)
      if (b === undefined) throw new TypeError("Failed to execute 'createImageData': parameter 1 is not of type 'ImageData'.");
      if (!Number.isFinite(+a) || !Number.isFinite(+b)) throw new TypeError("Failed to execute 'createImageData': Value is not of type 'long'.");
      return new ImageData(Math.abs(a >> 0), Math.abs(b >> 0), { colorSpace: colorSpaceOf(settings, surfaceSpace(surf(this)), 'ImageDataSettings') });
    }
    getImageData(sx, sy, sw, sh, settings) {
      if (!ok4(+sx, +sy, +sw, +sh)) throw new TypeError("Failed to execute 'getImageData': Value is not of type 'long'.");
      sx = sx | 0; sy = sy | 0; sw = sw | 0; sh = sh | 0;
      if (!sw || !sh) throw domError(`Failed to execute 'getImageData' on 'CanvasRenderingContext2D': The source ${!sw ? 'width' : 'height'} is 0.`, 'IndexSizeError');
      checkReadable(surf(this), 'getImageData');
      if (sw < 0) { sx += sw; sw = -sw; }
      if (sh < 0) { sy += sh; sh = -sh; }
      const sf = surf(this), space = colorSpaceOf(settings, surfaceSpace(sf), 'ImageDataSettings');
      const raw = new Uint8ClampedArray(N.canvasGetImageData(sf.id, sx, sy, sw, sh));
      return new ImageData(convertPixels(raw, surfaceSpace(sf), space), sw, sh, { colorSpace: space });
    }
    putImageData(img, dx, dy, dirtyX = 0, dirtyY = 0, dirtyW = img.width, dirtyH = img.height) {
      if (!(img instanceof ImageData)) throw new TypeError("Failed to execute 'putImageData' on 'CanvasRenderingContext2D': parameter 1 is not of type 'ImageData'.");
      if (dirtyW < 0) { dirtyX += dirtyW; dirtyW = -dirtyW; }
      if (dirtyH < 0) { dirtyY += dirtyH; dirtyH = -dirtyH; }
      const sf = surf(this);
      N.canvasPutImageData(sf.id, convertPixels(img.data, img.colorSpace, surfaceSpace(sf)), img.width, img.height, dx | 0, dy | 0, dirtyX | 0, dirtyY | 0, dirtyW | 0, dirtyH | 0);
      markDirty(sf);
    }
    drawImage(image, ...a) {
      const src = sourcePixels(image, true);
      if (!src) return;
      // SVG source rectangles use the intrinsic viewport. A raster with
      // a density descriptor uses pixel coordinates for an explicit crop
      // and the density-corrected size for the default destination.
      const size = src[imageSize];
      const width = size?.vector ? size.width : src.width;
      const height = size?.vector ? size.height : src.height;
      let sx = 0, sy = 0, sw = width, sh = height, dx, dy, dw, dh;
      if (a.length === 2) { [dx, dy] = a; dw = size ? size.width : sw; dh = size ? size.height : sh; }
      else if (a.length === 4) { [dx, dy, dw, dh] = a; }
      else if (a.length === 8) { [sx, sy, sw, sh, dx, dy, dw, dh] = a; }
      else throw new TypeError(`Failed to execute 'drawImage' on 'CanvasRenderingContext2D': Valid arities are: [3, 5, 9], but ${a.length + 1} arguments provided.`);
      if (sw < 0) { sx += sw; sw = -sw; }
      if (sh < 0) { sy += sh; sh = -sh; }
      if (dw < 0) { dx += dw; dw = -dw; }
      if (dh < 0) { dy += dh; dh = -dh; }
      if (!sw || !sh || !dw || !dh || !ok(sx, sy, sw, sh, dx, dy, dw, dh)) return;
      // The source rectangle is clipped to the image, and the destination
      // rectangle with it in proportion.
      const fx = dw / sw, fy = dh / sh;
      if (sx < 0) { dx -= sx * fx; dw += sx * fx; sw += sx; sx = 0; }
      if (sy < 0) { dy -= sy * fy; dh += sy * fy; sh += sy; sy = 0; }
      if (sx + sw > width) { const over = sx + sw - width; sw -= over; dw -= over * fx; }
      if (sy + sh > height) { const over = sy + sh - height; sh -= over; dh -= over * fy; }
      if (!(sw > 0 && sh > 0 && dw > 0 && dh > 0)) return;
      if (size?.vector) {
        const rx = src.width / width, ry = src.height / height;
        sx *= rx; sw *= rx; sy *= ry; sh *= ry;
      }
      const st = this[S].state, sf = surf(this);
      if (!sourceOriginClean(image)) sf.originClean = false;
      const srcData = convertPixels(src.data, sourceSpace(image), surfaceSpace(sf));
      N.canvasDrawImage(sf.id, srcData, src.width, src.height, F64([sx, sy, sw, sh]), F64([dx, dy, dw, dh]), F64(st.m), params(this), st.imageSmoothingEnabled);
      markDirty(sf);
    }
    createLinearGradient(x0, y0, x1, y1) { if (!ok(x0, y0, x1, y1)) throw new TypeError("Failed to execute 'createLinearGradient': The provided double value is non-finite."); const gr = Object.create(CanvasGradient.prototype); hidden(gr, S, { type: 'linear', x0: +x0, y0: +y0, x1: +x1, y1: +y1, stops: [], noContext: !this[S].el }); return gr; }
    createRadialGradient(x0, y0, r0, x1, y1, r1) { if (!ok6(+x0, +y0, +r0, +x1, +y1, +r1)) throw new TypeError("Failed to execute 'createRadialGradient': The provided double value is non-finite."); if (r0 < 0 || r1 < 0) throw domError(`The ${r0 < 0 ? 'r0' : 'r1'} provided is less than 0.`, 'IndexSizeError'); const gr = Object.create(CanvasGradient.prototype); hidden(gr, S, { type: 'radial', x0: +x0, y0: +y0, r0: +r0, x1: +x1, y1: +y1, r1: +r1, stops: [], noContext: !this[S].el }); return gr; }
    createConicGradient(angle, x, y) { if (!(fin(+angle) && fin(+x) && fin(+y))) throw new TypeError("Failed to execute 'createConicGradient': The provided double value is non-finite."); const gr = Object.create(CanvasGradient.prototype); hidden(gr, S, { type: 'conic', angle: +angle, x0: +x, y0: +y, stops: [], noContext: !this[S].el }); return gr; }
    createPattern(image, repetition) {
      // A canvas with no pixels cannot be a pattern source.
      if ((isA(image, HTMLCanvasElement) || image instanceof OffscreenCanvas) && (!image.width || !image.height)) throw domError("Failed to execute 'createPattern': The image argument is a canvas element with a width or height of 0.", 'InvalidStateError');
      const src = sourcePixels(image, true);
      if (!src) return null;
      repetition = repetition === null || repetition === '' ? 'repeat' : String(repetition);
      if (!['repeat', 'repeat-x', 'repeat-y', 'no-repeat'].includes(repetition)) throw new SyntaxError(`Failed to execute 'createPattern': The provided type ('${repetition}') is not one of 'repeat', 'no-repeat', 'repeat-x', or 'repeat-y'.`);
      const p = Object.create(CanvasPattern.prototype);
      const data = convertPixels(src.data, sourceSpace(image), surfaceSpace(surf(this)));
      const size = src[imageSize];
      const vectorScale = size?.vector ? [size.width / src.width, size.height / src.height] : null;
      hidden(p, S, { src: { width: src.width, height: src.height, data: data === src.data ? new Uint8ClampedArray(src.data) : data }, repetition, matrix: null, vectorScale, originClean: sourceOriginClean(image) });
      return p;
    }
    fillText(text, x, y, maxWidth) { drawText(this, text, x, y, maxWidth, false); }
    strokeText(text, x, y, maxWidth) { drawText(this, text, x, y, maxWidth, true); }
    measureText(text) {
      const sp = spacingPx(this[S].state);
      resolveDirection(this);
      const r = N.canvasMeasureText(String(text), this[S].state.font, sp[0], sp[1], this[S].state.fontKerning === 'none' ? 1 : 0);
      const tm = Object.create(TextMetrics.prototype);
      const align = alignOffset(this[S].state, r.width);
      const base = baselineOffset(this[S].state.textBaseline, r);
      // The em square split in the font's ascent : descent proportion.
      const asc = r.fontAscent, desc = r.fontDescent, em = r.size || (asc + desc);
      const emAscent = asc + desc > 0 ? em * asc / (asc + desc) : em;
      hidden(tm, S, { width: r.width, actualBoundingBoxLeft: align - r.inkLeft, actualBoundingBoxRight: r.inkRight - align, fontBoundingBoxAscent: asc - base, fontBoundingBoxDescent: desc + base, actualBoundingBoxAscent: r.ascent - base, actualBoundingBoxDescent: r.descent + base, emHeightAscent: emAscent - base, emHeightDescent: em - emAscent + base, hangingBaseline: asc * 0.8 - base, alphabeticBaseline: -base, ideographicBaseline: -desc - base });
      return tm;
    }
    setLineDash(segments) { const s = Array.from(segments).map(Number); if (s.some((v) => !(v >= 0) || !isFinite(v))) return; this[S].state.lineDash = s.length % 2 ? s.concat(s) : s; }
    getLineDash() { return this[S].state.lineDash.slice(); }
    drawFocusIfNeeded() {}
    scrollPathIntoView() {}
  }
  tag(CanvasRenderingContext2D, 'CanvasRenderingContext2D');
  const CTX_PATH_METHODS = pathMethods((o) => o[S].path);
  for (const k of Object.keys(P)) hidden(CanvasRenderingContext2D.prototype, k, CTX_PATH_METHODS[k]);
  // Free a clip mask once neither the state nor the save stack uses it.
  function releaseClip(ctx, id) {
    if (id === null || ctx[S].state.clip === id || ctx[S].stack.some((s) => s.clip === id)) return;
    N.canvasFreeClip(surf(ctx).id, id);
  }
  // Horizontal offset of the text start from x for textAlign.
  function alignOffset(st, width) {
    const rtl = st.direction === 'rtl' || (st.direction === 'inherit' && st.inheritedRtl === true);
    switch (st.textAlign) {
      case 'center': return width / 2;
      case 'right': return width;
      case 'end': return rtl ? 0 : width;
      case 'start': return rtl ? width : 0;
      default: return 0;
    }
  }
  // Distance from the requested baseline to the alphabetic one (added to y).
  function baselineOffset(baseline, r) {
    switch (baseline) {
      case 'top': return r.fontAscent;
      case 'hanging': return r.fontAscent * 0.8;
      case 'middle': return (r.fontAscent - r.fontDescent) / 2;
      case 'ideographic': case 'bottom': return -r.fontDescent;
      default: return 0;
    }
  }
  // letterSpacing / wordSpacing: a CSS <length> serialized in lower case;
  // in px, font-relative units against the current font size.
  const SPACING = /^\s*([+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?)(px|em|rem|ex|rex|ch|rch|ic|ric|cap|rcap|lh|rlh|cm|mm|q|in|pt|pc|vw|vh|vi|vb|vmin|vmax)\s*$/i;
  function parseSpacing(v) {
    const m = SPACING.exec(String(v));
    if (!m || !Number.isFinite(+m[1])) return null;
    return String(+m[1]) + m[2].toLowerCase();
  }
  // ctx.filter: a CSS <filter-value-list> ('none' or functions and url()
  // references). Validated and stored in canonical spacing; an invalid
  // value is ignored. The list is not applied to drawing yet.
  const F_NUM = '[+]?(?:\\d+\\.?\\d*|\\.\\d+)(?:e[+-]?\\d+)?';
  const F_LEN = '(?:[+-]?(?:\\d+\\.?\\d*|\\.\\d+)(?:e[+-]?\\d+)?(?:px|em|rem|ex|rex|ch|rch|ic|ric|cap|rcap|lh|rlh|cm|mm|q|in|pt|pc|vw|vh|vi|vb|vmin|vmax)|0)';
  const F_ARGS = {
    blur: new RegExp('^(?:[+]?(?:\\d+\\.?\\d*|\\.\\d+)(?:e[+-]?\\d+)?(?:px|em|rem|ex|rex|ch|rch|ic|ric|cap|rcap|lh|rlh|cm|mm|q|in|pt|pc|vw|vh|vi|vb|vmin|vmax)|[+]?0(?:\\.0*)?)?$', 'i'),
    amount: new RegExp('^(?:' + F_NUM + '%?)?$', 'i'),
    hue: /^(?:[+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?(?:deg|grad|rad|turn)|[+-]?0(?:\.0*)?)?$/i,
  };
  const F_AMOUNT = new Set(['brightness', 'contrast', 'grayscale', 'invert', 'opacity', 'saturate', 'sepia']);
  const F_TOKEN = /\s*(?:([a-zA-Z-]+)\(((?:[^()]|\([^()]*\))*)\)|(\S+))\s*/y;
  function parseFilter(text) {
    const src = String(text).trim();
    if (src.toLowerCase() === 'none') return 'none';
    if (src === '') return null;
    const parts = [];
    F_TOKEN.lastIndex = 0;
    let pos = 0;
    while (pos < src.length) {
      F_TOKEN.lastIndex = pos;
      const m = F_TOKEN.exec(src);
      if (!m || m[3] !== undefined) return null;
      pos = F_TOKEN.lastIndex;
      const name = m[1].toLowerCase(), args = m[2].trim().replace(/\s+/g, ' ');
      if (name === 'blur') { if (!F_ARGS.blur.test(args)) return null; }
      else if (F_AMOUNT.has(name)) { if (!F_ARGS.amount.test(args)) return null; }
      else if (name === 'hue-rotate') { if (!F_ARGS.hue.test(args)) return null; }
      else if (name === 'drop-shadow') {
        const toks = args.replace(/\([^()]*\)/g, (x) => x.replace(/ /g, '')).split(' ').filter(Boolean);
        const lens = toks.filter((t) => new RegExp('^' + F_LEN + '$', 'i').test(t));
        const rest = toks.filter((t) => !new RegExp('^' + F_LEN + '$', 'i').test(t));
        if (lens.length < 2 || lens.length > 3 || rest.length > 1 || toks.indexOf(lens[0]) > 2) return null;
        if (rest.length && !(g.CSS && g.CSS.supports && g.CSS.supports('color', rest[0]))) return null;
      }
      else if (name === 'url') { if (!/^(?:"[^"]*"|'[^']*'|[^"'\s]*)$/.test(args)) return null; }
      else return null;
      parts.push(name + '(' + args + ')');
    }
    return parts.join(' ');
  }
  const NO_SPACING = [0, 0];
  const FONT_PX = /(\d*\.?\d+(?:e[+-]?\d+)?)px/;
  function spacingPx(st) {
    if (st.letterSpacing === '0px' && st.wordSpacing === '0px') return NO_SPACING;
    const size = parseFloat(FONT_PX.exec(st.font)?.[1] || '10');
    const px = (v) => {
      const m = SPACING.exec(v);
      if (!m) return 0;
      const n = +m[1];
      switch (m[2].toLowerCase()) {
        case 'px': return n;
        case 'em': case 'lh': case 'ic': return n * size;
        case 'rem': case 'rlh': case 'ric': return n * 10;
        case 'ex': case 'ch': case 'cap': return n * size / 2;
        case 'rex': case 'rch': case 'rcap': return n * 5;
        case 'cm': return n * 96 / 2.54;
        case 'mm': return n * 96 / 25.4;
        case 'q': return n * 96 / 101.6;
        case 'in': return n * 96;
        case 'pt': return n * 96 / 72;
        case 'pc': return n * 16;
        default: return 0;
      }
    };
    return [px(st.letterSpacing), px(st.wordSpacing)];
  }
  // direction "inherit": the canvas element's directionality (from the
  // nearest dir attribute; a cheap walk, unlike a style computation per
  // text call).
  function resolveDirection(ctx) {
    const st = ctx[S].state;
    st.inheritedRtl = false;
    if (st.direction !== 'inherit' || !ctx[S].el) return;
    st.inheritedRtl = N.canvasInheritedRtl(ctx[S].canvas);
  }
  // (Built once: a literal in the function makes a new RegExp per call.)
  const TEXT_SPACE = /[\t\n\f\r]/, TEXT_SPACE_ALL = /[\t\n\f\r]/g;
  function drawText(ctx, text, x, y, maxWidth, stroke) {
    text = String(text);
    if (TEXT_SPACE.test(text)) text = text.replace(TEXT_SPACE_ALL, ' ');
    if (!ok(x, y)) return;
    // A maxWidth of zero, a negative one or NaN draws nothing.
    if (maxWidth !== undefined && !(+maxWidth > 0)) return;
    const st = ctx[S].state, sf = surf(ctx);
    resolveDirection(ctx);
    const sp = spacingPx(st);
    const r = N.canvasMeasureText(text, st.font, sp[0], sp[1], st.fontKerning === 'none' ? 1 : 0);
    let m = st.m;
    if (maxWidth !== undefined && r.width > maxWidth && maxWidth > 0) {
      // Condense horizontally to fit.
      const f = maxWidth / r.width;
      m = [m[0] * f, m[1] * f, m[2], m[3], m[4] + (1 - f) * (m[0] * x), m[5] + (1 - f) * (m[1] * x)];
    }
    const tx = x - alignOffset(st, r.width), ty = y + baselineOffset(st.textBaseline, r);
    const paint = stroke ? paintOf(st.strokeStyle, st.stroke) : paintOf(st.fillStyle, st.fill);
    N.canvasFillText(sf.id, text, tx, ty, st.font, paint, F64(m), params(ctx), stroke ? st.lineWidth : 0, sp[0], sp[1], st.fontKerning === 'none' ? 1 : 0);
    markDirty(sf);
  }
  // Serialized fonts by source text; false: the size is relative.
  const fontCache = new Map();
  const STYLE_PROPS = ['globalAlpha', 'globalCompositeOperation', 'lineWidth', 'lineCap', 'lineJoin', 'miterLimit', 'lineDashOffset', 'font', 'textAlign', 'textBaseline', 'direction', 'letterSpacing', 'wordSpacing', 'fontKerning', 'fontStretch', 'fontVariantCaps', 'textRendering', 'shadowBlur', 'shadowColor', 'shadowOffsetX', 'shadowOffsetY', 'filter', 'imageSmoothingEnabled', 'imageSmoothingQuality', 'lang'];
  const ENUMS = { lineCap: ['butt', 'round', 'square'], lineJoin: ['round', 'bevel', 'miter'], textAlign: ['start', 'end', 'left', 'right', 'center'], textBaseline: ['top', 'hanging', 'middle', 'alphabetic', 'ideographic', 'bottom'], direction: ['ltr', 'rtl', 'inherit'], globalCompositeOperation: ['clear', 'source-over', 'source-in', 'source-out', 'source-atop', 'destination-over', 'destination-in', 'destination-out', 'destination-atop', 'lighter', 'copy', 'xor', 'multiply', 'screen', 'overlay', 'darken', 'lighten', 'color-dodge', 'color-burn', 'hard-light', 'soft-light', 'difference', 'exclusion', 'hue', 'saturation', 'color', 'luminosity'], imageSmoothingQuality: ['low', 'medium', 'high'], fontKerning: ['auto', 'normal', 'none'], fontStretch: ['ultra-condensed', 'extra-condensed', 'condensed', 'semi-condensed', 'normal', 'semi-expanded', 'expanded', 'extra-expanded', 'ultra-expanded'], fontVariantCaps: ['normal', 'small-caps', 'all-small-caps', 'petite-caps', 'all-petite-caps', 'unicase', 'titling-caps'], textRendering: ['auto', 'optimizeSpeed', 'optimizeLegibility', 'geometricPrecision'] };
  for (const k of STYLE_PROPS) {
    defineProperty(CanvasRenderingContext2D.prototype, k, {
      get() { return this[S].state[k]; },
      set(v) {
        const st = this[S].state;
        if (ENUMS[k]) { if (ENUMS[k].includes(String(v))) st[k] = String(v); return; }
        if (k === 'globalAlpha') { v = +v; if (v >= 0 && v <= 1) st[k] = v; return; }
        if (k === 'lineWidth' || k === 'miterLimit') { v = +v; if (v > 0 && isFinite(v)) st[k] = v; return; }
        if (k === 'shadowBlur') { v = +v; if (v >= 0 && isFinite(v)) st[k] = v; return; }
        if (k === 'lineDashOffset' || k === 'shadowOffsetX' || k === 'shadowOffsetY') { v = +v; if (isFinite(v)) st[k] = v; return; }
        if (k === 'imageSmoothingEnabled') { st[k] = !!v; return; }
        if (k === 'shadowColor') { const e = contextColor(this, v); if (e) { st[k] = e[0]; st.shadow = e[1]; } return; }
        if (k === 'filter') { const f = parseFilter(v); if (f !== null) st[k] = f; return; }
        if (k === 'letterSpacing' || k === 'wordSpacing') { const p = parseSpacing(v); if (p !== null) st[k] = p; return; }
        if (k === 'font') {
          // Stored as the serialized computed font: relative sizes resolve
          // against the canvas element's font size, else 10px.
          // (Fonts without relative sizes are cached: no style lookup.)
          const text = String(v);
          let ser = fontCache.get(text);
          if (ser === undefined) {
            const a = N.canvasSerializeFont(text, 10);
            ser = a !== null && a === N.canvasSerializeFont(text, 20) ? a : false;
            if (fontCache.size >= 256) fontCache.clear();
            fontCache.set(text, ser);
          }
          if (ser === false) {
            let base = 10;
            const c = this[S].canvas;
            if (this[S].el && c.isConnected && g.getComputedStyle) { try { const fs = parseFloat(g.getComputedStyle(c).fontSize); if (fs > 0) base = fs; } catch (e) {} }
            ser = N.canvasSerializeFont(text, base);
          }
          if (ser !== null) st[k] = ser;
          return;
        }
        st[k] = String(v);
      },
      configurable: true, enumerable: true,
    });
  }
  for (const [k, slot] of [['fillStyle', 'fill'], ['strokeStyle', 'stroke']]) {
    defineProperty(CanvasRenderingContext2D.prototype, k, {
      get() { return this[S].state[k]; },
      set(v) {
        const c = this[S], st = c.state;
        // Fast path: a cached color string in an sRGB canvas (no
        // `currentcolor`, which depends on the element's style).
        if (typeof v === 'string') {
          if ((v.length < 12 || !isCurrentColor(v)) && !(c.surface && c.surface.colorSpace && c.surface.colorSpace !== 'srgb')) {
            const e = colorCache.get(c.el ? v : '\u0001' + v);
            if (e !== undefined) { if (e) { st[k] = e[0]; st[slot] = e[1]; } return; }
          }
        } else if (v instanceof CanvasGradient || v instanceof CanvasPattern) {
          st[k] = v;
          // An origin-unclean pattern taints the canvas.
          if (v instanceof CanvasPattern && v[S].originClean === false) surf(this).originClean = false;
          return;
        }
        const e = contextColor(this, v);
        if (e) { st[k] = e[0]; st[slot] = e[1]; }
      },
      configurable: true, enumerable: true,
    });
  }
  // HTML "origin-clean": whether a CanvasImageSource's pixels may be read
  // back by this origin. The host decides for images and videos, from the
  // responses the pixels came from (ask once they are loaded); canvases and
  // bitmaps carry their flag.
  function sourceOriginClean(image) {
    if (isA(image, HTMLCanvasElement)) return surfaceOf(image).originClean !== false;
    if (image instanceof OffscreenCanvas) return image[S].surface.originClean !== false;
    if (image instanceof ImageBitmap) return image[S].originClean !== false;
    if (isA(image, HTMLImageElement) || isA(image, HTMLVideoElement)) {
      return N.imageReadable(image, image.getAttribute('crossorigin'));
    }
    // Pixels the script brought itself; anything else is unknown.
    return image instanceof ImageData || image instanceof g.Blob;
  }
  // The color space of a CanvasImageSource's pixels.
  function sourceSpace(image) {
    if (isA(image, HTMLCanvasElement)) return surfaceSpace(surfaceOf(image));
    if (image instanceof OffscreenCanvas) return surfaceSpace(image[S].surface);
    if (image instanceof ImageBitmap) return image[S].colorSpace || 'srgb';
    if (image instanceof ImageData) return image.colorSpace;
    return 'srgb';
  }
  function checkReadable(surface, what) {
    if (surface && surface.originClean === false) throw domError(`Failed to execute '${what}': Tainted canvases may not be exported.`, 'SecurityError');
  }
  // Pixels of a CanvasImageSource: { width, height, data }.
  // (`forDrawing`: drawImage and createPattern draw a same-origin image
  // as stored under `image-orientation: none`.)
  // Box-filters a raster (an SVG image drawn at device resolution) to its natural size,
  // which is the size texture uploads see.
  function resampled(p, w, h) {
    const src = new Uint8Array(p.data), out = new Uint8ClampedArray(w * h * 4);
    for (let y = 0; y < h; y++) for (let x = 0; x < w; x++) {
      const x0 = Math.floor(x * p.width / w), x1 = Math.max(x0 + 1, Math.floor((x + 1) * p.width / w));
      const y0 = Math.floor(y * p.height / h), y1 = Math.max(y0 + 1, Math.floor((y + 1) * p.height / h));
      const sum = [0, 0, 0, 0]; let n = 0;
      for (let sy = y0; sy < y1; sy++) for (let sx = x0; sx < x1; sx++) { const i = (sy * p.width + sx) * 4; for (let k = 0; k < 4; k++) sum[k] += src[i + k]; n++; }
      for (let k = 0; k < 4; k++) out[(y * w + x) * 4 + k] = Math.round(sum[k] / n);
    }
    return { width: w, height: h, data: out };
  }
  function sourcePixels(image, forDrawing) {
    if (isA(image, HTMLCanvasElement)) { const s = surfaceOf(image); if (s.lost) throw domError('The WebGL drawing buffer is lost.', 'InvalidStateError'); return s.width && s.height ? { width: s.width, height: s.height, data: pixelsOf(s) } : null; }
    if (image instanceof OffscreenCanvas) { const s = image[S].surface; if (s.lost) throw domError('The WebGL drawing buffer is lost.', 'InvalidStateError'); return s.width && s.height ? { width: s.width, height: s.height, data: pixelsOf(s) } : null; }
    if (image instanceof ImageBitmap) { if (image[S].closed) throw domError('The image source is detached.', 'InvalidStateError'); return image[S]; }
    if (image instanceof ImageData) return { width: image.width, height: image.height, data: image.data };
    if (isA(image, HTMLImageElement) || isA(image, g.SVGImageElement)) {
      const p = N.imagePixels(image, !!forDrawing && isA(image, HTMLImageElement) && sourceOriginClean(image));
      if (!p) { if (image.complete && image.naturalWidth === 0 && image.getAttribute('src')) throw domError("Failed to execute 'drawImage' on 'CanvasRenderingContext2D': The HTMLImageElement provided is in the 'broken' state.", 'InvalidStateError'); return null; }
      if (forDrawing) {
        return { width: p.width, height: p.height, data: new Uint8ClampedArray(p.data),
          [imageSize]: { width: p.naturalWidth, height: p.naturalHeight, vector: p.vector } };
      }
      const nw = image.naturalWidth | 0, nh = image.naturalHeight | 0;
      if (nw > 0 && nh > 0 && (p.width !== nw || p.height !== nh)) return resampled(p, nw, nh);
      return { width: p.width, height: p.height, data: new Uint8ClampedArray(p.data) };
    }
    if (isA(image, HTMLVideoElement)) {
      // The current frame, once one is available (HAVE_CURRENT_DATA).
      if (image.readyState < 2) return null;
      const p = N.imagePixels(image, false);
      return p && p.width && p.height ? { width: p.width, height: p.height, data: new Uint8ClampedArray(p.data) } : null;
    }
    throw new TypeError("The provided value is not of type '(CSSImageValue or HTMLCanvasElement or HTMLImageElement or HTMLVideoElement or ImageBitmap or OffscreenCanvas or SVGImageElement or VideoFrame)'.");
  }

  define('canvasSourcePixels', sourcePixels);
  define('canvasSourceClean', sourceOriginClean);
  hooks.checkCapture = (canvas) => checkReadable(surfaceOf(canvas), 'captureStream');

  class TextMetrics { constructor() { ILLEGAL(); } }
  for (const k of ['width', 'actualBoundingBoxLeft', 'actualBoundingBoxRight', 'fontBoundingBoxAscent', 'fontBoundingBoxDescent', 'actualBoundingBoxAscent', 'actualBoundingBoxDescent', 'emHeightAscent', 'emHeightDescent', 'hangingBaseline', 'alphabeticBaseline', 'ideographicBaseline']) defineProperty(TextMetrics.prototype, k, { get() { return this[S][k]; }, configurable: true, enumerable: true });
  hidden(TextMetrics.prototype, 'getActualBoundingBox', function () { const r = this[S]; return new g.DOMRectReadOnly(-r.actualBoundingBoxLeft, -r.actualBoundingBoxAscent, r.actualBoundingBoxLeft + r.actualBoundingBoxRight, r.actualBoundingBoxAscent + r.actualBoundingBoxDescent); });
  hidden(TextMetrics.prototype, 'getSelectionRects', function () { const r = this[S]; return [new g.DOMRectReadOnly(-r.actualBoundingBoxLeft, -r.fontBoundingBoxAscent, r.width, r.fontBoundingBoxAscent + r.fontBoundingBoxDescent)]; });
  hidden(TextMetrics.prototype, 'getIndexFromOffset', function (offset) { return Math.max(0, Math.round(offset / (this[S].width || 1))); });
  tag(TextMetrics, 'TextMetrics');

  const b64 = (bytes) => { let s = ''; for (let i = 0; i < bytes.length; i += 8192) s += String.fromCharCode.apply(null, bytes.subarray(i, i + 8192)); return g.btoa(s); };
  const mimeOf = (type) => (String(type || '').toLowerCase() === 'image/jpeg' ? 'image/jpeg' : 'image/png');
  function encode(s, type, quality) { const b = s.width && s.height && !s.lost ? N.canvasEncode(s.id, mimeOf(type), quality === undefined ? 0.92 : +quality) : null; return b ? new Uint8Array(b) : null; }

  // -------------------------------------------------------- HTMLCanvasElement
  const contexts = new WeakMap();
  function makeContext(owner, surface, attrs, C) {
    const ctx = Object.create(C.prototype);
    const colorSpace = colorSpaceOf(attrs, 'srgb', 'CanvasRenderingContext2DSettings');
    surface.colorSpace = colorSpace;
    hidden(ctx, S, { canvas: owner, el: isA(owner, HTMLCanvasElement), surface, attrs: { alpha: attrs.alpha !== false, colorSpace, desynchronized: !!attrs.desynchronized, willReadFrequently: !!attrs.willReadFrequently, colorType: 'unorm8' } });
    resetState(ctx);
    surface.ctx = ctx;
    surface.mode = '2d';
    return ctx;
  }
  hooks.getContext = function getContext(type, attrs = {}) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'getContext' on 'HTMLCanvasElement': 1 argument required, but only 0 present.");
    type = String(type);
    if (type === 'experimental-webgl') type = 'webgl';
    const rec = contexts.get(this);
    if (rec) return rec.type === type ? rec.ctx : null;
    if (type === '2d') {
      const ctx = makeContext(this, surfaceOf(this), attrs || {}, CanvasRenderingContext2D);
      contexts.set(this, { type, ctx });
      return ctx;
    }
    if (type === 'bitmaprenderer') {
      const ctx = Object.create(ImageBitmapRenderingContext.prototype);
      const surface = surfaceOf(this); hidden(ctx, S, { canvas: this, surface });
      surface.ctx = ctx; surface.mode = type;
      contexts.set(this, { type, ctx });
      return ctx;
    }
    if (type === 'webgl' || type === 'webgl2') {
      const limits = N.webglLimits(), w = this.width >>> 0, h = this.height >>> 0;
      if (Math.max(w, 1) > limits.maxDimension || Math.max(h, 1) > limits.maxDimension || Math.max(w, 1) * Math.max(h, 1) > limits.maxPixels) {
        this.dispatchEvent(new g.WebGLContextEvent('webglcontextcreationerror', { cancelable: true, statusMessage: 'Drawing buffer exceeds the software renderer limits' }));
        return null;
      }
      const ctx = N.makeWebGLContext(this, surfaceOf(this), attrs === null ? {} : attrs, type === 'webgl2' ? 2 : 1);
      if (ctx) contexts.set(this, { type, ctx });
      return ctx;
    }
    return null;
  };
  // Setting either reflected dimension clears a WebGL drawing buffer even
  // when its numeric value is unchanged, while retaining GL object state.
  // (lazy.js wraps the setters and calls this after the attribute change.)
  hooks.dimensionSet = (canvas) => {
    const surface = surfaces.get(canvas);
    if (surface && surface.mode === 'webgl') {
      surface.width = canvas.width >>> 0; surface.height = canvas.height >>> 0;
      N.resizeWebGLSurface(surface, surface.width, surface.height);
      markDirty(surface);
    } else if (surface && surface.width === canvas.width >>> 0 && surface.height === canvas.height >>> 0) {
      // A 2D bitmap is cleared and its context reset even when the
      // size does not change (a new size is applied, lazily, by
      // surfaceOf()).
      N.canvasResize(surface.id, surface.width, surface.height);
      if (surface.ctx) resetState(surface.ctx);
      markDirty(surface);
    }
  };
  hooks.toDataURL = function toDataURL(type, quality) {
    const s = surfaceOf(this);
    checkReadable(s, 'toDataURL');
    const bytes = encode(s, type, quality);
    return bytes ? `data:${mimeOf(type)};base64,${b64(bytes)}` : 'data:,';
  };
  hooks.toBlob = function toBlob(cb, type, quality) {
    if (typeof cb !== 'function') throw new TypeError("Failed to execute 'toBlob' on 'HTMLCanvasElement': The callback provided as parameter 1 is not a function.");
    checkReadable(surfaceOf(this), 'toBlob');
    const bytes = encode(surfaceOf(this), type, quality);
    const blob = bytes ? new g.Blob([bytes], { type: mimeOf(type) }) : null;
    setTimeout(() => cb(blob), 0);
  };

  // ------------------------------------------------------------ OffscreenCanvas
  const clone = cloneCodec;
  function requireAttached(canvas) {
    if (canvas[S].detached) throw domError('The OffscreenCanvas has been transferred.', 'InvalidStateError');
  }
  class OffscreenCanvas extends bindings.EventTarget {
    constructor(w, h) {
      super();
      hidden(this, S, { surface: newSurface(w >>> 0, h >>> 0, this), ctx: null, type: null, detached: false });
      clone.offscreen.add(this);
    }
    get width() { return this[S].surface.width; }
    set width(v) { requireAttached(this); const s = this[S].surface; s.width = v >>> 0; if (!['webgl', 'webgl2'].includes(this[S].type)) N.canvasResize(s.id, s.width, s.height); if (['webgl', 'webgl2'].includes(this[S].type)) N.resizeWebGLSurface(s, s.width, s.height); else if (this[S].ctx && this[S].type === '2d') resetState(this[S].ctx); }
    get height() { return this[S].surface.height; }
    set height(v) { requireAttached(this); const s = this[S].surface; s.height = v >>> 0; if (!['webgl', 'webgl2'].includes(this[S].type)) N.canvasResize(s.id, s.width, s.height); if (['webgl', 'webgl2'].includes(this[S].type)) N.resizeWebGLSurface(s, s.width, s.height); else if (this[S].ctx && this[S].type === '2d') resetState(this[S].ctx); }
    getContext(type, attrs = {}) {
      requireAttached(this);
      type = String(type);
      if (type === 'experimental-webgl') type = 'webgl';
      if (this[S].ctx) return this[S].type === type ? this[S].ctx : null;
      if (type === '2d') { this[S].ctx = makeContext(this, this[S].surface, attrs || {}, OffscreenCanvasRenderingContext2D); this[S].type = type; return this[S].ctx; }
      if (type === 'bitmaprenderer') { const c = Object.create(ImageBitmapRenderingContext.prototype); hidden(c, S, { canvas: this, surface: this[S].surface }); this[S].surface.ctx = c; this[S].surface.mode = type; this[S].ctx = c; this[S].type = type; return c; }
      if (type === 'webgl' || type === 'webgl2') { const c = N.makeWebGLContext(this, this[S].surface, attrs === null ? {} : attrs, type === 'webgl2' ? 2 : 1); if (c) { this[S].ctx = c; this[S].type = type; } return c; }
      return null;
    }
    transferToImageBitmap() { requireAttached(this); const s = this[S].surface; const bm = makeBitmap(s.width, s.height, pixelsOf(s)); bm[S].originClean = s.originClean !== false; bm[S].colorSpace = surfaceSpace(s); N.canvasResize(s.id, s.width, s.height); return bm; }
    convertToBlob(options = {}) {
      if (this[S].detached) return Promise.reject(domError('The OffscreenCanvas has been transferred.', 'InvalidStateError'));
      if (this[S].surface.originClean === false) return Promise.reject(domError("Failed to execute 'convertToBlob' on 'OffscreenCanvas': Tainted OffscreenCanvas may not be exported.", 'SecurityError'));
      const bytes = encode(this[S].surface, options.type, options.quality);
      return bytes ? Promise.resolve(new g.Blob([bytes], { type: mimeOf(options.type) })) : Promise.reject(domError('The image is empty.', 'IndexSizeError'));
    }
  }
  clone.canvasSize = canvas => [canvas[S].surface.width, canvas[S].surface.height];
  clone.checkCanvasTransfer = canvas => {
    if (canvas[S].detached) throw domError('The OffscreenCanvas has already been transferred.', 'DataCloneError');
    if (canvas[S].type !== null) throw domError('The OffscreenCanvas has a rendering context.', 'InvalidStateError');
  };
  clone.detachCanvas = canvas => {
    const state = canvas[S];
    N.canvasFree(state.surface.id);
    state.surface.width = state.surface.height = 0;
    state.detached = true;
  };
  clone.receiveCanvas = size => new OffscreenCanvas(size[0], size[1]);
  // Serializable ImageData and ImageBitmap (pixels, size, color space,
  // origin-clean flag).
  hooks.platform = [{
      kind: 'ImageData',
      encode: (v) => (v instanceof ImageData ? { w: v.width, h: v.height, cs: v.colorSpace, d: Array.from(v.data) } : null),
      decode: (r) => new ImageData(new Uint8ClampedArray(r.d), r.w, r.h, { colorSpace: r.cs }),
    }, {
      kind: 'ImageBitmap',
      encode: (v) => {
        if (!(v instanceof ImageBitmap)) return null;
        if (v[S].closed) throw domError('An ImageBitmap is detached and could not be cloned.', 'DataCloneError');
        return { w: v[S].width, h: v[S].height, d: Array.from(v[S].data), cs: v[S].colorSpace || 'srgb', clean: v[S].originClean !== false };
      },
      decode: (r) => { const bm = makeBitmap(r.w, r.h, new Uint8ClampedArray(r.d)); bm[S].colorSpace = r.cs; bm[S].originClean = r.clean; return bm; },
    }];
  tag(OffscreenCanvas, 'OffscreenCanvas');
  N.installHandlers(OffscreenCanvas.prototype, ['contextlost', 'contextrestored']);
  // WebIDL shape of the 2D context, Path2D and friends: operation lengths
  // (required argument counts), TypeErrors for missing arguments and
  // foreign receivers, and accessor names.
  {
    const named = N.named;
    // name: [length, required]
    const PATH_IDL = { closePath: 0, moveTo: 2, lineTo: 2, quadraticCurveTo: 4, bezierCurveTo: 6, arcTo: 5, rect: 4, roundRect: 4, arc: 5, ellipse: 7 };
    const CTX_IDL = Object.assign({
      scale: 2, rotate: 1, translate: 2, transform: 6, setTransform: 0, createLinearGradient: 4, createRadialGradient: 6, createConicGradient: 3,
      createPattern: 2, clearRect: 4, fillRect: 4, strokeRect: 4, fill: 0, stroke: 0, clip: 0, isPointInPath: 2, isPointInStroke: 2,
      drawFocusIfNeeded: 1, fillText: 3, strokeText: 3, measureText: 1, drawImage: 3, createImageData: 1, getImageData: 4, putImageData: 3,
      setLineDash: 1, isContextLost: 0, getTransform: 0, resetTransform: 0, beginPath: 0, save: 0, restore: 0, reset: 0, getLineDash: 0,
      getContextAttributes: 0,
    }, PATH_IDL);
    const idl = (P0, table, iface) => {
      for (const [name, n] of Object.entries(table)) {
        const d = getOwnPropertyDescriptor(P0, name);
        if (!d || typeof d.value !== 'function') continue;
        // Receivers own the S slot; the checks run natively before the
        // implementation's frame (no JavaScript wrapper).
        d.value = N.idl(d.value, S, n, n, name, iface);
        defineProperty(P0, name, d);
      }
    };
    idl(CanvasRenderingContext2D.prototype, CTX_IDL, 'CanvasRenderingContext2D');
    idl(Path2D.prototype, Object.assign({ addPath: 1 }, PATH_IDL), 'Path2D');
    idl(CanvasGradient.prototype, { addColorStop: 2 }, 'CanvasGradient');
    idl(CanvasPattern.prototype, { setTransform: 0 }, 'CanvasPattern');
    defineProperty(Path2D, 'length', { value: 0, configurable: true });
    defineProperty(ImageData, 'length', { value: 2, configurable: true });
    for (const P0 of [CanvasRenderingContext2D.prototype, TextMetrics.prototype]) {
      for (const k of Object.getOwnPropertyNames(P0)) {
        const d = getOwnPropertyDescriptor(P0, k);
        if (d.get) named(d.get, 'get ' + k);
        if (d.set) named(d.set, 'set ' + k);
      }
    }
  }
  class OffscreenCanvasRenderingContext2D { constructor() { ILLEGAL(); } }
  for (const k of Reflect.ownKeys(CanvasRenderingContext2D.prototype)) {
    if (k === 'constructor' || k === Symbol.toStringTag || k === 'drawFocusIfNeeded' || k === 'scrollPathIntoView') continue;
    defineProperty(OffscreenCanvasRenderingContext2D.prototype, k, getOwnPropertyDescriptor(CanvasRenderingContext2D.prototype, k));
  }
  tag(OffscreenCanvasRenderingContext2D, 'OffscreenCanvasRenderingContext2D');

  // ------------------------------------------------------------ ImageBitmap
  class ImageBitmap {
    constructor() { ILLEGAL(); }
    get width() { return this[S].closed ? 0 : this[S].width; }
    get height() { return this[S].closed ? 0 : this[S].height; }
    close() { this[S].closed = true; this[S].data = new Uint8ClampedArray(0); }
  }
  tag(ImageBitmap, 'ImageBitmap');
  function makeBitmap(w, h, data) { const b = Object.create(ImageBitmap.prototype); hidden(b, S, { width: w, height: h, data, closed: false }); return b; }
  // createImageBitmap(image[, sx, sy, sw, sh][, options]) (HTML §8.10):
  // argument errors reject at once; the bitmap is cropped (negative sizes
  // flip the rect), resized, optionally flipped and resolved in a task.
  const RESIZE_QUALITY = ['pixelated', 'low', 'medium', 'high'];
  hooks.createImageBitmap = function createImageBitmap(source, ...rest) {
    let crop = null, options = undefined;
    if (rest.length >= 4) { crop = rest.slice(0, 4).map((v) => Number(v) | 0); options = rest[4]; }
    else if (rest.length >= 1) {
      if (rest.length > 1) return Promise.reject(new TypeError(`Failed to execute 'createImageBitmap': Valid arities are: [1, 2, 5, 6], but ${rest.length + 1} arguments provided.`));
      options = rest[0];
    }
    const opt = options == null ? {} : options;
    if (typeof opt !== 'object') return Promise.reject(new TypeError("Failed to execute 'createImageBitmap': The provided value is not of type 'ImageBitmapOptions'."));
    const enumOpt = (k, values, dflt) => { const v = opt[k]; if (v === undefined) return dflt; const s2 = String(v); if (!values.includes(s2)) throw new TypeError(`Failed to read the '${k}' property from 'ImageBitmapOptions': The provided value '${s2}' is not a valid enum value.`); return s2; };
    let orientation, premultiply, conversion, quality;
    try {
      orientation = enumOpt('imageOrientation', ['from-image', 'flipY', 'none'], 'from-image');
      premultiply = enumOpt('premultiplyAlpha', ['none', 'premultiply', 'default'], 'default');
      conversion = enumOpt('colorSpaceConversion', ['none', 'default'], 'default');
      quality = enumOpt('resizeQuality', RESIZE_QUALITY, 'low');
    } catch (e) { return Promise.reject(e); }
    const rw = opt.resizeWidth === undefined ? undefined : Number(opt.resizeWidth) >>> 0;
    const rh = opt.resizeHeight === undefined ? undefined : Number(opt.resizeHeight) >>> 0;
    if (crop && (crop[2] === 0 || crop[3] === 0)) return Promise.reject(new RangeError(`The crop rect ${crop[2] === 0 ? 'width' : 'height'} is 0.`));
    if (rw === 0 || rh === 0) return Promise.reject(domError(`The resize ${rw === 0 ? 'width' : 'height'} is 0.`, 'InvalidStateError'));
    if (source instanceof ImageBitmap && source[S].closed) return Promise.reject(domError('The image source is detached.', 'InvalidStateError'));
    if (source === null || source === undefined || typeof source !== 'object') return Promise.reject(new TypeError("Failed to execute 'createImageBitmap': The provided value is not of type '(Blob or HTMLCanvasElement or HTMLImageElement or HTMLVideoElement or ImageBitmap or ImageData or OffscreenCanvas or SVGImageElement or VideoFrame)'."));
    const build = (px, space, clean) => {
      let [sx, sy, sw, sh] = crop || [0, 0, px.width, px.height];
      if (sw < 0) { sx += sw; sw = -sw; }
      if (sh < 0) { sy += sh; sh = -sh; }
      if (sw * sh * 4 > 0x7fffffff) throw domError('The ImageBitmap could not be allocated.', 'InvalidStateError');
      // Output size: both resize sizes, or one with the crop's aspect ratio.
      let ow = sw, oh = sh;
      if (rw !== undefined && rh !== undefined) { ow = rw; oh = rh; }
      else if (rw !== undefined) { ow = rw; oh = Math.ceil(sh * rw / sw); }
      else if (rh !== undefined) { oh = rh; ow = Math.ceil(sw * rh / sh); }
      if (ow * oh * 4 > 0x7fffffff) throw domError('The ImageBitmap could not be allocated.', 'InvalidStateError');
      if (ow === sw && oh === sh) {
        // Unscaled: copy the pixels exactly, so colors of transparent pixels survive.
        const data = new Uint8ClampedArray(ow * oh * 4), src = px.data;
        for (let y = 0; y < oh; y++) {
          const iy = sy + (orientation === 'flipY' ? oh - 1 - y : y); if (iy < 0 || iy >= px.height) continue;
          for (let x = 0; x < ow; x++) {
            const ix = sx + x; if (ix < 0 || ix >= px.width) continue;
            const from = (iy * px.width + ix) * 4, to = (y * ow + x) * 4;
            data[to] = src[from]; data[to + 1] = src[from + 1]; data[to + 2] = src[from + 2]; data[to + 3] = src[from + 3];
          }
        }
        const bm = makeBitmap(ow, oh, data);
        bm[S].originClean = clean;
        bm[S].colorSpace = space;
        bm[S].premultiplyAlpha = premultiply;
        return bm;
      }
      const id = N.canvasNew(ow, oh);
      try {
        // Pixels outside the source are transparent black.
        const m = orientation === 'flipY' ? [1, 0, 0, -1, 0, oh] : [1, 0, 0, 1, 0, 0];
        const ix0 = Math.max(0, sx), iy0 = Math.max(0, sy), ix1 = Math.min(px.width, sx + sw), iy1 = Math.min(px.height, sy + sh);
        if (ix1 > ix0 && iy1 > iy0) {
          const fx = ow / sw, fy = oh / sh;
          const dr = [(ix0 - sx) * fx, (iy0 - sy) * fy, (ix1 - ix0) * fx, (iy1 - iy0) * fy];
          N.canvasDrawImage(id, px.data, px.width, px.height, F64([ix0, iy0, ix1 - ix0, iy1 - iy0]), F64(dr), F64(m), { alpha: 1, op: 'source-over', clip: null, shadowColor: null, shadowBlur: 0, shadowOffsetX: 0, shadowOffsetY: 0 }, quality !== 'pixelated');
        }
        const data = new Uint8ClampedArray(N.canvasGetImageData(id, 0, 0, ow, oh));
        const bm = makeBitmap(ow, oh, data);
        bm[S].originClean = clean;
        bm[S].colorSpace = space;
        bm[S].premultiplyAlpha = premultiply;
        return bm;
      } finally { N.canvasFree(id); }
    };
    return new Promise((resolve, reject) => {
      // (The answer belongs to the pixels taken now: the source may show
      // something else when the bitmap is made.)
      const finish = (px, space) => {
        const clean = sourceOriginClean(source);
        setTimeout(() => { try { resolve(build(px, space, clean)); } catch (e) { reject(e); } }, 0);
      };
      try {
        if (source instanceof g.Blob) {
          source.arrayBuffer().then((buf) => {
            const d = N.decodeImage(new Uint8Array(buf));
            if (!d) { reject(domError('The source image could not be decoded.', 'InvalidStateError')); return; }
            finish({ width: d.width, height: d.height, data: new Uint8ClampedArray(d.data) }, 'srgb');
          }, reject);
          return;
        }
        if (isA(source, HTMLImageElement) && !source.complete) {
          source.addEventListener('load', () => { try { finish(sourcePixels(source), 'srgb'); } catch (e) { reject(e); } }, { once: true });
          source.addEventListener('error', () => reject(domError('The image element contains no image data.', 'InvalidStateError')), { once: true });
          return;
        }
        const px = sourcePixels(source);
        if (!px) { reject(domError('The source image could not be decoded.', 'InvalidStateError')); return; }
        finish(px, sourceSpace(source));
      } catch (e) { reject(e); }
    });
  };
  class ImageBitmapRenderingContext {
    constructor() { ILLEGAL(); }
    get canvas() { return this[S].canvas; }
    transferFromImageBitmap(bm) {
      const isEl = isA(this[S].canvas, HTMLCanvasElement);
      if (bm === null) { const s = isEl ? surfaceOf(this[S].canvas) : this[S].surface; s.originClean = true; N.canvasResize(s.id, s.width, s.height); markDirty(s); return; }
      if (bm[S].closed) throw domError("Failed to execute 'transferFromImageBitmap': The input ImageBitmap has been detached", 'InvalidStateError');
      if (isEl) { this[S].canvas.width = bm.width; this[S].canvas.height = bm.height; }
      const t = isEl ? surfaceOf(this[S].canvas) : this[S].surface;
      N.canvasPutImageData(t.id, bm[S].data, bm.width, bm.height, 0, 0, 0, 0, bm.width, bm.height);
      // The bitmap's origin goes with its pixels.
      t.originClean = bm[S].originClean !== false;
      bm.close();
      markDirty(t);
    }
  }
  tag(ImageBitmapRenderingContext, 'ImageBitmapRenderingContext');

  define('CanvasRenderingContext2D', CanvasRenderingContext2D);
  define('OffscreenCanvasRenderingContext2D', OffscreenCanvasRenderingContext2D);
  define('OffscreenCanvas', OffscreenCanvas);
  define('CanvasGradient', CanvasGradient);
  define('CanvasPattern', CanvasPattern);
  define('Path2D', Path2D);
  define('ImageData', ImageData);
  define('ImageBitmap', ImageBitmap);
  define('ImageBitmapRenderingContext', ImageBitmapRenderingContext);
  define('TextMetrics', TextMetrics);
})
