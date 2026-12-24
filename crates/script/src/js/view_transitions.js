// View Transitions (CSS View Transitions 1 and 2): document.startViewTransition,
// Element.startViewTransition, ViewTransition, ViewTransitionTypeSet and the
// active transition accessors. This file is the state machine (phases, the
// promises and their ordering, skipping, the update callback timeout, the
// per-frame steps); capturing and showing the snapshots is the engine's, behind
// __rhNative.viewTransition(op) (`capture-old`, `capture-new`, `running`,
// `end`, `skip`). The call answers a boolean (the `running` answer) or, when the
// operation fails, a string `"Name: message"` naming the DOMException to use.
(function () {
  'use strict';
  const g = globalThis;
  if (typeof g.ViewTransition === 'function') return;
  const { setTimeout, clearTimeout } = g;
  const N = g.__rhNative;
  const S = Symbol('rhViewTransition');
  const CALLBACK_TIMEOUT_MS = 4000;

  const domError = (msg, name) => new g.DOMException(msg, name);
  const define = (name, value) => Object.defineProperty(g, name, { value, writable: true, configurable: true, enumerable: false });
  const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  // WebIDL members: enumerable, configurable.
  const operations = (C, ops) => {
    for (const k of Object.keys(ops)) Object.defineProperty(C.prototype, k, { value: ops[k], writable: true, enumerable: true, configurable: true });
  };
  const attributes = (C, getters) => {
    for (const k of Object.keys(getters)) {
      const d = Object.getOwnPropertyDescriptor(getters, k);
      Object.defineProperty(C.prototype, k, { get: d.get, enumerable: true, configurable: true });
    }
  };
  const brand = (o, C, what) => {
    if (o === null || typeof o !== 'object' || !Object.prototype.hasOwnProperty.call(o, S) || !(o instanceof C)) throw new TypeError(`Illegal invocation: ${what}`);
    return o[S];
  };
  // "Name: message" (from the engine) -> DOMException.
  const fromEngine = (text) => {
    const i = text.indexOf(': ');
    const name = i > 0 ? text.slice(0, i) : 'InvalidStateError';
    const message = i > 0 ? text.slice(i + 2) : text;
    if (name === 'TypeError') return new TypeError(message);
    return domError(message, name);
  };
  const queueTask = (fn) => {
    // A discarded frame no longer has rendering steps or a timer pump.
    // Its caller can still observe the skipped transition and its callback.
    if (!N.documentFullyActive()) Promise.resolve().then(fn);
    else N.deferTask(fn, 0);
  };

  // ------------------------------------------------------ the active transitions
  // Document-level (the engine's) and element-scoped transitions.
  const active = new Map();      // root (document or Element) -> ViewTransition
  const pending = new Set();     // transitions in a phase the frame step handles

  const isDocumentRoot = (root) => root === g.document;
  const { getComputedStyle } = g;
  const checkVisibility = g.Element.prototype.checkVisibility;
  const activeFor = (element) => active.get(element === g.document.documentElement ? g.document : element);
  // CSS View Transitions 2: the scope must keep its principal box and
  // document through both captures. A scope becoming the document element
  // in the interim cannot take over a global transition.
  const qualifies = (st) => {
    if (isDocumentRoot(st.root)) return st.scope === g.document.documentElement;
    const scope = st.scope;
    if (scope.ownerDocument !== g.document || scope === g.document.documentElement ||
        !checkVisibility.call(scope)) return false;
    const display = getComputedStyle(scope).display;
    if (/^table-(?!cell$)|^ruby-/.test(display)) return false;
    if (display !== 'inline') return true;
    // Replaced inline elements and form controls generate atomic boxes.
    return ['img', 'video', 'audio', 'iframe', 'object', 'embed', 'canvas', 'input',
            'select', 'textarea', 'button', 'meter', 'progress', 'svg', 'math'].includes(scope.localName);
  };
  function validateScope(st) {
    if (!N.documentFullyActive()) {
      skip(st, domError('The document is no longer active.', 'AbortError'));
    } else if (g.document.visibilityState === 'hidden' || !qualifies(st)) {
      skip(st, domError('The view transition scope is not available for capture.', 'InvalidStateError'));
    } else {
      return true;
    }
    return false;
  }

  const syncTypes = (root) => {
    if (!isDocumentRoot(root)) return;
    const t = active.get(root);
    N.viewTransitionTypes(t ? Array.from(t[S].types) : null);
  };
  const engine = (st, op) => {
    if (!isDocumentRoot(st.root)) return false;
    return N.viewTransition(op);
  };
  // Rendering is suppressed from the capture of the old state until the update
  // callback settles (no animation frames in the meantime).
  const suppress = (st, on) => {
    if (!isDocumentRoot(st.root) || st.suppressed === on) return;
    st.suppressed = on;
    N.viewTransitionSuppress(on);
  };
  const clearActive = (st) => {
    if (active.get(st.root) === st.object) {
      active.delete(st.root);
      syncTypes(st.root);
    }
    pending.delete(st);
  };

  // ------------------------------------------------------------ type set
  class ViewTransitionTypeSet {
    constructor() { throw new TypeError("Failed to construct 'ViewTransitionTypeSet': Illegal constructor"); }
  }
  const typeSetState = (o) => brand(o, ViewTransitionTypeSet, 'ViewTransitionTypeSet');
  const typeSetChanged = (set) => { if (set.owner) { const root = set.owner.root; if (active.get(root) === set.owner.object) syncTypes(root); } };
  operations(ViewTransitionTypeSet, {
    add(value) {
      const s = typeSetState(this);
      if (arguments.length < 1) throw new TypeError("Failed to execute 'add' on 'ViewTransitionTypeSet': 1 argument required, but only 0 present.");
      s.items.add(String(value));
      typeSetChanged(s);
      return this;
    },
    delete(value) {
      const s = typeSetState(this);
      if (arguments.length < 1) throw new TypeError("Failed to execute 'delete' on 'ViewTransitionTypeSet': 1 argument required, but only 0 present.");
      const r = s.items.delete(String(value));
      typeSetChanged(s);
      return r;
    },
    clear() {
      const s = typeSetState(this);
      s.items.clear();
      typeSetChanged(s);
    },
    has(value) {
      const s = typeSetState(this);
      if (arguments.length < 1) throw new TypeError("Failed to execute 'has' on 'ViewTransitionTypeSet': 1 argument required, but only 0 present.");
      return s.items.has(String(value));
    },
    entries() { return typeSetState(this).items.entries(); },
    keys() { return typeSetState(this).items.values(); },
    values() { return typeSetState(this).items.values(); },
    forEach(callback) {
      const s = typeSetState(this), thisArg = arguments[1];
      if (typeof callback !== 'function') throw new TypeError("Failed to execute 'forEach' on 'ViewTransitionTypeSet': The callback provided as parameter 1 is not a function.");
      for (const v of Array.from(s.items)) callback.call(thisArg, v, v, this);
    },
  });
  attributes(ViewTransitionTypeSet, { get size() { return typeSetState(this).items.size; } });
  Object.defineProperty(ViewTransitionTypeSet.prototype, Symbol.iterator, { value: ViewTransitionTypeSet.prototype.values, writable: true, configurable: true });
  tag(ViewTransitionTypeSet, 'ViewTransitionTypeSet');
  const makeTypeSet = (values) => {
    const set = Object.create(ViewTransitionTypeSet.prototype);
    Object.defineProperty(set, S, { value: { items: new Set(values), owner: null } });
    return set;
  };

  // ------------------------------------------------------------ ViewTransition
  const deferred = () => {
    const d = {};
    d.promise = new Promise((resolve, reject) => { d.resolve = resolve; d.reject = reject; });
    return d;
  };
  let constructing = false;
  class ViewTransition {
    constructor() {
      if (!constructing) throw new TypeError("Failed to construct 'ViewTransition': Illegal constructor");
    }
  }
  const create = (root, scope, callback, types) => {
    constructing = true;
    let t;
    try { t = new ViewTransition(); } finally { constructing = false; }
    const typeSet = makeTypeSet(types);
    const st = {
      object: t, root, scope, callback, phase: 'pending-capture', types: typeSet[S].items, typeSet,
      updateDone: deferred(), ready: deferred(), finished: deferred(),
      callbackScheduled: false, captured: false, suppressed: false, update: null, updateWaiters: [], timer: 0, waits: [],
      finishedResolved: false, viewport: null,
    };
    typeSet[S].owner = st;
    Object.defineProperty(t, S, { value: st });
    return t;
  };
  const state = (o) => brand(o, ViewTransition, 'ViewTransition');
  operations(ViewTransition, {
    skipTransition() {
      const st = state(this);
      if (st.phase !== 'done') skip(st, domError('Skipped ViewTransition due to skipTransition() call.', 'AbortError'));
    },
    waitUntil(promise) {
      const st = state(this);
      if (arguments.length < 1) throw new TypeError("Failed to execute 'waitUntil' on 'ViewTransition': 1 argument required, but only 0 present.");
      if (st.finishedResolved) throw domError('The view transition has already finished.', 'InvalidStateError');
      st.waits.push(Promise.resolve(promise));
    },
  });
  attributes(ViewTransition, {
    // (Promise attributes of a wrong `this` give a rejected promise, Web IDL.)
    get updateCallbackDone() { try { return state(this).updateDone.promise; } catch (e) { return Promise.reject(e); } },
    get ready() { try { return state(this).ready.promise; } catch (e) { return Promise.reject(e); } },
    get finished() { try { return state(this).finished.promise; } catch (e) { return Promise.reject(e); } },
    get types() { return state(this).typeSet; },
    get transitionRoot() { return state(this).scope; },
  });
  tag(ViewTransition, 'ViewTransition');

  // When the update callback has settled: fn({ ok, value }).
  const afterUpdate = (st, fn) => { if (st.update) fn(st.update); else st.updateWaiters.push(fn); };
  const settleUpdate = (st, result) => {
    st.update = result;
    if (result.ok) st.updateDone.resolve(undefined); else st.updateDone.reject(result.value);
    for (const w of st.updateWaiters.splice(0)) w(result);
  };
  const resolveFinished = (st) => {
    // `waitUntil` promises (settled either way) delay the finished promise.
    const wait = () => {
      if (!st.waits.length) { st.finishedResolved = true; st.finished.resolve(undefined); return; }
      const batch = st.waits.splice(0);
      Promise.allSettled(batch).then(wait);
    };
    wait();
  };

  // Call the update callback (once).
  function callUpdateCallback(st) {
    if (st.phase !== 'done') st.phase = 'update-callback-called';
    let result;
    try {
      result = st.callback ? Promise.resolve(st.callback.call(undefined)) : Promise.resolve(undefined);
    } catch (e) {
      result = Promise.reject(e);
    }
    result.then(
      () => {
        settleUpdate(st, { ok: true });
        if (st.phase === 'done') return;
        activate(st);
      },
      (reason) => {
        settleUpdate(st, { ok: false, value: reason });
        if (st.phase === 'done') return;
        skip(st, reason);
      });
  }
  function scheduleUpdateCallback(st) {
    if (st.callbackScheduled) return;
    st.callbackScheduled = true;
    queueTask(() => callUpdateCallback(st));
  }

  // The script animations of the pseudo-element tree end with it.
  const treeAnimations = (st) => {
    if (st.phase !== 'animating' || !isDocumentRoot(st.root) || !g.document.getAnimations) return [];
    return g.document.getAnimations().filter((a) => {
      const p = a.effect && a.effect.pseudoElement;
      return typeof p === 'string' && p.startsWith('::view-transition') && !(g.CSSAnimation && a instanceof g.CSSAnimation);
    });
  };
  const cancelTreeAnimations = (st) => { for (const a of treeAnimations(st)) a.cancel(); };

  // Skip the transition with `reason` (a DOMException or the callback's error).
  function skip(st, reason) {
    if (st.phase === 'done') return;
    if (st.phase === 'pending-capture') scheduleUpdateCallback(st);
    cancelTreeAnimations(st);
    if (st.captured) engine(st, 'skip');
    suppress(st, false);
    clearActive(st);
    clearTimeout(st.timer);
    st.phase = 'done';
    st.ready.reject(reason);
    afterUpdate(st, (r) => { if (r.ok) resolveFinished(st); else st.finished.reject(r.value); });
  }

  // The update callback settled: capture the new state and start animating.
  function activate(st) {
    if (st.phase === 'done' || !validateScope(st)) return;
    clearTimeout(st.timer);
    suppress(st, false);
    const r = engine(st, 'capture-new');
    if (typeof r === 'string') { skip(st, fromEngine(r)); return; }
    st.viewport = [g.innerWidth, g.innerHeight];
    st.phase = 'animating';
    pending.add(st);
    st.ready.resolve(undefined);
    ensureFrame();
  }

  // Rendering opportunity of a transition still waiting for its capture.
  function setup(st) {
    if (!validateScope(st)) return;
    st.captured = true;
    const r = engine(st, 'capture-old');
    if (typeof r === 'string') { skip(st, fromEngine(r)); return; }
    st.viewport = [g.innerWidth, g.innerHeight];
    pending.delete(st);
    suppress(st, true);
    scheduleUpdateCallback(st);
    st.timer = setTimeout(() => {
      if (st.phase === 'done' || st.phase === 'animating') return;
      skip(st, domError('Timed out in the update callback.', 'TimeoutError'));
    }, CALLBACK_TIMEOUT_MS);
  }

  // Rendering opportunity of an animating transition.
  function handleFrame(st) {
    if (!validateScope(st)) return;
    if (st.viewport && (g.innerWidth !== st.viewport[0] || g.innerHeight !== st.viewport[1])) {
      skip(st, domError('Skipped view transition due to viewport size change.', 'InvalidStateError'));
      return;
    }
    const running = engine(st, 'running');
    if (typeof running === 'string') { skip(st, fromEngine(running)); return; }
    // Script animations of the tree keep it alive too (CSS View Transitions
    // 1 §handle transition frame).
    if (running === true || treeAnimations(st).some((a) => a.playState === 'running' || a.playState === 'paused')) return;
    cancelTreeAnimations(st);
    clearActive(st);
    st.phase = 'done';
    engine(st, 'end');
    resolveFinished(st);
  }

  // "Perform pending transition operations": once per frame, after the
  // animation frame callbacks (the host calls this hook while a transition
  // waits for a rendering opportunity).
  const frameStep = () => {
    for (const st of Array.from(pending)) {
      if (st.phase === 'pending-capture') setup(st);
      else if (st.phase === 'animating') handleFrame(st);
      else pending.delete(st);
    }
    N.viewTransitionPending(pending.size > 0);
  };
  N.setViewTransitionHook(frameStep);
  function ensureFrame() { if (pending.size) N.viewTransitionPending(true); }

  // ------------------------------------------------------------ the entry points
  const START = "Failed to execute 'startViewTransition'";
  function start(root, arg, interfaceName) {
    let callback = null, types = [];
    if (typeof arg === 'function') {
      callback = arg;
    } else if (arg === undefined || arg === null || (typeof arg === 'object')) {
      if (arg !== undefined && arg !== null) {
        const update = arg.update;
        if (update !== undefined && update !== null) {
          if (typeof update !== 'function') throw new TypeError(`${START} on '${interfaceName}': Failed to read the 'update' property from 'StartViewTransitionOptions': The provided callback is not a function.`);
          callback = update;
        }
        const list = arg.types;
        if (list !== undefined && list !== null) {
          if (typeof list !== 'object' && typeof list !== 'function' || typeof list[Symbol.iterator] !== 'function') throw new TypeError(`${START} on '${interfaceName}': Failed to read the 'types' property from 'StartViewTransitionOptions': The provided value cannot be converted to a sequence.`);
          types = Array.from(list, (v) => String(v));
        }
      }
    } else {
      throw new TypeError(`${START} on '${interfaceName}': The provided value is not of type '(ViewTransitionUpdateCallback or StartViewTransitionOptions)'.`);
    }
    const scope = interfaceName === 'Document' ? root.documentElement : root;
    if (scope === g.document.documentElement) root = g.document;
    const t = create(root, scope, callback, types);
    const st = t[S];
    if (!validateScope(st)) return t;
    // Independent scoped transitions share the pending queue. Keep
    // callbacks ordered by creation when a global capture overlaps them.
    const previous = active.get(root);
    if (previous) skip(previous[S], domError('Skipped view transition due to a newer view transition starting.', 'AbortError'));
    active.set(root, t);
    syncTypes(root);
    pending.add(st);
    ensureFrame();
    return t;
  }

  Object.defineProperty(g.Document.prototype, 'startViewTransition', {
    value: { startViewTransition() { if (!(this instanceof g.Document)) throw new TypeError('Illegal invocation'); return start(this, arguments[0], 'Document'); } }.startViewTransition,
    writable: true, enumerable: true, configurable: true,
  });
  Object.defineProperty(g.Document.prototype, 'activeViewTransition', {
    get: Object.getOwnPropertyDescriptor({ get activeViewTransition() { if (!(this instanceof g.Document)) throw new TypeError('Illegal invocation'); return active.get(this) || null; } }, 'activeViewTransition').get,
    enumerable: true, configurable: true,
  });
  Object.defineProperty(g.Element.prototype, 'startViewTransition', {
    value: { startViewTransition() { if (!(this instanceof g.Element)) throw new TypeError('Illegal invocation'); return start(this, arguments[0], 'Element'); } }.startViewTransition,
    writable: true, enumerable: true, configurable: true,
  });
  Object.defineProperty(g.Element.prototype, 'activeViewTransition', {
    get: Object.getOwnPropertyDescriptor({ get activeViewTransition() { if (!(this instanceof g.Element)) throw new TypeError('Illegal invocation'); return activeFor(this) || null; } }, 'activeViewTransition').get,
    enumerable: true, configurable: true,
  });

  define('ViewTransition', ViewTransition);
  define('ViewTransitionTypeSet', ViewTransitionTypeSet);
})();
