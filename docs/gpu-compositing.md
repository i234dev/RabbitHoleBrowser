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
- Context lost or a GL error at present (`GL_CONTEXT_LOST`,
  `GL_OUT_OF_MEMORY`, a failed swap or make-current): drop the GPU
  presenter, recreate the `softbuffer` surface, tell the content threads
  that the compositor is gone (`ToContent::Compositor(false)`; they go back
  to painting animations and scroll-dependent pages in software). A new
  presenter starts with empty caches (tiles, layers, chrome are uploaded
  again); `Compositor::invalidate` also forgets every cached texture when a
  present fails.
- Retries: every failure (init or runtime) counts. The GPU is tried again
  at the next `resumed` (Android) at most twice (`gpu::MAX_RETRIES`); after
  that the session stays on software.
- Teardown order (`GlBackend::drop`): make the context current, delete the
  GL objects, make it not current, destroy the EGL window surface, then the
  context. glutin 0.32 only calls `eglDestroyContext` / `eglDestroySurface`
  when its handles drop, and EGL defers both while the context is still
  current, so without an explicit release the window surface stayed
  attached to the native window. A lost context is not touched.
- Debug hook: `RH_GPU_FAIL` (desktop) or the property
  `debug.rabbithole.gpu_fail` (Android), read at every present and at
  presenter creation: `init` (creation fails), `swap` (the swap fails),
  `ctx` (the context is released and the present fails, as a lost
  context).
- When a visible video plane cannot reproduce the software pixels in a
  separate opaque texture, `Frame::present` composites the page area on
  the CPU and the presenter uploads that area as one texture. See "Video
  planes" below.
- Multiprocess: `Compositor(bool)` is an ordinary `ToContent` message
  (codec tag 40): it is forwarded to renderer processes like the others,
  and every new content (new tab, restarted renderer) gets `Compositor(true)`
  from `spawn_content` while a presenter is active.

### Android

GLES 3.0 through EGL (`glutin`). The EGL surface follows the native window
lifecycle: `suspended` drops the presenter (surface released before the
window goes), `resumed` creates a new context and surface and uploads
everything again, unless the retry limit was reached. The status bar and
keyboard insets are a viewport offset; the viewport follows the window size
at every frame. Since an APK cannot read an environment variable set by the
user, Android reads the system properties
`debug.rabbithole.gpu_composite` and `debug.rabbithole.gpu_fail` (settable
with `adb shell setprop`). A destroyed native window reports a negative error code as its size
(`-19` as `u32` right after the screen comes back); `redraw` ignores sizes
above 32768 px, because the software surface refused them but the GPU path
painted canvases of that size and panicked.

Checked on a Samsung S8 (Android 9, Mali-G71, 2026-12-11) with local test
pages: screen off/on x3, Home and return x3, app switcher, rotation
portrait/landscape/portrait, soft keyboard in the URL bar, Back with the
menu open, and each forced failure (`init`, `swap`, `ctx`): same process
throughout, pages drawn correctly, three failures end the GPU for the
session. Not covered: a real (not forced) context loss, other devices.

## Texture strategies (gpu-066)

On Mali (S8 Mali-G71, A50 Mali-G72) texture binding changes cost more than
the pixels, so the way pixels reach the GPU is selectable at run time. The
choice is read once: `RH_GPU_TEXTURES=tiles|big|array`, `RH_GPU_ATLAS=0|1`,
`RH_GPU_UPLOAD=direct|pbo`; on Android the system properties
`debug.rabbithole.gpu_textures`, `debug.rabbithole.gpu_atlas` and
`debug.rabbithole.gpu_upload` (set with `setprop`, then restart the app).
Unknown values keep the default. The parsing and the pure planning
(row-run diffing, array slice size, atlas packing, mean/p95) live in
`gpu/plan.rs` with unit tests; `gpu/config.rs` reads the variables.

- `tiles`: the 512 x 512 tile path of gpu-065, one texture, bind and draw per
  visible tile. A new canvas of the same size is compared tile by tile and
  only the changed tiles are uploaded whole.
- `big`: one texture per canvas, as large as `GL_MAX_TEXTURE_SIZE` allows
  (capped at 16384); a larger canvas is cut into slices of that size. A new
  canvas of the same size is compared row by row inside each slice and only
  the runs of changed rows (runs closer than 8 rows are joined) are sent with
  `glTexSubImage2D`. One draw per visible slice, normally one.
- `array`: one `GL_TEXTURE_2D_ARRAY` (GLES 3.0 / GL 3.3) with one layer per
  512 px slice (slices grow if the canvas needs more than
  `GL_MAX_ARRAY_TEXTURE_LAYERS` layers); one bind, one draw per visible
  slice with the layer as a uniform (no instancing). Same row-run updates as
  `big`. A second shader program samples `sampler2DArray`.
