# Speedometer 3.1: 0.2.83 against 0.2.78 on macOS, Linux and Windows

The comparison is with 0.2.78, the last release measured with this suite; the
releases between the two were not measured before they were published, so the
figures are the change accumulated over all of them.

Each platform ran 20 alternating pairs of the two releases on one machine:
0.2.83 first in odd pairs, 0.2.78 first in even pairs. The ratio of a pair is
the 0.2.78 geometric mean divided by the 0.2.83 geometric mean, which equals the
0.2.83 score over the 0.2.78 score: above 1 means 0.2.83 was faster. The table
reports the median of the 20 ratios. Score is 1000 divided by the geometric
mean in milliseconds.

| Platform | Machine | Median ratio | Range | 0.2.83 faster | Median score 0.2.78 / 0.2.83 |
| --- | --- | ---: | ---: | ---: | ---: |
| macOS | MacBook Pro M3 Pro, macOS 27.2.1 | 1.01239 | 0.97329–1.03855 | 14 of 20 | 8.159 / 8.247 |
| Linux | Dell i7-12700H, WSL2 Ubuntu 24.04.5 | 0.98762 | 0.95832–1.00330 | 2 of 20 | 4.409 / 4.345 |
| Windows | Dell i7-12700H, Windows 11 (build 26200) | 0.98276 | 0.96789–0.99371 | 0 of 20 | 0.980 / 0.962 |

On this corpus 0.2.83 was 1.2 % faster on macOS, 1.2 % slower on Linux and
1.7 % slower on Windows. Scores are not
comparable between platforms, with records from other machines or with other
browsers.

One workload weighs on these figures. `TodoMVC-JavaScript-ES5` stalls in some
iterations, more often in 0.2.78: on macOS in 30 of its 60 iterations, and in 3
of 60 with 0.2.83. Without that workload the median ratios are 0.99153 on macOS
(0.2.83 faster in 3 of 20 pairs), 0.98841 on Linux (2 of 20) and 0.98100 on
Windows (0 of 20). So the gain on macOS is that of the stall; the rest of the
suite is slightly slower there too.

The project asks for no loss beyond 1 % in a paired run. This release goes
beyond it on Linux and Windows and was published knowing it. On macOS and Linux
the loss was already in the published releases: against 0.2.82, in the same way
and with 20 pairs, the same build gives 1.01034 on macOS (0.96746–1.03931, faster in 15)
and 0.99778 on Linux (0.92847–1.01485, faster in 6); without the stalling
workload, 1.00382 and 0.99943. That comparison was not made on Windows, so there
it is not known how much of the loss is new.

## Causes known so far

Counted in instructions on the published builds:

- 0.2.80: rules for `:root` are tried on every element, and the browser's own
  style sheet got eight more of them. A color inherited by about 1,600 elements
  costs 29 % more to compute.
- 0.2.81: each small `fill()` of a canvas costs about 2,700 instructions more.
  A dashboard workload makes 14,403 of them per iteration. This is about half
  of what that workload lost in 0.2.81.
- 0.2.82: reading `offsetWidth` of a deeply nested element costs nearly three
  times as much. This is a small part of the loss of 0.2.82.

The other half of the dashboard's loss in 0.2.81 and most of its loss in 0.2.82
are not explained. None of these is corrected in 0.2.83.

## Builds

