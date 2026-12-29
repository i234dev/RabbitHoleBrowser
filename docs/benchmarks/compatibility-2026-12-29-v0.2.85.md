# RabbitHole 0.2.85 compatibility checks, 29 December 2026

The checks of the first table ran on a laptop (Intel Core i7-12700H) under WSL2
x86-64 with Rust 1.101.0 and Cargo profile `ci` with the `jit` feature, each
once with the interpreter and once with the forced JIT (threshold zero); both
modes gave the same results. All of them ran on the 0.2.85 candidate
`378d5254`.

The release differs from `378d5254` in how the caret of a field inside a frame
is painted, in two details of CSS (an imported sheet that does not load keeps
its layer, and `cursor` takes images inside `light-dark()`), in what a worker
keeps after a task that makes many objects, in that a `Request` can again be the
second argument of `fetch()` and `new Request()`, in the order in which free
memory is used again, in its notes, and in tests. These checks were not run
again for it.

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
[0.2.84 record](compatibility-2026-12-28-v0.2.84.md). In test262 the same five
tests fail: three on dates and time zone, one in Annex B, and
`staging/sm/String/string-upper-lower-mapping.js`, where the corpus is older
than the Unicode version of the compiler's library. The
[0.2.83 record](compatibility-2026-12-26-v0.2.83.md) explains them.

These are results on the listed corpora and machines. They do not show that a
page using these features works.

The Khronos WebGL suite was not run for this version. Its last results are in
the [0.2.84 record](compatibility-2026-12-28-v0.2.84.md#webgl-khronos-conformance-suite).
