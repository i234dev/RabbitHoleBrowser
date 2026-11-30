# RabbitHole 0.2.57 on the Dell

## DOM selector cache

On 30 November 2026, Europe/Madrid, a loopback HTML fixture compared
`93554d53` with `a5be0de0` on a Dell i7-12700H under WSL2 x86-64. Both
builds used the aligned `release` profile and native JIT. The fixture
repeated queries for three selectors and separately queried 960 distinct
selectors. Each pair checked scopes, DOM mutations and `SyntaxError` for
invalid selectors. Ten pairs ran for each fixture configuration.

| Fixture | Before | Cache | Median paired ratio | Faster pairs |
| --- | ---: | ---: | ---: | ---: |
| Repeated queries, reused strings | 13.683 ms | 2.682 ms | 5.098× | 10/10 |
| 960 distinct selectors, reused strings | 1.250 ms | 1.240 ms | 1.013× | 7/10 |
| Repeated queries, freshly allocated strings | 13.847 ms | 2.689 ms | 5.151× | 10/10 |
| 960 distinct selectors, freshly allocated strings | 1.355 ms | 1.386 ms | 0.982× | 2/10 |

The last fixture added around 33 ns per query. The selection tests use
individual fixture timings.

## Full Speedometer 3.1

The Dell run lasted from 00:06:05 to 00:19:57 on 30 November 2026,
Europe/Madrid. The corpus was `1386415be8fef2f6b6bbdbe1828872471c5d802a`,
with all 1,118 files checked before and after the run. The aligned headless
release runners used native JIT, three iterations per invocation across
all 20 workloads, and guest CPU 8. The four arms rotated in eight measured
rounds after one warm-up round. The 73 boundary checks and 847 periodic
checks recorded zero WSL compiler processes. Guest CPU 9, the sibling of
CPU 8, was at most 0.042% busy during the invocations.

| Round | 0.2.55 (ms) | 0.2.56 (ms) | 0.2.57 candidate (ms) | 0.2.56 repeat (ms) |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 182.747 | 182.319 | 185.734 | 181.837 |
| 2 | 182.021 | 185.448 | 183.342 | 184.161 |
| 3 | 183.623 | 181.060 | 183.802 | 183.099 |
| 4 | 181.279 | 182.465 | 182.083 | 182.619 |
| 5 | 182.069 | 181.828 | 184.635 | 182.115 |
| 6 | 179.900 | 182.917 | 183.623 | 182.505 |
| 7 | 182.681 | 182.615 | 182.489 | 182.810 |
| 8 | 181.696 | 182.353 | 181.476 | 182.051 |

Ratios divide the reference time by the tested time. The pooled 0.2.56
reference is the geometric mean of both 0.2.56 timings in each round.

| Comparison | Median | Range | Faster rounds |
| --- | ---: | ---: | ---: |
| 0.2.57 candidate vs pooled 0.2.56 | 0.998129× | 0.980315–1.007971× | 4/8 |
| 0.2.57 candidate vs 0.2.55 | 0.994190× | 0.979725–1.001212× | 2/8 |
| 0.2.56 repeat vs the identical 0.2.56 binary | 1.000408× | 0.988864–1.006988× | 4/8 |

The 0.19% median difference from 0.2.56 falls within the observed
same-binary variation. The measured median remained 0.58% below 0.2.55.

| Runner | Source revision | SHA-256 |
| --- | --- | --- |
| 0.2.55 | `0789695f7dfef11b591d1f5ee9c84fc85a259e32` | `b4b4238c49e0f823c6ba4cd2a4bcc75e8a68a5b48433eaf37b4af1e2f66ff65e` |
| 0.2.56 and repeat | `6d4173d9300baf799f4c12460f7ce698547edf47` | `a6cf1f36e580153c82450f3959fc906502cf91b0a11212df5dbb553dfeee2b81` |
| 0.2.57 candidate | `a5be0de0afbdff037b01b63770a36c4ea51290dc` | `d9cc72f70cfefed3063b68e659caffabfb978789fa116c6365aa226751cf962c` |

The measurement predates the correction to the selector regression test
at `5ab2d9b4` and the release documentation changes.
