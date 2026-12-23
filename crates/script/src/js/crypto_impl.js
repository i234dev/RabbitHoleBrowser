// SubtleCrypto algorithms (Web Cryptography Level 2, Secure Curves and
// Modern Algorithms). Compiled on first use by crypto.js; evaluates to a
// factory receiving the natives and the CryptoKey internal-slot accessors.
(function (env) {
  'use strict';
  const { N, makeKey, record, isSubtle, I } = env;
  // This file is compiled after page scripts have run: every global and
  // prototype method it uses was bound at startup (crypto.js).
  const { Uint8Array, TypeError, DOMException, apply, floor, ceil, min, trunc, isFinite, keysOf, jsonParse,
    jsonStringify, encodeText, charCodeAt, fromCharCode, stringSlice, copyOf, view, setBytes, isUint8Array,
    typedTag, typedBuffer, viewBuffer, abLength, objectTag, append, prepend, iteratorSymbol, newPromise, then,
    resolved, rejected } = I;
  const has = (list, value) => {
    for (let i = 0; i < list.length; i++) if (list[i] === value) return true;
    return false;
  };
  const some = (list, test) => {
    for (let i = 0; i < list.length; i++) if (test(list[i])) return true;
    return false;
  };
  const filter = (list, test) => {
    const out = [];
    for (let i = 0; i < list.length; i++) if (test(list[i])) append(out, list[i]);
    return out;
  };
  const flat = (lists) => {
    const out = [];
    for (let i = 0; i < lists.length; i++) for (let j = 0; j < lists[i].length; j++) append(out, lists[i][j]);
    return out;
  };
  const bytesFrom = (list) => {
    const out = new Uint8Array(list.length);
    for (let i = 0; i < list.length; i++) out[i] = list[i];
    return out;
  };
  // An asynchronous step, marked so that settling never looks up a `then`.
  const pending = (executor) => ({ __proto__: null, pending: newPromise(executor) });
  const err = (name, msg) => new DOMException(msg, name);
  const dataError = (msg) => err('DataError', msg || 'The key data is invalid');
  const opError = (msg) => err('OperationError', msg || 'The operation failed');
  const accessError = (msg) => err('InvalidAccessError', msg || 'The requested operation is not valid for the provided key');
  const syntaxError = (msg) => err('SyntaxError', msg || 'Cannot create a key using the specified key usages');
  const notSupported = (msg) => err('NotSupportedError', msg || 'The operation is not supported');
  // Yield between work chunks without nesting page timers.
  const defer = N.deferTask;

  // ---------------------------------------------------------------- bytes
  const bytesOf = (data) => new Uint8Array(N.cryptoCopyBuffer(data));
  const ab = (u8) => typedBuffer(copyOf(u8));
  const concat = (parts) => {
    let size = 0;
    for (let i = 0; i < parts.length; i++) size += parts[i].length;
    const out = new Uint8Array(size);
    for (let i = 0, o = 0; i < parts.length; i++) { setBytes(out, parts[i], o); o += parts[i].length; }
    return out;
  };
  // Material that the page did not supply (derived, or being unwrapped) is a
  // native handle; these read either form.
  const isHandle = (v) => N.isKeyHandle(v);
  const len = (b) => isHandle(b) ? N.keyLength(b) : b.length;
  const at = (b, i) => isHandle(b) ? N.keyByte(b, i) : b[i];
  const sub = (b, start, end) => isHandle(b) ? N.keySlice(b, start, end === undefined ? len(b) : end) : view(b, start, end);
  const join = (parts) => some(parts, isHandle) ? apply(N.keyConcat, undefined, parts) : concat(parts);
  const secretOf = (data) => N.keySecret(data);
  // Public key data, or what the page itself supplied.
  const publicOf = (data) => isHandle(data) ? new Uint8Array(N.keyReveal(data)) : bytesOf(data);
  const encodingOf = (data) => isHandle(data) ? data : bytesOf(data);
  // The result of an operation: a handle when unwrapping.
  const result = (v) => isHandle(v) ? v : new Uint8Array(v);
  function same(a, b) {
    if (len(a) !== len(b)) return false;
    for (let i = 0, n = len(a); i < n; i++) if (at(a, i) !== at(b, i)) return false;
    return true;
  }
  const ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_';
  function b64u(bytes) {
    let s = '', bits = 0, count = 0;
    for (let i = 0; i < bytes.length; i++) {
      bits = ((bits << 8) | bytes[i]) & 0xffff;
      count += 8;
      while (count >= 6) { count -= 6; s += ALPHABET[(bits >> count) & 63]; }
    }
    if (count) s += ALPHABET[(bits << (6 - count)) & 63];
    return s;
  }
  const SEXTET = { __proto__: null };
  for (let i = 0; i < 64; i++) SEXTET[ALPHABET[i]] = i;
  function unb64u(text) {
    if (typeof text !== 'string' || text.length % 4 === 1) throw dataError('Invalid base64url data');
    const out = new Uint8Array(floor(text.length * 3 / 4));
    let bits = 0, count = 0, o = 0;
    for (let i = 0; i < text.length; i++) {
      const value = SEXTET[text[i]];
      if (value === undefined) throw dataError('Invalid base64url data');
      bits = ((bits << 6) | value) & 0xffff;
      count += 6;
      if (count >= 8) { count -= 8; out[o++] = bits >> count; }
    }
    return out;
  }
  // A base64url key part of exactly `size` bytes in canonical form.
  function keyPart(text, size, error) {
    if (isHandle(text)) {
      const decoded = N.keyUnbase64(text, true);
      if (decoded === null || (size !== undefined && len(decoded) !== size)) throw error();
      return decoded;
    }
    let bytes;
    try { bytes = unb64u(text); } catch (e) { throw error(); }
    if ((size !== undefined && bytes.length !== size) || b64u(bytes) !== text) throw error();
    return bytes;
  }

  // ---------------------------------------------------- Web IDL conversions
  function str(v) { return `${v}`; }
  const FORMATS = ['raw', 'spki', 'pkcs8', 'jwk', 'raw-public', 'raw-private', 'raw-seed', 'raw-secret'];
  const USAGES = ['encrypt', 'decrypt', 'sign', 'verify', 'deriveKey', 'deriveBits', 'wrapKey', 'unwrapKey',
    'encapsulateKey', 'encapsulateBits', 'decapsulateKey', 'decapsulateBits'];
  function enumOf(v, list, type) {
    const s = str(v);
    if (!has(list, s)) throw new TypeError(`The provided value '${s}' is not a valid enum value of type ${type}.`);
    return s;
  }
  function sequence(v, convert) {
    if (v === null || (typeof v !== 'object' && typeof v !== 'function')) throw new TypeError('The provided value cannot be converted to a sequence.');
    const method = v[iteratorSymbol];
    if (typeof method !== 'function') throw new TypeError('The object must have a callable @@iterator property.');
    const out = [];
    const it = apply(method, v, []);
    for (;;) {
      const step = it.next();
      if (step.done) break;
      append(out, convert(step.value));
    }
    return out;
  }
  const usageList = (v) => sequence(v, (u) => enumOf(u, USAGES, 'KeyUsage'));
  function enforceRange(v, max) {
    const n = +v;
    if (!isFinite(n)) throw new TypeError('Value is not a finite number.');
    const x = trunc(n);
    if (x < 0 || x > max) throw new TypeError('Value is outside the accepted range.');
    return x + 0;
  }
  function isArrayBuffer(v) { try { abLength(v); return true; } catch (e) { return false; } }
  // 'buffer' / 'view' for (non-shared) BufferSource values, null otherwise.
  function bufferKind(v) {
    if (v === null || typeof v !== 'object') return null;
    if (isArrayBuffer(v)) return 'buffer';
    let backing;
    try { backing = typedBuffer(v); } catch (e) { try { backing = viewBuffer(v); } catch (e2) { /* not a view */ } }
    if (backing !== undefined) {
      if (!isArrayBuffer(backing)) throw new TypeError('The provided ArrayBufferView value must not be shared.');
      return 'view';
    }
    if (objectTag(v) === '[object SharedArrayBuffer]') throw new TypeError('The provided ArrayBuffer value must not be shared.');
    return null;
  }
  function bufferSource(v) {
    if (bufferKind(v) === null) throw new TypeError("The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.");
    return v;
  }
  function cryptoKey(v) {
    if (!record(v)) throw new TypeError("The provided value is not of type 'CryptoKey'.");
    return v;
  }
  const algorithmIdentifier = (v) => (v !== null && (typeof v === 'object' || typeof v === 'function')) ? v : str(v);
  const JWK_MEMBERS = [['alg', 's'], ['crv', 's'], ['d', 's'], ['dp', 's'], ['dq', 's'], ['e', 's'], ['ext', 'b'], ['k', 's'],
    ['key_ops', 'ss'], ['kty', 's'], ['n', 's'], ['oth', 'o'], ['p', 's'], ['priv', 's'], ['pub', 's'], ['q', 's'], ['qi', 's'],
    ['use', 's'], ['x', 's'], ['y', 's']];
  function jsonWebKey(v) {
    if (v !== undefined && v !== null && typeof v !== 'object' && typeof v !== 'function') throw new TypeError('The provided value is not of type JsonWebKey.');
    const out = { __proto__: null };
    if (v === undefined || v === null) return out;
    for (let i = 0; i < JWK_MEMBERS.length; i++) {
      const m = JWK_MEMBERS[i][0], t = JWK_MEMBERS[i][1];
      const x = v[m];
      if (x === undefined) continue;
      out[m] = t === 's' ? str(x) : t === 'b' ? !!x : t === 'ss' ? sequence(x, str) : sequence(x, (o) => o);
    }
    return out;
  }

  // ------------------------------------------------ algorithm normalization
  const BUF = 1, ULONG = 2, USHORT = 3, OCTET = 4, HASH = 5, BIGINT = 6, KEY = 7, STR = 8;
  const DICT = {
    none: [],
    AesCbcParams: [['iv', BUF, 1]],
    AesCtrParams: [['counter', BUF, 1], ['length', OCTET, 1]],
    AesGcmParams: [['additionalData', BUF, 0], ['iv', BUF, 1], ['tagLength', OCTET, 0]],
    AesKeyGenParams: [['length', USHORT, 1]],
    HmacParams: [['hash', HASH, 1], ['length', ULONG, 0]],
    RsaHashedKeyGenParams: [['modulusLength', ULONG, 1], ['publicExponent', BIGINT, 1], ['hash', HASH, 1]],
    RsaHashedImportParams: [['hash', HASH, 1]],
    RsaPssParams: [['saltLength', ULONG, 1]],
    RsaOaepParams: [['label', BUF, 0]],
    EcdsaParams: [['hash', HASH, 1]],
    EcKeyParams: [['namedCurve', STR, 1]],
    EcdhKeyDeriveParams: [['public', KEY, 1]],
    HkdfParams: [['hash', HASH, 1], ['info', BUF, 1], ['salt', BUF, 1]],
    Pbkdf2Params: [['hash', HASH, 1], ['iterations', ULONG, 1], ['salt', BUF, 1]],
    ContextParams: [['context', BUF, 0]],
    CShakeParams: [['customization', BUF, 0], ['functionName', BUF, 0], ['outputLength', ULONG, 1]],
    TurboShakeParams: [['domainSeparation', OCTET, 0], ['outputLength', ULONG, 1]],
    KangarooTwelveParams: [['customization', BUF, 0], ['outputLength', ULONG, 1]],
    KmacKeyParams: [['length', ULONG, 0]],
    KmacParams: [['customization', BUF, 0], ['outputLength', ULONG, 1]],
    Argon2Params: [['associatedData', BUF, 0], ['memory', ULONG, 1], ['nonce', BUF, 1], ['parallelism', ULONG, 1],
      ['passes', ULONG, 1], ['secretValue', BUF, 0], ['version', OCTET, 0]],
  };
  const REGISTRY = { __proto__: null };
  function asciiUpper(s) {
    let out = '';
    for (let i = 0; i < s.length; i++) {
      const c = charCodeAt(s, i);
      out += c >= 97 && c <= 122 ? fromCharCode(c - 32) : s[i];
    }
    return out;
  }
  function register(ops, names, dict) {
    let op = '';
    for (let i = 0; i <= ops.length; i++) {
      if (i < ops.length && ops[i] !== ',') { op += ops[i]; continue; }
      const table = REGISTRY[op] || (REGISTRY[op] = { __proto__: null });
      for (let n = 0; n < names.length; n++) table[asciiUpper(names[n])] = [names[n], DICT[dict]];
      op = '';
    }
  }
  const RSA = ['RSASSA-PKCS1-v1_5', 'RSA-PSS', 'RSA-OAEP'];
  const EC = ['ECDSA', 'ECDH'];
  const OKP = ['Ed25519', 'Ed448', 'X25519', 'X448'];
  const AES = ['AES-CTR', 'AES-CBC', 'AES-GCM', 'AES-KW', 'AES-OCB'];
  const MLKEM = ['ML-KEM-512', 'ML-KEM-768', 'ML-KEM-1024'];
  const HYBRID = ['MLKEM768-P256', 'MLKEM768-X25519', 'MLKEM1024-P384'];
  const MLDSA = ['ML-DSA-44', 'ML-DSA-65', 'ML-DSA-87'];
  const KMAC = ['KMAC128', 'KMAC256'];
  const ARGON2 = ['Argon2d', 'Argon2i', 'Argon2id'];
  const SHA = ['SHA-1', 'SHA-256', 'SHA-384', 'SHA-512'];
  const SHA3 = ['SHA3-256', 'SHA3-384', 'SHA3-512'];
  register('encrypt,decrypt', ['RSA-OAEP'], 'RsaOaepParams');
  register('encrypt,decrypt', ['AES-CTR'], 'AesCtrParams');
  register('encrypt,decrypt', ['AES-CBC'], 'AesCbcParams');
  register('encrypt,decrypt', ['AES-GCM', 'AES-OCB', 'ChaCha20-Poly1305'], 'AesGcmParams');
  register('sign,verify', ['RSASSA-PKCS1-v1_5', 'HMAC', 'Ed25519'], 'none');
  register('sign,verify', ['RSA-PSS'], 'RsaPssParams');
  register('sign,verify', ['ECDSA'], 'EcdsaParams');
  register('sign,verify', flat([['Ed448'], MLDSA]), 'ContextParams');
  register('sign,verify', KMAC, 'KmacParams');
  register('digest', flat([SHA, SHA3]), 'none');
  register('digest', ['cSHAKE128', 'cSHAKE256'], 'CShakeParams');
  register('digest', ['TurboSHAKE128', 'TurboSHAKE256'], 'TurboShakeParams');
  register('digest', ['KT128', 'KT256'], 'KangarooTwelveParams');
  register('generateKey', RSA, 'RsaHashedKeyGenParams');
  register('generateKey', EC, 'EcKeyParams');
  register('generateKey', AES, 'AesKeyGenParams');
  register('generateKey', ['HMAC'], 'HmacParams');
  register('generateKey', flat([OKP, MLDSA, MLKEM, HYBRID, ['ChaCha20-Poly1305']]), 'none');
  register('generateKey', KMAC, 'KmacKeyParams');
  register('deriveBits', ['ECDH', 'X25519', 'X448'], 'EcdhKeyDeriveParams');
  register('deriveBits', ['HKDF'], 'HkdfParams');
  register('deriveBits', ['PBKDF2'], 'Pbkdf2Params');
  register('deriveBits', ARGON2, 'Argon2Params');
  register('importKey', RSA, 'RsaHashedImportParams');
  register('importKey', EC, 'EcKeyParams');
  register('importKey', ['HMAC'], 'HmacParams');
  register('importKey', flat([AES, ['HKDF', 'PBKDF2'], OKP, MLDSA, MLKEM, HYBRID, ['ChaCha20-Poly1305'], ARGON2]), 'none');
  register('importKey', KMAC, 'KmacKeyParams');
  register('exportKey', flat([RSA, EC, AES, ['HMAC'], OKP, MLDSA, MLKEM, HYBRID, ['ChaCha20-Poly1305'], KMAC]), 'none');
  register('get key length', AES, 'AesKeyGenParams');
  register('get key length', ['HMAC'], 'HmacParams');
  register('get key length', flat([['HKDF', 'PBKDF2', 'ChaCha20-Poly1305'], ARGON2]), 'none');
  register('get key length', KMAC, 'KmacKeyParams');
  register('wrapKey,unwrapKey', ['AES-KW'], 'none');
  register('encapsulate,decapsulate,get shared key length', flat([MLKEM, HYBRID]), 'none');

  function normalize(alg, op) {
    if (alg === null || (typeof alg !== 'object' && typeof alg !== 'function')) alg = { name: str(alg) };
    const nameValue = alg.name;
    if (nameValue === undefined) throw new TypeError("Failed to read the 'name' property from 'Algorithm': Required member is undefined.");
    const name = str(nameValue);
    const entry = REGISTRY[op] && REGISTRY[op][asciiUpper(name)];
    if (!entry) throw notSupported('Algorithm: Unrecognized name');
    const registered = entry[0], dict = entry[1];
    // The name member is read once (as engines do); the other members of
    // the desired dictionary type are read in order below.
    const out = { __proto__: null, name: registered };
    for (let i = 0; i < dict.length; i++) {
      const member = dict[i][0], type = dict[i][1], required = dict[i][2];
      const v = alg[member];
      if (v === undefined) {
        if (required) throw new TypeError(`Failed to read the '${member}' property: Required member is undefined.`);
        continue;
      }
      switch (type) {
        case BUF: out[member] = bufferSource(v); break;
        case ULONG: out[member] = enforceRange(v, 0xffffffff); break;
        case USHORT: out[member] = enforceRange(v, 0xffff); break;
        case OCTET: out[member] = enforceRange(v, 0xff); break;
        case HASH: out[member] = algorithmIdentifier(v); break;
        case BIGINT:
          if (bufferKind(v) !== 'view' || typedTag(v) !== 'Uint8Array') throw new TypeError("The provided value is not of type 'Uint8Array'.");
          out[member] = v;
          break;
        case KEY: out[member] = cryptoKey(v); break;
        case STR: out[member] = str(v); break;
      }
    }
    for (let i = 0; i < dict.length; i++) {
      const member = dict[i][0], type = dict[i][1];
      if (!(member in out)) continue;
      if (type === BUF) out[member] = bytesOf(out[member]);
      else if (type === HASH) out[member] = normalize(out[member], 'digest');
      else if (type === BIGINT) out[member] = copyOf(out[member]);
    }
    return out;
  }
  const registered = (op, name) => !!(REGISTRY[op] && REGISTRY[op][asciiUpper(name)]);

  // ------------------------------------------------------------ key helpers
  const dedupe = (usages) => {
    const out = [];
    for (let i = 0; i < usages.length; i++) if (!has(out, usages[i])) append(out, usages[i]);
    return out;
  };
  function checkUsages(usages, allowed) {
    if (some(usages, (u) => !has(allowed, u))) throw syntaxError();
  }
  const key = (type, algorithm, raw) => ({ __proto__: null, type, algorithm, raw, extractable: false, usages: [] });
  // The bytes of a key that may be exported (refused natively otherwise).
  const keyBytes = (handle) => new Uint8Array(N.keyBytes(handle));
  function finish(r, extractable, usages) {
    r.extractable = !!extractable;
    r.usages = dedupe(usages);
    return makeKey(r);
  }
  function jwkCommon(jwk, usages, extractable, use, error = dataError) {
    if (usages.length && jwk.use !== undefined && jwk.use !== use) throw error('Invalid JWK "use" member');
    if (jwk.key_ops !== undefined) {
      const ops = jwk.key_ops;
      if (dedupe(ops).length !== ops.length || some(usages, (u) => !has(ops, u))) throw error('Invalid JWK "key_ops" member');
    }
    if (jwk.ext === false && extractable) throw error('The JWK is not extractable');
  }
  const jwkOf = (data) => {
    if (!data || data.__jwk !== true) throw dataError('A JsonWebKey is required');
    return data.value;
  };
  const isJwkFormat = (format) => format === 'jwk';

  // ----------------------------------------------------------------- DER
  function derField(bytes, start, tag, error) {
    const size = len(bytes);
    if (at(bytes, start++) !== tag || start >= size + (tag === 5 ? 1 : 0)) throw error();
    let length = at(bytes, start++);
    if (length === undefined) throw error();
    if (length & 128) {
      const count = length & 127;
      if (!count || count > 4 || at(bytes, start) === 0 || start + count > size) throw error();
      length = 0;
      for (let i = 0; i < count; ++i) length = length * 256 + at(bytes, start++);
      if (length < 128) throw error();
    }
    if (start + length > size) throw error();
    return { __proto__: null, data: sub(bytes, start, start + length), end: start + length };
  }
  function der(tag, body) {
    const digits = [];
    const size = len(body);
    for (let n = size; n; n = floor(n / 256)) prepend(digits, n & 255);
    const header = [tag];
    if (size < 128) append(header, size);
    else {
      append(header, 128 | digits.length);
      for (let i = 0; i < digits.length; i++) append(header, digits[i]);
    }
    return join([bytesFrom(header), body]);
  }
  // SubjectPublicKeyInfo / PrivateKeyInfo with an OID-only AlgorithmIdentifier.
  function encodeSpki(oid, publicKey) { return der(0x30, concat([der(0x30, oid), der(3, concat([bytesFrom([0]), publicKey]))])); }
  function encodePkcs8(oid, privateKey) { return der(0x30, concat([bytesFrom([2, 1, 0]), der(0x30, oid), der(4, privateKey)])); }
  function parseSpki(bytes, oid, error) {
    const outer = derField(bytes, 0, 0x30, error);
    if (outer.end !== len(bytes)) throw error();
    const alg = derField(outer.data, 0, 0x30, error);
    if (!same(alg.data, oid)) throw error();
    const key = derField(outer.data, alg.end, 3, error);
    if (key.end !== len(outer.data) || at(key.data, 0) !== 0) throw error();
    return sub(key.data, 1);
  }
  function parsePkcs8(bytes, oid, error) {
    const outer = derField(bytes, 0, 0x30, error);
    if (outer.end !== len(bytes)) throw error();
    const version = derField(outer.data, 0, 2, error);
    if (len(version.data) !== 1 || at(version.data, 0) > 1) throw error();
    const alg = derField(outer.data, version.end, 0x30, error);
    if (!same(alg.data, oid)) throw error();
    const key = derField(outer.data, alg.end, 4, error);
    if (key.end !== len(outer.data)) {
      // Optional [0] attributes and [1] public key.
      let pos = key.end;
      while (pos < len(outer.data)) {
        const t = at(outer.data, pos);
        if (t !== 0xa0 && t !== 0x81 && t !== 0xa1) throw error();
        pos = derField(outer.data, pos, t, error).end;
      }
    }
    return key.data;
  }

  // ---------------------------------------------------------- hash helpers
  const HASH_INFO = { __proto__: null, 'SHA-1': [64, 20], 'SHA-256': [64, 32], 'SHA-384': [128, 48], 'SHA-512': [128, 64] };
  function macHash(hash) {
    if (!HASH_INFO[hash.name]) throw notSupported(`${hash.name} is not supported here`);
    return hash.name;
  }
  const hmac = (hash, keyBytes, msg) => new Uint8Array(N.cryptoHmac(hash, keyBytes, msg));

  const ALG = { __proto__: null };
  const SECRET_USAGES = ['encrypt', 'decrypt', 'wrapKey', 'unwrapKey'];

  // Symmetric keys imported from raw-secret (and "raw" for the Level 2
  // algorithms) or an "oct" JWK.
  function importOct(format, keyData, extractable, usages, use, rawAllowed, jwkAlg) {
    if (format === 'raw-secret' || (format === 'raw' && rawAllowed)) return secretOf(keyData);
    if (format !== 'jwk') throw notSupported(`Unsupported key format '${format}'`);
    const jwk = jwkOf(keyData);
    if (jwk.kty !== 'oct') throw dataError('The JWK "kty" member was not "oct"');
    if (jwk.k === undefined) throw dataError('The JWK "k" member is missing');
    let bytes;
    if (isHandle(jwk.k)) {
      bytes = N.keyUnbase64(jwk.k, false);
      if (bytes === null) throw dataError('Invalid base64url data');
    } else {
      bytes = secretOf(unb64u(jwk.k));
    }
    jwkAlg(jwk, bytes);
    jwkCommon(jwk, usages, extractable, use);
    return bytes;
  }
  function exportOct(format, r, rawAllowed, alg) {
    if (format === 'raw-secret' || (format === 'raw' && rawAllowed)) return ab(keyBytes(r.raw));
    if (format === 'jwk') {
      const jwk = { kty: 'oct', k: b64u(keyBytes(r.raw)) };
      if (alg) jwk.alg = alg;
      jwk.key_ops = dedupe(r.usages);
      jwk.ext = r.extractable;
      return jwk;
    }
    throw notSupported(`Unsupported key format '${format}'`);
  }

  for (let index = 0; index < AES.length; index++) {
    const name = AES[index];
    const suffix = stringSlice(name, 4);
    const allowed = name === 'AES-KW' ? ['wrapKey', 'unwrapKey'] : SECRET_USAGES;
    const level2 = name !== 'AES-OCB';
    ALG[name] = {
      __proto__: null,
      generate(a, extractable, usages) {
        checkUsages(usages, allowed);
        if (!has([128, 192, 256], a.length)) throw opError('AES key length must be 128, 192 or 256 bits.');
        return key('secret', { name, length: a.length }, N.keyRandom(a.length / 8));
      },
      importKey(format, data, a, extractable, usages) {
        checkUsages(usages, allowed);
        const bytes = importOct(format, data, extractable, usages, 'enc', level2, (jwk, b) => {
          if (!has([16, 24, 32], len(b))) throw dataError('AES key data must be 128, 192 or 256 bits');
          if (jwk.alg !== undefined && jwk.alg !== `A${len(b) * 8}${suffix}`) throw dataError('The JWK "alg" member was inconsistent');
        });
        if (!has([16, 24, 32], len(bytes))) throw dataError('AES key data must be 128, 192 or 256 bits');
        return key('secret', { name, length: len(bytes) * 8 }, bytes);
      },
      exportKey: (format, r) => exportOct(format, r, level2, `A${N.keyLength(r.raw) * 8}${suffix}`),
      keyLength(a) {
        if (!has([128, 192, 256], a.length)) throw opError('AES key length must be 128, 192 or 256 bits.');
        return a.length;
      },
    };
  }
  ALG['AES-CBC'].encrypt = (a, r, data, wrapping) => result(N.aesCbc(r.raw, a.iv, data, false, wrapping));
  ALG['AES-CBC'].decrypt = (a, r, data, wrapping) => result(N.aesCbc(r.raw, a.iv, data, true, wrapping));
  ALG['AES-CTR'].encrypt = (a, r, data, wrapping) => result(N.aesCtr(r.raw, a.counter, data, a.length, false, wrapping));
  ALG['AES-CTR'].decrypt = (a, r, data, wrapping) => result(N.aesCtr(r.raw, a.counter, data, a.length, true, wrapping));
  function gcm(a, r, data, decrypt, wrapping) {
    const tag = a.tagLength === undefined ? 128 : a.tagLength;
    if (!has([32, 64, 96, 104, 112, 120, 128], tag)) throw opError('Invalid tag length.');
    if (decrypt && data.length < tag / 8) throw opError('The ciphertext is shorter than the tag.');
    return result(N.aesGcm(r.raw, a.iv, data, a.additionalData || new Uint8Array(0), tag / 8, decrypt, wrapping));
  }
  ALG['AES-GCM'].encrypt = (a, r, data, wrapping) => gcm(a, r, data, false, wrapping);
  ALG['AES-GCM'].decrypt = (a, r, data, wrapping) => gcm(a, r, data, true, wrapping);
  function ocb(a, r, data, decrypt, wrapping) {
    if (!a.iv.length || a.iv.length > 15) throw opError('The AES-OCB nonce must be 1 to 15 bytes.');
    const tag = a.tagLength === undefined ? 128 : a.tagLength;
    if (!has([64, 96, 128], tag)) throw opError('Invalid tag length.');
    if (decrypt && data.length < tag / 8) throw opError('The ciphertext is shorter than the tag.');
    return result(N.aesOcb(r.raw, a.iv, data, a.additionalData || new Uint8Array(0), tag / 8, decrypt, wrapping));
  }
  ALG['AES-OCB'].encrypt = (a, r, data, wrapping) => ocb(a, r, data, false, wrapping);
  ALG['AES-OCB'].decrypt = (a, r, data, wrapping) => ocb(a, r, data, true, wrapping);
  ALG['AES-KW'].wrap = (a, r, data) => new Uint8Array(N.aesKw(r.raw, data, false));
  ALG['AES-KW'].unwrap = (a, r, data) => N.aesKw(r.raw, data, true);

  ALG['ChaCha20-Poly1305'] = {
      __proto__: null,
    generate(a, extractable, usages) {
      checkUsages(usages, SECRET_USAGES);
      return key('secret', { name: 'ChaCha20-Poly1305' }, N.keyRandom(32));
    },
    importKey(format, data, a, extractable, usages) {
      checkUsages(usages, SECRET_USAGES);
      const bytes = importOct(format, data, extractable, usages, 'enc', false, (jwk, b) => {
        if (len(b) !== 32) throw dataError('ChaCha20-Poly1305 requires a 256-bit key');
        if (jwk.alg !== undefined && jwk.alg !== 'C20P') throw dataError('The JWK "alg" member was inconsistent');
      });
      if (len(bytes) !== 32) throw dataError('ChaCha20-Poly1305 requires a 256-bit key');
      return key('secret', { name: 'ChaCha20-Poly1305' }, bytes);
    },
    exportKey: (format, r) => exportOct(format, r, false, 'C20P'),
    keyLength: () => 256,
  };
  function chacha(a, r, data, decrypt, wrapping) {
    if (a.iv.length !== 12) throw opError('A 12-byte IV is required');
    if (a.tagLength !== undefined && a.tagLength !== 128) throw opError('Invalid tag length.');
    if (decrypt && data.length < 16) throw opError('The ciphertext is shorter than the tag.');
    return result(N.chachaPoly1305(r.raw, a.iv, data, a.additionalData || new Uint8Array(0), decrypt, wrapping));
  }
  ALG['ChaCha20-Poly1305'].encrypt = (a, r, data, wrapping) => chacha(a, r, data, false, wrapping);
  ALG['ChaCha20-Poly1305'].decrypt = (a, r, data, wrapping) => chacha(a, r, data, true, wrapping);

  // ----------------------------------------------------------------- HMAC
  ALG.HMAC = {
      __proto__: null,
    generate(a, extractable, usages) {
      checkUsages(usages, ['sign', 'verify']);
      const hash = macHash(a.hash);
      let length;
      if (a.length === undefined) length = HASH_INFO[hash][0] * 8;
      else if (a.length) length = a.length;
      else throw opError('HMAC key length must not be zero');
      const bytes = N.keyRandom(ceil(length / 8), length);
      return key('secret', { name: 'HMAC', length, hash: { name: hash } }, bytes);
    },
    importKey(format, data, a, extractable, usages) {
      checkUsages(usages, ['sign', 'verify']);
      const hash = macHash(a.hash);
      const bytes = importOct(format, data, extractable, usages, 'sig', true, (jwk) => {
        if (jwk.alg !== undefined && jwk.alg !== 'HS' + stringSlice(hash, 4)) throw dataError('The JWK "alg" member was inconsistent');
      });
      let length = len(bytes) * 8;
      if (!length) throw dataError('HMAC key data must not be empty');
      if (a.length !== undefined) {
        if (a.length > length || a.length <= length - 8) throw dataError('The HMAC key length is inconsistent with the key data');
        length = a.length;
      }
      return key('secret', { name: 'HMAC', length, hash: { name: hash } }, bytes);
    },
    exportKey: (format, r) => exportOct(format, r, true, 'HS' + stringSlice(r.algorithm.hash.name, 4)),
    sign: (a, r, data) => hmac(r.algorithm.hash.name, r.raw, data),
    verify: (a, r, sig, data) => N.cryptoHmac(r.algorithm.hash.name, r.raw, data, sig),
    keyLength(a) {
      if (a.length === undefined) return HASH_INFO[macHash(a.hash)][0] * 8;
      if (a.length) return a.length;
      throw new TypeError('HMAC key length must not be zero');
    },
  };

  // ------------------------------------------------------------------ KMAC
  for (let index = 0; index < KMAC.length; index++) {
    const name = KMAC[index];
    const level = name === 'KMAC128' ? 128 : 256;
    const jwkName = name === 'KMAC128' ? 'K128' : 'K256';
    ALG[name] = {
      __proto__: null,
      generate(a, extractable, usages) {
        checkUsages(usages, ['sign', 'verify']);
        const length = a.length === undefined ? level : a.length;
        if (length % 8) throw notSupported('KMAC key lengths must be a multiple of 8 bits');
        return key('secret', { name, length }, N.keyRandom(length / 8));
      },
      importKey(format, data, a, extractable, usages) {
        checkUsages(usages, ['sign', 'verify']);
        const bytes = importOct(format, data, extractable, usages, 'sig', false, (jwk) => {
          if (jwk.alg !== undefined && jwk.alg !== jwkName) throw dataError('The JWK "alg" member was inconsistent');
        });
        let length = len(bytes) * 8;
        if (a.length !== undefined) {
          if (a.length > length || a.length <= length - 8) throw dataError('The KMAC key length is inconsistent with the key data');
          if (a.length % 8) throw notSupported('KMAC key lengths must be a multiple of 8 bits');
          length = a.length;
        }
        return key('secret', { name, length }, bytes);
      },
      exportKey: (format, r) => exportOct(format, r, false, jwkName),
      sign(a, r, data) {
        if (a.outputLength % 8) throw notSupported('KMAC output lengths must be a multiple of 8 bits');
        return new Uint8Array(N.cryptoKmac(level, r.raw, data, a.outputLength / 8, a.customization || null));
      },
      // The comparison is native: the correct MAC never reaches script.
      verify(a, r, sig, data) {
        if (a.outputLength % 8) throw notSupported('KMAC output lengths must be a multiple of 8 bits');
        return N.cryptoKmac(level, r.raw, data, a.outputLength / 8, a.customization || null, sig);
      },
      keyLength: (a) => a.length === undefined ? level : a.length,
    };
  }

  // ------------------------------------------------------ PBKDF2 / HKDF / Argon2
  function importDerivation(name, rawFormats) {
    return function (format, data, a, extractable, usages) {
      if (!has(rawFormats, format)) throw notSupported(`Unsupported key format '${format}' for ${name}`);
      checkUsages(usages, ['deriveKey', 'deriveBits']);
      if (extractable) throw syntaxError(`${name} keys are not extractable.`);
      return key('secret', { name }, secretOf(data));
    };
  }
  ALG.HKDF = {
      __proto__: null,
    importKey: importDerivation('HKDF', ['raw', 'raw-secret']),
    keyLength: () => null,
    deriveBits(a, r, length) {
      if (length === null || length % 8) throw opError('The length must be a multiple of 8.');
      const hash = macHash(a.hash);
      const n = length / 8, hl = HASH_INFO[hash][1];
      if (!n) return N.keySecret(new Uint8Array(0));
      if (n > 255 * hl) throw opError('HKDF output exceeds 255 blocks.');
      return N.hkdf(hash, r.raw, a.salt, a.info, n);
    },
  };
  ALG.PBKDF2 = {
      __proto__: null,
    importKey: importDerivation('PBKDF2', ['raw', 'raw-secret']),
    keyLength: () => null,
    deriveBits(a, r, length) {
      if (length === null || length % 8) throw opError('The length must be a multiple of 8.');
      if (!a.iterations) throw opError('PBKDF2 iterations must be greater than 0.');
      const hash = macHash(a.hash);
      if (!length) return N.keySecret(new Uint8Array(0));
      const op = N.pbkdfStart(hash, r.raw, a.salt, a.iterations, length / 8);
      const output = N.pbkdfStep(op);
      if (output) return output;
      return pending((resolve, reject) => {
        function next() {
          try {
            const output = N.pbkdfStep(op);
            if (output) resolve(output); else defer(next, 0);
          } catch (error) { reject(error); }
        }
        defer(next, 0);
      });
    },
  };
  for (let type = 0; type < ARGON2.length; type++) {
    const name = ARGON2[type];
    ALG[name] = {
      __proto__: null,
      importKey: importDerivation(name, ['raw-secret']),
      keyLength: () => null,
      deriveBits(a, r, length) {
        if (length === null || length < 32 || length % 8) throw opError('Invalid Argon2 output length');
        if (a.version !== undefined && a.version !== 0x13) throw opError('Unsupported Argon2 version');
        if (!a.parallelism || a.parallelism > 0xffffff) throw opError('Invalid Argon2 parallelism');
        if (a.memory < 8 * a.parallelism) throw opError('Invalid Argon2 memory size');
        if (!a.passes) throw opError('Invalid Argon2 pass count');
        return N.argon2(type, r.raw, a.nonce, a.secretValue || null, a.associatedData || null,
          a.parallelism, a.memory, a.passes, length / 8);
      },
    };
  }

  // ------------------------------------------------------------------ RSA
  const rsaNumbers = ['n', 'e', 'd', 'p', 'q', 'dp', 'dq', 'qi'];
  const rsaIdentifier = bytesFrom([6, 9, 42, 134, 72, 134, 247, 13, 1, 1, 1, 5, 0]);
  const rsaError = () => dataError('Invalid RSA key encoding');
  const rsaUsages = (name, priv) => name === 'RSA-OAEP' ? (priv ? ['decrypt', 'unwrapKey'] : ['encrypt', 'wrapKey']) : (priv ? ['sign'] : ['verify']);
  function rsaJwa(name, hash) {
    const size = stringSlice(hash, 4);
    if (name === 'RSA-OAEP') return hash === 'SHA-1' ? name : name + '-' + size;
    return (name === 'RSA-PSS' ? 'PS' : 'RS') + size;
  }
  function rsaIntegers(bytes, priv) {
    const seq = derField(bytes, 0, 48, rsaError);
    if (seq.end !== bytes.length) throw rsaError();
    let pos = 0;
    if (priv) {
      const version = derField(seq.data, pos, 2, rsaError);
      if (version.data.length !== 1 || version.data[0] !== 0) throw rsaError();
      pos = version.end;
    }
    const parts = [];
    for (let i = 0; i < (priv ? 8 : 2); ++i) {
      const integer = derField(seq.data, pos, 2, rsaError), b = integer.data;
      if (!b.length || b[0] >= 128 || (b[0] === 0 && (b.length === 1 || b[1] < 128))) throw rsaError();
      append(parts, b[0] === 0 ? view(b, 1) : b);
      pos = integer.end;
    }
    if (pos !== seq.data.length) throw rsaError();
    return parts;
  }
  function rsaJwkDer(jwk, priv) {
    const parts = priv ? [bytesFrom([2, 1, 0])] : [];
    for (let i = 0; i < (priv ? 8 : 2); i++) {
      const text = jwk[rsaNumbers[i]];
      if (typeof text !== 'string' && !isHandle(text)) throw rsaError();
      const v = keyPart(text, undefined, rsaError);
      if (!len(v) || !at(v, 0)) throw rsaError();
      append(parts, der(2, at(v, 0) >= 128 ? join([bytesFrom([0]), v]) : v));
    }
    return der(48, join(parts));
  }
  function unpackRsa(bytes, priv) {
    const outer = derField(bytes, 0, 48, rsaError);
    if (outer.end !== len(bytes)) throw rsaError();
    let pos = 0;
    if (priv) {
      const version = derField(outer.data, pos, 2, rsaError);
      if (len(version.data) !== 1 || at(version.data, 0) !== 0) throw rsaError();
      pos = version.end;
    }
    const alg = derField(outer.data, pos, 48, rsaError);
    const size = len(alg.data);
    if ((size !== 11 && size !== 13) || !same(alg.data, view(rsaIdentifier, 0, size))) throw rsaError();
    const field = derField(outer.data, alg.end, priv ? 4 : 3, rsaError);
    if (!priv && at(field.data, 0) !== 0) throw rsaError();
    if (field.end !== len(outer.data) && (!priv || derField(outer.data, field.end, 160, rsaError).end !== len(outer.data))) throw rsaError();
    return priv ? field.data : sub(field.data, 1);
  }
  function rsaKey(name, hash, handle, priv) {
    const parts = rsaIntegers(new Uint8Array(N.rsaExport(handle, false)), false);
    let top = 0;
    for (let n = parts[0][0]; n; n >>= 1) top++;
    const modulusLength = 8 * (parts[0].length - 1) + top;
    return key(priv ? 'private' : 'public', { name, modulusLength, publicExponent: copyOf(parts[1]), hash: { name: hash } }, handle);
  }
  function rsaParams(bits, exponent) {
    let first = 0;
    while (first < exponent.length && exponent[first] === 0) first++;
    const e = view(exponent, first);
    return bits >= 512 && bits <= 16384 && bits % 128 === 0 && e.length && e.length <= 4 && (e[e.length - 1] & 1) && !(e.length === 1 && e[0] === 1);
  }
  for (let index = 0; index < RSA.length; index++) {
    const name = RSA[index];
    ALG[name] = {
      __proto__: null,
      generate(a, extractable, usages) {
        const priv = rsaUsages(name, true), pub = rsaUsages(name, false);
        checkUsages(usages, flat([pub, priv]));
        const hash = macHash(a.hash);
        if (!rsaParams(a.modulusLength, a.publicExponent)) throw opError('Unsupported RSA generation parameters');
        const privateUsages = filter(usages, (u) => has(priv, u)), publicUsages = filter(usages, (u) => has(pub, u));
        // An empty private usage list fails after generation: skip the work.
        if (!privateUsages.length) throw syntaxError('A private key requires a usage');
        const job = N.rsaGenerate(a.modulusLength, a.publicExponent, true);
        return pending((resolve, reject) => {
          function poll() {
            try {
              const handle = N.rsaGenerated(job);
              if (!handle) { defer(poll, 1); return; }
              const publicHandle = N.rsaImport(N.rsaExport(handle, false), false, true);
              const publicKey = rsaKey(name, hash, publicHandle, false);
              publicKey.extractable = true; publicKey.usages = publicUsages;
              const privateKey = rsaKey(name, hash, handle, true);
              privateKey.extractable = extractable; privateKey.usages = privateUsages;
              resolve({ __proto__: null, publicKey, privateKey });
            } catch (e) { reject(e); }
          }
          defer(poll, 1);
        });
      },
      importKey(format, data, a, extractable, usages) {
        const hash = macHash(a.hash);
        if (!has(['spki', 'pkcs8', 'jwk'], format)) throw notSupported('Unsupported RSA key format');
        let priv, encoded;
        if (format === 'jwk') {
          const jwk = jwkOf(data);
          priv = jwk.d !== undefined;
          checkUsages(usages, rsaUsages(name, priv));
          if (jwk.kty !== 'RSA') throw rsaError();
          if (jwk.alg !== undefined && jwk.alg !== rsaJwa(name, hash)) throw rsaError();
          jwkCommon(jwk, usages, extractable, name === 'RSA-OAEP' ? 'enc' : 'sig', rsaError);
          if (jwk.oth !== undefined) throw rsaError();
          encoded = rsaJwkDer(jwk, priv);
        } else {
          priv = format === 'pkcs8';
          checkUsages(usages, rsaUsages(name, priv));
          encoded = unpackRsa(encodingOf(data), priv);
          if (!priv && isHandle(encoded)) encoded = publicOf(encoded);
        }
        return rsaKey(name, hash, N.rsaImport(encoded, priv, true), priv);
      },
      exportKey(format, r) {
        const priv = r.type === 'private';
        if (!has(['spki', 'pkcs8', 'jwk'], format)) throw notSupported('Unsupported RSA key format');
        if (format !== 'jwk' && (format === 'pkcs8') !== priv) throw accessError('Wrong RSA key type for this format');
        const bytes = new Uint8Array(N.rsaExport(r.raw, priv));
        if (format === 'spki') return ab(encodeSpki(rsaIdentifier, bytes));
        if (format === 'pkcs8') return ab(der(48, concat([bytesFrom([2, 1, 0]), der(48, rsaIdentifier), der(4, bytes)])));
        const parts = rsaIntegers(bytes, priv), alg = r.algorithm;
        const jwk = { kty: 'RSA', alg: rsaJwa(alg.name, alg.hash.name), key_ops: dedupe(r.usages), ext: true };
        for (let i = 0; i < parts.length; i++) jwk[rsaNumbers[i]] = b64u(parts[i]);
        return jwk;
      },
      publicKey: (r) => rsaKey(name, r.algorithm.hash.name, N.rsaImport(N.rsaExport(r.raw, false), false, true), false),
    };
    if (name === 'RSA-OAEP') {
      const oaep = (op) => function (a, r, data, wrapping) {
        if (r.type !== (op === 'encrypt' ? 'public' : 'private')) throw accessError();
        return result(N.rsaOperate(r.raw, op, r.algorithm.hash.name, null, data, a.label || new Uint8Array(0), wrapping));
      };
      ALG[name].encrypt = oaep('encrypt');
      ALG[name].decrypt = oaep('decrypt');
    } else {
      const signature = (op) => function (a, r, data, sig) {
        if (r.type !== (op === 'sign' ? 'private' : 'public')) throw accessError();
        const hash = r.algorithm.hash.name;
        const salt = name === 'RSA-PSS' ? a.saltLength : null;
        const digest = N.cryptoDigest(hash, data);
        const result = N.rsaOperate(r.raw, op, hash, salt, digest, op === 'sign' ? new Uint8Array(0) : sig);
        return op === 'sign' ? new Uint8Array(result) : result;
      };
      ALG[name].sign = signature('sign');
      ALG[name].verify = (a, r, sig, data) => signature('verify')(a, r, data, sig);
    }
  }
  // ------------------------------------------------------------------- EC
  const ecCurves = {
    __proto__: null,
    'P-256': { size: 32, oid: [0x2a, 0x86, 0x48, 0xce, 0x3d, 3, 1, 7], jwa: 'ES256' },
    'P-384': { size: 48, oid: [0x2b, 0x81, 4, 0, 0x22], jwa: 'ES384' },
    'P-521': { size: 66, oid: [0x2b, 0x81, 4, 0, 0x23], jwa: 'ES512' },
  };
  const ecError = () => dataError('Invalid elliptic curve key encoding');
  function ecCurve(a) {
    if (!ecCurves[a.namedCurve]) throw notSupported('Unsupported named curve');
    return a.namedCurve;
  }
  const ecAlgIdentifier = (curve) => bytesFrom(flat([[6, 7, 0x2a, 0x86, 0x48, 0xce, 0x3d, 2, 1, 6, ecCurves[curve].oid.length], ecCurves[curve].oid]));
  function parseEcDer(bytes, curve, priv) {
    const outer = derField(bytes, 0, 0x30, ecError);
    if (outer.end !== len(bytes)) throw ecError();
    let start = 0;
    if (priv) {
      const version = derField(outer.data, 0, 2, ecError);
      if (len(version.data) !== 1 || at(version.data, 0) !== 0) throw ecError();
      start = version.end;
    }
    const alg = derField(outer.data, start, 0x30, ecError), want = ecAlgIdentifier(curve);
    if (!same(alg.data, want)) throw ecError();
    const k = derField(outer.data, alg.end, priv ? 4 : 3, ecError);
    if (priv) return bytes;
    if (k.end !== len(outer.data) || at(k.data, 0) !== 0) throw ecError();
    return publicOf(sub(k.data, 1));
  }
  const encodeEcSpki = (curve, point) => der(0x30, concat([der(0x30, ecAlgIdentifier(curve)), der(3, concat([bytesFrom([0]), point]))]));
  const ecPart = (value, size) => {
    if (isHandle(value)) return keyPart(value, size, ecError);
    if (typeof value !== 'string' || value.length !== ceil(size * 4 / 3)) throw ecError();
    return keyPart(value, size, ecError);
  };
  const ecPrivateFromHandle = (handle) => ({ __proto__: null, handle, point: new Uint8Array(N.ecdhExport(handle, 'public')) });
  for (let index = 0; index < EC.length; index++) {
    const name = EC[index];
    const signing = name === 'ECDSA';
    const privateOps = signing ? ['sign'] : ['deriveBits', 'deriveKey'];
    const publicOps = signing ? ['verify'] : [];
    ALG[name] = {
      __proto__: null,
      generate(a, extractable, usages) {
        checkUsages(usages, flat([privateOps, publicOps]));
        const namedCurve = ecCurve(a);
        const handle = N.ecdhKey(namedCurve, 'generate', null, true, signing);
        const privateKey = key('private', { name, namedCurve }, ecPrivateFromHandle(handle));
        privateKey.extractable = extractable; privateKey.usages = filter(usages, (u) => has(privateOps, u));
        const publicKey = key('public', { name, namedCurve }, privateKey.raw.point);
        publicKey.extractable = true; publicKey.usages = filter(usages, (u) => has(publicOps, u));
        return { __proto__: null, publicKey, privateKey };
      },
      importKey(format, data, a, extractable, usages) {
        const curve = ecCurve(a), size = ecCurves[curve].size;
        let priv;
        if (format === 'jwk') priv = jwkOf(data).d !== undefined;
        else if (format === 'pkcs8') priv = true;
        else if (has(['spki', 'raw', 'raw-public'], format)) priv = false;
        else throw notSupported('Unsupported EC import format');
        checkUsages(usages, priv ? privateOps : publicOps);
        let point, handle;
        if (format === 'jwk') {
          const jwk = jwkOf(data);
          if (jwk.kty !== 'EC') throw ecError();
          jwkCommon(jwk, usages, extractable, signing ? 'sig' : 'enc', ecError);
          if (signing && jwk.alg !== undefined && jwk.alg !== ecCurves[curve].jwa) throw ecError();
          if (jwk.crv !== curve) throw ecError();
          point = concat([bytesFrom([4]), ecPart(jwk.x, size), ecPart(jwk.y, size)]);
          if (priv) {
            handle = N.ecdhKey(curve, 'scalar', ecPart(jwk.d, size), true, signing);
            if (!same(new Uint8Array(N.ecdhExport(handle, 'public')), point)) throw ecError();
          }
        } else if (format === 'pkcs8') {
          handle = N.ecdhKey(curve, 'pkcs8', parseEcDer(encodingOf(data), curve, true), true, signing);
        } else if (format === 'spki') {
          point = parseEcDer(encodingOf(data), curve, false);
        } else {
          point = publicOf(data);
        }
        if (priv) return key('private', { name, namedCurve: curve }, ecPrivateFromHandle(handle));
        return key('public', { name, namedCurve: curve }, new Uint8Array(N.ecdhValidate(curve, point)));
      },
      exportKey(format, r) {
        const curve = r.algorithm.namedCurve, priv = r.type === 'private';
        if (format === 'pkcs8') {
          if (!priv) throw accessError('The EC key type cannot be exported in this format');
          return N.ecdhExport(r.raw.handle, format);
        }
        const point = priv ? r.raw.point : r.raw;
        if (format === 'raw' || format === 'raw-public' || format === 'spki') {
          if (priv) throw accessError('The EC key type cannot be exported in this format');
          return format === 'spki' ? ab(encodeEcSpki(curve, point)) : ab(point);
        }
        if (format === 'jwk') {
          const split = 1 + ecCurves[curve].size;
          const jwk = { kty: 'EC', crv: curve, x: b64u(view(point, 1, split)), y: b64u(view(point, split)) };
          if (priv) jwk.d = b64u(new Uint8Array(N.ecdhExport(r.raw.handle, 'scalar')));
          jwk.key_ops = dedupe(r.usages);
          jwk.ext = r.extractable;
          return jwk;
        }
        throw notSupported('Unsupported EC export format');
      },
      publicKey: (r) => key('public', r.algorithm, r.raw.point),
    };
  }
  ALG.ECDSA.sign = (a, r, data) => {
    if (r.type !== 'private') throw accessError();
    return new Uint8Array(N.ecdsaSign(r.raw.handle, N.cryptoDigest(macHash(a.hash), data)));
  };
  ALG.ECDSA.verify = (a, r, sig, data) => {
    if (r.type !== 'public') throw accessError();
    return N.ecdsaVerify(encodeEcSpki(r.algorithm.namedCurve, r.raw), N.cryptoDigest(macHash(a.hash), data), sig);
  };
  function agreementBits(secret, length) {
    return length === null ? secret : N.keyTruncate(secret, length);
  }
  function peerKey(a, r) {
    const peer = record(a.public);
    if (r.type !== 'private') throw accessError();
    if (peer.type !== 'public') throw accessError('The public member must be a public key');
    if (peer.algorithm.name !== r.algorithm.name) throw accessError('Key agreement requires keys of the same algorithm');
    if (peer.algorithm.namedCurve !== r.algorithm.namedCurve) throw accessError('Key agreement requires keys on the same curve');
    return peer;
  }
  ALG.ECDH.deriveBits = (a, r, length) => {
    const peer = peerKey(a, r);
    return agreementBits(N.ecdhDerive(r.raw.handle, peer.raw), length);
  };

  // -------------------------------------- Ed25519 / Ed448 / X25519 / X448
  const OKP_INFO = {
    Ed25519: { size: 32, oid: 0x70, sign: true },
    Ed448: { size: 57, oid: 0x71, sign: true },
    X25519: { size: 32, oid: 0x6e, sign: false },
    X448: { size: 56, oid: 0x6f, sign: false },
  };
  const okpError = () => dataError('Invalid key encoding');
  function okpPublic(name, secret) {
    switch (name) {
      case 'Ed25519': return new Uint8Array(N.ed25519KeyBytes(N.ed25519Key(secret, null, false), false));
      case 'X25519': return new Uint8Array(N.x25519KeyBytes(N.x25519Key(secret, null, false), false));
      case 'Ed448': return new Uint8Array(N.ed448Public(secret));
      default: return new Uint8Array(N.x448(secret, null));
    }
  }
  for (let index = 0; index < OKP.length; index++) {
    const name = OKP[index];
    const info = OKP_INFO[name];
    const privateOps = info.sign ? ['sign'] : ['deriveBits', 'deriveKey'];
    const publicOps = info.sign ? ['verify'] : [];
    const oid = bytesFrom([6, 3, 0x2b, 0x65, info.oid]);
    const privateKey = (secret, pub) => key('private', { name }, { __proto__: null, secret, pub: pub || okpPublic(name, secret) });
    ALG[name] = {
      __proto__: null,
      generate(a, extractable, usages) {
        checkUsages(usages, flat([privateOps, publicOps]));
        const priv = privateKey(N.keyRandom(info.size));
        priv.extractable = extractable; priv.usages = filter(usages, (u) => has(privateOps, u));
        const pub = key('public', { name }, priv.raw.pub);
        pub.extractable = true; pub.usages = filter(usages, (u) => has(publicOps, u));
        return { __proto__: null, publicKey: pub, privateKey: priv };
      },
      importKey(format, data, a, extractable, usages) {
        let priv;
        if (format === 'jwk') priv = jwkOf(data).d !== undefined;
        else if (format === 'pkcs8' || format === 'raw-seed') priv = true;
        else if (has(['spki', 'raw', 'raw-public'], format)) priv = false;
        else throw notSupported('Unsupported key format');
        checkUsages(usages, priv ? privateOps : publicOps);
        if (format === 'jwk') {
          const jwk = jwkOf(data);
          if (jwk.kty !== 'OKP') throw okpError();
          if (jwk.crv !== name) throw okpError();
          if (info.sign && jwk.alg !== undefined && jwk.alg !== 'EdDSA' && jwk.alg !== name) throw okpError();
          jwkCommon(jwk, usages, extractable, info.sign ? 'sig' : 'enc', okpError);
          const pub = keyPart(jwk.x, info.size, okpError);
          if (!priv) return key('public', { name }, pub);
          const secret = keyPart(jwk.d, info.size, okpError);
          const r = privateKey(secret);
          if (!same(r.raw.pub, pub)) throw okpError();
          return r;
        }
        let bytes = encodingOf(data);
        if (format === 'spki') {
          bytes = parseSpki(bytes, oid, okpError);
        } else if (format === 'pkcs8') {
          const inner = parsePkcs8(bytes, oid, okpError);
          const octets = derField(inner, 0, 4, okpError);
          if (octets.end !== len(inner)) throw okpError();
          bytes = octets.data;
        }
        if (len(bytes) !== info.size) throw okpError();
        return priv ? privateKey(secretOf(bytes)) : key('public', { name }, publicOf(bytes));
      },
      exportKey(format, r) {
        const priv = r.type === 'private';
        const pub = priv ? r.raw.pub : r.raw;
        if (format === 'jwk') {
          const jwk = { kty: 'OKP', crv: name, x: b64u(pub) };
          if (info.sign) jwk.alg = name;
          if (priv) jwk.d = b64u(keyBytes(r.raw.secret));
          jwk.key_ops = dedupe(r.usages);
          jwk.ext = r.extractable;
          return jwk;
        }
        if ((format === 'raw' || format === 'raw-public' || format === 'spki') && !priv) {
          return format === 'spki' ? ab(der(0x30, concat([der(0x30, oid), der(3, concat([bytesFrom([0]), pub]))]))) : ab(pub);
        }
        if (format === 'raw-seed' && priv) return ab(keyBytes(r.raw.secret));
        if (format === 'pkcs8' && priv) return ab(encodePkcs8(oid, der(4, keyBytes(r.raw.secret))));
        if (has(['raw', 'raw-public', 'spki', 'raw-seed', 'pkcs8'], format)) throw accessError('The key type cannot be exported in this format');
        throw notSupported('Unsupported key format');
      },
      publicKey: (r) => key('public', { name }, r.raw.pub),
    };
  }
  ALG.Ed25519.sign = (a, r, data) => {
    if (r.type !== 'private') throw accessError();
    return new Uint8Array(N.ed25519Sign(N.ed25519Key(r.raw.secret, null, false), data));
  };
  ALG.Ed25519.verify = (a, r, sig, data) => {
    if (r.type !== 'public') throw accessError();
    return N.ed25519Verify(r.raw, data, sig);
  };
  ALG.Ed448.sign = (a, r, data) => {
    if (a.context && a.context.length > 255) throw opError('The context must be at most 255 bytes');
    if (r.type !== 'private') throw accessError();
    return new Uint8Array(N.ed448Sign(r.raw.secret, data, a.context || null));
  };
  ALG.Ed448.verify = (a, r, sig, data) => {
    if (a.context && a.context.length > 255) throw opError('The context must be at most 255 bytes');
    if (r.type !== 'public') throw accessError();
    return N.ed448Verify(r.raw, data, sig, a.context || null);
  };
  function montgomery(name) {
    return (a, r, length) => {
      const peer = peerKey(a, r);
      const secret = name === 'X25519' ? N.x25519Derive(N.x25519Key(r.raw.secret, null, false), peer.raw)
        : N.x448(r.raw.secret, peer.raw);
      if (N.keyIsZero(secret)) throw opError('The peer contributed no key material');
      return agreementBits(secret, length);
    };
  }
  ALG.X25519.deriveBits = montgomery('X25519');
  ALG.X448.deriveBits = montgomery('X448');

  // ------------------------------------- ML-KEM, hybrid KEMs and ML-DSA
  const PQ = {
    'ML-KEM-512': { oid: 0x401, seed: 64, pub: 800, kem: true },
    'ML-KEM-768': { oid: 0x402, seed: 64, pub: 1184, kem: true },
    'ML-KEM-1024': { oid: 0x403, seed: 64, pub: 1568, kem: true },
    'MLKEM768-P256': { seed: 32, pub: 1249, kem: true },
    'MLKEM768-X25519': { seed: 32, pub: 1216, kem: true },
    'MLKEM1024-P384': { seed: 32, pub: 1665, kem: true },
    'ML-DSA-44': { oid: 0x311, seed: 32, pub: 1312 },
    'ML-DSA-65': { oid: 0x312, seed: 32, pub: 1952 },
    'ML-DSA-87': { oid: 0x313, seed: 32, pub: 2592 },
  };
  const PQ_NAMES = keysOf(PQ);
  for (let index = 0; index < PQ_NAMES.length; index++) {
    const name = PQ_NAMES[index];
    const info = PQ[name];
    const privateOps = info.kem ? ['decapsulateKey', 'decapsulateBits'] : ['sign'];
    const publicOps = info.kem ? ['encapsulateKey', 'encapsulateBits'] : ['verify'];
    const oid = info.oid && bytesFrom([6, 9, 0x60, 0x86, 0x48, 1, 0x65, 3, 4, info.oid >> 8, info.oid & 0xff]);
    const formats = oid ? ['spki', 'pkcs8', 'raw-public', 'raw-seed', 'jwk'] : ['raw-public', 'raw-seed', 'jwk'];
    const privateKey = (seed) => key('private', { name }, { __proto__: null, seed, pub: new Uint8Array(N.pqPublic(name, seed)) });
    ALG[name] = {
      __proto__: null,
      generate(a, extractable, usages) {
        checkUsages(usages, flat([privateOps, publicOps]));
        const priv = privateKey(N.keyRandom(info.seed));
        priv.extractable = extractable; priv.usages = filter(usages, (u) => has(privateOps, u));
        const pub = key('public', { name }, priv.raw.pub);
        pub.extractable = true; pub.usages = filter(usages, (u) => has(publicOps, u));
        return { __proto__: null, publicKey: pub, privateKey: priv };
      },
      importKey(format, data, a, extractable, usages) {
        if (!has(formats, format)) throw notSupported('Unsupported key format');
        if (format === 'jwk') {
          const jwk = jwkOf(data);
          const priv = jwk.priv !== undefined;
          checkUsages(usages, priv ? privateOps : publicOps);
          if (jwk.kty !== 'AKP') throw dataError('The JWK "kty" member was not "AKP"');
          if (jwk.alg !== name) throw dataError('The JWK "alg" member was inconsistent');
          jwkCommon(jwk, usages, extractable, info.kem ? 'enc' : 'sig');
          if (priv) {
            const r = privateKey(keyPart(jwk.priv, info.seed, dataError));
            if (jwk.pub !== b64u(r.raw.pub)) throw dataError('The JWK "pub" member does not match the private key');
            return r;
          }
          return key('public', { name }, keyPart(jwk.pub, info.pub, dataError));
        }
        const priv = format === 'pkcs8' || format === 'raw-seed';
        checkUsages(usages, priv ? privateOps : publicOps);
        let bytes = encodingOf(data);
        if (format === 'spki') {
          bytes = parseSpki(bytes, oid, dataError);
        } else if (format === 'pkcs8') {
          const inner = parsePkcs8(bytes, oid, dataError);
          if (at(inner, 0) === 0x04) throw notSupported('Expanded private keys are not supported');
          if (at(inner, 0) === 0x30) {
            // seed and expanded key: the seed defines the key; the expanded
            // form must belong to it.
            const both = derField(inner, 0, 0x30, dataError);
            if (both.end !== len(inner)) throw dataError();
            const seed = derField(both.data, 0, 4, dataError);
            const expanded = derField(both.data, seed.end, 4, dataError);
            if (expanded.end !== len(both.data) || len(seed.data) !== info.seed) throw dataError();
            bytes = seed.data;
          } else {
            const seed = derField(inner, 0, 0x80, dataError);
            if (seed.end !== len(inner)) throw dataError();
            bytes = seed.data;
          }
          if (len(bytes) !== info.seed) throw dataError('Invalid seed length');
        } else if (format === 'raw-seed') {
          if (len(bytes) !== info.seed) throw dataError('Invalid seed length');
        } else if (!oid && len(bytes) !== info.pub) {
          throw dataError('Invalid public key length');
        }
        return priv ? privateKey(secretOf(bytes)) : key('public', { name }, publicOf(bytes));
      },
      exportKey(format, r) {
        const priv = r.type === 'private';
        if (!has(formats, format)) throw notSupported('Unsupported key format');
        if (format === 'jwk') {
          const jwk = { kty: 'AKP', alg: name, pub: b64u(priv ? r.raw.pub : r.raw) };
          if (priv) jwk.priv = b64u(keyBytes(r.raw.seed));
          jwk.key_ops = dedupe(r.usages);
          jwk.ext = r.extractable;
          return jwk;
        }
        if ((format === 'spki' || format === 'raw-public') !== !priv) throw accessError('The key type cannot be exported in this format');
        if (format === 'raw-public') return ab(r.raw);
        if (format === 'raw-seed') return ab(keyBytes(r.raw.seed));
        if (format === 'spki') return ab(encodeSpki(oid, r.raw));
        return ab(encodePkcs8(oid, der(0x80, keyBytes(r.raw.seed))));
      },
      publicKey: (r) => key('public', { name }, r.raw.pub),
    };
    if (info.kem) {
      ALG[name].encapsulate = (a, r) => {
        if (r.type !== 'public') throw accessError();
        const out = N.pqEncaps(name, r.raw);
        return { __proto__: null, sharedKey: out.sharedKey, ciphertext: new Uint8Array(out.ciphertext) };
      };
      ALG[name].decapsulate = (a, r, ct) => {
        if (r.type !== 'private') throw accessError();
        return N.pqDecaps(name, r.raw.seed, ct);
      };
      ALG[name].sharedKeyLength = () => 256;
    } else {
      ALG[name].sign = (a, r, data) => {
        if (a.context && a.context.length > 255) throw opError('The context must be at most 255 bytes');
        if (r.type !== 'private') throw accessError();
        return new Uint8Array(N.pqSign(name, r.raw.seed, data, a.context || new Uint8Array(0)));
      };
      ALG[name].verify = (a, r, sig, data) => {
        if (a.context && a.context.length > 255) throw opError('The context must be at most 255 bytes');
        if (r.type !== 'public') throw accessError();
        return N.pqVerify(name, r.raw, data, sig, a.context || new Uint8Array(0));
      };
    }
  }

  // --------------------------------------------------------------- digests
  const DIGEST = { __proto__: null };
  const digestOf = (name) => (a, data) => new Uint8Array(N.cryptoDigest(name, data));
  const sha3 = (name) => (a, data) => new Uint8Array(N.cryptoKeccak(name, data, 0));
  for (let i = 0; i < SHA.length; i++) DIGEST[SHA[i]] = digestOf(SHA[i]);
  for (let i = 0; i < SHA3.length; i++) DIGEST[SHA3[i]] = sha3(SHA3[i]);
  const CSHAKE = ['cSHAKE128', 'cSHAKE256'], TURBO = ['TurboSHAKE128', 'TurboSHAKE256'], KT = ['KT128', 'KT256'];
  for (let i = 0; i < CSHAKE.length; i++) {
    const name = CSHAKE[i];
    DIGEST[name] = (a, data) => {
      if (a.outputLength % 8) throw notSupported('The output length must be a multiple of 8 bits');
      return new Uint8Array(N.cryptoKeccak(name, data, a.outputLength / 8, a.functionName || null, a.customization || null));
    };
  }
  for (let i = 0; i < TURBO.length; i++) {
    const name = TURBO[i];
    DIGEST[name] = (a, data) => {
      if (!a.outputLength || a.outputLength % 8) throw opError('The output length must be a positive multiple of 8 bits');
      const d = a.domainSeparation === undefined ? 0x1f : a.domainSeparation;
      if (d < 1 || d > 0x7f) throw opError('Invalid domain separation byte');
      return new Uint8Array(N.cryptoKeccak(name, data, a.outputLength / 8, d));
    };
  }
  for (let i = 0; i < KT.length; i++) {
    const name = KT[i];
    DIGEST[name] = (a, data) => {
      if (!a.outputLength || a.outputLength % 8) throw opError('The output length must be a positive multiple of 8 bits');
      return new Uint8Array(N.cryptoKeccak(name, data, a.outputLength / 8, a.customization || null));
    };
  }

  // --------------------------------------------------------------- methods
  const toBuffer = (v) => isUint8Array(v) ? ab(v) : v;
  function settle(value, map) {
    if (value !== null && typeof value === 'object' && !isUint8Array(value) && value.pending !== undefined) return then(value.pending, map);
    return map(value);
  }
  const algorithmOf = (name) => {
    const handler = ALG[name];
    if (!handler) throw notSupported();
    return handler;
  };
  function checkKeyFor(r, name, usage) {
    if (r.algorithm.name !== name) throw accessError('The requested operation is not valid for the provided key');
    if (!N.keyAllows(r.state, usage)) throw accessError(`The key does not allow the '${usage}' operation`);
  }
  function emptyUsageCheck(r) {
    if ((r.type === 'secret' || r.type === 'private') && !r.usages.length) throw syntaxError('Usages cannot be empty when creating a key.');
  }
  function importOp(format, keyData, normalized, extractable, usages) {
    const handler = algorithmOf(normalized.name);
    if (!handler.importKey) throw notSupported();
    const r = handler.importKey(format, keyData, normalized, extractable, usages);
    r.extractable = extractable;
    r.usages = dedupe(usages);
    emptyUsageCheck(r);
    return makeKey(r);
  }
  function exportOp(format, k) {
    const r = record(k);
    if (!registered('exportKey', r.algorithm.name)) throw notSupported('The key algorithm does not support export');
    if (!N.keyExtractable(r.state)) throw accessError('key is not extractable');
    return ALG[r.algorithm.name].exportKey(format, r);
  }
  function keyDataFor(format, keyData) {
    if (format === 'jwk') {
      if (keyData.__jwk !== true) throw new TypeError('A JsonWebKey is required for the jwk format');
      return keyData;
    }
    if (keyData.__jwk === true) throw new TypeError('A BufferSource is required for this key format');
    return bytesOf(keyData.value);
  }
  // keyData union: BufferSource or JsonWebKey.
  function keyDataArg(v) {
    if (bufferKind(v) !== null) return { __jwk: false, value: v };
    return { __jwk: true, value: jsonWebKey(v) };
  }
  // The unwrapped text is parsed natively: private members stay in handles.
  function parseJwk(bytes) {
    const parsed = N.keyJwk(bytes);
    if (parsed === null) throw dataError('The unwrapped key is not a valid JWK');
    const jwk = jsonWebKey(jsonParse(parsed.public));
    for (const m in parsed.secret) jwk[m] = parsed.secret[m];
    if (jwk.kty === undefined) throw dataError('The JWK "kty" member is missing');
    return { __jwk: true, value: jwk };
  }

  // The text of an exported JsonWebKey, written from its own members: no
  // toJSON of the page's runs over key material.
  function jwkText(jwk) {
    const quote = (v) => typeof v === 'string' ? jsonStringify(v) : v ? 'true' : 'false';
    const names = keysOf(jwk);
    let out = '';
    for (let i = 0; i < names.length; i++) {
      const value = jwk[names[i]];
      let text = '';
      if (typeof value === 'object') {
        for (let j = 0; j < value.length; j++) text += (j ? ',' : '') + quote(value[j]);
        text = '[' + text + ']';
      } else text = quote(value);
      out += (i ? ',' : '') + jsonStringify(names[i]) + ':' + text;
    }
    return '{' + out + '}';
  }
  const ARITY = { encrypt: 3, decrypt: 3, sign: 3, verify: 4, digest: 2, generateKey: 3, deriveKey: 5, deriveBits: 2,
    importKey: 5, exportKey: 2, wrapKey: 4, unwrapKey: 7, encapsulateKey: 5, encapsulateBits: 2, decapsulateKey: 6,
    decapsulateBits: 3, getPublicKey: 2 };
  const METHODS = {
    encrypt: (alg, k, data) => cipherOp('encrypt', alg, k, data),
    decrypt: (alg, k, data) => cipherOp('decrypt', alg, k, data),
    sign(algorithm, k, data) {
      const a = normalize(algorithm, 'sign');
      const bytes = bytesOf(data), r = record(k);
      checkKeyFor(r, a.name, 'sign');
      return settle(ALG[a.name].sign(a, r, bytes), toBuffer);
    },
    verify(algorithm, k, signature, data) {
      const a = normalize(algorithm, 'verify');
      const sig = bytesOf(signature), bytes = bytesOf(data), r = record(k);
      checkKeyFor(r, a.name, 'verify');
      return ALG[a.name].verify(a, r, sig, bytes);
    },
    digest(algorithm, data) {
      const a = normalize(algorithm, 'digest');
      return ab(DIGEST[a.name](a, bytesOf(data)));
    },
    generateKey(algorithm, extractable, usages) {
      const a = normalize(algorithm, 'generateKey');
      const result = algorithmOf(a.name).generate(a, extractable, usages);
      return settle(result, (res) => {
        if (res.privateKey) {
          res.privateKey.usages = dedupe(res.privateKey.usages);
          res.publicKey.usages = dedupe(res.publicKey.usages);
          emptyUsageCheck(res.privateKey);
          return { publicKey: makeKey(res.publicKey), privateKey: makeKey(res.privateKey) };
        }
        res.extractable = extractable;
        res.usages = dedupe(usages);
        emptyUsageCheck(res);
        return makeKey(res);
      });
    },
    deriveKey(algorithm, baseKey, derivedKeyType, extractable, usages) {
      const a = normalize(algorithm, 'deriveBits');
      const importAlg = normalize(derivedKeyType, 'importKey');
      const lengthAlg = normalize(derivedKeyType, 'get key length');
      const r = record(baseKey);
      checkKeyFor(r, a.name, 'deriveKey');
      const length = algorithmOf(lengthAlg.name).keyLength(lengthAlg);
      return settle(ALG[a.name].deriveBits(a, r, length), (secret) =>
        importOp('raw-secret', secret, importAlg, extractable, usages));
    },
    deriveBits(algorithm, baseKey, length) {
      const a = normalize(algorithm, 'deriveBits');
      const r = record(baseKey);
      checkKeyFor(r, a.name, 'deriveBits');
      return settle(ALG[a.name].deriveBits(a, r, length), (bits) => N.keyReveal(bits));
    },
    importKey(format, keyData, algorithm, extractable, usages) {
      const a = normalize(algorithm, 'importKey');
      const data = keyDataFor(format, keyData);
      return importOp(format, data, a, extractable, usages);
    },
    exportKey: (format, k) => exportOp(format, k),
    wrapKey(format, k, wrappingKey, wrapAlgorithm) {
      let a, wrap = true;
      try { a = normalize(wrapAlgorithm, 'wrapKey'); } catch (e) { a = normalize(wrapAlgorithm, 'encrypt'); wrap = false; }
      checkKeyFor(record(wrappingKey), a.name, 'wrapKey');
      const exported = exportOp(format, k);
      const bytes = format === 'jwk' ? encodeText(jwkText(exported)) : new Uint8Array(exported);
      const handler = ALG[a.name];
      return toBuffer(wrap ? handler.wrap(a, record(wrappingKey), bytes) : handler.encrypt(a, record(wrappingKey), bytes, true));
    },
    unwrapKey(format, wrappedKey, unwrappingKey, unwrapAlgorithm, unwrappedKeyAlgorithm, extractable, usages) {
      let a, unwrap = true;
      try { a = normalize(unwrapAlgorithm, 'unwrapKey'); } catch (e) { a = normalize(unwrapAlgorithm, 'decrypt'); unwrap = false; }
      const importAlg = normalize(unwrappedKeyAlgorithm, 'importKey');
      const wrapped = bytesOf(wrappedKey);
      const r = record(unwrappingKey);
      checkKeyFor(r, a.name, 'unwrapKey');
      const handler = ALG[a.name];
      const bytes = unwrap ? handler.unwrap(a, r, wrapped) : handler.decrypt(a, r, wrapped, true);
      const data = format === 'jwk' ? parseJwk(bytes) : bytes;
      return importOp(format, data, importAlg, extractable, usages);
    },
    encapsulateKey(algorithm, k, sharedKeyAlgorithm, extractable, usages) {
      const a = normalize(algorithm, 'encapsulate');
      const importAlg = normalize(sharedKeyAlgorithm, 'importKey');
      const r = record(k);
      checkKeyFor(r, a.name, 'encapsulateKey');
      const bits = ALG[a.name].encapsulate(a, r);
      return { sharedKey: importOp('raw-secret', bits.sharedKey, importAlg, extractable, usages), ciphertext: ab(bits.ciphertext) };
    },
    encapsulateBits(algorithm, k) {
      const a = normalize(algorithm, 'encapsulate');
      const r = record(k);
      checkKeyFor(r, a.name, 'encapsulateBits');
      const bits = ALG[a.name].encapsulate(a, r);
      return { sharedKey: N.keyReveal(bits.sharedKey), ciphertext: ab(bits.ciphertext) };
    },
    decapsulateKey(algorithm, k, ciphertext, sharedKeyAlgorithm, extractable, usages) {
      const a = normalize(algorithm, 'decapsulate');
      const importAlg = normalize(sharedKeyAlgorithm, 'importKey');
      const ct = bytesOf(ciphertext);
      const r = record(k);
      checkKeyFor(r, a.name, 'decapsulateKey');
      const secret = ALG[a.name].decapsulate(a, r, ct);
      return importOp('raw-secret', secret, importAlg, extractable, usages);
    },
    decapsulateBits(algorithm, k, ciphertext) {
      const a = normalize(algorithm, 'decapsulate');
      const ct = bytesOf(ciphertext);
      const r = record(k);
      checkKeyFor(r, a.name, 'decapsulateBits');
      return N.keyReveal(ALG[a.name].decapsulate(a, r, ct));
    },
    getPublicKey(k, usages) {
      const r = record(k);
      const handler = ALG[r.algorithm.name];
      if (!handler || !handler.publicKey) throw notSupported('The algorithm cannot derive a public key');
      if (r.type !== 'private') throw accessError('A private key is required');
      const publicOps = ['encrypt', 'verify', 'wrapKey', 'encapsulateKey', 'encapsulateBits'];
      checkUsages(usages, filter(publicOps, (u) => supportsUsage(r.algorithm.name, u)));
      const pub = handler.publicKey(r);
      pub.algorithm = r.algorithm;
      pub.extractable = true;
      pub.usages = dedupe(usages);
      return makeKey(pub);
    },
  };
  function supportsUsage(name, usage) {
    if (has(RSA, name)) return has(rsaUsages(name, false), usage);
    if (name === 'ECDSA' || name === 'Ed25519' || name === 'Ed448' || has(MLDSA, name)) return usage === 'verify';
    if (has(MLKEM, name) || has(HYBRID, name)) return usage === 'encapsulateKey' || usage === 'encapsulateBits';
    return false;
  }
  function cipherOp(op, algorithm, k, data) {
    const a = normalize(algorithm, op);
    const bytes = bytesOf(data), r = record(k);
    checkKeyFor(r, a.name, op);
    return toBuffer(ALG[a.name][op](a, r, bytes, false));
  }

  // Web IDL argument conversion for each method, in argument order.
  const CONVERT = {
    encrypt: [algorithmIdentifier, cryptoKey, bufferSource],
    decrypt: [algorithmIdentifier, cryptoKey, bufferSource],
    sign: [algorithmIdentifier, cryptoKey, bufferSource],
    verify: [algorithmIdentifier, cryptoKey, bufferSource, bufferSource],
    digest: [algorithmIdentifier, bufferSource],
    generateKey: [algorithmIdentifier, (v) => !!v, usageList],
    deriveKey: [algorithmIdentifier, cryptoKey, algorithmIdentifier, (v) => !!v, usageList],
    deriveBits: [algorithmIdentifier, cryptoKey, (v) => v === undefined || v === null ? null : enforceRange(v, 0xffffffff)],
    importKey: [(v) => enumOf(v, FORMATS, 'KeyFormat'), keyDataArg, algorithmIdentifier, (v) => !!v, usageList],
    exportKey: [(v) => enumOf(v, FORMATS, 'KeyFormat'), cryptoKey],
    wrapKey: [(v) => enumOf(v, FORMATS, 'KeyFormat'), cryptoKey, cryptoKey, algorithmIdentifier],
    unwrapKey: [(v) => enumOf(v, FORMATS, 'KeyFormat'), bufferSource, cryptoKey, algorithmIdentifier, algorithmIdentifier, (v) => !!v, usageList],
    encapsulateKey: [algorithmIdentifier, cryptoKey, algorithmIdentifier, (v) => !!v, usageList],
    encapsulateBits: [algorithmIdentifier, cryptoKey],
    decapsulateKey: [algorithmIdentifier, cryptoKey, bufferSource, algorithmIdentifier, (v) => !!v, usageList],
    decapsulateBits: [algorithmIdentifier, cryptoKey, bufferSource],
    getPublicKey: [cryptoKey, usageList],
  };
  function method(name, self, args) {
    try {
      if (!isSubtle(self)) throw new TypeError("Illegal invocation: 'this' is not a SubtleCrypto");
      if (args.length < ARITY[name]) throw new TypeError(`Failed to execute '${name}' on 'SubtleCrypto': ${ARITY[name]} arguments required, but only ${args.length} present.`);
      const converters = CONVERT[name];
      const values = [];
      for (let i = 0; i < converters.length; i++) append(values, converters[i](args[i]));
      return resolved(apply(METHODS[name], undefined, values));
    } catch (e) {
      return rejected(e);
    }
  }

  // ------------------------------------------------------------- supports
  const OPERATIONS = ['encrypt', 'decrypt', 'sign', 'verify', 'digest', 'generateKey', 'deriveKey', 'deriveBits', 'importKey',
    'exportKey', 'wrapKey', 'unwrapKey', 'encapsulateKey', 'encapsulateBits', 'decapsulateKey', 'decapsulateBits', 'getPublicKey'];
  // Run the steps of an operation that do not need a key or data.
  function supportedSteps(op, a, length) {
    const name = a.name;
    switch (op) {
      case 'encrypt': case 'decrypt':
        if (name === 'AES-CBC') return a.iv.length === 16;
        if (name === 'AES-CTR') return a.counter.length === 16 && a.length > 0 && a.length <= 128;
        if (name === 'AES-GCM') return a.tagLength === undefined || has([32, 64, 96, 104, 112, 120, 128], a.tagLength);
        if (name === 'AES-OCB') return a.iv.length > 0 && a.iv.length <= 15 && (a.tagLength === undefined || has([64, 96, 128], a.tagLength));
        if (name === 'ChaCha20-Poly1305') return a.iv.length === 12 && (a.tagLength === undefined || a.tagLength === 128);
        return true;
      case 'sign': case 'verify':
        if (a.context && a.context.length > 255) return false;
        if (has(KMAC, name)) return a.outputLength % 8 === 0;
        if (name === 'ECDSA') return !!HASH_INFO[a.hash.name];
        return true;
      case 'digest':
        if (stringSlice(name, 0, 6) === 'cSHAKE') return a.outputLength % 8 === 0;
        if (stringSlice(name, 0, 10) === 'TurboSHAKE') {
          const d = a.domainSeparation === undefined ? 0x1f : a.domainSeparation;
          return a.outputLength > 0 && a.outputLength % 8 === 0 && d >= 1 && d <= 0x7f;
        }
        if (stringSlice(name, 0, 2) === 'KT') return a.outputLength > 0 && a.outputLength % 8 === 0;
        return true;
      case 'generateKey':
        try { settle(ALG[name].generate(a, false, []), () => {}); } catch (e) { return e.name === 'SyntaxError'; }
        return true;
      case 'importKey':
        if (a.hash && !HASH_INFO[a.hash.name]) return false;
        if (name === 'HMAC' && a.length === 0) return false;
        if (has(EC, name)) return !!ecCurves[a.namedCurve];
        if (has(KMAC, name)) return a.length === undefined || a.length % 8 === 0;
        return true;
      case 'deriveBits':
        if (name === 'HKDF' || name === 'PBKDF2') {
          if (!HASH_INFO[a.hash.name] || length === null || length % 8) return false;
          return name === 'HKDF' ? length <= 255 * HASH_INFO[a.hash.name][1] * 8 : a.iterations > 0;
        }
        if (has(ARGON2, name)) {
          return length !== null && length >= 32 && length % 8 === 0 && (a.version === undefined || a.version === 0x13) &&
            a.parallelism > 0 && a.parallelism <= 0xffffff && a.memory >= 8 * a.parallelism && a.passes > 0;
        }
        {
          const peer = record(a.public);
          if (peer.type !== 'public' || peer.algorithm.name !== name) return false;
          if (length !== null && name !== 'ECDH' && length > (name === 'X448' ? 448 : 256)) return false;
          if (length !== null && name === 'ECDH') return length <= ecCurves[peer.algorithm.namedCurve].size * 8;
          return true;
        }
      case 'get key length':
        try { algorithmOf(name).keyLength(a); } catch (e) { return false; }
        return true;
      default:
        return true;
    }
  }
  function checkSupport(op, alg, length) {
    if (op === 'encapsulateKey' || op === 'encapsulateBits') op = 'encapsulate';
    if (op === 'decapsulateKey' || op === 'decapsulateBits') op = 'decapsulate';
    if (op === 'getPublicKey') {
      let a;
      try { a = normalize(alg, 'exportKey'); } catch (e) { return false; }
      return !!(ALG[a.name] && ALG[a.name].publicKey);
    }
    let a;
    try { a = normalize(alg, op); } catch (e) {
      if (op === 'wrapKey') return checkSupport('encrypt', alg, length);
      if (op === 'unwrapKey') return checkSupport('decrypt', alg, length);
      return false;
    }
    try { return supportedSteps(op, a, length); } catch (e) { return false; }
  }
  function supports(args) {
    if (args.length < 2) throw new TypeError(`Failed to execute 'supports' on 'SubtleCrypto': 2 arguments required, but only ${args.length} present.`);
    const operation = str(args[0]);
    const algorithm = algorithmIdentifier(args[1]);
    const extra = args[2];
    const additional = extra !== null && extra !== undefined && (typeof extra === 'object' || typeof extra === 'function' || typeof extra === 'string');
    if (!additional) {
      const length = extra === undefined || extra === null ? null : enforceRange(extra, 0xffffffff);
      if (!has(OPERATIONS, operation)) return false;
      return checkSupport(operation, algorithm, length);
    }
    const additionalAlgorithm = algorithmIdentifier(extra);
    if (!has(OPERATIONS, operation)) return false;
    let op = operation, length = null;
    if ((op === 'deriveKey' || op === 'unwrapKey') && !checkSupport('importKey', additionalAlgorithm, null)) return false;
    if (op === 'wrapKey' && !checkSupport('exportKey', additionalAlgorithm, null)) return false;
    if (op === 'encapsulateKey' || op === 'decapsulateKey') {
      let a, imported;
      try { a = normalize(algorithm, 'get shared key length'); } catch (e) { return false; }
      const sharedLength = ALG[a.name].sharedKeyLength();
      try { imported = normalize(additionalAlgorithm, 'importKey'); } catch (e) { return false; }
      if (!supportedSteps('importKey', imported, null)) return false;
      try { ALG[imported.name].importKey('raw-secret', new Uint8Array(sharedLength / 8), imported, false, []); } catch (e) { return false; }
    }
    if (op === 'deriveKey') {
      if (!checkSupport('get key length', additionalAlgorithm, null)) return false;
      const lengthAlg = normalize(additionalAlgorithm, 'get key length');
      length = algorithmOf(lengthAlg.name).keyLength(lengthAlg);
      op = 'deriveBits';
    }
    return checkSupport(op, algorithm, length);
  }

  // -------------------------------------------------------- serialization
  const isRsa = (name) => name === 'RSA-OAEP' || name === 'RSA-PSS' || name === 'RSASSA-PKCS1-v1_5';
  const isOkp = (name) => name === 'Ed25519' || name === 'Ed448' || name === 'X25519' || name === 'X448';
  const isPq = (name) => name[0] === 'M' && name[1] === 'L';
  const plain = (object) => {
    // No prototype: an accessor of the page's takes no part in the copy.
    const out = { __proto__: null };
    const names = keysOf(object);
    for (let i = 0; i < names.length; i++) out[names[i]] = object[names[i]];
    return out;
  };
  const listOf = (bytes) => {
    const out = [];
    for (let i = 0; i < bytes.length; i++) append(out, bytes[i]);
    return out;
  };
  function serialize(r) {
    let raw = r.raw, kind = 'bytes';
    const name = r.algorithm.name;
    // Private material stays in opaque handles: only the message encoder
    // writes it out, whether or not the key is extractable.
    // Names are compared one by one: a script's replacement of a list method
    // must not change what is stored.
    if (isRsa(name)) { raw = N.keyCarry(r.raw, r.type === 'private'); kind = 'rsa'; }
    else if ((name === 'ECDH' || name === 'ECDSA') && r.type === 'private') { raw = N.keyCarry(r.raw.handle, true); kind = 'ec'; }
    else if (r.type === 'private' && name !== 'HMAC' && (isOkp(name) || isPq(name))) { raw = isOkp(name) ? r.raw.secret : r.raw.seed; kind = 'seed'; }
    const algorithm = plain(r.algorithm);
    algorithm.name = N.keyName(r.state);
    if (algorithm.publicExponent) algorithm.publicExponent = listOf(algorithm.publicExponent);
    // What the key may do is read from its native state.
    return { __proto__: null, type: r.type, extractable: N.keyExtractable(r.state), usages: N.keyUsages(r.state), algorithm, kind, raw: isUint8Array(raw) ? listOf(raw) : raw };
  }
  function deserialize(d) {
    const algorithm = plain(d.algorithm);
    if (algorithm.publicExponent) algorithm.publicExponent = bytesFrom(algorithm.publicExponent);
    const name = algorithm.name;
    // Anything but a public key goes into a handle without becoming a
    // script-visible array of bytes.
    const bytes = d.type === 'public' && d.kind !== 'rsa' ? bytesFrom(d.raw) : N.keySecret(d.raw);
    let raw = bytes;
    if (d.kind === 'rsa') raw = N.rsaImport(bytes, d.type === 'private', true);
    else if (d.kind === 'ec') raw = ecPrivateFromHandle(N.ecdhKey(algorithm.namedCurve, 'pkcs8', bytes, true, name === 'ECDSA'));
    else if (d.kind === 'seed') raw = isOkp(name) ? { __proto__: null, secret: bytes, pub: okpPublic(name, bytes) } : { __proto__: null, seed: bytes, pub: new Uint8Array(N.pqPublic(name, bytes)) };
    return makeKey({ type: d.type, extractable: d.extractable, algorithm, usages: d.usages, raw });
  }

  return { method, supports, serialize, deserialize };
})
