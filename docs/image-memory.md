# Image memory: loading and keeping pixels by position

Images are the largest part of a heavy page's memory and traffic. Almost no
site marks its images `loading="lazy"`, so the engine does it for them: an
image that is not on or near the screen is neither downloaded nor decoded, and
the decoded pixels of an image that has gone far away are dropped.

The browser loads offscreen images eagerly to avoid full repaints while
scrolling. It can still release the pixels of a removed element, since
scrolling cannot bring a disconnected node back into view. The command
line and the agent also use the position-based behavior below.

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
| `display:none` images | Fetched as in other browsers, unless `loading="lazy"`; a large one keeps only its encoded bytes and a placeholder until it is shown or a script reads it. |
| elements without a box | Loaded as before; their position is unknown. |
| hidden frame | Deferred. |
| `<picture>`, `srcset` | The same `<img>` element decides. |
| CSS backgrounds, masks, border images | Fetched when their box is within 1250 px (unchanged); the pre-layout fetch is limited to the first 8. |

Images that wait in a scroll container are looked at again each 250 px it
scrolls; those in a box that an animation moves (a transition, a CSS or script
animation, a scroll-driven one), some ten times a second and once more at its
end. With no image waiting nothing is looked at.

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

## Density variants

A source selected at different densities by `srcset` and CSS can have several
natural sizes. Each image keeps its dimensions and shares the decoded bytes
with other views of that decode. A resized raster gets its own pixels. The
page census counts each buffer once across the document, its CSS images
and its frames. Cache eviction removes the entire entry from the budget
and reports only the bytes whose last owner was the entry being evicted.

## Removing an image

When an `<img>` leaves the document, a large still that can be decoded
again releases its reference to the pixel buffer. This also applies if
the request finishes after removal. The page keeps the encoded bytes,
the natural dimensions and a weak reference to the decode. The cache and
other users of the same pixels retain their normal lifetimes. The page
memory report includes those retained sources in the image byte count
and reports their contribution separately as `detached_source_bytes`.

Reinserting the element restores the image before layout, including for
synchronous geometry reads. Reading its pixels into a canvas also works
after eviction. Both operations use the original bytes without another
request or load event. If only a density view disappeared, a full decode
in the cache can supply the pixels again. Reuse requires the same source
object because the same URL can now refer to different bytes. Elements
created off the tree as preloads and images pinned by script pixel reads
keep their current behavior.

## Releasing cached pixels under pressure

An explicit memory trim evicts unused images without the usual grace
period. The browser first clears its previous display list for damage
tracking, tile snapshots and retained layer runs. The next frame gets a
fresh paint. An ordinary tab switch can still reuse the cached layers.
The trim log records the time spent releasing the paint and image caches
in `image_trim_us`.

A completed background fetch holds a reference until the page receives
the notification. A batch that combines cache hits and downloads keeps
its hits alive while it waits for the remaining responses. This prevents
a trim from turning a successful decode into a broken image. Explicitly
clearing the cache still invalidates those entries.

On Android and Linux the cache also asks the kernel to discard
whole pages in RGBA buffers of at least 256 KiB immediately before
freeing them. This requires sole ownership of both the image and its
pixels. Tagged AArch64 pointers are left to the allocator. A live
density variant, canvas or page can still use the same decode. Routine budget eviction leaves the pages available for reuse
by the allocator. Cache byte counters describe allocations and cannot
predict how much resident memory the operating system will reclaim.

## Switches

- `RH_NO_IMAGE_DEFER=1`: no deferral or dropping by position. Up to 120
  images and 40 backgrounds are prefetched.
  `Loader::defer_offscreen_images` is the same switch for an `Engine`.
- `RH_NO_IMAGE_DROP=1`: keep decoded pixels even after removal.

## Downscaling

A smooth downscale of a modest ratio is drawn in two passes (a box filter
across, then down), with a fast path for opaque rows. While an image's drawn
size is changing (an animated width, height or `background-size`) it is
drawn with a quicker fixed-point bilinear sampler, and once the size has
stayed unchanged for 200 ms it is repainted at full quality. The rounded-clip
paths use the same samplers. `RH_NO_IMAGE_FAST` turns the two-pass
downscale off and `RH_NO_SCALE_ANIM_QUALITY` turns the animated-size mode off.

## Not done: scaled JPEG decoding

The JPEG decoder (`zune-jpeg`, behind the `image` crate) has no scaled IDCT
(1/2, 1/4, 1/8 decoding), so a large JPEG is still decoded in full (capped at
2048x2048) and then reduced to its display variant.
