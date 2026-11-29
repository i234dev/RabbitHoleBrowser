# JavaScript, WebAssembly and HTML conformance on the 0.2.56 candidate

Measured on 29 November 2026 (Europe/Madrid) on
TheOtherSide (Intel Core i7-12700H, x86-64 Linux under WSL2), with the Cargo
`ci` profile and locked dependencies. The measured source was
`51dc6a1c75b0f5a2a216dfc1907924e79bf93201`, with Rust 1.99.1.

| Suite | Corpus revision | Result | Conditions |
|---|---|---:|---|
| test262 | `2e58f87d8350ad51224617a041c6e041d52f8444` | 46,060 / 46,064 | 8 workers on CPUs 0–7, `TZ=Europe/Madrid`, first with JIT off and then with JIT on and threshold 0 |
| WebAssembly spec testsuite | `92a3d806c7d70f5b63f125e6155b8d76304509f1` | 66,757 / 66,757 | Full `spec_full` target with the pinned suite, including the core and proposal groups |
| html5lib tree construction in WPT | `831baf28d226911e47b2454d69e0c9e7348dd4d1` | 1,945 / 1,945 | 1,939 direct parser cases and 6 script-enabled cases through the browser engine |
| WHATWG URL in WPT | `831baf28d226911e47b2454d69e0c9e7348dd4d1` | 899 / 899 parser cases and 278 / 278 setters | `wpt_url` integration test, same machine and profile |
| Acid3 numbered tests in WPT | `831baf28d226911e47b2454d69e0c9e7348dd4d1` | 100 / 100 | `rh-wpt` testharness over isolated loopback HTTP at 13:39 Europe/Madrid |

The workspace's default test targets gave 2,460 passed, zero failed and 14
ignored with identical per-test outcomes in interpreter and forced JIT modes
under `RH_GC_STRESS=inc`. Both modes passed the Acid2 pixel comparisons against
the reference page and the face PNG committed in RabbitHole.

The test262 per-file results were identical in both modes, with zero changes
against `crates/js/tests/test262_baseline.txt`. 7,614 of 53,678 files were
skipped. All 1,200 eligible `intl402` cases passed, with 2,194 skipped in that
group. The four baseline failures are the Annex B `arguments` binding fixture
and three `Date.prototype.toISOString` fixtures.

An additional Ubuntu CI comparison used build `3829c6fc` and published
`0789695f` on the same test262 corpus. Both reported 46,059 / 46,064, with the
same additional failure in `staging/sm/String/string-upper-lower-mapping.js`.
The Dell run above uses its own Rust toolchain and records the full per-file
baseline comparison there.

The Ubuntu CI runner from `3829c6fc` also compared the interpreter with
the JIT on 100,000 generated programs using `jitdiff --fuzz 100000 --seed 1`.
It reported zero differences, including the 9,921 programs that ended with
an uncaught exception.

## Workspace CI after the Trusted Types follow-up

On 29 November 2026 the validation workflow for `ff1d27ce` passed on all
three platforms. Each platform reported zero failures, 14 ignored tests
and identical per-test results with JIT off and forced on under incremental
GC stress. The CI workflow retained the release executables and their
validation logs. [CI run 46272405278](https://github.com/i234dev/RabbitHoleBrowser/actions/runs/46272405278)

| Platform | Tests passed in each mode | Browser executable SHA-256 |
|---|---:|---|
| Linux x86-64 | 2,461 | `ddabb24bc885364c54d0ffa3c657914ec9655e44137b743783c4bef9da1ccb15` |
| macOS arm64 | 2,456 | `811af4f9a8f2d83bb8983ca39d81ae8c62343674c9b9fa90e9639a36cacb50cb` |
| Windows x86-64 | 2,470 | `8f99b8a85494bd04d51856dc375a6678116d1f1d8dade01241a9562158fa4749` |

All seven CI archive digests matched the workflow metadata. The downloaded
Linux executable reported 0.2.56 through `--version` and `about:home`. The
Windows executable's import table showed zero separate C runtime imports.

## Release preparation repeat

On 29 November 2026, revision `35e603785f6716dc1d4d3e24808f6804ab75b12a`
repeated the pinned test262, WebAssembly and HTML suites on the Dell with
Rust 1.99.1 and the Cargo `ci` profile. The test262 interpreter and
forced-JIT runs reported 46,060 of 46,064 eligible cases, with 7,614
skipped and zero changes against the recorded baseline in either mode.
The full WebAssembly spec suite passed 66,757 of 66,757. HTML tree
construction passed 1,939 of 1,939 parser cases and six of six scripted
cases.
