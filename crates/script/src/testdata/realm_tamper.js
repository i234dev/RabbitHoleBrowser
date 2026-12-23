var seen = [];
// Every 16 or 32 byte buffer a replacement receives, for tests that learn a
// secret's value only afterwards.
var grabbed = [];
function tamper() {
  const g = globalThis;
  const apply = Reflect.apply, construct = Reflect.construct, ownKeys = Reflect.ownKeys;
  const descriptor = Object.getOwnPropertyDescriptor, define = Object.defineProperty, protoOf = Object.getPrototypeOf;
  const uncurry = Function.prototype.bind.bind(Function.prototype.call);
  const indexOf = uncurry(String.prototype.indexOf);
  const typedLength = uncurry(descriptor(protoOf(Uint8Array.prototype), 'length').get);
  const typedName = uncurry(descriptor(protoOf(Uint8Array.prototype), Symbol.toStringTag).get);
  const P = Proxy, U8 = Uint8Array;
  const isArray = Array.isArray;
  const typedBuffer = uncurry(descriptor(protoOf(Uint8Array.prototype), 'buffer').get);
  const bufferLength = uncurry(descriptor(ArrayBuffer.prototype, 'byteLength').get);
  let busy = false;
  const note = (what) => { seen[seen.length] = what; };
  const look = (what, v) => {
    if (typeof v === 'string') {
      if (indexOf(v, 'MARKER') >= 0 && (indexOf(v, '"t":') >= 0 || indexOf(v, '"d":') >= 0)) note(what + ':text');
    } else if (v !== null && typeof v === 'object') {
      let bytes = null;
      if (typedName(v) === 'Uint8Array') bytes = v;
      else if (typedName(v) === undefined) { try { bufferLength(v); bytes = new U8(v); } catch (e) {} }
      if (bytes !== null && (typedLength(bytes) === 16 || typedLength(bytes) === 32)) {
        let text = '';
        for (let i = 0; i < typedLength(bytes); i++) text += bytes[i] + ',';
        grabbed[grabbed.length] = text;
      }
      if (isArray(v) && v.length && v[0] !== null && typeof v[0] === 'object') {
        const first = v[0], message = descriptor(first, 'message');
        if (descriptor(first, 'kind') && message && typeof message.value === 'string' && indexOf(message.value, 'MARKER') >= 0) note(what + ':event');
        if (descriptor(first, 'key') && descriptor(first, 'value')) note(what + ':stored');
      }
      if (protoOf(v) === null && descriptor(v, 'serialize') && descriptor(v, 'deserialize')) note(what + ':codec');
      if (bytes !== null && typedLength(bytes) === 16) {
        v = bytes;
        let sevens = true;
        for (let i = 0; i < 16; i++) if (v[i] !== 7) sevens = false;
        if (sevens) note(what + ':key-bytes');
      } else if (protoOf(v) === null && (descriptor(v, 't') || descriptor(v, 'd'))) note(what + ':record');
      else if (descriptor(v, 'raw') && descriptor(v, 'usages')) note(what + ':key-record');
    }
  };
  const report = (what, self, args) => {
    if (busy) return;
    busy = true;
    look(what, self);
    for (let i = 0; i < args.length; i++) look(what, args[i]);
    busy = false;
  };
  const spy = (what, f) => {
    const s = { m() { report(what, this, arguments); return apply(f, this, arguments); } }.m;
    return s;
  };
  const targets = [Object, Object.prototype, Array, Array.prototype, String.prototype, Number.prototype, Map.prototype,
    Set.prototype, WeakMap.prototype, WeakSet.prototype, Function.prototype, Promise.prototype, Date.prototype,
    RegExp.prototype, Error.prototype, JSON, Reflect, protoOf(Uint8Array.prototype), protoOf(Uint8Array),
    ArrayBuffer.prototype, DataView.prototype, EventTarget.prototype, MessageEvent.prototype, Blob.prototype,
    MessagePort.prototype, BroadcastChannel.prototype, DOMException.prototype, protoOf([][Symbol.iterator]()),
    protoOf(new Map()[Symbol.iterator]()), protoOf(new Set()[Symbol.iterator]())];
  const skip = ['constructor', 'prototype', 'name', 'caller', 'callee', 'arguments', 'postMessage'];
  // `instanceof` answers come from the constructors' own Symbol.hasInstance.
  const hasInstance = Function.prototype[Symbol.hasInstance];
  const branded = [Uint8Array, ArrayBuffer, Object, Array, Map, Set, Promise, Error, Date, Blob, MessageEvent, DOMException, MessagePort];
  for (let i = 0; i < branded.length; i++) define(branded[i], Symbol.hasInstance, { value: spy('hasInstance', hasInstance), configurable: true });
  if (g.TextDecoder) targets.push(TextDecoder.prototype, TextEncoder.prototype);
  const names = [];
  for (let i = 0; i < targets.length; i++) {
    const keys = ownKeys(targets[i]);
    for (let j = 0; j < keys.length; j++) {
      let skipped = false;
      for (let s = 0; s < skip.length; s++) if (keys[j] === skip[s]) skipped = true;
      if (!skipped) names[names.length] = [targets[i], keys[j]];
    }
  }
  for (let i = 0; i < names.length; i++) {
    const target = names[i][0], key = names[i][1], d = descriptor(target, key);
    if (typeof d.value === 'function' && (d.writable || d.configurable)) {
      try { define(target, key, { value: spy(String(key), d.value), writable: d.writable, configurable: d.configurable, enumerable: d.enumerable }); } catch (e) {}
    } else if (d.configurable && (d.get || d.set)) {
      try { define(target, key, { get: d.get && spy(String(key), d.get), set: d.set && spy(String(key), d.set), configurable: true, enumerable: d.enumerable }); } catch (e) {}
    }
  }
  const members = ['t', 'v', 'd', 'id', 'k', 'b', 'x', 'm', 'w', 'h', 'raw', 'kind', 'ports', 'state', 'secret', 'seed',
    'handle', 'point', 'algorithmObject', 'usagesObject', 'platform', 'transferables', 'cryptoKey', 'offscreen',
    'windowMessageTransfer', 'encodeRecord', 'then', 'toJSON', 'response', 'record', 'entries', 'name', 'namedCurve', 'hash', 'length'];
  for (let i = 0; i < members.length; i++) {
    const key = members[i];
    if (descriptor(Object.prototype, key)) continue;
    define(Object.prototype, key, {
      configurable: true,
      get() { report('get ' + key, this, []); return undefined; },
      set(value) { report('set ' + key, this, [value]); define(this, key, { value, writable: true, enumerable: true, configurable: true }); },
    });
  }
  const globals = ['Object', 'Array', 'Map', 'Set', 'WeakMap', 'Uint8Array', 'ArrayBuffer', 'MessageEvent',
    'MessageChannel', 'DOMException', 'Blob', 'Promise', 'String', 'Number', 'Date', 'Error', 'TextDecoder', 'TextEncoder', 'URL'];
  for (let i = 0; i < globals.length; i++) {
    const name = globals[i], original = g[name];
    if (!original) continue;
    g[name] = new P(original, {
      construct(t, a, n) { report('new ' + name, undefined, a); return construct(t, a, n); },
      apply(t, self, a) { report(name, self, a); return apply(t, self, a); },
    });
  }
  const stringify = JSON.stringify, parse = JSON.parse;
  g.JSON = { stringify: spy('stringify', stringify), parse: spy('parse', parse) };
}
function sample() {
  const data = { secret: 'MARKER', list: [1, -0, NaN, , 'MARKER'], map: new Map([['MARKER', 1]]), set: new Set(['MARKER']),
    date: new Date(0), bytes: new Uint8Array([1, 2, 3]), error: new TypeError('MARKER'), big: 5n, nested: { a: {} } };
  data.self = data;
  return data;
}
function describe(x) {
  let map = '', set = '';
  x.map.forEach((v, k) => { map += k + '=' + v; });
  x.set.forEach((v) => { set += v; });
  return [x.secret, x.list.length, 1 / x.list[1], x.list[2], 3 in x.list, x.list[4], map, set, x.date.getTime(),
    x.bytes[0] + x.bytes[1] + x.bytes[2], x.error.name, x.error.message, typeof x.big, x.self === x].join();
}
