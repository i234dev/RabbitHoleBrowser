# Speedometer 3.1: 0.2.84 against 0.2.83 on macOS, Linux and Windows

The comparison is with 0.2.83, the release published before it.

Each platform ran 20 alternating pairs of the two releases on one machine:
0.2.84 first in odd pairs, 0.2.83 first in even pairs. The ratio of a pair is
the 0.2.83 geometric mean divided by the 0.2.84 geometric mean, which equals the
0.2.84 score over the 0.2.83 score: above 1 means 0.2.84 was faster. The table
reports the median of the 20 ratios. Score is 1000 divided by the geometric
mean in milliseconds.

| Platform | Machine | Median ratio | Range | 0.2.84 faster | Median score 0.2.83 / 0.2.84 |
| --- | --- | ---: | ---: | ---: | ---: |
| macOS | MacBook Air M5, macOS 27.2.1 | 1.05875 | 1.04420–1.08351 | 20 of 20 | 10.977 / 11.636 |
| Linux | Dell i7-12700H, WSL2 Ubuntu 24.04.5 | 1.05605 | 1.02698–1.08932 | 20 of 20 | 4.465 / 4.733 |
| Windows | Dell i7-12700H, Windows 11 (build 26200) | 1.05647 | 1.02275–1.08746 | 20 of 20 | 4.780 / 5.062 |

On this corpus 0.2.84 was 5.9 % faster on macOS and 5.6 % faster on both Linux
and Windows. Some workloads are slower; the table below has every one of them. Scores are not comparable between platforms, with records from other
machines or with other browsers.

## Builds

