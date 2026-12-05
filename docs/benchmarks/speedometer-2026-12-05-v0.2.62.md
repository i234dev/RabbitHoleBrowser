# Speedometer 3.1: RabbitHole 0.2.62 (5 December 2026)

Speedometer 3.1, corpus `1386415be8fe`, on a MacBook Air M5 on AC power.
All engines were built from source with the ARM64 `release` profile, frame
pointers and line tables, native JIT on, as the headless `shot` example.
Runs are interleaved in rotating order; the ratio of each pair is the base
geometric mean divided by the candidate's (above 1 means the candidate is
faster).

## Delivery result

Full suite, 20 workloads × 3 iterations per run, twelve rounds of two
engines.

| Base | Candidate | Geometric mean (median, ms) | Pair ratio, median [min..max] | Candidate faster |
| --- | --- | --- | --- | --- |
| 0.2.61 `d2763d62` | 0.2.62 integration `89f5b080` | 76.5 → 76.3 | **1.0028** [0.9988..1.0136] | 10 of 12 |

Per-workload medians ranged from 0.986 (TodoMVC-Svelte-Complex-DOM) and
0.993 (TodoMVC-Preact-Complex-DOM) to 1.024 (Editor-TipTap). `89f5b080` is
the measured integration revision; the delivered revision adds the release
preparation and a fix for code cached from another scripting agent, which
only runs when such code is called.

## Entering native code from interpreted callers

Loop-free functions shorter than a threshold run interpreted when called from
interpreted code, even when they are compiled. The threshold was measured on
0.2.61 (`d2763d62`) with `RABBITHOLE_JIT_ENTRY_MIN` against the default of 24
instructions, in two batches of eight rounds (8 in the first, the other
thresholds in the second):

| Threshold | Pair ratio, median [min..max] | Faster |
| --- | --- | --- |
| 0 | 1.0058 [1.0036..1.0187] | 8 of 8 |
| 4 | **1.0066** [1.0001..1.0094] | 8 of 8 |
| 8 | 1.0018 [1.0011..1.0050] | 8 of 8 |
| 16 | 1.0026 [0.9982..1.0048] | 7 of 8 |

A compilation threshold of 500 calls (default 1000) measured 0.9820 (0 of 8)
and 2000 calls 0.9976 (1 of 8).

On a Dell i7-12700H (x86-64, WSL2, CPU 14), the threshold of 4 measured
slower than 24 in 9 of 12 full-suite pairs, by about 1.5 % in median, so 0.2.62
uses 4 on AArch64 and keeps 24 on x86-64.

## Network and security branch

The `net-062` branch at `c75e3457` measured against 0.2.61, ten rounds:
0.9996 [0.9930..1.0096], 4 of 10 faster, geometric mean 76.5 → 76.3 ms.