Both versions are release archives; 0.2.78 was checked against the SHA-256 of
the published asset. 0.2.83 is built from `c6d60ba2`. It is a candidate, from
[this CI run](https://github.com/i234dev/RabbitHoleBrowser/actions/runs/51905530078);
the release adds a correction of the reader view, texts and figures. Each batch checked `--version` and the
executable hash.

| Platform | 0.2.78 SHA-256 | 0.2.83 SHA-256 |
| --- | --- | --- |
| macOS arm64 | `6c362959ac50e634851eb3fd83ff2f6291dbcbefbf2c6b5ca22692da172a9f49` | `8eee18a2321c78a7e03a735bfc66337f4ce06f9199e1c1801f10a3f55a6a5e9c` |
| Linux x64 | `ff41fb338c2653b60aa41274e19209527479640c5e213e21431100b1280d8b81` | `18a70514b9891b4fa9c8ad166c4a97937972a1d01bf2847f0dac6be910009afb` |
| Windows x64 | `93c9bd41db2cc72926f24eb319f1dfc0baee37da146667bde9d2c5c4ca6f8dcd` | `cb7d69448f46de639d638247ae03a8f03a64d557e15fed82375be87d6006da73` |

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
started only with at most one CPU core busy elsewhere (macOS: 2.2 of 12
cores, because other programs used a steady 1.4 to 2 cores for both versions; Windows: 80 % of the CPU idle), and on macOS
and Linux a pair with more activity than that during a run was discarded and
repeated.

### macOS

2026-12-26 08:33 to 2026-12-26 08:50. Pairs discarded: 1. Medians by order:
1.01239 with 0.2.83 first, 1.01054 with 0.2.78 first.

| Pair | First | 0.2.78 ms | 0.2.83 ms | Ratio | Load, other cores before (0.2.78 / 0.2.83) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 0.2.83 | 118.6 | 120.0 | 0.98836 | 3.24, 1.78 / 3.56, 1.92 |
| 2 | 0.2.78 | 123.4 | 120.4 | 1.02443 | 3.32, 1.53 / 3.06, 1.68 |
| 3 | 0.2.83 | 122.5 | 120.8 | 1.01413 | 3.83, 1.53 / 3.89, 1.62 |
| 4 | 0.2.78 | 123.7 | 121.0 | 1.02227 | 4.03, 1.87 / 4.0, 1.51 |
| 5 | 0.2.83 | 123.3 | 120.5 | 1.02322 | 3.47, 1.56 / 3.74, 1.6 |
| 6 | 0.2.78 | 119.3 | 122.6 | 0.97329 | 3.12, 1.75 / 3.22, 2.04 |
| 7 | 0.2.83 | 119.7 | 121.0 | 0.98886 | 2.8, 1.88 / 2.74, 1.79 |
| 8 | 0.2.78 | 123.8 | 122.1 | 1.01418 | 2.63, 1.62 / 2.53, 1.62 |
| 9 | 0.2.83 | 122.5 | 121.2 | 1.01066 | 2.97, 1.6 / 2.77, 1.47 |
| 10 | 0.2.78 | 123.2 | 121.1 | 1.01676 | 3.56, 1.44 / 3.03, 1.49 |
| 11 | 0.2.83 | 122.6 | 121.8 | 1.00688 | 3.17, 1.44 / 3.24, 1.47 |
| 12 | 0.2.78 | 122.1 | 121.3 | 1.00690 | 2.96, 1.67 / 3.58, 1.71 |
| 13 | 0.2.83 | 126.3 | 121.6 | 1.03855 | 2.77, 1.56 / 3.05, 1.64 |
| 14 | 0.2.78 | 121.2 | 120.5 | 1.00647 | 2.5, 1.32 / 2.36, 1.43 |
| 15 | 0.2.83 | 124.1 | 121.6 | 1.01987 | 2.99, 1.39 / 3.13, 1.3 |
| 16 | 0.2.78 | 123.8 | 120.4 | 1.02834 | 3.22, 1.44 / 3.3, 1.5 |
| 17 | 0.2.83 | 119.3 | 122.4 | 0.97426 | 2.53, 1.59 / 2.71, 1.43 |
| 18 | 0.2.78 | 120.7 | 121.6 | 0.99294 | 2.7, 1.63 / 2.55, 1.55 |
| 19 | 0.2.83 | 123.9 | 121.7 | 1.01785 | 2.76, 1.35 / 2.71, 1.34 |
| 20 | 0.2.78 | 122.2 | 122.4 | 0.99874 | 2.7, 1.43 / 2.44, 1.37 |

### Linux

2026-12-26 08:47 to 2026-12-26 09:09. Pairs discarded: 0. Medians by order:
0.98820 and 0.98527.

| Pair | First | 0.2.78 ms | 0.2.83 ms | Ratio | Load, other cores before (0.2.78 / 0.2.83) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 0.2.83 | 225.2 | 232.4 | 0.96897 | 0.58, 0.05 / 0.21, 0.01 |
| 2 | 0.2.78 | 227.2 | 231.6 | 0.98133 | 0.75, 0.04 / 0.79, 0.03 |
| 3 | 0.2.83 | 226.7 | 227.5 | 0.99645 | 0.8, 0.03 / 0.81, 0.05 |
| 4 | 0.2.78 | 227.7 | 227.9 | 0.99875 | 0.83, 0.06 / 0.83, 0.04 |
| 5 | 0.2.83 | 226.3 | 228.5 | 0.99038 | 0.98, 0.06 / 0.96, 0.03 |
| 6 | 0.2.78 | 226.6 | 232.3 | 0.97586 | 0.91, 0.07 / 0.95, 0.05 |
| 7 | 0.2.83 | 225.9 | 230.6 | 0.97961 | 0.85, 0.05 / 0.89, 0.05 |
| 8 | 0.2.78 | 226.2 | 227.2 | 0.99548 | 0.84, 0.03 / 0.83, 0.03 |
| 9 | 0.2.83 | 227.3 | 232.8 | 0.97625 | 0.93, 0.05 / 0.75, 0.05 |
| 10 | 0.2.78 | 227.8 | 229.2 | 0.99382 | 0.88, 0.03 / 0.85, 0.03 |
| 11 | 0.2.83 | 227.1 | 227.7 | 0.99708 | 0.97, 0.03 / 0.91, 0.03 |
| 12 | 0.2.78 | 228.0 | 230.3 | 0.99008 | 1.03, 0.03 / 1.13, 0.05 |
| 13 | 0.2.83 | 227.0 | 230.2 | 0.98601 | 1.25, 0.03 / 1.22, 0.05 |
| 14 | 0.2.78 | 226.0 | 230.4 | 0.98088 | 1.17, 0.06 / 1.02, 0.06 |
| 15 | 0.2.83 | 230.3 | 229.6 | 1.00330 | 0.99, 0.05 / 1.01, 0.03 |
| 16 | 0.2.78 | 225.4 | 232.6 | 0.96915 | 0.99, 0.04 / 1.0, 0.06 |
| 17 | 0.2.83 | 223.8 | 233.5 | 0.95832 | 0.29, 0.03 / 0.09, 0.0 |
| 18 | 0.2.78 | 223.2 | 230.1 | 0.97017 | 0.49, 0.03 / 0.69, 0.05 |
| 19 | 0.2.83 | 228.9 | 228.3 | 1.00269 | 1.03, 0.04 / 0.75, 0.05 |
| 20 | 0.2.78 | 227.6 | 230.1 | 0.98922 | 0.89, 0.03 / 1.02, 0.03 |

### Windows

2026-12-26 09:13 to 2026-12-26 11:06. Pairs discarded: 0. Medians by order:
0.98054 and 0.98276. The corpus server ran in WSL2 and was
reached through localhost forwarding, as in the earlier Windows records.

| Pair | First | 0.2.78 ms | 0.2.83 ms | Ratio | Load, other cores before (0.2.78 / 0.2.83) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 0.2.83 | 1018.6 | 1045.4 | 0.97435 | 1.27 / 1.37 |
| 2 | 0.2.78 | 1018.8 | 1039.8 | 0.97978 | 1.02 / 0.89 |
| 3 | 0.2.83 | 1012.4 | 1028.0 | 0.98486 | 1.47 / 1.19 |
| 4 | 0.2.78 | 1028.3 | 1045.0 | 0.98395 | 0.94 / 1.63 |
| 5 | 0.2.83 | 1012.0 | 1036.3 | 0.97655 | 1.31 / 2.18 |
| 6 | 0.2.78 | 1023.8 | 1049.9 | 0.97511 | 1.11 / 2.07 |
| 7 | 0.2.83 | 1028.4 | 1044.6 | 0.98453 | 1.67 / 1.96 |
| 8 | 0.2.78 | 1025.7 | 1038.2 | 0.98804 | 1.61 / 1.11 |
| 9 | 0.2.83 | 1014.9 | 1042.8 | 0.97322 | 1.34 / 2.91 |
| 10 | 0.2.78 | 1032.2 | 1040.0 | 0.99251 | 3.34 / 1.3 |
| 11 | 0.2.83 | 1024.8 | 1036.6 | 0.98862 | 2.56 / 1.82 |
| 12 | 0.2.78 | 1023.5 | 1038.8 | 0.98532 | 1.52 / 1.87 |
| 13 | 0.2.83 | 1023.0 | 1030.0 | 0.99316 | 1.75 / 1.12 |
| 14 | 0.2.78 | 1016.1 | 1035.2 | 0.98157 | 1.41 / 1.82 |
| 15 | 0.2.83 | 1029.8 | 1036.3 | 0.99371 | 1.32 / 1.29 |
| 16 | 0.2.78 | 1021.6 | 1047.3 | 0.97542 | 1.56 / 1.37 |
| 17 | 0.2.83 | 1011.4 | 1045.0 | 0.96789 | 1.48 / 1.77 |
| 18 | 0.2.78 | 1020.1 | 1042.2 | 0.97874 | 1.25 / 1.36 |
| 19 | 0.2.83 | 1016.4 | 1042.8 | 0.97464 | 0.99 / 1.63 |
| 20 | 0.2.78 | 1011.8 | 1027.7 | 0.98448 | 1.34 / 1.31 |
