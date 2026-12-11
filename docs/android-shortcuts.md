# Add to home screen (Android)

The main menu entry "Add to home screen" (Android only, web pages only) asks
the launcher to pin a shortcut that opens the page in RabbitHole.

How it works:

1. The content thread reads the document's `<link rel=manifest>`,
   `<link rel=icon>` and `<link rel=apple-touch-icon>` elements and the title
   (`app/src/gui/shortcut.rs`, `scan_page`).
2. A worker thread fetches the manifest with the browser's fetcher and parses
   it with `serde_json`: `short_name` (else `name`) is the label, `start_url`
   the target (it must stay on the page's site, otherwise the page's own URL
   is used), `icons` the candidates. SVG icons are skipped (no decoder).
3. Icons are ranked by closeness to 192 px (a larger icon beats an equally
   distant smaller one); manifest icons come before the page's link icons.
   The first of the best five that downloads (4 MB maximum) and decodes
   (PNG, JPEG, GIF, WebP, BMP, ICO, AVIF) is scaled to 192 x 192 (area
   average, centred, transparent padding). If none works, a generated icon
   with the first letter of the label is used.
4. The UI thread calls `MainActivity.pinShortcut(id, label, url, argb[], w, h)`,
   which builds a bitmap icon and calls `ShortcutManager.requestPinShortcut`
   with an `ACTION_VIEW` intent for the URL targeting `MainActivity`
   (API 26+, `isRequestPinShortcutSupported`). The system shows its own
   confirmation dialog. The shortcut id is a hash of the URL, so pinning the
   same page twice updates one shortcut.

Tapping the shortcut starts (or reuses) RabbitHole and opens the URL in a new
tab, like a link from another app. Remove it from the launcher as any other
shortcut. The desktop builds hide the entry.
