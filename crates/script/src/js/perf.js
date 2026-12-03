// High Resolution Time / Performance Timeline / User Timing / Navigation
// Timing / Resource Timing / Paint Timing / requestIdleCallback.
(function () {
  'use strict';
  // Internal state keys shared by the realms of the agent (see agentSymbol).
  const agentSymbol = (name) => (globalThis.__rhNative && globalThis.__rhNative.agentSymbol) ? globalThis.__rhNative.agentSymbol(name) : Symbol(name);
  // The engine's own timers, bound now: internal tasks (port messages,
  // idle callbacks, observer deliveries, ...) must not go through a page's
  // replacement of these globals, which may wrap, delay or drop them.
  const { setTimeout, clearTimeout, setInterval, clearInterval, requestAnimationFrame, cancelAnimationFrame, queueMicrotask } = globalThis;
  const g = globalThis;
  const N = g.__rhNative;
  const define = (name, value) => Object.defineProperty(g, name, { value, writable: true, configurable: true });
  const hidden = (o, k, v) => Object.defineProperty(o, k, { value: v, writable: true, configurable: true });
  const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const S = agentSymbol('perf.perf');
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const domError = (msg, name) => new g.DOMException(msg, name);
  const perf = g.performance;
  const nativeNow = perf.now.bind(perf);
  const origin = perf.timeOrigin;
  // Move the instance's own members onto Performance.prototype.
  for (const k of Object.getOwnPropertyNames(perf)) { try { delete perf[k]; } catch (e) {} }
  const entries = [];
  const observers = new Set();
  let nextId = 1;
  let navigationId = 1;

  class PerformanceEntry {
    constructor() { ILLEGAL(); }
    get name() { return this[S].name; }
    get entryType() { return this[S].entryType; }
    get startTime() { return this[S].startTime; }
    get duration() { return this[S].duration; }
    get id() { return this[S].id; }
    get navigationId() { return this[S].navigationId; }
    toJSON() { const o = {}; for (let p = Object.getPrototypeOf(this); p && p !== Object.prototype; p = Object.getPrototypeOf(p)) for (const k of Object.getOwnPropertyNames(p)) { const d = Object.getOwnPropertyDescriptor(p, k); if (d.get && !(k in o)) { const v = this[k]; if (typeof v !== 'function' && typeof v !== 'object' || v === null) o[k] = v; } } return o; }
  }
  tag(PerformanceEntry, 'PerformanceEntry');
  function entry(C, data) {
    const e = Object.create(C.prototype);
    hidden(e, S, Object.assign({ id: nextId++, navigationId, duration: 0 }, data));
    return e;
  }
  function record(e) {
    entries.push(e);
    for (const o of observers) {
      if (!o[S].types.has(e.entryType)) continue;
      o[S].queue.push(e);
      if (!o[S].scheduled) { o[S].scheduled = true; setTimeout(() => deliver(o), 0); }
    }
  }
  function deliver(o) {
    o[S].scheduled = false;
    const list = o[S].queue;
    o[S].queue = [];
    if (!list.length) return;
    const l = Object.create(PerformanceObserverEntryList.prototype);
    hidden(l, S, list);
    try { o[S].callback.call(o, l, o, { droppedEntriesCount: 0 }); } catch (e) { console.error('Uncaught ' + (e && e.stack || e)); }
  }

  class PerformanceMark extends PerformanceEntry {
    constructor(name, options = {}) {
      super();
      void 0;
      throw new Error('unreachable');
    }
    get detail() { return this[S].detail; }
  }
  // Constructible PerformanceMark (super() above never runs).
  const PM = function PerformanceMark(name, options = {}) {
    if (!new.target) throw new TypeError("Failed to construct 'PerformanceMark': Please use the 'new' operator.");
    if (arguments.length < 1) throw new TypeError("Failed to construct 'PerformanceMark': 1 argument required, but only 0 present.");
    const start = options && options.startTime !== undefined ? +options.startTime : nativeNow();
    if (start < 0) throw new TypeError("Failed to construct 'PerformanceMark': 'startTime' cannot be negative.");
    const detail = options && options.detail !== undefined ? g.structuredClone(options.detail) : null;
    const e = Object.create(new.target.prototype);
    hidden(e, S, { id: nextId++, navigationId, name: String(name), entryType: 'mark', startTime: start, duration: 0, detail });
    return e;
  };
  PM.prototype = PerformanceMark.prototype;
  Object.defineProperty(PerformanceMark.prototype, 'constructor', { value: PM, writable: true, configurable: true });
  Object.setPrototypeOf(PM, PerformanceEntry);
  tag(PerformanceMark, 'PerformanceMark');
  class PerformanceMeasure extends PerformanceEntry { get detail() { return this[S].detail; } }
  tag(PerformanceMeasure, 'PerformanceMeasure');
  class PerformanceNavigationTimingBase extends PerformanceEntry {}
  void PerformanceNavigationTimingBase;
  const RT_FIELDS = ['initiatorType', 'deliveryType', 'nextHopProtocol', 'workerStart', 'redirectStart', 'redirectEnd', 'fetchStart', 'domainLookupStart', 'domainLookupEnd', 'connectStart', 'connectEnd', 'secureConnectionStart', 'requestStart', 'finalResponseHeadersStart', 'firstInterimResponseStart', 'responseStart', 'responseEnd', 'transferSize', 'encodedBodySize', 'decodedBodySize', 'responseStatus', 'renderBlockingStatus', 'contentType', 'contentEncoding'];
  class PerformanceResourceTiming extends PerformanceEntry {
    get serverTiming() { return Object.freeze([]); }
  }
  const getter = (k, fn) => Object.getOwnPropertyDescriptor({ get [k]() { return fn.call(this); } }, k).get;
  for (const k of RT_FIELDS) Object.defineProperty(PerformanceResourceTiming.prototype, k, { get: getter(k, function () { return this[S][k] ?? (typeof this[S].fetchStart === 'number' && /Start|End|Size|Status/.test(k) ? 0 : ''); }), configurable: true, enumerable: true });
  tag(PerformanceResourceTiming, 'PerformanceResourceTiming');
  class PerformanceNavigationTiming extends PerformanceResourceTiming {}
  const NT_FIELDS = ['unloadEventStart', 'unloadEventEnd', 'domInteractive', 'domContentLoadedEventStart', 'domContentLoadedEventEnd', 'domComplete', 'loadEventStart', 'loadEventEnd', 'type', 'redirectCount', 'criticalCHRestart', 'activationStart', 'notRestoredReasons', 'confidence'];
  for (const k of NT_FIELDS) Object.defineProperty(PerformanceNavigationTiming.prototype, k, { get: getter(k, function () { return this[S][k] ?? (k === 'type' ? 'navigate' : k === 'notRestoredReasons' || k === 'confidence' ? null : 0); }), configurable: true, enumerable: true });
  tag(PerformanceNavigationTiming, 'PerformanceNavigationTiming');
  class PerformanceTimingConfidence { constructor() { ILLEGAL(); } get randomizedTriggerRate() { return 0; } get value() { return 'high'; } toJSON() { return { randomizedTriggerRate: 0, value: 'high' }; } }
  tag(PerformanceTimingConfidence, 'PerformanceTimingConfidence');
  class PerformancePaintTiming extends PerformanceEntry {
    get paintTime() { return this[S].startTime; }
    get presentationTime() { return this[S].startTime; }
  }
  tag(PerformancePaintTiming, 'PerformancePaintTiming');
  class VisibilityStateEntry extends PerformanceEntry {}
  tag(VisibilityStateEntry, 'VisibilityStateEntry');

  // Legacy Navigation Timing (performance.timing / performance.navigation).
  const navTimes = { start: 0, interactive: 0, dclStart: 0, dclEnd: 0, complete: 0, loadStart: 0, loadEnd: 0 };
  class PerformanceTiming { constructor() { ILLEGAL(); } toJSON() { const o = {}; for (const k of TIMING_FIELDS) o[k] = this[k]; return o; } }
  const TIMING_FIELDS = ['navigationStart', 'unloadEventStart', 'unloadEventEnd', 'redirectStart', 'redirectEnd', 'fetchStart', 'domainLookupStart', 'domainLookupEnd', 'connectStart', 'connectEnd', 'secureConnectionStart', 'requestStart', 'responseStart', 'responseEnd', 'domLoading', 'domInteractive', 'domContentLoadedEventStart', 'domContentLoadedEventEnd', 'domComplete', 'loadEventStart', 'loadEventEnd'];
  const abs = (rel) => Math.round(origin + rel);
  for (const k of TIMING_FIELDS) {
    Object.defineProperty(PerformanceTiming.prototype, k, {
      get() {
        switch (k) {
          case 'unloadEventStart': case 'unloadEventEnd': case 'redirectStart': case 'redirectEnd': case 'secureConnectionStart': return 0;
          case 'domInteractive': return navTimes.interactive ? abs(navTimes.interactive) : 0;
          case 'domContentLoadedEventStart': return navTimes.dclStart ? abs(navTimes.dclStart) : 0;
          case 'domContentLoadedEventEnd': return navTimes.dclEnd ? abs(navTimes.dclEnd) : 0;
          case 'domComplete': return navTimes.complete ? abs(navTimes.complete) : 0;
          case 'loadEventStart': return navTimes.loadStart ? abs(navTimes.loadStart) : 0;
          case 'loadEventEnd': return navTimes.loadEnd ? abs(navTimes.loadEnd) : 0;
          default: return Math.round(origin);
        }
      }, configurable: true, enumerable: true,
    });
  }
  tag(PerformanceTiming, 'PerformanceTiming');
  class PerformanceNavigation { constructor() { ILLEGAL(); } get type() { return 0; } get redirectCount() { return 0; } toJSON() { return { type: 0, redirectCount: 0 }; } }
  for (const [k, v] of Object.entries({ TYPE_NAVIGATE: 0, TYPE_RELOAD: 1, TYPE_BACK_FORWARD: 2, TYPE_RESERVED: 255 })) { Object.defineProperty(PerformanceNavigation, k, { value: v, enumerable: true }); Object.defineProperty(PerformanceNavigation.prototype, k, { value: v, enumerable: true }); }
  tag(PerformanceNavigation, 'PerformanceNavigation');
  const timingObj = Object.create(PerformanceTiming.prototype);
  const navigationObj = Object.create(PerformanceNavigation.prototype);

  const navEntry = entry(PerformanceNavigationTiming, { name: document.URL, entryType: 'navigation', startTime: 0, initiatorType: 'navigation', deliveryType: '', nextHopProtocol: 'http/1.1', fetchStart: 0, requestStart: 0, responseStart: 0, responseEnd: 0, transferSize: 0, encodedBodySize: 0, decodedBodySize: 0, responseStatus: 200, type: 'navigate' });
  entries.push(navEntry);
  const mark = (k) => () => { navTimes[k] = nativeNow(); };
  document.addEventListener('readystatechange', () => {
    const t = nativeNow();
    if (document.readyState === 'interactive') { navTimes.interactive = t; navEntry[S].domInteractive = t; }
    if (document.readyState === 'complete') { navTimes.complete = t; navEntry[S].domComplete = t; }
  });
  document.addEventListener('DOMContentLoaded', () => { navTimes.dclStart = nativeNow(); navEntry[S].domContentLoadedEventStart = navTimes.dclStart; setTimeout(() => {}, 0); navTimes.dclEnd = navTimes.dclStart; navEntry[S].domContentLoadedEventEnd = navTimes.dclStart; }, { capture: true });
  g.addEventListener('load', () => {
    navTimes.loadStart = nativeNow();
    navEntry[S].loadEventStart = navTimes.loadStart;
    setTimeout(() => {
      navTimes.loadEnd = nativeNow();
      navEntry[S].loadEventEnd = navTimes.loadEnd;
      navEntry[S].duration = navTimes.loadEnd;
      // Paint timing: the first rendering after load.
      const fp = Math.min(navTimes.interactive || navTimes.loadStart, navTimes.loadStart);
      record(entry(PerformancePaintTiming, { name: 'first-paint', entryType: 'paint', startTime: fp }));
      record(entry(PerformancePaintTiming, { name: 'first-contentful-paint', entryType: 'paint', startTime: fp }));
    }, 0);
  }, { capture: true });
  void mark;
  entries.push(entry(VisibilityStateEntry, { name: 'visible', entryType: 'visibility-state', startTime: 0 }));

  // ---------------------------------------------------------- Performance
  const P = g.Performance;
  const pm = (name, fn) => hidden(P.prototype, name, fn);
  pm('now', function now() { return nativeNow(); });
  Object.defineProperty(P.prototype, 'timeOrigin', { get() { return origin; }, configurable: true, enumerable: true });
  Object.defineProperty(P.prototype, 'timing', { get() { return timingObj; }, configurable: true, enumerable: true });
  Object.defineProperty(P.prototype, 'navigation', { get() { return navigationObj; }, configurable: true, enumerable: true });
  Object.defineProperty(P.prototype, 'eventCounts', { get() { return eventCounts; }, configurable: true, enumerable: true });
  Object.defineProperty(P.prototype, 'interactionCount', { get() { return 0; }, configurable: true, enumerable: true });
  const eventCounts = new Map();
  pm('toJSON', function toJSON() { return { timeOrigin: origin, timing: timingObj.toJSON(), navigation: navigationObj.toJSON(), eventCounts: {} }; });
  // Resource entries live only in the (bounded) resource timing buffer;
  // `entries` holds the other types.
  const visible = () => entries.concat(resourceBuffer);
  pm('getEntries', function getEntries() { return visible().sort((a, b) => a.startTime - b.startTime); });
  pm('getEntriesByType', function getEntriesByType(type) { type = String(type); return type === 'resource' ? resourceBuffer.slice() : entries.filter((e) => e.entryType === type); });
  pm('getEntriesByName', function getEntriesByName(name, type) { return visible().filter((e) => e.name === String(name) && (type === undefined || e.entryType === String(type))); });
  pm('mark', function mark(name, options) {
    if (TIMING_FIELDS.includes(String(name))) throw new SyntaxError(`Failed to execute 'mark' on 'Performance': '${name}' is part of the PerformanceTiming interface, and cannot be used as a mark name.`);
    const e = new PM(name, options);
    record(e);
    return e;
  });
  const markTime = (v, what) => {
    if (typeof v === 'number') { if (v < 0) throw new TypeError(`'${what}' cannot be negative.`); return v; }
    const s = String(v);
    for (let i = entries.length - 1; i >= 0; i--) if (entries[i].entryType === 'mark' && entries[i].name === s) return entries[i].startTime;
    if (TIMING_FIELDS.includes(s)) { const t = timingObj[s]; if (!t) throw domError(`Failed to execute 'measure' on 'Performance': '${s}' is empty: either the event hasn't happened yet, or it would provide cross-origin timing information.`, 'InvalidAccessError'); return t - origin; }
    throw new SyntaxError(`Failed to execute 'measure' on 'Performance': The mark '${s}' does not exist.`);
  };
  pm('measure', function measure(name, startOrOptions, endMark) {
    let start = 0, end = nativeNow(), detail = null;
    if (startOrOptions && typeof startOrOptions === 'object') {
      const o = startOrOptions;
      if (o.start !== undefined) start = markTime(o.start, 'start');
      if (o.end !== undefined) end = markTime(o.end, 'end');
      if (o.duration !== undefined) { if (o.end !== undefined) end = end; else end = start + +o.duration; if (o.start === undefined && o.end !== undefined) start = end - +o.duration; }
      if (o.detail !== undefined) detail = g.structuredClone(o.detail);
    } else {
      if (startOrOptions !== undefined) start = markTime(startOrOptions, 'start');
      if (endMark !== undefined) end = markTime(endMark, 'end');
    }
    const e = entry(PerformanceMeasure, { name: String(name), entryType: 'measure', startTime: start, duration: end - start, detail });
    record(e);
    return e;
  });
  const clear = (type) => function (name) { for (let i = entries.length - 1; i >= 0; i--) if (entries[i].entryType === type && (name === undefined || entries[i].name === String(name))) entries.splice(i, 1); };
  pm('clearMarks', clear('mark'));
  pm('clearMeasures', clear('measure'));
  let resourceBuffer = [];
  let bufferSize = 250;
  pm('clearResourceTimings', function clearResourceTimings() { resourceBuffer = []; setWanted(true); });
  pm('setResourceTimingBufferSize', function setResourceTimingBufferSize(n) { bufferSize = n >>> 0; setWanted(true); });
  // Whether a new resource entry could be kept or seen: when not, the
  // engine drops its records before any script work (see setWanted).
  let rtWanted = true, fullListener = false;
  const setWanted = (v) => { if (v !== rtWanted) { rtWanted = v; if (N.setResourceTimingWanted) N.setResourceTimingWanted(v); } };
  function resourceWanted() {
    if (resourceBuffer.length < bufferSize || fullListener || perf.onresourcetimingbufferfull) return true;
    for (const o of observers) if (o[S].types.has('resource')) return true;
    return false;
  }
  pm('measureUserAgentSpecificMemory', function () { return Promise.resolve({ bytes: 0, breakdown: [] }); });
  N.installHandlers(P.prototype, ['resourcetimingbufferfull']);
  {
    const d = Object.getOwnPropertyDescriptor(P.prototype, 'onresourcetimingbufferfull');
    if (d && d.set) Object.defineProperty(P.prototype, 'onresourcetimingbufferfull', { get: d.get, set: Object.getOwnPropertyDescriptor({ set onresourcetimingbufferfull(v) { d.set.call(this, v); setWanted(true); } }, 'onresourcetimingbufferfull').set, configurable: true, enumerable: d.enumerable });
    const add = g.EventTarget.prototype.addEventListener;
    pm('addEventListener', function addEventListener(type) { if (String(type) === 'resourcetimingbufferfull') { fullListener = true; setWanted(true); } return add.apply(this, arguments); });
  }
  // Resource Timing entries: fetch()/XMLHttpRequest from here, other
  // subresources from the engine (setResourceTimingHook). Only one
  // connection phase is modelled: its marks equal fetchStart. Detailed
  // timing needs a same-origin response or a passing Timing-Allow-Origin;
  // status and content type need a CORS-same-origin response.
  const pageOrigin = () => { try { return g.location.origin; } catch (e) { return 'null'; } };
  const sameOrigin = (name, url) => { try { const own = pageOrigin(); return new URL(name).origin === own && new URL(url || name).origin === own; } catch (e) { return false; } };
  function timingAllowed(name, url, tao, crossOriginRedirect) {
    const own = pageOrigin();
    // (Only the final response's Timing-Allow-Origin is known here.)
    if (!crossOriginRedirect && sameOrigin(name, url)) return true;
    if (tao == null) return false;
    return String(tao).split(',').some((v) => { v = v.trim(); return v === '*' || v === own; });
  }
  // MIME Sniffing: minimize a supported MIME type (from its essence).
  const JS_MIME = /^(application\/(x-)?(ecma|java)script|text\/(x-)?(ecma|java)script|text\/javascript1\.[0-5]|text\/jscript|text\/livescript)$/;
  function minimizeMIME(essence) {
    if (!essence) return '';
    if (JS_MIME.test(essence)) return 'text/javascript';
    if (/\+json$/.test(essence) || essence === 'application/json' || essence === 'text/json') return 'application/json';
    if (essence === 'image/svg+xml') return essence;
    if (/\+xml$/.test(essence) || essence === 'text/xml' || essence === 'application/xml') return 'application/xml';
    return essence;
  }
  // Resource Timing buffering: a full buffer queues entries in a secondary
  // buffer and fires one resourcetimingbufferfull task; what still does
  // not fit after the event handlers ran is dropped.
  let secondary = [], bufferFullPending = false;
  function bufferResource(e) {
    if (!secondary.length && resourceBuffer.length < bufferSize) { resourceBuffer.push(e); return; }
    secondary.push(e);
    if (bufferFullPending) return;
    bufferFullPending = true;
    setTimeout(() => {
      while (secondary.length) {
        const before = secondary.length;
        if (resourceBuffer.length >= bufferSize) perf.dispatchEvent(new Event('resourcetimingbufferfull'));
        while (secondary.length && resourceBuffer.length < bufferSize) resourceBuffer.push(secondary.shift());
        if (secondary.length === before) break;
      }
      secondary = [];
      bufferFullPending = false;
      setWanted(resourceWanted());
    }, 0);
  }
  function addResource(name, initiatorType, start, responseStart, end, r) {
    if (!rtWanted && !resourceWanted()) return;
    const allowed = timingAllowed(name, r.url, r.tao, r.crossOriginRedirect);
    const exposed = !r.crossOriginRedirect && (r.responseType === 'cors' || (r.responseType === 'basic' && sameOrigin(name, r.url)));
    const f = { name, entryType: 'resource', startTime: start, duration: end - start, initiatorType, deliveryType: '', nextHopProtocol: '',
      workerStart: 0, redirectStart: 0, redirectEnd: 0, fetchStart: start, domainLookupStart: 0, domainLookupEnd: 0, connectStart: 0, connectEnd: 0,
      secureConnectionStart: 0, requestStart: 0, finalResponseHeadersStart: 0, firstInterimResponseStart: 0, responseStart: 0, responseEnd: end,
      transferSize: 0, encodedBodySize: 0, decodedBodySize: 0, responseStatus: exposed ? r.status || 0 : 0,
      renderBlockingStatus: 'non-blocking', contentType: exposed ? minimizeMIME(r.contentType) : '', contentEncoding: '' };
    if (allowed && r.status) {
      const size = r.size > 0 ? r.size : 0;
      Object.assign(f, { nextHopProtocol: 'http/1.1', domainLookupStart: start, domainLookupEnd: start, connectStart: start, connectEnd: start,
        secureConnectionStart: /^https:/.test(r.url || name) ? start : 0, requestStart: start, finalResponseHeadersStart: responseStart,
        responseStart, encodedBodySize: size, decodedBodySize: size, transferSize: size + 300,
        contentEncoding: /^(gzip|deflate|br|zstd|dcb|dcz)$/.test(r.contentEncoding || '') ? r.contentEncoding : '' });
      if (r.redirected) { f.redirectStart = start; f.redirectEnd = start; }
    }
    const e = entry(PerformanceResourceTiming, f);
    bufferResource(e);
    if (!secondary.length && resourceBuffer.length >= bufferSize) setWanted(resourceWanted());
    for (const o of observers) if (o[S].types.has('resource')) { o[S].queue.push(e); if (!o[S].scheduled) { o[S].scheduled = true; setTimeout(() => deliver(o), 0); } }
  }
  if (N.setResourceTimingHook && g.document) N.setResourceTimingHook(function (list) {
    const now = nativeNow();
    for (const r of list) {
      if (/^(data|blob|about):/.test(r.name)) continue;
      const start = Math.max(0, Math.min(r.startTime, now)), response = Math.max(start, Math.min(r.responseStart, now));
      addResource(r.name, r.initiatorType, start, response, response,
        { url: r.url, status: r.status, responseType: r.responseType, redirected: r.redirected, contentType: r.contentType,
          contentEncoding: r.contentEncoding, size: r.contentLength, tao: r.timingAllowOrigin, crossOriginRedirect: r.crossOriginRedirect });
    }
  });
  const contentLength = (v) => (v == null || v === '' ? 0 : +v);
  const essence = (v) => (v ? String(v).split(';')[0].trim().toLowerCase() : '');
  const nativeFetch = g.fetch;
  // Workers have no document: their URLs resolve against their location.
  const baseURL = () => (g.document ? g.document.baseURI : String(g.location && g.location.href));
  hidden(g, 'fetch', function fetch(input, init) {
    const start = nativeNow();
    let url;
    try { url = new URL(input instanceof g.Request ? input.url : String(input), baseURL()).href; } catch (e) { url = String(input); }
    const p = nativeFetch.call(this, input, init);
    p.then((r) => {
      if (!rtWanted && !resourceWanted()) return;
      const t = nativeNow();
      const h = r.headers;
      addResource(url, 'fetch', start, t, t, { url: r.url || url, status: r.status, responseType: r.type, redirected: r.redirected,
        contentType: essence(h.get('content-type')), contentEncoding: h.get('content-encoding'), size: contentLength(h.get('content-length')), tao: h.get('timing-allow-origin') });
    }, () => { const t = nativeNow(); addResource(url, 'fetch', start, t, t, { status: 0, responseType: 'error' }); });
    return p;
  });
  if (g.XMLHttpRequest) {
    const nativeOpen = g.XMLHttpRequest.prototype.open, nativeSend = g.XMLHttpRequest.prototype.send;
    hidden(g.XMLHttpRequest.prototype, 'open', function open(method, url) { hidden(this, S, { url: (() => { try { return new URL(url, baseURL()).href; } catch (e) { return String(url); } })() }); return nativeOpen.apply(this, arguments); });
    hidden(g.XMLHttpRequest.prototype, 'send', function send() {
      const st = this[S];
      if (st) {
        const start = nativeNow();
        this.addEventListener('loadend', () => {
          if (!rtWanted && !resourceWanted()) return;
          const t = nativeNow();
          const ok = this.status !== 0;
          const header = (n) => (ok ? this.getResponseHeader(n) : null);
          addResource(st.url, 'xmlhttprequest', start, t, t, { url: this.responseURL || st.url, status: this.status, responseType: ok ? (timingAllowed(st.url, this.responseURL) ? 'basic' : 'cors') : 'error',
            redirected: !!this.responseURL && this.responseURL !== st.url, contentType: essence(header('content-type')), contentEncoding: header('content-encoding'),
            size: contentLength(header('content-length')), tao: header('timing-allow-origin') });
        }, { once: true });
      }
      return nativeSend.apply(this, arguments);
    });
  }

  // ------------------------------------------------- PerformanceObserver
  const SUPPORTED = Object.freeze(['mark', 'measure', 'navigation', 'resource', 'paint', 'visibility-state']);
  class PerformanceObserverEntryList {
    constructor() { ILLEGAL(); }
    getEntries() { return this[S].slice(); }
    getEntriesByType(t) { return this[S].filter((e) => e.entryType === String(t)); }
    getEntriesByName(n, t) { return this[S].filter((e) => e.name === String(n) && (t === undefined || e.entryType === String(t))); }
  }
  tag(PerformanceObserverEntryList, 'PerformanceObserverEntryList');
  class PerformanceObserver {
    constructor(callback) {
      if (typeof callback !== 'function') throw new TypeError("Failed to construct 'PerformanceObserver': The callback provided as parameter 1 is not a function.");
      hidden(this, S, { callback, types: new Set(), queue: [], scheduled: false });
    }
    static get supportedEntryTypes() { return SUPPORTED; }
    observe(options = {}) {
      const types = options.entryTypes ? Array.from(options.entryTypes) : options.type !== undefined ? [options.type] : null;
      if (!types) throw new TypeError("Failed to execute 'observe' on 'PerformanceObserver': An observe() call must include either entryTypes or type arguments.");
      if (options.entryTypes && options.type !== undefined) throw new TypeError("Failed to execute 'observe' on 'PerformanceObserver': An observe() call must not include both entryTypes and type arguments.");
      const supported = [];
      for (const t of types) {
        const type = String(t);
        if (SUPPORTED.includes(type)) supported.push(type);
      }
      if (!supported.length) return;
      if (options.entryTypes) this[S].types.clear();
      for (const t of supported) this[S].types.add(t);
      observers.add(this);
      if (this[S].types.has('resource')) setWanted(true);
      if (options.buffered && options.type !== undefined) {
        const buffered = String(options.type) === 'resource' ? resourceBuffer.slice() : entries.filter((e) => e.entryType === String(options.type));
        if (buffered.length) { this[S].queue.push(...buffered); if (!this[S].scheduled) { this[S].scheduled = true; setTimeout(() => deliver(this), 0); } }
      }
    }
    disconnect() { observers.delete(this); this[S].queue = []; }
    takeRecords() { const q = this[S].queue; this[S].queue = []; return q; }
  }
  tag(PerformanceObserver, 'PerformanceObserver');

  // -------------------------------------------------- requestIdleCallback
  class IdleDeadline {
    constructor() { ILLEGAL(); }
    get didTimeout() { return this[S].didTimeout; }
    timeRemaining() { const st = this[S]; return Math.max(0, st.deadline - st.now()); }
  }
  tag(IdleDeadline, 'IdleDeadline');
  const idle = new Map();
  let idleId = 0;
  hidden(g, 'requestIdleCallback', function requestIdleCallback(cb, options) {
    if (typeof cb !== 'function') throw new TypeError("Failed to execute 'requestIdleCallback' on 'Window': The callback provided as parameter 1 is not a function.");
    const id = ++idleId;
    const timeout = options && options.timeout > 0 ? +options.timeout : 0;
    const start = nativeNow();
    // Idle periods: after pending work, ~1 frame later.
    const t = setTimeout(() => {
      if (!idle.has(id)) return;
      idle.delete(id);
      const d = Object.create(IdleDeadline.prototype);
      // (The deadline's own global's clock: another realm's timeRemaining
      // measures it against this time origin.)
      hidden(d, S, { didTimeout: timeout > 0 && nativeNow() - start >= timeout, deadline: nativeNow() + 49, now: nativeNow });
      cb(d);
    }, 1);
    idle.set(id, t);
    return id;
  });
  hidden(g, 'cancelIdleCallback', function cancelIdleCallback(id) { const t = idle.get(id); if (t !== undefined) { clearTimeout(t); idle.delete(id); } });

  define('PerformanceEntry', PerformanceEntry);
  define('PerformanceMark', PM);
  define('PerformanceMeasure', PerformanceMeasure);
  define('PerformanceResourceTiming', PerformanceResourceTiming);
  define('PerformanceNavigationTiming', PerformanceNavigationTiming);
  define('PerformanceTimingConfidence', PerformanceTimingConfidence);
  define('PerformancePaintTiming', PerformancePaintTiming);
  define('VisibilityStateEntry', VisibilityStateEntry);
  define('PerformanceTiming', PerformanceTiming);
  define('PerformanceNavigation', PerformanceNavigation);
  define('PerformanceObserver', PerformanceObserver);
  define('PerformanceObserverEntryList', PerformanceObserverEntryList);
  define('IdleDeadline', IdleDeadline);
})();
