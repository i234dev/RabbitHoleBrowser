# Speedometer 3.1: RabbitHole 0.2.59 (2 December 2026)

Full Speedometer 3.1, corpus `1386415be8fe`, 20 workloads × 3 iterations per
run, on a MacBook Air M5 on AC power. Both engines were built from source with
the ARM64 `release` profile, frame pointers and line tables, native JIT on, as
the headless `shot` example. Ten interleaved pairs; the ratio of each pair is
the base geometric mean divided by the candidate's (above 1 means 0.2.59 is
faster).

| Base | Candidate | Geometric mean (median, ms) | Pair ratio, median [min..max] | Candidate faster |
| --- | --- | --- | --- | --- |
| 0.2.58 `3adec78e` | 0.2.59 `4c1251e1` | 77.0 → 77.2 | **0.9990** [0.9857..1.0045] | 5 of 10 |

Per-workload medians of the pair ratios ranged from 0.981 (React-Stockcharts-SVG)
and 0.984 (Charts-chartjs) to 1.028 (TodoMVC-Backbone); TodoMVC-jQuery was 0.997.

During integration, the HTML semantics and canvas changes were measured
separately against the same base build of the Mac runs: an earlier revision
`3ef6c3f1` was 0.974× (0 of 9 pairs faster; TodoMVC-jQuery 0.695, Charts-chartjs
0.914). `focus()` resolving rendering from stored styles and the removal of
per-call regular expressions in canvas and proxy paths brought `264a231e` to
1.0041× (8 of 10), and the integrated `4c1251e1` measured 1.0037× (7 of 10)
against that base. That base build carries an unpublished experiment, so only
the comparison with published 0.2.58 above is recorded as the delivery result.
