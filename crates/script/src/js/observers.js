// IntersectionObserver (https://w3c.github.io/IntersectionObserver/) and
// ResizeObserver (https://drafts.csswg.org/resize-observer/), driven by the
// real layout: the host runs the "update the rendering" hook below after
// DOM changes, scrolling and viewport changes.
(function () {
  'use strict';
  const g = globalThis;
  const N = g.__rhNative;
  const define = (name, value) => Object.defineProperty(g, name, { value, writable: true, configurable: true });
  const hidden = (o, k, v) => Object.defineProperty(o, k, { value: v, writable: true, configurable: true });
  const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const S = Symbol('observer');
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const ios = new Set();
  const ros = new Set();
  const now = () => g.performance.now();
  const rect = (x, y, w, h) => new g.DOMRectReadOnly(x, y, w, h);
  const isElement = (v) => N.nodeKind(v) === 1 || v instanceof g.Element;

  function updateActive() { N.setRenderObservers(ios.size + ros.size > 0); }

  // Registration changes and cross-document adoptions invalidate the
  // native index. Rebuild once per batch from the current wrappers.
  function recordTargets() {
    const targets = [];
    for (const io of ios) {
      const st = io[S];
      // An unrelated element can cover the target.
      if (st.trackVisibility) return;
      if (st.root !== null) targets.push(st.root);
      for (const target of st.targets.keys()) targets.push(target);
    }
    for (const ro of ros) {
      for (const target of ro[S].targets.keys()) targets.push(target);
    }
    N.setRenderTargets(targets);
  }

  // --------------------------------------------------- IntersectionObserver

  const MARGIN_UNITS = { px: 1, cm: 96 / 2.54, mm: 96 / 25.4, q: 96 / 101.6, in: 96, pt: 96 / 72, pc: 16 };
  const syntaxError = (msg) => new g.DOMException(msg, 'SyntaxError');

  // The "parse a margin" steps: one to four <length> (absolute units and
  // px) or <percentage> values; the lengths are kept in whole pixels, as
  // the serialization does.
  function parseMargin(text, what) {
    const fail = (why) => syntaxError(`Failed to construct 'IntersectionObserver': ${what} ${why}.`);
    const parts = String(text).trim().split(/\s+/).filter(Boolean);
    if (parts.length > 4) throw fail('must have at most four values');
    const vals = parts.map((p) => {
      const m = /^([+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?)(px|%|cm|mm|q|in|pt|pc)?$/i.exec(p);
      if (!m) throw fail('must be specified in pixels or percent');
      const v = parseFloat(m[1]);
      const unit = (m[2] || '').toLowerCase();
      if (!unit && v !== 0) throw fail('must be specified in pixels or percent');
      if (unit === '%') return { v, pct: true };
      return { v: Math.trunc(v * (MARGIN_UNITS[unit || 'px'])), pct: false };
    });
    if (vals.length === 0) vals.push({ v: 0, pct: false });
    // CSS margin shorthand: top, right, bottom, left.
    if (vals.length === 1) vals.push(vals[0], vals[0], vals[0]);
    else if (vals.length === 2) vals.push(vals[0], vals[1]);
    else if (vals.length === 3) vals.push(vals[1]);
    return vals;
  }
  const marginText = (m) => m.map((x) => x.v + (x.pct ? '%' : 'px')).join(' ');
  const marginActive = (m) => m.some((x) => x.v !== 0);

  class IntersectionObserverEntry {
    constructor(init) {
      init = init || {};
      hidden(this, S, {
        time: +init.time || 0,
        rootBounds: init.rootBounds ? g.DOMRectReadOnly.fromRect(init.rootBounds) : null,
        boundingClientRect: g.DOMRectReadOnly.fromRect(init.boundingClientRect || {}),
        intersectionRect: g.DOMRectReadOnly.fromRect(init.intersectionRect || {}),
        isIntersecting: !!init.isIntersecting,
        isVisible: !!init.isVisible,
        intersectionRatio: +init.intersectionRatio || 0,
        target: init.target || null,
      });
    }
    get time() { return this[S].time; }
    get rootBounds() { return this[S].rootBounds; }
    get boundingClientRect() { return this[S].boundingClientRect; }
    get intersectionRect() { return this[S].intersectionRect; }
    get isIntersecting() { return this[S].isIntersecting; }
    get isVisible() { return this[S].isVisible; }
    get intersectionRatio() { return this[S].intersectionRatio; }
    get target() { return this[S].target; }
    toJSON() { const o = {}; for (const k of ['time', 'rootBounds', 'boundingClientRect', 'intersectionRect', 'isIntersecting', 'isVisible', 'intersectionRatio', 'target']) o[k] = this[k]; return o; }
  }
  tag(IntersectionObserverEntry, 'IntersectionObserverEntry');

  const isDocumentNode = (n) => N.nodeKind(n) === 9 || n instanceof g.Document;

  class IntersectionObserver {
    constructor(callback, options = {}) {
      if (typeof callback !== 'function') throw new TypeError("Failed to construct 'IntersectionObserver': parameter 1 is not of type 'Function'.");
      options = options || {};
      const root = options.root === undefined ? null : options.root;
      if (root !== null && !isElement(root) && !isDocumentNode(root)) throw new TypeError("Failed to construct 'IntersectionObserver': Failed to read the 'root' property from 'IntersectionObserverInit': The provided value is not of type '(Document or Element)'.");
      let thr = options.threshold === undefined ? [0] : options.threshold;
      if (thr !== null && typeof thr === 'object' && typeof thr[Symbol.iterator] === 'function') thr = Array.from(thr);
      thr = (Array.isArray(thr) ? thr : [thr]).map((t) => {
        const n = Number(t);
        if (!Number.isFinite(n)) throw new TypeError("Failed to construct 'IntersectionObserver': The provided double value is non-finite.");
        return n;
      });
      for (const t of thr) if (!(t >= 0 && t <= 1)) throw new RangeError("Failed to construct 'IntersectionObserver': Threshold values must be numbers between 0 and 1");
      if (thr.length === 0) thr = [0];
      thr.sort((a, b) => a - b);
      const margin = parseMargin(options.rootMargin === undefined ? '0px' : options.rootMargin, 'rootMargin');
      const scrollMargin = parseMargin(options.scrollMargin === undefined ? '0px' : options.scrollMargin, 'scrollMargin');
      const trackVisibility = !!options.trackVisibility;
      let delay = Number(options.delay === undefined ? 0 : options.delay);
      if (!Number.isFinite(delay)) throw new TypeError("Failed to construct 'IntersectionObserver': The provided double value is non-finite.");
      // Tracking visibility costs hit tests: the spec floors the delay at 100 ms.
      if (trackVisibility && delay < 100) delay = 100;
      if (delay < 0) delay = 0;
      hidden(this, S, { callback, root, thresholds: Object.freeze(thr), margin, scrollMargin, delay, trackVisibility, targets: new Map(), records: [], lastRun: -Infinity });
    }
    get root() { return this[S].root; }
    get rootMargin() { return marginText(this[S].margin); }
    get scrollMargin() { return marginText(this[S].scrollMargin); }
    get thresholds() { return this[S].thresholds; }
    get delay() { return this[S].delay; }
    get trackVisibility() { return this[S].trackVisibility; }
    observe(target) {
      if (!isElement(target)) throw new TypeError("Failed to execute 'observe' on 'IntersectionObserver': parameter 1 is not of type 'Element'.");
      if (this[S].targets.has(target)) return;
      this[S].targets.set(target, { index: -1, intersecting: false, visible: false });
      ios.add(this);
      updateActive();
      N.requestRenderUpdate();
    }
    unobserve(target) {
      if (!isElement(target)) throw new TypeError("Failed to execute 'unobserve' on 'IntersectionObserver': parameter 1 is not of type 'Element'.");
      this[S].targets.delete(target);
      if (!this[S].targets.size) ios.delete(this);
      updateActive();
    }
    disconnect() { this[S].targets.clear(); ios.delete(this); updateActive(); }
    takeRecords() { const r = this[S].records; this[S].records = []; return r; }
  }
  tag(IntersectionObserver, 'IntersectionObserver');

  // ---- geometry. Rectangles are { l, t, r, b } edges; coordinates snap to
  // 1/64 px like layout units so equal edges stay equal.
  const snap = (v) => Math.round(v * 64) / 64;
  const mk = (l, t, r, b) => ({ l: snap(l), t: snap(t), r: snap(r), b: snap(b) });
  const fromDOMRect = (d) => mk(d.left, d.top, d.right, d.bottom);
  const emptyRect = () => ({ l: 0, t: 0, r: 0, b: 0 });
  const meets = (a, b) => a.l <= b.r && b.l <= a.r && a.t <= b.b && b.t <= a.b;
  const intersect = (a, b) => (a.r >= a.l && a.b >= a.t && b.r >= b.l && b.b >= b.t && meets(a, b) ? { l: Math.max(a.l, b.l), t: Math.max(a.t, b.t), r: Math.min(a.r, b.r), b: Math.min(a.b, b.b) } : null);
  const toDOM = (r) => rect(r.l, r.t, r.r - r.l, r.b - r.t);

  const csOf = (el) => { try { return g.getComputedStyle(el); } catch (e) { return null; } };
  // Read only the current values we need, through the same live CSSOM
  // accessor used by computed declarations. A replacement supplied by
  // script must still be called on each step of the containing block walk.
  const originalGetComputedStyle = g.getComputedStyle;
  const nativeStyle = Symbol('native style');
  const E = g.Element.prototype;
  const originalRect = E.getBoundingClientRect, originalRects = E.getClientRects;
  const plainGeometry = (el) => g.getComputedStyle === originalGetComputedStyle
    && el.getBoundingClientRect === originalRect && el.getClientRects === originalRects;
  function styleFor(el) {
    try {
      const read = g.getComputedStyle;
      if (read === originalGetComputedStyle && N.nodeKind(el) === 1) return nativeStyle;
      return Reflect.apply(read, g, [el]);
    } catch (e) { return null; }
  }
  const flatParent = (el) => {
    if (el.assignedSlot) return el.assignedSlot;
    const p = el.parentNode;
    if (!p) return null;
    if (p.nodeType === 11) return p.host || null;
    return p.nodeType === 1 ? p : null;
  };
  const docOf = (el) => el.ownerDocument || el;
  const frameElementOf = (doc) => {
    try { const w = doc.defaultView; return w ? w.frameElement : null; } catch (e) { return null; }
  };
  function styleValue(el, cs, property, attr) {
    return cs === nativeStyle ? N.computedValue(el, property) : cs[attr || property];
  }
  function hasEffect(el, cs, property, attr) {
    if (cs !== nativeStyle) return cs[attr || property] && cs[attr || property] !== 'none';
    const value = N.computedValue(el, property);
    return value && value !== 'none';
  }
  function transformsFor(el, cs) {
    return hasEffect(el, cs, 'transform') || hasEffect(el, cs, 'perspective')
      || hasEffect(el, cs, 'filter') || hasEffect(el, cs, 'backdrop-filter', 'backdropFilter')
      || /\b(transform|perspective|filter)\b/.test(styleValue(el, cs, 'will-change', 'willChange') || '')
      || /\b(paint|layout|strict|content)\b/.test(styleValue(el, cs, 'contain') || '');
  }
  const clipsAxis = (v) => v && v !== 'visible';
  const scrollsAxis = (v) => v === 'hidden' || v === 'scroll' || v === 'auto';

  // The element whose box the box of `el` is positioned against, or null
  // for the viewport (Intersection Observer: the containing block chain).
  function containingParent(el, cs) {
    const pos = cs === nativeStyle ? N.computedValue(el, 'position') : cs ? cs.position : 'static';
    let p = flatParent(el);
    if (pos === 'fixed' || pos === 'absolute') {
      while (p) {
        const pcs = styleFor(p);
        if (pcs && (transformsFor(p, pcs) || (pos === 'absolute' && styleValue(p, pcs, 'position') !== 'static'))) return p;
        p = flatParent(p);
      }
      return null;
    }
    return p;
  }

  // Padding box of an element in its document's client coordinates (the
  // border box mapped through any transform on a scaled box).
  function paddingBox(el) {
    const r = el.getBoundingClientRect();
    const ow = el.offsetWidth, oh = el.offsetHeight;
    const sx = ow > 0 && r.width > 0 ? r.width / ow : 1, sy = oh > 0 && r.height > 0 ? r.height / oh : 1;
    const cl = el.clientLeft, ct = el.clientTop;
    const cw = el.clientWidth || (ow - 2 * cl), ch = el.clientHeight || (oh - 2 * ct);
    return mk(r.left + cl * sx, r.top + ct * sy, r.left + (cl + cw) * sx, r.top + (ct + ch) * sy);
  }

  // The edge an `overflow: hidden | clip` box clips at: the padding box,
  // or the box `overflow-clip-margin` names (the content box for an <svg>
  // viewport) grown by its length. Scrollable overflow clips at the padding box.
  function clipEdge(el, cs) {
    const pb = paddingBox(el);
    // Geometry getters can run script. Re-read the live axes after them.
    const ox = styleValue(el, cs, 'overflow-x', 'overflowX');
    const oy = styleValue(el, cs, 'overflow-y', 'overflowY');
    const edgeKind = (v) => v === 'hidden' || v === 'clip';
    if (!edgeKind(ox) && !edgeKind(oy)) return pb;
    const margin = styleValue(el, cs, 'overflow-clip-margin', 'overflowClipMargin');
    const svgViewport = el.namespaceURI === 'http://www.w3.org/2000/svg' && el.localName === 'svg';
    if (!svgViewport && (!margin || margin === '0px')) return pb;
    const words = String(margin || '').trim().split(/\s+/).filter(Boolean);
    const named = words.find((w) => /-box$/.test(w));
    const box = named || (svgViewport ? 'content-box' : 'padding-box');
    const len = words.map((w) => (/px$/.test(w) ? parseFloat(w) : NaN)).find((n) => !Number.isNaN(n)) || 0;
    let r = pb;
    if (box === 'content-box') {
      const px = (prop, attr) => parseFloat(styleValue(el, cs, prop, attr)) || 0;
      r = mk(pb.l + px('padding-left', 'paddingLeft'), pb.t + px('padding-top', 'paddingTop'),
        pb.r - px('padding-right', 'paddingRight'), pb.b - px('padding-bottom', 'paddingBottom'));
    } else if (box === 'border-box') {
      r = fromDOMRect(el.getBoundingClientRect());
    }
    if (len) r = mk(r.l - len, r.t - len, r.r + len, r.b + len);
    // Only the axes that clip by edge move; the others keep the padding box.
    return mk(edgeKind(ox) ? r.l : pb.l, edgeKind(oy) ? r.t : pb.t, edgeKind(ox) ? r.r : pb.r, edgeKind(oy) ? r.b : pb.b);
  }

  // `clip-path: inset(...)` as a clip rectangle on the element's border box
  // (other shapes are not clipped).
  function insetClip(el, value, inset) {
    // Share only the parsed CSS tokens, never a resolved box. Two elements
    // can use the same inset percentages with different sizes and positions.
    let sides = inset && inset.text === value ? inset.sides : null;
    if (!sides) {
      const m = /^inset\(([^)]*)\)/.exec(value);
      if (!m) return null;
      const parts = m[1].split(/\s+round\s+/)[0].trim().split(/\s+/).filter(Boolean);
      if (!parts.length) return null;
      const t = parts[0], r = parts[1] || t;
      sides = { t, r, b: parts[2] || t, l: parts[3] || r };
      if (inset) { inset.text = value; inset.sides = sides; }
    }
    const br = el.getBoundingClientRect();
    const w = br.width, h = br.height;
    const num = (v, of) => v.endsWith('%') ? (parseFloat(v) / 100) * of : parseFloat(v);
    return mk(br.left + num(sides.l, w), br.top + num(sides.t, h), br.right - num(sides.r, w), br.bottom - num(sides.b, h));
  }

  // Grow a clip rectangle by a margin ('%' of the rectangle's own size).
  function growBy(rc, m) {
    const w = rc.r - rc.l, h = rc.b - rc.t;
    const px = (x, of) => (x.pct ? (x.v / 100) * of : x.v);
    const t = px(m[0], h), r = px(m[1], w), b = px(m[2], h), l = px(m[3], w);
    const out = { l: rc.l - l, t: rc.t - t, r: rc.r + r, b: rc.b + b };
    // Negative margins never invert the rectangle (rounding at 100%).
    if (out.r < out.l) out.l = out.r = (out.l + out.r) / 2;
    if (out.b < out.t) out.t = out.b = (out.t + out.b) / 2;
    return mk(out.l, out.t, out.r, out.b);
  }

  const viewportRect = (doc) => {
    let de = doc.documentElement;
    // In quirks mode the root element's clientWidth / clientHeight are its
    // own box (a document taller than the view reports its full height);
    // the body reports the viewport (CSSOM View).
    if (doc === g.document && doc.compatMode === 'BackCompat' && doc.body) de = doc.body;
    return mk(0, 0, (de && de.clientWidth) || g.innerWidth, (de && de.clientHeight) || g.innerHeight);
  };

  const SAME = Symbol('same');
  const rootClips = (el, cs) => cs && ((cs === nativeStyle ? clipsAxis(N.computedValue(el, 'overflow')) : clipsAxis(cs.overflowX) || clipsAxis(cs.overflowY))
    || /\b(paint|strict|content)\b/.test(styleValue(el, cs, 'contain') || ''));

  const noIntersection = () => ({ tr: emptyRect(), trRaw: emptyRect(), ir: emptyRect(), rb: emptyRect(), intersecting: false, rendered: false });

  // Compute the intersection of one target with the observer's root.
  // Returns { tr, ir, rb, intersecting, rendered } in the target document's
  // client coordinates (rb is null when the root bounds are not exposed).
  function compute(io, target, inset, seen) {
    const st = io[S];
    const edges = seen && seen.edges;
    // (Until the host has answered: any other way out forgets.)
    if (seen) seen.edges = null;
    if (!target.isConnected) return noIntersection();
    const root = st.root;
    const rootIsDoc = root !== null && isDocumentNode(root);
    const rootEl = root !== null && !rootIsDoc ? root : null;
    if (rootEl && !rootEl.isConnected) return noIntersection();
    // The ordinary case, a target in a page that is not in a frame: the
    // host walks the containing blocks (`compute` below is what it does).
    // `seen` is what it found last: SAME when that still holds.
    if (seen && inset.top && target !== rootEl && (!rootIsDoc || root === g.document)
        && target.ownerDocument === g.document && !marginActive(st.scrollMargin) && plainGeometry(target)) {
      const b = edges || new Float64Array(9).fill(NaN);
      const end = N.observedGeometry(target, rootEl, b);
      if (end !== 0) {
        seen.edges = b;
        if (inset.io !== io) {
          let base;
          if (!rootEl) base = viewportRect(g.document);
          else {
            const cs = styleFor(rootEl);
            base = rootClips(rootEl, cs) ? paddingBox(rootEl) : fromDOMRect(rootEl.getBoundingClientRect());
          }
          const rb = marginActive(st.margin) ? growBy(base, st.margin) : base, last = st.rb;
          if (!last || last.l !== rb.l || last.t !== rb.t || last.r !== rb.r || last.b !== rb.b) st.rb = rb;
          inset.io = io;
        }
        const rb = st.rb;
        if (end === 4 && seen.rb === rb && !st.trackVisibility) return SAME;
        seen.rb = rb;
        if (b[8] === 1) return noIntersection();
        const tr = mk(b[0], b[1], b[2], b[3]);
        let ir = rootEl && b[8] !== 3 ? null : intersect(tr, { l: b[4], t: b[5], r: b[6], b: b[7] });
        if (ir) ir = intersect(ir, rb);
        return { tr, trRaw: { l: b[0], t: b[1], r: b[2], b: b[3] }, ir, rb, intersecting: !!ir, rendered: true };
      }
    }
    // (Skipped contents have geometry only for scripts that ask.)
    if (N.inSkippedContents(target)) return noIntersection();
    const first = target.getClientRects();
    const r0 = target.getBoundingClientRect();
    if (first.length === 0 && r0.width === 0 && r0.height === 0) return noIntersection();
    const tr = fromDOMRect(r0);
    const trRaw = { l: r0.left, t: r0.top, r: r0.right, b: r0.bottom };
    const targetDoc = docOf(target);
    if (rootEl && rootEl === target) return { tr, trRaw, ir: emptyRect(), rb: emptyRect(), intersecting: false, rendered: true };
    let ir = tr;
    let ox = 0, oy = 0, ss = 1, st2 = 1; // target document -> current document: p * (ss, st2) + (ox, oy)
    let cur = target;
    let doc = targetDoc;
    let marginsOk = true; // scrollMargin reaches only same-origin frames
    const scrollM = marginActive(st.scrollMargin) ? st.scrollMargin : null;
    let crossOrigin = false;
    let reachedRoot = false;
    for (let hops = 0; hops < 32; hops++) {
      // Walk the containing block chain inside `doc`.
      for (let guard = 0; guard < 4096; guard++) {
        const cs = styleFor(cur);
        const path = cs === nativeStyle ? N.computedValue(cur, 'clip-path') : cs && cs.clipPath;
        if (path && path !== 'none') {
          const cp = insetClip(cur, path, cs === nativeStyle ? inset : null);
          if (cp) { ir = intersect(ir, cp); if (!ir) break; }
        }
        const parent = containingParent(cur, cs);
        if (!parent) break;
        const pcs = styleFor(parent);
        if (parent === rootEl) {
          reachedRoot = true;
          break;
        }
        const native = pcs === nativeStyle;
        if (pcs && (native || pcs.display !== 'contents')) {
          // Native CSSOM serializes the same axes as one keyword if equal,
          // otherwise as two space-separated keywords, x before y.
          const overflow = native && N.computedValue(parent, 'overflow');
          const cx = native ? overflow && overflow !== 'visible' && !overflow.startsWith('visible ') : clipsAxis(pcs.overflowX);
          const cy = native ? overflow && overflow !== 'visible' && !overflow.endsWith(' visible') : clipsAxis(pcs.overflowY);
          const contain = native ? N.computedValue(parent, 'contain') : pcs.contain;
          const paintContain = contain && contain !== 'none' && /\b(paint|strict|content)\b/.test(contain);
          if ((cx || cy || paintContain) && (!native || N.computedValue(parent, 'display') !== 'contents')) {
            let pb = paintContain ? paddingBox(parent) : clipEdge(parent, pcs);
            if (scrollM && marginsOk && (scrollsAxis(styleValue(parent, pcs, 'overflow-x', 'overflowX'))
                || scrollsAxis(styleValue(parent, pcs, 'overflow-y', 'overflowY')))) pb = growBy(pb, scrollM);
            const clip = { l: cx || paintContain ? pb.l : -Infinity, r: cx || paintContain ? pb.r : Infinity, t: cy || paintContain ? pb.t : -Infinity, b: cy || paintContain ? pb.b : Infinity };
            ir = intersect(ir, clip);
            if (!ir) break;
          }
        }
        cur = parent;
      }
      if (reachedRoot) break;
      if (!ir) break;
      // Out of the chain: the document's viewport clips (a document root's
      // rectangle, or an ancestor of a frame boundary).
      if (rootEl && docOf(rootEl) === doc) { ir = null; break; }
      if (rootIsDoc && root === doc) { reachedRoot = true; break; }
      const fe = frameElementOf(doc);
      if (!fe) {
        // Top-level document, or a frame whose owner we cannot reach.
        const isTop = (() => { try { return doc.defaultView === doc.defaultView.top; } catch (e) { return true; } })();
        if (!isTop) { crossOrigin = true; }
        reachedRoot = !rootEl && !rootIsDoc;
        break;
      }
      // Clip to this frame's viewport, then continue in the parent document.
      let vp = viewportRect(doc);
      if (scrollM && marginsOk) vp = growBy(vp, scrollM);
      ir = intersect(ir, vp);
      if (!ir) break;
      const fr = fe.getBoundingClientRect();
      const ow = fe.offsetWidth, oh = fe.offsetHeight;
      const sx = ow > 0 && fr.width > 0 ? fr.width / ow : 1, sy = oh > 0 && fr.height > 0 ? fr.height / oh : 1;
      const px = (v) => parseFloat(v) || 0;
      const fcs = csOf(fe);
      const dx = fr.left + (fe.clientLeft + (fcs ? px(fcs.paddingLeft) : 0)) * sx;
      const dy = fr.top + (fe.clientTop + (fcs ? px(fcs.paddingTop) : 0)) * sy;
      const mapR = (a) => ({ l: snap(dx + a.l * sx), t: snap(dy + a.t * sy), r: snap(dx + a.r * sx), b: snap(dy + a.b * sy) });
      ir = mapR(ir);
      ox = dx + ox * sx;
      oy = dy + oy * sy;
      ss *= sx;
      st2 *= sy;
      // The frame's content box clips too.
      const content = mk(dx, dy, dx + (fe.clientWidth - (fcs ? px(fcs.paddingLeft) + px(fcs.paddingRight) : 0)) * sx, dy + (fe.clientHeight - (fcs ? px(fcs.paddingTop) + px(fcs.paddingBottom) : 0)) * sy);
      ir = intersect(ir, content);
      if (!ir) break;
      cur = fe;
      doc = docOf(fe);
    }
    // The root intersection rectangle, in the coordinates of the document
    // the root lives in; the implicit root is the top-level viewport (not
    // exposed across origins).
    let rb = null, base = null;
    if (rootEl) {
      const pcs = styleFor(rootEl);
      const clips = rootClips(rootEl, pcs);
      base = clips ? paddingBox(rootEl) : fromDOMRect(rootEl.getBoundingClientRect());
      rb = base;
    } else if (rootIsDoc) {
      base = viewportRect(root);
      rb = base;
    } else {
      let d = targetDoc;
      for (let i = 0; i < 32; i++) { const fe = frameElementOf(d); if (!fe) break; d = docOf(fe); }
      let isTop = false;
      try { isTop = d.defaultView === d.defaultView.top; } catch (e) { /* cross-origin */ }
      if (isTop) { base = viewportRect(d); rb = base; }
    }
    if (rb && marginActive(st.margin)) rb = growBy(rb, st.margin);
    // The viewport is a scroll container too: the scroll margin grows the
    // clip of the document the chain ended in, inside the root margin.
    let clipR = rb || viewportRect(doc);
    if (crossOrigin && reachedRoot && !rootEl && !rootIsDoc && doc === g.document) {
      // Behind a cross-origin owner the frame cannot be mapped from script:
      // the host knows how much of this viewport shows in the top-level one.
      const fv = N.frameVisibility();
      if (fv) clipR = mk(fv[0], fv[1], fv[2], fv[3]);
    }
    if (scrollM && !rootEl && (rootIsDoc || reachedRoot) && !crossOrigin) {
      const b = base || viewportRect(doc);
      clipR = growBy(b, scrollM);
      if (rb && marginActive(st.margin)) clipR = growBy(clipR, st.margin);
    }
    if (!reachedRoot) ir = null;
    else if (ir) ir = intersect(ir, clipR);
    // Back to the target document's space (undo the frame translations).
    const inv = (a) => (a && (ox || oy || ss !== 1 || st2 !== 1) ? mk((a.l - ox) / ss, (a.t - oy) / st2, (a.r - ox) / ss, (a.b - oy) / st2) : a);
    return { tr, trRaw, ir: ir ? inv(ir) : null, rb, intersecting: !!ir, rendered: true };
  }

  // ---- IntersectionObserver v2: visibility. `isVisible` is true only when
  // the target is rendered with no filter, opacity, non-translation
  // transform or similar effect on it or its ancestors, and nothing painted
  // above it covers any of the sampled points of its visible rectangle.
  // Cross-origin frames cannot be inspected, so those report false.
  const isTranslation = (t) => {
    if (!t || t === 'none') return true;
    const m = /^matrix\(([^)]*)\)$/.exec(t);
    if (!m) return false;
    const v = m[1].split(',').map(parseFloat);
    return v.length === 6 && Math.abs(v[0] - 1) < 1e-6 && Math.abs(v[1]) < 1e-6 && Math.abs(v[2]) < 1e-6 && Math.abs(v[3] - 1) < 1e-6;
  };
  const hasEffects = (el) => {
    for (let e = el; e; e = flatParent(e)) {
      const cs = csOf(e);
      if (!cs) return true;
      if (cs.visibility === 'hidden' && e === el) return true;
      if (parseFloat(cs.opacity) !== 1) return true;
      if ((cs.filter && cs.filter !== 'none') || (cs.backdropFilter && cs.backdropFilter !== 'none')) return true;
      if (!isTranslation(cs.transform)) return true;
      if (cs.mixBlendMode && cs.mixBlendMode !== 'normal') return true;
      if (cs.webkitBoxReflect && cs.webkitBoxReflect !== 'none') return true;
    }
    return false;
  };
  const contains = (a, b) => { for (let e = b; e; e = flatParent(e)) if (e === a) return true; return false; };
  // Shadows paint outside their element's box and cannot be hit tested: an
  // unrelated element whose box-shadow, text-shadow or drop-shadow filter
  // may reach the rectangle counts as covering it.
  function shadowReach(cs) {
    let out = null;
    const take = (text, spreadToo) => {
      for (const part of String(text || '').split(/,(?![^(]*\))/)) {
        if (!part.trim() || part.trim() === 'none' || /\binset\b/.test(part)) continue;
        const nums = (part.match(/-?[\d.]+(?=px)/g) || []).map(parseFloat);
        if (nums.length < 2) continue;
        const [x, y, blur = 0, spread = 0] = nums;
        const grow = Math.abs(blur) + (spreadToo ? spread : 0);
        out = out || [];
        out.push({ x, y, grow });
      }
    };
    take(cs.boxShadow, true);
    take(cs.textShadow, false);
    const f = cs.filter || '';
    const re = /drop-shadow\(((?:[^()]|\([^()]*\))*)\)/g;
    for (let m; (m = re.exec(f));) take(m[1], false);
    return out;
  }
  function coveredByShadow(doc, el, rc) {
    const all = doc.querySelectorAll('*');
    const n = Math.min(all.length, 4000);
    for (let i = 0; i < n; i++) {
      const e = all[i];
      if (e === el || contains(e, el) || contains(el, e)) continue;
      const cs = csOf(e);
      if (!cs || invisible(e)) continue;
      const shadows = shadowReach(cs);
      if (!shadows) continue;
      const br = e.getBoundingClientRect();
      for (const s of shadows) {
        // The shadow is the element's box moved by the offset and grown by blur/spread.
        const sr = { l: br.left + s.x - s.grow, t: br.top + s.y - s.grow, r: br.right + s.x + s.grow, b: br.bottom + s.y + s.grow };
        if (meets(sr, rc) && sr.r > rc.l && sr.l < rc.r && sr.b > rc.t && sr.t < rc.b) return true;
      }
    }
    return false;
  }
  // Fully transparent or hidden elements do not cover what is under them.
  function invisible(e) {
    for (let n = e; n; n = flatParent(n)) {
      const cs = csOf(n);
      if (!cs) return false;
      if (parseFloat(cs.opacity) === 0) return true;
      if (n === e && cs.visibility === 'hidden') return true;
    }
    return false;
  }
  function sampleVisible(doc, el, rc) {
    if (coveredByShadow(doc, el, rc)) return false;
    if (!doc.elementsFromPoint) return false;
    const w = rc.r - rc.l, h = rc.b - rc.t;
    const xs = w <= 2 ? [rc.l + w / 2] : [rc.l + 1, rc.l + w / 2, rc.r - 1];
    const ys = h <= 2 ? [rc.t + h / 2] : [rc.t + 1, rc.t + h / 2, rc.b - 1];
    const vp = viewportRect(doc);
    let tested = 0;
    for (const x of xs) for (const y of ys) {
      if (x < vp.l || x >= vp.r || y < vp.t || y >= vp.b) continue;
      tested++;
      const list = doc.elementsFromPoint(x, y);
      let seen = false;
      for (const hit of list) {
        if (contains(el, hit)) { seen = true; break; }
        if (!contains(hit, el) && !invisible(hit)) return false; // something unrelated paints above
      }
      if (!seen) return false;
    }
    return tested > 0;
  }
  function visibleNow(target, ir) {
    if (!ir || ir.r - ir.l < 0) return false;
    let el = target, rc = ir;
    for (let hops = 0; hops < 32; hops++) {
      if (hasEffects(el)) return false;
      const doc = docOf(el);
      if (!sampleVisible(doc, el, rc)) return false;
      const fe = frameElementOf(doc);
      if (!fe) {
        try { return doc.defaultView === doc.defaultView.top; } catch (e) { return false; }
      }
      const fr = fe.getBoundingClientRect();
      const fcs = csOf(fe);
      const px = (v) => parseFloat(v) || 0;
      const dx = fr.left + fe.clientLeft + (fcs ? px(fcs.paddingLeft) : 0), dy = fr.top + fe.clientTop + (fcs ? px(fcs.paddingTop) : 0);
      rc = mk(dx + rc.l, dy + rc.t, dx + rc.r, dy + rc.b);
      el = fe;
    }
    return false;
  }

  // Edges of the intersection that are the target's own keep their unsnapped value.
  const rawEdges = (ir, tr, raw) => ({ l: ir.l === tr.l ? raw.l : ir.l, t: ir.t === tr.t ? raw.t : ir.t, r: ir.r === tr.r ? raw.r : ir.r, b: ir.b === tr.b ? raw.b : ir.b });

  // Nothing may be found now (see the rendering hook).
  let verifying = false;

  function checkIntersections(time) {
    const fire = [];
    // (Shared by the targets of this pass; `io`, whose root was measured,
    // as long as no script ran.)
    const inset = { text: null, sides: null, io: null, top: false };
    N.observedGeometry();
    let wait = false, poll = false;
    // A frame's position in its ancestors, and what its ancestors scroll or
    // clip, change without this realm's document changing: look again every
    // frame while an observer depends on them.
    let inFrame = false;
    try { inFrame = g.parent !== g; } catch (e) { inFrame = true; }
    inset.top = !inFrame;
    for (const io of Array.from(ios)) {
      const st = io[S];
      if (inFrame && st.root === null) poll = true;
      if (st.delay > 0 && time - st.lastRun < st.delay) {
        // Throttled: look again once the delay has passed.
        wait = true;
        if (st.records.length) fire.push(io);
        continue;
      }
      st.lastRun = time;
      // Animated effects change visibility without a DOM change.
      if (st.trackVisibility) wait = true;
      for (const [target, prev] of st.targets) {
        if (!target.isConnected && prev.index === -1) continue;
        if (target.ownerDocument !== g.document) poll = true;
        const res = compute(io, target, inset, prev);
        if (N.verifyObservers) {
          const text = (r) => JSON.stringify([r.tr, r.trRaw, r.ir || 0, r.rb, r.intersecting, r.rendered]);
          const found = res === SAME ? prev.text : text(res), own = text(compute(io, target, inset, null));
          if (found !== own) N.missedObservation(`native geometry ${found}, not ${own}`, target);
          prev.text = found;
        }
        if (res === SAME) continue;
        const tr = res.tr;
        const ir = res.intersecting ? res.ir : emptyRect();
        const area = (tr.r - tr.l) * (tr.b - tr.t);
        const iarea = res.intersecting ? (ir.r - ir.l) * (ir.b - ir.t) : 0;
        const ratio = res.intersecting ? (area > 0 ? Math.min(1, iarea / area) : 1) : 0;
        let index = 0;
        if (res.intersecting) {
          index = st.thresholds.findIndex((t) => t > ratio);
          if (index < 0) index = st.thresholds.length;
          // A zero threshold means "any intersection", even edge-adjacent.
          if (ratio === 0 && st.thresholds[0] === 0) index = Math.max(index, 1);
        }
        const isIntersecting = res.intersecting && index > 0;
        const visible = st.trackVisibility && isIntersecting ? visibleNow(target, ir) : false;
        if (index !== prev.index || isIntersecting !== prev.intersecting || visible !== prev.visible) {
          if (verifying) N.missedObservation('intersection', target);
          prev.index = index;
          prev.intersecting = isIntersecting;
          prev.visible = visible;
          st.records.push(new IntersectionObserverEntry({
            time,
            rootBounds: res.rb ? toDOM(res.rb) : null,
            boundingClientRect: toDOM(res.trRaw || tr),
            intersectionRect: toDOM(res.intersecting ? rawEdges(ir, tr, res.trRaw) : ir),
            isIntersecting,
            isVisible: visible,
            intersectionRatio: ratio,
            target,
          }));
          // (Making the entry can run script.)
          N.observedGeometry();
          inset.io = null;
        }
      }
      if (st.records.length) fire.push(io);
    }
    if (wait || poll) N.requestRenderUpdate();
    for (const io of fire) {
      const records = io.takeRecords();
      if (!records.length) continue;
      try { io[S].callback.call(io, records, io); } catch (e) { reportError(e, io[S].callback); }
    }
  }

  // ---------------------------------------------------------- ResizeObserver

  class ResizeObserverSize {
    constructor() { ILLEGAL(); }
    get inlineSize() { return this[S].inline; }
    get blockSize() { return this[S].block; }
  }
  tag(ResizeObserverSize, 'ResizeObserverSize');
  const roSize = (inline, block) => { const s = Object.create(ResizeObserverSize.prototype); hidden(s, S, { inline, block }); return s; };

  class ResizeObserverEntry {
    constructor() { ILLEGAL(); }
    get target() { return this[S].target; }
    get contentRect() { return this[S].contentRect; }
    get borderBoxSize() { return this[S].border; }
    get contentBoxSize() { return this[S].content; }
    get devicePixelContentBoxSize() { return this[S].device; }
  }
  tag(ResizeObserverEntry, 'ResizeObserverEntry');

  class ResizeObserver {
    constructor(callback) {
      if (typeof callback !== 'function') throw new TypeError("Failed to construct 'ResizeObserver': parameter 1 is not of type 'Function'.");
      hidden(this, S, { callback, targets: new Map() });
    }
    observe(target, options = {}) {
      if (!isElement(target)) throw new TypeError("Failed to execute 'observe' on 'ResizeObserver': parameter 1 is not of type 'Element'.");
      const box = (options && options.box) || 'content-box';
      if (!['content-box', 'border-box', 'device-pixel-content-box'].includes(box)) throw new TypeError(`Failed to execute 'observe' on 'ResizeObserver': The provided value '${box}' is not a valid enum value of type ResizeObserverBoxOptions.`);
      this[S].targets.set(target, { box, inline: null, block: null });
      ros.add(this);
      updateActive();
      N.requestRenderUpdate();
    }
    unobserve(target) {
      if (!isElement(target)) throw new TypeError("Failed to execute 'unobserve' on 'ResizeObserver': parameter 1 is not of type 'Element'.");
      this[S].targets.delete(target);
      if (!this[S].targets.size) ros.delete(this);
      updateActive();
    }
    disconnect() { this[S].targets.clear(); ros.delete(this); updateActive(); }
  }
  tag(ResizeObserver, 'ResizeObserver');

  // Slot order shared with N.resizeBox. The two sizes and the content
  // offset are in physical CSS axes, before transforms.
  const BW = 0, BH = 1, CW = 2, CH = 3, PL = 4, PT = 5, VERTICAL = 6;
  const NOBOX = [0, 0, 0, 0, 0, 0, 0];
  const replacedInline = /^(img|video|canvas|iframe|embed|object|input|select|textarea|button|svg|audio|meter|progress)$/i;
  const resizePx = (el, name) => parseFloat(N.computedValue(el, name)) || 0;

  function boxesOf(el, scratch) {
    if (!el.isConnected) return NOBOX;
    if (N.resizeBox(el, scratch)) return scratch;
    // Special cases use the full CSSOM value resolver, without exposing
    // a live CSSStyleDeclaration to script for each observation.
    const display = N.computedValue(el, 'display');
    if (display === 'none') return NOBOX;
    if (el.namespaceURI === 'http://www.w3.org/2000/svg' && el.localName !== 'svg') {
      if (typeof el.getBBox !== 'function') return NOBOX;
      const bb = el.getBBox();
      return [bb.width, bb.height, bb.width, bb.height, 0, 0, 0];
    }
    if (display === 'contents' || (display === 'inline' && !replacedInline.test(el.localName))) return NOBOX;
    let sz = N.layoutSize(el);
    if (!sz) {
      // Inline-level boxes (an <img>) have no block box: their painted size.
      if (el.getClientRects().length === 0) return NOBOX;
      const r = el.getBoundingClientRect();
      sz = [r.width, r.height];
    }
    const pl = resizePx(el, 'padding-left'), pt = resizePx(el, 'padding-top');
    const pr = resizePx(el, 'padding-right'), pb = resizePx(el, 'padding-bottom');
    const cw = Math.max(0, sz[0] - pl - pr - resizePx(el, 'border-left-width') - resizePx(el, 'border-right-width'));
    const ch = Math.max(0, sz[1] - pt - pb - resizePx(el, 'border-top-width') - resizePx(el, 'border-bottom-width'));
    return [sz[0], sz[1], cw, ch, pl, pt, /^(vertical|sideways)/.test(N.computedValue(el, 'writing-mode'))];
  }

  // Depth of a node in the flat tree (shadow roots count through their
  // host), for the ResizeObserver delivery loop.
  function depthOf(el) {
    let d = 0;
    for (let n = el; n; ) {
      const p = n.parentNode;
      n = p && p.nodeType === 11 && p.host ? p.host : p;
      d++;
    }
    return d;
  }

  function resizeEntry(target, b, dpr) {
    const e = Object.create(ResizeObserverEntry.prototype);
    const logical = (w, h) => (b[VERTICAL] ? roSize(h, w) : roSize(w, h));
    hidden(e, S, {
      target,
      contentRect: rect(b[PL], b[PT], b[CW], b[CH]),
      border: Object.freeze([logical(b[BW], b[BH])]),
      content: Object.freeze([logical(b[CW], b[CH])]),
      device: Object.freeze([logical(Math.round(b[CW] * dpr), Math.round(b[CH] * dpr))]),
    });
    return e;
  }

  // Gather and broadcast the observations deeper than `shallowest` (-1:
  // all of them; Resize Observer §3.4.3-3.4.5). Returns the shallowest depth
  // delivered (Infinity when nothing was) and whether a change at or above
  // `shallowest` was left for the next rendering update.
  function checkResizes(shallowest) {
    let delivered = Infinity, skipped = false;
    // Keep scratch local to this round for reentrancy. Only the immutable
    // snapshots in resizeEntry escape to callbacks.
    const scratch = new Float64Array(7);
    let entries;
    // forEach visits the live map without allocating [target, rec] pairs.
    function gather(rec, target) {
      // A failure measuring one element must not stop other notifications.
      let b;
      try { b = boxesOf(target, scratch); } catch (e) { b = NOBOX; }
      const dpr = g.devicePixelRatio || 1;
      const border = rec.box === 'border-box', device = rec.box === 'device-pixel-content-box';
      const w = border ? b[BW] : device ? Math.round(b[CW] * dpr) : b[CW];
      const h = border ? b[BH] : device ? Math.round(b[CH] * dpr) : b[CH];
      // Compare logical sizes. A writing mode change that only swaps
      // axes is no resize. Even a 0x0 target is delivered once.
      const inline = b[VERTICAL] ? h : w, block = b[VERTICAL] ? w : h;
      if (rec.inline === inline && rec.block === block) return;
      // Nothing is observed in skipped contents, and what was last
      // reported is kept, until they are rendered again. (Only a change
      // pays for the walk.)
      if (N.inSkippedContents(target)) return;
      const depth = depthOf(target);
      if (depth <= shallowest) { skipped = true; return; }
      if (verifying) N.missedObservation('resize', target);
      rec.inline = inline;
      rec.block = block;
      if (!entries) entries = [];
      entries.push(resizeEntry(target, b, dpr));
      delivered = Math.min(delivered, depth);
    }
    for (const ro of Array.from(ros)) {
      const st = ro[S];
      entries = null;
      st.targets.forEach(gather);
      if (entries) {
        try { st.callback.call(ro, entries, ro); } catch (e) { reportError(e, st.callback); }
      }
    }
    return { delivered, skipped };
  }

  // Deliver resize observations until sizes settle, in the same rendering
  // update as in browsers: a callback that changes layout (a component
  // adapting to its width) is seen again before the frame is painted,
  // instead of one frame later. Each round only reports targets deeper
  // than the shallowest one of the previous round, so it terminates.
  function deliverResizes() {
    let r = checkResizes(-1);
    let rounds = 1;
    while (r.delivered !== Infinity && rounds < 16) {
      r = checkResizes(r.delivered);
      rounds++;
    }
    if (r.skipped) {
      try {
        const ev = new g.ErrorEvent('error', { message: 'ResizeObserver loop completed with undelivered notifications.', cancelable: true });
        g.dispatchEvent(ev);
      } catch (e) {}
      // The skipped changes are reported by the next rendering update.
      N.requestRenderUpdate();
    }
  }

  // Report an exception thrown by an observer callback in the global object
  // of the callback's own realm (it may come from another frame).
  const reportError = N.reportCallbackError;

  // The host calls this during "update the rendering".
  // `unmoved`: only in verification builds and runs, instead of leaving this
  // step out because nothing observers can see has changed.
  N.setRenderHook(function (targetsChanged, unmoved) {
    if (targetsChanged) recordTargets();
    const t = now();
    verifying = unmoved === true;
    try {
      if (ros.size) deliverResizes();
      if (ios.size) checkIntersections(t);
    } finally { verifying = false; }
  });

  define('IntersectionObserver', IntersectionObserver);
  define('IntersectionObserverEntry', IntersectionObserverEntry);
  define('ResizeObserver', ResizeObserver);
  define('ResizeObserverEntry', ResizeObserverEntry);
  define('ResizeObserverSize', ResizeObserverSize);
})();
