# RabbitHole 0.2.86 compatibility checks, 31 December 2026

These checks ran on a laptop (Intel Core i7-12700H) under WSL2 x86-64 with Rust
1.101.0 and Cargo profile `ci` with the `jit` feature, each once with the
interpreter and once with the forced JIT (threshold zero); both modes gave the
same results. All of them ran on the 0.2.86 candidate `d2d2ae4b`.

the release adds one change to d2d2ae4b: a cheaper watch of the lists of children (548d16ea)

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

The counts of the version before are in the
[0.2.85 record](compatibility-2026-12-29-v0.2.85.md). The five tests of test262
that fail are explained in the [0.2.83 record](compatibility-2026-12-26-v0.2.83.md).

These are results on the listed corpora and machines. They do not show that a
page using these features works.

The Khronos WebGL suite was not run for this version. Its last results are in
the [0.2.84 record](compatibility-2026-12-28-v0.2.84.md#webgl-khronos-conformance-suite).