Both versions are release archives; 0.2.83 was checked against the SHA-256 of
the published asset. 0.2.84 is built from `7783a0eb`, by
[this CI run](https://github.com/i234dev/RabbitHoleBrowser/actions/runs/52379557805).
What the release adds to that revision is documents and figures only. Each
batch checked `--version` and the executable hash.

| Platform | 0.2.83 SHA-256 | 0.2.84 SHA-256 |
| --- | --- | --- |
| macOS arm64 | `ffb307564a673ad901123976a96812dae65edd32ae969397cd569db4185ad128` | `8f6650f4f88e8d37bc879cdb4923ab05f8da3e24756e711b169471f5d87d97ac` |
| Linux x64 | `ca8f2d624f96cf13dc6c1c97f00f6dd1447384eee4fd706e3e564cddc86bc321` | `6c1f29ab3ddaf9f38aefccfdb9a97e24afda0df3abb0a99ed66e69b7f38c9b9b` |
| Windows x64 | `40c14de09817c228832025341364dbcddd350453434868a197ddde840dddf61f` | `b654b93b666ce178df2cf6490ef5d8832e77f37b88137c800f77398997dcf43d` |

## Method

The [suite](https://github.com/WebKit/Speedometer/tree/1386415be8fef2f6b6bbdbe1828872471c5d802a)
(content digest `3ef56fd05b6de1c7dd520e0fa2e6ca08540a21e8fd872f369fb415c58eb8be3e`)
was served over loopback. Each run used a fresh profile and default settings
(JIT on, default process model; on macOS the audio output was the null device):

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

Median of the 20 ratios of each workload, above 1 where 0.2.84 was faster, and
the pairs it won, in alphabetical order.

| Workload | macOS | won | Linux | won | Windows | won |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Charts-chartjs | 1.8905 | 20 | 1.7359 | 20 | 1.7876 | 20 |
| Charts-observable-plot | 0.9609 | 7 | 1.0065 | 13 | 0.9617 | 4 |
| Editor-CodeMirror | 1.0314 | 20 | 1.0096 | 13 | 1.0158 | 16 |
| Editor-TipTap | 1.0183 | 17 | 0.9634 | 3 | 0.9917 | 9 |
| NewsSite-Next | 1.0359 | 18 | 1.0068 | 11 | 1.0232 | 12 |
| NewsSite-Nuxt | 1.0227 | 14 | 1.0418 | 18 | 1.0466 | 20 |
| Perf-Dashboard | 1.9567 | 20 | 1.7983 | 20 | 1.8395 | 20 |
| React-Stockcharts-SVG | 0.9681 | 2 | 0.9978 | 10 | 1.0170 | 15 |
| TodoMVC-Angular-Complex-DOM | 1.0763 | 19 | 1.0848 | 17 | 1.0027 | 11 |
| TodoMVC-Backbone | 0.9629 | 5 | 0.9593 | 4 | 1.0015 | 11 |
| TodoMVC-JavaScript-ES5 | 1.0053 | 16 | 1.0136 | 11 | 0.9083 | 2 |
| TodoMVC-JavaScript-ES6-Webpack-Complex-DOM | 1.0072 | 18 | 0.9987 | 10 | 1.0061 | 14 |
| TodoMVC-jQuery | 0.9399 | 1 | 0.9779 | 5 | 0.9600 | 2 |
| TodoMVC-Lit-Complex-DOM | 1.0105 | 13 | 1.0168 | 15 | 0.9683 | 5 |
| TodoMVC-Preact-Complex-DOM | 1.0110 | 12 | 0.9704 | 7 | 1.0412 | 14 |
| TodoMVC-React-Complex-DOM | 1.0039 | 14 | 1.0200 | 11 | 1.0033 | 11 |
| TodoMVC-React-Redux | 1.0085 | 17 | 1.0124 | 15 | 1.0109 | 15 |
| TodoMVC-Svelte-Complex-DOM | 0.9515 | 4 | 0.9711 | 4 | 1.0205 | 13 |
| TodoMVC-Vue | 0.9010 | 1 | 0.9636 | 6 | 0.9315 | 3 |
| TodoMVC-WebComponents | 0.9974 | 10 | 0.9862 | 6 | 1.0165 | 14 |

## Where the collector runs

Five workloads are more than 3 % slower on Windows: TodoMVC-JavaScript-ES5
(9.2 %), TodoMVC-Vue (6.9 %), TodoMVC-jQuery (4.0 %), Charts-observable-plot
(3.8 %) and TodoMVC-Lit-Complex-DOM (3.2 %). By iteration, the medians of the
first one are equal within 2 % in all five. The loss is in the second iteration
in TodoMVC-jQuery (662 to 727 ms) and Charts-observable-plot (267 to 292 ms), in
the third in TodoMVC-Vue (116 to 141 ms) and TodoMVC-Lit-Complex-DOM (78 to
85 ms), and in both in TodoMVC-JavaScript-ES5 (127 to 135 and 139 to 152 ms). We
read this as pauses that now fall in the timed part. On the Mac the largest
losses are TodoMVC-Vue (9.9 %) and TodoMVC-jQuery (6.0 %); on Linux none is over
5 %.

The garbage collector was followed on a Mac (MacBook Air M5), not on Windows,
in six whole runs of each version, both built from source on that machine; the
newer one was the 0.2.84 candidate `c1e9cde1`. The Mac shows such pauses too,
and they coincide with collections. Medians per run:

| Measure | 0.2.83 | 0.2.84 candidate |
| --- | ---: | ---: |
| Collections | 38 | 31 |
| Collection work (ms) | 850 | 688 |
| Collection work inside the timed workloads (ms) | 197 | 403 |
| Preparation between workloads, not in the score (ms) | 4,606 | 2,983 |
| Timed workloads (ms) | 8,788 | 7,753 |
| Whole run (ms) | 13,400 | 10,730 |

On the Mac, collection work inside the timed workloads rose from 197 to 403 ms
per run, while the preparation between workloads, which the score does not
count, became 35 % shorter and the whole run 20 % shorter. This comes from the
change that lets the network wake a page.

TodoMVC-jQuery was run again on Windows with the CI build of an earlier
candidate, `3f1c3240`, and a copy of 0.2.83 as control. Alone, ten runs of five
iterations, the candidate is 3.5 % faster (ten of ten; the copy 0.2 %). After
the eight workloads that come before it in the suite, eight runs of four
iterations, it takes the same time (0.2 % more; the copy 1.1 % more).

## Pairs

### macOS

2026-12-29 02:05 to 2026-12-29 02:15. Pairs discarded: 0. Medians by order:
1.06613 with 0.2.84 first, 1.05543 with 0.2.83 first.

| Pair | First | 0.2.83 ms | 0.2.84 ms | Ratio | Load, other cores before (0.2.83 / 0.2.84) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 0.2.84 | 90.5 | 85.5 | 1.05803 | 1.67, 0.41 / 1.37, 0.99 |
| 2 | 0.2.83 | 91.4 | 85.5 | 1.06879 | 1.67, 0.48 / 1.67, 0.26 |
| 3 | 0.2.84 | 90.9 | 86.4 | 1.05207 | 1.75, 0.21 / 1.96, 0.25 |
| 4 | 0.2.83 | 90.3 | 85.9 | 1.05147 | 1.8, 0.26 / 1.64, 0.22 |
| 5 | 0.2.84 | 91.3 | 85.5 | 1.06774 | 1.45, 0.25 / 1.57, 0.23 |
| 6 | 0.2.83 | 90.7 | 86.9 | 1.04420 | 1.62, 0.25 / 1.48, 0.18 |
| 7 | 0.2.84 | 92.4 | 85.2 | 1.08351 | 1.63, 0.35 / 1.37, 0.25 |
| 8 | 0.2.83 | 91.2 | 86.1 | 1.05947 | 1.57, 0.27 / 1.91, 0.29 |
| 9 | 0.2.84 | 92.4 | 85.4 | 1.08113 | 1.78, 0.35 / 2.0, 0.42 |
| 10 | 0.2.83 | 90.6 | 86.0 | 1.05336 | 1.98, 0.24 / 1.98, 0.2 |
| 11 | 0.2.84 | 91.2 | 86.0 | 1.06057 | 1.66, 0.24 / 1.77, 0.19 |
| 12 | 0.2.83 | 90.7 | 86.0 | 1.05498 | 1.52, 0.18 / 1.4, 0.32 |
| 13 | 0.2.84 | 91.6 | 86.0 | 1.06432 | 1.57, 0.2 / 1.45, 0.2 |
| 14 | 0.2.83 | 90.9 | 86.2 | 1.05406 | 1.51, 0.28 / 1.43, 0.24 |
| 15 | 0.2.84 | 91.9 | 86.3 | 1.06453 | 1.19, 0.23 / 1.26, 0.21 |
| 16 | 0.2.83 | 90.6 | 85.8 | 1.05627 | 1.15, 0.28 / 1.19, 0.42 |
| 17 | 0.2.84 | 92.2 | 85.5 | 1.07819 | 1.66, 0.57 / 1.31, 0.7 |
| 18 | 0.2.83 | 90.6 | 85.7 | 1.05749 | 2.09, 0.18 / 1.79, 0.28 |
| 19 | 0.2.84 | 92.1 | 85.9 | 1.07306 | 1.6, 0.3 / 1.68, 0.28 |
| 20 | 0.2.83 | 91.0 | 86.2 | 1.05589 | 1.38, 0.34 / 1.29, 0.25 |

### Linux

2026-12-28 23:25 to 2026-12-28 23:48. Pairs discarded: 0. Medians by order:
1.05362 and 1.06350.

| Pair | First | 0.2.83 ms | 0.2.84 ms | Ratio | Load, other cores before (0.2.83 / 0.2.84) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 0.2.84 | 221.8 | 210.4 | 1.05397 | 1.48, 0.04 / 1.62, 0.01 |
| 2 | 0.2.83 | 228.5 | 210.7 | 1.08449 | 1.29, 0.04 / 1.22, 0.04 |
| 3 | 0.2.84 | 226.4 | 215.0 | 1.05326 | 1.16, 0.05 / 1.13, 0.05 |
| 4 | 0.2.83 | 227.9 | 213.6 | 1.06704 | 1.01, 0.06 / 0.92, 0.03 |
| 5 | 0.2.84 | 222.2 | 214.1 | 1.03800 | 1.16, 0.05 / 0.95, 0.02 |
| 6 | 0.2.83 | 223.6 | 212.9 | 1.05013 | 1.01, 0.03 / 1.07, 0.03 |
| 7 | 0.2.84 | 221.5 | 212.0 | 1.04480 | 1.01, 0.04 / 1.02, 0.03 |
| 8 | 0.2.83 | 227.2 | 211.3 | 1.07508 | 1.0, 0.03 / 1.02, 0.04 |
| 9 | 0.2.84 | 225.0 | 210.7 | 1.06793 | 0.96, 0.04 / 0.93, 0.04 |
| 10 | 0.2.83 | 225.6 | 209.7 | 1.07604 | 1.1, 0.04 / 1.03, 0.04 |
| 11 | 0.2.84 | 221.1 | 210.9 | 1.04847 | 0.93, 0.03 / 1.02, 0.02 |
| 12 | 0.2.83 | 219.7 | 213.9 | 1.02698 | 0.95, 0.04 / 0.95, 0.03 |
| 13 | 0.2.84 | 222.8 | 211.9 | 1.05170 | 1.03, 0.03 / 0.97, 0.04 |
| 14 | 0.2.83 | 222.3 | 213.2 | 1.04302 | 1.07, 0.03 / 1.11, 0.04 |
| 15 | 0.2.84 | 229.0 | 210.3 | 1.08932 | 1.03, 0.03 / 1.04, 0.06 |
| 16 | 0.2.83 | 226.9 | 214.5 | 1.05777 | 0.93, 0.04 / 0.88, 0.02 |
| 17 | 0.2.84 | 224.0 | 207.8 | 1.07822 | 1.05, 0.04 / 1.0, 0.05 |
| 18 | 0.2.83 | 223.9 | 211.3 | 1.05996 | 1.17, 0.05 / 1.1, 0.04 |
| 19 | 0.2.84 | 222.2 | 210.8 | 1.05433 | 0.49, 0.04 / 0.2, 0.01 |
| 20 | 0.2.83 | 224.4 | 206.0 | 1.08897 | 0.61, 0.03 / 0.69, 0.02 |

### Windows

2026-12-28 23:51 to 2026-12-29 00:18. Pairs discarded: 0. Medians by order:
1.05431 and 1.07101. The corpus server ran in WSL2 and was
reached through localhost forwarding. Windows slows down programs started over
SSH; that power throttling was turned off for the browser and its renderers, for
both versions. The earlier Windows records were made with it on, so their
scores are several times lower and do not compare with these.

| Pair | First | 0.2.83 ms | 0.2.84 ms | Ratio | Load, other cores before (0.2.83 / 0.2.84) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 0.2.84 | 208.7 | 197.3 | 1.05739 | 1.53 / 1.07 |
| 2 | 0.2.83 | 208.5 | 193.6 | 1.07677 | 1.09 / 1.57 |
| 3 | 0.2.84 | 206.1 | 195.4 | 1.05450 | 1.38 / 1.5 |
| 4 | 0.2.83 | 209.7 | 195.7 | 1.07131 | 1.29 / 1.82 |
| 5 | 0.2.84 | 206.9 | 196.3 | 1.05412 | 0.99 / 1.65 |
| 6 | 0.2.83 | 209.3 | 195.4 | 1.07072 | 1.22 / 1.22 |
| 7 | 0.2.84 | 206.5 | 196.2 | 1.05232 | 1.12 / 1.47 |
| 8 | 0.2.83 | 206.7 | 196.7 | 1.05071 | 2.62 / 1.25 |
| 9 | 0.2.84 | 209.0 | 204.4 | 1.02275 | 2.21 / 3.55 |
| 10 | 0.2.83 | 216.3 | 198.9 | 1.08746 | 3.52 / 3.62 |
| 11 | 0.2.84 | 219.3 | 204.8 | 1.07104 | 3.85 / 3.9 |
| 12 | 0.2.83 | 212.3 | 197.7 | 1.07370 | 3.85 / 3.6 |
| 13 | 0.2.84 | 207.9 | 197.2 | 1.05400 | 3.07 / 3.29 |
| 14 | 0.2.83 | 209.8 | 198.8 | 1.05555 | 2.62 / 1.05 |
| 15 | 0.2.84 | 209.1 | 198.6 | 1.05286 | 3.13 / 1.53 |
| 16 | 0.2.83 | 210.2 | 201.9 | 1.04116 | 2.33 / 1.34 |
| 17 | 0.2.84 | 213.2 | 200.1 | 1.06513 | 1.02 / 1.29 |
| 18 | 0.2.83 | 209.1 | 199.4 | 1.04872 | 1.47 / 2.83 |
| 19 | 0.2.84 | 210.9 | 199.5 | 1.05755 | 1.19 / 1.88 |
| 20 | 0.2.83 | 210.3 | 195.2 | 1.07752 | 2.57 / 2.57 |
