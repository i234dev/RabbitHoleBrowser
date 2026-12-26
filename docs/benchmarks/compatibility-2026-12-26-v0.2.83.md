# RabbitHole 0.2.83 compatibility checks, 26 December 2026

The checks ran on a laptop (Intel Core i7-12700H) under WSL2 x86-64 with Rust
1.101.0 and Cargo profile `ci` with the `jit` feature, each once with the
interpreter and once with the forced JIT (threshold zero); both modes gave the
same results. Two revisions were measured: `aad94685b`, an earlier candidate,
and `c6d60ba25`, the later one. The code of the JavaScript engine, the JIT, the
HTML parser, the URL code and WebAssembly is the same in both and in the
release. Checks that also use other parts of the engine ran on `c6d60ba25`.

| Check | Revision | Result | Conditions |
| --- | --- | ---: | --- |
| test262 | `aad94685b` | 46,405 / 46,410 | Corpus `2e58f87d8350ad51224617a041c6e041d52f8444`, eight workers, 7,268 skipped |
| html5lib | `c6d60ba25` | 1,945 / 1,945 | WPT `831baf28`, 1,939 parser cases and six with script execution |
| URL parsing, `urltestdata.json` | `aad94685b` | 899 / 899 | WPT `831baf28` |
| URL setters | `aad94685b` | 278 / 278 | WPT `831baf28` |
| Host names, `IdnaTestV2.json` | `aad94685b` | 2,668 / 2,675 | WPT `831baf28` |
| WebAssembly spec | `aad94685b` | 66,757 / 66,757 | Corpus `92a3d806c7d70f5b63f125e6155b8d76304509f1`, `spec_full` |
| Acid2 | `c6d60ba25` | 2 / 2 checks | |
| Acid3 | `c6d60ba25` | 100 / 100 | The numbered tests of WPT `831baf28` |

## test262

The last recorded run, on 30 November, passed 46,060 of 46,064 with 7,614
skipped. In this one 345 more tests pass and 346 fewer are skipped: they are
in `language/expressions`, `language/import`, `intl402/Locale` and
`built-ins/Iterator`.

Five tests fail. Four are the known ones, three on dates and time zone and one
in Annex B. The fifth is new in this record:
`staging/sm/String/string-upper-lower-mapping.js`. Rust 1.101.0 follows Unicode
18, which gives the letter U+0277 an upper case, U+A7DD; the corpus is older
and expects none. The same source built with Rust 1.99.1 passes that test and
gives 46,406, and no other outcome differs. The published desktop builds of
0.2.82 were made with 1.101.0 and give the same upper case, so this does not
change with 0.2.83. The Android app is built with Rust 1.99.1, so there the
letter has no upper case yet. The committed baseline file now records the test
as failing.

These are results on the listed corpora and machines. They do not show that a
page using these features works.
