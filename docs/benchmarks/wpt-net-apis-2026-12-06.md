# WPT network and security APIs (6 December 2026)

This record compares the `net-063` changes with 0.2.62 (`2e822a1e`):

- CSP `style-src` and Subresource Integrity for stylesheets;
- CSP `frame-ancestors` and `X-Frame-Options`;
- the Reporting API with CSP `report-to`.

It also covers a regression set of neighbouring areas. The previous record is
[wpt-net-apis-2026-12-05.md](wpt-net-apis-2026-12-05.md).

## Conditions

- Machine: TheOtherSide (i7-12700H, WSL2, Python 3.12.3).
- Build: Cargo profile `ci`.
- WPT revision: `831baf28d226911e47b2454d69e0c9e7348dd4d1`.
- Runner: `rh-wpt run --wptserve` (see [the wptserve record](wpt-wptserve-2026-12-02.md)).
- Jobs: seven on CPUs 10–17. Other lanes used CPUs 0–9.
- Timeouts: 5 s, or 15 s for long tests.
- Isolation: a private user, network and PID namespace.
- Date: 6 December 2026 (Europe/Madrid).
- Order: for each comparison, the base and the new binary ran one directory after the other (same load), directory by directory.

| Binary | Source | sha256 |
|---|---|---|
| base | `2e822a1e` (0.2.62) | `b69f9780…41d9a3e3` |
| `n4` | `25b761a1` | `3bd7d3dd…2ba6c612f` |
| `n5` | `dbff6363` | `2b512707…5a40ef59` |

Totals count passing subtests over all subtests, on the pages that both runs have. A page without subtests counts as one.

## Results

`n4` against the base, 13:20–14:15:

| Area | Base | New |
|---|---:|---:|
| content-security-policy | 3,473 / 4,393 | 3,551 / 4,408 |
| — style-src | 49 / 90 | 80 / 93 |
| — style-src-attr-elem | 3 / 11 | 11 / 11 |
| — unsafe-hashes | 2 / 24 | 4 / 24 |
| — frame-ancestors | 22 / 36 | 35 / 36 |
| — reporting | 33 / 61 | 38 / 61 |
| — reporting-api | 10 / 42 | 20 / 42 |
| x-frame-options | 48 / 157 | 61 / 157 |
| reporting | 26 / 92 | 49 / 92 |
| subresource-integrity | 232 / 449 | 238 / 449 |
| service-workers | 1,507 / 2,432 | 1,511 / 2,432 |

`x-frame-options/multiple.html` creates 110 frames and still reaches its 15 s limit.

### Regression set

`n4` against the base, same run:

| Area | Base | New |
|---|---:|---:|
| fetch | 7,121 / 9,231 | 7,149 / 9,237 |
| xhr | 2,050 / 2,152 | 2,052 / 2,152 |
| cors | 453 / 463 | 453 / 463 |
| html/browsers, html/semantics/scripting-1 and html/semantics/document-metadata | 4,018 / 7,304 | 4,018 / 7,304 |
| url | 12,093 / 12,302 | 12,113 / 12,326 |
| cookies | 930 / 1,057 | 930 / 1,057 |
| resource-timing | 648 / 1,188 | 647 / 1,188 |
| dom/events | 713 / 925 | 713 / 925 |
| css/cssom | 3,826 / 4,443 | 3,826 / 4,443 |
| mixed-content | 1,948 / 2,281 | 1,948 / 2,281 |
| referrer-policy | 8,663 / 8,815 | 8,663 / 8,815 |
| workers | 950 / 1,320 | 953 / 1,321 |

The six `workers` pages that `n4` lost check the URL fragment of a worker. `n4` dropped that fragment when it took the script's final URL after redirects. `n5` keeps it.

`n5` against the base (14:17–14:20):

| Area | Base | New |
|---|---:|---:|
| workers | 950 / 1,320 | 959 / 1,320 |
| content-security-policy/object-src | 7 / 14 | 7 / 14 |

The remaining differences vary between runs of the same binary:

- `resource-timing/script-rt-entries.html` passed 2 / 2 in three alternating runs of each binary.
- `fetch/content-type/script.window.html`, `fetch/http-cache/cc-request.any.html`, `request-forbidden-headers.any.worker` and the `object-src` pages are equal when run alone.
- `url/failure.html` reaches its limit under load (see the previous record).
