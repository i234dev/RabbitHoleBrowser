# RabbitHole 0.2.64 compatibility checks

These checks cover the 0.2.64 delivery on top of 0.2.63 (`aea36cea`). The
[full WPT testharness run](wpt-2026-12-06-v0.2.64.md) of the candidate
`16687e91` is recorded separately. Unless stated, A/B runs used WPT
`831baf28`, the native server, WSL2 x86-64, the `ci` profile, 6 December
2026, against the 0.2.63 build.

## Terminal emulators in the page

A web terminal (xterm.js through ttyd, with its WebGL renderer) showed cell
backgrounds but no text, did not receive Space or Shift+letter, and drew
`·` and no-break spaces as `∑` and `†` on macOS.

- WebGL draw calls accepted at most 1,024 instances; a terminal draws one per
  cell, so large frames failed with `OUT_OF_MEMORY`. The per-call vertex and
  work budgets remain. rabbithole-webgl tests passed.
- `keypress` is dispatched after an uncanceled `keydown` of a key that
  produces a character, and keys reach a focused frame instead of scrolling
  the page. Engine keyboard, focus, top-layer and frame-realm tests passed
  (180).
- A font's legacy `cmap` encoding records point at its Unicode subtable. On
  the MacBook Air, the 0.2.63 build drew `·` as `∑` and `é ñ` as `È Ò` in
  Menlo, Courier and Monaco; the 0.2.64 build draws them correctly.

## Sticky boxes with backdrop effects

A sticky header with `backdrop-filter` made the page layer plan fail, so the
page scrolled as one canvas until the next repaint and the header moved with
the content. Such a box is now its own layer, painted over a snapshot of the
page below (as fixed backdrop layers are). rabbithole-layout 476 tests and
the desktop application's 165 tests passed.

## CSS

- css-color/animation: 324 to 332 of 332 (added colors keep an opacity of
  at most 1). css-backgrounds, css-ui, css-text-decor, css-borders and svg
  painting animations unchanged.
- css-align: 5,311 to 5,379 of 5,435 (`gap` as a shorthand in declaration
  blocks, its legacy `grid-gap` names, validation and clamped negative
  calculations). css-gaps, css-grid parsing, css-multicol parsing, cssom and
  typed OM property maps unchanged.
- css-sizing: 5,702 to 5,742 of 6,401 (`contain-intrinsic-size` in
  declaration blocks; a declared `aspect-ratio: auto` overrides the
  attribute ratio of a size-contained replaced element). css-contain,
  css-flexbox, grid-lanes, cssom and typed OM unchanged.
