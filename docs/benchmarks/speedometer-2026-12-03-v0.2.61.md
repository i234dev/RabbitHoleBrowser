# Speedometer 3.1: RabbitHole 0.2.61 (3 December 2026)

Speedometer 3.1, corpus `1386415be8fe`, on a MacBook Air M5 on AC power.
All engines were built from source with the ARM64 `release` profile, frame
pointers and line tables, native JIT on, as the headless `shot` example.
Runs are interleaved in rotating order; the ratio of each pair is the base
geometric mean divided by the candidate's (above 1 means the candidate is
faster).

## Delivery result

Full suite, 20 workloads × 3 iterations per run, twelve rounds of three
engines.

| Base | Candidate | Geometric mean (median, ms) | Pair ratio, median [min..max] | Candidate faster |
| --- | --- | --- | --- | --- |
| 0.2.60 `fcdb8a2b` | 0.2.61 integration `83d3dfa1` | 76.5 → 76.2 | **1.0028** [0.9974..1.0078] | 10 of 12 |
| 0.2.60 `fcdb8a2b` | 0.2.59 `2bb8e0e5` | 76.5 → 76.4 | 1.0003 [0.9956..1.0054] | 6 of 12 |

Per-workload medians of the 0.2.61 pair ratios ranged from 0.975
(TodoMVC-Svelte-Complex-DOM) and 0.990 (TodoMVC-Backbone) to 1.044
(TodoMVC-Vue). `83d3dfa1` is the measured integration revision; the delivered revision
adds the version change, these records and `fba340a1`, WebGL fixes for
primitive restart and blits that Speedometer does not use.

## Garbage collection timing

TodoMVC-Svelte-Complex-DOM moves by whole collections: with the default heap
growth (200%) a collection fell inside its measured window for some builds
and not for others, in every run of a sequence. Shifting the growth with
`RH_GC_GROWTH` for both engines (six rounds each) removes or reverses
differences of this kind:

| Growth | 0.2.60 Svelte (ms) | `apis-061` `7c735c62` Svelte (ms) |
| ---: | ---: | ---: |
| 150 | 15.98 | 16.27 |
| 200 (default) | 18.60 | 19.43 |
| 260 | 16.56 | 16.37 |

The default growth was kept. On the same machine, 0.2.60 at growth 280 scored
1.2% better (eight rounds, 8 of 8 faster) with a peak resident size of
1,330 MB instead of 1,127 MB; the memory cost was not accepted for this
delivery.

## Branches measured before integration

Each branch was measured against the same 0.2.60 build, full suite, ten
pairs unless stated. Rows at growth 260 were measured with `RH_GC_GROWTH=260`
for both engines to keep collections out of the comparison.

| Branch | Revision | Pair ratio, median [min..max] | Candidate faster |
| --- | --- | --- | --- |
| WebGL (`webgl-061`) | `57aae442` | 1.0005 [0.9916..1.0025] | 6 of 10 |
| APIs (`apis-061`) | `fca930b1` | 1.0037 [0.9966..1.0068] | 7 of 10 |
| APIs (`apis-061`), delivered | `7c735c62` | 1.0004 [0.9780..1.0025] | 6 of 10 |
| CSS (`css-061`) with the image check below, growth 260 | `f2cedc10` + `38eeae30` | 1.0001 (eight rounds) | 4 of 8 |
| 0.2.60 with the image check below, growth 260 | `38eeae30` | 1.0023 (eight rounds) | 6 of 8 |

The CSS branch alone measured 0.9978 at growth 260 (1 of 8 faster), with
TodoMVC-JavaScript-ES6-Webpack-Complex-DOM at 0.985. A sampling profile of
that workload showed the check run when the set of background images
changes, which walks every element style, no longer inlined on ARM64 after
unrelated style changes. `38eeae30` rewrites it as plain loops; with it the
workload measured 1.009.

On a Dell i7-12700H (x86-64, WSL2), the CSS branch without `38eeae30`
measured 1.0005 (default growth) and 1.003 (growth 260) on that workload,
24 pairs each.
