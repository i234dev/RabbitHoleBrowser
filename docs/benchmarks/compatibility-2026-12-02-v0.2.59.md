# RabbitHole 0.2.59 compatibility checks

These checks cover the 0.2.59 delivery, integrated as `4c1251e1` on top of
0.2.58 (`3adec78e`): CSS values and typed OM, the network APIs measured under
wptserve, HTML semantics, forms and canvas, and leaving autofocus to the
top-level document. They are targeted checks of the changed areas, not a fresh
full WPT run. The full-run totals in the README remain those of the
29 November 0.2.56 snapshot until a full run of this delivery is recorded.

## Workspace suites

All runs used the `ci` profile, `RH_GC_STRESS=inc` and the default test target
selection, once with `RABBITHOLE_JIT=off` and once with `RABBITHOLE_JIT=on
RABBITHOLE_JIT_THRESHOLD=0`. Both modes had to record identical outcomes.

| Date (Europe/Madrid) | Revision | Platform | Result per mode |
| --- | --- | --- | --- |
| 2026-12-02 | `cd170b57` | macOS ARM64, MacBook Air M5 | 2,885 passed, 14 ignored |
| 2026-12-02 | `cd170b57` | GitHub Actions `ubuntu-latest` and `windows-latest`, run 46947522979 | Passed, identical outcomes |

The macOS run also built the workspace with the `release` profile and rendered
`about:home` headless. The GitHub macOS runner was not acquired for run
46947522979, so the local M5 run supplies the macOS evidence. The first CI run
on `799aff3c` failed to compile the desktop application, which the targeted
validation had not built; `cd170b57` passes the new response status text to
downloads and labels audio and video requests in the network view.

Integration changed one regression expectation:
`media_text_tracks_include_track_children` now reads a default text track as
`disabled` right after insertion, because automatic text track selection runs
in a later task, as the WPT track tests expect.

## Targeted WPT

WPT `831baf28` on WSL2 x86-64 (i7-12700H), `ci` profile, 2 December 2026.
"0.2.56 run" is the area's total in the recorded full run of 29 November
(`tools/wpt/baseline.txt`), native loopback server. "wptserve" rows run the
checkout's own Python wptserve inside a private network namespace, as
described in the [wptserve record](wpt-wptserve-2026-12-02.md), so their
totals differ from native-server totals and are not directly comparable.

| Area | Server for 0.2.59 | 0.2.56 run | 0.2.59 (`4c1251e1`) |
| --- | --- | ---: | ---: |
| `css/css-values` | native | 3,823 / 10,350 | 9,022 / 10,366 |
| `css/css-typed-om` | native | 50 / 1,440 | 11,506 / 13,153 (branch tip) |
| `css/css-properties-values-api` | native | 102 / 913 | 973 / 1,394 (branch tip) |
| `css/css-logical` | native | 435 / 1,448 | 1,218 / 1,448 (branch tip) |
| `html/semantics` | native | 12,166 / 21,458 | 17,552 / 21,487 |
| `html/canvas` | native | 3,484 / 6,234 | 4,408 / 6,027 |
| `dom` | native | 64,583 / 65,775 | 64,786 / 65,783 |
| `referrer-policy` | wptserve | 3 / 8,807 | 8,391 / 8,815 |
| `fetch` | wptserve | 2,792 / 9,016 | 6,375 / 8,595 |
| `content-security-policy` | wptserve | 1,177 / 4,320 | 2,293 / 4,331 |
| `html/semantics/scripting-1` | wptserve | 1,442 / 3,709 | 2,865 / 3,799 |

The `html/semantics` row includes `scripting-1` measured with the native
server. Totals change where pages that previously stopped early now report
all their subtests, most visibly in `css/css-typed-om`.

Rows marked "branch tip" were measured on the `css-values` branch tip
`5369370a`; that branch merged without conflicts and the integrated revision
re-measured `css/css-values` only. The `xhr`, `mixed-content` and `urlpattern`
results of the [wptserve record](wpt-wptserve-2026-12-02.md) were measured on
its branch tip `87e34d58` and were not re-run on `4c1251e1`.

## CSS reftests

19,627 cases, 9 jobs, compared with the 0.2.58 validation run of `5ece7e71`:
**17,193** pass (17,191 before), 4 new passes and 2 losses.

- New: `css/CSS2/selectors/attribute-value-selector-007` and `-010`,
  `css/css-values/calc-background-size-round-percentage` and
  `calc-positive-fraction-001`.
- Lost: `css/css-images/image-orientation/image-orientation-none-cross-origin-canvas`
  and its `-pattern` variant. Both draw freshly created images inside `onload`.
  0.2.58 matched only because those images were not yet available, so every
  canvas stayed empty like the reference; 0.2.59 draws them, still with an
  orientation difference. Making already-loaded images available synchronously
  (the HTML list of available images) remains open.

## Memory

Frames removed from a document now count about 8 MB of host memory each
towards the collector's byte budget, so a collection becomes due once dropped
frames add up, even when a page allocates few JavaScript objects.
`html/rendering/.../pixel-length-attributes.html`, which previously exhausted
the 2.5 GB address-space limit of the WPT child, peaked at 1.6 GB in three runs
without a crash. Frames dropped within one long synchronous script are still
released only after that task ends, as in 0.2.58.
