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

## Follow-up after the Trusted Types correction

The Dell repeated the full corpus from 15:26:54 to 15:36:15 Europe/Madrid
using the same compiler, flags, 20 workloads, three iterations per
invocation and logical CPU 8. The four build lanes were locked and all
49 process checks recorded zero compilers in WSL. CPU 9 was 0.12 % busy
at most during the invocations. Each round included published `0789695f`
(A), candidate `ff1d27ce` (B) and an experimental cascade change that reuses
the containing shadow root when matching `::part()` (C). The order rotated.

| Round | A (ms) | B (ms) | C (ms) | A/B | A/C |
|---:|---:|---:|---:|---:|---:|
| 1 | 191.00 | 194.05 | 191.63 | 0.98428 | 0.99671 |
| 2 | 196.54 | 193.82 | 192.32 | 1.01403 | 1.02194 |
| 3 | 192.25 | 191.69 | 193.34 | 1.00292 | 0.99436 |
| 4 | 195.37 | 193.49 | 193.84 | 1.00972 | 1.00789 |
| 5 | 192.19 | 193.41 | 193.76 | 0.99369 | 0.99190 |
| 6 | 192.68 | 192.82 | 193.42 | 0.99927 | 0.99617 |
| 7 | 191.48 | 194.62 | 193.20 | 0.98387 | 0.99110 |
| 8 | 191.64 | 192.25 | 192.84 | 0.99683 | 0.99378 |

B recorded **0.99805×** versus published with three faster rounds. C
recorded **0.99527×** with two faster rounds. The exploratory `::part()`
change remains outside the candidate. Its median relative to B was
0.99819× overall and 1.01278× in Preact's `Adding100Items`, where B was
0.91653× relative to published. This comparison measures the effect of
the resulting binaries. It does not isolate a cause for the aggregate
difference from the earlier `51dc6a1c` run.

Candidate `shot` SHA-256 `8f9e87d252f4ce94bc4564049c542e6ce84161b8ad7efa753174e5c865efa7b8`.
Experimental `shot` SHA-256 `698f5d5f4670ff5194a5004fda08e6925605c68121213e20bc0cd64b0721237d`.
Experimental patch SHA-256 `cc30ebbf5e063b8d9ea13a2a624b67bf702fb96c7469c6105ff0c64045aeb2b1`.

### Identical-binary control on the updated candidate

From 15:36:39 to 15:45:57 Europe/Madrid the Dell repeated the eight
rounds. B was `ff1d27ce` again. A and C were two separate invocations of
the same published `0789695f` binary. All four lanes remained locked and
the checks recorded zero active compiler processes in WSL. Logical CPU 9
was at most 0.28 % busy during the invocations.

| Round | A (ms) | B (ms) | C (ms) | A/C | Combined controls / B |
|---:|---:|---:|---:|---:|---:|
| 1 | 192.90 | 193.14 | 191.73 | 1.00610 | 0.99572 |
| 2 | 190.94 | 192.47 | 192.67 | 0.99102 | 0.99653 |
| 3 | 192.77 | 193.69 | 192.24 | 1.00276 | 0.99388 |
| 4 | 191.55 | 192.30 | 196.66 | 0.97402 | 1.00930 |
| 5 | 192.65 | 193.41 | 192.27 | 1.00198 | 0.99509 |
| 6 | 193.88 | 193.99 | 192.01 | 1.00974 | 0.99460 |
| 7 | 193.10 | 193.94 | 193.53 | 0.99778 | 0.99678 |
| 8 | 192.28 | 193.01 | 190.98 | 1.00681 | 0.99284 |

The median ratio of the combined controls to B was **0.99541×**, with a
range of 0.99284–1.00930× and one faster candidate round. The identical
A and C runs had a median ratio of 1.00237× and a range of 0.97402–1.00974×.
Candidate B was slower than A in all eight rounds. The repeat still falls
below the performance acceptance criterion in the delivery guide.

### Focused repeat on the Linux VM

