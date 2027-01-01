# Diagnostics and measurement switches

These switches are for developers and for measurement. On desktop each one
is an environment variable that is off unless set when the process starts.
On Android an installed app cannot receive environment variables, so ten of
them are system properties instead (below); `setprop debug.*` needs USB
debugging (`adb shell`), so a normal install cannot set them. Network
recording and replay (`RH_NET_RECORD`, `RH_NET_REPLAY`) are environment-only
and no property reaches them. A switch that is off costs one cached read at
start-up, or one read of a `OnceLock`/thread-local value, and no allocation
on a hot path. The performance overlay is the one user-facing exception and
is a Settings switch, see below.

None of them logs URLs, hosts, page text or form data, except
`RH_NET_RECORD`, which stores responses by design.

| Variable | What it does | Cost |
|---|---|---|
| `RH_MEM_LOG` | Memory lines on stderr (desktop): process numbers, heap census when a memory report is requested, the overlay sampler's read-time line every 10 s while the overlay is on. Android: `debug.rabbithole.census` and `debug.rabbithole.perfstats`. | A check per line; the census walks the script heap when requested. |
| `RH_MEDIA_STATS` | Per-second media statistics (poll loop, frames) on stderr. Android: `debug.rabbithole.mediastats`. Renderers started by the browser get the browser's value. | Counters are touched only when on. |
| `RH_NET_RECORD=<dir>` | Stores every network exchange in `<dir>`: status, reason, response headers and the decoded response body, one file per method and URL. `Set-Cookie` headers are dropped; request headers and request bodies are not stored. The directory and files are private to the user on Unix. | One `OnceLock` read per exchange when off; the response is copied once when on. |
| `RH_NET_REPLAY=<dir>` | Serves only from such a directory and never opens a connection; a miss is a network error. | One `OnceLock` read per exchange when off. |
| `RH_ALLOC_SAMPLE=<bytes>` | Samples live allocations by call site about every `<bytes>`; dumped with the agent `debug memory` tool (`RH_ALLOC_SAMPLE_OUT` names the file). Needs a build with the `alloc-sample` feature of `rabbithole-js` and frame pointers; without the feature the hooks compile away. | None without the feature. |
| `RH_FLUSH_STRESS` | Tests only: after every collection, flush the code of every idle closure. | A thread-local read per collection. |
| `RH_NO_FLUSH`, `RH_KEEP_AST`, `RH_EAGER_COMPILE` | Turn off the release of cold compiled code, keep the syntax trees of fully parsed functions in lazy stubs (see `RH_KEEP_LAZY_TREE` for functions whose body was skipped), compile every nested function at once. For before/after runs. | One thread-local read where used. |
| `RH_GC_STRESS=1` / `inc`, `RH_NO_GC` | Collect at every safe point (whole, or a few incremental units), or never collect automatically. | Read once per realm. |
| `RH_GC_SCAN=0` | Only in builds with the feature `gc-detector` of `rabbithole-js`: leave the native stack out of the roots of a cycle that starts while something runs (see `conservative.rs`). With the stack a value held only by native code is kept, so a missing root does not show. | Read once per realm. |
| `RH_GC_QUARANTINE=<n>` / `all`, `RH_GC_REPORT=<file>` | Only in builds with the feature `gc-detector` of `rabbithole-js`: hold back the numbers of the last `<n>` freed objects (or of all) and report every reference to one, with the place where the collection that freed it started, in `<file>` (the first lines on stderr without it). Needs symbols in the build for the names of the places. | None without the feature. |
| `RH_KEEP_LAZY_TREE=1`, `RH_NO_PACED_COMPACT` | Keep the syntax tree of lazily compiled functions whose body was skipped (dropped by default); turn off the compaction pass after paced collections. See [script heap memory](js-memory.md). | One thread-local read where used. |
| `RH_EMBED_ANIM_FPS` | Animation rate of untouched cross-origin embedded frames: default 30, a number of at least 1 replaces it, `0` or `off` removes the cap. Android: `debug.rabbithole.embedfps` (adb only). | `OnceLock`. |
| `RH_NO_IMAGE_FAST`, `RH_NO_SCALE_ANIM_QUALITY` | Image downscaling in two passes off; the quicker sampling while an image's size is animating (with the exact repaint after it settles) off. For comparison runs. | `OnceLock`. |
| `RH_NO_IMAGE_DEFER`, `RH_NO_IMAGE_DROP` | Engine image deferral and far-pixel dropping off (see [image memory](image-memory.md)). | `OnceLock`. |
| `RH_PAINT_PROF=1` / `2` | Numbers-only split of each paint's cost on stderr. | `OnceLock`; timers only when on. |
| `RH_NO_DAMAGE_LAYER_REUSE`, `RH_NO_SKIP_SEND`, `RH_NO_FIXED_SCROLL_REUSE`, `RH_NO_ANIM_THROTTLE`, `RH_NO_OPAQUE_LAYER` | Turn individual painting shortcuts off for comparison runs. `RH_NO_ANIM_THROTTLE` can also be set at build time. | `OnceLock`. |
| `RH_BG_THROTTLE=0` (Android: `debug.rabbithole.bgthrottle=0`) | Turn background-tab throttling off. By default a tab that is not shown reports `document.hidden`, fires `visibilitychange`, gets no animation frames, CSS animation steps or paints, runs timers in one-second batches (long timer chains once a minute after five minutes hidden), and keeps its normal pace while it plays audible media or holds a WebSocket. | `OnceLock`, read once per content thread. |
| `RH_AUTOPLAY=1` | Video may start without a tap (headless runs, tests). | One environment read per play attempt. |
| `RH_BENCH_SCALE`, `RH_BENCH_SCROLL` | Scale and scroll window of the built-in scroll benchmark. | Only in the benchmark. |
| `RH_BENCH_BLOCKER` | Turn the ad blocker on in the built-in benchmark; without it pages load as in a new profile. | Only in the benchmark. |

