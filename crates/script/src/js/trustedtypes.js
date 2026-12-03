// Trusted Types: TrustedHTML, TrustedScript, TrustedScriptURL,
// TrustedHTMLParserOptions, policies and the policy factory, and the
// enforcement algorithms the injection sinks call ("get Trusted Type
// compliant string / input / parser options / attribute value") with
// their Content Security Policy checks and violation reports.
// Loaded lazily (lazy.js): platform.js forwards the sinks here only once
// the CSP list requires Trusted Types or a trusted value exists.
(function (bindings, exports) {
  'use strict';
  const { g, N, defineProperty } = bindings;
  const define = (name, value) => defineProperty(exports, name, { value, writable: true, configurable: true });
  const HTML_NS = 'http://www.w3.org/1999/xhtml', SVG_NS = 'http://www.w3.org/2000/svg', MATHML_NS = 'http://www.w3.org/1998/Math/MathML', XLINK_NS = 'http://www.w3.org/1999/xlink';
  const DATA = Symbol('trusted data');
  const OPTIONS = N.ttParserOptionsBrand;
  const illegal = () => { throw new TypeError('Illegal constructor'); };
  const isObject = (v) => v !== null && (typeof v === 'object' || typeof v === 'function');
  const str = (v) => { if (typeof v === 'symbol') throw new TypeError('Cannot convert a Symbol value to a string'); return String(v); };
  const usv = (v) => { const s = str(v); return s.toWellFormed ? s.toWellFormed() : s; };

  // ------------------------------------------------------ trusted values
  function trustedClass(name) {
    const C = {
      [name]: class {
        constructor() { illegal(); }
        toString() { return data(this, name, 'toString'); }
        toJSON() { return data(this, name, 'toJSON'); }
        static fromLiteral(templateStringsArray) {
          // A template strings array without substitutions (frozen, with
          // a frozen raw array).
          const t = templateStringsArray;
          if (!Array.isArray(t) || !Object.isFrozen(t) || !Object.prototype.hasOwnProperty.call(t, 'raw') || !Array.isArray(t.raw) || !Object.isFrozen(t.raw) || t.length !== 1 || t.raw.length !== 1) {
            throw new TypeError(`Failed to execute 'fromLiteral' on '${name}': The argument is not a template literal without substitutions.`);
          }
          return make(C, t[0]);
        }
      },
    }[name];
    defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
    return C;
  }
  function data(o, name, method) {
    const d = isObject(o) ? o[DATA] : undefined;
    if (!d || d.type !== name) throw new TypeError(`Failed to execute '${method}' on '${name}': Illegal invocation`);
    return d.value;
  }
  const TrustedHTML = trustedClass('TrustedHTML');
  const TrustedScript = trustedClass('TrustedScript');
  const TrustedScriptURL = trustedClass('TrustedScriptURL');
  const TYPES = { TrustedHTML, TrustedScript, TrustedScriptURL };
  function make(C, value) {
    const o = Object.create(C.prototype);
    defineProperty(o, DATA, { value: { type: C.name, value } });
    return o;
  }
  const isType = (v, name) => isObject(v) && Object.prototype.hasOwnProperty.call(v, DATA) && v[DATA].type === name;

  class TrustedHTMLParserOptions { constructor() { illegal(); } }
  defineProperty(TrustedHTMLParserOptions.prototype, Symbol.toStringTag, { value: 'TrustedHTMLParserOptions', configurable: true });
  // The options a sink parses with: { sanitizer?, runScripts }.
  function makeParserOptions(sanitizer, runScripts) {
    const o = Object.create(TrustedHTMLParserOptions.prototype);
    const options = sanitizer ? { sanitizer, runScripts } : { runScripts };
    defineProperty(o, OPTIONS, { value: () => Object.assign({}, options) });
    return o;
  }
  const isParserOptions = (v) => isObject(v) && Object.prototype.hasOwnProperty.call(v, OPTIONS);

  // ----------------------------------------------------- CSP integration
  const hasKeyword = (values, keyword) => values.some((v) => v.toLowerCase() === keyword);
  const requiresScript = (p) => { const d = p.directives['require-trusted-types-for']; return !!d && hasKeyword(d, "'script'"); };
  // "Should sink type mismatch violation be blocked by Content Security
  // Policy?": reports a violation per requiring policy.
  function sinkMismatchBlocked(sink, source) {
    let sample = source;
    if (sink === 'Function') {
      for (const prefix of ['function anonymous', 'async function anonymous', 'function* anonymous', 'async function* anonymous']) {
        if (sample.startsWith(prefix)) { sample = sample.slice(prefix.length); break; }
      }
    }
    let blocked = false;
    for (const p of N.cspList()) {
      if (!requiresScript(p)) continue;
      N.cspReport('require-trusted-types-for', 'trusted-types-sink', `${sink}|${sample.slice(0, 40)}`, p.reportOnly, p.policy);
      if (!p.reportOnly) blocked = true;
    }
    return blocked;
  }
  // "Should Trusted Type policy creation be blocked by Content Security
  // Policy?"
  function policyCreationBlocked(name, created) {
    let blocked = false;
    for (const p of N.cspList()) {
      const values = p.directives['trusted-types'];
      if (!values) continue;
      let violation = false;
      if (values.length > 0 && values.every((v) => v.toLowerCase() === "'none'")) violation = true;
      if (created.includes(name) && !hasKeyword(values, "'allow-duplicates'")) violation = true;
      if (!values.includes(name) && !values.includes('*')) violation = true;
      if (!violation) continue;
      N.cspReport('trusted-types', 'trusted-types-policy', name.slice(0, 40), p.reportOnly, p.policy);
      if (!p.reportOnly) blocked = true;
    }
    return blocked;
  }

  // ------------------------------------------------------------- policies
  const FUNCTIONS = { TrustedHTML: 'createHTML', TrustedScript: 'createScript', TrustedScriptURL: 'createScriptURL', TrustedHTMLParserOptions: 'createParserOptions' };
  const POLICY = Symbol('policy');
  class TrustedTypePolicy {
    constructor() { illegal(); }
    get name() { return policyState(this, 'name').name; }
    createHTML(input, ...args) { return createTrustedType(policyState(this, 'createHTML'), 'TrustedHTML', str(input), args); }
    createScript(input, ...args) { return createTrustedType(policyState(this, 'createScript'), 'TrustedScript', str(input), args); }
    createScriptURL(input, ...args) { return createTrustedType(policyState(this, 'createScriptURL'), 'TrustedScriptURL', str(input), args); }
    createParserOptions(options = {}, ...args) {
      const state = policyState(this, 'createParserOptions');
      if (options !== null && options !== undefined && !isObject(options)) throw new TypeError("Failed to execute 'createParserOptions' on 'TrustedTypePolicy': The provided value is not of type 'SetHTMLUnsafeOptions'.");
      return createTrustedType(state, 'TrustedHTMLParserOptions', options || {}, args);
    }
  }
  defineProperty(TrustedTypePolicy.prototype, Symbol.toStringTag, { value: 'TrustedTypePolicy', configurable: true });
  function policyState(o, method) {
    if (!isObject(o) || !Object.prototype.hasOwnProperty.call(o, POLICY)) throw new TypeError(`Failed to execute '${method}' on 'TrustedTypePolicy': Illegal invocation`);
    return o[POLICY];
  }
  // "Get trusted type policy value".
  function policyValue(state, typeName, value, args, throwIfMissing) {
    const fn = state.options[FUNCTIONS[typeName]];
    if (fn === undefined || fn === null) {
      if (throwIfMissing) throw new TypeError(`Failed to execute '${FUNCTIONS[typeName]}' on 'TrustedTypePolicy': Policy ${state.name}'s TrustedTypePolicyOptions did not specify a '${FUNCTIONS[typeName]}' member.`);
      return null;
    }
    if (typeName === 'TrustedHTMLParserOptions') value = callbackArgument(value);
    return fn.call(undefined, value, ...args);
  }
  // "Create a trusted type".
  function createTrustedType(state, typeName, value, args) {
    const v = policyValue(state, typeName, value, args, true);
    if (typeName === 'TrustedHTMLParserOptions') {
      if (v === null || v === undefined) throw new TypeError("Failed to execute 'createParserOptions' on 'TrustedTypePolicy': The policy's createParserOptions returned null.");
      return parserOptionsFrom(v);
    }
    const s = v === null || v === undefined ? '' : typeName === 'TrustedScriptURL' ? usv(v) : str(v);
    return make(TYPES[typeName], s);
  }
  function parserOptionsFrom(dict) {
    if (!isObject(dict)) throw new TypeError("The parser options are not of type 'SetHTMLUnsafeOptions'.");
    const runScripts = dict.runScripts === undefined ? false : !!dict.runScripts;
    return makeParserOptions(sanitizerFrom(dict), runScripts);
  }
  // "Get a sanitizer from dictionary": a new Sanitizer (or null).
  function sanitizerFrom(dict) {
    const input = dict.sanitizer;
    if (input === undefined || input === null) return null;
    const S = g.Sanitizer;
    if (isObject(input) && input instanceof S) return new S(input.get());
    return new S(input);
  }
  // "Create a parser options callback argument".
  function callbackArgument(dict) {
    const runScripts = dict.runScripts === undefined ? false : !!dict.runScripts;
    const argument = { runScripts };
    const sanitizer = sanitizerFrom(dict);
    if (sanitizer !== null) argument.sanitizer = sanitizer;
    return argument;
  }

  // -------------------------------------------------------------- factory
  const FACTORY = Symbol('factory');
  class TrustedTypePolicyFactory {
    constructor() { illegal(); }
    createPolicy(policyName, policyOptions = {}) {
      const f = factoryState(this, 'createPolicy');
      if (arguments.length < 1) throw new TypeError("Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': 1 argument required, but only 0 present.");
      const name = str(policyName);
      const options = {};
      if (policyOptions !== undefined && policyOptions !== null) {
        if (!isObject(policyOptions)) throw new TypeError("Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': The provided value is not of type 'TrustedTypePolicyOptions'.");
        for (const k of ['createHTML', 'createParserOptions', 'createScript', 'createScriptURL']) {
          const v = policyOptions[k];
          if (v === undefined) continue;
          if (typeof v !== 'function') throw new TypeError(`Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': The '${k}' property is not a function.`);
          options[k] = v;
        }
      }
      if (policyCreationBlocked(name, f.created)) throw new TypeError(`Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': Policy "${name}" disallowed.`);
      if (name === 'default' && f.defaultPolicy) throw new TypeError("Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': Policy \"default\" already exists.");
      const policy = Object.create(TrustedTypePolicy.prototype);
      defineProperty(policy, POLICY, { value: { name, options } });
      if (name === 'default') f.defaultPolicy = policy;
      f.created.push(name);
      return policy;
    }
    isHTML(value) { factoryState(this, 'isHTML'); return isType(value, 'TrustedHTML'); }
    isScript(value) { factoryState(this, 'isScript'); return isType(value, 'TrustedScript'); }
    isScriptURL(value) { factoryState(this, 'isScriptURL'); return isType(value, 'TrustedScriptURL'); }
    get emptyHTML() { factoryState(this, 'emptyHTML'); return make(TrustedHTML, ''); }
    get emptyScript() { factoryState(this, 'emptyScript'); return make(TrustedScript, ''); }
    getAttributeType(tagName, attribute, elementNs = '', attrNs = '') {
      factoryState(this, 'getAttributeType');
      if (arguments.length < 2) throw new TypeError(`Failed to execute 'getAttributeType' on 'TrustedTypePolicyFactory': 2 arguments required, but only ${arguments.length} present.`);
      const localName = str(tagName).toLowerCase();
      const attr = str(attribute).toLowerCase();
      let ens = elementNs === null ? null : str(elementNs);
      let ans = attrNs === null ? null : str(attrNs);
      if (ens === null || ens === '') ens = HTML_NS;
      if (ans === '') ans = null;
      const d = attributeData(localName, ens, attr, ans);
      return d ? d.type : null;
    }
    getPropertyType(tagName, property, elementNs = '') {
      factoryState(this, 'getPropertyType');
      if (arguments.length < 2) throw new TypeError(`Failed to execute 'getPropertyType' on 'TrustedTypePolicyFactory': 2 arguments required, but only ${arguments.length} present.`);
      const localName = str(tagName).toLowerCase();
      const prop = str(property);
      let ens = elementNs === null ? null : str(elementNs);
      if (ens === null || ens === '') ens = HTML_NS;
      if (prop === 'innerHTML' || prop === 'outerHTML') return 'TrustedHTML';
      if (ens === HTML_NS && localName === 'iframe' && prop === 'srcdoc') return 'TrustedHTML';
      if (ens === HTML_NS && localName === 'script') {
        if (prop === 'src') return 'TrustedScriptURL';
        if (prop === 'innerText' || prop === 'text' || prop === 'textContent') return 'TrustedScript';
      }
      return null;
    }
    get defaultPolicy() { return factoryState(this, 'defaultPolicy').defaultPolicy; }
  }
  defineProperty(TrustedTypePolicyFactory.prototype, Symbol.toStringTag, { value: 'TrustedTypePolicyFactory', configurable: true });
  function factoryState(o, member) {
    if (!isObject(o) || !Object.prototype.hasOwnProperty.call(o, FACTORY)) throw new TypeError(`Failed to execute '${member}' on 'TrustedTypePolicyFactory': Illegal invocation`);
    return o[FACTORY];
  }
  const factory = Object.create(TrustedTypePolicyFactory.prototype);
  defineProperty(factory, FACTORY, { value: { defaultPolicy: null, created: [] } });

  // Web IDL: operations and attributes are enumerable; fromLiteral is static.
  for (const C of [TrustedHTML, TrustedScript, TrustedScriptURL, TrustedTypePolicy, TrustedTypePolicyFactory]) {
    for (const holder of [C.prototype, C]) {
      for (const k of Object.getOwnPropertyNames(holder)) {
        if (k === 'constructor' || k === 'prototype' || k === 'length' || k === 'name') continue;
        const d = Object.getOwnPropertyDescriptor(holder, k);
        d.enumerable = true;
        defineProperty(holder, k, d);
      }
    }
  }

  // ------------------------------------------------- attribute type data
  let handlerSet;
  // The event handler content attributes this engine knows.
  function isEventHandler(name) {
    if (!handlerSet) {
      handlerSet = new Set();
      // GlobalEventHandlers, WindowEventHandlers (body, frameset) and the
      // media and SVG animation element handlers.
      for (const C of ['HTMLElement', 'SVGElement', 'MathMLElement', 'HTMLBodyElement', 'HTMLFrameSetElement', 'HTMLMediaElement', 'SVGAnimationElement']) {
        // Including inherited handlers (GlobalEventHandlers may live on
        // Element.prototype).
        for (let P = g[C] && g[C].prototype; P && P !== Object.prototype; P = Object.getPrototypeOf(P)) {
          for (const k of Object.getOwnPropertyNames(P)) if (/^on[a-z]+$/.test(k)) handlerSet.add(k);
        }
      }
    }
    return handlerSet.has(name);
  }
  // "Get Trusted Type data for attribute" (by local name and namespace).
  function attributeData(localName, elementNs, attr, attrNs) {
    if (attrNs === null && (elementNs === HTML_NS || elementNs === SVG_NS || elementNs === MATHML_NS) && isEventHandler(attr)) {
      return { type: 'TrustedScript', sink: 'Element ' + attr };
    }
    if (elementNs === HTML_NS && attrNs === null) {
      if (localName === 'iframe' && attr === 'srcdoc') return { type: 'TrustedHTML', sink: 'HTMLIFrameElement srcdoc' };
      if (localName === 'script' && attr === 'src') return { type: 'TrustedScriptURL', sink: 'HTMLScriptElement src' };
    }
    if (elementNs === SVG_NS && localName === 'script' && attr === 'href' && (attrNs === null || attrNs === XLINK_NS)) {
      return { type: 'TrustedScriptURL', sink: 'SVGScriptElement href' };
    }
    return null;
  }

  // ---------------------------------------------------------- enforcement
  const stringify = (v) => (isObject(v) && Object.prototype.hasOwnProperty.call(v, DATA) ? v[DATA].value : str(v));
  // "Get Trusted Type compliant string".
  function compliantString(typeName, input, sink) {
    if (isType(input, typeName)) return input[DATA].value;
    if (!N.ttRequired()) return stringify(input);
    const source = stringify(input);
    const policy = factory[FACTORY].defaultPolicy;
    let converted = null;
    if (policy) {
      const v = policyValue(policy[POLICY], typeName, source, [typeName, sink], false);
      if (v !== null && v !== undefined) converted = typeName === 'TrustedScriptURL' ? usv(v) : str(v);
    }
    if (converted === null) {
      if (!sinkMismatchBlocked(sink, source)) return source;
      throw new TypeError(`Failed to execute '${sink}': This document requires '${typeName}' assignment.`);
    }
    return converted;
  }
  // A SetHTMLUnsafeOptions / ParseHTMLUnsafeOptions dictionary "needs
  // vetting" if it runs scripts or has a non-empty sanitizer.
  function needsVetting(o) {
    if (!isObject(o)) return false;
    if (o.runScripts === true) return true;
    const s = o.sanitizer;
    if (s === undefined) return false;
    if (!isObject(s) || s instanceof g.Sanitizer) return true;
    return ['attributes', 'comments', 'dataAttributes', 'elements', 'javascriptURLs', 'processingInstructions', 'removeAttributes', 'removeElements', 'removeProcessingInstructions', 'replaceWithChildrenElements'].some((k) => s[k] !== undefined);
  }
  // "Get Trusted Type compliant parser options".
  function compliantParserOptions(input, throwIfMissing, sink, fromAuthor = true) {
    if (isParserOptions(input)) return input;
    if (!N.ttRequired()) return input;
    const requirePolicy = throwIfMissing || (fromAuthor && needsVetting(input));
    const policy = factory[FACTORY].defaultPolicy;
    const fn = policy && policy[POLICY].options.createParserOptions;
    const rejected = () => {
      if (!sinkMismatchBlocked(sink, '')) return input;
      throw new TypeError(`Failed to execute '${sink}': This document requires 'TrustedHTMLParserOptions'.`);
    };
    if (typeof fn !== 'function') return requirePolicy ? rejected() : input;
    const value = fn.call(undefined, callbackArgument(isObject(input) ? input : {}), 'TrustedHTMLParserOptions', sink);
    if (value === null || value === undefined) return rejected();
    return parserOptionsFrom(value);
  }
  const unwrap = (options) => (isParserOptions(options) ? options[OPTIONS]() : options);
  // "Get Trusted Type compliant input" for HTML parsing sinks: { html, options }.
  function compliantInput(input, options, sink, fromAuthor) {
    const compliant = compliantParserOptions(options, false, sink, fromAuthor);
    if (isParserOptions(compliant)) return { html: stringify(input), options: unwrap(compliant) };
    return { html: compliantString('TrustedHTML', input, sink), options: compliant };
  }

  define('TrustedHTML', TrustedHTML);
  define('TrustedScript', TrustedScript);
  define('TrustedScriptURL', TrustedScriptURL);
  define('TrustedTypePolicy', TrustedTypePolicy);
  define('TrustedTypePolicyFactory', TrustedTypePolicyFactory);
  define('TrustedHTMLParserOptions', TrustedHTMLParserOptions);
  define('trustedTypes', factory);
  // Hooks for the sinks (platform.js).
  define('ttString', compliantString);
  define('ttInput', compliantInput);
  define('ttOptions', (options, sink) => unwrap(compliantParserOptions(options, true, sink)));
  // document.write(...text): all TrustedHTML, or one compliant string.
  define('ttWrite', function (list, sink) {
    if (list.every((v) => isType(v, 'TrustedHTML'))) return list.map((v) => v[DATA].value).join('');
    return compliantString('TrustedHTML', list.map(stringify).join(''), sink);
  });
  define('ttAttribute', function (element, ns, local, value) {
    const d = attributeData(element.localName, element.namespaceURI, local, ns);
    return d ? compliantString(d.type, value, d.sink) : stringify(value);
  });
})