From 15:47:18 to 15:48:00 Europe/Madrid, the same `ff1d27ce` binary ran
Web Components, Preact and Lit in four rotating rounds of three iterations
on KVM logical CPU 2. The three
variants were published `0789695f`, current `ff1d27ce` and the earlier
candidate `51dc6a1c`. This focused run measures those three workloads.
Relative to published, the current candidate recorded 0.98963× overall,
0.94705× in the asynchronous Web Components `Adding100Items` phase and
0.97337× in the asynchronous Lit `CompletingAllItems` phase. The candidate
was slower in all four rounds of both phases. Preact `Adding100Items`
measured 0.99904× in this VM replay, with two faster rounds.

## Apple Silicon JIT on the MacBook Air M5

From 16:49:46 to 16:54:53 Europe/Madrid on 29 November 2026, an Apple M5
MacBook Air (Mac17,3, macOS 27.2.1) ran the same full Speedometer 3.1 corpus
`1386415be8fe`, 20 workloads and three iterations per invocation. Both
ARM64 headless `shot` binaries used Rust 1.99.1, the Cargo `release`
profile and loopback HTTP at 1280 × 900. The machine was on AC power. The
build lock was held throughout and all 55 compiler-process checks returned
zero. The first run of each configuration was used for warm-up. The eight
measured rounds rotated the execution order.

A is the published `0789695f` with its interpreter. B and C are the same
candidate binary from `c46d8a7b`, with the interpreter and native JIT
respectively. The benchmark used the normal JIT hotness threshold. A
separate release CLI smoke test with the threshold forced to zero returned
the expected sum and reported 1,584 entries into native code.

| Round | A (ms) | B (ms) | C (ms) | A/C | B/C |
|---:|---:|---:|---:|---:|---:|
| 1 | 83.022 | 83.197 | 77.715 | 1.06829 | 1.07054 |
| 2 | 83.690 | 83.115 | 77.805 | 1.07564 | 1.06825 |
| 3 | 83.150 | 83.203 | 77.712 | 1.06998 | 1.07066 |
| 4 | 83.023 | 83.404 | 77.827 | 1.06676 | 1.07166 |
| 5 | 83.093 | 83.210 | 78.479 | 1.05879 | 1.06028 |
| 6 | 83.705 | 82.937 | 77.647 | 1.07802 | 1.06813 |
| 7 | 83.495 | 83.286 | 77.875 | 1.07217 | 1.06948 |
| 8 | 82.926 | 83.191 | 77.748 | 1.06660 | 1.07001 |

The candidate with JIT measured **1.06913× versus 0.2.55** and
**1.06975× versus the candidate interpreter**, with eight faster rounds
in each comparison. The interpreter-only comparison between versions was
0.99898×. The largest JIT gains included React Redux (1.26029×), the
performance dashboard (1.23050×) and React Complex DOM (1.21200×).
Preact Complex DOM measured 0.95663× with JIT versus the same candidate's
interpreter. These results describe the native ARM64 macOS run.

Published `shot` SHA-256 `3dabd7b90836431c29b32b8ac9e1ab0e0043d5cfea7c24662a41a7d831c26cfe`.
Candidate `shot` SHA-256 `65b134c028734a4dc204403f9b01754d1c0b98d6d1eec81f36a969415c82c915`.
Candidate CLI SHA-256 `3c2383ce3d7b1aa02a37b2a07087702f1732bdf3d59b79f9dcea712b5caab362`.

## Focused Dell comparison of CSS invalidation changes

On 29 November 2026, 18:18–18:20 Europe/Madrid, the Dell ran six rotating
rounds on CPU 8 with Rust 1.99.1, the aligned `release` profile and the
default JIT. It used the same Speedometer 3.1 corpus and three iterations
per invocation on four workloads (JavaScript ES5, JavaScript ES6 Webpack
Complex DOM, Web Components and Lit Complex DOM). Two invocations per
round used the identical `215ce860` `shot` built before the
smooth-interaction merge. The intermediate trees each combine that CSS
parent with a prefix of the smooth-interaction branch. Combining the full
branch produces the tree of merge `1483592c`. All 77 compiler checks
recorded zero in WSL.

