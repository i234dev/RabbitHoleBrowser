// HTML Sanitizer API (HTML Standard, "HTML sanitization"): the Sanitizer
// interface, configuration canonicalization and validity, the safe and
// unsafe configuration from options, and sanitization of parsed nodes.
// Loaded lazily (lazy.js); html.js reaches it through the hooks
// sanitizerConfig, sanitizeCreated and sanitizeTree.
(function (bindings, exports) {
  'use strict';
  const { g, N, defineProperty } = bindings;
  const define = (target, name, value) => defineProperty(target, name, { value, writable: true, configurable: true });
  const HTML = 'http://www.w3.org/1999/xhtml', SVG = 'http://www.w3.org/2000/svg', MATHML = 'http://www.w3.org/1998/Math/MathML', XLINK = 'http://www.w3.org/1999/xlink';
  const URLC = g.URL;
  const isArray = Array.isArray;

  // ------------------------------------------------------- built-in lists
  const names = (ns, s) => s.split(' ').map((name) => ({ name, namespace: ns }));
  // name[=attr attr...] separated by '|'; 'm:' MathML, 's:' SVG, otherwise HTML.
  const DEFAULT_ELEMENTS = 'm:a=href hreflang type|m:math|m:merror|m:mfrac|m:mi|m:mmultiscripts|m:mn|m:mo=fence form largeop lspace maxsize minsize movablelimits rspace separator stretchy symmetric|m:mover=accent|m:mpadded=depth height lspace voffset width|m:mphantom|m:mprescripts|m:mroot|m:mrow|m:ms|m:mspace=depth height width|m:msqrt|m:mstyle|m:msub|m:msubsup|m:msup|m:mtable|m:mtd=columnspan rowspan|m:mtext|m:mtr|m:munder=accentunder|m:munderover=accent accentunder|m:semantics|a=href hreflang type|abbr|address|article|aside|b|bdi|bdo|blockquote=cite|body|br|caption|cite|code|col=span|colgroup=span|data=value|dd|del=cite datetime|dfn|div|dl|dt|em|figcaption|figure|footer|h1|h2|h3|h4|h5|h6|head|header|hgroup|hr|html|i|ins=cite datetime|kbd|li=value|main|mark|menu|nav|ol=reversed start type|p|pre|q|rp|rt|ruby|s|samp|search|section|small|span|strong|sub|sup|table|tbody|td=colspan headers rowspan|tfoot|th=abbr colspan headers rowspan scope|thead|time=datetime|title|tr|u|ul|var|wbr|s:a=href hreflang type|s:circle=cx cy pathLength r|s:defs|s:desc|s:ellipse=cx cy pathLength rx ry|s:foreignObject=height width x y|s:g|s:line=pathLength x1 x2 y1 y2|s:marker=markerHeight markerUnits markerWidth orient preserveAspectRatio refX refY viewBox|s:metadata|s:path=d pathLength|s:polygon=pathLength points|s:polyline=pathLength points|s:rect=height pathLength rx ry width x y|s:svg=height preserveAspectRatio viewBox width x y|s:text=dx dy lengthAdjust rotate textLength x y|s:textPath=lengthAdjust method path side spacing startOffset textLength|s:title|s:tspan=dx dy lengthAdjust rotate textLength x y';
  const DEFAULT_ATTRIBUTES = 'alignment-baseline baseline-shift clip-path clip-rule color color-interpolation cursor dir direction display displaystyle dominant-baseline fill fill-opacity fill-rule font-family font-size font-size-adjust font-stretch font-style font-variant font-weight lang letter-spacing marker-end marker-mid marker-start mathbackground mathcolor mathsize opacity paint-order pointer-events scriptlevel shape-rendering stop-color stop-opacity stroke stroke-dasharray stroke-dashoffset stroke-linecap stroke-linejoin stroke-miterlimit stroke-opacity stroke-width text-anchor text-decoration text-overflow text-rendering title transform transform-origin unicode-bidi vector-effect visibility white-space word-spacing writing-mode';
  function defaultConfig() {
    const elements = DEFAULT_ELEMENTS.split('|').map((entry) => {
      const [qname, attrs] = entry.split('=');
      const ns = qname.startsWith('m:') ? MATHML : qname.startsWith('s:') ? SVG : HTML;
      return { name: ns === HTML ? qname : qname.slice(2), namespace: ns, attributes: attrs ? names(null, attrs) : [] };
    });
    return { elements, attributes: names(null, DEFAULT_ATTRIBUTES), processingInstructions: [], comments: false, dataAttributes: false, javascriptURLs: false };
  }
  const BASELINE_REMOVE = [...names(HTML, 'base embed frame iframe object script'), ...names(SVG, 'script use')];
  const NON_REPLACEABLE = [{ name: 'html', namespace: HTML }, { name: 'svg', namespace: SVG }, { name: 'math', namespace: MATHML }];
  const NAVIGATING = [['a', HTML, 'href', null], ['area', HTML, 'href', null], ['form', HTML, 'action', null], ['input', HTML, 'formaction', null],
    ['button', HTML, 'formaction', null], ['a', SVG, 'href', null], ['a', SVG, 'href', XLINK]];
  const ANIMATING = ['animate', 'animateTransform', 'set'];
  let handlerNames, handlerSet;
  // The event handler content attributes this engine knows.
  function eventHandlerAttributes() {
    if (handlerNames) return handlerNames;
    const set = new Set();
    for (const o of [g.HTMLElement && g.HTMLElement.prototype, g.SVGElement && g.SVGElement.prototype, g.MathMLElement && g.MathMLElement.prototype,
      g.Element && g.Element.prototype, g.Document && g.Document.prototype, g.HTMLBodyElement && g.HTMLBodyElement.prototype,
      g.HTMLFrameSetElement && g.HTMLFrameSetElement.prototype, g.Window && g.Window.prototype, g]) {
      if (!o) continue;
      for (const k of Object.getOwnPropertyNames(o)) if (/^on[a-z]+$/.test(k)) set.add(k);
    }
    handlerNames = [...set].sort();
    handlerSet = set;
    return handlerNames;
  }

  // ---------------------------------------------------- items and lists
  const same = (a, b) => a.name === b.name && a.namespace === b.namespace;
  const indexOf = (list, item) => { for (let i = 0; i < list.length; i++) if (same(list[i], item)) return i; return -1; };
  const contains = (list, item) => indexOf(list, item) >= 0;
  const removeFrom = (list, item) => { let removed = false; for (let i = list.length - 1; i >= 0; i--) if (same(list[i], item)) { list.splice(i, 1); removed = true; } return removed; };
  const itemKey = (n) => (n.namespace === null ? '' : n.namespace) + ' ' + n.name;
  const hasDuplicates = (list) => new Set(list.map(itemKey)).size !== list.length;
  const intersects = (a, b) => { if (!a.length || !b.length) return false; const keys = new Set(b.map(itemKey)); return a.some((item) => keys.has(itemKey(item))); };
  const subset = (a, b) => { if (!a.length) return true; const keys = new Set(b.map(itemKey)); return a.every((item) => keys.has(itemKey(item))); };
  const toSet = (list) => list.filter((item, i) => indexOf(list, item) === i);
  const difference = (a, b) => a.filter((item) => !contains(b, item));
  const isData = (attr) => attr.namespace === null && attr.name.startsWith('data-');
  const less = (a, b) => (a < b ? -1 : a > b ? 1 : 0);
  const compareItems = (a, b) => {
    if (a.namespace !== b.namespace) {
      if (a.namespace === null) return -1;
      if (b.namespace === null) return 1;
      return less(a.namespace, b.namespace);
    }
    return less(a.name, b.name);
  };
  const sameTarget = (a, b) => a.target === b.target;
  const piIndex = (list, pi) => list.findIndex((x) => sameTarget(x, pi));

  // ------------------------------------------- WebIDL value conversions
  const str = (v) => { if (typeof v === 'symbol') throw new TypeError('Cannot convert a Symbol value to a string'); return String(v); };
  const isObject = (v) => v !== null && (typeof v === 'object' || typeof v === 'function');
  function sequence(v, what) {
    if (!isObject(v) || typeof v[Symbol.iterator] !== 'function') throw new TypeError(`Failed to read the '${what}' property from 'SanitizerConfig': The provided value cannot be converted to a sequence.`);
    return Array.from(v);
  }
  // (DOMString or dictionary { required DOMString name; DOMString? namespace = defaultNs })
  function nameDict(v, defaultNs, extra) {
    if (!isObject(v) && v !== undefined && v !== null) return { name: str(v), namespace: defaultNs };
    if (v === undefined || v === null) v = {};
    const out = {};
    if (extra) {
      const attrs = v.attributes;
      if (attrs !== undefined) out.attributes = sequence(attrs, 'attributes').map((a) => nameDict(a, null));
    }
    const name = v.name;
    if (name === undefined) throw new TypeError("Failed to read the 'name' property from 'SanitizerElementNamespace': Required member is undefined.");
    out.name = str(name);
    const ns = v.namespace;
    out.namespace = ns === undefined ? defaultNs : ns === null ? null : str(ns);
    if (extra) {
      const rm = v.removeAttributes;
      if (rm !== undefined) out.removeAttributes = sequence(rm, 'removeAttributes').map((a) => nameDict(a, null));
    }
    return out;
  }
  function piDict(v) {
    if (!isObject(v) && v !== undefined && v !== null) return { target: str(v) };
    if (v === undefined || v === null) v = {};
    const target = v.target;
    if (target === undefined) throw new TypeError("Failed to read the 'target' property from 'SanitizerProcessingInstruction': Required member is undefined.");
    return { target: str(target) };
  }
  // SanitizerConfig dictionary conversion (members in lexicographic order).
  function configDict(v) {
    if (v === undefined || v === null) return {};
    if (!isObject(v)) throw new TypeError("Failed to convert value to 'SanitizerConfig'.");
    const c = {};
    const seq = (key, f) => { const x = v[key]; if (x !== undefined) c[key] = sequence(x, key).map(f); };
    const bool = (key) => { const x = v[key]; if (x !== undefined) c[key] = !!x; };
    seq('attributes', (a) => nameDict(a, null));
    bool('comments');
    bool('dataAttributes');
    seq('elements', (e) => nameDict(e, HTML, true));
    bool('javascriptURLs');
    seq('processingInstructions', piDict);
    seq('removeAttributes', (a) => nameDict(a, null));
    seq('removeElements', (e) => nameDict(e, HTML));
    seq('removeProcessingInstructions', piDict);
    seq('replaceWithChildrenElements', (e) => nameDict(e, HTML));
    return c;
  }

  // ------------------------------------------------------ canonicalization
  const canonName = (n) => ({ name: n.name, namespace: n.namespace === '' ? null : n.namespace });
  function canonElementWithAttributes(e) {
    const r = canonName(e);
    if (e.attributes) r.attributes = e.attributes.map(canonName);
    if (e.removeAttributes) r.removeAttributes = e.removeAttributes.map(canonName);
    if (!r.attributes && !r.removeAttributes) r.removeAttributes = [];
    return r;
  }
  function canonicalize(c, permissive) {
    if (!c.elements && !c.removeElements) c.removeElements = [];
    if (!c.attributes && !c.removeAttributes) c.removeAttributes = [];
    if (!c.processingInstructions && !c.removeProcessingInstructions) {
      if (permissive) c.removeProcessingInstructions = []; else c.processingInstructions = [];
    }
    if (c.elements) c.elements = c.elements.map(canonElementWithAttributes);
    for (const k of ['removeElements', 'attributes', 'removeAttributes', 'replaceWithChildrenElements']) if (c[k]) c[k] = c[k].map(canonName);
    for (const k of ['processingInstructions', 'removeProcessingInstructions']) if (c[k]) c[k] = c[k].map((p) => ({ target: p.target }));
    if (c.comments === undefined) c.comments = permissive;
    if (c.attributes && c.dataAttributes === undefined) c.dataAttributes = permissive;
    if (c.javascriptURLs === undefined) c.javascriptURLs = permissive;
    return c;
  }
  function valid(c) {
    if (c.elements && c.removeElements) return false;
    if (c.processingInstructions && c.removeProcessingInstructions) return false;
    if (c.attributes && c.removeAttributes) return false;
    if (c.elements ? hasDuplicates(c.elements) : hasDuplicates(c.removeElements)) return false;
    if (c.replaceWithChildrenElements && hasDuplicates(c.replaceWithChildrenElements)) return false;
    const pis = c.processingInstructions || c.removeProcessingInstructions;
    if (pis.some((p, i) => piIndex(pis, p) !== i)) return false;
    if (c.attributes ? hasDuplicates(c.attributes) : hasDuplicates(c.removeAttributes)) return false;
    if (c.replaceWithChildrenElements) {
      if (intersects(c.replaceWithChildrenElements, NON_REPLACEABLE)) return false;
      if (intersects(c.elements || c.removeElements, c.replaceWithChildrenElements)) return false;
    }
    if (c.attributes) {
      const global = new Set(c.attributes.map(itemKey));
      for (const e of c.elements || []) {
        if (e.attributes && hasDuplicates(e.attributes)) return false;
        if (e.removeAttributes && hasDuplicates(e.removeAttributes)) return false;
        if (e.attributes && e.attributes.some((a) => global.has(itemKey(a)))) return false;
        if (e.removeAttributes && !e.removeAttributes.every((a) => global.has(itemKey(a)))) return false;
        if (c.dataAttributes && (e.attributes || []).some(isData)) return false;
      }
      if (c.dataAttributes && c.attributes.some(isData)) return false;
    } else {
      for (const e of c.elements || []) {
        if (e.attributes && e.removeAttributes) return false;
        if (e.attributes && hasDuplicates(e.attributes)) return false;
        if (e.removeAttributes && hasDuplicates(e.removeAttributes)) return false;
        if (intersects(c.removeAttributes, e.attributes || [])) return false;
        if (intersects(c.removeAttributes, e.removeAttributes || [])) return false;
      }
      if (c.dataAttributes !== undefined) return false;
    }
    return true;
  }
  function configure(input, permissive) {
    const c = canonicalize(clone(input), permissive);
    if (!valid(c)) throw new TypeError('The sanitizer configuration is not valid.');
    return c;
  }
  function clone(c) {
    const out = {};
    for (const k of Object.keys(c)) {
      const v = c[k];
      out[k] = isArray(v) ? v.map((item) => {
        const o = Object.assign({}, item);
        if (o.attributes) o.attributes = o.attributes.map((a) => ({ name: a.name, namespace: a.namespace }));
        if (o.removeAttributes) o.removeAttributes = o.removeAttributes.map((a) => ({ name: a.name, namespace: a.namespace }));
        return o;
      }) : v;
    }
    return out;
  }

  // ------------------------------------------------ configuration edits
  function removeElement(c, element) {
    element = canonName(element);
    const modified = c.replaceWithChildrenElements ? removeFrom(c.replaceWithChildrenElements, element) : false;
    if (c.elements) {
      if (contains(c.elements, element)) { removeFrom(c.elements, element); return true; }
      return modified;
    }
    if (contains(c.removeElements, element)) return modified;
    c.removeElements.push(element);
    return true;
  }
  function removeAttribute(c, attribute) {
    attribute = canonName(attribute);
    if (c.attributes) {
      let modified = removeFrom(c.attributes, attribute);
      for (const e of c.elements || []) {
        if (e.attributes && contains(e.attributes, attribute)) { modified = true; removeFrom(e.attributes, attribute); }
        if (e.removeAttributes && contains(e.removeAttributes, attribute)) removeFrom(e.removeAttributes, attribute);
      }
      return modified;
    }
    if (contains(c.removeAttributes, attribute)) return false;
    for (const e of c.elements || []) {
      if (e.attributes) removeFrom(e.attributes, attribute);
      if (e.removeAttributes) removeFrom(e.removeAttributes, attribute);
    }
    c.removeAttributes.push(attribute);
    return true;
  }
  function removeUnsafe(c) {
    let result = false;
    for (const e of BASELINE_REMOVE) if (removeElement(c, e)) result = true;
    // removeAttribute() for every event handler content attribute, at once.
    const handlers = eventHandlerAttributes();
    const isHandler = (a) => a.namespace === null && handlerSet.has(a.name);
    const strip = (list) => { if (!list || !list.some(isHandler)) return list; result = true; return list.filter((a) => !isHandler(a)); };
    if (c.attributes) {
      c.attributes = strip(c.attributes);
      for (const e of c.elements || []) {
        if (e.attributes) e.attributes = strip(e.attributes);
        if (e.removeAttributes) e.removeAttributes = e.removeAttributes.filter((a) => !isHandler(a));
      }
    } else {
      const have = new Set(c.removeAttributes.filter((a) => a.namespace === null).map((a) => a.name));
      const missing = handlers.filter((name) => !have.has(name));
      if (missing.length) {
        result = true;
        for (const e of c.elements || []) {
          if (e.attributes) e.attributes = e.attributes.filter((a) => !isHandler(a));
          if (e.removeAttributes) e.removeAttributes = e.removeAttributes.filter((a) => !isHandler(a));
        }
        for (const name of missing) c.removeAttributes.push({ name, namespace: null });
      }
    }
    if (c.javascriptURLs) { result = true; c.javascriptURLs = false; }
    return result;
  }

  // ------------------------------------------------------------ Sanitizer
  const CONFIG = Symbol('sanitizer configuration');
  const COMPILED = Symbol('compiled configurations');
  // A modifier also drops the configurations compiled for sanitizing.
  const brand = (o, method) => {
    if (!isObject(o) || !Object.prototype.hasOwnProperty.call(o, CONFIG)) throw new TypeError(`Failed to execute '${method}' on 'Sanitizer': Illegal invocation`);
    if (method !== 'get') o[COMPILED] = null;
    return o[CONFIG];
  };
  const need = (args, n, method) => { if (args < n) throw new TypeError(`Failed to execute '${method}' on 'Sanitizer': ${n} argument required, but only ${args} present.`); };
  // The configuration dictionary, or null for the "default" preset.
  function presetOrConfig(v) {
    if (v === undefined) return null;
    if (!isObject(v) && v !== null) {
      const s = str(v);
      if (s !== 'default') throw new TypeError(`Failed to construct 'Sanitizer': The provided value '${s}' is not a valid enum value of type SanitizerPresets.`);
      return null;
    }
    return configDict(v);
  }
  let canonicalDefault;
  const defaultCanonical = () => canonicalDefault || (canonicalDefault = configure(defaultConfig(), true));
  class Sanitizer {
    constructor(configuration = 'default') {
      if (new.target === undefined) throw new TypeError("Failed to construct 'Sanitizer': Please use the 'new' operator, this DOM object constructor cannot be called as a function.");
      const input = presetOrConfig(configuration);
      defineProperty(this, CONFIG, { value: input === null ? clone(defaultCanonical()) : configure(input, true) });
      defineProperty(this, COMPILED, { value: null, writable: true });
    }
    get() {
      const c = clone(brand(this, 'get'));
      if (c.elements) {
        for (const e of c.elements) {
          if (e.attributes) e.attributes.sort(compareItems);
          if (e.removeAttributes) e.removeAttributes.sort(compareItems);
        }
        c.elements.sort(compareItems);
      } else {
        c.removeElements.sort(compareItems);
      }
      if (c.replaceWithChildrenElements) c.replaceWithChildrenElements.sort(compareItems);
      if (c.processingInstructions) c.processingInstructions.sort((a, b) => less(a.target, b.target));
      else c.removeProcessingInstructions.sort((a, b) => less(a.target, b.target));
      if (c.attributes) c.attributes.sort(compareItems); else c.removeAttributes.sort(compareItems);
      const out = {};
      for (const k of ['elements', 'removeElements', 'replaceWithChildrenElements', 'processingInstructions', 'removeProcessingInstructions', 'attributes', 'removeAttributes', 'comments', 'dataAttributes', 'javascriptURLs']) {
        if (c[k] !== undefined) out[k] = c[k];
      }
      return out;
    }
    allowElement(element) {
      const c = brand(this, 'allowElement');
      need(arguments.length, 1, 'allowElement');
      element = canonElementWithAttributes(nameDict(element, HTML, true));
      if (c.elements) {
        const modified = c.replaceWithChildrenElements ? removeFrom(c.replaceWithChildrenElements, element) : false;
        if (c.attributes) {
          if (element.attributes) {
            element.attributes = difference(toSet(element.attributes), c.attributes);
            if (c.dataAttributes) element.attributes = element.attributes.filter((a) => !isData(a));
          }
          if (element.removeAttributes) element.removeAttributes = toSet(element.removeAttributes).filter((a) => contains(c.attributes, a));
        } else {
          if (element.attributes) {
            element.attributes = difference(toSet(element.attributes), element.removeAttributes || []);
            delete element.removeAttributes;
            element.attributes = difference(element.attributes, c.removeAttributes);
          }
          if (element.removeAttributes) element.removeAttributes = difference(toSet(element.removeAttributes), c.removeAttributes);
        }
        const i = indexOf(c.elements, element);
        if (i < 0) { c.elements.push(element); return true; }
        if (sameElement(c.elements[i], element)) return modified;
        c.elements.splice(i, 1);
        c.elements.push(element);
        return true;
      }
      if (element.attributes || (element.removeAttributes || []).length) return false;
      const modified = c.replaceWithChildrenElements ? removeFrom(c.replaceWithChildrenElements, element) : false;
      if (!contains(c.removeElements, element)) return modified;
      removeFrom(c.removeElements, element);
      return true;
    }
    removeElement(element) {
      const c = brand(this, 'removeElement');
      need(arguments.length, 1, 'removeElement');
      return removeElement(c, nameDict(element, HTML));
    }
    replaceElementWithChildren(element) {
      const c = brand(this, 'replaceElementWithChildren');
      need(arguments.length, 1, 'replaceElementWithChildren');
      element = canonName(nameDict(element, HTML));
      if (contains(NON_REPLACEABLE, element)) return false;
      let modified = c.elements ? removeFrom(c.elements, element) : false;
      if (c.removeElements && removeFrom(c.removeElements, element)) modified = true;
      if (!c.replaceWithChildrenElements) c.replaceWithChildrenElements = [];
      if (!contains(c.replaceWithChildrenElements, element)) { c.replaceWithChildrenElements.push(element); return true; }
      return modified;
    }
    allowProcessingInstruction(pi) {
      const c = brand(this, 'allowProcessingInstruction');
      need(arguments.length, 1, 'allowProcessingInstruction');
      pi = piDict(pi);
      if (c.processingInstructions) {
        if (piIndex(c.processingInstructions, pi) >= 0) return false;
        c.processingInstructions.push(pi);
        return true;
      }
      const i = piIndex(c.removeProcessingInstructions, pi);
      if (i >= 0) { c.removeProcessingInstructions.splice(i, 1); return true; }
      return false;
    }
    removeProcessingInstruction(pi) {
      const c = brand(this, 'removeProcessingInstruction');
      need(arguments.length, 1, 'removeProcessingInstruction');
      pi = piDict(pi);
      if (c.processingInstructions) {
        const i = piIndex(c.processingInstructions, pi);
        if (i >= 0) { c.processingInstructions.splice(i, 1); return true; }
        return false;
      }
      if (piIndex(c.removeProcessingInstructions, pi) >= 0) return false;
      c.removeProcessingInstructions.push(pi);
      return true;
    }
    allowAttribute(attribute) {
      const c = brand(this, 'allowAttribute');
      need(arguments.length, 1, 'allowAttribute');
      attribute = canonName(nameDict(attribute, null));
      if (c.attributes) {
        if (c.dataAttributes && isData(attribute)) return false;
        if (contains(c.attributes, attribute)) return false;
        for (const e of c.elements || []) if (e.attributes) removeFrom(e.attributes, attribute);
        c.attributes.push(attribute);
        return true;
      }
      if (!contains(c.removeAttributes, attribute)) return false;
      removeFrom(c.removeAttributes, attribute);
      return true;
    }
    removeAttribute(attribute) {
      const c = brand(this, 'removeAttribute');
      need(arguments.length, 1, 'removeAttribute');
      return removeAttribute(c, nameDict(attribute, null));
    }
    setComments(allow) {
      const c = brand(this, 'setComments');
      need(arguments.length, 1, 'setComments');
      allow = !!allow;
      if (c.comments === allow) return false;
      c.comments = allow;
      return true;
    }
    setDataAttributes(allow) {
      const c = brand(this, 'setDataAttributes');
      need(arguments.length, 1, 'setDataAttributes');
      allow = !!allow;
      if (!c.attributes) return false;
      if (c.dataAttributes === allow) return false;
      if (allow) {
        for (const e of c.elements || []) if (e.attributes) e.attributes = e.attributes.filter((a) => !isData(a));
        c.attributes = c.attributes.filter((a) => !isData(a));
      }
      c.dataAttributes = allow;
      return true;
    }
    setJavascriptURLs(allow) {
      const c = brand(this, 'setJavascriptURLs');
      need(arguments.length, 1, 'setJavascriptURLs');
      allow = !!allow;
      if (c.javascriptURLs === allow) return false;
      c.javascriptURLs = allow;
      return true;
    }
    removeUnsafe() { return removeUnsafe(brand(this, 'removeUnsafe')); }
  }
  function sameElement(a, b) {
    const eq = (x, y) => (x === undefined ? y === undefined : y !== undefined && x.length === y.length && x.every((item, i) => same(item, y[i])));
    return same(a, b) && eq(a.attributes, b.attributes) && eq(a.removeAttributes, b.removeAttributes);
  }
  defineProperty(Sanitizer.prototype, Symbol.toStringTag, { value: 'Sanitizer', configurable: true });
  for (const k of Object.getOwnPropertyNames(Sanitizer.prototype)) {
    if (k === 'constructor') continue;
    const d = Object.getOwnPropertyDescriptor(Sanitizer.prototype, k);
    d.enumerable = true;
    defineProperty(Sanitizer.prototype, k, d);
  }
  define(exports, 'Sanitizer', Sanitizer);

  // ------------------------------------------------ sanitizer from options
  // The configuration for setHTML-style methods (safe) and their Unsafe
  // variants; null when the unsafe methods have no sanitizer.
  function configFromOptions(options, safe) {
    let input = options === undefined || options === null ? undefined : options.sanitizer;
    if (input === undefined) {
      if (!safe) return null;
      input = 'default';
    }
    const make = (dict) => { const c = configure(dict, !safe); if (safe) removeUnsafe(c); return compile(c); };
    if (isObject(input) && Object.prototype.hasOwnProperty.call(input, CONFIG)) {
      // Compiled configurations are immutable: reuse them until the
      // Sanitizer is modified.
      const cache = input[COMPILED] || (input[COMPILED] = {});
      return cache[safe] || (cache[safe] = make(input[CONFIG]));
    }
    if (isObject(input)) return make(configDict(input));
    const s = str(input);
    if (s !== 'default') throw new TypeError(`The provided value '${s}' is not a valid enum value of type SanitizerPresets.`);
    return defaults[safe] || (defaults[safe] = make(defaultConfig()));
  }
  const defaults = {};
  // Lookup tables for one sanitization.
  function compile(c) {
    const key = (n) => (n.namespace === null ? '' : n.namespace) + ' ' + n.name;
    const keys = (list) => new Set((list || []).map(key));
    const elements = c.elements ? new Map(c.elements.map((e) => [key(e), { attributes: e.attributes && keys(e.attributes), removeAttributes: e.removeAttributes && keys(e.removeAttributes) }])) : null;
    return {
      elements, removeElements: keys(c.removeElements), replace: keys(c.replaceWithChildrenElements),
      attributes: c.attributes ? keys(c.attributes) : null, removeAttributes: keys(c.removeAttributes),
      pis: c.processingInstructions ? new Set(c.processingInstructions.map((p) => p.target)) : null,
      removePis: new Set((c.removeProcessingInstructions || []).map((p) => p.target)),
      comments: c.comments, dataAttributes: c.dataAttributes === true, javascriptURLs: c.javascriptURLs,
    };
  }
  function isJavascriptURL(value) {
    let url;
    try { url = new URLC(value); } catch (e) { return false; }
    return url.protocol === 'javascript:';
  }
  function action(cfg, el) {
    const k = (el.namespaceURI === null ? '' : el.namespaceURI) + ' ' + el.localName;
    if (cfg.replace.has(k)) return 'replace';
    if (cfg.elements) return cfg.elements.has(k) ? 'keep' : 'remove';
    return cfg.removeElements.has(k) ? 'remove' : 'keep';
  }
  function allowsAttribute(cfg, el, attr) {
    const ns = attr.namespaceURI, local = attr.localName, value = attr.value;
    const k = (ns === null ? '' : ns) + ' ' + local;
    const elNs = el.namespaceURI, elName = el.localName;
    const local_ = cfg.elements && cfg.elements.get((elNs === null ? '' : elNs) + ' ' + elName);
    if (local_ && local_.removeAttributes && local_.removeAttributes.has(k)) return false;
    if (cfg.attributes) {
      if (!cfg.attributes.has(k) && !(local_ && local_.attributes && local_.attributes.has(k)) &&
          !(local.startsWith('data-') && ns === null && cfg.dataAttributes)) return false;
    } else {
      if (local_ && local_.attributes && !local_.attributes.has(k)) return false;
      if (cfg.removeAttributes.has(k)) return false;
    }
    if (cfg.javascriptURLs) return true;
    for (const [e, ens, a, ans] of NAVIGATING) {
      if (e === elName && ens === elNs && a === local && ans === ns && isJavascriptURL(value)) return false;
    }
    if (elNs === MATHML && local === 'href' && (ns === null || ns === XLINK) && isJavascriptURL(value)) return false;
    if (elNs === SVG && ns === null && local === 'attributeName' && ANIMATING.includes(elName) && (value === 'href' || value === 'xlink:href')) return false;
    return true;
  }
  // Merge the Text nodes from `first` up to (not including) `stop`.
  function coalesce(parent, first, stop) {
    let n = first || parent.firstChild;
    while (n && n !== stop) {
      const next = n.nextSibling;
      if (n.nodeType === 3 && next && next !== stop && next.nodeType === 3) {
        n.appendData(next.data);
        next.remove();
        continue;
      }
      if (n.nodeType === 3 && next === stop && stop && stop.nodeType === 3) {
        n.appendData(stop.data);
        const after = stop.nextSibling;
        stop.remove();
        stop = after;
        continue;
      }
      n = next;
    }
  }
  function drop(node, replace) {
    const parent = node.parentNode;
    if (!parent) return;
    const prev = node.previousSibling, next = node.nextSibling;
    if (replace) {
      const content = node.localName === 'template' && node.namespaceURI === HTML ? [] : Array.from(node.childNodes);
      node.replaceWith(...content);
    } else {
      node.remove();
    }
    coalesce(parent, prev, next);
  }
  // Sanitize one node; returns the node now in its place, or null.
  function sanitizeNode(cfg, node) {
    const type = node.nodeType;
    if (type === 8) {
      if (!cfg.comments) { drop(node, false); return null; }
      return node;
    }
    if (type === 7) {
      const t = node.target;
      if (cfg.pis ? !cfg.pis.has(t) : cfg.removePis.has(t)) { drop(node, false); return null; }
      return node;
    }
    if (type !== 1) return node;
    const a = action(cfg, node);
    if (a === 'remove') { drop(node, false); return null; }
    if (a === 'replace') { drop(node, true); return null; }
    let customized = false;
    for (const attr of Array.from(node.attributes)) {
      if (allowsAttribute(cfg, node, attr)) continue;
      if (attr.namespaceURI === null && attr.localName === 'is') customized = true;
      node.removeAttributeNode(attr);
    }
    // The parser sanitizes attributes before it creates the element: one
    // whose is= attribute is not allowed is a plain element.
    if (customized && node.namespaceURI === HTML && node.localName !== 'template' && node.parentNode) return uncustomize(node);
    return node;
  }
  function uncustomize(node) {
    const plain = node.ownerDocument.createElementNS(HTML, node.localName);
    for (const attr of Array.from(node.attributes)) plain.setAttributeNS(attr.namespaceURI, attr.name, attr.value);
    while (node.firstChild) plain.appendChild(node.firstChild);
    node.parentNode.replaceChild(plain, node);
    return plain;
  }
  define(exports, 'sanitizerConfig', configFromOptions);
  // Parser-created nodes (elements, comments, processing instructions).
  define(exports, 'sanitizeCreated', function (nodes, cfg) {
    for (const node of nodes) sanitizeNode(cfg, node);
  });
  // Every node below root (a parsed document), in tree order.
  define(exports, 'sanitizeTree', function sanitizeTree(root, cfg) {
    const walk = (parent) => {
      let n = parent.firstChild;
      while (n) {
        const prev = n.previousSibling;
        if (n.nodeType === 1 && action(cfg, n) === 'replace') {
          // The moved children are visited next.
          drop(n, true);
          n = prev ? prev.nextSibling : parent.firstChild;
          continue;
        }
        const kept = sanitizeNode(cfg, n);
        if (kept) {
          n = kept;
          if (n.nodeType === 1) {
            if (n.localName === 'template' && n.namespaceURI === HTML && n.content) walk(n.content);
            walk(n);
          }
          n = n.nextSibling;
        } else {
          n = prev ? prev.nextSibling : parent.firstChild;
        }
      }
    };
    walk(root);
  });
})
