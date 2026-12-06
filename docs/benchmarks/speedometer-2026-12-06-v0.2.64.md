# Speedometer 3.1: RabbitHole 0.2.64 (6 December 2026)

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
| 0.2.63 integration `51647c4f` | 0.2.64 `3b6c760e` | 75.92 → 75.93 | **1.0001** [0.9816..1.0058] | 9 of 18 |

One round of each engine produced no result (the page did not reach its
summary); the 18 complete pairs are compared. The ratio is within the
variation of repeated runs of the same binaries on this machine (about
±0.2 %).