| Added changes on the CSS parent | Four workloads | Web Components | Web Components `Adding100Items/Async` |
|---|---:|---:|---:|
| Subject-based invalidation through `90dcd225` | 0.98568× | 0.95264× | 0.96584× |
| Through rendering observers `4a386e60` | 0.99043× | 0.97601× | 0.96920× |
| Through attribute and `:has()` invalidation `e4aac968` | 0.99301× | 0.96615× | 0.95437× |
| Full merge `1483592c` | 1.00059× | 0.97701× | 0.96713× |

Ratios use the geometric mean of the two reference timings in each round.
The first prefix was slower in all six Web Components runs. The full
merge recovered part of that workload's cost. Its four-workload median
was close to parity. These are focused results on intermediate trees.

From 18:25:49 to 18:26:56, the same workloads and conditions tested a
single-file experiment on candidate `24c72aa6`. The change reused the
scoped invalidation stack and walked the existing sibling links in reverse
order instead of allocating a child list at each traversal step. It
measured 1.01838× in the Web Components async phase (five of six faster
rounds), 0.97285× in the Lit async phase and 0.99845× overall versus the
unchanged candidate. The experiment remains outside the release candidate.

### Instrumented style passes

From 18:37 to 18:38 Europe/Madrid, the Dell compared instrumented builds of
published `0789695f` and candidate `8364767a`, with the same corpus, aligned
`release` builds, default JIT and fixed CPU 8. Four alternating pairs ran
JavaScript ES5, JavaScript ES6 Webpack Complex DOM, Web Components, Lit
Complex DOM and Preact Complex DOM with three iterations per invocation.
The build locks were held during the run. Browser console markers bracketed
the measured phases. The tracing data describe engine costs within a phase.

| Asynchronous phase | Mutations, both | Restyled elements, both | Invalidation 0.2.55 → candidate | Style tree walk 0.2.55 → candidate |
|---|---:|---:|---:|---:|
| Web Components `Adding100Items` | 1,904 | 818 | 0.455 → 0.609 ms | 1.565 → 1.615 ms |
| Lit `CompletingAllItems` | 208 | 713 | 0.128 → 0.155 ms | 1.653 → 1.610 ms |
| Preact `Adding100Items` | 202 | 517 | 0.035 → 0.045 ms | 1.458 → 1.495 ms |

The candidate queued a median 201 roots for subject-based selector checks
in the Web Components phase. Scanning those scopes took 0.108 ms within
the 0.609 ms invalidation interval. Lit and Preact queued a median of zero
such roots in these phases. The measurements identify a source of added
cost in one workload.

An isolated experiment skipped a selector scope when its subtree was already
marked for full recomputation. The incremental suite passed all 35 tests,
including a batch insertion and a move involving slotted children. In six
focused rounds it measured 1.00136× overall versus the unchanged
`24c72aa6` candidate, 1.03425× in the Lit async phase and 0.99271× in
the Web Components async phase. The subsequent eight-pair full-corpus run
from 18:45:20 to 18:51:35 measured 0.99370× versus published `0789695f`,
with eight slower pairs. The 33 process checks in that run recorded zero
active compilers. The experiment remains outside the candidate.

A second experiment marked inserted subtrees before processing the mutation
log so overlapping selector checks could be skipped when they were queued.
All 35 incremental tests passed. On the same five selected workloads from
18:55:39 to 18:56:56, six rotating rounds gave 1.00226× overall versus the
unchanged candidate, with three faster rounds. Web Components async gave
1.00487× and Preact async gave 0.96960×. The experiment remains outside the
candidate.

### Sharing structural subject features between scopes

A separate experiment reused one set of structural subject features across
all affected scopes while preserving the local features from other
dependencies. The 35 incremental tests passed, including a batch that
combines structural and class changes on a shadow host with slotted
children. In six rotating Dell rounds on the five focused Speedometer
workloads from 19:09:36 to 19:10:53, it recorded 0.99477× overall against the unchanged `24c72aa6`
candidate, with two faster rounds. The Web Components and Lit async
phases recorded 0.99111× and 0.97321× respectively.

