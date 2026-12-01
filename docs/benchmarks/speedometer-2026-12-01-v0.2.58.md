# RabbitHole 0.2.58 Speedometer measurements

All runs used Speedometer 3.1 corpus `1386415be8fef2f6b6bbdbe1828872471c5d802a`,
all 20 workloads and three iterations per invocation, on 1 December 2026,
Europe/Madrid. Ratios divide the 0.2.57 time by the tested time: above 1 is
faster than 0.2.57. Each comparison alternates the order of the binaries.

The delivered engine code is that of `0937e405`. Its later commits change
documentation and version fields only.

## What changed the timings

Same-origin frames now share one scripting agent. The candidate
`5ece7e71` kept the ES module records of every frame as permanent collector
roots, so frames whose document was gone were never collected. Their native
code then reached the 48 MiB JIT budget during a full run: on the M5, 2,309
functions were refused compilation after the first third of the run, and 630
on WSL2 x86-64. 0.2.57 refused none.

`2268a3ed` keeps those records alive only with their frame's realm. The
garbage of a closed frame is then collected by the shared heap's collector,
where a separate agent used to drop it with the frame. `3b642c98` makes the
sweep skip empty and live slots by their mark, and `e3eb5a79` unmaps the
native code of collected functions in idle time. A further change that ran a
collection in idle time after each frame closed made no difference on the M5
and was 3.7% slower on WSL2; it was reverted in `0937e405`.

## Windows 11, native

Dell i7-12700H, Windows 11 Pro build 26200.9974, on AC power. The reference
is the published 0.2.57 `rabbithole.exe` (`dd4ae382`, CI run 46364247011).
The tested executables come from GitHub Actions `windows-latest`, MSVC
target, `-C target-feature=+crt-static`, rustc 1.100.1 (`20ddd0171`), the
same toolchain as the reference. Ten pairs per campaign; a WSL monitor
recorded no compiler process during the runs.

| Engine revision | Started | Score change, median | Score range | Pairs slower | Geometric-mean speed change, median |
| --- | --- | ---: | ---: | ---: | ---: |
| `5ece7e71`, candidate | 19:14 | −0.70% | −1.28 to −0.16% | 10/10 | −0.49% |
| `2268a3ed`, module records fixed | 19:52 | −1.52% | −3.06 to −1.05% | 10/10 | −0.97% |
| `0937e405`, delivered | 21:25 | −1.31% | −2.76 to +0.20% | 9/10 | −0.58% |

| Executable | SHA-256 |
| --- | --- |
| `5ece7e71`, CI run 46704203075 | `92142c6e1597aa16d604a04133107d2e7e2657b94146605b6cbd6ffd075709cb` |
| `2268a3ed`, CI run 46714530179 | `851101857c85946fb1f996e822ca04d7486d0d1f564a3dc0be4994b141060012` |
| `0937e405`, CI run 46732171061 | `bfd090c5828f825f4e91526334ccc55e85439ecf8843157fa72125a2b8bf19d8` |

An earlier comparison built both revisions for `x86_64-pc-windows-gnu`. That
target has no native thread-local storage, so it does not represent the
published MSVC executable; it measured −2.09% for `5ece7e71`.

## Dell, WSL2 x86-64

Aligned headless `release` runners with native JIT, guest CPU 8. Eight
rounds per run.

| Run | Engine | Median | Range | Faster rounds |
| --- | --- | ---: | ---: | ---: |
| 20:21 | `5ece7e71` candidate | 1.0178× | 0.9989–1.0297× | 7/8 |
| 20:21 | `e3eb5a79` | 0.9965× | 0.9907–1.0065× | 3/8 |
| 20:46 | `e3eb5a79` (repeat) | 0.9874× | 0.9649–0.9973× | 0/8 |

`e3eb5a79` runs the delivered engine code except for the thread-local
teardown fix of `2a2d5d58`, which runs only when a thread exits.

| Runner | SHA-256 |
| --- | --- |
| 0.2.57, `dd4ae382` | `d69f933c790282877e060a519834f56b33712ae9b161cc382290f930d7639f7d` |
| `5ece7e71` | `176b3a9e3831c2074f119b57af4235cd980e5643b566b4b69baec2de60a8967a` |
| `e3eb5a79` | `5ffab44fdd8ec16cb3be66097b2d68110e0437018142da64bbfddca52590587b` |

## MacBook Air M5, macOS ARM64

Headless `release` runners with frame pointers and line tables, native JIT,
on AC power. Ten pairs per run.

| Engine | Median | Range | Faster pairs |
| --- | ---: | ---: | ---: |
| `5ece7e71` candidate | 0.9762× | 0.9321–1.0014× | 1/10 |
| `2268a3ed` | 0.9858× | 0.9729–0.9956× | 0/9 |
| `3b642c98` | 0.9909× | 0.9832–0.9990× | 0/9 |
| `e3eb5a79` | 0.9826× | 0.9743–0.9901× | 0/10 |
| `e3eb5a79` (repeat) | 0.9912× | 0.9778–1.0038× | 2/10 |

Runs with nine pairs lost one invocation each to the local HTTP server used by
the harness; one of those failures was in a 0.2.57 invocation.

| Runner | SHA-256 |
| --- | --- |
| 0.2.57, `dd4ae382` | `16bc3c9d55d19c2997199a4f5da63a10ea7e5d61d4be11581917c9bcdacc5849` |
| `e3eb5a79` | `eebddbdb21552e721d709a850c1b10e1d90fb906c4d4a49c58b8419396b3d50e` |

## Summary

Across the three platforms the medians of the delivered engine ranged from
0.35% to 1.74% below 0.2.57: 1.31% lower score and 0.58% lower geometric-mean
speed on native Windows, 0.35% and 1.26% on WSL2, and 0.88% and 1.74% on the
M5. Repeated runs of the same engine differed by about 0.9% on both WSL2 and
the M5. The candidate's results on WSL2 depended on never collecting
closed frames, which grows memory without bound with every same-origin frame
a page closes.
