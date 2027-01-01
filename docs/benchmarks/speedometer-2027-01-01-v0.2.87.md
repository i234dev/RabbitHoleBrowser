# Speedometer 3.1: 0.2.87 against 0.2.86 on macOS, Linux and Windows

The comparison is with 0.2.86, the release published before it.

Each platform ran 20 alternating pairs of the two releases on one machine:
0.2.87 first in odd pairs, 0.2.86 first in even pairs. The ratio of a pair is
the 0.2.86 geometric mean divided by the 0.2.87 geometric mean, which equals the
0.2.87 score over the 0.2.86 score: above 1 means 0.2.87 was faster. The table
reports the median of the 20 ratios. Score is 1000 divided by the geometric
mean in milliseconds.

| Platform | Machine | Median ratio | Range | 0.2.87 faster | Median score 0.2.86 / 0.2.87 |
| --- | --- | ---: | ---: | ---: | ---: |
| macOS | MacBook Air M5, macOS 27.2.1 | 0.99728 | 0.98586–1.00617 | 5 of 20 | 12.139 / 12.098 |
| Linux | Dell i7-12700H, WSL2 Ubuntu 24.04.5 | 0.99718 | 0.97804–1.01350 | 9 of 20 | 4.760 / 4.744 |
| Windows | Dell i7-12700H, Windows 11 (build 26200) | 1.00155 | 0.98132–1.01329 | 12 of 20 | 5.050 / 5.054 |

On this corpus 0.2.87 was 0.3 % slower on macOS, 0.3 % slower on Linux and 0.2 %
faster on Windows. No workload lost more than 3 %; the slowest is
TodoMVC-JavaScript-ES5, 0.982 on Linux. The largest gain is
TodoMVC-Angular-Complex-DOM, 1.02 on Linux. The table below has every workload.
Scores are not comparable between platforms, with records from other machines or
with other browsers.

## Builds

