// WebSocketStream and WebSocketError (WHATWG WebSockets, "The
// WebSocketStream interface"): a promise- and stream-based interface over
// the engine's WebSocket connection. Messages are read from a
// ReadableStream (strings, or Uint8Array for binary messages) and written
// to a WritableStream whose write() promises settle once the data has left
// the send buffer.
(function (bindings, exports) {
  'use strict';
  const { g, N, defineProperty, WeakMap, setTimeout } = bindings;
  const WS = g.WebSocket, DOMExceptionC = g.DOMException, URLC = g.URL;
  const { ReadableStream: ReadableStreamC, WritableStream: WritableStreamC } = N.streamHooks;
  const AbortSignalC = g.AbortSignal;
  const TextEncoderC = g.TextEncoder, ArrayBufferC = ArrayBuffer, Uint8ArrayC = Uint8Array, SAB = g.SharedArrayBuffer;
  const define = (name, value) => defineProperty(exports, name, { value, writable: true, configurable: true });
  const utf8Length = (s) => new TextEncoderC().encode(s).length;
  const validCode = (c) => c === 1000 || (c >= 3000 && c <= 4999);
  const wellFormed = (s) => (s.toWellFormed ? s.toWellFormed() : s);
  const invalidState = (msg) => new DOMExceptionC(msg, 'InvalidStateError');

  // WebIDL dictionary member conversion: [EnforceRange] unsigned short.
  function enforceUShort(v, what) {
    const n = Number(v);
    if (!Number.isFinite(n)) throw new TypeError(`${what} is not a finite number.`);
    const t = Math.trunc(n);
    if (t < 0 || t > 0xffff) throw new TypeError(`${what} is outside the range of unsigned short.`);
    return t;
  }
  function dictionary(v, what) {
    if (v === undefined || v === null) return {};
    if (typeof v !== 'object' && typeof v !== 'function') throw new TypeError(`${what} is not an object.`);
    return v;
  }
  // Validate a close code and reason (WebSocketCloseInfo), defaulting the
  // code to 1000 when only a reason is given.
  function closeInfo(info, what) {
    const d = dictionary(info, what);
    let code = d.closeCode === undefined ? null : enforceUShort(d.closeCode, 'closeCode');
    const reason = d.reason === undefined ? '' : wellFormed(String(d.reason));
    if (code !== null && !validCode(code)) throw new DOMExceptionC(`The close code must be either 1000, or between 3000 and 4999. ${code} is neither.`, 'InvalidAccessError');
    if (code === null && reason !== '') code = 1000;
    if (utf8Length(reason) > 123) throw new DOMExceptionC('The close reason must not be greater than 123 UTF-8 bytes.', 'SyntaxError');
    return { code, reason };
  }

  const errorData = new WeakMap();
  class WebSocketError extends DOMExceptionC {
    constructor(message = '', init = undefined) {
      message = String(message);
      const { code, reason } = closeInfo(init, "Failed to construct 'WebSocketError': init");
      super(message, 'WebSocketError');
      errorData.set(this, { code, reason });
    }
    get closeCode() { return data(this).code; }
    get reason() { return data(this).reason; }
  }
  function data(e) {
    const d = errorData.get(e);
    if (!d) throw new TypeError('Illegal invocation');
    return d;
  }
  // An error for a closed connection: its code need not be one a script
  // may send (1006, 1005).
  function connectionError(message, code, reason) {
    const e = new WebSocketError(message);
    errorData.set(e, { code, reason });
    return e;
  }

  const S = new WeakMap();
  function state(o) {
    const st = S.get(o);
    if (!st) throw new TypeError('Illegal invocation');
    return st;
  }

  // Close the connection for a stream that was aborted or canceled: a
  // WebSocketError gives the code and reason, anything else none.
  function closeWithReason(st, reason) {
    if (st.ws.readyState >= 2) return;
    const d = errorData.get(reason);
    if (d && d.code !== null) st.ws.close(d.code, d.reason);
    else st.ws.close();
  }

  function waitSent(st) {
    return new Promise((resolve, reject) => {
      const check = () => {
        if (st.ws.readyState !== 1) { st.pending--; reject(invalidState('The WebSocket was closed before the message was sent.')); return; }
        if (st.ws.bufferedAmount === 0) { st.pending--; resolve(); return; }
        setTimeout(check, 5);
      };
      st.pending++;
      check();
    });
  }

  function makeStreams(st) {
    const readable = new ReadableStreamC({
      start(c) { st.readController = c; },
      cancel(reason) { closeWithReason(st, reason); },
    });
    const writable = new WritableStreamC({
      start(c) { st.writeController = c; },
      write(chunk) {
        if (N.isArrayBuffer(chunk)) {
          if (chunk.resizable) throw new TypeError('A resizable ArrayBuffer cannot be sent.');
          st.ws.send(chunk.slice(0));
        } else if (ArrayBufferC.isView(chunk)) {
          if (SAB && chunk.buffer instanceof SAB) throw new TypeError('A view on a SharedArrayBuffer cannot be sent.');
          if (chunk.buffer.resizable) throw new TypeError('A view on a resizable ArrayBuffer cannot be sent.');
          st.ws.send(new Uint8ArrayC(chunk.buffer, chunk.byteOffset, chunk.byteLength).slice());
        } else {
          st.ws.send(String(chunk));
        }
        return waitSent(st);
      },
      close() {
        return new Promise((resolve) => {
          st.closeWaiters.push(resolve);
          if (st.ws.readyState < 2) st.ws.close();
        });
      },
      abort(reason) { closeWithReason(st, reason); },
    });
    return { readable, writable };
  }

  class WebSocketStream {
    constructor(url, options = undefined) {
      if (arguments.length < 1) throw new TypeError("Failed to construct 'WebSocketStream': 1 argument required, but only 0 present.");
      const opts = dictionary(options, "Failed to construct 'WebSocketStream': options");
      let protocols = [];
      if (opts.protocols !== undefined) {
        const p = opts.protocols;
        if (p === null || (typeof p !== 'object' && typeof p !== 'function') || typeof p[Symbol.iterator] !== 'function') throw new TypeError("Failed to construct 'WebSocketStream': protocols is not a sequence.");
        protocols = Array.from(p, String);
      }
      const signal = opts.signal;
      if (signal !== undefined && !(signal instanceof AbortSignalC)) throw new TypeError("Failed to construct 'WebSocketStream': signal is not an AbortSignal.");
      let resolveOpened, rejectOpened, resolveClosed, rejectClosed;
      const opened = new Promise((res, rej) => { resolveOpened = res; rejectOpened = rej; });
      const closed = new Promise((res, rej) => { resolveClosed = res; rejectClosed = rej; });
      opened.catch(() => {});
      closed.catch(() => {});
      const st = { ws: null, url: '', opened, closed, settled: false, open: false, pending: 0, closeWaiters: [], readController: null, writeController: null };
      S.set(this, st);
      if (signal && signal.aborted) {
        // Validate the URL, then fail without connecting.
        let u;
        try { u = new URLC(String(url), g.document ? g.document.baseURI : g.location.href); } catch (e) { throw new DOMExceptionC(`Failed to construct 'WebSocketStream': The URL '${url}' is invalid.`, 'SyntaxError'); }
        if (u.protocol === 'http:') u.protocol = 'ws:';
        if (u.protocol === 'https:') u.protocol = 'wss:';
        st.url = u.href;
        st.settled = true;
        rejectOpened(signal.reason);
        rejectClosed(signal.reason);
        return;
      }
      let ws;
      try {
        ws = new WS(String(url), protocols);
      } catch (e) {
        throw new DOMExceptionC(String(e && e.message || e).replace("'WebSocket'", "'WebSocketStream'"), 'SyntaxError');
      }
      ws.binaryType = 'arraybuffer';
      st.ws = ws;
      st.url = ws.url;
      const onAbort = () => {
        if (st.open || st.settled) return;
        st.settled = true;
        ws.close();
        rejectOpened(signal.reason);
        rejectClosed(signal.reason);
      };
      if (signal) signal.addEventListener('abort', onAbort, { once: true });
      ws.addEventListener('open', () => {
        if (st.settled) return;
        st.open = true;
        const { readable, writable } = makeStreams(st);
        resolveOpened({ readable, writable, protocol: ws.protocol, extensions: ws.extensions });
      });
      ws.addEventListener('message', (e) => {
        if (!st.readController) return;
        const d = e.data;
        try { st.readController.enqueue(typeof d === 'string' ? d : new Uint8ArrayC(d)); } catch (err) { /* canceled */ }
      });
      ws.addEventListener('close', (e) => {
        if (signal) signal.removeEventListener('abort', onAbort);
        const waiters = st.closeWaiters.splice(0);
        if (st.settled) { for (const w of waiters) w(); return; }
        st.settled = true;
        const clean = e.wasClean && st.open && st.pending === 0;
        if (!st.open) {
          const err = connectionError('The WebSocket connection could not be established.', e.code, e.reason);
          rejectOpened(err);
          rejectClosed(err);
          return;
        }
        if (clean) {
          try { st.readController.close(); } catch (err) { /* already closed or canceled */ }
          try { st.writeController.error(invalidState('The WebSocket is closed.')); } catch (err) { /* already errored */ }
          for (const w of waiters) w();
          resolveClosed({ closeCode: e.code, reason: e.reason });
          return;
        }
        const err = connectionError('The WebSocket connection was closed uncleanly.', e.code, e.reason);
        try { st.readController.error(err); } catch (x) { /* already closed */ }
        try { st.writeController.error(err); } catch (x) { /* already errored */ }
        for (const w of waiters) w();
        rejectClosed(err);
      });
    }
    get url() { return state(this).url; }
    get opened() { return state(this).opened; }
    get closed() { return state(this).closed; }
    close(closeInfoArg = undefined) {
      const st = state(this);
      const { code, reason } = closeInfo(closeInfoArg, "Failed to execute 'close' on 'WebSocketStream': closeInfo");
      if (!st.ws || st.settled || st.ws.readyState >= 2) return;
      if (code === null) st.ws.close();
      else st.ws.close(code, reason);
    }
  }

  define('WebSocketError', WebSocketError);
  define('WebSocketStream', WebSocketStream);
})
