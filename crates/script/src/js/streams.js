// WHATWG Streams (https://streams.spec.whatwg.org/): ReadableStream (default
// and byte sources, readers, tee, pipeTo/pipeThrough, async iteration,
// from), WritableStream, TransformStream, queuing strategies; plus
// TextEncoderStream / TextDecoderStream and CompressionStream /
// DecompressionStream (deflate, deflate-raw, gzip).
//
// The core follows the specification's abstract operations one to one: the
// slots of each object live in a hidden record under a per-agent symbol so
// that objects of other realms of the agent pass the brand checks.
(function () {
  'use strict';
  // Internal state keys shared by the realms of the agent (see agentSymbol).
  const agentSymbol = (name) => (globalThis.__rhNative && globalThis.__rhNative.agentSymbol) ? globalThis.__rhNative.agentSymbol(name) : Symbol(name);
  const g = globalThis;
  const define = (name, value) => Object.defineProperty(g, name, { value, writable: true, configurable: true });
  const hidden = (o, k, v) => Object.defineProperty(o, k, { value: v, writable: true, configurable: true });
  const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const S = agentSymbol('streams.stream');
  const { apply } = Reflect;
  const hasOwn = Object.prototype.hasOwnProperty;
  const objToString = Object.prototype.toString;
  // (Zones and polyfills replace the global one after this ran.)
  const Promise = g.Promise;
  const PThen = Promise.prototype.then;
  const PResolve = Promise.resolve;
  const PReject = Promise.reject;
  const PAll = Promise.all;
  const abTransfer = ArrayBuffer.prototype.transfer;
  const abSlice = ArrayBuffer.prototype.slice;
  const detachedGetter = Object.getOwnPropertyDescriptor(ArrayBuffer.prototype, 'detached')?.get;
  const U8 = Uint8Array;
  const DataViewC = DataView;
  const isView = ArrayBuffer.isView;
  const taProto = Object.getPrototypeOf(Uint8Array.prototype);
  const taNameGetter = Object.getOwnPropertyDescriptor(taProto, Symbol.toStringTag).get;
  const taByName = { Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array };
  if (typeof Float16Array !== 'undefined') taByName.Float16Array = Float16Array;
  const taGetLength = Object.getOwnPropertyDescriptor(taProto, 'length').get;
  const viewBuffer = (v) => v.buffer;
  const queueMicro = (f) => { const q = g.queueMicrotask; if (typeof q === 'function') q(f); else apply(PThen, apply(PResolve, Promise, [undefined]), [f]); };

  // ----------------------------------------------------------- promise helpers
  const promiseResolve = (v) => apply(PResolve, Promise, [v]);
  const promiseReject = (e) => apply(PReject, Promise, [e]);
  const noop = () => {};
  const newCap = () => {
    const cap = { promise: undefined, resolve: undefined, reject: undefined };
    cap.promise = new Promise((res, rej) => { cap.resolve = res; cap.reject = rej; });
    return cap;
  };
  // Writer promises need to know whether they were already settled.
  const newTrackedCap = () => {
    const cap = { promise: undefined, resolve: undefined, reject: undefined, settled: false };
    cap.promise = new Promise((res, rej) => {
      cap.resolve = (v) => { cap.settled = true; res(v); };
      cap.reject = (e) => { cap.settled = true; rej(e); };
    });
    return cap;
  };
  const uponPromise = (p, onFulfilled, onRejected) => apply(PThen, p, [onFulfilled, onRejected]);
  const setHandled = (p) => { apply(PThen, p, [undefined, noop]); };
  const rejectedHandled = (e) => { const p = promiseReject(e); setHandled(p); return p; };
  const promiseCall = (f, thisArg, args) => {
    try { return promiseResolve(apply(f, thisArg, args)); } catch (e) { return promiseReject(e); }
  };

  const isObject = (v) => (typeof v === 'object' && v !== null) || typeof v === 'function';
  const slotOf = (o, k) => {
    if (!isObject(o) || !hasOwn.call(o, S)) return undefined;
    const s = o[S];
    return s !== null && typeof s === 'object' && s.k === k ? s : undefined;
  };
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const notBranded = (name) => new TypeError(`Illegal invocation: ${name} called on an object that is not of the right type`);

  // ------------------------------------------------------------ WebIDL helpers
  const dictObject = (v, what) => {
    if (v === undefined || v === null) return undefined;
    if (!isObject(v)) throw new TypeError(`${what} is not an object.`);
    return v;
  };
  const callbackMember = (o, name, what) => {
    const v = o === undefined ? undefined : o[name];
    if (v === undefined) return undefined;
    if (typeof v !== 'function') throw new TypeError(`${what}: '${name}' is not a function.`);
    return v;
  };
  const enforceRangeU64 = (v, what) => {
    const n = +v;
    if (!Number.isFinite(n)) throw new TypeError(`${what}: value is not a finite number.`);
    const t = Math.trunc(n);
    if (t < 0 || t > 9007199254740991) throw new TypeError(`${what}: value is outside the allowed range.`);
    return t === 0 ? 0 : t;
  };
  const queuingStrategyDict = (strategy, what) => {
    const o = dictObject(strategy, `${what} strategy`);
    const hwm = o === undefined ? undefined : o.highWaterMark;
    const size = callbackMember(o, 'size', what);
    return { highWaterMark: hwm === undefined ? undefined : +hwm, size };
  };
  const isNonNegativeNumber = (v) => typeof v === 'number' && !Number.isNaN(v) && v >= 0;
  const extractHighWaterMark = (strategy, defaultHWM) => {
    const hwm = strategy.highWaterMark;
    if (hwm === undefined) return defaultHWM;
    if (Number.isNaN(hwm) || hwm < 0) throw new RangeError('Invalid highWaterMark: must be a non-negative number');
    return hwm;
  };
  const extractSizeAlgorithm = (strategy) => {
    const size = strategy.size;
    if (size === undefined) return () => 1;
    return (chunk) => apply(size, undefined, [chunk]);
  };

  // ------------------------------------------------------- queue-with-sizes
  const enqueueValueWithSize = (c, value, size) => {
    if (!isNonNegativeNumber(size) || size === Infinity) throw new RangeError('The return value of a queuing strategy\'s size function must be a finite, non-NaN, non-negative number');
    c.queue.push({ value, size });
    c.queueTotalSize += size;
  };
  const dequeueValue = (c) => {
    const pair = c.queue.shift();
    c.queueTotalSize -= pair.size;
    if (c.queueTotalSize < 0) c.queueTotalSize = 0;
    return pair.value;
  };
  const peekQueueValue = (c) => c.queue[0].value;
  const resetQueue = (c) => { c.queue = []; c.queueTotalSize = 0; };

  // ------------------------------------------------------- queuing strategies
  const countSize = ({ size() { return 1; } }).size;
  const byteLengthSize = ({ size(chunk) { return chunk.byteLength; } }).size;
  const strategyInit = (init, what) => {
    const o = dictObject(init, `${what} init`);
    if (o === undefined || o.highWaterMark === undefined) throw new TypeError(`Failed to construct '${what}': required member highWaterMark is undefined.`);
    return +o.highWaterMark;
  };
  class CountQueuingStrategy {
    constructor(init) { hidden(this, S, { k: 'CQS', hwm: strategyInit(init, 'CountQueuingStrategy') }); }
    get highWaterMark() { const s = slotOf(this, 'CQS'); if (!s) throw notBranded('highWaterMark'); return s.hwm; }
    get size() { if (!slotOf(this, 'CQS')) throw notBranded('size'); return countSize; }
  }
  class ByteLengthQueuingStrategy {
    constructor(init) { hidden(this, S, { k: 'BLQS', hwm: strategyInit(init, 'ByteLengthQueuingStrategy') }); }
    get highWaterMark() { const s = slotOf(this, 'BLQS'); if (!s) throw notBranded('highWaterMark'); return s.hwm; }
    get size() { if (!slotOf(this, 'BLQS')) throw notBranded('size'); return byteLengthSize; }
  }
  tag(CountQueuingStrategy, 'CountQueuingStrategy');
  tag(ByteLengthQueuingStrategy, 'ByteLengthQueuingStrategy');

  // ------------------------------------------------------------ buffer helpers
  const isDetached = (buf) => (detachedGetter ? apply(detachedGetter, buf, []) : false);
  const isShared = (buf) => apply(objToString, buf, []) === '[object SharedArrayBuffer]';
  const transferArrayBuffer = (buf) => apply(abTransfer, buf, []);
  const cloneArrayBuffer = (buf, offset, length) => apply(abSlice, buf, [offset, offset + length]);
  const copyBytes = (destBuf, destStart, srcBuf, srcStart, n) => {
    new U8(destBuf, destStart, n).set(new U8(srcBuf, srcStart, n));
  };
  const viewTypeName = (v) => apply(taNameGetter, v, []);
  const cloneAsUint8Array = (view) => {
    const cloned = cloneArrayBuffer(viewBuffer(view), view.byteOffset, view.byteLength);
    return new U8(cloned);
  };

  // ------------------------------------------------------------ ReadableStream
  const newRSSlot = () => ({ k: 'RS', state: 'readable', reader: undefined, storedError: undefined, disturbed: false, controller: undefined });
  const rsOf = (o) => slotOf(o, 'RS');
  const isRSLocked = (stream) => stream[S].reader !== undefined;

  function rsCancel(stream, reason) {
    const st = stream[S];
    st.disturbed = true;
    if (st.state === 'closed') return promiseResolve(undefined);
    if (st.state === 'errored') return promiseReject(st.storedError);
    rsClose(stream);
    const reader = st.reader;
    if (reader !== undefined && reader[S].k === 'BYOBR') {
      const reqs = reader[S].readIntoRequests;
      reader[S].readIntoRequests = [];
      for (const r of reqs) r.closeSteps(undefined);
    }
    const sourceCancelPromise = st.controller[S].cancelSteps(reason);
    return uponPromise(sourceCancelPromise, () => undefined);
  }
  function rsClose(stream) {
    const st = stream[S];
    st.state = 'closed';
    const reader = st.reader;
    if (reader === undefined) return;
    reader[S].closed.resolve(undefined);
    if (reader[S].k === 'DR') {
      const reqs = reader[S].readRequests;
      reader[S].readRequests = [];
      for (const r of reqs) r.closeSteps();
    }
  }
  function rsError(stream, e) {
    const st = stream[S];
    st.state = 'errored';
    st.storedError = e;
    const reader = st.reader;
    if (reader === undefined) return;
    reader[S].closed.reject(e);
    setHandled(reader[S].closed.promise);
    if (reader[S].k === 'DR') readerErrorReadRequests(reader, e);
    else readerErrorReadIntoRequests(reader, e);
  }
  function rsFulfillReadRequest(stream, chunk, done) {
    const req = stream[S].reader[S].readRequests.shift();
    if (done) req.closeSteps(); else req.chunkSteps(chunk);
  }
  function rsFulfillReadIntoRequest(stream, chunk, done) {
    const req = stream[S].reader[S].readIntoRequests.shift();
    if (done) req.closeSteps(chunk); else req.chunkSteps(chunk);
  }
  const rsNumReadRequests = (stream) => stream[S].reader[S].readRequests.length;
  const rsNumReadIntoRequests = (stream) => stream[S].reader[S].readIntoRequests.length;
  const rsHasDefaultReader = (stream) => { const r = stream[S].reader; return r !== undefined && r[S].k === 'DR'; };
  const rsHasBYOBReader = (stream) => { const r = stream[S].reader; return r !== undefined && r[S].k === 'BYOBR'; };

  function readerGenericInitialize(reader, stream) {
    const rst = reader[S];
    rst.stream = stream;
    stream[S].reader = reader;
    rst.closed = newCap();
    if (stream[S].state === 'closed') rst.closed.resolve(undefined);
    else if (stream[S].state === 'errored') { rst.closed.reject(stream[S].storedError); setHandled(rst.closed.promise); }
  }
  function readerGenericRelease(reader) {
    const rst = reader[S];
    const stream = rst.stream;
    const e = new TypeError('Reader was released');
    if (stream[S].state === 'readable') rst.closed.reject(e);
    else rst.closed = { promise: rejectedHandled(e), settled: true };
    setHandled(rst.closed.promise);
    stream[S].controller[S].releaseSteps();
    stream[S].reader = undefined;
    rst.stream = undefined;
  }
  function readerErrorReadRequests(reader, e) {
    const reqs = reader[S].readRequests;
    reader[S].readRequests = [];
    for (const r of reqs) r.errorSteps(e);
  }
  function readerErrorReadIntoRequests(reader, e) {
    const reqs = reader[S].readIntoRequests;
    reader[S].readIntoRequests = [];
    for (const r of reqs) r.errorSteps(e);
  }
  function defaultReaderRelease(reader) {
    readerGenericRelease(reader);
    readerErrorReadRequests(reader, new TypeError('Reader was released'));
  }
  function byobReaderRelease(reader) {
    readerGenericRelease(reader);
    readerErrorReadIntoRequests(reader, new TypeError('Reader was released'));
  }
  function defaultReaderRead(reader, readRequest) {
    const stream = reader[S].stream;
    stream[S].disturbed = true;
    if (stream[S].state === 'closed') readRequest.closeSteps();
    else if (stream[S].state === 'errored') readRequest.errorSteps(stream[S].storedError);
    else stream[S].controller[S].pullSteps(readRequest);
  }
  function byobReaderRead(reader, view, min, readIntoRequest) {
    const stream = reader[S].stream;
    stream[S].disturbed = true;
    if (stream[S].state === 'errored') readIntoRequest.errorSteps(stream[S].storedError);
    else byteControllerPullInto(stream[S].controller, view, min, readIntoRequest);
  }
  function acquireDefaultReader(stream) {
    const reader = Object.create(ReadableStreamDefaultReader.prototype);
    setUpDefaultReader(reader, stream);
    return reader;
  }
  function acquireBYOBReader(stream) {
    const reader = Object.create(ReadableStreamBYOBReader.prototype);
    setUpBYOBReader(reader, stream);
    return reader;
  }
  function setUpDefaultReader(reader, stream) {
    if (isRSLocked(stream)) throw new TypeError('This stream has already been locked for exclusive reading by another reader');
    hidden(reader, S, { k: 'DR', stream: undefined, closed: undefined, readRequests: [] });
    readerGenericInitialize(reader, stream);
  }
  function setUpBYOBReader(reader, stream) {
    if (isRSLocked(stream)) throw new TypeError('This stream has already been locked for exclusive reading by another reader');
    if (stream[S].controller[S].k !== 'RBSC') throw new TypeError('Cannot construct a ReadableStreamBYOBReader for a stream not constructed with a byte source');
    hidden(reader, S, { k: 'BYOBR', stream: undefined, closed: undefined, readIntoRequests: [] });
    readerGenericInitialize(reader, stream);
  }

  // The public read() request: one object with prototype methods instead of
  // three closures and a capability per call.
  class PromiseReadRequest {
    constructor() {
      this.promise = new Promise((res, rej) => { this.res = res; this.rej = rej; });
    }
    chunkSteps(chunk) { this.res({ value: chunk, done: false }); }
    closeSteps(chunk) { this.res({ value: chunk, done: true }); }
    errorSteps(e) { this.rej(e); }
  }
  // Internal reads (used by pipeTo, tee, async iteration and the body hooks)
  // never resolve a promise with a result object that page code could patch.
  function readInternal(reader) {
    return new Promise((resolve, reject) => {
      defaultReaderRead(reader, {
        chunkSteps: (chunk) => resolve({ __proto__: null, value: chunk, done: false }),
        closeSteps: () => resolve({ __proto__: null, value: undefined, done: true }),
        errorSteps: reject,
      });
    });
  }

  // Creates a stream without going through the public constructor.
  function createReadableStream(startAlgorithm, pullAlgorithm, cancelAlgorithm, hwm = 1, sizeAlgorithm = () => 1) {
    const stream = Object.create(ReadableStream.prototype);
    hidden(stream, S, newRSSlot());
    const controller = Object.create(ReadableStreamDefaultController.prototype);
    setUpDefaultController(stream, controller, startAlgorithm, pullAlgorithm, cancelAlgorithm, hwm, sizeAlgorithm);
    return stream;
  }
  function createReadableByteStream(startAlgorithm, pullAlgorithm, cancelAlgorithm) {
    const stream = Object.create(ReadableStream.prototype);
    hidden(stream, S, newRSSlot());
    const controller = Object.create(ReadableByteStreamController.prototype);
    setUpByteController(stream, controller, startAlgorithm, pullAlgorithm, cancelAlgorithm, 0, undefined);
    return stream;
  }

  class ReadableStream {
    constructor(underlyingSource = undefined, strategy = {}) {
      if (underlyingSource === null) throw new TypeError("Failed to construct 'ReadableStream': The underlying source is null.");
      const raw = underlyingSource;
      const strat = queuingStrategyDict(strategy, 'ReadableStream');
      const src = dictObject(underlyingSource, "Failed to construct 'ReadableStream': The underlying source");
      const dict = {
        autoAllocateChunkSize: undefined, cancel: undefined, pull: undefined, start: undefined, type: undefined,
      };
      if (src !== undefined) {
        const aacs = src.autoAllocateChunkSize;
        if (aacs !== undefined) dict.autoAllocateChunkSize = enforceRangeU64(aacs, 'autoAllocateChunkSize');
        dict.cancel = callbackMember(src, 'cancel', 'underlyingSource');
        dict.pull = callbackMember(src, 'pull', 'underlyingSource');
        dict.start = callbackMember(src, 'start', 'underlyingSource');
        const type = src.type;
        if (type !== undefined) {
          const t = `${type}`;
          if (t !== 'bytes') throw new TypeError(`Failed to construct 'ReadableStream': The provided value '${t}' is not a valid enum value of type ReadableStreamType.`);
          dict.type = t;
        }
      }
      hidden(this, S, newRSSlot());
      if (dict.type === 'bytes') {
        if (strat.size !== undefined) throw new RangeError("Failed to construct 'ReadableStream': Cannot specify a size function for a byte stream");
        const hwm = extractHighWaterMark(strat, 0);
        setUpByteControllerFromUnderlyingSource(this, raw, dict, hwm);
      } else {
        const size = extractSizeAlgorithm(strat);
        const hwm = extractHighWaterMark(strat, 1);
        setUpDefaultControllerFromUnderlyingSource(this, raw, dict, hwm, size);
      }
    }
    static from(asyncIterable) { return readableStreamFromIterable(asyncIterable); }
    get locked() { const s = rsOf(this); if (!s) throw notBranded('locked'); return s.reader !== undefined; }
    cancel(reason = undefined) {
      if (!rsOf(this)) return promiseReject(notBranded('cancel'));
      if (isRSLocked(this)) return promiseReject(new TypeError('Cannot cancel a stream that already has a reader'));
      return rsCancel(this, reason);
    }
    getReader(options = undefined) {
      if (!rsOf(this)) throw notBranded('getReader');
      const o = dictObject(options, "Failed to execute 'getReader' on 'ReadableStream': The options");
      const member = o === undefined ? undefined : o.mode;
      if (member === undefined) return acquireDefaultReader(this);
      const mode = `${member}`;
      if (mode !== 'byob') throw new TypeError(`Failed to execute 'getReader' on 'ReadableStream': The provided value '${mode}' is not a valid enum value of type ReadableStreamReaderMode.`);
      return acquireBYOBReader(this);
    }
    pipeThrough(transform, options = {}) {
      if (!rsOf(this)) throw notBranded('pipeThrough');
      const t = dictObject(transform, "Failed to execute 'pipeThrough' on 'ReadableStream': The transform");
      if (t === undefined) throw new TypeError("Failed to execute 'pipeThrough' on 'ReadableStream': The transform is not an object.");
      const readable = t.readable;
      if (!rsOf(readable)) throw new TypeError("Failed to execute 'pipeThrough' on 'ReadableStream': transform.readable is not a ReadableStream.");
      const writable = t.writable;
      if (!wsOf(writable)) throw new TypeError("Failed to execute 'pipeThrough' on 'ReadableStream': transform.writable is not a WritableStream.");
      const opts = pipeOptionsDict(options);
      if (isRSLocked(this)) throw new TypeError('ReadableStream.prototype.pipeThrough cannot be used on a locked ReadableStream');
      if (isWSLocked(writable)) throw new TypeError('ReadableStream.prototype.pipeThrough cannot be used on a locked WritableStream');
      const promise = pipeTo(this, writable, opts.preventClose, opts.preventAbort, opts.preventCancel, opts.signal);
      setHandled(promise);
      return readable;
    }
    pipeTo(destination, options = {}) {
      try {
        if (!rsOf(this)) throw notBranded('pipeTo');
        if (!wsOf(destination)) throw new TypeError("Failed to execute 'pipeTo' on 'ReadableStream': parameter 1 is not of type 'WritableStream'.");
        const opts = pipeOptionsDict(options);
        if (isRSLocked(this)) throw new TypeError('ReadableStream.prototype.pipeTo cannot be used on a locked ReadableStream');
        if (isWSLocked(destination)) throw new TypeError('ReadableStream.prototype.pipeTo cannot be used on a locked WritableStream');
        return pipeTo(this, destination, opts.preventClose, opts.preventAbort, opts.preventCancel, opts.signal);
      } catch (e) {
        return promiseReject(e);
      }
    }
    tee() {
      if (!rsOf(this)) throw notBranded('tee');
      return rsTee(this, false);
    }
    values(options = undefined) {
      if (!rsOf(this)) throw notBranded('values');
      const o = dictObject(options, "Failed to execute 'values' on 'ReadableStream': The options");
      const preventCancel = o === undefined ? false : !!o.preventCancel;
      const reader = acquireDefaultReader(this);
      const it = Object.create(AsyncIteratorProto);
      hidden(it, S, { k: 'RSAI', reader, preventCancel, finished: false, ongoing: null });
      return it;
    }
  }
  Object.defineProperty(ReadableStream.prototype, Symbol.asyncIterator, { value: ReadableStream.prototype.values, writable: true, configurable: true });
  tag(ReadableStream, 'ReadableStream');

  function pipeOptionsDict(options) {
    const o = dictObject(options, 'The pipe options');
    if (o === undefined) return { preventAbort: false, preventCancel: false, preventClose: false, signal: undefined };
    const preventAbort = !!o.preventAbort;
    const preventCancel = !!o.preventCancel;
    const preventClose = !!o.preventClose;
    const signal = o.signal;
    if (signal !== undefined && !isAbortSignal(signal)) throw new TypeError("The 'signal' member is not of type AbortSignal.");
    return { preventAbort, preventCancel, preventClose, signal };
  }
  const isAbortSignal = (v) => {
    if (!isObject(v)) return false;
    const proto = g.AbortSignal && g.AbortSignal.prototype;
    const getter = proto && Object.getOwnPropertyDescriptor(proto, 'aborted')?.get;
    if (!getter) return false;
    try { apply(getter, v, []); return true; } catch (e) { return false; }
  };

  // ------------------------------------------------------- pipeTo
  function pipeTo(source, dest, preventClose, preventAbort, preventCancel, signal) {
    const reader = acquireDefaultReader(source);
    const writer = acquireWritableWriter(dest);
    source[S].disturbed = true;
    let shuttingDown = false;
    const promise = newCap();
    let currentWrite = promiseResolve(undefined);
    let abortListener;

    const waitForWritesToFinish = () => {
      const oldCurrentWrite = currentWrite;
      return uponPromise(currentWrite, () => (oldCurrentWrite !== currentWrite ? waitForWritesToFinish() : undefined));
    };
    const finalize = (isError, error) => {
      writerRelease(writer);
      defaultReaderRelease(reader);
      if (signal !== undefined) signal.removeEventListener('abort', abortListener);
      if (isError) promise.reject(error); else promise.resolve(undefined);
    };
    const shutdownWithAction = (action, originalIsError, originalError) => {
      if (shuttingDown) return;
      shuttingDown = true;
      const doTheRest = () => {
        let actionPromise;
        try { actionPromise = promiseResolve(action()); } catch (e) { actionPromise = promiseReject(e); }
        uponPromise(actionPromise, () => finalize(originalIsError, originalError), (newError) => finalize(true, newError));
      };
      if (dest[S].state === 'writable' && !wsCloseQueuedOrInFlight(dest)) uponPromise(waitForWritesToFinish(), doTheRest);
      else doTheRest();
    };
    const shutdown = (isError, error) => {
      if (shuttingDown) return;
      shuttingDown = true;
      if (dest[S].state === 'writable' && !wsCloseQueuedOrInFlight(dest)) uponPromise(waitForWritesToFinish(), () => finalize(isError, error));
      else finalize(isError, error);
    };
    const abortAlgorithm = () => {
      const error = signal.reason;
      const actions = [];
      if (!preventAbort) actions.push(() => (dest[S].state === 'writable' ? wsAbort(dest, error) : promiseResolve(undefined)));
      if (!preventCancel) actions.push(() => (source[S].state === 'readable' ? rsCancel(source, error) : promiseResolve(undefined)));
      shutdownWithAction(() => apply(PAll, Promise, [actions.map((a) => a())]), true, error);
    };
    if (signal !== undefined) {
      if (signal.aborted) { abortAlgorithm(); return promise.promise; }
      abortListener = abortAlgorithm;
      signal.addEventListener('abort', abortListener);
    }

    // Errors must be propagated forward and backward, and closing too. The
    // current state is checked first, then the promise is watched.
    const isOrBecomesErrored = (stream, promise, action) => {
      if (stream[S].state === 'errored') action(stream[S].storedError);
      else uponPromise(promise, undefined, action);
    };
    const isOrBecomesClosed = (stream, promise, action) => {
      if (stream[S].state === 'closed') action();
      else uponPromise(promise, action, noop);
    };
    isOrBecomesErrored(source, reader[S].closed.promise, (storedError) => {
      if (!preventAbort) shutdownWithAction(() => wsAbort(dest, storedError), true, storedError);
      else shutdown(true, storedError);
    });
    isOrBecomesErrored(dest, writer[S].closed.promise, (storedError) => {
      if (!preventCancel) shutdownWithAction(() => rsCancel(source, storedError), true, storedError);
      else shutdown(true, storedError);
    });
    isOrBecomesClosed(source, reader[S].closed.promise, () => {
      if (!preventClose) shutdownWithAction(() => writerCloseWithErrorPropagation(writer));
      else shutdown();
    });
    if (wsCloseQueuedOrInFlight(dest) || dest[S].state === 'closed') {
      const destClosed = new TypeError('the destination writable stream closed before all data could be piped to it');
      if (!preventCancel) shutdownWithAction(() => rsCancel(source, destClosed), true, destClosed);
      else shutdown(true, destClosed);
    }

    const pipeStep = () => {
      if (shuttingDown) return promiseResolve(true);
      return uponPromise(writer[S].ready.promise, () => new Promise((resolveRead, rejectRead) => {
        defaultReaderRead(reader, {
          chunkSteps: (chunk) => {
            queueMicro(() => {
              currentWrite = uponPromise(writerWrite(writer, chunk), undefined, noop);
              resolveRead(false);
            });
          },
          closeSteps: () => resolveRead(true),
          errorSteps: () => resolveRead(true),
        });
      }));
    };
    const pipeLoop = () => {
      uponPromise(pipeStep(), (done) => { if (!done) pipeLoop(); }, noop);
    };
    pipeLoop();
    return promise.promise;
  }

  // ------------------------------------------------------- tee
  function rsTee(stream, cloneForBranch2) {
    if (stream[S].controller[S].k === 'RBSC') return byteTee(stream);
    return defaultTee(stream, cloneForBranch2);
  }
  function defaultTee(stream, cloneForBranch2) {
    const reader = acquireDefaultReader(stream);
    let reading = false, readAgain = false, canceled1 = false, canceled2 = false, reason1, reason2, branch1, branch2;
    const cancelPromise = newCap();
    const pullAlgorithm = () => {
      if (reading) { readAgain = true; return promiseResolve(undefined); }
      reading = true;
      defaultReaderRead(reader, {
        chunkSteps: (chunk) => {
          queueMicro(() => {
            readAgain = false;
            const chunk1 = chunk;
            let chunk2 = chunk;
            if (!canceled2 && cloneForBranch2) {
              try { chunk2 = g.structuredClone(chunk2); } catch (e) {
                defaultControllerError(branch1[S].controller, e);
                defaultControllerError(branch2[S].controller, e);
                cancelPromise.resolve(rsCancel(stream, e));
                return;
              }
            }
            if (!canceled1) defaultControllerEnqueue(branch1[S].controller, chunk1);
            if (!canceled2) defaultControllerEnqueue(branch2[S].controller, chunk2);
            reading = false;
            if (readAgain) pullAlgorithm();
          });
        },
        closeSteps: () => {
          reading = false;
          if (!canceled1) defaultControllerClose(branch1[S].controller);
          if (!canceled2) defaultControllerClose(branch2[S].controller);
          if (!canceled1 || !canceled2) cancelPromise.resolve(undefined);
        },
        errorSteps: () => { reading = false; },
      });
      return promiseResolve(undefined);
    };
    const cancel1Algorithm = (reason) => {
      canceled1 = true;
      reason1 = reason;
      if (canceled2) cancelPromise.resolve(rsCancel(stream, [reason1, reason2]));
      return cancelPromise.promise;
    };
    const cancel2Algorithm = (reason) => {
      canceled2 = true;
      reason2 = reason;
      if (canceled1) cancelPromise.resolve(rsCancel(stream, [reason1, reason2]));
      return cancelPromise.promise;
    };
    branch1 = createReadableStream(noop, pullAlgorithm, cancel1Algorithm);
    branch2 = createReadableStream(noop, pullAlgorithm, cancel2Algorithm);
    uponPromise(reader[S].closed.promise, undefined, (r) => {
      defaultControllerError(branch1[S].controller, r);
      defaultControllerError(branch2[S].controller, r);
      if (!canceled1 || !canceled2) cancelPromise.resolve(undefined);
    });
    return [branch1, branch2];
  }
  function byteTee(stream) {
    let reader = acquireDefaultReader(stream);
    let reading = false, readAgainForBranch1 = false, readAgainForBranch2 = false, canceled1 = false, canceled2 = false, reason1, reason2, branch1, branch2;
    const cancelPromise = newCap();
    const forwardReaderError = (thisReader) => {
      uponPromise(thisReader[S].closed.promise, undefined, (r) => {
        if (thisReader !== reader) return;
        byteControllerError(branch1[S].controller, r);
        byteControllerError(branch2[S].controller, r);
        if (!canceled1 || !canceled2) cancelPromise.resolve(undefined);
      });
    };
    const pullWithDefaultReader = () => {
      if (reader[S].k === 'BYOBR') {
        byobReaderRelease(reader);
        reader = acquireDefaultReader(stream);
        forwardReaderError(reader);
      }
      defaultReaderRead(reader, {
        chunkSteps: (chunk) => {
          queueMicro(() => {
            readAgainForBranch1 = false;
            readAgainForBranch2 = false;
            const chunk1 = chunk;
            let chunk2 = chunk;
            if (!canceled1 && !canceled2) {
              try { chunk2 = cloneAsUint8Array(chunk); } catch (e) {
                byteControllerError(branch1[S].controller, e);
                byteControllerError(branch2[S].controller, e);
                cancelPromise.resolve(rsCancel(stream, e));
                return;
              }
            }
            if (!canceled1) byteControllerEnqueue(branch1[S].controller, chunk1);
            if (!canceled2) byteControllerEnqueue(branch2[S].controller, chunk2);
            reading = false;
            if (readAgainForBranch1) pull1Algorithm();
            else if (readAgainForBranch2) pull2Algorithm();
          });
        },
        closeSteps: () => {
          reading = false;
          if (!canceled1) byteControllerClose(branch1[S].controller);
          if (!canceled2) byteControllerClose(branch2[S].controller);
          if (branch1[S].controller[S].pendingPullIntos.length > 0) byteControllerRespond(branch1[S].controller, 0);
          if (branch2[S].controller[S].pendingPullIntos.length > 0) byteControllerRespond(branch2[S].controller, 0);
          if (!canceled1 || !canceled2) cancelPromise.resolve(undefined);
        },
        errorSteps: () => { reading = false; },
      });
    };
    const pullWithBYOBReader = (view, forBranch2) => {
      if (reader[S].k === 'DR') {
        defaultReaderRelease(reader);
        reader = acquireBYOBReader(stream);
        forwardReaderError(reader);
      }
      const byobBranch = forBranch2 ? branch2 : branch1;
      const otherBranch = forBranch2 ? branch1 : branch2;
      byobReaderRead(reader, view, 1, {
        chunkSteps: (chunk) => {
          queueMicro(() => {
            readAgainForBranch1 = false;
            readAgainForBranch2 = false;
            const byobCanceled = forBranch2 ? canceled2 : canceled1;
            const otherCanceled = forBranch2 ? canceled1 : canceled2;
            if (!otherCanceled) {
              let clonedChunk;
              try { clonedChunk = cloneAsUint8Array(chunk); } catch (e) {
                byteControllerError(byobBranch[S].controller, e);
                byteControllerError(otherBranch[S].controller, e);
                cancelPromise.resolve(rsCancel(stream, e));
                return;
              }
              if (!byobCanceled) byteControllerRespondWithNewView(byobBranch[S].controller, chunk);
              byteControllerEnqueue(otherBranch[S].controller, clonedChunk);
            } else if (!byobCanceled) {
              byteControllerRespondWithNewView(byobBranch[S].controller, chunk);
            }
            reading = false;
            if (readAgainForBranch1) pull1Algorithm();
            else if (readAgainForBranch2) pull2Algorithm();
          });
        },
        closeSteps: (chunk) => {
          reading = false;
          const byobCanceled = forBranch2 ? canceled2 : canceled1;
          const otherCanceled = forBranch2 ? canceled1 : canceled2;
          if (!byobCanceled) byteControllerClose(byobBranch[S].controller);
          if (!otherCanceled) byteControllerClose(otherBranch[S].controller);
          if (chunk !== undefined) {
            if (!byobCanceled) byteControllerRespondWithNewView(byobBranch[S].controller, chunk);
            if (!otherCanceled && otherBranch[S].controller[S].pendingPullIntos.length > 0) byteControllerRespond(otherBranch[S].controller, 0);
          }
          if (!byobCanceled || !otherCanceled) cancelPromise.resolve(undefined);
        },
        errorSteps: () => { reading = false; },
      });
    };
    const pull1Algorithm = () => {
      if (reading) { readAgainForBranch1 = true; return promiseResolve(undefined); }
      reading = true;
      const byobRequest = byteControllerGetBYOBRequest(branch1[S].controller);
      if (byobRequest === null) pullWithDefaultReader(); else pullWithBYOBReader(byobRequest[S].view, false);
      return promiseResolve(undefined);
    };
    const pull2Algorithm = () => {
      if (reading) { readAgainForBranch2 = true; return promiseResolve(undefined); }
      reading = true;
      const byobRequest = byteControllerGetBYOBRequest(branch2[S].controller);
      if (byobRequest === null) pullWithDefaultReader(); else pullWithBYOBReader(byobRequest[S].view, true);
      return promiseResolve(undefined);
    };
    const cancel1Algorithm = (reason) => {
      canceled1 = true;
      reason1 = reason;
      if (canceled2) cancelPromise.resolve(rsCancel(stream, [reason1, reason2]));
      return cancelPromise.promise;
    };
    const cancel2Algorithm = (reason) => {
      canceled2 = true;
      reason2 = reason;
      if (canceled1) cancelPromise.resolve(rsCancel(stream, [reason1, reason2]));
      return cancelPromise.promise;
    };
    branch1 = createReadableByteStream(noop, pull1Algorithm, cancel1Algorithm);
    branch2 = createReadableByteStream(noop, pull2Algorithm, cancel2Algorithm);
    forwardReaderError(reader);
    return [branch1, branch2];
  }

  // ------------------------------------------------------- ReadableStream.from
  function readableStreamFromIterable(asyncIterable) {
    let iterator, nextMethod;
    if (!isObject(asyncIterable)) throw new TypeError('ReadableStream.from requires an object');
    const asyncMethod = getMethod(asyncIterable, Symbol.asyncIterator);
    if (asyncMethod !== undefined) {
      iterator = apply(asyncMethod, asyncIterable, []);
      if (!isObject(iterator)) throw new TypeError('The result of the async iterator method is not an object');
      nextMethod = iterator.next;
    } else {
      const syncMethod = getMethod(asyncIterable, Symbol.iterator);
      if (syncMethod === undefined) throw new TypeError('The provided value is not an async iterable or an iterable');
      const syncIterator = apply(syncMethod, asyncIterable, []);
      if (!isObject(syncIterator)) throw new TypeError('The result of the iterator method is not an object');
      const syncNext = syncIterator.next;
      iterator = asyncFromSync(syncIterator, syncNext);
      nextMethod = iterator.next;
    }
    let stream;
    const pullAlgorithm = () => {
      let nextResult;
      try { nextResult = apply(nextMethod, iterator, []); } catch (e) { return promiseReject(e); }
      return uponPromise(promiseResolve(nextResult), (iterResult) => {
        if (!isObject(iterResult)) throw new TypeError('The promise returned by the iterator.next() method must fulfill with an object');
        if (iterResult.done) defaultControllerClose(stream[S].controller);
        else defaultControllerEnqueue(stream[S].controller, iterResult.value);
      });
    };
    const cancelAlgorithm = (reason) => {
      let returnMethod;
      try { returnMethod = getMethod(iterator, 'return'); } catch (e) { return promiseReject(e); }
      if (returnMethod === undefined) return promiseResolve(undefined);
      let returnResult;
      try { returnResult = apply(returnMethod, iterator, [reason]); } catch (e) { return promiseReject(e); }
      return uponPromise(promiseResolve(returnResult), (iterResult) => {
        if (!isObject(iterResult)) throw new TypeError('The promise returned by the iterator.return() method must fulfill with an object');
      });
    };
    stream = createReadableStream(noop, pullAlgorithm, cancelAlgorithm, 0);
    return stream;
  }
  function getMethod(o, key) {
    const f = o[key];
    if (f === undefined || f === null) return undefined;
    if (typeof f !== 'function') throw new TypeError(`${String(key)} is not a function`);
    return f;
  }
  // CreateAsyncFromSyncIterator.
  function asyncFromSync(syncIterator, syncNext) {
    const settle = (result, closeOnRejection) => {
      if (!isObject(result)) return promiseReject(new TypeError('iterator result is not an object'));
      let done, value;
      try { done = !!result.done; value = result.value; } catch (e) { return promiseReject(e); }
      const valueWrapper = promiseResolve(value);
      return uponPromise(valueWrapper, (v) => ({ value: v, done }), (e) => {
        if (!done && closeOnRejection) {
          try { const ret = getMethod(syncIterator, 'return'); if (ret !== undefined) apply(ret, syncIterator, []); } catch (e2) { /* the original error wins */ }
        }
        throw e;
      });
    };
    const it = {
      next() {
        let result;
        try { result = apply(syncNext, syncIterator, []); } catch (e) { return promiseReject(e); }
        return settle(result, true);
      },
      return(value) {
        let ret;
        try { ret = getMethod(syncIterator, 'return'); } catch (e) { return promiseReject(e); }
        if (ret === undefined) return promiseResolve({ value, done: true });
        let result;
        try { result = apply(ret, syncIterator, arguments.length ? [value] : []); } catch (e) { return promiseReject(e); }
        return settle(result, false);
      },
    };
    return it;
  }

  // ------------------------------------------------------- async iteration
  // The ongoing promise only matters while it is pending: a settled one lets
  // return() run its steps (and release the lock) synchronously.
  function trackOngoing(st, p) {
    st.ongoing = p;
    const settle = () => { if (st.ongoing === p) st.ongoing = null; };
    uponPromise(p, settle, settle);
  }
  const AsyncIteratorProto = Object.create(Object.getPrototypeOf(Object.getPrototypeOf((async function* () {}).prototype)), {
    next: {
      value: function next() {
        const st = slotOf(this, 'RSAI');
        if (!st) return promiseReject(notBranded('next'));
        const nextSteps = () => {
          if (st.finished) return promiseResolve({ value: undefined, done: true });
          const reader = st.reader;
          const cap = newCap();
          defaultReaderRead(reader, {
            chunkSteps: (chunk) => cap.resolve({ value: chunk, done: false }),
            closeSteps: () => { st.finished = true; readerGenericRelease(reader); cap.resolve({ value: undefined, done: true }); },
            errorSteps: (e) => { st.finished = true; readerGenericRelease(reader); cap.reject(e); },
          });
          return cap.promise;
        };
        const p = uponPromise(st.ongoing !== null ? uponPromise(st.ongoing, nextSteps, nextSteps) : nextSteps(), (r) => r);
        trackOngoing(st, p);
        return p;
      },
      writable: true, enumerable: true, configurable: true,
    },
    return: {
      value: function (arg = undefined) {
        const st = slotOf(this, 'RSAI');
        if (!st) return promiseReject(notBranded('return'));
        const returnSteps = () => {
          if (st.finished) return promiseResolve(undefined);
          st.finished = true;
          const reader = st.reader;
          if (!st.preventCancel) {
            const result = rsCancel(reader[S].stream, arg);
            readerGenericRelease(reader);
            return result;
          }
          readerGenericRelease(reader);
          return promiseResolve(undefined);
        };
        const promise = st.ongoing !== null ? uponPromise(st.ongoing, returnSteps, returnSteps) : returnSteps();
        trackOngoing(st, promise);
        return uponPromise(promise, () => ({ value: arg, done: true }));
      },
      writable: true, enumerable: true, configurable: true,
    },
  });
  Object.defineProperty(AsyncIteratorProto, Symbol.toStringTag, { value: 'ReadableStream AsyncIterator', configurable: true });

  // ------------------------------------------------- default controller
  function newDefaultControllerSlot(stream) {
    return { k: 'RSDC', stream, queue: [], queueTotalSize: 0, started: false, closeRequested: false, pullAgain: false, pulling: false, strategyHWM: 1, strategySizeAlgorithm: undefined, pullAlgorithm: undefined, cancelAlgorithm: undefined, cancelSteps: undefined, pullSteps: undefined, releaseSteps: noop };
  }
  const dcDesiredSize = (c) => {
    const state = c.stream[S].state;
    if (state === 'errored') return null;
    if (state === 'closed') return 0;
    return c.strategyHWM - c.queueTotalSize;
  };
  const dcCanCloseOrEnqueue = (c) => c.stream[S].state === 'readable' && !c.closeRequested;
  function dcShouldCallPull(c) {
    const stream = c.stream;
    if (!dcCanCloseOrEnqueue(c)) return false;
    if (!c.started) return false;
    if (isRSLocked(stream) && rsNumReadRequests(stream) > 0) return true;
    return dcDesiredSize(c) > 0;
  }
  function dcCallPullIfNeeded(controller) {
    const c = controller[S];
    if (!dcShouldCallPull(c)) return;
    if (c.pulling) { c.pullAgain = true; return; }
    c.pulling = true;
    const pullPromise = c.pullAlgorithm();
    if (c.onPulled === undefined) {
      c.onPulled = () => {
        c.pulling = false;
        if (c.pullAgain) { c.pullAgain = false; dcCallPullIfNeeded(controller); }
      };
      c.onPullFailed = (e) => defaultControllerError(controller, e);
    }
    uponPromise(pullPromise, c.onPulled, c.onPullFailed);
  }
  function dcClearAlgorithms(c) {
    c.pullAlgorithm = undefined;
    c.cancelAlgorithm = undefined;
    c.strategySizeAlgorithm = undefined;
  }
  function defaultControllerClose(controller) {
    const c = controller[S];
    if (!dcCanCloseOrEnqueue(c)) return;
    c.closeRequested = true;
    if (c.queue.length === 0) { dcClearAlgorithms(c); rsClose(c.stream); }
  }
  function defaultControllerEnqueue(controller, chunk) {
    const c = controller[S];
    if (!dcCanCloseOrEnqueue(c)) return;
    const stream = c.stream;
    if (isRSLocked(stream) && rsNumReadRequests(stream) > 0) {
      rsFulfillReadRequest(stream, chunk, false);
    } else {
      let chunkSize;
      try { chunkSize = c.strategySizeAlgorithm(chunk); } catch (e) { defaultControllerError(controller, e); throw e; }
      try { enqueueValueWithSize(c, chunk, chunkSize); } catch (e) { defaultControllerError(controller, e); throw e; }
    }
    dcCallPullIfNeeded(controller);
  }
  function defaultControllerError(controller, e) {
    const c = controller[S];
    if (c.stream[S].state !== 'readable') return;
    resetQueue(c);
    dcClearAlgorithms(c);
    rsError(c.stream, e);
  }
  function setUpDefaultController(stream, controller, startAlgorithm, pullAlgorithm, cancelAlgorithm, hwm, sizeAlgorithm) {
    const c = newDefaultControllerSlot(stream);
    hidden(controller, S, c);
    c.strategyHWM = hwm;
    c.strategySizeAlgorithm = sizeAlgorithm;
    c.pullAlgorithm = pullAlgorithm;
    c.cancelAlgorithm = cancelAlgorithm;
    c.cancelSteps = (reason) => {
      resetQueue(c);
      const result = c.cancelAlgorithm(reason);
      dcClearAlgorithms(c);
      return result;
    };
    c.pullSteps = (readRequest) => {
      if (c.queue.length > 0) {
        const chunk = dequeueValue(c);
        if (c.closeRequested && c.queue.length === 0) { dcClearAlgorithms(c); rsClose(stream); } else dcCallPullIfNeeded(controller);
        readRequest.chunkSteps(chunk);
      } else {
        stream[S].reader[S].readRequests.push(readRequest);
        dcCallPullIfNeeded(controller);
      }
    };
    stream[S].controller = controller;
    const startResult = startAlgorithm();
    uponPromise(promiseResolve(startResult), () => {
      c.started = true;
      dcCallPullIfNeeded(controller);
    }, (r) => defaultControllerError(controller, r));
  }
  function setUpDefaultControllerFromUnderlyingSource(stream, source, dict, hwm, sizeAlgorithm) {
    const controller = Object.create(ReadableStreamDefaultController.prototype);
    const startAlgorithm = dict.start ? () => apply(dict.start, source, [controller]) : noop;
    const pullAlgorithm = dict.pull ? () => promiseCall(dict.pull, source, [controller]) : () => promiseResolve(undefined);
    const cancelAlgorithm = dict.cancel ? (reason) => promiseCall(dict.cancel, source, [reason]) : () => promiseResolve(undefined);
    setUpDefaultController(stream, controller, startAlgorithm, pullAlgorithm, cancelAlgorithm, hwm, sizeAlgorithm);
  }

  class ReadableStreamDefaultController {
    constructor() { ILLEGAL(); }
    get desiredSize() { const c = slotOf(this, 'RSDC'); if (!c) throw notBranded('desiredSize'); return dcDesiredSize(c); }
    close() {
      const c = slotOf(this, 'RSDC');
      if (!c) throw notBranded('close');
      if (!dcCanCloseOrEnqueue(c)) throw new TypeError('The stream is not in a state that permits close');
      defaultControllerClose(this);
    }
    enqueue(chunk = undefined) {
      const c = slotOf(this, 'RSDC');
      if (!c) throw notBranded('enqueue');
      if (!dcCanCloseOrEnqueue(c)) throw new TypeError('The stream is not in a state that permits enqueue');
      defaultControllerEnqueue(this, chunk);
    }
    error(e = undefined) {
      if (!slotOf(this, 'RSDC')) throw notBranded('error');
      defaultControllerError(this, e);
    }
  }
  tag(ReadableStreamDefaultController, 'ReadableStreamDefaultController');

  // ------------------------------------------------- byte controller
  const bcDesiredSize = (c) => {
    const state = c.stream[S].state;
    if (state === 'errored') return null;
    if (state === 'closed') return 0;
    return c.strategyHWM - c.queueTotalSize;
  };
  function bcShouldCallPull(c) {
    const stream = c.stream;
    if (stream[S].state !== 'readable') return false;
    if (c.closeRequested) return false;
    if (!c.started) return false;
    if (rsHasDefaultReader(stream) && rsNumReadRequests(stream) > 0) return true;
    if (rsHasBYOBReader(stream) && rsNumReadIntoRequests(stream) > 0) return true;
    return bcDesiredSize(c) > 0;
  }
  function byteControllerCallPullIfNeeded(controller) {
    const c = controller[S];
    if (!bcShouldCallPull(c)) return;
    if (c.pulling) { c.pullAgain = true; return; }
    c.pulling = true;
    const pullPromise = c.pullAlgorithm();
    if (c.onPulled === undefined) {
      c.onPulled = () => {
        c.pulling = false;
        if (c.pullAgain) { c.pullAgain = false; byteControllerCallPullIfNeeded(controller); }
      };
      c.onPullFailed = (e) => byteControllerError(controller, e);
    }
    uponPromise(pullPromise, c.onPulled, c.onPullFailed);
  }
  function bcClearAlgorithms(c) {
    c.pullAlgorithm = undefined;
    c.cancelAlgorithm = undefined;
  }
  function bcInvalidateBYOBRequest(c) {
    if (c.byobRequest === null) return;
    c.byobRequest[S].controller = undefined;
    c.byobRequest[S].view = null;
    c.byobRequest = null;
  }
  function bcClearPendingPullIntos(c) {
    bcInvalidateBYOBRequest(c);
    c.pendingPullIntos = [];
  }
  function bcShiftPendingPullInto(c) {
    const desc = c.pendingPullIntos.shift();
    bcInvalidateBYOBRequest(c);
    return desc;
  }
  function byteControllerClose(controller) {
    const c = controller[S];
    const stream = c.stream;
    if (c.closeRequested || stream[S].state !== 'readable') return;
    if (c.queueTotalSize > 0) { c.closeRequested = true; return; }
    if (c.pendingPullIntos.length > 0) {
      const first = c.pendingPullIntos[0];
      if (first.bytesFilled % first.elementSize !== 0) {
        const e = new TypeError('Insufficient bytes to fill elements in the given buffer');
        byteControllerError(controller, e);
        throw e;
      }
    }
    bcClearAlgorithms(c);
    rsClose(stream);
  }
  function bcEnqueueChunkToQueue(c, buffer, byteOffset, byteLength) {
    c.queue.push({ buffer, byteOffset, byteLength });
    c.queueTotalSize += byteLength;
  }
  function bcEnqueueClonedChunkToQueue(controller, buffer, byteOffset, byteLength) {
    let cloned;
    try { cloned = cloneArrayBuffer(buffer, byteOffset, byteLength); } catch (e) { byteControllerError(controller, e); throw e; }
    bcEnqueueChunkToQueue(controller[S], cloned, 0, byteLength);
  }
  function bcEnqueueDetachedPullIntoToQueue(controller, desc) {
    if (desc.bytesFilled > 0) bcEnqueueClonedChunkToQueue(controller, desc.buffer, desc.byteOffset, desc.bytesFilled);
    bcShiftPendingPullInto(controller[S]);
  }
  function bcFillReadRequestFromQueue(controller, readRequest) {
    const c = controller[S];
    const entry = c.queue.shift();
    c.queueTotalSize -= entry.byteLength;
    bcHandleQueueDrain(controller);
    readRequest.chunkSteps(new U8(entry.buffer, entry.byteOffset, entry.byteLength));
  }
  function bcHandleQueueDrain(controller) {
    const c = controller[S];
    if (c.queueTotalSize === 0 && c.closeRequested) { bcClearAlgorithms(c); rsClose(c.stream); } else byteControllerCallPullIfNeeded(controller);
  }
  function bcProcessReadRequestsUsingQueue(controller) {
    const c = controller[S];
    const reader = c.stream[S].reader;
    while (reader[S].readRequests.length > 0) {
      if (c.queueTotalSize === 0) return;
      bcFillReadRequestFromQueue(controller, reader[S].readRequests.shift());
    }
  }
  function byteControllerError(controller, e) {
    const c = controller[S];
    if (c.stream[S].state !== 'readable') return;
    bcClearPendingPullIntos(c);
    resetQueue(c);
    bcClearAlgorithms(c);
    rsError(c.stream, e);
  }
  function byteControllerEnqueue(controller, chunk) {
    const c = controller[S];
    const stream = c.stream;
    if (c.closeRequested || stream[S].state !== 'readable') return;
    const buffer = viewBuffer(chunk);
    const byteOffset = chunk.byteOffset;
    const byteLength = chunk.byteLength;
    if (isDetached(buffer)) throw new TypeError('The chunk\'s buffer is detached');
    const transferred = transferArrayBuffer(buffer);
    if (c.pendingPullIntos.length > 0) {
      const first = c.pendingPullIntos[0];
      if (isDetached(first.buffer)) throw new TypeError('The BYOB request\'s buffer has been detached and so cannot be filled with an enqueued chunk');
      bcInvalidateBYOBRequest(c);
      first.buffer = transferArrayBuffer(first.buffer);
      if (first.readerType === 'none') bcEnqueueDetachedPullIntoToQueue(controller, first);
    }
    if (rsHasDefaultReader(stream)) {
      bcProcessReadRequestsUsingQueue(controller);
      if (rsNumReadRequests(stream) === 0) {
        bcEnqueueChunkToQueue(c, transferred, byteOffset, byteLength);
      } else {
        if (c.pendingPullIntos.length > 0) bcShiftPendingPullInto(c);
        rsFulfillReadRequest(stream, new U8(transferred, byteOffset, byteLength), false);
      }
    } else if (rsHasBYOBReader(stream)) {
      bcEnqueueChunkToQueue(c, transferred, byteOffset, byteLength);
      bcCommitAll(c, bcProcessPullIntoDescriptorsUsingQueue(controller));
    } else {
      bcEnqueueChunkToQueue(c, transferred, byteOffset, byteLength);
    }
    byteControllerCallPullIfNeeded(controller);
  }
  function byteControllerGetBYOBRequest(controller) {
    const c = controller[S];
    if (c.byobRequest === null && c.pendingPullIntos.length > 0) {
      const first = c.pendingPullIntos[0];
      const view = new U8(first.buffer, first.byteOffset + first.bytesFilled, first.byteLength - first.bytesFilled);
      const req = Object.create(ReadableStreamBYOBRequest.prototype);
      hidden(req, S, { k: 'RSBR', controller, view });
      c.byobRequest = req;
    }
    return c.byobRequest;
  }
  function bcConvertPullIntoDescriptor(desc) {
    const buffer = transferArrayBuffer(desc.buffer);
    return new desc.viewConstructor(buffer, desc.byteOffset, desc.bytesFilled / desc.elementSize);
  }
  function bcCommitPullIntoDescriptor(stream, desc) {
    const done = stream[S].state === 'closed';
    const filledView = bcConvertPullIntoDescriptor(desc);
    if (desc.readerType === 'default') rsFulfillReadRequest(stream, filledView, done);
    else rsFulfillReadIntoRequest(stream, filledView, done);
  }
  function bcFillPullIntoDescriptorFromQueue(c, desc) {
    const maxBytesToCopy = Math.min(c.queueTotalSize, desc.byteLength - desc.bytesFilled);
    const maxBytesFilled = desc.bytesFilled + maxBytesToCopy;
    let totalBytesToCopyRemaining = maxBytesToCopy;
    let ready = false;
    const remainderBytes = maxBytesFilled % desc.elementSize;
    const maxAlignedBytes = maxBytesFilled - remainderBytes;
    if (maxAlignedBytes >= desc.minimumFill) {
      totalBytesToCopyRemaining = maxAlignedBytes - desc.bytesFilled;
      ready = true;
    }
    const queue = c.queue;
    while (totalBytesToCopyRemaining > 0) {
      const head = queue[0];
      const bytesToCopy = Math.min(totalBytesToCopyRemaining, head.byteLength);
      copyBytes(desc.buffer, desc.byteOffset + desc.bytesFilled, head.buffer, head.byteOffset, bytesToCopy);
      if (head.byteLength === bytesToCopy) queue.shift();
      else { head.byteOffset += bytesToCopy; head.byteLength -= bytesToCopy; }
      c.queueTotalSize -= bytesToCopy;
      desc.bytesFilled += bytesToCopy;
      totalBytesToCopyRemaining -= bytesToCopy;
    }
    return ready;
  }
  // Returns the filled descriptors; the caller commits them once the queue
  // and the BYOB request are consistent (a patched then() can observe them).
  function bcProcessPullIntoDescriptorsUsingQueue(controller) {
    const c = controller[S];
    const filled = [];
    while (c.pendingPullIntos.length > 0) {
      if (c.queueTotalSize === 0) return filled;
      const desc = c.pendingPullIntos[0];
      if (bcFillPullIntoDescriptorFromQueue(c, desc)) {
        bcShiftPendingPullInto(c);
        filled.push(desc);
      }
    }
    return filled;
  }
  function bcCommitAll(c, filled) {
    for (const desc of filled) bcCommitPullIntoDescriptor(c.stream, desc);
  }
  function byteControllerPullInto(controller, view, min, readIntoRequest) {
    const c = controller[S];
    const stream = c.stream;
    let elementSize = 1;
    let ctor = DataViewC;
    const name = viewTypeName(view);
    if (name !== undefined) { ctor = taByName[name]; elementSize = ctor.BYTES_PER_ELEMENT; }
    const minimumFill = min * elementSize;
    const byteOffset = view.byteOffset;
    const byteLength = view.byteLength;
    let buffer;
    try { buffer = transferArrayBuffer(viewBuffer(view)); } catch (e) { readIntoRequest.errorSteps(e); return; }
    const desc = { buffer, bufferByteLength: buffer.byteLength, byteOffset, byteLength, bytesFilled: 0, minimumFill, elementSize, viewConstructor: ctor, readerType: 'byob' };
    if (c.pendingPullIntos.length > 0) {
      c.pendingPullIntos.push(desc);
      stream[S].reader[S].readIntoRequests.push(readIntoRequest);
      return;
    }
    if (stream[S].state === 'closed') {
      readIntoRequest.closeSteps(new ctor(desc.buffer, desc.byteOffset, 0));
      return;
    }
    if (c.queueTotalSize > 0) {
      if (bcFillPullIntoDescriptorFromQueue(c, desc)) {
        const filledView = bcConvertPullIntoDescriptor(desc);
        bcHandleQueueDrain(controller);
        readIntoRequest.chunkSteps(filledView);
        return;
      }
      if (c.closeRequested) {
        const e = new TypeError('Insufficient bytes to fill elements in the given buffer');
        byteControllerError(controller, e);
        readIntoRequest.errorSteps(e);
        return;
      }
    }
    c.pendingPullIntos.push(desc);
    stream[S].reader[S].readIntoRequests.push(readIntoRequest);
    byteControllerCallPullIfNeeded(controller);
  }
  function bcRespondInClosedState(c, first) {
    if (first.readerType === 'none') bcShiftPendingPullInto(c);
    const stream = c.stream;
    if (rsHasBYOBReader(stream)) {
      const filled = [];
      const total = rsNumReadIntoRequests(stream);
      while (filled.length < total) filled.push(bcShiftPendingPullInto(c));
      bcCommitAll(c, filled);
    }
  }
  function bcRespondInReadableState(controller, bytesWritten, desc) {
    const c = controller[S];
    desc.bytesFilled += bytesWritten;
    if (desc.readerType === 'none') {
      bcEnqueueDetachedPullIntoToQueue(controller, desc);
      bcCommitAll(c, bcProcessPullIntoDescriptorsUsingQueue(controller));
      return;
    }
    if (desc.bytesFilled < desc.minimumFill) return;
    bcShiftPendingPullInto(c);
    const remainderSize = desc.bytesFilled % desc.elementSize;
    if (remainderSize > 0) {
      const end = desc.byteOffset + desc.bytesFilled;
      bcEnqueueClonedChunkToQueue(controller, desc.buffer, end - remainderSize, remainderSize);
    }
    desc.bytesFilled -= remainderSize;
    bcCommitPullIntoDescriptor(c.stream, desc);
    bcCommitAll(c, bcProcessPullIntoDescriptorsUsingQueue(controller));
  }
  function bcRespondInternal(controller, bytesWritten) {
    const c = controller[S];
    const first = c.pendingPullIntos[0];
    bcInvalidateBYOBRequest(c);
    if (c.stream[S].state === 'closed') bcRespondInClosedState(c, first);
    else bcRespondInReadableState(controller, bytesWritten, first);
    byteControllerCallPullIfNeeded(controller);
  }
  function byteControllerRespond(controller, bytesWritten) {
    const c = controller[S];
    const first = c.pendingPullIntos[0];
    if (c.stream[S].state === 'closed') {
      if (bytesWritten !== 0) throw new TypeError('bytesWritten must be 0 when calling respond() on a closed stream');
    } else {
      if (bytesWritten === 0) throw new TypeError('bytesWritten must be greater than 0 when calling respond() on a readable stream');
      if (first.bytesFilled + bytesWritten > first.byteLength) throw new RangeError('bytesWritten out of range');
    }
    first.buffer = transferArrayBuffer(first.buffer);
    bcRespondInternal(controller, bytesWritten);
  }
  function byteControllerRespondWithNewView(controller, view) {
    const c = controller[S];
    const first = c.pendingPullIntos[0];
    const state = c.stream[S].state;
    if (state === 'closed') {
      if (view.byteLength !== 0) throw new TypeError('The view\'s length must be 0 when calling respondWithNewView() on a closed stream');
    } else if (view.byteLength === 0) {
      throw new TypeError('The view\'s length must be greater than 0 when calling respondWithNewView() on a readable stream');
    }
    if (first.byteOffset + first.bytesFilled !== view.byteOffset) throw new RangeError('The region specified by view does not match byobRequest');
    if (first.bufferByteLength !== viewBuffer(view).byteLength) throw new RangeError('The buffer of view has different capacity than byobRequest');
    if (first.bytesFilled + view.byteLength > first.byteLength) throw new RangeError('The region specified by view is larger than byobRequest');
    const viewByteLength = view.byteLength;
    first.buffer = transferArrayBuffer(viewBuffer(view));
    bcRespondInternal(controller, viewByteLength);
  }
  function setUpByteController(stream, controller, startAlgorithm, pullAlgorithm, cancelAlgorithm, hwm, autoAllocateChunkSize) {
    const c = {
      k: 'RBSC', stream, byobRequest: null, queue: [], queueTotalSize: 0, started: false, closeRequested: false, pullAgain: false, pulling: false,
      strategyHWM: hwm, pullAlgorithm, cancelAlgorithm, autoAllocateChunkSize, pendingPullIntos: [], cancelSteps: undefined, pullSteps: undefined, releaseSteps: undefined,
    };
    hidden(controller, S, c);
    c.cancelSteps = (reason) => {
      bcClearPendingPullIntos(c);
      resetQueue(c);
      const result = c.cancelAlgorithm(reason);
      bcClearAlgorithms(c);
      return result;
    };
    c.pullSteps = (readRequest) => {
      if (c.queueTotalSize > 0) { bcFillReadRequestFromQueue(controller, readRequest); return; }
      const size = c.autoAllocateChunkSize;
      if (size !== undefined) {
        let buffer;
        try { buffer = new ArrayBuffer(size); } catch (e) { readRequest.errorSteps(e); return; }
        c.pendingPullIntos.push({ buffer, bufferByteLength: size, byteOffset: 0, byteLength: size, bytesFilled: 0, minimumFill: 1, elementSize: 1, viewConstructor: U8, readerType: 'default' });
      }
      stream[S].reader[S].readRequests.push(readRequest);
      byteControllerCallPullIfNeeded(controller);
    };
    c.releaseSteps = () => {
      if (c.pendingPullIntos.length > 0) c.pendingPullIntos[0].readerType = 'none';
    };
    stream[S].controller = controller;
    const startResult = startAlgorithm();
    uponPromise(promiseResolve(startResult), () => {
      c.started = true;
      byteControllerCallPullIfNeeded(controller);
    }, (r) => byteControllerError(controller, r));
  }
  function setUpByteControllerFromUnderlyingSource(stream, source, dict, hwm) {
    const controller = Object.create(ReadableByteStreamController.prototype);
    const startAlgorithm = dict.start ? () => apply(dict.start, source, [controller]) : noop;
    const pullAlgorithm = dict.pull ? () => promiseCall(dict.pull, source, [controller]) : () => promiseResolve(undefined);
    const cancelAlgorithm = dict.cancel ? (reason) => promiseCall(dict.cancel, source, [reason]) : () => promiseResolve(undefined);
    const autoAllocateChunkSize = dict.autoAllocateChunkSize;
    if (autoAllocateChunkSize === 0) throw new TypeError('autoAllocateChunkSize must be greater than 0');
    setUpByteController(stream, controller, startAlgorithm, pullAlgorithm, cancelAlgorithm, hwm, autoAllocateChunkSize);
  }

  class ReadableByteStreamController {
    constructor() { ILLEGAL(); }
    get byobRequest() { if (!slotOf(this, 'RBSC')) throw notBranded('byobRequest'); return byteControllerGetBYOBRequest(this); }
    get desiredSize() { const c = slotOf(this, 'RBSC'); if (!c) throw notBranded('desiredSize'); return bcDesiredSize(c); }
    close() {
      const c = slotOf(this, 'RBSC');
      if (!c) throw notBranded('close');
      if (c.closeRequested) throw new TypeError('The stream has already been closed; do not close it again!');
      if (c.stream[S].state !== 'readable') throw new TypeError('The stream is not in the readable state and cannot be closed');
      byteControllerClose(this);
    }
    enqueue(chunk) {
      const c = slotOf(this, 'RBSC');
      if (!c) throw notBranded('enqueue');
      if (arguments.length < 1) throw new TypeError("Failed to execute 'enqueue' on 'ReadableByteStreamController': 1 argument required, but only 0 present.");
      if (!isView(chunk)) throw new TypeError("Failed to execute 'enqueue' on 'ReadableByteStreamController': parameter 1 is not of type 'ArrayBufferView'.");
      if (isShared(viewBuffer(chunk))) throw new TypeError("Failed to execute 'enqueue' on 'ReadableByteStreamController': The provided ArrayBufferView value must not be shared.");
      if (chunk.byteLength === 0) throw new TypeError('chunk must have non-zero byteLength');
      if (viewBuffer(chunk).byteLength === 0) throw new TypeError('chunk\'s buffer must have non-zero byteLength');
      if (c.closeRequested) throw new TypeError('stream is closed or draining');
      if (c.stream[S].state !== 'readable') throw new TypeError('The stream is not in the readable state and cannot be enqueued to');
      byteControllerEnqueue(this, chunk);
    }
    error(e = undefined) {
      if (!slotOf(this, 'RBSC')) throw notBranded('error');
      byteControllerError(this, e);
    }
  }
  tag(ReadableByteStreamController, 'ReadableByteStreamController');

  class ReadableStreamBYOBRequest {
    constructor() { ILLEGAL(); }
    get view() { const s = slotOf(this, 'RSBR'); if (!s) throw notBranded('view'); return s.view; }
    respond(bytesWritten) {
      const s = slotOf(this, 'RSBR');
      if (!s) throw notBranded('respond');
      if (arguments.length < 1) throw new TypeError("Failed to execute 'respond' on 'ReadableStreamBYOBRequest': 1 argument required, but only 0 present.");
      const n = enforceRangeU64(bytesWritten, "Failed to execute 'respond' on 'ReadableStreamBYOBRequest'");
      if (s.controller === undefined) throw new TypeError('This BYOB request has been invalidated');
      if (isDetached(viewBuffer(s.view))) throw new TypeError('The BYOB request\'s buffer has been detached and so cannot be used as a response');
      byteControllerRespond(s.controller, n);
    }
    respondWithNewView(view) {
      const s = slotOf(this, 'RSBR');
      if (!s) throw notBranded('respondWithNewView');
      if (arguments.length < 1 || !isView(view)) throw new TypeError("Failed to execute 'respondWithNewView' on 'ReadableStreamBYOBRequest': parameter 1 is not of type 'ArrayBufferView'.");
      if (isShared(viewBuffer(view))) throw new TypeError("Failed to execute 'respondWithNewView' on 'ReadableStreamBYOBRequest': The provided ArrayBufferView value must not be shared.");
      if (s.controller === undefined) throw new TypeError('This BYOB request has been invalidated');
      if (isDetached(viewBuffer(view))) throw new TypeError('The buffer of the view has been detached and so cannot be used as a response');
      byteControllerRespondWithNewView(s.controller, view);
    }
  }
  tag(ReadableStreamBYOBRequest, 'ReadableStreamBYOBRequest');

  // ------------------------------------------------------------ readers
  class ReadableStreamDefaultReader {
    constructor(stream) {
      if (!rsOf(stream)) throw new TypeError("Failed to construct 'ReadableStreamDefaultReader': parameter 1 is not of type 'ReadableStream'.");
      setUpDefaultReader(this, stream);
    }
    get closed() { const s = slotOf(this, 'DR'); if (!s) return promiseReject(notBranded('closed')); return s.closed.promise; }
    cancel(reason = undefined) {
      const s = slotOf(this, 'DR');
      if (!s) return promiseReject(notBranded('cancel'));
      if (s.stream === undefined) return promiseReject(new TypeError('This readable stream reader has been released and cannot be used to cancel its previous owner stream'));
      return rsCancel(s.stream, reason);
    }
    read() {
      const s = slotOf(this, 'DR');
      if (!s) return promiseReject(notBranded('read'));
      if (s.stream === undefined) return promiseReject(new TypeError('This readable stream reader has been released and cannot be used to read from its previous owner stream'));
      const request = new PromiseReadRequest();
      defaultReaderRead(this, request);
      return request.promise;
    }
    releaseLock() {
      const s = slotOf(this, 'DR');
      if (!s) throw notBranded('releaseLock');
      if (s.stream === undefined) return;
      defaultReaderRelease(this);
    }
  }
  tag(ReadableStreamDefaultReader, 'ReadableStreamDefaultReader');
  class ReadableStreamBYOBReader {
    constructor(stream) {
      if (!rsOf(stream)) throw new TypeError("Failed to construct 'ReadableStreamBYOBReader': parameter 1 is not of type 'ReadableStream'.");
      setUpBYOBReader(this, stream);
    }
    get closed() { const s = slotOf(this, 'BYOBR'); if (!s) return promiseReject(notBranded('closed')); return s.closed.promise; }
    cancel(reason = undefined) {
      const s = slotOf(this, 'BYOBR');
      if (!s) return promiseReject(notBranded('cancel'));
      if (s.stream === undefined) return promiseReject(new TypeError('This readable stream reader has been released and cannot be used to cancel its previous owner stream'));
      return rsCancel(s.stream, reason);
    }
    read(view, options = {}) {
      const s = slotOf(this, 'BYOBR');
      if (!s) return promiseReject(notBranded('read'));
      let min;
      try {
        if (!isView(view)) throw new TypeError("Failed to execute 'read' on 'ReadableStreamBYOBReader': parameter 1 is not of type 'ArrayBufferView'.");
        const o = dictObject(options, "Failed to execute 'read' on 'ReadableStreamBYOBReader': The options");
        const m = o === undefined ? undefined : o.min;
        min = m === undefined ? 1 : enforceRangeU64(m, "Failed to execute 'read' on 'ReadableStreamBYOBReader': min");
      } catch (e) { return promiseReject(e); }
      const buffer = viewBuffer(view);
      if (isShared(buffer)) return promiseReject(new TypeError("Failed to execute 'read' on 'ReadableStreamBYOBReader': The provided ArrayBufferView value must not be shared."));
      if (view.byteLength === 0) return promiseReject(new TypeError("Failed to execute 'read' on 'ReadableStreamBYOBReader': This readable stream reader cannot read into an empty view."));
      if (buffer.byteLength === 0) return promiseReject(new TypeError("Failed to execute 'read' on 'ReadableStreamBYOBReader': The view's buffer must have non-zero byteLength."));
      if (isDetached(buffer)) return promiseReject(new TypeError("Failed to execute 'read' on 'ReadableStreamBYOBReader': The view's buffer has been detached."));
      if (min === 0) return promiseReject(new TypeError("Failed to execute 'read' on 'ReadableStreamBYOBReader': options.min must be greater than 0."));
      if (viewTypeName(view) !== undefined) {
        if (min > apply(taGetLength, view, [])) return promiseReject(new RangeError("Failed to execute 'read' on 'ReadableStreamBYOBReader': options.min must be less than or equal to view's length."));
      } else if (min > view.byteLength) {
        return promiseReject(new RangeError("Failed to execute 'read' on 'ReadableStreamBYOBReader': options.min must be less than or equal to view's byteLength."));
      }
      if (s.stream === undefined) return promiseReject(new TypeError('This readable stream reader has been released and cannot be used to read from its previous owner stream'));
      const request = new PromiseReadRequest();
      byobReaderRead(this, view, min, request);
      return request.promise;
    }
    releaseLock() {
      const s = slotOf(this, 'BYOBR');
      if (!s) throw notBranded('releaseLock');
      if (s.stream === undefined) return;
      byobReaderRelease(this);
    }
  }
  tag(ReadableStreamBYOBReader, 'ReadableStreamBYOBReader');

  // ------------------------------------------------------------ WritableStream
  const wsOf = (o) => slotOf(o, 'WS') && o;
  const isWSLocked = (stream) => stream[S].writer !== undefined;
  const wsCloseQueuedOrInFlight = (stream) => stream[S].closeRequest !== undefined || stream[S].inFlightCloseRequest !== undefined;
  const wsHasOperationMarkedInFlight = (stream) => stream[S].inFlightWriteRequest !== undefined || stream[S].inFlightCloseRequest !== undefined;
  const CLOSE_SENTINEL = { close: true };

  class WritableStream {
    constructor(underlyingSink = undefined, strategy = {}) {
      if (underlyingSink === null) throw new TypeError("Failed to construct 'WritableStream': The underlying sink is null.");
      const raw = underlyingSink;
      const strat = queuingStrategyDict(strategy, 'WritableStream');
      const sink = dictObject(underlyingSink, "Failed to construct 'WritableStream': The underlying sink");
      const dict = { abort: undefined, close: undefined, start: undefined, type: undefined, write: undefined };
      if (sink !== undefined) {
        dict.abort = callbackMember(sink, 'abort', 'underlyingSink');
        dict.close = callbackMember(sink, 'close', 'underlyingSink');
        dict.start = callbackMember(sink, 'start', 'underlyingSink');
        dict.type = sink.type;
        dict.write = callbackMember(sink, 'write', 'underlyingSink');
      }
      if (dict.type !== undefined) throw new RangeError("Failed to construct 'WritableStream': Invalid type is specified");
      hidden(this, S, {
        k: 'WS', state: 'writable', storedError: undefined, writer: undefined, controller: undefined, inFlightWriteRequest: undefined, closeRequest: undefined,
        inFlightCloseRequest: undefined, pendingAbortRequest: undefined, backpressure: false, writeRequests: [],
      });
      const sizeAlgorithm = extractSizeAlgorithm(strat);
      const hwm = extractHighWaterMark(strat, 1);
      setUpWritableControllerFromUnderlyingSink(this, raw, dict, hwm, sizeAlgorithm);
    }
    get locked() { if (!wsOf(this)) throw notBranded('locked'); return isWSLocked(this); }
    abort(reason = undefined) {
      if (!wsOf(this)) return promiseReject(notBranded('abort'));
      if (isWSLocked(this)) return promiseReject(new TypeError('Cannot abort a stream that already has a writer'));
      return wsAbort(this, reason);
    }
    close() {
      if (!wsOf(this)) return promiseReject(notBranded('close'));
      if (isWSLocked(this)) return promiseReject(new TypeError('Cannot close a stream that already has a writer'));
      if (wsCloseQueuedOrInFlight(this)) return promiseReject(new TypeError('Cannot close an already-closing stream'));
      return wsClose(this);
    }
    getWriter() {
      if (!wsOf(this)) throw notBranded('getWriter');
      return acquireWritableWriter(this);
    }
  }
  tag(WritableStream, 'WritableStream');

  function createWritableStream(startAlgorithm, writeAlgorithm, closeAlgorithm, abortAlgorithm, hwm = 1, sizeAlgorithm = () => 1) {
    const stream = Object.create(WritableStream.prototype);
    hidden(stream, S, {
      k: 'WS', state: 'writable', storedError: undefined, writer: undefined, controller: undefined, inFlightWriteRequest: undefined, closeRequest: undefined,
      inFlightCloseRequest: undefined, pendingAbortRequest: undefined, backpressure: false, writeRequests: [],
    });
    const controller = Object.create(WritableStreamDefaultController.prototype);
    setUpWritableController(stream, controller, startAlgorithm, writeAlgorithm, closeAlgorithm, abortAlgorithm, hwm, sizeAlgorithm);
    return stream;
  }
  function acquireWritableWriter(stream) {
    const writer = Object.create(WritableStreamDefaultWriter.prototype);
    setUpWriter(writer, stream);
    return writer;
  }
  function wsAbort(stream, reason) {
    const st = stream[S];
    if (st.state === 'closed' || st.state === 'errored') return promiseResolve(undefined);
    st.controller[S].abortController.abort(reason);
    if (st.state === 'closed' || st.state === 'errored') return promiseResolve(undefined);
    if (st.pendingAbortRequest !== undefined) return st.pendingAbortRequest.promise.promise;
    let wasAlreadyErroring = false;
    if (st.state === 'erroring') { wasAlreadyErroring = true; reason = undefined; }
    const promise = newCap();
    st.pendingAbortRequest = { promise, reason, wasAlreadyErroring };
    if (!wasAlreadyErroring) wsStartErroring(stream, reason);
    return promise.promise;
  }
  function wsClose(stream) {
    const st = stream[S];
    if (st.state === 'closed' || st.state === 'errored') return promiseReject(new TypeError('The stream has already been closed or errored'));
    const closePromise = newCap();
    st.closeRequest = closePromise;
    const writer = st.writer;
    if (writer !== undefined && st.backpressure && st.state === 'writable') writer[S].ready.resolve(undefined);
    writableControllerClose(st.controller);
    return closePromise.promise;
  }
  function wsAddWriteRequest(stream) {
    const promise = newCap();
    stream[S].writeRequests.push(promise);
    return promise.promise;
  }
  function wsDealWithRejection(stream, error) {
    if (stream[S].state === 'writable') { wsStartErroring(stream, error); return; }
    wsFinishErroring(stream);
  }
  function wsStartErroring(stream, reason) {
    const st = stream[S];
    const controller = st.controller;
    st.state = 'erroring';
    st.storedError = reason;
    const writer = st.writer;
    if (writer !== undefined) writerEnsureReadyPromiseRejected(writer, reason);
    if (!wsHasOperationMarkedInFlight(stream) && controller[S].started) wsFinishErroring(stream);
  }
  function wsFinishErroring(stream) {
    const st = stream[S];
    st.state = 'errored';
    resetQueue(st.controller[S]);
    const storedError = st.storedError;
    const reqs = st.writeRequests;
    st.writeRequests = [];
    for (const r of reqs) r.reject(storedError);
    if (st.pendingAbortRequest === undefined) { wsRejectCloseAndClosedPromiseIfNeeded(stream); return; }
    const abortRequest = st.pendingAbortRequest;
    st.pendingAbortRequest = undefined;
    if (abortRequest.wasAlreadyErroring) {
      abortRequest.promise.reject(storedError);
      wsRejectCloseAndClosedPromiseIfNeeded(stream);
      return;
    }
    const promise = st.controller[S].abortSteps(abortRequest.reason);
    uponPromise(promise, () => {
      abortRequest.promise.resolve(undefined);
      wsRejectCloseAndClosedPromiseIfNeeded(stream);
    }, (reason) => {
      abortRequest.promise.reject(reason);
      wsRejectCloseAndClosedPromiseIfNeeded(stream);
    });
  }
  function wsFinishInFlightWrite(stream) {
    stream[S].inFlightWriteRequest.resolve(undefined);
    stream[S].inFlightWriteRequest = undefined;
  }
  function wsFinishInFlightWriteWithError(stream, error) {
    stream[S].inFlightWriteRequest.reject(error);
    stream[S].inFlightWriteRequest = undefined;
    wsDealWithRejection(stream, error);
  }
  function wsFinishInFlightClose(stream) {
    const st = stream[S];
    st.inFlightCloseRequest.resolve(undefined);
    st.inFlightCloseRequest = undefined;
    if (st.state === 'erroring') {
      st.storedError = undefined;
      if (st.pendingAbortRequest !== undefined) {
        st.pendingAbortRequest.promise.resolve(undefined);
        st.pendingAbortRequest = undefined;
      }
    }
    st.state = 'closed';
    const writer = st.writer;
    if (writer !== undefined) writer[S].closed.resolve(undefined);
  }
  function wsFinishInFlightCloseWithError(stream, error) {
    const st = stream[S];
    st.inFlightCloseRequest.reject(error);
    st.inFlightCloseRequest = undefined;
    if (st.pendingAbortRequest !== undefined) {
      st.pendingAbortRequest.promise.reject(error);
      st.pendingAbortRequest = undefined;
    }
    wsDealWithRejection(stream, error);
  }
  function wsMarkCloseRequestInFlight(stream) {
    stream[S].inFlightCloseRequest = stream[S].closeRequest;
    stream[S].closeRequest = undefined;
  }
  function wsMarkFirstWriteRequestInFlight(stream) {
    stream[S].inFlightWriteRequest = stream[S].writeRequests.shift();
  }
  function wsRejectCloseAndClosedPromiseIfNeeded(stream) {
    const st = stream[S];
    if (st.closeRequest !== undefined) {
      st.closeRequest.reject(st.storedError);
      st.closeRequest = undefined;
    }
    const writer = st.writer;
    if (writer !== undefined) {
      writer[S].closed.reject(st.storedError);
      setHandled(writer[S].closed.promise);
    }
  }
  function wsUpdateBackpressure(stream, backpressure) {
    const st = stream[S];
    const writer = st.writer;
    if (writer !== undefined && backpressure !== st.backpressure) {
      if (backpressure) writer[S].ready = newTrackedCap();
      else writer[S].ready.resolve(undefined);
    }
    st.backpressure = backpressure;
  }

  // Writer
  function setUpWriter(writer, stream) {
    if (isWSLocked(stream)) throw new TypeError('This stream has already been locked for exclusive writing by another writer');
    const w = { k: 'WSDW', stream, closed: undefined, ready: undefined };
    hidden(writer, S, w);
    stream[S].writer = writer;
    const state = stream[S].state;
    if (state === 'writable') {
      w.ready = newTrackedCap();
      if (!wsCloseQueuedOrInFlight(stream) && stream[S].backpressure) { /* pending */ } else w.ready.resolve(undefined);
      w.closed = newTrackedCap();
    } else if (state === 'erroring') {
      w.ready = newTrackedCap();
      w.ready.reject(stream[S].storedError);
      setHandled(w.ready.promise);
      w.closed = newTrackedCap();
    } else if (state === 'closed') {
      w.ready = newTrackedCap();
      w.ready.resolve(undefined);
      w.closed = newTrackedCap();
      w.closed.resolve(undefined);
    } else {
      const storedError = stream[S].storedError;
      w.ready = newTrackedCap();
      w.ready.reject(storedError);
      setHandled(w.ready.promise);
      w.closed = newTrackedCap();
      w.closed.reject(storedError);
      setHandled(w.closed.promise);
    }
  }
  function writerCloseWithErrorPropagation(writer) {
    const stream = writer[S].stream;
    const state = stream[S].state;
    if (wsCloseQueuedOrInFlight(stream) || state === 'closed') return promiseResolve(undefined);
    if (state === 'errored') return promiseReject(stream[S].storedError);
    return wsClose(stream);
  }
  function writerEnsureClosedPromiseRejected(writer, error) {
    const w = writer[S];
    if (!w.closed.settled) w.closed.reject(error);
    else w.closed = { promise: promiseReject(error), settled: true, resolve: noop, reject: noop };
    setHandled(w.closed.promise);
  }
  function writerEnsureReadyPromiseRejected(writer, error) {
    const w = writer[S];
    if (!w.ready.settled) w.ready.reject(error);
    else w.ready = { promise: promiseReject(error), settled: true, resolve: noop, reject: noop };
    setHandled(w.ready.promise);
  }
  function writerGetDesiredSize(writer) {
    const stream = writer[S].stream;
    const state = stream[S].state;
    if (state === 'errored' || state === 'erroring') return null;
    if (state === 'closed') return 0;
    const c = stream[S].controller[S];
    return c.strategyHWM - c.queueTotalSize;
  }
  function writerRelease(writer) {
    const w = writer[S];
    const stream = w.stream;
    const releasedError = new TypeError('Writer was released');
    writerEnsureReadyPromiseRejected(writer, releasedError);
    writerEnsureClosedPromiseRejected(writer, releasedError);
    stream[S].writer = undefined;
    w.stream = undefined;
  }
  function writerWrite(writer, chunk) {
    const stream = writer[S].stream;
    const controller = stream[S].controller;
    const chunkSize = writableControllerGetChunkSize(controller, chunk);
    if (stream !== writer[S].stream) return promiseReject(new TypeError('Writer was released during the size algorithm'));
    const state = stream[S].state;
    if (state === 'errored') return promiseReject(stream[S].storedError);
    if (wsCloseQueuedOrInFlight(stream) || state === 'closed') return promiseReject(new TypeError('The stream is closing or closed and cannot be written to'));
    if (state === 'erroring') return promiseReject(stream[S].storedError);
    const promise = wsAddWriteRequest(stream);
    writableControllerWrite(controller, chunk, chunkSize);
    return promise;
  }

  class WritableStreamDefaultWriter {
    constructor(stream) {
      if (!wsOf(stream)) throw new TypeError("Failed to construct 'WritableStreamDefaultWriter': parameter 1 is not of type 'WritableStream'.");
      setUpWriter(this, stream);
    }
    get closed() { const w = slotOf(this, 'WSDW'); if (!w) return promiseReject(notBranded('closed')); return w.closed.promise; }
    get desiredSize() {
      const w = slotOf(this, 'WSDW');
      if (!w) throw notBranded('desiredSize');
      if (w.stream === undefined) throw new TypeError('This writable stream writer has been released and cannot be used to monitor the stream\'s state');
      return writerGetDesiredSize(this);
    }
    get ready() { const w = slotOf(this, 'WSDW'); if (!w) return promiseReject(notBranded('ready')); return w.ready.promise; }
    abort(reason = undefined) {
      const w = slotOf(this, 'WSDW');
      if (!w) return promiseReject(notBranded('abort'));
      if (w.stream === undefined) return promiseReject(new TypeError('This writable stream writer has been released and cannot be used to abort its previous owner stream'));
      return wsAbort(w.stream, reason);
    }
    close() {
      const w = slotOf(this, 'WSDW');
      if (!w) return promiseReject(notBranded('close'));
      const stream = w.stream;
      if (stream === undefined) return promiseReject(new TypeError('This writable stream writer has been released and cannot be used to close its previous owner stream'));
      if (wsCloseQueuedOrInFlight(stream)) return promiseReject(new TypeError('Cannot close an already-closing stream'));
      return wsClose(stream);
    }
    releaseLock() {
      const w = slotOf(this, 'WSDW');
      if (!w) throw notBranded('releaseLock');
      if (w.stream === undefined) return;
      writerRelease(this);
    }
    write(chunk = undefined) {
      const w = slotOf(this, 'WSDW');
      if (!w) return promiseReject(notBranded('write'));
      if (w.stream === undefined) return promiseReject(new TypeError('This writable stream writer has been released and cannot be used to write to its previous owner stream'));
      return writerWrite(this, chunk);
    }
  }
  tag(WritableStreamDefaultWriter, 'WritableStreamDefaultWriter');

  // Controller
  class WritableStreamDefaultController {
    constructor() { ILLEGAL(); }
    get signal() { const c = slotOf(this, 'WSDC'); if (!c) throw notBranded('signal'); return c.abortController.signal; }
    error(e = undefined) {
      const c = slotOf(this, 'WSDC');
      if (!c) throw notBranded('error');
      if (c.stream[S].state !== 'writable') return;
      writableControllerError(this, e);
    }
  }
  tag(WritableStreamDefaultController, 'WritableStreamDefaultController');

  function setUpWritableController(stream, controller, startAlgorithm, writeAlgorithm, closeAlgorithm, abortAlgorithm, hwm, sizeAlgorithm) {
    const c = {
      k: 'WSDC', stream, queue: [], queueTotalSize: 0, started: false, strategyHWM: hwm, strategySizeAlgorithm: sizeAlgorithm,
      writeAlgorithm, closeAlgorithm, abortAlgorithm, abortController: new g.AbortController(), abortSteps: undefined,
    };
    hidden(controller, S, c);
    stream[S].controller = controller;
    c.abortSteps = (reason) => {
      const result = c.abortAlgorithm(reason);
      writableControllerClearAlgorithms(c);
      return result;
    };
    wsUpdateBackpressure(stream, writableControllerGetBackpressure(c));
    const startResult = startAlgorithm();
    uponPromise(promiseResolve(startResult), () => {
      c.started = true;
      writableControllerAdvanceQueueIfNeeded(controller);
    }, (r) => {
      c.started = true;
      wsDealWithRejection(stream, r);
    });
  }
  function setUpWritableControllerFromUnderlyingSink(stream, sink, dict, hwm, sizeAlgorithm) {
    const controller = Object.create(WritableStreamDefaultController.prototype);
    const startAlgorithm = dict.start ? () => apply(dict.start, sink, [controller]) : noop;
    const writeAlgorithm = dict.write ? (chunk) => promiseCall(dict.write, sink, [chunk, controller]) : () => promiseResolve(undefined);
    const closeAlgorithm = dict.close ? () => promiseCall(dict.close, sink, []) : () => promiseResolve(undefined);
    const abortAlgorithm = dict.abort ? (reason) => promiseCall(dict.abort, sink, [reason]) : () => promiseResolve(undefined);
    setUpWritableController(stream, controller, startAlgorithm, writeAlgorithm, closeAlgorithm, abortAlgorithm, hwm, sizeAlgorithm);
  }
  function writableControllerClearAlgorithms(c) {
    c.writeAlgorithm = undefined;
    c.closeAlgorithm = undefined;
    c.abortAlgorithm = undefined;
    c.strategySizeAlgorithm = undefined;
  }
  function writableControllerClose(controller) {
    const c = controller[S];
    enqueueValueWithSize(c, CLOSE_SENTINEL, 0);
    writableControllerAdvanceQueueIfNeeded(controller);
  }
  function writableControllerGetChunkSize(controller, chunk) {
    const c = controller[S];
    if (c.strategySizeAlgorithm === undefined) return 1;
    try { return c.strategySizeAlgorithm(chunk); } catch (e) {
      writableControllerErrorIfNeeded(controller, e);
      return 1;
    }
  }
  const writableControllerGetBackpressure = (c) => c.strategyHWM - c.queueTotalSize <= 0;
  function writableControllerWrite(controller, chunk, chunkSize) {
    const c = controller[S];
    try { enqueueValueWithSize(c, chunk, chunkSize); } catch (e) {
      writableControllerErrorIfNeeded(controller, e);
      return;
    }
    const stream = c.stream;
    if (!wsCloseQueuedOrInFlight(stream) && stream[S].state === 'writable') wsUpdateBackpressure(stream, writableControllerGetBackpressure(c));
    writableControllerAdvanceQueueIfNeeded(controller);
  }
  function writableControllerAdvanceQueueIfNeeded(controller) {
    const c = controller[S];
    const stream = c.stream;
    if (!c.started) return;
    if (stream[S].inFlightWriteRequest !== undefined) return;
    const state = stream[S].state;
    if (state === 'erroring') { wsFinishErroring(stream); return; }
    if (c.queue.length === 0) return;
    const value = peekQueueValue(c);
    if (value === CLOSE_SENTINEL) writableControllerProcessClose(controller);
    else writableControllerProcessWrite(controller, value);
  }
  function writableControllerErrorIfNeeded(controller, error) {
    if (controller[S].stream[S].state === 'writable') writableControllerError(controller, error);
  }
  function writableControllerProcessClose(controller) {
    const c = controller[S];
    const stream = c.stream;
    wsMarkCloseRequestInFlight(stream);
    dequeueValue(c);
    const sinkClosePromise = c.closeAlgorithm();
    writableControllerClearAlgorithms(c);
    uponPromise(sinkClosePromise, () => wsFinishInFlightClose(stream), (reason) => wsFinishInFlightCloseWithError(stream, reason));
  }
  function writableControllerProcessWrite(controller, chunk) {
    const c = controller[S];
    const stream = c.stream;
    wsMarkFirstWriteRequestInFlight(stream);
    const sinkWritePromise = c.writeAlgorithm(chunk);
    uponPromise(sinkWritePromise, () => {
      wsFinishInFlightWrite(stream);
      const state = stream[S].state;
      dequeueValue(c);
      if (!wsCloseQueuedOrInFlight(stream) && state === 'writable') wsUpdateBackpressure(stream, writableControllerGetBackpressure(c));
      writableControllerAdvanceQueueIfNeeded(controller);
    }, (reason) => {
      if (stream[S].state === 'writable') writableControllerClearAlgorithms(c);
      wsFinishInFlightWriteWithError(stream, reason);
    });
  }
  function writableControllerError(controller, error) {
    const c = controller[S];
    writableControllerClearAlgorithms(c);
    wsStartErroring(c.stream, error);
  }

  // ----------------------------------------------------------- TransformStream
  class TransformStream {
    constructor(transformer = undefined, writableStrategy = {}, readableStrategy = {}) {
      if (transformer === null) throw new TypeError("Failed to construct 'TransformStream': The transformer is null.");
      const raw = transformer;
      const wStrat = queuingStrategyDict(writableStrategy, 'TransformStream writable');
      const rStrat = queuingStrategyDict(readableStrategy, 'TransformStream readable');
      const t = dictObject(transformer, "Failed to construct 'TransformStream': The transformer");
      const dict = { cancel: undefined, flush: undefined, readableType: undefined, start: undefined, transform: undefined, writableType: undefined };
      if (t !== undefined) {
        dict.cancel = callbackMember(t, 'cancel', 'transformer');
        dict.flush = callbackMember(t, 'flush', 'transformer');
        dict.readableType = t.readableType;
        dict.start = callbackMember(t, 'start', 'transformer');
        dict.transform = callbackMember(t, 'transform', 'transformer');
        dict.writableType = t.writableType;
      }
      if (dict.readableType !== undefined) throw new RangeError("Failed to construct 'TransformStream': Invalid readableType is specified");
      if (dict.writableType !== undefined) throw new RangeError("Failed to construct 'TransformStream': Invalid writableType is specified");
      const readableHWM = extractHighWaterMark(rStrat, 0);
      const readableSize = extractSizeAlgorithm(rStrat);
      const writableHWM = extractHighWaterMark(wStrat, 1);
      const writableSize = extractSizeAlgorithm(wStrat);
      const startPromise = newCap();
      const ts = { k: 'TS', readable: undefined, writable: undefined, backpressure: undefined, backpressureChangePromise: undefined, controller: undefined };
      hidden(this, S, ts);
      initializeTransformStream(this, startPromise, writableHWM, writableSize, readableHWM, readableSize);
      setUpTransformControllerFromTransformer(this, raw, dict);
      if (dict.start) startPromise.resolve(apply(dict.start, raw, [ts.controller]));
      else startPromise.resolve(undefined);
    }
    get readable() { const s = slotOf(this, 'TS'); if (!s) throw notBranded('readable'); return s.readable; }
    get writable() { const s = slotOf(this, 'TS'); if (!s) throw notBranded('writable'); return s.writable; }
  }
  tag(TransformStream, 'TransformStream');

  function initializeTransformStream(stream, startPromise, writableHWM, writableSize, readableHWM, readableSize) {
    const ts = stream[S];
    const startAlgorithm = () => startPromise.promise;
    const writableStart = () => uponPromise(startPromise.promise, () => undefined);
    ts.writable = createWritableStream(writableStart, (chunk) => tsSinkWrite(stream, chunk), () => tsSinkClose(stream), (reason) => tsSinkAbort(stream, reason), writableHWM, writableSize);
    ts.readable = createReadableStream(startAlgorithm, () => tsSourcePull(stream), (reason) => tsSourceCancel(stream, reason), readableHWM, readableSize);
    ts.backpressure = undefined;
    ts.backpressureChangePromise = undefined;
    tsSetBackpressure(stream, true);
    ts.controller = undefined;
  }
  function tsError(stream, e) {
    defaultControllerError(stream[S].readable[S].controller, e);
    tsErrorWritableAndUnblockWrite(stream, e);
  }
  function tsErrorWritableAndUnblockWrite(stream, e) {
    tdcClearAlgorithms(stream[S].controller[S]);
    writableControllerErrorIfNeeded(stream[S].writable[S].controller, e);
    tsUnblockWrite(stream);
  }
  function tsUnblockWrite(stream) {
    if (stream[S].backpressure === true) tsSetBackpressure(stream, false);
  }
  function tsSetBackpressure(stream, backpressure) {
    const ts = stream[S];
    if (ts.backpressureChangePromise !== undefined) ts.backpressureChangePromise.resolve(undefined);
    ts.backpressureChangePromise = newCap();
    ts.backpressure = backpressure;
  }
  function setUpTransformControllerFromTransformer(stream, transformer, dict) {
    const controller = Object.create(TransformStreamDefaultController.prototype);
    const c = { k: 'TSDC', stream, transformAlgorithm: undefined, flushAlgorithm: undefined, cancelAlgorithm: undefined, finishPromise: undefined };
    hidden(controller, S, c);
    c.transformAlgorithm = dict.transform
      ? (chunk) => promiseCall(dict.transform, transformer, [chunk, controller])
      : (chunk) => {
        try { tdcEnqueue(controller, chunk); } catch (e) { return promiseReject(e); }
        return promiseResolve(undefined);
      };
    c.flushAlgorithm = dict.flush ? () => promiseCall(dict.flush, transformer, [controller]) : () => promiseResolve(undefined);
    c.cancelAlgorithm = dict.cancel ? (reason) => promiseCall(dict.cancel, transformer, [reason]) : () => promiseResolve(undefined);
    stream[S].controller = controller;
  }
  function tdcClearAlgorithms(c) {
    c.transformAlgorithm = undefined;
    c.flushAlgorithm = undefined;
    c.cancelAlgorithm = undefined;
  }
  function tdcEnqueue(controller, chunk) {
    const stream = controller[S].stream;
    const readableController = stream[S].readable[S].controller;
    if (!dcCanCloseOrEnqueue(readableController[S])) throw new TypeError('Readable side is not in a state that permits enqueue');
    try { defaultControllerEnqueue(readableController, chunk); } catch (e) {
      tsErrorWritableAndUnblockWrite(stream, e);
      throw stream[S].readable[S].storedError;
    }
    const backpressure = !dcShouldCallPull(readableController[S]);
    if (backpressure !== stream[S].backpressure) tsSetBackpressure(stream, true);
  }
  function tdcPerformTransform(controller, chunk) {
    const c = controller[S];
    const transformPromise = c.transformAlgorithm(chunk);
    if (c.onTransformFailed === undefined) c.onTransformFailed = (r) => { tsError(c.stream, r); throw r; };
    return uponPromise(transformPromise, undefined, c.onTransformFailed);
  }
  function tdcTerminate(controller) {
    const stream = controller[S].stream;
    defaultControllerClose(stream[S].readable[S].controller);
    tsErrorWritableAndUnblockWrite(stream, new TypeError('TransformStream terminated'));
  }
  function tsSinkWrite(stream, chunk) {
    const ts = stream[S];
    const controller = ts.controller;
    if (ts.backpressure) {
      const bcp = ts.backpressureChangePromise.promise;
      return uponPromise(bcp, () => {
        const writable = ts.writable;
        if (writable[S].state === 'erroring') throw writable[S].storedError;
        return tdcPerformTransform(controller, chunk);
      });
    }
    return tdcPerformTransform(controller, chunk);
  }
  function tsSinkAbort(stream, reason) {
    const ts = stream[S];
    const c = ts.controller[S];
    if (c.finishPromise !== undefined) return c.finishPromise.promise;
    const readable = ts.readable;
    c.finishPromise = newCap();
    const cancelPromise = c.cancelAlgorithm(reason);
    tdcClearAlgorithms(c);
    uponPromise(cancelPromise, () => {
      if (readable[S].state === 'errored') c.finishPromise.reject(readable[S].storedError);
      else { defaultControllerError(readable[S].controller, reason); c.finishPromise.resolve(undefined); }
    }, (r) => {
      defaultControllerError(readable[S].controller, r);
      c.finishPromise.reject(r);
    });
    return c.finishPromise.promise;
  }
  function tsSinkClose(stream) {
    const ts = stream[S];
    const c = ts.controller[S];
    if (c.finishPromise !== undefined) return c.finishPromise.promise;
    const readable = ts.readable;
    c.finishPromise = newCap();
    const flushPromise = c.flushAlgorithm();
    tdcClearAlgorithms(c);
    uponPromise(flushPromise, () => {
      if (readable[S].state === 'errored') c.finishPromise.reject(readable[S].storedError);
      else { defaultControllerClose(readable[S].controller); c.finishPromise.resolve(undefined); }
    }, (r) => {
      defaultControllerError(readable[S].controller, r);
      c.finishPromise.reject(r);
    });
    return c.finishPromise.promise;
  }
  function tsSourceCancel(stream, reason) {
    const ts = stream[S];
    const c = ts.controller[S];
    if (c.finishPromise !== undefined) return c.finishPromise.promise;
    const writable = ts.writable;
    c.finishPromise = newCap();
    const cancelPromise = c.cancelAlgorithm(reason);
    tdcClearAlgorithms(c);
    uponPromise(cancelPromise, () => {
      if (writable[S].state === 'errored') c.finishPromise.reject(writable[S].storedError);
      else {
        writableControllerErrorIfNeeded(writable[S].controller, reason);
        tsUnblockWrite(stream);
        c.finishPromise.resolve(undefined);
      }
    }, (r) => {
      writableControllerErrorIfNeeded(writable[S].controller, r);
      tsUnblockWrite(stream);
      c.finishPromise.reject(r);
    });
    return c.finishPromise.promise;
  }
  function tsSourcePull(stream) {
    tsSetBackpressure(stream, false);
    return stream[S].backpressureChangePromise.promise;
  }
  class TransformStreamDefaultController {
    constructor() { ILLEGAL(); }
    get desiredSize() {
      const c = slotOf(this, 'TSDC');
      if (!c) throw notBranded('desiredSize');
      return dcDesiredSize(c.stream[S].readable[S].controller[S]);
    }
    enqueue(chunk = undefined) {
      if (!slotOf(this, 'TSDC')) throw notBranded('enqueue');
      tdcEnqueue(this, chunk);
    }
    error(reason = undefined) {
      const c = slotOf(this, 'TSDC');
      if (!c) throw notBranded('error');
      tsError(c.stream, reason);
    }
    terminate() {
      if (!slotOf(this, 'TSDC')) throw notBranded('terminate');
      tdcTerminate(this);
    }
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
    const buffer = N.isArrayBuffer(chunk);
    // Web IDL copies a detached BufferSource as no bytes.
    if ((buffer || ArrayBuffer.isView(chunk)) && N.bufferSourceDetached(chunk)) return new Uint8Array(0);
    if (buffer) return new Uint8Array(chunk);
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

  // ------------------------------------------------- transferable streams
  // A transferred stream keeps running in the sending realm: it is piped
  // through a MessageChannel whose other end becomes the received stream
  // (cross-realm transform streams of the Streams specification). The
  // transfer record travels through the structured clone codec as a small
  // id into a per-realm table.
  const dataCloneError = (m) => new g.DOMException(m, 'DataCloneError');
  let portPost, portClose;
  const portApi = () => {
    if (!portPost) { portPost = g.MessagePort.prototype.postMessage; portClose = g.MessagePort.prototype.close; }
  };
  const packAndPost = (port, type, value) => { portApi(); apply(portPost, port, [{ __proto__: null, type, value }]); };
  const sendError = (port, error) => { try { packAndPost(port, 'error', error); } catch (e) { /* the port is gone */ } };
  const packAndPostHandlingError = (port, type, value) => {
    try { packAndPost(port, type, value); } catch (e) { sendError(port, e); throw e; }
  };
  const disentangle = (port) => { portApi(); apply(portClose, port, []); };
  function setUpCrossRealmReadable(stream, port) {
    const controller = Object.create(ReadableStreamDefaultController.prototype);
    port.addEventListener('message', (event) => {
      const data = event.data;
      if (!isObject(data)) return;
      if (data.type === 'chunk') { try { defaultControllerEnqueue(controller, data.value); } catch (e) { /* closed meanwhile */ } }
      else if (data.type === 'close') { defaultControllerClose(controller); disentangle(port); }
      else if (data.type === 'error') { defaultControllerError(controller, data.value); disentangle(port); }
    });
    port.addEventListener('messageerror', () => {
      const error = dataCloneError('A message of the transferred stream could not be deserialized');
      sendError(port, error);
      defaultControllerError(controller, error);
      disentangle(port);
    });
    port.start();
    const pull = () => { packAndPost(port, 'pull', undefined); return promiseResolve(undefined); };
    const cancel = (reason) => {
      try { packAndPostHandlingError(port, 'error', reason); } catch (e) { disentangle(port); return promiseReject(e); }
      disentangle(port);
      return promiseResolve(undefined);
    };
    setUpDefaultController(stream, controller, noop, pull, cancel, 0, () => 1);
  }
  function setUpCrossRealmWritable(stream, port) {
    const controller = Object.create(WritableStreamDefaultController.prototype);
    let backpressurePromise = newCap();
    const release = () => { if (backpressurePromise !== undefined) { backpressurePromise.resolve(undefined); backpressurePromise = undefined; } };
    port.addEventListener('message', (event) => {
      const data = event.data;
      if (!isObject(data)) return;
      if (data.type === 'pull') release();
      else if (data.type === 'error') {
        writableControllerErrorIfNeeded(controller, data.value);
        release();
        disentangle(port);
      }
    });
    port.addEventListener('messageerror', () => {
      const error = dataCloneError('A message of the transferred stream could not be deserialized');
      sendError(port, error);
      writableControllerErrorIfNeeded(controller, error);
      disentangle(port);
    });
    port.start();
    const afterBackpressure = (f) => {
      if (backpressurePromise === undefined) backpressurePromise = (() => { const c = newCap(); c.resolve(undefined); return c; })();
      return uponPromise(backpressurePromise.promise, () => { backpressurePromise = newCap(); return f(); });
    };
    const write = (chunk) => afterBackpressure(() => {
      try { packAndPostHandlingError(port, 'chunk', chunk); } catch (e) { disentangle(port); throw e; }
    });
    const close = () => afterBackpressure(() => { packAndPost(port, 'close', undefined); disentangle(port); });
    const abort = (reason) => afterBackpressure(() => {
      try { packAndPostHandlingError(port, 'error', reason); } catch (e) { disentangle(port); throw e; }
      disentangle(port);
    });
    setUpWritableController(stream, controller, noop, write, close, abort, 1, () => 1);
  }
  const newBareReadable = () => { const rs = Object.create(ReadableStream.prototype); hidden(rs, S, newRSSlot()); return rs; };
  const newBareWritable = () => {
    const ws = Object.create(WritableStream.prototype);
    hidden(ws, S, {
      k: 'WS', state: 'writable', storedError: undefined, writer: undefined, controller: undefined, inFlightWriteRequest: undefined, closeRequest: undefined,
      inFlightCloseRequest: undefined, pendingAbortRequest: undefined, backpressure: false, writeRequests: [],
    });
    return ws;
  };
  const transferTable = new Map();
  let transferNext = 1;
  const stash = (entry) => { const id = transferNext++; transferTable.set(id, entry); return id; };
  function takeTransferable(item) {
    if (rsOf(item)) {
      if (isRSLocked(item)) throw dataCloneError('A ReadableStream that is locked cannot be transferred');
      const channel = new g.MessageChannel();
      const writable = newBareWritable();
      setUpCrossRealmWritable(writable, channel.port1);
      setHandled(pipeTo(item, writable, false, false, false, undefined));
      return stash({ k: 'RS', port: channel.port2 });
    }
    if (wsOf(item)) {
      if (isWSLocked(item)) throw dataCloneError('A WritableStream that is locked cannot be transferred');
      const channel = new g.MessageChannel();
      const readable = newBareReadable();
      setUpCrossRealmReadable(readable, channel.port1);
      setHandled(pipeTo(readable, item, false, false, false, undefined));
      return stash({ k: 'WS', port: channel.port2 });
    }
    const ts = item[S];
    if (isRSLocked(ts.readable) || isWSLocked(ts.writable)) throw dataCloneError('A TransformStream whose sides are locked cannot be transferred');
    return stash({ k: 'TS', readable: takeTransferable(ts.readable), writable: takeTransferable(ts.writable) });
  }
  // The stream can still be transferred (nothing is moved by asking).
  function checkTransferable(item) {
    if (rsOf(item)) { if (isRSLocked(item)) throw dataCloneError('A ReadableStream that is locked cannot be transferred'); return; }
    if (wsOf(item)) { if (isWSLocked(item)) throw dataCloneError('A WritableStream that is locked cannot be transferred'); return; }
    const ts = item[S];
    if (isRSLocked(ts.readable) || isWSLocked(ts.writable)) throw dataCloneError('A TransformStream whose sides are locked cannot be transferred');
  }
  function receiveTransferable(id) {
    const entry = transferTable.get(id);
    if (!entry) return undefined;
    transferTable.delete(id);
    if (entry.k === 'RS') { const rs = newBareReadable(); setUpCrossRealmReadable(rs, entry.port); return rs; }
    if (entry.k === 'WS') { const ws = newBareWritable(); setUpCrossRealmWritable(ws, entry.port); return ws; }
    const ts = Object.create(TransformStream.prototype);
    hidden(ts, S, { k: 'TS', readable: receiveTransferable(entry.readable), writable: receiveTransferable(entry.writable), backpressure: undefined, backpressureChangePromise: undefined, controller: undefined });
    return ts;
  }
  const isTransferableStream = (v) => !!(rsOf(v) || wsOf(v) || slotOf(v, 'TS'));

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
  hidden(g, '__rhStreams', {
    cloneBody: (stream) => rsTee(stream, true),
    acquireBodyReader: (stream) => acquireDefaultReader(stream),
    readBodyChunk: (reader) => readInternal(reader),
    isDisturbed: (s) => !!(s && s[S] && s[S].disturbed),
    isByteStream: (s) => s?.[S]?.controller?.[S]?.k === 'RBSC',
    // Registers the stream transfer steps with the structured clone codec.
    installTransfer: (codec) => {
      if (!codec.transferables) return;
      codec.transferables.push({ is: isTransferableStream, check: checkTransferable, take: takeTransferable });
      codec.platform.push({ kind: 'xfer', encode: () => null, decode: receiveTransferable });
    },
  });
})();
