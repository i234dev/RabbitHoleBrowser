# Multiprocess architecture and sandboxing

The GUI on Linux, macOS and Windows x64 MSVC uses renderer processes by default in 0.2.68. Set `RH_MULTIPROCESS=0`
for thread mode, or `RH_MULTIPROCESS=1` to select processes explicitly. With
the variable unset, empty or invalid, the platform default applies. Other Windows
targets default to threads. Windows 0.2.67 used threads. Android always uses threads. The GUI start-up log and `about:version`
show the selected mode. `ui-session` reports the same selection, and
`ui-bench` reports the renderer PID and applied sandbox layers when available.
See [Milestones](#milestones) and the [process model](#process-model).

This document describes where RabbitHole is going, what each step changes in
the code, and what each step does not protect against. File paths are relative
to the repository root.

## Thread mode

- The UI (winit window, tab strip, omnibox, settings, history, bookmarks,
  downloads list, crash reports) runs on the main thread: `app/src/gui/mod.rs`.
- Every tab's engine runs on a content thread of its own
  (`app/src/gui/content/worker.rs`, started by `ContentHandle::spawn` in
  `app/src/gui/content/mod.rs`). The UI sends `ToContent` messages and receives
  `FromContent` messages through a `Sink` callback, including rasterized
  `Frame`s (`app/src/gui/content/frame.rs`).
- Navigation loads run on a `rabbithole-load` thread per navigation
  (`app/src/gui/loader.rs`), which also parses the document.
- Network, cookies, the HTTP cache, localStorage, IndexedDB, Cache Storage,
  downloads, the ad blocker and the JavaScript and WebAssembly JITs all live in
  the same process and are shared between tabs through `Arc`s handed out in
  `ContentConfig`.
- A Rust panic in a tab ends only that tab's thread (`rabbithole_js::panics::catch`
  in `worker::run`); the UI shows the crash page and starts a new thread
  (`App::restart_content`). A memory-safety bug (a JIT bug, an `unsafe` bug, a
  native decoder crash) kills the whole browser, and an exploited bug has the
  user's full privileges: every cookie, every file the user can read, the
  network.

The content-thread message seam is the natural process boundary: the protocol
is already asynchronous and owned-data, and the cross-window operations already
go through one trait (`WindowHost`, `crates/script/src/windows.rs`).

## Threat model

Attacker: a web page (or an ad or iframe inside it) that finds and exploits a
bug in the engine (parser, layout, JS VM, JIT, wasm, image or media decoder)
and runs arbitrary native code in the process that renders it.

Goals of the design, in order:

1. **Contain crashes.** A renderer crash (panic, segfault, abort, OOM kill)
   loses that renderer's tabs only; the browser shows a crash page with Reload
   and keeps running.
2. **Contain compromise to the OS.** A compromised renderer cannot read or
   write the user's files, open network connections of its own, start
   programs, or talk to other local services. (Milestone 2 onwards.)
3. **Contain compromise to its sites.** A compromised renderer cannot read
   cookies, storage or page contents of other sites. This needs site isolation
   (one site per renderer) **and** brokered network and storage with per-origin
   checks in the browser process; until both exist, goal 3 is not met.

Explicitly out of scope (for now):

- Bugs in the browser process itself (UI, IPC decoding, network stack in the
  browser): the browser process is trusted and unsandboxed. IPC decoding must
  therefore treat every byte from a renderer as hostile (bounded lengths, no
  panics on bad input, unknown tags rejected).
- Side channels (Spectre-style reads within a renderer, timing attacks across
  processes). Site isolation is the mitigation for cross-site reads; we do not
  promise more.
- Kernel and driver exploits from inside the sandbox. The seccomp filter
  reduces the kernel surface but is not a guarantee.
- Same-site attacks: two pages of the same site share a renderer by design.
- Malicious extensions (there are none) and local attackers with the user's
  account.
- The GPU path (ROADMAP phase 3) and WebGL run in the renderer as software
  today; a GPU process is a later step.

## Process model

### Browser process

The binary started by the user. It owns:

- the UI and window, input routing, the tab strip, about: pages;
- profile data: cookies (`cookies.txt`), history, bookmarks, session,
  settings, downloads list, crash reports;
- the network stack (milestone 2): `Fetcher`, connection pools, TLS, DNS,
  the HTTP cache, the ad blocker, CORS and cookie decisions;
- storage (milestone 2): localStorage, IndexedDB, Cache Storage, per origin;
- the browsing-context registry (`app/src/gui/browsing_context.rs`), which
  already enforces opener, group, name and origin rules;
- downloads and file pickers (writing files the user chose);
- permissions (notifications, clipboard writes) and the renderer pool.

### Renderer processes

The same executable started as `rabbithole --renderer` with an inherited IPC
socket. A renderer hosts one or more tabs' content workers (one
`worker::run` thread per tab, exactly as today) and everything that runs on
them: DOM, style, layout, paint, JS and wasm (with their JITs), Web Workers,
service-worker realms, media decoding, WebGL (software).

**Site isolation.** The renderer for a top-level document is chosen by its
*site key*: `scheme + "://" + registrable domain`, from
`rabbithole_net::url::site_of` (`crates/net/src/url.rs`). For example
`https://a.example.com/x` and `https://b.example.com/y` share
`https://example.com`; `http://example.com` is a different site from
`https://example.com`. Special cases:

- `about:`, `data:` and other opaque origins: their own renderer, except
  `about:blank` popups, which stay with their opener (same origin).
- Internal pages generated by the UI (`LoadHtml`): a dedicated "internal"
  renderer key, never shared with web content.
- `file:` URLs: one `file://` key (all local files share a renderer).
- IP addresses and `localhost`: the host itself.

`site_of` uses the Public Suffix List (ICANN and private sections), embedded
from `crates/net/data/public_suffix_list.dat` and parsed once on first use
(`crates/net/src/psl.rs`). Hosting domains such as `*.github.io` are therefore
separate sites, and the cookie jar rejects `Domain=` attributes that are public
suffixes. The data file is a snapshot: refresh it with
`python3 -B scripts/update-public-suffix-list.py` (downloads the list, converts
Unicode rules to punycode and records source and date in the file header). A
browser built from an old snapshot knows no newer suffixes; nothing updates the
list at runtime.

**Per-tab fallback.** `RH_PROCESS_MODEL=per-tab` gives every tab its own
renderer regardless of site, without cross-site navigation swaps. It is the
first step of milestone 1 and a debugging aid.

**Process swaps.** When a tab navigates to a different site, the browser
starts (or reuses) a renderer for the new site and moves the tab there, the
same way `App::restart_content` already replaces a content thread (new epoch,
messages from the old one ignored). Swap points:

- UI navigations (omnibox, bookmarks, history, back/forward to another
  document): `App::navigate_tab` and friends, before sending
  `ToContent::Navigate`.
- Page-initiated navigations already come back to the UI as
  `FromContent::Navigate`, which the UI routes; the swap happens there.
- Server redirects to another site: the browser sees the redirect before
  anything commits (the network is brokered) and moves the tab first, see
  "Redirects" below.
- Popups start in the opener's renderer. A first cross-site `window.open`
  can commit there and move to the target renderer only after the commit
  check. The popup and opener talk through the browser-side registry.

**Cross-site iframes.** In milestones 1 and 2 an iframe renders in its
parent's process, whatever its site (`crates/engine/src/frames.rs` builds the
child document in the same engine). A compromised renderer can therefore read
cross-site iframe content (and, with milestone 2, the network broker grants
the renderer the iframe's origin for requests it makes on the iframe's
behalf). This is the main remaining isolation gap; the fix is out-of-process
iframes (OOPIF), which need cross-process layout of the frame box, input
routing, and `postMessage` between frame trees. It is a later milestone.

