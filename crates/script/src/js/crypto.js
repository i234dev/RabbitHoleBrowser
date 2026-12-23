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
  function copyAlgorithm(a) {
    const out = {};
    for (const k of Object.keys(a)) {
      const v = a[k];
      out[k] = v instanceof Uint8Array ? v.slice() : v && typeof v === 'object' ? copyAlgorithm(v) : v;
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
  // r: { type, extractable, algorithm, usages, raw }
  function makeKey(r) {
    const key = createObject(keyPrototype);
    const extractable = !!r.extractable;
    let raw = r.type === 'secret' ? hidden(r.raw) : r.raw;
    if (raw !== null && typeof raw === 'object' && !isBytes(raw)) {
      N.keySeal(raw, extractable);
      for (let i = 0; i < PARTS.length; i++) {
        const name = PARTS[i];
        if (!hasOwn(raw, name)) continue;
        raw[name] = hidden(raw[name]);
        N.keySeal(raw[name], extractable);
      }
    }
    remember(key, {
      __proto__: null, type: r.type, extractable, algorithm: r.algorithm, usages: r.usages, raw,
      state: N.keyState(extractable, r.usages),
      algorithmObject: copyAlgorithm(r.algorithm), usagesObject: freeze(r.usages.slice()),
    });
    return key;
  }

  let impl = null;
  const api = () => impl || (impl = N.cryptoImpl()({ N, makeKey, record, random: nativeRandom, isSubtle: (v) => v === subtle }));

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
