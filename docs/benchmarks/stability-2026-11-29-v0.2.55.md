# Layout stability, scroll anchoring and script watchdog: 0.2.55 (29 November 2026)

Measured on 28-29 November 2026 (Europe/Madrid) on TheOtherSide (Intel
i7-12700H, WSL2 Linux x86-64) and a MacBook Air M5 (arm64), profile ci.

## Layout that depends on its history

A differential checker (`crates/engine/examples/stab_probe.rs`) loads a page,
hovers a grid of points and scrolls, and after each step compares the
incremental restyle/relayout with a full recomputation of the same DOM and
checks that laying out twice gives the same geometry. On 12 public sites, 0.2.53
stopped at the first divergences on a video site and a code hosting site (5
each) and on an encyclopedia article (1); with 0.2.55, 0 divergences on all 12.
Causes fixed:

- Scrollable overflow measured absolutely positioned descendants whose
  containing block is outside the scroll container before they were placed,
  and before relative offsets were applied (a video site: 644x268 incremental
  vs 644x36 full right after loading).
- Script scrolling (`scrollLeft`/`scrollTop`) mutated the layout tree; the next
  relayout clamped the offset with another measure and the content jumped.
- Fixed boxes moved with translations of their ancestors (box reuse, relative
  offsets, inner scrolling), also when their containing block is a contained
  or transformed ancestor.
- Content inside sticky boxes was culled with the current sticky offset and
  stayed unpainted after scrolling until an unrelated repaint.
- Baselines were measured with scrolled contents (CSS Align 3 §9.1).
- A table widened by its columns lost the extra width when its layout was
  reused (an infobox; the page height changed by about 200 px on hover).
- List markers of empty items kept the baseline of an earlier layout.
- Every mutation touching an inner compound of a `:has()` argument cleared the
  whole `:has()` cache, and `:empty` with sibling combinators restyled the
  following siblings of `<head>` for each inserted script: on the video site
  the elements restyled per style pass went from 816 to 352 on average.

Two randomized tests compare incremental and full results after thousands of
mutations (flex and grid with intrinsic sizes, percentages, absolute, fixed
and sticky boxes, scroll containers, hover rules that change geometry): 150
seeds each pass on both machines.

## Scroll anchoring and ResizeObserver

- CSS Scroll Anchoring (`overflow-anchor`): the scroll position is adjusted at
  the end of each task so that a visible anchor element stays in place when
  content above it changes, with the specification's suppression triggers. On
  a news front page the visible content moved up 5-7 px per scroll step while
  content above it shrank (document height 15,547 to 13,957 px).
- ResizeObserver delivers observations in depth order until they settle
  before painting (it delivered one round per update, so components were
  painted half adjusted).
- Same-document history traversal restores the saved scroll position.

## Fixed content with backdrop filters

Fixed layers whose content reads the pixels below it (`backdrop-filter`,
`mix-blend-mode`) are composited as a snapshot taken at the repaint, in place,
instead of falling back to a single scrolled canvas. On a real news site with
its consent dialog open (a full-viewport `backdrop-filter: blur(5px)`
overlay), the dialog interior shows 0 differing pixels per step during 20
scroll steps ahead of the repaint (about 187,000 before) and the header band
0 except the blurred edge where scrolled content shows through.

## Script watchdog

Rust-to-JS entries (builtin callbacks, event dispatch) consumed the same
safe-point counter as the interpreter's run loop and only checked the
garbage collector when it reached zero: in loops such as
`for (;;) element.dispatchEvent(event)` the script time limit was never
checked, with the JIT on or off, in published versions. Entries now use their
own counter. Tests set the JIT thresholds themselves (off, 0, 2 and the
default) so the CI covers it.

## Measurements

- Unit tests 2,181 passed (Linux x86-64); JS and script tests with
  `RH_GC_STRESS=inc` 569 = 569 with the JIT off and forced on.
- CSS reftests 16,853 / 19,627 (+9, none lost), among them sticky, transform and
  filter containing-block cases and two `backdrop-filter` fixed tests.
- WPT testharness, full run against 0.2.54 on the same pages (before the
  scroll anchoring fix): 109 subtests gained; of 133 lost, 118 were one
  WebCrypto worker page that timed out under load. Scroll anchoring, cssom-view,
  overscroll-behavior, navigation-api, html/browsers and css-position repeated
  with the final tree: 31 subtests fixed and no regressions except
  `overscroll-behavior-keyboard-scroll.html`, which passed 1 of 6 subtests in
  0.2.54 only because an earlier assignment of `scrollLeft` did not take
  effect; RabbitHole has no keyboard scrolling yet, so all six fail.

## Speedometer 3.1

Paired runs, CPU 8, same method as the
[0.2.48 record](speedometer-2026-11-26-v0.2.48.md): A = 0.2.54 (sha256
`0483b38c…`), B = 0.2.55 integration with the watchdog fix (sha256
`dde5e602…`, before the scroll anchoring fix, which only acts with a page
scroll).

| Rep | A/B |
|---:|---:|
| 1 | 0.995 |
| 2 | 0.998 |
| 3 | 0.985 |
| 4 | 0.995 |
| 5 | 1.028 |
| 6 | 0.704 |
| 7 | 0.938 |
| 8 | 1.023 |

Repetitions 6 and 7 were disturbed (every binary 15-40 % slower in them); the
other six give a median of **0.997×**. An earlier series of the integration
without the watchdog fix gave 0.990× (1 of 8); the branches measured alone
against 0.2.53 gave 1.001× and 1.010×.
