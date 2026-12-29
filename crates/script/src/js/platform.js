// Window / Navigator level APIs: Permissions, Notifications, Storage
// manager, Geolocation, Screen orientation, Clipboard, Web Locks,
// Scheduling, Trusted Types, Fullscreen, VisualViewport, MediaQueryList
// change events, BarProp, External, plugins, Origin, UserActivation,
// CloseWatcher, DataTransfer, document.all, CSSOM View extras, console.
(function () {
  'use strict';
  // The engine's own timers, bound now: internal tasks (port messages,
  // idle callbacks, observer deliveries, ...) must not go through a page's
  // replacement of these globals, which may wrap, delay or drop them.
  const { setTimeout, clearTimeout, setInterval, clearInterval, requestAnimationFrame, cancelAnimationFrame, queueMicrotask } = globalThis;
  const g = globalThis;
  const N = g.__rhNative;
  const defineWindowProperty = Object.defineProperty;
  // Window [Replaceable] setters create an own data property (Web IDL).
  // (`this` of a window member: another frame's window counts.)
  const isWindow = (o) => o === null || o === undefined || o === g || o.window === o;
  const replaceableWindowValue = (name, value) => defineWindowProperty(g, name, {
    get: Object.defineProperty(function () {
      if (!isWindow(this)) throw new TypeError('Illegal invocation');
      return value;
    }, 'name', { value: 'get ' + name, configurable: true }),
    set(value) {
      const receiver = this === null || this === undefined ? g : this;
      if (receiver !== g) throw new TypeError('Illegal invocation');
      defineWindowProperty(receiver, name, { __proto__: null, value, writable: true, enumerable: true, configurable: true });
    },
    configurable: true, enumerable: true,
  });
  const define = (name, value) => Object.defineProperty(g, name, { value, writable: true, configurable: true });
  const hidden = (o, k, v) => Object.defineProperty(o, k, { value: v, writable: true, configurable: true });
  const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const S = Symbol('platform');
  const ILLEGAL = () => { throw new TypeError('Illegal constructor'); };
  const domError = (msg, name) => new g.DOMException(msg, name);
  const make = (C, state) => { const o = Object.create(C.prototype); hidden(o, S, state || {}); return o; };
  const nav = g.navigator;
  const brandNav = (get, name) => g.__rhNative.branded(g.Navigator, get, 'get', name);
  const setNav = (name, value) => { try { delete nav[name]; } catch (e) {} Object.defineProperty(g.Navigator.prototype, name, { get: brandNav(function () { return value; }, name), configurable: true, enumerable: true }); };
  const named = g.__rhNative.named;
  const method = (C, name, fn, force) => { if (C && (force || !Object.prototype.hasOwnProperty.call(C.prototype, name))) hidden(C.prototype, name, named(fn, name)); };
  const acc = (C, name, get, set) => { if (C && !Object.prototype.hasOwnProperty.call(C.prototype, name)) Object.defineProperty(C.prototype, name, { get: get && globalThis.__rhNative.branded(C, get, 'get', name), set: set && globalThis.__rhNative.branded(C, set, 'set', name), configurable: true, enumerable: true }); };
  // Navigator members are accessors and operations of Navigator.prototype
  // (Web IDL), not own properties of navigator: consent managers and
  // fingerprinting guards read Object.getOwnPropertyDescriptor(
  // Navigator.prototype, 'languages').get and crash on undefined.
  for (const k of Object.getOwnPropertyNames(nav)) {
    const d = Object.getOwnPropertyDescriptor(nav, k);
    if (!d || !d.configurable) continue;
    if (!Object.prototype.hasOwnProperty.call(g.Navigator.prototype, k)) {
      let nd;
      if (d.get || d.set) nd = { get: d.get && brandNav(d.get, k), set: d.set, configurable: true, enumerable: true };
      else if (typeof d.value === 'function') nd = { value: d.value, writable: true, configurable: true, enumerable: true };
      else { const v = d.value; nd = { get: brandNav(function () { return v; }, k), configurable: true, enumerable: true }; }
      Object.defineProperty(g.Navigator.prototype, k, nd);
    }
    delete nav[k];
  }

  // ----------------------------------------------------------- Permissions
  const PERMS = { geolocation: 'denied', notifications: 'denied', push: 'denied', midi: 'denied', camera: 'denied', microphone: 'denied', 'background-fetch': 'denied', 'background-sync': 'granted', 'persistent-storage': 'denied', 'screen-wake-lock': 'denied', 'storage-access': 'granted', 'clipboard-read': 'denied', 'clipboard-write': 'granted', 'local-fonts': 'denied', 'idle-detection': 'denied', 'window-management': 'denied', accelerometer: 'granted', gyroscope: 'granted', magnetometer: 'granted', 'payment-handler': 'denied', 'display-capture': 'denied', 'ambient-light-sensor': 'denied', bluetooth: 'denied', nfc: 'denied', 'speaker-selection': 'denied', 'top-level-storage-access': 'denied', 'system-wake-lock': 'denied', 'device-info': 'denied', 'accessibility-events': 'denied', 'periodic-background-sync': 'denied',
    'local-network': 'denied', 'loopback-network': 'denied' };
  // A decision stored for this profile (the embedder, or a test driver's
  // set_permission) overrides the engine default.
  const permState = (name) => { const o = N.permissionOverride(name); return o === undefined ? PERMS[name] : o; };
  const permStatuses = [];
  hidden(g, '__rhPermissionChanged', function (name) {
    for (let i = permStatuses.length - 1; i >= 0; i--) {
      const st = permStatuses[i].deref();
      if (!st) { permStatuses.splice(i, 1); continue; }
      const state = st[S];
      if (state.name !== name) continue;
      const next = permState(name);
      if (next !== state.state) { state.state = next; setTimeout(() => st.dispatchEvent(new Event('change')), 0); }
    }
  });
  class PermissionStatus extends g.EventTarget {
    constructor() { super(); ILLEGAL(); }
    get state() {
      const { name, state } = this[S];
      // A network grant can change in another window of this profile.
      return name === 'local-network' || name === 'loopback-network' ? permState(name) : state;
    }
    get name() { return this[S].name; }
  }
  tag(PermissionStatus, 'PermissionStatus');
  N.installHandlers(PermissionStatus.prototype, ['change']);
  class Permissions {
    constructor() { ILLEGAL(); }
    query(desc) {
      if (!desc || typeof desc.name !== 'string') return Promise.reject(new TypeError("Failed to execute 'query' on 'Permissions': Failed to read the 'name' property from 'PermissionDescriptor': Required member is undefined."));
      if (!(desc.name in PERMS)) return Promise.reject(new TypeError(`Failed to execute 'query' on 'Permissions': The provided value '${desc.name}' is not a valid enum value of type PermissionName.`));
      const status = make(PermissionStatus, { state: permState(desc.name), name: desc.name });
      permStatuses.push(new WeakRef(status));
      return Promise.resolve(status);
    }
    request(desc) { return this.query(desc); }
    revoke(desc) { return this.query(desc); }
  }
  tag(Permissions, 'Permissions');
  define('PermissionStatus', PermissionStatus);
  define('Permissions', Permissions);
  setNav('permissions', make(Permissions));

  // -------------------------------------------------------- StorageManager
  class StorageManager {
    constructor() { ILLEGAL(); }
    estimate() { return Promise.resolve().then(() => N.storageEstimate()); }
    persist() { return Promise.resolve().then(() => N.storagePersisted()); }
    persisted() { return Promise.resolve().then(() => N.storagePersisted()); }
    getDirectory() { return Promise.reject(domError('The Origin Private File System is not available.', 'SecurityError')); }
  }
  tag(StorageManager, 'StorageManager');
  define('StorageManager', StorageManager);
  setNav('storage', make(StorageManager));

  // ------------------------------------------------------------ Geolocation
  class GeolocationPositionError {
    constructor() { ILLEGAL(); }
    get code() { return this[S].code; }
    get message() { return this[S].message; }
  }
  for (const [k, v] of Object.entries({ PERMISSION_DENIED: 1, POSITION_UNAVAILABLE: 2, TIMEOUT: 3 })) { Object.defineProperty(GeolocationPositionError, k, { value: v, enumerable: true }); Object.defineProperty(GeolocationPositionError.prototype, k, { value: v, enumerable: true }); }
  tag(GeolocationPositionError, 'GeolocationPositionError');
  class GeolocationCoordinates { constructor() { ILLEGAL(); } toJSON() { const o = {}; for (const k of COORDS) o[k] = this[k]; return o; } }
  const COORDS = ['accuracy', 'latitude', 'longitude', 'altitude', 'altitudeAccuracy', 'heading', 'speed'];
  for (const k of COORDS) Object.defineProperty(GeolocationCoordinates.prototype, k, { get() { return this[S][k] ?? null; }, configurable: true, enumerable: true });
  tag(GeolocationCoordinates, 'GeolocationCoordinates');
  class GeolocationPosition { constructor() { ILLEGAL(); } get coords() { return this[S].coords; } get timestamp() { return this[S].timestamp; } toJSON() { return { coords: this.coords.toJSON(), timestamp: this.timestamp }; } }
  tag(GeolocationPosition, 'GeolocationPosition');
  let watchId = 0;
  class Geolocation {
    constructor() { ILLEGAL(); }
    getCurrentPosition(success, error) {
      if (typeof success !== 'function') throw new TypeError("Failed to execute 'getCurrentPosition' on 'Geolocation': The callback provided as parameter 1 is not a function.");
      if (typeof error === 'function') setTimeout(() => error(make(GeolocationPositionError, { code: 1, message: 'User denied Geolocation' })), 0);
    }
    watchPosition(success, error) { this.getCurrentPosition(success, error); return ++watchId; }
    clearWatch() {}
  }
  tag(Geolocation, 'Geolocation');
  define('Geolocation', Geolocation);
  define('GeolocationPosition', GeolocationPosition);
  define('GeolocationCoordinates', GeolocationCoordinates);
  define('GeolocationPositionError', GeolocationPositionError);
  setNav('geolocation', make(Geolocation));

  // ------------------------- NetworkInformation, BatteryManager, MediaDevices
  // Event targets in browsers: pages subscribe to `change` /
  // `levelchange` / `devicechange` on them right away.
  class NetworkInformation extends g.EventTarget {
    constructor() { super(); ILLEGAL(); }
    get effectiveType() { return '4g'; }
    get downlink() { return 10; }
    get rtt() { return 50; }
    get saveData() { return false; }
  }
  tag(NetworkInformation, 'NetworkInformation');
  N.installHandlers(NetworkInformation.prototype, ['change']);
  define('NetworkInformation', NetworkInformation);
  setNav('connection', make(NetworkInformation));
  class BatteryManager extends g.EventTarget {
    constructor() { super(); ILLEGAL(); }
    get charging() { return true; }
    get chargingTime() { return 0; }
    get dischargingTime() { return Infinity; }
    get level() { return 1; }
  }
  tag(BatteryManager, 'BatteryManager');
  N.installHandlers(BatteryManager.prototype, ['chargingchange', 'chargingtimechange', 'dischargingtimechange', 'levelchange']);
  define('BatteryManager', BatteryManager);
  const battery = make(BatteryManager);
  hidden(g.Navigator.prototype, 'getBattery', function getBattery() { return Promise.resolve(battery); });
  try { delete nav.getBattery; } catch (e) {}

  // ---------------------------------------------------------- Media Session
  // MediaSession, MediaMetadata and ChapterInformation (store-only: the
  // state is kept for the embedder, nothing is delivered to the page).
  if (g.document) {
    const SESSION_ACTIONS = ['play', 'pause', 'seekbackward', 'seekforward', 'previoustrack', 'nexttrack', 'skipad', 'stop', 'seekto', 'togglemicrophone', 'togglecamera', 'togglescreenshare', 'hangup', 'previousslide', 'nextslide', 'enterpictureinpicture', 'voiceactivity'];
    const dictOrEmpty = (v, what, ctx) => {
      if (v === undefined || v === null) return {};
      if (typeof v !== 'object' && typeof v !== 'function') throw new TypeError(`Failed to ${ctx}: ${what} is not an object.`);
      return v;
    };
    const parseImages = (list, ctx) => {
      if (list === undefined) return Object.freeze([]);
      if (list === null || typeof list !== 'object' || typeof list[Symbol.iterator] !== 'function') throw new TypeError(`Failed to ${ctx}: The provided value cannot be converted to a sequence.`);
      const out = [];
      for (const item of list) {
        if (item === null || (typeof item !== 'object' && typeof item !== 'function')) throw new TypeError(`Failed to ${ctx}: The provided value is not of type 'MediaImage'.`);
        if (item.src === undefined) throw new TypeError(`Failed to ${ctx}: required member src is undefined.`);
        const raw = String(item.src);
        let href;
        try { href = new g.URL(raw, g.document.baseURI).href; } catch (e) { throw new TypeError(`Failed to ${ctx}: Invalid URL '${raw}'.`); }
        const sizes = item.sizes === undefined ? '' : String(item.sizes);
        const type = item.type === undefined ? '' : String(item.type);
        out.push(Object.freeze({ src: href, sizes, type }));
      }
      return Object.freeze(out);
    };
    class ChapterInformation {
      constructor() { ILLEGAL(); }
      get title() { return this[S].title; }
      get startTime() { return this[S].startTime; }
      get artwork() { return this[S].artwork; }
    }
    tag(ChapterInformation, 'ChapterInformation');
    class MediaMetadata {
      constructor(init = {}) {
        if (!new.target) throw new TypeError("Failed to construct 'MediaMetadata': Please use the 'new' operator, this DOM object constructor cannot be called as a function.");
        const ctx = "construct 'MediaMetadata'";
        init = dictOrEmpty(init, 'The provided value', ctx);
        const state = { title: init.title === undefined ? '' : String(init.title), artist: init.artist === undefined ? '' : String(init.artist), album: init.album === undefined ? '' : String(init.album), artwork: Object.freeze([]), chapterInfo: Object.freeze([]) };
        state.artwork = parseImages(init.artwork, ctx);
        if (init.chapterInfo !== undefined) {
          const list = init.chapterInfo;
          if (list === null || typeof list !== 'object' || typeof list[Symbol.iterator] !== 'function') throw new TypeError(`Failed to ${ctx}: The provided value cannot be converted to a sequence.`);
          const chapters = [];
          for (const c of list) {
            const ci = dictOrEmpty(c, 'The provided value', ctx);
            const startTime = ci.startTime === undefined ? 0 : Number(ci.startTime);
            if (!Number.isFinite(startTime)) throw new TypeError(`Failed to ${ctx}: The provided double value is non-finite.`);
            const chapter = make(ChapterInformation, { title: ci.title === undefined ? '' : String(ci.title), startTime, artwork: parseImages(ci.artwork, ctx) });
            chapters.push(Object.freeze(chapter));
          }
          state.chapterInfo = Object.freeze(chapters);
        }
        hidden(this, S, state);
      }
      get title() { return this[S].title; }
      set title(v) { this[S].title = String(v); }
      get artist() { return this[S].artist; }
      set artist(v) { this[S].artist = String(v); }
      get album() { return this[S].album; }
      set album(v) { this[S].album = String(v); }
      get artwork() { return this[S].artwork; }
      set artwork(v) { this[S].artwork = parseImages(v, "set 'artwork' on 'MediaMetadata'"); }
      get chapterInfo() { return this[S].chapterInfo; }
    }
    tag(MediaMetadata, 'MediaMetadata');
    const sessionState = (o) => { const st = o !== null && typeof o === 'object' ? o[S] : undefined; if (!st || !st.handlers) throw new TypeError('Illegal invocation'); return st; };
    class MediaSession {
      constructor() { ILLEGAL(); }
      get metadata() { return sessionState(this).metadata; }
      set metadata(v) {
        sessionState(this);
        if (v !== null && !(v instanceof MediaMetadata)) throw new TypeError("Failed to set the 'metadata' property on 'MediaSession': The provided value is not of type 'MediaMetadata'.");
        this[S].metadata = v;
      }
      get playbackState() { return sessionState(this).playbackState; }
      set playbackState(v) { sessionState(this); v = String(v); if (v === 'none' || v === 'paused' || v === 'playing') this[S].playbackState = v; }
      setActionHandler(action, handler) {
        sessionState(this);
        if (arguments.length < 2) throw new TypeError(`Failed to execute 'setActionHandler' on 'MediaSession': 2 arguments required, but only ${arguments.length} present.`);
        action = String(action);
        if (!SESSION_ACTIONS.includes(action)) throw new TypeError(`Failed to execute 'setActionHandler' on 'MediaSession': The provided value '${action}' is not a valid enum value of type MediaSessionAction.`);
        if (handler !== null && typeof handler !== 'function') throw new TypeError("Failed to execute 'setActionHandler' on 'MediaSession': The callback provided as parameter 2 is not a function.");
        if (handler === null || handler === undefined) this[S].handlers.delete(action); else this[S].handlers.set(action, handler);
      }
      setPositionState(state = {}) {
        sessionState(this);
        const ctx = "execute 'setPositionState' on 'MediaSession'";
        state = dictOrEmpty(state, 'The provided value', ctx);
        const dbl = (v, name) => { const n = Number(v); if (!Number.isFinite(n)) throw new TypeError(`Failed to ${ctx}: The provided double value for '${name}' is non-finite.`); return n; };
        const duration = state.duration === undefined ? undefined : Number(state.duration);
        const rate = state.playbackRate === undefined ? undefined : dbl(state.playbackRate, 'playbackRate');
        const position = state.position === undefined ? undefined : dbl(state.position, 'position');
        if (duration === undefined && rate === undefined && position === undefined) { this[S].position = null; return; }
        if (duration === undefined) throw new TypeError(`Failed to ${ctx}: The duration must be provided.`);
        if (duration !== duration || duration < 0) throw new TypeError(`Failed to ${ctx}: The provided duration cannot be negative.`);
        if (position !== undefined && (position < 0 || position > duration)) throw new TypeError(`Failed to ${ctx}: The provided position cannot be greater than the duration or negative.`);
        if (rate === 0) throw new TypeError(`Failed to ${ctx}: The provided playbackRate cannot be equal to zero.`);
        this[S].position = { duration, playbackRate: rate === undefined ? 1 : rate, position: position === undefined ? 0 : position };
      }
      setMicrophoneActive(active) {
        let st;
        try { st = sessionState(this); } catch (e) { return Promise.reject(e); }
        if (arguments.length < 1) return Promise.reject(new TypeError("Failed to execute 'setMicrophoneActive' on 'MediaSession': 1 argument required, but only 0 present."));
        st.microphone = !!active;
        return Promise.resolve();
      }
      setCameraActive(active) {
        let st;
        try { st = sessionState(this); } catch (e) { return Promise.reject(e); }
        if (arguments.length < 1) return Promise.reject(new TypeError("Failed to execute 'setCameraActive' on 'MediaSession': 1 argument required, but only 0 present."));
        st.camera = !!active;
        return Promise.resolve();
      }
      setScreenshareActive(active) {
        let st;
        try { st = sessionState(this); } catch (e) { return Promise.reject(e); }
        if (arguments.length < 1) return Promise.reject(new TypeError("Failed to execute 'setScreenshareActive' on 'MediaSession': 1 argument required, but only 0 present."));
        st.screenshare = !!active;
        return Promise.resolve();
      }
    }
    tag(MediaSession, 'MediaSession');
    define('ChapterInformation', ChapterInformation);
    define('MediaMetadata', MediaMetadata);
    define('MediaSession', MediaSession);
    setNav('mediaSession', make(MediaSession, { metadata: null, playbackState: 'none', handlers: new Map(), position: null }));
  }

  const oldDevices = nav.mediaDevices;
  class MediaDevices extends g.EventTarget {
    constructor() { super(); ILLEGAL(); }
    enumerateDevices() { return Promise.resolve([]); }
    getSupportedConstraints() { return { aspectRatio: true, deviceId: true, echoCancellation: true, facingMode: true, frameRate: true, groupId: true, height: true, sampleRate: true, sampleSize: true, width: true }; }
    getUserMedia(c) { return oldDevices && oldDevices.getUserMedia ? oldDevices.getUserMedia(c) : Promise.reject(domError('Requested device not found', 'NotFoundError')); }
    getDisplayMedia() { return Promise.reject(domError('Permission denied', 'NotAllowedError')); }
  }
  tag(MediaDevices, 'MediaDevices');
  N.installHandlers(MediaDevices.prototype, ['devicechange']);
  define('MediaDevices', MediaDevices);
  setNav('mediaDevices', make(MediaDevices));

  // ----------------------------------------------------- ScreenOrientation
  class ScreenOrientation extends g.EventTarget {
    constructor() { super(); ILLEGAL(); }
    get type() { return g.innerWidth >= g.innerHeight ? 'landscape-primary' : 'portrait-primary'; }
    get angle() { return 0; }
    // Locking needs a fullscreen document and a device that can rotate
    // (the embedder says so through N.orientationLock); the lock ends
    // with fullscreen.
    lock(orientation) {
      const kinds = ['any', 'natural', 'landscape', 'portrait', 'portrait-primary', 'portrait-secondary', 'landscape-primary', 'landscape-secondary'];
      const kind = String(orientation);
      if (!kinds.includes(kind)) return Promise.reject(new TypeError("Failed to execute 'lock' on 'ScreenOrientation': The provided value '" + kind + "' is not a valid enum value of type OrientationLockType."));
      if (!g.document.fullscreenElement && !(N.fullscreenElements(g.document).length)) return Promise.reject(domError('The page needs to be fullscreen in order to call screen.orientation.lock().', 'SecurityError'));
      if (!N.orientationLock(kind)) return Promise.reject(domError('screen.orientation.lock() is not available on this device.', 'NotSupportedError'));
      return Promise.resolve();
    }
    unlock() { N.orientationLock(); }
  }
  tag(ScreenOrientation, 'ScreenOrientation');
  N.installHandlers(ScreenOrientation.prototype, ['change']);
  define('ScreenOrientation', ScreenOrientation);
  if (g.screen) { const so = make(ScreenOrientation); try { delete g.screen.orientation; } catch (e) {} Object.defineProperty(g.Screen.prototype, 'orientation', { get() { return so; }, configurable: true, enumerable: true }); }
  // `change` when a resize turns the window between portrait and landscape.
  { let last = g.innerWidth >= g.innerHeight; g.addEventListener('resize', () => {
    const now = g.innerWidth >= g.innerHeight;
    if (now !== last) { last = now; try { g.screen.orientation.dispatchEvent(new Event('change')); } catch (_) {} }
  }); }
  for (const k of ['isExtended']) acc(g.Screen, k, function () { return false; });
  N.installHandlers(g.Screen.prototype, ['change']);

  if (g.ClipboardEvent) {
    // ClipboardEvent's clipboardData is a DataTransfer.
    Object.defineProperty(g.ClipboardEvent.prototype, 'clipboardData', { get() { return null; }, configurable: true, enumerable: true });
  }

  // ----------------------------------------------------------- Trusted Types
  // The interfaces and the enforcement algorithms live in the lazy
  // 'trustedtypes' module. Sinks reach it only when the CSP list requires
  // Trusted Types; otherwise a trusted value is just its string (and
  // TrustedHTMLParserOptions are unwrapped through their brand).
  const ttBrand = Symbol('TrustedHTMLParserOptions');
  hidden(N, 'ttParserOptionsBrand', ttBrand);
  const unwrapParserOptions = (o) => (o !== null && typeof o === 'object' && Object.prototype.hasOwnProperty.call(o, ttBrand) ? o[ttBrand]() : o);
  hidden(g, '__rhTrustedScriptSink', function (value, sink) { return N.ttRequired() ? N.ttString('TrustedScript', value, sink) : value; });
  hidden(g, '__rhTrustedOptionsSink', function (options, sink) { return N.ttRequired() ? N.ttOptions(options, sink) : unwrapParserOptions(options); });
  hidden(g, '__rhTrustedHTMLSink', function (html, options, sink) {
    return N.ttRequired() ? N.ttInput(html, options, sink, true) : { html: String(html), options: unwrapParserOptions(options) };
  });
  // Called natively once the document requires Trusted Types. An element of
  // another window's document follows that window's CSP list.
  hidden(g, '__rhTrustedAttributeSink', function (element, ns, local, value) {
    const d = element.ownerDocument, w = d && d.defaultView;
    if (w && w !== g && typeof w.__rhTrustedAttributeCheck === 'function') return w.__rhTrustedAttributeCheck(element, ns, local, value);
    return N.ttAttribute(element, ns, local, value);
  });
  hidden(g, '__rhTrustedAttributeCheck', function (element, ns, local, value) { return N.ttRequired() ? N.ttAttribute(element, ns, local, value) : value; });
  hidden(g, '__rhTrustedStringSink', function (type, value, sink) { return N.ttString(type, value, sink); });
  hidden(g, '__rhTrustedWriteSink', function (list, sink) { return N.ttWrite(list, sink); });

  // ------------------------------------------------------------- Fullscreen
  // Fullscreen API: the flag and the top layer live in the DOM
  // (N.fullscreenState); events run in the next animation frame, as the
  // specification's "run the fullscreen steps" do.
  const fsPending = [];
  let fsFrameQueued = false;
  const fsKnown = new Map();
  const fsDoc = (n) => (n.nodeType === 9 ? n : n.ownerDocument);
  const fsActive = (doc) => !!doc && doc.defaultView === g && g.document === doc;
  const fsList = (doc) => N.fullscreenElements(doc);
  const fsTop = (doc) => { const l = fsList(doc); return l.length ? l[l.length - 1] : null; };
  function fsSchedule() {
    if (fsFrameQueued) return;
    fsFrameQueued = true;
    requestAnimationFrame(fsRun);
  }
  // Elements unfullscreened by removal or by the browser: their document gets
  // the event. Returns whether the browser took any that is still there.
  function fsNotice() {
    let taken = false;
    for (const [doc, known] of fsKnown) {
      let now = fsList(doc);
      const gone = known.filter((el) => !now.includes(el));
      // Removing the document's fullscreen element exits fullscreen.
      if (gone.length && known[known.length - 1] && gone.includes(known[known.length - 1])) {
        for (const el of now) { N.fullscreenState(el, false); gone.push(el); }
        now = fsList(doc);
      }
      for (const el of gone) {
        if (fsPending.some((e) => e[1] === el && e[0] === 'fullscreenchange')) continue;
        fsPending.push(['fullscreenchange', el, doc]);
        taken = taken || el.isConnected;
      }
      if (now.length) fsKnown.set(doc, now); else fsKnown.delete(doc);
    }
    return taken;
  }
  function fsDispatch() {
    fsLeft = false;
    const batch = fsPending.splice(0);
    for (const [type, el, doc] of batch) {
      const target = el && el.isConnected && fsDoc(el) === doc ? el : doc;
      target.dispatchEvent(new Event(type, { bubbles: true, composed: true }));
    }
  }
  function fsRun() {
    fsFrameQueued = false;
    fsNotice();
    fsDispatch();
    fsWatchEscape();
    if (fsKnown.size) fsSchedule();
  }
  // An element is about to enter. When the browser ended fullscreen since the
  // last frame the page has not heard of it, and in the next frame it would
  // find fullscreen on as before: it hears of the exit now.
  let fsLeft = false;
  function fsTellExit() {
    if (fsNotice() || fsLeft) fsDispatch();
  }
  function fsTrack(doc) { fsKnown.set(doc, fsList(doc)); fsSchedule(); }
  function fsReady(el) {
    if (!el.isConnected || !fsDoc(el).fullscreenEnabled) return false;
    if (N.popoverState && el.hasAttribute && el.hasAttribute('popover') && N.popoverState(el)) return false;
    const ns = el.namespaceURI;
    if (ns === 'http://www.w3.org/1999/xhtml') return el.localName !== 'dialog';
    if (ns === 'http://www.w3.org/2000/svg') return el.localName === 'svg';
    if (ns === 'http://www.w3.org/1998/Math/MathML') return el.localName === 'math';
    return false;
  }
  function fsRetarget(el, root) {
    // The fullscreen element as seen from `root` (a document or shadow root).
    let node = el;
    while (node) {
      const r = node.getRootNode();
      if (r === root) return node;
      if (!(r instanceof g.ShadowRoot)) return null;
      node = r.host;
    }
    return null;
  }
  function fsElement() {
    const top = fsTop(fsDoc(this));
    return top ? fsRetarget(top, this) : null;
  }
  // (The policy is read once per document; later changes to the
  // container's attributes apply to the next document.)
  let fsAllowed;
  const fsPolicy = () => (fsAllowed === undefined ? (fsAllowed = N.fullscreenAllowed()) : fsAllowed);
  acc(g.Document, 'fullscreenEnabled', function () { return fsActive(this) && fsPolicy(); });
  acc(g.Document, 'fullscreen', function () { return fsActive(this) && fsTop(this) !== null; });
  acc(g.Document, 'webkitFullscreenEnabled', function () { return this.fullscreenEnabled; });
  acc(g.Document, 'webkitIsFullScreen', function () { return this.fullscreen; });
  acc(g.Document, 'fullscreenElement', fsElement);
  if (g.ShadowRoot) acc(g.ShadowRoot, 'fullscreenElement', fsElement);
  method(g.Element, 'requestFullscreen', function requestFullscreen(options = undefined) {
    const el = this, doc = fsDoc(el);
    if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function')
      return Promise.reject(new TypeError("Failed to execute 'requestFullscreen' on 'Element': The provided value is not of type 'FullscreenOptions'."));
    const navUI = options == null ? undefined : options.navigationUI;
    if (navUI !== undefined && !['auto', 'show', 'hide'].includes(String(navUI)))
      return Promise.reject(new TypeError("Failed to execute 'requestFullscreen' on 'Element': The provided value is not a valid FullscreenNavigationUI."));
    const lock = options == null || options.keyboardLock === undefined ? 'none' : String(options.keyboardLock);
    let error = !fsReady(el);
    // A request consumes the user activation it needs.
    // (A document without activation has none to spend: a refused request
    // leaves that of other documents alone.)
    if (!N.hasTransientActivation()) error = true;
    else N.consumeUserActivation();
    return new Promise((resolve, reject) => {
      queueMicrotask(() => {
        const refused = () => error || !fsActive(doc) || !fsReady(el);
        if (!refused()) fsTellExit();
        // (What the page did in that event counts.)
        if (refused()) {
          fsPending.push(['fullscreenerror', el, doc]); fsSchedule();
          reject(new TypeError('Fullscreen request denied'));
          return;
        }
        // Auto and hint popovers close; the containers of this document
        // in same-origin ancestors become fullscreen too.
        for (const p of el.ownerDocument.querySelectorAll(':popover-open')) {
          const mode = (p.getAttribute('popover') || '').toLowerCase();
          if (mode !== 'manual' && p !== el && !p.contains(el)) try { p.hidePopover(); } catch (_) {}
        }
        const chain = [[el, doc]];
        try {
          let w = g;
          while (w.frameElement) { const f = w.frameElement; chain.push([f, f.ownerDocument]); w = f.ownerDocument.defaultView; }
        } catch (_) {}
        for (let i = chain.length - 1; i >= 0; --i) {
          const [node, d] = chain[i];
          const already = fsTop(d) === node;
          if (!already) { N.fullscreenState(node, true); fsPending.push(['fullscreenchange', node, d]); }
          fsKnown.set(d, fsList(d));
        }
        fsLock = lock;
        N.keyboardLock(lock === 'browser' || lock === 'system');
        fsSchedule();
        resolve(undefined);
      });
    });
  }, true);
  method(g.Document, 'exitFullscreen', function exitFullscreen() {
    const doc = this;
    if (!fsActive(doc) || fsTop(doc) === null) return Promise.reject(new TypeError('Document not active or not in fullscreen'));
    return new Promise((resolve) => {
      queueMicrotask(() => {
        // Unfullscreen this document's top element; when it is the only
        // one, the ancestors' containers leave fullscreen as well.
        const list = fsList(doc);
        const top = list[list.length - 1];
        const docs = [[doc, list.length === 1 ? list : [top]]];
        if (list.length === 1) {
          try {
            let w = doc.defaultView;
            while (w && w.frameElement) {
              const f = w.frameElement, d = f.ownerDocument, l = fsList(d);
              if (!l.length || l[l.length - 1] !== f) break;
              docs.push([d, l.length === 1 ? l : [f]]);
              if (l.length > 1) break;
              w = d.defaultView;
            }
          } catch (_) {}
        }
        for (const [d, els] of docs) {
          for (const el of els) { N.fullscreenState(el, false); fsPending.push(['fullscreenchange', el, d]); }
          fsKnown.set(d, fsList(d));
        }
        fsSchedule();
        resolve(undefined);
      });
    });
  }, true);
  // With a keyboard lock, a tap of Escape goes to the page; holding it
  // (repeated keydowns) still exits.
  // (Listened for only while this window has a fullscreen element.)
  let fsLock = 'none', fsEscapeOn = false;
  function fsEscape(e) {
    if (!e.isTrusted || e.key !== 'Escape') return;
    if ((fsLock === 'browser' || fsLock === 'system') && !e.repeat) return;
    const doc = g.document;
    if (!fsActive(doc) || fsTop(doc) === null) return;
    for (const el of fsList(doc)) { N.fullscreenState(el, false); fsPending.push(['fullscreenchange', el, doc]); }
    fsKnown.set(doc, fsList(doc));
    fsSchedule();
  }
  function fsWatchEscape() {
    const on = fsTop(g.document) !== null;
    if (on !== fsEscapeOn) { fsEscapeOn = on; (on ? g.addEventListener : g.removeEventListener).call(g, 'keydown', fsEscape, true); }
  }
  // The engine's side of a frame's fullscreen: its element follows the
  // document in it (which lives in another process, or has gone away).
  N.setFactory('frameFullscreen', (el, on) => {
    let doc = el.ownerDocument;
    if (on) {
      if (el.isConnected && fsTop(doc) !== el) fsTellExit();
      if (el.isConnected && fsTop(doc) !== el) { N.fullscreenState(el, true); fsPending.push(['fullscreenchange', el, doc]); fsTrack(doc); }
      return;
    }
    while (el && fsList(doc).includes(el)) {
      N.fullscreenState(el, false); fsPending.push(['fullscreenchange', el, doc]); fsTrack(doc);
      fsLeft = true;
      if (fsList(doc).length) break;
      let w = doc.defaultView;
      try { el = w && w.frameElement; doc = el && el.ownerDocument; } catch (_) { el = null; }
    }
  });
  method(g.Document, 'webkitExitFullscreen', function () { return this.exitFullscreen(); }, true);
  method(g.Element, 'webkitRequestFullscreen', function () { return this.requestFullscreen(); }, true);
  // Video elements: the older WebKit video fullscreen API.
  if (g.HTMLVideoElement) {
    method(g.HTMLVideoElement, 'webkitEnterFullscreen', function () { this.requestFullscreen().catch(() => {}); }, true);
    method(g.HTMLVideoElement, 'webkitExitFullscreen', function () { const d = this.ownerDocument; if (d.fullscreenElement === this) d.exitFullscreen().catch(() => {}); }, true);
    acc(g.HTMLVideoElement, 'webkitSupportsFullscreen', function () { return true; });
    acc(g.HTMLVideoElement, 'webkitDisplayingFullscreen', function () { return this.ownerDocument.fullscreenElement === this; });
  }
  N.installHandlers(g.Element.prototype, ['fullscreenchange', 'fullscreenerror'].filter((n) => !Object.prototype.hasOwnProperty.call(g.Element.prototype, 'on' + n)));
  N.installHandlers(g.Document.prototype, ['fullscreenchange', 'fullscreenerror'].filter((n) => !Object.prototype.hasOwnProperty.call(g.Document.prototype, 'on' + n)));

  // ---------------------------------------------------------- VisualViewport
  class VisualViewport extends g.EventTarget {
    constructor() { super(); ILLEGAL(); }
    get offsetLeft() { return N.visualViewport(1); }
    get offsetTop() { return N.visualViewport(2); }
    get pageLeft() { return g.scrollX + N.visualViewport(1); }
    get pageTop() { return g.scrollY + N.visualViewport(2); }
    get width() { return N.viewportWidth() / N.visualViewport(3); }
    get height() { return N.viewportHeight() / N.visualViewport(3); }
    get scale() { return N.visualViewport(0); }
  }
  tag(VisualViewport, 'VisualViewport');
  N.installHandlers(VisualViewport.prototype, ['resize', 'scroll', 'scrollend']);
  define('VisualViewport', VisualViewport);
  const vv = make(VisualViewport);
  try { delete g.visualViewport; } catch (e) {}
  replaceableWindowValue('visualViewport', vv);
  g.addEventListener('resize', () => vv.dispatchEvent(new Event('resize')));
  // The embedder fires these when a pinch zoom or a pan of the zoomed page
  // moved the visual viewport over the layout viewport. (A scroll of the page
  // itself is no scroll of this one.)
  g.addEventListener('rh-visualresize', () => vv.dispatchEvent(new Event('resize')));
  g.addEventListener('rh-visualscroll', () => vv.dispatchEvent(new Event('scroll')));
  // Scripts cannot move or resize the window; the receiver is still checked.
  for (const name of ['moveTo', 'moveBy', 'resizeTo', 'resizeBy']) {
    hidden(g, name, { [name](x, y) { if (!isWindow(this)) throw new TypeError('Illegal invocation'); } }[name]);
  }

  // --------------------------------------------------- MediaQueryList events
  const MQL = g.MediaQueryList;
  if (MQL) {
    const live = [];
    const nativeMatchMedia = g.matchMedia;
    // MediaQueryList is an EventTarget (the native class was set up before
    // EventTarget existed).
    if (g.EventTarget) {
      Object.setPrototypeOf(MQL.prototype, g.EventTarget.prototype);
      Object.setPrototypeOf(MQL, g.EventTarget);
    }
    // The native list's live `matches` getter evaluates `this.media`.
    const probe = nativeMatchMedia.call(g, 'all');
    const nativeMatches = Object.getOwnPropertyDescriptor(probe, 'matches').get;
    const brand = (m) => { if (!m || typeof m !== 'object' || !Object.prototype.hasOwnProperty.call(m, S)) throw new TypeError('Illegal invocation'); return m[S]; };
    Object.defineProperty(MQL.prototype, 'media', { get: Object.defineProperty(function () { return brand(this).media; }, 'name', { value: 'get media' }), configurable: true, enumerable: true });
    Object.defineProperty(MQL.prototype, 'matches', { get: Object.defineProperty(function () { brand(this); return nativeMatches.call(this); }, 'name', { value: 'get matches' }), configurable: true, enumerable: true });
    N.installHandlers(MQL.prototype, ['change']);
    method(MQL, 'addListener', function addListener(f) { brand(this); if (f !== null && f !== undefined) this.addEventListener('change', f); }, true);
    method(MQL, 'removeListener', function removeListener(f) { brand(this); if (f !== null && f !== undefined) this.removeEventListener('change', f); }, true);
    hidden(g, 'matchMedia', function matchMedia(q) {
      if (!isWindow(this)) throw new TypeError('Illegal invocation');
      if (arguments.length < 1) throw new TypeError("Failed to execute 'matchMedia' on 'Window': 1 argument required, but only 0 present.");
      const m = nativeMatchMedia.call(g, q);
      const media = m.media;
      for (const k of ['media', 'matches', 'onchange']) { try { delete m[k]; } catch (e) { /* ignore */ } }
      hidden(m, S, { media, last: false });
      m[S].last = m.matches;
      live.push(m);
      return m;
    });
    if (g.MediaQueryListEvent) Object.defineProperty(g.MediaQueryListEvent, 'length', { value: 1, configurable: true });
    const recheck = () => {
      // In the order the lists were created (CSSOM View §4.2).
      for (let i = 0, n = live.length; i < n; i++) {
        const m = live[i];
        const now = m.matches;
        if (now !== m[S].last) { m[S].last = now; m.dispatchEvent(new g.MediaQueryListEvent('change', { media: m.media, matches: now })); }
      }
    };
    // The embedder fires this after the resize listeners ran, and when only
    // the device pixel ratio changed (zoom, a display change).
    g.addEventListener('rh-mediachange', recheck);
  }

  // ------------------------------------------------------------ BarProp etc.
  class BarProp { constructor() { ILLEGAL(); } get visible() { return N.barsVisible(); } }
  tag(BarProp, 'BarProp');
  define('BarProp', BarProp);
  for (const k of ['locationbar', 'menubar', 'personalbar', 'scrollbars', 'statusbar', 'toolbar']) replaceableWindowValue(k, make(BarProp));
  class External { constructor() { ILLEGAL(); } AddSearchProvider() {} IsSearchProviderInstalled() { return 0; } }
  tag(External, 'External');
  define('External', External);
  const external = make(External);
  replaceableWindowValue('external', external);
  Object.defineProperty(g, 'originAgentCluster', { get() { return false; }, configurable: true, enumerable: true });
  Object.defineProperty(g, 'crossOriginIsolated', { get() { return false; }, configurable: true, enumerable: true });
  const RuntimeErrorEvent = g.ErrorEvent;
  const dispatchRuntimeError = g.dispatchEvent.bind(g);
  // The script location of an exception: "url:line:col" at the end of a
  // syntax error's message, else the first frame of its stack.
  function errorLocation(e) {
    const text = e && typeof e === 'object' ? [String(e.message || ''), String(e.stack || '')] : [];
    for (const t of text) {
      const m = /\(?((?:https?|file|blob|data|about):[^\s()]*?):(\d+):(\d+)\)?/.exec(t);
      if (m) return { filename: m[1], lineno: +m[2], colno: +m[3] };
    }
    return { filename: g.location ? g.location.href : '', lineno: 0, colno: 0 };
  }
  function reportError(e) {
    if (N.reportMuted(e)) return;
    const where = errorLocation(e);
    const ev = new RuntimeErrorEvent('error', { message: e && e.message ? String(e.message) : String(e), error: e, cancelable: true, filename: where.filename, lineno: where.lineno, colno: where.colno });
    if (dispatchRuntimeError(ev)) console.error('Uncaught ' + (e && e.stack ? e.stack : e));
  }
  hidden(g, 'reportError', reportError);
  N.setFactory('reportException', reportError);
  // A muted script's error: nothing of the exception reaches the page.
  // True unless canceled.
  N.setFactory('reportMutedError', () => dispatchRuntimeError(new RuntimeErrorEvent('error', { message: 'Script error.', error: null, cancelable: true })));

  // Plugins / MIME types (the PDF viewer entries every desktop browser has).
  class MimeType { constructor() { ILLEGAL(); } get type() { return this[S].type; } get description() { return 'Portable Document Format'; } get suffixes() { return 'pdf'; } get enabledPlugin() { return this[S].plugin; } }
  class Plugin { constructor() { ILLEGAL(); } get name() { return this[S].name; } get description() { return 'Portable Document Format'; } get filename() { return 'internal-pdf-viewer'; } get length() { return this[S].mimes.length; } item(i) { return this[S].mimes[i] || null; } namedItem(n) { return this[S].mimes.find((m) => m.type === n) || null; } [Symbol.iterator]() { return this[S].mimes[Symbol.iterator](); } }
  class PluginArray { constructor() { ILLEGAL(); } get length() { return this[S].length; } item(i) { return this[S][i] || null; } namedItem(n) { return this[S].find((p) => p.name === n) || null; } refresh() {} [Symbol.iterator]() { return this[S][Symbol.iterator](); } }
  class MimeTypeArray { constructor() { ILLEGAL(); } get length() { return this[S].length; } item(i) { return this[S][i] || null; } namedItem(n) { return this[S].find((m) => m.type === n) || null; } [Symbol.iterator]() { return this[S][Symbol.iterator](); } }
  for (const [C, n] of [[MimeType, 'MimeType'], [Plugin, 'Plugin'], [PluginArray, 'PluginArray'], [MimeTypeArray, 'MimeTypeArray']]) { tag(C, n); define(n, C); }
  const plugins = [], mimes = [];
  for (const name of ['PDF Viewer', 'Chrome PDF Viewer', 'Chromium PDF Viewer', 'Microsoft Edge PDF Viewer', 'WebKit built-in PDF']) {
    const p = make(Plugin, { name, mimes: [] });
    for (const type of ['application/pdf', 'text/pdf']) { const m = make(MimeType, { type, plugin: p }); p[S].mimes.push(m); }
    p[S].mimes.forEach((m, i) => { Object.defineProperty(p, i, { value: m, enumerable: true }); Object.defineProperty(p, m.type, { value: m }); });
    plugins.push(p);
  }
  for (const type of ['application/pdf', 'text/pdf']) mimes.push(make(MimeType, { type, plugin: plugins[0] }));
  const index = (arr, C, key) => { const o = make(C); hidden(o, S, arr); arr.forEach((v, i) => Object.defineProperty(o, i, { value: v, enumerable: true })); arr.forEach((v) => { if (!(v[key] in o)) Object.defineProperty(o, v[key], { value: v }); }); return o; };
  setNav('plugins', index(plugins, PluginArray, 'name'));
  setNav('mimeTypes', index(mimes, MimeTypeArray, 'type'));
  setNav('pdfViewerEnabled', true);
  method(g.Navigator, 'javaEnabled', function () { return false; });
  method(g.Navigator, 'registerProtocolHandler', function () {});
  method(g.Navigator, 'unregisterProtocolHandler', function () {});
  method(g.Navigator, 'vibrate', function () { return false; });
  method(g.Navigator, 'canShare', function (data) { return !!data && (typeof data.url === 'string' || typeof data.text === 'string' || typeof data.title === 'string'); });
  method(g.Navigator, 'share', function () { return Promise.reject(domError('Share is not available.', 'NotAllowedError')); });
  method(g.Navigator, 'getGamepads', function () { return []; });
  method(g.Navigator, 'requestMediaKeySystemAccess', function () { return Promise.reject(domError('Unsupported keySystem or supportedConfigurations.', 'NotSupportedError')); });

  // The host records activation and answers for it, here and to the APIs it
  // gates. Expiry is state, not a queued task: it must not keep an otherwise
  // idle page pending, and a later gesture extends it.
  class UserActivation { constructor() { ILLEGAL(); } get hasBeenActive() { return this[S].branded && N.hasStickyActivation(); } get isActive() { return this[S].branded && N.hasTransientActivation(); } }
  tag(UserActivation, 'UserActivation');
  define('UserActivation', UserActivation);
  const ua = make(UserActivation, { branded: true });
  setNav('userActivation', ua);
  N.consumeUserActivation = () => N.setUserActivation(0);
  // Activation-triggering input events: keydown (not Escape), mousedown,
  // pointerdown of a mouse, pointerup of a pen or touch, touchend.
  // (The page can redefine Event.prototype.isTrusted: keep the real getter.)
  const isTrusted = g.Function.prototype.call.bind(Object.getOwnPropertyDescriptor(g.Event.prototype, 'isTrusted').get);
  const triggersActivation = (e) => isTrusted(e) && (e.type === 'keydown' ? e.key !== 'Escape' : e.type === 'pointerdown' ? e.pointerType === 'mouse' : e.type === 'pointerup' ? e.pointerType !== 'mouse' : true);
  for (const t of ['keydown', 'mousedown', 'pointerdown', 'pointerup', 'touchend']) g.addEventListener(t, (e) => { if (triggersActivation(e)) N.setUserActivation(5000); }, true);

  // ------------------------------------------------------------------ Origin
  class Origin {
    constructor() { return Object.assign(Object.create(new.target ? new.target.prototype : Origin.prototype), { [S]: { opaque: true, tuple: null } }); }
    static from(value) {
      let u;
      if (value instanceof Origin) return value;
      try { u = new URL(String(value)); } catch (e) { throw new TypeError("Failed to execute 'from' on 'Origin': Invalid URL."); }
      const o = Object.create(Origin.prototype);
      hidden(o, S, u.origin === 'null' ? { opaque: true, tuple: null } : { opaque: false, tuple: u.origin });
      return o;
    }
    get opaque() { return this[S].opaque; }
    isSameOrigin(other) { return !this[S].opaque && !other[S].opaque && this[S].tuple === other[S].tuple; }
    isSameSite(other) { if (this[S].opaque || other[S].opaque) return false; const h = (t) => new URL(t).hostname.split('.').slice(-2).join('.'); return h(this[S].tuple) === h(other[S].tuple) && new URL(this[S].tuple).protocol === new URL(other[S].tuple).protocol; }
    toJSON() { return this[S].tuple || 'null'; }
  }
  tag(Origin, 'Origin');
  define('Origin', Origin);

  // ------------------------------------------------------------- CloseWatcher
  const watchers = [];
  // (Asked by the user, `cancel` keeps it open only if the user did something
  // in the page since the last time it did.)
  function requestClose(watcher, byUser) {
    const state = watcher[S];
    if (!state.active || state.canceling) return;
    state.canceling = true;
    try {
      if (watcher.dispatchEvent(new Event('cancel', { cancelable: !byUser || N.mayKeepOpen(false) }))) watcher.close();
      else if (byUser) N.mayKeepOpen(true);
    } finally {
      state.canceling = false;
    }
  }
  class CloseWatcher extends g.EventTarget {
    constructor(options = {}) {
      super();
      if (options.signal && options.signal.aborted) { hidden(this, S, { active: false }); return; }
      hidden(this, S, { active: true, canceling: false, order: N.nextCloseSequence() });
      watchers.push(this);
      N.closeWatchers(watchers.length);
      if (options.signal) options.signal.addEventListener('abort', () => this.destroy());
    }
    requestClose() { requestClose(this, false); }
    close() { if (!this[S].active) return; this.destroy(); this.dispatchEvent(new Event('close')); }
    destroy() { this[S].active = false; const i = watchers.indexOf(this); if (i >= 0) { watchers.splice(i, 1); N.closeWatchers(watchers.length); } }
  }
  tag(CloseWatcher, 'CloseWatcher');
  N.installHandlers(CloseWatcher.prototype, ['cancel', 'close']);
  define('CloseWatcher', CloseWatcher);
  N.setFactory('closeWatcherRequest', (after) => {
    const watcher = watchers[watchers.length - 1];
    if (!watcher || watcher[S].order <= after) return false;
    requestClose(watcher, true);
    return true;
  });

  // ------------------------------------------------------------ DataTransfer
  class DataTransferItem {
    constructor() { ILLEGAL(); }
    get kind() { return this[S].kind; }
    get type() { return this[S].type; }
    getAsString(cb) { if (this[S].kind === 'string' && typeof cb === 'function') setTimeout(() => cb(this[S].data), 0); }
    getAsFile() { return this[S].kind === 'file' ? this[S].data : null; }
    webkitGetAsEntry() { return null; }
  }
  tag(DataTransferItem, 'DataTransferItem');
  class DataTransferItemList {
    constructor() { ILLEGAL(); }
    get length() { return this[S].items.length; }
    add(data, type) {
      if (this[S].readonly) return null;
      if (data instanceof g.File) { const it = make(DataTransferItem, { kind: 'file', type: data.type, data }); this[S].items.push(it); return it; }
      type = String(type).toLowerCase();
      if (this[S].items.some((i) => i.kind === 'string' && i.type === type)) throw domError("Failed to execute 'add' on 'DataTransferItemList': An item already exists for type '" + type + "'.", 'NotSupportedError');
      const it = make(DataTransferItem, { kind: 'string', type, data: String(data) });
      this[S].items.push(it);
      return it;
    }
    remove(i) { if (!this[S].readonly) this[S].items.splice(i, 1); }
    clear() { if (!this[S].readonly) this[S].items.length = 0; }
    [Symbol.iterator]() { return this[S].items[Symbol.iterator](); }
  }
  tag(DataTransferItemList, 'DataTransferItemList');
  class DataTransfer {
    constructor() {
      const d = Object.create(new.target ? new.target.prototype : DataTransfer.prototype);
      const items = [];
      const list = make(DataTransferItemList, { items });
      hidden(d, S, { dropEffect: 'none', effectAllowed: 'uninitialized', items, list });
      return d;
    }
    get dropEffect() { return this[S].dropEffect; }
    set dropEffect(v) { if (['none', 'copy', 'link', 'move'].includes(v)) this[S].dropEffect = v; }
    get effectAllowed() { return this[S].effectAllowed; }
    set effectAllowed(v) { if (['none', 'copy', 'copyLink', 'copyMove', 'link', 'linkMove', 'move', 'all', 'uninitialized'].includes(v)) this[S].effectAllowed = v; }
    get items() { return this[S].list; }
    get types() { const t = []; for (const i of this[S].items) if (i.kind === 'string') t.push(i.type); if (this[S].items.some((i) => i.kind === 'file')) t.push('Files'); return Object.freeze(t); }
    get files() { return g.__rhFileList ? g.__rhFileList(this[S].items.filter((i) => i.kind === 'file').map((i) => i.getAsFile())) : []; }
    setDragImage() {}
    getData(format) { format = String(format).toLowerCase(); if (format === 'text') format = 'text/plain'; if (format === 'url') format = 'text/uri-list'; const it = this[S].items.find((i) => i.kind === 'string' && i.type === format); return it ? it[S].data : ''; }
    setData(format, data) { if (this[S].list[S].readonly) return; format = String(format).toLowerCase(); if (format === 'text') format = 'text/plain'; if (format === 'url') format = 'text/uri-list'; const i = this[S].items.findIndex((x) => x.kind === 'string' && x.type === format); if (i >= 0) this[S].items.splice(i, 1); this[S].list.add(String(data), format); }
    clearData(format) { if (this[S].list[S].readonly) return; if (format === undefined) { for (let i = this[S].items.length - 1; i >= 0; i--) if (this[S].items[i].kind === 'string') this[S].items.splice(i, 1); } else { format = String(format).toLowerCase(); const i = this[S].items.findIndex((x) => x.kind === 'string' && x.type === format); if (i >= 0) this[S].items.splice(i, 1); } }
  }
  N.editingTransfer = (text, html) => {
    const result = new DataTransfer();
    if (text !== null) {
      result.setData('text/plain', text);
      if (html !== null) result.setData('text/html', html);
      result[S].list[S].readonly = true;
    }
    return result;
  };
  tag(DataTransfer, 'DataTransfer');
  define('DataTransfer', DataTransfer);
  define('DataTransferItem', DataTransferItem);
  define('DataTransferItemList', DataTransferItemList);

  // -------------------------------------------------------- document.all
  const allDocument = Symbol('allDocument');
  class HTMLAllCollection {
    constructor() { ILLEGAL(); }
    get length() { return this[allDocument].getElementsByTagName('*').length; }
    item(i) { if (typeof i === 'string' && !/^\d+$/.test(i)) return this.namedItem(i); return this[allDocument].getElementsByTagName('*')[i] || null; }
    namedItem(name) { const all = Array.from(this[allDocument].getElementsByTagName('*')).filter((e) => e.id === name || e.getAttribute('name') === name); return all.length === 0 ? null : all.length === 1 ? all[0] : all; }
  }
  tag(HTMLAllCollection, 'HTMLAllCollection');
  define('HTMLAllCollection', HTMLAllCollection);
  // [LegacyFalsy] / [[IsHTMLDDA]]: `document.all` is an object that reads
  // as falsy, has typeof "undefined" and == null, so IE-detection code
  // takes the standards path while `x === document.all` stays false for
  // undefined x (sanitizers such as YouTube's Trusted Types bridge rely
  // on it).
  const ALL = Symbol('all');
  function allCollectionProperty(collection, key) {
    if (typeof key !== 'string') return null;
    const index = +key;
    return index >= 0 && index < 0xffffffff && Number.isInteger(index) && String(index) === key
      ? collection.item(index) : collection.namedItem(key);
  }
  acc(g.Document, 'all', function () {
    let a = this[ALL];
    if (a === undefined) {
      const collection = Object.create(HTMLAllCollection.prototype);
      hidden(collection, allDocument, this);
      a = new Proxy(collection, {
        get(target, key) {
          return key in target ? Reflect.get(target, key, target) : allCollectionProperty(target, key) ?? undefined;
        },
        has(target, key) { return key in target || allCollectionProperty(target, key) !== null; },
      });
      N.markHTMLDDA(a);
      hidden(this, ALL, a);
    }
    return a;
  });

  // Legacy document colors / misc.
  for (const [k, attr] of [['fgColor', 'text'], ['linkColor', 'link'], ['vlinkColor', 'vlink'], ['alinkColor', 'alink'], ['bgColor', 'bgcolor']]) {
    acc(g.Document, k, function () { return (this.body && this.body.getAttribute(attr)) || ''; }, function (v) { if (this.body) this.body.setAttribute(attr, v === null ? '' : v); });
  }
  acc(g.Document, 'applets', function () { return Object.setPrototypeOf([], g.HTMLCollection.prototype); });
  acc(g.Document, 'lastModified', function () { const d = new Date(); const p = (n) => String(n).padStart(2, '0'); return `${p(d.getMonth() + 1)}/${p(d.getDate())}/${d.getFullYear()} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`; });
  method(g.Document, 'clear', function () {});
  method(g.Document, 'captureEvents', function () {});
  method(g.Document, 'releaseEvents', function () {});
  method(g.Document, 'hasStorageAccess', function () { return Promise.resolve(true); });
  method(g.Document, 'requestStorageAccess', function () { return Promise.resolve(); });

  // ------------------------------------------------------ CSSOM View extras
  // GeometryUtils uses a single host read for both endpoints and all
  // corners. An omitted reference is the source document's viewport.
  const geometryOptions = value => {
    if (value == null) return {};
    if (typeof value !== 'object' && typeof value !== 'function') throw new TypeError('Expected a dictionary.');
    return value;
  };
  const geometryBox = value => {
    switch (value === undefined ? 'border' : String(value)) {
      case 'border': return 0;
      case 'padding': return 1;
      case 'content': return 2;
      case 'margin': return 3;
      default: throw new TypeError('Invalid CSS box type.');
    }
  };
  const geometryNode = node => {
    if (node instanceof g.CSSPseudoElement) {
      const type = node.type;
      return [node.element, type === '::before' ? 1 : type === '::after' ? 2 : 3];
    }
    if (node == null) throw new TypeError('Expected a geometry node.');
    const svg = N.svgGeometry && N.svgGeometry(node);
    return [node, svg ? 4 : 0, svg];
  };
  const geometryPoint = (coords, i) => new g.DOMPoint(coords[i], coords[i + 1]);
  const geometryQuad = (coords, i) => new g.DOMQuad(
    geometryPoint(coords, i), geometryPoint(coords, i + 2), geometryPoint(coords, i + 4), geometryPoint(coords, i + 6));
  const mapSVGCoords = (xy, m) => {
    for (let i = 0; i < xy.length; i += 2) {
      const x = xy[i], y = xy[i + 1];
      xy[i] = m.a * x + m.c * y + m.e;
      xy[i + 1] = m.b * x + m.d * y + m.f;
    }
  };
  const readGeometry = (from, box, to, refBox, coords) => {
    const [a, sourceType, sourceSVG] = geometryNode(from);
    const [b, targetType, targetSVG] = to === undefined ? [null, 0] : geometryNode(to);
    if ((sourceSVG && sourceSVG.empty) || (targetSVG && targetSVG.empty)) {
      if (sourceSVG && sourceSVG.empty && !coords.length) return [];
      throw domError('The node has no box.', 'NotFoundError');
    }
    if (sourceSVG) {
      const {matrix, width, height} = sourceSVG;
      if (!coords.length) coords = [0, 0, width, 0, width, height, 0, height];
      mapSVGCoords(coords, matrix);
    }
    const localSVG = sourceSVG && !b;
    const out = N.geometry(a, sourceType, box, localSVG ? a : b, localSVG ? sourceType : targetType, refBox, ...coords);
    if (targetSVG) mapSVGCoords(out, targetSVG.matrix.inverse());
    return out;
  };
  const convertGeometry = (from, to, options, ...coords) => {
    const o = geometryOptions(options);
    return readGeometry(from, geometryBox(o.fromBox), to, geometryBox(o.toBox), coords);
  };
  const convertQuad = (q, from, to, options) => geometryQuad(convertGeometry(from, to, options,
    q.p1.x, q.p1.y, q.p2.x, q.p2.y, q.p3.x, q.p3.y, q.p4.x, q.p4.y), 0);
  for (const C of [g.Element, g.Text, g.Document, g.CSSPseudoElement]) {
    method(C, 'getBoxQuads', function (options = {}) {
      const o = geometryOptions(options);
      const box = geometryBox(o.box), relative = o.relativeTo;
      const coords = readGeometry(this, box, relative, 0, []);
      const result = [];
      for (let i = 0; i < coords.length; i += 8) result.push(geometryQuad(coords, i));
      return result;
    });
    method(C, 'convertQuadFromNode', function (quad, from, options = {}) {
      return convertQuad(g.DOMQuad.fromQuad(quad), from, this, options);
    });
    method(C, 'convertRectFromNode', function (rect, from, options = {}) {
      return convertQuad(g.DOMQuad.fromRect(rect), from, this, options);
    });
    method(C, 'convertPointFromNode', function (point, from, options = {}) {
      const p = g.DOMPoint.fromPoint(point);
      return geometryPoint(convertGeometry(from, this, options, p.x, p.y), 0);
    });
  }
  acc(g.Element, 'currentCSSZoom', function () { return 1; });
  acc(g.HTMLElement, 'scrollParent', function () {
    for (let n = this.parentElement; n; n = n.parentElement) {
      const cs = g.getComputedStyle(n);
      if (/(auto|scroll|hidden)/.test(cs.overflowY + cs.overflowX)) return n;
    }
    return document.scrollingElement;
  });

  // ------------------------------------------------------------------ console
  const counts = new Map();
  if (!console.countReset) hidden(console, 'countReset', function countReset(label = 'default') { counts.delete(String(label)); });
  if (!console.dirxml) hidden(console, 'dirxml', function dirxml(...args) { console.log(...args); });

  // ---------------------------------------------------- Service workers
  const swWorkers = new Map(), swRegistrations = new Map(), swPending = new Map(), swEventTasks = [];
  const swSnapshot = () => N.swSnapshot();
  const swRegData = (id) => swSnapshot().registrations.find(r => r.id === id);
  const swWorkerData = (id) => {
    const workers = swSnapshot().workers;
    for (let i = 0; i < workers.length; i++) if (workers[i].id === id) return workers[i];
    return undefined;
  };
  const swBase = () => g.document ? g.document.baseURI : g.location.href;
  const swError = (name, message) => name === 'TypeError' ? new TypeError(message) : domError(message, name);
  // Messages between clients and service worker realms are structured
  // clones serialized to JSON (service_worker.rs routes them). Transferred
  // MessagePorts are bridged by id: each bridge links a local port to one
  // peer realm, ('worker', id) or ('client', id), which relays the other end.
  const swClone = g.__rhClone, swBridges = new Map();
  let swBridgeNext = 0, swBridgePrefix = null;
  // Packets and envelopes hold the encoded form of messages: they are only
  // handled with functions bound before any page script.
  const swUncurry = Function.prototype.bind.bind(Function.prototype.call);
  const swMapGet = swUncurry(Map.prototype.get), swMapSet = swUncurry(Map.prototype.set), swShift = swUncurry(Array.prototype.shift);
  const swDefine = Object.defineProperty;
  // Messages are delivered with the interfaces and methods bound at startup:
  // a page's replacements never see a queued record.
  const swMapHas = swUncurry(Map.prototype.has), swMapDelete = swUncurry(Map.prototype.delete);
  const swDispatch = swUncurry(g.EventTarget.prototype.dispatchEvent);
  const SwEvent = g.Event, SwMessageEvent = g.MessageEvent, SwURL = g.URL;
  const swOrigin = swUncurry(Object.getOwnPropertyDescriptor(SwURL.prototype, 'origin').get);
  const swFreeze = Object.freeze;
  const swAppend = (a, value) => swDefine(a, a.length, { __proto__: null, value, writable: true, enumerable: true, configurable: true });
  const swPost = (kind, id, msg) => N.swPostMessage(kind, id, swClone.encodeRecord(msg));
  // The end that created a bridge is its originator ('o'), the end made from
  // the incoming id the receiver ('i'): both ends may share one realm when a
  // worker posts to itself, so lookups use the sender's end to pick the other.
  function swBridge(port, b, kind, id, origin) {
    swMapSet(swBridges, `${origin ? 'o' : 'i'}:${b}`, port);
    swClone.forwardPort(port, packet => swPost(kind, id, { t: 'port', b, o: origin, d: packet.d, ports: swOutgoing(kind, id, packet.ports) }));
  }
  function swOutgoing(kind, id, ports) {
    if (swBridgePrefix === null) { const s = swSnapshot(); swBridgePrefix = s.worker !== null ? `w${s.worker}` : `c${s.client}`; }
    const out = [];
    for (let i = 0; ports && i < ports.length; i++) {
      const b = `${swBridgePrefix}.${swBridgeNext++}`;
      swBridge(ports[i], b, kind, id, true);
      swAppend(out, b);
    }
    return out;
  }
  function swIncoming(kind, id, bridges) {
    const out = [];
    for (let i = 0; bridges && i < bridges.length; i++) {
      const ch = swClone.newChannel();
      swBridge(ch.port2, bridges[i], kind, id, false);
      swAppend(out, ch.port1);
    }
    return out;
  }
  // Serialize before any side effect: DataCloneError leaves ports untouched.
  function swSend(kind, id, message, transfer) {
    const packet = swClone.pack(message, transfer);
    return swPost(kind, id, { t: 'msg', d: packet.d, ports: swOutgoing(kind, id, packet.ports) });
  }
  function swPortMessage(m, kind, id) {
    const p = swMapGet(swBridges, `${m.o ? 'i' : 'o'}:${m.b}`);
    if (!p) return;
    const ports = swIncoming(kind, id, m.ports);
    swClone.enqueuePeer(p, { d: m.d, ports });
  }
  class ServiceWorker extends g.EventTarget {
    constructor() { super(); ILLEGAL(); }
    get scriptURL() { const w = swWorkerData(this[S].id); return w ? w.script : ''; }
    get state() { const w = swWorkerData(this[S].id); return w ? w.state : 'redundant'; }
    postMessage(message, transfer = undefined) {
      if (!arguments.length) throw new TypeError("Failed to execute 'postMessage' on 'ServiceWorker': 1 argument required, but only 0 present.");
      // A redundant worker cannot be started: the message is dropped after cloning.
      swSend('worker', this[S].id, message, transfer);
    }
  }
  tag(ServiceWorker, 'ServiceWorker');
  N.installHandlers(ServiceWorker.prototype, ['statechange', 'error']);
  const swWorker = id => {
    if (id === null || id === undefined) return null;
    if (!swMapHas(swWorkers, id)) swMapSet(swWorkers, id, make(ServiceWorker, { id }));
    return swMapGet(swWorkers, id);
  };
  // WebIDL: a promise-returning operation called on the wrong object, or
  // with too few arguments, rejects with a TypeError.
  const swBrand = (o, C) => o instanceof C && o[S] !== undefined;
  const illegal = () => Promise.reject(new TypeError('Illegal invocation'));
  const tooFew = (name, n) => Promise.reject(new TypeError(`Failed to execute '${name}': ${n} argument${n === 1 ? '' : 's'} required.`));
  class NavigationPreloadManager {
    constructor() { ILLEGAL(); }
    enable() { if (!swBrand(this, NavigationPreloadManager)) return illegal(); return Promise.resolve().then(() => { N.swPreload(this[S].registration, 'enable', ''); }); }
    disable() { if (!swBrand(this, NavigationPreloadManager)) return illegal(); return Promise.resolve().then(() => { N.swPreload(this[S].registration, 'disable', ''); }); }
    setHeaderValue(value) {
      if (!swBrand(this, NavigationPreloadManager)) return illegal();
      if (!arguments.length) return tooFew('setHeaderValue', 1);
      return Promise.resolve().then(() => { N.swPreload(this[S].registration, 'header', String(value)); });
    }
    getState() { if (!swBrand(this, NavigationPreloadManager)) return illegal(); return Promise.resolve().then(() => N.swPreload(this[S].registration, 'state', '')); }
  }
  tag(NavigationPreloadManager, 'NavigationPreloadManager');
  function swRegister(url, options, update) {
    return new Promise((resolve, reject) => {
      try {
        if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function') throw new TypeError('Service worker options must be a dictionary.');
        options = options || {};
        const script = new URL(`${url}`, swBase());
        const scope = new URL(options.scope === undefined ? './' : `${options.scope}`, options.scope === undefined ? script.href : swBase());
        const type = options.type === undefined ? 'classic' : `${options.type}`;
        if (type !== 'classic' && type !== 'module') throw new TypeError('Invalid service worker type.');
        const cache = options.updateViaCache === undefined ? 'imports' : `${options.updateViaCache}`;
        if (!['imports', 'all', 'none'].includes(cache)) throw new TypeError('Invalid updateViaCache value.');
        const id = N.swRegister(script.href, scope.href, cache, !!update, type === 'module');
        swMapSet(swPending, id, { __proto__: null, resolve, reject });
      } catch (e) { reject(e); }
    });
  }
  class ServiceWorkerRegistration extends g.EventTarget {
    constructor() { super(); ILLEGAL(); }
    get installing() { const r = swRegData(this[S].id); return swWorker(r && r.installing); }
    get waiting() { const r = swRegData(this[S].id); return swWorker(r && r.waiting); }
    get active() { const r = swRegData(this[S].id); return swWorker(r && r.active); }
    get navigationPreload() { return this[S].preload; }
    get scope() { const r = swRegData(this[S].id); return r ? r.scope : ''; }
    get updateViaCache() { const r = swRegData(this[S].id); return r ? r.cache : 'imports'; }
    get cookies() { return null; }
    update() {
      if (!swBrand(this, ServiceWorkerRegistration)) return illegal();
      const r = swRegData(this[S].id);
      if (!r || !r.registered) return Promise.reject(domError('The registration was unregistered.', 'InvalidStateError'));
      return swRegister(r.script, { scope: r.scope, updateViaCache: r.cache, type: r.module ? 'module' : 'classic' }, true);
    }
    unregister() { if (!swBrand(this, ServiceWorkerRegistration)) return illegal(); return Promise.resolve(N.swUnregister(this[S].id)); }
  }
  tag(ServiceWorkerRegistration, 'ServiceWorkerRegistration');
  N.installHandlers(ServiceWorkerRegistration.prototype, ['updatefound']);
  const swRegistration = id => {
    if (id === null || id === undefined) return null;
    if (!swMapHas(swRegistrations, id)) swMapSet(swRegistrations, id, make(ServiceWorkerRegistration, { id, preload: make(NavigationPreloadManager, { registration: id }) }));
    return swMapGet(swRegistrations, id);
  };
  class ServiceWorkerContainer extends g.EventTarget {
    constructor() { super(); ILLEGAL(); }
    get controller() { if (!swBrand(this, ServiceWorkerContainer)) throw new TypeError('Illegal invocation'); return swWorker(swSnapshot().controller); }
    get ready() { swReady(); return this[S].ready; }
    register(url, options = {}) { if (!arguments.length) return Promise.reject(new TypeError('A service worker script URL is required.')); return swRegister(url, options, false); }
    getRegistration(url = undefined) {
      if (!swBrand(this, ServiceWorkerContainer)) return illegal();
      return Promise.resolve().then(() => {
        const target = new URL(url === undefined ? g.location.href : `${url}`, swBase());
        if (target.origin !== g.location.origin) throw domError('The client URL has a different origin.', 'SecurityError');
        const regs = swSnapshot().registrations.filter(r => r.registered && target.href.startsWith(r.scope));
        regs.sort((a, b) => b.scope.length - a.scope.length);
        return regs.length ? swRegistration(regs[0].id) : undefined;
      });
    }
    getRegistrations() { if (!swBrand(this, ServiceWorkerContainer)) return illegal(); return Promise.resolve(swSnapshot().registrations.filter(r => r.registered).map(r => swRegistration(r.id))); }
    startMessages() { this[S].enabled = true; swFlushMessages(); }
  }
  tag(ServiceWorkerContainer, 'ServiceWorkerContainer');
  N.installHandlers(ServiceWorkerContainer.prototype, ['controllerchange', 'message', 'messageerror']);
  // Setting onmessage enables the client message queue, like startMessages().
  const swOnMessage = Object.getOwnPropertyDescriptor(ServiceWorkerContainer.prototype, 'onmessage');
  Object.defineProperty(ServiceWorkerContainer.prototype, 'onmessage', { get: swOnMessage.get, set: Object.getOwnPropertyDescriptor({ set onmessage(v) { swOnMessage.set.call(this, v); this.startMessages(); } }, 'onmessage').set, configurable: true, enumerable: true });
  for (const [n, C] of [['ServiceWorker', ServiceWorker], ['ServiceWorkerRegistration', ServiceWorkerRegistration], ['ServiceWorkerContainer', ServiceWorkerContainer], ['NavigationPreloadManager', NavigationPreloadManager]]) define(n, C);
  let readyResolve;
  const swContainer = make(ServiceWorkerContainer, { ready: new Promise(resolve => { readyResolve = resolve; }), settled: false, enabled: false });
  // The client message queue holds encoded messages.
  const swQueue = [];
  let swScheduled = false;
  // The client message queue is enabled by startMessages(), by setting
  // onmessage, or once the document has finished parsing (worker clients
  // have no document and start enabled).
  const swMessagesEnabled = () => swContainer[S].enabled || !g.document || g.document.readyState !== 'loading';
  function swFlushMessages() {
    if (swScheduled || !swQueue.length || !swMessagesEnabled()) return;
    swScheduled = true;
    setTimeout(() => {
      swScheduled = false;
      if (!swQueue.length || !swMessagesEnabled()) return;
      const entry = swShift(swQueue), m = entry.m, source = entry.source;
      const worker = swWorker(source), found = swWorkerData(source);
      const origin = swOrigin(new SwURL((found && found.script) || swBase()));
      let data, ports, ok = true;
      try { ports = swIncoming('worker', source, m.ports); data = swClone.deserialize(m.d, ports); } catch (e) { ok = false; }
      if (ok) swDispatch(swContainer, new SwMessageEvent('message', { __proto__: null, data, origin, lastEventId: '', source: worker, ports: swFreeze(ports) }));
      else swDispatch(swContainer, new SwMessageEvent('messageerror', { __proto__: null, origin, source: worker }));
      swFlushMessages();
    }, 0);
  }
  if (g.document && typeof g.document.addEventListener === 'function') g.document.addEventListener('DOMContentLoaded', swFlushMessages);
  function swReady() {
    if (swContainer[S].settled) return;
    const id = swSnapshot().ready;
    if (id !== null) { swContainer[S].settled = true; readyResolve(swRegistration(id)); }
  }
  N.registerProto('__sw_notify', function () {
    const events = N.swTakeEvents();
    for (let i = 0; i < events.length; i++) {
      const e = events[i];
      if (e.kind === 'resolve' || e.kind === 'reject') {
        const p = swMapGet(swPending, e.id);
        if (p) { swMapDelete(swPending, e.id); e.kind === 'resolve' ? p.resolve(swRegistration(e.value)) : p.reject(swError(e.name, e.message)); }
      } else if (e.kind === 'updatefound') {
        const r = swMapGet(swRegistrations, e.id);
        // The host drains the complete register() microtask checkpoint before
        // these tasks, and dispatches them before starting install.
        if (r) swAppend(swEventTasks, () => swDispatch(r, new SwEvent('updatefound')));
      } else if (e.kind === 'state') {
        const w = swMapGet(swWorkers, e.id); if (w) swDispatch(w, new SwEvent('statechange'));
      } else if (e.kind === 'controller') swDispatch(swContainer, new SwEvent('controllerchange'));
      else if (e.kind === 'message') {
        let m;
        try { m = swClone.decodeRecord(e.message); } catch (_) { continue; }
        // Port traffic is not gated by the client message queue.
        if (m.t === 'port') swPortMessage(m, 'worker', e.id);
        else { swAppend(swQueue, { __proto__: null, m, source: e.id }); swFlushMessages(); }
      }
    }
    swReady();
  });
  N.registerProto('__sw_notify_events', function () {
    for (let count = swEventTasks.length; count > 0; count--) swShift(swEventTasks)();
  });
  setNav('serviceWorker', swContainer);
  hidden(g, '__rhSW', { registration: swRegistration, worker: swWorker, send: swSend, incoming: swIncoming, portMessage: swPortMessage, clone: swClone });

  // Cache Storage shares byte records by origin across the profile's realms.
  const cacheOp = (op, id = 0, key = '', value = '') => N.cacheOperation(op, id, key, value);
  const cacheRequest = input => input instanceof g.Request || N.fetchClass(input) === 'Request' ? input : new g.Request(input);
  const cacheURL = req => { const u = new URL(req.url); u.hash = ''; return u.href; };
  // Snapshot the matching URL range. Reads that return responses include the
  // bytes from the same revision as the metadata.
  const cacheEntries = (id, request, opts = {}, bodies = false) => {
    const url = request ? cacheURL(request) : '';
    const snapshot = N.cacheQuery(id, url, !!opts.ignoreSearch, bodies);
    return { revision: snapshot.revision, entries: snapshot.entries.map(e => ({ key: e.key, record: JSON.parse(e.meta), response: e.response })) };
  };
  const cacheMatches = (record, request, opts) => {
    if (!request) return true;
    if (!opts.ignoreMethod && request.method !== 'GET') return false;
    let query = cacheURL(request), stored = record.request.url;
    if (opts.ignoreSearch) { query = query.split('?')[0]; stored = stored.split('?')[0]; }
    if (query !== stored) return false;
    if (!opts.ignoreVary) {
      const vary = new g.Headers(record.response.headers).get('vary');
      const previous = new g.Headers(record.request.headers);
      if (vary) for (const name of vary.split(',').map(n => n.trim().toLowerCase())) {
        if (name === '*' || previous.get(name) !== request.headers.get(name)) return false;
      }
    }
    return true;
  };
  // Each query builds its own Response, with an unconsumed body.
  const cacheDecode = (entry) => entry.response;
  const cacheEncode = (input, response) => {
    const request = cacheRequest(input);
    const url = new URL(request.url);
    if (!['http:', 'https:'].includes(url.protocol) || request.method !== 'GET') throw new TypeError('Cache requests must use HTTP(S) and GET.');
    if (N.fetchClass(response) !== 'Response') throw new TypeError('Cache.put requires a Response.');
    if (N.fetchBodyUnusable(response)) throw new TypeError('Response body is already used or locked');
    // The native capture takes the response's metadata and body from the
    // object itself; the headers here only serve Vary matching in this batch.
    const record = {
      request: { url: cacheURL(request), headers: Array.from(request.headers.entries()) },
      response: { headers: Array.from(response.headers.entries()) },
    };
    // Only a body over the script's own stream has to be read here.
    const own = N.handOverFetchBody(response, N.bodyLimit('cache'), () => domError('Cache entry exceeds the storage quota', 'QuotaExceededError'));
    // An abort ends the read; it is reported with the signal's reason.
    const aborted = () => { const state = N.fetchBodyAbort(response); if (state) throw state.reason; };
    return Promise.resolve(own).then(fallback => N.cacheCapture(response, fallback?.bytes))
      .then(capture => { aborted(); return { request, record, capture }; }, error => { aborted(); throw error; });
  };
  const cacheStoreBatch = (id, entries) => {
    const keys = entries.map(entry => JSON.stringify(entry.record.request));
    const urls = entries.map(entry => entry.record.request.url);
    const metas = entries.map(entry => JSON.stringify(entry.record));
    const captures = entries.map(entry => entry.capture);
    // A renderer may update the cache between the match and commit. Retry
    // using one revision for every match in this batch.
    retry: for (;;) {
      let revision = null;
      const removals = new Set();
      for (const entry of entries) {
        const snapshot = cacheEntries(id, entry.request);
        if (revision !== null && revision !== snapshot.revision) continue retry;
        revision = snapshot.revision;
        for (const previous of snapshot.entries) if (cacheMatches(previous.record, entry.request, {})) removals.add(previous.key);
      }
      if (revision === null) revision = cacheEntries(id, null).revision;
      if (N.cacheBatchOperation(id, Array.from(removals), keys, urls, metas, captures, revision)) return;
    }
  };
  class Cache {
    constructor() { ILLEGAL(); }
    match(req, opts = {}) {
      if (!swBrand(this, Cache)) return illegal();
      if (!arguments.length) return tooFew('match', 1);
      return this.matchAll(req, opts).then(list => list[0]);
    }
    matchAll(req = undefined, opts = {}) {
      if (!swBrand(this, Cache)) return illegal();
      return Promise.resolve().then(() => {
        const request = req === undefined ? null : cacheRequest(req);
        return cacheEntries(this[S], request, opts, true).entries.filter(e => cacheMatches(e.record, request, opts)).map(cacheDecode);
      });
    }
    add(req) { if (!swBrand(this, Cache)) return illegal(); if (!arguments.length) return tooFew('add', 1); return this.addAll([req]); }
    addAll(reqs) {
      if (!swBrand(this, Cache)) return illegal();
      if (!arguments.length) return tooFew('addAll', 1);
      return Promise.resolve().then(() => {
        const requests = Array.from(reqs, cacheRequest);
        for (const r of requests) if (r.method !== 'GET' || !['http:', 'https:'].includes(new URL(r.url).protocol)) throw new TypeError('Cache requests must use HTTP(S) and GET.');
        return Promise.all(requests.map(request => g.fetch(request).then(response => {
          if (!response.ok) throw new TypeError('Cache.addAll request failed.');
          return cacheEncode(request, response);
        })));
      }).then(entries => {
        // Each entry is compared with the earlier ones, using the earlier response's Vary.
        for (let i = 1; i < entries.length; i++) for (let j = 0; j < i; j++) {
          if (cacheMatches(entries[j].record, entries[i].request, {})) throw domError('Cache.addAll cannot contain duplicate requests.', 'InvalidStateError');
        }
        return cacheStoreBatch(this[S], entries);
      });
    }
    put(req, response) { return Promise.resolve().then(() => cacheEncode(req, response)).then(e => cacheStoreBatch(this[S], [e])); }
    delete(req, opts = {}) {
      if (!swBrand(this, Cache)) return illegal();
      if (!arguments.length) return tooFew('delete', 1);
      return Promise.resolve().then(() => {
        const request = cacheRequest(req);
        for (;;) {
          const snapshot = cacheEntries(this[S], request, opts);
          const removals = snapshot.entries.filter(entry => cacheMatches(entry.record, request, opts)).map(entry => entry.key);
          if (N.cacheBatchOperation(this[S], removals, [], [], [], [], snapshot.revision)) return removals.length !== 0;
        }
      });
    }
    keys(req = undefined, opts = {}) {
      if (!swBrand(this, Cache)) return illegal();
      return Promise.resolve().then(() => {
        const request = req === undefined ? null : cacheRequest(req);
        return cacheEntries(this[S], request, opts).entries.filter(e => cacheMatches(e.record, request, opts)).map(e => new g.Request(e.record.request.url, { headers: e.record.request.headers }));
      });
    }
  }
  tag(Cache, 'Cache');
  class CacheStorage {
    constructor() { ILLEGAL(); }
    match(req, opts = {}) {
      if (!(this instanceof CacheStorage)) return illegal();
      if (!arguments.length) return tooFew('match', 1);
      return Promise.resolve().then(() => {
        const names = opts.cacheName !== undefined ? [String(opts.cacheName)] : cacheOp('names');
        return names.reduce((p, name) => p.then(hit => {
          if (hit) return hit;
          const id = cacheOp('find', 0, name);
          return id === undefined ? undefined : make(Cache, id).match(req, opts);
        }), Promise.resolve(undefined));
      });
    }
    has(name) { if (!(this instanceof CacheStorage)) return illegal(); if (!arguments.length) return tooFew('has', 1); return Promise.resolve().then(() => cacheOp('names').includes(String(name))); }
    open(name) { if (!(this instanceof CacheStorage)) return illegal(); if (!arguments.length) return tooFew('open', 1); return Promise.resolve().then(() => make(Cache, cacheOp('open', 0, String(name)))); }
    delete(name) { if (!(this instanceof CacheStorage)) return illegal(); if (!arguments.length) return tooFew('delete', 1); return Promise.resolve().then(() => cacheOp('delete', 0, String(name))); }
    keys() { if (!(this instanceof CacheStorage)) return illegal(); return Promise.resolve().then(() => cacheOp('names')); }
  }
  tag(CacheStorage, 'CacheStorage');
  define('Cache', Cache);
  define('CacheStorage', CacheStorage);
  const caches = make(CacheStorage);
  Object.defineProperty(g, 'caches', { get: Object.getOwnPropertyDescriptor({ get caches() { if (this !== g && this !== undefined && this !== null) throw new TypeError('Illegal invocation'); return caches; } }, 'caches').get, configurable: true, enumerable: true });

  // Scroll methods return a promise settled when the scroll completes
  // (CSSOM View): at once for an instant scroll, else when the smooth
  // scrolls of the call end; `interrupted` if another scroll cut one short.
  // (A bad argument still throws from the call itself.)
  const scrollPromise = N.scrollPromise;
  const promiseScroll = (o, name) => {
    const d = o && Object.getOwnPropertyDescriptor(o, name);
    if (!d || typeof d.value !== 'function') return;
    const f = d.value;
    const w = { [name](...args) {
      const mark = scrollPromise();
      f.apply(this, args);
      const ids = scrollPromise(mark);
      if (ids === null) return Promise.resolve({ interrupted: false });
      return new Promise((resolve) => {
        const poll = () => {
          const interrupted = scrollPromise(undefined, ids);
          if (interrupted === null) setTimeout(poll, 16);
          else resolve({ interrupted });
        };
        setTimeout(poll, 0);
      });
    } }[name];
    Object.defineProperty(w, 'length', { value: 0, configurable: true });
    Object.defineProperty(o, name, Object.assign({}, d, { value: w }));
  };
  if (g.Element) for (const n of ['scroll', 'scrollTo', 'scrollBy', 'scrollIntoView']) promiseScroll(g.Element.prototype, n);

  // Element.checkVisibility(options) (CSSOM View): no box (disconnected,
  // display: none on it or a flat-tree ancestor, under content-visibility:
  // hidden) → false; optionally opacity 0 / visibility not visible too.
  if (g.Element && g.getComputedStyle) {
    const flatParent = (n) => {
      if (n.assignedSlot) return n.assignedSlot;
      const p = n.parentNode;
      if (p && p.nodeType === 11 && p.host) return p.host;
      return p && p.nodeType === 1 ? p : null;
    };
    // HTMLElement.scrollParent() (CSSOM View): the nearest ancestor scroll
    // container along the containing block chain (fixed / absolute boxes
    // skip ancestors that do not contain them); the document's scrolling
    // element at the root; null for the root and boxless elements.
    const scrollContainer = (s) => !['visible', 'clip'].includes(s.overflowX || s.overflow) || !['visible', 'clip'].includes(s.overflowY || s.overflow);
    const fixedCB = (s) => (s.transform && s.transform !== 'none') || /paint|layout|strict|content/.test(s.contain || '') || (s.filter && s.filter !== 'none') || /transform/.test(s.willChange || '');
    // The `scrollParent` attribute (an accessor, as the IDL has it).
    if (g.HTMLElement) Object.defineProperty(g.HTMLElement.prototype, 'scrollParent', {
      get: Object.defineProperty(function () {
        if (!(this instanceof g.HTMLElement)) throw new TypeError('Illegal invocation');
        const d = this.ownerDocument;
        if (!this.isConnected || this === d.documentElement || this === d.scrollingElement) return null;
        const own = g.getComputedStyle(this);
        if (own.display === 'none' || own.display === 'contents') return null;
        let pos = own.position;
        for (let n = flatParent(this); n; n = flatParent(n)) {
          if (n === d.documentElement) return pos === 'fixed' ? null : d.scrollingElement;
          const s = g.getComputedStyle(n);
          if (s.display === 'contents') continue;
          if (pos === 'fixed') {
            if (!fixedCB(s)) continue;
            pos = s.position;
          } else if (pos === 'absolute') {
            if (s.position === 'static' && !fixedCB(s)) continue;
            pos = s.position;
          } else {
            pos = s.position;
          }
          if (n !== d.body && scrollContainer(s)) return n;
        }
        return pos === 'fixed' ? null : d.scrollingElement;
      }, 'name', { value: 'get scrollParent' }),
      configurable: true, enumerable: true,
    });
    Object.defineProperty(g.Element.prototype, 'checkVisibility', {
      value: function checkVisibility(options = undefined) {
        if (!(this instanceof g.Element)) throw new TypeError('Illegal invocation');
        const o = options || {};
        if (!this.isConnected) return false;
        const checkOpacity = !!(o.checkOpacity || o.opacityProperty);
        const checkVis = !!(o.checkVisibilityCSS || o.visibilityProperty);
        // (Skipped contents of `content-visibility: auto` off screen.)
        if (o.contentVisibilityAuto && N.inSkippedContents(this)) return false;
        for (let n = this, self = true; n; n = flatParent(n), self = false) {
          // Not in the flat tree: a child of a shadow host no slot takes, or
          // what a closed <details> hides.
          const p = n.parentNode;
          if (p && p.nodeType === 1) {
            if (p.shadowRoot && !n.assignedSlot) return false;
            if (p.localName === 'details' && !p.open && n !== p.querySelector(':scope > summary')) return false;
          }
          const s = g.getComputedStyle(n);
          if (s.display === 'none' || (self && s.display === 'contents')) return false;
          if (!self && s.getPropertyValue('content-visibility') === 'hidden') return false;
          if (checkOpacity && Number(s.opacity) === 0) return false;
        }
        if (checkVis && g.getComputedStyle(this).visibility !== 'visible') return false;
        return true;
      },
      writable: true, configurable: true, enumerable: true,
    });
  }
  for (const n of ['scroll', 'scrollTo', 'scrollBy']) {
    if (Object.prototype.hasOwnProperty.call(g, n)) promiseScroll(g, n);
    else if (g.Window) promiseScroll(g.Window.prototype, n);
  }
})();
