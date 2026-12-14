# Development plan

RabbitHole's goal is a usable browser with its own HTML, CSS, JavaScript,
WebAssembly, layout and rendering engines. Platform integration, TLS, font
shaping and media codecs currently use the dependencies listed in the
[README](../README.md#dependencies). Compatibility percentages measure specific
test corpora; they do not establish that every real site works.

The work is organised in six phases, in this order. The same table appears in
the README.

| Phase | Status |
|---|---|
| 1. Engines and web compatibility | Mostly done |
| 2. Usability | In progress for 0.2.65 |
| 3. GPU compositing | Design written, milestone 1 in progress |
| 4. Multiprocess and sandboxing | Renderer processes on by default on Linux, macOS and Windows x64 MSVC |
| 5. Optimizing JIT and JIT hardening | Baseline hardening in progress. Optimizing tier planned |
| 6. Embeddable engine | Not started |

Each delivery requires relevant regressions, comparison with the previous
baseline, workspace tests and updated builds. A failing test must not disappear
merely because the baseline was regenerated.

The start page gets its full version from Cargo and its current compatibility
counts from the committed baseline files. Measurement dates and workload scope
remain attached to the results; historical performance numbers must be replaced
only after a measured run. See [the measurement records](../tools/metrics/README.md).

## Phase 1. Engines and web compatibility

**Status:** mostly done; remaining work is long-tail.

**Exit criteria:** conformance suites at the levels recorded in the README and
the smoke-site list usable.

### Recovered work validated

- DOM: streaming HTML parsing, `document.write`, DOM parsing/serialization,
  scrolling and form-associated custom elements were recovered. WPT comparison
  against the original corpus exposed iframe, worker, messaging and Blob
  regressions; these were fixed before refreshing the baseline.
- JavaScript: the conformance fixes, optional-chain deletion, callback
  improvements and checked lazy parser were recovered. test262 gained 80
  passes without regressions; checked lazy parsing remains opt-in.
- CSS: custom text-overflow markers and dynamic line-clamp regression coverage
  were added. Combined validation also fixed repeated scroll translations
  when reusing cached layout. Continue with the remaining overflow and
  compositing cases.

### Complete parsing and improve real-page responsiveness

- Make lazy parsing report early errors before script execution. The checked
  parallel validator is an intermediate implementation; reduce its overhead
  before changing its default.
- Improve expensive DOM operations, calls and allocations using profiles from
  real pages. Keep scrolling and browser controls responsive during script work.
- Continue parser reentrancy and speculative loading, with tests covering
  parser-inserted scripts, asynchronous work and incremental layout.

### Raise web-platform and rendering compatibility

- DOM priorities: CSSOM View, HTML/DOM parsing, custom elements, events,
  collections and file APIs, guided by reproducible WPT failures.
- CSS priorities: overflow, compositing, positioned inline containing blocks,
  masking, selectors/nesting, transforms, images and borders.
- Continue realm integration and the partial Service Worker and WebGL milestones
  below; neither implementation completes platform compatibility.
- Intl and Temporal remain deferred.

### Experimental WebGL

WebGL1 and WebGL2 are experimental software implementations in `crates/webgl`.
[The current surface and limits](webgl.md) are the reference; this section only
summarises them. It covers GLSL ES 1.00 and 3.00 shaders compiled and interpreted in
Rust, points, lines and triangles with depth, stencil, scissor and blending,
2D, cube, 3D and array textures with mipmaps and sampler objects,
framebuffers with up to four color attachments (WebGL1 through
`WEBGL_draw_buffers`), `blitFramebuffer`, instancing, vertex array objects,
uniform buffers and transform feedback. Some of these (stencil, face culling)
have code-only evidence; webgl.md marks which. The Khronos
conformance figures are in the
[0.2.61 record](benchmarks/compatibility-2026-12-03-v0.2.61.md#webgl-khronos-conformance-suite).
These features do not establish WebGL conformance or Three.js compatibility.

Next, what [webgl.md](webgl.md) lists as not supported: multisampled
rendering (`antialias` is always false), compressed textures, extensions not
listed there, `TIME_ELAPSED` queries, integer bit-manipulation built-ins and
WebGPU, and full conformance with Three.js compatibility. Exposed unsupported
commands must keep reporting errors until implemented.

### Service Worker lifecycle, memory cache and controlled navigation

Classic Service Worker scripts now execute in isolated worker realms, with
registration, install/activate lifetimes, rejected-install handling, updates,
waiting workers, `skipWaiting`, `clients.claim` and controller notifications.
Origin-scoped Cache API entries hold actual response bytes and shared storage
within an engine instance. This state survives document changes in that
instance, but does not survive engine shutdown or share state across independent
engines. Controlled documents' `window.fetch()` now dispatches `FetchEvent`,
supports asynchronous `respondWith()` responses and network fallback, and can
receive cached bytes without a network request. Worker-initiated fetches go
directly to the network, avoiding recursive interception. Initially controlled
top-level GET HTTP(S) navigation now also works in `Engine::load()` and the
asynchronous GUI, including cached HTML with a stopped server in the same Engine.
The committed page adopts the reserved client and retains its realm while
external scripts arrive. Headers, referrer filtering, redirect response policies
and cumulative cookie/Fetch Metadata state have local HTTP regression coverage.
Stop and superseding navigation propagate abort to `event.request.signal` and
discard stale delivery without replacing the old page before commit. See
[the lifecycle, cache and navigation scope](service-workers.md).

Cache Storage now enforces configurable encoded-data budgets, with atomic
`put()`/`addAll()` rejection on quota overflow. StorageManager persistence requests
report the volatile backend honestly; shelf-wide estimation remains incomplete.

Next: common storage accounting and opt-in Cache Storage persistence with restart
tests, plus interception for POST, frames and other resource loaders. Initially uncontrolled navigation still uses the
existing loader, including redirects into a registered scope. Registrations and
Cache Storage remain memory-only within one Engine and are not shared across
independent tabs; the separate HTTP cache's disk storage does not persist Service
Worker state. Module Service Workers, messaging, client enumeration, navigation
preload and physical cancellation of existing HTTP transport also remain open.

### MCP reading

Implement the [MCP reading milestone](mcp-reading-plan.md) on the development
revision current at that time. Prioritise context around matches, multiple
search terms and `open` with an inline search, then lighter article reading
and summaries. Preserve refs, untrusted-content fences and existing defaults;
keep tool definitions within the recorded size budget. Verify gains with ten
RH-AGENT-001 runs per arm before publishing performance claims.

## Phase 2. Usability

**Status:** in progress for 0.2.65.

**Exit criteria:** daily browsing of the smoke sites on both Android test
phones without crashes or memory kills.

### Smoke sites and builds

Use the fixed smoke-test list in `scripts/site-smoke.sh` and inspect rendered
screenshots. Test navigation, links, forms, scrolling, media and session restore
in the desktop browser. DOM/text counts alone do not verify these interactions.
Track regressions separately from network errors and external bot challenges.

Google Account screens have reported layout and keyboard-interaction gaps.
The password caret's UTF-8 crash has a regression fix, but full authenticated
sign-in still needs interactive validation.

Publish platform builds from the tested revision and record which revision
each executable contains. Expand macOS/Linux packaging and Windows execution
coverage alongside compatibility work.

### In progress

- Android app and mobile UI, checked on two real phones.
- Memory reduction: allocator page decommit and discarding of background tabs.
- Crash reports.
- [Ad and tracker blocking](adblock.md) is available in Settings and off by default.

Next: finish these items, then run the smoke list on both phones and record the
result with its date and revision.

## Phase 3. GPU compositing

**Status:** design written; milestone 1 in progress, behind a flag and off by
default. The design document lands with milestone 1.

**Design summary:** keep the software rasterizer for page pixels. Move
per-frame composition (scroll, fixed and sticky layers, transform and opacity
animations, browser chrome) to the GPU through OpenGL or OpenGL ES (`glow` and
`glutin`), enabled with `RH_GPU_COMPOSITE=1`, with a software fallback always
available.

Milestones:

1. A GPU presenter for scroll, fixed/sticky and transform/opacity layers on
   desktop, then Android, with a measurement harness and pixel comparison
   against the software path.
2. Damage-based tile uploads, video planes as textures, and chrome caching.
3. A Metal backend on macOS, and GPU compositing on by default where it is
   measured to be better.

**Exit criteria:** scrolling and transform/opacity animations composited on the
GPU on desktop and Android, pixel-identical to the software path, with measured
gains.

## Phase 4. Multiprocess and sandboxing

**Status.** Linux, macOS and Windows x64 MSVC use site-keyed renderer processes by default.
The OS sandbox uses seccomp-bpf with Landlock where available on Linux
x86-64 and AArch64, Seatbelt on macOS and a restricted AppContainer with
Win32k lockdown and a single-process job on Windows. The browser brokers network,
cookies, storage and files and handles audio output. `RH_MULTIPROCESS=0`
selects thread mode. Other Windows targets and Android default to threads.

The desktop browser assigns a site before a popup loads a web document.
Cross-site redirects can change processes before the next request. Reaching
the process limit can block a navigation. A cross-site frame has its own
browser-managed route and a storage partition scoped to its top document
and site. The browser composites its pixels and routes input and messages.
See the [process model](multiprocess.md#process-model).

Further work includes broader frame and embedded sign-in compatibility,
more coverage for opaque responses, and isolation on additional platforms.
Use the [security reporting policy](../SECURITY.md) for suspected failures.

**Exit criteria:** site-isolated renderer processes with an OS sandbox on each
desktop platform and Android.

## Phase 5. Optimizing JIT and JIT hardening

**Status:** not started for the optimizing tier. The baseline JIT is on by
default on x86-64 and AArch64 desktop builds and on Android arm64.

The baseline JIT, loop OSR, runtime helpers and incremental-GC barriers are
implemented. Native compilation has been on by default on x86-64 since 0.1.21.
The only same-build JIT-versus-interpreter Speedometer figure is +2.0 % on
x86-64 from 2026-11-17
([measurement](benchmarks/speedometer-2026-11-17-jit-default.md)); it is being
re-measured. See [the design and implementation record](jit-design.md),
especially the Stage 2 sections; the initial feasibility study is historical.

Remaining baseline JIT work, kept from the earlier plan (step 4 stays the bar
for any future change of default):

1. Reduce native call/return and resumption overhead, preserving the
   interpreter's frame semantics, exceptions, realm changes and watchdog.
2. Measure interpreter versus JIT on the same build, with alternating runs:
   `perf`, framework workloads and Speedometer. Report compilation time and
   code memory alongside execution time.
3. Investigate remaining overhead, including frame setup and executable-memory
   allocation, only when profiles show a useful target.
4. Enable by default only after compatibility and GC-stress checks pass,
   no microbenchmark falls below 0.95 times interpreter throughput, and
   Speedometer shows a repeatable improvement. Windows additionally needs
   execution tests on a real Windows machine; a cross-build alone is insufficient.

The baseline checks now cover executable memory budgets and Windows page
permissions. JavaScript and x86-64 WebAssembly load numeric literals from
data memory. Changing a literal must preserve the tested native instruction
sequence. Randomized constant blinding, wider coverage-guided fuzzing and
an independent audit remain open.

**Exit criteria:** measured Speedometer speedups over the baseline JIT, plus
hardening.

## Phase 6. Embeddable engine

**Status:** not started.

Provide a stable Rust API around `crates/engine`. Headless use is already
exercised by the CLI and the MCP server.

**Exit criteria:** a stable Rust API to embed the engine in other applications.
