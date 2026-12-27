// Fetch / XHR / File API / Encoding / WebSocket / EventSource pieces in
// JavaScript on top of the native fetch, XMLHttpRequest, Blob and
// TextEncoder/Decoder bindings.
(function () {
  'use strict';
  // The engine's own timers, bound now: internal tasks (port messages,
  // idle callbacks, observer deliveries, ...) must not go through a page's
  // replacement of these globals, which may wrap, delay or drop them.
  const { setTimeout, clearTimeout, setInterval, clearInterval, requestAnimationFrame, cancelAnimationFrame } = globalThis;
  const g = globalThis;
  const N = g.__rhNative;
  const cloneCodec = g.__rhClone;
  // (Bodies stay readable where a page or a worker's sandbox removes it.)
  const InstalledStream = g.ReadableStream;
  const define = (name, value) => Object.defineProperty(g, name, { value, writable: true, configurable: true });
  const hidden = (o, k, v) => Object.defineProperty(o, k, { value: v, writable: true, configurable: true });
  const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const S = Symbol('net');
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const domError = (msg, name) => new g.DOMException(msg, name);
  const defaults = (C, map) => {
    if (!C) return;
    for (const [k, v] of Object.entries(map)) {
      if (Object.prototype.hasOwnProperty.call(C.prototype, k)) continue;
      Object.defineProperty(C.prototype, k, { get() { return typeof v === 'function' ? v.call(this) : v; }, configurable: true, enumerable: true });
    }
  };
  const named = g.__rhNative.named;
  const method = (C, name, fn, force) => { if (C && (force || !Object.prototype.hasOwnProperty.call(C.prototype, name))) hidden(C.prototype, name, named(fn, name)); };

  // ---------------------------------------------------------------- Blob
  const Blob = g.Blob;
  defaults(Blob, { size: 0, type: '' });
  method(Blob, 'bytes', function () { return this.arrayBuffer().then((b) => new Uint8Array(b)); });
  method(Blob, 'stream', function () {
    const blob = this;
    return new InstalledStream({ type: 'bytes', start(c) { return blob.arrayBuffer().then((b) => { if (b.byteLength) c.enqueue(new Uint8Array(b)); c.close(); }); } });
  }, true);
  method(Blob, 'textStream', function () { return this.stream().pipeThrough(new g.TextDecoderStream()); });

  const File = g.File;
  Object.setPrototypeOf(File, Blob);
  Object.defineProperty(File, 'length', { value: 2, configurable: true });
  defaults(File, {
    webkitRelativePath: '',
  });
  class FileList {
    constructor() { ILLEGAL(); }
    get length() { return this[S].length; }
    item(i) { return this[S][i] ?? null; }
    [Symbol.iterator]() { return this[S][Symbol.iterator](); }
  }
  tag(FileList, 'FileList');
  define('FileList', FileList);
  hidden(g, '__rhFileList', (files) => { const l = Object.create(FileList.prototype); hidden(l, S, Array.from(files)); l[S].forEach((f, i) => Object.defineProperty(l, i, { value: f, enumerable: true })); return l; });
  if (g.HTMLInputElement) {
    const d = Object.getOwnPropertyDescriptor(g.HTMLInputElement.prototype, 'files');
    const lists = new WeakMap();
    Object.defineProperty(g.HTMLInputElement.prototype, 'files', {
      get() { if (this.type !== 'file') return null; let l = lists.get(this); if (!l) { l = g.__rhFileList([]); lists.set(this, l); } return l; },
      set(v) {
        if (this.type !== 'file' || !(v instanceof FileList)) return;
        lists.set(this, v);
        N.setFileInputValue(this, v.length ? v[0].name : null);
      },
      configurable: true, enumerable: true,
    });
    // `value = ''` on a file input empties its list.
    hidden(g.HTMLInputElement.prototype, '__rhClearFiles', function () { lists.set(this, g.__rhFileList([])); });
    void d;
  }

  // ----------------------------------------------------------- FileReader
  const blobMime = Object.getOwnPropertyDescriptor(Blob.prototype, 'type').get;
  const readBuffer = Blob.prototype.arrayBuffer;
  function packageRead(buf, blob, kind, encoding) {
    const bytes = new Uint8Array(buf);
    switch (kind) {
      case 'buffer': return buf;
      case 'binary': { let s = ''; for (let i = 0; i < bytes.length; i += 8192) s += String.fromCharCode.apply(null, bytes.subarray(i, i + 8192)); return s; }
      case 'text': {
        // File API "package data" for text: the encoding argument, else
        // the type's charset, else UTF-8; a byte order mark wins.
        const known = (l) => { try { return new g.TextDecoder(l).encoding; } catch (e) { return null; } };
        let enc = encoding !== undefined ? known(String(encoding)) : null;
        if (!enc) { const m = /;\s*charset=["']?([^;"'\s]+)/i.exec(blobMime.call(blob) || ''); if (m) enc = known(m[1]); }
        if (!enc) enc = 'utf-8';
        if (bytes[0] === 0xEF && bytes[1] === 0xBB && bytes[2] === 0xBF) enc = 'utf-8';
        else if (bytes[0] === 0xFE && bytes[1] === 0xFF) enc = 'utf-16be';
        else if (bytes[0] === 0xFF && bytes[1] === 0xFE) enc = 'utf-16le';
        return new g.TextDecoder(enc).decode(bytes);
      }
      default: {
        let s = '';
        for (let i = 0; i < bytes.length; i += 8192) s += String.fromCharCode.apply(null, bytes.subarray(i, i + 8192));
        return `data:${blobMime.call(blob) || 'application/octet-stream'};base64,${g.btoa(s)}`;
      }
    }
  }
  const FR_STATES = { EMPTY: 0, LOADING: 1, DONE: 2 };
  class FileReader extends g.EventTarget {
    constructor() { super(); hidden(this, S, { state: 0, result: null, error: null, gen: 0 }); }
    get readyState() { return this[S].state; }
    get result() { return this[S].result; }
    get error() { return this[S].error; }
    readAsArrayBuffer(blob) { read(this, blob, 'buffer'); }
    readAsBinaryString(blob) { read(this, blob, 'binary'); }
    readAsText(blob, encoding) { read(this, blob, 'text', encoding); }
    readAsDataURL(blob) { read(this, blob, 'dataurl'); }
    abort() {
      const st = this[S];
      if (st.state === 0 || st.state === 2) { st.result = null; return; }
      st.gen++;
      st.state = 2; st.result = null;
      const generation = st.gen;
      fire(this, 'abort');
      if (st.gen === generation) fire(this, 'loadend');
    }
  }
  for (const [k, v] of Object.entries(FR_STATES)) { Object.defineProperty(FileReader, k, { value: v, enumerable: true }); Object.defineProperty(FileReader.prototype, k, { value: v, enumerable: true }); }
  tag(FileReader, 'FileReader');
  N.installHandlers(FileReader.prototype, ['loadstart', 'progress', 'load', 'abort', 'error', 'loadend']);
  const fire = (target, type, init) => target.dispatchEvent(new g.ProgressEvent(type, init || {}));
  function read(fr, blob, kind, encoding) {
    blobMime.call(blob);
    if (encoding !== undefined) encoding = `${encoding}`;
    const st = fr[S];
    if (st.state === 1) throw domError("Failed to execute 'readAs...' on 'FileReader': The object is already busy reading Blobs.", 'InvalidStateError');
    st.state = 1; st.result = null; st.error = null;
    const gen = ++st.gen;
    setTimeout(() => {
      if (gen !== st.gen) return;
      fire(fr, 'loadstart');
      if (gen !== st.gen) return;
      readBuffer.call(blob).then((buf) => {
        if (gen !== st.gen) return;
        const loaded = buf.byteLength;
        const progress = { lengthComputable: true, loaded, total: loaded };
        setTimeout(() => {
          if (gen !== st.gen) return;
          if (loaded) fire(fr, 'progress', progress);
          if (gen !== st.gen) return;
          setTimeout(N.fileReadCompletion, 0, () => {
            if (gen !== st.gen) return;
            st.state = 2; st.result = packageRead(buf, blob, kind, encoding);
            fire(fr, 'load', progress);
          }, () => {
            if (gen === st.gen && st.state !== 1) fire(fr, 'loadend', progress);
          });
        }, 0);
      }, (e) => {
        if (gen !== st.gen) return;
        st.state = 2; st.error = domError(String(e && e.message || e), 'NotReadableError');
        fire(fr, 'error');
        if (st.gen === gen) fire(fr, 'loadend');
      });
    }, 0);
  }
  define('FileReader', FileReader);
  if (N.readBlobBufferSync) {
    class FileReaderSync {
      #read(blob, kind, encoding) {
        return packageRead(N.readBlobBufferSync(blob), blob, kind, encoding);
      }
      readAsArrayBuffer(blob) { return this.#read(blob, 'buffer'); }
      readAsBinaryString(blob) { return this.#read(blob, 'binary'); }
      readAsDataURL(blob) { return this.#read(blob, 'dataurl'); }
      readAsText(blob, encoding) { return this.#read(blob, 'text', encoding); }
    }
    tag(FileReaderSync, 'FileReaderSync');
    define('FileReaderSync', FileReaderSync);
  }

  // --------------------------------------------------------- TextEncoder
  const TE = g.TextEncoder;
  defaults(TE, { encoding: 'utf-8' });
  method(TE, 'encodeInto', function (src, dest) {
    if (!(dest instanceof Uint8Array)) throw new TypeError("Failed to execute 'encodeInto' on 'TextEncoder': parameter 2 is not of type 'Uint8Array'.");
    src = String(src);
    let read = 0, written = 0;
    for (const ch of src) {
      const bytes = this.encode(ch);
      if (written + bytes.length > dest.length) break;
      dest.set(bytes, written);
      written += bytes.length;
      read += ch.length;
    }
    return { read, written };
  });
  // ------------------------------------------------------------------ URL
  defaults(g.URL, { username: function () { const m = /^[a-z][a-z0-9+.-]*:\/\/([^@/?#]*)@/i.exec(this.href); return m ? decodeURIComponent(m[1].split(':')[0]) && m[1].split(':')[0] : ''; }, password: function () { const m = /^[a-z][a-z0-9+.-]*:\/\/([^@/?#]*)@/i.exec(this.href); return m && m[1].includes(':') ? m[1].slice(m[1].indexOf(':') + 1) : ''; } });

  // ------------------------------------------------------- Request/Response
  const bodies = new WeakMap();
  // `new Response(readableStream)`: the stream is the body; reading the
  // response drains its Uint8Array chunks.
  const streamBodies = new WeakMap();
  const transferredBodies = new WeakSet();
  const liveBodies = new WeakMap();
  const bodyFinalizers = new FinalizationRegistry(detach => detach());
  const { acquireBodyReader, cloneBody, isDisturbed, readBodyChunk } = g.__rhStreams;
  const isStream = (b) => !!(b && typeof b === 'object' && g.ReadableStream && b instanceof g.ReadableStream);
  const bodyStream = (value) => streamBodies.get(value) ?? bodies.get(value);
  const bodyUsed = (value) => N.fetchBodyUsed(value) || transferredBodies.has(value) || isDisturbed(bodyStream(value));
  function bodyUnusable(value) {
    const stream = bodyStream(value);
    return bodyUsed(value) || !!stream?.locked;
  }
  hidden(N, 'fetchBodyUnusable', bodyUnusable);
  // { reason } once the fetch that delivers `value`'s body was aborted.
  hidden(N, 'fetchBodyAbort', (value) => {
    const state = liveBodies.get(value);
    return state && state.aborted ? state : null;
  });
  // Hand a response's body to native code (Cache.put, respondWith):
  // undefined when it is in the native object, else a promise of { bytes }
  // read from the script's own stream. A stream split off a response that
  // still claims a native body holds bytes the native object lacks: refuse
  // it, so that an empty body is never taken for the real one. The read of a
  // stream ends with `signal`, or with `tooLarge()` past `limit` bytes.
  hidden(N, 'handOverFetchBody', (value, limit, tooLarge, signal) => {
    const own = streamBodies.get(value);
    if (N.hasFetchBody(value)) {
      if (own) throw new TypeError('The response body is no longer available');
      // The native read must not share its chunks with an exposed stream.
      const exposed = bodies.get(value);
      if (exposed) acquireBodyReader(exposed);
      return undefined;
    }
    if (own) return drain(own, signal, limit, tooLarge);
    if (value instanceof InstalledResponse) return undefined;
    // Another realm's response: its stream is known only there.
    return value.arrayBuffer().then(bytes => ({ __proto__: null, bytes }));
  });
  function liveBodyState(response) {
    let state = liveBodies.get(response);
    if (!state) {
      state = { controller: null, closed: false, aborted: false, reason: undefined, detach: null, signal: null };
      liveBodies.set(response, state);
    }
    return state;
  }
  function endLiveBody(response, state) {
    state.closed = true;
    state.detach?.();
    state.detach = null;
    state.signal = null;
    bodyFinalizers.unregister(state);
    N.cancelFetchBody(response);
  }
  function bodyAbortCallbacks(weak, signal) {
    const abort = () => {
      const owner = weak.deref();
      if (!owner) return;
      const state = liveBodyState(owner);
      if (state.closed) return;
      state.aborted = true;
      state.reason = signal.reason;
      endLiveBody(owner, state);
      state.controller?.error(state.reason);
    };
    const detach = () => signal.removeEventListener('abort', abort);
    return { abort, detach };
  }
  function followBodyAbort(response, signal) {
    const state = liveBodyState(response);
    const { abort, detach } = bodyAbortCallbacks(new WeakRef(response), signal);
    state.detach = detach;
    state.signal = signal;
    bodyFinalizers.register(response, detach, state);
    signal.addEventListener('abort', abort, { once: true });
    if (signal.aborted) abort();
  }
  function makeLiveBody(response) {
    const state = liveBodyState(response);
    return new InstalledStream({
      type: 'bytes',
      start(controller) {
        state.controller = controller;
        if (state.aborted) controller.error(state.reason);
      },
      pull(controller) {
        return N.readFetchBody(response).then(chunk => {
          if (state.closed) return;
          if (chunk === null) {
            endLiveBody(response, state);
            controller.close();
          } else {
            controller.enqueue(new Uint8Array(chunk.buffer));
          }
        }, error => {
          if (state.closed) return;
          endLiveBody(response, state);
          controller.error(error);
        });
      },
      cancel() { endLiveBody(response, state); },
    });
  }
  const typedArrayName = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(Uint8Array.prototype), Symbol.toStringTag).get;
  async function drain(stream, signal, limit = Infinity, tooLarge = undefined) {
    const reader = acquireBodyReader(stream);
    const abort = () => reader.cancel(signal.reason).catch(() => {});
    if (signal) {
      if (signal.aborted) abort();
      else signal.addEventListener('abort', abort, { once: true });
    }
    const parts = [];
    let n = 0;
    try {
      for (;;) {
        const { done, value } = await readBodyChunk(reader);
        if (signal?.aborted) throw signal.reason;
        if (done) break;
        if (typedArrayName.call(value) !== 'Uint8Array') {
          throw new TypeError('Failed to read the body: the stream yielded a chunk that is not a Uint8Array');
        }
        const bytes = new Uint8Array(value);
        parts.push(bytes);
        n += bytes.length;
        if (n > limit) {
          const error = tooLarge();
          reader.cancel(error).catch(() => {});
          throw error;
        }
      }
    } finally {
      if (signal) signal.removeEventListener('abort', abort);
    }
    if (parts.length === 1) return { __proto__: null, bytes: parts[0] };
    const out = new Uint8Array(n);
    let o = 0;
    for (const p of parts) { out.set(p, o); o += p.length; }
    return { __proto__: null, bytes: out };
  }

  const requestInitNames = ['body', 'cache', 'credentials', 'duplex', 'headers', 'integrity',
    'keepalive', 'method', 'mode', 'priority', 'redirect', 'referrer', 'referrerPolicy',
    'signal', 'window'];
  function snapshotRequestInit(init) {
    if (init == null) return init;
    if (typeof init !== 'object' && typeof init !== 'function') throw new TypeError('Request init must be a dictionary');
    const values = Object.create(null);
    for (const name of requestInitNames) {
      const value = init[name];
      if (value !== undefined) values[name] = value;
    }
    return values;
  }
  function transferRequestBody(stream) {
    const reader = acquireBodyReader(stream);
    let cancelled = false;
    return new InstalledStream({
      type: g.__rhStreams.isByteStream(stream) ? 'bytes' : undefined,
      async pull(controller) {
        const { value, done } = await readBodyChunk(reader);
        if (cancelled) return;
        if (done) controller.close();
        else controller.enqueue(value);
      },
      cancel(reason) { cancelled = true; return reader.cancel(reason); },
    }, { highWaterMark: 0 });
  }
  if (g.Request) {
    const NativeRequest = g.Request;
    const Request = function Request(input, init = undefined) {
      if (!new.target || !arguments.length) throw new TypeError("Request requires new and a URL");
      const options = snapshotRequestInit(init);
      const body = options?.body;
      const streaming = isStream(body);
      const source = input instanceof NativeRequest && body == null ? input : null;
      if (source && bodyUnusable(source)) throw new TypeError('Request body is already used or locked');
      if (streaming) {
        if (body.locked || isDisturbed(body)) throw new TypeError('Request body is already used or locked');
        if (options.duplex === undefined) throw new TypeError('A streaming Request body requires duplex');
        options.body = new Uint8Array(0);
      }
      const result = Reflect.construct(NativeRequest, [input, options], new.target);
      if (streaming) {
        if (result.keepalive || !['same-origin', 'cors'].includes(result.mode)) {
          throw new TypeError('Request options do not allow a streaming body');
        }
        streamBodies.set(result, body);
      } else if (source) {
        const sourceBody = source.body;
        if (sourceBody) {
          streamBodies.set(result, transferRequestBody(sourceBody));
          transferredBodies.add(source);
        }
      }
      return result;
    };
    Request.prototype = NativeRequest.prototype;
    Object.defineProperty(NativeRequest.prototype, 'constructor', { value: Request, writable: true, configurable: true });
    define('Request', Request);
  }
  if (g.Response) {
    const NativeResponse = g.Response;
    const Response = function Response(body, init) {
      if (!new.target) throw new TypeError("Failed to construct 'Response': Please use the 'new' operator, this DOM object constructor cannot be called as a function.");
      if (!isStream(body)) return Reflect.construct(NativeResponse, arguments, new.target);
      if (body.locked || isDisturbed(body)) throw new TypeError("Failed to construct 'Response': Response body object should not be disturbed or locked");
      const r = Reflect.construct(NativeResponse, [null, init], new.target);
      if ([204, 205, 304].includes(r.status)) throw new TypeError('Response status does not allow a body');
      streamBodies.set(r, body);
      return r;
    };
    Response.prototype = NativeResponse.prototype;
    Object.defineProperty(NativeResponse.prototype, 'constructor', { value: Response, writable: true, configurable: true });
    for (const k of Object.getOwnPropertyNames(NativeResponse)) {
      if (!['length', 'name', 'prototype', 'arguments', 'caller'].includes(k)) Object.defineProperty(Response, k, Object.getOwnPropertyDescriptor(NativeResponse, k));
    }
    define('Response', Response);
    const origClone = NativeResponse.prototype.clone;
    if (typeof origClone === 'function') {
      hidden(NativeResponse.prototype, 'clone', function clone() {
        if (bodyUnusable(this)) throw new TypeError("Failed to execute 'clone' on 'Response': Response body is already used or locked");
        const c = origClone.call(this);
        if (N.hasNetworkFetchBody(c)) {
          // Network branches stay native so either can be passed to
          // respondWith or stored by Cache.put. Lock any previously
          // exposed stream.
          const previous = bodies.get(this);
          if (previous) {
            acquireBodyReader(previous);
            bodies.delete(this);
          }
          const state = liveBodies.get(this);
          if (state) {
            state.controller = null;
            if (state.signal) followBodyAbort(c, state.signal);
          }
          return c;
        }
        const sb = streamBodies.get(this) ?? (N.hasNetworkFetchBody(this) ? this.body : undefined);
        if (!sb) return c;
        const [a, b] = cloneBody(sb);
        streamBodies.set(this, a);
        streamBodies.set(c, b);
        return c;
      });
    }
  }
  // The Response installed above; the page may later replace `g.Response`.
  const InstalledResponse = g.Response;
  for (const C of [g.Request, g.Response]) {
    if (!C) continue;
    for (const m of ['text', 'json', 'arrayBuffer', 'blob', 'formData', 'bytes']) {
      const orig = C.prototype[m];
      if (typeof orig !== 'function') continue;
      hidden(C.prototype, m, named(function () {
        try {
          if (bodyUnusable(this)) return Promise.reject(new TypeError(`Failed to execute '${m}' on '${C.name}': body stream already read or locked`));
        } catch (error) {
          return Promise.reject(error);
        }
        const state = liveBodies.get(this);
        // An aborted network body already has its error. Acquiring a reader
        // would disturb it and delay rejection through the stream machinery.
        if (state?.aborted) return Promise.reject(state.reason);
        // Test the native body, not `C === g.Response`: a page may replace the global.
        const sb = bodyStream(this) ?? (N.hasNetworkFetchBody(this) ? this.body : undefined);
        if (sb) {
          const headers = this.headers;
          return drain(sb).then(({ bytes }) => {
            const tmp = new InstalledResponse(bytes, { headers });
            return m === 'bytes' ? orig.call(tmp).then((b) => new Uint8Array(b)) : orig.call(tmp);
          });
        }
        if (m === 'bytes') {
          const realm = N.realmGlobalOf(this);
          return orig.call(this).then((buffer) => new realm.Uint8Array(buffer));
        }
        return orig.apply(this, arguments);
      }, m));
    }
    Object.defineProperty(C.prototype, 'bodyUsed', { get: Object.getOwnPropertyDescriptor({ get bodyUsed() { return bodyUsed(this); } }, 'bodyUsed').get, configurable: true, enumerable: true });
    Object.defineProperty(C.prototype, 'body', {
      get: Object.getOwnPropertyDescriptor({ get body() {
        const existing = bodyStream(this);
        if (existing) return existing;
        if (!N.hasFetchBody(this)) return null;
        if (N.hasNetworkFetchBody(this)) {
          const stream = makeLiveBody(this);
          bodies.set(this, stream);
          return stream;
        }
        const self = this;
        const consumed = N.fetchBodyUsed(this);
        const stream = new InstalledStream({
          type: 'bytes',
          start(c) { if (consumed) c.close(); },
          pull(c) {
            const buffer = N.takeFetchBodyBytes(self);
            if (buffer.byteLength) c.enqueue(new Uint8Array(buffer));
            c.close();
          },
        });
        if (consumed) stream.getReader();
        bodies.set(this, stream);
        return stream;
      } }, 'body').get, configurable: true, enumerable: true,
    });
    method(C, 'textStream', function () { const b = this.body; return b ? b.pipeThrough(new g.TextDecoderStream()) : null; });
  }
  if (g.Request) {
    const requestClone = g.Request.prototype.clone;
    hidden(g.Request.prototype, 'clone', function clone() {
      if (bodyUnusable(this)) throw new TypeError("Failed to execute 'clone' on 'Request': Request body is already used or locked");
      const clone = requestClone.call(this);
      const stream = streamBodies.get(this);
      if (stream) {
        const [left, right] = cloneBody(stream);
        streamBodies.set(this, left);
        streamBodies.set(clone, right);
      }
      return clone;
    });
  }
  defaults(g.Response, { ok: function () { return this.status >= 200 && this.status < 300; }, status: 200, statusText: '', type: 'default', url: '', redirected: false, headers: () => new g.Headers() });
  defaults(g.Request, { method: 'GET', url: '', headers: () => new g.Headers(), destination: '', referrer: 'about:client', referrerPolicy: '', mode: 'cors', credentials: 'same-origin', cache: 'default', redirect: 'follow', integrity: '', keepalive: false, isReloadNavigation: false, isHistoryNavigation: false, signal: () => new AbortController().signal, duplex: 'half', targetAddressSpace: 'unknown' });
  // Abort rejects with the original reason. Transport cancellation remains an
  // environment concern; dropping the native SW receiver cancels interception.
  const fetchNative = g.fetch;
  const requestSignal = Object.getOwnPropertyDescriptor(g.Request.prototype, 'signal').get;
  hidden(g, 'fetch', function fetch(input, init) {
    if (!arguments.length) return Promise.reject(new TypeError('fetch requires a URL'));
    let signal;
    try {
      init = snapshotRequestInit(init);
      const fromInit = init ? init.signal : undefined;
      signal = fromInit !== undefined ? fromInit : (input instanceof g.Request ? Reflect.apply(requestSignal, input, []) : undefined);
      // (An AbortSignal of another window, e.g. the parent's, is as good as our own.)
      if (signal !== undefined && signal !== null && !(signal instanceof g.AbortSignal) && !(typeof signal === 'object' && Object.prototype.toString.call(signal) === '[object AbortSignal]')) throw new TypeError('Invalid fetch signal.');
      const inheritsBody = input instanceof g.Request && init?.body == null;
      if (inheritsBody && bodyUnusable(input)) throw new TypeError('Request body is already used or locked');
      const inputStream = inheritsBody && streamBodies.get(input);
      if (isStream(init?.body) || inputStream) {
        const request = new g.Request(input, init);
        return drain(request.body, request.signal).then(({ bytes }) => fetch(request, { body: bytes }));
      }
    } catch (e) { return Promise.reject(e); }
    if (!signal) return fetchNative.call(this, input, init);
    let nativePromise;
    try {
      // Native validation precedes the abort check and any dispatch. Return
      // its rejection directly when aborted to preserve the promise timing.
      nativePromise = fetchNative.call(this, input, init, signal);
      if (signal.aborted) return nativePromise;
    } catch (e) { return Promise.reject(e); }
    return new Promise((resolve, reject) => {
      let done = false;
      const abort = () => {
        if (done) return;
        const reason = signal.reason;
        let serializedReason;
        try {
          serializedReason = cloneCodec.encodeRecord(reason instanceof g.DOMException ? { kind: 'exception', name: `${reason.name}`, message: `${reason.message}` } : { kind: 'clone', value: cloneCodec.serialize(reason) });
        } catch (_) { serializedReason = '{"kind":"exception","name":"AbortError","message":"Fetch aborted"}'; }
        if (!N.cancelFetch(nativePromise, serializedReason)) return;
        done = true;
        signal.removeEventListener('abort', abort);
        reject(reason);
      };
      signal.addEventListener('abort', abort, { once: true });
      nativePromise.then(response => {
        if (done) return;
        done = true;
        signal.removeEventListener('abort', abort);
        if (N.hasNetworkFetchBody(response)) {
          followBodyAbort(response, signal);
        } else {
          const completion = N.takeOpaqueFetchCompletion(response);
          if (completion) {
            const cancel = () => { if (signal.aborted) N.cancelFetchBody(response); };
            const detach = () => signal.removeEventListener('abort', cancel);
            signal.addEventListener('abort', cancel);
            completion.then(detach);
            cancel();
          }
        }
        resolve(response);
      }, error => {
        if (done) return;
        done = true; signal.removeEventListener('abort', abort); reject(error);
      });
    });
  });

  // fetchLater (deferred fetching): the request is held until its
  // activateAfter timeout, until its signal aborts it, or until the
  // document is discarded (the engine calls the flush hook after `unload`).
  // Only secure-context windows have it.
  if (g.document && g.isSecureContext && N.workerInfo() === null) {
    class FetchLaterResult { constructor() { ILLEGAL(); } get activated() { return this[S].activated; } }
    tag(FetchLaterResult, 'FetchLaterResult');
    define('FetchLaterResult', FetchLaterResult);
    const pending = new Set();
    const trustworthy = (u) => u.protocol === 'https:' || (u.protocol === 'http:' && (
      u.hostname === 'localhost' || u.hostname.endsWith('.localhost') || u.hostname === '[::1]' || /^127\.\d+\.\d+\.\d+$/.test(u.hostname)));
    const send = (entry) => {
      if (!pending.delete(entry)) return;
      if (entry.timer !== undefined) clearTimeout(entry.timer);
      N.deferredRelease(entry.pool, entry.origin, entry.size);
      entry.result[S].activated = true;
      g.fetch(entry.request).catch(() => {});
    };
    const drop = (entry) => {
      if (!pending.delete(entry)) return;
      if (entry.timer !== undefined) clearTimeout(entry.timer);
      N.deferredRelease(entry.pool, entry.origin, entry.size);
    };
    let hooked = false;
    hidden(g, 'fetchLater', function fetchLater(input, init = {}) {
      if (arguments.length === 0) throw new TypeError("Failed to execute 'fetchLater' on 'Window': 1 argument required, but only 0 present.");
      if (init === null || init === undefined) init = {};
      if (typeof init !== 'object' && typeof init !== 'function') throw new TypeError("Failed to execute 'fetchLater' on 'Window': The provided value is not of type 'DeferredRequestInit'.");
      let activateAfter;
      if (init.activateAfter !== undefined) {
        activateAfter = Number(init.activateAfter);
        if (Number.isNaN(activateAfter)) throw new TypeError("Failed to execute 'fetchLater' on 'Window': activateAfter is not a number.");
        if (activateAfter < 0) throw new RangeError("Failed to execute 'fetchLater' on 'Window': activateAfter must be non-negative.");
      }
      if (init.body && typeof init.body === 'object' && g.ReadableStream && init.body instanceof g.ReadableStream) {
        throw new TypeError("Failed to execute 'fetchLater' on 'Window': keepalive requests cannot have a ReadableStream body.");
      }
      const request = new g.Request(input, { ...init, keepalive: true });
      if (request.signal.aborted) throw request.signal.reason;
      const url = new g.URL(request.url);
      if (!trustworthy(url)) throw new TypeError(`Failed to execute 'fetchLater' on 'Window': ${url.protocol === 'http:' ? 'http URLs must be potentially trustworthy' : `the ${url.protocol} scheme is not supported`}.`);
      // The size a deferred request takes from the quota: URL, headers, body and referrer.
      let size = request.url.length;
      let hasType = false;
      for (const [name, value] of request.headers) { size += name.length + value.length; if (name.toLowerCase() === 'content-type') hasType = true; }
      if (init.body !== undefined && init.body !== null) {
        const [length, type] = N.deferredBodyInfo(init.body);
        size += length;
        if (!hasType && type) size += 'content-type'.length + type.length;
      }
      if (request.referrer && request.referrer !== 'about:client') size += request.referrer.length;
      const [pool, left] = N.deferredReserve(url.origin, size);
      if (left !== null) {
        throw new g.QuotaExceededError(`Failed to execute 'fetchLater' on 'Window': the deferred request takes ${size} bytes, over the ${left} bytes of quota left.`, { requested: size, quota: left });
      }
      const result = Object.create(FetchLaterResult.prototype);
      hidden(result, S, { activated: false });
      const entry = { request, result, pool, origin: url.origin, size, timer: undefined };
      if (!hooked) {
        hooked = true;
        N.setDeferredFlushHook(() => { for (const e of [...pending]) send(e); });
      }
      pending.add(entry);
      if (activateAfter !== undefined) entry.timer = setTimeout(() => send(entry), activateAfter);
      request.signal.addEventListener('abort', () => drop(entry));
      return result;
    });
  }

  // ------------------------------------------------------------------ XHR
  class XMLHttpRequestEventTarget extends g.EventTarget { constructor() { super(); ILLEGAL(); } }
  tag(XMLHttpRequestEventTarget, 'XMLHttpRequestEventTarget');
  N.installHandlers(XMLHttpRequestEventTarget.prototype, ['loadstart', 'progress', 'abort', 'error', 'load', 'timeout', 'loadend']);
  define('XMLHttpRequestEventTarget', XMLHttpRequestEventTarget);
  if (g.XMLHttpRequest) {
    for (const k of ['onloadstart', 'onprogress', 'onabort', 'onerror', 'onload', 'ontimeout', 'onloadend']) delete g.XMLHttpRequest.prototype[k];
    Object.setPrototypeOf(g.XMLHttpRequest.prototype, XMLHttpRequestEventTarget.prototype);
    Object.setPrototypeOf(g.XMLHttpRequest, XMLHttpRequestEventTarget);
    for (const [k, v] of Object.entries({ UNSENT: 0, OPENED: 1, HEADERS_RECEIVED: 2, LOADING: 3, DONE: 4 })) if (!Object.prototype.hasOwnProperty.call(g.XMLHttpRequest, k)) Object.defineProperty(g.XMLHttpRequest, k, { value: v, enumerable: true });
    defaults(g.XMLHttpRequest, { responseType: '', timeout: 0, withCredentials: false, upload: null });
  }
  if (g.XMLHttpRequestUpload) {
    Object.setPrototypeOf(g.XMLHttpRequestUpload.prototype, XMLHttpRequestEventTarget.prototype);
    Object.setPrototypeOf(g.XMLHttpRequestUpload, XMLHttpRequestEventTarget);
  }
  // ProgressEvent init members.
  defaults(g.ProgressEvent, { lengthComputable: false, loaded: 0, total: 0 });

  // ------------------------------------------------------------ WebSocket
  // Connections go through the network stack's WebSocket client
  // (HostEnv::open_websocket); the event loop polls them and hands events
  // to `socketEvent`. Without a client, connections fail the way an
  // unreachable server does (error + close 1006), asynchronously.
  const WS_STATES = { CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3 };
  const byteLen = (data) => (typeof data === 'string' ? new TextEncoder().encode(data).length : (data.byteLength || data.size || 0));
  function failSocket(ws) {
    setTimeout(() => {
      const st = ws[S];
      if (st.state === 3) return;
      st.state = 3;
      ws.dispatchEvent(new Event('error'));
      ws.dispatchEvent(new g.CloseEvent('close', { wasClean: false, code: 1006, reason: '' }));
    }, 0);
  }
  const wsState = (o) => { const st = o != null && typeof o === 'object' ? o[S] : undefined; if (!st || !('binaryType' in st)) throw new TypeError('Illegal invocation'); return st; };
  class WebSocket extends g.EventTarget {
    constructor(url, protocols = []) {
      super();
      if (arguments.length < 1) throw new TypeError("Failed to construct 'WebSocket': 1 argument required, but only 0 present.");
      let u;
      try { u = new URL(url, g.document ? g.document.baseURI : g.location.href); } catch (e) { throw domError(`Failed to construct 'WebSocket': The URL '${url}' is invalid.`, 'SyntaxError'); }
      if (u.protocol === 'http:') u.protocol = 'ws:';
      if (u.protocol === 'https:') u.protocol = 'wss:';
      if (u.protocol !== 'ws:' && u.protocol !== 'wss:') throw domError(`Failed to construct 'WebSocket': The URL's scheme must be either 'http', 'https', 'ws', or 'wss'. '${u.protocol}' is not allowed.`, 'SyntaxError');
      // (An empty fragment counts: `hash` is then empty, `href` ends in '#'.)
      if (u.href.includes('#')) throw domError("Failed to construct 'WebSocket': The URL contains a fragment identifier ('" + u.hash + "'). Fragment identifiers are not allowed in WebSocket URLs.", 'SyntaxError');
      // The argument is a protocol string, a sequence, or a WebSocketInit dictionary.
      if (protocols !== null && typeof protocols === 'object' && typeof protocols[Symbol.iterator] !== 'function') protocols = protocols.protocols === undefined ? [] : protocols.protocols;
      const list = typeof protocols === 'string' ? [protocols] : Array.from(protocols, String);
      if (new Set(list.map(p => p.toLowerCase())).size !== list.length) throw domError("Failed to construct 'WebSocket': The subprotocol is duplicated.", 'SyntaxError');
      for (const p of list) if (!/^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/.test(p)) throw domError(`Failed to construct 'WebSocket': The subprotocol '${p}' is invalid.`, 'SyntaxError');
      hidden(this, S, { url: u.href, state: 0, binaryType: 'blob', protocol: '', extensions: '', buffered: 0, recent: 0, id: null });
      const id = N.wsOpen(this, u.href, list);
      if (typeof id === 'number') this[S].id = id;
      else failSocket(this);
    }
    get url() { return this[S].url; }
    get readyState() { return this[S].state; }
    get bufferedAmount() {
      const st = this[S];
      const info = st.id !== null && st.state === 1 ? N.connInfo(st.id) : null;
      // Bytes sent in the current task count until a later task, however
      // fast the connection drains them.
      return st.buffered + Math.max(info ? info.bufferedAmount : 0, st.recent);
    }
    get extensions() { return this[S].extensions; }
    get protocol() { return this[S].protocol; }
    get binaryType() { return this[S].binaryType; }
    set binaryType(v) { const st = wsState(this); if (v === 'blob' || v === 'arraybuffer') st.binaryType = v; }
    send(data) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'send' on 'WebSocket': 1 argument required, but only 0 present.");
      const st = this[S];
      if (st.state === 0) throw domError("Failed to execute 'send' on 'WebSocket': Still in CONNECTING state.", 'InvalidStateError');
      const isText = !(N.isArrayBuffer(data) || ArrayBuffer.isView(data) || data instanceof g.Blob);
      if (isText) data = String(data);
      // After close() the data only counts towards bufferedAmount.
      if (st.state > 1 || st.id === null) { st.buffered += byteLen(data); return; }
      if (data instanceof DataView) data = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
      if (!st.recent) setTimeout(() => { st.recent = 0; }, 0);
      st.recent += byteLen(data);
      N.wsSend(st.id, data, isText);
    }
    close(code = undefined, reason = undefined) {
      wsState(this);
      if (code !== undefined) {
        // WebIDL [Clamp] unsigned short.
        code = Number(code);
        code = Number.isNaN(code) ? 0 : Math.min(Math.max(code, 0), 0xffff);
        const f = Math.floor(code);
        code = code - f > 0.5 || (code - f === 0.5 && f % 2) ? f + 1 : f;
        if (code !== 1000 && !(code >= 3000 && code <= 4999)) throw domError(`Failed to execute 'close' on 'WebSocket': The close code must be either 1000, or between 3000 and 4999. ${code} is neither.`, 'InvalidAccessError');
      }
      if (reason !== undefined && new TextEncoder().encode(String(reason)).length > 123) throw domError("Failed to execute 'close' on 'WebSocket': The message must not be greater than 123 bytes.", 'SyntaxError');
      const st = this[S];
      if (st.state >= 2) return;
      st.state = 2;
      if (st.id !== null) N.connClose(st.id, code === undefined ? null : code, reason === undefined ? '' : String(reason));
    }
  }
  for (const [k, v] of Object.entries(WS_STATES)) { Object.defineProperty(WebSocket, k, { value: v, enumerable: true }); Object.defineProperty(WebSocket.prototype, k, { value: v, enumerable: true }); }
  tag(WebSocket, 'WebSocket');
  N.installHandlers(WebSocket.prototype, ['open', 'error', 'close', 'message']);
  define('WebSocket', WebSocket);

  // ---------------------------------------------------------- EventSource
  // Server-sent events through the network stack's streaming client
  // (HostEnv::open_event_source), which handles reconnection and
  // Last-Event-ID. Without one, the stream is fetched: the response is
  // parsed when it completes, then re-established after the retry delay.
  class EventSource extends g.EventTarget {
    constructor(url, init = {}) {
      super();
      if (arguments.length < 1) throw new TypeError("Failed to construct 'EventSource': 1 argument required, but only 0 present.");
      let u;
      try { u = new URL(url, g.document ? g.document.baseURI : g.location.href); } catch (e) { throw domError(`Failed to construct 'EventSource': Cannot open an EventSource to '${url}'. The URL is invalid.`, 'SyntaxError'); }
      const creds = !!(init && init.withCredentials);
      hidden(this, S, { url: u.href, state: 0, withCredentials: creds, lastId: '', retry: 3000, ctrl: null, id: null });
      const id = N.sseOpen(this, u.href, creds);
      if (typeof id === 'number') this[S].id = id;
      else if (id === null) connect(this);
      else setTimeout(() => { if (this[S].state !== 2) { this[S].state = 2; this.dispatchEvent(new Event('error')); } }, 0);
    }
    get url() { return this[S].url; }
    get withCredentials() { return this[S].withCredentials; }
    get readyState() { return this[S].state; }
    close() {
      const st = this[S];
      st.state = 2;
      if (st.ctrl) st.ctrl.abort();
      if (st.id !== null) { N.connClose(st.id); st.id = null; }
    }
  }
  for (const [k, v] of Object.entries({ CONNECTING: 0, OPEN: 1, CLOSED: 2 })) { Object.defineProperty(EventSource, k, { value: v, enumerable: true }); Object.defineProperty(EventSource.prototype, k, { value: v, enumerable: true }); }
  tag(EventSource, 'EventSource');
  N.installHandlers(EventSource.prototype, ['open', 'message', 'error']);

  // Events from native connections: hook(obj, type, ...args).
  // Events the browser fires on a socket are trusted.
  const fireTrusted = (obj, ev) => N.dispatchIdbEvent(obj, ev);
  function socketEvent(obj, type, a, b, c, d) {
    const st = obj[S];
    if (obj instanceof WebSocket) {
      switch (type) {
        case 'open':
          if (st.state !== 0) return;
          st.state = 1; st.protocol = a || ''; st.extensions = b || '';
          fireTrusted(obj, new Event('open'));
          return;
        case 'message':
        case 'binary': {
          if (st.state !== 1) return;
          const data = type === 'message' ? a : st.binaryType === 'arraybuffer' ? a : new g.Blob([a]);
          fireTrusted(obj, new g.MessageEvent('message', { data, origin: new URL(st.url).origin }));
          return;
        }
        case 'error':
          if (st.state === 3) return;
          fireTrusted(obj, new Event('error'));
          return;
        case 'close':
          st.state = 3; st.id = null;
          fireTrusted(obj, new g.CloseEvent('close', { wasClean: !!c, code: a, reason: b || '' }));
          return;
      }
      return;
    }
    if (obj instanceof EventSource) {
      if (st.state === 2) return;
      switch (type) {
        case 'open':
          st.state = 1;
          fireTrusted(obj, new Event('open'));
          return;
        case 'sse':
          st.lastId = c;
          fireTrusted(obj, new g.MessageEvent(a || 'message', { data: b, origin: d || new URL(st.url).origin, lastEventId: c }));
          return;
        case 'error':
          // b: the client reconnects by itself.
          st.state = b ? 0 : 2;
          if (!b) st.id = null;
          fireTrusted(obj, new Event('error'));
          return;
      }
    }
  }
  N.setSocketHook(socketEvent);
  function connect(es) {
    const st = es[S];
    if (st.state === 2) return;
    st.ctrl = new AbortController();
    const headers = { Accept: 'text/event-stream', 'Cache-Control': 'no-cache' };
    if (st.lastId) {
      // EventSource encodes the ID as UTF-8. Fetch header values take bytes.
      let value = '';
      for (const byte of new g.TextEncoder().encode(st.lastId)) value += String.fromCharCode(byte);
      headers['Last-Event-ID'] = value;
    }
    g.fetch(st.url, { headers, credentials: st.withCredentials ? 'include' : 'same-origin', signal: st.ctrl.signal }).then((r) => {
      if (st.state === 2) return;
      if (!r.ok || !/^text\/event-stream/i.test(r.headers.get('content-type') || '')) { st.state = 2; es.dispatchEvent(new Event('error')); return; }
      st.state = 1;
      es.dispatchEvent(new Event('open'));
      return r.text().then((text) => {
        parseEvents(es, text);
        if (st.state === 2) return;
        st.state = 0;
        es.dispatchEvent(new Event('error'));
        setTimeout(() => connect(es), st.retry);
      });
    }, () => {
      if (st.state === 2) return;
      st.state = 0;
      es.dispatchEvent(new Event('error'));
      setTimeout(() => connect(es), st.retry);
    });
  }
  function parseEvents(es, text) {
    const st = es[S];
    let data = '', type = '', id = null;
    for (const line of text.replace(/\r\n?/g, '\n').split('\n')) {
      if (line === '') {
        if (id !== null) st.lastId = id;
        if (data) {
          const ev = new g.MessageEvent(type || 'message', { data: data.endsWith('\n') ? data.slice(0, -1) : data, origin: new URL(st.url).origin, lastEventId: st.lastId });
          es.dispatchEvent(ev);
        }
        data = ''; type = ''; id = null;
        continue;
      }
      if (line[0] === ':') continue;
      const i = line.indexOf(':');
      const field = i < 0 ? line : line.slice(0, i);
      let value = i < 0 ? '' : line.slice(i + 1);
      if (value[0] === ' ') value = value.slice(1);
      if (field === 'event') type = value;
      else if (field === 'data') data += value + '\n';
      else if (field === 'id' && !value.includes('\0')) id = value;
      else if (field === 'retry' && /^\d+$/.test(value)) st.retry = +value;
    }
  }
  define('EventSource', EventSource);
})();
