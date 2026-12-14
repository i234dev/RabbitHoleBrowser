# Changelog

Release notes, newest first. Up to 0.2.64 they were kept in the status
section of the [README](README.md); they are reproduced here unchanged,
grouped under one heading per version. Each measurement keeps the date,
corpus and conditions given in its linked record; older figures are
historical and are not refreshed.

## 0.2.69

The following isolation changes apply to the default desktop process mode.

The browser keeps a renderer tied to its assigned site. Cross-site
popups and redirects can switch processes before loading the destination.
At capacity, a navigation can be refused. A rejected form submission is
never replayed automatically.

Supported cross-site frames now run outside their owner's process. The
browser routes messages and input, checks embedding restrictions and
composes the visible surfaces, including video. Fixed and sticky frames
follow the owner's layers during scrolling. Embedded storage is
temporary and scoped to the top document and site. Some sign-in flows,
opaque sandboxed frames and large frame trees remain unsupported.
`ui-bench` can follow redirects and capture a composited viewport.

The browser checks opaque responses before delivery. A disposable
sandboxed process checks ambiguous classic scripts without executing
them. The browser also validates subsequent media byte ranges. See
[network broker limits](docs/multiprocess.md#network-broker-milestone-2).

Open a dedicated folder to allow local pages to use sibling resources.
Selecting one file limits access to that file. Windows also checks
directory handles and refuses junctions and offline files.

Private windows and UI test sessions create exclusive temporary profile
directories. Closing the last IndexedDB registry owner explicitly releases
the profile lock.

Web Crypto, blob URLs and WebSocket nonces and masks use operating system
randomness. If the source fails, `getRandomValues` leaves the destination
unchanged and reports an error.

The JITs share an executable memory budget. The x86-64 WebAssembly
compiler loads module literals from data memory. Windows checks page
permissions, limits DLL loading in child processes and prohibits dynamic
code in the script checker and interpreter-only renderers. The optional
AVC experiment remains excluded from the standard Windows build.

See the [process model](docs/multiprocess.md#process-model) for boundaries
and compatibility limits and [SECURITY.md](SECURITY.md) for reporting.

## 0.2.68

The Windows x64 MSVC GUI now runs web content in sandboxed renderer
processes by default. The browser verifies a restricted token, an empty
low-privilege AppContainer, a single-process job and Win32k lockdown.
A failed sandbox check stops the renderer. The browser limits crash
recovery attempts and can keep the window open when a renderer fails.
See the [Windows process model](docs/multiprocess.md#windows-experimental)
for the remaining isolation limits.

The browser coordinates IndexedDB transactions and retains Cache Storage
across renderer changes in a session. The segmented IndexedDB disk format
remains limited to isolated test profiles. Image downscaling reuses bounded
filter weights.

External JavaScript modules now run once per URL in a document, including
when a dependency imports the entry script again. The loader checks the
content security policy for each importer, including object URLs and
redirects during parallel module downloads. Scripts inserted with object
URLs also honor integrity metadata.

Sticky elements and their descendants now report their displaced positions
to scripts. Nested sticky boxes account for their parents' movement. The
renderer resolves CSS math expressions in sticky insets before sending
layers to the browser so headers stay in place between frames. Linux and
Windows reclaim a shared frame slot if the message cannot be queued.

The `ui-session` test driver can capture a page immediately after a wheel event
and again after the renderer responds. On Windows it reports browser
refusal log lines and rejected renderer messages separately.

Video playback now checks decoder startup before accepting a file's
metadata. A page can fall back to another source if the preferred video
cannot open. Video-only fragmented MP4 files with an empty duration header
use packet times to determine their end. Windows probes the system decoder
without requiring a delayed OLE32 import to succeed. The sandbox can still
prevent H.264 playback. The [software AVC experiment](docs/media.md#windows-avc-experiment)
requires a separate build and explicit run-time opt-in.

The [Windows measurements from 13 December 2026](docs/benchmarks/windows-2026-12-13.md)
cover the earlier candidate `4b9b453b`. Earlier compatibility and performance
results keep their original revisions.

## 0.2.67

On macOS, the renderer sends each frame from the IPC writer. When
three frame buffers are busy, a tab can request a fourth for a canvas
of up to 16 MiB within the existing process budget. The browser owns
the image storage and waits for a complete frame before displaying it.

On 12 December 2026, we compared `bec13e66` with 0.2.66 (`df2518e5`)
on a MacBook Air M5 running macOS 27.2.1 on AC power. The default UI
scored 0.32% lower on Speedometer 3.1 (`1386415be8fe`). The median
score ratio was 0.99675 across 20 alternating pairs of three iterations
at 1280 × 900, using ARM64 release builds with JIT enabled.

On the same Mac, `bec13e66` passed 2,049,798 of 2,167,450 WPT cases
(94.5719%). The 0.2.66 build passed 2,049,792 of 2,167,448 (94.5717%).
Each revision ran 38,242 pages of corpus `831baf28` with Cargo profile
`ci`, four workers and a 5 s base timeout. Five pages with fewer passes
on the candidate showed intermittent results on repeat runs.
[Measurements and conditions](docs/benchmarks/desktop-2026-12-12-v0.2.67.md)

The Linux and macOS GUI starts tabs in renderer processes by default.
Set `RH_MULTIPROCESS=0` to use threads. Windows and Android continue
to use threads. The startup log and `about:version` identify the selected
mode. Cross-site iframes share their parent renderer, and the renderer
limit can group different sites. Popups start in the opener’s process.
Site isolation is incomplete. The cross-site response filter implements
a CORB-like denylist and covers only part of ORB. [Process model](docs/multiprocess.md#process-model)

On 11 December 2026, integrated candidate `785110c1` scored 0.52% lower than the
0.2.65 baseline in 20 paired headless Speedometer 3.1 runs on a MacBook
Air M5. In 12 UI pairs on the same candidate, renderer processes scored
0.84% lower than threads. Across four startup pairs, processes added a
median 8.5 ms to first-frame time and 20.17 MiB to combined RSS with a
single local tab. [Measurement and conditions](docs/benchmarks/speedometer-2026-12-11-v0.2.67.md#integrated-candidate)

IndexedDB opens stores on demand and sends changed store data between
renderer and browser, with revision checks for concurrent writers. The
disk format stays RHIDB v1 and snapshots are replaced atomically.

Android's startup crash notice expires after 24 hours. Older reports
remain available in `about:crashes`.

## 0.2.66

Android scrolling reuses previously painted pixels, including on pages with
fixed and sticky content. Touches scroll the container under the finger and
preserve scroll locks. When Android discards a tab under memory pressure,
RabbitHole restores its saved scroll position as it reloads. Turning the
screen off keeps the active tab. The mobile tab list can close all other tabs.

Android now plays audio through AAudio. Videos in iframes use their own
compositing layers, and Android can enter video fullscreen and return to the
previous orientation. Buffered media responses deliver available chunks in
the same event-loop turn. The about:media page shows the audio backend,
decoder activity and video layer counters.

Ad and tracker blocking defaults to off. It can be enabled in
about:settings. An explicit setting saved in an existing profile is
preserved. Touch scrolling can find containers across shadow roots and
assigned slots. Android screen orientation and paint diagnostics use the
shared thread-local key pool.

Known limitations include long YouTube videos cutting out when YouTube
requires player attestation, some Shorts staying on the current video after
a swipe, slow rendering and occasional blank areas on Reddit feeds, and the
appearance of the pseudo-elements of checkboxes and radio inputs with
`appearance: none`.

Inserting a document stylesheet can limit restyling to elements that could
match the new selectors. On a 12,022-node synthetic feed in three paired
runs on the Dell WSL2 host,
inserting a sheet with no matches went from 129.6 to 11.7 ms. Editing an
existing sheet took 129.2 and 130.8 ms. [Measurement and conditions](docs/benchmarks/document-sheet-insertion-2026-12-11.md)

A three-pair Galaxy S8 test of a local feed measured faster slow scrolling
and more incomplete frames during fast forward scrolling.
[Android feed measurement](docs/benchmarks/android-feed-2026-12-11-v0.2.66.md)

Speedometer 3.1 on a MacBook Air M5 on 11 December measured candidate
`4e9a3f86` against `b926a44f` at a median pair ratio of 0.9940
(20 pairs, range 0.9883–1.0023). [Measurement and conditions](docs/benchmarks/speedometer-2026-12-11-v0.2.66.md)

The full macOS WPT testharness run on 11 December covered 38,242 pages per
revision. Candidate `4e9a3f86` passed 2,049,900 of 2,167,720 counted cases
and `b926a44f` passed 2,049,859 of 2,167,726. [WPT run and fullscreen follow-up](docs/benchmarks/wpt-2026-12-11-v0.2.66.md)

Directed Mac reruns found a service-worker performance-timing timeout
and an intermittent media track cloning failure. Four historical
fullscreen checks fail because the video element exposes WebKit aliases.

## 0.2.65

Version 0.2.65 adds an experimental multiprocess and sandbox mode on Linux and
macOS, off by default and enabled with `RH_MULTIPROCESS=1`. Tabs run in
renderer processes keyed by site (up to 12, `RH_RENDERER_LIMIT`); each
renderer enters an operating system sandbox (seccomp-bpf and Landlock on
Linux, Seatbelt on macOS) and reaches the network, cookies, storage, files,
video and audio only through the browser process under a strict per-site
policy. Cross-site iframes still run in their parent's renderer and get no
cookies or storage there, no CORB-like filtering is applied yet, WebRTC is
unavailable in that mode, and Windows and Android still run content in
threads. See [docs/multiprocess.md](docs/multiprocess.md).

The browser gains an EasyList-syntax ad and tracker blocker (EasyList and
EasyPrivacy bundled, a per-site switch and updatable lists), a reader view
(`about:reader`, F9) and an "Open in default browser" command. Every video is
composited as its own layer; H.264 is decoded by the system on Android and
macOS. The Android app gains a mobile layout, the system fonts, an
application icon, link forwarding, public downloads with share and open-with,
home screen shortcuts, background tab discarding and a smaller JavaScript
heap, a sliced teardown of the previous page, crash reports with the system
exit reasons, a fix for the thread-local key exhaustion that aborted some
phones, and touch scrolling that passes from iframes to the page. WebGL 1
exposes `WEBGL_draw_buffers`. The boolean media features `(hover)`,
`(any-hover)`, `(pointer)` and `(any-pointer)` now match their values, and
only image inputs map their `width` and `height` attributes.

Known regressions: `MediaSource.isTypeSupported` reports VP8, VP9 and AV1 as
unsupported where H.264 decodes natively (now including macOS), which fails
WebM-based media-source tests; and `getComputedStyle` of the `::before` of an
`appearance: none` checkbox or radio no longer matches its child box. On a
4 GB phone with more than a hundred tabs, a heavy page can stay blank for
minutes while the app is short of memory.

Speedometer 3.1 on a MacBook Air M5 on 10 December measured the candidate
`29313cfb` against 0.2.64 at a median pair ratio of 1.0282 (20 of 20 pairs
faster). The full WPT testharness run of both versions on the same Mac passed
2,049,734 and 2,049,740 subtests of about 2,167,000; the losses are
explained, and two of them are fixed in the release.
[Speedometer](docs/benchmarks/speedometer-2026-12-10-v0.2.65.md) · [WPT](docs/benchmarks/wpt-2026-12-10-v0.2.65.md)

## Notes current at 0.2.64

RabbitHole is young but already runs real, heavy sites: Google search,
YouTube (playback with sound and AV1/VP9 video), Wikipedia,
Reddit (infinite scroll), BBC, Hacker News, the Svelte playground (WebAssembly
bundler in a Worker) and Speedometer 3.1 end to end. Everything below is our own
code unless noted in [Dependencies](README.md#dependencies).

The JavaScript JIT is **on by default** in desktop builds with a supported
native backend. Version 0.2.56 adds the AArch64 baseline compiler, including
Apple silicon. `--jit=off` or `RABBITHOLE_JIT=off` selects the interpreter.
In a paired Speedometer 3.1 run on x86-64 on 17 November 2026, the JIT was
faster in 10 of 10 blocks, with a median of 1.020×.
[Measurement](docs/benchmarks/speedometer-2026-11-17-jit-default.md) · [JIT design](docs/jit-design.md)

The full WPT testharness run of the 0.2.64 candidate on 6 December passed
2,049,634 of 2,167,309 subtests across 38,242 pages (2,049,437 of 2,167,236
for 0.2.63 earlier the same day). It also lists the pages that lost
subtests and the network areas measured with wptserve. The 29 November
snapshot `51dc6a1c` passed 17,066 of 19,627 CSS reftests.
[WPT 0.2.64](docs/benchmarks/wpt-2026-12-06-v0.2.64.md) · [CSS reftests](docs/benchmarks/wpt-css-2026-11-29-v0.2.56.md) · [WPT 0.2.63](docs/benchmarks/wpt-2026-12-06-v0.2.63.md)

## 0.2.59

Version 0.2.59 validates and simplifies CSS math functions, adds `calc-size()`,
`calc-mix()` and inline `if()`, implements the CSS Typed OM and registered
custom properties, and computes flow-relative (logical) properties. Module
imports honour Content Security Policy nonces and referrer policies, and JSON,
CSS and text modules use their own request destinations. Canvas gains color
spaces, image shadows, text ink extents and origin-clean tracking; forms,
labels, `<track>` text tracks, `srcset` and script error reporting follow the
specification more closely. `focus()` checks only the element's own rendering,
autofocus is left to the top-level document, and removed frames count towards
the collector's memory budget.
WPT's network areas are now also measured with the checkout's own wptserve:
`referrer-policy` 8,391 / 8,815, `fetch` 6,375 / 8,595 and
`content-security-policy` 2,293 / 4,331; `css/css-values` passes 9,022 of
10,366 and CSS reftests 17,193 of 19,627. These are targeted checks, not a new
full WPT run.
[Compatibility checks](docs/benchmarks/compatibility-2026-12-02-v0.2.59.md) · [wptserve record](docs/benchmarks/wpt-wptserve-2026-12-02.md)

On 2 December, full Speedometer 3.1 on the MacBook Air M5 measured 0.2.59
against 0.2.58 at a median pair ratio of 0.9990× (5 of 10 pairs faster).
[Measurement](docs/benchmarks/speedometer-2026-12-02-v0.2.59.md)

## 0.2.58

Version 0.2.58 runs same-origin frames in one shared scripting agent, so their
windows, documents and nodes are directly accessible to each other. Custom
element reactions, Shadow DOM, editing, `Range` and selection keep their
identity across those frames and through node adoption. Lazy images in frames
that are not rendered wait until they are, and eager images finish loading
before the window's `load` event. A closed frame's JavaScript memory and
native code are released with it.
[Targeted compatibility checks](docs/benchmarks/compatibility-2026-12-01-v0.2.58.md)

On 1 December, full Speedometer 3.1 measured the 0.2.58 engine against 0.2.57
in median: 1.31% lower score on native Windows (9 of 10 pairs slower), 0.35%
and 1.26% below in two Dell WSL2 runs, and 0.88% and 1.74% below in two
MacBook Air M5 runs. [Measurements](docs/benchmarks/speedometer-2026-12-01-v0.2.58.md)

## 0.2.57

Version 0.2.57 displays images that finish loading in idle same-origin frames
and delivers their `load` and `error` events in the frame. Native text fields
and editable content share undo and redo between keyboard shortcuts and
editing commands, including focus and selection restoration. The cascade
evaluates parameterless CSS custom functions with tree-scoped names and
container conditions, including on elements styled through `::part()`.
Android arm64 builds use the baseline JavaScript JIT by default.
Repeated DOM queries reuse previously parsed selectors and match the current
document on every call.
[Targeted compatibility checks](docs/benchmarks/compatibility-2026-11-29-v0.2.57.md)

On 30 November, repeated selector queries dropped from 13.68 to 2.68 ms in a
paired Dell fixture. Full Speedometer 3.1 measured 0.99813× versus 0.2.56
and 0.99419× versus 0.2.55. The 0.2.56 difference fell within the observed
same-binary variation. [Dell measurements](docs/benchmarks/speedometer-2026-11-30-v0.2.57.md)

## 0.2.56

Version 0.2.56 adds scrolling with the arrow keys, Space, Page Up, Page Down,
Home and End. It corrects grid, flex and vertical layout, inline fixed
backgrounds during scrolling, and image rendering through `content: url()`.
Stylesheets and fonts requested during page load are available to load-time
scripts. Requests after the load event can finish in the background. It also
improves custom-element lifecycle callbacks across documents and applies
Trusted Types checks to changes in SVG script text.

The 29 November full Speedometer 3.1 run on the Dell measured `792259a7`
at 1.00180× versus the earlier 0.2.56 candidate and 0.99689× versus
published 0.2.55. The same revision with native JIT on the MacBook Air M5
measured 0.99968× versus the earlier native JIT candidate and 1.07159×
versus the published 0.2.55 interpreter. [Speedometer measurements](docs/benchmarks/speedometer-2026-11-29-v0.2.56.md)

## 0.2.55

Version 0.2.55 makes layout independent of its history: incremental results
match a full recomputation on 12 public sites while hovering and scrolling
(before, a video site and a code hosting site diverged), restyles after
`:has()` changes stay local (816 to 352 elements per pass on a video site),
scroll anchoring keeps visible content in place while content above it
loads, consent dialogs with backdrop filters no longer move while scrolling,
and the script time limit is also checked in loops of native callbacks.
The Dell integration snapshot measured 0.997× versus 0.2.54. The published
revisions measured 0.9968× in the controlled interpreter comparison on the
MacBook Air M5. [Dell record](docs/benchmarks/stability-2026-11-29-v0.2.55.md) · [Published 0.2.55 release and Mac result](https://github.com/i234dev/RabbitHoleBrowser/releases/tag/v0.2.55)

## 0.2.54

Version 0.2.54 passes 16,844 of 19,627 CSS reftests (85.8 %, from 16,578):
inline elements with opacity, inline margins, root backgrounds, outlines,
replaced elements with aspect ratios, tables, list markers, containment and
CSS parsing. Incremental restyles resolve `rem` against the root's font size
(titles on a video site no longer alternate between two sizes). Speedometer
3.1 1.009× ([record](docs/benchmarks/css-2026-11-28-v0.2.54.md)).

## 0.2.53

Version 0.2.53 extends those layers to sticky headers, to several fixed
groups with content painted between or above them, and keeps them while an
element has focus (the focus ring is a layer of its own): on a real news
site the header no longer moves at all while scrolling, where 0.2.52 still
fell back after its consent dialog. Speedometer 3.1 1.003×
([record](docs/benchmarks/page-layers-2026-11-28-v0.2.53.md)).

## 0.2.52

Version 0.2.52 keeps `position: fixed` headers and bars in place while the
interface scrolls ahead of the page's repaint: they are composited as a
separate layer (on Windows, both bars of a test page identical in 45 of 45
captures during wheel scrolling, from 2 of 45). Speedometer 3.1 1.002×
([record](docs/benchmarks/fixed-layer-2026-11-28-v0.2.52.md)).

## 0.2.51

Version 0.2.51 rejects most selectors during style recalculation with a
per-element filter of class names (about 8 % less CPU on a news front page),
skips the search for inline containing blocks when no positioned element
needs one, and composites video with fractional bounds on the content raster
grid instead of repainting the page (22 fps between 10 and 40 s of a public
video page on Windows). Speedometer 3.1 1.001×, WPT unchanged
([record](docs/benchmarks/performance-2026-11-27-v0.2.51.md)).

## 0.2.50

Version 0.2.50 presents video frames independently of the page's script
thread (a public video page on Windows went from 5–10 to 20–22 fps), plays
Opus audio in real time, and builds font glyph geometry only for glyphs that
are drawn: 190 MiB less on the video page, and a text-heavy page renders 5.9×
faster. Editing passes 98.6 % of WPT (from 96.5 %), IndexedDB, WebGL, Web
Audio and WebRTC load on first use, and mutation observers are notified in
the specified microtask order. WPT testharness: 91.7 % of 2,118,802 subtests
([record](docs/benchmarks/wpt-2026-11-27-v0.2.50.md)); Speedometer 3.1 1.009×.

## 0.2.49

Version 0.2.49 makes small DOM changes on large pages up to two orders of
magnitude cheaper: a class change on a developer reference page went from
31 ms to 0.08 ms, appending text on a repository page from 31 ms to 2.5 ms
([record](docs/benchmarks/interaction-2026-11-27-v0.2.49.md)). `:has()`,
attribute selectors, container queries and attributes without visible effect
no longer restyle or relayout the whole document. On Windows, video sites get
H.264 decoded through Media Foundation (the decoder could not be opened in
earlier versions), video conversion uses SSE2, and video frames update only
their own pixels instead of the page layout. Speedometer 3.1 is unchanged
(1.0006×); web platform results are unchanged or better.

## 0.2.48

Version 0.2.48 is **1.032× faster than 0.2.47 on Speedometer 3.1** (7 of 8
paired runs; jQuery 1.13×, React-Redux 1.12×, SVG charts 1.11×,
[record](docs/benchmarks/speedometer-2026-11-26-v0.2.48.md)). Compiled
JavaScript functions now call each other and return in native code, common
builtins such as `hasOwnProperty`, `Array.isArray` and `Math.round` are
computed inline, and the shared property cache also serves stores, missing
properties, `typeof`, for-in and object creation. The JIT may keep up to
48 MiB of code per thread (previously 16 MiB). Web platform and CSS results
are unchanged.

## 0.2.47

Version 0.2.47 is **1.162× faster than 0.2.46 on Speedometer 3.1** (8 of 8
paired runs; chart and SVG suites 1.3–1.5×,
[record](docs/benchmarks/speedometer-2026-11-25-v0.2.47.md)). Child frames,
inline SVG and canvas 2D are rasterized when the page is presented, not inside
script work, and canvas 2D records its drawing until pixels are needed. Network
work leaves the main thread: `navigator.sendBeacon` sends in the background
with its body, module graphs download in parallel, and the Cache API stores
bodies as bytes indexed by URL. Text shaping reuses faces and plans, compiled
page scripts are shared between frames, and ordered lists renumber only after
a changed item. Loading a large repository page drops from 2.3 s to 0.96 s and
a long encyclopedia article from 1.6 s to 0.99 s. Web platform and CSS results
are unchanged from 0.2.46.

## 0.2.46

Version 0.2.46 completes several areas of the web platform. WPT testharness
rises to **89.8 %** (1,578,581 / 1,757,120 subtests on 38,226 pages;
[record](docs/benchmarks/wpt-apis-2026-11-25-v0.2.46.md)): HTML DOM 99.0 %,
CSS Color 99.1 %, CSS Grid 95.7 %, WebCrypto 99.9 % and editing 96.5 %. It adds
multi-column layout (`column-count`, `column-width`, spanners, balancing and
fragmentation), baseline alignment and subgrid in grid layout, CSS Color 4/5 at
full precision (`color-mix()`, relative colors, `light-dark()`), IANA time
zones on every platform (an embedded tz database when the system has none),
post-quantum and modern WebCrypto algorithms (ML-KEM, ML-DSA, Ed448, X448,
AES-OCB, SHA-3, Argon2), the editing algorithms of the WPT reference
implementation, and fixes for CSS transitions that never started after a style
sheet change. WPT CSS reftests reach 84.5 %
([record](docs/benchmarks/wpt-css-2026-11-25-v0.2.46.md)). Speedometer 3.1 is
1.027× faster than 0.2.45 in 8 of 8 paired runs; chart drawing with canvas 2D
is 1.45× faster ([record](docs/benchmarks/speedometer-2026-11-25-v0.2.46.md)).

## 0.2.45

Version 0.2.45 opens the 0.2 series with a broad pass over the web platform
APIs, measured with WPT testharness: **87.4 %** of 1,756,838 subtests on 38,226
browser pages, against 44.0 % for 0.1.44 on the same pages
([record](docs/benchmarks/wpt-apis-2026-11-24-v0.2.45.md)). It adds rich text
editing (`execCommand`, `beforeinput` target ranges and keyboard editing in
`contenteditable`), WebCrypto with native primitives (SHA, HKDF/PBKDF2, AES-GCM,
ChaCha20-Poly1305, ECDH/ECDSA on NIST curves, X25519, Ed25519 and RSA), WebRTC
data channels over UDP with ICE, DTLS and SCTP, CSS anchor positioning with
`position-try` fallbacks, motion paths, wide-gamut computed colors, popovers,
declarative shadow DOM options, Blob/File/FormData/XMLHttpRequest conformance,
structured cloning across frames and workers, and restricted network ports.
WPT CSS reftests rise to 83.7 % with no test lost
([record](docs/benchmarks/wpt-css-2026-11-23-v0.2.45.md)). Speedometer 3.1 is
about 0.7 % slower than 0.1.44 in 22 paired runs; no single cause was found
([record](docs/benchmarks/speedometer-2026-11-23-v0.2.45.md)). The cryptography
and WebRTC dependencies add about 7 MB to the executable (Linux 37.1 → 44.6 MB,
Windows 37.4 → 43.8 MB). From this version the
last version number counts deliveries without resetting (0.1.44 → 0.2.45).

## 0.1.44

Version 0.1.44 fixes app startup on popular sites: built-in Web APIs
(`MessageChannel`, `requestIdleCallback`, `scheduler.postTask`, observers) keep the
engine's own timers when pages replace `setTimeout`; stylesheet `<link>` load
events fire after a script forces layout; frames inside shadow trees keep their
document; `:scope` matches the element a DOM query runs on; parser-inserted
external scripts fire `load`/`error`. Speedometer 3.1 is about 0.7 % slower than
0.1.43 ([record](docs/benchmarks/speedometer-2026-11-21-v0.1.44.md)).

## 0.1.43

Version 0.1.43 keeps single-page apps in their document: `location.href`,
`assign`, `replace`, `location =`, script link clicks and `window.open(…, '_self')`
that change only the fragment no longer reload the page (webmail reloaded after
opening each message), `pushState`/`replaceState` update the address bar and
back/forward history, and back/forward between entries of one document fire
`popstate`/`hashchange` instead of reloading. Content decoding accepts every
`Content-Encoding` line and the lenient brotli/gzip/zstd cases browsers accept;
undecodable video-only files fall back to the next `<source>`; built-in Web API
functions print as native code; `atob` follows the forgiving-base64 rules; module
import maps are parsed once ([measurement](docs/benchmarks/wpt-css-2026-11-21-v0.1.43.md),
[Speedometer](docs/benchmarks/speedometer-2026-11-21-v0.1.43.md)).

## 0.1.42

Version 0.1.42 fixes problems found on popular websites: `parentElement` no
longer returns a shadow root, `iframe.sandbox` and `link.sizes` are token lists,
`navigator` members live on `Navigator.prototype`, network-information and
media-device objects are event targets, CSS `env()` and
`getComputedStyle().getPropertyValue('--x')` work, anchor URL parts can be
set, `background-clip: text` applies to inline elements, a no-cors fetch drops
unsafe headers instead of failing, and `WEBGL_debug_renderer_info` exists.
The baseline JIT handles more property caches natively; Speedometer 3.1 is
1.033× faster than 0.1.41 ([record](docs/benchmarks/speedometer-2026-11-21-v0.1.42.md)).

## 0.1.41

Version 0.1.41 is 1.069× faster than 0.1.40 on Speedometer 3.1 (8 of 8 paired
runs, every suite faster; NewsSite 1.16–1.23×, [record](docs/benchmarks/speedometer-2026-11-21-v0.1.41.md)):
function `prototype` objects are created on first use, call scopes take one
allocation, and frames copy precompiled built-in scripts instead of compiling
them again. Glyph outlines are fitted to the pixel grid vertically, as FreeType
light hinting does (WPT CSS 83.5 %, [measurement](docs/benchmarks/wpt-css-2026-11-21-v0.1.41.md)).

## 0.1.40

Version 0.1.40 is 1.119× faster than 0.1.39 on Speedometer 3.1 (8 of 8
paired runs, every suite faster; [record](docs/benchmarks/speedometer-2026-11-21-v0.1.40.md)):
the JavaScript allocator and collector are cheaper (collector time over three
iterations 5.2 s → 1.8 s), custom-property maps are layered instead of copied,
and `querySelector` uses attribute and class indexes; pages with many DOM
nodes load up to 1.4–1.5× faster. `line-height: normal` follows the first
available font's metrics, with `ascent-override`, `descent-override` and
`line-gap-override` (WPT CSS 83.0 %, [measurement](docs/benchmarks/wpt-css-2026-11-21-v0.1.40.md)).

## 0.1.39

Version 0.1.39 fixes web compatibility: `DOMTokenList` (`classList`) answers
indexed reads (`classList[0]`), which webmail with inbox category tabs needs
to start; web fonts register every `unicode-range` subset of a face and
variable fonts are drawn at their declared weights; consecutive floats add
up in max-content widths; service workers and pages exchange messages
(`postMessage`, `clients.matchAll`, `MessageChannel`). Speedometer 3.1 is
unchanged against 0.1.38 ([record](docs/benchmarks/speedometer-2026-11-20-v0.1.39.md)).

## 0.1.38

Version 0.1.38 is 1.133× faster than 0.1.37 on Speedometer 3.1 (8 of 8 paired
runs; NewsSite 1.8–1.9×, TodoMVC ES6 Complex-DOM 1.48×,
[record](docs/benchmarks/speedometer-2026-11-20-v0.1.38.md)). Text selection is
real: mouse drag, double and triple click, Shift+click, Ctrl+A/Ctrl+C, the
Selection API, `::selection` and the CSS Custom Highlight API (WPT `/selection/`
98.3 % of subtests). SVG filter primitives work through `filter: url()`
(filter-effects 75.9 %). WPT CSS reftests: 82.7 % (16,228 / 19,627,
[measurement](docs/benchmarks/wpt-css-2026-11-20-v0.1.38.md)).

## 0.1.37

Version 0.1.37 raises the WPT CSS reftests to 82.1 % (16,122 / 19,627,
[measurement](docs/benchmarks/wpt-css-2026-11-19-v0.1.37.md)):
- vertical writing modes (writing-modes 45 % → 79.5 %);
- 3D transforms with `perspective`, `preserve-3d`, `backface-visibility` and
  the individual `translate`/`rotate`/`scale` properties (transforms 47 % → 92.6 %);
- container queries and container units, wide-gamut colour interpolation,
  `revert-layer`, typed `attr()`, CSS math functions, `:dir()`/`:lang()`.

Cookies follow RFC 6265bis more closely: quoted values are kept, SameSite is
persisted, windows merge rather than overwrite the cookie file, and documents
honour their referrer policy (single sign-on flows). Speedometer 3.1 is
unchanged against 0.1.36 (0.9993×, [record](docs/benchmarks/speedometer-2026-11-20-v0.1.37.md)).

## 0.1.36

Version 0.1.36 raises the WPT CSS reftests to 76.4 % (14,996 / 19,627,
[measurement](docs/benchmarks/wpt-css-2026-11-19-v0.1.36.md); from this run on,
a reftest with several match references passes when any of them matches, as
WPT specifies):
- UAX #14 line breaking, justification, hyphenation and skip-ink
  underlines (css-text 76.2 %);
- `::first-letter`, floats, tables and sticky positioning (CSS2 91.0 %);
- border-image, conic and tiled gradients, gradient colour spaces, SVG images
  at their drawn size, EXIF orientation, line-clamp and OpenType font
  features (backgrounds 81.6 %, images 86.1 %).

An iframe whose document changes only its URL fragment is no longer reloaded,
and images served from the cache fire `load`. Speedometer 3.1 is 1.0095×
faster than 0.1.35, in 8 of 8 paired runs
([record](docs/benchmarks/speedometer-2026-11-19-v0.1.36.md)).

## 0.1.35

Version 0.1.35 raises the WPT CSS reftests from 63.2 % to 67.9 % (13,328 /
19,627, [measurement](docs/benchmarks/wpt-css-2026-11-19.md)):
- `clip-path` basic shapes, SVG `url()` clip paths, `border-shape` and `corner-shape`
  (css-masking 25.0 % → 67.7 %);
- grid track sizing, alignment and subgrid fixes (grid 58.7 % → 76.9 %);
- flexbox and intrinsic sizing (flexbox 69.3 % → 84.3 %, sizing 50.7 % → 69.2 %);
- `font-stretch` matching.

CSS animations present at load now run, and the Web Animations API is
implemented (`element.animate()`, `getAnimations()`, `CSSAnimation`/`CSSTransition`
objects; WPT web-animations subtests 31.5 % → 49.1 %, partial measurement in the
same record). DOM fixes make the Cloudflare dashboard's sign-in render. Speedometer
3.1 is 1.016× faster than 0.1.34 in paired runs, but the NewsSite tests are 2 to
2.5 % slower ([record](docs/benchmarks/speedometer-2026-11-19-v0.1.35.md)).

## 0.1.34

Version 0.1.34 completes JavaScript up to ES2025: test262 passes 99.93 % of the
executed files outside Intl and 99.90 % overall (ECMA-402 98.6 %), `SharedArrayBuffer` memory is
shared between threads with real `Atomics`, module cycles with top-level `await`
follow the specification, and Intl gains `DurationFormat` and specification-level
`NumberFormat`, `PluralRules`, `DateTimeFormat`, `Locale`, `ListFormat`,
`RelativeTimeFormat`, `DisplayNames`, `Segmenter` and `Collator` ([measurement](docs/benchmarks/test262-2026-11-18-v0.1.34.md)).
Speedometer 3.1 and page loads are unchanged by these changes (paired runs:
1.002× and 1.001×).

## 0.1.33

Version 0.1.33 reuses an element's custom property map when neither its parent's
map nor its own declarations changed: pages with many custom properties load up
to 1.34× faster, other pages and Speedometer 3.1 are unchanged
([measurement](docs/benchmarks/page-load-2026-11-18-vars-reuse.md)).

## 0.1.32

Version 0.1.32 loads pages with large design-system stylesheets faster (18 %
over the benchmark pages) by sharing inherited CSS custom properties; Speedometer
3.1 is 0.8 % slower ([measurement](docs/benchmarks/page-load-2026-11-18-css-vars.md)).

## 0.1.31

Version 0.1.31 loads pages about 35 % faster: bundled fonts are parsed on
first use instead of at start-up, and font fallback checks a candidate's
character map before loading it ([measurement](docs/benchmarks/page-load-2026-11-18-fonts.md)).

## 0.1.23–0.1.30

Versions 0.1.23–0.1.30 made Speedometer 3.1 much faster, each step measured
on the complete suite with paired, rotated runs of identically built binaries
(the records give every pair, the per-suite results and the conditions):

| Version | Change | Speedometer 3.1 (median paired ratio) |
|---|---|---:|
| 0.1.30 | Frames repainted by damage instead of whole ([record](docs/benchmarks/speedometer-2026-11-18-frame-damage.md)) | 1.023× |
| 0.1.28 | Blurred box shadows cached instead of recomputed on every repaint ([record](docs/benchmarks/speedometer-2026-11-18-shadow-cache.md)) | 1.218× (TodoMVC 1.08–1.86×) |
| 0.1.27 | Frames and canvases at their own size copied directly when composited ([record](docs/benchmarks/speedometer-2026-11-18-image-copy.md)) | 1.020× |
| 0.1.26 | Layout fingerprints memoized per box ([record](docs/benchmarks/speedometer-2026-11-18-fingerprint-memo.md)) | 1.028× |
| 0.1.25 | Fast hashing of layout fingerprints ([record](docs/benchmarks/speedometer-2026-11-18-fingerprint-hash.md)) | 1.039× |
| 0.1.24 | Measured grid items reuse their published layout ([record](docs/benchmarks/speedometer-2026-11-18-grid-measure-cache.md)) | 1.068× |
| 0.1.23 | Flex items measured and stretched served by the layout cache ([record](docs/benchmarks/speedometer-2026-11-18-layout-cache.md)) | 1.056× (NewsSite 1.7×) |

## 0.1.22

Version 0.1.22 lowers the agent interface's token cost found by the
RH-AGENT-002 battery: `find` shows the card or table row around a short match
and its link, `snapshot` cuts page chrome before main-content lists, prints a
repeated URL once and table rows as single lines, and expand refs return only
the omitted items. Tool definitions and instructions are 11 % shorter.
Scripted scrolling (`scrollTo`, `scrollBy`, `scrollTop`) now fires `scroll`
events, so pages that load more content on scroll work when scrolled by script.

## 0.1.20

Version 0.1.20 adds mouse interaction with the page scrollbar and **Copy all**
in DevTools Elements, exporting the current main document as HTML. It also
preserves incremental paint damage when iframe images change at the same size,
queues script-requested scroll events to avoid recursive dispatch, and stops
resource `load` events at Document so they cannot multiply Window load callbacks.
Open desktop reports include a blank view after Gmail sign-in and GitHub pages
becoming unresponsive; these flows still need verification.

## 0.1.19

Version 0.1.19 fixes React-compatible assignments to replaceable Window
attributes, keeps fragment navigation within the same document in the MCP,
and adds real double-click interaction with `click double=true`. Hidden-control
errors also suggest hovering the container. The ten-step TodoMVC flow was
verified directly through MCP, including editing and persistence after reload;
this is a functional check, not a new model benchmark.

## 0.1.18

Version 0.1.18 included named Grid line placement, used Grid track values in
CSSOM, and bounded legacy frameset geometry. Directed visual checks passed
33/33 on that tested CSS revision; this is not a new full WPT coverage result.

## Conformance and benchmarks table at 0.2.64

The complete table from the 0.2.64 README. The README now shows a shorter
selection; the figures and their conditions are unchanged.

| Suite | Result | Notes |
|---|---|---|
| **test262** (ECMAScript) | **99.99 %** (46,060 / 46,064 run) | 2026-11-30, 0.2.57 candidate `5ab2d9b4`, corpus `2e58f87`, profile ci, 8 workers, interpreter and forced JIT. The 1,200 eligible Intl cases passed. [Measurement](docs/benchmarks/compatibility-2026-11-29-v0.2.57.md#integrated-conformance-on-30-november) |
| **WPT testharness** (web APIs) | **94.6 %** (2,049,634 / 2,167,309 subtests, 38,242 pages) | Full run on 2026-12-06, 0.2.64 candidate `16687e91`, WPT `831baf28`, profile ci, native browser manifest excluding wptserve variants; pages that lost subtests since 0.2.63 are listed. [Measurement](docs/benchmarks/wpt-2026-12-06-v0.2.64.md) |
| **WPT CSS reftests** (pixel comparison) | **87.0 %** (17,066 / 19,627) | 2026-11-30, 0.2.57 candidate `5ab2d9b4`, WPT `831baf28`, 8 workers with automatic mouse actions. [Measurement](docs/benchmarks/compatibility-2026-11-29-v0.2.57.md#integrated-conformance-on-30-november) |
| **WebAssembly spec testsuite** | **100 %** (66,757 / 66,757) | 2026-11-30, 0.2.57 candidate `5ab2d9b4`, corpus `92a3d806`, profile ci, `spec_full`. [Measurement](docs/benchmarks/compatibility-2026-11-29-v0.2.57.md#integrated-conformance-on-30-november) |
| html5lib tree construction | 1,945 / 1,945 | 2026-11-30, 0.2.57 candidate `5ab2d9b4`, WPT `831baf28`, 1,939 parser cases and 6 with script execution. [Measurement](docs/benchmarks/compatibility-2026-11-29-v0.2.57.md#integrated-conformance-on-30-november) |
| WHATWG URL tests | 899 / 899 (+ 278 / 278 setters) | 2026-11-29, 0.2.56 candidate `51dc6a1c`, WPT `831baf28`, profile ci. [Measurement](docs/benchmarks/conformance-2026-11-29-v0.2.56.md) |
| Acid2 | **0 pixels** different from the reference | 2026-11-29, 0.2.56 candidate `51dc6a1c`, committed fixtures, both JIT modes, profile ci. [Measurement](docs/benchmarks/conformance-2026-11-29-v0.2.56.md) |
| Acid3 | 100 / 100 | 2026-11-29, 0.2.56 candidate `51dc6a1c`, WPT `831baf28`, numbered testharness cases. [Measurement](docs/benchmarks/conformance-2026-11-29-v0.2.56.md) |
| Framework suite (React 18/19, Vue 3, Svelte 5, Lit 3, Preact, Solid, Alpine, htmx, jQuery) | 66 / 66 in both modes | functional DOM/input checks on 2026-11-14 (Europe/Madrid), v0.1.11 source `b88c8ff`, WSL2/Linux x86-64; JIT off/on with threshold 0 and incremental-GC stress, profile ci; [measurement](docs/benchmarks/frameworks-2026-11-14-v0.1.11.json), not a timing benchmark |
| Speedometer 3.1 on the Dell | **0.99650×** and **0.98738×** vs 0.2.57 (3 and 0 of 8 rounds) | 2026-12-01, engine `e3eb5a79`, corpus `1386415be8fe`, 20 workloads × 3 iterations, aligned headless release, native JIT and i7-12700H/WSL2 x86-64/CPU 8; native Windows MSVC: 1.31% lower median score. [Measurement](docs/benchmarks/speedometer-2026-12-01-v0.2.58.md) |
| JavaScript microbenchmarks | 27 cases, 432 observations | 2026-11-15, same v0.1.18 source and release/CPU conditions; individual medians/ranges, no aggregate speedup. `array_map` is **0.990×**. [All cases](docs/benchmarks/performance-2026-11-15-v0.1.18.md#individual-javascript-microbenchmarks) |
| Directed CSS pixel controls | 33 / 33 | 2026-11-15, bootstrap source `37cb93d`, profile ci; CSS code identical to final 0.1.18. 31 WPT cases and 2 local controls; no fresh global CSS/WPT percentage. [Scope](docs/benchmarks/performance-2026-11-15-v0.1.18.md#directed-css-controls) |

The built-in start page shows the complete compiled version and the latest
dated results from the committed records. Baseline-derived counts refresh at
build time; performance results retain their measurement context.
See [measurement sources and updates](tools/metrics/README.md).

[MCP benchmark: RabbitHole vs Chrome + Playwright](docs/benchmarks/mcp-2026-11-15-v0.1.15.md)
reports agent-task results supplied by the project owner for v0.1.15 on
15 November 2026, with three runs per task and browser.
