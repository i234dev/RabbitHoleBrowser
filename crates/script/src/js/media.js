// HTMLMediaElement playback (load / resource selection, readyState and
// networkState transitions, the event sequence, play() promises, autoplay
// policy, seeking, TimeRanges), Media Source Extensions (MediaSource,
// SourceBuffer, SourceBufferList) and navigator.mediaCapabilities, on top
// of the native media pipeline (`__rhNative.media*`, `ms*`, `sb*`).
(function () {
  'use strict';
  // A canonical array index string ("0", "17"; not "01"): a char loop,
  // not a regular expression (proxy traps run on every property access).
  const isIndexKey = (k) => {
    if (typeof k !== 'string' || k.length === 0 || k.length > 10 || (k.length > 1 && k.charCodeAt(0) === 48)) return false;
    for (let i = 0; i < k.length; i++) { const c = k.charCodeAt(i); if (c < 48 || c > 57) return false; }
    return true;
  };
  // Only ASCII digits (leading zeros allowed).
  const isDigits = (k) => {
    if (typeof k !== 'string' || k.length === 0) return false;
    for (let i = 0; i < k.length; i++) { const c = k.charCodeAt(i); if (c < 48 || c > 57) return false; }
    return true;
  };
  // The engine's own timers, bound now: internal tasks (port messages,
  // idle callbacks, observer deliveries, ...) must not go through a page's
  // replacement of these globals, which may wrap, delay or drop them.
  const { setTimeout, clearTimeout, setInterval, clearInterval, requestAnimationFrame, cancelAnimationFrame, queueMicrotask } = globalThis;
  const g = globalThis;
  const N = g.__rhNative;
  if (!N || !N.mediaCreate || !g.HTMLMediaElement) return;
  const define = (name, value) => Object.defineProperty(g, name, { value, writable: true, configurable: true });
  const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const domError = (msg, name) => new g.DOMException(msg, name);
  const named = globalThis.__rhNative.named;
  const acc = (C, name, get, set) => Object.defineProperty(C.prototype, name, { get: get && globalThis.__rhNative.branded(C, get, 'get', name), set: set && globalThis.__rhNative.branded(C, set, 'set', name), configurable: true, enumerable: true });
  const method = (C, name, fn) => Object.defineProperty(C.prototype, name, { value: named(fn, name), writable: true, configurable: true });
  const resolveURL = (v) => { try { return new URL(v, document.baseURI).href; } catch (e) { return null; } };
  const debug = (m) => N.mediaDebug(m);
  const ME = g.HTMLMediaElement;
  // What the polls ask of an element is asked the engine's own way, bound
  // now: no page code runs in the middle of one.
  const hasAttr = Function.prototype.call.bind(g.Element.prototype.hasAttribute);
  const localName = Function.prototype.call.bind(Object.getOwnPropertyDescriptor(g.Element.prototype, 'localName').get);
  const NETWORK_EMPTY = 0, NETWORK_IDLE = 1, NETWORK_LOADING = 2, NETWORK_NO_SOURCE = 3;
  const HAVE_NOTHING = 0, HAVE_METADATA = 1, HAVE_CURRENT_DATA = 2, HAVE_FUTURE_DATA = 3, HAVE_ENOUGH_DATA = 4;

  // ------------------------------------------------------------ TimeRanges
  // html.js defines the interfaces; instances made here carry their
  // ranges under our own key.
  const TR = g.TimeRanges;
  const TRS = Symbol('ranges');
  {
    const d = (k) => Object.getOwnPropertyDescriptor(TR.prototype, k);
    const len = d('length'), start = d('start'), end = d('end');
    const check = (r, i) => { if (!(i >= 0 && i < r.length)) throw domError(`The index provided (${i}) is greater than or equal to the maximum bound (${r.length}).`, 'IndexSizeError'); };
    Object.defineProperty(TR.prototype, 'length', { get() { return this[TRS] ? this[TRS].length : len.get.call(this); }, configurable: true, enumerable: true });
    Object.defineProperty(TR.prototype, 'start', { value(i) { if (!this[TRS]) return start.value.call(this, i); i = Number(i) >>> 0 === Number(i) ? Number(i) : Number(i); check(this[TRS], i); return this[TRS][i][0]; }, writable: true, configurable: true, enumerable: true });
    Object.defineProperty(TR.prototype, 'end', { value(i) { if (!this[TRS]) return end.value.call(this, i); check(this[TRS], i); return this[TRS][i][1]; }, writable: true, configurable: true, enumerable: true });
  }
  const timeRanges = (list) => { const t = Object.create(TR.prototype); Object.defineProperty(t, TRS, { value: (list || []).map((r) => [r[0], r[1]]) }); return t; };
  const MEDIA_ERR_ABORTED = 1, MEDIA_ERR_NETWORK = 2, MEDIA_ERR_DECODE = 3, MEDIA_ERR_SRC_NOT_SUPPORTED = 4;
  const MErr = g.MediaError;
  const MES = Symbol('mediaError');
  {
    const code = Object.getOwnPropertyDescriptor(MErr.prototype, 'code');
    const msg = Object.getOwnPropertyDescriptor(MErr.prototype, 'message');
    Object.defineProperty(MErr.prototype, 'code', { get() { return this[MES] ? this[MES].code : code.get.call(this); }, configurable: true, enumerable: true });
    Object.defineProperty(MErr.prototype, 'message', { get() { return this[MES] ? this[MES].message : msg.get.call(this); }, configurable: true, enumerable: true });
  }
  const mediaError = (code, message) => { const e = Object.create(MErr.prototype); Object.defineProperty(e, MES, { value: { code, message: message || '' } }); return e; };

  // ---------------------------------------------------------------- state
  const states = new WeakMap();
  const active = new Set();
  const START_LIMIT_MS = 60000;
  // Video that waits for a tap (autoplay blocked): see the click handler.
  const blockedVideos = new Set();
  function st(el) {
    let s = states.get(el);
    if (!s) {
      s = {
        id: 0, gen: 0, ms: null, webAudio: null, networkState: NETWORK_EMPTY, readyState: HAVE_NOTHING, paused: true, ended: false, seeking: false,
        error: null, currentSrc: '', time: 0, duration: NaN, defaultStart: 0, rate: 1, defaultRate: 1, volume: 1, muted: null,
        pending: [], autoplaying: true, seekSerial: 0, seekTarget: 0, lastTimeupdate: 0, lastProgress: 0, waiting: false,
        loadeddata: false, played: [], playStart: null, sources: null, srcIdx: 0, deferred: false, width: 0, height: 0, status: null,
        lastTime: 0, buffered: [], seekable: [], idleSent: false, preloadNone: false, pictures: false, heldAt: null, waits: 0,
        lent: false, lentAt: 0, lentSince: 0, clock: false, floor: 0, noneFree: false, tries: 0, retry: 0, reviving: false, watched: false, counted: false, hadPlayer: false, seen: false, near: false, lastSeen: 0, shown: 0, dropped: 0, offer: false, inView: false, asked: false, userPaused: false, sought: 0, offerTimer: 0,
      };
      states.set(el, s);
      if (el.isConnected) watch(el);
    }
    return s;
  }
  const isMuted = (el, s) => (s.muted === null ? hasAttr(el, 'muted') : s.muted);

  // Media element tasks: run in order, dropped when the element reloads.
  const tasks = [];
  let taskTimer = 0;
  function queue(el, fn, keep) {
    const s = st(el);
    tasks.push([el, keep ? -1 : s.gen, fn]);
    if (!taskTimer) taskTimer = setTimeout(runTasks, 0);
  }
  function runTasks() {
    taskTimer = 0;
    const list = tasks.splice(0);
    for (const [el, gen, fn] of list) {
      if (gen !== -1 && st(el).gen !== gen) continue;
      try { fn(); } catch (e) { console.error(e); }
    }
  }
  const fire = (el, type) => el.dispatchEvent(new Event(type));
  // (The load algorithm removes every task the element queued, events for
  // volume and rate changes included.)
  const fireQueued = (el, type) => queue(el, () => fire(el, type));

  // ----------------------------------------------------------- play promises
  function takePending(s) { return s.pending.splice(0); }
  function resolvePlay(el, s) {
    const p = takePending(s);
    if (p.length) queue(el, () => p.forEach((x) => x.resolve()));
  }
  function rejectPlay(el, s, name, msg) {
    const p = takePending(s);
    if (p.length) debug(`pending play() rejected: ${name}`);
    if (p.length) queue(el, () => p.forEach((x) => x.reject(domError(msg, name))));
  }
  // "Notify about playing": fire playing and resolve pending promises.
  function notifyPlaying(el, s) {
    const p = takePending(s);
    queue(el, () => { fire(el, 'playing'); p.forEach((x) => x.resolve()); });
  }

  // --------------------------------------------------------------- polling
  let pollTimer = 0;
  function wake() { if (!pollTimer && active.size) pollTimer = setTimeout(poll, 30); }
  // A video whose decoder has not delivered a picture yet keeps the poll
  // going (a paused element that was never played shows its first picture
  // when it arrives, however late), for at most 20 s of polls.
  const PICTURE_POLLS = 400;
  function waitsForPicture(el, s) {
    return localName(el) === 'video' && !s.pictures && s.waits < PICTURE_POLLS && s.status && s.status.hasVideo && !s.status.error;
  }
  // A video has a current frame once the page has taken its first picture:
  // until then nothing could draw it, so readyState waits for it. A track
  // that gives none holds it back for PICTURE_HOLD_MS, no longer.
  const PICTURE_HOLD_MS = 3000;
  function awaitsFirstPicture(el, s, stt) {
    if (localName(el) !== 'video' || !stt.hasVideo || s.pictures || stt.ready < HAVE_CURRENT_DATA) return false;
    if (s.heldAt === null) s.heldAt = performance.now();
    return performance.now() - s.heldAt < PICTURE_HOLD_MS;
  }
  function needsPolling(el, s) {
    return s.id && (!s.paused || s.reviving || waitsForPicture(el, s) || s.seeking || s.networkState === NETWORK_LOADING || s.readyState < HAVE_ENOUGH_DATA || !s.idleSent);
  }
  // Per-second statistics (RH_MEDIA_STATS, or debug.rabbithole.mediastats on
  // Android): what the poll loop costs. Off: the counters are never touched.
  const STATS = N.mediaStatsOn();
  const stat = { polls: 0, pollMs: 0, updMs: 0, uiMs: 0, frames: 0, frameMs: 0, hits: 0, vids: 0, shown: new Map(), at: 0 };
  function statsTick() {
    const now = performance.now();
    const secs = Math.max(0.001, (now - stat.at) / 1000);
    stat.at = now;
    const per = [];
    for (const el of active) {
      const s = st(el);
      if (!s.id || localName(el) !== 'video') continue;
      const v = N.mediaVideoStats(s.id);
      const prev = stat.shown.get(s.id) || 0;
      stat.shown.set(s.id, v[0]);
      per.push(`${s.id}:${((v[0] - prev) / secs).toFixed(0)}${s.parked ? 'P' : ''}`);
    }
    const f = (n) => (n / secs).toFixed(1);
    N.mediaStats(`media polls ${f(stat.polls)}/s poll-ms ${f(stat.pollMs)} (update ${f(stat.updMs)} syncUi ${f(stat.uiMs)} frame ${f(stat.frameMs)}) mediaFrame ${f(stat.frames)}/s hits ${f(stat.hits)}/s active ${active.size} videos [id:fps] ${per.join(' ')}`);
    stat.polls = stat.pollMs = stat.updMs = stat.uiMs = stat.frames = stat.frameMs = stat.hits = 0;
  }
  if (STATS) { stat.at = performance.now(); setInterval(statsTick, 1000); }
  // Muted video that nobody can see is not decoded: the player is
  // paused underneath (the element stays "playing" for the page: `paused` is
  // false and no events fire) and resumed when the video is near the
  // viewport again or the tab is shown. An unmuted video with sound (music, a podcast in a background tab) and
  // one fed by a MediaSource are never parked.
  const PARK_AFTER_MS = 500;
  function parkable(el, s) {
    return !s.paused && !s.ms && s.id && localName(el) === 'video' && (isMuted(el, s) || !(s.status && s.status.hasAudio));
  }
  function unpark(s) {
    s.parked = false;
    s.farSince = 0;
    if (s.id && !s.paused) N.mediaPlay(s.id);
  }
  function poll() {
    pollTimer = 0;
    let again = false, fast = false, live = false;
    const hidden = N.mediaPageHidden();
    const t0 = STATS ? performance.now() : 0;
    for (const el of active) {
      let off = false;
      const s = st(el);
      if (!s.id) { active.delete(el); continue; }
      try {
        if (s.parked) {
          // Only probe where the video is: nothing else changes while parked.
          if (!parkable(el, s)) unpark(s);
          else if (hidden || N.mediaFrame(s.id, el) === 2) { again = true; continue; }
          else unpark(s);
        }
        const a = STATS ? performance.now() : 0;
        update(el, s);
        const b = STATS ? performance.now() : 0;
        syncUi(el, s);
        const c = STATS ? performance.now() : 0;
        if (STATS) { stat.updMs += b - a; stat.uiMs += c - b; }
        if (localName(el) === 'video' && s.status && s.status.hasVideo) {
          const r = N.mediaFrame(s.id, el);
          if (STATS) { stat.frames++; stat.frameMs += performance.now() - c; if (r === true) stat.hits++; }
          if (r === 2) { off = true; s.waits = PICTURE_POLLS; } else if (r) {
            s.frames = (s.frames || 0) + 1;
            const first = !s.pictures;
            s.pictures = true;
            // (What waited for the first picture does not wait for the next
            // poll too. A seek is left to the polls.)
            if (first && !s.seeking) update(el, s);
          } else if (!s.pictures) s.waits++;
          if (hidden) off = true;
          if (off && s.readyState >= HAVE_FUTURE_DATA && parkable(el, s)) {
            const now = performance.now();
            if (!s.farSince) s.farSince = now;
            else if (now - s.farSince >= PARK_AFTER_MS) {
              // Pause, then seek to where it stands: the seek drops the decoded
              // pictures queued ahead, and the paused player keeps one.
              s.parked = true;
              N.mediaPause(s.id);
              const t = N.mediaTime(s.id);
              if (typeof t === 'number') N.mediaSeek(s.id, t);
            }
          } else s.farSince = 0;
        }
      } catch (e) { console.error(e); }
      if (needsPolling(el, s)) again = true;
      if (!s.parked) live = true;
      if (localName(el) === 'video' && s.status && s.status.hasVideo && !s.paused && !off) fast = true;
    }
    if (STATS) { stat.polls++; stat.pollMs += performance.now() - t0; }
    if (again) pollTimer = setTimeout(poll, fast ? 16 : hidden ? 250 : live ? 50 : 100);
  }

  function setReady(el, s, ready) {
    const old = s.readyState;
    if (ready === old) return;
    if (old === HAVE_NOTHING && ready >= HAVE_METADATA) {
      s.readyState = HAVE_METADATA;
      if (s.status) { s.width = s.status.width; s.height = s.status.height; }
      queue(el, () => {
        fire(el, 'durationchange');
        if (localName(el) === 'video' && (s.width || s.height)) fire(el, 'resize');
        fire(el, 'loadedmetadata');
      });
      if (s.defaultStart > 0) { const t = s.defaultStart; s.defaultStart = 0; seek(el, s, t); }
    }
    if (ready >= HAVE_CURRENT_DATA && old < HAVE_CURRENT_DATA && !s.loadeddata) {
      s.loadeddata = true;
      fireQueued(el, 'loadeddata');
    }
    s.readyState = ready;
    if (ready >= HAVE_FUTURE_DATA && old < HAVE_FUTURE_DATA) {
      fireQueued(el, 'canplay');
      if (!s.paused) { s.waiting = false; notifyPlaying(el, s); }
    }
    if (ready === HAVE_ENOUGH_DATA && old < HAVE_ENOUGH_DATA) {
      if (old < HAVE_FUTURE_DATA) { /* canplay queued above */ }
      fireQueued(el, 'canplaythrough');
      // Autoplay.
      // (Asking about user activation can run page code, which may load anew.)
      const gen = s.gen;
      if (s.autoplaying && s.paused && hasAttr(el, 'autoplay') && autoplayPermitted(el, s) && allowedToPlay(el, s) && s.gen === gen) {
        s.paused = false;
        s.autoplaying = false;
        s.autoStarted = true;
        fireQueued(el, 'play');
        startPlayer(s);
        notifyPlaying(el, s);
      }
    }
    if (ready < old && ready <= HAVE_CURRENT_DATA && !s.paused && old >= HAVE_FUTURE_DATA && !s.ended) {
      s.waiting = true;
      queue(el, () => { fire(el, 'timeupdate'); fire(el, 'waiting'); });
    }
  }

  function update(el, s) {
    const stt = N.mediaStatus(s.id);
    if (!stt) return;
    s.status = stt;
    s.buffered = stt.buffered;
    s.seekable = stt.seekable;
    if (stt.error && !s.error && stt.error[1] === NONE_FREE) { lend(el, s); return noneFree(el, s); }
    if (stt.error && !s.error) {
      if (s.readyState === HAVE_NOTHING) return sourceFailed(el, s, stt.error[0] === MEDIA_ERR_NETWORK ? MEDIA_ERR_SRC_NOT_SUPPORTED : stt.error[0], stt.error[1]);
      s.error = mediaError(stt.error[0], stt.error[1]);
      s.networkState = NETWORK_IDLE;
      debug(`error ${stt.error[0]}: ${stt.error[1]}`);
      fireQueued(el, 'error');
      return;
    }
    // (A new player may have to read a file to its end to know this again.)
    const dur = s.ms ? s.ms[MSS].duration : s.hadPlayer && Number.isNaN(stt.duration) ? s.duration : stt.duration;
    if (stt.ready >= HAVE_METADATA && !(dur === s.duration || (Number.isNaN(dur) && Number.isNaN(s.duration)))) {
      const had = s.readyState >= HAVE_METADATA;
      s.duration = dur;
      if (had) fireQueued(el, 'durationchange');
    }
    if (localName(el) === 'video' && s.readyState >= HAVE_METADATA && (stt.width !== s.width || stt.height !== s.height)) {
      s.width = stt.width; s.height = stt.height;
      fireQueued(el, 'resize');
    }
    // Seek completion.
    if (s.seeking && !stt.seeking && stt.seekSerial !== s.seekSerial) {
      s.seekSerial = stt.seekSerial;
      s.seeking = false;
      s.time = s.seekTarget;
      queue(el, () => { fire(el, 'timeupdate'); fire(el, 'seeked'); });
    }
    if (s.reviving && !revived(el, s, stt)) { if (!s.seeking) s.time = lentPosition(el, s); return; }
    if (!s.seeking) s.time = s.paused ? stt.time : noBack(s, stt.time);
    const hold = s.seeking || awaitsFirstPicture(el, s, stt);
    setReady(el, s, hold ? Math.min(stt.ready, HAVE_METADATA) || HAVE_METADATA : stt.ready);
    if (s.ms && !s.counted && stt.hasVideo && s.readyState >= HAVE_METADATA) {
      s.counted = true;
      if (!roomFor(el)) { lend(el, s); return noneFree(el, s); }
    }
    // Network state.
    const now = performance.now();
    if (s.tries && stt.ready >= HAVE_METADATA) s.tries = 0;
    if (s.networkState === NETWORK_LOADING) {
      if (now - s.lastProgress > 350) { s.lastProgress = now; fireQueued(el, 'progress'); }
      if (stt.idle) { s.networkState = NETWORK_IDLE; s.idleSent = true; queue(el, () => { fire(el, 'progress'); fire(el, 'suspend'); }); }
    } else if (stt.idle) s.idleSent = true;
    if (!s.paused && !s.seeking) {
      if (now - s.lastTimeupdate >= 250) { s.lastTimeupdate = now; fireQueued(el, 'timeupdate'); }
      // (The end is not reached while the first picture is still awaited:
      // a pending play() is settled by the data first.)
      if (stt.ended && !hold) reachedEnd(el, s);
    }
  }

  function reachedEnd(el, s) {
    if (hasAttr(el, 'loop')) {
      seek(el, s, 0);
      N.mediaPlay(s.id);
      return;
    }
    s.ended = true;
    recordPlayed(s);
    const wasPlaying = !s.paused;
    s.paused = true;
    if (wasPlaying) rejectPlay(el, s, 'AbortError', 'The play() request was interrupted by end of playback.');
    queue(el, () => {
      fire(el, 'timeupdate');
      if (wasPlaying) fire(el, 'pause');
      fire(el, 'ended');
    });
  }

  function recordPlayed(s) {
    if (s.playStart === null) return;
    const a = s.playStart, b = s.time;
    s.playStart = null;
    if (b > a) {
      s.played.push([a, b]);
      s.played.sort((x, y) => x[0] - y[0]);
      const out = [];
      for (const r of s.played) { const l = out[out.length - 1]; if (l && r[0] <= l[1]) l[1] = Math.max(l[1], r[1]); else out.push(r); }
      s.played = out;
    }
  }

  function startPlayer(s) {
    if (!s.id) return;
    N.mediaVolume(s.id, s.volume, 0);
    N.mediaPlay(s.id);
    s.parked = false;
    s.farSince = 0;
    s.playStart = s.time;
    wake();
  }

  // ------------------------------------------------- load / resource selection
  function abortLoad(el, s) {
    s.gen++;
    s.selecting = false;
    s.sources = null;
    s.fallbackSources = [];
    s.currentSource = null;
    if (s.id) { N.mediaDestroy(s.id); s.id = 0; }
    s.lent = s.noneFree = s.reviving = s.clock = false;
    s.floor = s.shown = s.dropped = 0;
    s.counted = s.hadPlayer = false;
    if (s.ms) { detachSource(s.ms); s.ms = null; }
    active.delete(el);
    N.mediaForgetPicture(el);
  }

  const DETACHED_RELEASE_MS = 10000;
  function releaseDetached(el, s) {
    if (!s.id) return;
    s.releasedTime = s.time;
    s.released = true;
    N.mediaDestroy(s.id);
    s.id = 0;
    active.delete(el);
  }

  // ------------------------------------------------- few decoders for many
  // A phone decodes few videos at once, and each player has a decoder. A video
  // out of sight lends its own to one that needs it: first those that are
  // paused, then those that play without sound, the one seen longest ago
  // before the others. Never one that is on the screen, heard, or drawn by the
  // page. For the page nothing changes: it keeps its state and picture, and
  // its time goes on. It has a player again before it is seen (`NEAR`), and
  // when it is played or heard. One that finds none waits, which is no error,
  // with our play button on it, and tries again.
  const NEAR = '200px';
  const NONE_FREE = 'no video decoder is free';
  const lentPlaying = new Set();
  let lentTimer = 0;
  const isSilent = (el, s) => !s.webAudio && (isMuted(el, s) || s.volume === 0 || !!s.status && !s.status.hasAudio);
  const isHeard = (el, s) => !s.paused && !isSilent(el, s);
  function lends(el, s) {
    if (s.starting || s.seeking || s.reviving || s.watched || s.readyState < HAVE_METADATA) return false;
    const full = el.ownerDocument.fullscreenElement;
    if (full && (full === el || full.contains(el))) return false;
    return s.paused || s.readyState >= HAVE_FUTURE_DATA && s.rate > 0 && isSilent(el, s);
  }
  // Where a video without a player of its own stands.
  function lentPosition(el, s) {
    if (!s.clock) return s.lentAt;
    let t = s.lentAt + (performance.now() - s.lentSince) / 1000 * Math.max(s.rate, 0);
    const d = s.ms ? s.ms[MSS].duration : s.duration;
    if (s.ms && s.ms[MSS].readyState !== 'ended') {
      const at = s.ms[MSS].info().buffered.find((r) => r[0] <= s.lentAt + 0.1 && r[1] >= s.lentAt);
      t = Math.min(t, at ? at[1] : s.lentAt);
    } else if (Number.isFinite(d) && d > 0 && t >= d) t = hasAttr(el, 'loop') ? t % d : d;
    // (Where a file ends may not be known before it was read.)
    else if (!Number.isFinite(d)) t = s.lentAt;
    return t;
  }
  function lentFrom(s, t, runs) {
    s.lentAt = s.time = t;
    s.lentSince = performance.now();
    s.clock = runs;
  }
  function lentTick() {
    lentTimer = 0;
    for (const el of lentPlaying) {
      const s = st(el);
      if (!s.lent || s.paused || !s.clock) { lentPlaying.delete(el); continue; }
      const before = s.time, t = s.time = lentPosition(el, s), d = s.ms ? s.ms[MSS].duration : s.duration;
      if (t < before) queue(el, () => { fire(el, 'seeking'); fire(el, 'timeupdate'); fire(el, 'seeked'); });
      else if (t > before) fireQueued(el, 'timeupdate');
      if (t >= d && !hasAttr(el, 'loop')) { lentFrom(s, d, false); reachedEnd(el, s); }
    }
    if (lentPlaying.size) lentTimer = setTimeout(lentTick, 250);
  }
  function lend(el, s) {
    if (!s.reviving) {
      const t = N.mediaTime(s.id);
      lentFrom(s, typeof t === 'number' && !Number.isNaN(t) ? t : s.time, !s.paused && s.readyState >= HAVE_FUTURE_DATA);
    }
    if (s.status && s.status.hasVideo) { const [shown, dropped] = N.mediaVideoStats(s.id); s.shown += shown; s.dropped += dropped; }
    N.mediaDestroy(s.id);
    s.id = 0;
    s.lent = true;
    s.noneFree = s.reviving = s.parked = false;
    active.delete(el);
    if (s.clock) { lentPlaying.add(el); if (!lentTimer) lentTimer = setTimeout(lentTick, 250); }
    debug(`video lends its decoder at ${s.lentAt}`);
  }
  // Is a decoder free, or can one be had for `el`? What is near the screen
  // lends only to what is on it.
  function roomFor(el) {
    const limit = localName(el) === 'video' ? N.mediaVideoLimit() : 0;
    if (!limit) return true;
    const own = st(el), first = own.seen || own.watched || isHeard(el, own), some = first || own.near;
    let held = 0, best = null, most = null;
    for (const v of active) {
      const s = st(v);
      // (One fed by a MediaSource asks for its decoder when it has a track.)
      if (v === el || localName(v) !== 'video' || !s.id || s.ms && s.readyState < HAVE_METADATA) continue;
      held++;
      if (s.seen || s.near && !first || !s.paused && !some || !lends(v, s)) continue;
      const rank = [s.near ? 1 : 0, s.paused ? 0 : 1, s.lastSeen];
      if (!best || (rank[0] - most[0] || rank[1] - most[1] || rank[2] - most[2]) < 0) { best = v; most = rank; }
    }
    if (held < limit) return true;
    if (best) lend(best, st(best));
    return !!best;
  }
  function revive(el, s) {
    if (!s.lent || !el.isConnected && s.paused && s.readyState > HAVE_NOTHING) return;
    if (N.mediaPageHidden() && !isHeard(el, s)) return;
    if (!roomFor(el)) return noneFree(el, s);
    lentFrom(s, lentPosition(el, s), s.clock);
    s.lent = s.noneFree = false;
    const id = s.ms ? N.mediaCreate('', s.ms[MSS].id) : N.mediaCreate(s.currentSrc, null, localName(el), el.getAttribute('crossorigin'));
    if (typeof id === 'string') return sourceFailed(el, s, MEDIA_ERR_SRC_NOT_SUPPORTED, id);
    s.id = id;
    s.reviving = s.readyState > HAVE_NOTHING;
    s.seekSerial = -1;
    s.hadPlayer = s.reviving;
    s.pictures = false;
    s.heldAt = null;
    s.waits = 0;
    begin(el, s, s.lentAt);
  }
  // The new player of a video that had lent its own is as far as the old one.
  function revived(el, s, stt) {
    if (!stt.ended && (stt.seeking || stt.ready < s.readyState || awaitsFirstPicture(el, s, stt))) return false;
    s.reviving = s.clock = false;
    // (It was a moment behind; the page's clock does not go back.)
    s.floor = s.paused || s.seeking ? 0 : s.time;
    if (!s.seeking) s.seekSerial = stt.seekSerial;
    debug(`video has a decoder again after ${Math.round(performance.now() - s.lentSince)} ms`);
    return true;
  }
  const noBack = (s, t) => { if (s.floor && t < s.floor && t > s.floor - 1) return s.floor; s.floor = 0; return t; };
  function noneFree(el, s) {
    s.noneFree = true;
    s.starting = false;
    s.tries = Math.min(s.tries + 1, 6);
    // (On the screen it stands still, and says so.)
    if (s.seen && s.clock) lentFrom(s, lentPosition(el, s), false);
    if (!hasAttr(el, 'controls')) blockedVideos.add(el);
    syncUi(el, s);
    if (!s.retry) s.retry = setTimeout(() => { s.retry = 0; if (s.seen || s.near || isHeard(el, s) || s.readyState === HAVE_NOTHING) revive(el, s); }, 500 * s.tries);
  }
  // The page takes the pictures itself: as good as seen.
  N.mediaWatched = function (el) {
    const s = st(el);
    s.watched = true;
    if (s.lent) revive(el, s);
  };

  // Back in use after its player was released: load again where it stopped.
  function reloadReleased(el, s) {
    const t = s.releasedTime || 0;
    s.released = false;
    // (The page filled its MediaSource once, and has no reason to do it again.)
    if (s.ms) {
      const id = N.mediaCreate('', s.ms[MSS].id);
      if (typeof id === 'string') return sourceFailed(el, s, MEDIA_ERR_SRC_NOT_SUPPORTED, id);
      s.id = id;
      s.pictures = false;
      s.waits = 0;
      return begin(el, s, t);
    }
    loadAlgorithm(el);
    if (t > 0 && s.readyState === HAVE_NOTHING) s.defaultStart = t;
  }

  function loadAlgorithm(el) {
    const s = st(el);
    const wasState = s.networkState;
    abortLoad(el, s);
    rejectPlay(el, s, 'AbortError', 'The play() request was interrupted by a new load request.');
    if (wasState === NETWORK_LOADING || wasState === NETWORK_IDLE) fireQueued(el, 'abort');
    if (wasState !== NETWORK_EMPTY) {
      fireQueued(el, 'emptied');
      s.networkState = NETWORK_EMPTY;
      s.readyState = HAVE_NOTHING;
      if (!s.paused) s.paused = true;
      s.seeking = false;
      s.time = 0;
      if (!Number.isNaN(s.duration)) { s.duration = NaN; fireQueued(el, 'durationchange'); }
    }
    s.rate = s.defaultRate;
    s.error = null;
    s.autoplaying = true;
    s.ended = false;
    s.loadeddata = false;
    s.played = [];
    s.playStart = null;
    s.buffered = [];
    s.seekable = [];
    s.idleSent = false;
    s.pictures = false;
    s.heldAt = null;
    s.waits = 0;
    s.status = null;
    s.width = s.height = 0;
    selectResource(el, s);
  }

  function selectResource(el, s) {
    s.networkState = NETWORK_NO_SOURCE;
    s.selecting = true;
    const gen = s.gen;
    // Await a stable state.
    queueMicrotask(() => {
      if (s.gen !== gen) return;
      s.selecting = false;
      let mode = null;
      if (s.srcObject) mode = 'object';
      else if (hasAttr(el, 'src')) mode = 'attribute';
      else if (Array.from(el.children).some((c) => c.localName === 'source')) mode = 'children';
      if (!mode) { s.networkState = NETWORK_EMPTY; return; }
      s.networkState = NETWORK_LOADING;
      fireQueued(el, 'loadstart');
      if (mode === 'object') return startFetch(el, s, '', s.srcObject);
      if (mode === 'attribute') {
        const raw = el.getAttribute('src');
        const url = raw ? resolveURL(raw) : null;
        if (!url) return sourceFailed(el, s, MEDIA_ERR_SRC_NOT_SUPPORTED, 'MEDIA_ELEMENT_ERROR: Empty src attribute');
        return startFetch(el, s, url, null);
      }
      s.sources = Array.from(el.children).filter((c) => c.localName === 'source');
      s.srcIdx = 0;
      tryNextSource(el, s);
    });
  }

  // The one codec preference in <source> selection: a VP9 / AV1 (or
  // codec-less WebM) candidate is deferred for a later natively decoded
  // H.264 sibling. Keep it available if the preferred source fails to open.
  // Sources without a type keep document order.
  function preferLaterH264(s, type) {
    if (N.mediaSourceFamily(type) !== 'free') return false;
    for (let i = s.srcIdx; i < s.sources.length; i++) {
      const o = s.sources[i];
      const t = o.getAttribute('type');
      const m = o.getAttribute('media');
      const raw = o.getAttribute('src');
      if (!t || !raw || N.mediaSourceFamily(t) !== 'h264' || N.mediaCanPlayType(t) === '') continue;
      if (m && g.matchMedia && !g.matchMedia(m).matches) continue;
      return true;
    }
    return false;
  }

  function tryNextSource(el, s) {
    while (s.sources && (s.srcIdx < s.sources.length || s.fallbackSources.length)) {
      const fallback = s.srcIdx >= s.sources.length;
      const src = fallback ? s.fallbackSources.shift() : s.sources[s.srcIdx++];
      if (fallback && src.parentNode !== el) continue;
      const raw = src.getAttribute('src');
      const type = src.getAttribute('type');
      const media = src.getAttribute('media');
      if (raw === null || raw === '') { queue(el, () => fire(src, 'error')); continue; }
      if (type && N.mediaCanPlayType(type) === '') { queue(el, () => fire(src, 'error')); continue; }
      if (media && g.matchMedia && !g.matchMedia(media).matches) continue;
      if (!fallback && type && preferLaterH264(s, type)) { s.fallbackSources.push(src); continue; }
      const url = resolveURL(raw);
      if (!url) { queue(el, () => fire(src, 'error')); continue; }
      s.currentSource = src;
      return startFetch(el, s, url, null);
    }
    // Nothing playable: wait for more <source> children.
    s.networkState = NETWORK_NO_SOURCE;
    s.sources = null;
    rejectPlay(el, s, 'NotSupportedError', 'The element has no supported sources.');
  }

  // The graph owns the element's output for its lifetime, across load(),
  // source fallback and player replacement. Keep the player id private.
  function routeAudio(s) {
    const route = s.webAudio;
    if (s.id && route) N.waElementRoute(s.id, route.running, route.gain, route.monitorRate);
  }
  N.mediaAudioSource = function (element) {
    const s = st(element);
    if (s.webAudio) throw domError('This media element already has a source node.', 'InvalidStateError');
    const route = s.webAudio = { __proto__: null, running: false, gain: 0, monitorRate: 0 };
    // Taking over a playing element cuts its direct output immediately.
    routeAudio(s);
    return {
      __proto__: null,
      update(running, gain, monitorRate) {
        route.running = running;
        route.gain = gain;
        route.monitorRate = monitorRate;
        routeAudio(s);
      },
      samples(count) { return s.id ? N.waElementSamples(s.id, count) : null; },
    };
  };

  function startFetch(el, s, url, object) {
    s.currentSrc = url;
    const ms = object instanceof MediaSource ? object : (url && blobSources.get(url)) || null;
    if (ms) {
      if (ms[MSS].readyState !== 'closed') return sourceFailed(el, s, MEDIA_ERR_SRC_NOT_SUPPORTED, 'MediaSource already attached');
      s.ms = ms;
      // (The page fills it whether it plays or not.)
      if (hasAttr(el, 'autoplay') && !autoplayPermitted(el, s)) refuse(el, s);
      attachSource(ms, el);
      const id = N.mediaCreate('', ms[MSS].id);
      if (typeof id === 'string') return sourceFailed(el, s, MEDIA_ERR_SRC_NOT_SUPPORTED, id);
      s.id = id;
    } else {
      if (object) return sourceFailed(el, s, MEDIA_ERR_SRC_NOT_SUPPORTED, 'Unsupported srcObject');
      // preload=none: wait for play() (or a later load).
      const preload = (el.getAttribute('preload') || '').toLowerCase();
      // A video that asks to start by itself (`autoplay`) but may not loads
      // nothing (no decoder, no pictures) until it is tapped: the poster, if
      // any, is all it shows. A video that does not ask loads as `preload`
      // says, so pages and tests that watch its load and error events (or
      // its metadata) still see them.
      const blocked = localName(el) === 'video' && !autoplayPermitted(el, s) && hasAttr(el, 'autoplay');
      if (!s.forceLoad && (blocked || (preload === 'none' && !hasAttr(el, 'autoplay')))) {
        if (blocked) refuse(el, s);
        s.preloadNone = true;
        s.networkState = NETWORK_IDLE;
        fireQueued(el, 'suspend');
        return;
      }
      s.preloadNone = false;
      if (!roomFor(el)) { s.lent = true; lentFrom(s, 0, false); return noneFree(el, s); }
      const id = N.mediaCreate(url, null, localName(el), el.getAttribute('crossorigin'));
      if (typeof id === 'string') return sourceFailed(el, s, MEDIA_ERR_SRC_NOT_SUPPORTED, id);
      s.id = id;
    }
    debug(`load ${url || '(object)'} -> player ${s.id}`);
    begin(el, s, 0);
  }

  function begin(el, s, at) {
    // Route the new player before any path can start it.
    routeAudio(s);
    N.mediaVolume(s.id, s.volume, isMuted(el, s) ? 1 : 0);
    N.mediaRate(s.id, s.rate);
    if (at > 0) N.mediaSeek(s.id, at);
    // play() may have run before the resource was selected.
    if (!s.paused) { N.mediaPlay(s.id); s.playStart = s.time; }
    active.add(el);
    s.lastProgress = performance.now();
    wake();
  }

  function sourceFailed(el, s, code, message) {
    debug(`source failed (${code}): ${message}`);
    if (s.id) { N.mediaDestroy(s.id); s.id = 0; }
    active.delete(el);
    if (s.sources) {
      const src = s.currentSource;
      if (src) queue(el, () => fire(src, 'error'));
      return tryNextSource(el, s);
    }
    s.error = mediaError(code, message);
    s.networkState = NETWORK_NO_SOURCE;
    fireQueued(el, 'error');
    rejectPlay(el, s, 'NotSupportedError', 'Failed to load because no supported source was found.');
  }

  // ------------------------------------------------------------------ seek
  function seek(el, s, t) {
    if (s.readyState === HAVE_NOTHING) { s.defaultStart = t; return; }
    t = Number(t);
    if (!Number.isFinite(t)) t = 0;
    const d = s.ms ? s.ms[MSS].duration : s.duration;
    if (Number.isFinite(d) && t > d) t = d;
    if (t < 0) t = 0;
    if (s.lent) {
      lentFrom(s, t, s.clock);
      s.ended = false;
      queue(el, () => { fire(el, 'seeking'); fire(el, 'timeupdate'); fire(el, 'seeked'); });
      return;
    }
    if (s.reviving) lentFrom(s, t, false);
    s.floor = 0;
    recordPlayed(s);
    s.seeking = true;
    s.ended = false;
    s.seekTarget = t;
    s.time = t;
    if (!s.paused) s.playStart = t;
    if (s.id) N.mediaSeek(s.id, t);
    fireQueued(el, 'seeking');
    wake();
  }

  // -------------------------------------------------------- autoplay policy
  // Video does not start by itself: without a tap (the element's own, or the
  // page's transient activation around the call) play() is refused and the
  // `autoplay` attribute is ignored, unless the site is allowed to autoplay.
  function mayStartVideo(el, s) {
    if (localName(el) !== 'video' || s.userGranted || N.mediaAutoplayAllowed()) return true;
    return N.hasTransientActivation();
  }
  const autoplayPermitted = (el, s) => localName(el) !== 'video' || s.userGranted || N.mediaAutoplayAllowed();
  // The page wanted it to start: our play button says that it waits for a tap.
  function refuse(el, s) {
    s.blockedPlay = s.asked = true;
    if (localName(el) === 'video') blockedVideos.add(el);
    syncUi(el, s);
  }
  function allowedToPlay(el, s) {
    if (!mayStartVideo(el, s)) { refuse(el, s); return false; }
    if (isMuted(el, s) || s.volume === 0) return true;
    if (N.mediaAutoplayEnv()) return true;
    return N.hasStickyActivation();
  }

  // ------------------------------------------- a video left without a way on
  // A video the user started, or the page once wanted to, can be paused by the
  // page (out of sight, behind a dialog) and never started again. In view and
  // still for a moment it gets our play button too, if the page
  // lets it do without controls and shows none of its own there. Not one that
  // was paused with a press: who did that had something to press. Nor one that
  // a script moves through, picture by picture.
  const STILL_MS = 400, PRESS_MS = 400;
  let pressAt = -Infinity;
  for (const type of ['pointerdown', 'pointerup', 'click', 'keydown']) g.addEventListener(type, (e) => { if (e.isTrusted) pressAt = performance.now(); }, true);
  const inViewNow = new Set();
  // The browser took away what the page had over itself, and the page may go
  // on as if it were there: it asks for none of its videos.
  let leftAlone = false;
  const inViewOf = g.IntersectionObserver && new g.IntersectionObserver((list) => {
    for (const { target, isIntersecting, intersectionRatio } of list) {
      const s = st(target), inView = isIntersecting && intersectionRatio >= 0.5;
      if (s.seen !== isIntersecting) { s.lastSeen = performance.now(); s.seen = isIntersecting; if (isIntersecting) revive(target, s); }
      if (s.inView === inView) continue;
      s.inView = inView;
      if (inView) { inViewNow.add(target); offerSoon(target, s); } else { inViewNow.delete(target); withdraw(target, s); }
    }
    giveBack();
  }, { threshold: [0, 0.5] });
  const nearNow = new Set();
  const nearOf = inViewOf && N.mediaVideoLimit() ? new g.IntersectionObserver((list) => {
    for (const { target, isIntersecting } of list) {
      st(target).near = isIntersecting;
      if (isIntersecting) nearNow.add(target); else nearNow.delete(target);
    }
    giveBack();
  }, { rootMargin: NEAR }) : null;
  // What went out of view leaves room. (Those on the screen come first.)
  function giveBack() {
    const lent = Array.from(nearNow).filter((v) => st(v).lent);
    for (const seen of [true, false]) for (const v of lent) if (st(v).seen === seen) revive(v, st(v));
  }
  // A page nobody sees leaves its decoders to the others.
  g.document.addEventListener('visibilitychange', () => {
    if (!N.mediaVideoLimit()) return;
    if (N.mediaPageHidden()) { for (const v of [...active]) if (localName(v) === 'video' && st(v).id && lends(v, st(v))) lend(v, st(v)); }
    else giveBack();
  });
  const observe = inViewOf && inViewOf.observe.bind(inViewOf), unobserve = inViewOf && inViewOf.unobserve.bind(inViewOf);
  const observeNear = nearOf && nearOf.observe.bind(nearOf), unobserveNear = nearOf && nearOf.unobserve.bind(nearOf);
  function watch(el) {
    if (!observe || localName(el) !== 'video') return;
    observe(el);
    if (observeNear) observeNear(el);
  }
  function withdraw(el, s) {
    if (s.offerTimer) { clearTimeout(s.offerTimer); s.offerTimer = 0; }
    if (s.offer) { s.offer = false; syncUi(el, s); }
  }
  function offerSoon(el, s) {
    if (s.offerTimer || localName(el) !== 'video') return;
    s.offerTimer = setTimeout(() => { s.offerTimer = 0; offer(el, s); }, STILL_MS);
  }
  const waits = (el, s) => s.paused && !s.ended && !s.error && !s.userPaused && s.sought < 3 && !hasAttr(el, 'controls');
  const rectOf = Function.prototype.call.bind(g.Element.prototype.getBoundingClientRect);
  const hitIn = (root, x, y) => (root.nodeType === 9 ? g.Document : g.ShadowRoot).prototype.elementFromPoint.call(root, x, y);
  function ownButtonAt(el, x, y) {
    let hit = hitIn(el.ownerDocument, x, y);
    while (hit && hit !== el && hit.shadowRoot) {
      const inner = hitIn(hit.shadowRoot, x, y);
      if (!inner || inner === hit) break;
      hit = inner;
    }
    const button = hit && hit !== el && hit.closest('button, input, [role=button]');
    return !!button && !button.contains(el);
  }
  function offer(el, s, tries = 0) {
    if (!s.inView || !el.isConnected || !waits(el, s) || N.mediaAutoplayAllowed()) return withdraw(el, s);
    if (!s.asked && !leftAlone && !hasAttr(el, 'autoplay')) return;
    if (s.blockedPlay && !s.userGranted) return;
    const r = rectOf(el), x = r.left + r.width / 2, y = r.top + r.height / 2;
    if (!s.offer) {
      if (ownButtonAt(el, x, y)) return;
      s.offer = true;
      blockedVideos.add(el);
      syncUi(el, s);
    } else if (N.mediaButtonHit(el, x, y)) return;
    // (A busy page takes a while to be painted.)
    else if (!N.mediaButtonDrawn(el)) tries = Math.min(tries, 1);
    // (What the page paints there says it all: a play sign that lets the
    // press through is seen once ours is under it.)
    else if (tries > 2) return withdraw(el, s);
    if (x >= 0 && y >= 0 && x < g.innerWidth && y < g.innerHeight) s.offerTimer = setTimeout(() => { s.offerTimer = 0; offer(el, s, tries + 1); }, tries ? 100 : 50);
  }

  // ------------------------------------------------------------ properties
  for (const k of ['paused', 'ended', 'duration', 'currentTime', 'volume', 'muted', 'playbackRate', 'defaultPlaybackRate', 'readyState', 'networkState', 'seeking', 'error', 'buffered', 'played', 'seekable', 'currentSrc', 'srcObject', 'defaultMuted', 'preservesPitch']) delete ME.prototype[k];
  acc(ME, 'networkState', function () { return st(this).networkState; });
  acc(ME, 'readyState', function () { return st(this).readyState; });
  acc(ME, 'paused', function () { return st(this).paused; });
  acc(ME, 'ended', function () { const s = st(this); return s.ended && !hasAttr(this, 'loop'); });
  acc(ME, 'seeking', function () { return st(this).seeking; });
  acc(ME, 'error', function () { return st(this).error; });
  acc(ME, 'currentSrc', function () { return st(this).currentSrc; });
  acc(ME, 'duration', function () { const s = st(this); if (s.readyState === HAVE_NOTHING) return NaN; return s.ms ? s.ms[MSS].duration : s.duration; });
  acc(ME, 'currentTime', function () {
    const s = st(this);
    if ((s.lent || s.reviving) && !s.seeking && s.readyState > HAVE_NOTHING) return s.time = lentPosition(this, s);
    if (s.seeking || !s.id) return s.readyState === HAVE_NOTHING ? s.defaultStart : s.time;
    if (!s.paused && !s.ended) { const t = N.mediaTime(s.id); if (typeof t === 'number' && !Number.isNaN(t)) s.time = noBack(s, t); }
    return s.time;
  }, function (v) { const s = st(this); if (s.paused) s.sought++; seek(this, s, +v); });
  acc(ME, 'volume', function () { return st(this).volume; }, function (v) {
    v = +v;
    if (!Number.isFinite(v)) throw new TypeError("Failed to set the 'volume' property on 'HTMLMediaElement': The provided double value is non-finite.");
    if (!(v >= 0 && v <= 1)) throw domError(`The volume provided (${v}) is outside the range [0, 1].`, 'IndexSizeError');
    const s = st(this);
    if (s.volume === v) return;
    s.volume = v;
    if (s.id) N.mediaVolume(s.id, v, isMuted(this, s) ? 1 : 0);
    else if (s.lent && isHeard(this, s)) revive(this, s);
    fireQueued(this, 'volumechange');
    wake();
  });
  acc(ME, 'muted', function () { return isMuted(this, st(this)); }, function (v) {
    const s = st(this);
    v = !!v;
    if (isMuted(this, s) === v) { s.muted = v; return; }
    s.muted = v;
    if (s.id) N.mediaVolume(s.id, s.volume, v ? 1 : 0);
    else if (s.lent && isHeard(this, s)) revive(this, s);
    fireQueued(this, 'volumechange');
    wake();
  });
  acc(ME, 'defaultMuted', function () { return hasAttr(this, 'muted'); }, function (v) { this.toggleAttribute('muted', !!v); });
  acc(ME, 'playbackRate', function () { return st(this).rate; }, function (v) {
    v = +v;
    if (!Number.isFinite(v)) throw new TypeError("Failed to set the 'playbackRate' property on 'HTMLMediaElement': The provided double value is non-finite.");
    if (v !== 0 && (Math.abs(v) < 0.0625 || Math.abs(v) > 16)) throw domError(`The provided playback rate (${v}) is not in the supported playback range.`, 'NotSupportedError');
    const s = st(this);
    if (s.rate === v) return;
    if (s.lent || s.reviving) lentFrom(s, lentPosition(this, s), s.clock);
    s.rate = v;
    if (s.id) N.mediaRate(s.id, v > 0 ? v : 1);
    fireQueued(this, 'ratechange');
  });
  acc(ME, 'defaultPlaybackRate', function () { return st(this).defaultRate; }, function (v) {
    v = +v;
    const s = st(this);
    if (s.defaultRate === v) return;
    s.defaultRate = v;
    fireQueued(this, 'ratechange');
  });
  acc(ME, 'preservesPitch', function () { const s = st(this); return s.preservesPitch !== false; }, function (v) { st(this).preservesPitch = !!v; });
  acc(ME, 'buffered', function () {
    const s = st(this);
    if (s.ms) return timeRanges(s.ms[MSS].info().buffered);
    if (s.id) { const x = N.mediaStatus(s.id); if (x) s.buffered = x.buffered; }
    return timeRanges(s.buffered);
  });
  acc(ME, 'seekable', function () {
    const s = st(this);
    if (s.readyState === HAVE_NOTHING) return timeRanges([]);
    if (s.ms) {
      const m = s.ms[MSS];
      if (Number.isFinite(m.duration)) return timeRanges([[0, m.duration]]);
      if (m.duration === Infinity) {
        if (m.liveRange) return timeRanges([m.liveRange]);
        const b = m.info().buffered;
        return timeRanges(b.length ? [[0, b[b.length - 1][1]]] : []);
      }
      return timeRanges([]);
    }
    return timeRanges(s.seekable);
  });
  acc(ME, 'played', function () {
    const s = st(this);
    const list = s.played.slice();
    if (s.playStart !== null && s.time > s.playStart) list.push([s.playStart, s.time]);
    return timeRanges(list);
  });
  acc(ME, 'srcObject', function () { return st(this).srcObject || null; }, function (v) { const s = st(this); s.srcObject = v || null; loadAlgorithm(this); });
  method(ME, 'canPlayType', function (type) { return N.mediaCanPlayType(String(type)); });
  // A script's own `load()` fetches even with `preload=none` (pages wait for
  // `canplay` after calling it); only the automatic loads stay suspended.
  method(ME, 'load', function () { const s = st(this); s.forceLoad = this.localName === 'video' && autoplayPermitted(this, s); loadAlgorithm(this); });
  method(ME, 'play', function () {
    const el = this;
    const s = st(el);
    debug(`play() id=${s.id} paused=${s.paused} ready=${s.readyState} net=${s.networkState} muted=${isMuted(el, s)} active=${!!(g.navigator.userActivation && g.navigator.userActivation.hasBeenActive)}`);
    if (!allowedToPlay(el, s)) {
      debug('play() rejected: NotAllowedError');
      return Promise.reject(domError("play() failed because the user didn't interact with the document first.", 'NotAllowedError'));
    }
    if (s.error && s.error.code === MEDIA_ERR_SRC_NOT_SUPPORTED) {
      return Promise.reject(domError('The element has no supported sources.', 'NotSupportedError'));
    }
    s.asked = true;
    s.blockedPlay = s.userPaused = false;
    s.sought = 0;
    withdraw(el, s);
    const p = new Promise((resolve, reject) => s.pending.push({ resolve, reject }));
    if (s.lent) revive(el, s);
    if (s.released) reloadReleased(el, s);
    else if (s.networkState === NETWORK_EMPTY) loadAlgorithm(el);
    else if (s.preloadNone && !s.id) { s.forceLoad = true; const url = s.currentSrc; s.networkState = NETWORK_LOADING; startFetch(el, s, url, null); }
    if (s.ended && s.playbackRate !== -1) { seek(el, s, 0); }
    s.autoplaying = false;
    s.autoStarted = !N.hasTransientActivation();
    if (s.paused) {
      s.paused = false;
      s.ended = false;
      fireQueued(el, 'play');
      if (s.readyState <= HAVE_CURRENT_DATA) { s.waiting = true; fireQueued(el, 'waiting'); }
      else notifyPlaying(el, s);
      startPlayer(s);
    } else if (s.readyState >= HAVE_FUTURE_DATA) {
      resolvePlay(el, s);
    }
    wake();
    return p;
  });
  method(ME, 'pause', function () {
    const el = this;
    const s = st(el);
    if (s.networkState === NETWORK_EMPTY) loadAlgorithm(el);
    s.autoplaying = false;
    s.autoStarted = false;
    s.parked = false;
    if (!s.paused) {
      if (s.lent || s.reviving) {
        lentFrom(s, lentPosition(el, s), false);
        if (s.id) { N.mediaPause(s.id); if (!s.seeking) N.mediaSeek(s.id, s.time); }
      } else if (s.id) { N.mediaPause(s.id); const t = N.mediaTime(s.id); if (typeof t === 'number') s.time = t; }
      recordPlayed(s);
      s.paused = true;
      s.userPaused = performance.now() - pressAt < PRESS_MS;
      if (s.inView) offerSoon(el, s);
      queue(el, () => { fire(el, 'timeupdate'); fire(el, 'pause'); });
      rejectPlay(el, s, 'AbortError', 'The play() request was interrupted by a call to pause().');
      wake();
    }
  });
  method(ME, 'fastSeek', function (t) { seek(this, st(this), +t); });
  if (g.HTMLVideoElement) {
    const V = g.HTMLVideoElement;
    acc(V, 'videoWidth', function () { const s = st(this); return s.readyState >= HAVE_METADATA ? s.width : 0; });
    acc(V, 'videoHeight', function () { const s = st(this); return s.readyState >= HAVE_METADATA ? s.height : 0; });
    const onFrame = V.prototype.requestVideoFrameCallback;
    if (onFrame) method(V, 'requestVideoFrameCallback', function (cb) { const id = onFrame.call(this, cb); N.mediaWatched(this); return id; });
    method(V, 'getVideoPlaybackQuality', function () {
      const s = st(this);
      // Pictures the player put on screen and skipped as late (not an estimate
      // from the clock: it follows what the decoder and renderer really did).
      if (s.id && s.status && s.status.hasVideo) {
        const now = N.mediaVideoStats(s.id), shown = s.shown + now[0], dropped = s.dropped + now[1];
        return { creationTime: performance.now(), droppedVideoFrames: dropped, totalVideoFrames: shown + dropped, corruptedVideoFrames: 0 };
      }
      if (s.lent && s.shown) return { creationTime: performance.now(), droppedVideoFrames: s.dropped, totalVideoFrames: s.shown + s.dropped, corruptedVideoFrames: 0 };
      const frames = Math.floor((s.time || 0) * 30);
      return { creationTime: performance.now(), droppedVideoFrames: 0, totalVideoFrames: frames, corruptedVideoFrames: 0 };
    });
  }

  // `src` changes, <source> insertion and removal from the document reach
  // us through the native mutation hook.
  N.mediaSetMutationHook(function (el, what) {
    if (what === 'alone' || what === 'not alone') {
      leftAlone = what === 'alone';
      for (const v of inViewNow) if (leftAlone) offerSoon(v, st(v)); else if (!st(v).asked) withdraw(v, st(v));
      return;
    }
    // A media element of another realm of the agent (moved into one of this
    // realm's documents) keeps its state, and its media element algorithms,
    // in its own realm.
    if (N.realmGlobalOf(el) !== g) return;
    // <track> elements: the text track processing model (js/html.js).
    if (what === 'tracksrc' || what === 'trackinserted' || what === 'trackremoved') {
      if (N.trackMutation) N.trackMutation(el, what);
      return;
    }
    const s = st(el);
    if (what === 'src') {
      if (hasAttr(el, 'src') || s.networkState !== NETWORK_EMPTY) loadAlgorithm(el);
    } else if (what === 'source') {
      if (s.networkState === NETWORK_EMPTY) loadAlgorithm(el);
      // Children inserted before the selection microtask runs are already
      // in its snapshot. Starting a second fetch here also duplicates errors.
      else if (s.networkState === NETWORK_NO_SOURCE && !s.selecting && !s.id && !s.ms) {
        s.sources = Array.from(el.children).filter((c) => c.localName === 'source');
        s.fallbackSources = [];
        s.networkState = NETWORK_LOADING;
        tryNextSource(el, s);
      }
    } else if (what === 'inserted') {
      watch(el);
      if (s.released && el.isConnected) {
        reloadReleased(el, s);
      } else if (s.networkState === NETWORK_EMPTY && (hasAttr(el, 'src') || el.querySelector('source'))) loadAlgorithm(el);
    } else if (what === 'removed') {
      queueMicrotask(() => {
        if (el.isConnected) return;
        if (unobserve && localName(el) === 'video') { unobserve(el); if (unobserveNear) unobserveNear(el); nearNow.delete(el); inViewNow.delete(el); s.inView = s.seen = s.near = false; withdraw(el, s); }
        if (!s.paused) el.pause();
        // A detached element keeps its player, and with it a platform
        // decoder (a scarce resource on phones), until it is collected, which
        // we cannot observe: release the player when it stays detached.
        if (s.id && !s.releaseTimer) {
          s.releaseTimer = setTimeout(() => {
            s.releaseTimer = 0;
            if (!el.isConnected) releaseDetached(el, s);
          }, DETACHED_RELEASE_MS);
        }
      });
    }
  });
  // Elements created by the parser.
  const scan = () => { for (const el of document.querySelectorAll('audio, video')) { const s = st(el); if (s.networkState === NETWORK_EMPTY && (hasAttr(el, 'src') || el.querySelector('source'))) loadAlgorithm(el); } };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', scan); else queueMicrotask(scan);

  // ============================================================ MSE
  const MSS = Symbol('mediaSource');
  const SBS = Symbol('sourceBuffer');
  const blobSources = new Map();

  class SourceBufferList extends EventTarget {
    constructor() { super(); ILLEGAL(); }
    get length() { return this[SBS].length; }
    [Symbol.iterator]() { return this[SBS][Symbol.iterator](); }
  }
  tag(SourceBufferList, 'SourceBufferList');
  N.installHandlers(SourceBufferList.prototype, ['addsourcebuffer', 'removesourcebuffer']);
  function newList() {
    const arr = [];
    const l = Object.create(SourceBufferList.prototype);
    Object.defineProperty(l, SBS, { value: arr });
    return new Proxy(l, {
      get(t, k) { if (isDigits(k)) return arr[+k]; return Reflect.get(t, k, t); },
      has(t, k) { if (isDigits(k)) return +k < arr.length; return Reflect.has(t, k); },
    });
  }

  class MediaSource extends EventTarget {
    constructor() {
      super();
      const m = {
        id: N.msCreate(), readyState: 'closed', duration: NaN, el: null, liveRange: null,
        buffers: newList(), active: newList(),
        info() { return N.msInfo(this.id) || { buffered: [], highest: 0 }; },
      };
      Object.defineProperty(this, MSS, { value: m });
    }
    static isTypeSupported(type) { return N.msIsTypeSupported(String(type)); }
    static get canConstructInDedicatedWorker() { return false; }
    get sourceBuffers() { return this[MSS].buffers; }
    get activeSourceBuffers() { return this[MSS].active; }
    get readyState() { return this[MSS].readyState; }
    get duration() { return this[MSS].readyState === 'closed' ? NaN : this[MSS].duration; }
    set duration(v) {
      v = +v;
      if (Number.isNaN(v) || v < 0) throw new TypeError(`Failed to set the 'duration' property on 'MediaSource': The value provided (${v}) is negative or NaN.`);
      const m = this[MSS];
      if (m.readyState !== 'open') throw domError("Failed to set the 'duration' property on 'MediaSource': The MediaSource's readyState is not 'open'.", 'InvalidStateError');
      if (m.buffers[SBS].some((b) => b[SBS].updating)) throw domError("Failed to set the 'duration' property on 'MediaSource': The 'updating' attribute is true on one or more of this MediaSource's SourceBuffers.", 'InvalidStateError');
      durationChange(this, v);
    }
    addSourceBuffer(type) {
      type = String(type);
      const m = this[MSS];
      if (type === '') throw new TypeError("Failed to execute 'addSourceBuffer' on 'MediaSource': The type provided is empty.");
      if (!MediaSource.isTypeSupported(type)) throw domError(`Failed to execute 'addSourceBuffer' on 'MediaSource': The type provided ('${type}') is unsupported.`, 'NotSupportedError');
      if (m.readyState !== 'open') throw domError("Failed to execute 'addSourceBuffer' on 'MediaSource': The MediaSource's readyState is not 'open'.", 'InvalidStateError');
      const idx = N.msAddSourceBuffer(m.id, type);
      if (idx === null) throw domError(`Failed to execute 'addSourceBuffer' on 'MediaSource': The type provided ('${type}') is unsupported.`, 'NotSupportedError');
      const sb = Object.create(SourceBuffer.prototype);
      Object.defineProperty(sb, SBS, { value: { ms: this, idx, updating: false, mode: /audio\/(mpeg|aac)/.test(type) ? 'sequence' : 'segments', timestampOffset: 0, appendWindowStart: 0, appendWindowEnd: Infinity, type, removed: false, generateTimestamps: /audio\/(mpeg|aac)/.test(type), pendingAbort: null } });
      m.buffers[SBS].push(sb);
      debug(`addSourceBuffer(${type}) -> ${idx}`);
      queueTask(() => m.buffers.dispatchEvent(new Event('addsourcebuffer')));
      return sb;
    }
    removeSourceBuffer(sb) {
      const m = this[MSS];
      const i = m.buffers[SBS].indexOf(sb);
      if (i < 0) throw domError("Failed to execute 'removeSourceBuffer' on 'MediaSource': The SourceBuffer provided is not contained in this MediaSource.", 'NotFoundError');
      const b = sb[SBS];
      if (b.updating) { b.updating = false; queueTask(() => { sb.dispatchEvent(new Event('abort')); sb.dispatchEvent(new Event('updateend')); }); }
      N.msRemoveSourceBuffer(m.id, b.idx);
      b.removed = true;
      m.buffers[SBS].splice(i, 1);
      const j = m.active[SBS].indexOf(sb);
      if (j >= 0) { m.active[SBS].splice(j, 1); queueTask(() => m.active.dispatchEvent(new Event('removesourcebuffer'))); }
      queueTask(() => m.buffers.dispatchEvent(new Event('removesourcebuffer')));
    }
    endOfStream(error) {
      const m = this[MSS];
      if (m.readyState !== 'open') throw domError("Failed to execute 'endOfStream' on 'MediaSource': The MediaSource's readyState is not 'open'.", 'InvalidStateError');
      if (m.buffers[SBS].some((b) => b[SBS].updating)) throw domError("Failed to execute 'endOfStream' on 'MediaSource': The 'updating' attribute is true on one or more of this MediaSource's SourceBuffers.", 'InvalidStateError');
      endOfStream(this, error);
    }
    setLiveSeekableRange(start, end) {
      const m = this[MSS];
      if (m.readyState !== 'open') throw domError("Failed to execute 'setLiveSeekableRange' on 'MediaSource': The MediaSource's readyState is not 'open'.", 'InvalidStateError');
      if (start < 0 || start > end) throw new TypeError("Failed to execute 'setLiveSeekableRange' on 'MediaSource': The start provided is outside the range.");
      m.liveRange = [+start, +end];
    }
    clearLiveSeekableRange() {
      const m = this[MSS];
      if (m.readyState !== 'open') throw domError("Failed to execute 'clearLiveSeekableRange' on 'MediaSource': The MediaSource's readyState is not 'open'.", 'InvalidStateError');
      m.liveRange = null;
    }
  }
  tag(MediaSource, 'MediaSource');
  N.installHandlers(MediaSource.prototype, ['sourceopen', 'sourceended', 'sourceclose']);

  const queueTask = (fn) => setTimeout(fn, 0);

  function durationChange(ms, v) {
    const m = ms[MSS];
    if (m.duration === v) return;
    const highest = m.info().highest;
    if (v < highest) throw domError("Failed to set the 'duration' property on 'MediaSource': The value provided is less than the highest presentation timestamp of buffered data.", 'InvalidStateError');
    m.duration = v;
    N.msSet(m.id, 'duration', v);
    const el = m.el;
    if (el) {
      const s = st(el);
      if (s.readyState >= HAVE_METADATA) { s.duration = v; fireQueued(el, 'durationchange'); }
    }
  }

  function endOfStream(ms, error) {
    const m = ms[MSS];
    m.readyState = 'ended';
    queueTask(() => ms.dispatchEvent(new Event('sourceended')));
    if (error === undefined || error === null || error === '') {
      const h = m.info().highest;
      if (h > 0 && (!(m.duration === h))) { const d = m.duration; m.duration = h; N.msSet(m.id, 'duration', h); if (m.el && d !== h) fireQueued(m.el, 'durationchange'); }
      N.msSet(m.id, 'ended', 1);
    } else if (m.el) {
      const el = m.el;
      const s = st(el);
      const code = error === 'network' ? MEDIA_ERR_NETWORK : MEDIA_ERR_DECODE;
      if (s.readyState === HAVE_NOTHING) sourceFailed(el, s, MEDIA_ERR_SRC_NOT_SUPPORTED, `MediaSource endOfStream('${error}')`);
      else { s.error = mediaError(code, `MediaSource endOfStream('${error}')`); fireQueued(el, 'error'); }
    }
  }

  function attachSource(ms, el) {
    const m = ms[MSS];
    m.el = el;
    m.readyState = 'open';
    N.msSet(m.id, 'ended', 0);
    queueTask(() => ms.dispatchEvent(new Event('sourceopen')));
  }

  function detachSource(ms) {
    const m = ms[MSS];
    m.readyState = 'closed';
    m.duration = NaN;
    m.el = null;
    for (const sb of m.buffers[SBS].slice()) { N.msRemoveSourceBuffer(m.id, sb[SBS].idx); sb[SBS].removed = true; }
    m.buffers[SBS].length = 0;
    m.active[SBS].length = 0;
    queueTask(() => { ms.dispatchEvent(new Event('sourceclose')); });
  }

  class SourceBuffer extends EventTarget {
    constructor() { super(); ILLEGAL(); }
    get mode() { return this[SBS].mode; }
    set mode(v) {
      const b = this[SBS];
      if (v !== 'segments' && v !== 'sequence') throw new TypeError(`Failed to set the 'mode' property on 'SourceBuffer': The provided value '${v}' is not a valid enum value of type AppendMode.`);
      checkUsable(this, 'mode', true);
      if (b.generateTimestamps && v === 'segments') throw new TypeError("Failed to set the 'mode' property on 'SourceBuffer': The mode value provided (segments) is invalid for a byte stream format that uses generated timestamps.");
      if (N.sbParsing(b.ms[MSS].id, b.idx)) throw domError("Failed to set the 'mode' property on 'SourceBuffer': The SourceBuffer is in the middle of parsing a media segment.", 'InvalidStateError');
      b.mode = v;
      N.sbSet(b.ms[MSS].id, b.idx, 'mode', v === 'sequence' ? 1 : 0);
    }
    get updating() { return this[SBS].updating; }
    get buffered() {
      const b = this[SBS];
      if (b.removed) throw domError("Failed to read the 'buffered' property from 'SourceBuffer': This SourceBuffer has been removed from the parent media source.", 'InvalidStateError');
      return timeRanges(N.sbBuffered(b.ms[MSS].id, b.idx));
    }
    get timestampOffset() { return this[SBS].timestampOffset; }
    set timestampOffset(v) {
      const b = this[SBS];
      checkUsable(this, 'timestampOffset', true);
      if (N.sbParsing(b.ms[MSS].id, b.idx)) throw domError("Failed to set the 'timestampOffset' property on 'SourceBuffer': The SourceBuffer is in the middle of parsing a media segment.", 'InvalidStateError');
      b.timestampOffset = +v;
      N.sbSet(b.ms[MSS].id, b.idx, 'timestampOffset', +v);
    }
    get appendWindowStart() { return this[SBS].appendWindowStart; }
    set appendWindowStart(v) {
      const b = this[SBS];
      checkUsable(this, 'appendWindowStart', false);
      v = +v;
      if (v < 0 || v >= b.appendWindowEnd) throw new TypeError(`Failed to set the 'appendWindowStart' property on 'SourceBuffer': The value provided (${v}) is outside the range [0, ${b.appendWindowEnd}).`);
      b.appendWindowStart = v;
      N.sbSet(b.ms[MSS].id, b.idx, 'appendWindow', b.appendWindowStart, b.appendWindowEnd);
    }
    get appendWindowEnd() { return this[SBS].appendWindowEnd; }
    set appendWindowEnd(v) {
      const b = this[SBS];
      checkUsable(this, 'appendWindowEnd', false);
      v = +v;
      if (Number.isNaN(v)) throw new TypeError("Failed to set the 'appendWindowEnd' property on 'SourceBuffer': The value provided is NaN.");
      if (v <= b.appendWindowStart) throw new TypeError(`Failed to set the 'appendWindowEnd' property on 'SourceBuffer': The value provided (${v}) is less than or equal to the start (${b.appendWindowStart}).`);
      b.appendWindowEnd = v;
      N.sbSet(b.ms[MSS].id, b.idx, 'appendWindow', b.appendWindowStart, v === Infinity ? NaN : v);
    }
    get audioTracks() { return this[SBS].audioTracks || (this[SBS].audioTracks = []); }
    get videoTracks() { return this[SBS].videoTracks || (this[SBS].videoTracks = []); }
    get textTracks() { return []; }
    appendBuffer(data) {
      const sb = this;
      const b = sb[SBS];
      if (!N.isArrayBuffer(data) && !ArrayBuffer.isView(data) && !(typeof SharedArrayBuffer !== 'undefined' && data instanceof SharedArrayBuffer)) throw new TypeError("Failed to execute 'appendBuffer' on 'SourceBuffer': The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.");
      checkUsable(sb, 'appendBuffer', true, 'Failed to execute');
      const m = b.ms[MSS];
      if (m.readyState === 'ended') { m.readyState = 'open'; N.msSet(m.id, 'ended', 0); queueTask(() => b.ms.dispatchEvent(new Event('sourceopen'))); }
      const r = N.sbAppend(m.id, b.idx, data);
      debug(`appendBuffer sb=${b.idx} bytes=${data.byteLength} err=${r.error || ''} quota=${!!r.quota} inits=${r.inits ? r.inits.length : 0}`);
      if (r.quota) throw domError("Failed to execute 'appendBuffer' on 'SourceBuffer': The SourceBuffer is full, and cannot free space to append additional buffers.", 'QuotaExceededError');
      b.updating = true;
      queueTask(() => {
        if (b.removed) return;
        sb.dispatchEvent(new Event('updatestart'));
        if (r.error) {
          debug(`append error: ${r.error}`);
          N.sbAbort(m.id, b.idx);
          b.updating = false;
          sb.dispatchEvent(new Event('error'));
          sb.dispatchEvent(new Event('updateend'));
          if (m.readyState === 'open') endOfStream(b.ms, 'decode');
          return;
        }
        for (const init of r.inits) initSegmentReceived(sb, init);
        b.timestampOffset = r.timestampOffset;
        b.updating = false;
        sb.dispatchEvent(new Event('update'));
        sb.dispatchEvent(new Event('updateend'));
        if (m.el) wake();
      });
    }
    abort() {
      const b = this[SBS];
      const m = b.ms[MSS];
      if (b.removed || !m.buffers[SBS].includes(this)) throw domError("Failed to execute 'abort' on 'SourceBuffer': This SourceBuffer has been removed from the parent media source.", 'InvalidStateError');
      if (m.readyState !== 'open') throw domError("Failed to execute 'abort' on 'SourceBuffer': The MediaSource's readyState is not 'open'.", 'InvalidStateError');
      if (b.removing) throw domError("Failed to execute 'abort' on 'SourceBuffer': removal is in progress.", 'InvalidStateError');
      if (b.updating) {
        // The append already ran; report it aborted.
        b.updating = false;
        const sb = this;
        queueTask(() => { sb.dispatchEvent(new Event('abort')); sb.dispatchEvent(new Event('updateend')); });
      }
      N.sbAbort(m.id, b.idx);
      b.appendWindowStart = 0;
      b.appendWindowEnd = Infinity;
      N.sbSet(m.id, b.idx, 'appendWindow', 0, NaN);
    }
    changeType(type) {
      const b = this[SBS];
      type = String(type);
      if (type === '') throw new TypeError("Failed to execute 'changeType' on 'SourceBuffer': The type provided is empty.");
      checkUsable(this, 'changeType', true, 'Failed to execute');
      if (!MediaSource.isTypeSupported(type)) throw domError(`Failed to execute 'changeType' on 'SourceBuffer': The type provided ('${type}') is not supported.`, 'NotSupportedError');
      N.sbChangeType(b.ms[MSS].id, b.idx, type);
      b.type = type;
      b.generateTimestamps = /audio\/(mpeg|aac)/.test(type);
      if (b.generateTimestamps) { b.mode = 'sequence'; N.sbSet(b.ms[MSS].id, b.idx, 'mode', 1); }
    }
    remove(start, end) {
      const sb = this;
      const b = sb[SBS];
      checkUsable(sb, 'remove', true, 'Failed to execute');
      const m = b.ms[MSS];
      start = +start; end = +end;
      if (Number.isNaN(m.duration) || start < 0 || start > m.duration) throw new TypeError(`Failed to execute 'remove' on 'SourceBuffer': The start provided (${start}) is outside the range (0, ${m.duration}).`);
      if (!(end > start) || Number.isNaN(end)) throw new TypeError(`Failed to execute 'remove' on 'SourceBuffer': The end value provided (${end}) must be greater than the start value provided (${start}).`);
      if (m.readyState === 'ended') { m.readyState = 'open'; N.msSet(m.id, 'ended', 0); queueTask(() => b.ms.dispatchEvent(new Event('sourceopen'))); }
      b.updating = true;
      b.removing = true;
      queueTask(() => {
        if (b.removed) return;
        sb.dispatchEvent(new Event('updatestart'));
        N.sbRemove(m.id, b.idx, start, end);
        b.updating = false;
        b.removing = false;
        sb.dispatchEvent(new Event('update'));
        sb.dispatchEvent(new Event('updateend'));
      });
    }
  }
  tag(SourceBuffer, 'SourceBuffer');
  N.installHandlers(SourceBuffer.prototype, ['updatestart', 'update', 'updateend', 'error', 'abort']);

  function checkUsable(sb, what, needOpen, verb) {
    const b = sb[SBS];
    const pre = verb ? `${verb} '${what}' on 'SourceBuffer'` : `Failed to set the '${what}' property on 'SourceBuffer'`;
    if (b.removed) throw domError(`${pre}: This SourceBuffer has been removed from the parent media source.`, 'InvalidStateError');
    if (b.updating) throw domError(`${pre}: This SourceBuffer is still processing an 'appendBuffer' or 'remove' operation.`, 'InvalidStateError');
    if (needOpen && b.ms[MSS].readyState === 'closed') throw domError(`${pre}: The MediaSource's readyState is not 'open'.`, 'InvalidStateError');
  }

  function initSegmentReceived(sb, init) {
    const b = sb[SBS];
    const m = b.ms[MSS];
    debug(`init segment: ${init.tracks.map((t) => `${t.kind}:${t.codec}${t.kind === 'video' ? ` ${t.width}x${t.height}` : ` ${t.sampleRate}Hz/${t.channels}ch`}`).join(', ')}${init.duration ? ` duration ${init.duration}` : ''}`);
    if (Number.isNaN(m.duration)) {
      const d = init.duration && init.duration > 0 ? init.duration : Infinity;
      m.duration = d;
      N.msSet(m.id, 'duration', d);
    }
    if (!b.firstInit) {
      b.firstInit = true;
      if (!m.active[SBS].includes(sb)) {
        m.active[SBS].push(sb);
        queueTask(() => m.active.dispatchEvent(new Event('addsourcebuffer')));
      }
    }
    if (m.el) wake();
  }

  // URL.createObjectURL(mediaSource) → remember the object for the element.
  {
    const U = g.URL;
    const create = U.createObjectURL;
    const revoke = U.revokeObjectURL;
    U.createObjectURL = function createObjectURL(obj) {
      const url = create.call(this, obj);
      if (obj instanceof MediaSource) blobSources.set(url, obj);
      return url;
    };
    U.revokeObjectURL = function revokeObjectURL(url) { blobSources.delete(String(url)); return revoke.call(this, url); };
  }

  define('MediaSource', MediaSource);
  define('SourceBuffer', SourceBuffer);
  define('SourceBufferList', SourceBufferList);
  if (!g.WebKitMediaSource) { /* no prefixed alias */ }

  // ------------------------------------------------- navigator.mediaCapabilities
  const nav = g.navigator;
  if (nav) {
    const cap = (config, kind) => {
      if (!config || typeof config !== 'object') return Promise.reject(new TypeError(`Failed to execute '${kind}' on 'MediaCapabilities': The provided value is not of type 'MediaDecodingConfiguration'.`));
      let ok = true;
      const types = [];
      if (config.audio && config.audio.contentType) types.push(config.audio.contentType);
      if (config.video && config.video.contentType) types.push(config.video.contentType);
      if (!types.length) return Promise.reject(new TypeError(`Failed to execute '${kind}' on 'MediaCapabilities': The configuration requires an audio or video configuration.`));
      for (const t of types) {
        if (config.type === 'media-source' || kind === 'encodingInfo') ok = ok && MediaSource.isTypeSupported(t);
        else ok = ok && N.mediaCanPlayType(t) !== '';
      }
      if (kind === 'encodingInfo') ok = false;
      return Promise.resolve({ supported: ok, smooth: ok, powerEfficient: ok, keySystemAccess: null, configuration: config });
    };
    const MC = g.MediaCapabilities || class MediaCapabilities { constructor() { ILLEGAL(); } };
    method(MC, 'decodingInfo', function (c) { return cap(c, 'decodingInfo'); });
    method(MC, 'encodingInfo', function (c) { return cap(c, 'encodingInfo'); });
    tag(MC, 'MediaCapabilities');
    define('MediaCapabilities', MC);
    if (!('mediaCapabilities' in nav)) {
      const inst = Object.create(MC.prototype);
      Object.defineProperty(Object.getPrototypeOf(nav), 'mediaCapabilities', { get() { return inst; }, configurable: true, enumerable: true });
    }
  }

  // ------------------------------------------------------- native controls
  // The painted controls (layout's paint_media_controls) show this state.
  function syncUi(el, s) {
    const controls = hasAttr(el, 'controls') || localName(el) === 'audio';
    const paused = s.paused || s.ended;
    const t = s.time || 0;
    const d = s.ms ? s.ms[MSS].duration : s.duration;
    let bend = 0;
    for (const r of s.buffered || []) if (r[0] <= t + 0.5 && r[1] > bend) bend = r[1];
    const vol = s.volume, muted = isMuted(el, s);
    // After the tap on our play button the video is "starting" until its
    // first picture shows (or it fails, pauses, or 60 s pass): the button
    // stays and the app shows that the tap was received.
    if (s.starting && (s.pictures || s.error || s.paused || performance.now() - s.startingAt > START_LIMIT_MS)) s.starting = false;
    const starting = localName(el) === 'video' && !!s.starting;
    const blocked = localName(el) === 'video' && (starting || s.lent && s.noneFree || s.offer && s.paused || (!!s.blockedPlay && s.paused && !s.userGranted));
    const key = controls ? `${paused}|${Math.floor(t)}|${d}|${muted}|${vol}|${Math.floor(bend)}|${blocked}|${starting}` : `${paused}|${blocked}|${starting}`;
    if (key === s.uiKey) return;
    s.uiKey = key;
    N.mediaSetUi(el, paused, t, d, muted, vol, bend, blocked, starting);
  }
  // A tap on a video the page wanted to start by itself (autoplay, or a
  // refused play()) starts it: the user's activation is granted to that
  // element. The round play button the painter draws on a blocked video is
  // ours: a tap on it, where nothing else paints over it, starts the video
  // and goes no further (no click event for the page, no default action such
  // as an enclosing link opening, as with the native controls). That holds
  // whatever element the tap hit: pages make the video click-through
  // (`pointer-events: none`) or lay a transparent link over it, so the click
  // target is some other element. Where the page paints its own button, an
  // opaque dialog or any other content over ours, the tap is the page's.
  // A tap elsewhere on a blocked video inside a link follows the link; on a
  // video that is not in a link it starts it. Once the video plays, the
  // button is gone and taps behave as for any video; a video without
  // controls has none to stop it, as in other browsers (it is parked when out
  // of sight).
  g.addEventListener('click', (e) => {
    if (!e.isTrusted) return;
    for (const v of blockedVideos) {
      const s = st(v);
      const stuck = s.lent && s.noneFree;
      if (!stuck && (!s.paused || !(s.offer || s.blockedPlay && !s.userGranted))) { blockedVideos.delete(v); continue; }
      // (Taken out for a while, as lists do: it is as it was when it is back.)
      if (!v.isConnected) continue;
      if (v.hasAttribute('controls')) continue;
      if (N.mediaButtonHit(v, e.clientX, e.clientY)) {
        s.userGranted = true;
        s.blockedPlay = s.offer = false;
        s.starting = true;
        s.startingAt = performance.now();
        blockedVideos.delete(v);
        e.preventDefault();
        e.stopImmediatePropagation();
        v.play().catch(() => {});
        syncUi(v, s);
        return;
      }
    }
    const el = e.target;
    if (!(el instanceof ME) || localName(el) !== 'video') return;
    const s = st(el);
    if (!s.blockedPlay || hasAttr(el, 'controls') || !s.paused || el.closest('a[href]')) return;
    s.userGranted = true;
    s.blockedPlay = false;
    blockedVideos.delete(el);
    el.play().catch(() => {});
  }, true);
  // Clicks on the painted controls.
  g.addEventListener('click', (e) => {
    const el = e.target;
    if (!e.isTrusted || !(el instanceof ME) || !hasAttr(el, 'controls')) return;
    const r = el.getBoundingClientRect();
    const x = e.clientX - r.left, y = e.clientY - r.top;
    const audio = localName(el) === 'audio';
    const h = audio ? Math.min(r.height, 54) : Math.min(40, r.height);
    const toggle = () => { if (el.paused || el.ended) el.play().catch(() => {}); else el.pause(); };
    if (y < r.height - h) { if (!audio) toggle(); return; }
    // Videos: a fullscreen button at the right end, then the volume.
    const fsw = audio ? 0 : 36;
    const tlx = 124, tle = r.width - 44 - fsw;
    if (x < 40) toggle();
    else if (!audio && x >= r.width - 36) {
      const d = el.ownerDocument;
      if (d.fullscreenElement === el) d.exitFullscreen().catch(() => {}); else el.requestFullscreen().catch(() => {});
    }
    else if (x >= r.width - 36 - fsw) el.muted = !el.muted;
    else if (x >= tlx - 6 && x <= tle + 6 && tle > tlx) { const d = el.duration; if (Number.isFinite(d)) el.currentTime = Math.max(0, Math.min(1, (x - tlx) / (tle - tlx))) * d; }
  }, true);

  // Native controls in the page (GUI clicks) call these.
  g.__rhMediaControl = function (el, action, value) {
    if (!(el instanceof ME)) return;
    const s = st(el);
    if (action === 'toggle') { if (s.paused || s.ended) { el.play().catch(() => {}); } else el.pause(); }
    else if (action === 'seek') { const d = el.duration; if (Number.isFinite(d)) el.currentTime = Math.max(0, Math.min(1, value)) * d; }
    else if (action === 'mute') el.muted = !el.muted;
    else if (action === 'volume') { el.volume = Math.max(0, Math.min(1, value)); if (el.muted && value > 0) el.muted = false; }
  };
  // UI state of an element's native controls.
  g.__rhMediaUi = function (el) {
    const s = st(el);
    return { paused: s.paused || s.ended, time: el.currentTime, duration: el.duration, muted: el.muted, volume: s.volume, buffered: s.buffered };
  };
})();
