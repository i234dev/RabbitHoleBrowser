// The realm owns every live value between registration and first use. Only
// bytecode is shared between realms. Keep page changes to sibling exports
// (including deletion) and never put private bindings back on the global.
(function () {
  'use strict';
  const g = globalThis, N = g.__rhNative;
  const { defineProperty, getOwnPropertyDescriptor, create } = Object;
  const bindings = {
    g, N, Event, EventTarget, DOMException, Symbol, WeakMap, Map, Set,
    defineProperty, getOwnPropertyDescriptor, entries: Object.entries, ownKeys: Reflect.ownKeys,
    setTimeout, clearTimeout, queueMicrotask, HTMLCanvasElementC: g.HTMLCanvasElement,
    invoke: Reflect.apply, UniformFloats: Float32Array, UniformInts: Int32Array,
    cloneCodec: g.__rhClone, stringify: JSON.stringify, parse: JSON.parse,
    uniformLength: getOwnPropertyDescriptor(Object.getPrototypeOf(Float32Array.prototype), 'length').get,
    truncateOffset: Math.trunc, finiteOffset: Number.isFinite,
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
      const readonly = key === 'indexedDB';
      defineProperty(target, key, {
        __proto__: null, get, configurable: true, enumerable: readonly,
        set: readonly ? undefined : function (value) {
          defineProperty(this, key, { __proto__: null, value, configurable: true, writable: true, enumerable: this !== target });
        },
      });
    }
    return load;
  }
  register('urlpattern', 'URLPattern');
  register('idb', 'IDBFactory IDBDatabase IDBTransaction IDBObjectStore IDBIndex IDBCursor IDBCursorWithValue IDBKeyRange IDBRequest IDBOpenDBRequest IDBRecord indexedDB');
  register('webgl', 'WebGLObject WebGL2RenderingContext WebGLVertexArrayObject WebGLRenderingContext WebGLShader WebGLProgram WebGLBuffer WebGLTexture WebGLFramebuffer WebGLRenderbuffer WebGLUniformLocation WebGLActiveInfo WebGLShaderPrecisionFormat WebGLContextEvent',
    'makeWebGLContext resizeWebGLSurface webglSurfacePresented');
  if (N.waVoiceCreate)
    register('webaudio', 'AudioBuffer AudioParam AudioNode AudioDestinationNode GainNode AudioScheduledSourceNode AudioBufferSourceNode OscillatorNode BaseAudioContext AudioContext OfflineAudioContext webkitAudioContext');
  // CSS Typed OM: the Element / CSSStyleRule members and the CSS.<unit>()
  // factories are installed now and load the module when used.
  const typedom = register('typedom', 'CSSStyleValue CSSNumericValue CSSUnitValue CSSMathValue CSSMathSum CSSMathProduct CSSMathNegate CSSMathInvert CSSMathMin CSSMathMax CSSMathClamp CSSNumericArray CSSKeywordValue CSSUnparsedValue CSSVariableReferenceValue CSSImageValue CSSTransformValue CSSTransformComponent CSSTranslate CSSRotate CSSScale CSSSkew CSSSkewX CSSSkewY CSSPerspective CSSMatrixComponent StylePropertyMapReadOnly StylePropertyMap');
  const typedomHooks = () => typedom().__hooks;
  if (g.Element) {
    defineProperty(g.Element.prototype, 'attributeStyleMap', {
      __proto__: null, get: getOwnPropertyDescriptor({ get attributeStyleMap() { return typedomHooks().styleMap(this); } }, 'attributeStyleMap').get, configurable: true, enumerable: true,
    });
    defineProperty(g.Element.prototype, 'computedStyleMap', {
      __proto__: null, value: function computedStyleMap() { return typedomHooks().computedStyleMap(this); }, writable: true, configurable: true,
    });
  }
  if (g.CSSStyleRule) {
    defineProperty(g.CSSStyleRule.prototype, 'styleMap', {
      __proto__: null, get: getOwnPropertyDescriptor({ get styleMap() { return typedomHooks().styleMap(this); } }, 'styleMap').get, configurable: true, enumerable: true,
    });
  }
  if (g.CSS) {
    // (Units in the order typedom.js lists them.)
    const unit = (name) => function (value) { return typedomHooks().unit(name, value); };
    for (const name of 'number percent em rem ex rex cap rcap ch rch ic ric lh rlh vw svw lvw dvw vh svh lvh dvh vi svi lvi dvi vb svb lvb dvb vmin svmin lvmin dvmin vmax svmax lvmax dvmax cqw cqh cqi cqb cqmin cqmax cm mm Q in pt pc px deg grad rad turn s ms Hz kHz dpi dpcm dppx x fr'.split(' '))
      defineProperty(g.CSS, name, { __proto__: null, value: unit(name), writable: true, configurable: true, enumerable: true });
  }
  if (!N.workerInfo())
    register('webrtc', 'RTCSessionDescription RTCIceCandidate RTCPeerConnectionIceEvent RTCPeerConnectionIceErrorEvent RTCError RTCErrorEvent RTCCertificate RTCStatsReport RTCIceTransport RTCIceCandidatePair RTCDtlsTransport RTCSctpTransport RTCDataChannel RTCDataChannelEvent RTCPeerConnection');
})();
