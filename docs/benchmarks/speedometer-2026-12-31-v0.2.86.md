# Speedometer 3.1: 0.2.86 against 0.2.85 on macOS, Linux and Windows

The comparison is with 0.2.85, the release published before it.

Each platform ran 20 alternating pairs of the two releases on one machine:
0.2.86 first in odd pairs, 0.2.85 first in even pairs. The ratio of a pair is
the 0.2.85 geometric mean divided by the 0.2.86 geometric mean, which equals the
0.2.86 score over the 0.2.85 score: above 1 means 0.2.86 was faster. The table
reports the median of the 20 ratios. Score is 1000 divided by the geometric
mean in milliseconds.

| Platform | Machine | Median ratio | Range | 0.2.86 faster | Median score 0.2.85 / 0.2.86 |
| --- | --- | ---: | ---: | ---: | ---: |
| macOS | MacBook Air M5, macOS 27.2.1 | 0.99851 | 0.99048–1.00851 | 9 of 20 | 12.073 / 12.062 |
| Linux | Dell i7-12700H, WSL2 Ubuntu 24.04.5 | 0.99749 | 0.98020–1.00964 | 6 of 20 | 4.593 / 4.579 |
| Windows | Dell i7-12700H, Windows 11 (build 26200) | 0.99410 | 0.96279–1.01362 | 4 of 20 | 5.078 / 5.049 |

On this corpus 0.2.86 was 0.1 % slower on macOS, 0.3 % slower on Linux and 0.6 %
slower on Windows. No workload lost more than 3 %; the slowest is
TodoMVC-Svelte-Complex-DOM, 0.974 on Windows. The largest gain is
Charts-observable-plot, 1.02 on Windows. The table below has every workload.
Scores are not comparable between platforms, with records from other machines or
with other browsers.

## Builds