The subsequent full-corpus run (19:10:53–19:17:10 Europe/Madrid, same Dell,
CPU 8, aligned `release`, default JIT, three iterations per invocation)
recorded **0.98880×** versus published `0789695f`, with eight slower pairs.
All 33 compiler-process checks returned zero in WSL. The experimental
runner SHA-256 is `f16ba9c2ebec4cb64b9f560ac25879b002d3b7a6bcfaf001c55502e5dded0235`.
The change remains outside the candidate.

### Direct comparison with 0.2.54 and 0.2.55

From 19:32:35 to 19:46:12 Europe/Madrid on 29 November 2026, the
Dell ran the full Speedometer 3.1 corpus `1386415be8fe` with 20 workloads
and three iterations per invocation. All three x86-64 `shot` binaries used
Rust 1.99.1, aligned `release` builds, native JIT at its default threshold,
loopback HTTP at 1280 × 900 and logical CPU 8 under WSL2. All four guarded
build lanes remained locked. The 71 process checks found zero active
compilers in WSL, and the sibling CPU 9 was at most 0.91 % busy during
the invocations.

Each version ran once to warm up. Eight measured rounds rotated the order
of the three versions and a second invocation of the identical 0.2.55
binary. The comparisons involving 0.2.55 use the geometric mean of its
two invocation times within each round. Ratios above 1 favor the version
listed first.

| Comparison | Median ratio | Range | Faster rounds |
|---|---:|---:|---:|
| Published 0.2.55 / published 0.2.54 | 1.001559× | 0.983121–1.014400× | 4 of 8 |
| Candidate 0.2.56 / published 0.2.55 | 0.995808× | 0.979494–1.012722× | 4 of 8 |
| Candidate 0.2.56 / published 0.2.54 | 0.997443× | 0.983474–1.009780× | 3 of 8 |
| 0.2.55 repeated / same 0.2.55 binary | 1.000802× | 0.980270–1.033990× | 4 of 8 |

The direct 0.2.56 comparison with 0.2.54 had a median deficit of 0.26 %.
The difference is small relative to the spread between invocations of the
same 0.2.55 binary. The 0.2.56 median deficit against 0.2.55 was 0.42 %,
close to the 0.46 % from the earlier identical-binary control.

| Version | Source revision | `shot` SHA-256 |
|---|---|---|
| Published 0.2.54 | `fe5be15a000f1b5573aa2fab91d4255b6336ad0d` | `252cd2638da933f5c150f6945888d0db495dbb356b5a6bec0e1abc631b9e5b8b` |
| Published 0.2.55 | `0789695f7dfef11b591d1f5ee9c84fc85a259e32` | `b4b4238c49e0f823c6ba4cd2a4bcc75e8a68a5b48433eaf37b4af1e2f66ff65e` |
| Candidate 0.2.56 | `24c72aa635fda00e53d3c2ea05c72a8a169c9abe` | `25d143ff92e346d53d11cfc22b6632417062e403f94c35cf7ab0514b997af971` |

## Focused optimization experiments

From 20:04:23 to 20:08:08 Europe/Madrid on 29 November 2026, eight rotating
Dell rounds compared three isolated changes with the unchanged candidate.
The aligned `release` builds used native JIT, logical CPU 8 and three
iterations per invocation. The eight Speedometer 3.1 workloads from corpus
`1386415be8fe` were JavaScript ES5, JavaScript ES6 Webpack Complex DOM,
React Complex DOM, Svelte Complex DOM, Web Components, Lit Complex DOM,
Preact Complex DOM and Vue. After one warm-up per binary, all eight
measured rounds were included. All 73 process checks found zero active
compilers in WSL.

| Change | Revision | Median ratio vs. unchanged | Faster rounds |
|---|---|---:|---:|
| Borrow child-list data during DOM notifications | `e2478ccb` | 0.98463× | 2 of 8 |
| Reuse two buffers for inline text layout | `61635d39` | 0.97354× | 2 of 8 |
| Reuse parent state during style invalidation | `1b5bc607` | 0.98623× | 0 of 8 |

