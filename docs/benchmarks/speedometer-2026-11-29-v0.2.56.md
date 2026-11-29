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