0.2.85 is the published archive, checked against its SHA-256. 0.2.86 is the
executable that [this CI
run](https://github.com/i234dev/RabbitHoleBrowser/actions/runs/52889846056)
built from `548d16ea`. The release adds only documents and figures to that
revision. Each batch checked `--version` and the executable hash.

| Platform | 0.2.85 SHA-256 | 0.2.86 SHA-256 |
| --- | --- | --- |
| macOS arm64 | `2b754e401b703972ae5f4420970462cabe613e8dfd0dd5b7cc04da5184f60e3d` | `19dd6021bfa0164e60f104b85d652baf04429a508a0fa3b4e4bca25d9e94d07e` |
| Linux x64 | `1ddc133d794a14c9461fe83bc2dd906ff7099988dab9b89dfc67bd3a75c8e1ca` | `d231a6b6b997afdfc72c55567d13ac9df8d308e4545fee98a09dfeaf5c735178` |
| Windows x64 | `811337fd0ce559ec893628b37fe706d567e79c7730ce07787faa4f275b1f4d3f` | `8b4efa070722371d8767145429cd5138692fdaf5a5bcafd9812baaf76df8f253` |

## Method

The
[suite](https://github.com/WebKit/Speedometer/tree/1386415be8fef2f6b6bbdbe1828872471c5d802a)
(content digest
`3ef56fd05b6de1c7dd520e0fa2e6ca08540a21e8fd872f369fb415c58eb8be3e`) was served
over loopback. Each run used a fresh profile and default settings (JIT on,
default process model; on macOS the audio output was the null device):

```sh
rabbithole ui-bench "http://127.0.0.1:PORT/?iterationCount=3&startAutomatically" \
  --size 1280x900 --seconds 180 \
  --until "document.documentElement.dataset.visibleSection === 'summary'" \
  --eval "JSON.stringify([benchmarkClient.metrics.Geomean.mean,Object.values(benchmarkClient.metrics).map(m=>[m.name,m.values])])"
```

Every run reached the summary and exported 199 metrics (20 workloads, three
iterations). `ui-bench` drives the page without a window; display presentation
and input latency are not included. The series ran in exclusive batches. A run
started only with at most one CPU core busy elsewhere (Windows: 80 % of the CPU
idle), and on macOS and Linux a pair with more activity than that during a run
was discarded and repeated.

## Every workload

Median of the 20 ratios of each workload, above 1 where 0.2.86 was faster, and
the pairs it won, in alphabetical order.

| Workload | macOS | won | Linux | won | Windows | won |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Charts-chartjs | 0.9990 | 10 | 0.9999 | 10 | 1.0019 | 11 |
| Charts-observable-plot | 0.9972 | 6 | 0.9750 | 4 | 1.0152 | 15 |
| Editor-CodeMirror | 0.9987 | 8 | 1.0116 | 12 | 0.9927 | 9 |
| Editor-TipTap | 1.0027 | 13 | 0.9892 | 9 | 0.9932 | 8 |
| NewsSite-Next | 0.9989 | 8 | 0.9970 | 10 | 0.9888 | 7 |
| NewsSite-Nuxt | 1.0050 | 15 | 0.9913 | 9 | 1.0088 | 15 |
| Perf-Dashboard | 0.9921 | 3 | 0.9945 | 8 | 0.9891 | 7 |
| React-Stockcharts-SVG | 1.0047 | 14 | 0.9990 | 10 | 0.9932 | 4 |
| TodoMVC-Angular-Complex-DOM | 1.0007 | 11 | 1.0007 | 10 | 1.0147 | 20 |
| TodoMVC-Backbone | 0.9906 | 5 | 1.0075 | 11 | 1.0004 | 10 |
| TodoMVC-JavaScript-ES5 | 1.0002 | 11 | 0.9963 | 8 | 0.9902 | 8 |
| TodoMVC-JavaScript-ES6-Webpack-Complex-DOM | 0.9944 | 4 | 0.9980 | 10 | 0.9891 | 5 |
| TodoMVC-jQuery | 1.0022 | 11 | 0.9979 | 8 | 0.9810 | 4 |
| TodoMVC-Lit-Complex-DOM | 1.0032 | 12 | 1.0046 | 12 | 0.9891 | 7 |
| TodoMVC-Preact-Complex-DOM | 1.0053 | 12 | 0.9927 | 7 | 0.9840 | 8 |
| TodoMVC-React-Complex-DOM | 1.0093 | 13 | 0.9980 | 8 | 0.9979 | 8 |
| TodoMVC-React-Redux | 1.0024 | 11 | 0.9983 | 10 | 0.9910 | 5 |
| TodoMVC-Svelte-Complex-DOM | 0.9864 | 6 | 0.9847 | 7 | 0.9737 | 5 |
| TodoMVC-Vue | 0.9957 | 6 | 1.0030 | 12 | 0.9865 | 7 |
| TodoMVC-WebComponents | 1.0047 | 15 | 0.9810 | 5 | 0.9813 | 7 |

## Pairs

### macOS

2026-12-31 06:04 to 2026-12-31 06:13. Pairs discarded: 0. Medians by order:
1.00022 with 0.2.86 first, 0.99772 with 0.2.85 first.

| Pair | First | 0.2.85 ms | 0.2.86 ms | Ratio | Load, other cores before (0.2.85 / 0.2.86) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 0.2.86 | 83.1 | 83.0 | 1.00163 | 1.43, 0.35 / 1.45, 0.89 |
| 2 | 0.2.85 | 82.8 | 82.9 | 0.99822 | 1.33, 0.08 / 1.54, 0.24 |
| 3 | 0.2.86 | 83.3 | 82.8 | 1.00625 | 1.5, 0.09 / 1.46, 0.27 |
| 4 | 0.2.85 | 82.6 | 82.8 | 0.99722 | 1.47, 0.19 / 1.36, 0.27 |
| 5 | 0.2.86 | 83.1 | 82.9 | 1.00244 | 1.29, 0.16 / 1.38, 0.16 |
| 6 | 0.2.85 | 83.1 | 83.1 | 1.00002 | 1.59, 0.19 / 1.87, 0.27 |
| 7 | 0.2.86 | 82.9 | 83.0 | 0.99880 | 1.83, 0.06 / 1.66, 0.85 |
| 8 | 0.2.85 | 82.6 | 82.9 | 0.99642 | 1.72, 0.33 / 1.56, 0.14 |
| 9 | 0.2.86 | 82.6 | 82.8 | 0.99777 | 1.51, 0.19 / 1.47, 0.2 |
| 10 | 0.2.85 | 82.7 | 82.9 | 0.99682 | 1.4, 0.18 / 1.31, 0.1 |
| 11 | 0.2.86 | 83.3 | 82.8 | 1.00594 | 1.4, 0.2 / 1.34, 0.22 |
| 12 | 0.2.85 | 83.1 | 82.7 | 1.00448 | 1.31, 0.25 / 1.24, 0.12 |
| 13 | 0.2.86 | 82.6 | 82.9 | 0.99649 | 1.16, 0.18 / 1.2, 0.27 |
| 14 | 0.2.85 | 82.7 | 83.2 | 0.99356 | 1.12, 0.17 / 1.09, 0.19 |
| 15 | 0.2.86 | 83.2 | 82.5 | 1.00851 | 1.06, 0.15 / 1.08, 0.31 |
| 16 | 0.2.85 | 83.1 | 82.7 | 1.00469 | 1.19, 0.08 / 1.28, 0.21 |
| 17 | 0.2.86 | 82.7 | 83.2 | 0.99414 | 1.18, 0.14 / 1.23, 0.2 |
| 18 | 0.2.85 | 82.4 | 83.1 | 0.99149 | 1.14, 0.19 / 1.11, 0.25 |
| 19 | 0.2.86 | 82.5 | 83.3 | 0.99048 | 1.19, 0.21 / 1.24, 0.06 |
| 20 | 0.2.85 | 82.9 | 82.7 | 1.00316 | 1.29, 0.31 / 1.29, 0.17 |

### Linux

2026-12-31 06:34 to 2026-12-31 07:00. Pairs discarded: 0. Medians by order:
0.99990 and 0.99579.

| Pair | First | 0.2.85 ms | 0.2.86 ms | Ratio | Load, other cores before (0.2.85 / 0.2.86) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 0.2.86 | 218.4 | 217.6 | 1.00391 | 4.31, 0.01 / 6.6, 0.01 |
| 2 | 0.2.85 | 216.4 | 220.8 | 0.98020 | 3.1, 0.01 / 2.26, 0.01 |
| 3 | 0.2.86 | 218.2 | 218.6 | 0.99833 | 1.51, 0.03 / 1.89, 0.01 |
| 4 | 0.2.85 | 217.4 | 217.9 | 0.99749 | 1.33, 0.01 / 1.25, 0.0 |
| 5 | 0.2.86 | 217.4 | 218.0 | 0.99727 | 0.97, 0.02 / 1.07, 0.01 |
| 6 | 0.2.85 | 218.3 | 217.9 | 1.00161 | 1.01, 0.01 / 1.07, 0.02 |
| 7 | 0.2.86 | 218.0 | 217.6 | 1.00147 | 0.98, 0.0 / 0.96, 0.0 |
| 8 | 0.2.85 | 218.7 | 219.2 | 0.99750 | 0.98, 0.01 / 1.03, 0.02 |
| 9 | 0.2.86 | 216.4 | 217.9 | 0.99299 | 0.93, 0.02 / 1.02, 0.02 |
| 10 | 0.2.85 | 217.0 | 218.4 | 0.99377 | 0.96, 0.0 / 0.89, 0.0 |
| 11 | 0.2.86 | 217.6 | 216.7 | 1.00406 | 1.01, 0.02 / 0.93, 0.01 |
| 12 | 0.2.85 | 218.3 | 218.8 | 0.99770 | 1.0, 0.01 / 0.98, 0.01 |
| 13 | 0.2.86 | 217.7 | 217.3 | 1.00191 | 1.06, 0.03 / 0.91, 0.01 |
| 14 | 0.2.85 | 218.2 | 218.9 | 0.99682 | 1.02, 0.01 / 0.93, 0.01 |
| 15 | 0.2.86 | 216.3 | 219.0 | 0.98799 | 0.81, 0.02 / 0.81, 0.01 |
| 16 | 0.2.85 | 217.7 | 218.9 | 0.99476 | 0.87, 0.02 / 0.84, 0.03 |
| 17 | 0.2.86 | 218.0 | 218.4 | 0.99803 | 1.04, 0.01 / 0.97, 0.01 |
| 18 | 0.2.85 | 216.0 | 219.3 | 0.98488 | 1.1, 0.02 / 0.98, 0.02 |
| 19 | 0.2.86 | 217.7 | 215.6 | 1.00964 | 1.06, 0.01 / 1.04, 0.0 |
| 20 | 0.2.85 | 218.4 | 220.2 | 0.99163 | 0.7, 0.01 / 0.95, 0.07 |

### Windows

2026-12-31 07:03 to 2026-12-31 07:25. Pairs discarded: 0. Medians by order:
0.99667 and 0.99177. The corpus server ran in WSL2 and was reached through
localhost forwarding. Windows slows down programs started over SSH; that power
throttling was turned off for the browser and its renderers, for both versions,
as in the 0.2.84 and 0.2.85 records. Older Windows records were made with it on,
and do not compare with these.

| Pair | First | 0.2.85 ms | 0.2.86 ms | Ratio | Load, other cores before (0.2.85 / 0.2.86) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 0.2.86 | 197.4 | 197.1 | 1.00179 | 2.01 / 2.47 |
| 2 | 0.2.85 | 199.3 | 196.6 | 1.01362 | 2.06 / 2.21 |
| 3 | 0.2.86 | 196.8 | 197.4 | 0.99662 | 3.15 / 1.81 |
| 4 | 0.2.85 | 196.8 | 198.6 | 0.99130 | 2.37 / 2.49 |
| 5 | 0.2.86 | 196.0 | 199.1 | 0.98457 | 2.32 / 1.92 |
| 6 | 0.2.85 | 195.8 | 203.4 | 0.96279 | 1.94 / 2.38 |
| 7 | 0.2.86 | 197.0 | 197.6 | 0.99692 | 2.4 / 2.29 |
| 8 | 0.2.85 | 197.0 | 197.8 | 0.99631 | 2.44 / 2.76 |
| 9 | 0.2.86 | 197.3 | 197.9 | 0.99672 | 1.86 / 2.2 |
| 10 | 0.2.85 | 197.2 | 198.7 | 0.99258 | 2.09 / 2.82 |
| 11 | 0.2.86 | 195.0 | 197.7 | 0.98602 | 2.18 / 2.36 |
| 12 | 0.2.85 | 195.5 | 197.0 | 0.99224 | 2.04 / 2.17 |
| 13 | 0.2.86 | 195.9 | 198.3 | 0.98790 | 2.9 / 2.16 |
| 14 | 0.2.85 | 195.4 | 199.7 | 0.97848 | 2.35 / 2.56 |
| 15 | 0.2.86 | 198.1 | 199.0 | 0.99562 | 2.66 / 1.99 |
| 16 | 0.2.85 | 196.4 | 198.2 | 0.99126 | 3.25 / 2.75 |
| 17 | 0.2.86 | 198.8 | 197.5 | 1.00684 | 2.22 / 2.2 |
| 18 | 0.2.85 | 198.5 | 199.0 | 0.99741 | 2.04 / 2.45 |
| 19 | 0.2.86 | 197.1 | 196.7 | 1.00230 | 3.42 / 2.2 |
| 20 | 0.2.85 | 195.7 | 198.5 | 0.98575 | 2.47 / 2.36 |
