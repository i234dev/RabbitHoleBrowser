# WPT network APIs under wptserve (2 December 2026)

Until now `rh-wpt` served every test from its native loopback server, which
implements a few Python handlers, one host name and plain HTTP. Areas that
depend on wptserve's handlers, the `web-platform.test` subdomains or HTTPS
failed largely for harness reasons. `rh-wpt run --wptserve` now runs them
against the checkout's own Python wptserve, and this record measures nine
such areas with both servers on the same binary, then after the engine fixes
the new measurements revealed.

## Harness

`rh-wpt run --wptserve [--python PYTHON] [--wptserve-dir DIR] DIR...` starts
`tools/serve/serve.py` of the checkout through a small generated launcher
(the vendored `tools/third_party` packages only: no virtualenv, pip or
network access). The generated configuration binds 127.0.0.1 on fixed ports
(HTTP 8000/8001, HTTPS 8443/8444, HTTP/2 9000, WebSocket 8666/8667 and the
local/public address-space ports 8002/8003/8445/8446) and aliases
`/resources/testharnessreport.js` and `/resources/testdriver-vendor.js` to
the runner's copies, as wptrunner does. The runner waits for every port, then
loads each test from the origin wptrunner would choose: `https://` for the
`https` and `serviceworker` file-name flags, port 9000 for `h2`, the `www`
subdomain for `www`. wptserve runs in its own process group and is stopped
with the run.

Each test child gets `--test-hosts web-platform.test,not-web-platform.test`,
which resolves those domains and all their subdomains to 127.0.0.1 without
DNS, and `--loopback-ca tools/certs/cacert.pem`, which trusts the WPT test
CA for those names on a loopback peer only. Normal browsing installs neither.

The fixed ports need a private network namespace:

```sh
unshare -rnpf --kill-child sh -c 'ip link set lo up; exec rh-wpt run --wptserve \
  --root ~/suites/wpt-full -j 8 --timeout 5000 --out results.jsonl referrer-policy fetch'
```

## Conditions

TheOtherSide (i7-12700H, WSL2, Python 3.12.3), Cargo profile `ci`, WPT
`831baf28d226911e47b2454d69e0c9e7348dd4d1`, eight jobs on CPUs 0–8 shared
with other build and test lanes, timeouts of 5 s (15 s for long tests),
2,500,000 KiB of address space per page, inside a private user, network and
PID namespace. 2 December 2026 (Europe/Madrid).

- "Same binary" columns: `rh-wpt` from `9b86f3f4` (0.2.58 plus the harness
  commit), sha256 `35734462…f42cf`; wptserve run 10:17–10:43, native-server
  run 10:41–11:35 (overlapping the next build and runs).
- "After fixes": `rh-wpt` from `5513c4a6`, sha256 `2664a2a7…421fc`,
  wptserve run 12:59–13:19; referrer-policy and mixed-content from
  `212700c9`, sha256 `e7dce4e2…d2df8`, run 13:40–13:51.
- The committed baseline is the full 0.2.56 run with the native server
  ([record](wpt-2026-11-29-v0.2.56.md)), shown for reference only.

Totals are passing subtests over subtests, as in `tools/wpt/baseline.txt`;
a page without subtests counts as one.

## Results

| Area | Baseline 0.2.56 (native) | Same binary, native | Same binary, wptserve | After fixes, wptserve |
|---|---:|---:|---:|---:|
| referrer-policy | 3 / 8,807 | 3 / 8,815 | 5,901 / 8,815 | 8,391 / 8,815 |
| mixed-content | 5 / 2,281 | 5 / 2,281 | 1,429 / 2,281 | 1,823 / 2,281 |
| fetch | 2,792 / 9,016 | 3,819 / 9,020 | 5,984 / 8,662 | 6,371 / 8,567 |
| xhr | 737 / 2,153 | 1,009 / 2,151 | 1,760 / 2,076 | 1,829 / 2,076 |
| content-security-policy | 1,177 / 4,320 | 1,203 / 4,322 | 2,250 / 4,334 | 2,290 / 4,331 |
| service-workers | 692 / 2,281 | 908 / 2,350 | 1,319 / 2,393 | 1,297 / 2,354 |
| html/browsers | 812 / 3,014 | 911 / 3,038 | 978 / 3,038 | 977 / 3,038 |
| urlpattern | 10 / 1,636 | 10 / 1,636 | 10 / 1,636 | 1,518 / 1,636 |
| mimesniff | 2,604 / 3,886 | 2,634 / 3,886 | 2,659 / 3,886 | 2,659 / 3,886 |

The fixes behind the last column: data: URL processing (MIME type and
forgiving-base64), refusing audio/image/video/text-csv responses for
scripts, Fetch Metadata only for potentially trustworthy URLs, the
document's and elements' referrer policies for subresources (and the URL
after `pushState`), referrer policies for worker and module scripts, SVG and
MathML link activation, mixed-content blocking and upgrades, URLPattern, the
server's reason phrase as `statusText`, strict `Referrer-Policy` header
parsing, and Content Security Policy for script elements, module imports,
workers and `fetch()`/XHR (with nonces propagated to module imports),
srcdoc documents treated as their creator for mixed content and referrer
policy, and workers' own referrer policies.

### Changes against the same-binary wptserve run

Pairing the pages of the `94f1fe4a` run with the same-binary wptserve run,
content-security-policy gained 273 subtests and lost 233.
Most losses are cases that passed by accident: `data:` module workers whose
cross-origin imports failed for other reasons used to look "blocked"; they
are now blocked by the policy, but the violation event is fired in the
worker, not in the document the tests listen on, so those pages still fail.
Ten are the tentative URL-hash allowance (`script-url-allowed-by-hash`),
not implemented.

`fetch/api/basic/request-forbidden-headers.any.html` (57 of 96 before)
exhausts the 2,500,000 KiB address-space limit with its concurrent fetches
and aborts; with 6,000,000 KiB it passes 94 / 96. The two
`service-workers/service-worker/fetch-canvas-tainting-video*.https.html`
pages abort intermittently under load (the `-cache` one also crashed in the
same-binary run) and pass 22 / 40 alone. The remaining differences are single
timeouts that vary between runs.

## Native-server regression check

The default directories of `rh-wpt` (33 directories, 8,113 pages, which
include `fetch/api`, `xhr` and `workers`) were run with the native server and
the same conditions, 12:15–12:53 and 13:19–13:37:

| Binary | Passed / total |
|---|---:|
| `9b86f3f4` (base) | 1,389,441 / 1,407,942 |
| `94f1fe4a` | 1,389,225 / 1,407,542 |
| `5513c4a6` | 1,389,253 / 1,407,661 |

Against the base, `5513c4a6` gains 192 subtests and loses 380 on paired
pages. 376 of the losses are `url/failure.html`, which hit its 15 s limit
under load in both runs and so reported a different number of subtests
(1,074 for the base, 626 for `5513c4a6`); run alone three times, both
binaries pass 987 / 1,177 in about 5 s. Three are `code-cache-nonce.html`, which imports the same script
from three same-origin frames with three nonces: the nonce of an importing
script is looked up by its URL in the realm that handles the import, so
two of the frames see the wrong one. One is the optional
`non-render-blocking-scripts` timing test. Gains include `scheme-data`,
data: URL workers and imports, `csp-blocked` and the `xhr` data: and
network-error tests.
