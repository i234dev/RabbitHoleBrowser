// Nested browsing contexts as seen from one realm: WindowProxy objects for
// other frames (`parent`, `top`, `frames[i]`, `iframe.contentWindow`,
// `event.source`), cross-realm `postMessage` with structured cloning.
// Evaluated once per realm; `post(targetId, data, targetOrigin)` and
// `info(id, what, index)` are natives implemented by the engine.
(function (post, info, bridgeNamespace, encodeBlob, decodeBlob, encodeBytes, decodeBytes, encodeRecord, decodeRecord, brandOf, decodeByteList, encodeModule, decodeModule) {
  'use strict';
  if (typeof bridgeNamespace !== 'string' || !bridgeNamespace) throw new TypeError('Missing frame bridge namespace');
  const SELF = info(-1, 'self', 0);
  const shareWindows = info(SELF, 'sharedEnabled', 0);
  // Everything this file calls while it handles its own records is bound
  // now, before any script of the page runs: a page that replaces a global,
  // a prototype method, an accessor or a symbol never sees a record, a slot
  // or the encoded form, and cannot feed text to the decoder.
  const uncurry = Function.prototype.bind.bind(Function.prototype.call);
  const ObjectC = Object, ArrayC = Array, MapC = Map, SetC = Set, DateC = Date, RegExpC = RegExp, NumberC = Number, StringC = String;
  const BigIntC = BigInt, TypeErrorC = TypeError, WeakSetC = WeakSet, SymbolIterator = Symbol.iterator;
  const isArray = Array.isArray, arrayFrom = Array.from, isInteger = Number.isInteger, isFiniteNumber = Number.isFinite, sameValue = Object.is;
  const isLength = (n) => isInteger(n) && n >= 0;
  const keysOf = Object.keys, ownDescriptor = Object.getOwnPropertyDescriptor, apply = Reflect.apply;
  const hasOwn = uncurry(Object.prototype.hasOwnProperty), inherits = uncurry(Object.prototype.isPrototypeOf);
  const objectToString = uncurry(Object.prototype.toString);
  const mapGet = uncurry(Map.prototype.get), mapSet = uncurry(Map.prototype.set), mapHas = uncurry(Map.prototype.has);
  const mapDelete = uncurry(Map.prototype.delete), mapForEach = uncurry(Map.prototype.forEach);
  const mapSize = uncurry(ownDescriptor(Map.prototype, 'size').get);
  const setAdd = uncurry(Set.prototype.add), setHas = uncurry(Set.prototype.has), setForEach = uncurry(Set.prototype.forEach);
  const weakSetAdd = uncurry(WeakSet.prototype.add), weakSetHas = uncurry(WeakSet.prototype.has);
  const weakGet = uncurry(WeakMap.prototype.get), weakSet = uncurry(WeakMap.prototype.set), weakHas = uncurry(WeakMap.prototype.has);
  const startsWith = uncurry(String.prototype.startsWith), indexOf = uncurry(String.prototype.indexOf);
  const stringSlice = uncurry(String.prototype.slice), split = uncurry(String.prototype.split);
  const arrayShift = uncurry(Array.prototype.shift);
  const regExpExec = uncurry(RegExp.prototype.exec), dateTime = uncurry(Date.prototype.getTime);
  const regExpSource = uncurry(ownDescriptor(RegExp.prototype, 'source').get);
  const regExpFlags = [['d', 'hasIndices'], ['g', 'global'], ['i', 'ignoreCase'], ['m', 'multiline'], ['s', 'dotAll'], ['u', 'unicode'], ['v', 'unicodeSets'], ['y', 'sticky']]
    .map(([letter, name]) => { const d = ownDescriptor(RegExp.prototype, name); return d && [letter, uncurry(d.get)]; }).filter(Boolean);
  const numberValue = uncurry(Number.prototype.valueOf), stringValue = uncurry(String.prototype.valueOf);
  const booleanValue = uncurry(Boolean.prototype.valueOf), bigintValue = uncurry(BigInt.prototype.valueOf);
  const bigintText = uncurry(BigInt.prototype.toString);
  const TypedArrayProto = Object.getPrototypeOf(Uint8Array.prototype);
  const viewBuffer = uncurry(ownDescriptor(TypedArrayProto, 'buffer').get), viewOffset = uncurry(ownDescriptor(TypedArrayProto, 'byteOffset').get);
  const viewLength = uncurry(ownDescriptor(TypedArrayProto, 'length').get), viewByteLength = uncurry(ownDescriptor(TypedArrayProto, 'byteLength').get);
  const dataViewBuffer = uncurry(ownDescriptor(DataView.prototype, 'buffer').get), dataViewOffset = uncurry(ownDescriptor(DataView.prototype, 'byteOffset').get);
  const dataViewLength = uncurry(ownDescriptor(DataView.prototype, 'byteLength').get);
  const Uint8ArrayC = Uint8Array, Uint8ClampedArrayC = Uint8ClampedArray;
  // The only constructors the decoder knows.
  const VIEWS = { __proto__: null };
  for (const C of [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array,
    typeof Float16Array === 'function' ? Float16Array : null, Float32Array, Float64Array, BigInt64Array, BigUint64Array, DataView]) {
    if (C) VIEWS[C.name] = C;
  }
  const ERRORS = { __proto__: null };
  for (const C of [Error, EvalError, RangeError, ReferenceError, SyntaxError, TypeError, URIError]) ERRORS[C.name] = C;
  // Interfaces that are installed after this file (see init).
  let DOMExceptionC, MessageEventC, dispatch, unclonable = [];

  const ids = new WeakMap();
  // Structured cloning creates own data properties; its internal buffers
  // and destination objects must not invoke inherited setters.
  const defineData = Object.defineProperty;
  const put = (o, k, value) => defineData(o, k, { __proto__: null, value, writable: true, enumerable: true, configurable: true });
  const append = (a, value) => put(a, a.length, value);
  // ECMAScript globals a same-origin frame's WindowProxy exposes (served
  // from this realm, see windowFor).
  const BUILTINS = new Set(['JSON', 'Math', 'Reflect', 'Atomics', 'Intl', 'Object', 'Function', 'Array', 'String', 'Number', 'Boolean',
    'Symbol', 'BigInt', 'Date', 'RegExp', 'Error', 'TypeError', 'RangeError', 'SyntaxError', 'ReferenceError', 'EvalError', 'URIError',
    'AggregateError', 'Map', 'Set', 'WeakMap', 'WeakSet', 'WeakRef', 'FinalizationRegistry', 'Promise', 'Proxy', 'ArrayBuffer',
    'SharedArrayBuffer', 'DataView', 'Int8Array', 'Uint8Array', 'Uint8ClampedArray', 'Int16Array', 'Uint16Array', 'Int32Array',
    'Uint32Array', 'Float32Array', 'Float64Array', 'BigInt64Array', 'BigUint64Array', 'parseInt', 'parseFloat', 'isNaN', 'isFinite',
    'encodeURI', 'encodeURIComponent', 'decodeURI', 'decodeURIComponent', 'escape', 'unescape', 'NaN', 'Infinity', 'undefined',
    'Iterator']);
  const sameOrigin = (id) => info(id, 'document', 0) !== null;

  function cloneError(what) {
    const msg = "Failed to execute 'postMessage': " + what + ' could not be cloned.';
    return DOMExceptionC ? new DOMExceptionC(msg, 'DataCloneError') : new TypeErrorC(msg);
  }

  // Called once the other interfaces exist, before any page script.
  function init() {
    DOMExceptionC = globalThis.DOMException;
    MessageEventC = globalThis.MessageEvent;
    if (globalThis.EventTarget) dispatch = uncurry(globalThis.EventTarget.prototype.dispatchEvent);
    for (const name of ['Node', 'EventTarget', 'Event', 'MessageChannel']) {
      const C = globalThis[name];
      if (C) append(unclonable, C.prototype);
    }
  }

  const bufferLength = uncurry(ownDescriptor(ArrayBuffer.prototype, 'byteLength').get);
  const bufferDetached = uncurry(ownDescriptor(ArrayBuffer.prototype, 'detached').get);
  const transferBuffer = uncurry(ArrayBuffer.prototype.transfer);
  const transferableFor = (v) => {
    const list = codec.transferables;
    for (let i = 0; i < list.length; i++) if (list[i].is(v)) return list[i];
    return null;
  };
  const listed = (list, v) => {
    for (let i = 0; i < list.length; i++) if (list[i] === v) return true;
    return false;
  };
  // The transfer list, as an array of this file's own.
  function transferList(value) {
    if (value == null) return [];
    const sequence = typeof value === 'object' && !(SymbolIterator in value) ? value.transfer : value;
    if (sequence === undefined) return [];
    if (sequence === null || typeof sequence[SymbolIterator] !== 'function') throw new TypeErrorC('Expected a transfer sequence');
    const entries = apply(arrayFrom, ArrayC, [sequence]);
    const seen = new SetC();
    for (let i = 0; i < entries.length; i++) {
      const entry = entries[i];
      if (setHas(seen, entry)) throw cloneError('Duplicate transferable');
      setAdd(seen, entry);
      if (codec.isPort(entry) || codec.offscreen.has(entry) || transferableFor(entry)) continue;
      try { bufferLength(entry); } catch (_) { throw cloneError('Non-transferable object'); }
    }
    return entries;
  }

  const tagName = (v) => stringSlice(objectToString(v), 8, -1);

  // ---- structured clone
  // The walk builds a tree of records without prototypes; a native encoder
  // turns it into the wire text (JSON) and a native decoder reads it back.
  // `ports` (optional): a Map from transferred MessagePorts to their index
  // in the transfer list; those ports may appear in the value and are
  // rebuilt from deserialize's `ports` array. Other ports cannot be cloned.
  // `windows` (scripting calls into another same-origin realm only, never
  // postMessage/structuredClone): WindowProxies cross by reference as
  // { t: 'win', f: frame id } instead of failing with DataCloneError.
  const HOLE = { __proto__: null, t: 'h' };
  // `storage` is the forStorage flag of StructuredSerializeInternal.
  function walk(value, ports, offscreen, windows, transferred, storage) {
    const pendingCanvases = [];
    const seen = new MapC();
    let next = 0;
    function enc(v) {
      switch (typeof v) {
        case 'undefined': return { __proto__: null, t: 'u' };
        case 'boolean': case 'string': return v;
        case 'number':
          if (isFiniteNumber(v) && !sameValue(v, -0)) return v;
          return { __proto__: null, t: 'n', v: sameValue(v, -0) ? '-0' : StringC(v) };
        case 'bigint': return { __proto__: null, t: 'b', v: bigintText(v) };
        case 'symbol': throw cloneError('Symbol()');
        case 'function': throw cloneError(stringSlice(StringC(v), 0, 40));
      }
      if (v === null) return null;
      if (windows && (v === g || weakHas(ids, v))) {
        const f = v === g ? SELF : weakGet(ids, v);
        return { __proto__: null, t: 'win', f: f < 0 ? SELF : f };
      }
      if (weakHas(ids, v)) throw cloneError('#<Window>');
      if (mapHas(seen, v)) return { __proto__: null, t: 'ref', id: mapGet(seen, v) };
      const id = next++;
      mapSet(seen, v, id);
      if (transferred && mapHas(transferred, v)) {
        const slot = mapGet(transferred, v);
        return slot.record = { __proto__: null, t: 'pl', id, k: 'xfer', v: null };
      }
      if (codec.offscreen.has(v)) {
        if (!offscreen || !setHas(offscreen, v)) throw cloneError('OffscreenCanvas without transfer');
        const record = { __proto__: null, t: 'canvas', id };
        append(pendingCanvases, [v, record]);
        return record;
      }
      if (codec.cryptoKey) {
        const key = codec.cryptoKey.encode(v);
        if (key !== null) return { __proto__: null, t: 'ck', id, v: key };
      }
      // Serializable platform objects of other modules (ImageBitmap,
      // ImageData): { kind, ... } records.
      const platform = codec.platform;
      for (let i = 0; i < platform.length; i++) {
        const r = platform[i].encode(v);
        if (r !== null) return { __proto__: null, t: 'pl', id, k: platform[i].kind, v: r };
      }
      const blob = encodeBlob(v);
      if (blob !== null) return { __proto__: null, t: 'blob', id, v: blob };
      // What the object is, from the engine: never from a property of it.
      const tag = brandOf(v);
      switch (tag) {
        case 'Array': {
          // Holes stay holes; other own enumerable properties are copied too.
          const length = v.length;
          const items = new ArrayC(length);
          let present = 0;
          for (let i = 0; i < length; i++) {
            if (hasOwn(v, i)) { put(items, i, enc(v[i])); present++; } else put(items, i, HOLE);
          }
          const keys = keysOf(v);
          if (keys.length === present) return { __proto__: null, t: 'a', id, v: items, l: length };
          const extra = [];
          for (let i = 0; i < keys.length; i++) {
            const k = keys[i];
            if (StringC(k >>> 0) !== k || (k >>> 0) >= length) append(extra, [k, enc(v[k])]);
          }
          return { __proto__: null, t: 'a', id, v: items, l: length, p: extra };
        }
        case 'Date': return { __proto__: null, t: 'd', id, v: dateTime(v) };
        case 'RegExp': {
          let flags = '';
          for (let i = 0; i < regExpFlags.length; i++) if (regExpFlags[i][1](v)) flags += regExpFlags[i][0];
          return { __proto__: null, t: 'r', id, s: regExpSource(v), f: flags };
        }
        case 'Boolean': return { __proto__: null, t: 'w', id, k: tag, v: booleanValue(v) };
        case 'Number': return { __proto__: null, t: 'w', id, k: tag, v: enc(numberValue(v)) };
        case 'String': return { __proto__: null, t: 'w', id, k: tag, v: stringValue(v) };
        case 'BigInt': return { __proto__: null, t: 'w', id, k: tag, v: enc(bigintValue(v)) };
        case 'Map': {
          // (The entries are those present before any of them is cloned.)
          const entries = [];
          mapForEach(v, (val, key) => append(entries, [key, val]));
          const e = [];
          for (let i = 0; i < entries.length; i++) append(e, [enc(entries[i][0]), enc(entries[i][1])]);
          return { __proto__: null, t: 'm', id, v: e };
        }
        case 'Set': {
          const entries = [];
          setForEach(v, (val) => append(entries, val));
          const e = [];
          for (let i = 0; i < entries.length; i++) append(e, enc(entries[i]));
          return { __proto__: null, t: 's', id, v: e };
        }
        case 'ArrayBuffer': {
          if (bufferDetached(v)) throw cloneError('ArrayBuffer');
          return { __proto__: null, t: 'ab', id, s: encodeBytes(v) };
        }
        case 'Error': {
          const record = { __proto__: null, t: 'e', id, n: StringC(v.name) };
          const desc = ownDescriptor(v, 'message');
          if (desc && hasOwn(desc, 'value')) record.m = StringC(desc.value);
          const cause = ownDescriptor(v, 'cause');
          if (cause && hasOwn(cause, 'value')) record.c = enc(cause.value);
          return record;
        }
        case 'DOMException': return { __proto__: null, t: 'e', id, n: StringC(v.name), m: StringC(v.message), dom: 1 };
        case 'DataView': {
          const buffer = dataViewBuffer(v);
          return { __proto__: null, t: 'ta', id, k: tag, b: enc(buffer), o: dataViewOffset(v), l: dataViewLength(v) };
        }
        case 'Object': case 'Unclonable': break;
        case 'WebAssembly.Module':
          if (storage) throw cloneError(tag);
          return { __proto__: null, t: 'wm', id, v: encodeModule(v) };
        // No serialization steps: only a cross-origin isolated realm may
        // share memory, and none here is. (A scripted call into another
        // realm, `windows`, is not a structured clone and still passes it.)
        case 'SharedArrayBuffer':
          if (!windows) throw cloneError(tag);
          break;
        default: {
          // A typed array.
          const buffer = viewBuffer(v);
          try {
            bufferLength(buffer);
          } catch (_) {
            // Shared memory: the bytes are copied.
            return { __proto__: null, t: 'ta', id, k: tag, v: new Uint8ArrayC(buffer, viewOffset(v), viewByteLength(v)) };
          }
          return { __proto__: null, t: 'ta', id, k: tag, b: enc(buffer), o: viewOffset(v), l: viewLength(v) };
        }
      }
      if (codec.isPort(v)) {
        if (!ports || !mapHas(ports, v)) throw cloneError(tagName(v));
        return { __proto__: null, t: 'port', id, i: mapGet(ports, v) };
      }
      if (transferableFor(v)) throw cloneError(tagName(v));
      // The standard's serialization refuses these. A scripted call or property
      // access (`windows`) is not one, and hands them over as plain objects.
      if (tag === 'Unclonable' && !windows) throw cloneError(tagName(v));
      for (let i = 0; i < unclonable.length; i++) if (inherits(unclonable[i], v)) throw cloneError(tagName(v));
      const props = [];
      const keys = keysOf(v);
      for (let i = 0; i < keys.length; i++) append(props, [keys[i], enc(v[keys[i]])]);
      return { __proto__: null, t: 'o', id, v: props };
    }
    const encoded = enc(value);
    // Snapshot after visiting the full graph: a later getter may resize the canvas.
    for (let i = 0; i < pendingCanvases.length; i++) pendingCanvases[i][1].size = codec.canvasSize(pendingCanvases[i][0]);
    return encoded;
  }
  const serialize = (value, ports, offscreen, windows, storage) => encodeRecord(walk(value, ports, offscreen, windows, null, storage));

  function deserialize(text, ports, remote = false, windows = false) {
    const objs = new MapC();
    function dec(x) {
      if (x === null || typeof x !== 'object') return x;
      if (remote) {
        // A renderer can forge the clone wire format. Accept data records
        // and indices into the independently delivered port list. No
        // platform factories, other transfer handles, constructors
        // outside the fixed tables or sizes independent of the wire payload.
        switch (x.t) {
          case 'a':
            if (!isArray(x.v) || x.l !== x.v.length) throw cloneError('Array');
            break;
          case 'ab':
            if (!isArray(x.v) && typeof x.s !== 'string') throw cloneError('ArrayBuffer');
            break;
          case 'o': case 'm': case 's':
            if (!isArray(x.v)) throw cloneError('Collection');
            break;
          case 'port':
            if (!ports || !isInteger(x.i) || x.i < 0 || x.i >= ports.length) throw cloneError('MessagePort');
            break;
          case 'ta':
            // (A view's buffer is checked once decoded, below.)
            if (!VIEWS[x.k] || (x.b === undefined ? !isArray(x.v) : !isLength(x.o) || (x.l !== undefined && !isLength(x.l)))) throw cloneError('ArrayBufferView');
            break;
          case 'e':
            if (typeof x.n !== 'string' || (x.m !== undefined && typeof x.m !== 'string')) throw cloneError('Error');
            break;
          case 'r':
            if (typeof x.s !== 'string' || typeof x.f !== 'string') throw cloneError('RegExp');
            break;
          case 'u': case 'n': case 'b': case 'ref': case 'd': case 'w': break;
          default: throw cloneError('Unsupported cross-process value');
        }
      }
      let out;
      switch (x.t) {
        case 'u': return undefined;
        case 'n': return x.v === '-0' ? -0 : NumberC(x.v);
        case 'b': return BigIntC(x.v);
        case 'ref': return mapGet(objs, x.id);
        case 'port': out = ports ? ports[x.i] : undefined; break;
        case 'win': return windows ? windowFor(x.f) ?? undefined : undefined;
        case 'canvas': out = codec.receiveCanvas(x.size); break;
        case 'a': {
          out = new ArrayC(x.l || 0); mapSet(objs, x.id, out);
          const items = x.v;
          for (let i = 0; i < items.length; i++) {
            const e = items[i];
            if (!(e && typeof e === 'object' && e.t === 'h')) put(out, i, dec(e));
          }
          const extra = x.p;
          if (extra) for (let i = 0; i < extra.length; i++) put(out, extra[i][0], dec(extra[i][1]));
          return out;
        }
        case 'd': out = new DateC(x.v); break;
        case 'r': out = new RegExpC(x.s, x.f); break;
        case 'w': out = ObjectC(dec(x.v)); break;
        case 'm': {
          out = new MapC(); mapSet(objs, x.id, out);
          const entries = x.v;
          for (let i = 0; i < entries.length; i++) mapSet(out, dec(entries[i][0]), dec(entries[i][1]));
          return out;
        }
        case 's': {
          out = new SetC(); mapSet(objs, x.id, out);
          const entries = x.v;
          for (let i = 0; i < entries.length; i++) setAdd(out, dec(entries[i]));
          return out;
        }
        case 'wm': out = decodeModule(x.v); break;
        case 'blob': out = decodeBlob(x.v[0], x.v[1], x.v[2], x.v[3]); break;
        case 'ab': out = typeof x.s === 'string' ? decodeBytes(x.s) : decodeByteList(x.v); break;
        case 'ck': out = codec.cryptoKey ? codec.cryptoKey.decode(x.v) : undefined; break;
        case 'pl': {
          const platform = codec.platform;
          for (let i = 0; i < platform.length; i++) {
            if (platform[i].kind !== x.k) continue;
            // Pixel lists become typed arrays here: constructing one from
            // an array would run the page's iterator over the record.
            const r = x.v;
            if ((x.k === 'ImageData' || x.k === 'ImageBitmap') && isArray(r.d)) r.d = new Uint8ClampedArrayC(decodeByteList(r.d));
            out = platform[i].decode(r);
            break;
          }
          break;
        }
        case 'ta': {
          const C = VIEWS[x.k];
          if (!C) throw cloneError('Unknown view type');
          if (x.b === undefined) {
            const buffer = decodeByteList(x.v);
            out = new C(buffer);
          } else {
            const buffer = dec(x.b);
            // Anything else here would be read as a length.
            if (remote && brandOf(buffer) !== 'ArrayBuffer') throw cloneError('ArrayBufferView');
            out = new C(buffer, x.o, x.l);
          }
          break;
        }
        case 'e': {
          if (x.dom && DOMExceptionC) { out = new DOMExceptionC(x.m, x.n); break; }
          const Kind = ERRORS[x.n] || ERRORS.Error;
          out = x.m === undefined ? new Kind() : new Kind(x.m);
          mapSet(objs, x.id, out);
          if ('c' in x) defineData(out, 'cause', { __proto__: null, value: dec(x.c), writable: true, configurable: true, enumerable: false });
          return out;
        }
        case 'o': {
          out = {}; mapSet(objs, x.id, out);
          const props = x.v;
          for (let i = 0; i < props.length; i++) put(out, props[i][0], dec(props[i][1]));
          return out;
        }
        default: return undefined;
      }
      mapSet(objs, x.id, out);
      return out;
    }
    return dec(decodeRecord(text));
  }

  // ---- WindowProxy for another frame
  // The properties of a cross-origin Window (HTML §7.2.3.3); any other
  // access throws a SecurityError.
  const CROSS_ORIGIN_WINDOW_KEYS = new Set(['window', 'self', 'location', 'close', 'closed', 'focus', 'blur', 'frames', 'length', 'top', 'opener', 'parent', 'postMessage']);
  function crossOriginError(key) {
    const name = typeof key === 'symbol' ? key.toString() : String(key);
    const msg = "Blocked a frame from accessing a cross-origin frame (property '" + name + "').";
    return typeof DOMException === 'function' ? new DOMException(msg, 'SecurityError') : new TypeError(msg);
  }
  function targetOriginOf(arg) {
    if (arg && typeof arg === 'object') return arg.targetOrigin === undefined ? '/' : String(arg.targetOrigin);
    return arg === undefined ? '/' : String(arg);
  }

  function windowMessageTransfer(options, transfer) {
    const list = transfer === undefined ? options?.transfer : transfer;
    if (list === null) throw new TypeError('Expected a transfer sequence');
    return list;
  }

  // postMessage to frame `id` from this realm (through the engine: the
  // message is cloned into the target realm, ports are bridged).
  function postToFrame(id, message, targetOrigin, transfer) {
    const origin = targetOriginOf(targetOrigin);
    const options = targetOrigin && typeof targetOrigin === 'object' ? targetOrigin : undefined;
    const list = windowMessageTransfer(options, transfer);
    const packet = pack(message, list);
    if (packet.ports.length) sendPacket(id, '', packet, origin);
    else post(id, encodeRecord({ __proto__: null, t: 'msg', d: packet.d, ports: [] }), origin);
  }

  function windowFor(id) {
    if (id === undefined || id === null || id < 0) return null;
    if (id === SELF) return globalThis;
    let p = info(id, 'cachedProxy', 0);
    if (p) return p;
    const documentBinding = info(id, 'watchProxyDocument', 0);
    // Keep the proxy stable as the active document changes. The currently
    // shared window is available only while its origin is accessible.
    let lastShared = shareWindows ? info(id, 'shared', documentBinding) || undefined : undefined;
    function sharedWindow() {
      if (!shareWindows) return undefined;
      const current = info(id, 'shared', documentBinding);
      if (current) lastShared = current;
      else if (!info(id, 'closed', 0)) lastShared = undefined;
      return lastShared;
    }
    const location = {
      get href() {
        if (!sameOrigin(id)) throw new DOMException('Cannot read a cross-origin Location', 'SecurityError');
        return info(id, 'href', 0);
      },
      set href(v) { info(id, 'navigate', String(v)); },
      assign(v) { info(id, 'navigate', String(v)); },
      replace(v) { info(id, 'navigate', String(v)); },
      reload() {
        const href = location.href;
        // Reloading the initial blank document must leave its iframe's
        // pending attribute navigation alone.
        const current = href.split('#', 1)[0];
        if (href && current !== 'about:blank') {
          info(id, current.split('?', 1)[0] === 'about:srcdoc' ? 'reload' : 'navigate', href);
        }
      },
      toString() { return this.href; },
    };
    function navigationResult() {
      // The navigating document cannot observe a reload or navigation
      // promise settle after a cross-document commit.
      return { committed: new Promise(() => {}), finished: new Promise(() => {}) };
    }
    const navigation = {
      reload() {
        location.reload();
        return navigationResult();
      },
      navigate(url) {
        if (!sameOrigin(id)) throw new DOMException('Cannot navigate through a cross-origin Navigation', 'SecurityError');
        location.assign(url);
        return navigationResult();
      },
    };
    function updateHistory(replace, args) {
      if (!sameOrigin(id)) throw new DOMException('Cannot access a cross-origin History', 'SecurityError');
      // The state is serialized; the title and URL arguments are strings.
      for (let i = 1; i < args.length && i < 3; i++) if (args[i] !== undefined && args[i] !== null) args[i] = `${args[i]}`;
      info(id, 'history', replace, serialize(args, undefined, undefined, false, true));
    }
    const history = {
      pushState(...args) { updateHistory(false, args); },
      replaceState(...args) { updateHistory(true, args); },
    };
    for (const key of ['protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'origin']) {
      const descriptor = { enumerable: true, get() { return new URL(location.href)[key]; } };
      if (key !== 'origin') descriptor.set = function (value) {
        const url = new URL(location.href);
        url[key] = value;
        location.href = url.href;
      };
      Object.defineProperty(location, key, descriptor);
    }
    const target = {
      postMessage(message, targetOrigin, transfer) { postToFrame(id, message, targetOrigin, transfer); },
      focus() {}, blur() {}, close() { info(id, 'close', 0); },
      get screenX() { const live = sharedWindow(); return live ? live.screenX : sameOrigin(id) ? foreignValue(id, 'screenX') : 0; },
      get screenY() { const live = sharedWindow(); return live ? live.screenY : sameOrigin(id) ? foreignValue(id, 'screenY') : 0; },
      addEventListener(...args) { return sharedWindow()?.addEventListener(...args); },
      removeEventListener(...args) { return sharedWindow()?.removeEventListener(...args); },
      dispatchEvent(event) { return sharedWindow()?.dispatchEvent(event) ?? true; },
      get window() { return p; },
      get self() { return p; },
      get frames() { return p; },
      get parent() { return windowFor(info(id, 'parent', 0)); },
      get top() { return windowFor(info(id, 'top', 0)); },
      get opener() {
        const live = sharedWindow();
        if (live) {
          const value = live.opener;
          return value !== null && typeof value === 'object' ? info(id, 'observeWindow', value) : value;
        }
        const o = info(id, 'opener', 0);
        return o < 0 ? null : windowFor(o);
      },
      get length() { return info(id, 'length', 0); },
      get closed() { return info(id, 'closed', 0); },
      get location() { return sharedWindow()?.location ?? location; },
      get document() {
        const doc = documentBinding ? info(id, 'proxyDocument', documentBinding) : info(id, 'document', 0);
        // A document of another origin (an opaque one included) is not exposed.
        if (doc === null && info(id, 'crossOrigin', 0)) throw new DOMException('Blocked a frame from accessing a cross-origin frame.', 'SecurityError');
        return doc;
      },
      // Same-origin frames: style queries of the frame's document.
      getComputedStyle(el, pseudo) { return (sharedWindow() || g).getComputedStyle(el, pseudo); },
      // Same-origin frames: the frame document's selection.
      getSelection() { const d = info(id, 'document', 0); return d ? d.getSelection() : null; },
      set location(v) { info(id, 'navigate', String(v)); },
    };
    Object.defineProperty(target, Symbol.toStringTag, { value: 'Window' });
    const local = new Set();
    let abortSignal;
    p = new Proxy(target, {
      get(t, key) {
        // (A discarded context keeps answering as the last document did.)
        if (!CROSS_ORIGIN_WINDOW_KEYS.has(key) && !sameOrigin(id) && !info(id, 'closed', 0)) {
          if (key === 'then' || key === Symbol.toStringTag || key === Symbol.hasInstance || key === Symbol.isConcatSpreadable) return undefined;
          if (!(typeof key === 'string' && key !== '' && String(Number(key) >>> 0) === key)) {
            // Named frames (`parent.frames['name']`) are not cross-origin properties
            // either, but an existing named child stays reachable below.
            if (typeof key === 'symbol' || info(id, 'named', key) < 0) throw crossOriginError(key);
          }
        }
        if (typeof key === 'string' && key !== '' && String(Number(key) >>> 0) === key) {
          const child = info(id, 'child', Number(key));
          return child < 0 ? undefined : windowFor(child);
        }
        if (Object.prototype.hasOwnProperty.call(t, key)) return t[key];
        const shared = sharedWindow();
        if (shared) {
          if (key === 'globalThis') return p;
          const value = Reflect.get(shared, key, shared);
          // A named child can come from the foreign Window's own lookup.
          // Return the same WindowProxy as indexed access in this realm.
          return value !== null && typeof value === 'object' ? info(id, 'observeWindow', value) : value;
        }
        // A same-origin frame's window is a Window: this realm's interface
        // stands in for the frame's (see below), so code that checks
        // `frame.contentWindow.constructor` sees Window, not Object.
        if (key === 'constructor' && typeof g.Window === 'function' && sameOrigin(id)) return g.Window;
        if (key in t) return t[key];
        // A same-origin frame's own globals (JSON, Array, ...): the frame
        // runs in another realm, so this realm's pristine built-ins stand
        // in for them (scripts take JSON / Array from a fresh about:blank
        // iframe to avoid a page's patched ones).
        if (BUILTINS.has(key) && sameOrigin(id)) return g[key];
        // Interface objects (DOMException, Element, Event, ...): a
        // same-origin frame's nodes are reflected in this realm with this
        // realm's prototypes, so this realm's interfaces stand in for the
        // frame's (`frame.contentWindow.DOMException`, `instanceof`).
        if (typeof key === 'string' && /^[A-Z]/.test(key) && typeof g[key] === 'function' && sameOrigin(id)) {
          // The signal is wrapped locally, but its timeout belongs to the
          // frame that supplied the interface.
          if (key === 'AbortSignal') {
            abortSignal = info(id, 'abortSignal', abortSignal);
            return abortSignal;
          }
          return g[key];
        }
        if (typeof key === 'string' && key !== '') {
          // Named access to a child frame (`parent.frames['name']`).
          const child = info(id, 'named', key);
          if (child >= 0) return windowFor(child);
          if (sameOrigin(id)) {
            if (key === 'frameElement') return info(id, 'frameElement', 0);
            if (key === 'navigation') return navigation;
            if (key === 'history') return history;
            // DOM interfaces: the frame's nodes are reached through this
            // realm's wrappers (and its prototypes), so its interface
            // objects are this realm's (`new frame.contentWindow.MouseEvent`
            // makes an event that dispatches into the frame).
            if (/^[A-Z]/.test(key) && typeof g[key] === 'function' && key !== 'Function') return g[key];
            return foreignValue(id, key);
          }
        }
        return undefined;
      },
      getPrototypeOf(t) {
        const shared = sharedWindow();
        if (shared) return Object.getPrototypeOf(shared);
        return typeof g.Window === 'function' && sameOrigin(id) ? g.Window.prototype : Object.getPrototypeOf(t);
      },
      has(t, key) {
        if (key in t) return true;
        const shared = sharedWindow();
        if (shared) return key in shared;
        return typeof key === 'string' && sameOrigin(id) && !!info(id, 'has', key);
      },
      set(t, key, v) {
        if (key === 'location') { info(id, 'navigate', String(v)); return true; }
        const shared = sharedWindow();
        if (shared && !info(id, 'closed', 0)) return Reflect.set(shared, key, v, shared);
        if (!sameOrigin(id)) throw new DOMException('Cannot write a cross-origin Window property', 'SecurityError');
        if (typeof key !== 'string') return false;
        // Primitives cross into the frame's realm, where its setters run.
        // Objects, functions and nodes cannot cross without losing their
        // identity (or at all): they stay on this realm's window object.
        if (v === null || (typeof v !== 'object' && typeof v !== 'function')) {
          if (local.delete(key)) delete t[key];
          return !!info(id, 'set', key, serialize(v));
        }
        if (!(key in t) || local.has(key)) { local.add(key); t[key] = v; return true; }
        return Reflect.set(t, key, v);
      },
    });
    weakSet(ids, p, id);
    info(id, 'cacheProxy', p, target, documentBinding);
    return p;
  }

  // ---- scripting a same-origin frame's realm (the engine runs these
  // requests synchronously there; values cross as structured clones,
  // nodes as this realm's wrappers of the frame's nodes)
  const FN = '\u0000function';
  const foreignFns = new Map();
  function foreignValue(id, key) {
    const r = info(id, 'global', key);
    if (r === FN) {
      const cacheKey = id + ':' + key;
      let f = foreignFns.get(cacheKey);
      if (!f) {
        f = function (...args) { return fromForeign(info(id, 'call', key, serialize(args, undefined, undefined, true))); };
        foreignFns.set(cacheKey, f);
      }
      return f;
    }
    return fromForeign(r);
  }
  function fromForeign(r) {
    if (typeof r === 'string') { try { return deserialize(r, undefined, false, true); } catch (e) { return undefined; } }
    return r;
  }
  // In the frame: `foreignGet(name)` / `foreignCall(name, args)` answer a
  // node (as is), the function marker, or a serialized clone.
  function toForeign(v) {
    if (typeof v === 'function') return [];
    if (typeof Node === 'function' && v instanceof Node) return v;
    if (typeof g.Range === 'function' && v instanceof g.Range) return v;
    try { return serialize(v, undefined, undefined, true); } catch (e) { return undefined; }
  }
  const setProperty = Reflect.set;
  function foreignSet(name, value) { return setProperty(g, name, deserialize(value)); }
  function foreignHas(name) { return name in g; }
  function foreignGet(name) { return toForeign(g[name]); }
  function foreignCall(name, args) {
    const f = g[name];
    if (typeof f !== 'function') throw new TypeError(name + ' is not a function');
    return toForeign(f.apply(g, deserialize(args, undefined, false, true)));
  }
  function foreignHistory(replace, args) {
    const history = g.history;
    const method = replace ? history.replaceState : history.pushState;
    Reflect.apply(method, history, deserialize(args));
  }
  // Re-create an event from another realm and dispatch it at `node`.
  function foreignDispatch(node, iface, type, init) {
    const C = typeof g[iface] === 'function' && /Event$/.test(iface) ? g[iface] : Event;
    let opts = {};
    try { opts = JSON.parse(init); } catch (e) {}
    let ev;
    try { ev = new C(type, opts); } catch (e) { ev = new Event(type, opts); }
    return node.dispatchEvent(ev);
  }
  // The init dictionary of an event (its own members), as JSON.
  const INIT_KEYS = ['bubbles', 'cancelable', 'composed', 'detail', 'key', 'code', 'keyCode', 'which', 'charCode', 'location', 'repeat',
    'isComposing', 'ctrlKey', 'shiftKey', 'altKey', 'metaKey', 'clientX', 'clientY', 'screenX', 'screenY', 'movementX', 'movementY',
    'button', 'buttons', 'deltaX', 'deltaY', 'deltaZ', 'deltaMode', 'data', 'inputType', 'pointerId', 'pointerType', 'isPrimary',
    'width', 'height', 'pressure', 'tiltX', 'tiltY', 'twist', 'animationName', 'elapsedTime', 'pseudoElement', 'propertyName',
    'oldURL', 'newURL', 'persisted', 'state', 'newState', 'oldState'];
  function eventInit(ev) {
    const o = {};
    for (const k of INIT_KEYS) {
      let v;
      try { v = ev[k]; } catch (e) { continue; }
      if (v === undefined || typeof v === 'function' || (typeof v === 'object' && v !== null)) continue;
      o[k] = v;
    }
    if (ev.detail !== null && typeof ev.detail === 'object') { try { o.detail = JSON.parse(JSON.stringify(ev.detail)); } catch (e) {} }
    let iface = 'Event';
    try { iface = ev.constructor && ev.constructor.name || Object.prototype.toString.call(ev).slice(8, -1); } catch (e) {}
    return [iface, JSON.stringify(o)];
  }

  // ---- this window's frame accessors
  const g = globalThis;
  const own = {
    parent: () => windowFor(info(SELF, 'parent', 0)),
    top: () => windowFor(info(SELF, 'top', 0)),
    length: () => info(SELF, 'length', 0),
  };
  const replaceableOwn = (name, get) => defineData(g, name, {
    get,
    set(value) {
      const receiver = this === null || this === undefined ? g : this;
      if (receiver !== g) throw new TypeError('Illegal invocation');
      defineData(receiver, name, { __proto__: null, value, writable: true, enumerable: true, configurable: true });
    },
    configurable: true, enumerable: true,
  });
  replaceableOwn('parent', own.parent);
  // top is not [Replaceable]; the old shared loop incorrectly gave it a setter.
  Object.defineProperty(g, 'top', { get: own.top, set: undefined, configurable: true, enumerable: true });
  // Own-frame named access is handled by Window's named properties
  // object (webidl.js), using the live document instead of stale own
  // getters installed as a side effect of reading frames or length.
  const framesDesc = Object.getOwnPropertyDescriptor(g, 'frames');
  if (!framesDesc || framesDesc.configurable) {
    replaceableOwn('frames', () => g);
  }
  replaceableOwn('length', own.length);
  // Test automation: the frame id of the popup that is the top-level
  // context of `w`, or -1.
  defineData(g, '__rhAuxRoot', { __proto__: null, value(w) {
    const t = w.top;
    const id = t === g ? SELF : weakGet(ids, t);
    return id !== undefined && id >= 0 && info(id, 'isAux', 0) ? id : -1;
  }, writable: true, enumerable: false, configurable: true });
  // An auxiliary browsing context (a popup opened by window.open) is its
  // own top-level context: it reports its opener and can close itself.
  if (info(SELF, 'isAux', 0)) {
    const closeSelf = { close() { info(SELF, 'close', 0); } }.close;
    defineData(g, 'close', { __proto__: null, value: closeSelf, writable: true, enumerable: true, configurable: true });
    defineData(g, 'closed', { get() { return info(SELF, 'closed', 0); }, set: undefined, configurable: true, enumerable: true });
    defineData(g, 'name', {
      get() { return info(SELF, 'name', 0) ?? ''; },
      set(value) { info(SELF, 'setName', String(value)); },
      configurable: true, enumerable: true,
    });
    defineData(g, 'opener', {
      get() { const o = info(SELF, 'opener', 0); return o < 0 ? null : windowFor(o); },
      set(value) {
        if (value === null) info(SELF, 'disown', 0);
        defineData(g, 'opener', { __proto__: null, value, writable: true, enumerable: true, configurable: true });
      },
      configurable: true, enumerable: true,
    });
  }
  for (let i = 0; i < 16; i++) {
    Object.defineProperty(g, String(i), {
      get() { const c = info(SELF, 'child', i); return c < 0 ? undefined : windowFor(c); },
      configurable: true,
    });
  }

  // The serializer, for the worker message routing (messaging.js,
  // worker.js; removed from the global after startup).
  function pack(value, transfer, sourcePort) {
    const list = transferList(transfer);
    if (sourcePort !== undefined && listed(list, sourcePort)) throw cloneError('Source MessagePort');
    const ports = [];
    const index = new MapC();
    // Transferable platform objects (streams): their transfer steps run once
    // nothing else can fail, so a failure leaves none of them moved.
    let transferred = null;
    const streams = [];
    for (let i = 0; i < list.length; i++) {
      const item = list[i];
      if (codec.isPort(item)) { mapSet(index, item, ports.length); append(ports, item); continue; }
      const t = transferableFor(item);
      if (!t) continue;
      const slot = { __proto__: null, item, transferable: t, record: null };
      if (!transferred) transferred = new MapC();
      mapSet(transferred, item, slot);
      append(streams, slot);
    }
    let offscreen = null;
    if (list.length) {
      offscreen = new SetC();
      for (let i = 0; i < list.length; i++) setAdd(offscreen, list[i]);
    }
    const record = walk(value, mapSize(index) ? index : null, offscreen, false, transferred);
    // Payload getters may throw, detach or lock an entry while the graph is
    // walked: everything is checked again before anything moves.
    for (let i = 0; i < list.length; i++) {
      const item = list[i];
      if (transferred && mapHas(transferred, item)) mapGet(transferred, item).transferable.check(item);
      else if (codec.offscreen.has(item)) codec.checkCanvasTransfer(item);
      else if (codec.isPort(item) ? codec.portDetached(item) : bufferDetached(item)) throw cloneError('Detached transferable');
    }
    // A record that cannot be encoded fails here, before a stream is taken:
    // the second encoding only adds the streams' identifiers.
    const encoded = () => {
      try { return encodeRecord(record); } catch (_) { throw cloneError('Value'); }
    };
    let d = encoded();
    for (let i = 0; i < streams.length; i++) {
      const id = streams[i].transferable.take(streams[i].item);
      if (streams[i].record) streams[i].record.v = id;
    }
    if (streams.length) d = encoded();
    for (let i = 0; i < list.length; i++) {
      const item = list[i];
      if (transferred && mapHas(transferred, item)) continue;
      if (codec.offscreen.has(item)) codec.detachCanvas(item);
      else if (!codec.isPort(item)) transferBuffer(item);
    }
    for (let i = 0; i < ports.length; i++) put(ports, i, codec.movePort(ports[i]));
    return { __proto__: null, d, ports };
  }
  const offscreenSet = new WeakSetC();
  const offscreen = { __proto__: null, add: (v) => { weakSetAdd(offscreenSet, v); }, has: (v) => weakSetHas(offscreenSet, v) };
  // StructuredSerializeForStorage, then deserialization in this realm.
  const storageClone = (value) => deserialize(serialize(value, undefined, undefined, false, true));
  const codec = { __proto__: null, init, serialize, deserialize, pack, storageClone, windowMessageTransfer, offscreen, isPort: () => false, platform: [], transferables: [],
    encodeRecord, decodeRecord };
  Object.defineProperty(g, '__rhClone', { value: codec, configurable: true });
  // (Geometry objects register their serialization in prelude.js.)

  // structuredClone with the same algorithm as postMessage.
  Object.defineProperty(g, 'structuredClone', {
    value: function structuredClone(value, options = {}) {
      // Called on another window of this agent (a same-origin frame's):
      // the clone belongs to that window's realm.
      if (this !== undefined && this !== null && this !== g && objectToString(this) === '[object Window]' && typeof this.structuredClone === 'function') {
        return apply(this.structuredClone, this, arguments);
      }
      const packet = pack(value, options == null ? undefined : options.transfer);
      return deserialize(packet.d, packet.ports);
    },
    writable: true, configurable: true,
  });

  // ---- MessagePorts transferred to another frame. An empty target denotes
  // a Window message. The clone follows the first newline. Local messages
  // keep their sending header; for isolated frames the browser replaces it
  // with a delivery header and allocates receiver-local names (ports.rs).
  const bridges = new MapC();
  let nextBridge = 0;
  // A WindowProxy survives navigation. The old port does not. Reclaim
  // stale bridges in batches, including when a peer vanished without close().
  // The browser revokes the underlying route immediately at detach time.
  let sweepAt = 32;
  function sweep(count) {
    if (!count || (mapSize(bridges) < sweepAt && mapSize(bridges) + count <= 1024)) return;
    mapForEach(bridges, (b, key) => {
      if (info(b.frame, 'closed', 0) || b.nav !== info(b.frame, 'portNavigation', 0)) {
        mapDelete(bridges, key);
        codec.disconnectPort(b.port);
      }
    });
    sweepAt = mapSize(bridges) + 32;
  }
  function sendPacket(frame, target, packet, origin) {
    sweep(packet.ports.length);
    let line = '@s' + target;
    for (let i = 0; i < packet.ports.length; i++) {
      const key = 'l' + bridgeNamespace + ':' + nextBridge++;
      attach(packet.ports[i], key, frame);
      line += ',' + key;
    }
    post(frame, line + '\n' + packet.d, origin);
  }

  function attach(port, key, frame) {
    mapSet(bridges, key, { __proto__: null, port, frame, nav: info(frame, 'portNavigation', 0) });
    codec.forwardPort(port, packet => {
      if (mapHas(bridges, key)) sendPacket(frame, key, packet, '*');
    }, () => {
      if (mapDelete(bridges, key)) post(frame, '@s' + key + '\n', '*');
    });
  }

  function dispatchMessage(data, origin, source, ports) {
    dispatch(g, new MessageEventC('message', { __proto__: null, data, origin, source: windowFor(source), ports }));
  }

  function dispatchMessageError(origin, source) {
    dispatch(g, new MessageEventC('messageerror', { __proto__: null, data: null, origin, source: windowFor(source), ports: [] }));
  }

  const REMOTE_KEY = /^r[1-9][0-9]{0,19}$/, LOCAL_KEY = /^l[1-9][0-9]{0,19}:[0-9]{1,20}$/;
  function receivePacket(text, origin, source, remote) {
    if (!startsWith(text, remote ? '@d' : '@s')) return;
    const end = indexOf(text, '\n');
    if (end < 2) return;
    // (A string separator: nothing of a RegExp is looked up.)
    const keys = split(stringSlice(text, 2, end), ','), target = arrayShift(keys);
    const bridge = target ? mapGet(bridges, target) : null;
    if (target && (!bridge || bridge.frame !== source)) return;
    const d = stringSlice(text, end + 1);
    if (!d) {
      if (bridge && !keys.length) {
        mapDelete(bridges, target);
        codec.disconnectPort(bridge.port);
      }
      return;
    }
    if (!bridge && !keys.length) return;
    if (remote && keys.length > 32) return;
    sweep(keys.length);
    if (remote && keys.length && mapSize(bridges) + keys.length > 1024) return;
    const unique = new SetC();
    for (let i = 0; i < keys.length; i++) {
      const key = keys[i];
      if (setHas(unique, key) || mapHas(bridges, key) || regExpExec(remote ? REMOTE_KEY : LOCAL_KEY, key) === null) return;
      setAdd(unique, key);
    }
    const pairs = [], ports = [];
    for (let i = 0; i < keys.length; i++) {
      append(pairs, codec.newChannel());
      append(ports, pairs[i].port1);
    }
    let value, data = d, unreadable = false;
    try {
      if (!bridge || remote) value = deserialize(d, ports, remote);
      // A packet may subsequently cross a local frame or worker bridge.
      // Rebuild the graph from the restricted decoder's result before
      // letting any local consumer see it, including a port not yet started.
      if (remote && bridge) {
        const index = new MapC();
        for (let i = 0; i < ports.length; i++) mapSet(index, ports[i], i);
        data = serialize(value, index);
      }
    } catch (e) { unreadable = true; }
    if (unreadable) {
      // The receiver is told, and takes no ports. (A port's receiving end
      // fails to read the empty record and fires messageerror itself.)
      if (bridge) codec.enqueuePeer(bridge.port, { __proto__: null, d: '', ports: [] });
      else dispatchMessageError(origin, source);
      return;
    }
    for (let i = 0; i < keys.length; ++i) attach(pairs[i].port2, keys[i], source);
    if (bridge) codec.enqueuePeer(bridge.port, { __proto__: null, d: data, ports });
    else dispatchMessage(value, origin, source, ports);
  }

  function deliver(text, origin, source, remote) {
    if (startsWith(text, '@')) return receivePacket(text, origin, source, remote);
    let env;
    try { env = decodeRecord(text); } catch (e) { return; }
    if (!env || env.t !== 'msg' || typeof env.d !== 'string' ||
        !isArray(env.ports) || env.ports.length !== 0) return;
    let value;
    try { value = deserialize(env.d, [], remote); } catch (e) { dispatchMessageError(origin, source); return; }
    dispatchMessage(value, origin, source, []);
  }

  return { serialize, deserialize, windowFor, deliver, postToFrame, foreignGet, foreignSet, foreignHas, foreignCall, foreignHistory, foreignDispatch, eventInit,
    registerWindow(proxy) { weakSet(ids, proxy, -1); } };
})
