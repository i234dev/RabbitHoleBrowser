// Web Cryptography: Crypto, CryptoKey and SubtleCrypto. This file only
// defines the interfaces; the algorithms (crypto_impl.js) are compiled the
// first time a SubtleCrypto method, SubtleCrypto.supports or a CryptoKey
// serialization needs them. CryptoKey and SubtleCrypto are [SecureContext].
(function () {
  'use strict';
  const g = globalThis;
  const N = g.__rhNative, codec = g.__rhClone;
  const native = g.crypto;
  const nativeRandom = native.getRandomValues.bind(native);
  const nativeUUID = native.randomUUID.bind(native);
  const QuotaError = g.QuotaExceededError;
  const secure = !!g.isSecureContext;
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const define = (name, value) => Object.defineProperty(g, name, { value, writable: true, configurable: true });

  // Intrinsics for crypto_impl.js, which is compiled after page scripts.
  const uncurry = Function.prototype.call.bind.bind(Function.prototype.call);
  const defineData = Object.defineProperty;
  const U8 = Uint8Array, P = Promise;
  const typed = Object.getPrototypeOf(U8.prototype);
  const getter = (proto, name) => uncurry(Object.getOwnPropertyDescriptor(proto, name).get);
  const typedBuffer = getter(typed, 'buffer'), typedOffset = getter(typed, 'byteOffset'), typedLength = getter(typed, 'length');
  const append = (list, value) => {
    defineData(list, list.length, { __proto__: null, value, writable: true, enumerable: true, configurable: true });
  };
  const view = (bytes, start, end) => {
    const length = typedLength(bytes);
    const from = start === undefined ? 0 : start > length ? length : start;
    const to = end === undefined || end > length ? length : end;
    return new U8(typedBuffer(bytes), typedOffset(bytes) + from, to > from ? to - from : 0);
  };
  const setBytes = uncurry(typed.set);
  const encoder = new TextEncoder(), encode = uncurry(TextEncoder.prototype.encode);
  const then = uncurry(P.prototype.then);
  // A promise of ours: settling it consults no constructor the page can set.
  const own = (promise) => defineData(promise, 'constructor', { __proto__: null, value: undefined });
  const I = {
    __proto__: null,
    Uint8Array: U8, TypeError, DOMException, apply: Reflect.apply,
    floor: Math.floor, ceil: Math.ceil, min: Math.min, trunc: Math.trunc, isFinite: Number.isFinite,
    keysOf: Object.keys, jsonParse: JSON.parse, jsonStringify: JSON.stringify,
    encodeText: (text) => encode(encoder, text),
    charCodeAt: uncurry(String.prototype.charCodeAt), fromCharCode: String.fromCharCode, stringSlice: uncurry(String.prototype.slice),
    view, setBytes, append,
    copyOf: (bytes) => { const out = new U8(typedLength(bytes)); setBytes(out, bytes); return out; },
    prepend: (list, value) => {
      for (let i = list.length; i > 0; i--) list[i] = list[i - 1];
      list[0] = value;
    },
    isUint8Array: (value) => isBytes(value),
    typedTag: uncurry(Object.getOwnPropertyDescriptor(typed, Symbol.toStringTag).get),
    typedBuffer, viewBuffer: getter(DataView.prototype, 'buffer'), abLength: getter(ArrayBuffer.prototype, 'byteLength'),
    objectTag: uncurry(Object.prototype.toString), iteratorSymbol: Symbol.iterator,
    newPromise: (executor) => own(new P(executor)),
    then: (promise, map) => then(promise, map),
    resolved: P.resolve.bind(P), rejected: P.reject.bind(P),
  };

  // ------------------------------------------------------------ CryptoKey
  const slots = new WeakMap();
  const record = WeakMap.prototype.get.bind(slots);
  const remember = WeakMap.prototype.set.bind(slots);
  const slot = (key) => {
    const r = record(key);
    if (!r) throw new TypeError("Illegal invocation: not a CryptoKey");
    return r;
  };
  class CryptoKey {
    constructor() { ILLEGAL(); }
    get type() { return slot(this).type; }
    get extractable() { return slot(this).extractable; }
    get algorithm() { return slot(this).algorithmObject; }
    get usages() { return slot(this).usagesObject; }
  }
  tag(CryptoKey, 'CryptoKey');
  const keysOf = Object.keys;
  function copyAlgorithm(a) {
    // Members are defined, not assigned: no accessor of the page's takes part.
    const out = {};
    const names = keysOf(a);
    for (let i = 0; i < names.length; i++) {
      const v = a[names[i]];
      const value = isBytes(v) ? I.copyOf(v) : v && typeof v === 'object' ? copyAlgorithm(v) : v;
      defineData(out, names[i], { __proto__: null, value, writable: true, enumerable: true, configurable: true });
    }
    return out;
  }
  // Secret bytes become an opaque native handle, which also holds whether they
  // may be exported; a second native handle holds what the key may be used for.
  const hasOwn = Function.prototype.call.bind(Object.prototype.hasOwnProperty);
  const createObject = Object.create, freeze = Object.freeze;
  const keyPrototype = CryptoKey.prototype;
  const ByteArray = Uint8Array;
  const isBytes = Function.prototype[Symbol.hasInstance].bind(ByteArray);
  const hidden = (x) => (isBytes(x) ? N.keySecret(x) : x);
  const PARTS = ['secret', 'seed', 'handle'];
  const copyList = (list) => {
    const out = [];
    for (let i = 0; i < list.length; i++) append(out, list[i]);
    return out;
  };
  // r: { type, extractable, algorithm, usages, raw }
  function makeKey(r) {
    const key = createObject(keyPrototype);
    const extractable = !!r.extractable;
    let raw = r.type === 'secret' ? hidden(r.raw) : r.raw;
    if (raw !== null && typeof raw === 'object' && !isBytes(raw)) {
      N.keySeal(raw, extractable, r.algorithm.name, r.usages);
      for (let i = 0; i < PARTS.length; i++) {
        const name = PARTS[i];
        if (!hasOwn(raw, name)) continue;
        raw[name] = hidden(raw[name]);
        N.keySeal(raw[name], extractable, r.algorithm.name, r.usages);
      }
    }
    remember(key, {
      __proto__: null, type: r.type, extractable, algorithm: r.algorithm, usages: r.usages, raw,
      state: N.keyState(extractable, r.usages, r.algorithm.name),
      algorithmObject: copyAlgorithm(r.algorithm), usagesObject: freeze(copyList(r.usages)),
    });
    return key;
  }

  let impl = null;
  const api = () => impl || (impl = N.cryptoImpl()({ N, I, makeKey, record, random: nativeRandom, isSubtle: (v) => v === subtle }));

  // ----------------------------------------------------------- SubtleCrypto
  class SubtleCrypto {
    constructor() { ILLEGAL(); }
    encrypt(algorithm, key, data) { return api().method('encrypt', this, arguments); }
    decrypt(algorithm, key, data) { return api().method('decrypt', this, arguments); }
    sign(algorithm, key, data) { return api().method('sign', this, arguments); }
    verify(algorithm, key, signature, data) { return api().method('verify', this, arguments); }
    digest(algorithm, data) { return api().method('digest', this, arguments); }
    generateKey(algorithm, extractable, keyUsages) { return api().method('generateKey', this, arguments); }
    deriveKey(algorithm, baseKey, derivedKeyType, extractable, keyUsages) { return api().method('deriveKey', this, arguments); }
    deriveBits(algorithm, baseKey) { return api().method('deriveBits', this, arguments); }
    importKey(format, keyData, algorithm, extractable, keyUsages) { return api().method('importKey', this, arguments); }
    exportKey(format, key) { return api().method('exportKey', this, arguments); }
    wrapKey(format, key, wrappingKey, wrapAlgorithm) { return api().method('wrapKey', this, arguments); }
    unwrapKey(format, wrappedKey, unwrappingKey, unwrapAlgorithm, unwrappedKeyAlgorithm, extractable, keyUsages) { return api().method('unwrapKey', this, arguments); }
    encapsulateKey(encapsulationAlgorithm, encapsulationKey, sharedKeyAlgorithm, extractable, keyUsages) { return api().method('encapsulateKey', this, arguments); }
    encapsulateBits(encapsulationAlgorithm, encapsulationKey) { return api().method('encapsulateBits', this, arguments); }
    decapsulateKey(decapsulationAlgorithm, decapsulationKey, ciphertext, sharedKeyAlgorithm, extractable, keyUsages) { return api().method('decapsulateKey', this, arguments); }
    decapsulateBits(decapsulationAlgorithm, decapsulationKey, ciphertext) { return api().method('decapsulateBits', this, arguments); }
    getPublicKey(key, keyUsages) { return api().method('getPublicKey', this, arguments); }
    static supports(operation, algorithm) { return api().supports(arguments); }
  }
  tag(SubtleCrypto, 'SubtleCrypto');
  const subtle = Object.create(SubtleCrypto.prototype);

  // CryptoKey objects are serializable (structuredClone, postMessage, IDB).
  if (codec && secure) {
    codec.cryptoKey = {
      encode: (v) => record(v) ? api().serialize(record(v)) : null,
      decode: (data) => api().deserialize(data),
    };
  }

  // --------------------------------------------------------------- Crypto
  class Crypto {
    constructor() { ILLEGAL(); }
    getRandomValues(array) {
      if (this !== cryptoObject) throw new TypeError('Illegal invocation');
      if (arguments.length < 1) throw new TypeError("Failed to execute 'getRandomValues' on 'Crypto': 1 argument required, but only 0 present.");
      return nativeRandom(array, QuotaError);
    }
    randomUUID() {
      if (this !== cryptoObject) throw new TypeError('Illegal invocation');
      return nativeUUID();
    }
  }
  tag(Crypto, 'Crypto');
  if (secure) {
    const { get } = Object.getOwnPropertyDescriptor({
      get subtle() {
        if (this !== cryptoObject) throw new TypeError('Illegal invocation');
        return subtle;
      },
    }, 'subtle');
    Object.defineProperty(Crypto.prototype, 'subtle', { get, enumerable: true, configurable: true });
    define('CryptoKey', CryptoKey);
    define('SubtleCrypto', SubtleCrypto);
  }
  const cryptoObject = Object.create(Crypto.prototype);
  define('Crypto', Crypto);
  const { get } = Object.getOwnPropertyDescriptor({
    get crypto() {
      if (this !== undefined && this !== null && this !== g) throw new TypeError('Illegal invocation');
      return cryptoObject;
    },
  }, 'crypto');
  Object.defineProperty(g, 'crypto', { get, configurable: true, enumerable: true });
})();
