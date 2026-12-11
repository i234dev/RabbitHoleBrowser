# Document stylesheet insertion and frame scheduling, 2026-12-11

The base was `5d5d6100` and the candidate was `540bd883`. The two builds
used the same [synthetic feed example](../../crates/engine/examples/shadow_feed_bench.rs).

## Synthetic feed

Dell WSL2 x86-64, Intel Core i7-12700H, rustc 1.99.1, Cargo release profile
without the engine's JIT feature. Each process was pinned to logical CPU 2.
The host was reserved for the benchmark and its one-minute load average
ranged from 3.15 to 5.96 at the start of the runs.

The feed started with 500 posts and 12,022 DOM nodes in a 412 × 800 CSS-pixel
viewport. Components used shared adopted sheets in shadow roots, with slots,
parts, and a sticky header. The document sheet was generated from 3,000
entries with several selector shapes. Later phases added components, sheets,
and further posts. Each process ended with 22,409 nodes.

The fresh-process pairs ran in base–candidate, candidate–base, and
base–candidate order. Each invocation ran these phases in order.

1. Load and first layout, followed by five warm-up ticks.
2. Attribute toggles, separate forced-layout reads, and batches of 20 forced-layout reads.
3. Register a component type and add posts with it, then run `addStyle`,
   `addStyleMatching`, `insertRule`, `adoptDoc`, and `replaceShared`.
4. Run `stepBody`, `stepBodyDark`, `stepFeed`, `stepHeader`, `stepVar`,
   and `stepHostClass`.
5. Invalidate the page and time full style, layout, and display-list updates.
6. Append 25 posts and force a layout read after each batch, then time ticks
   and presents after attribute changes.

The table gives the median of the three per-process medians, in milliseconds.
Sheet operations and the grouped forced-layout reads each used nine samples
per process.

| Operation | Base | Candidate |
| --- | ---: | ---: |
| Append a document `<style>` whose selector matches no element | 129.575 | 11.703 |
| Append a document `<style>` that changes one post's padding | 133.849 | 13.298 |
| Append a sheet to `document.adoptedStyleSheets` | 128.929 | 2.941 |
| Edit an existing document sheet with `insertRule()` | 129.249 | 130.796 |
| Edit the shared shadow-root sheet with `insertRule()` | 213.723 | 225.800 |
| Toggle an attribute and force a layout read, per step in a batch of 20 | 1.181 | 1.123 |
| Full layout after explicit invalidation, six samples per process | 33.249 | 35.239 |

The shared shadow-sheet edit and full layout controls took longer in this
synthetic sequence, after several document stylesheet insertions.

Run the same workload in each build with
`RH_FEED_POSTS=500 RH_FEED_DOCRULES=3000 RH_FEED_ITERS=36 RH_FEED_MODE=adopted`
and the `shadow_feed_bench` engine example.

| Example executable | SHA-256 |
| --- | --- |
| Base | `730f7ee26ceb9e5e9b47b017938bf32b9b5562aba57596574dd51c62e7f75f03` |
| Candidate | `5a729233426f8cb94407290ec6b0bc3bc88a5194c01987d51dd720bf2b1cb383` |

## Frame scheduling and style validation

On the candidate, all 38 incremental tests and the frame scheduling test
passed in the Dell release profile. The stylesheet insertion tests compare
the incrementally maintained styles, layout and display list against a full
computation, including sheet order and shadow-root cases. On the base, the
same suite passed 37 of 38 tests. The insertion test failed because the
full-style pass count rose from one to three after two insertions.

The frame fixture runs a three-second callback in a sandboxed iframe while
the main document and a nested frame run short repeating timers. Over
14.23 seconds, the candidate ran 449 main-document timer callbacks and
received 226 messages from the nested frame in 675 scheduled ticks. The
longest tick was 3.002 s across the entire run and 239.7 ms after the first
ten seconds.

The same frame test on the base, in the same profile, ran five main-document
timer callbacks and received five nested-frame messages in six scheduled
ticks over 14.63 seconds. It failed the assertion for at least 150
main-document callbacks. The nested-frame threshold was 80 messages. The
longest tick was 3.002 s, and the longest tick after the first ten seconds
was 3.000 s, above the 900 ms test limit.
