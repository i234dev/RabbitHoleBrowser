# RabbitHole 0.2.58 compatibility checks

These checks cover the 0.2.58 delivery: the frame, custom element, editing and
image changes integrated up to `5ece7e714b972fb6f84529231074f6fdd124e393`, and
the memory and collector changes made on top of it up to
`0937e405ef707e434fc0ff9671102df3ec7d5a1c`. The later changes touch only the
JavaScript engine's module records, collector sweep and release of native code.

## Workspace suites

All runs used the `ci` profile, `RH_GC_STRESS=inc` and the default test target
selection, once with `RABBITHOLE_JIT=off` and once with `RABBITHOLE_JIT=on
RABBITHOLE_JIT_THRESHOLD=0`. Both modes had to record identical outcomes.

| Date (Europe/Madrid) | Revision | Platform | Result per mode |
| --- | --- | --- | --- |
| 2026-12-01 | `5ece7e71` | WSL2 x86-64, 4 test threads | 2,863 passed, 14 ignored |
| 2026-12-01 | `5ece7e71` | macOS ARM64, MacBook Air M5 | 2,858 passed, 14 ignored |
| 2026-12-01 | `0937e405` | macOS ARM64, MacBook Air M5 | 2,860 passed, 14 ignored |
| 2026-12-01 | `0937e405` | GitHub Actions `ubuntu-latest` and `windows-latest`, run 46732171061 | Passed, identical outcomes |

The `0937e405` macOS run also built the workspace with the `release` profile
and rendered `about:home` headless. The GitHub macOS runner was not acquired
for that run, so the local M5 run supplies the macOS evidence. A first local
attempt hit the 256 open-file limit of the SSH session in the agent tests; the
recorded run raised it to 10,240.

## Targeted WPT and conformance on `5ece7e71`

WPT `831baf28`, isolated loopback HTTP, 8 jobs, interpreter for WPT pages, on
WSL2 x86-64, 1 December 2026.

| Area | Reference | `5ece7e71` | Changes |
| --- | ---: | ---: | --- |
| Custom Elements, 200 pages | 3,251 / 4,210 | 4,178 / 4,439 | 693 subtests recovered, none lost |
| Shadow DOM, 315 pages | 9,235 / 9,937 | 15,090 / 15,337 | 454 subtests recovered, none lost |
| Editing, 727 pages | 115,236 / 116,928 | 115,624 / 117,068 | 248 subtests recovered, none lost |
| DOM, 784 pages | 64,583 / 65,775 | 64,759 / 65,783 | 168 recovered, 1 raw loss, no page with fewer passes |
| CSS reftests, 19,627 cases | 17,066 | 17,191 | 127 new passes, 2 raw losses |

The two CSS losses and the DOM loss are differences from older expectations:

- `css/CSS2/cascade/inherit-computed-001.html` expects the inherited border
  color of the parent. CSS Color 4 keeps `currentcolor` until use, and Chromium
  157 renders the child's color as RabbitHole now does.
- `css/css-grid/grid-lanes/item-placement/dense-packing/column-dense-packing-001.html`
  differs in 6 pixels of glyph ink from an overlapping item; the placement
  rectangles match.
- `dom/events/relatedTarget.window.html` has one subtest expecting the host as
  `event.target` where the DOM dispatch algorithm ends with `null`, as Chromium
  does.

Test262 found no regression in either JavaScript mode. HTML5Lib, the
WebAssembly specification suite and Unicode 17 passed with their pinned
corpora. Directed WPT files passed in both modes: Custom Elements reactions
538/538, `insertparagraph-in-child-of-html` 72/72, `viewport-change` 44/44,
`move-element-and-scroll` 1/1, lazy-to-eager image transition 1/1,
`image-loading-lazy-base-url-2` 1/1 and `picture-loading-lazy` 4/4.
`ignore-opens-during-unload.window.js` keeps its historical 1/12 with a timeout.
