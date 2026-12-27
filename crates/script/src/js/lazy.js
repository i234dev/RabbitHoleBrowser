// The realm owns every live value between registration and first use. Only
// bytecode is shared between realms. Keep page changes to sibling exports
// (including deletion) and never put private bindings back on the global.
(function () {
  'use strict';
  const g = globalThis, N = g.__rhNative;
  const { defineProperty, getOwnPropertyDescriptor, create } = Object;
  const uncurry = Function.prototype.bind.bind(Function.prototype.call);
  const hasOwn = uncurry(Object.prototype.hasOwnProperty);
  const bindings = {
    // For modules that handle the encoded form of messages: they run after
    // page scripts, so they cannot look these up themselves.
    mapGet: uncurry(Map.prototype.get), mapSet: uncurry(Map.prototype.set),
    mapForEach: uncurry(Map.prototype.forEach), setForEach: uncurry(Set.prototype.forEach),
    structuredCopy: g.structuredClone,
    g, N, Event, EventTarget, DOMException, Symbol, WeakMap, WeakRef: g.WeakRef, Map, Set, Promise,
    AbortController, AbortSignal, assign: Object.assign, keys: Object.keys, hasOwn,
    getComputedStyle: g.getComputedStyle, checkVisibility: g.Element.prototype.checkVisibility,
    Element: g.Element, Document: g.Document, ShadowRoot: g.ShadowRoot, construct: Reflect.construct,
    split: uncurry(String.prototype.split), arrayMap: uncurry(Array.prototype.map), concat: uncurry(Array.prototype.concat),
    defineProperty, getOwnPropertyDescriptor, entries: Object.entries, ownKeys: Reflect.ownKeys,
    setTimeout, clearTimeout, queueMicrotask, HTMLCanvasElementC: g.HTMLCanvasElement,
    HTMLImageElementC: g.HTMLImageElement, HTMLVideoElementC: g.HTMLVideoElement,
    invoke: Reflect.apply, UniformFloats: Float32Array, UniformInts: Int32Array,
    cloneCodec: g.__rhClone, stringify: JSON.stringify, parse: JSON.parse,
    uniformLength: getOwnPropertyDescriptor(Object.getPrototypeOf(Float32Array.prototype), 'length').get,
    truncateOffset: Math.trunc, finiteOffset: Number.isFinite,
    create, PixelView: Uint8ClampedArray, ByteView: Uint8Array,
  };
  function register(module, globals, hooks = '') {
    const names = globals.split(' ');
    const firstHook = names.length;
    if (hooks) names.push(...hooks.split(' '));
    const getters = [];
    let values;
    let loading = false;
    function load() {
      if (values) return values;
      if (loading) throw new TypeError('Recursive initialization of ' + module);
      loading = true;
      try {
        const exports = create(null);
        const initialize = N.lazyInitializer(module);
        initialize(bindings, exports);
        N.webidlEnumerable(undefined, exports);
        for (let i = 0; i < names.length; ++i) {
          const key = names[i], target = i < firstHook ? g : N;
          const desc = getOwnPropertyDescriptor(target, key);
          if (desc && desc.configurable && desc.get === getters[i])
            defineProperty(target, key, getOwnPropertyDescriptor(exports, key));
        }
        values = exports;
        return values;
      } finally {
        loading = false;
      }
    }
    for (let i = 0; i < names.length; ++i) {
      const key = names[i], target = i < firstHook ? g : N;
      const get = function () { return load()[key]; };
      getters.push(get);
      const readonly = key === 'indexedDB' || key === 'trustedTypes';
      defineProperty(target, key, {
        __proto__: null, get, configurable: true, enumerable: readonly,
        set: readonly ? undefined : function (value) {
          defineProperty(this, key, { __proto__: null, value, configurable: true, writable: true, enumerable: this !== target });
        },
      });
    }
    load.loaded = () => values !== undefined;
    return load;
  }
  const hidden = (o, k, v) => defineProperty(o, k, { __proto__: null, value: v, writable: true, configurable: true });
  // Fetch and structured clone need to recognise a stream from another
  // realm without building all of Streams for an ordinary request or message.
  const key = N.agentSymbol('streams.stream');
  function streamSlot(v) {
    if (v == null || (typeof v !== 'object' && typeof v !== 'function') || !hasOwn(v, key)) return;
    const slot = v[key];
    if (slot !== null && typeof slot === 'object') return slot;
  }
  hidden(N, 'isReadableStream', v => streamSlot(v)?.k === 'RS');
  const taByName = { Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array };
  if (typeof Float16Array !== 'undefined') taByName.Float16Array = Float16Array;
  bindings.streams = {
    key, slot: streamSlot, objToString: Object.prototype.toString, getPrototypeOf: Object.getPrototypeOf,
    PThen: Promise.prototype.then, PResolve: Promise.resolve, PReject: Promise.reject, PAll: Promise.all,
    ArrayBuffer, abTransfer: ArrayBuffer.prototype.transfer, abSlice: ArrayBuffer.prototype.slice,
    detachedGetter: getOwnPropertyDescriptor(ArrayBuffer.prototype, 'detached')?.get,
    DataViewC: DataView, isView: ArrayBuffer.isView, taByName,
    taNameGetter: getOwnPropertyDescriptor(Object.getPrototypeOf(Uint8Array.prototype), Symbol.toStringTag).get,
  };
  register('streams', 'ReadableStream ReadableStreamDefaultReader ReadableStreamBYOBReader ReadableStreamDefaultController ReadableByteStreamController ReadableStreamBYOBRequest WritableStream WritableStreamDefaultWriter WritableStreamDefaultController TransformStream TransformStreamDefaultController ByteLengthQueuingStrategy CountQueuingStrategy TextEncoderStream TextDecoderStream CompressionStream DecompressionStream', 'streamHooks');
  const observable = register('observable', 'Observable Subscriber');
  hidden(EventTarget.prototype, 'when', function when(type, options) {
    return observable().__when(this, type, options);
  });
  // The host keeps the document clock even without Web Animations. The
  // script frame hook is only needed after an animation can exist in JS.
  const animations = register('animations', 'AnimationTimeline ScrollTimeline ViewTimeline DocumentTimeline AnimationEffect KeyframeEffect Animation CSSAnimation CSSTransition ShadowAnimation AnimationPlaybackEvent', 'makeAnimationTimeline');
  hidden(g.Element.prototype, 'animate', function animate(keyframes, options = undefined) {
    return bindings.invoke(animations().__animate, this, arguments);
  });
  for (const [C, op] of [[g.Element, '__elementAnimations'], [g.Document, '__documentAnimations'], [g.ShadowRoot, '__shadowAnimations']]) {
    if (C) hidden(C.prototype, 'getAnimations', function getAnimations() {
      return bindings.invoke(animations()[op], this, arguments);
    });
  }
  defineProperty(g.Document.prototype, 'timeline', getOwnPropertyDescriptor({
    get timeline() {
      if (!(this instanceof bindings.Document)) throw new TypeError('Illegal invocation');
      return animations().__timeline;
    },
  }, 'timeline'));
  const transitions = register('view_transitions', 'ViewTransition ViewTransitionTypeSet');
  for (const [C, iface] of [[g.Document, 'Document'], [g.Element, 'Element']]) {
    const members = {
      startViewTransition() {
        if (!(this instanceof C)) throw new TypeError('Illegal invocation');
        return transitions().__start(this, arguments[0], iface);
      },
      get activeViewTransition() {
        if (!(this instanceof C)) throw new TypeError('Illegal invocation');
        return transitions.loaded() ? transitions().__active(this) : null;
      },
    };
    for (const name of ['startViewTransition', 'activeViewTransition'])
      defineProperty(C.prototype, name, getOwnPropertyDescriptor(members, name));
  }
  register('urlpattern', 'URLPattern');
  register('reporting', 'ReportingObserver');
  if (g.WebSocket) register('websocketstream', 'WebSocketStream WebSocketError');
  register('idb', 'IDBFactory IDBDatabase IDBTransaction IDBObjectStore IDBIndex IDBCursor IDBCursorWithValue IDBKeyRange IDBRequest IDBOpenDBRequest IDBRecord indexedDB');
  register('webgl', 'WebGLObject WebGL2RenderingContext WebGLVertexArrayObject WebGLSampler WebGLQuery WebGLSync WebGLTransformFeedback WebGLRenderingContext WebGLShader WebGLProgram WebGLBuffer WebGLTexture WebGLFramebuffer WebGLRenderbuffer WebGLUniformLocation WebGLActiveInfo WebGLShaderPrecisionFormat WebGLContextEvent',
    'makeWebGLContext resizeWebGLSurface webglSurfacePresented');
  if (N.waVoiceCreate)
    register('webaudio', 'AudioBuffer AudioParam AudioNode AudioDestinationNode GainNode AudioScheduledSourceNode AudioBufferSourceNode OscillatorNode BaseAudioContext AudioContext OfflineAudioContext webkitAudioContext AnalyserNode BiquadFilterNode ChannelMergerNode ChannelSplitterNode ConstantSourceNode ConvolverNode DelayNode DynamicsCompressorNode IIRFilterNode MediaElementAudioSourceNode MediaStreamAudioSourceNode MediaStreamTrackAudioSourceNode MediaStreamAudioDestinationNode PeriodicWave PannerNode StereoPannerNode WaveShaperNode ScriptProcessorNode AudioListener AudioWorklet AudioParamMap AudioWorkletNode OfflineAudioCompletionEvent AudioProcessingEvent');
  // CSS Typed OM: the Element / CSSStyleRule members and the CSS.<unit>()
  // factories are installed now and load the module when used.
  const typedom = register('typedom', 'CSSStyleValue CSSNumericValue CSSUnitValue CSSMathValue CSSMathSum CSSMathProduct CSSMathNegate CSSMathInvert CSSMathMin CSSMathMax CSSMathClamp CSSNumericArray CSSKeywordValue CSSColorValue CSSRGB CSSHSL CSSHWB CSSLab CSSLCH CSSOKLab CSSOKLCH CSSColor CSSUnparsedValue CSSVariableReferenceValue CSSImageValue CSSTransformValue CSSTransformComponent CSSTranslate CSSRotate CSSScale CSSSkew CSSSkewX CSSSkewY CSSPerspective CSSMatrixComponent StylePropertyMapReadOnly StylePropertyMap');
  const typedomHooks = () => typedom().__hooks;
  // (An interface prototype object is not an instance of its interface.)
  const element = (o) => {
    if (o?.nodeType !== 1) throw new TypeError('Illegal invocation');
    return o;
  };
  const styleRule = (o) => {
    if (!(o instanceof g.CSSStyleRule) || o === g.CSSStyleRule.prototype) throw new TypeError('Illegal invocation');
    return o;
  };
  if (g.Element) {
    // (ElementCSSInlineStyle: the elements that have `style`.)
    for (const C of [g.HTMLElement, g.SVGElement, g.MathMLElement].filter(Boolean)) {
      defineProperty(C.prototype, 'attributeStyleMap', {
        __proto__: null, get: getOwnPropertyDescriptor({ get attributeStyleMap() { return typedomHooks().styleMap(element(this)); } }, 'attributeStyleMap').get, configurable: true, enumerable: true,
      });
    }
    defineProperty(g.Element.prototype, 'computedStyleMap', {
      __proto__: null, value: function computedStyleMap() { return typedomHooks().computedStyleMap(element(this)); }, writable: true, configurable: true,
    });
  }
  if (g.CSSStyleRule) {
    defineProperty(g.CSSStyleRule.prototype, 'styleMap', {
      __proto__: null, get: getOwnPropertyDescriptor({ get styleMap() { return typedomHooks().styleMap(styleRule(this)); } }, 'styleMap').get, configurable: true, enumerable: true,
    });
  }
  if (g.CSS) {
    // (Units in the order typedom.js lists them.)
    const unit = (name) => function (value) { return typedomHooks().unit(name, value); };
    for (const name of 'number percent em rem ex rex cap rcap ch rch ic ric lh rlh vw svw lvw dvw vh svh lvh dvh vi svi lvi dvi vb svb lvb dvb vmin svmin lvmin dvmin vmax svmax lvmax dvmax cqw cqh cqi cqb cqmin cqmax cm mm Q in pt pc px deg grad rad turn s ms Hz kHz dpi dpcm dppx x fr'.split(' '))
      defineProperty(g.CSS, name, { __proto__: null, value: unit(name), writable: true, configurable: true, enumerable: true });
  }
  // Canvas 2D, OffscreenCanvas, ImageData / ImageBitmap: the
  // HTMLCanvasElement members, createImageBitmap and the clone codec
  // entries are installed now and load the module when used.
  const canvas = register('canvas', 'CanvasRenderingContext2D OffscreenCanvasRenderingContext2D OffscreenCanvas CanvasGradient CanvasPattern Path2D ImageData ImageBitmap ImageBitmapRenderingContext TextMetrics',
    'svgPathPolys measureText canvasMarkDirty canvasRefresh');
  const canvasHooks = () => canvas().__hooks;
  const invoke = Reflect.apply;
  const CE = g.HTMLCanvasElement;
  if (CE) {
    hidden(CE.prototype, 'getContext', function getContext(type, attrs = {}) { return invoke(canvasHooks().getContext, this, arguments); });
    // Setting either reflected dimension clears an existing bitmap.
    for (const dimension of ['width', 'height']) {
      const descriptor = getOwnPropertyDescriptor(CE.prototype, dimension);
      if (descriptor && descriptor.set) defineProperty(CE.prototype, dimension, {
        ...descriptor,
        set(value) {
          descriptor.set.call(this, value);
          if (canvas.loaded()) canvasHooks().dimensionSet(this);
        },
      });
    }
    hidden(CE.prototype, 'toDataURL', function toDataURL(type, quality) { return invoke(canvasHooks().toDataURL, this, arguments); });
    hidden(CE.prototype, 'toBlob', function toBlob(cb, type, quality) { return invoke(canvasHooks().toBlob, this, arguments); });
    // (No streams yet, but a canvas that may not be read gives none either.)
    hidden(CE.prototype, 'captureStream', function () { if (canvas.loaded()) canvasHooks().checkCapture(this); return null; });
  }
  hidden(g, 'createImageBitmap', function createImageBitmap(source, ...rest) { return invoke(canvasHooks().createImageBitmap, this, arguments); });
  const codec = bindings.cloneCodec;
  if (codec?.transferables) {
    codec.transferables.push({
      is(v) {
        const kind = streamSlot(v)?.k;
        return kind === 'RS' || kind === 'WS' || kind === 'TS';
      },
      check: v => N.streamHooks.checkTransferable(v),
      take: v => N.streamHooks.takeTransferable(v),
    });
    codec.platform.push({ kind: 'xfer', encode: () => null, decode: id => N.streamHooks.receiveTransferable(id) });
  }
  if (codec) {
    // (Only canvases and bitmaps of a loaded module exist to be sent.)
    // (Loading replaces these with the module's.)
    for (const k of ['canvasSize', 'checkCanvasTransfer', 'detachCanvas', 'receiveCanvas'])
      codec[k] = (x) => { canvas(); return codec[k](x); };
    if (codec.platform) for (const [i, kind] of [[0, 'ImageData'], [1, 'ImageBitmap']]) codec.platform.push({
      kind,
      encode: (v) => (canvas.loaded() ? canvasHooks().platform[i].encode(v) : null),
      decode: (r) => canvasHooks().platform[i].decode(r),
    });
  }
  register('trustedtypes', 'TrustedHTML TrustedScript TrustedScriptURL TrustedTypePolicy TrustedTypePolicyFactory TrustedHTMLParserOptions trustedTypes',
    'ttString ttInput ttOptions ttAttribute ttWrite');
  if (!N.workerInfo())
    register('sanitizer', 'Sanitizer', 'sanitizerConfig sanitizeCreated sanitizeTree');
  if (!N.workerInfo())
    register('webrtc', 'RTCSessionDescription RTCIceCandidate RTCPeerConnectionIceEvent RTCPeerConnectionIceErrorEvent RTCError RTCErrorEvent RTCCertificate RTCStatsReport RTCIceTransport RTCIceCandidatePair RTCDtlsTransport RTCSctpTransport RTCDataChannel RTCDataChannelEvent RTCPeerConnection');
})();
