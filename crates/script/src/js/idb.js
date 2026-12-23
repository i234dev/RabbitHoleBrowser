// IndexedDB 3.0, coordinated by origin across document and worker realms: factory
// (open / deleteDatabase / databases / cmp), versioned upgrades,
// transactions with auto-commit and abort/rollback, object stores (in-line
// and out-of-line keys, key generators), indexes (unique, multiEntry),
// cursors, key ranges, requests and events.
(function (bindings, exports) {
  'use strict';
  // Internal state keys shared by the realms of the agent (see agentSymbol).
  // (Loaded lazily, after __rhNative left the global: the bindings carry it.)
  const agentSymbol = (name) => (bindings.N && bindings.N.agentSymbol) ? bindings.N.agentSymbol(name) : Symbol(name);
  const { g, N, EventTarget, Symbol, Map, defineProperty, cloneCodec, stringify, parse, mapGet, mapSet, mapForEach, setForEach, structuredCopy } = bindings;
  const define = (name, value) => defineProperty(exports, name, { value, writable: true, configurable: true });
  const hidden = (o, k, v) => defineProperty(o, k, { value: v, writable: true, configurable: true });
  const tag = (C, name) => defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const S = agentSymbol('idb.idb');
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const err = (name, msg) => new g.DOMException(msg, name);
  // IndexedDB requests enqueue database tasks, not nested HTML timers.
  // Keep each request asynchronous, without a timer ID or a nesting delay.
  const task = (f, delay = 0) => N.deferTask(f, delay);
  const make = (C, st) => { const o = Object.create(C.prototype); st.kind = C.name; hidden(o, S, st); return o; };
  // Brand checks go through the kind recorded in the internal state, so that
  // objects and methods of other realms of the agent stay interchangeable.
  const brandOk = (s, k) => !!s && (s.kind === k || (k === 'IDBRequest' && s.kind === 'IDBOpenDBRequest') || (k === 'IDBCursor' && s.kind === 'IDBCursorWithValue'));
  const isKind = (o, k) => o !== null && o !== undefined && brandOk(o[S], k);
  function brand(o, k) {
    const s = o === null || o === undefined ? undefined : o[S];
    if (!brandOk(s, k)) throw new TypeError('Illegal invocation');
    return s;
  }
  const hasOwn = (o, k) => Object.prototype.hasOwnProperty.call(o, k);
  // Own data properties without invoking setters inherited from Object.prototype.
  const append = (a, v) => defineProperty(a, a.length, { __proto__: null, value: v, writable: true, enumerable: true, configurable: true });
  const lengths = (C, table) => { for (const k of Object.keys(table)) defineProperty(C.prototype[k], 'length', { value: table[k], configurable: true }); };
  // [EnforceRange] unsigned long.
  function enforceRange(v, what) {
    const n = Number(v);
    if (!Number.isFinite(n)) throw new TypeError(`${what} is not a finite number.`);
    const t = Math.trunc(n);
    if (t < 0 || t > 4294967295) throw new TypeError(`${what} is outside the accepted range.`);
    return t;
  }

  // ------------------------------------------------------------------ keys
  function keyType(k) {
    if (typeof k === 'number') return Number.isNaN(k) ? null : 1;
    if (typeof k === 'string') return 3;
    if (typeof k !== 'object' || k === null || N.isProxy(k)) return null;
    if (k instanceof Date) return Number.isNaN(k.getTime()) ? null : 2;
    if (N.isArrayBuffer(k) || ArrayBuffer.isView(k)) return 4;
    if (Array.isArray(k)) return 5;
    return null;
  }
  function toKey(v, seen = []) {
    const t = keyType(v);
    if (t === null) throw err('DataError', 'The parameter is not a valid key.');
    if (t === 2) return new Date(v.getTime());
    if (t === 4) {
      if (N.bufferSourceDetached(v)) throw err('DataError', 'The parameter is not a valid key.');
      // The key is a copy in a buffer of this realm.
      return (ArrayBuffer.isView(v) ? new Uint8Array(v.buffer, v.byteOffset, v.byteLength) : new Uint8Array(v)).slice().buffer;
    }
    if (t === 5) {
      if (seen.includes(v)) throw err('DataError', 'The parameter is not a valid key.');
      const next = seen.concat([v]);
      const len = Math.min(Math.max(Math.trunc(Number(v.length)) || 0, 0), 9007199254740991);
      const out = [];
      for (let i = 0; i < len; i++) {
        if (!hasOwn(v, i)) throw err('DataError', 'The parameter is not a valid key.');
        append(out, toKey(v[i], next));
      }
      return out;
    }
    return v;
  }
  const validKey = (v) => { try { toKey(v); return true; } catch (e) { return false; } };
  function cmp(a, b) {
    const ta = keyType(a), tb = keyType(b);
    if (ta !== tb) return ta > tb ? 1 : -1;
    switch (ta) {
      case 1: case 3: return a === b ? 0 : a < b ? -1 : 1;
      case 2: return a.getTime() === b.getTime() ? 0 : a.getTime() < b.getTime() ? -1 : 1;
      case 4: {
        const x = new Uint8Array(a), y = new Uint8Array(b);
        for (let i = 0; i < Math.min(x.length, y.length); i++) if (x[i] !== y[i]) return x[i] < y[i] ? -1 : 1;
        return x.length === y.length ? 0 : x.length < y.length ? -1 : 1;
      }
      default: {
        for (let i = 0; i < Math.min(a.length, b.length); i++) { const c = cmp(a[i], b[i]); if (c) return c; }
        return a.length === b.length ? 0 : a.length < b.length ? -1 : 1;
      }
    }
  }
  // Extract a key from a value using a key path: own properties only, getters
  // may throw, and a missing step yields undefined (the spec's "failure").
  function evalPath(value, path) {
    if (Array.isArray(path)) {
      const out = [];
      for (const p of path) {
        const v = evalPath(value, p);
        if (v === undefined) return undefined;
        append(out, v);
      }
      return out;
    }
    if (path === '') return value;
    let v = value;
    for (const part of path.split('.')) {
      if (typeof v === 'string' && part === 'length') { v = v.length; continue; }
      if (typeof g.Blob === 'function' && v instanceof g.Blob) {
        if (part === 'size' || part === 'type' || (typeof g.File === 'function' && v instanceof g.File && (part === 'name' || part === 'lastModified'))) { v = v[part]; continue; }
      }
      if (v === null || (typeof v !== 'object' && typeof v !== 'function')) return undefined;
      if (!hasOwn(v, part)) return undefined;
      v = v[part];
      if (v === undefined) return undefined;
    }
    return v;
  }
  // Whether a key could be injected at `path` of `value` (all but the last
  // identifier must resolve to objects, or be absent so they can be created).
  function canInject(value, path) {
    const parts = path.split('.');
    parts.pop();
    let o = value;
    for (const part of parts) {
      if (o === null || (typeof o !== 'object' && typeof o !== 'function')) return false;
      if (!hasOwn(o, part)) return true;
      o = o[part];
    }
    return o !== null && (typeof o === 'object' || typeof o === 'function');
  }
  function injectKey(value, path, key) {
    const parts = path.split('.');
    let o = value;
    for (let i = 0; i < parts.length - 1; i++) {
      if (!hasOwn(o, parts[i])) defineProperty(o, parts[i], { value: {}, writable: true, enumerable: true, configurable: true });
      o = o[parts[i]];
    }
    defineProperty(o, parts[parts.length - 1], { value: key, writable: true, enumerable: true, configurable: true });
  }
  const ID_RE = (() => {
    try { return new RegExp('^[\\p{ID_Start}$_][\\p{ID_Continue}$\\u200c\\u200d]*$', 'u'); } catch (e) { return /^[A-Za-z_$\u0080-\uffff][\w$\u0080-\uffff]*$/; }
  })();
  const validPath = (p) => (Array.isArray(p) ? p.length > 0 && p.every((x) => validPath(x)) : p === '' || p.split('.').every((x) => ID_RE.test(x)));
  function cyclic(a, seen = []) {
    if (!Array.isArray(a)) return false;
    if (seen.includes(a)) return true;
    const next = seen.concat([a]);
    for (let i = 0; i < a.length; i++) if (cyclic(a[i], next)) return true;
    return false;
  }
  // WebIDL (DOMString or sequence<DOMString>) conversion.
  function toKeyPath(v) {
    if (v !== null && typeof v === 'object' && typeof v[Symbol.iterator] === 'function') {
      if (cyclic(v)) throw new RangeError('Maximum call stack size exceeded.');
      return Array.from(v, (x) => String(x));
    }
    return String(v);
  }

  // ------------------------------------------------------------- key ranges
  class IDBKeyRange {
    constructor() { ILLEGAL(); }
    get lower() { return this[S].lower; }
    get upper() { return this[S].upper; }
    get lowerOpen() { return this[S].lowerOpen; }
    get upperOpen() { return this[S].upperOpen; }
    includes(key) {
      brand(this, 'IDBKeyRange');
      if (arguments.length < 1) throw new TypeError('IDBKeyRange.includes requires a key.');
      key = toKey(key);
      const st = this[S];
      if (st.lower !== undefined) { const c = cmp(key, st.lower); if (c < 0 || (c === 0 && st.lowerOpen)) return false; }
      if (st.upper !== undefined) { const c = cmp(key, st.upper); if (c > 0 || (c === 0 && st.upperOpen)) return false; }
      return true;
    }
    static only(v) {
      if (arguments.length < 1) throw new TypeError('IDBKeyRange.only requires a key.');
      const k = toKey(v);
      return range(k, k, false, false);
    }
    static lowerBound(v, open = false) {
      if (arguments.length < 1) throw new TypeError('IDBKeyRange.lowerBound requires a key.');
      return range(toKey(v), undefined, !!open, true);
    }
    static upperBound(v, open = false) {
      if (arguments.length < 1) throw new TypeError('IDBKeyRange.upperBound requires a key.');
      return range(undefined, toKey(v), true, !!open);
    }
    static bound(l, u, lo = false, uo = false) {
      if (arguments.length < 2) throw new TypeError('IDBKeyRange.bound requires two keys.');
      l = toKey(l); u = toKey(u);
      const c = cmp(l, u);
      if (c > 0 || (c === 0 && (lo || uo))) throw err('DataError', 'The lower key is greater than the upper key.');
      return range(l, u, !!lo, !!uo);
    }
  }
  tag(IDBKeyRange, 'IDBKeyRange');
  function range(lower, upper, lowerOpen, upperOpen) { return make(IDBKeyRange, { lower, upper, lowerOpen, upperOpen }); }
  function toRange(q) {
    if (q === undefined || q === null) return null;
    if (isKind(q, 'IDBKeyRange')) return q;
    const k = toKey(q);
    return range(k, k, false, false);
  }

  // ------------------------------------------------------------ data model
  // Connection metadata contains only store and index definitions.
  // Normal transactions decode their own records on demand.
  // store: { name, keyPath, autoIncrement, gen, records: [{key, value}], indexes: Map }
  // index: { name, keyPath, unique, multiEntry, records: [{key, primaryKey}] }
  const connections = new Map();
  const copyKeyPath = (path) => Array.isArray(path) ? path.slice() : path;
  function storeSchema({ name, keyPath, autoIncrement, indexes }) {
    return {
      name, keyPath: copyKeyPath(keyPath), autoIncrement,
      indexes: new Map(Array.from(indexes, ([key, index]) => [key, {
        name: index.name, keyPath: copyKeyPath(index.keyPath),
        unique: index.unique, multiEntry: index.multiEntry,
      }])),
    };
  }
  // Stored data is encoded and decoded without any function a page can
  // replace: it never holds the encoded form.
  function encodeStores(stores, names) {
    const out = [];
    const add = (name) => append(out, [stringify(name), cloneCodec.serialize(mapGet(stores, name))]);
    if (names === undefined) mapForEach(stores, (_, name) => add(name));
    else setForEach(names, add);
    return out;
  }
  N.listenIdb((connection, oldVersion, newVersion) => {
    const db = connections.get(connection);
    if (!db) return;
    if (oldVersion === null) {
      const st = db[S];
      st.closed = true;
      st.forcedClose = true;
      for (const tx of st.txs) abortTx(tx, err('AbortError', 'The origin’s IndexedDB data was cleared.'));
      st.metadata.clear();
      closeConnectionIfIdle(db);
    } else if (!db[S].closed) {
      db.dispatchEvent(new g.IDBVersionChangeEvent('versionchange', { oldVersion, newVersion }));
    }
  });
  const deepCopy = (v) => structuredCopy(v);
  // Structured clone with the transaction inactive, as the spec requires.
  function cloneInactive(tx, v) {
    const st = tx[S];
    const was = st.active;
    st.active = false;
    try { return cloneCodec.storageClone(v); } finally { st.active = was; }
  }
  function lowerBoundIdx(list, key, field = 'key') {
    let lo = 0, hi = list.length;
    while (lo < hi) { const mid = (lo + hi) >> 1; if (cmp(list[mid][field], key) < 0) lo = mid + 1; else hi = mid; }
    return lo;
  }
  function indexEntries(idx, value, primaryKey) {
    const k = evalPath(value, idx.keyPath);
    if (k === undefined) return [];
    if (idx.multiEntry && Array.isArray(k)) {
      const keys = [];
      for (const x of k) { try { append(keys, toKey(x)); } catch (e) { /* invalid items are ignored */ } }
      keys.sort(cmp);
      const out = [];
      for (const key of keys) if (!out.length || cmp(out[out.length - 1].key, key) !== 0) append(out, { key, primaryKey });
      return out;
    }
    return validKey(k) ? [{ key: toKey(k), primaryKey }] : [];
  }
  // Indexes still to be populated hold no data yet; indexes deleted while earlier
  // requests are queued keep being maintained until the deletion is reached.
  const dyingIndexes = new WeakMap();
  function activeIndexes(s) {
    const out = [];
    for (const i of s.indexes.values()) if (!i.pending) out.push(i);
    const d = dyingIndexes.get(s);
    if (d) for (const i of d) if (!i.pending) out.push(i);
    return out;
  }
  function indexInsert(idx, entries) {
    for (const e of entries) {
      let i = lowerBoundIdx(idx.records, e.key);
      while (i < idx.records.length && cmp(idx.records[i].key, e.key) === 0 && cmp(idx.records[i].primaryKey, e.primaryKey) < 0) i++;
      insertAt(idx.records, i, e);
    }
  }
  // Stored records never pass through a page's array methods: lists are read
  // by index and changed by a native splice.
  const insertAt = (list, at, item) => N.idbSplice(list, at, 0, item);
  // Removes, a run at a time, the items `test` accepts.
  function removeWhere(list, test) {
    let end = list.length;
    for (let i = end - 1; i >= 0; i--) {
      if (test(list[i])) continue;
      if (end > i + 1) N.idbSplice(list, i + 1, end - i - 1);
      end = i;
    }
    if (end > 0) N.idbSplice(list, 0, end);
  }
  // The entries of one record. Every entry is looked at, so numbers and
  // strings, which are equal only when identical, are compared in place.
  function indexRemovePrimary(idx, primaryKey) {
    const list = idx.records, plain = typeof primaryKey !== 'object';
    for (let i = list.length - 1; i >= 0; i--) {
      const key = list[i].primaryKey;
      if (plain ? key === primaryKey : cmp(key, primaryKey) === 0) N.idbSplice(list, i, 1);
    }
  }
  function copyRange(list, from, to) {
    const out = [];
    for (let i = from; i < to && i < list.length; i++) append(out, list[i]);
    return out;
  }

  // ---------------------------------------------------------- requests
  class IDBRequest extends EventTarget {
    constructor() { super(); ILLEGAL(); }
    get result() { if (this[S].readyState !== 'done') throw err('InvalidStateError', "Failed to read the 'result' property from 'IDBRequest': The request has not finished."); return this[S].result; }
    get error() { if (this[S].readyState !== 'done') throw err('InvalidStateError', "Failed to read the 'error' property from 'IDBRequest': The request has not finished."); return this[S].error; }
    get source() { return this[S].source; }
    get transaction() { return this[S].transaction; }
    get readyState() { return this[S].readyState; }
  }
  tag(IDBRequest, 'IDBRequest');
  N.installHandlers(IDBRequest.prototype, ['success', 'error']);
  class IDBOpenDBRequest extends IDBRequest {}
  tag(IDBOpenDBRequest, 'IDBOpenDBRequest');
  N.installHandlers(IDBOpenDBRequest.prototype, ['blocked', 'upgradeneeded']);
  const newRequest = (C, source, tx) => make(C, { result: undefined, error: null, source, transaction: tx, readyState: 'pending' });
  function deactivateAfterCheckpoint(tx) {
    N.deferIdbCleanup(() => {
      tx[S].active = false;
      checkCommit(tx);
    });
  }
  const listenerThrew = () => !!(N.listenersThrew && N.listenersThrew());
  function dispatchRequest(req, event) {
    const tx = req[S].transaction;
    return tx ? N.dispatchIdbEvent(req, event, tx, tx[S].db) : N.dispatchIdbEvent(req, event);
  }
  function succeed(req, result) {
    const st = req[S];
    st.readyState = 'done'; st.result = result; st.error = null;
    const tx = st.transaction;
    if (tx) tx[S].active = true;
    listenerThrew();
    let threw = false;
    try { dispatchRequest(req, new Event('success')); } catch (e) { threw = true; }
    if (tx && (listenerThrew() || threw) && !tx[S].commitRequested) { tx[S].active = false; abortTx(tx, err('AbortError', 'An exception was thrown in an event handler.')); return; }
    if (tx) deactivateAfterCheckpoint(tx);
  }
  function fail(req, e) {
    const st = req[S];
    st.readyState = 'done'; st.result = undefined; st.error = e;
    const tx = st.transaction;
    if (tx && !tx[S].finished) tx[S].active = true;
    const ev = new Event('error', { bubbles: true, cancelable: true });
    listenerThrew();
    let notPrevented = true, threw = false;
    try { notPrevented = dispatchRequest(req, ev); } catch (x) { threw = true; }
    if (tx && !tx[S].finished) {
      if (listenerThrew() || threw) { tx[S].active = false; abortTx(tx, err('AbortError', 'An exception was thrown in an event handler.')); return; }
      if (notPrevented) { tx[S].active = false; abortTx(tx, e); } else deactivateAfterCheckpoint(tx);
    }
  }

  // ------------------------------------------------------- transactions
  class IDBTransaction extends EventTarget {
    constructor() { super(); ILLEGAL(); }
    get objectStoreNames() { return g.__rhDOMStringList(this[S].scope.slice().sort()); }
    get mode() { return this[S].mode; }
    get durability() { return this[S].durability; }
    get db() { return this[S].db; }
    get error() { return this[S].error; }
    objectStore(name) {
      const st = this[S];
      name = String(name);
      if (st.finished) throw err('InvalidStateError', "Failed to execute 'objectStore' on 'IDBTransaction': The transaction has finished.");
      if (!st.scope.includes(name)) throw err('NotFoundError', "Failed to execute 'objectStore' on 'IDBTransaction': The specified object store was not found.");
      if (!st.storeObjs.has(name)) {
        const stores = st.upgrade ? st.stores : st.db[S].metadata;
        const state = { name, tx: this, db: st.db, record: stores.get(name), deleted: false, indexes: new Map() };
        const store = make(IDBObjectStore, state);
        st.storeObjs.set(name, store);
        st.upgrade?.stores.add(store);
      }
      return st.storeObjs.get(name);
    }
    commit() {
      const st = brand(this, 'IDBTransaction');
      if (st.finished || st.committing || st.commitRequested || !st.active) throw err('InvalidStateError', "Failed to execute 'commit' on 'IDBTransaction': The transaction is not active.");
      st.commitRequested = true;
      st.active = false;
      checkCommit(this);
    }
    abort() { const st = brand(this, 'IDBTransaction'); if (st.finished || st.committing || st.commitRequested) throw err('InvalidStateError', "Failed to execute 'abort' on 'IDBTransaction': The transaction has already been committed or aborted."); abortTx(this, null); }
  }
  tag(IDBTransaction, 'IDBTransaction');
  N.installHandlers(IDBTransaction.prototype, ['abort', 'complete', 'error']);
  function newTx(db, scope, mode, durability) {
    const tx = make(IDBTransaction, { db, scope, mode, durability: durability || 'default', active: true,
      started: false, finished: false, committing: false, runningRequest: false, queue: [],
      storeObjs: new Map(), stores: new Map(), dirtyStores: new Set(), error: null, commitRequested: false, task });
    db[S].txs.add(tx);
    const st = tx[S];
    st.ticket = N.idb('queueTx', stringify(db[S].name), db[S].connection,
      scope.map(name => stringify(name)), mode === 'readwrite');
    if (st.ticket === null) {
      db[S].txs.delete(tx);
      throw err('InvalidStateError', 'The database connection is closed.');
    }
    deactivateAfterCheckpoint(tx);
    startTransaction(tx);
    return tx;
  }
  function startTransaction(tx) {
    const st = tx[S];
    if (st.finished) return;
    const db = st.db[S];
    const started = N.idb('startTx', stringify(db.name), st.ticket);
    if (started === undefined) {
      abortTx(tx, err('AbortError', 'The IndexedDB transaction was cancelled.'));
      return;
    }
    if (started === null) {
      task(() => startTransaction(tx), 4);
      return;
    }
    st.started = true;
    runNextRequest(tx);
    checkCommit(tx);
  }
  function schedule(tx, req, op) {
    tx[S].queue.push({ req, op });
    runNextRequest(tx);
  }
  function runNextRequest(tx) {
    const st = tx[S];
    if (!st.started || st.finished || st.runningRequest || !st.queue.length) return;
    st.runningRequest = true;
    (st.task || task)(() => {
      st.runningRequest = false;
      if (st.finished) return;
      const { req, op } = st.queue.shift();
      if (!req) {
        // Internal step ordered among the requests (index population, index removal).
        try { op(); } catch (e) { abortTx(tx, e instanceof g.DOMException ? e : err('UnknownError', String(e && e.message || e))); return; }
        runNextRequest(tx);
        checkCommit(tx);
        return;
      }
      let result;
      try { result = op(); }
      catch (e) {
        fail(req, e instanceof g.DOMException ? e : err('DataError', String(e && e.message || e)));
        runNextRequest(tx);
        return;
      }
      succeed(req, result);
      runNextRequest(tx);
    });
  }
  function checkCommit(tx) {
    const st = tx[S];
    if (!st.started || st.finished || st.committing || st.active || st.queue.length) return;
    st.committing = true;
    (st.task || task)(() => {
      if (st.finished) return;
      const name = st.db[S].name;
      try {
        if (st.mode === 'versionchange') {
          const metadata = new Map(Array.from(st.stores, ([key, store]) => [key, storeSchema(store)]));
          if (!N.idb('upgrade', stringify(name), st.openTicket, st.db[S].version, encodeStores(st.stores))) {
            throw err('UnknownError', 'The IndexedDB upgrade could not be committed.');
          }
          st.db[S].metadata = metadata;
        } else if (st.mode === 'readwrite') {
          if (!N.idb('commitTx', stringify(name), st.ticket, encodeStores(st.stores, st.dirtyStores))) {
            throw err('UnknownError', 'The IndexedDB transaction could not be committed.');
          }
        }
      } catch (error) {
        st.committing = false;
        abortTx(tx, error instanceof g.DOMException ? error : err('UnknownError', String(error)));
        return;
      }
      st.finished = true;
      if (st.upgrade) st.db[S].upgradeTx = null;
      N.dispatchIdbEvent(tx, new Event('complete'), st.db);
      const r = st.onFinish; if (r) r(true);
      releaseTransaction(tx);
    });
  }
  function abortTx(tx, e) {
    const st = tx[S];
    if (st.finished) return;
    st.finished = true;
    st.active = false;
    st.error = e;
    if (st.upgrade) restoreUpgradeMetadata(st);
    (st.task || task)(() => {
      for (const { req } of st.queue.splice(0)) {
        if (!req) continue;
        req[S].readyState = 'done';
        req[S].result = undefined;
        req[S].error = err('AbortError', 'The transaction was aborted.');
        dispatchRequest(req, new Event('error', { bubbles: true, cancelable: true }));
      }
      if (st.upgrade) st.db[S].upgradeTx = null;
      N.dispatchIdbEvent(tx, new Event('abort', { bubbles: true }), st.db);
      const r = st.onFinish; if (r) r(false);
      releaseTransaction(tx);
    });
  }

  function restoreUpgradeMetadata(st) {
    const { oldVersion, originals, stores, indexes } = st.upgrade;
    st.db[S].version = oldVersion;
    st.scope = Array.from(st.db[S].metadata.keys());
    for (const handle of [...stores, ...indexes]) {
      const state = handle[S];
      const before = originals.get(state.record);
      state.deleted = !before;
      if (before) {
        state.name = before.name;
        state.record = before;
      }
    }
  }
  function releaseTransaction(tx) {
    const st = tx[S], db = st.db[S];
    db.txs.delete(tx);
    if (st.ticket !== undefined) {
      st.stores.clear();
      st.dirtyStores.clear();
      N.idb('finishTx', stringify(db.name), st.ticket);
    }
    closeConnectionIfIdle(st.db);
  }

  // ------------------------------------------------------------- database
  class IDBDatabase extends EventTarget {
    constructor() { super(); ILLEGAL(); }
    get name() { return this[S].name; }
    get version() { return this[S].version; }
    get objectStoreNames() {
      const st = this[S];
      const upgrade = st.upgradeTx?.[S];
      const stores = upgrade && !upgrade.finished ? upgrade.stores : st.metadata;
      return g.__rhDOMStringList(Array.from(stores.keys()).sort());
    }
    transaction(names, mode = 'readonly', options = {}) {
      const st = brand(this, 'IDBDatabase');
      if (arguments.length < 1) throw new TypeError("Failed to execute 'transaction' on 'IDBDatabase': 1 argument required, but only 0 present.");
      if (st.upgradeTx && !st.upgradeTx[S].finished) throw err('InvalidStateError', "Failed to execute 'transaction' on 'IDBDatabase': A version change transaction is running.");
      if (st.closed) throw err('InvalidStateError', "Failed to execute 'transaction' on 'IDBDatabase': The database connection is closing.");
      const list = names !== null && typeof names === 'object' && typeof names[Symbol.iterator] === 'function' ? Array.from(names, (x) => String(x)) : [String(names)];
      if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function') throw new TypeError("Failed to execute 'transaction' on 'IDBDatabase': The optional options argument must be an object.");
      const durability = options === undefined || options === null || options.durability === undefined ? 'default' : String(options.durability);
      if (!list.length) throw err('InvalidAccessError', "Failed to execute 'transaction' on 'IDBDatabase': The storeNames parameter was empty.");
      for (const n of list) if (!st.metadata.has(n)) throw err('NotFoundError', "Failed to execute 'transaction' on 'IDBDatabase': One of the specified object stores was not found.");
      mode = String(mode);
      if (mode !== 'readonly' && mode !== 'readwrite') throw new TypeError(`Failed to execute 'transaction' on 'IDBDatabase': The provided value '${mode}' is not a valid enum value of type IDBTransactionMode.`);
      if (!['default', 'strict', 'relaxed'].includes(durability)) throw new TypeError(`Failed to execute 'transaction' on 'IDBDatabase': The provided value '${durability}' is not a valid enum value of type IDBTransactionDurability.`);
      return newTx(this, Array.from(new Set(list)), mode, durability);
    }
    createObjectStore(name, options = {}) {
      brand(this, 'IDBDatabase');
      if (arguments.length < 1) throw new TypeError("Failed to execute 'createObjectStore' on 'IDBDatabase': 1 argument required, but only 0 present.");
      name = String(name);
      if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function') throw new TypeError("Failed to execute 'createObjectStore' on 'IDBDatabase': The optional options argument must be an object.");
      options = options || {};
      const rawPath = options.keyPath;
      const autoIncrement = !!options.autoIncrement;
      const keyPath = rawPath === undefined || rawPath === null ? null : toKeyPath(rawPath);
      const tx = versionTx(this, 'createObjectStore');
      const stores = tx[S].stores;
      if (keyPath !== null && !validPath(keyPath)) throw err('SyntaxError', "Failed to execute 'createObjectStore' on 'IDBDatabase': The keyPath option is not a valid key path.");
      if (stores.has(name)) throw err('ConstraintError', "Failed to execute 'createObjectStore' on 'IDBDatabase': An object store with the specified name already exists.");
      if (autoIncrement && (keyPath === '' || Array.isArray(keyPath))) throw err('InvalidAccessError', "Failed to execute 'createObjectStore' on 'IDBDatabase': The autoIncrement option was set but the keyPath option was empty or an array.");
      stores.set(name, { name, keyPath, autoIncrement: !!options.autoIncrement, gen: 1, records: [], indexes: new Map() });
      tx[S].scope.push(name);
      return tx.objectStore(name);
    }
    deleteObjectStore(name) {
      const tx = versionTx(this, 'deleteObjectStore');
      name = String(name);
      if (!tx[S].stores.delete(name)) throw err('NotFoundError', "Failed to execute 'deleteObjectStore' on 'IDBDatabase': The specified object store was not found.");
      tx[S].scope = tx[S].scope.filter((n) => n !== name);
      const handle = tx[S].storeObjs.get(name);
      if (handle) handle[S].deleted = true;
      tx[S].storeObjs.delete(name);
    }
    close() { this[S].closed = true; closeConnectionIfIdle(this); }
  }
  tag(IDBDatabase, 'IDBDatabase');
  N.installHandlers(IDBDatabase.prototype, ['abort', 'close', 'error', 'versionchange']);
  // Checks shared by the schema-changing methods. Through a store or index handle the
  // handle's own transaction decides (it stays an upgrade transaction after it finished).
  function versionTx(db, what, store) {
    if (store) {
      const tx = store[S].tx, st = tx[S];
      if (st.mode !== 'versionchange') throw err('InvalidStateError', `Failed to execute '${what}': The database is not running a version change transaction.`);
      if (store[S].deleted) throw err('InvalidStateError', `Failed to execute '${what}': The object store has been deleted.`);
      if (!st.active) throw err('TransactionInactiveError', `Failed to execute '${what}': The transaction is not active.`);
      return tx;
    }
    const tx = db[S].upgradeTx;
    if (!tx) throw err('InvalidStateError', `Failed to execute '${what}' on 'IDBDatabase': The database is not running a version change transaction.`);
    if (!tx[S].active) throw err('TransactionInactiveError', `Failed to execute '${what}' on 'IDBDatabase': The transaction is not active.`);
    return tx;
  }
  function closeConnectionIfIdle(db) {
    const st = db[S];
    if (!st.closed || st.txs.size || !connections.delete(st.connection)) return;
    N.idb('close', stringify(st.name), st.connection);
    if (st.forcedClose) task(() => N.dispatchIdbEvent(db, new Event('close')));
  }

  // ------------------------------------------------------------ factory
  // Opaque origins (sandboxed documents, data: workers) may not use IndexedDB.
  function checkOrigin(what) {
    if (g.origin === 'null' && (!g.location || g.location.protocol !== 'file:')) throw err('SecurityError', `Failed to execute '${what}' on 'IDBFactory': access to the Indexed Database API is denied in this context.`);
  }
  class IDBFactory {
    constructor() { ILLEGAL(); }
    open(name, version) {
      brand(this, 'IDBFactory');
      if (arguments.length < 1) throw new TypeError("Failed to execute 'open' on 'IDBFactory': 1 argument required, but only 0 present.");
      name = String(name);
      checkOrigin('open');
      if (version !== undefined) {
        version = Number(version);
        if (!(version >= 1) || !Number.isFinite(version) || version > Number.MAX_SAFE_INTEGER) throw new TypeError("Failed to execute 'open' on 'IDBFactory': The optional version provided (" + version + ") is not a valid integer version.");
        version = Math.floor(version);
      }
      const req = newRequest(IDBOpenDBRequest, null, null);
      enqueueConnectionRequest(req, name, version, false);
      return req;
    }
    deleteDatabase(name) {
      brand(this, 'IDBFactory');
      if (arguments.length < 1) throw new TypeError("Failed to execute 'deleteDatabase' on 'IDBFactory': 1 argument required, but only 0 present.");
      name = String(name);
      checkOrigin('deleteDatabase');
      const req = newRequest(IDBOpenDBRequest, null, null);
      enqueueConnectionRequest(req, name, null, true);
      return req;
    }
    databases() {
      try { brand(this, 'IDBFactory'); checkOrigin('databases'); } catch (e) { return Promise.reject(e); }
      return Promise.resolve(N.idb('catalog', '').map(([name, version]) => ({ name: parse(name), version })));
    }
    cmp(a, b) {
      brand(this, 'IDBFactory');
      if (arguments.length < 2) throw new TypeError('IDBFactory.cmp requires two keys.');
      return cmp(toKey(a), toKey(b));
    }
  }
  tag(IDBFactory, 'IDBFactory');
  function enqueueConnectionRequest(req, name, version, deleting) {
    const ticket = N.idb('queueOpen', stringify(name), version, deleting);
    task(() => pollConnectionRequest(req, name, version, ticket));
  }
  function pollConnectionRequest(req, name, version, ticket) {
    const key = stringify(name);
    const reply = N.idb('pollOpen', key, ticket);
    if (reply === null) {
      task(() => pollConnectionRequest(req, name, version, ticket), 4);
      return;
    }
    switch (reply[0]) {
      case 'blocked': {
        const [, oldVersion, newVersion] = reply;
        req.dispatchEvent(new g.IDBVersionChangeEvent('blocked', { oldVersion, newVersion }));
        task(() => pollConnectionRequest(req, name, version, ticket), 4);
        return;
      }
      case 'version':
        fail(req, err('VersionError', 'The requested version (' + version + ') is less than the existing version (' + reply[1] + ').'));
        return;
      case 'storageError':
        fail(req, err('UnknownError', reply[1]));
        return;
      case 'cancelled':
        fail(req, err('AbortError', 'The IndexedDB request was cancelled.'));
        return;
      case 'deleted':
        req[S].readyState = 'done';
        req[S].result = undefined;
        req.dispatchEvent(new g.IDBVersionChangeEvent('success', { oldVersion: reply[1], newVersion: null }));
        return;
    }
    const [status, connection, oldVersion, records, requestedVersion] = reply;
    const newVersion = status === 'upgrade' ? requestedVersion : oldVersion;
    const db = make(IDBDatabase, { name, connection, version: newVersion, closed: false, txs: new Set(), upgradeTx: null });
    connections.set(connection, db);
    let upgradeStores;
    try {
      if (status === 'upgrade') {
        upgradeStores = new Map();
        const metadata = new Map();
        for (let i = 0; i < records.length; i++) {
          const name = parse(records[i][0]), store = cloneCodec.deserialize(records[i][1]);
          mapSet(upgradeStores, name, store);
          mapSet(metadata, name, storeSchema(store));
        }
        db[S].metadata = metadata;
      } else {
        const metadata = new Map();
        for (let i = 0; i < records.length; i++) mapSet(metadata, parse(records[i][0]), storeSchema(cloneCodec.deserialize(records[i][1])));
        db[S].metadata = metadata;
      }
    } catch (error) {
      db.close();
      if (status === 'upgrade') N.idb('finishOpen', key, ticket);
      fail(req, err('UnknownError', 'The IndexedDB snapshot could not be decoded.'));
      return;
    }
    if (status === 'opened') {
      succeed(req, db);
      return;
    }
    const scope = Array.from(db[S].metadata.keys());
    const originals = new WeakMap();
    for (const [name, working] of upgradeStores) {
      const original = db[S].metadata.get(name);
      originals.set(working, original);
      for (const [key, index] of working.indexes) originals.set(index, original.indexes.get(key));
    }
    // This connection has exclusive access until the upgrade transaction
    // completes. The original schema stays intact on abort.
    const tx = make(IDBTransaction, { db, scope, mode: 'versionchange', durability: 'default', active: true,
      started: true, finished: false, committing: false, runningRequest: false, queue: [], storeObjs: new Map(),
      error: null, stores: upgradeStores, openTicket: ticket, commitRequested: false, task,
      upgrade: { oldVersion, originals, stores: new Set(), indexes: new Set() } });
    db[S].upgradeTx = tx;
    db[S].txs.add(tx);
    req[S].transaction = tx;
    req[S].readyState = 'done';
    req[S].result = db;
    tx[S].onFinish = (ok) => {
      req[S].transaction = null;
      db[S].upgradeTx = null;
      if (ok && !db[S].closed) succeed(req, db);
      else {
        db.close();
        fail(req, err('AbortError', 'The database connection closed or its upgrade transaction was aborted.'));
      }
      N.idb('finishOpen', key, ticket);
    };
    listenerThrew();
    let threw = false;
    try { dispatchRequest(req, new g.IDBVersionChangeEvent('upgradeneeded', { oldVersion, newVersion })); } catch (e) { threw = true; }
    if ((listenerThrew() || threw) && !tx[S].commitRequested) {
      abortTx(tx, err('AbortError', 'An exception was thrown in an event handler.'));
      return;
    }
    deactivateAfterCheckpoint(tx);
  }

  // ------------------------------------------------------- object stores
  function storeMetadata(store) {
    const st = store[S];
    if (st.deleted) throw err('InvalidStateError', 'The object store has been deleted.');
    if (st.tx[S].finished) throw err('TransactionInactiveError', 'The transaction has finished.');
    return st.record;
  }
  // Data of a store for a request that is already queued: it keeps working on a
  // store deleted by a later call of the same upgrade transaction.
  function storeData(store) {
    const { name, tx, db, record } = store[S];
    const st = tx[S];
    if (st.finished) throw err('TransactionInactiveError', 'The transaction has finished.');
    if (st.upgrade) return record;
    if (st.stores.has(name)) return st.stores.get(name);
    let error;
    try {
      const serialized = N.idb('readStore', stringify(db[S].name), st.ticket, stringify(name));
      if (serialized !== undefined) {
        const data = cloneCodec.deserialize(serialized);
        st.stores.set(name, data);
        return data;
      }
      error = err('AbortError', 'The IndexedDB transaction was cancelled.');
    } catch {
      error = err('UnknownError', 'The IndexedDB object store could not be loaded.');
    }
    // A missing snapshot invalidates the transaction even if its request error is canceled.
    abortTx(tx, error);
    throw error;
  }
  function markStoreDirty(store) {
    const { name, tx } = store[S];
    if (tx[S].mode === 'readwrite') tx[S].dirtyStores.add(name);
  }

  function storeIndex(store, name, record) {
    const st = store[S];
    if (!st.indexes.has(name)) {
      const index = make(IDBIndex, { name, store, record, deleted: false });
      st.indexes.set(name, index);
      st.tx[S].upgrade?.indexes.add(index);
    }
    return st.indexes.get(name);
  }
  function checkActive(tx, what) { if (!tx[S].active || tx[S].finished || tx[S].commitRequested) throw err('TransactionInactiveError', `Failed to execute '${what}': The transaction is not active.`); }
  function checkWritable(tx, what) { if (tx[S].mode === 'readonly') throw err('ReadOnlyError', `Failed to execute '${what}': The transaction is read-only.`); }
  // getAll()/getAllKeys() take (query, count) or an IDBGetAllOptions
  // dictionary { query, count, direction }.
  function getAllArgs(query, count) {
    if (query !== null && typeof query === 'object' && !isKind(query, 'IDBKeyRange') && !Array.isArray(query) && !(query instanceof Date) && !N.isArrayBuffer(query) && !ArrayBuffer.isView(query)) {
      const direction = query.direction === undefined ? 'next' : String(query.direction);
      if (!['next', 'nextunique', 'prev', 'prevunique'].includes(direction)) throw new TypeError(`Failed to read the 'direction' property from 'IDBGetAllOptions': The provided value '${direction}' is not a valid enum value of type IDBCursorDirection.`);
      return { query: query.query, count: query.count === undefined ? undefined : enforceRange(query.count, 'count'), direction };
    }
    return { query, count: count === undefined ? undefined : enforceRange(count, 'count'), direction: 'next' };
  }
  // Records in `direction` order; the unique directions keep the first
  // record (lowest primary key) of each key.
  function ordered(list, direction) {
    let l = list;
    if (direction === 'nextunique' || direction === 'prevunique') {
      const out = [];
      for (let i = 0; i < l.length; i++) if (!out.length || cmp(out[out.length - 1].key, l[i].key) !== 0) append(out, l[i]);
      l = out;
    }
    if (direction !== 'prev' && direction !== 'prevunique') return l;
    const reversed = [];
    for (let i = l.length - 1; i >= 0; i--) append(reversed, l[i]);
    return reversed;
  }
  function recordsIn(list, r, field = 'key') {
    if (!r) return copyRange(list, 0, list.length);
    const st = r[S];
    let i = st.lower === undefined ? 0 : lowerBoundIdx(list, st.lower, field);
    const out = [];
    for (; i < list.length; i++) {
      const k = list[i][field];
      if (st.lower !== undefined && st.lowerOpen && cmp(k, st.lower) === 0) continue;
      if (st.upper !== undefined) { const c = cmp(k, st.upper); if (c > 0 || (c === 0 && st.upperOpen)) break; }
      append(out, list[i]);
    }
    return out;
  }
  // The generator's current number after `key` was used; past 2^53 it can no longer
  // produce keys (2^53 + 1 is not representable, so it is marked with Infinity).
  const nextGenerated = (key) => (key >= 9007199254740992 ? Infinity : key + 1);
  const within = (st, k) => {
    if (st.lower !== undefined) { const c = cmp(k, st.lower); if (c < 0 || (c === 0 && st.lowerOpen)) return false; }
    if (st.upper !== undefined) { const c = cmp(k, st.upper); if (c > 0 || (c === 0 && st.upperOpen)) return false; }
    return true;
  };
  // The records are sorted by key, so the deleted ones are one slice of them.
  // An index is sorted by its own key: it takes one pass.
  function deleteRange(store, r) {
    const s = storeData(store), st = r[S], list = s.records;
    let start = st.lower === undefined ? 0 : lowerBoundIdx(list, st.lower);
    if (st.lowerOpen && start < list.length && st.lower !== undefined && cmp(list[start].key, st.lower) === 0) start++;
    let end = st.upper === undefined ? list.length : lowerBoundIdx(list, st.upper);
    if (!st.upperOpen && end < list.length && st.upper !== undefined && cmp(list[end].key, st.upper) === 0) end++;
    if (end <= start) return;
    const only = end - start === 1 ? list[start] : undefined;
    N.idbSplice(list, start, end - start);
    for (const idx of activeIndexes(s)) {
      if (only) indexRemovePrimary(idx, only.key);
      else removeWhere(idx.records, (e) => within(st, e.primaryKey));
    }
    markStoreDirty(store);
  }
  // `value` is already a clone. `key` is undefined when the key generator has to supply it.
  function putRecord(store, value, key, noOverwrite) {
    const s = storeData(store);
    let generator = s.gen;
    if (key === undefined) {
      if (generator > 9007199254740992) throw err('ConstraintError', 'The key generator has reached its maximum value.');
      key = generator;
      generator = nextGenerated(key);
      if (s.keyPath !== null) injectKey(value, s.keyPath, key);
    }
    if (s.autoIncrement && typeof key === 'number' && key >= generator) generator = nextGenerated(Math.min(Math.floor(key), 9007199254740992));
    const i = lowerBoundIdx(s.records, key);
    const exists = i < s.records.length && cmp(s.records[i].key, key) === 0;
    if (exists && noOverwrite) throw err('ConstraintError', 'Key already exists in the object store.');
    // Unique index constraints.
    const indexes = activeIndexes(s).map((idx) => [idx, indexEntries(idx, value, key)]);
    for (const [idx, entries] of indexes) {
      if (!idx.unique) continue;
      for (const e of entries) {
        const j = lowerBoundIdx(idx.records, e.key);
        if (j < idx.records.length && cmp(idx.records[j].key, e.key) === 0 && cmp(idx.records[j].primaryKey, key) !== 0) throw err('ConstraintError', `Unable to add key to index '${idx.name}': at least one key does not satisfy the uniqueness requirements.`);
      }
    }
    if (exists) { s.records[i] = { key, value }; for (const idx of activeIndexes(s)) indexRemovePrimary(idx, key); }
    else insertAt(s.records, i, { key, value });
    for (const [idx, entries] of indexes) indexInsert(idx, entries);
    s.gen = generator;
    markStoreDirty(store);
    return key;
  }
  class IDBObjectStore {
    constructor() { ILLEGAL(); }
    get name() { return this[S].name; }
    set name(v) {
      storeMetadata(this);
      const tx = versionTx(this[S].db, 'name', this);
      const stores = tx[S].stores;
      v = String(v);
      if (v === this[S].name) return;
      if (stores.has(v)) throw err('ConstraintError', 'An object store with the specified name already exists.');
      const s = stores.get(this[S].name);
      stores.delete(this[S].name); s.name = v; stores.set(v, s);
      tx[S].scope = tx[S].scope.map((n) => (n === this[S].name ? v : n));
      tx[S].storeObjs.delete(this[S].name);
      tx[S].storeObjs.set(v, this);
      this[S].name = v;
    }
    get keyPath() { const st = this[S]; if (st.kp === undefined) st.kp = copyKeyPath(st.record.keyPath); return st.kp; }
    get indexNames() { return g.__rhDOMStringList(this[S].deleted ? [] : Array.from(this[S].record.indexes.keys()).sort()); }
    get transaction() { return this[S].tx; }
    get autoIncrement() { return this[S].record.autoIncrement; }
    put(value, key) { return this._write('put', arguments, false); }
    add(value, key) { return this._write('add', arguments, true); }
    _write(what, args, noOverwrite) {
      brand(this, 'IDBObjectStore');
      if (args.length < 1) throw new TypeError(`Failed to execute '${what}' on 'IDBObjectStore': 1 argument required, but only 0 present.`);
      const value = args[0];
      let key = args[1];
      const s = storeMetadata(this);
      const tx = this[S].tx; checkActive(tx, what); checkWritable(tx, what);
      if (s.keyPath !== null && key !== undefined) throw err('DataError', `Failed to execute '${what}' on 'IDBObjectStore': The object store uses in-line keys and the key parameter was provided.`);
      if (s.keyPath === null && key === undefined && !s.autoIncrement) throw err('DataError', `Failed to execute '${what}' on 'IDBObjectStore': The object store uses out-of-line keys and has no key generator and the key parameter was not provided.`);
      if (key !== undefined) key = toKey(key);
      const copy = cloneInactive(tx, value);
      if (s.keyPath !== null) {
        const k = evalPath(copy, s.keyPath);
        if (k !== undefined) key = toKey(k);
        else if (!s.autoIncrement) throw err('DataError', `Failed to execute '${what}' on 'IDBObjectStore': Evaluating the object store's key path did not yield a value.`);
        else if (!canInject(copy, s.keyPath)) throw err('DataError', `Failed to execute '${what}' on 'IDBObjectStore': A value could not be injected for the object store's key path.`);
      }
      const req = newRequest(IDBRequest, this, tx);
      schedule(tx, req, () => putRecord(this, copy, key, noOverwrite));
      return req;
    }
    delete(query) {
      brand(this, 'IDBObjectStore');
      if (arguments.length < 1) throw new TypeError("Failed to execute 'delete' on 'IDBObjectStore': 1 argument required, but only 0 present.");
      return this._delete(query);
    }
    // The queued work runs through the realm that created the handle, so
    // these are reached through `this` (methods can come from another realm).
    _delete(query) {
      storeMetadata(this);
      const tx = this[S].tx; checkActive(tx, 'delete'); checkWritable(tx, 'delete');
      const r = toRange(query);
      if (!r) throw err('DataError', 'No key or key range specified.');
      const req = newRequest(IDBRequest, this, tx);
      schedule(tx, req, () => deleteRange(this, r));
      return req;
    }
    clear() { brand(this, 'IDBObjectStore'); return this._clear(); }
    _clear() {
      storeMetadata(this);
      const tx = this[S].tx; checkActive(tx, 'clear'); checkWritable(tx, 'clear');
      const req = newRequest(IDBRequest, this, tx);
      schedule(tx, req, () => {
        const s = storeData(this);
        if (!s.records.length) return;
        s.records = [];
        for (const idx of activeIndexes(s)) idx.records = [];
        markStoreDirty(this);
      });
      return req;
    }
    get(query) { if (arguments.length < 1) throw new TypeError("1 argument required, but only 0 present."); return this._read('get', query, (s, r) => { const rec = recordsIn(s.records, r)[0]; return rec ? deepCopy(rec.value) : undefined; }, true); }
    getKey(query) { if (arguments.length < 1) throw new TypeError("1 argument required, but only 0 present."); return this._read('getKey', query, (s, r) => { const rec = recordsIn(s.records, r)[0]; return rec ? rec.key : undefined; }, true); }
    getAll(query, count) { const a = getAllArgs(query, count); return this._read('getAll', a.query, (s, r) => mapList(limit(ordered(recordsIn(s.records, r), a.direction), a.count), (x) => deepCopy(x.value))); }
    getAllKeys(query, count) { const a = getAllArgs(query, count); return this._read('getAllKeys', a.query, (s, r) => mapList(limit(ordered(recordsIn(s.records, r), a.direction), a.count), (x) => x.key)); }
    getAllRecords(options = {}) { const a = getAllArgs(options || {}); return this._read('getAllRecords', a.query, (s, r) => mapList(limit(ordered(recordsIn(s.records, r), a.direction), a.count), (x) => make(IDBRecord, { key: x.key, primaryKey: x.key, value: deepCopy(x.value) }))); }
    count(query) { return this._read('count', query, (s, r) => recordsIn(s.records, r).length); }
    _read(what, query, fn, needKey) {
      storeMetadata(this);
      const tx = this[S].tx; checkActive(tx, what);
      const r = toRange(query);
      if (needKey && !r) throw err('DataError', `Failed to execute '${what}' on 'IDBObjectStore': No key or key range specified.`);
      const req = newRequest(IDBRequest, this, tx);
      schedule(tx, req, () => fn(storeData(this), r));
      return req;
    }
    openCursor(query, direction = 'next') { brand(this, 'IDBObjectStore'); return this._openCursor(query, direction, false); }
    openKeyCursor(query, direction = 'next') { brand(this, 'IDBObjectStore'); return this._openCursor(query, direction, true); }
    _openCursor(query, direction, keyOnly) { return openCursor(this, query, direction, keyOnly); }
    index(name) {
      name = String(name);
      if (this[S].tx[S].finished) throw err('InvalidStateError', 'The transaction has finished.');
      const record = storeMetadata(this).indexes.get(name);
      if (!record) throw err('NotFoundError', "Failed to execute 'index' on 'IDBObjectStore': The specified index was not found.");
      return storeIndex(this, name, record);
    }
    createIndex(name, keyPath, options = {}) {
      brand(this, 'IDBObjectStore');
      if (arguments.length < 2) throw new TypeError(`Failed to execute 'createIndex' on 'IDBObjectStore': 2 arguments required, but only ${arguments.length} present.`);
      name = String(name);
      keyPath = toKeyPath(keyPath);
      if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function') throw new TypeError("Failed to execute 'createIndex' on 'IDBObjectStore': The optional options argument must be an object.");
      options = options || {};
      const unique = !!options.unique, multiEntry = !!options.multiEntry;
      versionTx(this[S].db, 'createIndex', this);
      const s = storeData(this);
      if (s.indexes.has(name)) throw err('ConstraintError', "Failed to execute 'createIndex' on 'IDBObjectStore': An index with the specified name already exists.");
      if (!validPath(keyPath)) throw err('SyntaxError', "Failed to execute 'createIndex' on 'IDBObjectStore': The keyPath argument contains an invalid key path.");
      if (Array.isArray(keyPath) && multiEntry) throw err('InvalidAccessError', "Failed to execute 'createIndex' on 'IDBObjectStore': The keyPath argument was an array and the multiEntry option is true.");
      const idx = { name, keyPath, unique, multiEntry, records: [] };
      idx.pending = true;
      s.indexes.set(name, idx);
      const handle = storeIndex(this, name, idx);
      // The index is populated once the requests queued before it have run.
      schedule(this[S].tx, null, () => {
        for (let n = 0; n < s.records.length; n++) {
        const rec = s.records[n];
          const entries = indexEntries(idx, rec.value, rec.key);
          if (idx.unique) for (const e of entries) {
            const j = lowerBoundIdx(idx.records, e.key);
            if (j < idx.records.length && cmp(idx.records[j].key, e.key) === 0) throw err('ConstraintError', `Unable to add key to index '${name}': at least one key does not satisfy the uniqueness requirements.`);
          }
          indexInsert(idx, entries);
        }
        delete idx.pending;
      });
      return handle;
    }
    deleteIndex(name) {
      brand(this, 'IDBObjectStore');
      if (arguments.length < 1) throw new TypeError("Failed to execute 'deleteIndex' on 'IDBObjectStore': 1 argument required, but only 0 present.");
      name = String(name);
      versionTx(this[S].db, 'deleteIndex', this);
      const s = storeData(this);
      const dead = s.indexes.get(name);
      if (!dead) throw err('NotFoundError', "Failed to execute 'deleteIndex' on 'IDBObjectStore': The specified index was not found.");
      s.indexes.delete(name);
      if (!dyingIndexes.has(s)) dyingIndexes.set(s, new Set());
      dyingIndexes.get(s).add(dead);
      schedule(this[S].tx, null, () => dyingIndexes.get(s).delete(dead));
      const index = this[S].indexes.get(name);
      if (index) index[S].deleted = true;
      this[S].indexes.delete(name);
    }
  }
  tag(IDBObjectStore, 'IDBObjectStore');
  // Stored records never pass through a page's array methods.
  const mapList = (list, convert) => {
    const out = [];
    for (let i = 0; i < list.length; i++) append(out, convert(list[i]));
    return out;
  };
  const limit = (l, count) => (count === undefined || count === 0 ? l : copyRange(l, 0, count >>> 0));

  class IDBIndex {
    constructor() { ILLEGAL(); }
    get name() { return this[S].name; }
    set name(v) {
      const state = this[S];
      const idx = indexRecord(this);
      versionTx(state.store[S].db, 'name', state.store);
      const s = storeData(state.store);
      v = String(v);
      if (v === state.name) return;
      if (s.indexes.has(v)) throw err('ConstraintError', 'An index with the specified name already exists.');
      s.indexes.delete(state.name);
      const handles = state.store[S].indexes;
      handles.delete(state.name);
      idx.name = v;
      s.indexes.set(v, idx);
      handles.set(v, this);
      state.name = v;
    }
    get objectStore() { return this[S].store; }
    get keyPath() { const st = this[S]; if (st.kp === undefined) st.kp = copyKeyPath(st.record.keyPath); return st.kp; }
    get multiEntry() { return this[S].record.multiEntry; }
    get unique() { return this[S].record.unique; }
    get(query) { if (arguments.length < 1) throw new TypeError("1 argument required, but only 0 present."); return this._read('get', query, (s, idx, r) => { const e = recordsIn(idx.records, r)[0]; if (!e) return undefined; const rec = s.records[lowerBoundIdx(s.records, e.primaryKey)]; return deepCopy(rec.value); }, true); }
    getKey(query) { if (arguments.length < 1) throw new TypeError("1 argument required, but only 0 present."); return this._read('getKey', query, (s, idx, r) => { const e = recordsIn(idx.records, r)[0]; return e ? e.primaryKey : undefined; }, true); }
    getAll(query, count) { const a = getAllArgs(query, count); return this._read('getAll', a.query, (s, idx, r) => mapList(limit(ordered(recordsIn(idx.records, r), a.direction), a.count), (e) => deepCopy(s.records[lowerBoundIdx(s.records, e.primaryKey)].value))); }
    getAllKeys(query, count) { const a = getAllArgs(query, count); return this._read('getAllKeys', a.query, (s, idx, r) => mapList(limit(ordered(recordsIn(idx.records, r), a.direction), a.count), (e) => e.primaryKey)); }
    getAllRecords(options = {}) { const a = getAllArgs(options || {}); return this._read('getAllRecords', a.query, (s, idx, r) => mapList(limit(ordered(recordsIn(idx.records, r), a.direction), a.count), (e) => make(IDBRecord, { key: e.key, primaryKey: e.primaryKey, value: deepCopy(s.records[lowerBoundIdx(s.records, e.primaryKey)].value) }))); }
    count(query) { return this._read('count', query, (s, idx, r) => recordsIn(idx.records, r).length); }
    _read(what, query, fn, needKey) {
      const store = this[S].store, tx = store[S].tx;
      indexRecord(this);
      checkActive(tx, what);
      const r = toRange(query);
      if (needKey && !r) throw err('DataError', `Failed to execute '${what}' on 'IDBIndex': No key or key range specified.`);
      const req = newRequest(IDBRequest, this, tx);
      schedule(tx, req, () => {
        const s = storeData(store);
        return fn(s, indexData(this, s), r);
      });
      return req;
    }
    openCursor(query, direction = 'next') { brand(this, 'IDBIndex'); return this._openCursor(query, direction, false); }
    openKeyCursor(query, direction = 'next') { brand(this, 'IDBIndex'); return this._openCursor(query, direction, true); }
    _openCursor(query, direction, keyOnly) { return openCursor(this, query, direction, keyOnly); }
  }
  tag(IDBIndex, 'IDBIndex');
  // The index holding the data a queued request reads: after the upgrade
  // transaction the store snapshot carries the indexes; during it the handle's
  // own record does, even if the index has been deleted since the request was queued.
  function indexData(index, s) {
    const st = index[S];
    if (st.store[S].tx[S].upgrade) return st.record;
    const idx = s.indexes.get(st.name);
    if (!idx) throw err('InvalidStateError', 'The index has been deleted.');
    return idx;
  }
  function indexRecord(index, storeRecord) {
    const st = index[S];
    if (st.deleted) throw err('InvalidStateError', 'The index has been deleted.');
    const idx = (storeRecord ?? storeMetadata(st.store)).indexes.get(st.name);
    if (!idx) throw err('InvalidStateError', 'The index has been deleted.');
    return idx;
  }

  class IDBRecord { constructor() { ILLEGAL(); } get key() { return this[S].key; } get primaryKey() { return this[S].primaryKey; } get value() { return this[S].value; } }
  tag(IDBRecord, 'IDBRecord');

  // --------------------------------------------------------------- cursors
  const isIndexSource = (source) => source[S].kind === 'IDBIndex';
  // The cursor's source or effective object store may have been deleted.
  function checkCursorSource(st) {
    if (isIndexSource(st.source)) indexRecord(st.source);
    else storeMetadata(st.source);
  }
  class IDBCursor {
    constructor() { ILLEGAL(); }
    get source() { return this[S].source; }
    get direction() { return this[S].direction; }
    get key() { return this[S].key; }
    get primaryKey() { return this[S].primaryKey; }
    get request() { return this[S].request; }
    advance(count) {
      const st = brand(this, 'IDBCursor');
      if (arguments.length < 1) throw new TypeError("Failed to execute 'advance' on 'IDBCursor': 1 argument required, but only 0 present.");
      count = enforceRange(count, 'The count argument');
      if (count === 0) throw new TypeError("Failed to execute 'advance' on 'IDBCursor': A count argument with value 0 (zero) was supplied, must be greater than 0.");
      this._step(st, 'advance', count, undefined, undefined);
    }
    continue(key) {
      const st = brand(this, 'IDBCursor');
      this._step(st, 'continue', 1, key, undefined);
    }
    continuePrimaryKey(key, primaryKey) {
      const st = brand(this, 'IDBCursor');
      if (arguments.length < 2) throw new TypeError(`Failed to execute 'continuePrimaryKey' on 'IDBCursor': 2 arguments required, but only ${arguments.length} present.`);
      checkActive(st.tx, 'continuePrimaryKey');
      checkCursorSource(st);
      if (!isIndexSource(st.source)) throw err('InvalidAccessError', "Failed to execute 'continuePrimaryKey' on 'IDBCursor': The cursor's source is not an index.");
      if (st.direction !== 'next' && st.direction !== 'prev') throw err('InvalidAccessError', "Failed to execute 'continuePrimaryKey' on 'IDBCursor': The cursor's direction is 'nextunique' or 'prevunique'.");
      if (!st.gotValue) throw err('InvalidStateError', "Failed to execute 'continuePrimaryKey' on 'IDBCursor': The cursor is being iterated or has iterated past its end.");
      key = toKey(key); primaryKey = toKey(primaryKey);
      const c = cmp(key, st.position);
      if (st.direction === 'next' ? (c < 0 || (c === 0 && cmp(primaryKey, st.objectPosition) <= 0)) : (c > 0 || (c === 0 && cmp(primaryKey, st.objectPosition) >= 0))) throw err('DataError', "Failed to execute 'continuePrimaryKey' on 'IDBCursor': The key and primary key are not beyond the cursor's position.");
      this._queue(st, 1, key, primaryKey);
    }
    _step(st, what, count, key, primaryKey) {
      checkActive(st.tx, what);
      checkCursorSource(st);
      if (!st.gotValue) throw err('InvalidStateError', `Failed to execute '${what}' on 'IDBCursor': The cursor is being iterated or has iterated past its end.`);
      if (what === 'continue' && key !== undefined) {
        key = toKey(key);
        const c = cmp(key, st.position);
        if (st.direction.startsWith('next') ? c <= 0 : c >= 0) throw err('DataError', "Failed to execute 'continue' on 'IDBCursor': The parameter is less than or equal to this cursor's position.");
      }
      this._queue(st, count, key, primaryKey);
    }
    _queue(st, count, target, targetPrimary) {
      st.gotValue = false;
      const req = st.request;
      req[S].readyState = 'pending';
      schedule(st.tx, req, () => iterate(this, count, target, targetPrimary));
    }
    update(value) {
      const st = brand(this, 'IDBCursor');
      if (arguments.length < 1) throw new TypeError("Failed to execute 'update' on 'IDBCursor': 1 argument required, but only 0 present.");
      checkActive(st.tx, 'update'); checkWritable(st.tx, 'update');
      checkCursorSource(st);
      if (!st.gotValue) throw err('InvalidStateError', "Failed to execute 'update' on 'IDBCursor': The cursor is being iterated or has iterated past its end.");
      if (st.keyOnly) throw err('InvalidStateError', "Failed to execute 'update' on 'IDBCursor': The cursor is a key cursor.");
      const store = isIndexSource(st.source) ? st.source[S].store : st.source;
      const s = storeMetadata(store);
      const copy = cloneInactive(st.tx, value);
      let key = st.primaryKey;
      if (s.keyPath !== null) {
        const k = evalPath(copy, s.keyPath);
        if (k === undefined || cmp(toKey(k), st.primaryKey) !== 0) throw err('DataError', 'The effective object store of this cursor uses in-line keys and evaluating the key path of the value parameter results in a different value than the cursor\'s effective key.');
      }
      const req = newRequest(IDBRequest, this, st.tx);
      schedule(st.tx, req, () => putRecord(store, copy, key, false));
      return req;
    }
    delete() {
      const st = brand(this, 'IDBCursor');
      checkActive(st.tx, 'delete'); checkWritable(st.tx, 'delete');
      checkCursorSource(st);
      if (!st.gotValue) throw err('InvalidStateError', "Failed to execute 'delete' on 'IDBCursor': The cursor is being iterated or has iterated past its end.");
      if (st.keyOnly) throw err('InvalidStateError', "Failed to execute 'delete' on 'IDBCursor': The cursor is a key cursor.");
      const store = isIndexSource(st.source) ? st.source[S].store : st.source;
      const r = range(st.primaryKey, st.primaryKey, false, false);
      const req = newRequest(IDBRequest, this, st.tx);
      schedule(st.tx, req, () => deleteRange(store, r));
      return req;
    }
  }
  tag(IDBCursor, 'IDBCursor');
  class IDBCursorWithValue extends IDBCursor { get value() { return this[S].value; } }
  tag(IDBCursorWithValue, 'IDBCursorWithValue');
  function openCursor(source, query, direction, keyOnly) {
    direction = String(direction);
    if (!['next', 'nextunique', 'prev', 'prevunique'].includes(direction)) throw new TypeError(`The provided value '${direction}' is not a valid enum value of type IDBCursorDirection.`);
    const index = isIndexSource(source);
    const store = index ? source[S].store : source;
    const tx = store[S].tx;
    if (index) indexRecord(source); else storeMetadata(store);
    checkActive(tx, 'openCursor');
    const r = toRange(query);
    const req = newRequest(IDBRequest, source, tx);
    const cur = make(keyOnly ? IDBCursor : IDBCursorWithValue, { source, direction, range: r, keyOnly, tx, request: req, key: undefined, primaryKey: undefined, value: undefined, gotValue: false, position: undefined, objectPosition: undefined });
    schedule(tx, req, () => iterate(cur, 1, undefined, undefined));
    return req;
  }
  // Moves the cursor `count` records on from its position (or to the record
  // at/after `target`), by binary search over the sorted records.
  function iterate(cur, count, target, targetPrimary) {
    const st = cur[S];
    const isIndex = isIndexSource(st.source);
    const store = isIndex ? st.source[S].store : st.source;
    const s = storeData(store);
    const arr = isIndex ? indexData(st.source, s).records : s.records;
    const pkOf = isIndex ? (e) => e.primaryKey : (e) => e.key;
    const forward = st.direction.startsWith('next');
    const unique = st.direction.endsWith('unique');
    const at = (i, key, pk) => { const e = arr[i]; const c = cmp(e.key, key); return c || (pk === undefined ? 0 : cmp(pkOf(e), pk)); };
    // First index at or after (key, pk) / strictly after it; pk undefined compares keys only.
    const lowerB = (key, pk) => { let lo = 0, hi = arr.length; while (lo < hi) { const mid = (lo + hi) >> 1; if (at(mid, key, pk) < 0) lo = mid + 1; else hi = mid; } return lo; };
    const upperB = (key, pk) => { let lo = 0, hi = arr.length; while (lo < hi) { const mid = (lo + hi) >> 1; if (at(mid, key, pk) <= 0) lo = mid + 1; else hi = mid; } return lo; };
    const r = st.range ? st.range[S] : null;
    const lowIdx = !r || r.lower === undefined ? 0 : r.lowerOpen ? upperB(r.lower) : lowerB(r.lower);
    const highIdx = !r || r.upper === undefined ? arr.length : r.upperOpen ? lowerB(r.upper) : upperB(r.upper);
    let i;
    if (forward) {
      i = lowIdx;
      if (st.position !== undefined) i = Math.max(i, unique ? upperB(st.position) : upperB(st.position, st.objectPosition));
      if (target !== undefined) i = Math.max(i, targetPrimary !== undefined ? lowerB(target, targetPrimary) : lowerB(target));
      for (let n = count; n > 1 && i < highIdx; n--) i = unique ? upperB(arr[i].key) : i + 1;
    } else {
      i = highIdx - 1;
      if (st.position !== undefined) i = Math.min(i, (unique ? lowerB(st.position) : lowerB(st.position, st.objectPosition)) - 1);
      if (target !== undefined) i = Math.min(i, (targetPrimary !== undefined ? upperB(target, targetPrimary) : upperB(target)) - 1);
      for (let n = count; n > 1 && i >= lowIdx; n--) i = unique ? lowerB(arr[i].key) - 1 : i - 1;
      // prevunique reports the first record (lowest primary key) of the key.
      if (unique && i >= lowIdx) i = Math.max(lowIdx, lowerB(arr[i].key));
    }
    if (i < lowIdx || i >= highIdx) { st.key = undefined; st.primaryKey = undefined; st.value = undefined; st.gotValue = false; return null; }
    const found = arr[i];
    st.position = found.key; st.objectPosition = pkOf(found);
    st.key = found.key; st.primaryKey = pkOf(found);
    if (!st.keyOnly) { const rec = isIndex ? s.records[lowerBoundIdx(s.records, found.primaryKey)] : found; st.value = rec ? deepCopy(rec.value) : undefined; }
    st.gotValue = true;
    return cur;
  }

  // ------------------------------------------------------------- exports
  define('IDBFactory', IDBFactory);
  define('IDBDatabase', IDBDatabase);
  define('IDBTransaction', IDBTransaction);
  define('IDBObjectStore', IDBObjectStore);
  define('IDBIndex', IDBIndex);
  define('IDBCursor', IDBCursor);
  define('IDBCursorWithValue', IDBCursorWithValue);
  define('IDBKeyRange', IDBKeyRange);
  define('IDBRequest', IDBRequest);
  define('IDBOpenDBRequest', IDBOpenDBRequest);
  define('IDBRecord', IDBRecord);
  const factory = make(IDBFactory, {});
  const factoryAccessor = { get indexedDB() {
    if (this !== undefined && this !== null && this !== g && this !== exports && !/^\[object (Window|\w*WorkerGlobalScope)\]$/.test(Object.prototype.toString.call(this))) throw new TypeError('Illegal invocation');
    return factory;
  } };
  defineProperty(exports, 'indexedDB', { get: Object.getOwnPropertyDescriptor(factoryAccessor, 'indexedDB').get, configurable: true, enumerable: true });
  lengths(IDBFactory, { open: 1, deleteDatabase: 1, databases: 0, cmp: 2 });
  lengths(IDBObjectStore, { put: 1, add: 1, delete: 1, clear: 0, get: 1, getKey: 1, getAll: 0, getAllKeys: 0, getAllRecords: 0, count: 0, openCursor: 0, openKeyCursor: 0, index: 1, createIndex: 2, deleteIndex: 1 });
  lengths(IDBIndex, { get: 1, getKey: 1, getAll: 0, getAllKeys: 0, getAllRecords: 0, count: 0, openCursor: 0, openKeyCursor: 0 });
  lengths(IDBCursor, { advance: 1, continue: 0, continuePrimaryKey: 2, update: 1, delete: 0 });
  lengths(IDBDatabase, { transaction: 1, createObjectStore: 1, deleteObjectStore: 1, close: 0 });
})
