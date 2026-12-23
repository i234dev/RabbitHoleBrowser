// Cross-context messaging: window.postMessage (as a task, with structured
// cloning and transferable ports), MessageChannel / MessagePort,
// BroadcastChannel, dedicated and shared workers (each in its own realm,
// see workers.rs / worker.js), Worklet.
(function () {
  'use strict';
  // The engine's own timers, bound now: internal tasks (port messages,
  // idle callbacks, observer deliveries, ...) must not go through a page's
  // replacement of these globals, which may wrap, delay or drop them.
  const { setTimeout, clearTimeout, setInterval, clearInterval, requestAnimationFrame, cancelAnimationFrame, queueMicrotask } = globalThis;
  const g = globalThis;
  const N = g.__rhNative;
  const define = (name, value) => Object.defineProperty(g, name, { value, writable: true, configurable: true });
  const hidden = (o, k, v) => Object.defineProperty(o, k, { value: v, writable: true, configurable: true });
  const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const C = g.__rhClone;
  // Bound before any page script: ports, queues and packets (which hold the
  // encoded form of messages) are kept where no page function can reach them.
  const uncurry = Function.prototype.bind.bind(Function.prototype.call);
  const defineSlot = Object.defineProperty;
  const append = (a, value) => defineSlot(a, a.length, { __proto__: null, value, writable: true, enumerable: true, configurable: true });
  const shift = uncurry(Array.prototype.shift);
  const mapGet = uncurry(Map.prototype.get), mapSet = uncurry(Map.prototype.set), mapDelete = uncurry(Map.prototype.delete);
  const mapForEach = uncurry(Map.prototype.forEach);
  const setAdd = uncurry(Set.prototype.add), setDelete = uncurry(Set.prototype.delete), setForEach = uncurry(Set.prototype.forEach);
  const setHas = uncurry(Set.prototype.has);
  const weakGet = uncurry(WeakMap.prototype.get), weakPut = uncurry(WeakMap.prototype.set), weakHas = uncurry(WeakMap.prototype.has);
  const dispatchEvent = uncurry(g.EventTarget.prototype.dispatchEvent);
  const MessageEventC = g.MessageEvent;
  const emit = (target, type, init) => dispatchEvent(target, N.trustEvent(new MessageEventC(type, init)));
  const emitError = (target, init) => dispatchEvent(target, new MessageEventC('messageerror', init));
  // Internal slots of ports, channels, broadcast channels and workers.
  const slots = new WeakMap();
  const slot = (o) => {
    const state = weakGet(slots, o);
    if (state === undefined) throw new TypeError('Illegal invocation');
    return state;
  };
  if (g.__rhStreams && g.__rhStreams.installTransfer) g.__rhStreams.installTransfer(C);
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const domError = (msg, name) => new g.DOMException(msg, name);
  // Message, close and broadcast deliveries are host tasks: they keep
  // their own queue position, do not take the nesting level of a timer
  // chain (so they are not clamped to 4 ms) and clearTimeout ids cannot
  // reach them.
  const task = (f) => N.deferTask(f, 0);
  const origin = () => g.location.origin;

  function cloneWithPorts(data, transfer) {
    const packet = C.pack(data, transfer);
    return { data: C.deserialize(packet.d, packet.ports), ports: packet.ports };
  }

  // --------------------------------------------------------------- ports
  class MessagePort extends g.EventTarget {
    constructor() { super(); ILLEGAL(); }
    postMessage(message, transfer) {
      const closed = slot(this).closed;
      const packet = C.pack(message, transfer, this);
      if (!closed) enqueuePeer(this, packet);
    }
    start() { startPort(this); }
    close() { disconnectPort(this); }
  }
  function disconnectPort(port) {
    const st = slot(port), peer = st.entangled;
    st.closed = st.detached = true;
    st.entangled = null;
    if (peer) {
      slot(peer).entangled = null;
      if (slot(peer).onClose) flush(peer);
    }
  }
  C.disconnectPort = disconnectPort;
  const startPort = (port) => { slot(port).started = true; flush(port); };
  tag(MessagePort, 'MessagePort');
  N.installHandlers(MessagePort.prototype, ['message', 'messageerror']);
  // Setting onmessage implicitly starts the port.
  const onmsg = Object.getOwnPropertyDescriptor(MessagePort.prototype, 'onmessage');
  Object.defineProperty(MessagePort.prototype, 'onmessage', { get: onmsg.get, set(v) { onmsg.set.call(this, v); startPort(this); }, configurable: true, enumerable: true });
  const portPrototype = MessagePort.prototype;
  function newPort() {
    const p = Object.create(portPrototype);
    weakPut(slots, p, { __proto__: null, port: true, entangled: null, queue: [], started: false, closed: false, detached: false, scheduled: false, onClose: null, forward: null });
    return p;
  }
  C.isPort = value => weakGet(slots, value)?.port === true;
  C.portDetached = port => !!slot(port).detached;
  C.movePort = port => {
    const old = slot(port), copy = newPort(), state = slot(copy);
    state.entangled = old.entangled;
    if (state.entangled) slot(state.entangled).entangled = copy;
    state.queue = old.queue;
    state.closed = old.closed;
    old.queue = [];
    old.entangled = null;
    old.closed = old.detached = true;
    return copy;
  };
  function enqueuePeer(port, packet) {
    const target = slot(port).entangled;
    if (!target) return;
    append(slot(target).queue, packet);
    if (slot(target).started) flush(target);
  }
  // A realm bridge relays the serialized graph unchanged. Only the receiving
  // event materializes its objects; event.ports lists MessagePorts exclusively.
  C.enqueuePeer = enqueuePeer;
  C.forwardPort = (port, forward, onClose) => {
    const st = slot(port);
    if (onClose) st.onClose = onClose;
    st.forward = forward;
    st.started = true;
    flush(port);
  };
  function flush(port) {
    const st = slot(port);
    if (st.scheduled) return;
    if (!st.queue.length) {
      // Finish forwarding messages queued before close(), even if the
      // endpoint moved to another document before the first task ran.
      if (!st.entangled && st.onClose) {
        const close = st.onClose;
        st.onClose = null;
        task(close);
      }
      return;
    }
    st.scheduled = true;
    // One task per message: microtasks queued by a handler (promise
    // reactions installing the next handler) run before the next message.
    task(() => {
      st.scheduled = false;
      if (!st.queue.length || !st.started) return;
      const packet = shift(st.queue);
      if (st.forward) st.forward(packet);
      else {
        let data;
        try { data = C.deserialize(packet.d, packet.ports); }
        catch (_) { emitError(port); flush(port); return; }
        emit(port, 'message', { __proto__: null, data, ports: packet.ports, origin: '' });
      }
      flush(port);
    });
  }
  class MessageChannel {
    constructor() {
      const a = newPort(), b = newPort();
      slot(a).entangled = b; slot(b).entangled = a;
      weakPut(slots, this, { __proto__: null, a, b });
    }
    get port1() { return slot(this).a; }
    get port2() { return slot(this).b; }
  }
  C.newChannel = () => new MessageChannel();
  tag(MessageChannel, 'MessageChannel');
  define('MessagePort', MessagePort);
  define('MessageChannel', MessageChannel);

  // ------------------------------------------------------- window.postMessage
  hidden(g, 'postMessage', function postMessage(message, targetOrigin, transfer) {
    // Called by another realm of this agent (a same-origin frame)?
    const foreign = N.incumbentWindow() !== g;
    const options = targetOrigin && typeof targetOrigin === 'object' ? targetOrigin : undefined;
    if (options) targetOrigin = options.targetOrigin;
    targetOrigin = targetOrigin === undefined ? '/' : String(targetOrigin);
    const list = C.windowMessageTransfer(options, transfer);
    if (targetOrigin !== '*' && targetOrigin !== '/') {
      let u;
      try { u = new URL(targetOrigin); } catch (e) { throw domError(`Failed to execute 'postMessage' on 'Window': Invalid target origin '${targetOrigin}' in a call to 'postMessage'.`, 'SyntaxError'); }
      if (!foreign && u.origin !== origin()) return;
    }
    if (foreign) {
      // Posted from the calling realm, like through its WindowProxy of
      // this window; a clone failure is this window's DOMException.
      try {
        return N.postFromIncumbent(message, targetOrigin, list);
      } catch (e) {
        if (e && e.name === 'DataCloneError' && !(e instanceof g.DOMException)) throw domError(e.message, 'DataCloneError');
        throw e;
      }
    }
    const { data, ports } = cloneWithPorts(message, list);
    task(() => emit(g, 'message', { __proto__: null, data, origin: origin(), source: g, ports }));
  });

  // ------------------------------------------------------- BroadcastChannel
  const channels = new Set();
  // Deliver a broadcast (a serialized message) to this realm's channels of
  // that name, in creation order, each as its own task.
  function broadcastLocal(name, d, sender) {
    setForEach(channels, (c) => {
      const st = slot(c);
      if (c === sender || st.closed || st.name !== name) return;
      task(() => {
        if (st.closed) return;
        let data, failed = false;
        try { data = C.deserialize(d, []); } catch (e) { failed = true; }
        if (failed) { emitError(c, { __proto__: null, origin: origin() }); return; }
        const event = N.trustEvent(new MessageEventC('message', { __proto__: null, data, origin: origin() }));
        // MessageEventInit defaults undefined to null. The broadcast
        // algorithm initializes data with the deserialized value itself.
        if (data === undefined) defineSlot(event, 'data', { __proto__: null, value: data, configurable: true, enumerable: true });
        dispatchEvent(c, event);
      });
    });
  }
  // Relay a broadcast to the other realms: dedicated workers created here
  // (except the one it came from) and, when `up`, this worker's owner.
  function broadcastRelay(name, d, fromId, up) {
    const info = N.workerInfo();
    // A worker that has called close() sends nothing.
    if (info && info.closing) return;
    // Aliases of one shared worker (one object per connection) count once.
    const fromKey = fromId === null || !mapGet(workerObjects, fromId) ? null : slot(mapGet(workerObjects, fromId)).key;
    const sent = new Set();
    mapForEach(workerObjects, (w, id) => {
      const st = slot(w);
      if (id === fromId || st.terminated) return;
      if (st.key !== undefined) {
        if (st.key === fromKey || setHas(sent, st.key)) return;
        setAdd(sent, st.key);
      } else if (!st.dedicated) return;
      send(id, { t: 'bc', name, d });
    });
    if (up && info) N.workerPost(C.encodeRecord({ t: 'bc', name, d }));
  }
  // From a child worker: deliver here, then on to the others.
  C.broadcastFromChild = (id, m) => { broadcastLocal(m.name, m.d, null); broadcastRelay(m.name, m.d, id, true); };
  // From this worker's owner: deliver here and to the children.
  C.broadcastFromOwner = (m) => { broadcastLocal(m.name, m.d, null); broadcastRelay(m.name, m.d, null, false); };
  class BroadcastChannel extends g.EventTarget {
    constructor(name) {
      super();
      if (arguments.length < 1) throw new TypeError("Failed to construct 'BroadcastChannel': 1 argument required, but only 0 present.");
      weakPut(slots, this, { __proto__: null, name: String(name), closed: false });
      setAdd(channels, this);
    }
    get name() { return slot(this).name; }
    postMessage(message) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'postMessage' on 'BroadcastChannel': 1 argument required, but only 0 present.");
      if (slot(this).closed) throw domError("Failed to execute 'postMessage' on 'BroadcastChannel': Channel is closed", 'InvalidStateError');
      const name = slot(this).name;
      const { d } = C.pack(message);
      broadcastLocal(name, d, this);
      // Other agents: this realm's dedicated workers and, from a worker,
      // its owner (and through it the owner's other workers).
      broadcastRelay(name, d, null, true);
    }
    close() { slot(this).closed = true; setDelete(channels, this); }
  }
  tag(BroadcastChannel, 'BroadcastChannel');
  N.installHandlers(BroadcastChannel.prototype, ['message', 'messageerror']);
  define('BroadcastChannel', BroadcastChannel);

  // ---------------------------------------------------------------- workers
  // Each worker runs in its own realm (see workers.rs): messages are
  // structured clones serialized to JSON; MessagePorts are bridged by id.
  const workerObjects = new Map();
  const workerBridges = new Map();
  let nextWorkerBridge = 0;
  const send = (id, msg) => N.workerSend(id, C.encodeRecord(msg));
  function bridgeTo(id, port, b) {
    mapSet(workerBridges, b, port);
    C.forwardPort(port, packet => send(id, { t: 'port', b, ...workerPacket(id, packet) }));
  }
  function workerPacket(id, packet) {
    const ports = [];
    for (let i = 0; i < packet.ports.length; i++) {
      const b = 'o' + nextWorkerBridge++;
      bridgeTo(id, packet.ports[i], b);
      append(ports, b);
    }
    return { d: packet.d, ports };
  }
  function incomingWorkerPorts(id, bridges) {
    const ports = [];
    for (let i = 0; bridges && i < bridges.length; i++) {
      const ch = new MessageChannel();
      bridgeTo(id, slot(ch).b, bridges[i]);
      append(ports, slot(ch).a);
    }
    return ports;
  }
  function baseURL() { return (g.document && g.document.baseURI) || g.location.href; }
  N.registerProto('__worker_deliver', function deliver(id, text) {
    let m;
    try { m = C.decodeRecord(text); } catch (e) { return; }
    if (m.t === 'port') {
      const p = mapGet(workerBridges, m.b);
      if (p) {
        const ports = incomingWorkerPorts(id, m.ports);
        C.enqueuePeer(p, { d: m.d, ports });
      }
      return;
    }
    if (m.t === 'bc') { C.broadcastFromChild(id, m); return; }
    const w = mapGet(workerObjects, id);
    if (!w || slot(w).terminated) return;
    if (m.t === 'error') {
      // A worker that failed to load (fetch, MIME type, parse, link) gets a
      // plain event; an exception thrown by running it is an ErrorEvent.
      const ev = m.plain ? new g.Event('error') : new g.ErrorEvent('error', { message: m.message, filename: m.filename, cancelable: true });
      dispatchEvent(w, N.trustEvent(ev));
      return;
    }
    if (m.t === 'msg') {
      let data;
      const ports = incomingWorkerPorts(id, m.ports);
      try { data = C.deserialize(m.d, ports); } catch (e) { emitError(w, {}); return; }
      emit(w, 'message', { __proto__: null, data, ports });
    }
  });
  // WorkerOptions (and SharedWorkerOptions): a dictionary, with its
  // enumerations checked.
  function workerOptions(options, iface, shared) {
    if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function') {
      throw new TypeError(`Failed to construct '${iface}': The provided value is not of type '${shared ? 'SharedWorkerOptions' : 'WorkerOptions'}'.`);
    }
    options = options || {};
    const name = options.name === undefined ? '' : String(options.name);
    const type = options.type === undefined ? 'classic' : String(options.type);
    if (type !== 'classic' && type !== 'module') throw new TypeError(`Failed to construct '${iface}': The provided value '${type}' is not a valid enum value of type WorkerType.`);
    const credentials = options.credentials === undefined ? 'same-origin' : String(options.credentials);
    if (credentials !== 'omit' && credentials !== 'same-origin' && credentials !== 'include') throw new TypeError(`Failed to construct '${iface}': The provided value '${credentials}' is not a valid enum value of type RequestCredentials.`);
    const extendedLifetime = shared ? !!options.extendedLifetime : false;
    return { name, type, credentials, extendedLifetime };
  }
  class Worker extends g.EventTarget {
    constructor(url, options) {
      super();
      if (arguments.length < 1) throw new TypeError("Failed to construct 'Worker': 1 argument required, but only 0 present.");
      const urlString = String(url);
      const o = workerOptions(options, 'Worker', false);
      let u;
      try { u = new URL(urlString, baseURL()); } catch (e) { throw domError(`Failed to construct 'Worker': The URL '${url}' is invalid.`, 'SyntaxError'); }
      const id = N.workerStart(u.href, o.name, null, o.type === 'module');
      weakPut(slots, this, { __proto__: null, id, terminated: false, key: undefined, dedicated: true });
      mapSet(workerObjects, id, this);
    }
    postMessage(message, transfer) {
      const st = slot(this);
      if (st.terminated) return;
      send(st.id, { t: 'msg', ...workerPacket(st.id, C.pack(message, transfer)) });
    }
    terminate() {
      const st = slot(this);
      if (st.terminated) return;
      st.terminated = true;
      mapDelete(workerObjects, st.id);
      N.workerTerminate(st.id);
    }
  }
  // (The options are optional: the interface object's length is 1.)
  Object.defineProperty(Worker, 'length', { value: 1, configurable: true });
  tag(Worker, 'Worker');
  N.installHandlers(Worker.prototype, ['message', 'messageerror', 'error']);
  define('Worker', Worker);
  class SharedWorker extends g.EventTarget {
    constructor(url, options) {
      super();
      if (arguments.length < 1) throw new TypeError("Failed to construct 'SharedWorker': 1 argument required, but only 0 present.");
      const urlString = String(url);
      // (DOMString or SharedWorkerOptions): an object is the dictionary,
      // anything else is the name.
      if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function') options = { name: String(options) };
      const o = workerOptions(options, 'SharedWorker', true);
      let u;
      try { u = new URL(urlString, baseURL()).href; } catch (e) { throw domError(`Failed to construct 'SharedWorker': The URL '${url}' is invalid.`, 'SyntaxError'); }
      const key = u + '\n' + o.name + '\u0001' + [o.type, o.credentials, o.extendedLifetime].join(',');
      const id = N.workerStart(u, o.name, key, o.type === 'module');
      const ch = new MessageChannel();
      weakPut(slots, this, { __proto__: null, port: undefined, client: slot(ch).a, id, terminated: false, key, dedicated: false });
      mapSet(workerObjects, id, this);
      const b = 'o' + nextWorkerBridge++;
      bridgeTo(id, slot(ch).b, b);
      send(id, { t: 'connect', b });
    }
    get port() { return slot(this).client; }
  }
  Object.defineProperty(SharedWorker, 'length', { value: 1, configurable: true });
  tag(SharedWorker, 'SharedWorker');
  N.installHandlers(SharedWorker.prototype, ['error']);
  define('SharedWorker', SharedWorker);

  // Worklets (CSS paint / audio): module graphs are fetched (with the
  // document's Content Security Policy) but there is no rendering pipeline
  // to call them.
  class Worklet {
    constructor() { ILLEGAL(); }
    addModule(url) {
      let href;
      try { href = new URL(String(url), document.baseURI).href; } catch (e) { return Promise.reject(domError(`The URL '${url}' is invalid.`, 'SyntaxError')); }
      const src = N.workletLoad(href, 'paint');
      // Settled in a later task, as after an asynchronous fetch (the
      // requests' Resource Timing entries are delivered by then).
      return new Promise((resolve, reject) => setTimeout(() => (src === null ? reject(domError('Unable to load a worklet\'s module.', 'AbortError')) : resolve()), 0));
    }
  }
  tag(Worklet, 'Worklet');
  define('Worklet', Worklet);
  if (g.CSS) for (const k of ['paintWorklet', 'layoutWorklet', 'animationWorklet']) hidden(g.CSS, k, Object.create(Worklet.prototype));
  // Every interface the clone code tells apart exists now.
  C.init();
})();
