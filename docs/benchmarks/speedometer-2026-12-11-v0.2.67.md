# Speedometer 3.1 and renderer processes on RabbitHole 0.2.67 candidate

On 11 December 2026, paired Speedometer 3.1 runs on a MacBook Air M5
measured the engine in candidate `8c98ca79` against 0.2.65 (`b926a44f`),
and the browser UI with threads and renderer processes in the same
candidate binary. Separate pairs measured the first frame and memory of
one local tab.

| Comparison | Pairs | Median by mode or revision | Median paired change [min, max] |
| --- | ---: | --- | --- |
| Engine `shot`, `b926a44f` → `8c98ca79` | 20 | 75.225 → 75.440 ms geomean | Score −0.40% [−2.52%, +5.67%] |
| `ui-bench`, threads → renderer processes | 12 | 11.749 → 11.691 points | −0.54% [−1.17%, +0.43%] |
| First frame, threads → renderer processes | 8 | 25 → 31.5 ms | +6.5 ms [−1, +16 ms] |
| Combined RSS, threads → renderer processes | 8 | 60.14 → 79.89 MiB | +19.64 MiB [+19.33, +20.23 MiB] |

## Conditions

The host ran macOS 27.2.1 (26B131) on AC power. The runs used rustc
1.99.1 and lasted from 20:07:55 to 20:21:06 CET. The recorded one-minute
load averages at the start and end were 2.00 and 1.70. There was no
concurrent Cargo or Rust compilation. Base and candidate used separate
Cargo `release` targets with lockfile enforcement, line tables, frame
pointers, and incremental compilation disabled.

Both Speedometer comparisons served corpus `1386415be8fe` over loopback,
with a 1280 × 900 viewport, 20 workloads, three internal iterations and
native JIT active. Variant order alternated between pairs. The engine score
ratio is the base geomean divided by the candidate geomean in each pair.
The candidate was faster in 6 of 20 engine pairs. `shot` ran in one
process. `ui-bench` used `RH_MULTIPROCESS=0` or the default process mode in
the same release binary, with system fonts and tracker blocking enabled
explicitly in both. The renderer reported Seatbelt in process mode.

For startup, each run opened a small local page with a title and paragraph
for four seconds. First-frame time starts at creation of the tab's content
handler. RSS was sampled concurrently between 2.036 and 2.050 seconds
after command launch. PID observations confirmed zero renderers in thread
mode and one in process mode. The RSS sum can count shared pages more
than once. Startup runs included the first run in each mode without
purging caches.

## Source revisions and executables

| Executable | Source revision | SHA-256 |
| --- | --- | --- |
| Baseline `shot` | `b926a44f5e364303df31c899a6ae83845ed64e9e` | `e61b9eaabc42411b43fc4cb2f342de2f6caa7d728ab6010f59f542d113ea9a19` |
| Candidate `shot` | `8c98ca792cdb340799a69a5275d6d921317f34ac` | `89c7d24882c7d69f5e5f0dc1731eb1445234d13faf946b8d40b8a3a93f0e69f2` |
| Candidate browser | `8c98ca792cdb340799a69a5275d6d921317f34ac` | `ae130e1326d36034e3313f0abcd071a32c9f99da741166d59157acc85f06f1ee` |

The results describe a single candidate on this Mac and corpus. The UI
and startup comparisons measure changing the renderer model in the same
binary. The engine comparison measures the combined changes since the
0.2.65 baseline.
