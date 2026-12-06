// Reporting API: ReportingObserver (reports are plain dictionaries). Reports are generated (and kept, the last 100)
// by native code; this module only runs once a page uses the interfaces.
(function (bindings, exports) {
  'use strict';
  const { g, N, defineProperty, setTimeout, parse, invoke } = bindings;
  const define = (name, value) => defineProperty(exports, name, { value, writable: true, configurable: true });
  const tag = (C, name) => defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const method = (C, name, f) => defineProperty(C.prototype, name, { value: f, writable: true, configurable: true, enumerable: true });

  const OBSERVER = new WeakMap();
  const brand = (o, member) => {
    const v = (typeof o === 'object' || typeof o === 'function') && o !== null ? OBSERVER.get(o) : undefined;
    if (v === undefined) throw new TypeError("Failed to execute '" + member + "' on 'ReportingObserver': Illegal invocation");
    return v;
  };

  // A report is the plain dictionary {type, url, body}; the JSON the host
  // keeps lists the body keys in dictionary order.
  const makeReport = (json) => parse(json);

  // Observers of this global, in registration order.
  const observing = new Set();
  let hooked = false;

  function matches(state, report) {
    const type = report.type;
    return state.types === null || state.types.includes(type);
  }
  function schedule(observer, state) {
    if (state.scheduled) return;
    state.scheduled = true;
    setTimeout(() => {
      state.scheduled = false;
      if (!observing.has(observer) || state.queue.length === 0) return;
      const reports = state.queue;
      state.queue = [];
      invoke(state.callback, observer, [reports, observer]);
    }, 0);
  }
  function notify(json) {
    const report = makeReport(json);
    for (const observer of [...observing]) {
      const state = OBSERVER.get(observer);
      if (!matches(state, report)) continue;
      state.queue.push(report);
      schedule(observer, state);
    }
  }

  class ReportingObserver {
    constructor(callback, options = {}) {
      if (arguments.length < 1) throw new TypeError("Failed to construct 'ReportingObserver': 1 argument required, but only 0 present.");
      if (typeof callback !== 'function') throw new TypeError("Failed to construct 'ReportingObserver': parameter 1 is not of type 'Function'.");
      if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function')
        throw new TypeError("Failed to construct 'ReportingObserver': parameter 2 is not of type 'ReportingObserverOptions'.");
      let types = null;
      const given = options == null ? undefined : options.types;
      if (given !== undefined) {
        if (given === null || typeof given[Symbol.iterator] !== 'function') throw new TypeError("Failed to construct 'ReportingObserver': 'types' is not a sequence.");
        types = Array.from(given, String);
      }
      const buffered = options == null ? false : !!options.buffered;
      OBSERVER.set(this, { callback, types, buffered, queue: [], scheduled: false });
    }
  }
  method(ReportingObserver, 'observe', function observe() {
    const state = brand(this, 'observe');
    if (observing.has(this)) return;
    if (!hooked) {
      hooked = true;
      N.setFactory('reportingNotify', notify);
    }
    observing.add(this);
    N.setReportingObserved(true);
    if (state.buffered) {
      for (const json of N.reportBuffer()) {
        const report = makeReport(json);
        if (matches(state, report)) state.queue.push(report);
      }
      if (state.queue.length) schedule(this, state);
    }
  });
  method(ReportingObserver, 'disconnect', function disconnect() {
    brand(this, 'disconnect');
    observing.delete(this);
    if (observing.size === 0) N.setReportingObserved(false);
  });
  method(ReportingObserver, 'takeRecords', function takeRecords() {
    const state = brand(this, 'takeRecords');
    const reports = state.queue;
    state.queue = [];
    return reports;
  });
  tag(ReportingObserver, 'ReportingObserver');

  define('ReportingObserver', ReportingObserver);
})
