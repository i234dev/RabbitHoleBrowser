// DOM Standard pieces implemented in JavaScript: DOMException constants,
// Attr / NamedNodeMap, DOMImplementation / DocumentType, CharacterData
// editing, AbstractRange / StaticRange / Range, Selection, TreeWalker /
// NodeIterator, XPath (XPathEvaluator / XPathExpression / XPathResult),
// XSLTProcessor (inert), moveBefore, MutationRecord attributes.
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
  // Nodes of every realm of the agent (same-origin frames), not only this one's.
  const nodeKind = N.nodeKind;
  const isNode = (v) => nodeKind(v) !== 0 || v instanceof g.Node;
  // A DOMException another realm's DOM method threw for this realm's API
  // (a Range of this realm acting on a frame's nodes) is this realm's: the
  // algorithm runs in the API's realm.
  const ownRealmError = (e) => (e !== null && typeof e === 'object' && !(e instanceof g.DOMException) && Object.prototype.toString.call(e) === '[object DOMException]') ? domError(e.message, e.name) : e;
  // Methods that create objects in their receiver's realm (DOM: nodes are
  // created in their node document's realm): called with a receiver of
  // another realm of the agent, run that realm's method. NO: not another.
  const NO = {};
  function inRealmOf(self, iface, name, args) {
    if (self === null || typeof self !== 'object') return NO;
    const other = N.realmGlobalOf(self);
    if (other === g) return NO;
    const C = other[iface];
    const f = C && C.prototype[name];
    return typeof f === 'function' ? Reflect.apply(f, self, args) : NO;
  }
  const define = (name, value) => Object.defineProperty(g, name, { value, writable: true, configurable: true });
  const hidden = (o, k, v) => Object.defineProperty(o, k, { value: v, writable: true, configurable: true });
  const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const S = Symbol('dom');
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const domError = (msg, name) => new g.DOMException(msg, name);
  const named = g.__rhNative.named;
  const method = (C, name, fn, force) => { if (C && (force || !Object.prototype.hasOwnProperty.call(C.prototype, name))) hidden(C.prototype, name, named(fn, name)); };
  const acc = (C, name, get, set, force) => {
    if (!C || (!force && Object.prototype.hasOwnProperty.call(C.prototype, name))) return;
    Object.defineProperty(C.prototype, name, { get: get && globalThis.__rhNative.branded(C, get, 'get', name), set: set && globalThis.__rhNative.branded(C, set, 'set', name), configurable: true, enumerable: true });
  };
  const consts = (C, map) => { for (const [k, v] of Object.entries(map)) { if (!Object.prototype.hasOwnProperty.call(C, k)) Object.defineProperty(C, k, { value: v, enumerable: true }); if (!Object.prototype.hasOwnProperty.call(C.prototype, k)) Object.defineProperty(C.prototype, k, { value: v, enumerable: true }); } };

  // ------------------------------------------------------- DOMException
  const DE = g.DOMException;
  const CODES = { IndexSizeError: 1, DOMStringSizeError: 2, HierarchyRequestError: 3, WrongDocumentError: 4, InvalidCharacterError: 5, NoDataAllowedError: 6, NoModificationAllowedError: 7, NotFoundError: 8, NotSupportedError: 9, InUseAttributeError: 10, InvalidStateError: 11, SyntaxError: 12, InvalidModificationError: 13, NamespaceError: 14, InvalidAccessError: 15, ValidationError: 16, TypeMismatchError: 17, SecurityError: 18, NetworkError: 19, AbortError: 20, URLMismatchError: 21, QuotaExceededError: 22, TimeoutError: 23, InvalidNodeTypeError: 24, DataCloneError: 25 };
  consts(DE, { INDEX_SIZE_ERR: 1, DOMSTRING_SIZE_ERR: 2, HIERARCHY_REQUEST_ERR: 3, WRONG_DOCUMENT_ERR: 4, INVALID_CHARACTER_ERR: 5, NO_DATA_ALLOWED_ERR: 6, NO_MODIFICATION_ALLOWED_ERR: 7, NOT_FOUND_ERR: 8, NOT_SUPPORTED_ERR: 9, INUSE_ATTRIBUTE_ERR: 10, INVALID_STATE_ERR: 11, SYNTAX_ERR: 12, INVALID_MODIFICATION_ERR: 13, NAMESPACE_ERR: 14, INVALID_ACCESS_ERR: 15, VALIDATION_ERR: 16, TYPE_MISMATCH_ERR: 17, SECURITY_ERR: 18, NETWORK_ERR: 19, ABORT_ERR: 20, URL_MISMATCH_ERR: 21, QUOTA_EXCEEDED_ERR: 22, TIMEOUT_ERR: 23, INVALID_NODE_TYPE_ERR: 24, DATA_CLONE_ERR: 25 });
  if (!Object.prototype.hasOwnProperty.call(DE.prototype, 'code')) {
    Object.defineProperty(DE.prototype, 'code', { get() { return CODES[this.name] || 0; }, configurable: true, enumerable: true });
  }
  // quota and requested are internal slots, which structured cloning keeps.
  const quotaSlots = new WeakMap();
  const quotaGet = WeakMap.prototype.get.bind(quotaSlots), quotaSet = WeakMap.prototype.set.bind(quotaSlots);
  class QuotaExceededError extends DE {
    constructor(message = '', options = {}) {
      super(message, 'QuotaExceededError');
      const q = options.quota, r = options.requested;
      if ((q !== undefined && q < 0) || (r !== undefined && r < 0)) throw new RangeError('quota and requested must be non-negative');
      quotaSet(this, { __proto__: null, quota: q ?? null, requested: r ?? null });
    }
    get quota() { const s = quotaGet(this); return s ? s.quota : null; }
    get requested() { const s = quotaGet(this); return s ? s.requested : null; }
  }
  const codec = g.__rhClone;
  if (codec) {
    codec.platform.push({
      __proto__: null,
      kind: 'quota',
      encode: (v) => {
        const s = quotaGet(v);
        return s ? { __proto__: null, message: `${v.message}`, quota: s.quota, requested: s.requested } : null;
      },
      decode: (d) => new QuotaExceededError(d.message, {
        __proto__: null, quota: d.quota === null ? undefined : d.quota, requested: d.requested === null ? undefined : d.requested,
      }),
    });
  }
  tag(QuotaExceededError, 'QuotaExceededError');
  define('QuotaExceededError', QuotaExceededError);

  // --------------------------------------------------- Node / NodeFilter
  consts(g.Node, { ENTITY_REFERENCE_NODE: 5, ENTITY_NODE: 6, NOTATION_NODE: 12, DOCUMENT_POSITION_DISCONNECTED: 1, DOCUMENT_POSITION_PRECEDING: 2, DOCUMENT_POSITION_FOLLOWING: 4, DOCUMENT_POSITION_CONTAINS: 8, DOCUMENT_POSITION_CONTAINED_BY: 16, DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC: 32 });
  const NF = { FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3, SHOW_ALL: 0xFFFFFFFF, SHOW_ELEMENT: 0x1, SHOW_ATTRIBUTE: 0x2, SHOW_TEXT: 0x4, SHOW_CDATA_SECTION: 0x8, SHOW_ENTITY_REFERENCE: 0x10, SHOW_ENTITY: 0x20, SHOW_PROCESSING_INSTRUCTION: 0x40, SHOW_COMMENT: 0x80, SHOW_DOCUMENT: 0x100, SHOW_DOCUMENT_TYPE: 0x200, SHOW_DOCUMENT_FRAGMENT: 0x400, SHOW_NOTATION: 0x800 };
  const NodeFilter = function NodeFilter() { ILLEGAL(); };
  for (const [k, v] of Object.entries(NF)) Object.defineProperty(NodeFilter, k, { value: v, enumerable: true });
  NodeFilter.prototype.acceptNode = function () { return 1; };
  define('NodeFilter', NodeFilter);

  // ------------------------------------------------------ CharacterData
  const CD = g.CharacterData;
  const u16 = (s) => s.length;
  method(CD, 'insertData', function (offset, data) { this.replaceData(offset, 0, data); });
  method(CD, 'deleteData', function (offset, count) { this.replaceData(offset, count, ''); });
  method(CD, 'replaceData', function (offset, count, data) {
    const d = this.data;
    offset = Number(offset) >>> 0; count = Number(count) >>> 0;
    if (offset > u16(d)) throw domError(`The offset ${offset} is greater than the node's length (${d.length}).`, 'IndexSizeError');
    this.data = d.slice(0, offset) + String(data) + d.slice(offset + count);
  });
  for (const C of [CD]) {
    acc(C, 'previousElementSibling', function () { let n = this.previousSibling; while (n && n.nodeType !== 1) n = n.previousSibling; return n; });
    acc(C, 'nextElementSibling', function () { let n = this.nextSibling; while (n && n.nodeType !== 1) n = n.nextSibling; return n; });
  }

  // ------------------------------------------------- Attr / NamedNodeMap
  const AttrC = g.Attr;
  const attrCache = new WeakMap();
  function attrNode(el, name) {
    let m = attrCache.get(el);
    if (!m) { m = new Map(); attrCache.set(el, m); }
    let a = m.get(name);
    // An Attr removed earlier (removeAttributeNode / removeAttribute) is
    // detached: an attribute set again later is a new Attr node.
    if (!a || (a[S] && a[S].el !== el)) { a = Object.create(AttrC.prototype); hidden(a, S, { el, name, value: null }); m.set(name, a); }
    return a;
  }
  const attrState = (a) => {
    if (a[S]) return a[S];
    // Attr objects created natively carry own properties.
    return { el: a.ownerElement || null, name: a.name, value: a.value };
  };
  const ownName = (a) => attrState(a).name;
  for (const k of ['name', 'value', 'localName', 'nodeName', 'nodeValue', 'textContent', 'specified', 'ownerElement']) {
    if (Object.prototype.hasOwnProperty.call(AttrC.prototype, k)) delete AttrC.prototype[k];
  }
  acc(AttrC, 'name', function () { return ownName(this); }, undefined, true);
  // Namespaced attributes: the element records each attribute's namespace
  // (null for setAttribute()); prefix and local name split the stored name.
  const attrNs = (a) => { const s = attrState(a); if (s.el) return N.attrNamespace(s.el, s.name); return s.ns ?? null; };
  acc(AttrC, 'localName', function () { const n = ownName(this); if (attrNs(this) === null) return n; const i = n.indexOf(':'); return i >= 0 ? n.slice(i + 1) : n; }, undefined, true);
  acc(AttrC, 'prefix', function () { const n = ownName(this); if (attrNs(this) === null) return null; const i = n.indexOf(':'); return i >= 0 ? n.slice(0, i) : null; }, undefined, true);
  acc(AttrC, 'namespaceURI', function () { return attrNs(this); }, undefined, true);
  acc(AttrC, 'nodeName', function () { return ownName(this); }, undefined, true);
  const attrValueGet = function () { const s = attrState(this); if (s.el) { const v = s.el.getAttribute(s.name); if (v !== null) return v; } return s.value ?? ''; };
  // The value is set by qualified name; Trusted Types check the attribute's
  // namespace and local name.
  const attrValueSet = function (v) { const s = attrState(this); v = String(v); if (s.el && s.el.hasAttribute(s.name)) N.setAttributeValue(s.el, s.name, v); else if (this[S]) this[S].value = v; };
  acc(AttrC, 'value', attrValueGet, attrValueSet, true);
  acc(AttrC, 'nodeValue', attrValueGet, attrValueSet, true);
  acc(AttrC, 'textContent', attrValueGet, attrValueSet, true);
  acc(AttrC, 'ownerElement', function () { const s = attrState(this); return s.el && s.el.hasAttribute(s.name) ? s.el : null; }, undefined, true);
  acc(AttrC, 'specified', function () { return true; }, undefined, true);
  acc(AttrC, 'nodeType', function () { return 2; }, undefined, true);
  // An attribute is its own tree root even when it has an owner element.
  for (const key of ['parentNode', 'parentElement', 'firstChild', 'lastChild', 'previousSibling', 'nextSibling']) {
    acc(AttrC, key, function () { return null; }, undefined, true);
  }
  acc(AttrC, 'isConnected', function () { return false; }, undefined, true);
  acc(AttrC, 'childNodes', function () { return Object.setPrototypeOf([], g.NodeList.prototype); }, undefined, true);
  acc(AttrC, 'ownerDocument', function () {
    const s = attrState(this);
    return s.el ? s.el.ownerDocument : s.doc ?? document;
  }, undefined, true);
  method(AttrC, 'getRootNode', function () { return this; }, true);
  if (g.Document) {
    method(g.Document, 'createAttribute', function (name) {
      const elsewhere = inRealmOf(this, 'Document', 'createAttribute', arguments);
      if (elsewhere !== NO) return elsewhere;
      name = String(name);
      if (!/^[^\0\t\n\f\r \/=>]+$/.test(name)) throw domError(`The localName provided ('${name}') contains an invalid character.`, 'InvalidCharacterError');
      const a = Object.create(AttrC.prototype);
      hidden(a, S, { el: null, doc: this, name: name.toLowerCase(), value: '' });
      return a;
    }, true);
    method(g.Document, 'createAttributeNS', function (ns, qname) {
      const elsewhere = inRealmOf(this, 'Document', 'createAttributeNS', arguments);
      if (elsewhere !== NO) return elsewhere;
      const a = Object.create(AttrC.prototype);
      hidden(a, S, { el: null, doc: this, name: String(qname), value: '' });
      return a;
    }, true);
  }
  const E = g.Element;
  method(E, 'getAttributeNode', function (name) { name = String(name).toLowerCase(); return this.hasAttribute(name) ? attrNode(this, name) : null; }, true);
  method(E, 'getAttributeNodeNS', function (ns, local) { return this.getAttributeNode(local); }, true);
  method(E, 'setAttributeNode', function (attr) {
    if (!(attr instanceof AttrC)) throw new TypeError("Failed to execute 'setAttributeNode' on 'Element': parameter 1 is not of type 'Attr'.");
    const s = attrState(attr);
    if (s.el && s.el !== this && s.el.hasAttribute(s.name)) throw domError("The node provided is an attribute node that is already an attribute of another Element; attribute nodes must be explicitly cloned.", 'InUseAttributeError');
    const old = this.hasAttribute(s.name) ? attrNode(this, s.name) : null;
    const oldValue = old ? old.value : null;
    const value = attr.value;
    this.setAttribute(s.name, value);
    if (attr[S]) { attr[S].el = this; }
    let m = attrCache.get(this); if (!m) { m = new Map(); attrCache.set(this, m); }
    if (old && old !== attr) { hidden(old, S, { el: null, doc: this.ownerDocument, name: s.name, value: oldValue }); }
    m.set(s.name, attr);
    return old === attr ? attr : old;
  }, true);
  method(E, 'setAttributeNodeNS', function (attr) { return this.setAttributeNode(attr); }, true);
  method(E, 'removeAttributeNode', function (attr) {
    const s = attrState(attr);
    if (s.el !== this || !this.hasAttribute(s.name)) throw domError("The node provided is owned by another element.", 'NotFoundError');
    const v = this.getAttribute(s.name);
    this.removeAttribute(s.name);
    if (attr[S]) { attr[S].doc = this.ownerDocument; attr[S].el = null; attr[S].value = v; }
    return attr;
  }, true);

  class NamedNodeMap {
    constructor() { ILLEGAL(); }
    get length() { return this[S].getAttributeNames().length; }
    item(i) { const n = this[S].getAttributeNames()[i]; return n === undefined ? null : attrNode(this[S], n); }
    getNamedItem(name) { return this[S].getAttributeNode(name); }
    getNamedItemNS(ns, local) { return this[S].getAttributeNodeNS(ns, local); }
    setNamedItem(attr) { return this[S].setAttributeNode(attr); }
    setNamedItemNS(attr) { return this[S].setAttributeNode(attr); }
    removeNamedItem(name) { const a = this[S].getAttributeNode(name); if (!a) throw domError(`Failed to execute 'removeNamedItem' on 'NamedNodeMap': No item with name '${name}' was found.`, 'NotFoundError'); return this[S].removeAttributeNode(a); }
    removeNamedItemNS(ns, local) { return this.removeNamedItem(local); }
    *[Symbol.iterator]() { for (const n of this[S].getAttributeNames()) yield attrNode(this[S], n); }
  }
  tag(NamedNodeMap, 'NamedNodeMap');
  define('NamedNodeMap', NamedNodeMap);
  N.registerProto('NamedNodeMap', NamedNodeMap.prototype);
  const nnmCache = new WeakMap();
  acc(E, 'attributes', function () {
    let m = nnmCache.get(this);
    if (m) return m;
    const el = this;
    const base = Object.create(NamedNodeMap.prototype);
    hidden(base, S, el);
    m = new Proxy(base, {
      get(t, k) {
        if (typeof k === 'string') {
          if (isDigits(k)) return t.item(+k) ?? undefined;
          if (!(k in t) && el.hasAttribute(k)) return attrNode(el, k.toLowerCase());
        }
        return Reflect.get(t, k, t);
      },
      has(t, k) { return isDigits(k) ? +k < el.getAttributeNames().length : k in t || (typeof k === 'string' && el.hasAttribute(k)); },
      ownKeys(t) { return el.getAttributeNames().map((_, i) => String(i)).concat(Reflect.ownKeys(t)); },
      getOwnPropertyDescriptor(t, k) {
        if (isDigits(k) && +k < el.getAttributeNames().length) return { value: t.item(+k), enumerable: true, configurable: true, writable: false };
        return Reflect.getOwnPropertyDescriptor(t, k);
      },
    });
    nnmCache.set(this, m);
    return m;
  }, undefined, true);

  // ---------------------------------------- DOMImplementation / DocumentType
  // DocumentType nodes are native (parsed `<!DOCTYPE>` and
  // createDocumentType); `document.doctype` / `compatMode` too.
  class DOMImplementation {
    constructor() { ILLEGAL(); }
    createDocumentType(name, publicId, systemId) {
      const elsewhere = inRealmOf(this, 'DOMImplementation', 'createDocumentType', arguments);
      if (elsewhere !== NO) return elsewhere;
      name = String(name);
      // DOM "valid doctype name".
      if (/[\0\t\n\f\r >]/.test(name)) throw domError(`Failed to execute 'createDocumentType' on 'DOMImplementation': The qualified name provided ('${name}') contains the invalid name-start character.`, 'InvalidCharacterError');
      return N.createDoctype(this[S], name, String(publicId), String(systemId));
    }
    createDocument(ns, qname, doctype) {
      const elsewhere = inRealmOf(this, 'DOMImplementation', 'createDocument', arguments);
      if (elsewhere !== NO) return elsewhere;
      // DOM §4.5.1: an XML document with the doctype and the element.
      if (arguments.length < 2) throw new TypeError(`Failed to execute 'createDocument' on 'DOMImplementation': 2 arguments required, but only ${arguments.length} present.`);
      const d = N.createXMLDocument(ns === null || ns === undefined ? '' : String(ns));
      Object.setPrototypeOf(d, XMLDocument.prototype);
      qname = qname === null || qname === undefined ? '' : String(qname);
      const root = qname ? d.createElementNS(ns, qname) : null;
      if (doctype) d.appendChild(doctype);
      if (root) d.appendChild(root);
      return d;
    }
    createHTMLDocument(title) {
      const elsewhere = inRealmOf(this, 'DOMImplementation', 'createHTMLDocument', arguments);
      if (elsewhere !== NO) return elsewhere;
      const d = new g.DOMParser().parseFromString('<!doctype html><html><head></head><body></body></html>', 'text/html');
      if (title !== undefined) { const t = d.createElement('title'); t.textContent = String(title); d.head.appendChild(t); }
      return d;
    }
    hasFeature() { return true; }
  }
  tag(DOMImplementation, 'DOMImplementation');
  define('DOMImplementation', DOMImplementation);
  const impls = new WeakMap();
  acc(g.Document, 'implementation', function () { let i = impls.get(this); if (!i) { i = Object.create(DOMImplementation.prototype); hidden(i, S, this); impls.set(this, i); } return i; }, undefined, true);
  class XMLDocument extends g.Document { constructor() { super(); ILLEGAL(); } }
  Object.setPrototypeOf(XMLDocument.prototype, g.Document.prototype);
  tag(XMLDocument, 'XMLDocument');
  define('XMLDocument', XMLDocument);
  // HTMLDocument is the Document interface object (DOM §4.5 legacy alias).
  define('HTMLDocument', g.Document);
  if (g.ProcessingInstruction) {
    acc(g.ProcessingInstruction, 'target', function () { return this.nodeName; });
    // Processing instruction attributes (declarative partial updates): the
    // data read as `name="value"` pairs (any malformed pair: none at all);
    // changing them rewrites the data.
    const PI_ENT = { amp: '&', quot: '"', lt: '<', gt: '>', apos: "'", nbsp: ' ' };
    const piParse = (data) => {
      const out = [];
      let i = 0;
      const ws = (c) => c === ' ' || c === '\t' || c === '\n' || c === '\r' || c === '\f';
      while (i < data.length) {
        while (i < data.length && ws(data[i])) i++;
        if (i >= data.length) break;
        let j = i;
        while (j < data.length && data[j] !== '=' && !ws(data[j])) j++;
        const name = data.slice(i, j);
        if (!name || data[j] !== '=' || (data[j + 1] !== '"' && data[j + 1] !== "'")) return [];
        const q = data[j + 1];
        const end = data.indexOf(q, j + 2);
        if (end < 0) return [];
        const raw = data.slice(j + 2, end);
        out.push([name, raw.replace(/&(#x[0-9a-fA-F]+|#[0-9]+|[a-zA-Z]+);/g, (m, e) => e[0] === '#' ? String.fromCodePoint(e[1] === 'x' ? parseInt(e.slice(2), 16) : parseInt(e.slice(1), 10)) : (PI_ENT[e] ?? m))]);
        i = end + 1;
        if (i < data.length && !ws(data[i])) return [];
      }
      return out;
    };
    const piEscape = (v) => String(v).replace(/&/g, '&amp;').replace(/ /g, '&nbsp;').replace(/"/g, '&quot;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
    const piWrite = (pi, attrs) => { pi.data = attrs.map(([n, v]) => `${n}="${piEscape(v)}"`).join(' '); };
    const piName = (name) => {
      const n = String(name);
      if (n === '' || /[\s\0\/>="'<]/.test(n)) throw domError(`Failed to execute on 'ProcessingInstruction': '${n}' is not a valid attribute name.`, 'InvalidCharacterError');
      return n;
    };
    const P = g.ProcessingInstruction;
    method(P, 'getAttribute', function (name) { const e = piParse(this.data).find(([n]) => n === String(name)); return e ? e[1] : null; });
    method(P, 'getAttributeNames', function () { return piParse(this.data).map(([n]) => n); });
    method(P, 'hasAttribute', function (name) { return piParse(this.data).some(([n]) => n === String(name)); });
    method(P, 'hasAttributes', function () { return piParse(this.data).length > 0; });
    method(P, 'removeAttribute', function (name) {
      const attrs = piParse(this.data);
      const i = attrs.findIndex(([n]) => n === String(name));
      if (i >= 0) { attrs.splice(i, 1); piWrite(this, attrs); }
    });
    method(P, 'setAttribute', function (name, value) {
      const n = piName(name);
      const attrs = piParse(this.data);
      const e = attrs.find(([k]) => k === n);
      if (e) e[1] = String(value); else attrs.push([n, String(value)]);
      piWrite(this, attrs);
    });
    method(P, 'toggleAttribute', function (name, force) {
      const n = piName(name);
      const attrs = piParse(this.data);
      const i = attrs.findIndex(([k]) => k === n);
      if (i >= 0) {
        if (force === true) return true;
        attrs.splice(i, 1);
        piWrite(this, attrs);
        return false;
      }
      if (force === false) return false;
      attrs.push([n, '']);
      piWrite(this, attrs);
      return true;
    });
  }

  // MutationRecord: natively built records carry own values.
  for (const [k, v] of Object.entries({ type: '', target: null, addedNodes: null, removedNodes: null, previousSibling: null, nextSibling: null, attributeName: null, attributeNamespace: null, oldValue: null })) {
    acc(g.MutationRecord, k, function () { return v; });
  }
  acc(g.AbortController, 'signal', function () { return null; });

  // ------------------------------------------------------------- ranges
  // WebIDL unsigned conversions use ToNumber, which rejects BigInt (the
  // Number() constructor would accept it). Bitwise conversion also handles
  // non-finite values, truncation and modulo 2^32.
  const rangeUnsignedLong = (value) => +value >>> 0;
  function rangeArguments(args, required, method) {
    if (args.length < required) throw new TypeError(`Failed to execute '${method}' on 'Range': ${required} arguments required, but only ${args.length} present.`);
  }
  function rangeNode(node) {
    if (!isNode(node)) throw new TypeError("parameter 1 is not of type 'Node'.");
    return node;
  }
  const index = (n) => { let i = 0; while ((n = n.previousSibling)) i++; return i; };
  const nodeLength = (n) => (n.nodeType === 10 ? 0 : n.nodeType === 3 || n.nodeType === 8 || n.nodeType === 7 || n.nodeType === 4 ? n.data.length : n.childNodes.length);
  const rootOf = (n) => { while (n.parentNode) n = n.parentNode; return n; };
  const isAncestor = (a, b) => { for (let n = b.parentNode; n; n = n.parentNode) if (n === a) return true; return false; };
  const isInclusiveAncestor = (a, b) => a === b || isAncestor(a, b);
  // Compare boundary points (node, offset): -1 before, 0 equal, 1 after.
  function comparePoints(nA, oA, nB, oB) {
    if (nA === nB) return oA === oB ? 0 : oA < oB ? -1 : 1;
    const pos = nB.compareDocumentPosition(nA);
    if (pos & 4) { // A follows B
      const r = comparePoints(nB, oB, nA, oA);
      return -r;
    }
    if (isAncestor(nA, nB)) {
      let child = nB;
      while (child.parentNode !== nA) child = child.parentNode;
      if (index(child) < oA) return 1;
    }
    return -1;
  }
  // Live ranges can supply a Selection in another realm of the same agent.
  const liveRanges = N.liveRangeStates();
  const getLiveRange = WeakMap.prototype.get.bind(liveRanges);
  const setLiveRange = WeakMap.prototype.set.bind(liveRanges);
  const rangeState = range => getLiveRange(range) ?? range[S];
  const hasLivePoints = state => state?.a !== undefined;
  function requireLiveRange(range) {
    const state = getLiveRange(range);
    if (!state) throw new TypeError('Illegal invocation');
    return state;
  }
  class AbstractRange {
    constructor() { ILLEGAL(); }
    get startContainer() { return rangeState(this).sc; }
    get startOffset() { return rangeState(this).so; }
    get endContainer() { return rangeState(this).ec; }
    get endOffset() { return rangeState(this).eo; }
    get collapsed() { const state = rangeState(this); return state.sc === state.ec && state.so === state.eo; }
  }
  tag(AbstractRange, 'AbstractRange');
  function staticRangeMember(init, name) {
    const value = init[name];
    if (value === undefined) throw new TypeError(`Failed to construct 'StaticRange': required member ${name} is undefined.`);
    return value;
  }
  class StaticRange extends AbstractRange {
    constructor(init) {
      const type = typeof init;
      if (init === null || (type !== 'object' && type !== 'function')) throw new TypeError("Failed to construct 'StaticRange': a StaticRangeInit dictionary is required.");
      // Web IDL reads and converts dictionary members in lexicographical order.
      const ec = rangeNode(staticRangeMember(init, 'endContainer'));
      const eo = rangeUnsignedLong(staticRangeMember(init, 'endOffset'));
      const sc = rangeNode(staticRangeMember(init, 'startContainer'));
      const so = rangeUnsignedLong(staticRangeMember(init, 'startOffset'));
      if (sc.nodeType === 10 || sc.nodeType === 2 || ec.nodeType === 10 || ec.nodeType === 2) throw domError("Failed to construct 'StaticRange': The supplied node is invalid.", 'InvalidNodeTypeError');
      const r = Object.create(new.target ? new.target.prototype : StaticRange.prototype);
      hidden(r, S, { sc, so, ec, eo });
      return r;
    }
  }
  tag(StaticRange, 'StaticRange');

  // A beforeinput event captures its target before any listener can move
  // the selection. Keep the boundary nodes private as it crosses shadows.
  const eventRanges = new WeakMap();
  const nodeRoot = g.Node.prototype.getRootNode;
  const currentTarget = Object.getOwnPropertyDescriptor(g.Event.prototype, 'currentTarget').get;
  N.setFactory('inputRanges', function (first, startOffset, endContainer, endOffset) {
    if (!arguments.length) { eventRanges.delete(this); return false; }
    let ranges;
    if (arguments.length === 4) {
      ranges = [new StaticRange({ startContainer:first, startOffset, endContainer, endOffset })];
    } else {
      if (first == null || typeof first[Symbol.iterator] !== 'function') throw new TypeError('Expected a sequence of StaticRange objects');
      ranges = Array.from(first, r => {
        if (!(r instanceof StaticRange) || !r[S]) throw new TypeError('Expected a StaticRange');
        return r;
      });
    }
    if (ranges.length) eventRanges.set(this, ranges);
    return !!ranges.length;
  });
  method(g.InputEvent, 'getTargetRanges', function getTargetRanges() {
    const receiver = currentTarget.call(this);
    const ranges = eventRanges.get(this);
    if (!ranges) return [];
    if (!receiver) return ranges.slice();
    const root = receiver === g ? document : isNode(receiver) ? nodeRoot.call(receiver) : null;
    return ranges.filter(r => nodeRoot.call(r[S].sc) === root && nodeRoot.call(r[S].ec) === root);
  });


  // A live range's boundary points are native live points: tree and text
  // mutations update them (DOM §5.5).
  class RangeState {
    constructor(node) { hidden(this, 'a', N.liveBoundary(node, 0)); hidden(this, 'b', N.liveBoundary(node, 0)); }
    get sc() { return this.a.node; }
    set sc(v) { this.a.node = v; }
    get so() { return this.a.offset; }
    set so(v) { this.a.offset = v; }
    get ec() { return this.b.node; }
    set ec(v) { this.b.node = v; }
    get eo() { return this.b.offset; }
    set eo(v) { this.b.offset = v; }
  }
  // Attr wrappers have no native tree slot. Their boundary cannot be moved by
  // a mutation: an attribute is its own root and its only legal offset is 0.
  class AttributeRangeState {
    constructor(node) { this.sc = node; this.ec = node; this.so = 0; this.eo = 0; }
  }
  function attributeRange(node) {
    const range = Object.create(Range.prototype);
    setLiveRange(range, new AttributeRangeState(node));
    return range;
  }
  function selectRangePoints(range, node, start, end) {
    let s = requireLiveRange(range);
    if (node instanceof AttrC) {
      setLiveRange(range, new AttributeRangeState(node));
      highlightsChanged();
    } else {
      if (!hasLivePoints(s)) {
        s = new RangeState(node);
        setLiveRange(range, s);
        highlightsChanged();
      }
      s.sc = node; s.so = start; s.ec = node; s.eo = end;
    }
    rangeMoved(range);
  }
  let rangeMoved = () => {};
  class Range extends AbstractRange {
    constructor() {
      const r = Object.create(new.target ? new.target.prototype : Range.prototype);
      setLiveRange(r, new RangeState(document));
      return r;
    }
    get commonAncestorContainer() {
      const { sc, ec } = requireLiveRange(this);
      let a = sc;
      while (!isInclusiveAncestor(a, ec)) a = a.parentNode;
      return a;
    }
    setStart(node, offset) { rangeArguments(arguments, 2, 'setStart'); setBoundary(this, node, offset, true); }
    setEnd(node, offset) { rangeArguments(arguments, 2, 'setEnd'); setBoundary(this, node, offset, false); }
    setStartBefore(node) { const p = parentOrThrow(node); this.setStart(p, index(node)); }
    setStartAfter(node) { const p = parentOrThrow(node); this.setStart(p, index(node) + 1); }
    setEndBefore(node) { const p = parentOrThrow(node); this.setEnd(p, index(node)); }
    setEndAfter(node) { const p = parentOrThrow(node); this.setEnd(p, index(node) + 1); }
    collapse(toStart = false) { const s = requireLiveRange(this); if (toStart) { s.ec = s.sc; s.eo = s.so; } else { s.sc = s.ec; s.so = s.eo; } rangeMoved(this); }
    selectNode(node) { const p = parentOrThrow(node); const i = index(node); selectRangePoints(this, p, i, i + 1); }
    selectNodeContents(node) {
      rangeNode(node);
      if (node.nodeType === 10) throw domError("Failed to execute 'selectNodeContents' on 'Range': The node provided is of type 'DocumentType'.", 'InvalidNodeTypeError');
      selectRangePoints(this, node, 0, nodeLength(node));
    }
    compareBoundaryPoints(how, src) {
      rangeArguments(arguments, 2, 'compareBoundaryPoints');
      how = rangeUnsignedLong(how) & 0xFFFF;
      const s = requireLiveRange(this), o = src == null ? null : getLiveRange(src);
      if (!o) throw new TypeError("parameter 2 is not of type 'Range'.");
      if (how > 3) throw domError('The comparison method provided must be one of START_TO_START, START_TO_END, END_TO_END, or END_TO_START.', 'NotSupportedError');
      if (rootOf(s.sc) !== rootOf(o.sc)) throw domError("The two Ranges are not in the same tree.", 'WrongDocumentError');
      switch (how) {
        case 0: return comparePoints(s.sc, s.so, o.sc, o.so);
        case 1: return comparePoints(s.ec, s.eo, o.sc, o.so);
        case 2: return comparePoints(s.ec, s.eo, o.ec, o.eo);
        case 3: return comparePoints(s.sc, s.so, o.ec, o.eo);
        default: throw domError('The comparison method provided must be one of START_TO_START, START_TO_END, END_TO_END, or END_TO_START.', 'NotSupportedError');
      }
    }
    deleteContents() { removeContents(this, false); }
    extractContents() { return removeContents(this, true); }
    cloneContents() {
      const s = requireLiveRange(this);
      const frag = (s.sc.nodeType === 9 ? s.sc : s.sc.ownerDocument).createDocumentFragment();
      if (this.collapsed) return frag;
      if (s.sc === s.ec && isCharData(s.sc)) { const c = s.sc.cloneNode(); c.data = s.sc.data.slice(s.so, s.eo); frag.appendChild(c); return frag; }
      for (const n of containedTop(this)) frag.appendChild(cloneBounded(this, n));
      return frag;
    }
    insertNode(node) {
      const s = requireLiveRange(this);
      rangeNode(node);
      const text = s.sc.nodeType === 3 || s.sc.nodeType === 4;
      if (!hasLivePoints(s) || node instanceof AttrC || (s.sc.nodeType === 8 || s.sc.nodeType === 7) || (text && !s.sc.parentNode) || s.sc === node) throw domError("Failed to execute 'insertNode' on 'Range': The node cannot be inserted at the range start.", 'HierarchyRequestError');
      let ref = null, parent;
      if (text) {
        parent = s.sc.parentNode;
        try { N.checkRangeInsertion(parent, node, s.sc); } catch (e) { throw ownRealmError(e); }
        ref = s.sc.splitText(s.so);
      } else { parent = s.sc; ref = s.sc.childNodes[s.so] || null; }
      if (ref === node) ref = node.nextSibling;
      try { parent.insertBefore(node, ref); } catch (e) { throw ownRealmError(e); }
      if (this.collapsed) { s.ec = parent; s.eo = (ref ? index(ref) : parent.childNodes.length); }
    }
    surroundContents(newParent) {
      const s = requireLiveRange(this);
      for (const n of partiallyContained(this)) if (n.nodeType !== 3 && n.nodeType !== 4) throw domError("Failed to execute 'surroundContents' on 'Range': The Range has partially selected a non-Text node.", 'InvalidStateError');
      if ([9, 10, 11].includes(newParent.nodeType)) throw domError("Failed to execute 'surroundContents' on 'Range': The node provided is of invalid type.", 'InvalidNodeTypeError');
      const frag = this.extractContents();
      while (newParent.firstChild) newParent.firstChild.remove();
      this.insertNode(newParent);
      newParent.appendChild(frag);
      this.selectNode(newParent);
      void s;
    }
    cloneRange() {
      const s = requireLiveRange(this);
      if (!hasLivePoints(s)) return attributeRange(s.sc);
      const r = new Range(), t = getLiveRange(r);
      t.sc = s.sc; t.so = s.so; t.ec = s.ec; t.eo = s.eo;
      return r;
    }
    detach() {}
    isPointInRange(node, offset) {
      rangeArguments(arguments, 2, 'isPointInRange');
      rangeNode(node);
      offset = rangeUnsignedLong(offset);
      const s = requireLiveRange(this);
      if (rootOf(node) !== rootOf(s.sc)) return false;
      checkOffset(node, offset);
      return comparePoints(node, offset, s.sc, s.so) >= 0 && comparePoints(node, offset, s.ec, s.eo) <= 0;
    }
    comparePoint(node, offset) {
      rangeArguments(arguments, 2, 'comparePoint');
      rangeNode(node);
      offset = rangeUnsignedLong(offset);
      const s = requireLiveRange(this);
      if (rootOf(node) !== rootOf(s.sc)) throw domError("The node provided and the Range are not in the same tree.", 'WrongDocumentError');
      checkOffset(node, offset);
      if (comparePoints(node, offset, s.sc, s.so) < 0) return -1;
      if (comparePoints(node, offset, s.ec, s.eo) > 0) return 1;
      return 0;
    }
    intersectsNode(node) {
      rangeNode(node);
      const s = requireLiveRange(this);
      if (rootOf(node) !== rootOf(s.sc)) return false;
      const p = node.parentNode;
      if (!p) return true;
      const i = index(node);
      return comparePoints(p, i, s.ec, s.eo) < 0 && comparePoints(p, i + 1, s.sc, s.so) > 0;
    }
    toString() {
      const s = requireLiveRange(this);
      if (!hasLivePoints(s)) return '';
      if (s.sc === s.ec && s.sc.nodeType === 3) return s.sc.data.slice(s.so, s.eo);
      let out = '';
      if (s.sc.nodeType === 3) out += s.sc.data.slice(s.so);
      const walker = document.createTreeWalker(this.commonAncestorContainer, 4);
      let n;
      while ((n = walker.nextNode())) if (n !== s.sc && n !== s.ec && this.intersectsNode(n) && contained(this, n)) out += n.data;
      if (s.ec.nodeType === 3 && s.ec !== s.sc) out += s.ec.data.slice(0, s.eo);
      return out;
    }
    getClientRects() {
      const s = requireLiveRange(this);
      if (!hasLivePoints(s)) return N.makeRectList([]);
      const rects = N.rangeClientRects(s.a, s.b);
      if (!rects.length && N.svgTextRange && s.sc === s.ec) {
        const rect = N.svgTextRange(s.sc, s.so, s.eo);
        if (rect) return N.makeRectList([rect]);
      }
      return rects;
    }
    getBoundingClientRect() {
      const rs = this.getClientRects();
      if (!rs.length) return new g.DOMRect(0, 0, 0, 0);
      let l = Infinity, t = Infinity, r = -Infinity, b = -Infinity;
      for (const x of rs) {
        if (!x.width || !x.height) continue;
        l = Math.min(l, x.left); t = Math.min(t, x.top);
        r = Math.max(r, x.right); b = Math.max(b, x.bottom);
      }
      return l === Infinity ? rs[0] : new g.DOMRect(l, t, r - l, b - t);
    }
    createContextualFragment(html) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'createContextualFragment' on 'Range': 1 argument required, but only 0 present.");
      // HTML or XML fragment parsing in the start node's context; the
      // scripts run when inserted (unlike innerHTML's).
      const s = requireLiveRange(this);
      // (TrustedHTML or DOMString): converted natively, after Trusted Types.
      return N.contextualFragment(!hasLivePoints(s) ? s.sc.ownerDocument : s.sc, html);
    }
  }
  consts(Range, { START_TO_START: 0, START_TO_END: 1, END_TO_END: 2, END_TO_START: 3 });
  tag(Range, 'Range');
  const isCharData = (n) => n.nodeType === 3 || n.nodeType === 8 || n.nodeType === 7 || n.nodeType === 4;
  function checkOffset(node, offset) {
    if (node.nodeType === 10) throw domError("The node provided is of type 'DocumentType'.", 'InvalidNodeTypeError');
    if (offset > nodeLength(node)) throw domError(`The offset ${offset} is larger than the node's length (${nodeLength(node)}).`, 'IndexSizeError');
  }
  function parentOrThrow(node) { const p = node.parentNode; if (!p) throw domError('the given Node has no parent.', 'InvalidNodeTypeError'); return p; }
  function setBoundary(range, node, offset, start) {
    rangeNode(node);
    offset = rangeUnsignedLong(offset);
    checkOffset(node, offset);
    const s = requireLiveRange(range);
    if (node instanceof AttrC || !hasLivePoints(s)) {
      selectRangePoints(range, node, offset, offset);
      return;
    }
    if (start) {
      s.sc = node; s.so = offset;
      if (rootOf(s.ec) !== rootOf(node) || comparePoints(node, offset, s.ec, s.eo) > 0) { s.ec = node; s.eo = offset; }
    } else {
      s.ec = node; s.eo = offset;
      if (rootOf(s.sc) !== rootOf(node) || comparePoints(node, offset, s.sc, s.so) < 0) { s.sc = node; s.so = offset; }
    }
    rangeMoved(range);
  }
  function contained(range, n) {
    const s = requireLiveRange(range);
    const p = n.parentNode;
    if (!p) return false;
    const i = index(n);
    return comparePoints(p, i, s.sc, s.so) >= 0 && comparePoints(p, i + 1, s.ec, s.eo) <= 0;
  }
  function partiallyContained(range) {
    const s = requireLiveRange(range);
    const out = [];
    for (let n = s.sc; n; n = n.parentNode) if (!isInclusiveAncestor(n, s.ec)) out.push(n);
    for (let n = s.ec; n; n = n.parentNode) if (!isInclusiveAncestor(n, s.sc)) out.push(n);
    return out;
  }
  // Children of the common ancestor that are contained or partially
  // contained, in order.
  function containedTop(range) {
    const ca = range.commonAncestorContainer;
    if (isCharData(ca)) return [ca];
    return Array.from(ca.childNodes).filter((c) => range.intersectsNode(c));
  }
  function cloneBounded(range, n) {
    const s = requireLiveRange(range);
    if (contained(range, n)) return n.cloneNode(true);
    if (isCharData(n)) {
      const c = n.cloneNode();
      const from = n === s.sc ? s.so : 0, to = n === s.ec ? s.eo : n.data.length;
      c.data = n.data.slice(from, to);
      return c;
    }
    const c = n.cloneNode(false);
    for (const k of Array.from(n.childNodes)) if (range.intersectsNode(k)) c.appendChild(cloneBounded(range, k));
    return c;
  }
  // DOM §5.5 "extract" / "delete the contents" over explicit boundary
  // points (extraction recurses into partially contained children with a
  // subrange). Contained nodes are moved, not copied.
  function pointsContain(n, sc, so, ec, eo) {
    const p = n.parentNode;
    if (!p) return false;
    const i = index(n);
    return comparePoints(p, i, sc, so) >= 0 && comparePoints(p, i + 1, ec, eo) <= 0;
  }
  function extractPoints(sc, so, ec, eo) {
    const frag = (sc.nodeType === 9 ? sc : sc.ownerDocument).createDocumentFragment();
    if (sc === ec && so === eo) return frag;
    if (sc === ec && isCharData(sc)) {
      const c = sc.cloneNode(); c.data = sc.data.slice(so, eo); frag.appendChild(c);
      sc.replaceData(so, eo - so, '');
      return frag;
    }
    let ca = sc; while (!isInclusiveAncestor(ca, ec)) ca = ca.parentNode;
    const kids = Array.from(ca.childNodes);
    const firstPartial = isInclusiveAncestor(sc, ec) ? null : kids.find((c) => isInclusiveAncestor(c, sc)) || null;
    const lastPartial = isInclusiveAncestor(ec, sc) ? null : kids.find((c) => isInclusiveAncestor(c, ec)) || null;
    const contained = kids.filter((c) => pointsContain(c, sc, so, ec, eo));
    if (contained.some((c) => c.nodeType === 10)) throw domError("Failed to execute 'extractContents' on 'Range': The Range contains a doctype node.", 'HierarchyRequestError');
    if (firstPartial) {
      if (isCharData(firstPartial)) {
        const c = sc.cloneNode(); c.data = sc.data.slice(so); frag.appendChild(c);
        sc.replaceData(so, sc.data.length - so, '');
      } else {
        const c = firstPartial.cloneNode(false); frag.appendChild(c);
        c.appendChild(extractPoints(sc, so, firstPartial, nodeLength(firstPartial)));
      }
    }
    for (const n of contained) frag.appendChild(n);
    if (lastPartial) {
      if (isCharData(lastPartial)) {
        const c = ec.cloneNode(); c.data = ec.data.slice(0, eo); frag.appendChild(c);
        ec.replaceData(0, eo, '');
      } else {
        const c = lastPartial.cloneNode(false); frag.appendChild(c);
        c.appendChild(extractPoints(lastPartial, 0, ec, eo));
      }
    }
    return frag;
  }
  // Where a range collapses after its contents went away.
  function collapsePoint(sc, so, ec) {
    if (isInclusiveAncestor(sc, ec)) return [sc, so];
    let ref = sc;
    while (ref.parentNode && !isInclusiveAncestor(ref.parentNode, ec)) ref = ref.parentNode;
    return [ref.parentNode, index(ref) + 1];
  }
  function removeContents(range, extract) {
    const s = requireLiveRange(range);
    const sc = s.sc, so = s.so, ec = s.ec, eo = s.eo;
    if (sc === ec && so === eo) return extract ? (sc.nodeType === 9 ? sc : sc.ownerDocument).createDocumentFragment() : undefined;
    const [newNode, newOffset] = sc === ec && isCharData(sc) ? [sc, so] : collapsePoint(sc, so, ec);
    let frag;
    if (extract) frag = extractPoints(sc, so, ec, eo);
    else if (sc === ec && isCharData(sc)) sc.replaceData(so, eo - so, '');
    else {
      // Contained nodes (outermost only), then the partial text ends.
      const doomed = [];
      const collect = (n) => { for (const c of Array.from(n.childNodes)) { if (pointsContain(c, sc, so, ec, eo)) doomed.push(c); else if (isInclusiveAncestor(c, sc) || isInclusiveAncestor(c, ec)) collect(c); } };
      let ca = sc; while (!isInclusiveAncestor(ca, ec)) ca = ca.parentNode;
      collect(ca);
      if (isCharData(sc)) sc.replaceData(so, sc.data.length - so, '');
      for (const n of doomed) n.remove();
      if (isCharData(ec)) ec.replaceData(0, eo, '');
    }
    s.sc = newNode; s.so = newOffset; s.ec = newNode; s.eo = newOffset;
    return frag;
  }
  define('AbstractRange', AbstractRange);
  define('StaticRange', StaticRange);
  define('Range', Range);
  N.registerProto('Range', Range.prototype);
  N.setFactory('rangePoints', range => {
    const state = getLiveRange(range);
    return hasLivePoints(state) ? [state.a,state.b] : null;
  });
  N.setFactory('sharedRange', (a, b) => {
    const range = Object.create(Range.prototype);
    const points = Object.create(RangeState.prototype);
    hidden(points, 'a', a); hidden(points, 'b', b);
    setLiveRange(range, points);
    return range;
  });
  method(g.Document, 'createRange', function () { const r = Object.create(Range.prototype); setLiveRange(r, new RangeState(this)); return r; }, true);
  // The caret position at a viewport point: in the text under it when the
  // layout has some there, else at the start of the element hit.
  function caretAt(doc, x, y) {
    const el = doc.elementFromPoint(x, y);
    if (!el) return null;
    const p = doc === document && N.caretPositionFromPoint ? N.caretPositionFromPoint(+x, +y) : null;
    if (p && el.contains(p[0])) return p;
    return [el, 0];
  }
  method(g.Document, 'caretRangeFromPoint', function (x, y) {
    const p = caretAt(this, x, y);
    if (!p) return null;
    const r = this.createRange();
    r.setStart(p[0], p[1]);
    return r;
  }, true);
  method(g.Document, 'caretPositionFromPoint', function (x, y) {
    const p = caretAt(this, x, y);
    return p ? makeCaretPosition(p[0], p[1]) : null;
  }, true);
  class CaretPosition {
    constructor() { ILLEGAL(); }
    get offsetNode() { return this[S].node; }
    get offset() { return this[S].offset; }
    getClientRect() { const r = new Range(); r.setStart(this[S].node, this[S].offset); return r.getBoundingClientRect(); }
  }
  tag(CaretPosition, 'CaretPosition');
  define('CaretPosition', CaretPosition);
  function makeCaretPosition(node, offset) { const c = Object.create(CaretPosition.prototype); hidden(c, S, { node, offset }); return c; }

  // ------------------------------------------------------------ Selection
  // The selection's range lives in the document (natively), so the user
  // agent (mouse, keyboard) and painting share it; this object caches the
  // `Range` wrapping it while the document's selection generation is
  // unchanged (Selection API §2).
  // One selection per document with a browsing context (this realm's and
  // its same-origin frames'): { doc, range, backward, gen }.
  const selStates = new Set();
  function syncSel(SEL) {
    const st = N.selectionSync(SEL.doc, SEL.gen);
    if (st === null) return;
    SEL.gen = st[0];
    SEL.hasAttributeRange = false;
    if (st.length === 1) { SEL.range = null; SEL.backward = false; return; }
    const r = Object.create(Range.prototype);
    const rs = Object.create(RangeState.prototype);
    hidden(rs, 'a', st[1]); hidden(rs, 'b', st[2]);
    setLiveRange(r, rs);
    SEL.range = r; SEL.backward = st[3];
  }
  function selRange(SEL) { syncSel(SEL); return SEL.range; }
  // Make `range` (or nothing) the selection's range.
  function setSel(SEL, range, backward) {
    const st = getLiveRange(range);
    SEL.hasAttributeRange = !!st && !hasLivePoints(st);
    if (st && !SEL.hasAttributeRange) SEL.gen = N.selectionSet(SEL.doc, st.a, st.b, !!backward);
    else SEL.gen = N.selectionSet(SEL.doc, null);
    SEL.range = range || null; SEL.backward = !!backward;
    changed(SEL);
  }
  // In the selection's document, shadow trees included.
  const inDoc = (SEL, node) => node.getRootNode && node.getRootNode({ composed: true }) === SEL.doc;
  function selCheckOffset(node, offset, method) {
    if (node.nodeType === 10) throw domError(`Failed to execute '${method}' on 'Selection': The node provided is of type 'DocumentType'.`, 'InvalidNodeTypeError');
    if (offset > nodeLength(node)) throw domError(`Failed to execute '${method}' on 'Selection': There is no child at offset ${offset}.`, 'IndexSizeError');
  }
  function selNode(node, method, pos) {
    if (!isNode(node)) throw new TypeError(`Failed to execute '${method}' on 'Selection': parameter ${pos} is not of type 'Node'.`);
    return node;
  }
  function selArgs(args, required, method) {
    if (args.length < required) throw new TypeError(`Failed to execute '${method}' on 'Selection': ${required} argument${required > 1 ? 's' : ''} required, but only ${args.length} present.`);
  }
  function collapsedRange(doc, node, offset) {
    if (node instanceof AttrC) return attributeRange(node);
    const r = doc.createRange(), s = getLiveRange(r);
    s.sc = node; s.so = offset; s.ec = node; s.eo = offset;
    return r;
  }

  // Caret movement for `modify` over the document's text, in tree order.
  const SKIP_TEXT = new Set(['SCRIPT', 'STYLE', 'TEMPLATE', 'HEAD', 'TITLE', 'NOSCRIPT']);
  function textNodes(doc) {
    const out = [];
    const root = doc.body || doc.documentElement;
    if (!root) return out;
    const w = doc.createTreeWalker(root, 4);
    let n;
    while ((n = w.nextNode())) {
      let p = n.parentNode, skip = false;
      while (p && p !== root) { if (SKIP_TEXT.has(p.nodeName)) { skip = true; break; } p = p.parentNode; }
      if (!skip && n.data.length) out.push(n);
    }
    return out;
  }
  // (text node index, offset) of a boundary point: the first text position
  // at or after it.
  function textPos(texts, node, offset) {
    if (node.nodeType === 3) { const i = texts.indexOf(node); if (i >= 0) return [i, offset]; }
    for (let i = 0; i < texts.length; i++) if (comparePoints(texts[i], texts[i].data.length, node, offset) >= 0) return [i, 0];
    return texts.length ? [texts.length - 1, texts[texts.length - 1].data.length] : null;
  }
  const isWordChar = (c) => /[\p{L}\p{N}_']/u.test(c);
  function charAt(texts, p, forward) {
    let [i, o] = p;
    if (forward) { while (i < texts.length && o >= texts[i].data.length) { i++; o = 0; } return i < texts.length ? [texts[i].data[o], [i, o + 1]] : null; }
    while (i >= 0 && o <= 0) { i--; o = i >= 0 ? texts[i].data.length : 0; }
    return i >= 0 ? [texts[i].data[o - 1], [i, o - 1]] : null;
  }
  function blockOf(n) {
    for (let e = n.parentNode; e; e = e.parentNode) {
      if (e.nodeType !== 1) continue;
      const d = g.getComputedStyle ? g.getComputedStyle(e).display : 'block';
      if (d && !d.startsWith('inline') && d !== 'contents') return e;
    }
    return n.ownerDocument.documentElement;
  }
  function movePos(texts, p, forward, granularity) {
    switch (granularity) {
      case 'character': {
        const c = charAt(texts, p, forward);
        if (!c) return p;
        let q = c[1];
        // Keep surrogate pairs together.
        const d = texts[q[0]].data, code = d.charCodeAt(forward ? q[1] - 1 : q[1]);
        if (forward && code >= 0xD800 && code <= 0xDBFF && q[1] < d.length) q = [q[0], q[1] + 1];
        if (!forward && code >= 0xDC00 && code <= 0xDFFF && q[1] > 0) q = [q[0], q[1] - 1];
        return q;
      }
      case 'word': {
        let q = p, c;
        // Skip separators, then the word.
        while ((c = charAt(texts, q, forward)) && !isWordChar(c[0])) q = c[1];
        while ((c = charAt(texts, q, forward)) && isWordChar(c[0])) q = c[1];
        return q;
      }
      case 'documentboundary':
        return forward ? [texts.length - 1, texts[texts.length - 1].data.length] : [0, 0];
      default: {
        // line, sentence and paragraph (and their boundaries): the edges of
        // the enclosing block.
        const block = blockOf(texts[Math.min(p[0], texts.length - 1)]);
        let i = p[0];
        if (forward) { while (i + 1 < texts.length && block.contains(texts[i + 1])) i++; const end = [i, texts[i].data.length]; if (end[0] === p[0] && end[1] === p[1] && !granularity.endsWith('boundary') && i + 1 < texts.length) return movePos(texts, [i + 1, 0], true, granularity); return end; }
        while (i > 0 && block.contains(texts[i - 1])) i--;
        if (i === p[0] && p[1] === 0 && !granularity.endsWith('boundary') && i > 0) return movePos(texts, [i - 1, texts[i - 1].data.length], false, granularity);
        return [i, 0];
      }
    }
  }

  class Selection {
    constructor() { ILLEGAL(); }
    get anchorNode() { const r = selRange(this[S]); return r ? (this[S].backward ? r.endContainer : r.startContainer) : null; }
    get anchorOffset() { const r = selRange(this[S]); return r ? (this[S].backward ? r.endOffset : r.startOffset) : 0; }
    get focusNode() { const r = selRange(this[S]); return r ? (this[S].backward ? r.startContainer : r.endContainer) : null; }
    get focusOffset() { const r = selRange(this[S]); return r ? (this[S].backward ? r.startOffset : r.endOffset) : 0; }
    get isCollapsed() { const r = selRange(this[S]); return !r || r.collapsed; }
    get rangeCount() { return selRange(this[S]) ? 1 : 0; }
    get type() { const r = selRange(this[S]); return !r ? 'None' : r.collapsed ? 'Caret' : 'Range'; }
    get direction() { const r = selRange(this[S]); return !r || r.collapsed ? 'none' : this[S].backward ? 'backward' : 'forward'; }
    getRangeAt(i) {
      selArgs(arguments, 1, 'getRangeAt');
      i = +i >>> 0;
      const r = selRange(this[S]);
      if (i !== 0 || !r) throw domError(`Failed to execute 'getRangeAt' on 'Selection': ${i} is not a valid index.`, 'IndexSizeError');
      return r;
    }
    addRange(range) {
      selArgs(arguments, 1, 'addRange');
      if (!getLiveRange(range)) throw new TypeError("Failed to execute 'addRange' on 'Selection': parameter 1 is not of type 'Range'.");
      if (!inDoc(this[S], range.startContainer) || selRange(this[S])) return;
      setSel(this[S], range, false);
    }
    removeRange(range) {
      selArgs(arguments, 1, 'removeRange');
      if (!getLiveRange(range)) throw new TypeError("Failed to execute 'removeRange' on 'Selection': parameter 1 is not of type 'Range'.");
      if (selRange(this[S]) !== range) throw domError("Failed to execute 'removeRange' on 'Selection': The given range isn't in document.", 'NotFoundError');
      setSel(this[S], null);
    }
    removeAllRanges() { if (selRange(this[S])) setSel(this[S], null); }
    empty() { this.removeAllRanges(); }
    getComposedRanges() { const r = selRange(this[S]); return r ? [new StaticRange({ startContainer: r.startContainer, startOffset: r.startOffset, endContainer: r.endContainer, endOffset: r.endOffset })] : []; }
    collapse(node, offset = 0) {
      selArgs(arguments, 1, 'collapse');
      if (node === null) { this.removeAllRanges(); return; }
      selNode(node, 'collapse', 1);
      offset = +offset >>> 0;
      selCheckOffset(node, offset, 'collapse');
      if (!inDoc(this[S], node)) return;
      setSel(this[S], collapsedRange(this[S].doc, node, offset), false);
    }
    setPosition(node, offset = 0) { selArgs(arguments, 1, 'setPosition'); if (node === null) { this.removeAllRanges(); return; } this.collapse(node, offset); }
    collapseToStart() { const r = selRange(this[S]); if (!r) throw domError("Failed to execute 'collapseToStart' on 'Selection': there is no selection.", 'InvalidStateError'); setSel(this[S], collapsedRange(this[S].doc, r.startContainer, r.startOffset), false); }
    collapseToEnd() { const r = selRange(this[S]); if (!r) throw domError("Failed to execute 'collapseToEnd' on 'Selection': there is no selection.", 'InvalidStateError'); setSel(this[S], collapsedRange(this[S].doc, r.endContainer, r.endOffset), false); }
    extend(node, offset = 0) {
      selArgs(arguments, 1, 'extend');
      selNode(node, 'extend', 1);
      offset = +offset >>> 0;
      if (!inDoc(this[S], node)) return;
      const r = selRange(this[S]);
      if (!r) throw domError("Failed to execute 'extend' on 'Selection': This Selection object doesn't have any Ranges.", 'InvalidStateError');
      selCheckOffset(node, offset, 'extend');
      const an = this.anchorNode, ao = this.anchorOffset;
      const nr = this[S].doc.createRange(), s = getLiveRange(nr);
      let backward = false;
      if (rootOf(an) !== rootOf(node)) { s.sc = s.ec = node; s.so = s.eo = offset; }
      else if (comparePoints(an, ao, node, offset) <= 0) { s.sc = an; s.so = ao; s.ec = node; s.eo = offset; }
      else { s.sc = node; s.so = offset; s.ec = an; s.eo = ao; backward = true; }
      setSel(this[S], nr, backward);
    }
    setBaseAndExtent(an, ao, fn, fo) {
      selArgs(arguments, 4, 'setBaseAndExtent');
      selNode(an, 'setBaseAndExtent', 1); selNode(fn, 'setBaseAndExtent', 3);
      ao = +ao >>> 0; fo = +fo >>> 0;
      if (ao > nodeLength(an) || fo > nodeLength(fn)) throw domError("Failed to execute 'setBaseAndExtent' on 'Selection': The offset is larger than the node's length.", 'IndexSizeError');
      if (an.nodeType === 10 || fn.nodeType === 10) throw domError("Failed to execute 'setBaseAndExtent' on 'Selection': The node provided is of type 'DocumentType'.", 'InvalidNodeTypeError');
      if (!inDoc(this[S], an) || !inDoc(this[S], fn)) return;
      const nr = this[S].doc.createRange(), s = getLiveRange(nr);
      let backward = false;
      // A range cannot span trees: collapsed at the focus then.
      if (rootOf(an) !== rootOf(fn)) { s.sc = s.ec = fn; s.so = s.eo = fo; }
      else if (comparePoints(an, ao, fn, fo) <= 0) { s.sc = an; s.so = ao; s.ec = fn; s.eo = fo; }
      else { s.sc = fn; s.so = fo; s.ec = an; s.eo = ao; backward = true; }
      setSel(this[S], nr, backward);
    }
    selectAllChildren(node) {
      selArgs(arguments, 1, 'selectAllChildren');
      selNode(node, 'selectAllChildren', 1);
      if (node.nodeType === 10) throw domError("Failed to execute 'selectAllChildren' on 'Selection': The node provided is of type 'DocumentType'.", 'InvalidNodeTypeError');
      if (!inDoc(this[S], node)) return;
      const nr = this[S].doc.createRange(), s = getLiveRange(nr);
      s.sc = node; s.so = 0; s.ec = node; s.eo = node.childNodes.length;
      setSel(this[S], nr, false);
    }
    modify(alter, direction, granularity) {
      alter = String(alter).toLowerCase(); direction = String(direction).toLowerCase(); granularity = String(granularity).toLowerCase();
      if (alter !== 'move' && alter !== 'extend') return;
      let fwd = direction === 'forward' || direction === 'right' ? true : direction === 'backward' || direction === 'left' ? false : null;
      if (fwd === null) return;
      if (!['character', 'word', 'sentence', 'line', 'paragraph', 'lineboundary', 'sentenceboundary', 'paragraphboundary', 'documentboundary'].includes(granularity)) return;
      const r = selRange(this[S]);
      if (!r) return;
      // Nothing to do outside the focused editing host.
      const host = this[S].doc.activeElement;
      if (host && host.isContentEditable && !host.contains(this.focusNode)) return;
      // Left and right are visual: in right-to-left text they go backward
      // and forward. Characters and words follow the text's own direction
      // around the focus, line edges the paragraph's.
      if (direction === 'left' || direction === 'right') {
        const fnode = this.focusNode, fo = this.focusOffset;
        let rtl = null;
        if ((granularity === 'character' || granularity === 'word') && fnode.nodeType === 3) {
          const around = fnode.data.slice(Math.max(0, fo - 1), fo + 1);
          if (/[\u0590-\u08FF\uFB1D-\uFDFF\uFE70-\uFEFF]/.test(around)) rtl = true;
          else if (/[A-Za-z\u00C0-\u024F\u0370-\u03FF\u0400-\u04FF]/.test(around)) rtl = false;
        }
        if (rtl === null) {
          const el = fnode.nodeType === 1 ? fnode : fnode.parentElement;
          rtl = !!(el && g.getComputedStyle && g.getComputedStyle(el).direction === 'rtl');
        }
        if (rtl) fwd = !fwd;
      }
      const texts = textNodes(this[S].doc);
      if (!texts.length) return;
      let from;
      if (alter === 'move' && !r.collapsed && granularity === 'character') {
        // Moving a range selection collapses it at its edge.
        const p = fwd ? textPos(texts, r.endContainer, r.endOffset) : textPos(texts, r.startContainer, r.startOffset);
        if (p) this.collapse(texts[p[0]], p[1]);
        return;
      }
      from = textPos(texts, this.focusNode, this.focusOffset);
      if (!from) return;
      const to = movePos(texts, from, fwd, granularity);
      if (alter === 'move') this.collapse(texts[to[0]], to[1]);
      else this.extend(texts[to[0]], to[1]);
    }
    deleteFromDocument() { const r = selRange(this[S]); if (r) { r.deleteContents(); changed(this[S]); } }
    containsNode(node, allowPartial = false) {
      selArgs(arguments, 1, 'containsNode');
      selNode(node, 'containsNode', 1);
      const r = selRange(this[S]);
      if (!r || !inDoc(this[S], node) || rootOf(node) !== rootOf(r.startContainer)) return false;
      const len = nodeLength(node);
      if (allowPartial) return comparePoints(r.startContainer, r.startOffset, node, len) <= 0 && comparePoints(r.endContainer, r.endOffset, node, 0) >= 0;
      return comparePoints(r.startContainer, r.startOffset, node, 0) <= 0 && comparePoints(r.endContainer, r.endOffset, node, len) >= 0;
    }
    toString() {
      const state = this[S];
      const r = selRange(state);
      // A focused textarea keeps its selection separately from document ranges.
      if (!r || r.collapsed) return N.textareaSelectionText(state.doc);
      // As rendered (line breaks, collapsed white space), like innerText.
      const t = N.selectionText(state.doc);
      return t === null ? r.toString() : t;
    }
  }
  tag(Selection, 'Selection');
  define('Selection', Selection);
  function selectionFor(doc) {
    for (const st of selStates) if (st.doc === doc) return st.obj;
    const obj = Object.create(Selection.prototype);
    const st = { doc, range: null, backward: false, gen: -1, obj, queued: false, hasAttributeRange: false };
    hidden(obj, S, st);
    selStates.add(st);
    return obj;
  }
  const selection = selectionFor(document);
  // selectionchange is queued once per task (Selection API §3).
  function changed(SEL) {
    if (SEL.queued) return;
    SEL.queued = true;
    setTimeout(() => { SEL.queued = false; SEL.doc.dispatchEvent(new Event('selectionchange')); }, 0);
  }
  // Range methods that move a selection's own range.
  rangeMoved = (range) => {
    for (const sel of selStates) {
      if (range !== sel.range) continue;
      const state = getLiveRange(range);
      if (!hasLivePoints(state)) {
        if (!sel.hasAttributeRange) sel.gen = N.selectionSet(sel.doc, null);
        sel.hasAttributeRange = true;
      } else if (sel.hasAttributeRange && inDoc(sel, state.sc)) {
        sel.gen = N.selectionSet(sel.doc, state.a, state.b, sel.backward);
        sel.hasAttributeRange = false;
      }
      changed(sel);
    }
  };
  // Documents without a browsing context have no selection.
  method(g.Document, 'getSelection', function () { return this === document ? selection : this.defaultView ? selectionFor(this) : null; }, true);
  hidden(g, 'getSelection', function getSelection() { return selection; });
  if (g.ShadowRoot) method(g.ShadowRoot, 'getSelection', function () { const d = this.ownerDocument; return d === document ? selection : d.getSelection(); }, true);

  // ------------------------------------------- CSS Custom Highlight API
  // Highlight (setlike<AbstractRange>) and CSS.highlights
  // (maplike<DOMString, Highlight>). Their contents are mirrored to the
  // document for painting `::highlight()` after each change (batched in a
  // microtask). The built-in Set / Map methods are captured so pages that
  // patch their prototypes don't break them.
  const SetP = { add: Set.prototype.add, del: Set.prototype.delete, has: Set.prototype.has, clear: Set.prototype.clear, values: Set.prototype.values, size: Object.getOwnPropertyDescriptor(Set.prototype, 'size').get };
  const MapP = { get: Map.prototype.get, set: Map.prototype.set, del: Map.prototype.delete, has: Map.prototype.has, clear: Map.prototype.clear, entries: Map.prototype.entries, keys: Map.prototype.keys, values: Map.prototype.values, size: Object.getOwnPropertyDescriptor(Map.prototype, 'size').get };
  const HL = Symbol('highlight');
  let highlightSyncQueued = false;
  function highlightsChanged() {
    if (highlightSyncQueued) return;
    highlightSyncQueued = true;
    queueMicrotask(() => {
      highlightSyncQueued = false;
      const flat = [];
      for (const [name, h] of MapP.entries.call(highlightRegistry[HL])) {
        const ranges = [];
        for (const r of SetP.values.call(h[HL].set)) {
          const live = getLiveRange(r);
          if (hasLivePoints(live)) ranges.push(0, live.a, null, live.b, null);
          else if (!live && r[S]) {
            const st = r[S];
            ranges.push(1, st.sc, st.so, st.ec, st.eo);
          }
        }
        flat.push(name, h[HL].priority, ranges.length / 5, ...ranges);
      }
      try { N.setHighlights(flat); } catch (e) { /* nodes of other documents */ }
    });
  }
  const HIGHLIGHT_TYPES = ['highlight', 'spelling-error', 'grammar-error'];
  function checkRange(r, method) {
    if (!(r instanceof AbstractRange)) throw new TypeError(`Failed to execute '${method}' on 'Highlight': parameter 1 is not of type 'AbstractRange'.`);
  }
  // Whether a highlight is in the registry (its changes need painting).
  function registered(h) { for (const v of MapP.values.call(highlightRegistry[HL])) if (v === h) return true; return false; }
  class Highlight {
    constructor(...ranges) {
      const set = new Set();
      for (const r of ranges) { checkRange(r, 'constructor'); SetP.add.call(set, r); }
      hidden(this, HL, { set, priority: 0, type: 'highlight' });
    }
    get size() { return SetP.size.call(this[HL].set); }
    get priority() { return this[HL].priority; }
    set priority(v) { this[HL].priority = Number(v) | 0; if (registered(this)) highlightsChanged(); }
    get type() { return this[HL].type; }
    set type(v) { v = String(v); if (HIGHLIGHT_TYPES.includes(v)) this[HL].type = v; }
    add(r) { checkRange(r, 'add'); SetP.add.call(this[HL].set, r); if (registered(this)) highlightsChanged(); return this; }
    delete(r) { const d = SetP.del.call(this[HL].set, r); if (d && registered(this)) highlightsChanged(); return d; }
    has(r) { return SetP.has.call(this[HL].set, r); }
    clear() { SetP.clear.call(this[HL].set); if (registered(this)) highlightsChanged(); }
    forEach(cb, thisArg) {
      if (typeof cb !== 'function') throw new TypeError("Failed to execute 'forEach' on 'Highlight': The callback provided as parameter 1 is not a function.");
      for (const v of SetP.values.call(this[HL].set)) cb.call(thisArg, v, v, this);
    }
    values() { return SetP.values.call(this[HL].set); }
    keys() { return SetP.values.call(this[HL].set); }
    entries() { const it = SetP.values.call(this[HL].set); return { next() { const n = it.next(); return n.done ? n : { value: [n.value, n.value], done: false }; }, [Symbol.iterator]() { return this; } }; }
  }
  Object.defineProperty(Highlight.prototype, Symbol.iterator, { value: Highlight.prototype.values, writable: true, configurable: true });
  tag(Highlight, 'Highlight');
  define('Highlight', Highlight);
  class HighlightRegistry {
    constructor() { ILLEGAL(); }
    get size() { return MapP.size.call(this[HL]); }
    get(name) { return MapP.get.call(this[HL], String(name)); }
    has(name) { return MapP.has.call(this[HL], String(name)); }
    set(name, h) {
      if (!(h instanceof Highlight)) throw new TypeError("Failed to execute 'set' on 'HighlightRegistry': parameter 2 is not of type 'Highlight'.");
      MapP.set.call(this[HL], String(name), h); highlightsChanged(); return this;
    }
    delete(name) { const d = MapP.del.call(this[HL], String(name)); if (d) highlightsChanged(); return d; }
    clear() { MapP.clear.call(this[HL]); highlightsChanged(); }
    forEach(cb, thisArg) {
      if (typeof cb !== 'function') throw new TypeError("Failed to execute 'forEach' on 'HighlightRegistry': The callback provided as parameter 1 is not a function.");
      for (const [k, v] of MapP.entries.call(this[HL])) cb.call(thisArg, v, k, this);
    }
    entries() { return MapP.entries.call(this[HL]); }
    keys() { return MapP.keys.call(this[HL]); }
    values() { return MapP.values.call(this[HL]); }
    highlightsFromPoint(x, y, options) {
      if (arguments.length < 2) throw new TypeError("Failed to execute 'highlightsFromPoint' on 'HighlightRegistry': 2 arguments required.");
      x = Number(x); y = Number(y);
      if (!Number.isFinite(x) || !Number.isFinite(y)) throw new TypeError("Failed to execute 'highlightsFromPoint' on 'HighlightRegistry': The provided float value is non-finite.");
      void options;
      const pos = N.caretPositionFromPoint ? N.caretPositionFromPoint(x, y) : null;
      if (!pos) return [];
      const [node, offset] = pos;
      const len = nodeLength(node);
      const out = [];
      for (const h of MapP.values.call(this[HL])) {
        const ranges = [];
        for (const r of SetP.values.call(h[HL].set)) {
          const st = rangeState(r);
          try {
            if (rootOf(st.sc) !== rootOf(node)) continue;
            // The character after the point lies in the range.
            if (comparePoints(st.sc, st.so, node, offset) <= 0 && comparePoints(node, Math.min(offset + 1, len), st.ec, st.eo) <= 0) ranges.push(r);
          } catch (e) { /* invalid static range */ }
        }
        if (ranges.length) out.push({ highlight: h, ranges });
      }
      out.sort((a, b) => b.highlight.priority - a.highlight.priority);
      return out;
    }
  }
  Object.defineProperty(HighlightRegistry.prototype, Symbol.iterator, { value: HighlightRegistry.prototype.entries, writable: true, configurable: true });
  tag(HighlightRegistry, 'HighlightRegistry');
  define('HighlightRegistry', HighlightRegistry);
  const highlightRegistry = Object.create(HighlightRegistry.prototype);
  hidden(highlightRegistry, HL, new Map());
  if (g.CSS) Object.defineProperty(g.CSS, 'highlights', { get() { return highlightRegistry; }, enumerable: true, configurable: true });

  // ------------------------------------------------ TreeWalker / NodeIterator
  const SHOW_BIT = (n) => 1 << (n.nodeType - 1);
  function acceptNode(it, node) {
    const st = it[S];
    if (st.active) throw domError('Filter function can\'t be recursive.', 'InvalidStateError');
    if (!(st.what & SHOW_BIT(node))) return 3;
    if (!st.filter) return 1;
    if (N.callbackInactive(st.filter)) throw new TypeError('The NodeFilter document is not active');
    st.active = true;
    try {
      const r = typeof st.filter === 'function' ? st.filter.call(undefined, node) : st.filter.acceptNode(node);
      return Number(r);
    } catch (e) {
      // Calling a callback interface of another realm (a same-origin
      // frame's object) fails with that realm's TypeError (WebIDL: prepare
      // to run script with the callback's realm).
      if (e instanceof TypeError && (typeof st.filter === 'object' || N.revokedProxy(st.filter))) {
        const other = N.realmGlobalOf(st.filter);
        if (other !== g && typeof other.TypeError === 'function') throw new other.TypeError(e.message);
      }
      throw e;
    } finally { st.active = false; }
  }
  class TreeWalker {
    constructor() { ILLEGAL(); }
    get root() { return this[S].root; }
    get whatToShow() { return this[S].what; }
    get filter() { return this[S].filter; }
    get currentNode() { return this[S].current; }
    set currentNode(n) { if (!isNode(n)) throw new TypeError("Failed to set the 'currentNode' property on 'TreeWalker': The provided value is not of type 'Node'."); this[S].current = n; }
    parentNode() {
      let n = this[S].current;
      while (n && n !== this[S].root) { n = n.parentNode; if (n && acceptNode(this, n) === 1) { this[S].current = n; return n; } }
      return null;
    }
    firstChild() { return traverseChildren(this, true); }
    lastChild() { return traverseChildren(this, false); }
    previousSibling() { return traverseSiblings(this, false); }
    nextSibling() { return traverseSiblings(this, true); }
    previousNode() {
      let node = this[S].current;
      while (node !== this[S].root) {
        let sib = node.previousSibling;
        while (sib) {
          node = sib;
          let r = acceptNode(this, node);
          while (r !== 2 && node.lastChild) { node = node.lastChild; r = acceptNode(this, node); }
          if (r === 1) { this[S].current = node; return node; }
          sib = node.previousSibling;
        }
        if (node === this[S].root || !node.parentNode) return null;
        node = node.parentNode;
        if (acceptNode(this, node) === 1) { this[S].current = node; return node; }
      }
      return null;
    }
    nextNode() {
      let node = this[S].current;
      let r = 1;
      for (;;) {
        while (r !== 2 && node.firstChild) {
          node = node.firstChild;
          r = acceptNode(this, node);
          if (r === 1) { this[S].current = node; return node; }
        }
        let sib = null, tmp = node;
        while (tmp) {
          if (tmp === this[S].root) return null;
          sib = tmp.nextSibling;
          if (sib) break;
          tmp = tmp.parentNode;
        }
        if (!sib) return null;
        node = sib;
        r = acceptNode(this, node);
        if (r === 1) { this[S].current = node; return node; }
      }
    }
  }
  function traverseChildren(w, first) {
    let node = first ? w[S].current.firstChild : w[S].current.lastChild;
    while (node) {
      const r = acceptNode(w, node);
      if (r === 1) { w[S].current = node; return node; }
      if (r === 3) { const c = first ? node.firstChild : node.lastChild; if (c) { node = c; continue; } }
      while (node) {
        const sib = first ? node.nextSibling : node.previousSibling;
        if (sib) { node = sib; break; }
        const p = node.parentNode;
        if (!p || p === w[S].root || p === w[S].current) return null;
        node = p;
      }
    }
    return null;
  }
  function traverseSiblings(w, next) {
    let node = w[S].current;
    if (node === w[S].root) return null;
    for (;;) {
      let sib = next ? node.nextSibling : node.previousSibling;
      while (sib) {
        node = sib;
        const r = acceptNode(w, node);
        if (r === 1) { w[S].current = node; return node; }
        sib = next ? node.firstChild : node.lastChild;
        if (r === 2 || !sib) sib = next ? node.nextSibling : node.previousSibling;
      }
      node = node.parentNode;
      if (!node || node === w[S].root) return null;
      if (acceptNode(w, node) === 1) return null;
    }
  }
  tag(TreeWalker, 'TreeWalker');
  class NodeIterator {
    constructor() { ILLEGAL(); }
    get root() { return this[S].root; }
    get referenceNode() { return this[S].ref.node; }
    get pointerBeforeReferenceNode() { return this[S].ref.before; }
    get whatToShow() { return this[S].what; }
    get filter() { return this[S].filter; }
    nextNode() { return iterate(this, true); }
    previousNode() { return iterate(this, false); }
    detach() {}
  }
  tag(NodeIterator, 'NodeIterator');
  function following(node, root) { if (node.firstChild) return node.firstChild; while (node && node !== root) { if (node.nextSibling) return node.nextSibling; node = node.parentNode; } return null; }
  function preceding(node, root) { if (node === root) return null; let p = node.previousSibling; if (p) { while (p.lastChild) p = p.lastChild; return p; } return node.parentNode; }
  // The reference and the candidate being filtered are live positions:
  // a filter that removes nodes moves them (DOM §6.1 pre-removing steps).
  function iterate(it, forward) {
    const st = it[S], ref = st.ref, cand = st.cand;
    cand.node = ref.node; cand.before = ref.before;
    for (;;) {
      let node = cand.node, before = cand.before;
      if (forward) { if (before) before = false; else { node = following(node, st.root); if (!node) return null; } }
      else { if (!before) before = true; else { node = preceding(node, st.root); if (!node) return null; } }
      cand.node = node; cand.before = before;
      if (acceptNode(it, node) === 1) { ref.node = cand.node; ref.before = cand.before; return node; }
    }
  }
  define('TreeWalker', TreeWalker);
  define('NodeIterator', NodeIterator);
  const filterOf = (f) => (f === undefined ? null : f);
  method(g.Document, 'createTreeWalker', function (root, what = 0xFFFFFFFF, filter = null) {
    if (!isNode(root)) throw new TypeError("Failed to execute 'createTreeWalker' on 'Document': parameter 1 is not of type 'Node'.");
    const w = Object.create(TreeWalker.prototype);
    hidden(w, S, { root, what: what >>> 0, filter: filterOf(filter), current: root, active: false });
    return w;
  }, true);
  method(g.Document, 'createNodeIterator', function (root, what = 0xFFFFFFFF, filter = null) {
    if (!isNode(root)) throw new TypeError("Failed to execute 'createNodeIterator' on 'Document': parameter 1 is not of type 'Node'.");
    const it = Object.create(NodeIterator.prototype);
    hidden(it, S, { root, what: what >>> 0, filter: filterOf(filter), ref: N.liveIteratorPosition(root, root, true), cand: N.liveIteratorPosition(root, root, true), active: false });
    return it;
  }, true);

  // ---------------------------------------------------------------- XPath
  // XPath 1.0: tokenizer, recursive-descent parser and evaluator over the
  // DOM (HTML documents: names match case-insensitively).
  const XP = { ANY_TYPE: 0, NUMBER_TYPE: 1, STRING_TYPE: 2, BOOLEAN_TYPE: 3, UNORDERED_NODE_ITERATOR_TYPE: 4, ORDERED_NODE_ITERATOR_TYPE: 5, UNORDERED_NODE_SNAPSHOT_TYPE: 6, ORDERED_NODE_SNAPSHOT_TYPE: 7, ANY_UNORDERED_NODE_TYPE: 8, FIRST_ORDERED_NODE_TYPE: 9 };
  function xtokenize(src) {
    const toks = [];
    const re = /\s*(\.\.|::|\/\/|!=|<=|>=|[()[\]@,|/.=<>*+-]|\$[\w.-]+(?::[\w.-]+)?|"[^"]*"|'[^']*'|\d+(?:\.\d*)?|\.\d+|(?:[A-Za-z_][\w.-]*:)?(?:[A-Za-z_][\w.-]*|\*))/y;
    let m;
    re.lastIndex = 0;
    while (re.lastIndex < src.length) {
      const before = re.lastIndex;
      if (/^\s*$/.test(src.slice(before))) break;
      m = re.exec(src);
      if (!m || re.lastIndex === before) throw domError(`Failed to execute 'evaluate' on 'Document': The string '${src}' is not a valid XPath expression.`, 'SyntaxError');
      toks.push(m[1]);
    }
    return toks;
  }
  const AXES = ['ancestor', 'ancestor-or-self', 'attribute', 'child', 'descendant', 'descendant-or-self', 'following', 'following-sibling', 'namespace', 'parent', 'preceding', 'preceding-sibling', 'self'];
  function xparse(src) {
    const t = xtokenize(src);
    let i = 0;
    const peek = (o = 0) => t[i + o];
    const next = () => t[i++];
    const expect = (v) => { if (t[i] !== v) throw domError(`The string '${src}' is not a valid XPath expression.`, 'SyntaxError'); i++; };
    // Disambiguate operator names vs. node names (XPath §3.7).
    const isOpContext = () => { const p = t[i - 1]; return p !== undefined && !['@', '::', '(', '[', ',', '/', '//', '|', '+', '-', '=', '!=', '<', '<=', '>', '>=', 'and', 'or', 'mod', 'div', '*_op'].includes(p); };
    function orExpr() { let l = andExpr(); while (peek() === 'or' && isOpContext()) { next(); l = { op: 'or', l, r: andExpr() }; } return l; }
    function andExpr() { let l = eqExpr(); while (peek() === 'and' && isOpContext()) { next(); l = { op: 'and', l, r: eqExpr() }; } return l; }
    function eqExpr() { let l = relExpr(); while (peek() === '=' || peek() === '!=') { const op = next(); l = { op, l, r: relExpr() }; } return l; }
    function relExpr() { let l = addExpr(); while (['<', '>', '<=', '>='].includes(peek())) { const op = next(); l = { op, l, r: addExpr() }; } return l; }
    function addExpr() { let l = mulExpr(); while (peek() === '+' || peek() === '-') { const op = next(); l = { op, l, r: mulExpr() }; } return l; }
    function mulExpr() {
      let l = unaryExpr();
      while ((peek() === '*' || peek() === 'div' || peek() === 'mod') && isOpContext()) { const op = next(); l = { op: op === '*' ? 'mul' : op, l, r: unaryExpr() }; }
      return l;
    }
    function unaryExpr() { if (peek() === '-') { next(); return { op: 'neg', e: unaryExpr() }; } return unionExpr(); }
    function unionExpr() { let l = pathExpr(); while (peek() === '|') { next(); l = { op: 'union', l, r: pathExpr() }; } return l; }
    function isStepStart(tk) { return tk !== undefined && (tk === '.' || tk === '..' || tk === '@' || tk === '*' || /^[A-Za-z_]/.test(tk)); }
    function pathExpr() {
      const tk = peek();
      if (tk === '/' || tk === '//') {
        next();
        const steps = tk === '//' ? [{ axis: 'descendant-or-self', test: { type: 'node' }, preds: [] }] : [];
        if (tk === '//' || isStepStart(peek())) steps.push(...relPath());
        return { op: 'path', abs: true, steps };
      }
      const isFilter = tk !== undefined && (tk[0] === '"' || tk[0] === "'" || /^[\d.]/.test(tk) && tk !== '.' && tk !== '..' || tk === '(' || tk[0] === '$' || (/^[A-Za-z_]/.test(tk) && peek(1) === '(' && !['node', 'text', 'comment', 'processing-instruction'].includes(tk)));
      if (isFilter) {
        let e = primary();
        const preds = [];
        while (peek() === '[') { next(); preds.push(orExpr()); expect(']'); }
        if (preds.length) e = { op: 'filter', e, preds };
        if (peek() === '/' || peek() === '//') {
          const sep = next();
          const steps = sep === '//' ? [{ axis: 'descendant-or-self', test: { type: 'node' }, preds: [] }] : [];
          steps.push(...relPath());
          return { op: 'path', from: e, steps };
        }
        return e;
      }
      return { op: 'path', abs: false, steps: relPath() };
    }
    function relPath() {
      const steps = [step()];
      while (peek() === '/' || peek() === '//') {
        if (next() === '//') steps.push({ axis: 'descendant-or-self', test: { type: 'node' }, preds: [] });
        steps.push(step());
      }
      return steps;
    }
    function step() {
      if (peek() === '.') { next(); return { axis: 'self', test: { type: 'node' }, preds: [] }; }
      if (peek() === '..') { next(); return { axis: 'parent', test: { type: 'node' }, preds: [] }; }
      let axis = 'child';
      if (peek() === '@') { next(); axis = 'attribute'; }
      else if (AXES.includes(peek()) && peek(1) === '::') { axis = next(); next(); }
      const name = next();
      if (name === undefined) throw domError(`The string '${src}' is not a valid XPath expression.`, 'SyntaxError');
      let test;
      if (['node', 'text', 'comment', 'processing-instruction'].includes(name) && peek() === '(') { next(); if (peek() !== ')') next(); expect(')'); test = { type: name }; }
      else test = { type: 'name', name };
      const preds = [];
      while (peek() === '[') { next(); preds.push(orExpr()); expect(']'); }
      return { axis, test, preds };
    }
    function primary() {
      const tk = next();
      if (tk === '(') { const e = orExpr(); expect(')'); return e; }
      if (tk[0] === '"' || tk[0] === "'") return { op: 'lit', v: tk.slice(1, -1) };
      if (/^[\d.]/.test(tk)) return { op: 'num', v: parseFloat(tk) };
      if (tk[0] === '$') return { op: 'var', name: tk.slice(1) };
      expect('(');
      const args = [];
      if (peek() !== ')') { args.push(orExpr()); while (peek() === ',') { next(); args.push(orExpr()); } }
      expect(')');
      return { op: 'call', name: tk, args };
    }
    const e = orExpr();
    if (i < t.length) throw domError(`The string '${src}' is not a valid XPath expression.`, 'SyntaxError');
    return e;
  }
  // (By its type: what `DOMParser` makes of XML is no `XMLDocument` here.)
  const isHTMLDoc = (n) => { const d = n.nodeType === 9 ? n : n.ownerDocument; return !d || d.contentType === 'text/html'; };
  function nameMatches(node, name, attr) {
    if (name === '*') return attr ? true : node.nodeType === 1;
    const local = name.includes(':') ? name.split(':')[1] : name;
    if (attr) return node.name === name || node.localName === local;
    if (node.nodeType !== 1) return false;
    return isHTMLDoc(node) && node.namespaceURI === 'http://www.w3.org/1999/xhtml' ? node.localName === local.toLowerCase() : node.localName === local || node.nodeName === name;
  }
  function testNode(node, test, axis) {
    switch (test.type) {
      case 'node': return true;
      case 'text': return node.nodeType === 3 || node.nodeType === 4;
      case 'comment': return node.nodeType === 8;
      case 'processing-instruction': return node.nodeType === 7;
      default: return axis === 'attribute' ? nameMatches(node, test.name, true) : nameMatches(node, test.name, false);
    }
  }
  function axisNodes(node, axis) {
    const out = [];
    const parentOf = (n) => (n.nodeType === 2 ? n.ownerElement : n.parentNode);
    switch (axis) {
      case 'self': out.push(node); break;
      case 'child': for (let c = node.firstChild; c; c = c.nextSibling) out.push(c); break;
      case 'parent': { const p = parentOf(node); if (p) out.push(p); break; }
      case 'ancestor': case 'ancestor-or-self': { if (axis === 'ancestor-or-self') out.push(node); for (let p = parentOf(node); p; p = p.parentNode) out.push(p); break; }
      case 'descendant': case 'descendant-or-self': {
        if (axis === 'descendant-or-self') out.push(node);
        const walk = (n) => { for (let c = n.firstChild; c; c = c.nextSibling) { out.push(c); walk(c); } };
        if (node.nodeType !== 2) walk(node);
        break;
      }
      case 'following-sibling': if (node.nodeType !== 2) for (let s = node.nextSibling; s; s = s.nextSibling) out.push(s); break;
      case 'preceding-sibling': if (node.nodeType !== 2) for (let s = node.previousSibling; s; s = s.previousSibling) out.push(s); break;
      case 'following': {
        let n = node.nodeType === 2 ? node.ownerElement : node;
        if (node.nodeType !== 2) { while (n && !n.nextSibling) n = n.parentNode; n = n && n.nextSibling; }
        else n = n && (n.firstChild || (() => { let m = n; while (m && !m.nextSibling) m = m.parentNode; return m && m.nextSibling; })());
        while (n) { out.push(n); if (n.firstChild) n = n.firstChild; else { while (n && !n.nextSibling) n = n.parentNode; n = n && n.nextSibling; } }
        break;
      }
      case 'preceding': {
        const anc = new Set();
        for (let p = parentOf(node); p; p = p.parentNode) anc.add(p);
        const root = rootOf(node.nodeType === 2 ? node.ownerElement || node : node);
        const all = [];
        const walk = (n) => { for (let c = n.firstChild; c; c = c.nextSibling) { all.push(c); walk(c); } };
        walk(root);
        const stop = node.nodeType === 2 ? node.ownerElement : node;
        for (const n of all) { if (n === stop) break; if (!anc.has(n)) out.push(n); }
        out.reverse();
        break;
      }
      case 'attribute': if (node.nodeType === 1) for (const a of node.attributes) out.push(a); break;
      default: break;
    }
    return out;
  }
  const REVERSE = new Set(['ancestor', 'ancestor-or-self', 'preceding', 'preceding-sibling']);
  function compareXPathNodes(a, b) {
    if (a === b) return 0;
    const pa = a.nodeType === 2 ? a.ownerElement : a, pb = b.nodeType === 2 ? b.ownerElement : b;
    if (pa === pb) return a.nodeType === 2 ? 1 : -1;
    if (!pa || !pb) return 0;
    const pos = pa.compareDocumentPosition(pb);
    return pos & 4 ? -1 : pos & 2 ? 1 : 0;
  }
  function documentOrderByTraversal(nodes) {
    const trees = new Map(), detachedAttributes = [];
    for (const node of nodes) {
      const isAttribute = node.nodeType === 2;
      const anchor = isAttribute ? node.ownerElement : node;
      if (!anchor) {
        detachedAttributes.push(node);
        continue;
      }
      const root = rootOf(anchor);
      let wanted = trees.get(root);
      if (!wanted) trees.set(root, wanted = new Map());
      const entries = wanted.get(anchor);
      if (!entries) wanted.set(anchor, [node]);
      else if (isAttribute) entries.push(node);
      else entries.unshift(node);
    }
    const ordered = [];
    for (const root of Array.from(trees.keys()).sort(compareXPathNodes)) {
      const wanted = trees.get(root);
      if (wanted.size === 1) {
        for (const node of wanted.values().next().value) ordered.push(node);
        continue;
      }
      let remaining = wanted.size;
      for (let node = root; node && remaining; node = following(node, root)) {
        const entries = wanted.get(node);
        if (!entries) continue;
        for (const entry of entries) ordered.push(entry);
        remaining--;
      }
    }
    // Unowned attributes have no tree and can follow trees in input order.
    for (const node of detachedAttributes) ordered.push(node);
    return ordered;
  }
  function docOrder(nodes) {
    const uniq = Array.from(new Set(nodes));
    // Large node sets can visit a tree once instead of revisiting it from
    // compareDocumentPosition on every sort comparison.
    if (uniq.length >= 1024) {
      const ordered = documentOrderByTraversal(uniq);
      if (ordered.length === uniq.length) return ordered;
    }
    return uniq.sort(compareXPathNodes);
  }
  const strVal = (n) => (n.nodeType === 2 ? n.value : n.nodeType === 1 || n.nodeType === 9 || n.nodeType === 11 ? n.textContent || '' : n.nodeValue || '');
  const toStr = (v) => (Array.isArray(v) ? (v.length ? strVal(v[0]) : '') : typeof v === 'number' ? (Number.isInteger(v) ? String(v) : String(v)) : String(v));
  const toNum = (v) => (Array.isArray(v) ? Number(toStr(v).trim() || NaN) : typeof v === 'boolean' ? +v : typeof v === 'string' ? (v.trim() === '' ? NaN : Number(v.trim())) : v);
  const toBool = (v) => (Array.isArray(v) ? v.length > 0 : typeof v === 'string' ? v.length > 0 : typeof v === 'number' ? v !== 0 && !Number.isNaN(v) : !!v);
  function compare(op, a, b) {
    const cmp = (x, y) => {
      switch (op) {
        case '=': return x === y;
        case '!=': return x !== y;
        case '<': return toNum(x) < toNum(y);
        case '>': return toNum(x) > toNum(y);
        case '<=': return toNum(x) <= toNum(y);
        default: return toNum(x) >= toNum(y);
      }
    };
    const eq = op === '=' || op === '!=';
    if (Array.isArray(a) && Array.isArray(b)) return a.some((x) => b.some((y) => cmp(strVal(x), strVal(y))));
    if (Array.isArray(a) || Array.isArray(b)) {
      const [set, other, flip] = Array.isArray(a) ? [a, b, false] : [b, a, true];
      return set.some((n) => {
        const sv = typeof other === 'number' ? toNum(strVal(n)) : typeof other === 'boolean' ? toBool([n]) : strVal(n);
        return flip ? cmp(other, sv) : cmp(sv, other);
      }) || (typeof other === 'boolean' && eq && (flip ? cmp(other, toBool(set)) : cmp(toBool(set), other)) && set.length === 0);
    }
    if (eq) {
      if (typeof a === 'boolean' || typeof b === 'boolean') return cmp(toBool(a), toBool(b));
      if (typeof a === 'number' || typeof b === 'number') return cmp(toNum(a), toNum(b));
      return cmp(toStr(a), toStr(b));
    }
    return cmp(toNum(a), toNum(b));
  }
  function xeval(e, ctx) {
    switch (e.op) {
      case 'or': return toBool(xeval(e.l, ctx)) || toBool(xeval(e.r, ctx));
      case 'and': return toBool(xeval(e.l, ctx)) && toBool(xeval(e.r, ctx));
      case '=': case '!=': case '<': case '>': case '<=': case '>=': return compare(e.op, xeval(e.l, ctx), xeval(e.r, ctx));
      case '+': return toNum(xeval(e.l, ctx)) + toNum(xeval(e.r, ctx));
      case '-': return toNum(xeval(e.l, ctx)) - toNum(xeval(e.r, ctx));
      case 'mul': return toNum(xeval(e.l, ctx)) * toNum(xeval(e.r, ctx));
      case 'div': return toNum(xeval(e.l, ctx)) / toNum(xeval(e.r, ctx));
      case 'mod': return toNum(xeval(e.l, ctx)) % toNum(xeval(e.r, ctx));
      case 'neg': return -toNum(xeval(e.e, ctx));
      case 'lit': return e.v;
      case 'num': return e.v;
      case 'var': return (ctx.vars && ctx.vars[e.name]) ?? '';
      case 'union': { const l = xeval(e.l, ctx), r = xeval(e.r, ctx); if (!Array.isArray(l) || !Array.isArray(r)) throw new TypeError('The union operator requires node-sets.'); return docOrder(l.concat(r)); }
      case 'filter': { let set = xeval(e.e, ctx); if (!Array.isArray(set)) throw new TypeError('Predicates apply to node-sets.'); for (const p of e.preds) set = applyPred(set, p, ctx, false); return set; }
      case 'path': {
        let set;
        if (e.from) { set = xeval(e.from, ctx); if (!Array.isArray(set)) throw new TypeError('Path steps apply to node-sets.'); }
        else if (e.abs) { let r = ctx.node; while (r.parentNode) r = r.parentNode; if (r.nodeType === 2) r = rootOf(r.ownerElement); set = [r]; }
        else set = [ctx.node];
        for (const st of e.steps) {
          const out = [];
          for (const n of set) {
            let cand = axisNodes(n, st.axis).filter((c) => testNode(c, st.test, st.axis));
            for (const p of st.preds) cand = applyPred(cand, p, ctx, REVERSE.has(st.axis));
            out.push(...cand);
          }
          set = docOrder(out);
        }
        return set;
      }
      case 'call': return xcall(e, ctx);
      default: throw new TypeError('bad XPath expression');
    }
  }
  function applyPred(nodes, pred, ctx, reverse) {
    const size = nodes.length;
    return nodes.filter((n, i) => {
      const c = { node: n, pos: i + 1, size, vars: ctx.vars, resolver: ctx.resolver };
      const v = xeval(pred, c);
      return typeof v === 'number' ? v === c.pos : toBool(v);
    });
    // `reverse` axes are already produced in reverse document order.
  }
  function xcall(e, ctx) {
    const a = e.args.map((x) => () => xeval(x, ctx));
    const s0 = () => (e.args.length ? toStr(a[0]()) : strVal(ctx.node));
    switch (e.name) {
      case 'last': return ctx.size;
      case 'position': return ctx.pos;
      case 'count': { const v = a[0](); if (!Array.isArray(v)) throw new TypeError('count() requires a node-set.'); return v.length; }
      case 'id': { const v = a[0](); const ids = (Array.isArray(v) ? v.map(strVal).join(' ') : toStr(v)).split(/\s+/).filter(Boolean); const d = ctx.node.nodeType === 9 ? ctx.node : ctx.node.ownerDocument; return docOrder(ids.map((i) => d.getElementById(i)).filter(Boolean)); }
      case 'local-name': { const v = e.args.length ? a[0]() : [ctx.node]; const n = v[0]; return n ? (n.localName || '') : ''; }
      case 'namespace-uri': { const v = e.args.length ? a[0]() : [ctx.node]; const n = v[0]; return n && n.namespaceURI ? n.namespaceURI : ''; }
      case 'name': { const v = e.args.length ? a[0]() : [ctx.node]; const n = v[0]; return n ? (n.nodeType === 1 ? (isHTMLDoc(n) ? n.localName : n.nodeName) : n.nodeType === 2 ? n.name : '') : ''; }
      case 'string': return s0();
      case 'concat': return a.map((f) => toStr(f())).join('');
      case 'starts-with': return toStr(a[0]()).startsWith(toStr(a[1]()));
      case 'ends-with': return toStr(a[0]()).endsWith(toStr(a[1]()));
      case 'contains': return toStr(a[0]()).includes(toStr(a[1]()));
      case 'substring-before': { const s = toStr(a[0]()), t = toStr(a[1]()); const i = s.indexOf(t); return i < 0 ? '' : s.slice(0, i); }
      case 'substring-after': { const s = toStr(a[0]()), t = toStr(a[1]()); const i = s.indexOf(t); return i < 0 ? '' : s.slice(i + t.length); }
      case 'substring': {
        const s = toStr(a[0]()), start = Math.round(toNum(a[1]()));
        const len = e.args.length > 2 ? Math.round(toNum(a[2]())) : Infinity;
        let out = '';
        for (let i = 1; i <= s.length; i++) if (i >= start && i < start + len) out += s[i - 1];
        return out;
      }
      case 'string-length': return s0().length;
      case 'normalize-space': return s0().replace(/[\x20\t\r\n]+/g, ' ').trim();
      case 'translate': { const s = toStr(a[0]()), from = toStr(a[1]()), to = toStr(a[2]()); let out = ''; for (const ch of s) { const i = from.indexOf(ch); if (i < 0) out += ch; else if (i < to.length) out += to[i]; } return out; }
      case 'lower-case': return toStr(a[0]()).toLowerCase();
      case 'upper-case': return toStr(a[0]()).toUpperCase();
      case 'boolean': return toBool(a[0]());
      case 'not': return !toBool(a[0]());
      case 'true': return true;
      case 'false': return false;
      case 'lang': { const want = toStr(a[0]()).toLowerCase(); for (let n = ctx.node; n; n = n.parentNode) { const l = n.getAttribute && n.getAttribute('lang'); if (l) { const v = l.toLowerCase(); return v === want || v.startsWith(want + '-'); } } return false; }
      case 'number': return e.args.length ? toNum(a[0]()) : toNum(strVal(ctx.node));
      case 'sum': { const v = a[0](); return v.reduce((s, n) => s + toNum(strVal(n)), 0); }
      case 'floor': return Math.floor(toNum(a[0]()));
      case 'ceiling': return Math.ceil(toNum(a[0]()));
      case 'round': { const n = toNum(a[0]()); return Number.isNaN(n) || !Number.isFinite(n) ? n : Math.floor(n + 0.5); }
      default: throw domError(`Failed to execute 'evaluate' on 'Document': The function '${e.name}' is not supported.`, 'SyntaxError');
    }
  }

  class XPathResult {
    constructor() { ILLEGAL(); }
    get resultType() { return this[S].type; }
    get numberValue() { if (this[S].type !== 1) throw new TypeError("Failed to read the 'numberValue' property from 'XPathResult': The result type is not a number."); return this[S].value; }
    get stringValue() { if (this[S].type !== 2) throw new TypeError("Failed to read the 'stringValue' property from 'XPathResult': The result type is not a string."); return this[S].value; }
    get booleanValue() { if (this[S].type !== 3) throw new TypeError("Failed to read the 'booleanValue' property from 'XPathResult': The result type is not a boolean."); return this[S].value; }
    get singleNodeValue() { if (![8, 9].includes(this[S].type)) throw new TypeError("Failed to read the 'singleNodeValue' property from 'XPathResult': The result type is not a single node."); return this[S].nodes[0] || null; }
    get invalidIteratorState() { return false; }
    get snapshotLength() { if (![6, 7].includes(this[S].type)) throw new TypeError("Failed to read the 'snapshotLength' property from 'XPathResult': The result type is not a snapshot."); return this[S].nodes.length; }
    iterateNext() { if (![4, 5].includes(this[S].type)) throw new TypeError("Failed to execute 'iterateNext' on 'XPathResult': The result type is not an iterator."); return this[S].nodes[this[S].i++] || null; }
    snapshotItem(i) { if (![6, 7].includes(this[S].type)) throw new TypeError("Failed to execute 'snapshotItem' on 'XPathResult': The result type is not a snapshot."); return this[S].nodes[i] || null; }
  }
  consts(XPathResult, XP);
  tag(XPathResult, 'XPathResult');
  class XPathExpression {
    constructor() { ILLEGAL(); }
    evaluate(contextNode, type = 0, result = null) {
      if (!isNode(contextNode) && !(contextNode instanceof g.Attr)) throw new TypeError("Failed to execute 'evaluate' on 'XPathExpression': parameter 1 is not of type 'Node'.");
      const v = xeval(this[S].ast, { node: contextNode, pos: 1, size: 1, resolver: this[S].resolver });
      let t = Number(type) >>> 0;
      if (t === 0) t = Array.isArray(v) ? 4 : typeof v === 'number' ? 1 : typeof v === 'string' ? 2 : 3;
      const r = Object.create(XPathResult.prototype);
      const st = { type: t, i: 0, nodes: [], value: null };
      if (t === 1) st.value = toNum(v);
      else if (t === 2) st.value = toStr(v);
      else if (t === 3) st.value = toBool(v);
      else { if (!Array.isArray(v)) throw new TypeError("Failed to execute 'evaluate': The result is not a node set, and therefore cannot be converted to the desired type."); st.nodes = v; }
      hidden(r, S, st);
      void result;
      return r;
    }
  }
  tag(XPathExpression, 'XPathExpression');
  class XPathEvaluator {
    constructor() { return Object.create(new.target ? new.target.prototype : XPathEvaluator.prototype); }
    createExpression(expr, resolver = null) { const x = Object.create(XPathExpression.prototype); hidden(x, S, { ast: xparse(String(expr)), resolver }); return x; }
    createNSResolver(node) { return node; }
    evaluate(expr, context, resolver = null, type = 0, result = null) { return this.createExpression(expr, resolver).evaluate(context, type, result); }
  }
  tag(XPathEvaluator, 'XPathEvaluator');
  define('XPathResult', XPathResult);
  define('XPathExpression', XPathExpression);
  define('XPathEvaluator', XPathEvaluator);
  for (const k of ['createExpression', 'createNSResolver', 'evaluate']) method(g.Document, k, XPathEvaluator.prototype[k], true);

  // XSLT is not supported: the processor exists for feature detection and
  // its transforms produce no result.
  class XSLTProcessor {
    constructor() { const p = Object.create(new.target ? new.target.prototype : XSLTProcessor.prototype); hidden(p, S, { params: new Map(), sheet: null }); return p; }
    importStylesheet(node) { if (!isNode(node)) throw new TypeError("Failed to execute 'importStylesheet' on 'XSLTProcessor': parameter 1 is not of type 'Node'."); this[S].sheet = node; }
    transformToFragment() { return null; }
    transformToDocument() { return null; }
    setParameter(ns, name, value) { this[S].params.set(`${ns || ''}|${name}`, value); }
    getParameter(ns, name) { const k = `${ns || ''}|${name}`; return this[S].params.has(k) ? this[S].params.get(k) : null; }
    removeParameter(ns, name) { this[S].params.delete(`${ns || ''}|${name}`); }
    clearParameters() { this[S].params.clear(); }
    reset() { this[S].params.clear(); this[S].sheet = null; }
  }
  tag(XSLTProcessor, 'XSLTProcessor');
  define('XSLTProcessor', XSLTProcessor);

  // ------------------------------------------------- @@unscopables
  // [Unscopable] members of ParentNode / ChildNode (and Element.slot):
  // hidden from `with` scopes and inline event handlers.
  for (const [C, names] of [[g.Element, ['after', 'append', 'before', 'prepend', 'remove', 'replaceChildren', 'replaceWith', 'slot']],
    [g.CharacterData, ['after', 'before', 'remove', 'replaceWith']], [g.DocumentType, ['after', 'before', 'remove', 'replaceWith']],
    [g.Document, ['append', 'prepend', 'replaceChildren']], [g.DocumentFragment, ['append', 'prepend', 'replaceChildren']]]) {
    if (!C || Object.prototype.hasOwnProperty.call(C.prototype, Symbol.unscopables)) continue;
    const list = Object.create(null);
    for (const n of names) list[n] = true;
    Object.defineProperty(C.prototype, Symbol.unscopables, { value: list, configurable: true });
  }

  // ------------------------------------------- namespace lookup (DOM §4.4)
  {
    const XML_NS = 'http://www.w3.org/XML/1998/namespace';
    const XMLNS_NS = 'http://www.w3.org/2000/xmlns/';
    const nodeTypeOf = Object.getOwnPropertyDescriptor(g.Node.prototype, 'nodeType').get;
    const typeOf = (node) => {
      if (g.Attr && node instanceof g.Attr) return 2;
      try { return nodeTypeOf.call(node); } catch (e) { throw new TypeError('Illegal invocation'); }
    };
    const attrsOf = (el) => Array.from(el.attributes);
    // "Locate a namespace" for `prefix` (null: the default namespace).
    const locateNamespace = (node, prefix) => {
      switch (typeOf(node)) {
        case 1: {
          if (prefix === 'xml') return XML_NS;
          if (prefix === 'xmlns') return XMLNS_NS;
          if (node.namespaceURI !== null && node.prefix === prefix) return node.namespaceURI;
          for (const a of attrsOf(node)) {
            if (a.namespaceURI !== XMLNS_NS) continue;
            if ((a.prefix === 'xmlns' && a.localName === prefix) || (prefix === null && a.prefix === null && a.localName === 'xmlns')) return a.value === '' ? null : a.value;
          }
          const parent = node.parentElement;
          return parent ? locateNamespace(parent, prefix) : null;
        }
        case 9: { const root = node.documentElement; return root ? locateNamespace(root, prefix) : null; }
        case 10: case 11: return null;
        case 2: { const owner = node.ownerElement; return owner ? locateNamespace(owner, prefix) : null; }
        default: { const parent = node.parentElement; return parent ? locateNamespace(parent, prefix) : null; }
      }
    };
    // "Locate a namespace prefix" of `ns` for an element.
    const locatePrefix = (el, ns) => {
      if (el.namespaceURI === ns && el.prefix !== null) return el.prefix;
      for (const a of attrsOf(el)) if (a.prefix === 'xmlns' && a.value === ns) return a.localName;
      const parent = el.parentElement;
      return parent ? locatePrefix(parent, ns) : null;
    };
    const nullable = (v) => (v === undefined || v === null ? null : String(v));
    method(g.Node, 'lookupNamespaceURI', function lookupNamespaceURI(prefix) {
      typeOf(this);
      if (arguments.length < 1) throw new TypeError("Failed to execute 'lookupNamespaceURI' on 'Node': 1 argument required, but only 0 present.");
      prefix = nullable(prefix);
      return locateNamespace(this, prefix === '' ? null : prefix);
    });
    method(g.Node, 'isDefaultNamespace', function isDefaultNamespace(namespace) {
      typeOf(this);
      if (arguments.length < 1) throw new TypeError("Failed to execute 'isDefaultNamespace' on 'Node': 1 argument required, but only 0 present.");
      namespace = nullable(namespace);
      return locateNamespace(this, null) === (namespace === '' ? null : namespace);
    });
    method(g.Node, 'lookupPrefix', function lookupPrefix(namespace) {
      const type = typeOf(this);
      if (arguments.length < 1) throw new TypeError("Failed to execute 'lookupPrefix' on 'Node': 1 argument required, but only 0 present.");
      namespace = nullable(namespace);
      if (namespace === null || namespace === '') return null;
      switch (type) {
        case 1: return locatePrefix(this, namespace);
        case 9: { const root = this.documentElement; return root ? locatePrefix(root, namespace) : null; }
        case 10: case 11: return null;
        case 2: { const owner = this.ownerElement; return owner ? locatePrefix(owner, namespace) : null; }
        default: { const parent = this.parentElement; return parent ? locatePrefix(parent, namespace) : null; }
      }
    });
  }
})();
