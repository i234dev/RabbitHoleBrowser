# Script heap memory and navigation teardown

Status of the memory work for 0.2.65 (branch `memory-065`). All numbers
below were measured on 2026-12-09 with the synthetic page
`tests/pages/heavy-app.html` (45 000 component objects, 6 400 DOM rows,
a 7 MB JSON payload) and `tests/pages/light.html`.

## Measuring

- `Realm::heap_census()` (`crates/js/src/census.rs`) walks the heap once
  and reports bytes per category: object table, property vectors,
  accessors, dictionaries, elements, scopes, closures, host wrappers,
  strings (with the bytes duplicated by content), shapes, bytecode.
- `Page::memory_census()` (`crates/engine/src/census.rs`) adds the DOM,
  styles, layout boxes, display list and images.
- `crates/engine/examples/mem_census.rs <file.html> [--wait-ms N]
  [--compact]` prints both, then times a full collection, the page drop
  and the allocator reclaim.
- On Android the content thread logs `rh-mem` lines (logcat tag
  `RabbitHole`): `navigated drop_old=...`, `teardown ...`,
  `first_paint commit_to_frame=...` and the background reclaim results.
  The heap census is added to memory reports only when the system
  property `debug.rabbithole.census` is `1` (it walks the whole heap).

## Smaller objects

- `Property` is 16 bytes (was 24): an accessor keeps its getter in the
  value word and its setter as an object id.
- `Closure` is 32 bytes (was 88): the fields only arrows and class
  constructors use live in a box that only those closures allocate.
- After the post-load idle collection that the browser requests, an
  idle-only pass (`crates/js/src/compact.rs`) shares equal value strings
  and trims unused room in property and element vectors, in slices of the
  idle budget. Collections paced by allocation never run it.

Mac (M5, arm64, JIT on, after a full collection, `mem_census --compact`,
4 ms slices):

| | before | 16-byte properties, 32-byte closures | + idle compaction |
|---|---|---|---|
| script heap (census) | 195.2 MiB | 167.9 MiB | 124.3 MiB |
| property vectors | 59.8 MiB | 39.8 MiB | 29.2 MiB |
| strings | 41.3 MiB | 41.3 MiB | 8.6 MiB |
| closures | 11.7 MiB | 4.4 MiB | 4.4 MiB |
| page total (counting allocator) | 281.0 MB | 254.1 MB | 211.6 MB |

The compaction pass took 18 idle calls, 73 ms in total, at most 6.4 ms
per call.

## Navigation without a long pause

Before, the content thread dropped the old page and then walked every
free list of the allocator inside the navigation, before the new page
could paint.

Now:

- The old page's script heap is parked when its realm is dropped
  (`heap::defer_teardown`, `Heap::drain_step`) and freed from the
  content loop in slices: up to 4 ms when idle, 2 ms per busy turn, 8 ms
  once the teardown is older than 3 s.
- The passive parts of the old page (layout boxes, style vectors,
  display list, style sheets, image handles) are freed the same way
  (`crates/engine/src/deadpage.rs`). Scripts, timers, media, frames and
  counters still stop at the navigation as before.
- While the old page is torn down, what it frees, and the blocks the
  thread cached before the navigation, are kept apart from what the new
  page allocates (`alloc::quarantine_cache`, `alloc::quarantine_frees`),
  so the new page does not fill the old page's chunks.
- When the teardown ends, a background thread (`rh-reclaim`) gives whole
  chunks back and decommits fully free pages
  (`alloc::reclaim_quarantine_in_background`). The post-load settle uses
  `alloc::reclaim_in_background`. Windows keeps no reclaim (as before).

Phones, heavy-app.html?loop (heavy and light page alternate in one tab,
5 heavy-to-light navigations per phone, release APKs built on the Mac):

| | A50 before | A50 after | S8 before | S8 after |
|---|---|---|---|---|
| synchronous work at commit | 237-257 ms drop + 150-180 ms reclaim | 10-13 ms | 331-363 ms drop + 242-339 ms reclaim | 10-11 ms (light to heavy: 30-44 ms) |
| commit to first frame | 393-439 ms | 33-41 ms | 578-707 ms | 30-38 ms |
| longest teardown slice | - | 10.7 ms | - | 7.7 ms |
| whole chunks returned per navigation | 485-552 | 363-433 | 475-527 | 304-488 |
| native heap PSS, heavy page | 364-418 MB | 330-368 MB | noisy | noisy |
| native heap PSS, light page after it | 98-122 MB | 107-134 MB | noisy | noisy |

"Before" is next-065 9c9efaf7 plus the census logging; "after" is the
branch at the teardown commit. S8 PSS samples were too noisy (other tabs
restore at start) to compare.

## Known limits

- Host payloads inside the old heap (DOM node handles, closed body
  streams) are dropped during the teardown, a few hundred milliseconds
  after the navigation instead of at it.
- While the old page is torn down the new page allocates from fresh
  chunks, so the peak is the sum of both for that time.
- The allocator test `reclaim_decommits_pages_around_long_lived_blocks`
  only asks for a few decommitted pages: other tests of the same process
  share the allocator's pool.

## Memory report and offline corpus

- `debug {"memory":true}` in agent mode (`rabbithole agent --images
  --system-fonts`) prints one JSON document: per tab the JS heap census
  categories, DOM, style and style sheets, layout, display list, script
  sources and images; for the process the fonts (per face kind, SFNT bytes
  and how often a buffer is held, parsed-face estimate, glyph, shaping and
  color caches), the shared caches, the allocator's live bytes, RSS, peak
  RSS, PSS and private dirty (Linux), and the unaccounted remainder. It
  collects every heap first unless `"gc":false`. Each tab also lists the
  collector's pacing state (`gc_pacing`: byte base and budget, object
  threshold, collections started by what made them due).
- `alloc::process_bytes_in_use()` is the live byte count of the whole
  process. The per-thread `thread_bytes_in_use()` only means anything as a
  difference over a short time: a block allocated on one thread and freed on
  another (frame pixels sent to the window thread, messages) raises the
  first thread's counter for good, so over a session it drifts far from what
  the page holds. The `rh-mem` line shows both (`thread_net`, `proc_live`).
- `RH_NET_RECORD=<dir>` stores every network exchange (decoded body, headers
  as received); `RH_NET_REPLAY=<dir>` serves only from such a directory and
  never opens a connection (a request without an exact match falls back to
  the URL without its query, then to the path, then fails). Test tools only.
