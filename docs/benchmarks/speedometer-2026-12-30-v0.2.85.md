# Speedometer 3.1: 0.2.85 against 0.2.84 on macOS, Linux and Windows

The comparison is with 0.2.84, the release published before it.

Each platform ran 20 alternating pairs of the two releases on one machine:
0.2.85 first in odd pairs, 0.2.84 first in even pairs. The ratio of a pair is
the 0.2.84 geometric mean divided by the 0.2.85 geometric mean, which equals the
0.2.85 score over the 0.2.84 score: above 1 means 0.2.85 was faster. The table
reports the median of the 20 ratios. Score is 1000 divided by the geometric
mean in milliseconds.

| Platform | Machine | Median ratio | Range | 0.2.85 faster | Median score 0.2.84 / 0.2.85 |
| --- | --- | ---: | ---: | ---: | ---: |
| macOS | MacBook Air M5, macOS 27.2.1 | 1.03213 | 1.01277–1.04408 | 20 of 20 | 11.699 / 12.060 |
| Linux | Dell i7-12700H, WSL2 Ubuntu 24.04.5 | 1.00920 | 0.99234–1.03478 | 16 of 20 | 4.715 / 4.774 |
| Windows | Dell i7-12700H, Windows 11 (build 26200) | 0.99324 | 0.98304–1.00326 | 4 of 20 | 5.109 / 5.085 |

On this corpus 0.2.85 was 3.2 % faster on macOS, 0.9 % faster on Linux and
0.7 % slower on Windows, where it lost 16 of the 20 pairs. The largest losses are
in TodoMVC-JavaScript-ES6-Webpack-Complex-DOM (0.921 on Windows, 0.953 on
macOS), NewsSite-Next (0.929 on Linux, 0.932 on Windows, 0.978 on macOS),
NewsSite-Nuxt (0.949 on Windows), TodoMVC-Backbone (0.957 on Windows) and
TodoMVC-Angular-Complex-DOM (0.958 on Windows). Perf-Dashboard gains the most, 1.10
to 1.22. The table below has every workload. Scores are not comparable between
platforms, with records from other machines or with other browsers.

## Builds

