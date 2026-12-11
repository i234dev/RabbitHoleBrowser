# Speedometer 3.1: RabbitHole 0.2.60 (3 December 2026)

Speedometer 3.1, corpus `1386415be8fe`, on a MacBook Air M5 on AC power.
Both engines were built from source with the ARM64 `release` profile, frame
pointers and line tables, native JIT on, as the headless `shot` example.
Runs are interleaved pairs in rotating order; the ratio of each pair is the
base geometric mean divided by the candidate's (above 1 means the candidate
is faster).

## Delivery result

Full suite, 20 workloads × 3 iterations per run, twelve pairs.

| Base | Candidate | Geometric mean (median, ms) | Pair ratio, median [min..max] | Candidate faster |
| --- | --- | --- | --- | --- |
| 0.2.59 `2bb8e0e5` | 0.2.60 integration `fcdb8a2b` | 76.3 → 76.2 | **1.0001** [0.9973..1.0059] | 6 of 12 |

Per-workload medians of the pair ratios ranged from 0.976
(React-Stockcharts-SVG) and 0.978 (NewsSite-Nuxt) to 1.039
(TodoMVC-JavaScript-ES5). `fcdb8a2b` is the integration revision; the
delivered revision only adds the version change and these records.

### Workloads re-measured

The workloads below 0.99 in the full run were measured again with 10
iterations per run and twelve pairs (same machine and builds, 3 December):

| Workload | 0.2.59 median (ms) | 0.2.60 median (ms) | Ratio |
| --- | ---: | ---: | ---: |
| Charts-observable-plot | 98.22 | 102.91 | 0.954 |
| NewsSite-Next | 102.86 | 106.89 | 0.962 |
| NewsSite-Nuxt | 98.81 | 98.77 | 1.000 |
| Perf-Dashboard | 177.25 | 176.05 | 1.007 |
| React-Stockcharts-SVG | 215.46 | 215.37 | 1.000 |
| TodoMVC-Backbone | 38.30 | 38.31 | 1.000 |

A third run of the two workloads that differed, eight rotating rounds over
the base, each intermediate merge and the integration, gave
Charts-observable-plot 1.000 and NewsSite-Next 0.990 for the integration,
with the base itself 5% faster than in the second run. The 0.954 and 0.962
above are therefore not reproducible; NewsSite-Next remains about 1% slower,
spread over several merged branches in steps of under 1%.

## Branches measured before integration

Each branch was measured against the same 0.2.59 build, full suite, ten
pairs unless stated:

| Branch | Revision | Pair ratio, median [min..max] | Candidate faster |
| --- | --- | --- | --- |
| WebGL (`webgl-khr`) | `2d394727` | 1.0023 [0.9961..1.0050] | 7 of 10 |
| SVG (`svg`) | `9aa4c644` | 1.0013 [0.9989..1.0075] | 4 of 6 valid pairs |
| WPT regressions and realm creation (`wpt-regressions-059`) | `7e292d02` | 1.0018 [0.9987..1.0092] | 9 of 10 |
| Computed values (`css-computed`) | `25fe8135` | 1.0010 [0.9975..1.0075] | 5 of 10 |
| Sanitizer and Trusted Types (`apis-060`) | `6c9e560e` | 1.0022 [0.9947..1.0075] (12 pairs) | 9 of 12 |

The SVG branch was also measured on React-Stockcharts-SVG alone (20
iterations, twelve pairs): render 1.001, pan 0.991, zoom 0.994, total 0.995.
An earlier Trusted Types revision, `9595584e`, measured 0.9978 (3 of 10,
TodoMVC-Svelte 0.962) and was not delivered; `6c9e560e` keeps the policy
checks off the paths of documents without a Content Security Policy.
