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
(https://easylist.to/)". RabbitHole itself is MIT; the list files are
separately licensed data files, used under CC BY-SA 3.0, and any modified
copy of them must be shared under the same terms. See also `NOTICE`.

To refresh the bundled copies: download both files into a new empty
directory, `gzip -9 -n` them into `crates/adblock/lists/`, and update the
table above and `NOTICE`.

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

The engine is built on first use on a background thread
(`rabbithole_adblock::start_background_load`, started by the first
cross-origin subresource check). Until it is ready, the old small domain list
(`fetch::is_tracker_host`) is used as a fallback, so the first navigation
never waits for the parse (how long it takes: see "Measurements", to be
filled from the `bench` example); command-line tools that must not use the fallback
call `rabbithole_net::blocker::wait_until_ready()` (the `shot` example does).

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
  1000 lines), saves them atomically under `<profile_dir>/filters/` and
  rebuilds the engine. The GUI menu entry and a call to `load_user_lists` at
  startup are left to the app.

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

Not recorded yet: parse time of the bundled lists (the length of the
start-up fallback period), memory, per-request match cost, fallback-bucket
size, unkeyed generic selector count, and the blocker on/off page-load
comparison are produced by the `bench` example and `shot` on the build
machine and will be entered here with their date, commit and conditions.
