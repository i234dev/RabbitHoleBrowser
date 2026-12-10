# Android scrolling: scroll-066 (10 December 2026)

Measurements of touch scrolling on two Android phones before and after the
scroll-066 changes. This is a single run per cell with no repetition. The
numbers are indicative (about ±20 %); network pages vary between runs.

## Builds

| | Revision | APK SHA-256 |
|---|---|---|
| Before | 0.2.65 (`b926a44f`) plus the scroll statistics only (no behaviour change) | `0b16720c78395aa3f39cd99d37a7b3b6b07d4bb189fea09d62ee0b5ad0a09f79` (the synthetic-page rows used an earlier build of the same counters, `2eafa277…d516`) |
| After | scroll-066 `4635a20d` | `b217926cc20f1d1ddfb5558a3dcd22f62f67d7cb59ffc00b3e59b7e2cecf865f` |

## Conditions

- **Phones:** Samsung A50 (Exynos 9610, Android 11, 1080x2340) and Samsung S8 (Snapdragon 835, Android 9, 1080x2220).
- **Phone state:** 110-170 idle tabs open on each phone.
- **Synthetic pages:** an image feed with a sticky header and a fixed bottom bar, the same feed without fixed elements, and a feed of custom elements with shadow roots. All are served from the local machine over `adb reverse`.
- **Real sites:** the reddit.com front page, and an image and video site with embedded posts. The second site is not named here.
- **Scenario,** driven by `adb shell input swipe`:
  - slow: 10 drags of 1000 px over 600 ms;
  - fling: 10 swipes of 1200 px over 120 ms;
  - back: 10 flings up.
- **Statistics:** recorded with `debug.rabbithole.scrollstats=1`, one `rh-scroll` logcat line per second.

## Terms

- **UI redraw:** milliseconds per frame on the UI thread.
- **Checkerboard:** redraws where the viewport reached past the painted canvas.
- **Latency:** time from a scroll message to the first content frame painted for it.
- **Paint:** time the content thread spends per paint.

## Results

### Samsung A50

| Page | Phase | UI fps, before → after | UI redraw mean, ms | Paints full/partial, before → after | Scroll-to-frame mean, ms |
|---|---|---|---|---|---|
| Feed, sticky + fixed | slow | 4.7 → 40.9 | 51.9 → 17.0 | 26/17 → 2/21 | 769 → 705 |
| Feed, sticky + fixed | fling | 5.0 → 29.6 | 52.9 → 20.5 | 23/0 → 6/40 | 765 → 453 |
| Feed, no fixed elements | slow | 6.7 → 27.3 | 49.2 → 14.9 | 5/11 → 4/24 | 692 → 686 |
| Shadow-root feed | slow | 4.1 → 18.3 | 53.7 → 20.0 | 30/0 → 8/638 | 789 → 192 |
| Shadow-root feed | fling | 3.9 → 25.1 | 64.9 → 28.6 | 18/0 → 18/110 | 815 → 536 |
| Image and video site | slow | 5.9 → 11.6 | 54.8 → 43.8 | 19/0 → 11/658 | 1504 → 1030 |
| Image and video site | fling | 2.7 → 4.2 | 67.6 → 46.9 | 9/0 → 10/12 | 2282 → 1453 |

On the image and video site, a full paint took 885-1170 ms before. Of that time:

- the base raster took 674-677 ms;
- child frames took 172-501 ms.

In the slow phase after the change, a partial paint takes 28 ms.

### Samsung S8

| Page | Phase | Checkerboard frames / worst missing px, before → after | Scroll-to-frame mean, ms |
|---|---|---|---|
| Feed, sticky + fixed | slow | 197 / 549 → 0 / 0 | 637 → 496 |
| Feed, sticky + fixed | fling | 423 / 4648 → 228 / 2470 | 653 → 470 |
| Feed, sticky + fixed | back | 424 / 5390 → 149 / 1552 | 641 → 205 |
| Shadow-root feed | slow | 299 / 551 → 8 / 111 | 686 → 74 |
| Image and video site | slow | 575 / 1946 → 69 / 407 | 1203 → 571 |

## What changed

- **Pixel reuse with fixed or sticky content.** A page with a fixed or sticky element used to re-raster its whole canvas, about two viewports, at every scroll step.
  - It now shifts the pixels and paints only the damage and the newly exposed rows, provided each fixed or sticky box has its own layer.
  - While the page scrolls, the overscan is placed 0.75 viewport ahead and 0.25 behind.
- **Android UI redraw.** The A50 spent 45-53 ms per redraw. Two things caused it:
  - a background fill with fractional edges over the whole page area;
  - the toolbar being drawn on every frame.
- **Images.** Large still images are reduced in the background to about 1.25 times their displayed size in device pixels.
- **Child frames and inline SVG.** Those far from the painted area wait until they come near.
- **Off-screen videos.** They no longer copy a frame on every media poll.
- **reddit's infinite scroll.** It stopped at the first "load more" because of a fetch body bug: a page that replaces `window.Response` could not read network bodies. That bug is fixed.

## Known limits

- **Fling gaps on the A50.** The UI now redraws faster than the content thread paints, so fast flings still reach unpainted rows. On the A50 synthetic feed in the fling phase, checkerboard went from 30 frames to 123, while fps went from 5.0 to 29.6.
- **Fling and back phases on the image and video site.** Paints there are still mostly full, at 459-604 ms per paint.
- **reddit.com.** These runs did not show a plain feed:
  - on the S8, the cookie-preference sheet covered the page;
  - on the A50, the "page is not responding" bar appeared while loading.

  Layer raster dominated, at 1.5-10 s per paint. This is still open.
- **Out-of-memory kill.** On the first after-run on the image and video site, Android killed the app for low memory on both phones (with 110 or more tabs open). The second run completed.

## Other checks

- **Speedometer 3.1.** MacBook Air M5, 14 paired rounds, JIT on, `shot` at 1280x900, `iterationCount=3`. The geomean was 73.57 ms for `b926a44f` and 73.86 ms for the scroll-066 engine at `3f1abb6c`, a ratio of 1.0040 (sd 0.0028). The later commits on the branch change only the app crate.
- **WPT.** Same Mac, WPT `831baf28`, `rh-wpt -j 4 --timeout 5000 --depth 1`, base and candidate run at the same time.
  - The run covered 12 directories (3,267 pages): embedded content, canvas, rendering, css-images, css-backgrounds, css-sizing, css-position, fetch/api, webgl, imagebitmap, svg/embedded and svg/painting.
  - Results: 38,954 / 46,250 for `b926a44f` and 38,956 / 46,252 for `4635a20d`.
  - The one subtest lost (`the-object-element/historical.html`) times out on both versions in three reruns. The three gained (`pixel-length-attributes.html`) are unstable on both versions.
