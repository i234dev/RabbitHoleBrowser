# WPT network and security APIs (5 December 2026)

Areas measured against 0.2.61 (`d2763d62`) before and after the `net-062`
changes: Content Security Policy, WebSockets, service workers, Referrer
Policy, mixed content, CORS and Subresource Integrity, with a regression set
of neighbouring areas.

## Conditions

TheOtherSide (i7-12700H, WSL2, Python 3.12.3), Cargo profile `ci`, WPT
`831baf28d226911e47b2454d69e0c9e7348dd4d1`, `rh-wpt run --wptserve`
(see [the wptserve record](wpt-wptserve-2026-12-02.md)), eight jobs on CPUs
0–9 shared with other lanes, timeouts of 5 s (15 s for long tests), inside a
private user, network and PID namespace. 5 December 2026 (Europe/Madrid).
For each comparison, the base and the new binary ran one directory after the
other (same load), directory by directory.

| Binary | Source | sha256 |
|---|---|---|
| base | `d2763d62` (0.2.61) | `39b1b6fc…b7768f30` |
| `n6` | `1c37501f` plus report-uri | `bacd84b6…2ce6f8c30` |
| `n7` | `c75e3457` | `ccbea397…09123d2b` |
| `n8` | `a50ba090` | `5fc76711…dc6168d` |

Totals are passing subtests over subtests on the pages both runs have; a page
without subtests counts as one.

## Results

| Area | Base | New | Run |
|---|---:|---:|---|
| content-security-policy | 2,353 / 4,398 | 3,474 / 4,393 | `n7`, 17:47–18:14 |
| websockets | 1,214 / 2,037 | 1,909 / 2,037 | `n8`, 18:17–18:26 |
| service-workers | 1,348 / 2,432 | 1,507 / 2,432 | `n7` |
| referrer-policy | 8,391 / 8,815 | 8,663 / 8,815 | `n7` |
| mixed-content | 1,838 / 2,281 | 1,948 / 2,281 | `n7` |
| cors | 405 / 463 | 453 / 463 | `n7` |
| subresource-integrity | 211 / 449 | 232 / 449 | `n7` |
| fetch/metadata | 1,025 / 2,068 | 1,028 / 2,068 | `n7` |
| webaudio | 4,055 / 5,437 | 4,055 / 5,437 | `n7` |

The native server (no wptserve handlers) gives, for the base binary,
referrer-policy 3 / 8,815, mixed-content 5 / 2,281, content-security-policy
1,403 / 4,329, websockets 996 / 2,037, service-workers 920 / 2,350, cors
210 / 463 and subresource-integrity 162 / 446 (16:18–17:02): those areas are
limited by the harness there, and are compared under wptserve.

### Regression set

`n6` against the base, 16:49–17:44: fetch 7,123 → 7,121 / 9,231, xhr
2,050 / 2,152, html/browsers, html/semantics/scripting-1 and
the-img-element 5,582 / 8,880, workers 950 → 951 / 1,321, url
12,054 / 12,255 → 12,023 / 12,218, cookies 930 / 1,057, resource-timing
647 → 646 / 1,188, dom/events 713 / 925, webaudio 4,055 / 5,437. `n8`
against the base, 18:17–18:26: dom/events 713 / 925 and
html/semantics/scripting-1 2,889 / 3,799, unchanged.

The differences: `url/failure.html` reaches its 15 s limit under load and
reports a varying number of subtests; run alone with a 60 s limit both
binaries pass 987 / 1,177 in about 5.8 s. `request-forbidden-headers.any.worker`
exhausts the address-space limit under load (96 / 96 for both alone).
`fetch-canvas-tainting-video-cache`, `frame-ancestors-path-ignored` and
`iframe-redirect-without-location` vary between runs of the same binary
(the last fails alone with both). The worklet Fetch Metadata and Resource
Timing losses of `n6` are fixed in `n7`. The remaining WebSocket loss of
`n7`, `opening-handshake/001.html?wpt_flags=h2`, passes with `n8`.