A fresh aligned build of the unchanged source from `0afa67b0` produced
the same executable `.text` section as the reference `24c72aa6` build.
Its `.text` SHA-256 was `5b2d67828d4b005b82d3c613805a8998a74faca1c1930b77197dd2a19710e483`.
These three changes remain outside the candidate.

### Phase CPU samples

From 20:08:11 to 20:09:15, the same Dell sampled `task-clock:u` on CPU 8
at 1,999 Hz during two rotating runs each of `0789695f` and `24c72aa6`.
Each run used 12 iterations across six focused workloads. JavaScript console
markers bracketed the synchronous and asynchronous phases. The sample
estimates below average 24 intervals per version and give sampled user CPU
time per interval. They locate work to investigate. The counts at this
sampling frequency have limited precision for individual symbols.

| Asynchronous phase | Published CPU (ms) | Candidate CPU (ms) | Sampled work to investigate |
|---|---:|---:|---|
| JavaScript ES5 `DeletingAllItems` | 0.980 | 1.126 | Style invalidation and layout damage |
| React Complex DOM `DeletingAllItems` | 4.877 | 5.065 | Visited-link rescans and deferred paint |
| Web Components `Adding100Items` | 5.815 | 6.232 | Hashing internal numeric node IDs |

### Experiments after phase sampling

The Dell repeated the eight-workload comparison from 20:19:20 to 20:23:06.
The build lanes remained locked, JIT was enabled and all 73 process checks
found zero active compilers. The sibling CPU was at most 0.323 % busy.

| Change | Revision | Median ratio vs. unchanged | Faster rounds |
|---|---|---:|---:|
| Avoid redundant deferred-paint clip copies | `2e7492de` | 0.97921× | 2 of 8 |
| Reuse event-handler lookup keys | `e5144eca` | 0.98796× | 1 of 8 |
| Avoid scanning removed subtrees for visited links | `56654f06` | 1.00359× | 5 of 8 |

The visited-link experiment scored 1.01231× in the JavaScript ES5 delete
async phase and 1.01143× in the React Complex DOM delete async phase.
These focused comparisons recorded five and four faster rounds respectively.

### Shadow tree traversal and later experiments

The same eight workloads ran on Dell CPU 8 from 20:31:29 to 20:35:16.
All three trials and the reference used aligned `release` builds, native
JIT, three iterations per invocation and eight rotating rounds after
warm-up. All 73 process checks found zero active compilers in WSL.

| Change | Revision | Median ratio vs. unchanged | Faster rounds |
|---|---|---:|---:|
| Use fast hashing for temporary style invalidation NodeId maps | `dc369038` | 1.00000× | 4 of 8 |
| Reuse shadow relationships and traverse existing sibling links | `4a60f3d4` | 1.00477× | 6 of 8 |
| Skip child translation for a zero layout delta | `c74c2a6c` | 0.99438× | 3 of 8 |

The shadow traversal change scored 1.03391× in the Web Components add
async phase and 1.01480× in the React Complex DOM delete async phase.
It was faster in six of eight rounds for each phase. Its 15 DOM unit
tests passed, including the slot and traversal-order checks.

Four more trials ran on the same Dell and eight workloads from 20:43:36
to 20:49:21. The five binaries rotated through ten measured rounds after
warm-up. All 111 compiler checks returned zero in WSL.

| Change | Revision | Median ratio vs. unchanged | Faster rounds |
|---|---|---:|---:|
| Simplify property lookup on small JavaScript shapes | `e2a8ba4e` | 0.99499× | 2 of 10 |
| Skip detached boxes when indexing layout reuse | `98712883` | 0.99200× | 3 of 10 |
| Avoid dirtying frames during reads or clean global writes | `2bf88cc3` | 0.99011× | 4 of 10 |
| Reuse the first style flush during restyle and layout | `09fe0c0c` | 0.99615× | 4 of 10 |

### Full-corpus cross-machine checks

