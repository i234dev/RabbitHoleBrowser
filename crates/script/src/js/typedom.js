// CSS Typed OM (https://drafts.css-houdini.org/css-typed-om-1/): style
// values as objects (CSSUnitValue, the CSSMath* trees, keywords, unparsed
// values with var() references, transforms), the CSS.<unit>() factories
// and the StylePropertyMap views of inline (`attributeStyleMap`), rule
// (`styleMap`) and computed (`computedStyleMap()`) styles.
//
// Values are reified from, and written back as, CSS text: the style
// engine and CSSOM remain the source of truth.
(function () {
  'use strict';
  const g = globalThis;
  const N = g.__rhNative;
  const define = (name, value) => Object.defineProperty(g, name, { value, writable: true, configurable: true });
  const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const syntaxError = (msg) => new DOMException(msg, 'SyntaxError');
  const S = Symbol('typedom');
  const INTERNAL = Symbol('internal');

  // ------------------------------------------------------------ units

  const BASE = ['length', 'angle', 'time', 'frequency', 'resolution', 'flex', 'percent'];
  const UNITS = {};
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
    add(...values) {
      values = values.map(rectify);
      const all = [this, ...values];
      if (all.every((v) => v instanceof CSSUnitValue) && all.every((v) => v.unit === this.unit)) {
        return new CSSUnitValue(all.reduce((s, v) => s + v.value, 0), this.unit);
      }
      const items = this instanceof CSSMathSum ? [...this.values] : [this];
      return new CSSMathSum(...items, ...values);
    }
    sub(...values) { return this.add(...values.map((v) => negate(rectify(v)))); }
    mul(...values) {
      values = values.map(rectify);
      const all = [this, ...values];
      if (all.every((v) => v instanceof CSSUnitValue)) {
        const units = all.filter((v) => v.unit !== 'number');
        if (units.length <= 1) {
          return new CSSUnitValue(all.reduce((p, v) => p * v.value, 1), units.length ? units[0].unit : 'number');
        }
      }
      const items = this instanceof CSSMathProduct ? [...this.values] : [this];
      return new CSSMathProduct(...items, ...values);
    }
    div(...values) { return this.mul(...values.map((v) => invert(rectify(v)))); }
    min(...values) { return minmax(this, values.map(rectify), false); }
    max(...values) { return minmax(this, values.map(rectify), true); }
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

  // The value as a list of {value, unit} terms (a "sum value"), or null.
  function sumValue(v) {
    if (v instanceof CSSUnitValue) {
      const c = CANONICAL[v.unit];
      return [{ value: c ? v.value * c[1] : v.value, unit: c ? c[0] : v.unit, units: { [c ? c[0] : v.unit]: v.unit === 'number' ? 0 : 1 } }];
    }
    if (v instanceof CSSMathSum) {
      const out = [];
      for (const item of v.values) {
        const s = sumValue(item);
        if (!s) return null;
        for (const e of s) {
          const same = out.find((o) => o.unit === e.unit);
          if (same) same.value += e.value; else out.push({ ...e });
        }
      }
      return out;
    }
    if (v instanceof CSSMathNegate) {
      const s = sumValue(v.value);
      return s && s.map((e) => ({ ...e, value: -e.value }));
    }
    if (v instanceof CSSMathProduct) {
      let acc = [{ value: 1, unit: 'number' }];
      for (const item of v.values) {
        const s = sumValue(item);
        if (!s) return null;
        const next = [];
        for (const a of acc) {
          for (const b of s) {
            const units = [a.unit, b.unit].filter((u) => u !== 'number');
            if (units.length > 1) return null;
            next.push({ value: a.value * b.value, unit: units[0] || 'number' });
          }
        }
        acc = next;
      }
      return acc;
    }
    if (v instanceof CSSMathInvert) {
      const s = sumValue(v.value);
      if (!s || s.length !== 1 || s[0].unit !== 'number') return null;
      return [{ value: 1 / s[0].value, unit: 'number' }];
    }
    if (v instanceof CSSMathMin || v instanceof CSSMathMax) {
      const sums = v.values.map(sumValue);
      if (sums.some((s) => !s || s.length !== 1) || sums.some((s) => s[0].unit !== sums[0][0].unit)) return null;
      const vals = sums.map((s) => s[0].value);
      return [{ value: v instanceof CSSMathMin ? Math.min(...vals) : Math.max(...vals), unit: sums[0][0].unit }];
    }
    return null;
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
  function minmax(self, values, max) {
    const all = [self, ...values];
    if (all.every((v) => v instanceof CSSUnitValue && v.unit === self.unit)) {
      const vals = all.map((v) => v.value);
      return new CSSUnitValue(max ? Math.max(...vals) : Math.min(...vals), self.unit);
    }
    const C = max ? CSSMathMax : CSSMathMin;
    const items = self instanceof C ? [...self.values] : [self];
    return new C(...items, ...values);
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
      items.forEach((v, i) => Object.defineProperty(this, i, { value: v, enumerable: true }));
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
    if (!args.length) throw new SyntaxError(`${operator} needs at least one argument`);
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
      let s = items[0] instanceof CSSMathInvert ? '1 / ' + serializeMath(items[0].value, true, false) : serializeMath(items[0], true, false);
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
    const isIdentStart = (c) => /[A-Za-z_\u0080-￿]/.test(c) || c === '\\';
    const identAt = (j) => {
      let s = '';
      while (j < n && /[A-Za-z0-9_\-\u0080-￿]/.test(src[j])) s += src[j++];
      return [s, j];
    };
    while (i < n) {
      const c = src[i];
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
        else if (j < n && (isIdentStart(src[j]) || (src[j] === '-' && isIdentStart(src[j + 1] || '')))) {
          const [u, k] = identAt(j);
          unit = u;
          j = k;
        }
        out.push({ type: 'num', value: Number(numMatch[0]), unit, text: src.slice(i, j) });
        i = j;
        continue;
      }
      if (isIdentStart(c) || (c === '-' && (isIdentStart(src[i + 1] || '') || src[i + 1] === '-'))) {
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
      out.push({ type: 'delim', text: c });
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
    try { return terms.length === 1 ? terms[0] : new CSSMathSum(...terms); } catch (e) { return null; }
  }
  function parseProduct(tokens, pos) {
    let first = parseUnit(tokens, pos);
    if (!first) return null;
    const factors = [first];
    while (pos.i < tokens.length) {
      const t = tokens[pos.i];
      if (t.type !== 'delim' || (t.text !== '*' && t.text !== '/')) break;
      pos.i++;
      const next = parseUnit(tokens, pos);
      if (!next) return null;
      factors.push(t.text === '/' ? new CSSMathInvert(next) : next);
    }
    try { return factors.length === 1 ? factors[0] : new CSSMathProduct(...factors); } catch (e) { return null; }
  }
  function parseUnit(tokens, pos) {
    const t = tokens[pos.i];
    if (!t) return null;
    if (t.type === 'num') {
      pos.i++;
      const u = unitName(t.unit);
      return u === null ? null : new CSSUnitValue(t.value, u);
    }
    if (t.type === 'ident') {
      const k = t.name.toLowerCase();
      const c = { e: Math.E, pi: Math.PI, infinity: Infinity, '-infinity': -Infinity, nan: NaN }[k];
      if (c === undefined) return null;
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
    toString() { return this[S].value; }
  }
  tag(CSSKeywordValue, 'CSSKeywordValue');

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
    toString() { return this[S].members.map(String).join(''); }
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

  class CSSTransformComponent {
    constructor(token = undefined) { if (token !== INTERNAL) ILLEGAL(); }
    get is2D() { return this[S].is2D; }
    set is2D(v) { this[S].is2D = !!v; }
    toMatrix() {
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
    toString() { const { x, y, z, is2D } = this[S]; return is2D ? `translate(${x}, ${y})` : `translate3d(${x}, ${y}, ${z})`; }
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
    toString() { const { x, y, z, angle, is2D } = this[S]; return is2D ? `rotate(${angle})` : `rotate3d(${x}, ${y}, ${z}, ${angle})`; }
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
    toString() { const { x, y, z, is2D } = this[S]; return is2D ? `scale(${x}, ${y})` : `scale3d(${x}, ${y}, ${z})`; }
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
    toString() { const { ax, ay } = this[S]; return ay instanceof CSSUnitValue && ay.value === 0 ? `skew(${ax})` : `skew(${ax}, ${ay})`; }
  }
  tag(CSSSkew, 'CSSSkew');
  class CSSSkewX extends CSSTransformComponent {
    constructor(ax) { super(INTERNAL); if (!isAngle(ax)) throw new TypeError('CSSSkewX needs an angle'); this[S] = { ax, is2D: true }; }
    get ax() { return this[S].ax; } set ax(v) { if (!isAngle(v)) throw new TypeError('Not an angle'); this[S].ax = v; }
    get is2D() { return true; } set is2D(v) {}
    toString() { return `skewX(${this[S].ax})`; }
  }
  tag(CSSSkewX, 'CSSSkewX');
  class CSSSkewY extends CSSTransformComponent {
    constructor(ay) { super(INTERNAL); if (!isAngle(ay)) throw new TypeError('CSSSkewY needs an angle'); this[S] = { ay, is2D: true }; }
    get ay() { return this[S].ay; } set ay(v) { if (!isAngle(v)) throw new TypeError('Not an angle'); this[S].ay = v; }
    get is2D() { return true; } set is2D(v) {}
    toString() { return `skewY(${this[S].ay})`; }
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
    set length(v) { if (!(v instanceof CSSKeywordValue) && !isLength(v)) throw new TypeError('Not a length'); this[S].length = v; }
    get is2D() { return false; } set is2D(v) {}
    toString() { return `perspective(${this[S].length})`; }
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
    toMatrix() { return DOMMatrix.fromMatrix ? DOMMatrix.fromMatrix(this[S].matrix) : this[S].matrix; }
    toString() {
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
      list.forEach((v, i) => Object.defineProperty(this, i, { get: () => this[S].list[i], set: (x) => { this[S].list[i] = x; }, enumerable: true, configurable: true }));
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

  const splitTopLevel = (text, sep) => {
    const out = [];
    let depth = 0, start = 0, quote = null;
    for (let i = 0; i < text.length; i++) {
      const c = text[i];
      if (quote) { if (c === '\\') i++; else if (c === quote) quote = null; continue; }
      if (c === '"' || c === "'") quote = c;
      else if (c === '(') depth++;
      else if (c === ')') depth--;
      else if (c === sep && depth === 0) { out.push(text.slice(start, i)); start = i + 1; }
    }
    out.push(text.slice(start));
    return out.map((s) => s.trim());
  };

  // One value of `property` as a typed value.
  function reifyOne(property, text) {
    text = text.trim();
    if (property.startsWith('--')) return reifyCustom(property, text);
    if (/var\(/i.test(text)) return unparsedFrom(text);
    if (WIDE.has(text.toLowerCase())) return new CSSKeywordValue(text.toLowerCase());
    const tokens = tokenize(text).filter((t) => t.type !== 'ws');
    if (tokens.length === 1 && tokens[0].type === 'ident') return new CSSKeywordValue(tokens[0].name);
    const numeric = parseNumeric(tokens);
    if (numeric) return numeric;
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
  // A custom property's value: typed as its registered syntax when that
  // is a single type, else unparsed.
  function reifyCustom(property, text) {
    const syntax = N.cssomRegisteredSyntax(property);
    if (!syntax || /var\(/i.test(text)) return unparsedFrom(text);
    const tokens = tokenize(text).filter((t) => t.type !== 'ws');
    switch (syntax) {
      case '<length>': case '<number>': case '<percentage>': case '<length-percentage>': case '<angle>':
      case '<time>': case '<resolution>': case '<integer>':
        return parseNumeric(tokens) || unparsedFrom(text);
      case '<custom-ident>':
        return tokens.length === 1 && tokens[0].type === 'ident' ? new CSSKeywordValue(tokens[0].name) : unparsedFrom(text);
      case '<transform-function>': case '<transform-list>':
        return transformFrom(text) || unparsedFrom(text);
      case '<image>': case '<url>':
        if (/^url\(/i.test(text)) {
          const v = new CSSImageValue(INTERNAL);
          v[S] = { text, property };
          return v;
        }
        return opaque(text, property);
      case '<color>': case '<string>':
        return opaque(text, property);
      default:
        return unparsedFrom(text);
    }
  }

  function reify(property, text) {
    if (LIST_VALUED.has(property) && !/var\(/i.test(text)) return splitTopLevel(text, ',').map((t) => reifyOne(property, t));
    return [reifyOne(property, text)];
  }

  function parseValue(property, cssText, all) {
    property = String(property);
    if (!property.startsWith('--')) property = property.toLowerCase();
    cssText = String(cssText).trim();
    if (!property.startsWith('--') && !g.CSS.supports(property, 'initial')) throw new TypeError(`Unknown property '${property}'`);
    if (!property.startsWith('--') && !g.CSS.supports(property, cssText)) throw new TypeError(`'${cssText}' is not a valid value for '${property}'`);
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
      return reify(property, text)[0];
    }
    getAll(property) {
      property = normalizeProperty(property);
      if (!knownProperty(property)) throw new TypeError(`Unknown property '${property}'`);
      const text = this[S].read(property);
      if (text === '' || text == null) return [];
      return reify(property, text);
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

  // CSS text of the values to set; throws TypeError when invalid.
  function valuesText(property, values) {
    if (!values.length) throw new TypeError('No value to set');
    if (values.length > 1 && !LIST_VALUED.has(property) && !property.startsWith('--')) throw new TypeError(`'${property}' is not list-valued`);
    const texts = values.map((v) => {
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
      let text = String(v);
      if (v instanceof CSSUnparsedValue) return text;
      if (v instanceof CSSKeywordValue) {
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
    return texts.join(', ');
  }

  class StylePropertyMap extends StylePropertyMapReadOnly {
    set(property, ...values) {
      property = normalizeProperty(property);
      if (!knownProperty(property)) throw new TypeError(`Unknown property '${property}'`);
      this[S].write(property, valuesText(property, values));
    }
    append(property, ...values) {
      property = normalizeProperty(property);
      if (!knownProperty(property)) throw new TypeError(`Unknown property '${property}'`);
      if (!LIST_VALUED.has(property)) throw new TypeError(`'${property}' is not list-valued`);
      if (!values.length) return;
      const current = this[S].read(property);
      const text = valuesText(property, values);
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
      read: (p) => getDecl().getPropertyValue(p),
      write: (p, text) => { if (text) getDecl().setProperty(p, text); else getDecl().removeProperty(p); },
      names: () => {
        const d = getDecl();
        const names = new Set();
        for (let i = 0; i < d.length; i++) names.add(d.item(i));
        return [...names].sort((a, b) => (a.startsWith('--') - b.startsWith('--')) || (a < b ? -1 : a > b ? 1 : 0));
      },
      clear: () => { getDecl().cssText = ''; },
    };
    return map;
  }

  const maps = new WeakMap();
  const elementProto = g.Element && g.Element.prototype;
  if (elementProto) {
    Object.defineProperty(elementProto, 'attributeStyleMap', {
      get() {
        let m = maps.get(this);
        if (!m) {
          const el = this;
          m = declarationMap(() => el.style);
          maps.set(this, m);
        }
        return m;
      },
      configurable: true,
      enumerable: true,
    });
    Object.defineProperty(elementProto, 'computedStyleMap', {
      value: function computedStyleMap() {
        const el = this;
        const map = new StylePropertyMapReadOnly(INTERNAL);
        map[S] = {
          // (Properties without a computed serialization fall back to the
          // declared value.)
          // (currentcolor stays a keyword for the SVG color properties, which
          // getComputedStyle resolves.)
          read: (p) => (['stop-color', 'flood-color', 'lighting-color'].includes(p) && /^\s*currentcolor\s*$/i.test(el.style.getPropertyValue(p)) ? 'currentcolor' : '') || g.getComputedStyle(el).getPropertyValue(p) || el.style.getPropertyValue(p),
          names: () => {
            const cs = g.getComputedStyle(el);
            const names = [];
            for (let i = 0; i < cs.length; i++) names.push(cs.item ? cs.item(i) : cs[i]);
            return names;
          },
        };
        return map;
      },
      writable: true,
      configurable: true,
    });
  }
  if (g.CSSStyleRule) {
    Object.defineProperty(g.CSSStyleRule.prototype, 'styleMap', {
      get() {
        let m = maps.get(this);
        if (!m) {
          const rule = this;
          m = declarationMap(() => rule.style);
          maps.set(this, m);
        }
        return m;
      },
      configurable: true,
      enumerable: true,
    });
  }

  // ------------------------------------------------------------ factories

  if (g.CSS) {
    const factory = (unit) => function (value) { return new CSSUnitValue(value, unit); };
    for (const u of ['number', 'percent', ...Object.keys(UNITS).filter((u) => u !== 'number' && u !== 'percent')]) {
      const name = { q: 'Q', hz: 'Hz', khz: 'kHz' }[u] || u;
      Object.defineProperty(g.CSS, name, { value: factory(u), writable: true, configurable: true, enumerable: true });
    }
  }

  // Value iterators are the Array ones (Web IDL iterable<T>).
  for (const C of [CSSUnparsedValue, CSSNumericArray, CSSTransformValue]) {
    for (const k of ['entries', 'keys', 'values', 'forEach']) {
      Object.defineProperty(C.prototype, k, { value: Array.prototype[k], writable: true, enumerable: true, configurable: true });
    }
    Object.defineProperty(C.prototype, Symbol.iterator, { value: Array.prototype.values, writable: true, configurable: true });
  }
  Object.defineProperty(StylePropertyMapReadOnly.prototype.forEach, 'length', { value: 1 });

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
})();
