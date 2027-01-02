# Speedometer 3.1: 0.2.88 against 0.2.87 on macOS, Linux and Windows

The comparison is with 0.2.87, the release published before it.

Each platform ran 20 alternating pairs of the two releases on one machine:
0.2.88 first in odd pairs, 0.2.87 first in even pairs. The ratio of a pair is
the 0.2.87 geometric mean divided by the 0.2.88 geometric mean, which equals the
0.2.88 score over the 0.2.87 score: above 1 means 0.2.88 was faster. The table
reports the median of the 20 ratios. Score is 1000 divided by the geometric
mean in milliseconds.

| Platform | Machine | Median ratio | Range | 0.2.88 faster | Median score 0.2.87 / 0.2.88 |
| --- | --- | ---: | ---: | ---: | ---: |
| macOS | MacBook Air M5, macOS 27.2.1 | 0.99125 | 0.97910–1.00039 | 1 of 20 | 12.059 / 11.962 |
| Linux | Dell i7-12700H, WSL2 Ubuntu 24.04.5 | 0.98779 | 0.92179–0.99788 | 0 of 20 | 4.680 / 4.613 |
| Windows | Dell i7-12700H, Windows 11 (build 26200) | 0.99532 | 0.97650–1.01908 | 6 of 20 | 5.059 / 5.040 |

On this corpus 0.2.88 was 0.9 % slower on macOS, 1.2 % slower on Linux and 0.5 %
slower on Windows. The workloads that lost more than 3 % are TodoMVC-Vue (0.955
on macOS, 0.969 on Linux), NewsSite-Next (0.961 on Linux), NewsSite-Nuxt (0.964
on Linux). The largest gain is TodoMVC-Svelte-Complex-DOM, 1.04 on Windows. The
table below has every workload. Scores are not comparable between platforms,
with records from other machines or with other browsers.

## Builds

