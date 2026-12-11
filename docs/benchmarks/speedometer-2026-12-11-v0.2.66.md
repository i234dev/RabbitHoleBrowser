# Speedometer 3.1: RabbitHole 0.2.66 candidate (11 December 2026)

Speedometer 3.1 corpus `1386415be8fe`, served over loopback on a MacBook Air
M5 (macOS 27.2.1, build 26B131) on AC power. Both `shot` executables use
rustc 1.99.1, ARM64 `release`, native JIT, frame pointers and line tables.
The one-minute load average was 1.92 before the run and 0.98 at the end.

The run alternated executable order for 20 paired rounds from 12:39:26
to 12:46:48 CET. Each run exercised 20 workloads with three iterations and
reached the summary. Each ratio divides the base geometric mean by the
candidate geometric mean. A ratio above 1 indicates a faster candidate.

| Base | Candidate | Median geometric mean | Median pair ratio [min–max] | Candidate faster |
| --- | --- | --- | --- | --- |
| `b926a44f` | `4e9a3f86` | 73.91 → 74.31 ms | 0.9940 [0.9883–1.0023] | 1 of 20 |

The median pair ratio corresponds to a 0.60% slowdown in the benchmark score.
The displayed median Speedometer score was 13.5 for both executables.

## Per-workload median pair ratios

| Workload | Ratio |
| --- | --- |
| React-Stockcharts-SVG | 1.003 |
| Charts-observable-plot | 1.001 |
| TodoMVC-jQuery | 1.000 |
| TodoMVC-Angular-Complex-DOM | 1.000 |
| TodoMVC-Lit-Complex-DOM | 0.999 |
| Perf-Dashboard | 0.998 |
| NewsSite-Nuxt | 0.998 |
| TodoMVC-React-Complex-DOM | 0.997 |
| TodoMVC-Backbone | 0.997 |
| NewsSite-Next | 0.996 |
| TodoMVC-React-Redux | 0.996 |
| Editor-TipTap | 0.996 |
| TodoMVC-JavaScript-ES6-Webpack-Complex-DOM | 0.995 |
| Editor-CodeMirror | 0.995 |
| TodoMVC-Vue | 0.994 |
| TodoMVC-JavaScript-ES5 | 0.993 |
| Charts-chartjs | 0.991 |
| TodoMVC-WebComponents | 0.991 |
| TodoMVC-Preact-Complex-DOM | 0.986 |
| TodoMVC-Svelte-Complex-DOM | 0.985 |

## Executables

| Source revision | SHA-256 of `shot` |
| --- | --- |
| `b926a44f5e364303df31c899a6ae83845ed64e9e` | `e61b9eaabc42411b43fc4cb2f342de2f6caa7d728ab6010f59f542d113ea9a19` |
| `4e9a3f86340bc0fb1490bca72f747dddffb00b84` | `99b473ee8ac1c2247c8f12172de672749c376660bb0f1b8ff33c33f4efecf426` |
