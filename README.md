# RabbitHole Browser

[![CI](https://github.com/i234dev/RabbitHoleBrowser/actions/workflows/ci.yml/badge.svg)](https://github.com/i234dev/RabbitHoleBrowser/actions/workflows/ci.yml)
[![License: Apache 2.0](https://img.shields.io/badge/license-Apache%202.0-blue.svg)](LICENSE)

**A web browser written from scratch in Rust.** Its own HTML, CSS, layout,
JavaScript and WebAssembly engines and its own software rasterizer. No
Chromium, WebKit, Gecko or system webview. It runs as a desktop browser on
Linux, macOS and Windows, as a command line tool, as an MCP server for LLM
agents, and as an Android app.

[Download the latest release for Windows, Linux, Apple silicon or Android arm64](https://github.com/i234dev/RabbitHoleBrowser/releases/latest).

![RabbitHole 0.2.68 rendering its about:home page](docs/about-home.png)

![Wikipedia's Web browser article rendered by RabbitHole](docs/wikipedia.png)

_Both images were produced by RabbitHole's renderer: every pixel comes from its own rasterizer._
[Home page capture](docs/about-home.capture.json) · [Wikipedia article](https://en.wikipedia.org/wiki/Web_browser) · [Wikipedia capture](docs/wikipedia.capture.json)

> **Security notice.** RabbitHole is experimental. Avoid banking, email,
> password managers and other sensitive accounts. The desktop GUI uses
> sandboxed renderer processes by default on Linux, macOS and Windows x64
> MSVC. Other Windows targets, Android and launches with `RH_MULTIPROCESS=0`
> run tabs on threads in the browser process. The CLI and MCP interfaces
> have different trust boundaries.
>
> The desktop browser assigns sites to processes before navigation and
> isolates supported cross-site frames. Pages of the same site can share a
> process. Opaque response blocking still has compatibility limits. See the
> [process model](docs/multiprocess.md#process-model) and
> [how to report security issues privately](SECURITY.md).

## Why this exists

It is a moonshot, and I know it. Writing a browser engine from scratch, without Chromium,
WebKit, Gecko or a system webview, is close to impossible. Servo and Ladybird
have had teams of engineers working for years and are still not finished. This
project is very unlikely to ever reach that level, and it is not trying to
compete with them.

The experiment is how far one person directing AI coding agents can get when
every change is held to rigorous, external measurement: WPT, test262, the
WebAssembly spec suite, Speedometer 3.1, a fixed list of real sites, and two
real Android phones.

What it is not: a replacement for Chrome, Firefox or Safari; safe for
sensitive browsing; a product with support guarantees.

AI agents write most of the code. I choose the priorities, review the work and
decide what ships. A change is accepted only after the conformance suites show
no regressions against the previous baseline, and performance-sensitive changes
need a paired Speedometer A/B run with no loss beyond 1 %. Results are recorded
in dated files under [docs/benchmarks](docs/benchmarks) with the corpus
revision, the machine and the conditions.

Some of it is subjective. The experience of using a browser every day is hard
to measure with test suites. So I dogfood it: I try to use RabbitHole as my
everyday browser on desktop and Android. When a page does not work, an "Open in
default browser" option sends it to the system browser and I keep going, and
the failure becomes a bug to fix.

This approach has real risks. Code can overfit to the tests, passing a WPT case
without implementing the feature in general. Code can grow that nobody fully
understands. Claims can be inflated. The mitigations are these: the suites are
large external corpora that the project does not write (WPT about 38,000 pages,
test262 about 46,000 tests); failing tests are never removed from the baseline
to improve the numbers; real sites and phones are checked by hand with
screenshots; measurements are published with their caveats, and historical ones
are labelled as such. These mitigations reduce the risk. They do not remove it.

## Architecture

```text
 network (crates/net)
        |
        v
 HTML parser + DOM  -->  CSS parse + style cascade  -->  layout (box tree)
        ^                          ^                           |
        |   read / mutate DOM,     |  restyle / relayout       v
        |   trigger restyle        |                      display list
   +----+--------------------------+----+                     |
   |  JS engine (crates/js)              |                     v
   |  Wasm engine (crates/wasm, wasm-js) |          software rasterizer (crates/gfx)
   |  web bindings (crates/script)       |                     |
   +-------------------------------------+                     v
                                          window (winit + softbuffer) / PNG / MCP response
```

A Cargo workspace; each stage is its own crate.

| Crate | Role |
|---|---|
| `crates/dom` | Arena DOM, mutation log |
| `crates/html` | HTML tokenizer and tree builder, XML parser |
| `crates/css` | CSS tokenizer, selectors, stylesheets |
| `crates/style` | UA stylesheet, cascade, computed values, restyle |
| `crates/layout` | Box tree, block/inline/flex/grid/table layout, display list |
| `crates/gfx` | Software rasterizer, fonts, image decoding, canvas 2D |
| `crates/webgl` | Experimental software WebGL |
| `crates/svg` | SVG parsing and rendering |
| `crates/net` | URL, HTTP/2 and HTTP/1.1, cache, cookies, CORS, WebSocket |
| `crates/js` | JavaScript engine: parser, interpreter, GC, builtins, JIT front-end |
| `crates/jit` | W^X executable memory and assemblers shared by the JITs |
| `crates/wasm` | WebAssembly decoder, validator, interpreter, baseline compiler |
| `crates/wasm-js` | The `WebAssembly` JavaScript API |
| `crates/script` | Web platform bindings for the JS engine |
| `crates/media` | Audio output, demuxers and decoders, media elements, MSE |
| `crates/engine` | Glue: load, style, layout, paint, scripting, frames, input |
| `crates/agent` | Agent interface: snapshots, refs, actions, read mode |
| `crates/wpt` | Web Platform Tests runner |
| `app` | The `rabbithole` binary: GUI, CLI and MCP server |
| `app-android` | Android activity and APK build |

The UI thread owns the window and browser chrome and presents frames. Each
tab runs its engine on a content thread, either in the browser or in a
renderer process. The engine rasterizes frames taller than the viewport so
scrolling can use an existing frame while page scripts run. A renderer
process failure affects the tabs it hosts. The start-up log and
`about:version` show the selected renderer mode.

## Deliberate trade-offs of this phase

- **CPU rasterization only.** It is easier to debug, deterministic, and
  pixel-exact against WPT reftests. GPU compositing (textured layers through
  OpenGL/GLES, with the software rasterizer kept for page pixels) is the next
  phase.
- **Baseline JITs only, no optimizing tier.** The JavaScript JIT targets x86-64
  and AArch64, the WebAssembly compiler x86-64. Correctness comes first; an
  optimizing tier follows the security work, because every new tier is also new
  attack surface.
- **System decoders for some video.** AV1 and VP9 are decoded in Rust; H.264
  uses the system decoder (Media Foundation on Windows, VideoToolbox on macOS,
  `AMediaCodec` on Android), so Linux has no H.264 for now. See
  [media codec support](docs/media.md).

## Status (v0.2.69)

| Phase | Scope | Status | Exit criteria |
|---|---|---|---|
| 1. Engines and web compatibility | HTML, CSS, layout, JS, Wasm, web APIs | Mostly done | Conformance suites at the levels below and the smoke-site list usable; remaining work is long-tail |
| 2. Usability | Android app and mobile UI, memory use, media, optional ad blocking | In progress | Daily browsing of the smoke sites on both test phones without crashes or memory kills |
| 3. GPU compositing | GPU composition of scroll, layers and animations | Design written, milestone 1 in progress (behind a flag, off by default) | Scrolling and transform/opacity animations composited on the GPU on desktop and Android, pixel-identical to the software path, with measured gains; software fallback always available |
| 4. Multiprocess and sandboxing | Renderer processes, site isolation, OS sandboxes | Default on Linux, macOS and Windows x64 MSVC (`RH_MULTIPROCESS=0` selects threads). Android uses threads | Site-isolated renderer processes with an OS sandbox on each desktop platform and Android |
| 5. Optimizing JIT and JIT hardening | Optimizing tier, constant blinding, W^X audit, fuzzing | Baseline hardening in progress. Optimizing tier planned | Measured Speedometer speedups over the baseline JIT, plus hardening |
| 6. Embeddable engine | Public API of the engine | Not started | A stable Rust API to embed the engine in other applications |

See [the roadmap](docs/ROADMAP.md) for each phase in detail and
[the changelog](CHANGELOG.md) for release history.

## Numbers with context

| Measure | Result | Date and revision | Corpus and conditions |
|---|---|---|---|
| test262 | 99.99 % (46,060 / 46,064 run) | 2026-11-30, 0.2.57 candidate `5ab2d9b4` | Corpus `2e58f87`, profile ci, 8 workers, interpreter and forced JIT. [Record](docs/benchmarks/compatibility-2026-11-29-v0.2.57.md#integrated-conformance-on-30-november) |
| WPT testharness | 94.6 % of subtests (2,049,634 / 2,167,309; 38,242 pages) | 2026-12-06, 0.2.64 candidate `16687e91` | WPT `831baf28`, native manifest, wptserve-only variants excluded, i7-12700H under WSL2. Our own run, not comparable to wpt.fyi. [Record](docs/benchmarks/wpt-2026-12-06-v0.2.64.md). 0.2.65 against 0.2.64 on a MacBook Air M5 (macOS, 10 December): 2,049,734 vs 2,049,740 subtests, losses explained. [Record](docs/benchmarks/wpt-2026-12-10-v0.2.65.md) |
| WPT testharness on macOS | 94.6% (2,049,900 / 2,167,720 counted cases); base 2,049,859 / 2,167,726 | 2026-12-11, `4e9a3f86` vs `b926a44f` | WPT `831baf28`, 38,242 pages per revision, MacBook Air M5, profile ci, four workers per run, 5 s timeout and 15 s for long tests. [Record](docs/benchmarks/wpt-2026-12-11-v0.2.66.md) |
| WPT testharness on macOS | 2,049,798 / 2,167,450 cases passed (94.5719%), compared with 2,049,792 / 2,167,448 (94.5717%) in 0.2.66. | 2026-12-12, `bec13e66` vs `df2518e5` | WPT `831baf28`, 38,242 pages per revision on a MacBook Air M5 with macOS 27.2.1, Cargo `ci`, four workers per revision and a 5 s base timeout. [Record](docs/benchmarks/desktop-2026-12-12-v0.2.67.md#wpt-testharness) |
| WPT CSS reftests | 87.0 % (17,066 / 19,627) | 2026-11-30, `5ab2d9b4` | WPT `831baf28`, 8 workers, automatic mouse actions. [Record](docs/benchmarks/compatibility-2026-11-29-v0.2.57.md#integrated-conformance-on-30-november) |
| WebAssembly spec testsuite | 100 % (66,757 / 66,757) | 2026-11-30, `5ab2d9b4` | Corpus `92a3d806`, spec_full. [Record](docs/benchmarks/compatibility-2026-11-29-v0.2.57.md#integrated-conformance-on-30-november) |
| WebGL Khronos conformance | `conformance` 80,708 / 80,881 subtests; `conformance2` 256,925 / 257,004; 1,696 of 1,891 pages without failures, 97 pages not finishing in 30 s | 2026-12-03, 0.2.61 `83d3dfa1` | KhronosGroup/WebGL `39443210`, deqp excluded, MacBook Air M5. Subtest counts are not conformance; Three.js compatibility is not established. [Record](docs/webgl.md#conformance-record) |
| Speedometer 3.1 | Median geometric mean 74.31 ms for the 0.2.66 candidate (`4e9a3f86`) vs 73.91 ms for 0.2.65 (`b926a44f`), median pair ratio 0.9940 (1 of 20 pairs faster) | 2026-12-11 | Corpus `1386415be8fe`, MacBook Air M5 on AC power, headless `shot`, ARM64 release, native JIT, 20 alternating pairs. [Record](docs/benchmarks/speedometer-2026-12-11-v0.2.66.md) |
| Speedometer 3.1 | Integrated candidate `785110c1` scored 0.52% lower than `b926a44f` in headless runs. Renderer processes scored 0.84% lower than threads in the same candidate UI. | 2026-12-11 | Corpus `1386415be8fe`, MacBook Air M5 on AC power, ARM64 release with native JIT, 20 engine pairs and 12 UI pairs. [Record](docs/benchmarks/speedometer-2026-12-11-v0.2.67.md#integrated-candidate) |
| Speedometer 3.1, desktop UI | The score was 0.32% lower than in 0.2.66 (median paired ratio 0.99675). All 20 pairs were within 4%. | 2026-12-12, `bec13e66` vs `df2518e5` | Corpus `1386415be8fe`, MacBook Air M5 on AC power with macOS 27.2.1, ARM64 release with JIT, 1280 × 900, 20 alternating pairs of three iterations. The base used threads and the candidate used a renderer process. [Record](docs/benchmarks/desktop-2026-12-12-v0.2.67.md#speedometer-31) |
| Speedometer 3.1, Windows UI | Protected processes scored 1.29% lower than threads in the same binary and 0.56% lower than 0.2.67, by median paired score change. | 2026-12-13, earlier candidate `4b9b453b` | Corpus `1386415be8fe`, Windows 11 x64 MSVC on AC, release with JIT, 1280 × 900, 20 alternating blocks of three runs with three iterations each. [Record](docs/benchmarks/windows-2026-12-13.md) |
| Acid2 and Acid3 | Acid2: 0 pixels different from the reference; Acid3: 100 / 100 | 2026-11-29, 0.2.56 candidate `51dc6a1c` | Both JIT modes. [Record](docs/benchmarks/conformance-2026-11-29-v0.2.56.md) |
| html5lib tree construction; WHATWG URL | 1,945 / 1,945; 899 / 899 (+ 278 / 278 setters) | 2026-11-30, `5ab2d9b4`; 2026-11-29, `51dc6a1c` | WPT `831baf28`, profile ci. [html5lib](docs/benchmarks/compatibility-2026-11-29-v0.2.57.md#integrated-conformance-on-30-november) · [URL](docs/benchmarks/conformance-2026-11-29-v0.2.56.md) |

Two historical Linux x86-64 comparisons switched the JIT on and off in
the same binary within each series. The median paired ratio was
[1.020× on 17 November 2026](docs/benchmarks/speedometer-2026-11-17-jit-default.md)
(10 blocks, `17d662a6`) and
[1.013× on 18 November 2026](docs/benchmarks/speedometer-2026-11-18-v0.1.28.md)
(8 blocks, `fb184d88`). Both used headless release builds on WSL2, pinned
to CPU 0 of an Intel Core i7-12700H, with normal GC, the default JIT
threshold and all 20 Speedometer 3.1 suites (`1386415be8fe`, three
iterations per run, alternating order).

The complete earlier table and historical figures are in
[CHANGELOG.md](CHANGELOG.md); measurement sources are described in
[tools/metrics/README.md](tools/metrics/README.md). The built-in `about:home`
page shows the compiled version and the latest dated results from the
committed records.

## Known limitations

- In desktop process mode, cross-site frames use temporary storage scoped
  to the top document and embedded site. Embedded sign-in can fail. The browser may
  reject a navigation or leave a frame blank when it reaches the process,
  nesting or surface limits. See [process limits](docs/multiprocess.md#process-model).
- In desktop process mode, opening a single local file grants access to
  that file alone. To include sibling scripts, images or styles, open a dedicated
  folder containing only the intended files and follow the page link from
  its listing. Links and special files can be refused.
- WebGL1 and WebGL2 are experimental software implementations: no
  multisampling (`antialias` is always false), no compressed textures, no
  WebGPU, and Three.js compatibility is not established. See
  [docs/webgl.md](docs/webgl.md).
- Linux has no H.264 decoder. On Windows the sandbox can prevent the system
  H.264 decoder from loading. In that case the standard build can play
  VP9 or AV1 alternatives when provided. The [software AVC experiment](docs/media.md#windows-avc-experiment)
  is excluded from distribution builds. HE-AAC plays as its AAC-LC core (no SBR/PS).
- Memory use on heavy pages is high; reducing it is part of the current phase,
  especially on Android. On a 4 GB phone with more than a hundred tabs, a
  heavy page can stay blank for minutes while the app is short of memory.
- On Android, a swipe can leave YouTube Shorts on the same video. Long
  YouTube videos can stop when the player requires attestation. Some Reddit
  feeds scroll slowly or show blank areas.
- One service-worker performance-timing test times out in the 0.2.66
  candidate, and a media track loading test can fail intermittently.
  [WPT record](docs/benchmarks/wpt-2026-12-11-v0.2.66.md)
- Complex sign-in flows (for example Google Account) have layout and
  interaction gaps.
- WebRTC supports data channels only. Sandboxed renderers cannot use those
  channels because the browser does not broker UDP. Camera, microphone and
  media tracks remain unsupported.
- Service Workers are partial: in-memory, top-level GET navigation and fetch
  only. See [docs/service-workers.md](docs/service-workers.md).
- No Temporal API; Intl is partial.

## Building

Requires a recent stable Rust toolchain.

```sh
cargo build --release
./target/release/rabbithole
```

On Linux the GUI needs an X11 or Wayland session; the headless commands and
the MCP server do not need a display. Machines without a system C toolchain can
use Zig as the linker: see `scripts/dev-env.sh`. Application icons are
generated with `python3 scripts/make-icons.py`.

**Windows x64.** Use the MSVC Rust target and run Cargo at the workspace
root. The build uses the Rust toolchain's LLD linker for delayed GUI imports.
Install the Visual Studio C++ toolchain, Windows SDK, CMake and NASM.
See the [Windows build and validation instructions](docs/releasing.md#ci-build-and-test-profiles).

**Android.** An arm64 APK is built with `app-android/build-apk.sh [OUTPUT.apk]`.
It needs the `aarch64-linux-android` Rust target, NDK r27 or newer, Android
build-tools, `android.jar` and a JDK; the header of that script lists the
variables.

## Usage

```sh
rabbithole https://example.com                                   # desktop browser
rabbithole screenshot https://example.com -o example.png         # headless PNG
rabbithole text https://example.com                              # readable text
claude mcp add rabbithole -- /path/to/rabbithole mcp             # MCP server
```

The MCP server gives agents a semantic snapshot of the page with element refs,
actions on those refs and a read mode; see [docs/AI_INTERFACE.md](docs/AI_INTERFACE.md).
Keyboard shortcuts, all CLI commands and the MCP tool list are in
[docs/usage.md](docs/usage.md). The full feature list is in
[docs/features.md](docs/features.md).

## Dependencies

External crates cover platform plumbing, TLS, codecs, font shaping and
outlines, cryptography and the WebRTC transport, not browser engine
functionality. The main ones are `winit` and `softbuffer` (window and pixels),
`rustls`/`ring` and AWS-LC (TLS and cryptography), `rustybuzz` and `fontdue`
(shaping and outlines), `rav1d`, `rusty_vp9`, `symphonia`, `opus` and the
`image` family (media and images), `str0m` (ICE, DTLS, SRTP) and `sctp-proto`
(data channels, vendored in `vendor/sctp-proto` with a small patch).

Third-party code is limited to libraries; no code from other browser engines is
used. The one ported algorithm is the HTML editing reference implementation
from web-platform-tests (BSD-3-Clause) in
`crates/script/src/js/editing_spec.js`. An embedded IANA tz database (public
domain) backs time zones. See [third-party notices](THIRD_PARTY_NOTICES).

## Roadmap, contributing and licence

The plan is in [docs/ROADMAP.md](docs/ROADMAP.md) and the history in
[CHANGELOG.md](CHANGELOG.md).

Issues and bug reports are the most useful contribution, especially with a URL
and a screenshot. Pull requests are welcome, but the project is directed by one
person, so please open an issue first for anything large.

RabbitHole is licensed under the [Apache License, Version 2.0](LICENSE).
See [NOTICE](NOTICE) for project attribution and
[third-party notices](THIRD_PARTY_NOTICES) for bundled components. The
bundled DejaVu fonts have their [own license](assets/fonts/LICENSE-DejaVu.txt).
