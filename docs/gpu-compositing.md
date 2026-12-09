# GPU compositing

Status: experimental, behind `RH_GPU_COMPOSITE=1` (default off). With the
flag off nothing in this document changes how RabbitHole draws.

## Current pipeline (software)

- The content thread (`app/src/gui/content/worker.rs`) rasterizes the
  display list (`crates/layout/src/display_list.rs`, `paint.rs`) with
  `crates/gfx` into a page canvas taller than the viewport (overscan), and
  sends it to the UI as a `Frame` (`app/src/gui/content/frame.rs`).
- Fixed and sticky boxes, and everything painted above them, are split by
  `DisplayList::layer_plan` into `PageLayer`s. Each layer is a list of
  premultiplied ARGB bands plus a `LayerMotion` (fixed, scroll, sticky).
  Backdrop effects (`backdrop-filter`, blend modes) are kept as snapshots
  (`FixedBackdrop`, `StickyBackdrop`).
- The UI thread (`app/src/gui/render.rs`) paints the chrome, calls
  `Frame::present` (copies the visible part of the page canvas, then
  composites each layer at `PageLayer::position`), paints overlays
  (scrollbar, popups, toasts) and copies the whole window into a
  `softbuffer` surface.
- Scrolling inside the overscan is done by the UI without a repaint, but
  each UI frame copies the full window twice on the CPU (page blit, then
  the softbuffer copy). A page with fixed or sticky content is repainted by
  the content thread at every scroll step (`scroll_dependent`), and every
  animation tick re-rasterizes the damaged area.

## Goals

1. Keep the software rasterizer exactly as it is: it produces the pixels of
   the page canvas and of every layer.
2. Move the per-frame composition (scroll offsets, fixed/sticky positions,
   layer transforms and opacity, chrome) to the GPU, so a UI frame costs a
   few draw calls instead of two full-window copies.
3. Scrolling inside the overscan and transform/opacity animations must not
   rasterize anything: they change uniforms only.
4. Fall back to the current software path whenever the GPU path is off,
   fails to start, loses its context or meets content it cannot show.

## API choice: OpenGL / OpenGL ES through `glow` + `glutin`

The compositor only needs textured quads with a 2D affine transform, an
opacity and source-over blending of premultiplied colours. The candidates:

| | wgpu | GL / GLES (`glow` + `glutin`) |
|---|---|---|
| Already in the tree | no | `raw-window-handle` 0.6, `winit` 0.30 only |
| Release binary growth | several MB (wgpu-core, wgpu-hal, naga) | expected well under 1 MB (measured below) |
| Build time / disk on the build machines | large | small |
| macOS | Metal | OpenGL 4.1 (deprecated by Apple, still shipped and running on Metal on Apple Silicon) |
| Android (A50 Mali-G72, S8) | Vulkan or GLES | GLES 3.0 through EGL |
| Linux / Windows | Vulkan / DX12 / GL | EGL or GLX / WGL |
| Shaders | WGSL translated by naga | one GLSL source, `#version 330 core` / `300 es` / `410 core` header |

`glow` + `glutin` is chosen for milestone 1: it adds little to the binary,
compiles quickly on the build machines, and GLES 3.0 is available on every
phone RabbitHole targets. The GL calls are kept behind a small backend
interface (create/update texture, draw a list of quads, present), so a
Metal backend for macOS can replace GL there without touching the
compositor logic. `objc2-metal` 0.2 is already in `Cargo.lock` (through
`softbuffer`), so that backend would not add a new dependency family.
wgpu stays an option if more GPU work (filters, video, WebGL) moves to the
GPU later and its size becomes worth paying.

## Design

### Layer tree to textures

- The page canvas of a `Frame` is cut into tiles (512 x 512 device px,
  clipped at the edges) uploaded as textures. Tiles keep the canvas under
  `GL_MAX_TEXTURE_SIZE` (the canvas can be 16384 px tall) and let later
  milestones re-upload only damaged tiles.
- Each `PageLayer` band becomes a texture (bands are already the occupied
  rows of the layer). Layers are shared between frames as `Arc`s by the
  content thread's layer cache, so textures are cached by layer identity:
  an unchanged fixed header is uploaded once, not at every frame.
- Pixels are uploaded as they are (`u32` ARGB, little endian: bytes
  B, G, R, A) and swizzled in the fragment shader, which avoids
  `GL_BGRA` (not core in GLES 3). The page canvas has no alpha byte and is
  drawn opaque; layer bands are premultiplied and drawn with
  `ONE, ONE_MINUS_SRC_ALPHA`.
- The chrome (tab bar, toolbar, bars) is still painted by the CPU into the
  window canvas. Only the rows that changed since the last upload are
  uploaded. Overlays that draw over the page (scrollbar, popups, toasts,
  stats) get their alpha recovered the way `PageLayer::from_rows` does it
  (painted over black and over white) and are drawn above the page.

### Compositing

For each UI frame the compositor draws, in order: the page background, the
page tiles at `(origin - scroll) * scale` rounded to whole device pixels
(the same rounding as `Frame::present`), every layer at
`PageLayer::position(...)` (the same function the software path uses, so
fixed and sticky boxes land on the same pixels), then the chrome and the
overlays. Per-layer properties (an affine transform in device pixels and an
opacity) are uniforms. Everything is clipped to the page area with a
scissor rectangle.

### Invalidation

- New `Frame` (new `seq`): its tiles are uploaded; layers already uploaded
  (same `Arc`) are reused.
- Scroll inside the overscan: no upload, no raster, only new positions.
- With the compositor active, a page whose fixed and sticky content is
  fully promoted to layers (and has no backdrop snapshot) is no longer
  repainted at each scroll step: its base canvas does not depend on the
  scroll. The content thread repaints only when the overscan runs out.
- Transform and opacity animations (CSS animations and transitions that
  only animate `transform`, `translate`, `rotate`, `scale` or `opacity`)
  of top-level stacking contexts become their own layers, rasterized once
  without their own transform and opacity. While only these values change,
  the content thread sends the new values to the UI instead of a frame.

### Fallback

- Flag off: the GL code is never initialised; `softbuffer` is used exactly
  as before.
- Flag on and GL initialisation fails: log once, use `softbuffer`.
- Context lost or a GL error at present: drop the GPU presenter, recreate
  the `softbuffer` surface, tell the content threads that the compositor
  is gone (they go back to painting animations and scroll-dependent pages
  in software).
- Frames the compositor does not handle yet (a video plane in milestone 1)
  are composited by `Frame::present` on the CPU for the page area, and that
  area is uploaded as one texture.

### Android

GLES 3.0 through EGL (`glutin`). The EGL surface follows the native window
lifecycle (`resumed` / `suspended`), like the `softbuffer` surface today.
The status bar and keyboard insets are a viewport offset. Since an APK
cannot read an environment variable set by the user, Android reads the
system property `debug.rabbithole.gpu_composite` (settable with
`adb shell setprop`) as well.

## Milestones

1. GPU presenter for scroll, fixed/sticky layers and transform/opacity
   animation layers, desktop first, then Android; measurement harness;
   pixel comparison with the software path.
2. Damage-based tile uploads, video planes as textures, chrome caching.
3. Metal backend on macOS; default on where it is measured to be better.

## Measurements

See the "Status" section below; numbers are filled in from recorded runs
only, with date, machine and conditions.

## Status

Not measured yet.
