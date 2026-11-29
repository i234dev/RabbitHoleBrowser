# Speedometer 3.1 on the 0.2.56 candidate

Measured on 29 November 2026 from 13:18 to 13:25 Europe/Madrid on the
TheOtherSide Dell, Intel Core i7-12700H, x86-64 Linux under WSL2. The headless
`shot` binaries used the same Rust 1.99.1 release profile, function alignment
flags and frame pointers. Both used the native JavaScript JIT with the default
threshold. Speedometer 3.1 corpus `1386415be8fe` ran over loopback HTTP on
logical CPU 8, at 1280 × 900 CSS px. The eight alternating pairs each ran the
20 workloads for three iterations.

| Label | Source | SHA-256 of `shot` |
|---|---|---|
| A, published 0.2.55 | `0789695f7dfef11b591d1f5ee9c84fc85a259e32` | `b4b4238c49e0f823c6ba4cd2a4bcc75e8a68a5b48433eaf37b4af1e2f66ff65e` |
| B, 0.2.56 candidate | `51dc6a1c75b0f5a2a216dfc1907924e79bf93201` | `0cbffefd99646f216bc2da74c2bf0d40b9484e78202dd254b4de702493f93744` |

| Pair | A geomean (ms) | B geomean (ms) | A score | B score | A/B geomean |
|---:|---:|---:|---:|---:|---:|
| 1 | 193.72 | 195.47 | 5.17 | 5.12 | 0.9910 |
| 2 | 193.38 | 194.59 | 5.18 | 5.14 | 0.9938 |
| 3 | 196.18 | 199.17 | 5.10 | 5.03 | 0.9850 |
| 4 | 192.78 | 195.84 | 5.19 | 5.11 | 0.9844 |
| 5 | 193.24 | 197.09 | 5.18 | 5.08 | 0.9805 |
| 6 | 194.83 | 194.67 | 5.14 | 5.14 | 1.0008 |
| 7 | 193.36 | 194.58 | 5.17 | 5.14 | 0.9937 |
| 8 | 193.36 | 194.51 | 5.18 | 5.14 | 0.9941 |

The candidate was faster in one of eight pairs. The median ratio was
**0.9924×** and the range was **0.9805–1.0008×**. All eight pairs are included.
The earlier integration `0cb6eb1a` measured **0.9593×** with eight slower pairs
against the same published source. The next snapshot `587d6856`, measured
under the same conditions from 12:52 to 12:58, recorded **0.9932×** with three
faster pairs and a range of **0.9696–1.0099×**.

Four-pair comparisons of six affected workloads isolated the change. Relative
to the integration after the DOM APIs merge (`f35322b0`), the tree immediately
before grid and writing modes (`6cae92bd`) measured 1.0021×. The tree after
that merge (`a18b458e`) measured 0.8951×. Skipping orthogonal sizing context
on box trees with no orthogonal flow recovered those workloads to 0.9961× in
the experimental build. The full-corpus table above measures the resulting
integration.

## Repetition with an identical-binary control

The same binaries and full corpus ran again from 13:57 to 14:07
Europe/Madrid, with browser conformance runs paused and all four guarded
build lanes locked. The preflight and the checks before and after each of
the 24 invocations recorded zero active compiler processes in WSL. Logical
CPU 9, the sibling of CPU 8 in the guest topology, was 0.20 % busy at the
median and 0.31 % at most during the invocations. The guest logs cover WSL
processes and guest CPU time.

`A` and `C` are separate invocations of the same published 0.2.55 binary.
`B` is the same 0.2.56 candidate. The order varies by round. The last column
compares the geometric mean of the two control timings with the candidate.

| Round | A (ms) | B (ms) | C (ms) | A/C | Combined controls / B |
|---:|---:|---:|---:|---:|---:|
| 1 | 194.01 | 201.56 | 207.72 | 0.93400 | 0.99597 |
| 2 | 213.29 | 218.37 | 201.65 | 1.05772 | 0.94971 |
| 3 | 203.64 | 235.85 | 228.16 | 0.89253 | 0.91394 |
| 4 | 197.02 | 196.44 | 195.54 | 1.00757 | 0.99918 |
| 5 | 195.57 | 196.96 | 194.99 | 1.00297 | 0.99147 |
| 6 | 195.87 | 197.93 | 194.80 | 1.00549 | 0.98689 |
| 7 | 194.49 | 194.84 | 194.39 | 1.00051 | 0.99795 |
| 8 | 194.21 | 196.14 | 194.95 | 0.99620 | 0.99204 |

Across all eight rounds the median combined ratio was **0.99176×**. The
two invocations of the identical 0.2.55 binary had a median ratio of
1.00174×. Their timings became more consistent in rounds 4–8, whose
median combined ratio was 0.99204×. The record includes all eight rounds.

## Cross-machine diagnostic

From 14:23 to 14:35 Europe/Madrid, the same binaries and corpus ran on
logical CPU 2 of a separate x86-64 Linux KVM guest (Intel Core i5-7500T).
Six rotating A/B/C rounds each exercised the full 20-workload corpus with
three iterations per invocation. Two invocations again used the identical
published binary. The median combined ratio on this guest was **1.00193×**,
with a range of 0.99618–1.01370×.

The guest reproduced a difference in specific phases. In
`TodoMVC-Preact-Complex-DOM/Adding100Items` the ratios were 0.9779× overall,
0.9982× for the synchronous part and 0.9761× for the phase that ends by
forcing layout with `getBoundingClientRect()`. The corresponding
layout-forcing phase was 0.9614× for `TodoMVC-WebComponents/Adding100Items`
and 0.9738× for `TodoMVC-Lit-Complex-DOM/CompletingAllItems`. These phases
include work performed between the interaction and the geometry read.

Two additional traced runs per version marked those phases and logged
the engine's incremental work. In the Preact phase both versions restyled
517 elements and made one layout pass. The median recorded time for layout
and display-list preparation was 5.544 ms for published and 5.776 ms for
the candidate. The Web Components phase restyled 818 elements and made
one layout pass in both versions. Median style time was 5.493 ms and
5.783 ms respectively. These runs used debug logging for attribution.
