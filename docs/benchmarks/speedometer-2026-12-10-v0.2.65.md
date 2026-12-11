# Speedometer 3.1: RabbitHole 0.2.65 (10 December 2026)

Speedometer 3.1, corpus `1386415be8fe`, on a MacBook Air M5 (macOS 27.2.1)
on AC power. Both engines were built from source on the same machine with
rustc 1.99.1, the ARM64 `release` profile, frame pointers and line tables,
native JIT on, as the headless `shot` example, in default settings (the
multiprocess mode does not apply to `shot`). Runs alternate in rotating
order; each pair's ratio is the base geometric mean divided by the
candidate's (above 1 means the candidate is faster). The 1-minute load
average was 1.81 at the start (5-minute average 4.59, after earlier builds).

## Delivery result

Full suite, 20 workloads × 3 iterations per run, twenty rounds of two
engines, from 03:09 to 03:17 CET. Every run reached the summary.

| Base | Candidate | Geometric mean (median, ms) | Pair ratio, median [min..max] | Candidate faster |
| --- | --- | --- | --- | --- |
| 0.2.64 `67b0951b` | 0.2.65 candidate `29313cfb` | 75.9 → 73.8 | **1.0282** [1.0176..1.0375] | 20 of 20 |

Median Speedometer score: 13.2 for 0.2.64, 13.6 for the candidate.

The release revision adds to `29313cfb` two small style fixes (boolean
`hover` / `pointer` media features and the size attributes of non-image
inputs; see the [WPT record](wpt-2026-12-10-v0.2.65.md)) and the measurement
records; they were not measured separately here.

## Per workload

Median pair ratio by workload (above 1: the candidate is faster).

| Workload | Ratio |
| --- | ---: |
| TodoMVC-Svelte-Complex-DOM | 1.078 |
| React-Stockcharts-SVG | 1.070 |
| TodoMVC-Angular-Complex-DOM | 1.058 |
| Charts-chartjs | 1.057 |
| TodoMVC-React-Redux | 1.037 |
| NewsSite-Next | 1.035 |
| TodoMVC-React-Complex-DOM | 1.035 |
| TodoMVC-jQuery | 1.025 |
| Editor-TipTap | 1.025 |
| TodoMVC-Backbone | 1.024 |
| TodoMVC-JavaScript-ES5 | 1.024 |
| Perf-Dashboard | 1.024 |
| Editor-CodeMirror | 1.023 |
| NewsSite-Nuxt | 1.021 |
| Charts-observable-plot | 1.012 |
| TodoMVC-Lit-Complex-DOM | 1.011 |
| TodoMVC-Preact-Complex-DOM | 1.011 |
| TodoMVC-WebComponents | 1.009 |
| TodoMVC-JavaScript-ES6-Webpack-Complex-DOM | 1.006 |
| TodoMVC-Vue | 0.987 |

## Binaries

| Engine | SHA-256 of `shot` |
| --- | --- |
| 0.2.64 `67b0951b` | `9d9120b3b39cd7bb9592693a8c24135cf63e152a0581305d4b6c690cb6748e91` |
| 0.2.65 candidate `29313cfb` | `089f092dede205196485a7080162b11b04637d3b919ae4803dc4e2cf2a52c391` |

The cost of the experimental multiprocess mode (`RH_MULTIPROCESS=1`) is
measured separately in [docs/multiprocess.md](../multiprocess.md#measurements-of-2026-12-10-speedometer-and-startup).
