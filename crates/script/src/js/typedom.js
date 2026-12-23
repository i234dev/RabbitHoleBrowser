// CSS Typed OM (https://drafts.css-houdini.org/css-typed-om-1/): style
// values as objects (CSSUnitValue, the CSSMath* trees, keywords, unparsed
// values with var() references, transforms), the CSS.<unit>() factories
// and the StylePropertyMap views of inline (`attributeStyleMap`), rule
// (`styleMap`) and computed (`computedStyleMap()`) styles.
//
// Values are reified from, and written back as, CSS text: the style
// engine and CSSOM remain the source of truth.
//
// Loaded on first use (lazy.js): the interfaces become globals then, while
// the Element / CSSStyleRule members and the CSS.<unit>() factories are
// installed eagerly and call into __hooks.
(function (bindings, exports) {
  'use strict';
  const { g, N, defineProperty, Symbol, Map, Set, WeakMap } = bindings;
  const define = (name, value) => defineProperty(exports, name, { value, writable: true, configurable: true });
  const tag = (C, name) => defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const syntaxError = (msg) => new DOMException(msg, 'SyntaxError');
  const S = Symbol('typedom');
  const INTERNAL = Symbol('internal');

  // ------------------------------------------------------------ units

  const BASE = ['length', 'angle', 'time', 'frequency', 'resolution', 'flex', 'percent'];
  const UNITS = Object.create(null);
  const addUnits = (type, list) => { for (const u of list) UNITS[u] = type; };
  addUnits('length', ['em', 'rem', 'ex', 'rex', 'cap', 'rcap', 'ch', 'rch', 'ic', 'ric', 'lh', 'rlh',
    'vw', 'svw', 'lvw', 'dvw', 'vh', 'svh', 'lvh', 'dvh', 'vi', 'svi', 'lvi', 'dvi', 'vb', 'svb', 'lvb', 'dvb',
    'vmin', 'svmin', 'lvmin', 'dvmin', 'vmax', 'svmax', 'lvmax', 'dvmax', 'cqw', 'cqh', 'cqi', 'cqb', 'cqmin', 'cqmax',
    'cm', 'mm', 'q', 'in', 'pt', 'pc', 'px']);
  addUnits('angle', ['deg', 'grad', 'rad', 'turn']);
  addUnits('time', ['s', 'ms']);
  addUnits('frequency', ['hz', 'khz']);
  addUnits('resolution', ['dpi', 'dpcm', 'dppx', 'x']);
  addUnits('flex', ['fr']);
  UNITS.percent = 'percent';
  UNITS.number = null;
  // Conversion factors to each type's canonical unit.
  const CANONICAL = {
    px: ['px', 1], cm: ['px', 96 / 2.54], mm: ['px', 96 / 25.4], q: ['px', 96 / 101.6], in: ['px', 96], pt: ['px', 4 / 3], pc: ['px', 16],
    deg: ['deg', 1], grad: ['deg', 0.9], rad: ['deg', 180 / Math.PI], turn: ['deg', 360],
    s: ['s', 1], ms: ['s', 0.001], hz: ['hz', 1], khz: ['hz', 1000],
    dppx: ['dppx', 1], x: ['dppx', 1], dpi: ['dppx', 1 / 96], dpcm: ['dppx', 2.54 / 96],
  };
  const unitName = (u) => {
    const l = String(u).toLowerCase();
    if (l === '%') return 'percent';
    return l in UNITS ? l : null;
  };
  const unitText = (u) => u === 'percent' ? '%' : u === 'number' ? '' : u;

  // A numeric type: exponents of the base types and a percent hint.
  const emptyType = () => ({ length: 0, angle: 0, time: 0, frequency: 0, resolution: 0, flex: 0, percent: 0, hint: null });
  function typeOfUnit(u) {
    const t = emptyType();
    if (UNITS[u]) t[UNITS[u]] = 1;
    return t;
  }
  const sameExponents = (a, b) => BASE.every((k) => a[k] === b[k]);
  function applyHint(t, hint) {
    const r = { ...t };
    if (hint && r.percent) { r[hint] += r.percent; r.percent = 0; }
    r.hint = hint;
    return r;
  }
  function addTypes(a, b) {
    if (a.hint && b.hint && a.hint !== b.hint) return null;
    if (a.hint && !b.hint) b = applyHint(b, a.hint);
    if (b.hint && !a.hint) a = applyHint(a, b.hint);
    if (sameExponents(a, b)) return { ...a };
    if (a.percent || b.percent) {
      for (const hint of BASE) {
        if (hint === 'percent') continue;
        const x = applyHint(a, hint), y = applyHint(b, hint);
        if (sameExponents(x, y)) return x;
      }
    }
    return null;
  }
  function multiplyTypes(a, b) {
    if (a.hint && b.hint && a.hint !== b.hint) return null;
    if (a.hint && !b.hint) b = applyHint(b, a.hint);
    if (b.hint && !a.hint) a = applyHint(a, b.hint);
    const r = emptyType();
    for (const k of BASE) r[k] = a[k] + b[k];
    r.hint = a.hint || b.hint;
    return r;
  }
  const invertType = (t) => { const r = { ...t }; for (const k of BASE) r[k] = -t[k]; return r; };
  // The dictionary `type()` returns: non-zero exponents and the hint.
  function typeDict(t) {
    const d = {};
    for (const k of BASE) if (t[k]) d[k] = t[k];
    if (t.hint) d.percentHint = t.hint;
    return d;
  }

  const fmt = (n) => {
    if (Number.isNaN(n)) return 'NaN';
    if (n === Infinity) return 'infinity';
    if (n === -Infinity) return '-infinity';
    const r = Math.round(n * 1e6) / 1e6;
    return String(Object.is(r, -0) ? 0 : r);
  };

  // ------------------------------------------------------------ CSSStyleValue

  // (Operations check their receiver, and their argument count.)
  const brand = (o, C) => {
    if (o === null || typeof o !== 'object' || !(o instanceof C) || !o[S]) throw new TypeError('Illegal invocation');
  };
  const needs = (args, n, name) => {
    if (args.length < n) throw new TypeError(`${name} requires ${n} argument(s)`);
  };

  class CSSStyleValue {
    constructor(token = undefined) {
      if (token !== INTERNAL) ILLEGAL();
    }
    toString() {
      brand(this, CSSStyleValue);
      return this[S].text ?? '';
    }
    static parse(property, cssText) { needs(arguments, 2, 'parse'); return parseValue(property, cssText, false)[0]; }
    static parseAll(property, cssText) { needs(arguments, 2, 'parseAll'); return parseValue(property, cssText, true); }
  }
  tag(CSSStyleValue, 'CSSStyleValue');
  // An opaque value of `property` (not representable by a subclass).
  function opaque(text, property) {
    const v = new CSSStyleValue(INTERNAL);
    v[S] = { text, property };
    return v;
  }

  // ------------------------------------------------------------ numeric

  const rectify = (v) => {
    if (typeof v === 'number') return new CSSUnitValue(v, 'number');
    if (v instanceof CSSNumericValue) return v;
    if (typeof v === 'string') {
      const parsed = CSSNumericValue.parse(v);
      return parsed;
    }
    throw new TypeError('Not a CSSNumberish');
  };

  class CSSNumericValue extends CSSStyleValue {
    constructor(token = undefined) {
      if (token !== INTERNAL) ILLEGAL();
      super(INTERNAL);
    }
    type() { return typeDict(this[S].type); }
    add(...values) { return combineSum(this, values, false); }
    sub(...values) { return combineSum(this, values, true); }
    mul(...values) { return combineProduct(this, values, false); }
    div(...values) { return combineProduct(this, values, true); }
    min(...values) { return minmax(this, values, false); }
    max(...values) { return minmax(this, values, true); }
    equals(...values) { return values.map(rectify).every((v) => equalValues(this, v)); }
    to(unit) {
      brand(this, CSSNumericValue);
      needs(arguments, 1, 'to');
      const u = unitName(unit);
      if (!u) throw syntaxError(`Invalid unit '${unit}'`);
      const sum = sumValue(this);
      if (!sum || sum.length !== 1) throw new TypeError('Cannot convert the value to a single unit');
      const converted = convertUnit(sum[0].value, sum[0].unit, u);
      if (converted === null) throw new TypeError(`Cannot convert to '${unit}'`);
      return new CSSUnitValue(converted, u);
    }
    toSum(...units) {
      brand(this, CSSNumericValue);
      const wanted = units.map((u) => {
        const n = unitName(u);
        if (!n) throw syntaxError(`Invalid unit '${u}'`);
        return n;
      });
      const sum = sumValue(this);
      if (!sum) throw new TypeError('Cannot express the value as a sum of units');
      if (!wanted.length) {
        const items = sum.map((e) => new CSSUnitValue(e.value, e.unit)).sort((a, b) => (a.unit < b.unit ? -1 : a.unit > b.unit ? 1 : 0));
        return new CSSMathSum(...items);
      }
      const out = wanted.map((u) => ({ unit: u, value: 0 }));
      for (const e of sum) {
        const target = out.find((o) => convertUnit(e.value, e.unit, o.unit) !== null);
        if (!target) throw new TypeError('A unit of the value is not in the list');
        target.value += convertUnit(e.value, e.unit, target.unit);
      }
      return new CSSMathSum(...out.map((o) => new CSSUnitValue(o.value, o.unit)));
    }
    static parse(cssText) {
      needs(arguments, 1, 'parse');
      const tokens = tokenize(String(cssText)).filter((t) => t.type !== 'ws');
      const node = parseNumeric(tokens);
      if (!node) throw syntaxError(`'${cssText}' is not a numeric value`);
      return node;
    }
  }
  tag(CSSNumericValue, 'CSSNumericValue');

  function convertUnit(value, from, to) {
    if (from === to) return value;
    const a = CANONICAL[from], b = CANONICAL[to];
    if (!a || !b || a[0] !== b[0]) return null;
    return value * a[1] / b[1];
  }

  // Conversion works on sums of terms. Track powers of canonical *units*,
  // not base types: em and px need context to convert, even though both
  // are lengths. Products and inverses may cancel units several levels up.
  function term(value, powers) {
    const key = Object.keys(powers).sort().map((u) => u + ':' + powers[u]).join(',');
    return { value, powers, key };
  }
  function multiply(a, b, invert) {
    const powers = { ...a.powers };
    for (const [unit, exponent] of Object.entries(b.powers)) {
      const n = (powers[unit] || 0) + (invert ? -exponent : exponent);
      if (n) powers[unit] = n;
      else delete powers[unit];
    }
    return term(invert ? a.value / b.value : a.value * b.value, powers);
  }
  // Keep even zero coefficients. Neither union nor multiplication by
  // a non-empty sum can decrease the number of distinct powers. Beyond
  // the available units no result can be expressed by to() or toSum().
  const maxTerms = Object.keys(UNITS).length;
  function collect(out, item) {
    const old = out.get(item.key);
    if (old) old.value += item.value;
    else out.set(item.key, { ...item });
    return out.size <= maxTerms;
  }
  function sumValue(root) {
    // Subtrees can be shared. Only memoize during this conversion: a
    // CSSUnitValue in the tree can change before the next call.
    const memo = new WeakMap();
    function visit(v) {
      if (v instanceof CSSUnitValue) {
        const c = CANONICAL[v.unit];
        const unit = c ? c[0] : v.unit;
        return [term(c ? v.value * c[1] : v.value, unit === 'number' ? {} : { [unit]: 1 })];
      }
      if (memo.has(v)) return memo.get(v);
      memo.set(v, null);
      const result = reduce(v);
      memo.set(v, result);
      return result;
    }
    function compare(a, b, select) {
      if (!a || !b || a.length !== 1 || b.length !== 1 || a[0].key !== b[0].key) return null;
      return [{ ...a[0], value: select(a[0].value, b[0].value) }];
    }
    function reduce(v) {
      if (v instanceof CSSMathSum) {
        const out = new Map();
        for (const item of v.values) {
          const s = visit(item);
          if (!s) return null;
          for (const e of s) if (!collect(out, e)) return null;
        }
        return [...out.values()];
      }
      if (v instanceof CSSMathNegate) {
        const s = visit(v.value);
        return s && s.map((e) => ({ ...e, value: -e.value }));
      }
      if (v instanceof CSSMathProduct) {
        let acc = [term(1, {})];
        for (const item of v.values) {
          const s = visit(item);
          if (!s) return null;
          const out = new Map();
          for (const a of acc) {
            for (const b of s) if (!collect(out, multiply(a, b, false))) return null;
          }
          acc = [...out.values()];
        }
        return acc;
      }
      if (v instanceof CSSMathInvert) {
        const s = visit(v.value);
        return s && s.length === 1 ? [multiply(term(1, {}), s[0], true)] : null;
      }
      if (v instanceof CSSMathClamp) {
        const capped = compare(visit(v.value), visit(v.upper), Math.min);
        return compare(visit(v.lower), capped, Math.max);
      }
      if (v instanceof CSSMathMin || v instanceof CSSMathMax) {
        const select = v instanceof CSSMathMin ? Math.min : Math.max;
        let result;
        for (const item of v.values) {
          const s = visit(item);
          result = result ? compare(result, s, select) : s;
          if (!result || result.length !== 1) return null;
        }
        return result;
      }
      return null;
    }
    const sums = visit(root);
    if (!sums) return null;
    const out = [];
    for (const e of sums) {
      const units = Object.keys(e.powers);
      if (units.length > 1 || (units.length === 1 && e.powers[units[0]] !== 1)) return null;
      out.push({ value: e.value, unit: units[0] || 'number' });
    }
    return out;
  }

  function negate(v) {
    if (v instanceof CSSUnitValue) return new CSSUnitValue(-v.value, v.unit);
    if (v instanceof CSSMathNegate) return v.value;
    return new CSSMathNegate(v);
  }
  function invert(v) {
    if (v instanceof CSSUnitValue && v.unit === 'number') {
      if (v.value === 0) throw new RangeError('Division by zero');
      return new CSSUnitValue(1 / v.value, 'number');
    }
    if (v instanceof CSSMathInvert) return v.value;
    return new CSSMathInvert(v);
  }
  // The receiver contributes its operands only when its operation
  // matches. Arguments remain nested, even for the same operation.
  function operands(self, C, values, transform) {
    const all = self instanceof C ? [...self.values] : [self];
    for (const v of values) {
      const arg = rectify(v);
      all.push(transform ? transform(arg) : arg);
    }
    return all;
  }
  const sameUnit = (all) => all.every((v) => v instanceof CSSUnitValue && v.unit === all[0].unit);
  function combineSum(self, values, subtract) {
    const all = operands(self, CSSMathSum, values, subtract ? negate : null);
    if (!sameUnit(all)) return new CSSMathSum(...all);
    return new CSSUnitValue(all.reduce((s, v) => s + v.value, 0), all[0].unit);
  }
  function combineProduct(self, values, divide) {
    const all = operands(self, CSSMathProduct, values, divide ? invert : null);
    let unit = 'number', product = 1;
    for (const v of all) {
      if (!(v instanceof CSSUnitValue) || (unit !== 'number' && v.unit !== 'number'))
        return new CSSMathProduct(...all);
      if (v.unit !== 'number') unit = v.unit;
      product *= v.value;
    }
    return new CSSUnitValue(product, unit);
  }
  function minmax(self, values, max) {
    const C = max ? CSSMathMax : CSSMathMin;
    const all = operands(self, C, values);
    if (!sameUnit(all)) return new C(...all);
    const select = max ? Math.max : Math.min;
    return new CSSUnitValue(all.reduce((a, v) => select(a, v.value), all[0].value), all[0].unit);
  }
  function equalValues(a, b) {
    if (a.constructor !== b.constructor) return false;
    if (a instanceof CSSUnitValue) return a.value === b.value && a.unit === b.unit;
    if (a instanceof CSSMathNegate || a instanceof CSSMathInvert) return equalValues(a.value, b.value);
    if (a instanceof CSSMathClamp) return equalValues(a.lower, b.lower) && equalValues(a.value, b.value) && equalValues(a.upper, b.upper);
    if (a instanceof CSSMathValue) {
      const x = a.values, y = b.values;
      return x.length === y.length && [...x].every((v, i) => equalValues(v, y[i]));
    }
    return false;
  }

  class CSSUnitValue extends CSSNumericValue {
    constructor(value, unit) {
      super(INTERNAL);
      value = Number(value);
      const u = unitName(unit);
      if (u === null || (typeof unit === 'string' && unit === '%')) throw new TypeError(`Invalid unit '${unit}'`);
      this[S] = { value, unit: u, type: typeOfUnit(u) };
    }
    get value() { return this[S].value; }
    set value(v) { this[S].value = Number(v); }
    get unit() { return this[S].unit; }
    toString() {
      const { value, unit } = this[S];
      if (!Number.isFinite(value)) return unit === 'number' ? `calc(${fmt(value)})` : `calc(${fmt(value)} * 1${unitText(unit)})`;
      return fmt(value) + unitText(unit);
    }
  }
  tag(CSSUnitValue, 'CSSUnitValue');

  class CSSMathValue extends CSSNumericValue {
    constructor(token = undefined) {
      if (token !== INTERNAL) ILLEGAL();
      super(INTERNAL);
    }
    get operator() { return this[S].operator; }
    toString() { return serializeMath(this, false, false); }
  }
  tag(CSSMathValue, 'CSSMathValue');

  class CSSNumericArray {
    constructor(token = undefined, items = []) {
      if (token !== INTERNAL) ILLEGAL();
      this[S] = items;
      items.forEach((v, i) => defineProperty(this, i, { value: v, enumerable: true }));
    }
    get length() { return this[S].length; }
    [Symbol.iterator]() { return this[S][Symbol.iterator](); }
    forEach(cb, thisArg) { this[S].forEach((v, i) => cb.call(thisArg, v, i, this)); }
    entries() { return this[S].entries(); }
    keys() { return this[S].keys(); }
    values() { return this[S].values(); }
  }
  tag(CSSNumericArray, 'CSSNumericArray');

  function variadic(C, operator, args, combine) {
    if (!args.length) throw syntaxError(`${operator} needs at least one argument`);
    const values = args.map(rectify);
    let type = values[0][S].type;
    for (const v of values.slice(1)) {
      type = combine(type, v[S].type);
      if (!type) throw new TypeError('Incompatible types');
    }
    return { operator, values: new CSSNumericArray(INTERNAL, values), type };
  }

  class CSSMathSum extends CSSMathValue {
    constructor(...args) {
      super(INTERNAL);
      this[S] = variadic(CSSMathSum, 'sum', args, addTypes);
    }
    get values() { return this[S].values; }
  }
  tag(CSSMathSum, 'CSSMathSum');
  class CSSMathProduct extends CSSMathValue {
    constructor(...args) {
      super(INTERNAL);
      this[S] = variadic(CSSMathProduct, 'product', args, multiplyTypes);
    }
    get values() { return this[S].values; }
  }
  tag(CSSMathProduct, 'CSSMathProduct');
  class CSSMathMin extends CSSMathValue {
    constructor(...args) {
      super(INTERNAL);
      this[S] = variadic(CSSMathMin, 'min', args, addTypes);
    }
    get values() { return this[S].values; }
  }
  tag(CSSMathMin, 'CSSMathMin');
  class CSSMathMax extends CSSMathValue {
    constructor(...args) {
      super(INTERNAL);
      this[S] = variadic(CSSMathMax, 'max', args, addTypes);
    }
    get values() { return this[S].values; }
  }
  tag(CSSMathMax, 'CSSMathMax');
  class CSSMathNegate extends CSSMathValue {
    constructor(arg) {
      super(INTERNAL);
      const value = rectify(arg);
      this[S] = { operator: 'negate', value, type: { ...value[S].type } };
    }
    get value() { return this[S].value; }
  }
  tag(CSSMathNegate, 'CSSMathNegate');
  class CSSMathInvert extends CSSMathValue {
    constructor(arg) {
      super(INTERNAL);
      const value = rectify(arg);
      this[S] = { operator: 'invert', value, type: invertType(value[S].type) };
    }
    get value() { return this[S].value; }
  }
  tag(CSSMathInvert, 'CSSMathInvert');
  class CSSMathClamp extends CSSMathValue {
    constructor(lower, value, upper) {
      super(INTERNAL);
      [lower, value, upper] = [lower, value, upper].map(rectify);
      let type = addTypes(lower[S].type, value[S].type);
      type = type && addTypes(type, upper[S].type);
      if (!type) throw new TypeError('Incompatible types');
      this[S] = { operator: 'clamp', lower, value, upper, type };
    }
    get lower() { return this[S].lower; }
    get value() { return this[S].value; }
    get upper() { return this[S].upper; }
  }
  tag(CSSMathClamp, 'CSSMathClamp');

  // Serialize a math value (CSS Typed OM §6.7.2).
  function serializeMath(v, nested, parenless) {
    if (v instanceof CSSUnitValue) return v.toString();
    const open = (s) => (nested ? (parenless ? s : `(${s})`) : `calc(${s})`);
    if (v instanceof CSSMathMin || v instanceof CSSMathMax) {
      return `${v.operator}(${[...v.values].map((x) => serializeMath(x, true, true)).join(', ')})`;
    }
    if (v instanceof CSSMathClamp) {
      return `clamp(${[v.lower, v.value, v.upper].map((x) => serializeMath(x, true, true)).join(', ')})`;
    }
    if (v instanceof CSSMathSum) {
      const items = [...v.values];
      let s = serializeMath(items[0], true, false);
      for (const item of items.slice(1)) {
        if (item instanceof CSSMathNegate) s += ' - ' + serializeMath(item.value, true, false);
        else s += ' + ' + serializeMath(item, true, false);
      }
      return open(s);
    }
    if (v instanceof CSSMathNegate) return open('-' + serializeMath(v.value, true, false));
    if (v instanceof CSSMathProduct) {
      const items = [...v.values];
      let s = serializeMath(items[0], true, false);
      for (const item of items.slice(1)) {
        if (item instanceof CSSMathInvert) s += ' / ' + serializeMath(item.value, true, false);
        else s += ' * ' + serializeMath(item, true, false);
      }
      return open(s);
    }
    if (v instanceof CSSMathInvert) return open('1 / ' + serializeMath(v.value, true, false));
    return String(v);
  }

  // ------------------------------------------------------------ parsing

  // A small CSS tokenizer: ws, num {value, unit}, ident, func, (, ), comma,
  // delim, string, other.
  function tokenize(src) {
    const out = [];
    let i = 0;
    const n = src.length;
    const escapeAt = (j) => src[j] === '\\' && !/[\n\r\f]/.test(src[j + 1] || '');
    const nameStart = (j) => j < n && (/[A-Za-z_\u0080-￿]/.test(src[j]) || escapeAt(j));
    const startsIdent = (j) => nameStart(j) || (src[j] === '-' && (nameStart(j + 1) || src[j + 1] === '-'));
    const identAt = (j) => {
      let s = '', start = j;
      while (j < n) {
        if (/[A-Za-z0-9_\-\u0080-￿]/.test(src[j])) { j++; continue; }
        if (!escapeAt(j)) break;
        // An escaped name character may be punctuation. Decode it here
        // without turning it into syntax or another token.
        s += src.slice(start, j++);
        const hex = j;
        while (j < n && j - hex < 6 && /[0-9a-fA-F]/.test(src[j])) j++;
        let cp;
        if (j > hex) {
          cp = parseInt(src.slice(hex, j), 16);
          if (src[j] === '\r' && src[j + 1] === '\n') j += 2;
          else if (j < n && /[ \t\r\n\f]/.test(src[j])) j++;
        } else {
          cp = src.codePointAt(j);
          j += cp > 0xffff ? 2 : 1;
        }
        s += String.fromCodePoint(!cp || cp > 0x10ffff || (cp >= 0xd800 && cp <= 0xdfff) ? 0xfffd : cp);
        start = j;
      }
      return [s + src.slice(start, j), j];
    };
    while (i < n) {
      const c = src[i];
      if (c === '/' && src[i + 1] === '*') {
        const end = src.indexOf('*/', i + 2);
        i = end < 0 ? n : end + 2;
        continue;
      }
      if (/\s/.test(c)) {
        while (i < n && /\s/.test(src[i])) i++;
        out.push({ type: 'ws', text: ' ' });
        continue;
      }
      const numMatch = /^[+-]?(\d+\.?\d*|\.\d+)(e[+-]?\d+)?/i.exec(src.slice(i));
      if (numMatch && !(numMatch[0].endsWith('e') )) {
        let j = i + numMatch[0].length;
        let unit = 'number';
        if (src[j] === '%') { unit = 'percent'; j++; }
        else if (startsIdent(j)) {
          const [u, k] = identAt(j);
          unit = u;
          j = k;
        }
        out.push({ type: 'num', value: Number(numMatch[0]), unit, text: src.slice(i, j) });
        i = j;
        continue;
      }
      if (startsIdent(i)) {
        const [id, j] = identAt(i);
        if (src[j] === '(') { out.push({ type: 'func', name: id.toLowerCase(), text: id + '(' }); i = j + 1; continue; }
        out.push({ type: 'ident', name: id, text: id });
        i = j;
        continue;
      }
      if (c === '"' || c === "'") {
        let j = i + 1;
        while (j < n && src[j] !== c) { if (src[j] === '\\') j++; j++; }
        out.push({ type: 'string', text: src.slice(i, j + 1) });
        i = j + 1;
        continue;
      }
      if (c === '(') { out.push({ type: '(', text: c }); i++; continue; }
      if (c === ')') { out.push({ type: ')', text: c }); i++; continue; }
      if (c === ',') { out.push({ type: 'comma', text: c }); i++; continue; }
      // Binary + and - need whitespace on both sides. A space
      // consumed by a preceding hex escape belongs to the identifier.
      const badSign = (c === '+' || c === '-') &&
        (out[out.length - 1]?.type !== 'ws' || !/[ \t\r\n\f]/.test(src[i + 1] || ''));
      out.push({ type: badSign ? 'other' : 'delim', text: c });
      i++;
    }
    return out;
  }

  // A numeric value (a number, dimension, percentage or math function) of
  // the whole token list (whitespace removed), or null.
  function parseNumeric(tokens) {
    if (tokens.length === 1 && tokens[0].type === 'num') {
      const t = tokens[0];
      const u = unitName(t.unit);
      return u === null ? null : new CSSUnitValue(t.value, u);
    }
    if (tokens.length >= 2 && tokens[0].type === 'func' && tokens[tokens.length - 1].type === ')') {
      const pos = { i: 0 };
      const v = parseMathFunction(tokens, pos);
      return v && pos.i === tokens.length ? v : null;
    }
    return null;
  }
  function parseMathFunction(tokens, pos) {
    const f = tokens[pos.i];
    if (!f || f.type !== 'func') return null;
    pos.i++;
    const args = [];
    let start = pos.i, depth = 0;
    for (; pos.i < tokens.length; pos.i++) {
      const t = tokens[pos.i];
      if (t.type === 'func' || t.type === '(') depth++;
      else if (t.type === ')') {
        if (depth === 0) break;
        depth--;
      } else if (t.type === 'comma' && depth === 0) {
        args.push(tokens.slice(start, pos.i));
        start = pos.i + 1;
      }
    }
    if (pos.i >= tokens.length) return null;
    args.push(tokens.slice(start, pos.i));
    pos.i++;
    const sums = args.map((a) => parseSum(a));
    if (sums.some((s) => !s)) return null;
    try {
      if (sameUnit(sums) && (sums[0].unit === 'number' || CANONICAL[sums[0].unit])) {
        if (f.name === 'min' || f.name === 'max') return minmax(sums[0], sums.slice(1), f.name === 'max');
        if (f.name === 'clamp' && sums.length === 3) {
          const [lo, val, hi] = sums;
          return new CSSUnitValue(Math.max(lo.value, Math.min(val.value, hi.value)), lo.unit);
        }
      }
      switch (f.name) {
        // (A calc() is a sum, even of one value.)
        case 'calc': case '-webkit-calc': return sums.length === 1 ? (sums[0] instanceof CSSUnitValue ? new CSSMathSum(sums[0]) : sums[0]) : null;
        case 'min': return new CSSMathMin(...sums);
        case 'max': return new CSSMathMax(...sums);
        case 'clamp': return sums.length === 3 ? new CSSMathClamp(...sums) : null;
        default: return null;
      }
    } catch (e) {
      return null;
    }
  }
  function parseSum(tokens) {
    const pos = { i: 0 };
    let first = parseProduct(tokens, pos);
    if (!first) return null;
    const terms = [first];
    while (pos.i < tokens.length) {
      const t = tokens[pos.i];
      if (t.type !== 'delim' || (t.text !== '+' && t.text !== '-')) return null;
      pos.i++;
      const next = parseProduct(tokens, pos);
      if (!next) return null;
      terms.push(t.text === '-' ? negate(next) : next);
    }
    try { return terms.length === 1 ? terms[0] : parsedSum(terms); } catch (e) { return null; }
  }
  // A parsed calculation uses canonical absolute units and folds its
  // literal terms. Unlike to(), it retains context-dependent comparisons
  // and products of dimensions (including division by a dimension).
  function parsedSum(terms) {
    const out = [], units = new Map();
    function add(v, negative) {
      if (v instanceof CSSMathSum) {
        for (const item of v.values) add(item, negative);
      } else if (v instanceof CSSMathNegate) {
        add(v.value, !negative);
      } else if (v instanceof CSSUnitValue) {
        const value = negative ? -v.value : v.value;
        const old = units.get(v.unit);
        if (old) old.value += value;
        else {
          const item = new CSSUnitValue(value, v.unit);
          units.set(v.unit, item);
          out.push(item);
        }
      } else out.push(negative ? new CSSMathNegate(v) : v);
    }
    for (const v of terms) add(v, false);
    if (out.length === 1) return out[0];
    // In a sum a negative non-leading term is represented as subtraction.
    for (let i = 1; i < out.length; i++) {
      const v = out[i];
      if (v instanceof CSSUnitValue && v.value < 0) out[i] = new CSSMathNegate(negate(v));
    }
    return new CSSMathSum(...out);
  }

  function scaleLiteral(v, factor) {
    if (v instanceof CSSUnitValue) return new CSSUnitValue(v.value * factor, v.unit);
    if (!(v instanceof CSSMathSum)) return null;
    const terms = [];
    for (const item of v.values) {
      const term = item instanceof CSSMathNegate ? negate(item.value) : item;
      if (!(term instanceof CSSUnitValue)) return null;
      terms.push(new CSSUnitValue(term.value * factor, term.unit));
    }
    return parsedSum(terms);
  }
  function parseProduct(tokens, pos) {
    const first = parseUnit(tokens, pos);
    if (!first) return null;
    const factors = [first];
    const scalar = (v) => v instanceof CSSUnitValue && v.unit === 'number';
    while (pos.i < tokens.length) {
      const t = tokens[pos.i];
      if (t.type !== 'delim' || (t.text !== '*' && t.text !== '/')) break;
      pos.i++;
      let next = parseUnit(tokens, pos);
      if (!next) return null;
      if (t.text === '/') {
        next = scalar(next) ? new CSSUnitValue(1 / next.value, 'number') : new CSSMathInvert(next);
      }
      const left = factors[0];
      const folded = factors.length === 1 && (scalar(next) ? scaleLiteral(left, next.value) :
        scalar(left) ? scaleLiteral(next, left.value) : null);
      if (folded) factors[0] = folded;
      else factors.push(next);
    }
    try { return factors.length === 1 ? factors[0] : new CSSMathProduct(...factors); } catch (e) { return null; }
  }
  function parseUnit(tokens, pos) {
    const t = tokens[pos.i];
    if (!t) return null;
    if (t.type === 'num') {
      pos.i++;
      const u = unitName(t.unit);
      if (u === null) return null;
      const c = CANONICAL[u];
      return c ? new CSSUnitValue(t.value * c[1], c[0]) : new CSSUnitValue(t.value, u);
    }
    if (t.type === 'ident') {
      const k = t.name.toLowerCase();
      const c = { e: Math.E, pi: Math.PI, infinity: Infinity, '-infinity': -Infinity, nan: NaN }[k];
      if (typeof c !== 'number') return null;
      pos.i++;
      return new CSSUnitValue(c, 'number');
    }
    if (t.type === '(') {
      pos.i++;
      let depth = 0, start = pos.i;
      for (; pos.i < tokens.length; pos.i++) {
        const x = tokens[pos.i];
        if (x.type === 'func' || x.type === '(') depth++;
        else if (x.type === ')') { if (depth === 0) break; depth--; }
      }
      const inner = parseSum(tokens.slice(start, pos.i));
      pos.i++;
      return inner;
    }
    if (t.type === 'func') return parseMathFunction(tokens, pos);
    return null;
  }

  // ------------------------------------------------------------ other values

  const escapeIdentifier = g.CSS.escape;
  class CSSKeywordValue extends CSSStyleValue {
    constructor(value) {
      super(INTERNAL);
      value = String(value);
      if (!value) throw new TypeError('A keyword cannot be empty');
      this[S] = { value };
    }
    get value() { return this[S].value; }
    set value(v) {
      v = String(v);
      if (!v) throw new TypeError('A keyword cannot be empty');
      this[S].value = v;
    }
    toString() { return escapeIdentifier(this[S].value); }
  }
  tag(CSSKeywordValue, 'CSSKeywordValue');


  // ------------------------------------------------------------ colors

  // A channel value: `kind` is 'num' (number or percentage, RGB), 'pct'
  // (percentage; a plain number is a fraction), 'angle', or 'any' (a
  // number, kept as a CSSUnitValue).
  const channelOf = (v, kind, optional) => {
    if (v === undefined) {
      if (optional) return new CSSUnitValue(100, 'percent');
      if (kind === 'angle') return new CSSKeywordValue('undefined');
      throw syntaxError('A color channel is required');
    }
    if (typeof v === 'number') {
      if (kind === 'angle') return new CSSUnitValue(v, 'deg');
      if (kind === 'any') return new CSSUnitValue(v, 'number');
      return new CSSUnitValue(v * 100, 'percent');
    }
    if (v instanceof CSSKeywordValue) return v;
    if (!(v instanceof CSSNumericValue)) throw syntaxError('Invalid color channel');
    const t = v[S].type;
    const clean = (keys) => BASE.every((k) => keys.includes(k) || t[k] === 0);
    const number = clean([]);
    const percent = clean(['percent']) && t.percent === 1;
    const angle = clean(['angle']) && t.angle === 1;
    const ok = kind === 'num' ? (number || percent) : kind === 'pct' ? percent : kind === 'angle' ? (angle || number) : number;
    if (!ok) throw syntaxError('Invalid color channel');
    return v;
  };

  class CSSColorValue extends CSSStyleValue {
    constructor(token = undefined) {
      if (token !== INTERNAL) ILLEGAL();
      super(INTERNAL);
    }
    static parse(cssText) {
      needs(arguments, 1, 'parse');
      const text = String(cssText).trim();
      const bad = () => syntaxError(`Failed to parse '${text}' as a color`);
      if (!text || /^(?:initial|inherit|unset|revert|revert-layer|--|var\()/i.test(text)) throw bad();
      const probe = g.document.createElement('div');
      probe.style.color = text;
      const got = probe.style.color;
      if (!got) throw bad();
      const nums = (str) => str.replace(/^[^(]*\(|\)\s*$/g, '').split(/[\s,\/]+/).filter(Boolean);
      const pct = (x) => (x === undefined ? new CSSUnitValue(100, 'percent') : x.endsWith('%') ? new CSSUnitValue(parseFloat(x), 'percent') : new CSSUnitValue(parseFloat(x) * 100, 'percent'));
      const hue = (x) => { const m = /^(-?[\d.e+-]+)(deg|rad|grad|turn)?$/i.exec(x); return new CSSUnitValue(parseFloat(m ? m[1] : x), m && m[2] ? m[2].toLowerCase() : 'deg'); };
      if (/^hsla?\(/i.test(text)) { const [h, sa, l, a] = nums(text); return new CSSHSL(hue(h), pct(sa), pct(l), pct(a)); }
      if (/^hwb\(/i.test(text)) { const [h, w, b, a] = nums(text); return new CSSHWB(hue(h), pct(w), pct(b), pct(a)); }
      if (/^rgba?\(/i.test(got)) {
        const [r, gg, b, a] = nums(got);
        return new CSSRGB(new CSSUnitValue(parseFloat(r), "number"), new CSSUnitValue(parseFloat(gg), "number"), new CSSUnitValue(parseFloat(b), "number"), pct(a));
      }
      if (/^[a-z-]+$/i.test(got)) return new CSSKeywordValue(got.toLowerCase());
      throw bad();
    }
  }
  tag(CSSColorValue, 'CSSColorValue');

  // [name, kind...] per color function, in constructor order.
  function defineColor(name, fn, props) {
    const C = {
      [name]: class extends CSSColorValue {
        constructor(...args) {
          super(INTERNAL);
          const slots = {};
          props.forEach(([p, kind], i) => { slots[p] = channelOf(args[i], kind, p === 'alpha'); });
          this[S] = { ...slots, text: null };
        }
        toString() {
          const v = (p) => String(this[S][p]);
          const ch = props.slice(0, -1).map(([p]) => v(p)).join(' ');
          return `${fn}(${ch} / ${v('alpha')})`;
        }
      },
    }[name];
    for (const [p, kind] of props) {
      // (Object literal accessors are named `get r` / `set r`.)
      defineProperty(C.prototype, p, Object.getOwnPropertyDescriptor({
        get [p]() { return this[S][p]; },
        set [p](value) { this[S][p] = channelOf(value, kind, false); },
      }, p));
    }
    defineProperty(C, 'length', { value: 3, configurable: true });
    tag(C, name);
    return C;
  }
  const CSSRGB = defineColor('CSSRGB', 'rgb', [['r', 'num'], ['g', 'num'], ['b', 'num'], ['alpha', 'pct']]);
  const CSSHSL = defineColor('CSSHSL', 'hsl', [['h', 'angle'], ['s', 'pct'], ['l', 'pct'], ['alpha', 'pct']]);
  const CSSHWB = defineColor('CSSHWB', 'hwb', [['h', 'angle'], ['w', 'pct'], ['b', 'pct'], ['alpha', 'pct']]);
  const CSSLab = defineColor('CSSLab', 'lab', [['l', 'pct'], ['a', 'any'], ['b', 'any'], ['alpha', 'pct']]);
  const CSSLCH = defineColor('CSSLCH', 'lch', [['l', 'pct'], ['c', 'any'], ['h', 'angle'], ['alpha', 'pct']]);
  const CSSOKLab = defineColor('CSSOKLab', 'oklab', [['l', 'pct'], ['a', 'any'], ['b', 'any'], ['alpha', 'pct']]);
  const CSSOKLCH = defineColor('CSSOKLCH', 'oklch', [['l', 'pct'], ['c', 'any'], ['h', 'angle'], ['alpha', 'pct']]);
  class CSSColor extends CSSColorValue {
    constructor(colorSpace, channels, alpha = undefined) {
      super(INTERNAL);
      const space = typeof colorSpace === 'string' ? new CSSKeywordValue(colorSpace) : colorSpace;
      if (!(space instanceof CSSKeywordValue)) throw new TypeError('Invalid color space');
      this[S] = { space, channels: Array.from(channels, (c) => channelOf(c, 'any', false)), alpha: channelOf(alpha, 'pct', true) };
    }
    get colorSpace() { return this[S].space; }
    set colorSpace(v) { this[S].space = typeof v === 'string' ? new CSSKeywordValue(v) : v; }
    get channels() { return this[S].channels; }
    set channels(v) { const slots = this[S]; slots.channels = Array.from(v, (c) => channelOf(c, 'any', false)); }
    get alpha() { return this[S].alpha; }
    set alpha(v) { const slots = this[S]; if (!slots) throw new TypeError('Illegal invocation'); slots.alpha = channelOf(v, 'pct', false); }
    toString() { return `color(${this[S].space} ${this[S].channels.join(' ')} / ${this[S].alpha})`; }
  }
  tag(CSSColor, 'CSSColor');

  class CSSVariableReferenceValue {
    constructor(variable, fallback = null) {
      variable = String(variable);
      if (!variable.startsWith('--')) throw new TypeError(`'${variable}' is not a custom property name`);
      if (fallback !== null && !(fallback instanceof CSSUnparsedValue)) throw new TypeError('The fallback must be a CSSUnparsedValue');
      this[S] = { variable, fallback };
    }
    get variable() { return this[S].variable; }
    set variable(v) {
      v = String(v);
      if (!v.startsWith('--')) throw new TypeError(`'${v}' is not a custom property name`);
      this[S].variable = v;
    }
    get fallback() { return this[S].fallback; }
    toString() {
      const { variable, fallback } = this[S];
      return fallback ? `var(${variable},${fallback})` : `var(${variable})`;
    }
  }
  tag(CSSVariableReferenceValue, 'CSSVariableReferenceValue');

  const unparsedHandler = {
    get(target, key, receiver) {
      if (typeof key === 'string' && /^\d+$/.test(key)) return target[S].members[Number(key)];
      return Reflect.get(target, key, receiver);
    },
    set(target, key, value, receiver) {
      if (typeof key === 'string' && /^\d+$/.test(key)) {
        const i = Number(key);
        const members = target[S].members;
        if (i > members.length) throw new RangeError('Index out of range');
        if (!(typeof value === 'string' || value instanceof CSSVariableReferenceValue)) value = String(value);
        members[i] = value;
        return true;
      }
      return Reflect.set(target, key, value, receiver);
    },
    has(target, key) {
      if (typeof key === 'string' && /^\d+$/.test(key)) return Number(key) < target[S].members.length;
      return Reflect.has(target, key);
    },
    ownKeys(target) {
      return [...target[S].members.keys()].map(String).concat(Reflect.ownKeys(target));
    },
    getOwnPropertyDescriptor(target, key) {
      if (typeof key === 'string' && /^\d+$/.test(key) && Number(key) < target[S].members.length) {
        return { value: target[S].members[Number(key)], writable: true, enumerable: true, configurable: true };
      }
      return Reflect.getOwnPropertyDescriptor(target, key);
    },
  };
  class CSSUnparsedValue extends CSSStyleValue {
    constructor(members) {
      super(INTERNAL);
      if (members === undefined || members === null || typeof members[Symbol.iterator] !== 'function') throw new TypeError('CSSUnparsedValue needs a sequence');
      const list = [...members].map((m) => (m instanceof CSSVariableReferenceValue ? m : String(m)));
      this[S] = { members: list };
      return new Proxy(this, unparsedHandler);
    }
    get length() { return this[S].members.length; }
    [Symbol.iterator]() { return this[S].members[Symbol.iterator](); }
    forEach(cb, thisArg) { this[S].members.forEach((v, i) => cb.call(thisArg, v, i, this)); }
    entries() { return this[S].members.entries(); }
    keys() { return this[S].members.keys(); }
    values() { return this[S].members.values(); }
    // (A comment keeps two members from being read back as one token.)
    toString() {
      let out = '';
      for (const m of this[S].members) {
        const text = String(m);
        if (/[\w\-\u0080-\uffff]$/.test(out) && /^[\w\-\u0080-\uffff]/.test(text)) out += '/**/';
        out += text;
      }
      return out;
    }
  }
  tag(CSSUnparsedValue, 'CSSUnparsedValue');

  // An unparsed value from CSS text: text runs and var() references.
  function unparsedFrom(text) {
    const members = [];
    let buf = '';
    let i = 0;
    while (i < text.length) {
      const m = /^var\(\s*/i.exec(text.slice(i));
      if (m) {
        let j = i + m[0].length, depth = 0;
        let name = '';
        while (j < text.length && /[\w\-\\]/.test(text[j])) name += text[j++];
        let k = j;
        for (; k < text.length; k++) {
          if (text[k] === '(') depth++;
          else if (text[k] === ')') { if (depth === 0) break; depth--; }
        }
        let rest = text.slice(j, k).trim();
        let fallback = null;
        if (rest.startsWith(',')) fallback = unparsedFrom(rest.slice(1));
        if (buf) { members.push(buf); buf = ''; }
        members.push(new CSSVariableReferenceValue(name, fallback));
        i = k + 1;
        continue;
      }
      buf += text[i++];
    }
    if (buf) members.push(buf);
    return new CSSUnparsedValue(members);
  }

  class CSSImageValue extends CSSStyleValue {
    constructor(token = undefined) {
      if (token !== INTERNAL) ILLEGAL();
      super(INTERNAL);
    }
  }
  tag(CSSImageValue, 'CSSImageValue');

  // ------------------------------------------------------------ transforms

  const isLengthish = (v) => v instanceof CSSNumericValue && sameExponents(applyHint(v[S].type, 'length'), typeOfUnit('px'));
  const isLength = (v) => v instanceof CSSNumericValue && sameExponents(v[S].type, typeOfUnit('px'));
  const isAngle = (v) => v instanceof CSSNumericValue && sameExponents(v[S].type, typeOfUnit('deg'));
  const isNumber = (v) => v instanceof CSSNumericValue && sameExponents(v[S].type, emptyType());

  const TEXT = Symbol('cssText');
  const component = (v) => {
    if (!(v instanceof CSSTransformComponent) || !v[S]) throw new TypeError('Illegal invocation');
    return v;
  };
  class CSSTransformComponent {
    constructor(token = undefined) { if (token !== INTERNAL) ILLEGAL(); }
    get is2D() { return this[S].is2D; }
    set is2D(v) { this[S].is2D = !!v; }
    toString() { return component(this)[TEXT](); }
    toMatrix() {
      component(this);
      if (typeof DOMMatrix !== 'function') throw new TypeError('DOMMatrix is not available');
      return new DOMMatrix(this.toString());
    }
  }
  tag(CSSTransformComponent, 'CSSTransformComponent');
  const numberish = (v) => (typeof v === 'number' ? new CSSUnitValue(v, 'number') : v);
  class CSSTranslate extends CSSTransformComponent {
    constructor(x, y, z = undefined) {
      super(INTERNAL);
      if (!isLengthish(x) || !isLengthish(y) || (z !== undefined && !isLength(z))) throw new TypeError('CSSTranslate needs lengths');
      this[S] = { x, y, z: z === undefined ? new CSSUnitValue(0, 'px') : z, is2D: z === undefined };
    }
    get x() { return this[S].x; } set x(v) { if (!isLengthish(v)) throw new TypeError('Not a length'); this[S].x = v; }
    get y() { return this[S].y; } set y(v) { if (!isLengthish(v)) throw new TypeError('Not a length'); this[S].y = v; }
    get z() { return this[S].z; } set z(v) { if (!isLength(v)) throw new TypeError('Not a length'); this[S].z = v; }
    [TEXT]() { const { x, y, z, is2D } = this[S]; return is2D ? `translate(${x}, ${y})` : `translate3d(${x}, ${y}, ${z})`; }
  }
  tag(CSSTranslate, 'CSSTranslate');
  class CSSRotate extends CSSTransformComponent {
    constructor(first, ...rest) {
      const args = [first, ...rest];
      super(INTERNAL);
      if (args.length === 1) {
        if (!isAngle(args[0])) throw new TypeError('CSSRotate needs an angle');
        this[S] = { x: new CSSUnitValue(0, 'number'), y: new CSSUnitValue(0, 'number'), z: new CSSUnitValue(1, 'number'), angle: args[0], is2D: true };
      } else {
        const [x, y, z, angle] = args.map(numberish);
        if (![x, y, z].every(isNumber) || !isAngle(angle)) throw new TypeError('CSSRotate needs numbers and an angle');
        this[S] = { x, y, z, angle, is2D: false };
      }
    }
    get x() { return this[S].x; } set x(v) { v = numberish(v); if (!isNumber(v)) throw new TypeError('Not a number'); this[S].x = v; }
    get y() { return this[S].y; } set y(v) { v = numberish(v); if (!isNumber(v)) throw new TypeError('Not a number'); this[S].y = v; }
    get z() { return this[S].z; } set z(v) { v = numberish(v); if (!isNumber(v)) throw new TypeError('Not a number'); this[S].z = v; }
    get angle() { return this[S].angle; } set angle(v) { if (!isAngle(v)) throw new TypeError('Not an angle'); this[S].angle = v; }
    [TEXT]() { const { x, y, z, angle, is2D } = this[S]; return is2D ? `rotate(${angle})` : `rotate3d(${x}, ${y}, ${z}, ${angle})`; }
  }
  tag(CSSRotate, 'CSSRotate');
  class CSSScale extends CSSTransformComponent {
    constructor(x, y, z = undefined) {
      super(INTERNAL);
      [x, y] = [x, y].map(numberish);
      if (z !== undefined) z = numberish(z);
      if (!isNumber(x) || !isNumber(y) || (z !== undefined && !isNumber(z))) throw new TypeError('CSSScale needs numbers');
      this[S] = { x, y, z: z === undefined ? new CSSUnitValue(1, 'number') : z, is2D: z === undefined };
    }
    get x() { return this[S].x; } set x(v) { v = numberish(v); if (!isNumber(v)) throw new TypeError('Not a number'); this[S].x = v; }
    get y() { return this[S].y; } set y(v) { v = numberish(v); if (!isNumber(v)) throw new TypeError('Not a number'); this[S].y = v; }
    get z() { return this[S].z; } set z(v) { v = numberish(v); if (!isNumber(v)) throw new TypeError('Not a number'); this[S].z = v; }
    [TEXT]() { const { x, y, z, is2D } = this[S]; return is2D ? `scale(${x}, ${y})` : `scale3d(${x}, ${y}, ${z})`; }
  }
  tag(CSSScale, 'CSSScale');
  class CSSSkew extends CSSTransformComponent {
    constructor(ax, ay) {
      super(INTERNAL);
      if (!isAngle(ax) || !isAngle(ay)) throw new TypeError('CSSSkew needs angles');
      this[S] = { ax, ay, is2D: true };
    }
    get ax() { return this[S].ax; } set ax(v) { if (!isAngle(v)) throw new TypeError('Not an angle'); this[S].ax = v; }
    get ay() { return this[S].ay; } set ay(v) { if (!isAngle(v)) throw new TypeError('Not an angle'); this[S].ay = v; }
    get is2D() { return true; } set is2D(v) {}
    [TEXT]() { const { ax, ay } = this[S]; return ay instanceof CSSUnitValue && ay.value === 0 ? `skew(${ax})` : `skew(${ax}, ${ay})`; }
  }
  tag(CSSSkew, 'CSSSkew');
  class CSSSkewX extends CSSTransformComponent {
    constructor(ax) { super(INTERNAL); if (!isAngle(ax)) throw new TypeError('CSSSkewX needs an angle'); this[S] = { ax, is2D: true }; }
    get ax() { return this[S].ax; } set ax(v) { if (!isAngle(v)) throw new TypeError('Not an angle'); this[S].ax = v; }
    get is2D() { return true; } set is2D(v) {}
    [TEXT]() { return `skewX(${this[S].ax})`; }
  }
  tag(CSSSkewX, 'CSSSkewX');
  class CSSSkewY extends CSSTransformComponent {
    constructor(ay) { super(INTERNAL); if (!isAngle(ay)) throw new TypeError('CSSSkewY needs an angle'); this[S] = { ay, is2D: true }; }
    get ay() { return this[S].ay; } set ay(v) { if (!isAngle(v)) throw new TypeError('Not an angle'); this[S].ay = v; }
    get is2D() { return true; } set is2D(v) {}
    [TEXT]() { return `skewY(${this[S].ay})`; }
  }
  tag(CSSSkewY, 'CSSSkewY');
  class CSSPerspective extends CSSTransformComponent {
    constructor(length) {
      super(INTERNAL);
      if (typeof length === 'string') length = new CSSKeywordValue(length);
      if (length instanceof CSSKeywordValue ? length.value !== 'none' : !isLength(length)) throw new TypeError('CSSPerspective needs a length or none');
      this[S] = { length, is2D: false };
    }
    get length() { return this[S].length; }
    set length(v) {
      if (typeof v === 'string') v = new CSSKeywordValue(v);
      if (v instanceof CSSKeywordValue ? v.value !== 'none' : !isLength(v)) throw new TypeError('Not a length');
      this[S].length = v;
    }
    get is2D() { return false; } set is2D(v) {}
    // (A negative length is only valid inside calc().)
    [TEXT]() {
      const v = this[S].length;
      return v instanceof CSSUnitValue && v.value < 0 ? `perspective(calc(${v}))` : `perspective(${v})`;
    }
    toMatrix() {
      component(this);
      const v = this[S].length;
      if (v instanceof CSSKeywordValue) return new DOMMatrix();
      let px;
      try { px = v.to('px').value; } catch (e) { throw new TypeError('The length is not absolute'); }
      // (Distances below 1px are clamped to 1px, CSS Transforms 2.)
      return new DOMMatrix([1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, -1 / Math.max(1, px), 0, 0, 0, 1]);
    }
  }
  tag(CSSPerspective, 'CSSPerspective');
  class CSSMatrixComponent extends CSSTransformComponent {
    constructor(matrix, options = {}) {
      super(INTERNAL);
      if (typeof DOMMatrixReadOnly === 'function' && !(matrix instanceof DOMMatrixReadOnly)) throw new TypeError('CSSMatrixComponent needs a DOMMatrixReadOnly');
      this[S] = { matrix, is2D: options && 'is2D' in options ? !!options.is2D : !!matrix.is2D };
    }
    get matrix() { return this[S].matrix; }
    set matrix(m) { this[S].matrix = m; }
    toMatrix() {
      const { matrix: m, is2D } = this[S];
      if (is2D && !m.is2D) return new DOMMatrix([m.m11, m.m12, m.m21, m.m22, m.m41, m.m42]);
      return DOMMatrix.fromMatrix ? DOMMatrix.fromMatrix(m) : m;
    }
    [TEXT]() {
      const m = this[S].matrix;
      if (this[S].is2D) return `matrix(${[m.a, m.b, m.c, m.d, m.e, m.f].map(fmt).join(', ')})`;
      return `matrix3d(${[m.m11, m.m12, m.m13, m.m14, m.m21, m.m22, m.m23, m.m24, m.m31, m.m32, m.m33, m.m34, m.m41, m.m42, m.m43, m.m44].map(fmt).join(', ')})`;
    }
  }
  tag(CSSMatrixComponent, 'CSSMatrixComponent');

  class CSSTransformValue extends CSSStyleValue {
    constructor(transforms) {
      super(INTERNAL);
      const list = transforms === undefined ? [] : [...transforms];
      if (!list.length || !list.every((t) => t instanceof CSSTransformComponent)) throw new TypeError('CSSTransformValue needs transform components');
      this[S] = { list };
      list.forEach((v, i) => defineProperty(this, i, { get: () => this[S].list[i], set: (x) => { this[S].list[i] = x; }, enumerable: true, configurable: true }));
    }
    get length() { return this[S].list.length; }
    get is2D() { return this[S].list.every((t) => t.is2D); }
    [Symbol.iterator]() { return this[S].list[Symbol.iterator](); }
    forEach(cb, thisArg) { this[S].list.forEach((v, i) => cb.call(thisArg, v, i, this)); }
    entries() { return this[S].list.entries(); }
    keys() { return this[S].list.keys(); }
    values() { return this[S].list.values(); }
    toMatrix() {
      let m = new DOMMatrix();
      for (const t of this[S].list) m = m.multiply(t.toMatrix());
      return m;
    }
    toString() { return this[S].list.map(String).join(' '); }
  }
  tag(CSSTransformValue, 'CSSTransformValue');

  // A transform list from CSS text (null when a function is unknown).
  function transformFrom(text) {
    const tokens = tokenize(text).filter((t) => t.type !== 'ws');
    const out = [];
    let i = 0;
    while (i < tokens.length) {
      const f = tokens[i];
      if (f.type !== 'func') return null;
      let j = i + 1, depth = 0;
      const args = [];
      let start = j;
      for (; j < tokens.length; j++) {
        const t = tokens[j];
        if (t.type === 'func' || t.type === '(') depth++;
        else if (t.type === ')') { if (depth === 0) break; depth--; }
        else if (t.type === 'comma' && depth === 0) { args.push(tokens.slice(start, j)); start = j + 1; }
      }
      if (j > start) args.push(tokens.slice(start, j));
      i = j + 1;
      if (f.name === 'perspective' && args.length === 1 && args[0].length === 1 &&
          args[0][0].type === 'ident' && args[0][0].name === 'none') {
        out.push(new CSSPerspective('none'));
        continue;
      }
      const raw = args.map(parseNumeric);
      if (raw.some((x) => !x)) return null;
      const zero = (u) => new CSSUnitValue(0, u);
      // (A unitless zero is a length or an angle where those are taken.)
      const lengthArgs = ['translate', 'translatex', 'translatey', 'translatez', 'translate3d', 'perspective'];
      const angleArgs = ['rotate', 'rotatex', 'rotatey', 'rotatez', 'skew', 'skewx', 'skewy'];
      const v = raw.map((x, i) => {
        if (!(x instanceof CSSUnitValue) || x.unit !== 'number' || x.value !== 0) return x;
        if (lengthArgs.includes(f.name)) return zero('px');
        if (angleArgs.includes(f.name) || (f.name === 'rotate3d' && i === 3)) return zero('deg');
        return x;
      });
      try {
        switch (f.name) {
          case 'translate': out.push(new CSSTranslate(v[0], v[1] || zero('px'))); break;
          case 'translatex': out.push(new CSSTranslate(v[0], zero('px'))); break;
          case 'translatey': out.push(new CSSTranslate(zero('px'), v[0])); break;
          case 'translatez': out.push(new CSSTranslate(zero('px'), zero('px'), v[0])); break;
          case 'translate3d': out.push(new CSSTranslate(v[0], v[1], v[2])); break;
          case 'rotate': case 'rotatez': out.push(f.name === 'rotate' ? new CSSRotate(v[0]) : new CSSRotate(0, 0, 1, v[0])); break;
          case 'rotatex': out.push(new CSSRotate(1, 0, 0, v[0])); break;
          case 'rotatey': out.push(new CSSRotate(0, 1, 0, v[0])); break;
          case 'rotate3d': out.push(new CSSRotate(v[0], v[1], v[2], v[3])); break;
          case 'scale': out.push(new CSSScale(v[0], v[1] || v[0])); break;
          case 'scalex': out.push(new CSSScale(v[0], 1)); break;
          case 'scaley': out.push(new CSSScale(1, v[0])); break;
          case 'scalez': out.push(new CSSScale(1, 1, v[0])); break;
          case 'scale3d': out.push(new CSSScale(v[0], v[1], v[2])); break;
          case 'skew': out.push(new CSSSkew(v[0], v[1] || zero('deg'))); break;
          case 'skewx': out.push(new CSSSkewX(v[0])); break;
          case 'skewy': out.push(new CSSSkewY(v[0])); break;
          case 'perspective': out.push(new CSSPerspective(v[0])); break;
          case 'matrix': case 'matrix3d': {
            if (typeof DOMMatrix !== 'function') return null;
            const nums = v.map((x) => x.value);
            out.push(new CSSMatrixComponent(new DOMMatrix(nums), { is2D: f.name === 'matrix' }));
            break;
          }
          default: return null;
        }
      } catch (e) {
        return null;
      }
    }
    return out.length ? new CSSTransformValue(out) : null;
  }

  // ------------------------------------------------------------ reification

  const WIDE = new Set(['initial', 'inherit', 'unset', 'revert', 'revert-layer']);
  // Properties whose values are comma-separated lists (getAll / append).
  const LIST_VALUED = new Set(['transition', 'transition-property', 'transition-duration', 'transition-delay',
    'transition-timing-function', 'transition-behavior', 'animation', 'animation-name', 'animation-duration',
    'animation-delay', 'animation-timing-function', 'animation-iteration-count', 'animation-direction',
    'animation-fill-mode', 'animation-play-state', 'animation-composition', 'background-image', 'background-position',
    'background-size', 'background-repeat', 'background-attachment', 'background-origin', 'background-clip',
    'mask-image', 'will-change', 'font-family', 'box-shadow', 'text-shadow']);
  const IMAGE_PROPS = new Set(['background-image', 'list-style-image', 'border-image-source', 'mask-image', 'shape-outside', 'content', 'cursor']);

  // A single token can serialize a compound property. Such a value is
  // still bound to that property, even when it looks like a unit value.
  const COMPOUND = new Set(['background', 'margin', 'padding', 'border', 'border-radius',
    'border-width', 'border-style', 'border-color', 'border-top', 'border-right', 'border-bottom', 'border-left',
    'border-inline', 'border-inline-start', 'border-inline-end', 'border-block', 'border-block-start', 'border-block-end']);
  // Shorthands and properties Typed OM has no typed form for: every value
  // but a CSS-wide keyword is a plain CSSStyleValue (CSS Typed OM §5.7).
  const UNTYPED = new Set(['flex-flow', 'grid-area', 'grid-gap', 'offset', 'mask', 'marker', 'scroll-margin',
    'scroll-padding', 'transition', 'font', 'font-variant', 'font-family', 'text-decoration', 'grid-template',
    'vertical-align', 'column-rule-width', 'border-top-left-radius', 'border-top-right-radius',
    'border-bottom-left-radius', 'border-bottom-right-radius']);
  // Computed values that are lists or four sides: no typed form there, though
  // a single declared value has one.
  const COMPUTED_OPAQUE = new Set(['column-rule-width', 'column-rule-style', 'border-image-width',
    'border-image-outset', 'border-image-slice', 'border-image-repeat']);
  // List properties Typed OM does not split: a list is one opaque value.
  const WHOLE_LIST = new Set(['transition', 'transition-property', 'will-change', 'text-shadow']);
  // A named color is as opaque as a color function; currentcolor is a keyword.
  const isColorName = (property, name) => /color$|^fill$|^stroke$/.test(property) &&
    !/^(?:currentcolor|auto|none|context-fill|context-stroke)$/i.test(name) && g.CSS.supports('color', name);
  const GRID_LINES = new Set(['grid-row-start', 'grid-row-end', 'grid-column-start', 'grid-column-end']);
  const GRID_TRACKS = new Set(['grid-auto-rows', 'grid-auto-columns', 'grid-template-rows', 'grid-template-columns']);

  // Check the typed object before serializing it. The CSS grammar may
  // accept the same text with a different type, in particular unitless 0.
  function acceptsNumeric(property, value) {
    if (COMPOUND.has(property) || GRID_LINES.has(property)) return false;
    if (GRID_TRACKS.has(property)) return isLengthish(value)
      || (value instanceof CSSUnitValue && value.unit === 'fr' && value.value >= 0);
    switch (property) {
      case 'filter': case 'backdrop-filter': case '-webkit-filter': case '-webkit-backdrop-filter': return false;
      case 'background-size': case 'mask-size': return isLengthish(value);
      case 'column-height': return isLength(value);
      case 'offset-rotate': return isAngle(value);
      default: return true;
    }
  }

  const splitTopLevel = (text, sep) => {
    const out = [];
    let depth = 0, start = 0, quote = null;
    for (let i = 0; i < text.length; i++) {
      const c = text[i];
      if (c === '\\') { i++; continue; }
      if (quote) { if (c === quote) quote = null; continue; }
      if (c === '"' || c === "'") quote = c;
      else if (c === '(') depth++;
      else if (c === ')') depth--;
      else if (c === sep && depth === 0) { out.push(text.slice(start, i)); start = i + 1; }
    }
    out.push(text.slice(start));
    return out.map((s) => s.trim());
  };

  // A quoted URL or a comment can contain the same characters as
  // a variable reference without deferring the surrounding value list.
  function hasVariable(text) {
    return (/var\(/i.test(text) || text.includes('\\')) &&
      tokenize(text).some((t) => t.type === 'func' && t.name === 'var');
  }
  // One value of `property` as a typed value.
  function reifyOne(property, text, source) {
    text = text.trim();
    if (hasVariable(text)) return unparsedFrom(text);
    if (WIDE.has(text.toLowerCase())) return new CSSKeywordValue(text.toLowerCase());
    if (source?.computed && COMPUTED_OPAQUE.has(property)) return opaque(text, property);
    // A paint sequence can serialize as just its first operation.
    // Only normal and an explicitly assigned keyword are identifiers.
    if (property === 'paint-order' && text !== 'normal' && !source?.paintKeyword(text)) return opaque(text, property);
    // (A math function set on a corner radius keeps its typed form.)
    if (COMPOUND.has(property) || (UNTYPED.has(property) && !(/-radius$/.test(property) && /^calc\(/i.test(text))))
      return opaque(text, property);
    if ((property === 'transition-property' && text !== 'none') || (property === 'will-change' && text !== 'auto'))
      return opaque(text, property);
    // Named paint colors are as opaque to Typed OM as functional colors.
    if ((property === 'fill' || property === 'stroke' || property === 'fill-color' || property === 'stroke-color') &&
        !/^(?:currentcolor|none|context-fill|context-stroke)$/i.test(text)) return opaque(text, property);
    const tokens = tokenize(text).filter((t) => t.type !== 'ws');
    if (tokens.length === 1 && tokens[0].type === 'ident') {
      return isColorName(property, tokens[0].name) ? opaque(text, property) : new CSSKeywordValue(tokens[0].name);
    }
    let numeric = parseNumeric(tokens);
    // A single size serializes with its implied `auto` second value.
    if (!numeric && (property === 'background-size' || property === 'mask-size')) {
      const one = /^(.*\S)\s+auto$/i.exec(text);
      if (one) numeric = parseNumeric(tokenize(one[1]).filter((t) => t.type !== 'ws'));
    }
    if (numeric) return GRID_LINES.has(property) ? opaque(text, property) : numeric;
    if (property === 'transform') {
      const t = transformFrom(text);
      if (t) return t;
    }
    if (IMAGE_PROPS.has(property) && /^url\(/i.test(text)) {
      const v = new CSSImageValue(INTERNAL);
      v[S] = { text, property };
      return v;
    }
    return opaque(text, property);
  }
  // A registered custom property's computed value is typed by the first
  // component of its syntax that the value matches (CSS Properties and
  // Values API §6); specified values are always unparsed.
  function reifyComponent(property, name, text) {
    const tokens = tokenize(text).filter((t) => t.type !== 'ws');
    if (name[0] !== '<') {
      return tokens.length === 1 && tokens[0].type === 'ident' && tokens[0].name === name ? new CSSKeywordValue(name) : null;
    }
    const type = name.slice(1, -1);
    switch (type) {
      case 'length': case 'number': case 'percentage': case 'length-percentage': case 'angle':
      case 'time': case 'resolution': case 'integer': {
        const v = parseNumeric(tokens);
        if (!v) return null;
        const t = v[S].type;
        const only = (k) => BASE.every((b) => t[b] === (b === k ? 1 : 0));
        const fits = type === 'number' || type === 'integer' ? only(null)
          : type === 'percentage' ? only('percent')
          : type === 'length-percentage' ? BASE.every((b) => b === 'length' || b === 'percent' || !t[b]) && (t.length || t.percent)
          : only(type);
        return fits ? v : null;
      }
      case 'custom-ident':
        return tokens.length === 1 && tokens[0].type === 'ident' ? new CSSKeywordValue(tokens[0].name) : null;
      case 'transform-function': case 'transform-list':
        return transformFrom(text);
      case 'image': case 'url': case 'string': case 'color': {
        const url = /^url\(/i.test(text);
        const fits = type === 'url' ? url : type === 'string' ? /^["']/.test(text)
          : type === 'color' ? g.CSS.supports('color', text) : url || /^[a-z-]+\(/i.test(text);
        if (!fits) return null;
        if (type !== 'image' || !url) return opaque(text, property);
        const v = new CSSImageValue(INTERNAL);
        v[S] = { text, property };
        return v;
      }
      default:
        return null;
    }
  }
  function reifyCustom(property, text, source) {
    const syntax = source?.computed && N.cssomRegisteredSyntax(property);
    if (!syntax || syntax === '*' || hasVariable(text)) return [unparsedFrom(text)];
    for (const component of syntax.split('|').map((c) => c.trim())) {
      const repeat = /[+#]$/.exec(component)?.[0];
      const name = repeat ? component.slice(0, -1) : component;
      const items = repeat === '#' ? splitTopLevel(text, ',')
        : repeat === '+' ? splitTopLevel(text, ' ').filter(Boolean) : [text];
      const values = items.map((item) => reifyComponent(property, name, item));
      if (values.every(Boolean)) return values;
    }
    return [unparsedFrom(text)];
  }

  function reify(property, text, source) {
    if (property.startsWith('--')) return reifyCustom(property, text.trim(), source);
    if (LIST_VALUED.has(property) && !hasVariable(text)) {
      const items = splitTopLevel(text, ',');
      if (items.length > 1 && WHOLE_LIST.has(property)) return [opaque(text, property)];
      return items.map((t) => reifyOne(property, t, source));
    }
    return [reifyOne(property, text, source)];
  }

  function parseValue(property, cssText, all) {
    property = String(property);
    if (!property.startsWith('--')) property = property.toLowerCase();
    cssText = String(cssText).trim();
    if (property.startsWith('--') && !cssText) throw new TypeError('Invalid property value');
    if (!property.startsWith('--') && !g.CSS.supports(property, 'initial')) throw new TypeError(`Unknown property '${property}'`);
    if (!property.startsWith('--') && !g.CSS.supports(property, cssText)) throw new TypeError(`'${cssText}' is not a valid value for '${property}'`);
    if (property === 'paint-order' || N.isAlphaProperty(property)) {
      cssText = N.cssomSpecifiedValue(property, cssText);
      if (cssText === null) throw new TypeError('Invalid property value');
    }
    const values = reify(property, cssText);
    return all ? values : values.slice(0, 1);
  }

  // ------------------------------------------------------------ StylePropertyMap

  const normalizeProperty = (p) => {
    p = String(p);
    return p.startsWith('--') ? p : p.toLowerCase();
  };
  const knownProperty = (p) => p.startsWith('--') || g.CSS.supports(p, 'initial');

  class StylePropertyMapReadOnly {
    constructor(token = undefined) { if (token !== INTERNAL) ILLEGAL(); }
    get(property) {
      property = normalizeProperty(property);
      if (!knownProperty(property)) throw new TypeError(`Unknown property '${property}'`);
      const text = this[S].read(property);
      if (text === '' || text == null) return undefined;
      return reify(property, text, this[S])[0];
    }
    getAll(property) {
      property = normalizeProperty(property);
      if (!knownProperty(property)) throw new TypeError(`Unknown property '${property}'`);
      const text = this[S].read(property);
      if (text === '' || text == null) return [];
      return reify(property, text, this[S]);
    }
    has(property) {
      property = normalizeProperty(property);
      if (!knownProperty(property)) throw new TypeError(`Unknown property '${property}'`);
      const text = this[S].read(property);
      return !(text === '' || text == null);
    }
    get size() { return this[S].names().length; }
    *entries() { for (const p of this[S].names()) yield [p, this.getAll(p)]; }
    *keys() { for (const p of this[S].names()) yield p; }
    *values() { for (const p of this[S].names()) yield this.getAll(p); }
    forEach(cb, thisArg) { for (const [k, v] of this.entries()) cb.call(thisArg, v, k, this); }
    [Symbol.iterator]() { return this.entries(); }
  }
  tag(StylePropertyMapReadOnly, 'StylePropertyMapReadOnly');

  // Substitutions and CSS-wide keywords describe the whole declaration,
  // never one item in a list. A quoted or escaped name is not a function.
  function wholeDeclaration(text) {
    if (!text) return false;
    if (!/[\\/(,]/.test(text)) return WIDE.has(text.trim().toLowerCase());
    let depth = 0;
    for (const token of tokenize(text)) {
      if (token.type === 'func') {
        if (['var', 'env', 'attr', 'if'].includes(token.name) || token.name.startsWith('--')) return true;
        depth++;
      } else if (token.type === '(') depth++;
      else if (token.type === ')') depth--;
      else if (!depth && token.type === 'ident' && WIDE.has(token.name.toLowerCase())) return true;
    }
    return false;
  }
  function appendBase(decl, property) {
    const current = decl.getPropertyValue(property);
    if (wholeDeclaration(current)) throw new TypeError('Cannot append to a whole declaration');
    // An unresolved shorthand has no longhand serialization. A separate
    // declaration of the longhand can still override it in the block.
    const group = property.substring(0, property.indexOf('-'));
    if (['transition', 'animation', 'background', 'mask', 'font'].includes(group) &&
        wholeDeclaration(decl.getPropertyValue(group))) {
      if (current) {
        const priority = decl.getPropertyPriority(property);
        if (priority !== decl.getPropertyPriority(group)) {
          if (priority) return current;
        } else {
          for (let i = decl.length - 1; i >= 0; i--) {
            const name = decl.item(i);
            if (name === property) return current;
            if (name === group) break;
          }
        }
      }
      throw new TypeError('Cannot append to a pending shorthand');
    }
    return current;
  }

  const acceptsListItems = (property) =>
    LIST_VALUED.has(property) && property !== 'transition' && property !== 'animation';

  // CSS text of the values to set; throws TypeError when invalid.
  function valuesText(property, values, append = false) {
    if (!values.length) throw new TypeError('No value to set');
    if (values.length > 1 && !acceptsListItems(property) && !property.startsWith('--')) throw new TypeError(`'${property}' is not list-valued`);
    const list = append || (values.length > 1 && !property.startsWith('--'));
    const texts = values.map((v) => {
      if (list && v instanceof CSSUnparsedValue) throw new TypeError('An unparsed value cannot be a list item');
      if (typeof v === 'string') {
        if (property.startsWith('--')) return v;
        return parseValue(property, v, true).map(String).join(', ');
      }
      if (!(v instanceof CSSStyleValue)) throw new TypeError('Not a CSSStyleValue or string');
      if (property.startsWith('--')) {
        if (!(v instanceof CSSUnparsedValue)) throw new TypeError('Custom properties take CSSUnparsedValue');
        return String(v);
      }
      if (v instanceof CSSStyleValue && v.constructor === CSSStyleValue || v instanceof CSSImageValue) {
        if (v[S].property !== property) throw new TypeError('The value belongs to another property');
        return v[S].text;
      }
      if (v instanceof CSSTransformValue && property !== 'transform' && property !== '-webkit-transform') {
        throw new TypeError('This property does not take a transform');
      }
      if (v instanceof CSSNumericValue && !acceptsNumeric(property, v)) {
        throw new TypeError('Incompatible numeric value for ' + property);
      }
      let text = String(v);
      if (v instanceof CSSUnitValue && v.value < 0 && GRID_TRACKS.has(property)) text = 'calc(' + text + ')';
      if (v instanceof CSSUnparsedValue) return text;
      if (v instanceof CSSKeywordValue) {
        // The value of a keyword is one identifier, not CSS source.
        if (property === 'paint-order' && !/^[a-z-]+$/i.test(text))
          throw new TypeError('Expected one paint keyword');
        if (WIDE.has(text.toLowerCase()) || g.CSS.supports(property, text)) return text;
        throw new TypeError(`'${text}' is not a valid value for '${property}'`);
      }
      if (!N.cssomTypedValid(property, text)) {
        // Out-of-range numeric values are wrapped in calc().
        const wrapped = v instanceof CSSUnitValue ? `calc(${text})` : null;
        if (wrapped && N.cssomTypedValid(property, wrapped)) text = wrapped;
        else throw new TypeError(`'${text}' is not a valid value for '${property}'`);
      }
      return text;
    });
    const text = texts.join(', ');
    if (list && wholeDeclaration(text)) throw new TypeError('Expected list items');
    return text;
  }

  class StylePropertyMap extends StylePropertyMapReadOnly {
    set(property, ...values) {
      property = normalizeProperty(property);
      if (!knownProperty(property)) throw new TypeError(`Unknown property '${property}'`);
      const text = valuesText(property, values);
      // A typed percentage retains its unit. Parsing CSS text instead
      // produces a numeric alpha, even for the same percentage.
      const typedPercentage = N.isAlphaProperty(property) && values[0] instanceof CSSUnitValue && values[0].unit === 'percent';
      const typedKeyword = property === 'paint-order' && values[0] instanceof CSSKeywordValue &&
        !WIDE.has(text.toLowerCase()) && text.toLowerCase() !== 'normal';
      this[S].write(property, typedKeyword ? text.toLowerCase() : text, typedPercentage || typedKeyword);
    }
    append(property, ...values) {
      property = normalizeProperty(property);
      if (!knownProperty(property)) throw new TypeError(`Unknown property '${property}'`);
      if (!acceptsListItems(property))
        throw new TypeError('Expected a list-valued longhand');
      if (!values.length) return;
      const current = this[S].read(property, true);
      const text = valuesText(property, values, true);
      this[S].write(property, current ? `${current}, ${text}` : text);
    }
    delete(property) {
      property = normalizeProperty(property);
      if (!knownProperty(property)) throw new TypeError(`Unknown property '${property}'`);
      this[S].write(property, '');
    }
    clear() { this[S].clear(); }
  }
  tag(StylePropertyMap, 'StylePropertyMap');

  // A map over a CSSStyleDeclaration (inline or rule style).
  function declarationMap(getDecl) {
    const map = new StylePropertyMap(INTERNAL);
    map[S] = {
      read: (p, append) => append ? appendBase(getDecl(), p) : getDecl().getPropertyValue(p),
      paintKeyword: () => N.hasPaintKeyword(getDecl()),
      write: (p, text, typed) => {
        const d = getDecl();
        if (typed) N.writeTypedValue(d, p, text);
        else if (text) d.setProperty(p, text);
        else d.removeProperty(p);
      },
      names: () => {
        const d = getDecl();
        const names = new Set();
        for (let i = 0; i < d.length; i++) names.add(d.item(i));
        return [...names];
      },
      clear: () => { getDecl().cssText = ''; },
    };
    return map;
  }

  // The accessors and factories lazy.js installs eagerly call these.
  const maps = new WeakMap();
  const declarationMapOf = (owner) => {
    let m = maps.get(owner);
    if (!m) {
      m = declarationMap(() => owner.style);
      maps.set(owner, m);
    }
    return m;
  };
  defineProperty(exports, '__hooks', { value: {
    // Element.attributeStyleMap, CSSStyleRule.styleMap
    styleMap: declarationMapOf,
    // Element.computedStyleMap()
    computedStyleMap(el) {
      const map = new StylePropertyMapReadOnly(INTERNAL);
      map[S] = {
        computed: true,
        paintKeyword: (text) => N.hasPaintKeyword(el.style) && el.style.getPropertyValue('paint-order') === text,
        // (Properties without a computed serialization fall back to the
        // declared value.)
        // (currentcolor stays a keyword for the SVG color properties, which
        // getComputedStyle resolves.)
        read: (p) => (p !== 'color' && /-color$/.test(p) && /^\s*currentcolor\s*$/i.test(el.style.getPropertyValue(p)) ? 'currentcolor' : '') || N.computedValue(el, p, true) || el.style.getPropertyValue(p),
        names: () => {
          const cs = g.getComputedStyle(el);
          const names = [];
          for (let i = 0; i < cs.length; i++) names.push(cs.item ? cs.item(i) : cs[i]);
          // Standard properties, then prefixed, then custom ones, each in
          // UTF-16 code unit order (as Chrome sorts them).
          const rank = (n) => (n.startsWith('--') ? 2 : n.startsWith('-') ? 1 : 0);
          return names.sort((a, b) => rank(a) - rank(b) || (a === b ? 0 : a < b ? -1 : 1));
        },
      };
      return map;
    },
    // CSS.<unit>(value)
    unit: (name, value) => new CSSUnitValue(value, name.toLowerCase()),
  } });

  // Value iterators are the Array ones (Web IDL iterable<T>).
  for (const C of [CSSUnparsedValue, CSSNumericArray, CSSTransformValue]) {
    for (const k of ['entries', 'keys', 'values', 'forEach']) {
      defineProperty(C.prototype, k, { value: Array.prototype[k], writable: true, enumerable: true, configurable: true });
    }
    defineProperty(C.prototype, Symbol.iterator, { value: Array.prototype.values, writable: true, configurable: true });
  }
  defineProperty(StylePropertyMapReadOnly.prototype.forEach, 'length', { value: 1 });
  for (const k of ['entries', 'keys', 'values', 'forEach']) {
    defineProperty(StylePropertyMapReadOnly.prototype, k, { enumerable: true });
  }
  defineProperty(StylePropertyMapReadOnly.prototype, Symbol.iterator,
    { value: StylePropertyMapReadOnly.prototype.entries, writable: true, configurable: true });

  define('CSSStyleValue', CSSStyleValue);
  define('CSSNumericValue', CSSNumericValue);
  define('CSSUnitValue', CSSUnitValue);
  define('CSSMathValue', CSSMathValue);
  define('CSSMathSum', CSSMathSum);
  define('CSSMathProduct', CSSMathProduct);
  define('CSSMathNegate', CSSMathNegate);
  define('CSSMathInvert', CSSMathInvert);
  define('CSSMathMin', CSSMathMin);
  define('CSSMathMax', CSSMathMax);
  define('CSSMathClamp', CSSMathClamp);
  define('CSSNumericArray', CSSNumericArray);
  define('CSSKeywordValue', CSSKeywordValue);
  for (const [n, C] of Object.entries({ CSSColorValue, CSSRGB, CSSHSL, CSSHWB, CSSLab, CSSLCH, CSSOKLab, CSSOKLCH, CSSColor })) define(n, C);
  define('CSSUnparsedValue', CSSUnparsedValue);
  define('CSSVariableReferenceValue', CSSVariableReferenceValue);
  define('CSSImageValue', CSSImageValue);
  define('CSSTransformValue', CSSTransformValue);
  define('CSSTransformComponent', CSSTransformComponent);
  define('CSSTranslate', CSSTranslate);
  define('CSSRotate', CSSRotate);
  define('CSSScale', CSSScale);
  define('CSSSkew', CSSSkew);
  define('CSSSkewX', CSSSkewX);
  define('CSSSkewY', CSSSkewY);
  define('CSSPerspective', CSSPerspective);
  define('CSSMatrixComponent', CSSMatrixComponent);
  define('StylePropertyMapReadOnly', StylePropertyMapReadOnly);
  define('StylePropertyMap', StylePropertyMap);
})
