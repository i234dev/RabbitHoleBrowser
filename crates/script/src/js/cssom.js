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
  function splitRules(src, declarations = false) {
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
    else if (declarations) {
      const tail = src.slice(start).trim();
      if (tail) out.push({ prelude: tail, block: null });
    }
    return out;
  }

  // Parse "a: b; c: d !important" into [[name, value, important]].
  const checkedProperties = new Set(['offset-path', 'offset-distance', 'offset-rotate', 'offset-position', 'offset-anchor', 'shape-outside', 'shape-margin', 'color', 'background-color', 'border-top-color', 'border-right-color',
    'border-bottom-color', 'border-left-color', 'outline-color', 'text-decoration-color', 'caret-color',
    'accent-color', 'column-rule-color', 'align-self', 'align-items', 'align-content', 'justify-self', 'justify-items',
    'justify-content', 'place-self', 'place-items', 'place-content', 'position-area', 'position-try', 'position-try-order', 'position-try-fallbacks', 'position-anchor', 'anchor-name', 'anchor-scope']);
  const pairedLonghands = new Map([
    ['place-items',['align-items','justify-items']], ['place-self',['align-self','justify-self']],
    ['position-try',['position-try-order','position-try-fallbacks']],
    ['place-content',['align-content','justify-content']]
  ]);
  const cssWide = new Set(['initial','inherit','unset','revert','revert-layer','revert-rule']);
  const typedValue = (value) => /anchor(?:-size)?\(|--[\w-]+\(|(?:cross-origin|integrity|referrer-policy|calc|calc-size|calc-mix|min|max|clamp|round|mod|rem|abs|sign|sin|cos|tan|asin|acos|atan2?|pow|sqrt|hypot|log|exp|progress)\(/i.test(value);
  const canonicalPropertyName = (name) => name === '-webkit-filter' ? 'filter' : name;
  function appendDeclaration(list, name, value, important) {
    name = canonicalPropertyName(name);
    const pair = pairedLonghands.has(name) && N.cssomExpandPlace(name,value);
    if (pair) list.push([pair[0],pair[1],important],[pair[2],pair[3],important]);
    else list.push([name,value,important]);
  }
  function dropDeclaration(list,name) {
    name = canonicalPropertyName(name);
    const pair = pairedLonghands.get(name);
    return list.filter(([k]) => k !== name && !pair?.includes(k));
  }
  function declarationValue(list,name) {
    name = canonicalPropertyName(name);
    function direct(k) {
      let last;
      for (let i=list.length-1; i>=0; i--) if (list[i][0]===k) {
        if (list[i][2]) return list[i];
        last ||= list[i];
      }
      return last;
    }
    const found = direct(name);
    if (found) return found;
    const pair = pairedLonghands.get(name);
    if (pair) {
      const a=direct(pair[0]), b=direct(pair[1]);
      if (a && b && a[2]===b[2]) {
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
      if (other && name === 'position-try-order' && other[0] === 'position-try-fallbacks' && other[2] === priority &&
          (value === other[1] || (!cssWide.has(value) && !cssWide.has(other[1])))) {
        name = 'position-try';
        if (value === 'normal') value = other[1];
        else if (value !== other[1]) value += ' '+other[1];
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
  function parseDecls(text, allowed, validate = false) {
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
      if (allowed && (important || !allowed.has(name) || !CSS.supports(name, value))) return;
      if (validate && !CSS.supports(name, value)) return;
      if (checkedProperties.has(name) || typedValue(value)) {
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
    return out;
  }

  const kebab = (p) => p === 'cssFloat' ? 'float' : p.startsWith('--') ? p : p.replace(/^(webkit)(?=[A-Z])/, '-$1').replace(/[A-Z]/g, (m) => '-' + m.toLowerCase());

  // ------------------------------------------------ CSSStyleDeclaration

  // Declarations of a rule: a Proxy so `style.color = ...` works like the
  // element.style object (whose prototype, CSSStyleDeclaration, it shares).
  function makeDecl(rule, text, allowed, parsed = null) {
    // Parsed on first use: most rules are only serialized back.
    const st = { raw: text || '', parsed, rule };
    Object.defineProperty(st, 'decls', { get() { if (!this.parsed) this.parsed = parseDecls(this.raw, allowed); return this.parsed; }, set(v) { this.parsed = v; } });
    const changed = () => { if (st.rule) touch(st.rule); };
    const get = (p) => declarationValue(st.decls,p)[1];
    const set = (p, v, imp) => {
      v = v === null ? '' : `${v}`.trim();
      if (allowed && (!allowed.has(p) || imp || (allowed !== functionDescriptors && v && !CSS.supports(p,v)))) return;
      if (v && (checkedProperties.has(p) || typedValue(v))) {
        v = N.cssomSpecifiedValue(p, v);
        if (v === null) return;
      }
      st.decls = dropDeclaration(st.decls,p);
      if (v !== '') appendDeclaration(st.decls,p,v,!!imp);
      changed();
    };
    const cssText = () => {
      if (allowed || st.parsed) return declarationText(st.decls, allowed === functionDescriptors);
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
      item: (i) => (st.decls[i] ? st.decls[i][0] : ''),
      toString: () => '[object CSSStyleDeclaration]',
    };
    const prototype = allowed === functionDescriptors ? CSSFunctionDescriptors.prototype
      : allowed ? CSSPositionTryDescriptors.prototype : g.CSSStyleDeclaration?.prototype || Object.prototype;
    const target = Object.create(prototype);
    for (const k in methods) hidden(target, k, methods[k]);
    hidden(target, S, st);
    const proxy = new Proxy(target, {
      get(t, k) {
        if (typeof k === 'symbol') return t[k];
        if (k in methods) return methods[k];
        if (k === 'cssText') return cssText();
        if (k === 'length') return st.decls.length;
        if (k === 'parentRule') return st.rule || null;
        if (k === 'cssFloat' && !allowed) return get('float');
        if (isDigits(k)) return methods.item(+k);
        if (k in Object.prototype || k === 'constructor') return t[k];
        if (allowed && !allowed.has(kebab(k))) return t[k];
        return get(kebab(k));
      },
      set(t, k, v) {
        if (typeof k === 'symbol') { t[k] = v; return true; }
        if (k === 'cssText') { st.decls = parseDecls(String(v), allowed); changed(); return true; }
        if (allowed && !allowed.has(kebab(k))) { t[k] = v; return true; }
        set(kebab(k), v, false);
        return true;
      },
      has(t, k) { return typeof k === 'string' && !allowed ? true : k in t; },
      ownKeys() { return st.decls.map((_, i) => String(i)); },
      getOwnPropertyDescriptor(t, k) {
        if (isDigits(k) && +k < st.decls.length) return { value: st.decls[+k][0], enumerable: true, configurable: true, writable: false };
        return Object.getOwnPropertyDescriptor(t, k);
      },
    });
    return proxy;
  }

  // ------------------------------------------------------------ MediaList

  class MediaList {
    constructor() { ILLEGAL(); }
    get mediaText() { return this[S].list.join(', '); }
    set mediaText(v) { this[S].list = String(v).split(',').map((s) => s.trim()).filter(Boolean); this[S].changed(); }
    get length() { return this[S].list.length; }
    item(i) { return this[S].list[i] ?? null; }
    appendMedium(m) { m = String(m).trim(); if (!this[S].list.includes(m)) { this[S].list.push(m); this[S].changed(); } }
    deleteMedium(m) {
      const i = this[S].list.indexOf(String(m).trim());
      if (i < 0) throw domError("Failed to execute 'deleteMedium' on 'MediaList': Failed to delete '" + m + "'.", 'NotFoundError');
      this[S].list.splice(i, 1); this[S].changed();
    }
    toString() { return this.mediaText; }
    [Symbol.iterator]() { return this[S].list[Symbol.iterator](); }
  }
  tag(MediaList, 'MediaList');
  function makeMediaList(text, changed) {
    const m = Object.create(MediaList.prototype);
    hidden(m, S, { list: String(text || '').split(',').map((s) => s.trim()).filter(Boolean), changed: changed || (() => {}) });
    return new Proxy(m, { get(t, k) { return isDigits(k) ? t.item(+k) : Reflect.get(t, k, t); } });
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

  const TYPES = { STYLE_RULE: 1, CHARSET_RULE: 2, IMPORT_RULE: 3, MEDIA_RULE: 4, FONT_FACE_RULE: 5, PAGE_RULE: 6, KEYFRAMES_RULE: 7, KEYFRAME_RULE: 8, MARGIN_RULE: 9, NAMESPACE_RULE: 10, COUNTER_STYLE_RULE: 11, SUPPORTS_RULE: 12, FONT_FEATURE_VALUES_RULE: 14 };
  class CSSRule {
    constructor() { ILLEGAL(); }
    get type() { return this[S].type; }
    get cssText() { return this[S].text(); }
    set cssText(_) {}
    get parentRule() { return this[S].parentRule || null; }
    get parentStyleSheet() { return this[S].sheet || null; }
  }
  for (const [k, v] of Object.entries(TYPES)) {
    Object.defineProperty(CSSRule, k, { value: v, enumerable: true });
    Object.defineProperty(CSSRule.prototype, k, { value: v, enumerable: true });
  }
  tag(CSSRule, 'CSSRule');

  function touch(rule) {
    let r = rule;
    while (r && r[S].parentRule) r = r[S].parentRule;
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
      if (!nested && !/[\s*|]/.test(selector) && !/:nth-/i.test(selector)) return selector;
      return N.cssomSerializeSelector(selector, selector.includes('|') || selector.includes('*') ? selectorNamespaces(this) : '', nested);
    }
    set selectorText(v) {
      const selector = `${v}`.trim();
      const namespaces = selector.includes('|') ? selectorNamespaces(this) : '';
      if (!N.cssomValidSelector(selector, !!styleAncestor(this[S].parentRule, true), namespaces)) return;
      this[S].selector = selector;
      touch(this);
    }
    get style() { return this[S].style; }
    set style(v) { this[S].style.cssText = v; }
    get styleMap() { return null; }
    get cssRules() { return makeRuleList(() => this[S].children); }
    insertRule(text, index = 0) { return insertInto(this, this[S].children, text, index); }
    deleteRule(index) { deleteFrom(this, this[S].children, index); }
  }
  tag(CSSStyleRule, 'CSSStyleRule');

  class CSSGroupingRule extends CSSRule {
    get cssRules() { return makeRuleList(() => this[S].children); }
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
    get matches() { try { return g.matchMedia(this[S].condition).matches; } catch (e) { return false; } }
  }
  tag(CSSMediaRule, 'CSSMediaRule');
  class CSSSupportsRule extends CSSConditionRule {
    get matches() { try { return g.CSS.supports(this[S].condition); } catch (e) { return false; } }
  }
  tag(CSSSupportsRule, 'CSSSupportsRule');
  class CSSContainerRule extends CSSConditionRule {
    get containerName() { const m = /^([a-zA-Z_-][\w-]*)\s+(?=\()/.exec(this[S].condition); return m ? m[1] : ''; }
    get containerQuery() { return this[S].condition.replace(/^([a-zA-Z_-][\w-]*)\s+(?=\()/, ''); }
  }
  tag(CSSContainerRule, 'CSSContainerRule');
  class CSSLayerBlockRule extends CSSGroupingRule { get name() { return this[S].condition; } }
  tag(CSSLayerBlockRule, 'CSSLayerBlockRule');
  class CSSLayerStatementRule extends CSSRule { get nameList() { return Object.freeze(this[S].condition.split(',').map((s) => s.trim()).filter(Boolean)); } }
  tag(CSSLayerStatementRule, 'CSSLayerStatementRule');
  class CSSScopeRule extends CSSGroupingRule {
    get start() { const m = /^\(([^)]*)\)/.exec(this[S].condition); return m ? m[1].trim() : null; }
    get end() { const m = /to\s*\(([^)]*)\)/.exec(this[S].condition); return m ? m[1].trim() : null; }
  }
  tag(CSSScopeRule, 'CSSScopeRule');
  class CSSStartingStyleRule extends CSSGroupingRule {}
  tag(CSSStartingStyleRule, 'CSSStartingStyleRule');
  class CSSPageRule extends CSSGroupingRule {
    get selectorText() { return this[S].selector; }
    set selectorText(v) { this[S].selector = String(v).trim(); touch(this); }
    get style() { return this[S].style; }
  }
  tag(CSSPageRule, 'CSSPageRule');
  class CSSMarginRule extends CSSRule {
    get name() { return this[S].condition; }
    get style() { return this[S].style; }
  }
  tag(CSSMarginRule, 'CSSMarginRule');
  class CSSPositionTryDescriptors extends CSSStyleDeclaration {}
  tag(CSSPositionTryDescriptors, 'CSSPositionTryDescriptors');
  const tryDescriptors = new Set(N.cssomTryDescriptors());
  for (const name of tryDescriptors) {
    const idl = name.replace(/-([a-z])/g, (_, c) => c.toUpperCase());
    for (const key of new Set([name, idl])) {
      Object.defineProperty(CSSPositionTryDescriptors.prototype, key, {
        enumerable: true, configurable: true,
        get() { return this.getPropertyValue(name); },
        set(value) { this.setProperty(name, value); }
      });
    }
  }
  class CSSPositionTryRule extends CSSRule {
    get name() { return this[S].condition; }
    get style() { return this[S].style; }
    set style(value) { this[S].style.cssText = value; }
  }
  tag(CSSPositionTryRule, 'CSSPositionTryRule');
  class CSSFontFaceRule extends CSSRule { get style() { return this[S].style; } }
  tag(CSSFontFaceRule, 'CSSFontFaceRule');
  class CSSImportRule extends CSSRule {
    get href() { const m = /^(?:url\(\s*)?["']?([^"')\s]+)["']?\s*\)?/.exec(this[S].condition); return m ? m[1] : ''; }
    get media() { return makeMediaList(this[S].condition.replace(/^(?:url\([^)]*\)|"[^"]*"|'[^']*')\s*/, '').replace(/(layer|supports)\([^)]*\)\s*/g, '')); }
    get styleSheet() { return null; }
    get layerName() { const m = /layer(?:\(([^)]*)\))?/.exec(this[S].condition); return m ? (m[1] || '').trim() : null; }
    get supportsText() { const m = /supports\(([^)]*)\)/.exec(this[S].condition); return m ? m[1].trim() : null; }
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
  }
  tag(CSSKeyframeRule, 'CSSKeyframeRule');
  class CSSKeyframesRule extends CSSRule {
    get name() { return this[S].condition; }
    set name(v) { this[S].condition = String(v).trim(); touch(this); }
    get cssRules() { return makeRuleList(() => this[S].children); }
    get length() { return this[S].children.length; }
    appendRule(text) {
      if (this[S]?.type !== TYPES.KEYFRAMES_RULE) throw new TypeError('Illegal invocation');
      const chunks = splitRules(`${text}`);
      if (chunks.length !== 1) return;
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

  class CSSCounterStyleRule extends CSSRule {
    get name() { return this[S].condition; }
  }
  tag(CSSCounterStyleRule, 'CSSCounterStyleRule');
  class CSSFontFeatureValuesRule extends CSSRule { get fontFamily() { return this[S].condition; } }
  tag(CSSFontFeatureValuesRule, 'CSSFontFeatureValuesRule');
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

  function serializeChildren(r) { return r[S].children.map((c) => c.cssText).filter(Boolean).map((text) => '  ' + text).join('\n'); }

  function serializeGroup(name, rule) {
    const children = serializeChildren(rule);
    return `${name} {\n${children ? children + '\n' : ''}}`;
  }

  const nestedGroups = new Set(['media', 'supports', 'container', 'layer', 'scope', 'starting-style', 'document', '-moz-document']);
  const functionGroups = new Set(['media', 'supports', 'container']);
  const nonNestedRules = new Set(['charset', 'import', 'namespace', 'font-face', 'keyframes', '-webkit-keyframes', '-moz-keyframes', 'page', 'position-try', 'property', 'counter-style', 'font-feature-values', 'function']);
  const inFunctionBody = (rule) => !!rule && (rule instanceof CSSFunctionRule || rule[S].inFunction);

  // Build a rule object from a split chunk.
  function parseChunk(chunk, sheet, parent, inKeyframes) {
    const { prelude, block } = chunk;
    const inFunction = inFunctionBody(parent);
    const context = { sheet, parentRule: parent || null, inFunction };
    let r;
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
        const rr = newRule(C, type, { ...context, condition: rest });
        rr[S].children = insideStyle || inFunction || inScopedBlock(rr) ? parseNestedBody(block, rr, false).children : parseList(block || '', sheet, rr);
        rr[S].text = () => serializeGroup(`@${kw}${rr[S].condition ? ' ' + rr[S].condition : ''}`, rr);
        return rr;
      };
      switch (block === null ? name + ';' : name) {
        case 'media': r = group(CSSMediaRule, TYPES.MEDIA_RULE, 'media'); break;
        case 'supports': r = group(CSSSupportsRule, TYPES.SUPPORTS_RULE, 'supports'); break;
        case 'container': r = group(CSSContainerRule, 0, 'container'); break;
        case 'layer': r = group(CSSLayerBlockRule, 0, 'layer'); break;
        case 'scope': r = group(CSSScopeRule, 0, 'scope'); break;
        case 'starting-style': r = group(CSSStartingStyleRule, 0, 'starting-style'); break;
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
          r = newRule(CSSKeyframesRule, TYPES.KEYFRAMES_RULE, { condition: unq(rest) });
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
          r[S].style = makeDecl(r, block);
          r[S].text = () => `@font-face { ${r[S].style.cssText} }`;
          break;
        case 'page': {
          r = newRule(CSSPageRule, TYPES.PAGE_RULE, { selector: rest });
          r[S].style = makeDecl(r, block);
          r[S].text = () => `@page ${r[S].selector ? r[S].selector + ' ' : ''}{ ${r[S].style.cssText} }`;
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
        case 'counter-style':
          r = newRule(CSSCounterStyleRule, TYPES.COUNTER_STYLE_RULE, { condition: rest });
          r[S].style = makeDecl(r, block);
          r[S].text = () => `@counter-style ${r[S].condition} { ${r[S].style.cssText} }`;
          break;
        case 'font-feature-values':
          r = newRule(CSSFontFeatureValuesRule, TYPES.FONT_FEATURE_VALUES_RULE, { condition: rest });
          r[S].raw = block;
          r[S].text = () => `@font-feature-values ${r[S].condition} {${r[S].raw}}`;
          break;
        case 'import;':
          r = newRule(CSSImportRule, TYPES.IMPORT_RULE, { condition: rest });
          r[S].text = () => `@import ${r[S].condition};`;
          break;
        case 'namespace;':
          {
            const namespace = N.cssomNamespace(rest);
            if (!namespace) return null;
            r = newRule(CSSNamespaceRule, TYPES.NAMESPACE_RULE, { condition: rest, namespace });
          }
          r[S].text = () => `@namespace ${r[S].condition};`;
          break;
        case 'layer;':
          r = newRule(CSSLayerStatementRule, 0, { condition: rest });
          r[S].text = () => `@layer ${r[S].condition};`;
          break;
        case 'charset;':
          return null;
        default:
          if (/^(top|bottom|left|right)-/.test(name) && parent && parent instanceof CSSPageRule) {
            r = newRule(CSSMarginRule, TYPES.MARGIN_RULE, { condition: name });
            r[S].style = makeDecl(r, block);
            r[S].text = () => `@${name} { ${r[S].style.cssText} }`;
          } else {
            // Unknown at-rules are dropped, as by a real CSS parser.
            return null;
          }
      }
    } else {
      if (!prelude || block === null || inFunction) return null;
      r = newRule(CSSStyleRule, TYPES.STYLE_RULE, { ...context, selector: prelude });
      const insideStyle = !!styleAncestor(parent);
      if (insideStyle && !N.cssomValidSelector(prelude, !!styleAncestor(parent, true), prelude.includes('|') ? selectorNamespaces(r) : '')) return null;
      const nested = block.includes('{') ? parseNestedBody(block, r, true) : null;
      const declarations = nested ? nested.leading : block;
      r[S].style = makeDecl(r, declarations, undefined, (insideStyle || nested) ? parseDecls(declarations) : null);
      if (nested) r[S].children = nested.children;
      r[S].text = () => {
        const decls = r[S].style.cssText;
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
    for (const chunk of splitRules(String(text))) {
      const rule = parseChunk(chunk, sheet, parent, false);
      if (rule) rules.push(rule);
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
      rule = parseChunk(chunks[0], sheet, parent, false);
      // (A top-level style rule's selector is checked here, not for every
      // rule of a parsed sheet.)
      if (rule instanceof CSSStyleRule && !insideStyle && !N.cssomValidSelector(rule[S].selector, false, rule[S].selector.includes('|') ? selectorNamespaces(rule) : '', true)) rule = null;
    }
    if (!rule) throw domError(`Failed to execute 'insertRule': Failed to parse the rule '${text}'.`, 'SyntaxError');
    if (owner instanceof CSSStyleSheet && rule instanceof CSSImportRule && owner[S].constructed) throw domError("Can't insert @import rules into a constructed stylesheet.", 'SyntaxError');
    list.splice(index, 0, rule);
    if (owner instanceof CSSStyleSheet) sheetChanged(owner); else touch(owner);
    return index;
  }

  function deleteFrom(owner, list, index) {
    index = Number(index) >>> 0;
    if (index >= list.length) throw domError(`Failed to execute 'deleteRule': The index provided (${index}) is larger than the maximum index (${list.length - 1}).`, 'IndexSizeError');
    list.splice(index, 1);
    if (owner instanceof CSSStyleSheet) sheetChanged(owner); else touch(owner);
  }

  // ----------------------------------------------------------- sheets

  class StyleSheet {
    constructor() { ILLEGAL(); }
    get type() { return 'text/css'; }
    get href() { return this[S].href; }
    get ownerNode() { return this[S].owner; }
    get parentStyleSheet() { return null; }
    get title() { const o = this[S].owner; return o && o.getAttribute ? o.getAttribute('title') : null; }
    get media() { return this[S].mediaList || (this[S].mediaList = makeMediaList(this[S].media, () => { this[S].media = this[S].mediaList.mediaText; })); }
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
    get ownerRule() { return null; }
    get cssRules() { ensureLoaded(this); return makeRuleList(() => this[S].rules); }
    get rules() { return this.cssRules; }
    insertRule(text, index = 0) { ensureLoaded(this); return insertInto(this, this[S].rules, text, index); }
    deleteRule(index) { ensureLoaded(this); deleteFrom(this, this[S].rules, index); }
    addRule(selector = 'undefined', style = 'undefined', index) {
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
      this[S].rules = [];
      this[S].source = String(text);
      this[S].loaded = false;
      sheetChanged(this);
    }
  }
  tag(CSSStyleSheet, 'CSSStyleSheet');

  const sheetText = (sheet) => (sheet[S].loaded ? sheet[S].rules.map((r) => r.cssText).join('\n') : sheet[S].source || '');

  function ensureLoaded(sheet) {
    const st = sheet[S];
    if (st.loaded) return;
    st.loaded = true;
    let text = st.source || '';
    if (st.owner && st.owner.localName === 'link') {
      text = st.href ? (N.fetchText(st.href) || '') : '';
    }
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
    const list = Array.from(pendingSheets);
    pendingSheets.clear();
    const targets = new Set();
    for (const sheet of list) {
      const st = sheet[S];
      if (st.owner && sheetFor(st.owner) === sheet) {
        st.dirty = true;
        N.setSheetText(st.owner, st.disabled ? '' : sheetText(sheet));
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
  if (gcs) hidden(g, 'getComputedStyle', function getComputedStyle(el, pseudo) { if (pendingSheets.size) flushSheets(); return gcs.call(this, el, pseudo); });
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
  function sheetFor(el) {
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
    const source = isLink ? el.href : el.textContent;
    const children = isLink ? null : el.childNodes;
    let rec = ownerSheets.get(el);
    if (rec && rec.source === source && (isLink ||
        (rec.children.length === children.length && rec.children.every((node, i) => node === children[i])))) {
      return rec.sheet;
    }
    const sheet = Object.create(CSSStyleSheet.prototype);
    hidden(sheet, S, {
      rules: [], owner: el, href: isLink ? el.href : null, constructed: false, disabled: false,
      media: el.getAttribute('media') || '', adopters: new Set(), loaded: false,
    });
    if (!isLink) sheet[S].source = source;
    if (rec) {
      // Replacing a style's text nodes creates a new sheet even when the
      // text is identical. Pending CSSOM edits still belong to the old one.
      pendingSheets.delete(rec.sheet);
      if (rec.sheet[S].dirty) N.setSheetText(el, null);
      rec.sheet[S].owner = null;
    }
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
  const sheetsIn = (root) => {
    const out = [];
    for (const el of root.querySelectorAll('style, link')) {
      const s = sheetFor(el);
      if (s) out.push(s);
    }
    return out;
  };
  Object.defineProperty(g.Document.prototype, 'styleSheets', { get() { const d = this; return makeSheetList(() => sheetsIn(d)); }, configurable: true, enumerable: true });
  if (g.ShadowRoot) Object.defineProperty(g.ShadowRoot.prototype, 'styleSheets', { get() { const r = this; return makeSheetList(() => sheetsIn(r)); }, configurable: true, enumerable: true });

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
  function adoptedArray(target) {
    let rec = adopted.get(target);
    if (!rec) { rec = []; adopted.set(target, rec); }
    // An observable array: index writes / push / splice resync the sheets.
    return new Proxy(rec, {
      set(t, k, v) {
        if (isDigits(k) && !(v instanceof CSSStyleSheet)) throw new TypeError("Failed to set an indexed property on 'ObservableArray<CSSStyleSheet>': Failed to convert value to 'CSSStyleSheet'.");
        const old = t[k];
        t[k] = v;
        if (old instanceof CSSStyleSheet && !t.includes(old)) old[S].adopters.delete(target);
        if (v instanceof CSSStyleSheet) v[S].adopters.add(target);
        syncAdopted(target);
        return true;
      },
      deleteProperty(t, k) { delete t[k]; syncAdopted(target); return true; },
    });
  }
  function setAdopted(target, value) {
    if (value == null || typeof value[Symbol.iterator] !== 'function') throw new TypeError("Failed to set the 'adoptedStyleSheets' property: The provided value cannot be converted to a sequence.");
    const list = Array.from(value);
    for (const s of list) {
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
  define('CSSFontFeatureValuesRule', CSSFontFeatureValuesRule);
  define('CSSPropertyRule', CSSPropertyRule);
  define('CSSNestedDeclarations', CSSNestedDeclarations);
  define('CSSFunctionRule', CSSFunctionRule);
  define('CSSFunctionDeclarations', CSSFunctionDeclarations);
  define('CSSFunctionDescriptors', CSSFunctionDescriptors);
  // Shared with other JS-implemented APIs.
  hidden(g, '__rhCssom', { parseDecls, makeDecl, kebab });
})();
