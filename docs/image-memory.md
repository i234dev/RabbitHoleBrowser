# Image memory: loading and keeping pixels by position

Images are the largest part of a heavy page's memory and traffic. Almost no
site marks its images `loading="lazy"`, so the engine does it for them: an
image that is not on or near the screen is neither downloaded nor decoded, and
the decoded pixels of an image that has gone far away are dropped.

## Deferred loading

An `<img>` is *deferred* when its box is farther than
`max(1250 CSS px, 3 viewport heights)` from the visible area (or from the
scrollport of any scrolling ancestor, the rule used for lazy frames). The
element keeps its box (width/height attributes, CSS, aspect-ratio), so the
layout does not move when the image arrives. Scrolling moves the margin and
starts the fetch of the images that came inside it, the same pass that serves
`loading="lazy"` (`Engine::sync_lazy_images`, every 250 px of scrolling).

Compatibility follows the `loading="lazy"` semantics (and Chrome's automatic
lazy-load intervention):

| Case | Behaviour |
|---|---|
| window `load` | A deferred image does not delay it; the image's own `load` fires when it loads. |
| `img.complete` / `naturalWidth` | `false` / `0` until it loads. |
| `img.decode()` | Starts the load now (`ImageState::force_load`) and settles when it is done. |
| `loading="eager"` | Never deferred; setting it on a deferred image loads it. |
| `new Image()`, images outside the document | Never deferred. |
| `img.src = ...` from script | Deferred by position like any other image. |
| `display:none` images | Not fetched (unchanged): they have no box. |
| elements without a box | Loaded as before; their position is unknown. |
| hidden frame | Deferred. |
| `<picture>`, `srcset` | The same `<img>` element decides. |
| CSS backgrounds, masks, border images | Fetched when their box is within 1250 px (unchanged); the pre-layout fetch is limited to the first 8. |

Before the first layout nothing is known about positions, so the pre-layout
prefetch (used by the command line, not by the GUI worker or the agent, which
loads after the first layout) is limited to the first 16 images and 8
backgrounds of the document when deferral is on; the engine loads the rest by
position after layout.

A full-page or element screenshot needs the images it shows:
`Engine::load_images_for_capture` loads every image (or the ones inside a
rectangle) and the agent's `screenshot` tool and the command-line `--full`
capture call it before rendering.

A page that waits for every image's `load` event (for example to write
"done") finishes only after scrolling has brought each image near, exactly as
with `loading="lazy"` in Chrome. `tests/pages/image-deferral/onload.html`
shows it.

## Dropping far pixels

A still raster image of at least 512x512 pixels keeps its encoded bytes
(`ImageSource`). One that is more than `max(5 viewport heights, margin + 1000
px)` from the visible area shrinks to a 16-pixel placeholder (a display
variant, made on a background thread); its natural size and its layout box do
not change. It decodes again when it comes within the 3-viewport margin; between
3 and 5 viewports it stays as it is (hysteresis), so scrolling back and forth
does not make it flip. Images that are animated, painted by a fixed box, scaled
or filtered, or read by a script (canvas `drawImage`, `createImageBitmap`,
WebGL) keep their pixels.

## Switches

- `RH_NO_IMAGE_DEFER=1`: no deferral and no dropping (the old behaviour:
  everything loads, 120 images and 40 backgrounds are prefetched).
  `Loader::defer_offscreen_images` is the same switch for an `Engine`.
- `RH_NO_IMAGE_DROP=1`: defer, but keep decoded pixels.

## Not done: scaled JPEG decoding

The JPEG decoder (`zune-jpeg`, behind the `image` crate) has no scaled IDCT
(1/2, 1/4, 1/8 decoding), so a large JPEG is still decoded in full (capped at
2048x2048) and then reduced to its display variant.
