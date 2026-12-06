# Speedometer 3.1: RabbitHole 0.2.63 (6 December 2026)

Speedometer 3.1, corpus `1386415be8fe`, on a MacBook Air M5 on AC power.
Both engines were built from source with the ARM64 `release` profile, frame
pointers and line tables, native JIT on, as the headless `shot` example.
Runs alternate in rotating order; each pair's ratio is the base geometric
mean divided by the candidate's (above 1 means the candidate is faster).

## Delivery result

Full suite, 20 workloads × 3 iterations per run, twenty rounds of two
engines.

| Base | Candidate | Geometric mean (median, ms) | Pair ratio, median [min..max] | Candidate faster |
| --- | --- | --- | --- | --- |
| 0.2.62 `2e822a1e` | 0.2.63 integration `51647c4f` | 76.9 → 76.6 | **0.9991** [0.9629..1.0177] | 8 of 19 |

One candidate round failed when the local HTTP server reset a module
request; it has no result. The ratio is within the variation of repeated
runs of the same binaries on this machine (about ±0.2 %).

## Branches measured before integration

Against the 0.2.62 integration build `89f5b080`, twelve rounds unless
stated:

| Branch state | Pair ratio, median [min..max] | Candidate faster |
| --- | --- | --- |
| Fullscreen API with UA `:fullscreen` rules in the universal rule set | 0.9920 [0.9790..0.9963] | 0 of 12 |
| Same, with top-layer state rules indexed apart (`5f0a4467` and later) | 1.0000 [0.9965..1.0045] | 5 of 11 |
| CSS branch through `297ea574` (ten rounds, three engines) | 0.9986 [0.9792..1.0272] | 4 of 10 |
| CSS branch through `4845f68e` (same series) | 0.9986 [0.9773..1.0272] | 4 of 10 |
| Animations branch `ca76c8e3` (ten rounds) | 1.0010 [0.9945..1.0088] | 7 of 10 |
| Network branch `c75e3457` of 0.2.62, for reference | 0.9996 [0.9930..1.0096] | 4 of 10 |

Rules whose subject is keyed only by `:fullscreen`, `:popover-open` or
`:modal` were candidates for every element in every restyle; they are now
candidates only while the document's top layer is not empty, which removed
the loss of the first row.
