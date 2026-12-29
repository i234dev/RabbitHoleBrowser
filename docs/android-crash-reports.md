# Android crash reports

Reports live in `crashes/` of the app's private data and are listed in
`about:crashes`. Kinds: `native`, `panic`, `tab`, `exit`, `unexpected`, `note`.

## How the previous run is judged at start-up

* While the app is in use a marker file `session-running` (pid, start time)
  exists. It is written on start and when the activity becomes visible again
  (`onStart`, or the window coming back) and removed when the activity stops
  (`onStop`: Home, screen off, another app), when the window is destroyed, or
  on a clean shutdown. Going out of view also releases memory and saves the
  session, history, cookies and zoom; 30 s later caches are released again
  if the heap is over budget. The active tab is kept (turning the screen off
  and on must not reload it); it is discarded only on `TRIM_MEMORY_COMPLETE`
  or `onLowMemory` while hidden. An unclean death while in use therefore
  leaves the marker behind.
* Android 11+ also keeps process exit records (`ApplicationExitInfo`). Up to
  16 records newer than `exit-seen` are read; on the very first scan only the
  newest counts.
* Decision (`crash::plan_startup`): a record that is a crash, native crash, ANR
  or initialization failure is eligible for the banner. For other reasons, the
  importance recorded by the system wins over the marker: importance above 200
  (not visible: perceptible, service, top-sleeping = screen off, cached) is a
  quiet `note` (listed under "Background exits", no banner) even when the
  marker pid matches, since the marker may be stale. This covers vendor killers
  such as `[UNKNOWN] o-kill(...)` with reason OTHER, and SIGNALED or LOW_MEMORY
  at cached importance. With importance 1..=200, or unknown (0) and the marker
  present, the app was in use and the report is eligible for the banner. Notes
  say "classified: closed by the system in the background (not a crash)" and
  "foreground at exit: no (importance N; stale in-use marker)".
  EXIT_SELF with status 0 (the app ended itself, e.g. the relaunch path) is
  ignored. Permission change, user requested, user stopped and package updated
  are not reports (a quiet note when the marker says the app was in use).
* A marker whose pid has no exit record (Android < 11, or the record is
  missing) and no native/panic report written since the session start gives an
  `unexpected` report eligible for the banner.

At startup the banner selects the newest eligible unread report from the last
24 hours by the time recorded in its filename. A report expires at exactly
24 hours of age. Reports dated after startup are skipped while the device clock
is earlier than their recorded time. Importing an old exit record or adding
details to a report leaves its original time in place. For an `unexpected`
report without a system exit record, that time is when startup detected the
unclean exit. The banner's Copy button uses the report selected at startup.
Reports remain available in `about:crashes` until normal rotation or deletion,
and expiry leaves their read markers as they were.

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

## Restart after a fault

When the browser's thread panics with the app in front, the process saves the
report, opens `RestartActivity` (a process of its own, not exported, not in the
recent apps) and ends. That activity shows the launch screen until the process
is gone and opens the launcher activity, which restores the session. A second
panic before the user touched the page does not restart; the next launch shows
the home page with the tabs asleep. Nothing restarts from a private window or
when the app was not in front.

## Back key and relaunch

`MainActivity.onBackPressed` (the Back key and the back gesture) is routed to
the app: it closes an open menu or overlay, else goes back in history, else
calls `moveTaskToBack(true)`. The activity is never finished by Back.
winit builds one event loop per process, so a destroyed activity cannot be
recreated in the same process: `onDestroy` ends the process (`System.exit(0)`,
reason EXIT_SELF, status 0, state already saved by `onStop`). If an event loop
is nevertheless requested twice, `gui::run` schedules a relaunch and exits.
