// HTML Standard surface implemented in JavaScript on top of the native DOM:
// content-attribute reflection (generated table), event handler
// attributes, HTML insertion methods, forms (constraint validation,
// collections), tables, media elements, templates, DOMStringMap, misc.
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
  const S = Symbol('html');
  const SD = Symbol('defaultValue'), SRV = Symbol('returnValue');
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const domError = (msg, name) => new g.DOMException(msg, name);
  // Define accessors / methods only where the native bindings lack them.
  const named = N.named;
  const acc = (C, name, get, set) => {
    if (!C || Object.prototype.hasOwnProperty.call(C.prototype, name)) return;
    Object.defineProperty(C.prototype, name, { get: get && globalThis.__rhNative.branded(C, get, 'get', name), set: set && globalThis.__rhNative.branded(C, set, 'set', name), configurable: true, enumerable: true });
  };
  const method = (C, name, fn, force) => {
    if (!C || (!force && Object.prototype.hasOwnProperty.call(C.prototype, name))) return;
    Object.defineProperty(C.prototype, name, { value: named(fn, name), writable: true, configurable: true });
  };
  const resolveURL = (v, base) => { try { return new URL(v, base).href; } catch (e) { return String(v); } };

  // ---------------------------------------------------------- reflection

  const table = g.__rhReflectTable || {};
  delete g.__rhReflectTable;
  const MIXINS = {
    HTMLOrSVGOrMathMLElement: ['HTMLElement', 'SVGElement', 'MathMLElement'],
    ARIAMixin: ['Element'],
    HTMLHyperlinkElementUtils: ['HTMLAnchorElement', 'HTMLAreaElement'],
    PopoverInvokerElement: ['HTMLButtonElement', 'HTMLInputElement'],
    SVGURIReference: [],
  };
  const makeTokenList = N.tokenList;
  function reflector(attr, kind, dflt) {
    switch (kind) {
      case 'b': return [function () { return this.hasAttribute(attr); }, function (v) { this.toggleAttribute(attr, !!v); }];
      case 'u': return [function () { const v = this.getAttribute(attr); return v === null ? '' : resolveURL(v, this.baseURI); }, function (v) { this.setAttribute(attr, v); }];
      case 'l': case 'nn': return [function () {
        const v = this.getAttribute(attr);
        const n = v === null ? NaN : parseInt(v, 10);
        if (Number.isNaN(n) || n < -2147483648 || n > 2147483647 || (kind === 'nn' && n < 0)) return dflt !== undefined ? +dflt : (kind === 'nn' ? -1 : 0);
        return n;
      }, function (v) {
        v = Number(v) | 0;
        if (kind === 'nn' && v < 0) throw domError(`The value provided (${v}) is negative.`, 'IndexSizeError');
        this.setAttribute(attr, String(v));
      }];
      case 'ul': case 'pos': return [function () {
        const v = this.getAttribute(attr);
        const n = v === null ? NaN : parseInt(v, 10);
        const min = kind === 'pos' ? 1 : 0;
        if (Number.isNaN(n) || n < min || n > 2147483647) return dflt !== undefined ? +dflt : min;
        return n;
      }, function (v) { v = Number(v) >>> 0; this.setAttribute(attr, String(v > 2147483647 ? (dflt !== undefined ? +dflt : 0) : v)); }];
      case 'd': return [function () { const n = parseFloat(this.getAttribute(attr)); return Number.isFinite(n) ? n : (dflt !== undefined ? +dflt : 0); }, function (v) { this.setAttribute(attr, String(+v)); }];
      case 't': return [function () { return makeTokenList(this, attr); }, function (v) { this.setAttribute(attr, v); }];
      default: return [function () { const v = this.getAttribute(attr); return v === null ? (dflt !== undefined ? String(dflt).replace(/^"|"$/g, '') : '') : v; }, function (v) { this.setAttribute(attr, v); }];
    }
  }
  for (const [iface, entries] of Object.entries(table)) {
    const targets = MIXINS[iface] || [iface];
    for (const t of targets) {
      const C = g[t];
      if (!C) continue;
      for (const [prop, attr, kind, dflt] of entries) {
        if (prop in C.prototype) continue;
        // The native reflection algorithms cover every kind but token lists.
        if (kind !== 't' && N.reflect(C.prototype, prop, attr, kind, dflt)) continue;
        const [get, set] = reflector(attr, kind, dflt);
        acc(C, prop, get, set);
      }
    }
  }

  // --------------------------------------------- event handler attributes

  const GLOBAL_HANDLERS = ['abort', 'auxclick', 'beforeinput', 'beforematch', 'beforetoggle', 'blur', 'cancel', 'canplay', 'canplaythrough', 'change', 'click', 'close', 'command', 'contextlost', 'contextmenu', 'contextrestored', 'copy', 'cuechange', 'cut', 'dblclick', 'drag', 'dragend', 'dragenter', 'dragleave', 'dragover', 'dragstart', 'drop', 'durationchange', 'emptied', 'ended', 'error', 'focus', 'formdata', 'input', 'invalid', 'keydown', 'keypress', 'keyup', 'load', 'loadeddata', 'loadedmetadata', 'loadstart', 'mousedown', 'mouseenter', 'mouseleave', 'mousemove', 'mouseout', 'mouseover', 'mouseup', 'paste', 'pause', 'play', 'playing', 'progress', 'ratechange', 'reset', 'resize', 'scroll', 'scrollend', 'securitypolicyviolation', 'seeked', 'seeking', 'select', 'slotchange', 'stalled', 'submit', 'suspend', 'timeupdate', 'toggle', 'volumechange', 'waiting', 'webkitanimationend', 'webkitanimationiteration', 'webkitanimationstart', 'webkittransitionend', 'wheel',
    'animationstart', 'animationend', 'animationiteration', 'animationcancel', 'transitionstart', 'transitionend', 'transitionrun', 'transitioncancel', 'pointerdown', 'pointerup', 'pointermove', 'pointerover', 'pointerout', 'pointerenter', 'pointerleave', 'pointercancel', 'pointerrawupdate', 'gotpointercapture', 'lostpointercapture', 'touchstart', 'touchend', 'touchmove', 'touchcancel', 'selectstart', 'selectionchange', 'focusin', 'focusout', 'compositionstart', 'compositionupdate', 'compositionend', 'search', 'fullscreenchange', 'fullscreenerror'];
  const WINDOW_HANDLERS = ['afterprint', 'beforeprint', 'beforeunload', 'hashchange', 'languagechange', 'message', 'messageerror', 'offline', 'online', 'pagehide', 'pagereveal', 'pageshow', 'pageswap', 'popstate', 'rejectionhandled', 'storage', 'unhandledrejection', 'unload', 'devicemotion', 'deviceorientation', 'deviceorientationabsolute', 'orientationchange', 'gamepadconnected', 'gamepaddisconnected'];
  const missing = (C, names) => names.filter((n) => !Object.prototype.hasOwnProperty.call(C.prototype, 'on' + n));
  for (const C of [g.HTMLElement, g.SVGElement, g.Document, g.Window, g.MathMLElement].filter(Boolean)) {
    const target = C === g.Window ? g : C.prototype;
    const names = (C === g.Window ? GLOBAL_HANDLERS.concat(WINDOW_HANDLERS) : GLOBAL_HANDLERS).filter((n) => !Object.prototype.hasOwnProperty.call(target, 'on' + n) && !(C !== g.Window && Object.prototype.hasOwnProperty.call(g.Element.prototype, 'on' + n)));
    if (names.length) N.installHandlers(target, names);
  }
  if (g.HTMLBodyElement) {
    // <body>/<frameset> forward window handlers.
    for (const C of [g.HTMLBodyElement, g.HTMLFrameSetElement].filter(Boolean)) {
      for (const n of WINDOW_HANDLERS.concat(['blur', 'error', 'focus', 'load', 'resize', 'scroll'])) {
        if (Object.prototype.hasOwnProperty.call(C.prototype, 'on' + n)) continue;
        Object.defineProperty(C.prototype, 'on' + n, { get: N.branded(C, function () { return g['on' + n]; }, 'get', 'on' + n), set: N.branded(C, function (v) { g['on' + n] = v; }, 'set', 'on' + n), configurable: true, enumerable: true });
      }
    }
  }

  // ----------------------------------------------- HTML insertion methods

  function fragmentFor(context, html) {
    const t = document.createElement('template');
    t.innerHTML = String(html);
    return document.importNode(t.content, true);
  }
  const E = g.Element, CD = g.CharacterData, SR = g.ShadowRoot, DF = g.DocumentFragment;
  function insertMethod(pos, safe, declarative = false) {
    return function(html, opts = undefined) {
      if (!arguments.length) throw new TypeError('HTML markup is required');
      parseHTMLInto(this, pos, safe, html, opts, declarative);
    };
  }
  for (const C of [E, SR]) {
    // setHTML / setHTMLUnsafe: the children replaced by the markup parsed
    // with declarative shadow roots allowed.
    method(C, 'setHTMLUnsafe', insertMethod('html', false, true));
    method(C, 'setHTML', insertMethod('html', true, true));
    method(C, 'getHTML', function (opts = undefined) {
      if (!opts || !opts.serializableShadowRoots) return this.innerHTML;
      return this.innerHTML;
    });
    for (const [name, pos] of [['appendHTML', 'append'], ['prependHTML', 'prepend']]) {
      method(C, name + 'Unsafe', insertMethod(pos, false));
      method(C, name, insertMethod(pos, true));
    }
  }
  for (const C of [E, CD]) {
    for (const [name, pos] of [['beforeHTML', 'before'], ['afterHTML', 'after'], ['replaceWithHTML', 'replaceWith']]) {
      method(C, name + 'Unsafe', insertMethod(pos, false));
      method(C, name, insertMethod(pos, true));
    }
  }
  // {append,prepend,before,after,replaceWith}HTML{,Unsafe}(html, options):
  // the streaming parser fed all at once. Positional methods on a node
  // without a parent do nothing; a Document, plain DocumentFragment or
  // <html> parent is a HierarchyRequestError.
  function parseHTMLInto(node, pos, safe, html, opts, dsd) {
    if (opts !== undefined && opts !== null && typeof opts !== 'object') throw new TypeError('The options argument must be an object.');
    const positional = pos === 'before' || pos === 'after' || pos === 'replaceWith';
    if (positional) {
      const p = node.parentNode;
      if (!p) return;
      if (p.nodeType === 1 && p.namespaceURI === 'http://www.w3.org/1999/xhtml' && (p.localName === 'html' || p.localName === 'template')) {
        throw domError("Failed to execute: the parent is an html or template element.", 'HierarchyRequestError');
      }
    } else if (pos !== 'html' && isHTMLRoot(node)) {
      throw domError("Failed to execute: cannot insert HTML into an html element.", 'HierarchyRequestError');
    }
    // The safe methods never put markup into a script element.
    if (safe && isScriptEl(positional ? node.parentNode : node)) return;
    let markup;
    if (safe) {
      markup = String(html);
    } else {
      const iface = positional ? 'Node' : (g.ShadowRoot && node instanceof g.ShadowRoot ? 'ShadowRoot' : 'Element');
      const r = g.__rhTrustedHTMLSink(html, opts, pos === 'html' ? `${iface} setHTMLUnsafe` : `${iface} ${pos}HTMLUnsafe`);
      markup = r.html;
      opts = r.options;
    }
    const runScripts = !safe && !!(opts && opts.runScripts);
    N.streamOpen(node, pos, { check: true });
    const cfg = streamSanitizerConfig(opts, safe);
    if (pos === 'html') {
      N.setFragmentHTML(node,markup,runScripts,cfg ? elements => sanitizeCreated(elements,cfg,safe) : null);
      return;
    }
    const h = N.streamOpen(node, pos, { runScripts, dsd: !!dsd });
    sanitizeCreated(N.streamWrite(h, markup), cfg, safe);
    sanitizeCreated(N.streamClose(h), cfg, safe);
  }
  void DF;

  // ------------------------------------------- HTML streaming methods
  // stream{,Append,Prepend,Before,After,ReplaceWith}HTML{,Unsafe}(options):
  // a WritableStream of strings parsed straight into the live tree by a
  // streaming fragment parser (__rhNative.streamOpen/Write/Close). The safe
  // variants never run scripts and sanitize what they insert.
  function streamSanitizerConfig(opts, safe) {
    const s = opts && opts.sanitizer;
    if (s === undefined || s === null || s === 'default') {
      if (!safe && s !== 'default') return null;
      return { useDefaults: true, elements: null, removeElements: DEFAULT_REMOVE,
        replaceWithChildrenElements: [], attributes: null, removeAttributes: ['is'] };
    }
    const cfg = (g.Sanitizer && s instanceof g.Sanitizer) ? s.get() : s;
    if (typeof cfg !== 'object') throw new TypeError("Failed to execute: the sanitizer option is not a Sanitizer or SanitizerConfig.");
    if (cfg.elements && cfg.removeElements) throw new TypeError("A sanitizer config cannot have both 'elements' and 'removeElements'.");
    if (cfg.attributes && cfg.removeAttributes) throw new TypeError("A sanitizer config cannot have both 'attributes' and 'removeAttributes'.");
    const names = (l) => (l ? Array.from(l, (e) => (typeof e === 'string' ? e : e.name)) : null);
    const out = { elements: names(cfg.elements), removeElements: names(cfg.removeElements) || [], replaceWithChildrenElements: names(cfg.replaceWithChildrenElements) || [], attributes: names(cfg.attributes), removeAttributes: names(cfg.removeAttributes) || [] };
    if (safe) for (const n of DEFAULT_REMOVE) if (!out.removeElements.includes(n) && !(out.elements && out.elements.includes(n) && n !== 'script')) out.removeElements.push(n);
    if (safe && !out.removeElements.includes('script')) out.removeElements.push('script');
    return out;
  }
  function sanitizeCreated(els, cfg, safe) {
    if (!cfg) return;
    for (const el of els) {
      const name = el.localName;
      // HTML custom elements and customized built-ins require explicit opt-in.
      if (cfg.removeElements.includes(name) ||
          (cfg.useDefaults && el.namespaceURI === 'http://www.w3.org/1999/xhtml' && name.includes('-'))) {
        el.remove(); continue;
      }
      if (cfg.replaceWithChildrenElements.includes(name)) { el.replaceWith(...el.childNodes); continue; }
      if (cfg.elements && !cfg.elements.includes(name)) { el.remove(); continue; }
      for (const a of Array.from(el.getAttributeNames())) {
        const v = el.getAttribute(a) || '';
        if (((safe || cfg.useDefaults) && (/^on/i.test(a) || ((a === 'href' || a === 'src' || a === 'action' || a === 'formaction') && /^\s*javascript:/i.test(v)))) || cfg.removeAttributes.includes(a) || (cfg.attributes && !cfg.attributes.includes(a))) el.removeAttribute(a);
      }
    }
  }
  const isScriptEl = (n) => !!n && n.nodeType === 1 && n.localName === 'script' && (n.namespaceURI === 'http://www.w3.org/1999/xhtml' || n.namespaceURI === 'http://www.w3.org/2000/svg');
  const isHTMLRoot = (n) => n.nodeType === 1 && n.namespaceURI === 'http://www.w3.org/1999/xhtml' && n.localName === 'html';
  function makeStream(node, pos, safe, opts) {
    if (opts !== undefined && opts !== null && typeof opts !== 'object') throw new TypeError('The options argument must be an object.');
    const positional = pos === 'before' || pos === 'after' || pos === 'replaceWith';
    if (!safe && g.__rhTrustedOptionsSink) {
      const iface = positional ? 'Node' : (g.ShadowRoot && node instanceof g.ShadowRoot ? 'ShadowRoot' : 'Element');
      const names = { html: 'streamHTMLUnsafe', append: 'streamAppendHTMLUnsafe', prepend: 'streamPrependHTMLUnsafe', before: 'streamBeforeHTMLUnsafe', after: 'streamAfterHTMLUnsafe', replaceWith: 'streamReplaceWithHTMLUnsafe' };
      opts = g.__rhTrustedOptionsSink(opts, `${iface} ${names[pos]}`);
    }
    if (positional ? (node.parentNode && isHTMLRoot(node.parentNode)) : isHTMLRoot(node)) {
      throw domError("Failed to execute: cannot stream HTML into an html element.", 'HierarchyRequestError');
    }
    const runScripts = !safe && !!(opts && opts.runScripts);
    N.streamOpen(node, pos, { check: true });
    const cfg = streamSanitizerConfig(opts, safe);
    if (safe && isScriptEl(positional ? node.parentNode : node)) return new g.WritableStream({ write(chunk) { void `${chunk}`; } });
    const h = N.streamOpen(node, pos, { runScripts });
    return new g.WritableStream({
      write(chunk) {
        // DOMString conversion (a Symbol throws TypeError).
        const text = `${chunk}`;
        sanitizeCreated(N.streamWrite(h, text), cfg, safe);
      },
      close() { sanitizeCreated(N.streamClose(h), cfg, safe); },
      abort() { try { N.streamClose(h); } catch (e) { /* ignore */ } },
    });
  }
  const STREAMS = [['streamHTML', 'html'], ['streamAppendHTML', 'append'], ['streamPrependHTML', 'prepend']];
  const POSITIONAL_STREAMS = [['streamBeforeHTML', 'before'], ['streamAfterHTML', 'after'], ['streamReplaceWithHTML', 'replaceWith']];
  if (g.WritableStream) {
    for (const C of [E, SR]) {
      for (const [name, pos] of STREAMS) {
        method(C, name, function (opts) { return makeStream(this, pos, true, opts); });
        method(C, name + 'Unsafe', function (opts) { return makeStream(this, pos, false, opts); });
      }
    }
    for (const C of [E, CD]) {
      for (const [name, pos] of POSITIONAL_STREAMS) {
        method(C, name, function (opts) { return makeStream(this, pos, true, opts); });
        method(C, name + 'Unsafe', function (opts) { return makeStream(this, pos, false, opts); });
      }
    }
  }

  // ------------------------------------------------------------ Sanitizer

  const DEFAULT_REMOVE = ['script', 'iframe', 'object', 'embed', 'frame', 'frameset', 'noscript', 'noembed', 'noframes', 'template', 'style', 'link', 'meta', 'base'];
  function sanitize(html, sanitizer) {
    const t = document.createElement('template');
    t.innerHTML = html;
    const cfg = sanitizer ? sanitizer.get() : { removeElements: DEFAULT_REMOVE };
    const walk = (root) => {
      for (const el of Array.from(root.querySelectorAll('*'))) {
        const name = el.localName;
        if ((cfg.removeElements || []).includes(name) || (cfg.elements && !cfg.elements.includes(name))) { el.remove(); continue; }
        if ((cfg.replaceWithChildrenElements || []).includes(name)) { el.replaceWith(...el.childNodes); continue; }
        for (const a of Array.from(el.getAttributeNames())) {
          const v = el.getAttribute(a) || '';
          if (/^on/i.test(a) || ((a === 'href' || a === 'src' || a === 'action' || a === 'formaction') && /^\s*javascript:/i.test(v)) || (cfg.removeAttributes || []).includes(a) || (cfg.attributes && !cfg.attributes.includes(a))) el.removeAttribute(a);
        }
      }
    };
    walk(t.content);
    return t.innerHTML;
  }
  class Sanitizer {
    constructor(config = {}) {
      const c = typeof config === 'string' ? {} : (config || {});
      hidden(this, S, {
        elements: c.elements ? c.elements.map((e) => (typeof e === 'string' ? e : e.name)) : null,
        removeElements: (c.removeElements || DEFAULT_REMOVE).map((e) => (typeof e === 'string' ? e : e.name)),
        replaceWithChildrenElements: (c.replaceWithChildrenElements || []).map((e) => (typeof e === 'string' ? e : e.name)),
        attributes: c.attributes ? c.attributes.map((e) => (typeof e === 'string' ? e : e.name)) : null,
        removeAttributes: (c.removeAttributes || []).map((e) => (typeof e === 'string' ? e : e.name)),
        comments: !!c.comments, dataAttributes: c.dataAttributes !== false,
      });
    }
    get() { const s = this[S]; return { elements: s.elements, removeElements: s.removeElements.slice(), replaceWithChildrenElements: s.replaceWithChildrenElements.slice(), attributes: s.attributes, removeAttributes: s.removeAttributes.slice(), comments: s.comments, dataAttributes: s.dataAttributes }; }
    allowElement(e) { const n = typeof e === 'string' ? e : e.name; const s = this[S]; s.removeElements = s.removeElements.filter((x) => x !== n); if (s.elements && !s.elements.includes(n)) s.elements.push(n); return true; }
    removeElement(e) { const n = typeof e === 'string' ? e : e.name; const s = this[S]; if (!s.removeElements.includes(n)) s.removeElements.push(n); return true; }
    replaceElementWithChildren(e) { this[S].replaceWithChildrenElements.push(typeof e === 'string' ? e : e.name); return true; }
    allowAttribute(a) { const n = typeof a === 'string' ? a : a.name; const s = this[S]; s.removeAttributes = s.removeAttributes.filter((x) => x !== n); if (s.attributes && !s.attributes.includes(n)) s.attributes.push(n); return true; }
    removeAttribute(a) { this[S].removeAttributes.push(typeof a === 'string' ? a : a.name); return true; }
    setComments(v) { this[S].comments = !!v; return true; }
    setDataAttributes(v) { this[S].dataAttributes = !!v; return true; }
    removeUnsafe() { const s = this[S]; for (const n of DEFAULT_REMOVE) if (!s.removeElements.includes(n)) s.removeElements.push(n); return true; }
  }
  tag(Sanitizer, 'Sanitizer');
  define('Sanitizer', Sanitizer);
  g.Document.parseHTMLUnsafe = function (html) { return N.parseHTMLDocument(String(html)); };
  g.Document.parseHTML = function (html, opts) { return N.parseHTMLDocument(sanitize(String(html), opts && opts.sanitizer instanceof Sanitizer ? opts.sanitizer : null)); };

  // -------------------------------------------------------- HTMLElement

  const HE = g.HTMLElement;
  acc(HE, 'accessKeyLabel', function () { return ''; });
  acc(HE, 'autofocus', function () { return this.hasAttribute('autofocus'); }, function (v) { this.toggleAttribute('autofocus', !!v); });
  acc(HE, 'autocorrect', function () { const v = (this.getAttribute('autocorrect') || '').toLowerCase(); return v !== 'off'; }, function (v) { this.setAttribute('autocorrect', v ? 'on' : 'off'); });
  acc(HE, 'writingSuggestions', function () { const v = (this.getAttribute('writingsuggestions') || '').toLowerCase(); return v === 'false' ? 'false' : 'true'; }, function (v) { this.setAttribute('writingsuggestions', v); });
  acc(HE, 'headingOffset', function () { const n = parseInt(this.getAttribute('headingoffset'), 10); return Number.isFinite(n) ? Math.max(0, Math.min(8, n)) : 0; }, function (v) { this.setAttribute('headingoffset', String(v | 0)); });
  acc(HE, 'headingReset', function () { return this.hasAttribute('headingreset'); }, function (v) { this.toggleAttribute('headingreset', !!v); });
  for (const C of [HE, g.SVGElement]) {
    acc(C, 'autofocus', function () { return this.hasAttribute('autofocus'); }, function (v) { this.toggleAttribute('autofocus', !!v); });
  }

  // ElementInternals / CustomStateSet (form-associated custom elements).
  class CustomStateSet {
    constructor() { ILLEGAL(); }
    get size() { return this[S].size; }
    has(v) { return this[S].has(String(v)); }
    add(v) { this[S].add(String(v)); return this; }
    delete(v) { return this[S].delete(String(v)); }
    clear() { this[S].clear(); }
    forEach(cb, t) { this[S].forEach((v) => cb.call(t, v, v, this)); }
    entries() { return this[S].entries(); } keys() { return this[S].keys(); } values() { return this[S].values(); }
    [Symbol.iterator]() { return this[S].values(); }
  }
  tag(CustomStateSet, 'CustomStateSet');
  const internalsOf = new WeakMap();
  const getInternals = internalsOf.get.bind(internalsOf);
  const setInternals = internalsOf.set.bind(internalsOf);
  // Form-associated custom element operations need `static formAssociated`.
  const faceOnly = (i, what) => {
    const el = i[S].el;
    if (!formAssociated(el)) throw domError(`Failed to execute '${what}' on 'ElementInternals': The target element is not a form-associated custom element.`, 'NotSupportedError');
    return el;
  };
  const formOwnerOf = N.formOwner;
  const disabledFACE = (el) => {
    if (el.hasAttribute('disabled')) return true;
    for (let p = el.parentElement; p; p = p.parentElement) {
      if (p.localName === 'fieldset' && p.hasAttribute('disabled')) {
        // Inside the fieldset's first legend: not disabled by it.
        const legend = Array.from(p.children).find((c) => c.localName === 'legend');
        if (!(legend && legend.contains(el))) return true;
      }
    }
    return false;
  };
  class ElementInternals {
    constructor() { ILLEGAL(); }
    get shadowRoot() {
      const el = this[S].el;
      if (getInternals(el) !== this) throw new TypeError('Illegal invocation');
      return N.internalsShadowRoot(el);
    }
    setFormValue(value, state) {
      this[S].state = N.setFormSubmissionValue(this[S].el, value, state);
    }
    get form() { return formOwnerOf(faceOnly(this, 'form')); }
    setValidity(flags = {}, message, anchor) {
      faceOnly(this, 'setValidity');
      const v = {};
      for (const k of VALIDITY_FLAGS) v[k] = !!flags[k];
      const any = VALIDITY_FLAGS.some((k) => v[k]);
      if (any && (message === undefined || message === '')) throw new TypeError("Failed to execute 'setValidity' on 'ElementInternals': The second argument should not be empty if one or more flags in the first argument are true.");
      this[S].flags = v;
      this[S].message = any ? String(message).replace(/\r\n?/g, '\n') : '';
      this[S].anchor = anchor || null;
    }
    get willValidate() {
      const el = faceOnly(this, 'willValidate');
      return !disabledFACE(el) && !el.hasAttribute('readonly') && !el.closest('datalist');
    }
    get validity() { faceOnly(this, 'validity'); return makeValidity(() => Object.assign({ customError: false }, this[S].flags)); }
    get validationMessage() { faceOnly(this, 'validationMessage'); return this[S].message; }
    checkValidity() { return checkValidityOf(faceOnly(this, 'checkValidity'), this, false); }
    reportValidity() { return checkValidityOf(faceOnly(this, 'reportValidity'), this, true); }
    get labels() {
      const el = faceOnly(this, 'labels');
      const out = [];
      for (const l of el.ownerDocument.querySelectorAll('label')) {
        const f = l.getAttribute('for');
        const labelable = (c) => /^(button|input|meter|output|progress|select|textarea)$/.test(c.localName) || formAssociated(c);
        if (f !== null ? (f === el.id && el.isConnected) : Array.from(l.querySelectorAll('*')).find(labelable) === el) out.push(l);
      }
      return Object.freeze(out);
    }
    get states() { return this[S].states; }
  }
  tag(ElementInternals, 'ElementInternals');
  // ARIA reflection on ElementInternals (role, aria*): stored, not rendered.
  for (const k of ['role', 'ariaActiveDescendantElement', 'ariaAtomic', 'ariaAutoComplete', 'ariaBrailleLabel', 'ariaBrailleRoleDescription', 'ariaBusy', 'ariaChecked', 'ariaColCount', 'ariaColIndex', 'ariaColIndexText', 'ariaColSpan', 'ariaControlsElements', 'ariaCurrent', 'ariaDescribedByElements', 'ariaDescription', 'ariaDetailsElements', 'ariaDisabled', 'ariaErrorMessageElements', 'ariaExpanded', 'ariaFlowToElements', 'ariaHasPopup', 'ariaHidden', 'ariaInvalid', 'ariaKeyShortcuts', 'ariaLabel', 'ariaLabelledByElements', 'ariaLevel', 'ariaLive', 'ariaModal', 'ariaMultiLine', 'ariaMultiSelectable', 'ariaOrientation', 'ariaOwnsElements', 'ariaPlaceholder', 'ariaPosInSet', 'ariaPressed', 'ariaReadOnly', 'ariaRelevant', 'ariaRequired', 'ariaRoleDescription', 'ariaRowCount', 'ariaRowIndex', 'ariaRowIndexText', 'ariaRowSpan', 'ariaSelected', 'ariaSetSize', 'ariaSort', 'ariaValueMax', 'ariaValueMin', 'ariaValueNow', 'ariaValueText']) {
    Object.defineProperty(ElementInternals.prototype, k, { get() { return this[S].aria[k] ?? null; }, set(v) {
      this[S].aria[k] = v == null ? null : /Elements?$/.test(k) ? v : `${v}`;
    }, configurable: true, enumerable: true });
  }
  const formAssociated = (el) => { try { const C = customElements.get(el.localName); return !!(C && C.formAssociated); } catch (e) { return false; } };
  // Platform-provided behaviors (tentative): a custom element with a
  // submit button behavior is focusable like a button.
  if (!g.HTMLSubmitButtonBehavior) {
    class HTMLSubmitButtonBehavior {}
    tag(HTMLSubmitButtonBehavior, 'HTMLSubmitButtonBehavior');
    Object.defineProperty(g, 'HTMLSubmitButtonBehavior', { value: HTMLSubmitButtonBehavior, writable: true, configurable: true });
  }
  method(HE, 'attachInternals', function () {
    const options = arguments[0];
    if (getInternals(this)) throw domError("Failed to execute 'attachInternals' on 'HTMLElement': ElementInternals for the specified element was already attached.", 'NotSupportedError');
    if (!this.localName.includes('-')) throw domError("Failed to execute 'attachInternals' on 'HTMLElement': Unable to attach ElementInternals to non-custom elements.", 'NotSupportedError');
    const states = Object.create(CustomStateSet.prototype);
    hidden(states, S, new Set());
    const i = Object.create(ElementInternals.prototype);
    hidden(i, S, { el: this, state: null, flags: {}, message: '', anchor: null, aria: {}, states });
    setInternals(this, i);
    const behaviors = options && options.behaviors;
    if (behaviors && Array.from(behaviors).some((b) => b instanceof g.HTMLSubmitButtonBehavior)) N.markFocusable(this);
    return i;
  });

  // ------------------------------------------------- constraint validation

  const VALIDITY_FLAGS = ['valueMissing', 'typeMismatch', 'patternMismatch', 'tooLong', 'tooShort', 'rangeUnderflow', 'rangeOverflow', 'stepMismatch', 'badInput', 'customError'];
  class ValidityState {
    constructor() { ILLEGAL(); }
    get valid() { const f = this[S](); return !VALIDITY_FLAGS.some((k) => f[k]); }
  }
  for (const k of VALIDITY_FLAGS) Object.defineProperty(ValidityState.prototype, k, { get() { return !!this[S]()[k]; }, configurable: true, enumerable: true });
  tag(ValidityState, 'ValidityState');
  define('ValidityState', ValidityState);
  function makeValidity(compute) { const v = Object.create(ValidityState.prototype); hidden(v, S, compute); return v; }
  const customMessages = new WeakMap();
  const EMAIL = /^[a-zA-Z0-9.!#$%&'*+/=?^_`{|}~-]+@[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?(?:\.[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)*$/;
  const NUMERIC = ['number', 'range', 'date', 'month', 'week', 'time', 'datetime-local'];
  // HTML date microsyntax (not Date.parse): any year from 1, a valid month
  // and day; the result is the time value of that UTC midnight.
  function dayMs(y, mo, d) {
    if (y < 1 || mo < 1 || mo > 12 || d < 1) return NaN;
    const leap = (y % 4 === 0 && y % 100 !== 0) || y % 400 === 0;
    if (d > [31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][mo - 1]) return NaN;
    const t = new Date(0);
    t.setUTCFullYear(y, mo - 1, d);
    return t.getTime();
  }
  function numValue(type, v) {
    if (v === '') return NaN;
    switch (type) {
      case 'date': { const m = /^(\d{4,})-(\d\d)-(\d\d)$/.exec(v); return m ? dayMs(+m[1], +m[2], +m[3]) : NaN; }
      case 'month': { const m = /^(\d{4,})-(\d\d)$/.exec(v); return m && +m[1] > 0 && +m[2] >= 1 && +m[2] <= 12 ? (+m[1] - 1970) * 12 + (+m[2] - 1) : NaN; }
      case 'week': {
        const m = /^(\d{4,})-W(\d\d)$/.exec(v);
        if (!m || +m[1] < 1 || +m[2] < 1) return NaN;
        // A year has 53 ISO weeks when it starts on a Thursday, or on a
        // Wednesday in a leap year.
        const y = +m[1], jan1 = new Date(dayMs(y, 1, 1)).getUTCDay(), leap = (y % 4 === 0 && y % 100 !== 0) || y % 400 === 0;
        if (+m[2] > (jan1 === 4 || (leap && jan1 === 3) ? 53 : 52)) return NaN;
        return Date.UTC(y, 0, 1) + (+m[2] - 1) * 604800000;
      }
      case 'time': { const m = /^(\d\d):(\d\d)(?::(\d\d(?:\.\d{1,3})?))?$/.exec(v); return m && +m[1] <= 23 && +m[2] <= 59 && +(m[3] || 0) < 60 ? (+m[1] * 3600 + +m[2] * 60 + +(m[3] || 0)) * 1000 : NaN; }
      case 'datetime-local': {
        const m = /^(\d{4,})-(\d\d)-(\d\d)[T ](\d\d):(\d\d)(?::(\d\d)(?:\.(\d{1,3}))?)?$/.exec(v);
        if (!m || +m[4] > 23 || +m[5] > 59 || +(m[6] || 0) > 59) return NaN;
        return dayMs(+m[1], +m[2], +m[3]) + ((+m[4] * 60 + +m[5]) * 60 + +(m[6] || 0)) * 1000 + +((m[7] || '0') + '00').slice(0, 3);
      }
      default: { const t = /^-?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$/.test(v.trim()) ? parseFloat(v) : NaN; return t; }
    }
  }
  function validityFlags(el) {
    const f = {};
    const custom = customMessages.get(el);
    f.customError = !!custom;
    const name = el.localName;
    if (!['input', 'textarea', 'select'].includes(name)) return f;
    const type = name === 'input' ? (el.type || 'text') : name;
    const value = el.value == null ? '' : String(el.value);
    if (el.hasAttribute('required')) {
      if (type === 'checkbox') f.valueMissing = !el.checked;
      else if (type === 'radio') {
        const nm = el.name;
        const group = nm && el.form ? Array.from(el.form.querySelectorAll('input[type=radio]')).filter((r) => r.name === nm) : nm ? Array.from(document.querySelectorAll(`input[type=radio][name="${CSS.escape(nm)}"]`)) : [el];
        f.valueMissing = !group.some((r) => r.checked);
      } else if (type === 'file') f.valueMissing = !(el.files && el.files.length);
      else if (name === 'select') f.valueMissing = el.selectedIndex < 0 || (el.options[el.selectedIndex] && el.options[el.selectedIndex].value === '' && !el.multiple && el.options[el.selectedIndex].index === 0);
      // Value-mode inputs and textareas are only missing a value while
      // mutable (not disabled, not read-only).
      else f.valueMissing = value === '' && !el.disabled && !el.hasAttribute('readonly');
    }
    if (value !== '') {
      if (type === 'email') f.typeMismatch = !(el.multiple ? value.split(',').every((v) => EMAIL.test(v.trim())) : EMAIL.test(value));
      if (type === 'url') f.typeMismatch = !/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(value) || (() => { try { new URL(value); return false; } catch (e) { return true; } })();
      const pattern = el.getAttribute && el.getAttribute('pattern');
      if (pattern !== null && pattern !== undefined && ['text', 'search', 'tel', 'url', 'email', 'password'].includes(type)) {
        // Compiled with the `v` flag; an invalid pattern is ignored. Each
        // value of an `<input type=email multiple>` must match.
        let re = null;
        // (The pattern must compile on its own first: ")|(a" cannot
        // escape the anchoring group.)
        try { new RegExp(pattern, 'v'); re = new RegExp('^(?:' + pattern + ')$', 'v'); } catch (e) {}
        if (re) {
          const values = type === 'email' && el.multiple ? value.split(',').map((v) => v.trim()) : [value];
          f.patternMismatch = !values.every((v) => re.test(v));
        }
      }
      const len = value.length;
      const maxL = parseInt(el.getAttribute('maxlength'), 10), minL = parseInt(el.getAttribute('minlength'), 10);
      if (el.__rhDirty && Number.isFinite(maxL) && len > maxL) f.tooLong = true;
      if (el.__rhDirty && Number.isFinite(minL) && len < minL) f.tooShort = true;
      if (NUMERIC.includes(type)) {
        const n = numValue(type, value);
        if (Number.isNaN(n)) f.badInput = type === 'number' ? false : false;
        else {
          const min = numValue(type, el.getAttribute('min') || ''), max = numValue(type, el.getAttribute('max') || '');
          if (type === 'time' && !Number.isNaN(min) && !Number.isNaN(max) && min > max) {
            // A reversed range (times wrap around midnight).
            if (n > max && n < min) f.rangeUnderflow = f.rangeOverflow = true;
          } else {
            if (!Number.isNaN(min) && n < min) f.rangeUnderflow = true;
            if (!Number.isNaN(max) && n > max) f.rangeOverflow = true;
          }
          const stepAttr = (el.getAttribute('step') || '').toLowerCase();
          if (stepAttr !== 'any') {
            const unit = type === 'time' || type === 'datetime-local' ? 1000 : type === 'date' ? 86400000 : type === 'week' ? 604800000 : 1;
            const dfl = type === 'time' || type === 'datetime-local' ? 60 : 1;
            let step = parseFloat(stepAttr);
            if (!(step > 0)) step = dfl;
            step *= unit;
            const base = !Number.isNaN(min) ? min : 0;
            const q = (n - base) / step;
            if (Math.abs(q - Math.round(q)) > 1e-9) f.stepMismatch = true;
          }
        }
      }
    }
    return f;
  }
  const formControlDisabled = N.formControlDisabled;
  const barred = (el) => {
    if (formControlDisabled(el)) return true;
    if (el.localName === 'input' && ['hidden', 'reset', 'button'].includes(el.type)) return true;
    if (el.localName === 'button' && el.type !== 'submit') return true;
    if (['output', 'fieldset', 'object'].includes(el.localName)) return true;
    if (el.hasAttribute && el.hasAttribute('readonly') && ['input', 'textarea'].includes(el.localName)) return true;
    return !!(el.closest && el.closest('datalist'));
  };
  N.setFactory('invalidFormControl', (el) => !barred(el) && Object.values(validityFlags(el)).some(Boolean));
  function message(el, f) {
    const custom = customMessages.get(el);
    if (custom) return custom;
    if (f.valueMissing) return el.type === 'checkbox' ? 'Please check this box if you want to proceed.' : el.localName === 'select' ? 'Please select an item in the list.' : 'Please fill out this field.';
    if (f.typeMismatch) return el.type === 'email' ? 'Please enter an email address.' : 'Please enter a URL.';
    if (f.patternMismatch) return 'Please match the requested format.';
    if (f.tooLong) return `Please shorten this text to ${el.getAttribute('maxlength')} characters or less.`;
    if (f.tooShort) return `Please lengthen this text to ${el.getAttribute('minlength')} characters or more.`;
    if (f.rangeUnderflow) return `Value must be greater than or equal to ${el.getAttribute('min')}.`;
    if (f.rangeOverflow) return `Value must be less than or equal to ${el.getAttribute('max')}.`;
    if (f.stepMismatch) return 'Please enter a valid value.';
    if (f.badInput) return 'Please enter a number.';
    return '';
  }
  function checkValidityOf(el, internals, report) {
    let valid;
    if (internals) valid = !internals.willValidate || internals.validity.valid;
    else valid = !el.willValidate || el.validity.valid;
    if (!valid) el.dispatchEvent(new Event('invalid', { cancelable: true }));
    if (!valid && report) { try { el.focus(); } catch (e) {} }
    return valid;
  }
  const LISTED = ['button', 'fieldset', 'input', 'object', 'output', 'select', 'textarea'];
  for (const name of ['HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement', 'HTMLButtonElement', 'HTMLFieldSetElement', 'HTMLOutputElement', 'HTMLObjectElement']) {
    const C = g[name];
    if (!C) continue;
    Object.defineProperty(C.prototype, 'validity', { get: N.branded(C, function () { const el = this; return makeValidity(() => validityFlags(el)); }, 'get', 'validity'), configurable: true, enumerable: true });
    Object.defineProperty(C.prototype, 'willValidate', { get: N.branded(C, function () { return !barred(this); }, 'get', 'willValidate'), configurable: true, enumerable: true });
    Object.defineProperty(C.prototype, 'validationMessage', { get: N.branded(C, function () { return this.willValidate ? message(this, validityFlags(this)) : ''; }, 'get', 'validationMessage'), configurable: true, enumerable: true });
    method(C, 'setCustomValidity', function (m) { m = String(m); if (m) customMessages.set(this, m); else customMessages.delete(this); }, true);
    method(C, 'checkValidity', function () { return checkValidityOf(this, null, false); }, true);
    method(C, 'reportValidity', function () { return checkValidityOf(this, null, true); }, true);
  }
  // Dirty value flag for tooLong / tooShort (only user edits count).
  for (const C of [g.HTMLInputElement, g.HTMLTextAreaElement]) {
    const d = Object.getOwnPropertyDescriptor(C.prototype, 'value');
    if (d && d.set) Object.defineProperty(C.prototype, 'value', { get: d.get, set(v) { d.set.call(this, v); hidden(this, '__rhDirty', false); }, configurable: true, enumerable: true });
  }
  const FormP = g.HTMLFormElement && g.HTMLFormElement.prototype;
  if (FormP) {
    const controls = (form) => Array.from(readFormElements(form)()).filter((e) => LISTED.includes(e.localName));
    function checkFormValidity(form) { let ok = true; for (const c of controls(form)) if (c.willValidate && !c.validity.valid) { ok = false; c.dispatchEvent(new Event('invalid', { cancelable: true })); } return ok; }
    method(g.HTMLFormElement, 'checkValidity', function () { return checkFormValidity(this); }, true);
    method(g.HTMLFormElement, 'reportValidity', function () { const ok = checkFormValidity(this); if (!ok) { const first = controls(this).find((c) => c.willValidate && !c.validity.valid); if (first) try { first.focus(); } catch (e) {} } return ok; }, true);
    acc(g.HTMLFormElement, 'encoding', function () { return this.enctype; }, function (v) { this.enctype = v; });
    acc(g.HTMLFormElement, 'rel', function () { return this.getAttribute('rel') || ''; }, function (v) { this.setAttribute('rel', v); });
    acc(g.HTMLFormElement, 'relList', function () { return makeTokenList(this, 'rel'); });
  }

  // HTMLFormControlsCollection / RadioNodeList / HTMLOptionsCollection.
  class RadioNodeList extends g.NodeList {
    constructor() { ILLEGAL(); }
    get value() { const c = Array.from(this).find((r) => r.localName === 'input' && r.type === 'radio' && r.checked); return c ? c.value : ''; }
    set value(v) { for (const r of this) if (r.localName === 'input' && r.type === 'radio' && r.value === String(v)) { r.checked = true; break; } }
  }
  tag(RadioNodeList, 'RadioNodeList');
  define('RadioNodeList', RadioNodeList);
  class HTMLFormControlsCollection extends g.HTMLCollection {
    constructor() { ILLEGAL(); }
  }
  tag(HTMLFormControlsCollection, 'HTMLFormControlsCollection');
  define('HTMLFormControlsCollection', HTMLFormControlsCollection);
  class HTMLOptionsCollection extends g.HTMLCollection {
    constructor() { ILLEGAL(); }
  }
  tag(HTMLOptionsCollection, 'HTMLOptionsCollection');
  define('HTMLOptionsCollection', HTMLOptionsCollection);
  function formCollectionIndex(key) {
    if (typeof key !== 'string') return -1;
    const index = Number(key) >>> 0;
    return index !== 0xffffffff && String(index) === key ? index : -1;
  }
  function radioNodeList(read) {
    const target = Object.create(RadioNodeList.prototype);
    return new Proxy(target, {
      get(target, key, receiver) {
        if (key === 'length') return read().length;
        const index = formCollectionIndex(key);
        return index >= 0 ? read()[index] : Reflect.get(target, key, receiver);
      },
      has(target, key) {
        const index = formCollectionIndex(key);
        return index >= 0 ? index < read().length : Reflect.has(target, key);
      },
      getOwnPropertyDescriptor(target, key) {
        const index = formCollectionIndex(key);
        if (index < 0) return Reflect.getOwnPropertyDescriptor(target, key);
        const elements = read();
        return index < elements.length ? { value: elements[index], enumerable: true, configurable: true } : undefined;
      },
      ownKeys(target) {
        return read().map((_, index) => String(index)).concat(Reflect.ownKeys(target));
      },
      defineProperty(target, key, descriptor) {
        return key !== 'length' && formCollectionIndex(key) < 0 && Reflect.defineProperty(target, key, descriptor);
      },
      deleteProperty(target, key) {
        const index = formCollectionIndex(key);
        return (index < 0 || index >= read().length) && Reflect.deleteProperty(target, key);
      },
      preventExtensions() { return false; },
    });
  }
  function namedItemOf(read, name) {
    if (name === '') return null;
    const matches = (list) => Array.from(list).filter((e) => e.getAttributeNS(null, 'id') === name || e.getAttributeNS(null, 'name') === name);
    let list = read(), hits = matches(list);
    if (hits.length === 0) return null;
    if (hits.length === 1) return hits[0];
    return radioNodeList(() => {
      const current = read();
      if (current !== list) {
        list = current;
        hits = matches(list);
      }
      return hits;
    });
  }
  const elementsDesc = FormP && Object.getOwnPropertyDescriptor(FormP, 'elements');
  const formElementsStamp = N.formElementsStamp;
  const formElementReaders = new WeakMap();
  function readFormElements(form) {
    const cached = formElementReaders.get(form);
    if (cached) return cached;
    let stamp, snapshot;
    const read = () => {
      const current = formElementsStamp(form);
      if (current !== stamp) {
        snapshot = elementsDesc.get.call(form);
        stamp = current;
      }
      return snapshot;
    };
    formElementReaders.set(form, read);
    return read;
  }
  if (elementsDesc && elementsDesc.get) {
    const formCollections = new WeakMap();
    Object.defineProperty(FormP, 'elements', {
      get() {
        const form = this;
        const cached = formCollections.get(form);
        if (cached) return cached;
        const read = readFormElements(form);
        read();
        const value = (key) => {
          if (typeof key !== 'string') return undefined;
          if (key === 'length') return read().length;
          const index = formCollectionIndex(key);
          if (index >= 0) return read()[index];
          return namedItemOf(read, key) ?? undefined;
        };
        const target = Object.create(HTMLFormControlsCollection.prototype);
        hidden(target, 'namedItem', (name) => namedItemOf(read, String(name)));
        const list = new Proxy(target, {
          get(target, key, receiver) {
            return key !== 'length' && Reflect.has(target, key)
              ? Reflect.get(target, key, receiver) : value(key);
          },
          has(target, key) {
            return Reflect.has(target, key) || value(key) !== undefined;
          },
          getOwnPropertyDescriptor(target, key) {
            const own = Reflect.getOwnPropertyDescriptor(target, key);
            if (own || Reflect.has(target, key)) return own;
            const entry = value(key);
            if (entry === undefined) return undefined;
            return { value: entry, enumerable: String(Number(key) >>> 0) === key, configurable: true };
          },
          ownKeys(target) {
            return Reflect.ownKeys(target).concat(
              Reflect.ownKeys(read()).filter((key) => !Reflect.has(target, key))
            );
          },
        });
        formCollections.set(form, list);
        return list;
      }, configurable: true, enumerable: true,
    });
    N.setFactory('formWrapper', (form) => {
      const read = readFormElements(form);
      const past = new Map(), radioLists = new Map();
      let snapshot, keys;
      function updateNames() {
        const list = read();
        if (list === snapshot) return;
        snapshot = list;
        const controls = Array.from(list);
        const members = new Set(controls);
        const previousNames = new Map();
        for (const [name, element] of past) {
          if (!members.has(element)) past.delete(name);
          else {
            if (!previousNames.has(element)) previousNames.set(element, []);
            previousNames.get(element).push(name);
          }
        }
        keys = new Set();
        for (const element of controls) {
          for (const attribute of ['id', 'name']) {
            const name = element.getAttributeNS(null, attribute);
            if (name && formCollectionIndex(name) < 0) keys.add(name);
          }
          for (const name of previousNames.get(element) || []) keys.add(name);
        }
        for (const name of radioLists.keys()) if (!keys.has(name)) radioLists.delete(name);
      }
      function exposed(key) {
        if (typeof key !== 'string' || Reflect.getOwnPropertyDescriptor(form, key)) return undefined;
        const index = formCollectionIndex(key);
        if (index >= 0) return read()[index];
        updateNames();
        if (!keys.has(key) && !past.has(key)) return undefined;
        const item = namedItemOf(read, key);
        if (item === null) return past.get(key);
        if (item instanceof RadioNodeList) {
          const cached = radioLists.get(key);
          if (cached) return cached;
          radioLists.set(key, item);
          return item;
        }
        past.set(key, item);
        return item;
      }
      function supported(key) {
        if (typeof key !== 'string' || Reflect.getOwnPropertyDescriptor(form, key)) return false;
        const index = formCollectionIndex(key);
        if (index >= 0) return index < read().length;
        updateNames();
        return keys.has(key) || past.has(key);
      }
      const wrapper = new Proxy(form, {
        get(target, key, receiver) { return exposed(key) ?? Reflect.get(target, key, receiver); },
        has(target, key) { return supported(key) || Reflect.has(target, key); },
        getOwnPropertyDescriptor(target, key) {
          const own = Reflect.getOwnPropertyDescriptor(target, key);
          if (own) return own;
          const entry = exposed(key);
          return entry === undefined ? undefined : { value: entry, enumerable: formCollectionIndex(key) >= 0, configurable: true, writable: false };
        },
        ownKeys(target) {
          updateNames();
          const own = Reflect.ownKeys(target);
          const indices = Array.from({length: snapshot.length}, (_, index) => String(index));
          return indices.concat(Array.from(keys)).filter(key => !own.includes(key)).concat(own);
        },
        set(target, key, value, receiver) {
          return formCollectionIndex(key) < 0 && !supported(key) && Reflect.set(target, key, value, receiver);
        },
        defineProperty(target, key, descriptor) {
          return formCollectionIndex(key) < 0 && !supported(key) && Reflect.defineProperty(target, key, descriptor);
        },
        deleteProperty(target, key) { return !supported(key) && Reflect.deleteProperty(target, key); },
        preventExtensions() { return false; },
      });
      formElementReaders.set(wrapper, read);
      return wrapper;
    });
  }
  const optionsDesc = g.HTMLSelectElement && Object.getOwnPropertyDescriptor(g.HTMLSelectElement.prototype, 'options');
  if (optionsDesc && optionsDesc.get) {
    const selectProto = g.HTMLSelectElement.prototype;
    const lengthDesc = Object.getOwnPropertyDescriptor(selectProto, 'length');
    const indexDesc = Object.getOwnPropertyDescriptor(selectProto, 'selectedIndex');
    const { add, remove, namedItem } = selectProto;
    const arrayValues = Array.prototype.values;
    const selectTargets = new WeakMap(), collections = new WeakMap(), snapshots = new WeakMap();
    function currentOptions(select) {
      const stamp = formElementsStamp(select);
      let cached = snapshots.get(select);
      if (cached?.stamp !== stamp) {
        cached = { stamp, list: optionsDesc.get.call(select) };
        snapshots.set(select, cached);
      }
      return cached.list;
    }
    function optionsProxy(target, select, namedProperties) {
      const supportedKey = (key) => typeof key === 'string' && (namedProperties || formCollectionIndex(key) >= 0);
      const own = (key) => supportedKey(key) ? Object.getOwnPropertyDescriptor(currentOptions(select), key) : undefined;
      return new Proxy(target, {
        get(target, key, receiver) {
          return Reflect.has(target, key) ? Reflect.get(target, key, receiver) : own(key)?.value;
        },
        set(target, key, value, receiver) {
          const index = formCollectionIndex(key);
          if (index < 0) return Reflect.set(target, key, value, receiver);
          N.selectOptionAtSet(select, index, value);
          return true;
        },
        has(target, key) { return Reflect.has(target, key) || own(key) !== undefined; },
        getOwnPropertyDescriptor(target, key) {
          return Reflect.getOwnPropertyDescriptor(target, key) || (!Reflect.has(target, key) ? own(key) : undefined);
        },
        ownKeys(target) {
          return Reflect.ownKeys(currentOptions(select)).filter(key => supportedKey(key) && !Reflect.has(target, key)).concat(Reflect.ownKeys(target));
        },
        defineProperty(target, key, descriptor) {
          return formCollectionIndex(key) < 0 && Reflect.defineProperty(target, key, descriptor);
        },
        deleteProperty(target, key) {
          return formCollectionIndex(key) < 0 ? Reflect.deleteProperty(target, key) : own(key) === undefined;
        },
        preventExtensions() { return false; },
      });
    }
    N.setFactory('selectWrapper', (select) => {
      const wrapper = optionsProxy(select, select, false);
      selectTargets.set(wrapper, select);
      return wrapper;
    });
    function options() {
      const select = selectTargets.get(this) ?? this;
      const cached = collections.get(select);
      if (cached) return cached;
      currentOptions(select);
      const target = Object.create(HTMLOptionsCollection.prototype);
      Object.defineProperties(target, {
        length: { get: () => currentOptions(select).length, set: (value) => lengthDesc.set.call(select, value), configurable: true },
        selectedIndex: { get: () => indexDesc.get.call(select), set: (value) => indexDesc.set.call(select, value), configurable: true },
      });
      hidden(target, 'add', (option, before) => add.call(select, option, before));
      hidden(target, 'remove', function (index) {
        if (!arguments.length) throw new TypeError('An option index is required');
        remove.call(select, index === undefined ? 0 : index);
      });
      hidden(target, 'namedItem', (name) => namedItem.call(select, name));
      const list = optionsProxy(target, select, true);
      collections.set(select, list);
      return list;
    }
    Object.defineProperty(selectProto, Symbol.iterator, {
      value: function values() { return arrayValues.call(options.call(this)); },
      configurable: true, writable: true,
    });
    Object.defineProperty(selectProto, 'options', {
      get: options, configurable: true, enumerable: true,
    });
  }
  // showPicker(): mutable controls, transient activation (consumed), and
  // same-origin with the top-level document except for file and color.
  const NO_READONLY = ['button', 'checkbox', 'color', 'file', 'hidden', 'image', 'radio', 'range', 'reset', 'submit'];
  function showPickerChecks(el, iface, readonlyApplies) {
    if (el.matches(':disabled') || (readonlyApplies && el.hasAttribute('readonly'))) throw domError(`Failed to execute 'showPicker' on '${iface}': ${iface === 'HTMLSelectElement' ? 'Select' : 'Input'} element is disabled or readonly.`, 'InvalidStateError');
    if (!(iface === 'HTMLInputElement' && (el.type === 'file' || el.type === 'color'))) {
      let crossOrigin = false;
      try { void g.top.document; } catch (e) { crossOrigin = true; }
      if (crossOrigin) throw domError(`Failed to execute 'showPicker' on '${iface}': showPicker() called from cross-origin iframe.`, 'SecurityError');
    }
    if (!(N.hasTransientActivation && N.hasTransientActivation())) throw domError(`Failed to execute 'showPicker' on '${iface}': showPicker() requires a user gesture.`, 'NotAllowedError');
    N.consumeUserActivation();
  }
  method(g.HTMLSelectElement, 'showPicker', function () { showPickerChecks(this, 'HTMLSelectElement', false); }, true);
  method(g.HTMLInputElement, 'showPicker', function () { showPickerChecks(this, 'HTMLInputElement', !NO_READONLY.includes(this.type)); }, true);
  // valueAsDate: dates, weeks and times are time values (valueAsNumber);
  // months count months since 1970 and map to the first of the month.
  acc(g.HTMLInputElement, 'valueAsDate', function () {
    if (!['date', 'month', 'week', 'time'].includes(this.type)) return null;
    const n = this.valueAsNumber;
    if (Number.isNaN(n)) return null;
    if (this.type === 'month') return new Date(Date.UTC(1970 + Math.floor(n / 12), ((n % 12) + 12) % 12, 1));
    return new Date(n);
  }, function (d) {
    if (!['date', 'month', 'week', 'time'].includes(this.type)) throw domError("Failed to set the 'valueAsDate' property on 'HTMLInputElement': This input element does not support Date values.", 'InvalidStateError');
    if (d === null) { this.value = ''; return; }
    if (!(d instanceof Date)) throw new TypeError("Failed to set the 'valueAsDate' property on 'HTMLInputElement': The provided value is not a Date.");
    const t = d.getTime();
    if (Number.isNaN(t)) { this.value = ''; return; }
    if (this.type === 'month') this.valueAsNumber = (d.getUTCFullYear() - 1970) * 12 + d.getUTCMonth();
    else this.valueAsNumber = t;
  });
  for (const C of [g.HTMLTextAreaElement]) {
    acc(C, 'selectionDirection', function () { return 'none'; }, function () {});
  }
  for (const C of [g.HTMLButtonElement, g.HTMLInputElement]) {
    acc(C, 'popoverTargetAction', function () { const v = (this.getAttribute('popovertargetaction') || '').toLowerCase(); return ['show', 'hide'].includes(v) ? v : 'toggle'; }, function (v) { this.setAttribute('popovertargetaction', v); });
  }

  // HTMLOutputElement / HTMLMeterElement / HTMLFieldSetElement / object.
  if (g.HTMLOutputElement) {
    const O = g.HTMLOutputElement;
    acc(O, 'type', function () { return 'output'; });
    acc(O, 'defaultValue', function () { return this[SD] !== undefined ? this[SD] : this.textContent; }, function (v) {
      const value = String(v);
      if (this[SD] === undefined) this.textContent = value;
      else this[SD] = value;
    });
    acc(O, 'value', function () { return this.textContent; }, function (v) {
      const value = String(v);
      if (this[SD] === undefined) this[SD] = this.textContent;
      this.textContent = value;
    });
    acc(O, 'form', function () { return formOwnerOf(this); });
    acc(O, 'labels', function () { return labelsFor(this); });
    acc(O, 'htmlFor', function () { return makeTokenList(this, 'for'); });
  }
  acc(g.HTMLMeterElement, 'labels', function () { return labelsFor(this); });
  if (g.HTMLProgressElement) {
    acc(g.HTMLProgressElement, 'position', function () { return this.hasAttribute('value') ? this.value / this.max : -1; });
    acc(g.HTMLProgressElement, 'labels', function () { return labelsFor(this); });
  }
  if (g.HTMLFieldSetElement) {
    const F = g.HTMLFieldSetElement;
    acc(F, 'type', function () { return 'fieldset'; });
    acc(F, 'form', function () { return formOwnerOf(this); });
    acc(F, 'elements', function () { const l = this.querySelectorAll('button, fieldset, input, object, output, select, textarea'); Object.setPrototypeOf(l, HTMLFormControlsCollection.prototype); return l; });
  }
  acc(g.HTMLObjectElement, 'form', function () { return formOwnerOf(this); });
  // headingOffset / headingReset (HTML headingoffset): the attributes.
  acc(g.HTMLElement, 'headingOffset', function () {
    const v = parseInt(this.getAttribute('headingoffset'), 10);
    return Number.isFinite(v) && v >= 0 ? Math.min(v, 8) : 0;
  }, function (v) { this.setAttribute('headingoffset', String(Number(v) >>> 0)); });
  acc(g.HTMLElement, 'headingReset', function () { return this.hasAttribute('headingreset'); }, function (v) { if (v) this.setAttribute('headingreset', ''); else this.removeAttribute('headingreset'); });
  // getSVGDocument(): the content document when it is an SVG document
  // (image/svg+xml), else null. <embed> has no content document here.
  for (const C of [g.HTMLObjectElement, g.HTMLEmbedElement, g.HTMLIFrameElement, g.HTMLFrameElement].filter(Boolean)) {
    method(C, 'getSVGDocument', function () {
      if (C === g.HTMLEmbedElement) return null;
      const d = this.contentDocument;
      return d && d.contentType === 'image/svg+xml' ? d : null;
    });
  }
  // A live NodeList over `read()` (indexed access, length, item(),
  // forEach() and iteration recompute it).
  function liveNodeList(read) {
    const target = Object.create(g.NodeList.prototype);
    const own = (k, v) => Object.defineProperty(target, k, { value: v, configurable: true });
    Object.defineProperty(target, 'length', { get: () => read().length, configurable: true });
    own('item', (i) => read()[i >>> 0] ?? null);
    own('forEach', function (cb, thisArg) { read().forEach((n, i) => cb.call(thisArg, n, i, this)); });
    own('entries', () => read().entries());
    own('keys', () => read().keys());
    own('values', () => read().values());
    own(Symbol.iterator, () => read()[Symbol.iterator]());
    const index = (k) => isIndexKey(k) ? +k : -1;
    return new Proxy(target, {
      get(t, k, r) { const i = index(k); return i >= 0 ? read()[i] : Reflect.get(t, k, r); },
      has(t, k) { const i = index(k); return i >= 0 ? i < read().length : Reflect.has(t, k); },
      set(t, k, v) { return index(k) >= 0 ? false : Reflect.set(t, k, v); },
      getOwnPropertyDescriptor(t, k) { const i = index(k); if (i >= 0) { const v = read()[i]; return v === undefined ? undefined : { value: v, writable: false, enumerable: true, configurable: true }; } return Reflect.getOwnPropertyDescriptor(t, k); },
      ownKeys(t) { return [...read().map((_, i) => String(i)), ...Reflect.ownKeys(t)]; },
    });
  }
  // A live HTMLCollection over `read()` (indices, length, item(),
  // namedItem() and iteration recompute it).
  function liveHTMLCollection(read) {
    const target = Object.create(g.HTMLCollection.prototype);
    const own = (k, v) => Object.defineProperty(target, k, { value: v, configurable: true });
    Object.defineProperty(target, 'length', { get: () => read().length, configurable: true });
    own('item', (i) => read()[i >>> 0] ?? null);
    own('namedItem', (name) => { name = String(name); return name === '' ? null : read().find((e) => e.id === name || (e.namespaceURI === 'http://www.w3.org/1999/xhtml' && e.getAttribute('name') === name)) || null; });
    own(Symbol.iterator, () => read()[Symbol.iterator]());
    const index = (k) => isIndexKey(k) ? +k : -1;
    return new Proxy(target, {
      get(t, k, r) { const i = index(k); return i >= 0 ? read()[i] : Reflect.get(t, k, r); },
      has(t, k) { const i = index(k); return i >= 0 ? i < read().length : Reflect.has(t, k); },
      set(t, k, v) { return index(k) >= 0 ? false : Reflect.set(t, k, v); },
      getOwnPropertyDescriptor(t, k) { const i = index(k); if (i >= 0) { const v = read()[i]; return v === undefined ? undefined : { value: v, writable: false, enumerable: true, configurable: true }; } return Reflect.getOwnPropertyDescriptor(t, k); },
      ownKeys(t) { return [...read().map((_, i) => String(i)), ...Reflect.ownKeys(t)]; },
    });
  }
  // select.selectedOptions: the same live collection.
  if (g.HTMLSelectElement) {
    const d = Object.getOwnPropertyDescriptor(g.HTMLSelectElement.prototype, 'selectedOptions');
    const native = d && d.get;
    if (native) {
      const lists = new WeakMap();
      Object.defineProperty(g.HTMLSelectElement.prototype, 'selectedOptions', {
        get: N.branded(g.HTMLSelectElement, function () {
          let l = lists.get(this);
          if (!l) { const el = this; l = liveHTMLCollection(() => Array.from(native.call(el))); lists.set(this, l); }
          return l;
        }, 'get', 'selectedOptions'),
        configurable: true, enumerable: true,
      });
    }
  }
  // `labels`: the same live NodeList for an element (null when it is not
  // labelable, as an <input type=hidden>).
  const labelLists = new WeakMap();
  for (const C of [g.HTMLInputElement, g.HTMLButtonElement, g.HTMLSelectElement, g.HTMLTextAreaElement]) {
    if (!C) continue;
    const d = Object.getOwnPropertyDescriptor(C.prototype, 'labels');
    const native = d && d.get;
    if (!native) continue;
    Object.defineProperty(C.prototype, 'labels', {
      get: N.branded(C, function () {
        if (native.call(this) === null) return null;
        let l = labelLists.get(this);
        if (!l) { const el = this; l = liveNodeList(() => Array.from(native.call(el) || [])); labelLists.set(this, l); }
        return l;
      }, 'get', 'labels'),
      configurable: true, enumerable: true,
    });
  }
  function labelsNow(el) {
    const out = [];
    const root = el.getRootNode();
    const labels = root.querySelectorAll ? root.querySelectorAll('label') : [];
    for (const l of labels) if (l.control === el) out.push(l);
    return out;
  }
  function labelsFor(el) {
    let l = labelLists.get(el);
    if (!l) { l = liveNodeList(() => labelsNow(el)); labelLists.set(el, l); }
    return l;
  }

  // ------------------------------------------------------------- tables

  const T = g.HTMLTableElement;
  if (T) {
    const childOf = (t, name) => Array.from(t.children).find((c) => c.localName === name) || null;
    acc(T, 'caption', function () { return childOf(this, 'caption'); }, function (c) { const old = childOf(this, 'caption'); if (old) old.remove(); if (c) this.prepend(c); });
    acc(T, 'tHead', function () { return childOf(this, 'thead'); }, function (h) { const old = childOf(this, 'thead'); if (old) old.remove(); if (h) this.insertBefore(h, Array.from(this.children).find((c) => !['caption', 'colgroup'].includes(c.localName)) || null); });
    acc(T, 'tFoot', function () { return childOf(this, 'tfoot'); }, function (f) { const old = childOf(this, 'tfoot'); if (old) old.remove(); if (f) this.appendChild(f); });
    method(T, 'createCaption', function () { return this.caption || this.insertBefore(document.createElement('caption'), this.firstChild); });
    method(T, 'deleteCaption', function () { const c = this.caption; if (c) c.remove(); });
    method(T, 'createTHead', function () { if (this.tHead) return this.tHead; const h = document.createElement('thead'); this.tHead = h; return h; });
    method(T, 'deleteTHead', function () { const h = this.tHead; if (h) h.remove(); });
    method(T, 'createTFoot', function () { if (this.tFoot) return this.tFoot; const f = document.createElement('tfoot'); this.appendChild(f); return f; });
    method(T, 'deleteTFoot', function () { const f = this.tFoot; if (f) f.remove(); });
    method(T, 'createTBody', function () { const b = document.createElement('tbody'); const bodies = Array.from(this.children).filter((c) => c.localName === 'tbody'); const last = bodies[bodies.length - 1]; this.insertBefore(b, last ? last.nextSibling : null); return b; });
    method(T, 'deleteRow', function (i) { const rows = this.rows; if (i === -1) i = rows.length - 1; if (i < 0 || i >= rows.length) { if (i === -1) return; throw domError(`The index provided (${i}) is outside the range of rows.`, 'IndexSizeError'); } rows[i].remove(); });
  }
  const TS = g.HTMLTableSectionElement;
  if (TS) {
    acc(TS, 'rows', function () { const l = Array.from(this.children).filter((c) => c.localName === 'tr'); return Object.setPrototypeOf(l, g.HTMLCollection.prototype); });
    method(TS, 'deleteRow', function (i) { const rows = this.rows; if (i === -1) i = rows.length - 1; if (i < 0 || i >= rows.length) { if (i === -1) return; throw domError('Index out of range.', 'IndexSizeError'); } rows[i].remove(); });
  }
  const TR = g.HTMLTableRowElement;
  if (TR) {
    acc(TR, 'sectionRowIndex', function () { const p = this.parentNode; return p ? Array.from(p.children).filter((c) => c.localName === 'tr').indexOf(this) : -1; });
    method(TR, 'deleteCell', function (i) { const cells = Array.from(this.children).filter((c) => c.localName === 'td' || c.localName === 'th'); if (i === -1) i = cells.length - 1; if (i < 0 || i >= cells.length) { if (i === -1) return; throw domError('Index out of range.', 'IndexSizeError'); } cells[i].remove(); });
  }
  const TC = g.HTMLTableCellElement;
  if (TC) {
    acc(TC, 'cellIndex', function () { const p = this.parentNode; return p && p.localName === 'tr' ? Array.from(p.children).filter((c) => c.localName === 'td' || c.localName === 'th').indexOf(this) : -1; });
    acc(TC, 'scope', function () { const v = (this.getAttribute('scope') || '').toLowerCase(); return ['row', 'col', 'rowgroup', 'colgroup'].includes(v) ? v : ''; }, function (v) { this.setAttribute('scope', v); });
    acc(TC, 'abbr', function () { return this.getAttribute('abbr') || ''; }, function (v) { this.setAttribute('abbr', v); });
  }

  // ------------------------------------------------------- media elements

  class TimeRanges {
    constructor() { ILLEGAL(); }
    get length() { return this[S].length; }
    start(i) { if (i >= this[S].length) throw domError(`The index provided (${i}) is greater than or equal to the maximum bound (${this[S].length}).`, 'IndexSizeError'); return this[S][i][0]; }
    end(i) { if (i >= this[S].length) throw domError(`The index provided (${i}) is greater than or equal to the maximum bound (${this[S].length}).`, 'IndexSizeError'); return this[S][i][1]; }
  }
  tag(TimeRanges, 'TimeRanges');
  const timeRanges = (list) => { const t = Object.create(TimeRanges.prototype); hidden(t, S, list || []); return t; };
  class MediaError {
    constructor() { ILLEGAL(); }
    get code() { return this[S].code; }
    get message() { return this[S].message; }
  }
  const MEDIA_ERR = { MEDIA_ERR_ABORTED: 1, MEDIA_ERR_NETWORK: 2, MEDIA_ERR_DECODE: 3, MEDIA_ERR_SRC_NOT_SUPPORTED: 4 };
  for (const [k, v] of Object.entries(MEDIA_ERR)) { Object.defineProperty(MediaError, k, { value: v, enumerable: true }); Object.defineProperty(MediaError.prototype, k, { value: v, enumerable: true }); }
  tag(MediaError, 'MediaError');

  // Track lists (empty: no media pipeline).
  function trackList(C) { const l = Object.create(C.prototype); hidden(l, S, []); return l; }
  class TrackListBase extends g.EventTarget {
    constructor() { super(); ILLEGAL(); }
    get length() { return this[S].length; }
    getTrackById(id) { return this[S].find((t) => t.id === String(id)) || null; }
    [Symbol.iterator]() { return this[S][Symbol.iterator](); }
  }
  class AudioTrackList extends TrackListBase {}
  class VideoTrackList extends TrackListBase { get selectedIndex() { return this[S].findIndex((t) => t.selected); } }
  class TextTrackList extends TrackListBase {}
  for (const [C, n, ev] of [[AudioTrackList, 'AudioTrackList', ['change', 'addtrack', 'removetrack']], [VideoTrackList, 'VideoTrackList', ['change', 'addtrack', 'removetrack']], [TextTrackList, 'TextTrackList', ['change', 'addtrack', 'removetrack']]]) {
    tag(C, n);
    N.installHandlers(C.prototype, ev);
  }
  // Remove the intermediate base from the prototype chain the inventory sees.
  Object.setPrototypeOf(AudioTrackList.prototype, g.EventTarget.prototype);
  Object.setPrototypeOf(VideoTrackList.prototype, g.EventTarget.prototype);
  Object.setPrototypeOf(TextTrackList.prototype, g.EventTarget.prototype);
  for (const C of [AudioTrackList, VideoTrackList, TextTrackList]) {
    for (const k of ['length', 'getTrackById', Symbol.iterator]) Object.defineProperty(C.prototype, k, Object.getOwnPropertyDescriptor(TrackListBase.prototype, k));
  }
  class AudioTrack { constructor() { ILLEGAL(); } get id() { return this[S].id; } get kind() { return this[S].kind; } get label() { return this[S].label; } get language() { return this[S].language; } get enabled() { return this[S].enabled; } set enabled(v) { this[S].enabled = !!v; } get sourceBuffer() { return null; } }
  class VideoTrack { constructor() { ILLEGAL(); } get id() { return this[S].id; } get kind() { return this[S].kind; } get label() { return this[S].label; } get language() { return this[S].language; } get selected() { return this[S].selected; } set selected(v) { this[S].selected = !!v; } get sourceBuffer() { return null; } }
  tag(AudioTrack, 'AudioTrack'); tag(VideoTrack, 'VideoTrack');

  // ------------------------------------------------------- text tracks
  // TextTrack / TextTrackCue / VTTCue, the <track> element's processing
  // model (fetching and parsing WebVTT) and automatic track selection.
  class TextTrackCueList {
    constructor() { ILLEGAL(); }
    get length() { return this[S].length; }
    getCueById(id) { id = String(id); return id === '' ? null : (this[S].find((c) => c[S].id === id) || null); }
    [Symbol.iterator]() { return this[S][Symbol.iterator](); }
  }
  tag(TextTrackCueList, 'TextTrackCueList');
  // A live list over `arr` (indexed reads only).
  const cueList = (arr) => {
    const l = Object.create(TextTrackCueList.prototype);
    hidden(l, S, arr);
    const index = (k) => isIndexKey(k) ? +k : -1;
    return new Proxy(l, {
      get(t, k) { const i = index(k); return i >= 0 ? arr[i] : Reflect.get(t, k, t); },
      set(t, k, v) { if (index(k) >= 0) return false; return Reflect.set(t, k, v); },
      defineProperty(t, k, d) { if (index(k) >= 0) return false; return Reflect.defineProperty(t, k, d); },
      has(t, k) { const i = index(k); return i >= 0 ? i < arr.length : Reflect.has(t, k); },
      getOwnPropertyDescriptor(t, k) { const i = index(k); if (i >= 0) return i < arr.length ? { value: arr[i], writable: false, enumerable: true, configurable: true } : undefined; return Reflect.getOwnPropertyDescriptor(t, k); },
      ownKeys(t) { return [...arr.map((_, i) => String(i)), ...Reflect.ownKeys(t)]; },
    });
  };
  // Text track cue order: start time, then end time descending, then
  // insertion order.
  let cueSerial = 0;
  function sortCues(arr) { arr.sort((a, b) => a[S].start - b[S].start || b[S].end - a[S].end || a[S].serial - b[S].serial); }
  const TRACK_KINDS = ['subtitles', 'captions', 'descriptions', 'chapters', 'metadata'];
  class TextTrack extends g.EventTarget {
    constructor() { super(); ILLEGAL(); }
    get kind() { const el = this[S].element; return el ? el.kind : this[S].kind; }
    get label() { const el = this[S].element; return el ? (el.getAttribute('label') ?? '') : this[S].label; }
    get language() { const el = this[S].element; return el ? (el.getAttribute('srclang') ?? '') : this[S].language; }
    get id() { const el = this[S].element; return el ? el.id : ''; }
    get inBandMetadataTrackDispatchType() { return ''; }
    get mode() { return this[S].mode; }
    set mode(v) {
      v = String(v);
      if (!['disabled', 'hidden', 'showing'].includes(v)) return;
      setTrackMode(this, v);
    }
    get cues() {
      const st = this[S];
      if (st.mode === 'disabled') return null;
      sortCues(st.cues);
      return st.cueList || (st.cueList = cueList(st.cues));
    }
    get activeCues() {
      const st = this[S];
      if (st.mode === 'disabled') return null;
      return st.activeList || (st.activeList = cueList(st.active));
    }
    addCue(c) {
      if (!(c instanceof TextTrackCue)) throw new TypeError("Failed to execute 'addCue' on 'TextTrack': parameter 1 is not of type 'TextTrackCue'.");
      const old = c[S].track;
      if (old === this) return;
      if (old) { const i = old[S].cues.indexOf(c); if (i >= 0) old[S].cues.splice(i, 1); }
      c[S].track = this;
      c[S].serial = ++cueSerial;
      this[S].cues.push(c);
      sortCues(this[S].cues);
      // During playback the new cue takes part at once.
      const media = this[S].element ? this[S].element.parentNode : this[S].media;
      if (media && watchedMedia.has(media) && !media.paused) timeMarchesOn(media, false);
    }
    removeCue(c) {
      if (!(c instanceof TextTrackCue)) throw new TypeError("Failed to execute 'removeCue' on 'TextTrack': parameter 1 is not of type 'TextTrackCue'.");
      const i = this[S].cues.indexOf(c);
      if (i < 0) throw domError('The specified cue is not listed in the TextTrack\'s list of cues.', 'NotFoundError');
      this[S].cues.splice(i, 1);
      const a = this[S].active.indexOf(c);
      if (a >= 0) this[S].active.splice(a, 1);
      c[S].track = null;
    }
  }
  tag(TextTrack, 'TextTrack');
  N.installHandlers(TextTrack.prototype, ['cuechange']);
  function newTextTrack(kind, label, language, element) {
    const t = Object.create(TextTrack.prototype);
    hidden(t, S, { kind: kind || 'subtitles', label: label ?? '', language: language ?? '', element: element || null, mode: element ? 'disabled' : 'hidden', cues: [], active: [], cueList: null, activeList: null, media: null });
    return t;
  }
  const finiteTime = (v, what) => { v = +v; if (!Number.isFinite(v)) throw new TypeError(`Failed to set the '${what}' property on 'TextTrackCue': The provided double value is non-finite.`); return v; };
  class TextTrackCue extends g.EventTarget {
    constructor() { super(); ILLEGAL(); }
    get track() { return this[S].track || null; }
    get id() { return this[S].id; } set id(v) { this[S].id = String(v); }
    get startTime() { return this[S].start; } set startTime(v) { this[S].start = finiteTime(v, 'startTime'); }
    get endTime() { return this[S].end; }
    // (unrestricted: +Infinity is an unbounded cue.)
    set endTime(v) { v = +v; this[S].end = v === Infinity ? v : finiteTime(v, 'endTime'); }
    get pauseOnExit() { return this[S].pause; } set pauseOnExit(v) { this[S].pause = !!v; }
  }
  tag(TextTrackCue, 'TextTrackCue');
  N.installHandlers(TextTrackCue.prototype, ['enter', 'exit']);
  const enumSet = (list) => (v) => list.includes(String(v)) ? String(v) : undefined;
  const VERTICAL = enumSet(['', 'rl', 'lr']), ALIGN = enumSet(['start', 'center', 'end', 'left', 'right']);
  const LINE_ALIGN = enumSet(['start', 'center', 'end']), POS_ALIGN = enumSet(['line-left', 'center', 'line-right', 'auto']);
  class VTTCue extends TextTrackCue {
    constructor(start, end, text) {
      if (arguments.length < 3) throw new TypeError(`Failed to construct 'VTTCue': 3 arguments required, but only ${arguments.length} present.`);
      const c = Object.create(new.target.prototype);
      hidden(c, S, { id: '', start: finiteTime(start, 'startTime'), end: +end === Infinity ? Infinity : finiteTime(end, 'endTime'), pause: false, text: String(text), track: null, serial: 0, vertical: '', snapToLines: true, line: 'auto', lineAlign: 'start', position: 'auto', positionAlign: 'auto', size: 100, align: 'center', region: null });
      return c;
    }
    get text() { return this[S].text; } set text(v) { this[S].text = String(v); }
    get vertical() { return this[S].vertical; } set vertical(v) { v = VERTICAL(v); if (v !== undefined) this[S].vertical = v; }
    get snapToLines() { return this[S].snapToLines; } set snapToLines(v) { this[S].snapToLines = !!v; }
    get line() { return this[S].line; }
    set line(v) { if (v === 'auto') { this[S].line = 'auto'; return; } v = +v; if (!Number.isFinite(v)) throw new TypeError("Failed to set the 'line' property on 'VTTCue': The provided double value is non-finite."); this[S].line = v; }
    get lineAlign() { return this[S].lineAlign; } set lineAlign(v) { v = LINE_ALIGN(v); if (v !== undefined) this[S].lineAlign = v; }
    get position() { return this[S].position; }
    set position(v) { if (v === 'auto') { this[S].position = 'auto'; return; } v = +v; if (!(v >= 0 && v <= 100)) throw domError(`The value provided (${v}) is outside the range [0, 100].`, 'IndexSizeError'); this[S].position = v; }
    get positionAlign() { return this[S].positionAlign; } set positionAlign(v) { v = POS_ALIGN(v); if (v !== undefined) this[S].positionAlign = v; }
    get size() { return this[S].size; }
    set size(v) { v = +v; if (!(v >= 0 && v <= 100)) throw domError(`The value provided (${v}) is outside the range [0, 100].`, 'IndexSizeError'); this[S].size = v; }
    get align() { return this[S].align; } set align(v) { v = ALIGN(v); if (v !== undefined) this[S].align = v; }
    get region() { return this[S].region; } set region(v) { this[S].region = v ?? null; }
    getCueAsHTML() { return cueTextToFragment(this[S].text); }
  }
  tag(VTTCue, 'VTTCue');

  // ------------------------------------------------- WebVTT parsing
  // Timestamp "(hh:)mm:ss.ttt" at `s[i]`: [seconds, next index] or null.
  function vttTimestamp(s, i) {
    const digits = () => { const st = i; while (i < s.length && s[i] >= '0' && s[i] <= '9') i++; return s.slice(st, i); };
    let hoursUnits = false;
    const d1 = digits();
    if (!d1) return null;
    if (d1.length !== 2 || +d1 > 59) hoursUnits = true;
    if (s[i] !== ':') return null;
    i++;
    const d2 = digits();
    if (d2.length !== 2) return null;
    let h = 0, m, sec;
    if (hoursUnits || s[i] === ':') {
      if (s[i] !== ':') return null;
      i++;
      const d3 = digits();
      if (d3.length !== 2) return null;
      h = +d1; m = +d2; sec = +d3;
    } else { m = +d1; sec = +d2; }
    if (s[i] !== '.') return null;
    i++;
    const d4 = digits();
    if (d4.length !== 3) return null;
    if (m > 59 || sec > 59) return null;
    return [h * 3600 + m * 60 + sec + +d4 / 1000, i];
  }
  const isVttSpace = (c) => c === ' ' || c === '\t' || c === '\n' || c === '\f' || c === '\r';
  // A timing line: [start, end, settings] or null.
  function vttTimings(line) {
    let i = 0;
    while (isVttSpace(line[i])) i++;
    const a = vttTimestamp(line, i);
    if (!a) return null;
    i = a[1];
    while (isVttSpace(line[i])) i++;
    if (line.slice(i, i + 3) !== '-->') return null;
    i += 3;
    while (isVttSpace(line[i])) i++;
    const b = vttTimestamp(line, i);
    if (!b) return null;
    i = b[1];
    // The timestamp must be followed by whitespace or the end.
    if (i < line.length && !isVttSpace(line[i])) return null;
    return [a[0], b[0], line.slice(i)];
  }
  function vttPercentage(v) { return /^\d+(\.\d+)?%$/.test(v) ? parseFloat(v) : null; }
  function vttSettings(cue, text) {
    const st = cue[S];
    for (const setting of text.split(/[ \t\n\f\r]+/)) {
      const colon = setting.indexOf(':');
      if (colon <= 0 || colon === setting.length - 1) continue;
      const name = setting.slice(0, colon), value = setting.slice(colon + 1);
      if (name === 'vertical') { if (value === 'rl' || value === 'lr') st.vertical = value; }
      else if (name === 'line') {
        const [linePos, align] = value.split(',');
        if (align !== undefined && !['start', 'center', 'end'].includes(align)) continue;
        let line;
        if (linePos.endsWith('%')) { line = vttPercentage(linePos); if (line === null || line > 100) continue; }
        else { if (!/^-?\d+(\.\d+)?$/.test(linePos)) continue; line = parseFloat(linePos); }
        st.line = line; st.snapToLines = !linePos.endsWith('%');
        if (align !== undefined) st.lineAlign = align;
      } else if (name === 'position') {
        const [pos, align] = value.split(',');
        if (align !== undefined && !['line-left', 'center', 'line-right'].includes(align)) continue;
        const p = vttPercentage(pos);
        if (p === null || p > 100) continue;
        st.position = p;
        if (align !== undefined) st.positionAlign = align;
      } else if (name === 'size') {
        const p = vttPercentage(value);
        if (p === null || p > 100) continue;
        st.size = p;
      } else if (name === 'align') {
        if (['start', 'center', 'end', 'left', 'right'].includes(value)) st.align = value;
      }
    }
  }
  // Parse a WebVTT file: the list of cues, or null without the signature.
  function parseWebVTT(input) {
    const text = input.replace(/\0/g, '�');
    const lines = text.split(/\r\n|\r|\n/);
    const first = lines[0];
    if (!/^(﻿)?WEBVTT([ \t].*)?$/.test(first)) return null;
    const cues = [];
    let i = 1;
    // The header runs to the first blank line; a line with "-->" there
    // starts the cue blocks.
    let headerDone = false;
    while (i < lines.length && !headerDone) {
      if (lines[i] === '') { headerDone = true; break; }
      if (lines[i].includes('-->')) break;
      i++;
    }
    while (i < lines.length) {
      while (i < lines.length && lines[i] === '') i++;
      if (i >= lines.length) break;
      // Collect a block.
      let count = 0, seenArrow = false, buffer = '', cue = null, hasCue = false;
      while (i < lines.length) {
        const line = lines[i];
        count++;
        if (line.includes('-->')) {
          if (count === 1 || (count === 2 && !seenArrow)) {
            seenArrow = true;
            i++;
            const t = vttTimings(line);
            if (t) {
              cue = new VTTCue(t[0], t[1], '');
              cue[S].id = buffer;
              vttSettings(cue, t[2]);
              hasCue = true;
            } else cue = null;
            buffer = '';
            continue;
          }
          break;
        }
        if (line === '') { i++; break; }
        if (!seenArrow && count === 1 && /^(NOTE|STYLE|REGION)([ \t]|$)/.test(line)) {
          // Comments, style and region blocks: skip to the blank line (a
          // later line with "-->" starts the next block).
          i++;
          while (i < lines.length && lines[i] !== '' && !lines[i].includes('-->')) i++;
          buffer = '';
          break;
        }
        if (buffer) buffer += '\n';
        buffer += line;
        i++;
      }
      if (hasCue && cue) { cue[S].text = buffer; cues.push(cue); }
    }
    return cues;
  }
  // The WebVTT cue text DOM construction rules (a DocumentFragment).
  const VTT_ENTITIES = { amp: '&', lt: '<', gt: '>', lrm: '‎', rlm: '‏', nbsp: ' ' };
  function decodeVttEntities(s) {
    if (!s.includes('&')) return s;
    const t = document.createElement('textarea');
    return s.replace(/&(#\d+;|#[xX][0-9a-fA-F]+;|[A-Za-z][A-Za-z0-9]*;?)/g, (m, e) => {
      const plain = e.replace(/;$/, '');
      if (VTT_ENTITIES[plain] !== undefined && e.endsWith(';')) return VTT_ENTITIES[plain];
      t.innerHTML = m;
      return t.value;
    });
  }
  function cueTextToFragment(text) {
    const frag = document.createDocumentFragment();
    if (text === '') { frag.appendChild(document.createTextNode('')); return frag; }
    let cur = frag;
    const stack = [];
    const tags = { c: 'span', i: 'i', b: 'b', u: 'u', ruby: 'ruby', rt: 'rt', v: 'span', lang: 'span' };
    let i = 0;
    while (i < text.length) {
      const lt = text.indexOf('<', i);
      const chunk = text.slice(i, lt < 0 ? text.length : lt);
      if (chunk) cur.appendChild(document.createTextNode(decodeVttEntities(chunk)));
      if (lt < 0) break;
      const gt = text.indexOf('>', lt);
      const raw = text.slice(lt + 1, gt < 0 ? text.length : gt);
      i = gt < 0 ? text.length : gt + 1;
      if (raw.startsWith('/')) {
        // (An end tag's name runs to the '>', with no whitespace skipped.)
        const name = raw.slice(1).split('.')[0];
        const k = stack.map((e) => e.vtt).lastIndexOf(name);
        if (k >= 0) { stack.length = k; cur = k === 0 ? frag : stack[k - 1].el; }
        continue;
      }
      if (/^\d/.test(raw)) {
        const ts = vttTimestamp(raw, 0);
        if (ts && ts[1] === raw.length) cur.appendChild(document.createProcessingInstruction('timestamp', raw));
        continue;
      }
      const m = /^([^\s.]+)((?:\.[^\s.]+)*)(?:[ \t\n\f\r]+([\s\S]*))?$/.exec(raw);
      if (!m || !(m[1] in tags)) continue;
      const name = m[1];
      if (name === 'rt' && !stack.some((e) => e.vtt === 'ruby')) continue;
      const el = document.createElement(tags[name]);
      const classes = m[2] ? m[2].slice(1).split('.').filter(Boolean) : [];
      if (classes.length) el.className = classes.join(' ');
      const annotation = (m[3] || '').trim();
      if (name === 'v') el.title = decodeVttEntities(annotation);
      if (name === 'lang') el.lang = annotation;
      cur.appendChild(el);
      stack.push({ vtt: name, el });
      cur = el;
    }
    return frag;
  }

  // ------------------------------------------ the <track> element
  const TRACK_NONE = 0, TRACK_LOADING = 1, TRACK_LOADED = 2, TRACK_ERROR = 3;
  const trackOfElement = new WeakMap();
  function trackState(el) {
    let ts = trackOfElement.get(el);
    if (!ts) {
      const k = (el.getAttribute('kind') || '').toLowerCase();
      const kind = el.hasAttribute('kind') ? (TRACK_KINDS.includes(k) ? k : 'metadata') : 'subtitles';
      ts = { track: newTextTrack(kind, '', '', el), readyState: TRACK_NONE, gen: 0, media: null, loadedUrl: null };
      trackOfElement.set(el, ts);
    }
    return ts;
  }
  const elementTrack = (el) => trackState(el).track;
  const isMedia = (n) => n && n.namespaceURI === 'http://www.w3.org/1999/xhtml' && (n.localName === 'video' || n.localName === 'audio');
  function fireSimple(target, type) { target.dispatchEvent(new Event(type)); }
  // Start the track processing model (fetch and parse its WebVTT file).
  function startTrackLoad(el, force) {
    const ts = trackState(el);
    if (!isMedia(el.parentNode)) return;
    if (ts.track[S].mode === 'disabled') return;
    const src = el.getAttribute('src');
    const url = src ? el.src : '';
    if (!force && (ts.readyState === TRACK_LOADING || ts.readyState === TRACK_LOADED || ts.readyState === TRACK_ERROR) && ts.loadedUrl === url) return;
    const gen = ++ts.gen;
    ts.loadedUrl = url;
    ts.readyState = TRACK_LOADING;
    ts.visibleState = ts.visibleState ?? TRACK_NONE;
    // The readiness state becomes "loading" at the next stable state.
    queueMicrotask(() => { if (gen === ts.gen) ts.visibleState = null; });
    const fail = () => {
      if (gen !== ts.gen) return;
      ts.readyState = TRACK_ERROR;
      fireSimple(el, 'error');
    };
    if (!url) { setTimeout(fail, 0); return; }
    let fetched;
    try { fetched = g.fetch(url, { credentials: 'same-origin' }); } catch (e) { setTimeout(fail, 0); return; }
    fetched.then((r) => (r.ok ? r.arrayBuffer() : Promise.reject(new Error('HTTP ' + r.status)))).then((buf) => {
      if (gen !== ts.gen) return;
      const cues = parseWebVTT(new TextDecoder('utf-8').decode(buf));
      if (!cues) return fail();
      for (const c of cues) ts.track.addCue(c);
      ts.readyState = TRACK_LOADED;
      fireSimple(el, 'load');
    }, fail);
  }
  function setTrackMode(track, mode) {
    const st = track[S];
    if (st.mode === mode) return;
    st.mode = mode;
    if (st.element && mode !== 'disabled') startTrackLoad(st.element, false);
    const media = st.element ? st.element.parentNode : st.media;
    if (isMedia(media)) queueTrackChange(media);
  }
  // One `change` event per task at a media element's TextTrackList.
  const changeQueued = new WeakSet();
  function queueTrackChange(media) {
    if (changeQueued.has(media)) return;
    changeQueued.add(media);
    setTimeout(() => { changeQueued.delete(media); media.textTracks.dispatchEvent(new Event('change')); }, 0);
  }
  function fireTrackEvent(media, type, track) {
    setTimeout(() => {
      const ev = new g.TrackEvent(type, { track });
      media.textTracks.dispatchEvent(ev);
    }, 0);
  }
  // Automatic text track selection for a media element (queued as a task).
  const selectionQueued = new WeakSet();
  function queueTrackSelection(media) {
    if (selectionQueued.has(media)) return;
    selectionQueued.add(media);
    setTimeout(() => {
      selectionQueued.delete(media);
      const tracks = [];
      for (let c = media.firstElementChild; c; c = c.nextElementSibling) if (c.localName === 'track' && c.namespaceURI === 'http://www.w3.org/1999/xhtml') tracks.push(c);
      const choose = (kinds) => {
        const group = tracks.filter((t) => kinds.includes(elementTrack(t).kind));
        if (group.some((t) => elementTrack(t).mode === 'showing')) return;
        const pick = group.find((t) => t.hasAttribute('default') && elementTrack(t).mode === 'disabled');
        if (pick) setTrackMode(elementTrack(pick), 'showing');
      };
      choose(['subtitles', 'captions']);
      choose(['descriptions']);
      for (const t of tracks) {
        const tt = elementTrack(t);
        if ((tt.kind === 'chapters' || tt.kind === 'metadata') && t.hasAttribute('default') && tt.mode === 'disabled') setTrackMode(tt, 'hidden');
      }
    }, 0);
  }
  // Parser-created <track> children of media elements.
  if (g.document && g.document.addEventListener) {
    const scanTracks = () => {
      for (const t of document.querySelectorAll('video > track, audio > track')) if (!trackState(t).media) N.trackMutation(t, 'trackinserted');
    };
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', scanTracks); else queueMicrotask(scanTracks);
  }
  // "Time marches on": update the active cues of a media element's
  // showing and hidden text tracks for its current playback position,
  // firing enter / exit at cues (missed cues included, in time order) and
  // cuechange at tracks and their <track> elements.
  const lastTimes = new WeakMap();
  const watchedMedia = new WeakSet();
  function watchMedia(media) {
    if (!media || watchedMedia.has(media)) return;
    watchedMedia.add(media);
    const run = () => timeMarchesOn(media, false);
    for (const type of ['timeupdate', 'playing', 'pause', 'ended']) media.addEventListener(type, run);
    media.addEventListener('seeked', () => timeMarchesOn(media, true));
  }
  function timeMarchesOn(media, seeked) {
    const now = media.currentTime;
    const last = lastTimes.has(media) ? lastTimes.get(media) : 0;
    lastTimes.set(media, now);
    const forward = !seeked && now >= last;
    const events = [];
    for (const track of Array.from(media.textTracks)) {
      const st = track[S];
      if (!st || st.mode === 'disabled') continue;
      const active = st.cues.filter((c) => c[S].start <= now && now < c[S].end);
      const entered = active.filter((c) => !st.active.includes(c));
      const exited = st.active.filter((c) => !active.includes(c));
      // Cues that started and ended between the two positions.
      const missed = forward ? st.cues.filter((c) => !active.includes(c) && !st.active.includes(c) && c[S].start >= last && c[S].end <= now && c[S].start < now) : [];
      if (!entered.length && !exited.length && !missed.length) continue;
      for (const c of missed) { events.push([c[S].start, 'enter', c, track]); events.push([c[S].end, 'exit', c, track]); }
      for (const c of entered) events.push([c[S].start, 'enter', c, track]);
      for (const c of exited) events.push([c[S].end, 'exit', c, track]);
      st.active.length = 0;
      st.active.push(...active);
      sortCues(st.active);
      if (!media.paused && (exited.some((c) => c[S].pause) || missed.some((c) => c[S].pause))) media.pause();
    }
    if (!events.length) return;
    events.sort((a, b) => a[0] - b[0] || (a[1] === 'exit' ? -1 : 1) - (b[1] === 'exit' ? -1 : 1));
    setTimeout(() => {
      const changed = new Set();
      for (const [, type, cue, track] of events) { cue.dispatchEvent(new Event(type)); changed.add(track); }
      for (const track of changed) {
        track.dispatchEvent(new Event('cuechange'));
        const el = track[S].element;
        if (el) el.dispatchEvent(new Event('cuechange'));
      }
    }, 0);
  }
  N.trackMutation = function (el, what) {
    const ts = trackState(el);
    if (what === 'trackinserted') {
      const media = el.parentNode;
      if (!isMedia(media)) return;
      ts.media = media;
      watchMedia(media);
      fireTrackEvent(media, 'addtrack', ts.track);
      queueTrackSelection(media);
      if (ts.track[S].mode !== 'disabled') startTrackLoad(el, false);
    } else if (what === 'trackremoved') {
      const media = ts.media;
      if (media && el.parentNode !== media) {
        ts.media = null;
        fireTrackEvent(media, 'removetrack', ts.track);
      }
    } else if (what === 'tracksrc') {
      // A new URL: forget the cues and load again.
      if (ts.readyState !== TRACK_NONE || ts.track[S].mode !== 'disabled') {
        const st = ts.track[S];
        for (const c of st.cues) c[S].track = null;
        st.cues.length = 0;
        st.active.length = 0;
        ts.readyState = TRACK_NONE;
        ts.gen++;
        ts.loadedUrl = null;
        startTrackLoad(el, true);
      }
    }
  };
  const ME = g.HTMLMediaElement;
  if (ME) {
    const NET = { NETWORK_EMPTY: 0, NETWORK_IDLE: 1, NETWORK_LOADING: 2, NETWORK_NO_SOURCE: 3, HAVE_NOTHING: 0, HAVE_METADATA: 1, HAVE_CURRENT_DATA: 2, HAVE_FUTURE_DATA: 3, HAVE_ENOUGH_DATA: 4 };
    for (const [k, v] of Object.entries(NET)) { Object.defineProperty(ME, k, { value: v, enumerable: true }); Object.defineProperty(ME.prototype, k, { value: v, enumerable: true, configurable: true }); }
    const media = new WeakMap();
    const ms = (el) => { let m = media.get(el); if (!m) { m = { audio: trackList(AudioTrackList), video: trackList(VideoTrackList), text: trackList(TextTrackList), rate: 1, defaultRate: 1, srcObject: null, preservesPitch: true, time: 0, paused: true, volume: 1, muted: null }; media.set(el, m); } return m; };
    // Replace the inert data properties with spec-shaped accessors.
    for (const k of ['paused', 'ended', 'duration', 'currentTime', 'volume', 'playbackRate', 'readyState', 'networkState', 'seeking', 'videoWidth', 'videoHeight', 'error']) delete ME.prototype[k];
    acc(ME, 'paused', function () { return ms(this).paused; });
    acc(ME, 'ended', function () { return false; });
    acc(ME, 'duration', function () { return NaN; });
    acc(ME, 'currentTime', function () { return ms(this).time; }, function (v) { ms(this).time = +v || 0; });
    acc(ME, 'volume', function () { return ms(this).volume; }, function (v) { v = +v; if (!(v >= 0 && v <= 1)) throw domError(`The volume provided (${v}) is outside the range [0, 1].`, 'IndexSizeError'); ms(this).volume = v; this.dispatchEvent(new Event('volumechange')); });
    acc(ME, 'muted', function () { const m = ms(this); return m.muted === null ? this.hasAttribute('muted') : m.muted; }, function (v) { ms(this).muted = !!v; this.dispatchEvent(new Event('volumechange')); });
    acc(ME, 'playbackRate', function () { return ms(this).rate; }, function (v) { ms(this).rate = +v; this.dispatchEvent(new Event('ratechange')); });
    acc(ME, 'defaultPlaybackRate', function () { return ms(this).defaultRate; }, function (v) { ms(this).defaultRate = +v; });
    acc(ME, 'readyState', function () { return 0; });
    acc(ME, 'networkState', function () { return this.currentSrc ? 3 : 0; });
    acc(ME, 'seeking', function () { return false; });
    acc(ME, 'error', function () { return null; });
    acc(ME, 'preservesPitch', function () { return ms(this).preservesPitch; }, function (v) { ms(this).preservesPitch = !!v; });
    acc(ME, 'defaultMuted', function () { return this.hasAttribute('muted'); }, function (v) { this.toggleAttribute('muted', !!v); });
    acc(ME, 'srcObject', function () { return ms(this).srcObject; }, function (v) { ms(this).srcObject = v; });
    acc(ME, 'buffered', function () { return timeRanges([]); });
    acc(ME, 'played', function () { return timeRanges([]); });
    acc(ME, 'seekable', function () { return timeRanges([]); });
    acc(ME, 'audioTracks', function () { return ms(this).audio; });
    acc(ME, 'videoTracks', function () { return ms(this).video; });
    // The element's text tracks: its <track> children's (in tree order),
    // then the ones added with addTextTrack(); also readable by index.
    acc(ME, 'textTracks', function () {
      const m = ms(this);
      const list = m.text, arr = list[S];
      const added = m.addedText || (m.addedText = []);
      const now = [];
      for (let c = this.firstElementChild; c; c = c.nextElementSibling) if (c.localName === 'track' && c.namespaceURI === 'http://www.w3.org/1999/xhtml') now.push(elementTrack(c));
      now.push(...added);
      for (let i = now.length; i < arr.length; i++) delete list[i];
      arr.length = 0;
      arr.push(...now);
      for (let i = 0; i < now.length; i++) Object.defineProperty(list, i, { value: now[i], enumerable: true, configurable: true });
      return list;
    });
    acc(ME, 'loading', function () { const v = (this.getAttribute('loading') || '').toLowerCase(); return v === 'lazy' ? 'lazy' : 'eager'; }, function (v) { this.setAttribute('loading', v); });
    acc(ME, 'sinkId', function () { return ''; });
    acc(ME, 'mediaKeys', function () { return null; });
    acc(ME, 'remote', function () { return null; });
    acc(ME, 'disableRemotePlayback', function () { return this.hasAttribute('disableremoteplayback'); }, function (v) { this.toggleAttribute('disableremoteplayback', !!v); });
    method(ME, 'fastSeek', function (t) { this.currentTime = t; });
    method(ME, 'getStartDate', function () { return new Date(NaN); });
    method(ME, 'setSinkId', function () { return Promise.resolve(); });
    method(ME, 'setMediaKeys', function () { return Promise.resolve(); });
    method(ME, 'captureStream', function () { return null; }, true);
    // No audio/video output: playback is refused like an unsupported source.
    method(ME, 'play', function () {
      const el = this;
      return new Promise((resolve, reject) => {
        setTimeout(() => { el.dispatchEvent(new Event('error')); reject(domError('The element has no supported sources.', 'NotSupportedError')); }, 0);
      });
    }, true);
    method(ME, 'pause', function () { const m = ms(this); if (!m.paused) { m.paused = true; this.dispatchEvent(new Event('pause')); } }, true);
    method(ME, 'load', function () { ms(this).time = 0; this.dispatchEvent(new Event('emptied')); }, true);
    method(ME, 'canPlayType', function () { return ''; }, true);
    method(ME, 'addTextTrack', function (kind, label = '', language = '') {
      kind = String(kind);
      if (!TRACK_KINDS.includes(kind)) throw new TypeError(`Failed to execute 'addTextTrack' on 'HTMLMediaElement': The provided value '${kind}' is not a valid enum value of type TextTrackKind.`);
      const t = newTextTrack(kind, String(label), String(language), null);
      t[S].media = this;
      watchMedia(this);
      const m = ms(this);
      (m.addedText || (m.addedText = [])).push(t);
      m.text[S].push(t);
      fireTrackEvent(this, 'addtrack', t);
      return t;
    }, true);
  }
  if (g.HTMLVideoElement) {
    const V = g.HTMLVideoElement;
    acc(V, 'videoWidth', function () { return 0; });
    acc(V, 'videoHeight', function () { return 0; });
    method(V, 'getVideoPlaybackQuality', function () { return { creationTime: performance.now(), droppedVideoFrames: 0, totalVideoFrames: 0, corruptedVideoFrames: 0 }; });
    // requestVideoFrameCallback: runs on the first animation frame at which the video has a
    // current frame (readyState >= HAVE_CURRENT_DATA); ids map to the pending rAF handle.
    const videoFrameCallbacks = new Map();
    let nextVideoFrameId = 1, presentedFrames = 0;
    method(V, 'requestVideoFrameCallback', function (cb) {
      if (typeof cb !== 'function') throw new TypeError("Failed to execute 'requestVideoFrameCallback' on 'HTMLVideoElement': parameter 1 is not of type 'Function'.");
      const id = nextVideoFrameId++, video = this;
      const tick = (now) => {
        if (!videoFrameCallbacks.has(id)) return;
        if (video.readyState < 2) { videoFrameCallbacks.set(id, requestAnimationFrame(tick)); return; }
        videoFrameCallbacks.delete(id);
        presentedFrames++;
        cb(now, { presentationTime: now, expectedDisplayTime: now, width: video.videoWidth, height: video.videoHeight, mediaTime: video.currentTime, presentedFrames, processingDuration: 0 });
      };
      videoFrameCallbacks.set(id, requestAnimationFrame(tick));
      return id;
    });
    method(V, 'cancelVideoFrameCallback', function (id) { const h = videoFrameCallbacks.get(id); if (h !== undefined) { cancelAnimationFrame(h); videoFrameCallbacks.delete(id); } });
    method(V, 'requestPictureInPicture', function () { return Promise.reject(domError('Picture-in-Picture is not available.', 'NotSupportedError')); });
    acc(V, 'disablePictureInPicture', function () { return this.hasAttribute('disablepictureinpicture'); }, function (v) { this.toggleAttribute('disablepictureinpicture', !!v); });
  }
  if (g.HTMLAudioElement) {
    const AudioCtor = function Audio(src) {
      const a = document.createElement('audio');
      a.setAttribute('preload', 'auto');
      if (src !== undefined) a.src = src;
      return a;
    };
    AudioCtor.prototype = g.HTMLAudioElement.prototype;
    define('Audio', AudioCtor);
  }
  if (g.HTMLTrackElement) {
    const TE = g.HTMLTrackElement;
    for (const [k, v] of Object.entries({ NONE: 0, LOADING: 1, LOADED: 2, ERROR: 3 })) { Object.defineProperty(TE, k, { value: v, enumerable: true }); Object.defineProperty(TE.prototype, k, { value: v, enumerable: true, configurable: true }); }
    acc(TE, 'readyState', function () { const ts = trackState(this); return ts.visibleState ?? ts.readyState; });
    acc(TE, 'track', function () { return elementTrack(this); });
  }

  // ------------------------------------------------------------ templates

  const TPL = g.HTMLTemplateElement;
  if (TPL) {
    acc(TPL, 'shadowRootMode', function () { const v = (this.getAttribute('shadowrootmode') || '').toLowerCase(); return v === 'open' || v === 'closed' ? v : ''; }, function (v) { this.setAttribute('shadowrootmode', v); });
    acc(TPL, 'shadowRootDelegatesFocus', function () { return this.hasAttribute('shadowrootdelegatesfocus'); }, function (v) { this.toggleAttribute('shadowrootdelegatesfocus', !!v); });
    acc(TPL, 'shadowRootClonable', function () { return this.hasAttribute('shadowrootclonable'); }, function (v) { this.toggleAttribute('shadowrootclonable', !!v); });
    acc(TPL, 'shadowRootSerializable', function () { return this.hasAttribute('shadowrootserializable'); }, function (v) { this.toggleAttribute('shadowrootserializable', !!v); });
    acc(TPL, 'shadowRootSlotAssignment', function () { return (this.getAttribute('shadowrootslotassignment') || '').toLowerCase() === 'manual' ? 'manual' : 'named'; }, function (v) { this.setAttribute('shadowrootslotassignment', v); });
    acc(TPL, 'shadowRootCustomElementRegistry', function () { return this.getAttribute('shadowrootcustomelementregistry'); }, function (v) { if (v === null) this.removeAttribute('shadowrootcustomelementregistry'); else this.setAttribute('shadowrootcustomelementregistry', v); });
  }
  if (g.HTMLScriptElement) {
    g.HTMLScriptElement.supports = function (type) { return ['classic', 'module', 'importmap', 'speculationrules'].includes(String(type)); };
    acc(g.HTMLScriptElement, 'htmlFor', function () { return this.getAttribute('for') || ''; }, function (v) { this.setAttribute('for', v); });
    acc(g.HTMLScriptElement, 'event', function () { return this.getAttribute('event') || ''; }, function (v) { this.setAttribute('event', v); });
  }
  for (const C of [g.HTMLScriptElement, g.HTMLLinkElement, g.HTMLStyleElement].filter(Boolean)) {
    acc(C, 'blocking', function () { return makeTokenList(this, 'blocking'); }, function (v) { this.setAttribute('blocking', v); });
  }
  if (g.HTMLCanvasElement) method(g.HTMLCanvasElement, 'transferControlToOffscreen', function () { return new g.OffscreenCanvas(this.width, this.height); });
  if (g.HTMLImageElement) {
    // decode(): settles with the element's load / error.
    method(g.HTMLImageElement, 'decode', function decode() {
      const img = this;
      const DecodeException = N.incumbentWindow().DOMException;
      return new Promise((resolve, reject) => {
        const encodingError = () => reject(new DecodeException('The source image cannot be decoded.', 'EncodingError'));
        // Image requests can change or lose their document during this task.
        queueMicrotask(() => {
          if (!img.ownerDocument.defaultView) { encodingError(); return; }
          if (img.complete) {
            if (img.naturalWidth || !img.getAttribute('src')) resolve();
            else encodingError();
            return;
          }
          const loaded = () => {
            img.removeEventListener('error', failed);
            if (img.ownerDocument.defaultView) resolve();
            else encodingError();
          };
          const failed = () => {
            img.removeEventListener('load', loaded);
            encodingError();
          };
          img.addEventListener('load', loaded, { once: true });
          img.addEventListener('error', failed, { once: true });
        });
      });
    }, true);
    acc(g.HTMLImageElement, 'x', function () { return Math.round(this.getBoundingClientRect().left + scrollX); });
    acc(g.HTMLImageElement, 'y', function () { return Math.round(this.getBoundingClientRect().top + scrollY); });
  }
  // HTMLHyperlinkElementUtils: the components of the element's URL (null
  // without an href or when it does not parse), and setters that run the
  // URL setter and write the result back to the href attribute.
  const hyperlinkURL = (el) => {
    const h = el.getAttribute('href');
    if (h === null) return null;
    try { return new URL(h, el.baseURI); } catch (e) { return null; }
  };
  for (const C of [g.HTMLAnchorElement, g.HTMLAreaElement, g.MathMLAnchorElement]) {
    if (!C) continue;
    for (const k of ['protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'origin', 'username', 'password']) {
      const set = k === 'origin' ? undefined : function (v) {
        const u = hyperlinkURL(this);
        if (!u) return;
        u[k] = v;
        this.setAttribute('href', u.href);
      };
      // Native getters without a setter (the anchor's) get this one:
      // `a.hash = '#x'` must update the href, not throw in strict code.
      const d = Object.getOwnPropertyDescriptor(C.prototype, k);
      if (d && d.get && !d.set && set) { Object.defineProperty(C.prototype, k, { get: d.get, set: N.branded(C, set, 'set', k), configurable: true, enumerable: true }); continue; }
      acc(C, k, function () {
        const u = hyperlinkURL(this);
        if (!u) return k === 'protocol' ? ':' : '';
        return u[k];
      }, set);
    }
  }
  if (g.HTMLAreaElement) {
    acc(g.HTMLAreaElement, 'relList', function () { return makeTokenList(this, 'rel'); });
    method(g.HTMLAreaElement, 'toString', N.branded(g.HTMLAreaElement, function () { return this.href; }, 'method', 'toString'));
  }
  if (g.HTMLMapElement) acc(g.HTMLMapElement, 'areas', function () { return Object.setPrototypeOf(Array.from(this.querySelectorAll('area')), g.HTMLCollection.prototype); });
  if (g.HTMLDataListElement) acc(g.HTMLDataListElement, 'options', function () { return Object.setPrototypeOf(Array.from(this.querySelectorAll('option')), g.HTMLCollection.prototype); });
  if (g.HTMLOptGroupElement) acc(g.HTMLOptGroupElement, 'label', function () { return this.getAttribute('label') || ''; }, function (v) { this.setAttribute('label', v); });
  if (g.HTMLLabelElement) acc(g.HTMLLabelElement, 'form', function () { const c = this.control; return c ? c.form || null : null; });
  acc(g.HTMLLegendElement, 'form', function () {
    const fieldset = this.parentElement;
    return fieldset && fieldset.localName === 'fieldset' && fieldset.namespaceURI === 'http://www.w3.org/1999/xhtml'
      ? fieldset.form : null;
  });
  if (g.HTMLSelectedContentElement) void 0;
  if (g.HTMLDialogElement) {
    acc(g.HTMLDialogElement, 'returnValue', function () { return this[SRV] || ''; }, function (v) { this[SRV] = String(v); });
    N.setFactory('dialogReturnValue', (dialog, value) => { dialog[SRV] = value; });
  }
  if (g.HTMLDetailsElement) acc(g.HTMLDetailsElement, 'name', function () { return this.getAttribute('name') || ''; }, function (v) { this.setAttribute('name', v); });

  // ---------------------------------------------------- HTMLElement misc

  const pendingPopoverToggles = new WeakMap();
  const showingPopovers = new WeakSet();
  const hidingPopovers = new WeakSet();
  const closingPopoverStacks = new WeakSet();
  const previousPopoverFocus = new WeakMap();
  const ToggleEventCtor = g.ToggleEvent;
  function queuePopoverToggle(element, oldState, newState, source, coalesce = true) {
    const pending = coalesce ? pendingPopoverToggles.get(element) : null;
    if (pending) {
      oldState = pending.oldState;
      clearTimeout(pending.timer);
    }
    const timer = setTimeout(() => {
      if (pendingPopoverToggles.get(element)?.timer === timer) pendingPopoverToggles.delete(element);
      element.dispatchEvent(new ToggleEventCtor('toggle', {oldState, newState, source}));
    }, 0);
    if (coalesce) pendingPopoverToggles.set(element, {oldState, timer});
  }
  function checkPopover(element, open, attributeChanged) {
    if (element.popover === null && !attributeChanged) throw domError('The element has no popover attribute.', 'NotSupportedError');
    if (N.popoverState(element) === open) return false;
    if (open && (!element.isConnected || !element.ownerDocument.defaultView) ||
        element.matches(':modal') || element.ownerDocument.fullscreenElement === element)
      throw domError('The element cannot change its popover state.', 'InvalidStateError');
    return true;
  }
  function checkPopoverDocument(element, doc, reportDocumentChange) {
    if (element.ownerDocument === doc) return true;
    if (reportDocumentChange) throw domError('The popover moved to a different document.', 'InvalidStateError');
    return false;
  }
  function dismissPopoverStack(doc, mode, keep, restoreFocus) {
    const stack = N.openPopovers(doc, mode);
    for (let i = stack.length - 1; i >= 0 && stack[i] !== keep; i--) {
      if (stack[i].ownerDocument === doc && N.popoverState(stack[i])) {
        changePopover(stack[i], false, null, {restoreFocus});
      }
    }
  }
  function changePopover(element, open, source, {restoreFocus = true, attributeChanged = false, reportDocumentChange = false} = {}) {
    const transitions = open ? showingPopovers : hidingPopovers;
    if (transitions.has(element) || !checkPopover(element, open, attributeChanged)) return;
    const oldState = open ? 'closed' : 'open', newState = open ? 'open' : 'closed';
    const doc = element.ownerDocument;
    if (open && element.popover !== 'manual' && closingPopoverStacks.has(doc))
      throw domError('The popover stack is being dismissed.', 'InvalidStateError');
    const closingMode = open ? null : N.popoverOpenMode(element);
    const markClosing = !open && closingMode !== 'manual' && !closingPopoverStacks.has(doc);
    if (markClosing) closingPopoverStacks.add(doc);
    transitions.add(element);
    try {
      let ancestor = null;
      const fireBeforeToggle = () => element.dispatchEvent(new ToggleEventCtor('beforetoggle', {oldState,newState,source,cancelable:open}));
      if (open) {
        if (!fireBeforeToggle() || !checkPopover(element, true) || !checkPopoverDocument(element, doc, reportDocumentChange)) return;
        const mode = element.popover;
        if (mode !== 'manual') {
          ancestor = N.popoverAncestor(element, source);
          const ancestorMode = ancestor === null ? null : N.popoverOpenMode(ancestor);
          dismissPopoverStack(doc, 'hint', ancestor, false);
          if (mode === 'auto' && ancestorMode !== 'hint') dismissPopoverStack(doc, 'auto', ancestor, false);
          if (element.popover !== mode) throw domError('The popover mode changed while updating the top layer.', 'InvalidStateError');
        }
      } else {
        if (closingMode === 'hint') dismissPopoverStack(doc, 'hint', element, restoreFocus);
        if (closingMode === 'auto') {
          if (N.popoverHintParent(doc) === element) dismissPopoverStack(doc, 'hint', null, restoreFocus);
          dismissPopoverStack(doc, 'auto', element, restoreFocus);
        }
        if (!N.popoverState(element) || !checkPopoverDocument(element, doc, reportDocumentChange)) return;
        fireBeforeToggle();
      }
      if (open ? !checkPopover(element, true) : !N.popoverState(element)) return;
      if (!checkPopoverDocument(element, doc, reportDocumentChange)) return;
      const firstInStack = open && element.popover !== 'manual' &&
        !N.openPopovers(doc, 'hint').length && !N.openPopovers(doc, 'auto').length;
      const focused = firstInStack ? N.topLayerFocusedElement(element) : null;
      N.popoverState(element, open, source, ancestor);
      if (open) {
        if (firstInStack) previousPopoverFocus.set(element, focused);
        N.updatePopoverFocus(element, true);
      } else {
        const previous = previousPopoverFocus.get(element);
        previousPopoverFocus.delete(element);
        N.updatePopoverFocus(element, false, restoreFocus ? previous : null);
      }
      // Focusing can synchronously hide the newly opened element. Its
      // close task is already queued and must be delivered separately.
      queuePopoverToggle(element, oldState, newState, source, !open || N.popoverState(element));
    } finally {
      transitions.delete(element);
      if (markClosing) closingPopoverStacks.delete(doc);
    }
  }
  N.setFactory('popoverAttributeChanged', (element) => { changePopover(element, false, null, {attributeChanged: true}); });
  N.setFactory('popoverCommand', (target, source, command) => {
    if (target.popover === null) return;
    const open = command === 'show-popover' || command === 'toggle-popover' && !N.popoverState(target);
    if (!target.matches(':modal') && target.ownerDocument.fullscreenElement !== target) changePopover(target, open, source);
  });
  N.setFactory('popoverAction', (element, dismiss, restoreFocus) => {
    if (dismiss) { changePopover(element, false, null, {restoreFocus}); return true; }
    const target = element.popoverTargetElement;
    if (!target || target.popover == null || element.matches(':disabled')) return false;
    const action = element.popoverTargetAction;
    const open = action === 'show' || (action !== 'hide' && !N.popoverState(target));
    changePopover(target, open, element);
    return true;
  });
  const elementNamespace = Object.getOwnPropertyDescriptor(E.prototype, 'namespaceURI').get;
  function popoverSource(opts) {
    const source = opts?.source;
    if (source === undefined) return null;
    if (elementNamespace.call(source) !== 'http://www.w3.org/1999/xhtml')
      throw new TypeError('Expected an HTMLElement source');
    return source;
  }
  method(HE, 'showPopover', function (options = {}) {
    if (options != null && typeof options !== 'object' && typeof options !== 'function')
      throw new TypeError('Expected a ShowPopoverOptions dictionary');
    changePopover(this, true, popoverSource(options), {reportDocumentChange: true});
  }, true);
  method(HE, 'hidePopover', function () { changePopover(this, false, null, {reportDocumentChange: true}); }, true);
  method(HE, 'togglePopover', function (options) {
    const dictionary = options == null || typeof options === 'object' || typeof options === 'function';
    const force = dictionary ? options?.force : options;
    const source = dictionary ? popoverSource(options) : null;
    const showing = N.popoverState(this);
    if (showing && (force === undefined || !force)) {
      changePopover(this, false, null, {reportDocumentChange: true});
    } else if (force === undefined || force) {
      changePopover(this, true, source, {reportDocumentChange: true});
    } else {
      checkPopover(this, true, false);
    }
    return N.popoverState(this);
  }, true);

  // -------------------------------------------------------- DOMStringMap

  class DOMStringMap { constructor() { ILLEGAL(); } }
  tag(DOMStringMap, 'DOMStringMap');
  define('DOMStringMap', DOMStringMap);
  const datasetDesc = Object.getOwnPropertyDescriptor(HE.prototype, 'dataset');
  if (datasetDesc && datasetDesc.get) {
    for (const C of [HE, g.SVGElement, g.MathMLElement].filter(Boolean)) {
      Object.defineProperty(C.prototype, 'dataset', {
        get() { const d = datasetDesc.get.call(this); try { if (Object.getPrototypeOf(d) !== DOMStringMap.prototype) Object.setPrototypeOf(d, DOMStringMap.prototype); } catch (e) {} return d; },
        configurable: true, enumerable: true,
      });
    }
  }

  // ------------------------------------------------------ DOMStringList

  class DOMStringList {
    constructor() { ILLEGAL(); }
    get length() { return this[S].length; }
    item(i) { return this[S][i] ?? null; }
    contains(s) { return this[S].includes(String(s)); }
    [Symbol.iterator]() { return this[S][Symbol.iterator](); }
  }
  tag(DOMStringList, 'DOMStringList');
  define('DOMStringList', DOMStringList);
  hidden(g, '__rhDOMStringList', (arr) => { const l = Object.create(DOMStringList.prototype); hidden(l, S, arr.slice()); arr.forEach((v, i) => Object.defineProperty(l, i, { value: v, enumerable: true })); return l; });

  // ------------------------------------------------------------ exports

  define('ElementInternals', ElementInternals);
  define('CustomStateSet', CustomStateSet);
  define('TimeRanges', TimeRanges);
  define('MediaError', MediaError);
  define('AudioTrackList', AudioTrackList);
  define('VideoTrackList', VideoTrackList);
  define('TextTrackList', TextTrackList);
  define('AudioTrack', AudioTrack);
  define('VideoTrack', VideoTrack);
  define('TextTrack', TextTrack);
  define('TextTrackCue', TextTrackCue);
  define('TextTrackCueList', TextTrackCueList);
  define('VTTCue', VTTCue);
  hidden(g, '__rhHtml', { makeTokenList, sanitize, timeRanges });
})();
