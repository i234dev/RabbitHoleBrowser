<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/RabbitHole-lockup-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/brand/RabbitHole-lockup-light.svg">
    <img alt="RabbitHole" src="assets/brand/RabbitHole-lockup-light.svg" width="360">
  </picture>
</p>

# RabbitHole Browser

[![CI](https://github.com/i234dev/RabbitHoleBrowser/actions/workflows/ci.yml/badge.svg)](https://github.com/i234dev/RabbitHoleBrowser/actions/workflows/ci.yml)
[![License: Apache 2.0](https://img.shields.io/badge/license-Apache%202.0-blue.svg)](LICENSE)

**A web browser written from scratch in Rust.** Its own HTML, CSS, layout,
JavaScript and WebAssembly engines and its own software rasterizer. No
Chromium, WebKit, Gecko or system webview. It runs as a desktop browser on
Linux, macOS and Windows, as a command line tool, as an MCP server for LLM
agents, and as an Android app.

[Download the latest release](https://github.com/i234dev/RabbitHoleBrowser/releases/latest): a Windows x64 zip, a Linux x64 tar.gz, a macOS arm64 (Apple silicon) tar.gz and an Android arm64 APK. The Windows build needs Windows 10 version 1607 or later (x64). It is tested on Windows 11.

[See how it renders compared with Chrome](#rendering-compared-with-chrome).

![RabbitHole 0.2.88 rendering its about:home page](docs/about-home.png)

![Wikipedia's Web browser article rendered by RabbitHole](docs/wikipedia.png)

<img alt="RabbitHole 0.2.88 on Android, about:home" src="docs/about-home-android.png" width="270">

_These images were produced by RabbitHole's renderer: every pixel comes from its own rasterizer. The desktop captures are headless `screenshot` output on macOS (Apple silicon); the Android one is a screenshot of the app on a Samsung Galaxy A50 (4 GB)._
[Home page capture](docs/about-home.capture.json) · [Wikipedia article](https://en.wikipedia.org/wiki/Web_browser) · [Wikipedia capture](docs/wikipedia.capture.json)

> **Security notice.** RabbitHole is experimental. Avoid banking, email,
> password managers and other sensitive accounts. The desktop GUI uses
> sandboxed renderer processes by default on Linux, macOS and Windows x64
> MSVC. The regular Android build in this tree uses
> [isolated services](docs/android-frames.md) by default for tabs and
> cross-site HTTP(S) frames. Turning off
> [Site isolation](docs/android-frames.md#site-isolation-setting) in the app's
> Settings runs Android web content in the browser process. Other Windows
> targets and desktop launches with `RH_MULTIPROCESS=0` run tabs on threads
> in the browser process. The CLI and MCP interfaces have different trust
> boundaries.
>
> The browser assigns sites to processes before navigation and isolates
> supported cross-site frames. Pages of the same site can share a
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
| `crates/wptserve` | Loopback Web Platform Tests server used by the test runners |
| `app` | The `rabbithole` binary: GUI, CLI and MCP server |
| `app-android` | Android activity and APK build |

The UI thread owns the window and browser chrome and presents frames. Each
tab runs its engine on a content thread, either in the browser or in a
renderer process. The engine rasterizes frames taller than the viewport so
scrolling can use an existing frame while page scripts run. A renderer
process failure affects the tabs it hosts. The start-up log and
`about:version` show the selected renderer mode.

## Deliberate trade-offs of this phase

- **CPU rasterization.** The CPU paints the page tiles. Android uses the GPU
  by default to compose those tiles, layers and animations. Desktop GPU
  compositing is opt-in.
- **Baseline JITs only, no optimizing tier.** The JavaScript JIT targets x86-64
  and AArch64, the WebAssembly compiler x86-64. Correctness comes first; an
  optimizing tier follows the security work, because every new tier is also new
  attack surface.
- **System decoders for some video.** AV1 and VP9 are decoded in Rust; H.264
  uses the system decoder (Media Foundation on Windows, VideoToolbox on macOS,
  `AMediaCodec` on Android, where the browser process decodes for isolated
  pages), so Linux has no H.264 for now. See
  [media codec support](docs/media.md).

## Status (v0.2.88)

This release shows adverts and other frames from other sites that stayed blank or
were cut at the right, and draws clouds of 3D points. Agents that use the MCP
server can be offered only the tools you choose. Speedometer 3.1 against 0.2.87
is 0.9 % slower on macOS, 1.2 % slower on Linux and 0.5 % slower on Windows. See the
[release notes](CHANGELOG.md#0288) for the full list and known limits.

| Phase | Scope | Status | Exit criteria |
|---|---|---|---|
| 1. Engines and web compatibility | HTML, CSS, layout, JS, Wasm, web APIs | Mostly done | Conformance suites at the levels below and the smoke-site list usable; remaining work is long-tail |
| 2. Usability | Android app and mobile UI, memory use, media, optional ad blocking | In progress | Daily browsing of the smoke sites on both test phones without crashes or memory kills |
| 3. GPU compositing | GPU composition of scroll, layers and animations | Milestone 1 done: tiles painted by the CPU and composed on the GPU, on by default on Android; desktop presenter off by default. GPU rasterization not started | Scrolling and transform/opacity animations composited on the GPU on desktop and Android, pixel-identical to the software path, with measured gains; software fallback always available |
| 4. Multiprocess and sandboxing | Renderer processes, site isolation, OS sandboxes | Default on Linux, macOS and Windows x64 MSVC (`RH_MULTIPROCESS=0` selects threads). Android uses isolated services by default in this tree | Site-isolated renderer processes with an OS sandbox on each desktop platform and Android |
| 5. Optimizing JIT and JIT hardening | Optimizing tier, constant blinding, W^X audit, fuzzing | Baseline hardening in progress. Optimizing tier planned | Measured Speedometer speedups over the baseline JIT, plus hardening |
| 6. Embeddable engine | Public API of the engine | Not started | A stable Rust API to embed the engine in other applications |

See [the roadmap](docs/ROADMAP.md) for each phase in detail and
[the changelog](CHANGELOG.md) for release history.

## Numbers with context

| Measure | Result | Date and revision | Corpus and conditions |
|---|---|---|---|
| test262 | 99.99 % (46,405 / 46,410 run) | 2027-01-02, 0.2.88 candidate `22bdc4b6` | Corpus `2e58f87`, profile ci, 8 workers, Rust 1.101.0, interpreter and forced JIT. [Record](docs/benchmarks/compatibility-2027-01-02-v0.2.88.md) |
| WPT testharness | 95.9 % of subtests (2,081,642 / 2,170,175; 38,242 pages); 0.2.87 on the same machine: 2,081,517 / 2,170,179 | 2027-01-02, 0.2.88 candidate `22bdc4b6` | WPT `831baf28`, native manifest, wptserve-only variants excluded, two runners of 8 workers, Linux x86-64 server with 32 processors. Our own run, not comparable to wpt.fyi. [Record](docs/benchmarks/wpt-2027-01-02-v0.2.88.md) |
| WPT CSS reftests | 91.8 % (18,053 / 19,662); 0.2.87 on the same laptop: 18,053 / 19,662 | 2027-01-02, 0.2.88 candidate `22bdc4b6` | WPT `831baf28`, 28 directories, 6 workers, 20 s timeout, automatic mouse actions, i7-12700H under WSL2. [Record](docs/benchmarks/wpt-2027-01-02-v0.2.88.md) |
| Official CSS testharness | 94.26 % of named assertions (184,563 / 195,795; 8,211 pages); 5,441 pages with every assertion passing. 0.2.77 on the same corpus: 89.59 % (175,384 / 195,757); 4,619 pages | 2026-12-20, 0.2.78, `eb845574` | WPT `831baf28`, Mac M3 Pro, JIT on. Our own run, not comparable to wpt.fyi. [Record](docs/benchmarks/wpt-css-2026-12-20-v0.2.78.md) |
| CSS visual reftests | 82.13 % (21,425 / 26,087); all visual reftests 23,006 / 29,390. 0.2.77: 77.72 % (20,275 / 26,087); 21,825 / 29,390 | 2026-12-20, 0.2.78, `eb845574` | Same corpus, machine and conditions as the row above; +1,254 passes, 73 losses. [Record](docs/benchmarks/wpt-css-2026-12-20-v0.2.78.md) |
| Official CSS testharness, 0.2.79 | 94.82 % of named assertions (185,664 / 195,795); 5,586 pages with every assertion passing. 0.2.78 code on the same laptop: 94.26 % (184,559); 5,440 pages | 2026-12-21, `d43b6c1b` vs `eb845574` | WPT `831baf28`, i7-12700H laptop under WSL2, JIT on. A different machine from the rows above. [Record](docs/benchmarks/wpt-css-2026-12-21-v0.2.79.md) |
| CSS visual reftests, 0.2.79 | 82.35 % (21,482 / 26,087); all visual reftests 23,063 / 29,390. 0.2.78 code on the same laptop: 82.20 % (21,443); 23,024 | 2026-12-21, `d43b6c1b` vs `eb845574` | Same corpus, machine and conditions as the row above; +39 passes, no losses. [Record](docs/benchmarks/wpt-css-2026-12-21-v0.2.79.md) |
| Official CSS testharness, 0.2.80 | 95.56 % of named assertions (187,292 / 195,986; 8,211 pages); 5,926 pages with every assertion passing. 0.2.79 code on the same machine: 94.83 % (185,669 / 195,795); 5,587 pages | 2026-12-22, `9587cff4` vs 0.2.80 candidate `a28416bb` | WPT `831baf28`, Mac M3 Pro, JIT on. A different machine from the 0.2.79 rows above. [Record](docs/benchmarks/wpt-css-2026-12-22-v0.2.80.md) |
| CSS visual reftests, 0.2.80 | 83.44 % (21,766 / 26,087); all visual reftests 23,348 / 29,390. 0.2.79 code on the same machine: 82.27 % (21,462); 23,043 | 2026-12-22, `9587cff4` vs `a28416bb` | Same corpus, machine and conditions as the row above; +306 passes, one loss. [Record](docs/benchmarks/wpt-css-2026-12-22-v0.2.80.md) |
| Official CSS testharness, 0.2.81 | 95.85 % of named assertions (187,571 / 195,691; 8,211 pages); 5,991 pages with every assertion passing. Published 0.2.80 on the same machine: 95.56 % (186,996 / 195,690); 5,902 pages | 2026-12-24, `b4cada13` vs 0.2.81 candidate `c2bff453` | WPT `831baf28`, Mac M5, JIT on, runner's own server. A different machine from the 0.2.80 rows above. [Record](docs/benchmarks/wpt-css-2026-12-24-v0.2.81.md) |
| CSS visual reftests, 0.2.81 | 84.06 % (21,929 / 26,087); all visual reftests 23,518 / 29,390. Published 0.2.80 on the same machine: 83.44 % (21,767); 23,349 | 2026-12-24, `b4cada13` vs `c2bff453` | Same corpus, machine and conditions as the row above; +169 passes, no losses. [Record](docs/benchmarks/wpt-css-2026-12-24-v0.2.81.md) |
| Official CSS testharness, 0.2.82 | 97.22 % of named assertions (190,262 / 195,705; 8,211 pages); 6,452 pages with every assertion passing. Published 0.2.81 on the same machine: 95.85 % (187,578 / 195,691); 5,996 pages | 2026-12-25, `82ca33a3` vs 0.2.82 candidate `d0cf7e4c` | WPT `831baf28`, Mac M3 Pro, JIT on, runner's own server. A different machine from the 0.2.81 rows above, and a newer runner for 0.2.81. [Record](docs/benchmarks/wpt-css-2026-12-25-v0.2.82.md) |
| CSS visual reftests, 0.2.82 | 85.57 % (22,322 / 26,087); all visual reftests 23,912 / 29,390. Published 0.2.81 on the same machine: 84.06 % (21,929); 23,518 | 2026-12-25, `82ca33a3` vs `d0cf7e4c` | Same corpus, machine and conditions as the row above; +400 passes, six losses. [Record](docs/benchmarks/wpt-css-2026-12-25-v0.2.82.md) |
| Official CSS testharness, 0.2.83 | 97.54 % of named assertions (191,180 / 195,997; 8,211 pages); 6,617 pages with every assertion passing. Published 0.2.82 on the same machine: 97.24 % (190,581 / 195,997); 6,476 pages | 2026-12-26, 0.2.82 engine with the new runner `fdbbc71a` vs 0.2.83 candidate `c6d60ba2` | WPT `831baf28`, Mac M3 Pro, JIT on, runner's own server. A newer runner than in the 0.2.82 rows above, for both versions. [Record](docs/benchmarks/wpt-css-2026-12-26-v0.2.83.md) |
| CSS visual reftests, 0.2.83 | 85.58 % (22,325 / 26,087); all visual reftests 23,922 / 29,390. Published 0.2.82 on the same machine: 85.57 % (22,322); 23,912 | 2026-12-26, `fdbbc71a` vs `c6d60ba2` | Same corpus, machine and conditions as the row above; +10 passes, no losses. [Record](docs/benchmarks/wpt-css-2026-12-26-v0.2.83.md) |
| Official CSS testharness, 0.2.84 | 97.76 % of named assertions (191,605 / 195,997; 8,211 pages); 6,741 pages with every assertion passing. Published 0.2.83 on the same machine: 97.54 % (191,180 / 195,997); 6,617 pages | 2026-12-28, 0.2.83 engine vs 0.2.84 candidate `c1e9cde1` | WPT `831baf28`, Mac M3 Pro, JIT on, runner's own server. +428 assertions, three losses. [Record](docs/benchmarks/wpt-css-2026-12-28-v0.2.84.md) |
| CSS visual reftests, 0.2.84 | 86.51 % (22,568 / 26,087); all visual reftests 24,193 / 29,390. Published 0.2.83 on the same machine: 85.61 % (22,333); 23,943 | 2026-12-28, 0.2.83 engine vs `c1e9cde1` | Same corpus, machine and conditions as the row above. A newer runner than in the 0.2.83 rows, for both versions; +262 passes, twelve losses. [Record](docs/benchmarks/wpt-css-2026-12-28-v0.2.84.md) |
| Official CSS testharness, 0.2.85 | 97.78 % of named assertions (191,652 / 195,997; 8,211 pages); 6,754 pages with every assertion passing. 0.2.84 on the same machine: 97.76 % (191,605 / 195,997); 6,741 pages | 2026-12-29, `c1e9cde1` vs 0.2.85 candidate `49c70b2a` | WPT `831baf28`, Mac M3 Pro, JIT on, runner's own server. +47 assertions, no losses. [Record](docs/benchmarks/wpt-css-2026-12-29-v0.2.85.md) |
| CSS visual reftests, 0.2.85 | 86.56 % (22,581 / 26,087); all visual reftests 24,206 / 29,390. 0.2.84 on the same machine: 86.51 % (22,568); 24,193 | 2026-12-29, `c1e9cde1` vs `49c70b2a` | Same corpus, machine and conditions as the row above; +13 passes, no losses. [Record](docs/benchmarks/wpt-css-2026-12-29-v0.2.85.md) |
| Official CSS testharness, 0.2.86 | 97.79 % of named assertions (191,664 / 195,997; 8,211 pages); 6,760 pages with every assertion passing. 0.2.85 on the same machine: 97.78 % (191,652 / 195,997); 6,754 pages | 2026-12-31, `49c70b2a` vs 0.2.86 candidate `d2d2ae4b` | WPT `831baf28`, Mac M3 Pro, JIT on, runner's own server. Gains 12 assertions, loses 0. [Record](docs/benchmarks/wpt-css-2026-12-31-v0.2.86.md) |
| CSS visual reftests, 0.2.86 | 86.55 % (22,577 / 26,087); all visual reftests 24,204 / 29,390. 0.2.85 on the same machine: 86.56 % (22,581 / 26,087); 24,206 / 29,390 | 2026-12-31, `49c70b2a` vs `d2d2ae4b` | Same corpus, machine and conditions as the row above; gains 2, loses 6. [Record](docs/benchmarks/wpt-css-2026-12-31-v0.2.86.md) |
| Official CSS testharness, 0.2.87 | 97.80 % of named assertions (191,683 / 195,997; 8,211 pages); 6,769 pages with every assertion passing. 0.2.86 on the same machine: 97.79 % (191,664 / 195,997); 6,760 pages | 2027-01-01, `d2d2ae4b` vs 0.2.87 candidate `4c13f484` | WPT `831baf28`, Mac M3 Pro, JIT on, runner's own server. Gains 19 assertions, loses 0. [Record](docs/benchmarks/wpt-css-2027-01-01-v0.2.87.md) |
| CSS visual reftests, 0.2.87 | 86.55 % (22,577 / 26,087); all visual reftests 24,204 / 29,390. 0.2.86 on the same machine: 86.55 % (22,577 / 26,087); 24,204 / 29,390 | 2027-01-01, `d2d2ae4b` vs `4c13f484` | Same corpus, machine and conditions as the row above; gains 0, loses 0. [Record](docs/benchmarks/wpt-css-2027-01-01-v0.2.87.md) |
| Official CSS testharness, 0.2.88 | 97.80 % of named assertions (191,681 / 195,997; 8,211 pages); 6,769 pages with every assertion passing. 0.2.87 on the same machine: 97.80 % (191,683 / 195,997); 6,769 pages | 2027-01-02, `4c13f484` vs 0.2.88 candidate `91f94f72` | WPT `831baf28`, Mac M3 Pro, JIT on, runner's own server. Gains 0 assertions, loses 2. [Record](docs/benchmarks/wpt-css-2027-01-02-v0.2.88.md) |
| CSS visual reftests, 0.2.88 | 86.55 % (22,577 / 26,087); all visual reftests 24,220 / 29,390. 0.2.87 on the same machine: 86.55 % (22,577 / 26,087); 24,204 / 29,390 | 2027-01-02, `4c13f484` vs `91f94f72` | Same corpus, machine and conditions as the row above; gains 0, loses 0. [Record](docs/benchmarks/wpt-css-2027-01-02-v0.2.88.md) |
| WebAssembly spec testsuite | 100 % (66,757 / 66,757) | 2027-01-02, `22bdc4b6` | Corpus `92a3d806`, spec_full. [Record](docs/benchmarks/compatibility-2027-01-02-v0.2.88.md) |
| WebGL Khronos conformance | `conformance` 83,033 / 83,208 subtests; `conformance2` 267,575 / 267,666; 1,795 of 1,891 pages without failures, 9 not finishing in 30 s, with videos allowed to start. With the rule that a video needs a press, as users have it: 81,299 / 81,465; 251,601 / 251,757; 1,641 and 165 pages | 2026-12-28/29, 0.2.84 code `7783a0eb` | KhronosGroup/WebGL `39443210`, deqp excluded, MacBook Air M5. Subtest counts are not conformance; Three.js compatibility is not established. [Record](docs/benchmarks/compatibility-2026-12-28-v0.2.84.md#webgl-khronos-conformance-suite) |
| Speedometer 3.1 | 0.2.88 against 0.2.87, the release before it, median paired score ratio: macOS 0.99125 (0.9 % slower), Linux 0.98779 (1.2 % slower), Windows 0.99532 (0.5 % slower) | 2027-01-02, release build of `62036d50` vs the 0.2.87 release | Corpus `1386415be8fe`, `ui-bench` 1280 × 900, 3 iterations, 20 alternating pairs per platform; MacBook Air M5, i7-12700H under WSL2 and Windows 11. Ratios are not comparable between platforms. [Record](docs/benchmarks/speedometer-2027-01-02-v0.2.88.md) |
| Acid2 and Acid3 | Acid2: 2 / 2 checks; Acid3: 100 / 100 | 2027-01-02, 0.2.88 candidate `22bdc4b6` | Both JIT modes. [Record](docs/benchmarks/compatibility-2027-01-02-v0.2.88.md) |
| html5lib tree construction; WHATWG URL | 1,945 / 1,945; 899 / 899 (+ 278 / 278 setters) | 2027-01-02, `22bdc4b6` | WPT `831baf28`, profile ci. [Record](docs/benchmarks/compatibility-2027-01-02-v0.2.88.md) |

[Desktop checks for 0.2.69](docs/benchmarks/desktop-checks-2026-12-14.md) compare Linux CSS pixel tests,
test262, interpreter and JIT outcomes, and selected WPT pages with 0.2.68.
The dated baseline rows above retain their original scope.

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

## Rendering compared with Chrome

Two of thirteen public pages captured above the fold in Google Chrome 158 and
RabbitHole 0.2.77 on Windows 11 at 1280 × 800 on 19 December 2026, with time
for both to settle. The pairs show rendering capability, not speed. The full set, from a plain
documentation page to a map application, with the conditions and a note on
every visible difference, is in [docs/compare.md](docs/compare.md).

**GitHub, repository rust-lang/rust**

| Chrome | RabbitHole |
|---|---|
| ![GitHub in Chrome](docs/images/compare/github-chrome.png) | ![GitHub in RabbitHole](docs/images/compare/github-rabbithole.png) |

**OpenStreetMap, map of Madrid**

| Chrome | RabbitHole |
|---|---|
| ![OpenStreetMap in Chrome](docs/images/compare/osm-chrome.png) | ![OpenStreetMap in RabbitHole](docs/images/compare/osm-rabbithole.png) |

## Known limitations

- In desktop process mode and on [Android](docs/android-frames.md),
  cross-site frames use temporary storage scoped to the top document and
  embedded site. Embedded sign-in can fail. The browser may reject a
  navigation or leave a frame blank when it reaches the process, nesting
  or surface limits. See [process limits](docs/multiprocess.md#process-model).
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
- A script task (timer, listener, microtask checkpoint, script) has a budget
  of 30 s of script CPU time, not counting forced layout or synchronous
  loads. When it is exceeded the task receives an ordinary, catchable
  `Error("Script execution timed out")`; if it is still running 5 s later (or
  its budget, if shorter) it is stopped without running `catch` or `finally`.
  `RH_TASK_BUDGET_MS` and `RH_TASK_GRACE_MS` change both values. A page that
  hangs brings up a bar that offers to stop it.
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
- Service worker registrations and caches last only for the lifetime of an
  engine instance. See [which requests workers can intercept](docs/service-workers.md).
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
packed from the per-size PNGs in `assets/icon` with `python3 scripts/make-icons.py`
(brand files: `assets/brand`).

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
By default agent mode only reaches public web addresses: add `--allow-local` for
a local development server and `--allow-file` for local files.
Keyboard shortcuts, all CLI commands and the MCP tool list are in
[docs/usage.md](docs/usage.md). The full feature list is in
[docs/features.md](docs/features.md).

- **Video waits for a tap.** A video does not start by itself: tap it or its
  play button, or allow the site in the page menu ("Video autoplay"). See
  [media](docs/media.md).
- **Performance overlay.** Settings has a switch, off by default, that shows
  the memory, CPU and frame rate of the browser and each renderer over the
  page. See [diagnostics](docs/diagnostics.md).
- **Touch input.** Pages get touch and pointer events, so drag and swipe
  gestures work (sliders, carousels, canvas drawing); `touch-action` decides
  between the page and scrolling. A fling coasts longer, and menus and sheets
  glide instead of stopping at once.
- **GPU composition on Android.** On by default; the "GPU compositing" switch
  in Settings turns it off.

## Dependencies

External crates cover platform plumbing, TLS, codecs, font shaping and
outlines, cryptography and the WebRTC transport, not browser engine
functionality. The main ones are `winit` and `softbuffer` (window and pixels),
`rustls`/`ring`, optionally BoringSSL, and AWS-LC (TLS and cryptography), `rustybuzz` and `fontdue`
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
bundled DejaVu fonts have their [own license](assets/fonts/LICENSE-DejaVu.txt),
and the Inter and Space Grotesk fonts used by the interface are licensed under the SIL Open Font License 1.1
([Inter](assets/fonts/LICENSE-Inter.txt), [Space Grotesk](assets/fonts/LICENSE-SpaceGrotesk.txt)).
