# RabbitHole 0.2.60 compatibility checks

These checks cover the 0.2.60 delivery, integrated as `fcdb8a2b` on top of
0.2.59 (`2bb8e0e5`): WebGL 1 and 2, SVG and CSS masking, regressions found by
the full WPT run of 0.2.59 and cheaper realm creation, computed CSS values and
their animation, and the Sanitizer and Trusted Types APIs. They are targeted
checks of the changed areas, not a fresh full WPT run. The full-run totals in
the README remain those of the [2 December 0.2.59 run](wpt-2026-12-02-v0.2.59.md)
until a full run of this delivery is recorded.

## Workspace suites

The integration passed `cargo test --workspace --profile ci --no-fail-fast` on
WSL2 x86-64 (i7-12700H), 3 December 2026, without GC stress: all 171 test
result groups passed. The CI results of the release branch are recorded below
when available.

## WebGL: Khronos conformance suite

KhronosGroup/WebGL `39443210` (5 November 2026), conformance version 2.0.0
(the `conformance` pages run in a WebGL 2 context, as the official runner does
for 2.0.0), `deqp` excluded. MacBook Air M5, the `rabbithole` browser in agent
mode with images enabled, eight pages in parallel, 30 s per page, 3 December
2026. The 0.2.59 column was recorded on 2 December with images disabled in
the runner, so image-based pages could not finish there; it is shown as the
earlier record, not as a like-for-like comparison.

| | 0.2.59 (images off) | `webgl-khr` `da9ae6bb` |
| --- | ---: | ---: |
| `conformance` subtests passing | 14,725 | 78,696 / 79,158 (99.4%) |
| `conformance2` subtests passing | 6,436 | 249,330 / 249,676 (99.9%) |
| Pages without failures (of 1,891) | 308 | 1,610 |
| Pages not finishing in 30 s | — | 55 |

Commits after `da9ae6bb` (integer, float and sRGB render targets,
`EXT_color_buffer_float`, typed `readPixels`, argument validation) were checked
page by page on WSL2, not in a full run: the 58 render-target and reading
pages went from 3,164 to 3,295 passing subtests.

## Targeted WPT

WPT `831baf28` on WSL2 x86-64 (i7-12700H), 3 December 2026, `ci` profile.
Each row compares 0.2.59 and the branch revision on the same files in the
same session.

| Area | Server | Branch revision | 0.2.59 | Branch |
| --- | --- | --- | ---: | ---: |
| `svg` | native | `svg` `e0658f47` | 7,099 / 13,754 | 13,149 / 13,819 |
| `css/css-masking` | native | `svg` `e0658f47` | 4,355 / 6,404 | 6,211 / 6,404 |
| CSS parsing, animations, transitions, web-animations, cssom (2,189 files) | native | `css-computed` `26dcef9c` | 67,031 / 90,781 | 69,813 / 90,781 |
| `sanitizer-api` | wptserve | `apis-060` `6c9e560e` | 1,624 / 3,816 | 3,503 / 3,816 |
| `trusted-types` | wptserve | `apis-060` `6c9e560e` | 1,395 / 3,732 | 2,991 / 3,732 |
| `domparsing` | wptserve | `apis-060` `6c9e560e` | 2,982 / 3,731 | 3,185 / 3,731 |

- The computed-values branch loses 186 subtests, all identified: 168 system
  font cases in `system-fonts.html` that passed only because both sides read
  `""`, 8 "from inherit" clip-path shape cases, 4 font-variation extrapolations
  that overflow, 4 filter interpolations at progress 2^31 and 2
  background-position list lengths.
- The `apis-060` totals add the measured steps: Sanitizer (`69e7205b`),
  streamed custom elements (`4efb8e8d`), Trusted Types (`9595584e`) and its
  follow-ups (`7f49ee32`, +850 over sanitizer-api, trusted-types, domparsing
  and timers); `6c9e560e` changes only the no-policy fast path.
- The `wpt-regressions-059` branch (`7e292d02`) fixed groups among the 117
  regressions found by the full 0.2.59 run: +232 subtests over 21 areas
  (175,000 subtests) with no losses.
- `websockets` totals measured under wptserve before 3 December are invalid:
  the runner did not configure the WebSocket-over-HTTP/3 ports, so
  `constants.sub.js` failed. With the corrected runner, 0.2.59 passes
  1,208 / 2,037.

## Reftests without changes

The computed-values branch was checked for rendering changes with the WPT
reftest runner, base and branch on the same files: `css/css-fonts` (268 pass),
flexbox, grid, multicol and align (2,836 pass), masking, shapes and motion
(470 pass) and `css/css-backgrounds` (643 pass) gave identical results.
