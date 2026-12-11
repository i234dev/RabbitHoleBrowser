# Ad and tracker blocker

RabbitHole blocks ad and tracker requests and hides ad elements using filter
lists in Adblock Plus / EasyList syntax. The code is the pure-Rust crate
`crates/adblock` (`rabbithole-adblock`); `crates/net/src/blocker.rs` connects
it to the fetcher and `crates/engine/src/cosmetic.rs` to the page's style
sheets.

## Bundled lists and licence

| List | Version (`! Version:`) | Downloaded | Lines | SHA-256 of the uncompressed file |
| --- | --- | --- | --- | --- |
| EasyList | 202612090942 (09 Dec 2026 09:42 UTC) | 2026-12-09 | 82352 | `339e4229137a54720eb2086f6a6b18b572f2c33a706d23dc30ae9e93e60c288c` |
| EasyPrivacy | 202612090942 (09 Dec 2026 09:42 UTC) | 2026-12-09 | 57788 | `dbd637001f9b902695af164dd4b3b4372fa628c91bb40c7c988f4721844cad1c` |

`crates/adblock/lists/*.txt.gz` are the unmodified downloads, gzip-compressed
(`gzip -9 -n`), embedded with `include_bytes!`. Per
<https://easylist.to/pages/licence.html> the EasyList repository (EasyList and
EasyPrivacy included) is dual licensed under GPLv3-or-later and
CC BY-SA 3.0-or-later; attribution is "The EasyList authors
(https://easylist.to/)". RabbitHole's source is Apache-2.0. The list files
are separately licensed data files used under CC BY-SA 3.0. Modified copies
must be shared under the same terms. See [third-party notices](../THIRD_PARTY_NOTICES).

To refresh the bundled copies: download both files into a new empty
directory, `gzip -9 -n` them into `crates/adblock/lists/`, and update the
table above and `THIRD_PARTY_NOTICES`.

## What is supported

Network filters: `||domain^`, `|` start and end anchors, `*`, `^`, plain
substrings, `@@` exceptions; options `third-party`/`~third-party`
(`1p`/`3p`), `script`, `image`, `stylesheet` (`css`), `xmlhttprequest`
(`xhr`), `subdocument` (`frame`), `font`, `media`, `websocket`, `ping`,
`object`, `other`, their `~` negations, `domain=a.com|~b.com` (`from=`),
`match-case`, `important`, and the site-wide exceptions
`@@||site^$document`, `$elemhide`, `$generichide` (plain `||host^` form).
An `@@` exception beats a blocking filter unless the blocking filter is
`$important`.

Cosmetic filters: `##selector`, `domain,~other##selector`, `#@#` exceptions.

Skipped and counted (not applied): regular-expression filters (no regex at
match time), `$redirect`, `$redirect-rule`, `$csp`, `$removeparam`,
`$rewrite`, `$popup`, `$badfilter`, `$denyallow`, `$to`, `$header` and any
other unknown option, `$document` on a blocking filter, `$$` HTML filters,
procedural cosmetic filters (`#?#`, `:has-text`, `:-abp-*`, `:xpath` ...),
scriptlets (`##+js(...)`, `#%#`), `#$#` style injection, entity domains
(`google.*`). Unsupported options skip the whole filter, because ignoring
them would make the filter match more than intended.

## Matcher

Filters are indexed like uBlock Origin / adblock-rust: a pure `||domain^`
filter goes in a host-suffix table; any other filter is stored under its
rarest alphanumeric token that must appear as a whole token in a matching
URL (tokens next to `*`, or at an unanchored end of the pattern, are not
usable); filters with no safe token go in a small fallback list that every
request scans. A request's URL is tokenised once and only the buckets of its
tokens are tested; the pattern test is a hand-written byte matcher for
`*`, `^` and the anchors. Three indexes exist: `$important` blocks, normal
blocks and exceptions; exceptions are consulted only after a block matched.

Cosmetic selectors are kept per domain (looked up for the page host and its
parent domains) and, for generic selectors, by the first class or id key
found in the selector. For a page, the engine collects the classes and ids of
the document in one DOM walk and applies only the generic selectors whose key
occurs. Generic selectors without a class/id key (for example `div[data-ad]`) are
**not applied** by default (`INCLUDE_UNKEYED_GENERIC = false`): each one would
be matched against every element on every style recalculation of every page.
Enabling the constant applies them only when there are at most
`MAX_UNKEYED_GENERIC` (500); the `bench` example prints their count. Each selector is validated with the CSS parser on its own, then
all are emitted as one rule, `sel1,sel2{display:none!important}`, in an
author style sheet appended after the page's sheets.

## Integration

`Fetcher::run` (and the WebSocket handshake) consult the blocker only when
all of these hold, in this order: `block_trackers` is on; the request is not
a top-level document; the initiator is an http(s) page (so `about:` and
`rabbithole://` pages are exempt); the request URL is http(s)/ws(s); the
request is not same-origin with its initiator. Only then is the engine asked.
The engine's loaders put the page URL in `Request::referer` for subresources
(the referrer policy is applied later, inside `Fetcher::run`), which the
blocker uses when `initiator` is absent, so `no-referrer` pages are covered.
WebSocket handshakes compare hosts only (the scheme differs from the page's).
Frame and iframe loads are checked as `$subdocument`. Redirect hops are not
re-checked. A blocked request fails with `FetchError::Blocked(host)`
("blocked ad/tracker host: ..."); `Fetcher::blocked_requests` counts them.

The browser starts building the engine on a background thread when it
applies an enabled blocking setting. Until it is ready, the old small domain list
(`fetch::is_tracker_host`) is used as a fallback, so the first navigation
never waits for the parse (how long it takes: see "Measurements");
command-line tools that must not use the fallback call
`rabbithole_net::blocker::wait_until_ready()` (the `shot` example does).

Known gap: a page loaded during that window (for example the tab restored
at an Android cold start) is filtered only by the small fallback list and
may show ads. When the engine becomes ready, the next top-level navigation
in the tab drops the tab's cached images (as it does when the per-site
toggle changes), so a reload applies the full lists. Seen once on the
Galaxy S8 (Android 9) during validation on 2026-12-09.

Cosmetic filtering is computed twice per document: when the page is built
(after parsing) and once more when the window `load` event has fired
(`Page::cosmetic_rescan`). The result is cached in `Page::cosmetic_sheet`;
other style sheet collections (`<style>`/`<link>` changes, shadow roots)
append the cached sheet and do not walk the DOM. The walk is skipped when no
selector can apply to the host. It is skipped for non-http(s) pages and when blocking is off.

## Updating the lists

* `rabbithole_adblock::update_from_text(&[text, ...])` swaps the process-wide
  engine.
* `rabbithole_adblock::load_user_lists(profile_dir)` uses
  `<profile_dir>/filters/easylist.txt` and `easyprivacy.txt` when they are
  newer (by `! Version:`) than the bundled copies and rebuilds the engine;
  it also remembers the directory for later lazy builds.
* `rabbithole_net::blocker::download_lists(&fetcher, profile_dir)` downloads
  both lists from easylist.to with the given fetcher (blocking: call it on a
  worker thread), validates them (`[Adblock` header, `! Version:`, at least
  1000 lines), and saves them atomically under `<profile_dir>/filters/`. If
  the engine is already loaded, it rebuilds it with the selected lists.
* `rabbithole_net::blocker::configure_profile(profile_dir)` registers the
  list directory at startup. The first build uses any newer downloaded
  copies. `preload` starts the build when the setting is enabled, so the first
  navigation can proceed while the lists are parsed.
* `rabbithole_net::blocker::list_status(profile_dir)` returns, per list, the
  version in use, its source (`bundled` or `downloaded YYYY-MM-DD`, the date
  being the downloaded file's modification time) and the rule counts from
  `Engine::stats()`.

## User interface

* **Global switch.** Blocking is off by default for new profiles and
  existing profiles without a saved setting. A saved choice is kept.
  Enable blocking under Privacy in `about:settings` or from the main menu.
  Headless page commands such as `rabbithole screenshot` use the same
  profile setting, lists and site exceptions. They wait for the full lists
  before a web navigation with blocking enabled. The standalone `shot`
  example, agent sessions and library callers have their own settings.
* **Per-site switch.** When blocking is on, web pages have a menu entry, "Ads &
  trackers: blocked on this site (N)" or "Ads & trackers: allowed on this
  site". N is the number of requests this tab has blocked since its last
  top-level navigation (each tab's fetcher has a counter of its own; the
  content thread reports the delta with the page state). Choosing the entry
  adds or removes the page's registrable site (`rabbithole_net::site_of`,
  e.g. `news.example.co.uk` -> `example.co.uk`) in the allowlist and reloads
  the tab. On `about:` and other internal pages the entry is the global
  switch ("Allow ads & trackers" / "Block ads & trackers"), which is also in
  `about:settings`.
* **Allowlist.** `<profile>/adblock_sites.txt`, one site per line. A private
  window reads it (a copy in its throw-away profile) but never writes it;
  changes made there last until the window closes.
* **How it applies.** At each top-level navigation the content thread sets
  `fetcher.block_trackers = global && !allowed(site of the URL)` before the
  document is requested, so the subresources, iframes (which use the same
  loader) and cosmetic filtering of that document follow the top-level
  site's choice. A navigation that redirects to another site keeps the
  decision made for the requested URL until the next navigation; the global
  setting off always wins.
* **`about:settings`, "Filter lists".** One line per list (name, version,
  source, and rule count when blocking is enabled and the engine is ready),
  an "Update lists now" link (`rabbithole://adblock/update`:
  `download_lists` on a worker thread, then a notice with each list's new
  version or the reason it failed; not available in private windows) and the
  allowlisted sites, each with a "remove" link.

## Development: DNS override

`RH_HOST_RESOLVER_RULES="MAP * 127.0.0.1"` (Chrome-like; several rules
separated by commas: `MAP *.example.test 127.0.0.1, MAP host 10.0.0.2`; the
pattern is `*`, `*.suffix` or an exact host; first match wins) makes
`transport::resolve` return the given address instead of asking DNS. It is
read once per process and is meant for local tests only.

`crates/adblock/testdata/serve.py` serves a first-party page with 100
third-party resources (25 real ad/tracker host names from the lists x script,
image, iframe, fetch) and answers them from 127.0.0.1 after an artificial
delay:

    python3 crates/adblock/testdata/serve.py 8089 80 40 &
    RH_HOST_RESOLVER_RULES="MAP * 127.0.0.1" shot http://127.0.0.1:8089/ out.png
    RH_NO_ADBLOCK=1 ... shot ...        # blocker off, for comparison

`cargo run --release -p rabbithole-adblock --example bench` prints parse
time, memory and per-request match cost.

## Measurements

Date 2026-12-09. Machine: Dell laptop under WSL (i7-12700H), Linux x86-64,
`ci` profile (release without LTO), base commit 69ce0c88 plus uncommitted
changes. Lists: EasyList and EasyPrivacy, both version 202612090942. The
machine is shared with other builds, so timings vary between runs (the same
binaries ranged from 1.3 to 3.4 microseconds per request on a busy
machine); memory and counts do not.

Engine (`cargo run --profile ci -p rabbithole-adblock --example bench`):

| Item | Current (compact index) | Previous (base 69ce0c88, same session) |
| --- | --- | --- |
| gunzip of both bundled lists | 21 ms | 21 ms |
| parse + index, both lists (median of 5) | 48 ms (range 48-51 ms) | 78 ms (range 77-89 ms) |
| memory (allocator live delta / engine estimate) | 4.7 MiB / 4.5 MiB | 18.3 MiB / 14.0 MiB |
| of which network-only / cosmetic-only text | 3.5 MiB / 1.2 MiB | 15.6 MiB / 2.7 MiB |
| match cost, 10,000 synthetic URLs, 58% blocked (median of 5 passes) | 1,337 ns per request | 1,443 ns per request |
| network filters | 110,571 (host-keyed 97,792, token-keyed 12,768, fallback 11) | same |
| cosmetic selectors | 13,634 generic (428 without a class/id key), 10,311 domain-specific | same |

Earlier measurement (base commit 27c09d7e, same machine, lighter load, not
repeated): parse 56 ms, 1,289 ns per request, 18.3 MiB.

Memory layout of the compact index: a pure `||host^` filter is one record
`[length][host bytes][2 bytes of type/party flags]` in a byte arena (about
22 bytes) plus one 4-byte slot of an open-addressing table (hash of the host,
8-bit tag, verified against the arena bytes, so a hash collision cannot
match another host); other filters are 12-byte entries whose patterns share
one arena, indexed by a CSR token table; cosmetic selectors share one text
arena and the class/id and domain tables are string maps with stored keys.
The engine keeps no copy of the list text (`describe` rebuilds `||host^` from
the arena); the default engine parses one bundled list at a time and frees
its text before reading the next.

Decision equivalence: with `ADBLOCK_DUMP=<file>` the `bench` example writes
the decision (blocked, exception, important, describing filter) of 158,312
lines, namely about 153,000 requests on list hosts, their subdomain
(`a.b.host`), look-alike (`nothost`, `host.evil.net`) and upper-case forms,
with every resource type and four page hosts, and the cosmetic selections
(count and hash) for 5,242 host/key combinations. The files produced by the
base revision and the compact revision are byte-identical.

The start-up fallback period (engine building on its background thread) is
therefore about 50-90 ms of parsing plus decompression.

Per list:

| List | Lines | Block (important) | Exceptions | Site-wide exceptions | Cosmetic hide / exceptions | Supported | Unsupported |
| --- | --- | --- | --- | --- | --- | --- | --- |
| EasyList | 82,074 | 53,114 (0) | 538 | 155 | 23,943 / 340 | 78,090 | 3,984 |
| EasyPrivacy | 57,009 | 56,058 (4) | 861 | 0 | 2 / 0 | 56,921 | 88 |

Unsupported by reason. EasyList: popup 2,757, document-block 563,
cosmetic-domain-entity 317, cosmetic-procedural 299, regex 22,
site-exception (not plain `||host^`) 16, other option 10. EasyPrivacy:
cosmetic-procedural 45, other option 35, regex 7, domain regex/entity 1.

Unkeyed generic cosmetic selectors: 428, more than the 50 that would justify
applying them by default, so `INCLUDE_UNKEYED_GENERIC` stays off.

Page load with the blocker on and off (`shot` of `crates/adblock/testdata/serve.py`:
100 third-party resources on 25 real EasyList/EasyPrivacy hosts, each answered
after 80 ms with a 40 KB body, loopback, `RH_HOST_RESOLVER_RULES="MAP * 127.0.0.1"`,
1000x700 viewport, shot's default 300 ms wait; 5 runs each, medians):

| Blocker | `load` event (page clock) | shot wall time | Peak RSS | Requests blocked | Tracker-host requests served |
| --- | --- | --- | --- | --- | --- |
| on | 128 ms | 412 ms (includes 300 ms wait) | 103,340 kB | 78 | 22 |
| off | 143 ms | 1,883 ms | 83,388 kB | 0 | 100 |

The 22 resources not blocked are the ones no filter matches for that
host/type/path combination in this synthetic page. Peak RSS is higher with
the blocker because the filter engine is resident (about 18 MiB when this
measurement was taken, before the compact index; now about 5 MiB). The page
clock starts when the document is created; the wall-time difference is mostly
the 80 ms tracker delays that the blocked requests avoid. Single machine,
loopback network; not a statement about real-world page loads.

Cosmetic hiding was checked on the same page: `.ad_banner` and `.ad-slot`
are hidden with the blocker on (screenshots `adblock-on.png` and
`adblock-off.png`), and an `.ad-wrapper` element appended by a script before
`load` is hidden after the load-event recomputation (`adblock-dyn-on.png`
vs `adblock-dyn-off.png`).
