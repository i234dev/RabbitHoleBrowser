# RabbitHole 0.2.84 compatibility checks, 28 December 2026

The checks of the first table ran on a laptop (Intel Core i7-12700H) under WSL2
x86-64 with Rust 1.101.0 and Cargo profile `ci` with the `jit` feature, each
once with the interpreter and once with the forced JIT (threshold zero); both
modes gave the same results. All of them ran on the 0.2.84 candidate
`c1e9cde1`.

The release has the product code of `7783a0eb`. It differs from `c1e9cde1` in
how a tab in the background on Android gives its free memory back, in what the
app does when Android takes its window away, with a check of the size of a
canvas, and in tests. Only the WebGL suite at the end was measured on the code
of the release.

| Check | Result | Conditions |
| --- | ---: | --- |
| test262 | 46,405 / 46,410 | Corpus `2e58f87d8350ad51224617a041c6e041d52f8444`, eight workers, 7,268 skipped |
| html5lib | 1,945 / 1,945 | WPT `831baf28`, 1,939 parser cases and six with script execution |
| URL parsing, `urltestdata.json` | 899 / 899 | WPT `831baf28` |
| URL setters | 278 / 278 | WPT `831baf28` |
| Host names, `IdnaTestV2.json` | 2,668 / 2,675 | WPT `831baf28` |
| WebAssembly spec | 66,757 / 66,757 | Corpus `92a3d806c7d70f5b63f125e6155b8d76304509f1`, `spec_full` |
| Acid2 | 2 / 2 checks | |
| Acid3 | 100 / 100 | The numbered tests of WPT `831baf28` |

Every count is the one of the
[0.2.83 record](compatibility-2026-12-26-v0.2.83.md). In test262 the same five
tests fail: three on dates and time zone, one in Annex B, and
`staging/sm/String/string-upper-lower-mapping.js`, where the corpus is older
than the Unicode version of the compiler's library. That record explains them.

These are results on the listed corpora and machines. They do not show that a
page using these features works.

## WebGL: Khronos conformance suite

KhronosGroup/WebGL `39443210` (5 November 2026), conformance version 2.0.0 (the
`conformance` pages run in a WebGL 2 context), `deqp` excluded, 1,891 pages, on a
MacBook Air M5 with nothing else running, 28 and 29 December 2026. A release
build of the code of `7783a0eb` and the published 0.2.83, in agent mode with
images enabled, 30 s per page, eight pages in parallel. The pages that did not
finish or gave another result in the two versions were run again in both, three
at a time, and those that still differed one at a time; those results replace
the first ones.

A video starts only after a press of the user, a rule newer than the
[0.2.61 record](compatibility-2026-12-03-v0.2.61.md#webgl-khronos-conformance-suite),
and the suite presses nothing. So there are two results. The first one is with
that rule, as users have it: the pages that need a video stop there. For the
second one the pages that had not finished ran again with videos allowed to
start (`RH_AUTOPLAY=1`), which is the condition to compare with 0.2.61.

| | 0.2.83 | 0.2.84 | 0.2.83, videos allowed | 0.2.84, videos allowed | 0.2.61 |
| --- | ---: | ---: | ---: | ---: | ---: |
| `conformance` subtests passing | 81,321 / 81,489 | 81,299 / 81,465 | 83,059 / 83,236 | 83,033 / 83,208 | 80,708 / 80,881 |
| `conformance2` subtests passing | 251,562 / 251,724 | 251,601 / 251,757 | 267,033 / 267,128 | 267,575 / 267,666 | 256,925 / 257,004 |
| Pages without failures (of 1,891) | 1,637 | 1,641 | 1,791 | 1,795 | 1,696 |
| Pages not finishing in 30 s | 165 | 165 | 9 | 9 | 97 |

The same pages do not finish in 0.2.83 and 0.2.84, in both conditions. Four
pages lose their failures: `struct-nesting-exceeds-maximum`,
`tex-sub-image-2d`, `blitframebuffer-multisampled-readbuffer` and
`texture-npot`. `oes-texture-float-linear` ends earlier, as the page allows when
a float texture gets no mipmaps: 65 checks instead of 97, all passing in both.
`uninitialized-test-2` runs out of memory in both versions, at a point that
changes from run to run; with it 0.2.84 has 15 failures and 0.2.83 has 13 or 14.
