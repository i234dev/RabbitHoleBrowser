// CSSOM (https://drafts.csswg.org/cssom/): StyleSheet, CSSStyleSheet
// (constructable, replace/replaceSync, insertRule/deleteRule), CSSRuleList,
// the CSSRule hierarchy, MediaList, StyleSheetList, `<style>/<link>.sheet`,
// `document.styleSheets` and `adoptedStyleSheets`.
//
// Sheets are parsed here from their text; changes made through the CSSOM
// are serialized back and handed to the style engine through
// __rhNative.setSheetText / setAdoptedStyles.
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
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const domError = (msg, name) => new DOMException(msg, name);
  const S = Symbol('cssom');

  // ------------------------------------------------------------ parsing

  // Split CSS source into top-level chunks: { prelude, block } (block is the
  // text inside braces, or null for statements ending with ';').
  // Work counters, kept by the host for tests (not visible to pages):
  // 0 split calls, 1 parses, 2 flushes, 3 sheet texts sent, 4 rule texts.
  const count = N.cssomCount;
  // Parsed chunks per source text. CSS-in-JS pages and re-rendered <style>
  // elements hand the same large texts over again and again; the chunks are
  // plain data that callers only read, so they are shared. Bounded by the
  // total length of the cached texts.
  const splitCache = new Map();
  let splitCacheChars = 0;
  const SPLIT_CACHE_MIN = 200, SPLIT_CACHE_CHARS = 4 * 1024 * 1024;
  function splitRules(src, declarations = false) {
    count(0);
    if (src.length < SPLIT_CACHE_MIN) { count(1); return splitRulesRaw(src, declarations); }
    const key = declarations ? '\u0001' + src : src;
    let out = splitCache.get(key);
    if (out !== undefined) return out;
    count(1);
    out = splitRulesRaw(src, declarations);
    if (src.length > SPLIT_CACHE_CHARS / 4) return out;
    splitCache.set(key, out);
    splitCacheChars += key.length;
    if (splitCacheChars > SPLIT_CACHE_CHARS) {
      for (const k of splitCache.keys()) {
        splitCache.delete(k);
        splitCacheChars -= k.length;
        if (splitCacheChars <= SPLIT_CACHE_CHARS / 2) break;
      }
    }
    return out;
  }
  function splitRulesRaw(src, declarations) {
    const out = [];
    let i = 0, n = src.length, start = 0;
    let depth = 0, prelude = null, blockStart = 0;
    const closes = [];
    while (i < n) {
      const c = src[i];
      if (c === '\\') { i += 2; continue; }
      if (c === '/' && src[i + 1] === '*') {
        const e = src.indexOf('*/', i + 2);
        if (depth === 0 && prelude === null) {
          // Drop comments from preludes.
          src = src.slice(0, i) + ' ' + src.slice(e < 0 ? n : e + 2);
          n = src.length;
          continue;
        }
        i = e < 0 ? n : e + 2;
        continue;
      }
      if (c === '"' || c === "'") {
        i++;
        while (i < n && src[i] !== c) { if (src[i] === '\\') i++; i++; }
        i++;
        continue;
      }
      if (c === '(' || c === '[') {
        closes.push(c === '(' ? ')' : ']');
        i++;
        continue;
      }
      if (closes.length) {
        if (c === closes[closes.length - 1]) closes.pop();
        i++;
        continue;
      }
      if (c === '{') {
        if (depth === 0) {
          const head = src.slice(start, i);
          if (!declarations || !/^\s*--[^\s:]+\s*:/.test(head)) {
            prelude = head;
            blockStart = i + 1;
          }
        }
        depth++;
      } else if (c === '}') {
        depth--;
        if (depth === 0 && prelude !== null) {
          out.push({ prelude: prelude.trim(), block: src.slice(blockStart, i) });
          prelude = null;
          start = i + 1;
        } else if (depth < 0) { depth = 0; start = i + 1; }
      } else if (c === ';' && depth === 0) {
        const p = src.slice(start, i).trim();
        if (p) out.push({ prelude: p, block: null });
        start = i + 1;
      }
      i++;
    }
    if (depth > 0 && prelude !== null) out.push({ prelude: prelude.trim(), block: src.slice(blockStart) });
    else if (!declarations) {
      // Text after the last rule that is no rule (insertRule rejects it).
      const tail = src.slice(start).trim();
      if (tail) out.tail = tail;
    } else if (declarations) {
      const tail = src.slice(start).trim();
      if (tail) out.push({ prelude: tail, block: null });
    }
    return out;
  }

  // Parse "a: b; c: d !important" into [[name, value, important]].
  const alphaProperties = new Set(['opacity', 'fill-opacity', 'stroke-opacity', 'flood-opacity', 'stop-opacity']);
  hidden(N, 'isAlphaProperty', (name) => alphaProperties.has(name));
  const borderImageLonghands = ['border-image-source','border-image-slice','border-image-width','border-image-outset','border-image-repeat'];
  const checkedProperties = new Set([...alphaProperties, ...borderImageLonghands, 'margin-block', 'margin-block-start', 'margin-block-end', 'margin-inline', 'margin-inline-start', 'margin-inline-end', 'padding-block', 'padding-block-start', 'padding-block-end', 'padding-inline', 'padding-inline-start', 'padding-inline-end', 'inset-block', 'inset-block-start', 'inset-block-end', 'inset-inline', 'inset-inline-start', 'inset-inline-end', 'block-size', 'min-block-size', 'max-block-size', 'inline-size', 'min-inline-size', 'max-inline-size', 'border-image', 'aspect-ratio', 'page', 'page-orientation', 'flex', 'flex-grow', 'flex-shrink', 'flex-basis', 'display', 'object-position', 'reading-flow', 'reading-order', 'unicode-range', 'animation-timing-function', 'transition-timing-function', 'font', 'font-family', 'font-variant', 'font-variant-caps', 'font-variant-ligatures', 'font-variant-numeric', 'font-variant-east-asian', 'font-variant-position', 'font-variant-emoji', 'font-variant-alternates', 'font-synthesis', 'font-synthesis-weight', 'font-synthesis-style', 'font-synthesis-small-caps', 'font-synthesis-position', 'font-size-adjust', 'font-variation-settings', 'font-feature-settings', 'font-language-override', 'font-kerning', 'font-optical-sizing', 'font-stretch', 'font-width', 'font-size', 'font-weight', 'font-style', 'offset-path', 'offset-distance', 'offset-rotate', 'offset-position', 'offset-anchor', 'shape-outside', 'shape-margin', 'color', 'background-color', 'border-top-color', 'border-right-color',
    'z-index', 'order', '-webkit-order', '-ms-flex-order', 'initial-letter', 'column-count', '-webkit-column-count', '-moz-column-count',
    'orphans', 'widows', 'flex-line-count', '-webkit-line-clamp', 'line-clamp', 'max-lines', 'continue', 'block-ellipsis', 'text-overflow',
    'scroll-axis-lock', 'scroll-marker-group', 'scroll-target-group', 'counter-reset', 'counter-increment', 'counter-set', 'content', 'quotes',
    'list-style', 'list-style-position', 'list-style-type', 'list-style-image',
    'hyphenate-limit-lines', 'hyphenate-limit-chars', 'dynamic-range-limit', 'border-shape',
    'x', 'y', 'cx', 'cy', 'r', 'rx', 'ry', 'd',
    '-webkit-text-stroke', '-webkit-text-stroke-width', '-webkit-text-stroke-color', '-webkit-text-fill-color',
    'marker', 'marker-start', 'marker-mid', 'marker-end',
    'paint-order', 'path-length', 'fill-color', 'stroke-color', 'stroke-width', 'stroke-dasharray', 'stroke-dashoffset', 'stroke-miterlimit',
    'border-bottom-color', 'border-left-color', 'outline-color', 'text-decoration-color', 'caret-color',
    'accent-color', 'column-rule-color', 'align-self', 'align-items', 'align-content', 'justify-self', 'justify-items',
    'justify-content', 'place-self', 'place-items', 'place-content', 'position-area', 'position-try', 'position-try-order', 'position-try-fallbacks', 'position-anchor', 'anchor-name', 'anchor-scope',
    'timeline-trigger', 'timeline-trigger-name', 'timeline-trigger-source', 'timeline-trigger-activation-range', 'timeline-trigger-activation-range-start',
    'timeline-trigger-activation-range-end', 'timeline-trigger-active-range', 'timeline-trigger-active-range-start', 'timeline-trigger-active-range-end',
    'animation-trigger', 'trigger-scope',
    'animation-timeline', 'animation-range', 'animation-range-start', 'animation-range-end', 'scroll-timeline', 'scroll-timeline-name', 'scroll-timeline-axis',
    'view-timeline', 'view-timeline-name', 'view-timeline-axis', 'view-timeline-inset', 'timeline-scope']);
  const markerLonghands = ['marker-start', 'marker-mid', 'marker-end'];
  const flexLonghands = ['flex-grow', 'flex-shrink', 'flex-basis'];
  const flexFlowLonghands = ['flex-direction', 'flex-wrap'];
  const flexFlowText = (direction, wrap) => [direction === 'row' ? '' : direction, wrap === 'nowrap' ? '' : wrap].filter(Boolean).join(' ') || 'row';
  const sideLonghands = new Map();
  const topSides = new Map();
  for (const name of ['margin', 'padding', 'inset', 'scroll-margin', 'scroll-padding']) {
    const sides = ['top', 'right', 'bottom', 'left'].map(k => name === 'inset' ? k : name + '-' + k);
    sideLonghands.set(name, sides);
    topSides.set(sides[0], name);
  }
  const pairedLonghands = new Map([
    ['overflow',['overflow-x','overflow-y']],
    ['place-items',['align-items','justify-items']], ['place-self',['align-self','justify-self']],
    ['-webkit-text-stroke',['-webkit-text-stroke-width','-webkit-text-stroke-color']],
    ['position-try',['position-try-order','position-try-fallbacks']],
    ['place-content',['align-content','justify-content']]
  ]);
  const cssWide = new Set(['initial','inherit','unset','revert','revert-layer','revert-rule']);
  const typedValue = (value) => /random(?:-item)?\(|anchor(?:-size)?\(|--[\w-]+\(|(?:cross-origin|integrity|referrer-policy|calc|calc-size|calc-mix|min|max|clamp|round|mod|rem|abs|sign|sin|cos|tan|asin|acos|atan2?|pow|sqrt|hypot|log|exp|progress)\(/i.test(value);
  const canonicalPropertyName = (name) => name === '-webkit-filter' ? 'filter' : name === 'font-width' ? 'font-stretch' : name;
  const cornerCandidate = name => name.startsWith('corner') ||
      (name.startsWith('border-') && name.endsWith('-radius'));
  const cornerLonghands = name => cornerCandidate(name) ? N.cssomCorner(name) : null;
  // The `all` shorthand sets every property except these and custom ones.
  const coveredByAll = (k) => !k.startsWith('--') && k !== 'direction' && k !== 'unicode-bidi';
  // A zero length serializes with its unit (CSSOM, "serialize a CSS value").
  const lengthOnly = /^(?:(?:min-|max-)?(?:width|height|inline-size|block-size)|top|right|bottom|left|(?:margin|padding)-(?:top|right|bottom|left))$/;
  const lineClampNames = new Set(['line-clamp','-webkit-line-clamp','max-lines','continue','block-ellipsis']);
  function appendDeclaration(list, name, value, important) {
    name = canonicalPropertyName(name);
    if (value === '0' && lengthOnly.test(name)) value = '0px';
    if (name === 'all') {
      if (!important && list.some(([k, , imp]) => k === 'all' && imp)) return;
      for (let i = list.length - 1; i >= 0; i--) {
        if (coveredByAll(list[i][0]) && (important || !list[i][2] || list[i][0] === 'all')) list.splice(i, 1);
      }
      list.push([name, value, important]);
      return;
    }
    const all = list.find(([k]) => k === 'all');
    if (all && coveredByAll(name) && all[1] === value && !!all[2] === !!important) return;
    if (name === 'marker') {
      for (const k of markerLonghands) list.push([k,value,important]);
      return;
    }
    // Setting line-clamp replaces what its longhands said (CSS Overflow 4 §4).
    if (name === 'line-clamp' || name === '-webkit-line-clamp') {
      for (let i=list.length-1; i>=0; i--) if (lineClampNames.has(list[i][0]) && (important || !list[i][2])) list.splice(i,1);
    }
    const parts = (name === 'flex' || name === 'flex-flow' || name === 'border-image' || sideLonghands.has(name) || pairedLonghands.has(name) || cornerCandidate(name)) && N.cssomExpandPlace(name,value);
    if (parts) {
      for (let i=0; i<parts.length; i+=2) list.push([parts[i],parts[i+1],important]);
    }
    else list.push([name,value,important]);
  }
  function dropDeclaration(list,name) {
    name = canonicalPropertyName(name);
    if (name === 'all') return list.filter(([k]) => !coveredByAll(k));
    const pair = name === 'marker' ? markerLonghands : name === 'flex' ? flexLonghands : name === 'flex-flow' ? flexFlowLonghands : name === 'border-image' ? borderImageLonghands : sideLonghands.get(name) || pairedLonghands.get(name) || cornerLonghands(name);
    return list.filter(([k]) => k !== name && !pair?.includes(k));
  }
  function textStroke(width, color) {
    if (color === 'currentcolor' || width === color) return width;
    if (width === '0px') return color;
    return width+' '+color;
  }
  const isShorthand = (k) => sideLonghands.has(k) || pairedLonghands.has(k) || k === 'flex' || k === 'flex-flow' || k === 'border-image' || k === 'marker';
  function declarationValue(list,name) {
    name = canonicalPropertyName(name);
    function direct(k) {
      let last;
      for (let i=list.length-1; i>=0; i--) if (list[i][0]===k) {
        if (list[i][2]) return list[i];
        last ||= list[i];
      }
      if (!last && k !== 'all' && coveredByAll(k) && !isShorthand(k)) { const a = direct('all'); return a && [k, a[1], a[2]]; }
      return last;
    }
    const all = direct('all');
    const overrides = all && list.some(([k]) => k !== 'all' && coveredByAll(k));
    if (name === 'all') return all && !overrides ? all : [name, '', false];
    if (all && !overrides && coveredByAll(name)) return [name, all[1], all[2]];
    const found = direct(name);
    if (found) return found;
    if (name === 'marker') {
      const [a,b,c] = markerLonghands.map(direct);
      if (a && b && c && a[1] === b[1] && a[1] === c[1] && a[2] === b[2] && a[2] === c[2])
        return [name,a[1],a[2]];
    }
    const corners = cornerLonghands(name);
    if (corners) {
      const parts = corners.map(direct);
      if (parts.every(p => p && p[2] === parts[0][2])) {
        const value = N.cssomCorner(name, ...parts.map(p => p[1]));
        if (value) return [name, value, parts[0][2]];
      }
    }
    if (name === 'border-image') {
      const parts = borderImageLonghands.map(direct);
      if (parts.every(p => p && p[2] === parts[0][2])) {
        if (parts.every(p => !cssWide.has(p[1]))) return [name,N.cssomExpandPlace(name, ...parts.map(p => p[1])),parts[0][2]];
        if (parts.every(p => p[1] === parts[0][1])) return [name,parts[0][1],parts[0][2]];
      }
    }
    if (name === 'flex-flow') {
      const parts = flexFlowLonghands.map(direct);
      if (parts.every(p => p && p[2] === parts[0][2])) {
        if (parts.every(p => !cssWide.has(p[1]))) return [name, flexFlowText(parts[0][1], parts[1][1]), parts[0][2]];
        if (parts.every(p => p[1] === parts[0][1])) return [name, parts[0][1], parts[0][2]];
      }
    }
    if (name === 'flex') {
      const parts = flexLonghands.map(direct);
      if (parts.every(p => p && p[2] === parts[0][2])) {
        if (parts.every(p => !cssWide.has(p[1]))) return [name, parts.map(p => p[1]).join(' '), parts[0][2]];
        if (parts.every(p => p[1] === parts[0][1])) return [name, parts[0][1], parts[0][2]];
      }
    }
    const sides = sideLonghands.get(name);
    if (sides) {
      const parts = sides.map(direct);
      if (parts.every(p => p && p[2] === parts[0][2])) {
        const [a,b,c,d] = parts.map(p => p[1]);
        if (a === b && b === c && c === d) return [name,a,parts[0][2]];
        if (parts.every(p => !cssWide.has(p[1]))) {
          return [name,(b !== d ? [a,b,c,d] : a !== c ? [a,b,c] : [a,b]).join(' '),parts[0][2]];
        }
      }
    }
    const pair = pairedLonghands.get(name);
    if (pair) {
      const a=direct(pair[0]), b=direct(pair[1]);
      if (a && b && a[2]===b[2]) {
        if (name === '-webkit-text-stroke' && !cssWide.has(a[1]) && !cssWide.has(b[1]))
          return [name,textStroke(a[1],b[1]),a[2]];
        if (name === 'position-try' && a[1] === 'normal' && !cssWide.has(b[1])) return [name,b[1],a[2]];
        if (a[1]===b[1]) return [name,a[1],a[2]];
        if (!cssWide.has(a[1]) && !cssWide.has(b[1])) return [name,a[1]+' '+b[1],a[2]];
      }
    }
    return [name,'',false];
  }
  function declarationText(list, escapeNames = false) {
    const out = [];
    for (let i=0; i<list.length; i++) {
      let [name,value,priority] = list[i];
      const other = list[i+1];
      if (name.startsWith('border-') && name.endsWith('-radius') && other && cornerCandidate(other[0])) {
        const parts = [];
        for (let j=i; j<list.length && j<i+8 && list[j][2] === priority && cornerCandidate(list[j][0]); j++) {
          parts.push(list[j][0],list[j][1]);
        }
        const combined = N.cssomCorner('', ...parts);
        if (combined) { name = combined[0]; i += combined[1]-1; value = combined[2]; }
      }
      const shorthand = topSides.get(name);
      if (shorthand && sideLonghands.get(shorthand).every((k, j) => list[i+j]?.[0] === k)) {
        const all = declarationValue(list.slice(i,i+4), shorthand);
        if (all[1]) { name = shorthand; value = all[1]; i += 3; }
      }
      if (name === 'flex-grow' && other?.[0] === 'flex-shrink' && list[i+2]?.[0] === 'flex-basis') {
        const flex = declarationValue(list.slice(i,i+3), 'flex');
        if (flex[1]) { name = 'flex'; value = flex[1]; i += 2; }
      }
      if (name === 'flex-direction' && other?.[0] === 'flex-wrap' && other[2] === priority) {
        const flow = declarationValue(list.slice(i,i+2), 'flex-flow');
        if (flow[1]) { name = 'flex-flow'; value = flow[1]; i++; }
      }
      if (name === 'marker-start' && markerLonghands.every((k, j) => list[i+j]?.[0] === k &&
          list[i+j][1] === value && list[i+j][2] === priority)) {
        name = 'marker';
        i += 2;
      } else if (other && name === '-webkit-text-stroke-width' && other[0] === '-webkit-text-stroke-color' &&
          other[2] === priority && (value === other[1] || (!cssWide.has(value) && !cssWide.has(other[1])))) {
        name = '-webkit-text-stroke';
        value = textStroke(value, other[1]);
        i++;
      } else if (other && name === 'position-try-order' && other[0] === 'position-try-fallbacks' && other[2] === priority &&
          (value === other[1] || (!cssWide.has(value) && !cssWide.has(other[1])))) {
        name = 'position-try';
        if (value === 'normal') value = other[1];
        else if (value !== other[1]) value += ' '+other[1];
        i++;
      } else if (other && name === 'overflow-x' && other[0] === 'overflow-y' && other[2] === priority &&
          (value === other[1] || (!cssWide.has(value) && !cssWide.has(other[1])))) {
        name = 'overflow';
        if (value !== other[1]) value += ' ' + other[1];
        i++;
      } else if (other && name.startsWith('align-') && other[0] === 'justify-'+name.slice(6) &&
          other[2] === priority && (value === other[1] || (!cssWide.has(value) && !cssWide.has(other[1])))) {
        const shorthand = 'place-'+name.slice(6);
        if (pairedLonghands.has(shorthand)) {
          name = shorthand;
          if (value !== other[1]) value += ' '+other[1];
          i++;
        }
      }
      out.push((escapeNames ? CSS.escape(name) : name)+': '+value+(priority ? ' !important;' : ';'));
    }
    return out.join(' ');
  }
  // A custom property value that ends in the middle of a token: an escape
  // at the end of the input is U+FFFD (or nothing inside a string), and an
  // open string or url() is closed (CSS Syntax 3 §4).
  function closeAtEof(value) {
    let quote = '', paren = 0, i = 0;
    const n = value.length;
    for (; i < n; i++) {
      const c = value[i];
      if (c === '\\') { if (i + 1 >= n) break; i++; continue; }
      if (quote) { if (c === quote) quote = ''; continue; }
      if (c === '"' || c === "'") quote = c;
      else if (c === '(') paren++;
      else if (c === ')' && paren) paren--;
    }
    if (i < n) value = value.slice(0, i) + (quote ? '' : '\ufffd');
    return value + quote + ')'.repeat(paren);
  }
  const pageDescriptor = (kind, name) => kind === 'page' && (name === 'size' || name === 'page-orientation');
  function parseDecls(text, allowed, validate = false, kind = null) {
    if (allowed === functionDescriptors) {
      const byName = new Map();
      for (const entry of N.cssomFunctionDeclarations(text)) byName.set(entry[0], entry);
      return Array.from(byName.values());
    }
    const out = [];
    let i = 0, start = 0, depth = 0;
    let n = text.length;
    const flush = (end) => {
      const part = text.slice(start, end).trim();
      start = end + 1;
      if (!part) return;
      const colon = part.indexOf(':');
      if (colon <= 0) return;
      let name = part.slice(0, colon).trim();
      if (/[\s{}&.]/.test(name)) return;
      let value = part.slice(colon + 1).trim();
      let important = false;
      const m = /!\s*important\s*$/i.exec(value);
      if (m) { important = true; value = value.slice(0, m.index).trim(); }
      if (!name.startsWith('--')) name = name.toLowerCase();
      else value = closeAtEof(value);
      if (kind === 'palette') {
        if (important) return;
        value = paletteDescriptor(name, value);
        if (value === null) return;
        for (let k = out.length - 1; k >= 0; k--) if (out[k][0] === name) out.splice(k, 1);
        out.push([name, value, false]);
        return;
      }
      if (kind === 'face') {
        if (important) return;
        value = N.cssomFontFaceDescriptor(name, value);
        if (value === null) return;
        if (name === 'font-width') name = 'font-stretch';
        appendDeclaration(out, name, value, false);
        return;
      }
      if (allowed && (important || !allowed.has(name) || (allowed !== counterDescriptors && !CSS.supports(name, value)) || (allowed === counterDescriptors && N.cssomCounterDescriptor(name, value) === null))) return;
      // `<integer> && <symbol>` is serialized integer first.
      if (allowed === counterDescriptors && (name === 'pad' || name === 'additive-symbols') && !value.includes('(')) value = N.cssomCounterDescriptor(name, value);
      if (pageDescriptor(kind, name)) {
        const descriptor = N.cssomPageDescriptor(name, value);
        if (descriptor !== null) appendDeclaration(out, name, descriptor, important);
        return;
      }
      if (validate && !CSS.supports(name, value)) return;
      if (checkedProperties.has(name) || cornerCandidate(name) || typedValue(value) || (value.includes('.') && !name.startsWith('--'))) {
        value = N.cssomSpecifiedValue(name, value);
        if (value === null) return;
      }
      appendDeclaration(out,name,value,important);
    };
    while (i < n) {
      const c = text[i];
      if (c === '"' || c === "'") { i++; while (i < n && text[i] !== c) { if (text[i] === '\\') i++; i++; } }
      else if (c === '\\') i++;
      else if (c === '/' && text[i + 1] === '*') {
        const end = text.indexOf('*/', i + 2);
        text = text.slice(0, i) + ' ' + text.slice(end < 0 ? n : end + 2);
        n = text.length;
      }
      else if (c === '(' || c === '[' || c === '{') depth++;
      else if (c === ')' || c === ']' || c === '}') depth--;
      else if (c === ';' && depth <= 0) flush(i);
      i++;
    }
    flush(n);
    if (out.length > 1) {
      // A declaration block holds a property once: the last occurrence, at
      // its own position, unless an earlier one is important and it is not.
      const winners = new Map();
      for (const d of out) {
        if (winners.get(d[0])?.[2] && !d[2]) continue;
        winners.delete(d[0]);
        winners.set(d[0], d);
      }
      return Array.from(winners.values());
    }
    return out;
  }

  const kebab = (p) => p === 'cssFloat' ? 'float' : p.startsWith('--') ? p : p.replace(/^(webkit)(?=[A-Z])/, '-$1').replace(/[A-Z]/g, (m) => '-' + m.toLowerCase());

  // @font-face `src`: a comma list of url()/local() sources, each with
  // optional format(<string>|<ident>) then tech(<ident>#) components. A
  // source that does not parse is dropped; with none left the descriptor is.
  // tech() keywords serialize in lower case.
  const FONT_TECH = new Set(['features-opentype', 'features-aat', 'features-graphite', 'color-colrv0', 'color-colrv1', 'color-svg', 'color-sbix', 'color-cbdt', 'variations', 'palettes', 'incremental']);
  function splitTop(text, sep) {
    const out = [];
    let depth = 0, quote = '', start = 0;
    for (let i = 0; i < text.length; i++) {
      const c = text[i];
      if (quote) { if (c === '\\') i++; else if (c === quote) quote = ''; continue; }
      if (c === '"' || c === "'") quote = c;
      else if (c === '(') depth++;
      else if (c === ')') depth--;
      else if (depth === 0 && (sep === ',' ? c === ',' : /\s/.test(c))) { out.push(text.slice(start, i)); start = i + 1; }
    }
    out.push(text.slice(start));
    return out.map((x) => x.trim()).filter((x) => x !== '');
  }
  // ------------------------------------------------ CSSStyleDeclaration

  // Declarations of a rule: a Proxy so `style.color = ...` works like the
  // element.style object (whose prototype, CSSStyleDeclaration, it shares).
  const counterDescriptors = new Set(['system', 'negative', 'prefix', 'suffix', 'range', 'pad', 'fallback', 'symbols', 'additive-symbols', 'speak-as']);
  const ruleDeclarations = new WeakMap();
  const declarationMethods = Function.call.bind(WeakMap.prototype.get);
  N.setFactory('cssDeclaration', function (op, ...args) {
    const methods = declarationMethods(ruleDeclarations, this);
    if (!methods) throw new TypeError('Illegal invocation');
    return methods[op](...args);
  });
  // Some blocks cannot be returned as raw text. In particular a page
  // descriptor is invalid in an ordinary rule, even before the first
  // property read forces parsing. Share this check with lazyStyle.
  // The style engine is fed the declarations as written; script reading a
  // rule's `cssText` gets them serialized (`width:0` -> `width: 0px`).
  let rawText = false;
  const requiresParsedText = (text) => /(^|[;{\s])(?:font(?:-family)?|page(?:-orientation)?|corner[-a-z]*|border-(?:[a-z-]+-)?radius|(?:fill-|stroke-|flood-|stop-)?opacity)\s*:/i.test(text);
  function replaceDeclaration(st, p, v, imp, keyword = false) {
    // Setting a declaration to the value it already has changes nothing
    // (and keeps its place in the block).
    if (v !== '') {
      const name = canonicalPropertyName(p);
      const same = st.decls.filter(([k]) => k === name);
      if (same.length === 1 && same[0][1] === v && !!same[0][2] === !!imp && !pairedLonghands.has(name) && name !== 'line-clamp' && name !== '-webkit-line-clamp') {
        if (!!same[0][3] !== keyword) same[0][3] = keyword;
        return;
      }
    }
    // A declaration that is set again keeps its index, so a script walking
    // style[i] while re-setting each property reaches every declaration.
    const index = v !== '' ? st.decls.findIndex(([k]) => k === canonicalPropertyName(p)) : -1;
    const count = st.decls.length;
    st.decls = dropDeclaration(st.decls,p);
    if (v !== '') appendDeclaration(st.decls,p,v,!!imp);
    if (keyword) st.decls[st.decls.length - 1][3] = true;
    if (index >= 0 && st.decls.length === count && st.decls[count - 1][0] === canonicalPropertyName(p)) {
      st.decls.splice(index, 0, st.decls.pop());
    }
    if (st.rule) touch(st.rule);
  }
  hidden(N, 'writeTypedValue', (declaration, p, text) => {
    if (declarationMethods(ruleDeclarations, declaration)) replaceDeclaration(declaration[S], p, text, false, p === 'paint-order');
    else N.cssomTypedWrite(declaration, p, text);
  });
  hidden(N, 'hasPaintKeyword', (declaration) => declarationMethods(ruleDeclarations, declaration)
    ? !!declarationValue(declaration[S].decls, 'paint-order')[3] : N.cssomPaintKeyword(declaration));
  function makeDecl(rule, text, allowed, parsed = null, kind = null) {
    // Parsed on first use: most rules are only serialized back.
    const st = { raw: text || '', parsed, rule };
    Object.defineProperty(st, 'decls', { get() { if (!this.parsed) this.parsed = parseDecls(this.raw, allowed, false, kind); return this.parsed; }, set(v) { this.parsed = v; } });
    const changed = () => { if (st.rule) touch(st.rule); };
    const get = (p) => declarationValue(st.decls, kind === 'face' && p === 'font-width' ? 'font-stretch' : p)[1];
    const set = (p, v, imp) => {
      v = v === null ? '' : `${v}`.trim();
      if (kind === 'face') {
        if (imp) return;
        if (v) { v = N.cssomFontFaceDescriptor(p, v); if (v === null) return; }
        if (p === 'font-width') p = 'font-stretch';
      } else
      if (allowed && (!allowed.has(p) || imp || (allowed !== functionDescriptors && allowed !== counterDescriptors && v && !CSS.supports(p,v)))) return;
      if (v && pageDescriptor(kind, p)) {
        v = N.cssomPageDescriptor(p, v);
        if (v === null) return;
      } else if (kind !== 'face' && v && (checkedProperties.has(p) || cornerCandidate(p) || typedValue(v) || (v.includes('.') && !p.startsWith('--')))) {
        v = N.cssomSpecifiedValue(p, v);
        if (v === null) return;
      }
      replaceDeclaration(st, p, v, imp);
    };
    const cssText = () => {
      if (allowed || st.parsed || kind) return declarationText(st.decls, allowed === functionDescriptors);
      if (!rawText || requiresParsedText(st.raw)) return declarationText(st.decls, false);
      const t = st.raw.trim();
      return t && !t.endsWith(';') ? t + ';' : t;
    };
    const methods = {
      getPropertyValue: (p) => get(String(p).startsWith('--') ? String(p) : String(p).toLowerCase()),
      getPropertyPriority: (p) => (declarationValue(st.decls,String(p).toLowerCase())[2] ? 'important' : ''),
      setProperty(p, v, prio = '') {
        if (arguments.length < 2) throw new TypeError('setProperty requires a name and a value');
        p = `${p}`;
        const value = v === null ? '' : `${v}`;
        const priority = prio === null ? '' : `${prio}`.toLowerCase();
        if (!value || !priority || priority === 'important')
          set(p.startsWith('--') ? p : p.toLowerCase(), value, priority === 'important');
      },
      removeProperty: (p) => { p = String(p).toLowerCase(); const old = get(p); st.decls = dropDeclaration(st.decls,p); changed(); return old; },
      item: (i) => (st.decls[i >>> 0] || [''])[0],
      cssText,
      setCssText(v) { st.decls = parseDecls(v === null ? '' : String(v), allowed, false, kind); changed(); },
      length: () => st.decls.length,
      parentRule: () => st.rule || null,
    };
    const prototype = allowed === functionDescriptors ? CSSFunctionDescriptors.prototype
      : kind === 'face' ? CSSFontFaceDescriptors.prototype
      : kind === 'page' ? CSSPageDescriptors.prototype
      : allowed ? CSSPositionTryDescriptors.prototype : CSSStyleProperties.prototype;
    const target = Object.create(prototype);
    hidden(target, S, st);
    const proxy = new Proxy(target, {
      get(t, k) {
        if (typeof k === 'symbol') return t[k];
        if (k === 'constructor') return t[k];
        if (k === 'item' || k === 'setProperty' || k === 'removeProperty'
            || k === 'getPropertyValue' || k === 'getPropertyPriority') return t[k];
        if (k === 'cssText') return cssText();
        if (k === 'length') return st.decls.length;
        if (k === 'parentRule') return st.rule || null;
        if (k === 'cssFloat' && !allowed) return kind === 'page' || kind === 'face' ? undefined : get('float');
        if (isDigits(k)) return methods.item(+k);
        if (k in Object.prototype || k === 'constructor') return t[k];
        if (allowed && !allowed.has(kebab(k))) return t[k];
        return get(kebab(k));
      },
      set(t, k, v) {
        if (typeof k === 'symbol') { t[k] = v; return true; }
        if (k === 'cssText') { methods.setCssText(v); return true; }
        if (allowed && !allowed.has(kebab(k))) { t[k] = v; return true; }
        set(kebab(k), v, false);
        return true;
      },
      has(t, k) { return k in t || (typeof k === 'string' && !allowed && !isDigits(k) && CSS.supports(kebab(k), 'initial')); },
      ownKeys() { return st.decls.map((_, i) => String(i)); },
      getOwnPropertyDescriptor(t, k) {
        if (isDigits(k) && +k < st.decls.length) return { value: st.decls[+k][0], enumerable: true, configurable: true, writable: false };
        return Object.getOwnPropertyDescriptor(t, k);
      },
    });
    ruleDeclarations.set(proxy, methods);
    return proxy;
  }

  // ------------------------------------------------------------ MediaList

  class MediaList {
    constructor() { ILLEGAL(); }
    get mediaText() { return this[S].list.join(', '); }
    set mediaText(v) { this[S].list = N.mediaList(v === null ? '' : String(v)); this[S].changed(); }
    get length() { return this[S].list.length; }
    item(i) { return this[S].list[i] ?? null; }
    // CSSOM "parse a media query": a list of several is not one, and is ignored.
    appendMedium(m) {
      const parsed = N.mediaList(String(m));
      if (parsed.length === 1 && !this[S].list.includes(parsed[0])) { this[S].list.push(parsed[0]); this[S].changed(); }
    }
    deleteMedium(m) {
      const parsed = N.mediaList(String(m));
      if (parsed.length !== 1) return;
      const left = this[S].list.filter((q) => q !== parsed[0]);
      if (left.length === this[S].list.length) throw domError("Failed to execute 'deleteMedium' on 'MediaList': Failed to delete '" + m + "'.", 'NotFoundError');
      this[S].list = left; this[S].changed();
    }
    toString() { return this.mediaText; }
    [Symbol.iterator]() { return this[S].list[Symbol.iterator](); }
  }
  tag(MediaList, 'MediaList');
  function makeMediaList(text, changed) {
    const m = Object.create(MediaList.prototype);
    hidden(m, S, { list: N.mediaList(String(text || '')), changed: changed || (() => {}) });
    return new Proxy(m, { get(t, k) { return isDigits(k) ? t[S].list[+k] : Reflect.get(t, k, t); } });
  }

  // --------------------------------------------------------- CSSRuleList

  class CSSRuleList {
    constructor() { ILLEGAL(); }
    get length() { return this[S]().length; }
    item(i) { return this[S]()[i] ?? null; }
    [Symbol.iterator]() { return this[S]()[Symbol.iterator](); }
  }
  tag(CSSRuleList, 'CSSRuleList');
  function makeRuleList(getter) {
    const l = Object.create(CSSRuleList.prototype);
    hidden(l, S, getter);
    return new Proxy(l, {
      get(t, k) { return isDigits(k) ? (getter()[+k] ?? undefined) : Reflect.get(t, k, t); },
      has(t, k) { return isDigits(k) ? +k < getter().length : k in t; },
      ownKeys(t) { return getter().map((_, i) => String(i)); },
      getOwnPropertyDescriptor(t, k) {
        if (isDigits(k) && +k < getter().length) return { value: getter()[+k], enumerable: true, configurable: true, writable: false };
        return Object.getOwnPropertyDescriptor(t, k);
      },
    });
  }

  // -------------------------------------------------------------- CSSRule

  const TYPES = { STYLE_RULE: 1, CHARSET_RULE: 2, IMPORT_RULE: 3, MEDIA_RULE: 4, FONT_FACE_RULE: 5, PAGE_RULE: 6, KEYFRAMES_RULE: 7, KEYFRAME_RULE: 8, MARGIN_RULE: 9, NAMESPACE_RULE: 10, COUNTER_STYLE_RULE: 11, SUPPORTS_RULE: 12, FONT_FEATURE_VALUES_RULE: 14, FONT_PALETTE_VALUES_RULE: 0 };
  class CSSRule {
    constructor() { ILLEGAL(); }
    get type() { return this[S].type; }
    get cssText() { return this[S].text(); }
    set cssText(_) {}
    get parentRule() { return this[S].parentRule || null; }
    get parentStyleSheet() { return this[S].sheet || null; }
  }
  for (const [k, v] of Object.entries(TYPES)) {
    if (v === 0) continue;
    Object.defineProperty(CSSRule, k, { value: v, enumerable: true });
    Object.defineProperty(CSSRule.prototype, k, { value: v, enumerable: true });
  }
  tag(CSSRule, 'CSSRule');

  // A declaration block with its braces; an empty one is `{ }`.
  const braced = (body) => (body ? `{ ${body} }` : '{ }');

  function touch(rule) {
    let r = rule;
    while (r && r[S].parentRule) r = r[S].parentRule;
    if (r) r[S].ctext = undefined;
    const sheet = r && r[S].sheet;
    if (sheet) sheetChanged(sheet);
  }

  function selectorNamespaces(rule) {
    const sheet = rule[S].sheet;
    if (!sheet) return '';
    const declarations = [];
    for (const r of sheet[S].rules) {
      if (r instanceof CSSNamespaceRule) declarations.push(r[S].condition);
      else if (!(r instanceof CSSImportRule || r instanceof CSSLayerStatementRule)) break;
    }
    return declarations.join(';');
  }

  function styleAncestor(rule, stopAtScope = false) {
    while (rule) {
      if (rule instanceof CSSStyleRule) return rule;
      if (stopAtScope && rule instanceof CSSScopeRule) return null;
      rule = rule[S].parentRule;
    }
    return null;
  }

  function inScopedBlock(rule) {
    while (rule) {
      if (rule instanceof CSSScopeRule) return true;
      rule = rule[S].parentRule;
    }
    return false;
  }

  class CSSStyleRule extends CSSRule {
    get selectorText() {
      const selector = this[S].selector;
      const nested = !!styleAncestor(this[S].parentRule, true);
      const legacy = /:(?:before|after|first-line|first-letter)\b/i.test(selector);
      if (!nested && !legacy && !/[\s*|,>+~\[(]/.test(selector) && !/:nth-/i.test(selector)) return selector;
      let out = N.cssomSerializeSelector(selector, selector.includes('|') || selector.includes('*') ? selectorNamespaces(this) : '', nested);
      // The legacy single-colon pseudo-elements serialize with two colons,
      // and an attribute in "no namespace" drops its empty prefix.
      if (legacy) out = out.replace(/(^|[^:\\]):(before|after|first-line|first-letter)\b/gi, (m, a, b) => `${a}::${b.toLowerCase()}`);
      if (out.includes('[|')) out = out.replace(/\[\|(?!=)/g, '[');
      return out;
    }
    set selectorText(v) {
      // (Input preprocessing: NUL and lone surrogates become U+FFFD.)
      const selector = `${v}`.replace(/[\ud800-\udbff][\udc00-\udfff]|[\ud800-\udfff]|\0/g, (m) => m.length === 2 ? m : '\ufffd').trim();
      const namespaces = selector.includes('|') ? selectorNamespaces(this) : '';
      if (!N.cssomValidSelector(selector, !!styleAncestor(this[S].parentRule, true), namespaces)) return;
      this[S].selector = selector;
      touch(this);
    }
    get style() { return this[S].style; }
    set style(v) { this[S].style.cssText = v; }
    get styleMap() { return null; }
    get cssRules() { return this[S].ruleList || (this[S].ruleList = makeRuleList(() => this[S].children)); }
    insertRule(text, index = 0) { return insertInto(this, this[S].children, text, index); }
    deleteRule(index) { deleteFrom(this, this[S].children, index); }
  }
  tag(CSSStyleRule, 'CSSStyleRule');

  class CSSGroupingRule extends CSSRule {
    get cssRules() { return this[S].ruleList || (this[S].ruleList = makeRuleList(() => this[S].children)); }
    insertRule(text, index = 0) { return insertInto(this, this[S].children, text, index); }
    deleteRule(index) { deleteFrom(this, this[S].children, index); }
  }
  tag(CSSGroupingRule, 'CSSGroupingRule');
  // CSS Nesting: style rules are grouping rules.
  Object.setPrototypeOf(CSSStyleRule.prototype, CSSGroupingRule.prototype);
  Object.setPrototypeOf(CSSStyleRule, CSSGroupingRule);
  class CSSConditionRule extends CSSGroupingRule {
    get conditionText() { return this[S].condition; }
  }
  tag(CSSConditionRule, 'CSSConditionRule');
  class CSSMediaRule extends CSSConditionRule {
    get media() { return this[S].media || (this[S].media = makeMediaList(this[S].condition, () => { this[S].condition = this[S].media.mediaText; touch(this); })); }
    set media(v) { this.media.mediaText = v; }
    get matches() { const c = this[S].condition; try { return g.matchMedia(c).matches; } catch (e) { return false; } }
  }
  tag(CSSMediaRule, 'CSSMediaRule');
  class CSSSupportsRule extends CSSConditionRule {
    get matches() { const c = this[S].condition; try { return g.CSS.supports(c); } catch (e) { return false; } }
  }
  tag(CSSSupportsRule, 'CSSSupportsRule');
  class CSSContainerRule extends CSSConditionRule {
    get conditions() { return Object.freeze((this[S].conditions || []).map((c) => Object.freeze({ name: c[0], query: c[1] }))); }
    get containerName() { const c = this[S].conditions || []; return c.length === 1 ? c[0][0] : ''; }
    get containerQuery() { const c = this[S].conditions || []; return c.length === 1 ? c[0][1] : ''; }
  }
  tag(CSSContainerRule, 'CSSContainerRule');
  class CSSLayerBlockRule extends CSSGroupingRule { get name() { return this[S].condition; } }
  tag(CSSLayerBlockRule, 'CSSLayerBlockRule');
  class CSSLayerStatementRule extends CSSRule { get nameList() { return Object.freeze(this[S].condition.split(',').map((s) => s.trim()).filter(Boolean)); } }
  tag(CSSLayerStatementRule, 'CSSLayerStatementRule');
  class CSSScopeRule extends CSSGroupingRule {
    get start() { return this[S].scopeParts ? this[S].scopeParts[0] : null; }
    get end() { return this[S].scopeParts ? this[S].scopeParts[1] : null; }
  }
  tag(CSSScopeRule, 'CSSScopeRule');
  class CSSStartingStyleRule extends CSSGroupingRule {}
  tag(CSSStartingStyleRule, 'CSSStartingStyleRule');
  class CSSPageRule extends CSSGroupingRule {
    get selectorText() { return this[S].selector; }
    set selectorText(v) {
      const selector = N.cssomPageSelector(String(v));
      if (selector === null) return;
      this[S].selector = selector;
      touch(this);
    }
    get style() { return this[S].style; }
    set style(v) { this[S].style.cssText = v; }
  }
  tag(CSSPageRule, 'CSSPageRule');
  class CSSMarginRule extends CSSRule {
    get name() { return this[S].condition; }
    get style() { return this[S].style; }
    set style(v) { this[S].style.cssText = v; }
  }
  tag(CSSMarginRule, 'CSSMarginRule');
  // Web IDL names the two accessors after the exposed attribute, including
  // aliases such as marginTop and margin-top. A different declaration block
  // may support the same property without implementing this interface.
  function descriptorReceiver(receiver, C) {
    if (!(receiver instanceof C) || !receiver[S]) throw new TypeError('Illegal invocation');
    return receiver;
  }
  function defineDescriptor(C, key, get, set) {
    Object.defineProperty(C.prototype, key, {
      enumerable: true, configurable: true,
      get: Object.defineProperty(get, 'name', { value: `get ${key}` }),
      set: Object.defineProperty(set, 'name', { value: `set ${key}` }),
    });
  }
  function styleDescriptor(C, name) {
    const idl = name.replace(/-([a-z])/g, (_, c) => c.toUpperCase());
    for (const key of new Set([name, idl])) {
      defineDescriptor(C, key,
        function () { return descriptorReceiver(this, C).getPropertyValue(name); },
        function (value) { descriptorReceiver(this, C).setProperty(name, value); });
    }
  }
  class CSSPositionTryDescriptors extends CSSStyleDeclaration {}
  tag(CSSPositionTryDescriptors, 'CSSPositionTryDescriptors');
  const tryDescriptors = new Set(N.cssomTryDescriptors());
  for (const name of tryDescriptors) {
    styleDescriptor(CSSPositionTryDescriptors, name);
  }
  class CSSPositionTryRule extends CSSRule {
    get name() { return this[S].condition; }
    get style() { return this[S].style; }
    set style(value) { this[S].style.cssText = value; }
  }
  tag(CSSPositionTryRule, 'CSSPositionTryRule');
  class CSSFontFaceDescriptors extends CSSStyleDeclaration {}
  tag(CSSFontFaceDescriptors, 'CSSFontFaceDescriptors');
  for (const name of ['src', 'font-family', 'font-style', 'font-weight', 'font-stretch', 'font-width', 'font-size', 'size-adjust', 'unicode-range', 'font-feature-settings', 'font-variation-settings', 'font-named-instance', 'font-display', 'font-language-override', 'ascent-override', 'descent-override', 'line-gap-override', 'superscript-position-override', 'subscript-position-override', 'superscript-size-override', 'subscript-size-override']) {
    styleDescriptor(CSSFontFaceDescriptors, name);
  }
  class CSSFontFaceRule extends CSSRule {
    get style() { return this[S].style; }
    set style(value) { this[S].style.cssText = value; }
  }
  tag(CSSFontFaceRule, 'CSSFontFaceRule');
  class CSSImportRule extends CSSRule {
    get href() { return this[S].import.href; }
    get media() { const st = this[S]; return st.mediaList || (st.mediaList = makeMediaList(st.import.media, () => { st.import.media = st.mediaList.mediaText; touch(this); })); }
    set media(v) { this.media.mediaText = v; }
    get styleSheet() { return importedSheet(this); }
    get layerName() { return this[S].import.layer; }
    get supportsText() { return this[S].import.supports; }
  }
  tag(CSSImportRule, 'CSSImportRule');
  class CSSNamespaceRule extends CSSRule {
    get namespaceURI() { return this[S].namespace[1]; }
    get prefix() { return this[S].namespace[0]; }
  }
  tag(CSSNamespaceRule, 'CSSNamespaceRule');
  class CSSKeyframeRule extends CSSRule {
    get keyText() { return this[S].selector; }
    set keyText(v) {
      if (this[S]?.type !== TYPES.KEYFRAME_RULE) throw new TypeError('Illegal invocation');
      const selector = normKey(v);
      if (selector === null) throw domError('Invalid keyframe selector', 'SyntaxError');
      this[S].selector = selector;
      touch(this);
    }
    get style() { return this[S].style; }
    set style(v) { this[S].style.cssText = v; }
  }
  tag(CSSKeyframeRule, 'CSSKeyframeRule');
  class CSSKeyframesRule extends CSSRule {
    get name() { return this[S].condition; }
    set name(v) { this[S].condition = String(v).trim(); touch(this); }
    get cssRules() { return this[S].ruleList || (this[S].ruleList = makeRuleList(() => this[S].children)); }
    get length() { return this[S].children.length; }
    appendRule(text) {
      if (this[S]?.type !== TYPES.KEYFRAMES_RULE) throw new TypeError('Illegal invocation');
      const chunks = splitRules(`${text}`);
      if (chunks.length !== 1 || chunks.tail) return;
      const r = parseChunk(chunks[0], this[S].sheet, this, true);
      if (r) { this[S].children.push(r); touch(this); }
    }
    deleteRule(key) {
      const rule = this.findRule(key);
      if (!rule) return;
      this[S].children.splice(this[S].children.indexOf(rule), 1);
      rule[S].parentRule = rule[S].sheet = null;
      touch(this);
    }
    findRule(key) {
      const selector = normKey(key), children = this[S].children;
      for (let i = children.length - 1; i >= 0; --i) if (children[i][S].selector === selector) return children[i];
      return null;
    }
  }
  tag(CSSKeyframesRule, 'CSSKeyframesRule');
  const normKey = k => N.cssomKeyframeSelector(`${k}`);

  // @view-transition { navigation: auto | none; types: none | <custom-ident>+ }
  // (CSS View Transitions 2): descriptors are read-only on the rule.
  const CSS_WIDE_OR_DEFAULT = new Set(['initial', 'inherit', 'unset', 'revert', 'revert-layer', 'default']);
  const splitViewTransitionDeclarations = (text) => {
    const out = [];
    let depth = 0, quote = '', start = 0;
    for (let i = 0; i < text.length; i++) {
      const c = text[i];
      if (c === '\\') { i++; continue; }
      if (quote) { if (c === quote) quote = ''; continue; }
      if (c === '"' || c === "'") quote = c;
      else if (c === '(' || c === '[' || c === '{') depth++;
      else if (c === ')' || c === ']' || c === '}') depth = Math.max(0, depth - 1);
      else if (c === ';' && depth === 0) { out.push(text.slice(start, i)); start = i + 1; }
    }
    out.push(text.slice(start));
    return out;
  };
  const parseViewTransitionTypes = (value) => {
    const words = [];
    for (let i = 0, cur = ''; i <= value.length; i++) {
      const c = value[i];
      if (c === '\\' && i + 1 < value.length) { cur += c + value[++i]; continue; }
      if (c === undefined || c === ' ' || c === '\t' || c === '\n' || c === '\r' || c === '\f') { if (cur) words.push(cur); cur = ''; } else cur += c;
    }
    if (!words.length) return null;
    if (words.length === 1 && words[0].toLowerCase() === 'none') return { none: true, list: [] };
    const list = [];
    for (const w of words) {
      if (!/^(?:--|-?(?:[A-Za-z_]|[^\x00-\x7F]|\\[^\n\r\f0-9A-Fa-f]|\\[0-9A-Fa-f]{1,6}[ \t\n\r\f]?))(?:[A-Za-z0-9_-]|[^\x00-\x7F]|\\[^\n\r\f0-9A-Fa-f]|\\[0-9A-Fa-f]{1,6}[ \t\n\r\f]?)*$/.test(w)) return null;
      const ident = w.replace(/\\([0-9A-Fa-f]{1,6})[ \t\n\r\f]?|\\([\s\S])/g, (m, hex, ch) => (hex ? String.fromCodePoint(parseInt(hex, 16) || 0xFFFD) : ch));
      const lower = ident.toLowerCase();
      if (lower === 'none' || CSS_WIDE_OR_DEFAULT.has(lower) || ident.startsWith('-ua-')) return null;
      list.push(ident);
    }
    return { none: false, list };
  };
  const parseViewTransitionRule = (block) => {
    const state = { navigation: '', types: [], typesNone: false };
    for (const declaration of splitViewTransitionDeclarations(block.replace(/\/\*[\s\S]*?\*\//g, ' '))) {
      const i = declaration.indexOf(':');
      if (i < 0) continue;
      const name = declaration.slice(0, i).trim().toLowerCase();
      const value = declaration.slice(i + 1).trim();
      if (/!\s*important\s*$/i.test(value)) continue;
      if (name === 'navigation') {
        const v = value.toLowerCase();
        if (v === 'auto' || v === 'none') state.navigation = v;
      } else if (name === 'types') {
        const parsed = parseViewTransitionTypes(value);
        if (parsed) { state.types = parsed.list; state.typesNone = parsed.none; }
      }
    }
    return state;
  };
  class CSSViewTransitionRule extends CSSRule {
    get navigation() { return this[S].vt.navigation; }
    get types() { return this[S].vtTypes || (this[S].vtTypes = Object.freeze(this[S].vt.types.slice())); }
  }
  tag(CSSViewTransitionRule, 'CSSViewTransitionRule');

  class CSSCounterStyleRule extends CSSRule {
    get name() { return this[S].condition; }
    set name(v) {
      const n = N.cssomCounterName(String(v));
      if (n === null) return;
      this[S].condition = n;
      touch(this);
    }
  }
  for (const [prop, css] of [['system', 'system'], ['symbols', 'symbols'], ['additiveSymbols', 'additive-symbols'], ['negative', 'negative'],
      ['prefix', 'prefix'], ['suffix', 'suffix'], ['range', 'range'], ['pad', 'pad'], ['speakAs', 'speak-as'], ['fallback', 'fallback']]) {
    defineDescriptor(CSSCounterStyleRule, prop,
      function () { return descriptorReceiver(this, CSSCounterStyleRule)[S].style.getPropertyValue(css); },
      function (value) {
        const style = descriptorReceiver(this, CSSCounterStyleRule)[S].style;
        const text = N.cssomCounterDescriptor(css, String(value));
        if (text === null) return;
        if (css === 'system') {
          // The algorithm of a rule cannot change (only its parameters).
          const kind = (t) => (/^\s*([a-z-]+)/i.exec(t) || [])[1];
          const old = style.getPropertyValue('system');
          if (old && kind(old) !== kind(text)) return;
        }
        style.setProperty(css, text);
      });
  }
  tag(CSSCounterStyleRule, 'CSSCounterStyleRule');
  // ---- @font-feature-values
  const FEATURE_TYPES = ['swash', 'stylistic', 'ornaments', 'annotation', 'character-variant', 'styleset', 'historical-forms'];
  const FEATURE_ATTRS = { swash: 'swash', stylistic: 'stylistic', ornaments: 'ornaments', annotation: 'annotation', 'character-variant': 'characterVariant', styleset: 'styleset', 'historical-forms': 'historicalForms' };
  const toUnsignedLong = (v) => { const n = Number(v); if (!Number.isFinite(n)) return 0; const t = Math.trunc(n); return ((t % 4294967296) + 4294967296) % 4294967296; };
  class CSSFontFeatureValuesMap {
    constructor() { ILLEGAL(); }
    get size() { return brandOf(this, CSSFontFeatureValuesMap).size; }
    get(name) { return brandOf(this, CSSFontFeatureValuesMap).get(String(name)); }
    has(name) { return brandOf(this, CSSFontFeatureValuesMap).has(String(name)); }
    set(name, value) {
      const m = brandOf(this, CSSFontFeatureValuesMap);
      if (arguments.length < 2) throw new TypeError("Failed to execute 'set' on 'CSSFontFeatureValuesMap': 2 arguments required.");
      const list = value !== null && typeof value === 'object' && typeof value[Symbol.iterator] === 'function' ? Array.from(value, toUnsignedLong) : [toUnsignedLong(value)];
      m.set(String(name), list);
      this[S].touch();
      return this;
    }
    delete(name) { const r = brandOf(this, CSSFontFeatureValuesMap).delete(String(name)); this[S].touch(); return r; }
    clear() { brandOf(this, CSSFontFeatureValuesMap).clear(); this[S].touch(); }
    forEach(callback) {
      const m = brandOf(this, CSSFontFeatureValuesMap);
      if (typeof callback !== 'function') throw new TypeError("Failed to execute 'forEach' on 'CSSFontFeatureValuesMap': The callback provided as parameter 1 is not a function.");
      const thisArg = arguments[1];
      for (const [k, v] of Array.from(m)) callback.call(thisArg, v, k, this);
    }
    entries() { return Array.from(brandOf(this, CSSFontFeatureValuesMap))[Symbol.iterator](); }
    keys() { return Array.from(brandOf(this, CSSFontFeatureValuesMap).keys())[Symbol.iterator](); }
    values() { return Array.from(brandOf(this, CSSFontFeatureValuesMap).values())[Symbol.iterator](); }
    [Symbol.iterator]() { return this.entries(); }
  }
  tag(CSSFontFeatureValuesMap, 'CSSFontFeatureValuesMap');
  function brandOf(o, C) {
    if (o === null || typeof o !== 'object' || !(o instanceof C) || !o[S]) throw new TypeError('Illegal invocation');
    return o[S].map;
  }
  const makeFeatureMap = (rule) => { const m = Object.create(CSSFontFeatureValuesMap.prototype); hidden(m, S, { map: new Map(), touch: () => touch(rule) }); return m; };
  // The family list of a @font-feature-values / @font-palette-values prelude.
  function splitTop(text, sep) {
    const out = []; let depth = 0, start = 0, quote = '';
    for (let i = 0; i < text.length; i++) {
      const c = text[i];
      if (quote) { if (c === '\\') i++; else if (c === quote) quote = ''; continue; }
      if (c === '"' || c === "'") quote = c;
      else if (c === '\\') i++;
      else if (c === '(' || c === '[') depth++;
      else if (c === ')' || c === ']') depth--;
      else if (c === sep && depth === 0) { out.push(text.slice(start, i)); start = i + 1; }
    }
    out.push(text.slice(start));
    return out;
  }
  function familyList(text) {
    const items = splitTop(text, ',').map((i) => i.trim());
    const out = [];
    for (const item of items) {
      if (!item || /^--/.test(item)) return null;
      const c = N.cssomFontFaceDescriptor('font-family', item);
      if (c === null || c === '""') return null;
      out.push(c);
    }
    return out.length ? out : null;
  }
  const unescapeIdent = (text) => text.replace(/\\(?:([0-9a-fA-F]{1,6})[ \t\n\r\f]?|([\s\S]))/g, (_, hex, ch) => hex ? String.fromCodePoint(Math.min(parseInt(hex, 16) || 0xfffd, 0x10ffff)) : ch);
  const IDENT = /^(?:--|-?(?:[A-Za-z_]|[^\x00-\x7f]|\\[^\n0-9a-fA-F]|\\[0-9a-fA-F]{1,6}[ \t\n\r\f]?))(?:[\w-]|[^\x00-\x7f]|\\[^\n0-9a-fA-F]|\\[0-9a-fA-F]{1,6}[ \t\n\r\f]?)*$/;
  // The end of the block or statement starting at `i` (depth-aware).
  function skipBlock(text, i) {
    let depth = 0, quote = '';
    for (; i < text.length; i++) {
      const c = text[i];
      if (quote) { if (c === '\\') i++; else if (c === quote) quote = ''; continue; }
      if (c === '"' || c === "'") quote = c;
      else if (c === '\\') i++;
      else if (c === '{') depth++;
      else if (c === '}') { depth--; if (depth <= 0) return i + 1; }
    }
    return text.length;
  }
  function parseFeatureBody(rule, text) {
    text = text.replace(/\/\*[\s\S]*?(?:\*\/|$)/g, ' ');
    const maps = rule[S].maps;
    let i = 0;
    const n = text.length;
    while (i < n) {
      if (/[\s;,]/.test(text[i])) { i++; continue; }
      if (text[i] === '@') {
        const m = /^@(-?[A-Za-z_][\w-]*)/.exec(text.slice(i));
        let j = i + (m ? m[0].length : 1);
        // The prelude runs to the block or the semicolon.
        let quote = '', depth = 0;
        let brace = -1, end = n;
        for (; j < n; j++) {
          const c = text[j];
          if (quote) { if (c === '\\') j++; else if (c === quote) quote = ''; continue; }
          if (c === '"' || c === "'") quote = c;
          else if (c === '(' || c === '[') depth++;
          else if (c === ')' || c === ']') depth--;
          else if (c === '{' && depth <= 0) { brace = j; break; }
          else if (c === ';' && depth <= 0) { end = j + 1; break; }
        }
        if (brace < 0) { i = end; continue; }
        const stop = skipBlock(text, brace);
        const body = text.slice(brace + 1, text[stop - 1] === '}' ? stop - 1 : stop);
        const prelude = text.slice(i + (m ? m[0].length : 1), brace).trim();
        const type = m ? m[1].toLowerCase() : '';
        if (!prelude && FEATURE_TYPES.includes(type)) parseFeatureDecls(maps[type], type, body);
        i = stop;
        continue;
      }
      // A declaration of the rule itself, or junk.
      let j = i, quote = '', depth = 0, brace = -1;
      for (; j < n; j++) {
        const c = text[j];
        if (quote) { if (c === '\\') j++; else if (c === quote) quote = ''; continue; }
        if (c === '"' || c === "'") quote = c;
        else if (c === '(' || c === '[') depth++;
        else if (c === ')' || c === ']') depth--;
        else if (c === '{' && depth <= 0) { brace = j; break; }
        else if (c === ';' && depth <= 0) break;
      }
      if (brace >= 0) { i = skipBlock(text, brace); continue; }
      const m = /^\s*font-display\s*:\s*(auto|block|swap|fallback|optional)\s*$/i.exec(text.slice(i, j));
      if (m) rule[S].display = m[1].toLowerCase();
      i = j + 1;
    }
  }
  // The identifier at the start of `text` (escapes included) and the rest.
  function scanName(text) {
    let i = 0;
    const n = text.length;
    while (i < n && /\s/.test(text[i])) i++;
    const start = i;
    while (i < n) {
      const c = text[i];
      if (c === '\\') {
        if (i + 1 >= n) break;
        const m = /^\\[0-9a-fA-F]{1,6}[ \t\n\r\f]?/.exec(text.slice(i));
        i += m ? m[0].length : 2;
      } else if (/[\w-]/.test(c) || c.charCodeAt(0) > 127) i++;
      else break;
    }
    return [text.slice(start, i), text.slice(i)];
  }
  function parseFeatureDecls(map, type, body) {
    const max = { stylistic: 1, swash: 1, ornaments: 1, annotation: 1, 'character-variant': 2, styleset: 20, 'historical-forms': 1 }[type];
    for (const decl of splitTop(body, ';')) {
      const [rawName, rest] = scanName(decl);
      const after = rest.trimStart();
      if (!after.startsWith(':') || !IDENT.test(rawName)) continue;
      const words = after.slice(1).trim().split(/\s+/);
      if (words.length < 1 || words.length > max || !words.every((w) => /^\d+$/.test(w))) continue;
      const values = words.map(Number);
      if (values.some((v) => v > 4294967295)) continue;
      map.set(unescapeIdent(rawName), values);
    }
  }
  function featureValuesText(rule) {
    const st = rule[S];
    const parts = [];
    if (st.display) parts.push(`font-display: ${st.display};`);
    for (const type of FEATURE_TYPES) {
      const map = st.maps[type][S].map;
      if (!map.size) continue;
      const decls = Array.from(map, ([k, v]) => `${CSS.escape(k)}: ${v.join(' ')};`);
      parts.push(`@${type} { ${decls.join(' ')} }`);
    }
    return `@font-feature-values ${st.families.join(', ')} { ${parts.length ? parts.join(' ') + ' ' : ''}}`;
  }
  class CSSFontFeatureValuesRule extends CSSRule {
    get fontFamily() { return this[S].families.join(', '); }
    set fontFamily(v) { const f = familyList(String(v)); if (f) { this[S].families = f; touch(this); } }
  }
  for (const [type, attr] of Object.entries(FEATURE_ATTRS)) {
    Object.defineProperty(CSSFontFeatureValuesRule.prototype, attr, {
      get: Object.defineProperty(function () { return this[S].maps[type]; }, 'name', { value: `get ${attr}` }),
      enumerable: true, configurable: true,
    });
  }
  tag(CSSFontFeatureValuesRule, 'CSSFontFeatureValuesRule');

  // ---- @font-palette-values
  const GENERIC_COLOR = /currentcolor|light-dark\(|(?:^|[^\w-])(?:canvas|canvastext|linktext|visitedtext|activetext|buttonface|buttontext|buttonborder|field|fieldtext|highlight|highlighttext|selecteditem|selecteditemtext|mark|marktext|graytext|accentcolor|accentcolortext)(?![\w-])/i;
  function paletteDescriptor(name, value) {
    value = value.trim();
    switch (name) {
      case 'font-family': return familyList(value) ? familyList(value).join(', ') : null;
      case 'base-palette':
        if (/^(light|dark)$/i.test(value)) return value.toLowerCase();
        return /^\d+$/.test(value) ? String(Number(value)) : null;
      case 'override-colors': {
        const out = [];
        for (const item of splitTop(value, ',')) {
          const m = /^\s*(\d+)\s+([\s\S]+?)\s*$/.exec(item);
          if (!m || GENERIC_COLOR.test(m[2])) return null;
          const color = N.cssomSpecifiedValue('color', m[2]);
          if (color === null || cssWide.has(color)) return null;
          out.push(`${Number(m[1])} ${color}`);
        }
        return out.length ? out.join(', ') : null;
      }
      default: return null;
    }
  }
  class CSSFontPaletteValuesRule extends CSSRule {
    get name() { return this[S].name; }
    get fontFamily() { return this[S].values['font-family'] || ''; }
    get basePalette() { return this[S].values['base-palette'] || ''; }
    get overrideColors() { return this[S].values['override-colors'] || ''; }
  }
  tag(CSSFontPaletteValuesRule, 'CSSFontPaletteValuesRule');
  class CSSPropertyRule extends CSSRule {
    get name() { return this[S].info[0]; }
    get syntax() { return this[S].info[1]; }
    get inherits() { return this[S].info[2]; }
    get initialValue() { return this[S].info[3]; }
  }
  tag(CSSPropertyRule, 'CSSPropertyRule');
  const unq = (s) => String(s).trim().replace(/^["']|["']$/g, '');
  class CSSNestedDeclarations extends CSSRule {
    get style() { return this[S].style; }
    set style(v) { this[S].style.cssText = v; }
  }
  tag(CSSNestedDeclarations, 'CSSNestedDeclarations');

  class CSSFunctionRule extends CSSGroupingRule {
    get name() { return this[S].signature[0]; }
    get returnType() { return this[S].signature[2]; }
    getParameters() {
      return this[S].signature[1].map(([name, type, defaultValue]) =>
        defaultValue === null ? { name, type } : { name, type, defaultValue });
    }
  }
  tag(CSSFunctionRule, 'CSSFunctionRule');

  class CSSFunctionDeclarations extends CSSRule {
    get style() { return this[S].style; }
    set style(v) { this[S].style.cssText = v; }
  }
  tag(CSSFunctionDeclarations, 'CSSFunctionDeclarations');

  class CSSFunctionDescriptors extends CSSStyleDeclaration {
    get result() { return this.getPropertyValue('result'); }
    set result(value) { this.setProperty('result', value); }
  }
  tag(CSSFunctionDescriptors, 'CSSFunctionDescriptors');
  const functionDescriptors = { has: (name) => name === 'result' || name.startsWith('--') };

  function newRule(C, type, data) {
    const r = Object.create(C.prototype);
    hidden(r, S, Object.assign({ type, children: [], condition: '', selector: '', sheet: null, parentRule: null }, data));
    return r;
  }

  // A parsed rule's declaration object (a Proxy with its methods) is made when
  // `style` is first read; most rules of a big sheet are only ever matched or
  // serialized.
  function lazyStyle(r, raw) {
    const st = r[S];
    let made = null;
    Object.defineProperty(st, 'style', { get() { return made || (made = makeDecl(r, raw)); }, set(v) { made = v; }, configurable: true, enumerable: true });
    st.declText = () => {
      if (made || !rawText || requiresParsedText(raw)) return (made || (made = makeDecl(r, raw))).cssText;
      const t = raw.trim();
      return t && !t.endsWith(';') ? t + ';' : t;
    };
  }

  function serializeChildren(r) { return r[S].children.map((c) => c.cssText).filter(Boolean).map((text) => '  ' + text).join('\n'); }

  function serializeGroup(name, rule) {
    const children = serializeChildren(rule);
    return `${name} {\n${children ? children + '\n' : ''}}`;
  }

  const nestedGroups = new Set(['media', 'supports', 'container', 'layer', 'scope', 'starting-style', 'document', '-moz-document']);
  const functionGroups = new Set(['media', 'supports', 'container']);
  const nonNestedRules = new Set(['charset', 'import', 'namespace', 'font-face', 'keyframes', '-webkit-keyframes', '-moz-keyframes', 'page', 'position-try', 'property', 'counter-style', 'font-feature-values', 'font-palette-values', 'function', 'view-transition']);
  const inFunctionBody = (rule) => !!rule && (rule instanceof CSSFunctionRule || rule[S].inFunction);

  // ---- @layer names and @import preludes

  const identSource = '(?:--|-?(?:[A-Za-z_\\u0080-\\uffff]|\\\\[^\\n]))(?:[\\w\\u0080-\\uffff-]|\\\\[^\\n])*';
  const layerNameRe = new RegExp('^' + identSource + '(?:\\.' + identSource + ')*$');
  const parseLayerName = (text) => { text = text.trim(); return layerNameRe.test(text) ? text : null; };
  // `a, b.c` -> ['a', 'b.c']; null when invalid.
  function parseLayerStatement(text) {
    const names = text.split(',').map(parseLayerName);
    return names.every((n) => n !== null) ? names : null;
  }

  // The index of the parenthesis closing the one at `open` (strings skipped).
  function matchParen(text, open) {
    let depth = 0, quote = '';
    for (let i = open; i < text.length; i++) {
      const c = text[i];
      if (quote) { if (c === '\\') i++; else if (c === quote) quote = ''; continue; }
      if (c === '"' || c === "'") quote = c;
      else if (c === '(') depth++;
      else if (c === ')' && --depth === 0) return i;
    }
    return -1;
  }

  // `url("x") layer(a) supports(display: grid) screen` -> its parts, or null.
  function parseImportPrelude(text) {
    let m = /^(?:url\(\s*(?:"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)'|([^\s"')]*))\s*\)|"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)')/i.exec(text);
    let modifiers = '';
    if (!m) {
      // `url("x" cross-origin(anonymous) integrity("...") referrer-policy(origin))`
      const q = /^url\(\s*(?:"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)')\s+(?=[a-z])/i.exec(text);
      if (!q) return null;
      const close = matchParen(text, 3);
      if (close < 0) return null;
      const slots = [null, null, null];
      let mods = text.slice(q[0].length, close).trim();
      while (mods) {
        const mm = /^(cross-origin|integrity|referrer-policy)\(\s*("(?:[^"\\]|\\.)*"|[a-z-]+)\s*\)\s*/i.exec(mods);
        if (!mm) return null;
        const kind = mm[1].toLowerCase(), arg = mm[2];
        const slot = kind === 'cross-origin' ? 0 : kind === 'integrity' ? 1 : 2;
        if (slots[slot] !== null) return null;
        if (slot === 1 ? arg[0] !== '"' : arg[0] === '"') return null;
        if (slot === 0 && !/^(anonymous|use-credentials)$/i.test(arg)) return null;
        if (slot === 2 && !/^(no-referrer|no-referrer-when-downgrade|same-origin|origin|strict-origin|origin-when-cross-origin|strict-origin-when-cross-origin|unsafe-url)$/i.test(arg)) return null;
        slots[slot] = `${kind}(${slot === 1 ? arg : arg.toLowerCase()})`;
        mods = mods.slice(mm[0].length);
      }
      modifiers = slots.filter((x) => x !== null).map((x) => ' ' + x).join('');
      m = [text.slice(0, close + 1), q[1], q[2]];
    }
    const href = (m[1] ?? m[2] ?? m[3] ?? m[4] ?? m[5]).replace(/\\(.)/g, '$1');
    let rest = text.slice(m[0].length).trim();
    let layer = null, supports = null;
    let lm = /^layer(?![\w(-])/i.exec(rest);
    if (lm) { layer = ''; rest = rest.slice(lm[0].length).trim(); }
    else if (/^layer\(/i.test(rest)) {
      const close = matchParen(rest, 5);
      const name = close < 0 ? null : parseLayerName(rest.slice(6, close));
      if (name !== null) { layer = name; rest = rest.slice(close + 1).trim(); }
    }
    if (/^supports\(/i.test(rest)) {
      const close = matchParen(rest, 8);
      if (close >= 0) { supports = rest.slice(9, close).trim(); rest = rest.slice(close + 1).trim(); }
    }
    // What is left is a media query list; `layer()` that names no layer is
    // part of it, and so not a valid one.
    return { href, modifiers, layer, supports, media: /^layer\(/i.test(rest) ? N.mediaSerialize(rest) : rest };
  }
  const importText = (i) => '@import url("' + i.href.replace(/["\\]/g, '\\$&').replace(/\n/g, '\\a ') + '"' + (i.modifiers || '') + ')'
    + (i.layer === null ? '' : i.layer === '' ? ' layer' : ` layer(${i.layer})`)
    + (i.supports === null ? '' : ` supports(${i.supports})`)
    + (i.media ? ' ' + i.media : '') + ';';

  // Build a rule object from a split chunk.
  // The sixteen margin boxes are only legal as children of @page.
  const marginBox = /^@((?:top|bottom)-(?:left(?:-corner)?|center|right(?:-corner)?)|(?:left|right)-(?:top|middle|bottom))$/i;
  function pageBody(rule, text) {
    const st = rule[S];
    let declarations = '';
    for (const chunk of splitRules(text, true)) {
      if (chunk.block === null && chunk.prelude[0] !== '@') {
        declarations += chunk.prelude + ';';
      } else {
        const margin = parseChunk(chunk, st.sheet, rule, false);
        if (margin) st.children.push(margin);
      }
    }
    st.style = makeDecl(rule, declarations, undefined, null, 'page');
    st.text = () => {
      const body = [st.style.cssText, ...st.children.map(c => c.cssText)].filter(Boolean).join(' ');
      return `@page ${st.selector ? st.selector + ' ' : ''}${braced(body)}`;
    };
  }
  // `at-rule( @a\31 b )` -> `at-rule(@a1b)`: the at-keyword is serialized as
  // an identifier, the rest of the condition is kept.
  function serializeSupports(text) {
    if (!/at-rule\(/i.test(text)) return text;
    return text.replace(/at-rule\(\s*@((?:[^\s)\\]|\\[0-9a-fA-F]{1,6}\s?|\\[\s\S])+)\s*\)/gi, (m, name) => {
      const raw = name.replace(/\\([0-9a-fA-F]{1,6})\s?|\\([\s\S])/g, (x, hex, ch) => hex ? String.fromCodePoint(Math.min(parseInt(hex, 16) || 0xfffd, 0x10ffff)) : ch);
      return `at-rule(@${CSS.escape(raw)})`;
    });
  }

  function parseChunk(chunk, sheet, parent, inKeyframes) {
    const { prelude, block } = chunk;
    const inFunction = inFunctionBody(parent);
    const context = { sheet, parentRule: parent || null, inFunction };
    let r;
    if (parent instanceof CSSPageRule) {
      const match = block !== null && marginBox.exec(prelude);
      if (!match) return null;
      const condition = match[1].toLowerCase();
      r = newRule(CSSMarginRule, TYPES.MARGIN_RULE, { ...context, condition });
      r[S].style = makeDecl(r, block, undefined, null, 'margin');
      r[S].text = () => `@${condition} ${braced(r[S].style.cssText)}`;
      return r;
    }
    if (inKeyframes) {
      const selector = normKey(prelude);
      if (block === null || selector === null) return null;
      r = newRule(CSSKeyframeRule, TYPES.KEYFRAME_RULE, { selector });
      r[S].style = makeDecl(r, block || '');
      r[S].text = () => `${r[S].selector} { ${r[S].style.cssText} }`;
    } else if (prelude[0] === '@') {
      const m = /^@([-\w]+)\s*([\s\S]*)$/.exec(prelude);
      const name = m ? m[1].toLowerCase() : '';
      const rest = m ? m[2].trim() : '';
      const insideStyle = !!styleAncestor(parent);
      if (insideStyle && (block === null || !nestedGroups.has(name))) return null;
      if (inFunction && (block === null || !functionGroups.has(name))) return null;
      const group = (C, type, kw) => {
        const rr = newRule(C, type, { ...context, condition: kw === 'media' ? N.mediaSerialize(rest) : kw === 'supports' ? serializeSupports(rest) : rest });
        rr[S].children = insideStyle || inFunction || inScopedBlock(rr) ? parseNestedBody(block, rr, false).children : parseList(block || '', sheet, rr);
        rr[S].text = () => serializeGroup(`@${kw}${rr[S].condition || kw === 'media' ? ' ' + rr[S].condition : ''}`, rr);
        return rr;
      };
      switch (block === null ? name + ';' : name) {
        case 'media': r = group(CSSMediaRule, TYPES.MEDIA_RULE, 'media'); break;
        case 'supports': r = group(CSSSupportsRule, TYPES.SUPPORTS_RULE, 'supports'); break;
        case 'container': {
          const conditions = N.containerParse(rest);
          if (!conditions) return null;
          r = group(CSSContainerRule, 0, 'container');
          r[S].conditions = conditions;
          // (Syntax kept as written, a `<general-enclosed>`, serializes as written.)
          r[S].condition = conditions.length === 1 && conditions[0][2] ? rest
            : conditions.map((c) => (c[0] && c[1] ? c[0] + ' ' + c[1] : c[0] || c[1])).join(', ');
          break;
        }
        case 'layer': {
          const name = rest === '' ? '' : parseLayerName(rest);
          if (name === null) return null;
          r = group(CSSLayerBlockRule, 0, 'layer');
          r[S].condition = name;
          break;
        }
        case 'scope': {
          const parts = N.cssomScope(rest, insideStyle || inScopedBlock(parent));
          if (!parts) return null;
          r = group(CSSScopeRule, 0, 'scope');
          r[S].scopeParts = parts;
          r[S].condition = (parts[0] === null ? '' : `(${parts[0]})`) + (parts[1] === null ? '' : `${parts[0] === null ? '' : ' '}to (${parts[1]})`);
          break;
        }
        // (It takes no prelude.)
        case 'starting-style': if (rest !== '') return null; r = group(CSSStartingStyleRule, 0, 'starting-style'); break;
        case 'document': case '-moz-document': r = group(CSSGroupingRule, 0, name); break;
        case 'function': {
          const signature = N.cssomFunctionSignature(rest);
          if (!signature) return null;
          r = newRule(CSSFunctionRule, 0, { ...context, signature });
          r[S].children = parseNestedBody(block, r, false).children;
          r[S].text = () => {
            const head = '@function ' + signature[3];
            const kids = r[S].children;
            if (kids.length > 1 || (kids.length && !(kids[0] instanceof CSSFunctionDeclarations))) return serializeGroup(head, r);
            const declarations = kids[0]?.cssText;
            return declarations ? `${head} { ${declarations} }` : `${head} { }`;
          };
          break;
        }
        case 'keyframes': case '-webkit-keyframes': case '-moz-keyframes': {
          {
            // `<custom-ident> | <string>`: no CSS-wide keyword, `default` or `none`, no empty string.
            const nm = rest.trim();
            const quoted = /^"(?:[^"\\\n]|\\.)+"$|^'(?:[^'\\\n]|\\.)+'$/.test(nm);
            const ident = /^(?:--|-?[A-Za-z_\u0080-\uffff\\])(?:[\w\-\u0080-\uffff]|\\.)*$/.test(nm) && !/^(?:none|default|initial|inherit|unset|revert|revert-layer)$/i.test(nm);
            if (!quoted && !ident) return null;
          }
          // Indexed getter (CSS Animations: `rule[0]` is its first keyframe).
          r = new Proxy(newRule(CSSKeyframesRule, TYPES.KEYFRAMES_RULE, { condition: unq(rest) }),
            { get(t, k) { return isDigits(k) ? t[S].children[+k] : Reflect.get(t, k, t); } });
          r[S].children = splitRules(block || '').map((c) => parseChunk(c, sheet, r, true)).filter(Boolean);
          const kw = name;
          r[S].text = () => `@${kw} ${r[S].condition} {\n${serializeChildren(r)}\n}`;
          break;
        }
        case 'position-try': {
          const ident = N.cssomTryName(rest);
          if (ident === null || (parent && !(parent instanceof CSSGroupingRule))) return null;
          r = newRule(CSSPositionTryRule, 0, { condition: CSS.escape(ident) });
          r[S].style = makeDecl(r, block, tryDescriptors);
          r[S].text = () => {
            const text = r[S].style.cssText;
            return `@position-try ${r.name} { ${text}${text ? ' ' : ''}}`;
          };
          break;
        }
        case 'font-face':
          r = newRule(CSSFontFaceRule, TYPES.FONT_FACE_RULE, {});
          r[S].style = makeDecl(r, block, undefined, null, 'face');
          r[S].text = () => `@font-face ${braced(r[S].style.cssText)}`;
          break;
        case 'page': {
          if (block === null) return null;
          const selector = N.cssomPageSelector(rest);
          if (selector === null) return null;
          r = newRule(CSSPageRule, TYPES.PAGE_RULE, { ...context, selector });
          pageBody(r, block);
          break;
        }
        case 'property': {
          // [name, syntax, inherits, initial value or null, cssText]; null
          // for an invalid rule (dropped).
          const info = N.cssomPropertyRule(rest, block);
          if (!info) return null;
          r = newRule(CSSPropertyRule, 0, { condition: info[0], info });
          r[S].style = makeDecl(r, block);
          r[S].text = () => info[4];
          break;
        }
        case 'view-transition': {
          if (rest !== '' || parent && !(parent instanceof CSSGroupingRule)) return null;
          r = newRule(CSSViewTransitionRule, 0, { ...context });
          r[S].vt = parseViewTransitionRule(block);
          r[S].text = () => {
            const vt = r[S].vt, parts = [];
            if (vt.navigation) parts.push(`navigation: ${vt.navigation};`);
            if (vt.typesNone) parts.push('types: none;');
            else if (vt.types.length) parts.push(`types: ${vt.types.map((t) => CSS.escape(t)).join(' ')};`);
            return `@view-transition { ${parts.join(' ')}${parts.length ? ' ' : ''}}`;
          };
          break;
        }
        case 'counter-style':
          if (N.cssomCounterName(rest) === null) return null;
          r = newRule(CSSCounterStyleRule, TYPES.COUNTER_STYLE_RULE, { condition: rest });
          r[S].style = makeDecl(r, block, counterDescriptors);
          r[S].text = () => `@counter-style ${r[S].condition} { ${r[S].style.cssText} }`;
          break;
        case 'font-feature-values': {
          const families = block === null ? null : familyList(rest);
          if (!families) return null;
          r = newRule(CSSFontFeatureValuesRule, TYPES.FONT_FEATURE_VALUES_RULE, { condition: rest });
          r[S].families = families;
          r[S].maps = {};
          for (const type of FEATURE_TYPES) r[S].maps[type] = makeFeatureMap(r);
          parseFeatureBody(r, block);
          r[S].text = () => featureValuesText(r);
          break;
        }
        case 'font-palette-values': {
          if (block === null || !IDENT.test(rest) || !rest.startsWith('--')) return null;
          const name = unescapeIdent(rest);
          r = newRule(CSSFontPaletteValuesRule, TYPES.FONT_PALETTE_VALUES_RULE, { condition: rest });
          r[S].name = name;
          r[S].values = {};
          for (const [dn, dv] of parseDecls(block, undefined, false, 'palette')) r[S].values[dn] = dv;
          r[S].text = () => {
            const decls = Object.entries(r[S].values).map(([k, v]) => `${k}: ${v};`);
            return `@font-palette-values ${CSS.escape(name)} { ${decls.length ? decls.join(' ') + ' ' : ''}}`;
          };
          break;
        }
        case 'import;': {
          const info = parseImportPrelude(rest);
          if (!info) return null;
          r = newRule(CSSImportRule, TYPES.IMPORT_RULE, { condition: rest, import: info });
          r[S].text = () => importText(r[S].import);
          break;
        }
        case 'namespace;':
          {
            const namespace = N.cssomNamespace(rest);
            if (!namespace) return null;
            r = newRule(CSSNamespaceRule, TYPES.NAMESPACE_RULE, { condition: rest, namespace });
          }
          r[S].text = () => `@namespace ${r[S].condition};`;
          break;
        case 'layer;': {
          const names = parseLayerStatement(rest);
          if (!names || insideStyle) return null;
          r = newRule(CSSLayerStatementRule, 0, { condition: names.join(', ') });
          r[S].text = () => `@layer ${r[S].condition};`;
          break;
        }
        case 'charset;':
          return null;
        default:
          // Unknown at-rules are dropped.
          return null;
      }
    } else {
      if (!prelude || block === null || inFunction) return null;
      r = newRule(CSSStyleRule, TYPES.STYLE_RULE, { ...context, selector: prelude });
      const insideStyle = !!styleAncestor(parent);
      // A stylesheet drops invalid selector lists. insertRule turns the
      // same parse failure into a SyntaxError.
      const namespaces = prelude.includes('|') ? selectorNamespaces(r) : '';
      // Directly in `@scope`, a selector may be relative to the scope root.
      const relative = !styleAncestor(parent, true) && inScopedBlock(parent) && /(^|,)\s*[>+~]/.test(prelude);
      if (!N.cssomValidSelector(prelude, relative || (insideStyle && !!styleAncestor(parent, true)), namespaces, !insideStyle && !relative)) return null;
      const nested = block.includes('{') ? parseNestedBody(block, r, true) : null;
      const declarations = nested ? nested.leading : block;
      if (insideStyle || nested) r[S].style = makeDecl(r, declarations, undefined, parseDecls(declarations));
      else lazyStyle(r, declarations);
      if (nested) r[S].children = nested.children;
      r[S].text = () => {
        const decls = r[S].declText ? r[S].declText() : r[S].style.cssText;
        if (!r[S].children.length) return `${r.selectorText} { ${decls}${decls ? ' ' : ''}}`;
        const children = serializeChildren(r);
        const body = [decls ? '  ' + decls : '', children].filter(Boolean).join('\n');
        return `${r.selectorText} {\n${body ? body + '\n' : ''}}`;
      };
    }
    r[S].sheet = sheet;
    r[S].parentRule = parent || null;
    for (const c of r[S].children) { c[S].parentRule = r; c[S].sheet = sheet; }
    return r;
  }

  function makeNestedDeclarations(text, parent, validate = false) {
    const declarations = parseDecls(text, undefined, validate);
    if (!declarations.length) return null;
    const rule = newRule(CSSNestedDeclarations, 0, { sheet: parent[S].sheet, parentRule: parent });
    rule[S].style = makeDecl(rule, '', undefined, declarations);
    rule[S].text = () => rule[S].style.cssText;
    return rule;
  }

  function makeFunctionDeclarations(text, parent) {
    const declarations = parseDecls(text, functionDescriptors);
    if (!declarations.length) return null;
    const rule = newRule(CSSFunctionDeclarations, 0, { sheet: parent[S].sheet, parentRule: parent });
    rule[S].style = makeDecl(rule, '', functionDescriptors, declarations);
    rule[S].text = () => rule[S].style.cssText;
    return rule;
  }

  // Only declarations preceding the first nested rule belong to an outer
  // style rule's own declaration block. Group rules always expose runs.
  function parseNestedBody(text, parent, ownStyle) {
    const children = [];
    const makeDeclarations = inFunctionBody(parent) ? makeFunctionDeclarations : makeNestedDeclarations;
    let leading = '', pending = '';
    const flush = () => {
      if (ownStyle && !children.length) leading = pending;
      else if (pending) {
        const rule = makeDeclarations(pending, parent);
        if (rule) children.push(rule);
      }
      pending = '';
    };
    for (const chunk of splitRules(text, true)) {
      if (chunk.block === null && chunk.prelude[0] !== '@') {
        pending += chunk.prelude + ';';
        continue;
      }
      const rule = parseChunk(chunk, parent[S].sheet, parent, false);
      if (rule) {
        flush();
        children.push(rule);
      }
    }
    flush();
    return { leading, children };
  }

  function parseList(text, sheet, parent) {
    const rules = [];
    if (!parent) sheet[S].rules = rules;
    // @import may follow only @import and @layer statements, @namespace
    // those and other @namespace rules; neither goes inside a rule.
    let stage = 0;
    for (const chunk of splitRules(String(text))) {
      const rule = parseChunk(chunk, sheet, parent, false);
      if (!rule) continue;
      if (rule instanceof CSSImportRule) { if (parent || stage > 0) continue; }
      else if (rule instanceof CSSNamespaceRule) { if (parent || stage > 1) continue; stage = 1; }
      else if (!(rule instanceof CSSLayerStatementRule)) stage = 2;
      rules.push(rule);
    }
    return rules;
  }

  function insertInto(owner, list, text, index) {
    index = index === undefined ? 0 : Number(index) >>> 0;
    if (index > list.length) throw domError(`Failed to execute 'insertRule' on '${owner instanceof CSSStyleSheet ? 'CSSStyleSheet' : 'CSSRule'}': The index provided (${index}) is larger than the maximum index (${list.length}).`, 'IndexSizeError');
    const sheet = owner instanceof CSSStyleSheet ? owner : owner[S].sheet;
    const parent = owner instanceof CSSStyleSheet ? null : owner;
    const insideStyle = !!styleAncestor(parent);
    const inFunction = inFunctionBody(parent);
    const allowsDeclarations = insideStyle || inFunction || inScopedBlock(parent);
    const input = String(text);
    const chunks = splitRules(input, allowsDeclarations);
    let rule = null;
    if (allowsDeclarations && chunks.length && chunks.every((chunk) => chunk.block === null && chunk.prelude[0] !== '@')) {
      rule = inFunction ? makeFunctionDeclarations(input, parent) : makeNestedDeclarations(input, parent, true);
    } else if (chunks.length === 1) {
      const name = /^@([-\w]+)/.exec(chunks[0].prelude)?.[1].toLowerCase();
      if (insideStyle && nonNestedRules.has(name)) throw domError('Rule is not permitted inside a style rule.', 'HierarchyRequestError');
      // CSSOM "insert a CSS rule": @import and @namespace only go in a style sheet.
      if (parent && (name === 'import' || name === 'namespace')) throw domError("Failed to execute 'insertRule' on 'CSSRule': Failed to insert the rule.", 'HierarchyRequestError');
      // Anything after the one rule is a syntax error.
      if (chunks.tail) throw domError(`Failed to execute 'insertRule': Failed to parse the rule '${text}'.`, 'SyntaxError');
      rule = parseChunk(chunks[0], sheet, parent, false);
    }
    if (!rule) throw domError(`Failed to execute 'insertRule': Failed to parse the rule '${text}'.`, 'SyntaxError');
    if (owner instanceof CSSStyleSheet) {
      // @import (and @charset, @layer statements) lead a sheet: nothing
      // else may precede an @import.
      const leading = (r) => r instanceof CSSImportRule || r instanceof CSSLayerStatementRule;
      if (rule instanceof CSSImportRule && list.slice(0, index).some((r) => !leading(r))) throw domError("Failed to execute 'insertRule' on 'CSSStyleSheet': Failed to insert the rule.", 'HierarchyRequestError');
      if (!leading(rule) && list.slice(index).some((r) => r instanceof CSSImportRule)) throw domError("Failed to execute 'insertRule' on 'CSSStyleSheet': Failed to insert the rule.", 'HierarchyRequestError');
      // @namespace goes after those and before everything else, and only a
      // sheet of nothing but @import and @namespace takes one.
      if (rule instanceof CSSNamespaceRule) {
        if (list.slice(0, index).some((r) => !leading(r) && !(r instanceof CSSNamespaceRule)) || list.slice(index).some((r) => r instanceof CSSImportRule)) throw domError("Failed to execute 'insertRule' on 'CSSStyleSheet': Failed to insert the rule.", 'HierarchyRequestError');
        if (list.some((r) => !leading(r) && !(r instanceof CSSNamespaceRule))) throw domError("Failed to execute 'insertRule' on 'CSSStyleSheet': Failed to insert the @namespace rule.", 'InvalidStateError');
      } else if (!leading(rule) && list.slice(index).some((r) => r instanceof CSSNamespaceRule)) {
        throw domError("Failed to execute 'insertRule' on 'CSSStyleSheet': Failed to insert the rule.", 'HierarchyRequestError');
      }
    }
    if (owner instanceof CSSStyleSheet && rule instanceof CSSImportRule && owner[S].constructed) throw domError("Can't insert @import rules into a constructed stylesheet.", 'SyntaxError');
    list.splice(index, 0, rule);
    if (rule instanceof CSSNamespaceRule && sheet) sheet[S].nsEpoch = (sheet[S].nsEpoch || 0) + 1;
    if (owner instanceof CSSStyleSheet) sheetChanged(owner); else touch(owner);
    return index;
  }

  // A rule that left its sheet no longer has a parent sheet (nor do its
  // nested rules).
  function detachRule(rule, nested) {
    const st = rule[S];
    if (!st) return;
    st.sheet = null;
    if (!nested) st.parentRule = null;
    if (Array.isArray(st.children)) for (const c of st.children) detachRule(c, true);
  }

  function deleteFrom(owner, list, index) {
    index = Number(index) >>> 0;
    if (index >= list.length) throw domError(`Failed to execute 'deleteRule': The index provided (${index}) is larger than the maximum index (${list.length - 1}).`, 'IndexSizeError');
    if (owner instanceof CSSStyleSheet && list[index] instanceof CSSNamespaceRule && list.some((r) => !(r instanceof CSSImportRule || r instanceof CSSNamespaceRule))) {
      throw domError("Failed to execute 'deleteRule' on 'CSSStyleSheet': Failed to delete the @namespace rule.", 'InvalidStateError');
    }
    const [gone] = list.splice(index, 1);
    if (gone) detachRule(gone);
    if (gone instanceof CSSNamespaceRule && owner instanceof CSSStyleSheet) owner[S].nsEpoch = (owner[S].nsEpoch || 0) + 1;
    if (owner instanceof CSSStyleSheet) sheetChanged(owner); else touch(owner);
  }

  // ----------------------------------------------------------- sheets

  class StyleSheet {
    constructor() { ILLEGAL(); }
    get type() { return 'text/css'; }
    get href() { return this[S].href; }
    get ownerNode() { const o = this[S].owner; return o && !this[S].constructed && o.isConnected === false ? null : o; }
    get parentStyleSheet() { const r = this[S].ownerRule; return r ? r.parentStyleSheet : null; }
    get title() { const o = this[S].owner; return (o && o.getAttribute && o.getAttribute('title')) || null; }
    get media() { return this[S].mediaList || (this[S].mediaList = makeMediaList(this[S].media, () => { this[S].media = this[S].mediaList.mediaText; })); }
    set media(v) { this.media.mediaText = v; }
    get disabled() { return this[S].disabled; }
    set disabled(v) {
      v = !!v;
      if (v === this[S].disabled) return;
      this[S].disabled = v;
      sheetChanged(this);
    }
  }
  tag(StyleSheet, 'StyleSheet');

  class CSSStyleSheet extends StyleSheet {
    constructor(options = {}) {
      const self = Object.create(new.target ? new.target.prototype : CSSStyleSheet.prototype);
      hidden(self, S, {
        rules: [], owner: null, href: null, constructed: true, disabled: !!(options && options.disabled),
        media: options && options.media ? (typeof options.media === 'string' ? options.media : options.media.mediaText) : '',
        baseURL: options && options.baseURL ? String(options.baseURL) : null,
        adopters: new Set(), loaded: true,
      });
      return self;
    }
    get ownerRule() { return this[S].ownerRule || null; }
    get cssRules() { ensureLoaded(this); return this[S].ruleList || (this[S].ruleList = makeRuleList(() => this[S].rules)); }
    get rules() { return this.cssRules; }
    insertRule(text, index = 0) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'insertRule' on 'CSSStyleSheet': 1 argument required, but only 0 present.");
      ensureLoaded(this); return insertInto(this, this[S].rules, text, index);
    }
    deleteRule(index) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'deleteRule' on 'CSSStyleSheet': 1 argument required, but only 0 present.");
      ensureLoaded(this); deleteFrom(this, this[S].rules, index);
    }
    addRule(selector = 'undefined', style = '', index) {
      ensureLoaded(this);
      if (index === undefined) index = this[S].rules.length;
      insertInto(this, this[S].rules, `${selector} { ${style} }`, index);
      return -1;
    }
    removeRule(index = 0) { this.deleteRule(index); }
    replace(text) {
      try { this.replaceSync(text); } catch (e) { return Promise.reject(e); }
      return Promise.resolve(this);
    }
    replaceSync(text) {
      if (!this[S].constructed) throw domError("Failed to execute 'replaceSync' on 'CSSStyleSheet': Can't call replaceSync on non-constructed CSSStyleSheets.", 'NotAllowedError');
      // @import rules are ignored in constructed sheets.
      // Parsed lazily (cssRules / insertRule); the style engine gets the text.
      for (const old of this[S].rules) detachRule(old);
      this[S].rules = [];
      text = String(text);
      if (/@import/i.test(text)) {
        text = splitRules(text).filter((c) => !/^@import\b/i.test(c.prelude.trim()))
          .map((c) => (c.block === null ? `${c.prelude};` : `${c.prelude} { ${c.block} }`)).join('\n');
      }
      this[S].source = text;
      this[S].loaded = false;
      sheetChanged(this);
    }
  }
  tag(CSSStyleSheet, 'CSSStyleSheet');

  // The text of a sheet. A top-level rule's text is kept until the rule (or
  // something inside it) is touched, so a sheet that gains one rule at a time
  // does not serialize all the others again. @namespace rules change how
  // other selectors serialize, so inserting or deleting one starts over.
  const sheetText = (sheet) => {
    const st = sheet[S];
    if (!st.loaded) return st.source || '';
    const epoch = st.nsEpoch || 0;
    const outer = rawText;
    rawText = true;
    try {
      return st.rules.map((r) => {
        const rs = r[S];
        if (rs.ctext === undefined || rs.cepoch !== epoch) { count(4); rs.ctext = rs.text(); rs.cepoch = epoch; }
        return rs.ctext;
      }).join('\n');
    } finally { rawText = outer; }
  };

  // The `<link>` element of each linked sheet, out of the page's reach.
  const linkOwners = new WeakMap();
  const linkOwner = Function.call.bind(WeakMap.prototype.get);
  const setLinkOwner = Function.call.bind(WeakMap.prototype.set);
  // The same for the sheet of an @import rule: its URL and the element whose
  // sheet imports it, at whatever depth.
  const imports = new WeakMap();

  // The style sheet of an @import rule (CSSOM): loaded when first read,
  // none when its supports() condition is false.
  function importedSheet(rule) {
    const st = rule[S];
    if (st.childSheet !== undefined) return st.childSheet;
    const s = st.import.supports;
    let ok = true;
    if (s !== null) try { ok = g.CSS.supports(s) || g.CSS.supports(`(${s})`); } catch (e) { ok = false; }
    if (!ok || !st.sheet) return (st.childSheet = null);
    const parent = st.sheet[S];
    const base = parent.href || parent.baseURL || (parent.owner && parent.owner.ownerDocument || g.document).baseURI;
    let href = st.import.href;
    try { href = new g.URL(href, base).href; } catch (e) { /* kept as written */ }
    const child = Object.create(CSSStyleSheet.prototype);
    hidden(child, S, {
      rules: [], owner: null, ownerRule: rule, href, constructed: false, disabled: false,
      get media() { return rule.media.mediaText; }, set media(v) { rule.media.mediaText = v; },
      get mediaList() { return rule.media; },
      adopters: new Set(), loaded: false, imported: true,
    });
    const outer = linkOwner(imports, st.sheet);
    setLinkOwner(imports, child, { __proto__: null, href, data: false, owner: outer ? outer.owner : linkOwner(linkOwners, st.sheet) || parent.owner });
    return (st.childSheet = child);
  }

  // Parses a sheet's rules on first use. A linked or imported sheet's rules exist here
  // only if the host, asked on every access, says its document may read
  // them; it throws the SecurityError otherwise.
  function ensureLoaded(sheet) {
    const st = sheet[S];
    const link = linkOwner(linkOwners, sheet);
    const imported = linkOwner(imports, sheet);
    let text = null;
    if (link !== undefined) text = N.linkedSheetText(link, !st.loaded);
    else if (imported !== undefined && !(imported.data && st.loaded)) {
      const href = imported.href;
      text = N.importedSheetText(imported.owner, href, !st.loaded);
      // What a data: URL holds is open to every document for good: its
      // (maybe very long) address is not taken apart again.
      imported.data = text !== null && href[0] === 'd' && href[1] === 'a' && href[2] === 't' && href[3] === 'a' && href[4] === ':';
    }
    if (st.loaded) return;
    if (link === undefined && imported === undefined) text = st.source || '';
    else if (text === null) return; // No sheet now: nothing to read yet.
    st.loaded = true;
    st.rules = parseList(text, sheet, null);
    if (st.constructed) st.rules = st.rules.filter((r) => !(r instanceof CSSImportRule));
    st.source = null;
  }

  // Changes are pushed to the style engine once per microtask (CSS-in-JS
  // libraries insert many rules in a row), or right away before
  // getComputedStyle.
  const pendingSheets = new Set();
  let flushQueued = false;
  function flushSheets() {
    flushQueued = false;
    N.setSheetsPending(false);
    if (!pendingSheets.size) return;
    count(2);
    const list = Array.from(pendingSheets);
    pendingSheets.clear();
    const targets = new Set();
    for (const sheet of list) {
      const st = sheet[S];
      if (st.owner && sheetFor(st.owner) === sheet) {
        st.dirty = true;
        // A linked sheet nobody has read yet is rendered from its own source:
        // dropping the override brings it back (its text is not known here).
        const unreadLink = !st.loaded && st.owner.localName === 'link';
        const text = st.disabled ? '' : unreadLink ? null : sheetText(sheet);
        // Edits that leave the text as it was (a property set to its value,
        // a rule inserted and deleted again) need no restyle.
        if (st.sent !== text) { st.sent = text; count(3); N.setSheetText(st.owner, text); }
      }
      for (const t of st.adopters) targets.add(t);
    }
    for (const t of targets) syncAdopted(t);
  }
  function sheetChanged(sheet) {
    pendingSheets.add(sheet);
    if (!flushQueued) { flushQueued = true; N.setSheetsPending(true); queueMicrotask(flushSheets); }
  }
  N.setFactory('flushSheets',flushSheets);
  const gcs = g.getComputedStyle;
  if (gcs) hidden(g, 'getComputedStyle', function getComputedStyle(el, pseudo = undefined) { if (pendingSheets.size) flushSheets(); return gcs.call(this, el, pseudo); });
  // Geometry queries see pending CSSOM changes too.
  const geometry = [
    [g.Element, ['getBoundingClientRect', 'getClientRects'], ['clientTop', 'clientLeft', 'clientWidth', 'clientHeight', 'scrollWidth', 'scrollHeight']],
    [g.HTMLElement, [], ['offsetTop', 'offsetLeft', 'offsetWidth', 'offsetHeight', 'offsetParent']],
    [g.HTMLImageElement, [], ['width', 'height']],
  ];
  for (const [C, methods, getters] of geometry) {
    if (!C) continue;
    for (const m of methods) {
      const d = Object.getOwnPropertyDescriptor(C.prototype, m);
      if (d && typeof d.value === 'function') { const f = d.value; const w = { [m](...a) { if (pendingSheets.size) flushSheets(); return f.apply(this, a); } }[m]; Object.defineProperty(w, 'length', { value: f.length, configurable: true }); Object.defineProperty(C.prototype, m, { ...d, value: w }); }
    }
    for (const k of getters) {
      const d = Object.getOwnPropertyDescriptor(C.prototype, k);
      if (d && d.get) { const get = d.get; const w = { [k]() { if (pendingSheets.size) flushSheets(); return get.call(this); } }[k]; Object.defineProperty(w, 'name', { value: 'get ' + k, configurable: true }); Object.defineProperty(C.prototype, k, { ...d, get: w }); }
    }
  }

  // `<style>.sheet` / `<link rel=stylesheet>.sheet` (cached per element,
  // re-parsed when the element's text changes).
  const ownerSheets = new WeakMap();
  // Per element: the result of the last full check and the document's
  // stylesheet generation it was made at. The engine changes that number
  // only when a style/link/base element is added, removed, moved or changed
  // or a sheet is refused, so repeated reads cost one native call.
  const sheetMemo = new WeakMap();
  function sheetFor(el) {
    const gen = N.sheetGen(el);
    const memo = sheetMemo.get(el);
    if (memo !== undefined && memo.gen === gen) return memo.sheet;
    const sheet = sheetForSlow(el);
    if (memo !== undefined) { memo.gen = gen; memo.sheet = sheet; } else sheetMemo.set(el, { gen, sheet });
    return sheet;
  }
  function sheetForSlow(el) {
    const isLink = el.localName === 'link';
    if (isLink) {
      const rel = (el.getAttribute('rel') || '').toLowerCase().split(/\s+/);
      if (!rel.includes('stylesheet') || !el.getAttribute('href')) return null;
    }
    if (!el.isConnected || N.sheetRefused(el)) return null;
    if (!isLink && el.hasAttribute('type')) {
      const t = el.getAttribute('type');
      if (t !== '' && t.toLowerCase() !== 'text/css') return null;
    }
    // A link's sheet is another one when what it requests changes.
    const source = isLink ? `${el.href} ${el.getAttribute('crossorigin')}` : el.textContent;
    const children = isLink ? null : el.childNodes;
    let rec = ownerSheets.get(el);
    if (rec && rec.source === source && (isLink ||
        (rec.children.length === children.length && rec.children.every((node, i) => node === children[i])))) {
      return rec.sheet;
    }
    if (rec) {
      // Replacing a style's text nodes creates a new sheet even when the
      // text is identical. Pending CSSOM edits still belong to the old one.
      pendingSheets.delete(rec.sheet);
      if (rec.sheet[S].dirty) N.setSheetText(el, null);
      rec.sheet[S].owner = null;
      ownerSheets.delete(el);
    }
    // A link has no sheet before it has loaded (HTML, "link type stylesheet").
    if (isLink && !N.linkedSheetLoaded(el)) return null;
    const sheet = Object.create(CSSStyleSheet.prototype);
    hidden(sheet, S, {
      rules: [], owner: el, href: isLink ? el.href : null, constructed: false, disabled: false,
      media: el.getAttribute('media') || '', adopters: new Set(), loaded: false,
    });
    if (isLink) setLinkOwner(linkOwners, sheet, el);
    else sheet[S].source = source;
    ownerSheets.set(el, { source, sheet, children: children && Array.from(children) });
    return sheet;
  }
  for (const name of ['HTMLStyleElement', 'HTMLLinkElement']) {
    const C = g[name];
    if (C) Object.defineProperty(C.prototype, 'sheet', { get() { return sheetFor(this); }, configurable: true, enumerable: true });
  }
  // HTMLStyleElement.disabled mirrors its style sheet's disabled flag.
  if (g.HTMLStyleElement) {
    Object.defineProperty(g.HTMLStyleElement.prototype, 'disabled', {
      get() { const s = sheetFor(this); return s ? s.disabled : false; },
      set(v) { const s = sheetFor(this); if (s) s.disabled = v; },
      configurable: true, enumerable: true,
    });
  }
  // SVG <style> too.
  if (g.SVGElement) Object.defineProperty(g.SVGElement.prototype, 'sheet', { get() { return this.localName === 'style' ? sheetFor(this) : undefined; }, configurable: true });

  class StyleSheetList {
    constructor() { ILLEGAL(); }
    get length() { return this[S]().length; }
    item(i) { return this[S]()[i] ?? null; }
    [Symbol.iterator]() { return this[S]()[Symbol.iterator](); }
  }
  tag(StyleSheetList, 'StyleSheetList');
  function makeSheetList(getter) {
    const l = Object.create(StyleSheetList.prototype);
    hidden(l, S, getter);
    return new Proxy(l, {
      get(t, k) { return isDigits(k) ? getter()[+k] : Reflect.get(t, k, t); },
      has(t, k) { return isDigits(k) ? +k < getter().length : k in t; },
      getOwnPropertyDescriptor(t, k) {
        if (isDigits(k)) { const v = getter()[+k]; return v === undefined ? undefined : { value: v, writable: false, enumerable: true, configurable: true }; }
        return Reflect.getOwnPropertyDescriptor(t, k);
      },
      ownKeys(t) { return [...getter().map((_, i) => String(i)), ...Reflect.ownKeys(t)]; },
      defineProperty(t, k, d) { if (isDigits(k)) return false; return Reflect.defineProperty(t, k, d); },
    });
  }
  // The sheets of a root, rebuilt only when the document's stylesheet
  // generation changes (see sheetFor).
  const sheetLists = new WeakMap();
  const sheetsIn = (root) => {
    const gen = N.sheetGen(root);
    const rec = sheetLists.get(root);
    if (rec !== undefined && rec.gen === gen) return rec.out;
    const out = [];
    for (const el of root.querySelectorAll('style, link')) {
      const s = sheetFor(el);
      if (s) out.push(s);
    }
    if (rec !== undefined) { rec.gen = gen; rec.out = out; } else sheetLists.set(root, { gen, out, list: null });
    return out;
  };
  // One StyleSheetList per root: `document.styleSheets === document.styleSheets`.
  const sheetListFor = (root) => {
    let rec = sheetLists.get(root);
    if (rec === undefined) { sheetsIn(root); rec = sheetLists.get(root); }
    if (rec.list === null) rec.list = makeSheetList(() => sheetsIn(root));
    return rec.list;
  };
  Object.defineProperty(g.Document.prototype, 'styleSheets', { get() { return sheetListFor(this); }, configurable: true, enumerable: true });
  if (g.ShadowRoot) Object.defineProperty(g.ShadowRoot.prototype, 'styleSheets', { get() { return sheetListFor(this); }, configurable: true, enumerable: true });

  // -------------------------------------------------- adoptedStyleSheets

  const adopted = new WeakMap();
  const getAdopted = Function.call.bind(WeakMap.prototype.get);
  const deleteAdopter = Function.call.bind(Set.prototype.delete);
  const adoptedDescriptor = Object.getOwnPropertyDescriptor;
  N.setFactory('clearAdoptedStyleSheets', target => {
    const list = getAdopted(adopted, target);
    if (!list) return;
    for (let i = 0; i < list.length; i++) {
      const sheet = adoptedDescriptor(list, i)?.value;
      if (sheet) deleteAdopter(sheet[S].adopters, target);
    }
    list.length = 0;
  });
  function syncAdopted(target) {
    const list = adopted.get(target) || [];
    N.setAdoptedStyles(target, list.filter((s) => !s[S].disabled).map(sheetText), list.length !== 0);
  }
  // A sheet constructed for another document is not adoptable.
  const toTag = Object.prototype.toString;
  const otherDocumentSheet = (s) => !(s instanceof CSSStyleSheet) && toTag.call(s) === '[object CSSStyleSheet]';
  const NOT_HERE = "Sharing constructed stylesheets in multiple documents is not allowed";
  const adoptedProxies = new WeakMap();
  function adoptedArray(target) {
    let proxy = adoptedProxies.get(target);
    if (proxy) return proxy;
    let rec = adopted.get(target);
    if (!rec) { rec = []; adopted.set(target, rec); }
    // An observable array: index writes / push / splice resync the sheets.
    const check = (k, v) => {
        if (isDigits(k) && otherDocumentSheet(v)) throw domError(NOT_HERE, 'NotAllowedError');
        if (isDigits(k) && !(v instanceof CSSStyleSheet)) throw new TypeError("Failed to set an indexed property on 'ObservableArray<CSSStyleSheet>': Failed to convert value to 'CSSStyleSheet'.");
        if (isDigits(k) && !v[S].constructed) throw domError("Failed to set an indexed property on 'ObservableArray<CSSStyleSheet>': Can't adopt non-constructed stylesheets.", 'NotAllowedError');
    };
    const store = (t, k, v) => {
        const old = t[k];
        if (!Reflect.defineProperty(t, k, k === 'length' ? { value: v } : { value: v, writable: true, enumerable: true, configurable: true })) return false;
        if (old instanceof CSSStyleSheet && !t.includes(old)) old[S].adopters.delete(target);
        if (v instanceof CSSStyleSheet) v[S].adopters.add(target);
        syncAdopted(target);
        return true;
    };
    proxy = new Proxy(rec, {
      set(t, k, v) { check(k, v); return store(t, k, v); },
      defineProperty(t, k, d) {
        if (!isDigits(k)) return Reflect.defineProperty(t, k, d);
        // An observable array's indexed properties are plain data.
        if (d.get || d.set || d.configurable === false || d.enumerable === false || d.writable === false) return false;
        check(k, d.value);
        return store(t, k, d.value);
      },
      deleteProperty(t, k) { delete t[k]; syncAdopted(target); return true; },
    });
    adoptedProxies.set(target, proxy);
    return proxy;
  }
  function setAdopted(target, value) {
    if (value == null || typeof value[Symbol.iterator] !== 'function') throw new TypeError("Failed to set the 'adoptedStyleSheets' property: The provided value cannot be converted to a sequence.");
    const list = Array.from(value);
    for (const s of list) {
      if (otherDocumentSheet(s)) throw domError(NOT_HERE, 'NotAllowedError');
      if (!(s instanceof CSSStyleSheet)) throw new TypeError("Failed to set the 'adoptedStyleSheets' property: Failed to convert value to 'CSSStyleSheet'.");
      if (!s[S].constructed) throw domError("Failed to set the 'adoptedStyleSheets' property: Can't adopt non-constructed stylesheets.", 'NotAllowedError');
    }
    const old = adopted.get(target) || [];
    for (const s of old) s[S].adopters.delete(target);
    old.length = 0;
    for (const s of list) { old.push(s); s[S].adopters.add(target); }
    adopted.set(target, old);
    syncAdopted(target);
  }
  for (const C of [g.Document, g.ShadowRoot]) {
    if (!C) continue;
    Object.defineProperty(C.prototype, 'adoptedStyleSheets', {
      get() { return adoptedArray(this); },
      set(v) { setAdopted(this, v); },
      configurable: true, enumerable: true,
    });
  }

  // ---------------------------------------------------- CSSPseudoElement

  // `Element.pseudo(type)` (CSS Pseudo-Elements 4 §9): a stable object per
  // originating element and pseudo-element selector.
  const PSEUDO_TYPES = ['::before', '::after', '::marker', '::backdrop', '::placeholder', '::file-selector-button', '::scroll-marker', '::scroll-marker-group'];
  const SCROLL_BUTTON = /^::scroll-button\((\*|up|down|left|right|block-start|block-end|inline-start|inline-end|prev|next)\)$/;
  const PSEUDO_MADE = Symbol('pseudoMade');
  const pseudoCache = new WeakMap();
  const PseudoBase = typeof g.EventTarget === 'function' ? g.EventTarget : Object;
  const pseudoType = (t) => {
    const lower = String(t).toLowerCase();
    return PSEUDO_TYPES.includes(lower) || SCROLL_BUTTON.test(lower) ? lower : null;
  };
  function pseudoOf(parent, type) {
    const t = pseudoType(type);
    if (t === null) return null;
    if (parent instanceof CSSPseudoElement && !(parent.type === '::before' || parent.type === '::after') ) return null;
    if (parent instanceof CSSPseudoElement && t !== '::marker') return null;
    let map = pseudoCache.get(parent);
    if (!map) { map = new Map(); pseudoCache.set(parent, map); }
    let p = map.get(t);
    if (!p) { p = new CSSPseudoElement(PSEUDO_MADE, parent, t); map.set(t, p); }
    return p;
  }
  class CSSPseudoElement extends PseudoBase {
    constructor(token, parent, type) {
      if (token !== PSEUDO_MADE) throw new TypeError('Illegal constructor');
      super();
      hidden(this, S, { parent, type });
    }
    get type() { return this[S].type; }
    get parent() { return this[S].parent; }
    get element() { let e = this[S].parent; while (e instanceof CSSPseudoElement) e = e[S].parent; return e; }
    get selectorText() { return this[S].type; }
    pseudo(type) { return pseudoOf(this, type); }
  }
  tag(CSSPseudoElement, 'CSSPseudoElement');
  define('CSSPseudoElement', CSSPseudoElement);
  hidden(g.Element.prototype, 'pseudo', function pseudo(type) { return pseudoOf(this, type); });

  // CSSStyleDeclaration is iterable over its property names.
  if (g.CSSStyleDeclaration && !g.CSSStyleDeclaration.prototype[Symbol.iterator]) {
    hidden(g.CSSStyleDeclaration.prototype, Symbol.iterator, function* values() {
      for (let i = 0; i < this.length; i++) yield this.item(i);
    });
  }

  // ------------------------------------------------------------- exports

  define('StyleSheet', StyleSheet);
  define('CSSStyleSheet', CSSStyleSheet);
  define('StyleSheetList', StyleSheetList);
  define('MediaList', MediaList);
  define('CSSRuleList', CSSRuleList);
  define('CSSRule', CSSRule);
  define('CSSStyleRule', CSSStyleRule);
  define('CSSGroupingRule', CSSGroupingRule);
  define('CSSConditionRule', CSSConditionRule);
  define('CSSMediaRule', CSSMediaRule);
  define('CSSSupportsRule', CSSSupportsRule);
  define('CSSContainerRule', CSSContainerRule);
  define('CSSLayerBlockRule', CSSLayerBlockRule);
  define('CSSLayerStatementRule', CSSLayerStatementRule);
  define('CSSScopeRule', CSSScopeRule);
  define('CSSStartingStyleRule', CSSStartingStyleRule);
  define('CSSPageRule', CSSPageRule);
  define('CSSMarginRule', CSSMarginRule);
  define('CSSFontFaceRule', CSSFontFaceRule);
  define('CSSPositionTryRule', CSSPositionTryRule);
  define('CSSPositionTryDescriptors', CSSPositionTryDescriptors);
  define('CSSImportRule', CSSImportRule);
  define('CSSNamespaceRule', CSSNamespaceRule);
  define('CSSKeyframeRule', CSSKeyframeRule);
  define('CSSKeyframesRule', CSSKeyframesRule);
  define('CSSCounterStyleRule', CSSCounterStyleRule);
  define('CSSViewTransitionRule', CSSViewTransitionRule);
  define('CSSFontFeatureValuesRule', CSSFontFeatureValuesRule);
  define('CSSFontFeatureValuesMap', CSSFontFeatureValuesMap);
  define('CSSFontPaletteValuesRule', CSSFontPaletteValuesRule);
  define('CSSFontFaceDescriptors', CSSFontFaceDescriptors);
  define('CSSPropertyRule', CSSPropertyRule);
  define('CSSNestedDeclarations', CSSNestedDeclarations);
  define('CSSFunctionRule', CSSFunctionRule);
  define('CSSFunctionDeclarations', CSSFunctionDeclarations);
  define('CSSFunctionDescriptors', CSSFunctionDescriptors);
  // The operations of the CSS namespace are enumerable (WebIDL).
  if (g.CSS) {
    Object.defineProperty(g.CSS, Symbol.toStringTag, { value: 'CSS', configurable: true });
    for (const k of Object.getOwnPropertyNames(g.CSS)) {
      const d = Object.getOwnPropertyDescriptor(g.CSS, k);
      if (d && typeof d.value === 'function' && !d.enumerable && d.configurable) Object.defineProperty(g.CSS, k, { ...d, enumerable: true });
    }
  }
  // Shared with other JS-implemented APIs.
  hidden(g, '__rhCssom', { parseDecls, makeDecl, kebab });
})();