0.2.86 is the published archive, checked against its SHA-256. 0.2.87 is the
executable that [this CI
run](https://github.com/i234dev/RabbitHoleBrowser/actions/runs/53077881298)
built from `a7225f54`. The release adds only documents and figures to that
revision. Each batch checked `--version` and the executable hash.

| Platform | 0.2.86 SHA-256 | 0.2.87 SHA-256 |
| --- | --- | --- |
| macOS arm64 | `ef664f25deb1427ca62f6f2e6e5c29383a301307a1e5a31cfb9c499e82385365` | `5644a204505827ec82bb55ccf92bee7a7739c17d117e934b06a36f67bfcc2654` |
| Linux x64 | `a468643cd232dfe9c1f674409a47c5856f75c97ee696aa527e4da316f5c8221f` | `4d8d54b0f3590a48877e1d3ab19a7d2575156d16eeb8991456c6ea62f452d2a3` |
| Windows x64 | `416042afd977928a1cca1fb6cd094746579c20c1ae5e33d03507942a8be47d37` | `dca9fc4b430d40c3385d70e7d47a95afe81b946dbdc4042e294d3cc56ef265c2` |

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

Median of the 20 ratios of each workload, above 1 where 0.2.87 was faster, and
the pairs it won, in alphabetical order.

| Workload | macOS | won | Linux | won | Windows | won |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Charts-chartjs | 0.9993 | 9 | 1.0063 | 11 | 0.9969 | 8 |
| Charts-observable-plot | 1.0016 | 11 | 0.9973 | 9 | 0.9990 | 9 |
| Editor-CodeMirror | 0.9973 | 8 | 0.9856 | 5 | 0.9987 | 10 |
| Editor-TipTap | 0.9926 | 6 | 0.9922 | 9 | 0.9951 | 9 |
| NewsSite-Next | 0.9978 | 9 | 0.9928 | 9 | 0.9969 | 8 |
| NewsSite-Nuxt | 0.9904 | 4 | 0.9976 | 10 | 0.9905 | 6 |
| Perf-Dashboard | 1.0017 | 13 | 0.9997 | 10 | 0.9975 | 9 |
| React-Stockcharts-SVG | 0.9999 | 10 | 0.9989 | 10 | 1.0031 | 12 |
| TodoMVC-Angular-Complex-DOM | 0.9994 | 9 | 1.0201 | 12 | 1.0022 | 13 |
| TodoMVC-Backbone | 1.0067 | 12 | 1.0013 | 10 | 0.9989 | 8 |
| TodoMVC-JavaScript-ES5 | 0.9828 | 5 | 0.9818 | 5 | 1.0055 | 11 |
| TodoMVC-JavaScript-ES6-Webpack-Complex-DOM | 0.9959 | 9 | 0.9966 | 8 | 1.0068 | 11 |
| TodoMVC-jQuery | 0.9989 | 9 | 0.9995 | 10 | 1.0115 | 15 |
| TodoMVC-Lit-Complex-DOM | 0.9923 | 5 | 0.9920 | 6 | 0.9929 | 9 |
| TodoMVC-Preact-Complex-DOM | 1.0018 | 10 | 1.0104 | 12 | 1.0071 | 12 |
| TodoMVC-React-Complex-DOM | 1.0021 | 11 | 0.9952 | 6 | 1.0058 | 13 |
| TodoMVC-React-Redux | 1.0037 | 13 | 0.9957 | 8 | 1.0019 | 12 |
| TodoMVC-Svelte-Complex-DOM | 0.9832 | 6 | 0.9892 | 9 | 1.0085 | 11 |
| TodoMVC-Vue | 0.9945 | 9 | 0.9933 | 9 | 1.0080 | 14 |
| TodoMVC-WebComponents | 0.9912 | 6 | 0.9954 | 9 | 1.0031 | 12 |

## Pairs

### macOS

2027-01-01 05:43 to 2027-01-01 05:56. Pairs discarded: 1. Medians by order:
0.99819 with 0.2.87 first, 0.99491 with 0.2.86 first.

| Pair | First | 0.2.86 ms | 0.2.87 ms | Ratio | Load, other cores before (0.2.86 / 0.2.87) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 0.2.87 | 82.0 | 81.8 | 1.00291 | 1.2, 0.18 / 1.24, 0.11 |
| 2 | 0.2.86 | 81.7 | 82.3 | 0.99298 | 1.23, 0.19 / 1.18, 0.22 |
| 3 | 0.2.87 | 81.7 | 82.0 | 0.99672 | 1.26, 0.13 / 1.14, 0.71 |
| 4 | 0.2.86 | 82.6 | 82.5 | 1.00102 | 1.36, 0.29 / 1.27, 0.22 |
| 5 | 0.2.87 | 82.1 | 81.9 | 1.00202 | 1.31, 0.1 / 1.37, 0.15 |
| 6 | 0.2.86 | 81.9 | 82.7 | 0.99097 | 1.24, 0.2 / 1.42, 0.2 |
| 7 | 0.2.87 | 82.3 | 82.5 | 0.99854 | 1.27, 0.07 / 1.32, 0.12 |
| 8 | 0.2.86 | 82.2 | 82.7 | 0.99456 | 1.14, 0.34 / 1.19, 0.19 |
| 9 | 0.2.87 | 82.4 | 82.6 | 0.99784 | 1.2, 0.21 / 1.14, 0.16 |
| 10 | 0.2.86 | 82.3 | 82.9 | 0.99273 | 1.22, 0.18 / 1.25, 0.59 |
| 11 | 0.2.87 | 82.7 | 82.7 | 1.00003 | 1.16, 0.18 / 1.19, 0.08 |
| 12 | 0.2.86 | 82.8 | 83.2 | 0.99526 | 1.19, 0.26 / 1.22, 0.12 |
| 13 | 0.2.87 | 82.1 | 83.3 | 0.98586 | 2.05, 0.19 / 1.31, 0.2 |
| 14 | 0.2.86 | 82.8 | 82.9 | 0.99847 | 1.82, 0.18 / 1.63, 0.15 |
| 15 | 0.2.87 | 82.8 | 82.3 | 1.00617 | 1.58, 0.24 / 1.41, 0.16 |
| 16 | 0.2.86 | 81.7 | 82.2 | 0.99354 | 1.39, 0.12 / 1.3, 0.18 |
| 17 | 0.2.87 | 82.6 | 83.3 | 0.99126 | 1.44, 0.26 / 1.52, 0.27 |
| 18 | 0.2.86 | 82.5 | 82.6 | 0.99848 | 2.01, 0.22 / 1.99, 0.11 |
| 19 | 0.2.87 | 83.1 | 83.4 | 0.99632 | 1.6, 0.3 / 1.7, 0.19 |
| 20 | 0.2.86 | 83.0 | 83.1 | 0.99920 | 1.66, 0.11 / 1.51, 0.1 |

### Linux

2027-01-01 05:16 to 2027-01-01 05:36. Pairs discarded: 0. Medians by order:
1.00244 and 0.99345.

| Pair | First | 0.2.86 ms | 0.2.87 ms | Ratio | Load, other cores before (0.2.86 / 0.2.87) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 0.2.87 | 209.7 | 212.1 | 0.98852 | 0.32, 0.01 / 0.06, 0.01 |
| 2 | 0.2.86 | 209.8 | 213.0 | 0.98478 | 0.5, 0.01 / 0.73, 0.01 |
| 3 | 0.2.87 | 211.4 | 210.2 | 1.00585 | 0.8, 0.01 / 0.82, 0.01 |
| 4 | 0.2.86 | 210.0 | 212.1 | 0.99013 | 0.93, 0.01 / 0.86, 0.01 |
| 5 | 0.2.87 | 213.2 | 210.4 | 1.01350 | 0.95, 0.01 / 1.06, 0.02 |
| 6 | 0.2.86 | 208.4 | 210.8 | 0.98841 | 0.97, 0.01 / 0.95, 0.01 |
| 7 | 0.2.87 | 209.9 | 209.6 | 1.00123 | 1.22, 0.01 / 0.98, 0.01 |
| 8 | 0.2.86 | 211.1 | 209.9 | 1.00548 | 1.07, 0.01 / 1.04, 0.01 |
| 9 | 0.2.87 | 208.8 | 213.5 | 0.97804 | 1.11, 0.01 / 0.94, 0.01 |
| 10 | 0.2.86 | 209.8 | 210.7 | 0.99605 | 0.99, 0.0 / 0.91, 0.01 |
| 11 | 0.2.87 | 211.7 | 210.1 | 1.00755 | 0.89, 0.01 / 0.87, 0.01 |
| 12 | 0.2.86 | 210.8 | 213.0 | 0.98925 | 0.86, 0.01 / 0.89, 0.01 |
| 13 | 0.2.87 | 213.0 | 212.2 | 1.00365 | 0.93, 0.0 / 0.99, 0.01 |
| 14 | 0.2.86 | 212.5 | 211.3 | 1.00547 | 1.03, 0.01 / 0.93, 0.01 |
| 15 | 0.2.87 | 209.5 | 209.9 | 0.99831 | 0.89, 0.02 / 0.96, 0.01 |
| 16 | 0.2.86 | 209.0 | 210.7 | 0.99201 | 0.85, 0.02 / 0.9, 0.01 |
| 17 | 0.2.87 | 210.1 | 212.5 | 0.98875 | 1.01, 0.01 / 1.02, 0.02 |
| 18 | 0.2.86 | 210.4 | 210.0 | 1.00177 | 0.98, 0.02 / 0.96, 0.02 |
| 19 | 0.2.87 | 212.2 | 211.4 | 1.00364 | 0.96, 0.01 / 0.98, 0.01 |
| 20 | 0.2.86 | 209.1 | 210.2 | 0.99488 | 0.07, 0.01 / 0.58, 0.0 |

### Windows

2027-01-01 05:46 to 2027-01-01 06:08. Pairs discarded: 0. Medians by order:
0.99844 and 1.00602. The corpus server ran in WSL2 and was reached through
localhost forwarding. Windows slows down programs started over SSH; that power
throttling was turned off for the browser and its renderers, for both versions,
as in the 0.2.85 and 0.2.86 records. Older Windows records were made with it on,
and do not compare with these.

| Pair | First | 0.2.86 ms | 0.2.87 ms | Ratio | Load, other cores before (0.2.86 / 0.2.87) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 0.2.87 | 198.2 | 197.7 | 1.00271 | 1.47 / 0.97 |
| 2 | 0.2.86 | 198.2 | 198.0 | 1.00107 | 0.94 / 1.19 |
| 3 | 0.2.87 | 197.6 | 199.0 | 0.99286 | 1.36 / 1.21 |
| 4 | 0.2.86 | 197.9 | 196.9 | 1.00518 | 1.1 / 1.53 |
| 5 | 0.2.87 | 197.7 | 198.0 | 0.99847 | 1.05 / 1.29 |
| 6 | 0.2.86 | 198.6 | 196.2 | 1.01231 | 1.19 / 1.03 |
| 7 | 0.2.87 | 197.7 | 201.4 | 0.98132 | 1.17 / 1.06 |
| 8 | 0.2.86 | 196.8 | 198.5 | 0.99176 | 1.05 / 0.99 |
| 9 | 0.2.87 | 197.1 | 197.8 | 0.99632 | 1.05 / 1.07 |
| 10 | 0.2.86 | 197.2 | 195.7 | 1.00731 | 1.69 / 1.05 |
| 11 | 0.2.87 | 198.4 | 198.2 | 1.00067 | 1.32 / 1.09 |
| 12 | 0.2.86 | 199.4 | 198.0 | 1.00685 | 1.24 / 1.18 |
| 13 | 0.2.87 | 197.4 | 198.3 | 0.99543 | 2.34 / 1.41 |
| 14 | 0.2.86 | 198.4 | 198.0 | 1.00204 | 1.33 / 1.48 |
| 15 | 0.2.87 | 198.0 | 197.6 | 1.00208 | 1.0 / 1.27 |
| 16 | 0.2.86 | 198.7 | 197.7 | 1.00484 | 1.07 / 1.84 |
| 17 | 0.2.87 | 197.4 | 197.8 | 0.99842 | 3.06 / 1.37 |
| 18 | 0.2.86 | 198.4 | 195.8 | 1.01329 | 1.48 / 1.78 |
| 19 | 0.2.87 | 198.1 | 198.3 | 0.99891 | 1.28 / 1.48 |
| 20 | 0.2.86 | 199.1 | 197.4 | 1.00848 | 1.67 / 1.42 |
