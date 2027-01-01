# Multiprocess architecture and sandboxing

The GUI uses renderer processes by default on Linux, macOS and Windows
x64 MSVC. Set `RH_MULTIPROCESS=0` for thread mode or `RH_MULTIPROCESS=1`
to select processes explicitly. An unset, empty or invalid value selects
the platform default. Windows x64 MSVC switched from threads in 0.2.68.
Other Windows targets default to threads. Android 0.2.67 used threads.
In this tree the regular Android APK starts [isolated services](android-frames.md)
by default. The regular package has a
[Site isolation setting](android-frames.md#site-isolation-setting)
that applies on the next launch. Android Lab and Preview use build flags.
The GUI start-up log and `about:version`
show the selected mode. `ui-session` reports the same selection, and
`ui-bench` reports the renderer PID and applied sandbox layers when available.
See [Milestones](#milestones) and the [process model](#process-model).

This document describes the current source tree. Historical measurements
below apply only to the revisions and conditions recorded there. Paths are
relative to the repository root.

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

Assume a page or subframe can exploit a bug in the engine, JIT or a decoder
and run native code in its renderer. Process separation limits the effect of
a crash to the workers in that process. The OS sandbox restricts access to
files, network sockets and other processes. The browser checks the requests
that cross that boundary, including the sites, files and storage a renderer
may use.

The browser process is trusted and unsandboxed. Its IPC decoders, network
stack and brokers handle untrusted input. A site can contain several origins
and a compromised renderer can act for its site. Same-site compromise, side
channels, kernel and driver exploits and local attackers with the user's
account are outside this model. Thread mode has no such process boundary.

## Process model

### Browser process

The browser owns the window and browser UI, navigation, input routing,
composition, permissions and renderer pool. It manages the profile, network
stack, cookies, HTTP cache, request filtering, origin storage, file selection
and downloads. Its browsing-context registry (`app/src/gui/browsing_context.rs`)
tracks openers, groups, names, origins and the current worker for each window.
A message between windows that names an origin leaves the browser only while
the window shows a document of that origin.

### Renderer processes

The browser starts the same executable with `--renderer` and an inherited
IPC channel. A renderer hosts a content worker per assigned tab or remote
document. Workers run DOM, style, layout, paint, script, WebAssembly, workers,
media decoding and software WebGL.

**Site selection.** `app/src/gui/ipc/sites.rs` and `crates/net/src/url.rs`
map HTTP and HTTPS documents to a scheme and registrable domain. Ports and
subdomains may share a process. HTTP and HTTPS have distinct keys. IP
addresses and `localhost` use the host itself.

- `RH_PROCESS_MODEL=site` is the default. Only a live renderer with the same
  site key and partition can take another worker. `per-tab` disables reuse
  across workers and keeps the same site checks and navigation swaps.
- Browser-generated pages use `internal:`, separate from web documents.
  Reader view uses the source site's key. A reserved popup can inherit its
  creator's origin for `about:blank`.
  A blank document with an opaque origin belongs in the process
  of the document that made it. In a window of another process it gets a
  private one.
- A `file://` selection, an opaque document such as a `data:` URL and a
  context without a site key each get a private renderer. An opaque
  navigation after the initial load requires a fresh process.

`site_of` uses the Public Suffix List (ICANN and private sections), embedded
from `crates/net/data/public_suffix_list.dat` and parsed once on first use
(`crates/net/src/psl.rs`). Hosting domains such as `*.github.io` are therefore
separate sites, and the cookie jar rejects `Domain=` attributes that are public
suffixes. The data file is a snapshot: refresh it with
`python3 -B scripts/update-public-suffix-list.py` (downloads the list, converts
Unicode rules to punycode and records source and date in the file header). A
browser built from an old snapshot knows no newer suffixes; nothing updates the
list at runtime.

### Renderer limits and navigation

`RH_RENDERER_LIMIT` defaults to 12 on desktop. Android uses a fixed
limit of four per pool, internal pages included (see [Android](#android)).
On desktop, top-level web, file and opaque
processes share one budget. Embedded processes across all trees share a
second budget of the same size. Internal pages count against neither.
At capacity, a tab or frame alone in its process can
replace it in the same partition with a newer epoch. One temporary extra
slot per pool covers the retiring process. This limits admission, with no
guarantee on total memory or the number of OS processes during shutdown.
See `app/src/gui/ipc/host/admission.rs` and [Measurements](#measurements).

`App::prepare_site_navigation` (`app/src/gui/site_navigation.rs`) checks
the destination before sending a request. A swap reserves the new worker,
keeps the browsing context and changes its epoch so late replies from the
old worker are ignored. `App::replace_renderer` clears the old raster,
page state and pending interactions. History entries survive a swap.
Scroll position and unsaved form state can be lost on reload.

**The page stays until a document comes.** For a page of another site the
browser asks first (`app/src/gui/ipc/host/early.rs`) while the tab keeps its
renderer, its page and its input. The request is fixed when it starts: later
changes of the page do not alter who asked for it. Each hop between sites is
planned under the policy of its own site. When the response head is there, a
download goes to the download manager and a 204 or 205 ends the load. Either
way the tab is as it was. For a document `App::on_arrived` swaps the renderer
and offers it the open response, so the server is asked once. The offer
belongs to one tab and epoch and is dropped with them. The process for
the site asked for starts with the request (`ipc::host::ahead`), not with the
answer, unless it would take the last free place; it ends if no document comes. The body is not read
in between, and the last picture of the old page stays until the new page has
one. If the pool has no free place, or the tab shows nothing, the swap comes
first as described above. A navigation another window starts in this one
(`ContextNavigate`) also swaps first.

When a window goes to the process of another site, its record keeps the
identity, group, opener and name of the window and nothing of the document
it left: the origin is opaque until the new document reports its own.
Commands sent to the old document end there. Those that follow the
navigation which moves the window, or came while it showed no document,
wait for the next one. A `javascript:` address runs only in a process of its
document's site and never in that of the browser's pages. A page that sends
its own window to `about:blank` keeps its process and origin there.

In the same process the renderer keeps its page the same way. `pagehide` and
`unload` run when a document takes the page's place. A load that brings none
ends with `FromContent::NoDocument`. A tab opened for a link closes if it
gets only a download.

Both ends count the messages that start or end a load. The renderer answers
each with its number (`FromContent::LoadSeen`): what it sent before the last
one is of an earlier load. Such a document is shown, and takes its place in
the history, while the tab goes on waiting; such an end is not the end of
the load the tab shows.

While a load that the page started is pending, the address field keeps the
address of the page on show. An address the user chose shows at once, and
the page cannot replace that load without a user gesture.

If admission fails, a compatible live page stays usable, including any
editable form. Otherwise the browser can display a notice without a renderer
or page input. A retry can use the original GET. The browser never lends
another site's process to the destination or automatically resubmits a
rejected form.

**Popups and named windows.** A popup starts with the origin recorded at
reservation or the site of a still-matching creator. Before forwarding
`ContextNavigate`, the browser checks the destination, including inherited
blank origins. A cross-site destination or a new opaque `data:` document
goes through `App::on_context_handoff`. The registry checks the context,
tab, epoch and ticket. The UI forwards the command to the replacement worker
or cancels the handoff if it cannot admit it.

**Redirects.** `NetStartNav` identifies the worker by tab and epoch.
`app/src/gui/ipc/host/nav.rs` matches the pending URL ignoring the fragment
and tracks cancellations and replacements with a sequence number. The
broker stops before fetching a cross-site HTTP hop. Only a still-current
navigation can hand the redirect to the UI. The old load ends with
`MOVED_MARKER`. The next worker receives the redirected request and history
decision. After POST, a 301, 302 or 303 becomes GET. A 307 or 308
preserves the method and body. A chain stops before its twentieth
cross-process handoff. The broker also checks the navigation response URL
and redirect chain against the receiving process's site before delivery.

**Commits.** A worker can report same-document HTTP history changes only
within the same scheme, host, port and credentials. Other schemes allow
fragment changes only. A late check catches unexpected cross-site HTTP
commits outside the ordinary broker path, including responses produced
locally by a service worker. It exempts browser-generated documents and can
retry a GET or HEAD navigation once as GET in the right process. An unsafe
method or repeated mismatch retires the worker and stops navigation. This
check happens after the reported commit and cannot undo earlier execution.

**Downloads.** For a brokered top-level download the browser passes the open
response stream to the download manager before sending a body to the
renderer. `DOWNLOAD_TAKEN_MARKER` ends the load without replaying the
request. An embedded document has no download authority.

### Private windows

A private window reserves a fresh temporary profile directory with a
random suffix. If the random source or directory creation fails, startup
stops. The directory inherits the access policy of the Windows temporary
location. On Unix its creation mode is 0700. The private window can read
the normal profile's settings, bookmarks, site rules and filter lists.
The desktop broker keeps private site storage in memory.

The GUI attempts to delete the temporary directory after the window
closes. An interrupted exit or a filesystem error can leave files behind.
Downloads the user saves outside the profile remain on disk.

### Local files and directories

In every mode, headless commands and agent mode included, only a `file:`
document, the `about:` documents that inherit from it and the user's own
actions may load or open `file:` URLs. The engine refuses them to web, `data:`,
`blob:` and sandboxed documents and logs `Not allowed to load local resource`.
The rest of this section is the browser-process check for `file://` renderers.

A browser selection establishes the only allowed root for a `file://`
renderer. `LocalSelection` records the target once and opens it on the first
brokered read. The browser retains the open object for the grant's lifetime.
Opening an HTML file alone excludes sibling scripts and linked pages.
Opening its directory allows eligible descendants to be opened relative
to the retained directory. A new root requires a new process.
A page link may reuse the current grant only in the same tab. A local
commit must match the requested URL apart from the fragment and come
from a file renderer. A mismatch stops without a retry.

`app/src/gui/ipc/host/local_file.rs` requires an absolute local URL with
an empty host and rejects ambiguous components and encoded separators.
Path matching is only a preliminary check. Opens reject symbolic links,
multiply linked regular files and special objects. Linux uses `openat2`
with mount and link restrictions. macOS checks the local filesystem,
device and `O_NOFOLLOW_ANY`. Windows checks the drive and volume, opens
each component relative to a validated directory handle and rejects
offline files, recall attributes and reparse points including NTFS
junctions. Unsupported locations can fail to open.

The broker limits a response to 32 MiB and a directory scan to 16,384
entries. Listings escape names and offer a parent link only below the
selected root. A directory selection can expose many files to that
renderer. Changes to the contents of an open file remain visible.

### Out-of-process iframes

On desktop in process mode, same-site frames can run in their owner's
engine. A cross-site HTTP or HTTPS frame can use an out-of-process iframe
(OOPIF) through `crates/engine/src/frames/remote.rs`. The browser owns the
tree and routes in `app/src/gui/embedded/`. The owner gets a window proxy,
load completion and checked messages. The child's DOM and raster stay out
of the owner process. Load completion tracks each child document and waits
for eager descendants.

- **Navigation.** The browser checks the committed HTTP or HTTPS owner,
  ancestor chain, frame ID, navigation generation and snapshot revision.
  Nested frames inherit script and form restrictions. The browser rebuilds
  a GET or supported form POST up to 512 KiB. Each new child navigation
  gets a fresh epoch and a single-use request. The broker checks source
  restrictions on redirects and enforces `frame-ancestors` and
  `X-Frame-Options` before delivery. The approved URL must match the
  commit apart from the fragment. A local frame GET that redirects across
  sites can switch to a remote load before the foreign hop. A local frame
  POST cannot use that path.
- **Sessions.** Each top-level document has a transient partition. Remote
  documents of the same site in that partition share a network context,
  localStorage, IndexedDB and Cache Storage in memory. An ephemeral cookie
  jar is available only when third-party cookies are allowed. The profile,
  other embedded sites and other top-level documents have separate state.
  Widgets that expect a persistent login can behave differently.
- **Communication.** A `postMessage` can reach a remote child or any
  remote ancestor up to four levels, and replies through `event.source`
  return to the sender. The browser derives the sender origin from its
  record of the committed document and checks `targetOrigin` before
  forwarding. A local subframe posts upward only when it has the same
  origin as its renderer's root. Each sending renderer is rate limited.
  The recipient checks again before dispatch. Message data is limited to
  256 KiB. Named peers with the same direct owner and matching
  document origins can also exchange messages. The browser binds
  [transferred ports](message-port-frame-bridge.md#isolated-documents)
  to both documents and revokes them on navigation. Embedded workers
  have no top-level window binding or access to browser actions such
  as clipboard commands, dialogs and downloads.
- **Composition and input.** The browser matches the owner's frame revision
  to its layout snapshot and clips each child to the viewport and ancestor
  boxes. Fixed and sticky frames carry their owner's scroll constraints.
  Between paints the browser moves the frame and its clip together. When
  the owner flattens those layers, the child follows the last painted
  pixels until the next raster arrives. Only marker pixels still owned by
  the parent can be replaced. A browser-only ownership map drives hit
  testing on the composed surface beneath the browser UI. Pointer, wheel,
  key and text events follow live routes and focus. A visible cross-site
  frame with `pointer-events: none` blocks clicks on the pixels it covers,
  including clicks on the owner behind it. When the frame is hidden, the
  exposed surface can receive new clicks. This restriction can affect sites
  that rely on click-through overlays. A child can pass unused wheel movement
  to its owner. A select menu requires recent input on that
  visible control. Stale input is discarded when a target disappears or
  changes epoch.
- **Limits.** A tree allows four ancestor levels, 48 frame records, ten live
  remote documents and eight site stores. Each remote surface has a limit
  of 4,096 pixels per side and 3,145,728 pixels in total. The tree allows
  6,291,456 surface pixels. If a frame fits the root viewport but exceeds
  a surface limit, the renderer can use a smaller raster. The document
  keeps its CSS viewport and device pixel ratio. The browser samples that
  raster only at device pixels still owned by the frame's marker.
  A load has a 60-second deadline. Frames that
  require an opaque sandbox origin or lack a verified owner chain are
  refused. A denied or failed child can finish the owner's load
  without displaying content. A placement update cannot restart it or
  resubmit its form.

`app/src/gui/ipc/embedding.rs` and `app/src/gui/ipc/host/frame_gate.rs`
define the wire limits and browser checks. See `app/tests/isolated_frames.rs`
for integration coverage.

### Frames far from the viewport

An `<iframe>` without a `loading` attribute starts when its document is
laid out, as the specification says, with one exception: a cross-origin
http(s) frame with a real, visible box (more than 16 CSS px on each side;
not `display: none`, `visibility: hidden`, `opacity: 0`, fixed or sticky, or
off the top or left edge of the document) that is more than 1250 CSS px from the viewport and from
every scrollport at its first layout starts only when it comes within that
distance. It then follows `loading="lazy"`: it does not delay the owner's
`load` event, and its `contentWindow` is the initial `about:blank` meanwhile.
`loading=eager`, an `onload` attribute, handler or listener on the element (one
added later promotes a deferred frame), a later
`src` change, same-origin, `srcdoc` and tiny frames, a document that is still
being parsed past a blocking script, and a disabled-scripting page keep the
eager start. A message posted to a deferred frame starts it at once and is
delivered, in order, after its document has loaded: up to 16 messages of at
most 256 KiB each are kept per frame and further ones are dropped. The same
holds for a message posted to any decided frame that is still loading, and
in the browser for a frame that has not committed or is being restored.
`RABBITHOLE_AUTO_LAZY_FRAMES=0` turns the policy off (`Engine::auto_lazy_frames`).

The browser also follows the root page's scroll for cross-site frames. A frame
more than a third of a viewport height away stops being composited, gets
`SetActive(false)` and `Throttle(true)`: its renderer runs no animation
frames and no CSS animation ticks (so there are no paints or frames sent) and
batches timers to at most one a second. A frame that nobody can see is
throttled the same way whatever its distance: one that is hidden, or whose
tab is not the visible one (a background tab). A frame whose clip is
empty is not composited and causes no redraws of the page, but distance or
visibility, not the clip, decides the throttle. A document that is still loading, plays media, waits for a
fetch, XHR or socket, or received a message in the last three seconds is not
throttled. `document.hidden` and `visibilitychange` follow the tab, not the
frame. The distance is measured against the root document's scroll, so a frame
inside an inner scroller or carousel is judged by where that scroller sits;
the engine's lazy start does follow inner scrollports.

Frames are released in two ways, with the same safety rules: only a frame
more than a screen and a half away qualifies, that is root-owned, committed,
older than five seconds, was loaded by a GET, and that the user never touched
and that never exchanged messages with the owner, has no focus, scroll or
media (reported by the renderer in its page state), still shows the URL it was
loaded with (a URL with a token-like query never qualifies) and hosts no
frames. (1) A budget: a page keeps at most clamp(RAM in GB + 1, 3, 8) live
frame documents; before a frame starts or is restored, and on every scroll
update, the farthest qualifying frames beyond the budget are released
(`isolation embedded evicted id=... reason=budget` in the Android log).
(2) Real memory pressure (`release_memory`, a trim level beyond "caches", low
memory) releases every qualifying frame (`reason=pressure`). A released frame
reloads when the viewport comes within a screen of it, or when a message is
posted to it (messages wait for the load, in order); a refused reload shows
the retry placeholder. Freed allocator pages
are returned to the operating system once frames are removed (see
[script heap memory](js-memory.md#returning-freed-memory)). A frame covered by an opaque element is not detected
yet. Known limits: cross-process frames nested under a far frame are not
throttled by this distance (only the root's direct frames are followed), and
the browser recomputes distances on every event-loop pass.

### Animation rate of untouched embedded frames

A cross-origin embedded frame that the user has not touched or typed into
runs its CSS animation steps at up to 30 frames per second. Input to the
frame lifts the limit. Video, audio and animated images are not stepped by
it, and the owner page is not limited. `RH_EMBED_ANIM_FPS` overrides the
rate on desktop (`0` or `off` removes the cap; a number of at least 1
replaces 30); on Android the property `debug.rabbithole.embedfps` (adb only)
does the same. See [diagnostics](diagnostics.md).

### Session checks

`ui-session` drives the real `App` headlessly, including cross-site swaps,
popups and embedded documents. It does not exercise a native window.
Use `wheel X Y DX DY` for a wheel event at viewport coordinates X and Y.
All four values are in CSS pixels. Positive deltas scroll right and down.
An immediate `shot NAME` captures the browser before processing more renderer
messages. Use `wait` and another `shot` to compare with the next painted frame.

`ui-bench` uses a temporary profile, follows site redirects and composites
remote frames through the browser's frame tree. A child paint cannot count
as a top-level paint or complete the benchmark probe.

### Utility processes

Ambiguous opaque responses can start a short-lived sandboxed parser
[through the network broker](#network-broker-milestone-2). A separate GPU
or media process remains future work. The browser opens one audio output
per renderer that requests one.

## IPC

### Transport

| Platform | Channel | Handle passing |
|---|---|---|
| Linux | `socketpair(AF_UNIX, SOCK_STREAM)`, child end as fd 3 | `SCM_RIGHTS` |
| macOS | `socketpair(AF_UNIX, SOCK_STREAM)`, child end as fd 3 | `SCM_RIGHTS` |
| Windows (experimental) | local duplex named pipe, client handle inherited | `DuplicateHandle` into the child only |
| Android browser, lab and preview | bound service with a one-time `ParcelFileDescriptor` transfer over Binder, then the same stream protocol | `SCM_RIGHTS` on the socket |

One channel connects the browser to each renderer. A reader thread
receives messages and a writer thread drains the outgoing queue. The frame
header carries a little-endian `u32` payload length and a kind byte. Windows
adds a `u64` child-local handle, zero when absent. The browser refuses
inbound handles. Control payloads are limited to 64 MiB. macOS sends pixel
fragments of up to 64 KiB under a separate message kind.

On Unix, the child inherits the socket on fd 3. Linux sets
`PR_SET_PDEATHSIG(SIGKILL)`, which follows the thread that started the child.
On macOS a thread of the child watches the browser process with `kqueue` and
ends the child when it is gone. Windows uses a local pipe and a job object.
Renderers also exit on channel EOF. A disposable response parser uses a separate
channel with its own first message and no tab protocol.

### Serialization

`app/src/gui/ipc/wire.rs` encodes little-endian integers, length-prefixed
strings and vectors and tagged enums. The decoders check lengths and tags.
`protocol.rs` carries tab messages inside process envelopes. `StartTab`
identifies the worker, its epoch, site and optional embedding parameters.
The browser strips the download directory and filters per-site settings
before transmission. It keeps the parent frame policy for broker checks.

An address crosses as its parts. `Url::decode` takes them only if they are
the parts of its text (`Url::is_canonical`), in every message and for every
scheme. The path of an opaque address, such as `data:`, is checked in place
and may end in spaces. Length limits apply where an address is used.

Worker events must match a tab and epoch on that connection. Remote frame
snapshots also carry a revision. The browser ignores stale routes and
rejects forged redirect events. Protocol errors can close the whole channel.
Redirect callbacks use request IDs and replies. Download controls stay in
the browser. Frame metadata carries the remote layout revision and video
stream information. Raster timing diagnostics stay in the renderer.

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
  foreground to its own size. Inline frames on Linux and Windows omit
  the video layer.
- The renderer keeps the layer of the last frame of each tab alive (that
  keeps the decoder's wake-up registered) and a pump thread per tab: on every
  new decoded picture it reserves one of up to three credits per stream.
  Linux and Windows copy `pic.rgba` into mapped shared memory. macOS sends the pixel
  fragments over the socket. The renderer then sends `VideoPicture { tab, epoch,
  stream, buffer, buffer_len, width, height, seq }`. No free buffer means the
  picture is skipped;
  a `VideoRelease` nudges the pump to send the latest one. All video buffers
  of a renderer together stay under 192 MiB.
- The browser keeps the latest picture of each stream. The compositor reads
  a Linux mapping or a browser-owned image on macOS and Windows. The browser sends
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

**H.264 across processes (Android isolated renderer).** The isolated
service has no platform codec, hardware access or extra permission, so the
browser decodes H.264 for it, in the way Chrome brokers MediaCodec. The
renderer keeps demuxing (MP4 and MSE), A/V sync, seeking and the video layer
path; only the decoder object differs (`app/src/gui/ipc/android/avc.rs`,
`crates/media/src/android_avc.rs`, messages in `protocol/avc.rs`).

- The browser probes `AMediaCodec` once, on a thread started with the host,
  and passes the result in `Hello { avc }`. The renderer answers
  `canPlayType` and `MediaSource.isTypeSupported` from it and never queries
  the platform itself.
- A player's decoder sends `AvcRequest::Open { tab, epoch, decoder, config }`
  (the avcC record), then one `Decode { seq, pts_us, data }` per access unit
  and waits for `AvcReply::Pictures` with the same `seq`; `End` drains the
  reordered pictures, `Flush` follows a seek and `Close` ends the decoder.
  The tab comes from the content thread that created the player.
- The browser runs one thread per decoder with the same `AMediaCodec` code as
  thread mode, asking for NV12 or I420 output, and returns only the visible
  rectangle as compact 4:2:0 (1.5 bytes per pixel, at most 8 pictures and
  40 MiB per answer). The renderer converts it to RGBA and hands the frames to
  its player, which shares them with the UI like any decoded picture.
- Everything from the renderer is untrusted. Decoding caps a configuration
  at 64 KiB and an access unit at 4 MiB. The browser accepts a coded size up
  to 4096 per side and 4096 × 2304 pixels, at most 4 decoders and two 2160p
  streams of pixels per process, 8 platform decoders in all, 4 queued
  requests per decoder and 32 access units the codec has not taken; a
  replay history keeps at most 8 MiB and a decoder holds at most 16
  pictures (48 MiB) between answers. Exceeding a budget is a refusal
  (`Opened { ok: false }`, or `failed` in the answer). Reusing a decoder
  number, a request for a decoder of another tab or epoch, or more queued
  work than a waiting renderer produces is a protocol violation and ends the
  process.
- Decoders belong to one process and one tab, and are never shared. They end
  on `Close`, when their tab leaves the process (tab closed or navigated to
  another process) and when the renderer exits or crashes; the thread then
  stops and deletes the codec.
- Audio is unchanged: the renderer decodes AAC-LC and the LC core of HE-AAC
  with Symphonia and sends PCM. It no longer tries the `AMediaCodec` AAC
  fallback, so an AAC stream Symphonia refuses is unsupported there.
- A timeout (8 s to open, 5 s per access unit) marks the decoder failed and
  the element reports a decode error.

**Remaining gaps of video and audio.**

- Every picture crosses the process boundary as CPU pixel data. When the
  compositor holds all three credits for a stream, the pump skips the picture.
- Inline frames on Linux and Windows omit the video layer when a shared
  buffer is unavailable.
- A frame carries one video layer. In thread mode every video of a page
  can be a layer (the video fast path); renderer processes turn that path off
  (`RH_MEDIA_FAST=0`), so only a lone video is a layer there and the others
  are painted into the page raster, as before.
- The worker still paints frames while a video plays. The
  [media measurements](#measurements) record the scope and conditions of
  the earlier macOS runs.
- Audio goes over the message channel (about 100 messages a second while a
  stream runs), not a shared-memory ring; one output per renderer process, so
  two renderers playing at once open two device streams the OS mixes.
- The original media smoke run above did not cover Linux. The Linux
  renderer uses seccomp and, where available, Landlock. H.264 remains
  unsupported on Linux.
- The H.264 rules for the macOS profile were found on one Mac (Apple M5).

### Synchronous calls

Some engine operations require a reply before script can continue.
A request ID routes the response to the waiting renderer thread. Other
workers can continue processing messages.

- `WindowHost` (`open`, `info`, `navigate`, `focus`, `close`, `set_name`,
  `post_message`, `disown`, `document_changed`) and the registry calls made by
  the worker (`ready`, `acknowledge`, `prepare_blank`, `allow_javascript`). A
  `RemoteWindowHost` in the renderer forwards them; the browser runs the
  existing `RendererWindowHost` checks for the (tab, epoch) the connection
  owns. A renderer can only act for tabs the browser placed in it.
- `document.cookie` get and set through the browser's cookie broker.
- localStorage loads, IndexedDB operations and Cache Storage calls use the
  [broker for the worker's partition](#brokers-and-the-strict-site-policy).
- Synchronous XHR waits for a brokered fetch.

A browser network thread can wait for flow-control credit, a redirect
decision or a parser verdict. These waits run outside the UI thread.

### Liveness and crashes

- Workers report busy and idle transitions. `ContentHandle::busy_for`
  drives the unresponsive-page UI.
- A caught worker panic reports `FromContent::Crashed` for that worker.
  A process exit or fatal protocol error affects all its workers. The
  browser handles tab crashes and stops affected remote frames separately.
- Closing a worker sends `Shutdown`. When the last worker leaves, the
  browser closes the channel and can kill a stalled process after a grace
  period. Replacing a hung worker in a shared renderer leaves its peers
  running. The abandoned thread can still consume CPU until the process
  exits.

## What moves where

The table compares the original desktop milestones. Embedded documents
use the temporary stores described [above](#out-of-process-iframes).
See [Frame transport](#frame-transport) and [Sandbox per platform](#sandbox-per-platform)
for the current platform differences.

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
| Time zone data | lazily on use | preloaded during renderer startup |
| Cryptographic randomness | on demand | operating system source available within the sandbox |

### Network broker (milestone 2)

The renderer's `Fetcher` delegates HTTP to the browser. The browser runs
the fetch, redirect loop, cookie and cache decisions, request filtering
and CORS checks. WebSocket and EventSource also use brokered streams.
WebRTC data channels remain unavailable in sandboxed renderers because
UDP has no broker.

**Opaque Response Blocking (ORB).** Before sending a response head,
`app/src/gui/ipc/host.rs` invokes `MediaRanges::gate_protected` in
`crates/net/src/orb/protected.rs`. The gate covers cross-origin `no-cors`
and implicit element loads, including cross-origin hops along a redirect
chain. Navigations and explicit CORS or same-origin requests follow
separate checks.

The broker considers MIME type, status, `nosniff`, request destination and
range state. When necessary it inspects up to 1 KiB for document prefixes,
JSON protection prefixes or binary signatures. A media seek requires a
recognized start for the same GET, origin, destination, initial and final
URLs, tab, epoch and credential policy. An explicit Fetch request cannot
issue a media grant. CSS and JavaScript MIME types have shorter checks.
An ambiguous candidate for classic script requires a complete syntax check.
A refusal returns a network error before delivering the response.

The browser buffers at most 2 MiB per candidate and holds at most 16 such
buffers across renderers. `app/src/gui/ipc/orb_parser.rs` admits up to two
concurrent checks. One five-second deadline covers admission, launch, IPC,
parsing and exit. A disposable child must report the expected sandbox before
receiving input. It uses the classic script decoder, with a byte order
mark taking precedence over the encoding hint. It rejects JSON before and
after decoding and checks the entire script, including function bodies and early
errors, without executing it. Success requires an affirmative reply and a
clean exit. On Windows the parser's job also caps committed memory at
512 MiB. The browser checks that the suspended child prohibits dynamic
code generation with no thread opt-out or remote downgrade. The child
rechecks these limits before accepting a script.
An unavailable sandbox, excess size, timeout or parser failure
can therefore break a legitimate resource. On Unix, disabling the renderer
sandbox also prevents the parser from returning a positive verdict.

Element loads can receive approved bytes. Fetch API opaque and opaque
redirect bodies stay in the browser even after a successful check. For an
opaque response the broker also withholds the final URL and redirect list.
Thread mode can enable a simpler prefix filter with `RH_ORB=1`. It has no
isolated parser.

### Brokers and the strict site policy

After `Hello` the renderer disables direct network access through
`transport::forbid_direct_network()`. The browser applies
`app/src/gui/ipc/policy.rs` and `app/src/gui/ipc/host/frame_gate.rs` to
broker requests. The OS sandbox separately restricts direct system calls.

**Protocol.** `app/src/gui/ipc/protocol.rs` defines the following exchanges.

- `NetTab` associates a request ID with a tab and epoch for `NetStart` or
  `WsConnect`. `NetStartNav` carries its own tab and epoch for a top-level
  or remote document load. The browser checks that the worker is live.
  Remote loads consume the browser's saved request after matching the
  URL, method and destination.
- The browser replies with `NetHead`, `NetData` chunks up to 64 KiB and
  `NetEnd`. `NetAck` replenishes the 512 KiB stream window. `NetCancel`
  aborts a transfer. For a renderer redirect callback the browser sends
  `RedirectCheck` and waits up to ten seconds for `RedirectCheckReply`.
  Missing replies block the hop.
- Fetches run on browser worker threads. A process can have up to 128
  combined streams, WebSockets and file reads in flight. Per-site tracker
  exceptions use the top-level page recorded by the browser. An unbound
  request gets the global setting without exceptions. The browser counts
  blocked requests per worker. Cosmetic filtering stays in the renderer.
- `WsConnect` and `WsOpen` establish a WebSocket. `WsData` and `WsClose`
  carry frame bytes and closure. Reads use `NetAck` and writes use a
  bounded queue. The renderer handles the WebSocket framing.
- `ReadFile` is a browser RPC subject to the current
  [file grant](#local-files-and-directories).
- `LocalLoad`, `LocalSet`, `LocalClear`, `IdbLoad` and `IdbChange` use
  `FileStorageBroker::shared` with the stores assigned to the renderer.
  localStorage mutations are sent asynchronously in channel order.
  Persistent top-level stores use the profile. Private windows and
  embedded partitions use separate stores.
  An origin is accepted only as `Url::origin` writes it, or `file://`.
- Cache Storage calls use the browser's store for the partition. The
  browser checks the site, trustworthy origin, cache identity, revision and
  budgets before accepting changes. The renderer cannot select the profile
  path or clear another origin. Private windows use their own store. A remote
  write admits at most 1 MiB of JSON metadata per entry and a 64 KiB request
  URL. Collections are bounded at 65,536 elements and each message must fit
  the transport. An oversized result reports a quota failure.
- `document.cookie` reads and writes go through the browser. The browser
  alone attaches and stores HTTP cookies and withholds `HttpOnly` values
  from this interface.
- `Hello` carries the private flag and newer filter lists for cosmetic
  filtering. Profile paths stay out of this message.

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
can delay the calling thread. The last owner of a disk registry explicitly
releases the profile lock on close, even if a duplicate of the underlying
file handle remains open.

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

**Site policy.** A process keeps its original site grant for its lifetime.
The same broker rules apply under `site` and `per-tab`.

- HTTP requests require canonical HTTP or HTTPS URLs without embedded
  credentials. The broker validates method and header syntax, rejects
  `CONNECT`, `TRACE` and `TRACK` and removes forbidden request headers.
  A navigation can only fetch documents within the assigned site.
- For subresources, the policy uses the initiator or referrer. A foreign
  web initiator disables cookies and credentialed caching and removes
  `Authorization`. An unknown initiator defaults to the process's web
  site when available. Before CORS and ORB, the broker replaces an
  untrusted initiator with the assigned web site or `about:blank` and
  removes invalid referrers. A renderer cannot claim a different site
  to bypass the cross-origin response check.
- WebSockets require `ws` or `wss`, valid protocol tokens and an effective
  HTTP or HTTPS initiator within the process's site. A foreign initiator
  is refused.
- Cookies and origin storage are restricted by site. Opaque origins have
  no storage. A window can report an opaque origin or one within its own
  site. Local reads additionally require the selected file or directory.
- Limits include 64 KiB URLs, 32-byte methods, 128 headers totalling at
  most 256 KiB, 32 MiB request bodies and 16 KiB cookie strings.
  WebSockets allow 32 subprotocols, 1 MiB per IPC data message and an
  8 MiB write queue.

**Remaining limits.** The broker trusts a renderer to distinguish origins
within its site. Separate origin stores and ordinary script access rules
do not isolate those origins after a renderer compromise. Site grants also
permit requests on behalf of the assigned site. Concurrency and per-origin
quotas do not impose a general rate limit or a site-wide origin count.
A localStorage change is not pushed to every process that already loaded
that origin.

## JIT policy per process

In process mode page code runs in renderers. JavaScript and WebAssembly
share the `ExecMem` allocator in `crates/jit/src/lib.rs`. It charges whole
pages against limits of 48 MiB per image and 192 MiB per process, including
trampolines, unfinished mappings and images awaiting unwind retirement.
The limits cover JIT mappings only. Functions can remain interpreted when
compilation or executable allocation fails.

- Linux and Android use writable pages during emission, then `mprotect`
  to switch to read and execute. The Linux seccomp filter rejects simultaneous
  write and execute permissions on `mmap` and `mprotect`.
- Apple silicon uses `MAP_JIT` and `pthread_jit_write_protect_np` to switch
  permissions per thread. A hardened runtime build needs the
  `com.apple.security.cs.allow-jit` entitlement.
- Windows checks the writable mapping with `VirtualQuery`, seals it with
  `VirtualProtect`, flushes the instruction cache and verifies read and
  execute permissions across the whole image. The x64 JavaScript compiler
  also registers unwind metadata before publishing code.

The JavaScript x86-64 and AArch64 backends read source literals from
non-executable constant arrays. The x86-64 WebAssembly compiler reads
literal values and large offsets from data or the instruction array.
Template constants, runtime addresses and small displacements can still
appear in native code. These changes do not implement randomized constant
blinding or protect against arbitrary native code within the renderer.

`RABBITHOLE_JIT=off` controls JavaScript. The x86-64 WebAssembly compiler
checks `RH_WASM_JIT=0` independently. The Windows launcher passes the
normalized JavaScript switch, threshold, WebAssembly switch and GC stress
mode to its renderers. Only the parsed values cross the process boundary.
With both switches explicitly off, Windows also prohibits dynamic code in
the renderer. Turning off JavaScript compilation alone leaves the WebAssembly
compiler available.

## Sandbox per platform

**Linux and macOS.** After `Hello`, `renderer::run` configures the
broker clients, disables direct network access and warms up time zone data.
It enters the OS sandbox before starting the writer, busy monitor and
content workers. An error applying the sandbox exits with code 4
(`EXIT_SANDBOX`). The renderer reports the active layers once through
`ToBrowser::Sandbox`. The browser records them per process for diagnostics,
including `ui-bench`. The renderer self-test checks restricted file, socket
and process operations alongside a brokered page load.

On Linux and macOS, `RH_SANDBOX=0` disables the renderer sandbox. The renderer
logs this once and reports an empty layer list. On Linux, `RH_SANDBOX_STRICT=1`
makes the filter kill the process on a syscall outside the allowlist instead
of returning `EPERM`.

**Windows.** The browser applies restrictions at process creation and verifies
them before resuming the renderer. The renderer verifies them again at startup.
`RH_SANDBOX=0` has no effect on this path. See [Windows](#windows-experimental)
for the launch checks. Thread mode has no renderer sandbox on any platform.

**Startup and resource access.**

- The browser scans fonts once and sends a `FontCatalog` after `Hello` when
  system fonts are enabled. The catalog contains face metadata and indices.
  A worker requests a file by index with `FontOpen`. The browser accepts
  regular files up to 512 MiB and grants a read-only descriptor on Unix or
  a duplicated handle on Windows. The first use of a font can require an
  IPC round trip. Without the catalog, pages use bundled fonts.
- Time zones: `rabbithole_js::builtins::intl::preload_time_zones()` loads the
  local zone (`TZ`, `/etc/localtime`) and the zone name table. A zone looked up
  by name later (`timeZone: "Asia/Tokyo"`) reads its zoneinfo file on demand and
  falls back to the embedded database when the read fails, which has the same
  rules.
- `scripting::fill_random` and WebSocket framing use
  `rabbithole_sandbox::random_bytes`. It calls
  [ProcessPrng](https://learn.microsoft.com/en-us/windows/win32/seccng/processprng)
  on Windows, `getrandom` on Linux x86-64 and AArch64 and `getentropy` on
  macOS. A failed operation discards the buffer. Web Crypto reports an
  error before changing the requested view. Blob and MediaSource URLs
  enter the registry only after their UUID has been generated. The browser
  supplies the HTTP/1.1 WebSocket handshake nonce for brokered connections.
  The renderer generates a fresh mask for each client frame, including
  control frames. Failure to obtain a mask stops the writer.
- The browser owns frame and video allocations. The renderer uses the
  [platform-specific transport](#frame-transport) for pixel data.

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
- On Windows, Win32k lockdown can prevent Media Foundation from loading.
  H.264 and the platform AAC fallback can be unavailable. The optional
  [AVC experiment](media.md#windows-avc-experiment) requires a separate
  build feature and explicit runtime opt-in after sandbox verification.
- Direct sockets are refused. WebRTC has no UDP broker.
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
browser verifies the suspended child before resuming it. After `Hello` the
renderer verifies its token, empty capability list, job limits and Win32k
policy before starting workers. The browser requires exactly one initial
`Sandbox` report listing `restricted token`, `LPAC`, `job` and
`Win32k lockdown` in that order. It refuses earlier requests, malformed reports and
duplicates. A launch failure reports a crashed tab. If the replacement fails
before painting the crash page, the browser waits for a new navigation.
Windows has no unsandboxed retry or `RH_SANDBOX=0` mode.

The process creation policy disables legacy extension points and rejects
executable images from remote locations or with a low mandatory integrity
label. It prefers System32 when resolving DLL names. The browser and child
both query the enforced policies. Audit flags alone fail these checks.

Every role of the Windows program, the browser process included, loads
libraries named without a path from the system directory only: the linker
records the rule for the image's imports and `main` sets it for the rest
before anything else. Imports that load further libraries while the program
starts (ADVAPI32, NCRYPT) are delayed until after that. The browser starts `explorer` and `rundll32` by their
full path and reads the registered https handler through the registry API.

The process starts detached from the console. MSVC delays loading the GUI
libraries until the browser uses them. The renderer environment includes
`LOCALAPPDATA` for AppContainer initialization, `SystemRoot`, the pipe handle
and selected runtime switches. The browser profile and proxy settings stay
in the browser. When Windows rejects the LPAC token query with invalid
parameter, both processes require the kernel token attribute
`WIN://NOALLAPPPKG` to equal one. This fallback applies only to
`ERROR_INVALID_PARAMETER` for that query. Negative or malformed replies
fail verification. See `app/src/gui/ipc/windows/child.rs`,
`app/src/gui/ipc/windows/lpac.rs` and `valid_startup_message` in
`app/src/gui/ipc/host.rs`.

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

<a id="android-later-milestone"></a>
### Android

The regular package enables isolated renderers by default. The
[Android renderer lab](android-isolation.md) and the
[browser preview](android-preview.md) are separate test packages. Each
manifest declares ten non-exported isolated services. After a Binder identity check, a
service loads `librabbithole.so`, takes the socket over JNI and runs
the same renderer protocol. Only the lab uses a private probe file and
a loopback server owned by the browser. The browser grants fixed-size
shared images and takes bounded private snapshots. Every service gets
its own [thread-local key budget](android-tls-keys.md).

Android allows four active top-level site processes, internal pages
included, and four for [embedded documents](android-frames.md). It uses
the desktop admission rules (`app/src/gui/ipc/host/admission.rs`) without
a reserved internal process. Both pools
require an exact single-site grant for reuse. A sole tab may borrow a
transition slot when leaving a dedicated process. A draining binding stays
unavailable until shutdown. Other new sites must wait for a slot.
See the [preview checks](android-preview.md). Loss of a
top-level service leaves a native retry panel in the lab. In the preview
and ordinary browser the UI paints a message and waits for Reload or
another navigation. A lost embedded service clears the affected frames.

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
3. **Android** uses isolated services by default in this tree, with a
   separate embedded process pool and memory pressure handling.
4. **Windows** uses named pipes, a restricted token, a single-process job,
   LPAC and Win32k lockdown. Enabled by default on x64 MSVC. Native tests
   cover the security restrictions, navigation and renderer recovery.
   [Single-machine measurements on 13 December 2026](benchmarks/windows-2026-12-13.md)
   cover the earlier validation candidate. See the [media limitations](media.md#video).
5. **Out-of-process iframes** are implemented for supported cross-site
   HTTP and HTTPS documents on desktop and Android. [Session, input and rendering
   limits](#out-of-process-iframes) still apply.
6. **Default process mode** is enabled on Linux, macOS and Windows x64
   MSVC with an explicit thread-mode override.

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
