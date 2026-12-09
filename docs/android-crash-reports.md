# Android crash reports

Reports live in `crashes/` of the app's private data and are listed in
`about:crashes`. Kinds: `native`, `panic`, `tab`, `exit`, `unexpected`, `note`.

## How the previous run is judged at start-up

* While the app is in use a marker file `session-running` (pid, start time)
  exists. It is written on start and on resume and removed when the app goes
  to the background or shuts down cleanly. An unclean death while in use
  therefore leaves it behind.
* Android 11+ also keeps process exit records (`ApplicationExitInfo`). Up to
  16 records newer than `exit-seen` are read; on the very first scan only the
  newest counts.
* Decision (`crash::plan_startup`): a record that is a crash, native crash, ANR
  or initialization failure raises the banner. Any other reason raises it when
  the app was in use (marker pid matches, or importance <= 200) and otherwise
  becomes a quiet `note` (listed under "Background exits", no banner).
  Permission change, user requested, user stopped and package updated are not
  reports (a quiet note when the marker says the app was in use).
* A marker whose pid has no exit record (Android < 11, or the record is
  missing) and no native/panic report written since the session start gives an
  `unexpected` report and the banner.

## Report content

Every start-up report holds the record, whether the app was in the
foreground, all unfiltered exit records since the last start, and the
persisted state of the previous run (events and the VmRSS/VmHWM line). URLs are
reduced to their origin; `data:` and `blob:` URLs are cut. The state file is
rewritten when events change and when the peak memory grew by 16 MB.

## Test triggers (typed in the address bar)

`about:crashes?kill` sends SIGKILL to the process (no handler runs, like an
OEM killer); `about:crashes?exit` calls `exit(3)`. Also `?panic`, `?segv`,
`?abort`, `?tabpanic`.
