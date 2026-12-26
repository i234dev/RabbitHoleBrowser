# Built-in measurements

`about:home` gets its full version from `CARGO_PKG_VERSION`. The engine build
generates two small tables from committed sources and embeds only the
resulting HTML, not the baselines. It uses Rust's standard library and needs
no Python or network requests.

## Compatibility

- JavaScript counts: `crates/js/tests/test262_baseline.txt`.
- CSS pixel-test counts: `crates/engine/tests/wpt-css-baseline.txt`.
- WPT web-platform counts and the `dom` / `dom/*` subset: `tools/wpt/summary.txt`.
- Dates, scope, sources and results without a machine-readable baseline:
  `tools/metrics/measurements.tsv`.

Updating a baseline updates the displayed counts on the next build. Each
computed row records its last measured pass/total counts alongside its date.
If a baseline's counts change without updating that record, the page shows
the new result and labels its date as unrecorded. Do not assign a new date to
an old measurement just because a new browser version is built.

## Speedometer 3.1

`tools/metrics/speedometer.tsv` holds one row per desktop platform (macOS,
Linux, Windows). Each row compares a release with an earlier one, normally the
previous release, on one machine; the row names both. (0.2.83 is compared with
0.2.78, the last one measured before it.) The method is Speedometer 3.1 in
alternating pairs of runs of the two release
builds, reported as the median of the per-pair score ratios (newer over
older). Replace all three rows when a new release is measured; the page test
requires exactly one row per platform.

## Rules

Every row names its revision, corpus, machine and conditions, and links a
record under `docs/benchmarks/` with the full method. Keep only current
measurements here: a superseded result stays in its record and in the
[changelog](../../CHANGELOG.md), not on the page. Results describe the listed
corpus and machine; they do not show that every site works and are not
comparable with wpt.fyi or with other browsers.
