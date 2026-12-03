# RabbitHole 0.2.61 compatibility checks

These checks cover the 0.2.61 delivery, integrated as `83d3dfa1` (plus the
WebGL fixes of `fba340a1`) on top of 0.2.60 (`b1443fcc`): web platform APIs
(cookies, Web Audio, Resource Timing, XHR, fetch, URL and streams), CSS
(gap decorations, CSSOM validation and serialization, `ray()`, corner shapes,
fonts and animations), WebGL performance and large shaders, and fixes. They
are targeted checks of the changed areas, not a fresh full WPT run. The
full-run totals in the README remain those of the
[2 December 0.2.59 run](wpt-2026-12-02-v0.2.59.md) until a full run of this
delivery is recorded.

## Workspace suites

The integration `83d3dfa1` passed `cargo test --workspace --profile ci
--no-fail-fast` on WSL2 x86-64 (i7-12700H), 3 December 2026, without GC
stress: all 173 test result groups passed. The CI results of the release
branch are recorded below when available.

## WebGL: Khronos conformance suite

KhronosGroup/WebGL `39443210` (5 November 2026), conformance version 2.0.0
(the `conformance` pages run in a WebGL 2 context), `deqp` excluded. MacBook
Air M5, the `rabbithole` browser in agent mode with images enabled, 30 s per
page, 3 December 2026. The full run used eight pages in parallel; the 59
pages that did worse than the earlier record were run again three at a time
and the five still worse one at a time, and those results replace the
full-run ones. The earlier column is the record of `webgl-khr` `da9ae6bb`
used for 0.2.60.

| | `da9ae6bb` (0.2.60 record) | 0.2.61 `83d3dfa1` |
| --- | ---: | ---: |
| `conformance` subtests passing | 78,696 / 79,158 (99.4%) | 80,708 / 80,881 (99.8%) |
| `conformance2` subtests passing | 249,330 / 249,676 (99.9%) | 256,925 / 257,004 (99.97%) |
| Pages without failures (of 1,891) | 1,610 | 1,696 |
| Pages not finishing in 30 s | 144 | 97 |

Three pages remained worse than the record and gave the same results with
the published 0.2.60 binary: `shader-with-double-underscore` (1 / 3),
`more-than-65536-indices` (3 / 4) and `blitframebuffer-test` (17 / 18). The
last two stopped at a panic (primitive restart with point and line modes,
and a blit into an empty attachment); with `fba340a1` they pass 19 / 19 and
19 / 23.

### three.js materials

A three.js r170 card (8×8-segment plane, 256×256 canvas texture, one ambient
and one directional light) rendered into a 578×578 canvas, milliseconds per
frame over eight frames, MacBook Air M5, 3 December 2026. The 0.2.60 column
is the `webgl-061` branch at `9a91a2cb` (the 0.2.60 renderer with only the
shader size fix), the 0.2.61 column the branch at `57aae442`:

| Material | 0.2.60 | 0.2.61 |
| --- | ---: | ---: |
| `MeshStandardMaterial` | not rendered (shader rejected) | 50–56 |
| `MeshStandardMaterial` once accepted | 480–580 | 50–56 |
| `MeshBasicMaterial` | 79–99 | 13–15 |
| `MeshLambertMaterial` | — | 20–23 |

The standard and physical fragment shaders are about 70 KiB and were rejected
by the 64 KiB source limit before; the other gains come from the shader
interpreter, the IR optimizer and rasterization on several threads.

## Targeted WPT

WPT `831baf28` on WSL2 x86-64 (i7-12700H), 3 December 2026, `ci` profile,
eight jobs, 5 s timeout. Base is 0.2.60 `b1443fcc` built and run the same
way. The integration column was measured with `rh-wpt` built from
`83d3dfa1`.

| Area | Server | 0.2.60 | Branch | Integration |
| --- | --- | ---: | ---: | ---: |
| `cookies` | wptserve | 55 / 1,056 | 926 / 1,057 | 930 / 1,057 |
| `webaudio` | wptserve | 1,452 / 3,645 | 4,055 / 5,437 | 4,055 / 5,437 |
| `resource-timing` | wptserve | 148 / 1,184 | 650 / 1,188 | 648 / 1,188 |
| `xhr` | wptserve | 1,908 / 2,152 | 2,050 / 2,152 | 2,050 / 2,152 |
| `fetch` | wptserve | 6,890 / 9,231 | 7,118 / 9,231 | — |
| `fetch/api` | wptserve | — | — | 4,724 / 4,954 |
| `url` | wptserve | — | — | 12,118 / 12,333 |
| `urlpattern` | wptserve | 1,518 / 1,636 | 1,636 / 1,636 | — |
| `streams` | wptserve | 1,993 / 2,941 | 2,049 / 2,941 | — |
| `css/css-gaps` | wptserve | — | — | 4,085 / 4,157 |
| CSS, MathML and scroll animations testharness (8,455 files) | native | 155,986 / 198,483 | 168,040 / 199,845 | — |
| CSS, MathML and scroll animations reftests (25,803) | native, 20 s | 19,686 | 19,902 | — |

- The APIs branch is `apis-061` `7c735c62`; the CSS branch `css-061`
  `f2cedc10` (reftests at `09c46eae`). The web audio total grew because the
  interface tests no longer abort during setup.
- Of the CSS gains, 918 subtests are `test_media_queries.html`, which timed
  out in the base run.
- Remaining CSS losses against 0.2.60: two `align-self: self-end` cases in
  `flex-abspos-staticpos-align-self-vertWM-002`, two in
  `scrollable-overflow-height-with-flex-item-margin-inline-end` (that file
  gains three overall) and one Typed OM `shape-image-threshold` case. Two
  reftests, `font-face-style-auto-variable` and
  `font-face-style-default-variable`, passed before only because
  `oblique <angle>` was rejected; their references use the `slnt` variation
  axis, which RabbitHole does not apply.
- Resource Timing loses eight subtests that passed only because no entries
  existed (for example `no-entries-for-cross-origin-css`).