0.2.87 is the published archive, checked against its SHA-256. 0.2.88 is the
executable that [this CI
run](https://github.com/i234dev/RabbitHoleBrowser/actions/runs/53252633576)
built from `62036d50`. The release adds one lookup in a cache, which behaves the
same in this build, tests, documents and figures. That run as a whole did not
pass: its macOS job stopped at a check of a test build, which that lookup
corrects. Each batch checked `--version` and the executable hash.

| Platform | 0.2.87 SHA-256 | 0.2.88 SHA-256 |
| --- | --- | --- |
| macOS arm64 | `a2eeeb370c19beb2cfd4fb03c7be647aae864c7f8687817da2288e5ed43f2e2e` | `01acb76f8c025638ffd03a15b4f75407a5161a3186493c47a4f634379ba0ac42` |
| Linux x64 | `02cb02cce8831fe0b256c0c6bbd396815ecfa85a94c671ffe41d83a5e52a2352` | `cdb9a48dd0d35c84547e5c245520c569dfe4d4759836c8dfaff9512335da6bee` |
| Windows x64 | `33203305b9f38f1ca90c2dad41ef84216540a458e37e74e89edcdd0ee189eace` | `3a5f09d1a93ad2de551ff48c5b4b48c946918fbf69d249a2fc897e4dac270c89` |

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

Median of the 20 ratios of each workload, above 1 where 0.2.88 was faster, and
the pairs it won, in alphabetical order.

| Workload | macOS | won | Linux | won | Windows | won |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Charts-chartjs | 1.0142 | 17 | 0.9702 | 3 | 0.9919 | 6 |
| Charts-observable-plot | 0.9991 | 10 | 0.9733 | 3 | 0.9873 | 9 |
| Editor-CodeMirror | 0.9896 | 7 | 0.9928 | 8 | 1.0194 | 14 |
| Editor-TipTap | 0.9808 | 2 | 1.0077 | 11 | 0.9865 | 6 |
| NewsSite-Next | 0.9909 | 5 | 0.9609 | 2 | 0.9905 | 4 |
| NewsSite-Nuxt | 0.9949 | 7 | 0.9641 | 4 | 0.9815 | 3 |
| Perf-Dashboard | 0.9969 | 8 | 0.9832 | 2 | 0.9959 | 7 |
| React-Stockcharts-SVG | 1.0148 | 14 | 0.9877 | 7 | 0.9877 | 3 |
| TodoMVC-Angular-Complex-DOM | 0.9907 | 5 | 0.9947 | 8 | 0.9971 | 7 |
| TodoMVC-Backbone | 0.9992 | 10 | 0.9874 | 5 | 1.0264 | 16 |
| TodoMVC-JavaScript-ES5 | 1.0063 | 12 | 0.9774 | 5 | 0.9969 | 8 |
| TodoMVC-JavaScript-ES6-Webpack-Complex-DOM | 0.9782 | 0 | 0.9856 | 6 | 0.9961 | 4 |
| TodoMVC-jQuery | 0.9704 | 0 | 1.0054 | 11 | 0.9802 | 2 |
| TodoMVC-Lit-Complex-DOM | 1.0078 | 12 | 1.0342 | 15 | 1.0049 | 12 |
| TodoMVC-Preact-Complex-DOM | 0.9858 | 6 | 0.9766 | 3 | 0.9924 | 9 |
| TodoMVC-React-Complex-DOM | 0.9856 | 2 | 0.9807 | 0 | 0.9919 | 6 |
| TodoMVC-React-Redux | 0.9947 | 6 | 0.9774 | 4 | 1.0077 | 14 |
| TodoMVC-Svelte-Complex-DOM | 0.9929 | 7 | 0.9798 | 6 | 1.0352 | 12 |
| TodoMVC-Vue | 0.9553 | 0 | 0.9692 | 2 | 0.9770 | 5 |
| TodoMVC-WebComponents | 0.9776 | 5 | 0.9953 | 8 | 0.9763 | 9 |

## Pairs

### macOS

2027-01-02 08:48 to 2027-01-02 08:57. Pairs discarded: 0. Medians by order:
0.99266 with 0.2.88 first, 0.98675 with 0.2.87 first.

| Pair | First | 0.2.87 ms | 0.2.88 ms | Ratio | Load, other cores before (0.2.87 / 0.2.88) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 0.2.88 | 83.3 | 83.4 | 0.99855 | 1.17, 0.11 / 1.11, 0.19 |
| 2 | 0.2.87 | 82.8 | 84.5 | 0.97910 | 1.14, 0.2 / 1.33, 0.21 |
| 3 | 0.2.88 | 82.8 | 83.7 | 0.98996 | 1.39, 0.1 / 1.33, 0.29 |
| 4 | 0.2.87 | 82.5 | 84.1 | 0.98180 | 1.29, 0.11 / 1.25, 0.22 |
| 5 | 0.2.88 | 83.3 | 83.3 | 1.00039 | 1.07, 0.16 / 1.19, 0.25 |
| 6 | 0.2.87 | 82.6 | 83.2 | 0.99285 | 0.97, 0.18 / 1.14, 0.24 |
| 7 | 0.2.88 | 82.8 | 83.6 | 0.99085 | 1.08, 0.19 / 1.1, 0.32 |
| 8 | 0.2.87 | 83.1 | 84.2 | 0.98628 | 1.14, 0.15 / 1.12, 0.25 |
| 9 | 0.2.88 | 82.8 | 83.4 | 0.99330 | 1.22, 0.21 / 1.09, 0.23 |
| 10 | 0.2.87 | 83.3 | 83.6 | 0.99661 | 1.58, 0.11 / 1.41, 0.17 |
| 11 | 0.2.88 | 83.3 | 83.5 | 0.99805 | 1.49, 0.24 / 1.54, 0.23 |
| 12 | 0.2.87 | 83.3 | 84.4 | 0.98722 | 1.3, 0.18 / 1.31, 0.16 |
| 13 | 0.2.88 | 82.9 | 83.6 | 0.99166 | 1.28, 0.36 / 1.24, 0.32 |
| 14 | 0.2.87 | 82.9 | 83.8 | 0.98899 | 1.14, 0.25 / 1.26, 0.23 |
| 15 | 0.2.88 | 83.1 | 83.4 | 0.99702 | 1.38, 0.23 / 1.2, 0.13 |
| 16 | 0.2.87 | 83.2 | 83.5 | 0.99548 | 1.64, 0.22 / 1.5, 0.24 |
| 17 | 0.2.88 | 82.9 | 83.6 | 0.99202 | 1.49, 0.1 / 1.54, 0.25 |
| 18 | 0.2.87 | 83.2 | 84.5 | 0.98386 | 1.49, 0.16 / 1.45, 0.35 |
| 19 | 0.2.88 | 82.7 | 84.0 | 0.98469 | 1.51, 0.16 / 1.67, 0.21 |
| 20 | 0.2.87 | 82.9 | 84.5 | 0.98065 | 1.46, 0.16 / 1.39, 0.14 |

### Linux

2027-01-02 07:52 to 2027-01-02 08:11. Pairs discarded: 0. Medians by order:
0.98820 and 0.98518.

| Pair | First | 0.2.87 ms | 0.2.88 ms | Ratio | Load, other cores before (0.2.87 / 0.2.88) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 0.2.88 | 213.4 | 231.5 | 0.92179 | 0.53, 0.02 / 0.11, 0.01 |
| 2 | 0.2.87 | 214.5 | 216.7 | 0.99021 | 0.63, 0.01 / 0.76, 0.02 |
| 3 | 0.2.88 | 212.3 | 217.2 | 0.97763 | 0.84, 0.02 / 0.77, 0.01 |
| 4 | 0.2.87 | 213.1 | 216.9 | 0.98258 | 0.81, 0.01 / 0.81, 0.02 |
| 5 | 0.2.88 | 214.5 | 217.2 | 0.98780 | 0.86, 0.02 / 0.81, 0.01 |
| 6 | 0.2.87 | 211.7 | 216.0 | 0.98012 | 0.89, 0.01 / 0.86, 0.01 |
| 7 | 0.2.88 | 215.5 | 216.4 | 0.99570 | 0.93, 0.01 / 0.99, 0.01 |
| 8 | 0.2.87 | 212.7 | 217.0 | 0.98019 | 0.95, 0.01 / 0.89, 0.02 |
| 9 | 0.2.88 | 213.9 | 215.5 | 0.99246 | 0.84, 0.01 / 0.87, 0.02 |
| 10 | 0.2.87 | 213.2 | 215.5 | 0.98927 | 1.19, 0.01 / 1.03, 0.01 |
| 11 | 0.2.88 | 215.4 | 215.8 | 0.99788 | 1.14, 0.01 / 1.09, 0.01 |
| 12 | 0.2.87 | 214.1 | 215.1 | 0.99566 | 1.17, 0.01 / 1.02, 0.02 |
| 13 | 0.2.88 | 214.8 | 217.3 | 0.98861 | 0.93, 0.01 / 1.02, 0.01 |
| 14 | 0.2.87 | 213.1 | 219.3 | 0.97158 | 1.01, 0.01 / 0.93, 0.02 |
| 15 | 0.2.88 | 215.7 | 218.5 | 0.98728 | 0.89, 0.01 / 0.95, 0.01 |
| 16 | 0.2.87 | 213.3 | 215.4 | 0.99033 | 0.93, 0.02 / 1.41, 0.01 |
| 17 | 0.2.88 | 214.2 | 216.4 | 0.98979 | 1.08, 0.02 / 1.27, 0.01 |
| 18 | 0.2.87 | 212.3 | 217.1 | 0.97770 | 0.98, 0.01 / 1.43, 0.02 |
| 19 | 0.2.88 | 213.9 | 217.5 | 0.98342 | 1.13, 0.02 / 1.35, 0.01 |
| 20 | 0.2.87 | 213.4 | 216.0 | 0.98778 | 0.33, 0.02 / 0.56, 0.01 |

### Windows

2027-01-02 08:28 to 2027-01-02 08:49. Pairs discarded: 0. Medians by order:
0.99665 and 0.99407. The corpus server ran in WSL2 and was reached through
localhost forwarding. Windows slows down programs started over SSH; that power
throttling was turned off for the browser and its renderers, for both versions,
as in the 0.2.86 and 0.2.87 records. Older Windows records were made with it on,
and do not compare with these.

| Pair | First | 0.2.87 ms | 0.2.88 ms | Ratio | Load, other cores before (0.2.87 / 0.2.88) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 0.2.88 | 196.9 | 198.6 | 0.99134 | 1.82 / 1.17 |
| 2 | 0.2.87 | 197.6 | 197.2 | 1.00194 | 1.72 / 1.37 |
| 3 | 0.2.88 | 197.0 | 198.4 | 0.99319 | 1.35 / 1.21 |
| 4 | 0.2.87 | 197.0 | 199.8 | 0.98611 | 1.09 / 1.19 |
| 5 | 0.2.88 | 199.6 | 198.0 | 1.00808 | 3.47 / 1.17 |
| 6 | 0.2.87 | 198.2 | 201.0 | 0.98598 | 1.12 / 1.03 |
| 7 | 0.2.88 | 199.2 | 198.4 | 1.00378 | 1.62 / 1.73 |
| 8 | 0.2.87 | 196.1 | 197.6 | 0.99256 | 1.17 / 0.98 |
| 9 | 0.2.88 | 196.5 | 198.2 | 0.99173 | 1.12 / 1.22 |
| 10 | 0.2.87 | 195.9 | 200.7 | 0.97650 | 1.73 / 1.9 |
| 11 | 0.2.88 | 197.1 | 197.5 | 0.99826 | 0.99 / 0.89 |
| 12 | 0.2.87 | 196.7 | 197.6 | 0.99559 | 0.91 / 0.99 |
| 13 | 0.2.88 | 197.7 | 197.1 | 1.00296 | 1.33 / 1.04 |
| 14 | 0.2.87 | 198.2 | 199.8 | 0.99188 | 1.27 / 0.9 |
| 15 | 0.2.88 | 203.0 | 199.2 | 1.01908 | 1.17 / 1.29 |
| 16 | 0.2.87 | 196.8 | 197.4 | 0.99729 | 1.14 / 1.74 |
| 17 | 0.2.88 | 198.4 | 199.9 | 0.99281 | 1.42 / 1.55 |
| 18 | 0.2.87 | 198.7 | 198.8 | 0.99938 | 1.14 / 0.96 |
| 19 | 0.2.88 | 198.0 | 199.0 | 0.99505 | 1.87 / 2.66 |
| 20 | 0.2.87 | 198.5 | 198.4 | 1.00049 | 1.93 / 1.15 |
