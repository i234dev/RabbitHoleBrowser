// Writes generated test keys to IndexedDB, or (when the database is already
// there) uses the stored ones and compares with what was recorded. The stored
// database next to this file was written by the published 0.2.80 binary.
(async () => {
  const s = crypto.subtle, data = new TextEncoder().encode('fixture data'), iv = new Uint8Array(16).fill(3), salt = new Uint8Array(16).fill(5);
  const b = (x) => Array.from(new Uint8Array(x)).join(',');
  const show = (o) => JSON.stringify(o, (k, v) => v instanceof Uint8Array ? Array.from(v) : v);
  const EC = { name: 'ECDH', namedCurve: 'P-256' };
  const rsa = (name) => ({ name, modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]), hash: 'SHA-256' });
  const specs = [
    ['aes-gcm', { name: 'AES-GCM', length: 256 }, ['encrypt', 'decrypt', 'wrapKey', 'unwrapKey'], 'cipher', { name: 'AES-GCM', iv: iv.slice(0, 12) }],
    ['aes-cbc', { name: 'AES-CBC', length: 128 }, ['encrypt', 'decrypt'], 'cipher', { name: 'AES-CBC', iv }],
    ['aes-ctr', { name: 'AES-CTR', length: 192 }, ['encrypt', 'decrypt'], 'cipher', { name: 'AES-CTR', counter: iv, length: 64 }],
    ['aes-kw', { name: 'AES-KW', length: 128 }, ['wrapKey', 'unwrapKey'], 'wrap', 'AES-KW'],
    ['aes-ocb', { name: 'AES-OCB', length: 128 }, ['encrypt', 'decrypt'], 'cipher', { name: 'AES-OCB', iv: iv.slice(0, 12) }],
    ['chacha', { name: 'ChaCha20-Poly1305' }, ['encrypt', 'decrypt'], 'cipher', { name: 'ChaCha20-Poly1305', iv: iv.slice(0, 12) }],
    ['hmac', { name: 'HMAC', hash: 'SHA-384' }, ['sign', 'verify'], 'sign', 'HMAC'],
    ['kmac', { name: 'KMAC256' }, ['sign', 'verify'], 'sign', { name: 'KMAC256', outputLength: 256 }],
    ['rsassa', rsa('RSASSA-PKCS1-v1_5'), ['sign', 'verify'], 'sign', 'RSASSA-PKCS1-v1_5'],
    ['rsa-pss', rsa('RSA-PSS'), ['sign', 'verify'], 'sign', { name: 'RSA-PSS', saltLength: 32 }],
    ['rsa-oaep', rsa('RSA-OAEP'), ['encrypt', 'decrypt'], 'public', { name: 'RSA-OAEP' }],
    ['ecdsa', { name: 'ECDSA', namedCurve: 'P-384' }, ['sign', 'verify'], 'sign', { name: 'ECDSA', hash: 'SHA-256' }],
    ['ecdh', EC, ['deriveKey', 'deriveBits'], 'derive', 'ECDH'],
    ['ed25519', { name: 'Ed25519' }, ['sign', 'verify'], 'sign', 'Ed25519'],
    ['ed448', { name: 'Ed448' }, ['sign', 'verify'], 'sign', 'Ed448'],
    ['x25519', { name: 'X25519' }, ['deriveKey', 'deriveBits'], 'derive', 'X25519'],
    ['x448', { name: 'X448' }, ['deriveKey', 'deriveBits'], 'derive', 'X448'],
  ];
  for (const name of ['ML-DSA-44', 'ML-DSA-65', 'ML-DSA-87']) specs.push([name, { name }, ['sign', 'verify'], 'sign', name]);
  for (const name of ['SLH-DSA-SHA2-128f']) specs.push([name, { name }, ['sign', 'verify'], 'sign', name]);
  for (const name of ['ML-KEM-512', 'ML-KEM-768', 'ML-KEM-1024', 'MLKEM768-P256', 'MLKEM768-X25519', 'MLKEM1024-P384'])
    specs.push([name, { name }, ['encapsulateKey', 'encapsulateBits', 'decapsulateKey', 'decapsulateBits'], 'kem', name]);
  // Secrets that are imported only: derivation bases.
  const bases = [
    ['hkdf', 'HKDF', { name: 'HKDF', hash: 'SHA-256', salt, info: data }],
    ['pbkdf2', 'PBKDF2', { name: 'PBKDF2', hash: 'SHA-256', salt, iterations: 3 }],
    ['argon2id', 'Argon2id', { name: 'Argon2id', nonce: salt, parallelism: 1, memory: 32, passes: 3 }],
  ];

  const request = (r) => new Promise((ok, no) => { r.onsuccess = () => ok(r.result); r.onerror = () => no(r.error); });
  const open = indexedDB.open('keys', 1);
  let created = false;
  open.onupgradeneeded = () => { created = true; open.result.createObjectStore('keys'); };
  const db = await request(open);
  const store = (mode) => db.transaction('keys', mode).objectStore('keys');
  const meta = (k) => show([k.type, k.extractable, k.algorithm, k.usages]);
  const exported = async (k) => {
    if (!k.extractable) return await s.exportKey(k.type === 'public' ? 'spki' : k.type === 'private' ? 'pkcs8' : 'raw', k).then(() => 'allowed', (e) => e.name);
    for (const f of ['jwk', 'raw-secret', 'raw-seed', 'raw-public', 'raw', 'pkcs8', 'spki']) {
      try { const x = await s.exportKey(f, k); return f + ':' + (f === 'jwk' ? show(x) : b(x)); } catch (e) {}
    }
    return 'none';
  };
  const results = [], skipped = [];
  let checked = 0;
  const check = (label, ok) => { checked++; if (!ok) results.push(label); };

  async function prove(kind, param, priv, pub, stored) {
    if (kind === 'cipher') {
      if (!stored) return b(await s.encrypt(param, priv, data));
      const bytes = new Uint8Array(stored.split(',').map(Number));
      return b(await s.decrypt(param, priv, bytes)) === b(data) && b(await s.encrypt(param, priv, data)) === stored;
    }
    if (kind === 'public') {
      if (!stored) return b(await s.encrypt(param, pub, data));
      return b(await s.decrypt(param, priv, new Uint8Array(stored.split(',').map(Number)))) === b(data);
    }
    if (kind === 'wrap') {
      const inner = await s.importKey('raw', new Uint8Array(16).fill(9), 'AES-CBC', true, ['encrypt']);
      if (!stored) return b(await s.wrapKey('raw', inner, priv, param));
      const back = await s.unwrapKey('raw', new Uint8Array(stored.split(',').map(Number)), priv, param, 'AES-CBC', true, ['encrypt']);
      return b(await s.exportKey('raw', back)) === b(new Uint8Array(16).fill(9));
    }
    if (kind === 'sign') {
      if (!stored) return b(await s.sign(param, priv, data));
      const sig = new Uint8Array(stored.split(',').map(Number));
      return await s.verify(param, pub || priv, sig, data) && await s.verify(param, pub || priv, await s.sign(param, priv, data), data);
    }
    if (kind === 'derive') {
      const bits = b(await s.deriveBits({ name: param, public: pub }, priv, 256));
      return stored ? bits === stored : bits;
    }
    if (kind === 'kem') {
      if (!stored) { const r = await s.encapsulateBits(param, pub); return [b(r.ciphertext), b(r.sharedKey)].join('/'); }
      const [c, k] = stored.split('/');
      return b(await s.decapsulateBits(param, priv, new Uint8Array(c.split(',').map(Number)))) === k;
    }
    if (kind === 'base') {
      const bits = b(await s.deriveBits(param, priv, 256));
      return stored ? bits === stored : bits;
    }
  }

  if (created) {
    let n = 0;
    for (const [label, algorithm, usages, kind, param] of specs) {
      for (const extractable of [true, false]) {
        const id = label + (extractable ? ' extractable' : ' sealed');
        try {
          const made = await s.generateKey(algorithm, extractable, usages);
          const pair = !!made.privateKey;
          const priv = pair ? made.privateKey : made, pub = pair ? made.publicKey : null;
          const proof = await prove(kind, param, priv, pub, null);
          const record = { label, kind, param, proof };
          const keys = pair ? { priv, pub } : { priv };
          record.meta = {}; record.exported = {};
          for (const k of Object.keys(keys)) { record.meta[k] = meta(keys[k]); record.exported[k] = await exported(keys[k]); }
          await request(store('readwrite').put({ record, pair: made }, id));
          await request(store('readwrite').put({ record: { label, meta: record.meta.priv }, single: priv }, id + ' single'));
          n++;
        } catch (e) { skipped.push(id + ': ' + e.name); }
      }
    }
    for (const [label, name, param] of bases) {
      try {
        const format = name === 'Argon2id' ? 'raw-secret' : 'raw';
        const key = await s.importKey(format, new Uint8Array(32).fill(11), name, false, ['deriveBits', 'deriveKey']);
        const record = { label, kind: 'base', param, proof: await prove('base', param, key, null, null), meta: { priv: meta(key) }, exported: { priv: await exported(key) } };
        await request(store('readwrite').put({ record, pair: key }, label));
        n++;
      } catch (e) { skipped.push(label + ': ' + e.name); }
    }
    return 'wrote ' + n + ' skipped [' + skipped.join('; ') + ']';
  }

  const ids = await request(store('readonly').getAllKeys());
  for (const id of ids) {
    window.progress = id;
    try {
      const got = await request(store('readonly').get(id));
      const record = got.record;
      if (got.single) { check(id + ' meta', meta(got.single) === record.meta); continue; }
      const made = got.pair, pair = !!made.privateKey;
      const keys = pair ? { priv: made.privateKey, pub: made.publicKey } : { priv: made };
      for (const k of Object.keys(keys)) {
        check(id + ' ' + k + ' meta ' + meta(keys[k]) + ' != ' + record.meta[k], meta(keys[k]) === record.meta[k]);
        check(id + ' ' + k + ' export', await exported(keys[k]) === record.exported[k]);
      }
      check(id + ' use', await prove(record.kind, record.param, keys.priv, keys.pub || null, record.proof) === true);
      // A second round trip through the store keeps the key.
      await request(store('readwrite').put(got, id));
      const again = await request(store('readonly').get(id));
      const k = pair ? again.pair.privateKey : again.pair;
      check(id + ' again', meta(k) === record.meta.priv);
    } catch (e) { results.push(id + ': ' + e.name + ' ' + e.message); }
  }
  return 'read ' + ids.length + ' checks ' + checked + ' failures [' + results.join('; ') + ']';
})().then((r) => { document.title = r; window.result = r; }, (e) => { window.result = 'error ' + e.name + ' ' + e.message; });
