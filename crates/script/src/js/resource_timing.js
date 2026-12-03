// Resource Timing entries (loaded by perf.js on first use): fetch() and
// XMLHttpRequest from the page's wrappers, other subresources from the
// engine's records. Only one connection phase is modelled: its marks
// equal fetchStart. Detailed timing needs a same-origin response or a
// passing Timing-Allow-Origin; status and content type need a
// CORS-same-origin response.
(function (rt, exports) {
  'use strict';
  const { g, N, S, perf, nativeNow, entry, PerformanceResourceTiming, observers, deliver, setTimeout, buffer, size, setOn } = rt;
  const URLC = g.URL, EventC = g.Event;

  const pageOrigin = () => { try { return g.location.origin; } catch (e) { return 'null'; } };
  const sameOrigin = (name, url) => { try { const own = pageOrigin(); return new URLC(name).origin === own && new URLC(url || name).origin === own; } catch (e) { return false; } };
  function timingAllowed(name, url, tao, crossOriginRedirect) {
    // (Only the final response's Timing-Allow-Origin is known here.)
    if (!crossOriginRedirect && sameOrigin(name, url)) return true;
    if (tao == null) return false;
    const own = pageOrigin();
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

  // Whether a new entry could be kept or seen. While not, perf.js skips
  // its wrappers' work and the engine drops records before any script.
  let on = true;
  function wanted() {
    if (buffer().length < size() || perf.onresourcetimingbufferfull || (N.hasEventListener && N.hasEventListener(perf, 'resourcetimingbufferfull'))) return true;
    for (const o of observers) if (o[S].types.has('resource')) return true;
    return false;
  }
  function setWanted(v) {
    if (v === on) return;
    on = v;
    setOn(v);
    if (N.setResourceTimingWanted) N.setResourceTimingWanted(v);
  }

  // A full buffer queues entries in a secondary buffer and fires one
  // resourcetimingbufferfull task; what still does not fit after the
  // event handlers ran is dropped.
  let secondary = [], bufferFullPending = false;
  function bufferResource(e) {
    const list = buffer();
    if (!secondary.length && list.length < size()) { list.push(e); return; }
    secondary.push(e);
    if (bufferFullPending) return;
    bufferFullPending = true;
    setTimeout(() => {
      while (secondary.length) {
        const before = secondary.length;
        if (buffer().length >= size()) perf.dispatchEvent(new EventC('resourcetimingbufferfull'));
        const target = buffer();
        while (secondary.length && target.length < size()) target.push(secondary.shift());
        if (secondary.length === before) break;
      }
      secondary = [];
      bufferFullPending = false;
      setWanted(wanted());
    }, 0);
  }

  function add(name, initiatorType, start, responseStart, end, r) {
    const allowed = timingAllowed(name, r.url, r.tao, r.crossOriginRedirect);
    const exposed = !r.crossOriginRedirect && (r.responseType === 'cors' || (r.responseType === 'basic' && sameOrigin(name, r.url)));
    const f = { name, entryType: 'resource', startTime: start, duration: end - start, initiatorType, deliveryType: '', nextHopProtocol: '',
      workerStart: 0, redirectStart: 0, redirectEnd: 0, fetchStart: start, domainLookupStart: 0, domainLookupEnd: 0, connectStart: 0, connectEnd: 0,
      secureConnectionStart: 0, requestStart: 0, finalResponseHeadersStart: 0, firstInterimResponseStart: 0, responseStart: 0, responseEnd: end,
      transferSize: 0, encodedBodySize: 0, decodedBodySize: 0, responseStatus: exposed ? r.status || 0 : 0,
      renderBlockingStatus: 'non-blocking', contentType: exposed ? minimizeMIME(r.contentType) : '', contentEncoding: '' };
    if (allowed && r.status) {
      const bytes = r.size > 0 ? r.size : 0;
      Object.assign(f, { nextHopProtocol: 'http/1.1', domainLookupStart: start, domainLookupEnd: start, connectStart: start, connectEnd: start,
        secureConnectionStart: /^https:/.test(r.url || name) ? start : 0, requestStart: start, finalResponseHeadersStart: responseStart,
        responseStart, encodedBodySize: bytes, decodedBodySize: bytes, transferSize: bytes + 300,
        contentEncoding: /^(gzip|deflate|br|zstd|dcb|dcz)$/.test(r.contentEncoding || '') ? r.contentEncoding : '' });
      if (r.redirected) { f.redirectStart = start; f.redirectEnd = start; }
    }
    const e = entry(PerformanceResourceTiming, f);
    bufferResource(e);
    for (const o of observers) if (o[S].types.has('resource')) { o[S].queue.push(e); if (!o[S].scheduled) { o[S].scheduled = true; setTimeout(() => deliver(o), 0); } }
    if (!secondary.length && buffer().length >= size()) setWanted(wanted());
  }

  const contentLength = (v) => (v == null || v === '' ? 0 : +v);
  const essence = (v) => (v ? String(v).split(';')[0].trim().toLowerCase() : '');

  // Engine records of subresource fetches.
  exports.records = function (list) {
    if (!on && !wanted()) return;
    const now = nativeNow();
    for (const r of list) {
      if (/^(data|blob|about):/.test(r.name)) continue;
      const start = Math.max(0, Math.min(r.startTime, now)), response = Math.max(start, Math.min(r.responseStart, now));
      add(r.name, r.initiatorType, start, response, response,
        { url: r.url, status: r.status, responseType: r.responseType, redirected: r.redirected, contentType: r.contentType,
          contentEncoding: r.contentEncoding, size: r.contentLength, tao: r.timingAllowOrigin, crossOriginRedirect: r.crossOriginRedirect });
    }
  };
  // fetch() settled (`r` null for a network error).
  exports.fetched = function (url, start, r) {
    if (!on && !wanted()) return;
    const t = nativeNow();
    if (!r) { add(url, 'fetch', start, t, t, { status: 0, responseType: 'error' }); return; }
    const h = r.headers;
    add(url, 'fetch', start, t, t, { url: r.url || url, status: r.status, responseType: r.type, redirected: r.redirected,
      contentType: essence(h.get('content-type')), contentEncoding: h.get('content-encoding'), size: contentLength(h.get('content-length')), tao: h.get('timing-allow-origin') });
  };
  exports.xhrDone = function (url, start, xhr) {
    if (!on && !wanted()) return;
    const t = nativeNow();
    const ok = xhr.status !== 0;
    const header = (n) => (ok ? xhr.getResponseHeader(n) : null);
    add(url, 'xmlhttprequest', start, t, t, { url: xhr.responseURL || url, status: xhr.status, responseType: ok ? (timingAllowed(url, xhr.responseURL) ? 'basic' : 'cors') : 'error',
      redirected: !!xhr.responseURL && xhr.responseURL !== url, contentType: essence(header('content-type')), contentEncoding: header('content-encoding'),
      size: contentLength(header('content-length')), tao: header('timing-allow-origin') });
  };
  // Something that may make new entries visible again.
  exports.wake = function () { setWanted(true); };
})
