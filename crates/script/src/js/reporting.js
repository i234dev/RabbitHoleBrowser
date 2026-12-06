// Reporting API: ReportingObserver, Report, ReportBody and
// CSPViolationReportBody. Reports are generated (and kept, the last 100)
// by native code; this module only runs once a page uses the interfaces.
(function (bindings, exports) {
  'use strict';
  const { g, N, defineProperty, setTimeout, parse, invoke } = bindings;
  const define = (name, value) => defineProperty(exports, name, { value, writable: true, configurable: true });
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const tag = (C, name) => defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const method = (C, name, f) => defineProperty(C.prototype, name, { value: f, writable: true, configurable: true, enumerable: true });
  const getter = (C, name, f) => defineProperty(C.prototype, name, { get: f, configurable: true, enumerable: true });

  const BODY = new WeakMap(), REPORT = new WeakMap(), OBSERVER = new WeakMap();
  const brand = (map, o, what, member) => {
    const v = (typeof o === 'object' || typeof o === 'function') && o !== null ? map.get(o) : undefined;
    if (v === undefined) throw new TypeError("Failed to execute '" + member + "' on '" + what + "': Illegal invocation");
    return v;
  };

  class ReportBody { constructor() { ILLEGAL(); } }
  method(ReportBody, 'toJSON', function toJSON() { return {}; });
  tag(ReportBody, 'ReportBody');

  const FIELDS = ['documentURL', 'referrer', 'blockedURL', 'effectiveDirective', 'originalPolicy', 'sourceFile', 'sample', 'disposition', 'statusCode', 'lineNumber', 'columnNumber'];
  class CSPViolationReportBody extends ReportBody { constructor() { super(); } }
  for (const k of FIELDS) {
    getter(CSPViolationReportBody, k, Object.getOwnPropertyDescriptor({ get [k]() { return brand(BODY, this, 'CSPViolationReportBody', k)[k]; } }, k).get);
  }
  method(CSPViolationReportBody, 'toJSON', function toJSON() {
    const data = brand(BODY, this, 'CSPViolationReportBody', 'toJSON'), out = {};
    for (const k of FIELDS) out[k] = data[k];
    return out;
  });
  tag(CSPViolationReportBody, 'CSPViolationReportBody');

  class Report { constructor() { ILLEGAL(); } }
  for (const k of ['type', 'url', 'body']) {
    getter(Report, k, Object.getOwnPropertyDescriptor({ get [k]() { return brand(REPORT, this, 'Report', k)[k]; } }, k).get);
  }
  method(Report, 'toJSON', function toJSON() {
    const r = brand(REPORT, this, 'Report', 'toJSON');
    return { type: r.type, url: r.url, body: r.body === null ? null : r.body.toJSON() };
  });
  tag(Report, 'Report');

  function makeReport(json) {
    const data = typeof json === 'string' ? parse(json) : json;
    let body = null;
    if (data.type === 'csp-violation') {
      body = Object.create(CSPViolationReportBody.prototype);
      BODY.set(body, data.body);
    }
    const report = Object.create(Report.prototype);
    REPORT.set(report, { type: data.type, url: data.url, body });
    return report;
  }

  // Observers of this global, in registration order.
  const observing = new Set();
  let hooked = false;

  function matches(state, report) {
    const type = REPORT.get(report).type;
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
    const state = brand(OBSERVER, this, 'ReportingObserver', 'observe');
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
    brand(OBSERVER, this, 'ReportingObserver', 'disconnect');
    observing.delete(this);
    if (observing.size === 0) N.setReportingObserved(false);
  });
  method(ReportingObserver, 'takeRecords', function takeRecords() {
    const state = brand(OBSERVER, this, 'ReportingObserver', 'takeRecords');
    const reports = state.queue;
    state.queue = [];
    return reports;
  });
  tag(ReportingObserver, 'ReportingObserver');

  define('ReportBody', ReportBody);
  define('Report', Report);
  define('CSPViolationReportBody', CSPViolationReportBody);
  define('ReportingObserver', ReportingObserver);
})
