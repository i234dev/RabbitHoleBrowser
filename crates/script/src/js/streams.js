// WHATWG Streams (https://streams.spec.whatwg.org/): ReadableStream (default
// and byte sources, readers, tee, pipeTo/pipeThrough, async iteration,
// from), WritableStream, TransformStream, queuing strategies; plus
// TextEncoderStream / TextDecoderStream and CompressionStream /
// DecompressionStream (deflate, deflate-raw, gzip).
(function () {
  'use strict';
  // Internal state keys shared by the realms of the agent (see agentSymbol).
  const agentSymbol = (name) => (globalThis.__rhNative && globalThis.__rhNative.agentSymbol) ? globalThis.__rhNative.agentSymbol(name) : Symbol(name);
  const g = globalThis;
  const define = (name, value) => Object.defineProperty(g, name, { value, writable: true, configurable: true });
  const hidden = (o, k, v) => Object.defineProperty(o, k, { value: v, writable: true, configurable: true });
  const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const S = agentSymbol('streams.stream');
  const transferBuffer = ArrayBuffer.prototype.transfer;
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const queueTask = (f) => Promise.resolve().then(f);
  const isAbort = (signal) => signal && signal.aborted;
  // A rejected promise that is already marked as handled.
  const rejectedHandled = (e) => { let rej; const p = new Promise((_, r) => { rej = r; }); p.catch(() => {}); rej(e); return p; };

  // ------------------------------------------------------ queuing strategies
  const hasSlot = (o) => o !== null && typeof o === 'object' && Object.prototype.hasOwnProperty.call(o, S);
  const notBranded = (name) => Promise.reject(new TypeError(`Illegal invocation: ${name} called on an object that is not of the right type`));
  class CountQueuingStrategy {
    constructor(init) { if (!init || init.highWaterMark === undefined) throw new TypeError("Failed to construct 'CountQueuingStrategy': required member highWaterMark is undefined."); hidden(this, S, +init.highWaterMark); }
    get highWaterMark() { if (!hasSlot(this)) throw new TypeError('Illegal invocation'); return this[S]; }
    get size() { if (!hasSlot(this)) throw new TypeError('Illegal invocation'); return function size() { return 1; }; }
  }
  class ByteLengthQueuingStrategy {
    constructor(init) { if (!init || init.highWaterMark === undefined) throw new TypeError("Failed to construct 'ByteLengthQueuingStrategy': required member highWaterMark is undefined."); hidden(this, S, +init.highWaterMark); }
    get highWaterMark() { if (!hasSlot(this)) throw new TypeError('Illegal invocation'); return this[S]; }
    get size() { if (!hasSlot(this)) throw new TypeError('Illegal invocation'); return function size(chunk) { return chunk.byteLength; }; }
  }
  tag(CountQueuingStrategy, 'CountQueuingStrategy');
  tag(ByteLengthQueuingStrategy, 'ByteLengthQueuingStrategy');

  // ------------------------------------------------------------ ReadableStream
  class ReadableStream {
    constructor(source = {}, strategy = {}) {
      source = source === null ? {} : source;
      hidden(this, S, { state: 'readable', reader: null, storedError: undefined, disturbed: false, controller: null });
      const type = source.type === undefined ? undefined : String(source.type);
      if (type === 'bytes') {
        const c = Object.create(ReadableByteStreamController.prototype);
        setupController(this, c, source, strategy.highWaterMark === undefined ? 0 : +strategy.highWaterMark, () => 1, true, +source.autoAllocateChunkSize || 0);
      } else if (type !== undefined) {
        throw new TypeError(`Failed to construct 'ReadableStream': The provided value '${type}' is not a valid enum value of type ReadableStreamType.`);
      } else {
        const c = Object.create(ReadableStreamDefaultController.prototype);
        const size = strategy.size || (() => 1);
        setupController(this, c, source, strategy.highWaterMark === undefined ? 1 : +strategy.highWaterMark, size, false, 0);
      }
    }
    static from(iterable) {
      const it = iterable[Symbol.asyncIterator] ? iterable[Symbol.asyncIterator]() : iterable[Symbol.iterator]();
      return new ReadableStream({
        async pull(c) { const r = await it.next(); if (r.done) c.close(); else c.enqueue(r.value); },
        async cancel(reason) { if (it.return) await it.return(reason); },
      }, { highWaterMark: 0 });
    }
    get locked() { return !!this[S].reader; }
    cancel(reason = undefined) {
      if (!hasSlot(this)) return notBranded('cancel');
      if (this[S].reader) return Promise.reject(new TypeError('Cannot cancel a locked stream'));
      return cancelStream(this, reason);
    }
    getReader(options = {}) {
      if (options != null && typeof options !== 'object' && typeof options !== 'function') {
        throw new TypeError("Failed to execute 'getReader' on 'ReadableStream': parameter 1 is not a dictionary.");
      }
      const member = options?.mode;
      const mode = member === undefined ? undefined : `${member}`;
      if (mode === 'byob') {
        if (!(this[S].controller instanceof ReadableByteStreamController)) throw new TypeError("Failed to execute 'getReader' on 'ReadableStream': Cannot get a BYOB reader for a stream that does not have a byte source.");
        return new ReadableStreamBYOBReader(this);
      }
      if (mode !== undefined) throw new TypeError(`Failed to execute 'getReader' on 'ReadableStream': The provided value '${mode}' is not a valid enum value of type ReadableStreamReaderMode.`);
      return new ReadableStreamDefaultReader(this);
    }
    pipeThrough(transform, options = {}) {
      if (this.locked) throw new TypeError('Cannot pipe a locked stream');
      if (transform.writable.locked) throw new TypeError('Cannot pipe to a locked stream');
      const p = this.pipeTo(transform.writable, options);
      p.catch(() => {});
      return transform.readable;
    }
    pipeTo(dest, options = {}) {
      if (!(dest instanceof WritableStream)) return Promise.reject(new TypeError("Failed to execute 'pipeTo' on 'ReadableStream': parameter 1 is not of type 'WritableStream'."));
      if (this.locked) return Promise.reject(new TypeError('Cannot pipe a locked stream'));
      if (dest.locked) return Promise.reject(new TypeError('Cannot pipe to a locked stream'));
      const { preventClose, preventAbort, preventCancel, signal } = options || {};
      const reader = new ReadableStreamDefaultReader(this);
      const writer = dest.getWriter();
      this[S].disturbed = true;
      return new Promise((resolve, reject) => {
        let done = false;
        const finish = (err, isErr) => {
          if (done) return;
          done = true;
          if (signal) signal.removeEventListener('abort', onAbort);
          reader.releaseLock();
          writer.releaseLock();
          if (isErr) reject(err); else resolve();
        };
        const onAbort = () => {
          const reason = signal.reason;
          const acts = [];
          if (!preventAbort) acts.push(dest[S].state === 'writable' ? writer.abort(reason) : Promise.resolve());
          if (!preventCancel) acts.push(this[S].state === 'readable' ? reader.cancel(reason) : Promise.resolve());
          Promise.all(acts).then(() => finish(reason, true), (e) => finish(e, true));
        };
        if (signal) { if (signal.aborted) { onAbort(); return; } signal.addEventListener('abort', onAbort); }
        const loop = () => {
          if (done) return;
          writer.ready.then(() => read(reader, null, true)).then(({ value, done: end }) => {
            if (done) return;
            if (end) {
              if (!preventClose) writer.close().then(() => finish(), (e) => finish(e, true));
              else finish();
              return;
            }
            writer.write(value).catch(() => {});
            loop();
          }, (e) => {
            if (done) return;
            if (!preventAbort) writer.abort(e).then(() => finish(e, true), () => finish(e, true));
            else finish(e, true);
          });
        };
        writer.closed.catch((e) => { if (!done) { if (!preventCancel) reader.cancel(e).catch(() => {}); finish(e, true); } });
        loop();
      });
    }
    tee() { return tee(this); }
    values(options = {}) { return makeAsyncIterator(this, !!(options && options.preventCancel)); }
    [Symbol.asyncIterator](options) { return this.values(options); }
  }
  tag(ReadableStream, 'ReadableStream');

  function tee(stream, cloneChunk) {
    let reader = new ReadableStreamDefaultReader(stream);
    const bytes = stream[S].controller[S].bytes;
    let canceled = [false, false], reasons = [], resolveCancel;
    const cancelPromise = new Promise((r) => { resolveCancel = r; });
    cancelPromise.catch(() => {});
    const branches = [];
    let reading = false;
    const errorBranches = (error) => {
      for (const branch of branches) errorStream(branch, error);
    };
    const fail = (error) => {
      errorBranches(error);
      resolveCancel();
    };
    const cancelSource = (error) => {
      errorBranches(error);
      resolveCancel(reader.cancel(error));
    };
    const watch = (sourceReader) => {
      sourceReader.closed.catch(error => { if (reader === sourceReader) fail(error); });
    };
    const pull = (controller) => {
      if (reading) return;
      reading = true;
      const branchReader = controller[S].stream[S].reader;
      const view = bytes ? branchReader?.[S].requests[0]?.view : undefined;
      let chunk;
      try {
        if (!!view !== (reader instanceof ReadableStreamBYOBReader)) {
          reader.releaseLock();
          reader = view ? new ReadableStreamBYOBReader(stream) : new ReadableStreamDefaultReader(stream);
          watch(reader);
        }
        // A branch can be canceled while the source fills this view.
        const sourceView = view ? new Uint8Array(view.buffer.slice(0), view.byteOffset, view.byteLength) : undefined;
        chunk = read(reader, sourceView, true);
      } catch (error) {
        cancelSource(error);
        return;
      }
      const copyIndex = view && controller === branches[1][S].controller ? 0 : 1;
      chunk.then(({ value, done }) => {
        if (done) {
          for (const branch of branches) {
            if (branch[S].state === 'readable') closeController(branch[S].controller);
          }
          resolveCancel();
          return;
        }
        if (branches.every(branch => branch[S].state !== 'readable')) return;
        let duplicate = value;
        if (!canceled[copyIndex]) {
          try {
            if (bytes) duplicate = new Uint8Array(value);
            else if (cloneChunk) duplicate = cloneChunk(value);
          } catch (error) {
            cancelSource(error);
            return;
          }
        }
        for (let i = 0; i < 2; i++) {
          const branch = branches[i];
          if (branch[S].state !== 'readable') continue;
          branch[S].controller.enqueue(i === copyIndex ? duplicate : value);
        }
        reading = false;
        // Replenish the emptiest branch once both have received the chunk.
        const next = branches.find(branch => shouldPull(branch[S].controller));
        if (next) pull(next[S].controller);
      }).catch(fail);
    };
    for (let i = 0; i < 2; i++) {
      branches.push(new ReadableStream({
        type: bytes ? 'bytes' : undefined,
        pull,
        cancel: (reason) => {
          canceled[i] = true; reasons[i] = reason;
          if (canceled[0] && canceled[1]) { const r = reader.cancel(reasons); resolveCancel(r); }
          return cancelPromise;
        },
      }));
    }
    watch(reader);
    return branches;
  }

  function makeAsyncIterator(stream, preventCancel) {
    const reader = stream.getReader();
    const it = Object.create(AsyncIteratorProto);
    hidden(it, S, { reader, preventCancel, done: false });
    return it;
  }
  const AsyncIteratorProto = Object.create(Object.getPrototypeOf(Object.getPrototypeOf((async function* () {})())), {
    next: { value: function () { const st = this[S]; if (st.done) return Promise.resolve({ value: undefined, done: true }); return st.reader.read().then((r) => { if (r.done) { st.done = true; st.reader.releaseLock(); } return r; }, (e) => { st.done = true; st.reader.releaseLock(); throw e; }); }, writable: true, configurable: true },
    return: { value: function (value) { const st = this[S]; if (st.done) return Promise.resolve({ value, done: true }); st.done = true; if (!st.preventCancel) { const p = st.reader.cancel(value); st.reader.releaseLock(); return p.then(() => ({ value, done: true })); } st.reader.releaseLock(); return Promise.resolve({ value, done: true }); }, writable: true, configurable: true },
  });

  function setupController(stream, c, source, hwm, size, bytes, autoAllocate) {
    if (Number.isNaN(hwm) || hwm < 0) throw new RangeError('highWaterMark must be a non-negative number');
    hidden(c, S, { stream, queue: [], queueSize: 0, hwm, size, started: false, closeRequested: false, pulling: false, pullAgain: false, source, bytes, autoAllocate, pendingByob: [] });
    stream[S].controller = c;
    let start;
    try { start = source.start ? source.start.call(source, c) : undefined; } catch (e) { throw e; }
    Promise.resolve(start).then(() => { c[S].started = true; callPull(c); }, (e) => errorStream(stream, e));
  }
  function desiredSize(c) {
    const st = c[S].stream[S].state;
    if (st === 'errored') return null;
    if (st === 'closed') return 0;
    return c[S].hwm - c[S].queueSize;
  }
  function shouldPull(c) {
    const s = c[S], stream = s.stream;
    if (!s.started || s.closeRequested || stream[S].state !== 'readable') return false;
    const r = stream[S].reader;
    if (r && r[S].requests.length > 0) return true;
    return desiredSize(c) > 0;
  }
  function callPull(c) {
    const s = c[S];
    if (!shouldPull(c)) return;
    if (s.pulling) { s.pullAgain = true; return; }
    s.pulling = true;
    let p;
    try { p = s.source.pull ? s.source.pull.call(s.source, c) : undefined; } catch (e) { p = Promise.reject(e); }
    Promise.resolve(p).then(() => { s.pulling = false; if (s.pullAgain) { s.pullAgain = false; callPull(c); } }, (e) => errorStream(s.stream, e));
  }
  function enqueue(c, chunk) {
    const s = c[S], stream = s.stream;
    if (s.closeRequested || stream[S].state !== 'readable') throw new TypeError('Cannot enqueue a chunk into a closed or errored stream');
    const reader = stream[S].reader;
    if (reader && reader[S].requests.length > 0) {
      if (reader instanceof ReadableStreamBYOBReader) {
        let remaining = chunk;
        while (remaining.byteLength > 0 && reader[S].requests.length > 0) {
          const rest = fillByob(reader[S].requests.shift(), remaining);
          remaining = remaining.subarray(remaining.byteLength - rest);
        }
        if (remaining.byteLength > 0) {
          s.queue.push({ chunk: remaining, size: remaining.byteLength });
          s.queueSize += remaining.byteLength;
        }
      } else reader[S].requests.shift().resolve(chunk, false);
    } else {
      let sz = 1;
      try { sz = s.bytes ? chunk.byteLength : s.size(chunk); } catch (e) { errorStream(stream, e); throw e; }
      s.queue.push({ chunk, size: sz });
      s.queueSize += sz;
    }
    callPull(c);
  }
  function fillByob(req, chunk) {
    const view = req.view;
    const src = new Uint8Array(chunk.buffer || chunk, chunk.byteOffset || 0, chunk.byteLength);
    const n = Math.min(view.byteLength, src.byteLength);
    new Uint8Array(view.buffer, view.byteOffset, n).set(src.subarray(0, n));
    const Ctor = view.constructor;
    req.resolve(new Ctor(view.buffer, view.byteOffset, n / (Ctor.BYTES_PER_ELEMENT || 1)), false);
    return src.byteLength - n;
  }
  function closeController(c) {
    const s = c[S];
    if (s.closeRequested || s.stream[S].state !== 'readable') throw new TypeError('Cannot close a closed or errored stream');
    s.closeRequested = true;
    if (s.queue.length === 0) closeStream(s.stream);
  }
  function closedView(view) {
    return new view.constructor(view.buffer, view.byteOffset, 0);
  }
  function closeStream(stream, canceled = false) {
    stream[S].state = 'closed';
    const r = stream[S].reader;
    if (!r) return;
    for (const req of r[S].requests) {
      const view = !canceled && req.view;
      req.closed = !!view;
      req.resolve(view ? closedView(view) : undefined, true);
    }
    r[S].requests = [];
    r[S].resolveClosed();
  }
  function errorStream(stream, e) {
    if (stream[S].state !== 'readable') return;
    stream[S].state = 'errored';
    stream[S].storedError = e;
    const c = stream[S].controller;
    if (c) { c[S].queue = []; c[S].queueSize = 0; }
    const r = stream[S].reader;
    if (!r) return;
    for (const req of r[S].requests) req.reject(e);
    r[S].requests = [];
    r[S].rejectClosed(e);
  }
  function cancelStream(stream, reason) {
    stream[S].disturbed = true;
    if (stream[S].state === 'closed') return Promise.resolve();
    if (stream[S].state === 'errored') return Promise.reject(stream[S].storedError);
    closeStream(stream, true);
    const c = stream[S].controller;
    c[S].queue = []; c[S].queueSize = 0;
    let p;
    try { p = c[S].source.cancel ? c[S].source.cancel.call(c[S].source, reason) : undefined; } catch (e) { return Promise.reject(e); }
    return Promise.resolve(p).then(() => undefined);
  }

  class ReadableStreamDefaultController {
    constructor() { ILLEGAL(); }
    get desiredSize() { return desiredSize(this); }
    close() { closeController(this); }
    enqueue(chunk = undefined) { enqueue(this, chunk); }
    error(e = undefined) { errorStream(this[S].stream, e); }
  }
  tag(ReadableStreamDefaultController, 'ReadableStreamDefaultController');
  class ReadableByteStreamController {
    constructor() { ILLEGAL(); }
    get byobRequest() {
      const r = this[S].stream[S].reader;
      if (!(r instanceof ReadableStreamBYOBReader) || !r[S].requests.length) return null;
      const req = r[S].requests[0];
      const ctrl = this;
      const b = Object.create(ReadableStreamBYOBRequest.prototype);
      hidden(b, S, { req, ctrl });
      return b;
    }
    get desiredSize() { return desiredSize(this); }
    close() { closeController(this); }
    enqueue(chunk = undefined) {
      if (!ArrayBuffer.isView(chunk)) throw new TypeError("Failed to execute 'enqueue' on 'ReadableByteStreamController': parameter 1 is not of type 'ArrayBufferView'.");
      const { buffer, byteOffset, byteLength } = chunk;
      if (!byteLength) throw new TypeError('Cannot enqueue an empty byte stream chunk');
      const state = this[S];
      if (state.closeRequested || state.stream[S].state !== 'readable') throw new TypeError('Cannot enqueue a chunk into a closed or errored stream');
      enqueue(this, new Uint8Array(transferBuffer.call(buffer), byteOffset, byteLength));
    }
    error(e = undefined) { errorStream(this[S].stream, e); }
  }
  tag(ReadableByteStreamController, 'ReadableByteStreamController');
  class ReadableStreamBYOBRequest {
    constructor() { ILLEGAL(); }
    get view() { return this[S].req.view; }
    respond(bytesWritten) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'respond' on 'ReadableStreamBYOBRequest': 1 argument required, but only 0 present.");
      const { req, ctrl } = this[S];
      if (req.closed && bytesWritten === 0) {
        req.closed = false;
        return;
      }
      const r = ctrl[S].stream[S].reader;
      if (r?.[S].requests[0] !== req) throw new TypeError('BYOB request is no longer active');
      r[S].requests.shift();
      const v = req.view;
      const Ctor = v.constructor;
      req.resolve(new Ctor(v.buffer, v.byteOffset, bytesWritten / (Ctor.BYTES_PER_ELEMENT || 1)), false);
    }
    respondWithNewView(view) {
      if (arguments.length < 1 || !ArrayBuffer.isView(view)) throw new TypeError("Failed to execute 'respondWithNewView' on 'ReadableStreamBYOBRequest': parameter 1 is not of type 'ArrayBufferView'.");
      const { req, ctrl } = this[S];
      ctrl[S].stream[S].reader[S].requests.shift();
      req.resolve(view, false);
    }
  }
  tag(ReadableStreamBYOBRequest, 'ReadableStreamBYOBRequest');

  class ReaderBase {
    get closed() { if (!hasSlot(this)) return notBranded('closed'); return this[S].closed; }
    cancel(reason = undefined) { if (!hasSlot(this)) return notBranded('cancel'); if (!this[S].stream) return Promise.reject(new TypeError('This readable stream reader has been released and cannot be used to cancel its previous owner stream')); return cancelStream(this[S].stream, reason); }
    releaseLock() {
      const st = this[S];
      if (!st.stream) return;
      const e = new TypeError('Reader was released');
      for (const req of st.requests) req.reject(e);
      st.requests = [];
      if (st.stream[S].state === 'readable') st.rejectClosed(e);
      else st.closed = rejectedHandled(e);
      st.stream[S].reader = null;
      st.stream = null;
    }
  }
  function initReader(r, stream) {
    if (stream[S].reader) throw new TypeError('ReadableStreamDefaultReader constructor can only accept readable streams that are not yet locked to a reader');
    const st = { stream, requests: [] };
    st.closed = new Promise((res, rej) => { st.resolveClosed = res; st.rejectClosed = rej; });
    st.closed.catch(() => {});
    hidden(r, S, st);
    stream[S].reader = r;
    if (stream[S].state === 'closed') st.resolveClosed();
    if (stream[S].state === 'errored') st.rejectClosed(stream[S].storedError);
  }
  const readResult = (value, done) => ({ value, done });
  // Internal algorithms consume chunks without resolving a promise with a
  // public result dictionary that can inherit a page-defined `then`.
  const internalReadResult = (value, done) => ({ __proto__: null, value, done });
  function read(r, view, internal = false) {
    const result = internal ? internalReadResult : readResult;
    const st = r[S];
    if (!st.stream) return Promise.reject(new TypeError('This readable stream reader has been released and cannot be used to read from its previous owner stream'));
    const stream = st.stream;
    stream[S].disturbed = true;
    if (stream[S].state === 'closed') return Promise.resolve(result(view ? closedView(view) : undefined, true));
    if (stream[S].state === 'errored') return Promise.reject(stream[S].storedError);
    const c = stream[S].controller;
    if (c[S].queue.length > 0) {
      const item = c[S].queue[0];
      let value;
      if (view) {
        const left = new Promise((resolve) => {
          const rest = fillByob({ view, resolve: (value, done) => resolve(result(value, done)) }, item.chunk);
          const consumed = item.size - rest;
          if (rest > 0) {
            item.chunk = item.chunk.subarray(consumed);
            item.size = rest;
          } else {
            c[S].queue.shift();
          }
          c[S].queueSize -= consumed;
        });
        if (c[S].closeRequested && c[S].queue.length === 0) closeStream(stream); else callPull(c);
        return left;
      }
      c[S].queue.shift();
      c[S].queueSize -= item.size;
      value = item.chunk;
      if (c[S].closeRequested && c[S].queue.length === 0) closeStream(stream); else callPull(c);
      return Promise.resolve(result(value, false));
    }
    return new Promise((resolve, reject) => {
      st.requests.push({ resolve: (value, done) => resolve(result(value, done)), reject, view });
      callPull(c);
    });
  }
  class ReadableStreamDefaultReader extends ReaderBase {
    constructor(stream) {
      super();
      if (!(stream instanceof ReadableStream)) throw new TypeError("Failed to construct 'ReadableStreamDefaultReader': parameter 1 is not of type 'ReadableStream'.");
      initReader(this, stream);
    }
    read() { if (!hasSlot(this)) return notBranded('read'); return read(this, null); }
  }
  tag(ReadableStreamDefaultReader, 'ReadableStreamDefaultReader');
  class ReadableStreamBYOBReader extends ReaderBase {
    constructor(stream) {
      super();
      if (!(stream instanceof ReadableStream) || !(stream[S].controller instanceof ReadableByteStreamController)) throw new TypeError("Failed to construct 'ReadableStreamBYOBReader': Cannot construct a ReadableStreamBYOBReader for a stream not constructed with a byte source.");
      initReader(this, stream);
    }
    read(view, options = undefined) {
      if (!hasSlot(this)) return notBranded('read');
      if (!ArrayBuffer.isView(view) || view.byteLength === 0) return Promise.reject(new TypeError("Failed to execute 'read' on 'ReadableStreamBYOBReader': This readable stream reader cannot read into an empty view."));
      void options;
      return read(this, view);
    }
  }
  tag(ReadableStreamBYOBReader, 'ReadableStreamBYOBReader');
  // The base class is an implementation detail.
  for (const C of [ReadableStreamDefaultReader, ReadableStreamBYOBReader]) {
    for (const k of ['closed', 'cancel', 'releaseLock']) Object.defineProperty(C.prototype, k, Object.getOwnPropertyDescriptor(ReaderBase.prototype, k));
    Object.setPrototypeOf(C.prototype, Object.prototype);
  }

  // ------------------------------------------------------------ WritableStream
  class WritableStream {
    constructor(sink = {}, strategy = {}) {
      sink = sink === null ? {} : sink;
      if (sink.type !== undefined) throw new RangeError("Failed to construct 'WritableStream': Invalid type is specified");
      hidden(this, S, { state: 'writable', writer: null, storedError: undefined, queue: [], inFlight: false, closeRequested: false, sink, hwm: strategy.highWaterMark === undefined ? 1 : +strategy.highWaterMark, size: strategy.size || (() => 1), queueSize: 0, started: false });
      const c = Object.create(WritableStreamDefaultController.prototype);
      const ac = new AbortController();
      hidden(c, S, { stream: this, abort: ac });
      this[S].controller = c;
      let start;
      start = sink.start ? sink.start.call(sink, c) : undefined;
      Promise.resolve(start).then(() => { this[S].started = true; advance(this); }, (e) => wsError(this, e));
    }
    get locked() { return !!this[S].writer; }
    abort(reason = undefined) { if (!hasSlot(this)) return notBranded('abort'); if (this.locked) return Promise.reject(new TypeError('Cannot abort a locked stream')); return wsAbort(this, reason); }
    close() { if (!hasSlot(this)) return notBranded('close'); if (this.locked) return Promise.reject(new TypeError('Cannot close a locked stream')); return wsClose(this); }
    getWriter() { return new WritableStreamDefaultWriter(this); }
  }
  tag(WritableStream, 'WritableStream');
  function wsDesired(ws) { const s = ws[S]; return s.state === 'errored' || s.state === 'erroring' ? null : s.state === 'closed' ? 0 : s.hwm - s.queueSize; }
  function updateReady(ws) {
    const w = ws[S].writer;
    if (!w) return;
    const d = wsDesired(ws);
    if (d !== null && d <= 0 && !w[S].backpressure) { w[S].backpressure = true; w[S].ready = new Promise((r) => { w[S].resolveReady = r; }); }
    else if ((d === null || d > 0) && w[S].backpressure) { w[S].backpressure = false; w[S].resolveReady(); }
  }
  function advance(ws) {
    const s = ws[S];
    if (!s.started || s.inFlight || s.state !== 'writable' && s.state !== 'erroring') return;
    if (s.state === 'erroring') { finishErroring(ws); return; }
    if (s.queue.length === 0) {
      if (s.closeRequested && !s.closing) {
        s.closing = true;
        s.inFlight = true;
        Promise.resolve().then(() => (s.sink.close ? s.sink.close.call(s.sink) : undefined)).then(() => {
          s.inFlight = false; s.state = 'closed';
          s.closeResolve();
          if (s.writer) s.writer[S].resolveClosed();
        }, (e) => { s.inFlight = false; wsError(ws, e); s.closeReject(e); });
      }
      return;
    }
    const { chunk, resolve, reject, size } = s.queue.shift();
    s.inFlight = true;
    Promise.resolve().then(() => (s.sink.write ? s.sink.write.call(s.sink, chunk, s.controller) : undefined)).then(() => {
      s.inFlight = false;
      s.queueSize -= size;
      resolve();
      updateReady(ws);
      advance(ws);
    }, (e) => { s.inFlight = false; reject(e); wsError(ws, e); });
  }
  function wsError(ws, e) {
    const s = ws[S];
    if (s.state === 'errored' || s.state === 'closed') return;
    s.state = 'errored';
    s.storedError = e;
    for (const q of s.queue) q.reject(e);
    s.queue = [];
    if (s.closeReject && !s.closing) s.closeReject(e);
    const w = s.writer;
    if (w) { w[S].rejectClosed(e); if (!w[S].backpressure) { w[S].ready = rejectedHandled(e); } else w[S].resolveReady(); }
  }
  function finishErroring(ws) { wsError(ws, ws[S].pendingAbortReason); }
  function wsAbort(ws, reason) {
    const s = ws[S];
    if (s.state === 'closed' || s.state === 'errored') return Promise.resolve();
    s.controller[S].abort.abort(reason);
    s.pendingAbortReason = reason;
    const p = Promise.resolve().then(() => (s.sink.abort ? s.sink.abort.call(s.sink, reason) : undefined));
    wsError(ws, reason);
    return p.then(() => undefined);
  }
  function wsClose(ws) {
    const s = ws[S];
    if (s.state === 'closed' || s.state === 'errored' || s.closeRequested) return Promise.reject(new TypeError('Cannot close a stream that is already closed or is closing'));
    s.closeRequested = true;
    const p = new Promise((res, rej) => { s.closeResolve = res; s.closeReject = rej; });
    advance(ws);
    return p;
  }
  class WritableStreamDefaultController {
    constructor() { ILLEGAL(); }
    get signal() { return this[S].abort.signal; }
    error(e = undefined) { wsError(this[S].stream, e); }
  }
  tag(WritableStreamDefaultController, 'WritableStreamDefaultController');
  class WritableStreamDefaultWriter {
    constructor(stream) {
      if (!(stream instanceof WritableStream)) throw new TypeError("Failed to construct 'WritableStreamDefaultWriter': parameter 1 is not of type 'WritableStream'.");
      if (stream[S].writer) throw new TypeError('This stream has already been locked for exclusive writing by another writer');
      const st = { stream, backpressure: false, ready: Promise.resolve() };
      st.closed = new Promise((res, rej) => { st.resolveClosed = res; st.rejectClosed = rej; });
      st.closed.catch(() => {});
      hidden(this, S, st);
      stream[S].writer = this;
      if (stream[S].state === 'closed') st.resolveClosed();
      if (stream[S].state === 'errored') { st.rejectClosed(stream[S].storedError); st.ready = rejectedHandled(stream[S].storedError); }
      updateReady(stream);
    }
    get closed() { if (!hasSlot(this)) return notBranded('closed'); return this[S].closed; }
    get ready() { if (!hasSlot(this)) return notBranded('ready'); return this[S].ready; }
    get desiredSize() { if (!this[S].stream) throw new TypeError('This writable stream writer has been released and cannot be used to get the desired size'); return wsDesired(this[S].stream); }
    abort(reason = undefined) { if (!hasSlot(this)) return notBranded('abort'); if (!this[S].stream) return Promise.reject(new TypeError('released writer')); return wsAbort(this[S].stream, reason); }
    close() { if (!hasSlot(this)) return notBranded('close'); if (!this[S].stream) return Promise.reject(new TypeError('released writer')); return wsClose(this[S].stream); }
    releaseLock() {
      const st = this[S];
      if (!st.stream) return;
      const e = new TypeError('Writer was released');
      st.rejectClosed(e);
      st.closed = rejectedHandled(e);
      st.stream[S].writer = null;
      st.stream = null;
    }
    write(chunk = undefined) {
      if (!hasSlot(this)) return notBranded('write');
      const ws = this[S].stream;
      if (!ws) return Promise.reject(new TypeError('This writable stream writer has been released and cannot be used to write to its previous owner stream'));
      const s = ws[S];
      if (s.state === 'errored') return Promise.reject(s.storedError);
      if (s.closeRequested || s.state === 'closed') return Promise.reject(new TypeError('Cannot write to a closing or closed stream'));
      let size = 1;
      try { size = s.size(chunk); } catch (e) { wsError(ws, e); return Promise.reject(e); }
      const p = new Promise((resolve, reject) => s.queue.push({ chunk, resolve, reject, size }));
      s.queueSize += size;
      updateReady(ws);
      advance(ws);
      return p;
    }
  }
  tag(WritableStreamDefaultWriter, 'WritableStreamDefaultWriter');

  // ----------------------------------------------------------- TransformStream
  class TransformStream {
    constructor(transformer = {}, writableStrategy = {}, readableStrategy = {}) {
      transformer = transformer === null ? {} : transformer;
      if (transformer.readableType !== undefined) throw new RangeError("Failed to construct 'TransformStream': Invalid readableType is specified");
      if (transformer.writableType !== undefined) throw new RangeError("Failed to construct 'TransformStream': Invalid writableType is specified");
      const c = Object.create(TransformStreamDefaultController.prototype);
      let readableController;
      let startResolve;
      const started = new Promise((r) => { startResolve = r; });
      const readable = new ReadableStream({
        start(rc) { readableController = rc; },
        pull() { return undefined; },
        cancel(reason) { if (transformer.cancel) return transformer.cancel.call(transformer, reason); return undefined; },
      }, readableStrategy.highWaterMark === undefined ? { highWaterMark: 0 } : readableStrategy);
      hidden(c, S, { readable: () => readableController, ts: this });
      const failReadable = (e) => { try { readableController.error(e); } catch (err) { /* already closed or errored */ } };
      const writable = new WritableStream({
        start() { return started; },
        // A failing transform or flush errors the readable side too
        // (TransformStreamError), rejecting pending reads.
        write(chunk) {
          if (!transformer.transform) { c.enqueue(chunk); return undefined; }
          let r;
          try { r = transformer.transform.call(transformer, chunk, c); } catch (e) { failReadable(e); throw e; }
          return r !== null && typeof r === 'object' && typeof r.then === 'function' ? Promise.resolve(r).catch((e) => { failReadable(e); throw e; }) : r;
        },
        close() {
          let r;
          try { r = transformer.flush ? transformer.flush.call(transformer, c) : undefined; } catch (e) { failReadable(e); throw e; }
          return Promise.resolve(r).then(() => { try { readableController.close(); } catch (e) {} }, (e) => { failReadable(e); throw e; });
        },
        abort(reason) { readableController.error(reason); if (transformer.cancel) return transformer.cancel.call(transformer, reason); return undefined; },
      }, writableStrategy);
      hidden(this, S, { readable, writable, controller: c });
      const start = transformer.start ? transformer.start.call(transformer, c) : undefined;
      Promise.resolve(start).then(() => startResolve(), (e) => { readableController.error(e); startResolve(); });
    }
    get readable() { return this[S].readable; }
    get writable() { return this[S].writable; }
  }
  tag(TransformStream, 'TransformStream');
  class TransformStreamDefaultController {
    constructor() { ILLEGAL(); }
    get desiredSize() { return this[S].readable().desiredSize; }
    enqueue(chunk = undefined) { this[S].readable().enqueue(chunk); }
    error(e = undefined) { this[S].readable().error(e); wsError(this[S].ts[S].writable, e); }
    terminate() { try { this[S].readable().close(); } catch (e) {} wsError(this[S].ts[S].writable, new TypeError('The transform stream has been terminated')); }
  }
  tag(TransformStreamDefaultController, 'TransformStreamDefaultController');

  // ------------------------------------------------------- encoding streams
  class TextEncoderStream {
    constructor() {
      const enc = new g.TextEncoder();
      let pending = '';
      const ts = new TransformStream({
        transform(chunk, c) {
          let s = pending + String(chunk);
          pending = '';
          const last = s.charCodeAt(s.length - 1);
          if (last >= 0xd800 && last <= 0xdbff) { pending = s.slice(-1); s = s.slice(0, -1); }
          if (s) c.enqueue(enc.encode(s));
        },
        flush(c) { if (pending) c.enqueue(new Uint8Array([0xef, 0xbf, 0xbd])); },
      });
      hidden(this, S, ts);
    }
    get encoding() { return 'utf-8'; }
    get readable() { return this[S].readable; }
    get writable() { return this[S].writable; }
  }
  tag(TextEncoderStream, 'TextEncoderStream');
  class TextDecoderStream {
    constructor(label = 'utf-8', options = {}) {
      const dec = new g.TextDecoder(label, options);
      const ts = new TransformStream({
        transform(chunk, c) { const s = dec.decode(chunk, { stream: true }); if (s) c.enqueue(s); },
        flush(c) { const s = dec.decode(); if (s) c.enqueue(s); },
      });
      hidden(this, S, { ts, dec });
    }
    get encoding() { return this[S].dec.encoding; }
    get fatal() { return this[S].dec.fatal; }
    get ignoreBOM() { return this[S].dec.ignoreBOM; }
    get readable() { return this[S].ts.readable; }
    get writable() { return this[S].ts.writable; }
  }
  tag(TextDecoderStream, 'TextDecoderStream');

  // ------------------------------------------------- compression streams
  // Compression and decompression run natively and incrementally: each
  // written chunk yields the output available so far (DEFLATE, zlib,
  // gzip, Brotli). Errors (invalid, truncated or trailing data) error the
  // stream after the output decoded before them.
  const N = g.__rhNative;
  const FORMATS = ['deflate', 'deflate-raw', 'gzip', 'brotli'];
  const toBytes = (chunk) => {
    if (chunk instanceof ArrayBuffer) return new Uint8Array(chunk);
    if (ArrayBuffer.isView(chunk)) return new Uint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength);
    if (g.SharedArrayBuffer && chunk instanceof g.SharedArrayBuffer) throw new TypeError('The provided value is a SharedArrayBuffer.');
    throw new TypeError('The provided value is not of type \'(ArrayBuffer or ArrayBufferView)\'');
  };
  function codecStream(self, iface, format, compress) {
    format = String(format);
    if (!FORMATS.includes(format)) throw new TypeError(`Failed to construct '${iface}': Unsupported compression format: '${format}'`);
    const codec = N.codecNew(format, compress);
    const emit = (r, c) => {
      if (r.output.byteLength) c.enqueue(new Uint8Array(r.output));
      if (r.error !== null) throw new TypeError(`Failed to execute '${compress ? 'compress' : 'decompress'}': ${r.error}`);
    };
    hidden(self, S, new TransformStream({
      transform(chunk, c) { emit(N.codecPush(codec, toBytes(chunk)), c); },
      flush(c) { emit(N.codecFinish(codec), c); },
    }));
  }
  class CompressionStream {
    constructor(format) { codecStream(this, 'CompressionStream', format, true); }
    get readable() { return this[S].readable; }
    get writable() { return this[S].writable; }
  }
  tag(CompressionStream, 'CompressionStream');
  class DecompressionStream {
    constructor(format) { codecStream(this, 'DecompressionStream', format, false); }
    get readable() { return this[S].readable; }
    get writable() { return this[S].writable; }
  }
  tag(DecompressionStream, 'DecompressionStream');

  // ---------------------------------------------------------------- exports
  define('ReadableStream', ReadableStream);
  define('ReadableStreamDefaultReader', ReadableStreamDefaultReader);
  define('ReadableStreamBYOBReader', ReadableStreamBYOBReader);
  define('ReadableStreamDefaultController', ReadableStreamDefaultController);
  define('ReadableByteStreamController', ReadableByteStreamController);
  define('ReadableStreamBYOBRequest', ReadableStreamBYOBRequest);
  define('WritableStream', WritableStream);
  define('WritableStreamDefaultWriter', WritableStreamDefaultWriter);
  define('WritableStreamDefaultController', WritableStreamDefaultController);
  define('TransformStream', TransformStream);
  define('TransformStreamDefaultController', TransformStreamDefaultController);
  define('ByteLengthQueuingStrategy', ByteLengthQueuingStrategy);
  define('CountQueuingStrategy', CountQueuingStrategy);
  define('TextEncoderStream', TextEncoderStream);
  define('TextDecoderStream', TextDecoderStream);
  define('CompressionStream', CompressionStream);
  define('DecompressionStream', DecompressionStream);
  const structuredClone = g.structuredClone;
  hidden(g, '__rhStreams', {
    cloneBody: (stream) => tee(stream, structuredClone),
    acquireBodyReader: (stream) => new ReadableStreamDefaultReader(stream),
    readBodyChunk: (reader) => read(reader, null, true),
    isDisturbed: (s) => !!(s && s[S] && s[S].disturbed),
    isByteStream: (s) => !!s?.[S]?.controller?.[S]?.bytes,
  });
  void isAbort; void queueTask;
})();
