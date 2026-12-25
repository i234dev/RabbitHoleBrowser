// Web Animations: AnimationTimeline / DocumentTimeline, AnimationEffect /
// KeyframeEffect (keyframe processing, timing model), Animation (the
// play / pause / finish / cancel / reverse / playback-rate procedures,
// ready and finished promises, finish / cancel / remove events, replaced
// animations, commitStyles), AnimationPlaybackEvent, Element.animate and
// getAnimations, and CSSAnimation / CSSTransition objects for the
// engine's CSS animations and transitions.
//
// Effects render: every effect in effect is handed to the engine
// (__rhNative.animFrames / animProgress) with its eased iteration progress;
// the engine interpolates the keyframes over the element's style. The
// document timeline advances at animation frames, where the host calls
// the hook below to update animations (phase 0) and send their events
// (phase 1).
(function () {
  'use strict';
  // The engine's own timers, bound now: internal tasks (port messages,
  // idle callbacks, observer deliveries, ...) must not go through a page's
  // replacement of these globals, which may wrap, delay or drop them.
  const { setTimeout, clearTimeout, setInterval, clearInterval, requestAnimationFrame, cancelAnimationFrame, queueMicrotask } = globalThis;
  const g = globalThis;
  const N = g.__rhNative;
  const define = (name, value) => Object.defineProperty(g, name, { value, writable: true, configurable: true });
  const hidden = (o, k, v) => Object.defineProperty(o, k, { value: v, writable: true, configurable: true });
  const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const S = Symbol('anim');
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const domError = (msg, name) => new g.DOMException(msg, name);
  const abortError = () => domError('The user aborted a request.', 'AbortError');
  const handled = (p) => { p.catch(() => {}); return p; };

  // ------------------------------------------------------------ easing
  // Parsed timing functions: { css: canonical text, fn: (x, before) => y }.
  function cssUnescape(s) {
    s = s.replace(/\/\*[\s\S]*?\*\//g, ' ');
    return s.replace(/\\([0-9a-fA-F]{1,6})\s?|\\([^\n0-9a-fA-F])/g, (m, hex, ch) => (hex ? String.fromCodePoint(parseInt(hex, 16)) : ch));
  }
  function bezier(x1, y1, x2, y2) {
    const cx = 3 * x1, bx = 3 * (x2 - x1) - cx, ax = 1 - cx - bx;
    const cy = 3 * y1, by = 3 * (y2 - y1) - cy, ay = 1 - cy - by;
    const sx = (t) => ((ax * t + bx) * t + cx) * t;
    const sy = (t) => ((ay * t + by) * t + cy) * t;
    const dx = (t) => (3 * ax * t + 2 * bx) * t + cx;
    const solve = (x) => {
      let t = x;
      for (let i = 0; i < 8; i++) {
        const e = sx(t) - x;
        if (Math.abs(e) < 1e-7) return t;
        const d = dx(t);
        if (Math.abs(d) < 1e-6) break;
        t -= e / d;
      }
      let lo = 0, hi = 1;
      t = x;
      for (let i = 0; i < 60; i++) {
        const v = sx(t);
        if (Math.abs(v - x) < 1e-7) return t;
        if (x > v) lo = t; else hi = t;
        t = (hi - lo) / 2 + lo;
      }
      return t;
    };
    return (x) => {
      if (x < 0) {
        // Tangent at the start.
        const grad = x1 > 0 ? y1 / x1 : (y1 === 0 && x2 > 0 ? y2 / x2 : 0);
        return grad * x;
      }
      if (x > 1) {
        const grad = x2 < 1 ? (y2 - 1) / (x2 - 1) : (y2 === 1 && x1 < 1 ? (y1 - 1) / (x1 - 1) : 0);
        return 1 + grad * (x - 1);
      }
      if (x === 0 || x === 1) return x;
      return sy(solve(x));
    };
  }
  function steps(n, pos) {
    const jumps = pos === 'jump-none' ? n - 1 : pos === 'jump-both' ? n + 1 : n;
    const start = pos === 'start' || pos === 'jump-start' || pos === 'jump-both';
    return (x, before) => {
      let step = Math.floor(x * n);
      if (start) step += 1;
      if (before && (x * n) % 1 === 0) step -= 1;
      if (x >= 0 && step < 0) step = 0;
      if (x <= 1 && step > jumps) step = jumps;
      return step / jumps;
    };
  }
  const fmt = (n) => String(Math.round(n * 1e6) / 1e6);
  const KEYWORDS = {
    ease: [0.25, 0.1, 0.25, 1], 'ease-in': [0.42, 0, 1, 1], 'ease-out': [0, 0, 0.58, 1], 'ease-in-out': [0.42, 0, 0.58, 1],
  };
  const NUM = /^[-+]?(\d+\.?\d*|\.\d+)(e[-+]?\d+)?$/;
  const LINEAR_EASING = { css: 'linear', fn: (x) => x };
  const easingCache = new Map();
  function parseEasing(text) {
    const key = String(text);
    let e = easingCache.get(key);
    if (e) return e;
    const s = cssUnescape(key).trim().toLowerCase().replace(/\s+/g, ' ');
    e = null;
    if (s === 'linear') e = LINEAR_EASING;
    else if (KEYWORDS[s]) e = { css: s, fn: bezier(...KEYWORDS[s]) };
    else if (s === 'step-start') e = { css: 'steps(1, start)', fn: steps(1, 'start') };
    else if (s === 'step-end') e = { css: 'steps(1)', fn: steps(1, 'end') };
    else {
      const m = /^([a-z-]+)\((.*)\)$/.exec(s);
      if (m) {
        const args = m[2].split(',').map((a) => a.trim());
        if (m[1] === 'cubic-bezier' && args.length === 4 && args.every((a) => NUM.test(a))) {
          const v = args.map(Number);
          if (v[0] >= 0 && v[0] <= 1 && v[2] >= 0 && v[2] <= 1) e = { css: `cubic-bezier(${v.map(fmt).join(', ')})`, fn: bezier(...v) };
        } else if (m[1] === 'steps' && (args.length === 1 || args.length === 2) && /^[+]?\d+$/.test(args[0])) {
          const n = Number(args[0]);
          const pos = args[1] === undefined ? 'end' : args[1];
          const ok = ['start', 'end', 'jump-start', 'jump-end', 'jump-none', 'jump-both'].includes(pos);
          if (ok && n >= (pos === 'jump-none' ? 2 : 1)) {
            const css = pos === 'end' || pos === 'jump-end' ? `steps(${n})` : `steps(${n}, ${pos})`;
            e = { css, fn: steps(n, pos) };
          }
        } else if (m[1] === 'linear' && args.length >= 1 && args[0] !== '') {
          e = parseLinear(args);
        }
      }
    }
    if (!e) throw new TypeError(`'${key}' is not a valid value for easing`);
    if (easingCache.size > 256) easingCache.clear();
    easingCache.set(key, e);
    return e;
  }
  // linear(<number> [<percentage>{1,2}]?, ...)
  function parseLinear(args) {
    const pts = [];
    for (const a of args) {
      const parts = a.split(' ').filter(Boolean);
      if (parts.length < 1 || parts.length > 3 || !NUM.test(parts[0])) return null;
      const out = Number(parts[0]);
      const pcts = parts.slice(1).map((p) => (/^[-+]?(\d+\.?\d*|\.\d+)%$/.test(p) ? Number(p.slice(0, -1)) / 100 : NaN));
      if (pcts.some(Number.isNaN)) return null;
      if (pcts.length === 0) pts.push({ out, in: null });
      for (const p of pcts) pts.push({ out, in: p });
    }
    if (pts.length < 2) return null;
    if (pts[0].in === null) pts[0].in = 0;
    if (pts[pts.length - 1].in === null) pts[pts.length - 1].in = 1;
    let max = -Infinity;
    for (const p of pts) if (p.in !== null) { p.in = Math.max(p.in, max); max = p.in; }
    for (let i = 0; i < pts.length; i++) {
      if (pts[i].in !== null) continue;
      let j = i; while (pts[j].in === null) j++;
      const a = pts[i - 1].in, b = pts[j].in;
      for (let k = i; k < j; k++) pts[k].in = a + ((b - a) * (k - i + 1)) / (j - i + 1);
      i = j;
    }
    const css = `linear(${pts.map((p) => `${fmt(p.out)} ${fmt(p.in * 100)}%`).join(', ')})`;
    const fn = (x) => {
      let i = 0;
      if (x >= pts[pts.length - 1].in) i = pts.length - 2;
      else while (i < pts.length - 2 && x >= pts[i + 1].in) i++;
      while (i > 0 && pts[i].in === pts[i + 1].in) i--;
      const p = pts[i], q = pts[i + 1];
      if (q.in === p.in) return q.out;
      return p.out + ((q.out - p.out) * (x - p.in)) / (q.in - p.in);
    };
    return { css, fn };
  }

  // ------------------------------------------------------- properties
  // Animatable CSS properties (CSS names).
  const ANIMATABLE = new Set((
    'accent-color align-content align-items align-self all aspect-ratio backdrop-filter background background-attachment background-blend-mode ' +
    'background-clip background-color background-image background-origin background-position background-position-x background-position-y ' +
    'background-repeat background-size block-size border border-block border-block-color border-block-end border-block-end-color ' +
    'border-block-end-style border-block-end-width border-block-start border-block-start-color border-block-start-style border-block-start-width ' +
    'border-block-style border-block-width border-bottom border-bottom-color border-bottom-left-radius border-bottom-right-radius ' +
    'border-bottom-style border-bottom-width border-collapse border-color border-end-end-radius border-end-start-radius border-image ' +
    'border-image-outset border-image-repeat border-image-slice border-image-source border-image-width border-inline border-inline-color ' +
    'border-inline-end border-inline-end-color border-inline-end-style border-inline-end-width border-inline-start border-inline-start-color ' +
    'border-inline-start-style border-inline-start-width border-inline-style border-inline-width border-left border-left-color ' +
    'border-left-style border-left-width border-radius border-right border-right-color border-right-style border-right-width border-spacing ' +
    'border-start-end-radius border-start-start-radius border-style border-top border-top-color border-top-left-radius border-top-right-radius ' +
    'border-top-style border-top-width border-width bottom box-decoration-break box-shadow box-sizing break-after break-before break-inside ' +
    'caption-side caret-color clear clip clip-path clip-rule color color-interpolation color-interpolation-filters color-scheme column-count ' +
    'column-fill column-gap column-rule column-rule-color column-rule-style column-rule-width column-span column-width columns content ' +
    'column-rule-break column-rule-visibility-items column-rule-inset column-rule-inset-cap column-rule-inset-junction column-rule-inset-start ' +
    'column-rule-inset-end column-rule-inset-cap-start column-rule-inset-cap-end column-rule-inset-junction-start column-rule-inset-junction-end ' +
    'row-rule row-rule-width row-rule-style row-rule-color row-rule-break row-rule-visibility-items row-rule-inset row-rule-inset-cap ' +
    'row-rule-inset-junction row-rule-inset-start row-rule-inset-end row-rule-inset-cap-start row-rule-inset-cap-end ' +
    'row-rule-inset-junction-start row-rule-inset-junction-end rule rule-width rule-style rule-color rule-break rule-visibility-items ' +
    'rule-inset rule-inset-cap rule-inset-junction rule-inset-start rule-inset-end rule-overlap ' +
    'corner-shape corner-top-left-shape corner-top-right-shape corner-bottom-left-shape corner-bottom-right-shape ' +
    'corner-top-shape corner-bottom-shape corner-left-shape corner-right-shape ' +
    'hyphenate-limit-chars hyphenate-limit-lines ' +
    'counter-increment counter-reset counter-set cursor cx cy d display dominant-baseline empty-cells fill fill-color fill-opacity fill-rule filter flex ' +
    'flex-basis flex-direction flex-flow flex-grow flex-shrink flex-wrap float flood-color flood-opacity font font-family font-feature-settings ' +
    'font-kerning font-language-override font-optical-sizing font-palette font-size font-size-adjust font-stretch font-style font-synthesis ' +
    'font-variant font-variant-caps font-variant-east-asian font-variant-ligatures font-variant-numeric font-variant-position ' +
    'font-variation-settings font-weight gap grid grid-area grid-auto-columns grid-auto-flow grid-auto-rows grid-column grid-column-end ' +
    'grid-column-gap grid-column-start grid-gap grid-row grid-row-end grid-row-gap grid-row-start grid-template grid-template-areas ' +
    'grid-template-columns grid-template-rows height hyphens image-orientation image-rendering inline-size inset inset-block inset-block-end ' +
    'inset-block-start inset-inline inset-inline-end inset-inline-start isolation justify-content justify-items justify-self left ' +
    'letter-spacing lighting-color line-break line-height list-style list-style-image list-style-position list-style-type margin margin-block ' +
    'margin-block-end margin-block-start margin-bottom margin-inline margin-inline-end margin-inline-start margin-left margin-right margin-top ' +
    'marker marker-end marker-mid marker-start mask mask-border mask-border-mode mask-border-outset mask-border-repeat mask-border-slice mask-border-source mask-border-width mask-clip mask-composite mask-image mask-mode mask-origin mask-position ' +
    'mask-repeat mask-size mask-type max-block-size max-height max-inline-size max-width min-block-size min-height min-inline-size min-width ' +
    'mix-blend-mode object-fit object-position offset offset-anchor offset-distance offset-path offset-position offset-rotate opacity order ' +
    'outline outline-color outline-offset outline-style outline-width overflow overflow-anchor overflow-clip-margin overflow-wrap overflow-x ' +
    'overflow-y overscroll-behavior overscroll-behavior-x overscroll-behavior-y padding padding-block padding-block-end padding-block-start ' +
    'padding-bottom padding-inline padding-inline-end padding-inline-start padding-left padding-right padding-top page-break-after ' +
    'page-break-before page-break-inside paint-order path-length perspective perspective-origin place-content place-items place-self pointer-events ' +
    'position quotes r resize right rotate row-gap rx ry scale scroll-behavior scroll-margin scroll-padding scroll-snap-align scroll-snap-stop scroll-initial-target ' +
    'scroll-snap-type scrollbar-color scrollbar-gutter scrollbar-width shape-image-threshold shape-margin shape-outside shape-rendering ' +
    'stop-color stop-opacity stroke stroke-dasharray stroke-dashoffset stroke-linecap stroke-linejoin stroke-miterlimit stroke-opacity ' +
    'stroke-width tab-size table-layout text-align text-align-last text-anchor text-decoration text-decoration-color text-decoration-line ' +
    'text-decoration-inset text-decoration-skip-ink text-decoration-style text-decoration-thickness text-emphasis text-emphasis-color text-emphasis-position ' +
    'text-emphasis-style text-indent text-justify text-overflow text-rendering text-shadow text-transform text-underline-offset ' +
    'text-underline-position text-wrap top touch-action transform transform-box transform-origin transform-style translate user-select ' +
    'vector-effect vertical-align visibility white-space widows orphans width word-break word-spacing word-wrap x y z-index zoom ' +
    'alignment-baseline anchor-name anchor-scope appearance backface-visibility baseline-shift baseline-source block-step-align block-step-insert block-step-round ' +
    'block-step-size buffered-rendering color-adjust column-height column-wrap field-sizing font-variant-alternates font-variant-emoji ' +
    'font-width hanging-punctuation ime-mode initial-letter mask-position-x mask-position-y math-depth math-shift math-style path-length ' +
    'position-anchor position-try-fallbacks position-try-order position-visibility ruby-align ruby-position stroke-color text-autospace ' +
    'text-box text-box-edge text-box-trim text-decoration-skip text-group-align text-spacing-trim view-transition-class view-transition-name view-transition-group ' +
    'white-space-collapse position-area position-try inset-area overlay content-visibility contain-intrinsic-size contain-intrinsic-width contain-intrinsic-height contain-intrinsic-inline-size contain-intrinsic-block-size scroll-timeline view-timeline timeline-scope ' +
    'fit-tolerance flow-tolerance grid-lanes grid-lanes-direction grid-lanes-pack hyphenate-character text-wrap-style ' +
    'font-synthesis-weight font-synthesis-style font-synthesis-small-caps font-synthesis-position ' +
    'border-shape dynamic-range-limit interactivity print-color-adjust scroll-axis-lock scroll-marker-group scroll-target-group forced-color-adjust text-size-adjust'
  ).split(' '));
  // IDL attribute name -> CSS property name, or null when not animatable.
  function cssName(idl) {
    if (typeof idl !== 'string') return null;
    if (idl.startsWith('--')) return idl;
    if (idl === 'cssFloat') return 'float';
    if (idl === 'cssOffset') return 'offset';
    if (idl === 'float' || idl === 'offset' || idl.includes('-') || /[A-Z]/.test(idl[0])) return null;
    const css = idl.replace(/[A-Z]/g, (c) => '-' + c.toLowerCase());
    return ANIMATABLE.has(css) ? css : null;
  }
  function idlName(css) {
    if (css.startsWith('--')) return css;
    if (css === 'float') return 'cssFloat';
    if (css === 'offset') return 'cssOffset';
    return css.replace(/-([a-z])/g, (m, c) => c.toUpperCase());
  }

  // ----------------------------------------------------------- timing
  const FILLS = ['none', 'forwards', 'backwards', 'both', 'auto'];
  const DIRECTIONS = ['normal', 'reverse', 'alternate', 'alternate-reverse'];
  const COMPOSITES = ['replace', 'add', 'accumulate'];
  const TIMING_DEFAULTS = { delay: 0, direction: 'normal', duration: 'auto', easing: LINEAR_EASING, endDelay: 0, fill: 'auto', iterationStart: 0, iterations: 1 };
  const finiteDouble = (v, what) => {
    const n = Number(v);
    if (!Number.isFinite(n)) throw new TypeError(`Failed to read the '${what}' property: The provided double value is non-finite.`);
    return n;
  };
  // Validate and apply the members of an (Optional)EffectTiming dictionary.
  function applyTiming(t, input) {
    const out = Object.assign({}, t);
    if (input === undefined || input === null) return out;
    if (typeof input !== 'object' && typeof input !== 'function') throw new TypeError('EffectTiming must be an object');
    // Dictionary members in lexicographic order.
    let v = input.delay;
    if (v !== undefined) out.delay = finiteDouble(v, 'delay');
    v = input.direction;
    if (v !== undefined) { v = String(v); if (!DIRECTIONS.includes(v)) throw new TypeError(`The provided value '${v}' is not a valid enum value of type PlaybackDirection.`); out.direction = v; }
    v = input.duration;
    if (v !== undefined) {
      if (typeof v === 'string') {
        if (v !== 'auto') throw new TypeError(`Failed to read the 'duration' property: '${v}' is not a valid duration.`);
      } else {
        v = Number(v);
        if (Number.isNaN(v) || v < 0) throw new TypeError("Failed to read the 'duration' property: duration must be non-negative or auto.");
      }
      out.duration = v;
    }
    v = input.easing;
    // Sample the parsed function at its original precision. The canonical
    // CSS text is for the timing dictionary exposed to script.
    if (v !== undefined) out.easing = parseEasing(String(v));
    v = input.endDelay;
    if (v !== undefined) out.endDelay = finiteDouble(v, 'endDelay');
    v = input.fill;
    if (v !== undefined) { v = String(v); if (!FILLS.includes(v)) throw new TypeError(`The provided value '${v}' is not a valid enum value of type FillMode.`); out.fill = v; }
    v = input.iterationStart;
    if (v !== undefined) { v = finiteDouble(v, 'iterationStart'); if (v < 0) throw new TypeError("Failed to read the 'iterationStart' property: iterationStart must be non-negative."); out.iterationStart = v; }
    v = input.iterations;
    if (v !== undefined) { v = Number(v); if (Number.isNaN(v) || v < 0) throw new TypeError("Failed to read the 'iterations' property: iterationCount must be non-negative."); out.iterations = v; }
    return out;
  }
  function timingFromOptions(options) {
    if (options === undefined || options === null) return Object.assign({}, TIMING_DEFAULTS);
    if (typeof options !== 'object' && typeof options !== 'function') {
      const d = Number(options);
      if (Number.isNaN(d) || d < 0) throw new TypeError("Failed to read the 'duration' property: duration must be non-negative or auto.");
      return Object.assign({}, TIMING_DEFAULTS, { duration: d });
    }
    return applyTiming(TIMING_DEFAULTS, options);
  }
  const iterDuration = (t) => (t.duration === 'auto' ? 0 : t.duration);
  const activeDuration = (t) => { const d = iterDuration(t); return d === 0 || t.iterations === 0 ? 0 : d * t.iterations; };
  const endTimeOf = (t) => Math.max(t.delay + activeDuration(t) + t.endDelay, 0);

  // Effect timing at `local` (ms or null) for an animation playing
  // forwards (`backwards` false) or backwards.
  function computeTiming(t, local, backwards, inclEnd) {
    const dur = iterDuration(t);
    const active = activeDuration(t);
    const end = endTimeOf(t);
    const fill = t.fill === 'auto' ? 'none' : t.fill;
    const r = { phase: 'idle', activeTime: null, progress: null, iteration: null, active, end, dur };
    if (local === null || local === undefined) return r;
    const beforeEnd = Math.max(Math.min(t.delay, end), 0);
    const activeEnd = Math.max(Math.min(t.delay + active, end), 0);
    if (local < beforeEnd || (backwards && local === beforeEnd)) r.phase = 'before';
    else if (local > activeEnd || (!backwards && local === activeEnd && !inclEnd)) r.phase = 'after';
    else r.phase = 'active';
    if (r.phase === 'before') { if (fill === 'backwards' || fill === 'both') r.activeTime = Math.max(local - t.delay, 0); }
    else if (r.phase === 'active') r.activeTime = local - t.delay;
    else if (fill === 'forwards' || fill === 'both') r.activeTime = Math.max(Math.min(local - t.delay, active), 0);
    if (r.activeTime === null) return r;
    let overall = dur === 0 ? (r.phase === 'before' ? 0 : t.iterations) : r.activeTime / dur;
    overall += t.iterationStart;
    let simple = overall === Infinity ? t.iterationStart % 1 : overall % 1;
    if (simple === 0 && (r.phase === 'active' || r.phase === 'after') && r.activeTime === active && t.iterations !== 0 && overall !== 0) simple = 1;
    let iteration;
    if (r.phase === 'after' && t.iterations === Infinity) iteration = Infinity;
    else if (simple === 1) iteration = Math.floor(overall) - 1;
    else iteration = Math.floor(overall);
    let forwards = true;
    if (t.direction === 'reverse') forwards = false;
    else if (t.direction !== 'normal') {
      let d = iteration;
      if (t.direction === 'alternate-reverse') d += 1;
      forwards = d === Infinity ? true : d % 2 === 0;
    }
    const directed = forwards ? simple : 1 - simple;
    const before = (r.phase === 'before' && forwards) || (r.phase === 'after' && !forwards);
    r.progress = t.easing.fn(directed, before);
    r.before = before;
    r.iteration = iteration;
    return r;
  }

  // -------------------------------------------------------- keyframes
  const OFFSET_ERR = () => new TypeError('Offsets must be null or in the range [0,1].');
  const SORT_ERR = () => new TypeError('Offsets must be monotonically non-decreasing.');
  // -> null | number | { range, pct } (a timeline range offset)
  function readOffset(v) {
    if (v === undefined || v === null) return null;
    if (typeof v === 'object' && v instanceof g.CSSNumericValue) {
      const e = evalNumeric(v);
      if (e.scalar !== null) return e.scalar;
      if (e.px === 0) return e.pct / 100;
      throw new TypeError('Non-finite offset');
    }
    if (typeof v === 'object' && ('rangeName' in v || 'offset' in v)) return readTimelineOffset(v);
    if (typeof v === 'string') {
      const t = v.trim();
      if (/^[-+]?(\d+\.?\d*|\.\d+)(e[-+]?\d+)?%$/i.test(t)) return Number(t.slice(0, -1)) / 100;
      if (/^calc\(/i.test(t)) {
        let e = null;
        try { e = evalNumeric(t); } catch (err) { e = null; }
        if (e && e.scalar !== null) return e.scalar;
        if (e && e.px === 0) return e.pct / 100;
        throw new TypeError('Non-finite offset');
      }
      if (/^[a-z]/i.test(t) && !/^(infinity|nan)/i.test(t)) {
        const r = readTimelineOffset(t);
        if (r) return r;
      }
      v = t;
    }
    const n = Number(v);
    if (!Number.isFinite(n)) throw new TypeError('Non-finite offset');
    return n;
  }
  const isTlOffset = (o) => o !== null && typeof o === 'object';
  function readComposite(v) {
    if (v === undefined) return 'auto';
    v = String(v);
    if (v !== 'auto' && !COMPOSITES.includes(v)) throw new TypeError(`The provided value '${v}' is not a valid enum value of type CompositeOperationOrAuto.`);
    return v;
  }
  const isIterable = (v) => v !== null && typeof v === 'object' && typeof v[Symbol.iterator] === 'function';
  // Properties of a keyframe-like object (sorted by IDL name), read once.
  function readProps(obj, allowLists) {
    const names = [];
    for (const k of Object.keys(obj)) { const css = cssName(k); if (css) names.push([k, css]); }
    names.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
    const out = [];
    for (const [k, css] of names) {
      const raw = obj[k];
      let values;
      if (allowLists && isIterable(raw)) values = Array.from(raw, (x) => String(x));
      else values = String(raw);
      out.push([css, values]);
    }
    return out;
  }
  // Keyframe values that do not parse are dropped (for properties the
  // style system knows; custom properties take any value).
  const knownProps = new Map();
  function validValue(css, v) {
    if (css.startsWith('--') || !g.CSS || typeof g.CSS.supports !== 'function') return true;
    let known = knownProps.get(css);
    if (known === undefined) { known = g.CSS.supports(css, 'inherit'); knownProps.set(css, known); }
    return !known || g.CSS.supports(css, v);
  }
  // -> [{ offset, easing, composite, props: Map(css -> value) }]
  function processKeyframes(input) {
    if (input === undefined || input === null) return [];
    if (typeof input !== 'object' && typeof input !== 'function') throw new TypeError("Failed to execute: The provided value is not of type '(sequence<object> or object)'.");
    const method = input[Symbol.iterator];
    if (method !== undefined && method !== null) {
      if (typeof method !== 'function') throw new TypeError('Keyframes argument is not iterable');
      const frames = [];
      for (const kf of input) {
        if (kf !== undefined && kf !== null && typeof kf !== 'object' && typeof kf !== 'function') throw new TypeError('Keyframes must be objects');
        const o = kf || {};
        const composite = readComposite(o.composite);
        const easingIn = o.easing;
        const easing = easingIn === undefined ? 'linear' : String(easingIn);
        const offset = readOffset(o.offset);
        const props = new Map(readProps(o, false).filter(([css, v]) => validValue(css, v)));
        frames.push({ offset, easing, composite, props });
      }
      let last = -Infinity;
      for (const f of frames) {
        if (f.offset === null || isTlOffset(f.offset)) continue;
        if (f.offset < 0 || f.offset > 1) throw OFFSET_ERR();
        if (f.offset < last) throw SORT_ERR();
        last = f.offset;
      }
      for (const f of frames) f.easing = parseEasing(f.easing).css;
      return frames;
    }
    // Property-indexed keyframes.
    const compositeIn = input.composite;
    const easingIn = input.easing;
    const offsetIn = input.offset;
    const props = readProps(input, true);
    const byOffset = [];
    for (const [css, values] of props) {
      const list = Array.isArray(values) ? values : [values];
      list.forEach((v, i) => {
        const off = list.length === 1 ? 1 : i / (list.length - 1);
        let f = byOffset.find((x) => x.computed === off);
        if (!f) { f = { computed: off, offset: null, easing: 'linear', composite: 'auto', props: new Map() }; byOffset.push(f); }
        if (validValue(css, v)) f.props.set(css, v);
      });
    }
    byOffset.sort((a, b) => a.computed - b.computed);
    const offsets = isIterable(offsetIn) ? Array.from(offsetIn, readOffset) : offsetIn === undefined ? [] : [readOffset(offsetIn)];
    offsets.forEach((o, i) => { if (i < byOffset.length) byOffset[i].offset = o; });
    let last = -Infinity;
    for (const o of offsets.slice(0, byOffset.length)) {
      if (o === null || isTlOffset(o)) continue;
      if (o < 0 || o > 1) throw OFFSET_ERR();
      if (o < last) throw SORT_ERR();
      last = o;
    }
    let easings = isIterable(easingIn) ? Array.from(easingIn, String) : easingIn === undefined ? [] : [String(easingIn)];
    easings = easings.map((e) => parseEasing(e).css);
    if (easings.length) byOffset.forEach((f, i) => { f.easing = easings[i % easings.length]; });
    const composites = isIterable(compositeIn) ? Array.from(compositeIn, readComposite) : compositeIn === undefined ? [] : [readComposite(compositeIn)];
    if (composites.length) byOffset.forEach((f, i) => { f.composite = composites[i % composites.length]; });
    return byOffset.map((f) => ({ offset: f.offset, easing: f.easing, composite: f.composite, props: f.props }));
  }
  // Computed offsets of the keyframes; those with a timeline range offset
  // are not part of the even distribution of the others and are resolved
  // against the animation's view timeline and range (null when they cannot
  // be: no such timeline).
  function computedOffsets(frames, resolve) {
    const n = frames.length;
    const out = new Array(n).fill(null);
    const idx = [];
    for (let i = 0; i < n; i++) { if (isTlOffset(frames[i].offset)) out[i] = resolve ? resolve(frames[i].offset) : null; else idx.push(i); }
    const m = idx.length;
    if (m === 0) return out;
    const o = idx.map((i) => frames[i].offset);
    if (o[m - 1] === null) o[m - 1] = 1;
    if (m > 1 && o[0] === null) o[0] = 0;
    for (let i = 1; i < m; i++) {
      if (o[i] !== null) continue;
      let j = i; while (o[j] === null) j++;
      const a0 = o[i - 1], b0 = o[j];
      for (let k = i; k < j; k++) o[k] = a0 + ((b0 - a0) * (k - i + 1)) / (j - i + 1);
      i = j;
    }
    idx.forEach((fi, k) => { out[fi] = o[k]; });
    return out;
  }
  // Resolve a keyframe's timeline offset to an effect offset for `effect`.
  function resolveTlOffset(effect, off) {
    const a = effect[S].animation;
    if (!a) return null;
    const tl = a[S].timeline;
    if (!isProgress(tl) || tl[S].kind !== 'view') return null;
    const G = snapshot(tl);
    if (!G) return null;
    const r = G.ranges[off.range];
    if (!r) return null;
    const pos = r[0] + (off.pct / 100) * (r[1] - r[0]);
    const tp = ((pos - G.start) / (G.end - G.start)) * 100;
    const rs = rangeEdge(a, false), re = rangeEdge(a, true);
    if (!(re > rs)) return null;
    return (tp - rs) / (re - rs);
  }
  const effectOffsets = (e) => computedOffsets(e[S].frames, (off) => resolveTlOffset(e, off));

  // ---------------------------------------------------------- timeline
  // While animation frames run, the timeline only moves at frames: its
  // time is cached until the next one.
  let tlCache = null;
  let tlClearQueued = false;
  const docTime = () => {
    if (tlCache !== null) return tlCache;
    const t = N.animTimeline();
    // Within one task the time does not change (the timeline updates once
    // per frame): hold it until the microtask checkpoint when idle.
    tlCache = t;
    if (!activeFlag && !tlClearQueued) {
      tlClearQueued = true;
      queueMicrotask(() => { tlClearQueued = false; if (!activeFlag) tlCache = null; });
    }
    return t;
  };
  class AnimationTimeline {
    constructor() { ILLEGAL(); }
    get currentTime() {
      const st = this[S];
      if (!st) throw new TypeError('Illegal invocation');
      if (st.progress) return progressCurrentTime(this);
      return docTime() - st.origin;
    }
    get duration() { if (!this[S]) throw new TypeError('Illegal invocation'); return this[S].progress ? pctValue(100) : null; }
    play(effect = null) {
      if (!this[S]) throw new TypeError('Illegal invocation');
      if (effect !== null && !(effect instanceof AnimationEffect)) throw new TypeError("Failed to execute 'play' on 'AnimationTimeline': parameter 1 is not of type 'AnimationEffect'.");
      const a = new Animation(effect, this);
      a.play();
      return a;
    }
  }
  tag(AnimationTimeline, 'AnimationTimeline');
  class DocumentTimeline extends AnimationTimeline {
    constructor(options = undefined) {
      const t = Object.create(new.target ? new.target.prototype : DocumentTimeline.prototype);
      let origin = 0;
      if (options !== undefined && options !== null) origin = finiteDouble(options.originTime === undefined ? 0 : options.originTime, 'originTime');
      hidden(t, S, { origin });
      return t;
    }
  }
  tag(DocumentTimeline, 'DocumentTimeline');
  const docTimeline = Object.create(DocumentTimeline.prototype);
  hidden(docTimeline, S, { origin: 0 });
  const isProgress = (tl) => !!tl && !!tl[S] && tl[S].progress === true;
  // The timeline's time as the timing model sees it: ms for a document
  // timeline, percent (0..100 of the timeline's range) for a progress-based
  // one; null while inactive.
  const timelineTime = (tl) => (!tl ? null : isProgress(tl) ? progressTime(tl) : tl.currentTime);

  // -------------------------------------------- progress-based timelines
  // ScrollTimeline / ViewTimeline (Scroll-driven Animations 1). The
  // geometry is read through the DOM (scroll offsets, client sizes, rects)
  // and cached until the end of the current job, so one frame sees one
  // snapshot. Internal hook for CSS (animation-timeline): see
  // makeTimeline() below.
  const pctValue = (v) => new g.CSSUnitValue(v, 'percent');
  const ABS_UNITS = { px: 1, cm: 96 / 2.54, mm: 96 / 25.4, Q: 96 / 101.6, q: 96 / 101.6, in: 96, pt: 4 / 3, pc: 16 };
  const AXES = ['block', 'inline', 'x', 'y'];
  const VIEW_RANGES = ['cover', 'contain', 'entry', 'exit', 'entry-crossing', 'exit-crossing'];
  const RANGE_NAMES = ['normal', 'scroll'].concat(VIEW_RANGES);
  const typeErr = (m) => new TypeError(m);
  // CSSNumericValue (or its text) -> { pct, px, scalar } (a <length-percentage>
  // without relative units, or a plain number as scalar).
  function evalNumeric(v) {
    if (typeof v === 'string') {
      let n;
      try { n = g.CSSNumericValue.parse(v); } catch (e) { throw typeErr(`'${v}' is not a valid value`); }
      return evalNumeric(n);
    }
    if (v instanceof g.CSSUnitValue) {
      const u = v.unit;
      if (u === 'percent') return { pct: v.value, px: 0, scalar: null, len: false };
      if (u === 'number') return { pct: 0, px: 0, scalar: v.value, len: false };
      if (ABS_UNITS[u]) return { pct: 0, px: v.value * ABS_UNITS[u], scalar: null, len: true };
      throw typeErr(`Unit '${u}' is not allowed`);
    }
    if (v instanceof g.CSSMathSum) {
      const items = Array.from(v.values, evalNumeric);
      if (items.every((e) => e.scalar !== null)) return { pct: 0, px: 0, scalar: items.reduce((t, e) => t + e.scalar, 0), len: false };
      if (items.some((e) => e.scalar !== null)) throw typeErr('Mixed units');
      return { pct: items.reduce((t, e) => t + e.pct, 0), px: items.reduce((t, e) => t + e.px, 0), scalar: null, len: items.some((e) => e.len) };
    }
    if (v instanceof g.CSSMathNegate) { const e = evalNumeric(v.value); return { pct: -e.pct, px: -e.px, scalar: e.scalar === null ? null : -e.scalar, len: e.len }; }
    if (v instanceof g.CSSMathProduct) {
      let r = { pct: 0, px: 0, scalar: 1, len: false };
      for (const x of v.values) {
        const e = evalNumeric(x);
        if (e.scalar !== null && r.scalar !== null) r = { pct: 0, px: 0, scalar: r.scalar * e.scalar, len: false };
        else if (e.scalar !== null) r = { pct: r.pct * e.scalar, px: r.px * e.scalar, scalar: null, len: r.len };
        else if (r.scalar !== null) r = { pct: e.pct * r.scalar, px: e.px * r.scalar, scalar: null, len: e.len };
        else throw typeErr('Product of two dimensions');
      }
      return r;
    }
    throw typeErr('Not a valid numeric value');
  }
  const lengthPercentage = (v) => {
    const e = evalNumeric(v);
    if (e.scalar !== null) { if (e.scalar === 0) return { pct: 0, px: 0, len: false }; throw typeErr('A length or percentage is required'); }
    return { pct: e.pct, px: e.px, len: e.len };
  };
  // A simplified CSSNumericValue for { pct, px }.
  function offsetValue(o) {
    if (o.px === 0) return pctValue(o.pct);
    if (o.pct === 0) return new g.CSSUnitValue(o.px, 'px');
    return new g.CSSMathSum(pctValue(o.pct), new g.CSSUnitValue(o.px, 'px'));
  }
  // Animation range / keyframe offset text: "<range-name>? <offset>?".
  function parseRangeText(text, allowed) {
    const s = String(text).trim();
    const m = /^([a-z][a-z-]*)(?:\s+([\s\S]+))?$/.exec(s);
    if (m && allowed.includes(m[1])) return { name: m[1], offset: m[2] === undefined ? null : lengthPercentage(m[2]) };
    return { name: 'normal', offset: lengthPercentage(s) };
  }
  // value of Animation.rangeStart / rangeEnd -> { name, offset | null } | 'normal'
  function readRange(v) {
    if (typeof v === 'string') {
      if (v.trim() === 'normal') return { name: 'normal', offset: null };
      return parseRangeText(v, RANGE_NAMES);
    }
    if (v instanceof g.CSSNumericValue) return { name: 'normal', offset: lengthPercentage(v) };
    if (v !== null && typeof v === 'object') {
      let name = v.rangeName === undefined ? 'normal' : String(v.rangeName);
      if (!RANGE_NAMES.includes(name)) throw typeErr(`'${name}' is not a valid range name`);
      const offset = v.offset === undefined || v.offset === null ? null : lengthPercentage(v.offset);
      return { name, offset };
    }
    throw typeErr('Invalid animation range');
  }
  function publicRange(r, isEnd) {
    if (r.name === 'normal' && !r.offset) return 'normal';
    return { rangeName: r.name, offset: offsetValue(r.offset || { pct: isEnd ? 100 : 0, px: 0 }) };
  }
  // Keyframe offset text / object -> { range, pct } or null.
  function readTimelineOffset(v) {
    let name, off;
    if (typeof v === 'string') {
      const m = /^([a-z-]+)\s+([\s\S]+)$/.exec(v.trim());
      if (!m || !VIEW_RANGES.includes(m[1])) return undefined;
      name = m[1]; off = lengthPercentage(m[2]);
    } else {
      name = String(v.rangeName);
      if (!VIEW_RANGES.includes(name)) throw typeErr(`'${name}' is not a valid range name`);
      off = v.offset === undefined || v.offset === null ? { pct: 0, px: 0 } : lengthPercentage(v.offset);
    }
    if (off.len) throw typeErr('A timeline offset must be a percentage');
    return { range: name, pct: off.pct };
  }

  const scrollish = (v) => v === 'hidden' || v === 'scroll' || v === 'auto' || v === 'overlay';
  const rendered = (el) => el.isConnected && el.getClientRects().length > 0;
  function writingMode(cs) {
    const wm = cs.writingMode || 'horizontal-tb';
    return { vertical: wm !== 'horizontal-tb', wm, rtl: cs.direction === 'rtl' };
  }
  // Which axes start from the far (right / bottom) side.
  function flips(m) {
    let h, v;
    if (m.wm === 'horizontal-tb') { h = m.rtl; v = false; }
    else if (m.wm === 'vertical-lr') { h = false; v = m.rtl; }
    else if (m.wm === 'sideways-lr') { h = false; v = !m.rtl; }
    else { h = true; v = m.rtl; }
    return { h, v };
  }
  const isRootEl = (el) => el === g.document.documentElement || el === g.document.scrollingElement;
  // The scroll geometry of `el` along `axis`, or null when it is not a
  // (rendered) scroll container on that axis.
  function sourceGeom(el, axis) {
    if (!el || !el.isConnected) return null;
    const doc = g.document;
    const root = isRootEl(el);
    const scroller = root ? doc.scrollingElement : el;
    if (!scroller) return null;
    const cs = g.getComputedStyle(root ? doc.documentElement : el);
    let display;
    if (!root) {
      if (!rendered(el)) return null;
      display = cs.display;
      if (display === 'inline' || display === 'contents' || display === 'none') return null;
    }
    const m = writingMode(cs);
    const horiz = axis === 'x' || (axis === 'inline' && !m.vertical) || (axis === 'block' && m.vertical);
    const ov = horiz ? cs.overflowX : cs.overflowY;
    if (root ? ov === 'clip' : !scrollish(ov)) return null;
    const f = flips(m);
    let flipped = horiz ? f.h : f.v;
    // A reverse flex flow flips the main axis. Wrap-reverse flips the
    // cross axis. Each combines with the container's writing direction.
    if (display === 'flex' || display === 'inline-flex') {
      const flow = cs.flexDirection;
      const mainX = (flow === 'row' || flow === 'row-reverse') !== m.vertical;
      const reversed = horiz === mainX ? flow === 'row-reverse' || flow === 'column-reverse' : cs.flexWrap === 'wrap-reverse';
      if (reversed) flipped = !flipped;
    }
    const size = horiz ? scroller.clientWidth : scroller.clientHeight;
    const max = (horiz ? scroller.scrollWidth : scroller.scrollHeight) - size;
    let pos = horiz ? scroller.scrollLeft : scroller.scrollTop;
    if (flipped) pos = Math.abs(pos);
    return { el, scroller, root, cs, horiz, flipped, size, max, pos };
  }
  // The nearest scroll container ancestor of a subject (the root when none).
  function nearestScroller(subject, axis) {
    if (!subject || !subject.isConnected || !rendered(subject)) return null;
    for (let n = subject.parentElement || (subject.parentNode && subject.parentNode.host) || null; n; n = n.parentElement || (n.parentNode && n.parentNode.host) || null) {
      if (isRootEl(n)) break;
      const cs = g.getComputedStyle(n);
      const d = cs.display;
      if (d === 'inline' || d === 'contents' || d === 'none') continue;
      if (axis === undefined) { if (scrollish(cs.overflowX) || scrollish(cs.overflowY)) return n; continue; }
      const m = writingMode(cs);
      const horiz = axis === 'x' || (axis === 'inline' && !m.vertical) || (axis === 'block' && m.vertical);
      if (scrollish(horiz ? cs.overflowX : cs.overflowY)) return n;
    }
    return g.document.documentElement;
  }
  function padding(geom, side) {
    const raw = geom.cs.getPropertyValue('scroll-padding-' + side).trim();
    if (raw.endsWith('px')) return parseFloat(raw) || 0;
    if (raw.endsWith('%')) return (parseFloat(raw) || 0) / 100 * geom.size;
    return 0;
  }
  // Geometry snapshot of a progress timeline:
  //   { start, end, pos, ranges: { name: [lo, hi] }, view }
  // in scroll-offset px, or null while the timeline is inactive.
  function computeGeom(tl) {
    const st = tl[S];
    if (st.kind === 'scroll') {
      const sg = sourceGeom(st.source, st.axis);
      if (!sg || !(sg.max > 0)) return null;
      return { start: 0, end: sg.max, pos: sg.pos, ranges: { scroll: [0, sg.max] }, view: false, sg };
    }
    const subject = st.subject;
    const source = nearestScroller(subject, st.axis);
    if (!source) return null;
    const sg = sourceGeom(source, st.axis);
    if (!sg) return null;
    const rect = subject.getBoundingClientRect();
    let vs, ve, ss, se;
    if (sg.root) {
      vs = 0; ve = sg.size;
      ss = sg.horiz ? rect.left : rect.top; se = sg.horiz ? rect.right : rect.bottom;
      if (!sg.horiz) { vs = 0; ve = sg.size; }
    } else {
      const r = sg.el.getBoundingClientRect();
      // (The scrollport starts inside the border.)
      const bw = (side) => parseFloat(sg.cs.getPropertyValue('border-' + side + '-width')) || 0;
      if (sg.horiz) { vs = r.left + bw('left'); ve = vs + sg.size; ss = rect.left; se = rect.right; }
      else { vs = r.top + bw('top'); ve = vs + sg.size; ss = rect.top; se = rect.bottom; }
    }
    const L = se - ss;
    const s = sg.flipped ? (ve - se) + sg.pos : (ss - vs) + sg.pos;
    const V = sg.size;
    const side = (startSide) => {
      // physical side of the scrollport for the start / end edge
      if (sg.horiz) return startSide !== sg.flipped ? 'left' : 'right';
      return startSide !== sg.flipped ? 'top' : 'bottom';
    };
    const inset = (i, startSide) => {
      const v = st.inset[i];
      if (v.auto) return padding(sg, side(startSide));
      return v.px + v.pct / 100 * V;
    };
    const startIn = inset(0, true), endIn = inset(1, false);
    const cs = s - V + endIn, ce = s + L - startIn;
    if (!(ce > cs)) return null;
    const a = s + L - V + endIn, b = s - startIn;
    const lo = Math.min(a, b), hi = Math.max(a, b);
    return {
      start: cs, end: ce, pos: sg.pos, view: true, sg,
      ranges: {
        cover: [cs, ce], contain: [lo, hi], entry: [cs, lo], exit: [hi, ce],
        'entry-crossing': [s - V + endIn, s + L - V + endIn], 'exit-crossing': [s - startIn, s + L - startIn],
        scroll: [0, sg.max],
      },
    };
  }
  function snapshot(tl) {
    const st = tl[S];
    // (A scroll since the snapshot invalidates it.)
    if (st.snap !== undefined && (st.snap === null || (st.snap.sg.horiz ? st.snap.sg.scroller.scrollLeft : st.snap.sg.scroller.scrollTop) === st.snap.raw)) return st.snap;
    const v = computeGeom(tl);
    if (v) v.raw = v.sg.horiz ? v.sg.scroller.scrollLeft : v.sg.scroller.scrollTop;
    st.snap = v;
    if (!st.snapTimer) { st.snapTimer = true; queueMicrotask(() => { st.snap = undefined; st.snapTimer = false; }); }
    return v;
  }
  function progressTime(tl) {
    const G = snapshot(tl);
    if (!G) return null;
    return ((G.pos - G.start) / (G.end - G.start)) * 100;
  }
  function progressCurrentTime(tl) {
    const t = progressTime(tl);
    return t === null ? null : pctValue(t);
  }
  const checkAxis = (v) => {
    if (v === undefined) return 'block';
    v = String(v);
    if (!AXES.includes(v)) throw typeErr(`The provided value '${v}' is not a valid enum value of type ScrollAxis.`);
    return v;
  };
  class ScrollTimeline extends AnimationTimeline {
    constructor(options = undefined) {
      const t = Object.create(new.target ? new.target.prototype : ScrollTimeline.prototype);
      if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function') throw typeErr("Failed to construct 'ScrollTimeline': The provided value is not of type 'ScrollTimelineOptions'.");
      const o = options || {};
      let source = o.source;
      if (source === undefined) source = g.document.scrollingElement;
      else if (source !== null && !(source instanceof g.Element)) throw typeErr("Failed to construct 'ScrollTimeline': Failed to read the 'source' property: The provided value is not of type 'Element'.");
      const axis = checkAxis(o.axis);
      hidden(t, S, { progress: true, kind: 'scroll', source, subject: null, axis, inset: null, snap: undefined, snapTimer: false });
      return t;
    }
    get source() { return this[S].source; }
    get axis() { return this[S].axis; }
  }
  tag(ScrollTimeline, 'ScrollTimeline');
  function readInset(v) {
    const one = (x) => {
      if (x instanceof g.CSSNumericValue) { const e = lengthPercentage(x); return { auto: false, pct: e.pct, px: e.px }; }
      const s = String(x).trim();
      if (s === 'auto') return { auto: true, pct: 0, px: 0 };
      const e = lengthPercentage(s);
      return { auto: false, pct: e.pct, px: e.px };
    };
    let items;
    if (v === undefined) items = [{ auto: true, pct: 0, px: 0 }];
    else if (v !== null && typeof v === 'object' && typeof v[Symbol.iterator] === 'function') items = Array.from(v, (x) => { if (typeof x === 'object' && !(x instanceof g.CSSNumericValue) && x !== null && !(x instanceof String)) throw typeErr('Invalid inset'); return one(x); });
    else if (v instanceof g.CSSNumericValue) items = [one(v)];
    else {
      const parts = []; let depth = 0, cur = '';
      for (const ch of String(v)) {
        if (ch === '(') depth++; else if (ch === ')') depth--;
        if (/\s/.test(ch) && depth === 0) { if (cur) parts.push(cur); cur = ''; } else cur += ch;
      }
      if (cur) parts.push(cur);
      items = parts.map(one);
    }
    if (items.length < 1 || items.length > 2) throw typeErr('inset takes one or two values');
    return [items[0], items[items.length === 2 ? 1 : 0]];
  }
  class ViewTimeline extends ScrollTimeline {
    constructor(options) {
      const t = Object.create(new.target ? new.target.prototype : ViewTimeline.prototype);
      if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function') throw typeErr("Failed to construct 'ViewTimeline': The provided value is not of type 'ViewTimelineOptions'.");
      const o = options || {};
      let subject = o.subject === undefined ? null : o.subject;
      if (subject !== null && !(subject instanceof g.Element)) throw typeErr("Failed to construct 'ViewTimeline': Failed to read the 'subject' property: The provided value is not of type 'Element'.");
      const axis = checkAxis(o.axis);
      const inset = readInset(o.inset);
      hidden(t, S, { progress: true, kind: 'view', source: null, subject, axis, inset, snap: undefined, snapTimer: false });
      return t;
    }
    get source() { return nearestScroller(this[S].subject, this[S].axis); }
    get subject() { return this[S].subject; }
    get startOffset() { const G = snapshot(this); return new g.CSSUnitValue(G ? G.start : 0, 'px'); }
    get endOffset() { const G = snapshot(this); return new g.CSSUnitValue(G ? G.end : 0, 'px'); }
    getCurrentTime(rangeName) {
      const G = snapshot(this);
      if (!G) return null;
      if (rangeName === undefined || rangeName === null) return progressCurrentTime(this);
      const r = G.ranges[String(rangeName)];
      if (!r || !(r[1] > r[0])) return null;
      return pctValue(((G.pos - r[0]) / (r[1] - r[0])) * 100);
    }
  }
  tag(ViewTimeline, 'ViewTimeline');
  // Internal hook for CSS animation-timeline (see notes): the progress
  // timeline object of a CSS animation. `kind` is 'scroll' or 'view'.
  const timelineCache = new Map();
  function makeTimeline(kind, source, axis, subject, inset) {
    const o = { axis: axis || 'block' };
    if (kind === 'view') { o.subject = subject; if (inset !== undefined) o.inset = inset; return new ViewTimeline(o); }
    o.source = source === undefined ? null : source;
    return new ScrollTimeline(o);
  }
  N.makeAnimationTimeline = makeTimeline;
  void timelineCache;

  // Animation range of `a` in timeline percent: [start, end] (0..100 while
  // unresolved).
  function rangeEdge(a, isEnd) {
    const st = a[S];
    const spec = isEnd ? st.rangeEnd : st.rangeStart;
    const G = snapshot(st.timeline);
    if (!G) return isEnd ? 100 : 0;
    const r = (spec.name !== 'normal' && G.ranges[spec.name]) || [G.start, G.end];
    const o = spec.offset || { pct: isEnd ? 100 : 0, px: 0 };
    const pos = r[0] + (o.pct / 100) * (r[1] - r[0]) + o.px;
    return ((pos - G.start) / (G.end - G.start)) * 100;
  }
  const rangeSpan = (a) => (isProgress(a[S].timeline) ? Math.max(0, rangeEdge(a, true) - rangeEdge(a, false)) : 0);
  // Timing of the animation's effect as the timing model uses it: for a
  // progress-based timeline the time-based values are normalized to the
  // animation range, in percent.
  function timingOf(a) {
    const e = a[S].effect;
    if (!e) return null;
    const t = e[S].timing;
    return isProgress(a[S].timeline) ? progressTiming(t, rangeSpan(a)) : t;
  }
  function progressTiming(t, span) {
    const n = Object.assign({}, t);
    const dur = t.duration;
    if (dur === 'auto' || dur === Infinity) {
      n.duration = t.iterations === Infinity || t.iterations === 0 ? 0 : Math.max(0, span - t.delay - t.endDelay) / t.iterations;
      return n;
    }
    const end = endTimeOf(t);
    const s = end > 0 && Number.isFinite(end) ? span / end : 0;
    n.delay = t.delay * s; n.endDelay = t.endDelay * s; n.duration = dur * s;
    return n;
  }
  const hasProgress = (a) => isProgress(a[S].timeline);
  // On a progress-based timeline the end of the active phase is inclusive
  // when it is the end of the effect and the timeline stands at its end.
  function endInclusive(a, t) {
    if (!hasProgress(a) || a[S].timeline[S].kind !== 'scroll') return false;
    const tt = timelineTime(a[S].timeline);
    if (tt === null || tt < 100 - 1e-6) return false;
    return Math.min(t.delay + activeDuration(t), endTimeOf(t)) === endTimeOf(t);
  }
  // API values of the animation's times.
  const pubTime = (a, v) => (v === null || !hasProgress(a) ? v : pctValue(v));
  function readTime(a, v, what) {
    if (hasProgress(a)) {
      if (v instanceof g.CSSUnitValue && v.unit === 'percent') return finiteDouble(v.value, what);
      throw typeErr(`Failed to set the '${what}' property on 'Animation': Invalid value: the animation's timeline is progress-based, so a percentage is required.`);
    }
    if (v !== null && typeof v === 'object' && v instanceof g.CSSNumericValue) {
      if (v instanceof g.CSSUnitValue && (v.unit === 'millisecond' || v.unit === 'ms' || v.unit === 'number')) return finiteDouble(v.value, what);
      if (v instanceof g.CSSUnitValue && v.unit === 's') return finiteDouble(v.value * 1000, what);
      throw typeErr(`Failed to set the '${what}' property on 'Animation': Invalid value.`);
    }
    return finiteDouble(v, what);
  }
  const autoStart = (a) => {
    const st = a[S];
    const rate = st.pendingRate !== null ? st.pendingRate : st.rate;
    return rangeEdge(a, rate < 0);
  };
  // Keep an auto-aligned start time on the animation range as it changes.
  function realign(a) {
    const st = a[S];
    if (!st.autoAlign || st.pendingTask || st.startTime === null || !isProgress(st.timeline) || timelineTime(st.timeline) === null) return;
    const v = autoStart(a);
    if (v !== st.startTime) st.startTime = v;
  }

  // ----------------------------------------------------------- effects
  let effectSeq = 0;
  class AnimationEffect {
    constructor() { ILLEGAL(); }
    getTiming() {
      const t = this[S].timing;
      return { delay: t.delay, direction: t.direction, duration: t.duration, easing: t.easing.css, endDelay: t.endDelay, fill: t.fill, iterationStart: t.iterationStart, iterations: t.iterations };
    }
    getComputedTiming() {
      const st = this[S];
      const a = st.animation;
      if (a && a[S].external) cssRefresh(a);
      const local = a ? currentTimeOf(a) : null;
      const backwards = a ? a[S].rate < 0 : false;
      const prog = !!a && hasProgress(a);
      const t = prog ? timingOf(a) : st.timing;
      const r = computeTiming(t, local, backwards, prog && endInclusive(a, t));
      const out = this.getTiming();
      out.duration = r.dur;
      out.fill = t.fill === 'auto' ? 'none' : t.fill;
      if (prog) return Object.assign(out, { duration: pctValue(r.dur), activeDuration: pctValue(r.active), currentIteration: r.iteration, endTime: pctValue(r.end), localTime: pubTime(a, local), progress: r.progress, startTime: pctValue(0) });
      return Object.assign(out, { activeDuration: r.active, currentIteration: r.iteration, endTime: r.end, localTime: local, progress: r.progress, startTime: 0 });
    }
    updateTiming(timing = undefined) {
      const st = this[S];
      const next = applyTiming(st.timing, timing);
      if (st.animation && hasProgress(st.animation) && next.iterations === Infinity) throw new TypeError("Failed to execute 'updateTiming' on 'AnimationEffect': iterations cannot be infinite for an animation with a progress-based timeline.");
      st.timing = next;
      const a = st.animation;
      if (a) { updateFinishedState(a, false, false); touch(a); }
    }
  }
  tag(AnimationEffect, 'AnimationEffect');


  const PSEUDOS = ['::before', '::after', '::marker', '::first-line', '::first-letter', '::placeholder', '::selection', '::backdrop', '::file-selector-button', '::view-transition'];
  function checkPseudo(v) {
    if (v === null || v === undefined) return null;
    v = String(v).toLowerCase();
    if (v === ':before' || v === ':after' || v === ':first-line' || v === ':first-letter') v = ':' + v;
    if (!v.startsWith('::') || !(PSEUDOS.includes(v) || /^::view-transition-(group|image-pair|old|new)\(.+\)$/.test(v))) {
      throw domError(`Failed to set the 'pseudoElement' property: '${v}' is not a valid pseudo-element.`, 'SyntaxError');
    }
    return v;
  }
  function checkTarget(t) {
    if (t === undefined || t === null) return null;
    if (N.nodeKind(t) !== 1 && !(t instanceof g.Element)) throw new TypeError("Failed to construct 'KeyframeEffect': parameter 1 is not of type 'Element'.");
    return t;
  }
  function checkComposite(v, type) {
    v = String(v);
    if (!COMPOSITES.includes(v)) throw new TypeError(`The provided value '${v}' is not a valid enum value of type ${type}.`);
    return v;
  }
  class KeyframeEffect extends AnimationEffect {
    constructor(target, keyframes = undefined, options = undefined) {
      const e = Object.create(new.target ? new.target.prototype : KeyframeEffect.prototype);
      if (arguments.length === 1 && target instanceof KeyframeEffect) {
        const s = target[S];
        hidden(e, S, { id: ++effectSeq, target: s.target, pseudo: s.pseudo, frames: s.frames.slice(), timing: Object.assign({}, s.timing), composite: s.composite, iterationComposite: s.iterationComposite, animation: null, version: 1, pushed: false });
        return e;
      }
      const tgt = checkTarget(target);
      const timing = timingFromOptions(options);
      let composite = 'replace', iterationComposite = 'replace', pseudo = null;
      if (options !== null && typeof options === 'object') {
        if (options.composite !== undefined) composite = checkComposite(options.composite, 'CompositeOperation');
        if (options.iterationComposite !== undefined) iterationComposite = checkComposite(options.iterationComposite, 'IterationCompositeOperation');
        pseudo = checkPseudo(options.pseudoElement);
      }
      const frames = processKeyframes(keyframes);
      hidden(e, S, { id: ++effectSeq, target: tgt, pseudo, frames, timing, composite, iterationComposite, animation: null, version: 1, pushed: false });
      return e;
    }
    get target() { return this[S].target; }
    set target(v) {
      const st = this[S];
      v = checkTarget(v);
      if (v === st.target) return;
      st.target = v; st.version++;
      if (st.animation) touch(st.animation);
    }
    get pseudoElement() { return this[S].pseudo; }
    set pseudoElement(v) { this[S].pseudo = checkPseudo(v); this[S].version++; if (this[S].animation) touch(this[S].animation); }
    get composite() { return this[S].composite; }
    set composite(v) { this[S].composite = checkComposite(v, 'CompositeOperation'); if (this[S].animation) touch(this[S].animation); }
    get iterationComposite() { return this[S].iterationComposite; }
    set iterationComposite(v) { this[S].iterationComposite = checkComposite(v, 'IterationCompositeOperation'); if (this[S].animation) touch(this[S].animation); }
    getKeyframes() {
      const a = this[S].animation;
      if (a && a[S].external) cssRefresh(a);
      const f = this[S].frames;
      const offs = effectOffsets(this);
      return f.map((k, i) => {
        const o = { offset: isTlOffset(k.offset) ? { rangeName: k.offset.range, offset: pctValue(k.offset.pct) } : k.offset, computedOffset: offs[i], easing: k.easing, composite: k.composite };
        for (const [css, v] of k.props) o[idlName(css)] = serializeValue(css, v);
        return o;
      });
    }
    setKeyframes(kf) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'setKeyframes' on 'KeyframeEffect': 1 argument required, but only 0 present.");
      const st = this[S];
      st.frames = processKeyframes(kf);
      st.version++;
      if (st.animation) touch(st.animation);
    }
  }
  tag(KeyframeEffect, 'KeyframeEffect');
  // A keyframe value as the style system serializes it (specified value),
  // falling back to the text as written.
  let scratchStyle = null;
  function serializeValue(css, v) {
    if (css.startsWith('--') || /var\(|env\(|attr\(/i.test(v)) return v;
    try {
      if (!scratchStyle) scratchStyle = g.document.createElement('div').style;
      scratchStyle.cssText = '';
      scratchStyle.setProperty(css, v);
      const out = scratchStyle.getPropertyValue(css);
      return out === '' ? v : out;
    } catch (e) { return v; }
  }
  // CSS names this effect animates.
  const effectProps = (e) => { const out = new Set(); for (const f of e[S].frames) for (const k of f.props.keys()) out.add(k); return out; };

  // Properties an effect overrides, for replacing animations: shorthands
  // expand to longhands and logical properties map to physical ones in the
  // target's writing mode.
  const SIDES = ['top', 'right', 'bottom', 'left'];
  const SHORT = {
    margin: SIDES.map((s) => 'margin-' + s), padding: SIDES.map((s) => 'padding-' + s), inset: SIDES,
    'border-width': SIDES.map((s) => `border-${s}-width`), 'border-style': SIDES.map((s) => `border-${s}-style`), 'border-color': SIDES.map((s) => `border-${s}-color`),
    'border-radius': ['top-left', 'top-right', 'bottom-right', 'bottom-left'].map((c) => `border-${c}-radius`),
    'margin-block': ['margin-block-start', 'margin-block-end'], 'margin-inline': ['margin-inline-start', 'margin-inline-end'],
    'padding-block': ['padding-block-start', 'padding-block-end'], 'padding-inline': ['padding-inline-start', 'padding-inline-end'],
    'inset-block': ['inset-block-start', 'inset-block-end'], 'inset-inline': ['inset-inline-start', 'inset-inline-end'],
    gap: ['row-gap', 'column-gap'], overflow: ['overflow-x', 'overflow-y'], 'border-spacing': ['border-spacing'],
  };
  for (const s of SIDES) SHORT['border-' + s] = [`border-${s}-width`, `border-${s}-style`, `border-${s}-color`];
  SHORT.border = [].concat(SHORT['border-width'], SHORT['border-style'], SHORT['border-color']);
  function physicalSide(axis, edge, cs) {
    const vertical = /^(vertical|sideways)/.test(cs.writingMode || '');
    const rtl = cs.direction === 'rtl';
    if (axis === 'block') {
      if (!vertical) return edge === 'start' ? 'top' : 'bottom';
      const rl = cs.writingMode === 'vertical-rl' || cs.writingMode === 'sideways-rl';
      return (edge === 'start') === rl ? 'right' : 'left';
    }
    if (!vertical) return (edge === 'start') !== rtl ? 'left' : 'right';
    return (edge === 'start') !== rtl ? 'top' : 'bottom';
  }
  function physicalProp(css, target) {
    let m = /^(margin|padding)-(block|inline)-(start|end)$/.exec(css);
    let cs = null;
    const style = () => cs || (cs = g.getComputedStyle(target));
    if (m) return `${m[1]}-${physicalSide(m[2], m[3], style())}`;
    m = /^border-(block|inline)-(start|end)(-(?:width|style|color))?$/.exec(css);
    if (m) return `border-${physicalSide(m[1], m[2], style())}${m[3] || ''}`;
    m = /^inset-(block|inline)-(start|end)$/.exec(css);
    if (m) return physicalSide(m[1], m[2], style());
    m = /^((?:min-|max-)?)(inline|block)-size$/.exec(css);
    if (m) {
      const vertical = /^(vertical|sideways)/.test(style().writingMode || '');
      const horizontalAxis = (m[2] === 'inline') !== vertical;
      return m[1] + (horizontalAxis ? 'width' : 'height');
    }
    return css;
  }
  function coveredProps(e) {
    const target = e[S].target;
    const out = new Set();
    for (const p of effectProps(e)) {
      for (const q of SHORT[p] || [p]) out.add(target ? physicalProp(q, target) : q);
    }
    return out;
  }

  // --------------------------------------------------------- animations
  let animSeq = 0;
  const known = new Set();     // animations that may be relevant
  const ticking = new Set();   // animations whose effect changes over time
  const pendingSet = new Set();
  let eventQueue = [];
  let activeFlag = false;
  let inHook = false;           // inside the frame hook (its own changes need no extra frame)
  let watchFlag = false;        // only progress-based animations run: sample when the host sees a change
  let replaceCheck = false;     // a finished filling animation may replace others
  const cssAnims = new Map();  // engine id -> CSSAnimation / CSSTransition
  const cssTicking = new Set(); // those running (their finish is watched)
  const cssHeld = new Set();    // ended in skipped contents, not reported yet

  function refreshActive() {
    // Frames are only needed for time-driven work. Animations on scroll or
    // view timelines only change when the timeline can have (scrolling,
    // layout), which the host watches: they ask for a frame then.
    let timed = pendingSet.size > 0 || eventQueue.length > 0 || cssTicking.size > 0 || replaceCheck;
    // What is held in skipped contents is looked at again when the
    // geometry changes: no frames of its own.
    let watch = cssHeld.size > 0;
    if (!timed) {
      for (const a of ticking) { if (isProgress(a[S].timeline)) watch = true; else { timed = true; break; } }
    }
    if (timed) watch = false;
    if (timed !== activeFlag) { activeFlag = timed; tlCache = null; N.animSetActive(timed); }
    if (watch !== watchFlag) { watchFlag = watch; N.animWatch(watch); }
  }

  function currentTimeOf(a, ignoreHold) {
    const st = a[S];
    if (st.holdTime !== null && !ignoreHold) return st.holdTime;
    const tt = timelineTime(st.timeline);
    if (tt === null || st.startTime === null) return null;
    return (tt - st.startTime) * st.rate + 0;
  }
  const effectEnd = (a) => { const t = timingOf(a); return t ? endTimeOf(t) : 0; };
  function playStateOf(a) {
    const st = a[S];
    const ct = currentTimeOf(a);
    if (ct === null && !st.pendingTask && st.startTime === null) {
      // A CSS animation on an inactive scroll / view timeline waits for it to become active.
      return st.cssTl && st.autoAlign && st.holdTime === null ? 'running' : 'idle';
    }
    if (st.cssPending) return 'running';
    if (st.pendingTask === 'pause' || (st.startTime === null && st.pendingTask !== 'play')) return 'paused';
    const rate = st.pendingRate !== null ? st.pendingRate : st.rate;
    if (ct !== null && ((rate > 0 && ct >= effectEnd(a)) || (rate < 0 && ct <= 0))) return 'finished';
    return 'running';
  }
  function applyPendingRate(a) {
    const st = a[S];
    if (st.pendingRate === null) return;
    st.rate = st.pendingRate;
    st.pendingRate = null;
  }
  function newReady(a) {
    const st = a[S];
    st.ready = new Promise((res, rej) => { st.readyResolve = res; st.readyReject = rej; });
    st.readyPending = true;
  }
  function resolveReady(a) {
    const st = a[S];
    if (!st.readyPending) return;
    st.readyPending = false;
    st.readyResolve(a);
  }
  function newFinished(a) {
    const st = a[S];
    st.finished = new Promise((res, rej) => { st.finishedResolve = res; st.finishedReject = rej; });
    st.finishedState = 'pending';
  }
  function setPending(a, task) {
    const st = a[S];
    st.pendingTask = task;
    if (task) pendingSet.add(a); else pendingSet.delete(a);
  }
  // Events are dispatched at the next frame, sorted by scheduled event
  // time, then composite order.
  function queueEvent(a, type, currentTime, timelineTimeValue, scheduled) {
    const time = scheduled === undefined || scheduled === null ? (timelineTimeValue === null ? -Infinity : timelineTimeValue) : scheduled;
    eventQueue.push({ target: a, type, currentTime, timelineTime: timelineTimeValue, time, seq: a[S].seq, prog: isProgress(a[S].timeline) });
    refreshActive();
  }

  function silentlySetCurrentTime(a, seek) {
    const st = a[S];
    if (seek === null) {
      if (currentTimeOf(a) !== null) throw new TypeError("Failed to set the 'currentTime' property on 'Animation': currentTime may not be changed from resolved to unresolved");
      return;
    }
    const tt = timelineTime(st.timeline);
    st.autoAlign = false;
    if (st.holdTime !== null || st.startTime === null || tt === null || st.rate === 0) st.holdTime = seek;
    else st.startTime = tt - seek / st.rate;
    if (tt === null) st.startTime = null;
    st.previousCurrentTime = null;
  }
  function setCurrentTime(a, seek) {
    const st = a[S];
    silentlySetCurrentTime(a, seek);
    if (st.pendingTask === 'pause') {
      st.holdTime = seek;
      applyPendingRate(a);
      st.startTime = null;
      setPending(a, null);
      resolveReady(a);
    }
    updateFinishedState(a, true, false);
  }
  function setStartTime(a, newStart) {
    const st = a[S];
    const tt = timelineTime(st.timeline);
    if (tt === null && newStart !== null) st.holdTime = null;
    const previous = currentTimeOf(a);
    applyPendingRate(a);
    st.autoAlign = false;
    st.startTime = newStart;
    if (newStart !== null) st.holdTime = st.rate !== 0 ? null : previous;
    else st.holdTime = previous;
    if (st.pendingTask) { setPending(a, null); resolveReady(a); }
    updateFinishedState(a, true, false);
  }
  function play(a, autoRewind) {
    const st = a[S];
    if (!st.seq && !st.external) st.seq = ++animSeq;
    const abortedPause = st.pendingTask === 'pause';
    let hasPendingReady = false;
    let seek = null;
    const rate = st.pendingRate !== null ? st.pendingRate : st.rate;
    const ct = currentTimeOf(a);
    const end = effectEnd(a);
    if (rate > 0 && autoRewind && (ct === null || ct < 0 || ct >= end)) seek = 0;
    else if (rate < 0 && autoRewind && (ct === null || ct <= 0 || ct > end)) {
      if (end === Infinity) throw domError("Failed to execute 'play' on 'Animation': Cannot play reversed Animation with infinite target effect end.", 'InvalidStateError');
      seek = end;
    } else if (rate === 0 && ct === null) seek = 0;
    if (seek === null && st.startTime === null && ct === null) seek = 0;
    const prog = isProgress(st.timeline);
    if (prog && autoRewind) st.autoAlign = true;
    // (An auto-aligned animation has no current time until its start time is set.)
    if (seek !== null) { if (prog && st.autoAlign) { st.holdTime = null; st.startTime = null; } else st.holdTime = seek; }
    if (st.holdTime !== null) st.startTime = null;
    if (st.pendingTask) { setPending(a, null); hasPendingReady = true; }
    if (st.holdTime === null && seek === null && !abortedPause && st.pendingRate === null && !(prog && autoRewind)) return;
    if (!hasPendingReady) newReady(a);
    setPending(a, 'play');
    updateFinishedState(a, false, false);
  }
  function pause(a) {
    const st = a[S];
    if (st.pendingTask === 'pause') return;
    if (playStateOf(a) === 'paused') return;
    let seek = null;
    if (currentTimeOf(a) === null) {
      if (st.rate >= 0) seek = 0;
      else {
        if (effectEnd(a) === Infinity) throw domError("Failed to execute 'pause' on 'Animation': Cannot pause, Animation has infinite target effect end.", 'InvalidStateError');
        seek = effectEnd(a);
      }
    }
    st.pauseSeek = null;
    if (seek !== null) { if (isProgress(st.timeline)) st.pauseSeek = seek; else st.holdTime = seek; }
    let hasPendingReady = false;
    if (st.pendingTask === 'play') { setPending(a, null); hasPendingReady = true; }
    if (!hasPendingReady) newReady(a);
    setPending(a, 'pause');
    updateFinishedState(a, false, false);
  }
  function runPendingTask(a) {
    const st = a[S];
    const ready = timelineTime(st.timeline);
    if (ready === null) return;
    if (st.pendingTask === 'play') {
      if (st.autoAlign && isProgress(st.timeline)) {
        applyPendingRate(a);
        st.startTime = autoStart(a);
        st.holdTime = null;
      } else if (st.holdTime !== null) {
        applyPendingRate(a);
        st.startTime = st.rate === 0 ? ready : ready - st.holdTime / st.rate;
        if (st.rate !== 0) st.holdTime = null;
      } else if (st.startTime !== null && st.pendingRate !== null) {
        const cur = (ready - st.startTime) * st.rate;
        applyPendingRate(a);
        if (st.rate === 0) st.holdTime = cur;
        else st.startTime = ready - cur / st.rate;
      }
    } else if (st.pendingTask === 'pause') {
      if (st.holdTime === null && st.startTime === null && st.pauseSeek !== null && st.pauseSeek !== undefined) st.holdTime = isProgress(st.timeline) ? (ready - autoStart(a)) * st.rate : st.pauseSeek;
      st.pauseSeek = null;
      if (st.startTime !== null && st.holdTime === null) st.holdTime = (ready - st.startTime) * st.rate;
      applyPendingRate(a);
      st.startTime = null;
    } else return;
    setPending(a, null);
    resolveReady(a);
    updateFinishedState(a, false, false);
  }
  function resetPendingTasks(a) {
    const st = a[S];
    if (!st.pendingTask) return;
    setPending(a, null);
    applyPendingRate(a);
    if (st.readyPending) { st.readyPending = false; handled(st.ready); st.readyReject(abortError()); }
    st.ready = Promise.resolve(a);
    st.readyPending = false;
  }
  function updateFinishedState(a, didSeek, sync) {
    const st = a[S];
    const unconstrained = didSeek ? currentTimeOf(a) : currentTimeOf(a, true);
    const tt = timelineTime(st.timeline);
    if (unconstrained !== null && st.startTime !== null && !st.pendingTask) {
      const end = effectEnd(a);
      if (st.rate > 0 && unconstrained >= end) {
        st.holdTime = didSeek ? unconstrained : st.previousCurrentTime === null ? end : Math.max(st.previousCurrentTime, end);
      } else if (st.rate < 0 && unconstrained <= 0) {
        st.holdTime = didSeek ? unconstrained : st.previousCurrentTime === null ? 0 : Math.min(st.previousCurrentTime, 0);
      } else if (st.rate !== 0 && tt !== null) {
        if (didSeek && st.holdTime !== null) st.startTime = tt - st.holdTime / st.rate;
        st.holdTime = null;
      }
    }
    st.previousCurrentTime = currentTimeOf(a);
    const finished = playStateOf(a) === 'finished';
    if (finished && st.finishedState === 'pending') {
      if (sync) { st.finishNotify = null; finishNotification(a); }
      else if (!st.finishNotify) {
        const token = {};
        st.finishNotify = token;
        queueMicrotask(() => { if (st.finishNotify === token) { st.finishNotify = null; finishNotification(a); } });
      }
    }
    if (!finished && st.finishedState === 'resolved') newFinished(a);
    touch(a);
  }
  function finishNotification(a) {
    const st = a[S];
    cssHeld.delete(a);
    if (playStateOf(a) !== 'finished') return;
    // A CSS animation or transition in skipped contents reports its end
    // when they are shown again.
    if (st.external && st.effect && N.inSkippedContents(st.effect[S].target)) { cssHeld.add(a); return; }
    st.finishedState = 'resolved';
    st.finishedResolve(a);
    // Scheduled at the time the end was reached.
    let scheduled = null;
    if (st.startTime !== null && st.rate !== 0) scheduled = st.rate > 0 ? st.startTime + effectEnd(a) / st.rate : st.startTime;
    const tt = timelineTime(st.timeline);
    if (scheduled !== null && tt !== null && scheduled > tt) scheduled = tt;
    queueEvent(a, 'finish', currentTimeOf(a), tt, scheduled);
  }

  // Effect values -> engine; frame bookkeeping.
  function touch(a) {
    const st = a[S];
    if (st.external) { cssPush(a); return; }
    const ct = currentTimeOf(a);
    const runs = st.pendingTask !== null || ((st.holdTime === null || isProgress(st.timeline)) && st.startTime !== null && st.timeline !== null && st.rate !== 0);
    if (runs) ticking.add(a); else ticking.delete(a);
    if (runs || ct !== null) known.add(a); else known.delete(a);
    if (!runs && ct !== null && st.replaceState === 'active' && st.effect && !replaceCheck && playStateOf(a) === 'finished') replaceCheck = true;
    syncEffect(a, false);
    refreshActive();
    if (isProgress(st.timeline) && watchFlag && !inHook) N.animWake();
  }
  function effectState(a, fillBoth) {
    const e = a[S].effect;
    if (!e) return null;
    const base = timingOf(a);
    const t = fillBoth ? Object.assign({}, base, { fill: 'both' }) : base;
    return computeTiming(t, currentTimeOf(a), a[S].rate < 0, endInclusive(a, t));
  }
  // [rows, signature of the resolved timeline offsets]
  function framesForEngine(e) {
    const st = e[S];
    const offs = effectOffsets(e);
    const rows = [];
    st.frames.forEach((f, i) => {
      if (offs[i] === null) return;
      const row = [offs[i], f.easing, f.composite];
      for (const [k, v] of f.props) row.push(k, v);
      rows.push(row);
    });
    if (st.frames.some((f) => isTlOffset(f.offset))) rows.sort((x, y) => x[0] - y[0]);
    return rows;
  }
  function syncEffect(a, force) {
    const st = a[S];
    const e = st.effect;
    if (!e || st.external) return;
    const es = e[S];
    // (The engine skips disconnected targets.)
    const target = es.target || null;
    let r = target ? effectState(a) : null;
    // commitStyles: an effect finished exactly at an end of its active
    // interval commits its final value.
    if (force && r && r.progress === null) {
      const ct = currentTimeOf(a);
      if (ct === 0 || ct === effectEnd(a)) r = effectState(a, true);
    }
    const progress = r && r.progress !== null && (st.replaceState !== 'removed' || force) ? r.progress : null;
    if (progress === null) {
      if (es.pushed) { N.animDrop(es.id); es.pushed = false; }
      return;
    }
    let rows = null, sig = '';
    if (es.frames.some((f) => isTlOffset(f.offset))) { rows = framesForEngine(e); sig = rows.map((x) => x[0]).join(','); }
    if (!es.pushed || es.pushedVersion !== es.version || es.pushedTarget !== target || es.pushedPseudo !== es.pseudo || es.pushedSig !== sig) {
      N.animFrames(es.id, target, rows || framesForEngine(e), es.pseudo || '');
      es.pushed = true; es.pushedVersion = es.version; es.pushedTarget = target; es.pushedPseudo = es.pseudo; es.pushedSig = sig;
    }
    N.animProgress(es.id, progress, r.iteration === Infinity ? 1e9 : r.iteration, st.seq, es.composite + (es.iterationComposite === 'accumulate' ? ' accumulate' : '') + (r.before ? ' before' : ''));
  }

  // Effect is current or in effect (getAnimations).
  function relevant(a) {
    const e = a[S].effect;
    if (!e) return false;
    const r = effectState(a);
    if (!r || r.phase === 'idle') return !!(a[S].cssTl && a[S].autoAlign && currentTimeOf(a) === null && playStateOf(a) === 'running');
    if (r.activeTime !== null) return true;
    const rate = a[S].rate;
    if (r.phase === 'before' && rate > 0) return true;
    if (r.phase === 'after' && rate < 0) return true;
    return r.phase === 'active' && playStateOf(a) !== 'finished';
  }

  function removeReplaced() {
    const replaceable = (a) => {
      const st = a[S];
      if (st.external || st.replaceState === 'removed' || !(st.timeline instanceof DocumentTimeline)) return false;
      if (playStateOf(a) !== 'finished') return false;
      const e = st.effect;
      if (!e || !e[S].target) return false;
      const r = effectState(a);
      return !!r && r.activeTime !== null;
    };
    const list = Array.from(known).filter(replaceable).sort((x, y) => x[S].seq - y[S].seq);
    if (list.length < 2) return;
    const removed = [];
    for (let i = 0; i < list.length; i++) {
      const a = list[i];
      if (a[S].replaceState !== 'active') continue;
      const e = a[S].effect[S];
      const props = coveredProps(a[S].effect);
      if (!props.size) continue;
      const covered = new Set();
      for (let j = i + 1; j < list.length; j++) {
        const b = list[j][S].effect[S];
        if (b.target !== e.target || b.pseudo !== e.pseudo) continue;
        for (const p of coveredProps(list[j][S].effect)) covered.add(p);
      }
      let all = true;
      for (const p of props) if (!covered.has(p)) { all = false; break; }
      if (all) removed.push(a);
    }
    for (const a of removed) {
      a[S].replaceState = 'removed';
      syncEffect(a, false);
      queueEvent(a, 'remove', currentTimeOf(a), timelineTime(a[S].timeline));
    }
  }

  // The frame hook.
  N.animSetHook(function update(phase) {
    tlCache = null;
    inHook = true;
    try { updateFrame(phase); } finally { inHook = false; }
  });
  function updateFrame(phase) {
    if (phase === 0) {
      for (const a of Array.from(pendingSet)) runPendingTask(a);
      for (const a of Array.from(ticking)) {
        // Fast path: running and not reaching an end this frame.
        const st = a[S];
        if (isProgress(st.timeline)) { realign(a); updateFinishedState(a, false, false); continue; }
        if (!st.pendingTask && st.holdTime === null && st.startTime !== null && st.timeline) {
          const ct = currentTimeOf(a);
          if (ct !== null && ((st.rate > 0 && ct < effectEnd(a)) || (st.rate < 0 && ct > 0))) {
            st.previousCurrentTime = ct;
            syncEffect(a, false);
            continue;
          }
        }
        updateFinishedState(a, false, false);
      }
      for (const a of Array.from(cssTicking)) cssRefresh(a);
      for (const a of Array.from(cssHeld)) if (cssAnims.has(a[S].cssId)) cssRefresh(a); else finishNotification(a);
      replaceCheck = false;
      removeReplaced();
      refreshActive();
      return;
    }
    const events = eventQueue;
    eventQueue = [];
    events.sort((x, y) => x.time - y.time || x.seq - y.seq);
    for (const ev of events) {
      const conv = (v) => (v === null || !ev.prog ? v : pctValue(v));
      const e = new AnimationPlaybackEvent(ev.type, { currentTime: conv(ev.currentTime), timelineTime: conv(ev.timelineTime) });
      ev.target.dispatchEvent(e);
    }
    refreshActive();
  }

  class Animation extends g.EventTarget {
    constructor(effect = null, timeline) {
      super();
      if (effect !== null && !(effect instanceof AnimationEffect)) throw new TypeError("Failed to construct 'Animation': parameter 1 is not of type 'AnimationEffect'.");
      if (arguments.length < 2 || timeline === undefined) timeline = docTimeline;
      else if (timeline !== null && !(timeline instanceof AnimationTimeline)) throw new TypeError("Failed to construct 'Animation': parameter 2 is not of type 'AnimationTimeline'.");
      initState(this, timeline, false);
      if (effect) attachEffect(this, effect);
    }
    get id() { return this[S].id; }
    set id(v) { this[S].id = String(v); }
    get effect() { return this[S].effect; }
    set effect(e) {
      if (e !== null && !(e instanceof AnimationEffect)) throw new TypeError("Failed to set the 'effect' property on 'Animation': The provided value is not of type 'AnimationEffect'.");
      const st = this[S];
      if (e === st.effect) return;
      const old = st.effect;
      if (old) { if (old[S].pushed) { N.animDrop(old[S].id); old[S].pushed = false; } old[S].animation = null; st.effect = null; }
      if (e) attachEffect(this, e);
      updateFinishedState(this, false, false);
    }
    get timeline() { return this[S].timeline; }
    set timeline(t) {
      if (t !== null && !(t instanceof AnimationTimeline)) throw new TypeError("Failed to set the 'timeline' property on 'Animation': The provided value is not of type 'AnimationTimeline'.");
      const st = this[S];
      const old = st.timeline;
      if (t === old) return;
      const prevState = playStateOf(this);
      const prevCT = currentTimeOf(this);
      const oldProg = isProgress(old), newProg = isProgress(t);
      let carried = prevCT;
      const e = st.effect;
      if (prevCT !== null && oldProg !== newProg && e) {
        // Keep the progress through the change of kind of timeline.
        const raw = endTimeOf(e[S].timing);
        if (oldProg) { const end = effectEnd(this); carried = end > 0 ? (prevCT / end) * raw : 0; }
        st.timeline = t;
        if (newProg) { const end = effectEnd(this); carried = raw > 0 ? (prevCT / raw) * end : 0; }
      }
      st.timeline = t;
      if (oldProg !== newProg) {
        st.startTime = null;
        st.holdTime = carried;
        st.autoAlign = newProg;
        const tt = newProg ? null : timelineTime(t);
        if ((prevState === 'running' || prevState === 'finished') && !newProg && tt !== null && st.rate !== 0 && carried !== null && !st.pendingTask) {
          // Back to a time-based timeline: the current time carries over at once.
          st.startTime = tt - carried / st.rate;
          st.holdTime = null;
        } else if (prevState === 'running' || prevState === 'finished') {
          if (!st.readyPending) newReady(this);
          if (st.pendingTask !== 'pause') setPending(this, 'play');
        }
      } else if (oldProg && newProg && st.autoAlign && st.startTime !== null && (prevState === 'running' || prevState === 'finished')) {
        // Re-align with the new timeline's range.
        st.startTime = null; st.holdTime = null;
        if (!st.readyPending) newReady(this);
        if (st.pendingTask !== 'pause') setPending(this, 'play');
      } else if (st.startTime !== null) st.holdTime = null;
      if (newProg) realign(this);
      updateFinishedState(this, false, false);
    }
    get startTime() { return pubTime(this, this[S].startTime); }
    set startTime(v) { setStartTime(this, v === null ? null : readTime(this, v, 'startTime')); }
    get currentTime() { return pubTime(this, currentTimeOf(this)); }
    set currentTime(v) {
      if (v === null) { silentlySetCurrentTime(this, null); return; }
      setCurrentTime(this, readTime(this, v, 'currentTime'));
    }
    get rangeStart() { return publicRange(this[S].rangeStart, false); }
    set rangeStart(v) { this[S].rangeStart = readRange(v); realign(this); updateFinishedState(this, false, false); }
    get rangeEnd() { return publicRange(this[S].rangeEnd, true); }
    set rangeEnd(v) { this[S].rangeEnd = readRange(v); realign(this); updateFinishedState(this, false, false); }
    get playbackRate() { return this[S].rate; }
    set playbackRate(r) {
      r = finiteDouble(r, 'playbackRate');
      const st = this[S];
      st.pendingRate = null;
      if (isProgress(st.timeline) && st.startTime !== null && (st.holdTime === null || st.autoAlign) && !st.pendingTask) {
        st.holdTime = null;
        // The start time stays on the range (mirrored when the direction
        // flips): the current time scales.
        if ((st.rate < 0) !== (r < 0) && timelineTime(st.timeline) !== null) st.startTime = rangeEdge(this, false) + rangeEdge(this, true) - st.startTime;
        st.rate = r;
        updateFinishedState(this, false, false);
        return;
      }
      const previous = currentTimeOf(this);
      st.rate = r;
      if (previous !== null) setCurrentTime(this, previous);
      else touch(this);
    }
    get playState() { return playStateOf(this); }
    get replaceState() { return this[S].replaceState; }
    get pending() { return this[S].pendingTask !== null || !!this[S].cssPending; }
    get ready() { const st = this[S]; return st ? st.ready : Promise.reject(new TypeError('Illegal invocation')); }
    get finished() { const st = this[S]; return st ? st.finished : Promise.reject(new TypeError('Illegal invocation')); }
    get overallProgress() {
      const e = effectEnd(this); const t = currentTimeOf(this);
      if (t === null || !this[S].effect) return null;
      if (e === 0) return t < 0 ? 0 : 1;
      return Math.max(0, Math.min(1, t / e));
    }
    play() { play(this, true); }
    pause() { pause(this); }
    finish() {
      const st = this[S];
      const rate = st.pendingRate !== null ? st.pendingRate : st.rate;
      const end = effectEnd(this);
      if (rate === 0) throw domError("Failed to execute 'finish' on 'Animation': Cannot finish Animation with a playbackRate of 0.", 'InvalidStateError');
      if (rate > 0 && end === Infinity) throw domError("Failed to execute 'finish' on 'Animation': Cannot finish Animation with an infinite target effect end.", 'InvalidStateError');
      applyPendingRate(this);
      const limit = st.rate > 0 ? end : 0;
      silentlySetCurrentTime(this, limit);
      const tt = timelineTime(st.timeline);
      if (st.startTime === null && tt !== null) st.startTime = tt - limit / st.rate;
      if (st.pendingTask === 'pause' && st.startTime !== null) { st.holdTime = null; setPending(this, null); resolveReady(this); }
      if (st.pendingTask === 'play' && st.startTime !== null) { setPending(this, null); resolveReady(this); }
      updateFinishedState(this, true, true);
    }
    cancel() {
      const st = this[S];
      if (playStateOf(this) !== 'idle') {
        resetPendingTasks(this);
        if (st.finishedState === 'pending') { handled(st.finished); st.finishedReject(abortError()); }
        st.finishNotify = null;
        newFinished(this);
        queueEvent(this, 'cancel', null, timelineTime(st.timeline));
      }
      st.holdTime = null;
      st.startTime = null;
      st.autoAlign = false;
      touch(this);
    }
    reverse() {
      const st = this[S];
      const tt = timelineTime(st.timeline);
      if (tt === null) throw domError("Failed to execute 'reverse' on 'Animation': Cannot reverse an animation with no active timeline", 'InvalidStateError');
      const original = st.pendingRate;
      { const cur = st.pendingRate !== null ? st.pendingRate : st.rate; st.pendingRate = cur === 0 ? 0 : -cur; }
      try { play(this, true); } catch (e) { st.pendingRate = original; throw e; }
    }
    updatePlaybackRate(r) {
      r = finiteDouble(r, 'playbackRate');
      const st = this[S];
      const previous = playStateOf(this);
      st.pendingRate = r;
      if (st.pendingTask) return;
      if (previous === 'idle' || previous === 'paused' || currentTimeOf(this) === null) { applyPendingRate(this); touch(this); }
      else if (previous === 'finished') {
        const unconstrained = currentTimeOf(this, true);
        const tt = timelineTime(st.timeline);
        st.startTime = r === 0 ? tt : tt - unconstrained / r;
        applyPendingRate(this);
        updateFinishedState(this, false, false);
      } else play(this, false);
    }
    persist() { this[S].replaceState = 'persisted'; syncEffect(this, false); }
    commitStyles() {
      const st = this[S];
      const e = st.effect;
      if (!e || !(e instanceof KeyframeEffect)) return;
      const es = e[S];
      const target = es.target;
      if (!target) return;
      if (es.pseudo) throw domError("Failed to execute 'commitStyles' on 'Animation': Animations with a pseudo-element target cannot be committed.", 'NoModificationAllowedError');
      if (!target.style) throw domError("Failed to execute 'commitStyles' on 'Animation': Target element does not have a style attribute.", 'NoModificationAllowedError');
      let rendered = target.isConnected;
      for (let n = target; rendered && n && n.nodeType === 1; n = n.parentElement || (n.parentNode && n.parentNode.host) || null) {
        if (g.getComputedStyle(n).display === 'none') rendered = false;
      }
      if (!rendered) throw domError("Failed to execute 'commitStyles' on 'Animation': Target element is not rendered.", 'InvalidStateError');
      // Logical properties commit as their physical counterparts; a
      // shorthand the style system cannot serialize commits as longhands.
      const props = Array.from(new Set(Array.from(effectProps(e)).map((p) => physicalProp(p, target))));
      if (!props.length) return;
      syncEffect(this, true);
      const first = N.animCommit(target, st.seq, props);
      let values = null;
      if (first) {
        values = [];
        const longhands = [];
        for (let i = 0; i + 1 < first.length; i += 2) {
          if (first[i + 1] === '' && SHORT[first[i]]) longhands.push(...SHORT[first[i]]);
          else values.push(first[i], first[i + 1]);
        }
        if (longhands.length) {
          const more = N.animCommit(target, st.seq, longhands);
          if (more) values.push(...more);
        }
      }
      syncEffect(this, false);
      if (!values) return;
      for (let i = 0; i + 1 < values.length; i += 2) target.style.setProperty(values[i], values[i + 1]);
    }
  }
  tag(Animation, 'Animation');
  N.installHandlers(Animation.prototype, ['finish', 'cancel', 'remove']);
  function initState(a, timeline, external) {
    hidden(a, S, {
      id: '', effect: null, timeline, startTime: null, holdTime: null, rate: 1, pendingRate: null, pendingTask: null,
      previousCurrentTime: null, replaceState: 'active', seq: external ? 0 : ++animSeq, finishNotify: null, external,
      autoAlign: false, rangeStart: { name: 'normal', offset: null }, rangeEnd: { name: 'normal', offset: null },
    });
    a[S].ready = Promise.resolve(a);
    a[S].readyPending = false;
    newFinished(a);
  }
  function attachEffect(a, e) {
    const prev = e[S].animation;
    if (prev && prev !== a) prev.effect = null;
    e[S].animation = a;
    a[S].effect = e;
  }

  class AnimationPlaybackEvent extends g.Event {
    constructor(type, init = undefined) {
      if (arguments.length < 1) throw new TypeError("Failed to construct 'AnimationPlaybackEvent': 1 argument required, but only 0 present.");
      init = init || {};
      super(type, init);
      const num = (v) => (v === undefined || v === null ? null : typeof v === 'object' ? v : finiteDouble(v, 'time'));
      hidden(this, S, { currentTime: num(init.currentTime), timelineTime: num(init.timelineTime) });
    }
    get currentTime() { return this[S].currentTime; }
    get timelineTime() { return this[S].timelineTime; }
  }
  tag(AnimationPlaybackEvent, 'AnimationPlaybackEvent');

  // ------------------------------------- CSS animations and transitions
  // The engine runs them; these objects mirror and control them. One
  // object per engine animation id (same identity across calls).
  class CSSAnimation extends Animation {
    constructor() { super(); ILLEGAL(); }
    get animationName() { return this[S].name; }
  }
  tag(CSSAnimation, 'CSSAnimation');
  class CSSTransition extends Animation {
    constructor() { super(); ILLEGAL(); }
    get transitionProperty() { return this[S].name; }
  }
  tag(CSSTransition, 'CSSTransition');
  function cssObject(info) {
    let a = cssAnims.get(info.id);
    if (!a) {
      a = Reflect.construct(g.EventTarget, [], info.transition ? CSSTransition : CSSAnimation);
      initState(a, docTimeline, true);
      a[S].cssId = info.id;
      const effect = Object.create(KeyframeEffect.prototype);
      hidden(effect, S, { id: 0, target: info.target, pseudo: info.pseudo, frames: [], timing: Object.assign({}, TIMING_DEFAULTS), composite: 'replace', iterationComposite: 'replace', animation: a, version: 1, pushed: false });
      a[S].effect = effect;
      cssAnims.set(info.id, a);
    }
    cssApply(a, info);
    if (playStateOf(a) === 'running' && !cssTicking.has(a)) { cssTicking.add(a); refreshActive(); }
    return a;
  }
  const safeEasing = (e) => { try { return parseEasing(e); } catch (err) { return LINEAR_EASING; } };
  // Take the engine's state for `a`.
  function cssApply(a, info) {
    const st = a[S];
    st.info = info;
    st.name = info.name;
    const tl = info.timeline;
    if (tl) {
      // Scroll-driven: the timing model keeps the times (in percent).
      if (tl.kind) {
        const key = [tl.kind, tl.axis, tl.inset, tl.root, !!tl.source, !!tl.subject].join('|');
        const same = st.cssTl && st.cssTl.key === key && st.cssTl.source === tl.source && st.cssTl.subject === tl.subject;
        if (!same) {
          const src = tl.root ? g.document.scrollingElement : tl.source;
          const inset = tl.inset === 'auto auto' ? undefined : tl.inset;
          st.cssTl = { key, source: tl.source, subject: tl.subject, tl: makeTimeline(tl.kind, src, tl.axis, tl.subject, inset) };
        }
        st.timeline = st.cssTl.tl;
      }
    } else if (st.cssTl) {
      st.cssTl = null;
      st.timeline = docTimeline;
    }
    st.startTime = tl && tl.kind ? st.startTime : info.startTime;
    st.holdTime = tl && tl.kind ? st.holdTime : info.holdTime;
    if (tl && tl.kind && !info.ended) {
      // The animation plays from the start of its range as soon as the timeline is active.
      st.autoAlign = true;
      if (st.startTime === null && st.holdTime === null && timelineTime(st.timeline) !== null) st.startTime = autoStart(a);
      else realign(a);
    }
    st.rate = info.rate;
    st.cssPending = !!info.pending;
    if (!st.effect) return;
    const es = st.effect[S];
    es.target = info.target;
    es.pseudo = info.pseudo;
    es.timing = { delay: info.delay, direction: info.direction, duration: info.duration, easing: safeEasing(info.easing), endDelay: 0, fill: info.fill, iterationStart: 0, iterations: info.iterations };
    es.frames = cssFrames(info);
  }
  // The effect's keyframes of a CSS animation (css-animations-2 §keyframes):
  // blocks at one offset merge per (easing, composite) in order of first
  // appearance, the last declaration of a property at an offset wins, and
  // properties a 0% / 100% frame lacks get an implicit frame holding the
  // element's own value.
  function cssFrames(info) {
    const elemEasing = safeEasing(info.keyframeEasing || info.easing).css;
    const byOffset = new Map();
    const animated = new Set();
    for (const k of info.keyframes) {
      const off = k[0];
      const easing = k[1] ? safeEasing(k[1]).css : elemEasing;
      const composite = k[2] || 'auto';
      let groups = byOffset.get(off);
      if (!groups) byOffset.set(off, groups = []);
      let grp = groups.find((x) => x.easing === easing && x.composite === composite);
      if (!grp) groups.push(grp = { offset: off, easing, composite, props: new Map(), had: false });
      for (let i = 3; i + 1 < k.length; i += 2) {
        for (const o of groups) if (o !== grp) o.props.delete(k[i]);
        grp.props.set(k[i], k[i + 1]);
        grp.had = true;
        animated.add(k[i]);
      }
    }
    if (!animated.size) return [];
    const base = new Map();
    const bv = info.baseValues || [];
    for (let i = 0; i + 1 < bv.length; i += 2) base.set(bv[i], bv[i + 1]);
    for (const off of [0, 1]) {
      let groups = byOffset.get(off);
      if (!groups) byOffset.set(off, groups = []);
      const missing = [...animated].filter((p) => !groups.some((x) => x.props.has(p)));
      if (!missing.length) continue;
      let grp = groups.find((x) => x.easing === elemEasing && x.composite === 'auto');
      if (!grp) groups.push(grp = { offset: off, easing: elemEasing, composite: 'replace', props: new Map(), had: false });
      for (const p of missing) grp.props.set(p, base.has(p) ? base.get(p) : '');
    }
    const out = [];
    for (const off of [...byOffset.keys()].sort((x, y) => x - y)) {
      for (const g of byOffset.get(off)) if (g.props.size || !g.had) out.push(g);
    }
    return out;
  }
  // Refresh `a` from the engine; resolve its finished promise / queue its
  // finish event when it reached its end.
  function cssRefresh(a) {
    const st = a[S];
    if (!cssAnims.has(st.cssId)) return;
    const info = N.cssAnimation(st.cssId);
    const was = playStateOf(a);
    if (info && !info.ended) cssApply(a, info);
    else {
      cssAnims.delete(st.cssId);
      cssTicking.delete(a);
      refreshActive();
      if (info && info.ended && st.startTime !== null) {
        // Ran to its end: finished, held at the end.
        st.holdTime = st.rate < 0 ? 0 : effectEnd(a);
      } else {
        // The style dropped it: cancelled, and from here on it is no
        // longer the element's: an animation like a script's own, ordered
        // by when it is next played (css-animations-2 §3).
        st.external = false;
        st.seq = 0;
        if (st.effect) { st.effect[S].id = ++effectSeq; st.effect[S].pushed = false; }
        if (was !== 'idle') {
          resetPendingTasks(a);
          if (st.finishedState === 'pending') { handled(st.finished); st.finishedReject(abortError()); }
          st.finishNotify = null;
          newFinished(a);
          queueEvent(a, 'cancel', null, timelineTime(st.timeline));
        }
        st.startTime = null; st.holdTime = null;
        return;
      }
    }
    if (st.pendingTask) return;
    const now = playStateOf(a);
    if (now === 'finished' && st.finishedState === 'pending' && (was !== 'finished' || !st.seenFinished)) finishNotification(a);
    st.seenFinished = now === 'finished' && st.finishedState !== 'pending';
    if (now !== 'finished' && st.finishedState === 'resolved') newFinished(a);
    const runs = now === 'running';
    if (runs !== cssTicking.has(a)) { if (runs) cssTicking.add(a); else cssTicking.delete(a); refreshActive(); }
  }
  // A script controls a CSS animation the engine has not started yet: it
  // continues as a pending play of the script's.
  function cssAdopt(a) {
    const st = a[S];
    if (!st.cssPending) return;
    st.cssPending = false;
    if (!st.pendingTask) setPending(a, 'play');
  }
  function cssPush(a) {
    const st = a[S];
    if (!cssAnims.has(st.cssId)) return;
    N.cssAnimationSet(st.cssId, st.startTime, st.holdTime, st.rate);
    if (st.pendingTask) pendingSet.add(a);
    refreshActive();
  }
  // Read the engine's state before every script access.
  for (const C of [CSSAnimation, CSSTransition]) {
    const P = C.prototype;
    for (const k of ['currentTime', 'startTime', 'playbackRate', 'playState', 'pending', 'replaceState', 'ready', 'finished', 'overallProgress']) {
      const d = Object.getOwnPropertyDescriptor(Animation.prototype, k);
      const desc = { configurable: true, enumerable: true, get() { cssRefresh(this); return d.get.call(this); } };
      if (d.set) desc.set = function (v) { cssRefresh(this); cssAdopt(this); d.set.call(this, v); };
      Object.defineProperty(P, k, desc);
    }
    // Detaching the timeline makes the engine's animation idle.
    const td = Object.getOwnPropertyDescriptor(Animation.prototype, 'timeline');
    Object.defineProperty(P, 'timeline', {
      configurable: true, enumerable: true,
      get() { return td.get.call(this); },
      set(v) {
        cssRefresh(this); cssAdopt(this);
        td.set.call(this, v);
        const st = this[S];
        if (!cssAnims.has(st.cssId)) return;
        if (st.timeline === null) { N.cssAnimationSet(st.cssId, null, null, st.rate); refreshActive(); } else cssPush(this);
      },
    });
    for (const k of ['play', 'pause', 'finish', 'cancel', 'reverse', 'updatePlaybackRate']) {
      const f = Animation.prototype[k];
      hidden(P, k, { [k](...args) { cssRefresh(this); cssAdopt(this); return f.apply(this, args); } }[k]);
    }
  }
  // Engine CSS animations / transitions of the main document, as objects.
  function cssList() {
    const infos = N.cssAnimations();
    if (!infos || !infos.length) return [];
    return infos.map(cssObject);
  }

  // ------------------------------------------------------ Element.animate
  const E = g.Element;
  hidden(E.prototype, 'animate', function animate(keyframes, options = undefined) {
    if (!(this instanceof E)) throw new TypeError('Illegal invocation');
    const effect = new KeyframeEffect(this, keyframes, options);
    let timeline = docTimeline;
    if (options !== null && typeof options === 'object' && options.timeline !== undefined) timeline = options.timeline;
    const a = new Animation(effect, timeline);
    if (options !== null && typeof options === 'object' && options.id !== undefined) a.id = options.id;
    if (options !== null && typeof options === 'object') {
      if (options.rangeStart !== undefined) a.rangeStart = options.rangeStart;
      if (options.rangeEnd !== undefined) a.rangeEnd = options.rangeEnd;
    }
    a.play();
    return a;
  });
  // Composite order: transitions, CSS animations (by owning element in tree
  // order; an element before its ::marker, ::before, other pseudo-elements,
  // ::after and children), then script animations (creation order).
  const pseudoRank = (p) => (p === null ? 0 : p === '::marker' ? 1 : p === '::before' ? 2 : p === '::after' ? 4 : 3);
  function treeCmp(x, y) {
    if (x === y) return 0;
    return x.compareDocumentPosition(y) & 4 ? -1 : 1;
  }
  function collect(pred) {
    const css = cssList().filter((a) => {
      const t = a[S].info.target;
      return t && pred(t, a[S].info.pseudo) && playStateOf(a) !== 'idle' && relevant(a);
    });
    css.sort((x, y) => {
      const kx = x instanceof CSSTransition ? 0 : 1, ky = y instanceof CSSTransition ? 0 : 1;
      if (kx !== ky) return kx - ky;
      const c = treeCmp(x[S].info.target, y[S].info.target);
      if (c) return c;
      const px = x[S].info.pseudo, py = y[S].info.pseudo;
      if (px !== py) return pseudoRank(px) - pseudoRank(py) || (px < py ? -1 : 1);
      const o = x[S].info.order - y[S].info.order;
      if (o || kx === 1) return o;
      // Transitions of one style change: by property name.
      return x[S].name < y[S].name ? -1 : x[S].name > y[S].name ? 1 : 0;
    });
    const script = Array.from(known).filter((a) => {
      const e = a[S].effect;
      return e && e[S].target && a[S].replaceState !== 'removed' && pred(e[S].target, e[S].pseudo) && relevant(a);
    }).sort((x, y) => x[S].seq - y[S].seq);
    return css.concat(script);
  }
  hidden(E.prototype, 'getAnimations', function getAnimations(options = undefined) {
    if (!(this instanceof E)) throw new TypeError('Illegal invocation');
    const subtree = !!(options && options.subtree);
    let pseudo = null;
    if (options && options.pseudoElement !== undefined && options.pseudoElement !== null) {
      // Any well-formed pseudo-element selector (animatable or not).
      let v = String(options.pseudoElement).toLowerCase();
      if (v === ':before' || v === ':after' || v === ':first-line' || v === ':first-letter') v = ':' + v;
      if (!/^::[a-z][a-z0-9-]*(\(.+\))?$/.test(v)) throw domError(`Failed to execute 'getAnimations' on 'Element': '${options.pseudoElement}' is not a valid pseudo-element selector.`, 'SyntaxError');
      pseudo = v;
    }
    if (pseudo !== null) return collect((t, p) => p === pseudo && t === this);
    return collect((t, p) => (t === this && p === null) || (subtree && (t === this || this.contains(t))));
  });
  hidden(g.Document.prototype, 'getAnimations', function getAnimations() {
    if (!(this instanceof g.Document)) throw new TypeError('Illegal invocation');
    return collect((t) => t.isConnected && t.ownerDocument === this && t.getRootNode() === this);
  });
  if (g.ShadowRoot) hidden(g.ShadowRoot.prototype, 'getAnimations', function getAnimations() { if (!(this instanceof g.ShadowRoot)) throw new TypeError('Illegal invocation'); return collect((t) => t.getRootNode() === this); });
  Object.defineProperty(g.Document.prototype, 'timeline', Object.assign(Object.getOwnPropertyDescriptor({ get timeline() { if (!(this instanceof g.Document)) throw new TypeError('Illegal invocation'); return docTimeline; } }, 'timeline'), { configurable: true, enumerable: true }));

  define('AnimationTimeline', AnimationTimeline);
  define('ScrollTimeline', ScrollTimeline);
  define('ViewTimeline', ViewTimeline);
  define('DocumentTimeline', DocumentTimeline);
  define('AnimationEffect', AnimationEffect);
  define('KeyframeEffect', KeyframeEffect);
  define('Animation', Animation);
  define('CSSAnimation', CSSAnimation);
  define('CSSTransition', CSSTransition);
  // An animation of a shadow-tree element's CSS animation projected onto a
  // pseudo-element host (CSS Animations 2): mirrors its source animation.
  const SHADOW_SRC = Symbol('shadowAnimation');
  class ShadowAnimation extends Animation {
    constructor(source, newTarget) {
      if (!(source instanceof Animation)) throw new TypeError("Failed to construct 'ShadowAnimation': parameter 1 is not of type 'Animation'.");
      super(null, source.timeline);
      Object.defineProperty(this, SHADOW_SRC, { value: { source, target: newTarget } });
    }
    get sourceAnimation() { return this[SHADOW_SRC].source; }
  }
  Object.defineProperty(ShadowAnimation.prototype, Symbol.toStringTag, { value: 'ShadowAnimation', configurable: true });
  define('ShadowAnimation', ShadowAnimation);
  define('AnimationPlaybackEvent', AnimationPlaybackEvent);
})();