## Performance overlay

Settings, "Performance overlay" (off by default) draws the memory, CPU and
frame rate of the browser and each renderer over the page. The sampler thread
exists only while the switch is on and the app is in the foreground; each
process answers over its own channel. See [multiprocess](multiprocess.md).

## Agent memory report

The agent tool `debug memory` returns per-tab and shared memory as JSON: heap
sizes, object table length, caches and the rule index. See
[script heap memory](js-memory.md).

## Android system properties

Set with `adb shell setprop <name> <value>`; read once per process. All are
adb-only and affect logging or comparison runs, not normal use.

| Property | Effect |
|---|---|
| `debug.rabbithole.perfstats` = 1 | Numbers-only timing line while the performance overlay is on. |
| `debug.rabbithole.mediastats` = 1 | Per-second media statistics (also in isolated renderers, through the browser). |
| `debug.rabbithole.census` = 1 | Heap census when a memory report is requested. |
| `debug.rabbithole.jspool` = 0 | System allocator instead of the size-class allocator, for comparison. |
| `debug.rabbithole.mse_mb` | Overrides the Media Source buffer budget (MB). |
| `debug.rabbithole.gctrace` = 1 | Collector trace lines. |
| `debug.rabbithole.presentsync` = 1 | Present on the draw thread, for comparison. |
| `debug.rabbithole.scrollstats` = 1 | Scroll measurements. |
| `debug.rabbithole.jslog` = 1 | Page console messages and fetch failures in logcat. |
| `debug.rabbithole.mediafast` = 0 | Video fast paths off, for comparison. |

## `debug.rabbithole.release` (Android, adb only)

`adb shell setprop debug.rabbithole.release <value>` makes the running app run
its memory-pressure path once (`App::release_memory`: background tabs are
discarded, the active tab drops its caches, and far embedded frames that
qualify are released, see [multiprocess.md](multiprocess.md#frames-far-from-the-viewport)).
It fires each time the property changes to a new non-empty value, so use `1`,
then `2`, and so on. The first reading after the app starts only records the
current value. The property is read at most once a second. There is no intent
extra or other way to trigger it. It exists because `am send-trim-memory`
cannot raise the trim level of a foreground app. The app logs
`rh-mem debug release requested (debug.rabbithole.release)` and, for each frame
released, `isolation embedded evicted id=... reason=pressure`.
