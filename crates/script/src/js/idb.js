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
  const { g, N, EventTarget, Symbol, Map, setTimeout, defineProperty, cloneCodec, stringify, parse } = bindings;
  const define = (name, value) => defineProperty(exports, name, { value, writable: true, configurable: true });
  const hidden = (o, k, v) => defineProperty(o, k, { value: v, writable: true, configurable: true });
  const tag = (C, name) => defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const S = agentSymbol('idb.idb');
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const err = (name, msg) => new g.DOMException(msg, name);
  const task = (f) => setTimeout(f, 0);
  const make = (C, st) => { const o = Object.create(C.prototype); hidden(o, S, st); return o; };

  // ------------------------------------------------------------------ keys
  function keyType(k) {
    if (typeof k === 'number') return Number.isNaN(k) ? null : 1;
    if (k instanceof Date) return Number.isNaN(k.getTime()) ? null : 2;
    if (typeof k === 'string') return 3;
    if (k instanceof ArrayBuffer || ArrayBuffer.isView(k)) return 4;
    if (Array.isArray(k)) return 5;
    return null;
  }
  function toKey(v, seen = []) {
    const t = keyType(v);
    if (t === null) throw err('DataError', 'The parameter is not a valid key.');
    if (t === 2) return new Date(v.getTime());
    if (t === 4) {
      if (N.bufferSourceDetached(v)) throw err('DataError', 'The parameter is not a valid key.');
      return new Uint8Array(ArrayBuffer.isView(v) ? v.buffer.slice(v.byteOffset, v.byteOffset + v.byteLength) : v.slice(0)).buffer;
    }
    if (t === 5) {
      if (seen.includes(v)) throw err('DataError', 'The parameter is not a valid key.');
      return v.map((x) => toKey(x, seen.concat([v])));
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
  function evalPath(value, path) {
    if (Array.isArray(path)) return path.map((p) => evalPath(value, p));
    if (path === '') return value;
    let v = value;
    for (const part of path.split('.')) {
      if (v === null || v === undefined) return undefined;
      if (typeof v === 'string' && part === 'length') { v = v.length; continue; }
      if (!(typeof v === 'object') || !(part in Object(v))) return undefined;
      v = v[part];
    }
    return v;
  }
  function injectKey(value, path, key) {
    const parts = path.split('.');
    let o = value;
    for (let i = 0; i < parts.length - 1; i++) {
      if (o[parts[i]] === undefined) o[parts[i]] = {};
      o = o[parts[i]];
    }
    o[parts[parts.length - 1]] = key;
  }
  const validPath = (p) => (Array.isArray(p) ? p.length > 0 && p.every((x) => typeof x === 'string' && validPath(x)) : p === '' || /^[A-Za-z_$][\w$]*(\.[A-Za-z_$][\w$]*)*$/.test(p));

  // ------------------------------------------------------------- key ranges
  class IDBKeyRange {
    constructor() { ILLEGAL(); }
    get lower() { return this[S].lower; }
    get upper() { return this[S].upper; }
    get lowerOpen() { return this[S].lowerOpen; }
    get upperOpen() { return this[S].upperOpen; }
    includes(key) {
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
    if (q instanceof IDBKeyRange) return q;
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
  function encodeStores(stores, names = stores.keys()) {
    return Array.from(names, (name) => [stringify(name), cloneCodec.serialize(stores.get(name))]);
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
  const deepCopy = (v) => g.structuredClone(v);
  function lowerBoundIdx(list, key, field = 'key') {
    let lo = 0, hi = list.length;
    while (lo < hi) { const mid = (lo + hi) >> 1; if (cmp(list[mid][field], key) < 0) lo = mid + 1; else hi = mid; }
    return lo;
  }
  function indexEntries(idx, value, primaryKey) {
    const k = evalPath(value, idx.keyPath);
    if (k === undefined) return [];
    if (idx.multiEntry && Array.isArray(k)) {
      const out = [];
      for (const x of k) if (validKey(x) && !out.some((o) => cmp(o, x) === 0)) out.push(toKey(x));
      return out.map((key) => ({ key, primaryKey }));
    }
    return validKey(k) ? [{ key: toKey(k), primaryKey }] : [];
  }
  function indexInsert(idx, entries) {
    for (const e of entries) {
      let i = lowerBoundIdx(idx.records, e.key);
      while (i < idx.records.length && cmp(idx.records[i].key, e.key) === 0 && cmp(idx.records[i].primaryKey, e.primaryKey) < 0) i++;
      idx.records.splice(i, 0, e);
    }
  }
  function indexRemovePrimary(idx, primaryKey) { idx.records = idx.records.filter((r) => cmp(r.primaryKey, primaryKey) !== 0); }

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
    commit() { const st = this[S]; if (st.finished) throw err('InvalidStateError', 'The transaction has finished.'); st.commitRequested = true; checkCommit(this); }
    abort() { if (this[S].finished || this[S].committing) throw err('InvalidStateError', "Failed to execute 'abort' on 'IDBTransaction': The transaction has already been committed or aborted."); abortTx(this, null); }
  }
  tag(IDBTransaction, 'IDBTransaction');
  N.installHandlers(IDBTransaction.prototype, ['abort', 'complete', 'error']);
  function newTx(db, scope, mode, durability) {
    const tx = make(IDBTransaction, { db, scope, mode, durability: durability || 'default', active: true,
      started: false, finished: false, committing: false, runningRequest: false, queue: [],
      storeObjs: new Map(), stores: new Map(), dirtyStores: new Set(), error: null, commitRequested: false });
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
      setTimeout(() => startTransaction(tx), 4);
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
    task(() => {
      st.runningRequest = false;
      if (st.finished) return;
      const { req, op } = st.queue.shift();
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
    task(() => {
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
    task(() => {
      for (const { req } of st.queue.splice(0)) {
        req[S].readyState = 'done';
        req[S].result = undefined;
        req[S].error = err('AbortError', 'The transaction was aborted.');
        dispatchRequest(req, new Event('error', { bubbles: true, cancelable: true }));
      }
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
      const st = this[S];
      if (st.closed) throw err('InvalidStateError', "Failed to execute 'transaction' on 'IDBDatabase': The database connection is closing.");
      if (st.upgradeTx && !st.upgradeTx[S].finished) throw err('InvalidStateError', "Failed to execute 'transaction' on 'IDBDatabase': A version change transaction is running.");
      const list = typeof names === 'string' ? [names] : Array.from(names);
      if (!list.length) throw err('InvalidAccessError', "Failed to execute 'transaction' on 'IDBDatabase': The storeNames parameter was empty.");
      if (mode !== 'readonly' && mode !== 'readwrite') throw new TypeError(`Failed to execute 'transaction' on 'IDBDatabase': The provided value '${mode}' is not a valid enum value of type IDBTransactionMode.`);
      for (const n of list) if (!st.metadata.has(n)) throw err('NotFoundError', "Failed to execute 'transaction' on 'IDBDatabase': One of the specified object stores was not found.");
      return newTx(this, Array.from(new Set(list)), mode, options.durability);
    }
    createObjectStore(name, options = {}) {
      const tx = versionTx(this, 'createObjectStore');
      name = String(name);
      const stores = tx[S].stores;
      if (stores.has(name)) throw err('ConstraintError', "Failed to execute 'createObjectStore' on 'IDBDatabase': An object store with the specified name already exists.");
      const keyPath = options.keyPath === undefined || options.keyPath === null ? null : options.keyPath;
      if (keyPath !== null && !validPath(keyPath)) throw err('SyntaxError', "Failed to execute 'createObjectStore' on 'IDBDatabase': The keyPath option is not a valid key path.");
      if (options.autoIncrement && (keyPath === '' || Array.isArray(keyPath))) throw err('InvalidAccessError', "Failed to execute 'createObjectStore' on 'IDBDatabase': The autoIncrement option was set but the keyPath option was empty or an array.");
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
  function versionTx(db, what) {
    const tx = db[S].upgradeTx;
    if (!tx || tx[S].finished) throw err('InvalidStateError', `Failed to execute '${what}' on 'IDBDatabase': The database is not running a version change transaction.`);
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
  class IDBFactory {
    constructor() { ILLEGAL(); }
    open(name, version) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'open' on 'IDBFactory': 1 argument required, but only 0 present.");
      name = String(name);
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
      name = String(name);
      const req = newRequest(IDBOpenDBRequest, null, null);
      enqueueConnectionRequest(req, name, null, true);
      return req;
    }
    databases() {
      return Promise.resolve(N.idb('catalog', '').map(([name, version]) => ({ name: parse(name), version })));
    }
    cmp(a, b) {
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
      setTimeout(() => pollConnectionRequest(req, name, version, ticket), 4);
      return;
    }
    switch (reply[0]) {
      case 'blocked': {
        const [, oldVersion, newVersion] = reply;
        req.dispatchEvent(new g.IDBVersionChangeEvent('blocked', { oldVersion, newVersion }));
        setTimeout(() => pollConnectionRequest(req, name, version, ticket), 4);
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
        upgradeStores = new Map(records.map(([key, data]) => [parse(key), cloneCodec.deserialize(data)]));
        db[S].metadata = new Map(Array.from(upgradeStores, ([key, store]) => [key, storeSchema(store)]));
      } else {
        db[S].metadata = new Map(records.map(([key, data]) => [parse(key), storeSchema(cloneCodec.deserialize(data))]));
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
      error: null, stores: upgradeStores, openTicket: ticket, commitRequested: false,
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
  function storeData(store) {
    const record = storeMetadata(store);
    const { name, tx, db } = store[S];
    const st = tx[S];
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
    if (query !== null && typeof query === 'object' && !(query instanceof IDBKeyRange) && !Array.isArray(query) && !(query instanceof Date) && !(query instanceof ArrayBuffer) && !ArrayBuffer.isView(query)) {
      const direction = query.direction === undefined ? 'next' : String(query.direction);
      if (!['next', 'nextunique', 'prev', 'prevunique'].includes(direction)) throw new TypeError(`Failed to read the 'direction' property from 'IDBGetAllOptions': The provided value '${direction}' is not a valid enum value of type IDBCursorDirection.`);
      return { query: query.query, count: query.count, direction };
    }
    return { query, count, direction: 'next' };
  }
  // Records in `direction` order; the unique directions keep the first
  // record (lowest primary key) of each key.
  function ordered(list, direction) {
    let l = list;
    if (direction === 'nextunique' || direction === 'prevunique') {
      const out = [];
      for (const e of l) if (!out.length || cmp(out[out.length - 1].key, e.key) !== 0) out.push(e);
      l = out;
    }
    return direction === 'prev' || direction === 'prevunique' ? l.slice().reverse() : l;
  }
  function recordsIn(list, r, field = 'key') {
    if (!r) return list.slice();
    const st = r[S];
    let i = st.lower === undefined ? 0 : lowerBoundIdx(list, st.lower, field);
    const out = [];
    for (; i < list.length; i++) {
      const k = list[i][field];
      if (st.lower !== undefined && st.lowerOpen && cmp(k, st.lower) === 0) continue;
      if (st.upper !== undefined) { const c = cmp(k, st.upper); if (c > 0 || (c === 0 && st.upperOpen)) break; }
      out.push(list[i]);
    }
    return out;
  }
  function putRecord(store, value, key, noOverwrite) {
    const s = storeData(store);
    value = deepCopy(value);
    let generator = s.gen;
    if (s.keyPath !== null) {
      if (key !== undefined) throw err('DataError', 'The object store uses in-line keys and the key parameter was provided.');
      let k = evalPath(value, s.keyPath);
      if (k === undefined) {
        if (!s.autoIncrement) throw err('DataError', 'Evaluating the object store\'s key path did not yield a value.');
        k = generator++;
        injectKey(value, s.keyPath, k);
      } else k = toKey(k);
      key = k;
    } else if (key === undefined) {
      if (!s.autoIncrement) throw err('DataError', 'The object store uses out-of-line keys and has no key generator and the key parameter was not provided.');
      key = generator++;
    } else key = toKey(key);
    if (s.autoIncrement && typeof key === 'number' && key >= generator) generator = Math.floor(key) + 1;
    const i = lowerBoundIdx(s.records, key);
    const exists = i < s.records.length && cmp(s.records[i].key, key) === 0;
    if (exists && noOverwrite) throw err('ConstraintError', 'Key already exists in the object store.');
    // Unique index constraints.
    const indexes = Array.from(s.indexes.values(), (idx) => [idx, indexEntries(idx, value, key)]);
    for (const [idx, entries] of indexes) {
      if (!idx.unique) continue;
      for (const e of entries) {
        const j = lowerBoundIdx(idx.records, e.key);
        if (j < idx.records.length && cmp(idx.records[j].key, e.key) === 0 && cmp(idx.records[j].primaryKey, key) !== 0) throw err('ConstraintError', `Unable to add key to index '${idx.name}': at least one key does not satisfy the uniqueness requirements.`);
      }
    }
    if (exists) { s.records[i] = { key, value }; for (const idx of s.indexes.values()) indexRemovePrimary(idx, key); }
    else s.records.splice(i, 0, { key, value });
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
      const tx = versionTx(this[S].db, 'name');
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
    get keyPath() { return copyKeyPath(this[S].record.keyPath); }
    get indexNames() { return g.__rhDOMStringList(this[S].deleted ? [] : Array.from(this[S].record.indexes.keys()).sort()); }
    get transaction() { return this[S].tx; }
    get autoIncrement() { return this[S].record.autoIncrement; }
    put(value, key) { return this._write('put', value, key, false); }
    add(value, key) { return this._write('add', value, key, true); }
    _write(what, value, key, noOverwrite) {
      const s = storeMetadata(this);
      const tx = this[S].tx; checkActive(tx, what); checkWritable(tx, what);
      if (s.keyPath !== null && key !== undefined) throw err('DataError', `Failed to execute '${what}' on 'IDBObjectStore': The object store uses in-line keys and the key parameter was provided.`);
      if (key !== undefined) key = toKey(key);
      const copy = deepCopy(value);
      const req = newRequest(IDBRequest, this, tx);
      schedule(tx, req, () => putRecord(this, copy, key, noOverwrite));
      return req;
    }
    delete(query) {
      storeMetadata(this);
      const tx = this[S].tx; checkActive(tx, 'delete'); checkWritable(tx, 'delete');
      const r = toRange(query);
      if (!r) throw err('DataError', 'No key or key range specified.');
      const req = newRequest(IDBRequest, this, tx);
      schedule(tx, req, () => {
        const s = storeData(this);
        const matches = recordsIn(s.records, r);
        for (const rec of matches) {
          s.records.splice(s.records.indexOf(rec), 1);
          for (const idx of s.indexes.values()) indexRemovePrimary(idx, rec.key);
        }
        if (matches.length) markStoreDirty(this);
      });
      return req;
    }
    clear() {
      storeMetadata(this);
      const tx = this[S].tx; checkActive(tx, 'clear'); checkWritable(tx, 'clear');
      const req = newRequest(IDBRequest, this, tx);
      schedule(tx, req, () => {
        const s = storeData(this);
        if (!s.records.length) return;
        s.records = [];
        for (const idx of s.indexes.values()) idx.records = [];
        markStoreDirty(this);
      });
      return req;
    }
    get(query) { return this._read('get', query, (s, r) => { const rec = recordsIn(s.records, r)[0]; return rec ? deepCopy(rec.value) : undefined; }, true); }
    getKey(query) { return this._read('getKey', query, (s, r) => { const rec = recordsIn(s.records, r)[0]; return rec ? rec.key : undefined; }, true); }
    getAll(query, count) { const a = getAllArgs(query, count); return this._read('getAll', a.query, (s, r) => limit(ordered(recordsIn(s.records, r), a.direction), a.count).map((x) => deepCopy(x.value))); }
    getAllKeys(query, count) { const a = getAllArgs(query, count); return this._read('getAllKeys', a.query, (s, r) => limit(ordered(recordsIn(s.records, r), a.direction), a.count).map((x) => x.key)); }
    getAllRecords(options = {}) { const a = getAllArgs(options || {}); return this._read('getAllRecords', a.query, (s, r) => limit(ordered(recordsIn(s.records, r), a.direction), a.count).map((x) => make(IDBRecord, { key: x.key, primaryKey: x.key, value: deepCopy(x.value) }))); }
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
    openCursor(query, direction = 'next') { return openCursor(this, query, direction, false); }
    openKeyCursor(query, direction = 'next') { return openCursor(this, query, direction, true); }
    index(name) {
      name = String(name);
      if (this[S].tx[S].finished) throw err('InvalidStateError', 'The transaction has finished.');
      const record = storeMetadata(this).indexes.get(name);
      if (!record) throw err('NotFoundError', "Failed to execute 'index' on 'IDBObjectStore': The specified index was not found.");
      return storeIndex(this, name, record);
    }
    createIndex(name, keyPath, options = {}) {
      versionTx(this[S].db, 'createIndex');
      const s = storeData(this);
      name = String(name);
      if (s.indexes.has(name)) throw err('ConstraintError', "Failed to execute 'createIndex' on 'IDBObjectStore': An index with the specified name already exists.");
      if (!validPath(keyPath)) throw err('SyntaxError', "Failed to execute 'createIndex' on 'IDBObjectStore': The keyPath argument contains an invalid key path.");
      if (Array.isArray(keyPath) && options.multiEntry) throw err('InvalidAccessError', "Failed to execute 'createIndex' on 'IDBObjectStore': The keyPath argument was an array and the multiEntry option is true.");
      const idx = { name, keyPath, unique: !!options.unique, multiEntry: !!options.multiEntry, records: [] };
      for (const rec of s.records) {
        const entries = indexEntries(idx, rec.value, rec.key);
        if (idx.unique) for (const e of entries) if (idx.records.some((x) => cmp(x.key, e.key) === 0)) { const tx = this[S].tx; task(() => abortTx(tx, err('ConstraintError', 'Unique index constraint failed.'))); }
        indexInsert(idx, entries);
      }
      s.indexes.set(name, idx);
      return storeIndex(this, name, idx);
    }
    deleteIndex(name) {
      versionTx(this[S].db, 'deleteIndex');
      name = String(name);
      if (!storeData(this).indexes.delete(name)) throw err('NotFoundError', "Failed to execute 'deleteIndex' on 'IDBObjectStore': The specified index was not found.");
      const index = this[S].indexes.get(name);
      if (index) index[S].deleted = true;
      this[S].indexes.delete(name);
    }
  }
  tag(IDBObjectStore, 'IDBObjectStore');
  const limit = (l, count) => (count === undefined || count === 0 ? l : l.slice(0, count >>> 0));

  class IDBIndex {
    constructor() { ILLEGAL(); }
    get name() { return this[S].name; }
    set name(v) {
      const state = this[S];
      const idx = indexRecord(this);
      versionTx(state.store[S].db, 'name');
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
    get keyPath() { return copyKeyPath(this[S].record.keyPath); }
    get multiEntry() { return this[S].record.multiEntry; }
    get unique() { return this[S].record.unique; }
    get(query) { return this._read('get', query, (s, idx, r) => { const e = recordsIn(idx.records, r)[0]; if (!e) return undefined; const rec = s.records[lowerBoundIdx(s.records, e.primaryKey)]; return deepCopy(rec.value); }, true); }
    getKey(query) { return this._read('getKey', query, (s, idx, r) => { const e = recordsIn(idx.records, r)[0]; return e ? e.primaryKey : undefined; }, true); }
    getAll(query, count) { const a = getAllArgs(query, count); return this._read('getAll', a.query, (s, idx, r) => limit(ordered(recordsIn(idx.records, r), a.direction), a.count).map((e) => deepCopy(s.records[lowerBoundIdx(s.records, e.primaryKey)].value))); }
    getAllKeys(query, count) { const a = getAllArgs(query, count); return this._read('getAllKeys', a.query, (s, idx, r) => limit(ordered(recordsIn(idx.records, r), a.direction), a.count).map((e) => e.primaryKey)); }
    getAllRecords(options = {}) { const a = getAllArgs(options || {}); return this._read('getAllRecords', a.query, (s, idx, r) => limit(ordered(recordsIn(idx.records, r), a.direction), a.count).map((e) => make(IDBRecord, { key: e.key, primaryKey: e.primaryKey, value: deepCopy(s.records[lowerBoundIdx(s.records, e.primaryKey)].value) }))); }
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
        return fn(s, indexRecord(this, s), r);
      });
      return req;
    }
    openCursor(query, direction = 'next') { return openCursor(this, query, direction, false); }
    openKeyCursor(query, direction = 'next') { return openCursor(this, query, direction, true); }
  }
  tag(IDBIndex, 'IDBIndex');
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
  class IDBCursor {
    constructor() { ILLEGAL(); }
    get source() { return this[S].source; }
    get direction() { return this[S].direction; }
    get key() { return this[S].key; }
    get primaryKey() { return this[S].primaryKey; }
    get request() { return this[S].request; }
    advance(count) {
      count = Number(count) >>> 0;
      if (count === 0) throw new TypeError("Failed to execute 'advance' on 'IDBCursor': A count argument with value 0 (zero) was supplied, must be greater than 0.");
      this._step(count, undefined, undefined);
    }
    continue(key) { this._step(1, key === undefined ? undefined : toKey(key), undefined); }
    continuePrimaryKey(key, primaryKey) { this._step(1, toKey(key), toKey(primaryKey)); }
    _step(count, target, targetPrimary) {
      const st = this[S];
      const tx = st.tx;
      checkActive(tx, 'continue');
      if (!st.gotValue) throw err('InvalidStateError', "Failed to execute 'continue' on 'IDBCursor': The cursor is being iterated or has iterated past its end.");
      st.gotValue = false;
      const req = st.request;
      req[S].readyState = 'pending';
      schedule(tx, req, () => iterate(this, count, target, targetPrimary));
    }
    update(value) {
      const st = this[S];
      checkActive(st.tx, 'update'); checkWritable(st.tx, 'update');
      if (st.keyOnly || !st.gotValue) throw err('InvalidStateError', "Failed to execute 'update' on 'IDBCursor': The cursor is a key cursor or is being iterated.");
      const store = st.source instanceof IDBIndex ? st.source[S].store : st.source;
      const s = storeMetadata(store);
      const copy = deepCopy(value);
      if (s.keyPath !== null && cmp(toKey(evalPath(copy, s.keyPath)), st.primaryKey) !== 0) throw err('DataError', 'The effective object store of this cursor uses in-line keys and evaluating the key path of the value parameter results in a different value than the cursor\'s effective key.');
      const key = s.keyPath === null ? toKey(st.primaryKey) : undefined;
      const req = newRequest(IDBRequest, this, st.tx);
      schedule(st.tx, req, () => putRecord(store, copy, key, false));
      return req;
    }
    delete() {
      const st = this[S];
      checkActive(st.tx, 'delete'); checkWritable(st.tx, 'delete');
      if (st.keyOnly || !st.gotValue) throw err('InvalidStateError', "Failed to execute 'delete' on 'IDBCursor': The cursor is a key cursor or is being iterated.");
      const store = st.source instanceof IDBIndex ? st.source[S].store : st.source;
      return store.delete(st.primaryKey);
    }
  }
  tag(IDBCursor, 'IDBCursor');
  class IDBCursorWithValue extends IDBCursor { get value() { return this[S].value; } }
  tag(IDBCursorWithValue, 'IDBCursorWithValue');
  function openCursor(source, query, direction, keyOnly) {
    if (!['next', 'nextunique', 'prev', 'prevunique'].includes(direction)) throw new TypeError(`The provided value '${direction}' is not a valid enum value of type IDBCursorDirection.`);
    const store = source instanceof IDBIndex ? source[S].store : source;
    const tx = store[S].tx;
    checkActive(tx, 'openCursor');
    storeMetadata(store);
    const r = toRange(query);
    const req = newRequest(IDBRequest, source, tx);
    const cur = make(keyOnly ? IDBCursor : IDBCursorWithValue, { source, direction, range: r, keyOnly, tx, request: req, key: undefined, primaryKey: undefined, value: undefined, gotValue: false, position: undefined, objectPosition: undefined });
    schedule(tx, req, () => iterate(cur, 1, undefined, undefined));
    return req;
  }
  function iterate(cur, count, target, targetPrimary) {
    const st = cur[S];
    const isIndex = st.source instanceof IDBIndex;
    const store = isIndex ? st.source[S].store : st.source;
    const s = storeData(store);
    const list = isIndex ? recordsIn(indexRecord(st.source, s).records, st.range).map((e) => ({ key: e.key, primaryKey: e.primaryKey })) : recordsIn(s.records, st.range).map((e) => ({ key: e.key, primaryKey: e.key }));
    const forward = st.direction.startsWith('next');
    const unique = st.direction.endsWith('unique');
    const ordered = forward ? list : list.slice().reverse();
    let found = null;
    for (const e of ordered) {
      if (st.position !== undefined) {
        const c = cmp(e.key, st.position);
        if (forward ? c < 0 : c > 0) continue;
        if (c === 0) {
          if (unique) continue;
          const pc = cmp(e.primaryKey, st.objectPosition);
          if (forward ? pc <= 0 : pc >= 0) continue;
        }
      }
      if (target !== undefined) { const c = cmp(e.key, target); if (forward ? c < 0 : c > 0) continue; if (targetPrimary !== undefined && c === 0) { const pc = cmp(e.primaryKey, targetPrimary); if (forward ? pc < 0 : pc > 0) continue; } }
      if (unique && found === null && st.position !== undefined && cmp(e.key, st.position) === 0) continue;
      if (--count > 0) { st.position = e.key; st.objectPosition = e.primaryKey; continue; }
      found = e;
      break;
    }
    if (!found) { st.key = undefined; st.primaryKey = undefined; st.value = undefined; st.gotValue = false; return null; }
    if (unique && !forward) {
      // prevunique: the first record (lowest primary key) of that key.
      const first = list.find((e) => cmp(e.key, found.key) === 0);
      found = first;
    }
    st.position = found.key; st.objectPosition = found.primaryKey;
    st.key = found.key; st.primaryKey = found.primaryKey;
    if (!st.keyOnly) { const rec = s.records[lowerBoundIdx(s.records, found.primaryKey)]; st.value = rec ? deepCopy(rec.value) : undefined; }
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
  defineProperty(exports, 'indexedDB', { get() { return factory; }, configurable: true, enumerable: true });
})
