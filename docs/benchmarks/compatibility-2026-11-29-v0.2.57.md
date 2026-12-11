# RabbitHole 0.2.57 compatibility checks

The targeted comparisons below ran on 29 November 2026, Europe/Madrid.
Web Platform Tests used corpus `831baf28d226911e47b2454d69e0c9e7348dd4d1`.
Published 0.2.56 is source revision `6d4173d9300baf799f4c12460f7ce698547edf47`.

## Images in same-origin frames

The published Linux browser left a slow image blank after the test server
confirmed its response. The Linux release build of `cd794e0a` painted the
same image blue and kept the cached image red. Each successful image fired
one `load` and an invalid image fired one `error` in the idle frame. This
held for an image created within the frame and for an image inserted by
the parent with attribute setters. The image decode WPT control passed
3/3 in the Linux runner with the interpreter and one loopback worker.
[Linux CI build](https://github.com/i234dev/RabbitHoleBrowser/actions/runs/46316284542)

The expanded regression at `001d7d46` passed alongside the other resources,
frames and images tests (42/42) on Linux x86-64 and five isolated runs with
incremental GC stress. A callback set through image properties in the
parent realm can still receive the existing synthetic `load` on a failed
image request.

## Editing history

The MacBook Air M5 comparison of 0.2.56 and `4347e0b0` ran 1,157 WPT pages
across editing, input events, selection, clipboard and form controls in
the interpreter, with incremental GC stress, five workers and a 5-second
normal timeout. The candidate gained 220 named passes. One candidate page
timed out in the full run, leaving 25 previous passes unreported. One-worker
replays of `/editing/run/multitest.html?9001-last` reported the same 1,092
statuses on every replay across three pairs, including 1,067 passes.

On the same candidate, 30 DOM tests passed. The 82 engine regressions and
seven native GUI editing tests passed in both interpreter and forced JIT
modes with incremental GC stress.

## CSS custom functions

The exact 0.2.56 and `7cb2bad8` Ubuntu CI release runners replayed WPT on
Linux x86-64, with the interpreter and one loopback worker.
[Candidate CI build](https://github.com/i234dev/RabbitHoleBrowser/actions/runs/46317311668)

| Corpus | Pages | Published 0.2.56 | Candidate | Named gains | Named losses |
| --- | ---: | ---: | ---: | ---: | ---: |
| CSS Mixins | 62 | 106 / 665 | 210 / 665 | 104 | 0 |
| CSS Shadow and container queries | 303 | 686 / 1,614 | 686 / 1,614 | 0 | 0 |

The subtest denominators in the table include harness-only outcomes.
The `function-shadow.html` and `function-shadow-container.html` pages
passed 13/13 and 3/3 on the candidate. Separate assertions checked the
literal computed values `42px 14px` and `5px`. This delivery evaluates
parameterless custom functions.

## Android arm64 JIT

On a Samsung Galaxy S8 with Android 9 (API 28), separate cold processes
running the default JIT and interpreter returned the same eight JavaScript
and WebAssembly results on each fixture. The diagnostic app recorded
60 native entries per measured browser page in enabled processes and zero
with the interpreter. With the Android stack bounds and thread CPU clock
changes at `97291b0d`, all 16 focused watchdog runs passed. The broader
incremental GC stress runs passed 234 JavaScript unit tests per mode with
one ignored test per mode.

The signed functional candidate APK from `7cb2bad8` reported version 0.2.57,
passed 40 browser fixture checks on the handset, accepted touch navigation
and scrolling, and reopened from a fresh process. Its SHA-256 was
`30a1a0dda2de795753eae541551f8de680a618f1e38d641edf76386d0d9cbd59`.

## Integrated conformance on 30 November

The 0.2.57 candidate `5ab2d9b44ca485d3d413f0991b49ca4332006b8e` ran
from 00:21 to 00:35 Europe/Madrid on the Dell i7-12700H under WSL2 x86-64
with Cargo profile `ci`. The recorded runs used eight workers for test262
and WPT. Web Platform Tests used corpus `831baf28d226911e47b2454d69e0c9e7348dd4d1`.

| Check | Result | Conditions |
| --- | ---: | --- |
| test262 | 46,060 / 46,064 in each mode | Corpus `2e58f87d8350ad51224617a041c6e041d52f8444`, interpreter and forced JIT at threshold zero. The 7,614 skipped and four failing cases matched the baseline. All 1,200 eligible Intl cases passed. |
| WPT CSS reftests | 17,066 / 19,627 | Automatic mouse actions, any matching reference, zero regressions against the committed baseline. |
| WPT DOM | 64,583 / 65,775 across 784 pages | Loopback HTTP, zero regressions against the committed baseline. |
| html5lib | 1,945 / 1,945 | 1,939 parser cases and six with script execution. |
| WebAssembly spec | 66,757 / 66,757 | Corpus `92a3d806c7d70f5b63f125e6155b8d76304509f1`, `spec_full`. |

The targeted WPT replay covered ten directories across DOM, shadow DOM,
custom elements, Trusted Types, selectors, CSS functions, editing, script,
iframes and images. The comparisons reported zero regressions against the
committed baseline. The 38,226-page WPT total remains the historical
[0.2.56 full run](wpt-2026-11-29-v0.2.56.md).