0.2.84 is the published archive, checked against its SHA-256. 0.2.85 is the
executable that
[this CI run](https://github.com/i234dev/RabbitHoleBrowser/actions/runs/52647909446)
built from `1b915736`. Two tests with a race of their own failed in that run;
what the release adds to the revision is their repair, documents and figures.
Each batch checked `--version` and the executable hash.

| Platform | 0.2.84 SHA-256 | 0.2.85 SHA-256 |
| --- | --- | --- |
| macOS arm64 | `f8795a3a5ada7cf930c6af15d905963e326a71f8eae053b97d1e7f69efb1762f` | `d9881882e9db087154d3287e7434605cdf4d6c78a933e0cac6dd99717a4aa08f` |
| Linux x64 | `ac55c49b39331631582cdc5c69f9a3c7ce0c5e20b0861e070be594bf2a7f93ee` | `0df4953b28c4de7e4028e20726027006c7704dda6ad05b60b3f14ea6731f7ca3` |
| Windows x64 | `2e24426d4f878225f75fe68c6c92eb2e93883e0d7f6ef141913536a5bd00348c` | `2a03873542edb733a8911e83f9ab04b34c13338b9c678033392999eb72570d27` |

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
started only with at most one CPU core busy elsewhere (Windows: 80 % of the CPU idle), and on macOS
and Linux a pair with more activity than that during a run was discarded and
repeated.

## Every workload

Median of the 20 ratios of each workload, above 1 where 0.2.85 was faster, and
the pairs it won, in alphabetical order.

| Workload | macOS | won | Linux | won | Windows | won |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Charts-chartjs | 1.0232 | 15 | 1.0192 | 12 | 1.0049 | 13 |
| Charts-observable-plot | 1.2019 | 19 | 1.0320 | 18 | 1.0327 | 16 |
| Editor-CodeMirror | 1.0146 | 17 | 1.0212 | 14 | 0.9613 | 5 |
| Editor-TipTap | 1.0042 | 12 | 0.9853 | 7 | 0.9748 | 5 |
| NewsSite-Next | 0.9784 | 3 | 0.9288 | 0 | 0.9317 | 3 |
| NewsSite-Nuxt | 1.0256 | 19 | 0.9901 | 5 | 0.9485 | 0 |
| Perf-Dashboard | 1.2227 | 20 | 1.1014 | 20 | 1.1664 | 20 |
| React-Stockcharts-SVG | 1.0392 | 18 | 1.0582 | 18 | 1.0139 | 16 |
| TodoMVC-Angular-Complex-DOM | 0.9957 | 9 | 0.9810 | 5 | 0.9579 | 3 |
| TodoMVC-Backbone | 1.0127 | 15 | 1.0739 | 15 | 0.9568 | 3 |
| TodoMVC-JavaScript-ES5 | 1.0381 | 20 | 1.0358 | 17 | 1.0100 | 14 |
| TodoMVC-JavaScript-ES6-Webpack-Complex-DOM | 0.9531 | 0 | 1.0091 | 13 | 0.9208 | 0 |
| TodoMVC-jQuery | 0.9964 | 4 | 1.0636 | 20 | 0.9873 | 4 |
| TodoMVC-Lit-Complex-DOM | 0.9905 | 3 | 0.9634 | 4 | 1.0184 | 14 |
| TodoMVC-Preact-Complex-DOM | 0.9833 | 6 | 1.0542 | 15 | 0.9840 | 7 |
| TodoMVC-React-Complex-DOM | 1.0409 | 19 | 0.9917 | 9 | 0.9925 | 7 |
| TodoMVC-React-Redux | 1.0737 | 20 | 0.9728 | 5 | 0.9868 | 5 |
| TodoMVC-Svelte-Complex-DOM | 1.0210 | 13 | 1.0115 | 12 | 0.9648 | 4 |
| TodoMVC-Vue | 1.1152 | 16 | 0.9829 | 9 | 1.0588 | 16 |
| TodoMVC-WebComponents | 1.0368 | 17 | 1.0210 | 14 | 0.9752 | 6 |

## Memory, and where the collector runs

A page of 0.2.84 kept the memory of every frame it removed. Speedometer removes
one after each workload, so that version never used that memory again and took
new one. 0.2.85 gives it back. Followed on the MacBook Air M5, in whole runs of
builds made from source on that machine, 0.2.84 against the candidate
`df26c10e`:

| Measure | 0.2.84 | 0.2.85 candidate |
| --- | ---: | ---: |
| Memory of the page's process at the end, six runs (MB) | 1,937 to 2,344 | 493 to 718 |
| Collections per run | 30 to 33 | 98 to 118 |
| Collection work per run (ms) | 626 to 750 | 853 to 937 |

With less memory in use the collector runs sooner, and more often, and part of
that work falls in the timed steps.

A first candidate, `7540951a`, was slower than 0.2.84 on the laptop: 0.967 on
Linux (20 pairs, none faster) and 0.977 on Windows (six pairs, none faster),
with 1.012 on the Mac. The page took the memory of its removed frames in the
order it had been freed, spread over many places, and waited for each. It is
handed out in the order of the addresses now, and the figures above are those of
the release.

## Pairs

### macOS

2026-12-30 03:55 to 2026-12-30 04:04. Pairs discarded: 0. Medians by order:
1.03195 with 0.2.85 first, 1.03213 with 0.2.84 first.

| Pair | First | 0.2.84 ms | 0.2.85 ms | Ratio | Load, other cores before (0.2.84 / 0.2.85) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 0.2.85 | 84.8 | 81.9 | 1.03543 | 1.52, 0.13 / 1.39, 0.08 |
| 2 | 0.2.84 | 85.5 | 82.3 | 1.03877 | 1.44, 0.36 / 1.49, 0.3 |
| 3 | 0.2.85 | 84.8 | 82.5 | 1.02887 | 1.3, 0.27 / 1.38, 0.15 |
| 4 | 0.2.84 | 85.4 | 82.5 | 1.03532 | 1.15, 0.24 / 1.13, 0.21 |
| 5 | 0.2.85 | 85.3 | 82.8 | 1.03109 | 1.08, 0.11 / 1.1, 0.45 |
| 6 | 0.2.84 | 85.9 | 82.7 | 1.03819 | 1.21, 0.15 / 1.16, 0.21 |
| 7 | 0.2.85 | 85.3 | 82.5 | 1.03425 | 1.36, 0.15 / 1.28, 0.23 |
| 8 | 0.2.84 | 85.6 | 83.0 | 1.03188 | 1.28, 0.37 / 1.22, 0.25 |
| 9 | 0.2.85 | 85.7 | 83.5 | 1.02587 | 1.85, 0.25 / 1.46, 0.39 |
| 10 | 0.2.84 | 84.0 | 82.9 | 1.01277 | 1.81, 0.12 / 1.71, 0.34 |
| 11 | 0.2.85 | 85.4 | 83.2 | 1.02646 | 1.43, 0.12 / 1.55, 0.35 |
| 12 | 0.2.84 | 84.8 | 83.1 | 1.02133 | 1.52, 0.11 / 1.4, 0.22 |
| 13 | 0.2.85 | 85.7 | 82.7 | 1.03569 | 1.33, 0.26 / 1.23, 0.25 |
| 14 | 0.2.84 | 85.7 | 83.0 | 1.03216 | 1.26, 0.11 / 1.12, 0.11 |
| 15 | 0.2.85 | 85.8 | 83.1 | 1.03280 | 1.13, 0.21 / 1.17, 0.21 |
| 16 | 0.2.84 | 85.7 | 83.0 | 1.03211 | 1.62, 0.11 / 1.4, 0.14 |
| 17 | 0.2.85 | 86.6 | 82.9 | 1.04408 | 1.28, 0.27 / 1.27, 0.27 |
| 18 | 0.2.84 | 85.8 | 83.1 | 1.03350 | 1.22, 0.5 / 1.24, 0.33 |
| 19 | 0.2.85 | 85.2 | 82.9 | 1.02765 | 1.22, 0.34 / 1.26, 0.22 |
| 20 | 0.2.84 | 85.4 | 83.3 | 1.02523 | 1.1, 0.34 / 1.21, 0.32 |

### Linux

2026-12-30 03:00 to 2026-12-30 03:21. Pairs discarded: 0. Medians by order:
1.01714 and 1.00673.

| Pair | First | 0.2.84 ms | 0.2.85 ms | Ratio | Load, other cores before (0.2.84 / 0.2.85) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 0.2.85 | 213.6 | 208.4 | 1.02493 | 0.45, 0.01 / 0.01, 0.0 |
| 2 | 0.2.84 | 210.9 | 209.0 | 1.00916 | 0.64, 0.05 / 0.75, 0.04 |
| 3 | 0.2.85 | 211.4 | 208.5 | 1.01390 | 0.85, 0.01 / 0.76, 0.02 |
| 4 | 0.2.84 | 211.9 | 209.6 | 1.01098 | 0.82, 0.04 / 0.88, 0.03 |
| 5 | 0.2.85 | 213.6 | 208.4 | 1.02503 | 0.94, 0.0 / 1.03, 0.01 |
| 6 | 0.2.84 | 216.0 | 208.8 | 1.03478 | 1.01, 0.05 / 1.0, 0.04 |
| 7 | 0.2.85 | 211.1 | 207.8 | 1.01582 | 0.88, 0.01 / 0.94, 0.01 |
| 8 | 0.2.84 | 211.1 | 212.1 | 0.99513 | 0.92, 0.05 / 0.89, 0.08 |
| 9 | 0.2.85 | 213.8 | 208.3 | 1.02645 | 0.81, 0.02 / 0.93, 0.02 |
| 10 | 0.2.84 | 213.1 | 211.5 | 1.00749 | 0.93, 0.04 / 0.96, 0.04 |
| 11 | 0.2.85 | 211.0 | 211.2 | 0.99898 | 0.96, 0.02 / 0.95, 0.02 |
| 12 | 0.2.84 | 212.3 | 211.0 | 1.00598 | 0.9, 0.04 / 0.93, 0.04 |
| 13 | 0.2.85 | 211.6 | 209.6 | 1.00924 | 0.94, 0.01 / 0.94, 0.02 |
| 14 | 0.2.84 | 213.0 | 213.1 | 0.99928 | 0.96, 0.05 / 0.9, 0.06 |
| 15 | 0.2.85 | 210.9 | 209.0 | 1.00916 | 1.05, 0.05 / 0.93, 0.01 |
| 16 | 0.2.84 | 209.8 | 211.4 | 0.99234 | 1.03, 0.05 / 0.87, 0.05 |
| 17 | 0.2.85 | 214.3 | 208.4 | 1.02821 | 1.03, 0.01 / 0.84, 0.02 |
| 18 | 0.2.84 | 212.7 | 212.4 | 1.00153 | 0.94, 0.05 / 0.96, 0.05 |
| 19 | 0.2.85 | 213.4 | 209.5 | 1.01847 | 0.91, 0.0 / 0.9, 0.01 |
| 20 | 0.2.84 | 211.3 | 209.4 | 1.00906 | 0.02, 0.01 / 0.35, 0.05 |

### Windows

2026-12-30 03:55 to 2026-12-30 04:17. Pairs discarded: 0. Medians by order:
0.99472 and 0.98877. The corpus server ran in WSL2 and was
reached through localhost forwarding. Windows slows down programs started over
SSH; that power throttling was turned off for the browser and its renderers, for
both versions, as in the 0.2.84 record. Older Windows records were made with it
on, and do not compare with these.

| Pair | First | 0.2.84 ms | 0.2.85 ms | Ratio | Load, other cores before (0.2.84 / 0.2.85) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 0.2.85 | 196.1 | 198.9 | 0.98605 | 1.37 / 1.0 |
| 2 | 0.2.84 | 194.1 | 196.3 | 0.98920 | 1.72 / 1.16 |
| 3 | 0.2.85 | 195.9 | 196.6 | 0.99660 | 1.18 / 1.12 |
| 4 | 0.2.84 | 194.1 | 196.8 | 0.98674 | 1.31 / 1.19 |
| 5 | 0.2.85 | 195.7 | 195.7 | 0.99994 | 1.36 / 1.55 |
| 6 | 0.2.84 | 196.6 | 196.4 | 1.00079 | 1.15 / 2.69 |
| 7 | 0.2.85 | 195.5 | 195.8 | 0.99847 | 1.16 / 1.11 |
| 8 | 0.2.84 | 196.3 | 197.6 | 0.99320 | 1.6 / 1.82 |
| 9 | 0.2.85 | 194.8 | 196.1 | 0.99313 | 1.11 / 1.81 |
| 10 | 0.2.84 | 197.7 | 197.0 | 1.00326 | 2.01 / 2.94 |
| 11 | 0.2.85 | 197.1 | 196.9 | 1.00086 | 1.02 / 1.76 |
| 12 | 0.2.84 | 196.0 | 195.7 | 1.00163 | 1.3 / 1.24 |
| 13 | 0.2.85 | 195.8 | 197.1 | 0.99329 | 1.25 / 1.2 |
| 14 | 0.2.84 | 193.7 | 196.4 | 0.98631 | 1.56 / 1.25 |
| 15 | 0.2.85 | 194.8 | 197.1 | 0.98822 | 0.93 / 2.07 |
| 16 | 0.2.84 | 194.9 | 198.2 | 0.98304 | 2.22 / 1.36 |
| 17 | 0.2.85 | 195.6 | 196.9 | 0.99341 | 1.32 / 1.22 |
| 18 | 0.2.84 | 194.1 | 196.4 | 0.98834 | 1.13 / 1.2 |
| 19 | 0.2.85 | 195.8 | 196.5 | 0.99603 | 2.02 / 1.68 |
| 20 | 0.2.84 | 195.8 | 198.6 | 0.98591 | 1.45 / 1.75 |
