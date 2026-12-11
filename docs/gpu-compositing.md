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
- Frames with a video plane that reads what is under it (a
  `backdrop-filter` box or a group `filter` over the video) are composited
  by `Frame::present` on the CPU for the page area, and that area is
  uploaded as one texture (see "Video planes" below). Every other video is
  a texture of its own.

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

## Implementation notes (milestone 1, presenter)

Code: `app/src/gui/gpu/` (`plan.rs` pure planning, `backend.rs` the backend
interface, `gl.rs` the `glow` backend, `context.rs` the `glutin`
contexts, `compositor.rs`, `overlay.rs`), window integration in
`app/src/gui/mod.rs` and `render.rs`, harness in
`app/src/gui/composite_bench.rs`.

- Flag: `RH_GPU_COMPOSITE=1`, read once; on Android also the system
  property `debug.rabbithole.gpu_composite` (`adb shell setprop`). Off: no
  GL code runs and `softbuffer` is used as before.
- Versions: `glutin` 0.32 (CGL on macOS without features, EGL on Android,
  default features elsewhere), `glow` 0.16. GLSL header chosen from the
  created context: `300 es`, `330 core`, `410 core` (macOS 4.1).
- Textures are uploaded as RGBA bytes of the `u32` ARGB values and
  swizzled in the shader. The canvas is drawn opaque, layers and overlays
  premultiplied (`ONE, ONE_MINUS_SRC_ALPHA`). Whole-pixel placements use
  nearest filtering, so they are as exact as the software path; layers with
  a non-pixel transform use bilinear filtering.
- Canvas tiles are cached by the canvas `Arc` (a new canvas re-uploads
  all its tiles, reusing the textures when the size is the same); layer
  bands by the layer `Arc`.
- `LayerProps::transform` is applied to the layer's own pixel coordinates
  (`x' = a x + c y + e`, `y' = b x + d y + f`), and the result is placed at
  `PageLayer::position`. The matrix therefore does not depend on the
  scroll.
- Chrome and overlays: the window canvas is still painted by the CPU, with
  the page area black; the overlay drawing (scrollbar, bars, devtools,
  toasts, stats, popups) runs a second time clipped to the page area over
  white, and `recover_alpha` turns the two into premultiplied ARGB inside
  the page area. Cost per frame in GPU mode: one page-area fill, one
  clipped overlay pass and one scan of the area; the window rows that
  changed since the last upload are uploaded.
- Frames with a video plane that needs the CPU page (see "Video planes")
  are composited by `Frame::present` into a scratch canvas and the page
  area is uploaded as one texture.
- Failure: GL init errors fall back to `softbuffer` (logged once as
  `rh_gpu ...`); an out-of-memory or lost context, or a failed swap, drops
  the presenter, recreates the `softbuffer` surface and sends
  `Compositor(false)`.
- `rabbithole composite-bench <URL> [--gpu] [--seconds N] [--check-every N] [--anim]`
  measures the presenters headlessly (offscreen GL); it does not include
  the CPU chrome painting, which is the same canvas in both modes.

## Video planes

Code: `app/src/gui/gpu/video.rs`, a hook in `Compositor::page`,
`VideoLayer::picture` in `content/frame.rs`, `VideoPlane::composite_shifted`
and `VideoPlane::same_as` in `crates/layout/src/paint.rs`.

Software reference: `Frame::present` draws the canvas, then the layers, then
each video with `VideoPlane::composite`, and only when the shown scroll and
scale equal the frame's own. The GPU path reproduces that order and that
condition: videos are drawn after the layers (above fixed layers) and not at
all while the page is scrolled away from the frame's scroll.

- Each `VideoLayer` of the frame (by position in `Frame::video`) has a slot:
  one texture the size of the visible video (`device_clip` moved into the
  area, intersected with the area and the window) and the scratch canvas it
  is composited in.
- The same CPU code produces the pixels: `composite_shifted` computes the
  geometry in the area's coordinates exactly as `composite` does and then
  moves it by whole pixels onto the scratch canvas, so scaling, fractional
  edges, rounded clips and the foreground (ink painted over the video) are
  the software result. The scratch canvas is uploaded and drawn opaque.
