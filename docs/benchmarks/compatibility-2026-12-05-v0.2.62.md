# RabbitHole 0.2.62 compatibility checks

These checks cover the 0.2.62 delivery on top of 0.2.61 (`d2763d62`):
network and security APIs, the agent's observation of running pages, WebGL 2
framebuffer queries and a crash with code shared between scripting agents.
The [full WPT testharness run](wpt-2026-12-05-v0.2.62.md) of the integration
`89f5b080` is recorded separately.

## Workspace suites

The integration `89f5b080` passed the CI job's steps on a MacBook Air M5,
5 December 2026: workspace build, then `cargo test --workspace --profile ci
--features jit` with incremental GC stress in interpreter and forced-JIT
modes, 2,941 passed and 14 ignored in each mode with identical outcomes, and
the `about:home` capture. After the realm fix, the `rabbithole-js`,
`rabbithole-script` and `rabbithole-engine` suites passed 1,266 tests on WSL2
x86-64 (i7-12700H). The CI results of the release branch are recorded below
when available.

## Network and security APIs (wptserve)

WPT `831baf28` with `--wptserve` on WSL2 x86-64 (i7-12700H), 5 December
2026, `ci` profile, eight jobs, 5 s timeout, base and branch interleaved by
directory. Base is 0.2.61 `d2763d62`; the branch is `net-062` (`a62627e5`
for websockets, `c75e3457` for the rest). The branch record is
[wpt-net-apis-2026-12-05.md](wpt-net-apis-2026-12-05.md).

| Area | 0.2.61 | 0.2.62 branch |
| --- | ---: | ---: |
| `content-security-policy` | 2,353 / 4,398 | 3,474 / 4,393 |
| `websockets` | 1,214 / 2,037 | 1,909 / 2,037 |
| `service-workers` | 1,348 / 2,432 | 1,507 / 2,432 |
| `referrer-policy` | 8,391 / 8,815 | 8,663 / 8,815 |
| `mixed-content` | 1,838 / 2,281 | 1,948 / 2,281 |
| `cors` | 405 / 463 | 453 / 463 |
| `subresource-integrity` | 211 / 449 | 232 / 449 |

## Pages observed by the agent

The agent pumped page tasks for each command with a 10 ms deadline and, while
waiting, under the console's wall cap, so a long callback that started then
was stopped with "Script execution timed out". Khronos WebGL conformance
2.0.0 (`39443210`, `deqp` excluded) in agent mode on WSL2 x86-64, 5 December
2026, four pages in parallel, 30 s per page: of the 144 pages that did not
finish with 0.2.61, 129 finish with 0.2.62, and their passing subtests rose
from 7,485 to 14,784 (failures 3 → 10, which were not reached before).

## WebGL 2 framebuffer queries

Attachment queries on the default framebuffer for a depth or stencil buffer
the context lacks, `DEPTH_STENCIL_ATTACHMENT` component types and invalid
internal formats in `getInternalformatParameter` follow OpenGL ES 3.0. In
`conformance2/state`, `conformance2/renderbuffers`,
`conformance/renderbuffers`, `conformance2/rendering` and
`conformance/framebuffer`, passing subtests rose from 2,805 to 2,812 and
failures fell from 18 to 11, with no page worse.

## Code shared between scripting agents

Built-in modules and large scripts are compiled once per thread. A copy
taken from a frame's agent kept that agent's realm index when adopted by an
agent with one realm, and calls recursed until the stack overflowed: the
browser exited on Khronos OffscreenCanvas worker pages run inside a frame.
With the fix, `conformance/offscreencanvas/methods-worker.html` and
`context-creation-worker.html` finish in the runner frame.