- Atlas (`RH_GPU_ATLAS=1`, independent of the canvas strategy): layer bands of
  at most 2048 px wide, 512 px tall and 1 Mpx are packed into shared
  2048 x 2048 textures (shelf packer with deallocation, `plan::AtlasPacker`);
  bigger bands keep their own texture. A layer that disappears gives its
  rectangle back; a page that becomes empty is deleted when another exists.
- Quads carry a source rectangle (`Quad::src`) and a layer; the fragment
  shader clamps the coordinate half a texel inside that rectangle, which is
  `CLAMP_TO_EDGE` for a sub-rectangle, so bilinear layers do not bleed into
  their neighbours. Filtering comes from two sampler objects (nearest,
  linear) because one atlas texture serves both kinds of layer. The backend
  also skips redundant texture binds.
- `RH_GPU_UPLOAD=pbo`: uploads go through a pixel unpack buffer that is
  re-specified (orphaned) at each upload, two buffers in turn. `direct` is
  `glTexSubImage` from client memory.

Instrumentation: with `RH_GPU_TRACE=1` (property `debug.rabbithole.gpu_trace`)
the compositor logs once a second `rh_gpu trace compose: <config> frames=N
compose_ms=mean/p95 upload_ms=mean/p95(max) bytes=mean/p95 binds=mean/p95
draws=mean/p95 swap_ms=mean/p95`. `compose` is `render()` from its start until
just before `present` (CPU time, includes the uploads); `upload` is the time
spent inside the upload calls; `binds` counts the `glBindTexture` calls made
by draws (a texture that is already bound is not bound again) and `draws`
every draw call including fills; `swap` is `present()`.

The window's `rh-mem video` summary uses the media performance counters on
successful GPU submissions. Its `compose` time includes CPU chrome painting
and overlay alpha recovery as well as compositor uploads and draw calls.
`present` measures the backend present call separately. `players shown`
counts pictures the players put on their outputs. GPU video runs from the
preceding test APK lack this window summary.

Correctness: `composite-bench --selftest` compares the compositor with
`Frame::present` for every combination (3 strategies, atlas off, on, and on with
pixel buffers) both with the real texture limit and with the limit forced to
512 px (canvas slices, atlas pages of 512), on frames with fixed, sticky and
scrolling layers, layer properties, a canvas whose rows changed between
frames, a changed layer set and an overlay. Unit tests with a recording
backend (`gpu/tests.rs`) check draw/bind counts, row-run uploads, slicing
below the texture limit, array layer sizing, atlas sharing and reuse.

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
  moves it by whole pixels onto the scratch canvas. Scaled pictures,
  rounded clips and foreground ink can use this path when the video writes
  the whole visible texture. The scratch canvas is uploaded and drawn opaque.
- Upload only on change: a new picture (the decoder's serial plus the
  player for local videos, the shared memory of the picture for videos of
  renderer processes), a different plane (`same_as`: geometry and the same
  or equal captured pixels and foreground), different picture dimensions,
  page area, scroll, scale or visible device-pixel rectangle. A window
  resize keeps the texture only when the clipped rectangle stays the same.
  Videos in iframes are ordinary planes (`VideoPlane::in_frame`).
- The picture of a frame at another scroll is not touched; textures of
  videos that left the frame, or of a frame without video, are deleted.
- Falls back to `soft_page` for the whole page area when a visible plane
  has a backdrop or group filter, uses fractional picture geometry, has
  an unaligned captured clip or foreground, or leaves part of its visible
  rectangle unwritten. Counted in `video_soft_fallbacks`.
- `Frame::present` timing semantics are kept: the picture's `FrameTiming`
  is returned with "layer", so the video stats keep working. The wake path
  (`FromContent::VideoReady`) redraws the page only (`request_page_redraw`),
  so the GPU path reuses the painted chrome and does not run `recover_alpha`
  again, unless the stats overlay (Ctrl+Shift+U) is open.
- Counters: `video_uploads`, `video_bytes` (also in `bytes`) and
  `video_soft_fallbacks` in the compositor stats, in the
  `composite-bench` JSON and in the `RH_GPU_TRACE` line
  (`trace video: videos=.. uploads=.. bytes=.. soft_fallbacks=..`, at most
  once a second). `trace video-fallback: reason=...` logs the first visible
  plane that required software, with its device destination and clip.
- Limits: a plane whose picture the software refuses (invalid size, a
  failed `composite`) draws nothing, like the software path.
- The recording backend tests check texture reuse and invalidation,
  including window clipping and picture dimensions. The GL selftest
  requires zero channel difference against `Frame::present` for video
  examples including overlapping planes, resized windows, insets,
  foreground, chrome overlays and software fallbacks. Run it on macOS
  with `composite-bench --selftest`.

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
