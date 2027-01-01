# RabbitHole 0.2.87 compatibility checks, 1 January 2027

These checks ran on a laptop (Intel Core i7-12700H) under WSL2 x86-64 with Rust
1.101.0 and Cargo profile `ci` with the `jit` feature, each once with the
interpreter and once with the forced JIT (threshold zero); both modes gave the
same results. All of them ran on the 0.2.87 candidate `4c13f484`.

The release adds only documents and figures to that revision.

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
[0.2.86 record](compatibility-2026-12-31-v0.2.86.md). The five tests of test262
that fail are explained in the [0.2.83 record](compatibility-2026-12-26-v0.2.83.md).

These are results on the listed corpora and machines. They do not show that a
page using these features works.

The Khronos WebGL suite was not run for this version. Its last results are in
the [0.2.84 record](compatibility-2026-12-28-v0.2.84.md#webgl-khronos-conformance-suite).

## A test that failed once on Windows

`a_frame_runs_after_the_scripts_before_it` failed once in the run of the
candidate on Windows, with the JIT on and GC stress: after about 150 ms the page
still had something due. It is not new, and the page does not stay busy. We ran
copies of the test that print what is due, 60 programs at once, twice on the same
laptop. The page was late in 158 and 165 of 600 runs of the candidate, and in 215
and 198 of 600 of 0.2.86. It became free in all of them.

In the second series, 361 of the 363 late runs were waiting for a picture: the
test page has none, but the engine asks for the icon of the site, on a host that
does not exist. With a local server that held the answer to `/favicon.ico` for
400 ms or more, each version gave the message in 20 of 20 runs on a Mac; with
50 ms or less, in none of 20. In the other two runs, of 0.2.86, a frame whose tick
took 250 ms or more was being held back, which the engine does on purpose.

`a_frame_does_not_wait_for_scripts_that_will_not_run` passed in the run of the
candidate, but its limit of 5 s is short for a loaded laptop: with 120 programs at
once it failed in 37 of 480 runs of the candidate and 38 of 480 of 0.2.86. In
another series, in which the frame was given up to 40 s, it came every time.

## Order of publication

The tested commit `a7225f54` reached `main` before the figures and the delivery
checks, and not after them as [the release steps](../releasing.md) ask; its content
is the one tested here.
