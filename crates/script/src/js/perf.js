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
  // The epoch time of the time origin (the native one is a monotonic clock).
  const origin = Date.now() - nativeNow();
  // Move the instance's own members onto Performance.prototype.
  for (const k of Object.getOwnPropertyNames(perf)) { try { delete perf[k]; } catch (e) {} }
  const entries = [];
  const observers = new Set();
  let nextId = 1;
  let navigationId = g.document ? 1 : 0;

  class PerformanceEntry {
    constructor() { ILLEGAL(); }
    get name() { return this[S].name; }
    get entryType() { return this[S].entryType; }
    get startTime() { return this[S].startTime; }
    get duration() { return this[S].duration; }
    get id() { return this[S].id; }
    get navigationId() { return this[S].navigationId; }
    toJSON() { if (!this || typeof this !== 'object' || !this[S]) throw new TypeError("Illegal invocation"); const o = {}; for (let p = Object.getPrototypeOf(this); p && p !== Object.prototype; p = Object.getPrototypeOf(p)) for (const k of Object.getOwnPropertyNames(p)) { const d = Object.getOwnPropertyDescriptor(p, k); if (d.get && !(k in o)) { const v = this[k]; if (typeof v !== 'function' && typeof v !== 'object' || v === null || k === 'detail' || k === 'intersectionRect') o[k] = v; } } return o; }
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
      if (e.entryType === 'event' && e.duration < o[S].threshold) continue;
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
    const opts = {};
    if (o[S].dropped !== null) { opts.droppedEntriesCount = o[S].dropped; o[S].dropped = null; }
    try { o[S].callback.call(o, l, o, opts); } catch (e) { N.reportCallbackError(e, o[S].callback); }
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
  // A WebIDL dictionary argument: undefined and null are empty, any other
  // non-object is a TypeError.
  const dict = (v, ctx) => {
    if (v === undefined || v === null) return {};
    if (typeof v !== 'object' && typeof v !== 'function') throw new TypeError(`${ctx}: The provided value is not of type 'dictionary'.`);
    return v;
  };
  const PM = function PerformanceMark(name, options) {
    if (!new.target) throw new TypeError("Failed to construct 'PerformanceMark': Please use the 'new' operator.");
    if (arguments.length < 1) throw new TypeError("Failed to construct 'PerformanceMark': 1 argument required, but only 0 present.");
    return createMark(new.target.prototype, name, options, "Failed to construct 'PerformanceMark'");
  };
  function createMark(proto, name, options, ctx) {
    name = String(name);
    options = dict(options, ctx);
    const startTime = options.startTime;
    const start = startTime !== undefined ? +startTime : nativeNow();
    if (startTime !== undefined && !Number.isFinite(start)) throw new TypeError(`${ctx}: The provided double value is non-finite.`);
    if (start < 0) throw new TypeError(`${ctx}: 'startTime' cannot be negative.`);
    const detail = options.detail !== undefined ? g.structuredClone(options.detail) : null;
    const e = Object.create(proto);
    hidden(e, S, { id: nextId++, navigationId, name, entryType: 'mark', startTime: start, duration: 0, detail });
    return e;
  }
  Object.defineProperty(PM, 'length', { value: 1, configurable: true });
  PM.prototype = PerformanceMark.prototype;
  Object.defineProperty(PM, 'prototype', { writable: false });
  Object.defineProperty(PerformanceMark.prototype, 'constructor', { value: PM, writable: true, configurable: true });
  Object.setPrototypeOf(PM, PerformanceEntry);
  tag(PerformanceMark, 'PerformanceMark');
  class PerformanceMeasure extends PerformanceEntry { get detail() { return this[S].detail; } }
  tag(PerformanceMeasure, 'PerformanceMeasure');
  class PerformanceNavigationTimingBase extends PerformanceEntry {}
  void PerformanceNavigationTimingBase;
  const RT_FIELDS = ['initiatorType', 'deliveryType', 'nextHopProtocol', 'workerStart', 'redirectStart', 'redirectEnd', 'fetchStart', 'domainLookupStart', 'domainLookupEnd', 'connectStart', 'connectEnd', 'secureConnectionStart', 'requestStart', 'finalResponseHeadersStart', 'firstInterimResponseStart', 'responseStart', 'responseEnd', 'transferSize', 'encodedBodySize', 'decodedBodySize', 'responseStatus', 'renderBlockingStatus', 'contentType', 'contentEncoding'];
  class PerformanceServerTiming {
    constructor() { ILLEGAL(); }
    get name() { return this[S].name; }
    get duration() { return this[S].duration; }
    get description() { return this[S].description; }
    toJSON() { if (!this || !this[S]) throw new TypeError('Illegal invocation'); return { name: this.name, duration: this.duration, description: this.description }; }
  }
  tag(PerformanceServerTiming, 'PerformanceServerTiming');
  // Parse a Server-Timing header value into frozen PerformanceServerTiming
  // objects: `name;dur=1.5;desc="text", other`.
  function parseServerTiming(header) {
    const out = [];
    const TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
    // Split on `sep` outside quoted strings.
    const split = (str, sep) => {
      const parts = []; let cur = '', inQ = false;
      for (let i = 0; i < str.length; i++) {
        const c = str[i];
        if (inQ) { cur += c; if (c === '\\' && i + 1 < str.length) cur += str[++i]; else if (c === '"') inQ = false; }
        else if (c === '"') { inQ = true; cur += c; }
        else if (c === sep) { parts.push(cur); cur = ''; }
        else cur += c;
      }
      parts.push(cur);
      return parts;
    };
    if (header) {
      for (const item of split(String(header), ',')) {
        const fields = split(item, ';');
        const name = fields[0].trim();
        if (!TOKEN.test(name)) continue;
        let duration = 0, description = '';
        for (const f of fields.slice(1)) {
          const eq = f.indexOf('=');
          const key = (eq < 0 ? f : f.slice(0, eq)).trim().toLowerCase();
          let v = eq < 0 ? '' : f.slice(eq + 1).trim();
          if (v[0] === '"') { v = v.slice(1); const end = v.lastIndexOf('"'); v = (end >= 0 ? v.slice(0, end) : v).replace(/\\(.)/g, '$1'); }
          if (key === 'dur') { const n = parseFloat(v); duration = /^[+-]?(\d|\.\d)/.test(v) && Number.isFinite(n) ? n : 0; }
          else if (key === 'desc') description = v;
        }
        const o = Object.create(PerformanceServerTiming.prototype);
        hidden(o, S, { name, duration, description });
        out.push(o);
      }
    }
    return Object.freeze(out);
  }
  const NO_SERVER_TIMING = Object.freeze([]);
  class PerformanceResourceTiming extends PerformanceEntry {
    get serverTiming() { return this[S].serverTiming || NO_SERVER_TIMING; }
  }
  for (const k of RT_FIELDS) Object.defineProperty(PerformanceResourceTiming.prototype, k, { get: Object.getOwnPropertyDescriptor({ get [k]() { return this[S][k] ?? (typeof this[S].fetchStart === 'number' && /Start|End|Size|Status/.test(k) ? 0 : ''); } }, k).get, configurable: true, enumerable: true });
  Object.defineProperty(PerformanceResourceTiming.prototype, 'toJSON', { value: function toJSON() { const o = PerformanceEntry.prototype.toJSON.call(this); o.serverTiming = Object.freeze(Array.from(this.serverTiming, (t) => t.toJSON())); return o; }, writable: true, configurable: true, enumerable: true });
  tag(PerformanceResourceTiming, 'PerformanceResourceTiming');
  class PerformanceNavigationTiming extends PerformanceResourceTiming {}
  const NT_FIELDS = ['unloadEventStart', 'unloadEventEnd', 'domInteractive', 'domContentLoadedEventStart', 'domContentLoadedEventEnd', 'domComplete', 'loadEventStart', 'loadEventEnd', 'type', 'redirectCount', 'criticalCHRestart', 'activationStart', 'notRestoredReasons', 'confidence'];
  for (const k of NT_FIELDS) Object.defineProperty(PerformanceNavigationTiming.prototype, k, { get: Object.getOwnPropertyDescriptor({ get [k]() { return this[S][k] ?? (k === 'type' ? 'navigate' : k === 'notRestoredReasons' || k === 'confidence' ? null : 0); } }, k).get, configurable: true, enumerable: true });
  Object.defineProperty(PerformanceNavigationTiming.prototype, 'toJSON', { value: function toJSON() { return PerformanceResourceTiming.prototype.toJSON.call(this); }, writable: true, configurable: true, enumerable: true });
  tag(PerformanceNavigationTiming, 'PerformanceNavigationTiming');
  class PerformanceTimingConfidence { constructor() { ILLEGAL(); } get randomizedTriggerRate() { return 0; } get value() { return 'high'; } toJSON() { return { randomizedTriggerRate: 0, value: 'high' }; } }
  tag(PerformanceTimingConfidence, 'PerformanceTimingConfidence');
  class PerformancePaintTiming extends PerformanceEntry {
    get paintTime() { return this[S].startTime; }
    get presentationTime() { return this[S].startTime, null; }
  }
  Object.defineProperty(PerformancePaintTiming.prototype, 'toJSON', { value: function toJSON() { return PerformanceEntry.prototype.toJSON.call(this); }, writable: true, configurable: true, enumerable: true });
  tag(PerformancePaintTiming, 'PerformancePaintTiming');
  class VisibilityStateEntry extends PerformanceEntry {}
  tag(VisibilityStateEntry, 'VisibilityStateEntry');


  // ------------------------------------------------------------ Event Timing
  // PerformanceEventTiming entries ('event', 'first-input'), performance
  // .eventCounts and performance.interactionCount for trusted input events.
  const EVENT_TYPES = ['auxclick', 'click', 'contextmenu', 'dblclick', 'mousedown', 'mouseenter', 'mouseleave', 'mouseout', 'mouseover', 'mouseup', 'pointerover', 'pointerenter', 'pointerdown', 'pointerup', 'pointercancel', 'pointerout', 'pointerleave', 'gotpointercapture', 'lostpointercapture', 'touchstart', 'touchend', 'touchcancel', 'keydown', 'keypress', 'keyup', 'beforeinput', 'input', 'compositionstart', 'compositionupdate', 'compositionend', 'dragstart', 'dragend', 'dragenter', 'dragleave', 'dragover', 'drop'];
  class PerformanceEventTiming extends PerformanceEntry {
    get processingStart() { return this[S].processingStart; }
    get processingEnd() { return this[S].processingEnd; }
    get cancelable() { return this[S].cancelable; }
    get target() { const t = this[S].target; return t && t.isConnected && t.getRootNode() === g.document ? t : null; }
    get targetSelector() { return this[S].targetSelector || ''; }
    get interactionId() { return this[S].interactionId; }
    toJSON() { return super.toJSON(); }
  }
  tag(PerformanceEventTiming, 'PerformanceEventTiming');
  class EventCounts {
    constructor() { ILLEGAL(); }
    get size() { return this[S].size; }
    entries() { return this[S].entries(); }
    keys() { return this[S].keys(); }
    values() { return this[S].values(); }
    forEach(callback, thisArg = undefined) {
      if (typeof callback !== 'function') throw new TypeError("Failed to execute 'forEach' on 'EventCounts': The callback provided as parameter 1 is not a function.");
      for (const [k, v] of this[S]) callback.call(thisArg, v, k, this);
    }
    get(key) { if (arguments.length < 1) throw new TypeError("Failed to execute 'get' on 'EventCounts': 1 argument required, but only 0 present."); return this[S].get(String(key)); }
    has(key) { if (arguments.length < 1) throw new TypeError("Failed to execute 'has' on 'EventCounts': 1 argument required, but only 0 present."); return this[S].has(String(key)); }
  }
  Object.defineProperty(EventCounts.prototype, Symbol.iterator, { value: EventCounts.prototype.entries, writable: true, configurable: true });
  tag(EventCounts, 'EventCounts');
  const eventCountMap = new Map(EVENT_TYPES.map((t) => [t, 0]));
  const eventCounts = Object.create(EventCounts.prototype);
  hidden(eventCounts, S, eventCountMap);
  const eventBuffer = [];
  let firstInputEntry = null;
  // Resolves the Event Timing entries still waiting for their frame (set by
  // the tracker below); called before the timeline or an observer reads them.
  let settleEvents = () => {};
  let nextInteractionId = 0;
  const round8 = (ms) => Math.round(ms / 8) * 8;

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
      for (const o of observers) if (o[S].types.has('navigation')) { o[S].queue.push(navEntry); if (!o[S].scheduled) { o[S].scheduled = true; setTimeout(() => deliver(o), 0); } }
    }, 0);
  }, { capture: true });
  void mark;
  entries.push(entry(VisibilityStateEntry, { name: 'visible', entryType: 'visibility-state', startTime: 0 }));

  // ---------------------------------------------------------- Performance
  const P = g.Performance;
  // Operations check their receiver and report their IDL length.
  const isPerf = (o) => o !== null && typeof o === 'object' && (o === perf || P.prototype.isPrototypeOf(o));
  const pm = (name, fn, len = fn.length) => {
    const w = { [name]() { if (!isPerf(this)) throw new TypeError(`Failed to execute '${name}' on 'Performance': Illegal invocation`); return fn.apply(this, arguments); } }[name];
    Object.defineProperty(w, 'length', { value: len, configurable: true });
    hidden(P.prototype, name, w);
    Object.defineProperty(P.prototype, name, { enumerable: true });
  };
  const need = (n, got, name, iface = 'Performance') => { if (got < n) throw new TypeError(`Failed to execute '${name}' on '${iface}': ${n} argument${n > 1 ? 's' : ''} required, but only ${got} present.`); };
  const byStart = (list) => list.sort((a, b) => a.startTime - b.startTime);
  const getter = (name, fn) => Object.defineProperty(P.prototype, name, { get: Object.getOwnPropertyDescriptor({ get [name]() { if (!isPerf(this)) throw new TypeError('Illegal invocation'); return fn.call(this); } }, name).get, configurable: true, enumerable: true });
  pm('now', function now() { return nativeNow(); }, 0);
  getter('timeOrigin', () => origin);
  getter('timing', () => timingObj);
  getter('navigation', () => navigationObj);
  Object.defineProperty(P.prototype, 'eventCounts', { get: N.branded(P, function () { return eventCounts; }, 'get', 'eventCounts'), configurable: true, enumerable: true });
  Object.defineProperty(P.prototype, 'interactionCount', { get: N.branded(P, function () { return interactionCount; }, 'get', 'interactionCount'), configurable: true, enumerable: true });
  let interactionCount = 0;
  pm('toJSON', function toJSON() { return { timeOrigin: origin, timing: timingObj.toJSON(), navigation: navigationObj.toJSON(), eventCounts: {} }; }, 0);
  // Resource entries live only in the (bounded) resource timing buffer;
  // `entries` holds the other types.
  const visible = () => entries.concat(resourceBuffer);
  pm('getEntries', function getEntries() { settleEvents(); return byStart(visible()); }, 0);
  pm('getEntriesByType', function getEntriesByType(type) { need(1, arguments.length, 'getEntriesByType'); settleEvents(); type = String(type); if (type === 'largest-contentful-paint' || type === 'element') wantPaintTypes(true); return byStart(type === 'resource' ? resourceBuffer.slice() : entries.filter((e) => e.entryType === type)); }, 1);
  pm('getEntriesByName', function getEntriesByName(name, type) { need(1, arguments.length, 'getEntriesByName'); settleEvents(); name = String(name); return byStart(visible().filter((e) => e.name === name && (type === undefined || e.entryType === String(type)))); }, 1);
  const isWindow = !!g.document;
  pm('mark', function mark(name, options) {
    need(1, arguments.length, 'mark');
    name = String(name);
    if (isWindow && TIMING_FIELDS.includes(name)) throw domError(`Failed to execute 'mark' on 'Performance': '${name}' is part of the PerformanceTiming interface, and cannot be used as a mark name.`, 'SyntaxError');
    const e = createMark(PerformanceMark.prototype, name, options, "Failed to execute 'mark' on 'Performance'");
    record(e);
    return e;
  }, 1);
  // Entry timestamp for a mark name (or a PerformanceTiming attribute in
  // a window); `what` names the argument for messages.
  const relTiming = (s) => {
    const hasT = (k) => (navTimes[k] ? navTimes[k] : 0);
    switch (s) {
      case 'navigationStart': case 'fetchStart': case 'domainLookupStart': case 'domainLookupEnd': case 'connectStart': case 'connectEnd': case 'requestStart': case 'responseStart': case 'responseEnd': case 'domLoading': return 0;
      case 'domInteractive': return hasT('interactive');
      case 'domContentLoadedEventStart': return hasT('dclStart');
      case 'domContentLoadedEventEnd': return hasT('dclEnd');
      case 'domComplete': return hasT('complete');
      case 'loadEventStart': return hasT('loadStart');
      case 'loadEventEnd': return hasT('loadEnd');
      default: return NaN;
    }
  };
  const markTime = (v) => {
    if (typeof v === 'number') { if (v < 0) throw new TypeError("Failed to execute 'measure' on 'Performance': The timestamp provided cannot be negative."); return v; }
    const s = String(v);
    if (isWindow && TIMING_FIELDS.includes(s)) {
      const t = relTiming(s);
      if (!t && s !== 'navigationStart' && !['fetchStart', 'domainLookupStart', 'domainLookupEnd', 'connectStart', 'connectEnd', 'requestStart', 'responseStart', 'responseEnd', 'domLoading'].includes(s)) throw domError(`Failed to execute 'measure' on 'Performance': '${s}' is empty: either the event hasn't happened yet, or it would provide cross-origin timing information.`, 'InvalidAccessError');
      return t;
    }
    for (let i = entries.length - 1; i >= 0; i--) if (entries[i].entryType === 'mark' && entries[i].name === s) return entries[i].startTime;
    throw domError(`Failed to execute 'measure' on 'Performance': The mark '${s}' does not exist.`, 'SyntaxError');
  };
  pm('measure', function measure(name, startOrOptions, endMark) {
    need(1, arguments.length, 'measure');
    name = String(name);
    let start, end, detail = null;
    const isDict = startOrOptions === null || startOrOptions === undefined || (typeof startOrOptions === 'object') || typeof startOrOptions === 'function';
    const o = isDict ? (startOrOptions === null ? {} : startOrOptions) : null;
    const bad = (m) => new TypeError(`Failed to execute 'measure' on 'Performance': ${m}`);
    if (o && (o.start !== undefined || o.end !== undefined || o.duration !== undefined || o.detail !== undefined)) {
      if (endMark !== undefined) throw bad("If a non-empty PerformanceMeasureOptions object was passed, |end_mark| must not be passed.");
      if (o.start !== undefined && o.end !== undefined && o.duration !== undefined) throw bad("If a non-empty PerformanceMeasureOptions object was passed, it must not have all of its 'start', 'duration', and 'end' properties defined");
      if (o.start === undefined && o.end === undefined && o.duration !== undefined) throw bad("If a non-empty PerformanceMeasureOptions object was passed, it must have at least one of its 'start' or 'end' properties defined");
      const dur = o.duration !== undefined ? +o.duration : undefined;
      if (dur !== undefined && !Number.isFinite(dur)) throw bad('The provided double value is non-finite.');
      if (o.start !== undefined) start = markTime(o.start);
      if (o.end !== undefined) end = markTime(o.end);
      if (dur !== undefined) { if (start !== undefined) end = start + dur; else start = end - dur; }
      if (o.detail !== undefined) detail = g.structuredClone(o.detail);
    } else {
      if (o === null) start = markTime(startOrOptions);
      if (endMark !== undefined) end = markTime(endMark);
    }
    if (start === undefined) start = 0;
    if (end === undefined) end = nativeNow();
    const e = entry(PerformanceMeasure, { name, entryType: 'measure', startTime: start, duration: end - start, detail });
    record(e);
    return e;
  }, 1);
  const clear = (type) => function (name) { if (name !== undefined) name = String(name); for (let i = entries.length - 1; i >= 0; i--) if (entries[i].entryType === type && (name === undefined || entries[i].name === name)) entries.splice(i, 1); };
  pm('clearMarks', clear('mark'), 0);
  pm('clearMeasures', clear('measure'), 0);
  let resourceBuffer = [];
  let noteDropped = () => {};
  let bufferSize = 250;
  pm('clearResourceTimings', function clearResourceTimings() { resourceBuffer = []; if (rtImpl) rtImpl.wake(); }, 0);
  pm('setResourceTimingBufferSize', function setResourceTimingBufferSize(n) { need(1, arguments.length, 'setResourceTimingBufferSize'); bufferSize = n >>> 0; if (rtImpl) rtImpl.wake(); }, 1);
  pm('measureUserAgentSpecificMemory', function () { return Promise.resolve({ bytes: 0, breakdown: [] }); }, 0);
  N.installHandlers(P.prototype, ['resourcetimingbufferfull']);
  // Resource Timing entries are built by a lazy module (resource_timing.js)
  // the first time a fetch()/XHR finishes or the engine reports
  // subresources; `rtOn` turns false while nobody could see new entries.
  let rtImpl = null, rtOn = true;
  const rt = () => rtImpl || (rtImpl = loadResourceTiming());
  function loadResourceTiming() {
    const exports = Object.create(null);
    N.lazyInitializer('resourcetiming')({
      g, N, S, perf, nativeNow, entry, PerformanceResourceTiming, parseServerTiming, observers, deliver, setTimeout,
      dropped: (n) => noteDropped('resource', n), buffer: () => resourceBuffer, size: () => bufferSize, setOn: (v) => { rtOn = v; },
    }, exports);
    return exports;
  }
  if (N.setResourceTimingHook && g.document) N.setResourceTimingHook((list) => rt().records(list));
  const nativeFetch = g.fetch;
  // Workers have no document: their URLs resolve against their location.
  const baseURL = () => (g.document ? g.document.baseURI : String(g.location && g.location.href));
  const timed = (send) => function fetch(input, init) {
    const start = nativeNow();
    let url;
    try { url = new URL(input instanceof g.Request ? input.url : String(input), baseURL()).href; } catch (e) { url = String(input); }
    const p = send.call(this, input, init);
    p.then((r) => { if (rtOn) rt().fetched(url, start, r); }, () => { if (rtOn) rt().fetched(url, start, null); });
    return p;
  };
  hidden(g, 'fetch', timed(nativeFetch));
  // (What a FontFace asks for, under a directive of its own.)
  hidden(N, 'fetchFont', timed(N.fetchFont));
  if (g.XMLHttpRequest) {
    const nativeOpen = g.XMLHttpRequest.prototype.open, nativeSend = g.XMLHttpRequest.prototype.send;
    hidden(g.XMLHttpRequest.prototype, 'open', function open(method, url) { hidden(this, S, { url: (() => { try { return new URL(url, baseURL()).href; } catch (e) { return String(url); } })() }); return nativeOpen.apply(this, arguments); });
    hidden(g.XMLHttpRequest.prototype, 'send', function send() { const st = this[S]; if (st) { const start = nativeNow(); this.addEventListener('loadend', () => { if (rtOn) rt().xhrDone(st.url, start, this); }, { once: true }); } return nativeSend.apply(this, arguments); });
  }

  // ------------------------------------------------- PerformanceObserver
  const SUPPORTED = Object.freeze(g.document ? ['event', 'first-input', 'mark', 'measure', 'navigation', 'resource', 'paint', 'visibility-state'] : ['mark', 'measure', 'navigation', 'resource', 'paint', 'visibility-state']);
  const isEntryList = (o) => o !== null && typeof o === 'object' && Array.isArray(o[S]) && PerformanceObserverEntryList.prototype.isPrototypeOf(o);
  class PerformanceObserverEntryList {
    constructor() { ILLEGAL(); }
    getEntries() { if (!isEntryList(this)) throw new TypeError("Failed to execute 'getEntries' on 'PerformanceObserverEntryList': Illegal invocation"); return byStart(this[S].slice()); }
    getEntriesByType(t) { if (!isEntryList(this)) throw new TypeError("Failed to execute 'getEntriesByType' on 'PerformanceObserverEntryList': Illegal invocation"); need(1, arguments.length, 'getEntriesByType', 'PerformanceObserverEntryList'); t = String(t); return byStart(this[S].filter((e) => e.entryType === t)); }
    getEntriesByName(n, t) { if (!isEntryList(this)) throw new TypeError("Failed to execute 'getEntriesByName' on 'PerformanceObserverEntryList': Illegal invocation"); need(1, arguments.length, 'getEntriesByName', 'PerformanceObserverEntryList'); n = String(n); return byStart(this[S].filter((e) => e.name === n && (t === undefined || e.entryType === String(t)))); }
  }
  Object.defineProperty(PerformanceObserverEntryList.prototype.getEntriesByName, 'length', { value: 1 });
  tag(PerformanceObserverEntryList, 'PerformanceObserverEntryList');
  // Entries dropped from a full buffer, by type.
  let SORTED = null;
  const SUPPORTED_EXTRA = [];
  // Starts the LCP / Element Timing tracker (assigned by the tracker below).
  // The tracker stays off until something can observe those entry types.
  let wantPaintTypes = (sync) => {};
  const allSupported = () => (SUPPORTED_EXTRA.length ? SUPPORTED.concat(SUPPORTED_EXTRA) : SUPPORTED);
  const dropCounts = { resource: 0 };
  const longTasks = [];
  const elementEntries = [];
  const sideBuffers = { longtask: longTasks, element: elementEntries };
  const droppedSum = (types) => { let n = 0; for (const t of types) n += dropCounts[t] || 0; return n; };
  noteDropped = (type, n) => {
    dropCounts[type] = (dropCounts[type] || 0) + n;
    for (const o of observers) if (o[S].dropped !== null && o[S].types.has(type)) o[S].dropped += n;
  };
  const isObserver = (o) => o !== null && typeof o === 'object' && PerformanceObserver.prototype.isPrototypeOf(o) && !!o[S];
  const observerIllegal = (name) => new TypeError(`Failed to execute '${name}' on 'PerformanceObserver': Illegal invocation`);
  class PerformanceObserver {
    constructor(callback) {
      if (typeof callback !== 'function') throw new TypeError("Failed to construct 'PerformanceObserver': The callback provided as parameter 1 is not a function.");
      hidden(this, S, { callback, types: new Set(), queue: [], scheduled: false, mode: null, dropped: null, threshold: 104 });
    }
    static get supportedEntryTypes() { return SORTED || (SORTED = Object.freeze([...allSupported()].sort())); }
    observe(options = undefined) {
      if (!isObserver(this)) throw observerIllegal('observe');
      const ctx = "Failed to execute 'observe' on 'PerformanceObserver'";
      options = dict(options, ctx);
      let types;
      if (options.entryTypes !== undefined) {
        const et = options.entryTypes;
        if (et === null || typeof et !== 'object' || typeof et[Symbol.iterator] !== 'function') throw new TypeError(`${ctx}: Failed to read the 'entryTypes' property from 'PerformanceObserverInit': The provided value cannot be converted to a sequence.`);
        types = Array.from(et, String);
      }
      const hasType = options.type !== undefined;
      if (!types && !hasType) throw new TypeError(`${ctx}: An observe() call must include either entryTypes or type arguments.`);
      if (types && hasType) throw new TypeError(`${ctx}: An observe() call must not include both entryTypes and type arguments.`);
      const st = this[S];
      if (types) {
        if (st.mode === 'single') throw domError(`${ctx}: This PerformanceObserver has performed observe({type:...}), therefore it cannot perform observe({entryTypes:...})`, 'InvalidModificationError');
        const supported = types.filter((t) => allSupported().includes(t));
        if (!supported.length) return;
        st.mode = 'multiple';
        st.types = new Set(supported);
        if (st.types.has('largest-contentful-paint') || st.types.has('element')) wantPaintTypes(false);
        st.threshold = 104;
      } else {
        if (st.mode === 'multiple') throw domError(`${ctx}: This PerformanceObserver has performed observe({entryTypes:...}), therefore it cannot perform observe({type:...})`, 'InvalidModificationError');
        const type = String(options.type);
        if (!allSupported().includes(type)) return;
        st.mode = 'single';
        st.types.add(type);
        if (type === 'largest-contentful-paint' || type === 'element') wantPaintTypes(!!options.buffered);
        if (options.durationThreshold !== undefined) {
          const d = Number(options.durationThreshold);
          if (d !== d) throw new TypeError(`${ctx}: Failed to read the 'durationThreshold' property from 'PerformanceObserverInit': The provided double value is non-finite.`);
          st.threshold = Math.max(16, Math.min(d, 1e15));
        }
        if (options.buffered) {
          if (type === 'event' || type === 'first-input') settleEvents();
          const buffered = type === 'resource' ? resourceBuffer.slice() : type === 'event' ? eventBuffer.filter((e) => e.duration >= st.threshold) : sideBuffers[type] ? sideBuffers[type].slice() : entries.filter((e) => e.entryType === type);
          if (buffered.length) { st.queue.push(...buffered); if (!st.scheduled) { st.scheduled = true; setTimeout(() => deliver(this), 0); } }
        }
      }
      if (st.types.has('event') || st.types.has('first-input')) settleEvents();
      st.dropped = droppedSum(st.types);
      observers.add(this);
      if (rtImpl && st.types.has('resource')) rtImpl.wake();
    }
    disconnect() { if (!isObserver(this)) throw observerIllegal('disconnect'); observers.delete(this); const st = this[S]; st.queue = []; st.types = new Set(); st.mode = null; st.dropped = null; }
    takeRecords() { if (!isObserver(this)) throw observerIllegal('takeRecords'); const q = this[S].queue; this[S].queue = []; return q; }
  }
  tag(PerformanceObserver, 'PerformanceObserver');


  // Event Timing tracker: window listeners on the timed event types. A
  // trusted event's timing entry is finished on the next frame (or a short
  // timeout without frames); pointerdown entries wait for the matching
  // pointerup or pointercancel, which decides their interactionId.
  if (g.document) {
    const pending = [];          // entries awaiting a frame
    const downs = new Map();     // pointerId -> pointerdown state
    const keyIds = new Map();    // key code -> interactionId
    let lastKeyId = 0, lastPointerId = 0, flushScheduled = false, firstTaken = false;
    const finalize = (st) => {
      st.entry[S].processingEnd = Math.max(nativeNow(), st.entry[S].processingStart);
    };
    const wantsEvents = () => { for (const o of observers) if (o[S].types.has('event') || o[S].types.has('first-input')) return true; return false; };
    const emit = (st) => {
      const e = st.entry;
      const d = e[S];
      d.duration = Math.max(0, round8(st.end - d.startTime));
      // 'event' entries are buffered (at most 150, default threshold) and
      // offered to observers whose durationThreshold they meet.
      if (d.duration >= 104) { if (eventBuffer.length >= 150) eventBuffer.shift(); eventBuffer.push(e); }
      for (const o of observers) {
        if (!o[S].types.has('event') || d.duration < o[S].threshold) continue;
        o[S].queue.push(e);
        if (!o[S].scheduled) { o[S].scheduled = true; setTimeout(() => deliver(o), 0); }
      }
      if (st.first && !firstInputEntry) {
        const f = entry(PerformanceEventTiming, { name: d.name, entryType: 'first-input', startTime: d.startTime, duration: d.duration, processingStart: d.processingStart, processingEnd: d.processingEnd, cancelable: d.cancelable, target: d.target, interactionId: d.interactionId });
        firstInputEntry = f;
        record(f);
      }
    };
    const flush = () => {
      flushScheduled = false;
      const end = nativeNow();
      const keep = [];
      for (const st of pending) {
        if (st.end === undefined) st.end = end;
        if (st.waiting) keep.push(st); else emit(st);
      }
      pending.length = 0;
      pending.push(...keep);
      if (keep.length) schedule();
    };
    // Without an observer nothing is scheduled: the entries wait in `pending`
    // and are settled when the timeline, an observer or the buffer is read.
    const settle = () => {
      if (!pending.length) return;
      const now = nativeNow();
      const keep = [];
      for (const st of pending) {
        const d = st.entry[S];
        if (!d.processingEnd) d.processingEnd = d.processingStart;
        if (st.waiting && now - d.startTime > 3000) { downs.forEach((v, k) => { if (v === st) downs.delete(k); }); st.entry[S].interactionId = 0; st.waiting = false; if (st.first) { st.first = false; firstTaken = false; } }
        if (st.end === undefined) st.end = d.processingEnd;
        if (st.waiting) keep.push(st); else emit(st);
      }
      pending.length = 0;
      pending.push(...keep);
    };
    settleEvents = settle;
    const schedule = () => {
      if (flushScheduled || !wantsEvents()) return;
      flushScheduled = true;
      let done = false;
      const run = () => { if (!done) { done = true; flush(); } };
      requestAnimationFrame(run);
      setTimeout(run, 250);
    };
    const resolvePointer = (pst, id) => {
      pst.entry[S].interactionId = id;
      pst.waiting = false;
      if (pst.first && id === 0) { pst.first = false; firstTaken = false; }
      schedule();
    };
    // A selector path to an element: "BODY > DIV:nth-child(2)", or "TAG#id".
    const selectorOf = (el) => {
      if (!el || el.nodeType !== 1 || !el.isConnected || el.getRootNode() !== g.document) return '';
      const parts = [];
      for (let n = el; n && n.nodeType === 1; n = n.parentElement) {
        const tag = n.localName.toUpperCase();
        if (n.id) { parts.unshift(tag + '#' + g.CSS.escape(n.id)); break; }
        if (n === g.document.documentElement) { parts.unshift(tag); break; }
        const idx = Array.prototype.indexOf.call(n.parentElement ? n.parentElement.children : [n], n) + 1;
        parts.unshift(tag + ':nth-child(' + idx + ')');
        if (tag === 'BODY') break;
      }
      return parts.join(' > ');
    };
    const timeStampOf = (e) => (typeof e.timeStamp === 'number' ? e.timeStamp : nativeNow());
    const onEvent = (e) => {
      if (!e.isTrusted) return;
      const type = e.type;
      eventCountMap.set(type, (eventCountMap.get(type) || 0) + 1);
      const path = e.composedPath();
      const target = path.length && path[0] && path[0].nodeType === 1 ? path[0] : e.target;
      const start = Math.min(timeStampOf(e), nativeNow());
      const d0 = { name: type, entryType: 'event', startTime: start, processingStart: nativeNow(), processingEnd: 0, cancelable: e.cancelable, target, targetSelector: selectorOf(target), interactionId: 0 };
      const ent = entry(PerformanceEventTiming, d0);
      const d = ent[S];
      const st = { entry: ent, end: undefined, waiting: false, first: false };
      // interaction ids
      switch (type) {
        case 'keydown': {
          if (e.isComposing || e.keyCode === 229) break;
          if (!e.repeat || !keyIds.has(e.code)) { keyIds.set(e.code, ++nextInteractionId); interactionCount++; }
          lastKeyId = keyIds.get(e.code);
          d.interactionId = lastKeyId;
          break;
        }
        case 'keypress': d.interactionId = lastKeyId; break;
        case 'keyup': { d.interactionId = keyIds.get(e.code) || 0; keyIds.delete(e.code); break; }
        case 'pointerdown': {
          const prev = downs.get(e.pointerId);
          if (prev) resolvePointer(prev, 0);
          st.waiting = true;
          downs.set(e.pointerId, st);
          // A pointerdown never followed by pointerup/pointercancel is released.
          if (wantsEvents()) setTimeout(() => { if (downs.get(e.pointerId) === st) { downs.delete(e.pointerId); resolvePointer(st, 0); } }, 3000);
          break;
        }
        case 'pointerup': {
          const dn = downs.get(e.pointerId);
          downs.delete(e.pointerId);
          if (dn) { const id = ++nextInteractionId; interactionCount++; lastPointerId = id; d.interactionId = id; resolvePointer(dn, id); }
          else lastPointerId = 0;
          break;
        }
        case 'pointercancel': { const dn = downs.get(e.pointerId); downs.delete(e.pointerId); if (dn) { resolvePointer(dn, 0); } lastPointerId = 0; break; }
        case 'click': case 'auxclick': case 'contextmenu': d.interactionId = lastPointerId; break;
        default: break;
      }
      // first-input candidates
      if (!firstTaken && !firstInputEntry && (type === 'keydown' || type === 'pointerdown' || type === 'mousedown' || type === 'click')) { st.first = true; firstTaken = true; }
      pending.push(st);
      // processingEnd: after the last listener (bubble-phase listener on
      // window), or the next task if propagation is stopped.
      const stopFinalize = () => { if (!d.processingEnd) finalize(st); };
      st.finish = stopFinalize;
      endHandlers.set(e, st);
      if (wantsEvents()) {
        setTimeout(() => { endHandlers.delete(e); stopFinalize(); }, 0);
        schedule();
      } else if (pending.length > 64) settle();
    };
    const endHandlers = new WeakMap();
    const onEventEnd = (e) => { const st = endHandlers.get(e); if (st) { endHandlers.delete(e); st.finish(); } };
    for (const t of EVENT_TYPES) {
      if (t.startsWith('touch')) continue;
      g.addEventListener(t, onEvent, { capture: true, passive: true });
      g.addEventListener(t, onEventEnd, { capture: false, passive: true });
    }
  }

  // ------------------------------------------------ Paint, LCP and Element Timing
  // first-paint / first-contentful-paint: the document first has visible,
  // in-bounds content. Whitespace, gradients, broken images, invisible or
  // transparent boxes and content outside the document do not count.
  // ------------------------------------------------- Largest Contentful Paint
  // Candidates are images (and elements with a url() background) that
  // finished loading and text blocks that are visible inside the viewport.
  // A new entry is queued whenever a candidate larger than the current one
  // is first seen; observation ends at the first user input or once the
  // page has been loaded for a while.
  class LargestContentfulPaint extends PerformanceEntry {
    get paintTime() { return this[S].startTime; }
    get presentationTime() { return this[S].startTime, null; }
    get renderTime() { return this[S].renderTime; }
    get loadTime() { return this[S].loadTime; }
    get size() { return this[S].size; }
    get id() { return this[S].id; }
    get url() { return this[S].url; }
    get element() { const el = this[S].element; return el && el.isConnected ? el : null; }
  }
  Object.defineProperty(LargestContentfulPaint.prototype, 'toJSON', { value: function toJSON() { return PerformanceEntry.prototype.toJSON.call(this); }, writable: true, configurable: true, enumerable: true });
  tag(LargestContentfulPaint, 'LargestContentfulPaint');
  define('LargestContentfulPaint', LargestContentfulPaint);
  SUPPORTED_EXTRA.push('largest-contentful-paint');
  // ----------------------------------------------------------- Element Timing
  // Images and text blocks carrying an `elementtiming` attribute get one
  // 'element' entry when first rendered (again when an image's source
  // changes).
  class PerformanceElementTiming extends PerformanceEntry {
    get paintTime() { return this[S].renderTime; }
    get presentationTime() { return this[S].startTime, null; }
    get renderTime() { return this[S].renderTime; }
    get loadTime() { return this[S].loadTime; }
    get intersectionRect() { return this[S].intersectionRect; }
    get identifier() { return this[S].identifier; }
    get naturalWidth() { return this[S].naturalWidth; }
    get naturalHeight() { return this[S].naturalHeight; }
    get id() { return this[S].id; }
    get url() { return this[S].url; }
    get element() { const el = this[S].element; return el && el.isConnected ? el : null; }
  }
  Object.defineProperty(PerformanceElementTiming.prototype, 'toJSON', { value: function toJSON() { return PerformanceEntry.prototype.toJSON.call(this); }, writable: true, configurable: true, enumerable: true });
  tag(PerformanceElementTiming, 'PerformanceElementTiming');
  if (g.document && g.getComputedStyle && g.Element) {
    define('PerformanceElementTiming', PerformanceElementTiming);
    SUPPORTED_EXTRA.push('element');
    // Element.elementTiming reflects the elementtiming attribute.
    Object.defineProperty(g.Element.prototype, 'elementTiming', {
      get: Object.getOwnPropertyDescriptor({ get elementTiming() { return this.getAttribute('elementtiming') || ''; } }, 'elementTiming').get,
      set: Object.getOwnPropertyDescriptor({ set elementTiming(v) { this.setAttribute('elementtiming', v); } }, 'elementTiming').set,
      configurable: true, enumerable: true,
    });
  }

  // Paint tracking is incremental: a MutationObserver (plus load events of
  // images) queues the elements that were added or changed, and each pass
  // examines a bounded number of them, so the cost follows the changes and
  // not the size of the page. The tracker ends 30 s after load (FCP stops
  // when it fires, LCP at the first input or 10 s after load) and when the
  // page is hidden for good (pagehide).
  let frameTime = 0;
  if (g.document && g.getComputedStyle) {
    const SKIP = /^(script|style|noscript|template|head|title|meta|link|base|datalist|option)$/;
    const TAGGED = /^(img|video|canvas|svg|input|textarea)$/;
    const PASS_ELEMENTS = 1000, PASS_MS = 8;
    const queue = [], queued = new Set();
    let scheduled = false, lastRun = 0, stopAt = 0, mo = null, started = false, finished = false, lcpWanted = false, canRestart = false, inputSeen = false;
    let fpDone = false, fcpDone = false, lcpEnded = false, best = 0, loadRescan = true;
    const waiting = new WeakSet();
    const lcpSeen = new WeakMap(), loadSeen = new WeakMap(), etReported = new WeakMap();
    const tc = (cs) => /^(transparent|rgba\([^)]*,\s*0\))$/.test(cs.color);
    const hasUrl = (v) => !!v && v !== 'none' && /url\(/.test(v);
    const urlOf = (v) => { const m = /url\(\s*(?:"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)'|([^)]*))\s*\)/.exec(v); return m ? (m[1] ?? m[2] ?? m[3]) : ''; };
    const push = (el) => { if (el.nodeType === 1 && !queued.has(el) && queue.length < 20000) { queued.add(el); queue.push(el); } };
    const addTree = (n, cap = 1000) => {
      if (n.nodeType !== 1) { if (n.parentElement) push(n.parentElement); return; }
      push(n);
      // Document order, without building the list of every descendant.
      let c = 0, d = n.firstElementChild;
      while (d && c < cap) {
        push(d); c++;
        if (d.firstElementChild) d = d.firstElementChild;
        else { while (d && d !== n && !d.nextElementSibling) d = d.parentElement; d = d && d !== n ? d.nextElementSibling : null; }
      }
    };
    const stop = (restartable) => { finished = true; canRestart = restartable === true; started = false; queue.length = 0; queued.clear(); if (mo) { mo.disconnect(); mo = null; } };
    const emitPaint = (name) => record(entry(PerformancePaintTiming, { name, entryType: 'paint', startTime: frameTime }));
    const run = () => {
      scheduled = false;
      if (finished) return;
      const now = lastRun = frameTime = nativeNow();
      if (document.readyState === 'complete' && !stopAt) { stopAt = now + 30000; if (loadRescan) { loadRescan = false; if (document.body) addTree(document.body, 600); } }
      if (stopAt && now > stopAt) { stop(false); return; }
      lcpEnded = inputSeen || !lcpWanted || !!(stopAt && now > stopAt - 20000);
      if (document.hidden) { return; }
      const root = document.documentElement, body = document.body;
      if (!root || !body) return;
      const vw = g.innerWidth || root.clientWidth, vh = g.innerHeight || root.clientHeight;
      const sx = g.scrollX || 0, sy = g.scrollY || 0;
      const dw = Math.max(root.scrollWidth, vw), dh = Math.max(root.scrollHeight, vh);
      const chain = new Map();
      const shown = (el) => {
        if (!el || el === root) return true;
        let v = chain.get(el);
        if (v !== undefined) return v;
        const cs = g.getComputedStyle(el);
        v = cs.display !== 'none' && cs.visibility !== 'hidden' && cs.visibility !== 'collapse' && !(parseFloat(cs.opacity) <= 0) && shown(el.parentElement);
        chain.set(el, v);
        return v;
      };
      const inDoc = (r) => r.width > 0 && r.height > 0 && r.right + sx > 0 && r.bottom + sy > 0 && r.left + sx < dw && r.top + sy < dh;
      const clip = (r) => { const w = Math.min(r.right, vw) - Math.max(r.left, 0), h = Math.min(r.bottom, vh) - Math.max(r.top, 0); return w > 0 && h > 0 ? w * h : 0; };
      const rectOf = (el) => (el === root || el === body ? { left: 0, top: 0, right: dw, bottom: dh, width: dw, height: dh } : el.getBoundingClientRect());
      let cand = null, fp = false, fcp = false, examined = 0, below = 0;
      for (let i = 0; i < queue.length && examined < PASS_ELEMENTS; i++, examined++) {
        if ((examined & 15) === 15 && nativeNow() - now > PASS_MS) break;
        const el = queue[i];
        queued.delete(el);
        queue[i] = null;
        if (!el.isConnected) continue;
        const et = lcpWanted && el.hasAttribute('elementtiming');
        const needFcp = !fcpDone && !fcp, needLcp = !lcpEnded;
        if (!needFcp && !needLcp && !et) continue;
        const tn = el.localName;
        if (SKIP.test(tn)) continue;
        // After the first contentful paint only LCP candidates matter, and one
        // can be no bigger than its visible box: skip what cannot beat the best.
        // Below the fold the rest of the queue is dropped after a run of such
        // elements (the tracker ignores content that is never scrolled to).
        if (!needFcp && !et && el !== root && el !== body) {
          const r0 = el.getBoundingClientRect(), a0 = clip(r0);
          if (a0 === 0) {
            if (r0.top >= vh && ++below >= 32) { for (let j = i + 1; j < queue.length; j++) { const q = queue[j]; if (q) { queued.delete(q); queue[j] = null; } } break; }
            if (r0.top < vh) below = 0;
            continue;
          }
          below = 0;
          if (a0 <= best) continue;
        }
        let hasText = false;
        for (let n = el.firstChild; n; n = n.nextSibling) if (n.nodeType === 3 && /\S/.test(n.data.replace(/\u00a0/g, 'x'))) { hasText = true; break; }
        const styled = el === root || el === body || el.hasAttribute('class') || el.hasAttribute('style');
        if (!(hasText || TAGGED.test(tn) || styled || et)) continue;
        if (!shown(el)) continue;
        const cs = g.getComputedStyle(el);
        const bgUrl = (styled || et) && hasUrl(cs.backgroundImage) ? urlOf(cs.backgroundImage) : null;
        const loaded = document.readyState === 'complete';
        let imgOk = false;
        if (tn === 'img') { imgOk = el.complete && el.naturalWidth > 0; if (!el.complete && !waiting.has(el)) { waiting.add(el); el.addEventListener('load', () => { push(el); schedule(); }, { once: true }); } }
        // A stylesheet can replace an image even if the element has no
        // src, style or class. Its naturalWidth then stays zero.
        const replacement = loaded && tn === 'img' && hasUrl(cs.content);
        const contentfulBox = imgOk || replacement || (tn === 'canvas' && el.width > 0 && el.height > 0) || (tn === 'video' && (!!el.poster || el.readyState >= 2))
          || (tn === 'svg' && !!el.querySelector('path,rect,circle,ellipse,line,polyline,polygon,text,image,use,foreignObject'))
          || ((tn === 'input' || tn === 'textarea') && /^(text|search|tel|url|email|password|number|)$/.test(el.type || '') && String(el.value || '').trim() !== '')
          || (loaded && styled && (hasUrl(cs.content) || bgUrl !== null || hasUrl(cs.borderImageSource) || hasUrl(cs.maskImage || cs.webkitMaskImage || '')));
        const r = rectOf(el);
        let textBox = null;
        if (hasText && !tc(cs)) {
          for (let n = el.firstChild; n; n = n.nextSibling) {
            if (n.nodeType !== 3 || !/\S/.test(n.data.replace(/\u00a0/g, 'x'))) continue;
            const range = document.createRange();
            range.selectNodeContents(n);
            const tr = range.getBoundingClientRect();
            if (tr.width <= 0 || tr.height <= 0) continue;
            textBox = textBox ? { left: Math.min(textBox.left, tr.left), top: Math.min(textBox.top, tr.top), right: Math.max(textBox.right, tr.right), bottom: Math.max(textBox.bottom, tr.bottom) } : { left: tr.left, top: tr.top, right: tr.right, bottom: tr.bottom };
          }
          if (textBox) { textBox.width = textBox.right - textBox.left; textBox.height = textBox.bottom - textBox.top; }
        }
        if (needFcp) {
          if ((contentfulBox && inDoc(r)) || (textBox && inDoc(textBox))) fcp = true;
          const bg = cs.backgroundColor;
          if (bg && bg !== 'transparent' && !/^rgba\([^)]*,\s*0\)$/.test(bg) && inDoc(r)) fp = true;
        }
        if (needLcp) {
          const consider = (size, url, loadTime, key) => {
            size = Math.floor(size);
            if (size > 0 && lcpSeen.get(el) !== key && (!cand || size > cand.size)) cand = { el, size, url, loadTime, key };
          };
          if (imgOk) {
            const src = el.currentSrc || el.src;
            let rec = loadSeen.get(el); if (!rec || rec.src !== src) { rec = { src, t: frameTime }; loadSeen.set(el, rec); }
            const vis = clip(r), nat = el.naturalWidth * el.naturalHeight, disp = r.width * r.height;
            if (vis < vw * vh) consider(disp > 0 ? vis * Math.min(1, nat / disp) : 0, src, rec.t, src);
          } else if (tn === 'video' && el.poster) consider(clip(r), el.poster, frameTime, el.poster);
          else if (bgUrl !== null && loaded && clip(r) < vw * vh) {
            let rec = loadSeen.get(el); if (!rec || rec.src !== bgUrl) { rec = { src: bgUrl, t: frameTime }; loadSeen.set(el, rec); }
            consider(clip(r), bgUrl, rec.t, bgUrl);
          }
          if (textBox) consider(clip(textBox), '', 0, 'text');
        }
        if (et) {
          let kind = '', key = '', url = '', nw = 0, nh = 0;
          if (tn === 'img') { if (imgOk) { url = el.currentSrc || el.src; nw = el.naturalWidth; nh = el.naturalHeight; kind = 'image-paint'; key = 'img:' + url; } }
          else if (hasText) { kind = 'text-paint'; key = 'text'; }
          const w = Math.min(r.right, vw) - Math.max(r.left, 0), h = Math.min(r.bottom, vh) - Math.max(r.top, 0);
          if (kind && w > 0 && h > 0 && etReported.get(el) !== key) {
            etReported.set(el, key);
            const rect = new g.DOMRectReadOnly(Math.max(r.left, 0), Math.max(r.top, 0), w, h);
            const ee = entry(PerformanceElementTiming, { name: kind, entryType: 'element', startTime: frameTime, renderTime: frameTime, loadTime: kind === 'text-paint' ? 0 : frameTime, intersectionRect: rect, identifier: el.getAttribute('elementtiming'), naturalWidth: nw, naturalHeight: nh, id: el.id, element: el, url });
            if (elementEntries.length >= 150) elementEntries.shift();
            elementEntries.push(ee);
            for (const o of observers) if (o[S].types.has('element')) { o[S].queue.push(ee); if (!o[S].scheduled) { o[S].scheduled = true; setTimeout(() => deliver(o), 0); } }
          }
        }
      }
      // Drop the examined prefix.
      let k = 0; while (k < queue.length && queue[k] === null) k++;
      if (k) queue.splice(0, k);
      if (!fpDone && (fp || fcp)) { fpDone = true; emitPaint('first-paint'); }
      if (!fcpDone && fcp) { fcpDone = true; emitPaint('first-contentful-paint'); }
      if (cand) {
        lcpSeen.set(cand.el, cand.key);
        if (cand.size > best) {
          best = cand.size;
          record(entry(LargestContentfulPaint, { name: '', entryType: 'largest-contentful-paint', startTime: frameTime, renderTime: frameTime, loadTime: cand.loadTime, size: cand.size, url: cand.url, element: cand.el, id: cand.el.id }));
        }
      }
      // Nothing observes LCP or element entries: the tracker ends with the
      // first contentful paint, and wakes again if one is asked for later.
      if (fcpDone && !lcpWanted) { stop(true); return; }
      if (queue.length) schedule();
    };
    const schedule = () => {
      if (scheduled || finished) return;
      scheduled = true;
      setTimeout(run, nativeNow() - lastRun < 100 && lastRun > 1000 ? 100 : 16);
    };
    const start = () => {
      if (started || finished) return;
      started = true;
      if (document.documentElement) addTree(document.documentElement, 600);
      if (g.MutationObserver) {
        mo = new g.MutationObserver((records) => {
          const walked = new Set();
          for (const m of records) {
            // (Nodes already gone again are not painted; back in the page they
            // come with a record of their own.)
            if (m.type === 'childList') { for (const n of m.addedNodes) if (n.isConnected) addTree(n); }
            else if (m.type === 'attributes') { if (!walked.has(m.target)) { walked.add(m.target); if (m.target.isConnected) addTree(m.target, 500); } }
            else if (m.target.parentElement) push(m.target.parentElement);
          }
          schedule();
        });
        mo.observe(document, { childList: true, attributes: true, characterData: true, subtree: true });
        N.observePresent(mo);
      }
      schedule();
    };
    // A page that declares elementtiming attributes can be observed later.
    const probe = () => { if (!lcpWanted && document.querySelector('[elementtiming]')) wantPaintTypes(false); };
    document.addEventListener('DOMContentLoaded', () => { probe(); start(); schedule(); }, { capture: true });
    g.addEventListener('load', () => { probe(); start(); schedule(); }, { capture: true });
    g.addEventListener('pagehide', () => stop(false), { capture: true });
    // Called when LCP or element entries are observed or read. A late call
    // restarts a tracker that ended with the first contentful paint, and with
    // `sync` runs one bounded catch-up pass so buffered entries exist at once.
    wantPaintTypes = (sync) => {
      if (!lcpWanted) {
        lcpWanted = true;
        if (finished && canRestart) { finished = false; canRestart = false; stopAt = 0; loadRescan = true; }
        if (document.readyState !== 'loading') { start(); if (!sync) schedule(); }
      }
      if (sync && !finished && started) run();
    };
    for (const t of ['keydown', 'mousedown', 'pointerdown', 'wheel', 'touchstart']) g.addEventListener(t, (e) => { if (e.isTrusted) inputSeen = true; }, { capture: true, passive: true });
  }

  // --------------------------------------- Layout Instability and Long Tasks
  // Layout Instability has its interfaces (feature detection and instanceof
  // work) but this engine does not yet produce LayoutShift entries, so
  // 'layout-shift' is not in supportedEntryTypes and observing it is a no-op,
  // as for any unsupported type.
  if (g.document) {
    const getters = (C, names) => { for (const k of names) Object.defineProperty(C.prototype, k, { get() { return this[S][k]; }, configurable: true, enumerable: true }); };
    const jsonify = (C) => Object.defineProperty(C.prototype, 'toJSON', { value: function toJSON() { return PerformanceEntry.prototype.toJSON.call(this); }, writable: true, configurable: true, enumerable: true });
    class LayoutShiftAttribution { constructor() { ILLEGAL(); } }
    getters(LayoutShiftAttribution, ['node', 'previousRect', 'currentRect']);
    tag(LayoutShiftAttribution, 'LayoutShiftAttribution');
    class LayoutShift extends PerformanceEntry {}
    getters(LayoutShift, ['value', 'hadRecentInput', 'lastInputTime', 'sources']);
    jsonify(LayoutShift);
    tag(LayoutShift, 'LayoutShift');
    class TaskAttributionTiming extends PerformanceEntry {}
    getters(TaskAttributionTiming, ['containerType', 'containerSrc', 'containerId', 'containerName']);
    jsonify(TaskAttributionTiming);
    tag(TaskAttributionTiming, 'TaskAttributionTiming');
    class PerformanceLongTaskTiming extends PerformanceEntry {}
    getters(PerformanceLongTaskTiming, ['attribution']);
    Object.defineProperty(PerformanceLongTaskTiming.prototype, 'toJSON', { value: function toJSON() { const o = PerformanceEntry.prototype.toJSON.call(this); o.attribution = this.attribution.map((a) => a.toJSON()); return o; }, writable: true, configurable: true, enumerable: true });
    tag(PerformanceLongTaskTiming, 'PerformanceLongTaskTiming');
    define('LayoutShiftAttribution', LayoutShiftAttribution);
    define('LayoutShift', LayoutShift);
    define('TaskAttributionTiming', TaskAttributionTiming);
    define('PerformanceLongTaskTiming', PerformanceLongTaskTiming);

    // ---------------------------------------------------------------- Long Tasks
    // The host reports every task of 50 ms or more; they are kept apart from
    // the performance timeline (at most 200) and only reach observers.
    // (Not in a worker: these entries are of windows only. An entry made at the
    // end of a big task, kept for good, would also hold the last place of a
    // table of objects that is empty but for a few.)
    if (N.workerInfo() === null && N.setLongTaskHook) {
      SUPPORTED_EXTRA.push('longtask');
      N.setLongTaskHook((start, duration) => {
        const attribution = entry(TaskAttributionTiming, { name: 'unknown', entryType: 'taskattribution', startTime: 0, duration: 0, containerType: 'window', containerSrc: '', containerId: '', containerName: '' });
        const e = entry(PerformanceLongTaskTiming, { name: 'self', entryType: 'longtask', startTime: Math.round(start), duration: Math.round(duration), attribution: Object.freeze([attribution]) });
        if (longTasks.length >= 200) longTasks.shift();
        longTasks.push(e);
        for (const o of observers) {
          if (!o[S].types.has('longtask')) continue;
          o[S].queue.push(e);
          if (!o[S].scheduled) { o[S].scheduled = true; setTimeout(() => deliver(o), 0); }
        }
      });
    }
  }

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
  define('PerformanceServerTiming', PerformanceServerTiming);
  define('PerformanceTimingConfidence', PerformanceTimingConfidence);
  define('PerformancePaintTiming', PerformancePaintTiming);
  define('VisibilityStateEntry', VisibilityStateEntry);
  define('PerformanceTiming', PerformanceTiming);
  define('PerformanceNavigation', PerformanceNavigation);
  define('PerformanceObserver', PerformanceObserver);
  if (g.document) { define('PerformanceEventTiming', PerformanceEventTiming); define('EventCounts', EventCounts); }
  define('PerformanceObserverEntryList', PerformanceObserverEntryList);
  define('IdleDeadline', IdleDeadline);
})();
