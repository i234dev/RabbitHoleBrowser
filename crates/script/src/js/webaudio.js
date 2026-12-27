// Web Audio API basics on the native mixer: BaseAudioContext /
// AudioContext / OfflineAudioContext, AudioBuffer, AudioParam (values and
// simple automation), AudioNode connection graph, GainNode,
// AudioBufferSourceNode (start / stop / loop / playbackRate / onended),
// OscillatorNode, decodeAudioData and the destination. Sources play
// through native voices (`__rhNative.wa*`); the gain of a voice is the
// product of the GainNodes on its path to the destination.
(function (bindings, exports) {
  'use strict';
  const { g, N, Event, EventTarget, Symbol, Set, setTimeout, clearTimeout, queueMicrotask, defineProperty } = bindings;
  const define = (name, value) => defineProperty(exports, name, { value, writable: true, configurable: true });
  const tag = (C, name) => defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const domError = (msg, name) => new g.DOMException(msg, name);
  const S = Symbol('webaudio');
  const RATE = 48000;

  // ------------------------------------------------------------ AudioBuffer
  class AudioBuffer {
    constructor(options) {
      if (!options || typeof options !== 'object') throw new TypeError("Failed to construct 'AudioBuffer': 1 argument required, but only 0 present.");
      const ch = options.numberOfChannels === undefined ? 1 : options.numberOfChannels >>> 0;
      const len = options.length >>> 0;
      const rate = +options.sampleRate;
      if (ch < 1 || ch > 32) throw domError(`Failed to construct 'AudioBuffer': The number of channels provided (${ch}) is outside the range [1, 32].`, 'NotSupportedError');
      if (len < 1) throw domError(`Failed to construct 'AudioBuffer': The number of frames provided (${len}) is less than or equal to the minimum bound (0).`, 'NotSupportedError');
      if (!(rate >= 3000 && rate <= 768000)) throw domError(`Failed to construct 'AudioBuffer': The sample rate provided (${rate}) is outside the range [3000, 768000].`, 'NotSupportedError');
      defineProperty(this, S, { value: { rate, len, data: Array.from({ length: ch }, () => new Float32Array(len)) } });
    }
    get sampleRate() { return this[S].rate; }
    get length() { return this[S].len; }
    get duration() { return this[S].len / this[S].rate; }
    get numberOfChannels() { return this[S].data.length; }
    getChannelData(c) {
      c = c >>> 0;
      if (c >= this[S].data.length) throw domError(`Failed to execute 'getChannelData' on 'AudioBuffer': channel index (${c}) exceeds number of channels (${this[S].data.length})`, 'IndexSizeError');
      return this[S].data[c];
    }
    copyFromChannel(dest, c, start = 0) { const src = this.getChannelData(c); start >>>= 0; dest.set(src.subarray(start, start + dest.length)); }
    copyToChannel(src, c, start = 0) { const d = this.getChannelData(c); start >>>= 0; d.set(src.subarray(0, Math.max(0, d.length - start)), start); }
  }
  tag(AudioBuffer, 'AudioBuffer');
  const makeBuffer = (channels, rate) => {
    const b = Object.create(AudioBuffer.prototype);
    defineProperty(b, S, { value: { rate, len: channels[0] ? channels[0].length : 0, data: channels } });
    return b;
  };

  // ------------------------------------------------------------- AudioParam
  class AudioParam {
    constructor() { ILLEGAL(); }
    get value() { return this[S].value; }
    set value(v) { v = +v; if (!Number.isFinite(v)) throw new TypeError("Failed to set the 'value' property on 'AudioParam': The provided float value is non-finite."); this[S].value = Math.min(this[S].max, Math.max(this[S].min, v)); this[S].changed(); }
    get defaultValue() { return this[S].dflt; }
    get minValue() { return this[S].min; }
    get maxValue() { return this[S].max; }
    get automationRate() { return this[S].rateMode; }
    set automationRate(v) { if (v === 'a-rate' || v === 'k-rate') this[S].rateMode = v; }
    setValueAtTime(v, t) { at(this, t, () => { this.value = v; }); return this; }
    linearRampToValueAtTime(v, t) { ramp(this, v, t, false); return this; }
    exponentialRampToValueAtTime(v, t) { if (v === 0) throw new RangeError("Failed to execute 'exponentialRampToValueAtTime' on 'AudioParam': The float target value provided (0) should not be in the range (-1.40130e-45, 1.40130e-45)."); ramp(this, v, t, true); return this; }
    setTargetAtTime(v, t, c) { at(this, t, () => { ramp(this, v, this[S].ctx.currentTime + Math.max(0.001, 3 * c), false); }); return this; }
    setValueCurveAtTime(values, t, d) { const arr = Array.from(values); const n = arr.length; for (let i = 0; i < n; i++) at(this, t + d * i / Math.max(1, n - 1), () => { this.value = arr[i]; }); return this; }
    cancelScheduledValues() { for (const id of this[S].timers.splice(0)) clearTimeout(id); return this; }
    cancelAndHoldAtTime(t) { return this.cancelScheduledValues(t); }
  }
  tag(AudioParam, 'AudioParam');
  function newParam(ctx, value, min, max, changed) {
    const p = Object.create(AudioParam.prototype);
    defineProperty(p, S, { value: { ctx, value, dflt: value, min, max, rateMode: 'a-rate', timers: [], changed: changed || (() => {}) } });
    return p;
  }
  function at(param, t, fn) {
    const delay = Math.max(0, (t - param[S].ctx.currentTime) * 1000);
    if (delay <= 0) { fn(); return; }
    param[S].timers.push(setTimeout(fn, delay));
  }
  function ramp(param, v, t, exp) {
    const ctx = param[S].ctx;
    const start = ctx.currentTime, from = param[S].value;
    const steps = Math.max(1, Math.min(50, Math.round((t - start) * 50)));
    for (let i = 1; i <= steps; i++) {
      const k = i / steps;
      const val = exp && from > 0 && v > 0 ? from * Math.pow(v / from, k) : from + (v - from) * k;
      at(param, start + (t - start) * k, () => { param[S].value = val; param[S].changed(); });
    }
  }

  // --------------------------------------------------------------- AudioNode
  class AudioNode extends EventTarget {
    constructor() { super(); ILLEGAL(); }
    get context() { return this[S].ctx; }
    get numberOfInputs() { return this[S].inputs; }
    get numberOfOutputs() { return this[S].outputs; }
    get channelCount() { return this[S].channelCount; }
    set channelCount(v) {
      v = v >>> 0;
      if (v < 1 || v > 32) throw domError(`Failed to set the 'channelCount' property on 'AudioNode': The channel count provided (${v}) is outside the range [1, 32].`, 'NotSupportedError');
      if (this[S].fixedCount && v !== this[S].channelCount) throw domError(`Failed to set the 'channelCount' property on 'AudioNode': The channelCount cannot be changed from ${this[S].channelCount}.`, this[S].fixedCount);
      this[S].channelCount = v;
    }
    get channelCountMode() { return this[S].countMode; }
    set channelCountMode(v) {
      v = String(v);
      if (!['max', 'clamped-max', 'explicit'].includes(v)) return;
      if (this[S].fixedMode && v !== this[S].countMode) throw domError(`Failed to set the 'channelCountMode' property on 'AudioNode': The channelCountMode cannot be changed from '${this[S].countMode}'.`, this[S].fixedMode);
      this[S].countMode = v;
    }
    get channelInterpretation() { return this[S].interp; }
    set channelInterpretation(v) { v = String(v); if (v === 'speakers' || v === 'discrete') this[S].interp = v; }
    connect(dest, output = 0, input = 0) {
      if (dest instanceof AudioParam) { this[S].out.add(dest); return undefined; }
      if (!(dest instanceof AudioNode)) throw new TypeError("Failed to execute 'connect' on 'AudioNode': Overload resolution failed.");
      if (dest[S].ctx !== this[S].ctx) throw domError("Failed to execute 'connect' on 'AudioNode': cannot connect to an AudioNode belonging to a different audio context.", 'InvalidAccessError');
      this[S].out.add(dest);
      refreshGains(this[S].ctx);
      return dest;
    }
    disconnect(dest) {
      if (dest === undefined) this[S].out.clear(); else this[S].out.delete(dest);
      refreshGains(this[S].ctx);
    }
  }
  tag(AudioNode, 'AudioNode');
  function initNode(node, ctx, inputs, outputs, options, dflt) {
    const d = dflt || {};
    defineProperty(node, S, { value: { ctx, inputs, outputs, out: new Set(), channelCount: d.channelCount || 2, countMode: d.countMode || 'max', interp: d.interp || 'speakers' } });
    ctx[S].nodes.add(node);
    return node;
  }
  /// Effective gain from `node` to the destination (product along the
  /// strongest path; 0 when not connected).
  function pathGain(node, seen = new Set(), target = null, route = null) {
    if (route && node instanceof AnalyserNode) route.monitor = true;
    if (node === target) return 1;
    if (node instanceof AudioDestinationNode) return target === null ? 1 : 0;
    if (seen.has(node)) return 0;
    seen.add(node);
    const own = node instanceof GainNode ? node[S].gain.value : 1;
    let best = 0;
    for (const n of node[S].out) if (n instanceof AudioNode) {
      const gain = pathGain(n, seen, target, route);
      if (target === null) best = Math.max(best, gain);
      else if (Math.abs(gain) > Math.abs(best)) best = gain;
    }
    seen.delete(node);
    return own * best;
  }
  function refreshElements(ctx) {
    const state = ctx[S], running = state.state === 'running';
    for (const source of state.elements) {
      const route = { monitor: false };
      const gain = running ? pathGain(source, new Set(), state.destination, route) : 0;
      source[S].route.update(running, gain, route.monitor ? state.rate : 0);
    }
  }
  function refreshGains(ctx) {
    for (const v of ctx[S].voices) v.updateGain();
    refreshElements(ctx);
  }

  class AudioDestinationNode extends AudioNode {
    constructor() { super(); ILLEGAL(); }
    get maxChannelCount() { return 2; }
  }
  tag(AudioDestinationNode, 'AudioDestinationNode');

  class GainNode extends AudioNode {
    constructor(ctx, options) {
      const n = Object.create(new.target.prototype);
      checkCtx(ctx, 'GainNode');
      initNode(n, ctx, 1, 1);
      n[S].gain = newParam(ctx, options && options.gain !== undefined ? +options.gain : 1, -3.4028234663852886e38, 3.4028234663852886e38, () => refreshGains(ctx));
      return n;
    }
    get gain() { return this[S].gain; }
  }
  tag(GainNode, 'GainNode');

  class AudioScheduledSourceNode extends AudioNode {
    constructor() { super(); ILLEGAL(); }
  }
  tag(AudioScheduledSourceNode, 'AudioScheduledSourceNode');
  N.installHandlers(AudioScheduledSourceNode.prototype, ['ended']);

  // A playing source: a native voice fed with the buffer's samples.
  class Voice {
    constructor(src, ctx, frames, rate, channels, loop, loopStart, loopEnd) {
      this.src = src; this.ctx = ctx; this.id = N.waVoiceCreate(); this.frames = frames; this.rate = rate; this.channels = channels;
      this.loop = loop; this.loopStart = loopStart; this.loopEnd = loopEnd; this.pos = 0; this.pts = 0; this.done = false;
      ctx[S].voices.add(this);
      this.updateGain();
      N.waVoiceRate(this.id, src[S].rate ? src[S].rate.value : 1);
    }
    updateGain() { if (!this.done) N.waVoiceGain(this.id, pathGain(this.src)); }
    feed(from, to) {
      // Interleave [from, to) and queue it.
      const n = to - from;
      if (n <= 0) return;
      const out = new Float32Array(n * this.channels);
      for (let c = 0; c < this.channels; c++) { const d = this.frames[c]; for (let i = 0; i < n; i++) out[i * this.channels + c] = d[from + i]; }
      N.waVoicePush(this.id, out, this.channels, this.rate, this.pts, !this.loop);
      this.pts += n / this.rate;
    }
    pump() {
      if (this.done) return;
      const st = N.waVoiceState(this.id);
      if (!this.loop) return st && st.drained ? this.finish() : undefined;
      // Keep ~1 s queued when looping.
      if (st && st.buffered < 1) {
        const ls = Math.floor(this.loopStart * this.rate), le = this.loopEnd > 0 ? Math.floor(this.loopEnd * this.rate) : this.frames[0].length;
        this.feed(ls, Math.max(ls + 1, le));
      }
    }
    finish() {
      if (this.done) return;
      this.done = true;
      N.waVoiceDestroy(this.id);
      this.ctx[S].voices.delete(this);
      const src = this.src;
      queueMicrotask(() => src.dispatchEvent(new Event('ended')));
    }
  }

  class AudioBufferSourceNode extends AudioScheduledSourceNode {
    constructor(ctx, options) {
      const n = Object.create(new.target.prototype);
      checkCtx(ctx, 'AudioBufferSourceNode');
      initNode(n, ctx, 0, 1);
      const o = options || {};
      Object.assign(n[S], { buffer: o.buffer || null, loop: !!o.loop, loopStart: +o.loopStart || 0, loopEnd: +o.loopEnd || 0, started: false, voice: null });
      n[S].rate = newParam(ctx, o.playbackRate !== undefined ? +o.playbackRate : 1, -3.4e38, 3.4e38, () => { if (n[S].voice) N.waVoiceRate(n[S].voice.id, n[S].rate.value); });
      n[S].detune = newParam(ctx, o.detune !== undefined ? +o.detune : 0, -3.4e38, 3.4e38);
      return n;
    }
    get buffer() { return this[S].buffer; }
    set buffer(b) { if (b !== null && !(b instanceof AudioBuffer)) throw new TypeError("Failed to set the 'buffer' property on 'AudioBufferSourceNode': The provided value is not of type 'AudioBuffer'."); if (this[S].buffer && b) throw domError("Failed to set the 'buffer' property on 'AudioBufferSourceNode': Cannot set buffer to non-null after it has been already been set to a non-null buffer", 'InvalidStateError'); this[S].buffer = b; }
    get loop() { return this[S].loop; }
    set loop(v) { this[S].loop = !!v; if (this[S].voice) this[S].voice.loop = !!v; }
    get loopStart() { return this[S].loopStart; }
    set loopStart(v) { this[S].loopStart = +v; }
    get loopEnd() { return this[S].loopEnd; }
    set loopEnd(v) { this[S].loopEnd = +v; }
    get playbackRate() { return this[S].rate; }
    get detune() { return this[S].detune; }
    start(when = 0, offset = 0, duration) {
      const st = this[S];
      if (st.started) throw domError("Failed to execute 'start' on 'AudioBufferSourceNode': cannot call start more than once.", 'InvalidStateError');
      if (when < 0 || offset < 0) throw new RangeError("Failed to execute 'start' on 'AudioBufferSourceNode': The start time provided is negative.");
      st.started = true;
      const ctx = st.ctx;
      if (ctx[S].offline) return;
      const go = () => {
        if (st.stopped) return;
        const b = st.buffer;
        if (!b) { queueMicrotask(() => this.dispatchEvent(new Event('ended'))); return; }
        const rate = b.sampleRate, frames = b[S].data;
        const v = new Voice(this, ctx, frames, rate, frames.length, st.loop, st.loopStart, st.loopEnd);
        st.voice = v;
        const from = Math.min(frames[0].length, Math.floor(offset * rate));
        const to = duration !== undefined ? Math.min(frames[0].length, from + Math.floor(duration * rate)) : frames[0].length;
        v.feed(from, Math.max(from, to));
        N.waVoicePlay(v.id, ctx[S].state === 'running');
        schedulePump(ctx);
      };
      const delay = (when - ctx.currentTime) * 1000;
      if (delay > 1) setTimeout(go, delay); else go();
    }
    stop(when = 0) {
      const st = this[S];
      if (!st.started) throw domError("Failed to execute 'stop' on 'AudioBufferSourceNode': cannot call stop without calling start first.", 'InvalidStateError');
      const go = () => { st.stopped = true; if (st.voice) st.voice.finish(); };
      const delay = (when - st.ctx.currentTime) * 1000;
      if (delay > 1) setTimeout(go, delay); else go();
    }
  }
  tag(AudioBufferSourceNode, 'AudioBufferSourceNode');

  class OscillatorNode extends AudioScheduledSourceNode {
    constructor(ctx, options) {
      const n = Object.create(new.target.prototype);
      checkCtx(ctx, 'OscillatorNode');
      initNode(n, ctx, 0, 1);
      const o = options || {};
      n[S].type = o.type || 'sine';
      n[S].frequency = newParam(ctx, o.frequency !== undefined ? +o.frequency : 440, -24000, 24000);
      n[S].detune = newParam(ctx, o.detune !== undefined ? +o.detune : 0, -153600, 153600);
      return n;
    }
    get type() { return this[S].type; }
    set type(v) { if (['sine', 'square', 'sawtooth', 'triangle'].includes(v)) this[S].type = v; else if (v === 'custom') throw domError("Failed to set the 'type' property on 'OscillatorNode': 'type' cannot be set directly to 'custom'.  Use setPeriodicWave() to create a custom Oscillator type.", 'InvalidStateError'); }
    get frequency() { return this[S].frequency; }
    get detune() { return this[S].detune; }
    setPeriodicWave() { this[S].type = 'custom'; }
    start(when = 0) {
      const st = this[S];
      if (st.started) throw domError("Failed to execute 'start' on 'OscillatorNode': cannot call start more than once.", 'InvalidStateError');
      st.started = true;
      const ctx = st.ctx;
      if (ctx[S].offline) return;
      const go = () => {
        if (st.stopped) return;
        // One second of the waveform, looped.
        const f = st.frequency.value * Math.pow(2, st.detune.value / 1200);
        const len = RATE;
        const d = new Float32Array(len);
        for (let i = 0; i < len; i++) {
          const ph = (f * i / RATE) % 1;
          d[i] = st.type === 'square' ? (ph < 0.5 ? 1 : -1) : st.type === 'sawtooth' ? 2 * ph - 1 : st.type === 'triangle' ? 1 - 4 * Math.abs(ph - 0.5) : Math.sin(2 * Math.PI * ph);
        }
        const v = new Voice(this, ctx, [d], RATE, 1, true, 0, 0);
        st.voice = v;
        v.feed(0, len);
        N.waVoicePlay(v.id, ctx[S].state === 'running');
        schedulePump(ctx);
      };
      const delay = (when - ctx.currentTime) * 1000;
      if (delay > 1) setTimeout(go, delay); else go();
    }
    stop(when = 0) {
      const st = this[S];
      if (!st.started) throw domError("Failed to execute 'stop' on 'OscillatorNode': cannot call stop without calling start first.", 'InvalidStateError');
      const go = () => { st.stopped = true; if (st.voice) st.voice.finish(); };
      const delay = (when - st.ctx.currentTime) * 1000;
      if (delay > 1) setTimeout(go, delay); else go();
    }
  }
  tag(OscillatorNode, 'OscillatorNode');

  function schedulePump(ctx) {
    const s = ctx[S];
    if (s.pumpTimer) return;
    const tick = () => {
      s.pumpTimer = 0;
      for (const v of Array.from(s.voices)) v.pump();
      if (s.voices.size) s.pumpTimer = setTimeout(tick, 100);
    };
    s.pumpTimer = setTimeout(tick, 100);
  }

  function checkCtx(ctx, name) {
    if (!(ctx instanceof BaseAudioContext)) throw new TypeError(`Failed to construct '${name}': parameter 1 is not of type 'BaseAudioContext'.`);
  }

  // ---------------------------------------------------------- contexts
  class BaseAudioContext extends EventTarget {
    constructor() { super(); ILLEGAL(); }
    get destination() { return this[S].destination; }
    get sampleRate() { return this[S].rate; }
    get currentTime() {
      const s = this[S];
      return s.state === 'running' ? s.base + (performance.now() - s.since) / 1000 : s.base;
    }
    get state() { return this[S].state; }
    get listener() { const s = this[S]; return s.listener || (s.listener = makeListener(this)); }
    get audioWorklet() { const s = this[S]; return s.worklet || (s.worklet = makeWorklet(this)); }
    get renderQuantumSize() { return 128; }
    createGain() { return new GainNode(this); }
    createAnalyser() { return new AnalyserNode(this); }
    createBiquadFilter() { return new BiquadFilterNode(this); }
    createChannelMerger(numberOfInputs = 6) { return new ChannelMergerNode(this, { numberOfInputs }); }
    createChannelSplitter(numberOfOutputs = 6) { return new ChannelSplitterNode(this, { numberOfOutputs }); }
    createConstantSource() { return new ConstantSourceNode(this); }
    createConvolver() { return new ConvolverNode(this); }
    createDelay(maxDelayTime = 1) { return new DelayNode(this, { maxDelayTime }); }
    createDynamicsCompressor() { return new DynamicsCompressorNode(this); }
    createIIRFilter(feedforward, feedback) { return new IIRFilterNode(this, { feedforward, feedback }); }
    createPanner() { return new PannerNode(this); }
    createPeriodicWave(real, imag, constraints) { return new PeriodicWave(this, { real, imag, disableNormalization: !!(constraints && constraints.disableNormalization) }); }
    createScriptProcessor(bufferSize = 0, numberOfInputChannels = 2, numberOfOutputChannels = 2) { return makeScriptProcessor(this, bufferSize, numberOfInputChannels, numberOfOutputChannels); }
    createStereoPanner() { return new StereoPannerNode(this); }
    createWaveShaper() { return new WaveShaperNode(this); }
    createBufferSource() { return new AudioBufferSourceNode(this); }
    createOscillator() { return new OscillatorNode(this); }
    createBuffer(channels, length, rate) { return new AudioBuffer({ numberOfChannels: channels, length, sampleRate: rate }); }
    decodeAudioData(data, ok, fail) {
      const ctx = this;
      return new Promise((resolve, reject) => {
        if (N.isArrayBuffer(data) && N.bufferSourceDetached(data)) { const e = domError("Failed to execute 'decodeAudioData' on 'BaseAudioContext': the ArrayBuffer is detached.", 'DataCloneError'); if (typeof fail === 'function') fail(e); reject(e); return; }
        if (!N.isArrayBuffer(data)) { const e = new TypeError("Failed to execute 'decodeAudioData' on 'BaseAudioContext': parameter 1 is not of type 'ArrayBuffer'."); if (fail) fail(e); reject(e); return; }
        setTimeout(() => {
          const r = N.waDecode(data, ctx[S].rate);
          if (typeof r === 'string') { const e = domError(r, 'EncodingError'); if (typeof fail === 'function') fail(e); reject(e); return; }
          const b = makeBuffer(r.channels.map((ab) => new Float32Array(ab)), r.rate);
          if (typeof ok === 'function') ok(b);
          resolve(b);
        }, 0);
      });
    }
  }
  tag(BaseAudioContext, 'BaseAudioContext');
  N.installHandlers(BaseAudioContext.prototype, ['statechange']);

  function initContext(c, rate, state) {
    defineProperty(c, S, { value: { rate, state, base: 0, since: performance.now(), voices: new Set(), nodes: new Set(), elements: new Set(), pumpTimer: 0, destination: null, processors: new Map() } });
    const d = Object.create(AudioDestinationNode.prototype);
    initNode(d, c, 1, 0);
    c[S].destination = d;
  }
  function setState(c, state) {
    const s = c[S];
    if (s.state === state) return;
    if (s.state === 'running') s.base += (performance.now() - s.since) / 1000;
    s.since = performance.now();
    s.state = state;
    for (const v of s.voices) N.waVoicePlay(v.id, state === 'running');
    refreshElements(c);
    queueMicrotask(() => c.dispatchEvent(new Event('statechange')));
  }

  class AudioContext extends BaseAudioContext {
    constructor(options) {
      const c = Object.create(new.target.prototype);
      const rate = options && options.sampleRate ? +options.sampleRate : RATE;
      initContext(c, rate, 'suspended');
      // Autoplay policy: running after a user gesture (or RH_AUTOPLAY).
      if (N.hasStickyActivation() || N.mediaAutoplayEnv()) setState(c, 'running');
      return c;
    }
    get baseLatency() { return 0.01; }
    get outputLatency() { return 0.02; }
    get sinkId() { return ''; }
    resume() { if (this[S].state === 'closed') return Promise.reject(domError('Cannot resume a closed AudioContext.', 'InvalidStateError')); setState(this, 'running'); return Promise.resolve(); }
    suspend() { if (this[S].state === 'closed') return Promise.reject(domError('Cannot suspend a closed AudioContext.', 'InvalidStateError')); setState(this, 'suspended'); return Promise.resolve(); }
    close() {
      if (this[S].state === 'closed') return Promise.reject(domError('Cannot close a closed AudioContext.', 'InvalidStateError'));
      for (const v of Array.from(this[S].voices)) v.finish();
      setState(this, 'closed');
      return Promise.resolve();
    }
    getOutputTimestamp() { return { contextTime: this.currentTime, performanceTime: performance.now() }; }
    setSinkId() { return Promise.resolve(); }
    createMediaElementSource(mediaElement) { return new MediaElementAudioSourceNode(this, { mediaElement }); }
    createMediaStreamSource(mediaStream) { return new MediaStreamAudioSourceNode(this, { mediaStream }); }
    createMediaStreamTrackSource(mediaStreamTrack) { return new MediaStreamTrackAudioSourceNode(this, { mediaStreamTrack }); }
    createMediaStreamDestination(options) { return new MediaStreamAudioDestinationNode(this, options); }
  }
  tag(AudioContext, 'AudioContext');

  // Offline rendering: mixes AudioBufferSourceNodes / oscillators through
  // gains into a buffer (no effects).
  class OfflineAudioContext extends BaseAudioContext {
    constructor(a, b, c) {
      const o = typeof a === 'object' ? a : { numberOfChannels: a, length: b, sampleRate: c };
      const ctx = Object.create(new.target.prototype);
      initContext(ctx, +o.sampleRate || RATE, 'suspended');
      ctx[S].offline = { channels: o.numberOfChannels || 1, length: o.length >>> 0 };
      return ctx;
    }
    get length() { return this[S].offline.length; }
    startRendering() {
      const ctx = this;
      const { channels, length } = ctx[S].offline;
      const out = Array.from({ length: channels }, () => new Float32Array(length));
      for (const n of ctx[S].nodes) {
        const st = n[S];
        if (!st.started) continue;
        const gain = pathGain(n);
        if (n instanceof AudioBufferSourceNode && st.buffer) {
          const src = st.buffer[S].data;
          for (let c = 0; c < channels; c++) { const d = src[Math.min(c, src.length - 1)]; for (let i = 0; i < Math.min(length, d.length); i++) out[c][i] += d[i] * gain; }
        } else if (n instanceof OscillatorNode) {
          const f = st.frequency.value;
          for (let i = 0; i < length; i++) { const v = Math.sin(2 * Math.PI * f * i / ctx[S].rate) * gain; for (let c = 0; c < channels; c++) out[c][i] += v; }
        }
      }
      const buf = makeBuffer(out, ctx[S].rate);
      setState(ctx, 'closed');
      return new Promise((resolve) => setTimeout(() => { ctx.dispatchEvent(Object.assign(new Event('complete'), { renderedBuffer: buf })); resolve(buf); }, 0));
    }
    resume() { return Promise.resolve(); }
    suspend() { return Promise.resolve(); }
  }
  tag(OfflineAudioContext, 'OfflineAudioContext');
  N.installHandlers(OfflineAudioContext.prototype, ['complete']);

  // ------------------------------------------------------ more node types
  // The graph model above plays sources through gains only: the nodes
  // below have their Web IDL shape, parameters and validation, and pass
  // audio through unchanged (analysers read silence).
  const FLT_MAX = 3.4028234663852886e38;
  const dict = (o, name) => {
    if (o === undefined || o === null) return {};
    if (typeof o !== 'object' && typeof o !== 'function') throw new TypeError(`Failed to construct '${name}': The provided value is not of type '${name}Options'.`);
    return o;
  };
  const num = (v, d, what) => {
    if (v === undefined) return d;
    const n = +v;
    if (!Number.isFinite(n)) throw new TypeError(`The provided ${what || 'float'} value is non-finite.`);
    return n;
  };
  function nodeOf(C, ctx, name, inputs, outputs, options, dflt) {
    checkCtx(ctx, name);
    const o = dict(options, name);
    const n = Object.create(C.prototype);
    initNode(n, ctx, inputs, outputs, undefined, dflt);
    return [n, o];
  }
  const applyChannels = (n, o) => {
    if (o.channelCount !== undefined) n.channelCount = o.channelCount;
    if (o.channelCountMode !== undefined) n.channelCountMode = o.channelCountMode;
    if (o.channelInterpretation !== undefined) n.channelInterpretation = o.channelInterpretation;
  };
  const param = (n, key, o, d, min, max) => { n[S][key] = newParam(n[S].ctx, num(o[key], d), min, max); };

  // An analyser can have input without being wired to the destination.
  // Read only players upstream of this node, with the gain to this point.
  const FloatSamples = bindings.UniformFloats;
  function elementSignal(analyser) {
    const state = analyser[S], ctx = state.ctx[S];
    if (ctx.state !== 'running') return null;
    let mix = null;
    for (const source of ctx.elements) {
      const gain = pathGain(source, new Set(), analyser);
      if (!gain) continue;
      const buffer = source[S].route.samples(state.fftSize);
      if (!buffer) continue;
      const samples = new FloatSamples(buffer);
      if (!mix) mix = new FloatSamples(state.fftSize);
      for (let i = 0; i < samples.length; ++i) mix[i] += samples[i] * gain;
    }
    return mix;
  }
  function timeData(analyser, out, bytes) {
    const samples = elementSignal(analyser), n = Math.min(out.length, analyser[S].fftSize);
    if (!samples) { out.fill(bytes ? 128 : 0, 0, n); return; }
    for (let i = 0; i < n; ++i) {
      const x = samples[i];
      out[i] = bytes ? Math.max(0, Math.min(255, Math.floor(128 * (1 + x)))) : x;
    }
  }
  function frequencyData(analyser, out, bytes) {
    const state = analyser[S], n = Math.min(out.length, state.fftSize / 2);
    const samples = elementSignal(analyser);
    if (!samples) {
      state.spectrum = null;
      out.fill(bytes ? 0 : -Infinity, 0, n);
      return;
    }
    const bins = new FloatSamples(N.waElementSpectrum(samples));
    const previous = state.spectrum, k = state.smoothing;
    for (let i = 0; i < bins.length; ++i) {
      bins[i] = (1 - k) * bins[i] + k * (previous ? previous[i] : 0);
      if (i >= n) continue;
      const db = 20 * Math.log10(bins[i]);
      const scale = (db - state.minDecibels) / (state.maxDecibels - state.minDecibels);
      out[i] = bytes ? Math.max(0, Math.min(255, Math.floor(255 * scale))) : db;
    }
    state.spectrum = bins;
  }

  class AnalyserNode extends AudioNode {
    constructor(ctx, options) {
      const [n, o] = nodeOf(new.target, ctx, 'AnalyserNode', 1, 1, options, { channelCount: 2 });
      Object.assign(n[S], { fftSize: 2048, minDecibels: -100, maxDecibels: -30, smoothing: 0.8, spectrum: null });
      if (o.fftSize !== undefined) n.fftSize = o.fftSize;
      const min = num(o.minDecibels, -100), max = num(o.maxDecibels, -30);
      if (min >= max) throw domError("Failed to construct 'AnalyserNode': minDecibels must be less than maxDecibels.", 'IndexSizeError');
      n[S].minDecibels = min; n[S].maxDecibels = max;
      if (o.smoothingTimeConstant !== undefined) n.smoothingTimeConstant = o.smoothingTimeConstant;
      applyChannels(n, o);
      return n;
    }
    get fftSize() { return this[S].fftSize; }
    set fftSize(v) {
      v = v >>> 0;
      if (v < 32 || v > 32768 || (v & (v - 1))) throw domError(`Failed to set the 'fftSize' property on 'AnalyserNode': The value provided (${v}) is not a power of two in the range [32, 32768].`, 'IndexSizeError');
      if (v !== this[S].fftSize) this[S].spectrum = null;
      this[S].fftSize = v;
    }
    get frequencyBinCount() { return this[S].fftSize / 2; }
    get minDecibels() { return this[S].minDecibels; }
    set minDecibels(v) { v = num(v); if (v >= this[S].maxDecibels) throw domError('minDecibels must be less than maxDecibels.', 'IndexSizeError'); this[S].minDecibels = v; }
    get maxDecibels() { return this[S].maxDecibels; }
    set maxDecibels(v) { v = num(v); if (v <= this[S].minDecibels) throw domError('maxDecibels must be greater than minDecibels.', 'IndexSizeError'); this[S].maxDecibels = v; }
    get smoothingTimeConstant() { return this[S].smoothing; }
    set smoothingTimeConstant(v) { v = num(v); if (v < 0 || v > 1) throw domError(`The smoothing value provided (${v}) is outside the range [0, 1].`, 'IndexSizeError'); this[S].smoothing = v; }
    getFloatFrequencyData(a) { frequencyData(this, a, false); }
    getByteFrequencyData(a) { frequencyData(this, a, true); }
    getFloatTimeDomainData(a) { timeData(this, a, false); }
    getByteTimeDomainData(a) { timeData(this, a, true); }
  }

  const BIQUAD_TYPES = ['lowpass', 'highpass', 'bandpass', 'lowshelf', 'highshelf', 'peaking', 'notch', 'allpass'];
  function frequencyResponse(name, freq, mag, phase) {
    if (!(freq instanceof Float32Array) || !(mag instanceof Float32Array) || !(phase instanceof Float32Array)) throw new TypeError(`Failed to execute 'getFrequencyResponse' on '${name}': parameters must be Float32Arrays.`);
    if (mag.length < freq.length || phase.length < freq.length) throw domError(`Failed to execute 'getFrequencyResponse' on '${name}': the magnitude and phase arrays must be at least as long as the frequency array.`, 'InvalidAccessError');
    mag.fill(1, 0, freq.length);
    phase.fill(0, 0, freq.length);
  }
  class BiquadFilterNode extends AudioNode {
    constructor(ctx, options) {
      const [n, o] = nodeOf(new.target, ctx, 'BiquadFilterNode', 1, 1, options);
      const nyquist = ctx.sampleRate / 2;
      n[S].type = 'lowpass';
      if (o.type !== undefined) { if (!BIQUAD_TYPES.includes(String(o.type))) throw new TypeError(`Failed to construct 'BiquadFilterNode': The provided value '${o.type}' is not a valid enum value of type BiquadFilterType.`); n[S].type = String(o.type); }
      param(n, 'Q', o, 1, -FLT_MAX, FLT_MAX);
      param(n, 'detune', o, 0, -1200 * Math.log2(FLT_MAX), 1200 * Math.log2(FLT_MAX));
      param(n, 'frequency', o, 350, 0, nyquist);
      param(n, 'gain', o, 0, -FLT_MAX, 40 * Math.log10(FLT_MAX));
      applyChannels(n, o);
      return n;
    }
    get type() { return this[S].type; }
    set type(v) { v = String(v); if (BIQUAD_TYPES.includes(v)) this[S].type = v; }
    get frequency() { return this[S].frequency; }
    get detune() { return this[S].detune; }
    get Q() { return this[S].Q; }
    get gain() { return this[S].gain; }
    getFrequencyResponse(freq, mag, phase) { frequencyResponse('BiquadFilterNode', freq, mag, phase); }
  }

  class ChannelMergerNode extends AudioNode {
    constructor(ctx, options) {
      checkCtx(ctx, 'ChannelMergerNode');
      const o = dict(options, 'ChannelMergerNode');
      const inputs = o.numberOfInputs === undefined ? 6 : o.numberOfInputs >>> 0;
      if (inputs < 1 || inputs > 32) throw domError(`Failed to construct 'ChannelMergerNode': The number of inputs provided (${inputs}) is outside the range [1, 32].`, 'IndexSizeError');
      const n = Object.create(new.target.prototype);
      initNode(n, ctx, inputs, 1, undefined, { channelCount: 1, countMode: 'explicit' });
      applyChannels(n, o);
      n[S].fixedCount = 'InvalidStateError'; n[S].fixedMode = 'InvalidStateError';
      return n;
    }
  }

  class ChannelSplitterNode extends AudioNode {
    constructor(ctx, options) {
      checkCtx(ctx, 'ChannelSplitterNode');
      const o = dict(options, 'ChannelSplitterNode');
      const outputs = o.numberOfOutputs === undefined ? 6 : o.numberOfOutputs >>> 0;
      if (outputs < 1 || outputs > 32) throw domError(`Failed to construct 'ChannelSplitterNode': The number of outputs provided (${outputs}) is outside the range [1, 32].`, 'IndexSizeError');
      const n = Object.create(new.target.prototype);
      initNode(n, ctx, 1, outputs, undefined, { channelCount: outputs, countMode: 'explicit', interp: 'discrete' });
      applyChannels(n, o);
      n[S].fixedCount = 'InvalidStateError'; n[S].fixedMode = 'InvalidStateError';
      return n;
    }
    set channelInterpretation(v) { if (String(v) !== 'discrete') throw domError("Failed to set the 'channelInterpretation' property on 'AudioNode': channelInterpretation must be 'discrete'.", 'InvalidStateError'); }
    get channelInterpretation() { return 'discrete'; }
  }

  // Scheduled sources without a native voice (silent).
  const silentStart = (name) => function start(when = 0) {
    const st = this[S];
    if (!Number.isFinite(+when)) throw new TypeError(`Failed to execute 'start' on '${name}': The provided double value is non-finite.`);
    if (+when < 0) throw new RangeError(`Failed to execute 'start' on '${name}': The start time provided (${when}) is less than the minimum bound (0).`);
    if (st.started) throw domError(`Failed to execute 'start' on '${name}': cannot call start more than once.`, 'InvalidStateError');
    st.started = true;
  };
  const silentStop = (name) => function stop(when = 0) {
    const st = this[S];
    if (!Number.isFinite(+when)) throw new TypeError(`Failed to execute 'stop' on '${name}': The provided double value is non-finite.`);
    if (+when < 0) throw new RangeError(`Failed to execute 'stop' on '${name}': The stop time provided (${when}) is less than the minimum bound (0).`);
    if (!st.started) throw domError(`Failed to execute 'stop' on '${name}': cannot call stop without calling start first.`, 'InvalidStateError');
    if (st.stopped) return;
    st.stopped = true;
    const delay = Math.max(0, (+when - st.ctx.currentTime) * 1000);
    setTimeout(() => this.dispatchEvent(new Event('ended')), delay);
  };
  class ConstantSourceNode extends AudioScheduledSourceNode {
    constructor(ctx, options) {
      const [n, o] = nodeOf(new.target, ctx, 'ConstantSourceNode', 0, 1, options);
      param(n, 'offset', o, 1, -FLT_MAX, FLT_MAX);
      return n;
    }
    get offset() { return this[S].offset; }
  }
  defineProperty(ConstantSourceNode.prototype, 'start', { value: silentStart('ConstantSourceNode'), writable: true, configurable: true });
  defineProperty(ConstantSourceNode.prototype, 'stop', { value: silentStop('ConstantSourceNode'), writable: true, configurable: true });

  class ConvolverNode extends AudioNode {
    constructor(ctx, options) {
      const [n, o] = nodeOf(new.target, ctx, 'ConvolverNode', 1, 1, options, { countMode: 'clamped-max' });
      n[S].normalize = !o.disableNormalization;
      n[S].buffer = null;
      if (o.buffer !== undefined && o.buffer !== null) n.buffer = o.buffer;
      applyChannels(n, o);
      return n;
    }
    get buffer() { return this[S].buffer; }
    set buffer(b) {
      if (b !== null && !(b instanceof AudioBuffer)) throw new TypeError("Failed to set the 'buffer' property on 'ConvolverNode': The provided value is not of type 'AudioBuffer'.");
      if (b) {
        if (![1, 2, 4].includes(b.numberOfChannels)) throw domError(`Failed to set the 'buffer' property on 'ConvolverNode': The buffer must have 1, 2, or 4 channels, not ${b.numberOfChannels}.`, 'NotSupportedError');
        if (b.sampleRate !== this[S].ctx.sampleRate) throw domError("Failed to set the 'buffer' property on 'ConvolverNode': The buffer sample rate does not match the context rate.", 'NotSupportedError');
      }
      this[S].buffer = b;
    }
    get normalize() { return this[S].normalize; }
    set normalize(v) { this[S].normalize = !!v; }
    set channelCount(v) { v = v >>> 0; if (v !== 1 && v !== 2) throw domError(`Failed to set the 'channelCount' property on 'ConvolverNode': The channel count must be 1 or 2, not ${v}.`, 'NotSupportedError'); this[S].channelCount = v; }
    get channelCount() { return this[S].channelCount; }
    set channelCountMode(v) { v = String(v); if (v === 'max') throw domError("Failed to set the 'channelCountMode' property on 'ConvolverNode': 'max' is not allowed.", 'NotSupportedError'); if (v === 'clamped-max' || v === 'explicit') this[S].countMode = v; }
    get channelCountMode() { return this[S].countMode; }
  }

  class DelayNode extends AudioNode {
    constructor(ctx, options) {
      const [n, o] = nodeOf(new.target, ctx, 'DelayNode', 1, 1, options);
      const max = num(o.maxDelayTime, 1);
      if (!(max > 0 && max < 180)) throw domError(`Failed to construct 'DelayNode': The max delay time provided (${max}) is outside the range (0, 180).`, 'NotSupportedError');
      param(n, 'delayTime', o, 0, 0, max);
      applyChannels(n, o);
      return n;
    }
    get delayTime() { return this[S].delayTime; }
  }

  class DynamicsCompressorNode extends AudioNode {
    constructor(ctx, options) {
      const [n, o] = nodeOf(new.target, ctx, 'DynamicsCompressorNode', 1, 1, options, { countMode: 'clamped-max' });
      param(n, 'attack', o, 0.003, 0, 1);
      param(n, 'knee', o, 30, 0, 40);
      param(n, 'ratio', o, 12, 1, 20);
      param(n, 'release', o, 0.25, 0, 1);
      param(n, 'threshold', o, -24, -100, 0);
      applyChannels(n, o);
      return n;
    }
    get threshold() { return this[S].threshold; }
    get knee() { return this[S].knee; }
    get ratio() { return this[S].ratio; }
    get reduction() { return 0; }
    get attack() { return this[S].attack; }
    get release() { return this[S].release; }
    set channelCount(v) { v = v >>> 0; if (v > 2 || v < 1) throw domError(`Failed to set the 'channelCount' property on 'DynamicsCompressorNode': The channel count must be 1 or 2, not ${v}.`, 'NotSupportedError'); this[S].channelCount = v; }
    get channelCount() { return this[S].channelCount; }
    set channelCountMode(v) { v = String(v); if (v === 'max') throw domError("Failed to set the 'channelCountMode' property on 'DynamicsCompressorNode': 'max' is not allowed.", 'NotSupportedError'); if (v === 'clamped-max' || v === 'explicit') this[S].countMode = v; }
    get channelCountMode() { return this[S].countMode; }
  }

  class IIRFilterNode extends AudioNode {
    constructor(ctx, options) {
      checkCtx(ctx, 'IIRFilterNode');
      if (options === undefined || options === null || typeof options !== 'object') throw new TypeError("Failed to construct 'IIRFilterNode': 2 arguments required.");
      if (options.feedforward === undefined || options.feedback === undefined) throw new TypeError("Failed to construct 'IIRFilterNode': required member feedforward or feedback is undefined.");
      const ff = Array.from(options.feedforward, Number), fb = Array.from(options.feedback, Number);
      if (ff.length < 1 || ff.length > 20) throw domError(`Failed to construct 'IIRFilterNode': The number of feedforward coefficients (${ff.length}) is outside the range [1, 20].`, 'NotSupportedError');
      if (fb.length < 1 || fb.length > 20) throw domError(`Failed to construct 'IIRFilterNode': The number of feedback coefficients (${fb.length}) is outside the range [1, 20].`, 'NotSupportedError');
      if (ff.every((v) => v === 0)) throw domError("Failed to construct 'IIRFilterNode': at least one feedforward coefficient must be non-zero.", 'InvalidStateError');
      if (fb[0] === 0) throw domError("Failed to construct 'IIRFilterNode': the first feedback coefficient must be non-zero.", 'InvalidStateError');
      const n = Object.create(new.target.prototype);
      initNode(n, ctx, 1, 1);
      applyChannels(n, options);
      n[S].ff = ff; n[S].fb = fb;
      return n;
    }
    getFrequencyResponse(freq, mag, phase) { frequencyResponse('IIRFilterNode', freq, mag, phase); }
  }

  class MediaElementAudioSourceNode extends AudioNode {
    constructor(ctx, options) {
      if (!(ctx instanceof AudioContext)) throw new TypeError("Failed to construct 'MediaElementAudioSourceNode': parameter 1 is not of type 'AudioContext'.");
      const o = dict(options, 'MediaElementAudioSourceNode');
      const element = o.mediaElement;
      if (!(element instanceof g.HTMLMediaElement)) throw new TypeError("Failed to construct 'MediaElementAudioSourceNode': required member mediaElement is not an HTMLMediaElement.");
      const n = Object.create(new.target.prototype);
      const route = N.mediaAudioSource(element);
      initNode(n, ctx, 0, 1);
      n[S].element = element;
      n[S].route = route;
      ctx[S].elements.add(n);
      refreshElements(ctx);
      return n;
    }
    get mediaElement() { return this[S].element; }
  }
  const streamSource = (name, key, test) => class extends AudioNode {
    constructor(ctx, options) {
      if (!(ctx instanceof AudioContext)) throw new TypeError(`Failed to construct '${name}': parameter 1 is not of type 'AudioContext'.`);
      const o = dict(options, name);
      if (!test(o[key])) throw new TypeError(`Failed to construct '${name}': required member ${key} is not valid.`);
      const n = Object.create(new.target.prototype);
      initNode(n, ctx, 0, 1);
      n[S].source = o[key];
      return n;
    }
  };
  const MediaStreamAudioSourceNode = streamSource('MediaStreamAudioSourceNode', 'mediaStream', (s) => !!g.MediaStream && s instanceof g.MediaStream);
  defineProperty(MediaStreamAudioSourceNode.prototype, 'mediaStream', { get: Object.getOwnPropertyDescriptor({ get mediaStream() { return this[S].source; } }, 'mediaStream').get, configurable: true, enumerable: true });
  const MediaStreamTrackAudioSourceNode = streamSource('MediaStreamTrackAudioSourceNode', 'mediaStreamTrack', (t) => !!g.MediaStreamTrack && t instanceof g.MediaStreamTrack && t.kind === 'audio');
  class MediaStreamAudioDestinationNode extends AudioNode {
    constructor(ctx, options) {
      if (!(ctx instanceof AudioContext)) throw new TypeError("Failed to construct 'MediaStreamAudioDestinationNode': parameter 1 is not of type 'AudioContext'.");
      const o = dict(options, 'MediaStreamAudioDestinationNode');
      const n = Object.create(new.target.prototype);
      initNode(n, ctx, 1, 0, undefined, { countMode: 'explicit' });
      applyChannels(n, o);
      n[S].stream = g.MediaStream ? new g.MediaStream() : null;
      return n;
    }
    get stream() { return this[S].stream; }
  }

  class PeriodicWave {
    constructor(ctx, options) {
      checkCtx(ctx, 'PeriodicWave');
      const o = dict(options, 'PeriodicWave');
      const floats = (list, what) => Array.from(list, (v) => { v = Number(v); if (!Number.isFinite(v)) throw new TypeError(`Failed to construct 'PeriodicWave': The provided float value in ${what} is non-finite.`); return v; });
      const real = o.real === undefined ? undefined : floats(o.real, 'real');
      const imag = o.imag === undefined ? undefined : floats(o.imag, 'imag');
      if (real && imag && real.length !== imag.length) throw domError("Failed to construct 'PeriodicWave': real and imag must have the same length.", 'IndexSizeError');
      if ((real || imag || [0, 0]).length < 2) throw domError("Failed to construct 'PeriodicWave': the arrays must have at least 2 elements.", 'IndexSizeError');
      defineProperty(this, S, { value: { real, imag, normalize: !o.disableNormalization } });
    }
  }

  const PANNING = ['equalpower', 'HRTF'], DISTANCE = ['linear', 'inverse', 'exponential'];
  class PannerNode extends AudioNode {
    constructor(ctx, options) {
      const [n, o] = nodeOf(new.target, ctx, 'PannerNode', 1, 1, options, { countMode: 'clamped-max' });
      Object.assign(n[S], { panningModel: 'equalpower', distanceModel: 'inverse', refDistance: 1, maxDistance: 10000, rolloffFactor: 1, coneInnerAngle: 360, coneOuterAngle: 360, coneOuterGain: 0 });
      for (const [k, d] of [['positionX', 0], ['positionY', 0], ['positionZ', 0], ['orientationX', 1], ['orientationY', 0], ['orientationZ', 0]]) param(n, k, o, d, -FLT_MAX, FLT_MAX);
      for (const k of ['panningModel', 'distanceModel', 'refDistance', 'maxDistance', 'rolloffFactor', 'coneInnerAngle', 'coneOuterAngle', 'coneOuterGain']) if (o[k] !== undefined) n[k] = o[k];
      applyChannels(n, o);
      return n;
    }
    get panningModel() { return this[S].panningModel; }
    set panningModel(v) { v = String(v); if (PANNING.includes(v)) this[S].panningModel = v; }
    get distanceModel() { return this[S].distanceModel; }
    set distanceModel(v) { v = String(v); if (DISTANCE.includes(v)) this[S].distanceModel = v; }
    get refDistance() { return this[S].refDistance; }
    set refDistance(v) { v = num(v, 0, 'double'); if (v < 0) throw new RangeError(`The refDistance provided (${v}) is less than the minimum bound (0).`); this[S].refDistance = v; }
    get maxDistance() { return this[S].maxDistance; }
    set maxDistance(v) { v = num(v, 0, 'double'); if (v <= 0) throw new RangeError(`The maxDistance provided (${v}) must be positive.`); this[S].maxDistance = v; }
    get rolloffFactor() { return this[S].rolloffFactor; }
    set rolloffFactor(v) { v = num(v, 0, 'double'); if (v < 0) throw new RangeError(`The rolloffFactor provided (${v}) is less than the minimum bound (0).`); this[S].rolloffFactor = v; }
    get coneInnerAngle() { return this[S].coneInnerAngle; }
    set coneInnerAngle(v) { this[S].coneInnerAngle = num(v, 0, 'double'); }
    get coneOuterAngle() { return this[S].coneOuterAngle; }
    set coneOuterAngle(v) { this[S].coneOuterAngle = num(v, 0, 'double'); }
    get coneOuterGain() { return this[S].coneOuterGain; }
    set coneOuterGain(v) { v = num(v, 0, 'double'); if (v < 0 || v > 1) throw domError(`The coneOuterGain provided (${v}) is outside the range [0, 1].`, 'InvalidStateError'); this[S].coneOuterGain = v; }
    get positionX() { return this[S].positionX; }
    get positionY() { return this[S].positionY; }
    get positionZ() { return this[S].positionZ; }
    get orientationX() { return this[S].orientationX; }
    get orientationY() { return this[S].orientationY; }
    get orientationZ() { return this[S].orientationZ; }
    setPosition(x, y, z) { this.positionX.value = x; this.positionY.value = y; this.positionZ.value = z; }
    setOrientation(x, y, z) { this.orientationX.value = x; this.orientationY.value = y; this.orientationZ.value = z; }
    set channelCount(v) { v = v >>> 0; if (v > 2 || v < 1) throw domError(`Failed to set the 'channelCount' property on 'PannerNode': The channel count must be 1 or 2, not ${v}.`, 'NotSupportedError'); this[S].channelCount = v; }
    get channelCount() { return this[S].channelCount; }
    set channelCountMode(v) { v = String(v); if (v === 'max') throw domError("Failed to set the 'channelCountMode' property on 'PannerNode': 'max' is not allowed.", 'NotSupportedError'); if (v === 'clamped-max' || v === 'explicit') this[S].countMode = v; }
    get channelCountMode() { return this[S].countMode; }
  }

  class StereoPannerNode extends AudioNode {
    constructor(ctx, options) {
      const [n, o] = nodeOf(new.target, ctx, 'StereoPannerNode', 1, 1, options, { countMode: 'clamped-max' });
      param(n, 'pan', o, 0, -1, 1);
      applyChannels(n, o);
      return n;
    }
    get pan() { return this[S].pan; }
    set channelCount(v) { v = v >>> 0; if (v > 2 || v < 1) throw domError(`Failed to set the 'channelCount' property on 'StereoPannerNode': The channel count must be 1 or 2, not ${v}.`, 'NotSupportedError'); this[S].channelCount = v; }
    get channelCount() { return this[S].channelCount; }
    set channelCountMode(v) { v = String(v); if (v === 'max') throw domError("Failed to set the 'channelCountMode' property on 'StereoPannerNode': 'max' is not allowed.", 'NotSupportedError'); if (v === 'clamped-max' || v === 'explicit') this[S].countMode = v; }
    get channelCountMode() { return this[S].countMode; }
  }

  class WaveShaperNode extends AudioNode {
    constructor(ctx, options) {
      const [n, o] = nodeOf(new.target, ctx, 'WaveShaperNode', 1, 1, options);
      n[S].curve = null; n[S].oversample = 'none';
      if (o.curve !== undefined && o.curve !== null) n.curve = Float32Array.from(o.curve);
      if (o.oversample !== undefined) n.oversample = o.oversample;
      applyChannels(n, o);
      return n;
    }
    get curve() { return this[S].curve; }
    set curve(v) {
      if (v === null) { this[S].curve = null; return; }
      if (!(v instanceof Float32Array)) throw new TypeError("Failed to set the 'curve' property on 'WaveShaperNode': The provided value is not of type 'Float32Array'.");
      if (v.length < 2) throw domError(`Failed to set the 'curve' property on 'WaveShaperNode': The curve length provided (${v.length}) is less than the minimum bound (2).`, 'InvalidStateError');
      if (this[S].curve) throw domError("Failed to set the 'curve' property on 'WaveShaperNode': A curve has already been set.", 'InvalidStateError');
      this[S].curve = new Float32Array(v);
    }
    get oversample() { return this[S].oversample; }
    set oversample(v) { v = String(v); if (['none', '2x', '4x'].includes(v)) this[S].oversample = v; }
  }

  class ScriptProcessorNode extends AudioNode {
    constructor() { super(); ILLEGAL(); }
    get bufferSize() { return this[S].bufferSize; }
  }
  N.installHandlers(ScriptProcessorNode.prototype, ['audioprocess']);
  function makeScriptProcessor(ctx, size, inCh, outCh) {
    size >>>= 0; inCh >>>= 0; outCh >>>= 0;
    if (size === 0) size = 1024;
    if (![256, 512, 1024, 2048, 4096, 8192, 16384].includes(size)) throw domError(`Failed to execute 'createScriptProcessor' on 'BaseAudioContext': buffer size (${size}) must be 0 or a power of two between 256 and 16384.`, 'IndexSizeError');
    if (inCh === 0 && outCh === 0) throw domError("Failed to execute 'createScriptProcessor' on 'BaseAudioContext': number of input channels and output channels cannot both be zero.", 'IndexSizeError');
    if (inCh > 32 || outCh > 32) throw domError("Failed to execute 'createScriptProcessor' on 'BaseAudioContext': too many channels.", 'IndexSizeError');
    const n = Object.create(ScriptProcessorNode.prototype);
    initNode(n, ctx, 1, 1, undefined, { channelCount: inCh || 1, countMode: 'explicit' });
    n[S].bufferSize = size;
    n[S].fixedCount = 'NotSupportedError'; n[S].fixedMode = 'NotSupportedError';
    return n;
  }

  // AudioListener: the context's listener position and orientation.
  class AudioListener {
    constructor() { ILLEGAL(); }
    get positionX() { return this[S].positionX; }
    get positionY() { return this[S].positionY; }
    get positionZ() { return this[S].positionZ; }
    get forwardX() { return this[S].forwardX; }
    get forwardY() { return this[S].forwardY; }
    get forwardZ() { return this[S].forwardZ; }
    get upX() { return this[S].upX; }
    get upY() { return this[S].upY; }
    get upZ() { return this[S].upZ; }
    setPosition(x, y, z) { this.positionX.value = x; this.positionY.value = y; this.positionZ.value = z; }
    setOrientation(x, y, z, ux, uy, uz) { this.forwardX.value = x; this.forwardY.value = y; this.forwardZ.value = z; this.upX.value = ux; this.upY.value = uy; this.upZ.value = uz; }
  }
  function makeListener(ctx) {
    const l = Object.create(AudioListener.prototype);
    const st = {};
    for (const [k, d] of [['positionX', 0], ['positionY', 0], ['positionZ', 0], ['forwardX', 0], ['forwardY', 0], ['forwardZ', -1], ['upX', 0], ['upY', 1], ['upZ', 0]]) st[k] = newParam(ctx, d, -FLT_MAX, FLT_MAX);
    defineProperty(l, S, { value: st });
    return l;
  }

  // AudioWorklet: modules are evaluated with a registerProcessor() that
  // records each processor's parameter descriptors; processors never run.
  const Worklet = g.Worklet || class {};
  class AudioWorklet extends Worklet {
    constructor() { super(); ILLEGAL(); }
    addModule(url) {
      const ctx = this[S].ctx;
      let href;
      try { href = new g.URL(String(url), g.document ? g.document.baseURI : g.location.href).href; } catch (e) { return Promise.reject(domError('Invalid module URL.', 'SyntaxError')); }
      const loaded = N.workletLoad(href, 'audio');
      return new Promise((resolve, reject) => setTimeout(() => (loaded === null ? reject(domError('Unable to load a worklet\'s module.', 'AbortError')) : resolve(loaded)), 0)).then((src) => {
        const registry = ctx[S].processors;
        const registerProcessor = (name, proc) => {
          name = String(name);
          if (name === '') throw domError('The processor name is empty.', 'NotSupportedError');
          if (registry.has(name)) throw domError(`A processor named '${name}' is already registered.`, 'NotSupportedError');
          if (typeof proc !== 'function') throw new TypeError('The processor is not a constructor.');
          const descriptors = proc.parameterDescriptors;
          registry.set(name, descriptors ? Array.from(descriptors) : []);
        };
        class AudioWorkletProcessor { constructor() { this.port = new g.MessageChannel().port1; } }
        try {
          N.workletFunction('registerProcessor, AudioWorkletProcessor, sampleRate, currentTime, currentFrame', src, href)(registerProcessor, AudioWorkletProcessor, ctx.sampleRate, 0, 0);
        } catch (e) {
          // Module syntax or worklet-only globals: register the names only.
          for (const m of src.matchAll(/registerProcessor\s*\(\s*(['"`])([^'"`]+)\1/g)) if (!registry.has(m[2])) registry.set(m[2], []);
        }
      });
    }
  }
  function makeWorklet(ctx) {
    const w = Object.create(AudioWorklet.prototype);
    defineProperty(w, S, { value: { ctx } });
    return w;
  }

  class AudioParamMap {
    constructor() { ILLEGAL(); }
    get size() { return this[S].size; }
    get(k) { return this[S].get(String(k)); }
    has(k) { return this[S].has(String(k)); }
    entries() { return this[S].entries(); }
    keys() { return this[S].keys(); }
    values() { return this[S].values(); }
    forEach(cb, thisArg) { for (const [k, v] of this[S]) cb.call(thisArg, v, k, this); }
  }
  defineProperty(AudioParamMap.prototype, Symbol.iterator, { value: AudioParamMap.prototype.entries, writable: true, configurable: true });

  class AudioWorkletNode extends AudioNode {
    constructor(ctx, name, options) {
      checkCtx(ctx, 'AudioWorkletNode');
      if (arguments.length < 2) throw new TypeError("Failed to construct 'AudioWorkletNode': 2 arguments required.");
      name = String(name);
      const o = dict(options, 'AudioWorkletNode');
      const descriptors = ctx[S].processors.get(name);
      if (!descriptors) throw domError(`Failed to construct 'AudioWorkletNode': AudioWorkletNode cannot be created: The node name '${name}' is not defined in AudioWorkletGlobalScope.`, 'InvalidStateError');
      const inputs = o.numberOfInputs === undefined ? 1 : o.numberOfInputs >>> 0;
      const outputs = o.numberOfOutputs === undefined ? 1 : o.numberOfOutputs >>> 0;
      if (inputs === 0 && outputs === 0) throw domError("Failed to construct 'AudioWorkletNode': AudioWorkletNode cannot be created: number of inputs and outputs cannot be both zero.", 'NotSupportedError');
      if (o.outputChannelCount !== undefined) {
        const counts = Array.from(o.outputChannelCount, (v) => v >>> 0);
        if (counts.some((c) => c < 1 || c > 32)) throw domError("Failed to construct 'AudioWorkletNode': AudioWorkletNode cannot be created: invalid output channel count.", 'NotSupportedError');
        if (counts.length !== outputs) throw domError("Failed to construct 'AudioWorkletNode': AudioWorkletNode cannot be created: outputChannelCount must match numberOfOutputs.", 'IndexSizeError');
      }
      const n = Object.create(new.target.prototype);
      initNode(n, ctx, inputs, outputs);
      applyChannels(n, o);
      const values = o.parameterData || {};
      const params = new Map();
      for (const d of descriptors) {
        const dflt = d.defaultValue === undefined ? 0 : +d.defaultValue;
        const p = newParam(ctx, values[d.name] !== undefined ? +values[d.name] : dflt, d.minValue === undefined ? -FLT_MAX : +d.minValue, d.maxValue === undefined ? FLT_MAX : +d.maxValue);
        p[S].dflt = dflt;
        if (d.automationRate === 'k-rate') p[S].rateMode = 'k-rate';
        params.set(String(d.name), p);
      }
      const map = Object.create(AudioParamMap.prototype);
      defineProperty(map, S, { value: params });
      n[S].parameters = map;
      n[S].port = new g.MessageChannel().port1;
      return n;
    }
    get parameters() { return this[S].parameters; }
    get port() { return this[S].port; }
  }
  N.installHandlers(AudioWorkletNode.prototype, ['processorerror']);

  // Events.
  class OfflineAudioCompletionEvent extends Event {
    constructor(type, init) {
      if (arguments.length < 2) throw new TypeError("Failed to construct 'OfflineAudioCompletionEvent': 2 arguments required.");
      if (!init || !(init.renderedBuffer instanceof AudioBuffer)) throw new TypeError("Failed to construct 'OfflineAudioCompletionEvent': required member renderedBuffer is not an AudioBuffer.");
      super(type, init);
      defineProperty(this, S, { value: { renderedBuffer: init.renderedBuffer } });
    }
    get renderedBuffer() { return this[S].renderedBuffer; }
  }
  class AudioProcessingEvent extends Event {
    constructor(type, init) {
      if (arguments.length < 2) throw new TypeError("Failed to construct 'AudioProcessingEvent': 2 arguments required.");
      for (const k of ['inputBuffer', 'outputBuffer']) if (!init || !(init[k] instanceof AudioBuffer)) throw new TypeError(`Failed to construct 'AudioProcessingEvent': required member ${k} is not an AudioBuffer.`);
      if (init.playbackTime === undefined) throw new TypeError("Failed to construct 'AudioProcessingEvent': required member playbackTime is undefined.");
      super(type, init);
      defineProperty(this, S, { value: { playbackTime: num(init.playbackTime, 0, 'double'), inputBuffer: init.inputBuffer, outputBuffer: init.outputBuffer } });
    }
    get playbackTime() { return this[S].playbackTime; }
    get inputBuffer() { return this[S].inputBuffer; }
    get outputBuffer() { return this[S].outputBuffer; }
  }

  const EXTRA = [['AnalyserNode', AnalyserNode], ['BiquadFilterNode', BiquadFilterNode], ['ChannelMergerNode', ChannelMergerNode], ['ChannelSplitterNode', ChannelSplitterNode],
    ['ConstantSourceNode', ConstantSourceNode], ['ConvolverNode', ConvolverNode], ['DelayNode', DelayNode], ['DynamicsCompressorNode', DynamicsCompressorNode],
    ['IIRFilterNode', IIRFilterNode], ['MediaElementAudioSourceNode', MediaElementAudioSourceNode], ['MediaStreamAudioSourceNode', MediaStreamAudioSourceNode],
    ['MediaStreamTrackAudioSourceNode', MediaStreamTrackAudioSourceNode], ['MediaStreamAudioDestinationNode', MediaStreamAudioDestinationNode], ['PeriodicWave', PeriodicWave],
    ['PannerNode', PannerNode], ['StereoPannerNode', StereoPannerNode], ['WaveShaperNode', WaveShaperNode], ['ScriptProcessorNode', ScriptProcessorNode],
    ['AudioListener', AudioListener], ['AudioWorklet', AudioWorklet], ['AudioParamMap', AudioParamMap], ['AudioWorkletNode', AudioWorkletNode],
    ['OfflineAudioCompletionEvent', OfflineAudioCompletionEvent], ['AudioProcessingEvent', AudioProcessingEvent]];
  for (const [n, C] of EXTRA) tag(C, n);

  // Node constructors taking the context first (`new GainNode(ctx)`)
  // already work; the AudioNode bases are not constructible.
  for (const [n, C] of [['AudioBuffer', AudioBuffer], ['AudioParam', AudioParam], ['AudioNode', AudioNode], ['AudioDestinationNode', AudioDestinationNode], ['GainNode', GainNode], ['AudioScheduledSourceNode', AudioScheduledSourceNode], ['AudioBufferSourceNode', AudioBufferSourceNode], ['OscillatorNode', OscillatorNode], ['BaseAudioContext', BaseAudioContext], ['AudioContext', AudioContext], ['OfflineAudioContext', OfflineAudioContext], ...EXTRA]) define(n, C);
  define('webkitAudioContext', AudioContext);
})
