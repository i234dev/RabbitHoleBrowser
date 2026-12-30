// CSS Font Loading: FontFace (URL or binary sources, load(), status,
// descriptors), FontFaceSet (document.fonts: setlike, load(), check(),
// ready, loading events), FontFaceSetLoadEvent, FontFaceFeatures /
// FontFaceVariations / FontFaceVariationAxis / FontFacePalettes /
// FontFacePalette. Faces added to document.fonts become @font-face rules
// for the style engine.
(function () {
  'use strict';
  // A canonical array index string ("0", "17"; not "01"): a char loop,
  // not a regular expression (proxy traps run on every property access).
  const isIndexKey = (k) => {
    if (typeof k !== 'string' || k.length === 0 || k.length > 10 || (k.length > 1 && k.charCodeAt(0) === 48)) return false;
    for (let i = 0; i < k.length; i++) { const c = k.charCodeAt(i); if (c < 48 || c > 57) return false; }
    return true;
  };
  // Only ASCII digits (leading zeros allowed).
  const isDigits = (k) => {
    if (typeof k !== 'string' || k.length === 0) return false;
    for (let i = 0; i < k.length; i++) { const c = k.charCodeAt(i); if (c < 48 || c > 57) return false; }
    return true;
  };
  // The engine's own timers, bound now: internal tasks (port messages,
  // idle callbacks, observer deliveries, ...) must not go through a page's
  // replacement of these globals, which may wrap, delay or drop them.
  const { setTimeout, clearTimeout, setInterval, clearInterval, requestAnimationFrame, cancelAnimationFrame, queueMicrotask } = globalThis;
  const g = globalThis;
  const N = g.__rhNative;
  const define = (name, value) => Object.defineProperty(g, name, { value, writable: true, configurable: true });
  const hidden = (o, k, v) => Object.defineProperty(o, k, { value: v, writable: true, configurable: true });
  const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const S = Symbol('fonts');
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const domError = (msg, name) => new g.DOMException(msg, name);
  const make = (C, st) => { const o = Object.create(C.prototype); hidden(o, S, st); return o; };

  const DESCRIPTORS = { style: 'normal', weight: 'normal', stretch: 'normal', width: 'normal', variant: 'normal', variations: 'normal', unicodeRange: 'U+0-10FFFF', featureSettings: 'normal', variationSettings: 'normal', display: 'auto', ascentOverride: 'normal', descentOverride: 'normal', lineGapOverride: 'normal', sizeAdjust: '100%' };
  // The @font-face descriptor each attribute stands for.
  const CSS_NAME = { style: 'font-style', weight: 'font-weight', stretch: 'font-stretch', width: 'font-stretch', variant: 'font-variant', variations: 'font-variation-settings', variationSettings: 'font-variation-settings', featureSettings: 'font-feature-settings', unicodeRange: 'unicode-range', display: 'font-display', ascentOverride: 'ascent-override', descentOverride: 'descent-override', lineGapOverride: 'line-gap-override', sizeAdjust: 'size-adjust' };
  // Attributes that share one descriptor.
  const ALIASES = { stretch: ['stretch', 'width'], width: ['stretch', 'width'], variations: ['variations', 'variationSettings'], variationSettings: ['variations', 'variationSettings'] };
  const canon = (key, value) => N.cssomFontFaceDescriptor(CSS_NAME[key], String(value));
  const b64 = (bytes) => { let s = ''; for (let i = 0; i < bytes.length; i += 8192) s += String.fromCharCode.apply(null, bytes.subarray(i, i + 8192)); return g.btoa(s); };
  const brand = (o, C, what) => { if (o === null || typeof o !== 'object' || !(o instanceof C) || !o[S]) throw new TypeError(`Illegal invocation${what ? ' (' + what + ')' : ''}`); return o[S]; };
  const needArgs = (args, n, name, iface) => { if (args.length < n) throw new TypeError(`Failed to execute '${name}' on '${iface}': ${n} argument${n === 1 ? '' : 's'} required, but only ${args.length} present.`); };
  const named = (name, fn) => { Object.defineProperty(fn, 'name', { value: name, configurable: true }); return fn; };
  class FontFaceFeatures { constructor() { ILLEGAL(); } }
  class FontFaceVariationAxis {
    constructor() { ILLEGAL(); }
    get name() { return brand(this, FontFaceVariationAxis).name; }
    get axisTag() { return brand(this, FontFaceVariationAxis).tag; }
    get minimumValue() { return brand(this, FontFaceVariationAxis).min; }
    get maximumValue() { return brand(this, FontFaceVariationAxis).max; }
    get defaultValue() { return brand(this, FontFaceVariationAxis).def; }
  }
  class FontFaceVariations {
    constructor() { ILLEGAL(); }
    get size() { brand(this, FontFaceVariations); return 0; }
    has() { brand(this, FontFaceVariations); return false; }
    forEach(callback) { brand(this, FontFaceVariations); if (typeof callback !== 'function') throw new TypeError('The callback provided as parameter 1 is not a function.'); }
    entries() { brand(this, FontFaceVariations); return [][Symbol.iterator](); }
    keys() { brand(this, FontFaceVariations); return [][Symbol.iterator](); }
    values() { brand(this, FontFaceVariations); return [][Symbol.iterator](); }
    [Symbol.iterator]() { brand(this, FontFaceVariations); return [][Symbol.iterator](); }
  }
  // Array-like iterable interfaces (no palettes come from the font backend).
  class FontFacePalette {
    constructor() { ILLEGAL(); }
    get length() { brand(this, FontFacePalette); return 0; }
    get usableWithLightBackground() { brand(this, FontFacePalette); return true; }
    get usableWithDarkBackground() { brand(this, FontFacePalette); return true; }
  }
  class FontFacePalettes { constructor() { ILLEGAL(); } get length() { brand(this, FontFacePalettes); return 0; } }
  for (const C of [FontFacePalette, FontFacePalettes]) {
    for (const k of ['entries', 'keys', 'values', 'forEach']) Object.defineProperty(C.prototype, k, { value: Array.prototype[k], writable: true, configurable: true, enumerable: true });
    Object.defineProperty(C.prototype, Symbol.iterator, { value: Array.prototype.values, writable: true, configurable: true });
  }
  for (const [C, n] of [[FontFaceFeatures, 'FontFaceFeatures'], [FontFaceVariationAxis, 'FontFaceVariationAxis'], [FontFaceVariations, 'FontFaceVariations'], [FontFacePalette, 'FontFacePalette'], [FontFacePalettes, 'FontFacePalettes']]) { tag(C, n); define(n, C); }

  // The name of a family as FontFace.family reports it: an identifier
  // sequence or string that reads back as written, else a quoted string.
  const quoteName = (s) => `"${s.replace(/\\/g, '\\\\').replace(/"/g, '\\"')}"`;
  const familyValue = (text) => {
    const t = text.trim();
    const c = N.cssomFontFaceDescriptor('font-family', t);
    if (c === null) return quoteName(text);
    if (/^["']/.test(t)) return c;
    return c === text ? c : quoteName(text);
  };
  // A family without the quotes of its serialization.
  const bare = (family) => (/^"(.*)"$/s.test(family) ? family.slice(1, -1).replace(/\\(.)/g, '$1') : family);
  const SUPPORTED_FORMATS = new Set(['woff', 'woff2', 'truetype', 'opentype', 'collection', 'woff-variations', 'woff2-variations', 'truetype-variations', 'opentype-variations']);
  const UNSUPPORTED_TECH = new Set(['features-aat', 'features-graphite', 'color-svg', 'incremental']);
  // The entries of a canonical `src` value: [{url|local, format, tech}].
  function srcEntries(text) {
    const out = [];
    const re = /(url\("(?:[^"\\]|\\.)*"\)|local\((?:"(?:[^"\\]|\\.)*"|[^)]*)\))(?:\s+format\(("(?:[^"\\]|\\.)*"|[^)]*)\))?(?:\s+tech\(([^)]*)\))?/g;
    let m;
    while ((m = re.exec(text))) {
      const e = { format: m[2] ? m[2].replace(/^"|"$/g, '').toLowerCase() : null, tech: m[3] ? m[3].split(/,\s*/) : [] };
      if (m[1].startsWith('url(')) e.url = m[1].slice(5, -2).replace(/\\(.)/g, '$1'); else e.local = m[1].slice(6, -1);
      out.push(e);
    }
    return out;
  }
  const usable = (e) => (!e.format || SUPPORTED_FORMATS.has(e.format)) && !e.tech.some((t) => UNSUPPORTED_TECH.has(t));
  const isFontData = (b) => b.length >= 4 && (['\0\x01\0\0', 'OTTO', 'true', 'ttcf', 'wOFF', 'wOF2'].includes(String.fromCharCode(b[0], b[1], b[2], b[3])));
  const failFace = (st, message) => { st.status = 'error'; st.reject(domError(message, 'SyntaxError')); };

  class FontFace {
    constructor(family, source, descriptors = {}) {
      needArgs(arguments, 2, 'FontFace', 'FontFace');
      if (descriptors === null || (typeof descriptors !== 'object' && typeof descriptors !== 'function')) throw new TypeError("Failed to construct 'FontFace': The provided value is not of type 'FontFaceDescriptors'.");
      const f = Object.create(new.target ? new.target.prototype : FontFace.prototype);
      const st = Object.assign({ face: true, family: familyValue(String(family)), status: 'unloaded', source: null, binary: null, cssUrl: null, local: false }, DESCRIPTORS);
      hidden(f, S, st);
      st.loaded = new Promise((res, rej) => { st.resolve = res; st.reject = rej; });
      st.loaded.catch(() => {});
      // Descriptors: every one is read; an invalid one fails the face.
      let bad = null;
      for (const k of Object.keys(DESCRIPTORS)) {
        if (descriptors[k] === undefined) continue;
        const c = canon(k, descriptors[k]);
        if (c === null) { bad ||= k; continue; }
        if (k === 'width') continue;
        for (const a of ALIASES[k] || [k]) st[a] = c;
      }
      if (descriptors.width !== undefined) {
        const c = canon('width', descriptors.width);
        if (c !== null) st.stretch = st.width = c;
      }
      if (typeof source === 'string') {
        st.source = source;
        const canonical = N.cssomFontFaceDescriptor('src', source);
        const entries = canonical === null ? [] : srcEntries(canonical).filter((e) => e.url === undefined || usable(e));
        if (canonical === null || !entries.length) failFace(st, `Failed to construct 'FontFace': The source provided ('${source}') could not be parsed as a value list.`);
        else {
          const use = entries.find((e) => e.url !== undefined && usable(e));
          if (use) st.cssUrl = new URL(use.url, g.document ? g.document.baseURI : g.location.href).href;
          else st.local = true;
          if (bad) failFace(st, `Failed to construct 'FontFace': Failed to set '${bad}' descriptor.`);
        }
      } else if (N.isArrayBuffer(source) || ArrayBuffer.isView(source)) {
        const bytes = N.isArrayBuffer(source) ? new Uint8Array(source) : new Uint8Array(source.buffer, source.byteOffset, source.byteLength);
        st.binary = bytes.slice();
        if (bad) failFace(st, `Failed to construct 'FontFace': Failed to set '${bad}' descriptor.`);
        else {
          st.cssUrl = 'data:font/ttf;base64,' + b64(st.binary);
          st.status = 'loading';
          Promise.resolve().then(() => {
            if (!isFontData(st.binary)) { failFace(st, 'A FontFace could not be created from the data provided.'); loadedOne(f, false); return; }
            st.status = 'loaded'; st.resolve(f);
          });
        }
      } else throw new TypeError("Failed to construct 'FontFace': The provided value is not of type '(ArrayBuffer or ArrayBufferView or CSSOMString)'.");
      return f;
    }
    get family() { return brand(this, FontFace).family; }
    set family(v) { brand(this, FontFace).family = familyValue(String(v)); syncFaces(); }
    get status() { return brand(this, FontFace).status; }
    get loaded() { try { return brand(this, FontFace).loaded; } catch (e) { return Promise.reject(e); } }
    get features() { brand(this, FontFace); return make(FontFaceFeatures, {}); }
    get variationAxes() { brand(this, FontFace); return Object.freeze([]); }
    get palettes() { brand(this, FontFace); return make(FontFacePalettes, {}); }
    load() {
      let st;
      try { st = brand(this, FontFace); } catch (e) { return Promise.reject(e); }
      if (st.status !== 'unloaded') return st.loaded;
      st.status = 'loading';
      if (fontSet && fontSet[S].faces.has(this)) {
        setLoading();
        N.loadFontFamilies([bare(st.family)]);
      }
      if (st.css) {
        settleCss(this);
        return st.loaded;
      }
      if (!st.cssUrl) {
        // local() sources only: no installed font is matched.
        Promise.resolve().then(() => {
          st.status = 'error';
          st.reject(domError('A network error occurred.', 'NetworkError'));
          loadedOne(this, false);
        });
        return st.loaded;
      }
      N.fetchFont(st.cssUrl).then((r) => { if (!r.ok) throw new Error(String(r.status)); return r.arrayBuffer(); }).then((buf) => {
        // Workers have no style engine: the face is given to the canvas
        // text renderer directly.
        if (!g.document) { st.binary = new Uint8Array(buf); registerWorkerFace(this); return; }
        if (fontSet && fontSet[S].faces.has(this)) return engineIdle();
      }).then(() => {
        st.status = 'loaded';
        st.resolve(this);
        loadedOne(this, true);
      }, () => {
        st.status = 'error';
        st.reject(domError('A network error occurred.', 'NetworkError'));
        loadedOne(this, false);
      });
      return st.loaded;
    }
  }
  for (const k of Object.keys(DESCRIPTORS)) {
    Object.defineProperty(FontFace.prototype, k, {
      get: named(`get ${k}`, function () { return brand(this, FontFace)[k]; }),
      set: named(`set ${k}`, function (v) {
        const st = brand(this, FontFace);
        const c = canon(k, v);
        if (c === null) throw domError(`Failed to set the '${k}' property on 'FontFace': Failed to set '${v}' as a property value.`, 'SyntaxError');
        for (const a of ALIASES[k] || [k]) st[a] = c;
        syncFaces();
      }),
      configurable: true,
      enumerable: true,
    });
  }
  tag(FontFace, 'FontFace');

  class FontFaceSetLoadEvent extends g.Event {
    constructor(type, init = {}) { super(type, init); hidden(this, S, { fontfaces: Object.freeze(Array.from(init.fontfaces || [])) }); }
    get fontfaces() { return this[S].fontfaces; }
  }
  tag(FontFaceSetLoadEvent, 'FontFaceSetLoadEvent');

  // ----------------------------------------------------------- FontFaceSet
  const setOf = (o) => brand(o, FontFaceSet);
  class FontFaceSet extends g.EventTarget {
    // Not constructible (CSS Font Loading: document.fonts and
    // WorkerGlobalScope.fonts are the only sets).
    constructor() { throw new TypeError("Failed to construct 'FontFaceSet': Illegal constructor"); }
    get size() { const st = setOf(this); refreshCss(); return st.faces.size; }
    get status() { return setOf(this).status; }
    get ready() {
      let st;
      try { st = setOf(this); } catch (e) { return Promise.reject(e); }
      refreshCss(false);
      // Fonts the engine still loads in the background count as loading.
      if (N.fontLoadsPending && (N.flushStyles && N.flushStyles(), N.fontLoadsPending())) return Promise.all([st.ready, engineIdle()]).then(() => this);
      return st.ready;
    }
    add(f) {
      const st = setOf(this);
      needArgs(arguments, 1, 'add', 'FontFaceSet');
      if (!(f instanceof FontFace)) throw new TypeError("Failed to execute 'add' on 'FontFaceSet': parameter 1 is not of type 'FontFace'.");
      if (f[S].status === 'error' && !st.faces.has(f)) throw domError("Failed to execute 'add' on 'FontFaceSet': Cannot add a FontFace whose load failed.", 'InvalidModificationError');
      refreshCss();
      st.faces.add(f); if (f[S].status === 'loading') setLoading(); syncFaces();
      // A face with only local() sources is tried at once (no page text decides).
      if (f[S].local && f[S].status === 'unloaded') Promise.resolve().then(() => { if (f[S].status === 'unloaded') f.load(); });
      return this;
    }
    // CSS-connected faces belong to their @font-face rules (CSS Font
    // Loading §2.2): delete() and clear() leave them in place.
    delete(f) { const st = setOf(this); needArgs(arguments, 1, 'delete', 'FontFaceSet'); refreshCss(); if (f instanceof FontFace && f[S].css) return false; const r = st.faces.delete(f); syncFaces(); return r; }
    clear() { const st = setOf(this); refreshCss(); for (const f of Array.from(st.faces)) if (!f[S].css) st.faces.delete(f); syncFaces(); }
    has(f) { const st = setOf(this); needArgs(arguments, 1, 'has', 'FontFaceSet'); refreshCss(); return st.faces.has(f); }
    forEach(cb) {
      const st = setOf(this);
      needArgs(arguments, 1, 'forEach', 'FontFaceSet');
      if (typeof cb !== 'function') throw new TypeError("Failed to execute 'forEach' on 'FontFaceSet': The callback provided as parameter 1 is not a function.");
      refreshCss();
      for (const f of Array.from(st.faces)) cb.call(arguments[1], f, f, this);
    }
    entries() { const st = setOf(this); refreshCss(); return Array.from(st.faces, (f) => [f, f])[Symbol.iterator](); }
    keys() { const st = setOf(this); refreshCss(); return Array.from(st.faces)[Symbol.iterator](); }
    values() { const st = setOf(this); refreshCss(); return Array.from(st.faces)[Symbol.iterator](); }
    [Symbol.iterator]() { const st = setOf(this); refreshCss(); return Array.from(st.faces)[Symbol.iterator](); }
    load(font, text = ' ') {
      let st;
      try { st = setOf(this); needArgs(arguments, 1, 'load', 'FontFaceSet'); } catch (e) { return Promise.reject(e); }
      const families = parseFontFamilies(font);
      if (!families) return Promise.reject(domError(`Failed to execute 'load' on 'FontFaceSet': Could not resolve '${font}' as a font.`, 'SyntaxError'));
      // Rules inserted since the last style update take part.
      refreshCss();
      // The engine loads (and applies) the families' faces too.
      if (N.loadFontFamilies) N.loadFontFamilies(families);
      const matches = matching(this, families, text);
      return Promise.all(matches.map((f) => f.load())).then(engineIdle).then(() => matches);
    }
    check(font, text = ' ') {
      setOf(this);
      needArgs(arguments, 1, 'check', 'FontFaceSet');
      const families = parseFontFamilies(font);
      if (!families) throw domError(`Failed to execute 'check' on 'FontFaceSet': Could not resolve '${font}' as a font.`, 'SyntaxError');
      refreshCss();
      return matching(this, families, text).every((f) => f.status === 'loaded');
    }
  }
  tag(FontFaceSet, 'FontFaceSet');
  N.installHandlers(FontFaceSet.prototype, ['loading', 'loadingdone', 'loadingerror']);
  N.installHandlers(FontFaceSet.prototype, ['loading', 'loadingdone', 'loadingerror']);
  // Faces of the listed families whose unicode-range includes a character
  // of `text` (CSS Font Loading §2.5.1 "find the matching font faces").
  function matching(set, families, text) {
    const cps = Array.from(String(text), (c) => c.codePointAt(0));
    return Array.from(set[S].faces).filter((f) => {
      if (!families.includes(bare(f.family).toLowerCase())) return false;
      const ranges = parseRanges(f.unicodeRange);
      return !ranges || cps.some((c) => ranges.some(([lo, hi]) => c >= lo && c <= hi));
    });
  }
  function parseRanges(text) {
    const out = [];
    for (const part of String(text).split(',')) {
      const m = /^\s*u\+([0-9a-f?]{1,6})(?:-([0-9a-f]{1,6}))?\s*$/i.exec(part);
      if (!m) return null;
      const lo = parseInt(m[1].replace(/\?/g, '0'), 16);
      const hi = m[2] ? parseInt(m[2], 16) : parseInt(m[1].replace(/\?/g, 'f'), 16);
      out.push([lo, hi]);
    }
    return out;
  }
  // Resolves once the engine has no web font (or stylesheet) loading in the
  // background.
  function engineIdle() {
    return new Promise((res) => {
      const check = () => {
        if (N.flushStyles) N.flushStyles();
        if (!N.fontLoadsPending || !N.fontLoadsPending()) res();
        else N.afterNetwork(check);
      };
      check();
    });
  }
  // The document's @font-face rules as CSS-connected faces, listed first.
  // The set follows the style sheets: faces of removed rules leave it.
  const faceKey = (d) => [d.family, d.style, d.weight, d.stretch, d.unicodeRange, d.display].join('\u0001');
  function refreshCss(flush = true) {
    if (!fontSet || !N.cssFontFaces || !g.document) return;
    if (flush && N.flushStyles) N.flushStyles();
    const st = fontSet[S];
    const all = Array.from(st.faces);
    const pool = all.filter((f) => f[S].css);
    const own = all.filter((f) => !f[S].css);
    const next = [];
    // Faces the engine began to load unasked (still on their way at the
    // first paint).
    const started = [];
    for (const d of N.cssFontFaces()) {
      const key = faceKey(d);
      const at = pool.findIndex((f) => f[S].key === key);
      let f;
      if (at >= 0) {
        f = pool.splice(at, 1)[0];
        const fs = f[S];
        fs.engineLoaded = d.status === 'loaded';
        if (d.status === 'loaded' && fs.status !== 'loaded') { fs.status = 'loaded'; fs.resolve(f); }
      } else {
        f = Object.create(FontFace.prototype);
        const fs = Object.assign({}, DESCRIPTORS, { face: true, key, family: d.family, style: d.style, weight: d.weight, stretch: d.stretch, width: d.stretch, unicodeRange: d.unicodeRange, display: d.display, status: d.status, source: null, binary: null, cssUrl: null, hasUrl: d.hasUrl, engineLoaded: d.status === 'loaded', css: true });
        hidden(f, S, fs);
        fs.loaded = new Promise((res, rej) => { fs.resolve = res; fs.reject = rej; });
        fs.loaded.catch(() => {});
        if (d.status === 'loaded') fs.resolve(f);
      }
      if (d.status === 'loading' && (at < 0 || f[S].status === 'unloaded')) { f[S].status = 'loading'; started.push(f); }
      next.push(f);
    }
    const same = next.length + own.length === all.length && next.concat(own).every((f, i) => f === all[i]);
    if (!same) {
      st.faces.clear();
      for (const f of next) st.faces.add(f);
      for (const f of own) st.faces.add(f);
    }
    if (started.length) {
      setLoading();
      started.forEach(settleCss);
    }
  }
  function parseFontFamilies(font) {
    font = String(font);
    const names = N.cssomFontFamilies ? N.cssomFontFamilies(font) : null;
    return names ? names.map((n) => n.toLowerCase()) : null;
  }
  let fontSet = null;
  function setLoading() {
    const st = fontSet[S];
    if (st.status === 'loading') return;
    st.status = 'loading';
    st.ready = new Promise((res) => { st.readyResolve = res; });
    setTimeout(() => fontSet.dispatchEvent(new FontFaceSetLoadEvent('loading', { fontfaces: Array.from(st.faces).filter((f) => f.status === 'loading') })), 0);
  }
  // A style sheet's face is loaded by the engine, which alone knows its URL.
  function settleCss(face) {
    const st = face[S];
    (st.hasUrl ? engineIdle() : Promise.resolve()).then(() => {
      refreshCss();
      if (!st.engineLoaded) {
        st.status = 'error';
        st.reject(domError('A network error occurred.', 'NetworkError'));
      } else {
        st.status = 'loaded';
        st.resolve(face);
      }
      loadedOne(face, st.status === 'loaded');
    });
  }
  function loadedOne(face, ok) {
    if (!fontSet) return;
    const st = fontSet[S];
    // (A face whose rule went away while it loaded must not keep the set
    // loading.)
    if (st.faces.has(face)) (ok ? st.loadedFaces : st.failedFaces).push(face);
    else if (st.status !== 'loading') return;
    if (Array.from(st.faces).some((f) => f.status === 'loading')) return;
    st.status = 'loaded';
    const loaded = st.loadedFaces.splice(0), failed = st.failedFaces.splice(0);
    setTimeout(() => {
      fontSet.dispatchEvent(new FontFaceSetLoadEvent('loadingdone', { fontfaces: loaded }));
      if (failed.length) fontSet.dispatchEvent(new FontFaceSetLoadEvent('loadingerror', { fontfaces: failed }));
      if (st.readyResolve) { st.readyResolve(fontSet); st.readyResolve = null; }
    }, 0);
  }
  // A loaded face of a worker's FontFaceSet, for OffscreenCanvas text.
  function registerWorkerFace(face) {
    const st = face[S];
    if (!st.binary || st.registered || !N.canvasAddFont) return;
    st.registered = true;
    const w = isDigits(st.weight) ? +st.weight : st.weight === 'bold' ? 700 : 400;
    N.canvasAddFont(bare(st.family), w, st.style === 'italic' || st.style === 'oblique', st.binary);
  }
  // Script-added faces as @font-face rules for the style engine.
  function syncFaces() {
    if (!fontSet) return;
    if (!g.document) {
      for (const f of fontSet[S].faces) if (f[S].status === 'loaded') registerWorkerFace(f);
      return;
    }
    const rules = [];
    for (const f of fontSet[S].faces) {
      const st = f[S];
      if (!st.cssUrl || st.css) continue;
      rules.push(`@font-face { font-family: ${JSON.stringify(bare(st.family))}; src: url(${JSON.stringify(st.cssUrl)}); font-style: ${st.style}; font-weight: ${st.weight}; font-display: ${st.display}; }`);
    }
    N.setScriptFontFaces(rules.join('\n'));
  }
  fontSet = Object.create(FontFaceSet.prototype);
  hidden(fontSet, S, { faces: new Set(), status: 'loaded', loading: new Set(), loadedFaces: [], failedFaces: [], ready: Promise.resolve(null) });
  fontSet[S].ready = Promise.resolve(fontSet);
  Object.defineProperty(g.Document.prototype, 'fonts', { get() { if (!(this instanceof g.Document)) throw new TypeError('Illegal invocation'); refreshCss(false); return fontSet; }, configurable: true, enumerable: true });
  // WorkerGlobalScope.fonts (installed by worker.js).
  hidden(N, 'workerFontSet', fontSet);
  define('FontFace', FontFace);
  define('FontFaceSet', FontFaceSet);
  define('FontFaceSetLoadEvent', FontFaceSetLoadEvent);
})();