**Process limit.** Each renderer costs memory (see [Measurements](#measurements)).
`RH_RENDERER_LIMIT` (default 12 on desktop, 4 on Android) caps the number of
renderers. Beyond it, a new site shares the renderer with the fewest live tabs
(never the internal-pages renderer); sharing is logged and visible in
`about:processes` (to be added). On Android the limit also drops when the
system reports memory pressure (`ToContent::TrimMemory` already exists): idle
background renderers are terminated and their tabs reloaded when shown.

### Process model: implemented now and planned

When renderer processes are enabled:

- **Selection.** `RH_PROCESS_MODEL=site` (the default) or
  `per-tab`, read once (`ipc::host::process_model`). The browser starts a
  tab's renderer for a key (`ContentConfig::site`): `site_key(url)` for
  `http`, `https` and `file` documents (all local files share `file://`),
  `internal:` for pages the UI generates (`about:`, `rabbithole:`, error
  pages), and `opaque:` (`data:`, `blob:`, unknown schemes) which gets a
  process of its own and is never shared. `ipc::host::start_tab` reuses the
  live process whose key matches. A tab started without a key (a popup whose
  opener is gone) also gets its own process. The pure decisions live in
  `app/src/gui/ipc/sites.rs` (keys, "does this navigation need another
  process", "does this commit sit on the wrong site") and in `host::choose`.
- **Several tabs per process.** A process lives while any of its tabs does.
  Closing one tab sends that tab's `Shutdown` only; the last tab closes the
  renderer as before (channel closed, killed after two seconds if it hangs).
  The renderer no longer exits by itself when its last tab ends (the browser
  may be about to add one); the browser closes the channel. A crash of the
  process (signal, protocol violation) sends `Crashed` to every tab in it
  and the process takes no new tab. A panic in one tab's thread only affects
  that tab (as in thread mode).
- **Hung tabs.** A tab that does not answer is replaced by the UI
  (`restart_content`, stop, swap) and its old handle dropped. When its process
  hosts other tabs the process is **not** killed: the tab is abandoned and
  its thread runs on, using CPU, until the process ends with its last tab,
  exactly as thread mode abandons a hung content thread. When it was the only
  tab, the process is killed after the grace period as before.
- **Popups.** A popup tab (`window.open`, reserved browsing context) starts in
  its opener's process. Its first cross-site navigation is not routed by the
  UI (the opener's renderer asks the registry), so it is caught by the commit
  check below.
- **Swaps.** Before a navigation is sent to a tab (`App::navigate_request`:
  omnibox, bookmarks, history, back and forward to another document, reload,
  session restore, links, forms, and page-initiated navigations that come back
  as `FromContent::Navigate`) the UI compares the target's key with the key the
  tab's renderer was started for. If they differ, the tab's content is
  replaced by a handle for the right key (`App::ensure_process`: new epoch,
  old handle dropped, active state re-sent, same browsing context, no error
  page) and then the request is sent, a POST body included. Same-site
  navigations keep the process and send no extra message. Pages the UI generates
  (`LoadHtml`) swap to `internal:`; the reader view swaps to its source's key.
  New tabs, restored tabs and woken discarded tabs are started for the key of
  the page they will show, so loading it needs no swap.
- **Redirects.** A top-level navigation's request reaches the browser as
  `NetStartNav { tab, epoch, .. }` (the load thread marks its first request;
  iframes, subresources and every other request are plain `NetStart`). The
  browser's redirect loop offers each hop to `RedirectHandoff`
  (`crates/net/src/fetch.rs`, `host/nav.rs`): when the target's site is not
  one the renderer's process hosts, the loop stops *before* requesting the
  target. The browser then (1) sends the tab's sink
  `FromContent::Navigate { request, push_history }` with the request the
  redirect rules give (301/302 after POST and 303: GET without body; 307/308:
  same method and body; the hop's referrer and referrer policy; the
  `Sec-Fetch-Site`/SameSite chain state; the Location's fragment), which the
  UI routes like any navigation (`navigate_request`: swap to the target's
  process, send the request) and (2) ends the renderer's fetch with an error
  the loader treats as a cancelled navigation (`loader::MOVED_MARKER`: no
  error page, no commit). `push_history` is the one of the navigation the
  browser sent the tab, so the redirect replaces the pending entry. The target
  is requested exactly once, by the new process, as a POST if the redirect
  said so; the old process never receives a document of the target's site.
  The browser only hands a redirect over when the request matches the last
  `ToContent::Navigate`/`ContextNavigate` it sent that tab and nothing was
  sent since (`stop`, another navigation, generated pages), so a stale load
  cannot override what the user did meanwhile; the renderer's `tab`/`epoch`
  only select a tab of its own process and the target comes from the browser's
  own redirect loop. Same-site redirects, iframe redirects (they render in the
  parent's process until OOPIF, so they never move the tab), redirects in a
  process that hosts the target (shared by the process limit) and the
  `per-tab` model are followed as before. Redirects followed inside the
  renderer's own code (service worker navigations answer from the worker, not
  the broker) are not intercepted.
  **Commit backstop (last resort).** When `FromContent::Committed` still
  carries a `http`, `https` or `file` URL of another site than the process was
  started for (and the process is not shared, and the commit is not a page the
  UI generated), the UI swaps and loads the committed URL again with a GET,
  with the same history behaviour; at most once per navigation. That costs one
  extra request and the page's scripts have already run in the wrong process.
  It now only catches what the browser cannot intercept (a service worker's
  answer, a script navigating a named window the UI did not route).
  **A navigation that sent a POST is never replayed by the backstop** (it would
  repeat the POST as a GET): its page stays in the process it committed in and
  the event is logged. This is an isolation hole for those paths, chosen over
  a repeated request; an error page would not undo that the scripts ran.
- **Navigation downloads.** For a top-level navigation the browser decides
  from the response head, with the loader's own predicate
  (`rabbithole_engine::is_download`: `Content-Disposition: attachment`, or a
  type the page cannot render), before any body is sent. A download goes to
  the download manager with the stream already open (`loader::spawn_save_stream`:
  same progress, pause/resume and ask-where events as other downloads), the
  renderer gets `loader::DOWNLOAD_TAKEN_MARKER` instead of a head, its load
  ends as a download ("Downloading ..."), and the server sees one request
  (a POST is not repeated). The renderer's fallback (`ToBrowser::Download`,
  which fetches the URL again) is only left for a response that did not come
  through the broker (a service worker's) and "Save link as" (`SaveUrl`), which
  is browser-initiated and requests once. A cross-site redirect to a download
  moves the tab first (the new process then gets the download); the tab then
  shows no document, as for any UI-routed cross-site navigation to a download.
- **Limit.** `RH_RENDERER_LIMIT` (default 12; 4 on Android, which has no
  renderer processes yet). When a new process would exceed it, the tab joins
  the live web process (not `internal:`, not an opaque one) with the fewest
  tabs, once-per-run log line, and that process is marked shared and keeps the
  set of keys it hosts: later tabs for those keys join it, tabs inside it
  navigating among them are not swapped, and redirects do not move tabs out
  of it.

Not implemented yet:

- Navigations answered by a service worker, and the rare path that reaches a
  commit on another site without a broker redirect, are only caught after the
  commit (the backstop above, one extra request, never for a POST).
- `about:processes`, memory-pressure based limits, terminating idle
  background renderers (Android).
- Moving back-forward history entries between processes keeps working through
  swaps, but scroll and form state of the left document are lost, as for any
  reload.
- Out-of-process iframes: a later milestone. The network broker and the
  sandbox exist (see their sections).
- The shared-process fallback weakens isolation by design when more than the
  limit's worth of sites are open.
- `ui-session` drives the real `App` headlessly, including cross-site swaps
  and popups. Its session checks do not exercise a native window and compositor.
  Use `wheel X Y DX DY` for a pixel wheel event at viewport coordinates X and
  Y. All four values are in CSS pixels. Positive deltas scroll right and down.
  An immediate `shot NAME` captures the browser before processing more renderer
  messages. Use `wait` and another `shot` to compare with the next painted frame.

### Utility processes (later)

- A GPU process when ROADMAP phase 3 lands (compositing and WebGL on the GPU).
- A dedicated audio/media process: today the audio device is opened by the
  browser, one output per renderer (see [Video and audio](#video-and-audio-across-processes)).
  A separate process (or a shared-memory ring instead of messages) is a later option.

## IPC

### Transport

| Platform | Channel | Handle passing |
|---|---|---|
| Linux | `socketpair(AF_UNIX, SOCK_STREAM)`, child end as fd 3 | `SCM_RIGHTS` |
| macOS | `socketpair(AF_UNIX, SOCK_STREAM)`, child end as fd 3 | `SCM_RIGHTS` |
| Windows (experimental) | local duplex named pipe, client handle inherited | `DuplicateHandle` into the child only |
| Android (later) | bound service; `ParcelFileDescriptor` of a socketpair passed over Binder once, then the same stream protocol | `SCM_RIGHTS` on the socket |

One channel per renderer process. The browser keeps a writer thread (draining
an mpsc queue) and a reader thread per renderer. Messages are framed as
`u32 length + u8 kind + payload`, with a 64 MiB ceiling for control messages.
On Windows the header adds a u64 for a child-local handle, zero when absent.
The browser rejects any inbound handle. macOS uses a separate message kind
with pixel fragments limited to 64 KiB. On Unix the child is started with `std::process::Command` on
`std::env::current_exe()`, argument `--renderer`, with the socket duplicated to
fd 3 in `pre_exec`; on Linux `PR_SET_PDEATHSIG(SIGKILL)` makes it die with the
browser, and on every platform a renderer exits when its socket reaches EOF.

### Serialization

A small hand-written binary codec (`app/src/gui/ipc/wire.rs`): little-endian
integers, length-prefixed strings and byte vectors, tagged enums, explicit
`Encode`/`Decode` impls for every type carried by `ToContent`, `FromContent`
and the envelope. No new dependency: serde is not derived anywhere in the
engine crates today, and a codec under our control makes the "every byte is
hostile" rule easy to audit (every length is checked against the remaining
input and a cap; decoding never panics). A round-trip test covers every
message variant, and the match in the encoder is exhaustive so a new variant
cannot be added without a codec.

Types that are not plain data today and how they cross:

- `Request.redirect_check` (a closure, set only by script `fetch()` in
  `crates/script/src/node.rs`): never crosses in milestone 1 (only
  navigations cross, which never carry one); in milestone 2 the browser asks
  the renderer at each redirect (a synchronous callback over IPC).
- `&'static str` fields (`Loading`, `Hover.cursor`, `MemReport`): mapped to
  known values on decode (unknown → a default).
- `Favicon(Arc<Image>)`: rasterized to RGBA.
- `DownloadEvent::Ask { reply }` and `Started { control }`: downloads run in
  the browser process (below), so these never cross.
- `Frame.video` (a live `VideoReader` into the decoder): see Frames.
- `Frame.raster_timing`: diagnostics only, dropped across processes.

### Frame transport

A frame canvas can cover up to twice the viewport height. At 1200×800 its
pixel data can reach about 7.7 MB. The browser authorizes frame storage per
tab and document epoch with a reusable buffer ID. A renderer normally rotates
three frame buffers per tab. The browser caps a single frame buffer at
256 MiB and the frame storage reserved by each renderer at 768 MiB.

- On Linux, the browser creates and seals a shared-memory file, then grants
  the renderer its descriptor. The browser keeps a read-only mapping and
  presents directly from it. The renderer can send a frame inline when no
  shared buffer is available.
- On Windows, the browser creates a section, maps it read-only and grants
  the renderer a handle for writing pixels. The browser copies each
  shared frame into private storage before presenting it. The renderer
  can also send a frame inline when no shared buffer is available. See the
  [Windows process model](#windows-experimental) for the copy budget.
- On macOS, the browser reserves its own storage before granting a buffer ID.
  The content worker queues its immutable canvas with the credit and frame
  metadata. When all three slots are busy, a canvas of up to 16 MiB can
  request a fourth credit within the same process budget. If the browser
  declines, the worker waits for an existing slot to become available.
  The renderer's IPC writer sends ordered fragments of at most
  64 KiB before the frame metadata. A queued frame occupies its credit until
  the compositor releases it. The socket pair requests 256 KiB of buffering
  in the renderer-to-browser direction to reduce wakeups during a transfer.
  The browser presents only complete images whose size matches their dimensions.
  When the renderer cannot obtain a credit, it leaves the previous frame on
  screen until a new one is ready.

The compositor keeps the reservation until it releases the image. A released
buffer can serve another frame of a fitting size. Closing a tab discards its
incomplete transfers. Layer bands and other bounded frame metadata travel
with the frame. Video uses the same platform-specific storage transport with
its own allocation budget.

On Linux and Windows the renderer encodes the shared frame header and
metadata into one message. If the entire message exceeds the 64 MiB limit
or the outgoing queue is closed, the renderer returns its slot locally.
There is no compositor acknowledgement for a discarded message. Sticky
layers resolve CSS math insets against their viewport before transmission
because expression indices are local to the renderer.

### Video and audio across processes

**Video pictures.** In thread mode the UI pulls decoded pictures from the
decoder at present time (`VideoLayer::present` in `frame.rs`). A
`VideoLayer` now has a source: `Local` (the live `VideoReader`, thread mode,
unchanged) or `Remote` (the latest picture of a stream a renderer sent).

- A frame that has a video layer carries its `VideoPlane` (rectangles, the
  page foreground over the video, the partially covered edge pixels; a codec
  in `codec.rs`, `VideoInfo`) after the frame in the same `Frame` message,
  plus the stream number of the video's player. Decoding checks every number:
  finite rectangles, picture size 1..=8192 per side and at most 128 MiB,
  bounded edge and foreground sizes; the compositor also clamps the
  foreground to its own size. A Linux frame sent inline has no video layer
  for that frame.
- The renderer keeps the layer of the last frame of each tab alive (that
  keeps the decoder's wake-up registered) and a pump thread per tab: on every
  new decoded picture it reserves one of up to three credits per stream.
  Linux copies `pic.rgba` into mapped shared memory. macOS sends the pixel
  fragments over the socket. The renderer then sends `VideoPicture { tab, epoch,
  stream, buffer, buffer_len, width, height, seq }`. No free buffer means the
  picture is skipped;
  a `VideoRelease` nudges the pump to send the latest one. All video buffers
  of a renderer together stay under 192 MiB.
- The browser keeps the latest picture of each stream. The compositor reads
  a Linux mapping or a browser-owned macOS image. The browser sends
  `VideoRelease { tab, epoch, stream, buffer }` when the picture is replaced
  and no frame is compositing it. A `VideoPicture` triggers the same redraw
  (`VideoReady`) that thread mode uses, coalesced until the UI presents. Bounds
  in the browser: at most 4 streams per tab, 6 buffers per stream, a buffer of
  at most 128 MiB and 384 MiB per renderer process (above that a request is
  refused and the picture skipped); a picture in a buffer the stream was not
  granted, longer than its buffer, or a request beyond the first bounds is a
  protocol violation.
- `Frame.raster_timing` is still dropped across processes.

**Audio.** The mixer thread of a process is the one that talks to the device
(`crates/media/src/audio`). `rabbithole_media::audio` now has a public
`AudioOutput` trait (the former private `Backend`) and `set_output_factory`;
only a renderer sets it, so thread mode is unchanged.

- The renderer's factory returns a `RemoteAudioOutput`. Opening it is the
  call `AudioOpen`; the browser opens a real backend (honouring `RH_AUDIO`) on
  a thread of its own, per renderer (a second `AudioOpen` replaces the first),
  and answers `Audio(stream, rate, channels, backend name, latency)`.
- `write` sends the mixed PCM as `AudioData { stream, samples }` (interleaved
  f32 in the device's format, at most 16384 frames per message). `wait` blocks
  while 125 ms or more of audio is in flight; the browser's thread consumes
  what it has queued as the device asks for data (silence when the queue is
  empty) and returns `AudioCredit { stream, frames, latency_s }` for the real
  frames it wrote (batched per 10 ms, and at once when the queue runs dry).
  The renderer's mixer therefore paces itself on the real device, and
  `latency()` is the frames in flight divided by the rate plus the device's
  own latency, so media clocks and A/V sync keep the thread-mode meaning.
- The browser queues at most 1 s per renderer; a renderer that sends more,
  or a partial frame, is a protocol violation (the process is dropped).
  Samples are clamped to [-1, 1] and NaN becomes 0 before they reach the
  device. When the renderer dies or `AudioClose` arrives the thread closes
  the device.
- The forced `RH_AUDIO=null` of sandboxed renderers is gone: the renderer
  never opens a device (CoreAudio crashed under Seatbelt), only the browser does.

**Remaining gaps of video and audio.**

- Every picture crosses the process boundary as CPU pixel data. When the
  compositor holds all three credits for a stream, the pump skips the picture.
- An inline Linux frame produced while its buffer pool is busy omits the
  video layer for that frame.
- A frame carries one video layer. In thread mode every video of a page
  can be a layer (the video fast path); renderer processes turn that path off
  (`RH_MEDIA_FAST=0`), so only a lone video is a layer there and the others
  are painted into the page raster, as before.
- The worker still paints frames while a video plays (the H.264 smoke run
  received 395 frames in 8 s with renderer processes and 401 in thread mode);
  this change did not touch that.
- Audio goes over the message channel (about 100 messages a second while a
  stream runs), not a shared-memory ring; one output per renderer process, so
  two renderers playing at once open two device streams the OS mixes.
- Linux was not run for this change (the pull request's CI does): the tests
  use the same sandboxed renderers there (seccomp and Landlock), and H.264 is
  unsupported on Linux.
- The H.264 rules for the macOS profile were found on one Mac (Apple M5).

### Synchronous calls

Some engine operations need an answer from the browser before script
continues. They are request/response messages with an id; the calling
renderer thread blocks on a reply channel (other renderer threads keep
running, so two tabs in one renderer cannot deadlock each other):

- `WindowHost` (`open`, `info`, `navigate`, `focus`, `close`, `set_name`,
  `post_message`, `disown`, `document_changed`) and the registry calls made by
  the worker (`ready`, `acknowledge`, `prepare_blank`, `allow_javascript`). A
  `RemoteWindowHost` in the renderer forwards them; the browser runs the
  existing `RendererWindowHost` checks for the (tab, epoch) the connection
  owns. A renderer can only act for tabs the browser placed in it.
- `document.cookie` get and set (milestone 1 cookie broker, below).
- localStorage load/set/clear and IndexedDB catalog and conditional transactions, per origin (see
  [Brokers and the strict site policy](#brokers-and-the-strict-site-policy)).
  Cache Storage uses the browser profile through the same origin policy.
- Sync XHR: in milestone 2 it is a normal brokered fetch whose caller waits.

The browser never blocks on a renderer.

### Liveness and crashes

- Busy tracking (`ContentHandle::busy_for`, the "page not responding" bar):
  the renderer reports busy-start and idle transitions per tab, with the
  elapsed time, and the browser keeps the same `busy` atomic as today.
- A panic in one tab's thread is still caught in the renderer and reported as
  `FromContent::Crashed` (the process keeps its other tabs).
- When a renderer process dies (EOF on its socket, then `waitpid` for the exit
  status or signal), the browser sends `FromContent::Crashed("renderer process
  exited: signal 11")` for each of its tabs. The existing UI path
  (`crash::save_tab_crash`, `restart_content`, `pages::error_page` with the
  "This tab crashed" page and Reload) does the rest; the replacement content
  starts in a fresh renderer.
- "Stop" on a hung tab whose renderer hosts only that tab kills the process
  instead of abandoning a thread.
- The panic text of a renderer comes from the message, since
  `crash::save_tab_crash` cannot look up another process's panic slot.

## What moves where

| Component | Milestone 1 | Milestone 2 |
|---|---|---|
| DOM, style, layout, paint, JS, wasm, JITs | renderer | renderer (sandboxed) |
| Navigation and subresource fetches | renderer (own `Fetcher`, memory HTTP cache) | browser, brokered |
| Cookies | browser, brokered (`CookieStore` trait in `crates/net`) | browser |
| localStorage, IndexedDB | renderer, in memory, seeded read-only from the profile; not persisted (replaced by the broker below) | browser, brokered per origin |
| Cache Storage | renderer, in memory | browser, brokered per origin |
| HTTP disk cache | browser only (renderers use memory caches) | browser |
| Ad blocker | renderer (loads the bundled and profile lists at start) | browser (network side); cosmetic filtering stays in the renderer |
| Downloads, "Save as", Print to PDF | browser (renderer sends the request or the bytes) | browser |
| WebSocket, EventSource | renderer | browser, brokered as streams |
| WebRTC (UDP) | renderer | not available in a sandboxed renderer until brokered |
| Audio output | renderer (own mixer) | the renderer's mixer sends PCM to the browser, which owns the device (one output per renderer) |
| Fonts | renderer scans system fonts at start | the browser scans once and sends the catalog (faces and file indices, no paths) after `Hello`; a face's file arrives as a read-only descriptor the first time it is needed (`FontOpen`) |
| Time zone data, `/dev/urandom` | lazily on use | preloaded before entering the sandbox (`getrandom` syscall afterwards) |

### Network broker (milestone 2)

All HTTP goes through one private function, `Fetcher::run`
(`crates/net/src/fetch.rs`), which does redirects, cookies, CORS, the blocker
and the HTTP cache, and opens sockets only through `transport::connect`
(`crates/net/src/transport.rs`). The broker cuts at `Fetcher::run`: in a
renderer the `Fetcher` carries a remote endpoint, `run` sends the request to
the browser, and the response head and body come back as a stream (32 KiB
chunks, the existing `ApiBodyStream` demand protocol) over the IPC socket.
The browser runs the real `Fetcher::run` with:

- an initiator origin check: the renderer may only claim an initiator whose
  site is its own site key (or, until OOPIF, one of its iframes' sites, which
  the browser learns from the frame tree the renderer reports; this is the
  documented gap);
- cookies attached and stored in the browser only; `document.cookie` answers
  only for the renderer's sites, without `HttpOnly` cookies;
- CORS checks in the browser, and Opaque Response Blocking (ORB,
  `crates/net/src/orb.rs`, implemented): a cross-origin response to a `no-cors`
  request (or to an element load: image, script, stylesheet, media, font) of a
  type the page cannot use but could steal (HTML, XML, JSON, PDF and other
  documents, `text/plain` or unknown types that start like HTML, XML or JSON,
  any `nosniff` response of those types, JSON anti-hijacking prefixes such as
  `)]}'`, error statuses of those types) never reaches the renderer: the
  request fails with a network error (`fetch` rejects with a `TypeError`, an
  element fires `error`) and no head or body byte is sent. Only these
  responses are read ahead (the first 1 KiB, before the head is forwarded);
  same-origin, CORS and navigation responses and responses decided by their
  head alone (stylesheets, responses without a type) are not delayed. The rules
  and their differences from the ORB specification (a CORB-like denylist with
  sniffing instead of the specification's allowlist, no JavaScript parse) are
  in the module's documentation. The first block in a process is logged.
  A hostile renderer can claim an initiator equal to the response's origin to
  make a response "same-origin"; that is bounded by the site policy below (a
  foreign initiator sends no credentials, an own one is the site's own data), so
  ORB protects credentialed data of other sites against bugs and against
  Spectre-style reads, not against a renderer that has taken over its own site.

WebSocket (`crates/net/src/websocket.rs`, which calls `transport::connect`
itself) and EventSource are brokered the same way as streams. `file:` URLs
are read by the browser and only for top-level `file:` documents the user
opened. WebRTC data channels stay disabled in sandboxed renderers until UDP is
brokered.

### Brokers and the strict site policy

In multiprocess mode the renderer does no network, cookie, file or storage-file
access of its own. After `Hello` it calls `transport::forbid_direct_network()`,
so a code path that bypasses the broker fails (a test connects from a real
renderer and checks it is refused). Everything goes to the browser over the
existing channel; the browser applies `app/src/gui/ipc/policy.rs` (pure
functions, unit tested) to every request before running it.

**Protocol** (`protocol.rs`, bounded decoding as everywhere):

- Requests: `NetTab { id, tab, epoch }` (renderer, just before a `NetStart` or
  `WsConnect` of that id: which tab the request belongs to),
  `NetStart { id, req, cancellable, has_redirect_check }` (renderer),
  then `NetHead { id, result }`, `NetData { id, chunk }` (at most 64 KiB), `NetEnd
  { id, error }` (browser). Flow control: the browser keeps at most
  `NET_WINDOW` (512 KiB) unacknowledged per stream and the renderer sends
  `NetAck { id, bytes }` as its reader consumes, so the renderer's reader
  thread never blocks and a stalled page stalls only its own stream.
  `NetCancel { id }` (a dropped body or an abort) aborts the transfer.
  `NetStartNav { id, tab, epoch, req, .. }` is `NetStart` for a tab's
  top-level navigation; its answer may be a `NetHead` error that ends the load
  without an error page (moved to another process, or taken over as a
  download; see "Redirects" and "Navigation downloads" in the process model).
  Redirect checks (CSP): the browser sends `RedirectCheck { id, url }` before
  each hop and waits at most 10 s for `RedirectCheckReply { id, allow }`; no
  answer blocks the redirect. The renderer evaluates its own closure on its
  reader thread.
- Each `NetStart` runs on its own browser thread (never the reader thread),
  with at most 128 streams, WebSockets and file reads at once per process;
  the excess gets an error. The fetcher is the App's loader fetcher (cookie
  jar, disk cache, blocker, `NetContext`) with the `Accept-Language` of the
  tab's last `Settings`. The tracker setting and its per-site exception come
  from the tab the request names in `NetTab` (and that the process has): its
  `Settings` and its top-level page, which the browser learns from the UI's own
  navigations (`Navigate`, `ContextNavigate`, `LoadHtml`), never from the
  initiator the renderer claims. A request that names no tab of the process
  gets the global setting and no exception. Requests the blocker refuses are
  counted per tab in the browser (`TabEntry::blocked`, restarted at each
  top-level navigation); the browser puts that count in every `PageState` it
  forwards and sends one itself when the count changes, which is what the menu
  shows. Network events are reported once, by the renderer.
- WebSocket: `WsConnect { id, url, protocols, initiator }`, `WsOpen`, then raw
  frame bytes both ways as `WsData` and `WsClose` (the renderer keeps the frame
  protocol; reads are flow controlled with `NetAck`, writes go through a
  bounded queue on a writer thread so the browser's reader never blocks on a
  slow server).
- `ReadFile { url }` (an RPC answered from a thread): `file:` only.
- `localStorage` and IndexedDB: `LocalLoad`, `LocalSet`, `LocalClear`,
  `IdbLoad` and `IdbChange` against `FileStorageBroker::shared` over
  the App's own `LocalStorage` and `IndexedDbRegistry` (private windows have
  their own). `LocalSet`/`LocalClear` are not waited for; the channel keeps them
  in order with later calls. The browser writes `localStorage` to the profile
  500 ms after a change (no browser tab saves it any more).
- Cache Storage calls use the browser's store across renderer changes. The
  browser checks the site, trustworthy origin, cache identity, revision and
  budgets before accepting changes. The renderer cannot select the profile
  path or clear another origin. Private windows use their own store. A remote
  write admits at most 1 MiB of JSON metadata per entry and a 64 KiB request
  URL. Collections are bounded at 65,536 elements and each message must fit
  the transport. An oversized result reports a quota failure.
- Cookies: `document.cookie` get and set only. `CookieRequestHeader` and
  `CookieStoreResponse` are not served (the network broker attaches and stores
  cookies in the browser, and serving them would hand out `HttpOnly` cookies).
- `Hello` carries no paths: only the newer user copies of the filter lists
  (for cosmetic filtering, built on top of the bundled lists) and the private
  flag.

**IndexedDB transactions.** The browser authorizes the origin on each call.
Each process owns an independent session in the profile registry. The browser
issues a ticket bound to that session, the renderer connection number, database
generation, version, mode and scope. Direct tabs and renderers use a common
queue. Overlapping transactions wait in order when one writes. Readers and
disjoint writers can run concurrently. A scope is limited to 4,096 store
names and 1 MiB of serialized names. The queue also has per-session limits
within each database.

At start, the registry pins immutable store values. The renderer refreshes its
revision before using them. Commits send only dirty stores or the changed
UTF-8 ranges. The browser checks membership, revision, transport limit and
origin quota under the registry lock and persists before acknowledging.
A revision change outside the pinned scope allows one retry. Replaying a
committed ticket before Finish returns its existing receipt without rewriting
data. Finishing, aborting, destroying the realm or disconnecting the process
releases reservations. A lost connection requires reopening to inspect the
durable state. Receipts do not survive disconnection. Storage calls for
conditional changes wait for a reply or channel closure, so a stalled browser
can delay the calling thread.

The IPC host refuses legacy unconditional writes. Schema changes still use
conditional snapshots. Replacement requires an increasing version and no live
transactions. An upgrade racing another process can fail. The browser does not
yet distribute all `versionchange` and `blocked` events across processes.

**Experimental segmented storage.** On Unix a test launch with an absolute,
explicit `RABBITHOLE_PROFILE` and `RH_IDB_SEGMENTS_TEST=1` uses the separate
`indexed-db-segment-test` directory. Use a disposable profile. The normal
`indexed-db` directory remains untouched by this experiment. For migration
tests, place a copy of a closed RHIDB v1 test directory at that separate path.
The first successful write to each database replaces its canonical file
with a checksummed RHIDB v2 manifest. It references immutable per-store
segments by SHA-256. A changed store is written in full, even for a small
record edit. IPC snapshots retain the v1 encoding.

Publication requires a directory sync after the segments and before the
atomic manifest replacement. A failed barrier leaves the prior manifest
intact. A sync failure after replacement retains obsolete segments until
recovery. The next open checks all manifests and segment lengths and hashes
under the profile lock before collecting orphan files. Readers pin data in
memory and need no disk segments after commit. This mode requires directory
sync support. Older browsers reject v2 manifests and can fall back to
in-memory storage. There is no automatic conversion back to v1. Disable the
test flag to select the original directory again. Changes in the test
directory remain isolated.

**Site policy.** A renderer process has a set of site keys (its own, plus those
that joined because of `RH_RENDERER_LIMIT`). With the `site` process model:

- Network (`NetStart`): `http:`/`https:` only (`file:`, `about:`, `data:`,
  `rabbithole:` are refused). A navigation (`Document`, `Frame`, `IFrame`) to a
  site of the process runs as asked, whatever the initiator (SameSite is
  decided by the browser). Otherwise the initiator (or, without one, the
  referer) decides: a site of the process runs as asked; a foreign site runs
  *without credentials* (no cookie sent or stored, `cache: no-store`, a
  script request's credentials mode becomes `omit`; the initiator stays, so
  CORS and `Sec-Fetch-Site` evaluate it as the foreign site); no initiator (or
  `about:blank`) is attributed to the process's first web site; a process
  without a web site (`internal:`, `file://`, opaque) sends no credentials.
- WebSocket: the same rule (a foreign initiator keeps its `Origin`, no cookies).
- `document.cookie`: only for URLs of the process's sites; otherwise get returns
  `""` and set is ignored. Cookie strings are capped at 16 KiB.
- Storage: only origins whose site is the process's; otherwise loads are
  empty and writes are ignored (the 5 MiB `localStorage` quota is checked again
  in the browser; keys, values, IndexedDB names and snapshots are bounded).
  An opaque origin has no storage.
- `file:` reads: only in a `file://` process, files up to 32 MiB.
- `document_changed` (a window's origin): refused unless the origin is opaque or
  of the process's sites.
- Bounds: URL 64 KiB, 128 headers (name 256 B, value 64 KiB, 256 KiB in total),
  request body 32 MiB (one channel message), method 32 B, WebSocket message 1
  MiB and 8 MiB queued, 32 subprotocols.
- The first refusal of each kind in a process is logged with the renderer pid.
- `RH_PROCESS_MODEL=per-tab` (a debugging mode) keeps the scheme checks and
  the size bounds but has no site checks: a tab there may navigate anywhere.

**What this does not give.**

- Cross-site iframes (no OOPIF yet) render in their parent's process, so in
  multiprocess mode they lose credentials and storage: their own subresource
  requests have a foreign initiator (no cookies), their `document.cookie` is
  empty and their `localStorage`/IndexedDB are empty and not saved. Embedded
  logins and widgets that depend on third-party cookies or storage do not work
  there until out-of-process iframes. The iframe *document* request itself
  carries the parent as initiator, so it follows the normal SameSite rules.
- In a process shared because of the process limit the sites are not isolated
  from each other (one key set).
- A compromised renderer can still read whatever its own site's documents,
  cross-site iframes' pixels and DOM and anything an own-site request returns,
  and can make requests as its own sites. It can spoof the initiator of a
  navigation to one of its own sites (it can already read that site's
  non-`HttpOnly` cookies).
- A `file://` process can read any file the user can, up to 32 MiB: all local
  files are one site. The sandbox, not the broker, is what limits other
  processes' access to the disk.
- `localStorage` writes by a hostile renderer are bounded per call and by the
  per-origin quota, but there is no cap on the number of origins of its sites
  or on the rate of calls. IndexedDB is bounded by the existing per-origin
  limit.
- Not carried over: WebRTC (UDP is not brokered), and `Fetcher::download`
  (still the browser's own path). A `localStorage` change by one process is not
  pushed to another process that already read that origin. The per-site tracker
  exception follows the tab's top-level page as the UI last navigated it: a
  redirect of the top-level document to another site keeps the exception of the
  requested one (as in thread mode). The blocked count covers brokered requests
  and WebSockets; cosmetic filtering stays in the renderer and is not counted.
- ORB is not a defense against a renderer that lies about its initiator (see
  the network broker section), and it can break a site that serves scripts or
  images with an HTML, XML or JSON `Content-Type` whose body does not give it
  away, together with `nosniff`. Thread mode applies ORB only with `RH_ORB=1`.
- Requests are not rate limited beyond the stream cap.

## JIT policy per process

The baseline JIT (`crates/jit/src/lib.rs`, `ExecMem`) is already W^X on Linux,
Android and Windows: code is written into a `PROT_READ|PROT_WRITE` mapping and
switched to `PROT_READ|PROT_EXEC` with `mprotect`; it never maps RWX. On Apple
silicon it uses `MAP_JIT` with per-thread `pthread_jit_write_protect_np`.

- Renderers: JIT allowed. The Linux seccomp filter allows `mmap`/`mprotect`
  but rejects any call that asks for `PROT_WRITE|PROT_EXEC` together, so a
  compromised renderer cannot create RWX memory through the syscall interface
  either. On macOS the Seatbelt profile allows `MAP_JIT` (a hardened-runtime
  build needs the `com.apple.security.cs.allow-jit` entitlement).
- Browser process: no page JIT runs there. The JIT memory functions stay
  linked (one binary), but no page script runs in the browser process once
  milestone 1 is on.
- A per-site "JIT off" switch (`RABBITHOLE_JIT=off` per renderer) is cheap to
  add later for a stricter mode.

## Sandbox per platform

**Linux and macOS.** Each renderer process enters the OS sandbox in
`renderer::run`, on the main thread, right after
`Hello` and before any other thread of the process exists and before any tab
starts: first the warm-up below, then `forbid_direct_network()`, then
`rabbithole_sandbox::enter_renderer_sandbox()`. The writer and busy threads
start after it. If the sandbox cannot be applied the renderer prints the error
and exits with code 4 (`EXIT_SANDBOX`): the tab shows the crash page, it does
not run unsandboxed. The renderer reports the layers that took effect with
`ToBrowser::Sandbox` (once, before any tab is started); the browser keeps them
per process (`ContentHandle::sandbox_layers`, printed by `ui-bench` as
`sandbox: ...`). Test builds also have a self-check (`renderer::self_check`,
`RH_RENDERER_SELFTEST=1`) that tries a file open, create and read, `read_dir`,
`/dev/urandom`, a TCP connect, a UDP bind and a process spawn after the sandbox
is entered and reports each result; the real-process tests assert that every
one fails and that a page still loads, runs a JIT-hot loop, stores
`localStorage` and a cookie and gets a frame, all through the brokers.

On Linux and macOS, `RH_SANDBOX=0` disables the renderer sandbox. The renderer
logs this once and reports an empty layer list. On Linux, `RH_SANDBOX_STRICT=1`
makes the filter kill the process on a syscall outside the allowlist instead
of returning `EPERM`.

**Windows.** The browser applies restrictions at process creation and verifies
them before resuming the renderer. The renderer verifies them again at startup.
`RH_SANDBOX=0` has no effect on this path. See [Windows](#windows-experimental)
for the launch checks. Thread mode has no renderer sandbox on any platform.

**Warm-up** (everything that later needs the file system, done before entering):

- System fonts: the browser scans the font directories once (headers only,
  `fonts.rs`) and sends each renderer the catalog right after `Hello`
  (`FontCatalog`: family, face name, weight, style, face index and the index
  of the file; no path). The renderer scans nothing. When a face's data is
  first needed the font loader's thread (a tab's content thread) asks the
  browser `FontOpen { file }` and blocks for the answer (a call like the
  others; the browser answers on its reader thread and never waits for a
  renderer). The browser looks the index up in its own catalog (anything
  outside it gets no descriptor: the renderer never names a path), opens the
  file read-only (`O_RDONLY | O_CLOEXEC`; regular files up to 512 MiB only) and
  sends the descriptor with `SCM_RIGHTS`. The renderer reads the face with
  `pread` and keeps at most 64 files open (least recently used closed,
  reopened on demand). Every file in the catalog is available, replacing the
  old budget of 96 preloaded files (`RH_FONT_PRELOAD_FILES` is gone); the
  generic families are not preloaded, so the first paint of a page costs one
  round trip per font file it uses. Without the catalog (the browser's first
  tab had system fonts off) a sandboxed renderer has no system fonts and pages
  use the bundled ones. Thread mode scans and reads
  lazily from disk as before.
- Time zones: `rabbithole_js::builtins::intl::preload_time_zones()` loads the
  local zone (`TZ`, `/etc/localtime`) and the zone name table. A zone looked up
  by name later (`timeZone: "Asia/Tokyo"`) reads its zoneinfo file on demand and
  falls back to the embedded database when the read fails, which has the same
  rules.
- Randomness: `scripting::fill_random` uses `rabbithole_sandbox::random_bytes`
  (`getrandom` / `getentropy`) and only falls back to `/dev/urandom` when that
  fails.
- The IPC socket, the shared-memory buffers (created by the browser and mapped
  from descriptors it sends; the renderer no longer creates shared memory) and
  the broker channels need nothing else.

**Fails gracefully inside the sandbox** (no crash, feature unavailable):

- Audio output: the renderer does not open a device; its mixer sends PCM to
  the browser (see above). With `RH_AUDIO=null` the browser's backend is the
  silent one. A browser that cannot open a device answers `AudioOpen` with an
  error and the renderer's mixer plays silently, as it does when no device opens.
- H.264 on macOS decodes through VideoToolbox, which needs system services
  that a plain `(deny default)` profile refuses. The profile therefore has four
  extra rules for it (see "H.264 and the Seatbelt profile" below). With
  `RH_SANDBOX_VIDEOTOOLBOX=0` they are left out: the decoder session cannot be
  created, the codec is reported unsupported and a `<video>` with H.264 fails
  with `MEDIA_ERR_SRC_NOT_SUPPORTED` (no crash; a test covers it). Linux has no
  H.264 decoder in any mode. VP9 and AV1 (pure Rust decoders) play in the
  sandbox on both platforms.
- WebRTC (UDP) and any other direct socket: refused; not brokered yet.
- `/proc` readers (JIT's RWX self-check, memory diagnostics) return no data.
- Without a font catalog (system fonts off in the first tab of the process), system fonts, as above.

**H.264 and the Seatbelt profile (macOS, measured 2026-12-10).** Decoding H.264
through VideoToolbox in a sandboxed renderer needs, on top of the profile
above (found by bisecting on an Apple M5, macOS 27.2.1; the test
`h264_plays_in_a_sandboxed_renderer_on_macos` is the check, run from a
profile that was `(allow default)` first and then narrowed rule by rule):

```
(allow mach-lookup (global-name "com.apple.coremedia.videodecoder"))
(allow file-read* (subpath "/System/Library"))
(allow file-read-metadata)
(allow iokit-open (iokit-user-client-class "AppleAVDUserClient")
                  (iokit-user-client-class "IOSurfaceRootUserClient"))
```

Without the Mach service or the read access of `/System/Library` the session
cannot be created (H.264 is reported unsupported, no crash). Without
`file-read-metadata` or the two IOKit user clients the page hangs or the
renderer crashes with SIGSEGV; `AGXDeviceUserClient` (the GPU) is not needed.
Reading file contents outside `/System/Library` stays refused (the self-check
test still passes); `stat` of any path is allowed. What this costs: two kernel
driver entry points (the hardware decoder, which parses the page's bitstream,
and IOSurface) are reachable from the renderer, and the profile depends on
what this macOS release's VideoToolbox does, so an update may need another
rule and, until it has one, a failing session may crash the renderer instead
of failing gracefully. `RH_SANDBOX_VIDEOTOOLBOX=0` leaves the four rules out
(H.264 is then unsupported in sandboxed renderers, and a test covers that).
Intel Macs and other macOS releases were not tested. Moving the decoder out
of the renderer (a utility process with these rules) is the way to avoid
widening the renderer.

### Linux

1. **seccomp-bpf** (`prctl(PR_SET_NO_NEW_PRIVS)`, then
   `seccomp(SECCOMP_SET_MODE_FILTER, SECCOMP_FILTER_FLAG_TSYNC)` so every
   thread is covered). A hand-written BPF allowlist (no new dependency;
   x86-64 and aarch64 syscall numbers from `libc`). The filter checks the
   architecture first and kills on mismatch. Allowed: memory (`mmap`,
   `munmap`, `mprotect`, `madvise`, `mremap`, `brk`) with the W+X argument
   check; threads (`clone` with thread flags only, `clone3` returning `ENOSYS`
   so libc falls back, `futex`, `set_robust_list`, `rseq`, `sched_yield`,
   `sched_getaffinity`, `exit`, `exit_group`); time (`clock_gettime`,
   `clock_nanosleep`, `nanosleep`, `gettimeofday`); I/O on existing descriptors
   (`read`, `write`, `readv`, `writev`, `pread64`, `close`, `lseek`, `fstat`,
   `sendmsg`, `recvmsg`, `recvfrom`, `sendto` with a null address, `poll`,
   `ppoll`, `epoll_*`, `eventfd2`, `pipe2`, `dup`, `fcntl` limited to `F_GETFD`, `F_SETFD`, `F_GETFL`, `F_SETFL`, `F_DUPFD`,
   `F_DUPFD_CLOEXEC`);
   signals (`rt_sigaction`, `rt_sigprocmask`, `rt_sigreturn`, `sigaltstack`,
   `tgkill` on itself); `getrandom`, `getpid`, `gettid`, `prctl(PR_SET_NAME)`,
   `prlimit64` to read its own limits. Neither `memfd_create` nor `ftruncate`
   is allowed (and no `F_ADD_SEALS`): the browser creates, sizes and seals every
   shared buffer, so a renderer cannot create shared memory or resize one.
   Everything else returns `EPERM`, in particular `open`, `openat`, `statx`,
   `socket`, `connect`, `bind`,
   `execve`, `ptrace`, `kill` of other processes. `EPERM` rather than kill makes
   missing entries visible in logs during development; `RH_SANDBOX_STRICT=1`
   switches unknown syscalls to `SECCOMP_RET_KILL_PROCESS`.
2. **Landlock** (kernel 5.13+, when available): an empty ruleset that handles
   every filesystem access right, as defence in depth. If Landlock is missing
   the renderer still runs with seccomp only (logged).
3. **Namespaces** are not used in milestone 2: unprivileged user namespaces are
   disabled or restricted by AppArmor on current Ubuntu, so they cannot be the
   base layer. A network namespace would be a later addition where available.

### macOS

`sandbox_init` with an SBPL profile string (the API Chrome's and WebKit's
sandboxes build on; deprecated in the headers but still supported). The
profile: `(deny default)`, allow `process-info*` on self, `sysctl-read` of a
few names, `mach-lookup` of nothing (or the minimum the font and time zone
code needs after warm-up, found by testing), `file-read*` of nothing after
warm-up, no `ipc-posix-shm` (frame and video pixels travel through the
bounded socket transport), signals to self, and
`dynamic-code-generation` for the JIT. No `network*`, no `file-write*`, no
`process-exec`, no `process-fork`. For H.264 (VideoToolbox) four more rules
are appended (the video decoder Mach service, read of `/System/Library`,
`file-read-metadata`, two IOKit user clients; see "H.264 and the Seatbelt
profile"); `RH_SANDBOX_VIDEOTOOLBOX=0` leaves them out. A failure to apply the
profile aborts the renderer (it does not run unsandboxed).

### Windows (experimental)

The browser launches the same executable with `--renderer` using a restricted
primary token, a fresh less privileged AppContainer (LPAC) with no capabilities,
Win32k system calls disabled and a single-process job that terminates the child
when closed. The job and handle list are applied at process creation. The
browser verifies the suspended child before resuming it. The renderer checks
the restrictions again before accepting messages. A failed launch reports a
crashed tab. If the replacement fails before painting the crash page, the
browser waits for a new navigation instead of starting another process.
The Windows path has no unsandboxed retry or `RH_SANDBOX=0` mode.

The process starts detached from the console. MSVC delays loading the GUI
libraries until the browser uses them. The renderer environment includes
`LOCALAPPDATA` for AppContainer initialization, `SystemRoot`, the pipe handle
and selected runtime switches. The browser profile and proxy settings stay
in the browser. When Windows rejects the LPAC token query with invalid
parameter, both processes require the kernel token attribute
`WIN://NOALLAPPPKG` to equal one. Missing or malformed evidence fails closed.

The only explicitly inherited handle is the client end of the pipe. A renderer
asks the browser for fonts by catalog index and for frame and video sections by
size. The browser maps sections read-only and sends handles limited to mapping
data. It copies pixels into a private display buffer before exposing them as
immutable slices. A grant has at most one live display lease. The copies are
charged separately, up to 1,152 MiB per renderer in addition to the existing
frame and video budgets. This is not a bound on total process memory.

Validation needs a Windows host. The executable and its dependencies must be
accessible to the LPAC. The launcher leaves file permissions unchanged.
AppContainer permissions can still allow some system and package resources.
The negative test covers a private file, direct network access and starting
another process. The parent checks the loopback server first. If Winsock
initialization fails inside the LPAC, the test also requires socket creation
to fail. Otherwise it attempts to connect to the listening server.
The `windows_renderer` integration test checks the
real UI session, brokered loopback navigation, HTTP-only cookies and storage
across site changes. It also checks storage separation between origins in
the same process, the x64 MSVC default and the thread override. The browser
waits up to 30 seconds for the sandbox report. During normal shutdown it
waits up to five seconds for renderer exit and AppContainer cleanup.
`ui-session` samples the working set when printing tabs.
`ui-bench` reports a final sample. Both include shared pages.
On Windows, `ui-session` counts browser refusal log lines directly. Each
renderer contributes at most one line per refusal category. The report
counts rejected renderer messages and crashes separately.

### Android (later milestone)

Renderers are `<service android:isolatedProcess="true"
android:process=":renderer0">` entries in `app-android/android/AndroidManifest.xml`
(a fixed number of slots, as Chrome does). An isolated process has no
permissions, no network and no app data directory. The service loads the same
`librabbithole.so` and calls a renderer entry over JNI with the
`ParcelFileDescriptor` of the IPC socket it receives through Binder. Memory:
the phones in use have 3–4 GB; with ~60–120 MB per renderer measured on
desktop (to be confirmed on the phones), the default limit is 4 renderers, and
the browser shares renderers before that when `onTrimMemory` reports pressure.
The thread-local key budget (`docs/android-tls-keys.md`) is per process, so a
renderer gets its own 128 keys.

## Milestones

1. **Out-of-process renderer** (initially opt-in), Linux and macOS.
   Renderer mode in the same binary, the codec, socket
   framing, frame shared memory, remote `ContentHandle`, remote `WindowHost`,
   downloads in the browser, cookie broker, crash → crash page, per-tab
   processes then site-keyed reuse with swaps. *Done (2026-12-10).*
2. **Sandbox and brokers**, Linux and macOS: seccomp-bpf + Landlock,
   Seatbelt; network, cookies, storage, files and downloads through the
   browser with the strict site policy; video pictures and audio carried to the
   browser; tests that a sandboxed renderer cannot open a file or a socket.
   *Implemented (2026-12-10).* Historical checks include Linux x86-64 on
   WSL2 and macOS on an Apple M5.
3. **Android**: isolated-process renderer services, memory policy.
4. **Windows** uses named pipes, a restricted token, a single-process job,
   LPAC and Win32k lockdown. Enabled by default on x64 MSVC. Native tests
   cover the security restrictions, navigation and renderer recovery.
   [Single-machine measurements on 13 December 2026](benchmarks/windows-2026-12-13.md)
   cover the earlier validation candidate. See the [media limitations](media.md#video).
5. **Out-of-process iframes** (removes the credential and storage loss of
   cross-site iframes described in the strict policy).
6. **Default on for Linux and macOS**, with an opt-out for thread mode.
   Cross-platform validation of this change is pending.

## Measurements

The following legacy results predate the change of default. The page
and scroll rows are single runs of `ui-bench --seconds 8` in a 1200x800
viewport with per-tab renderers (`RH_MULTIPROCESS=1`) and synthetic pages
served from 127.0.0.1. The media rows list their own conditions.

| Measure | Value | Conditions |
|---|---|---|
| Renderer RSS after 8 s | 64.7 / 88.3 / 98.2 MB | 2026-12-10, Apple M5 Mac, release; text+images / JS animation / long scrolling page; no sandbox yet (block S worker 7) |
| First frame from spawn | 52 / 38 / 58 ms (thread mode: 36 / 34 / 42 ms) | same runs |
| Scroll sent to the frame painted for it | mean 1.5 / 8.9 / 4.3 ms, p95 1.5 / 24.3 / 10.4 ms (n=1 / 350 / 26) | same runs, browser clock; the animation page repaints every frame |
| Sandboxed renderer RSS after 8 s | 102.1 / 81.4 / 105.2 MB (unsandboxed `RH_SANDBOX=0`: 91.0 / 80.8 / 105.2 MB) | 2026-12-10, Apple M5 Mac, release, Seatbelt; synthetic pages from 127.0.0.1: text+images (`/text`), cookie+localStorage+fetch (`/state`), 60 images and text (`/long`); `ui-bench --seconds 8`, system fonts on |
| Sandboxed first frame from spawn | 41 / 44 / 52 ms (unsandboxed: 38 / 39 / 41 ms; thread mode: 32 / 31 / 38 ms) | same runs |
| Sandboxed scroll sent to the frame painted for it | mean 11.5 / 17.0 / 8.5 ms, p95 17.2 / 17.9 / 21.0 ms (n=4 / 2 / 27; unsandboxed mean 15.5 / 13.6 / 8.1 ms) | same runs, browser clock; the `/text` and `/state` pages are short, so few scrolls |
| Video pictures sent to the browser | 960 pictures in 8 s (64x48 H.264 clip, sandboxed; 660 unsandboxed on a second run); copy into the shared buffer 0-1 us per picture | 2026-12-10, Apple M5 Mac, release, `RH_MEDIA_STATS=1` (the renderer prints every 60 pictures), `ui-bench --seconds 8`, local clip served from 127.0.0.1, single run |
| Copy of one 1920x1080 RGBA picture into a reused shared buffer | 0.29 ms (8.3 MB, 200 repetitions) | 2026-12-10, Apple M5 Mac, test profile (`timing_video_picture_copy`), memory-to-memory only, no decoder |
| Renderer RSS after 8 s with video | 216 MB sandboxed with H.264 (VideoToolbox), 244 MB unsandboxed; 87 MB sandboxed with the VP9 clip (82 MB on the audio page) | same runs |
| Audio in a sandboxed renderer | `/audio` page plays (`currentTime` 0.86 s at the 3 s mark, thread mode 0.78 s); the browser's backend is CoreAudio, the renderer's output is `remote` | same machine, release, `RH_AUTOPLAY=1`, single run; A/V sync was not measured numerically |

The video and audio rows come from tiny local clips (the fixtures of
`crates/media/tests`): they show the paths work and what the copy costs, not
what a 1080p stream costs end to end. The VP9 clip is a single still picture
(no throughput figure); no larger clip was available.

The sandboxed rows are single runs on one machine: differences of a few ms
between sandboxed and unsandboxed runs are inside the run-to-run noise. The
screenshots of the sandboxed and thread-mode runs of all three pages are
identical pixel for pixel (system fonts included). Linux has not been measured.

### Measurements of 2026-12-10: Speedometer and startup

These are historical `security-065` measurements from before the change of
default. `RH_MULTIPROCESS` unset selected thread mode in the binaries measured.

Machine: Apple M5 Mac, macOS 27.2.1 (26B131). Release profile with
`CARGO_PROFILE_RELEASE_STRIP=false`, `CARGO_PROFILE_RELEASE_DEBUG=line-tables-only`,
`RUSTFLAGS=-Cforce-frame-pointers=yes`, JIT on (`RABBITHOLE_JIT=on`), the same
flags and toolchain for every binary compared in a table. Suite: Speedometer 3.1
(local copy `speedometer-3.1-1386415be8fe`, served from 127.0.0.1),
`iterationCount=3`, started automatically. The "score" is the page's own
(1000 / geomean of the suite means in ms), printed with one decimal; the
percentages below are computed from the unrounded geomean. Machine otherwise
idle (no other Speedometer, no builds). The scripts are not in the repository
(`s065-ui.sh`, `s065-start.sh` next to `macsp.sh` on the Mac).

**Flag off: engine cost of block S.** `shot` example (engine only, no
multiprocess code can run in it), base `87b5cf23` (`all-065-preview`) against
this branch (`d961842a` plus the `ui-bench` options), rotating order, 30 rounds
(10 + 20 in a second series). Two runs hung before the first Speedometer
iteration (one of A, one of B; see below), so 28 paired rounds are used.

| Measure | A (base) | B (block S, flag off) | Conditions |
|---|---|---|---|
| Mean score | 13.52 | 13.53 | 28 paired rounds |
| Geomean of suite means | 73.94 ms | 73.91 ms | same |
| B against A, per round (score, + is faster) | mean +0.04 %, sd 0.45 | min -0.62 %, max +1.46 % | same; no difference outside the noise |
| Subtests that moved most (median of paired ratios) | TodoMVC-jQuery -0.55 %, React-Redux -0.23 %, WebComponents -0.19 % | Preact-Complex-DOM +0.67 %, TipTap +0.55 %, Lit-Complex-DOM +0.48 % | all within the spread of single rounds |

The paired runs show no measurable engine cost for block S in `shot`.

Hangs seen: in 30 rounds the `shot` harness stalled once on each side (B in
round 9 of the first series, A in round 4 of the second): the page loads
(`build_page` is logged), then the process sleeps in the harness wait loop with
the Speedometer never finishing (killed by the 400 s timeout). One hang per
side in 30 runs each says the stall is not specific to block S, but its
cause was not investigated (a `sample` of the stuck B process showed only the
main thread waiting).

**Flag on: the real path (`rabbithole ui-bench`).** `ui-bench` was extended
with `--until JS` (poll every 500 ms, `--seconds` is the limit), `--eval JS`
(printed as `eval: ...`) and `--size WxH`; with the options absent it behaves as
before. It runs the page under the 60 Hz present-and-scroll loop of the GUI,
1280x900, so its scores are lower than the `shot` ones above and the two tables
must not be compared with each other. Three modes, rotating order, 5 rounds:

| Mode | Mean score | Geomean | Against thread mode, per round (score) | Renderer RSS at the end |
|---|---|---|---|---|
| thread (no `RH_MULTIPROCESS`) | 11.56 | 86.5 ms | - | (in the browser process) |
| `RH_MULTIPROCESS=1`, sandbox on (Seatbelt) | 11.46 | 87.3 ms | mean -0.92 %, min -1.74 %, max -0.03 % | 1287-1300 MB |
| `RH_MULTIPROCESS=1 RH_SANDBOX=0` | 11.48 | 87.2 ms | mean -0.85 %, min -1.66 %, max -0.02 % | 1289-1297 MB |

Reading: running the tab in a renderer process costs about 1 % of the score
in this test; the sandbox itself adds nothing visible (0.07 %, inside the
noise of 5 rounds). The Speedometer finishes after 12.7-12.9 s in all modes.
The scroll-to-frame latency printed by `ui-bench` during the suite is 930-950 ms
on average (p95 about 1.8 s): the content side is busy running the benchmark
and the 60 Hz loop queues scroll requests, so this is a stress figure, not the
latency of an idle page.

**Startup and memory on a tiny page** (`<h1>` and one paragraph served from
127.0.0.1, `ui-bench --seconds 4`, 5 runs per mode, first run of each mode shown
separately because it is slower: 53 / 52 / 40 ms):

| Measure | thread | multiprocess, sandboxed | multiprocess, `RH_SANDBOX=0` |
|---|---|---|---|
| First frame from start of `spawn`, runs 2-5 | 30-31 ms | 45-46 ms | 39 ms |
| First frame, run 1 (cold) | 53 ms | 52 ms | 40 ms |
| Renderer RSS at the end | (in browser process) | 55.8-58.2 MB | 56.3-56.5 MB |
| Peak RSS of the `ui-bench` (browser) process (`time -l`) | 56.6-56.9 MB | 18.7-21.8 MB | 18.6-18.7 MB |

So one renderer process costs roughly 15 ms of start-up (about 6 ms more with
the sandbox applied) and its browser process plus renderer add up to about 75 MB
against 57 MB for the same page in thread mode (the browser side holds a shared
buffer and the IPC state; one run each, not decomposed). RSS of 1, 2 and 4
renderers was not measured: `ui-bench` opens a single tab, and driving several
sites needs the GUI.

### Partial security-067 measurements of 2026-12-10

Before the default was switched, the S2 `ui-session` checks exercised public
pages on an Apple M5 Mac in release builds, with one tab per script, in thread
mode and with `RH_MULTIPROCESS=1` and Seatbelt. Peak RSS was sampled with `ps`
every second, with one run per page and mode. The S2 report records these
builds at the W5 stage without an exact revision for the RSS runs.

| Page or flow | Thread peak RSS | Renderer mode peak RSS |
|---|---:|---:|
| Public encyclopedia article | 456 MB | 577 MB |
| Video site, EU consent screen | 1152 MB | 1450 MB |
| Code hosting, home, repository and sign-in form | 1082 MB | 1142 MB |
| English-language daily newspaper | 571 MB | 454 MB |
| Public search home page | 924 MB | 979 MB |

The browser process peaked at 72–322 MB in renderer mode. Screenshot
differences between modes were 0.00–0.14 % on the desktop scripts and
0.38 % on the video site's consent page. The video element was never reached,
the sign-in form was left unsubmitted, and an automated-traffic block stopped
the search in both modes. The S2 report records no crashes in those runs.
RSS for multiple tabs is unmeasured in this corpus.

The S2 ORB checks for `0bf57e44` used `rh-wpt` debug on Linux x86-64 (WSL2),
WPT `831baf28d`, `--wptserve -j 4` and thread mode. In a single run per
setting, switching `RH_ORB=0` to `RH_ORB=1` changed `fetch/orb` from 135/174
to 156/174 and `fetch/corb` from 46/77 to 73/77. These counts cover only
those two WPT directories on the pre-default ORB implementation.

Paired `shot` runs against the previous engine baseline, a same-build
`ui-bench` comparison of thread mode and renderer mode, and start-up and
RSS measurements for the final default-on revision are pending.
