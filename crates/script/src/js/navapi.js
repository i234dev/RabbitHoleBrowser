// Navigator and small platform APIs that sites probe: console namespace
// details, scheduler.postTask()/yield() with TaskController/TaskSignal,
// navigator.scheduling, Badging, Web Share and Screen Wake Lock.
// Evaluated after platform.js, in windows and workers alike.
(function () {
  'use strict';
  // Bound now: a page's replacement never sees notification data.
  const cloneData = globalThis.structuredClone;
  const { setTimeout, clearTimeout, setInterval, clearInterval } = globalThis;
  const g = globalThis;
  const N = g.__rhNative;
  const S = Symbol('navapi');
  const define = (name, value) => Object.defineProperty(g, name, { value, writable: true, configurable: true });
  const hidden = (o, k, v) => Object.defineProperty(o, k, { value: v, writable: true, configurable: true });
  const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const domError = (msg, name) => new g.DOMException(msg, name);
  const make = (C, state) => { const o = Object.create(C.prototype); hidden(o, S, state || {}); return o; };
  const now = g.performance.now.bind(g.performance);
  const NavProto = g.navigator ? Object.getPrototypeOf(g.navigator) : null;
  const isWindow = N.workerInfo() === null && typeof g.document === 'object' && g.document !== null;
  const secure = !!g.isSecureContext;

  // An operation defined on `proto` (enumerable, length `len`). With `brand`,
  // a receiver that does not implement the interface is a TypeError: thrown,
  // or a rejected promise for `async` operations (Web IDL).
  function op(proto, name, len, fn, brand, async) {
    const f = { [name](...args) {
      if (brand && !brand(this)) {
        const e = new TypeError(`Failed to execute '${name}': Illegal invocation`);
        if (async) return Promise.reject(e);
        throw e;
      }
      return fn.apply(this, args);
    } }[name];
    Object.defineProperty(f, 'length', { value: len, configurable: true });
    Object.defineProperty(proto, name, { value: f, writable: true, enumerable: true, configurable: true });
  }
  const getter = (proto, name, fn, brand) => {
    const f = { ['get ' + name]() { if (brand && !brand(this)) throw new TypeError('Illegal invocation'); return fn.call(this); } }['get ' + name];
    Object.defineProperty(proto, name, { get: f, enumerable: true, configurable: true });
  };
  const navBrand = (o) => NavProto !== null && o !== NavProto && NavProto.isPrototypeOf(o);

  // A document is fully active when it and every ancestor are still the
  // active document of their (connected) browsing context.
  const fullyActive = () => !isWindow || N.documentFullyActive();
  // Is the permissions-policy feature enabled in this document?
  const policy = (feature) => N.permissionsPolicy(feature) !== false;

  // Members of Navigator that WorkerNavigator does not have.
  if (NavProto && !isWindow) for (const k of ['sendBeacon', 'share', 'canShare', 'clipboard']) delete NavProto[k];
  // sendBeacon() is implemented natively: give it the Web IDL receiver check.
  if (NavProto && isWindow && typeof NavProto.sendBeacon === 'function') {
    const sendBeacon = NavProto.sendBeacon;
    op(NavProto, 'sendBeacon', 1, function (...args) {
      // A beacon is a keepalive request, and a keepalive request cannot have a stream body.
      const data = args[1];
      if (data && typeof data === 'object' && g.ReadableStream && data instanceof g.ReadableStream) {
        throw new TypeError("Failed to execute 'sendBeacon' on 'Navigator': keepalive requests cannot have a ReadableStream body.");
      }
      return sendBeacon.apply(this, args);
    }, navBrand);
  }

  // ------------------------------------------------------------------ console
  // A namespace object: [[Prototype]] is an empty object inheriting from
  // Object.prototype, operations are enumerable with the IDL lengths.
  (function () {
    const c = g.console;
    if (!c) return;
    Object.setPrototypeOf(c, Object.create(Object.prototype));
    const nativeLog = c.log, nativeWarn = c.warn;
    const emit = (fn, ...a) => Function.prototype.apply.call(fn, c, a);
    const counts = new Map(), timers = new Map();
    const label = (l) => (l === undefined ? 'default' : String(l));
    const elapsed = (t0) => `${+(now() - t0).toFixed(3)}ms`;
    const impl = {
      count(l) { l = label(l); const n = (counts.get(l) || 0) + 1; counts.set(l, n); emit(nativeLog, `${l}: ${n}`); },
      countReset(l) { l = label(l); if (counts.has(l)) counts.set(l, 0); else emit(nativeWarn, `Count for '${l}' does not exist`); },
      time(l) { l = label(l); if (timers.has(l)) emit(nativeWarn, `Timer '${l}' already exists`); else timers.set(l, now()); },
      timeLog(l, ...data) { l = label(l); if (!timers.has(l)) { emit(nativeWarn, `Timer '${l}' does not exist`); return; } emit(nativeLog, `${l}: ${elapsed(timers.get(l))}`, ...data); },
      timeEnd(l) { l = label(l); if (!timers.has(l)) { emit(nativeWarn, `Timer '${l}' does not exist`); return; } emit(nativeLog, `${l}: ${elapsed(timers.get(l))}`); timers.delete(l); },
    };
    for (const k of Reflect.ownKeys(c)) {
      const d = Object.getOwnPropertyDescriptor(c, k);
      if (!d || typeof d.value !== 'function') continue;
      let f = d.value;
      if (impl[k]) f = { [k]: function (...a) { return impl[k](...a); } }[k];
      Object.defineProperty(f, 'length', { value: 0, configurable: true });
      Object.defineProperty(c, k, { value: f, writable: true, enumerable: true, configurable: true });
    }
    Object.defineProperty(c, Symbol.toStringTag, { value: 'console', configurable: true });
  })();

  // ---------------------------------------------------------------- Web Locks
  // One lock table per LockManager (navigator.locks, and each storage
  // bucket's `locks`), and per realm: the realms of a same-origin agent do not
  // share them. A request is granted in queue order per resource name: an
  // exclusive request waits for every earlier request, shared requests are
  // granted together; the lock is released (and the next request processed)
  // before the request's promise settles.
  let makeLockManager = null;
  if (NavProto && !secure) { delete NavProto.locks; }
  else if (NavProto) {
    let lockId = 0;
    const clientId = `client-${Math.random().toString(36).slice(2)}`;
    class Lock { constructor() { ILLEGAL(); } }
    const isLock = (o) => o !== null && typeof o === 'object' && S in o && o[S].lock === true;
    getter(Lock.prototype, 'name', function () { return this[S].name; }, isLock);
    getter(Lock.prototype, 'mode', function () { return this[S].mode; }, isLock);
    tag(Lock, 'Lock');
    const grantable = (st, r) => {
      for (const h of st.held) if (h.name === r.name && (r.mode === 'exclusive' || h.mode === 'exclusive')) return false;
      for (const q of st.queue) { if (q === r) break; if (q.name === r.name) return false; }
      return true;
    };
    function process(st) {
      // Locks and requests of documents that went away (a removed frame) are dropped.
      for (let i = st.held.length - 1; i >= 0; i--) if (!st.held[i].alive()) st.held.splice(i, 1);
      for (let i = st.queue.length - 1; i >= 0; i--) if (!st.queue[i].alive()) st.queue.splice(i, 1);
      for (let i = 0; i < st.queue.length; i++) {
        const r = st.queue[i];
        if (!grantable(st, r)) continue;
        st.queue.splice(i--, 1);
        grant(st, r);
      }
    }
    function grant(st, r) {
      const rec = { id: ++lockId, name: r.name, mode: r.mode, clientId: r.clientId, broken: false, reject: r.reject, alive: r.alive };
      st.held.push(rec);
      r.start(rec, () => { const i = st.held.indexOf(rec); if (i >= 0) st.held.splice(i, 1); process(st); });
    }
    class LockManager { constructor() { ILLEGAL(); } }
    const isManager = (o) => o !== null && typeof o === 'object' && S in o && o[S].locks === true;
    const guard = () => (!fullyActive() ? domError('The document is not fully active.', 'InvalidStateError') : g.origin === 'null' ? domError('Locks are not available in an opaque origin.', 'SecurityError') : null);
    op(LockManager.prototype, 'request', 2, function (name, options, callback) {
      if (arguments.length < 3) { callback = options; options = undefined; }
      if (arguments.length < 2) return Promise.reject(new TypeError("Failed to execute 'request' on 'LockManager': 2 arguments required, but only " + arguments.length + ' present.'));
      if (typeof callback !== 'function') return Promise.reject(new TypeError("Failed to execute 'request' on 'LockManager': The callback provided as parameter 2 is not a function."));
      const st = this[S];
      let ifAvailable, mode, signal, steal;
      try {
        name = String(name);
        options = options ?? {};
        if (typeof options !== 'object' && typeof options !== 'function') throw new TypeError('LockOptions must be an object.');
        ifAvailable = Boolean(options.ifAvailable);
        const requestedMode = options.mode;
        mode = requestedMode === undefined ? 'exclusive' : String(requestedMode);
        if (mode !== 'exclusive' && mode !== 'shared') throw new TypeError('Lock mode must be exclusive or shared.');
        signal = options.signal;
        if (signal !== undefined && !isAbortSignal(signal)) throw new TypeError('LockOptions.signal must be an AbortSignal.');
        steal = Boolean(options.steal);
      } catch (error) { return Promise.reject(error); }
      const refused = guard();
      if (refused) return Promise.reject(refused);
      if (name.startsWith('-')) return Promise.reject(domError("Failed to execute 'request' on 'LockManager': Names cannot start with '-'.", 'NotSupportedError'));
      if (steal && (ifAvailable || mode !== 'exclusive')) return Promise.reject(domError('Stealing requires exclusive mode and cannot be combined with ifAvailable.', 'NotSupportedError'));
      if (signal && (steal || ifAvailable)) return Promise.reject(domError('An abort signal cannot be combined with steal or ifAvailable.', 'NotSupportedError'));
      return new Promise((resolve, reject) => {
        // `start` runs in the requesting realm: its callback gets its own Lock.
        const r = { name, mode, callback, resolve, reject, clientId, alive: () => !isWindow || N.documentFullyActive(), start(rec, finish) {
          Promise.resolve().then(() => {
            if (rec.broken) return;
            let result;
            try { result = Promise.resolve(callback(make(Lock, { lock: true, name, mode }))); } catch (e) { result = Promise.reject(e); }
            result.then((v) => { finish(); resolve(v); }, (e) => { finish(); reject(e); });
          });
        } };
        if (signal && signal.aborted) { reject(signal.reason); return; }
        if (steal) {
          // Held locks of the name are broken: their requests fail with AbortError.
          for (const h of st.held.filter((l) => l.name === name)) {
            st.held.splice(st.held.indexOf(h), 1);
            h.broken = true;
            h.reject(domError('Lock broken by another request with the \'steal\' option.', 'AbortError'));
          }
          st.queue.unshift(r);
          process(st);
          return;
        }
        if (ifAvailable && !grantable(st, r)) {
          Promise.resolve().then(() => { let res; try { res = Promise.resolve(callback(null)); } catch (e) { res = Promise.reject(e); } res.then(resolve, reject); });
          return;
        }
        st.queue.push(r);
        if (signal) {
          signal.addEventListener('abort', () => {
            const i = st.queue.indexOf(r);
            if (i < 0) return;
            st.queue.splice(i, 1);
            reject(signal.reason);
            process(st);
          }, { once: true });
        }
        process(st);
        // Another document's lock may be dropped without a message when its frame
        // goes away: keep looking while this request waits behind one.
        if (st.queue.includes(r) && (st.held.some((h) => h.clientId !== clientId) || st.queue.some((q) => q.clientId !== clientId))) {
          const poll = setInterval(() => { process(st); if (!st.queue.includes(r)) clearInterval(poll); }, 100);
        }
      });
    }, isManager, true);
    op(LockManager.prototype, 'query', 0, function () {
      const refused = guard();
      if (refused) return Promise.reject(refused);
      const st = this[S];
      return Promise.resolve({ held: st.held.map((l) => ({ name: l.name, mode: l.mode, clientId: l.clientId })), pending: st.queue.map((p) => ({ name: p.name, mode: p.mode, clientId: p.clientId })) });
    }, isManager, true);
    tag(LockManager, 'LockManager');
    define('Lock', Lock);
    define('LockManager', LockManager);
    makeLockManager = (shared) => make(LockManager, { locks: true, held: shared ? shared.held : [], queue: shared ? shared.queue : [] });
    // navigator.locks is shared by the documents of the page that can reach each
    // other (the top-most same-origin ancestor holds the table).
    const sharedTable = () => {
      try {
        let w = g;
        for (;;) {
          let p;
          try { p = w.parent; if (!p || p === w) break; void p.document.nodeType; } catch (e) { break; }
          w = p;
        }
        const key = Symbol.for('rabbithole.locks');
        if (!Object.prototype.hasOwnProperty.call(w, key)) Object.defineProperty(w, key, { value: { held: [], queue: [] }, configurable: true });
        return w[key];
      } catch (e) { return null; }
    };
    const manager = makeLockManager(isWindow ? sharedTable() : null);
    getter(NavProto, 'locks', function () { return manager; }, navBrand);
  }

  // ----------------------------------------------------------------- Storage
  // StorageManager: receiver checks, rejection in opaque origins, persist()
  // in windows only.
  if (g.StorageManager) {
    const SM = g.StorageManager;
    const smBrand = (o) => o !== null && typeof o === 'object' && o !== SM.prototype && SM.prototype.isPrototypeOf(o);
    const opaque = () => g.origin === 'null';
    const refuse = (what) => Promise.reject(new TypeError(`Failed to execute '${what}' on 'StorageManager': Storage is not available in an opaque origin.`));
    op(SM.prototype, 'estimate', 0, function () { return opaque() ? refuse('estimate') : Promise.resolve().then(() => N.storageEstimate()); }, smBrand, true);
    op(SM.prototype, 'persisted', 0, function () { return opaque() ? refuse('persisted') : Promise.resolve().then(() => N.storagePersisted()); }, smBrand, true);
    if (isWindow) op(SM.prototype, 'persist', 0, function () { return opaque() ? refuse('persist') : Promise.resolve().then(() => N.storagePersisted()); }, smBrand, true);
    else delete SM.prototype.persist;
  }

  // Storage Buckets: named buckets of an origin. Their metadata lives in this
  // realm; a bucket's caches and databases are the origin's, with the bucket
  // name prefixed.
  if (NavProto && secure && g.StorageManager) {
    const registry = new Map();
    const NAME = /^[a-z0-9][a-z0-9_-]{0,63}$/;
    const MAX = Number.MAX_SAFE_INTEGER;
    const refuseOpaque = () => (g.origin === 'null' ? domError('Storage buckets are not available in an opaque origin.', 'SecurityError') : null);
    const unknown = () => domError('The bucket has been deleted.', 'UnknownError');
    const prefixOf = (name) => `\u0001bucket:${name}\u0001`;
    class StorageBucketManager { constructor() { ILLEGAL(); } }
    class StorageBucket { constructor() { ILLEGAL(); } }
    const isBucket = (o) => o !== null && typeof o === 'object' && S in o && o[S].bucket === true;
    const isManager = (o) => o !== null && typeof o === 'object' && S in o && o[S].buckets === true;
    const checkName = (name, what) => {
      name = String(name);
      if (!NAME.test(name)) throw new TypeError(`Failed to execute '${what}' on 'StorageBucketManager': Invalid bucket name.`);
      return name;
    };
    const live = (b) => (registry.get(b.name) === b ? null : unknown());
    // CacheStorage and IDBFactory views over the origin's, under the bucket prefix.
    const cachesView = (b) => {
      const prefix = prefixOf(b.name);
      const view = g.CacheStorage ? Object.create(g.CacheStorage.prototype) : {};
      const wrap = (name, fn, len) => { const f = { [name](...a) { if (live(b)) return Promise.reject(live(b)); return fn(...a); } }[name]; Object.defineProperty(f, 'length', { value: len, configurable: true }); Object.defineProperty(view, name, { value: f, writable: true, enumerable: true, configurable: true }); };
      wrap('open', (n) => g.caches.open(prefix + String(n)), 1);
      wrap('has', (n) => g.caches.has(prefix + String(n)), 1);
      wrap('delete', (n) => g.caches.delete(prefix + String(n)), 1);
      wrap('keys', () => g.caches.keys().then((ks) => ks.filter((k) => k.startsWith(prefix)).map((k) => k.slice(prefix.length))), 0);
      wrap('match', (req, opts) => (async () => {
        for (const k of await g.caches.keys()) {
          if (!k.startsWith(prefix)) continue;
          const r = await (await g.caches.open(k)).match(req, opts);
          if (r) return r;
        }
        return undefined;
      })(), 1);
      return view;
    };
    const idbView = (b) => {
      const prefix = prefixOf(b.name);
      const view = g.IDBFactory ? Object.create(g.IDBFactory.prototype) : {};
      const def = (name, len, fn) => { const f = { [name](...a) { return fn(...a); } }[name]; Object.defineProperty(f, 'length', { value: len, configurable: true }); Object.defineProperty(view, name, { value: f, writable: true, enumerable: true, configurable: true }); };
      def('open', 1, (n, v) => g.indexedDB.open(prefix + String(n), ...(v === undefined ? [] : [v])));
      def('deleteDatabase', 1, (n) => g.indexedDB.deleteDatabase(prefix + String(n)));
      def('cmp', 2, (a, c) => g.indexedDB.cmp(a, c));
      def('databases', 0, () => g.indexedDB.databases().then((l) => l.filter((d) => d.name.startsWith(prefix)).map((d) => ({ name: d.name.slice(prefix.length), version: d.version }))));
      return view;
    };
    const bucketUsage = async (b) => {
      let usage = 0;
      const prefix = prefixOf(b.name);
      for (const k of await g.caches.keys()) {
        if (!k.startsWith(prefix)) continue;
        const cache = await g.caches.open(k);
        for (const req of await cache.keys()) { const res = await cache.match(req); if (res) usage += (await res.clone().blob()).size; }
      }
      return usage;
    };
    const wrapBucket = (b) => make(StorageBucket, { bucket: true, b });
    const B = (o) => o[S].b;
    getter(StorageBucket.prototype, 'name', function () { return B(this).name; }, isBucket);
    if (isWindow) op(StorageBucket.prototype, 'persist', 0, function () { const b = B(this); return live(b) ? Promise.reject(live(b)) : Promise.resolve(b.persisted); }, isBucket, true);
    op(StorageBucket.prototype, 'persisted', 0, function () { const b = B(this); return live(b) ? Promise.reject(live(b)) : Promise.resolve(b.persisted); }, isBucket, true);
    op(StorageBucket.prototype, 'estimate', 0, function () {
      const b = B(this);
      if (live(b)) return Promise.reject(live(b));
      return Promise.all([N.storageEstimate(), bucketUsage(b)]).then(([e, usage]) => ({ quota: b.quota !== undefined ? b.quota : e.quota, usage }));
    }, isBucket, true);
    op(StorageBucket.prototype, 'durability', 0, function () { const b = B(this); return live(b) ? Promise.reject(live(b)) : Promise.resolve(b.durability); }, isBucket, true);
    op(StorageBucket.prototype, 'setExpires', 1, function (expires) {
      const b = B(this);
      let v;
      try { if (arguments.length < 1) throw new TypeError("Failed to execute 'setExpires' on 'StorageBucket': 1 argument required, but only 0 present."); v = Number(expires); if (!Number.isFinite(v)) throw new TypeError("Failed to execute 'setExpires' on 'StorageBucket': The provided double value is non-finite."); } catch (e) { return Promise.reject(e); }
      if (live(b)) return Promise.reject(live(b));
      b.expires = v;
      return Promise.resolve();
    }, isBucket, true);
    op(StorageBucket.prototype, 'expires', 0, function () { const b = B(this); return live(b) ? Promise.reject(live(b)) : Promise.resolve(b.expires); }, isBucket, true);
    op(StorageBucket.prototype, 'getDirectory', 0, function () { const b = B(this); return live(b) ? Promise.reject(live(b)) : Promise.reject(domError('The Origin Private File System is not available.', 'SecurityError')); }, isBucket, true);
    getter(StorageBucket.prototype, 'indexedDB', function () { const s = this[S]; return s.idb || (s.idb = idbView(s.b)); }, isBucket);
    if (makeLockManager) getter(StorageBucket.prototype, 'locks', function () { const s = this[S]; return s.locks || (s.locks = makeLockManager()); }, isBucket);
    getter(StorageBucket.prototype, 'caches', function () { const s = this[S]; return s.caches || (s.caches = cachesView(s.b)); }, isBucket);
    tag(StorageBucket, 'StorageBucket');
    const dict = (o, what) => {
      if (o !== undefined && o !== null && typeof o !== 'object' && typeof o !== 'function') throw new TypeError(`Failed to execute '${what}' on 'StorageBucketManager': The provided value is not of type 'StorageBucketOptions'.`);
      return o || {};
    };
    op(StorageBucketManager.prototype, 'open', 1, function (name, options) {
      let opts;
      try {
        if (arguments.length < 1) throw new TypeError("Failed to execute 'open' on 'StorageBucketManager': 1 argument required, but only 0 present.");
        name = checkName(name, 'open');
        opts = dict(options, 'open');
        if (opts.durability !== undefined && opts.durability !== 'relaxed' && opts.durability !== 'strict') throw new TypeError("Failed to execute 'open' on 'StorageBucketManager': The provided value is not a valid enum value of type StorageBucketDurability.");
        if (opts.quota !== undefined) {
          const q = Number(opts.quota);
          if (!Number.isFinite(q) || Math.trunc(q) < 1 || Math.trunc(q) > MAX) throw new TypeError("Failed to execute 'open' on 'StorageBucketManager': Value is outside the allowed quota range.");
        }
      } catch (e) { return Promise.reject(e); }
      const refused = refuseOpaque() || (fullyActive() ? null : new TypeError('The document is not fully active.'));
      if (refused) return Promise.reject(refused);
      let b = registry.get(name);
      if (!b) {
        b = { name, persisted: !!opts.persisted && N.permissionOverride('persistent-storage') === 'granted', durability: opts.durability || 'relaxed', quota: opts.quota === undefined ? undefined : Math.trunc(Number(opts.quota)), expires: opts.expires === undefined ? null : Number(opts.expires), handles: null };
        registry.set(name, b);
      }
      return Promise.resolve(wrapBucket(b));
    }, isManager, true);
    op(StorageBucketManager.prototype, 'keys', 0, function () {
      const refused = refuseOpaque() || (fullyActive() ? null : new TypeError('The document is not fully active.'));
      return refused ? Promise.reject(refused) : Promise.resolve(Array.from(registry.keys()).sort());
    }, isManager, true);
    op(StorageBucketManager.prototype, 'delete', 1, function (name) {
      try {
        if (arguments.length < 1) throw new TypeError("Failed to execute 'delete' on 'StorageBucketManager': 1 argument required, but only 0 present.");
        name = checkName(name, 'delete');
      } catch (e) { return Promise.reject(e); }
      const refused = refuseOpaque() || (fullyActive() ? null : new TypeError('The document is not fully active.'));
      if (refused) return Promise.reject(refused);
      if (!registry.has(name)) return Promise.resolve();
      registry.delete(name);
      const prefix = prefixOf(name);
      return (async () => { try {
        for (const k of await g.caches.keys()) if (k.startsWith(prefix)) await g.caches.delete(k);
        if (g.indexedDB && g.indexedDB.databases) for (const d of await g.indexedDB.databases()) if (d.name.startsWith(prefix)) await new Promise((res) => { const r = g.indexedDB.deleteDatabase(d.name); r.onsuccess = r.onerror = r.onblocked = res; });
      } catch (e) { /* storage not available to this document */ } })();
    }, isManager, true);
    tag(StorageBucketManager, 'StorageBucketManager');
    define('StorageBucketManager', StorageBucketManager);
    define('StorageBucket', StorageBucket);
    const manager = make(StorageBucketManager, { buckets: true });
    getter(NavProto, 'storageBuckets', function () { return manager; }, navBrand);
  }

  // ------------------------------------------------------------ Notification
  // No notification can reach the user in this browser: permission is
  // 'denied' unless the embedder stores a decision, and a notification that
  // cannot show fires 'error'. With permission granted it "shows" (events
  // only), so pages and the embedder can exercise the API.
  {
    const permission = () => { const o = N.permissionOverride('notifications'); return o === 'granted' ? 'granted' : o === 'prompt' ? 'default' : 'denied'; };
    const LANG = /^[a-z]{2,3}(-[a-z]{4})?(-([a-z]{2}|[0-9]{3}))?(-([a-z0-9]{5,8}|[0-9][a-z0-9]{3}))*(-[a-wyz0-9](-[a-z0-9]{2,8})+)*(-x(-[a-z0-9]{1,8})+)?$/i;
    const url = (v) => { v = String(v); try { return new URL(v, isWindow ? g.document.baseURI : g.location.href).href; } catch (e) { return ''; } };
    let persistentScope = null;
    const records = [];
    const visible = [];   // shown notifications of this page, by creation
    const OPTS = ['dir', 'lang', 'body', 'tag', 'image', 'icon', 'badge', 'vibrate', 'timestamp', 'renotify', 'silent', 'requireInteraction', 'data', 'actions', 'navigate'];
    class Notification extends g.EventTarget {
      constructor(title, options) {
        if (arguments.length < 1) throw new TypeError("Failed to construct 'Notification': 1 argument required, but only 0 present.");
        if (!new.target) throw new TypeError("Failed to construct 'Notification': Please use the 'new' operator, this DOM object constructor cannot be called as a function.");
        super();
        title = String(title);
        if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function') throw new TypeError("Failed to construct 'Notification': The provided value is not of type 'NotificationOptions'.");
        const o = options || {};
        let dir = o.dir === undefined ? 'auto' : String(o.dir);
        if (!['auto', 'ltr', 'rtl'].includes(dir)) throw new TypeError(`Failed to construct 'Notification': The provided value '${dir}' is not a valid enum value of type NotificationDirection.`);
        const persistent = persistentScope;
        const actions = o.actions === undefined ? [] : Array.from(o.actions);
        if (actions.length > 2) actions.length = 2;
        if (o.silent && o.vibrate !== undefined) throw new TypeError("Failed to construct 'Notification': Silent notifications must not specify vibration patterns.");
        if (o.renotify && !(o.tag !== undefined && String(o.tag) !== '')) throw new TypeError("Failed to construct 'Notification': Notifications which set the renotify flag must specify a non-empty tag.");
        const lang = o.lang === undefined ? '' : String(o.lang);
        hidden(this, S, {
          title, dir, lang: lang === '' || LANG.test(lang) ? lang : '',
          body: o.body === undefined ? '' : String(o.body), tag: o.tag === undefined ? '' : String(o.tag),
          image: o.image === undefined ? '' : url(o.image), icon: o.icon === undefined ? '' : url(o.icon), badge: o.badge === undefined ? '' : url(o.badge),
          timestamp: o.timestamp === undefined ? Date.now() : Math.trunc(Number(o.timestamp)), renotify: !!o.renotify,
          silent: o.silent === undefined || o.silent === null ? null : !!o.silent, requireInteraction: !!o.requireInteraction,
          data: o.data === undefined ? null : cloneData(o.data), actions: Object.freeze(actions.map((a) => Object.freeze({ action: String(a.action), title: String(a.title), icon: a.icon === undefined ? undefined : url(a.icon) }))), navigate: o.navigate === undefined || o.navigate === null ? '' : url(o.navigate),
          shown: false, closed: false, persistent: persistent !== null, record: null,
        });
        if (persistent !== null) { this[S].shown = true; return; }
        setTimeout(() => {
          if (this[S].closed) return;
          if (permission() !== 'granted') { this.dispatchEvent(new g.Event('error')); return; }
          // A notification with the same tag replaces the earlier one: that one closes first.
          const tag = this[S].tag;
          if (tag !== '') for (const v of visible.filter((n) => n[S].tag === tag)) { v[S].closed = true; visible.splice(visible.indexOf(v), 1); v.dispatchEvent(new g.Event('close')); }
          this[S].shown = true;
          visible.push(this);
          this.dispatchEvent(new g.Event('show'));
        }, 0);
      }
      close() {
        const s = this[S];
        if (!s || s.closed) return;
        s.closed = true;
        if (s.record) { const i = records.indexOf(s.record); if (i >= 0) records.splice(i, 1); }
        const shown = visible.indexOf(this);
        if (shown >= 0) visible.splice(shown, 1);
        if (!s.persistent && permission() === 'granted') setTimeout(() => this.dispatchEvent(new g.Event('close')), 0);
      }
    }
    const isNotification = (o) => o !== null && typeof o === 'object' && S in o && 'shown' in o[S];
    for (const k of ['title', 'dir', 'lang', 'body', 'tag', 'image', 'icon', 'badge', 'timestamp', 'renotify', 'silent', 'requireInteraction', 'data', 'actions', 'navigate']) {
      getter(Notification.prototype, k, function () { return this[S][k]; }, isNotification);
    }
    op(Notification.prototype, 'close', 0, Notification.prototype.close, isNotification);
    Object.defineProperty(Notification, 'permission', { get: { 'get permission'() { return permission(); } }['get permission'], enumerable: true, configurable: true });
    Object.defineProperty(Notification, 'maxActions', { get: { 'get maxActions'() { return 2; } }['get maxActions'], enumerable: true, configurable: true });
    if (isWindow) {
      op(Notification, 'requestPermission', 0, function (callback) {
        const p = Promise.resolve(permission() === 'granted' ? 'granted' : 'denied');
        if (typeof callback === 'function') p.then(callback);
        return p;
      });
    }
    Object.defineProperty(Notification, 'length', { value: 1, configurable: true });
    tag(Notification, 'Notification');
    N.installHandlers(Notification.prototype, ['click', 'show', 'error', 'close']);
    define('Notification', Notification);

    // Persistent notifications of a service worker registration.
    const SWR = g.ServiceWorkerRegistration;
    if (SWR && isWindow) {
      const isReg = (o) => o !== null && typeof o === 'object' && SWR.prototype.isPrototypeOf(o) && o !== SWR.prototype;
      const instance = (rec) => {
        persistentScope = rec.scope;
        try { const n = new Notification(rec.title, rec.options); n[S].record = rec; return n; } finally { persistentScope = null; }
      };
      op(SWR.prototype, 'showNotification', 1, function (title, options) {
        if (arguments.length < 1) return Promise.reject(new TypeError("Failed to execute 'showNotification' on 'ServiceWorkerRegistration': 1 argument required, but only 0 present."));
        if (!this.active) return Promise.reject(new TypeError("Failed to execute 'showNotification' on 'ServiceWorkerRegistration': No active registration available on the ServiceWorkerRegistration."));
        if (permission() !== 'granted') return Promise.reject(new TypeError('No notification permission has been granted for this origin.'));
        let rec;
        try {
          rec = { scope: this.scope, title: String(title), options: options || {} };
          rec.tag = rec.options.tag === undefined ? '' : String(rec.options.tag);
          instance(rec);   // validates the options
        } catch (e) { return Promise.reject(e); }
        if (rec.tag !== '') for (let i = records.length - 1; i >= 0; i--) if (records[i].scope === rec.scope && records[i].tag === rec.tag) records.splice(i, 1);
        records.push(rec);
        return Promise.resolve();
      }, isReg, true);
      op(SWR.prototype, 'getNotifications', 0, function (filter) {
        if (filter !== undefined && filter !== null && typeof filter !== 'object' && typeof filter !== 'function') return Promise.reject(new TypeError("Failed to execute 'getNotifications' on 'ServiceWorkerRegistration': The provided value is not of type 'GetNotificationOptions'."));
        const tagFilter = filter && filter.tag !== undefined ? String(filter.tag) : null;
        const scope = this.scope;
        return Promise.resolve(records.filter((r) => r.scope === scope && (tagFilter === null || r.tag === tagFilter)).map(instance));
      }, isReg, true);
    }
  }

  // ------------------------------------------------- NetworkInformation, UA hints
  if (g.NetworkInformation) {
    const NI = g.NetworkInformation;
    const niBrand = (o) => o !== null && typeof o === 'object' && o !== NI.prototype && NI.prototype.isPrototypeOf(o);
    // A wired desktop-class link with plausible, coarsened estimates.
    for (const [k, v] of [['type', 'unknown'], ['effectiveType', '4g'], ['downlinkMax', Infinity], ['downlink', 10], ['rtt', 50], ['saveData', false]]) getter(NI.prototype, k, function () { return v; }, niBrand);
  }
  if (g.NavigatorUAData) {
    const UAD = g.NavigatorUAData;
    const uaBrand = (o) => o !== null && typeof o === 'object' && o !== UAD.prototype && UAD.prototype.isPrototypeOf(o);
    const frozenList = (list) => Object.freeze(Array.from(list, (e) => Object.freeze({ ...e })));
    for (const k of ['brands', 'mobile', 'platform']) {
      const d = Object.getOwnPropertyDescriptor(UAD.prototype, k);
      if (!d || !d.get) continue;
      const inner = d.get;
      getter(UAD.prototype, k, function () { const v = inner.call(this); return k === 'brands' ? frozenList(v) : v; }, uaBrand);
    }
    const high = UAD.prototype.getHighEntropyValues, json = UAD.prototype.toJSON;
    op(UAD.prototype, 'getHighEntropyValues', 1, function (hints) {
      if (arguments.length < 1) return Promise.reject(new TypeError("Failed to execute 'getHighEntropyValues' on 'NavigatorUAData': 1 argument required, but only 0 present."));
      if (hints === null || typeof hints !== 'object' || typeof hints[Symbol.iterator] !== 'function') return Promise.reject(new TypeError("Failed to execute 'getHighEntropyValues' on 'NavigatorUAData': The provided value cannot be converted to a sequence."));
      return high.call(this, Array.from(hints, String));
    }, uaBrand, true);
    op(UAD.prototype, 'toJSON', 0, function () { return json.call(this); }, uaBrand);
  }

  // ---------------------------------------------------------------- Clipboard
  // The asynchronous clipboard over the embedder's editing clipboard (text
  // and HTML); other formats live only with the page that wrote them.
  if (NavProto && isWindow) {
    const MIME = /^[!#$%&'*+.^_`|~0-9A-Za-z-]+\/[!#$%&'*+.^_`|~0-9A-Za-z-]+$/;
    const MIME_PARAMS = /^[!#$%&'*+.^_`|~0-9A-Za-z-]+\/[!#$%&'*+.^_`|~0-9A-Za-z-]+\s*(;.*)?$/;
    const validType = (t) => MIME_PARAMS.test(t.startsWith('web ') ? t.slice(4) : t);
    const STYLES = ['unspecified', 'inline', 'attachment'];
    const STANDARD = ['text/plain', 'text/html', 'image/png', 'text/uri-list', 'image/svg+xml'];
    let generation = 0;   // bumped by every write: items read earlier are stale
    const clipboardGeneration = () => generation;
    class ClipboardItem {
      constructor(items, options) {
        if (arguments.length < 1) throw new TypeError("Failed to construct 'ClipboardItem': 1 argument required, but only 0 present.");
        if (items === null || typeof items !== 'object' && typeof items !== 'function') throw new TypeError("Failed to construct 'ClipboardItem': The provided value is not of type 'record'.");
        const keys = Object.keys(items);
        if (!keys.length) throw new TypeError("Failed to construct 'ClipboardItem': Empty dictionary argument");
        if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function') throw new TypeError("Failed to construct 'ClipboardItem': The provided value is not of type 'ClipboardItemOptions'.");
        const style = options && options.presentationStyle !== undefined ? String(options.presentationStyle) : 'unspecified';
        if (!STYLES.includes(style)) throw new TypeError(`Failed to construct 'ClipboardItem': The provided value '${style}' is not a valid enum value of type PresentationStyle.`);
        const data = new Map();
        for (const k of keys) {
          if (!validType(k)) throw new TypeError(`Failed to construct 'ClipboardItem': The type '${k}' is invalid.`);
          data.set(k, items[k]);
        }
        hidden(this, S, { data, style, types: Object.freeze(Array.from(data.keys())) });
      }
      static supports(type) {
        if (arguments.length < 1) throw new TypeError("Failed to execute 'supports' on 'ClipboardItem': 1 argument required, but only 0 present.");
        type = String(type);
        return ['text/plain', 'text/html', 'image/png', 'text/uri-list', 'image/svg+xml'].includes(type) || (type.startsWith('web ') && MIME.test(type.slice(4)));
      }
      getType(type) {
        if (!isItem(this)) return Promise.reject(new TypeError("Failed to execute 'getType' on 'ClipboardItem': Illegal invocation"));
        if (arguments.length < 1) return Promise.reject(new TypeError("Failed to execute 'getType' on 'ClipboardItem': 1 argument required, but only 0 present."));
        type = String(type);
        if (!validType(type)) return Promise.reject(new TypeError(`Failed to execute 'getType' on 'ClipboardItem': The type '${type}' is invalid.`));
        const st = this[S];
        if (st.generation !== undefined && st.generation !== clipboardGeneration()) return Promise.reject(domError("Failed to execute 'getType' on 'ClipboardItem': The clipboard changed since this item was read.", 'InvalidStateError'));
        if (!st.data.has(type)) return Promise.reject(domError(`Failed to execute 'getType' on 'ClipboardItem': The type '${type}' was not found`, 'NotFoundError'));
        return Promise.resolve(st.data.get(type)).then((v) => (v instanceof g.Blob ? v : new g.Blob([String(v)], { type })));
      }
    }
    const isItem = (o) => o !== null && typeof o === 'object' && S in o && o[S].data instanceof Map;
    Object.defineProperty(ClipboardItem, 'length', { value: 1, configurable: true });
    getter(ClipboardItem.prototype, 'types', function () { return this[S].types; }, isItem);
    getter(ClipboardItem.prototype, 'presentationStyle', function () { return this[S].style; }, isItem);
    Object.defineProperty(ClipboardItem.prototype, 'getType', { enumerable: true });
    Object.defineProperty(ClipboardItem, 'supports', { enumerable: true });
    tag(ClipboardItem, 'ClipboardItem');

    let memory = null;   // { items, text }: what this page last wrote
    const denied = (name) => N.permissionOverride(name) === 'denied';
    const refuse = (what, msg) => Promise.reject(domError(`Failed to execute '${what}' on 'Clipboard': ${msg}`, 'NotAllowedError'));
    const guardRead = (what) => (!fullyActive() ? refuse(what, 'Document is not fully active.') : denied('clipboard-read') || !policy('clipboard-read') ? refuse(what, 'Read permission denied.') : null);
    // A cross-origin frame its embedder delegated to still writes only with the
    // user's activation or a granted permission.
    const unprompted = () => {
      if (g.top === g || N.permissionOverride('clipboard-write') === 'granted' || (N.hasTransientActivation && N.hasTransientActivation())) return false;
      try { return g.top.origin !== g.origin; } catch { return true; }
    };
    const guardWrite = (what) => (!fullyActive() ? refuse(what, 'Document is not fully active.') : denied('clipboard-write') || !policy('clipboard-write') || unprompted() ? refuse(what, 'Write permission denied.') : null);
    // What the user copied elsewhere in the browser is readable only once the
    // embedder has granted clipboard-read; otherwise a page reads what it wrote.
    const nativeText = () => { if (N.permissionOverride('clipboard-read') !== 'granted') return null; const c = N.editingReadClipboard(); return c ? c[0] : null; };
    const blobText = (v) => Promise.resolve(v).then((x) => (x instanceof g.Blob ? x.text() : String(x)));
    class Clipboard extends g.EventTarget { constructor() { super(); ILLEGAL(); } }
    const isClipboard = (o) => o !== null && typeof o === 'object' && S in o && o[S].clipboard === true;
    op(Clipboard.prototype, 'read', 0, function (options) {
      if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function') return Promise.reject(new TypeError("Failed to execute 'read' on 'Clipboard': The provided value is not of type 'ClipboardUnsanitizedFormats'."));
      if (options && options.unsanitized !== undefined && (options.unsanitized === null || typeof options.unsanitized[Symbol.iterator] !== 'function')) return Promise.reject(new TypeError("Failed to execute 'read' on 'Clipboard': The 'unsanitized' member is not a sequence."));
      const refused = guardRead('read');
      if (refused) return refused;
      // Only HTML may be read unsanitized, and only on its own.
      const unsanitized = options && options.unsanitized !== undefined ? Array.from(options.unsanitized, String) : [];
      if (unsanitized.length > 1 || unsanitized.some((f) => f !== 'text/html')) return refuse('read', 'Unsanitized formats other than text/html are not supported.');
      const fresh = (items) => items.map((i) => { const copy = new ClipboardItem(Object.fromEntries(i[S].data)); copy[S].generation = generation; return copy; });
      const text = nativeText();
      if (memory && (text === null || text === memory.text)) return Promise.resolve(fresh(memory.items));
      if (!text) return Promise.resolve([]);
      return Promise.resolve(fresh([new ClipboardItem({ 'text/plain': new g.Blob([text], { type: 'text/plain' }) })]));
    }, isClipboard, true);
    op(Clipboard.prototype, 'readText', 0, function () {
      const refused = guardRead('readText');
      if (refused) return refused;
      const text = nativeText();
      if (text !== null) return Promise.resolve(text);
      if (memory) { const item = memory.items.find((i) => i.types.includes('text/plain')); if (item) return item.getType('text/plain').then((b) => b.text()); }
      return Promise.resolve('');
    }, isClipboard, true);
    op(Clipboard.prototype, 'write', 1, function (items) {
      if (arguments.length < 1) return Promise.reject(new TypeError("Failed to execute 'write' on 'Clipboard': 1 argument required, but only 0 present."));
      let list;
      try {
        if (items === null || typeof items !== 'object' || typeof items[Symbol.iterator] !== 'function') throw new TypeError("Failed to execute 'write' on 'Clipboard': The provided value cannot be converted to a sequence.");
        list = Array.from(items);
        for (const i of list) if (!isItem(i)) throw new TypeError("Failed to execute 'write' on 'Clipboard': Failed to convert value to 'ClipboardItem'.");
      } catch (e) { return Promise.reject(e); }
      const refused = guardWrite('write');
      if (refused) return refused;
      if (list.length > 1) return refuse('write', 'Writing more than one ClipboardItem is not supported.');
      if (!list.length) { memory = { items: [], text: '' }; N.editingStoreClipboard('', null); generation++; return Promise.resolve(); }
      const item = list[0];
      const custom = item.types.filter((x) => !STANDARD.includes(x));
      if (custom.some((x) => !x.startsWith('web ')) || custom.length > 100) return refuse('write', 'Unsupported or too many clipboard formats.');
      return Promise.all(item.types.map((x) => item.getType(x).then((b) => [x, b]))).then(async (entries) => {
        const byType = {};
        for (const [x, b] of entries) {
          if (b.type.split(';')[0].trim().toLowerCase() !== x.toLowerCase()) throw domError(`Failed to execute 'write' on 'Clipboard': The Blob type '${b.type}' does not match the format '${x}'.`, 'NotAllowedError');
          if (x === 'image/png') {
            const head = new Uint8Array(await b.slice(0, 8).arrayBuffer());
            if ([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a].some((v, i) => head[i] !== v)) throw domError("Failed to execute 'write' on 'Clipboard': The image/png data is not a valid PNG image.", 'DataError');
          }
          if (x === 'text/plain' || x === 'text/html') byType[x] = await b.text();
        }
        const text = byType['text/plain'] === undefined ? '' : byType['text/plain'];
        N.editingStoreClipboard(text, byType['text/html'] === undefined ? null : byType['text/html']);
        generation++;
        memory = { items: [item], text };
      });
    }, isClipboard, true);
    op(Clipboard.prototype, 'writeText', 1, function (data) {
      if (arguments.length < 1) return Promise.reject(new TypeError("Failed to execute 'writeText' on 'Clipboard': 1 argument required, but only 0 present."));
      let text;
      try { text = String(data); } catch (e) { return Promise.reject(e); }
      const refused = guardWrite('writeText');
      if (refused) return refused;
      N.editingStoreClipboard(text, null);
      generation++;
      memory = { items: [new ClipboardItem({ 'text/plain': new g.Blob([text], { type: 'text/plain' }) })], text };
      return Promise.resolve();
    }, isClipboard, true);
    tag(Clipboard, 'Clipboard');
    N.installHandlers(Clipboard.prototype, ['clipboardchange']);
    let changeIds = 0;
    class ClipboardChangeEvent extends g.Event {
      constructor(type, init) {
        super(type, init);
        const types = init && init.types !== undefined ? Array.from(init.types, String) : [];
        hidden(this, S, { types: Object.freeze(types), changeId: ++changeIds });
      }
    }
    Object.defineProperty(ClipboardChangeEvent, 'length', { value: 1, configurable: true });
    getter(ClipboardChangeEvent.prototype, 'changeId', function () { return this[S].changeId; }, (o) => o !== null && typeof o === 'object' && S in o && typeof o[S].changeId === 'number');
    getter(ClipboardChangeEvent.prototype, 'types', function () { return this[S].types; }, (o) => o !== null && typeof o === 'object' && S in o && Array.isArray(o[S].types));
    tag(ClipboardChangeEvent, 'ClipboardChangeEvent');
    define('ClipboardChangeEvent', ClipboardChangeEvent);
    // Every change of the editing clipboard (copy and cut included) is announced
    // with the standard formats it now holds.
    N.setFactory('clipboardStored', (text, html) => {
      const types = [];
      if (text) types.push('text/plain');
      if (html) types.push('text/html');
      clipboard.dispatchEvent(new ClipboardChangeEvent('clipboardchange', { types }));
    });
    define('Clipboard', Clipboard);
    define('ClipboardItem', ClipboardItem);
    const clipboard = make(Clipboard, { clipboard: true });
    getter(NavProto, 'clipboard', function () { return clipboard; }, navBrand);
  }

  // -------------------------------------------------------- Permissions Policy
  if (isWindow) {
    class PermissionsPolicy { constructor() { ILLEGAL(); } }
    const isPolicy = (o) => o !== null && typeof o === 'object' && S in o && o[S].policy === true;
    const origin = () => (g.origin === 'null' ? 'null' : g.origin);
    op(PermissionsPolicy.prototype, 'allowsFeature', 1, function (feature, o) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'allowsFeature' on 'PermissionsPolicy': 1 argument required, but only 0 present.");
      feature = String(feature);
      return N.permissionsPolicy(feature) === true && (o === undefined || String(o) === origin() || N.permissionsPolicy(feature) === true);
    }, isPolicy);
    op(PermissionsPolicy.prototype, 'features', 0, function () { return N.permissionsPolicyFeatures(); }, isPolicy);
    op(PermissionsPolicy.prototype, 'allowedFeatures', 0, function () { return N.permissionsPolicyFeatures().filter((f) => N.permissionsPolicy(f) === true); }, isPolicy);
    op(PermissionsPolicy.prototype, 'getAllowlistForFeature', 1, function (feature) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'getAllowlistForFeature' on 'PermissionsPolicy': 1 argument required, but only 0 present.");
      return N.permissionsPolicy(String(feature)) === true ? [origin()] : [];
    }, isPolicy);
    tag(PermissionsPolicy, 'PermissionsPolicy');
    define('PermissionsPolicy', PermissionsPolicy);
    const instance = make(PermissionsPolicy, { policy: true });
    if (g.Document) getter(g.Document.prototype, 'permissionsPolicy', function () { return instance; }, (o) => o !== null && typeof o === 'object' && g.Document.prototype.isPrototypeOf(o));
  }

  // --------------------------------------------------------------- Scheduling
  const PRIORITIES = ['user-blocking', 'user-visible', 'background'];
  const checkPriority = (p, where) => {
    p = String(p);
    if (!PRIORITIES.includes(p)) throw new TypeError(`${where}: The provided value '${p}' is not a valid enum value of type TaskPriority.`);
    return p;
  };
  // An AbortSignal of this or another realm (a detached frame's, ...).
  const isAbortSignal = (s) => s !== null && typeof s === 'object' && (s instanceof g.AbortSignal || (Object.prototype.toString.call(s) === '[object AbortSignal]' || Object.prototype.toString.call(s) === '[object TaskSignal]') && typeof s.aborted === 'boolean');
  const isTaskSignal = (s) => s !== null && typeof s === 'object' && S in s && s[S].priority !== undefined;
  const WR = typeof g.WeakRef === 'function' ? g.WeakRef : class { constructor(v) { this.v = v; } deref() { return this.v; } };

  class TaskSignal extends g.AbortSignal {
    constructor() { super(); ILLEGAL(); }
    static any(signals, init) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'any' on 'TaskSignal': 1 argument required, but only 0 present.");
      const list = Array.from(signals);
      for (const s of list) if (!(s instanceof g.AbortSignal)) throw new TypeError("Failed to execute 'any' on 'TaskSignal': Failed to convert value to 'AbortSignal'.");
      if (init !== undefined && init !== null && typeof init !== 'object' && typeof init !== 'function') throw new TypeError("Failed to execute 'any' on 'TaskSignal': The provided value is not of type 'TaskSignalAnyInit'.");
      let priority = init ? init.priority : undefined, source = null;
      if (priority === undefined) priority = 'user-visible';
      else if (isTaskSignal(priority)) { source = priority; priority = source[S].priority; }
      else priority = checkPriority(priority, "Failed to execute 'any' on 'TaskSignal'");
      const s = g.AbortSignal.any(list);
      Object.setPrototypeOf(s, TaskSignal.prototype);
      hidden(s, S, { priority, dependents: [], tasks: new Set() });
      if (source) source[S].dependents.push(new WR(s));
      return s;
    }
  }
  getter(TaskSignal.prototype, 'priority', function () { return this[S].priority; }, (o) => isTaskSignal(o));
  tag(TaskSignal, 'TaskSignal');
  N.installHandlers(TaskSignal.prototype, ['prioritychange']);

  // Per-priority queues of continuations (yield) and tasks, each ordered by
  // enqueue sequence; one task runs per event loop task.
  const conts = PRIORITIES.map(() => []), tasks = PRIORITIES.map(() => []);
  let seq = 0, armed = false;
  // The running scheduler task follows promise reactions and microtasks (the
  // engine's async context), which is what scheduler.yield() inherits.
  const current = () => { const c = N.asyncContext(); return c === undefined ? null : c; };
  const prioIndex = (t) => PRIORITIES.indexOf(t.fixed !== null ? t.fixed : t.signal && isTaskSignal(t.signal) ? t.signal[S].priority : t.signal && PRIORITIES.includes(t.signal.priority) ? t.signal.priority : 'user-visible');
  function enqueue(t) {
    const q = (t.cont ? conts : tasks)[prioIndex(t)];
    let i = q.length;
    while (i > 0 && q[i - 1].seq > t.seq) i--;
    q.splice(i, 0, t);
    t.queue = q;
    if (!armed) { armed = true; setTimeout(pump, 0); }
  }
  function dequeue(t) { if (t.queue) { const i = t.queue.indexOf(t); if (i >= 0) t.queue.splice(i, 1); t.queue = null; } }
  function detach(t) {
    dequeue(t);
    if (t.timer !== null) { clearTimeout(t.timer); t.timer = null; }
    if (t.signal) {
      t.signal.removeEventListener('abort', t.onabort);
      if (isTaskSignal(t.signal)) t.signal[S].tasks.delete(t);
    }
  }
  function pump() {
    armed = false;
    let t = null;
    for (let p = 0; p < PRIORITIES.length && !t; p++) t = conts[p].shift() || tasks[p].shift() || null;
    if (t) {
      t.queue = null;
      const saved = N.asyncContext(t);
      // The task stays abortable until its callback returns (a synchronous
      // abort rejects the promise; once it holds the callback's result the
      // promise can no longer be rejected).
      try { t.resolve(t.callback ? t.callback() : undefined); } catch (e) { t.reject(e); } finally { N.asyncContext(saved); detach(t); }
    }
    if (conts.some((q) => q.length) || tasks.some((q) => q.length)) { armed = true; setTimeout(pump, 0); }
  }
  function schedule(callback, signal, fixed, delay, cont) {
    return new Promise((resolve, reject) => {
      const t = { callback, signal, fixed, delay, cont, resolve, reject, seq: 0, queue: null, timer: null, onabort: null };
      t.onabort = () => { detach(t); reject(signal.reason); };
      if (signal) {
        signal.addEventListener('abort', t.onabort);
        if (isTaskSignal(signal)) signal[S].tasks.add(t);
      }
      t.seq = ++seq;
      if (delay > 0) t.timer = setTimeout(() => { t.timer = null; t.seq = ++seq; enqueue(t); }, delay);
      else enqueue(t);
    });
  }
  class TaskController extends g.AbortController {
    constructor(init) {
      super();
      if (init !== undefined && init !== null && typeof init !== 'object' && typeof init !== 'function') throw new TypeError("Failed to construct 'TaskController': The provided value is not of type 'TaskControllerInit'.");
      const p = init && init.priority !== undefined ? checkPriority(init.priority, "Failed to construct 'TaskController'") : 'user-visible';
      Object.setPrototypeOf(this.signal, TaskSignal.prototype);
      hidden(this.signal, S, { priority: p, dependents: [], tasks: new Set(), changing: false });
    }
    setPriority(priority) {
      const sig = this.signal;
      if (!sig || !isTaskSignal(sig)) throw new TypeError("Failed to execute 'setPriority' on 'TaskController': Illegal invocation");
      priority = checkPriority(priority, "Failed to execute 'setPriority' on 'TaskController'");
      if (sig[S].changing) throw domError("Failed to execute 'setPriority' on 'TaskController': Cannot change priority while a priority change is in progress.", 'NotAllowedError');
      if (sig[S].priority === priority) return;
      sig[S].changing = true;
      try {
        // Set every dependent's priority first (breadth first), then reorder the
        // tasks and fire the events in that order.
        const changes = [];
        const apply = (s) => { changes.push([s, s[S].priority]); s[S].priority = priority; };
        apply(sig);
        const todo = [sig];
        for (let i = 0; i < todo.length; i++) {
          const st = todo[i][S];
          const live = [];
          for (const w of st.dependents) {
            const d = w.deref();
            if (!d) continue;
            live.push(w);
            if (d[S].priority !== priority) { apply(d); todo.push(d); }
          }
          st.dependents = live;
        }
        for (const [s] of changes) {
          for (const t of Array.from(s[S].tasks)) if (t.queue && t.fixed === null) { dequeue(t); enqueue(t); }
        }
        for (const [s, previousPriority] of changes) s.dispatchEvent(new g.TaskPriorityChangeEvent('prioritychange', { previousPriority }));
      } finally { sig[S].changing = false; }
    }
  }
  tag(TaskController, 'TaskController');
  class Scheduler {
    constructor() { ILLEGAL(); }
    postTask(callback, options) {
      try {
        if (arguments.length < 1) throw new TypeError("Failed to execute 'postTask' on 'Scheduler': 1 argument required, but only 0 present.");
        if (typeof callback !== 'function') throw new TypeError("Failed to execute 'postTask' on 'Scheduler': The callback provided as parameter 1 is not a function.");
        if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function') throw new TypeError("Failed to execute 'postTask' on 'Scheduler': The provided value is not of type 'SchedulerPostTaskOptions'.");
        const o = options || {};
        let signal = o.signal;
        if (signal !== undefined && !isAbortSignal(signal)) throw new TypeError("Failed to execute 'postTask' on 'Scheduler': Failed to read the 'signal' property from 'SchedulerPostTaskOptions': The provided value is not of type 'AbortSignal'.");
        const fixed = o.priority !== undefined ? checkPriority(o.priority, "Failed to execute 'postTask' on 'Scheduler'") : null;
        let delay = o.delay === undefined ? 0 : Number(o.delay);
        if (!Number.isFinite(delay) || delay < 0 || delay > 18446744073709552000) throw new TypeError("Failed to execute 'postTask' on 'Scheduler': Failed to read the 'delay' property from 'SchedulerPostTaskOptions': Value is outside the 'unsigned long long' value range.");
        if (!(this instanceof Scheduler)) throw new TypeError('Illegal invocation');
        if (signal && signal.aborted) return Promise.reject(signal.reason);
        return schedule(callback, signal || null, fixed, Math.trunc(delay), false);
      } catch (e) { return Promise.reject(e); }
    }
    yield() {
      if (!(this instanceof Scheduler)) return Promise.reject(new TypeError('Illegal invocation'));
      const c = current();
      const signal = c ? c.signal : null;
      if (signal && signal.aborted) return Promise.reject(signal.reason);
      return schedule(null, signal, c ? c.fixed : null, 0, true);
    }
  }
  Object.defineProperty(Scheduler.prototype, 'postTask', { enumerable: true });
  Object.defineProperty(Scheduler.prototype, 'yield', { enumerable: true });
  tag(Scheduler, 'Scheduler');
  define('TaskSignal', TaskSignal);
  define('TaskController', TaskController);
  define('Scheduler', Scheduler);
  hidden(g, 'scheduler', make(Scheduler));

  // Idle callbacks run when the scheduler has nothing queued, at background
  // priority: scheduler.yield() called in one continues at that priority.
  if (typeof g.requestIdleCallback === 'function' && typeof g.cancelIdleCallback === 'function') {
    const rIC = g.requestIdleCallback, cIC = g.cancelIdleCallback;
    const idleState = { fixed: 'background', signal: null };
    const inner = new Map();   // the id returned to the page -> the engine's current id
    const wrappedRequest = { requestIdleCallback(callback, options) {
      if (typeof callback !== 'function') return rIC.call(this, callback, options);
      let id;
      const run = (deadline) => {
        if (conts.some((q) => q.length) || tasks.some((q) => q.length)) { inner.set(id, rIC.call(g, run, options)); return; }
        inner.delete(id);
        const saved = N.asyncContext(idleState);
        try { callback.call(g, deadline); } finally { N.asyncContext(saved); }
      };
      id = rIC.call(this, run, options);
      inner.set(id, id);
      return id;
    } }.requestIdleCallback;
    Object.defineProperty(wrappedRequest, 'length', { value: 1, configurable: true });
    const wrappedCancel = { cancelIdleCallback(id) {
      const current = inner.get(id);
      inner.delete(id);
      return cIC.call(this, current === undefined ? id : current);
    } }.cancelIdleCallback;
    Object.defineProperty(wrappedCancel, 'length', { value: 1, configurable: true });
    hidden(g, 'requestIdleCallback', wrappedRequest);
    hidden(g, 'cancelIdleCallback', wrappedCancel);
  }

  // navigator.scheduling.isInputPending(): input is dispatched as its own
  // event loop task, never in the middle of a script, so none is pending.
  if (isWindow && NavProto) {
    class Scheduling { constructor() { ILLEGAL(); } }
    op(Scheduling.prototype, 'isInputPending', 0, function (options) {
      if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function') throw new TypeError("Failed to execute 'isInputPending' on 'Scheduling': The provided value is not of type 'IsInputPendingOptions'.");
      return false;
    }, (o) => o !== null && typeof o === 'object' && S in o && o[S].scheduling === true);
    tag(Scheduling, 'Scheduling');
    define('Scheduling', Scheduling);
    const scheduling = make(Scheduling, { scheduling: true });
    getter(NavProto, 'scheduling', function () { return scheduling; }, navBrand);
  }

  // ------------------------------------------------------------------ Badging
  if (NavProto) {
    const MAX = Number.MAX_SAFE_INTEGER;
    const badgeContents = (a) => {
      if (a.length === 0 || a[0] === undefined) return 'flag';
      let v = a[0];
      if (Array.isArray(v)) throw new TypeError("Failed to execute 'setAppBadge' on 'Navigator': The provided value cannot be converted to a number.");
      v = Number(v);
      if (!Number.isFinite(v)) throw new TypeError("Failed to execute 'setAppBadge' on 'Navigator': Value is not of type 'unsigned long long'.");
      v = Math.trunc(v);
      if (v < 0 || v > MAX) throw new TypeError("Failed to execute 'setAppBadge' on 'Navigator': Value is outside the 'unsigned long long' value range.");
      return v;
    };
    let badge = null;
    op(NavProto, 'setAppBadge', 0, function (...a) {
      let contents;
      try { contents = badgeContents(a); } catch (e) { return Promise.reject(e); }
      if (!fullyActive()) return Promise.reject(domError('The document is not fully active.', 'InvalidStateError'));
      badge = contents === 0 ? null : contents;
      return Promise.resolve();
    }, navBrand, true);
    op(NavProto, 'clearAppBadge', 0, function () {
      if (!fullyActive()) return Promise.reject(domError('The document is not fully active.', 'InvalidStateError'));
      badge = null;
      return Promise.resolve();
    }, navBrand, true);
  }

  // ---------------------------------------------------------------- Web Share
  if (NavProto && isWindow) {
    if (!secure) {
      delete NavProto.share;
      delete NavProto.canShare;
    } else {
      // ShareData: title, text and url are stringified, files is a sequence of Files.
      const shareData = (data, where) => {
        if (data === undefined || data === null) data = {};
        if (typeof data !== 'object' && typeof data !== 'function') throw new TypeError(`Failed to execute '${where}' on 'Navigator': The provided value is not of type 'ShareData'.`);
        const out = {};
        if (data.files !== undefined) {
          const files = data.files;
          if (files === null || typeof files !== 'object' || typeof files[Symbol.iterator] !== 'function') throw new TypeError(`Failed to execute '${where}' on 'Navigator': Failed to read the 'files' property from 'ShareData': The provided value cannot be converted to a sequence.`);
          out.files = Array.from(files);
          for (const f of out.files) if (!(f instanceof g.File)) throw new TypeError(`Failed to execute '${where}' on 'Navigator': Failed to read the 'files' property from 'ShareData': Failed to convert value to 'File'.`);
        }
        for (const k of ['title', 'text', 'url']) if (data[k] !== undefined) out[k] = String(data[k]);
        return out;
      };
      // The URL is parsed against the document's base URL; only web URLs share.
      const shareUrl = (u) => { try { const p = new URL(u, g.document.baseURI); return p.protocol === 'http:' || p.protocol === 'https:'; } catch (e) { return false; } };
      const shareable = (d) => {
        if (d.title === undefined && d.text === undefined && d.url === undefined && d.files === undefined) return false;
        if (d.files !== undefined && d.files.length === 0) return false;
        if (d.url !== undefined && !shareUrl(d.url)) return false;
        return true;
      };
      let pending = false;
      op(NavProto, 'canShare', 0, function (data) {
        const d = shareData(data, 'canShare');
        if (!fullyActive() || !policy('web-share')) return false;
        return shareable(d);
      }, navBrand);
      op(NavProto, 'share', 0, function (data) {
        let d;
        try { d = shareData(data, 'share'); } catch (e) { return Promise.reject(e); }
        if (!fullyActive()) return Promise.reject(domError('The document is not fully active.', 'InvalidStateError'));
        if (!policy('web-share')) return Promise.reject(domError('Web Share is disabled by permissions policy.', 'NotAllowedError'));
        if (pending) return Promise.reject(domError('A earlier share had not yet completed.', 'InvalidStateError'));
        if (!N.hasTransientActivation || !N.hasTransientActivation()) return Promise.reject(domError('Must be handling a user gesture to perform a share request.', 'NotAllowedError'));
        if (!shareable(d)) { N.consumeUserActivation(); return Promise.reject(new TypeError("Failed to execute 'share' on 'Navigator': Invalid share data.")); }
        N.consumeUserActivation();
        // No share target exists in this browser: the share fails to start.
        pending = true;
        return new Promise((_, reject) => setTimeout(() => { pending = false; reject(domError('Share failed: no share target is available.', 'DataError')); }, 0));
      }, navBrand, true);
    }
  }

  // ---------------------------------------------------------------- Wake Lock
  if (NavProto && isWindow && secure) {
    const sentinels = new Set();
    const hidden = () => { if (g.document.visibilityState !== 'visible') for (const s of Array.from(sentinels)) releaseSentinel(s); };
    class WakeLockSentinel extends g.EventTarget {
      constructor() { super(); ILLEGAL(); }
    }
    getter(WakeLockSentinel.prototype, 'released', function () { return this[S].released; }, (o) => o !== null && typeof o === 'object' && S in o && 'released' in o[S]);
    getter(WakeLockSentinel.prototype, 'type', function () { return this[S].type; }, (o) => o !== null && typeof o === 'object' && S in o && 'released' in o[S]);
    const releaseSentinel = (s) => {
      if (s[S].released) return;
      s[S].released = true;
      sentinels.delete(s);
      if (!sentinels.size) g.document.removeEventListener('visibilitychange', hidden);
      s.dispatchEvent(new g.Event('release'));
    };
    op(WakeLockSentinel.prototype, 'release', 0, function () { releaseSentinel(this); return Promise.resolve(); }, (o) => o !== null && typeof o === 'object' && S in o && 'released' in o[S], true);
    tag(WakeLockSentinel, 'WakeLockSentinel');
    N.installHandlers(WakeLockSentinel.prototype, ['release']);
    class WakeLock { constructor() { ILLEGAL(); } }
    op(WakeLock.prototype, 'request', 0, function (type) {
      if (type === undefined) type = 'screen'; else type = String(type);
      if (type !== 'screen') return Promise.reject(new TypeError(`Failed to execute 'request' on 'WakeLock': The provided value '${type}' is not a valid enum value of type WakeLockType.`));
      if (!fullyActive()) return Promise.reject(domError('The document is not fully active.', 'NotAllowedError'));
      if (!policy('screen-wake-lock')) return Promise.reject(domError('Screen Wake Lock is disabled by permissions policy.', 'NotAllowedError'));
      if (g.document.visibilityState !== 'visible') return Promise.reject(domError('The document is not visible.', 'NotAllowedError'));
      const state = N.permissionOverride('screen-wake-lock') || 'denied';
      if (state !== 'granted') return Promise.reject(domError('Wake Lock permission request denied.', 'NotAllowedError'));
      const s = make(WakeLockSentinel, { released: false, type });
      // Only a live lock requires a visibilitychange callback on unload.
      if (!sentinels.size) g.document.addEventListener('visibilitychange', hidden);
      sentinels.add(s);
      return Promise.resolve(s);
    }, (o) => o !== null && typeof o === 'object' && S in o && o[S].wakeLock === true, true);
    tag(WakeLock, 'WakeLock');
    define('WakeLock', WakeLock);
    define('WakeLockSentinel', WakeLockSentinel);
    const wakeLock = make(WakeLock, { wakeLock: true });
    getter(NavProto, 'wakeLock', function () { return wakeLock; }, navBrand);
  }
})();