- Upload only on change: a new picture (the decoder's serial plus the
  player for local videos, the shared memory of the picture for videos of
  renderer processes), a different plane (`same_as`: geometry and the same
  or equal captured pixels and foreground), a different area, scroll or
  scale, or no texture yet. Otherwise the cached texture is drawn again.
  Videos in iframes are ordinary planes (`VideoPlane::in_frame`).
- The picture of a frame at another scroll is not touched; textures of
  videos that left the frame, or of a frame without video, are deleted.
- Falls back to `soft_page` for the whole page area when a plane reads the
  destination: `backdrops()` non-empty (a `backdrop-filter` box over the
  video) or `group_filter()` set. Counted in `video_soft_fallbacks`.
- `Frame::present` timing semantics are kept: the picture's `FrameTiming`
  is returned with "layer", so the video stats keep working. The wake path
  (`FromContent::VideoReady`) redraws the page only (`request_page_redraw`),
  so the GPU path reuses the painted chrome and does not run `recover_alpha`
  again, unless the stats overlay (Ctrl+Shift+U) is open.
- Counters: `video_uploads`, `video_bytes` (also in `bytes`) and
  `video_soft_fallbacks` in the compositor stats, in the
  `composite-bench` JSON and in the `RH_GPU_TRACE` line
  (`trace video: videos=.. uploads=.. bytes=.. soft_fallbacks=..`, at most
  once a second).
- Limits: a plane whose picture the software refuses (invalid size, a
  failed `composite`) draws nothing, like the software path. Pixels of the
  visible rectangle that the plane neither covers nor lists in its captured
  edges would be black instead of the page canvas (planes built by the
  rasterizer list them).
- Tests: `gpu/tests.rs` (recording backend: an unchanged picture uploads
  nothing, a new one uploads only its video, textures are deleted, the
  backdrop plane takes the CPU page) and `selftest.rs` (GL readback against
  `Frame::present`, maximum channel difference 0, for a plain, scaled,
  fractional-edge, rounded, foreground, partly outside, two-video, iframe,
  scrolled and backdrop plane). The GL readback runs through
  `composite-bench --selftest` on macOS.

## Status

Presenter, harness and tests are implemented; nothing is enabled by default.

Measurements (`composite-bench`, offscreen GL, 3 runs of 15 s each, Apple
M5, macOS OpenGL 4.1 over Metal, `ci` profile build, 1200x800 window, page
area 1200x680, 2026-12-09; raw output in the worker's `w1-bench.txt`). The
content thread of this commit does not yet use `Compositor(true)`
(no scroll-independent canvas, no `LayerProps`), so these numbers are the
presenter alone with today's frames:

| page | mode | UI frame median / p95 | UI-thread CPU median | process CPU in 15 s |
|---|---|---|---|---|
| scroll-fixed (fixed + sticky) | software | 1.9 / 2.1 ms | 1.9 ms | 5.4 s |
| scroll-fixed | GPU | 9.5 / 10.7 ms | 8.2 ms | 10.7-11.9 s |
| scroll-plain | software | 1.1 / 1.2 ms | 1.1 ms | 0.92-0.94 s |
| scroll-plain | GPU | 1.6 / 7.9 ms | 0.74 ms | 1.24-1.28 s |
| anim-transform (no scroll) | software | 1.1 / 1.3 ms | 1.1 ms | 6.1-6.2 s |
| anim-transform | GPU | 6.0 / 6.9 ms | 4.9 ms | 8.3-8.4 s |

Reading: while the content thread sends a new frame at every UI frame
(fixed/sticky pages, animations), the GPU path uploads a whole new canvas
each time and is slower than the software copy. It only pays off on frames
that are reused (scroll-plain: lower UI-thread CPU, wall time includes
`glFinish`). The gain is expected from the content-thread work (scroll
independent canvas, layer props). Pixel comparison with `Frame::present`
on the GPU runs (every 30 frames): maximum channel difference 0, 0.0000%
of pixels differing by more than 2. `composite-bench --selftest` (fixed,
sticky and scrolling layers, layer props, overlay alpha) passes on the same
machine. A window was not tried over ssh.
