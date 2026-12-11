# Features

What the engines implement today, by area. Conformance figures and their
conditions are in the [README](../README.md#numbers-with-context); current gaps are listed
under [known limitations](../README.md#known-limitations).

**Parsing & styling**

- Spec HTML tokenizer and tree builder (WHATWG parsing algorithm, fragments,
  templates, declarative shadow DOM), XML parser for XHTML/SVG documents,
  WHATWG URL parser with IDNA, the full Encoding Standard.
- CSS: selectors level 4 (`:is`/`:where`/`:has`/`:not`, `:host`/`::slotted`),
  cascade layers (`@layer`), `@media`/`@supports`/`@font-face`/
  `@keyframes`, custom properties, `calc()`/`min()`/`max()`/`clamp()` mixing
  percentages and lengths, modern colors (`oklch`, `lab`, `color-mix`,
  `light-dark`), containment, CSS transitions and animations.
- Incremental restyle and relayout (only dirty subtrees, including shadow
  trees), so pages that mutate the DOM constantly stay responsive.

**Layout & painting**

- Block, inline (with block-in-inline splitting), floats, CSS 2.1 tables,
  flexbox, grid, positioning (relative/absolute/fixed/
  sticky), stacking contexts, vertical writing modes, Unicode bidi.
- Own software rasterizer: anti-aliased paths and strokes, gradients, shadows,
  per-corner radii, 2D/3D-flattened transforms, filters and `backdrop-filter`,
  masks, opacity layers, the top layer for modal dialogs.
- Text shaping with OpenType features (ligatures, kerning, Arabic joining,
  right-to-left runs), color emoji (COLR/CPAL, CBDT, sbix), web fonts
  (TTF/OTF/WOFF/WOFF2), system font discovery.
- Form controls drawn with Chrome's look and `appearance` support; images in
  PNG, JPEG, GIF/APNG/WebP (animated) and AVIF, responsive images and lazy
  loading; own SVG renderer.

**JavaScript and WebAssembly**

- Own JavaScript engine (`crates/js`): lazy parser and compiler, register-based
  interpreter with hidden classes and inline caches, 8-byte NaN-boxed values,
  size-class allocator, mark-and-sweep GC, ES2025 language and standard library
  (including `SharedArrayBuffer`/`Atomics` across threads) and ECMA-402 `Intl`,
  ES modules, own regular expression engine, and a baseline JIT with loop
  OSR on x86-64 and AArch64. `--jit=off` selects the interpreter.
- Own WebAssembly engine (`crates/wasm`): validator, interpreter and a
  baseline x86-64 compiler; the `WebAssembly` JS API in pages and workers.
- Web platform (`crates/script`): the full WebIDL surface of DOM, HTML, CSSOM,
  Shadow DOM and custom elements, events (pointer, keyboard, wheel), observers
  (Mutation/Intersection/Resize), canvas 2D, fetch/XHR with CORS, WebSocket,
  EventSource, Streams, IndexedDB, Web Crypto, Workers, iframes with
  same-origin scripting and `postMessage`, history and Navigation API.
- Experimental WebGL1 and WebGL2: own software GLSL ES 1.00/3.00 compiler and
  interpreter, clipping and rasterizer for points, lines and triangles, vertex
  and index buffers, uniforms (including uniform buffers), depth, stencil and
  blending, 2D, cube, 3D and array textures with mipmaps, framebuffers with up
  to four color attachments (WebGL1 through `WEBGL_draw_buffers`), instancing, transform feedback, canvas
  presentation and `readPixels`. Shaders may use loops, `switch`, `discard`,
  arrays, structs, integers and screen-space derivatives. See
  [supported operations, limits and the evidence for each](webgl.md); these
  are rendering subsets, not full WebGL conformance.
- Service Worker lifecycle: classic scripts run in an isolated worker realm,
  with installation/activation, `waitUntil`, updates, `skipWaiting` and
  `clients.claim`. Registrations and origin-scoped Cache API data live in memory
  within an engine instance. Controlled documents' `window.fetch()` requests
  dispatch `FetchEvent` and can receive real responses through `respondWith`,
  including Cache API matches and worker-initiated network fetches. Initially
  controlled top-level GET HTTP(S) navigation also works through `Engine::load`
  and the asynchronous GUI loader, including cached HTML after the server stops
  within that same engine. See [the supported scope](service-workers.md).

**Media**

- Audio output on Windows (WASAPI), Linux (PulseAudio/PipeWire/ALSA loaded at
  run time) and macOS (CoreAudio); MP3, AAC, FLAC, Vorbis, Opus, WAV.
- `<audio>`/`<video>` and Media Source Extensions (YouTube plays), AV1 and VP9
  video in pure Rust, H.264 through the system decoder (Media Foundation on
  Windows, VideoToolbox on macOS, `AMediaCodec` on Android; see
  [media codec support](media.md)), Web Audio basics.

**Networking & the browser**

- Own HTTP/2 (HPACK, flow control) and HTTP/1.1 over rustls, memory + disk HTTP
  cache, cookies with SameSite/partitioning, CORS, gzip/deflate/brotli/zstd,
  WebSocket and EventSource clients.
- Desktop UI drawn by the engine: tabs (pinning, drag, reopen), omnibox with
  suggestions, history, bookmarks (Netscape HTML import/export), downloads with
  pause/resume, settings, session restore, private windows, print to PDF,
  developer tools (console, elements, network), automatic handling of cookie
  consent dialogs (`about:autocookies`). A Rust panic on one tab's content thread
  is reported as a crashed tab instead of closing the browser; this is not
  process isolation (see the README's security notice).
- "Open in default browser" (main menu, `Ctrl+Shift+X`) and "Open link in
  default browser" (first entry of the link context menu, on desktop and Android)
  send an `http` or `https` address to the system's default browser; other
  schemes are refused. On Linux and Windows, when RabbitHole is detected as the
  default browser the address is copied instead. macOS does not detect this:
  RabbitHole has no app bundle and cannot be registered as the `http` handler
  there. On Android the app excludes itself and falls back to a chooser when no
  other default browser is set.
