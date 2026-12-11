# Android: downloads, share, find in page

Notes on the Android-specific behaviour of the browser (activity helpers in
`app-android/java/dev/i234/rabbithole/MainActivity.java`, glue in
`app/src/gui/android.rs`).

## Downloads

The Rust loader still streams every download into the app's private storage
(pause and resume work as on desktop). When a download finishes, the file is
copied into the public Downloads folder by `MainActivity.publishDownload`
and the private copy is deleted. The copy runs on a worker thread; the list
shows "Saving to Downloads" meanwhile.

| Android | How the file reaches Downloads | Permission |
| --- | --- | --- |
| 10+ (API 29+) | `MediaStore.Downloads` insert with `IS_PENDING=1`, bytes streamed, then `IS_PENDING=0`. The system renames duplicates. | none |
| 8-9 (API 26-28) | Copy into `Environment.getExternalStoragePublicDirectory(DIRECTORY_DOWNLOADS)` (unique name), then `MediaScannerConnection.scanFile`; the content URI comes from the scan callback (waits up to 4 s). | `WRITE_EXTERNAL_STORAGE` (manifest `maxSdkVersion="28"`), requested at runtime when the first download starts |

On 8-9 the copy waits (up to two minutes) for the answer to the permission
prompt, which appears when the first download starts, so a quick download does
not fall back before the user answered. If the storage permission is refused (8-9 only), the file is kept in the
app's own external folder (`getExternalFilesDir(DIRECTORY_DOWNLOADS)`),
the list says so, and it cannot be opened from the list (no content URI).

Notifications use a "Downloads" channel (low importance): a progress
notification updated at most twice a second, replaced by "Download
complete" whose tap opens the file (`ACTION_VIEW` on the content URI with
`FLAG_GRANT_READ_URI_PERMISSION`). `POST_NOTIFICATIONS` is declared and
asked at runtime only on Android 13+; if refused, downloads still work
without notifications.

In `about:downloads`, "open" is `ACTION_VIEW` of the published URI and "show
in folder" opens the system Downloads screen
(`DownloadManager.ACTION_VIEW_DOWNLOADS`). "Ask where to save" is ignored
on Android. Print-to-PDF and the bookmarks export still write to the
private folder (not published).

## Persistent download list (all platforms)

Finished, failed and cancelled downloads are saved in `downloads.txt` in the
profile directory (tab-separated, at most 200 entries, oldest dropped).
Downloads still running when the browser stops are saved as failed
("interrupted"); "retry" starts them again from the beginning. "Remove from
list" and "Clear finished" are saved immediately. Only the main window
writes the file; private windows do not keep one.

## Mobile pages and chrome

- `about:` pages carry a viewport meta tag and a `max-width:700px` style
  block: stacked rows, full-width inputs, links and buttons of about 44 px.
- The bookmark star sits at the right end of the URL field (hit target 44 dp
  wide); the main menu also has Bookmark / Remove bookmark. Status messages
  appear as toasts because the mobile layout has no status bar.
- The find bar opens under the URL bar (so the soft keyboard never covers
  it): field, match counter, previous, next and close buttons of 44 dp.
  Enter goes to the next match.
- Main menu "Share…" (`ACTION_SEND`, text/plain, URL as text and title as
  subject, through a chooser) and "Open with…" (`ACTION_VIEW` of the page
  URL through a chooser, RabbitHole itself excluded; when only one other app
can open the link Android starts it without showing the chooser). The link
long-press menu has "Share link…".

## Known limits

- The notification permission flow (Android 13+) was not tested: no such device
  was available.
- The "Saved <name>" message uses the requested name; MediaStore may rename a
  duplicate (`name (1).bin`), the notification shows the final name.
- A download interrupted by closing the browser is listed as failed
  (retry restarts it); partial files in the private folder are not cleaned up.
- Print-to-PDF and the bookmarks export still write to the app's private folder.