From 20:24:43 to 20:44:01, a Linux KVM guest on an Intel Core i5-7500T
compared published `0789695f`, unchanged `24c72aa6` and the visited-link
experiment `56654f06` on logical CPU 2. The eight rotating measured rounds
used all 20 workloads and three iterations per invocation with native JIT.
All 55 process checks found zero active compilers in the guest. The
visited-link change scored 0.99358× versus the unchanged candidate with
three faster rounds, and 0.99893× versus published with four faster rounds.

From 20:40:58 to 20:45:53, the MacBook Air M5 ran the published interpreter
(`0789695f`), the unchanged native JIT candidate (`c46d8a7b`) and the native
JIT candidate with both visited-link and shadow traversal changes
(`792259a7`). All ran the 20 workloads of corpus `1386415be8fe` for eight
rotating measured rounds and three iterations per invocation. The Mac
was on AC power. All 55 compiler checks returned zero, and macOS recorded
no thermal warnings. The combined candidate scored 0.99968× versus the
unchanged candidate with three faster rounds, and 1.07159× versus
published with eight faster rounds. The combined candidate passed all
35 incremental checks on the Mac.

The combined Apple Silicon `shot` SHA-256 was
`32cb24d9ff966204be371d830e18f86711b1c125cf6b08c37b5836d464742eea`.

The Mac also ran the shadow traversal change by itself (`35e7b5ed`)
from 20:57:17 to 21:02:18 with the same corpus, versions, and native JIT
conditions. It scored 0.99619× versus the unchanged candidate and
1.06927× versus published. All 55 process checks recorded zero active
compilers, and all 34 incremental checks passed. The shadow-only Apple
Silicon `shot` SHA-256 was
`cc87e52c4fd23707e8923057d5699ee786e54f230590083578f12198362e2378`.

### Full-corpus Dell comparison of the two finalists

On 29 November 2026 from 20:53:46 to 21:08:02 Europe/Madrid, the Dell
compared the published 0.2.55, unchanged 0.2.56, shadow traversal alone and
shadow traversal with the visited-link change. The eight rotating rounds
used the full Speedometer 3.1 corpus `1386415be8fe`, with three iterations
per invocation, logical CPU 8 under WSL2, Rust 1.99.1 aligned `release`
builds and native JIT. Each binary ran once to warm up. All four guarded
build lanes remained locked. All 73 process checks recorded zero active
compilers in WSL, and CPU 9 was busy at most 0.084 % during the invocations.

| Comparison | Median ratio | Range | Faster rounds |
|---|---:|---:|---:|
| Unchanged 0.2.56 / published 0.2.55 | 0.997252× | 0.982890–1.017593× | 3 of 8 |
| Shadow only / unchanged 0.2.56 | 1.001642× | 0.993142–1.012044× | 5 of 8 |
| Shadow only / published 0.2.55 | 0.993316× | 0.986961–1.026368× | 2 of 8 |
| Combined / unchanged 0.2.56 | 1.001795× | 0.977082–1.015185× | 5 of 8 |
| Combined / published 0.2.55 | 0.996890× | 0.978377–1.024271× | 3 of 8 |

The combined change measured 1.10266× in the JavaScript ES5 delete async
phase and 1.01012× in the React Complex DOM delete async phase versus
unchanged, with six and five faster rounds respectively. The Web
Components add async phase measured 0.98262× with the combined change
and 1.01231× with shadow traversal alone. The whole-corpus differences
were small compared with the spread between individual rounds.

The integration includes the combined change. Its Dell validation passed
35 incremental, 27 frame and five background-resource tests. The 0.2.55
and unchanged 0.2.56 runner hashes are listed in the direct three-version
comparison above. The finalist builds used the following sources.

| Build | Source revision | `shot` SHA-256 |
|---|---|---|
| Shadow only | `4a60f3d4fa13e83cfee31a8ea02a45049b3d3e81` | `afb26913480513b92e5022f4e531424f00a8c1387842e98cbf4c39f05380c606` |
| Combined | `792259a71236627d77e977cccc51cea7590a67e7` | `6414688dade87f351baa103c41a8d11ae08ecec5da676a27f760b5a00d75bc4e` |
